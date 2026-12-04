//! Constraint-based type inference following JLS chapter 18.
//!
//! Inference variables are represented as `Type::Variable` whose name starts with
//! `INFERENCE` followed by the variable's index. They never leave this module: every
//! result is substituted with the resolved instantiation before it is returned.

use super::*;
use crate::signature::{Bindings, formals, ty};

const INFERENCE: char = '\u{1}';
const MAX_STEPS: usize = 20_000;

fn object() -> Type {
    Type::Object("java/lang/Object".into())
}

pub(super) fn ivar(t: &Type) -> Option<usize> {
    match t {
        Type::Variable(name, _) => name.strip_prefix(INFERENCE)?.parse().ok(),
        _ => None,
    }
}

fn visit(t: &Type, f: &mut impl FnMut(usize)) {
    match t {
        Type::Variable(..) => {
            if let Some(i) = ivar(t) {
                f(i);
            }
        }
        Type::Array(e) | Type::Extends(e) | Type::Super(e) => visit(e, f),
        Type::Parameterized(_, args) | Type::Intersection(args) => {
            args.iter().for_each(|a| visit(a, f));
        }
        Type::Member(outer, inner) => {
            visit(outer, f);
            visit(inner, f);
        }
        Type::Capture(c) => visit(&c.upper, f),
        _ => {}
    }
}

fn proper(t: &Type) -> bool {
    let mut found = false;
    visit(t, &mut |_| found = true);
    !found
}

fn substitute(t: &Type, values: &[Option<Type>]) -> Type {
    map_variables(t, &|name, _| {
        let index: usize = name.strip_prefix(INFERENCE)?.parse().ok()?;
        values.get(index)?.clone()
    })
}

fn is_object(t: &Type) -> bool {
    matches!(t, Type::Object(n) if n == "java/lang/Object")
}

fn boxed(t: &Type) -> Option<Type> {
    conversions::wrapper(t).map(|(name, _)| Type::Object(name.into()))
}

#[derive(Clone, Default)]
struct Var {
    eq: Vec<Type>,
    upper: Vec<Type>,
    lower: Vec<Type>,
    throws: bool,
}

#[derive(Clone)]
pub(super) struct Solver<'c, 'l> {
    classes: &'c Classes<'l>,
    vars: Vec<Var>,
    steps: usize,
    /// Set when applicability needed an unchecked conversion (JLS 18.5.2.1).
    pub(super) unchecked: bool,
}

type Outcome = std::result::Result<(), ()>;

impl<'c, 'l> Solver<'c, 'l> {
    pub(super) fn new(classes: &'c Classes<'l>) -> Self {
        Self {
            classes,
            vars: vec![],
            steps: 0,
            unchecked: false,
        }
    }

