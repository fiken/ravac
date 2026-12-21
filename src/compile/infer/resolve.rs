//! Resolution of inference variables (JLS 18.4).

use super::*;

// Most variables in a long chain depend on just one neighbour.
// A weak reference keeps the identity of this bound set without
// retaining its contents. SharedVar uses Rc::make_mut on every write.
struct SingleDependency {
    index: usize,
    original: std::rc::Weak<Var>,
}

impl SingleDependency {
    fn new(var: &SharedVar) -> Option<Self> {
        let mut bounds = var.eq.iter().chain(&var.upper).chain(&var.lower)
            .filter(|t| !matches!(t, Type::Object(_)));
        let index = ivar(bounds.next()?)?;
        bounds.next().is_none().then(|| Self {
            index,
            original: std::rc::Rc::downgrade(&var.0),
        })
    }

    fn still_pending(&self, var: &SharedVar, values: &[Option<Type>]) -> bool {
        values.get(self.index).is_none_or(Option::is_none)
            && std::rc::Rc::as_ptr(&var.0) == self.original.as_ptr()
    }
}

/// Appends what `v` reaches in javac's depth-first order.
fn discover(v: usize, edges: &[Vec<usize>], seen: &mut [bool], order: &mut Vec<usize>) {
    seen[v] = true;
    order.push(v);
    for &n in &edges[v] {
        if !seen[n] {
            discover(n, edges, seen, order);
        }
    }
}

