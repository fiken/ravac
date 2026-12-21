//! Lambdas and method references as inference constraints (JLS 18.2.1, 18.5.3).

use super::*;

pub(super) fn explicit_lambda(arg: &Expr) -> bool {
    matches!(arg, Expr::Lambda(lambda) if !lambda.explicit_types.is_empty())
}

pub(in crate::compile) fn implicit_lambda(arg: &Expr) -> bool {
    matches!(arg, Expr::Lambda(lambda) if !lambda.params.is_empty() && lambda.explicit_types.is_empty())
}

/// Whether javac keeps `arg` for after the return constraint (`CheckStuckPolicy`). Bounds on the
/// input variables do not matter: none is instantiated that early.
pub(super) fn waits_for_inputs(ctx: &Context<'_, '_>, arg: &Expr, formal: &Type) -> bool {
    !specificity::all_results(arg, &mut |part| {
        if !poly(part) {
            return true;
        }
        let Ok((_, inputs, result)) = ctx.functional_signature(formal) else {
            return ivar(formal).is_none();
        };
        match part {
            Expr::Lambda(lambda) => (!implicit_lambda(part) || inputs.iter().all(proper))
                && specificity::lambda_results(lambda).into_iter().all(|r| !poly(r) || !waits_for_inputs(ctx, r, &result)),
            Expr::MethodReference(base, name, ..) => ctx.exact_reference(base, name) || inputs.iter().all(proper),
            _ => true,
        }
    })
}

impl<'e> Solver<'_, '_, 'e> {
    pub(super) fn proper_callback_inputs(&self, ctx: &Context<'_, '_>, formal: &Type) -> bool {
        ctx.functional_signature(formal)
            .is_ok_and(|(_, inputs, _)| inputs.iter().all(|p| proper(&self.instantiate(p))))
    }

    // Distinct lower bounds can trigger eager result instantiation in
    // return_compatible. Include any ready lambda results before that step.
    pub(super) fn prepare_callback_result(&mut self, ctx: &Context<'_, '_>, result: &Type, first: usize) {
        if self.deferred.len() > first
            && let Some(i) = ivar(result)
            && self.vars[i].lower.iter().filter(|t| proper(t)).nth(1).is_some()
        {
            self.reduce_ready_callbacks(ctx, first);
        }
    }

    /// javac reduces every callback that waits for no inputs before the return constraint. A boxed
    /// bound from one of them resolves the result before it meets a primitive target.
    pub(super) fn settle_primitive_result(
        &mut self, ctx: &Context<'_, '_>, result: &Type, target: &Type, first: usize,
    ) -> bool {
        if target.reference() || *target == Type::Void || self.deferred.len() <= first {
            return false;
        }
        let Some(r) = ivar(result) else { return false };
        if self.needs_instantiation(r, target) {
            return false;
        }
        let mut attempt = self.clone();
        let outer = attempt.position;
        while let Some(i) = attempt.deferred.iter().skip(first)
            .position(|node| !waits_for_inputs(ctx, node.expr, &node.formal))
        {
            let node = attempt.deferred.remove(first + i);
            attempt.position = node.position;
            if node.scopes.with_scope(ctx, node.expr, |ctx| {
                if poly(node.expr) {
                    attempt.functional(ctx, node.expr, &node.formal)
                } else {
                    attempt.argument(ctx, node.expr, &node.formal)
                }
            }).is_none() {
                return false;
            }
        }
        if attempt.unchecked != self.unchecked || !attempt.needs_instantiation(r, target) {
            return false;
        }
        attempt.position = outer;
        *self = attempt;
        true
    }

    // A nested lambda with proper parameter types can contribute its return
    // constraints before the enclosing invocation fixes its result. Only
    // lambdas waiting for input inference must see the eager instantiation.
    pub(super) fn reduce_ready_callbacks(&mut self, ctx: &Context<'_, '_>, first: usize) {
        let mut pending = std::mem::take(&mut self.deferred);
        // Earlier arguments belong to the caller. Their positions are used
        // to associate deferred constraints with the corresponding invocation.
        let mut nested = pending.split_off(first);
        nested.retain(|node| {
            if !implicit_lambda(node.expr) || !self.proper_callback_inputs(ctx, &node.formal) {
                return true;
            }
            let mut trial = self.clone();
            if node.scopes.with_scope(ctx, node.expr, |ctx| {
                trial.functional(ctx, node.expr, &node.formal)
            }).is_none() {
                return true;
            }
            *self = trial;
            false
        });
        pending.append(&mut nested);
        pending.append(&mut self.deferred);
        self.deferred = pending;
    }

