//! javac's relations between type arguments and their bounds: `Types.isSubtype`, `containsType`,
//! `isCastable`, `disjointType` and `notSoftSubtype`. Types are nodes with identity here, as in
//! javac: a type variable, captured or not, can occur in its own bound, and a wildcard knows the
//! formal it stands for.

use super::*;
use std::rc::Rc;

/// More nested steps than any sensible program needs; javac overflows its stack on the rest.
const DEPTH_LIMIT: usize = 300;
const STEP_LIMIT: usize = 200_000;
/// From here on, answers are remembered. Nested wildcards make the relations ask the same question
/// exponentially often, in javac too.
const REMEMBER_FROM: usize = 1_000;

/// The name prefix of a variable that stands for a node in a `Type`.
const NODE_PREFIX: &str = "#node.";

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Id(u32);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Wild {
    Unbound,
    Extends,
    Super,
}

#[derive(Clone)]
enum Upper {
    Known(Id),
    /// A bound still to be read: that of formal `1` of class `0`.
    Formal(ClassRef, usize),
    Declared(Rc<Type>),
}

#[derive(Clone)]
enum Node {
    Primitive(Type),
    Null,
    Error,
    Class {
        name: ClassRef,
        outer: Option<Id>,
        args: Rc<[Id]>,
        /// A supertype of a raw type. Its own supertypes are erased too.
        erased: bool,
    },
    Array(Id),
    /// An intersection, with `Object` first when all bounds are interfaces. `1` erases it.
    Compound(Rc<[Id]>, Id),
    Variable(Upper),
    Captured {
        upper: Upper,
        lower: Id,
        wildcard: Id,
    },
    Wildcard {
        kind: Wild,
        bound: Id,
        formal: Option<Id>,
    },
}