    /// Introduces one inference variable per formal type parameter, together with
    /// the bounds implied by their declarations (JLS 18.1.3).
    pub(super) fn fresh<'a>(
        &mut self,
        formals: &[(&'a str, Vec<&'a str>)],
        outer: &Bindings<'a>,
    ) -> Option<Bindings<'a>> {
        let mut vars = outer.clone();
        let first = self.vars.len();
        for (i, (name, _)) in formals.iter().enumerate() {
            vars.insert(
                name,
                Type::Variable(format!("{INFERENCE}{}", first + i), object().into()),
            );
            self.vars.push(Var::default());
        }
        for (i, (_, bounds)) in formals.iter().enumerate() {
            let var = vars[formals[i].0].clone();
            let mut any = false;
            for bound in bounds {
                let bound = ty(&mut &**bound, &vars)?;
                if is_object(&bound) {
                    continue;
                }
                any = true;
                self.subtype(&var, &bound).ok()?;
            }
            if !any {
                self.subtype(&var, &object()).ok()?;
            }
        }
        Some(vars)
    }

    pub(super) fn mark_throws(&mut self, t: &Type) {
        if let Some(i) = ivar(t) {
            self.vars[i].throws = true;
        }
    }

    fn step(&mut self) -> Outcome {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            Err(())
        } else {
            Ok(())
        }
    }

    fn assignable(&self, s: &Type, t: &Type) -> bool {
        assignable(self.classes, s, t).unwrap_or(false)
    }

    /// ‹S → T› in a loose invocation context (JLS 18.2.2).
    pub(super) fn compatible(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        if proper(s) && proper(t) {
            if !self.assignable(s, t)
                && conversions::unchecked_conversion(self.classes, s, t).unwrap_or(false)
            {
                self.unchecked = true;
                return Ok(());
            }
            let ok = self.assignable(s, t)
                || boxed(s).is_some_and(|b| self.assignable(&b, t))
                || conversions::unboxed(s)
                    .is_some_and(|p| p == *t || (t.numeric() && self.assignable(&p, t)));
            return if ok { Ok(()) } else { Err(()) };
        }
        if let Some(b) = boxed(s) {
            return self.compatible(&b, t);
        }
        if let Some(b) = boxed(t) {
            return self.equal(s, &b);
        }
        if *s == Type::Null {
            return Ok(());
        }
        // Unchecked conversion: a raw S whose supertype is the raw class of T.
        if let Type::Parameterized(name, _) = t
            && ivar(s).is_none()
            && !matches!(s, Type::Parameterized(..))
            && matches!(
                generics::as_super(self.classes, s, name),
                Ok(Some(Type::Object(_)))
            )
        {
            self.unchecked = true;
            return Ok(());
        }
        if let Type::Array(te) = t
            && let Type::Parameterized(name, _) = te.as_ref()
            && let Type::Array(se) = s
            && matches!(
                generics::as_super(self.classes, se, name),
                Ok(Some(Type::Object(_)))
            )
        {
            self.unchecked = true;
            return Ok(());
        }
        self.subtype(s, t)
    }

    /// ‹S <: T› (JLS 18.2.3).
    pub(super) fn subtype(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        if s == t {
            return Ok(());
        }
        if proper(s) && proper(t) {
            return if self.assignable(s, t) {
                Ok(())
            } else {
                Err(())
            };
        }
        if *s == Type::Null {
            return Ok(());
        }
        if *t == Type::Null {
            return Err(());
        }
        if let Some(a) = ivar(s) {
            return self.add_upper(a, t.clone());
        }
        if let Some(a) = ivar(t) {
            return self.add_lower(a, s.clone());
        }
        match t {
            Type::Intersection(bounds) => {
                for b in bounds {
                    self.subtype(s, b)?;
                }
                Ok(())
            }
            Type::Parameterized(name, args) => {
                let Some(sup) = self.supertype(s, name) else {
                    return Err(());
                };
                match sup {
                    Type::Parameterized(_, got) if got.len() == args.len() => {
                        for (g, a) in got.iter().zip(args) {
                            self.contained(g, a)?;
                        }
                        Ok(())
                    }
                    _ => Err(()),
                }
            }
            Type::Member(_, inner) => self.subtype(s, inner),
            Type::Array(te) => {
                let se = match s {
                    Type::Array(se) => se.as_ref().clone(),
                    Type::Intersection(bs) => bs
                        .iter()
                        .find_map(|b| match b {
                            Type::Array(e) => Some(e.as_ref().clone()),
                            _ => None,
                        })
                        .ok_or(())?,
                    _ => return Err(()),
                };
                if se.reference() && te.reference() {
                    self.subtype(&se, te)
                } else if se == **te {
                    Ok(())
                } else {
                    Err(())
                }
            }
            Type::Object(_) => {
                // T is proper, so S mentions inference variables; only its erasure matters.
                let erased = match s {
                    Type::Intersection(bs) => {
                        for b in bs {
                            if self.subtype(&b.clone(), t).is_ok() {
                                return Ok(());
                            }
                        }
                        return Err(());
                    }
                    other => other.erased(),
                };
                if self.assignable(&erased, t) {
                    Ok(())
                } else {
                    Err(())
                }
            }
            Type::Variable(..) | Type::Capture(_) => {
                if let Type::Intersection(bs) = s
                    && bs.contains(t)
                {
                    return Ok(());
                }
                if let Type::Capture(c) = t
                    && let Type::Super(lower) = &c.wildcard
                {
                    return self.subtype(s, lower);
                }
                Err(())
            }
            _ => Err(()),
        }
    }

    fn supertype(&self, s: &Type, name: &str) -> Option<Type> {
        match s {
            Type::Intersection(bs) => bs.iter().find_map(|b| self.supertype(b, name)),
            Type::Member(_, inner) if inner.class_name().as_deref() == Some(name) => {
                Some((**inner).clone())
            }
            _ => generics::as_super(self.classes, s, name).ok()?,
        }
    }

    /// ‹S <= T›: type argument containment (JLS 18.2.3).
    fn contained(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        let s = match s {
            Type::Capture(c) if proper(t) => {
                return if self.assignable(&Type::Capture(c.clone()), t)
                    || Type::Capture(c.clone()) == *t
                {
                    Ok(())
                } else {
                    self.equal(&Type::Capture(c.clone()), t)
                };
            }
            other => other,
        };
        match t {
            Type::Wildcard => Ok(()),
            Type::Extends(tb) => match s {
                Type::Wildcard => self.subtype(&object(), tb),
                Type::Extends(sb) => self.subtype(sb, tb),
                Type::Super(_) => self.equal(&object(), tb),
                _ => self.subtype(s, tb),
            },
            Type::Super(tb) => match s {
                Type::Super(sb) => self.subtype(tb, sb),
                Type::Wildcard | Type::Extends(_) => Err(()),
                _ => self.subtype(tb, s),
            },
            _ => match s {
                Type::Wildcard | Type::Extends(_) | Type::Super(_) => {
                    if proper(s) && proper(t) && s == t {
                        Ok(())
                    } else {
                        Err(())
                    }
                }
                _ => self.equal(s, t),
            },
        }
    }

    /// ‹S = T› (JLS 18.2.4).
    pub(super) fn equal(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        if s == t {
            return Ok(());
        }
        if let Some(a) = ivar(s) {
            return self.add_eq(a, t.clone());
        }
        if let Some(a) = ivar(t) {
            return self.add_eq(a, s.clone());
        }
        if proper(s) && proper(t) {
            return Err(());
        }
        match (s, t) {
            (Type::Parameterized(a, xs), Type::Parameterized(b, ys))
                if a == b && xs.len() == ys.len() =>
            {
                for (x, y) in xs.iter().zip(ys) {
                    self.equal(x, y)?;
                }
                Ok(())
            }
            (Type::Member(o1, i1), Type::Member(o2, i2)) => {
                self.equal(o1, o2)?;
                self.equal(i1, i2)
            }
            (Type::Array(x), Type::Array(y)) => self.equal(x, y),
            (Type::Extends(x), Type::Extends(y)) | (Type::Super(x), Type::Super(y)) => {
                self.equal(x, y)
            }
            (Type::Extends(x), Type::Wildcard) | (Type::Wildcard, Type::Extends(x)) => {
                self.equal(x, &object())
            }
            (Type::Intersection(xs), Type::Intersection(ys)) if xs.len() == ys.len() => {
                for (x, y) in xs.iter().zip(ys) {
                    self.equal(x, y)?;
                }
                Ok(())
            }
            _ => Err(()),
        }
    }

    /// ‹R → T› for an invocation's return type, resolving R first where JLS 18.5.2.1
    /// requires it.
    pub(super) fn return_compatible(&mut self, r: &Type, t: &Type) -> Outcome {
        if let Some(a) = ivar(r) {
            let wildcarded = |t: &Type| {
                matches!(t, Type::Parameterized(_, args)
                    if args.iter().any(|a| matches!(a, Type::Wildcard | Type::Extends(_) | Type::Super(_))))
            };
            let var = self.vars[a].clone();
            let sources: Vec<&Type> = var.eq.iter().chain(&var.lower).collect();
            let mut eager = false;
            if t.reference() && !wildcarded(t) {
                eager |= sources.iter().any(|s| wildcarded(s));
                for (i, x) in var.lower.iter().enumerate() {
                    for y in &var.lower[i + 1..] {
                        // Two different parameterizations of a shared generic supertype.
                        for name in self.generic_supertypes(x) {
                            if let (Some(p), Some(q)) =
                                (self.supertype(x, &name), self.supertype(y, &name))
                                && matches!(p, Type::Parameterized(..))
                                && matches!(q, Type::Parameterized(..))
                                && p != q
                            {
                                eager = true;
                            }
                        }
                    }
                }
            }
            if let Type::Parameterized(name, _) = t {
                eager |= sources
                    .iter()
                    .any(|s| matches!(self.supertype(s, name), Some(Type::Object(_))));
            }
            if !t.reference() {
                eager |= var
                    .eq
                    .iter()
                    .chain(&var.upper)
                    .chain(&var.lower)
                    .any(|b| conversions::wrapper_primitive(b).is_some());
            }
            if eager {
                let value = self.clone().solve().ok_or(())?.swap_remove(a);
                self.add_eq(a, value.clone())?;
                return self.compatible(&value, t);
            }
        }
        self.compatible(r, t)
    }

    fn generic_supertypes(&self, t: &Type) -> Vec<String> {
        let Some(name) = t.class_name() else {
            return vec![];
        };
        let Ok(class) = self.classes.get(&name) else {
            return vec![];
        };
        let Ok(supers) = self.classes.superclasses(&class.name) else {
            return vec![];
        };
        let Ok(interfaces) = hierarchy::interfaces(class, &supers, self.classes) else {
            return vec![];
        };
        std::iter::once(class)
            .chain(supers)
            .chain(interfaces)
            .filter(|c| c.signature.as_deref().is_some_and(|s| s.starts_with('<')))
            .map(|c| c.name.clone())
            .collect()
    }

    // Incorporation (JLS 18.3.1).

    fn add_eq(&mut self, a: usize, t: Type) -> Outcome {
        if ivar(&t) == Some(a) || self.vars[a].eq.contains(&t) {
            return Ok(());
        }
        if !t.reference()
            || matches!(
                t,
                Type::Null | Type::Wildcard | Type::Extends(_) | Type::Super(_)
            )
        {
            return Err(());
        }
        self.vars[a].eq.push(t.clone());
        let var = self.vars[a].clone();
        for e in &var.eq {
            if *e != t {
                self.equal(e, &t)?;
            }
        }
        for u in &var.upper {
            self.subtype(&t, u)?;
        }
        for l in &var.lower {
            self.subtype(l, &t)?;
        }
        if let Some(b) = ivar(&t) {
            self.add_eq(
                b,
                Type::Variable(format!("{INFERENCE}{a}"), object().into()),
            )?;
        }
        Ok(())
    }

    fn add_upper(&mut self, a: usize, t: Type) -> Outcome {
        if ivar(&t) == Some(a) || self.vars[a].upper.contains(&t) {
            return Ok(());
        }
        if is_object(&t) && !self.vars[a].upper.is_empty() {
            return Ok(());
        }
        self.vars[a].upper.push(t.clone());
        let var = self.vars[a].clone();
        for e in &var.eq {
            self.subtype(e, &t)?;
        }
        for l in &var.lower {
            self.subtype(l, &t)?;
        }
        // α <: G<S..> and α <: G<T..> imply Si = Ti for non-wildcard arguments.
        if let Type::Parameterized(name, args) = &t {
            for u in &var.upper {
                if u == &t {
                    continue;
                }
                if let Some(Type::Parameterized(_, other)) = self.supertype(u, name)
                    && other.len() == args.len()
                {
                    for (x, y) in other.iter().zip(args) {
                        let wild = |t: &Type| {
                            matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_))
                        };
                        if !wild(x) && !wild(y) {
                            self.equal(x, y)?;
                        }
                    }
                }
            }
        }
        if let Some(b) = ivar(&t) {
            let me = Type::Variable(format!("{INFERENCE}{a}"), object().into());
            if !self.vars[b].lower.contains(&me) {
                self.add_lower(b, me)?;
            }
        }
        Ok(())
    }

    fn add_lower(&mut self, a: usize, t: Type) -> Outcome {
        if t == Type::Null || ivar(&t) == Some(a) || self.vars[a].lower.contains(&t) {
            return Ok(());
        }
        self.vars[a].lower.push(t.clone());
        let var = self.vars[a].clone();
        for e in &var.eq {
            self.subtype(&t, e)?;
        }
        for u in &var.upper {
            self.subtype(&t, u)?;
        }
        if let Some(b) = ivar(&t) {
            let me = Type::Variable(format!("{INFERENCE}{a}"), object().into());
            if !self.vars[b].upper.contains(&me) {
                self.add_upper(b, me)?;
            }
        }
        Ok(())
    }

    // Resolution (JLS 18.4).

    fn depends(&self, a: usize) -> Vec<usize> {
        let mut out = vec![];
        let var = &self.vars[a];
        for t in var.eq.iter().chain(&var.upper).chain(&var.lower) {
            visit(t, &mut |i| {
                if i != a && !out.contains(&i) {
                    out.push(i);
                }
            });
        }
        out
    }

    fn glb(&self, mut types: Vec<Type>) -> Option<Type> {
        types.dedup();
        let mut minimal: Vec<Type> = vec![];
        for t in &types {
            if types
                .iter()
                .any(|o| o != t && self.assignable(o, t) && !self.assignable(t, o))
            {
                continue;
            }
            if minimal.iter().any(|m| m == t || self.assignable(m, t)) {
                continue;
            }
            minimal.push(t.clone());
        }
        match minimal.len() {
            0 => Some(object()),
            1 => minimal.pop(),
            _ => {
                let interface = |t: &Type| {
                    t.class_name()
                        .and_then(|n| self.classes.get(&n).ok())
                        .is_some_and(|c| c.flags & INTERFACE != 0)
                };
                if minimal.iter().any(|t| matches!(t, Type::Array(_))) {
                    return None;
                }
                minimal.sort_by_key(|t| interface(t));
                Some(Type::Intersection(minimal))
            }
        }
    }

    fn candidate(&self, a: usize) -> Option<Type> {
        let var = &self.vars[a];
        if let Some(e) = var.eq.iter().find(|t| proper(t)) {
            return Some(e.clone());
        }
        let lower: Vec<_> = var.lower.iter().filter(|t| proper(t)).cloned().collect();
        if !lower.is_empty() {
            if let Some(top) = lower
                .iter()
                .find(|t| lower.iter().all(|o| self.assignable(o, t)))
            {
                return Some(top.clone());
            }
            return generics::common_reference_type(self.classes, &lower);
        }
        let upper: Vec<_> = var.upper.iter().filter(|t| proper(t)).cloned().collect();
        if var.throws
            && upper.iter().all(|t| {
                matches!(t, Type::Object(n) if matches!(n.as_str(),
                    "java/lang/Object" | "java/lang/Exception" | "java/lang/Throwable"))
            })
        {
            return Some(Type::Object("java/lang/RuntimeException".into()));
        }
        self.glb(upper)
    }

    /// Resolves every inference variable, returning the instantiation of each.
    pub(super) fn solve(&mut self) -> Option<Vec<Type>> {
        if std::env::var_os("RAVAC_INFER_DEBUG").is_some() {
            for (i, v) in self.vars.iter().enumerate() {
                let show =
                    |ts: &[Type]| ts.iter().map(Type::signature).collect::<Vec<_>>().join(" ");
                eprintln!(
                    "  ?{i}: eq[{}] upper[{}] lower[{}]",
                    show(&v.eq),
                    show(&v.upper),
                    show(&v.lower)
                );
            }
        }
        let all = (0..self.vars.len()).collect();
        self.solve_set(all)?.into_iter().collect()
    }

    /// Resolves the given variables, which must be closed under dependency.
    fn solve_set(&mut self, mut remaining: Vec<usize>) -> Option<Vec<Option<Type>>> {
        let mut values: Vec<Option<Type>> = self
            .vars
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if remaining.contains(&i) {
                    None
                } else {
                    v.eq.iter().find(|t| proper(t)).cloned()
                }
            })
            .collect();
        while !remaining.is_empty() {
            // Pick the variables whose dependencies are resolved; otherwise the
            // smallest dependency cycle (approximated by all remaining variables
            // that the first one depends on transitively).
            let ready: Vec<usize> = remaining
                .iter()
                .copied()
                .filter(|&a| self.depends(a).iter().all(|d| values[*d].is_some()))
                .collect();
            let batch = if ready.is_empty() {
                // A dependency cycle: resolve one variable at a time, preferring one
                // with a proper equality or lower bound, as javac does.
                let pick = remaining
                    .iter()
                    .copied()
                    .find(|&a| self.vars[a].eq.iter().any(proper))
                    .or_else(|| {
                        remaining
                            .iter()
                            .copied()
                            .find(|&a| self.vars[a].lower.iter().any(proper))
                    })
                    .unwrap_or(remaining[0]);
                vec![pick]
            } else {
                ready
            };
            let mut chosen = vec![];
            for &a in &batch {
                let mut value = self.candidate(a);
                if value.is_none() {
                    // Bounds that still mention variables of this batch: resolve
                    // them with the batch members erased to their candidates.
                    let var = &self.vars[a];
                    let partial: Vec<Type> = var
                        .upper
                        .iter()
                        .map(|t| substitute(t, &values))
                        .filter(proper)
                        .collect();
                    value = self.glb(partial);
                }
                let mut value = value?;
                if !proper(&value) {
                    value = substitute(&value, &values);
                    if !proper(&value) {
                        return None;
                    }
                }
                chosen.push((a, value));
            }
            for (a, value) in chosen {
                values[a] = Some(value.clone());
                if self.add_eq(a, value).is_err() {
                    return None;
                }
                remaining.retain(|r| *r != a);
            }
            // Substitute the new instantiations into the remaining bounds and
            // re-incorporate, which can surface new proper bounds.
            for &r in &remaining.clone() {
                let var = self.vars[r].clone();
                let me = Type::Variable(format!("{INFERENCE}{r}"), object().into());
                for e in &var.eq {
                    let s = substitute(e, &values);
                    if s != *e && self.equal(&me, &s).is_err() {
                        return None;
                    }
                }
                for u in &var.upper {
                    let s = substitute(u, &values);
                    if s != *u && self.subtype(&me, &s).is_err() {
                        return None;
                    }
                }
                for l in &var.lower {
                    let s = substitute(l, &values);
                    if s != *l && self.subtype(&s, &me).is_err() {
                        return None;
                    }
                }
            }
        }
        Some(values)
    }

    pub(super) fn apply(t: &Type, values: &[Type]) -> Type {
        let values: Vec<Option<Type>> = values.iter().cloned().map(Some).collect();
        substitute(t, &values)
    }
}

