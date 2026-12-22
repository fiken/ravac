//! The fresh type variables of raw record patterns, as in javac's `instantiatePatternVars`.

use super::*;

/// The upper bounds of type variables that stand for the inference variables of a pattern. In the
/// bounds, `Type::Inference` is a fresh variable and a variable named `#origin.i` the one that
/// was inferred. All fresh variables have javac's `noSymbol`, so `glb` takes them for one class,
/// and that class follows all others.
pub(super) struct FreshVariables<'a, 'c> {
    classes: &'a Classes<'c>,
    fresh: Vec<Vec<Type>>,
    origins: Vec<(Vec<Type>, Option<Type>)>,
    /// javac does not recompute a closure when the bound of its variable is replaced.
    closures: HashMap<u32, Vec<Type>>,
    depth: usize,
}

const DEPTH_LIMIT: usize = 64;

fn origin(i: usize) -> Type {
    Type::Variable(format!("#origin.{i}").into(), object().into())
}

fn variable(t: &Type) -> bool {
    matches!(
        t,
        Type::Variable(..) | Type::Capture(_) | Type::Inference(_)
    )
}

fn flat(bounds: impl IntoIterator<Item = Type>) -> Vec<Type> {
    let mut out = vec![];
    for bound in bounds {
        match bound {
            Type::Intersection(parts) => out.extend(flat(parts)),
            bound if is_object(&bound) || out.contains(&bound) => {}
            bound => out.push(bound),
        }
    }
    out
}

impl<'a, 'c> FreshVariables<'a, 'c> {
    /// Whether every variable without an instantiation gets a bound. The first `parameters`
    /// variables belong to the record and the others to the captured wildcards of the source.
    pub(super) fn bounded(
        classes: &'a Classes<'c>,
        vars: &Vars,
        parameters: usize,
        instantiated: &[Option<Type>],
    ) -> bool {
        let origins: Vec<_> = (0..vars.len()).map(|i| Some(origin(i))).collect();
        let mut this = Self {
            classes,
            fresh: vec![],
            origins: vars
                .iter()
                .map(|var| {
                    let declared = var.upper.iter().take(var.declared_upper_count);
                    let lower = var.lower.iter().find(|t| proper(t)).cloned();
                    (flat(declared.map(|t| substitute(t, &origins))), lower)
                })
                .collect(),
            closures: HashMap::default(),
            depth: 0,
        };
        for i in parameters..vars.len() {
            this.origins[i].0 = match this.glb_all(this.origins[i].0.clone()) {
                Some(bound) => flat([bound]),
                None => continue,
            };
        }
        for i in 0..parameters {
            this.origins[i].1 = None;
        }
        let uppers: Vec<_> = vars
            .iter()
            .zip(&this.origins)
            .map(|(var, (declared, _))| {
                let inferred = var.upper.len() - var.declared_upper_count;
                let inferred = var.diagnostic_bounds(Bound::Upper, false).take(inferred);
                flat(
                    inferred
                        .map(|t| substitute(t, &origins))
                        .chain(declared.iter().cloned()),
                )
            })
            .collect();
        this.fresh = uppers.clone();
        for i in (0..vars.len()).filter(|&i| vars[i].upper.iter().all(proper)) {
            if let Some(bound) = this.glb_all(uppers[i].clone()) {
                this.fresh[i] = flat([bound]);
            }
        }
        for i in (parameters..vars.len()).rev().chain(0..parameters) {
            if instantiated[i].is_some() || vars[i].upper.iter().all(proper) {
                continue;
            }
            let bounds = uppers[i].iter().map(|t| {
                crate::syntax::map_variables(t, &|name, _| {
                    let i: usize = name.strip_prefix("#origin.")?.parse().ok()?;
                    Some(instantiated[i].clone().unwrap_or_else(|| inference(i)))
                })
            });
            let Some(bound) = this.glb_all(flat(bounds)) else {
                return false;
            };
            this.fresh[i] = flat([bound]);
        }
        true
    }

    fn interface(&self, t: &Type) -> bool {
        !matches!(t, Type::Array(..) | Type::Variable(..) | Type::Capture(_))
            && t.declared_name()
                .and_then(|name| self.classes.get(name).ok())
                .is_some_and(|class| class.flags & INTERFACE != 0)
    }

    fn upper(&self, t: &Type) -> Type {
        let bounds = match t {
            Type::Inference(i) => self.fresh[*i as usize].clone(),
            Type::Variable(name, bound) => match name.strip_prefix("#origin.") {
                Some(i) => self.origins[i.parse::<usize>().unwrap()].0.clone(),
                None => flat([types::upper_bound(&bound.resolved(), t)]),
            },
            Type::Capture(c) => flat([c.upper.clone()]),
            _ => vec![],
        };
        Type::from_bounds(bounds)
    }

