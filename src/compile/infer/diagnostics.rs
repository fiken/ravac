//! Inference failures as javac reports them: bound errors, mismatches and inapplicable arguments.

use super::*;

/// Localized reason and the declarations referenced by the diagnostic.
pub(in crate::compile) struct PlainBounds {
    pub compact_at: Option<usize>,
    pub required: String,
    pub standalone: Option<(usize, Type)>,
    pub reason: String,
    pub suffix: String,
}

impl<'e> Solver<'_, '_, 'e> {
    // Reconstruct the argument bounds before checking the wildcard.
    // A trailing array may match in fixed arity, and a lambda result
    // can still constrain the invocation after arity selection.
    fn wildcard_arguments(
        &mut self, ctx: &Context<'_, '_>, args: &'e [Expr], params: &[Type], varargs: bool,
    ) -> Option<()> {
        if varargs {
            self.lift_method_arguments(ctx, args, params, 0..self.vars.len(), true, |_, _, _| {})?;
            self.reduce_deferred(ctx)?;
        } else {
            for (arg, param) in args.iter().zip(params) {
                self.argument(ctx, arg, param)?;
            }
        }
        Some(())
    }

    /// Applicability leaves a nested variable that only a recursive bound limits unresolved.
    /// Checks it with a target that fixes the variables of this invocation.
    fn fixed_node_error(
        mut self, ctx: &Context<'_, '_>, args: &'e [Expr], params: &[Type], result: &Type, target: &Type,
    ) -> Option<Self> {
        if ctx.lambda_argument || args.len() != params.len() || target.direct_arguments().is_empty() {
            return None;
        }
        self.incorporate_declared(0..self.vars.len())?;
        for (arg, param) in args.iter().zip(params) {
            if poly(arg) && !pertinent(ctx, arg, param) {
                self.deferred.push(Deferred::outer(arg, param));
            } else {
                self.argument(ctx, arg, param)?;
            }
        }
        self.return_compatible(result, target).ok()?;
        let nodes = std::mem::take(&mut self.deferred);
        if self.unchecked || !self.reduce_nodes(ctx, nodes, &BranchScopes::default())?.is_empty() {
            return None;
        }
        self.uninferred_failure = Some(Box::new(self.fixed_node_conflict()?));
        Some(self)
    }
}

impl<'c, 'l> Solver<'c, 'l, '_> {
    // javac folds the inferred upper bounds before the declared ones. If
    // an unrelated bound formed an intersection with the target, closure
    // union keeps its first parameterization when a later bound repeats
    // that interface. The result must still satisfy the declared bound.
    pub(super) fn wildcard_intersection_error(&self, target: &Type) -> Option<String> {
        let target = intersection_target(target);
        let (i, values) = self.wildcard_intersection(target, true)?;
        Some(self.result_mismatch(ReturnError::Instantiated(i, values), &inference(i), target, false))
    }

    // A sibling lower bound can determine a lifted variable before the
    // wildcard target is checked. Its intersection with the other bounds
    // must also satisfy the parameterization of the last interface.
    fn sibling_constrains(&self, i: usize, j: usize, last: usize, bound: &Type) -> bool {
        let sibling = &self.vars[j];
        if sibling.upper.iter().take(sibling.declared_upper_count).any(|t| !is_object(t))
            || sibling.upper.iter().any(|t| ivar(t).is_some())
        {
            return true;
        }
        sibling.lower.iter().filter(|t| proper(t)).any(|lower| {
            let mut constraints = vec![lower.clone()];
            constraints.extend(self.vars[i].upper.iter().take(last).cloned());
            let Some(glb) = types::glb(self.classes, constraints).non_error() else {
                return false;
            };
            // The glb keeps a single parameterization for each erasure.
            // A sibling implementing A<Integer> cannot discharge a declared
            // A<String> bound even when it satisfies Comparable<X>.
            if self.vars[i].upper.iter().take(last).any(|b|
                proper(b) && matches!(b, Type::Parameterized(..)) && !self.assignable(&glb, b))
            {
                return false;
            }
            let mut instantiated = vec![None; self.vars.len()];
            instantiated[i] = Some(glb);
            self.assignable(lower, &substitute(bound, &instantiated))
        })
    }

    pub(super) fn wildcard_intersection(
        &self,
        target: &Type,
        allow_nested: bool,
    ) -> Option<(usize, Vec<Type>)> {
        if !wildcarded(target) || !proper(target) {
            return None;
        }
        for (i, var) in self.vars.iter().enumerate() {
            if var.declared_upper_count < 2
                || !var.lower.is_empty()
                || !var.eq.is_empty()
                || !var.upper.iter().skip(var.declared_upper_count).any(|t| t == target)
            {
                continue;
            }
            // Dependent bounds must wait for the other variables to resolve.
            let mut dependent = false;
            for bound in var.upper.iter().take(var.declared_upper_count) {
                visit(bound, &mut |v| dependent |= v != i);
            }
            if dependent {
                continue;
            }
            let declared = || var.upper.iter().take(var.declared_upper_count);
            let Some(index) = declared().position(|t| t.declared_name() == target.declared_name()) else {
                continue;
            };
            if !declared().take(index).any(|t| !is_object(t)
                && !self.assignable(target, t) && !self.assignable(t, target))
            {
                continue;
            }
            let bound = declared().nth(index)?;
            let links = || var.upper.iter().filter_map(ivar);
            // During overload selection a lifted result is still open.
            // Propagate an extends wildcard in the check phase only if
            // the lifted result is the sole lower bound. Other arguments
            // or deferred lambdas can still determine a concrete type.
            if links().next().is_some()
                && (!allow_nested
                    || index + 1 != var.declared_upper_count
                    || !target.direct_arguments().iter().all(Type::unbounded_wildcard)
                        && (!matches!(target.direct_arguments(), [Type::Extends(_)])
                            || !self.deferred.is_empty()
                            || links().any(|j| self.vars[j].lower.len() != 1))
                    || links().any(|j| self.sibling_constrains(i, j, index, bound)))
            {
                continue;
            }
            let mut values: Vec<_> = (0..self.vars.len()).map(|v| self.named(&inference(v))).collect();
            for j in links() {
                values[j] = target.clone();
            }
            let inferred = Type::from_bounds(declared().map(|b| {
                if b == bound { target.clone() } else { self.named(b) }
            }).collect());
            values[i] = if var.recursive_upper(i) {
                Type::Variable(var.name.clone().into(), inferred.into())
            } else {
                inferred
            };
            if !self.assignable(target, &Self::apply(bound, &values)) {
                return Some((i, values));
            }
        }
        None
    }

    // A lifted X extends Base & F<X> can inherit F<?> from a formal
    // A extends F<?>. As with a direct wildcard target, the intersection
    // must still satisfy F<X>. A concrete sibling, a more specific target
    // or a subtype that already implies F<X> can determine X instead.
    fn lifted_wildcard_error(&self, bound: &Type, target: &Type) -> Option<String> {
        let outer = &self.vars[0];
        if outer.lower.iter().any(|b| proper(b) && !matches!(b, Type::Null)) { return None; }
        for i in outer.lower.iter().filter_map(ivar) {
            let var = &self.vars[i];
            if i == 0 || var.declared_upper_count < 2 || !var.recursive_upper(i)
                || !var.lower.is_empty() || !var.eq.is_empty()
                || !var.upper.iter().any(|b| ivar(b) == Some(0))
            {
                continue;
            }
            let declared = || var.upper.iter().take(var.declared_upper_count);
            let mut dependent = false;
            for b in declared() {
                visit(b, &mut |v| dependent |= v != i);
            }
            if dependent || !(is_object(target) || target == bound || declared().any(|b| b == target))
                || !declared().any(|b| b.declared_name() == bound.declared_name() && !proper(b))
                || declared().any(|b| b.declared_name() != bound.declared_name()
                    && self.assignable(&b.erased(), &bound.erased()))
                || !declared().any(|b| !self.assignable(&bound.erased(), &b.erased()))
            {
                continue;
            }
            let mut values: Vec<_> = (0..self.vars.len()).map(|v| self.named(&inference(v))).collect();
            values[0] = bound.clone();
            return Some(self.result_mismatch(ReturnError::Instantiated(i, values), &inference(i), bound, false));
        }
        None
    }

    pub(super) fn recursive_upper_error(&self) -> Option<String> {
        for (i, var) in self.vars.iter().enumerate() {
            if var.upper.len() <= var.declared_upper_count
                || !var
                    .upper
                    .iter()
                    .skip(var.declared_upper_count)
                    .any(wildcarded)
            {
                continue;
            }
            let mut recursive = false;
            let bounds: Vec<_> = var
                .upper
                .iter()
                .map(|t| {
                    crate::syntax::map_inference(t, &mut |j| {
                        if j as usize == i {
                            recursive = true;
                            None
                        } else {
                            self.vars[j as usize].eq.iter().find(|t| proper(t)).cloned()
                        }
                    })
                })
                .collect();
            if !recursive {
                continue;
            }
            let classes: Vec<_> = bounds
                .iter()
                .filter(|b| {
                    b.class_name()
                        .and_then(|n| self.classes.get(&n).ok())
                        .is_some_and(|c| c.flags & INTERFACE == 0)
                })
                .map(|b| self.named(b))
                .collect();
            if classes.iter().any(|a| {
                classes
                    .iter()
                    .any(|b| !self.assignable(a, b) && !self.assignable(b, a))
            }) {
                let upper = bounds
                    .iter()
                    .map(|t| self.show(t))
                    .collect::<Vec<_>>()
                    .join(",");
                return Some(format!(
                    "(compiler.misc.incompatible.upper.bounds: {}, {upper})",
                    var.name
                ));
            }
        }
        None
    }

    // For V extends U extends T, the proper lower bounds can fix U
    // before the target of V is checked. If their glb does not exist,
    // javac retries with fresh variables and reports the argument of U.
    // An explicit equality can fix U independently.
    fn array_target_failure(
        &self,
        ctx: &Context<'_, '_>,
        parent: Option<usize>,
        result: &Type,
        target: &Type,
        params: &[Type],
        args: &[Expr],
        plain: bool,
    ) -> Option<String> {
        let r = ivar(result)?;
        // A lifted argument such as id("s") can add a proper lower
        // bound to the parent. On a conflicting target javac retries
        // with fresh variables and reports the input of that call.
        if let Some(parent) = parent
            && let [_, array] = params
            && let [Expr::Call(_, _, input, None, _), Expr::Call(..)] = args
            && self.vars.iter_from(2).any(|v| v.upper.contains(array) && v.lower.is_empty() && v.eq.is_empty()
                && v.upper.iter().take(v.declared_upper_count).any(|u| ivar(u).is_some()))
            && let Some(i) = self.vars[parent].lower.iter().filter_map(ivar).find(|&i| i >= 2)
            && let Some(actual) = self.vars[i].lower.iter().find(|t| proper(t))
            && types::glb(self.classes, vec![actual.clone(), target.clone()]).non_error().is_none()
        {
            let name = &self.vars[i].name;
            let actual = types::wrapper_primitive(actual).filter(|prim| {
                input.first().is_some_and(|arg| ctx.type_probe(&mut Pool::default()).expr(arg).ok().as_ref() == Some(prim))
            }).unwrap_or_else(|| actual.clone());
            if plain {
                use crate::messages::msg;
                let owner = self.origins.as_ref()?.iter().find(|(range, _)| range.contains(&i))?.1;
                let mut clauses = WhereClauses::default();
                clauses.simple_names = true;
                clauses.formals(self.classes, owner);
                let fresh = Type::Variable(format!("{}{}.{}", crate::syntax::FRESH_VARIABLE, i, name).into(), object().into());
                let formal = clauses.plain_fresh(self.classes, &fresh, 0, owner);
                let from = clauses.plain_name(name, owner).unwrap_or_else(|| name.clone());
                let mut printer = crate::diagnostics::TypePrinter::new(self.classes).plain().simple();
                let detail = msg!("compiler.misc.inconvertible.types", printer.print(&actual), printer.print(&formal));
                let why = msg!("compiler.misc.infer.no.conforming.assignment.exists", from, detail);
                let mut text = msg!("compiler.err.prob.found.req", why);
                text.push_str(&clauses.render_plain(self.classes));
                return Some(text);
            }
            let name = self.vars[i].shown();
            return Some(format!("(compiler.misc.infer.no.conforming.assignment.exists: {name}, (compiler.misc.inconvertible.types: {}, {name}))", self.show(&actual)));
        }
        if !matches!(target, Type::Array(..)) { return None; }
        if !self.vars[r].lower.is_empty() || !self.vars[r].eq.is_empty() { return None; }
        let mut u = self.declared_parent(r)?;
        // A deeper return chain may have unbound intermediates between
        // the target and the variable fixed by the argument.
        let mut chain = vec![false; self.vars.len()];
        chain[r] = true;
        loop {
            let var = &self.vars[u];
            if !var.eq.is_empty() || chain[u] { return None; }
            if var.lower.iter().any(|b| ivar(b).and_then(|v| chain.get(v)) != Some(&true)) {
                break;
            }
            chain[u] = true;
            u = self.declared_parent(u)?;
        }
        let t = self.declared_parent(u)?;
        let mut lowers = self.vars[u].lower.iter().filter(|b| proper(b));
        let actual = lowers.next()?;
        if !actual.reference() || *actual == Type::Null { return None; }
        let common = if lowers.next().is_some() {
            // Test the common type, but report the first contributing
            // argument, as javac does when retrying the call.
            self.candidate(u, &[])?
        } else {
            actual.clone()
        };
        let (param, rank) = params.iter().zip(args).find_map(|(p, arg)| {
            let (i, rank) = super::applicability::array_variable(p)?;
            (i == u && !matches!(arg, Expr::Null)).then_some((p, rank))
        })?;
        if types::glb(self.classes, vec![common, target.clone()]).non_error().is_some() {
            return None;
        }
        let actual = actual.clone().array_of(rank);
        if plain {
            // The fresh U is bounded by Object and its declared parent.
            let upper = Type::Intersection(vec![object(), self.named(&inference(t))]);
            let fresh = Type::Variable(
                format!("{}{}.{}", crate::syntax::FRESH_VARIABLE, u, self.vars[u].name).into(),
                upper.into(),
            ).array_of(rank);
            let bounds = self.plain_dependent_mismatch(None, params, &actual, &fresh, false, None)?;
            let reason = bounds.reason.replace('\n', "\n    ");
            let message = crate::messages::text("compiler.err.prob.found.req", &[&reason]);
            return Some(format!("{message}{}", bounds.suffix));
        }
        let detail = format!("(compiler.misc.inconvertible.types: {}, {})",
            self.show(&actual), self.show(param));
        Some(argument_inference_error(&self.vars, false, detail))
    }

    pub(super) fn plain_dependent_mismatch(
        &self,
        argument: Option<usize>,
        params: &[Type],
        actual: &Type,
        fresh: &Type,
        vararg: bool,
        first: Option<Type>,
    ) -> Option<Box<PlainBounds>> {
        let origins = self.origins.as_ref()?;
        let owner = origins.first()?.1;
        let target = argument.is_none();
        let compact = !vararg && !target && self.classes.compact_method_diagnostics;
        let mut clauses = WhereClauses::default();
        clauses.simple_names = target;
        if !compact {
            clauses.formals(self.classes, owner);
            if let Some(ty) = &first {
                clauses.plain_fresh(self.classes, ty, 0, owner);
            }
            for (_, declaration) in &origins[1..] {
                clauses.formals(self.classes, *declaration);
            }
        }
        let formal = clauses.plain_fresh(self.classes, fresh, 0, owner);
        // Labels depend on every variable, including those of the supplier.
        let standalone = first.and_then(|ty| {
            clauses.plain_inference_bounds(self.classes, vec![ty], owner).pop().map(|ty| (0, ty))
        });
        let mut printer = crate::diagnostics::TypePrinter::new(self.classes).plain();
        if target { printer = printer.simple(); }
        let detail = crate::messages::text("compiler.misc.inconvertible.types",
            &[&printer.print(actual), &printer.print(&formal)]);
        let reason = if compact {
            detail
        } else {
            let names = origins.iter().flat_map(|(range, scope)| range.clone().map(|i| {
                let name = &self.vars[i].name;
                clauses.plain_name(name, *scope).unwrap_or_else(|| name.clone())
            })).collect::<Vec<_>>().join(",");
            let key = if vararg {
                "compiler.misc.infer.varargs.argument.mismatch"
            } else {
                "compiler.misc.infer.no.conforming.assignment.exists"
            };
            crate::messages::text(key, &[&names, &detail])
        };
        let required = params.iter().map(|t| clauses.plain_print(self.classes, &self.named(t), owner))
            .collect::<Vec<_>>().join(",");
        Some(Box::new(PlainBounds {
            compact_at: argument.filter(|_| compact),
            standalone,
            required,
            reason,
            suffix: clauses.render_plain(self.classes),
        }))
    }

    // javac lists the proper lower bounds before the declared children,
    // followed by variables lifted from a nested invocation.
    pub(super) fn lifted_lower_error(&mut self, i: usize, own: usize) -> String {
        let mut ordered = self.vars[i].lower.to_vec();
        ordered.sort_by_key(|b| match ivar(b) {
            Some(j) if j < own => 1,
            Some(_) => 2,
            None => 0,
        });
        self.vars[i].lower = ordered.into();
        let child = &self.vars[i];
        let bounds = child.lower.iter().map(|b| self.show(b))
            .collect::<Vec<_>>().join(",");
        format!("(compiler.misc.inferred.do.not.conform.to.lower.bounds: {}, {bounds})", child.name)
    }

    pub(super) fn plain_reference_bounds(
        &self,
        variable: usize,
        lower: Option<&Type>,
        params: &[Type],
        actual: Option<(usize, Type)>,
    ) -> Option<Box<PlainBounds>> {
        let origins = self.origins.as_ref()?;
        let owner = origins.first()?.1;
        let mut clauses = WhereClauses::default();
        if params.is_empty() {
            clauses.simple_names = true;
            clauses.variable(self.classes, &self.vars[variable].name, owner);
        }
        // The parameter's type variables precede those seen only in
        // the method declaration, even when declared in reverse order.
        if let Some((index, _)) = &actual {
            visit(&params[*index], &mut |i| clauses.variable(self.classes, &self.vars[i].name, owner));
        }
        if lower.is_none() {
            clauses.formals(self.classes, owner);
        }
        if let Some((_, ty)) = &actual {
            clauses.plain_fresh(self.classes, ty, 0, owner);
        }
        if lower.is_some() {
            clauses.formals(self.classes, owner);
        }
        let mut printer = crate::diagnostics::TypePrinter::new(self.classes).plain();
        if params.is_empty() { printer = printer.simple(); }
        let var = &self.vars[variable];
        let scope = |i| origins.iter().find(|(r, _)| r.contains(&i)).map(|(_, s)| *s);
        let declare = |clauses: &mut WhereClauses<'c>, i: usize| {
            if let Some(scope) = scope(i) {
                clauses.variable(self.classes, &self.vars[i].name, scope);
            }
        };
        let named = |clauses: &WhereClauses<'c>, ty: &Type| {
            crate::syntax::map_inference(ty, &mut |i| {
                let i = i as usize;
                let name = &self.vars[i].name;
                let label = clauses.plain_name(name, scope(i)?).unwrap_or_else(|| name.clone());
                Some(Type::Variable(label.into(), object().into()))
            })
        };
        let reason = if let Some(ty) = lower {
            clauses.plain_fresh(self.classes, ty, 0, owner);
            for bound in var.lower.iter() {
                visit(bound, &mut |i| declare(&mut clauses, i));
            }
            let bounds = var.lower.iter().map(|b| named(&clauses, b)).collect();
            let bounds = clauses.plain_inference_bounds(self.classes, bounds, owner);
            let inferred = clauses.plain_fresh(self.classes, ty, 0, owner);
            crate::messages::text("compiler.misc.inferred.do.not.conform.to.lower.bounds",
                &[&printer.print(&inferred), &printer.print_types(&bounds)])
        } else {
            declare(&mut clauses, variable);
            for bound in var.upper.iter() {
                visit(bound, &mut |i| declare(&mut clauses, i));
            }
            let bounds = var.diagnostic_bounds(Bound::Upper, false)
                .map(|b| named(&clauses, b)).collect();
            let bounds = clauses.plain_inference_bounds(self.classes, bounds, owner);
            let label = clauses.plain_name(&var.name, scope(variable)?).unwrap_or_else(|| var.name.clone());
            crate::messages::text("compiler.misc.incompatible.upper.bounds",
                &[&label, &printer.print_types(&bounds)])
        };
        let params = params.iter().map(|p| named(&clauses, p)).collect::<Vec<_>>();
        Some(Box::new(PlainBounds {
            compact_at: None,
            standalone: actual.map(|(i, t)| (i, clauses.plain_fresh(self.classes, &t, 0, owner))),
            required: crate::diagnostics::TypePrinter::new(self.classes).plain().print_types(&params),
            reason,
            suffix: clauses.render_plain(self.classes),
        }))
    }

    /// The recorded bound failure as javac reports it (`Infer.reportBoundError`).
    pub(super) fn failure_message(&self) -> Option<String> {
        let lifted = self.lifted_from.is_some_and(|own| {
            self.failure
                .is_some_and(|(a, ..)| a >= own && !self.vars[a].diamond_parameter)
        });
        self.format_failure(self.declared_first || lifted, false)
    }

    fn format_failure(&self, declared_first: bool, plain: bool) -> Option<String> {
        self.format_failure_in(declared_first, plain, None)
    }

    fn format_failure_in(
        &self,
        declared_first: bool,
        plain: bool,
        context: Option<(&WhereClauses<'c>, Declaration<'c>)>,
    ) -> Option<String> {
        let mut suffix = String::new();
        let mut message = self.format_failure_detail(declared_first, plain, context, &mut suffix)?;
        message.push_str(&suffix);
        Some(message)
    }

    fn format_failure_detail(
        &self,
        declared_first: bool,
        plain: bool,
        context: Option<(&WhereClauses<'c>, Declaration<'c>)>,
        suffix: &mut String,
    ) -> Option<String> {
        if let Some(conflict) = &self.uninferred_failure
            && !plain
        {
            let (inferred, bounds) = &**conflict;
            return Some(format!(
                "(compiler.misc.inferred.do.not.conform.to.eq.bounds: {}, {})",
                self.show(inferred),
                bounds.iter().map(|t| self.show(t)).collect::<Vec<_>>().join(",")
            ));
        }
        if let Some(conflict) = &self.uninferred_lower
            && !plain
            && self.failure.is_none()
        {
            let (inferred, bounds) = &**conflict;
            return Some(format!(
                "(compiler.misc.inferred.do.not.conform.to.lower.bounds: {}, {})",
                self.show(inferred),
                bounds.iter().map(|t| self.show(t)).collect::<Vec<_>>().join(",")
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
            shown
        };
        let display = |shown: &[Type]| {
            shown.iter().map(|b| {
                if let Some((clauses, caller)) = context {
                    self.named(&clauses.caller_type(self.classes, b, caller))
                } else if plain {
                    self.named(b)
                } else {
                    self.shown(&self.caller_labels(b))
                }
            }).collect::<Vec<_>>()
        };
        let original = list(first);
        let first_bounds = display(&original);
        let second_bounds = if first != second {
            display(&list(second))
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
            use crate::messages::text;
            if first == Bound::Upper && second == Bound::Upper
                && let Some((_, scope)) = self.origins.iter().flatten().find(|(r, _)| r.contains(&a))
            {
                let mut clauses = WhereClauses::default();
                let mut names = crate::diagnostics::names::SimpleNames::new(true);
                if let Some(method) = scope.1 {
                    names.add_method(self.classes, scope.0, method);
                }
                for bound in &first_bounds {
                    names.add(self.classes, bound);
                }
                clauses.variable(self.classes, &var.name, *scope);
                // A lifted variable can refer back to another method's bounds.
                let origin = |i| self.origins.iter().flatten().find(|(r, _)| r.contains(&i)).map(|(_, d)| *d);
                let mut first_bounds = first_bounds;
                for (bound, shown) in original.iter().zip(&mut first_bounds) {
                    if let Some(i) = ivar(bound)
                        && let Some(owner) = origin(i)
                    {
                        clauses.variable(self.classes, &self.vars[i].name, owner);
                        *shown = clauses.plain_type(shown, owner);
                        if let Some(method) = owner.1 {
                            names.add_method(self.classes, owner.0, method);
                        }
                    }
                }
                let bounds = clauses.plain_inference_bounds(self.classes, first_bounds, *scope);
                let label = clauses.plain_name(&var.name, *scope).unwrap_or_else(|| var.name.clone());
                let types = printer.plain().names(&names).print_types(&bounds);
                clauses.names = Some(Box::new(names));
                *suffix = clauses.render_plain(self.classes);
                return Some(text("compiler.misc.incompatible.upper.bounds", &[&label, &types]));
            }
            let mut printer = printer.plain();
            let mut names;
            if context.is_some() {
                names = crate::diagnostics::names::SimpleNames::new(true);
                for ty in first_bounds.iter().chain(&second_bounds) {
                    names.add(self.classes, ty);
                }
                printer = printer.names(&names);
            }
            let first_types = printer.print_types(&first_bounds);
            if first == second {
                let key = format!("compiler.misc.incompatible.{}.bounds", key(first));
                return Some(text(&key, &[&var.name, &first_types]));
            }
            let bounds = |kind, types: &str| {
                text(&format!("compiler.misc.{}.bounds", key(kind)), &[&types])
            };
            let first_bounds = bounds(first, &first_types);
            let second_bounds = bounds(second, &printer.print_types(&second_bounds));
            let key = "compiler.misc.incompatible.bounds";
            return Some(text(key, &[&var.name, &first_bounds, &second_bounds]));
        }
        let name = match var.declared {
            Some(_) => crate::diagnostics::TypePrinter::new(self.classes).print(&var.shown_type()),
            None => self.variable_label(&var.name),
        };
        Some(if first == second {
            format!(
                "(compiler.misc.incompatible.{}.bounds: {}, {})",
                key(first),
                name,
                printer.print_types(&first_bounds)
            )
        } else {
            format!(
                "(compiler.misc.incompatible.bounds: {}, (compiler.misc.{}.bounds: {}), (compiler.misc.{}.bounds: {}))",
                name,
                key(first),
                printer.print_types(&first_bounds),
                key(second),
                printer.print_types(&second_bounds)
            )
        })
    }

    fn failure_clauses(&mut self) -> Option<WhereClauses<'c>> {
        self.failure_clauses_with_labels(false)
    }

    fn failure_clauses_with_labels(&mut self, plain: bool) -> Option<WhereClauses<'c>> {
        self.failure_clauses_in(plain, None)
    }

    fn failure_clauses_in(&mut self, plain: bool, caller: Option<Declaration<'c>>) -> Option<WhereClauses<'c>> {
        let mut clauses = WhereClauses::default();
        if plain || self.classes.where_clauses.get() || self.classes.disambiguate_tvars.get() {
            let trace = self.trace.as_ref()?;
            let (failed, first, second) = self.failure?;
            let collect = |clauses: &mut WhereClauses<'c>, i: usize| {
                if let Some(scope) = trace.declaration(i) {
                    clauses.variable(self.classes, &self.vars[i].name, scope);
                }
            };
            collect(&mut clauses, failed);
            let var = &self.vars[failed];
            for kind in [first, second] {
                for ty in var.diagnostic_bounds(kind, false) {
                    if let Some(caller) = caller {
                        clauses.visit(self.classes, ty, caller);
                    }
                    visit(ty, &mut |i| collect(&mut clauses, i));
                }
            }
            if plain || self.classes.disambiguate_tvars.get() {
                for (i, var) in self.vars.iter_mut().enumerate() {
                    if let Some(scope) = trace.declaration(i)
                        && let Some(label) = (if plain {
                            clauses.plain_name(&var.name, scope)
                        } else {
                            clauses.variable_label(&var.name, scope)
                        })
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
            let captured = types::capture_at(self.classes, input.clone(), CaptureSite::of(input));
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

    pub(super) fn result_mismatch(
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
                return crate::messages::text(
                    "compiler.misc.inferred.do.not.conform.to.upper.bounds",
                    &[&printer.print(value), &printer.print_types(&upper)],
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
            return crate::messages::text(
                "compiler.misc.inconvertible.types",
                &[&printer.print(&self.named(result)), &printer.print(target)],
            );
        }
        // Nested invocations do not propagate the variables they drop.
        let dropped = |i: usize| self.merges.as_ref()
            .is_some_and(|m| m.own.contains(&i) || m.kept.iter().any(|&(b, _)| b == i));
        let vars = variable_names(self.vars.iter().enumerate().filter(|&(i, _)| !dropped(i)).map(|(_, v)| v));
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
                var.capture.as_ref()?;
                // The bound that replaced a conflicting capture.
                if let Some(bound) = var.eq.iter().find(|t| proper(t) && !matches!(t, Type::Capture(_))) {
                    return Some(bound.clone());
                }
                if !var.eq.iter().all(|t| matches!(t, Type::Capture(_))) || !var.lower.is_empty() {
                    return None;
                }
                if var.upper.iter().all(proper) {
                    return None;
                }
                let upper: Vec<Type> = var.upper.iter().map(|t| substitute(t, &known)).collect();
                if !upper.iter().all(proper) {
                    return None;
                }
                types::glb(self.classes, upper).non_error()
            })
            .collect()
    }

    /// A variable's name as the rich formatter shows it, numbered when the message has
    /// another variable of that name.
    fn variable_label(&self, name: &str) -> String {
        if !self.classes.disambiguate_tvars.get() {
            return name.to_owned();
        }
        crate::diagnostics::TypePrinter::new(self.classes)
            .print(&Type::Variable(name.into(), object().into()))
    }

    /// The type variables of an argument's bound under the labels its caller sees them by,
    /// which the inference variables of the same name do not share.
    fn caller_labels(&self, t: &Type) -> Type {
        let Some(names) = self.classes.simple_names() else {
            return t.clone();
        };
        let names = names.borrow();
        if names.caller_variables.is_empty() {
            return t.clone();
        }
        crate::syntax::map_variables(t, &|name, bound| {
            let (_, label) = names.caller_variables.iter().find(|(n, _)| n == name)?;
            Some(Type::Variable(label.as_str().into(), bound.clone().into()))
        })
    }

    pub(super) fn named(&self, t: &Type) -> Type {
        self.named_by(t, &|var| Type::Variable(var.name.clone().into(), object().into()))
    }

    /// `named` for a raw diagnostic.
    fn shown(&self, t: &Type) -> Type {
        self.named_by(t, &Var::shown_type)
    }

    fn named_by(&self, t: &Type, name: &dyn Fn(&Var) -> Type) -> Type {
        crate::syntax::map_inference(t, &mut |i| {
            let var = self.vars.get(i as usize)?;
            Some(match &var.capture {
                Some(capture) => {
                    let mut capture = CapturedType::clone(capture);
                    capture.wildcard = self.named_by(&capture.wildcard, name);
                    capture.upper = self.named_by(&capture.upper, name);
                    Type::Capture(capture.into())
                }
                None => name(var),
            })
        })
    }

    pub(in crate::compile) fn show(&self, t: &Type) -> String {
        crate::diagnostics::TypePrinter::new(self.classes).print(&self.shown(t))
    }
}

impl<'e> Solver<'_, '_, 'e> {
    pub(super) fn resolution_error(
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
                let a = types::capture_at(self.classes, a.clone(), CaptureSite::of(a));
                return Some(format!(
                    "(compiler.misc.infer.{key}: {vars}, (compiler.misc.inconvertible.types: {}, {}))",
                    self.show(&a),
                    self.show(&p)
                ));
            }
        }
        Some(reason)
    }
}