fn receiver_bindings<'a>(
    classes: &'a Classes<'_>,
    owner: &'a Class,
    receiver: Option<&Type>,
) -> Option<Bindings<'a>> {
    match receiver {
        Some(r) => generics::bindings(
            classes,
            owner,
            &generics::as_super(classes, r, &owner.name).ok()??,
        )
        .ok(),
        None => Some(Bindings::new()),
    }
}

/// Invocation type inference for a generic method whose arguments all have
/// standalone types (JLS 18.5.1 and 18.5.2). `target` is the assignment or
/// invocation context's target type, when there is one.
pub(super) fn invocation(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[Type],
    target: Option<&Type>,
) -> Option<generics::InferredCall> {
    let (formals, signature) = formals(method.binary_signature.as_deref()?)?;
    let (parameters, result) = signature.strip_prefix('(')?.split_once(')')?;
    let mut outer = receiver_bindings(classes, owner, receiver)?;
    for (name, _) in &formals {
        outer.remove(name);
    }
    let mut solver = Solver::new(classes);
    let vars = solver.fresh(&formals, &outer)?;
    let mut rest = parameters;
    let mut params = vec![];
    while !rest.is_empty() {
        params.push(ty(&mut rest, &vars)?);
    }
    let hidden = generics::hidden_parameters(owner, method);
    if params.len() + hidden != method.params.len() {
        return None;
    }
    let actual = actual.get(hidden..)?;
    let varargs = method.flags & VARARGS != 0;
    let (ret, throws) = match result.split_once('^') {
        Some((r, t)) => (r, Some(t)),
        None => (result, None),
    };
    let result_type = ty(&mut &*ret, &vars)?;
    let thrown: Option<Vec<Type>> = throws
        .map(|t| t.split('^').map(|mut s| ty(&mut s, &vars)).collect())
        .unwrap_or(Some(vec![]));
    for t in thrown.iter().flatten() {
        solver.mark_throws(t);
    }
    // Applicability by strict/loose invocation, then by variable arity.
    let mut applicable = None;
    if actual.len() == params.len() {
        let mut attempt = solver.clone();
        if actual
            .iter()
            .zip(&params)
            .all(|(a, p)| attempt.compatible(a, p).is_ok())
        {
            applicable = Some((attempt, false));
        }
    }
    if applicable.is_none() && varargs && actual.len() + 1 >= params.len() {
        let mut attempt = solver.clone();
        let (last, fixed) = params.split_last()?;
        let Type::Array(component) = last else {
            return None;
        };
        let ok = actual[..fixed.len()]
            .iter()
            .zip(fixed)
            .all(|(a, p)| attempt.compatible(a, p).is_ok())
            && actual[fixed.len()..]
                .iter()
                .all(|a| attempt.compatible(a, component).is_ok());
        if ok {
            applicable = Some((attempt, true));
        }
    }
    let (mut solver, _expanded) = applicable?;
    let unchecked = solver.unchecked;
    if let Some(target) = target
        && *target != Type::Void
        && result_type != Type::Void
    {
        let mut attempt = solver.clone();
        if attempt.return_compatible(&result_type, target).is_ok() {
            solver = attempt;
        }
    }
    let values = solver.solve()?;
    if unchecked {
        let mut inferred: Vec<Type> = method.params.iter().map(|(_, t)| t.clone()).collect();
        for (slot, p) in inferred[hidden..].iter_mut().zip(&params) {
            *slot = Solver::apply(p, &values);
        }
        // JLS 15.12.2.6: the return type is the erasure of the declared one.
        return Some(generics::InferredCall {
            params: inferred,
            result: method.ret.erased(),
            exceptions: None,
        });
    }
    let mut inferred: Vec<Type> = method.params[..hidden]
        .iter()
        .map(|(_, t)| t.clone())
        .collect();
    inferred.extend(params.iter().map(|p| Solver::apply(p, &values)));
    let exceptions = thrown
        .map(|ts| {
            ts.iter()
                .map(|t| Solver::apply(t, &values))
                .collect::<Vec<_>>()
        })
        .filter(|ts| !ts.is_empty())
        .and_then(|ts| generics::exception_names(&ts));
    Some(generics::InferredCall {
        params: inferred,
        result: Solver::apply(&result_type, &values),
        exceptions: if throws.is_some() { exceptions } else { None },
    })
}

