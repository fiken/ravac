//! Constraint-based type inference following JLS chapter 18.
//!
//! Inference variables are represented as `Type::Variable` whose name starts with
//! `INFERENCE` followed by the variable's index. They never leave this module: every
//! result is substituted with the resolved instantiation before it is returned.

use super::*;

mod bounds;
use bounds::*;
mod diagnostics;
pub(super) use diagnostics::*;
mod diamond;
pub(super) use diamond::*;
mod functional;
pub(super) use functional::*;
mod memo;
pub(super) use memo::*;
mod reduce;
pub(super) use reduce::*;
mod resolve;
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
}

struct MethodType {
    params: Vec<Type>,
    result: Type,
    thrown: Vec<Type>,
}

impl<'e> Solver<'_, '_, 'e> {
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

/// Inference for a call whose argument types are known.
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
    solver.jls = true;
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
    // An implicit lambda's body is attributed against the inferred inputs, even when
    // the body itself contains an error.
    if implicit_lambda(arg)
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

impl Context<'_, '_> {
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