fn variable_names<'a>(variables: impl IntoIterator<Item = &'a SharedVar>) -> String {
    variables
        .into_iter()
        .filter(|v| !v.name.is_empty())
        .map(|v| v.shown())
        .collect::<Vec<_>>()
        .join(",")
}

pub(super) fn argument_inference_error<'a>(
    variables: impl IntoIterator<Item = &'a SharedVar>,
    varargs: bool,
    reason: String,
) -> String {
    let key = if varargs {
        "varargs.argument.mismatch"
    } else {
        "no.conforming.assignment.exists"
    };
    let names = variable_names(variables);
    format!("(compiler.misc.infer.{key}: {names}, {reason})")
}

pub(in crate::compile) fn nested_applicability_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    arg: &Expr,
    index: usize,
) -> Option<String> {
    let mut solver = Solver::new(ctx.classes);
    solver.overload_phase = true;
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
    if solver.return_compatible(&result, &formal).is_ok() {
        if let Some(error) = solver.wildcard_intersection_error(&formal) {
            return Some(error);
        }
        if solver.solve().is_some() {
            return None;
        }
    }
    solver.format_failure(generic, false)
}

/// javac's check phase for an applicable method whose arguments
/// instantiate to a type that does not convert to the instantiated formal, as when a raw
/// lower bound passed an upper bound unchecked.
pub(in crate::compile) fn check_phase_mismatch(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    actual: &[Type],
    target: Option<&Type>,
) -> Option<(String, Option<String>)> {
    if method.fixed_parameters || !method.generic() || method.flags & VARARGS != 0 {
        return None;
    }
    let plain = ctx.diagnostics.is_none();
    // A raw lower bound may solve an inference variable constrained by
    // the target. That does not make the enclosing parameterized types
    // convertible when the argument is checked again (JLS 18.5.2.2).
    let standalone = target.is_some()
        && method.driver_inapplicable.is_none()
        && method.target_error.is_none()
        && actual.iter().any(|a| !a.direct_arguments().is_empty())
        && !args.iter().any(functional_result);
    if plain && !standalone {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let MethodType { params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    if params.len() != args.len() {
        return None;
    }
    let own = solver.vars.len();
    let mut checks = vec![];
    for (arg, formal) in args.iter().zip(&params) {
        if matches!(arg, Expr::Call(_, _, _, None, _)) && poly_argument(ctx, arg) {
            let actual = solver.lift_call(ctx, arg)?;
            solver.return_compatible(&actual, formal).ok()?;
            checks.push((actual, formal));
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
    if checks.is_empty()
        && standalone
        && !proper(&result)
        && solver.vars.len() == own
        && solver.vars.iter().any(|var| {
            var.eq.iter().any(|t| !t.direct_arguments().is_empty())
                && var.lower.iter().any(|t| matches!(t, Type::Object(_)))
        })
    {
        checks.extend(actual.iter().cloned().zip(&params));
    } else if plain || checks.is_empty() {
        return None;
    }
    let values = solver.clone().solve()?;
    for (actual, formal) in checks {
        let from = Solver::apply(&actual, &values);
        let required = Solver::apply(formal, &values);
        if !proper(&from) || !proper(&required) || ctx.convertible(&from, &required, true).ok()? {
            continue;
        }
        let raw = format!(
            "(compiler.misc.infer.no.conforming.assignment.exists: {}, (compiler.misc.inconvertible.types: {}, {}))",
            variable_names(&solver.vars),
            solver.show(&from),
            solver.show(&required)
        );
        let message = plain.then(|| {
            use crate::messages::msg;
            let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes).plain().simple();
            let why = msg!("compiler.misc.inconvertible.types", printer.print(&from), printer.print(&required));
            let why = msg!("compiler.misc.infer.no.conforming.assignment.exists", variable_names(&solver.vars), why);
            let mut text = msg!("compiler.err.prob.found.req", why);
            let mut clauses = WhereClauses::default();
            clauses.simple_names = true;
            clauses.formals(ctx.classes, Declaration(method.owner, Some(method.method)));
            text.push_str(&clauses.render_plain(ctx.classes));
            text
        });
        return Some((raw, message));
    }
    None
}

/// A nested call's declared class result with its variables uninferred, as `Object`.
pub(in crate::compile) fn recovered_result(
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
pub(in crate::compile) fn uninferred_nested_failure(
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

pub(in crate::compile) fn inferred_argument_error(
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
    if ctx.classes.where_clauses.get() || ctx.classes.disambiguate_tvars.get() {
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
            variables: solver.vars.iter().map(|var| var.shown().into_owned()).collect(),
            methods,
            mismatch: reason,
            varargs: expanded,
            deferred,
        })
    })
}

/// An argument that no longer fits its parameter after javac's `instantiateAsUninferredVars`.
pub(in crate::compile) struct UninferredMismatch {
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
pub(in crate::compile) fn uninferred_argument_mismatch(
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
    let hidden = types::hidden_parameters(method.owner, method);
    let args = args.get(hidden..)?;
    let varargs = method.flags & VARARGS != 0;
    let fixed = params.len().checked_sub(usize::from(varargs))?;
    let element = match params.last() {
        Some(Type::Array(element, _)) if varargs => Some(&**element),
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
            types::glb(ctx.classes, upper).non_error()?
        };
        solver.vars[a].eq.push(value);
    }
    let mut prefix = super::fresh_prefix("uninferred.");
    if ctx.classes.plain_from_raw() {
        // Each candidate has its own variables.
        prefix = format!("{prefix}{}.", method.descriptor()).into();
    }
    solver.fresh_prefix = Some(prefix);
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
            variables: solver.vars.iter().map(|var| var.shown().into_owned()).collect(),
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
            let Type::Parameterized(_, actuals) = types::as_super(classes, s, name).ok()?? else {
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
        _ => types::assignable(classes, s, t).ok(),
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

pub(in crate::compile) fn known_callback_inputs(ctx: &Context<'_, '_>, call: &Expr) -> bool {
    let mut solver = Solver::new(ctx.classes);
    solver.lift_call(ctx, call).is_some()
        && !solver.deferred.is_empty()
        && solver
            .deferred
            .iter()
            .all(|arg| solver.proper_callback_inputs(ctx, &arg.formal))
}

impl<'c, 'l> Solver<'c, 'l, '_> {
    fn for_callback_error(classes: &'c Classes<'l>, plain: bool, upper_only: bool) -> Self {
        let mut solver = Solver::new(classes);
        if plain {
            solver.origins = Some(vec![]);
        }
        if !upper_only {
            solver.trace = Some(Box::default());
            solver.proper_first = true;
        }
        solver.jls = true;
        solver.infer_captures = true;
        solver.uninferred_nodes = true;
        solver
    }
}

pub(in crate::compile) struct ForwardConflict {
    pub(super) inferred: String,
    pub(super) child: String,
}

impl ForwardConflict {
    fn bounds(&self, target: &Type) -> Vec<Type> {
        let fresh = |name: &str, upper: Type| Type::Variable(
            format!("{}{}", crate::syntax::FRESH_VARIABLE, name).into(), upper.into(),
        );
        let inferred = fresh(&self.inferred, target.clone());
        let mut bounds = vec![inferred.clone(), fresh(&self.child, inferred), target.clone()];
        if !is_object(target) { bounds.push(object()); }
        bounds
    }

    pub(in crate::compile) fn raw(&self, classes: &Classes<'_>, target: &Type) -> String {
        let mut printer = crate::diagnostics::TypePrinter::new(classes);
        let bounds = self.bounds(target);
        format!("(compiler.misc.inferred.do.not.conform.to.upper.bounds: {}, {})",
            printer.print(&bounds[0]), printer.print_types(&bounds[1..]))
    }

    pub(in crate::compile) fn plain_reason(
        &self, classes: &Classes<'_>, target: &Type, owner: &Class,
    ) -> (String, String) {
        let mut clauses = WhereClauses::default();
        clauses.simple_names = true;
        let bounds = clauses.plain_inference_bounds(classes, self.bounds(target), Declaration(owner, None));
        let mut printer = crate::diagnostics::TypePrinter::new(classes).simple();
        let reason = crate::messages::text("compiler.misc.inferred.do.not.conform.to.upper.bounds",
            &[&printer.print(&bounds[0]), &printer.print_types(&bounds[1..])]);
        (reason, clauses.render_plain(classes))
    }

    pub(in crate::compile) fn plain(
        &self, classes: &Classes<'_>, target: &Type, owner: &Class, lambda: bool,
    ) -> String {
        use crate::messages::message;
        let (reason, suffix) = self.plain_reason(classes, target, owner);
        let mut reason = reason.replace('\n', "\n  ");
        if lambda {
            reason = message("compiler.misc.incompatible.ret.type.in.lambda", &[&reason]);
        }
        let mut text = message("compiler.err.prob.found.req", &[&reason]);
        text.push_str(&suffix);
        text
    }
}

pub(in crate::compile) enum LinkedFailure {
    Input(usize, String),
    Argument(String, String, bool),
    // Compact and verbose forms share the reason and the where-clause.
    PlainFixed { reason: String, suffix: String, conflict: Option<(String, String)> },
    Specific { reason: String, suffix: String, conflict: Option<(String, String)> },
}

// Reproduce the insertion order of the forwarding variable's lower bounds.
// javac checks one action per variable per round in declaration order. A new
// upper bound has one extra action for checking other upper bounds. A simple
// topological order misses e.g. a grandchild declared before its parent.
fn forwarding_order(vars: &[(String, Option<usize>)], root: usize) -> Vec<usize> {
    let n = vars.len();
    // Direct children always come first. Avoid computing transitive bounds
    // for a large signature; keep other descendants in declaration order.
    if n > 32 || vars.iter().all(|(_, p)| p.is_none_or(|i| i == root)) {
        let direct = (0..n).filter(|&i| vars[i].1 == Some(root));
        let other = (0..n).filter(|&i| i != root && vars[i].1 != Some(root));
        return direct.chain(other).chain([root]).collect();
    }
    enum Action { Check, UpperPair, Propagate }
    use Action::*;
    #[derive(Default)]
    struct Var {
        upper: Vec<usize>,
        lower: Vec<usize>,
        queue: std::collections::VecDeque<(Action, bool, usize)>,
    }
    impl Var {
        fn bounds(&self, upper: bool) -> &[usize] {
            if upper { &self.upper } else { &self.lower }
        }
        fn add(&mut self, upper: bool, t: usize) {
            let bounds = if upper { &mut self.upper } else { &mut self.lower };
            if bounds.contains(&t) { return; }
            bounds.push(t);
            self.queue.push_back((Check, upper, t));
            if upper { self.queue.push_back((UpperPair, upper, t)); }
            self.queue.push_back((Propagate, upper, t));
        }
    }
    let mut state = (0..n).map(|_| Var::default()).collect::<Vec<_>>();
    for (i, (_, parent)) in vars.iter().enumerate() {
        state[i].add(true, parent.unwrap_or(n)); // Object
    }
    state[root].add(false, n + 1); // concrete argument
    while state[root].lower.len() < n && state.iter().any(|v| !v.queue.is_empty()) {
        for i in 0..n {
            let Some((action, upper, t)) = state[i].queue.pop_front() else { continue; };
            if matches!(action, UpperPair) { continue; }
            if matches!(action, Propagate) && t < n {
                state[t].add(!upper, i);
                for j in (0..state[t].bounds(upper).len()).rev() {
                    let b = state[t].bounds(upper)[j];
                    state[i].add(upper, b);
                }
            }
            // javac prepends new bounds, so the newest one is visited first.
            for j in (0..state[i].bounds(!upper).len()).rev() {
                let other = state[i].bounds(!upper)[j];
                if matches!(action, Check) {
                    let (lo, hi) = if upper { (other, t) } else { (t, other) };
                    if hi < n { state[hi].add(false, lo); }
                    else if lo < n { state[lo].add(true, hi); }
                } else if other < n {
                    state[other].add(upper, t);
                }
            }
        }
    }
    let mut order = std::mem::take(&mut state[root].lower);
    order.remove(0); // caller reports the argument separately
    order.push(root);
    order
}

// A proper class bound leaves the non-Object overload in play.
// Its target can conflict with the boxed operand before the
// wrapper is checked against the fresh callback result.
fn fixed_target_conflict(
    ctx: &Context<'_, '_>,
    solver: &Solver<'_, '_, '_>,
    [t, mid, r]: [usize; 3],
    owner: Declaration<'_>,
    (variables, root, scope): (&[(String, Option<usize>)], usize, Declaration<'_>),
    ty: &Type,
    target: &Type,
    branch: Option<&str>,
) -> (String, String) {
    let upper = [target.clone(), solver.named(&inference(t)), object(), solver.named(&inference(mid))];
    let order = if variables.is_empty() { Vec::new() } else { forwarding_order(variables, root) };
    let mut lower = vec![ty.clone()];
    lower.extend(order.iter().map(|&i| Type::Variable(variables[i].0.clone().into(), object().into())));
    let v = &solver.vars[r].name;
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes);
    if ctx.diagnostics.is_some() {
        let upper = printer.print_types(&upper);
        let lower = printer.print_types(&lower);
        let reason = format!(
            "(compiler.misc.incompatible.bounds: {v}, (compiler.misc.upper.bounds: {upper}), (compiler.misc.lower.bounds: {lower}))",
        );
        return (reason, String::new());
    }
    use crate::messages::message;
    let mut clauses = WhereClauses::default();
    clauses.variable(ctx.classes, v, owner);
    clauses.variable(ctx.classes, &solver.vars[t].name, owner);
    clauses.variable(ctx.classes, &solver.vars[mid].name, owner);
    for &i in &order {
        clauses.variable(ctx.classes, &variables[i].0, scope);
    }
    let mut printer = printer.plain();
    let label = clauses.plain_name(v, owner).unwrap_or_else(|| v.clone());
    let upper = upper.map(|bound| clauses.plain_type(&bound, owner));
    for var in &mut lower[1..] {
        *var = clauses.plain_type(var, scope);
    }
    let upper = message("compiler.misc.upper.bounds", &[&printer.print_types(&upper)]);
    let lower = message("compiler.misc.lower.bounds", &[&printer.print_types(&lower)]);
    let mut reason = message("compiler.misc.incompatible.bounds", &[&label, &upper, &lower]);
    if let Some(key) = branch { reason = message(key, &[&reason]); }
    (reason, clauses.render_plain(ctx.classes))
}

fn direct_result_error(ctx: &Context<'_, '_>, solver: &Solver<'_, '_, '_>, r: usize, actual: &Type) -> String {
    let from = crate::diagnostics::TypePrinter::new(ctx.classes).print(actual);
    let to = &solver.vars[r].name;
    let detail = format!("(compiler.misc.inconvertible.types: {from}, {to})");
    argument_inference_error(&solver.vars, false,
        format!("(compiler.misc.incompatible.ret.type.in.lambda: {detail})"))
}

fn conflicting_operand(
    ctx: &Context<'_, '_>,
    input: &Expr,
    params: &[String],
    parameter: &Type,
    arg: &Expr,
) -> Option<(Type, Type, bool)> {
    let actual = match arg {
        Expr::Name(n, _) if params.contains(n) => Some(parameter.clone()),
        Expr::Int(_) | Expr::String(_) | Expr::Long(_) | Expr::Double(_) | Expr::Float(_)
        | Expr::Char(_) | Expr::Boolean(_) => ctx.evidence(arg),
        Expr::New(ty, a, false, _) if is_object(ty) && a.values.is_empty() => Some(object()),
        Expr::ReferenceCast(_, inner, ..) if matches!(inner.as_ref(), Expr::Null) => ctx.evidence(arg),
        _ => None,
    }?;
    // A direct or forwarded result has to meet
    // the input bounds. An unchecked conversion still admits a
    // solution. Diagnose the original operand before boxing.
    let factory = applicability::single_variable_factory(ctx, input)?;
    let ty = boxed(&actual).unwrap_or_else(|| actual.clone());
    if !matches!(ty, Type::Object(_)) || !factory.declared_conflict(0, &ty, &mut [None], true) {
        return None;
    }
    let recursive = factory.vars[0].recursive_upper(0);
    if !recursive {
        // An intersection cannot contain two unrelated classes or
        // two incompatible parameterizations of the same supertype.
        let class = |t: &Type| t.declared_name().and_then(|n| ctx.classes.get(n).ok())
            .is_some_and(|c| c.flags & INTERFACE == 0);
        let upper = factory.vars[0].upper.first()?;
        let different_arguments = matches!(upper, Type::Parameterized(name, _) if
            matches!(types::as_super(ctx.classes, &ty, name).ok()?, Some(Type::Parameterized(..)))
            && !factory.assignable(&ty, upper));
        if !different_arguments && (!class(&ty) || !class(upper) || factory.assignable(&ty, upper)
            || factory.assignable(upper, &ty))
        {
            return None;
        }
    }
    Some((actual, ty, recursive))
}

// With V <: U <: T, V still extends only the fresh U, not the standalone
// first argument. Check the bound on <X extends C> X f(X) before erasure.
fn bounded_lambda_input(
    ctx: &Context<'_, '_>, body: &Expr, v: &str, u: &str,
) -> Option<LinkedFailure> {
    let Expr::Call(None, name, params, None, Some(call)) = body else { return None; };
    let (site, methods) = applicability::invoked_methods(ctx, None, name, params)?;
    let [m] = methods.as_slice() else { return None; };
    if !m.generic() || m.raw_receiver || m.fixed_parameters || m.flags & VARARGS != 0 { return None; }
    let mut probe = Solver::new(ctx.classes);
    let signature = probe.method_type(m.owner, site.as_ref(), m)?;
    let [ty] = signature.params.as_slice() else { return None; };
    let id = ivar(ty)?;
    if probe.vars.len() != 1 || signature.result != *ty || probe.vars[id].upper.iter().all(is_object) {
        return None;
    }
    let plain = ctx.diagnostics.is_none();
    let mut clauses = WhereClauses::default();
    let name = if plain {
        let owner = Declaration(m.owner, Some(m.method));
        clauses.formals(ctx.classes, owner);
        let [shown, _] = clauses.plain_fresh_pair(owner, [
            (v.to_owned(), Type::Variable(u.to_owned().into(), object().into())),
            (u.to_owned(), object()),
        ]);
        if let Some(label) = clauses.plain_name(&probe.vars[id].name, owner) {
            probe.vars[id].name = label;
        }
        shown
    } else { v.to_owned() };
    let actual = Type::Variable(name.clone().into(), object().into());
    probe.argument_compatible(&actual, ty).err()?;
    let reason = probe.format_failure(false, plain)?;
    let x = &probe.vars[id].name;
    let text = if plain {
        use crate::messages::{kind, message};
        let owner = crate::diagnostics::TypePrinter::new(ctx.classes).plain().class_name(&m.owner.name);
        let mut text = message("compiler.err.cant.apply.symbol", &[
            &kind(false, "method"), &m.name, x, &name, &kind(false, m.owner.diagnostic_kind()), &owner,
            &reason.replace('\n', "\n  "),
        ]);
        text.push_str(&clauses.render_plain(ctx.classes));
        text
    } else {
        format!("compiler.err.cant.apply.symbol: kindname.method, {}, {x}, {name}, kindname.{}, {}, {reason}",
            m.name, m.owner.diagnostic_kind(), ctx.classes.symbol_name(&m.owner.name))
    };
    Some(LinkedFailure::Input(call.selector, text))
}

// A recursive input to T can leave U and V fresh in
// <T, U extends T, V extends U> V link(T, U, Function<U,V>).
// Check a callback independent of U before substituting its bound.
pub(in crate::compile) fn linked_result_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    branch: Option<&str>,
    fixed_input: bool,
    alternate: Option<&Type>,
) -> Option<LinkedFailure> {
    let [input @ Expr::Call(_, _, inner, None, _), rest @ .., Expr::Lambda(l)] = args else { return None; };
    let sibling = !matches!(rest, [] | [Expr::Null]);
    if sibling && fixed_input { return None; }
    if !inner.is_empty() || !method.generic() || method.fixed_parameters || method.flags & VARARGS != 0
        || l.params.len() != 1 || !l.explicit_types.is_empty()
    {
        return None;
    }
    let mut results = specificity::lambda_results(l);
    if branch.is_some() && !fixed_input {
        results.retain(|e| !matches!(e, Expr::Null));
    }
    let [expr] = results.as_slice() else { return None };
    let body = applicability::sole_non_null_result(expr)?;
    let direct_operand = fixed_input && !matches!(body, Expr::Call(..)) && std::ptr::eq(*expr, body);
    let parameter = !fixed_input && matches!(body, Expr::Call(None, _, params, None, _)
        if matches!(params.as_slice(), [Expr::Name(n, _)] if l.params.contains(n)));
    if !direct_operand && !parameter {
        let mut leaf = body;
        loop {
            let Expr::Call(None, _, args, None, _) = leaf else { return None };
            match args.as_slice() {
                [] | [Expr::Null | Expr::Int(_) | Expr::String(_)] => break,
                [Expr::Long(_) | Expr::Double(_) | Expr::Float(_) | Expr::Char(_) | Expr::Boolean(_)]
                    if fixed_input && std::ptr::eq(leaf, body) => break,
                [Expr::Name(n, _)] if fixed_input && l.params.contains(n) => break,
                [Expr::ReferenceCast(_, inner, ..)] if fixed_input && std::ptr::eq(leaf, body)
                    && matches!(inner.as_ref(), Expr::Null) => break,
                [Expr::New(ty, a, false, _)] if fixed_input && is_object(ty) && a.values.is_empty() => break,
                [arg] => leaf = arg,
                [arg, Expr::Null] | [Expr::Null, arg] if fixed_input => leaf = arg,
                _ => return None,
            }
        }
    }
    let direct_factory = fixed_input
        && matches!(body, Expr::Call(None, _, child, None, _) if child.is_empty());
    let mut null_argument = false;
    let mut fixed_argument = None;
    let mut forwarded_subtype = false;
    let subtype_result = if fixed_input && !direct_factory && !direct_operand {
        let Expr::Call(None, name, child, None, _) = body else { return None; };
        let arg = match child.as_slice() {
            [arg] | [arg, Expr::Null] | [Expr::Null, arg] => arg,
            _ => return None,
        };
        let (site, methods) = applicability::invoked_methods(ctx, None, name, child)?;
        let [wrapper] = methods.as_slice() else { return None; };
        let mut forwarding = Solver::new(ctx.classes);
        let sig = forwarding.method_type(wrapper.owner, site.as_ref(), wrapper)?;
        if sig.params.len() != child.len() { return None; }
        if sig.params.iter().all(|p| *p == sig.result) {
            // A sole null adds neither a lower bound nor a nested inference
            // variable. The wrapper can still fail on its own upper bounds.
            null_argument = matches!(child.as_slice(), [Expr::Null]);
            if !null_argument && !matches!(arg, Expr::Call(_, _, inner, None, _) if inner.is_empty()) {
                let root = ivar(&sig.result)?;
                if child.len() != 1 || !forwarding.vars[root].upper.iter().all(is_object)
                    || (0..forwarding.vars.len()).any(|i| i != root && forwarding.declared_parent(i).is_none())
                {
                    return None;
                }
                if let Expr::Call(None, name, args, None, _) = arg {
                    let (site, methods) = applicability::invoked_methods(ctx, None, name, args)?;
                    let [inner] = methods.as_slice() else { return None };
                    let mut nested = Solver::new(ctx.classes);
                    let sig = nested.method_type(inner.owner, site.as_ref(), inner)?;
                    let [parent] = sig.params.as_slice() else { return None };
                    if forwarding.vars.len() != 1 || nested.vars.len() != 2 || args.len() != 1
                        || ivar(parent) != Some(0) || ivar(&sig.result) != Some(1)
                        || nested.declared_parent(1) != Some(0)
                        || !nested.vars[0].upper.iter().all(is_object)
                    {
                        return None;
                    }
                    forwarded_subtype = true;
                } else {
                    let scope = Declaration(wrapper.owner, Some(wrapper.method));
                    let names = forwarding.vars.iter().enumerate()
                        .map(|(i, v)| (v.name.clone(), forwarding.declared_parent(i))).collect::<Vec<_>>();
                    fixed_argument = Some((arg, root, names, scope));
                }
            }
            None
        } else {
            // In <X,Y extends X> Y low(X) and <X,Y> Y consume(X),
            // the argument constrains X but leaves Y without a lower bound.
            let [param] = sig.params.as_slice() else { return None; };
            let x = ivar(param)?;
            let y = ivar(&sig.result)?;
            if forwarding.vars.len() != 2 || x == y
                || !forwarding.vars[y].upper.iter().all(|b| is_object(b) || ivar(b) == Some(x))
                || !forwarding.vars[x].upper.iter().all(is_object)
                || forwarding.vars[y].declared_upper_count != 1
            {
                return None;
            }
            Some(y)
        }
    } else { None };
    let mut solver = Solver::for_callback_error(ctx.classes, true, false);
    let sig = solver.method_type(method.owner, receiver, method)?;
    let parent = if !fixed_input
        && matches!(body, Expr::Call(None, _, _, None, _))
    {
        applicability::parent_callback_variables(ctx, &solver, &sig, args).or_else(|| {
            if !matches!(rest, [Expr::Null]) || !matches!(body, Expr::Call(None, _, a, None, _) if a.len() == 1) {
                return None;
            }
            applicability::ordered_parent_chain(ctx, &solver, &sig, args, true)
        })
    } else { None };
    if sibling && parent.is_none() { return None; }
    let (t, mid, r) = if let Some(chain) = parent {
        chain
    } else if fixed_input {
        // A proper lambda input allows constraints on the result to
        // be incorporated before a target is chosen for the branch.
        let r = ivar(&sig.result)?;
        let mid = solver.declared_parent(r)?;
        let t = solver.declared_parent(mid)?;
        let (_, inputs, output) = ctx.functional_signature(sig.params.last()?).ok()?;
        if !(t < mid && mid < r) || !solver.vars[t].upper.iter().all(is_object)
            || sig.params.len() != args.len() || ivar(&sig.params[0]) != Some(t)
            || output != sig.result || !matches!(inputs.as_slice(), [ty] if proper(ty))
        {
            return None;
        }
        let incompatible_operand = |arg| conflicting_operand(ctx, input, &l.params, &inputs[0], arg);
        if direct_operand {
            let (actual, ty, recursive) = incompatible_operand(body)?;
            let specific = alternate.filter(|t| !recursive && t.reference() && proper(t));
            let owner = Declaration(method.owner, Some(method.method));
            let conflict = specific.filter(|target| !solver.assignable(&ty, target)).map(|target| {
                fixed_target_conflict(ctx, &solver, [t, mid, r], owner, (&[], 0, owner), &ty, target, branch)
            });
            solver.argument(ctx, input, &sig.params[0])?;
            if ctx.diagnostics.is_none() {
                let mismatch = LambdaMismatch::Direct(&actual, r, mid, object());
                let (reason, suffix) = plain_lambda_failure(&mut solver, branch, Some(mismatch))?;
                if specific.is_some() {
                    return Some(LinkedFailure::Specific { reason, suffix, conflict });
                }
                return Some(LinkedFailure::PlainFixed { reason, suffix, conflict: None });
            }
            let reason = direct_result_error(ctx, &solver, r, &actual);
            if specific.is_some() {
                return Some(LinkedFailure::Specific { reason, suffix: String::new(), conflict });
            }
            return Some(LinkedFailure::Argument(reason.clone(), reason, false));
        }
        if let Some((arg, root, names, scope)) = fixed_argument {
            let name = names[root].0.clone();
            let (actual, ty, recursive) = incompatible_operand(arg)?;
            let specific = alternate.filter(|t| !recursive && t.reference() && proper(t));
            let owner = Declaration(method.owner, Some(method.method));
            let conflict = specific.filter(|target| !solver.assignable(&ty, target)).map(|target| {
                fixed_target_conflict(ctx, &solver, [t, mid, r], owner, (&names, root, scope), &ty, target, branch)
            });
            if ctx.diagnostics.is_none() {
                use crate::messages::message;
                let mut clauses = WhereClauses::default();
                clauses.formals(ctx.classes, scope);
                let bounds = [solver.named(&inference(t)), object(), solver.named(&inference(mid))];
                let to = clauses.plain_fresh_chain(ctx.classes, owner, &name, &solver.vars[r].name, bounds);
                let label = names.iter().map(|(n, _)| clauses.plain_name(n, scope).unwrap_or_else(|| n.clone()))
                    .collect::<Vec<_>>().join(",");
                let from = clauses.plain_print(ctx.classes, &actual, owner);
                let detail = message("compiler.misc.inconvertible.types", &[&from, &to]);
                let mut reason = message("compiler.misc.infer.no.conforming.assignment.exists", &[&label, &detail]);
                if let Some(key) = branch {
                    reason = message(key, &[&reason]);
                }
                let suffix = clauses.render_plain(ctx.classes);
                let conflict = conflict.or_else(|| {
                    let target = specific?;
                    let mut extra = WhereClauses::default();
                    extra.formals(ctx.classes, scope);
                    let upper = [target.clone(), solver.named(&inference(t)), object(), solver.named(&inference(mid))];
                    extra.plain_fresh_chain(ctx.classes, owner, &name, &solver.vars[r].name, upper);
                    Some((reason.clone(), extra.render_plain(ctx.classes)))
                });
                return Some(if specific.is_some() { LinkedFailure::Specific { reason, suffix, conflict } }
                    else { LinkedFailure::PlainFixed { reason, suffix, conflict: None } });
            }
            let from = crate::diagnostics::TypePrinter::new(ctx.classes).print(&actual);
            let labels = names.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(",");
            let reason = format!("(compiler.misc.infer.no.conforming.assignment.exists: {labels}, (compiler.misc.inconvertible.types: {from}, {name}))");
            if specific.is_some() {
                return Some(LinkedFailure::Specific { reason, suffix: String::new(), conflict });
            }
            return Some(LinkedFailure::Argument(reason.clone(), reason, false));
        }
        (t, mid, r)
    } else {
        applicability::linked_callback_variables(ctx, &solver, &sig)?
    };
    let reversed = solver.vars.len() == 3 && r < mid && mid < t;
    if !(reversed || t < mid && mid < r) { return None; }
    let first = &sig.params[0];
    // The lower bound contributed by a V -> U callback reaches U,
    // even when an unconstrained second argument also mentions T.
    let r = if parent.is_some() { mid } else { r };
    let result = inference(r);
    let own = solver.vars.len();
    solver.argument(ctx, input, first)?;
    if sibling { solver.argument(ctx, &args[1], &sig.params[1])?; }
    let start = solver.vars.len();
    let recursive_input = solver.vars[t].lower.iter().filter_map(ivar).any(|i| {
        i >= own && solver.vars[i].recursive_upper(i) && solver.vars[i].lower.is_empty()
    });
    if !recursive_input && !(fixed_input && alternate.is_some() && subtype_result.is_none() && !null_argument) {
        return None;
    }
    if parameter {
        let (_, _, v) = parent?;
        if !matches!(rest, [Expr::Null]) || own != 3 { return None; }
        return bounded_lambda_input(ctx, body, &solver.vars[v].name, &solver.vars[mid].name);
    }
    if fixed_input {
        solver.argument(ctx, args.last()?, sig.params.last()?)?;
    } else {
        solver.argument(ctx, body, &result)?;
    }
    solver.incorporate_declared(0..own)?;
    if !solver.deferred.is_empty() || solver.vars[r].lower.iter().any(proper) {
        return None;
    }
    if !recursive_input {
        let target = alternate.filter(|ty| ty.reference() && proper(ty))?;
        let leaf = solver.vars[r].lower.iter().filter_map(ivar)
            .find(|&i| i >= start && solver.vars[i].recursive_upper(i))?;
        // The alternate target may already supply an instantiation of
        // the recursive bound, including through inherited interfaces.
        // For X extends Comparable<X>, Comparable<String> admits String.
        let var = &solver.vars[leaf];
        if var.upper.iter().take(var.declared_upper_count).any(|bound| {
            bound.declared_name().is_some_and(|name| solver.supertype(target, name).is_some())
        })
        {
            return None;
        }
    }
    if fixed_input {
        // The outermost returned invocation is diagnosed before its
        // input. A child declared before its parent is not the result.
        // A null argument can discharge the parent bound during
        // incorporation. Identify the subtype by its declaration instead.
        let first = solver.vars[r].lower.iter().filter_map(ivar)
            .find(|&i| match subtype_result {
                Some(y) => i == start + y,
                None => i >= start && solver.declared_parent(i).is_none(),
            })?;
        if direct_factory {
            let resolve::Uninferred::Upper((bad, _)) = solver.merged_conflict(r)? else { return None };
            if bad < start || !solver.vars[first].lower.is_empty() { return None; }
        } else if subtype_result.is_some() {
            if !solver.vars[first].lower.is_empty() { return None; }
        } else if solver.vars[first].declared_upper_count != 1
            || (!null_argument && (first + 1 >= solver.vars.len()
                || !solver.vars[first].upper.first().is_some_and(is_object)))
        {
            return None;
        }
        if direct_factory || null_argument {
            let var = &solver.vars[first];
            let n = var.declared_upper_count;
            // For a factory result X <: V the bound on the enclosing
            // invocation is incorporated before V's inherited bounds.
            // For an interface intersection Object is already present.
            if !(n > 1 && var.upper.first().and_then(Type::declared_name)
                    .and_then(|name| ctx.classes.get(name).ok()).is_some_and(|c| c.flags & INTERFACE != 0))
            {
                let mut upper = var.upper.iter().cloned().collect::<Vec<_>>();
                if let [_, .., target, outer, parent, result] = upper.as_slice()
                    && is_object(target) && ivar(outer) == Some(t)
                    && ivar(parent) == Some(mid) && ivar(result) == Some(r)
                {
                    let end = upper.len() - 1;
                    upper[end - 3..end].rotate_left(1);
                    solver.vars[first].upper = upper.into();
                }
            }
        }
        if solver.vars[first].lower.is_empty() {
            // With no lower bound the wrapper fails on its own upper
            // bounds, before there is a fresh conversion to diagnose.
            let reason = if ctx.diagnostics.is_some() {
                solver.failure = Some((first, Bound::Upper, Bound::Upper));
                solver.format_failure(false, false)?
            } else {
                use crate::messages::message;
                let origins = solver.origins.as_ref()?;
                let mut clauses = WhereClauses::default();
                let var = &solver.vars[first];
                let scope = origins.iter().find(|(range, _)| range.contains(&first))?.1;
                let owner = origins.first()?.1;
                clauses.variable(ctx.classes, &var.name, scope);
                clauses.variable(ctx.classes, &solver.vars[r].name, owner);
                let label = clauses.plain_name(&var.name, scope).unwrap_or_else(|| var.name.clone());
                let bounds = var.diagnostic_bounds(Bound::Upper, false)
                    .map(|ty| {
                        let origin = ivar(ty)
                            .and_then(|i| origins.iter().find(|(range, _)| range.contains(&i)))
                            .map_or(owner, |(_, origin)| *origin);
                        clauses.plain_print(ctx.classes, &solver.named(ty), origin)
                    })
                    .collect::<Vec<_>>().join(",");
                let mut reason = message("compiler.misc.incompatible.upper.bounds", &[&label, &bounds]);
                if let Some(key) = branch {
                    reason = message(key, &[&reason]);
                }
                return Some(LinkedFailure::PlainFixed { reason, suffix: clauses.render_plain(ctx.classes), conflict: None });
            };
            return Some(LinkedFailure::Argument(reason.clone(), reason, false));
        }
        for i in start..solver.vars.len() {
            if !forwarded_subtype && !solver.vars[r].lower.contains(&inference(i)) {
                solver.vars[i].name.clear();
            }
        }
        let reason = if ctx.diagnostics.is_some() {
            let from = &solver.vars[first].name;
            let to = &solver.vars[r].name;
            let mut detail = format!("(compiler.misc.inconvertible.types: {from}, {to})");
            if matches!(expr, Expr::Conditional(..)) {
                detail = format!("(compiler.misc.incompatible.type.in.conditional: {detail})");
            }
            argument_inference_error(&solver.vars, false,
                format!("(compiler.misc.incompatible.ret.type.in.lambda: {detail})"))
        } else {
            let conditional = matches!(expr, Expr::Conditional(..));
            let (reason, suffix) = plain_lambda_failure(&mut solver, branch, Some(LambdaMismatch::Forwarded(first, r, conditional)))?;
            return Some(LinkedFailure::PlainFixed { reason, suffix, conflict: None });
        };
        if !recursive_input {
            return Some(LinkedFailure::Specific { reason, suffix: String::new(), conflict: None });
        }
        return Some(LinkedFailure::Argument(reason.clone(), reason, false));
    }
    let resolve::Uninferred::Upper((bad, _)) = solver.merged_conflict(r)? else { return None };
    if bad < start { return None; }
    // A fresh V can still acquire interface bounds. A second class
    // bound on the lifted result conflicts with the fresh chain.
    let failed = solver.vars[r].lower.iter().filter_map(ivar)
        .filter(|&i| i >= start && i <= bad).max()?;
    if !solver.vars[failed].upper.iter().any(|t| {
        !is_object(t) && t.declared_name()
            .and_then(|n| ctx.classes.get(n).ok()).is_some_and(|c| c.flags & INTERFACE == 0)
    }) {
        return None;
    }
    // When several variables were lifted from a V -> U callback,
    // its return expression can already fail independently of U.
    // In that case retain the diagnostic on the inner invocation.
    if parent.is_some() && solver.vars.len() > start + 1 {
        let mut standalone = Solver::for_callback_error(ctx.classes, true, false);
        standalone.lift_call(ctx, body)?;
        standalone.reduce_deferred(ctx)?;
        // A single factory may need a fresh variable to satisfy the
        // wrapper's class bound together with its recursive interface.
        // Keep independent errors in more complex forwarding chains.
        if standalone.vars.len() == 2 && standalone.vars[0].lower.contains(&inference(1)) {
            standalone.fresh_prefix = Some(super::fresh_prefix("standalone."));
        }
        standalone.solve()?;
    }
    // Keep the original bounds of the supplier invocation and the
    // formal V, excluding bounds inherited through T and U.
    let keep_object = solver.vars.iter_from(start)
        .any(|v| v.upper.iter().take(v.declared_upper_count).any(is_object));
    let mut upper = solver.vars[failed].upper.iter()
        .filter(|u| !ivar(u).is_some_and(|i| i < start) && (keep_object || !is_object(u)))
        .cloned().collect::<Vec<_>>();
    // The parent of V is fresh on the V -> U path. Other callbacks
    // can retain additional bounds on V from the enclosing overload.
    let plain_parent = parent.is_some() && ctx.diagnostics.is_none();
    if plain_parent {
        let fresh = format!("{}{}.{}", crate::syntax::FRESH_VARIABLE, r, solver.vars[r].name);
        upper.push(Type::Variable(fresh.into(), object().into()));
    } else {
        upper.push(inference(r));
    }
    solver.vars[failed].upper = upper.into();
    solver.failure = Some((failed, Bound::Upper, Bound::Upper));
    let mut extra = String::new();
    let reason = solver.format_failure_detail(false, ctx.diagnostics.is_none(), None, &mut extra)?;
    // Only the variables that actually reached the callback result
    // occur in the lambda diagnostic. For <X extends Number,Y extends X>
    // Y nums(), X may already have been resolved to Number.
    for i in start..solver.vars.len() {
        if !solver.vars[r].lower.contains(&inference(i)) {
            solver.vars[i].name.clear();
        }
    }
    let lambda = if ctx.diagnostics.is_some() {
        argument_inference_error(&solver.vars, false,
            "(compiler.misc.incompatible.arg.types.in.lambda)".into())
    } else {
        if plain_parent {
            let detail = if let Some(key) = branch { crate::messages::message(key, &[&reason]) } else { reason };
            let conflict = Some((detail, extra));
            let (reason, suffix) = plain_lambda_failure(&mut solver, branch, None)?;
            return Some(LinkedFailure::PlainFixed { reason, suffix, conflict });
        }
        incompatible_lambda_in(&mut solver, branch)?
    };
    Some(LinkedFailure::Argument(reason, lambda, reversed))
}

pub(in crate::compile) fn object_branch_conflict(
    ctx: &Context<'_, '_>, target: &Type, owner: &Class,
) -> Option<String> {
    if !target.reference() || is_object(target) || !proper(target) || target.contains_variable(&|_| true) {
        return None;
    }
    // Incorporation adds each component of an intersection in reverse
    // order, followed by the inferred intersection and the declared bound.
    let mut bounds = Vec::new();
    if let Type::Intersection(parts) = target {
        bounds.extend(parts.iter().rev().filter(|p| !is_object(p)).cloned());
    }
    bounds.push(target.clone());
    bounds.push(object());
    if ctx.diagnostics.is_some() {
        let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes);
        return Some(format!("(compiler.misc.inferred.do.not.conform.to.upper.bounds: java.lang.Object, {})",
            printer.print_types(&bounds)));
    }
    let mut clauses = WhereClauses::default();
    clauses.simple_names = true;
    let scope = Declaration(owner, None);
    let mut intersections: Vec<Vec<Type>> = Vec::new();
    let bounds: Vec<_> = bounds.iter().map(|ty| {
        clauses.visit(ctx.classes, ty, scope);
        crate::syntax::map_intersections(ty, &mut |parts| {
            let index = intersections.iter().position(|b| b == parts).unwrap_or_else(|| {
                intersections.push(parts.to_vec());
                intersections.len() - 1
            });
            Type::Variable(format!("INT#{}", index + 1).into(), object().into())
        })
    }).collect();
    let inferred = object();
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes).simple();
    let reason = crate::messages::text("compiler.misc.inferred.do.not.conform.to.upper.bounds",
        &[&printer.print(&inferred), &printer.print_types(&bounds)]);
    let mut text = crate::messages::message("compiler.err.prob.found.req", &[&reason.replace('\n', "\n  ")]);
    text.push_str(&clauses.render_plain(ctx.classes));
    if !intersections.is_empty() {
        let labels: Vec<_> = (1..=intersections.len()).map(|n| format!("INT#{n}")).collect();
        let suffix = if labels.len() == 1 { "" } else { ".1" };
        let heading = crate::messages::text(&format!("compiler.misc.where.description.intersection{suffix}"), &[&labels.join(",")]);
        text.push_str(&format!("\n  {heading}"));
        for (name, parts) in labels.iter().zip(&intersections) {
            let mut names = printer.print_types(parts);
            if parts.first().and_then(Type::class_name)
                .and_then(|n| ctx.classes.get(&n).ok()).is_some_and(|c| c.flags & INTERFACE != 0)
            {
                names.insert_str(0, "Object,");
            }
            let clause = crate::messages::text("compiler.misc.where.intersection", &[name, &names]);
            text.push_str(&format!("\n    {clause}"));
        }
    }
    Some(text)
}