/// Inference for a call whose argument types are known. Falls back to the legacy
/// inference where the solver gives up.
pub(super) fn from_arguments(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[Type],
    context: CallContext,
) -> Option<generics::InferredCall> {
    if !matches!(context, CallContext::Evidence) {
        let target = match context {
            CallContext::Target(t) => Some(t),
            _ => None,
        };
        if let Some(call) = invocation(classes, owner, receiver, method, actual, target) {
            return Some(call);
        }
    }
    generics::from_arguments(classes, owner, receiver, method, actual, context)
}

fn poly(arg: &Expr) -> bool {
    matches!(
        arg,
        Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
    )
}

impl Solver<'_, '_> {
    /// Resolves the given variables (JLS 18.5.2.2 input variables) and records
    /// their instantiations as equality bounds.
    fn resolve_some(&mut self, wanted: &[usize]) -> Option<()> {
        let mut set: Vec<usize> = wanted
            .iter()
            .copied()
            .filter(|&a| !self.vars[a].eq.iter().any(proper))
            .collect();
        let mut i = 0;
        while i < set.len() {
            for d in self.depends(set[i]) {
                if !set.contains(&d) && !self.vars[d].eq.iter().any(proper) {
                    set.push(d);
                }
            }
            i += 1;
        }
        if set.is_empty() {
            return Some(());
        }
        self.solve_set(set)?;
        Some(())
    }

