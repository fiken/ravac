//! Memoization of inference work across probes: lifted calls and argument targets.

use super::*;

struct LiftStart {
    deferred: usize,
    captured: usize,
    trace: usize,
    incomplete: usize,
    steps: usize,
    merges: [usize; 5],
    failure: Option<(usize, Bound, Bound)>,
    node_failure: bool,
    lifted_from: Option<usize>,
}

/// The variables, bounds and pending nodes one nested call added to a bound set.
pub(in crate::compile) struct LiftRecord {
    indices: std::ops::Range<usize>,
    method: usize,
    thrown: Box<[Type]>,
    vars: VarSuffix,
    deferred: Vec<DeferredRecord>,
    captured: Vec<CapturedCall>,
    result: Type,
    steps: usize,
    unchecked: bool,
    unchecked_bounds: bool,
    had_deferred: bool,
    late_erasure: u32,
    merges: Merges,
    failure: Option<(usize, Bound, Bound)>,
    lifted_from: Option<usize>,
}

/// How `argument_target_uncached` treats a node that javac instantiates with fresh variables.
#[derive(Default)]
pub(super) struct FreshNodes {
    /// Instantiate such a node as javac does, and check it against all its bounds.
    pub(super) required: bool,
    /// The invocation as a whole has no solution, even if the argument has a target.
    pub(super) failed: std::cell::Cell<bool>,
    /// `Solver::uncompared`.
    pub(super) uncompared: std::cell::Cell<bool>,
}

struct DeferredRecord {
    expr: *const Expr,
    scopes: BranchScopes,
    formal: std::rc::Rc<Type>,
    variables: std::ops::Range<usize>,
    varargs: bool,
    position: Option<u32>,
}

/// A call without nested calls: javac propagates the bounds of deeper ones in another order,
/// which decides whether a merged node has a solution.
fn simple_call(arg: &Expr) -> bool {
    matches!(arg, Expr::Call(_, _, args, ..)
        if !args.iter().any(|a| poly(a) || a.uses_diamond() || matches!(a, Expr::Call(..))))
}