pub(in crate::compile) fn object_parent_reason(
    ctx: &Context<'_, '_>, target: &Type,
) -> Option<(Type, String)> {
    if !target.reference() || is_object(target) || !proper(target) || target.contains_variable(&|_| true) {
        return None;
    }
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes);
    let bounds = [target.clone(), object()];
    let reason = if ctx.diagnostics.is_some() {
        format!("(compiler.misc.inferred.do.not.conform.to.upper.bounds: {}, {})", ctx.classes.qualified_name("java/lang/Object"), printer.print_types(&bounds))
    } else {
        let mut printer = printer.simple();
        crate::messages::text("compiler.misc.inferred.do.not.conform.to.upper.bounds",
            &[&printer.print(&object()), &printer.print_types(&bounds)])
    };
    Some((object(), reason))
}

// For <T, U extends T, V extends U>, resolving an implicit callback
// from U or V to U can lose the target on V. Check the fresh bounds
// in declaration order before using a standalone argument type.
pub(in crate::compile) fn chain_target_failure(
    ctx: &mut Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
) -> Option<(Type, String)> {
    if applicability::object_parent_result(ctx, receiver, method, args) {
        return object_parent_reason(ctx, target);
    }
    // An argument of the input call, including a deferred lambda, may
    // supply a lower bound through another lifted variable.
    let [Expr::Call(_, _, inner, None, _), rest @ .., lambda @ Expr::Lambda(l)] = args else { return None; };
    let factory_sibling = matches!(rest, [Expr::Call(_, _, a, None, _)] if a.is_empty());
    if !factory_sibling && !matches!(rest, [] | [Expr::Null])
        || !inner.is_empty() || !implicit_lambda(lambda)
        || !method.generic() || method.fixed_parameters
        || !proper(target) || target.contains_variable(&|_| true)
    {
        return None;
    }
    let mut solver = Solver::for_callback_error(ctx.classes, ctx.diagnostics.is_none(), false);
    let sig = solver.method_type(method.owner, receiver, method)?;
    // A null or unbounded sibling imposes no extra constraint on T or U.
    // The V -> U callback therefore still depends on a fresh input.
    // An enclosing call must resolve its own alternatives first.
    let parent = ctx.argument_call.is_none() && !rest.is_empty() && solver.vars.len() == 3 && method.flags & VARARGS == 0
        && applicability::parent_callback_variables(ctx, &solver, &sig, args).is_some();
    if factory_sibling && !parent { return None; }
    let MethodType { params, result, .. } = sig;
    let r = ivar(&result)?;
    let own = solver.vars.len();
    let [first, siblings @ .., last] = params.as_slice() else { return None; };
    let mid = solver.declared_parent(r)?;
    let input = solver.declared_parent(mid)?;
    if ivar(first) != Some(input) || !(input < mid && mid < r)
        || !solver.vars[input].upper.iter().all(is_object)
        || solver.vars[mid].upper.len() != 1 || solver.vars[r].upper.len() != 1
    {
        return None;
    }
    let (_, inputs, output) = ctx.functional_signature(last).ok()?;
    let fixed_result = ivar(&output) == Some(r) && own == 3 && method.flags & VARARGS == 0
        && matches!(inputs.as_slice(), [p] if proper(p)) && l.params.len() == 1
        && siblings.len() == rest.len() && siblings.iter().all(|p| ivar(p).is_some());
    let results = if fixed_result { specificity::lambda_results(l) } else { vec![] };
    if target.reference()
        && let [arg] = results.as_slice()
        && let Some((actual, boxed, _)) = conflicting_operand(ctx, &args[0], &l.params, &inputs[0], arg)
    {
        // Check independent errors in a block before reporting its
        // return constraint, just as for the ordinary callback path.
        if let LambdaBody::Block(body) = &l.body
            && !matches!(body.as_slice(), [stmt] if matches!(stmt.kind, crate::syntax::Stmt::Return { .. }))
        {
            if ctx.diagnostics.is_some() {
                ctx.recover_lambda_body(l, &inputs);
            } else {
                let before = ctx.classes.plain_attr.borrow().len();
                let saved = ctx.classes.plain_failure.take();
                let checked = ctx.check_untyped_lambda_body(l, &inputs);
                let failed = ctx.classes.plain_failure.replace(saved);
                let mut errors = ctx.classes.plain_attr.borrow_mut();
                if let Some((offset, error)) = failed {
                    errors.push((offset, Some(offset), error));
                } else if !checked {
                    // Let ordinary attribution propagate the unlocated error.
                    errors.truncate(before);
                    return None;
                }
                // Body errors are attributed before the enclosing constraint.
                for (order, _, _) in &mut errors[before..] {
                    *order = ctx.call_parens.last().copied().flatten().unwrap_or(*order);
                }
            }
        }
        let named = solver.named(&result);
        if !solver.assignable(&boxed, target)
            && !types::unchecked_conversion(ctx.classes, &boxed, target).unwrap_or(true)
        {
            let owner = Declaration(method.owner, Some(method.method));
            let (reason, suffix) = fixed_target_conflict(ctx, &solver, [input, mid, r], owner,
                (&[], 0, owner), &boxed, target, None);
            return Some((named, reason + &suffix));
        }
        solver.argument(ctx, &args[0], first)?;
        let reason = if ctx.diagnostics.is_some() {
            direct_result_error(ctx, &solver, r, &actual)
        } else {
            let bound = if matches!(target, Type::Parameterized(n, _) if
                matches!(types::as_super(ctx.classes, &boxed, n).ok()?, Some(Type::Object(_)))) {
                object()
            } else { target.clone() };
            let mismatch = LambdaMismatch::Direct(&actual, r, mid, bound);
            let (reason, suffix) = plain_lambda_failure(&mut solver, None, Some(mismatch))?;
            reason.replace('\n', "\n  ") + &suffix
        };
        return Some((named, reason));
    }
    // A null result supplies no lower bound on V, even when the
    // callback input is proper. A null sibling leaves the same cycle.
    let forwarded = matches!(results.as_slice(), [expr @ Expr::Call(_, _, args, None, _)]
        if matches!(args.as_slice(), [Expr::Null]) && applicability::identity_method(ctx, expr));
    let null_result = forwarded || matches!(results.as_slice(), [Expr::Null]);
    if !forwarded && is_object(target) { return None; }
    if !parent && !null_result && (!rest.is_empty() || !siblings.is_empty() || ivar(&output) != Some(mid)
        || !inputs.iter().any(|p| matches!(ivar(p), Some(i) if i == mid || i == r)))
    {
        return None;
    }
    // A concrete lower bound fixes the input before the callback is
    // attributed. Only an unresolved recursive input needs fresh bounds.
    solver.argument(ctx, &args[0], first)?;
    if !solver.deferred.is_empty() {
        return None;
    }
    if !solver.vars[input].lower.iter().filter_map(ivar).any(|x| {
        let v = &solver.vars[x];
        x >= own && v.recursive_upper(x) && v.lower.is_empty() && v.eq.is_empty()
    }) {
        return None;
    }
    // A returned identity call contributes one additional variable
    // below V. It can fail before V even for an Object target.
    let extra = solver.vars.len();
    if forwarded {
        if extra != own + 1 { return None; }
        solver.argument(ctx, lambda, last)?;
        if solver.vars.len() != extra + 1 || !solver.deferred.is_empty() { return None; }
    }
    solver.incorporate_declared(0..own)?;
    solver.return_compatible(&result, target).ok()?;
    if forwarded {
        solver.failure = Some((extra, Bound::Upper, Bound::Upper));
        return Some((solver.named(&result), solver.format_failure(false, ctx.diagnostics.is_none())?));
    }
    if !solver.vars[r].has_upper_target()
        || fresh::FreshVariables::bounded(ctx.classes, &solver.vars, 0, &vec![None; solver.vars.len()])
    {
        return None;
    }
    solver.failure = Some((r, Bound::Upper, Bound::Upper));
    Some((solver.named(&result), solver.format_failure(false, ctx.diagnostics.is_none())?))
}

