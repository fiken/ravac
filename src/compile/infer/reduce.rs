//! Reduction of constraint formulas (JLS 18.2) and lifting of nested invocations (JLS 18.5.2).

use super::*;

type NodeSignature = (Vec<Type>, Type);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LiftSite {
    BranchSibling,
    Argument,
    MethodApplicability,
    Result,
    /// The result of a conditional or switch that is an argument.
    ArgumentResult,
    ArgumentTarget,
}

impl LiftSite {
    fn result(self) -> bool {
        matches!(self, Self::Result | Self::ArgumentResult)
    }

    /// The site of the results of a conditional or switch here.
    fn branch(self) -> Self {
        if self == Self::Result { self } else { Self::ArgumentResult }
    }
}

#[derive(Clone)]
pub(super) struct Deferred<'e> {
    pub(super) expr: &'e Expr,
    pub(super) scopes: BranchScopes,
    // Probing a nested call copies the pending queue, including parameterized targets.
    pub(super) formal: std::rc::Rc<Type>,
    pub(super) variables: std::ops::Range<usize>,
    pub(super) varargs: bool,
    /// The index of the argument in its call, if known.
    pub(super) position: Option<u32>,
}

/// javac reduces a stuck callback after the other arguments.
pub(super) const STUCK: u32 = u32::MAX;

/// The first position of lower bounds that javac propagates from the result variable of a nested
/// call, after those of all arguments.
pub(super) const PROPAGATED: u32 = 1 << 29;

/// The first position of lower bounds that mentioned a variable of a nested call, which javac
/// re-adds as the newest ones when that variable is solved (`UndetVar.substBounds`).
pub(super) const REBUILT: u32 = 1 << 30;

fn generic_class(class: &crate::syntax::Class) -> bool {
    class.signature.as_deref().is_some_and(|s| s.starts_with('<'))
}

// Follow only nested conditionals with a single non-null arm at each
// level. Switch expressions and other operands need their own checks.
fn nested_conditional_call(mut value: &Expr) -> Option<&Expr> {
    let mut depth = 0;
    while let Expr::Conditional(_, a, b, _) = value {
        value = match (a.as_ref(), b.as_ref()) {
            (Expr::Null, other) | (other, Expr::Null) => other,
            _ => return None,
        };
        depth += 1;
    }
    (depth >= 2 && matches!(value, Expr::Call(..))).then_some(value)
}

impl<'e> Deferred<'e> {
    pub(super) fn outer(expr: &'e Expr, formal: &Type) -> Self {
        Self {
            expr,
            scopes: BranchScopes::Outer,
            formal: formal.clone().into(),
            variables: 0..0,
            varargs: false,
            position: None,
        }
    }

    pub(super) fn at(self, index: usize) -> Self {
        Self { position: Some(index as u32), ..self }
    }
}