pub(super) fn cached_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
    fixed: bool,
    misfit: bool,
) -> Option<Type> {
    let mut types: Vec<Option<&Type>> = vec![receiver, target, method.inference_target.as_ref()];
    types.extend(prefix.iter().map(Some));
    let site = ctx.invocation_site(false, None);
    let diamond = ctx.propagated_to_diamond(site);
    let retry = method.generic()
        && (poly(&args[0])
            || args[0].branches()
            || args[0].uses_diamond()
            || simple_call(&args[0]) && !args.iter().any(poly))
        && !ctx.unsolved(site)
        && (target.is_some() || diamond != Some(false));
    let salt = (
        if fixed { "fixed target" } else { "target" },
        ctx.top_level_call(),
        !prefix.is_empty() && ctx.unchecked_argument,
        ctx.pool.emitting,
        ctx.probing_types && ctx.argument_selector.is_none(),
        misfit,
        (retry, diamond, method.competing_overload, !method.nested_results.is_empty()),
        method.owner.name.as_str(),
        method.name.as_str(),
        method.binary_signature.as_deref().unwrap_or(""),
    );
    ctx.memo(args.as_ptr() as usize, salt, &types, || {
        let attempt = |expanded: Option<bool>, mode: &FreshNodes| {
            argument_target_uncached(ctx, method, receiver, prefix, args, target, expanded, misfit, mode)
        };
        let varargs = !fixed && method.flags & VARARGS != 0;
        let solve = |mode: &FreshNodes| {
            attempt(fixed.then_some(false), mode)
                .or_else(|| varargs.then(|| attempt(Some(true), mode)).flatten())
        };
        let mode = FreshNodes::default();
        let mut result = solve(&mode);
        let mut failed = mode.failed.get();
        if result.is_none() && retry && !mode.uncompared.get() && !applicability::ambiguous_callback(ctx, &args[0]) {
            let mode = FreshNodes { required: true, ..Default::default() };
            result = solve(&mode);
            failed = result.is_none();
        }
        if (failed || result.is_none()) && method.generic() {
            ctx.unsolved_argument(&args[0]);
        }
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

pub(super) fn covered_key(ctx: &Context<'_, '_>, method: usize, args: &[Expr], target: &Type) -> (usize, u64) {
    ctx.memo_key(args.as_ptr() as usize, ("covered", method), &[Some(target)])
}

/// The instantiated exceptions, if the invocation type of the call with `args` was inferred against `target` as
/// part of the enclosing invocation: javac checks a nested generic call only within the
/// enclosing inference context, so its own inference cannot fail against that target.
pub(in crate::compile) fn inferred_by_enclosing(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    args: &[Expr],
    target: &Type,
) -> Option<Box<[Type]>> {
    if args.is_empty() {
        return None;
    }
    let probes = ctx.probes.get()?;
    let key = covered_key(ctx, std::ptr::from_ref(method.method) as usize, args, target);
    probes.borrow().covered.get(&key).cloned()
}

impl Context<'_, '_> {
    pub(in crate::compile) fn memo_key(
        &self,
        site: usize,
        salt: impl std::hash::Hash,
        types: &[Option<&Type>],
    ) -> (usize, u64) {
        use std::hash::{Hash, Hasher};
        let mut hasher = crate::hash::FxHasher::default();
        salt.hash(&mut hasher);
        self.method.name.hash(&mut hasher);
        (self.fixed_generic_argument, self.generic_overload, self.array_target, self.nested_inference()).hash(&mut hasher);
        if let Some(callback) = self.factory_callback_site {
            callback.hash(&mut hasher);
        }
        self.locals.hash(&mut hasher);
        types.hash(&mut hasher);
        (site, hasher.finish())
    }

    pub(super) fn memo(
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
}

impl<'e> Solver<'_, '_, 'e> {
    /// `lift_call_result` for a call whose lifted variables, as javac's argument cache
    /// keeps a nested call's partially inferred type, are reused by later lifts of the
    /// same call in the same scope; renumbered when other variables precede them.
    pub(super) fn lift_call_cached(&mut self, ctx: &Context<'_, '_>, call: &'e Expr, speculative: bool) -> Option<(Type, usize, Box<[Type]>)> {
        let scoped_variables = ctx.locals.iter().any(|(_, ty)| !proper(ty));
        // A replayed lift records neither the origins of its variables nor its calls.
        if scoped_variables || self.origins.is_some() || self.recorded.is_some() {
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
                    self.had_deferred,
                    self.captured_calls.is_some(),
                    self.lifted_from.is_some(),
                    self.incomplete_bounds.is_some(),
                    self.uninferred_nodes,
                    self.target_first,
                    self.diamond_retry,
                    self.overload_phase,
                    self.check_array_rank,
                    self.merges.is_some(),
                    self.lambda_result,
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
            return Some(self.replay(&record));
        }
        // Only a speculative lift discards the entire solver on failure. A
        // diagnostic may still need its partial bounds, so never skip that work.
        let remember = speculative && self.trace.is_none() && self.failure.is_none();
        if remember && probes.borrow().failed_lifts.get(&key)
            .is_some_and(|steps| self.steps + steps <= MAX_STEPS)
        {
            return None;
        }
        let held = self.vars.clone();
        let start = LiftStart {
            deferred: self.deferred.len(),
            captured: self.captured_calls.as_ref().map_or(0, Vec::len),
            trace: self.trace.as_ref().map_or(0, |t| t.methods.len()),
            incomplete: self.incomplete_bounds.as_ref().map_or(0, |b| b.len()),
            steps: self.steps,
            merges: self.merges.as_ref().map_or([0; 5], |m| {
                [m.sites.len(), m.kept.len(), m.own.len(), m.contained.len(), m.direct.len()]
            }),
            failure: self.failure,
            node_failure: self.node_failure.is_some(),
            lifted_from: self.lifted_from,
        };
        let Some((result, method, thrown)) = self.lift_call_method(ctx, call, |_| true) else {
            // Cache only a bound conflict on variables owned by the call.
            // A step limit or a failed lookup alone is not such a conflict.
            if remember && self.steps <= MAX_STEPS && self.failure.is_some()
                && self.closed_lift(&held, &start, None, &[])
            {
                probes.borrow_mut().failed_lifts.insert(key, self.steps - start.steps);
            }
            return None;
        };
        if let Some(record) = self.record_lift(held, &start, &result, method, &thrown) {
            let mut probes = probes.borrow_mut();
            // Replaying a large lift at a different index copies its variables.
            // Keeping all the resulting suffixes makes nested suppliers quadratic
            // in space. Keep a short window for repeated probes, except when
            // deferred callbacks still need the record across many reductions.
            let limited = self.remapped_end > record.indices.start && record.deferred.is_empty();
            if probes.lifts.insert(key, std::rc::Rc::new(record)).is_some() {
                probes.remapped_lifts.retain(|k| *k != key);
            }
            if limited {
                if probes.remapped_lifts.len() == 8
                    && let Some(old) = probes.remapped_lifts.pop_front()
                {
                    probes.lifts.remove(&old);
                }
                probes.remapped_lifts.push_back(key);
            }
        }
        Some((result, method, thrown))
    }

    fn closed_lift(
        &self,
        held: &Vars,
        start: &LiftStart,
        result: Option<&Type>,
        thrown: &[Type],
    ) -> bool {
        let first = held.len();
        let unchanged = self.vars.extends(held);
        let own = |t: &Type| {
            let mut own = true;
            visit(t, &mut |i| own &= i >= first);
            own
        };
        let captured = self.captured_calls.as_deref().unwrap_or_default();
        unchanged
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
            && result.is_none_or(own)
            && thrown.iter().all(own)
            && self.vars.iter_from(first).all(|v| {
                v.capture.as_ref().is_none_or(|c| {
                    // A simple wildcard over a local variable is closed over
                    // this lift. Linked captures and compound bounds may
                    // contain references that replay cannot renumber.
                    !c.linked() && match &c.wildcard {
                        Type::Super(t) => is_object(&c.upper) && ivar(t).is_some_and(|i| i >= first),
                        Type::Extends(t) => **t == c.upper && ivar(t).is_some_and(|i| i >= first),
                        _ => false,
                    }
                }) && v.eq.iter().chain(&v.upper).chain(&v.lower).all(own)
            })
            && self.deferred[start.deferred..]
                .iter()
                .all(|d| own(&d.formal) && (d.variables.is_empty() || d.variables.start >= first))
            && captured[start.captured..]
                .iter()
                .all(|c| own(&c.target) && own(&c.actual))
    }

    fn record_lift(
        &self,
        held: Vars,
        start: &LiftStart,
        result: &Type,
        method: usize,
        thrown: &[Type],
    ) -> Option<LiftRecord> {
        let first = held.len();
        let captured = self.captured_calls.as_deref().unwrap_or_default();
        let closed = self.closed_lift(&held, start, Some(result), thrown);
        closed.then(|| LiftRecord {
            indices: first..self.vars.len(),
            method,
            thrown: thrown.into(),
            vars: self.vars.suffix(first),
            deferred: self.deferred[start.deferred..]
                .iter()
                .map(|d| DeferredRecord {
                    expr: std::ptr::from_ref(d.expr),
                    scopes: d.scopes.clone(),
                    formal: d.formal.clone(),
                    variables: d.variables.clone(),
                    varargs: d.varargs,
                    position: d.position,
                })
                .collect(),
            captured: captured[start.captured..].to_vec(),
            result: result.clone(),
            steps: self.steps - start.steps,
            unchecked: self.unchecked,
            unchecked_bounds: self.unchecked_bounds,
            had_deferred: self.had_deferred,
            late_erasure: self.late_erasure,
            merges: self.merges.as_ref().map_or_else(Merges::default, |m| Merges {
                sites: m.sites[start.merges[0]..].to_vec(),
                kept: m.kept[start.merges[1]..].to_vec(),
                own: m.own[start.merges[2]..].to_vec(),
                contained: m.contained[start.merges[3]..].to_vec(),
                direct: m.direct[start.merges[4]..].to_vec(),
            }),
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

    fn replay(&mut self, record: &LiftRecord) -> (Type, usize, Box<[Type]>) {
        let first = self.vars.len();
        let own = &record.indices;
        let shift = |i: usize| i + first - own.start;
        let moved = first != own.start;
        let map = |t: &Type| {
            let mut replace = |i: u32| own.contains(&(i as usize)).then(|| inference(shift(i as usize)));
            match t {
                _ if !moved => t.clone(),
                Type::Inference(i) => replace(*i).unwrap_or_else(|| t.clone()),
                _ => crate::syntax::map_inference(t, &mut replace),
            }
        };
        let renumber = |i| if own.contains(&i) { shift(i) } else { i };
        for var in record.vars.iter() {
            if !moved {
                self.vars.push(var.clone());
            } else {
                self.vars.push(Var {
                    declared: var.declared,
                    diamond_parameter: var.diamond_parameter,
                    factory_component: var.factory_component,
                    projected_capture: var.projected_capture,
                    direct_dependent_result: var.direct_dependent_result,
                    binary: var.binary,
                    name: var.name.clone(),
                    eq: var.eq.remap(renumber, map),
                    upper: var.upper.remap(renumber, map),
                    declared_upper_count: var.declared_upper_count,
                    lower: var.lower.remap(renumber, map),
                    positions: var.positions.clone(),
                    throws: var.throws,
                    capture: var.capture.as_ref().map(|c| {
                        let mut shifted = (**c).clone();
                        shifted.wildcard = map(&c.wildcard);
                        shifted.upper = map(&c.upper);
                        std::rc::Rc::new(shifted)
                    }),
                }.into());
            }
        }
        if moved && own.len() >= 128 {
            self.remapped_end = self.vars.len();
        }
        for d in &record.deferred {
            self.deferred.push(Deferred {
                // SAFETY: the record is keyed by the call it was lifted from, which owns
                // the nested expressions and outlives this solver.
                expr: unsafe { &*d.expr },
                scopes: d.scopes.clone(),
                formal: if moved { map(&d.formal).into() } else { d.formal.clone() },
                variables: if d.variables.is_empty() {
                    d.variables.clone()
                } else {
                    shift(d.variables.start)..shift(d.variables.end)
                },
                varargs: d.varargs,
                position: d.position,
            });
        }
        if let Some(calls) = &mut self.captured_calls {
            calls.extend(record.captured.iter().map(|c| CapturedCall {
                site: c.site,
                target: map(&c.target),
                actual: map(&c.actual),
            }));
        }
        if let Some(merges) = &mut self.merges {
            merges.sites.extend(record.merges.sites.iter().map(|(site, vars)| (*site, shift(vars.start)..shift(vars.end))));
            merges.kept.extend(record.merges.kept.iter().map(|&(b, a)| (shift(b), shift(a))));
            merges.own.extend(record.merges.own.iter().map(|&i| shift(i)));
            merges.contained.extend(record.merges.contained.iter().map(|&(a, b)| (shift(a), shift(b))));
            merges.direct.extend(record.merges.direct.iter().map(|(i, ty, instance)| (shift(*i), map(ty), instance.clone())));
        }
        self.steps += record.steps;
        self.unchecked |= record.unchecked;
        self.unchecked_bounds |= record.unchecked_bounds;
        self.had_deferred |= record.had_deferred;
        self.late_erasure |= record.late_erasure;
        if self.failure.is_none() {
            self.failure = record.failure.map(|(a, x, y)| (shift(a), x, y));
        }
        if self.lifted_from.is_none() {
            self.lifted_from = record.lifted_from.map(shift);
        }
        (map(&record.result), record.method, record.thrown.iter().map(map).collect())
    }
}