    /// javac's `cvarLowerBound`.
    fn lower(&self, t: &Type) -> Option<Type> {
        match t {
            Type::Variable(name, _) => self.origins
                [name.strip_prefix("#origin.")?.parse::<usize>().ok()?]
            .1
            .clone(),
            Type::Capture(c) => match &c.wildcard {
                Type::Super(lower) => Some((**lower).clone()),
                _ => None,
            },
            _ => None,
        }
    }

    /// The superclass and the interfaces of a type variable's bound.
    fn parents(&self, bound: Type) -> (Type, Vec<Type>) {
        let mut bounds = match bound {
            Type::Intersection(bounds) => bounds.to_vec(),
            bound => vec![bound],
        };
        if self.interface(&bounds[0]) {
            return (object(), bounds);
        }
        let parent = bounds.remove(0);
        (parent, bounds)
    }

    fn same_symbol(&self, a: &Type, b: &Type) -> bool {
        match (a, b) {
            (Type::Inference(_), Type::Inference(_)) => true,
            (Type::Variable(..) | Type::Capture(_), _)
            | (_, Type::Variable(..) | Type::Capture(_)) => a == b,
            _ => a.declared_name().is_some() && a.declared_name() == b.declared_name(),
        }
    }

    fn as_super(&self, t: &Type, of: &Type, depth: usize) -> Option<Type> {
        if is_object(of) {
            return Some(object());
        }
        // Erroneous declarations give variables that are bounds of each other.
        if depth == DEPTH_LIMIT {
            return None;
        }
        if variable(t) {
            return match self.same_symbol(t, of) {
                true => Some(t.clone()),
                false => self.as_super(&self.upper(t), of, depth + 1),
            };
        }
        if matches!(t, Type::Intersection(_)) {
            let (parent, interfaces) = self.parents(t.clone());
            return self.as_super(&parent, of, depth + 1).or_else(|| {
                let mut interfaces = interfaces.iter().filter(|_| self.interface(of));
                interfaces.find_map(|t| self.as_super(t, of, depth + 1))
            });
        }
        if variable(of) {
            return None;
        }
        types::as_super(self.classes, t, of.declared_name()?).ok()?
    }

    fn subtype(&mut self, a: &Type, b: &Type) -> bool {
        if a == b || is_object(b) {
            return true;
        }
        if self.depth == DEPTH_LIMIT {
            return false;
        }
        self.depth += 1;
        let result = self.subtype_in(a, b);
        self.depth -= 1;
        result
    }

    fn subtype_in(&mut self, a: &Type, b: &Type) -> bool {
        if let Type::Intersection(bounds) = b {
            return bounds.iter().all(|b| self.subtype(a, b));
        }
        if !matches!(a, Type::Intersection(_))
            && let Some(lower) = self.lower(b)
        {
            return self.subtype(a, &lower);
        }
        if variable(a) {
            return self.subtype(&self.upper(a), b);
        }
        let Some(parent) = self.as_super(a, b, 0) else {
            return false;
        };
        if variable(&parent) {
            return self.subtype(&parent, b);
        }
        match (&parent, b) {
            (Type::Parameterized(_, from), Type::Parameterized(_, to)) => from
                .iter()
                .zip(to.iter())
                .all(|(from, to)| self.contains(from, to)),
            (_, Type::Parameterized(..)) => false,
            _ => types::assignable(self.classes, &parent, b).unwrap_or(false),
        }
    }

    /// Whether type argument `to` contains `from`.
    fn contains(&mut self, from: &Type, to: &Type) -> bool {
        match (from, to) {
            (_, Type::Wildcard) => true,
            (Type::Extends(from), Type::Extends(to)) => self.subtype(from, to),
            (Type::Wildcard | Type::Super(_), Type::Extends(to)) => is_object(to),
            (from, Type::Extends(to)) => self.subtype(from, to),
            (Type::Super(from), Type::Super(to)) => self.subtype(to, from),
            (Type::Wildcard | Type::Extends(_), Type::Super(_)) => false,
            (from, Type::Super(to)) => self.subtype(to, from),
            (from, to) if wildcard(from) || variable(from) || variable(to) => from == to,
            (from, to) => from == to || self.subtype(from, to) && self.subtype(to, from),
        }
    }

    /// javac's `TypeSymbol.precedes`.
    fn precedes(&mut self, a: &Type, b: &Type) -> bool {
        match (a, b) {
            (Type::Inference(_), _) => false,
            (Type::Variable(..) | Type::Capture(_), Type::Variable(..) | Type::Capture(_)) => {
                self.subtype(a, b)
            }
            (Type::Variable(..) | Type::Capture(_), _) => true,
            (_, Type::Variable(..) | Type::Capture(_) | Type::Inference(_)) => false,
            _ => self.class_order(a) < self.class_order(b),
        }
    }

    fn class_order(&self, t: &Type) -> (std::cmp::Reverse<usize>, String) {
        let name = t.declared_name().unwrap_or_default();
        (
            std::cmp::Reverse(types::hierarchy_rank(
                self.classes,
                name,
                &mut HashMap::default(),
            )),
            self.classes.display_name(name, true).to_string(),
        )
    }