    /// Replaces the legacy inference's `#name` placeholders, which stand for the
    /// still uninferred type parameters of a nested generic call, by fresh
    /// inference variables (JLS 18.5.2.2).
    fn lift(&mut self, t: &Type) -> Option<Type> {
        fn markers(t: &Type, out: &mut Vec<(String, Type)>) {
            match t {
                Type::Variable(name, bound) if name.starts_with('#') => {
                    if !out.iter().any(|(n, _)| n == name) {
                        out.push((name.clone(), (**bound).clone()));
                        markers(bound, out);
                    }
                }
                Type::Array(e) | Type::Extends(e) | Type::Super(e) => markers(e, out),
                Type::Parameterized(_, args) | Type::Intersection(args) => {
                    args.iter().for_each(|a| markers(a, out));
                }
                Type::Member(o, i) => {
                    markers(o, out);
                    markers(i, out);
                }
                _ => {}
            }
        }
        let mut found = vec![];
        markers(t, &mut found);
        if found.is_empty() {
            return Some(t.clone());
        }
        let first = self.vars.len();
        for _ in &found {
            self.vars.push(Var::default());
        }
        let replace = |t: &Type| {
            map_variables(t, &|name, _| {
                let i = found.iter().position(|(n, _)| n == name)?;
                Some(Type::Variable(
                    format!("{INFERENCE}{}", first + i),
                    object().into(),
                ))
            })
        };
        for (i, (_, bound)) in found.iter().enumerate() {
            let var = Type::Variable(format!("{INFERENCE}{}", first + i), object().into());
            self.subtype(&var, &replace(bound)).ok()?;
        }
        Some(replace(t))
    }

    fn instantiate(&self, t: &Type) -> Type {
        let values: Vec<Option<Type>> = self
            .vars
            .iter()
            .map(|v| v.eq.iter().find(|t| proper(t)).cloned())
            .collect();
        substitute(t, &values)
    }

    /// Reduces ‹arg → F› for a lambda expression or method reference (JLS 18.2.1).
    fn functional(&mut self, ctx: &Context<'_, '_>, arg: &Expr, f: &Type) -> Option<()> {
        self.functional_value(ctx, arg, f)?;
        self.functional_throws(ctx, arg, f);
        Some(())
    }

