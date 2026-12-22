//! Diamond inference: a class instance creation as a generic method invocation (JLS 15.9.3).

use super::*;

/// Retains constructor constraints until all arguments of the enclosing call are available.
#[derive(Clone)]
pub(in crate::compile) struct ReturnedDiamond {
    owner: String,
    enclosing: Option<Type>,
    constructor: Option<DiamondConstructor>,
    arguments: Vec<Type>,
}

impl ReturnedDiamond {
    pub(in crate::compile) fn from_expr(ctx: &Context<'_, '_>, expr: &Expr) -> Option<Self> {
        let DiamondAllocation {
            owner,
            inputs: args,
            enclosing,
            anonymous,
        } = ctx.diamond_allocation(expr)?;
        if anonymous && undenotable_outer(expr, enclosing.as_ref()) {
            return None;
        }
        let mut arguments = Vec::with_capacity(args.values.len());
        for arg in &args.values {
            if !specificity::all_results(arg, &mut |part| ctx.standalone_return(part).unwrap_or(false)) {
                return None;
            }
            let ty = ctx.evidence(arg)?;
            arguments.push(types::capture_conversion(ctx.classes, ty, arg));
        }
        let candidates = diamond_constructors(owner, args.values.len()).unwrap_or_default();
        let constructor =
            lifted_constructor(ctx, owner, enclosing.as_ref(), args, anonymous, &candidates)?;
        // An unchecked anonymous diamond has the type of its class.
        if anonymous
            && diamond(ctx, owner, enclosing.as_ref(), None, args, true)
                .is_ok_and(|d| d.and_then(|d| d.constructor).is_some_and(|c| c.unchecked_params.is_some()))
        {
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
    pub(super) fn lift(self, solver: &mut Solver<'_, '_, '_>) -> Option<Option<Type>> {
        let owner = solver.classes.get(&self.owner).ok()?;
        let before = solver.clone();
        let first = solver.vars.len();
        let mut signature = solver.constructor_type(
            owner,
            self.constructor.as_ref().map(|c| &owner.methods[c.index]),
            self.enclosing.as_ref(),
        )?;
        for variable in solver.vars.iter_mut_from(first) {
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
                    let arg = solver.lift(arg, false)?;
                    solver.argument_compatible(&arg, param).ok()
                });
        let raw = std::mem::replace(&mut solver.unchecked, unchecked);
        if compatible.is_none() {
            return Some(None);
        }
        if raw {
            // The variables of an unchecked invocation do not join the enclosing inference.
            *solver = before;
            return Some(Some(signature.result.erased()));
        }
        Some(Some(qualify_diamond(
            self.enclosing.as_ref(),
            signature.result,
        )))
    }
}

#[derive(Clone)]
pub(in crate::compile) struct Diamond {
    pub ty: Type,
    pub constructor: Option<DiamondConstructor>,
}

#[derive(Clone)]
pub(in crate::compile) struct DiamondConstructor {
    pub index: usize,
    pub ambiguous: Option<(usize, usize)>,
    pub varargs: bool,
    pub unchecked_params: Option<std::rc::Rc<[Type]>>,
    /// Applicability needed an unchecked conversion, so the allocation has the erased type.
    pub unchecked: bool,
}

pub(in crate::compile) fn qualify_diamond(enclosing: Option<&Type>, result: Type) -> Type {
    match enclosing {
        Some(outer) if outer.encloses() => {
            Type::Member(Box::new(outer.clone()), Box::new(result))
        }
        _ => result,
    }
}

pub(in crate::compile) fn diamond(
    ctx: &Context<'_, '_>,
    owner: &Class,
    enclosing: Option<&Type>,
    target: Option<&Type>,
    inputs: &InvocationArgs,
    anonymous: bool,
) -> Result<Option<Diamond>> {
    let mut result = diamond_memo(ctx, owner, enclosing, target, inputs, anonymous, false)?;
    if let Some(inferred) = &mut result
        && let Some(merged) = ctx.merged(true, Some(inputs.offset))
        && let Some((formals, _)) = owner.signature.as_deref().and_then(formals)
    {
        let formals = formals.iter().map(|(name, _)| Type::Variable((*name).into(), object().into()));
        let declared = Type::Parameterized(owner.name.clone().into(), formals.collect());
        inferred.ty = merged.apply(&declared, &inferred.ty, None);
    }
    Ok(result)
}

/// With `selection_only`, the type is not instantiated.
fn diamond_memo(
    ctx: &Context<'_, '_>,
    owner: &Class,
    enclosing: Option<&Type>,
    target: Option<&Type>,
    inputs: &InvocationArgs,
    anonymous: bool,
    selection_only: bool,
) -> Result<Option<Diamond>> {
    let args = &inputs.values;
    let compute =
        || diamond_uncached(ctx, owner, enclosing, target, inputs, anonymous, selection_only).transpose();
    if args.is_empty() {
        return compute();
    }
    let key = ctx.memo_key(
        args.as_ptr() as usize,
        &format!("diamond {} {anonymous} {selection_only} {}", owner.name, ctx.propagated(Some(inputs.offset))),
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
    solver.mark_direct_diamond(ctor, args);
    // Resolution is left to the diamond's own instantiation, which knows uninferred defaults.
    arguments_applicable(ctx, solver, args, &sig.params, phase, Resolution::Diamond)
}

fn diamond_uncached(
    ctx: &Context<'_, '_>,
    owner: &Class,
    enclosing: Option<&Type>,
    target: Option<&Type>,
    inputs: &InvocationArgs,
    anonymous: bool,
    selection_only: bool,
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
        let mut confirmed = vec![];
        for (index, ctor) in owner
            .methods
            .iter()
            .enumerate()
            .filter(|(_, m)| m.name == "<init>")
        {
            let arity = ctor.params.len() - types::hidden_parameters(owner, ctor);
            let matches = if expand {
                ctor.flags & VARARGS != 0 && args.len() + 1 >= arity
            } else {
                args.len() == arity
            };
            if !matches || !accessible(ctor) {
                continue;
            }
            let mut solver = Solver::new(ctx.classes);
            solver.jls = true;
            if ctor.generic() {
                solver.fresh_prefix = Some(super::fresh_prefix(""));
            }
            let mut sig = solver.constructor_type(owner, Some(ctor), enclosing)?;
            solver.mark_direct_diamond(ctor, args);
            if expand {
                calls::expand_varargs(&mut sig.params, args.len())?;
            }
            let declared = solver.clone();
            let mut applicable = true;
            let mut bound_error = None;
            for (i, (arg, p)) in args.iter().zip(&sig.params).enumerate() {
                let compatible = (!matches!(arg, Expr::Null) || p.accepts_null())
                    && if poly(arg) {
                        !matches!(p, Type::Array(..))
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
            let fits = applicable;
            match diamond_applicable(ctx, owner, ctor, enclosing, args, phase) {
                Some(false) => applicable = false,
                Some(true) => {
                    confirmed.push(index);
                    if !applicable {
                        applicable = true;
                        bound_error = None;
                    }
                }
                None => {}
            }
            if (applicable || fits) && let Some(node) = solver.late_erasure_conflict(ctx, &declared, args, &sig.params) {
                solver = node;
                applicable = false;
                bound_error = solver.failure;
            }
            if applicable
                && args.is_empty()
                && let Err(index) = solver.validate_uninferred_uppers(inputs.offset)
            {
                let var = &mut *solver.vars[index];
                var.upper.reverse_from(var.declared_upper_count);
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
        if candidates.len() > 1 && !selection_only {
            let solvable: Vec<bool> = candidates
                .iter()
                .map(|(index, solver, sig)| {
                    let mut attempt = solver.clone();
                    attempt
                        .applicable_diamond(ctx, args, sig, |known| defaults(*index, known))
                        .is_some()
                })
                .collect();
            // A speculative instantiation can fail even when the arguments are compatible.
            only_bound_failures &= solvable.iter().all(|&s| s);
            // Applicable constructors end the phases even if only the target can determine their
            // type arguments (JLS 15.12.2).
            if solvable.contains(&true) {
                let mut solvable = solvable.into_iter();
                candidates.retain(|_| solvable.next() == Some(true));
            }
        }
        if candidates.is_empty() {
            continue;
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
        // javac's ambiguityError prefers a constructor without the CLASH flag of a reported
        // erasure clash.
        let unclashed = |i: &usize| ctx.classes.duplicate_method(owner, &owner.methods[candidates[*i].0]).is_none();
        let maximal = if maximal.len() > 1 && !anonymous && maximal.iter().any(unclashed) {
            maximal.into_iter().filter(unclashed).collect()
        } else {
            maximal
        };
        let ambiguous = match maximal.as_slice() {
            [.., first, second] => Some((candidates[*first].0, candidates[*second].0)),
            _ => None,
        };
        let (index, mut solver, sig) = candidates.swap_remove(maximal[0]);
        if selection_only {
            return Some(Ok(Diamond {
                ty: sig.result,
                constructor: Some(DiamondConstructor {
                    index,
                    ambiguous,
                    varargs: expand,
                    unchecked_params: None,
                    unchecked: false,
                }),
            }));
        }
        // javac checks these callbacks before the target joins, and an unchecked invocation
        // ignores the target (JLS 18.5.2.1).
        let unchecked_callback = args
            .iter()
            .zip(&sig.params)
            .any(|(arg, param)| poly(arg) && solver.ready_unchecked_callback(ctx, arg, param));
        let target = target.filter(|_| !(unchecked_callback || solver.unchecked));
        let recursive = solver.vars.iter().enumerate().any(|(i, v)| v.recursive_upper(i));
        let use_fresh = |attempt: &mut Solver<'_, '_, '_>| {
            attempt.fresh_prefix.get_or_insert_with(|| super::fresh_prefix(""));
            // A nested call solves the node too, where a callback is only checked later.
            attempt.strict_nodes = !args.iter().any(poly);
        };
        let contextual = |fresh: bool| {
            let target = target?;
            let mut attempt = solver.clone();
            if fresh {
                use_fresh(&mut attempt);
            }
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
        };
        // A callback's input can require an instantiation within both a recursive bound and a
        // wildcard target, which only a fresh variable has (JLS 18.4).
        let contextual = contextual(false).or_else(|| recursive.then(|| contextual(true)).flatten());
        let mut checked = solver.clone();
        // A stuck callback is only checked after the target, so it cannot excuse a mismatch.
        let directly_unchecked = solver.unchecked;
        let standalone = || {
            solver
                .diamond_solution(ctx, args, &sig, |known| defaults(index, known))
                .map(|values| (values, solver.unchecked))
        };
        let uninferred = || {
            let mut attempt = (recursive && target.is_none()).then(|| checked.clone())?;
            use_fresh(&mut attempt);
            let values = attempt.diamond_solution(ctx, args, &sig, |known| defaults(index, known))?;
            Some((values, attempt.unchecked))
        };
        // A deferred lambda may need a fresh recursive input to resolve calls in
        // its body. If its result contributes no inference constraints, instantiate
        // the inputs first and let the normal constructor check type the body.
        let fallback = || {
            if !args.iter().any(implicit_lambda)
                || !checked.vars.iter().enumerate().any(|(i, v)| v.recursive_upper(i))
            {
                return None;
            }
            for (arg, param) in args.iter().zip(&sig.params).filter(|(arg, _)| poly(arg)) {
                if !implicit_lambda(arg) || !proper(&ctx.functional_signature(param).ok()?.2) {
                    return None;
                }
            }
            let mut attempt = checked.clone();
            if let Some(target) = target {
                attempt.compatible(&sig.result, target).ok()?;
            }
            attempt.solve_diamond(|known| defaults(index, known))
                .map(|values| (values, attempt.unchecked))
        };
        let matched = contextual.is_some();
        let Some((values, solved_unchecked)) = contextual.or_else(standalone).or_else(fallback).or_else(uninferred) else {
            if ambiguous.is_some() {
                // javac reports the ambiguity and goes on with the first constructor.
                return Some(Ok(Diamond {
                    ty: Type::Error(None),
                    constructor: Some(DiamondConstructor {
                        index,
                        ambiguous,
                        varargs: expand,
                        unchecked_params: None,
                        unchecked: false,
                    }),
                }));
            }
            if solver.diamond_retry
                && matches!(solver.failure, Some((_, Bound::Upper, Bound::Upper)))
                && let Some(reason) = solver.failure_message()
            {
                let name = crate::diagnostics::TypePrinter::new(ctx.classes).class_name(&owner.name);
                return Some(Err(format!(
                    "compiler.err.cant.apply.diamond.1: (compiler.misc.diamond: {name}), {reason}"
                )));
            }
            if let Some(message) = stuck_lambda_failure(ctx, owner, &owner.methods[index], args, &sig, &mut checked) {
                return Some(Err(message));
            }
            // Without a target to determine it, an applicable constructor still ends the phases.
            if confirmed.contains(&index) {
                if !anonymous && target.is_none_or(|target| checked.compatible(&sig.result, target).is_ok())
                    && let Some(message) = callback_failure(ctx, owner, args, &sig, &mut checked)
                {
                    return Some(Err(message));
                }
                if target.is_none() {
                    return None;
                }
            }
            only_bound_failures = false;
            continue;
        };
        // A stuck callback of a nested call is too late to make even that call unchecked.
        let own_callback = args.iter().any(|arg| poly(arg) || functional_branch(arg));
        let solved_unchecked = solved_unchecked && own_callback && (matched || target.is_none());
        for (arg, param) in args.iter().zip(&sig.params) {
            if let Expr::MethodReference(base, name, _, _) = arg
                && ctx.inexact_reference(base, name)
                && let Ok((_, inputs, _)) = ctx.functional_signature(param)
            {
                let indices = input_variables(&inputs);
                let partial = crate::syntax::map_inference(param, &mut |i| {
                    indices
                        .contains(&(i as usize))
                        .then(|| values[i as usize].clone())
                });
                if !indices.is_empty()
                    && !proper(&partial)
                    && checked.ill_formed_target(ctx, &partial, true)
                {
                    let diamond = ctx.classes.symbol_name(&owner.name);
                    let names = checked
                        .vars
                        .iter()
                        .map(|v| v.name.as_str())
                        .collect::<Vec<_>>()
                        .join(",");
                    let formal = checked.show(&partial);
                    return Some(Err(format!(
                        "compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1: (compiler.misc.diamond: {diamond}), (compiler.misc.infer.no.conforming.assignment.exists: {names}, (compiler.misc.no.suitable.functional.intf.inst: {formal})))"
                    )));
                }
            }
        }
        // A poly argument can make a declared bound hold only by unchecked conversion.
        // So can a reference to a method whose raw result fits only the inferred parameter.
        // javac checks a stuck callback of a propagated diamond with the enclosing call.
        let propagated = !anonymous && ctx.propagated(Some(inputs.offset));
        let unchecked_reference = || {
            args.iter().zip(&sig.params).any(|(arg, param)| {
                if propagated && ctx.functional_signature(param).is_ok_and(|(_, inputs, _)| !inputs.iter().all(proper)) {
                    return false;
                }
                let Ok((_, inputs, result)) =
                    ctx.functional_signature(&Solver::apply(param, &values))
                else {
                    return false;
                };
                let mut unchecked = false;
                specificity::all_results(arg, &mut |part| {
                    if let Expr::MethodReference(base, name, site, types) = part
                        && let Ok(output) = ctx.reference_return_type(
                            base,
                            name,
                            *site,
                            types.as_deref().and_then(InvocationTypes::explicit),
                            &inputs,
                            &result,
                        )
                    {
                        unchecked |= types::unchecked_warning(ctx.classes, &output, &result)
                            .unwrap_or(false);
                    }
                    true
                });
                unchecked
            })
        };
        let unchecked = directly_unchecked
            || solved_unchecked && !propagated
            || unchecked_callback
            || unchecked_reference()
            || solver.vars.iter().zip(&values).any(|(var, value)| {
                var.upper.iter().take(var.declared_upper_count).any(|bound| {
                    let bound = Solver::apply(bound, &values);
                    proper(value)
                        && proper(&bound)
                        && Solver::new(ctx.classes).subtype(value, &bound).is_err()
                        && types::unchecked_bound(ctx.classes, value, &bound) == Some(true)
                })
            });
        let raw = anonymous && unchecked;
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

/// Why the check phase rejects the callbacks of an applicable constructor.
fn callback_failure(
    ctx: &Context<'_, '_>,
    owner: &Class,
    args: &[Expr],
    sig: &MethodType,
    solver: &mut Solver<'_, '_, '_>,
) -> Option<String> {
    let callbacks: Vec<_> = args.iter().zip(&sig.params).filter(|(arg, _)| poly(arg)).collect();
    let reason = callback_bound_failure(ctx, &callbacks, solver.clone())
        .or_else(|| stuck_result_failure(ctx, &callbacks, solver))?;
    let diamond = crate::diagnostics::TypePrinter::new(ctx.classes).class_name(&owner.name);
    Some(format!(
        "compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1: (compiler.misc.diamond: {diamond}), {reason})"
    ))
}

/// The bounds that the results of callbacks with known inputs break.
fn callback_bound_failure<'e>(
    ctx: &Context<'_, '_>, callbacks: &[(&'e Expr, &Type)], mut solver: Solver<'_, '_, 'e>,
) -> Option<String> {
    let known = |formal| ctx.functional_signature(formal).is_ok_and(|(_, inputs, _)| inputs.iter().all(proper));
    if callbacks.is_empty() || !callbacks.iter().all(|(_, formal)| known(formal)) {
        return None;
    }
    solver.branch_failures = true;
    let nodes = callbacks.iter().map(|(arg, formal)| Deferred::outer(arg, formal)).collect();
    let failed = solver.reduce_nodes_until_failure(ctx, nodes, &BranchScopes::default(), true);
    if failed.is_some_and(|failed| failed.is_empty()) && solver.solve().is_some() {
        return None;
    }
    solver.failure_message()
}

/// A stuck lambda's inputs are instantiated before its result is checked.
fn stuck_result_failure(
    ctx: &Context<'_, '_>, callbacks: &[(&Expr, &Type)], solver: &mut Solver<'_, '_, '_>,
) -> Option<String> {
    let [(arg @ Expr::Lambda(lambda), formal)] = callbacks else { return None };
    if !implicit_lambda(arg) {
        return None;
    }
    let (_, inputs, result) = ctx.functional_signature(formal).ok()?;
    let resolved = input_variables(&inputs);
    if resolved.is_empty() || !input_variables(&[result]).iter().all(|v| resolved.contains(v)) {
        return None;
    }
    let values = solver.solve()?;
    let formal = Solver::apply(formal, &values);
    let reason = ctx.inferred_lambda_mismatch(arg, &formal).or_else(|| ctx.lambda_branch_mismatch(lambda, &formal))?;
    let names = solver.vars.iter().map(|v| v.name.as_str()).collect::<Vec<_>>().join(",");
    Some(format!("(compiler.misc.infer.no.conforming.assignment.exists: {names}, {reason})"))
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
                .skip(types::hidden_parameters(owner, left))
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
        let declared = ctor.params.len() - types::hidden_parameters(owner, ctor);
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

fn undenotable_outer(expr: &Expr, enclosing: Option<&Type>) -> bool {
    matches!(expr, Expr::MemberNew(..)) && !enclosing.is_some_and(Type::denotable)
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

/// Like `lifted_constructor`, but the arguments need not determine the instantiation: the target
/// of the enclosing call can (JLS 15.12.2).
fn targeted_constructor(
    ctx: &Context<'_, '_>,
    allocation: &DiamondAllocation<'_, '_>,
    candidates: &[usize],
) -> Option<Option<DiamondConstructor>> {
    let DiamondAllocation {
        owner,
        inputs,
        anonymous,
        ref enclosing,
    } = *allocation;
    let enclosing = enclosing.as_ref();
    lifted_constructor(ctx, owner, enclosing, inputs, anonymous, candidates).or_else(|| {
        let selected = diamond_memo(ctx, owner, enclosing, None, inputs, anonymous, true)
            .ok()??
            .constructor?;
        selected.ambiguous.is_none().then_some(Some(selected))
    })
}

/// Whether `expr` is an allocation with ambiguous constructors, which javac does not treat as
/// erroneous.
pub(in crate::compile) fn ambiguous_allocation(ctx: &Context<'_, '_>, expr: &Expr) -> bool {
    ctx.diamond_allocation(expr).is_some_and(|a| ambiguous_constructor(ctx, &a).is_some())
}

/// An ambiguous nested allocation is reported, and javac goes on with the first constructor.
fn ambiguous_constructor(
    ctx: &Context<'_, '_>,
    allocation: &DiamondAllocation<'_, '_>,
) -> Option<Option<DiamondConstructor>> {
    let &DiamondAllocation { owner, inputs, anonymous, ref enclosing } = allocation;
    let selected = diamond(ctx, owner, enclosing.as_ref(), None, inputs, anonymous).ok()??.constructor?;
    selected.ambiguous.is_some().then_some(Some(selected))
}

impl<'e> Solver<'_, '_, 'e> {
    // A direct call can fix a class variable by a wildcard capture, as
    // in new C<>(first(xs), null). The applicability check and the
    // instantiation must agree about the identity of that capture.
    // Branches and generic constructors have additional constraints
    // from other results or from the constructor's own type variables.
    fn mark_direct_diamond(&mut self, ctor: &Method, args: &[Expr]) {
        if !ctor.generic()
            && args.iter().any(|arg| matches!(arg, Expr::Call(..)))
            && !args.iter().any(Expr::branches)
        {
            for variable in self.vars.iter_mut_from(0) {
                variable.diamond_parameter = true;
            }
        }
    }

    /// The bounds that fail while the constructor is selected, if a call in an argument only takes
    /// an erased type after that.
    fn late_erasure_conflict(
        &self, ctx: &Context<'_, '_>, declared: &Self, args: &'e [Expr], params: &[Type],
    ) -> Option<Self> {
        let mut late = self.late_erasure;
        let mut lifted = None;
        for (arg, param) in args.iter().zip(params) {
            if poly(arg) && pertinent(ctx, arg, param)
                && (matches!(arg, Expr::Lambda(_)) || ctx.has_nested_callback(arg))
            {
                let attempt = lifted.get_or_insert_with(|| self.clone());
                attempt.argument(ctx, arg, param);
                late |= attempt.late_erasure;
            }
        }
        if late & 3 == 0 {
            return None;
        }
        let mut node = declared.clone();
        node.overload_phase = true;
        let lifted = args.iter().zip(params).all(|(arg, param)| {
            poly(arg) && !pertinent(ctx, arg, param) || node.argument(ctx, arg, param).is_some()
        });
        if !lifted {
            return (self.late_erasure & 3 != 0 && node.failure.is_some()).then_some(node);
        }
        if late & 2 == 0 || node.clone().solve().is_some() {
            return None;
        }
        let own = declared.vars.len();
        let (i, _) = node.vars.iter_from(own).enumerate().find(|(i, v)| {
            v.recursive_upper(own + i)
                // The result passes through a variable of an enclosing call.
                && v.upper.iter().filter_map(ivar).any(|i| i < own)
                && v.upper.iter().filter_map(ivar).any(|i| i >= own)
        })?;
        node.failure = Some((own + i, Bound::Upper, Bound::Upper));
        Some(node)
    }

    fn diamond_solution(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        sig: &MethodType,
        uninferred: impl Fn(&[Option<Type>]) -> Option<Vec<Type>>,
    ) -> Option<Vec<Type>> {
        self.solution_with(ctx, args, sig, uninferred, false)
    }

    /// JLS 18.5.1: resolution without the arguments not pertinent to applicability.
    fn applicable_diamond(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        sig: &MethodType,
        uninferred: impl Fn(&[Option<Type>]) -> Option<Vec<Type>>,
    ) -> Option<Vec<Type>> {
        self.solution_with(ctx, args, sig, uninferred, true)
    }

    fn solution_with(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        sig: &MethodType,
        uninferred: impl Fn(&[Option<Type>]) -> Option<Vec<Type>>,
        pertinent_only: bool,
    ) -> Option<Vec<Type>> {
        let before = self.clone();
        self.reduced_diamond(ctx, args, sig, &uninferred, pertinent_only).or_else(|| {
            // A nested call with a recursive bound is instantiated with fresh variables (JLS 18.4).
            let nested = self.vars.iter().enumerate().any(|(i, v)| !v.diamond_parameter && v.recursive_upper(i));
            if before.fresh_prefix.is_some() || !nested {
                return None;
            }
            *self = before;
            self.fresh_prefix = Some(super::fresh_prefix(""));
            self.uninferred_nodes = true;
            self.diamond_retry = true;
            self.reduced_diamond(ctx, args, sig, &uninferred, pertinent_only)
        })
    }

    fn reduced_diamond(
        &mut self,
        ctx: &Context<'_, '_>,
        args: &'e [Expr],
        sig: &MethodType,
        uninferred: impl Fn(&[Option<Type>]) -> Option<Vec<Type>>,
        pertinent_only: bool,
    ) -> Option<Vec<Type>> {
        // JLS 18.5.2.2: the functional arguments in dependency order.
        let nodes = args
            .iter()
            .zip(&sig.params)
            .filter(|(arg, param)| poly(arg) && (!pertinent_only || pertinent(ctx, arg, param)))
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
                    name.into(),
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
            let upper = types::glb(self.classes, bounds).non_error().ok_or(i)?;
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
            return self.nested_lower_solution().or_else(|| self.solve());
        }
        let mut attempt = self.clone();
        if let Some(values) = attempt.solve() {
            return Some(values);
        }
        if self.diamond_retry && attempt.failure.is_some() {
            *self = attempt;
            return None;
        }
        // Fresh variables already satisfy their declarations. Check the additional
        // constraints from the target type or from comparing two constructors.
        let unresolved = vec![None; self.vars.len()];
        let mut values = uninferred(&unresolved)?;
        let declared = values.len();
        if declared > self.vars.len() {
            return None;
        }
        let known: Vec<_> = self
            .vars
            .iter()
            .take(declared)
            .enumerate()
            .map(|(i, v)| {
                (v.eq.iter().chain(&v.lower).any(proper)
                    || v.upper
                        .iter()
                        .skip(v.declared_upper_count)
                        .any(|u| proper(u) && !self.assignable(&values[i], u)))
                .then(|| self.candidate(i, &unresolved))
                .flatten()
            })
            .collect();
        if known.iter().any(Option::is_some) {
            values = uninferred(&known)?;
        }
        if declared < self.vars.len() {
            // In new C<>(emptyList()) with a List<? extends S> parameter,
            // the invocation adds a variable T with T <: S. For a single
            // upper-bounded argument use S itself, subject to all bounds
            // below. Equality, lower bounds and dependent variables need
            // joint inference and cannot be defaulted independently.
            let arg = &self.vars[declared];
            if self.vars.len() != declared + 1
                || !arg.eq.is_empty()
                || !arg.lower.is_empty()
                || !arg.upper.iter().take(arg.declared_upper_count).all(is_object)
            {
                return None;
            }
            let i = arg.upper.iter().find_map(ivar)?;
            if i >= declared || self.declared_parent(i).is_some() {
                return None;
            }
            values.push(values[i].clone());
        }
        let valid = self
            .vars
            .iter()
            .zip(&values)
            .enumerate()
            .all(|(i, (var, t))| {
                let first_upper = if i >= declared || known[i].is_some() {
                    0
                } else {
                    var.declared_upper_count
                };
                var.eq
                    .iter()
                    .all(|e| types::same_type_reference(&Solver::apply(e, &values), t))
                    && var
                        .lower
                        .iter()
                        .all(|l| self.assignable(&Solver::apply(l, &values), t))
                    && var.upper
                        .iter().skip(first_upper)
                        .all(|u| self.assignable(t, &Solver::apply(u, &values)))
            });
        valid.then_some(values)
    }

    /// The diamond-like inference of a constructor reference, by fixed arity first, then by
    /// variable arity.
    pub(super) fn reference_constructor(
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
    pub(super) fn constructor_type(
        &mut self,
        owner: &Class,
        ctor: Option<&Method>,
        enclosing: Option<&Type>,
    ) -> Option<MethodType> {
        let (class_formals, _) = formals(owner.signature.as_deref()?)?;
        let mut outer_vars = match enclosing {
            Some(outer) => types::enclosing_bindings(self.classes, owner, outer).ok()?,
            None => Bindings::default(),
        };
        types::bind_local_scope(owner, &mut outer_vars);
        let first = self.vars.len();
        let class_vars = self.fresh(
            &class_formals,
            &outer_vars,
            owner.erroneous_formals(None),
            &types::ScopedBounds::default(),
        )?;
        // ClassReader marks class parameters thrown by any member. MemberEnter only marks method parameters.
        for name in &owner.binary_throws_parameters {
            if let Some(var) = class_vars.get(name.as_str()) {
                self.mark_throws(var);
            }
        }
        let result = Type::Parameterized(
            owner.name.clone().into(),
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
                &types::ScopedBounds::from_site(owner, ctor, || {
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
            let hidden = types::hidden_parameters(owner, ctor);
            for (_, t) in &ctor.params[hidden..] {
                params.push(map_variables(t, &|name, _| class_vars.get(name).cloned()));
            }
        }
        self.mark_binary(first, owner);
        self.declare(first, owner, ctor);
        Some(MethodType {
            params,
            result,
            thrown,
        })
    }

    /// A returned diamond with poly arguments: its variables join this bound set, so the target
    /// of the enclosing call can determine them (JLS 18.5.2.1). The caller gives the deferred
    /// callbacks their scope. The constructor is the one applicable with the nested calls'
    /// variables, or else the most specific one (JLS 15.9.3).
    pub(super) fn lift_returned_diamond(&mut self, ctx: &Context<'_, '_>, e: &'e Expr) -> Option<Type> {
        let allocation = ctx.diamond_allocation(e)?;
        let anonymous = allocation.anonymous;
        if anonymous && undenotable_outer(e, allocation.enclosing.as_ref()) {
            return None;
        }
        let arity = allocation.inputs.values.len();
        let candidates = diamond_constructors(allocation.owner, arity).unwrap_or_default();
        let lift = |selected| {
            let mut attempt = self.clone();
            attempt.unchecked = false;
            let lifted = attempt.lift_diamond_with(ctx, &allocation, selected)?;
            Some((attempt, lifted))
        };
        let mut found = vec![];
        for &index in &candidates {
            let selected = Some(DiamondConstructor {
                index,
                ambiguous: None,
                varargs: false,
                unchecked_params: None,
                unchecked: false,
            });
            let Some(lifted) = lift(selected) else { continue };
            found.push((index, lifted));
        }
        let (mut attempt, lifted) = if found.len() == 1 {
            found.pop()?.1
        } else {
            let selected = targeted_constructor(ctx, &allocation, &candidates)?;
            let position = selected
                .as_ref()
                .filter(|c| !c.varargs)
                .and_then(|c| found.iter().position(|(index, _)| *index == c.index));
            // Lifting the arguments again would double the work at each nesting level.
            match position {
                Some(position) => found.swap_remove(position).1,
                None => lift(selected)?,
            }
        };
        // A callback with proper inputs is checked before the variables join this bound set.
        let unchecked = attempt.unchecked
            || attempt.late_unchecked_callback(ctx, e, self.deferred.len());
        // JLS 18.5.2.1: an unchecked invocation contributes its erased type and leaves the
        // enclosing call checked.
        if unchecked {
            // The standalone type of an anonymous diamond is its class.
            return (!anonymous).then(|| lifted.erased());
        }
        attempt.unchecked = self.unchecked;
        *self = attempt;
        Some(lifted)
    }

    pub(super) fn lift_diamond(
        &mut self,
        ctx: &Context<'_, '_>,
        allocation: &DiamondAllocation<'_, 'e>,
    ) -> Option<Type> {
        let &DiamondAllocation { owner, inputs, .. } = allocation;
        let candidates = diamond_constructors(owner, inputs.values.len()).unwrap_or_default();
        let selected = targeted_constructor(ctx, allocation, &candidates)
            .or_else(|| ambiguous_constructor(ctx, allocation))?;
        self.lift_diamond_with(ctx, allocation, selected)
    }

    /// Adds the inference variables and argument constraints of a nested diamond
    /// allocation, returning its class type in terms of those variables.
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
        // An uncaptured qualifier substitutes its wildcards for the bounds.
        if self.vars.iter().skip(first).any(|v| v.upper.iter().any(wildcard)) {
            return None;
        }
        for variable in self.vars.iter_mut_from(first) {
            variable.diamond_parameter = true;
        }
        if let Some(merges) = &mut self.merges {
            merges.sites.push((allocation.inputs.offset, first..self.vars.len()));
        }
        if selected.is_some_and(|c| c.varargs) {
            calls::expand_varargs(&mut params, args.len())?;
            params.truncate(args.len());
        }
        let deferred = self.deferred.len();
        let captured = self.captured_calls.as_ref().map_or(0, Vec::len);
        self.lift_arguments(ctx, args, &params)?;
        self.reduce_ready(ctx, deferred);
        // Nothing encloses the outermost invocation, so it keeps its variables.
        if first != 0 {
            let roots = self.invocation_roots(&class_type, first, deferred, captured);
            self.minimize(first, roots, false);
        }
        Some(qualify_diamond(enclosing, class_type))
    }
}

pub(in crate::compile) struct DiamondAllocation<'c, 'a> {
    pub owner: &'c Class,
    inputs: &'a InvocationArgs,
    pub(super) anonymous: bool,
    enclosing: Option<Type>,
}

impl DiamondAllocation<'_, '_> {
    /// A single class variable whose bounds do not depend on other variables
    /// or on the variable itself.
    pub(in crate::compile) fn independent_bound(&self) -> bool {
        self.owner
            .signature
            .as_deref()
            .and_then(crate::signature::formals)
            .is_some_and(|(vars, _)| {
                matches!(vars.as_slice(), [(_, bounds)]
                    if bounds.iter().all(|b| !crate::signature::names_variable(b)))
            })
    }

    /// No constructor arguments and no class type parameter bounds to check.
    pub(in crate::compile) fn unconstrained(&self) -> bool {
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
    pub(in crate::compile) fn diamond_allocation<'a>(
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
                let receiver = self.evidence(base)?;
                let name = self
                    .classes
                    .member_type(&receiver.class_name()?, &new.member)
                    .ok()??;
                let owner = self.classes.get(&name).ok()?;
                let site = CaptureSite::of(expr);
                let outer = types::capture_qualifier(
                    self.classes, &receiver, owner.outer_instance()?, base, site,
                ).ok()??;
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

    pub(in crate::compile) fn diagnostic_standalone_type(&self, arg: &Expr) -> Option<Type> {
        if let Expr::Call(_, _, _, _, Some(site)) = arg
            && !self.standalone_call(arg).ok()?
        {
            let ty = self.type_probe(&mut Pool::default()).expr(arg).ok()?;
            return Some(types::capture_at(
                self.classes,
                ty,
                CaptureSite::Offset(site.arguments),
            ));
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

    /// Why the diamond of `owner` after a raw qualifier does not fit `target`. The class keeps
    /// the type variables of its enclosing `declared` class, and its type the raw `outer` one.
    pub(in crate::compile) fn raw_qualified_diamond_reason(
        &self,
        owner: &Class,
        declared: &Type,
        outer: &str,
        inputs: &InvocationArgs,
        target: &Type,
    ) -> Option<String> {
        let allocation = DiamondAllocation {
            owner,
            inputs,
            anonymous: false,
            enclosing: Some(declared.clone()),
        };
        let mut solver = Solver::new(self.classes);
        solver.merges = Some(Box::default());
        let result = solver.lift_diamond(self, &allocation)?;
        let error = solver.return_compatible(&result, target).err()?;
        let shown = match result {
            Type::Member(_, leaf) => Type::Member(Box::new(Type::Object(outer.into())), leaf),
            result => result,
        };
        let reason = solver.result_mismatch(error, &shown, target, false);
        let name = crate::diagnostics::TypePrinter::new(self.classes).class_name(&owner.name);
        Some(format!(
            "compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1: (compiler.misc.diamond: {name}), {reason})"
        ))
    }

    pub(in crate::compile) fn diamond_conversion_reason(
        &self,
        arg: &Expr,
        target: &Type,
    ) -> Option<(usize, String)> {
        let allocation = self.diamond_allocation(arg)?;
        let mut solver = Solver::new(self.classes);
        // Tells the bounds that javac copied, which keep nested variables apart.
        solver.merges = Some(Box::default());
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
}