impl<'c, 'l> Solver<'c, 'l, '_> {
    pub(super) fn assignable(&self, s: &Type, t: &Type) -> bool {
        types::assignable(self.classes, s, t).unwrap_or(false)
    }

    /// ‹S → T› for a method argument. javac's `MethodResultInfo.U` checks a captured
    /// argument by its upper bound, unless it is the formal itself.
    pub(super) fn argument_compatible(&mut self, s: &Type, t: &Type) -> Outcome {
        match s {
            Type::Capture(c) if s != t => self.argument_compatible(&c.unfolded().upper, t),
            _ => self.compatible(s, t),
        }
    }

    /// ‹S → T› in a loose invocation context (JLS 18.2.2).
    pub(super) fn compatible(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        if proper(s) && proper(t) {
            if !self.assignable(s, t)
                && types::unchecked_conversion(self.classes, s, t).unwrap_or(false)
            {
                self.unchecked |= types::unchecked_warning(self.classes, s, t).unwrap_or(true);
                return Ok(());
            }
            let ok = self.assignable(s, t)
                || boxed(s).is_some_and(|b| self.assignable(&b, t))
                || types::unboxed(s)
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
                types::as_super(self.classes, s, name),
                Ok(Some(Type::Object(_)))
            )
        {
            self.unchecked = true;
            return Ok(());
        }
        if let Type::Array(te, _) = t
            && let Type::Parameterized(name, _) = te.as_ref()
            && let Type::Array(se, _) = s
            && matches!(
                types::as_super(self.classes, se, name),
                Ok(Some(Type::Object(_)))
            )
        {
            self.unchecked = true;
            return Ok(());
        }
        if self.raw_in_variable(s, t) {
            self.unchecked = true;
            return Ok(());
        }
        self.subtype(s, t)
    }

    /// Whether `s` is raw because a type variable encloses it, and the variable's bound gives
    /// `t` no type arguments.
    pub(super) fn raw_in_variable(&self, s: &Type, t: &Type) -> bool {
        if let (Type::Member(variable, _), Type::Member(outer, _)) = (s, t)
            && s.raw_in_variable().is_some()
            && let Some(name) = outer.class_name()
            && let Ok(Some(bound)) = types::as_super(self.classes, variable, &name)
        {
            return types::has_wildcard(bound.direct_arguments());
        }
        false
    }

    /// ‹S <: T› (JLS 18.2.3).
    pub(in crate::compile) fn subtype(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        // A direct inference variable cannot be proper. Avoid a structural
        // comparison and a walk of the other bound during incorporation.
        match (s, t) {
            (Type::Inference(a), Type::Inference(b)) if a == b => return Ok(()),
            (Type::Inference(_), _) | (_, Type::Inference(_)) => {}
            _ => {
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
            }
        }
        if matches!(s, Type::Null) {
            return Ok(());
        }
        if matches!(t, Type::Null) {
            return Err(());
        }
        if (self.trace.is_some() || self.recorded.is_some())
            && ivar(s).is_some()
            && let Some(b) = ivar(t)
        {
            if self.known(b, Bound::Lower, s) {
                return Ok(());
            }
            return self.incorporating(|s_| s_.add_lower(b, s.clone()));
        }
        if let Some(a) = ivar(s) {
            if self.known(a, Bound::Upper, t) {
                return Ok(());
            }
            return self.incorporating(|s_| s_.add_upper(a, t.clone()));
        }
        if let Some(a) = ivar(t) {
            if self.known(a, Bound::Lower, s) {
                return Ok(());
            }
            return self.incorporating(|s_| s_.add_lower(a, s.clone()));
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
                    // javac's incorporation checks with `isSubtypeUnchecked`.
                    Type::Object(_) if !self.containment => {
                        self.unchecked |= !self.quiet_raw_bounds;
                        Ok(())
                    }
                    _ => Err(()),
                }
            }
            Type::Member(outer, inner) => {
                let name = inner.class_name().ok_or(())?;
                let projected = types::as_super(self.classes, s, &name).map_err(|_| ())?;
                match projected {
                    Some(Type::Member(parent, member)) => {
                        self.subtype(&parent, outer)?;
                        self.subtype(&member, inner)
                    }
                    Some(Type::Object(_)) if !self.containment => {
                        self.unchecked |= !self.quiet_raw_bounds;
                        Ok(())
                    }
                    _ => Err(()),
                }
            }
            Type::Array(..) if matches!(s, Type::Capture(_)) => {
                self.subtype(&s.capture_upper_bound(), t)
            }
            Type::Array(te, _) => {
                let se = match s {
                    Type::Array(se, _) => se.as_ref().clone(),
                    Type::Intersection(bs) => bs
                        .iter()
                        .find_map(|b| match b {
                            Type::Array(e, _) => Some(e.as_ref().clone()),
                            _ => None,
                        })
                        .ok_or(())?,
                    _ => return Err(()),
                };
                if se.reference() && te.reference() {
                    self.subtype(&se, te)
                } else if let Some(a) = ivar(te)
                    && !se.reference()
                {
                    // javac's isSameType adds the primitive element as an equality bound, which
                    // conflicts with the reference upper bounds.
                    self.vars[a].eq.push(se);
                    self.bound_error(a, Bound::Eq, Bound::Upper)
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

    pub(super) fn supertype(&self, s: &Type, name: &str) -> Option<Type> {
        match s {
            Type::Variable(_, bound) if ivar(s).is_none() => {
                self.supertype(&types::upper_bound(&bound.resolved(), s), name)
            }
            Type::Intersection(bs) => bs.iter().find_map(|b| self.supertype(b, name)),
            Type::Member(_, inner) if inner.class_name().as_deref() == Some(name) => {
                Some((**inner).clone())
            }
            _ => types::as_super(self.classes, s, name).ok()?,
        }
    }

    /// Like `supertype`, but an inner class keeps its enclosing type.
    fn enclosed_supertype(&self, s: &Type, name: &str) -> Option<Type> {
        match s {
            Type::Member(_, inner) if inner.class_name().as_deref() == Some(name) => Some(s.clone()),
            _ => self.supertype(s, name),
        }
    }

    /// ‹S <= T›: type argument containment (JLS 18.2.3).
    fn contained(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        let outer = std::mem::replace(&mut self.containment, true);
        let outcome = self.contained_in(s, t);
        self.containment = outer;
        outcome
    }

    /// javac's incorporation checks bounds against each other with `isSubtypeUnchecked`.
    fn incorporating(&mut self, f: impl FnOnce(&mut Self) -> Outcome) -> Outcome {
        let outer = std::mem::replace(&mut self.containment, false);
        let outcome = f(self);
        self.containment = outer;
        outcome
    }

    fn contained_in(&mut self, s: &Type, t: &Type) -> Outcome {
        if let Some(merges) = &mut self.merges {
            let link = match (s, t) {
                (Type::Extends(a) | Type::Super(a), Type::Extends(b) | Type::Super(b)) => ivar(a).zip(ivar(b)),
                (a, Type::Extends(b) | Type::Super(b)) => ivar(a).zip(ivar(b)),
                _ => None,
            };
            if let Some((a, b)) = link {
                merges.contained.push(if matches!(t, Type::Super(_)) { (b, a) } else { (a, b) });
            }
        }
        match t {
            Type::Wildcard => Ok(()),
            Type::Extends(tb) if matches!(**tb, Type::Super(_)) => Ok(()),
            Type::Super(tb) if matches!(**tb, Type::Extends(_)) => Ok(()),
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
    pub(in crate::compile) fn equal(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        if types::same_type_reference(s, t) {
            return Ok(());
        }
        if let Some(a) = ivar(s) {
            return self.incorporating(|s_| s_.add_eq(a, t.clone()));
        }
        if let Some(a) = ivar(t) {
            return self.incorporating(|s_| s_.add_eq(a, s.clone()));
        }
        if proper(s) && proper(t) {
            if types::same_argument(self.classes, s, t).unwrap_or(false)
                || self.classes.recover_missing && types::equal_with_missing(self.classes, s, t)
            {
                return Ok(());
            }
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
            (Type::Array(x, _), Type::Array(y, _)) => self.equal(x, y),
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

    pub(super) fn wildcard_bound_error(&mut self, result: &Type) -> Option<String> {
        let Type::Parameterized(name, args) = result else {
            return None;
        };
        if !args
            .iter()
            .any(|a| matches!(a, Type::Extends(t) if ivar(t).is_some()))
        {
            return None;
        }
        let class = self.classes.get(name).ok()?;
        let (params, _) = formals(class.signature.as_deref()?)?;
        let vars = types::bindings(self.classes, class, result).ok()?;
        for ((_, bounds), arg) in params.iter().zip(args) {
            if let Type::Extends(t) = arg
                && let Some(i) = ivar(t)
            {
                for mut signature in bounds.iter().copied() {
                    let bound = ty(&mut signature, &vars)?;
                    if !is_object(&bound) && self.add_upper(i, bound).is_err() {
                        return self.failure_message();
                    }
                }
            }
        }
        None
    }

    // The bound must reproduce every argument of the declaring type.
    // For N<A,B,X extends N<A,A,X>> the second argument is independent.
    pub(super) fn exact_self_bound(&self, owner: &str, index: usize) -> bool {
        let Ok(class) = self.classes.get(owner) else { return false };
        let declared = class.declaration_type();
        matches!(declared.direct_arguments().get(index), Some(Type::Variable(_, bound))
            if bound.resolved().signature() == declared.signature())
    }

    // For Node<T,N extends Node<T,N>>, the upper bound of a capture
    // of Node<T,?> is Node<T,CAP>. Substitution stops at CAP, leaving
    // the old T inside it. A wildcard reader only needs Node<T,?>.
    // Keep the outer capture and its identity, and expose T to the
    // joint solve with the other arguments.
    fn project_recursive_reader(&mut self, result: &Type, target: &Type) {
        let (Type::Parameterized(owner, args), Type::Parameterized(name, to)) = (result, target)
            else { return };
        if owner != name || args.len() < 2 || args.len() != to.len() {
            return;
        }
        for (index, (arg, want)) in args.iter().zip(to).enumerate() {
            if !matches!(want, Type::Wildcard | Type::Extends(_)) {
                continue;
            }
            let Some(i) = ivar(arg) else { continue };
            let Some(c) = &self.vars[i].capture else { continue };
            if c.owner != owner.as_str() || c.index != index || c.wildcard != Type::Wildcard
                || proper(&c.upper) || !self.exact_self_bound(owner, index)
            {
                continue;
            }
            // An independent capture cannot be projected with this one.
            if !args.iter().enumerate().all(|(j, x)| j == index
                || ivar(x).is_some_and(|v| self.vars[v].capture.is_none()))
            {
                continue;
            }
            if let Type::Extends(inner) = want {
                let Type::Parameterized(n, params) = &**inner else { continue };
                if n != name || params.len() != to.len()
                    || !params.iter().zip(to).all(|(x, y)| matches!(x, Type::Wildcard) || x == y)
                {
                    continue;
                }
            }
            let mut upper = c.upper.clone();
            if let Type::Parameterized(n, params) = &mut upper
                && n == owner && let Some(recursive) = params.get_mut(index)
            {
                *recursive = Type::Wildcard;
                self.vars[i].capture = Some(std::rc::Rc::new(CapturedType { upper, ..(**c).clone() }));
            }
        }
    }

    pub(super) fn fix_recursive_capture(&mut self, r: &Type, t: &Type) -> Option<()> {
        // For Node<T, N extends Node<T, N>>, a capture of ? extends Leaf<T>
        // must itself be Leaf<T> if Leaf<T> extends Node<T, Leaf<T>>. Otherwise
        // it would inherit two distinct instantiations of Node. Incorporate
        // this equality when the parameter also has a recursive bound.
        if let (Type::Parameterized(owner, args), Type::Parameterized(name, to)) = (r, t)
            && owner == name
        {
            for (from, want) in args.iter().zip(to) {
                if let Some(i) = ivar(from)
                    && let Some(c) = &self.vars[i].capture
                    && c.owner == owner.as_str()
                    && let Type::Extends(leaf) = &c.wildcard
                    && matches!(&**leaf, Type::Parameterized(..))
                    && let Some(j) = ivar(want)
                    && self.vars[j].recursive_upper(j)
                    && self.exact_self_bound(owner, c.index)
                    && self.supertype(leaf, owner).is_some_and(|t| {
                        t.direct_arguments().get(c.index) == Some(leaf)
                    })
                {
                    let exact = (**leaf).clone();
                    self.vars[i].capture = None;
                    self.add_eq(i, exact).ok()?;
                }
            }
        }
        Some(())
    }

    /// ‹R → T› for an invocation's return type, resolving R first where JLS 18.5.2.1
    /// requires it.
    pub(super) fn return_compatible(&mut self, r: &Type, t: &Type) -> std::result::Result<(), ReturnError> {
        self.return_compatible_at(r, t, None)
    }

    /// Whether `target` has a type argument where `r` has a wildcard over an inference variable.
    /// javac captures it before the variable is known, so not even `? super Object` fits `Object`.
    pub(super) fn captures_result(&self, r: &Type, target: &Type) -> bool {
        target.class_name().and_then(|name| self.enclosed_supertype(r, &name)).is_some_and(|r| {
            r.direct_arguments().iter().zip(target.direct_arguments())
                .any(|(s, t)| !wildcard(t)
                    && (wildcard(s) && !proper(s) || ivar(s).is_some_and(|i| self.vars[i].capture.is_some())))
        })
    }

    /// Whether a result variable is resolved before it is checked against its target (JLS 18.5.2.1).
    pub(super) fn needs_instantiation(&self, a: usize, t: &Type) -> bool {
        let var = &self.vars[a];
        let sources = || var.eq.iter().chain(&var.lower);
        let mut eager = false;
        if t.reference() && !wildcarded(t) {
            eager |= sources().any(wildcarded);
            // Compare only proper lower bounds. In a deep call chain most
            // entries are lifted variables, not parameterized types.
            let mut lower = var.lower.iter().filter(|t| proper(t));
            while let Some(x) = lower.next() {
                for y in lower.clone() {
                    let (mut x, mut y) = (x, y);
                    let array = matches!((x, y), (Type::Array(..), Type::Array(..)));
                    while let (Type::Array(a, _), Type::Array(b, _)) = (x, y) {
                        (x, y) = (a, b);
                    }
                    let inner = |c: &crate::syntax::Class| generic_class(c) || c.outer_instance().is_some();
                    let parameterized = |t: &Type| matches!(t, Type::Parameterized(..) | Type::Member(..))
                        && t.raw_in_variable().is_none();
                    for name in self.supertypes_where(x, inner) {
                        if let (Some(p), Some(q)) =
                            (self.enclosed_supertype(x, &name), self.enclosed_supertype(y, &name))
                            && parameterized(&p)
                            && parameterized(&q)
                            && p != q
                        {
                            // javac looks for the supertypes in the `lub` of the bounds, and
                            // an array of an intersection is not parameterized.
                            eager |= !array || !matches!(
                                types::common_reference_type(self.classes, &[x.clone(), y.clone()]),
                                Some(Type::Intersection(_)),
                            );
                        }
                    }
                }
            }
        }
        if matches!(t, Type::Parameterized(..) | Type::Member(..))
            && let Some(name) = t.class_name()
        {
            eager |= sources().any(|s| {
                self.enclosed_supertype(s, &name)
                    .is_some_and(|t| matches!(t, Type::Object(_)) || t.raw_in_variable().is_some())
            });
        }
        if !t.reference() {
            eager |= var
                .eq
                .iter()
                .chain(&var.upper)
                .chain(&var.lower)
                .any(|b| types::wrapper_primitive(b).is_some());
        }
        eager
    }

    fn return_compatible_at(
        &mut self, r: &Type, t: &Type, site: Option<(&Expr, LiftSite)>,
    ) -> std::result::Result<(), ReturnError> {
        if let Some(a) = ivar(r) {
            if self.needs_instantiation(a, t) {
                // Keep the equality for first(List<T>) as T = Class<?>.
                // When checking overload applicability, capture its result
                // before reducing it against a target such as Class<U>.
                let capture_site = site.filter(|(_, kind)| {
                    matches!(t, Type::Parameterized(..))
                        && (*kind == LiftSite::MethodApplicability && !proper(t)
                            || t.direct_arguments().iter().any(|arg|
                                ivar(arg).is_some_and(|i| self.vars[i].diamond_parameter))
                                && self.vars[a].eq.iter().any(|ty| wildcarded(ty) && proper(ty)))
                });
                if self.recorded.is_some() {
                    // The variables of its node in the inference graph are instantiated with it.
                    self.solve_any(&[a]).ok_or(ReturnError::Incompatible)?;
                    let value = self.vars[a].eq.iter().find(|t| proper(t)).cloned().ok_or(ReturnError::Incompatible)?;
                    let value = match site {
                        Some((expr, _)) if wildcarded(&value) => types::capture_conversion(self.classes, value, expr),
                        _ => value,
                    };
                    return self.compatible(&value, t).map_err(|_| ReturnError::Incompatible);
                }
                let Some(values) = self.clone().solve() else {
                    // The variables of sibling arguments need not have a solution yet.
                    let mut attempt = self.clone();
                    attempt.resolve_some(&[a], false).ok_or(ReturnError::Incompatible)?;
                    let value = attempt.vars[a].eq.iter().find(|t| proper(t)).cloned();
                    let value = value.ok_or(ReturnError::Incompatible)?;
                    return self.add_eq(a, value.clone())
                        .and_then(|()| self.compatible(&value, t))
                        .map_err(|_| ReturnError::Incompatible);
                };
                self.add_eq(a, values[a].clone())
                    .map_err(|_| ReturnError::Incompatible)?;
                let captured;
                let result = if let Some((expr, _)) = capture_site && wildcarded(&values[a]) {
                    captured = types::capture_conversion(self.classes, values[a].clone(), expr);
                    &captured
                } else {
                    &values[a]
                };
                return self
                    .compatible(result, t)
                    .map_err(|_| ReturnError::Instantiated(a, values));
            }
            // javac checks a primitive target against its box by subtyping.
            if let Some(b) = boxed(t) {
                return self.subtype(r, &b).map_err(|_| ReturnError::Incompatible);
            }
        }
        if matches!(site, Some((_, LiftSite::MethodApplicability))) && proper(t) && self.captures_result(r, t) {
            return Err(ReturnError::Incompatible);
        }
        self.project_recursive_reader(r, t);
        // In Pair<A, B extends List<A>>, the result Pair<T, ?> carries
        // B's declared upper bound. Reduce it against ? extends List<K>
        // before solving T. Leave the other arguments unchanged.
        if let (Type::Parameterized(owner, args), Type::Parameterized(name, to)) = (r, t)
            && owner == name
            && args.iter().zip(to).any(|(a, b)| matches!((a, b), (Type::Wildcard, Type::Extends(_))))
        {
            let origin = site.map(|(expr, _)| CaptureSite::of(expr)).unwrap_or_else(|| CaptureSite::of(r));
            let captured = types::capture_at(self.classes, r.clone(), origin);
            let mut projected = args.clone();
            for ((arg, want), cap) in projected.iter_mut().zip(to).zip(captured.direct_arguments()) {
                if matches!(&*arg, Type::Wildcard) && matches!(want, Type::Extends(_))
                    && let Type::Capture(c) = cap
                {
                    *arg = Type::Extends(Box::new(c.upper.clone()));
                }
            }
            return self.compatible(&Type::Parameterized(owner.clone(), projected), t)
                .map_err(|_| ReturnError::Incompatible);
        }
        self.compatible(r, t).map_err(|_| ReturnError::Incompatible)
    }

    pub(super) fn generic_supertypes(&self, t: &Type) -> Vec<String> {
        self.supertypes_where(t, generic_class)
    }

    fn supertypes_where(&self, t: &Type, keep: impl Fn(&crate::syntax::Class) -> bool) -> Vec<String> {
        let Some(name) = t.class_name() else {
            return vec![];
        };
        let Ok(class) = self.classes.get(&name) else {
            return vec![];
        };
        let Ok(supers) = self.classes.superclasses(&class.name) else {
            return vec![];
        };
        let Ok(interfaces) = types::interfaces(class, &supers, self.classes) else {
            return vec![];
        };
        std::iter::once(class)
            .chain(supers)
            .chain(interfaces)
            .filter(|c| keep(c))
            .map(|c| c.name.clone())
            .collect()
    }

    pub(super) fn dependent_declarations(&self) -> bool {
        self.vars.iter().enumerate().any(|(i, v)| {
            v.capture.is_none()
                && !v.diamond_parameter
                && v.upper.iter().take(v.declared_upper_count).any(|t| {
                    let mut depends = false;
                    visit(t, &mut |other| depends |= other != i);
                    depends
                })
        })
    }
}

impl<'e> Solver<'_, '_, 'e> {
    /// Reduces ‹arg → F› for any argument expression.
    pub(super) fn argument(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        self.lifted_argument(ctx, arg, f).map(drop)
    }

    pub(super) fn pertinent_argument(
        &mut self,
        ctx: &Context<'_, '_>,
        arg: &'e Expr,
        param: &Type,
    ) -> Option<()> {
        if ctx.pertinent_reference_branch(arg) {
            self.branch_operands(ctx, arg, param)
        } else {
            self.argument(ctx, arg, param)
        }
    }

    pub(super) fn branch_operands(
        &mut self,
        ctx: &Context<'_, '_>,
        arg: &'e Expr,
        param: &Type,
    ) -> Option<()> {
        specificity::all_results(arg, &mut |part| self.argument(ctx, part, param).is_some())
            .then_some(())
    }

    /// Like `argument`, also returning the type of a generic method invocation or
    /// diamond allocation in terms of its lifted inference variables.
    pub(super) fn lifted_argument(
        &mut self,
        ctx: &Context<'_, '_>,
        arg: &'e Expr,
        f: &Type,
    ) -> Option<Option<Type>> {
        self.lifted_input(ctx, arg, f, LiftSite::Argument)
    }

    pub(super) fn result_operand(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        self.result_operand_at(ctx, arg, f, LiftSite::Result)
    }

    fn result_operand_at(
        &mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type, site: LiftSite,
    ) -> Option<()> {
        if poly(arg) { return self.operand(ctx, arg, f); }
        self.lifted_input(ctx, arg, f, site).map(drop)
    }

    pub(super) fn lifted_input(
        &mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type, site: LiftSite,
    ) -> Option<Option<Type>> {
        if self.applicability_only && self.deferred_callback_branch(ctx, arg, f) {
            self.defer(arg, f);
            return Some(None);
        }
        if poly(arg) {
            return self.functional(ctx, arg, f).map(|()| None);
        }
        // javac: a conditional or switch with a stuck functional result is one deferred node.
        if self.jls
            && matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
            && !self.node_variables(ctx, arg, f, true, &mut None).is_empty()
        {
            self.defer(arg, f);
            return Some(None);
        }
        if matches!(arg, Expr::Switch(_)) {
            if self.applicability_only && ctx.has_nested_callback(arg) {
                // Each yield must see the pattern bindings and locals of its own arm.
                self.defer(arg, f);
                return Some(None);
            }
            let target = self.instantiate(f);
            // javac checks the references with the variables of this inference.
            if proper(&target) && (self.recorded.is_none() || reference_results(arg).next().is_none()) {
                let mut pool = Pool::default();
                let mut probe = ctx.type_probe(&mut pool);
                probe.checked_argument(arg, &target, None).ok()?;
                self.unchecked |= probe.unchecked_argument;
                return Some(None);
            }
        }
        if let Expr::Call(_, _, _, None, _) = arg
            && !ctx.standalone_call(arg).ok()?
        {
            // A generic method invocation is a poly expression: its inference
            // variables join this bound set (JLS 18.5.2.2).
            let mut attempt = self.clone();
            attempt.unchecked = false;
            // A result expression can be the first constraint on the
            // enclosing variable. A class-bounded factory cannot supply
            // the entire array, even before that variable is resolved.
            let array_result = site.result() && ivar(f).is_some_and(|i| {
                let v = &self.vars[i];
                v.upper.iter().all(|t| is_object(t)
                    || matches!(t, Type::Array(c, _) if proper(c))
                    || matches!(t, Type::Object(name) if matches!(name.as_str(), "java/lang/Cloneable" | "java/io/Serializable")))
                    && v.eq.is_empty() && v.lower.iter().all(|t| matches!(t, Type::Array(..)))
            });
            let array_input = if let Type::Array(t, _) = f && let Some(i) = ivar(t) {
                let v = &self.vars[i];
                // An invariant sibling such as List<T> can fix the component
                // of T[] to a class or an intersection before lifting.
                v.eq.iter().any(|bound| matches!(bound, Type::Object(_))
                    || matches!(bound, Type::Intersection(_)) && proper(bound))
                    // Array siblings may still contain inference variables.
                    || applicability::plain_array_factory(ctx, arg, self, i, site)
            } else {
                false
            };
            attempt.check_array_rank = array_result || array_input;
            attempt.lambda_result = site == LiftSite::Result;
            if let Some(result) = attempt.lift_call_inner(ctx, arg, true) {
                attempt.lambda_result = false;
                // An unchecked invocation contributes its erased result (JLS 15.12.2.6).
                // A nested argument alone can set the flag, so verify erasure
                // before dropping the constraints of the lifted call.
                // javac reduces an implicit lambda with proper inputs before the target
                // joins, but not while it is still selecting a method.
                let eager = std::mem::replace(&mut attempt.unchecked, self.unchecked);
                let unchecked = eager || !self.applicability_only && !self.overload_phase
                    && attempt.late_unchecked_callback(ctx, arg, self.deferred.len());
                if unchecked
                    && matches!(super::array_leaf(&result), Type::Inference(_) | Type::Parameterized(..))
                    && let Some(actual) = ctx.evidence(arg)
                    && match super::array_leaf(&result) {
                        // A result variable is erased after instantiation.
                        Type::Inference(_) => proper(&actual) && actual == actual.erased(),
                        _ => actual == result.erased(),
                    }
                {
                    self.late_erasure |= u32::from(!eager);
                    let actual = if (self.applicability_only || self.overload_phase)
                        && attempt.deferred.len() > self.deferred.len()
                        && ivar(&result).is_some()
                    {
                        let erased = self.selection_type(ctx, arg).unwrap_or_else(|| actual.clone());
                        self.late_erasure |= u32::from(erased != actual);
                        erased
                    } else {
                        actual
                    };
                    self.standalone_argument(ctx, arg, actual, f)?;
                    return Some(None);
                }
                // Its erased result is unknown when a reference in it needs the joint solution.
                if eager && self.recorded.is_some() && nested_references(arg) {
                    return None;
                }
                if array_result
                    && let Type::Array(t, _) = &result
                    && let Some(i) = ivar(t)
                    && i >= self.vars.len()
                    && attempt.vars[i].upper.iter().all(is_object)
                    && attempt.vars[i].lower.len() == 1
                    && let Some(child) = attempt.vars[i].lower.first().and_then(ivar)
                    && child > i && attempt.vars[child].lower.is_empty()
                    && attempt.vars[child].declared_upper_count == 1
                    && matches!(attempt.vars[child].upper.first(), Some(t @ Type::Object(_)) if !is_object(t))
                {
                    attempt.vars[i].factory_component = true;
                }
                attempt.check_array_rank = self.check_array_rank;
                // A parameterized bound cannot admit an array. For a nested
                // array argument, retry by element also for a single class bound.
                // Linked variables and interface intersections still need
                // joint inference.
                if matches!(f, Type::Array(..))
                    && let Some(a) = ivar(&result)
                    && let var = &attempt.vars[a]
                    && (var.upper.iter().any(|u| matches!(u, Type::Parameterized(..)))
                        || self.check_array_rank
                            && var.declared_upper_count == 1
                            && var.upper.first().is_some_and(|u| {
                                !is_object(u) && matches!(u, Type::Object(name)
                                    if ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0))
                            }))
                {
                    return None;
                }
                if !self.applicability_only {
                    attempt.prepare_callback_result(ctx, &result, self.deferred.len());
                    attempt.settle_primitive_result(ctx, &result, f, self.deferred.len());
                }
                *self = attempt;
                if matches!(site, LiftSite::Argument | LiftSite::MethodApplicability) {
                    self.fix_recursive_capture(&result, f)?;
                }
                self.record_result(&result, f);
                self.return_compatible_at(&result, f, Some((arg, site))).ok()?;
                return Some(Some(result));
            }
        }
        if let Expr::Conditional(_, yes, no, _) = arg
            && !standalone_conditional(ctx, yes, no)
        {
            // A reference conditional pushes its target to both operands (JLS 18.2.1).
            let mut attempt = self.clone();
            let scopes = BranchScopes::collect(ctx, arg)?;
            // A reference conditional with only null siblings has one
            // contributing operand. Reduce it once, retaining the normal
            // retry path when it cannot use the target.
            if f.reference() && matches!(scopes, BranchScopes::Outer)
                && let Some(call) = nested_conditional_call(arg)
            {
                if attempt.lifted_input(ctx, call, f, LiftSite::BranchSibling).is_some() {
                    *self = attempt;
                    return Some(None);
                }
                attempt = self.clone();
            }
            if attempt.scoped_result(ctx, yes, f, &scopes, site.branch()).is_some()
                && attempt.scoped_result(ctx, no, f, &scopes, site.branch()).is_some()
            {
                *self = attempt;
                return Some(None);
            }
            if self.applicability_only {
                return None;
            }
            if site.result() && self.jls {
                // The standalone type only describes the failure.
                let actual = ctx.evidence(arg)?;
                let mut check = self.clone();
                if check.standalone_argument(ctx, arg, actual, f).is_none() {
                    *self = check;
                } else if self.branch_failures {
                    *self = attempt;
                }
                return None;
            }
        }
        if let Expr::Switch(switch) = arg {
            let mut attempt = self.clone();
            let results = specificity::switch_results(switch);
            // JLS 15.28.1: a switch in an invocation context is a poly expression; each
            // result is compatible with the target.
            if self.jls
                || results
                    .iter()
                    .any(|r| poly(r) || has_implicit_call_result(r))
                || self.infer_captures
            {
                let scopes = BranchScopes::collect(ctx, arg)?;
                if results
                    .iter()
                    .all(|r| attempt.scoped_result(ctx, r, f, &scopes, site.branch()).is_some())
                {
                    *self = attempt;
                    return Some(None);
                }
                if self.applicability_only {
                    return None;
                }
                if self.jls && attempt.failure.is_some() {
                    *self = attempt;
                    return None;
                }
            }
        }
        if let Some(allocation) = ctx.diamond_allocation(arg) {
            // Typing an anonymous diamond standalone would fix its superclass.
            let mut attempt = self.clone();
            attempt.unchecked = false;
            if let Some(result) = attempt.lift_diamond(ctx, &allocation) {
                // JLS 18.5.2.1: an unchecked invocation contributes its erased type, inferred
                // apart from this context.
                let unchecked = attempt.unchecked || !self.applicability_only && !self.overload_phase
                    && attempt.late_unchecked_callback(ctx, arg, self.deferred.len());
                if unchecked && !allocation.anonymous {
                    let erased = result.erased();
                    self.compatible(&erased, f).ok()?;
                    return Some(Some(erased));
                }
                attempt.unchecked |= self.unchecked;
                *self = attempt;
                self.record_result(&result, f);
                self.compatible(&result, f).ok()?;
                return Some((!allocation.anonymous).then_some(result));
            }
            if allocation.anonymous {
                return None;
            }
        }
        let actual = ctx.evidence(arg)?;
        // A lambda result contributes its own type as a
        // lower bound. Widening CAP to BaseStream<T, CAP> as for an
        // invocation argument loses CAP <: BaseStream<T, CAP>.
        if site == LiftSite::Result && matches!(actual, Type::Capture(_)) {
            // For s -> s.sequential(), the return type is the occurrence
            // of s inside its own bound. Reuse the local's full bound
            // only for the identical capture, including the capture site.
            let bound = if matches!(arg, Expr::Call(..)) {
                ctx.locals.iter().rev().find(|(_, t)| *t == actual).map_or(&actual, |(_, t)| t)
            } else {
                &actual
            };
            self.compatible(bound, f).ok()?;
        } else {
            self.standalone_argument(ctx, arg, actual, f)?;
        }
        Some(None)
    }

    /// The type of `call` while a method is still being selected: solved without its deferred
    /// callbacks, and erased if unchecked.
    pub(super) fn selection_type(&self, ctx: &Context<'_, '_>, call: &Expr) -> Option<Type> {
        let mut alone = Solver::new(self.classes);
        alone.applicability_only = true;
        let result = alone.lift_call(ctx, call)?;
        alone.deferred.clear();
        let values = alone.solution()?;
        let result = Solver::apply(&result, &values);
        Some(if alone.unchecked { result.erased() } else { result })
    }

    /// Whether a callback deferred by the lifted `call` can be reduced already, and needs an
    /// unchecked conversion. Each enclosing lambda asks again.
    pub(super) fn late_unchecked_callback(&self, ctx: &Context<'_, '_>, call: &Expr, deferred: usize) -> bool {
        let check = || self.deferred[deferred..].iter().any(|node| {
            poly(node.expr) && node.scopes.with_scope(ctx, node.expr, |ctx| {
                self.ready_unchecked_callback(ctx, node.expr, &node.formal)
            })
        });
        if self.deferred.len() == deferred || ctx.locals.iter().any(|(_, ty)| !proper(ty)) {
            return check();
        }
        let key = ctx.memo_key(
            std::ptr::from_ref(call) as usize,
            ("late", self.jls, self.infer_captures, self.proper_first, self.uninferred_nodes, self.target_first, self.fresh_prefix.as_deref()),
            &[],
        );
        let probes = ctx.probes.get_or_init(Default::default);
        if let Some(late) = probes.borrow().late.get(&key) {
            return *late;
        }
        let late = check();
        probes.borrow_mut().late.insert(key, late);
        late
    }

    pub(super) fn standalone_argument(
        &mut self,
        ctx: &Context<'_, '_>,
        arg: &Expr,
        mut actual: Type,
        f: &Type,
    ) -> Option<()> {
        if matches!(actual, Type::Capture(_)) && &actual != f {
            actual = actual.capture_upper_bound();
        }
        if actual == Type::Null {
            return f.accepts_null().then_some(());
        }
        let actual = types::capture_conversion(ctx.classes, actual, arg);
        // The fresh variables of a standalone expression are types; a nested generic call
        // leaves its own open.
        let poly = super::poly_argument(ctx, arg);
        let actual = if poly { self.project_nested_captures(actual) } else { actual };
        let actual = self.lift(&actual, poly)?;
        if let Some(merges) = &mut self.merges
            && let Some(i) = ivar(f)
        {
            let ty = boxed(&actual).unwrap_or_else(|| actual.clone());
            if !merges.direct.iter().any(|(j, known, _)| *j == i && *known == ty) {
                let instance = type_instance(ctx, arg, &actual);
                merges.direct.push((i, ty, instance));
            }
        }
        self.compatible(&actual, f).ok()
    }

    fn defer(&mut self, expr: &'e Expr, formal: &Type) {
        self.had_deferred = true;
        self.deferred.push(Deferred { position: self.position, ..Deferred::outer(expr, formal) });
    }

    pub(super) fn scoped_operand(
        &mut self,
        ctx: &Context<'_, '_>,
        expr: &'e Expr,
        formal: &Type,
        scopes: &BranchScopes,
    ) -> Option<()> {
        self.scoped_result(ctx, expr, formal, scopes, LiftSite::Result)
    }

    fn scoped_result(
        &mut self,
        ctx: &Context<'_, '_>,
        expr: &'e Expr,
        formal: &Type,
        scopes: &BranchScopes,
        site: LiftSite,
    ) -> Option<()> {
        self.scoped_reduction(ctx, expr, scopes, |s, p| s.result_operand_at(p, expr, formal, site))
    }

    pub(super) fn scoped_reduction(
        &mut self,
        ctx: &Context<'_, '_>,
        expr: &'e Expr,
        scopes: &BranchScopes,
        reduce: impl FnOnce(&mut Self, &Context<'_, '_>) -> Option<()>,
    ) -> Option<()> {
        let first = self.deferred.len();
        scopes.with_scope(ctx, expr, |p| reduce(self, p))?;
        scopes.adopt(expr, &mut self.deferred[first..]);
        Some(())
    }

    pub(super) fn operand(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        if poly(arg) {
            if matches!(f, Type::Array(..)) {
                return None;
            }
            if pertinent(ctx, arg, f) {
                return self.functional(ctx, arg, f);
            }
            self.defer(arg, f);
            Some(())
        } else {
            self.argument(ctx, arg, f)
        }
    }

    /// Adds the constraints of the arguments of a lifted invocation, deferring the
    /// functional ones (JLS 18.5.2.2).
    pub(super) fn lift_arguments(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        params: &[Type],
    ) -> Option<()> {
        if params.len() != args.len() {
            return None;
        }
        let outer = self.position;
        for (i, (arg, param)) in args.iter().zip(params).enumerate() {
            self.position = Some(i as u32);
            self.operand(ctx, arg, param)?;
        }
        self.position = outer;
        Some(())
    }

    /// Reduces the deferred functional arguments, dropping those that do not fit.
    pub(super) fn reduce_deferred(&mut self, ctx: &Context<'_, '_>) -> Option<()> {
        self.reduce_deferred_in(ctx, &BranchScopes::default())
    }

    pub(super) fn reduce_deferred_in(&mut self, ctx: &Context<'_, '_>, scopes: &BranchScopes) -> Option<()> {
        for arg in std::mem::take(&mut self.deferred) {
            let mut attempt = self.clone();
            if scopes
                .with_scope(ctx, arg.expr, |ctx| {
                    attempt.functional(ctx, arg.expr, &arg.formal)
                })
                .is_some()
            {
                *self = attempt;
            }
        }
        Some(())
    }

    /// JLS 18.5.2.2: reduces each node once its input variables are resolved; when every
    /// node is stuck, resolves the input variables of one whose inputs no other node's
    /// outputs influence (javac `pickDeferredNode` + `solveAny`).
    pub(super) fn reduce_nodes(
        &mut self,
        ctx: &Context<'_, '_>,
        nodes: Vec<Deferred<'e>>,
        scopes: &BranchScopes,
    ) -> Option<Vec<*const Expr>> {
        self.reduce_nodes_until_failure(ctx, nodes, scopes, false)
    }

    // Choose the first node whose inputs do not depend on another
    // node's outputs. Walk its dependencies once for all candidate outputs.
    fn pick_stuck_node(&self, inputs: &[Vec<usize>], outputs: &[Vec<usize>]) -> usize {
        if inputs.len() == 1 {
            return 0;
        }
        // Use inputs.len() for a shared output: it blocks every candidate,
        // including its producers. Stop at the first dependency on another node.
        let mut producer = vec![None; self.vars.len()];
        for (j, out) in outputs.iter().enumerate() {
            for &b in out {
                if let Some(slot) = producer.get_mut(b) {
                    *slot = Some(if slot.is_some_and(|old| old != j) { inputs.len() } else { j });
                }
            }
        }
        // Mark with the node index so each walk starts with a fresh set.
        let mut seen = vec![inputs.len(); self.vars.len()];
        let mut pending = Vec::new();
        'candidate: for (i, variables) in inputs.iter().enumerate() {
            pending.extend_from_slice(variables);
            while let Some(a) = pending.pop() {
                if seen[a] == i {
                    continue;
                }
                if producer[a].is_some_and(|j| j != i) {
                    pending.clear();
                    continue 'candidate;
                }
                seen[a] = i;
                let var = &self.vars[a];
                for t in var.eq.iter().chain(&var.upper).chain(&var.lower) {
                    visit(t, &mut |d| {
                        if seen[d] != i {
                            pending.push(d);
                        }
                    });
                }
            }
            return i;
        }
        0
    }

    pub(super) fn reduce_nodes_until_failure(
        &mut self,
        ctx: &Context<'_, '_>,
        mut nodes: Vec<Deferred<'e>>,
        scopes: &BranchScopes,
        stop: bool,
    ) -> Option<Vec<*const Expr>> {
        let mut failed = vec![];
        // Each node keeps its formal type through reduction. Its descriptor
        // is stable, but the unresolved variables in it change on every pass.
        let mut signatures = Vec::new();
        loop {
            nodes.append(&mut self.deferred);
            if nodes.is_empty() {
                return Some(failed);
            }
            signatures.resize_with(nodes.len(), || None);
            // A ready node wins immediately. Only a fully stuck set needs the dependency graph.
            let mut stuck = Vec::new();
            let ready = nodes.iter().zip(&mut signatures).position(|(n, sig)| {
                let inputs = self.node_variables(ctx, n.expr, &n.formal, true, sig);
                let ready = inputs.is_empty();
                stuck.push(inputs);
                ready
            });
            let pick = ready.unwrap_or_else(|| {
                let outputs: Vec<_> = nodes
                    .iter()
                    .zip(&mut signatures)
                    .map(|(n, sig)| self.node_variables(ctx, n.expr, &n.formal, false, sig))
                    .collect();
                self.pick_stuck_node(&stuck, &outputs)
            });
            if !stuck[pick].is_empty() && self.recorded.is_some() {
                self.solve_any(&stuck[pick])?;
                continue;
            }
            if !stuck[pick].is_empty() {
                let inputs = stuck[pick].as_slice();
                // In a callback V -> U, resolve the parent first when T
                // has no proper lower bound. Otherwise the target for V
                // can needlessly constrain the callback result.
                if nodes.len() == 1 && let [v] = *inputs
                    && let Some((_, output)) = &signatures[pick]
                    && let Some(u) = self.declared_parent(v)
                    && ivar(output) == Some(u)
                    && let Some(t) = self.declared_parent(u)
                    && self.vars[v].lower.is_empty()
                    && self.vars[v].has_upper_target()
                    && self.vars[u].lower.iter().all(|ty| ivar(ty) == Some(v))
                    && self.vars.get(t)?.lower.iter().all(|ty| ivar(ty).is_some())
                {
                    self.resolve_some(&[u, v], false)?;
                } else {
                    self.resolve_some(inputs, false)?;
                }
            }
            let signature = signatures.remove(pick);
            let node = nodes.remove(pick);
            let alone = nodes.is_empty() && failed.is_empty();
            match self.reduce_node(ctx, &node, signature, scopes, alone) {
                Ok(()) if self.recorded.is_some() => {
                    let nested = std::mem::take(&mut self.deferred);
                    nodes.extend(self.complete_nested(ctx, nested, scopes)?);
                }
                Ok(()) => {}
                Err(attempt) => {
                    if stop && attempt.failure.is_some() {
                        *self = *attempt;
                        failed.push(std::ptr::from_ref(node.expr));
                        return Some(failed);
                    }
                    if self.node_failure.is_none() {
                        self.node_failure = attempt.failure_message();
                    }
                    if pertinent(ctx, node.expr, &node.formal) {
                        return None;
                    }
                    failed.push(std::ptr::from_ref(node.expr));
                }
            }
        }
    }

    /// javac's `DeferredAttrContext.complete` for a call returned from a lambda body. The inference
    /// variables of that call join the enclosing context before its callbacks are attributed, so
    /// those stuck on them are left to the enclosing context. The variables of calls in the bodies
    /// of its own callbacks do not, so it resolves them itself.
    pub(super) fn complete_nested(
        &mut self,
        ctx: &Context<'_, '_>,
        pending: Vec<Deferred<'e>>,
        scopes: &BranchScopes,
    ) -> Option<Vec<Deferred<'e>>> {
        let mut left = vec![];
        let mut local = vec![];
        for node in pending {
            let mut signature = None;
            let stuck = self.node_variables_by(ctx, node.expr, &node.formal, true, &mut signature, &input_variables);
            if !stuck.is_empty() {
                left.push(node);
                continue;
            }
            self.reduce_node(ctx, &node, signature, scopes, false).ok()?;
            let nested = std::mem::take(&mut self.deferred);
            local.extend(self.complete_nested(ctx, nested, scopes)?);
        }
        if !local.is_empty() && !self.reduce_nodes(ctx, local, scopes)?.is_empty() {
            return None;
        }
        Some(left)
    }

    fn reduce_node(
        &mut self,
        ctx: &Context<'_, '_>,
        node: &Deferred<'e>,
        signature: Option<NodeSignature>,
        scopes: &BranchScopes,
        alone: bool,
    ) -> std::result::Result<(), Box<Self>> {
        let waits = implicit_lambda(node.expr)
            || matches!(node.expr, Expr::MethodReference(base, name, ..) if !ctx.exact_reference(base, name));
        let stuck = waits && signature.is_some_and(|(inputs, _)| !inputs.iter().all(proper));
        self.position = if stuck { Some(STUCK) } else { node.position };
        let scopes = match node.scopes {
            BranchScopes::Arms(_) => &node.scopes,
            BranchScopes::Outer => scopes,
        };
        // A node that does not fit proposes no bounds; the invocation's final check
        // reports it.
        // The remaining constraints see the resolved instantiations (JLS 18.5.2.2). A
        // lambda is typed against its resolved inputs and constrains its result itself.
        let instantiated;
        let formal = if matches!(node.expr, Expr::Lambda(_)) {
            node.formal.as_ref()
        } else {
            instantiated = self.instantiate(&node.formal);
            &instantiated
        };
        let mut attempt = self.clone();
        if scopes
            .with_scope(ctx, node.expr, |ctx| {
                if poly(node.expr) {
                    attempt.functional(ctx, node.expr, formal).or_else(|| {
                        if !alone || !self.uninferred_nodes {
                            return None;
                        }
                        // A return constraint on the input itself may resolve
                        // a recursive lower bound. Retry only after the other
                        // callbacks have contributed their constraints.
                        let Expr::MethodReference(base, name, _, _) = node.expr else {
                            return None;
                        };
                        let (_, params, result) = ctx.functional_signature(formal).ok()?;
                        let i = ivar(&result)?;
                        if !input_variables(&params).contains(&i)
                            || !self.vars[i].lower.iter().filter_map(ivar)
                                .any(|a| self.vars[a].recursive_upper(a))
                        {
                            return None;
                        }
                        let out = ctx.exact_reference_result(base, name)?;
                        let mut retry = self.clone();
                        retry.compatible(&out, &result).ok()?;
                        retry.functional(ctx, node.expr, formal)?;
                        attempt = retry;
                        Some(())
                    })
                } else {
                    attempt.argument(ctx, node.expr, formal)
                }
            })
            .is_some()
        {
            *self = attempt;
            Ok(())
        } else {
            Err(Box::new(attempt))
        }
    }

    /// JLS 18.5.1: reduces the pending arguments pertinent to applicability, also those of
    /// nested invocations, and drops the others.
    pub(super) fn reduce_pertinent(&mut self, ctx: &Context<'_, '_>) -> Option<()> {
        while let Some(i) = self
            .deferred
            .iter()
            .position(|n| pertinent(ctx, n.expr, &n.formal))
        {
            let node = self.deferred.remove(i);
            node.scopes
                .with_scope(ctx, node.expr, |ctx| match node.expr {
                    // Each result of a branch is pertinent on its own.
                    Expr::Conditional(..) | Expr::Switch(_) => {
                        let scopes = BranchScopes::collect(ctx, node.expr)?;
                        let mut results = vec![];
                        scopes.all_results(ctx, node.expr, &mut |part| {
                            results.push(part);
                            true
                        });
                        results.into_iter().try_for_each(|part| {
                            self.scoped_operand(ctx, part, &node.formal, &scopes)
                        })
                    }
                    expr if poly(expr) => self.functional(ctx, expr, &node.formal),
                    expr => self.argument(ctx, expr, &node.formal),
                })?;
        }
        self.deferred.clear();
        Some(())
    }

    /// The unresolved input (or output) variables of ‹expr → formal› (JLS 18.5.2.2).
    fn node_variables(
        &self,
        ctx: &Context<'_, '_>,
        expr: &Expr,
        formal: &Type,
        inputs: bool,
        signature: &mut Option<NodeSignature>,
    ) -> Vec<usize> {
        self.node_variables_by(ctx, expr, formal, inputs, signature, &|types| {
            if self.recorded.is_some() {
                return input_variables(types).into_iter().filter(|&a| !self.settled(a)).collect();
            }
            // A direct variable disappears on instantiation exactly when
            // it has a proper equality bound. Avoid cloning its replacement.
            if let [Type::Inference(i)] = types {
                let i = *i as usize;
                return if self.vars.get(i).is_some_and(|v| v.eq.iter().any(proper)) {
                    vec![]
                } else {
                    vec![i]
                };
            }
            let instantiated: Vec<_> = types.iter().map(|t| self.instantiate(t)).collect();
            input_variables(&instantiated)
        })
    }

    fn node_variables_by(
        &self,
        ctx: &Context<'_, '_>,
        expr: &Expr,
        formal: &Type,
        inputs: bool,
        signature: &mut Option<NodeSignature>,
        unresolved: &dyn Fn(&[Type]) -> Vec<usize>,
    ) -> Vec<usize> {
        match expr {
            Expr::Conditional(_, yes, no, _) => {
                let mut all = self.node_variables_by(ctx, yes, formal, inputs, signature, unresolved);
                for v in self.node_variables_by(ctx, no, formal, inputs, signature, unresolved) {
                    if !all.contains(&v) {
                        all.push(v);
                    }
                }
                return all;
            }
            Expr::Switch(switch) => {
                let mut all = vec![];
                for r in specificity::switch_results(switch) {
                    for v in self.node_variables_by(ctx, r, formal, inputs, signature, unresolved) {
                        if !all.contains(&v) {
                            all.push(v);
                        }
                    }
                }
                return all;
            }
            _ => {}
        }
        if !poly(expr) {
            return vec![];
        }
        if let Some(a) = ivar(formal) {
            return if inputs && !unresolved(std::slice::from_ref(formal)).is_empty() {
                vec![a]
            } else {
                vec![]
            };
        }
        let (params, result) = match signature {
            Some(pair) => pair,
            None => {
                let Ok((_, params, result)) = ctx.functional_signature(formal) else {
                    return vec![];
                };
                signature.insert((params, result))
            }
        };
        let implicit = match expr {
            Expr::Lambda(lambda) => lambda.explicit_types.is_empty() && !lambda.params.is_empty(),
            Expr::MethodReference(base, name, _, _) => !ctx.exact_reference(base, name),
            _ => false,
        };
        let mut input = if implicit {
            unresolved(params)
        } else {
            vec![]
        };
        // For (V, U) with V extends U extends T, resolving V first
        // can turn its invocation target into a lower bound on U. Resolve
        // the parent input first, just as for (U, V).
        if let [child, parent] = input[..]
            && self.declared_parent(child) == Some(parent)
            && self.declared_parent(parent).is_some()
        {
            input.swap(0, 1);
        }
        // The nested descriptor inputs can be determined by a sibling
        // argument. Resolve those before checking returned callbacks.
        if (implicit && lambda_returns(expr, |r| matches!(r, Expr::MethodReference(..)))
            || lambda_returns(expr, implicit_lambda))
            && let Ok((_, nested, _)) = ctx.functional_signature(result)
        {
            for v in unresolved(&nested) {
                if !input.contains(&v) {
                    input.push(v);
                }
            }
        }
        if inputs {
            input
        } else {
            let mut output = unresolved(std::slice::from_ref(result));
            output.retain(|v| !input.contains(v));
            output
        }
    }

    pub(super) fn lift_method_arguments(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        params: &[Type],
        variables: std::ops::Range<usize>,
        varargs: bool,
        mut on_result: impl FnMut(Type, &Type, bool),
    ) -> Option<()> {
        let outer = self.position;
        let recorded = self.last_recorded(&variables);
        let mut lift = |solver: &mut Self, index: usize, arg, param: &Type, expanded| {
            let first = solver.deferred.len();
            solver.position = Some(index as u32);
            if poly(arg) {
                solver.operand(ctx, arg, param)?;
            } else if let Some(actual) = solver.lifted_argument(ctx, arg, param)? {
                on_result(actual, param, expanded);
            }
            for pending in &mut solver.deferred[first..] {
                if pending.variables.is_empty() {
                    pending.variables = variables.clone();
                    pending.varargs = expanded;
                }
            }
            solver.position = outer;
            Some(())
        };
        let (prefix, array) = if varargs {
            let (array, prefix) = params.split_last()?;
            (prefix, Some(array))
        } else {
            (params, None)
        };
        let tail = args.get(prefix.len()..)?;
        for (i, (arg, param)) in args.iter().zip(prefix).enumerate() {
            lift(self, i, arg, param, false)?;
        }
        let Some(array) = array else {
            return tail.is_empty().then_some(());
        };
        let Type::Array(element, _) = array else {
            return None;
        };
        if let [last] = tail
            && !poly(last)
            && recorded.is_none()
        {
            let mut fixed = self.clone();
            if lift(&mut fixed, prefix.len(), last, array, false).is_some() {
                *self = fixed;
                return Some(());
            }
        }
        if let Some(index) = recorded {
            self.record_expansion(index);
        }
        tail.iter()
            .enumerate()
            .try_for_each(|(i, arg)| lift(self, prefix.len() + i, arg, element, true))
    }

    /// Adds the inference variables and argument constraints of a nested generic
    /// method invocation, returning its return type in terms of those variables.
    pub(super) fn lift_call(&mut self, ctx: &Context<'_, '_>, call: &'e Expr) -> Option<Type> {
        self.lift_call_inner(ctx, call, false)
    }

    fn lift_call_inner(&mut self, ctx: &Context<'_, '_>, call: &'e Expr, speculative: bool) -> Option<Type> {
        let first = self.captured_calls.as_ref().map_or(0, Vec::len);
        let outer = std::mem::take(&mut self.late_erasure);
        let lifted = self.lift_call_cached(ctx, call, speculative);
        self.late_erasure = outer | self.late_erasure << 1;
        let (declared, method, thrown) = lifted?;
        self.lifted_calls = Some(std::rc::Rc::new(LiftedCall {
            site: std::ptr::from_ref(call) as usize,
            method,
            thrown,
            next: self.lifted_calls.take(),
        }));
        let capture = wildcarded(&declared) && (!self.infer_captures || !proper(&declared));
        let Some(calls) = &self.captured_calls else {
            return if capture {
                self.capture(ctx, declared, CaptureSite::of(call))
            } else {
                Some(declared)
            };
        };
        if !capture && calls.len() == first {
            return Some(declared);
        }
        let actual = if capture {
            self.capture(ctx, declared.clone(), CaptureSite::of(call))?
        } else {
            declared.clone()
        };
        self.captured_calls.as_mut()?.push(CapturedCall {
            site: std::ptr::from_ref(call) as usize,
            target: declared,
            actual: actual.clone(),
        });
        Some(actual)
    }

    pub(super) fn lifted_method(&self, call: &Expr) -> Option<&LiftedCall> {
        let site = std::ptr::from_ref(call) as usize;
        let mut link = self.lifted_calls.as_deref();
        while let Some(lifted) = link {
            if lifted.site == site {
                return Some(lifted);
            }
            link = lifted.next.as_deref();
        }
        None
    }

    fn result_captures(&self, ty: &Type) -> Vec<usize> {
        let mut pending = vec![];
        visit(ty, &mut |a| pending.push(a));
        let mut seen = vec![false; self.vars.len()];
        let mut captures = vec![];
        while let Some(a) = pending.pop() {
            if std::mem::replace(&mut seen[a], true) {
                continue;
            }
            if self.vars[a].capture.is_some() {
                captures.push(a);
            } else {
                pending.extend(self.depends(a));
            }
        }
        captures
    }

    pub(super) fn lift_captured_call(
        &mut self,
        ctx: &Context<'_, '_>,
        call: &'e Expr,
        projected: &mut Vec<usize>,
    ) -> Option<(Type, Type)> {
        if matches!(call, Expr::Call(_, _, _, Some(_), _)) {
            return self
                .lift_wildcard_result(ctx, call)
                .map(|(declared, lifted, _)| (declared, lifted));
        }
        let first = self.captured_calls.as_ref()?.len();
        let nested = matches!(call, Expr::Call(_, _, args, None, _) if args.iter().any(has_implicit_call_result));
        let declared =
            self.lift_call_result(ctx, call, |ty| !proper(ty) && (wildcarded(ty) || nested))?;
        let actual = if wildcarded(&declared) {
            self.capture(ctx, declared.clone(), CaptureSite::of(call))?
        } else {
            if self.captured_calls.as_ref()?.len() == first {
                return None;
            }
            let capture = self.result_captures(&declared);
            if capture.is_empty() {
                return None;
            }
            projected.extend(capture);
            declared.clone()
        };
        Some((declared, actual))
    }

    fn lift_call_result(
        &mut self,
        ctx: &Context<'_, '_>,
        call: &'e Expr,
        accepts: impl FnOnce(&Type) -> bool,
    ) -> Option<Type> {
        self.lift_call_method(ctx, call, accepts)
            .map(|(result, ..)| result)
    }

    /// `lift_call_result`, also returning the invoked method and its thrown types.
    pub(super) fn lift_call_method(
        &mut self,
        ctx: &Context<'_, '_>,
        call: &'e Expr,
        accepts: impl FnOnce(&Type) -> bool,
    ) -> Option<(Type, usize, Box<[Type]>)> {
        let lambda_result = std::mem::take(&mut self.lambda_result);
        let Expr::Call(receiver, name, args, None, site) = call else {
            return None;
        };
        let (receiver_type, mut methods) = invoked_methods(ctx, receiver.as_deref(), name, args)?;
        // JLS 15.12.2.1: only potentially applicable candidates.
        methods.retain(|m| potentially_applicable(ctx, m, receiver_type.as_ref(), args));
        let method = match methods.as_slice() {
            [method] => method,
            _ if self.jls => self.nested_overload(ctx, receiver_type.as_ref(), &methods, args)?,
            _ => {
                // Fixed arity precedes variable arity in overload resolution.
                let mut fixed: Vec<_> = methods
                    .iter()
                    .filter(|m| m.params.len() == args.len())
                    .collect();
                if fixed.len() > 1 {
                    // Standalone argument types rule out candidates by their erased parameters.
                    fixed.retain(|m| {
                        args.iter().zip(&m.params).all(|(arg, param)| {
                            poly(arg)
                                || ctx.evidence(arg).is_none_or(|ty| {
                                    ctx.convertible(&ty, &param.erased(), true).unwrap_or(true)
                                })
                        })
                    });
                }
                match *fixed.as_slice() {
                    [method] if method.flags & VARARGS == 0 => method,
                    _ => return None,
                }
            }
        };
        if method.fixed_parameters {
            return None;
        }
        let receiver_type = match receiver_type {
            None if receiver.is_none() && method.flags & STATIC == 0 => {
                Some(types::instance_type(ctx.classes, method.owner).ok()?)
            }
            // A lifted invocation needs the same receiver capture as a standalone
            // call. Otherwise substituting ? extends B for T in ? super T
            // gives the nested lambda a wildcard instead of its capture.
            Some(ty) if let Some(base) = receiver => {
                Some(types::capture_receiver(self.classes, ty, base))
            }
            other => other,
        };
        // For adjacent <T> T id(T) calls the outer variable only
        // forwards the inner lower bounds. Keep both calls for emission,
        // and retain the full bound chain when tracing diagnostics.
        // As in equivalent(), a binary and a source declaration have
        // distinct bounds even when their signatures are identical.
        if let [inner @ Expr::Call(_, _, nested, None, _)] = args.as_slice()
            && matches!(nested.as_slice(), [Expr::Call(..)])
            && self.trace.is_none() && self.origins.is_none() && self.merges.is_none() && self.recorded.is_none()
            && methods.len() == 1 && !method.raw_receiver && method.flags & VARARGS == 0
            && method.generic() && matches!(method.params.as_slice(), [p] if p == &method.result)
        {
            let mut probe = Solver::new(ctx.classes);
            if let Some(sig) = probe.method_type(method.owner, receiver_type.as_ref(), method)
                && sig.thrown.is_empty() && probe.vars.len() == 1
                && probe.vars[0].upper.iter().all(is_object)
                && ivar(&sig.result) == Some(0)
                && matches!(sig.params.as_slice(), [p] if p == &sig.result)
                && applicability::matching_identity(ctx, inner, probe.vars[0].binary)
            {
                let result = self.lift_call(ctx, inner)?;
                return accepts(&result).then(|| (result, std::ptr::from_ref(method.method) as usize, Box::default()));
            }
        }
        let first = self.vars.len();
        let MethodType { params, result, thrown } =
            self.method_type(method.owner, receiver_type.as_ref(), method)?;
        let end = self.vars.len();
        if let Some(site) = site {
            self.record_call(site.arguments, method, first..end);
        }
        let mut expanded = method.flags & VARARGS != 0;
        if self.last_recorded(&(first..end)).is_some() && (expanded || !self.overload_phase) {
            let ambiguous = !self.overload_phase && methods.len() > 1
                && matches!(ctx.applicable_overload(receiver_type.as_ref(), &methods, args), Ok(Some((.., Some(_)))));
            // The phase that the method is applicable in, apart from the enclosing inference.
            match applicable_arity(ctx, method, receiver_type.as_ref(), args) {
                Some(arity) if !ambiguous => expanded = arity,
                _ => self.recorded = None,
            }
        }
        if !accepts(&result) {
            return None;
        }
        if let (Some(merges), Expr::Call(.., Some(site))) = (&mut self.merges, call) {
            merges.sites.push((site.arguments, first..end));
        }
        let deferred = self.deferred.len();
        let captured = self.captured_calls.as_ref().map_or(0, Vec::len);
        self.lift_method_arguments(
            ctx,
            args,
            &params,
            first..end,
            expanded,
            |_, _, _| {},
        )?;
        // javac completes the ready callbacks of a call that a lambda returns before that call
        // joins the enclosing inference, which then sees the result of the call alone.
        let plain_result = ivar(&result).is_some_and(|r| {
            let var = &self.vars[r];
            (first..end).contains(&r) && var.upper.iter().take(var.declared_upper_count).all(proper)
        });
        if lambda_result && plain_result && self.trace.is_some() && !self.overload_phase && !self.applicability_only {
            self.reduce_ready_now(ctx, deferred, true);
        } else {
            self.reduce_ready(ctx, deferred);
        }
        if self.trace.is_some() {
            self.incorporate_declared(first..end)?;
        }
        if result == Type::Void {
            return None;
        }
        // A proper result does not participate in enclosing inference.
        // Keep standalone exception attribution also when an argument's
        // upper bound needs narrowing or the variables have linked bounds.
        let thrown = if !thrown.is_empty() && !proper(&result)
            && (first..end).all(|i| self.independent_bounds(i))
        {
            thrown.into_boxed_slice()
        } else {
            Box::default()
        };
        let mut roots = self.invocation_roots(&result, first, deferred, captured);
        // When a supplier returns a call with a deferred callback, javac
        // includes the returned call's result in the bounds it reports.
        // Keep that variable as a root when minimizing the diagnostic.
        if self.trace.is_some() && deferred < self.deferred.len()
            && matches!(args.as_slice(), [Expr::Lambda(lambda)] if lambda.params.is_empty())
            && let Some(r) = ivar(&result)
            && (first..end).contains(&r)
        {
            roots.extend(self.vars[r].lower.iter().filter_map(ivar));
        }
        // javac solves a call with a proper result on its own, without dropping any variables.
        let merges = self.merges.take_if(|_| proper(&result));
        self.minimize(first, roots, lambda_result);
        self.merges = merges.or(self.merges.take());
        Some((result, std::ptr::from_ref(method.method) as usize, thrown))
    }

    /// Reduces the callbacks from `first` on whose inputs are known before `minimize` finds which
    /// variables stand for others. Only their results can make these differ.
    pub(super) fn reduce_ready(&mut self, ctx: &Context<'_, '_>, first: usize) {
        if self.merges.is_some() {
            self.reduce_ready_now(ctx, first, false);
        }
    }

    /// With `checked`, a callback whose result needs an unchecked conversion stays deferred.
    fn reduce_ready_now(&mut self, ctx: &Context<'_, '_>, first: usize, checked: bool) {
        for node in self.deferred.split_off(first) {
            let ready = ctx.functional_signature(&node.formal)
                .is_ok_and(|(_, inputs, _)| inputs.iter().all(proper));
            let mut attempt = self.clone();
            attempt.unchecked &= !checked;
            if ready && node.scopes
                .with_scope(ctx, node.expr, |ctx| attempt.functional(ctx, node.expr, &node.formal))
                .is_some()
                && !(checked && attempt.unchecked)
            {
                attempt.unchecked |= self.unchecked && checked;
                *self = attempt;
            } else {
                self.deferred.push(node);
            }
        }
    }

    /// javac's `Infer.roots`: the variables that the result, the callbacks and the thrown types of a
    /// nested invocation mention, whose variables start at `first`.
    pub(super) fn invocation_roots(
        &self, result: &Type, first: usize, deferred: usize, captured: usize,
    ) -> Vec<usize> {
        let mut roots = vec![];
        let mut root = |t: &Type| visit(t, &mut |i| roots.push(i));
        root(result);
        if !self.overload_phase {
            for node in &self.deferred[deferred..] {
                root(&node.formal);
            }
        }
        for call in self.captured_calls.iter().flatten().skip(captured) {
            root(&call.target);
            root(&call.actual);
        }
        roots.extend((first..self.vars.len()).filter(|&i| self.vars[i].throws));
        roots
    }

    fn independent_bounds(&self, i: usize) -> bool {
        let var = &self.vars[i];
        var.upper.iter().take(var.declared_upper_count).all(|bound| {
            proper(bound) && var.lower.iter().filter_map(ivar).all(|j| {
                let arg = &self.vars[j];
                arg.upper.iter().take(arg.declared_upper_count)
                    .any(|t| proper(t) && self.assignable(t, bound))
            })
        })
    }

    /// javac's `InferenceContext.min`: of the variables from `first` on, which a nested
    /// invocation adds, the enclosing invocation sees only those its roots reach, and a
    /// variable whose bounds equal another's but for each other stands for it. Bounds on
    /// the others are dropped, so nested chains do not grow the enclosing bound set.
    ///
    /// Outside a lambda result, the later checks still need the variables that a recursive one
    /// stands for.
    pub(super) fn minimize(&mut self, first: usize, mut pending: Vec<usize>, lambda_result: bool) {
        let all = first..self.vars.len();
        if all.len() < 2 || self.vars.iter_from(first).any(|v| v.capture.is_some()) {
            return;
        }
        let mut reached = vec![false; self.vars.len()];
        // Mark variables when queued. Their bounds do not change during
        // this search, so another path never needs to enqueue them again.
        pending.retain(|&a| all.contains(&a) && !std::mem::replace(&mut reached[a], true));
        let roots = if self.merges.is_some() { pending.clone() } else { vec![] };
        let mut recursive = vec![];
        let mut next = 0;
        while let Some(&a) = pending.get(next) {
            if pending.len() == all.len() {
                return;
            }
            next += 1;
            let var = &self.vars[a];
            let own_bound = var.upper.iter().any(|t| {
                let mut own_bound = false;
                visit(t, &mut |i| own_bound |= i == a);
                own_bound
            });
            for kind in [Bound::Eq, Bound::Upper, Bound::Lower] {
                for bound in var.bounds(kind) {
                    match ivar(bound) {
                        Some(b) if all.contains(&b) => {
                            if !reached[b] && (own_bound && !lambda_result || !self.equivalent(a, b, kind)) {
                                reached[b] = true;
                                pending.push(b);
                            } else if !reached[b] && own_bound {
                                recursive.push(b);
                            }
                        }
                        _ => visit(bound, &mut |i| {
                            if all.contains(&i) && !std::mem::replace(&mut reached[i], true) {
                                pending.push(i);
                            }
                        }),
                    }
                }
            }
        }
        if self.recorded.is_some() {
            // Each of two kept variables that stand for one another instantiates both.
            let mut equal = vec![];
            for &a in &pending {
                for kind in [Bound::Eq, Bound::Upper] {
                    equal.extend(self.vars[a].bounds(kind).iter().filter_map(ivar)
                        .filter(|&b| all.contains(&b) && reached[b] && self.equivalent(a, b, kind))
                        .map(|b| (a, b)));
                }
            }
            self.recorded.as_mut().unwrap().equal.extend(equal);
        }
        if self.merges.is_some() {
            let mut kept = vec![];
            let mut visited = vec![false; self.vars.len()];
            for &root in &roots {
                self.stands_for(root, first, &mut visited, &mut kept);
            }
            kept.retain(|&(b, _)| !reached[b]);
            let merges = self.merges.as_mut().unwrap();
            if let Some((_, site)) = merges.sites.iter().find(|(_, site)| site.start == first) {
                merges.own.extend(site.clone().filter(|&i| !reached[i]));
            }
            merges.kept.append(&mut kept);
        }
        let redundant = |t: &Type| ivar(t).is_some_and(|b| all.contains(&b) && !reached[b]);
        for a in all.clone().filter(|&a| reached[a]) {
            let var = &mut self.vars[a];
            var.eq.retain(|t| !redundant(t));
            var.lower.retain(|t| !redundant(t));
            let declared = var.upper
                .iter().take(var.declared_upper_count)
                .filter(|t| !redundant(t))
                .count();
            var.upper.retain(|t| !redundant(t));
            var.declared_upper_count = declared;
        }
        if self.merges.is_none() {
            for a in recursive.into_iter().filter(|&b| !reached[b]) {
                self.vars[a].upper = Vec::new().into();
                self.vars[a].declared_upper_count = 0;
            }
        }
    }

    /// Whether `a <: b` follows from a bound that one type parameter of an invocation declares
    /// on another, or from the containment of a type argument. javac then copies lower bounds.
    fn copies_bounds(&self, merges: &Merges, a: usize, b: usize) -> bool {
        let below = |x: usize, y: usize| x == y || self.vars[x].upper.iter().any(|t| ivar(t) == Some(y));
        merges.contained.iter().any(|&(x, y)| below(a, x) && below(y, b))
            || merges.sites.iter().any(|(_, site)| site.clone().any(|x| {
                below(a, x) && self.vars[x].upper.iter().take(self.vars[x].declared_upper_count)
                    .filter_map(ivar)
                    .any(|y| site.contains(&y) && below(y, b))
            }))
    }

    /// The instance of `ty` among the lower bounds of `a`, or of the variables below it.
    fn bound_instance<'m>(&self, merges: &'m Merges, a: usize, ty: &Type, seen: &mut Vec<usize>) -> Option<&'m TypeInstance> {
        if seen.contains(&a) {
            return None;
        }
        seen.push(a);
        if let Some((.., instance)) = merges.direct.iter().find(|(i, t, _)| *i == a && t == ty) {
            return Some(instance);
        }
        let dropped = merges.kept.iter().filter(|&&(_, kept)| kept == a).map(|&(b, _)| b);
        self.vars[a].lower.iter().filter_map(ivar).chain(dropped)
            .find_map(|b| self.bound_instance(merges, b, ty, seen))
    }

    /// Adds the variables equivalent to each variable that `a` reaches, in the order of javac's
    /// `ReachabilityVisitor`: the last variable that stands for another one instantiates it.
    fn stands_for(&self, a: usize, first: usize, visited: &mut [bool], kept: &mut Vec<(usize, usize)>) {
        if std::mem::replace(&mut visited[a], true) {
            return;
        }
        let position = kept.len();
        let mut own = vec![];
        for kind in [Bound::Lower, Bound::Eq, Bound::Upper] {
            let bounds: Vec<_> = self.vars[a].bounds(kind).iter().collect();
            for bound in bounds.into_iter().rev() {
                match ivar(bound) {
                    Some(b) if b >= first && self.equivalent(a, b, kind) => own.push((b, a)),
                    _ => visit(bound, &mut |b| {
                        if b >= first {
                            self.stands_for(b, first, visited, kept);
                        }
                    }),
                }
            }
        }
        kept.splice(position..position, own);
    }

    pub(super) fn declared_erasure(&self, i: usize) -> Type {
        let var = &self.vars[i];
        match var.upper.iter().take(var.declared_upper_count).next() {
            Some(bound) => ivar(bound).map_or_else(|| bound.erased(), |j| self.declared_erasure(j)),
            None => object(),
        }
    }

    /// javac `ReachabilityVisitor.isEquiv`: `b`, a `kind` bound of `a`, has the bounds of
    /// `a` but for their bounds on each other.
    fn equivalent(&self, a: usize, b: usize, kind: Bound) -> bool {
        let complement = match kind {
            Bound::Eq => Bound::Eq,
            Bound::Upper => Bound::Lower,
            Bound::Lower => Bound::Upper,
        };
        // javac compares the bounds by identity, and a declared bound read from a class file is
        // not the instance a source file refers to.
        if self.vars[a].binary != self.vars[b].binary {
            return false;
        }
        // Nor is a copied lower bound with inference variables.
        let copied = || self.vars[a].lower.iter().any(|t| ivar(t).is_none() && !proper(t));
        if let Some(merges) = &self.merges
            && copied()
            && match kind {
                Bound::Lower => self.copies_bounds(merges, b, a),
                Bound::Upper => self.copies_bounds(merges, a, b),
                Bound::Eq => false,
            }
        {
            return false;
        }
        if let Some(merges) = self.merges.as_ref().filter(|m| m.direct.len() > 1)
            && self.vars[a].lower.iter().filter(|t| proper(t)).any(|t| {
                let instance = |v| self.bound_instance(merges, v, t, &mut vec![]);
                instance(a).zip(instance(b)).is_some_and(|(a, b)| a != b)
            })
        {
            return false;
        }
        [Bound::Eq, Bound::Upper, Bound::Lower]
            .into_iter()
            .all(|k| {
                let ours = self.vars[a].bounds(k);
                let theirs = self.vars[b].bounds(k);
                ours.same_except(theirs, (k == kind).then_some(b), (k == complement).then_some(a))
            })
    }

    /// JLS 15.12.2.2–.5 for a nested call, without its target: the candidates applicable
    /// by fixed arity, else by variable arity, then the most specific one.
    fn nested_overload<'m, 'a>(
        &self,
        ctx: &Context<'a, '_>,
        receiver: Option<&Type>,
        methods: &'m [calls::Candidate<'a>],
        args: &'e [Expr],
    ) -> Option<&'m calls::Candidate<'a>> {
        // A partially inferred sibling can rule out every overload if
        // we solve its recursive bound while checking a lambda target.
        let recursive_sibling = methods.len() > 1
            && args.iter().any(|a| matches!(a, Expr::Lambda(_)))
            && self.vars.iter_from(0).enumerate().any(|(i, v)| {
                v.lower.is_empty() && v.eq.is_empty() && v.recursive_upper(i)
            });
        let key = ctx.memo_key(
            args.as_ptr() as usize,
            (
                "overload",
                recursive_sibling,
                // Empty argument lists share an address.
                methods.first().map(|m| std::ptr::from_ref(m.method) as usize),
                receiver,
                self.applicability_only,
                self.infer_captures,
                self.unchecked,
                self.fresh_prefix.is_some() || self.uninferred_nodes,
            ),
            &[],
        );
        let probes = ctx.probes.get_or_init(Default::default);
        if let Some(&cached) = probes.borrow().overloads.get(&key) {
            return cached.map(|i| &methods[i]);
        }
        let chosen = self.choose_nested_overload(ctx, receiver, methods, args, recursive_sibling);
        let index = chosen.and_then(|m| methods.iter().position(|c| std::ptr::eq(c, m)));
        probes.borrow_mut().overloads.insert(key, index);
        chosen
    }

    fn choose_nested_overload<'m, 'a>(
        &self,
        ctx: &Context<'a, '_>,
        receiver: Option<&Type>,
        methods: &'m [calls::Candidate<'a>],
        args: &'e [Expr],
        recursive_sibling: bool,
    ) -> Option<&'m calls::Candidate<'a>> {
        // Select the overload without the enclosing bounds for standalone
        // arguments and for lambdas whose result is still unconstrained.
        // A varargs overload can also be selected for a nested call or branch.
        // Use the ordinary applicability phases before lifting its result:
        // expanding the array too early can change the enclosing overload.
        let mixed_arity = methods.iter().any(|m| m.flags & VARARGS != 0)
            && methods.iter().any(|m| m.flags & VARARGS == 0);
        if methods.len() > 1
            && self.vars.len() != 0
            && args.iter().all(|a| {
                if mixed_arity && matches!(a, Expr::Conditional(..) | Expr::Switch(_) | Expr::Call(..)) {
                    return true;
                }
                if !poly_argument(ctx, a) { return true; }
                let Expr::Lambda(lambda) = a else { return false };
                let LambdaBody::Value(body) = &lambda.body else { return false };
                // Check fixed-arity lambda targets before expanding varargs.
                if !recursive_sibling && args.len() == 1 && methods.iter().any(|m| m.flags & VARARGS == 0)
                    && methods.iter().any(|m| m.flags & VARARGS != 0)
                {
                    return true;
                }
                // A null result or a call with only null inputs contributes
                // no concrete lower bound before the overload is chosen.
                recursive_sibling && (matches!(body.expr, Expr::Null)
                    || matches!(&body.expr, Expr::Call(_, _, inner, None, _)
                        if inner.iter().all(|arg| matches!(arg, Expr::Null))
                            && poly_argument(ctx, &body.expr)))
            })
            && let Ok(Some((index, _, ambiguity))) = ctx.applicable_overload(receiver, methods, args)
        {
            return ambiguity.is_none().then(|| &methods[index]);
        }
        let applicable = |expand: bool| {
            methods
                .iter()
                .filter(|m| {
                    if m.fixed_parameters || expand && m.flags & VARARGS == 0 {
                        return false;
                    }
                    if !expand && m.params.len() != args.len() {
                        return false;
                    }
                    let receiver = match receiver {
                        None if m.flags & STATIC == 0 => {
                            types::instance_type(ctx.classes, m.owner).ok()
                        }
                        other => other.cloned(),
                    };
                    let mut attempt = self.clone();
                    let first = attempt.vars.len();
                    let Some(MethodType { params, .. }) =
                        attempt.method_type(m.owner, receiver.as_ref(), m)
                    else {
                        return false;
                    };
                    let end = attempt.vars.len();
                    attempt
                        .lift_method_arguments(ctx, args, &params, first..end, expand, |_, _, _| {})
                        .is_some()
                        && attempt.reduce_pertinent(ctx).is_some()
                        && attempt.solve().is_some()
                })
                .collect::<Vec<_>>()
        };
        let mut expand = false;
        let mut found = applicable(false);
        if found.is_empty() {
            expand = true;
            found = applicable(true);
        }
        let maximal = calls::maximally_specific(&found, |a, b| {
            let (pa, pb) = if expand {
                let mut pa = a.params.clone();
                let mut pb = b.params.clone();
                let arity = args.len().max(pa.len()).max(pb.len());
                calls::expand_varargs(&mut pa, arity).ok_or("varargs")?;
                calls::expand_varargs(&mut pb, arity).ok_or("varargs")?;
                (pa, pb)
            } else {
                (a.params.clone(), b.params.clone())
            };
            ctx.at_least_as_specific(a, &pa, b, &pb, receiver, expand, Some(args))
        })
        .ok()?;
        match maximal.as_slice() {
            [i] => Some(found[*i]),
            _ => None,
        }
    }

    pub(super) fn lift_wildcard_result(
        &mut self,
        ctx: &Context<'_, '_>,
        expr: &'e Expr,
    ) -> Option<(Type, Type, std::ops::Range<usize>)> {
        let Expr::Call(_, _, _, explicit, _) = expr else {
            return None;
        };
        let mut attempt = self.clone();
        let declared = if explicit.is_some() {
            ctx.evidence(expr).filter(wildcarded)?
        } else {
            attempt.lift_call_result(ctx, expr, |ty| wildcarded(ty) && !proper(ty))?
        };
        let first = attempt.vars.len();
        let captured = attempt.capture(ctx, declared.clone(), CaptureSite::of(expr))?;
        *self = attempt;
        Some((declared, captured, first..self.vars.len()))
    }

    /// Captures a wildcard-parameterized return type, with fresh inference variables
    /// for the capture variables (JLS 18.5.2.1).
    pub(super) fn capture(&mut self, ctx: &Context<'_, '_>, result: Type, site: CaptureSite) -> Option<Type> {
        let Type::Parameterized(name, args) = types::capture_at(ctx.classes, result, site)
        else {
            return None;
        };
        let mut lifted = vec![];
        let mut determined = None;
        for arg in args {
            let Type::Capture(c) = &arg else {
                lifted.push(arg);
                continue;
            };
            let a = self.vars.len();
            let var = inference(a);
            let mut capture = Var {
                capture: Some(c.clone()),
                ..Var::default()
            };
            if self.infer_captures {
                capture.upper.push(c.upper.clone());
                capture.declared_upper_count = 1;
                if let Type::Super(lower) = &c.wildcard {
                    capture.lower.push((**lower).clone());
                }
                self.vars.push(capture.into());
            } else {
                let mut ready = true;
                let mut check =
                    |i: usize| ready &= determined.get_or_insert_with(|| self.determined(true))[i];
                visit(&c.wildcard, &mut check);
                visit(&c.upper, &mut check);
                if !ready {
                    return None;
                }
                self.vars.push(capture.into());
                self.subtype(&var, &c.upper).ok()?;
                if let Type::Super(lower) = &c.wildcard {
                    self.subtype(lower, &var).ok()?;
                }
            }
            lifted.push(var);
        }
        Some(Type::Parameterized(name, lifted))
    }
}