    /// ‹arg →throws F›: checked exceptions thrown by the body bound the inference
    /// variables in the function type's throws clause (JLS 18.2.5).
    fn functional_throws(&mut self, ctx: &Context<'_, '_>, arg: &Expr, f: &Type) {
        let Ok((sam, _, _)) = ctx.functional_signature(f) else {
            return;
        };
        let Some(allowed) = ctx.functional_throws(f, sam) else {
            return;
        };
        for variable in allowed {
            let Some(a) = ivar(&variable) else {
                continue;
            };
            self.vars[a].throws = true;
            // Type the body with every other variable at its current solution.
            let Some(mut values) = self.clone().solve_set((0..self.vars.len()).collect()) else {
                continue;
            };
            values[a] = None;
            let grounded = substitute(f, &values);
            if let Some(thrown) = ctx.callback_checked_exceptions(arg, &grounded, &variable) {
                for x in thrown {
                    let _ = self.subtype(&x, &variable);
                }
            }
        }
    }

    fn functional_value(&mut self, ctx: &Context<'_, '_>, arg: &Expr, f: &Type) -> Option<()> {
        let (sam, params, result) = ctx.functional_signature(f).ok()?;
        let mut inputs = vec![];
        let explicit = matches!(arg, Expr::Lambda(l) if !l.explicit_types.is_empty());
        if let Expr::Lambda(lambda) = arg {
            if lambda.params.len() != params.len() {
                return None;
            }
            if explicit {
                for (declared, param) in lambda.explicit_types.iter().zip(&params) {
                    self.equal(declared, param).ok()?;
                }
            }
        }
        for p in &params {
            visit(p, &mut |i| {
                if !inputs.contains(&i) {
                    inputs.push(i);
                }
            });
        }
        // An exact method reference constrains the function type's parameters by
        // its own declared parameter types.
        if !inputs.is_empty()
            && let Expr::MethodReference(base, name, _) = arg
            && let Some(declared) = ctx.reference_inputs(base, name, params.len())
            && declared.len() == params.len()
        {
            for (p, d) in params.iter().zip(&declared) {
                if proper(d) && !d.signature().contains("T#") {
                    let mut attempt = self.clone();
                    if attempt.compatible(p, d).is_ok() {
                        *self = attempt;
                    }
                }
            }
        }
        self.resolve_some(&inputs)?;
        let params: Vec<Type> = params.iter().map(|p| self.instantiate(p)).collect();
        if params.iter().any(|p| !proper(p)) {
            return None;
        }
        if result == Type::Void || proper(&result) {
            return Some(());
        }
        let outputs = match arg {
            Expr::Lambda(lambda) => {
                let single = match &lambda.body {
                    LambdaBody::Value(body) => Some(&**body),
                    LambdaBody::Block(statements) => match statements.as_slice() {
                        [only] => {
                            let mut out = vec![];
                            specificity::return_expressions(std::slice::from_ref(only), &mut out);
                            match (&only.kind, out.as_slice()) {
                                (Stmt::Return(_), [value]) => Some(*value),
                                _ => None,
                            }
                        }
                        _ => None,
                    },
                };
                if let Some(body) = single
                    && poly(body)
                {
                    let mut pool = Pool::default();
                    let mut probe = ctx.type_probe(&mut pool);
                    for (name, input) in lambda.params.iter().zip(&params) {
                        probe.declare(name, input).ok()?;
                    }
                    return self.functional(&probe, body, &result);
                }
                match ctx.lambda_returns(lambda, &params, sam) {
                    Some(returns) => returns,
                    None => {
                        // The body cannot be typed yet; that is fine as long as the
                        // result's variables are constrained from elsewhere.
                        let mut bounded = true;
                        visit(&result, &mut |i| {
                            let v = &self.vars[i];
                            bounded &= v.eq.iter().chain(&v.lower).any(proper);
                        });
                        return bounded.then_some(());
                    }
                }
            }
            Expr::MethodReference(base, name, _) => {
                let mut pool = Pool::default();
                let mut probe = ctx.type_probe(&mut pool);
                let (owner, qualified, super_target) = probe.reference_receiver(base, None).ok()?;
                let (call, _) = ctx
                    .referenced_method(base, &owner, name, &params, qualified, super_target)
                    .ok()?;
                if call.result == Type::Void {
                    return None;
                }
                let mut output = call.result.clone();
                if name == "<init>"
                    && matches!(owner, Type::Object(_))
                    && let Some((fs, _)) = call.owner.signature.as_deref().and_then(formals)
                {
                    let fresh = self.fresh(&fs, &Bindings::new())?;
                    output = Type::Parameterized(
                        call.owner.name.clone(),
                        fs.iter().map(|(n, _)| fresh[n].clone()).collect(),
                    );
                } else if let Some((fs, sig)) = call.binary_signature.as_deref().and_then(formals) {
                    let mut outer = receiver_bindings(ctx.classes, call.owner, Some(&owner))
                        .unwrap_or_default();
                    for (n, _) in &fs {
                        outer.remove(n);
                    }
                    let fresh = self.fresh(&fs, &outer)?;
                    if let Some((ps, r)) = sig.strip_prefix('(').and_then(|s| s.split_once(')')) {
                        let mut r = r.split('^').next().unwrap_or(r);
                        if let Some(t) = ty(&mut r, &fresh) {
                            output = t;
                        }
                        let mut rest = ps;
                        let mut formal = vec![];
                        while !rest.is_empty() {
                            match ty(&mut rest, &fresh) {
                                Some(t) => formal.push(t),
                                None => {
                                    formal.clear();
                                    break;
                                }
                            }
                        }
                        if formal.len() == params.len() && call.flags & VARARGS == 0 {
                            for (a, p) in params.iter().zip(&formal) {
                                self.compatible(a, p).ok()?;
                            }
                        }
                    }
                }
                vec![output]
            }
            Expr::ArrayConstructor(array, _) => vec![array.clone()],
            _ => return None,
        };
        for output in outputs {
            if output == Type::Null {
                continue;
            }
            self.compatible(&output, &result).ok()?;
        }
        Some(())
    }
}

impl Solver<'_, '_> {
    /// Reduces ‹arg → F› for any argument expression.
    fn argument(&mut self, ctx: &Context<'_, '_>, arg: &Expr, f: &Type) -> Option<()> {
        if poly(arg) {
            return self.functional(ctx, arg, f);
        }
        if let Expr::Call(_, _, _, None, _) = arg
            && !ctx.standalone_call(arg).ok()?
        {
            // A generic method invocation is a poly expression: its inference
            // variables join this bound set (JLS 18.5.2.2).
            let mut attempt = self.clone();
            if let Some(result) = attempt.lift_call(ctx, arg) {
                *self = attempt;
                return self.return_compatible(&result, f).ok();
            }
        }
        let actual = ctx.evidence(arg)?;
        if actual == Type::Null {
            return Some(());
        }
        let actual = generics::capture_conversion(ctx.classes, actual, arg);
        let actual = self.lift(&actual)?;
        self.compatible(&actual, f).ok()
    }

