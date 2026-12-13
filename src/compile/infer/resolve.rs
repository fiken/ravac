//! Resolution of inference variables (JLS 18.4).

use super::*;

impl<'c, 'l> Solver<'c, 'l, '_> {
    pub(super) fn depends(&self, a: usize) -> Vec<usize> {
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
    pub(super) fn cycle(&self, a: usize, remaining: &[usize]) -> Vec<usize> {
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
    pub(super) fn proper_lowers(&self) -> Vec<Option<Type>> {
        let mut values = vec![None; self.vars.len()];
        for (i, v) in self.vars.iter().enumerate() {
            if v.capture.is_none() && v.eq.iter().chain(&v.lower).any(proper) {
                values[i] = self.candidate(i, &values);
            }
        }
        values
    }

    pub(super) fn cyclic_capture_mismatch(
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
            let fresh = std::rc::Rc::make_mut(&mut capture);
            fresh.upper = upper;
            fresh.wildcard = wildcard;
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

    pub(super) fn cyclic(&self, variable: usize) -> bool {
        self.depends_on(variable, variable)
    }

    pub(super) fn depends_on(&self, variable: usize, target: usize) -> bool {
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
    pub(super) fn determined(&self) -> Vec<bool> {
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

    pub(super) fn candidate(&self, a: usize, values: &[Option<Type>]) -> Option<Type> {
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
            let captured = Type::Capture(std::rc::Rc::new(CapturedType {
                pass: c.pass,
                upper: upper.clone(),
                wildcard,
                owner: c.owner.clone(),
                site: c.site,
                index: c.index,
                link: c.link.clone(),
            }));
            if !self.infer_captures || self.dependent_declarations() {
                return Some(captured);
            }
            // javac retries a failed capture instantiation at its upper bound (Infer.instantiateAsUninferredVars).
            let rejects = |bounds: &Bounds, lower| {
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
            let depends = |ts: &Bounds| ts.iter().any(|t| ivar(t) == Some(a));
            let projected = self.vars.iter().enumerate().any(|(i, v)| {
                let equal = depends(&v.eq);
                if equal && v.upper.iter().take(v.declared_upper_count).any(|u| !proper(u)) {
                    let mut declared = Solver::new(self.classes);
                    declared.vars = self
                        .vars
                        .iter()
                        .map(|var| {
                            Var {
                                upper: var.upper
                                    .iter().take(var.declared_upper_count)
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
                // javac's `lub` of different types orders the bounds of an intersection.
                && (!matches!(top, Type::Intersection(_))
                    || lower.iter().all(|o| self.assignable(top, o)))
            {
                return Some(top.clone());
            }
            // javac's `MethodResultInfo` gives a captured argument's upper bound as lower bound.
            let mut bounds = lower.iter().map(Type::capture_upper_bound);
            let first = bounds.next().unwrap();
            if bounds.all(|t| t == first) {
                return Some(first);
            }
            return types::common_reference_type(self.classes, &lower);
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
            return Some(Type::Variable(var.name.clone().into(), upper));
        }
        types::glb(self.classes, upper).non_error()
    }

    /// Resolves every inference variable, returning the instantiation of each.
    pub(super) fn solve(&mut self) -> Option<Vec<Type>> {
        self.solve_all(false)
    }

    pub(super) fn solve_all(&mut self, resolve_lower_dependencies: bool) -> Option<Vec<Type>> {
        if debug() {
            for (i, v) in self.vars.iter().enumerate() {
                let show =
                    |ts: &Bounds| ts.iter().map(Type::signature).collect::<Vec<_>>().join(" ");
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
    pub(super) fn solve_set(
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
                    // javac instantiates a throws variable equal to another one through it, and a
                    // dependency cycle before the variables that depend on it (JLS 18.4).
                    .or_else(|| {
                        let free = |&a: &usize| !self.vars[a].throws;
                        remaining
                            .iter()
                            .copied()
                            .filter(free)
                            .find(|&a| {
                                self.cycle(a, &remaining)
                                    .iter()
                                    .all(|&d| d == a || self.depends_on(d, a))
                            })
                            .or_else(|| remaining.iter().copied().find(free))
                    })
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
                    value = types::glb(self.classes, partial).non_error();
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
                        let (solver, saved) =
                            match self.clone().uninferred_cycle(&set, values.clone(), false) {
                                Ok(solved) => solved,
                                Err(_) => {
                                    // javac rolls the failed node back and instantiates it with
                                    // `instantiateAsUninferredVars` before it gives up.
                                    match self.clone().uninferred_cycle(&set, values, true) {
                                        Err(Uninferred::Eq(value, bound)) => {
                                            self.uninferred_failure =
                                                Some(Box::new((value, bound)));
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
                let me = || inference(r);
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
                .filter(|t| proper(t) && !is_object(t))
                .collect();
            uppers.iter().any(|t| *t != uppers[0])
                && uppers
                    .iter()
                    .all(|t| matches!(t, Type::Object(_) | Type::Parameterized(..)))
                && types::glb(self.classes, uppers).non_error().is_none()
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
                types::glb(self.classes, upper)
                    .non_error()
                    .ok_or(Uninferred::Other)?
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
                self.fresh_prefix = Some(super::fresh_prefix(""));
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
    pub(super) fn fresh_variables(&self, set: &[usize]) -> Option<Vec<(usize, Type)>> {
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
            let erased = types::glb(
                self.classes,
                self.vars[a].upper.iter().map(Type::erased).collect(),
            )
            .non_error()
            .unwrap_or_else(object);
            inner[a] = Some(Type::Variable(
                name(a).into(),
                crate::syntax::VariableBound::recursive(erased.erased(), link.clone()),
            ));
            links.push(link);
        }
        // javac's `replaceTypeVarsInBounds` takes the merged node in reverse discovery order,
        // so later bounds see the earlier fresh variables complete.
        let mut fresh = set
            .iter()
            .zip(links)
            .rev()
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
                    types::glb(self.classes, upper).non_error().ok_or(Some(a))?
                };
                Ok((
                    a,
                    Type::Variable(
                        name(a).into(),
                        crate::syntax::VariableBound::complete(upper, Some(link)),
                    ),
                ))
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        fresh.reverse();
        Ok(fresh)
    }

    pub(super) fn apply(t: &Type, values: &[Type]) -> Type {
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