fn mentions_any(t: &Type, variables: &[usize]) -> bool {
    let mut found = false;
    visit(t, &mut |i| found |= variables.contains(&i));
    found
}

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
        self.walk_cycle(a, remaining, |_, _| {})
    }

    fn walk_cycle(
        &self,
        a: usize,
        remaining: &[usize],
        mut edge: impl FnMut(usize, usize),
    ) -> Vec<usize> {
        let mut available = vec![false; self.vars.len()];
        for &i in remaining {
            available[i] = true;
        }
        available[a] = false;
        let mut set = vec![a];
        let mut i = 0;
        while let Some(&b) = set.get(i) {
            let var = &self.vars[b];
            for t in var.eq.iter().chain(&var.upper).chain(&var.lower) {
                visit(t, &mut |d| {
                    if d < available.len() && std::mem::take(&mut available[d]) {
                        edge(b, d);
                        set.push(d);
                    }
                });
            }
            i += 1;
        }
        set
    }

    // In gather(factory(), integerArray), the factory may return A[]
    // where A depends on a recursive result X. Resolve that cycle before
    // the concrete sibling fixes the enclosing variable to Integer[].
    fn array_component_cycle(&self, a: usize, remaining: &[usize]) -> Option<usize> {
        let var = &self.vars[a];
        if !var.lower.iter().all(|t| matches!(t, Type::Array(..)) || ivar(t).is_some()) || !var.upper.iter().all(is_object) {
            return None;
        }
        var.lower.iter().find_map(|bound| {
            let Type::Array(t, _) = bound else { return None };
            let i = ivar(t)?;
            if i == a || !remaining.contains(&i) {
                return None;
            }
            let component = &self.vars[i];
            if component.lower.len() != 1 || !component.upper.iter().all(is_object) {
                return None;
            }
            let recursive = ivar(&component.lower[0])?;
            let result = self.vars.get(recursive)?;
            if !result.recursive_upper(recursive) {
                return None;
            }
            // A lower bound inherited through V extends T still belongs
            // to V. If it is the sole input of V, solve the closed array
            // component cycle before joining it with the sibling of T.
            if let Some(child) = remaining.iter().copied().find(|&v| self.declared_parent(v) == Some(a)
                && self.vars[v].lower.contains(bound))
            {
                let v = &self.vars[child];
                // A forwarding variable such as the result of id(array(...))
                // can appear alongside the same incorporated array bound.
                let forwarded = |t: &Type| ivar(t).is_some_and(|f| {
                    let input = &self.vars[f];
                    input.eq.is_empty() && input.lower.len() == 1 && input.lower.contains(bound)
                        && input.upper.iter().take(input.declared_upper_count).all(is_object)
                });
                return (v.lower.iter().all(|t| t == bound || forwarded(t))
                    && var.lower.iter().all(|t| matches!(t, Type::Array(..)) || forwarded(t))
                    && v.eq.is_empty() && v.declared_upper_count == 1
                    && self.closed_cycle(i, remaining)).then_some(i);
            }
            if var.lower.iter().any(|t| ivar(t).is_some()) { return None; }
            let fits = var.lower.iter().any(|t| {
                matches!(t, Type::Array(c, _) if proper(c)
                    && result.upper.iter().filter(|u| proper(u)).all(|u| self.assignable(c, u)))
            });
            (fits && self.closed_cycle(i, remaining)).then_some(i)
        })
    }

    /// Every unresolved dependency of a must also reach a. Paths back
    /// may pass through resolved variables, so reverse the full graph once.
    fn closed_cycle(&self, a: usize, remaining: &[usize]) -> bool {
        // A dense bound set often has a direct path back from every remaining variable.
        let direct = |d: usize, target: &Type| {
            let v = &self.vars[d];
            v.upper.contains(target) || v.lower.contains(target) || v.eq.contains(target)
        };
        let me = inference(a);
        if remaining.iter().all(|&d| d == a || direct(d, &me)) {
            return true;
        }
        // In a chain of plain bounds each edge has a reverse. Test the
        // discovery edges first: they alone give every variable a path back.
        let mut reciprocal = true;
        let cycle = self.walk_cycle(a, remaining, |from, to| {
            reciprocal = reciprocal && direct(to, &inference(from));
        });
        if reciprocal {
            return true;
        }
        if cycle.len() <= 3 {
            return cycle[1..].iter().all(|&d| self.depends_on(d, a));
        }
        let mut reverse = vec![vec![]; self.vars.len()];
        for (i, var) in self.vars.iter().enumerate() {
            for t in var.eq.iter().chain(&var.upper).chain(&var.lower) {
                visit(t, &mut |j| {
                    if let Some(edges) = reverse.get_mut(j) {
                        edges.push(i);
                    }
                });
            }
        }
        let mut seen = vec![false; self.vars.len()];
        let mut pending = vec![a];
        while let Some(i) = pending.pop() {
            if !std::mem::replace(&mut seen[i], true) {
                pending.extend_from_slice(&reverse[i]);
            }
        }
        cycle.iter().all(|&d| seen[d])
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
    /// Without `upper`, only equality and lower bounds count.
    pub(super) fn determined(&self, upper: bool) -> Vec<bool> {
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
                        || upper && v.upper.iter().any(|u| !is_object(u) && known(u)))
                {
                    determined[i] = true;
                    changed = true;
                }
            }
        }
        determined
    }

    fn captured(&self, c: &CapturedType, values: &[Option<Type>]) -> Option<Type> {
        let upper = substitute(&c.upper, values);
        let wildcard = substitute(&c.wildcard, values);
        (proper(&upper) && proper(&wildcard)).then(|| {
            Type::Capture(std::rc::Rc::new(CapturedType {
                pass: c.pass,
                upper,
                wildcard,
                owner: c.owner.clone(),
                site: c.site,
                index: c.index,
                link: c.link.clone(),
            }))
        })
    }

    /// Whether `t` captures `? super S` for another capture `S`. javac's `cvarLowerBound` looks
    /// through both, so `S` is not below `t` unless it is below its own lower bound.
    fn above_nested_capture(&self, t: &Type) -> bool {
        let Type::Capture(c) = t else { return false };
        let Type::Super(source) = &c.wildcard else { return false };
        let mut lower = &**source;
        while let Type::Capture(c) = lower {
            let Type::Super(next) = &c.wildcard else { return true };
            lower = next;
        }
        lower != &**source && !self.assignable(source, lower)
    }

    pub(super) fn projects_capture(&self, c: &CapturedType, values: &[Option<Type>]) -> bool {
        !proper(&c.wildcard) && self.captured(c, values).is_some_and(|t| self.above_nested_capture(&t))
    }

    /// The captured result of a nested invocation, with each such capture at its upper bound.
    pub(super) fn project_nested_captures(&self, mut captured: Type) -> Type {
        if let Type::Parameterized(_, args) = &mut captured {
            for arg in args {
                if self.above_nested_capture(arg) {
                    *arg = arg.capture_upper_bound();
                }
            }
        }
        captured
    }

    pub(super) fn candidate(&self, a: usize, values: &[Option<Type>]) -> Option<Type> {
        let var = &self.vars[a];
        if let Some(e) = var.eq.iter().find(|t| proper(t)) {
            return Some(e.clone());
        }
        if let Some(c) = &var.capture {
            let captured = self.captured(c, values)?;
            if !proper(&c.wildcard) && self.above_nested_capture(&captured) {
                return Some(substitute(&c.upper, values));
            }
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
            return Some(if projected || self.nested_conflict(a, &captured, values) {
                substitute(&c.upper, values)
            } else {
                captured
            });
        }
        let lower: Vec<_> = var.lower.iter().filter(|t| proper(t)).cloned().collect();
        if !lower.is_empty() {
            // javac's `erasedSupertypes` ignores the lower bound of a capture, so a class has none
            // among its supertypes.
            let below = |o: &Type, t: &Type| types::lub_subtype(self.classes, o, t)
                && (!matches!(t, Type::Capture(_)) || o.type_variable());
            let top = lower.iter().find(|t| lower.iter().all(|o| below(o, t)));
            if lower.len() > 1 && lower.iter().any(Type::mentions_member) {
                return self.enclosed_lub(a, &lower, top);
            }
            if let Some(top) = top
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
            let newest_first: Vec<_> = lower.into_iter().rev().collect();
            return types::common_reference_type(self.classes, &newest_first);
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
        self.upper_glb(upper)
    }

    /// The `glb` of upper bounds from the oldest on. javac starts with the newest, whose supertypes
    /// hide another parameterization of the same class.
    fn upper_glb(&self, mut upper: Vec<Type>) -> Option<Type> {
        if self.recorded.is_some() {
            upper.reverse();
        }
        types::glb(self.classes, upper).non_error()
    }

    /// Whether `value` for `a` breaks a bound that mentions `a` in a type argument.
    fn nested_conflict(&self, a: usize, value: &Type, values: &[Option<Type>]) -> bool {
        let mut values = values.to_vec();
        values[a] = Some(value.clone());
        let mentions = |t: &Type| {
            let mut found = false;
            visit(t, &mut |i| found |= i == a);
            found && ivar(t).is_none()
        };
        self.vars.iter().any(|v| {
            let conflict = |below: &Bounds, above: &Bounds| below.iter().any(|l| above.iter().any(|u| {
                if !mentions(l) && !mentions(u) {
                    return false;
                }
                let (l, u) = (substitute(l, &values), substitute(u, &values));
                if proper(&l) && proper(&u) {
                    return !self.assignable(&l, &u);
                }
                // Another argument still mentions a variable.
                u.class_name().and_then(|n| self.supertype(&l, &n)).is_some_and(|l| {
                    l.direct_arguments().iter().zip(u.direct_arguments()).any(|(l, u)| {
                        l != u && (l == value || u == value) && !wildcard(l) && !wildcard(u) && proper(l) && proper(u)
                    })
                })
            }));
            conflict(&v.lower, &v.upper) || conflict(&v.lower, &v.eq) || conflict(&v.eq, &v.upper)
        })
    }

    /// The `lub` of types with inner classes. It takes the enclosing type of the newest bound, and
    /// need not be a supertype of the others.
    fn enclosed_lub(&self, a: usize, lower: &[Type], top: Option<&Type>) -> Option<Type> {
        let var = &self.vars[a];
        let position = |t: &Type| {
            let i = var.positions.iter().position(|(b, _)| b == t)?;
            Some((var.positions[i].1, i))
        };
        let mut newest: Vec<Type> = lower.to_vec();
        newest.sort_by_cached_key(position);
        newest.reverse();
        let lub = types::common_reference_type(self.classes, &newest);
        let takes = |lub: &Type, t: &Type| types::lub_subtype(self.classes, t, lub)
            || types::unchecked_conversion(self.classes, t, lub).unwrap_or(false);
        let accepts = |lub: &Type| lower.iter().all(|t| takes(lub, t));
        // javac rejects the call if the `lub` does not take the bounds of a nested call, so an
        // accepted one has the enclosing type that does.
        let rebuilt = |t: &Type| position(t).is_some_and(|(p, _)| (REBUILT..STUCK).contains(&p));
        let propagated = var.lower.iter().any(|t| {
            !rebuilt(t) && self.nested_results.contains(t)
                || ivar(t).is_some_and(|i| self.vars[i].eq.iter().chain(&self.vars[i].lower).any(proper))
        });
        let taken = lub.as_ref().is_some_and(accepts);
        // If a nested call gave no bounds, javac instantiates the variables from the upper bounds.
        // It can not do so for a variable that is equal to another one.
        let mut open = var.lower.iter().filter_map(ivar).filter(|&i| self.declared_parent(i) != Some(a)).peekable();
        if !taken && !propagated && open.peek().is_some() && open.all(|i| self.vars[i].eq.is_empty())
            && var.upper.iter().all(proper)
        {
            return types::glb(self.classes, var.upper.to_vec()).non_error();
        }
        if !taken && !propagated && lower.iter().any(rebuilt) && var.upper.iter().all(proper) {
            return types::glb(self.classes, var.upper.to_vec()).non_error();
        }
        if taken || !propagated && lower.iter().all(|t| position(t).is_some()) {
            return lub;
        }
        // The node of a nested result variable fails with javac's `lub`.
        if lower.iter().any(|t| self.nested_variables.contains(t)) && lower.iter().all(|t| position(t).is_some()) {
            return lub;
        }
        if let Some(top) = top {
            return Some(top.clone());
        }
        let first = newest.iter().position(|t| newest.iter().all(|other| {
            types::common_reference_type(self.classes, &[t.clone(), other.clone()])
                .is_some_and(|pair| takes(&pair, other))
        }));
        if let Some(first) = first {
            newest.rotate_left(first);
            return types::common_reference_type(self.classes, &newest);
        }
        lub
    }

    /// After resolving callback inputs, many variables can already be
    /// fixed to classes. If the rest can only resolve to Object, verify
    /// all bounds directly instead of replaying those instantiations.
    pub(super) fn fixed_solution(&self) -> Option<Vec<Type>> {
        if self.vars.len() < 8 || self.vars[0].eq.is_empty() || self.incomplete_bounds.is_some() {
            return None;
        }
        let values = self.vars.iter().map(|v| {
            if v.capture.is_some() || v.throws || v.eq.len() > 1 {
                return None;
            }
            match v.eq.first() {
                Some(t @ Type::Object(_)) => Some(t.clone()),
                None => Some(object()),
                _ => None,
            }
        }).collect::<Option<Vec<_>>>()?;
        // A class may be a lower bound of a variable fixed to Object.
        // For an open variable a narrower lower bound can determine its
        // instantiation instead, so require Object on both sides.
        for (v, ty) in self.vars.iter().zip(&values) {
            for t in &v.upper {
                let upper = match ivar(t) {
                    Some(i) => values.get(i)?,
                    None => t,
                };
                if upper != ty && !is_object(upper) {
                    return None;
                }
            }
            for t in &v.lower {
                let lower = match ivar(t) {
                    Some(i) => values.get(i)?,
                    None => t,
                };
                if lower != ty
                    && (v.eq.is_empty() || !is_object(ty) || !matches!(lower, Type::Object(_)))
                {
                    return None;
                }
            }
        }
        Some(values)
    }

    /// When only the result is needed, a common concrete lower bound
    /// determines every variable if the remaining constraints can only
    /// relate those variables to each other, that type or Object.
    pub(super) fn common_lower(&self) -> Option<&Type> {
        self.shared_lower(false)
    }

    fn shared_lower(&self, allow_fixed: bool) -> Option<&Type> {
        let variable = |b: &Type| ivar(b).is_some_and(|i| i < self.vars.len());
        if self.vars.len() > 1
            && let Some(t) = self.vars[0].lower.iter().find(|t| ivar(t).is_none())
            && match t {
                Type::Object(_) => true,
                // Field<Integer> is as fixed as Integer. Keep wildcard,
                // capture and inference arguments on the general path.
                Type::Parameterized(_, args) => args.iter().all(|a| matches!(a, Type::Object(_))),
                _ => false,
            }
            && self.vars.iter().all(|v| {
                v.capture.is_none() && v.lower.contains(t)
                    && (v.eq.is_empty() || allow_fixed && v.eq.iter().all(|b| b == t))
                    && v.lower.iter().all(|b| b == t || variable(b))
                    && v.upper.iter().all(|b| b == t || is_object(b) || variable(b))
            })
        {
            return Some(t);
        }
        None
    }

    // Two wildcarded parameterizations need not produce an equality
    // constraint during incorporation. Their inferred instantiation can
    // still violate the other upper bound at the end of applicability.
    pub(super) fn wildcard_upper_conflict(&self) -> Option<(usize, &Type, &Type)> {
        self.vars.iter().enumerate().find_map(|(i, v)| {
            if v.upper.len() != 2 || v.declared_upper_count != 1 || !v.eq.is_empty()
                || !matches!(v.upper[0], Type::Parameterized(..))
            {
                return None;
            }
            self.wildcard_upper_pair(i, v).map(|(a, b)| (i, a, b))
        })
    }

    // javac substitutes the wildcard through all inherited declarations.
    // Prefer the last interface path, including over a redundant direct
    // edge to the same parent. Visit each declaration at most once.
    fn wildcard_owner<'a>(&'a self, source: &'a str, parent: &str) -> Option<&'a str> {
        let mut pending = vec![(source, false)];
        let mut visited = HashSet::default();
        while let Some((name, direct)) = pending.pop() {
            if direct { return Some(name); }
            if name == "java/lang/Object" || !visited.insert(name) { continue; }
            let class = self.classes.get(name).ok()?;
            if let Some(base) = class.parent.as_deref().filter(|b| *b != parent) {
                pending.push((base, false));
            }
            if class.parent.as_deref() == Some(parent) || class.interfaces.iter().any(|n| n == parent) {
                pending.push((name, true));
            }
            pending.extend(class.interfaces.iter().filter(|n| *n != parent).map(|n| (n.as_str(), false)));
        }
        None
    }

    pub(super) fn capture_source<'t>(&self, upper: &'t Type, parent: &str) -> Option<std::borrow::Cow<'t, Type>> {
        use std::borrow::Cow;
        let Type::Parameterized(name, args) = upper else { return None; };
        if !wildcarded(upper) || name == parent { return Some(Cow::Borrowed(upper)); }
        let last = self.wildcard_owner(name, parent)?;
        if last == name.as_str() { return Some(Cow::Borrowed(upper)); }
        let template = Type::Parameterized(name.clone(), (0..args.len()).map(inference).collect());
        Some(Cow::Owned(Self::apply(&self.supertype(&template, last)?, args)))
    }

    // A nested ? keeps its implicit upper bound in an invariant
    // argument. For ? super X only use that bound in a subtype check.
    fn align_nested_wildcards(&self, actual: &mut Type, projected: &Type, expected: &Type, subtype: bool) {
        match (actual, projected, expected) {
            (a @ (Type::Wildcard | Type::Super(_)), Type::Extends(bound), Type::Extends(target))
                if (subtype || matches!(a, Type::Wildcard))
                    && types::cast_assignable(self.classes, bound, target).unwrap_or(false) =>
            {
                *a = expected.clone();
            }
            (Type::Extends(a), Type::Extends(b), Type::Extends(c))
            | (Type::Super(a), Type::Super(b), Type::Super(c)) => {
                self.align_nested_wildcards(a, b, c, false);
            }
            (Type::Parameterized(a, xs), Type::Parameterized(b, ys), target) if a == b => {
                let ty = match target {
                    Type::Super(t) | Type::Extends(t) => t.as_ref(),
                    _ => target,
                };
                if let Type::Parameterized(c, zs) = ty && b == c {
                    for ((x, y), z) in xs.iter_mut().zip(ys).zip(zs) {
                        self.align_nested_wildcards(x, y, z, matches!(target, Type::Extends(_)));
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn capture_projection(&self, upper: &Type, declared: &Type) -> Option<Type> {
        let (Type::Parameterized(name, args), Type::Parameterized(parent, _)) = (upper, declared)
            else { return None; };
        if name == parent || !args.contains(&Type::Wildcard) { return self.supertype(upper, parent); }
        let upper = Type::Parameterized(name.clone(), args.iter().map(|t| {
            if matches!(t, Type::Super(_)) { Type::Wildcard } else { t.clone() }
        }).collect());
        let projected = self.supertype(&upper, parent)?;
        let template = Type::Parameterized(name.clone(), (0..args.len()).map(inference).collect());
        let mut preserved = Self::apply(&self.supertype(&template, parent)?, args);
        if let Type::Parameterized(_, actual) = &mut preserved {
            for ((a, b), c) in actual.iter_mut().zip(projected.direct_arguments()).zip(declared.direct_arguments()) {
                self.align_nested_wildcards(a, b, c, true);
            }
        }
        Some(preserved)
    }

    pub(super) fn reverse_capture_conflict(&self, declared: &Type, upper: &Type) -> bool {
        let (Type::Parameterized(child, _), Type::Parameterized(parent, args)) = (declared, upper)
            else { return false; };
        if child == parent || !self.classes.is_subtype(child, parent).unwrap_or(false) { return false; }
        let Some(source) = self.capture_source(declared, parent) else { return false; };
        let Type::Parameterized(name, actual) = source.as_ref() else { return false; };
        let template = Type::Parameterized(name.clone(), (0..actual.len()).map(inference).collect());
        let Some(mut projected) = self.supertype(&template, parent) else { return false; };
        self.align_capture_template(&mut projected, upper, name, actual);
        let projected = Self::apply(&projected, actual);
        projected.direct_arguments().iter().zip(args)
            .any(|(a, b)| !wildcard(a) && !wildcard(b) && !types::same_argument(self.classes, a, b).unwrap_or(true))
    }

    // Preserve the source formal's bound while substituting through
    // another declaration. List<X> and List<? extends X> treat a
    // wildcard X differently, even when both have the same upper bound.
    fn align_capture_template(&self, ty: &mut Type, target: &Type, owner: &str, args: &[Type]) {
        let formal_bound = |i: usize| {
            let class = self.classes.get(owner).ok()?;
            let instance = types::instance_type(self.classes, class).ok()?;
            Some((*instance.direct_arguments().get(i)?.variable_bound()?.resolved()).clone())
        };
        let upper = |i| formal_bound(i).unwrap_or_else(object);
        let nested = |a: &mut Type, b| self.align_capture_template(a, b, owner, args);
        match ty {
            Type::Parameterized(_, xs) => {
                for (x, y) in xs.iter_mut().zip(target.direct_arguments()) { nested(x, y); }
            }
            Type::Array(x, _) => {
                if let Type::Array(y, _) = target { nested(x, y); }
            }
            Type::Extends(x) => {
                if let Some(i) = ivar(x) && let Some(arg) = args.get(i) {
                    **x = match arg {
                        Type::Wildcard | Type::Super(_) => upper(i),
                        Type::Extends(b) => (**b).clone(),
                        b => b.clone(),
                    };
                } else if let Type::Extends(y) = target { nested(x, y); }
            }
            Type::Super(x) => {
                if let Some(i) = ivar(x) && let Some(arg) = args.get(i) {
                    *ty = match arg {
                        Type::Wildcard | Type::Extends(_) => Type::Wildcard,
                        Type::Super(_) => arg.clone(),
                        _ => Type::Super(arg.clone().into()),
                    };
                } else if let Type::Super(y) = target { nested(x, y); }
            }
            Type::Inference(index) => {
                let i = *index as usize;
                match (args.get(i), target) {
                    (Some(Type::Wildcard), Type::Extends(y))
                        if types::cast_assignable(self.classes, &upper(i), y).unwrap_or(false) =>
                    {
                        *ty = target.clone();
                    }
                    (Some(Type::Super(x)), y) if types::same_type(x, y) && types::same_type(x, &upper(i)) => {
                        *ty = y.clone();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn wildcard_upper_pair<'v>(&self, i: usize, v: &'v Var) -> Option<(&'v Type, &'v Type)> {
        // A declared child X extends T is not itself a concrete
        // argument of T. Wait for any actual arguments of X.
        if !v.lower.iter().all(|t| ivar(t).is_some_and(|j| {
            j < self.vars.len() && self.declared_parent(j) == Some(i)
                && self.vars[j].declared_upper_count == 1
                && self.vars[j].lower.is_empty() && self.vars[j].eq.is_empty()
        })) || !v.upper.iter().all(proper) {
            return None;
        }
        let (declared, inferred) = (&v.upper[0], &v.upper[1]);
        let Type::Parameterized(parent, _) = declared else { return None; };
        let upper = match inferred {
            Type::Capture(c) if matches!(c.wildcard, Type::Wildcard | Type::Extends(_)) => &c.upper,
            Type::Parameterized(..) if self.vars.len() == 1 && v.upper.iter().any(wildcarded) => inferred,
            _ => return None,
        };
        let Type::Parameterized(name, _) = upper else { return None; };
        if !self.classes.is_subtype(name, parent).ok()? {
            // A captured superinterface can also constrain the declared
            // subtype. Only invariant arguments force equality here.
            if matches!(inferred, Type::Capture(_))
                && self.reverse_capture_conflict(declared, upper)
            {
                return Some((inferred, declared));
            }
            return None;
        }
        if matches!(inferred, Type::Capture(_)) {
            let source = self.capture_source(upper, parent)?;
            let upper = source.as_ref();
            if types::cast_assignable(self.classes, upper, declared).ok()?
                || types::same_type(&self.supertype(upper, parent)?, declared)
            {
                return None;
            }
            if upper.direct_arguments().contains(&Type::Wildcard)
                && types::cast_assignable(self.classes, &self.capture_projection(upper, declared)?, declared).ok()?
            {
                return None;
            }
            if upper.direct_arguments().iter().any(|a| matches!(a, Type::Wildcard | Type::Super(_))) {
                // Preserve explicit extends bounds. Only the other
                // wildcards need the upper bound of their formal.
                let mut captured = types::capture_at(self.classes, upper.clone(), CaptureSite::of(upper));
                if let Type::Parameterized(_, args) = &mut captured {
                    for (arg, original) in args.iter_mut().zip(upper.direct_arguments()) {
                        if matches!(original, Type::Extends(_)) {
                            *arg = original.clone();
                        }
                    }
                }
                if types::cast_assignable(self.classes, &captured, declared).ok()? { return None; }
            }
        } else if self.assignable(upper, declared) || self.assignable(declared, upper) {
            return None;
        }
        Some((inferred, declared))
    }

    /// For nested factories such as List.of(List.of(s)), each variable
    /// can have just one lower bound and Object as its only upper bound.
    /// Require references to later variables in strictly increasing order
    /// so substitution cannot duplicate a subtree or encounter a cycle.
    pub(super) fn nested_lower_chain(&self, fixed: bool) -> bool {
        let n = self.vars.len();
        if n < 8 || self.incomplete_bounds.is_some() { return false; }
        let mut last = 0;
        for (i, v) in self.vars.iter().enumerate() {
            if v.throws || v.capture.is_some() || v.eq.len() != usize::from(fixed)
                || v.lower.len() != 1 || v.upper.len() != 1 || !is_object(&v.upper[0])
            {
                return false;
            }
            match &v.lower[0] {
                Type::Object(_) => {}
                Type::Parameterized(_, args) => {
                    for arg in args {
                        if matches!(arg, Type::Object(_)) { continue; }
                        let Some(j) = ivar(arg) else { return false };
                        if j <= i || j <= last || j >= n { return false; }
                        last = j;
                    }
                }
                _ => return false,
            }
        }
        last != 0
    }

    pub(super) fn nested_lower_solution(&self) -> Option<Vec<Type>> {
        if !self.nested_lower_chain(false) && !self.nested_lower_chain(true) { return None; }
        let mut values = vec![None; self.vars.len()];
        for i in (0..values.len()).rev() {
            let v = &self.vars[i];
            let ty = substitute(&v.lower[0], &values);
            if v.eq.first().is_some_and(|t| t != &ty) { return None; }
            values[i] = Some(ty);
        }
        values.into_iter().collect()
    }

    pub(super) fn solution(&mut self) -> Option<Vec<Type>> {
        let variable = |b: &Type| ivar(b).is_some_and(|i| i < self.vars.len());
        if let Some(values) = self.nested_lower_solution() { return Some(values); }
        if let Some(t) = self.common_lower() {
            return Some(vec![t.clone(); self.vars.len()]);
        }
        // With only variable dependencies and Object as the sole proper
        // upper bound of each variable, every instantiation is Object.
        if self.vars.len() > 1
            && self.vars.iter().all(|v| {
                !v.throws && v.capture.is_none() && v.eq.is_empty()
                    && v.lower.iter().all(variable)
                    && v.upper.iter().any(is_object)
                    && v.upper.iter().all(|b| is_object(b) || variable(b))
            })
        {
            return Some(vec![object(); self.vars.len()]);
        }
        // In a chain Tn <: ... <: T0 without a proper lower bound,
        // resolution starts at T0. Each outer variable sees only Object;
        // the innermost one retains its declared class bound.
        let n = self.vars.len();
        if n > 1
            && let Some(t @ Type::Object(_)) = self.vars[n - 1].upper.first()
            && self.vars.iter().enumerate().all(|(i, v)| {
                !v.throws && v.capture.is_none() && v.eq.is_empty()
                    && (i + 1 == n || v.lower.contains(&inference(i + 1)))
                    && (i == 0 || v.upper.contains(&inference(i - 1)))
                    && v.lower.iter().all(|b| ivar(b).is_some_and(|j| i < j && j < n))
                    && (i + 1 == n || v.upper.iter().any(is_object))
                    && v.upper.iter().all(|b| is_object(b) || ivar(b).is_some_and(|j| j < i)
                        || i + 1 == n && b == t)
            })
        {
            let mut values = vec![object(); n - 1];
            values.push(t.clone());
            return Some(values);
        }
        self.fixed_solution().or_else(|| self.solve())
    }

    /// Resolves every inference variable, returning the instantiation of each.
    pub(super) fn solve(&mut self) -> Option<Vec<Type>> {
        self.solve_all(false)
    }

    pub(super) fn solve_all(&mut self, resolve_lower_dependencies: bool) -> Option<Vec<Type>> {
        self.solve_with_lower(resolve_lower_dependencies, None)
    }

    pub(super) fn solve_with_lower(
        &mut self,
        resolve_lower_dependencies: bool,
        lower: Option<&mut Option<LowerConflict>>,
    ) -> Option<Vec<Type>> {
        self.solve_with_trace(resolve_lower_dependencies, lower.map(ResolutionTrace::Lower))
    }

    // Retain a conflict on a lifted array bound when diagnosing a fixed
    // invocation. The arguments themselves still get their recovery types.
    pub(super) fn solve_for_target(
        &mut self,
        expanded: bool,
        target: &Type,
        pending: &mut bool,
    ) -> Option<Vec<Type>> {
        if let Some(values) = self.nested_lower_solution() { return Some(values); }
        if let Some(t) = self.common_lower() {
            return Some(vec![t.clone(); self.vars.len()]);
        }
        let array = !expanded && target.direct_arguments().iter().any(|t| {
            matches!(t, Type::Extends(upper) if matches!(&**upper, Type::Array(..)))
        });
        self.solve_with_trace(false, array.then_some(ResolutionTrace::PendingArray(pending)))
    }

    // With a target Box<? super Integer>, each lower(x) returning Box<? super T>
    // can infer a T above both x and Integer. Resolve this before the lub of
    // distinct captures loses the lower bound. Leave fixed and deferred inputs
    // to their ordinary checks.
    fn widen_lower_captures(&mut self) -> Outcome {
        for i in 0..self.vars.len() {
            let var = &self.vars[i];
            if var.lower.len() < 2 || !var.eq.is_empty() {
                continue;
            }
            let Some((target, bound)) = var.upper.iter().find_map(|t| match t.direct_arguments() {
                [Type::Super(b)] if proper(t) => Some((t, b.as_ref())),
                _ => None,
            }) else { continue };
            let mut inputs = Vec::new();
            let compatible = var.lower.iter().filter(|t| ivar(t).is_none()).all(|lower| {
                let [arg] = lower.direct_arguments() else { return false };
                let Some(capture) = ivar(arg).and_then(|j| self.vars[j].capture.as_ref()) else {
                    return false;
                };
                let Type::Super(t) = &capture.wildcard else { return false };
                let Some(j) = ivar(t) else { return false };
                let source = &self.vars[j];
                inputs.push(j);
                lower.declared_name() == target.declared_name()
                    && source.eq.is_empty()
                    && source.upper.iter().all(is_object)
                    && source.lower.iter().any(|t| proper(t) && !self.assignable(bound, t))
            });
            if compatible && inputs.len() > 1 {
                let target = target.clone();
                let bound = bound.clone();
                for j in inputs {
                    self.add_lower(j, bound.clone())?;
                }
                self.add_lower(i, target)?;
            }
        }
        Ok(())
    }

    fn solve_with_trace(
        &mut self,
        resolve_lower_dependencies: bool,
        trace: Option<ResolutionTrace<'_>>,
    ) -> Option<Vec<Type>> {
        // Every variable has the same lower bound. A matching equality,
        // upper bound or link to an earlier fixed variable forces that
        // class as its only possible value, including in Stream.concat chains.
        if self.vars.len() >= 8 && self.incomplete_bounds.is_none()
            && let Some(t @ Type::Object(_)) = self.shared_lower(true).cloned()
            && self.vars.iter().enumerate().all(|(i, v)| {
                !v.throws && (!v.eq.is_empty() || v.upper.iter().any(|b| {
                    b == &t || ivar(b).is_some_and(|j| j < i)
                }))
            })
        {
            for i in 0..self.vars.len() {
                self.add_eq(i, t.clone()).ok()?;
            }
            return Some(vec![t; self.vars.len()]);
        }
        // Equalities propagated along a chain can leave every variable
        // fixed to the same class. Replaying the links could only add
        // equalities that are already present.
        if self.vars.len() >= 8 && self.incomplete_bounds.is_none()
            && let Some(t @ Type::Object(_)) = self.vars[0].eq.first()
            && self.vars.iter().all(|v| {
                !v.throws && v.capture.is_none() && v.lower.is_empty()
                    && v.upper.iter().all(is_object) && v.eq.first() == Some(t)
                    && v.eq.iter().skip(1).all(|b| ivar(b).is_some_and(|i| i < self.vars.len()))
            })
        {
            return Some(vec![t.clone(); self.vars.len()]);
        }
        if self.wildcard_upper_conflict().is_some() { return None; }
        if self.infer_captures && !self.had_deferred && self.deferred.is_empty() {
            self.widen_lower_captures().ok()?;
        }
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
        // Wait for the enclosing target before reifying the array.
        // A sibling's narrower array must not determine the runtime
        // component of an independent factory in a branch or lambda.
        for i in 1..self.vars.len() {
            let v = &self.vars[i];
            if v.factory_component && v.eq.is_empty() && v.upper.iter().all(proper)
                && let Some(bound) = types::glb(self.classes, v.upper.iter().cloned().collect()).non_error()
            {
                self.add_eq(i, bound).ok()?;
            }
        }
        let all = (0..self.vars.len()).collect();
        let values = self.solve_set_with_trace(all, resolve_lower_dependencies, trace)?;
        if self.vars.iter().any(|v| self.conflicting_wildcard_target(v, &values)) {
            return None;
        }
        values.into_iter()
            .map(|value| value.filter(|t| !self.conflicting_wildcard_intersection(t)))
            .collect()
    }

    // With no lower bound on C extends Collection<T>, resolution may
    // choose Collection<Integer> even for a Collection<? super String>
    // target. The glb can drop the target or retain just the raw type.
    // Check the substituted declaration against the original target.
    fn conflicting_wildcard_target(&self, var: &Var, values: &[Option<Type>]) -> bool {
        if var.declared_upper_count != 1 || var.upper.len() < 2 || !var.lower.is_empty() {
            return false;
        }
        let declared = &var.upper[0];
        let Type::Parameterized(name, _) = declared else { return false; };
        !proper(declared) && !wildcarded(declared) && var.upper.iter().skip(1).any(|target| {
            wildcarded(target) && proper(target)
                && matches!(target, Type::Parameterized(parent, _)
                    if self.classes.is_subtype(name, parent).unwrap_or(false))
                && !self.assignable(&substitute(declared, values), target)
        })
    }

    // Substitution can expose a conflict that wildcard_upper_conflict
    // could not see while T was open. For example, List<?> & Collection<T>
    // does not satisfy Collection<String> after T becomes String. Looking
    // at the Collection conjunct alone would accept the wrong overload.
    fn conflicting_wildcard_intersection(&self, value: &Type) -> bool {
        let upper = match value {
            Type::Variable(n, bound) if n.starts_with(crate::syntax::FRESH_VARIABLE) => &**bound,
            _ => value,
        };
        let Type::Intersection(bounds) = upper else { return false; };
        bounds.iter().filter(|t| wildcarded(t)).any(|child| {
            bounds.iter().any(|parent| {
                matches!((child, parent), (Type::Parameterized(a, _), Type::Parameterized(b, _))
                    if a != b && self.classes.is_subtype(a, b).unwrap_or(false))
                    // Recursive bounds still contain a fresh variable whose
                    // own intersection is being constructed.
                    && !parent.contains_variable(&|v| matches!(v, Type::Variable(n, _)
                        if n.starts_with(crate::syntax::FRESH_VARIABLE)))
                    && !self.assignable(child, parent) && !self.assignable(parent, child)
            })
        })
    }

    // Incorporation copies proper upper bounds along subtype constraints.
    // Only a bound absent from every parent imposes an independent constraint.
    fn independent_upper(&self, var: &Var, bound: &Type) -> bool {
        proper(bound) && !is_object(bound) && !var.upper.iter().filter_map(ivar).any(|i| {
            let parent = &self.vars[i];
            parent.upper.iter().take(parent.declared_upper_count)
                .any(|t| proper(t) && self.assignable(t, bound))
        })
    }

    /// If a sibling forces A to an incompatible class bound, javac rolls
    /// back the whole node. B extends A then becomes a fresh variable and
    /// a proper argument of B may no longer fit. Check the original node
    /// before resolving individual variables loses that dependency.
    pub(super) fn dependent_lower_conflict(&self, own: usize) -> Option<(usize, Type, Type)> {
        match self.dependent_conflict(own)? {
            Uninferred::Lower(i, actual, fresh) if i < own => Some((i, actual, fresh)),
            _ => None,
        }
    }

    pub(super) fn declared_conflict(
        &self,
        i: usize,
        t: &Type,
        values: &mut [Option<Type>],
        allow_unchecked: bool,
    ) -> bool {
        let var = &self.vars[i];
        let old = values[i].replace(t.clone());
        let mut conflict = false;
        for b in var.upper.iter().take(var.declared_upper_count) {
            let bound = substitute(b, values);
            if !proper(&bound) || self.assignable(t, &bound) {
                continue;
            }
            // An unchecked invocation need not satisfy each bound in a
            // recursive intersection, e.g. Comparable and X extends Number & Comparable<X>.
            if allow_unchecked && types::unchecked_conversion(self.classes, t, &bound).unwrap_or(false) {
                conflict = false;
                break;
            }
            conflict = true;
            if !allow_unchecked {
                break;
            }
        }
        values[i] = old;
        conflict
    }

    // With no argument constraints, X extends A<X>, Y extends X may
    // need fresh bounds together, even before checking the call target.
    // When Y is completed before X, the pending X and the inherited
    // class A<X> have no glb. An independent proper class bound on X
    // can break that cycle, so leave it to ordinary resolution.
    pub(super) fn declared_node_failure(&self) -> Option<(Self, usize)> {
        let own = self.vars.len();
        if own < 2 { return None; }
        let mut parents = (0..own).filter_map(|i| self.declared_parent(i)).filter(|&p| {
            let v = &self.vars[p];
            v.recursive_upper(p) && !v.upper.iter().any(|t| {
                proper(t) && !is_object(t) && t.declared_name().is_some_and(|n| {
                    self.classes.get(n).is_ok_and(|c| c.flags & crate::syntax::INTERFACE == 0)
                })
            })
        }).peekable();
        parents.peek()?;
        let mut trial = self.clone();
        trial.incorporate_declared(0..own)?;
        let all: Vec<_> = (0..own).collect();
        // A predecessor outside the merged node can determine which
        // of its variables javac visits first. Discover over the whole
        // signature, then keep only this node's variables.
        let mut rank = vec![0; own];
        for (index, i) in trial.node_order(&all).into_iter().enumerate() {
            rank[i] = index;
        }
        let mut checked = vec![false; own];
        for p in parents {
            if checked[p] { continue; }
            let mut node = trial.merged_node(p, &all);
            node.sort_unstable_by_key(|&i| rank[i]);
            for &i in &node { checked[i] = true; }
            if let Err(Uninferred::Upper(failed)) = trial.clone()
                .uninferred_cycle(&node, vec![None; own], true, CycleCheck::Declared)
            {
                let index = failed.0;
                trial.uninferred_bounds(failed);
                return Some((trial, index));
            }
        }
        None
    }

    pub(super) fn dependent_conflict(&self, own: usize) -> Option<Uninferred> {
        self.dependent_argument_conflict(own, None)
    }

    pub(super) fn dependent_argument_conflict(&self, own: usize, middle: Option<usize>) -> Option<Uninferred> {
        if own < 2 || self.vars.len() <= own
            || !(0..own).any(|i| {
                let child = &self.vars[i];
                child.lower.iter().any(proper)
                    && child.upper.iter().take(child.declared_upper_count).any(|u| ivar(u).is_some())
            })
        {
            return None;
        }
        let mut values = self.proper_lowers();
        let bad = self.upper_glb_violation(&values, true).or_else(|| {
            // For X <: A with X extends Comparable<X>, the proper bounds
            // alone need not conflict. Check the recursive bound with the
            // value imposed on A by the sibling before committing to it.
            (own..self.vars.len()).find(|&i| {
                let var = &self.vars[i];
                if !var.lower.is_empty() || !var.eq.is_empty() || !var.recursive_upper(i) {
                    return false;
                }
                // In pick(low(recursive()), array), low's result Y extends X
                // links X to the outer parameter without imposing an upper
                // bound on X itself. A proper lower or equality on X lets it resolve
                // independently, as does returning X instead of Y.
                let mut parents = var.upper.iter().filter_map(ivar);
                if let Some(p) = parents.next()
                    && p >= own && parents.next().is_none()
                    && self.vars[p].eq.is_empty() && self.vars[p].upper.iter().all(is_object)
                    && !self.vars[p].lower.iter().any(proper)
                    && self.vars[p].lower.iter().filter_map(ivar).any(|q| {
                        self.declared_parent(q).is_some() && self.vars[q].upper.contains(&inference(p))
                            && self.vars[q].upper.iter().filter_map(ivar)
                                .any(|j| j < own && values[j].is_some())
                    })
                {
                    return true;
                }
                var.upper.iter().filter_map(ivar).filter(|&p| p < own).any(|p| {
                    // For X <: V <: U <: T a concrete argument of U can fix X
                    // more precisely than the common supertype of T's inputs.
                    if middle.is_some_and(|i| p != i && var.upper.contains(&inference(i))) {
                        return false;
                    }
                    let Some(t) = values[p].clone() else { return false };
                    self.declared_conflict(i, &t, &mut values, false)
                })
            })
        })?;
        if bad < own || !self.vars[bad].lower.is_empty() {
            return None;
        }
        // A concrete argument preceding the supplier is checked against
        // its fresh declaration before the supplier's own bounds fail.
        if middle.is_some() {
            let node = (0..own).collect::<Vec<_>>();
            let empty = vec![None; self.vars.len()];
            return self.clone().uninferred_cycle(&node, empty, true, CycleCheck::BoundsOnly).err();
        }
        let all = (0..self.vars.len()).collect::<Vec<_>>();
        let mut node = self.merged_node(bad, &all);
        // The node is checked in reverse order. Report the outer
        // parameter before a lower bound lifted from its argument.
        node.sort_by_key(|i| *i < own);
        // For id(text()), check the fresh parameter's lower bound before
        // the stale upper bounds of the nested calls. If another argument
        // constrains an intermediate call, as in first(text(), 1), it can
        // determine the variable independently. Keep the full node check.
        let check = if node.iter().any(|&i| i >= own && self.vars[i].lower.iter().any(proper)) {
            CycleCheck::Merged
        } else {
            CycleCheck::BoundsOnly
        };
        let empty = vec![None; self.vars.len()];
        self.clone().uninferred_cycle(&node, empty, true, check).err()
    }

    /// javac resolves a node of mutually dependent variables as a whole. When a recursive bound
    /// rules out the instantiations, `instantiateAsUninferredVars` gives each variable the glb of
    /// its upper bounds, also one that the target fixed. Returns that variable's conflict.
    pub(super) fn fixed_node_conflict(&self) -> Option<(Type, Vec<Type>)> {
        let all: Vec<_> = (0..self.vars.len()).collect();
        all.iter().filter(|&&a| self.vars[a].recursive_upper(a)).find_map(|&a| {
            let node = self.merged_node(a, &all);
            let closed = node.iter().all(|&i| {
                let v = &self.vars[i];
                v.capture.is_none() && !v.throws && v.eq.iter().chain(&v.upper).chain(&v.lower).all(|t| {
                    let mut within = true;
                    visit(t, &mut |j| within &= node.contains(&j));
                    within
                })
            });
            // A raw type satisfies a recursive bound by unchecked conversion.
            let raw = node.iter().flat_map(|&i| self.vars[i].eq.iter().filter(|t| proper(t))).any(|t| {
                self.vars[a].upper.iter().filter(|u| !proper(u)).filter_map(Type::declared_name)
                    .any(|name| matches!(self.supertype(t, name), Some(Type::Object(_))))
            });
            if !closed || raw || !node.iter().any(|&i| self.vars[i].eq.iter().any(proper))
                || self.clone().solve_set(node.clone(), false).is_some()
            {
                return None;
            }
            match self.clone().uninferred_cycle(&node, vec![None; self.vars.len()], true, CycleCheck::Merged) {
                Err(Uninferred::Eq(value, bounds)) => Some((value, bounds)),
                _ => None,
            }
        })
    }

    // Without a proper lower bound there is no candidate to substitute
    // first. Check the unresolved node in its original discovery order.
    pub(super) fn merged_conflict(&self, result: usize) -> Option<Uninferred> {
        let node = self.merged_node(result, &(0..self.vars.len()).collect::<Vec<_>>());
        let empty = vec![None; self.vars.len()];
        self.clone().uninferred_cycle(&node, empty, true, CycleCheck::Merged).err()
    }

    // A defaulted F extends E must not fix E before its other lower bounds
    // have contributed. Require a single such exception, whose inputs are
    // themselves inference variables bounded by RuntimeException.
    fn defaulted_throws_parent(&self, index: usize) -> Option<usize> {
        let child = &self.vars[index];
        let parent = child.upper.iter().take(child.declared_upper_count).find_map(ivar)?;
        let var = &self.vars[parent];
        let mut thrown = var.lower.iter().filter_map(ivar).filter(|&i| self.vars[i].throws);
        if var.throws || thrown.next() != Some(index) || thrown.next().is_some() {
            return None;
        }
        // Incorporation also propagates the bound of a nested invocation:
        // in q(x()) the result of x may be constrained by Q extends RuntimeException.
        let unchecked = |arg: &Var| arg.upper.iter().take(arg.declared_upper_count).any(|u| {
            proper(u) && self.assignable(u, &Type::Object("java/lang/RuntimeException".into()))
        });
        for t in child.lower.iter() {
            let arg = &self.vars[ivar(t)?];
            if !unchecked(arg) && !arg.upper.iter().filter_map(ivar).any(|i| {
                child.lower.contains(&inference(i)) && unchecked(&self.vars[i])
            }) {
                return None;
            }
        }
        Some(parent)
    }

    // javac chooses the throws default and other upper bounds of an
    // unresolved cycle together. Solving a lower variable first can turn
    // its upper bound into a concrete exception argument. Check whether
    // any of the simultaneous choices would violate the throws default.
    fn conflicting_throws_cycle(
        &self,
        pick: usize,
        remaining: &[usize],
        values: &[Option<Type>],
    ) -> Option<ThrowsCycle> {
        let v = &self.vars[pick];
        if !v.lower.is_empty() {
            return None;
        }
        for i in v.upper.iter().filter_map(ivar).filter(|&i| self.vars[i].throws) {
            let var = &self.vars[i];
            let upper: Vec<_> = var.upper.iter().filter(|t| proper(t)).cloned().collect();
            let Some(runtime) = generics::runtime_exception_bound(self.classes, &upper) else {
                continue;
            };
            let conflict = var.lower.iter().filter_map(ivar).any(|j| {
                let lower = values[j].clone().or_else(|| self.candidate(j, values));
                lower.is_some_and(|t| !self.assignable(&t, &runtime))
            });
            if !conflict {
                continue;
            }
            let set = self.merged_node(pick, remaining);
            if !set.contains(&i) || set.iter().any(|&a| {
                let v = &self.vars[a];
                v.capture.is_some() || !v.eq.is_empty()
                    || v.lower.iter().any(|t| ivar(t).is_none())
                    || v.upper.iter().any(|t| !proper(t) && ivar(t).is_none())
            }) {
                return None;
            }
            let declared = |j: usize| {
                let v = &self.vars[j];
                v.upper.iter().take(v.declared_upper_count)
            };
            // If the exception has a declared dependency or another exception
            // shares this node, the default alone cannot determine the cycle.
            // Check only bounds inherited from declarations; an independent
            // target might yet fix the variable to a narrower exception type.
            let coupled = set.iter().any(|&j| {
                j != i && self.vars[j].throws || declared(j).any(|t| ivar(t).is_some())
            });
            if coupled && set.iter().any(|&j| {
                let v = &self.vars[j];
                v.upper.iter().skip(v.declared_upper_count).any(|t| self.independent_upper(v, t))
            }) {
                return None;
            }
            // An intermediate call can acquire an incompatible fresh bound
            // if a nested result needs a narrower type than the exception.
            let upper = types::glb(self.classes, upper).non_error()?;
            let intermediate = |j: usize| self.vars[j].upper.iter().filter_map(ivar)
                .filter(|&k| k != i);
            let narrower = set.iter().any(|&j| {
                intermediate(j).any(|k| declared(j).any(|t| !declared(k).any(|u| u == t))
                    && (self.vars[j].upper.iter().any(|t| proper(t) && !self.assignable(&upper, t))
                        || intermediate(k).next().is_some() && declared(k).all(is_object)))
            });
            let check = if narrower { CycleCheck::Merged } else { CycleCheck::BoundsOnly };
            return Some(ThrowsCycle { set, exception: i, check, coupled });
        }
        None
    }

    /// javac's `GraphSolver`, which solves the nodes of the dependency graph from the leaves.
    pub(super) fn solve_nodes(&mut self) -> Option<Vec<Type>> {
        let mut values = vec![None; self.vars.len()];
        let mut remaining: Vec<_> = (0..self.vars.len()).collect();
        while !remaining.is_empty() {
            self.solve_leaf(&remaining, &mut values)?;
            remaining.retain(|&a| values[a].is_none());
        }
        values.into_iter().collect()
    }

    /// javac's `solveAny`: solves nodes until one of the `wanted` variables is instantiated.
    pub(super) fn solve_any(&mut self, wanted: &[usize]) -> Option<()> {
        // An equality alone does not instantiate a variable, whose node is still solved.
        let mut values: Vec<_> = self.vars.iter().enumerate().map(|(a, var)| {
            var.eq.iter().find(|t| proper(t)).filter(|_| self.settled(a)).cloned()
        }).collect();
        let open = |values: &[Option<Type>]| (0..values.len()).filter(|&a| values[a].is_none()).collect::<Vec<_>>();
        let from = |a: usize, open: &[usize]| {
            std::iter::once(a).chain(open.iter().copied().filter(|&b| b != a)).collect::<Vec<_>>()
        };
        self.substitute_resolved(&values, &open(&values), &[])?;
        let start = match wanted {
            [a] => *a,
            // The cheapest one, counting the variables to solve before it.
            _ => {
                let open = open(&values);
                *wanted.iter().min_by_key(|&&a| self.dependencies(a, &open))?
            }
        };
        while wanted.iter().all(|&a| values[a].is_none()) {
            self.solve_leaf(&from(start, &open(&values)), &mut values)?;
        }
        if let Some(recorded) = &mut self.recorded {
            recorded.settled = (0..values.len()).filter(|&a| values[a].is_some()).collect();
        }
        Some(())
    }

    fn dependencies(&self, a: usize, open: &[usize]) -> usize {
        let mut seen = vec![a];
        let mut i = 0;
        while i < seen.len() {
            let from = seen[i];
            i += 1;
            for &b in open {
                if !seen.contains(&b) && self.graph_edge(from, b) {
                    seen.push(b);
                }
            }
        }
        seen.len()
    }

    fn graph_edge(&self, v: usize, n: usize) -> bool {
        let (from, to) = (&self.vars[v], &self.vars[n]);
        if from.capture.is_none() && to.capture.is_none() {
            return self.node_edge(v, n);
        }
        let mut depends = false;
        for t in from.eq.iter().chain(&from.upper).chain(&from.lower) {
            visit(t, &mut |i| depends |= i == n);
        }
        depends
    }

    /// Solves the first node that the first of the `remaining` variables depends on.
    fn solve_leaf(&mut self, remaining: &[usize], values: &mut Vec<Option<Type>>) -> Option<()> {
        let node = self.first_leaf_by(remaining, |var| var.capture.is_none());
        let (saved, solved) = (self.clone(), values.clone());
        if self.solve_node(&node, values, remaining).is_none() {
            *self = saved;
            *values = solved;
            self.solve_uninferred(&node, values, remaining)?;
        }
        Some(())
    }

    /// The variables with a proper equality are solved first, then those with a proper lower bound
    /// and last those with other bounds.
    fn solve_node(&mut self, node: &[usize], values: &mut [Option<Type>], remaining: &[usize]) -> Option<()> {
        loop {
            let open: Vec<_> = node.iter().copied().filter(|&a| values[a].is_none()).collect();
            if open.is_empty() {
                return Some(());
            }
            let known = |a: &usize| self.vars[*a].eq.iter().any(proper);
            let bounded = |a: &usize| self.vars[*a].capture.is_none() && self.vars[*a].lower.iter().any(proper);
            let mut ready: Vec<_> = open.iter().copied().filter(known).collect();
            if ready.is_empty() {
                ready = open.iter().copied().filter(bounded).collect();
            }
            if ready.is_empty() {
                ready = open;
            }
            let chosen: Vec<_> = ready.iter().filter_map(|&a| {
                let var = &self.vars[a];
                let value = match &var.capture {
                    Some(c) if !var.eq.iter().any(proper) => self.captured(c, values),
                    _ => self.candidate(a, values),
                };
                Some((a, value?))
            }).collect();
            if chosen.is_empty() || chosen.iter().any(|(_, value)| self.above_nested_capture(value)) {
                return None;
            }
            self.instantiate_all(chosen, values, remaining)?;
        }
    }

    /// javac's `instantiateAsUninferredVars`.
    fn solve_uninferred(&mut self, node: &[usize], values: &mut Vec<Option<Type>>, remaining: &[usize]) -> Option<()> {
        let recursive = node.iter().any(|&a| self.vars[a].upper.iter().any(|t| mentions_any(t, node)));
        if recursive {
            (*self, *values) = self.clone().uninferred_cycle(node, values.clone(), true, CycleCheck::Merged).ok()?;
            let remaining: Vec<_> = remaining.iter().copied().filter(|&a| values[a].is_none()).collect();
            return self.substitute_resolved(values, &remaining, &[]);
        }
        let chosen: Vec<_> = node.iter().map(|&a| {
            let upper: Vec<_> = self.vars[a].upper.iter().map(|t| substitute(t, values)).collect();
            upper.iter().all(proper).then(|| self.upper_glb(upper)).flatten().map(|t| (a, t))
        }).collect::<Option<_>>()?;
        self.instantiate_all(chosen, values, remaining)
    }

    fn instantiate_all(
        &mut self, chosen: Vec<(usize, Type)>, values: &mut [Option<Type>], remaining: &[usize],
    ) -> Option<()> {
        let mut solved = vec![false; values.len()];
        for (a, value) in &chosen {
            values[*a] = Some(value.clone());
            solved[*a] = true;
        }
        for (a, value) in chosen {
            if self.vars[a].capture.is_some() {
                self.vars[a].eq.push(value);
            } else {
                self.add_eq(a, value.clone()).ok()?;
                // javac's `asSuper` takes the first bound of an intersection that has the class.
                if matches!(value, Type::Intersection(_)) && self.vars[a].upper.iter().filter(|u| proper(u)).any(|u| {
                    u.class_name().and_then(|name| self.supertype(&value, &name))
                        .is_some_and(|s| matches!(s, Type::Parameterized(..)) && !self.assignable(&s, u))
                }) {
                    return None;
                }
            }
        }
        let remaining: Vec<_> = remaining.iter().copied().filter(|&a| values[a].is_none()).collect();
        self.substitute_resolved(values, &remaining, &[])?;
        let mentions = |t: &Type| {
            let mut found = false;
            visit(t, &mut |i| found |= solved[i]);
            found
        };
        // javac's `checkCompatibleUpperBounds`.
        let compatible = self.vars.iter().filter(|var| var.upper.iter().any(mentions)).all(|var| {
            let upper = var.upper.iter().map(|t| substitute(t, values)).filter(proper).collect();
            types::glb(self.classes, upper).non_error().is_some()
        });
        let fits = compatible && self.vars.iter().zip(&*values).all(|(var, value)| {
            let Some(value) = value.as_ref().filter(|_| var.capture.is_none()) else { return true };
            let fits = |t: &Type, check: &dyn Fn(&Type) -> bool| {
                if !mentions(t) { return true; }
                let bound = substitute(t, values);
                !proper(&bound) || check(&bound)
            };
            var.eq.iter().all(|t| fits(t, &|b| b == value))
                && var.upper.iter().all(|t| fits(t, &|b| self.assignable(value, b)))
                && var.lower.iter().all(|t| fits(t, &|b| self.assignable(b, value)))
        });
        fits.then_some(())
    }

    /// Resolves the given variables, which must be closed under dependency.
    pub(super) fn solve_set(
        &mut self,
        remaining: Vec<usize>,
        resolve_lower_dependencies: bool,
    ) -> Option<Vec<Option<Type>>> {
        self.solve_set_with_trace(remaining, resolve_lower_dependencies, None)
    }

    // With only direct dependencies, Object and a single class K, both
    // lub and glb choose either Object or K. Incorporation can only pass
    // these bounds to another variable. No two upper bounds can clash.
    fn uniform_bounds(&self) -> bool {
        if self.incomplete_bounds.is_some() {
            return false;
        }
        let mut class = None;
        self.vars.iter().all(|v| {
            !v.throws && v.capture.is_none()
                && v.upper.iter().chain(&v.lower).chain(&v.eq).all(|t| match t {
                    Type::Inference(_) => true,
                    Type::Object(n) => is_object(t) || *class.get_or_insert(n) == n,
                    _ => false,
                })
        })
    }

    /// A nested callback can contribute a lower bound to a node that
    /// javac rolls back when it cannot solve a recursive upper bound.
    /// Keep the failed conversion for the invocation check.
    fn solve_set_with_trace(
        &mut self,
        mut remaining: Vec<usize>,
        resolve_lower_dependencies: bool,
        trace: Option<ResolutionTrace<'_>>,
    ) -> Option<Vec<Option<Type>>> {
        let (mut lower, pending) = match trace {
            Some(ResolutionTrace::Lower(lower)) => (Some(lower), None),
            Some(ResolutionTrace::PendingArray(pending)) => (None, Some(pending)),
            None => (None, None),
        };
        // Check the original bounds before substitution makes a resolved
        // variable indistinguishable from a concrete exception argument.
        let mut throws_parents = Vec::new();
        let mut open = vec![false; self.vars.len()];
        for &a in &remaining {
            open[a] = true;
            if !resolve_lower_dependencies && self.vars[a].throws
                && let Some(parent) = self.defaulted_throws_parent(a)
            {
                throws_parents.push(parent);
            }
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
        // The dependency graph node to solve next, when the one picked depends on it.
        let mut node: Vec<usize> = vec![];
        let mut started: Vec<Started<Self>> = vec![];
        let mut uniform = remaining.len() >= 8 && self.uniform_bounds();
        let mut single = Vec::new();
        'nodes: while !remaining.is_empty() {
            // Retain the shortcut only for ordinary resolutions, not after
            // retrying a cycle, rolling back or introducing fresh variables.
            let mut simple = std::mem::take(&mut uniform);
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
            node.retain(|a| remaining.contains(a));
            let batch = if cyclic {
                let pick = |remaining: &[usize]| remaining
                    .iter()
                    .copied()
                    .find(|&a| self.vars[a].eq.iter().any(proper))
                    .or_else(|| {
                        remaining
                            .iter()
                            .copied()
                            .find(|&a| self.vars[a].lower.iter().any(proper))
                            .map(|a| {
                                if let Some(i) = self.array_component_cycle(a, remaining) {
                                    return i;
                                }
                                if !resolve_lower_dependencies && !throws_parents.contains(&a) {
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
                            .find(|&a| self.closed_cycle(a, remaining))
                            .or_else(|| remaining.iter().copied().find(free))
                    })
                    .unwrap_or(remaining[0]);
                let mut a = pick(if node.is_empty() { &remaining } else { &node });
                // A `lub` waits for the variables its parameterized bounds mention. With captures
                // the conflict javac finds between them is not modelled, so keep the order.
                let var = &self.vars[a];
                if node.is_empty() && !var.eq.iter().any(proper) && var.lower.iter().any(proper)
                    && var.lower.iter().any(|t| matches!(t, Type::Parameterized(..)) && !proper(t))
                    && !var.lower.iter().any(Type::contains_capture)
                {
                    a = pick(&self.first_leaf(&remaining));
                }
                vec![a]
            } else {
                ready
            };
            if cyclic
                && let Some(ThrowsCycle { set, exception, check, coupled }) =
                    self.conflicting_throws_cycle(batch[0], &remaining, &values)
            {
                match self.clone().uninferred_cycle(&set, values.clone(), true, check) {
                    // A successful trial on a coupled node does not prove that
                    // its fresh exception types are the final thrown types.
                    Ok((solver, saved)) if !coupled
                        && solver.upper_glb_violation(&saved, false).is_none() => {
                        *self = solver;
                        values = saved;
                        remaining.retain(|&i| values[i].is_none());
                        self.substitute_resolved(&values, &remaining, &[])?;
                        started.retain(|(first, _)| !set.contains(first));
                        continue;
                    }
                    // A coupled node can still instantiate an intermediate
                    // variable whose declared bounds add no new constraint.
                    Err(Uninferred::Upper(failed)) if !coupled || {
                        let var = &self.vars[failed.0];
                        var.upper.iter().take(var.declared_upper_count)
                            .any(|t| self.independent_upper(var, t))
                    } => {
                        // A bound inherited from the throws parameter itself
                        // is part of applicability, not a separate call target.
                        let var = &self.vars[failed.0];
                        let outer = &self.vars[exception];
                        let inherited = coupled || var.upper.iter().skip(var.declared_upper_count)
                            .filter(|t| proper(t) && !is_object(t))
                            .all(|t| outer.upper.iter().take(outer.declared_upper_count).any(|u| t == u));
                        self.uninferred_bounds(failed);
                        self.uninferred_upper |= inherited;
                        return None;
                    }
                    _ => {}
                }
            }
            let dependent = self.uninferred_nodes && remaining.len() >= 3;
            if cyclic && (dependent || self.fixed_result && remaining.len() >= 2
                && remaining.iter().any(|&a| !self.vars[a].lower.is_empty() && self.vars[a].recursive_upper(a)))
                && let mut set = self.cycle(batch[0], &remaining)
                && let Some(check) = self.order_recursive_result_bounds(&mut set).or_else(|| {
                    (dependent && set.iter().all(|&a| !self.vars[a].eq.iter().chain(&self.vars[a].lower).any(proper))
                        && remaining.iter().any(|&a| self.declared_parent(a).is_some())
                        && self.dependent_callback_result(&set)).then_some(CycleCheck::BoundsOnly)
                })
            {
                if (check == CycleCheck::Merged || self.open_upper_chain(&set))
                    && let Err(Uninferred::Upper(failed @ (_, None))) =
                        self.clone().uninferred_cycle(&set, values.clone(), true, CycleCheck::Merged)
                    && (check == CycleCheck::Merged || self.forwarded_upper_bound(failed.0))
                {
                    self.uninferred_bounds(failed);
                    return None;
                }
                if check == CycleCheck::BoundsOnly
                    && let Ok((solver, saved)) =
                        self.clone().uninferred_cycle(&set, values.clone(), true, CycleCheck::BoundsOnly)
                {
                    *self = solver;
                    values = saved;
                    remaining.retain(|&r| values[r].is_none());
                    self.substitute_resolved(&values, &remaining, &[])?;
                    started.retain(|(first, _)| !set.contains(first));
                    continue;
                }
            }
            if cyclic && self.diamond_retry
                && let set = self.cycle(batch[0], &remaining)
                && set.len() > 1
                && let Err(Uninferred::Upper(failed)) =
                    self.clone().uninferred_cycle(&set, values.clone(), true, CycleCheck::Merged)
            {
                self.uninferred_bounds(failed);
                return None;
            }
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
            let mut unchecked = None;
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
                let value = value?;
                // A raw type is below a parameterized bound, but not within its type arguments.
                if !cyclic && unchecked.is_none()
                    && let Type::Object(name) = &value
                    && self.vars[a].upper.iter().all(proper)
                    && self.vars[a].upper.iter().any(|t| matches!(t, Type::Parameterized(..) | Type::Member(..))
                        && (t.declared_name() == Some(name) || !self.assignable(&value, t)))
                {
                    unchecked = Some((a, self.clone(), values.clone()));
                }
                chosen.push((a, value));
            }
            for (a, value) in chosen {
                values[a] = Some(value.clone());
                // The bound of a diamond below a qualifier that javac does not capture.
                let sole_wildcard = wildcard(&value) && self.vars[a].eq.is_empty() && self.vars[a].lower.is_empty();
                if self.infer_captures && self.vars[a].capture.is_some() || sole_wildcard {
                    // javac stops at the first capture that fails at its bound as well.
                    let failed = !sole_wildcard
                        && self.vars[a].capture.as_ref().and_then(|c| self.captured(c, &values)).is_some_and(|c| c != value)
                        && self.nested_conflict(a, &value, &values);
                    self.vars[a].eq.push(value);
                    if failed { break; }
                } else {
                    let mut attempt = self.clone();
                    let success = attempt.add_eq(a, value).is_ok();
                    simple &= success;
                    if !success && self.uncompared_bounds(&values) {
                        self.uncompared.set(true);
                    }
                    if success {
                        *self = attempt;
                    } else if let Some(node) = self.roll_back(a, &started, &remaining, lower.as_deref_mut()) {
                        (*self, values, remaining) = match node {
                            Ok(node) => node,
                            Err(failed) => {
                                self.uninferred_bounds(failed);
                                return None;
                            }
                        };
                        self.substitute_resolved(&values, &remaining, &[])?;
                        started.clear();
                        continue 'nodes;
                    } else if !self.strict_nodes && let Some(fresh) = self.uninferred(a) {
                        // JLS 18.4 second attempt (javac `instantiateAsUninferredVars`).
                        values[a] = Some(fresh.clone());
                        self.vars[a].eq.push(fresh);
                    } else if !self.strict_nodes && let Some(fresh) = self.fresh_variables(&self.cycle(a, &remaining)) {
                        // JLS 18.4 second attempt for the variables `a` depends on.
                        for (b, t) in fresh {
                            values[b] = Some(t.clone());
                            self.vars[b].eq.push(t);
                            remaining.retain(|r| *r != b);
                        }
                    } else {
                        let set = self.cycle(a, &remaining);
                        // javac solves the nodes `a` depends on first.
                        if let Some((solver, saved, rest)) = &before
                            && let leaf = self.leaf_node(a, &set)
                            && !leaf.contains(&a)
                        {
                            *self = solver.clone();
                            values = saved.clone();
                            remaining = rest.clone();
                            node = leaf;
                            continue 'nodes;
                        }
                        // javac rolls the failed node back and instantiates it with
                        // `instantiateAsUninferredVars` before it gives up.
                        // It rolls back the whole node, so one that is partly instantiated
                        // already, other than to its own fresh variable, is left alone.
                        let prefix = self.fresh_prefix.clone().unwrap_or_else(|| super::fresh_prefix(""));
                        let fresh = (self.fresh_prefix.is_some() || self.uninferred_nodes)
                            && !(0..self.vars.len()).any(|b| {
                                values[b].as_ref().is_some_and(|value| {
                                    !matches!(value, Type::Variable(n, _)
                                        if **n == *format!("{prefix}{b}.{}", self.vars[b].name))
                                }) && !set.contains(&b)
                                    && set
                                        .iter()
                                        .any(|&s| self.node_edge(s, b) && self.node_edge(b, s))
                            });
                        let (solver, saved) =
                            match self.clone().uninferred_cycle(&set, values.clone(), fresh, CycleCheck::Merged) {
                                Ok(solved) => solved,
                                Err(mut error) => {
                                    // javac undoes the whole node, also the instantiations that held.
                                    if !fresh && self.recorded.is_some()
                                        && let Some(Ok(node)) = self.roll_back_node(a, &started, &remaining, None) {
                                        (*self, values, remaining) = node;
                                        self.substitute_resolved(&values, &remaining, &[])?;
                                        started.clear();
                                        continue 'nodes;
                                    }
                                    if !fresh {
                                        error = self
                                            .clone()
                                            .uninferred_cycle(&set, values.clone(), true, CycleCheck::BoundsOnly)
                                            .err()
                                            .unwrap_or(Uninferred::Other);
                                    }
                                    if let Uninferred::Lower(_, l, _) = &error
                                        && self.nested_variables.contains(l)
                                    {
                                        self.nested_failure = Some(l.clone());
                                    }
                                    if matches!(error, Uninferred::Lower(..) | Uninferred::Other) {
                                        let mut first = self.clone();
                                        first.first_lower = true;
                                        if let Err(lower @ Uninferred::Lower(..)) =
                                            first.uninferred_cycle(&set, values.clone(), true, CycleCheck::BoundsOnly)
                                        {
                                            error = lower;
                                        }
                                    }
                                    match error {
                                        Uninferred::Eq(value, bound) => {
                                            self.uninferred_failure =
                                                Some(Box::new((value, bound)));
                                        }
                                        // `reportBoundError` for a fresh variable's bound.
                                        Uninferred::Upper(failed) => self.uninferred_bounds(failed),
                                        Uninferred::Lower(a, _, value) => {
                                            let mut lower = Vec::new();
                                            for t in self.vars[a].lower.iter().map(|t| substitute(t, &values)) {
                                                if !lower.contains(&t) {
                                                    lower.push(t);
                                                }
                                            }
                                            self.uninferred_lower = Some(Box::new((value, lower)));
                                        }
                                        Uninferred::Other => {}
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
            uniform = simple;
            debug_assert!(!uniform || self.upper_glb_violation(&values, cyclic).is_none());
            if !uniform && let Some(bad) = self.upper_glb_violation(&values, cyclic) {
                // javac's GraphSolver rolls a failed dependency cycle back and instantiates it
                // with `instantiateAsUninferredVars`.
                if let Some((solver, saved, rest)) = &before {
                    let set = solver.cycle(batch[0], rest);
                    if (solver.applicability_only || pending.is_some())
                        && let Some(i) = solver.pending_array_bound(bad, batch[0], &set)
                    {
                        if let Some(failed) = pending {
                            *failed = true;
                            *self = solver.clone();
                            self.report_pending_array(i, bad);
                        }
                        return None;
                    }
                    if let Ok((solver, saved)) = solver.clone().uninferred_cycle(
                        &set, saved.clone(), true, CycleCheck::BoundsOnly,
                    ) {
                        *self = solver;
                        values = saved;
                        remaining = rest.iter().copied().filter(|&r| values[r].is_none()).collect();
                        continue;
                    }
                }
                // Array conflicts can trigger a retry, but if that fails
                // leave them to subtype reduction for argument diagnostics.
                // Keep the snapshot for later rollbacks in that case.
                let failure = if cyclic { self.upper_glb_violation(&values, false) } else { Some(bad) };
                if let Some(bad) = failure {
                    if self.failure.is_none() {
                        self.failure = Some((bad, Bound::Upper, Bound::Upper));
                        self.upper_glb_failure = true;
                    }
                    return None;
                }
            }
            if let Some(before) = before
                && !remaining.is_empty()
            {
                started.push((batch[0], before));
            }
            if single.is_empty() && remaining.len() >= 16 {
                single.extend(self.vars.iter().map(SingleDependency::new));
            }
            if self.substitute_resolved(&values, &remaining, &single).is_none() {
                // javac rolls the variable back and instantiates it with
                // `instantiateAsUninferredVars` if that breaks a bound of a dependent one.
                let (a, solver, saved) = unchecked?;
                *self = solver;
                values = saved;
                let value = types::glb(self.classes, self.vars[a].upper.to_vec()).non_error()?;
                self.add_eq(a, value.clone()).ok()?;
                values[a] = Some(value);
                remaining = (0..self.vars.len()).filter(|&i| i != a && (batch.contains(&i) || remaining.contains(&i))).collect();
                self.substitute_resolved(&values, &remaining, &[])?;
            }
        }
        Some(values)
    }

    /// Substitutes the new instantiations into the remaining bounds and re-incorporates, which
    /// can surface new proper bounds.
    fn substitute_resolved(
        &mut self,
        values: &[Option<Type>],
        remaining: &[usize],
        single: &[Option<SingleDependency>],
    ) -> Option<()> {
        let resolved = |t: &Type| {
            let mut found = false;
            visit(t, &mut |i| {
                found |= values.get(i).is_some_and(Option::is_some)
            });
            found
        };
        for &r in remaining {
            let var = &self.vars[r];
            if let Some(Some(dep)) = single.get(r)
                && dep.still_pending(var, values)
            {
                debug_assert!(!var.eq.iter().chain(&var.upper).chain(&var.lower).any(resolved));
                continue;
            }
            if !var.eq.iter().chain(&var.upper).chain(&var.lower).any(resolved) {
                continue;
            }
            let var = var.clone();
            let newest = var.positions.iter().map(|p| p.1).max().unwrap_or(0).max(REBUILT);
            for (kind, bounds) in [
                (Bound::Eq, &var.eq),
                (Bound::Upper, &var.upper),
                (Bound::Lower, &var.lower),
            ] {
                // Multiple variables often resolve to the same class. Borrow
                // direct replacements and incorporate each run only once.
                // Count even a redundant reduction against the step limit.
                let mut previous = None;
                for (index, t) in bounds.iter().enumerate() {
                    let nested;
                    let value = if let Some(i) = ivar(t) {
                        let Some(Some(value)) = values.get(i) else { continue };
                        if let Type::Object(name) = value {
                            if previous == Some(name) {
                                self.step().ok()?;
                                continue;
                            }
                            previous = Some(name);
                        } else {
                            previous = None;
                        }
                        value
                    } else if resolved(t) {
                        nested = substitute(t, values);
                        previous = None;
                        &nested
                    } else {
                        continue;
                    };
                    if value != t {
                        let me = inference(r);
                        let outer = self.position;
                        if kind == Bound::Lower && ivar(t).is_none() {
                            self.position = Some(newest + 1 + index as u32);
                        }
                        let outcome = match kind {
                            Bound::Eq => self.equal(&me, value),
                            Bound::Upper => self.subtype(&me, value),
                            Bound::Lower => self.subtype(value, &me),
                        };
                        self.position = outer;
                        outcome.ok()?;
                    }
                }
            }
        }
        Some(())
    }

    /// Whether a variable has upper bounds that conflict only once other variables are instantiated,
    /// but still have a glb. javac's `SubstBounds` requires no more of them than that.
    fn uncompared_bounds(&self, values: &[Option<Type>]) -> bool {
        self.vars.iter().any(|var| {
            let upper: Vec<Type> = var.upper.iter().map(|t| substitute(t, values)).filter(|t| !is_object(t)).collect();
            if upper.len() < 2 || !upper.iter().all(proper) {
                return false;
            }
            let mut solver = Solver::new(self.classes);
            solver.vars.push(Var { name: var.name.clone(), ..Var::default() }.into());
            upper.iter().any(|t| solver.subtype(&inference(0), t).is_err())
                && types::glb(self.classes, upper).non_error().is_some()
        })
    }

    /// javac instantiates a dependency graph node as a whole: when `a` fails after others of its
    /// node, the node is rolled back and instantiated with `instantiateAsUninferredVars`. Fails
    /// with the variable whose upper bounds have no glb.
    fn roll_back(
        &self,
        a: usize,
        started: &[Started<Self>],
        remaining: &[usize],
        lower: Option<&mut Option<LowerConflict>>,
    ) -> Option<std::result::Result<State<Self>, NoGlb>> {
        if self.fresh_prefix.is_none() && !self.uninferred_nodes {
            return None;
        }
        self.roll_back_node(a, started, remaining, lower)
    }

    fn roll_back_node(
        &self,
        a: usize,
        started: &[Started<Self>],
        remaining: &[usize],
        lower: Option<&mut Option<LowerConflict>>,
    ) -> Option<std::result::Result<State<Self>, NoGlb>> {
        let mut conflict = None;
        let mut failed = false;
        let retry = started.iter().find_map(|(first, (solver, values, rest))| {
            let node = solver.merged_node(*first, rest);
            if !node.contains(&a) || node.iter().all(|b| remaining.contains(b)) {
                return None;
            }
            if !self.strict_nodes && solver.constrained_node(&node, values) {
                let mut strict = solver.clone();
                strict.strict_nodes = true;
                failed |= strict.uninferred_cycle(&node, values.clone(), true, CycleCheck::Merged).is_err();
                return None;
            }
            match solver
                .clone()
                .uninferred_cycle(&node, values.clone(), true, CycleCheck::Merged)
            {
                Ok((solver, values)) => {
                    let rest = rest.iter().copied().filter(|r| !node.contains(r));
                    Some(Ok((solver, values, rest.collect())))
                }
                Err(Uninferred::Upper(failed)) => Some(Err(failed)),
                Err(Uninferred::Lower(i, actual, fresh)) if solver.vars[a].recursive_upper(a) => {
                    conflict.get_or_insert((i, actual, fresh));
                    failed = true;
                    None
                }
                Err(_) => {
                    failed = true;
                    self.strict_nodes.then_some(Err((a, None)))
                }
            }
        });
        if failed {
            self.lenient.set(true);
        }
        // A later rollback may have solved the dependency after all.
        if retry.is_none() && let Some(slot) = lower && slot.is_none() {
            *slot = conflict;
        }
        retry
    }

    /// Rolling the entire node back loses the relation V extends K and any target
    /// already imposed on the nested call. A proper lower bound can also determine
    /// the node, but only if it satisfies the recursive upper bounds. For example,
    /// String satisfies Comparable<? super String>, but not List<String>.
    fn constrained_node(&self, node: &[usize], resolved: &[Option<Type>]) -> bool {
        node.iter().any(|&i| {
            let var = &self.vars[i];
            var.upper
                .iter()
                .take(var.declared_upper_count)
                .any(|t| ivar(t).is_some())
                // X <: T inherits T's declared upper bounds during incorporation.
                // These stay in the node after rollback, unlike an external target.
                || var.upper.iter().skip(var.declared_upper_count).any(|u| {
                    // Argument probes may have replaced a sibling call by its
                    // type already. Keep their constraints until joint inference.
                    proper(u) && !is_object(u) && !(self.target_first && self.interface_bound(u)) && (self.uninferred_nodes
                        || !var.upper.iter().filter_map(ivar).any(|j| {
                            if !node.contains(&j) {
                                return false;
                            }
                            let other = &self.vars[j];
                            other.upper.iter().take(other.declared_upper_count).any(|t| t == u)
                        }))
                })
                || var.lower.iter().chain(&var.eq).filter(|t| proper(t)).any(|t| {
                    if var.eq.is_empty()
                        && var.lower.iter().any(|other| proper(other) && !self.assignable(other, t))
                    {
                        return false;
                    }
                    let mut values = resolved.to_vec();
                    for &j in node {
                        values[j] = Some(t.clone());
                    }
                    let mut check = self.clone();
                    node.iter().all(|&j| {
                        self.vars[j].upper.iter().all(|u| {
                            let upper = substitute(u, &values);
                            proper(&upper) && check.subtype(t, &upper).is_ok()
                        })
                    })
                })
        })
    }

    fn interface_bound(&self, t: &Type) -> bool {
        matches!(t, Type::Object(_) | Type::Parameterized(..) | Type::Member(..))
            && t.class_name()
                .and_then(|n| self.classes.get(&n).ok())
                .is_some_and(|c| c.flags & crate::syntax::INTERFACE != 0)
    }

    /// Records that a variable of a node has no instantiation as its upper bounds have no glb.
    fn uninferred_bounds(&mut self, (a, bounds): NoGlb) {
        // A failed instantiation against an inferred target does not make
        // the method inapplicable independently of that target.
        self.uninferred_upper = !self.vars[a].has_upper_target();
        if let Some(mut bounds) = bounds {
            bounds.reverse();
            self.vars[a].upper = bounds.into();
            self.vars[a].declared_upper_count = 0;
        }
        self.failure = Some((a, Bound::Upper, Bound::Upper));
    }

    // When a result flows into several still-open targets, their order
    // matters. Before taking the bounds-only shortcut, check the glb in
    // reverse discovery order: two pending targets may not both bound the result.
    fn open_upper_chain(&self, set: &[usize]) -> bool {
        for &a in set {
            let var = &self.vars[a];
            for (index, bound) in var.upper.iter().enumerate() {
                if is_object(bound) || ivar(bound).is_some() { continue; }
                if proper(bound) { return false; }
                // A deferred callback may still constrain another variable
                // mentioned in a declared bound such as X extends F<Y>.
                if self.had_deferred && index < var.declared_upper_count {
                    let mut cross = false;
                    visit(bound, &mut |i| cross |= i != a);
                    if cross { return false; }
                }
            }
        }
        let open = |&p: &usize| set.contains(&p) && self.vars[p].upper.iter().any(|t| ivar(t).is_some());
        set.iter().any(|&a| self.vars[a].upper.iter().filter_map(ivar).filter(open).nth(1).is_some())
    }

    // Leave conflicts already present in a call's declared bounds to its
    // own applicability check. A forwarded target adds a bound not inherited
    // from the declared parent.
    fn forwarded_upper_bound(&self, a: usize) -> bool {
        let var = &self.vars[a];
        let parent = self.declared_parent(a);
        var.upper.iter().all(|t| is_object(t) || ivar(t).is_some())
            && var.upper.iter().any(|t| ivar(t).is_some_and(|i| {
                parent.is_none_or(|p| i != p && !self.vars[p].upper.contains(t))
            }))
    }

    // A poly result can flow directly or through calls such as id into
    // a recursive bound like T extends Number & Comparable<T>. Even a
    // supplier returning null leaves its result variable open. Complete
    // T before the variables that inherit its bound. fresh_variables_checked
    // visits the set backwards, and incorporation has added transitive lowers.
    fn order_recursive_result_bounds(&self, set: &mut [usize]) -> Option<CycleCheck> {
        if !self.fixed_result || set.len() < 2 {
            return None;
        }
        // In <X,Y extends X> Y factory(X arg), X is a second upper
        // bound of the leaf Y. A retry of this node defaults X to
        // Object. A proper input bound on X and an intervening call
        // such as id(factory(1)) still need joint resolution.
        let parent = set.iter().find_map(|&leaf| {
            if !self.vars[leaf].direct_dependent_result || !self.vars[leaf].lower.is_empty() { return None; }
            let parent = self.declared_parent(leaf)?;
            let p = &self.vars[parent];
            (set.len() >= 3 && !self.had_deferred && set.contains(&parent)
                && p.upper.iter().all(is_object) && p.eq.is_empty()
                && p.lower.iter().filter_map(ivar).eq([leaf]))
                .then_some((leaf, parent))
        });
        let len = set.len() - usize::from(parent.is_some());
        let &root = set.iter().find(|&&a| {
            let var = &self.vars[a];
            var.lower.len() + 1 == len && var.recursive_upper(a)
                && var.upper.len() == var.declared_upper_count
        })?;
        // In a linear chain, incorporation leaves exactly one variable
        // with each lower-bound count. Sibling results must stay separate.
        let mut chain = vec![usize::MAX; len];
        // When X has a proper lower bound, javac retains the entire
        // node. Check its upper bounds in discovery order even across
        // a source/binary boundary. Only an unconstrained forwarding
        // chain needs matching declarations, as in equivalent().
        let merged = len > 2 && parent.is_some_and(|(_, p)| self.vars[p].lower.iter().any(proper));
        let mut binary = None;
        for &a in set.iter() {
            if parent.is_some_and(|(_, p)| a == p) { continue; }
            let var = &self.vars[a];
            if !merged && a != root && binary.replace(var.binary).is_some_and(|b| b != var.binary) {
                return None;
            }
            if !var.eq.is_empty() || !var.lower.iter().all(|t| ivar(t).is_some())
                || a != root && !var.upper.iter().take(var.declared_upper_count).all(|t|
                    is_object(t) || parent.is_some_and(|(leaf, p)| a == leaf && ivar(t) == Some(p)))
            {
                return None;
            }
            let slot = chain.get_mut(var.lower.len())?;
            if *slot != usize::MAX { return None; }
            *slot = a;
        }
        if merged { return Some(CycleCheck::Merged); }
        set[..len].copy_from_slice(&chain);
        if let Some((_, p)) = parent { set[len] = p; }
        Some(CycleCheck::BoundsOnly)
    }

    // U extends T and another argument X extends F<X> constrains T.
    // Instantiating T to Object before checking X would lose the fresh
    // U that the deferred callback must return.
    fn dependent_callback_result(&self, set: &[usize]) -> bool {
        let mut arrays = set.iter().copied().filter(|&a| {
            self.vars[a].upper.iter().any(|t| matches!(t, Type::Array(..)) && proper(t))
        });
        let array = arrays.next();
        // A further V extends U inherits the array bound and must
        // participate in ordinary bound checking.
        if arrays.next().is_some() {
            return false;
        }
        let open = |bound: &Type| is_object(bound) || !proper(bound)
            || matches!(bound, Type::Parameterized(_, args) if args.iter().all(Type::unbounded_wildcard));
        for &u in set {
            let var = &self.vars[u];
            if array.is_some_and(|a| a != u) { continue; }
            // An interface target can join a lifted result's fresh glb
            // unless a deferred operand can still contribute constraints.
            let interface = array.is_none() && !var.upper.iter().all(open);
            if interface && (self.had_deferred || var.upper.iter().filter_map(ivar).nth(1).is_none()
                || !var.upper.iter().all(|t| open(t) || matches!(t, Type::Object(n)
                    if self.classes.get(n).is_ok_and(|c| c.flags & crate::syntax::INTERFACE != 0))))
            {
                continue;
            }
            for t in var.upper.iter().take(var.declared_upper_count).filter_map(ivar) {
                let input = &self.vars[t];
                if !set.contains(&t) || array.is_none() && !input.upper.iter().all(open) {
                    continue;
                }
                // With a wildcard target, a result lifted through another
                // generic invocation still needs that invocation's bounds.
                let wildcard = array.is_none() && input.has_upper_target();
                for x in input.lower.iter().filter_map(ivar) {
                    let bounds = &self.vars[x].upper;
                    // A lifted intersection can retain several bounds
                    // in one entry, unlike the original declaration.
                    if x == u || wildcard && (self.vars[x].declared_upper_count > 1
                        || bounds.iter().any(|b| matches!(b, Type::Intersection(..))
                            || ivar(b).is_some_and(|i| i != t)))
                    {
                        continue;
                    }
                    let mut recursive = false;
                    for bound in bounds {
                        visit(bound, &mut |i| recursive |= i == x);
                    }
                    // If both X and its declared parent flow into T, the
                    // parent cannot be ignored when checking the target.
                    if interface && self.declared_parent(x).is_some_and(|p| input.lower.iter().any(|t| ivar(t) == Some(p)))
                    {
                        continue;
                    }
                    if recursive && set.contains(&x) {
                        return true;
                    }
                }
            }
        }
        false
    }

    // In take(any(), box(1)) with take(A, Box<? super A>) the lifted
    // variables satisfy X <: A <: Y. If instantiating Y conflicts with
    // an array target on A, javac retries the node in reverse discovery
    // order. A still pending when X is bounded has no glb with the array.
    fn pending_array_bound(&self, a: usize, y: usize, set: &[usize]) -> Option<usize> {
        let array = |var: &Var| var.upper.iter().any(|t| matches!(t, Type::Array(..)) && proper(t));
        let var = &self.vars[a];
        if !array(var) || var.lower.is_empty() || !set.contains(&a)
            || !var.upper.iter().skip(var.declared_upper_count).any(|t| ivar(t) == Some(y))
        {
            return None;
        }
        self.node_order(set).into_iter().rev().take_while(|&i| i != a).find(|&x| {
            let input = &self.vars[x];
            input.upper.contains(&inference(a)) && input.upper.contains(&inference(y)) && array(input)
        })
    }

    // javac lists the pending variable before its other inferred
    // variable bounds, directly after the conflicting array.
    fn report_pending_array(&mut self, i: usize, parent: usize) {
        let var = &mut self.vars[i];
        let mut bounds = var.upper.to_vec();
        if let Some(inferred) = bounds.get_mut(var.declared_upper_count..)
            && let Some(start) = inferred.iter().position(|u| ivar(u) == Some(parent))
        {
            let vars = &mut inferred[start..];
            let n = vars.iter().take_while(|u| ivar(u).is_some()).count();
            vars[..n].rotate_left(1);
            var.upper = bounds.into();
        }
        self.failure = Some((i, Bound::Upper, Bound::Upper));
    }

    fn upper_glb_violation(&self, values: &[Option<Type>], retry: bool) -> Option<usize> {
        (0..self.vars.len()).find(|&v| {
            if self.vars[v].capture.is_some() || self.vars[v].upper.len() < 2 {
                return false;
            }
            // A single concrete class among resolved direct bounds cannot
            // produce a glb conflict. Keep the general path for nested types.
            let mut class = None;
            if self.vars[v].upper.iter().all(|t| {
                let bound = if let Some(i) = ivar(t) {
                    let Some(Some(value)) = values.get(i) else { return true };
                    value
                } else {
                    t
                };
                let Type::Object(name) = bound else { return false };
                is_object(bound) || *class.get_or_insert(name) == name
            }) {
                return false;
            }
            use std::borrow::Cow;
            // Most bounds here are plain variables, often still unresolved.
            // Borrow their instantiations until a glb is actually needed.
            let mut uppers = Vec::new();
            let mut different = false;
            for upper in &self.vars[v].upper {
                let u = match ivar(upper) {
                    Some(i) => {
                        let Some(Some(t)) = values.get(i) else { continue };
                        Cow::Borrowed(t)
                    }
                    None if is_object(upper) => continue,
                    None => Cow::Owned(substitute(upper, values)),
                };
                if !proper(&u) || is_object(&u) {
                    continue;
                }
                // In first(number(), new Integer[0]) the array comes from the
                // sibling argument, so retry X <: T and T together. An intervening
                // call such as id(number()) must keep its own upper bounds.
                let array_sibling = || {
                    let mut links = self.vars[v].upper.iter().filter_map(ivar);
                    links.next().is_some_and(|i| {
                        let parent = &self.vars[i];
                        links.next().is_none()
                            && parent.upper.iter().take(parent.declared_upper_count).all(is_object)
                            && parent.lower.iter().any(|t| t == &*u)
                    })
                };
                if !matches!(&*u, Type::Object(_) | Type::Parameterized(..))
                    && !(retry && matches!(&*u, Type::Array(..))
                        && (!self.vars[v].recursive_upper(v) || array_sibling()))
                {
                    return false;
                }
                different |= uppers.first().is_some_and(|t| t != &u);
                uppers.push(u);
            }
            different
                && types::glb(self.classes, uppers.into_iter().map(Cow::into_owned).collect())
                    .non_error()
                    .is_none()
        })
    }

    /// Check the entire dependency node after a pertinent callback
    /// constrains a lifted invocation. Resolving only the remaining variables
    /// can lose an incompatible bound on a previously instantiated input.
    pub(super) fn callback_input_failure(
        &mut self,
        input: usize,
        own: usize,
        values: Option<&[Type]>,
        lambda: bool,
    ) -> Option<(String, usize, Option<Type>)> {
        let n = self.vars.len();
        let node = self.merged_node(input, &(0..n).collect::<Vec<_>>());
        // An unrelated sibling can require a fresh type or make the
        // entire solve fail. Neither implies a conflict on this input.
        if values.is_none() && node.len() != n {
            return None;
        }
        if !node.iter().any(|&i| i >= own && values.is_none_or(|values| {
            matches!(&values[i], Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
        })) {
            return None;
        }
        if let Err(Uninferred::Upper(failed)) =
            self.clone().uninferred_cycle(&node, vec![None; n], true, CycleCheck::ExactReference)
        {
            // Substitution can expose an upper bound conflict before we
            // check a concrete lower bound on a fresh variable. javac
            // reports the lower bound only if its variable was introduced
            // before the variable with the upper bound conflict.
            if let Err(Uninferred::Lower(i, _, fresh)) =
                self.clone().uninferred_cycle(&node, vec![None; n], true, CycleCheck::BoundsOnly)
                && i < failed.0
            {
                let lower = self.vars[i].lower.iter()
                    .map(|b| self.show(b)).collect::<Vec<_>>().join(",");
                let raw = format!(
                    "(compiler.misc.inferred.do.not.conform.to.lower.bounds: {}, {lower})",
                    self.vars[i].name
                );
                return Some((raw, i, Some(fresh)));
            }
            let variable = failed.0;
            let mut failed = failed;
            // An explicit parameter introduces an equality during applicability.
            // Show the original bounds before resolution substituted the fresh
            // variables. javac reports the callback input followed by its equality
            // and inherited bounds, then the lifted declaration.
            let var = &self.vars[variable];
            if lambda && variable >= own && var.upper.contains(&inference(input)) {
                let mut upper = var.upper.iter().rev().cloned().collect::<Vec<_>>();
                upper.sort_by_key(|bound| {
                    if ivar(bound) == Some(input) { 0 }
                    else if !is_object(bound) && self.vars[input].eq.contains(bound) { 1 }
                    else if ivar(bound).is_some() { 2 }
                    else if is_object(bound) { 3 }
                    else { 4 }
                });
                failed.1 = Some(upper);
            }
            self.uninferred_bounds(failed);
            return Some((self.failure_message()?, variable, None));
        }
        None
    }

    // Follow low(low(x)) through pairs of X and Y extends X, in
    // either declaration order. Each intermediate X must have only
    // its own Y and the next invocation's result as lower bounds.
    // Check each result branch separately and account for every variable.
    pub(super) fn open_callback_input(&self, r: usize, start: usize, target: Option<&Type>) -> bool {
        let result = &self.vars[r];
        if result.lower.is_empty() { return false; }
        // For R extends Number & Comparable<R> with target Number,
        // the first bound is already supplied by the target. The last
        // declared bound plays the same role as in R extends F<R>.
        match result.declared_upper_count {
            1 => {}
            2 if target.is_some_and(|t| result.upper.first() == Some(t)) => {}
            _ => return false,
        }
        let mut at = start;
        // In call(value(), x -> low(x)), the lifted input may have
        // its own recursive bound. Skip it once the lambda input is
        // fixed, provided it does not also constrain the result.
        while at < self.vars.len() && self.vars[at].eq.iter().any(proper)
            && self.vars[at].upper.iter().filter_map(ivar).any(|i| i < start && i != r)
            && !self.vars[at].upper.contains(&inference(r))
        {
            at += 1;
        }
        let mut narrower = false;
        for lower in &result.lower {
            let Some(mut y) = ivar(lower) else { return false };
            if y == at && target.is_some_and(|t| self.open_recursive_branch(r, y, t)) {
                at += 1;
                continue;
            }
            let input = loop {
                let output = &self.vars[y];
                if y < at || !output.direct_dependent_result || !output.lower.is_empty() || !output.eq.is_empty() {
                    return false;
                }
                let Some(x) = self.declared_parent(y) else { return false };
                let input = &self.vars[x];
                if x < at || x.max(y) != at + 1 || !input.upper.iter().all(is_object) { return false; }
                at += 2;
                if input.lower.len() != 2 { break input; }
                let Some(next) = input.lower.iter().filter_map(ivar).find(|&i| i >= at) else { break input };
                y = next;
            };
            // In low(null), null contributes no lower bound to X.
            // Only the declared Y extends X remains, so the input
            // cannot constrain the result through another supertype.
            if input.lower.iter().any(is_object)
                || input.eq.is_empty() && input.lower.len() == 1 && input.lower.contains(&inference(y))
            {
                continue;
            }
            narrower = true;
            if !self.narrow_callback_input(r, input, target) { return false; }
        }
        at == self.vars.len() && (!narrower || self.clone().solution().is_none())
    }

    // A second branch returning <V extends F<? super V>> V can stay
    // open alongside low(x). A target that also inherits F may fix
    // its argument independently, so leave it to ordinary resolution.
    fn open_recursive_branch(&self, result: usize, y: usize, target: &Type) -> bool {
        let var = &self.vars[y];
        if var.declared_upper_count != 1 || !var.lower.is_empty() || !var.eq.is_empty() {
            return false;
        }
        // A parameter such as Class<? super V> can add an independent
        // upper bound. Only the enclosing result's bounds may be inherited.
        if var.upper.iter().skip(var.declared_upper_count)
            .any(|b| ivar(b) != Some(result) && !self.vars[result].upper.contains(b))
        {
            return false;
        }
        let Some(bound) = var.upper.first() else { return false };
        let Some(name) = bound.declared_name() else { return false };
        matches!(bound.direct_arguments(), [Type::Super(v)] if ivar(v) == Some(y))
            && self.classes.get(name).is_ok_and(|c| c.flags & crate::syntax::INTERFACE != 0)
            && target.direct_arguments().iter().all(Type::unbounded_wildcard)
            && self.supertype(target, name).is_none()
    }

    fn narrow_callback_input(&self, r: usize, input: &Var, target: Option<&Type>) -> bool {
        let result = &self.vars[r];
        // An invariant supertype shared by the input and target may fix
        // incompatible type arguments, e.g. Comparable<String> and
        // Comparable<Integer>.
        let Some(bound) = result.upper.iter().take(result.declared_upper_count).last() else { return false };
        let Some(name) = bound.declared_name() else { return false };
        let mut inputs = input.lower.iter().filter(|t| proper(t)).peekable();
        inputs.peek().is_some()
            && self.classes.get(name).is_ok_and(|class| class.flags & crate::syntax::INTERFACE != 0)
            && (bound.direct_arguments().iter().any(|t| matches!(t, Type::Super(_)))
                || inputs.all(|ty| self.supertype(ty, name).is_none())
                || target.is_some_and(|ty| self.supertype(ty, name).is_none()))
    }

    // In map(x -> flag ? low(k) : x), low's result Y extends X
    // must also fit the mapper result R. If X and R have incompatible
    // lower bounds (e.g. Integer and String), javac reopens the whole
    // node. Only retry the direct fork Y <: X, Y <: R with no lower
    // bound on Y and no other proper upper bounds than Object.
    pub(super) fn callback_result_fork(&self) -> Option<usize> {
        if self.vars.len() != 3 || self.vars.iter().any(|v| {
            v.throws || v.capture.is_some() || !v.eq.is_empty()
                || v.upper.iter().any(|t| !is_object(t) && ivar(t).is_none())
        }) {
            return None;
        }
        let (x, _) = [(1, 2), (2, 1)].into_iter().find(|&(x, y)| {
            let child = &self.vars[y];
            child.lower.is_empty()
                && child.upper.iter().any(|t| ivar(t) == Some(x))
                && child.upper.iter().any(|t| ivar(t) == Some(0))
        })?;
        let names = |i: usize| {
            self.vars[i].lower.iter().filter(|t| proper(t)).map(|t| {
                if let Type::Capture(c) = t { c.upper.declared_name() } else { t.declared_name() }
            })
        };
        let mut inputs = names(x);
        let right = inputs.next()??;
        if !inputs.all(|t| t == Some(right)) { return None; }

        let mut results = names(0);
        let left = results.next()??;
        // Multiple lower bounds on R can have an interface as their
        // lub. Check that case only if ordinary resolution fails.
        (results.any(|t| t != Some(left)) || left == right
            || [left, right].into_iter().all(|name| {
                self.classes.get(name).is_ok_and(|c| c.flags & crate::syntax::INTERFACE == 0)
            })).then_some(x)
    }

    // In map(new ArrayList<String>(), x -> flag ? low(set) : x),
    // where x is List<String>, javac can retain List<String> as R:
    // the upper bounds of Y can form an intersection with the
    // unrelated set type. Resolve the lower dependencies first.
    fn callback_intersection(&self, x: usize) -> bool {
        // Use the lub even when it isn't a lower bound itself,
        // e.g. List and Deque share SequencedCollection on Java 21.
        let Some(result) = self.candidate(0, &[None, None, None]) else { return false };
        let Some(left) = result.declared_name() else { return false };
        let Some(right) = self.vars[x].lower.iter().find(|t| proper(t))
            .and_then(Type::declared_name) else { return false };
        !self.classes.is_subtype(left, right).unwrap_or(false)
            && !self.classes.is_subtype(right, left).unwrap_or(false)
            && [left, right].into_iter().any(|name| {
                self.classes.get(name).is_ok_and(|c| c.flags & crate::syntax::INTERFACE != 0)
            })
    }

    pub(super) fn solve_callback_fork(&mut self, x: usize) -> Option<Vec<Type>> {
        let retry = self.clone();
        // An intersection inferred from multiple results may inherit
        // P<String> while X inherits P<Integer>. javac detects that
        // conflict during incorporation and reopens the whole node.
        // Test the shared generic supertypes, since an unrelated final
        // class alone doesn't cause this retry.
        if self.vars[0].lower.iter().filter(|t| proper(t)).nth(1).is_some()
            && let Some(result @ Type::Intersection(_)) = self.candidate(0, &[None, None, None])
            && let Some(input) = self.candidate(x, &[None, None, None])
            && let Some(name) = input.declared_name()
            && let Ok(class) = self.classes.get(name)
            && types::members_closure(self.classes, class).iter().any(|parent| {
                let Some(a) = self.supertype(&input, &parent.name) else { return false };
                if a.direct_arguments().is_empty() || a.direct_wildcard().is_some() { return false; }
                let Some(b) = self.supertype(&result, &parent.name) else { return false };
                b.direct_wildcard().is_none()
                    && types::reference_cast(self.classes, &a, &b) == Ok(false)
            })
        {
            return self.retry_callback(retry, 0);
        }
        if let Some(values) = self.solution() {
            // A receiver like Box<? extends List<?>> can leave Y
            // bounded by both CAP extends List<?> and List<CAP2>.
            // javac retries this conflict too. Multiple arguments
            // to the inner call can instead yield List<?> by lub.
            if !matches!(&values[0], Type::Capture(c) if values[1..].iter().any(|v|
                matches!(v, Type::Parameterized(..)) && v.contains_capture()
                    && v.declared_name() == c.upper.declared_name()))
            {
                return Some(values);
            }
        }
        if retry.callback_intersection(x) {
            *self = retry;
            return self.solve_all(true);
        }
        self.retry_callback(retry, 0)
    }

    // For R extends F<R>, the target class is also an upper bound
    // of the dependent return Y. If ordinary resolution fails, resolve
    // R before Y in declaration order, keeping the lambda input fixed.
    pub(super) fn solve_callback(&mut self, result: usize) -> Option<Vec<Type>> {
        let retry = self.clone();
        if let Some(values) = self.solve_all(true) {
            return Some(values);
        }
        let var = &retry.vars[result];
        let bound = var.upper.iter().take(var.declared_upper_count).last()?;
        if self.classes.get(bound.declared_name()?).ok()?.flags & crate::syntax::INTERFACE == 0 {
            return None;
        }
        self.retry_callback(retry, result)
    }

    fn retry_callback(&mut self, retry: Self, result: usize) -> Option<Vec<Type>> {
        let values: Vec<_> = retry.vars.iter()
            .map(|v| v.eq.iter().find(|t| proper(t)).cloned()).collect();
        let mut node = retry.merged_node(result, &(0..values.len()).collect::<Vec<_>>());
        node.sort_unstable();
        let (solved, fresh) = retry.uninferred_cycle(&node, values, true, CycleCheck::BoundsOnly).ok()?;
        let values = fresh.into_iter().collect::<Option<_>>()?;
        *self = solved;
        Some(values)
    }

    /// javac's `instantiateAsUninferredVars` for a cycle: a variable whose upper bounds mention
    /// the cycle becomes a fresh type variable, any other the glb of its upper bounds.
    fn uninferred_cycle(
        mut self,
        set: &[usize],
        mut values: Vec<Option<Type>>,
        fresh: bool,
        check: CycleCheck,
    ) -> std::result::Result<(Self, Vec<Option<Type>>), Uninferred> {
        if set.iter().any(|&a| self.vars[a].capture.is_some()) {
            return Err(Uninferred::Other);
        }
        let node = check != CycleCheck::BoundsOnly;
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
                self.upper_glb(upper).ok_or(Uninferred::Other)?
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
            let fresh = if node {
                let mut order = if check == CycleCheck::Declared {
                    set.to_vec()
                } else {
                    self.node_order(set)
                };
                order.retain(|a| mentioning.contains(a));
                self.fresh_variables_checked(&order, true)
            } else {
                self.fresh_variables_checked(&mentioning, false)
            };
            self.fresh_prefix = prefix;
            for ((&a, lower), eq) in mentioning.iter().zip(saved_lower).zip(saved_eq) {
                self.vars[a].lower = lower;
                self.vars[a].eq = eq;
            }
            let fresh =
                fresh.map_err(|failed| match failed {
                    Some(a) => Uninferred::Upper((a, None)),
                    None => Uninferred::Other,
                })?;
            let order: Vec<usize> = fresh.iter().map(|(b, _)| *b).collect();
            for (b, t) in fresh {
                values[b] = Some(t.clone());
                self.vars[b].eq.push(t);
            }
            if node && let Some(a) = self.stale_closure(set, &order, &values, check) {
                // javac's `substBounds` adds a bound that mentions the variable in front.
                let mut bounds = self.vars[a].upper.to_vec();
                let mut node = set.to_vec();
                node.sort_unstable();
                for v in node {
                    let mut one = vec![None; self.vars.len()];
                    one[v].clone_from(&values[v]);
                    let (dependent, mut rest): (Vec<_>, Vec<_>) = bounds.into_iter().partition(|t| {
                        let mut found = false;
                        visit(t, &mut |i| found |= i == v);
                        found
                    });
                    for t in &dependent {
                        let t = substitute(t, &one);
                        if !rest.contains(&t) {
                            rest.insert(0, t);
                        }
                    }
                    bounds = rest;
                }
                return Err(Uninferred::Upper((a, Some(bounds))));
            }
        }
        // javac's incorporation checks a fresh variable against its proper lower bounds in the
        // order of the inference context.
        if self.first_lower {
            let mut fresh = mentioning.clone();
            fresh.sort_unstable();
            for a in fresh {
                let value = values[a].clone().ok_or(Uninferred::Other)?;
                let lower = self.vars[a].lower.iter().find(|l| proper(l) && self.clone().subtype(l, &value).is_err());
                if let Some(l) = lower {
                    return Err(Uninferred::Lower(a, l.clone(), value));
                }
            }
        }
        // javac checks the variables of a merged graph node in reverse discovery order.
        for &a in set.iter().rev() {
            let value = values[a].clone().ok_or(Uninferred::Other)?;
            // javac makes the nested variable fresh as well, and its proper lower bound fails.
            if let Some(l) = self.nested_variables.iter().find(|l| self.vars[a].lower.contains(l)) {
                return Err(Uninferred::Lower(a, l.clone(), value));
            }
            let lower: Vec<Type> = self.vars[a].lower.iter().cloned().collect();
            for l in lower {
                if self.subtype(&substitute(&l, &values), &value).is_err() {
                    if proper(&l) && mentioning.contains(&a) {
                        return Err(Uninferred::Lower(a, l, value));
                    }
                    return Err(Uninferred::Other);
                }
            }
            let eq: Vec<Type> = self.vars[a].eq.iter().map(|e| substitute(e, &values)).collect();
            if eq.iter().any(|e| *e != value && self.equal(e, &value).is_err()) {
                let rest = eq.into_iter().filter(|e| *e != value);
                // A recursive variable has got its own instantiation back from the other ones.
                let own = self.vars[a].recursive_upper(a).then(|| value.clone());
                let bounds = own.into_iter().chain(rest).collect();
                return Err(Uninferred::Eq(value, bounds));
            }
        }
        if node {
            // javac's incorporation also checks a fresh variable against its upper bounds,
            // with `isSubtypeUnchecked`.
            for &a in &mentioning {
                let value = values[a].clone().ok_or(Uninferred::Other)?;
                let upper: Vec<Type> = self.vars[a].upper.iter().cloned().collect();
                for u in upper {
                    let u = substitute(&u, &values);
                    let sup = u.class_name().and_then(|name| self.supertype(&value, &name));
                    // javac's `asSuper` takes the first bound of an intersection that has the class.
                    let first = sup.as_ref().filter(|_| self.strict_nodes && !matches!(u, Type::Variable(..))).unwrap_or(&value).clone();
                    if self.subtype(&first, &u).is_err() {
                        if !matches!(sup, Some(Type::Object(_))) {
                            return Err(Uninferred::Other);
                        }
                    }
                }
            }
        }
        // Beside another declared bound, javac rejects a second instantiation of the recursive one.
        if self.strict_nodes && mentioning.iter().any(|&a| self.repeated_recursive_bound(a)) {
            return Err(Uninferred::Other);
        }
        if self.upper_glb_violation(&values, false).is_some() {
            return Err(Uninferred::Other);
        }
        Ok((self, values))
    }

    fn repeated_recursive_bound(&self, a: usize) -> bool {
        let var = &self.vars[a];
        let declared = || var.upper.iter().take(var.declared_upper_count).filter(|t| !is_object(t));
        declared().count() > 1
            && declared().filter(|t| !proper(t)).any(|t| {
                var.upper.iter().skip(var.declared_upper_count)
                    .any(|u| proper(u) && matches!((t, u), (Type::Parameterized(a, _), Type::Parameterized(b, _)) if a == b))
            })
    }

    /// A variable whose upper bounds have no glb in javac, as one of them is a fresh variable `b`
    /// whose own bound was pending when that of `a` was made. `Types.closure` caches the
    /// supertypes `b` had then, among them another inference variable of the node, which is a
    /// second class beside `b`. `order` is the reverse of the order javac makes the bounds in.
    fn stale_closure(
        &self,
        node: &[usize],
        order: &[usize],
        values: &[Option<Type>],
        mode: CycleCheck,
    ) -> Option<usize> {
        let mut solver = self.clone();
        let check = |(i, &a): (usize, &usize)| {
            let uppers = &self.vars[a].upper;
            uppers
                .iter()
                .filter_map(ivar)
                .filter(|b| order[..i].contains(b))
                .filter(|&b| {
                    let supers = self.vars[b].upper.iter().filter_map(ivar);
                    supers.into_iter().any(|g| g != b && node.contains(&g))
                })
                .any(|b| {
                    // Only the first of several variables is a superclass of `b`, and the pending
                    // bound does not imply one that mentions a fresh variable.
                    let mut others = self.vars[b].upper.iter().filter_map(ivar).filter(|g| *g != b);
                    let split = others.next().is_some_and(|g| others.any(|h| h != g));
                    if split && uppers.iter().any(|u| !is_object(u) && ivar(u).is_none() && !proper(u)) {
                        return true;
                    }
                    let fresh = substitute(&inference(b), values);
                    // A variable that is not the superclass of `b` stays a class in the closure,
                    // and a bound that mentions the node never is the pending one of `b`.
                    let superclass = self.vars[b].upper.iter().rev().find(|t| !is_object(t));
                    if self.strict_nodes && superclass.is_some_and(|t| ivar(t).is_none()) {
                        let mentions = |u: &Type| {
                            let mut found = false;
                            visit(u, &mut |i| found |= node.contains(&i));
                            found && ivar(u).is_none()
                        };
                        if uppers.iter().any(mentions) {
                            return true;
                        }
                    }
                    uppers.iter().any(|u| {
                        let u = substitute(u, values);
                        solver.subtype(&fresh, &u).is_err() && solver.subtype(&u, &fresh).is_err()
                    })
                })
                .then_some(a)
        };
        let mut iter = order.iter().enumerate();
        if mode == CycleCheck::ExactReference {
            iter.find_map(check)
        } else {
            iter.rev().find_map(check)
        }
    }

    /// The discovery order of javac's dependency graph over `set`, whose reverse is the order
    /// of a merged node.
    fn node_order(&self, set: &[usize]) -> Vec<usize> {
        let mut sorted = set.to_vec();
        sorted.sort_unstable();
        let edges = self.node_edges(&sorted);
        let mut seen = vec![false; self.vars.len()];
        let mut order = Vec::with_capacity(sorted.len());
        for &v in &sorted {
            if !seen[v] {
                discover(v, &edges, &mut seen, &mut order);
            }
        }
        order
    }

    /// `node_edge` for all variables of `set`: those each one depends on, in the order of `set`.
    fn node_edges(&self, set: &[usize]) -> Vec<Vec<usize>> {
        let mut position = vec![None; self.vars.len()];
        for (i, &v) in set.iter().enumerate() {
            position[v].get_or_insert(i);
        }
        let mut edges = vec![vec![]; self.vars.len()];
        for &v in set {
            let var = &self.vars[v];
            for t in var.eq.iter().chain(&var.upper).chain(&var.lower) {
                visit(t, &mut |n| edges[v].push(n));
                if let Some(sources) = ivar(t).and_then(|n| edges.get_mut(n)) {
                    sources.push(v);
                }
            }
        }
        for list in &mut edges {
            list.retain(|&n| matches!(position.get(n), Some(Some(_))));
            list.sort_unstable_by_key(|&n| position[n]);
            list.dedup();
        }
        edges
    }

    /// The variables of `set` in the same node of javac's dependency graph as `a`.
    fn merged_node(&self, a: usize, set: &[usize]) -> Vec<usize> {
        let edges = if set.contains(&a) {
            self.node_edges(set)
        } else {
            self.node_edges(&[set, &[a]].concat())
        };
        let mut seen = vec![false; self.vars.len()];
        let mut node = vec![];
        discover(a, &edges, &mut seen, &mut node);
        let mut sources = vec![vec![]; self.vars.len()];
        for &v in &node {
            for &n in &edges[v] {
                sources[n].push(v);
            }
        }
        let mut dependent = vec![false; self.vars.len()];
        discover(a, &sources, &mut dependent, &mut vec![]);
        node.retain(|&b| dependent[b]);
        node
    }

    /// A node of javac's dependency graph that depends on no other, reached from `a`.
    fn leaf_node(&self, a: usize, set: &[usize]) -> Vec<usize> {
        let edges = self.node_edges(set);
        let reach = |v: usize| {
            let mut order = vec![];
            discover(v, &edges, &mut vec![false; self.vars.len()], &mut order);
            order
        };
        let mut node = reach(a);
        while let Some(next) = node.iter().map(|&n| reach(n)).find(|r| r.len() < node.len()) {
            node = next;
        }
        node
    }

    /// The node javac solves first: the first strongly connected component Tarjan's algorithm
    /// completes from the first variable of `set`, which depends on no other.
    fn first_leaf(&self, set: &[usize]) -> Vec<usize> {
        self.first_leaf_by(set, |_| true)
    }

    /// `symmetric`: whether javac records the bounds of a variable on the variables they name.
    fn first_leaf_by(&self, set: &[usize], symmetric: impl Fn(&Var) -> bool) -> Vec<usize> {
        let mut edges = vec![vec![]; self.vars.len()];
        for &v in set {
            let var = &self.vars[v];
            for t in var.eq.iter().chain(&var.upper).chain(&var.lower) {
                visit(t, &mut |i| edges[v].push(i));
                if let Some(i) = ivar(t) && i < edges.len() && symmetric(var) && symmetric(&self.vars[i]) {
                    edges[i].push(v);
                }
            }
        }
        let mut index = vec![None; self.vars.len()];
        for (i, v) in index.iter_mut().enumerate() {
            if !set.contains(&i) {
                *v = Some(usize::MAX);
            }
        }
        // (variable, next edge, lowest index reached)
        let mut path = vec![(set[0], 0, 0)];
        let mut order = vec![set[0]];
        index[set[0]] = Some(0);
        while let Some((v, next, low)) = path.last_mut() {
            if let Some(&n) = edges[*v].get(*next) {
                *next += 1;
                match index.get(n) {
                    Some(None) => {
                        index[n] = Some(order.len());
                        path.push((n, 0, order.len()));
                        order.push(n);
                    }
                    Some(Some(seen)) => *low = (*low).min(*seen),
                    None => {}
                }
                continue;
            }
            let (v, low) = (*v, *low);
            let own = index[v].unwrap();
            if low == own {
                return set.iter().copied().filter(|a| order[own..].contains(a)).collect();
            }
            path.pop();
            if let Some((_, _, parent)) = path.last_mut() {
                *parent = (*parent).min(low);
            }
        }
        set.to_vec()
    }

    /// Whether `v` depends on `n` in javac's dependency graph.
    fn node_edge(&self, v: usize, n: usize) -> bool {
        let (from, to) = (&self.vars[v], &self.vars[n]);
        let mut depends = false;
        for t in from.eq.iter().chain(&from.upper).chain(&from.lower) {
            visit(t, &mut |i| depends |= i == n);
        }
        // javac records a bound between two variables on both of them.
        depends
            || to
                .eq
                .iter()
                .chain(&to.upper)
                .chain(&to.lower)
                .any(|t| ivar(t) == Some(v))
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
        self.fresh_variables_checked(set, false).ok()
    }

    // For Y extends X, incorporation copies the target class from X to Y.
    // If X extends Self<X> and the target has no Self supertype, the
    // target is already part of the pending intersection for X. It is
    // not a second, independent class bound on Y. The same holds where
    // another call makes Y a subtype of X. A shared supertype still needs
    // its type arguments checked, as in ArrayList<?> and Collection<X>.
    fn inherits_target_class(&self, parent: usize, target: &Type) -> bool {
        let Some(name) = target.declared_name() else { return false };
        let var = &self.vars[parent];
        proper(target) && var.recursive_upper(parent)
            && var.upper.iter().skip(var.declared_upper_count).any(|t| t == target)
            && var.upper.iter().take(var.declared_upper_count).all(|u| {
                u.declared_name().is_some_and(|n| !self.classes.is_subtype(name, n).unwrap_or(true))
            })
    }

    /// `fresh_variables`, failing with the variable whose bound has no glb.
    fn fresh_variables_checked(
        &self,
        set: &[usize],
        node: bool,
    ) -> std::result::Result<Vec<(usize, Type)>, Option<usize>> {
        let prefix = self.fresh_prefix.as_deref().ok_or(None)?;
        if set.iter().any(|&a| {
            let var = &self.vars[a];
            !var.eq.is_empty() || !var.lower.is_empty() || var.capture.is_some()
        }) {
            return Err(None);
        }
        let name = |a: usize| format!("{prefix}{a}.{}", self.vars[a].name);
        // A fresh variable of another call with the same name would become its own bound.
        if set.iter().any(|&a| {
            let own = name(a);
            self.vars[a]
                .upper
                .iter()
                .any(|u| matches!(u, Type::Variable(n, _) if **n == *own))
        }) {
            return Err(None);
        }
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
        let mut complete = vec![];
        let mut fresh = set
            .iter()
            .zip(links)
            .rev()
            .map(|(&a, link)| {
                let bounds = &self.vars[a].upper;
                let upper: Vec<Type> = bounds
                    .iter()
                    .map(|u| substitute(u, &inner))
                    .collect();
                if !upper.iter().all(proper) {
                    return Err(None);
                }
                // javac's glb knows nothing of a variable of the node whose own bound is
                // pending: beside it, another such variable or a class has no glb.
                let pending = |t: &Type| {
                    matches!(t, Type::Variable(n, _) if set.iter().any(|&b| {
                        b != a && !complete.contains(&b) && **n == *name(b)
                    }))
                };
                let mut classes: Vec<&Type> = vec![];
                for t in &upper {
                    let class = pending(t)
                        || !is_object(t)
                            && t.class_name()
                                .and_then(|n| self.classes.get(&n).ok())
                                .is_some_and(|c| c.flags & crate::syntax::INTERFACE == 0);
                    if class && !classes.contains(&t) {
                        classes.push(t);
                    }
                }
                if node && self.recorded.is_some() {
                    // javac compares a pending variable by the newest of its bounds. The closure of
                    // another type has that variable's other bounds too, variables among them.
                    let parents = || bounds.iter().filter_map(ivar)
                        .filter(|&p| p != a && set.contains(&p) && !complete.contains(&p));
                    let newest = |p: usize| self.vars[p].upper.iter().next_back();
                    let inherited = |t: &Type| parents().filter_map(newest)
                        .any(|u| proper(u) && self.assignable(u, t));
                    classes.retain(|t| pending(t) || !inherited(t));
                    if parents().any(|p| self.vars[p].upper.iter().filter_map(ivar)
                            .any(|b| self.declared_parent(p) == Some(b) || newest(p).and_then(ivar) != Some(b)))
                        && upper.iter().any(|t| !is_object(t) && !matches!(t, Type::Variable(..)) && !inherited(t))
                    {
                        return Err(Some(a));
                    }
                }
                if node && classes.len() > 1 && classes.iter().any(|t| pending(t)) {
                    let inherited = classes.len() == 2 && self.vars[a].upper.iter().filter_map(ivar).any(|p| {
                        p != a && (!self.diamond_argument || self.declared_parent(a) == Some(p))
                            && set.contains(&p) && !complete.contains(&p)
                            && classes.iter().any(|t| self.inherits_target_class(p, t))
                    });
                    if !inherited { return Err(Some(a)); }
                }
                // Nor does it see that the pending bound implies the others, so the bound is an
                // intersection that starts with a type variable.
                let beside_pending = classes.len() > 1 && classes.iter().any(|t| pending(t));
                let interfaces: Vec<Type> = upper.iter().filter(|t| {
                    beside_pending && !is_object(t) && !classes.contains(t)
                }).cloned().collect();
                complete.push(a);
                // A bound that another variable of the node has too adds nothing beside it.
                let repeated = |u: &Type| {
                    ivar(u).is_none()
                        && bounds.iter().filter_map(ivar)
                            .any(|b| b != a && set.contains(&b) && self.vars[b].upper.contains(u))
                };
                let upper: Vec<Type> =
                    bounds.iter().zip(upper).filter(|(u, _)| !repeated(u)).map(|(_, u)| u).collect();
                let upper = if upper.is_empty() {
                    object()
                } else {
                    self.upper_glb(upper).ok_or(Some(a))?
                };
                let upper = if interfaces.is_empty() || !matches!(upper, Type::Variable(..)) {
                    upper
                } else {
                    Type::Intersection(std::iter::once(upper).chain(interfaces).collect())
                };
                // Substitution can expose an older fresh variable of the
                // same name inside the merged intersection. Completing the
                // link would turn that bound into a direct cycle.
                let own = name(a);
                let same = |t: &Type| matches!(t, Type::Variable(n, _) if **n == *own);
                if same(&upper) || matches!(&upper, Type::Intersection(bs) if bs.iter().any(same)) {
                    return Err(None);
                }
                Ok((
                    a,
                    Type::Variable(
                        own.into(),
                        crate::syntax::VariableBound::complete(upper, Some(link)),
                    ),
                ))
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        fresh.reverse();
        crate::syntax::VariableBound::group(fresh.iter_mut().filter_map(|(_, t)| match t {
            Type::Variable(_, bound) if set.len() > 1 => Some(bound),
            _ => None,
        }));
        Ok(fresh)
    }

    pub(super) fn apply(t: &Type, values: &[Type]) -> Type {
        crate::syntax::map_inference(t, &mut |index| values.get(index as usize).cloned())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CycleCheck {
    BoundsOnly,
    Merged,
    /// Declaration-only applicability supplies the full discovery order.
    Declared,
    /// Exact reference applicability checks lifted inputs in discovery order.
    ExactReference,
}

struct ThrowsCycle {
    set: Vec<usize>,
    exception: usize,
    check: CycleCheck,
    coupled: bool,
}

/// A solver with the instantiations so far and the variables left.
type State<S> = (S, Vec<Option<Type>>, Vec<usize>);

/// The state before the dependency cycle of the given variable was instantiated.
type Started<S> = (usize, State<S>);

/// A variable whose upper bounds have no glb, with the bounds if substitution changed them.
type NoGlb = (usize, Option<Vec<Type>>);

/// Variable index, proper lower bound and incompatible fresh instantiation.
type LowerConflict = (usize, Type, Type);

enum ResolutionTrace<'a> {
    Lower(&'a mut Option<LowerConflict>),
    PendingArray(&'a mut bool),
}

/// Why `uninferred_cycle` failed.
pub(super) enum Uninferred {
    Other,
    /// An instantiation that fails an equality bound, with all its equality bounds.
    Eq(Type, Vec<Type>),
    Upper(NoGlb),
    /// A fresh variable that cannot accept a proper lower bound.
    Lower(usize, Type, Type),
}

#[test]
fn cached_dependency_expires_on_resolution_or_bound_changes() {
    let mut var = SharedVar::default();
    var.upper.push(object());
    var.lower.push(inference(1));
    let dep = SingleDependency::new(&var).unwrap();
    assert!(dep.still_pending(&var, &[Some(object()), None]));
    assert!(!dep.still_pending(&var, &[None, Some(object())]));

    let mut branch = var.clone();
    branch.eq.push(inference(0));
    assert!(!dep.still_pending(&branch, &[Some(object()), None]));
    assert!(SingleDependency::new(&branch).is_none());
    assert!(dep.still_pending(&var, &[None, None]));
    var.upper.push(inference(0).array_of(1));
    assert!(!dep.still_pending(&var, &[None, None]));
    assert!(SingleDependency::new(&var).is_none());
}