pub(in crate::compile) fn unresolved_lambda_error(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<String> {
    let mut solver = Solver::for_callback_error(ctx.classes, true, false);
    solver.method_type(method.owner, receiver, method)?;
    for arg in args {
        if matches!(arg, Expr::Call(_, _, _, None, _)) {
            solver.lift_call(ctx, arg)?;
        }
    }
    let Expr::Lambda(lambda) = args.last()? else { return None };
    let LambdaBody::Value(body) = &lambda.body else { return None };
    let result = ivar(&solver.lift_call(ctx, &body.expr)?)?;
    let variable = &solver.vars[result];
    if variable.lower.iter().any(proper)
        || !variable.lower.iter().filter_map(ivar).any(|i| solver.vars[i].recursive_upper(i))
    {
        return None;
    }
    incompatible_lambda(&mut solver)
}

pub(in crate::compile) fn fresh_callback_error(
    ctx: &Context<'_, '_>,
    arg: &Expr,
    target: &Type,
) -> Option<String> {
    // For U -> U and a final target C, U <: C fixes both the input and
    // output of the descriptor. A call that fails against C cannot be
    // rescued by another choice of U.
    let Type::Object(name) = target else { return None };
    if ctx.classes.get(name).ok()?.flags & FINAL == 0 { return None; }
    let Expr::Call(_, _, args, _, _) = arg else { return None };
    let mut solver = Solver::for_callback_error(ctx.classes, true, false);
    let result = solver.lift_call(ctx, arg)?;
    ivar(&result)?;
    let [node] = solver.deferred.as_slice() else { return None };
    let Expr::Lambda(lambda) = node.expr else { return None };
    let LambdaBody::Value(body) = &lambda.body else { return None };
    let (_, inputs, output) = ctx.functional_signature(&node.formal).ok()?;
    if output != result || inputs != [result]
        || !implicit_lambda(node.expr) || lambda.params.len() != 1
        || !args.iter().any(|a| std::ptr::eq(a, node.expr))
    {
        return None;
    }
    let mut pool = Pool::default();
    let mut probe = ctx.type_probe(&mut pool);
    probe.declare(&lambda.params[0], target).ok()?;
    let scopes = BranchScopes::collect(&probe, &body.expr)?;
    let mut incompatible = false;
    specificity::all_results(&body.expr, &mut |leaf| {
        if matches!(leaf, Expr::Call(_, _, _, None, _)) {
            scopes.with_scope(&probe, leaf, |ctx| {
                incompatible |= ctx.type_probe(&mut Pool::default()).checked_expr(leaf, target).is_err();
                let _ = solver.lift_call(ctx, leaf);
            });
        }
        true
    });
    if !incompatible { return None; }
    incompatible_lambda(&mut solver)
}

// The target constrains the invocation result V, which is also an input
// and the output of the callback. A failure converting the other input
// U (V <: U) to V must not reopen overload selection.
pub(in crate::compile) fn linked_callback_error(
    ctx: &Context<'_, '_>,
    arg: &Expr,
) -> Option<String> {
    let Expr::Call(_, _, args, _, _) = arg else { return None };
    // Only the first input may constrain the common parent. A sibling
    // argument or a declared bound can rule out the target independently.
    let [_, callback] = args.as_slice() else { return None };
    if !implicit_lambda(callback) {
        return None;
    }
    let mut solver = Solver::for_callback_error(ctx.classes, true, false);
    let result = solver.lift_call(ctx, arg)?;
    let parent = solver.declared_parent(ivar(&result)?)?;
    let common = solver.declared_parent(parent)?;
    if !solver.vars[common].upper.iter().all(is_object) {
        return None;
    }
    let [node] = solver.deferred.as_slice() else { return None };
    let (_, inputs, output) = ctx.functional_signature(&node.formal).ok()?;
    if output != result || !inputs.contains(&result)
        || !inputs.iter().any(|p| ivar(p) == Some(parent))
    {
        return None;
    }
    // Multiple return paths and nested poly invocations can introduce
    // independent bounds. Null arms and a simple identity add none.
    let Expr::Lambda(lambda) = node.expr else { return None };
    let LambdaBody::Value(body) = &lambda.body else { return None };
    let part = sole_non_null_result(&body.expr)?;
    if let Expr::Call(_, _, args, None, _) = part {
        if !identity_method(ctx, part)
            || !matches!(args.as_slice(), [value] if !poly_argument(ctx, value))
        {
            return None;
        }
    } else if poly_argument(ctx, part) {
        return None;
    }
    incompatible_lambda(&mut solver)
}

fn incompatible_lambda(solver: &mut Solver<'_, '_, '_>) -> Option<String> {
    incompatible_lambda_in(solver, None)
}

fn incompatible_lambda_in(solver: &mut Solver<'_, '_, '_>, branch: Option<&str>) -> Option<String> {
    let (reason, suffix) = plain_lambda_failure(solver, branch, None)?;
    let mut text = crate::messages::message("compiler.err.prob.found.req", &[&reason]);
    text.push_str(&suffix);
    Some(text)
}

enum LambdaMismatch<'a> {
    Direct(&'a Type, usize, usize, Type),
    Forwarded(usize, usize, bool),
}

fn plain_lambda_failure(
    solver: &mut Solver<'_, '_, '_>,
    branch: Option<&str>,
    mismatch: Option<LambdaMismatch<'_>>,
) -> Option<(String, String)> {
    let mut clauses = WhereClauses::default();
    let origins = solver.origins.take()?;
    for (range, decl) in &origins {
        if range.clone().all(|i| !solver.vars[i].name.is_empty()) {
            clauses.formals(solver.classes, *decl);
            continue;
        }
        for i in range.clone() {
            if !solver.vars[i].name.is_empty() {
                clauses.variable(solver.classes, &solver.vars[i].name, *decl);
            }
        }
    }
    use crate::messages::message;
    let why = if let Some(LambdaMismatch::Direct(actual, r, mid, target)) = mismatch {
        let owner = origins.first()?.1;
        clauses.simple_names = true;
        let to = if is_object(&target) {
            clauses.plain_fresh_chain(solver.classes, owner, &solver.vars[r].name, &solver.vars[mid].name, [target])
        } else {
            let name = format!("{}{}.{}", crate::syntax::FRESH_VARIABLE, r, solver.vars[r].name);
            let fresh = Type::Variable(name.into(), target.into());
            let ty = clauses.plain_fresh(solver.classes, &fresh, 0, owner);
            clauses.plain_print(solver.classes, &ty, owner)
        };
        let from = clauses.plain_print(solver.classes, actual, owner);
        let detail = message("compiler.misc.inconvertible.types", &[&from, &to]);
        message("compiler.misc.incompatible.ret.type.in.lambda", &[&detail])
    } else if let Some(LambdaMismatch::Forwarded(first, result, conditional)) = mismatch {
        let bounds = [first, result].map(|i| {
            let var = &solver.vars[i];
            let upper = var.diagnostic_bounds(Bound::Upper, false).map(|t| solver.named(t)).collect();
            (var.name.clone(), Type::Intersection(upper))
        });
        let [from, to] = clauses.plain_fresh_pair(origins.first()?.1, bounds);
        let mut detail = message("compiler.misc.inconvertible.types", &[&from, &to]);
        if conditional {
            detail = message("compiler.misc.incompatible.type.in.conditional", &[&detail]);
        }
        message("compiler.misc.incompatible.ret.type.in.lambda", &[&detail])
    } else {
        message("compiler.misc.incompatible.arg.types.in.lambda", &[])
    };
    for (range, decl) in &origins {
        for i in range.clone() {
            if let Some(label) = clauses.plain_name(&solver.vars[i].name, *decl) {
                solver.vars[i].name = label;
            }
        }
    }
    let names = variable_names(&solver.vars);
    let why = message("compiler.misc.infer.no.conforming.assignment.exists", &[&names, &why]);
    let why = if let Some(key) = branch {
        message(key, &[&why])
    } else { why };
    Some((why, clauses.render_plain(solver.classes)))
}

// A deferred lambda can fail only after the selected parameter has
// constrained the enclosing call. Keep the standalone type for display.
pub(in crate::compile) fn nested_callback_bounds(
    ctx: &Context<'_, '_>,
    call: &Expr,
    target: &Type,
) -> Option<(Type, String, String)> {
    let mut solver = Solver::for_callback_error(ctx.classes, ctx.diagnostics.is_none(), false);
    let result = solver.lift_call(ctx, call)?;
    let mut standalone = solver.clone();
    standalone.reduce_deferred(ctx)?;
    let actual = Solver::apply(&result, &standalone.solve()?);
    if ctx.diagnostics.is_some()
        && let Expr::Call(_, _, args, None, _) = call
        && let Some((reason, _)) = eager_callback_error(ctx, solver.clone(), &result, target, args, None)
    {
        return Some((actual, reason, String::new()));
    }
    solver.prepare_callback_result(ctx, &result, 0);
    solver.return_compatible(&result, target).ok()?;
    let nodes = std::mem::take(&mut solver.deferred);
    // A recursive bound may prevent resolution of the lambda inputs
    // before the solver records the incompatible result. Preserve the
    // selected overload if the declared descriptor already exposes it.
    let direct = match nodes.as_slice() {
        [node] if ctx.diagnostics.is_none() && implicit_lambda(node.expr) => Some(node.clone()),
        _ => None,
    };
    let Some(failed) = solver.reduce_nodes_until_failure(ctx, nodes, &BranchScopes::default(), true) else {
        let node = direct?;
        let Expr::Lambda(lambda) = node.expr else { return None };
        let (_, inputs, output) = ctx.functional_signature(&node.formal).ok()?;
        let r = ivar(&result)?;
        let mid = solver.declared_parent(r)?;
        if output != result || !inputs.contains(&output) || !inputs.iter().any(|p| ivar(p) == Some(mid)) {
            return None;
        }
        // A conditional can hide an incompatible lambda result until its arms
        // receive the selected overload's target. Check it in the lambda scope.
        // The diagnostic probe cannot take this plain-mode fallback again.
        if let LambdaBody::Value(body) = &lambda.body
            && matches!(body.expr, Expr::Conditional(..))
        {
            use crate::diagnostics::BodyError;
            let mut errors = Vec::new();
            let mut pool = Pool::default();
            let mut probe = ctx.type_probe(&mut pool);
            probe.diagnostics = Some(&mut errors);
            let _ = probe.checked_expr(call, target);
            if errors.iter().any(|e| matches!(
                &e.kind,
                BodyError::Inference(reason, _) | BodyError::TargetMismatch { reason, .. }
                    if reason.starts_with("(compiler.misc.incompatible.ret.type.in.lambda:")
            )) {
                let (reason, suffix) = plain_lambda_failure(&mut solver, None, None)?;
                return Some((actual, reason, suffix));
            }
        }
        ctx.inferred_lambda_mismatch(node.expr, &solver.named(&node.formal))?;
        let results = specificity::lambda_results(lambda);
        let [body] = results.as_slice() else { return None };
        let ty;
        let mismatch = match body {
            Expr::Name(name, _) => {
                let pos = lambda.params.iter().position(|p| p == name)?;
                if ivar(inputs.get(pos)?) != Some(mid) { return None; }
                LambdaMismatch::Forwarded(mid, r, false)
            }
            // Constructor arguments can refer to lambda parameters. Their
            // enclosing scope is not the right place to type them again.
            Expr::New(ty, _, false, _) => LambdaMismatch::Direct(ty, r, mid, object()),
            Expr::String(_) | Expr::Boolean(_) | Expr::Char(_) | Expr::Int(_) | Expr::Long(_) | Expr::Double(_) | Expr::Float(_) => {
                ty = ctx.evidence(body)?;
                LambdaMismatch::Direct(&ty, r, mid, object())
            }
            _ => return None,
        };
        let (reason, suffix) = plain_lambda_failure(&mut solver, None, Some(mismatch))?;
        return Some((actual, reason, suffix));
    };
    if failed.is_empty() && solver.solve().is_some() {
        return None;
    }
    if ctx.diagnostics.is_some() {
        return Some((actual, solver.failure_message()?, String::new()));
    }
    solver.trace.as_mut()?.methods = solver.origins.take()?;
    let clauses = solver.failure_clauses_with_labels(true);
    let suffix = clauses.map(|c| c.render_plain(solver.classes)).unwrap_or_default();
    Some((actual, solver.format_failure(false, true)?, suffix))
}

/// Report the standalone argument type, but explain a failed result
/// expression using the functional type imposed by the chosen overload.
pub(in crate::compile) fn selected_callback_mismatch(
    ctx: &Context<'_, '_>,
    arg: &Expr,
    target: &Type,
) -> Option<(Type, String)> {
    let mut solver = Solver::new(ctx.classes);
    let result = solver.lift_call(ctx, arg)?;
    let [deferred] = solver.deferred.as_slice() else { return None };
    let Expr::Lambda(lambda) = deferred.expr else { return None };
    let Expr::Call(_, _, args, _, _) = arg else { return None };
    if !args.iter().any(|a| std::ptr::eq(a, deferred.expr)) {
        return None;
    }
    let mut standalone = solver.clone();
    standalone.reduce_deferred(ctx)?;
    let actual = Solver::apply(&result, &standalone.solve()?);
    let node = solver.deferred.pop()?;
    solver.return_compatible(&result, target).ok()?;
    let formal = Solver::apply(&node.formal, &solver.solve()?);
    if let LambdaBody::Value(body) = &lambda.body
        && let Expr::Call(receiver, name, args, None, _) = &body.expr
    {
        let (_, inputs, output) = ctx.functional_signature(&formal).ok()?;
        let mut pool = Pool::default();
        let mut probe = ctx.type_probe(&mut pool);
        for (name, input) in lambda.params.iter().zip(inputs) {
            probe.declare(name, &input).ok()?;
        }
        let (site, methods) = invoked_methods(&probe, receiver.as_deref(), name, args)?;
        if let [method] = methods.as_slice()
            && let Some(InvocationIssue::Target(reason)) =
                invocation_issue(&probe, method, site.as_ref(), args, &output, false)
        {
            return Some((actual, reason));
        }
    }
    let reason = ctx.inferred_lambda_mismatch(node.expr, &formal)?;
    Some((actual, argument_inference_error(&solver.vars, node.varargs, reason)))
}

pub(in crate::compile) fn callback_result_mismatch(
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

pub(in crate::compile) type CallbackFailure = (String, Option<String>);

/// In first(first(map("s", x -> x), 1), "s"), Integer and String
/// implement different Comparable types. The outer result must be
/// instantiated before checking the nested lambda (JLS 18.5.2.1).
pub(in crate::compile) fn eager_callback_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
) -> Option<CallbackFailure> {
    if !method.generic() || args.len() < 2 || !args.iter().any(|a| ctx.has_nested_callback(a)) {
        return None;
    }
    let mut solver = Solver::for_callback_error(ctx.classes, ctx.diagnostics.is_none(), false);
    let MethodType { params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    ivar(&result)?;
    let (solver, _, _) = solver.applicability(ctx, method, &params, args)?.ok()?;
    eager_callback_error(ctx, solver, &result, target, args, None)
}

// A generic argument with distinct lower bounds may have no single
// target for attribution. Its sibling constraints must still be resolved
// before typing a deferred lambda. Object adds no further constraint.
pub(in crate::compile) fn eager_argument_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    outer_args: &[Expr],
    index: usize,
) -> Option<CallbackFailure> {
    let arg = outer_args.get(index)?;
    let Expr::Call(_, _, args, None, _) = arg else { return None };
    if !args.iter().any(|a| ctx.has_nested_callback(a)) {
        return None;
    }
    // A deferred lambda is checked only after the enclosing method's own
    // bounds. Keep the phase that made the chosen method applicable.
    let varargs = if applicable(ctx, method, receiver, outer_args, Phase::Loose) == Some(true) {
        false
    } else if method.flags & VARARGS != 0
        && applicable(ctx, method, receiver, outer_args, Phase::Varargs) == Some(true)
    {
        index + 1 >= method.params.len()
    } else {
        return None;
    };
    let mut solver = Solver::for_callback_error(ctx.classes, ctx.diagnostics.is_none(), false);
    let result = solver.lift_call(ctx, arg)?;
    eager_callback_error(ctx, solver, &result, &object(), args, Some((method, varargs)))
}

fn eager_callback_error(
    ctx: &Context<'_, '_>,
    mut solver: Solver<'_, '_, '_>,
    result: &Type,
    target: &Type,
    args: &[Expr],
    outer: Option<(&calls::Candidate<'_>, bool)>,
) -> Option<CallbackFailure> {
    let r = ivar(result)?;
    if solver.unchecked
        || solver.deferred.is_empty()
        || solver.vars[r].eq.iter().any(proper)
        || solver.vars[r].lower.iter().filter(|t| proper(t)).nth(1).is_none()
    {
        return None;
    }
    solver.reduce_ready_callbacks(ctx, 0);
    if solver.deferred.is_empty() {
        return None;
    }
    solver.return_compatible(result, target).ok()?;
    if !solver.vars[r].eq.iter().any(proper) {
        return None;
    }
    // return_compatible records the result's equality. Keep the whole
    // dependency node fixed too, including the callback's return variable.
    solver.resolve_some(&[r], true)?;
    let nodes = std::mem::take(&mut solver.deferred);
    let failed = solver.reduce_nodes(ctx, nodes.clone(), &BranchScopes::default())?;
    let node = nodes.iter().find(|n| failed.contains(&std::ptr::from_ref(n.expr)))?;
    let formal = solver.instantiate(&node.formal);
    if node.variables.is_empty() || !implicit_lambda(node.expr) || !proper(&formal) {
        return None;
    }
    // A poly branch can fail before the whole lambda result has a
    // type. Retain the path to the incompatible arm for both formats.
    fn mismatch(
        ctx: &Context<'_, '_>, expr: &Expr, target: &Type, branches: &BranchScopes,
    ) -> Option<(Type, Vec<&'static str>)> {
        let arm = |e: &Expr| branches.with_scope(ctx, e, |p| mismatch(p, e, target, branches));
        let (from, mut path, key) = match expr {
            Expr::Conditional(_, a, b, _) if !standalone_conditional(ctx, a, b) => {
                let (ty, path) = arm(a).or_else(|| arm(b))?;
                (ty, path, "compiler.misc.incompatible.type.in.conditional")
            }
            Expr::Switch(s) => {
                let (ty, path) = specificity::switch_results(s).into_iter().find_map(arm)?;
                (ty, path, "compiler.misc.incompatible.type.in.switch.expression")
            }
            _ => {
                let ty = ctx.evidence(expr)?;
                return (!ctx.convertible(&ty, target, true).ok()?).then_some((ty, vec![]));
            }
        };
        path.push(key);
        Some((from, path))
    }
    let Expr::Lambda(lambda) = node.expr else { return None };
    let (sam, inputs, target) = ctx.functional_signature(&formal).ok()?;
    let mut pool = Pool::default();
    let mut probe = ctx.type_probe(&mut pool);
    for (name, param) in lambda.params.iter().zip(&inputs) {
        probe.declare(name, param).ok()?;
    }
    let scopes = match &lambda.body {
        LambdaBody::Value(_) => BranchScopes::default(),
        LambdaBody::Block(body) => ctx.return_scopes(body, &inputs, lambda, sam)?,
    };
    let mismatch = std::cell::LazyCell::new(|| {
        specificity::lambda_results(lambda).into_iter().find_map(|expr| {
            scopes.with_scope(&probe, expr, |p| {
                // A pattern or a local at a yield can shadow a field of
                // another type. Resolve each arm in its own scope.
                let branches = BranchScopes::collect(p, expr)?;
                mismatch(p, expr, &target, &branches)
            })
        })
    });
    let reason = ctx.inferred_lambda_mismatch(node.expr, &formal).or_else(|| {
        let (from, path) = mismatch.as_ref()?;
        if path.is_empty() { return None; }
        let mut why = probe.conversion_reason(from, &target).ok()??;
        for key in path { why = format!("({key}: {why})"); }
        Some(format!("(compiler.misc.incompatible.ret.type.in.lambda: {why})"))
    })?;

    // Only variables of the invocation owning the lambda and its nested
    // calls belong in the diagnostic. Siblings can also have lifted variables.
    fn owner<'e>(args: &'e [Expr], lambda: &Expr) -> Option<&'e Expr> {
        args.iter().find_map(|arg| match arg {
            Expr::Call(_, _, inner, None, _) if inner.iter().any(|a| std::ptr::eq(a, lambda)) => {
                Some(arg)
            }
            Expr::Call(_, _, inner, None, _) => owner(inner, lambda),
            // A poly conditional or switch lifts each result into the
            // same inference context. Only follow the failing lambda.
            Expr::Conditional(_, yes, no, _) => owner(std::slice::from_ref(yes.as_ref()), lambda)
                .or_else(|| owner(std::slice::from_ref(no.as_ref()), lambda)),
            Expr::Switch(switch) => specificity::switch_results(switch)
                .into_iter().find_map(|r| owner(std::slice::from_ref(r), lambda)),
            // The result of a nullary lambda can be lifted into the
            // same inference context as an ordinary invocation argument.
            Expr::Lambda(l) if l.params.is_empty() => specificity::lambda_results(l)
                .into_iter().find_map(|r| owner(std::slice::from_ref(r), lambda)),
            _ => None,
        })
    }
    let mut nested = Solver::new(ctx.classes);
    nested.origins = Some(vec![]);
    let varargs = outer.is_some_and(|(_, expanded)| expanded);
    if let Some((m, _)) = outer {
        nested.method_type(m.owner, None, m)?;
    }
    let own = nested.vars.len();
    nested.lift_call(ctx, owner(args, node.expr)?)?;
    let mut raw = argument_inference_error(nested.vars.iter_from(own), node.varargs, reason);
    if own != 0 {
        raw = argument_inference_error(nested.vars.iter().take(own), varargs, raw);
    }
    if ctx.diagnostics.is_some() {
        return Some((raw, None));
    }
    let (from, path) = mismatch.as_ref()?;
    let mut clauses = WhereClauses::default();
    let origins = nested.origins?;
    for (_, scope) in &origins {
        clauses.formals(ctx.classes, *scope);
    }
    for (range, scope) in origins {
        for i in range {
            if let Some(name) = clauses.plain_name(&nested.vars[i].name, scope) {
                nested.vars[i].name = name;
            }
        }
    }
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes).plain();
    let from = printer.print(from);
    let to = printer.print(&target);
    use crate::messages::message;
    let names = variable_names(nested.vars.iter_from(own));
    let mut why = message("compiler.misc.inconvertible.types", &[&from, &to]);
    for key in path { why = message(key, &[&why]); }
    let why = message("compiler.misc.incompatible.ret.type.in.lambda", &[&why]);
    let key = if node.varargs {
        "compiler.misc.infer.varargs.argument.mismatch"
    } else {
        "compiler.misc.infer.no.conforming.assignment.exists"
    };
    let mut why = message(key, &[&names, &why]);
    if own != 0 {
        let names = variable_names(nested.vars.iter().take(own));
        let key = if varargs {
            "compiler.misc.infer.varargs.argument.mismatch"
        } else {
            "compiler.misc.infer.no.conforming.assignment.exists"
        };
        why = message(key, &[&names, &why]);
    }
    let mut text = message("compiler.err.prob.found.req", &[&why]);
    text.push_str(&clauses.render_plain(ctx.classes));
    Some((raw, Some(text)))
}