    fn insert(&mut self, closure: &mut Vec<Type>, t: &Type) {
        for i in 0..closure.len() {
            let head = closure[i].clone();
            if self.same_symbol(t, &head) {
                return;
            }
            if self.precedes(t, &head) {
                return closure.insert(i, t.clone());
            }
        }
        closure.push(t.clone());
    }

    fn union(&mut self, left: Vec<Type>, right: Vec<Type>) -> Vec<Type> {
        let (mut left, mut right) = (left.into_iter().peekable(), right.into_iter().peekable());
        let mut out = vec![];
        while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
            if self.same_symbol(a, b) {
                right.next();
                out.extend(left.next());
            } else if self.precedes(b, a) {
                out.extend(right.next());
            } else {
                out.extend(left.next());
            }
        }
        out.extend(left);
        out.extend(right);
        out
    }

    fn closure(&mut self, t: &Type) -> Vec<Type> {
        if let Type::Inference(i) = t
            && let Some(closure) = self.closures.get(i)
        {
            return closure.clone();
        }
        let compound = matches!(t, Type::Intersection(_));
        if !compound && !variable(t) {
            return self.class_closure(t);
        }
        if self.depth == DEPTH_LIMIT {
            return vec![t.clone()];
        }
        self.depth += 1;
        let (parent, interfaces) = self.parents(if compound { t.clone() } else { self.upper(t) });
        let mut closure = self.closure(&parent);
        if !compound {
            match variable(&parent) {
                true => closure.insert(0, t.clone()),
                false => self.insert(&mut closure, t),
            }
        }
        for interface in &interfaces {
            let other = self.closure(interface);
            closure = self.union(closure, other);
        }
        self.depth -= 1;
        if let Type::Inference(i) = t {
            self.closures.insert(*i, closure.clone());
        }
        closure
    }

    fn class_closure(&mut self, t: &Type) -> Vec<Type> {
        let Some(class) = t
            .declared_name()
            .and_then(|name| self.classes.get(name).ok())
        else {
            return vec![t.clone()];
        };
        let mut names = vec![class.name.as_ref()];
        let mut next = 0;
        while let Some(class) = names.get(next).and_then(|name| self.classes.get(name).ok()) {
            for parent in class.parent.iter().chain(&class.interfaces) {
                if !names.contains(&parent.as_ref()) {
                    names.push(parent);
                }
            }
            next += 1;
        }
        let mut closure: Vec<_> = names
            .into_iter()
            .filter_map(|name| types::as_super(self.classes, t, name).ok()?)
            .collect();
        if !closure.iter().any(is_object) {
            closure.push(object());
        }
        closure.sort_by_cached_key(|t| self.class_order(t));
        closure
    }

    /// javac's `closureMin`.
    fn minimal(&mut self, closure: &[Type]) -> Vec<Type> {
        let mut skipped = vec![false; closure.len()];
        let (mut classes, mut interfaces) = (vec![], vec![]);
        for (i, current) in closure.iter().enumerate() {
            let tail = &closure[i + 1..];
            if skipped[i] || variable(current) && tail.iter().any(|t| self.subtype(t, current)) {
                continue;
            }
            match self.interface(current) {
                true => interfaces.push(current.clone()),
                false => classes.push(current.clone()),
            }
            for (j, t) in tail.iter().enumerate() {
                skipped[i + 1 + j] |= self.subtype(current, t);
            }
        }
        classes.append(&mut interfaces);
        classes
    }

    fn glb_all(&mut self, bounds: Vec<Type>) -> Option<Type> {
        let mut bounds = bounds.into_iter();
        let mut glb = bounds.next().unwrap_or_else(object);
        for bound in bounds {
            glb = self.glb(glb, bound)?;
        }
        Some(glb)
    }

    fn glb(&mut self, a: Type, b: Type) -> Option<Type> {
        if self.subtype(&a, &b) {
            return Some(a);
        }
        if self.subtype(&b, &a) {
            return Some(b);
        }
        let (left, right) = (self.closure(&a), self.closure(&b));
        let closure = self.union(left, right);
        let bounds = self.minimal(&closure);
        if bounds.iter().filter(|t| !self.interface(t)).count() > 1 {
            let (mut others, mut lowers) = (vec![], vec![]);
            for bound in bounds {
                match self.lower(&bound) {
                    Some(lower) => lowers.push(lower),
                    None => others.push(bound),
                }
            }
            if lowers.is_empty() {
                return None;
            }
            others.append(&mut lowers);
            // A lower bound can reintroduce the same incompatible pair
            // before the fold reaches it. Repeating that fold cannot
            // produce a bound. Also stop indirect cycles.
            if self.depth == DEPTH_LIMIT
                || others.first() == Some(&a) && others.get(1) == Some(&b)
            {
                return None;
            }
            self.depth += 1;
            let result = self.glb_all(others);
            self.depth -= 1;
            return result;
        }
        Some(Type::from_bounds(bounds))
    }
}
