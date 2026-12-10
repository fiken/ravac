//! Constraint-based type inference following JLS chapter 18.
//!
//! Inference variables are represented as `Type::Variable` whose name starts with
//! `INFERENCE` followed by the variable's index. They never leave this module: every
//! result is substituted with the resolved instantiation before it is returned.

use super::*;
use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
use crate::signature::{Bindings, formals, ty};

const INFERENCE: char = '\u{1}';
const MAX_STEPS: usize = 1_000_000;

fn object() -> Type {
    Type::Object("java/lang/Object".into())
}

fn ivar(t: &Type) -> Option<usize> {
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

fn input_variables(params: &[Type]) -> Vec<usize> {
    let mut inputs = vec![];
    for param in params {
        visit(param, &mut |i| {
            if !inputs.contains(&i) {
                inputs.push(i);
            }
        });
    }
    inputs
}

pub(super) fn proper(t: &Type) -> bool {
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

pub(super) fn debug() -> bool {
    static DEBUG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEBUG.get_or_init(|| std::env::var_os("RAVAC_INFER_DEBUG").is_some())
}

/// The JLS 18.5.2.2 driver for argument targets; `RAVAC_INFER=legacy` selects the old
/// source-order reduction for comparison.
pub(super) fn jls() -> bool {
    static JLS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *JLS.get_or_init(|| std::env::var("RAVAC_INFER").map_or(true, |v| v != "legacy"))
}

fn wildcard(t: &Type) -> bool {
    matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_))
}

fn wildcarded(t: &Type) -> bool {
    matches!(t, Type::Parameterized(_, args) if args.iter().any(wildcard))
}

/// A class or interface type other than `Object`.
fn proper_class(t: &Type) -> bool {
    matches!(t, Type::Parameterized(..)) || matches!(t, Type::Object(_)) && !is_object(t)
}

fn is_object(t: &Type) -> bool {
    matches!(t, Type::Object(n) if n == "java/lang/Object")
}

fn boxed(t: &Type) -> Option<Type> {
    conversions::wrapper(t).map(|(name, _)| Type::Object(name.into()))
}

enum ReturnError {
    Incompatible,
    Instantiated(usize, Vec<Type>),
}

#[derive(Clone, Default)]
struct Var {
    diamond_parameter: bool,
    name: String,
    eq: Bounds,
    upper: Bounds,
    declared_upper_count: usize,
    lower: Bounds,
    throws: bool,
    /// The capture variable this variable stands for (JLS 18.5.2.1).
    capture: Option<Box<CapturedType>>,
}

/// The bounds of one kind on a variable, with the plain inference variables among them
/// indexed: incorporation asks again and again whether it already has one.
#[derive(Clone, Default)]
struct Bounds {
    list: Vec<Type>,
    variables: Vec<u64>,
    stale: bool,
}

fn plain_variable(t: &Type) -> Option<usize> {
    let Type::Variable(_, bound) = t else {
        return None;
    };
    let plain = bound.hidden_owner().is_none()
        && matches!(&**bound, Type::Object(name) if name == "java/lang/Object");
    ivar(t).filter(|_| plain)
}

impl Bounds {
    fn push(&mut self, t: Type) {
        if self.stale {
            self.stale = false;
            self.variables.clear();
            let indexed: Vec<usize> = self.list.iter().filter_map(plain_variable).collect();
            for i in indexed {
                self.index(i);
            }
        }
        if let Some(i) = plain_variable(&t) {
            self.index(i);
        }
        self.list.push(t);
    }

    fn index(&mut self, i: usize) {
        if self.variables.len() <= i / 64 {
            self.variables.resize(i / 64 + 1, 0);
        }
        self.variables[i / 64] |= 1 << (i % 64);
    }

    fn contains(&self, t: &Type) -> bool {
        match plain_variable(t) {
            Some(i) if !self.stale => self
                .variables
                .get(i / 64)
                .is_some_and(|w| w & (1 << (i % 64)) != 0),
            _ => self.list.contains(t),
        }
    }
}

impl From<Vec<Type>> for Bounds {
    fn from(list: Vec<Type>) -> Self {
        list.into_iter().collect()
    }
}

impl FromIterator<Type> for Bounds {
    fn from_iter<I: IntoIterator<Item = Type>>(iter: I) -> Self {
        let mut bounds = Self::default();
        for t in iter {
            bounds.push(t);
        }
        bounds
    }
}

impl std::ops::Deref for Bounds {
    type Target = Vec<Type>;
    fn deref(&self) -> &Vec<Type> {
        &self.list
    }
}

impl std::ops::DerefMut for Bounds {
    fn deref_mut(&mut self) -> &mut Vec<Type> {
        self.stale = true;
        &mut self.list
    }
}

impl<'a> IntoIterator for &'a Bounds {
    type Item = &'a Type;
    type IntoIter = std::slice::Iter<'a, Type>;
    fn into_iter(self) -> Self::IntoIter {
        self.list.iter()
    }
}

/// A variable shared between solver copies until one of them changes it, so trying a
/// bound on a copy costs only the variables it touches.
#[derive(Clone, Default)]
struct SharedVar(std::rc::Rc<Var>);

impl From<Var> for SharedVar {
    fn from(var: Var) -> Self {
        Self(std::rc::Rc::new(var))
    }
}

impl std::ops::Deref for SharedVar {
    type Target = Var;
    fn deref(&self) -> &Var {
        &self.0
    }
}

impl std::ops::DerefMut for SharedVar {
    fn deref_mut(&mut self) -> &mut Var {
        std::rc::Rc::make_mut(&mut self.0)
    }
}

impl Var {
    fn bounds(&self, kind: Bound) -> &[Type] {
        match kind {
            Bound::Eq => &self.eq,
            Bound::Upper => &self.upper,
            Bound::Lower => &self.lower,
        }
    }

    fn diagnostic_bounds(&self, kind: Bound, declared_first: bool) -> impl Iterator<Item = &Type> {
        let initial = if kind == Bound::Upper {
            self.declared_upper_count
        } else {
            0
        };
        let (declared, inferred) = self.bounds(kind).split_at(initial);
        let (before, after) = if declared_first {
            (declared, &[][..])
        } else {
            (&[][..], declared)
        };
        before.iter().chain(inferred.iter().rev()).chain(after)
    }
}

#[derive(Clone)]
pub(super) struct Solver<'c, 'l, 'e> {
    classes: &'c Classes<'l>,
    vars: Vec<SharedVar>,
    /// Use known parts of an incomplete bound when the arguments do not determine the type.
    incomplete_bounds: Option<Box<Vec<(usize, Type)>>>,
    steps: usize,
    // On a failed nested invocation, retain the full bounds in incorporation order.
    trace: Option<Box<BoundTrace<'c>>>,
    /// Set when applicability needed an unchecked conversion (JLS 18.5.2.1).
    unchecked: bool,
    unchecked_bounds: bool,
    /// The failure is javac's `checkCompatibleUpperBounds`, reported as is.
    upper_glb_failure: bool,
    /// An instantiation that fails an equality bound after `instantiateAsUninferredVars`.
    uninferred_failure: Option<Box<(Type, Type)>>,
    /// A fresh variable of `instantiateAsUninferredVars` whose bound has no glb.
    uninferred_upper: bool,
    /// Keep `Object` upper bounds, which javac lists in a bound error.
    keep_object: bool,
    /// Accept a raw lower bound of a parameterized upper bound without marking the
    /// invocation unchecked.
    quiet_raw_bounds: bool,
    /// Captures the enclosing message shows before the failure's own.
    capture_base: usize,
    applicability_only: bool,
    infer_captures: bool,
    /// Check a new bound against the proper bounds first, as javac's incorporation queue does.
    proper_first: bool,
    /// The bound error of the first functional node that did not fit (`reduce_nodes`).
    node_failure: Option<String>,
    /// List declared bounds first, as javac does for a variable lifted into an enclosing
    /// invocation.
    declared_first: bool,
    /// The first variable lifted from a nested invocation during applicability: javac
    /// lists its declared bounds first.
    lifted_from: Option<usize>,
    captured_calls: Option<Vec<CapturedCall>>,
    /// Functional arguments of lifted invocations, reduced only once the enclosing
    /// invocation has contributed its own constraints (JLS 18.5.2.2).
    deferred: Vec<Deferred<'e>>,
    /// The variable and bound kinds of the first bound check that failed.
    failure: Option<(usize, Bound, Bound)>,
    /// Name prefix for fresh type variables of a second resolution attempt (JLS 18.4),
    /// unique to the call they stand for.
    fresh_prefix: Option<std::rc::Rc<str>>,
    /// Reduces with the JLS 18.5.2.2 driver.
    jls: bool,
    /// The nested calls lifted into this bound set, with the methods they invoke.
    lifted_calls: Option<std::rc::Rc<LiftedCall>>,
    /// Reducing a type argument containment, where javac allows no unchecked conversion.
    containment: bool,
    /// The methods whose type parameters the variables stand for, when a diagnostic names them.
    origins: Option<Vec<(std::ops::Range<usize>, Declaration<'c>)>>,
}

struct LiftedCall {
    site: usize,
    method: usize,
    next: Option<std::rc::Rc<LiftedCall>>,
}

struct LiftStart {
    deferred: usize,
    captured: usize,
    trace: usize,
    incomplete: usize,
    steps: usize,
    failure: Option<(usize, Bound, Bound)>,
    node_failure: bool,
    lifted_from: Option<usize>,
}

/// The variables, bounds and pending nodes one nested call added to a bound set.
pub(super) struct LiftRecord {
    first: usize,
    method: usize,
    vars: Vec<SharedVar>,
    deferred: Vec<DeferredRecord>,
    captured: Vec<CapturedCall>,
    result: Type,
    steps: usize,
    unchecked: bool,
    unchecked_bounds: bool,
    failure: Option<(usize, Bound, Bound)>,
    lifted_from: Option<usize>,
}

struct DeferredRecord {
    expr: *const Expr,
    scopes: BranchScopes,
    formal: Type,
    variables: std::ops::Range<usize>,
    varargs: bool,
}

#[derive(Clone)]
struct Deferred<'e> {
    expr: &'e Expr,
    scopes: BranchScopes,
    formal: Type,
    variables: std::ops::Range<usize>,
    varargs: bool,
}

impl<'e> Deferred<'e> {
    fn outer(expr: &'e Expr, formal: &Type) -> Self {
        Self {
            expr,
            scopes: BranchScopes::Outer,
            formal: formal.clone(),
            variables: 0..0,
            varargs: false,
        }
    }
}

#[derive(Clone, Default)]
struct BoundTrace<'a> {
    methods: Vec<(std::ops::Range<usize>, Declaration<'a>)>,
}