    pub(super) fn deferred_callback_branch(&self, ctx: &Context<'_, '_>, arg: &Expr, formal: &Type) -> bool {
        functional_branch(arg)
            && ctx.deferred_result(arg)
            && self.proper_callback_inputs(ctx, formal)
    }

    pub(super) fn dependent_lambda_target(&mut self, ctx: &Context<'_, '_>, formal: &Type) -> Option<Type> {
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

    pub(super) fn resolve_function_inputs(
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

    // A single factory call can confirm a recursive self type fixed by
    // a sibling argument. Keep independent lambda returns in the joint solve.
    fn fixed_callback_self_type(&self, result: &Type) -> bool {
        result.direct_arguments().iter().filter_map(ivar).any(|i| {
            self.vars[i].recursive_upper(i)
                && self.vars[i].eq.iter().any(|value| matches!(value, Type::Parameterized(..)))
        })
    }

    /// ‹e → R› for each result expression e of a lambda body, in its scope (JLS 18.2.1).
    pub(super) fn lambda_results(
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
        let implicit = lambda.explicit_types.is_empty() && !lambda.params.is_empty();
        // When a returned callback needs its inputs, fix them before any
        // sibling return can constrain them. Return order must not decide
        // whether an explicitly typed lambda or an exact reference fits.
        if results.iter().filter(|e| poly(e)).nth(1).is_some()
            && results.iter().any(|e| {
                implicit_lambda(e) || implicit && matches!(e, Expr::MethodReference(..))
            })
        {
            self.resolve_function_inputs(&probe, result, true)?;
        }
        // Functional expressions within the results join the deferred nodes, in their scope.
        let single = results.len() == 1 && lambda.params.is_empty();
        for e in results {
            if ctx.diamond_allocation(e).is_some() {
                // As on the old path: a diamond that cannot be lifted has its standalone type.
                let returned = scopes.with_scope(&probe, e, |p| ReturnedDiamond::from_expr(p, e));
                let lifted = match returned {
                    Some(diamond) => match diamond.lift(self)? {
                        Some(lifted) => lifted,
                        None => continue,
                    },
                    None => {
                        let first = self.deferred.len();
                        match scopes.with_scope(&probe, e, |p| self.lift_returned_diamond(p, e)) {
                            Some(lifted) => {
                                scopes.adopt(e, &mut self.deferred[first..]);
                                lifted
                            }
                            None => scopes.with_scope(&probe, e, |p| p.evidence(e))?,
                        }
                    }
                };
                self.compatible(&lifted, result).ok()?;
                continue;
            }
            if implicit && matches!(e, Expr::MethodReference(..)) {
                scopes.with_scope(&probe, e, |p| self.returned_reference(p, e, result))?;
                continue;
            }
            // For V extends U extends T with an independent variable,
            // U can already be fresh when the deferred lambda is checked.
            // Lifting id(x) again then fixes U before the other arm.
            if implicit && let [param] = lambda.params.as_slice()
                && matches!(e, Expr::Conditional(..))
                && let Some(u) = ivar(result)
                && self.declared_parent(u).is_some()
                && self.vars[u].eq.iter().any(|ty| {
                    matches!(ty, Type::Variable(n, _) if n.starts_with(crate::syntax::FRESH_VARIABLE))
                })
                && self.vars[u].lower.iter().filter_map(ivar).any(|v| self.declared_parent(v) == Some(u))
                && self.vars.iter().any(|v| v.eq.is_empty() && v.lower.is_empty() && v.upper.iter().all(is_object))
                && let Some(arms) = forwarded_arms(&probe, e, param)
            {
                let mut attempt = self.clone();
                if arms.into_iter().all(|arm| attempt.scoped_operand(&probe, arm, result, &scopes).is_some()) {
                    *self = attempt;
                    continue;
                }
            }
            let mut attempt = self.clone();
            let reduced = if single && matches!(e, Expr::Call(..)) && self.fixed_callback_self_type(result) {
                attempt.scoped_reduction(&probe, e, &scopes, |s, p| s.argument(p, e, result))
            } else {
                attempt.scoped_operand(&probe, e, result, &scopes)
            };
            if reduced.is_some() {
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
    pub(super) fn functional(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        if self.ill_formed_target(ctx, f, false) {
            return None;
        }
        let resolved;
        let f = if let Some(index) = ivar(f) {
            resolved = self.clone().solve_set(vec![index], false)?;
            resolved[index].as_ref()?
        } else {
            f
        };
        self.functional_value(ctx, arg, f, false)?;
        self.functional_throws(ctx, arg, f);
        if self.merges.is_some() && !implicit_lambda(arg) && matches!(arg, Expr::Lambda(_)) {
            self.bound_by_interface(f)?;
        }
        Some(())
    }

    /// For an explicitly typed lambda and `Supplier<? extends X>`, javac infers the interface anew
    /// (`instantiateFunctionalInterface`), which bounds X by the Object of the interface. This
    /// keeps `minimize` from letting a variable with other bounds stand for X.
    fn bound_by_interface(&mut self, f: &Type) -> Option<()> {
        let Type::Parameterized(name, args) = f else { return Some(()) };
        let binary = self.classes.get(name).ok()?.source.is_none();
        for arg in args {
            if let Type::Extends(bound) = arg
                && let Some(i) = ivar(bound)
                && !self.vars[i].upper.iter().take(self.vars[i].declared_upper_count).any(is_object)
            {
                self.vars[i].binary = binary;
                self.add_upper(i, object()).ok()?;
            }
        }
        Some(())
    }

    /// javac's descriptor lookup checks the target with the inference variables as their
    /// declared type variables, before inference.
    /// `partial`: some arguments are already instantiated, so the rest keep bounds that mention
    /// other inference variables.
    pub(super) fn ill_formed_target(&self, ctx: &Context<'_, '_>, f: &Type, partial: bool) -> bool {
        let Type::Parameterized(_, args) = f else {
            return false;
        };
        if !args.iter().any(|a| ivar(a).is_some()) || !generics::plain_arguments(args) {
            return false;
        }
        let mut grounded = true;
        let declared = crate::syntax::map_inference(f, &mut |index| {
            let var = &self.vars[index as usize];
            let bounds: Vec<Type> = var.upper.iter().take(var.declared_upper_count).cloned().collect();
            let bounds = bounds.as_slice();
            grounded &= bounds.iter().all(proper);
            let bound = match bounds {
                [] => Type::Object("java/lang/Object".into()),
                [single] => single.clone(),
                many => Type::Intersection(many.to_vec()),
            };
            Some(Type::Variable(var.name.clone().into(), bound.into()))
        });
        (grounded || partial && args.iter().any(proper))
            && check_type(&self.named(&declared), ctx.classes).is_err()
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

    /// The ground target type T' of an explicitly typed lambda with a wildcard-parameterized
    /// target T comes from its parameter types (JLS 15.27.3, 18.5.3), with ‹T' <: T› (JLS 18.2.1).
    fn explicit_ground(&mut self, ctx: &Context<'_, '_>, arg: &Expr, f: &Type) -> Option<Option<Type>> {
        let ground = match arg {
            Expr::Lambda(lambda) if !lambda.explicit_types.is_empty() && wildcarded(f) => {
                generics::explicit_lambda_parameterization(ctx, f, &lambda.explicit_types)
            }
            _ => None,
        };
        if let Some(ground) = &ground
            && !proper(f)
        {
            self.subtype(ground, f).ok()?;
        }
        Some(ground)
    }

    pub(super) fn explicit_inputs(&mut self, ctx: &Context<'_, '_>, arg: &Expr, f: &Type) -> Option<()> {
        let Expr::Lambda(lambda) = arg else {
            return None;
        };
        let ground = self.explicit_ground(ctx, arg, f)?;
        let (_, params, _) = ctx.functional_signature(ground.as_ref().unwrap_or(f)).ok()?;
        if lambda.params.len() != params.len() {
            return None;
        }
        for (declared, param) in lambda.explicit_types.iter().zip(&params) {
            self.equal(declared, param).ok()?;
        }
        Some(())
    }

    // For an implicit lambda, javac checks returned method references against
    // the inferred descriptor inputs. They can still constrain its result and
    // throws clause, and a sibling argument may determine an input later.
    fn returned_reference(&mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type) -> Option<()> {
        if ivar(f).is_some() {
            return self.functional(ctx, arg, f);
        }
        self.functional_value(ctx, arg, f, true)?;
        self.functional_throws(ctx, arg, f);
        Some(())
    }

    /// Adds the variables and argument constraints of the generic method that a reference refers to,
    /// and returns its result.
    fn reference_invocation(
        &mut self, method: &calls::Candidate<'_>, receiver: &Type, actual: &[Type],
    ) -> Option<Option<Type>> {
        let first = self.vars.len();
        let mut attempt = self.clone();
        let Some(MethodType { mut params, result, .. }) =
            attempt.method_type(method.owner, Some(receiver), method)
        else {
            return Some(None);
        };
        let mut fixed = attempt.clone();
        if params.len() == actual.len()
            && std::iter::zip(actual, &params).all(|(a, p)| fixed.argument_compatible(a, p).is_ok())
        {
            attempt = fixed;
        } else if method.flags & VARARGS != 0 {
            calls::expand_varargs(&mut params, actual.len())?;
            for (a, p) in actual.iter().zip(&params) {
                attempt.argument_compatible(a, p).ok()?;
            }
        } else if params.len() == actual.len() {
            return None;
        }
        let roots = attempt.invocation_roots(&result, first, attempt.deferred.len(), usize::MAX);
        attempt.minimize(first, roots, true);
        *self = attempt;
        Some(Some(result))
    }

    fn functional_value(
        &mut self, ctx: &Context<'_, '_>, arg: &'e Expr, f: &Type, returned: bool,
    ) -> Option<()> {
        let ground = self.explicit_ground(ctx, arg, f)?;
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
        if let Expr::MethodReference(_, _, site, _) = arg
            && let Some(recorded) = &mut self.recorded
        {
            recorded.references.push(*site);
        }
        let inputs = input_variables(&params);
        // An exact method reference constrains the function type's parameters by
        // its own declared parameter types.
        let mut exact = false;
        let mut declared_inputs = None;
        // A target can remain open just because of its throws clause. In that
        // case applicability still has to check the fixed descriptor inputs.
        let reference = match arg {
            Expr::MethodReference(base, name, _, _) => Some((base, name)),
            _ => None,
        };
        if (reference.is_some() || matches!(arg, Expr::ArrayConstructor(..)))
            && (!inputs.is_empty()
                || self.applicability_only && !params.is_empty() && proper(&result) && !proper(f))
            && let Some(declared) = match reference {
                Some((base, name)) => ctx.reference_inputs(base, name, params.len()),
                // The notional constructor of an array type takes the length (JLS 15.13.1).
                None => Some(vec![Type::Int]),
            }
            && declared.len() == params.len()
        {
            let known = |d: &Type| proper(d) && !d.signature().contains("T#");
            exact = declared.iter().all(known)
                && reference.is_none_or(|(base, name)| ctx.exact_reference(base, name));
            // JLS 18.2.1: an inexact reference gives no constraints on the parameters.
            for (p, d) in params.iter().zip(&declared).filter(|_| exact && !returned) {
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
            declared_inputs = Some(declared);
        }
        // An exact method reference has no input variables (JLS 18.5.2.2): they
        // are resolved only to look the method up.
        let mut lookup = self.clone();
        let diagnose = exact && !returned && self.trace.is_some();
        // A descriptor result sharing an input variable may still
        // constrain it when checking the referenced return type.
        let mut dependent = false;
        if diagnose {
            visit(&result, &mut |i| dependent |= inputs.contains(&i));
            lookup.uninferred_nodes = true;
        }
        let resolved = if exact { &mut lookup } else { &mut *self };
        let solved = resolved.resolve_some(&inputs, implicit_lambda(arg)).is_some();
        let params = if !solved && dependent {
            declared_inputs?
        } else if !solved {
            // An exact reference can expose incompatible upper bounds
            // while resolving the inputs of a nested invocation. Preserve
            // the failure for applicability diagnostics, before invocation
            // inference adds constraints from the target type.
            if diagnose
                && let Some((a, Bound::Upper, Bound::Upper)) = lookup.failure
            {
                // A concrete instantiation attempted during lookup is not a
                // bound on the original variable. javac rolls it back and
                // substitutes the descriptor inputs before listing the bounds.
                if !lookup.uninferred_upper && a < self.vars.len() {
                    let (mut bounds, rest): (Vec<_>, Vec<_>) = self.vars[a].upper.iter()
                        .cloned().partition(|t| ivar(t).is_some_and(|i| inputs.contains(&i)));
                    // The exact reference contributes its declared parameters
                    // after the nested arguments but before input substitution.
                    let (reference, nested): (Vec<_>, Vec<_>) = rest.into_iter().partition(|t| {
                        !is_object(t) && declared_inputs.as_ref().is_some_and(|d| d.contains(t))
                    });
                    bounds.extend(reference);
                    bounds.extend(nested);
                    bounds.reverse();
                    lookup.vars[a].upper = bounds.into();
                    lookup.vars[a].declared_upper_count = 0;
                }
                *self = lookup;
                self.uninferred_upper = true;
            }
            return None;
        } else {
            params.iter().map(|p| resolved.instantiate(p)).collect()
        };
        if params.iter().any(|p| !proper(p)) {
            return None;
        }
        if result == Type::Void || proper(&result) {
            // An exact reference has already selected its method. Even a
            // fixed descriptor result can require unchecked conversion.
            if exact && matches!(result, Type::Parameterized(..))
                && let Expr::MethodReference(base, name, site, types) = arg
                && let Ok(output) = ctx.reference_return_type(
                    base, name, *site, types.as_deref().and_then(InvocationTypes::explicit), &params, &result,
                )
            {
                self.unchecked |= types::unchecked_warning(ctx.classes, &output, &result).unwrap_or(false);
            }
            if let Expr::Lambda(lambda) = arg
                && !result.reifiable()
            {
                let mut check = self.clone();
                check.unchecked = false;
                if check.lambda_results(ctx, lambda, &params, sam, &result).is_some() {
                    self.unchecked |= check.unchecked;
                }
            }
            return Some(());
        }
        let outputs = match arg {
            Expr::Lambda(lambda) if self.jls => {
                return self.lambda_results(ctx, lambda, &params, sam, &result);
            }
            Expr::Lambda(lambda) => {
                let single = match &lambda.body {
                    LambdaBody::Value(body) => Some((&body.expr, None)),
                    LambdaBody::Block(statements) => {
                        let mut out = vec![];
                        specificity::return_expressions(statements, &mut out);
                        match out.as_slice() {
                            [value] => {
                                let scope = match statements.as_slice() {
                                    [only] if matches!(only.kind, Stmt::Return { .. }) => None,
                                    _ => Some(statements),
                                };
                                Some((*value, scope))
                            }
                            _ => None,
                        }
                    }
                };
                if let Some((body, block)) = single
                    && (poly(body) || matches!(body, Expr::Call(_, _, _, None, _)))
                {
                    let mut pool = Pool::default();
                    let mut probe = ctx.type_probe(&mut pool);
                    for (name, input) in lambda.params.iter().zip(&params) {
                        probe.declare(name, input).ok()?;
                    }
                    // A block may introduce local variables and pattern bindings
                    // before its return. Lift the call in that return's actual scope.
                    let scopes = match block {
                        Some(stmts) => ctx.return_scopes(stmts, &params, lambda, sam)?,
                        None => BranchScopes::Outer,
                    };
                    if poly(body) {
                        return scopes.with_scope(&probe, body, |p| {
                            if implicit_lambda(arg) && matches!(body, Expr::MethodReference(..)) {
                                self.returned_reference(p, body, &result)
                            } else {
                                self.functional(p, body, &result)
                            }
                        });
                    }
                    let lifted = scopes.with_scope(&probe, body, |p| {
                        if p.standalone_call(body).ok()? {
                            return None;
                        }
                        let mut attempt = self.clone();
                        let pending = attempt.deferred.len();
                        if lambda.params.is_empty() && self.fixed_callback_self_type(&result) {
                            attempt.argument(p, body, &result)?;
                        } else {
                            attempt.result_operand(p, body, &result)?;
                        }
                        // Reduce only the call's own deferred arguments here.
                        let mut outer: Vec<_> = attempt.deferred.drain(..pending).collect();
                        attempt.reduce_deferred(p)?;
                        outer.append(&mut attempt.deferred);
                        attempt.deferred = outer;
                        Some(attempt)
                    });
                    if let Some(attempt) = lifted {
                        *self = attempt;
                        return Some(());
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
                        &types::ScopedBounds::default(),
                    )?;
                    output = Type::Parameterized(
                        call.owner.name.clone().into(),
                        fs.iter().map(|(n, _)| fresh[n].clone()).collect(),
                    );
                } else if call.generic() && explicit.is_none() {
                    let unbound = qualified && call.flags & STATIC == 0 && name != "<init>";
                    let (receiver, params) = ctx.reference_inference_types(&owner, &params, unbound, base);
                    if let Some(result) = self.reference_invocation(&call, &receiver, &params)?
                        && name != "<init>"
                    {
                        output = result;
                    }
                }
                vec![output]
            }
            Expr::ArrayConstructor(array, _, ..) => vec![array.clone()],
            _ => return None,
        };
        let mut compatible = true;
        for output in outputs {
            // javac captures the result of a generic reference (JLS 18.2.1). Where its captured
            // variables are not yet known, the result itself stands for the capture.
            if self.recorded.is_none() && ivar(&result).is_some() && wildcarded(&output) && !proper(&output)
                && let Expr::MethodReference(base, ..) = arg
            {
                let mut captured = self.clone();
                let fits = captured
                    .capture(ctx, output.clone(), reference_result_site(base))
                    .is_some_and(|c| captured.compatible(&c, &result).is_ok());
                let mut attempt = if fits { captured } else { self.clone() };
                if fits || attempt.compatible(&output, &result).is_ok() {
                    *self = attempt;
                    continue;
                }
            }
            // A reference returning e.g. Class<?> supplies that type directly as a lower
            // bound of a result variable. Capture only when comparing type arguments.
            let output = if wildcarded(&output) && proper(&output) {
                match arg {
                    Expr::Lambda(_) => types::capture_conversion(ctx.classes, output, arg),
                    Expr::MethodReference(base, ..) if ivar(&result).is_none() => {
                        types::capture_at(ctx.classes, output, reference_result_site(base))
                    }
                    _ => output,
                }
            } else if wildcarded(&output) && let Expr::MethodReference(base, ..) = arg {
                self.capture(ctx, output, reference_result_site(base))?
            } else {
                output
            };
            if output != Type::Null {
                // A method reference like BaseStream::sequential returns
                // the receiver capture inside its own bound. Use the input
                // occurrence, which still carries the full recursive bound.
                let bound = if matches!(output, Type::Capture(_)) {
                    params.iter().find(|p| **p == output).unwrap_or(&output)
                } else {
                    &output
                };
                compatible &= self.compatible(bound, &result).is_ok();
            }
        }
        compatible.then_some(())
    }
}

/// Instantiates `method` for a reference that is an argument of a generic invocation. javac checks
/// it once, with the variables of that invocation, so the capture of its result may equal a type
/// argument of `target`.
pub(in crate::compile) fn captured_reference_result(
    ctx: &Context<'_, '_>, method: &mut calls::Candidate<'_>, receiver: &Type, actual: &[Type],
    target: &Type, base: &Expr,
) -> Option<()> {
    let mut solver = Solver::new(ctx.classes);
    solver.infer_captures = true;
    let result = solver.reference_invocation(method, receiver, actual)??;
    if solver.unchecked || !wildcarded(&result) {
        return None;
    }
    let site = reference_result_site(base);
    if proper(&result) {
        return solver.assignable(&types::capture_at(ctx.classes, result, site), target).then_some(());
    }
    let result = solver.capture(ctx, result, site)?;
    solver.compatible(&result, target).ok()?;
    solver.solve()?;
    method.result = solved_result(ctx, method.result.clone(), target);
    Some(())
}

pub(in crate::compile) fn lambda_functional_result(arg: &Expr) -> bool {
    lambda_returns(arg, functional_result)
}

pub(super) fn lambda_returns(arg: &Expr, predicate: fn(&Expr) -> bool) -> bool {
    let Expr::Lambda(lambda) = arg else {
        return false;
    };
    match &lambda.body {
        LambdaBody::Value(value) => predicate(&value.expr),
        LambdaBody::Block(body) => {
            let mut returns = Vec::new();
            specificity::return_expressions(body, &mut returns);
            returns.into_iter().any(predicate)
        }
    }
}

pub(in crate::compile) fn functional_result(arg: &Expr) -> bool {
    !specificity::all_results(arg, &mut |part| !poly(part))
}

pub(in crate::compile) fn functional_branch(arg: &Expr) -> bool {
    matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) && functional_result(arg)
}

pub(in crate::compile) fn has_branch_lambda(arg: &Expr) -> bool {
    matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
        && !specificity::all_results(
            arg,
            &mut |part| !matches!(part, Expr::Lambda(lambda) if !lambda.params.is_empty() && lambda.explicit_types.is_empty()),
        )
}