#[derive(Clone)]
pub(in crate::compile) struct CapturedCall {
    pub site: usize,
    pub target: Type,
    pub actual: Type,
}

impl<'e> Solver<'_, '_, 'e> {
    /// Resolves the given variables (JLS 18.5.2.2 input variables) and records
    /// their instantiations as equality bounds.
    pub(super) fn resolve_some(&mut self, wanted: &[usize], through_fixed: bool) -> Option<()> {
        if wanted.is_empty() {
            return Some(());
        }
        if self.recorded.is_some() {
            for &a in wanted {
                if !self.settled(a) {
                    self.solve_any(&[a])?;
                }
            }
            return Some(());
        }
        // A later callback may request the same input through a fixed
        // variable. If the whole graph is fixed, no traversal can add
        // a variable that needs solving.
        if through_fixed && self.vars.iter().all(|v| v.eq.iter().any(proper)) {
            return Some(());
        }
        let mut set = wanted.to_vec();
        // Collect the transitive dependencies in encounter order. A
        // variable may occur in the bound lists of every other variable.
        let mut seen = vec![false; self.vars.len()];
        for &i in wanted {
            seen[i] = true;
        }
        let mut i = 0;
        while i < set.len() {
            let variable = set[i];
            i += 1;
            if !through_fixed && self.vars[variable].eq.iter().any(proper) {
                continue;
            }
            let var = &self.vars[variable];
            for t in var.eq.iter().chain(&var.upper).chain(&var.lower) {
                visit(t, &mut |d| {
                    if !std::mem::replace(&mut seen[d], true) {
                        set.push(d);
                    }
                });
            }
        }
        // A dependency with a proper equality bound resolves to it, and the variables
        // that mention it need that instantiation.
        if set.iter().all(|&a| self.vars[a].eq.iter().any(proper)) {
            return Some(());
        }
        // When the descriptor takes V and T with V extends U extends T,
        // U still participates in the cycle. Resolve U before V just as
        // for (V, U), so V's target does not also become U's lower bound.
        if let [v, t] = *wanted
            && let Some(u) = self.declared_parent(v)
            && self.declared_parent(u) == Some(t)
            && let Some(i) = set.iter().position(|&a| a == u)
        {
            set[..=i].rotate_right(1);
        }
        // For a callback from V to U with V extends U extends T, a
        // concrete class supplies a lower bound for T. Resolve U before V so
        // the caller's target for V does not also narrow the callback
        // result. Other open inputs still need the original cycle order.
        if let [input] = *wanted
            && let Some(mid) = self.declared_parent(input)
            && let Some(root) = self.declared_parent(mid)
            && self.vars[input].lower.is_empty()
            && self.vars[input].has_upper_target()
            && self.vars[input].upper.iter().all(|t| matches!(t, Type::Object(_))
                || ivar(t) == Some(mid) || ivar(t) == Some(root))
            && self.vars[mid].lower.iter().all(|t| ivar(t) == Some(input))
            && self.vars[root].lower.iter().all(|t| matches!(t, Type::Object(_))
                || ivar(t) == Some(mid) || ivar(t) == Some(input))
            && self.vars[root].lower.iter().any(|t| matches!(t, Type::Object(n) if !is_object(t)
                && self.classes.get(n).is_ok_and(|c| c.flags & INTERFACE == 0
                    && !c.signature.as_deref().is_some_and(|s| s.starts_with('<')))))
            && let Some(i) = set.iter().position(|&a| a == mid)
        {
            set.swap(0, i);
        }
        self.solve_set(set, false)?;
        Some(())
    }