impl<'a> BoundTrace<'a> {
    fn declaration(&self, variable: usize) -> Option<Declaration<'a>> {
        self.methods
            .iter()
            .find(|(vars, _)| vars.contains(&variable))
            .map(|(_, scope)| *scope)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Bound {
    Eq,
    Upper,
    Lower,
}

type Outcome = std::result::Result<(), ()>;

impl<'c, 'l> Solver<'c, 'l, '_> {
    fn incomplete_bound(&self, id: usize) -> Option<&Type> {
        self.incomplete_bounds
            .as_ref()?
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, ty)| ty)
    }

    fn new(classes: &'c Classes<'l>) -> Self {
        Self {
            classes,
            vars: vec![],
            incomplete_bounds: None,
            steps: 0,
            trace: None,
            unchecked: false,
            unchecked_bounds: false,
            upper_glb_failure: false,
            uninferred_failure: None,
            uninferred_upper: false,
            keep_object: false,
            quiet_raw_bounds: false,
            capture_base: 0,
            applicability_only: false,
            infer_captures: false,
            proper_first: false,
            node_failure: None,
            declared_first: false,
            lifted_from: None,
            captured_calls: None,
            deferred: vec![],
            failure: None,
            fresh_prefix: None,
            jls: false,
            lifted_calls: None,
            containment: false,
            origins: None,
        }
    }

    /// Introduces one inference variable per formal type parameter, together with
    /// the bounds implied by their declarations (JLS 18.1.3).
    fn fresh<'a>(
        &mut self,
        formals: &[(&'a str, Vec<&'a str>)],
        outer: &Bindings<'a>,
        erroneous: &[u8],
        scoped: &generics::ScopedBounds<'_>,
    ) -> Option<Bindings<'a>> {
        let mut vars = outer.clone();
        let first = self.vars.len();
        for (i, (name, _)) in formals.iter().enumerate() {
            vars.insert(
                name,
                Type::Variable(format!("{INFERENCE}{}", first + i), object().into()),
            );
            self.vars.push(
                Var {
                    name: (*name).to_owned(),
                    ..Var::default()
                }
                .into(),
            );
        }
        for (i, (name, bounds)) in formals.iter().enumerate() {
            let var = vars[formals[i].0].clone();
            if erroneous.contains(&(i as u8)) {
                let known = bounds
                    .iter()
                    .enumerate()
                    .map(|(j, b)| scoped.read(self.classes, name, j, b, &vars))
                    .collect::<Option<Vec<_>>>()?;
                self.incomplete_bounds
                    .get_or_insert_with(Default::default)
                    .push((first + i, Type::from_bounds(known)));
                continue;
            }
            let mut any = false;
            for (j, bound) in bounds.iter().enumerate() {
                let bound = scoped.read(self.classes, name, j, bound, &vars)?;
                if is_object(&bound) && bounds.len() == 1 {
                    continue;
                }
                any = true;
                // Incorporate declared dependencies after the invocation's own argument bounds.
                if self.trace.is_some() && ivar(&bound).is_some() {
                    self.vars[first + i].upper.push(bound);
                } else {
                    self.subtype(&var, &bound).ok()?;
                }
            }
            if !any {
                self.subtype(&var, &object()).ok()?;
            }
            let var = &mut self.vars[first + i];
            var.declared_upper_count = bounds.len().min(var.upper.len());
        }
        Some(vars)
    }

    fn incorporate_declared(&mut self, vars: std::ops::Range<usize>) -> Option<()> {
        for i in vars {
            for j in 0..self.vars[i].declared_upper_count {
                if let Some(upper) = ivar(&self.vars[i].upper[j]) {
                    let variable = Type::Variable(format!("{INFERENCE}{i}"), object().into());
                    self.add_lower(upper, variable).ok()?;
                }
            }
        }
        Some(())
    }

    fn mark_throws(&mut self, t: &Type) {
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

    /// ‹S → T› for a method argument. javac's `MethodResultInfo.U` checks a captured
    /// argument by its upper bound, unless it is the formal itself.
    fn argument_compatible(&mut self, s: &Type, t: &Type) -> Outcome {
        let mut s = s;
        while s != t
            && let Type::Capture(c) = s
        {
            s = &c.upper;
        }
        self.compatible(s, t)
    }

    /// ‹S → T› in a loose invocation context (JLS 18.2.2).
    fn compatible(&mut self, s: &Type, t: &Type) -> Outcome {
        self.step()?;
        if proper(s) && proper(t) {
            if !self.assignable(s, t)
                && conversions::unchecked_conversion(self.classes, s, t).unwrap_or(false)
            {
                self.unchecked |=
                    conversions::unchecked_warning(self.classes, s, t).unwrap_or(true);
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
        if self.trace.is_some()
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
                let projected = generics::as_super(self.classes, s, &name).map_err(|_| ())?;
                match projected {
                    Some(Type::Member(parent, member)) => {
                        self.subtype(&parent, outer)?;
                        self.subtype(&member, inner)
                    }
                    Some(Type::Object(_)) if !self.containment => {
                        self.unchecked = true;
                        Ok(())
                    }
                    _ => Err(()),
                }
            }
            Type::Array(_) if matches!(s, Type::Capture(_)) => {
                self.subtype(s.capture_upper_bound(), t)
            }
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

    fn supertype(&self, s: &Type, name: &str) -> Option<Type> {
        match s {
            Type::Variable(_, bound) if ivar(s).is_none() => {
                self.supertype(&generics::upper_bound(&bound.resolved(), s), name)
            }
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
        if same_type_reference(s, t) {
            return Ok(());
        }
        if let Some(a) = ivar(s) {
            return self.incorporating(|s_| s_.add_eq(a, t.clone()));
        }
        if let Some(a) = ivar(t) {
            return self.incorporating(|s_| s_.add_eq(a, s.clone()));
        }
        if proper(s) && proper(t) {
            if self.classes.recover_missing && super::equal_with_missing(self.classes, s, t) {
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
    fn return_compatible(&mut self, r: &Type, t: &Type) -> std::result::Result<(), ReturnError> {
        if let Some(a) = ivar(r) {
            let var = self.vars[a].clone();
            let sources: Vec<&Type> = var.eq.iter().chain(&var.lower).collect();
            let mut eager = false;
            if t.reference() && !wildcarded(t) {
                eager |= sources.iter().any(|s| wildcarded(s));
                for (i, x) in var.lower.iter().enumerate() {
                    for y in &var.lower[i + 1..] {
                        // Two different parameterizations of a shared generic supertype;
                        // javac compares proper bounds only.
                        if !proper(x) || !proper(y) {
                            continue;
                        }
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
                let values = self.clone().solve().ok_or(ReturnError::Incompatible)?;
                self.add_eq(a, values[a].clone())
                    .map_err(|_| ReturnError::Incompatible)?;
                return self
                    .compatible(&values[a], t)
                    .map_err(|_| ReturnError::Instantiated(a, values));
            }
            // javac checks a primitive target against its box by subtyping.
            if let Some(b) = boxed(t) {
                return self.subtype(r, &b).map_err(|_| ReturnError::Incompatible);
            }
        }
        self.compatible(r, t).map_err(|_| ReturnError::Incompatible)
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

    fn dependent_declarations(&self) -> bool {
        self.vars.iter().enumerate().any(|(i, v)| {
            v.capture.is_none()
                && !v.diamond_parameter
                && v.upper[..v.declared_upper_count].iter().any(|t| {
                    let mut depends = false;
                    visit(t, &mut |other| depends |= other != i);
                    depends
                })
        })
    }

    // Incorporation (JLS 18.3.1).

    fn bound_subtype(&mut self, from: &Type, to: &Type) -> Outcome {
        self.subtype(from, to).or_else(|()| {
            if proper(from)
                && proper(to)
                && let Some(warn) = conversions::unchecked_bound(self.classes, from, to)
            {
                self.unchecked |= warn;
                self.unchecked_bounds |= warn;
                Ok(())
            } else {
                Err(())
            }
        })
    }

    // The wildcard fixes a capture's bounds. Propagate a relation to an ordinary variable on its other side.
    fn capture_bound(&mut self, a: usize, kind: Bound, t: &Type) -> Option<Outcome> {
        if !self.infer_captures {
            return None;
        }
        self.vars[a].capture.as_ref()?;
        let Some(b) = ivar(t).filter(|&b| self.vars[b].capture.is_none()) else {
            return Some(Ok(()));
        };
        let captured = Type::Variable(format!("{INFERENCE}{a}"), object().into());
        Some(match kind {
            Bound::Eq => self.add_eq(b, captured),
            Bound::Upper => self.add_lower(b, captured),
            Bound::Lower => self.add_upper(b, captured),
        })
    }

    fn add_eq(&mut self, a: usize, t: Type) -> Outcome {
        if let Some(outcome) = self.capture_bound(a, Bound::Eq, &t) {
            return outcome;
        }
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
        if self.proper_first
            && let Some(b) = ivar(&t)
        {
            self.seed(a, b)?;
        }
        self.vars[a].eq.push(t.clone());
        let var = self.vars[a].clone();
        // javac checks the new bound against the proper ones before the bounds it derives
        // for other variables are incorporated.
        let proper_first = proper(&t) && self.proper_first;
        for pass in [true, false].into_iter().filter(|_| proper_first) {
            let ordered = |bounds: &[Type]| -> Vec<Type> {
                bounds
                    .iter()
                    .filter(|b| proper(b) == pass)
                    .cloned()
                    .collect()
            };
            for e in ordered(&var.eq) {
                if e != t {
                    self.equal(&e, &t)
                        .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Eq))?;
                }
            }
            for l in ordered(&var.lower) {
                self.bound_subtype(&l, &t)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Lower))?;
            }
            for u in ordered(&var.upper) {
                self.bound_subtype(&t, &u)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Upper))?;
            }
        }
        if !proper_first {
            for e in &var.eq {
                if *e != t {
                    self.equal(e, &t)
                        .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Eq))?;
                }
            }
            for l in &var.lower {
                self.bound_subtype(l, &t)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Lower))?;
            }
            for u in &var.upper {
                self.bound_subtype(&t, u)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Upper))?;
            }
        }
        if let Some(b) = ivar(&t) {
            self.add_eq(
                b,
                Type::Variable(format!("{INFERENCE}{a}"), object().into()),
            )?;
        }
        Ok(())
    }

    /// javac's breadth-first incorporation of `a == b`: `a` receives the proper bounds of
    /// `b` before any of them is checked.
    fn seed(&mut self, a: usize, b: usize) -> Outcome {
        let other = self.vars[b].clone();
        let mut added = vec![];
        for (kind, bounds) in [
            (Bound::Lower, &other.lower),
            (Bound::Eq, &other.eq),
            (Bound::Upper, &other.upper),
        ] {
            for t in bounds.iter().filter(|t| proper(t)) {
                let list = match kind {
                    Bound::Lower => &mut self.vars[a].lower,
                    Bound::Eq => &mut self.vars[a].eq,
                    Bound::Upper => &mut self.vars[a].upper,
                };
                if !list.contains(t) {
                    list.push(t.clone());
                    added.push((kind, t.clone()));
                }
            }
        }
        for (kind, t) in added {
            let list = match kind {
                Bound::Lower => &mut self.vars[a].lower,
                Bound::Eq => &mut self.vars[a].eq,
                Bound::Upper => &mut self.vars[a].upper,
            };
            let at = list.iter().position(|x| *x == t).expect("seeded");
            let rest = list.split_off(at);
            let outcome = match kind {
                Bound::Lower => self.add_lower(a, t),
                Bound::Eq => self.add_eq(a, t),
                Bound::Upper => self.add_upper(a, t),
            };
            let list = match kind {
                Bound::Lower => &mut self.vars[a].lower,
                Bound::Eq => &mut self.vars[a].eq,
                Bound::Upper => &mut self.vars[a].upper,
            };
            for x in rest.into_iter().skip(1) {
                if !list.contains(&x) {
                    list.push(x);
                }
            }
            outcome?;
        }
        Ok(())
    }

    /// Whether `add_upper` or `add_lower` would find the bound already there.
    fn known(&self, a: usize, kind: Bound, t: &Type) -> bool {
        (!self.infer_captures || self.vars[a].capture.is_none())
            && (ivar(t) == Some(a)
                || match kind {
                    Bound::Upper => self.vars[a].upper.contains(t),
                    Bound::Lower => self.vars[a].lower.contains(t),
                    Bound::Eq => self.vars[a].eq.contains(t),
                })
    }

    fn add_upper(&mut self, a: usize, t: Type) -> Outcome {
        if let Some(outcome) = self.capture_bound(a, Bound::Upper, &t) {
            return outcome;
        }
        if ivar(&t) == Some(a) || self.vars[a].upper.contains(&t) {
            return Ok(());
        }
        if self.trace.is_none()
            && !self.keep_object
            && is_object(&t)
            && !self.vars[a].upper.is_empty()
            && !self.vars[a]
                .eq
                .iter()
                .filter_map(ivar)
                .any(|i| self.vars[i].upper.contains(&t))
        {
            return Ok(());
        }
        self.vars[a].upper.push(t.clone());
        let var = self.vars[a].clone();
        for e in &var.eq {
            self.bound_subtype(e, &t)
                .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Upper))?;
        }
        let lower: &mut dyn Iterator<Item = &Type> = if self.trace.is_some() {
            &mut var.lower.iter().rev()
        } else {
            &mut var.lower.iter()
        };
        for l in lower {
            self.bound_subtype(l, &t)
                .or_else(|()| self.bound_error(a, Bound::Upper, Bound::Lower))?;
        }
        // α <: S and α <: T with supertypes G<S..> and G<T..> imply Si = Ti for
        // non-wildcard arguments.
        let others: Vec<&Type> = var
            .upper
            .iter()
            .filter(|u| **u != t && proper_class(u))
            .collect();
        if !others.is_empty() && proper_class(&t) {
            for name in self.generic_supertypes(&t) {
                let Some(Type::Parameterized(_, args)) = self.supertype(&t, &name) else {
                    continue;
                };
                for u in &others {
                    if let Some(Type::Parameterized(_, other)) = self.supertype(u, &name)
                        && other.len() == args.len()
                    {
                        for (x, y) in other.iter().zip(&args) {
                            if !wildcard(x) && !wildcard(y) {
                                self.equal(x, y).or_else(|()| {
                                    self.bound_error(a, Bound::Upper, Bound::Upper)
                                })?;
                            }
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
        if let Some(outcome) = self.capture_bound(a, Bound::Lower, &t) {
            return outcome;
        }
        if t == Type::Null || ivar(&t) == Some(a) || self.vars[a].lower.contains(&t) {
            return Ok(());
        }
        self.vars[a].lower.push(t.clone());
        // javac incorporates each variable's bounds in turn: a variable lifted after `a`
        // passes its proper bounds to `a` before its own new bounds are checked.
        if self.proper_first
            && let Some(b) = ivar(&t)
            && b > a
        {
            let inherited: Vec<Type> = self.vars[b]
                .eq
                .iter()
                .chain(&self.vars[b].lower)
                .filter(|l| proper(l))
                .cloned()
                .collect();
            for l in inherited {
                self.add_lower(a, l)?;
            }
        }
        let var = self.vars[a].clone();
        // As for an equality bound, javac checks a proper bound against the proper ones
        // first.
        let passes: &[Option<bool>] = if proper(&t) && self.proper_first {
            &[Some(true), Some(false)]
        } else {
            &[None]
        };
        for &pass in passes {
            let included = |b: &Type| pass.is_none_or(|p| proper(b) == p);
            for e in var.eq.iter().filter(|b| included(b)) {
                self.bound_subtype(&t, e)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Lower))?;
            }
            for u in var.upper.iter().filter(|b| included(b)) {
                self.bound_subtype(&t, u)
                    .or_else(|()| self.bound_error(a, Bound::Upper, Bound::Lower))?;
            }
        }
        if let Some(b) = ivar(&t) {
            let me = Type::Variable(format!("{INFERENCE}{a}"), object().into());
            if !self.vars[b].upper.contains(&me) {
                self.add_upper(b, me)?;
            }
        }
        Ok(())
    }

    /// Records that bounds of kinds `first` and `second` of `a` conflict. A failure found
    /// while checking a bound derived from them is kept: javac reports that one.
    fn bound_error(&mut self, a: usize, first: Bound, second: Bound) -> Outcome {
        self.failure.get_or_insert((a, first, second));
        Err(())
    }

    /// The recorded bound failure as javac reports it (`Infer.reportBoundError`).
    fn failure_message(&self) -> Option<String> {
        let lifted = self.lifted_from.is_some_and(|own| {
            self.failure
                .is_some_and(|(a, ..)| a >= own && !self.vars[a].diamond_parameter)
        });
        self.format_failure(self.declared_first || lifted, false)
    }

    fn format_failure(&self, declared_first: bool, plain: bool) -> Option<String> {
        if let Some(conflict) = &self.uninferred_failure
            && !plain
        {
            let (inferred, bound) = &**conflict;
            return Some(format!(
                "(compiler.misc.inferred.do.not.conform.to.eq.bounds: {}, {})",
                self.show(inferred),
                self.show(bound)
            ));
        }
        let (a, first, second) = self.failure?;
        let var = &self.vars[a];
        let captured = self.instantiated_captures();
        let instances: Vec<(Type, Type)> = self
            .vars
            .iter()
            .zip(&captured)
            .filter_map(|(var, value)| Some((var.eq.first()?.clone(), value.clone()?)))
            .collect();
        let list = |kind: Bound| {
            let mut shown: Vec<Type> = Vec::new();
            for bound in var.diagnostic_bounds(kind, declared_first) {
                if let Some(i) = ivar(bound)
                    && self.vars[i].capture.is_some()
                    && self.vars[i]
                        .eq
                        .iter()
                        .any(|value| var.bounds(kind).contains(value))
                {
                    continue;
                }
                // A bare capture keeps its own name.
                let bare = matches!(bound, Type::Capture(_))
                    || ivar(bound).is_some_and(|i| self.vars[i].capture.is_some());
                let instantiated = if bare {
                    bound.clone()
                } else {
                    replace_types(&substitute(bound, &captured), &instances)
                };
                if instantiated != *bound {
                    if !shown.contains(&instantiated) {
                        shown.push(instantiated);
                    }
                    continue;
                }
                if self.trace.is_some() {
                    shown.push(bound.clone());
                    continue;
                }
                let bound = ivar(bound)
                    .and_then(|i| self.vars[i].eq.iter().find(|t| proper(t)))
                    .unwrap_or(bound);
                if !shown.contains(bound) {
                    shown.push(bound.clone());
                }
            }
            shown.iter().map(|b| self.named(b)).collect::<Vec<_>>()
        };
        let first_bounds = list(first);
        let second_bounds = if first != second {
            list(second)
        } else {
            vec![]
        };
        let _names = crate::diagnostics::names::NameScope::enter(self.classes, |names| {
            for ty in first_bounds.iter().chain(&second_bounds) {
                names.add(self.classes, ty);
            }
        });
        let mut printer =
            crate::diagnostics::TypePrinter::new(self.classes).captures_after(self.capture_base);
        let key = |kind: Bound| match kind {
            Bound::Eq => "eq",
            Bound::Upper => "upper",
            Bound::Lower => "lower",
        };
        if plain {
            let mut printer = printer.plain();
            let label = |kind| {
                if kind == Bound::Eq {
                    "equality"
                } else {
                    key(kind)
                }
            };
            let mut text = format!(
                "inference variable {} has incompatible bounds\n{} bounds: {}",
                var.name,
                label(first),
                printer.print_types(&first_bounds)
            );
            if first != second {
                text.push_str(&format!(
                    "\n{} bounds: {}",
                    label(second),
                    printer.print_types(&second_bounds)
                ));
            }
            return Some(text);
        }
        Some(if first == second {
            format!(
                "(compiler.misc.incompatible.{}.bounds: {}, {})",
                key(first),
                var.name,
                printer.print_types(&first_bounds)
            )
        } else {
            format!(
                "(compiler.misc.incompatible.bounds: {}, (compiler.misc.{}.bounds: {}), (compiler.misc.{}.bounds: {}))",
                var.name,
                key(first),
                printer.print_types(&first_bounds),
                key(second),
                printer.print_types(&second_bounds)
            )
        })
    }

    fn failure_clauses(&mut self) -> Option<WhereClauses<'c>> {
        let mut clauses = WhereClauses::default();
        if self.classes.where_clauses || self.classes.disambiguate_tvars {
            let trace = self.trace.as_ref()?;
            let (failed, first, second) = self.failure?;
            let mut collect = |i: usize| {
                if let Some(scope) = trace.declaration(i) {
                    clauses.variable(self.classes, &self.vars[i].name, scope);
                }
            };
            collect(failed);
            let var = &self.vars[failed];
            for kind in [first, second] {
                for ty in var.diagnostic_bounds(kind, false) {
                    visit(ty, &mut collect);
                }
            }
            if self.classes.disambiguate_tvars {
                for (i, var) in self.vars.iter_mut().enumerate() {
                    if let Some(scope) = trace.declaration(i)
                        && let Some(label) = clauses.variable_label(&var.name, scope)
                    {
                        var.name = label;
                    }
                }
            }
        }
        Some(clauses)
    }

    // Incorporating a wildcarded bound can introduce a fresh capture after instantiation.
    fn captured_bound_error(&self) -> Option<String> {
        let (i, first, second) = self.failure?;
        let var = &self.vars[i];
        let inputs = match (first, second) {
            (Bound::Eq, Bound::Upper) => &var.eq,
            (Bound::Upper, Bound::Lower) => &var.lower,
            _ => return None,
        };
        for input in inputs.iter().filter(|t| wildcarded(t)) {
            let captured = generics::capture_at(
                self.classes,
                input.clone(),
                std::ptr::from_ref(input) as usize,
            );
            let mut check = self.clone();
            let mut conflict = None;
            for upper in &var.upper {
                check.failure = None;
                if check.subtype(&captured, upper).is_err() {
                    conflict.get_or_insert(check.failure_message()?);
                }
            }
            if conflict.is_some() {
                return conflict;
            }
            for (j, v) in check.vars.iter().enumerate() {
                if let Some(bound @ Type::Capture(_)) = v.eq.get(self.vars[j].eq.len()) {
                    let inferred = self.candidate(j, &[])?;
                    return Some(format!(
                        "(compiler.misc.inferred.do.not.conform.to.eq.bounds: {}, {})",
                        self.show(&inferred),
                        self.show(bound)
                    ));
                }
            }
        }
        None
    }

    /// Names of the variables reachable from `ty` through their bounds.
    fn reached_names(&self, ty: &Type) -> String {
        let mut reached = vec![false; self.vars.len()];
        let mut pending = vec![];
        visit(ty, &mut |i| pending.push(i));
        while let Some(a) = pending.pop() {
            if a >= reached.len() || std::mem::replace(&mut reached[a], true) {
                continue;
            }
            for kind in [Bound::Eq, Bound::Upper, Bound::Lower] {
                for bound in self.vars[a].bounds(kind) {
                    visit(bound, &mut |i| pending.push(i));
                }
            }
        }
        self.vars
            .iter()
            .zip(&reached)
            .filter(|(_, reached)| **reached)
            .map(|(v, _)| v.name.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    fn result_mismatch(
        &self,
        error: ReturnError,
        result: &Type,
        target: &Type,
        plain: bool,
    ) -> String {
        if let Some(reason) = self.format_failure(false, plain) {
            return reason;
        }
        if let ReturnError::Instantiated(i, values) = error {
            let mut bounds = self.vars[i]
                .diagnostic_bounds(Bound::Upper, false)
                .cloned()
                .collect::<Vec<_>>();
            let mut at = 0;
            while at < bounds.len() {
                if let Some(var) = ivar(&bounds[at]) {
                    for inherited in self.vars[var].diagnostic_bounds(Bound::Upper, false) {
                        if !bounds.contains(inherited) {
                            bounds.push(inherited.clone());
                        }
                    }
                }
                at += 1;
            }
            let (deps, mut upper): (Vec<_>, Vec<_>) = bounds.into_iter().partition(|b| !proper(b));
            for dep in deps {
                let bound = Self::apply(&dep, &values);
                if !upper.contains(&bound) {
                    upper.insert(0, bound);
                }
            }
            let target = boxed(target).unwrap_or_else(|| self.named(target));
            if !upper.contains(&target) {
                upper.insert(0, target);
            }
            let value = &values[i];
            let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
            if plain {
                let mut printer = printer.plain();
                return format!(
                    "inferred type does not conform to upper bound(s)\ninferred: {}\nupper bound(s): {}",
                    printer.print(value),
                    printer.print_types(&upper)
                );
            }
            return format!(
                "(compiler.misc.inferred.do.not.conform.to.upper.bounds: {}, {})",
                printer.print(value),
                printer.print_types(&upper)
            );
        }
        if plain {
            let mut printer = crate::diagnostics::TypePrinter::new(self.classes).plain();
            return format!(
                "{} cannot be converted to {}",
                printer.print(&self.named(result)),
                printer.print(target)
            );
        }
        let vars = variable_names(&self.vars);
        format!(
            "(compiler.misc.infer.no.conforming.instance.exists: {vars}, {}, {})",
            self.show(result),
            self.show(target)
        )
    }

    /// `t` as javac prints it, with inference variables named after their type parameters.
    /// javac shows a capture variable of a nested result in a type argument, bounded from
    /// above by variables its arguments instantiated, by that bound.
    fn instantiated_captures(&self) -> Vec<Option<Type>> {
        let known: Vec<Option<Type>> = self
            .vars
            .iter()
            .map(|var| var.eq.iter().find(|t| proper(t)).cloned())
            .collect();
        self.vars
            .iter()
            .map(|var| {
                if var.capture.is_none()
                    || !var.eq.iter().all(|t| matches!(t, Type::Capture(_)))
                    || !var.lower.is_empty()
                {
                    return None;
                }
                if var.upper.iter().all(proper) {
                    return None;
                }
                let upper: Vec<Type> = var.upper.iter().map(|t| substitute(t, &known)).collect();
                if !upper.iter().all(proper) {
                    return None;
                }
                generics::glb(self.classes, upper)
            })
            .collect()
    }

    fn named(&self, t: &Type) -> Type {
        crate::syntax::map_variables(t, &|name, _| {
            let i: usize = name.strip_prefix(INFERENCE)?.parse().ok()?;
            let var = self.vars.get(i)?;
            Some(match &var.capture {
                Some(capture) => {
                    let mut capture = capture.clone();
                    capture.wildcard = self.named(&capture.wildcard);
                    capture.upper = self.named(&capture.upper);
                    Type::Capture(capture)
                }
                None => Type::Variable(var.name.clone(), object().into()),
            })
        })
    }

    fn show(&self, t: &Type) -> String {
        crate::diagnostics::TypePrinter::new(self.classes).print(&self.named(t))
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

    fn unresolved_dependency(&self, a: usize, values: &[Option<Type>]) -> Option<usize> {
        let var = &self.vars[a];
        let mut found = None;
        for t in var.eq.iter().chain(&var.upper).chain(&var.lower) {
            visit(t, &mut |i| {
                if i != a && values.get(i).is_none_or(Option::is_none) {
                    found.get_or_insert(i);
                }
            });
            if found.is_some() {
                break;
            }
        }
        found
    }

    /// `a` and the unresolved variables it depends on transitively.
    fn cycle(&self, a: usize, remaining: &[usize]) -> Vec<usize> {
        let mut set = vec![a];
        let mut i = 0;
        while let Some(&b) = set.get(i) {
            for d in self.depends(b) {
                if remaining.contains(&d) && !set.contains(&d) {
                    set.push(d);
                }
            }
            i += 1;
        }
        set
    }

    // Resolve proper equality and lower bounds together before instantiating dependent captures.
    fn proper_lowers(&self) -> Vec<Option<Type>> {
        let mut values = vec![None; self.vars.len()];
        for (i, v) in self.vars.iter().enumerate() {
            if v.capture.is_none() && v.eq.iter().chain(&v.lower).any(proper) {
                values[i] = self.candidate(i, &values);
            }
        }
        values
    }

    fn cyclic_capture_mismatch(
        &self,
        ctx: &Context<'_, '_>,
        params: &[Type],
        exprs: &[Expr],
        hidden: usize,
    ) -> Option<(usize, Type, Type)> {
        let values = self.proper_lowers();
        for (i, v) in self.vars.iter().enumerate() {
            let Some(c) = &v.capture else { continue };
            let upper = substitute(&c.upper, &values);
            let wildcard = substitute(&c.wildcard, &values);
            if !proper(&wildcard) || !proper(&upper) {
                continue;
            }
            let mut capture = c.clone();
            capture.upper = upper;
            capture.wildcard = wildcard;
            let capture = Type::Capture(capture);
            let mismatch = self
                .vars
                .iter()
                .zip(&values)
                .enumerate()
                .any(|(j, (v, t))| {
                    t.as_ref().is_some_and(|t| {
                        v.lower.iter().any(|l| ivar(l) == Some(i))
                            && self.depends_on(i, j)
                            && !self.assignable(&capture, t)
                    })
                });
            if mismatch {
                for (index, (expr, p)) in exprs.iter().zip(params).enumerate() {
                    if input_variables(std::slice::from_ref(p))
                        .into_iter()
                        .any(|v| self.depends_on(v, i) && self.depends_on(i, v))
                        && !matches!(expr, Expr::Conditional(..) | Expr::Switch(_))
                        && let Some(a) = ctx.evidence(expr)
                        && proper(&a)
                        && a != Type::Null
                    {
                        return Some((index + hidden, a, p.clone()));
                    }
                }
            }
        }
        None
    }

    fn cyclic(&self, variable: usize) -> bool {
        self.depends_on(variable, variable)
    }

    fn depends_on(&self, variable: usize, target: usize) -> bool {
        let mut pending = self.depends(variable);
        let mut seen = vec![false; self.vars.len()];
        while let Some(next) = pending.pop() {
            if next == target {
                return true;
            }
            if !seen[next] {
                seen[next] = true;
                pending.extend(self.depends(next));
            }
        }
        false
    }

    /// Which variables something other than `Object` determines: a capture, or a
    /// bound whose own variables are determined.
    fn determined(&self) -> Vec<bool> {
        let mut determined: Vec<bool> = self.vars.iter().map(|v| v.capture.is_some()).collect();
        let mut changed = true;
        while changed {
            changed = false;
            for (i, v) in self.vars.iter().enumerate() {
                let known = |t: &Type| {
                    let mut all = true;
                    visit(t, &mut |j| all &= determined[j]);
                    all
                };
                if !determined[i]
                    && (v.eq.iter().chain(&v.lower).any(known)
                        || v.upper.iter().any(|u| !is_object(u) && known(u)))
                {
                    determined[i] = true;
                    changed = true;
                }
            }
        }
        determined
    }

    fn candidate(&self, a: usize, values: &[Option<Type>]) -> Option<Type> {
        let var = &self.vars[a];
        if let Some(e) = var.eq.iter().find(|t| proper(t)) {
            return Some(e.clone());
        }
        if let Some(c) = &var.capture {
            let upper = substitute(&c.upper, values);
            let wildcard = substitute(&c.wildcard, values);
            if !proper(&upper) || !proper(&wildcard) {
                return None;
            }
            let captured = Type::Capture(Box::new(CapturedType {
                pass: c.pass,
                upper: upper.clone(),
                wildcard,
                owner: c.owner.clone(),
                site: c.site,
                index: c.index,
            }));
            if !self.infer_captures || self.dependent_declarations() {
                return Some(captured);
            }
            // javac retries a failed capture instantiation at its upper bound (Infer.instantiateAsUninferredVars).
            let rejects = |bounds: &[Type], lower| {
                bounds.iter().any(|bound| {
                    let bound = substitute(bound, values);
                    proper(&bound)
                        && if lower {
                            !self.assignable(&bound, &captured)
                        } else {
                            !self.assignable(&captured, &bound)
                        }
                })
            };
            let depends = |ts: &[Type]| ts.iter().any(|t| ivar(t) == Some(a));
            let projected = self.vars.iter().enumerate().any(|(i, v)| {
                let equal = depends(&v.eq);
                if equal && v.upper[..v.declared_upper_count].iter().any(|u| !proper(u)) {
                    let mut declared = Solver::new(self.classes);
                    declared.vars = self
                        .vars
                        .iter()
                        .map(|var| {
                            Var {
                                upper: var.upper[..var.declared_upper_count]
                                    .iter()
                                    .map(|u| substitute(u, values))
                                    .collect(),
                                ..Var::default()
                            }
                            .into()
                        })
                        .collect();
                    if declared.add_eq(i, captured.clone()).is_err() {
                        return true;
                    }
                }
                (equal || depends(&v.upper)) && (rejects(&v.lower, true) || rejects(&v.eq, true))
                    || (equal || depends(&v.lower))
                        && (rejects(&v.upper, false) || rejects(&v.eq, false))
            });
            return Some(if projected { upper } else { captured });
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
            && let Some(runtime) = generics::runtime_exception_bound(self.classes, &upper)
        {
            return Some(runtime);
        }
        if upper.is_empty()
            && let Some(known) = self.incomplete_bound(a)
        {
            let upper = crate::syntax::VariableBound::complete(
                self.named(&substitute(known, values)),
                Some(crate::syntax::VariableDeclaration::incomplete(None)),
            );
            return Some(Type::Variable(var.name.clone(), upper));
        }
        generics::glb(self.classes, upper)
    }

    /// Resolves every inference variable, returning the instantiation of each.
    fn solve(&mut self) -> Option<Vec<Type>> {
        self.solve_all(false)
    }

    fn solve_all(&mut self, resolve_lower_dependencies: bool) -> Option<Vec<Type>> {
        if debug() {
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
        self.solve_set(all, resolve_lower_dependencies)?
            .into_iter()
            .collect()
    }

    /// Resolves the given variables, which must be closed under dependency.
    fn solve_set(
        &mut self,
        mut remaining: Vec<usize>,
        resolve_lower_dependencies: bool,
    ) -> Option<Vec<Option<Type>>> {
        let mut open = vec![false; self.vars.len()];
        for &a in &remaining {
            open[a] = true;
        }
        let mut values: Vec<Option<Type>> = self
            .vars
            .iter()
            .zip(open)
            .map(|(v, open)| {
                if open {
                    None
                } else {
                    v.eq.iter().find(|t| proper(t)).cloned()
                }
            })
            .collect();
        // An unresolved variable each one depends on: until it is resolved, the
        // dependent one is not ready either.
        let mut blocker: Vec<Option<usize>> = vec![None; self.vars.len()];
        while !remaining.is_empty() {
            // Pick the variables whose dependencies are resolved; otherwise the
            // smallest dependency cycle (approximated by all remaining variables
            // that the first one depends on transitively).
            let ready: Vec<usize> = remaining
                .iter()
                .copied()
                .filter(|&a| {
                    if blocker[a].is_some_and(|b| values[b].is_none()) {
                        return false;
                    }
                    blocker[a] = self.unresolved_dependency(a, &values);
                    blocker[a].is_none()
                })
                .collect();
            let cyclic = ready.is_empty();
            let batch = if cyclic {
                let pick = remaining
                    .iter()
                    .copied()
                    .find(|&a| self.vars[a].eq.iter().any(proper))
                    .or_else(|| {
                        remaining
                            .iter()
                            .copied()
                            .find(|&a| self.vars[a].lower.iter().any(proper))
                            .map(|a| {
                                if !resolve_lower_dependencies {
                                    return a;
                                }
                                // Resolve a lower variable against its target before taking
                                // the least upper bound of all lower bounds of a.
                                self.vars[a]
                                    .lower
                                    .iter()
                                    .filter_map(ivar)
                                    .find(|&d| {
                                        remaining.contains(&d)
                                            && self.vars[d].lower.is_empty()
                                            && self.vars[d]
                                                .upper
                                                .iter()
                                                .any(|t| proper(t) && !is_object(t))
                                    })
                                    .unwrap_or(a)
                            })
                    })
                    .or_else(|| {
                        // A throws variable can default only after its lower bounds have a type.
                        remaining
                            .iter()
                            .filter(|&&a| self.vars[a].throws)
                            .find_map(|&a| {
                                self.vars[a].lower.iter().filter_map(ivar).find(|d| {
                                    remaining.contains(d) && self.vars[*d].lower.is_empty()
                                })
                            })
                    })
                    .or_else(|| {
                        remaining
                            .iter()
                            .copied()
                            .find(|&a| self.vars[a].capture.is_some())
                    })
                    // javac instantiates a throws variable equal to another one through it.
                    .or_else(|| remaining.iter().copied().find(|&a| !self.vars[a].throws))
                    .unwrap_or(remaining[0]);
                vec![pick]
            } else {
                ready
            };
            let before = cyclic.then(|| (self.clone(), values.clone(), remaining.clone()));
            if let [a] = batch[..]
                && self.vars[a].capture.is_none()
                && self.candidate(a, &values).is_none()
                && let Some(fresh) = self.fresh_variables(&self.cycle(a, &remaining))
            {
                for (b, t) in fresh {
                    values[b] = Some(t.clone());
                    self.vars[b].eq.push(t);
                    remaining.retain(|r| *r != b);
                }
                continue;
            }
            let mut chosen = vec![];
            for &a in &batch {
                let mut value = self.candidate(a, &values);
                if value.is_none() && self.vars[a].capture.is_none() {
                    // Bounds that still mention variables of this batch: resolve
                    // them with the batch members erased to their candidates.
                    let var = &self.vars[a];
                    let partial: Vec<Type> = var
                        .upper
                        .iter()
                        .map(|t| substitute(t, &values))
                        .filter(proper)
                        .collect();
                    value = generics::glb(self.classes, partial);
                }
                if value.is_none() && self.vars[a].upper.iter().filter(|t| proper(t)).count() > 1 {
                    self.failure.get_or_insert((a, Bound::Upper, Bound::Upper));
                }
                chosen.push((a, value?));
            }
            for (a, value) in chosen {
                values[a] = Some(value.clone());
                if self.infer_captures && self.vars[a].capture.is_some() {
                    self.vars[a].eq.push(value);
                } else if let Some(fresh) = self.uninferred(a) {
                    // JLS 18.4 second attempt (javac `instantiateAsUninferredVars`).
                    let mut attempt = self.clone();
                    if attempt.add_eq(a, value).is_ok() {
                        *self = attempt;
                    } else {
                        values[a] = Some(fresh.clone());
                        self.vars[a].eq.push(fresh);
                    }
                } else {
                    let mut attempt = self.clone();
                    if attempt.add_eq(a, value).is_ok() {
                        *self = attempt;
                    } else if let Some(fresh) = self.fresh_variables(&self.cycle(a, &remaining)) {
                        // JLS 18.4 second attempt for the variables `a` depends on.
                        for (b, t) in fresh {
                            values[b] = Some(t.clone());
                            self.vars[b].eq.push(t);
                            remaining.retain(|r| *r != b);
                        }
                    } else {
                        let set = self.cycle(a, &remaining);
                        let (solver, saved) = match self.clone().uninferred_cycle(&set, values.clone(), false) {
                            Ok(solved) => solved,
                            Err(_) => {
                                // javac rolls the failed node back and instantiates it with
                                // `instantiateAsUninferredVars` before it gives up.
                                match self.clone().uninferred_cycle(&set, values, true) {
                                    Err(Uninferred::Eq(value, bound)) => {
                                        self.uninferred_failure = Some(Box::new((value, bound)));
                                    }
                                    // `reportBoundError` for a fresh variable's bound.
                                    Err(Uninferred::Upper(b)) => {
                                        self.failure = Some((b, Bound::Upper, Bound::Upper));
                                        self.uninferred_upper = true;
                                    }
                                    _ => {}
                                }
                                return None;
                            }
                        };
                        *self = solver;
                        values = saved;
                        remaining.retain(|r| !set.contains(r));
                    }
                }
                remaining.retain(|r| *r != a);
            }
            // javac's `SubstBounds` checks that the proper upper bounds of every variable have a
            // glb once another variable is instantiated.
            if let Some(bad) = self.upper_glb_violation(&values) {
                // javac's GraphSolver rolls a failed dependency cycle back and instantiates it
                // with `instantiateAsUninferredVars`.
                if let Some((solver, saved, mut rest)) = before
                    && let set = solver.cycle(batch[0], &rest)
                    && let Ok((solver, saved)) = solver.uninferred_cycle(&set, saved, true)
                {
                    *self = solver;
                    values = saved;
                    rest.retain(|&r| values[r].is_none());
                    remaining = rest;
                    continue;
                }
                if self.failure.is_none() {
                    self.failure = Some((bad, Bound::Upper, Bound::Upper));
                    self.upper_glb_failure = true;
                }
                return None;
            }
            // Substitute the new instantiations into the remaining bounds and
            // re-incorporate, which can surface new proper bounds.
            let resolved = |t: &Type| {
                let mut found = false;
                visit(t, &mut |i| {
                    found |= values.get(i).is_some_and(Option::is_some)
                });
                found
            };
            for &r in &remaining.clone() {
                let var = self.vars[r].clone();
                let me = || Type::Variable(format!("{INFERENCE}{r}"), object().into());
                for e in var.eq.iter().filter(|t| resolved(t)) {
                    let s = substitute(e, &values);
                    if s != *e && self.equal(&me(), &s).is_err() {
                        return None;
                    }
                }
                for u in var.upper.iter().filter(|t| resolved(t)) {
                    let s = substitute(u, &values);
                    if s != *u && self.subtype(&me(), &s).is_err() {
                        return None;
                    }
                }
                for l in var.lower.iter().filter(|t| resolved(t)) {
                    let s = substitute(l, &values);
                    if s != *l && self.subtype(&s, &me()).is_err() {
                        return None;
                    }
                }
            }
        }
        Some(values)
    }

    fn upper_glb_violation(&self, values: &[Option<Type>]) -> Option<usize> {
        (0..self.vars.len()).find(|&v| {
            if self.vars[v].capture.is_some() {
                return false;
            }
            let uppers: Vec<_> = self.vars[v]
                .upper
                .iter()
                .map(|t| substitute(t, values))
                .filter(proper)
                .collect();
            uppers.len() > 1
                && uppers
                    .iter()
                    .all(|t| matches!(t, Type::Object(_) | Type::Parameterized(..)))
                && generics::glb(self.classes, uppers).is_none()
        })
    }

    /// javac's `instantiateAsUninferredVars` for a cycle: a variable whose upper bounds mention
    /// the cycle becomes a fresh type variable, any other the glb of its upper bounds.
    fn uninferred_cycle(
        mut self,
        set: &[usize],
        mut values: Vec<Option<Type>>,
        fresh: bool,
    ) -> std::result::Result<(Self, Vec<Option<Type>>), Uninferred> {
        if set.iter().any(|&a| self.vars[a].capture.is_some()) {
            return Err(Uninferred::Other);
        }
        let (mentioning, plain): (Vec<usize>, Vec<usize>) = set.iter().partition(|&&a| {
            self.vars[a].upper.iter().any(|u| {
                let mut found = false;
                visit(u, &mut |i| found |= set.contains(&i));
                found
            })
        });
        for &a in &plain {
            let upper: Vec<Type> = self.vars[a]
                .upper
                .iter()
                .map(|t| substitute(t, &values))
                .collect();
            if !upper.iter().all(proper) {
                return Err(Uninferred::Other);
            }
            let value = if upper.is_empty() {
                object()
            } else {
                generics::glb(self.classes, upper).ok_or(Uninferred::Other)?
            };
            values[a] = Some(value.clone());
            self.vars[a].eq.push(value);
        }
        if !mentioning.is_empty() {
            if !fresh {
                return Err(Uninferred::Other);
            }
            // javac's `instantiateAsUninferredVars` bounds the fresh variables by the upper
            // bounds alone, and checks the others after.
            let saved_lower: Vec<_> = mentioning
                .iter()
                .map(|&a| std::mem::take(&mut self.vars[a].lower))
                .collect();
            let saved_eq: Vec<_> = mentioning
                .iter()
                .map(|&a| std::mem::take(&mut self.vars[a].eq))
                .collect();
            let prefix = self.fresh_prefix.clone();
            if prefix.is_none() {
                self.fresh_prefix = Some(crate::syntax::FRESH_VARIABLE.into());
            }
            let fresh = self.fresh_variables_checked(&mentioning);
            self.fresh_prefix = prefix;
            for ((&a, lower), eq) in mentioning.iter().zip(saved_lower).zip(saved_eq) {
                self.vars[a].lower = lower;
                self.vars[a].eq = eq;
            }
            let fresh =
                fresh.map_err(|failed| failed.map_or(Uninferred::Other, Uninferred::Upper))?;
            for (b, t) in fresh {
                values[b] = Some(t.clone());
                self.vars[b].eq.push(t);
            }
        }
        // javac checks the variables of a merged graph node in reverse discovery order.
        for &a in set.iter().rev() {
            let value = values[a].clone().ok_or(Uninferred::Other)?;
            let lower: Vec<Type> = self.vars[a].lower.iter().cloned().collect();
            for l in lower {
                if self.subtype(&substitute(&l, &values), &value).is_err() {
                    return Err(Uninferred::Other);
                }
            }
            let eq: Vec<Type> = self.vars[a].eq.iter().cloned().collect();
            for e in eq {
                let e = substitute(&e, &values);
                if e != value && self.equal(&e, &value).is_err() {
                    return Err(Uninferred::Eq(value, e));
                }
            }
        }
        if self.upper_glb_violation(&values).is_some() {
            return Err(Uninferred::Other);
        }
        Ok((self, values))
    }

    /// A fresh type variable for `a` when its only bounds are upper bounds that mention it.
    fn uninferred(&self, a: usize) -> Option<Type> {
        let mentions = self.vars[a].upper.iter().any(|u| {
            let mut found = false;
            visit(u, &mut |i| found |= i == a);
            found
        });
        if !mentions {
            return None;
        }
        Some(self.fresh_variables(&[a])?.pop()?.1)
    }

    /// JLS 18.4: fresh type variables for `set`, whose only bounds are upper bounds, each
    /// bounded by its upper bounds with the set replaced by the fresh variables.
    fn fresh_variables(&self, set: &[usize]) -> Option<Vec<(usize, Type)>> {
        self.fresh_variables_checked(set).ok()
    }

    /// `fresh_variables`, failing with the variable whose bound has no glb.
    fn fresh_variables_checked(
        &self,
        set: &[usize],
    ) -> std::result::Result<Vec<(usize, Type)>, Option<usize>> {
        let prefix = self.fresh_prefix.as_deref().ok_or(None)?;
        if set.iter().any(|&a| {
            let var = &self.vars[a];
            !var.eq.is_empty() || !var.lower.is_empty() || var.capture.is_some()
        }) {
            return Err(None);
        }
        let name = |a: usize| format!("{prefix}{a}.{}", self.vars[a].name);
        // Bounds recorded before other variables were instantiated still mention them.
        let mut inner: Vec<Option<Type>> = self
            .vars
            .iter()
            .map(|var| var.eq.iter().find(|t| proper(t)).cloned())
            .collect();
        let mut links = vec![];
        for &a in set {
            let link = std::rc::Rc::new(crate::syntax::VariableDeclaration::default());
            let erased = generics::glb(
                self.classes,
                self.vars[a].upper.iter().map(Type::erased).collect(),
            )
            .unwrap_or_else(object);
            inner[a] = Some(Type::Variable(
                name(a),
                crate::syntax::VariableBound::recursive(erased.erased(), link.clone()),
            ));
            links.push(link);
        }
        set.iter()
            .zip(links)
            .map(|(&a, link)| {
                let upper: Vec<Type> = self.vars[a]
                    .upper
                    .iter()
                    .map(|u| substitute(u, &inner))
                    .collect();
                if !upper.iter().all(proper) {
                    return Err(None);
                }
                let upper = if upper.is_empty() {
                    object()
                } else {
                    generics::glb(self.classes, upper).ok_or(Some(a))?
                };
                Ok((
                    a,
                    Type::Variable(
                        name(a),
                        crate::syntax::VariableBound::complete(upper, Some(link)),
                    ),
                ))
            })
            .collect()
    }

    fn apply(t: &Type, values: &[Type]) -> Type {
        let values: Vec<Option<Type>> = values.iter().cloned().map(Some).collect();
        substitute(t, &values)
    }
}

/// Why `uninferred_cycle` failed.
enum Uninferred {
    Other,
    /// An instantiation that fails an equality bound.
    Eq(Type, Type),
    /// The variable whose fresh bound has no glb.
    Upper(usize),
}

struct MethodType {
    params: Vec<Type>,
    result: Type,
    thrown: Vec<Type>,
}

impl<'e> Solver<'_, '_, 'e> {
    fn resolution_error(
        &self,
        mut recovery: Self,
        params: &[Type],
        actual: &[Type],
        expanded: bool,
    ) -> Option<String> {
        let reason = self.failure_message()?;
        let mut dependent = vec![self.failure?.0];
        let mut cursor = 0;
        while cursor < dependent.len() {
            for index in self.depends(dependent[cursor]) {
                if !dependent.contains(&index) {
                    dependent.push(index);
                }
            }
            cursor += 1;
        }
        for (i, var) in recovery.vars.iter_mut().enumerate() {
            if !dependent.contains(&i) {
                var.clone_from(&self.vars[i]);
            }
        }
        let values = recovery.solve()?;
        let fixed = params.len() - usize::from(expanded);
        let mut params = params.to_vec();
        if expanded {
            calls::expand_varargs(&mut params, actual.len())?;
        }
        for (i, (a, p)) in actual.iter().zip(params).enumerate() {
            let p = Solver::apply(&p, &values);
            if recovery.argument_compatible(a, &p).is_err() {
                let vars = variable_names(&self.vars);
                let key = if i < fixed {
                    "no.conforming.assignment.exists"
                } else {
                    "varargs.argument.mismatch"
                };
                // javac's argument types are captured.
                let a =
                    generics::capture_at(self.classes, a.clone(), std::ptr::from_ref(a) as usize);
                return Some(format!(
                    "(compiler.misc.infer.{key}: {vars}, (compiler.misc.inconvertible.types: {}, {}))",
                    self.show(&a),
                    self.show(&p)
                ));
            }
        }
        Some(reason)
    }

    /// Introduces inference variables for the type parameters of `method`, a member
    /// of `owner` accessed through `receiver`, and returns its type in their terms.
    fn method_type(
        &mut self,
        owner: &Class,
        receiver: Option<&Type>,
        method: &Method,
    ) -> Option<MethodType> {
        let (formals, signature) = formals(method.binary_signature.as_deref()?)?;
        let mut outer = generics::receiver_bindings(self.classes, owner, receiver)?;
        for (name, _) in &formals {
            outer.remove(name);
        }
        let first = self.vars.len();
        let vars = self.fresh(
            &formals,
            &outer,
            owner.erroneous_formals(Some(method)),
            &generics::ScopedBounds::method(self.classes, owner, method, receiver),
        )?;
        let traced = self.trace.is_some()
            && (self.classes.where_clauses || self.classes.disambiguate_tvars);
        if (traced || self.origins.is_some())
            && let Some(owner) = self.classes.find(&owner.name).ok().flatten()
            && let Some(method) = owner.methods.iter().find(|m| std::ptr::eq(*m, method))
        {
            let entry = (first..self.vars.len(), Declaration(owner, Some(method)));
            if let Some(origins) = &mut self.origins {
                origins.push(entry.clone());
            }
            if traced && let Some(trace) = &mut self.trace {
                trace.methods.push(entry);
            }
        }
        let (parameters, result) = signature.strip_prefix('(')?.split_once(')')?;
        let mut rest = parameters;
        let mut params = vec![];
        while !rest.is_empty() {
            params.push(ty(&mut rest, &vars)?);
        }
        let mut parts = result.split('^');
        let mut ret = parts.next()?;
        let mut result = ty(&mut ret, &vars)?;
        generics::specialize_method(
            self.classes,
            owner,
            receiver,
            method,
            &vars,
            &mut params,
            &mut result,
        );
        let thrown = parts
            .map(|mut t| ty(&mut t, &vars))
            .collect::<Option<Vec<_>>>()?;
        for t in &thrown {
            self.mark_throws(t);
        }
        Some(MethodType {
            params,
            result,
            thrown,
        })
    }
}

/// JLS 18.5.4 uses a fresh instantiation of the second method for each comparison.
pub(super) fn more_specific(
    ctx: &Context<'_, '_>,
    receiver: Option<&Type>,
    left: &[Type],
    right: &calls::Candidate<'_>,
    right_params: &[Type],
    expand: bool,
    args: Option<&[Expr]>,
) -> Option<bool> {
    let mut solver = Solver::new(ctx.classes);
    solver.fresh_prefix = Some(format!("{}specific.", crate::syntax::FRESH_VARIABLE).into());
    let hidden = generics::hidden_parameters(right.owner, right);
    let left = left.get(hidden..)?;
    let declared;
    let params = if right.generic() && !right.raw_receiver {
        let MethodType { mut params, .. } = solver.method_type(right.owner, receiver, right)?;
        if expand {
            calls::expand_varargs(&mut params, left.len())?;
        } else if left.len() != params.len() {
            return None;
        }
        declared = params;
        &declared[..]
    } else {
        right_params.get(hidden..)?
    };
    solver.parameters_more_specific(
        ctx,
        left,
        params,
        args.and_then(|args| args.get(hidden..)),
        |s| {
            // Resolve the method parameter types and their bounds for this comparison.
            s.resolve_some(&input_variables(params), true).is_some()
        },
    )
}

impl Solver<'_, '_, '_> {
    fn parameters_more_specific(
        &mut self,
        ctx: &Context<'_, '_>,
        left: &[Type],
        params: &[Type],
        args: Option<&[Expr]>,
        solvable: impl FnOnce(&mut Self) -> bool,
    ) -> Option<bool> {
        for i in 0..left.len().max(params.len()) {
            let b = params.get(i).or_else(|| params.last())?;
            let a = left.get(i).or_else(|| left.last())?;
            if let Some(arg) = args.and_then(|args| args.get(i))
                && let Some(preferred) = ctx.functional_preference(self, a, b, arg)
            {
                if !preferred {
                    return Some(false);
                }
            } else if if proper(a) && proper(b) {
                !calls::signature_subtype(ctx.classes, a, b).unwrap_or(false)
            } else {
                self.subtype(a, b).is_err()
            } {
                return Some(false);
            }
        }
        Some(!self.unchecked && solvable(self))
    }
}

/// Invocation type inference for a generic method whose arguments all have
/// standalone types (JLS 18.5.1 and 18.5.2). `target` is the assignment or
/// invocation context's target type, when there is one.
fn invocation(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[Type],
    context: CallContext,
    argument: bool,
) -> Option<generics::InferredCall> {
    let mut solver = Solver::new(classes);
    // JLS 18.4: a variable whose bounds mention it resolves to a fresh type variable.
    solver.fresh_prefix = Some(match context {
        CallContext::Standalone(Some(site)) => {
            format!("{}{site}.", crate::syntax::FRESH_VARIABLE).into()
        }
        _ => crate::syntax::FRESH_VARIABLE.into(),
    });
    let target = match context {
        CallContext::Target(t) | CallContext::ReferenceResult(t) => Some(t),
        _ => None,
    };
    let reference_constructor =
        matches!(context, CallContext::ReferenceResult(_)) && method.name == "<init>";
    let MethodType {
        params,
        result: result_type,
        thrown,
    } = if reference_constructor {
        solver.constructor_type(owner, Some(method), None)?
    } else {
        solver.method_type(owner, receiver, method)?
    };
    let hidden = generics::hidden_parameters(owner, method);
    if params.len() + hidden != method.params.len() {
        return None;
    }
    let actual = if reference_constructor {
        actual
    } else {
        actual.get(hidden..)?
    };
    let varargs = method.flags & VARARGS != 0;
    // Applicability by strict/loose invocation, then by variable arity.
    let mut applicable = None;
    if actual.len() == params.len() {
        let mut attempt = solver.clone();
        if actual
            .iter()
            .zip(&params)
            .all(|(a, p)| attempt.argument_compatible(a, p).is_ok())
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
            .all(|(a, p)| attempt.argument_compatible(a, p).is_ok())
            && actual[fixed.len()..]
                .iter()
                .all(|a| attempt.compatible(a, component).is_ok());
        if ok {
            applicable = Some((attempt, true));
        }
    }
    let declarations = solver;
    let (mut solver, expanded) = applicable?;
    let unchecked = solver.unchecked;
    let mut unchecked_bounds = solver.unchecked_bounds;
    let mut target_error = None;
    let mut forced_target = false;
    let mut target_values = None;
    if let Some(target) = target
        && !unchecked
        && *target != Type::Void
        && result_type != Type::Void
    {
        let mut attempt = solver.clone();
        attempt.failure = None;
        if let Some(id) = ivar(&result_type)
            && solver.incomplete_bound(id).is_some()
            && solver.vars[id]
                .eq
                .iter()
                .chain(&solver.vars[id].lower)
                .any(proper)
            && let Some(values) = attempt.solve()
        {
            let result = &values[id];
            if attempt.compatible(result, target).is_err() {
                target_error = Some(format!(
                    "(compiler.misc.inconvertible.types: {}, {})",
                    attempt.show(result),
                    attempt.show(target)
                ));
            }
            target_values = Some(values);
        } else if let Err(error) = attempt.return_compatible(&result_type, target) {
            target_error = Some(attempt.result_mismatch(error, &result_type, target, false));
        } else if let (Some(values), solved_unchecked) = {
            // javac checks the instantiations against their bounds with the call's warner.
            let returned = std::mem::take(&mut attempt.unchecked);
            let values = attempt.solve();
            let solved = attempt.unchecked;
            attempt.unchecked |= returned;
            (values, solved)
        } {
            // javac solves a poly argument with `noWarnings`: unchecked bounds from its return
            // constraints do not erase it.
            if !argument {
                unchecked_bounds |= attempt.unchecked_bounds || solved_unchecked;
            }
            target_values = Some(values);
        } else {
            let mut retry = solver.clone();
            retry.return_compatible(&result_type, target).ok()?;
            target_values = retry.solve_all(true);
            if target_values.is_some() {
                unchecked_bounds |= retry.unchecked_bounds;
            } else {
                forced_target = attempt.upper_glb_failure;
                target_error = Some(if attempt.upper_glb_failure {
                    attempt.failure_message()?
                } else {
                    attempt.resolution_error(declarations, &params, actual, expanded)?
                });
            }
        }
    }
    let values = target_values.or_else(|| solver.solve())?;
    unchecked_bounds |= solver.unchecked_bounds;
    if unchecked || unchecked_bounds {
        let mut inferred: Vec<Type> = method.params.iter().map(|(_, t)| t.clone()).collect();
        for (slot, p) in inferred[hidden..].iter_mut().zip(&params) {
            *slot = Solver::apply(p, &values);
        }
        // javac erases the instantiated return type (JDK-8174249), not the declared one.
        return Some(generics::InferredCall {
            unchecked: true,
            expanded,
            params: inferred,
            result: Solver::apply(&result_type, &values).erased(),
            exceptions: (!thrown.is_empty()).then(|| {
                thrown
                    .iter()
                    .map(|t| Solver::apply(t, &values).erased())
                    .collect()
            }),
            target_error: None,
            forced_target: false,
        });
    }
    let mut inferred: Vec<Type> = method.params[..hidden]
        .iter()
        .map(|(_, t)| t.clone())
        .collect();
    inferred.extend(params.iter().map(|p| Solver::apply(p, &values)));
    let thrown: Vec<Type> = thrown.iter().map(|t| Solver::apply(t, &values)).collect();
    Some(generics::InferredCall {
        unchecked: false,
        expanded,
        params: inferred,
        result: Solver::apply(&result_type, &values),
        exceptions: (!thrown.is_empty()).then_some(thrown),
        target_error,
        forced_target,
    })
}

/// The phases of JLS 15.12.2.2–.4.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Phase {
    Strict,
    Loose,
    Varargs,
}

/// Whether `arg` is a poly expression in an invocation context (JLS 15.2).
pub(super) fn poly_argument(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    match arg {
        Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => true,
        Expr::New(_, _, true, _) | Expr::Switch(_) => true,
        Expr::Call(receiver, name, args, None, _) => {
            invoked_methods(ctx, receiver.as_deref(), name, args)
                .is_some_and(|(_, methods)| methods.iter().any(|m| generic_result(m)))
        }
        Expr::Conditional(_, yes, no, _) => !standalone_conditional(ctx, yes, no),
        _ => ctx.diamond_allocation(arg).is_some(),
    }
}

/// A diamond allocation of a class that is not generic, an error javac reports at the
/// argument instead of at the invocation.
pub(super) fn non_generic_diamond(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    ctx.diamond_allocation(arg).is_some_and(|allocation| {
        !allocation
            .owner
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
    })
}

/// Whether each result of a poly argument fits a strict invocation context (JLS 15.12.2.2):
/// a poly result needs a reference formal, a standalone one no boxing. An erroneous result
/// fits any formal.
fn strict_results(ctx: &Context<'_, '_>, arg: &Expr, primitive: bool) -> bool {
    specificity::all_results(arg, &mut |part| {
        if matches!(part, Expr::Erroneous(..)) {
            true
        } else if poly_argument(ctx, part) {
            !primitive
        } else {
            ctx.evidence(part).is_none_or(|t| match t {
                Type::Null => !primitive,
                t => t.reference() != primitive,
            })
        }
    })
}

fn potentially_applicable(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> bool {
    let declared = Solver::new(ctx.classes)
        .method_type(method.owner, receiver, method)
        .map_or_else(|| method.params.clone(), |m| m.params);
    let fits = |params: &[Type]| {
        args.iter()
            .zip(params)
            // A lambda fits a type parameter of the candidate (JLS 15.12.2.1).
            .all(|(arg, formal)| {
                ivar(formal).is_some()
                    || matches!(formal, Type::Variable(..))
                    || potentially_compatible(ctx, arg, formal)
            })
    };
    let fixed = args.len() == declared.len() && fits(&declared);
    fixed
        || method.flags & VARARGS != 0 && {
            let mut params = declared.clone();
            calls::expand_varargs(&mut params, args.len()).is_some() && fits(&params)
        }
}

/// JLS 15.12.2.1: a functional argument and its target agree in shape.
fn potentially_compatible(ctx: &Context<'_, '_>, arg: &Expr, formal: &Type) -> bool {
    if ivar(formal).is_some() {
        return true;
    }
    match arg {
        Expr::Lambda(lambda) => {
            ctx.functional_signature(formal)
                .is_ok_and(|(_, params, _)| params.len() == lambda.params.len())
                && ctx.compatible_lambda_shape(lambda, formal)
        }
        Expr::MethodReference(base, name, _, _) => ctx.potentially_compatible(base, name, formal),
        // The array type's notional constructor takes the length (JLS 15.13.1).
        Expr::ArrayConstructor(..) => ctx
            .functional_signature(formal)
            .is_ok_and(|(_, params, _)| params.len() == 1),
        Expr::Conditional(..) | Expr::Switch(_) => specificity::all_results(arg, &mut |part| {
            matches!(part, Expr::Conditional(..) | Expr::Switch(_))
                || potentially_compatible(ctx, part, formal)
        }),
        _ => true,
    }
}

/// The receiver type and the candidates of an invocation. The receiver of an invocation is
/// never a poly expression: it is typed standalone.
fn invoked_methods<'a>(
    ctx: &Context<'a, '_>,
    receiver: Option<&Expr>,
    name: &str,
    args: &[Expr],
) -> Option<(Option<Type>, Vec<calls::Candidate<'a>>)> {
    let receiver_type = match receiver {
        Some(base) if ctx.class_qualifier(base).ok()?.is_none() => {
            Some(match ctx.known_expression_type(base).ok()? {
                Some(ty) => ty,
                None => ctx.receiver_type(base)?,
            })
        }
        _ => None,
    };
    let methods = match &receiver_type {
        Some(ty) => ctx.receiver_methods(ty, name, args),
        None => ctx.argument_methods(receiver, name, args),
    }
    .ok()??;
    Some((receiver_type, methods))
}

/// Whether the return type of a generic method mentions its own type parameters (JLS 15.12).
fn generic_result(method: &Method) -> bool {
    generic_result_signature(method.binary_signature.as_deref())
}

pub(super) fn generic_result_signature(signature: Option<&str>) -> bool {
    let Some((formals, rest)) = signature.and_then(crate::signature::formals) else {
        return false;
    };
    let result = rest.split_once(')').map_or("", |(_, r)| r);
    let result = result.split('^').next().unwrap_or(result);
    formals
        .iter()
        .any(|(name, _)| result.contains(&format!("T{name};")))
}

/// JLS 15.12.2.2–.4 and 18.5.1: whether `method` is applicable to `args` in `phase`. An
/// argument not pertinent to applicability is only checked for potential compatibility.
/// `None` when an argument has no standalone type to check.
pub(super) fn applicable(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    phase: Phase,
) -> Option<bool> {
    if args.is_empty() {
        return applicable_uncached(ctx, method, receiver, args, phase);
    }
    let key = ctx.memo_key(
        args.as_ptr() as usize,
        (
            "applicable",
            std::ptr::from_ref(method.method) as usize,
            phase as u8,
            method.fixed_parameters,
            &method.params,
        ),
        &[receiver],
    );
    let probes = ctx.probes.get_or_init(Default::default);
    if let Some(&cached) = probes.borrow().applicable.get(&key) {
        return cached;
    }
    let result = applicable_uncached(ctx, method, receiver, args, phase);
    probes.borrow_mut().applicable.insert(key, result);
    result
}

fn applicable_uncached(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    phase: Phase,
) -> Option<bool> {
    let expand = phase == Phase::Varargs;
    let Ok(Some(declared)) = method.parameters_for(args.len(), expand) else {
        return Some(false);
    };
    // An enum constructor's name and ordinal precede the arguments.
    let hidden = generics::hidden_parameters(method.owner, method);
    let args = args.get(hidden..)?;
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.applicability_only = true;
    solver.infer_captures = true;
    solver.fresh_prefix = Some(format!("{}applicable.", crate::syntax::FRESH_VARIABLE).into());
    let params = if method.generic() && !method.fixed_parameters {
        let MethodType { mut params, .. } = solver.method_type(method.owner, receiver, method)?;
        if params.len() + hidden != method.params.len() {
            return None;
        }
        if expand {
            calls::expand_varargs(&mut params, args.len())?;
        }
        params
    } else {
        declared[hidden..].to_vec()
    };
    arguments_applicable(ctx, solver, args, &params, phase, true)
}

/// The argument checks of `applicable` against instantiated formals, then 18.5.1 resolution.
fn arguments_applicable<'e>(
    ctx: &Context<'_, '_>,
    mut solver: Solver<'_, '_, 'e>,
    args: &'e [Expr],
    params: &[Type],
    phase: Phase,
    resolve: bool,
) -> Option<bool> {
    for (arg, formal) in args.iter().zip(params) {
        // javac's error type accepts any argument.
        if ctx.classes.erroneous_type(formal).unwrap_or(false) {
            continue;
        }
        let fits = if !pertinent(ctx, arg, formal) {
            potentially_compatible(ctx, arg, formal)
        } else if poly(arg) {
            potentially_compatible(ctx, arg, formal)
                && solver.functional(ctx, arg, formal).is_some()
                && {
                    // The solver checks a result only through its inference variables.
                    let ground = solver.instantiate(formal);
                    !proper(&ground)
                        || ctx
                            .type_probe(&mut Pool::default())
                            .checked_expr(arg, &ground)
                            .is_ok()
                }
        } else {
            let strict = phase == Phase::Strict;
            let primitive = !formal.reference() && ivar(formal).is_none();
            let erroneous = matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                && !specificity::all_results(arg, &mut |part| {
                    !matches!(part, Expr::Erroneous(..))
                        && (poly_argument(ctx, part) || ctx.evidence(part).is_some())
                });
            if erroneous {
                // Like javac's error type, an erroneous result fits any target.
                let fits = specificity::all_results(arg, &mut |part| {
                    if matches!(part, Expr::Erroneous(..)) {
                        return true;
                    }
                    if poly_argument(ctx, part) {
                        return solver.argument(ctx, part, formal).is_some();
                    }
                    ctx.evidence(part).is_none_or(|actual| {
                        solver
                            .standalone_argument(ctx, part, actual, formal)
                            .is_some()
                    })
                });
                if !fits || strict && !strict_results(ctx, arg, primitive) {
                    return Some(false);
                }
                continue;
            }
            let mut attempt = solver.clone();
            attempt.unchecked = false;
            let lifted = poly_argument(ctx, arg).then(|| attempt.argument(ctx, arg, formal));
            if lifted == Some(None) {
                return Some(false);
            }
            // Only an unchecked nested invocation has its erased standalone type, not one
            // whose bounds alone need an unchecked conversion.
            let checked_nested = || {
                let mut quiet = solver.clone();
                quiet.unchecked = false;
                quiet.quiet_raw_bounds = true;
                quiet.argument(ctx, arg, formal).is_some() && !quiet.unchecked
            };
            if lifted.is_some() && (!attempt.unchecked || checked_nested()) {
                solver = attempt;
                !strict || strict_results(ctx, arg, primitive)
            } else {
                // An unchecked invocation has its erased standalone type (JLS 15.12.2.6).
                let actual = ctx.evidence(arg)?;
                let boxing = actual != Type::Null && actual.reference() == primitive;
                !(strict && boxing)
                    && !(actual == Type::Null && primitive)
                    && solver
                        .standalone_argument(ctx, arg, actual, formal)
                        .is_some()
            }
        };
        // The solver checks a functional result only through its inference variables.
        let fits = fits
            && (!matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                || specificity::all_results(arg, &mut |part| !poly(part))
                || !pertinent(ctx, arg, formal)
                || {
                    let ground = solver.instantiate(formal);
                    !proper(&ground)
                        || ctx
                            .type_probe(&mut Pool::default())
                            .checked_expr(arg, &ground)
                            .is_ok()
                });
        if !fits {
            if debug() {
                eprintln!("  applicable: argument does not fit {}", formal.signature());
            }
            return Some(false);
        }
    }
    let reduced = solver.reduce_pertinent(ctx).is_some();
    Some(reduced && (!resolve || solver.solve().is_some()))
}

/// Use the nested call's bounds before deferred callbacks contribute their constraints (JLS 18.5.2.2).
pub(super) fn nested_callback_applicability(
    ctx: &Context<'_, '_>,
    call: &Expr,
    target: &Type,
) -> Result<Option<Type>> {
    let mut solver = Solver::new(ctx.classes);
    solver.applicability_only = true;
    let Some(result) = solver.lift_call(ctx, call) else {
        return Ok(None);
    };
    let deferred = std::mem::take(&mut solver.deferred);
    if solver.unchecked {
        // Unchecked applicability erases the invocation result before it meets the enclosing target.
        return ctx
            .type_probe(&mut Pool::default())
            .invocation_expr(call, CallContext::standalone(call))
            .map(Some);
    }
    if proper(&result)
        || !deferred.iter().any(|d| match d.expr {
            Expr::MethodReference(base, name, _, _) => ctx.inexact_reference(base, name),
            Expr::Switch(_) | Expr::Conditional(..) => true,
            Expr::Lambda(lambda) => ivar(&d.formal).is_some() || ctx.deferred_lambda(lambda),
            _ => false,
        })
    {
        return Ok(None);
    }
    for deferred in &deferred {
        let (arg, formal) = (deferred.expr, &deferred.formal);
        if matches!(arg, Expr::Switch(_) | Expr::Conditional(..)) || ivar(formal).is_some() {
            continue;
        }
        if let Expr::Lambda(lambda) = arg {
            let (_, params, _) = ctx.functional_signature(formal)?;
            if params.len() != lambda.params.len() || !ctx.compatible_lambda_shape(lambda, formal) {
                return Err("incompatible nested lambda shape".into());
            }
        }
        if let Expr::MethodReference(base, name, _, _) = arg
            && !ctx.potentially_compatible(base, name, formal)
        {
            return Err("incompatible nested method reference".into());
        }
        if !ctx.deferred_result(arg) {
            solver
                .functional(ctx, arg, formal)
                .ok_or("incompatible nested callback")?;
        }
    }
    solver
        .return_compatible(&result, target)
        .map_err(|_| "incompatible nested invocation")?;
    // Callback result variables can remain open until the enclosing overload is selected.
    let switches = deferred
        .iter()
        .filter(|arg| {
            matches!(arg.expr, Expr::Switch(_))
                && !solver.deferred_callback_branch(ctx, arg.expr, &arg.formal)
        })
        .collect::<Vec<_>>();
    let mut required = Vec::new();
    for ty in std::iter::once(&result).chain(switches.iter().map(|arg| &arg.formal)) {
        visit(ty, &mut |i| {
            if !required.contains(&i) {
                required.push(i);
            }
        });
    }
    solver
        .resolve_some(&required, false)
        .ok_or("incompatible nested invocation bounds")?;
    for arg in switches {
        let target = solver.instantiate(&arg.formal);
        let mut pool = Pool::default();
        let mut probe = ctx.type_probe(&mut pool);
        let actual = probe.applicability_argument(arg.expr, &target)?;
        probe.convert(&actual, &target)?;
    }
    Ok(Some(solver.instantiate(&result)))
}

fn variable_names(variables: &[SharedVar]) -> String {
    variables
        .iter()
        .map(|v| v.name.as_str())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

fn argument_inference_error(variables: &[SharedVar], varargs: bool, reason: String) -> String {
    let key = if varargs {
        "varargs.argument.mismatch"
    } else {
        "no.conforming.assignment.exists"
    };
    let names = variable_names(variables);
    format!("(compiler.misc.infer.{key}: {names}, {reason})")
}

pub(super) fn nested_applicability_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    arg: &Expr,
    index: usize,
) -> Option<String> {
    let mut solver = Solver::new(ctx.classes);
    let generic = method.generic() && !method.fixed_parameters;
    let formal = if generic {
        solver
            .method_type(method.owner, receiver, method)?
            .params
            .into_iter()
            .nth(index)?
    } else {
        method.params.get(index)?.clone()
    };
    let result = solver.lift_call(ctx, arg)?;
    if solver.return_compatible(&result, &formal).is_ok() && solver.solve().is_some() {
        return None;
    }
    solver.format_failure(generic, false)
}

/// javac's check phase for an applicable method whose lifted generic call arguments
/// instantiate to a type that does not convert to the instantiated formal, as when a raw
/// lower bound passed an upper bound unchecked.
pub(super) fn check_phase_mismatch(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: Option<&Type>,
) -> Option<String> {
    if method.fixed_parameters || !method.generic() || method.flags & VARARGS != 0 {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let MethodType { params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    if params.len() != args.len() {
        return None;
    }
    let mut lifted = vec![];
    for (arg, formal) in args.iter().zip(&params) {
        if matches!(arg, Expr::Call(_, _, _, None, _)) && poly_argument(ctx, arg) {
            let actual = solver.lift_call(ctx, arg)?;
            solver.return_compatible(&actual, formal).ok()?;
            lifted.push((actual, formal));
        } else {
            solver.argument(ctx, arg, formal)?;
        }
    }
    if !solver.deferred.is_empty() {
        return None;
    }
    if let Some(target) = target {
        solver.return_compatible(&result, target).ok()?;
    }
    let values = solver.clone().solve()?;
    for (actual, formal) in lifted {
        let from = Solver::apply(&actual, &values);
        let required = Solver::apply(formal, &values);
        if !proper(&from) || !proper(&required) || ctx.convertible(&from, &required, true).ok()? {
            continue;
        }
        return Some(format!(
            "(compiler.misc.infer.no.conforming.assignment.exists: {}, (compiler.misc.inconvertible.types: {}, {}))",
            variable_names(&solver.vars),
            solver.show(&from),
            solver.show(&required)
        ));
    }
    None
}

/// A nested call's declared class result with its variables uninferred, as `Object`.
pub(super) fn recovered_result(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
) -> Option<Type> {
    let mut solver = Solver::new(ctx.classes);
    let result = solver.method_type(method.owner, receiver, method)?.result;
    if ivar(&result).is_some() {
        return None;
    }
    Some(substitute(&result, &vec![Some(object()); solver.vars.len()]))
}

/// The reason javac's resolution of a sole candidate fails on a nested generic call: a
/// dependency cycle whose variables `instantiateAsUninferredVars` cannot equate, or a
/// result equal to a capture that does not fit the formal.
pub(super) fn uninferred_nested_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    arg: &Expr,
    index: usize,
    capture_base: usize,
) -> Option<String> {
    if method.fixed_parameters || !method.generic() || method.flags & VARARGS != 0 {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    // javac captures the nested call's arguments again in its inference context.
    solver.capture_base = capture_base;
    let formal = solver
        .method_type(method.owner, receiver, method)?
        .params
        .into_iter()
        .nth(index)?;
    if ctx.has_nested_callback(arg) {
        return None;
    }
    let result = solver.lift_call(ctx, arg)?;
    if !solver.deferred.is_empty() {
        return None;
    }
    if solver.return_compatible(&result, &formal).is_err() {
        // A nested result equal to a capture: javac's incorporation checks the capture
        // against the formal by its declared bound, which it does not capture again.
        let (a, ..) = solver.failure?;
        if !solver.vars[a].eq.iter().any(|t| matches!(t, Type::Capture(_))) {
            return None;
        }
        return solver.format_failure(true, false);
    }
    if solver.solve().is_some() {
        return None;
    }
    if solver.uninferred_upper {
        // javac lists every propagated upper bound, in reverse incorporation order.
        let mut listed = Solver::new(ctx.classes);
        listed.capture_base = capture_base;
        listed.keep_object = true;
        let formal = listed
            .method_type(method.owner, receiver, method)?
            .params
            .into_iter()
            .nth(index)?;
        let result = listed.lift_call(ctx, arg)?;
        if listed.return_compatible(&result, &formal).is_ok()
            && listed.solve().is_none()
            && listed.uninferred_upper
        {
            return listed.format_failure(false, false);
        }
        return solver.format_failure(true, false);
    }
    solver.uninferred_failure.as_ref()?;
    solver.format_failure(true, false)
}

pub(super) fn inferred_argument_error(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
) -> Option<crate::diagnostics::where_clauses::InferredArgument> {
    if method.fixed_parameters
        || !method.generic()
        || !args
            .iter()
            .any(|arg| matches!(arg, Expr::Call(_, _, _, None, _)))
    {
        return None;
    }
    // Recheck lifted invocation arguments against their instantiated parameter types (JLS 18.5.2.2).
    let mut solver = Solver::new(ctx.classes);
    if ctx.classes.where_clauses || ctx.classes.disambiguate_tvars {
        solver.trace = Some(Box::default());
    }
    let MethodType { params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    let own = solver.vars.len();
    let mut checks = vec![];
    solver.lift_method_arguments(
        ctx,
        args,
        &params,
        0..own,
        method.flags & VARARGS != 0,
        |actual, formal, expanded| checks.push((actual, formal.clone(), expanded)),
    )?;
    if checks.is_empty() {
        return None;
    }
    let result = target_captures(result, target);
    solver.return_compatible(&result, target).ok()?;
    let deferred = solver
        .deferred
        .iter()
        .any(|arg| ctx.deferred_result(arg.expr));
    solver.reduce_deferred(ctx);
    let values = solver.solve()?;
    checks.into_iter().find_map(|(actual, formal, expanded)| {
        let actual = Solver::apply(&actual, &values);
        let formal = Solver::apply(&formal, &values);
        let reason = ctx.conversion_reason(&actual, &formal).ok()??;
        let mut methods = vec![];
        if let Some(trace) = &solver.trace {
            for (variables, Declaration(owner, method)) in trace.methods.iter().cloned() {
                let method = method?;
                let index = owner.methods.iter().position(|m| std::ptr::eq(m, method))?;
                methods.push((variables, owner.name.clone(), index));
            }
        }
        Some(crate::diagnostics::where_clauses::InferredArgument {
            variables: solver.vars.iter().map(|var| var.name.clone()).collect(),
            methods,
            mismatch: reason,
            varargs: expanded,
            deferred,
        })
    })
}

/// An argument that no longer fits its parameter after javac's `instantiateAsUninferredVars`.
pub(super) struct UninferredMismatch {
    pub index: usize,
    pub varargs: bool,
    pub variables: Vec<String>,
    /// Variable ranges with the owner and index of the method declaring them.
    pub methods: Vec<(std::ops::Range<usize>, String, usize)>,
    pub formal: Type,
}

/// javac gives up on a dependency cycle it cannot resolve, instantiates its variables by their
/// upper bounds alone (a fresh type variable where those mention the cycle) and then checks
/// the standalone arguments against the instantiated parameters.
pub(super) fn uninferred_argument_mismatch(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[(&Expr, Option<&Type>)],
) -> Option<UninferredMismatch> {
    if method.fixed_parameters
        || !method.generic()
        || !args
            .iter()
            .any(|(arg, _)| matches!(arg, Expr::Call(_, _, _, None, _)))
    {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    solver.origins = Some(vec![]);
    let MethodType { params, .. } = solver.method_type(method.owner, receiver, method)?;
    let own = solver.vars.len();
    let hidden = generics::hidden_parameters(method.owner, method);
    let args = args.get(hidden..)?;
    let varargs = method.flags & VARARGS != 0;
    let fixed = params.len().checked_sub(usize::from(varargs))?;
    let element = match params.last() {
        Some(Type::Array(element)) if varargs => Some(&**element),
        _ => None,
    };
    if args.len() < fixed || !varargs && args.len() != fixed {
        return None;
    }
    let formal = |i: usize| if i < fixed { params.get(i) } else { element };
    for (i, (arg, _)) in args.iter().enumerate() {
        let first = solver.deferred.len();
        if poly(arg) {
            solver.operand(ctx, arg, formal(i)?)?;
        } else {
            solver.lifted_argument(ctx, arg, formal(i)?)?;
        }
        for pending in &mut solver.deferred[first..] {
            if pending.variables.is_empty() {
                pending.variables = 0..own;
                pending.varargs = i >= fixed;
            }
        }
    }
    solver.reduce_deferred(ctx);
    if solver.clone().solve().is_some() {
        return None;
    }
    let all: Vec<usize> = (0..solver.vars.len()).collect();
    if all.iter().any(|&a| {
        let var = &solver.vars[a];
        var.capture.is_some() || !var.eq.is_empty() || solver.cycle(a, &all).len() != all.len()
    }) {
        return None;
    }
    let free = |t: &Type| {
        let mut found = false;
        visit(t, &mut |_| found = true);
        found
    };
    let (fresh, ground): (Vec<usize>, Vec<usize>) = all
        .iter()
        .partition(|&&a| solver.vars[a].upper.iter().any(free));
    for a in ground {
        let upper = solver.vars[a].upper.to_vec();
        let value = if upper.is_empty() {
            object()
        } else {
            generics::glb(ctx.classes, upper)?
        };
        solver.vars[a].eq.push(value);
    }
    solver.fresh_prefix = Some(format!("{}uninferred.", crate::syntax::FRESH_VARIABLE).into());
    let mut values: Vec<Option<Type>> = solver
        .vars
        .iter()
        .map(|var| var.eq.first().cloned())
        .collect();
    for (a, value) in solver.fresh_variables(&fresh)? {
        values[a] = Some(value);
    }
    let methods: Vec<_> = solver
        .origins
        .iter()
        .flatten()
        .filter_map(|(variables, Declaration(owner, method))| {
            let method = (*method)?;
            let index = owner.methods.iter().position(|m| std::ptr::eq(m, method))?;
            Some((variables.clone(), owner.name.clone(), index))
        })
        .collect();
    args.iter().enumerate().find_map(|(i, (arg, actual))| {
        if poly(arg) || matches!(arg, Expr::Call(_, _, _, None, _)) {
            return None;
        }
        let formal = substitute(formal(i)?, &values);
        (!javac_subtype(ctx.classes, (*actual)?, &formal)?).then(|| UninferredMismatch {
            index: i + hidden,
            varargs: i >= fixed,
            variables: solver.vars.iter().map(|var| var.name.clone()).collect(),
            methods: methods.clone(),
            formal,
        })
    })
}

/// javac's `isSubtype` for the instantiated parameter of `uninferred_argument_mismatch`: it
/// reaches a capture variable with a lower bound only through that bound, also from a type
/// variable bounded by the capture variable itself. `None` where the types have another shape.
fn javac_subtype(classes: &Classes<'_>, s: &Type, t: &Type) -> Option<bool> {
    if s == t {
        return Some(true);
    }
    match (s, t) {
        (Type::Parameterized(..), Type::Parameterized(name, formals)) => {
            let Type::Parameterized(_, actuals) = generics::as_super(classes, s, name).ok()??
            else {
                return None;
            };
            for (actual, formal) in actuals.iter().zip(formals) {
                let contained = match formal {
                    Type::Super(lower)
                        if !matches!(actual, Type::Wildcard | Type::Extends(_) | Type::Super(_)) =>
                    {
                        javac_subtype(classes, lower, actual)?
                    }
                    formal if formal == actual => true,
                    _ => return None,
                };
                if !contained {
                    return Some(false);
                }
            }
            Some(true)
        }
        (_, Type::Capture(c)) if matches!(c.wildcard, Type::Super(_)) => {
            let Type::Super(lower) = &c.wildcard else {
                unreachable!()
            };
            javac_subtype(classes, s, lower)
        }
        (Type::Variable(name, bound), _) if name.starts_with(crate::syntax::FRESH_VARIABLE) => {
            javac_subtype(classes, bound, t)
        }
        _ => assignable(classes, s, t).ok(),
    }
}

// A target that already holds the capture of this call's wildcard result.
fn target_captures(result: Type, target: &Type) -> Type {
    match (result, target) {
        (Type::Parameterized(name, mut args), Type::Parameterized(owner, targets))
            if name == *owner && args.len() == targets.len() =>
        {
            for (i, (arg, target)) in args.iter_mut().zip(targets).enumerate() {
                if let Type::Capture(c) = target
                    && wildcard(arg)
                    && c.owner == name
                    && c.index == i
                {
                    *arg = target.clone();
                }
            }
            Type::Parameterized(name, args)
        }
        (result, _) => result,
    }
}

pub(super) fn known_callback_inputs(ctx: &Context<'_, '_>, call: &Expr) -> bool {
    let mut solver = Solver::new(ctx.classes);
    solver.lift_call(ctx, call).is_some()
        && !solver.deferred.is_empty()
        && solver
            .deferred
            .iter()
            .all(|arg| solver.proper_callback_inputs(ctx, &arg.formal))
}

pub(super) fn callback_result_mismatch(
    ctx: &Context<'_, '_>,
    call: &Expr,
    target: &Type,
    plain: bool,
) -> Option<(Type, String)> {
    let mut solver = Solver::new(ctx.classes);
    let result = solver.lift_call(ctx, call)?;
    if proper(&result) || solver.deferred.is_empty() {
        return None;
    }
    for pending in std::mem::take(&mut solver.deferred) {
        if !solver.proper_callback_inputs(ctx, &pending.formal) {
            return None;
        }
        pending.scopes.with_scope(ctx, pending.expr, |ctx| {
            solver.functional(ctx, pending.expr, &pending.formal)
        })?;
    }
    let actual = Solver::apply(&result, &solver.clone().solve()?);
    let error = solver.return_compatible(&result, target).err()?;
    Some((
        actual,
        solver.result_mismatch(error, &result, target, plain),
    ))
}

pub(super) fn nested_callback_error<'a>(
    ctx: &Context<'a, '_>,
    call: &Expr,
    target: Option<&Type>,
    previous_target: Option<&Type>,
    clauses: Option<&mut WhereClauses<'a>>,
) -> Option<String> {
    let mut solver = Solver::new(ctx.classes);
    let result = solver.lift_call(ctx, call)?;
    if let Some(target) = target {
        solver.return_compatible(&result, target).ok()?;
    }
    let previous_values = previous_target
        .filter(|_| ctx.classes.compiler_level >= 25)
        .and_then(|t| {
            let mut previous = solver.clone();
            previous.return_compatible(&result, t).ok()?;
            previous.solve()
        });
    let values = solver.clone().solve()?;
    for arg in std::mem::take(&mut solver.deferred) {
        let mut formal = Solver::apply(&arg.formal, &values);
        let Expr::Lambda(lambda) = arg.expr else {
            if target.is_none()
                && let Expr::MethodReference(base, name, _, _) = arg.expr
                && ctx.inexact_reference(base, name)
                && let Some(reason) = ctx.inferred_lambda_mismatch(arg.expr, &formal)
            {
                if let Some(clauses) = clauses
                    && let Ok((qualifier, _, _)) = ctx
                        .type_probe(&mut Pool::default())
                        .reference_receiver(base, name)
                    && let Ok(owner) = ctx.object(qualifier)
                {
                    clauses.formals(ctx.classes, Declaration(owner, None));
                }
                return Some(argument_inference_error(
                    &solver.vars[arg.variables.start..],
                    arg.varargs,
                    reason,
                ));
            }
            continue;
        };
        // Errors in pertinent arguments and in the shape of a lambda belong to the inner call.
        if ivar(&arg.formal).is_none() {
            if !ctx.deferred_lambda(lambda) || !ctx.compatible_lambda_shape(lambda, &formal) {
                continue;
            }
            if target.is_none() {
                if arg.variables.start != 0 && ctx.classes.compiler_level < 25 {
                    continue;
                }
                let Some(ground) = solver.dependent_lambda_target(ctx, &arg.formal) else {
                    continue;
                };
                formal = ground;
            }
        }
        let reason = ctx.inferred_lambda_mismatch(arg.expr, &formal).or_else(|| {
            if arg.variables.start == 0
                || lambda.params.is_empty()
                || !lambda.explicit_types.is_empty()
            {
                return None;
            }
            let previous = Solver::apply(&arg.formal, previous_values.as_ref()?);
            let (_, previous_params, _) = ctx.functional_signature(&previous).ok()?;
            let (_, params, _) = ctx.functional_signature(&formal).ok()?;
            (params != previous_params)
                .then(|| "(compiler.misc.incompatible.arg.types.in.lambda)".into())
        });
        if let Some(reason) = reason {
            return Some(argument_inference_error(
                &solver.vars[arg.variables.clone()],
                arg.varargs,
                reason,
            ));
        }
    }
    None
}

pub(super) enum InvocationPhase {
    BeforeDeferred,
    Selected { expanded: bool },
}

pub(super) fn nested_target_error(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    phase: InvocationPhase,
) -> Option<(String, String)> {
    if args.iter().all(|arg| {
        specificity::all_results(arg, &mut |e| {
            !poly(e) && !matches!(e, Expr::Call(_, _, _, None, _))
        })
    }) {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    solver.infer_captures = true;
    solver.trace = Some(Box::default());
    let MethodType {
        mut params, result, ..
    } = solver.method_type(method.owner, receiver, method)?;
    let own = solver.vars.len();
    match phase {
        InvocationPhase::BeforeDeferred => solver.lift_method_arguments(
            ctx,
            args,
            &params,
            0..own,
            method.flags & VARARGS != 0,
            |_, _, _| {},
        )?,
        InvocationPhase::Selected { expanded } => {
            if expanded {
                calls::expand_varargs(&mut params, args.len())?;
            }
            solver.lift_arguments(ctx, args, &params)?;
        }
    }
    solver.incorporate_declared(0..own)?;
    if solver.vars.len() == own && solver.deferred.is_empty() || solver.unchecked {
        return None;
    }
    if solver.return_compatible(&result, target).is_ok() {
        if matches!(phase, InvocationPhase::BeforeDeferred) {
            return None;
        }
        solver.reduce_deferred(ctx);
        if solver.solve().is_some() {
            return None;
        }
    }
    let clauses = solver.failure_clauses()?;
    let suffix = if ctx.classes.where_clauses {
        clauses.render(ctx.classes)
    } else {
        String::new()
    };
    Some((solver.failure_message()?, suffix))
}

pub(super) fn functional_bound_error<'e>(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    expanded: bool,
    args: impl ExactSizeIterator<Item = (Option<&'e Expr>, Option<&'e Type>)> + Clone,
) -> Option<(bool, String)> {
    let mut solver = Solver::new(ctx.classes);
    let MethodType {
        mut params, result, ..
    } = solver.method_type(method.owner, receiver, method)?;
    solver.lifted_from = Some(solver.vars.len());
    if expanded {
        calls::expand_varargs(&mut params, args.len())?;
    }
    if args.len() != params.len() {
        return None;
    }
    let bare_branch = args
        .clone()
        .zip(&params)
        .any(|((arg, _), param)| ivar(param).is_some() && arg.is_some_and(functional_branch));
    let mut arguments = Vec::with_capacity(params.len());
    let mut lambda_targets = Vec::new();
    for (index, ((arg, actual), mut param)) in args.zip(params).enumerate() {
        let arg = arg?;
        if !poly(arg)
            && let Some(actual) = actual
            && proper(&param)
            && !ctx.convertible(actual, &param, true).ok()?
        {
            return None;
        }
        if ctx.classes.compiler_level >= 23
            && matches!(
                arg,
                Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
            )
            && let Some(variable) = ivar(&param).map(|i| &solver.vars[i])
            && variable.declared_upper_count > 1
        {
            let bounds = &variable.upper[..variable.declared_upper_count];
            if let Some(reason) = ctx.invalid_functional_component(bounds).ok()? {
                return Some((
                    true,
                    argument_inference_error(
                        &solver.vars,
                        expanded && index + 1 >= method.params.len(),
                        reason,
                    ),
                ));
            }
        }
        let deferred = match arg {
            _ if bare_branch && ivar(&param).is_some() && functional_result(arg) => true,
            Expr::Lambda(lambda) => {
                if let Ok((_, inputs, _)) = ctx.functional_signature(&param) {
                    if lambda.params.len() != inputs.len()
                        || !ctx.compatible_lambda_shape(lambda, &param)
                    {
                        return None;
                    }
                    if !lambda.explicit_types.is_empty()
                        && inputs.iter().all(proper)
                        && let Some(ground) = generics::explicit_lambda_parameterization(
                            ctx,
                            &param,
                            &lambda.explicit_types,
                        )
                        && !ctx.convertible(&ground, &param, true).ok()?
                    {
                        // Infer the return type before checking the ground target against the wildcard formal.
                        lambda_targets.push((index, ground.clone(), param));
                        param = ground;
                    }
                }
                ivar(&param).is_some()
                    || ctx.deferred_lambda(lambda)
                    || lambda_functional_result(arg)
            }
            Expr::MethodReference(base, name, _, _) => {
                if !ctx.potentially_compatible(base, name, &param) {
                    return None;
                }
                let deferred = ctx.inexact_reference(base, name);
                if !deferred {
                    let mut alone = solver.clone();
                    if alone.argument(ctx, arg, &param).is_some() {
                        let grounded = Solver::apply(&param, &alone.solve()?);
                        if !ctx.accepts_target(arg, &grounded) {
                            return None;
                        }
                    }
                }
                deferred
            }
            _ if has_branch_lambda(arg) => true,
            _ => false,
        };
        arguments.push((index, arg, param, deferred));
    }
    // Incorporate standalone arguments before checking the results of a poly expression.
    arguments.sort_by_key(|(_, arg, param, _)| {
        (!bare_branch || ivar(param).is_none()) && ctx.pertinent_reference_branch(arg)
    });
    let bounds_error = |target: Option<&Type>| {
        let mut ordered = solver.clone();
        let mut solver = solver.clone();
        for phase in [false, true] {
            if phase && let Some(target) = target {
                if solver.return_compatible(&result, target).is_err() {
                    return Some((true, solver.failure_message()?));
                }
            }
            for (index, arg, param, _) in
                arguments.iter().filter(|(_, _, _, later)| *later == phase)
            {
                if phase
                    && lambda_functional_result(arg)
                    && let Expr::Lambda(lambda) = arg
                    && let Ok((_, inputs, result)) = ctx.functional_signature(param)
                    && (ivar(&result).is_some()
                        || (!proper(&result) && ctx.functional_signature(&result).is_err()))
                {
                    if target.is_none()
                        && method.inference_target.is_some()
                        && ivar(&result).is_some_and(|var| !solver.determined()[var])
                    {
                        return None;
                    }
                    let mut attempt = solver.clone();
                    for (ty, input) in lambda.explicit_types.iter().zip(&inputs) {
                        attempt.equal(ty, input).ok()?;
                    }
                    let ground = Solver::apply(param, &attempt.solve()?);
                    if let Some(reason) = ctx.inferred_lambda_mismatch(arg, &ground) {
                        let vararg =
                            method.flags & VARARGS != 0 && index + 1 >= method.params.len();
                        return Some((
                            ivar(&result).is_some() || ctx.deferred_lambda(lambda),
                            argument_inference_error(&solver.vars, vararg, reason),
                        ));
                    }
                }
                if phase
                    && bare_branch
                    && let Some(variable) = ivar(param)
                    && functional_result(arg)
                {
                    if target.is_none()
                        && method.inference_target.is_some()
                        && !solver.determined()[variable]
                    {
                        return None;
                    }
                    let formal = solver.resolve_function_inputs(ctx, param, false)?;
                    if let Some(reason) = ctx.functional_branch_mismatch(arg, &formal) {
                        let vararg =
                            method.flags & VARARGS != 0 && index + 1 >= method.params.len();
                        return Some((
                            true,
                            argument_inference_error(&solver.vars, vararg, reason),
                        ));
                    }
                    continue;
                }
                if phase && has_branch_lambda(arg) {
                    let formal = solver.resolve_function_inputs(ctx, param, false)?;
                    if solver.branch_operands(ctx, arg, &formal).is_none() {
                        let reason = ctx.functional_branch_mismatch(arg, &solver.named(&formal))?;
                        let vararg =
                            method.flags & VARARGS != 0 && index + 1 >= method.params.len();
                        return Some((
                            true,
                            argument_inference_error(&solver.vars, vararg, reason),
                        ));
                    }
                    continue;
                }
                if phase
                    && implicit_lambda(arg)
                    && let Some(ground) = solver.dependent_lambda_target(ctx, param)
                    && let Some(reason) = ctx.inferred_lambda_mismatch(arg, &ground)
                {
                    let vararg = method.flags & VARARGS != 0 && index + 1 >= method.params.len();
                    return Some((true, argument_inference_error(&solver.vars, vararg, reason)));
                }
                if solver.pertinent_argument(ctx, arg, param).is_none() {
                    if phase
                        && ivar(param).is_some()
                        && matches!(arg, Expr::Lambda(_))
                        && (target.is_some() || method.inference_target.is_none())
                        && let Some(values) = solver.solve()
                        && let Some(reason) =
                            ctx.inferred_lambda_mismatch(arg, &Solver::apply(param, &values))
                    {
                        let vararg =
                            method.flags & VARARGS != 0 && index + 1 >= method.params.len();
                        return Some((
                            true,
                            argument_inference_error(&solver.vars, vararg, reason),
                        ));
                    }
                    let reason = solver.failure_message()?;
                    let lifted = solver.vars.len() > ordered.vars.len();
                    let target = target.filter(|_| phase);
                    if !lifted && let Some(target) = target {
                        ordered.return_compatible(&result, target).ok()?;
                    }
                    // javac incorporates bounds together in argument source order.
                    for (_, arg, param, _) in
                        arguments.iter().filter(|(_, _, _, later)| phase || !*later)
                    {
                        let _ = ordered.pertinent_argument(ctx, arg, param);
                    }
                    if lifted && let Some(target) = target {
                        let _ = ordered.return_compatible(&result, target);
                    }
                    return Some((phase, ordered.failure_message().unwrap_or(reason)));
                }
            }
        }
        if !lambda_targets.is_empty() {
            let values = solver.solve()?;
            for (index, ground, param) in &lambda_targets {
                let ground = Solver::apply(ground, &values);
                let ground = ctx.ground_target(&ground).ok()?;
                super::check_type(&ground, ctx.classes).ok()?;
                let param = Solver::apply(param, &values);
                if let Some(reason) = ctx.conversion_reason(&ground, &param).ok()? {
                    let vararg = method.flags & VARARGS != 0 && index + 1 >= method.params.len();
                    return Some((true, argument_inference_error(&solver.vars, vararg, reason)));
                }
            }
        }
        None
    };
    // Report conflicts independent of the invocation target using the arguments' own bounds.
    bounds_error(None).or_else(|| bounds_error(Some(method.inference_target.as_ref()?)))
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum InferenceSite<'a> {
    Method(&'a str),
    ConstructorReference(&'a str),
    Diamond,
}

pub(super) enum ApplicabilityError {
    Reason(String),
    Argument {
        index: usize,
        formal: Type,
        variables: String,
        varargs: bool,
        proper: bool,
    },
}

/// javac's incorporation error when `method` is not applicable to arguments of types
/// `actual` by loose invocation, or by variable arity invocation if it has variable arity
/// (JLS 18.5.1).
pub(super) fn applicability_error(
    ctx: &Context<'_, '_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[(&Type, Option<&Expr>)],
    site: InferenceSite<'_>,
) -> Option<ApplicabilityError> {
    let mut solver = Solver::new(ctx.classes);
    let enclosing = match receiver {
        Some(Type::Member(outer, _)) => Some(outer.as_ref()),
        _ => None,
    };
    let (sig, variables) = match site {
        InferenceSite::Method(names) => {
            (solver.method_type(owner, receiver, method)?, names.into())
        }
        InferenceSite::ConstructorReference(names) => (
            solver.constructor_type(owner, Some(method), None)?,
            names.into(),
        ),
        InferenceSite::Diamond => {
            let sig = solver.constructor_type(owner, Some(method), enclosing)?;
            (sig, std::borrow::Cow::Owned(variable_names(&solver.vars)))
        }
    };
    solver.lifted_from = Some(solver.vars.len());
    let mut params = sig.params;
    let arity_error = || {
        (site == InferenceSite::Diamond).then(|| {
            ApplicabilityError::Reason(format!(
                "(compiler.misc.infer.arg.length.mismatch: {variables})"
            ))
        })
    };
    let hidden = generics::hidden_parameters(owner, method);
    let actual = match actual.len().checked_sub(params.len()) {
        Some(0) => actual,
        Some(n) if n == hidden => &actual[hidden..],
        _ if method.flags & VARARGS == 0 => return arity_error(),
        _ => actual,
    };
    let fixed = params.len().saturating_sub(1);
    if method.flags & VARARGS != 0 {
        let Some(Type::Array(component)) = params.pop() else {
            return None;
        };
        if actual.len() < params.len() {
            return arity_error();
        }
        params.resize(actual.len(), *component);
    }
    if actual.len() != params.len() {
        return arity_error();
    }
    if site != InferenceSite::Diamond
        && actual
            .iter()
            .zip(&params)
            .any(|((a, _), p)| proper(p) && solver.clone().argument_compatible(a, p).is_err())
    {
        return None;
    }
    let fresh = solver.clone();
    let mut failed = false;
    for (i, (&(a, expr), p)) in actual.iter().zip(&params).enumerate() {
        // A poly invocation supplies a parameterized lower bound before the inner variables are
        // resolved.
        let lower = expr
            .filter(|expr| {
                matches!(expr, Expr::Call(_, _, _, None, _))
                    && ctx.standalone_call(expr).ok() == Some(false)
            })
            .and_then(|expr| {
                let mut attempt = solver.clone();
                let result = attempt.lift_call(ctx, expr)?;
                // javac captures a wildcard-parameterized instantiation of a returned
                // variable first (JLS 18.5.2.1); the actual type has that capture.
                let captured = ivar(&result).is_some_and(|i| {
                    let var = &attempt.vars[i];
                    var.eq
                        .iter()
                        .chain(&var.lower)
                        .any(|t| t.direct_wildcard().is_some())
                });
                if (ivar(p).is_some() || captured) && (ivar(&result).is_some() || proper(&result)) {
                    return None;
                }
                solver = attempt;
                Some(result)
            });
        if solver
            .argument_compatible(lower.as_ref().unwrap_or(a), p)
            .is_err()
        {
            if solver.failure.is_none() {
                if site == InferenceSite::Diamond {
                    return Some(ApplicabilityError::Argument {
                        index: i,
                        formal: solver.named(p),
                        variables: variables.into_owned(),
                        varargs: method.flags & VARARGS != 0 && i >= fixed,
                        proper: proper(p),
                    });
                }
                let formal = solver.show(p);
                // javac's `generateReturnConstraints` rejects a nested call whose result
                // class cannot convert, naming the variables it reaches.
                if let Some(result) = &lower
                    && let (Some(from), Some(to)) = (result.class_name(), p.class_name())
                    && !ctx.classes.is_subtype(&from, &to).unwrap_or(true)
                {
                    let names = solver.reached_names(result);
                    let result = solver.show(result);
                    return Some(ApplicabilityError::Reason(format!(
                        "(compiler.misc.infer.no.conforming.assignment.exists: {variables}, (compiler.misc.infer.no.conforming.instance.exists: {names}, {result}, {formal}))"
                    )));
                }
                let actual = solver.show(match a {
                    Type::Capture(c) => &c.upper,
                    ty => ty,
                });
                return Some(ApplicabilityError::Reason(format!(
                    "(compiler.misc.infer.no.conforming.assignment.exists: {variables}, (compiler.misc.inconvertible.types: {actual}, {formal}))"
                )));
            }
            failed = true;
        }
    }
    if failed {
        if site != InferenceSite::Diamond
            && let Some(reason) = fresh.declared_bound_error(&params, actual)
        {
            return Some(ApplicabilityError::Reason(reason));
        }
        solver
            .captured_bound_error()
            .or_else(|| solver.failure_message())
            .map(ApplicabilityError::Reason)
    } else {
        None
    }
}

impl Solver<'_, '_, '_> {
    /// javac incorporates the argument bounds of a sole variable `T extends C<T>` or
    /// `T extends C<? super T>` only after all of them: the declared bound derives a bound
    /// from each lower bound, newest first, before the first lower bound is checked against
    /// them.
    fn declared_bound_error(
        &self,
        params: &[Type],
        actual: &[(&Type, Option<&Expr>)],
    ) -> Option<String> {
        let [var] = &self.vars[..] else {
            return None;
        };
        let [declared] = &var.upper[..] else {
            return None;
        };
        if var.declared_upper_count != 1 {
            return None;
        }
        let Type::Parameterized(class, args) = declared else {
            return None;
        };
        let eq = match &args[..] {
            [t] if ivar(t) == Some(0) => true,
            [Type::Super(t)] if ivar(t) == Some(0) => false,
            _ => return None,
        };
        let mut lowers: Vec<Type> = vec![];
        for (&(a, _), p) in actual.iter().zip(params) {
            if ivar(p) != Some(0) || !proper(a) || *a == Type::Null {
                return None;
            }
            let lower = boxed(a).unwrap_or_else(|| a.clone());
            if !lowers.contains(&lower) {
                lowers.push(lower);
            }
        }
        let mut derived: Vec<Type> = vec![];
        for lower in lowers.iter().rev() {
            let Ok(Some(Type::Parameterized(_, args))) =
                generics::as_super(self.classes, lower, class)
            else {
                return None;
            };
            let [t] = &args[..] else {
                return None;
            };
            if wildcard(t) {
                return None;
            }
            if !derived.contains(t) {
                derived.insert(0, t.clone());
            }
        }
        let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
        // The declared bound's check goes on to the equality bounds it derived.
        if eq
            && derived.iter().any(|bound| {
                !matches!(generics::as_super(self.classes, bound, class), Ok(Some(_)))
            })
        {
            let derived = printer.print_types(&derived).to_string();
            return Some(format!(
                "(compiler.misc.incompatible.bounds: {}, (compiler.misc.eq.bounds: {derived}), (compiler.misc.upper.bounds: {}))",
                var.name,
                printer.print(&self.named(declared))
            ));
        }
        let conflict = lowers.iter().any(|lower| {
            derived
                .iter()
                .any(|bound| self.clone().subtype(lower, bound).is_err())
        });
        if !conflict {
            return None;
        }
        let lower_list: Vec<Type> = lowers.iter().rev().cloned().collect();
        let (kind, first) = if eq {
            ("eq", derived)
        } else {
            let mut upper = derived;
            upper.push(self.named(declared));
            ("upper", upper)
        };
        let first = printer.print_types(&first).to_string();
        Some(format!(
            "(compiler.misc.incompatible.bounds: {}, (compiler.misc.{kind}.bounds: {first}), (compiler.misc.lower.bounds: {}))",
            var.name,
            printer.print_types(&lower_list)
        ))
    }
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
    invocation(classes, owner, receiver, method, actual, context, false)
}

/// `from_arguments` for a call that is an argument of an enclosing invocation.
pub(super) fn from_arguments_in(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[Type],
    context: CallContext,
    argument: bool,
) -> Option<generics::InferredCall> {
    invocation(classes, owner, receiver, method, actual, context, argument)
}

/// javac's `isBooleanOrNumeric` types a conditional as standalone when both operands are boolean,
/// numeric or `null` (JLS 15.25).
pub(super) fn standalone_conditional(ctx: &Context<'_, '_>, yes: &Expr, no: &Expr) -> bool {
    let operand = |e: &Expr| {
        match e {
            Expr::Null => return true,
            Expr::Conditional(_, yes, no, _) => return standalone_conditional(ctx, yes, no),
            Expr::ReferenceCast(ty, ..) => {
                return ty.numeric()
                    || *ty == Type::Boolean
                    || conversions::wrapper_primitive(ty).is_some();
            }
            _ => {}
        }
        if poly(e) || ctx.method_variable_result(e) {
            return false;
        }
        ctx.evidence(e).is_some_and(|t| {
            let t = conversions::wrapper_primitive(&t).unwrap_or(t);
            t.numeric() || t == Type::Boolean
        })
    };
    operand(yes) && operand(no)
}

pub(super) fn has_implicit_call_result(arg: &Expr) -> bool {
    !specificity::all_results(arg, &mut |result| {
        !matches!(result, Expr::Call(_, _, _, None, _))
    })
}

fn explicit_lambda(arg: &Expr) -> bool {
    matches!(arg, Expr::Lambda(lambda) if !lambda.explicit_types.is_empty())
}

fn implicit_lambda(arg: &Expr) -> bool {
    matches!(arg, Expr::Lambda(lambda) if !lambda.params.is_empty() && lambda.explicit_types.is_empty())
}

/// Whether an argument is pertinent to applicability (JLS 15.12.2.2): its failure makes
/// the method inapplicable instead of being reported in the body.
fn pertinent(ctx: &Context<'_, '_>, arg: &Expr, formal: &Type) -> bool {
    match arg {
        Expr::Lambda(_) | Expr::MethodReference(..) if ivar(formal).is_some() => false,
        _ => pertinent_result(ctx, arg),
    }
}

pub(super) fn pertinent_result(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    match arg {
        Expr::Lambda(lambda) => !ctx.deferred_lambda(lambda),
        Expr::MethodReference(base, name, _, _) => ctx.exact_reference(base, name),
        Expr::Conditional(..) | Expr::Switch(_) => {
            specificity::all_results(arg, &mut |part| match part {
                Expr::Conditional(..) | Expr::Switch(_) => true,
                _ => pertinent_result(ctx, part),
            })
        }
        _ => true,
    }
}

pub(super) fn poly(arg: &Expr) -> bool {
    matches!(
        arg,
        Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
    )
}

impl<'e> Solver<'_, '_, 'e> {
    fn proper_callback_inputs(&self, ctx: &Context<'_, '_>, formal: &Type) -> bool {
        ctx.functional_signature(formal)
            .is_ok_and(|(_, inputs, _)| inputs.iter().all(|p| proper(&self.instantiate(p))))
    }

    fn deferred_callback_branch(&self, ctx: &Context<'_, '_>, arg: &Expr, formal: &Type) -> bool {
        functional_branch(arg)
            && ctx.deferred_result(arg)
            && self.proper_callback_inputs(ctx, formal)
    }

    /// Resolves the given variables (JLS 18.5.2.2 input variables) and records
    /// their instantiations as equality bounds.
    fn resolve_some(&mut self, wanted: &[usize], through_fixed: bool) -> Option<()> {
        let mut set = wanted.to_vec();
        let mut i = 0;
        while i < set.len() {
            let variable = set[i];
            i += 1;
            if !through_fixed && self.vars[variable].eq.iter().any(proper) {
                continue;
            }
            for d in self.depends(variable) {
                if !set.contains(&d) {
                    set.push(d);
                }
            }
        }
        // A dependency with a proper equality bound resolves to it, and the variables
        // that mention it need that instantiation.
        if set.iter().all(|&a| self.vars[a].eq.iter().any(proper)) {
            return Some(());
        }
        self.solve_set(set, false)?;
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

    fn dependent_lambda_target(&mut self, ctx: &Context<'_, '_>, formal: &Type) -> Option<Type> {
        let (_, inputs, result) = ctx.functional_signature(formal).ok()?;
        if proper(&self.instantiate(&result)) {
            let inputs = input_variables(&inputs);
            let mut dependent = false;
            visit(&result, &mut |i| dependent |= inputs.contains(&i));
            if !dependent {
                return None;
            }
        }
        let ground = self.resolve_function_inputs(ctx, formal, true)?;
        proper(&ground).then_some(ground)
    }

    fn resolve_function_inputs(
        &mut self,
        ctx: &Context<'_, '_>,
        formal: &Type,
        through_fixed: bool,
    ) -> Option<Type> {
        if let Some(variable) = ivar(formal) {
            self.resolve_some(&[variable], false)?;
        } else if let Ok((_, inputs, _)) = ctx.functional_signature(formal) {
            self.resolve_some(&input_variables(&inputs), through_fixed)?;
        }
        Some(self.instantiate(formal))
    }

    /// ‹e → R› for each result expression e of a lambda body, in its scope (JLS 18.2.1).
    fn lambda_results(
        &mut self,
        ctx: &Context<'_, '_>,
        lambda: &'e Lambda,
        params: &[Type],
        sam: &Method,
        result: &Type,
    ) -> Option<()> {
        let mut pool = Pool::default();
        let mut probe = ctx.type_probe(&mut pool);
        for (name, input) in lambda.params.iter().zip(params) {
            probe.declare(name, input).ok()?;
        }
        let (results, scopes) = match &lambda.body {
            LambdaBody::Value(body) => {
                let scopes = BranchScopes::arms();
                scopes.record(&probe, &body.expr);
                (vec![&body.expr], scopes)
            }
            LambdaBody::Block(statements) => {
                let mut out = vec![];
                specificity::return_expressions(statements, &mut out);
                let scopes = ctx.return_scopes(statements, params, lambda, sam)?;
                (out, scopes)
            }
        };
        // Functional expressions within the results join the deferred nodes, in their scope.
        for e in results {
            if ctx.diamond_allocation(e).is_some() {
                // As on the old path: a diamond that cannot be lifted, such as an anonymous
                // class with class-dependent constructor bounds, has its standalone type.
                let returned = scopes.with_scope(&probe, e, |p| ReturnedDiamond::from_expr(p, e));
                let lifted = match returned {
                    Some(diamond) => match diamond.lift(self)? {
                        Some(lifted) => lifted,
                        None => continue,
                    },
                    None => {
                        match scopes.with_scope(&probe, e, |p| self.lift_returned_diamond(p, e)) {
                            Some(lifted) => lifted,
                            None => scopes.with_scope(&probe, e, |p| p.evidence(e))?,
                        }
                    }
                };
                self.compatible(&lifted, result).ok()?;
                continue;
            }
            let mut attempt = self.clone();
            if attempt.scoped_operand(&probe, e, result, &scopes).is_some() {
                *self = attempt;
            } else if let Expr::Call(receiver, name, args, _, _) = e
                && scopes
                    .with_scope(&probe, e, |p| {
                        invoked_methods(p, receiver.as_deref(), name, args)
                            .map(|(_, methods)| methods.is_empty())
                    })
                    .unwrap_or(false)
            {
                // No method to invoke: the result is erroneous.
            } else if poly(e) || scopes.with_scope(&probe, e, |p| p.evidence(e)).is_some() {
                // Keep the bound error for the diagnostic.
                if self.failure.is_none() {
                    *self = attempt;
                }
                return None;
            }
            // An erroneous result is reported where the body is attributed; like javac, it
            // is compatible with any target.
        }
        Some(())
    }

    /// Reduces ‹arg → F› for a lambda expression or method reference (JLS 18.2.1).
    fn functional(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        if self.ill_formed_target(ctx, f) {
            return None;
        }
        let resolved;
        let f = if let Some(index) = ivar(f) {
            resolved = self.clone().solve_set(vec![index], false)?;
            resolved[index].as_ref()?
        } else {
            f
        };
        self.functional_value(ctx, arg, f)?;
        self.functional_throws(ctx, arg, f);
        Some(())
    }

    /// javac's descriptor lookup checks the target with the inference variables as their
    /// declared type variables, before inference.
    fn ill_formed_target(&self, ctx: &Context<'_, '_>, f: &Type) -> bool {
        let Type::Parameterized(_, args) = f else {
            return false;
        };
        if !args.iter().any(|a| ivar(a).is_some()) || !generics::plain_arguments(args) {
            return false;
        }
        let mut grounded = true;
        let declared = crate::syntax::map_variable_bounds(f, &mut |name, _| {
            let var = &self.vars[name.strip_prefix(INFERENCE)?.parse::<usize>().ok()?];
            let bounds = &var.upper.list[..var.declared_upper_count.min(var.upper.list.len())];
            grounded &= bounds.iter().all(proper);
            let bound = match bounds {
                [] => Type::Object("java/lang/Object".into()),
                [single] => single.clone(),
                many => Type::Intersection(many.to_vec()),
            };
            Some(Type::Variable(var.name.clone(), bound.into()))
        });
        grounded && check_type(&declared, ctx.classes).is_err()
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
            let Some(mut values) = self
                .clone()
                .solve_set((0..self.vars.len()).collect(), false)
            else {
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

    fn explicit_inputs(&mut self, ctx: &Context<'_, '_>, arg: &Expr, f: &Type) -> Option<()> {
        let Expr::Lambda(lambda) = arg else {
            return None;
        };
        let (_, params, _) = ctx.functional_signature(f).ok()?;
        if lambda.params.len() != params.len() {
            return None;
        }
        for (declared, param) in lambda.explicit_types.iter().zip(&params) {
            self.equal(declared, param).ok()?;
        }
        Some(())
    }

    fn functional_value(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        // The ground target of an explicitly typed lambda comes from its parameter types
        // (JLS 15.27.3, 18.5.3).
        let ground = match arg {
            Expr::Lambda(lambda) if !lambda.explicit_types.is_empty() && wildcarded(f) => {
                generics::explicit_lambda_parameterization(ctx, f, &lambda.explicit_types)
            }
            _ => None,
        };
        // JLS 18.2.1: ‹T' <: T› for the ground target type T'.
        if let Some(ground) = &ground
            && !proper(f)
        {
            self.subtype(ground, f).ok()?;
        }
        let f = ground.as_ref().unwrap_or(f);
        let (sam, params, result) = ctx.functional_signature(f).ok()?;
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
        let inputs = input_variables(&params);
        // An exact method reference constrains the function type's parameters by
        // its own declared parameter types.
        let mut exact = false;
        if !inputs.is_empty()
            && let Expr::MethodReference(base, name, _, _) = arg
            && let Some(declared) = ctx.reference_inputs(base, name, params.len())
            && declared.len() == params.len()
        {
            let known = |d: &Type| proper(d) && !d.signature().contains("T#");
            exact = declared.iter().all(known) && ctx.exact_reference(base, name);
            // JLS 18.2.1: an inexact reference gives no constraints on the parameters.
            for (p, d) in params.iter().zip(&declared).filter(|_| exact) {
                if known(d) {
                    let mut attempt = self.clone();
                    let constraint = if exact
                        && ivar(p).is_some()
                        && let Some(wrapper) = boxed(d)
                    {
                        attempt.subtype(p, &wrapper)
                    } else {
                        attempt.compatible(p, d)
                    };
                    if constraint.is_ok() {
                        *self = attempt;
                    } else if exact {
                        *self = attempt;
                        return None;
                    }
                }
            }
        }
        // An exact method reference has no input variables (JLS 18.5.2.2): they
        // are resolved only to look the method up.
        let mut lookup = self.clone();
        let resolved = if exact { &mut lookup } else { &mut *self };
        resolved.resolve_some(&inputs, implicit_lambda(arg))?;
        let params: Vec<Type> = params.iter().map(|p| resolved.instantiate(p)).collect();
        if params.iter().any(|p| !proper(p)) {
            return None;
        }
        if result == Type::Void || proper(&result) {
            return Some(());
        }
        let outputs = match arg {
            Expr::Lambda(lambda) if self.jls => {
                return self.lambda_results(ctx, lambda, &params, sam, &result);
            }
            Expr::Lambda(lambda) => {
                let single = match &lambda.body {
                    LambdaBody::Value(body) => Some(&body.expr),
                    LambdaBody::Block(statements) => match statements.as_slice() {
                        [only] => {
                            let mut out = vec![];
                            specificity::return_expressions(std::slice::from_ref(only), &mut out);
                            match (&only.kind, out.as_slice()) {
                                (Stmt::Return { .. }, [value]) => Some(*value),
                                _ => None,
                            }
                        }
                        _ => None,
                    },
                };
                if let Some(body) = single
                    && (poly(body) || matches!(body, Expr::Call(_, _, _, None, _)))
                {
                    let mut pool = Pool::default();
                    let mut probe = ctx.type_probe(&mut pool);
                    for (name, input) in lambda.params.iter().zip(&params) {
                        probe.declare(name, input).ok()?;
                    }
                    if poly(body) {
                        return self.functional(&probe, body, &result);
                    }
                    // A generic call returned by the body is lifted against the
                    // function type's result (JLS 18.2.1).
                    if !probe.standalone_call(body).ok()? {
                        let mut attempt = self.clone();
                        let pending = attempt.deferred.len();
                        if attempt.argument(&probe, body, &result).is_some() {
                            // The call's own functional arguments see the lambda's
                            // parameters, so they are reduced here.
                            let mut outer: Vec<_> = attempt.deferred.drain(..pending).collect();
                            let reduced = attempt.reduce_deferred(&probe);
                            outer.append(&mut attempt.deferred);
                            attempt.deferred = outer;
                            if reduced.is_some() {
                                *self = attempt;
                                return Some(());
                            }
                        }
                    }
                }
                match ctx.lambda_returns(lambda, &params, sam, probes::ReturnMode::Inference) {
                    Some(returns) => {
                        let mut types = returns.types;
                        for diamond in returns.diamonds {
                            types.extend(diamond.lift(self)?);
                        }
                        types
                    }
                    None => {
                        // Standalone returns may fix the target needed by another result expression.
                        if matches!(lambda.body, LambdaBody::Block(_))
                            && let Some(values) = ctx.lambda_returns(
                                lambda,
                                &params,
                                sam,
                                probes::ReturnMode::Standalone,
                            )
                            && !values.types.is_empty()
                        {
                            let mut attempt = self.clone();
                            if values
                                .types
                                .iter()
                                .all(|value| attempt.compatible(value, &result).is_ok())
                            {
                                let target = attempt.instantiate(f);
                                if proper(&target) && ctx.accepts_target(arg, &target) {
                                    *self = attempt;
                                    return Some(());
                                }
                            }
                        }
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
            Expr::MethodReference(base, name, _, types) => {
                let mut pool = Pool::default();
                let mut probe = ctx.type_probe(&mut pool);
                let (owner, qualified, super_target) = probe.reference_receiver(base, name).ok()?;
                let explicit = types.as_deref().and_then(InvocationTypes::explicit);
                let (call, _) = ctx
                    .referenced_method(
                        base,
                        &owner,
                        name,
                        explicit,
                        &params,
                        qualified,
                        super_target,
                        false,
                    )
                    .ok()?;
                if call.result == Type::Void {
                    return None;
                }
                let mut output = call.result.clone();
                if name == "<init>"
                    && matches!(owner, Type::Object(_))
                    && call.owner.signature.is_some()
                    && let Some((attempt, constructor)) =
                        self.reference_constructor(call.owner, call.method, &params)
                {
                    // The constructor's parameters bound the inferred class arguments, as for a diamond.
                    *self = attempt;
                    output = constructor.result;
                } else if name == "<init>"
                    && matches!(owner, Type::Object(_))
                    && let Some((fs, _)) = call.owner.signature.as_deref().and_then(formals)
                {
                    let fresh = self.fresh(
                        &fs,
                        &Bindings::default(),
                        call.owner.erroneous_formals(None),
                        &generics::ScopedBounds::default(),
                    )?;
                    output = Type::Parameterized(
                        call.owner.name.clone(),
                        fs.iter().map(|(n, _)| fresh[n].clone()).collect(),
                    );
                } else if call.generic() && explicit.is_none() {
                    let mut attempt = self.clone();
                    if let Some(method) = attempt.method_type(call.owner, Some(&owner), &call) {
                        *self = attempt;
                        if name != "<init>" {
                            output = method.result;
                        }
                        // The parameters of the function type are the invocation's arguments,
                        // captured, by fixed arity first, then by variable arity.
                        let site = std::ptr::from_ref(&**base) as usize;
                        let params: Vec<Type> = params
                            .iter()
                            .enumerate()
                            .map(|(i, p)| {
                                generics::capture_at(ctx.classes, p.clone(), site + 1 + i)
                            })
                            .collect();
                        let fixed = (method.params.len() == params.len())
                            .then(|| {
                                let mut fixed = self.clone();
                                params
                                    .iter()
                                    .zip(&method.params)
                                    .all(|(a, p)| fixed.compatible(a, p).is_ok())
                                    .then_some(fixed)
                            })
                            .flatten();
                        if let Some(fixed) = fixed {
                            *self = fixed;
                        } else if call.flags & VARARGS != 0 {
                            let mut expanded = method.params.clone();
                            calls::expand_varargs(&mut expanded, params.len())?;
                            for (a, p) in params.iter().zip(&expanded) {
                                self.compatible(a, p).ok()?;
                            }
                        } else if method.params.len() == params.len() {
                            return None;
                        }
                    }
                }
                vec![output]
            }
            Expr::ArrayConstructor(array, _, ..) => vec![array.clone()],
            _ => return None,
        };
        let mut compatible = true;
        for output in outputs {
            // A lambda's result expression and a method reference's return type are captured
            // (JLS 18.2.1).
            let output = if wildcarded(&output) && proper(&output) {
                match arg {
                    Expr::Lambda(_) => generics::capture_conversion(ctx.classes, output, arg),
                    Expr::MethodReference(base, ..) => {
                        generics::capture_at(ctx.classes, output, reference_result_site(base))
                    }
                    _ => output,
                }
            } else {
                output
            };
            if output != Type::Null {
                compatible &= self.compatible(&output, &result).is_ok();
            }
        }
        compatible.then_some(())
    }
}

/// Retains constructor constraints until all arguments of the enclosing call are available.
#[derive(Clone)]
pub(super) struct ReturnedDiamond {
    owner: String,
    enclosing: Option<Type>,
    constructor: Option<DiamondConstructor>,
    arguments: Vec<Type>,
}

impl ReturnedDiamond {
    pub(super) fn from_expr(ctx: &Context<'_, '_>, expr: &Expr) -> Option<Self> {
        let DiamondAllocation {
            owner,
            inputs: args,
            enclosing,
            anonymous,
        } = ctx.diamond_allocation(expr)?;
        if anonymous
            && matches!(expr, Expr::MemberNew(..))
            && !enclosing.as_ref().is_some_and(Type::denotable)
        {
            return None;
        }
        let mut arguments = Vec::with_capacity(args.values.len());
        for arg in &args.values {
            if !ctx.standalone_return(arg).ok()? {
                return None;
            }
            let ty = ctx.evidence(arg)?;
            arguments.push(generics::capture_conversion(ctx.classes, ty, arg));
        }
        let candidates = diamond_constructors(owner, args.values.len()).unwrap_or_default();
        let constructor =
            lifted_constructor(ctx, owner, enclosing.as_ref(), args, anonymous, &candidates)?;
        if anonymous
            && let Some(signature) = constructor
                .as_ref()
                .and_then(|c| owner.methods[c.index].binary_signature.as_deref())
            && signature.starts_with('<')
            && crate::signature::declaration_parameters(signature).is_none()
        {
            // The anonymous class's super call checks class-dependent constructor bounds.
            return None;
        }
        Some(Self {
            owner: owner.name.clone(),
            constructor,
            enclosing,
            arguments,
        })
    }

    /// The lifted result, or `None` inside when the arguments alone reject the constructor: javac
    /// gives that diamond an erroneous type, which bounds nothing.
    fn lift(self, solver: &mut Solver<'_, '_, '_>) -> Option<Option<Type>> {
        let owner = solver.classes.get(&self.owner).ok()?;
        let first = solver.vars.len();
        let mut signature = solver.constructor_type(
            owner,
            self.constructor.as_ref().map(|c| &owner.methods[c.index]),
            self.enclosing.as_ref(),
        )?;
        for variable in &mut solver.vars[first..] {
            variable.diamond_parameter = true;
        }
        if self.constructor.is_some_and(|c| c.varargs) {
            calls::expand_varargs(&mut signature.params, self.arguments.len())?;
            signature.params.truncate(self.arguments.len());
        }
        if self.arguments.len() != signature.params.len() {
            return Some(None);
        }
        let unchecked = std::mem::take(&mut solver.unchecked);
        let compatible =
            self.arguments
                .iter()
                .zip(&signature.params)
                .try_for_each(|(arg, param)| {
                    let arg = solver.lift(arg)?;
                    solver.argument_compatible(&arg, param).ok()
                });
        let raw = std::mem::replace(&mut solver.unchecked, unchecked);
        if compatible.is_none() {
            return Some(None);
        }
        if raw {
            return Some(Some(signature.result.erased()));
        }
        Some(Some(qualify_diamond(
            self.enclosing.as_ref(),
            signature.result,
        )))
    }
}

impl<'e> Solver<'_, '_, 'e> {
    /// Reduces ‹arg → F› for any argument expression.
    fn argument(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        self.lifted_argument(ctx, arg, f).map(drop)
    }

    fn pertinent_argument(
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

    fn branch_operands(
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
    fn lifted_argument(
        &mut self,
        ctx: &Context<'_, '_>,
        arg: &'e Expr,
        f: &Type,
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
            && !self.node_variables(ctx, arg, f, true).is_empty()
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
            if proper(&target) {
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
            if let Some(result) = attempt.lift_call(ctx, arg) {
                *self = attempt;
                self.return_compatible(&result, f).ok()?;
                return Some(Some(result));
            }
        }
        if let Expr::Conditional(_, yes, no, _) = arg
            && !standalone_conditional(ctx, yes, no)
        {
            // A reference conditional pushes its target to both operands (JLS 18.2.1).
            let mut attempt = self.clone();
            let scopes = BranchScopes::collect(ctx, arg)?;
            if attempt.scoped_operand(ctx, yes, f, &scopes).is_some()
                && attempt.scoped_operand(ctx, no, f, &scopes).is_some()
            {
                *self = attempt;
                return Some(None);
            }
            if self.applicability_only {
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
                    .all(|r| attempt.scoped_operand(ctx, r, f, &scopes).is_some())
                {
                    *self = attempt;
                    return Some(None);
                }
                if self.applicability_only {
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
                if attempt.unchecked && !allocation.anonymous {
                    let erased = result.erased();
                    self.compatible(&erased, f).ok()?;
                    return Some(Some(erased));
                }
                attempt.unchecked |= self.unchecked;
                *self = attempt;
                self.compatible(&result, f).ok()?;
                return Some((!allocation.anonymous).then_some(result));
            }
            if allocation.anonymous {
                return None;
            }
        }
        let actual = ctx.evidence(arg)?;
        self.standalone_argument(ctx, arg, actual, f)?;
        Some(None)
    }

    fn standalone_argument(
        &mut self,
        ctx: &Context<'_, '_>,
        arg: &Expr,
        mut actual: Type,
        f: &Type,
    ) -> Option<()> {
        if matches!(actual, Type::Capture(_)) && &actual != f {
            actual = actual.capture_upper_bound().clone();
        }
        if actual == Type::Null {
            return Some(());
        }
        let actual = generics::capture_conversion(ctx.classes, actual, arg);
        let actual = self.lift(&actual)?;
        self.compatible(&actual, f).ok()
    }

    fn defer(&mut self, expr: &'e Expr, formal: &Type) {
        self.deferred.push(Deferred::outer(expr, formal));
    }

    fn scoped_operand(
        &mut self,
        ctx: &Context<'_, '_>,
        expr: &'e Expr,
        formal: &Type,
        scopes: &BranchScopes,
    ) -> Option<()> {
        let first = self.deferred.len();
        scopes.with_scope(ctx, expr, |ctx| self.operand(ctx, expr, formal))?;
        if matches!(scopes, BranchScopes::Arms(_)) {
            let pending = &mut self.deferred[first..];
            scopes.inherit(expr, pending);
            for arg in pending {
                if matches!(arg.scopes, BranchScopes::Outer) {
                    arg.scopes = scopes.clone();
                }
            }
        }
        Some(())
    }

    fn operand(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        if poly(arg) {
            if matches!(f, Type::Array(_)) {
                return None;
            }
            if self.proper_first && pertinent(ctx, arg, f) {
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
    fn lift_arguments(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        params: &[Type],
    ) -> Option<()> {
        if params.len() != args.len() {
            return None;
        }
        for (arg, param) in args.iter().zip(params) {
            self.operand(ctx, arg, param)?;
        }
        Some(())
    }

    /// Reduces the deferred functional arguments, dropping those that do not fit.
    fn reduce_deferred(&mut self, ctx: &Context<'_, '_>) -> Option<()> {
        self.reduce_deferred_in(ctx, &BranchScopes::default())
    }

    fn reduce_deferred_in(&mut self, ctx: &Context<'_, '_>, scopes: &BranchScopes) -> Option<()> {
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
    fn reduce_nodes(
        &mut self,
        ctx: &Context<'_, '_>,
        mut nodes: Vec<Deferred<'e>>,
        scopes: &BranchScopes,
    ) -> Option<Vec<*const Expr>> {
        let mut failed = vec![];
        loop {
            nodes.append(&mut self.deferred);
            if nodes.is_empty() {
                return Some(failed);
            }
            let stuck: Vec<_> = nodes
                .iter()
                .map(|n| self.node_variables(ctx, n.expr, &n.formal, true))
                .collect();
            let pick = stuck.iter().position(Vec::is_empty).unwrap_or_else(|| {
                let outputs: Vec<_> = nodes
                    .iter()
                    .map(|n| self.node_variables(ctx, n.expr, &n.formal, false))
                    .collect();
                (0..nodes.len())
                    .find(|&i| {
                        !(0..nodes.len()).any(|j| {
                            j != i
                                && stuck[i].iter().any(|&a| {
                                    outputs[j].iter().any(|&b| a == b || self.depends_on(a, b))
                                })
                        })
                    })
                    .unwrap_or(0)
            });
            if !stuck[pick].is_empty() {
                self.resolve_some(&stuck[pick], false)?;
            }
            let node = nodes.remove(pick);
            let scopes = match node.scopes {
                BranchScopes::Arms(_) => &node.scopes,
                BranchScopes::Outer => scopes,
            };
            // A node that does not fit proposes no bounds; the invocation's final check
            // reports it.
            // The remaining constraints see the resolved instantiations (JLS 18.5.2.2). A
            // lambda is typed against its resolved inputs and constrains its result itself.
            let formal = if matches!(node.expr, Expr::Lambda(_)) {
                node.formal.clone()
            } else {
                self.instantiate(&node.formal)
            };
            let mut attempt = self.clone();
            if scopes
                .with_scope(ctx, node.expr, |ctx| {
                    if poly(node.expr) {
                        attempt.functional(ctx, node.expr, &formal)
                    } else {
                        attempt.argument(ctx, node.expr, &formal)
                    }
                })
                .is_some()
            {
                *self = attempt;
            } else {
                if self.node_failure.is_none() {
                    self.node_failure = attempt.failure_message();
                }
                if pertinent(ctx, node.expr, &formal) {
                    return None;
                }
                failed.push(std::ptr::from_ref(node.expr));
            }
        }
    }

    /// JLS 18.5.1: reduces the pending arguments pertinent to applicability, also those of
    /// nested invocations, and drops the others.
    fn reduce_pertinent(&mut self, ctx: &Context<'_, '_>) -> Option<()> {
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
                        specificity::all_results(node.expr, &mut |part| {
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
    ) -> Vec<usize> {
        let unresolved = |types: &[Type]| {
            let instantiated: Vec<_> = types.iter().map(|t| self.instantiate(t)).collect();
            input_variables(&instantiated)
        };
        match expr {
            Expr::Conditional(_, yes, no, _) => {
                let mut all = self.node_variables(ctx, yes, formal, inputs);
                for v in self.node_variables(ctx, no, formal, inputs) {
                    if !all.contains(&v) {
                        all.push(v);
                    }
                }
                return all;
            }
            Expr::Switch(switch) => {
                let mut all = vec![];
                for r in specificity::switch_results(switch) {
                    for v in self.node_variables(ctx, r, formal, inputs) {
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
            return if inputs && !proper(&self.instantiate(formal)) {
                vec![a]
            } else {
                vec![]
            };
        }
        let Ok((_, params, result)) = ctx.functional_signature(formal) else {
            return vec![];
        };
        let implicit = match expr {
            Expr::Lambda(lambda) => lambda.explicit_types.is_empty() && !lambda.params.is_empty(),
            Expr::MethodReference(base, name, _, _) => !ctx.exact_reference(base, name),
            _ => false,
        };
        let input = if implicit {
            unresolved(&params)
        } else {
            vec![]
        };
        if inputs {
            input
        } else {
            let mut output = unresolved(std::slice::from_ref(&result));
            output.retain(|v| !input.contains(v));
            output
        }
    }

    fn lift_method_arguments(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        params: &[Type],
        variables: std::ops::Range<usize>,
        varargs: bool,
        mut on_result: impl FnMut(Type, &Type, bool),
    ) -> Option<()> {
        let mut lift = |solver: &mut Self, arg, param: &Type, expanded| {
            let first = solver.deferred.len();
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
            Some(())
        };
        let (prefix, array) = if varargs {
            let (array, prefix) = params.split_last()?;
            (prefix, Some(array))
        } else {
            (params, None)
        };
        let tail = args.get(prefix.len()..)?;
        for (arg, param) in args.iter().zip(prefix) {
            lift(self, arg, param, false)?;
        }
        let Some(array) = array else {
            return tail.is_empty().then_some(());
        };
        let Type::Array(element) = array else {
            return None;
        };
        if let [last] = tail
            && !poly(last)
        {
            let mut fixed = self.clone();
            if lift(&mut fixed, last, array, false).is_some() {
                *self = fixed;
                return Some(());
            }
        }
        tail.iter()
            .try_for_each(|arg| lift(self, arg, element, true))
    }

    /// Adds the inference variables and argument constraints of a nested generic
    /// method invocation, returning its return type in terms of those variables.
    fn lift_call(&mut self, ctx: &Context<'_, '_>, call: &'e Expr) -> Option<Type> {
        let first = self.captured_calls.as_ref().map_or(0, Vec::len);
        let (declared, method) = self.lift_call_cached(ctx, call)?;
        self.lifted_calls = Some(std::rc::Rc::new(LiftedCall {
            site: std::ptr::from_ref(call) as usize,
            method,
            next: self.lifted_calls.take(),
        }));
        let capture = wildcarded(&declared) && (!self.infer_captures || !proper(&declared));
        let Some(calls) = &self.captured_calls else {
            return if capture {
                self.capture(ctx, declared, call)
            } else {
                Some(declared)
            };
        };
        if !capture && calls.len() == first {
            return Some(declared);
        }
        let actual = if capture {
            self.capture(ctx, declared.clone(), call)?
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

    /// `lift_call_result` for a call whose lifted variables, as javac's argument cache
    /// keeps a nested call's partially inferred type, are reused by later lifts of the
    /// same call in the same scope; renumbered when other variables precede them.
    fn lift_call_cached(&mut self, ctx: &Context<'_, '_>, call: &'e Expr) -> Option<(Type, usize)> {
        let scoped_variables = ctx.locals.iter().any(|(_, ty)| !proper(ty));
        // A replayed lift does not record the origins of its variables.
        if scoped_variables || self.origins.is_some() {
            return self.lift_call_method(ctx, call, |_| true);
        }
        let key = ctx.memo_key(
            std::ptr::from_ref(call) as usize,
            (
                "lift",
                [
                    self.applicability_only,
                    self.infer_captures,
                    self.proper_first,
                    self.jls,
                    self.trace.is_some(),
                    self.declared_first,
                    self.unchecked,
                    self.unchecked_bounds,
                    self.captured_calls.is_some(),
                    self.lifted_from.is_some(),
                    self.incomplete_bounds.is_some(),
                ],
                self.fresh_prefix.as_deref(),
            ),
            &[],
        );
        let probes = ctx.probes.get_or_init(Default::default);
        let cached = probes.borrow().lifts.get(&key).cloned();
        if let Some(record) = cached
            && self.steps + record.steps <= MAX_STEPS
        {
            return Some((self.replay(&record), record.method));
        }
        let held = self.vars.clone();
        let start = LiftStart {
            deferred: self.deferred.len(),
            captured: self.captured_calls.as_ref().map_or(0, Vec::len),
            trace: self.trace.as_ref().map_or(0, |t| t.methods.len()),
            incomplete: self.incomplete_bounds.as_ref().map_or(0, |b| b.len()),
            steps: self.steps,
            failure: self.failure,
            node_failure: self.node_failure.is_some(),
            lifted_from: self.lifted_from,
        };
        let (result, method) = self.lift_call_method(ctx, call, |_| true)?;
        if let Some(record) = self.record_lift(held, &start, &result, method) {
            probes
                .borrow_mut()
                .lifts
                .insert(key, std::rc::Rc::new(record));
        }
        Some((result, method))
    }

    fn lifted_method(&self, call: &Expr) -> Option<usize> {
        let site = std::ptr::from_ref(call) as usize;
        let mut link = self.lifted_calls.as_deref();
        while let Some(lifted) = link {
            if lifted.site == site {
                return Some(lifted.method);
            }
            link = lifted.next.as_deref();
        }
        None
    }

    fn record_lift(
        &self,
        held: Vec<SharedVar>,
        start: &LiftStart,
        result: &Type,
        method: usize,
    ) -> Option<LiftRecord> {
        let first = held.len();
        let unchanged = held
            .iter()
            .zip(&self.vars)
            .all(|(a, b)| std::rc::Rc::ptr_eq(&a.0, &b.0));
        let own = |t: &Type| {
            let mut own = true;
            visit(t, &mut |i| own &= i >= first);
            own
        };
        let captured = self.captured_calls.as_deref().unwrap_or_default();
        let closed = unchanged
            && self.deferred.len() >= start.deferred
            && captured.len() >= start.captured
            && self.trace.as_ref().map_or(0, |t| t.methods.len()) == start.trace
            && self.incomplete_bounds.as_ref().map_or(0, |b| b.len()) == start.incomplete
            && (start.failure.is_none() || self.failure == start.failure)
            && start.node_failure == self.node_failure.is_some()
            && (start.lifted_from.is_none() || self.lifted_from == start.lifted_from)
            && self
                .failure
                .is_none_or(|(a, ..)| a >= first || start.failure.is_some())
            && self
                .lifted_from
                .is_none_or(|a| a >= first || start.lifted_from.is_some())
            && own(result)
            && self.vars[first..].iter().all(|v| {
                v.capture.is_none() && v.eq.iter().chain(&v.upper).chain(&v.lower).all(own)
            })
            && self.deferred[start.deferred..]
                .iter()
                .all(|d| own(&d.formal) && (d.variables.is_empty() || d.variables.start >= first))
            && captured[start.captured..]
                .iter()
                .all(|c| own(&c.target) && own(&c.actual));
        closed.then(|| LiftRecord {
            first,
            method,
            vars: self.vars[first..].to_vec(),
            deferred: self.deferred[start.deferred..]
                .iter()
                .map(|d| DeferredRecord {
                    expr: std::ptr::from_ref(d.expr),
                    scopes: d.scopes.clone(),
                    formal: d.formal.clone(),
                    variables: d.variables.clone(),
                    varargs: d.varargs,
                })
                .collect(),
            captured: captured[start.captured..].to_vec(),
            result: result.clone(),
            steps: self.steps - start.steps,
            unchecked: self.unchecked,
            unchecked_bounds: self.unchecked_bounds,
            failure: if start.failure.is_none() {
                self.failure
            } else {
                None
            },
            lifted_from: if start.lifted_from.is_none() {
                self.lifted_from
            } else {
                None
            },
        })
    }

    fn replay(&mut self, record: &LiftRecord) -> Type {
        let first = self.vars.len();
        let shift = |i: usize| i + first - record.first;
        let values: Vec<Option<Type>> = if first == record.first {
            vec![]
        } else {
            (0..record.first + record.vars.len())
                .map(|i| {
                    (i >= record.first).then(|| {
                        Type::Variable(format!("{INFERENCE}{}", shift(i)), object().into())
                    })
                })
                .collect()
        };
        let map = |t: &Type| {
            if values.is_empty() {
                t.clone()
            } else {
                substitute(t, &values)
            }
        };
        for var in &record.vars {
            if values.is_empty() {
                self.vars.push(var.clone());
            } else {
                let mut var = (**var).clone();
                for list in [&mut var.eq, &mut var.upper, &mut var.lower] {
                    *list = list.iter().map(map).collect();
                }
                self.vars.push(var.into());
            }
        }
        for d in &record.deferred {
            self.deferred.push(Deferred {
                // SAFETY: the record is keyed by the call it was lifted from, which owns
                // the nested expressions and outlives this solver.
                expr: unsafe { &*d.expr },
                scopes: d.scopes.clone(),
                formal: map(&d.formal),
                variables: if d.variables.is_empty() {
                    d.variables.clone()
                } else {
                    shift(d.variables.start)..shift(d.variables.end)
                },
                varargs: d.varargs,
            });
        }
        if let Some(calls) = &mut self.captured_calls {
            calls.extend(record.captured.iter().map(|c| CapturedCall {
                site: c.site,
                target: map(&c.target),
                actual: map(&c.actual),
            }));
        }
        self.steps += record.steps;
        self.unchecked |= record.unchecked;
        self.unchecked_bounds |= record.unchecked_bounds;
        if self.failure.is_none() {
            self.failure = record.failure.map(|(a, x, y)| (shift(a), x, y));
        }
        if self.lifted_from.is_none() {
            self.lifted_from = record.lifted_from.map(shift);
        }
        map(&record.result)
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

    fn lift_captured_call(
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
            self.capture(ctx, declared.clone(), call)?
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
            .map(|(result, _)| result)
    }

    /// `lift_call_result`, also returning the address of the invoked method.
    fn lift_call_method(
        &mut self,
        ctx: &Context<'_, '_>,
        call: &'e Expr,
        accepts: impl FnOnce(&Type) -> bool,
    ) -> Option<(Type, usize)> {
        let Expr::Call(receiver, name, args, None, _) = call else {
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
                Some(generics::instance_type(ctx.classes, method.owner).ok()?)
            }
            other => other,
        };
        let first = self.vars.len();
        let MethodType { params, result, .. } =
            self.method_type(method.owner, receiver_type.as_ref(), method)?;
        let end = self.vars.len();
        if !accepts(&result) {
            return None;
        }
        let deferred = self.deferred.len();
        let captured = self.captured_calls.as_ref().map_or(0, Vec::len);
        self.lift_method_arguments(
            ctx,
            args,
            &params,
            first..end,
            method.flags & VARARGS != 0,
            |_, _, _| {},
        )?;
        if self.trace.is_some() {
            self.incorporate_declared(first..end)?;
        }
        if result == Type::Void {
            return None;
        }
        // An eagerly instantiated result (JLS 18.5.2.1) is resolved from all of its bounds.
        if ivar(&result).is_none() {
            let mut roots = vec![];
            let mut root = |t: &Type| visit(t, &mut |i| roots.push(i));
            root(&result);
            for node in &self.deferred[deferred..] {
                root(&node.formal);
            }
            for call in self.captured_calls.iter().flatten().skip(captured) {
                root(&call.target);
                root(&call.actual);
            }
            roots.extend((first..self.vars.len()).filter(|&i| self.vars[i].throws));
            self.minimize(first, roots);
        }
        Some((result, std::ptr::from_ref(method.method) as usize))
    }

    /// javac's `InferenceContext.min`: of the variables from `first` on, which a nested
    /// invocation adds, the enclosing invocation sees only those its roots reach, and a
    /// variable whose bounds equal another's but for each other stands for it. Bounds on
    /// the others are dropped, so nested chains do not grow the enclosing bound set.
    fn minimize(&mut self, first: usize, mut pending: Vec<usize>) {
        let all = first..self.vars.len();
        if all.len() < 2 || self.vars[all.clone()].iter().any(|v| v.capture.is_some()) {
            return;
        }
        let me = |a: usize| Type::Variable(format!("{INFERENCE}{a}"), object().into());
        let mut reached = vec![false; self.vars.len()];
        while let Some(a) = pending.pop() {
            if !all.contains(&a) || std::mem::replace(&mut reached[a], true) {
                continue;
            }
            let var = &self.vars[a];
            for kind in [Bound::Eq, Bound::Upper, Bound::Lower] {
                for bound in var.bounds(kind) {
                    match ivar(bound) {
                        Some(b) if all.contains(&b) && self.equivalent(a, b, kind, &me) => {}
                        _ => visit(bound, &mut |i| pending.push(i)),
                    }
                }
            }
        }
        if all.clone().all(|a| reached[a]) {
            return;
        }
        let redundant = |t: &Type| ivar(t).is_some_and(|b| all.contains(&b) && !reached[b]);
        for a in all.clone().filter(|&a| reached[a]) {
            let var = &mut self.vars[a];
            var.eq.retain(|t| !redundant(t));
            var.lower.retain(|t| !redundant(t));
            let declared = var.upper[..var.declared_upper_count]
                .iter()
                .filter(|t| !redundant(t))
                .count();
            var.upper.retain(|t| !redundant(t));
            var.declared_upper_count = declared;
        }
    }

    /// javac `ReachabilityVisitor.isEquiv`: `b`, a `kind` bound of `a`, has the bounds of
    /// `a` but for their bounds on each other.
    fn equivalent(&self, a: usize, b: usize, kind: Bound, me: &impl Fn(usize) -> Type) -> bool {
        let complement = match kind {
            Bound::Eq => Bound::Eq,
            Bound::Upper => Bound::Lower,
            Bound::Lower => Bound::Upper,
        };
        let (a_type, b_type) = (me(a), me(b));
        [Bound::Eq, Bound::Upper, Bound::Lower]
            .into_iter()
            .all(|k| {
                let ours: Vec<_> = self.vars[a]
                    .bounds(k)
                    .iter()
                    .filter(|t| k != kind || **t != b_type)
                    .collect();
                let theirs: Vec<_> = self.vars[b]
                    .bounds(k)
                    .iter()
                    .filter(|t| k != complement || **t != a_type)
                    .collect();
                ours.iter().all(|t| theirs.contains(t)) && theirs.iter().all(|t| ours.contains(t))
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
        let key = ctx.memo_key(
            args.as_ptr() as usize,
            (
                "overload",
                receiver,
                self.applicability_only,
                self.infer_captures,
                self.unchecked,
            ),
            &[],
        );
        let probes = ctx.probes.get_or_init(Default::default);
        if let Some(&cached) = probes.borrow().overloads.get(&key) {
            return cached.map(|i| &methods[i]);
        }
        let chosen = self.choose_nested_overload(ctx, receiver, methods, args);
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
    ) -> Option<&'m calls::Candidate<'a>> {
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
                            generics::instance_type(ctx.classes, m.owner).ok()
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

    fn lift_wildcard_result(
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
        let captured = attempt.capture(ctx, declared.clone(), expr)?;
        *self = attempt;
        Some((declared, captured, first..self.vars.len()))
    }

    /// Captures a wildcard-parameterized return type, with fresh inference variables
    /// for the capture variables (JLS 18.5.2.1).
    fn capture(&mut self, ctx: &Context<'_, '_>, result: Type, call: &Expr) -> Option<Type> {
        let Type::Parameterized(name, args) =
            generics::capture_conversion(ctx.classes, result, call)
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
            let var = Type::Variable(format!("{INFERENCE}{a}"), object().into());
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
                    |i: usize| ready &= determined.get_or_insert_with(|| self.determined())[i];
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
pub(super) struct CapturedCall {
    pub site: usize,
    pub target: Type,
    pub actual: Type,
}

#[derive(Clone, Default)]
pub(super) enum BranchScopes {
    #[default]
    Outer,
    Arms(std::rc::Rc<std::cell::RefCell<HashMap<usize, std::rc::Rc<BranchScope>>>>),
}

pub(super) struct BranchScope {
    locals: super::SharedVec<(String, Type)>,
    constants: HashMap<String, Literal>,
    bindings: HashSet<usize>,
    binding_scope: usize,
    erroneous_locals: HashSet<usize>,
    finals: FinalAssignments,
    catches: Vec<String>,
}

impl BranchScopes {
    pub(super) fn arms() -> Self {
        Self::Arms(Default::default())
    }

    pub(super) fn record(&self, ctx: &Context<'_, '_>, expr: &Expr) {
        let Self::Arms(scopes) = self else { return };
        scopes.borrow_mut().insert(
            std::ptr::from_ref(expr) as usize,
            std::rc::Rc::new(BranchScope {
                locals: ctx.locals.clone(),
                constants: ctx.local_constants.clone(),
                bindings: ctx.match_bindings.clone(),
                binding_scope: ctx.binding_scope,
                erroneous_locals: ctx.erroneous_locals.clone(),
                finals: ctx.finals.clone(),
                catches: ctx.catches.clone(),
            }),
        );
    }

    pub(super) fn collect(ctx: &Context<'_, '_>, arg: &Expr) -> Option<Self> {
        if !scoped_branch(arg) {
            return Some(Self::Outer);
        }
        let scopes = Self::Arms(Default::default());
        ctx.type_probe(&mut Pool::default())
            .conditional_arm(arg, ConditionalContext::BranchScopes(&scopes))
            .ok()?;
        Some(scopes)
    }

    fn extend(&mut self, other: Self) {
        if let Self::Arms(scopes) = other {
            if let Self::Arms(all) = self {
                std::rc::Rc::make_mut(all)
                    .get_mut()
                    .extend(scopes.borrow().iter().map(|(&site, s)| (site, s.clone())));
            } else {
                *self = Self::Arms(scopes);
            }
        }
    }

    fn inherit(&self, expr: &Expr, deferred: &[Deferred<'_>]) {
        let Self::Arms(scopes) = self else { return };
        if deferred.is_empty() {
            return;
        }
        let mut scopes = scopes.borrow_mut();
        if let Some(parent) = scopes.get(&(std::ptr::from_ref(expr) as usize)).cloned() {
            for arg in deferred {
                scopes
                    .entry(std::ptr::from_ref(arg.expr) as usize)
                    .or_insert_with(|| parent.clone());
            }
        }
    }

    pub(super) fn with_scope<T>(
        &self,
        ctx: &Context<'_, '_>,
        expr: &Expr,
        reduce: impl FnOnce(&Context<'_, '_>) -> T,
    ) -> T {
        let Self::Arms(scopes) = self else {
            return reduce(ctx);
        };
        let slots = scopes.borrow();
        let Some(at) = slots.get(&(std::ptr::from_ref(expr) as usize)) else {
            return reduce(ctx);
        };
        let mut pool = Pool::default();
        let mut probe = ctx.type_probe(&mut pool);
        probe.locals.clone_from(&at.locals);
        probe.local_constants.clone_from(&at.constants);
        probe.match_bindings.clone_from(&at.bindings);
        probe.binding_scope = at.binding_scope;
        probe.erroneous_locals.clone_from(&at.erroneous_locals);
        probe.finals.clone_from(&at.finals);
        probe.catches.clone_from(&at.catches);
        reduce(&probe)
    }
}

// Simple expression arms share the invocation's lexical scope.
fn scoped_branch(expr: &Expr) -> bool {
    match expr {
        Expr::Conditional(c, a, b, _) => {
            c.any_binding(true, &|_| true)
                || c.any_binding(false, &|_| true)
                || scoped_branch(a)
                || scoped_branch(b)
        }
        Expr::Switch(s) => s.groups.iter().any(|g| {
            !g.arrow
                || g.block
                || g.guard.is_some()
                || g.labels.iter().any(|l| matches!(l, CaseLabel::Pattern(..)))
                || g.body
                    .iter()
                    .any(|s| matches!(&s.kind, Stmt::Yield{value,..} if scoped_branch(&value.expr)))
        }),
        _ => false,
    }
}

#[derive(Clone)]
pub(super) struct CaptureMismatch {
    pub index: usize,
    pub variables: Vec<Type>,
    pub actual: Type,
    pub formal: Type,
}

/// A captured wildcard bounds the nested invocation without providing an equality
/// constraint for variables inside a parameterized bound of the outer call.
pub(super) fn nested_capture_error(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: Option<&Type>,
) -> Option<String> {
    let mut solver = Solver::new(ctx.classes);
    solver.infer_captures = true;
    let sig = solver.method_type(method.owner, receiver, method)?;
    if sig.params.len() != args.len() {
        return None;
    }
    let outer = solver.vars.len();
    for (index, (arg, formal)) in args.iter().zip(&sig.params).enumerate() {
        let component = |ty: &Type| match ty {
            Type::Extends(t) | Type::Super(t) => matches!(**t, Type::Parameterized(..)),
            _ => matches!(ty, Type::Parameterized(..)),
        };
        if !matches!(arg, Expr::Call(_, _, _, None, _))
            || !matches!(formal, Type::Parameterized(_, ts) if ts.iter().any(|t| !proper(t) && component(t)))
        {
            continue;
        }
        let mut check = solver.clone();
        let Some((declared, actual, captures)) = check.lift_wildcard_result(ctx, arg) else {
            continue;
        };
        if !matches!(&declared, Type::Parameterized(_, ts) if ts.iter().any(|t| wildcard(t) && !proper(t) && component(t)))
        {
            continue;
        }
        check.return_compatible(&actual, formal).ok()?;
        for (i, (other, param)) in args.iter().zip(&sig.params).enumerate() {
            if i != index {
                check.operand(ctx, other, param)?;
            }
        }
        if let Some(target) = target {
            check.return_compatible(&sig.result, target).ok()?;
        }
        let values = check.clone().solve()?;
        let required = Solver::apply(formal, &values);
        let from = Solver::apply(&actual, &values);
        if ctx.convertible(&from, &required, true).ok()? {
            continue;
        }
        let names = (0..outer)
            .chain(captures.clone())
            .chain(outer..captures.start)
            .map(|i| check.named(&Type::Variable(format!("{INFERENCE}{i}"), object().into())))
            .collect::<Vec<_>>();
        for c in &mut check.vars[captures] {
            c.capture.as_mut()?.pass = crate::syntax::CapturePass::Applicability(
                std::ptr::from_ref::<Method>(method) as usize,
            );
        }
        let actual = check.named(&actual);
        let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes);
        let vars = printer.print_types(&names);
        return Some(format!(
            "(compiler.misc.infer.no.conforming.assignment.exists: {vars}, (compiler.misc.inconvertible.types: {}, {}))",
            printer.print(&actual),
            printer.print(&required)
        ));
    }
    None
}

pub(super) fn cyclic_argument_mismatch(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<CaptureMismatch> {
    let varargs = method.flags & VARARGS != 0;
    let fixed = !varargs || fixed_array_argument(ctx, method, args.last()?, args.len());
    // An applicable fixed-arity invocation takes precedence over expanding the last argument.
    if fixed {
        let failure = capture_mismatch_at_arity(ctx, method, receiver, args, false)?;
        if !varargs {
            return Some(failure);
        }
    }
    capture_mismatch_at_arity(ctx, method, receiver, args, true)
}

fn fixed_array_argument(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    last: &Expr,
    arity: usize,
) -> bool {
    method.params.len() == arity
        && !functional_result(last)
        && method.params.last().is_some_and(|formal| {
            ctx.evidence(last).is_none_or(|actual| {
                ctx.convertible(&actual, &formal.erased(), true)
                    .unwrap_or(true)
            })
        })
}

fn capture_mismatch_at_arity(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    expand: bool,
) -> Option<CaptureMismatch> {
    let mut solver = Solver::new(ctx.classes);
    solver.infer_captures = true;
    let MethodType { mut params, .. } = solver.method_type(method.owner, receiver, method)?;
    let outer = 0..solver.vars.len();
    let mut variables = outer.clone().collect::<Vec<_>>();
    let hidden = generics::hidden_parameters(method.owner, method);
    let args = args.get(hidden..)?;
    if expand {
        calls::expand_varargs(&mut params, args.len())?;
    }
    if args.len() != params.len() {
        return None;
    }
    let mut captured = false;
    let mut branches = BranchScopes::default();
    for (expr, param) in args.iter().zip(&params) {
        let start = solver.vars.len();
        if !matches!(expr, Expr::Conditional(..) | Expr::Switch(_))
            || proper(param)
            || ctx.deferred_result(expr)
        {
            solver.operand(ctx, expr, param)?;
            variables.extend(start..solver.vars.len());
            continue;
        }
        let scopes = BranchScopes::collect(ctx, expr)?;
        let complete = specificity::all_results(expr, &mut |arm| {
            let start = solver.vars.len();
            let first = solver.deferred.len();
            let result = scopes.with_scope(ctx, arm, |ctx| {
                if let Some((_, lifted, caps)) = solver.lift_wildcard_result(ctx, arm) {
                    solver.return_compatible(&lifted, param).ok()?;
                    if matches!(arm, Expr::Call(_, _, _, None, _)) {
                        variables.extend(caps.clone());
                    }
                    variables.extend(start..caps.start);
                    captured = true;
                    return Some(());
                }
                solver.operand(ctx, arm, param)?;
                variables.extend(start..solver.vars.len());
                Some(())
            });
            scopes.inherit(arm, &solver.deferred[first..]);
            result.is_some()
        });
        if !complete {
            return None;
        }
        branches.extend(scopes);
    }
    if !captured {
        return None;
    }
    solver.incorporate_declared(outer)?;
    let start = solver.vars.len();
    solver.reduce_deferred_in(ctx, &branches)?;
    variables.extend(start..solver.vars.len());
    let (index, actual, formal) = solver.cyclic_capture_mismatch(ctx, &params, args, hidden)?;
    let pass =
        crate::syntax::CapturePass::Applicability(std::ptr::from_ref::<Method>(method) as usize);
    for v in &mut solver.vars {
        if let Some(c) = &mut v.capture {
            c.pass = pass;
        }
    }
    let variables = variables
        .into_iter()
        .map(|i| solver.named(&Type::Variable(format!("{INFERENCE}{i}"), object().into())))
        .collect::<Vec<_>>();
    Some(CaptureMismatch {
        index,
        variables,
        actual: solver.named(&actual),
        formal: solver.named(&formal),
    })
}

/// Infer all result expressions against the same invocation parameter, retaining each capture for attribution.
pub(super) fn captured_call_argument<'e>(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &'e [Expr],
    prefix_errors: &[usize],
    target: Option<&Type>,
) -> Option<(Type, Vec<CapturedCall>)> {
    let (previous, args) = args.split_at_checked(prefix.len())?;
    let (arg, tail) = args.split_first()?;
    if let Some(captured) = ctx
        .captured_calls
        .iter()
        .rev()
        .find(|c| c.site == std::ptr::from_ref(arg) as usize)
    {
        return Some((captured.target.clone(), vec![]));
    }
    let branch = matches!(arg, Expr::Conditional(..) | Expr::Switch(_));
    if branch
        && (ctx.deferred_result(arg)
            || specificity::all_results(arg, &mut |e| !matches!(e, Expr::Call(_, _, _, None, _))))
    {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    solver.infer_captures = true;
    solver.captured_calls = Some(Vec::new());
    let mut calls = vec![];
    let mut projected = vec![];
    let mut other = vec![];
    let scopes = BranchScopes::collect(ctx, arg)?;
    specificity::all_results(arg, &mut |expr| {
        let first = solver.deferred.len();
        scopes.with_scope(ctx, expr, |ctx| {
            let mut attempt = solver.clone();
            if let Some((declared, lifted)) = attempt.lift_captured_call(ctx, expr, &mut projected)
            {
                solver = attempt;
                calls.push((expr, declared, lifted));
            } else {
                other.push(expr);
            }
        });
        scopes.inherit(expr, &solver.deferred[first..]);
        true
    });
    if calls.is_empty() {
        return None;
    }
    let nested_calls = solver.captured_calls.take()?;
    let first = solver.vars.len();
    let MethodType {
        mut params, result, ..
    } = solver.method_type(method.owner, receiver, method)?;
    let outer = first..solver.vars.len();
    let index = prefix.len();
    let arity = index + args.len();
    let hidden = generics::hidden_parameters(method.owner, method);
    let prefix = prefix.get(hidden..)?;
    let previous = previous.get(hidden..)?;
    let total = prefix.len() + args.len();
    let solve = |mut solver: Solver<'_, '_, 'e>, params: &[Type], expanded| {
        if proper(params.get(prefix.len())?) {
            return None;
        }
        for (i, ((expr, ty), param)) in previous.iter().zip(prefix).zip(params).enumerate() {
            // A previously attributed diamond no longer carries its fresh class variables.
            if branch
                && expr.uses_diamond()
                && !prefix_errors.contains(&(hidden + i))
                && !erroneous_value(expr, ty)
            {
                solver.operand(ctx, expr, param)?;
            } else {
                solver.argument_compatible(ty, param).ok()?;
            }
        }
        let formal = &params[prefix.len()];
        for (_, _, ty) in &calls {
            solver.return_compatible(ty, formal).ok()?;
        }
        for &expr in &other {
            let first = solver.deferred.len();
            scopes.with_scope(ctx, expr, |arm| solver.operand(arm, expr, formal))?;
            scopes.inherit(expr, &solver.deferred[first..]);
        }
        solver.lift_arguments(ctx, tail, &params[prefix.len() + 1..])?;
        // Dependent declarations must keep the original capture when checking the other arguments.
        if solver.dependent_declarations() {
            return None;
        }
        solver.incorporate_declared(outer.clone())?;
        let deferred = solver.deferred.clone();
        solver.reduce_deferred_in(ctx, &scopes);
        if branch {
            let cyclic = (0..first)
                .filter(|&i| solver.vars[i].capture.is_some() && solver.cyclic(i))
                .collect::<Vec<_>>();
            if !cyclic.is_empty() {
                for (i, value) in solver.proper_lowers().into_iter().enumerate() {
                    if let Some(value) = value
                        && cyclic
                            .iter()
                            .any(|&c| solver.depends_on(c, i) && solver.depends_on(i, c))
                    {
                        solver.add_eq(i, value).ok()?;
                    }
                }
            }
        }
        let values = if let Some(target) = target
            .or(method.inference_target.as_ref())
            .filter(|t| **t != Type::Void)
        {
            let mut attempt = solver.clone();
            if let Some(values) = attempt
                .return_compatible(&result, target)
                .ok()
                .and_then(|_| attempt.solve())
            {
                values
            } else {
                // The declared formal: a binary generic method's candidate parameters are erased.
                let mut formals = match method.declared_parameters(ctx.classes, receiver).ok()? {
                    Some(declared) if declared.len() == method.params.len() => declared,
                    _ => method.params.clone(),
                };
                if expanded {
                    calls::expand_varargs(&mut formals, arity)?;
                } else if formals.len() != arity {
                    return None;
                }
                ctx.type_probe(&mut Pool::default())
                    .checked_expr(arg, formals.get(index)?)
                    .ok()?;
                solver.solve()?
            }
        } else {
            solver.solve()?
        };
        if deferred.iter().any(|d| {
            !scopes.with_scope(ctx, d.expr, |ctx| {
                ctx.accepts_target(d.expr, &Solver::apply(&d.formal, &values))
            })
        }) {
            return None;
        }
        Some((Solver::apply(formal, &values), values))
    };
    let (target, values) = if method.flags & VARARGS == 0 {
        (total == params.len()).then(|| solve(solver, &params, false))??
    } else if total == params.len()
        && let Some(fixed) = solve(solver.clone(), &params, false)
    {
        fixed
    } else {
        if total + 1 < params.len() {
            return None;
        }
        calls::expand_varargs(&mut params, total)?;
        params.truncate(total);
        solve(solver, &params, true)?
    };
    if !projected.is_empty()
        && projected
            .iter()
            .all(|&i| matches!(values[i], Type::Capture(_)))
    {
        return None;
    }
    let mut inferred: Vec<_> = calls
        .iter()
        .map(|(expr, declared, lifted)| CapturedCall {
            site: std::ptr::from_ref(*expr) as usize,
            target: Solver::apply(&declared, &values),
            actual: Solver::apply(&lifted, &values),
        })
        .collect();
    inferred.extend(nested_calls.iter().map(|call| CapturedCall {
        site: call.site,
        target: Solver::apply(&call.target, &values),
        actual: Solver::apply(&call.actual, &values),
    }));
    Some((target, inferred))
}

/// The target type for the argument expression `args[0]`, passed to `method` after
/// arguments of types `prefix`, inferred per JLS 18.5.2: the element type for a
/// variable-arity argument. `target` is the target type of the invocation itself.
pub(super) fn argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Type> {
    cached_argument_target(ctx, method, receiver, prefix, args, target, false)
}

pub(super) fn fixed_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Type> {
    cached_argument_target(ctx, method, receiver, prefix, args, target, true)
}

fn cached_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
    fixed: bool,
) -> Option<Type> {
    let mut types: Vec<Option<&Type>> = vec![receiver, target, method.inference_target.as_ref()];
    types.extend(prefix.iter().map(Some));
    let salt = (
        if fixed { "fixed target" } else { "target" },
        method.owner.name.as_str(),
        method.name.as_str(),
        method.binary_signature.as_deref().unwrap_or(""),
    );
    ctx.memo(args.as_ptr() as usize, salt, &types, || {
        let result = argument_target_uncached(
            ctx,
            method,
            receiver,
            prefix,
            args,
            target,
            fixed.then_some(false),
        )
        .or_else(|| {
            (!fixed && method.flags & VARARGS != 0)
                .then(|| {
                    argument_target_uncached(
                        ctx,
                        method,
                        receiver,
                        prefix,
                        args,
                        target,
                        Some(true),
                    )
                })
                .flatten()
        });
        if debug() {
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

pub(super) fn lambda_functional_result(arg: &Expr) -> bool {
    let Expr::Lambda(lambda) = arg else {
        return false;
    };
    match &lambda.body {
        LambdaBody::Value(value) => functional_result(&value.expr),
        LambdaBody::Block(body) => {
            let mut returns = Vec::new();
            specificity::return_expressions(body, &mut returns);
            returns.into_iter().any(functional_result)
        }
    }
}

pub(super) fn functional_result(arg: &Expr) -> bool {
    !specificity::all_results(arg, &mut |part| !poly(part))
}

pub(super) fn functional_branch(arg: &Expr) -> bool {
    matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) && functional_result(arg)
}

pub(super) fn has_branch_lambda(arg: &Expr) -> bool {
    matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
        && !specificity::all_results(
            arg,
            &mut |part| !matches!(part, Expr::Lambda(lambda) if !lambda.params.is_empty() && lambda.explicit_types.is_empty()),
        )
}

fn argument_target_uncached(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
    force_expanded: Option<bool>,
) -> Option<Type> {
    let arg = args.first()?;
    let diamond = arg.uses_diamond();
    let branch_lambda = has_branch_lambda(arg);
    let mut solver = Solver::new(ctx.classes);
    solver.jls = jls();
    let MethodType {
        params,
        result: result_type,
        ..
    } = solver.method_type(method.owner, receiver, method)?;
    let hidden = generics::hidden_parameters(method.owner, method);
    if params.len() + hidden != method.params.len() {
        return None;
    }
    let prefix = prefix.get(hidden..)?;
    let index = prefix.len();
    let total = index + args.len();
    let varargs = method.flags & VARARGS != 0;
    let expanded = varargs
        && force_expanded.unwrap_or_else(|| {
            total != params.len() || index + 1 >= params.len() && (poly(arg) || branch_lambda)
        });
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
    let f = param_for(index)?;
    let bare_branch = ivar(&f).is_some() && functional_branch(arg);
    for (j, actual) in prefix.iter().enumerate() {
        solver.argument_compatible(actual, &param_for(j)?).ok()?;
    }
    // Arguments that are pertinent to applicability first, then the target type,
    // then the remaining (functional) arguments.
    for (k, later) in args.iter().enumerate().skip(1) {
        let pertinent = if branch_lambda {
            !ctx.deferred_result(later)
        } else {
            !poly(later)
        };
        let param = param_for(index + k)?;
        if explicit_lambda(later) && ivar(&param).is_none() {
            // Explicit parameter types are known before any implicit lambda is typed (JLS 18.2.1).
            let mut attempt = solver.clone();
            if attempt.explicit_inputs(ctx, later, &param).is_some() {
                solver = attempt;
            }
        }
        if pertinent && !(ivar(&param).is_some() && functional_branch(later)) {
            let mut attempt = solver.clone();
            if attempt.argument(ctx, later, &param).is_some() {
                solver = attempt;
            } else if diamond || varargs && !expanded && index + k + 1 == params.len() {
                // Not applicable by subtyping: retry as a variable-arity call.
                return None;
            }
        }
    }
    let mut lifted = None;
    if !poly(arg) && !branch_lambda && !bare_branch {
        if ctx.pertinent_reference_branch(arg) {
            solver.branch_operands(ctx, arg, &f)?;
        } else {
            lifted = solver.lifted_argument(ctx, arg, &f)?;
        }
    }
    // An exact method reference is pertinent to applicability: it is reduced before the
    // deferred functional arguments of nested calls (JLS 18.5.1).
    let exact_reference = matches!(arg, Expr::MethodReference(base, name, _, _)
        if ivar(&f).is_none() && ctx.exact_reference(base, name));
    if exact_reference {
        let mut attempt = solver.clone();
        if attempt.functional(ctx, arg, &f).is_some() {
            solver = attempt;
        }
    }
    if let Some(target) = method.inference_target.as_ref().or(target)
        && result_type != Type::Void
    {
        let mut attempt = solver.clone();
        if attempt.return_compatible(&result_type, target).is_ok() {
            solver = attempt;
        } else if method.inference_target.is_some()
            // A relaxed formal of the enclosing call is a guess, like the old engine's.
            && target.direct_wildcard().is_some()
        {
            // The parameters bound from this target are a better guess than none.
            return None;
        }
    }
    if solver.jls {
        // JLS 18.5.2.2: this argument, the later functional ones and those of nested
        // calls, in dependency order rather than source order.
        let mut nodes = std::mem::take(&mut solver.deferred);
        let first = nodes.len();
        if poly(arg) {
            nodes.push(Deferred::outer(arg, &f));
        }
        for (k, later) in args.iter().enumerate().skip(1) {
            if poly(later) {
                nodes.push(Deferred::outer(later, &param_for(index + k)?));
            }
        }
        let mut attempt = solver.clone();
        let failed = attempt.reduce_nodes(ctx, nodes.clone(), &BranchScopes::default());
        if poly(arg)
            && failed
                .as_ref()
                .is_none_or(|f| f.contains(&std::ptr::from_ref(arg)))
        {
            if !implicit_lambda(arg) {
                return None;
            }
            // The body does not fit: type it against its resolved inputs for the diagnostic.
            let mut ground = solver.clone();
            ground.reduce_nodes(ctx, nodes[..first].to_vec(), &BranchScopes::default())?;
            return ground.dependent_lambda_target(ctx, &f);
        }
        failed?;
        solver = attempt;
    } else {
        solver.reduce_deferred(ctx);
    }
    if bare_branch || branch_lambda {
        let formal = solver.resolve_function_inputs(ctx, &f, false)?;
        if bare_branch {
            return Some(formal);
        }
        let mut attempt = solver.clone();
        if attempt.branch_operands(ctx, arg, &formal).is_some() {
            solver = attempt;
        } else {
            return Some(Solver::apply(&formal, &solver.solve()?));
        }
    }
    if poly(arg) && !solver.jls {
        let ground = implicit_lambda(arg)
            .then(|| solver.dependent_lambda_target(ctx, &f))
            .flatten();
        if solver.functional(ctx, arg, &f).is_none() {
            return ground;
        }
    }
    for (k, later) in args.iter().enumerate().skip(1) {
        if poly(later) && !solver.jls {
            let mut attempt = solver.clone();
            if attempt
                .functional(ctx, later, &param_for(index + k)?)
                .is_some()
            {
                solver = attempt;
            } else if diamond {
                return None;
            }
        }
    }
    let values = solver.solve()?;
    if diamond {
        for (k, later) in args.iter().enumerate().skip(1) {
            let required = Solver::apply(&param_for(index + k)?, &values);
            ctx.type_probe(&mut Pool::default())
                .checked_expr(later, &required)
                .ok()?;
        }
    }
    // A poly invocation is typed against its own instantiation, as javac infers
    // it, rather than the parameter type, which may be a proper supertype. An
    // intersection is no target to type against. Only commit to a target the
    // argument can actually be typed against.
    let own = lifted
        .map(|t| Solver::apply(&t, &values))
        .filter(|t| !matches!(t, Type::Intersection(_)));
    let formal = Solver::apply(&f, &values);
    if solver.jls {
        let cover = |call: &Expr, target: &Type| {
            if let Expr::Call(_, _, args, None, _) = call
                && !args.is_empty()
                && let Some(method) = solver.lifted_method(call)
            {
                let key = covered_key(ctx, method, args, target);
                let probes = ctx.probes.get_or_init(Default::default);
                probes.borrow_mut().covered.insert(key);
            }
        };
        for target in own.iter().chain([&formal]) {
            cover(arg, &uncapture(target, arg));
        }
        if let Expr::Lambda(lambda) = arg
            && lambda.params.is_empty()
            && let LambdaBody::Value(body) = &lambda.body
            && let Ok((_, _, result)) = ctx.functional_signature(&uncapture(&formal, arg))
        {
            cover(&body.expr, &result);
        }
    }
    // An implicit lambda's body is attributed against the inferred inputs, even when
    // the body itself contains an error.
    if solver.jls && implicit_lambda(arg)
        || matches!(arg, Expr::Lambda(lambda) if lambda.explicit_types.is_empty())
            && ctx
                .functional_signature(&formal)
                .is_ok_and(|(_, _, result)| result == Type::Void)
    {
        return Some(uncapture(&formal, arg));
    }
    own.into_iter()
        .chain([formal])
        .map(|t| uncapture(&t, arg))
        .find(|target| {
            let mut pool = Pool::default();
            ctx.type_probe(&mut pool).checked_expr(arg, target).is_ok()
                || matches!(arg, Expr::MethodReference(base, name, _, _) if ctx.inexact_reference(base, name))
        })
}

fn covered_key(ctx: &Context<'_, '_>, method: usize, args: &[Expr], target: &Type) -> (usize, u64) {
    ctx.memo_key(args.as_ptr() as usize, ("covered", method), &[Some(target)])
}

/// Whether the invocation type of the call with `args` was inferred against `target` as
/// part of the enclosing invocation: javac checks a nested generic call only within the
/// enclosing inference context, so its own inference cannot fail against that target.
pub(super) fn inferred_by_enclosing(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    args: &[Expr],
    target: &Type,
) -> bool {
    !args.is_empty()
        && ctx.probes.get().is_some_and(|probes| {
            probes.borrow().covered.contains(&covered_key(
                ctx,
                std::ptr::from_ref(method.method) as usize,
                args,
                target,
            ))
        })
}

/// Why the invocation type of an applicable call cannot be inferred against `target`
/// (JLS 18.5.2.1), as javac's `InferenceException` reports it.
pub(super) enum InvocationFailure {
    /// JLS 18.5.1 rejects the method, with the reason when the bounds give one.
    Inapplicable(Option<String>),
    /// JLS 18.5.2: the invocation is not compatible with its target.
    Target(String),
}

pub(super) fn invocation_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    nested: bool,
) -> Option<InvocationFailure> {
    invocation_failure_reason(ctx, method, receiver, args, target, nested).map_or_else(
        |reason| Some(InvocationFailure::Inapplicable(reason)),
        |target| target.map(InvocationFailure::Target),
    )
}

/// The reason `method` is inapplicable to `args` (JLS 18.5.1), for a call without target.
pub(super) fn applicability_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<String> {
    if !method
        .owner
        .erroneous_formals(Some(method.method))
        .is_empty()
    {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.trace = Some(Box::default());
    solver.proper_first = true;
    let MethodType { params, .. } = solver.method_type(method.owner, receiver, method)?;
    solver.applicability(ctx, method, &params, args)?.err()?
}

fn invocation_failure_reason(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    nested: bool,
) -> std::result::Result<Option<String>, Option<String>> {
    if !method
        .owner
        .erroneous_formals(Some(method.method))
        .is_empty()
    {
        // javac recovers the erroneous bounds and checks the result against the target.
        return Ok(None);
    }
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.trace = Some(Box::default());
    solver.proper_first = true;
    solver.declared_first = nested;
    let Some(MethodType { params, result, .. }) =
        solver.method_type(method.owner, receiver, method)
    else {
        return Ok(None);
    };
    if result == Type::Void {
        return Ok(None);
    }
    let own = solver.vars.len();
    let Some(applicable) = solver.applicability(ctx, method, &params, args) else {
        return Ok(None);
    };
    let declarations = solver;
    let (mut solver, expanded_params, expanded) = applicable?;
    if solver.unchecked {
        // JLS 18.5.2.1: an unchecked invocation is compatible through its erased return type.
        return Ok(None);
    }
    if solver.incorporate_declared(0..own).is_none() {
        return Ok(None);
    }
    let mut nodes = std::mem::take(&mut solver.deferred);
    for (arg, param) in args.iter().zip(&expanded_params) {
        if poly(arg) && !pertinent(ctx, arg, param) {
            nodes.push(Deferred::outer(arg, param));
        }
    }
    solver.failure = None;
    if solver.return_compatible(&result, target).is_err() {
        return Ok(solver.failure_message());
    }
    if !solver
        .reduce_nodes(ctx, nodes, &BranchScopes::default())
        .is_some_and(|failed| failed.is_empty())
    {
        return Ok(solver
            .node_failure
            .clone()
            .or_else(|| solver.failure_message()));
    }
    let retry = solver.clone();
    if solver.solve().is_some() || retry.clone().solve_all(true).is_some() {
        return Ok(None);
    }
    // javac reports a failed resolution through the arguments it rechecks.
    Ok(args
        .iter()
        .map(|arg| ctx.evidence(arg))
        .collect::<Option<Vec<_>>>()
        .filter(|_| solver.vars.len() == declarations.vars.len())
        .and_then(|actual| solver.resolution_error(declarations, &params, &actual, expanded))
        .or_else(|| solver.failure_message()))
}

impl<'e> Solver<'_, '_, 'e> {
    /// JLS 18.5.1 for the driver: the bounds of the first applicable arity, or why the last
    /// one fails. `None` when the arity cannot be expanded.
    fn applicability(
        &self,
        ctx: &Context<'_, '_>,
        method: &calls::Candidate<'_>,
        params: &[Type],
        args: &'e [Expr],
    ) -> Option<std::result::Result<(Self, Vec<Type>, bool), Option<String>>> {
        let mut rejection = None;
        for expand in [false, true] {
            let mut params = params.to_vec();
            if expand {
                if method.flags & VARARGS == 0 {
                    break;
                }
                calls::expand_varargs(&mut params, args.len())?;
                params.truncate(args.len());
            }
            if params.len() != args.len() {
                continue;
            }
            let mut attempt = self.clone();
            if !args.iter().zip(&params).all(|(arg, param)| {
                poly(arg) && !pertinent(ctx, arg, param)
                    || attempt.argument(ctx, arg, param).is_some()
            }) {
                rejection = attempt.failure_message();
                continue;
            }
            let mut solved = attempt.clone();
            if solved.solve().is_some() {
                return Some(Ok((attempt, params, expand)));
            }
            rejection = solved.failure_message();
        }
        Some(Err(rejection))
    }
}

/// The formal of `args[index]` instantiated by the driver (JLS 18.5.2), or by the equality
/// bounds it reached when invocation type inference fails.
pub(super) fn driver_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    index: usize,
) -> Option<Type> {
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.proper_first = true;
    let MethodType { params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    let own = solver.vars.len();
    let (mut solver, params, _) = solver.applicability(ctx, method, &params, args)?.ok()?;
    if solver.unchecked {
        return None;
    }
    solver.incorporate_declared(0..own)?;
    let formal = params.get(index)?;
    let partial = |solver: &Solver| Some(solver.instantiate(formal)).filter(proper);
    if solver.return_compatible(&result, target).is_err() {
        return partial(&solver);
    }
    let mut nodes = std::mem::take(&mut solver.deferred);
    for (arg, param) in args.iter().zip(&params) {
        if poly(arg) && !pertinent(ctx, arg, param) {
            nodes.push(Deferred::outer(arg, param));
        }
    }
    if !solver
        .reduce_nodes(ctx, nodes, &BranchScopes::default())
        .is_some_and(|failed| failed.is_empty())
    {
        return partial(&solver);
    }
    let reached = solver.clone();
    match solver.solve() {
        Some(values) => {
            let formal = substitute(formal, &values.into_iter().map(Some).collect::<Vec<_>>());
            proper(&formal).then_some(formal)
        }
        None => partial(&reached),
    }
}

/// The formal of `args[index]` after a failed inference: the bounds reached by applicability
/// inference, with a variable lacking proper equality or lower bounds left unknown.
pub(super) fn recovery_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    index: usize,
) -> Option<Type> {
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    let MethodType { mut params, .. } = solver.method_type(method.owner, receiver, method)?;
    if method.flags & VARARGS != 0 {
        calls::expand_varargs(&mut params, args.len())?;
    }
    let (solver, params) = match solver.applicability(ctx, method, &params, args) {
        Some(Ok((applied, params, _))) => (applied, params),
        _ => (solver, params),
    };
    let formal = params.get(index)?;
    let arg = args.get(index)?;
    // An exact reference, or a lambda targeting a bare variable, keeps the declared formal.
    let mut exact_reference = false;
    specificity::all_results(arg, &mut |part| {
        exact_reference |= matches!(part, Expr::MethodReference(base, name, _, _)
            if ctx.exact_reference(base, name));
        true
    });
    if exact_reference && !proper(formal)
        || matches!(arg, Expr::Lambda(_)) && ivar(formal).is_some()
    {
        return None;
    }
    let none = vec![None; solver.vars.len()];
    // javac attributes an implicit lambda body with known inputs; its results bound the
    // variables nothing else does, even outside their declared bounds.
    let results = implicit_lambda(arg)
        .then(|| ctx.functional_signature(formal).ok())
        .flatten()
        .filter(|(_, inputs, _)| inputs.iter().all(proper))
        .and_then(|_| {
            let mut attempt = solver.clone();
            if attempt.functional(ctx, arg, formal).is_some() {
                return Some(attempt);
            }
            let mut attempt = solver.clone();
            for var in &mut attempt.vars {
                var.upper = vec![object()].into();
                var.declared_upper_count = 1;
            }
            attempt.functional(ctx, arg, formal).map(|()| attempt)
        });
    // Only an instantiation within the declared bounds makes a well-formed target.
    let result = |a: usize| {
        results
            .as_ref()
            .and_then(|r| r.candidate(a, &none))
            .filter(|value| {
                proper(value)
                    && solver.vars[a].upper[..solver.vars[a].declared_upper_count]
                        .iter()
                        .all(|bound| !proper(bound) || solver.assignable(value, bound))
            })
    };
    let candidates: Vec<Option<Type>> = (0..solver.vars.len())
        .map(|a| solver.candidate(a, &none).filter(proper))
        .collect();
    // An instantiation outside the declared bounds leaves the formal as declared.
    let values: Vec<Option<Type>> = candidates
        .iter()
        .map(|c| Some(c.clone().unwrap_or_else(object)))
        .collect();
    let within = solver.vars.iter().zip(&values).all(|(var, value)| {
        var.upper.iter().all(|bound| {
            let bound = substitute(bound, &values);
            !proper(&bound) || solver.assignable(value.as_ref().unwrap(), &bound)
        })
    });
    if !within && results.is_none() {
        return None;
    }
    let unknown: Vec<Option<Type>> = candidates
        .into_iter()
        .zip(&solver.vars)
        .enumerate()
        .map(|(a, (c, var))| {
            let bounded = !within || var.eq.iter().chain(&var.lower).any(proper);
            Some(
                c.filter(|_| bounded)
                    .or_else(|| result(a))
                    .unwrap_or(Type::Wildcard),
            )
        })
        .collect();
    Some(substitute(formal, &unknown)).filter(|t| proper(t) && !matches!(t, Type::Wildcard))
}

/// Whether capture conversion of `arg`, or of one of its conditional results, introduced `t`.
fn captured_by(t: &Type, arg: &Expr) -> bool {
    t.captures_from(arg)
        || matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
            && !specificity::all_results(arg, &mut |part| !t.captures_from(part))
}

/// Replaces the capture variables that capture conversion of `arg` introduced by
/// the wildcards they capture, so that `arg` can be typed against the result again.
/// The capture site of a method reference's return type, inside its qualifier's allocation.
pub(super) fn reference_result_site(base: &Expr) -> usize {
    std::ptr::from_ref(base) as usize + std::mem::size_of::<Expr>() - 1
}

fn replace_types(t: &Type, pairs: &[(Type, Type)]) -> Type {
    if let Some((_, to)) = pairs.iter().find(|(from, _)| from == t) {
        return to.clone();
    }
    match t {
        Type::Parameterized(name, args) => Type::Parameterized(
            name.clone(),
            args.iter().map(|a| replace_types(a, pairs)).collect(),
        ),
        Type::Member(outer, inner) => Type::Member(
            replace_types(outer, pairs).into(),
            replace_types(inner, pairs).into(),
        ),
        Type::Array(e) => Type::Array(replace_types(e, pairs).into()),
        Type::Extends(b) => Type::Extends(replace_types(b, pairs).into()),
        Type::Super(b) => Type::Super(replace_types(b, pairs).into()),
        _ => t.clone(),
    }
}

pub(super) fn uncapture(t: &Type, arg: &Expr) -> Type {
    match t {
        Type::Parameterized(name, args) => Type::Parameterized(
            name.clone(),
            args.iter()
                .map(|a| match a {
                    Type::Capture(c) if captured_by(a, arg) => c.wildcard.clone(),
                    _ => uncapture(a, arg),
                })
                .collect(),
        ),
        Type::Member(outer, inner) => {
            Type::Member(uncapture(outer, arg).into(), uncapture(inner, arg).into())
        }
        Type::Array(e) => Type::Array(uncapture(e, arg).into()),
        Type::Extends(b) => Type::Extends(uncapture(b, arg).into()),
        Type::Super(b) => Type::Super(uncapture(b, arg).into()),
        _ => t.clone(),
    }
}

#[derive(Clone)]
pub(super) struct Diamond {
    pub ty: Type,
    pub constructor: Option<DiamondConstructor>,
}

#[derive(Clone)]
pub(super) struct DiamondConstructor {
    pub index: usize,
    pub ambiguous: Option<(usize, usize)>,
    pub varargs: bool,
    pub unchecked_params: Option<std::rc::Rc<[Type]>>,
    /// Applicability needed an unchecked conversion, so the allocation has the erased type.
    pub unchecked: bool,
}

pub(super) fn qualify_diamond(enclosing: Option<&Type>, result: Type) -> Type {
    match enclosing {
        Some(outer @ (Type::Parameterized(..) | Type::Member(..))) => {
            Type::Member(Box::new(outer.clone()), Box::new(result))
        }
        _ => result,
    }
}

pub(super) fn diamond(
    ctx: &Context<'_, '_>,
    owner: &Class,
    enclosing: Option<&Type>,
    target: Option<&Type>,
    inputs: &InvocationArgs,
    anonymous: bool,
) -> Result<Option<Diamond>> {
    let args = &inputs.values;
    let compute = || diamond_uncached(ctx, owner, enclosing, target, inputs, anonymous).transpose();
    if args.is_empty() {
        return compute();
    }
    let key = ctx.memo_key(
        args.as_ptr() as usize,
        &format!("diamond {} {anonymous}", owner.name),
        &[enclosing, target],
    );
    let probes = ctx.probes.get_or_init(Default::default);
    if let Some(cached) = probes.borrow().diamonds.get(&key) {
        return cached.clone();
    }
    let result = compute();
    probes.borrow_mut().diamonds.insert(key, result.clone());
    result
}

fn diamond_applicable(
    ctx: &Context<'_, '_>,
    owner: &Class,
    ctor: &Method,
    enclosing: Option<&Type>,
    args: &[Expr],
    phase: Phase,
) -> Option<bool> {
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.applicability_only = true;
    solver.infer_captures = true;
    let mut sig = solver.constructor_type(owner, Some(ctor), enclosing)?;
    if phase == Phase::Varargs {
        calls::expand_varargs(&mut sig.params, args.len())?;
    }
    if sig.params.len() != args.len() {
        return None;
    }
    // Resolution is left to the diamond's own instantiation, which knows uninferred defaults.
    arguments_applicable(ctx, solver, args, &sig.params, phase, false)
}

fn diamond_uncached(
    ctx: &Context<'_, '_>,
    owner: &Class,
    enclosing: Option<&Type>,
    target: Option<&Type>,
    inputs: &InvocationArgs,
    anonymous: bool,
) -> Option<Result<Diamond>> {
    let args = &inputs.values;
    if owner.flags & INTERFACE != 0 && args.is_empty() {
        if target.is_none() && ctx.probing_types {
            return None;
        }
        let infer = |target: Option<&Type>| {
            let mut solver = Solver::new(ctx.classes);
            let result = solver.constructor_type(owner, None, enclosing)?.result;
            if let Some(target) = target {
                solver.compatible(&result, target).ok()?;
            }
            Some(Diamond {
                ty: Solver::apply(&result, &solver.solve()?),
                constructor: None,
            })
        };
        return target
            .and_then(|t| infer(Some(t)))
            .or_else(|| infer(None))
            .map(Ok);
    }
    let accessible = |ctor: &Method| {
        anonymous && ctor.flags & PROTECTED != 0
            || ctx
                .classes
                .member_accessible(ctx.class, owner, ctor.flags & !PROTECTED)
                .unwrap_or(false)
    };
    let mut only_bound_failures = true;
    let mut failed_solver = None;
    let defaults = |index: usize, known: &[Option<Type>]| {
        generics::uninferred_diamond(
            ctx.classes,
            owner,
            enclosing,
            &owner.methods[index],
            inputs.offset,
            known,
        )
    };

    for expand in [false, true] {
        let mut candidates = vec![];
        for (index, ctor) in owner
            .methods
            .iter()
            .enumerate()
            .filter(|(_, m)| m.name == "<init>")
        {
            let arity = ctor.params.len() - generics::hidden_parameters(owner, ctor);
            let matches = if expand {
                ctor.flags & VARARGS != 0 && args.len() + 1 >= arity
            } else {
                args.len() == arity
            };
            if !matches || !accessible(ctor) {
                continue;
            }
            let mut solver = Solver::new(ctx.classes);
            let mut sig = solver.constructor_type(owner, Some(ctor), enclosing)?;
            if expand {
                calls::expand_varargs(&mut sig.params, args.len())?;
            }
            let mut applicable = true;
            let mut bound_error = None;
            for (i, (arg, p)) in args.iter().zip(&sig.params).enumerate() {
                let compatible = (!matches!(arg, Expr::Null) || p.reference())
                    && if poly(arg) {
                        !matches!(p, Type::Array(_))
                    } else {
                        solver.argument(ctx, arg, p).is_some()
                    };
                if !compatible {
                    applicable = false;
                    if let Some(error) = solver.failure.take() {
                        bound_error.get_or_insert(error);
                        continue;
                    }
                    // A non-array argument can only use a varargs constructor in expanded form.
                    let expanded_only = !expand
                        && ctor.flags & VARARGS != 0
                        && i + 1 == arity
                        && ctx.evidence(arg).is_some_and(|a| {
                            matches!(a, Type::Object(_) | Type::Parameterized(..)) || !a.reference()
                        });
                    if !expanded_only {
                        only_bound_failures = false;
                    }
                    break;
                }
            }
            // JLS 15.9.3: the constructor is applicable as a generic method of the class and
            // constructor type parameters, so arguments not pertinent to applicability only need
            // to be potentially compatible.
            let phase = if expand { Phase::Varargs } else { Phase::Loose };
            match diamond_applicable(ctx, owner, ctor, enclosing, args, phase) {
                Some(false) => applicable = false,
                Some(true) if !applicable => {
                    applicable = true;
                    bound_error = None;
                }
                _ => {}
            }
            if applicable
                && args.is_empty()
                && let Err(index) = solver.validate_uninferred_uppers(inputs.offset)
            {
                let var = &mut *solver.vars[index];
                var.upper[var.declared_upper_count..].reverse();
                applicable = false;
                bound_error = Some((index, Bound::Upper, Bound::Upper));
            }
            if applicable {
                candidates.push((index, solver, sig));
            } else if let Some(error) = bound_error {
                solver.failure = Some(error);
                failed_solver.get_or_insert(solver);
            }
        }
        if candidates.len() > 1 {
            candidates.retain(|(index, solver, sig)| {
                let mut attempt = solver.clone();
                let applicable = attempt
                    .diamond_solution(ctx, args, sig, |known| defaults(*index, known))
                    .is_some();
                if !applicable {
                    // A speculative instantiation can fail even when the arguments are compatible.
                    only_bound_failures = false;
                }
                applicable
            });
        }
        if candidates.is_empty() {
            continue;
        }
        if candidates.len() > 1 && !expand {
            let strict = |sig: &MethodType| {
                args.iter().zip(&sig.params).all(|(arg, p)| {
                    poly(arg)
                        || ctx
                            .evidence(arg)
                            .is_some_and(|a| a.reference() == p.reference())
                })
            };
            if candidates.iter().any(|(_, _, sig)| strict(sig)) {
                candidates.retain(|(_, _, sig)| strict(sig));
            }
        }
        let maximal = calls::maximally_specific(&candidates, |a, b| {
            Ok(diamond_more_specific(
                ctx,
                owner,
                enclosing,
                &owner.methods[a.0],
                &owner.methods[b.0],
                args,
                expand,
                |known| defaults(b.0, known),
            )
            .unwrap_or(false))
        })
        .ok()?;
        let ambiguous = match maximal.as_slice() {
            [.., first, second] => Some((candidates[*first].0, candidates[*second].0)),
            _ => None,
        };
        let (index, mut solver, sig) = candidates.swap_remove(maximal[0]);
        let raw = anonymous && solver.unchecked;
        let unchecked = !anonymous && solver.unchecked;
        let contextual = target.filter(|_| !raw).and_then(|target| {
            let mut attempt = solver.clone();
            let qualified;
            let result = if matches!(target, Type::Member(..)) && enclosing.is_some() {
                qualified = qualify_diamond(enclosing, sig.result.clone());
                &qualified
            } else {
                &sig.result
            };
            attempt.compatible(result, target).ok()?;
            attempt
                .diamond_solution(ctx, args, &sig, |known| defaults(index, known))
                .map(|values| (values, attempt.unchecked))
        });
        let mut checked = solver.clone();
        let standalone = || {
            solver
                .diamond_solution(ctx, args, &sig, |known| defaults(index, known))
                .map(|values| (values, solver.unchecked))
        };
        let Some((values, solved_unchecked)) = contextual.or_else(standalone) else {
            if let Some(message) = stuck_lambda_failure(ctx, owner, &owner.methods[index], args, &sig, &mut checked) {
                return Some(Err(message));
            }
            only_bound_failures = false;
            continue;
        };
        // A poly argument can make a declared bound hold only by unchecked conversion.
        let unchecked = unchecked
            || !anonymous
                && (solved_unchecked
                    || solver.vars.iter().zip(&values).any(|(var, value)| {
                        var.upper[..var.declared_upper_count].iter().any(|bound| {
                            let bound = Solver::apply(bound, &values);
                            proper(value)
                                && proper(&bound)
                                && Solver::new(ctx.classes).subtype(value, &bound).is_err()
                                && conversions::unchecked_bound(ctx.classes, value, &bound)
                                    == Some(true)
                        })
                    }));
        let ty = if raw {
            sig.result.erased()
        } else {
            Solver::apply(&sig.result, &values)
        };
        return Some(Ok(Diamond {
            ty,
            constructor: Some(DiamondConstructor {
                index,
                ambiguous,
                varargs: expand,
                unchecked_params: raw.then(|| {
                    sig.params
                        .iter()
                        .map(|p| Solver::apply(p, &values))
                        .collect()
                }),
                unchecked,
            }),
        }));
    }
    if only_bound_failures && let Some(solver) = failed_solver {
        let name = crate::diagnostics::TypePrinter::new(ctx.classes).class_name(&owner.name);
        let diamond = format!("(compiler.misc.diamond: {name})");
        return Some(Err(
            if owner
                .methods
                .iter()
                .filter(|m| m.name == "<init>")
                .nth(1)
                .is_some()
            {
                format!("compiler.err.cant.apply.diamond: {diamond}, null")
            } else {
                let reason = solver.failure_message()?;
                format!("compiler.err.cant.apply.diamond.1: {diamond}, {reason}")
            },
        ));
    }
    None
}

/// javac resolves the constructor when only implicit lambdas against bare variables fail; the
/// check phase then finds a non-functional instantiation.
fn stuck_lambda_failure(
    ctx: &Context<'_, '_>,
    owner: &Class,
    ctor: &Method,
    args: &[Expr],
    sig: &MethodType,
    solver: &mut Solver<'_, '_, '_>,
) -> Option<String> {
    let var = args.iter().zip(&sig.params).find_map(|(arg, p)| {
        matches!(arg, Expr::Lambda(l) if l.explicit_types.is_empty() && !l.params.is_empty())
            .then(|| ivar(p))
            .flatten()
    })?;
    let values = solver.solve()?;
    let value = values.get(var)?;
    let name = value.class_name()?;
    if ctx.classes.get(&name).ok()?.flags & INTERFACE != 0 {
        return None;
    }
    let mut names = vec![];
    for signature in [owner.signature.as_deref(), ctor.binary_signature.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some((formals, _)) = formals(signature) {
            names.extend(formals.iter().map(|(n, _)| n.to_string()));
        }
    }
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes);
    let diamond = printer.class_name(&owner.name);
    Some(format!(
        "compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1: (compiler.misc.diamond: {diamond}), (compiler.misc.infer.no.conforming.assignment.exists: {}, (compiler.misc.not.a.functional.intf: {})))",
        names.join(","),
        printer.print(value)
    ))
}

fn diamond_more_specific(
    ctx: &Context<'_, '_>,
    owner: &Class,
    enclosing: Option<&Type>,
    left: &Method,
    right: &Method,
    args: &[Expr],
    expand: bool,
    uninferred: impl Fn(&[Option<Type>]) -> Option<Vec<Type>>,
) -> Option<bool> {
    let classes = ctx.classes;
    let receiver = match enclosing {
        Some(outer) => Type::Member(outer.clone().into(), owner.declaration_type().into()),
        None => owner.declaration_type(),
    };
    let mut left = generics::member_signature(classes, owner, &receiver, left)
        .ok()?
        .map(|(params, _)| params)
        .unwrap_or_else(|| {
            left.params
                .iter()
                .skip(generics::hidden_parameters(owner, left))
                .map(|(_, t)| t.clone())
                .collect()
        });
    if expand {
        calls::expand_varargs(&mut left, args.len())?;
    }
    let mut solver = Solver::new(classes);
    let mut params = solver
        .constructor_type(owner, Some(right), enclosing)?
        .params;
    if expand {
        calls::expand_varargs(&mut params, left.len())?;
    } else if left.len() != params.len() {
        return None;
    }
    solver.parameters_more_specific(ctx, &left, &params, Some(args), |s| {
        s.solve_diamond(uninferred).is_some()
    })
}

/// The constructors of `owner` that a diamond allocation with `arity` arguments
/// can select, or `None` when a variable-arity constructor might apply.
fn diamond_constructors(owner: &Class, arity: usize) -> Option<Vec<usize>> {
    let mut found = vec![];
    for (index, ctor) in owner
        .methods
        .iter()
        .enumerate()
        .filter(|(_, m)| m.name == "<init>")
    {
        let declared = ctor.params.len() - generics::hidden_parameters(owner, ctor);
        if ctor.flags & VARARGS != 0 {
            if arity + 1 >= declared {
                return None;
            }
        } else if declared == arity {
            found.push(index);
        }
    }
    Some(found)
}

fn lifted_constructor(
    ctx: &Context<'_, '_>,
    owner: &Class,
    enclosing: Option<&Type>,
    inputs: &InvocationArgs,
    anonymous: bool,
    candidates: &[usize],
) -> Option<Option<DiamondConstructor>> {
    match candidates {
        [index] => Some(Some(DiamondConstructor {
            index: *index,
            ambiguous: None,
            varargs: false,
            unchecked_params: None,
            unchecked: false,
        })),
        [] if owner.flags & INTERFACE != 0 && inputs.values.is_empty() => Some(None),
        _ => {
            let selected = diamond(ctx, owner, enclosing, None, inputs, anonymous)
                .ok()??
                .constructor?;
            selected.ambiguous.is_none().then_some(Some(selected))
        }
    }
}

impl<'e> Solver<'_, '_, 'e> {
    fn diamond_solution(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        sig: &MethodType,
        uninferred: impl Fn(&[Option<Type>]) -> Option<Vec<Type>>,
    ) -> Option<Vec<Type>> {
        // JLS 18.5.2.2: the functional arguments in dependency order.
        let nodes = args
            .iter()
            .zip(&sig.params)
            .filter(|(arg, _)| poly(arg))
            .map(|(arg, param)| Deferred::outer(arg, param))
            .collect();
        let failed = self.reduce_nodes(ctx, nodes, &BranchScopes::default())?;
        if !failed.is_empty() {
            return None;
        }
        self.solve_diamond(uninferred)
    }

    /// Replace mutually dependent upper bounds in reverse declaration order.
    /// A fresh variable keeps its provisional bounds until its own GLB is known.
    fn validate_uninferred_uppers(&self, site: usize) -> std::result::Result<(), usize> {
        if !self
            .vars
            .iter()
            .any(|v| v.upper.iter().filter_map(ivar).nth(1).is_some())
        {
            return Ok(());
        }
        let mut attempt = self.clone();
        if attempt.solve().is_some() {
            return Ok(());
        }
        let mut fresh: Vec<_> = self
            .vars
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let name = format!("{}{site}.{i}.{}", crate::syntax::FRESH_VARIABLE, v.name);
                Some(Type::Variable(
                    name,
                    Type::from_bounds(v.upper.to_vec()).into(),
                ))
            })
            .collect();
        for i in (0..fresh.len()).rev() {
            let bounds = self.vars[i]
                .upper
                .iter()
                .map(|u| substitute(u, &fresh))
                .collect();
            let upper = generics::glb(self.classes, bounds).ok_or(i)?;
            if let Some(Type::Variable(_, bound)) = &mut fresh[i] {
                *bound = upper.into();
            }
        }
        Ok(())
    }

    fn solve_diamond(
        &mut self,
        uninferred: impl Fn(&[Option<Type>]) -> Option<Vec<Type>>,
    ) -> Option<Vec<Type>> {
        if !self.vars.iter().any(|v| v.upper.iter().any(|u| !proper(u))) {
            return self.solve();
        }
        let mut attempt = self.clone();
        if let Some(values) = attempt.solve() {
            return Some(values);
        }
        // Fresh variables already satisfy their declarations. Check the additional
        // constraints from the target type or from comparing two constructors.
        let unresolved = vec![None; self.vars.len()];
        let mut values = uninferred(&unresolved)?;
        if values.len() != self.vars.len() {
            return None;
        }
        let known: Vec<_> = self
            .vars
            .iter()
            .enumerate()
            .map(|(i, v)| {
                (v.eq.iter().chain(&v.lower).any(proper)
                    || v.upper[v.declared_upper_count..]
                        .iter()
                        .any(|u| proper(u) && !self.assignable(&values[i], u)))
                .then(|| self.candidate(i, &unresolved))
                .flatten()
            })
            .collect();
        if known.iter().any(Option::is_some) {
            values = uninferred(&known)?;
        }
        let valid = self
            .vars
            .iter()
            .zip(&values)
            .zip(&known)
            .all(|((var, t), fixed)| {
                let first_upper = if fixed.is_some() {
                    0
                } else {
                    var.declared_upper_count
                };
                var.eq
                    .iter()
                    .all(|e| same_type_reference(&Solver::apply(e, &values), t))
                    && var
                        .lower
                        .iter()
                        .all(|l| self.assignable(&Solver::apply(l, &values), t))
                    && var.upper[first_upper..]
                        .iter()
                        .all(|u| self.assignable(t, &Solver::apply(u, &values)))
            });
        valid.then_some(values)
    }

    /// The diamond-like inference of a constructor reference, by fixed arity first, then by
    /// variable arity.
    fn reference_constructor(
        &self,
        owner: &Class,
        method: &Method,
        params: &[Type],
    ) -> Option<(Self, MethodType)> {
        let mut attempt = self.clone();
        let constructor = attempt.constructor_type(owner, Some(method), None)?;
        if constructor.params.len() == params.len()
            && params
                .iter()
                .zip(&constructor.params)
                .all(|(a, p)| attempt.argument_compatible(a, p).is_ok())
        {
            return Some((attempt, constructor));
        }
        if method.flags & VARARGS == 0 {
            return None;
        }
        let mut attempt = self.clone();
        let constructor = attempt.constructor_type(owner, Some(method), None)?;
        let mut expanded = constructor.params.clone();
        calls::expand_varargs(&mut expanded, params.len())?;
        params
            .iter()
            .zip(&expanded)
            .all(|(a, p)| attempt.argument_compatible(a, p).is_ok())
            .then_some((attempt, constructor))
    }

    /// Introduces inference variables for the type parameters of `owner` and of
    /// `ctor`, viewed as a generic method returning `owner<P1..Pn>` (JLS 15.9.3),
    /// and returns its parameter types and that class type.
    fn constructor_type(
        &mut self,
        owner: &Class,
        ctor: Option<&Method>,
        enclosing: Option<&Type>,
    ) -> Option<MethodType> {
        let (class_formals, _) = formals(owner.signature.as_deref()?)?;
        let outer_vars = match enclosing {
            Some(t) => {
                generics::bindings(self.classes, self.classes.get(&t.class_name()?).ok()?, t)
                    .ok()?
            }
            None => Bindings::default(),
        };
        let class_vars = self.fresh(
            &class_formals,
            &outer_vars,
            owner.erroneous_formals(None),
            &generics::ScopedBounds::default(),
        )?;
        // ClassReader marks class parameters thrown by any member. MemberEnter only marks method parameters.
        for name in &owner.binary_throws_parameters {
            if let Some(var) = class_vars.get(name.as_str()) {
                self.mark_throws(var);
            }
        }
        let result = Type::Parameterized(
            owner.name.clone(),
            class_formals
                .iter()
                .map(|(n, _)| class_vars[n].clone())
                .collect(),
        );
        let mut params = vec![];
        let mut thrown = vec![];
        if let Some(ctor) = ctor
            && let Some(sig) = ctor.binary_signature.as_deref()
        {
            let (own, signature) = formals(sig).unwrap_or((vec![], sig));
            let first_ctor_var = self.vars.len();
            let vars = self.fresh(
                &own,
                &class_vars,
                owner.erroneous_formals(Some(ctor)),
                &generics::ScopedBounds::from_site(owner, ctor, || {
                    Some(qualify_diamond(enclosing, result.clone()))
                }),
            )?;
            let (mut rest, output) = signature.strip_prefix('(')?.split_once(')')?;
            while !rest.is_empty() {
                params.push(ty(&mut rest, &vars)?);
            }
            for mut exception in output.split('^').skip(1) {
                let t = ty(&mut exception, &vars)?;
                if ivar(&t).is_some_and(|i| i >= first_ctor_var) {
                    self.mark_throws(&t);
                }
                thrown.push(t);
            }
        } else if let Some(ctor) = ctor {
            let hidden = generics::hidden_parameters(owner, ctor);
            for (_, t) in &ctor.params[hidden..] {
                params.push(map_variables(t, &|name, _| class_vars.get(name).cloned()));
            }
        }
        Some(MethodType {
            params,
            result,
            thrown,
        })
    }

    /// Adds the inference variables and argument constraints of a nested diamond
    /// allocation, returning its class type in terms of those variables.
    /// A returned diamond whose arguments include poly invocations: their variables join
    /// this bound set, unless they defer callbacks that need the lambda's scope. The
    /// constructor is the one applicable with the nested calls' variables (JLS 15.9.3).
    fn lift_returned_diamond(&mut self, ctx: &Context<'_, '_>, e: &'e Expr) -> Option<Type> {
        let allocation = ctx.diamond_allocation(e).filter(|a| !a.anonymous)?;
        let arity = allocation.inputs.values.len();
        let mut found = vec![];
        for index in diamond_constructors(allocation.owner, arity)? {
            let mut attempt = self.clone();
            let selected = Some(DiamondConstructor {
                index,
                ambiguous: None,
                varargs: false,
                unchecked_params: None,
                unchecked: false,
            });
            if let Some(lifted) = attempt.lift_diamond_with(ctx, &allocation, selected)
                && attempt.deferred.len() == self.deferred.len()
            {
                found.push((attempt, lifted));
            }
        }
        let [(attempt, lifted)] = <[_; 1]>::try_from(found).ok()?;
        *self = attempt;
        Some(lifted)
    }

    fn lift_diamond(
        &mut self,
        ctx: &Context<'_, '_>,
        allocation: &DiamondAllocation<'_, 'e>,
    ) -> Option<Type> {
        let owner = allocation.owner;
        let args = &allocation.inputs.values;
        let enclosing = allocation.enclosing.as_ref();
        let candidates = diamond_constructors(owner, args.len()).unwrap_or_default();
        let selected = lifted_constructor(
            ctx,
            owner,
            enclosing,
            allocation.inputs,
            allocation.anonymous,
            &candidates,
        )?;
        self.lift_diamond_with(ctx, allocation, selected)
    }

    fn lift_diamond_with(
        &mut self,
        ctx: &Context<'_, '_>,
        allocation: &DiamondAllocation<'_, 'e>,
        selected: Option<DiamondConstructor>,
    ) -> Option<Type> {
        let owner = allocation.owner;
        let args = &allocation.inputs.values;
        let enclosing = allocation.enclosing.as_ref();
        let first = self.vars.len();
        let MethodType {
            mut params,
            result: class_type,
            ..
        } = self.constructor_type(
            owner,
            selected.as_ref().map(|c| &owner.methods[c.index]),
            enclosing,
        )?;
        for variable in &mut self.vars[first..] {
            variable.diamond_parameter = true;
        }
        if selected.is_some_and(|c| c.varargs) {
            calls::expand_varargs(&mut params, args.len())?;
            params.truncate(args.len());
        }
        self.lift_arguments(ctx, args, &params)?;
        Some(qualify_diamond(enclosing, class_type))
    }
}

pub(super) struct DiamondAllocation<'c, 'a> {
    pub owner: &'c Class,
    inputs: &'a InvocationArgs,
    anonymous: bool,
    enclosing: Option<Type>,
}

impl DiamondAllocation<'_, '_> {
    /// No constructor arguments and no class type parameter bounds to check.
    pub(super) fn unconstrained(&self) -> bool {
        self.inputs.values.is_empty()
            && self
                .owner
                .signature
                .as_deref()
                .and_then(crate::signature::formals)
                .is_some_and(|(parameters, _)| {
                    parameters
                        .iter()
                        .all(|(_, bounds)| bounds.iter().all(|b| *b == "Ljava/lang/Object;"))
                })
    }
}

impl Context<'_, '_> {
    pub(super) fn diamond_allocation<'a>(
        &self,
        expr: &'a Expr,
    ) -> Option<DiamondAllocation<'_, 'a>> {
        let (owner, inputs, anonymous, enclosing) = match expr {
            Expr::New(ty, args, true, _) => {
                let owner = self.classes.get(&ty.class_name()?).ok()?;
                let enclosing = match ty {
                    Type::Member(outer, _) => Some((**outer).clone()),
                    _ => None,
                };
                (owner, &**args, false, enclosing)
            }
            Expr::MemberNew(base, new) => {
                new.args.diamond?;
                let receiver =
                    generics::capture_conversion(self.classes, self.evidence(base)?, base);
                let name = self
                    .classes
                    .member_type(&receiver.class_name()?, &new.member)
                    .ok()??;
                let owner = self.classes.get(&name).ok()?;
                let outer =
                    generics::as_super(self.classes, &receiver, owner.outer_instance()?).ok()??;
                (owner, &new.args, new.anonymous.is_some(), Some(outer))
            }
            Expr::Anonymous(name, args) => {
                args.diamond?;
                let class = self.classes.get(name).ok()?;
                let enclosing = class.anonymous.as_ref()?.diamond_outer.as_deref().cloned();
                (
                    self.classes.get(class.anonymous_parent()).ok()?,
                    &**args,
                    true,
                    enclosing,
                )
            }
            _ => return None,
        };
        Some(DiamondAllocation {
            owner,
            inputs,
            anonymous,
            enclosing,
        })
    }

    pub(super) fn diagnostic_standalone_type(&self, arg: &Expr) -> Option<Type> {
        if let Expr::Call(_, _, _, _, Some(site)) = arg
            && !self.standalone_call(arg).ok()?
        {
            let ty = self.type_probe(&mut Pool::default()).expr(arg).ok()?;
            return Some(generics::capture_at(self.classes, ty, site.arguments));
        }
        let allocation = self.diamond_allocation(arg)?;
        diamond(
            self,
            allocation.owner,
            allocation.enclosing.as_ref(),
            None,
            allocation.inputs,
            allocation.anonymous,
        )
        .ok()?
        .map(|inferred| qualify_diamond(allocation.enclosing.as_ref(), inferred.ty))
    }

    pub(super) fn diamond_conversion_reason(
        &self,
        arg: &Expr,
        target: &Type,
    ) -> Option<(usize, String)> {
        let allocation = self.diamond_allocation(arg)?;
        let mut solver = Solver::new(self.classes);
        let result = solver.lift_diamond(self, &allocation)?;
        let error = solver.return_compatible(&result, target).err()?;
        let reason = solver.result_mismatch(error, &result, target, false);
        let name =
            crate::diagnostics::TypePrinter::new(self.classes).class_name(&allocation.owner.name);
        Some((
            allocation.inputs.diamond?,
            format!(
                "(compiler.misc.cant.apply.diamond.1: (compiler.misc.diamond: {name}), {reason})"
            ),
        ))
    }

    fn memo_key(
        &self,
        site: usize,
        salt: impl std::hash::Hash,
        types: &[Option<&Type>],
    ) -> (usize, u64) {
        use std::hash::{Hash, Hasher};
        let mut hasher = crate::hash::FxHasher::default();
        salt.hash(&mut hasher);
        self.method.name.hash(&mut hasher);
        for (name, ty) in self.locals.iter() {
            name.hash(&mut hasher);
            ty.hash(&mut hasher);
        }
        types.hash(&mut hasher);
        (site, hasher.finish())
    }
    fn memo(
        &self,
        site: usize,
        salt: impl std::hash::Hash,
        types: &[Option<&Type>],
        compute: impl FnOnce() -> Option<Type>,
    ) -> Option<Type> {
        let key = self.memo_key(site, salt, types);
        let probes = self.probes.get_or_init(Default::default);
        if let Some(cached) = probes.borrow().evidence.get(&key) {
            return cached.clone();
        }
        let result = compute();
        probes.borrow_mut().evidence.insert(key, result.clone());
        result
    }

    /// The type of the receiver of an invocation, which is typed standalone.
    pub(super) fn receiver_type(&self, base: &Expr) -> Option<Type> {
        self.memo(std::ptr::from_ref(base) as usize, "receiver", &[], || {
            let mut pool = Pool::default();
            self.type_probe(&mut pool).expr(base).ok()
        })
    }

    /// The standalone type of an argument expression, with `#name` placeholders for
    /// the type parameters of a generic call that its arguments leave open. Cached
    /// per expression and scope so that nested calls are not re-typed exponentially.
    pub(super) fn evidence(&self, arg: &Expr) -> Option<Type> {
        self.memo(std::ptr::from_ref(arg) as usize, "evidence", &[], || {
            let mut pool = Pool::default();
            self.type_probe(&mut pool)
                .invocation_expr(arg, CallContext::Evidence)
                .ok()
        })
    }
}