/// Reconstruct the nested method's variable list. A fresh result is
/// checked against the lambda body, not the enclosing invocation.
pub(super) fn callback_lower_error(
    ctx: &Context<'_, '_>,
    call: &Expr,
    i: usize,
    actual: Type,
    fresh: Type,
    values: &[Type],
) -> Option<CallbackFailure> {
    use crate::messages::{fragment, message};
    let mut nested = Solver::new(ctx.classes);
    nested.origins = Some(vec![]);
    nested.lift_call(ctx, call)?;
    let [node] = nested.deferred.as_slice() else { return None };
    let Expr::Lambda(lambda) = node.expr else { return None };
    let LambdaBody::Value(body) = &lambda.body else { return None };
    let (_, inputs, result) = ctx.functional_signature(&node.formal).ok()?;
    if ivar(&result) != Some(i) || node.varargs {
        return None;
    }
    if nested.vars.len() > values.len() {
        return None;
    }
    let mut pool = Pool::default();
    let mut probe = ctx.type_probe(&mut pool);
    for (name, param) in lambda.params.iter().zip(&inputs) {
        probe.declare(name, &Solver::apply(param, values)).ok()?;
    }
    let conditional = matches!(&body.expr, Expr::Conditional(_, a, b, _)
        if !standalone_conditional(&probe, a, b));
    let actual = probe.evidence(&body.expr).filter(|t| t.numeric() || *t == Type::Boolean)
        .unwrap_or(actual);
    let format = |raw, vars: String, from: String, to: &str| {
        let mut why = fragment(raw, "compiler.misc.inconvertible.types", &[&from, &to]);
        if conditional {
            why = fragment(raw, "compiler.misc.incompatible.type.in.conditional", &[&why]);
        }
        let why = fragment(raw, "compiler.misc.incompatible.ret.type.in.lambda", &[&why]);
        fragment(raw, "compiler.misc.infer.no.conforming.assignment.exists", &[&vars, &why])
    };
    let raw = format(true, variable_names(&nested.vars), nested.show(&actual), &nested.vars[i].shown());
    if ctx.diagnostics.is_some() {
        return Some((raw, None));
    }
    let mut clauses = WhereClauses::default();
    let origins = nested.origins?;
    for (_, scope) in &origins {
        clauses.formals(ctx.classes, *scope);
    }
    let required = clauses.plain_fresh(ctx.classes, &fresh, 0, origins.first()?.1);
    let mut names = vec![];
    for (range, scope) in origins {
        for var in nested.vars.range(range) {
            names.push(clauses.plain_name(&var.name, scope).unwrap_or_else(|| var.name.clone()));
        }
    }
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes).plain();
    let reason = format(false, names.join(","), printer.print(&actual), &printer.print(&required));
    let mut text = message("compiler.err.prob.found.req", &[&reason]);
    text.push_str(&clauses.render_plain(ctx.classes));
    Some((raw, Some(text)))
}

pub(in crate::compile) fn nested_callback_error<'a>(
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
                    solver.vars.iter_from(arg.variables.start),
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
                solver.vars.range(arg.variables.clone()),
                arg.varargs,
                reason,
            ));
        }
    }
    None
}

pub(in crate::compile) enum InvocationPhase {
    BeforeDeferred,
    Selected { expanded: bool },
}

pub(in crate::compile) fn nested_target_error(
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
    if ctx.diagnostics.is_none() {
        solver.origins = Some(vec![]);
    }
    solver.trace = Some(Box::default());
    let MethodType {
        mut params, result, ..
    } = solver.method_type(method.owner, receiver, method)?;
    let own = solver.vars.len();
    let array_parent = solver.linked_array_parent(ctx, method, &result, &params, target, args);
    let mut direct = Vec::new();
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
            if params.len() != args.len() {
                return None;
            }
            for (arg, param) in args.iter().zip(&params) {
                let elem = match param {
                    Type::Array(t, _) => t,
                    _ => param,
                };
                // Remember the first lower bound added directly by this
                // argument. Incorporation can append more in the same step.
                let before = ivar(elem).map(|a| (a, solver.vars[a].lower.len()));
                solver.operand(ctx, arg, param)?;
                if let Some((a, index)) = before && solver.vars[a].lower.len() > index {
                    direct.push((a, index));
                }
            }
        }
    }
    solver.incorporate_declared(0..own)?;
    if solver.vars.len() == own && solver.deferred.is_empty() || solver.unchecked {
        return None;
    }
    if ctx.diagnostics.is_some()
        && let Some(reason) = solver.array_target_failure(ctx, array_parent, &result, target, &params, args, false)
    {
        return Some((reason, String::new()));
    }
    let mut pending = false;
    if solver.return_compatible(&result, target).is_ok() {
        if matches!(phase, InvocationPhase::BeforeDeferred) {
            return None;
        }
        solver.reduce_deferred(ctx);
        let expanded = matches!(phase, InvocationPhase::Selected { expanded: true });
        if solver.solve_for_target(expanded, target, &mut pending).is_some() {
            return None;
        }
    } else if let Some((i, kind, Bound::Lower)) = solver.failure {
        // A target constraint on A can fail while propagating it to
        // a lifted X with X = A or X <: A. javac reports the conflicting
        // bounds on A, including those contributed by the nested call.
        let outer = |a: usize| a < own && result.direct_arguments().contains(&inference(a));
        if i >= own && matches!(kind, Bound::Eq | Bound::Upper) {
            let var = &solver.vars[i];
            if let Some(a) = var.eq.iter().filter_map(ivar).find(|&a| outer(a))
                && solver.vars[a].bounds(kind).iter().any(|t| proper(t) && !is_object(t))
            {
                solver.failure = Some((a, kind, Bound::Lower));
            } else if kind == Bound::Upper
                && let Some(a) = var.upper.iter().filter_map(ivar).find(|&a| outer(a))
            {
                if solver.vars[a].eq.iter().any(proper) {
                    solver.failure = Some((a, Bound::Eq, Bound::Lower));
                } else if solver.vars[a].has_upper_target() {
                    solver.failure = Some((a, Bound::Upper, Bound::Lower));
                }
            }
        }
        // javac adds direct arguments before incorporating the bounds
        // of nested variables, then prints the newest bounds first.
        if let Some((a, _, _)) = solver.failure && outer(a) {
            let lower = &mut solver.vars[a].lower;
            let mut ordered = lower.to_vec();
            let mut next = 0;
            for (x, index) in direct {
                if x == a && index >= next && index < ordered.len() {
                    ordered[next..=index].rotate_right(1);
                    next += 1;
                }
            }
            *lower = ordered.into();
        }
    }
    if ctx.diagnostics.is_none() {
        let (a, _, second) = solver.failure?;
        if !pending && (a >= own || second != Bound::Lower) {
            return None;
        }
        solver.trace.as_mut()?.methods = solver.origins.take()?;
        let caller = Declaration(ctx.class, Some(ctx.lexical_method));
        let mut clauses = solver.failure_clauses_in(true, Some(caller))?;
        clauses.simple_names = true;
        let message = solver.format_failure_in(false, true, Some((&clauses, caller)))?;
        return Some((message, clauses.render_plain(ctx.classes)));
    }
    let clauses = solver.failure_clauses()?;
    let suffix = if ctx.classes.where_clauses.get() {
        clauses.render(ctx.classes)
    } else {
        String::new()
    };
    Some((solver.failure_message()?, suffix))
}