    /// Replaces the legacy inference's `#name` placeholders, which stand for the
    /// still uninferred type parameters of a nested generic call, by fresh
    /// inference variables (JLS 18.5.2.2).
    pub(super) fn lift(&mut self, t: &Type, fresh: bool) -> Option<Type> {
        fn markers(t: &Type, fresh: bool, out: &mut Vec<(String, Type)>) {
            match t {
                Type::Variable(name, bound)
                    if name.starts_with('#')
                        && (fresh || !name.starts_with(crate::syntax::FRESH_VARIABLE)) =>
                {
                    if !out.iter().any(|(n, _)| **n == **name) {
                        out.push((name.to_string(), (**bound).clone()));
                        markers(bound, fresh, out);
                    }
                }
                Type::Array(e, _) | Type::Extends(e) | Type::Super(e) => markers(e, fresh, out),
                Type::Parameterized(_, args) | Type::Intersection(args) => {
                    args.iter().for_each(|a| markers(a, fresh, out));
                }
                Type::Member(o, i) => {
                    markers(o, fresh, out);
                    markers(i, fresh, out);
                }
                _ => {}
            }
        }
        let mut found = vec![];
        markers(t, fresh, &mut found);
        if found.is_empty() {
            return Some(t.clone());
        }
        let first = self.vars.len();
        for (name, _) in &found {
            self.vars.push(
                Var {
                    name: name.trim_start_matches('#').to_owned(),
                    ..Var::default()
                }
                .into(),
            );
        }
        let replace = |t: &Type| {
            map_variables(t, &|name, _| {
                let i = found.iter().position(|(n, _)| n == name)?;
                Some(inference(first + i))
            })
        };
        for (i, (_, bound)) in found.iter().enumerate() {
            let var = inference(first + i);
            self.subtype(&var, &replace(bound)).ok()?;
        }
        Some(replace(t))
    }