    /// Adds the inference variables and argument constraints of a nested generic
    /// method invocation, returning its return type in terms of those variables.
    fn lift_call(&mut self, ctx: &Context<'_, '_>, call: &Expr) -> Option<Type> {
        let Expr::Call(receiver, name, args, None, _) = call else {
            return None;
        };
        let methods = ctx
            .argument_methods(receiver.as_deref(), name, args)
            .ok()??;
        let [method] = methods.as_slice() else {
            return None;
        };
        if method.fixed_parameters || method.flags & VARARGS != 0 {
            return None;
        }
        let receiver_type = match receiver.as_deref() {
            Some(base) => {
                if ctx.class_qualifier(base).ok()?.is_some() {
                    None
                } else {
                    Some(ctx.known_expression_type(base).ok()??)
                }
            }
            None if method.flags & STATIC != 0 => None,
            None => Some(generics::instance_type(ctx.classes, method.owner).ok()?),
        };
        let (formals, signature) = formals(method.binary_signature.as_deref()?)?;
        let (parameters, result) = signature.strip_prefix('(')?.split_once(')')?;
        let mut outer = receiver_bindings(ctx.classes, method.owner, receiver_type.as_ref())?;
        for (n, _) in &formals {
            outer.remove(n);
        }
        let vars = self.fresh(&formals, &outer)?;
        let mut rest = parameters;
        let mut params = vec![];
        while !rest.is_empty() {
            params.push(ty(&mut rest, &vars)?);
        }
        if params.len() != args.len() {
            return None;
        }
        for (arg, param) in args.iter().zip(&params) {
            if !poly(arg) {
                self.argument(ctx, arg, param)?;
            }
        }
        for (arg, param) in args.iter().zip(&params) {
            if poly(arg) {
                let mut attempt = self.clone();
                if attempt.functional(ctx, arg, param).is_some() {
                    *self = attempt;
                }
            }
        }
        let mut ret = result.split('^').next()?;
        let result = ty(&mut ret, &vars)?;
        if result == Type::Void {
            return None;
        }
        // A wildcard-parameterized return type would need capture variables that
        // mention inference variables; such calls are typed standalone instead.
        if let Type::Parameterized(_, args) = &result
            && args
                .iter()
                .any(|a| matches!(a, Type::Wildcard | Type::Extends(_) | Type::Super(_)))
        {
            return None;
        }
        Some(result)
    }
}

/// The target type for the argument expression `args[0]`, passed to `method` after
/// arguments of types `prefix`, inferred per JLS 18.5.2. `target` is the target
/// type of the invocation itself, if any.
pub(super) fn argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Type> {
    let mut types: Vec<Option<&Type>> = vec![receiver, target, method.inference_target.as_ref()];
    types.extend(prefix.iter().map(Some));
    let salt = format!(
        "target {} {} {}",
        method.owner.name,
        method.name,
        method.binary_signature.as_deref().unwrap_or("")
    );
    ctx.memo(args.as_ptr() as usize, &salt, &types, || {
        let result = argument_target_inner(ctx, method, receiver, prefix, args, target);
        if std::env::var_os("RAVAC_INFER_DEBUG").is_some() {
            eprintln!(
                "target {}.{} arg#{} -> {}",
                method.owner.name,
                method.name,
                prefix.len(),
                result.as_ref().map_or("-".into(), Type::signature)
            );
        }
        result
    })
}

