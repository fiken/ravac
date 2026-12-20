//! The types that an outermost generic invocation and those nested in it infer together.

use super::*;

/// What the inference of nested calls with the outermost one collects.
#[derive(Clone, Default)]
pub(super) struct Recorded {
    calls: Vec<RecordedCall>,
    /// The method references that the variables of the calls were in scope for, by offset.
    pub(super) references: Vec<usize>,
    /// Bounds on captures, which javac checks only once the captures are instantiated.
    pub(super) dropped: Vec<(usize, Bound, Type)>,
    /// The results of the calls lifted so far with their targets, which javac also compares once
    /// all variables are instantiated.
    results: Vec<(Type, Type)>,
    /// The variables solved for the inputs of a callback.
    pub(super) settled: Vec<usize>,
}

/// The method that a lifted call invokes and its inference variables.
#[derive(Clone)]
pub(super) struct RecordedCall {
    site: usize,
    method: *const Method,
    variables: std::ops::Range<usize>,
    /// Variable arity, with the last arguments in an array.
    expanded: bool,
}

pub(in crate::compile) struct JointCall {
    pub method: *const Method,
    pub expanded: bool,
    pub types: InvocationTypes,
}

/// The calls inferred together by the offset of their argument lists, and the method references
/// checked with them.
pub(in crate::compile) type JointTypes = HashMap<usize, std::rc::Rc<JointCall>>;

/// The method references that yield `arg` or the result of a lambda, by offset.
pub(in crate::compile) fn reference_results(arg: &Expr) -> impl Iterator<Item = usize> {
    fn collect(arg: &Expr, out: &mut Vec<usize>) {
        specificity::all_results(arg, &mut |part| {
            match part {
                Expr::MethodReference(_, _, site, _) => out.push(*site),
                Expr::Lambda(lambda) => specificity::lambda_results(lambda).into_iter().for_each(|e| collect(e, out)),
                _ => {}
            }
            true
        });
    }
    let mut out = vec![];
    collect(arg, &mut out);
    out.into_iter()
}

/// Whether a method reference is an argument of a call that yields `arg`.
pub(super) fn nested_references(arg: &Expr) -> bool {
    !specificity::all_results(arg, &mut |part| {
        !matches!(part, Expr::Call(_, _, args, ..) if args.iter().any(|a| reference_results(a).next().is_some()))
    })
}

pub(in crate::compile) fn joint_types(
    ctx: &Context<'_, '_>,
    receiver: Option<&Expr>,
    name: &str,
    args: &[Expr],
    target: Option<&Type>,
    site: usize,
) -> Option<JointTypes> {
    let (site_type, mut methods) = invoked_methods(ctx, receiver, name, args)?;
    methods.retain(|m| potentially_applicable(ctx, m, site_type.as_ref(), args));
    let receiver_of = |method: &calls::Candidate<'_>| match &site_type {
        None if receiver.is_none() && method.flags & STATIC == 0 => {
            types::instance_type(ctx.classes, method.owner).ok().map(Some)
        }
        Some(ty) if let Some(base) = receiver => Some(Some(types::capture_receiver(ctx.classes, ty.clone(), base))),
        other => Some(other.clone()),
    };
    if methods.len() > 1 {
        // A method applicable by fixed arity excludes those that need variable arity.
        let arities: Vec<_> = methods.iter()
            .map(|m| applicable_arity(ctx, m, receiver_of(m)?.as_ref(), args))
            .collect();
        if arities.contains(&Some(false)) {
            let mut arities = arities.iter();
            methods.retain(|_| arities.next() != Some(&Some(true)));
        }
    }
    let method = match methods.as_slice() {
        [method] => method,
        _ => match ctx.applicable_overload(site_type.as_ref(), &methods, args) {
            Ok(Some((index, _, None))) => &methods[index],
            _ => return None,
        },
    };
    let receiver = receiver_of(method)?;
    let receiver = receiver.as_ref();
    let mut solver = joint_solver(ctx.classes);
    solver.recorded = Some(Box::default());
    let (params, result) = solver.joint_method(receiver, method)?;
    let own = solver.vars.len();
    solver.record_call(site, method, 0..own);
    let expanded = applicable_arity(ctx, method, receiver, args)?;
    let (mut solver, params) = solver.joint_arguments(ctx, &params, args, expanded)?;
    if solver.unchecked {
        return None;
    }
    if expanded {
        solver.record_expansion(0);
    }
    solver.incorporate_declared(0..own)?;
    solver.prepare_callback_result(ctx, &result, 0);
    let nested = std::mem::take(&mut solver.deferred);
    let nested = solver.complete_nested(ctx, nested, &BranchScopes::default())?;
    solver.deferred = nested;
    for (arg, param) in args.iter().zip(&params) {
        if poly(arg) && !pertinent(ctx, arg, param) {
            solver.deferred.push(Deferred::outer(arg, param));
        }
    }
    // javac erases an unchecked invocation before its target joins.
    if target.is_some() && args.iter().zip(&params).any(|(arg, param)| {
        poly(arg) && !pertinent(ctx, arg, param) && solver.ready_unchecked_callback(ctx, arg, param)
    }) {
        return None;
    }
    if let Some(target) = target {
        solver.settle_primitive_result(ctx, &result, target, 0);
        if solver.return_compatible(&result, target).is_err() {
            return None;
        }
    }
    let nodes = std::mem::take(&mut solver.deferred);
    let failed = solver.reduce_nodes(ctx, nodes, &BranchScopes::default());
    if !failed.is_some_and(|failed| failed.is_empty()) {
        return None;
    }
    let values = solver.clone().solve_nodes()?;
    let mut recorded = solver.recorded.take()?;
    if solver.recursive_fresh(&values) || !solver.recorded_bounds_fit(&recorded, &values) {
        return None;
    }
    let types = recorded.calls.into_iter().map(|call| {
        let args = values[call.variables].to_vec();
        let types = InvocationTypes { args, ..Default::default() };
        (call.site, std::rc::Rc::new(JointCall { method: call.method, expanded: call.expanded, types }))
    });
    if !method.generic() {
        let own: Vec<_> = args.iter().flat_map(reference_results).collect();
        recorded.references.retain(|site| !own.contains(site));
    }
    let references = recorded.references.into_iter().map(|site| {
        (site, std::rc::Rc::new(JointCall { method: std::ptr::null(), expanded: false, types: InvocationTypes::default() }))
    });
    Some(types.chain(references).collect())
}