    pub(super) fn instantiate(&self, t: &Type) -> Type {
        crate::syntax::map_inference(t, &mut |i| {
            self.vars.get(i as usize)?.eq.iter().find(|t| proper(t)).cloned()
        })
    }
}

fn type_instance(ctx: &Context<'_, '_>, arg: &Expr, ty: &Type) -> TypeInstance {
    let object = matches!(ty, Type::Object(_)) || !ty.reference();
    let invoked = |receiver: Option<&Expr>, name, args| {
        let (receiver, methods) = super::invoked_methods(ctx, receiver, name, args)?;
        let (index, ..) = ctx.applicable_overload(receiver.as_ref(), &methods, args).ok()??;
        let method = &methods[index];
        let declared = method.owner.signature.as_deref().is_none_or(|s| !s.starts_with('<'));
        Some(match &method.binary_signature {
            // A type variable is replaced by a type argument.
            Some(signature) if signature.split_once(')')?.1.starts_with('T') => return None,
            _ if object && ty.reference() && method.owner.source.is_none() => TypeInstance::ClassFile,
            _ if !object && declared => TypeInstance::Declared(format!("{name}()")),
            _ => return None,
        })
    };
    let instance = match arg {
        Expr::Call(receiver, name, args, None, _) => invoked(receiver.as_deref(), name, args),
        Expr::Conditional(_, yes, ..) if ty.reference() => return type_instance(ctx, yes, ty),
        Expr::Name(name, _) | Expr::Field(_, name, _) if !object => Some(TypeInstance::Declared(name.clone())),
        _ => None,
    };
    instance.unwrap_or(if object { TypeInstance::Symbol } else { TypeInstance::Expression(arg) })
}