fn argument_target_inner(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Type> {
    argument_target_uncached(ctx, method, receiver, prefix, args, target, false).or_else(|| {
        (method.flags & VARARGS != 0)
            .then(|| argument_target_uncached(ctx, method, receiver, prefix, args, target, true))
            .flatten()
    })
}

fn argument_target_uncached(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
    force_expanded: bool,
) -> Option<Type> {
    let arg = args.first()?;
    let classes = ctx.classes;
    let (formals, signature) = formals(method.binary_signature.as_deref()?)?;
    let (parameters, result) = signature.strip_prefix('(')?.split_once(')')?;
    let mut outer = receiver_bindings(classes, method.owner, receiver)?;
    for (name, _) in &formals {
        outer.remove(name);
    }
    let mut solver = Solver::new(classes);
    let vars = solver.fresh(&formals, &outer)?;
    let mut rest = parameters;
    let mut params = vec![];
    while !rest.is_empty() {
        params.push(ty(&mut rest, &vars)?);
    }
    let hidden = generics::hidden_parameters(method.owner, method);
    if params.len() + hidden != method.params.len() {
        return None;
    }
    let prefix = prefix.get(hidden..)?;
    let index = prefix.len();
    let total = index + args.len();
    let varargs = method.flags & VARARGS != 0;
    let expanded = varargs
        && (force_expanded || total != params.len() || (index + 1 >= params.len() && poly(arg)));
    let component = match params.last() {
        Some(Type::Array(c)) if expanded => Some((**c).clone()),
        _ => None,
    };
    let param_for = |j: usize| -> Option<Type> {
        if expanded && j + 1 >= params.len() {
            component.clone()
        } else {
            params.get(j).cloned()
        }
    };
    if !expanded && total != params.len() {
        return None;
    }
    let ret = result.split('^').next()?;
    let result_type = ty(&mut &*ret, &vars)?;
    for t in result.split('^').skip(1) {
        if let Some(t) = ty(&mut &*t, &vars) {
            solver.mark_throws(&t);
        }
    }
    for (j, actual) in prefix.iter().enumerate() {
        solver.compatible(actual, &param_for(j)?).ok()?;
    }
    // Arguments that are pertinent to applicability first, then the target type,
    // then the remaining (functional) arguments.
    for (k, later) in args.iter().enumerate().skip(1) {
        if !poly(later) {
            let mut attempt = solver.clone();
            if attempt
                .argument(ctx, later, &param_for(index + k)?)
                .is_some()
            {
                solver = attempt;
            } else if varargs && !expanded && index + k + 1 == params.len() {
                // Not applicable by subtyping: retry as a variable-arity call.
                return None;
            }
        }
    }
    let f = param_for(index)?;
    let own = solver.vars.len();
    if !poly(arg) {
        // When the nested call's own type does not fit, its inference depends on
        // the target in ways the placeholders do not capture: leave it alone.
        solver.argument(ctx, arg, &f)?;
    }
    let nested = own..solver.vars.len();
    if let Some(target) = method.inference_target.as_ref().or(target)
        && result_type != Type::Void
    {
        let mut attempt = solver.clone();
        if attempt.return_compatible(&result_type, target).is_ok() {
            solver = attempt;
        }
    }
    if poly(arg) {
        solver.functional(ctx, arg, &f)?;
    }
    for (k, later) in args.iter().enumerate().skip(1) {
        if poly(later) {
            let mut attempt = solver.clone();
            if attempt
                .functional(ctx, later, &param_for(index + k)?)
                .is_some()
            {
                solver = attempt;
            }
        }
    }
    // A nested call's variable that nothing constrains yet would be defaulted too
    // early; the enclosing invocation may still determine it.
    if solver.vars[nested].iter().any(|v| {
        !v.eq.iter().any(proper)
            && !v.lower.iter().any(proper)
            && !v.upper.iter().any(|u| proper(u) && !is_object(u))
    }) {
        return None;
    }
    let values = solver.solve()?;
    let target = Solver::apply(&f, &values);
    // Only commit to a target the argument can actually be typed against.
    let mut pool = Pool::default();
    ctx.type_probe(&mut pool).checked_expr(arg, &target).ok()?;
    Some(if expanded && index + 1 >= params.len() {
        target.array_of(1)
    } else {
        target
    })
}

/// Infers the class type arguments of `new C<>(args)` (JLS 18.5.2 applied to the
/// constructor viewed as a generic method returning `C<P1..Pn>`, per 15.9.3).
pub(super) fn diamond(
    ctx: &Context<'_, '_>,
    owner: &Class,
    target: Option<&Type>,
    args: &[Expr],
) -> Option<Type> {
    let site = if args.is_empty() {
        std::ptr::from_ref(args) as *const u8 as usize
    } else {
        args.as_ptr() as usize
    };
    if args.is_empty() {
        return diamond_uncached(ctx, owner, target, args);
    }
    ctx.memo(site, &format!("diamond {}", owner.name), &[target], || {
        diamond_uncached(ctx, owner, target, args)
    })
}

fn diamond_uncached(
    ctx: &Context<'_, '_>,
    owner: &Class,
    target: Option<&Type>,
    args: &[Expr],
) -> Option<Type> {
    let (class_formals, _) = formals(owner.signature.as_deref()?)?;
    let mut inferred: Option<Type> = None;
    for ctor in owner.methods.iter().filter(|m| m.name == "<init>") {
        let hidden = generics::hidden_parameters(owner, ctor);
        if ctor.flags & VARARGS != 0 {
            if args.len() + 1 >= ctor.params.len() - hidden {
                return None;
            }
            continue;
        }
        if ctor.params.len() - hidden != args.len() {
            continue;
        }
        let mut all = class_formals.clone();
        let mut inputs = None;
        if let Some(sig) = ctor.binary_signature.as_deref() {
            if let Some((own, rest)) = formals(sig) {
                all.extend(own);
                inputs = rest.strip_prefix('(');
            } else {
                inputs = sig.strip_prefix('(');
            }
        }
        let mut solver = Solver::new(ctx.classes);
        let vars = solver.fresh(&all, &Bindings::new())?;
        let mut params = vec![];
        match inputs {
            Some(mut rest) => {
                while !rest.starts_with(')') {
                    params.push(ty(&mut rest, &vars)?);
                }
            }
            None => {
                for (_, t) in &ctor.params[hidden..] {
                    params.push(map_variables(t, &|name, _| vars.get(name).cloned()));
                }
            }
        }
        if params.len() != args.len() {
            return None;
        }
        let mut applicable = true;
        for (arg, param) in args.iter().zip(&params) {
            if !poly(arg) && solver.argument(ctx, arg, param).is_none() {
                applicable = false;
                break;
            }
        }
        if !applicable {
            continue;
        }
        let class_type = Type::Parameterized(
            owner.name.clone(),
            class_formals.iter().map(|(n, _)| vars[n].clone()).collect(),
        );
        if let Some(target) = target {
            let mut attempt = solver.clone();
            if attempt.compatible(&class_type, target).is_ok() {
                solver = attempt;
            }
        }
        for (arg, param) in args.iter().zip(&params) {
            if poly(arg) {
                solver.functional(ctx, arg, param)?;
            }
        }
        let values = solver.solve()?;
        let result = Solver::apply(&class_type, &values);
        if inferred.as_ref().is_some_and(|t| *t != result) {
            return None;
        }
        inferred = Some(result);
    }
    inferred
}

impl Context<'_, '_> {
    fn memo(
        &self,
        site: usize,
        salt: &str,
        types: &[Option<&Type>],
        compute: impl FnOnce() -> Option<Type>,
    ) -> Option<Type> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        salt.hash(&mut hasher);
        self.method.name.hash(&mut hasher);
        for (name, ty) in &self.locals {
            name.hash(&mut hasher);
            ty.signature().hash(&mut hasher);
        }
        for ty in types {
            ty.map(Type::signature).hash(&mut hasher);
        }
        let key = (site, hasher.finish());
        let probes = self.probes.get_or_init(Default::default);
        if let Some(cached) = probes.borrow().evidence.get(&key) {
            return cached.clone();
        }
        let result = compute();
        probes.borrow_mut().evidence.insert(key, result.clone());
        result
    }

    /// The standalone type of an argument expression, with `#name` placeholders for
    /// the type parameters of a generic call that its arguments leave open. Cached
    /// per expression and scope so that nested calls are not re-typed exponentially.
    fn evidence(&self, arg: &Expr) -> Option<Type> {
        self.memo(std::ptr::from_ref(arg) as usize, "evidence", &[], || {
            let mut pool = Pool::default();
            self.type_probe(&mut pool)
                .invocation_expr(arg, CallContext::Evidence)
                .ok()
        })
    }
}