fn joint_solver<'c, 'l, 'e>(classes: &'c Classes<'l>) -> Solver<'c, 'l, 'e> {
    let mut solver = Solver::new(classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.proper_first = true;
    solver.fresh_prefix = Some(super::fresh_prefix("applicable."));
    solver
}

/// Whether `method` is only applicable by variable arity, apart from any enclosing inference. The
/// bounds that the arguments pertinent to applicability give must have a solution on their own.
fn applicable_arity(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>, args: &[Expr],
) -> Option<bool> {
    let mut solver = joint_solver(ctx.classes);
    solver.overload_phase = true;
    let (params, _) = solver.joint_method(receiver, method)?;
    [false, true].into_iter().find(|&expanded| {
        (!expanded || method.flags & VARARGS != 0)
            && solver.joint_arguments(ctx, &params, args, expanded)
                .is_some_and(|(mut solver, _)| solver.solve_nodes().is_some())
    })
}

impl<'e> Solver<'_, '_, 'e> {
    /// Reduces the arguments pertinent to applicability. Also returns their parameters.
    fn joint_arguments(
        &self, ctx: &Context<'_, '_>, params: &[Type], args: &'e [Expr], expanded: bool,
    ) -> Option<(Self, Vec<Type>)> {
        let mut params = params.to_vec();
        if expanded {
            calls::expand_varargs(&mut params, args.len())?;
            params.truncate(args.len());
        }
        let mut solver = self.clone();
        let fits = params.len() == args.len() && args.iter().zip(&params).all(|(arg, param)| {
            poly(arg) && !pertinent(ctx, arg, param) || solver.argument(ctx, arg, param).is_some()
        });
        fits.then_some((solver, params))
    }
}

impl Solver<'_, '_, '_> {
    /// The parameters and the result of `method`, which can belong to a class without a signature.
    fn joint_method(&mut self, receiver: Option<&Type>, method: &calls::Candidate<'_>) -> Option<(Vec<Type>, Type)> {
        match self.method_type(method.owner, receiver, method) {
            Some(MethodType { params, result, .. }) => Some((params, result)),
            None => (!method.generic()).then(|| (method.params.clone(), method.result.clone())),
        }
    }

    /// Whether the bounds that the inference itself left out hold for its solution.
    fn recorded_bounds_fit(&self, recorded: &Recorded, values: &[Type]) -> bool {
        recorded.dropped.iter().all(|(a, kind, bound)| {
            let capture = &values[*a];
            let bound = Self::apply(bound, values);
            match kind {
                Bound::Eq => *capture == bound,
                Bound::Upper => self.assignable(capture, &bound),
                Bound::Lower => self.assignable(&bound, capture),
            }
        }) && recorded.results.iter().all(|(result, target)| {
            self.assignable(&Self::apply(result, values), &Self::apply(target, values))
        })
    }

    /// Whether a fresh variable has a recursive bound and others. The order in which javac finds its
    /// bounds then decides whether they have a `glb`.
    fn recursive_fresh(&self, values: &[Type]) -> bool {
        self.vars.iter().zip(values).any(|(var, value)| {
            matches!(value, Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
                && var.upper.iter().take(var.declared_upper_count).any(|t| ivar(t).is_none() && !proper(t))
                && self.vars.iter().zip(values).filter(|(_, v)| *v == value).flat_map(|(var, _)| &var.upper)
                    .filter(|t| ivar(t).is_none() && !is_object(t)).count() > 1
        })
    }

    /// Whether the variable is instantiated for the inputs of a callback.
    pub(super) fn settled(&self, a: usize) -> bool {
        self.recorded.as_ref().is_some_and(|recorded| recorded.settled.contains(&a))
    }

    pub(super) fn record_result(&mut self, result: &Type, target: &Type) {
        let Some(recorded) = &mut self.recorded else { return };
        let mut known = true;
        visit(target, &mut |i| known &= recorded.settled.contains(&i));
        if !known {
            recorded.results.push((result.clone(), target.clone()));
        } else if !proper(result) {
            // javac captures the result again for a target without free variables.
            let wildcards: Vec<_> = self.vars.iter().map(|v| v.capture.as_ref().map(|c| c.wildcard.clone())).collect();
            recorded.results.push((substitute(result, &wildcards), target.clone()));
        }
    }

    pub(super) fn record_call(&mut self, site: usize, method: &Method, variables: std::ops::Range<usize>) {
        if let Some(recorded) = &mut self.recorded {
            recorded.calls.push(RecordedCall { site, method, variables, expanded: false });
        }
    }

    /// Whether the method recorded at `index` is applicable apart from the enclosing inference, in
    /// the phase that its arguments were reduced in.
    pub(super) fn check_applicable(
        &self, ctx: &Context<'_, '_>, index: usize, method: &calls::Candidate<'_>, receiver: Option<&Type>, args: &[Expr],
    ) -> Option<()> {
        (applicable_arity(ctx, method, receiver, args)? == self.recorded.as_ref()?.calls[index].expanded).then_some(())
    }

    /// The index of the call recorded last, if it has these `variables`.
    pub(super) fn last_recorded(&self, variables: &std::ops::Range<usize>) -> Option<usize> {
        let calls = &self.recorded.as_ref()?.calls;
        (calls.last()?.variables == *variables).then(|| calls.len() - 1)
    }

    pub(super) fn record_expansion(&mut self, index: usize) {
        if let Some(recorded) = &mut self.recorded {
            recorded.calls[index].expanded = true;
        }
    }
}

/// The type of a call inferred with the one around it, which has already checked it against
/// `target`. javac compares the captures of that inference, which typing the call again replaces.
pub(in crate::compile) fn solved_result(ctx: &Context<'_, '_>, actual: Type, target: &Type) -> Type {
    if actual.direct_arguments().is_empty() || target.direct_arguments().is_empty()
        || types::assignable(ctx.classes, &actual, target).unwrap_or(true)
    {
        return actual;
    }
    if actual.declared_name() == target.declared_name() {
        return target.clone();
    }
    let projected = || {
        let class = ctx.classes.get(actual.declared_name()?).ok()?;
        let declared = types::instance_type(ctx.classes, class).ok()?;
        let inherited = types::as_super(ctx.classes, &declared, target.declared_name()?).ok()??;
        let position = |t| inherited.direct_arguments().iter().position(|p| p == t);
        let args = declared.direct_arguments().iter().zip(actual.direct_arguments())
            .map(|(t, own)| position(t).map_or(own, |i| &target.direct_arguments()[i]).clone())
            .collect();
        let fitted = Type::Parameterized(class.name.as_str().into(), args);
        ctx.convertible(&fitted, target, true).ok()?.then_some(fitted)
    };
    projected().unwrap_or(actual)
}