pub(in crate::compile) fn functional_bound_error<'e>(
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
    solver.overload_phase = true;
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
            let bounds = variable.upper.to_vec();
            let bounds = &bounds[..variable.declared_upper_count];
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
                    if let Ok((_, inputs, _)) = ctx.functional_signature(&param)
                        && inputs.iter().any(|p| wildcarded(p) && !proper(p))
                        && let Some(reason) =
                            ctx.inferred_lambda_mismatch(arg, &solver.named(&param))
                    {
                        let vararg =
                            method.flags & VARARGS != 0 && index + 1 >= method.params.len();
                        return Some((
                            false,
                            argument_inference_error(&solver.vars, vararg, reason),
                        ));
                    }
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
                        && ivar(&result).is_some_and(|var| !solver.determined(true)[var])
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
                        && !solver.determined(true)[variable]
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
pub(in crate::compile) enum InferenceSite<'a> {
    Method(&'a str),
    ConstructorReference(&'a str),
    Diamond,
}

pub(in crate::compile) enum ApplicabilityError {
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
pub(in crate::compile) fn applicability_error(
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
    let hidden = types::hidden_parameters(owner, method);
    let actual = match actual.len().checked_sub(params.len()) {
        Some(0) => actual,
        Some(n) if n == hidden => &actual[hidden..],
        _ if method.flags & VARARGS == 0 => return arity_error(),
        _ => actual,
    };
    let fixed = params.len().saturating_sub(1);
    if method.flags & VARARGS != 0 {
        let Some(Type::Array(component, _)) = params.pop() else {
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
                .or_else(|| solver.declared_equality_error())
        {
            return Some(ApplicabilityError::Reason(reason));
        }
        solver
            .captured_bound_error()
            .or_else(|| solver.failure_message())
            .map(ApplicabilityError::Reason)
    } else if matches!(site, InferenceSite::Method(_)) {
        solver.wildcard_upper_error().or_else(|| {
            let [param] = params.as_slice() else { return None; };
            let value = solver.reverse_wildcard_bound(param)?;
            let formal = solver.show(&Solver::apply(param, &[value]));
            let actual = solver.show(actual[0].0);
            Some(format!("(compiler.misc.infer.no.conforming.assignment.exists: {variables}, (compiler.misc.inconvertible.types: {actual}, {formal}))"))
        }).map(ApplicabilityError::Reason)
    } else {
        None
    }
}

impl Solver<'_, '_, '_> {
    // Incorporation compares non-wildcard arguments of the common
    // supertype before testing the final instantiation.
    fn incompatible_capture_arguments(&self, inferred: &Type, declared: &Type) -> bool {
        let (Type::Capture(c), Type::Parameterized(parent, expected)) = (inferred, declared)
            else { return false; };
        if self.reverse_capture_conflict(declared, &c.upper) { return true; }
        let Some(source) = self.capture_source(&c.upper, parent) else { return false; };
        let Some(Type::Parameterized(_, args)) = self.capture_projection(&source, declared) else { return false; };
        args.iter().zip(expected).any(|(a, b)| !wildcard(a) && !wildcard(b) && !types::same_type(a, b))
    }

    // If the declared bound is the subtype, javac first forms the
    // intersection, then checks the argument against that instantiation.
    fn reverse_wildcard_bound(&self, param: &Type) -> Option<Type> {
        if self.vars.len() != 1
            || !matches!(param.direct_arguments(), [Type::Super(bound)] if ivar(bound) == Some(0))
        {
            return None;
        }
        let v = &self.vars[0];
        if v.declared_upper_count != 1 || v.upper.len() != 2 || !v.lower.is_empty() || !v.eq.is_empty()
            || !v.upper.iter().all(proper) || !v.upper.iter().any(wildcarded)
        {
            return None;
        }
        let (declared, inferred) = (&v.upper[0], &v.upper[1]);
        let (Type::Parameterized(child, _), Type::Parameterized(parent, _)) = (declared, inferred) else { return None; };
        if child == parent || !self.classes.is_subtype(child, parent).ok()? { return None; }
        let Type::Intersection(bounds) = types::glb(self.classes, vec![inferred.clone(), declared.clone()])
            else { return None; };
        Some(Type::Intersection(types::object_first(self.classes, bounds)))
    }

    fn wildcard_upper_error(&self) -> Option<String> {
        let (index, inferred, declared) = self.wildcard_upper_conflict()?;
        let actual = self.show(inferred);
        if self.incompatible_capture_arguments(inferred, declared) {
            return Some(format!("(compiler.misc.incompatible.upper.bounds: {}, {actual},{})",
                self.vars[index].shown(), self.show(declared)));
        }
        Some(format!("(compiler.misc.inferred.do.not.conform.to.upper.bounds: {actual}, {actual},{})",
            self.show(declared)))
    }

    // For S extends U, javac checks the proper lower bound from S's
    // equality before propagating U's equality back to S. It then adds
    // the declared lower bound S, which retains its name in the error.
    fn declared_equality_error(&self) -> Option<String> {
        let (i, Bound::Eq, kind) = self.failure? else { return None };
        let (s, u) = match kind {
            Bound::Upper => (i, self.declared_parent(i)?),
            Bound::Lower => (ivar(self.vars[i].lower.first()?)?, i),
            _ => return None,
        };
        let (child, parent) = (&self.vars[s], &self.vars[u]);
        if self.declared_parent(s) != Some(u)
            || child.eq.len() != 1 || !proper(&child.eq[0])
            || parent.eq.len() != 1 || !proper(&parent.eq[0])
            || !parent.upper.iter().all(is_object)
            || parent.lower.len() != 2
            || ivar(&parent.lower[0]) != Some(s)
            || parent.lower[1] != child.eq[0]
            || self.clone().subtype(&child.eq[0], &parent.eq[0]).is_ok()
        {
            return None;
        }
        let mut report = self.clone();
        report.vars[u].lower.reverse_from(0);
        report.trace = Some(Box::default());
        report.failure = Some((u, Bound::Eq, Bound::Lower));
        report.failure_message()
    }

    /// javac incorporates the argument bounds of a sole variable `T extends C<T>` or
    /// `T extends C<? super T>` only after all of them: the declared bound derives a bound
    /// from each lower bound, newest first, before the first lower bound is checked against
    /// them.
    fn declared_bound_error(
        &self,
        params: &[Type],
        actual: &[(&Type, Option<&Expr>)],
    ) -> Option<String> {
        if self.vars.len() != 1 {
            return None;
        }
        let var = &self.vars[0];
        if var.upper.len() != 1 {
            return None;
        }
        let declared = &var.upper[0];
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
                types::as_super(self.classes, lower, class)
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
            && derived
                .iter()
                .any(|bound| !matches!(types::as_super(self.classes, bound, class), Ok(Some(_))))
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

#[derive(Clone)]
pub(in crate::compile) struct CaptureMismatch {
    pub index: usize,
    pub variables: Vec<Type>,
    pub actual: Type,
    pub formal: Type,
}

/// A captured wildcard bounds the nested invocation without providing an equality
/// constraint for variables inside a parameterized bound of the outer call.
pub(in crate::compile) fn nested_capture_error(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: Option<&Type>,
) -> Option<String> {
    // javac 21 checks only the parameters without inference variables this way.
    let fixed_only = ctx.classes.compiler_level < 22;
    let mut solver = Solver::new(ctx.classes);
    solver.infer_captures = true;
    solver.origins = Some(vec![]);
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
        {
            continue;
        }
        // The captured result gets no bounds from a parameter without inference variables.
        let fixed = proper(formal) && formal.direct_arguments().iter().any(|t| matches!(t, Type::Extends(_) | Type::Super(_)));
        if !fixed && (fixed_only || !matches!(formal, Type::Parameterized(_, ts) if ts.iter().any(|t| !proper(t) && component(t))))
        {
            continue;
        }
        let mut check = solver.clone();
        let Some((declared, actual, captures)) = check.lift_wildcard_result(ctx, arg) else {
            continue;
        };
        if !matches!(&declared, Type::Parameterized(_, ts) if ts.iter().any(|t| wildcard(t) && !proper(t) && (fixed || component(t))))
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
        // javac adds the captures of a result, last one first, before the variables of its call.
        let mut order: Vec<usize> = (outer..captures.start).collect();
        for c in (outer..captures.start).rev() {
            let Some(capture) = &check.vars[c].capture else { continue };
            let mut first = c;
            visit(&capture.wildcard, &mut |i| first = first.min(i));
            let calls = check.origins.iter().flatten().map(|(vars, _)| vars.start);
            if let Some(start) = calls.filter(|&start| start <= first).last()
                && let Some(at) = order.iter().position(|&i| i == start)
            {
                order.retain(|&i| i != c);
                order.insert(at, c);
            }
        }
        let names = (0..outer)
            .chain(captures.clone().rev())
            .chain(order)
            .map(|i| check.named(&inference(i)))
            .collect::<Vec<_>>();
        for c in check.vars.iter_mut().skip(captures.start).take(captures.len()) {
            std::rc::Rc::make_mut(c.capture.as_mut()?).pass =
                crate::syntax::CapturePass::Applicability(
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

pub(in crate::compile) fn cyclic_argument_mismatch(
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
    let hidden = types::hidden_parameters(method.owner, method);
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
    for v in solver.vars.iter_mut() {
        if let Some(c) = &mut v.capture {
            std::rc::Rc::make_mut(c).pass = pass;
        }
    }
    let variables = variables
        .into_iter()
        .map(|i| solver.named(&inference(i)))
        .collect::<Vec<_>>();
    Some(CaptureMismatch {
        index,
        variables,
        actual: solver.named(&actual),
        formal: solver.named(&formal),
    })
}

/// Infer all result expressions against the same invocation parameter, retaining each capture for attribution.
pub(in crate::compile) fn captured_call_argument<'e>(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &'e [Expr],
    prefix_errors: &[usize],
    target: Option<&Type>,
) -> Option<(Type, Vec<CapturedCall>)> {
    // Once the outer target fixes V in id(create()), repeat capture conversion
    // on Node<V, ?>. Substituting only the outer bound of N extends Node<V, N>
    // leaves the old V inside the nested occurrence of N.
    fn refresh_capture(
        solver: &mut Solver<'_, '_, '_>, expr: &Expr, declared: &Type, lifted: &Type,
    ) {
        let mut wildcards = declared.direct_arguments().iter().enumerate()
            .filter(|(_, arg)| wildcard(arg));
        let Some((index, Type::Wildcard)) = wildcards.next() else { return };
        if wildcards.next().is_some() { return; }
        let Some(i) = lifted.direct_arguments().get(index).and_then(ivar) else { return };
        let Some(old) = &solver.vars[i].capture else { return };
        if proper(&old.upper) || !old.upper.contains_capture() { return; }
        let determined = solver.instantiate(declared);
        if proper(&determined)
            && let actual = types::capture_conversion(solver.classes, determined, expr)
            && let Some(Type::Capture(c)) = actual.direct_arguments().get(index)
        {
            solver.vars[i].capture = Some(c.clone());
        }
    }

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
    let hidden = types::hidden_parameters(method.owner, method);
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
            if !branch {
                solver.fix_recursive_capture(ty, formal)?;
            }
            solver.return_compatible(ty, formal).ok()?;
        }
        for &expr in &other {
            let first = solver.deferred.len();
            scopes.with_scope(ctx, expr, |arm| solver.operand(arm, expr, formal))?;
            scopes.inherit(expr, &solver.deferred[first..]);
        }
        solver.lift_arguments(ctx, tail, &params[prefix.len() + 1..])?;
        // Resolve a recursive lower bound before its capture. Multiple
        // captures and shared wildcard formals still need a joint solve.
        let capture = {
            let mut captures = solver.vars.iter().enumerate().filter(|(_, v)| v.capture.is_some());
            captures.next().and_then(|(i, v)| {
                let Type::Super(lower) = &v.capture.as_ref()?.wildcard else { return None };
                // A declared bound on the consumer can constrain the
                // source too. Only separate an unbounded reader.
                if captures.next().is_some() || !solver.vars.iter_from(i + 1).all(|v| {
                    v.upper.iter().take(v.declared_upper_count).all(is_object)
                }) {
                    return None;
                }
                ivar(lower)
            })
        };
        let direct = match &nested_calls[..] {
            [] => total == 1,
            [call] => ivar(formal).is_some() && matches!(arg, Expr::Call(_, _, args, _, _)
                if matches!(&args[..], [inner] if call.site == std::ptr::from_ref(inner) as usize)),
            _ => false,
        };
        let mut resolved_lower = false;
        if !branch && direct && let Some(lower) = capture && solver.cyclic(lower) {
            solver.uninferred_nodes = true;
            solver.resolve_some(&[lower], false)?;
            solver.uninferred_nodes = false;
            resolved_lower = true;
        }
        // Preserve dependent captures for the remaining arguments and the result.
        // An exact recursive argument with a fixed return type needs no projection.
        if solver.dependent_declarations()
            && (!proper(&result) || solver.vars.iter().any(|v| v.capture.is_some()))
        {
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
                .and_then(|_| {
                    // Multiple arguments or branch arms may constrain each other through
                    // a shared type parameter. Keep those captures in the joint solve.
                    if total == 1 && !branch && ivar(formal).is_some() {
                        for (expr, declared, lifted) in &calls {
                            refresh_capture(&mut attempt, expr, declared, lifted);
                        }
                    }
                    attempt.solve()
                })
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
        Some((Solver::apply(formal, &values), values, resolved_lower))
    };
    let captures: Vec<_> = projected.iter().map(|&i| solver.vars[i].capture.clone()).collect();
    let (target, values, resolved_lower) = if method.flags & VARARGS == 0 {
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
            .zip(&captures)
            // When both bounds coincide, the wildcard has a unique
            // instantiation. Keep that target for the nested invocation.
            .all(|(&i, capture)| matches!(&values[i], Type::Capture(c)
                if !resolved_lower || !matches!(&c.wildcard, Type::Super(lower) if **lower == c.upper))
                || capture.as_ref().is_some_and(|c| Solver::new(ctx.classes).projects_capture(c, &values.iter().cloned().map(Some).collect::<Vec<_>>())))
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

/// Diagnostic from applicability and invocation type inference (JLS 18.5).
pub(in crate::compile) enum InvocationIssue {
    /// JLS 18.5.1 rejects the method, with the reason when the bounds give one.
    Inapplicable(Rejection),
    /// JLS 18.5.2: the invocation is not compatible with its target.
    Target(String),
    /// Invocation type inference succeeded but required an unchecked conversion.
    Unchecked(Vec<(usize, Type)>),
}

pub(in crate::compile) fn invocation_issue(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    nested: bool,
) -> Option<InvocationIssue> {
    let mode = if nested { InvocationMode::Nested } else { InvocationMode::Normal };
    invocation_issue_for_target(ctx, method, receiver, args, target, mode)
        .unwrap_or_else(|rejection| Some(InvocationIssue::Inapplicable(rejection)))
}

/// The reason `method` is inapplicable to `args` (JLS 18.5.1), for a call without target.
pub(in crate::compile) fn applicability_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<String> {
    rejection(ctx, method, receiver, args, false)?.reason
}

/// Whether a result of `arg`, or of a lambda there, is a generic call around `depth` others.
pub(super) fn nested_calls(arg: &Expr, depth: usize) -> bool {
    !specificity::all_results(arg, &mut |part| match part {
        Expr::Call(_, _, args, None, _) => {
            depth > 0 && !args.iter().any(|arg| nested_calls(arg, depth - 1))
        }
        Expr::Lambda(lambda) => {
            let results = specificity::lambda_results(lambda);
            !results.iter().any(|result| nested_calls(result, depth))
        }
        _ => true,
    })
}

/// The reason `method` is inapplicable to `args`, which fit it, as javac finds no glb for the
/// bounds of a variable. A declared T extends U contributes one edge of
/// the dependency chain, so one nested generic call can be enough.
/// A recursive declared bound may suffice even without arguments.
pub(in crate::compile) fn unsolvable_bounds(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<String> {
    // A fresh variable of a single nested call can also conflict with its own lower or eq bounds.
    let shallow = !args.iter().any(|arg| nested_calls(arg, 1))
        && !(method.binary_signature.as_deref().is_some_and(|sig| sig.contains(":T"))
            && (args.is_empty() || args.iter().any(|arg| nested_calls(arg, 0))));
    if shallow && !args.iter().any(|arg| nested_calls(arg, 0)) {
        return None;
    }
    rejection(ctx, method, receiver, args, true)
        .filter(|r| r.unsolvable && (!shallow || r.uninferred_conflict))?
        .reason
}

/// `unsolvable_bounds` in javac's check phase, where the results of the implicit lambdas join.
pub(in crate::compile) fn unsolvable_callbacks(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<(String, Option<String>)> {
    callback_failure(ctx, method, receiver, args, CallbackCheck::UpperBounds)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::compile) enum CallbackCheck {
    UpperBounds,
    NestedResult,
    StandaloneResult,
    Selected,
    FixedArity,
}

pub(in crate::compile) fn callback_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    check: CallbackCheck,
) -> Option<(String, Option<String>)> {
    let upper_only = check == CallbackCheck::UpperBounds;
    if method.fixed_parameters || !method.generic()
        || check != CallbackCheck::FixedArity
            && !args.iter().any(|arg| poly(arg) || nested_calls(arg, 1))
    {
        return None;
    }
    let mut solver = Solver::for_callback_error(ctx.classes, ctx.diagnostics.is_none(), upper_only);
    let MethodType { params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    // A poly result may still acquire an upper bound from the invocation
    // context. Leave that check to inference with the actual target.
    if check == CallbackCheck::NestedResult && !proper(&result) {
        return None;
    }
    let own = solver.vars.len();
    if check == CallbackCheck::FixedArity
        && let Some(failure) = solver.late_erasure_failure(ctx, method, &params, args)
    {
        return Some(failure);
    }
    let (mut solver, params, expanded) = solver.applicability(ctx, method, &params, args)?.ok()?;
    if check == CallbackCheck::FixedArity && (expanded || solver.deferred.is_empty()) {
        return None;
    }
    let mut nodes = std::mem::take(&mut solver.deferred);
    for (arg, param) in args.iter().zip(&params) {
        if poly(arg) && !pertinent(ctx, arg, param) {
            nodes.push(Deferred::outer(arg, param));
        }
    }
    let nested = matches!(check, CallbackCheck::NestedResult | CallbackCheck::StandaloneResult);
    let check_upper = upper_only || nested;
    let failed = solver.reduce_nodes_until_failure(ctx, nodes, &BranchScopes::default(), !check_upper)?;
    if failed.is_empty() && solver.solve().is_some()
        || check_upper && (!failed.is_empty() || !solver.uninferred_upper)
    {
        return None;
    }
    if nested {
        let (failed, ..) = solver.failure?;
        if failed < own {
            return None;
        }
        // The callback's result inherits the outer targets before its
        // immediate target. Preserve that order in the diagnostic, which
        // otherwise prints inferred bounds newest first.
        let var = &mut *solver.vars[failed];
        let links = var.upper.iter().rev().take_while(|t| ivar(t).is_some()).count();
        if links > 1 {
            var.upper.reverse_from(var.upper.len() - links);
        }
    }
    if check == CallbackCheck::FixedArity {
        // Only the nested invocation's failure against the array is final
        // here. The enclosing variables still depend on the target type.
        let (failed, ..) = solver.failure?;
        if failed < own || !solver.vars[failed].upper.iter().any(|t| matches!(t, Type::Array(..))) {
            return None;
        }
    }
    let raw = solver.failure_message()?;
    let plain = if ctx.diagnostics.is_none() {
        Some(solver.plain_failure(!check_upper)?)
    } else {
        None
    };
    Some((raw, plain))
}

impl Solver<'_, '_, '_> {
    /// The plain text of the failure, with the where clauses of its variables if `clauses`.
    fn plain_failure(&mut self, clauses: bool) -> Option<String> {
        let clauses = if clauses {
            self.trace.as_mut()?.methods = self.origins.take()?;
            self.failure_clauses_with_labels(true)
        } else {
            None
        };
        let mut reason = self.format_failure(false, true)?;
        if let Some(clauses) = clauses {
            reason = reason.replace('\n', "\n    ");
            reason.push_str(&clauses.render_plain(self.classes));
        }
        Some(reason)
    }

    /// javac erases a call for its implicit lambda only once it has selected the enclosing method.
    /// An erased type that no longer fits the array does not make that a variable-arity invocation.
    fn late_erasure_failure(
        &self,
        ctx: &Context<'_, '_>,
        method: &calls::Candidate<'_>,
        params: &[Type],
        args: &[Expr],
    ) -> Option<(String, Option<String>)> {
        let (arg, param) = args.last().zip(params.last())?;
        let mut check = self.clone();
        if check.argument(ctx, arg, param).is_some() {
            return None;
        }
        let mut selection = self.clone();
        selection.overload_phase = true;
        let (_, _, expanded) = selection.applicability(ctx, method, params, args)?.ok()?;
        if expanded {
            return None;
        }
        if let Some(reason) = check.failure_message() {
            let plain = ctx.diagnostics.is_none().then(|| check.plain_failure(true)).flatten();
            return Some((reason, plain));
        }
        let actual = ctx.evidence(arg)?;
        let (from, to) = (self.show(&actual), self.show(param));
        let plain = ctx.diagnostics.is_none().then(|| crate::messages::text(
            "compiler.misc.infer.no.conforming.assignment.exists",
            &[&variable_names(&self.vars), &msg!("compiler.misc.inconvertible.types", from, to)],
        ));
        let detail = format!("(compiler.misc.inconvertible.types: {from}, {to})");
        Some((argument_inference_error(&self.vars, false, detail), plain))
    }
}

// Diagnose the first value returned to the fresh type variable before
// boxing or computing a common supertype for the entire lambda body.
fn supplier_result_site<'e>(
    lambda: &'e crate::syntax::Lambda,
) -> Option<(&'e Expr, &'e crate::syntax::LocatedExpr)> {
    let mut first = None;
    match &lambda.body {
        LambdaBody::Value(value) => first = Some(&**value),
        LambdaBody::Block(body) => specificity::exit_expressions(body, &mut |value, _| {
            if !matches!(value.expr, Expr::Null) { first.get_or_insert(value); }
        }, false),
    }
    let root = &first?.expr;
    if let Expr::Switch(switch) = root {
        let mut result = None;
        for group in &switch.groups {
            specificity::exit_expressions(&group.body, &mut |value, _| {
                if !matches!(value.expr, Expr::Null) { result.get_or_insert(value); }
            }, true);
        }
        first = result.or(first);
    }
    Some((root, first?))
}

// A nullary lambda can introduce a second chain of bounds during
// applicability. Reproduce the conflict when the selected parameter
// cannot be checked using the standalone types alone.
pub(in crate::compile) fn supplier_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<(String, Option<PlainBounds>, Option<usize>)> {
    let [input, rest @ .., Expr::Lambda(l)] = args else { return None; };
    if !l.params.is_empty() || !method.generic() || method.fixed_parameters || method.flags & VARARGS != 0
        || rest.len() > 1
    {
        return None;
    }
    let mut solver = Solver::for_callback_error(ctx.classes, true, false);
    let MethodType { params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    if params.len() != args.len() || !rest.is_empty() && !params[1].reference() {
        return None;
    }
    let first = params.first()?;
    let supplier = params.last()?;
    let r = ivar(&result)?;
    let t = ivar(first)?;
    let (sam, inputs, output) = ctx.functional_signature(supplier).ok()?;
    let mid = ivar(&output)?;
    let parent = solver.declared_parent(mid)?;
    // The supplier returns U in a chain U extends T or V in a chain
    // V extends U extends T. The invocation may return that variable
    // or its direct neighbour in the declaration.
    if !solver.vars[t].upper.iter().all(is_object) {
        return None;
    }
    let separate_result = parent == t && mid < r && solver.declared_parent(r) == Some(mid);
    let same_result = parent == t && r == mid;
    let deeper_result = t < parent && parent < mid && solver.declared_parent(parent) == Some(t)
        && (r == mid || r == parent);
    let selected = t < mid && ctx.argument_selector.is_some();
    if !same_result && !deeper_result && !(selected && separate_result) {
        return None;
    }
    let own = solver.vars.len();
    solver.argument(ctx, input, first)?;
    let start = solver.vars.len();
    let standalone = same_result && start == own;
    // A branch or a result tied to a nested invocation's input may
    // constrain X more precisely than the enclosing call.
    let direct = start == own && matches!(specificity::lambda_results(l).as_slice(), [Expr::Call(..)])
        && !nested_calls(args.last()?, 2);
    if standalone && (!rest.is_empty() || !direct) {
        return None;
    }
    let sibling = match rest {
        [arg] if !matches!(arg, Expr::Null) => {
            let i = ivar(&params[1])?;
            // A nested invocation can fail independently, before the
            // supplier's target is checked.
            if !deeper_result || (i != parent && i != mid)
                || matches!(arg, Expr::Call(..)) || nested_calls(args.last()?, 2)
            {
                return None;
            }
            solver.argument(ctx, arg, &params[1])?;
            Some(i)
        }
        _ => None,
    };
    let open_input = !solver.vars[t].lower.iter().any(proper) && solver.vars[t].eq.is_empty();
    solver.argument(ctx, args.last()?, supplier)?;
    solver.incorporate_declared(0..own)?;
    if let Some(i) = sibling {
        if !solver.deferred.is_empty() || solver.vars.iter_from(start).any(|v| v.lower.iter().any(proper)) {
            return None;
        }
        let resolve::Uninferred::Lower(failed, actual, _) =
            solver.dependent_argument_conflict(own, Some(i))? else { return None; };
        if failed != i {
            return None;
        }
        let actual = types::wrapper_primitive(&actual).and_then(|prim| {
            (ctx.evidence(&args[1])? == prim).then_some(prim)
        }).unwrap_or(actual);
        let detail = format!("(compiler.misc.inconvertible.types: {}, {})",
            solver.show(&actual), solver.vars[i].shown());
        let reason = argument_inference_error(&solver.vars, false, detail);
        let plain = if ctx.diagnostics.is_none() {
            let upper = Type::Intersection(solver.vars[i].upper.iter().rev().map(|t| solver.named(t)).collect());
            let fresh = Type::Variable(
                format!("{}{}.{}", crate::syntax::FRESH_VARIABLE, i, solver.vars[i].name).into(), upper.into(),
            );
            let found = if ctx.classes.compact_method_diagnostics {
                None
            } else {
                ctx.diagnostic_standalone_type(input).or_else(|| ctx.evidence(input))
            };
            let mut bounds = solver.plain_dependent_mismatch(Some(1), &params, &actual, &fresh, false, found)?;
            if bounds.compact_at.is_none() {
                bounds.reason = bounds.reason.replace('\n', "\n  ");
            }
            Some(*bounds)
        } else {
            None
        };
        let offset = plain.as_ref().and_then(|b| b.compact_at).and_then(|i| ctx.argument_position(i));
        return Some((reason, plain, offset));
    }
    // With X extends F<X> flowing to T and a fresh supplier result
    // flowing to V extends U extends T, javac cannot instantiate both
    // chains together. A concrete input or result can break the cycle.
    // Check this during applicability even for a standalone call.
    let lowers = &solver.vars[mid].lower;
    let recursive_input = solver.vars[t].eq.is_empty() && !solver.vars[t].lower.iter().any(proper)
        && solver.vars[t].lower.iter().filter_map(ivar).any(|i| {
            i >= own && i < start && solver.vars[i].recursive_upper(i)
                && solver.vars[i].lower.is_empty() && solver.vars[i].eq.is_empty()
        });
    let lifted = lowers.iter().filter_map(ivar).any(|i| i >= start);
    let proper_result = lowers.iter().any(proper);
    // A proper result for U (including one lifted through id) constrains
    // T too. Otherwise, when X still needs a fresh bound, check the
    // entire unresolved node for conflicting upper bounds in the result.
    let failure = if standalone || !same_result || !solver.deferred.is_empty() {
        None
    } else if proper_result {
        solver.dependent_conflict(own)
    } else if lifted && recursive_input {
        solver.merged_conflict(mid)
    } else {
        None
    };
    let (lower, upper) = match failure {
        Some(resolve::Uninferred::Lower(i, _, fresh)) if i == mid => (Some(fresh), None),
        // A recursive variable inside the supplier can fail independently.
        // Leave that diagnostic to the inner call.
        Some(resolve::Uninferred::Upper((i, _))) if open_input && i >= start
            && !solver.vars.iter_from(start).enumerate().any(|(n, v)| v.recursive_upper(start + n)) => {
            (None, Some(i))
        }
        _ => (None, None),
    };
    if let Some(fresh) = &lower && lifted {
        let reason = solver.lifted_lower_error(mid, own);
        let plain = if ctx.diagnostics.is_none() {
            let ty = ctx.diagnostic_standalone_type(input).or_else(|| ctx.evidence(input));
            let mut bounds = solver.plain_reference_bounds(mid, Some(fresh), &params, ty.map(|t| (0, t)))?;
            bounds.reason = bounds.reason.replace('\n', "\n  ");
            Some(*bounds)
        } else {
            None
        };
        return Some((reason, plain, None));
    }
    // A callback like () -> low(recursive()) can introduce the same
    // cycle through the parent of its result even when T is fixed.
    let recursive_chain = deeper_result && lifted && !proper_result
        && (recursive_input || solver.recursive_callback_input(mid, start));
    // With T fixed by a standalone input, a lifted X <: U <: T
    // must satisfy X's recursive bounds with that instantiation. A
    // deeper invocation can have already failed on its own.
    let recursive_result = if direct && lifted && !separate_result
        && solver.deferred.is_empty()
        && !solver.vars.iter_from(start).enumerate().any(|(n, v)| {
            (v.lower.iter().any(proper) && !lowers.contains(&inference(start + n)))
                || (proper_result && solver.declared_parent(start + n).is_some())
        })
    {
        let mut values = solver.proper_lowers();
        lowers.iter().filter_map(ivar).find(|&i| {
            let var = &solver.vars[i];
            if i < start || !var.lower.is_empty() || !var.eq.is_empty() || !var.recursive_upper(i) {
                return false;
            }
            // In first(1, recursive()), use the sibling argument to
            // instantiate X before checking the enclosing invocation.
            let bound = if proper_result {
                var.upper.iter().filter_map(ivar).filter(|&p| p >= start)
                    .find_map(|p| values[p].clone())
            } else {
                values[t].clone()
            };
            bound.is_some_and(|ty| solver.declared_conflict(i, &ty, &mut values, true))
        })
    } else {
        None
    };
    if standalone && recursive_result.is_none() {
        return None;
    }
    let rollback = recursive_chain || lower.is_some() || upper.is_some() || recursive_result.is_some();
    if !rollback && (!selected || deeper_result && start == own) {
        return None;
    }
    // A call such as <X,Y extends X> Y low(X x) can satisfy the
    // supplier target independently of x. Only its result flows to U.
    if !rollback && lowers.iter().filter_map(ivar).any(|output| {
        output >= start && solver.declared_parent(output).is_some_and(|parent| {
            parent >= start && !lowers.contains(&inference(parent))
                && solver.vars[parent].lower.iter().any(|b| ivar(b) != Some(output))
        })
    }) {
        return None;
    }
    // The argument that supplied the bound need not be the outermost
    // call. Follow the lifted variables back to the innermost result
    // with a proper upper bound flowing to the supplier's return type.
    let conflict = recursive_result.or_else(|| upper.filter(|&i| solver.vars[i].upper.contains(&inference(mid))))
        .or_else(|| lowers.iter().filter_map(ivar).filter(|&i| {
            i >= start && solver.vars[i].upper.iter().any(|u| proper(u) && !is_object(u))
        }).max())
        .or_else(|| lowers.iter().filter_map(ivar).filter(|&i| i >= start).max())
        .unwrap_or(mid);
    if !solver.deferred.is_empty() || !rollback && (solver.clone().solve().is_some()
        || fresh::FreshVariables::bounded(ctx.classes, &solver.vars, 0, &vec![None; solver.vars.len()]))
    {
        return None;
    }
    solver.failure = Some((conflict, Bound::Upper, Bound::Upper));
    // A proper lambda result can conflict with the fresh parameter
    // directly, without contributing another inference variable.
    let mut conditional = false;
    let mut offset = None;
    let mismatch = if conflict == mid {
        let source = supplier_result_site(l).and_then(|(root, value)| {
            let returns = match &l.body {
                LambdaBody::Value(_) => BranchScopes::default(),
                LambdaBody::Block(body) => ctx.return_scopes(body, &inputs, l, sam)?,
            };
            returns.with_scope(ctx, root, |ctx| {
                let branches = BranchScopes::collect(ctx, root)?;
                branches.with_scope(ctx, &value.expr, |ctx| {
                    offset = value.offset;
                    if let Expr::Conditional(_, yes, no, site) = &value.expr {
                        conditional = true;
                        if standalone_conditional(ctx, yes, no) {
                            offset = Some(site.question);
                        } else {
                            let (arm, i) = if matches!(**yes, Expr::Null) { (no, 1) } else { (yes, 0) };
                            offset = Some(site.arms[i].value);
                            return branches.with_scope(ctx, arm, |ctx| ctx.evidence(arm));
                        }
                    }
                    ctx.evidence(&value.expr)
                })
            })
        });
        source.or_else(|| lowers.iter().find(|t| proper(t)).cloned())
    } else {
        None
    };
    if conflict >= start && (!separate_result || !rest.is_empty()) {
        // For a result constrained by the deepest parameter, javac
        // lists the enclosing bounds first, then those from the
        // supplier expression. Bounds from a further nested invocation
        // retain discovery order in the diagnostic.
        let var = &mut solver.vars[conflict];
        let (mut local, outer): (Vec<_>, Vec<_>) = var.upper.iter().cloned()
            .partition(|u| !ivar(u).is_some_and(|i| i < own));
        if local.iter().filter_map(ivar).any(|i| i >= start) {
            local.reverse();
        }
        local.extend(outer);
        var.upper = local.into();
        var.declared_upper_count = 0;
    }
    let reason = if let Some(ty) = &mismatch {
        let types = format!("(compiler.misc.inconvertible.types: {}, {})",
            solver.show(ty), solver.vars[mid].shown());
        let detail = if conditional {
            format!("(compiler.misc.incompatible.type.in.conditional: {types})")
        } else {
            types
        };
        argument_inference_error(&solver.vars, false,
            format!("(compiler.misc.incompatible.ret.type.in.lambda: {detail})"))
    } else {
        solver.format_failure(false, false)?
    };
    let plain = if ctx.diagnostics.is_none() {
        let ty = ctx.diagnostic_standalone_type(input).or_else(|| ctx.evidence(input));
        let plain = solver.plain_reference_bounds(conflict, None, &params, ty.map(|t| (0, t)));
        Some(match plain {
            Some(bounds) => *bounds,
            None => PlainBounds {
                compact_at: None,
                required: crate::diagnostics::TypePrinter::new(ctx.classes).plain()
                    .print_types(&params.iter().map(|p| solver.named(p)).collect::<Vec<_>>()),
                standalone: None,
                reason: solver.format_failure(false, true)?,
                suffix: String::new(),
            },
        })
    } else {
        None
    };
    let mut plain = plain;
    let mut compact = None;
    if let (Some(bounds), Some(ty)) = (&mut plain, mismatch) {
        use crate::messages::message;
        let found = crate::diagnostics::TypePrinter::new(ctx.classes).plain().print(&ty);
        let mut why = message("compiler.misc.inconvertible.types", &[&found, &solver.vars[mid].name]);
        if let Some(fresh) = &lower && ctx.classes.compact_method_diagnostics {
            let mut clauses = WhereClauses::default();
            clauses.simple_names = true;
            clauses.plain_fresh(ctx.classes, fresh, 0, solver.origins.as_ref()?.first()?.1);
            bounds.suffix = clauses.render_plain(ctx.classes);
            compact = Some(offset.unwrap_or(l.body_offset));
            if conditional {
                why = message("compiler.misc.incompatible.type.in.conditional", &[&why]);
            }
        }
        bounds.reason = message("compiler.misc.incompatible.ret.type.in.lambda", &[&why]);
    }
    Some((reason, plain, compact))
}

/// A single fixed-arity candidate can fail on the descriptor's captured
/// arguments. The "found" list still uses the original descriptor types.
pub(in crate::compile) fn plain_descriptor_failure<'a>(
    ctx: &Context<'a, '_>,
    method: &calls::Candidate<'a>,
    receiver: &Type,
    raw_qualifier: bool,
    args: &[Type],
    shown: &[Type],
    outer: Option<(Declaration<'a>, &str)>,
) -> Option<String> {
    if args.len() != method.params.len() || method.flags & VARARGS != 0 {
        return None;
    }
    let classes = ctx.classes;
    let generic = method.generic();
    let scope = Declaration(method.owner, Some(method.method));
    let caller = Declaration(ctx.class, Some(ctx.lexical_method));
    let owner = Declaration(method.owner, None);
    let owner_type = types::instance_type(classes, method.owner).ok()?;
    let mut clauses = WhereClauses::default();
    clauses.simple_names = true;
    if let Some((scope, _)) = outer {
        clauses.formals(classes, scope);
    }
    let captured: Vec<_> = args.iter()
        .map(|ty| types::capture_at(classes, ty.clone(), CaptureSite::of(ty)))
        .collect();
    let mut solver = Solver::new(classes);
    solver.trace = Some(Box::default());
    solver.proper_first = true;
    let formals = if generic && shown.len() == args.len() {
        solver.method_type(method.owner, Some(receiver), method)?.params
    } else if !generic && (outer.is_some() || shown.len() > args.len()) {
        // The required parameter list shows the uncaptured receiver,
        // but the conversion failure uses its captured member type.
        if outer.is_some() && method.binary_signature.is_some()
            && let captured = types::capture_at(classes, receiver.clone(), CaptureSite::of(receiver))
            && captured != *receiver
            && let Ok(Some((params, _))) =
                generics::member_signature(classes, method.owner, &captured, method)
        {
            params
        } else {
            method.params.clone()
        }
    } else {
        return None;
    };
    let params = if generic {
        let params: Vec<_> = formals.iter().map(|p| solver.named(p)).collect();
        for p in &params {
            clauses.visit(classes, p, scope);
        }
        params
    } else if raw_qualifier {
        method.declared_params()
    } else {
        method.params.clone()
    };
    // A recursive bound can leave a fresh copy of the outer variable in
    // the descriptor. Name it separately from the declared type parameter.
    let named;
    let (shown, params) = if outer.is_some() {
        let types = shown.iter().chain(&params).cloned().collect();
        named = clauses.plain_inference_bounds(classes, types, caller);
        named.split_at(shown.len())
    } else {
        (shown, params.as_slice())
    };
    for ty in shown {
        clauses.visit(classes, ty, caller);
    }
    clauses.visit(classes, &owner_type, owner);
    let mut printer = crate::diagnostics::TypePrinter::new(classes).simple();
    // A direct conversion error takes precedence over a conflict in
    // the bounds inferred from the other arguments. Even a formal
    // containing inference variables can reject the argument outright.
    let mismatch = captured.iter().zip(&formals).find(|(from, to)| {
        let first = solver.failure.take();
        let rejected = solver.argument_compatible(from, to).is_err() && solver.failure.is_none();
        solver.failure = first.or(solver.failure);
        rejected
    });
    let actual;
    let formal;
    let why = if let Some((from, to)) = mismatch {
        clauses.visit(classes, from, caller);
        clauses.visit(classes, to, caller);
        formal = if outer.is_some() {
            clauses.plain_fresh(classes, to, 0, caller)
        } else {
            clauses.plain_type(&solver.named(to), scope)
        };
        actual = outer.map(|_| clauses.plain_fresh(classes, from, 0, caller));
        let from = actual.as_ref().unwrap_or(from);
        msg!("compiler.misc.inconvertible.types", printer.print(from), printer.print(&formal))
    } else {
        let _ = solver.incorporate_declared(0..solver.vars.len());
        if solver.failure.is_none() {
            let _ = solver.solve();
        }
        let (i, first, second) = solver.failure?;
        for kind in [first, second] {
            for bound in solver.vars[i].diagnostic_bounds(kind, false) {
                clauses.visit(classes, bound, caller);
            }
        }
        for j in 0..solver.vars.len() {
            if let Some(name) = clauses.plain_name(&solver.vars[j].name, scope) {
                solver.vars[j].name = name;
            }
        }
        solver.format_failure_in(false, true, Some((&clauses, caller)))?.replace('\n', "\n  ")
    };
    let kind = crate::messages::kind(false, "method");
    let detail = if mismatch.is_some_and(|(_, to)| proper(to)) && classes.compact_method_diagnostics {
        msg!("compiler.err.prob.found.req", why)
    } else {
        let why = if mismatch.is_none() {
            why
        } else if generic {
            msg!("compiler.misc.infer.no.conforming.assignment.exists", variable_names(&solver.vars), why)
        } else {
            msg!("compiler.misc.no.conforming.assignment.exists", why)
        };
        let required: Vec<_> = params.iter().map(|t| clauses.plain_type(t, scope)).collect();
        let found: Vec<_> = shown.iter().map(|t| clauses.caller_type(classes, t, caller)).collect();
        msg!("compiler.misc.cant.apply.symbol", kind, method.name,
            printer.print_types(&required), printer.print_types(&found),
            crate::messages::kind(false, method.owner.diagnostic_kind()),
            printer.print(&clauses.plain_type(&owner_type, owner)), why)
    };
    let reference = msg!("compiler.misc.invalid.mref", kind, detail);
    let reason = if let Some((scope, variables)) = outer {
        let variables = variables.split(',')
            .map(|name| clauses.plain_name(name, scope).unwrap_or_else(|| name.to_string()))
            .collect::<Vec<_>>().join(",");
        let why = msg!("compiler.misc.incompatible.ret.type.in.lambda", reference);
        msg!("compiler.misc.infer.no.conforming.assignment.exists", variables, why)
    } else {
        reference
    };
    let mut text = msg!("compiler.err.prob.found.req", reason);
    text.push_str(&clauses.render_plain_in(classes, Some(caller)));
    Some(text)
}

pub(in crate::compile) fn plain_wildcard_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    known: &[Type],
) -> Option<(String, bool)> {
    use crate::messages::{self, msg};
    if !method.generic() || method.fixed_parameters || method.flags & VARARGS != 0
        || method.name == "<init>" || known.len() != method.params.len()
    {
        return None;
    }
    let classes = ctx.classes;
    let mut solver = Solver::new(classes);
    let MethodType { params, .. } = solver.method_type(method.owner, receiver, method)?;
    if known.len() != params.len() { return None; }
    for (actual, formal) in known.iter().zip(&params) {
        solver.argument_compatible(actual, formal).ok()?;
    }
    let reverse = match params.as_slice() {
        [param] => solver.reverse_wildcard_bound(param),
        _ => None,
    };
    let conflict = solver.wildcard_upper_conflict();
    if reverse.is_none() && conflict.is_none() { return None; }
    let compact = reverse.is_some() && classes.compact_method_diagnostics;
    let caller = Declaration(ctx.class, Some(ctx.lexical_method));
    let owner = Declaration(method.owner, Some(method.method));
    let mut clauses = WhereClauses::default();
    clauses.simple_names = true;
    if !compact { clauses.formals(classes, owner); }
    for ty in known {
        clauses.visit(classes, ty, caller);
    }
    let owner_type = types::instance_type(classes, method.owner).ok()?;
    let class = Declaration(method.owner, None);
    if !compact {
        clauses.visit(classes, &owner_type, class);
    } else if let Some(Type::Intersection(bounds)) = &reverse {
        for bound in bounds {
            clauses.visit(classes, bound, caller);
        }
    }
    let required = params.iter().map(|p| clauses.plain_print(classes, &solver.named(p), owner))
        .collect::<Vec<_>>().join(",");
    let found = known.iter().map(|a| clauses.plain_print(classes, a, caller)).collect::<Vec<_>>().join(",");
    let mut suffix = clauses.render_plain(classes);
    let reason = if let Some(Type::Intersection(bounds)) = reverse {
        let label = "INT#1";
        let bounds = bounds.iter().map(|b| clauses.plain_print(classes, b, caller)).collect::<Vec<_>>().join(",");
        let heading = msg!("compiler.misc.where.description.intersection", label);
        let clause = msg!("compiler.misc.where.intersection", label, bounds);
        suffix.push_str(&format!("\n  {heading}\n    {clause}"));
        let variable = Type::Variable(label.into(), object().into());
        let formal = Solver::apply(&params[0], &[variable]);
        let detail = msg!("compiler.misc.inconvertible.types", found, clauses.plain_print(classes, &formal, owner));
        if compact {
            let mut message = msg!("compiler.err.prob.found.req", detail);
            message.push_str(&suffix);
            return Some((message, true));
        }
        msg!("compiler.misc.infer.no.conforming.assignment.exists", variable_names(&solver.vars), detail)
    } else {
        let (index, inferred, declared) = conflict?;
        let actual = clauses.plain_print(classes, inferred, caller);
        let bounds = format!("{actual},{}", clauses.plain_print(classes, declared, owner));
        if solver.incompatible_capture_arguments(inferred, declared) {
            let name = &solver.vars[index].name;
            let label = clauses.plain_name(name, owner).unwrap_or_else(|| name.clone());
            msg!("compiler.misc.incompatible.upper.bounds", label, bounds)
        } else {
            msg!("compiler.misc.inferred.do.not.conform.to.upper.bounds", actual, bounds)
        }
    };
    let mut text = msg!(
        "compiler.err.cant.apply.symbol", messages::kind(false, "method"), method.name, required, found,
        messages::kind(false, method.owner.diagnostic_kind()), clauses.plain_print(classes, &owner_type, class),
        reason
    );
    text.push_str(&suffix);
    Some((text, false))
}

pub(in crate::compile) fn plain_reference_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<PlainBounds> {
    let mut solver = Solver::for_callback_error(ctx.classes, true, false);
    let MethodType { params, .. } = solver.method_type(method.owner, receiver, method)?;
    let rejection = solver.applicability(ctx, method, &params, args)?.err()?;
    if method.driver_inapplicable != rejection.reason {
        return None;
    }
    rejection.plain.map(|text| *text)
}

fn rejection(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    uninferred_nodes: bool,
) -> Option<Rejection> {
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
    solver.uninferred_nodes = uninferred_nodes;
    let MethodType { params, .. } = solver.method_type(method.owner, receiver, method)?;
    solver.applicability(ctx, method, &params, args)?.err()
}

enum InvocationMode {
    Normal,
    Nested,
    BeforeDeferred,
}

pub(in crate::compile) fn early_callback_conflict(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
) -> Option<String> {
    match invocation_issue_for_target(
        ctx, method, receiver, args, target, InvocationMode::BeforeDeferred,
    ) {
        Ok(Some(InvocationIssue::Target(reason))) => Some(reason),
        _ => None,
    }
}

fn invocation_issue_for_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    mode: InvocationMode,
) -> std::result::Result<Option<InvocationIssue>, Rejection> {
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
    solver.declared_first = matches!(mode, InvocationMode::Nested);
    let Some(MethodType { params, result, .. }) =
        solver.method_type(method.owner, receiver, method)
    else {
        return Ok(None);
    };
    if result == Type::Void {
        return Ok(None);
    }
    let own = solver.vars.len();
    let array_parent = solver.linked_array_parent(ctx, method, &result, &params, target, args);
    // A branch probe that collects diagnostics checks the original
    // operands before they are replaced with saved argument values.
    if (!ctx.probing_types || ctx.diagnostics.is_some()) && wildcarded(intersection_target(target)) && ivar(&result).is_some()
        && (args.len() == params.len() || method.flags & VARARGS != 0)
        && args.iter().any(|arg| nested_calls(arg, 0))
        && !args.iter().any(|arg| nested_calls(arg, 1))
    {
        // Applicability alone may leave a recursive variable unresolved.
        // Check the target before discarding the lifted argument bounds.
        let mut trial = solver.clone();
        if trial.wildcard_arguments(ctx, args, &params, method.flags & VARARGS != 0).is_some()
            && trial.return_compatible(&result, target).is_ok()
            && let Some(reason) = trial.wildcard_intersection_error(target)
        {
            return Ok(Some(InvocationIssue::Target(reason)));
        }
    }
    if own == 1 && solver.vars[0].upper.len() == 1
        && args.iter().any(|arg| matches!(arg, Expr::Call(..)))
        && let bound = &solver.vars[0].upper[0]
        && matches!(bound, Type::Parameterized(_, a) if a.iter().all(Type::unbounded_wildcard))
        && (ivar(&result) == Some(0) || matches!(&result, Type::Array(t, _) if ivar(t) == Some(0)))
    {
        let mut trial = solver.clone();
        if trial.wildcard_arguments(ctx, args, &params, method.flags & VARARGS != 0).is_some()
            && let Some(reason) = trial.lifted_wildcard_error(bound, intersection_target(target))
        {
            return Ok(Some(InvocationIssue::Target(reason)));
        }
    }
    let Some(applicable) = solver.applicability(ctx, method, &params, args) else {
        return Ok(None);
    };
    // A raw interface target on a result resolved before both parents
    // can still give way to a more specific class overload.
    let provisional = |solver: &Solver<'_, '_, '_>| {
        ctx.argument_call.is_some() && ivar(&result).is_some_and(|r| {
            let Some(mid) = solver.declared_parent(r) else { return false };
            r < mid && solver.declared_parent(mid).is_some_and(|t| r < t)
                && matches!(target, Type::Object(n) if ctx.classes.get(n).is_ok_and(|c| c.flags & INTERFACE != 0))
        })
    };
    // A recursive argument can be unresolved until a deferred callback
    // supplies a lower bound. Recheck only for an unchecked conversion.
    // Preserve the original rejection for all other outcomes.
    if let Err(rejection) = applicable {
        let declared = solver.clone();
        let mut pending = false;
        if rejection.reason.is_none() && !rejection.unsolvable && !ctx.probing_types
            && !ctx.lambda_argument && method.flags & VARARGS == 0
            && let [first, rest @ .., lambda @ Expr::Lambda(_)] = args
            && matches!(rest, [] | [Expr::Null]) && params.len() == args.len()
            && let Some(formal) = params.last()
            && !pertinent(ctx, lambda, formal)
            // An interface may supply a provisional bound to nested calls.
            && (is_object(target) || !nested_calls(lambda, 1)
                && matches!(target, Type::Object(name) if ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE != 0)))
            && applicability::recursive_factory(ctx, first).is_some()
            && args[..args.len() - 1].iter().zip(&params).all(|(arg, param)| {
                solver.argument(ctx, arg, param).is_some()
            })
            && solver.incorporate_declared(0..own).is_some()
            && solver.return_compatible(&result, target).is_ok()
            && solver.argument(ctx, lambda, formal).is_some()
            && solver.deferred.is_empty() && !solver.unchecked
            && ivar(&result).is_some_and(|r| solver.vars[r].lower.iter().any(|t| proper(t) && !matches!(t, Type::Null)))
            && let Some(values) = solver.solve_for_target(false, target, &mut pending)
            && solver.unchecked && !provisional(&solver)
        {
            let ty = Solver::apply(formal, &values);
            let ground = ctx.non_wildcard_target(&ty).into_owned();
            return Ok(Some(InvocationIssue::Unchecked(vec![(args.len() - 1, ground)])));
        }
        if rejection.reason.is_none() && !rejection.unsolvable
            && let Some(failed) = declared.fixed_node_error(ctx, args, &params, &result, target)
            && let Some(reason) = failed.format_failure(true, false)
        {
            return Ok(Some(InvocationIssue::Target(reason)));
        }
        return Err(rejection);
    }
    let declarations = solver;
    let (mut solver, expanded_params, expanded) = applicable?;
    if solver.unchecked {
        // JLS 18.5.2.1: an unchecked invocation is compatible through its erased return type.
        return Ok(None);
    }
    if solver.incorporate_declared(0..own).is_none() {
        return Ok(None);
    }
    solver.prepare_callback_result(ctx, &result, 0);
    for (arg, param) in args.iter().zip(&expanded_params) {
        if poly(arg) && !pertinent(ctx, arg, param) {
            solver.deferred.push(Deferred::outer(arg, param));
        }
    }
    solver.settle_primitive_result(ctx, &result, target, 0);
    let mut nodes = std::mem::take(&mut solver.deferred);
    if matches!(mode, InvocationMode::BeforeDeferred) {
        // A ready callback may already cause an unchecked invocation.
        // Only a callback waiting for input inference needs the target first.
        solver.deferred = nodes;
        solver.reduce_ready_callbacks(ctx, 0);
        if solver.unchecked || solver.deferred.is_empty()
            || solver.deferred.iter().any(|n| solver.proper_callback_inputs(ctx, &n.formal))
        {
            return Ok(None);
        }
        solver.failure = None;
        return Ok(solver.return_compatible(&result, target).err()
            .and_then(|_| solver.failure_message()).map(InvocationIssue::Target));
    }
    // javac erases an unchecked invocation before its target joins.
    if args.iter().zip(&expanded_params).any(|(arg, param)| {
        poly(arg) && !pertinent(ctx, arg, param) && solver.ready_unchecked_callback(ctx, arg, param)
    }) {
        return Ok(None);
    }
    solver.failure = None;
    if solver.return_compatible(&result, target).is_err() {
        return Ok(solver.failure_message().map(InvocationIssue::Target));
    }
    // Reduce the deferred lambda against the same formal used for
    // attribution. Resolving U from V first can force both to the target.
    if target.reference()
        && nodes.iter().any(|node| matches!(node.expr, Expr::Lambda(_)))
        && let Some((callback, formal)) = unconstrained_callback_site(ctx, method, receiver, args, target)
    {
        for node in &mut nodes {
            if std::ptr::eq(node.expr, callback) {
                node.formal = formal.clone().into();
            }
        }
    }
    if !solver
        .reduce_nodes(ctx, nodes, &BranchScopes::default())
        .is_some_and(|failed| failed.is_empty())
    {
        // Resolving a deferred callback can roll back the entire V <: U <: T
        // cycle without retaining the conflicting instantiations. Report the
        // original upper bounds of V when its target and the inferred T are
        // incompatible parameterizations in the same inheritance chain.
        if solver.node_failure.is_none() && solver.failure_message().is_none()
            && let Some(i) = ivar(&result)
            && let Type::Parameterized(name, _) = target
            && let Some(mid) = solver.declared_parent(i)
            && let Some(root) = solver.declared_parent(mid)
            && let Some(source @ Type::Parameterized(n, _)) = &solver.proper_lowers()[root]
            && (matches!(solver.supertype(source, name), Some(Type::Parameterized(..)))
                || matches!(solver.supertype(target, n), Some(Type::Parameterized(..))))
            && !solver.assignable(source, target) && !solver.assignable(target, source)
        {
            solver.failure = Some((i, Bound::Upper, Bound::Upper));
        }
        return Ok(solver
            .node_failure
            .clone()
            .or_else(|| solver.failure_message())
            .map(InvocationIssue::Target));
    }
    if let Some(reason) = solver.array_target_failure(ctx, array_parent, &result, target, &expanded_params, args, false) {
        return Ok(Some(InvocationIssue::Target(reason)));
    }
    let retry = solver.clone();
    let mut pending = false;
    if let Some(values) = solver.solve_for_target(expanded, target, &mut pending) {
        // Incorporation skips wildcard arguments. A resolved intersection
        // can still inherit a parameterization incompatible with its target.
        // With V <: U <: T, javac fixes U before V when U is declared first.
        // A forward reference to U or a direct V <: T can still widen T.
        if let Type::Parameterized(name, _) = target
            && let Some(i) = ivar(&result)
            && let Some(mid) = solver.declared_parent(i)
            && mid < i
            && solver.declared_parent(mid).is_some()
            && let Type::Intersection(bounds) = &values[i]
            && bounds.contains(target)
            && bounds.iter().any(|bound| {
                matches!(bound, Type::Parameterized(n, _) if n != name)
                    && matches!(solver.supertype(bound, name), Some(Type::Parameterized(..)))
                    && !solver.assignable(bound, target)
            })
        {
            let mut original = retry;
            // Omit the instantiations added while reducing deferred arguments.
            let last = original.vars[i].upper.iter().position(|u| u == target);
            if let Some(last) = last {
                let upper = original.vars[i].upper.iter().take(last + 1).cloned().collect::<Vec<_>>();
                original.vars[i].upper = upper.into();
            }
            original.failure = Some((i, Bound::Upper, Bound::Upper));
            return Ok(original.failure_message().map(InvocationIssue::Target));
        }
        if solver.unchecked && !retry.unchecked && solver.vars.len() > own
            && !ctx.probing_types && !ctx.lambda_argument
        {
            if provisional(&solver) {
                return Ok(None);
            }
            // javac displays the ground types of the deferred lambda expressions,
            // not the provisional target types used while compiling arguments.
            let mut deferred = Vec::new();
            for (i, (arg, param)) in args.iter().zip(&expanded_params).enumerate() {
                if matches!(arg, Expr::Lambda(..)) {
                    let target = Solver::apply(param, &values);
                    deferred.push((i, ctx.non_wildcard_target(&target).into_owned()));
                }
            }
            return Ok(Some(InvocationIssue::Unchecked(deferred)));
        }
        return Ok(None);
    }
    if !pending && retry.clone().solve_all(true).is_some() {
        return Ok(None);
    }
    // javac reports a failed resolution through the arguments it rechecks.
    Ok(args
        .iter()
        .map(|arg| ctx.evidence(arg))
        .collect::<Option<Vec<_>>>()
        .filter(|_| solver.vars.len() == declarations.vars.len())
        .and_then(|actual| solver.resolution_error(declarations, &params, &actual, expanded))
        .or_else(|| solver.failure_message())
        .map(InvocationIssue::Target))
}

// For X[] -> T[] the bound added to X is T. Diagnostics must
// check the same component that return compatibility constrained.
fn intersection_target(mut target: &Type) -> &Type {
    while let Type::Array(component, _) = target {
        target = component;
    }
    target
}

pub(in crate::compile) fn plain_target_failure(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
) -> Option<(String, bool)> {
    let bound = intersection_target(target);
    if matches!(target, Type::Array(..)) && !wildcarded(bound)
        || matches!(target, Type::Object(_)) && !is_object(target)
            && matches!(method.method.params.as_slice(), [_, (_, Type::Array(..))])
            && matches!(args, [Expr::Call(..), Expr::Call(..)])
    {
        let mut solver = Solver::new(ctx.classes);
        solver.jls = true;
        solver.infer_captures = true;
        solver.origins = Some(vec![]);
        let MethodType { result, params, .. } = solver.method_type(method.owner, receiver, method)?;
        let own = solver.vars.len();
        let array_parent = solver.linked_array_parent(ctx, method, &result, &params, target, args);
        let (mut solver, formals, _) = solver.applicability(ctx, method, &params, args)?.ok()?;
        solver.incorporate_declared(0..own)?;
        solver.return_compatible(&result, target).ok()?;
        let message = solver.array_target_failure(ctx, array_parent, &result, target, &formals, args, true)?;
        return Some((message, false));
    }
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.proper_first = true;
    if let MethodType { result, params, .. } = solver.method_type(method.owner, receiver, method)?
        && let Some(failed) = solver.fixed_node_error(ctx, args, &params, &result, target)
    {
        let (inferred, bounds) = &**failed.uninferred_failure.as_ref()?;
        let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes).plain().simple();
        let reason = crate::messages::text("compiler.misc.inferred.do.not.conform.to.eq.bounds",
            &[&printer.print(inferred), &printer.print_types(bounds)]);
        let reason = reason.replace('\n', "\n    ");
        return Some((crate::messages::text("compiler.err.prob.found.req", &[&reason]), false));
    }
    if !wildcarded(bound) {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.trace = Some(Box::default());
    solver.infer_captures = true;
    solver.proper_first = true;
    let MethodType { result, params, .. } = solver.method_type(method.owner, receiver, method)?;
    let nested = args.iter().any(|a| nested_calls(a, 0));
    if nested {
        solver.wildcard_arguments(ctx, args, &params, method.flags & VARARGS != 0)?;
    }
    solver.return_compatible(&result, target).ok()?;
    let (i, mut values) = solver.wildcard_intersection(bound, true)?;
    let lifted = solver.vars[i].upper.iter().any(|b| ivar(b).is_some());
    let (label, bounds, kind, description) = match &values[i] {
        Type::Variable(name, upper) => (name.to_string(), &**upper, "typevar", "fresh.typevar"),
        ty => ("INT#1".to_owned(), ty, "intersection", "intersection"),
    };
    let Type::Intersection(bounds) = bounds else { return None };
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes).plain();
    let bounds = printer.print_types(bounds);
    values[i] = Type::Variable(label.clone().into(), object().into());
    let error = ReturnError::Instantiated(i, values);
    let reason = solver.result_mismatch(error, &result, bound, true).replace('\n', "\n    ");
    use crate::messages::text;
    let message = text("compiler.err.prob.found.req", &[&reason]);
    let heading = text(&format!("compiler.misc.where.description.{kind}"), &[&label]);
    let clause = text(&format!("compiler.misc.where.{description}"), &[&label, &bounds]);
    Some((format!("{message}\n  {heading}\n    {clause}"), lifted))
}

// An overloaded identity can leave a deferred callback unresolved.
// Incorporate the outer identity before checking the fresh upper bounds
// of V <: U <: T. Checking either identity alone loses this constraint.
pub(in crate::compile) fn nested_identity_failure(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>, arg: &Expr,
) -> Option<(String, String)> {
    let Expr::Call(rec, name, items, None, _) = arg else { return None };
    let [child @ Expr::Call(cr, cn, inner, None, _)] = items.as_slice() else { return None };
    let [first, Expr::Call(..), Expr::Lambda(lambda)] = inner.as_slice() else { return None };
    // Explicit parameter types constrain V during applicability.
    if lambda.params.len() != 1 || !lambda.explicit_types.is_empty() { return None; }
    if !method.generic() || method.fixed_parameters || method.raw_receiver || method.flags & VARARGS != 0 {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let outer = solver.method_type(method.owner, receiver, method)?;
    if solver.vars.len() != 1 || ivar(&outer.result) != Some(0)
        || outer.params != [outer.result] || !solver.vars[0].upper.iter().all(is_object)
    {
        return None;
    }
    let (r, methods) = invoked_methods(ctx, rec.as_deref(), name, items)?;
    if !array_identity_pair(ctx, r.as_ref(), &methods, items) { return None; }
    recursive_factory(ctx, first)?;
    let (site, choices) = invoked_methods(ctx, cr.as_deref(), cn, inner)?;
    let [chain] = choices.as_slice() else { return None };
    let mut test = Solver::new(ctx.classes);
    let desc = test.method_type(chain.owner, site.as_ref(), chain)?;
    let (input, mid, _) = parent_callback_variables(ctx, &test, &desc, inner)?;
    if ivar(&desc.params[1]) != Some(mid) { return None; }

    let generic = methods.iter().find(|m| m.generic())?;
    let nested = solver.method_type(generic.owner, r.as_ref(), generic)?;
    let base = solver.vars.len();
    solver.jls = true;
    solver.keep_object = true;
    let value = solver.lift_call(ctx, child)?;
    let index = ivar(&value)?;
    solver.return_compatible(&value, &nested.params[0]).ok()?;
    solver.return_compatible(&nested.result, &outer.params[0]).ok()?;
    if fresh::FreshVariables::bounded(ctx.classes, &solver.vars, 0, &vec![None; solver.vars.len()]) {
        return None;
    }
    // javac incorporates the inner identity before the declared parent
    // and displays the upper bounds in reverse incorporation order.
    let var = &mut solver.vars[index];
    let bounds = var.upper.iter().cloned().collect::<Vec<_>>();
    let [parent, top, obj, inside, out] = bounds.as_slice() else { return None };
    if ivar(parent) != Some(base + mid) || ivar(top) != Some(base + input) || !is_object(obj)
        || *inside != nested.result || *out != outer.params[0]
    {
        return None;
    }
    var.upper = vec![inside.clone(), parent.clone(), obj.clone(), top.clone(), out.clone()].into();
    if ctx.diagnostics.is_some() {
        solver.failure = Some((index, Bound::Upper, Bound::Upper));
        return Some((solver.format_failure(false, false)?, String::new()));
    }
    let mut clauses = WhereClauses::default();
    let scope = Declaration(chain.owner, Some(chain.method));
    let owner = Declaration(method.owner, Some(method.method));
    let wrapper = Declaration(generic.owner, Some(generic.method));
    clauses.variable(ctx.classes, &solver.vars[0].name, owner);
    clauses.variable(ctx.classes, &solver.vars[index].name, scope);
    clauses.variable(ctx.classes, &solver.vars[1].name, wrapper);
    let label = |i: usize, origin| clauses.plain_name(&solver.vars[i].name, origin)
        .unwrap_or_else(|| solver.vars[i].name.clone());
    let mut names = crate::diagnostics::names::SimpleNames::new(true);
    for candidate in [method, chain, generic] {
        names.add_method(ctx.classes, candidate.owner, candidate.method);
    }
    let required = label(0, owner);
    let bounds = [required.clone(), label(base + input, scope), "Object".into(),
        label(base + mid, scope), label(1, wrapper)].join(",");
    let reason = crate::messages::message("compiler.misc.incompatible.upper.bounds",
        &[&label(index, scope), &bounds]);
    let text = crate::messages::message("compiler.err.cant.apply.symbol", &[
        &crate::messages::kind(false, "method"), &method.name, &required, &"Object",
        &crate::messages::kind(false, method.owner.diagnostic_kind()),
        &crate::diagnostics::TypePrinter::new(ctx.classes).plain().class_name(&method.owner.name), &reason,
    ]);
    clauses.names = Some(Box::new(names));
    Some((text, clauses.render_plain(ctx.classes)))
}

fn array_identity_input(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    let Expr::Call(receiver, name, args, None, _) = arg else { return false };
    if args.len() != 1 { return false; }
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters || method.flags & VARARGS != 0 { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    solver.vars.len() == 1 && ivar(&sig.result) == Some(0) && sig.params == [sig.result]
        && (solver.vars[0].upper.iter().all(is_object) || solver.vars[0].recursive_upper(0))
}

pub(in crate::compile) enum ArrayConflict {
    Deferred(String),
    Argument(String),
    Bounds(Option<Box<PlainBounds>>),
}

// A factory returning A[] can lift a recursively bounded callback result
// through a conditional into T[]. If the prefix has no instantiation,
// javac recovers T as Object before checking the trailing invariant input.
pub(in crate::compile) fn array_argument_conflict(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<(String, ArrayConflict)> {
    let (last, prefix) = args.split_last()?;
    if !matches!(last, Expr::Name(..)) || !method.generic() || method.fixed_parameters
        || method.flags & VARARGS != 0
        || !prefix.iter().any(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
            && ctx.has_nested_callback(arg))
    {
        return None;
    }
    let mut solver = Solver::for_callback_error(ctx.classes, ctx.diagnostics.is_none(), false);
    let MethodType { params, .. } = solver.method_type(method.owner, receiver, method)?;
    let (formal, inputs) = params.split_last()?;
    if params.len() != args.len() || solver.vars.len() != 1
        || !solver.vars[0].upper.iter().all(is_object)
        || !formal.direct_arguments().iter().any(|t| ivar(t) == Some(0))
        || !prefix.iter().zip(inputs).any(|(arg, p)| matches!(p, Type::Array(c, _) if ivar(c) == Some(0))
            && matches!(arg, Expr::Conditional(..) | Expr::Switch(_)))
    {
        return None;
    }
    let rejected = solver.applicability(ctx, method, &params, args)?.is_err();
    // A sibling can make the full set of constraints solvable even
    // though javac rejects the nested invocation before fixing T.
    let sibling = prefix.iter().zip(inputs).any(|(arg, param)| ivar(param) == Some(0)
        || matches!(arg, Expr::Lambda(_)) && param.direct_arguments().iter().any(|t| ivar(t) == Some(0)));
    if !rejected && !sibling { return None; }
    let from = ctx.evidence(last)?;
    let required = substitute(formal, &[Some(object())]);
    if !rejected && from != required { return None; }
    let mut incompatible_input = false;
    let mut recursive_sibling = None;
    let mut sibling_call = None;
    for (index, (arg, param)) in prefix.iter().zip(inputs).enumerate() {
        // Reconstruct the failed array inference without fixing its
        // element type from a concrete sibling argument or lambda result.
        // Keep variables lifted from nested calls in declaration order.
        if ivar(param) == Some(0) || matches!(arg, Expr::Lambda(_)) {
            let mut lifted = solver.clone();
            lifted.argument(ctx, arg, param)?;
            // A recursive input may solve in isolation and still conflict
            // with the type fixed by the invariant trailing argument. Only
            // follow a direct result or a result forwarded by an identity.
            if rejected && from != required && index == 0 && ivar(param) == Some(0)
                && let Some(view) = lifted.supertype(&from, formal.declared_name()?)
                && let [target] = view.direct_arguments() && proper(target)
                && !matches!(target, Type::Wildcard | Type::Extends(_) | Type::Super(_))
                && (lifted.vars.len() == 2 || lifted.vars.len() == 3 && identity_method(ctx, arg))
            {
                let i = lifted.vars.len() - 1;
                let v = &lifted.vars[i];
                incompatible_input = v.recursive_upper(i) && v.lower.is_empty() && v.eq.is_empty()
                    && v.upper.iter().any(|t| ivar(t) == Some(i - 1))
                    && lifted.declared_conflict(i, target, &mut lifted.proper_lowers(), true);
            }
            // Resolve an unconstrained recursive result lifted through id()
            // before the invariant argument fixes the outer variable to Object.
            if index == 0 && ivar(param) == Some(0) && prefix.len() == 2 && from == required && lifted.vars.len() == 3
                && lifted.vars[2].recursive_upper(2) && identity_method(ctx, arg)
                && lifted.clone().solve().is_none()
                && let Some(failure) = lifted.array_upper_reason(&params, &object(), false)
            {
                recursive_sibling = Some(failure);
                continue;
            }
            // A unary call with a proper lower bound (for example id(1))
            // contributes a fresh result of its own. Keep it separate so
            // solving the array does not prematurely choose that result.
            if from == required && prefix.len() == 2 && index == 0 && ivar(param) == Some(0)
                && let Expr::Call(_, _, inner, None, _) = arg
                && lifted.vars.len() > solver.vars.len() && array_identity_input(ctx, arg)
                && let v = &lifted.vars[solver.vars.len()]
                && v.lower.iter().any(|t| proper(t) && *t != Type::Null)
            {
                let mut input = &inner[0];
                let mut depth = 1;
                while depth < lifted.vars.len() - solver.vars.len()
                    && let Expr::Call(_, _, nested, None, _) = input
                    && array_identity_input(ctx, input)
                {
                    input = &nested[0];
                    depth += 1;
                }
                if depth == lifted.vars.len() - solver.vars.len() {
                    sibling_call = Some((lifted, solver.vars.len(), input));
                    continue;
                }
            }
            if lifted.vars.len() > solver.vars.len() {
                solver = lifted;
            }
            continue;
        }
        solver.argument(ctx, arg, param)?;
    }
    let deferred_expr = match solver.deferred.as_slice() {
        [node] => Some((node.expr, (*node.formal).clone())),
        _ => None,
    };
    let deferred = !solver.deferred.is_empty();
    if let Some(mut failure) = recursive_sibling {
        // A callback checked during applicability contributes its own
        // conflict before javac reports the one in the sibling.
        if !deferred && solver.vars.len() == 3 && solver.clone().solve().is_none()
            && let Some(array) = solver.array_upper_reason(&params, &object(), false)
        {
            failure = array;
        }
        return Some((failure.reason?, ArrayConflict::Bounds(failure.plain)));
    }
    // A deferred lambda reports a check-phase error on the call
    // parentheses, rather than an applicability error on the method name.
    if deferred && !rejected {
        let nodes = std::mem::take(&mut solver.deferred);
        if !solver.reduce_nodes_until_failure(ctx, nodes, &BranchScopes::default(), false)?.is_empty() {
            return None;
        }
    }
    // The uninstantiated recursive result is checked before the list.
    // A proper callback result is a lower bound of the fresh component.
    if rejected != deferred && from == required && prefix.len() == 2
        && ivar(&inputs[0]) == Some(0) && solver.vars.len() >= 3
        && solver.vars[1].recursive_upper(1) && solver.vars[1].lower.is_empty()
        && solver.vars[1].eq.is_empty() && solver.vars[1].upper.contains(&inference(0))
        && solver.vars[2].upper.contains(&inference(0))
        && solver.vars[2].lower.iter().any(|t| proper(t) && *t != Type::Null)
    {
        if deferred {
            let (Expr::Lambda(lambda), formal) = deferred_expr? else { return None };
            let (_, inputs, _) = ctx.functional_signature(&formal).ok()?;
            let mut pool = Pool::default();
            let mut probe = ctx.type_probe(&mut pool);
            for (name, param) in lambda.params.iter().zip(&inputs) {
                probe.declare(name, param).ok()?;
            }
            let LambdaBody::Value(body) = &lambda.body else { return None };
            let name = format!("{}2.{}", crate::syntax::FRESH_VARIABLE, solver.vars[2].name);
            let fresh = Type::Variable(name.into(), object().into());
            return solver.deferred_array_mismatch(ctx, 2, &fresh, probe.evidence(&body.expr)?, true);
        }
        let raw = solver.lifted_lower_error(2, 1);
        let plain = if ctx.diagnostics.is_none() {
            let ty = ctx.diagnostic_standalone_type(&prefix[0]).or_else(|| ctx.evidence(&prefix[0]))?;
            let name = format!("{}2.{}", crate::syntax::FRESH_VARIABLE, solver.vars[2].name);
            let fresh = Type::Variable(name.into(), object().into());
            solver.plain_reference_bounds(2, Some(&fresh), &params, Some((0, ty)))
        } else { None };
        return Some((raw, ArrayConflict::Bounds(plain)));
    }
    if incompatible_input && !ctx.convertible(&from, &required, true).ok()? {
        return Some(array_argument_mismatch(ctx, &solver, &from, &required));
    }
    let mut trial = solver.clone();
    if trial.solve().is_some() { return None; }
    let (failed, Bound::Upper, Bound::Upper) = trial.failure? else { return None };
    if failed == 0 || !solver.vars.get(failed)?.recursive_upper(failed) { return None; }
    if from == required && sibling && failed == 2 && solver.vars.len() == 3 {
        if let Some((mut lifted, i, input)) = sibling_call {
            let linked = trial.vars[failed].upper.iter().any(|t| ivar(t) == Some(0));
            let name = &lifted.vars[i].name;
            let fresh_name = format!("{}{}.{}", crate::syntax::FRESH_VARIABLE, i, name);
            let mut bounds = Vec::new();
            if deferred && linked {
                bounds.extend([lifted.named(&inference(0)), object()]);
            }
            if lifted.vars[i].recursive_upper(i) {
                for ty in lifted.vars[i].upper.iter().take(lifted.vars[i].declared_upper_count) {
                    let bound = crate::syntax::map_inference(ty, &mut |j| {
                        let label = if deferred && linked { name } else { &fresh_name };
                        (j as usize == i).then(|| Type::Variable(label.clone().into(), object().into()))
                    });
                    bounds.push(bound);
                }
            }
            if bounds.is_empty() { bounds.push(object()); }
            let fresh = Type::Variable(fresh_name.into(), Type::Intersection(bounds).into());
            if deferred && lifted.vars.len() > i + 1 {
                // javac keeps the link to the immediate child as well as
                // the proper lower bound propagated from the end of the chain.
                lifted.vars[i].lower.push(inference(i + 1));
                let raw = lifted.lifted_lower_error(i, 1);
                let mut text = String::new();
                if ctx.diagnostics.is_none() {
                    let origins = lifted.origins.as_ref()?;
                    let owner = origins.first()?.1;
                    let scope = origins.iter().find(|(r, _)| r.contains(&(i + 1)))?.1;
                    let mut clauses = WhereClauses::default();
                    clauses.plain_fresh(ctx.classes, &fresh, 0, owner);
                    clauses.formals(ctx.classes, scope);
                    let inferred = clauses.plain_fresh(ctx.classes, &fresh, 0, owner);
                    let bounds: Vec<_> = lifted.vars[i].lower.iter()
                        .map(|t| clauses.plain_type(&lifted.named(t), scope)).collect();
                    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes).plain();
                    let reason = crate::messages::msg!("compiler.misc.inferred.do.not.conform.to.lower.bounds",
                        printer.print(&inferred), printer.print_types(&bounds));
                    text = crate::messages::msg!("compiler.err.prob.found.req", reason) + &clauses.render_plain(ctx.classes);
                }
                return Some((raw, ArrayConflict::Deferred(text)));
            }
            if deferred {
                return lifted.deferred_array_mismatch(ctx, i, &fresh, ctx.evidence(input)?, false);
            }
            if !linked {
                let raw = lifted.lifted_lower_error(i, 1);
                let plain = lifted.plain_reference_bounds(i, Some(&fresh), &params, None);
                return Some((raw, ArrayConflict::Bounds(plain)));
            }
        }
        let failure = solver.array_upper_reason(&params, &object(), deferred)?;
        if deferred {
            let var = &mut *trial.vars[failed];
            let links = var.upper.iter().rev().take_while(|t| ivar(t).is_some()).count();
            if links > 1 {
                var.upper.reverse_from(var.upper.len() - links);
            }
            let raw = trial.failure_message()?;
            let mut reason = String::new();
            if ctx.diagnostics.is_none() {
                if trial.vars[failed].upper.iter().any(|t| ivar(t) == Some(0)) {
                    trial.trace.as_mut()?.methods = trial.origins.take()?;
                    let clauses = trial.failure_clauses_with_labels(true)?;
                    reason = crate::messages::msg!("compiler.err.prob.found.req", trial.format_failure(false, true)?);
                    reason.push_str(&clauses.render_plain(ctx.classes));
                } else {
                    let b = failure.plain?;
                    reason = crate::messages::msg!("compiler.err.prob.found.req", b.reason) + &b.suffix;
                }
            }
            return Some((raw, ArrayConflict::Deferred(reason)));
        }
        return Some((failure.reason?, ArrayConflict::Bounds(failure.plain)));
    }
    if !rejected || ctx.convertible(&from, &required, true).ok()? { return None; }
    Some(array_argument_mismatch(ctx, &solver, &from, &required))
}

fn array_argument_mismatch(ctx: &Context<'_, '_>, solver: &Solver<'_, '_, '_>, from: &Type, required: &Type) -> (String, ArrayConflict) {
    let raw = format!(
        "(compiler.misc.infer.no.conforming.assignment.exists: {}, (compiler.misc.inconvertible.types: {}, {}))",
        variable_names(&solver.vars), solver.show(from), solver.show(required)
    );
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes).plain().simple();
    let detail = crate::messages::msg!("compiler.misc.inconvertible.types", printer.print(from), printer.print(required));
    (raw, ArrayConflict::Argument(crate::messages::msg!("compiler.err.prob.found.req", detail)))
}

// A failed solve can leave no diagnostic when incorporating the upper
// bound from a sibling wildcard. Follow X <: A <: T from the callback
// result through the array component to the contravariant argument.
impl Solver<'_, '_, '_> {
    fn deferred_array_mismatch(
        &self, ctx: &Context<'_, '_>, i: usize, fresh: &Type, actual: Type, lambda_result: bool,
    ) -> Option<(String, ArrayConflict)> {
        let name = &self.vars[i].name;
        let mut detail = format!("(compiler.misc.inconvertible.types: {}, {name})", self.show(&actual));
        if lambda_result {
            detail = format!("(compiler.misc.incompatible.ret.type.in.lambda: {detail})");
        }
        let raw = format!("(compiler.misc.infer.no.conforming.assignment.exists: {name}, {detail})");
        let mut text = String::new();
        if ctx.diagnostics.is_none() {
            let origins = self.origins.as_ref()?;
            let owner = origins.first()?.1;
            let scope = origins.iter().find(|(r, _)| r.contains(&i))?.1;
            let mut clauses = WhereClauses::default();
            clauses.formals(self.classes, scope);
            let required = clauses.plain_fresh(self.classes, fresh, 0, owner);
            clauses.label_fresh_bounds(scope);
            let label = clauses.plain_name(name, scope)?;
            let mut printer = crate::diagnostics::TypePrinter::new(self.classes).plain();
            let mut detail = crate::messages::msg!("compiler.misc.inconvertible.types", printer.print(&actual), printer.print(&required));
            if lambda_result {
                detail = crate::messages::msg!("compiler.misc.incompatible.ret.type.in.lambda", detail);
            }
            let reason = crate::messages::msg!("compiler.misc.infer.no.conforming.assignment.exists", label, detail);
            text = crate::messages::msg!("compiler.err.prob.found.req", reason) + &clauses.render_plain(self.classes);
        }
        Some((raw, ArrayConflict::Deferred(text)))
    }

    pub(super) fn array_upper_conflict(&self, params: &[Type], args: &[Expr]) -> Option<Rejection> {
        if self.vars.len() != 3 || !wildcard_array_inputs(params, args) { return None; }
        let parent = &self.vars[0];
        let mut targets = parent.upper.iter().filter(|t| !is_object(t));
        let target = targets.next()?;
        if targets.next().is_some() || !proper(target) { return None; }
        self.array_upper_reason(params, target, false)
    }

    fn array_upper_reason(&self, params: &[Type], target: &Type, deferred: bool) -> Option<Rejection> {
        let wrapper = &self.vars[1];
        let child = &self.vars[2];
        if !child.recursive_upper(2) || !child.lower.is_empty() || !child.eq.is_empty() {
            return None;
        }
        let outer = wrapper.upper.iter().find(|t| ivar(t) == Some(0))?;
        let middle = child.upper.iter().find(|t| ivar(t) == Some(1))?;
        let class = |t: &Type| t.class_name().and_then(|n| self.classes.get(&n).ok())
            .is_some_and(|c| c.flags & INTERFACE == 0);
        let mut bounds: Vec<_> = child.upper.iter().take(child.declared_upper_count).cloned().collect();
        // A concrete class anchors the intersection. With interfaces
        // alone javac reports the fresh component bounded by the wildcard.
        let anchored = bounds.iter().any(class) || !is_object(target) && class(target);
        if anchored {
            if !is_object(target) && !bounds.contains(target) { bounds.insert(0, target.clone()); }
            bounds.insert(0, outer.clone());
            bounds.extend([object(), middle.clone()]);
        } else {
            bounds.push(middle.clone());
            if !is_object(target) { bounds.push(target.clone()); }
            bounds.push(object());
        }
        let mut trial = self.clone();
        // Diagnostic bounds are read in reverse incorporation order.
        bounds.reverse();
        trial.vars[2].upper = bounds.into();
        trial.vars[2].declared_upper_count = 0;
        trial.failure = Some((2, Bound::Upper, Bound::Upper));
        let mut plain = trial.plain_reference_bounds(2, None, params, None);
        if !anchored && let Some(out) = plain.as_deref_mut() {
            let origins = self.origins.as_ref()?;
            let owner = origins.first()?.1;
            let scope = origins.iter().find(|(r, _)| r.contains(&2))?.1;
            let mut clauses = WhereClauses::default();
            if !deferred { clauses.formals(self.classes, owner); }
            clauses.variable(self.classes, &child.name, scope);
            let label = |name: &String| Type::Variable(name.clone().into(), object().into());
            let mut shown = Vec::new();
            clauses.plain_fresh_pair_with(owner, [child.name.clone(), wrapper.name.clone()], |[x, a]| {
                let mut upper = vec![label(a)];
                for t in child.upper.iter().take(child.declared_upper_count) {
                    let bound = crate::syntax::map_inference(t, &mut |i| (i == 2).then(|| label(x)));
                    shown.push(bound.clone());
                    upper.push(bound);
                }
                shown.push(label(a));
                if !is_object(target) { shown.push(target.clone()); }
                shown.push(object());
                [Type::Intersection(upper), target.clone()]
            });
            let name = clauses.plain_name(&child.name, scope)?;
            let types = crate::diagnostics::TypePrinter::new(self.classes).plain().print_types(&shown);
            out.reason = crate::messages::text("compiler.misc.incompatible.upper.bounds", &[&name, &types]);
            out.suffix = clauses.render_plain(self.classes);
        }
        Some(Rejection {
            reason: trial.failure_message(),
            plain,
            unsolvable: true,
            uninferred_conflict: false,
        })
    }
}

fn wildcard_array_inputs(params: &[Type], args: &[Expr]) -> bool {
    params.iter().zip(args).any(|(p, a)| matches!(p, Type::Array(c, _) if ivar(c) == Some(0))
        && matches!(a, Expr::Conditional(..) | Expr::Switch(_)))
        && params.iter().any(|p| p.direct_arguments().iter()
            .any(|t| matches!(t, Type::Super(c) if ivar(c) == Some(0))))
}

pub(in crate::compile) fn plain_array_failure(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>, args: &[Expr],
) -> Option<PlainBounds> {
    let mut solver = Solver::for_callback_error(ctx.classes, true, false);
    let MethodType { params, .. } = solver.method_type(method.owner, receiver, method)?;
    if solver.vars.len() != 1 || !wildcard_array_inputs(&params, args) { return None; }
    let rejection = solver.applicability(ctx, method, &params, args)?.err()?;
    rejection.plain.map(|b| *b)
}

/// Saving a conditional or switch as a single value joins its arm types.
/// Recover conflicting bounds on a fixed parameter of a varargs call
/// before that join can turn the type arguments into wildcards.
pub(in crate::compile) fn varargs_branch_conflict(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<(String, String)> {
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.trace = Some(Box::default());
    let MethodType { params, .. } = solver.method_type(method.owner, receiver, method)?;
    for (arg, formal) in args.iter().zip(params.split_last()?.1) {
        if !matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) {
            continue;
        }
        let scopes = BranchScopes::collect(ctx, arg)?;
        if !scopes.all_results(ctx, arg, &mut |part| {
            scopes.with_scope(ctx, part, |ctx| solver.argument(ctx, part, formal).is_some())
        }) {
            break;
        }
    }
    if solver.failure.is_none() && solver.solve().is_some() {
        return None;
    }
    let (_, Bound::Eq, _) = solver.failure? else { return None };
    Some((solver.failure_message()?, solver.format_failure(false, true)?))
}