struct Declaration {
    name: ClassRef,
    /// The class type with its own formals as arguments.
    ty: Id,
    /// The same as a `Type` whose variables name nodes.
    instance: Type,
    parents: Option<Rc<[Id]>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Symbol<'s> {
    Class(&'s str),
    Array,
    Node(Id),
}

/// The structure of a node, with equal parts as equal numbers.
#[derive(PartialEq, Eq, Hash)]
enum Shape {
    Class(ClassRef, Option<u32>, Vec<u32>, bool),
    Array(u32),
    Compound(Vec<u32>),
    Wildcard(Wild, u32, Option<Id>),
    Node(Id),
    /// A stack of active pairs: the rest and the last pair.
    Active(u32, u32, u32),
}

/// The active pairs of one of javac's recursion guards.
#[derive(Default)]
struct ActivePairs {
    pairs: Vec<(Id, Id)>,
    /// The shape of the stack up to each pair, as far as it was needed.
    shapes: Vec<u32>,
}

impl ActivePairs {
    fn pop(&mut self) {
        self.pairs.pop();
        self.shapes.truncate(self.pairs.len());
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Relation {
    Subtype,
    CapturedSubtype,
    Same,
    Castable,
    SilentlyCastable,
}

#[derive(PartialEq, Eq, Hash)]
struct Question {
    relation: Relation,
    types: (u32, u32),
    active: (Option<u32>, Option<u32>),
}

#[derive(Clone, Copy)]
struct Answer {
    holds: bool,
    unchecked: bool,
    quiet: bool,
}

pub(crate) struct Relations<'c, 'p> {
    classes: &'c Classes<'p>,
    nodes: Vec<Node>,
    object: Id,
    null: Id,
    error: Id,
    declarations: Vec<Declaration>,
    plain: Vec<(ClassRef, Id)>,
    variables: Vec<(Type, Id)>,
    /// The active pairs of javac's `containsTypeRecursive`, `disjointType` and `adaptRecursive`.
    containing: ActivePairs,
    disjoint: ActivePairs,
    shapes: HashMap<Shape, u32>,
    answers: HashMap<Question, Answer>,
    depth: usize,
    steps: usize,
    /// javac's warning, kept where the innermost check cares for it.
    silent: usize,
    unchecked: bool,
    /// javac's silent warning: patterns are unsafe with it, but casts do not report it.
    quiet: bool,
}

impl<'c, 'p> Relations<'c, 'p> {
    pub(crate) fn new(classes: &'c Classes<'p>) -> Self {
        let object = Node::Class {
            name: "java/lang/Object".into(),
            outer: None,
            args: Rc::new([]),
            erased: false,
        };
        Self {
            classes,
            nodes: vec![object, Node::Null, Node::Error],
            object: Id(0),
            null: Id(1),
            error: Id(2),
            declarations: vec![],
            plain: vec![("java/lang/Object".into(), Id(0))],
            variables: vec![],
            containing: ActivePairs::default(),
            disjoint: ActivePairs::default(),
            shapes: HashMap::default(),
            answers: HashMap::default(),
            depth: 0,
            steps: 0,
            silent: 0,
            unchecked: false,
            quiet: false,
        }
    }

    fn add(&mut self, node: Node) -> Id {
        self.nodes.push(node);
        Id(self.nodes.len() as u32 - 1)
    }

    fn node(&self, id: Id) -> &Node {
        &self.nodes[id.0 as usize]
    }

    fn enter(&mut self) -> bool {
        self.steps += 1;
        let within = self.depth < DEPTH_LIMIT && self.steps < STEP_LIMIT;
        self.depth += usize::from(within);
        within
    }

    // Remembered answers

    fn shape(&mut self, t: Id, known: &mut HashMap<Id, u32>) -> u32 {
        if let Some(&shape) = known.get(&t) {
            return shape;
        }
        let shape = match self.node(t).clone() {
            Node::Class {
                name,
                outer,
                args,
                erased,
            } => {
                let outer = outer.map(|outer| self.shape(outer, known));
                let args = args.iter().map(|&arg| self.shape(arg, known)).collect();
                Shape::Class(name, outer, args, erased)
            }
            Node::Array(element) => Shape::Array(self.shape(element, known)),
            Node::Compound(bounds, _) => {
                Shape::Compound(bounds.iter().map(|&b| self.shape(b, known)).collect())
            }
            Node::Wildcard {
                kind,
                bound,
                formal,
            } => Shape::Wildcard(kind, self.shape(bound, known), formal),
            _ => Shape::Node(t),
        };
        let shape = self.number(shape);
        known.insert(t, shape);
        shape
    }

    fn number(&mut self, shape: Shape) -> u32 {
        let next = self.shapes.len() as u32;
        *self.shapes.entry(shape).or_insert(next)
    }

    fn active_shape(&mut self, active: &mut ActivePairs) -> Option<u32> {
        for i in active.shapes.len()..active.pairs.len() {
            let (t, s) = active.pairs[i];
            let known = &mut HashMap::default();
            let (t, s) = (self.shape(t, known), self.shape(s, known));
            let rest = active.shapes.last().copied().unwrap_or(u32::MAX);
            active.shapes.push(self.number(Shape::Active(rest, t, s)));
        }
        active.shapes.last().copied()
    }

    fn remember(&mut self, relation: Relation, t: Id, s: Id, ask: impl FnOnce(&mut Self) -> bool) -> bool {
        if self.steps < REMEMBER_FROM {
            return ask(self);
        }
        let known = &mut HashMap::default();
        let types = (self.shape(t, known), self.shape(s, known));
        let mut containing = std::mem::take(&mut self.containing);
        let mut disjoint = std::mem::take(&mut self.disjoint);
        let active = (self.active_shape(&mut containing), self.active_shape(&mut disjoint));
        (self.containing, self.disjoint) = (containing, disjoint);
        let question = Question {
            relation,
            types,
            active,
        };
        let outer = (self.unchecked, self.quiet);
        let answer = match self.answers.get(&question) {
            Some(&answer) => answer,
            None => {
                (self.unchecked, self.quiet) = (false, false);
                let answer = Answer {
                    holds: ask(self),
                    unchecked: self.unchecked,
                    quiet: self.quiet,
                };
                self.answers.insert(question, answer);
                answer
            }
        };
        self.unchecked = outer.0 | answer.unchecked;
        self.quiet = outer.1 | answer.quiet;
        answer.holds
    }

    // Reading `Type`s

    pub(crate) fn read(&mut self, ty: &Type) -> Id {
        match ty {
            Type::Null => self.null,
            Type::Error(_) | Type::None => self.error,
            Type::Object(name) | Type::Parameterized(name, _)
                if name.contains('$')
                    && let Ok(Some(local)) = local_cast_type(self.classes, ty) =>
            {
                self.read(&local)
            }
            Type::Object(name) => self.plain_class(name),
            Type::Parameterized(name, args) => self.read_class(name, args, None),
            Type::Member(outer, inner) => {
                let outer = self.read(outer);
                match &**inner {
                    Type::Parameterized(name, args) => self.read_class(name, args, Some(outer)),
                    Type::Object(name) => self.read_class(name, &[], Some(outer)),
                    other => self.read(other),
                }
            }
            Type::Array(element, _) => {
                let element = self.read(element);
                self.add(Node::Array(element))
            }
            Type::Intersection(bounds) => {
                let bounds: Vec<Id> = bounds.iter().map(|b| self.read(b)).collect();
                self.compound(bounds)
            }
            Type::Wildcard | Type::Extends(_) | Type::Super(_) => self.read_wildcard(ty, None),
            Type::Variable(name, _) if name.starts_with(NODE_PREFIX) => {
                Id(name[NODE_PREFIX.len()..].parse().expect("node"))
            }
            Type::Variable(name, bound) => {
                if let Some(known) = self.known_variable(ty) {
                    return known;
                }
                if let Some(formal) = self.lexical_formal(name, bound) {
                    self.variables.push((ty.clone(), formal));
                    return formal;
                }
                if bound.incomplete() {
                    let id = self.add(Node::Variable(Upper::Known(self.error)));
                    self.variables.push((ty.clone(), id));
                    return id;
                }
                let upper = Rc::new(upper_bound(&bound.resolved(), ty));
                let id = self.add(Node::Variable(Upper::Declared(upper)));
                self.variables.push((ty.clone(), id));
                id
            }
            Type::Inference(_) => {
                if let Some(known) = self.known_variable(ty) {
                    return known;
                }
                let id = self.add(Node::Variable(Upper::Known(self.object)));
                self.variables.push((ty.clone(), id));
                id
            }
            Type::Capture(c) => {
                if let Some(known) = self.known_variable(ty) {
                    return known;
                }
                let upper = Upper::Declared(Rc::new(c.unfolded().upper.clone()));
                let id = self.add(Node::Error);
                self.variables.push((ty.clone(), id));
                let formal = self.formal(&c.owner.as_str().into(), c.index);
                let wildcard = self.read_wildcard(&c.wildcard, formal);
                let lower = match &c.wildcard {
                    Type::Super(lower) => self.read(lower),
                    _ => self.null,
                };
                self.nodes[id.0 as usize] = Node::Captured {
                    upper,
                    lower,
                    wildcard,
                };
                id
            }
            primitive => self.add(Node::Primitive(primitive.clone())),
        }
    }

    /// The formal of an enclosing class that a variable refers to.
    fn lexical_formal(&mut self, name: &str, bound: &VariableBound) -> Option<Id> {
        let owner = bound.lexical_owner()?;
        let (formals, _) = formals(self.class(owner)?.signature.as_deref()?)?;
        let index = formals.iter().position(|(formal, _)| *formal == name)?;
        self.formal(&owner.into(), index)
    }

    fn known_variable(&self, ty: &Type) -> Option<Id> {
        let known = self.variables.iter();
        known
            .into_iter()
            .find(|(known, _)| same_type_reference(known, ty))
            .map(|(_, id)| *id)
    }

    fn plain_class(&mut self, name: &ClassRef) -> Id {
        if let Some((_, id)) = self.plain.iter().find(|(known, _)| known == name) {
            return *id;
        }
        let id = match self.classes.find(name) {
            Ok(Some(_)) => self.add(Node::Class {
                name: name.plain(),
                outer: None,
                args: Rc::new([]),
                erased: false,
            }),
            _ => self.error,
        };
        self.plain.push((name.plain(), id));
        id
    }

    fn read_class(&mut self, name: &ClassRef, args: &[Type], outer: Option<Id>) -> Id {
        if !matches!(self.classes.find(name), Ok(Some(_))) {
            return self.error;
        }
        let args = args
            .iter()
            .enumerate()
            .map(|(i, arg)| match arg {
                Type::Wildcard | Type::Extends(_) | Type::Super(_) => {
                    let formal = self.formal(name, i);
                    self.read_wildcard(arg, formal)
                }
                _ => self.read(arg),
            })
            .collect();
        self.add(Node::Class {
            name: name.plain(),
            outer,
            args,
            erased: false,
        })
    }

    fn read_wildcard(&mut self, ty: &Type, formal: Option<Id>) -> Id {
        let (kind, bound) = match ty {
            Type::Extends(bound) => (Wild::Extends, self.read(bound)),
            Type::Super(bound) => (Wild::Super, self.read(bound)),
            _ => (Wild::Unbound, self.object),
        };
        self.add(Node::Wildcard {
            kind,
            bound,
            formal,
        })
    }

    fn compound(&mut self, mut bounds: Vec<Id>) -> Id {
        let Some(&first) = bounds.first() else {
            return self.object;
        };
        if bounds.len() == 1 {
            return first;
        }
        let erasure = self.erasure(first);
        if self.interface(first) {
            bounds.insert(0, self.object);
        }
        self.add(Node::Compound(bounds.into(), erasure))
    }

    // Declarations

    fn class(&self, name: &str) -> Option<&'c Class> {
        self.classes.find(name).ok().flatten()
    }

    fn declaration(&mut self, name: &ClassRef) -> Option<usize> {
        if let Some(known) = self.declarations.iter().position(|d| d.name == *name) {
            return Some(known);
        }
        let class = self.class(name)?;
        let count = class
            .signature
            .as_deref()
            .and_then(formals)
            .map_or(0, |(formals, _)| formals.len());
        let local = match class.name.contains('$') {
            // Arguments keep the type from being a raw one.
            true => {
                let written = Type::Parameterized(name.plain(), vec![Type::Wildcard; count]);
                local_cast_type(self.classes, &written).ok().flatten()
            }
            false => None,
        };
        // The variables in the bounds and supertypes of a local class are the ones in scope there.
        let outer = match class.outer_instance() {
            _ if let Some(Type::Member(outer, _)) = local => Some((self.read(&outer), None)),
            Some(outer) if class.member_name.is_some() => {
                let outer = self.declaration(&outer.into())?;
                let outer = &self.declarations[outer];
                let (ty, instance) = (outer.ty, outer.instance.clone());
                (!self.all_params(ty).is_empty()).then_some((ty, Some(instance)))
            }
            _ => None,
        };
        let name = name.plain();
        let args: Rc<[Id]> = (0..count)
            .map(|i| self.add(Node::Variable(Upper::Formal(name.clone(), i))))
            .collect();
        let own = if count == 0 {
            Type::Object(name.clone())
        } else {
            let object: VariableBound = Type::Object("java/lang/Object".into()).into();
            let stand_in =
                |id: &Id| Type::Variable(format!("{NODE_PREFIX}{}", id.0).into(), object.clone());
            Type::Parameterized(name.clone(), args.iter().map(stand_in).collect())
        };
        let (outer, instance) = match outer {
            Some((id, Some(ty))) => (Some(id), Type::Member(Box::new(ty), Box::new(own))),
            Some((id, None)) => (Some(id), own),
            None => (None, own),
        };
        let ty = if count == 0 && outer.is_none() {
            self.plain_class(&name)
        } else {
            self.add(Node::Class {
                name: name.clone(),
                outer,
                args,
                erased: false,
            })
        };
        self.declarations.push(Declaration {
            name,
            ty,
            instance,
            parents: None,
        });
        Some(self.declarations.len() - 1)
    }

    fn formal(&mut self, name: &ClassRef, index: usize) -> Option<Id> {
        let declaration = self.declaration(name)?;
        self.arguments(self.declarations[declaration].ty)
            .get(index)
            .copied()
    }

    fn formal_bound(&mut self, name: &ClassRef, index: usize) -> Option<Id> {
        let class = self.class(name)?;
        let declaration = self.declaration(name)?;
        let instance = self.declarations[declaration].instance.clone();
        let (formals, _) = formals(class.signature.as_deref()?)?;
        let (formal, bounds) = formals.get(index)?;
        // A variable bounded by an erroneous one keeps that bound.
        if class.erroneous_formals(None).contains(&(index as u8))
            && !bounds.iter().any(|bound| bound.starts_with('T'))
        {
            return Some(self.error);
        }
        let vars = bindings(self.classes, class, &instance).ok()?;
        let bounds = bounds
            .iter()
            .enumerate()
            .map(|(i, sig)| {
                declared_class_bound(self.classes, class, formal, i, &instance, &vars)
                    .or_else(|| ty(&mut &**sig, &vars))
                    .map(|bound| self.read(&bound))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(self.compound(bounds))
    }

    /// The direct supertypes of a class as declared.
    fn declared_parents(&mut self, name: &ClassRef) -> Rc<[Id]> {
        let Some(declaration) = self.declaration(name) else {
            return Rc::new([]);
        };
        if let Some(parents) = &self.declarations[declaration].parents {
            return parents.clone();
        }
        let instance = self.declarations[declaration].instance.clone();
        let parents = match self.classes.local_parents.get(&**name) {
            Some(local) => {
                let formals = local.declaration.direct_arguments();
                let args = instance.direct_arguments();
                let bind = |name: &str, _: &Type| {
                    let mut pairs = formals.iter().zip(args);
                    pairs.find_map(|(formal, arg)| {
                        matches!(formal, Type::Variable(n, _) if **n == *name).then(|| arg.clone())
                    })
                };
                let types = local.types.iter();
                types.map(|t| map_variables(t, &bind)).collect()
            }
            None => self
                .class(name)
                .and_then(|class| instantiated_parents(self.classes, class, &instance).ok())
                .unwrap_or_default(),
        };
        let parents: Rc<[Id]> = parents.iter().map(|t| self.read(t)).collect();
        self.declarations[declaration].parents = Some(parents.clone());
        parents
    }

    /// The direct supertypes of a class type or intersection.
    fn parents(&mut self, t: Id) -> Rc<[Id]> {
        let (name, erased) = match self.node(t) {
            Node::Compound(bounds, _) => return bounds.clone(),
            Node::Class { name, erased, .. } => (name.clone(), *erased),
            _ => return Rc::new([]),
        };
        let parents = self.declared_parents(&name);
        let Some(declaration) = self.declaration(&name) else {
            return parents;
        };
        let formals = self.all_params(self.declarations[declaration].ty);
        let actuals = self.all_params(t);
        if erased || actuals.is_empty() && !formals.is_empty() {
            return parents.iter().map(|&p| self.erased_parent(p)).collect();
        }
        if formals.is_empty() {
            return parents;
        }
        parents
            .iter()
            .map(|&p| self.subst(p, &formals, &actuals))
            .collect()
    }

    /// javac's `erasureRecursive`.
    fn erased_parent(&mut self, t: Id) -> Id {
        let Some(name) = self.class_name(t).cloned().filter(|_| t != self.object) else {
            return t;
        };
        self.add(Node::Class {
            name,
            outer: None,
            args: Rc::new([]),
            erased: true,
        })
    }

    // The structure of types

    fn arguments(&self, t: Id) -> Rc<[Id]> {
        match self.node(t) {
            Node::Class { args, .. } => args.clone(),
            _ => Rc::new([]),
        }
    }

    /// javac's `allparams`: the arguments of the enclosing types, then the type's own.
    fn all_params(&self, t: Id) -> Vec<Id> {
        match self.node(t) {
            Node::Class { outer, args, .. } => {
                let mut params = outer.map_or_else(Vec::new, |outer| self.all_params(outer));
                params.extend(args.iter());
                params
            }
            _ => vec![],
        }
    }

    fn class_name(&self, t: Id) -> Option<&ClassRef> {
        match self.node(t) {
            Node::Class { name, .. } => Some(name),
            _ => None,
        }
    }

    fn flags(&self, t: Id) -> u16 {
        self.class_name(t)
            .and_then(|name| self.class(name))
            .map_or(0, |class| class.flags)
    }

    fn interface(&self, t: Id) -> bool {
        self.flags(t) & INTERFACE != 0
    }

    fn variable(&self, t: Id) -> bool {
        matches!(self.node(t), Node::Variable(_) | Node::Captured { .. })
    }

    fn raw(&mut self, t: Id) -> bool {
        let Some(name) = self.class_name(t).cloned() else {
            return false;
        };
        self.all_params(t).is_empty()
            && self.declaration(&name).is_some_and(|declaration| {
                !self.all_params(self.declarations[declaration].ty).is_empty()
            })
    }

    fn upper(&mut self, t: Id) -> Id {
        let (Node::Variable(upper) | Node::Captured { upper, .. }) = self.node(t) else {
            return t;
        };
        let upper = match upper.clone() {
            Upper::Known(upper) => return upper,
            Upper::Formal(name, index) => {
                self.formal_bound(&name, index).unwrap_or(self.object)
            }
            Upper::Declared(ty) => self.read(&ty),
        };
        // A variable bounded by itself has an erroneous bound.
        self.set_upper(t, self.error);
        let mut last = upper;
        while last != t && matches!(self.node(last), Node::Variable(_)) {
            last = self.upper(last);
        }
        let upper = if last == t { self.error } else { upper };
        self.set_upper(t, upper);
        upper
    }

    fn set_upper(&mut self, t: Id, bound: Id) {
        if let Node::Variable(upper) | Node::Captured { upper, .. } = &mut self.nodes[t.0 as usize]
        {
            *upper = Upper::Known(bound);
        }
    }

    fn wildcard(&self, t: Id) -> Option<(Wild, Id, Option<Id>)> {
        match self.node(t) {
            Node::Wildcard {
                kind,
                bound,
                formal,
            } => Some((*kind, *bound, *formal)),
            _ => None,
        }
    }

    /// javac's `Type.isUnbound`.
    fn unbound(&self, t: Id) -> bool {
        match self.wildcard(t) {
            Some((Wild::Unbound, ..)) => true,
            Some((Wild::Extends, bound, _)) => bound == self.object,
            _ => false,
        }
    }

    fn wild_upper(&mut self, t: Id) -> Id {
        match self.wildcard(t) {
            Some((Wild::Extends, bound, _)) => self.wild_upper(bound),
            Some((_, _, Some(formal))) => self.upper(formal),
            Some(_) => self.object,
            None => t,
        }
    }

    fn wild_lower(&self, t: Id) -> Id {
        match self.wildcard(t) {
            Some((Wild::Super, bound, _)) => self.wild_lower(bound),
            Some(_) => self.null,
            None => t,
        }
    }

    fn captured_upper(&mut self, mut t: Id) -> Id {
        for _ in 0..DEPTH_LIMIT {
            if !matches!(self.node(t), Node::Captured { .. }) {
                break;
            }
            t = self.upper(t);
        }
        t
    }

    fn captured_lower(&self, mut t: Id) -> Id {
        while let Node::Captured { lower, .. } = self.node(t) {
            t = *lower;
        }
        t
    }

    fn erasure(&mut self, t: Id) -> Id {
        match self.node(t).clone() {
            Node::Class { name, .. } => self.plain_class(&name),
            Node::Array(element) => {
                let erased = self.erasure(element);
                if erased == element {
                    t
                } else {
                    self.add(Node::Array(erased))
                }
            }
            Node::Compound(_, erasure) => erasure,
            Node::Variable(_) | Node::Captured { .. } => {
                if !self.enter() {
                    return self.object;
                }
                let upper = self.upper(t);
                let erased = self.erasure(upper);
                self.depth -= 1;
                erased
            }
            Node::Wildcard { .. } => {
                let upper = self.wild_upper(t);
                self.erasure(upper)
            }
            _ => t,
        }
    }

    /// javac's `Type.contains`.
    fn mentions(&self, t: Id, variable: Id) -> bool {
        t == variable
            || match self.node(t) {
                Node::Class { outer, args, .. } => {
                    outer.is_some_and(|outer| self.mentions(outer, variable))
                        || args.iter().any(|&arg| self.mentions(arg, variable))
                }
                Node::Array(element) => self.mentions(*element, variable),
                Node::Compound(bounds, _) => bounds.iter().any(|&b| self.mentions(b, variable)),
                Node::Wildcard { kind, bound, .. } => {
                    *kind != Wild::Unbound && self.mentions(*bound, variable)
                }
                _ => false,
            }
    }

    fn link(&mut self, t: Id, variable: Id) {
        if let Node::Wildcard { formal, .. } = &mut self.nodes[t.0 as usize] {
            *formal = Some(variable);
        }
    }

    fn subst(&mut self, t: Id, from: &[Id], to: &[Id]) -> Id {
        let count = from.len().min(to.len());
        let (from, to) = (&from[from.len() - count..], &to[to.len() - count..]);
        let map = |s: &mut Self, ids: &[Id]| -> Vec<Id> {
            ids.iter().map(|&id| s.subst(id, from, to)).collect()
        };
        match self.node(t).clone() {
            Node::Variable(_) | Node::Captured { .. } => {
                let Some(index) = from.iter().position(|&f| f == t) else {
                    return t;
                };
                self.link(to[index], t);
                to[index]
            }
            Node::Class {
                name,
                outer,
                args,
                erased,
            } => {
                let new_outer = outer.map(|outer| self.subst(outer, from, to));
                let new_args = map(self, &args);
                if new_outer == outer && new_args[..] == args[..] {
                    return t;
                }
                self.add(Node::Class {
                    name,
                    outer: new_outer,
                    args: new_args.into(),
                    erased,
                })
            }
            Node::Array(element) => {
                let new = self.subst(element, from, to);
                if new == element {
                    t
                } else {
                    self.add(Node::Array(new))
                }
            }
            Node::Compound(bounds, _) => {
                let new = map(self, &bounds);
                if new[..] == bounds[..] {
                    t
                } else {
                    self.compound(new)
                }
            }
            Node::Wildcard {
                kind,
                bound,
                formal,
            } => {
                if kind == Wild::Unbound {
                    return t;
                }
                let mut new = self.subst(bound, from, to);
                if new == bound {
                    return t;
                }
                if kind == Wild::Extends
                    && matches!(self.wildcard(new), Some((Wild::Extends | Wild::Unbound, ..)))
                {
                    new = self.wild_upper(new);
                }
                self.add(Node::Wildcard {
                    kind,
                    bound: new,
                    formal,
                })
            }
            _ => t,
        }
    }

    fn capture(&mut self, t: Id) -> Id {
        let Node::Class {
            name, outer, args, ..
        } = self.node(t).clone()
        else {
            return t;
        };
        let mut captured_outer = outer.map(|outer| self.capture(outer));
        // javac's `memberType` finds no enclosing type for a local class.
        if captured_outer != outer
            && self.class(&name).is_some_and(|class| class.local.is_some())
            && let Some(declaration) = self.declaration(&name)
            && let Node::Class { outer, .. } = self.node(self.declarations[declaration].ty)
        {
            captured_outer = *outer;
        }
        if !args.iter().any(|&arg| self.wildcard(arg).is_some()) {
            if captured_outer == outer {
                return t;
            }
            return self.add(Node::Class {
                name,
                outer: captured_outer,
                args,
                erased: false,
            });
        }
        let Some(declaration) = self.declaration(&name) else {
            return t;
        };
        let formals = self.arguments(self.declarations[declaration].ty);
        let mut fresh: Vec<Id> = vec![];
        for &arg in args.iter() {
            let id = match self.wildcard(arg) {
                Some((kind, bound, _)) => self.add(Node::Captured {
                    upper: Upper::Known(if kind == Wild::Extends {
                        bound
                    } else {
                        self.object
                    }),
                    lower: self.null,
                    wildcard: arg,
                }),
                None => arg,
            };
            fresh.push(id);
        }
        let variables = fresh.clone();
        // Each variable gets its own bounds in turn; the ones before it see only the wildcard's.
        for (i, &arg) in args.iter().enumerate() {
            let (Some((kind, bound, _)), Some(&formal)) = (self.wildcard(arg), formals.get(i))
            else {
                continue;
            };
            let upper = self.upper(formal);
            let mut upper = self.subst(upper, &formals, &variables);
            if kind == Wild::Extends {
                upper = self.glb(bound, upper);
            }
            self.set_upper(variables[i], upper);
            if kind == Wild::Super
                && let Node::Captured { lower, .. } = &mut self.nodes[variables[i].0 as usize]
            {
                *lower = bound;
            }
            if kind == Wild::Super
                && upper != self.error
                && bound != self.error
                && self.same(upper, bound)
            {
                fresh[i] = upper;
            }
        }
        self.add(Node::Class {
            name,
            outer: captured_outer,
            args: fresh.into(),
            erased: false,
        })
    }

    // Supertypes

    fn as_super(&mut self, t: Id, target: &str) -> Option<Id> {
        if target == "java/lang/Object" {
            return Some(self.object);
        }
        self.as_super_in(t, target, &mut vec![])
    }

    fn as_super_in(&mut self, t: Id, target: &str, seen: &mut Vec<Id>) -> Option<Id> {
        match self.node(t).clone() {
            Node::Class { name, .. } => {
                if name == *target {
                    return Some(t);
                }
                if !self.classes.is_subtype(&name, target).unwrap_or(false) {
                    return None;
                }
            }
            Node::Compound(..) => {}
            Node::Array(_) => {
                return matches!(target, "java/lang/Cloneable" | "java/io/Serializable")
                    .then(|| self.plain_class(&target.into()));
            }
            Node::Variable(_) | Node::Captured { .. } => {
                if seen.contains(&t) {
                    return None;
                }
                seen.push(t);
                let upper = self.upper(t);
                return self.as_super_in(upper, target, seen);
            }
            _ => return None,
        }
        if !self.enter() {
            return None;
        }
        let parents = self.parents(t);
        let found = parents.iter().find_map(|&parent| {
            if matches!(self.node(parent), Node::Array(_)) {
                return None;
            }
            self.as_super_in(parent, target, seen)
        });
        self.depth -= 1;
        found
    }

    fn rank(&self, t: Id) -> usize {
        self.class_name(t).map_or(0, |name| {
            hierarchy_rank(self.classes, name, &mut HashMap::default())
        })
    }

    fn symbol(&self, t: Id) -> Symbol<'_> {
        match self.node(t) {
            Node::Class { name, .. } => Symbol::Class(name),
            Node::Array(_) => Symbol::Array,
            _ => Symbol::Node(t),
        }
    }

    /// Adds javac's `closure` of `t`, which keeps the first type of each class.
    fn close(&mut self, t: Id, closure: &mut Vec<Id>) {
        if !self.enter() {
            return;
        }
        if matches!(self.node(t), Node::Compound(..)) {
            for &bound in self.parents(t).iter() {
                self.close(bound, closure);
            }
        } else if !closure.iter().any(|&c| self.symbol(c) == self.symbol(t)) {
            closure.push(t);
            let parents = if self.variable(t) {
                Rc::new([self.upper(t)])
            } else {
                self.parents(t)
            };
            for &parent in parents.iter() {
                self.close(parent, closure);
            }
        }
        self.depth -= 1;
    }

    fn glb(&mut self, t: Id, s: Id) -> Id {
        if self.subtype(t, s, false) {
            return t;
        }
        if self.subtype(s, t, false) {
            return s;
        }
        let mut closure = vec![];
        self.close(t, &mut closure);
        self.close(s, &mut closure);
        closure.sort_by_cached_key(|&c| {
            let name = self.class_name(c);
            (
                !self.variable(c),
                std::cmp::Reverse(self.rank(c)),
                name.map(|name| self.classes.qualified_name(name)),
            )
        });
        let mut skipped: Vec<Id> = vec![];
        let (mut kept, mut interfaces) = (vec![], vec![]);
        for (i, &current) in closure.iter().enumerate() {
            let rest = &closure[i + 1..];
            if skipped.contains(&current)
                || self.variable(current) && rest.iter().any(|&t| self.subtype(t, current, false))
            {
                continue;
            }
            if self.interface(current) {
                interfaces.push(current);
            } else {
                kept.push(current);
            }
            for &t in rest {
                if self.subtype(current, t, false) {
                    skipped.push(t);
                }
            }
        }
        if kept.len() > 1 {
            let mut lowers = vec![];
            kept.retain(|&bound| {
                let lower = self.captured_lower(bound);
                let replace = lower != bound && lower != self.null;
                if replace {
                    lowers.push(lower);
                }
                !replace
            });
            if lowers.is_empty() {
                return self.error;
            }
            if !self.enter() {
                return self.error;
            }
            let mut bounds = kept.into_iter().chain(interfaces).chain(lowers);
            let first = bounds.next().unwrap_or(self.object);
            let result = bounds.fold(first, |glb, bound| {
                if glb == self.error {
                    glb
                } else {
                    self.glb(glb, bound)
                }
            });
            self.depth -= 1;
            return result;
        }
        kept.append(&mut interfaces);
        self.compound(kept)
    }

    // Subtyping, sameness and containment

    fn subtype(&mut self, t: Id, s: Id, capture: bool) -> bool {
        if t == s || t == self.error || s == self.error {
            return true;
        }
        if !self.enter() {
            return false;
        }
        let relation = match capture {
            true => Relation::CapturedSubtype,
            false => Relation::Subtype,
        };
        let result = self.remember(relation, t, s, |r| r.subtype_in(t, s, capture));
        self.depth -= 1;
        result
    }

    fn subtype_in(&mut self, mut t: Id, s: Id, capture: bool) -> bool {
        if let Node::Compound(bounds, _) = self.node(s).clone() {
            return bounds.iter().all(|&bound| self.subtype(t, bound, capture));
        }
        let compound = matches!(self.node(t), Node::Compound(..));
        if capture && !compound {
            t = self.capture(t);
        }
        if !compound {
            let lower = self.captured_lower(self.wild_lower(s));
            if lower != s && lower != self.null {
                return self.subtype(t, lower, false);
            }
        }
        match self.node(t).clone() {
            Node::Primitive(from) => matches!(self.node(s), Node::Primitive(to) if from == *to),
            Node::Null => !matches!(self.node(s), Node::Primitive(_) | Node::Wildcard { .. }),
            Node::Error => true,
            Node::Wildcard { .. } => false,
            Node::Variable(_) | Node::Captured { .. } => {
                let upper = self.upper(t);
                self.subtype(upper, s, false)
            }
            Node::Array(element) => match self.node(s).clone() {
                Node::Array(other) => {
                    if matches!(self.node(element), Node::Primitive(_)) {
                        self.same(element, other)
                    } else {
                        self.subtype(element, other, false)
                    }
                }
                Node::Class { name, .. } => matches!(
                    name.as_str(),
                    "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
                ),
                _ => false,
            },
            Node::Class { .. } | Node::Compound(..) => {
                let Node::Class { name, outer, .. } = self.node(s).clone() else {
                    return self.variable(s) && self.bounded_by(t, s);
                };
                let Some(found) = self.as_super(t, &name) else {
                    return false;
                };
                if self.class_name(found) != Some(&name) {
                    return self.subtype(found, s, false);
                }
                if self.all_params(s).is_empty() {
                    return true;
                }
                if !self.contains_recursive(s, found) {
                    return false;
                }
                match (self.outer(found), outer) {
                    (Some(found), Some(outer)) => self.subtype(found, outer, false),
                    (None, Some(outer)) => self.all_params(outer).is_empty(),
                    _ => true,
                }
            }
        }
    }

    /// Whether the variable `s` is a bound of the intersection or variable `t`.
    fn bounded_by(&mut self, t: Id, s: Id) -> bool {
        if t == s {
            return true;
        }
        if !self.enter() {
            return false;
        }
        let result = match self.node(t).clone() {
            Node::Compound(bounds, _) => bounds.iter().any(|&bound| self.bounded_by(bound, s)),
            Node::Variable(_) | Node::Captured { .. } => {
                let upper = self.upper(t);
                self.bounded_by(upper, s)
            }
            _ => false,
        };
        self.depth -= 1;
        result
    }

    fn outer(&self, t: Id) -> Option<Id> {
        match self.node(t) {
            Node::Class { outer, .. } => *outer,
            _ => None,
        }
    }

    fn active(&mut self, pairs: &[(Id, Id)], t: Id, s: Id) -> bool {
        pairs
            .iter()
            .any(|&(a, b)| a == t && b == s || self.same(a, t) && self.same(b, s))
    }

    fn contains_recursive(&mut self, t: Id, s: Id) -> bool {
        let pairs = std::mem::take(&mut self.containing);
        let active = self.active(&pairs.pairs, t, s);
        self.containing = pairs;
        if active {
            let rewritten = self.rewrite_supers(s);
            return self.contains_all(&self.arguments(t), &self.arguments(rewritten));
        }
        self.containing.pairs.push((t, s));
        let result = self.contains_all(&self.arguments(t), &self.arguments(s));
        self.containing.pop();
        result
    }

    fn rewrite_supers(&mut self, t: Id) -> Id {
        let args = self.all_params(t);
        let Some(name) = self.class_name(t).cloned().filter(|_| !args.is_empty()) else {
            return t;
        };
        if !self.enter() {
            return t;
        }
        let mut changed = false;
        let mut rewritten = vec![];
        for arg in args {
            let s = self.rewrite_supers(arg);
            let (kind, bound) = if matches!(self.wildcard(s), Some((Wild::Super, ..))) {
                (Wild::Unbound, self.object)
            } else if s != arg {
                (Wild::Extends, self.wild_upper(s))
            } else {
                rewritten.push(s);
                continue;
            };
            changed = true;
            rewritten.push(self.add(Node::Wildcard {
                kind,
                bound,
                formal: None,
            }));
        }
        self.depth -= 1;
        match self.declaration(&name) {
            Some(declaration) if changed => {
                let declared = self.declarations[declaration].ty;
                let formals = self.all_params(declared);
                self.subst(declared, &formals, &rewritten)
            }
            _ => t,
        }
    }

    fn contains_all(&mut self, ts: &[Id], ss: &[Id]) -> bool {
        ts.len() == ss.len() && ts.iter().zip(ss).all(|(&t, &s)| self.contains(t, s))
    }

    /// Whether the argument `t` contains `s`.
    fn contains(&mut self, t: Id, s: Id) -> bool {
        let Some((kind, bound, _)) = self.wildcard(t) else {
            return self.same(t, s);
        };
        let same_wildcard = |r: &Self, w: Id| {
            matches!(r.wildcard(w), Some((k, b, _)) if k == kind && b == bound)
        };
        if same_wildcard(self, s)
            || matches!(self.node(s), Node::Captured { wildcard, .. } if same_wildcard(self, *wildcard))
        {
            return true;
        }
        (kind != Wild::Super || {
            let (lower, other) = (self.wild_lower(t), self.wild_lower(s));
            self.subtype(lower, other, false)
        }) && (kind != Wild::Extends || {
            let (upper, other) = (self.wild_upper(t), self.wild_upper(s));
            self.subtype(other, upper, false)
        })
    }

    fn equivalent(&mut self, t: Id, s: Id) -> bool {
        self.same(t, s) || self.contains(t, s) && self.contains(s, t)
    }

    fn same(&mut self, t: Id, s: Id) -> bool {
        if t == s || t == self.error || s == self.error {
            return true;
        }
        if !self.enter() {
            return false;
        }
        let result = self.remember(Relation::Same, t, s, |r| r.same_in(t, s));
        self.depth -= 1;
        result
    }

    fn same_in(&mut self, t: Id, s: Id) -> bool {
        let super_bound = matches!(self.wildcard(s), Some((Wild::Super, ..)));
        match self.node(t).clone() {
            Node::Primitive(a) => matches!(self.node(s), Node::Primitive(b) if a == *b),
            Node::Null => false,
            Node::Error => true,
            Node::Variable(_) | Node::Captured { .. } => {
                super_bound && {
                    let upper = self.wild_upper(s);
                    self.same(t, upper)
                }
            }
            Node::Wildcard { kind, bound, .. } => {
                let Some((other, other_bound, _)) = self.wildcard(s) else {
                    return false;
                };
                (kind == other || kind != Wild::Super && other != Wild::Super)
                    && self.same(bound, other_bound)
            }
            Node::Array(a) => match self.node(s) {
                Node::Array(b) => {
                    let b = *b;
                    self.equivalent(a, b)
                }
                _ => false,
            },
            Node::Class { .. } | Node::Compound(..) if super_bound => {
                let (upper, lower) = (self.wild_upper(s), self.wild_lower(s));
                self.same(t, upper) && self.same(t, lower)
            }
            Node::Compound(a, _) => {
                let Node::Compound(b, _) = self.node(s).clone() else {
                    return false;
                };
                a.len() == b.len()
                    && a.iter().all(|&a| {
                        let mut others = b.iter();
                        others.any(|&b| {
                            self.symbol(a) == self.symbol(b) && self.same(a, b)
                        })
                    })
            }
            Node::Class {
                name, outer, args, ..
            } => {
                let Node::Class {
                    name: other_name,
                    outer: other_outer,
                    args: other_args,
                    ..
                } = self.node(s).clone()
                else {
                    return false;
                };
                name == other_name
                    && args.len() == other_args.len()
                    && match (outer, other_outer) {
                        (Some(a), Some(b)) => self.same(a, b),
                        (Some(a), None) | (None, Some(a)) => self.all_params(a).is_empty(),
                        (None, None) => true,
                    }
                    && args
                        .iter()
                        .zip(other_args.iter())
                        .all(|(&a, &b)| self.equivalent(a, b))
            }
        }
    }

    fn subtype_unchecked(&mut self, t: Id, s: Id, capture: bool) -> bool {
        if let (Node::Array(a), Node::Array(b)) = (self.node(t), self.node(s)) {
            let (a, b) = (*a, *b);
            if !matches!(self.node(a), Node::Primitive(_)) {
                return self.subtype_unchecked(a, b, false);
            }
            return self.same(a, b);
        }
        if self.subtype(t, s, capture) {
            return true;
        }
        if !self.enter() {
            return false;
        }
        let result = if self.variable(t) {
            let upper = self.upper(t);
            self.subtype_unchecked(upper, s, false)
        } else if let Some(name) = self.class_name(s).cloned()
            && !self.raw(s)
            && let Some(found) = self.as_super(t, &name)
            && self.raw(found)
        {
            if self.reifiable(s) {
                self.quiet |= self.silent == 0;
            } else {
                self.warn();
            }
            true
        } else {
            false
        };
        self.depth -= 1;
        result
    }

    fn reifiable(&self, t: Id) -> bool {
        match self.node(t) {
            Node::Class { .. } => self.all_params(t).iter().all(|&arg| self.unbound(arg)),
            Node::Array(element) => self.reifiable(*element),
            Node::Compound(..) | Node::Variable(_) | Node::Captured { .. } => false,
            _ => true,
        }
    }

    // Casts

    fn warn(&mut self) {
        self.unchecked |= self.silent == 0;
    }

    fn castable_silently(&mut self, t: Id, s: Id) -> bool {
        self.silent += 1;
        let result = self.castable(t, s);
        self.silent -= 1;
        result
    }

    /// Whether a value of type `from` can be cast to `to`, and whether with an unchecked warning.
    /// With `capture`, `from` is the type of an expression that javac captures.
    pub(crate) fn cast(&mut self, from: &Type, to: &Type, capture: bool) -> Option<bool> {
        let (mut from, to) = (self.read(from), self.read(to));
        if capture {
            from = self.capture(from);
        }
        self.unchecked = false;
        self.quiet = false;
        self.castable(from, to).then_some(self.unchecked)
    }

    /// Whether a pattern of type `to` is not safe for a value of type `from` that it can match.
    pub(crate) fn unsafe_pattern(&mut self, from: &Type, to: &Type) -> bool {
        self.cast(from, to, false)
            .is_some_and(|unchecked| unchecked || self.quiet)
    }

    /// Reference types only, or array elements.
    fn castable(&mut self, t: Id, s: Id) -> bool {
        if t == s || t == self.error || s == self.error {
            return true;
        }
        if !self.enter() {
            return true;
        }
        let relation = match self.silent {
            0 => Relation::Castable,
            _ => Relation::SilentlyCastable,
        };
        let result = self.remember(relation, t, s, |r| {
            r.castable_in(t, s) && !r.sealed_apart(t, s)
        });
        self.depth -= 1;
        result
    }

    fn sealed_apart(&self, t: Id, s: Id) -> bool {
        let class = |t| self.class_name(t).and_then(|name| self.class(name));
        let (Some(a), Some(b)) = (class(t), class(s)) else {
            return false;
        };
        let sealed = |c: &Class| matches!(c.sealing, Sealing::Sealed(_));
        let unusable = |c: &Class| self.classes.pass_supertypes(&c.name).unwrap_or(false);
        (sealed(a) || sealed(b))
            && disjoint_classes(self.classes, a, b).unwrap_or(false)
            // javac stops at an unusable supertype before it compares the hierarchies.
            && !unusable(a)
            && !unusable(b)
    }

    fn castable_in(&mut self, t: Id, s: Id) -> bool {
        match self.node(t).clone() {
            Node::Primitive(_) => self.same(t, s),
            Node::Null => self.subtype(t, s, true),
            Node::Error => true,
            Node::Wildcard { .. } => {
                let upper = self.wild_upper(t);
                self.castable(upper, s)
            }
            Node::Variable(_) | Node::Captured { .. } => {
                if s == self.null {
                    return true;
                }
                if self.variable(s) && self.subtype(t, s, true) {
                    return true;
                }
                let upper = self.upper(t);
                if !self.variable(s) {
                    return self.castable(upper, s);
                }
                let castable = self.castable_silently(upper, s);
                if castable {
                    self.warn();
                }
                castable
            }
            Node::Array(element) => match self.node(s).clone() {
                Node::Null => true,
                Node::Variable(_) | Node::Captured { .. } => {
                    let castable = self.castable_silently(s, t);
                    if castable {
                        self.warn();
                    }
                    castable
                }
                Node::Class { .. } | Node::Compound(..) => self.subtype(t, s, true),
                Node::Array(other) => self.castable(element, other),
                _ => false,
            },
            Node::Class { .. } | Node::Compound(..) => self.class_castable(t, s),
        }
    }

    fn class_castable(&mut self, t: Id, s: Id) -> bool {
        if s == self.null {
            return true;
        }
        if self.variable(s) {
            let upper = self.upper(s);
            let castable = self.castable_silently(t, upper);
            if castable {
                self.warn();
            }
            return castable;
        }
        for (compound, reverse) in [(t, false), (s, true)] {
            if let Node::Compound(bounds, _) = self.node(compound).clone() {
                return self.compound_castable(&bounds, if reverse { t } else { s }, reverse);
            }
        }
        let Node::Class { name: from, .. } = self.node(t).clone() else {
            return false;
        };
        let to = match self.node(s).clone() {
            Node::Class { name, .. } => name,
            Node::Array(_) => {
                let castable = matches!(
                    from.as_str(),
                    "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
                );
                if castable && !self.reifiable(s) {
                    self.warn();
                }
                return castable;
            }
            _ => return false,
        };
        let upcast = self.classes.is_subtype(&from, &to).unwrap_or(false);
        if upcast || self.classes.is_subtype(&to, &from).unwrap_or(false) {
            return self.hierarchy_castable(t, s, upcast);
        }
        if (self.flags(t) | self.flags(s)) & INTERFACE == 0 {
            return false;
        }
        if (self.flags(t) | self.flags(s)) & FINAL != 0 {
            return self.final_side_castable(t, s);
        }
        self.side_castable(t, s)
    }

    fn compound_castable(&mut self, bounds: &[Id], other: Id, reverse: bool) -> bool {
        let outer = (self.unchecked, self.quiet);
        for &bound in bounds {
            // javac resets the warning for each bound.
            (self.unchecked, self.quiet) = (false, false);
            let castable = if reverse {
                self.castable(other, bound)
            } else {
                self.castable(bound, other)
            };
            if !castable {
                (self.unchecked, self.quiet) = outer;
                return false;
            }
        }
        self.unchecked |= self.quiet || outer.0;
        self.quiet = outer.1;
        true
    }

    fn hierarchy_castable(&mut self, t: Id, s: Id, upcast: bool) -> bool {
        if self.raw(s) {
            return true;
        }
        if self.raw(t) {
            if !self.unbounded(s) {
                self.warn();
            }
            return true;
        }
        let (a, b) = if upcast { (t, s) } else { (s, t) };
        let Some(name) = self.class_name(a).cloned() else {
            return false;
        };
        for variables in [false, true] {
            let low = self.rewrite(b, false, variables);
            let Some(low) = self.as_sub(low, &name) else {
                continue;
            };
            let high = self.rewrite(b, true, variables);
            let Some(high) = self.as_sub(high, &name) else {
                continue;
            };
            let a_high = self.rewrite(a, true, variables);
            let a_low = self.rewrite(a, false, variables);
            let apart = [(a_high, high), (a_high, low), (a_low, high), (a_low, low)]
                .into_iter()
                .any(|(x, y)| self.disjoint_all(&self.all_params(x), &self.all_params(y)));
            if !apart {
                if if upcast {
                    self.gives_warning(a, b)
                } else {
                    self.gives_warning(b, a)
                } {
                    self.warn();
                }
                return true;
            }
            break;
        }
        // javac passes no warner along for a reifiable target.
        let silent = usize::from(self.reifiable(s));
        self.silent += silent;
        let result = self.subtype_unchecked(a, b, true);
        self.silent -= silent;
        result
    }

    fn unbounded(&mut self, t: Id) -> bool {
        let Some(name) = self.class_name(t).cloned() else {
            return true;
        };
        let Some(declaration) = self.declaration(&name) else {
            return true;
        };
        let formals = self.all_params(self.declarations[declaration].ty);
        let args = self.all_params(t);
        formals.iter().zip(args).all(|(&formal, arg)| {
            let wildcard = self.add(Node::Wildcard {
                kind: Wild::Unbound,
                bound: self.object,
                formal: Some(formal),
            });
            self.contains(arg, wildcard)
        })
    }

    fn gives_warning(&mut self, from: Id, to: Id) -> bool {
        let bounds = match self.node(to).clone() {
            Node::Compound(bounds, _) => bounds,
            _ => Rc::new([to]),
        };
        bounds.iter().any(|&bound| {
            let Some(name) = self.class_name(bound).cloned() else {
                return false;
            };
            let sub = self.as_sub(from, &name);
            let params = self.all_params(bound);
            !params.is_empty()
                && !self.unbounded(bound)
                && !self.subtype(from, bound, true)
                && !sub.is_some_and(|sub| self.contains_all(&params, &self.all_params(sub)))
        })
    }

    fn super_closure(
        &mut self,
        t: Id,
        below: &ClassRef,
        closure: &mut Vec<Id>,
        seen: &mut HashSet<ClassRef>,
    ) {
        for &parent in self.parents(t).iter() {
            let Some(name) = self.class_name(parent).cloned() else {
                continue;
            };
            if !self.interface(parent) {
                continue;
            }
            if self.classes.is_subtype(below, &name).unwrap_or(false) {
                if !closure.iter().any(|&c| self.class_name(c) == Some(&name)) {
                    closure.push(parent);
                }
            } else if seen.insert(name) {
                self.super_closure(parent, below, closure, seen);
            }
        }
    }

    fn side_castable(&mut self, t: Id, s: Id) -> bool {
        let reverse = !self.interface(s);
        let (from, to) = if reverse { (s, t) } else { (t, s) };
        let Some(below) = self.class_name(from).cloned() else {
            return false;
        };
        if let Some(interface) = self.class_name(to) {
            // A supertype that cannot be loaded is reported after the cast.
            let _ = self.classes.pass_supertypes(interface);
        }
        let mut common = vec![];
        self.super_closure(to, &below, &mut common, &mut HashSet::default());
        let mut warn = common.is_empty();
        for other in common {
            let name = self.class_name(other).cloned();
            let Some(own) = name.and_then(|name| self.as_super(from, &name)) else {
                return false;
            };
            if self.disjoint_all(&self.arguments(own), &self.arguments(other)) {
                return false;
            }
            warn = warn
                || if reverse {
                    self.gives_warning(other, own)
                } else {
                    self.gives_warning(own, other)
                };
        }
        if warn && !self.reifiable(s) {
            self.warn();
        }
        true
    }

    fn final_side_castable(&mut self, t: Id, s: Id) -> bool {
        let reverse = !self.interface(s);
        let (from, to) = if reverse { (s, t) } else { (t, s) };
        let name = self.class_name(to).cloned();
        let Some(own) = name.and_then(|name| self.as_super(from, &name)) else {
            return false;
        };
        if self.disjoint_all(&self.arguments(own), &self.arguments(to)) {
            return false;
        }
        if !self.reifiable(s)
            && if reverse {
                self.gives_warning(to, own)
            } else {
                self.gives_warning(own, to)
            }
        {
            self.warn();
        }
        true
    }

    fn as_sub(&mut self, t: Id, name: &ClassRef) -> Option<Id> {
        if t == self.error || self.class_name(t) == Some(name) {
            return Some(t);
        }
        let target = self.class_name(t)?.clone();
        let declaration = self.declaration(name)?;
        let declared = self.declarations[declaration].ty;
        let base = self.as_super(declared, &target)?;
        let (mut from, mut to) = (vec![], vec![]);
        if !self.adapt(base, t, &mut from, &mut to, &mut vec![]) {
            return None;
        }
        let found = self.subst(declared, &from, &to);
        if !self.subtype(found, t, true) {
            return None;
        }
        let open: Vec<Id> = self
            .all_params(declared)
            .into_iter()
            .filter(|&formal| self.mentions(found, formal) && !self.mentions(t, formal))
            .collect();
        if open.is_empty() {
            return Some(found);
        }
        if self.raw(t) {
            return Some(self.erasure(found));
        }
        let wildcards: Vec<Id> = open
            .iter()
            .map(|&formal| {
                self.add(Node::Wildcard {
                    kind: Wild::Unbound,
                    bound: self.object,
                    formal: Some(formal),
                })
            })
            .collect();
        Some(self.subst(found, &open, &wildcards))
    }

    /// Finds what the variables in `source` stand for in `target`. False if there is no answer.
    fn adapt(
        &mut self,
        source: Id,
        target: Id,
        from: &mut Vec<Id>,
        to: &mut Vec<Id>,
        active: &mut Vec<(Id, Id)>,
    ) -> bool {
        if self.active(active, source, target) {
            return true;
        }
        active.push((source, target));
        let result = self.adapt_in(source, target, from, to, active);
        active.pop();
        result
    }

    fn adapt_in(
        &mut self,
        source: Id,
        target: Id,
        from: &mut Vec<Id>,
        to: &mut Vec<Id>,
        active: &mut Vec<(Id, Id)>,
    ) -> bool {
        match (self.node(source).clone(), self.node(target).clone()) {
            (Node::Class { .. }, Node::Class { .. }) => {
                let (sources, targets) = (self.all_params(source), self.all_params(target));
                sources.len() != targets.len()
                    || sources
                        .into_iter()
                        .zip(targets)
                        .all(|(s, t)| self.adapt(s, t, from, to, active))
            }
            (Node::Array(s), Node::Array(t)) => self.adapt(s, t, from, to, active),
            (Node::Wildcard { kind, .. }, _) => {
                let (s, t) = if kind == Wild::Super {
                    (self.wild_lower(source), self.wild_lower(target))
                } else {
                    (self.wild_upper(source), self.wild_upper(target))
                };
                self.adapt(s, t, from, to, active)
            }
            (Node::Variable(_) | Node::Captured { .. }, _) => {
                let Some(index) = from.iter().position(|&f| f == source) else {
                    from.push(source);
                    to.push(target);
                    return true;
                };
                let known = to[index];
                let bounds = |r: &Self, t| match r.wildcard(t) {
                    Some((kind, ..)) => (kind != Wild::Extends, kind != Wild::Super),
                    None => (false, false),
                };
                let (known_bounds, bounds) = (bounds(self, known), bounds(self, target));
                if known_bounds.0 && bounds.0 {
                    let (a, b) = (self.wild_lower(known), self.wild_lower(target));
                    if self.subtype(a, b, true) {
                        to[index] = target;
                    }
                } else if known_bounds.1 && bounds.1 {
                    let (a, b) = (self.wild_upper(known), self.wild_upper(target));
                    if !self.subtype(a, b, true) {
                        to[index] = target;
                    }
                } else if !self.same(known, target) {
                    return false;
                }
                true
            }
            _ => true,
        }
    }

    // Disjointness

    fn disjoint_all(&mut self, ts: &[Id], ss: &[Id]) -> bool {
        ts.iter().zip(ss).any(|(&t, &s)| self.disjoint(t, s))
    }

    fn disjoint(&mut self, t: Id, s: Id) -> bool {
        if t == self.error || s == self.error {
            return false;
        }
        let Some((kind, bound, _)) = self.wildcard(t) else {
            if self.wildcard(s).is_some() {
                return self.disjoint(s, t);
            }
            return self.never_subtype_recursive(t, s) || self.never_subtype_recursive(s, t);
        };
        if self.unbound(t) {
            return false;
        }
        let Some((other, ..)) = self.wildcard(s) else {
            return if kind == Wild::Extends {
                self.never_subtype_recursive(s, bound)
            } else {
                self.never_subtype_recursive(bound, s)
            };
        };
        if self.unbound(s) {
            return false;
        }
        match (kind, other) {
            (Wild::Extends, Wild::Extends) => {
                let upper = self.wild_upper(s);
                !self.castable_recursive(bound, upper)
            }
            (Wild::Extends, Wild::Super) => {
                let lower = self.wild_lower(s);
                self.never_subtype_recursive(lower, bound)
            }
            (Wild::Super, Wild::Extends) => {
                let upper = self.wild_upper(s);
                self.never_subtype_recursive(bound, upper)
            }
            _ => false,
        }
    }

    fn guarded(&mut self, t: Id, s: Id, check: impl FnOnce(&mut Self) -> bool) -> Option<bool> {
        let pairs = std::mem::take(&mut self.disjoint);
        let active = self.active(&pairs.pairs, t, s);
        self.disjoint = pairs;
        if active {
            return None;
        }
        self.disjoint.pairs.push((t, s));
        let result = check(self);
        self.disjoint.pop();
        Some(result)
    }

    fn castable_recursive(&mut self, t: Id, s: Id) -> bool {
        self.guarded(t, s, |r| r.castable_silently(t, s))
            .unwrap_or(true)
    }

    fn never_subtype_recursive(&mut self, t: Id, s: Id) -> bool {
        self.guarded(t, s, |r| r.never_subtype(t, s))
            .unwrap_or(false)
    }

    /// javac's `notSoftSubtype`: no instantiation of the variables makes `t` a subtype of `s`.
    fn never_subtype(&mut self, t: Id, mut s: Id) -> bool {
        if t == s {
            return false;
        }
        if self.variable(t) {
            let (upper, relaxed) = (self.upper(t), self.relax(s));
            return !self.castable_silently(upper, relaxed);
        }
        if self.wildcard(s).is_none() {
            s = self.captured_upper(s);
        }
        let relaxed = self.relax(s);
        !self.subtype(t, relaxed, true)
    }

    fn relax(&mut self, mut t: Id) -> Id {
        if !self.variable(t) {
            return t;
        }
        for _ in 0..DEPTH_LIMIT {
            if !self.variable(t) {
                break;
            }
            t = self.upper(t);
        }
        self.rewrite(t, true, true)
    }

    /// javac's `rewriteQuantifiers`: captured variables, and with `variables` all others too, become
    /// wildcards with their `high` or low bound.
    fn rewrite(&mut self, t: Id, high: bool, variables: bool) -> Id {
        Rewriter {
            high,
            variables,
            seen: (self.classes.compiler_level >= 23).then(Vec::new),
            known: HashMap::default(),
        }
        .visit(self, t)
    }

    // Bounds

    /// The index of the first type argument of `ty` outside its bound, javac's
    /// `Check.firstIncompatibleTypeArg`.
    pub(crate) fn first_incompatible(&mut self, ty: &Type) -> Option<usize> {
        let t = self.read(ty);
        let name = self.class_name(t)?.clone();
        let declaration = self.declaration(&name)?;
        let declared = self.declarations[declaration].ty;
        let (formals, own) = (self.all_params(declared), self.arguments(declared));
        let (actuals, args) = (self.all_params(t), self.arguments(t));
        let bounds: Vec<Id> = own
            .iter()
            .map(|&formal| {
                let upper = self.upper(formal);
                self.subst(upper, &formals, &actuals)
            })
            .collect();
        // javac has checked the bounds of the type variables in scope.
        let mut checked = vec![];
        for &arg in &actuals {
            self.check_bounds_of(arg, &mut checked);
        }
        let captured = self.link_arguments(t, &formals);
        for (index, (&arg, &bound)) in args.iter().zip(&bounds).enumerate() {
            if !self.erroneous_argument(arg) && !self.erroneous(bound) && !self.within_bound(arg, bound) {
                return Some(index);
            }
        }
        let captured_args = self.arguments(captured);
        (0..args.len().min(bounds.len())).find(|&i| {
            self.variable(captured_args[i])
                && self.upper(captured_args[i]) == self.error
                && !self.erroneous(bounds[i])
                && !self.erroneous_argument(args[i])
        })
    }

    /// Gives the wildcards of `t` the formals of the whole type in order, those of the enclosing
    /// types first, with the captured arguments in their bounds. Returns the captured type.
    fn link_arguments(&mut self, t: Id, formals: &[Id]) -> Id {
        let captured = self.capture(t);
        let captured_params = self.all_params(captured);
        for (&arg, &formal) in self.arguments(t).iter().zip(formals) {
            if self.wildcard(arg).is_some() {
                let upper = self.upper(formal);
                let upper = self.subst(upper, formals, &captured_params);
                let variable = self.add(Node::Variable(Upper::Known(upper)));
                self.link(arg, variable);
            }
        }
        captured
    }

    /// Links the wildcards in the bounds of the type variables that `t` mentions, as an earlier
    /// `firstIncompatibleTypeArg` of those bounds does in javac.
    fn check_bounds_of(&mut self, t: Id, checked: &mut Vec<Id>) {
        match self.node(t).clone() {
            Node::Variable(_) if !checked.contains(&t) => {
                checked.push(t);
                let upper = self.upper(t);
                self.link_checked(upper, checked);
            }
            Node::Class { .. } => {
                for arg in self.all_params(t) {
                    self.check_bounds_of(arg, checked);
                }
            }
            Node::Array(element) => self.check_bounds_of(element, checked),
            Node::Wildcard { bound, .. } => self.check_bounds_of(bound, checked),
            _ => {}
        }
    }

    fn link_checked(&mut self, t: Id, checked: &mut Vec<Id>) {
        match self.node(t).clone() {
            Node::Class { name, .. } => {
                if let Some(declaration) = self.declaration(&name) {
                    let formals = self.all_params(self.declarations[declaration].ty);
                    self.link_arguments(t, &formals);
                }
                for arg in self.all_params(t) {
                    self.link_checked(arg, checked);
                }
            }
            Node::Compound(bounds, _) => {
                bounds.iter().for_each(|&bound| self.link_checked(bound, checked));
            }
            Node::Array(element) => self.link_checked(element, checked),
            Node::Wildcard { bound, .. } => self.link_checked(bound, checked),
            Node::Variable(_) => self.check_bounds_of(t, checked),
            _ => {}
        }
    }

    /// javac's `isTypeArgErroneous`.
    fn erroneous_argument(&mut self, mut t: Id) -> bool {
        for _ in 0..DEPTH_LIMIT {
            t = match self.node(t).clone() {
                Node::Wildcard { bound, .. } => bound,
                Node::Captured { lower, .. } if self.erroneous(lower) => return true,
                Node::Variable(_) | Node::Captured { .. } => self.upper(t),
                _ => return self.erroneous(t),
            };
        }
        false
    }

    fn erroneous(&self, t: Id) -> bool {
        t == self.error
            || match self.node(t) {
                Node::Class { outer, args, .. } => {
                    outer.is_some_and(|outer| self.erroneous(outer))
                        || args.iter().any(|&arg| self.erroneous(arg))
                }
                Node::Array(element) => self.erroneous(*element),
                Node::Wildcard { bound, .. } => self.erroneous(*bound),
                _ => false,
            }
    }

    /// javac's `Check.checkExtends`.
    fn within_bound(&mut self, arg: Id, bound: Id) -> bool {
        if self.unbound(arg) {
            return true;
        }
        match self.wildcard(arg) {
            None => {
                let arg = self.captured_upper(arg);
                self.subtype(arg, bound, true)
            }
            Some((Wild::Super, ..)) => {
                let lower = self.wild_lower(arg);
                !self.never_subtype(lower, bound)
            }
            Some(_) => {
                let upper = self.wild_upper(arg);
                self.castable_silently(bound, upper)
            }
        }
    }
}

struct Rewriter {
    high: bool,
    variables: bool,
    /// Variables met, where javac (from 23) stops at the second sight of one.
    seen: Option<Vec<Id>>,
    known: HashMap<Id, Id>,
}

impl Rewriter {
    fn visit(&mut self, r: &mut Relations<'_, '_>, t: Id) -> Id {
        if !r.enter() {
            return t;
        }
        let result = self.visit_in(r, t);
        r.depth -= 1;
        result
    }

    fn visit_in(&mut self, r: &mut Relations<'_, '_>, t: Id) -> Id {
        match r.node(t).clone() {
            Node::Class { name, .. } => {
                let params = r.all_params(t);
                let mut rewritten = vec![];
                for &arg in &params {
                    let bound = match self.known.get(&arg) {
                        Some(&bound) => bound,
                        None => {
                            let bound = self.visit(r, arg);
                            if self.seen.is_some() {
                                self.known.insert(arg, bound);
                            }
                            bound
                        }
                    };
                    rewritten.push(bound);
                }
                let Some(declaration) = r.declaration(&name) else {
                    return t;
                };
                if rewritten == params {
                    return t;
                }
                let declared = r.declarations[declaration].ty;
                let formals = r.all_params(declared);
                r.subst(declared, &formals, &rewritten)
            }
            Node::Captured { wildcard, .. } => {
                let Some((kind, w, formal)) = r.wildcard(wildcard) else {
                    return t;
                };
                let bound = if r.mentions(w, t) {
                    r.erasure(w)
                } else {
                    self.visit(r, w)
                };
                let bound = self.visit(r, bound);
                self.wildcard(r, bound, formal, kind)
            }
            Node::Variable(_) => {
                if let Some(seen) = &mut self.seen {
                    if seen.contains(&t) {
                        return if self.variables {
                            self.wildcard(r, r.object, Some(t), Wild::Unbound)
                        } else {
                            t
                        };
                    }
                    seen.push(t);
                }
                if !self.variables {
                    return t;
                }
                let upper = r.upper(t);
                let bound = if r.mentions(upper, t) {
                    r.erasure(upper)
                } else {
                    self.visit(r, upper)
                };
                self.wildcard(r, bound, Some(t), Wild::Extends)
            }
            Node::Wildcard {
                kind,
                bound,
                formal,
            } => {
                let new = self.visit(r, bound);
                if new == bound {
                    t
                } else {
                    self.wildcard(r, new, formal, kind)
                }
            }
            _ => t,
        }
    }

    fn wildcard(
        &self,
        r: &mut Relations<'_, '_>,
        bound: Id,
        formal: Option<Id>,
        kind: Wild,
    ) -> Id {
        let (mut kind, mut bound) = match (kind, self.high) {
            (Wild::Extends, true) | (Wild::Super, false) => (kind, bound),
            _ => (Wild::Unbound, r.object),
        };
        while let Some((inner, type_bound, _)) = r.wildcard(bound) {
            bound = match (self.high, inner) {
                (true, Wild::Extends) | (false, Wild::Super) => type_bound,
                (true, _) => r.object,
                (false, _) => r.null,
            };
        }
        if bound == r.object && kind == Wild::Extends || bound == r.null {
            (kind, bound) = (Wild::Unbound, r.object);
        }
        r.add(Node::Wildcard {
            kind,
            bound,
            formal,
        })
    }
}
