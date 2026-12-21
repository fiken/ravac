//! Applicability and argument targets for method invocations (JLS 15.12.2, 18.5.1, 18.5.2).

use super::*;
use std::cell::Cell;

/// JLS 18.5.4 uses a fresh instantiation of the second method for each comparison.
pub(in crate::compile) fn more_specific(
    ctx: &Context<'_, '_>,
    receiver: Option<&Type>,
    left: &[Type],
    right: &calls::Candidate<'_>,
    right_params: &[Type],
    expand: bool,
    args: Option<&[Expr]>,
) -> Option<bool> {
    let mut solver = Solver::new(ctx.classes);
    solver.fresh_prefix = Some(super::fresh_prefix("specific."));
    let hidden = types::hidden_parameters(right.owner, right);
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

// An additional argument or a nested callback can still pin a
// dependent result when the lambda is attributed against its target.
fn simple_supplier(ctx: &Context<'_, '_>, lambda: &crate::syntax::Lambda) -> bool {
    specificity::lambda_results(lambda).iter().all(|expr| {
        specificity::all_results(expr, &mut |part| match part {
            Expr::Null => true,
            Expr::Call(_, _, args, None, _) => args.len() == 1 && !ctx.has_nested_callback(part),
            _ => false,
        })
    })
}

fn applicability_solver<'c, 'l, 'e>(classes: &'c Classes<'l>) -> Solver<'c, 'l, 'e> {
    let mut solver = Solver::new(classes);
    solver.jls = true;
    solver.applicability_only = true;
    solver.infer_captures = true;
    solver.fresh_prefix = Some(super::fresh_prefix("applicable."));
    solver
}

impl Solver<'_, '_, '_> {
    pub(super) fn declared_parent(&self, i: usize) -> Option<usize> {
        let var = self.vars.get(i)?;
        var.upper.iter().take(var.declared_upper_count).find_map(ivar)
    }

    // In pick(A<? super T>, X) with X extends T, typing pick(a, id(null))
    // can give id(null) the very capture that constrains T. Keep it as the
    // lower bound of X. Widening it to its upper bound loses that identity.
    fn sibling_capture(
        &self, capture: &Type, var: usize, actual: &[Type], params: &[Type],
        source: Option<(&Context<'_, '_>, &Expr)>,
    ) -> bool {
        actual.iter().zip(params).any(|(arg, param)| {
            let (Type::Parameterized(n, args), Type::Parameterized(m, bounds)) = (arg, param) else {
                return false;
            };
            n == m && args.iter().zip(bounds).any(|(arg, bound)| {
                // Function<S, R> can pin R to a capture that also targets
                // a nested invocation. Preserve it only when every non-null
                // arm is a poly call. A standalone value contributes its
                // upper bound even when it has the same capture.
                if arg == capture && ivar(bound) == Some(var) {
                    return source.is_some_and(|(ctx, expr)| {
                        // A saved argument may already have the capture fixed by a sibling.
                        // Widening it would break that equality even for a valid write.
                        if let Type::Capture(c) = capture
                            && let Type::Super(lower) = &c.wildcard
                            && let Some(input) = ctx.evidence(expr)
                            && ctx.convertible(&input, lower, true).unwrap_or(false)
                        {
                            return true;
                        }
                        let Some(scopes) = BranchScopes::collect(ctx, expr) else { return false };
                        scopes.all_results(ctx, expr, &mut |part| {
                            matches!(part, Expr::Null)
                                || matches!(part, Expr::Call(..))
                                    && scopes.with_scope(ctx, part, |ctx| poly_argument(ctx, part))
                        })
                    });
                }
                let Type::Super(t) = bound else { return false };
                let Some(parent) = ivar(t) else { return false };
                // A saved branch can have the inferred type ? super CAP,
                // or a capture of it, instead of CAP itself.
                let wildcard = match arg {
                    Type::Capture(c) => &c.wildcard,
                    _ => arg,
                };
                if arg != capture && !matches!(wildcard, Type::Super(x) if x.as_ref() == capture) {
                    return false;
                }
                std::iter::successors(Some(var), |&i| self.declared_parent(i))
                    .take(self.vars.len())
                    .any(|i| i == parent)
            })
        })
    }

    // A null arm adds no constraints to a reference target. Inspect the
    // other arm after reducing both, so scoped pattern bindings are kept.
    fn supplier_output(
        &self,
        ctx: &Context<'_, '_>,
        mut arg: &Expr,
        result: Option<usize>,
        target: &Type,
    ) -> Option<(usize, usize)> {
        if result.is_none() && !matches!(arg, Expr::Conditional(..)) {
            return None;
        }
        while let Expr::Conditional(_, yes, no, _) = arg {
            arg = match (&**yes, &**no) {
                (Expr::Null, other) | (other, Expr::Null) => other,
                _ => return None,
            };
        }
        let Expr::Call(_, _, args, None, _) = arg else { return None; };
        let mut callbacks = args.iter().filter(|a| poly(a));
        let Expr::Lambda(lambda) = callbacks.next()? else { return None; };
        if !lambda.params.is_empty() || callbacks.next().is_some() {
            return None;
        }
        // A conditional has no lifted result of its own. Find its arm's
        // result by the target propagated to U extends T.
        let r = result.or_else(|| {
            // A target can also reach U's children. None of them is
            // declared directly below an unbounded variable.
            let mut results = self.vars.iter().enumerate().filter(|(i, v)| {
                !v.lower.is_empty() && v.upper.contains(target)
                    && self.declared_parent(*i).is_some_and(|t| {
                        self.vars[t].upper.iter().all(is_object)
                    })
            });
            let (i, _) = results.next()?;
            results.next().is_none().then_some(i)
        })?;
        let t = self.declared_parent(r)?;
        if !self.vars[r].eq.is_empty() || !self.vars[t].eq.is_empty()
            || !self.vars[t].upper.iter().all(is_object)
        {
            return None;
        }
        // Existing upper bounds may coincide with the new target.
        // Inspect the cached lifted call before the target was added.
        if matches!(target, Type::Array(..)) {
            let mut probe = applicability_solver(ctx.classes);
            let i = ivar(&probe.lift_call(ctx, arg)?)?;
            let var = &probe.vars[i];
            if var.upper.len() != var.declared_upper_count {
                return None;
            }
        }
        // With a conditional argument, a nested callback can still
        // constrain the arm's result when its body is checked.
        Some((t, self.shared_output(r, 0, true, || simple_supplier(ctx, lambda))
            .or_else(|| self.free_supplier_result(r, r + 1).filter(|_| {
                result.is_some() || !specificity::lambda_results(lambda).iter()
                    .any(|expr| ctx.has_nested_callback(expr))
            }))?))
    }

    // An independent result Y from <X,Y> Y consume(X x) is constrained
    // by the target of the supplier, even if X has recursive bounds.
    fn free_supplier_result(&self, result: usize, start: usize) -> Option<usize> {
        let lower = &self.vars[result].lower;
        if lower.len() != 1 || !self.unbounded_lower(result, start) {
            return None;
        }
        let y = lower.first().and_then(ivar)?;
        let var = &self.vars[y];
        // Bounds inferred from the arguments of the inner invocation
        // precede its link to the supplier. A later target may duplicate
        // such a bound without making the result independent.
        if !var.eq.is_empty() || !var.upper.iter()
            .take_while(|t| ivar(t) != Some(result)).all(is_object)
        {
            return None;
        }
        Some(y)
    }

    // Neither a null result nor fwd(null) for <X,Y extends X> X fwd(X)
    // supplies a concrete lower bound. In the latter case the two
    // lifted variables are related only by the declaration.
    fn empty_supplier_result(&self, result: usize, start: usize) -> Option<usize> {
        let lower = &self.vars[result].lower;
        if lower.is_empty() { return Some(result); }
        if lower.len() != 2 { return None; }
        lower.iter().filter_map(ivar).find(|&x| {
            let v = &self.vars[x];
            x >= start && v.eq.is_empty() && v.lower.len() == 1
                && v.upper.iter().take(v.declared_upper_count).all(is_object)
                && v.lower.iter().all(|l| lower.contains(l)
                    && ivar(l).is_some_and(|i| self.declared_parent(i) == Some(x)
                        && self.vars[i].lower.is_empty() && self.vars[i].eq.is_empty()))
        })
    }

    // A result Y extends X from low(X x) may flow to U extends T
    // through a supplier, and from there directly to the outer result.
    // The arguments constrain X and T independently, not Y. Keep any
    // additional lifted constraints for ordinary inference.
    fn shared_output(
        &self,
        result: usize,
        first: usize,
        supplier: bool,
        open: impl Fn() -> bool,
    ) -> Option<usize> {
        self.vars[result].lower.iter().filter_map(ivar).find(|&y| {
            let output = &self.vars[y];
            if !output.lower.is_empty() || !output.eq.is_empty() {
                return false;
            }
            let Some(x) = self.declared_parent(y) else { return false; };
            let input = &self.vars[x];
            if x < first || !input.upper.iter().all(is_object)
                || !(input.lower.len() == 2 && input.lower.iter().any(proper)
                    || supplier && input.eq.iter().all(is_object) && input.lower.len() <= 2
                        && input.lower.iter().all(|l| ivar(l).is_some_and(|i| self.vars[i].lower.is_empty())) && open()
                        // An earlier bound, e.g. from Class<? super Y>,
                        // constrains Y before it reaches the supplier.
                        && output.upper.get(output.declared_upper_count).and_then(ivar) == Some(result))
                || !input.lower.contains(&inference(y))
            {
                return false;
            }
            output.upper.iter().filter_map(ivar).any(|u| {
                let Some(t) = self.declared_parent(u) else { return false; };
                let link = &self.vars[u];
                let root = &self.vars[t];
                let independent = supplier && u == result && root.eq.is_empty();
                t != x && root.upper.iter().all(is_object)
                    && (u == result || link.upper.contains(&inference(result)))
                    && link.upper.iter().filter_map(ivar).all(|i| i == t || i == result)
                    && link.lower.iter().all(|b| ivar(b).is_some_and(|i| i == y
                        || self.declared_parent(i) == Some(u) && self.vars[i].lower.is_empty()))
                    && root.lower.iter().all(|b| match b {
                        Type::Variable(n, _) => independent || !n.starts_with(crate::syntax::FRESH_VARIABLE),
                        _ => ivar(b).is_none_or(|i| i == u || link.lower.contains(b)
                            || independent && self.vars[i].lower.is_empty() && self.vars[i].eq.is_empty()),
                    })
            })
        })
    }

    // A callback may supply the only lower bound for its result U extends T.
    // The unconstrained variable in that bound must see the overload target
    // before T is instantiated from an earlier argument.
    fn unbounded_lower(&self, result: usize, start: usize) -> bool {
        self.vars[result].lower.iter().filter_map(ivar).any(|i| {
            let v = &self.vars[i];
            i >= start && v.lower.is_empty() && v.declared_upper_count > 0
                && v.upper.iter().take(v.declared_upper_count).all(is_object)
        })
    }

    // In <X, Y extends X, Z extends Y> X thru(X x), both dependent
    // variables reach the callback result through X. Require a single
    // result with this shape: two arms of a conditional may contribute
    // unrelated variables with dependent bounds.
    fn dependent_output(&self, r: usize) -> bool {
        let lower = &self.vars[r].lower;
        if lower.len() < 3 {
            return false;
        }
        let root = lower.iter().filter_map(ivar).find(|&i| {
            self.vars[i].lower.len() + 1 == lower.len()
        });
        let Some(root) = root else { return false };
        let mut children = 0;
        for ty in lower.iter() {
            let Some(i) = ivar(ty).filter(|&i| i > r) else { return false };
            if let Some(parent) = self.declared_parent(i) {
                if parent == root || self.declared_parent(parent) == Some(root) {
                    children += 1;
                }
            } else if !self.vars[i].upper.iter().take(self.vars[i].declared_upper_count).all(is_object) {
                return false;
            }
        }
        children >= 2
    }

    // A nested field(x) used as Field<? super A> contributes A <: X
    // and x <: X. If a separate generic argument can take A's target,
    // resolve it before picking X from x alone. Otherwise the two
    // concrete types can appear to need a common subtype.
    fn open_lower_with_sibling(&self, a: usize, start: usize) -> bool {
        let var = &self.vars[a];
        if self.vars.len() != start + 2 || var.lower.len() != 1 || !var.eq.is_empty()
            || !var.upper.iter().take(var.declared_upper_count).all(is_object)
            || !self.unbounded_lower(a, start)
        {
            return false;
        }
        let inferred = var.upper.iter().skip(var.declared_upper_count);
        let upper = inferred.clone().filter_map(ivar).find(|&i| i >= start);
        let mut concrete = inferred.filter(|t| proper(t) && !is_object(t));
        matches!(concrete.next(), Some(Type::Object(_) | Type::Variable(..)))
            && concrete.next().is_none()
            && upper.is_some_and(|i| {
                let input = &self.vars[i];
                input.upper.iter().all(is_object) && input.lower.iter().any(proper)
            })
    }

    fn independent_input(&self, params: &[Type], result: &Type) -> bool {
        self.vars.len() == 2 && matches!(params, [p] if ivar(p) == Some(0))
            && ivar(result) == Some(1) && self.vars.iter().all(|v| v.upper.iter().all(is_object))
    }

    // A proper result and a factory with a declared class bound can
    // require a common supertype wider than the proper result alone.
    fn mixed_branch_bounds(&self) -> bool {
        let input = &self.vars[0];
        input.eq.is_empty() && input.upper.iter().all(is_object)
            && input.lower.iter().any(proper)
            && input.lower.iter().filter_map(ivar).any(|i| {
                let v = &self.vars[i];
                v.lower.is_empty() && v.eq.is_empty() && v.upper.iter().take(v.declared_upper_count)
                    .any(|b| !is_object(b) && b.declared_name().is_some_and(|name| {
                        self.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0)
                    }))
            })
    }

    // An interface bound on the overload's own type parameter still
    // permits an intersection with the recursive input. A class bound
    // must be checked before selecting the more specific overload.
    fn callback_site(&self, own: usize, formal: &Type) -> ChainSite<'static> {
        if let Some(i) = ivar(formal).filter(|&i| i < own)
            && let Some(name) = self.vars[i].upper.first().and_then(Type::declared_name)
            && self.classes.get(name).is_ok_and(|c| c.flags & INTERFACE != 0)
        {
            ChainSite::InterfaceVariable
        } else {
            ChainSite::Ordinary
        }
    }

    // A lifted recursive argument X can constrain V <: U <: T even
    // without a lambda. A concrete lower bound on X or T already guides
    // resolution. If javac resolves V before U, an interface target can
    // still form an intersection with the recursive bound.
    fn open_recursive_chain(&self, v: usize, target: &Type) -> bool {
        let Some(u) = self.declared_parent(v) else { return false };
        let Some(t) = self.declared_parent(u) else { return false };
        let root = &self.vars[t];
        (u < v || !target.declared_name().is_some_and(|name| {
            self.classes.get(name).is_ok_and(|c| c.flags & INTERFACE != 0)
        }))
            && !root.lower.iter().chain(&root.eq).any(proper)
            && root.lower.iter().filter_map(ivar).any(|x| {
                let input = &self.vars[x];
                input.recursive_upper(x) && input.eq.is_empty() && input.lower.is_empty()
            })
            && self.dependent_chain(Some(v))
    }

    // The lifted argument X extends F<X> constrains T. If V extends U
    // extends T, and the outer overload supplies a target for V, all
    // four variables must admit fresh bounds before checking the callback.
    fn dependent_chain(&self, result: Option<usize>) -> bool {
        self.vars.iter().enumerate().any(|(i, var)| {
            if var.has_upper_target() && var.lower.is_empty()
                && let Some(mid) = self.declared_parent(i)
                // A chain such as Z extends Y extends X can also come from
                // a nested callback result. Its bounds already flow into the
                // invocation result and do not constrain the callback input.
                && result.is_none_or(|r| !self.vars[r].lower.contains(&inference(i)))
                // An independent, unbounded callback result may also
                // flow into the intermediate variable. A concrete upper
                // bound there still needs ordinary resolution.
                && self.vars[mid].lower.iter().all(|b| ivar(b).is_some_and(|j| {
                    j == i || self.vars[j].upper.iter().all(|u| ivar(u).is_some() || is_object(u))
                }))
                && let Some(input) = self.declared_parent(mid)
            {
                return self.vars[input].lower.iter().filter_map(ivar)
                    .any(|x| self.vars[x].recursive_upper(x))
                    || mid < i && self.recursive_callback_input(mid, i + 1);
            }
            false
        })
    }

    // For () -> low(recursive()), the output Y extends X shares X
    // with the recursive argument. An additional concrete constraint on
    // X or its input fixes that variable before fresh bounds are needed.
    pub(super) fn recursive_callback_input(&self, result: usize, start: usize) -> bool {
        self.vars[result].lower.iter().filter_map(ivar).any(|output| {
            if output < start || !self.vars[output].lower.is_empty() {
                return false;
            }
            let Some(parent) = self.declared_parent(output) else { return false; };
            let bounds = &self.vars[parent];
            parent >= start && bounds.eq.is_empty() && !bounds.lower.iter().any(proper)
                && bounds.lower.iter().filter_map(ivar).any(|x| {
                    let v = &self.vars[x];
                    x >= start && v.lower.is_empty() && v.eq.is_empty() && v.recursive_upper(x)
                        && !self.vars[result].lower.contains(&inference(x))
                })
        })
    }

    // In <X,Y extends X> Y low(X arg), X may be a common supertype of
    // the callback result Y and a recursive variable contributed by arg.
    // X itself does not have to be a subtype of the result.
    fn separate_output(&self, result: usize, output: usize) -> bool {
        self.vars[output].lower.is_empty()
            && self.vars[result].lower.contains(&inference(output))
    }

    fn separate_input(&self, result: usize, input: usize, start: usize) -> bool {
        !self.vars[result].lower.contains(&inference(input))
            && self.vars[input].upper.iter().filter_map(ivar).any(|parent| {
                parent >= start && self.vars[parent].lower.iter().filter_map(ivar).any(|output| {
                    self.declared_parent(output) == Some(parent)
                        && self.separate_output(result, output)
                })
            })
    }

    // A recursive result fixed by equality, an already lifted variable
    // without its declaration, or a narrower class bound still needs
    // the ordinary applicability check against the callback input.
    fn fixed_callback_result(&self, start: usize, target: &Type, result: Option<usize>) -> bool {
        self.vars.iter_from(start).enumerate().any(|(i, var)| {
            var.declared_upper_count == 0
                || var.recursive_upper(start + i) && var.eq.iter().any(proper)
                || var.upper.iter().take(var.declared_upper_count).any(|bound| {
                    matches!(bound, Type::Object(name) if !is_object(bound)
                        && self.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0)
                        && !self.assignable(target, bound)
                        && !result.is_some_and(|r| var.recursive_upper(start + i)
                            && self.separate_input(r, start + i, start)))
                })
        })
    }

    // An inherited type or a component of an intersection can impose a
    // second instantiation of the same interface, even for a wildcard.
    fn repeats_bound(
        &self,
        start: usize,
        target: &Type,
        check: impl Fn(usize, &Var, usize, &Type, bool) -> bool,
    ) -> bool {
        let Type::Parameterized(name, _) = target else { return false };
        self.vars.iter_from(start).enumerate().any(|(offset, var)| {
            let declared = var.declared_upper_count;
            var.upper.iter().skip(declared).any(|ty| ty == target)
                && var.upper.iter().take(declared).enumerate().any(|(index, ty)| {
                    matches!(ty, Type::Parameterized(bound, _)
                        if self.classes.is_subtype(name, bound).unwrap_or(false)
                            && check(start + offset, var, index, ty, name == bound))
                })
        })
    }

    // A lifted variable with a recursive interface bound may still
    // acquire a concrete lower bound from a nested invocation.
    fn check_lifted_interface(
        &self, target: &Type, name: &str, var: &Var, index: usize, bound: &Type,
    ) -> bool {
        let Some(owner) = target.declared_name() else { return false };
        if !self.classes.get(owner).is_ok_and(|class| class.flags & INTERFACE != 0) {
            return false;
        }
        if self.classes.get(name).is_ok_and(|class| class.flags & INTERFACE == 0) {
            return true;
        }
        if self.deferred.iter().any(|d| lambda_returns(d.expr, has_implicit_call_result)) {
            return false;
        }
        // An additional upper bound after this interface leaves an
        // intersection to check even without a deferred result.
        if index + 1 < var.declared_upper_count {
            return true;
        }
        self.deferred.iter().any(|d| implicit_lambda(d.expr))
            && (matches!(bound.direct_arguments(), [Type::Super(_)])
                || matches!(target.direct_arguments(), [Type::Extends(upper)]
                    if !self.assignable(bound, upper) && var.upper.iter().take(index).all(|ty| {
                        ty.declared_name().is_some_and(|n| n != name
                            && self.classes.get(n).is_ok_and(|class| class.flags & INTERFACE != 0))
                    })))
    }

    // javac checks the inferred wildcard against an inherited bound.
    // For a lifted result, an intersection can also retain the wildcard
    // instead of the first declared parameterization. A concrete sibling
    // can fix the type before that happens.
    fn incompatible_wildcard(&self, start: usize, target: &Type) -> bool {
        let upper = match target.direct_arguments() {
            [Type::Extends(upper)] if !is_object(upper) => upper.declared_name(),
            _ => None,
        };
        (upper.is_some() || matches!(target, Type::Parameterized(_, args) if args.iter().all(Type::unbounded_wildcard)))
            && self.repeats_bound(start, target, |i, var, index, bound, same| {
                let links = || var.upper.iter().filter_map(ivar);
                if let Some(name) = upper {
                    if !same || links().next().is_none() || !var.recursive_upper(i)
                        || !self.check_lifted_interface(target, name, var, index, bound)
                    {
                        return false;
                    }
                } else if same && (index + 1 == var.declared_upper_count || links().next().is_none()) {
                    return false;
                }
                if !var.eq.is_empty() || !var.lower.is_empty() || self.assignable(target, bound) {
                    return false;
                }
                let mut dependent = false;
                visit(bound, &mut |j| dependent |= j != i);
                if dependent {
                    return false;
                }
                let recursive = var.recursive_upper(i);
                if !same {
                    // An inherited wildcard can lose the declared parameterization.
                    // A subtype that fixes the argument itself, e.g. Child<X>
                    // extends Parent<Child<X>>, needs ordinary bound checking.
                    let Some(parent) = bound.declared_name().and_then(|name| self.supertype(target, name)) else {
                        return false;
                    };
                    let args = parent.direct_arguments();
                    if args.is_empty() || !args.iter().all(Type::unbounded_wildcard) {
                        return false;
                    }
                }
                links().all(|j| {
                    let outer = &self.vars[j];
                    if same && !recursive && (outer.lower.len() != 1
                        || outer.upper.iter().any(|t| ivar(t).is_some()))
                    {
                        return false;
                    }
                    outer.lower.iter().filter(|t| ivar(t).is_none()).all(|t| {
                        let lower = if proper(t) {
                            t.clone()
                        } else {
                            let mut sibling = self.clone();
                            if sibling.resolve_some(&input_variables(std::slice::from_ref(t)), false).is_none() {
                                return false;
                            }
                            sibling.instantiate(t)
                        };
                        let required = crate::syntax::map_inference(bound, &mut |_| Some(lower.clone()));
                        if !self.assignable(&lower, target) { return false; }
                        if !self.assignable(&lower, &required) { return true; }
                        // Comparable<X> fixes X to the sibling's type. With
                        // Comparable<? super X>, X can still acquire additional
                        // interfaces, but its class bound must be compatible.
                        let contravariant = matches!(bound.direct_arguments(), [Type::Super(_)]);
                        same && recursive && var.upper.iter().take(var.declared_upper_count).any(|b| {
                            proper(b) && !self.assignable(&lower, b)
                                && (!contravariant || b.declared_name().is_some_and(|name|
                                    self.classes.get(name).is_ok_and(|class| class.flags & INTERFACE == 0)))
                        })
                    })
                })
            })
    }

    pub(super) fn parameters_more_specific(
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
                !types::signature_subtype(ctx.classes, a, b).unwrap_or(false)
            } else {
                self.subtype(a, b).is_err()
            } {
                return Some(false);
            }
        }
        Some(!self.unchecked && solvable(self))
    }
}

impl Solver<'_, '_, '_> {
    // In <T, U extends T> U m(T, U[]) the second argument can be a
    // fresh variable bounded by U[]. Its array bound does not itself
    // supply a concrete component type. Keep the link to the first
    // argument for the target check, before lifting any nested calls.
    pub(super) fn linked_array_parent(
        &self,
        ctx: &Context<'_, '_>,
        method: &Method,
        result: &Type,
        params: &[Type],
        target: &Type,
        args: &[Expr],
    ) -> Option<usize> {
        if !matches!(target, Type::Object(_)) || is_object(target)
            || method.flags & VARARGS != 0 || self.vars.len() != 2
        {
            return None;
        }
        let [first, Type::Array(component, _)] = params else { return None };
        let r = ivar(result)?;
        let parent = self.declared_parent(r)?;
        if ivar(first) != Some(parent) || ivar(component) != Some(r)
            || self.vars[r].declared_upper_count != 1
            || !self.vars[parent].upper.iter().all(is_object)
            || !matches!(args, [a, Expr::Call(..)] if !a.branches())
            || args.iter().any(|arg| nested_calls(arg, 1))
            // A non-identity invocation can pin the sibling through
            // equality (Class<X>) or combine several lower bounds.
            || matches!(&args[0], Expr::Call(..)) && !identity_method(ctx, &args[0])
        {
            return None;
        }
        Some(parent)
    }
}

// Attribution may already have replaced a conditional's type with
// the invocation target. Recover the caller variable from its only
// non-null arm, just as for a direct argument.
fn variable_branch(ctx: &Context<'_, '_>, arg: &Expr) -> Option<Type> {
    if !matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) {
        return None;
    }
    let part @ Expr::Name(..) = sole_non_null_result(arg)? else { return None };
    BranchScopes::collect(ctx, arg)?.with_scope(ctx, part, |ctx| {
        ctx.evidence(part).filter(|t| matches!(t, Type::Variable(name, _)
            if !name.starts_with(crate::syntax::FRESH_VARIABLE)))
    })
}

// When the concrete siblings of X have a common class incompatible
// with X's declared upper bound, javac rolls back the dependency cycle
// before reifying the varargs array. Do not join X into that class first.
fn conflicting_factory(ctx: &Context<'_, '_>, inputs: &[Expr], actual: &[Type], mut siblings: Vec<Type>) -> bool {
    if actual.len() + siblings.len() < 3 || !inputs.iter().any(|arg| matches!(arg, Expr::Call(..)))
        || !actual.iter().any(|t| matches!(t, Type::Variable(name, _)
            if !name.starts_with(crate::syntax::FRESH_VARIABLE))) {
        return false;
    }
    let mut bounds = Vec::new();
    for (arg, ty) in inputs.iter().zip(actual) {
        if matches!(arg, Expr::Null) { continue; }
        if let Some(t) = variable_branch(ctx, arg) {
            siblings.push(t);
        } else if let Some(s) = factory_variable(ctx, arg, FactoryPosition::BoxedInput) {
            let v = &s.vars[0];
            bounds.extend(v.upper.iter().take(v.declared_upper_count)
                .filter(|t| matches!(t, Type::Object(..)) && !is_object(t)).cloned());
        } else {
            siblings.push(boxed(ty).unwrap_or_else(|| ty.clone()));
        }
    }
    if bounds.is_empty() || siblings.len() < 2 {
        return false;
    }
    let Some(join) = types::common_reference_type(ctx.classes, &siblings) else { return false };
    bounds.into_iter().any(|b| types::glb(ctx.classes, vec![b, join.erased()]).non_error().is_none())
}

fn factory_with_caller_variable(ctx: &Context<'_, '_>, inputs: &[Expr], actual: &[Type]) -> bool {
    if !inputs.iter().any(|arg| matches!(arg, Expr::Call(..)))
        || !(actual.iter().any(|t| matches!(t, Type::Variable(..)))
            || inputs.iter().any(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_))))
    {
        return false;
    }
    let mut caller = false;
    let mut factory = false;
    for (arg, ty) in inputs.iter().zip(actual) {
        if let Type::Variable(name, _) = ty {
            caller |= !name.starts_with(crate::syntax::FRESH_VARIABLE);
        } else if variable_branch(ctx, arg).is_some() {
            caller = true;
        } else if !matches!(arg, Expr::Null) {
            let Some(s) = factory_variable(ctx, arg, FactoryPosition::BoxedInput) else { return false };
            if s.vars[0].recursive_upper(0) {
                return false;
            }
            factory |= !matches!(ty, Type::Null);
        }
    }
    caller && factory
}

// Separate the repeated element parameters from the prefix. In the
// applicability phase only the formal constraints are available. When
// reifying the array, include any distinct covariant lower bounds.
fn varargs_prefix(
    solver: &Solver<'_, '_, '_>, params: &[Type], component: usize, actual: Option<&[Type]>,
) -> Option<(usize, Vec<Type>)> {
    let start = params.iter().rposition(|p| ivar(p) != Some(component)).map_or(0, |i| i + 1);
    let mut bounds = Vec::new();
    for (at, p) in params[..start].iter().enumerate() {
        if proper(p) { continue; }
        if matches!(p.direct_arguments(), [Type::Extends(t)] if ivar(t) == Some(component)) {
            let Some(types) = actual else { continue };
            let ty = types.get(at)?;
            if *ty == Type::Null { continue; }
            // A subclass can reorder or replace the formal type arguments.
            let parent = solver.supertype(ty, &p.class_name()?)?;
            // An unchecked raw conversion supplies no element constraint.
            if parent.direct_arguments().is_empty() { continue; }
            let [element] = parent.direct_arguments() else { return None };
            let bound = match element {
                Type::Extends(t) => (**t).clone(),
                t => t.capture_upper_bound(),
            };
            if !matches!(bound, Type::Variable(..)) || !types.get(start..)?.contains(&bound) {
                bounds.push(bound);
            }
            continue;
        }
        // A key parameter must be independent of the repeated element.
        let i = ivar(p)?;
        let v = &solver.vars[i];
        if i == component || !v.upper.iter().take(v.declared_upper_count).all(is_object) {
            return None;
        }
    }
    Some((start, bounds))
}

fn dependent_factory_result(ctx: &Context<'_, '_>, expr: &Expr, forward: bool) -> bool {
    let Expr::Call(receiver, name, args, None, _) = expr else { return false };
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    let Some(result) = ivar(&sig.result) else { return false; };
    if solver.declared_parent(result).is_some() { return true; }
    // With one unconstrained forwarding variable, javac can still
    // solve it to the array type. Two pending variables may have
    // incompatible upper bounds when the invocation is retried.
    if !forward || method.flags & VARARGS != 0 || !solver.vars[result].upper.iter().all(is_object)
        || args.len() != sig.params.len()
    {
        return false;
    }
    let mut input = None;
    for (param, arg) in sig.params.iter().zip(args) {
        if proper(param) || matches!(arg, Expr::Null) { continue; }
        if param != &sig.result || input.replace(arg).is_some() { return false; }
    }
    input.is_some_and(|arg| dependent_factory_result(ctx, arg, false))
}

/// A dependent factory can supply the fixed array even when its component
/// still contains a fresh variable. If the result mentions that variable,
/// wait for a final target. Enclosing invocations, speculative checks and
/// wildcards can add constraints that projection would discard.
fn project_factory_array(
    sources: Option<(&Context<'_, '_>, &[Expr])>,
    result: &Type,
    context: CallContext,
    argument: bool,
) -> bool {
    let Some((ctx, [arg])) = sources else { return false };
    if !proper(result) {
        if argument || ctx.probing_types { return false; }
        match context {
            CallContext::Target(t) if !generics::contains_wildcard(t) => {}
            CallContext::LocalInitializer | CallContext::Discard => {}
            _ => return false,
        }
    }
    dependent_factory_result(ctx, arg, true)
}

// A target capture can flow back through id(first(null, null)) or
// id(fromSupplier(() -> null)). A non-null input to the inner call
// can impose a different bound even if the inferred types look alike.
fn capture_factory(ctx: &Context<'_, '_>, mut arg: &Expr, capture: Option<&Type>) -> bool {
    // Follow unary poly calls such as id(id(item(() -> box.value))).
    // An explicit type argument or a standalone call fixes its own type.
    while capture.is_some()
        && let Expr::Call(_, _, args, None, _) = arg
        && let [next @ Expr::Call(..)] = args.as_slice()
        && poly_argument(ctx, arg)
    {
        arg = next;
    }
    let Expr::Call(_, _, args, None, _) = arg else { return false };
    args.iter().all(|arg| match arg {
        Expr::Null => true,
        Expr::Lambda(l) if l.params.is_empty() => {
            let results = specificity::lambda_results(l);
            // A standalone result like () -> box.value can supply the
            // exact capture to an unbounded forwarding method. A poly
            // result may instead impose bounds of its own.
            !results.is_empty() && results.iter().all(|e| {
                matches!(e, Expr::Null)
                    || capture.is_some_and(|t| {
                        !poly_argument(ctx, e) && ctx.evidence(e).as_ref() == Some(t)
                    })
            })
        }
        _ => false,
    }) && poly_argument(ctx, arg)
}

/// Invocation type inference for a generic method whose arguments all have
/// standalone types (JLS 18.5.1 and 18.5.2). `target` is the assignment or
/// invocation context's target type, when there is one.
fn invocation(
    sources: Option<(&Context<'_, '_>, &[Expr])>,
    failed_nested: Option<&Cell<Option<usize>>>,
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
        _ => super::fresh_prefix(""),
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
    let hidden = types::hidden_parameters(owner, method);
    if params.len() + hidden != method.params.len() {
        return None;
    }
    let actual = if reference_constructor {
        actual
    } else {
        actual.get(hidden..)?
    };
    let varargs = method.flags & VARARGS != 0;
    let branches: Vec<_> = sources.map_or_else(Vec::new, |(ctx, args)| {
        std::iter::zip(args, actual).map(|(arg, ty)| branch_types(ctx, arg, ty)).collect()
    });
    let inputs = |i: usize, actual: &Type| match branches.get(i) {
        Some(Some(types)) => types.clone(),
        _ => vec![actual.clone()],
    };
    // javac propagates the bounds of nested result variables after those of all arguments. The
    // order is known if the other arguments are standalone.
    let nested: Vec<bool> = match sources {
        Some((ctx, args)) if args.len() == actual.len() && actual.iter().any(Type::mentions_member) => {
            let nested: Vec<bool> = std::iter::zip(args, actual).map(|(arg, ty)| nested_variable(ctx, arg, ty)).collect();
            let known = nested.contains(&true)
                && std::iter::zip(args, &nested).all(|(arg, &n)| n || !poly_argument(ctx, arg));
            if known { nested } else { vec![] }
        }
        _ => vec![],
    };
    let place = |i: usize, actual: &Type| match sources {
        Some((ctx, args)) if args.get(i).is_some_and(|arg| rebuilt_result(ctx, arg, actual)) => REBUILT + i as u32,
        _ if nested.get(i) == Some(&true) => PROPAGATED + i as u32,
        _ => i as u32,
    };
    // Applicability by strict/loose invocation, then by variable arity.
    let mut applicable = None;
    if actual.len() == params.len() {
        let mut attempt = solver.clone();
        if actual.iter().zip(&params).enumerate().all(|(i, (a, p))| {
            attempt.position = Some(place(i, a));
            // The typed argument of low(x) may be a fresh Y whose upper
            // bound is already an array. Use its component for T[] only
            // when no other argument still depends on a fresh variable.
            // Projecting separate fresh bounds loses their constraints.
            let fresh = |ty: &Type| {
                matches!(ty, Type::Variable(n, _) if n.starts_with(crate::syntax::FRESH_VARIABLE))
            };
            if let Type::Variable(name, bound) = a
                && name.starts_with(crate::syntax::FRESH_VARIABLE)
                && matches!(array_variable(p), Some((_, 1..)))
                // Do not project away a parameterized sibling: its
                // type arguments can still conflict with the target.
                && let dependent = ((matches!(actual[0], Type::Object(_) | Type::Array(..) | Type::Null)
                    || !actual[0].reference()) && target.is_some_and(|t| {
                        sources.is_some_and(|(ctx, args)| {
                            solver.linked_array_parent(ctx, method, &result_type, &params, t, args).is_some()
                        })
                    }))
                && let upper = bound.resolved()
                && matches!(&*upper, Type::Array(..))
                && let factory = (actual.len() == 1
                    && project_factory_array(sources, &result_type, context, argument))
                && (factory || dependent || proper(&result_type)
                    || !matches!(context, CallContext::Infer)
                        && target.is_none_or(|t| *t == Type::Void || is_object(t)))
                // A sole factory result can carry the fresh component of
                // the selected array parameter itself. A forwarding call
                // may still have incompatible intermediate upper bounds.
                && (factory || dependent || !upper.contains_variable(&fresh))
                && params.iter().filter(|t| matches!(t, Type::Array(..))).count() == 1
                && !actual.iter().any(|other| !std::ptr::eq(a, other) && other.contains_variable(&fresh))
            {
                attempt.argument_compatible(&upper, p).is_ok()
            } else if matches!(a, Type::Capture(_))
                && let Some(var) = ivar(p)
                && {
                    let source = sources.and_then(|(ctx, args)| args.get(i).map(|expr| (ctx, expr)));
                    target == Some(a) && p == &result_type
                        && source.is_some_and(|(ctx, arg)| {
                            let unbounded = solver.vars[var].upper.iter().all(is_object);
                            capture_factory(ctx, arg, unbounded.then_some(a))
                        })
                        // Retyping a nested call against Box<CAP> must preserve
                        // that same CAP in Box<T> box(T), not its upper bound.
                        || target.is_some_and(|t| result_type.declared_name() == t.declared_name()
                            && result_type.direct_arguments().iter().zip(t.direct_arguments())
                                .any(|(r, b)| r == p && b == a))
                            // Standalone values contribute their upper bound.
                            // Branches can introduce distinct captures per arm.
                            && source.is_some_and(|(ctx, e)| {
                                matches!(e, Expr::Call(_, _, args, None, _)
                                    if !args.iter().any(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_))))
                                    && poly_argument(ctx, e)
                            })
                        || solver.sibling_capture(a, var, actual, &params, source)
                }
            {
                attempt.compatible(a, p).is_ok()
            } else {
                inputs(i, a).iter().all(|a| attempt.argument_compatible(a, p).is_ok())
            }
        }) {
            applicable = Some((attempt, false));
        }
    }
    if applicable.is_none() && varargs && actual.len() + 1 >= params.len() {
        let mut attempt = solver.clone();
        let (last, fixed) = params.split_last()?;
        let Type::Array(component, _) = last else {
            return None;
        };
        let formals = fixed.iter().chain(std::iter::repeat(&**component));
        let ok = actual.iter().zip(formals).enumerate().all(|(i, (a, p))| {
            attempt.position = Some(place(i, a));
            inputs(i, a).iter().all(|a| attempt.argument_compatible(a, p).is_ok())
        });
        if ok {
            applicable = Some((attempt, true));
        }
    }
    let declarations = solver;
    let (mut solver, expanded) = applicable?;
    solver.position = None;
    if let Some((ctx, args)) = sources
        && args.len() > 1
        && actual.iter().any(Type::mentions_member)
    {
        solver.nested_results = std::iter::zip(args, actual)
            .filter(|(arg, ty)| nested_result(ctx, arg, ty))
            .flat_map(|(_, ty)| std::iter::once(ty).chain(ty.direct_arguments()))
            .cloned()
            .collect();
        solver.nested_variables = std::iter::zip(actual, &nested).filter(|(_, n)| **n).map(|(ty, _)| ty.clone()).collect();
    }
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
        if let Some(error) = attempt.wildcard_bound_error(&result_type) {
            forced_target = true;
            target_error = Some(error);
        } else if let Some(id) = ivar(&result_type)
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
            // Before javac 25 an argument with an error makes the result erroneous.
            let erroneous = sources.is_some_and(|(ctx, args)| {
                ctx.classes.compiler_level < 25 && args.iter().any(|arg| failed_argument(ctx, arg))
            });
            // A callback that makes the invocation unchecked erases the result.
            forced_target = !argument && !erroneous && solver.captures_result(&result_type, target)
                && sources.is_some_and(|(ctx, args)| ctx.outermost_inference()
                    && !args.iter().zip(&params).any(|(arg, param)| poly(arg) && solver.ready_unchecked_callback(ctx, arg, param)));
            target_error = (!erroneous).then(|| attempt.result_mismatch(error, &result_type, target, false));
        } else if let Some(error) = attempt.wildcard_intersection_error(target)
            .or_else(|| attempt.recursive_upper_error())
        {
            forced_target = true;
            target_error = Some(error);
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
    let Some(mut values) = target_values.or_else(|| solver.solve()) else {
        if let Some(failed) = failed_nested {
            failed.set(solver.nested_failure.as_ref().and_then(|l| actual.iter().zip(&nested).position(|(t, &n)| n && t == l)));
        }
        return None;
    };
    // In dep(K, V...) with V extends K, a nullary factory or a
    // generic factory called with null can supply a fresh K. Without
    // actual elements the target fixes V even if the key has already
    // been approximated by its class bound.
    // Likewise a fixed intersection may constrain both branches even
    // when one key on its own would give a narrower array.
    if expanded && target_error.is_none() && let [key, array] = params.as_slice()
        && *array == result_type
        && let Type::Array(element, _) = array
        && let Some(child) = ivar(element)
        && let Some(parent) = solver.declared_parent(child)
        && solver.vars[child].declared_upper_count == 1
        && ivar(key) == Some(parent)
        && solver.vars[parent].upper.iter().take(solver.vars[parent].declared_upper_count).all(is_object)
        && let Some(Type::Array(component, _)) = target
        && let Some((ctx, [input])) = sources
        && component.reference()
        && (!component.contains_variable(&|_| true)
            || ctx.array_target == crate::compile::ArrayTarget::LambdaResult
                && matches!(component.as_ref(), Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
                && values[child].intersection_bounds().and_then(|bounds| bounds.first()) == Some(component.as_ref()))
        && (factory_variable(ctx, input, FactoryPosition::BoxedInput)
                .is_some_and(|s| !s.vars[0].recursive_upper(0))
            // An ArrayList<Double> key cannot reify Iterable<? super Integer>
            // even though its erasure implements Iterable.
            || matches!(component.as_ref(), Type::Parameterized(..))
                && matches!(actual, [Type::Parameterized(..)])
                && matches!(&values[child], Type::Intersection(_))
                && solver.assignable(&actual[0].erased(), &component.erased())
                && !solver.assignable(&actual[0], component)
            || (ctx.array_target == crate::compile::ArrayTarget::Fixed
                    || ctx.array_target == crate::compile::ArrayTarget::LambdaResult && values[child].variable_first())
                && matches!(component.as_ref(), Type::Intersection(_))
                && solver.assignable(&values[child], component)
            || matches!(ctx.array_target, crate::compile::ArrayTarget::Component { array_parameter }
                    if array_parameter || matches!(input, Expr::Null) || poly_argument(ctx, input))
                && shared_array_component(component) && component.reifiable()
                && solver.assignable(&values[child], component))
    {
        values[child] = (**component).clone();
    }
    // An interface bound and the target can jointly constrain T in
    // T[] f(T...). Reifying the factory's narrower class instead would
    // make a later store through the target array fail at run time.
    if expanded && target_error.is_none()
        && params.last() == Some(&result_type)
        && let Type::Array(element, _) = &result_type
        && let Some(i) = ivar(element)
        && solver.vars[i].declared_upper_count == 1
        && let Some(bound @ Type::Object(name)) = solver.vars[i].upper.first()
        && classes.get(name).is_ok_and(|c| c.flags & INTERFACE != 0)
        && let Some((ctx, [input])) = sources
        && single_variable_factory(ctx, input).is_some()
    {
        if let Some(Type::Array(c, _)) = target
            && matches!(c.as_ref(), Type::Intersection(_) | Type::Object(_)) && proper(c)
            && solver.assignable(c, bound)
            && solver.assignable(&values[i], c)
        {
            values[i] = (**c).clone();
        } else if target.is_none_or(|t| is_object(t) || matches!(t, Type::Array(c, _) if is_object(c))) {
            values[i] = bound.clone();
        }
    }
    // A failed class join can leave an unrelated interface first in
    // the intersection. Reify the declared interface for this varargs
    // array when the factory and the other inputs cannot share a class.
    if expanded && let Some(Type::Array(element, _)) = params.last()
        && let Some(i) = ivar(element)
        && solver.vars[i].declared_upper_count == 1
        && let Some(bound) = solver.vars[i].upper.first()
        && matches!(&values[i], Type::Intersection(_))
        && proper(bound) && !solver.assignable(&values[i].erased(), &bound.erased())
        && !matches!(target, Some(Type::Array(c, _)) if !solver.assignable(&bound.erased(), &c.erased()))
        && let Some((ctx, inputs)) = sources
        && actual.len() == inputs.len()
        && conflicting_factory(ctx, inputs, actual, Vec::new())
    {
        values[i] = bound.clone();
    }
    // A factory and an independent caller variable may acquire a
    // shared interface when their standalone types are joined. With no
    // constraint from the return type javac reifies the declared bound.
    if expanded && target_error.is_none()
        && let Some(Type::Array(element, _)) = params.last()
        && let Some(i) = ivar(element)
        && (params.last() == Some(&result_type) || proper(&result_type)
            || matches!(result_type.direct_arguments(), [t] if t == element.as_ref())
                && (matches!(context, CallContext::LocalInitializer)
                    || target.is_some_and(|t| matches!(t, Type::Object(_))
                        || matches!(t.direct_arguments(), [arg] if arg.unbounded_wildcard()))))
        && let Some((first, prefix)) = varargs_prefix(&solver, &params[..params.len() - 1], i, Some(actual))
        && !matches!(values[i], Type::Variable(..))
        && solver.vars[i].declared_upper_count == 1
        && let Some(bound @ Type::Object(_)) = solver.vars[i].upper.first()
        && let Some((ctx, inputs)) = sources
        && inputs.len() == actual.len()
        && (prefix.is_empty() && factory_with_caller_variable(ctx, &inputs[first..], &actual[first..])
            || is_object(bound) && conflicting_factory(ctx, &inputs[first..], &actual[first..], prefix))
    {
        if params.last() != Some(&result_type) || target.is_none_or(is_object) {
            values[i] = bound.clone();
        } else if let Some(Type::Array(c, _)) = target
            && (matches!(c.as_ref(), Type::Object(_))
                || matches!(c.as_ref(), Type::Parameterized(_, args) if args.iter().all(Type::unbounded_wildcard)))
        {
            // The erasure of the intersection determines the array
            // class when the two interface bounds are unrelated.
            if let Some(component) = types::glb(classes, vec![bound.clone(), (**c).clone()]).non_error()
                // Do not replace a working array with one that cannot pass
                // the cast to the target after erasure (unrelated interfaces).
                && solver.assignable(&component.erased(), &c.erased())
                && (solver.assignable(&values[i], &component)
                    || actual[first..].iter().all(|ty| {
                        solver.assignable(&boxed(ty).unwrap_or_else(|| ty.clone()), &component)
                    }))
            {
                values[i] = component;
            }
        }
    }
    // With no proper lower bound from the elements of T...,
    // a factory's upper bound need not be the runtime component.
    if expanded && target_error.is_none()
        && params.last() == Some(&result_type)
        && let Type::Array(element, _) = &result_type
        && let Some(i) = ivar(element)
        && (params.len() == 1 || params.len() == 2 && params[0] == **element)
        && solver.vars[i].upper.iter().take(solver.vars[i].declared_upper_count).all(is_object)
        && let Some((ctx, inputs)) = sources
        && inputs.len() == actual.len()
        && inputs.iter().any(|arg| matches!(arg, Expr::Call(..)))
        && (inputs.iter().all(|arg| matches!(arg, Expr::Null)
            || factory_variable(ctx, arg, FactoryPosition::BoxedInput)
                .is_some_and(|s| !s.vars[0].recursive_upper(0)))
            || actual.len() == 2 && actual.iter().any(|ty|
                matches!(ty, Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE)))
                && actual.iter().any(|ty| !ty.reference()
                    || matches!(ty, Type::Object(_) | Type::Parameterized(..) | Type::Array(..))))
    {
        if let Some(Type::Array(c, _)) = target
            && (matches!(c.as_ref(), Type::Object(_))
                || matches!(c.as_ref(), Type::Parameterized(..) | Type::Intersection(_) if proper(c)))
            && (solver.assignable(&values[i], c)
                || types::unchecked_conversion(classes, &values[i], c).unwrap_or(false))
        {
            values[i] = (**c).clone();
        } else if target.is_none_or(|t| is_object(t)
            || !matches!(t, Type::Array(..)) && solver.assignable(&object().array_of(1), t))
        {
            values[i] = object();
        }
    }
    // When the only component inferred for a returned varargs array is
    // fresh, javac reifies the array using its target. Keep the declared
    // constraints of the component, including secondary interface bounds.
    if expanded && target_error.is_none() && params.last() == Some(&result_type)
        && let Type::Array(element, _) = &result_type
        && let Some(i) = ivar(element)
        && solver.vars[i].upper.iter().take(solver.vars[i].declared_upper_count).all(|t| {
            is_object(t) || ivar(t).is_some_and(|j| {
                solver.vars[j].upper.iter().take(solver.vars[j].declared_upper_count).all(is_object)
            })
        })
        && let Some(Type::Array(component, _)) = target
        && !component.contains_variable(&|_| true)
        && (matches!(&values[i], Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
            || values[i].variable_first()
                && (!argument || sources.is_some_and(|(ctx, _)| matches!(ctx.array_target,
                    crate::compile::ArrayTarget::Fixed | crate::compile::ArrayTarget::Assignment))))
        && solver.assignable(&values[i], component)
        && solver.vars[i].upper.iter().skip(solver.vars[i].declared_upper_count)
            .all(|bound| solver.assignable(component, &Solver::apply(bound, &values)))
    {
        values[i] = (**component).clone();
    }
    // A recursive input can leave a fresh intersection with a different
    // erasure. Nulls and other fresh inputs can leave that erasure unchanged.
    // Use the exact declared target for the varargs array and the result.
    if expanded && target_error.is_none()
        && let [p, a] = params.as_slice()
        && *a == result_type && matches!(a, Type::Array(t, _) if t.as_ref() == p)
        && let Some(i) = ivar(p)
        && solver.vars[i].declared_upper_count == 1
        && let Some(goal @ Type::Array(t, _)) = target
        && solver.vars[i].upper.first() == Some(t)
        && let Some((ctx, [input, rest @ ..])) = sources
        && let Some(factory) = factory_variable(ctx, input, FactoryPosition::BoxedInput)
    {
        let recursive = factory.vars[0].recursive_upper(0);
        // If the scalar could instantiate the recursive input, the first
        // argument would already have that type. A remaining fresh variable
        // must not narrow the runtime array to a shared interface.
        let use_target = if recursive && matches!(actual, [Type::Variable(name, _), tail]
            if name.starts_with(crate::syntax::FRESH_VARIABLE)
                && (!tail.reference() || matches!(tail, Type::Object(_))))
        {
            true
        } else if is_object(t) {
            recursive && rest.iter().any(|arg| !matches!(arg, Expr::Null))
                && rest.iter().all(|arg| matches!(arg, Expr::Null) ||
                    factory_variable(ctx, arg, FactoryPosition::BoxedInput)
                        .is_some_and(|s| s.vars[0].recursive_upper(0)))
        } else if matches!(rest, [tail] if array_as_element(&solver, tail, goal, t)) {
            recursive
        } else {
            let fresh = matches!(&values[i], Type::Variable(name, _)
                if name.starts_with(crate::syntax::FRESH_VARIABLE));
            rest.iter().all(|arg| matches!(arg, Expr::Null)
                || factory_variable(ctx, arg, FactoryPosition::BoxedInput).is_some_and(|s|
                    s.vars[0].recursive_upper(0) || s.vars[0].upper.iter().all(is_object)))
                && (fresh && recursive_bounded_input(&factory)
                    || recursive && !solver.assignable(&values[i].erased(), t))
        };
        if use_target {
            values[i] = (**t).clone();
        }
    }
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
    // Even when a component stays fresh for enclosing inference, the
    // emitted arguments must satisfy the erased invocation descriptor.
    if expanded
        && params.last() == Some(&result_type)
        && let Type::Array(element, _) = &result_type
        && let Some(i) = ivar(element)
        && matches!(&values[i], Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
        && let Some(bound) = solver.vars[i].upper.iter().next()
        && !is_object(bound)
        && proper(bound)
        && bound.declared_name().is_some_and(|n| {
            solver
                .classes
                .get(n)
                .is_ok_and(|c| c.flags & INTERFACE == 0)
        })
        && !solver.assignable(&values[i].erased(), &bound.erased())
    {
        for (p, t) in params.iter().zip(&mut inferred[hidden..]) {
            if p == element.as_ref() {
                *t = bound.clone();
            } else if p == &result_type {
                *t = bound.clone().array_of(1);
            }
        }
    }
    // During attribution an enclosing call can still refine a wildcard.
    // Before emitting a varargs array, its runtime class must fit the
    // declared parameter even if the result is used only as Object[].
    if expanded && sources.is_some_and(|(ctx, _)| ctx.pool.emitting && !ctx.probing_types)
        && let Some(array) = inferred.last()
        && unresolved_array_component(array)
        && !solver.assignable(&array.erased(), &method.params.last()?.1.erased())
    {
        return None;
    }
    // Keep the provisional component while inferring an enclosing
    // generic call. Check its erasure at the argument conversion.
    let mut result = Solver::apply(&result_type, &values);
    if argument && unresolved_array_component(&result) {
        result = result.erased();
    }
    let thrown: Vec<Type> = thrown.iter().map(|t| Solver::apply(t, &values)).collect();
    Some(generics::InferredCall {
        unchecked: false,
        expanded,
        params: inferred,
        result,
        exceptions: (!thrown.is_empty()).then_some(thrown),
        target_error,
        forced_target,
    })
}

fn restore_array_wildcards(arg: &Expr, values: &mut [Type]) {
    // An array read is attributed again with its wildcard element type. Restore
    // wildcards inside inferred types before substituting them into the SAM.
    // A capture inferred as T itself must stay intact (e.g. Collection<T>).
    if let Expr::Lambda(lambda) = arg
        && values.iter().any(|t| matches!(t, Type::Parameterized(..)))
    {
        let mut results = Vec::new();
        match &lambda.body {
            LambdaBody::Value(value) => results.push(&value.expr),
            LambdaBody::Block(body) => specificity::return_expressions(body, &mut results),
        }
        for expr in results {
            if matches!(expr, Expr::Index(..)) {
                for t in values.iter_mut() {
                    *t = uncapture(t, expr);
                }
            }
        }
    }
}

/// Invocation type inference without a target for a method with a type parameter that only the
/// type parameters of nested generic calls bound from below. javac solves them together, where
/// the parameter gets its upper bound, and not the type of the argument on its own. Fails when
/// the bounds have no solution.
pub(in crate::compile) fn undetermined_invocation(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    check_callback: bool,
) -> Option<(generics::InferredCall, Option<CallbackFailure>)> {
    if !method.generic()
        || !args.iter().any(has_implicit_call_result)
        || types::hidden_parameters(method.owner, method) != 0
    {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.fresh_prefix = Some(super::fresh_prefix(""));
    let MethodType {
        params,
        result,
        thrown,
    } = solver.method_type(method.owner, receiver, method)?;
    let own = solver.vars.len();
    let (mut solver, formals, expanded) = solver.applicability(ctx, method, &params, args)?.ok()?;
    if solver.unchecked || solver.vars.len() == own {
        return None;
    }
    // A return variable T can depend on another method variable
    // U extends T. Keep the latter fresh when a lifted argument
    // prevents resolving their dependency cycle.
    if let Some(t) = ivar(&result)
        && solver.vars[t].lower.iter().filter_map(ivar).any(|u| u < own)
    {
        solver.uninferred_nodes = true;
    }
    let known = solver.determined(false);
    // A proper lower bound alone need not determine the return variable.
    // In first(value(), "s"), with <X extends Number> X value(), String
    // conflicts with X's declared upper bound. Resolve T and X together
    // so the failed instantiation can roll back to Object.
    // A deferred lambda can also add a lower bound. In
    // first(map(value(), x -> x), "s"), x may resolve to Object
    // even when value() declares a narrower upper bound.
    if known[..own].iter().all(|known| *known)
        && !ivar(&result).is_some_and(|r| solver.vars[r].lower.iter().filter_map(ivar).any(|x| {
            let var = &solver.vars[x];
            x >= own && !known[x]
                && (var.upper.iter().take(var.declared_upper_count).any(|t| !is_object(t))
                    || solver.deferred.iter().any(|d| {
                        d.variables.contains(&x) && implicit_lambda(d.expr)
                    }))
        }))
    {
        return None;
    }
    let mut nodes = std::mem::take(&mut solver.deferred);
    for (arg, param) in args.iter().zip(&formals) {
        if poly(arg) && !pertinent(ctx, arg, param) {
            nodes.push(Deferred::outer(arg, param));
        }
    }
    let callback = match nodes.as_slice() {
        [node] if check_callback && implicit_lambda(node.expr) && !node.variables.is_empty() => {
            Some((node.expr, node.variables.clone()))
        }
        _ => None,
    };
    solver
        .reduce_nodes(ctx, nodes, &BranchScopes::default())?
        .is_empty()
        .then_some(())?;
    let mut lower = None;
    let mut values = solver.fixed_solution()
        .or_else(|| solver.solve_with_lower(false, callback.is_some().then_some(&mut lower)))?;
    for arg in args {
        restore_array_wildcards(arg, &mut values);
    }
    // The arguments are already typed against fresh variables of their own.
    if values[..own].iter().any(|t| {
        t.contains_variable(&|v| {
            matches!(v, Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
        })
    }) {
        return None;
    }
    let inferred = params.iter().map(|p| Solver::apply(p, &values)).collect();
    let thrown: Vec<Type> = thrown.iter().map(|t| Solver::apply(t, &values)).collect();
    let conflict = if let Some((i, actual, fresh)) = lower
        && let Some((expr, vars)) = callback
        && vars.contains(&i)
        && let Some(call) = args.iter().find(|arg| matches!(arg,
            Expr::Call(_, _, inner, None, _) if inner.iter().any(|a| std::ptr::eq(a, expr))))
    {
        callback_lower_error(ctx, call, i - vars.start, actual, fresh, &values[vars.start..])
    } else {
        None
    };
    let call = generics::InferredCall {
        unchecked: false,
        expanded,
        params: inferred,
        result: Solver::apply(&result, &values),
        exceptions: (!thrown.is_empty()).then_some(thrown),
        target_error: None,
        forced_target: false,
    };
    Some((call, conflict))
}

/// The phases of JLS 15.12.2.2–.4.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::compile) enum Phase {
    Strict,
    Loose,
    Varargs,
}

/// Whether the type of `arg`, which mentions an inner class, comes from inference variables that
/// join the enclosing inference.
pub(in crate::compile) fn nested_result(ctx: &Context<'_, '_>, arg: &Expr, ty: &Type) -> bool {
    ty.mentions_member() && !specificity::all_results(arg, &mut |e| !poly_argument(ctx, e))
}

/// Whether the type of `arg` mentions inference variables that join the enclosing inference, but is
/// none of them.
pub(in crate::compile) fn rebuilt_result(ctx: &Context<'_, '_>, arg: &Expr, ty: &Type) -> bool {
    matches!(ty, Type::Parameterized(..)) && nested_result(ctx, arg, ty)
        && specificity::all_results(arg, &mut |e| match e {
            Expr::Call(receiver, name, args, None, _) if poly_argument(ctx, e) => {
                invoked_methods(ctx, receiver.as_deref(), name, args)
                    .is_some_and(|(_, methods)| methods.iter().all(|m| {
                        !m.method.binary_signature.as_deref().is_some_and(|s| s.contains(")T"))
                    }))
            }
            Expr::New(_, _, true, _) => true,
            _ => !poly_argument(ctx, e),
        })
}

/// The types of the branches of `arg` in order, which javac checks against the formal one by one,
/// if its type `ty` mentions an inner class. Also the own type of an argument that was saved with
/// the type `ty` of its formal.
pub(in crate::compile) fn branch_types(ctx: &Context<'_, '_>, arg: &Expr, ty: &Type) -> Option<Vec<Type>> {
    if !ty.mentions_member() {
        return None;
    }
    let mut types = vec![];
    let known = specificity::all_results(arg, &mut |e| {
        if poly_argument(ctx, e) {
            return false;
        }
        match ctx.evidence(e) {
            Some(Type::Null) => {}
            Some(ty) => types.push(types::capture_conversion(ctx.classes, ty, e)),
            None => return false,
        }
        true
    });
    let usable = match types.as_slice() {
        [own] if matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) => {
            // The argument is checked against its only branch again, uncaptured.
            !own.contains_capture()
        }
        [own] => *own != types::capture_conversion(ctx.classes, ty.clone(), arg),
        // A saved null is captured apart from the other arguments of its variable.
        [] => ty.direct_wildcard().is_none() && !ty.direct_arguments().iter().any(Type::contains_capture),
        _ => true,
    };
    (known && usable).then_some(types)
}

/// Whether the type `ty` of `arg` is the instantiation of a nested call's result variable that
/// javac infers with the enclosing call: the variable has a single source of lower bounds, which
/// javac propagates after the bounds of all arguments, and needs no eager instantiation
/// (JLS 18.5.2.1).
pub(in crate::compile) fn nested_variable(ctx: &Context<'_, '_>, arg: &Expr, ty: &Type) -> bool {
    let Expr::Call(receiver, name, inputs, None, _) = arg else {
        return false;
    };
    fn wildcarded(t: &Type) -> bool {
        match t {
            Type::Parameterized(_, args) => args.iter().any(wildcard),
            Type::Member(outer, inner) => wildcarded(outer) || wildcarded(inner),
            _ => false,
        }
    }
    if !nested_result(ctx, arg, ty) || wildcarded(ty) {
        return false;
    }
    let branch = |e: &Expr| matches!(e, Expr::Conditional(..) | Expr::Switch(_) | Expr::Null);
    let Ok(Some(methods)) = ctx.argument_methods(receiver.as_deref(), name, inputs) else {
        return false;
    };
    !methods.is_empty() && methods.iter().all(|m| {
        let Type::Variable(variable, _) = &m.result else { return false };
        let Some((formals, _)) = m.method.binary_signature.as_deref().and_then(crate::signature::formals) else {
            return false;
        };
        if m.method.flags & VARARGS != 0 || m.params.len() != inputs.len()
            || !formals.iter().any(|(n, _)| **n == **variable)
        {
            return false;
        }
        let mentions = |t: &Type| t.contains_variable(&|v| matches!(v, Type::Variable(n, _) if n == variable));
        let mut sources = m.params.iter().zip(inputs).filter(|(p, _)| mentions(p));
        match (sources.next(), sources.next()) {
            (Some((Type::Variable(..), input)), None) => !branch(input),
            (Some((Type::Parameterized(supplier, args), Expr::Lambda(l))), None)
                if &**supplier == "java/util/function/Supplier" && matches!(args.as_slice(), [Type::Variable(..)]) =>
            {
                matches!(specificity::lambda_results(l).as_slice(), [r] if !branch(r))
            }
            _ => false,
        }
    })
}

/// Whether `arg` is a poly expression in an invocation context (JLS 15.2).
pub(in crate::compile) fn poly_argument(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    match arg {
        Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => true,
        Expr::New(_, _, true, _) | Expr::Switch(_) => true,
        Expr::Call(receiver, name, args, None, _) => {
            invoked_methods(ctx, receiver.as_deref(), name, args).is_some_and(|(receiver, methods)| {
                // Parse each signature once while testing for agreement.
                let Some((first, rest)) = methods.split_first() else { return true };
                let generic = generic_result(first);
                if rest.iter().all(|m| generic_result(m) == generic) {
                    return generic;
                }
                // The invoked method decides (JLS 15.12), when overload resolution settles it
                // without a target.
                match ctx.applicable_overload(receiver.as_ref(), &methods, args) {
                    Ok(Some((index, _, None))) => generic_result(&methods[index]),
                    _ => true,
                }
            })
        }
        Expr::Conditional(_, yes, no, _) => !standalone_conditional(ctx, yes, no),
        _ => ctx.diamond_allocation(arg).is_some(),
    }
}

/// A diamond allocation of a class that is not generic, an error javac reports at the
/// argument instead of at the invocation.
pub(in crate::compile) fn non_generic_diamond(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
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
fn strict_results(ctx: &Context<'_, '_>, arg: &Expr, primitive: bool, scopes: &BranchScopes) -> bool {
    scopes.all_results(ctx, arg, &mut |part| {
        scopes.with_scope(ctx, part, |ctx| {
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
    })
}

pub(super) fn potentially_applicable(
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
pub(in crate::compile) fn invoked_methods<'a>(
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

/// Can an Object formal target this invocation without prematurely resolving
/// a nested call that constrains its lambda result?
pub(in crate::compile) fn independent_callback_result(ctx: &Context<'_, '_>, arg: &Expr, class_fallback: bool) -> bool {
    if matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) {
        return chain_argument(ctx, arg, if class_fallback {
            ChainSite::ObjectPair { class: true }
        } else { ChainSite::Branch(None) });
    }
    let Expr::Call(receiver, name, args, None, _) = arg else { return false };
    let Some((Expr::Lambda(_), prefix)) = args.split_last() else { return false };
    if prefix.is_empty() {
        return false;
    }
    if !prefix.iter().any(|a| poly_argument(ctx, a)) {
        return true;
    }
    // A poly input can constrain the result through a shared variable or
    // declared bound. Only supply Object if these variables are independent.
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else {
        return false;
    };
    let [method] = methods.as_slice() else { return false };
    if !generic_result(method) || method.flags & VARARGS != 0 {
        return false;
    }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    let Some(r) = ivar(&sig.result) else { return false };
    if chain_callback(ctx, args, &solver, &sig, r) {
        return true;
    }
    if solver.vars.len() == 3 && !method.fixed_parameters && independent_parent_callback(ctx, &solver, &sig, args) {
        return true;
    }
    solver.vars.iter().all(|v| v.upper.iter().all(proper))
        && !sig.params.iter().take(prefix.len()).any(|p| {
            let mut linked = false;
            visit(p, &mut |i| linked |= i == r);
            linked
        })
}

enum ChainResult<'a> {
    Nullary,
    /// Fixed arity, with at most one forwarding call around the factory.
    FixedNullary,
    Unbounded,
    Identity(&'a str),
    Independent(&'a str),
    /// The result has a separate upper-bounded variable and no input
    /// depends on the lambda parameter.
    Detached,
    Branch(&'a str),
}

// A call with signature <X> X id(X) passes the same constraint on to
// its argument. Follow that chain to the nullary result, unless a class
// bound requires a separate compatibility check against the input.
fn forwarded_chain_result(ctx: &Context<'_, '_>, mut expr: &Expr, mode: ChainResult<'_>) -> bool {
    while let Expr::Call(receiver, name, args, None, _) = expr {
        let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args)
            else { return false };
        let [method] = methods.as_slice() else { return false };
        // Widening a wildcard callback can change the array component
        // observed at runtime even when the varargs tail is empty.
        if matches!(mode, ChainResult::FixedNullary)
            && (method.flags & VARARGS != 0 || args.iter().any(|arg| {
                !matches!(arg, Expr::Null)
                    && !matches!(arg, Expr::Call(_, _, inner, None, _) if inner.is_empty())
            }))
        {
            return false;
        }
        let mut solver = Solver::new(ctx.classes);
        let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
        let Some(result) = ivar(&sig.result) else { return false };
        if args.is_empty() {
            if matches!(mode, ChainResult::Branch(_) | ChainResult::Unbounded) {
                return solver.vars.len() == 1 && solver.vars[result].upper.iter().all(is_object);
            }
            if !matches!(mode, ChainResult::Nullary | ChainResult::FixedNullary) { return false; }
            return solver.vars[result].upper.iter().all(|bound| {
                is_object(bound) || bound.declared_name().is_some_and(|name| {
                    solver.classes.get(name).is_ok_and(|c| c.flags & INTERFACE != 0)
                })
            });
        }
        // For <X> X first(X, X), a null sibling supplies no
        // additional bound. Follow the remaining argument as for id.
        let arg = match args.as_slice() {
            [arg] => arg,
            [arg, Expr::Null] | [Expr::Null, arg]
                if solver.vars.len() == 1 && method.flags & VARARGS == 0
                    && !method.raw_receiver && !method.fixed_parameters
                    && sig.params.len() == 2 && sig.params.iter().all(|p| *p == sig.result)
                    && solver.vars[result].upper.iter().all(is_object) =>
            {
                expr = arg;
                continue;
            }
            _ => return false,
        };
        if matches!(mode, ChainResult::Unbounded) && solver.vars.len() != 1 {
            return false;
        }
        if !matches!(mode, ChainResult::Nullary | ChainResult::FixedNullary) && !method.raw_receiver && !method.fixed_parameters
            && method.flags & VARARGS == 0 && solver.vars.len() == 2
            && let [param] = sig.params.as_slice()
            && let Some(input) = ivar(param)
            && input != result && solver.vars[input].upper.iter().all(is_object)
            && solver.vars[result].upper.iter().all(|ty| is_object(ty) || ivar(ty) == Some(input))
        {
            // low(x) can return a fresh subtype of x. An identity call
            // id(x) returns x itself and never enters this branch.
            if let ChainResult::Independent(param) | ChainResult::Branch(param) = mode
                && (matches!(arg, Expr::Name(n, _) if n == param)
                    || matches!(arg, Expr::New(_, args, false, _) if args.values.is_empty())
                    || matches!(arg, Expr::ReferenceCast(Type::Object(_), value, ..) if matches!(**value, Expr::Null)))
            {
                return true;
            }
            // For <X,Y> Y consume(X) or <X,Y extends X> Y low(X), literals
            // and nullary calls cannot constrain the lambda parameter.
            // Otherwise follow only calls forwarding the original parameter.
            if matches!(arg, Expr::Null | Expr::Boolean(_) | Expr::Char(_) | Expr::Int(_)
                | Expr::Long(_) | Expr::Float(_) | Expr::Double(_) | Expr::String(_))
                || matches!(arg, Expr::Call(None, _, args, _, _) if args.is_empty())
                || !ctx.generic_overload && fixed_factory(ctx, arg, FactoryUse::Forwarded)
            {
                return true;
            }
            expr = arg;
            continue;
        }
        // A second variable bounded by X can still constrain X when
        // the overload target reaches a nested identity invocation.
        if matches!(mode, ChainResult::Branch(_)) && solver.vars.len() != 1 {
            return false;
        }
        if sig.params != [sig.result] || !solver.vars[result].upper.iter().all(is_object) {
            return false;
        }
        expr = arg;
    }
    match mode {
        ChainResult::Nullary | ChainResult::FixedNullary | ChainResult::Detached => false,
        ChainResult::Identity(param) => matches!(expr, Expr::Name(n, _) if n == param),
        ChainResult::Independent(_) | ChainResult::Branch(_) | ChainResult::Unbounded => matches!(expr, Expr::Null),
    }
}

// A nullary <X> X factory supplies no proper lower bound to the middle
// variable. A raw receiver or explicit instantiation loses that freedom.
fn unconstrained_chain_input(ctx: &Context<'_, '_>, expr: &Expr) -> bool {
    let Expr::Call(receiver, name, args, None, _) = expr else { return false };
    if !args.is_empty() { return false; }
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args)
        else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters
        || !generic_result(method) || method.flags & VARARGS != 0
    {
        return false;
    }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    ivar(&sig.result).is_some_and(|r| solver.vars.len() == 1
        && solver.vars[r].upper.iter().all(is_object))
}

// A trailing unbounded parameter absent from the invocation's inputs
// does not constrain the three variables of the callback chain.
fn simple_callback_vars(
    solver: &Solver<'_, '_, '_>,
    own: usize,
    result: usize,
    params: &[Type],
) -> bool {
    if own == 3 { return true; }
    if own < 3 || result != 2 || !solver.vars.iter_from(3).take(own - 3).all(|v| {
        v.upper.iter().all(is_object) && v.lower.is_empty() && v.eq.iter().all(is_object)
    }) {
        return false;
    }
    !params.iter().any(|p| {
        let mut used = false;
        visit(p, &mut |i| used |= i >= 3);
        used
    })
}

fn chain_callback(
    ctx: &Context<'_, '_>,
    args: &[Expr],
    solver: &Solver<'_, '_, '_>,
    sig: &MethodType,
    result: usize,
) -> bool {
    let Some((Expr::Lambda(lambda), prefix)) = args.split_last() else { return false };
    let Some((formal, params)) = sig.params.split_last() else { return false };
    let Some(mid) = solver.declared_parent(result) else { return false };
    let Some(input) = solver.declared_parent(mid) else { return false };
    if prefix.len() != params.len() || params.first().and_then(ivar) != Some(input)
        || params.iter().any(|p| {
            let mut linked = false;
            visit(p, &mut |i| linked |= i == result);
            linked
        })
    {
        return false;
    }
    let Ok((_, inputs, output)) = ctx.functional_signature(formal) else { return false };
    let nullary = matches!(prefix.first(), Some(Expr::Call(_, _, args, None, _)) if args.is_empty());
    // In U -> U, returning the argument (directly or through id) adds
    // no new lower bound. Both checks below may need the same chain.
    let identity = std::cell::LazyCell::new(|| {
        nullary
            && inputs.as_slice() == std::slice::from_ref(&output)
            && lambda.explicit_types.is_empty()
            && lambda.params.len() == 1
            && specificity::lambda_results(lambda).iter().all(|e| {
                specificity::all_results(e, &mut |part| {
                    matches!(part, Expr::Null)
                        || forwarded_chain_result(ctx, part, ChainResult::Identity(&lambda.params[0]))
                })
            })
    });
    // For U -> V with V extends U extends T, a result independent
    // of the lambda input imposes no constraint on U before invocation
    // typing. An additional declared bound can still constrain it.
    if nullary && matches!(prefix, [_] | [_, Expr::Null])
        && input < mid && mid < result
        && solver.vars[input].upper.iter().all(is_object)
        && solver.vars[mid].declared_upper_count == 1
        && solver.vars[result].declared_upper_count == 1
        && ivar(&output) == Some(result)
        && inputs.len() == 1
        && lambda.explicit_types.is_empty() && lambda.params.len() == 1
    {
        let results = specificity::lambda_results(lambda);
        // A single result with a proper input type adds no bound
        // through the parameter. Separate returns can constrain V
        // independently, even when one of them returns null.
        if proper(&inputs[0]) && results.len() == 1
            || ivar(&inputs[0]) == Some(mid) && results.iter().all(|e| {
                specificity::all_results(e, &mut |part| {
                    forwarded_chain_result(ctx, part, ChainResult::Independent(&lambda.params[0]))
                })
            })
        {
            return true;
        }
    }
    let relaxed = prefix.iter().skip(1).any(|arg| !matches!(arg, Expr::Null));
    if relaxed {
        // For <T,U extends T,V extends U> V call(T,U,Function<P,U>),
        // an unconstrained U argument behaves like null when the first
        // call contributes no argument constraints. A different solving
        // order or a dependent P may instead constrain U through V.
        //
        // For V -> U, a nullary result cannot constrain the input
        // through the lambda parameter. A forwarding invocation also
        // needs the simple signature for which the caller can widen
        // matching fresh bounds when attributing the lambda.
        // A second T supplied by an unconstrained factory also adds no
        // lower bound for V -> U. Keep the ordinary check for mixed
        // prefixes, multiple results and variable arity factories.
        let repeated = matches!(params, [_, p] if ivar(p) == Some(input))
            && matches!(inputs.as_slice(), [p] if ivar(p) == Some(result));
        let independent = || {
            if ctx.generic_overload || !lambda.explicit_types.is_empty() || lambda.params.len() != 1
                || !matches!(inputs.as_slice(), [p] if ivar(p) == Some(result))
            {
                return false;
            }
            let results = specificity::lambda_results(lambda);
            let simple = simple_callback_vars(solver, solver.vars.len(), result, &sig.params)
                && matches!(results.as_slice(), [e] if sole_non_null_result(e).is_some());
            if repeated && (!simple || !solver.vars[input].upper.iter().all(is_object)
                || recursive_factory(ctx, &prefix[0]).is_none()) {
                return false;
            }
            results.iter().all(|e| {
                specificity::all_results(e, &mut |part| {
                    if matches!(part, Expr::Null) { return true; }
                    let direct = matches!(part, Expr::Call(_, _, a, None, _) if a.is_empty());
                    if !simple && !direct { return false; }
                    let extra = solver.vars.len() > 3;
                    let mode = if !direct && (extra || formal.direct_wildcard().is_some()) {
                        // A branch may select a separate target. In the
                        // extended chain keep a concrete first bound too.
                        if !matches!(e, Expr::Call(..))
                            || extra && (!solver.vars[input].upper.iter().all(is_object)
                                || recursive_factory(ctx, &prefix[0]).is_none())
                            || !forwarded_chain_result(ctx, &prefix[0], ChainResult::FixedNullary)
                        {
                            return false;
                        }
                        ChainResult::FixedNullary
                    } else if repeated {
                        ChainResult::FixedNullary
                    } else {
                        ChainResult::Nullary
                    };
                    forwarded_chain_result(ctx, part, mode)
                })
            })
        };
        if !(input < mid && mid < result)
            || ivar(&output) != Some(mid)
            || !inputs.iter().all(proper) && !*identity && !independent()
            || !nullary
            || !prefix.iter().zip(params).skip(1).all(|(arg, param)| {
                matches!(arg, Expr::Null)
                    || (ivar(param) == Some(mid) || repeated) && unconstrained_chain_input(ctx, arg)
            })
        {
            return false;
        }
    }
    (ivar(&output) == Some(mid)
        && (inputs.is_empty() || ivar(&output).is_some_and(|mid| {
            // A callback may constrain the middle variable independently
            // of the narrower invocation result. Preserve declaration
            // order when javac resolves the parent before the result.
            let uses = |i| inputs.iter().any(|p| {
                let mut seen = false;
                visit(p, &mut |j| seen |= i == j);
                seen
            });
            input < mid && mid < result
                && solver.vars[mid].lower.iter().all(|b| ivar(b) == Some(result))
                && (!uses(mid) || uses(result) || *identity)
        })))
        || inputs.iter().any(|t| ivar(t) == Some(input))
        || specificity::lambda_results(lambda).iter().all(|e| {
            specificity::all_results(e, &mut |part| matches!(part, Expr::Null)
                || matches!(part, Expr::Call(_, _, args, None, _) if args.is_empty())
                || forwarded_chain_result(ctx, part, ChainResult::Nullary)
                || !ctx.generic_overload && input < mid && mid < result && solver.vars.len() == 3
                    && (params.len() == 1 || matches!(params, [_, u] if ivar(u) == Some(mid)))
                    && fixed_factory(ctx, part, FactoryUse::Direct))
        })
}

// A second level of argument constraints can fix the callback
// independently of the target of the conditional or switch.
fn simple_branch_result(ctx: &Context<'_, '_>, part: &Expr) -> bool {
    let Expr::Call(None, name, args, None, _) = part else { return matches!(part, Expr::Null) };
    match args.as_slice() {
        [Expr::Null | Expr::Name(..) | Expr::Boolean(_) | Expr::Char(_)
            | Expr::Int(_) | Expr::Long(_) | Expr::Float(_) | Expr::Double(_)
            | Expr::String(_)] => return true,
        [arg @ Expr::Call(None, _, inner, None, _)]
            if inner.is_empty() || !ctx.generic_overload && fixed_factory(ctx, arg, FactoryUse::Forwarded) => {}
        _ => return false,
    }
    let Some((_, methods)) = invoked_methods(ctx, None, name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    let mut forward = Solver::new(ctx.classes);
    let Some(sig) = forward.method_type(method.owner, None, method) else { return false };
    let Some(x) = ivar(&sig.result) else { return false };
    // low(X) or consume(X) introduces a separate output. For an
    // identity X f(X), allow only direct children of X and their
    // children. Additional variables may require fresh bounds.
    if sig.params.as_slice() != std::slice::from_ref(&sig.result) {
        return forward.vars.len() == 2;
    }
    if !forward.vars[x].upper.iter().all(is_object) { return false; }
    (0..forward.vars.len()).all(|i| {
        i == x || forward.declared_parent(i).is_some_and(|parent| {
            parent == x || forward.declared_parent(parent) == Some(x)
        })
    })
}

// For id(call(..., lambda)), Object supplies no bounds of its own.
// A class or array target can conflict with a fresh class bound.
// An interface may participate in the glb, so keep ordinary resolution.
pub(in crate::compile) fn identity_overloads(
    ctx: &Context<'_, '_>,
    methods: &[calls::Candidate<'_>],
    arg: &Expr,
) -> bool {
    let Expr::Call(_, _, args, None, _) = arg else { return false };
    if identity_operand(args).is_none() { return false; }
    let mut fallback = false;
    for m in methods {
        let [param] = m.params.as_slice() else { return false };
        if m.generic() || m.flags & VARARGS != 0 { return false; }
        if is_object(param) {
            fallback = true;
        } else if !matches!(param, Type::Array(..)) {
            let Some(name) = param.declared_name() else { return false };
            if !proper_class(param) || !ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0) {
                return false;
            }
        }
    }
    // A multi-argument call can also convert the nested result. Only
    // treat it as transparent when all parameters use the result variable.
    fallback && (args.len() == 1 || identity_signature(ctx, arg))
}

// A non-overloaded <X> X id(X) lifts the inner result into the lower
// bounds of X without adding any constraints on the callback.
pub(in crate::compile) fn identity_method(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    matches!(arg, Expr::Call(_, _, args, None, _) if args.len() == 1)
        && identity_signature(ctx, arg)
}

fn identity_signature(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    forwarding_method(ctx, arg, false).is_some()
}

enum Forwarding { Fixed, Varargs }

fn forwarding_method(ctx: &Context<'_, '_>, arg: &Expr, allow_varargs: bool) -> Option<Forwarding> {
    forwarding_origin(ctx, arg, allow_varargs).map(|(kind, _)| kind)
}

pub(super) fn matching_identity(ctx: &Context<'_, '_>, arg: &Expr, binary: bool) -> bool {
    matches!(arg, Expr::Call(_, _, args, None, _) if args.len() == 1)
        && forwarding_origin(ctx, arg, false).is_some_and(|(_, b)| b == binary)
}

fn forwarding_origin(ctx: &Context<'_, '_>, arg: &Expr, allow_varargs: bool) -> Option<(Forwarding, bool)> {
    let Expr::Call(receiver, name, args, None, _) = arg else { return None };
    let (site, methods) = invoked_methods(ctx, receiver.as_deref(), name, args)?;
    let [method] = methods.as_slice() else { return None };
    let kind = forwarding_signature(ctx, site.as_ref(), method, args.len(), allow_varargs)?;
    Some((kind, method.owner.source.is_none()))
}

fn forwarding_signature(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, method: &calls::Candidate<'_>,
    arity: usize, allow_varargs: bool,
) -> Option<Forwarding> {
    let varargs = method.flags & VARARGS != 0;
    if method.raw_receiver || method.fixed_parameters || varargs && !allow_varargs {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    if solver.vars.len() != 1 || ivar(&sig.result) != Some(0) || !solver.vars[0].upper.iter().all(is_object) {
        return None;
    }
    if varargs {
        return matches!(sig.params.as_slice(), [Type::Array(component, _)] if **component == sig.result)
            .then_some(Forwarding::Varargs);
    }
    (sig.params.len() == arity && sig.params.iter().all(|p| *p == sig.result))
        .then_some(Forwarding::Fixed)
}

// A recursive interface bound prevents the factory call from matching
// the fixed array parameter. The single argument is a varargs element.
fn fresh_element(ctx: &Context<'_, '_>, child: &Expr, forwarded: bool) -> bool {
    // During attribution a dependent variable must retain the enclosing
    // target. Substituting Object here can invalidate a forwarded call.
    let position = if forwarded { FactoryPosition::Input } else { FactoryPosition::Element };
    matches!(child, Expr::Call(None, _, _, None, _))
        && factory_variable(ctx, child, position).is_some_and(|f| f.vars[0].recursive_upper(0))
}

fn identity_operand(args: &[Expr]) -> Option<&Expr> {
    // Only one argument can supply fresh inference variables. Standalone
    // siblings still contribute their lower bounds to the shared result.
    let mut operand = None;
    for arg in args {
        match arg {
            Expr::Call(_, _, inner, None, _) if matches!(inner.last(), Some(Expr::Lambda(_))) => {
                if operand.replace(arg).is_some() { return None; }
            }
            _ if !standalone_sibling(arg) => return None,
            _ => {}
        }
    }
    operand
}

fn identity_chain(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    let Expr::Call(receiver, name, args, None, _) = arg else { return false };
    let Some(inner) = identity_operand(args) else { return false };
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
    let mode = match methods.as_slice() {
        [method] if forwarding_signature(ctx, site.as_ref(), method, args.len(), false).is_some() =>
            ChainSite::Identity,
        [_, _] if array_identity_pair(ctx, site.as_ref(), &methods, args) => ChainSite::ArrayTarget,
        _ => return false,
    };
    chain_argument(ctx, inner, mode)
}

// The fixed array overload and <X> X id(X) compete before the enclosing
// call can use the identity result. Never assume an overloaded call is
// transparent without checking its signature and the nested constraints.
pub(in crate::compile) fn array_identity_pair(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, methods: &[calls::Candidate<'_>], args: &[Expr],
) -> bool {
    let [Expr::Call(_, _, inner, None, _)] = args else { return false };
    if !matches!(inner.last(), Some(Expr::Lambda(_))) { return false; }
    array_identity_signatures(ctx, receiver, methods)
}

// When V <: U <: T and the second argument contributes no bound on U,
// resolving the fresh pair under an unbounded generic invocation can
// leave U with V as an additional upper bound. A direct Object argument
// does not introduce this extra inference step.
pub(in crate::compile) fn fresh_parent_conflict(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, methods: &[calls::Candidate<'_>], arg: &Expr,
) -> Option<ForwardConflict> {
    let Expr::Call(_, _, args, None, _) = arg else { return None };
    let [first, second, Expr::Lambda(_)] = args.as_slice() else { return None };
    if methods.iter().any(|m| m.flags & VARARGS != 0) {
        return None;
    }
    let mut generic = methods.iter().filter(|m| m.generic());
    let method = generic.next()?;
    if generic.next().is_some() || method.raw_receiver || method.fixed_parameters { return None; }
    let mut outer = Solver::new(ctx.classes);
    let ty = outer.method_type(method.owner, receiver, method)?;
    if !matches!(ty.params.as_slice(), [p] if ivar(p) == Some(0))
        || !matches!(outer.vars.len(), 1 | 2) || ivar(&ty.result) != Some(outer.vars.len() - 1)
        || !outer.vars.iter().all(|v| v.upper.iter().all(is_object)) { return None; }
    if recursive_sibling(ctx, first) { return fresh_parent_pair(ctx, arg); }
    // With two T formals, either argument can supply the recursive
    // input. The T,U form is still checked in declaration order.
    if !recursive_sibling(ctx, second) { return None; }
    fresh_parent_pair_ordered(ctx, arg, true)
}

// An unbounded factory contributes no proper input. When the second
// argument also leaves U open, the identity invocation resolves to
// Object before a more specific target can constrain V.
pub(in crate::compile) fn object_parent_result(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, method: &calls::Candidate<'_>, args: &[Expr],
) -> bool {
    let [input @ Expr::Call(_, _, nested, None, _)] = args else { return false };
    let [first, _, Expr::Lambda(_)] = nested.as_slice() else { return false };
    forwarding_signature(ctx, receiver, method, 1, false).is_some()
        && (matches!(first, Expr::Null) || unconstrained_chain_input(ctx, first))
        && fresh_parent_pair(ctx, input).is_some()
}

// When both T inputs are unbounded factories, the nested V resolves
// to Object. A sibling can still force a narrower input on the generic
// fallback. Only check this after a fixed overload has been ruled out.
pub(in crate::compile) fn branch_input_conflict(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, method: &calls::Candidate<'_>, args: &[Expr],
    owner: &Class,
) -> Option<String> {
    let call @ Expr::Call(_, _, inner, None, _) = free_result_argument(ctx, args)? else { return None; };
    let [first, _, Expr::Lambda(_)] = inner.as_slice() else { return None; };
    if !free_result_signature(ctx, receiver, method)
        || !(matches!(first, Expr::Null) || unconstrained_chain_input(ctx, first)) { return None; }
    let pair = fresh_parent_pair(ctx, call)?;

    fn collect(ctx: &Context<'_, '_>, part: &Expr, bounds: &mut Vec<Type>) -> Option<()> {
        match part {
            Expr::Call(..) | Expr::Null => return Some(()),
            Expr::Conditional(_, yes, no, _) if has_implicit_call_result(part) || !standalone_conditional(ctx, yes, no) => {
                collect(ctx, yes, bounds)?;
                return collect(ctx, no, bounds);
            }
            Expr::Switch(s) => {
                for arm in specificity::switch_results(s) { collect(ctx, arm, bounds)?; }
                return Some(());
            }
            _ => {}
        }
        let ty = ctx.probe_value_type(part)?;
        let ty = boxed(&ty).unwrap_or(ty);
        bounds.push(types::capture_conversion(ctx.classes, ty, part));
        Some(())
    }
    let mut bounds = Vec::new();
    collect(ctx, &args[0], &mut bounds)?;
    let input = if bounds.is_empty() { None } else {
        Some(types::common_reference_type(ctx.classes, &bounds)?)
    };
    // A recursive sibling keeps the parent pair fresh unless a
    // standalone result supplies a usable bound for the sibling.
    if specificity::all_results(&args[0], &mut |part| {
        if std::ptr::eq(part, call) { return true; }
        let Some((mut solver, result)) = sibling_factory(ctx, part) else { return true; };
        !solver.vars[0].recursive_upper(0) || input.as_ref().is_some_and(|ty| {
            solver.add_upper(result, ty.clone()).is_ok() && solver.solution().is_some()
        })
    }) {
        return object_branch_conflict(ctx, &input?, owner);
    }
    Some(if ctx.diagnostics.is_some() {
        pair.raw(ctx.classes, &object())
    } else {
        pair.plain(ctx.classes, &object(), owner, ctx.lambda_site.is_some())
    })
}

fn fresh_parent_pair(ctx: &Context<'_, '_>, arg: &Expr) -> Option<ForwardConflict> {
    fresh_parent_pair_ordered(ctx, arg, false)
}

fn fresh_parent_pair_ordered(ctx: &Context<'_, '_>, arg: &Expr, swapped: bool) -> Option<ForwardConflict> {
    let Expr::Call(site, name, args, None, _) = arg else { return None };
    let [_, second, Expr::Lambda(l)] = args.as_slice() else { return None };
    if l.params.len() != 1 || !l.explicit_types.is_empty() { return None; }
    let (owner, calls) = invoked_methods(ctx, site.as_deref(), name, args)?;
    let [callee] = calls.as_slice() else { return None };
    if !callee.generic() || callee.fixed_parameters || callee.flags & VARARGS != 0 { return None; }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(callee.owner, owner.as_ref(), callee)?;
    if solver.vars.len() <= 3 { return None; }
    let sibling = if swapped { &args[0] } else { second };
    let (t, u, v) = parent_chain_siblings(ctx, &solver, &sig, std::slice::from_ref(sibling), false)?;
    if ivar(&sig.params[1]) != Some(t) && !matches!(second, Expr::Null) { return None; }
    Some(ForwardConflict { inferred: solver.vars[u].name.clone(), child: solver.vars[v].name.clone() })
}

fn standalone_sibling(expr: &Expr) -> bool {
    !matches!(expr, Expr::Call(..) | Expr::Conditional(..) | Expr::Switch(_) | Expr::New(_, _, true, _)
        | Expr::MemberNew(..) | Expr::Anonymous(..)) && !poly(expr)
}

// A null argument gives no lower bound, including in the fixed
// arity invocation of a varargs factory. The upper bounds still
// participate in applicability of the enclosing invocation.
fn sibling_factory<'a>(ctx: &Context<'a, '_>, part: &Expr) -> Option<(Solver<'a, 'a, 'a>, usize)> {
    let Expr::Call(site, name, args, None, _) = part else { return None };
    if args.is_empty() {
        return recursive_factory(ctx, part)
            .or_else(|| factory_variable(ctx, part, FactoryPosition::Element))
            .map(|solver| (solver, 0));
    }
    if !matches!(args.as_slice(), [Expr::Null]) { return None; }
    let (owner, methods) = invoked_methods(ctx, site.as_deref(), name, args)?;
    let [method] = methods.as_slice() else { return None };
    if method.raw_receiver || method.fixed_parameters { return None; }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, owner.as_ref(), method)?;
    let [param] = sig.params.as_slice() else { return None };
    let param = match param {
        Type::Array(t, _) if method.flags & VARARGS != 0 => t.as_ref(),
        p => p,
    };
    if ivar(param) != Some(0) { return None; }
    match (solver.vars.len(), ivar(&sig.result)) {
        (1, Some(0)) => Some((solver, 0)),
        // A target constrains Y, while the recursive bound belongs to X.
        (2, Some(1)) if solver.declared_parent(1) == Some(0)
            && solver.vars[1].declared_upper_count == 1 => Some((solver, 1)),
        _ => None,
    }
}

fn recursive_sibling(ctx: &Context<'_, '_>, part: &Expr) -> bool {
    sibling_factory(ctx, part).is_some_and(|(s, _)| s.vars[0].recursive_upper(0))
}

pub(in crate::compile) fn free_result_argument<'a>(ctx: &Context<'_, '_>, args: &'a [Expr]) -> Option<&'a Expr> {
    let [arg] = args else { return None };
    match arg {
        Expr::Call(..) => Some(arg),
        Expr::Conditional(..) | Expr::Switch(_) => {
            // Only one branch may supply callback bounds. Standalone
            // siblings still contribute their ordinary lower bounds.
            // A factory with no proper input contributes no proper lower bound.
            let mut call = None;
            let mut factories = false;
            if !specificity::all_results(arg, &mut |part| match part {
                _ if standalone_sibling(part) => true,
                Expr::Call(_, _, inner, None, _) if matches!(inner.as_slice(), [] | [Expr::Null]) => {
                    factories = true;
                    true
                }
                Expr::Call(_, _, inner, None, _) if matches!(inner.last(), Some(Expr::Lambda(_))) =>
                    call.replace(part).is_none(),
                _ => false,
            }) { return None; }
            let callback = call?;
            if scoped_branch(arg) { return None; }
            if factories && !specificity::all_results(arg, &mut |part| {
                standalone_sibling(part) || std::ptr::eq(part, callback) || sibling_factory(ctx, part).is_some()
            }) { return None; }
            Some(callback)
        }
        _ => None,
    }
}

// In a three-variable T,T chain the unbounded input can be
// first. Selection and lambda attribution need the same factory.
fn second_parent_input(
    ctx: &Context<'_, '_>, solver: &Solver<'_, '_, '_>, sig: &MethodType, first: &Expr,
) -> bool {
    solver.vars.len() == 3 && repeated_callback_input(ctx, solver, sig, first)
}

fn repeated_callback_input(
    ctx: &Context<'_, '_>, solver: &Solver<'_, '_, '_>, sig: &MethodType, first: &Expr,
) -> bool {
    (solver.vars.len() == 3 || !ctx.generic_parent)
        && sig.params.first() == sig.params.get(1)
        && parent_chain_siblings(ctx, solver, sig, std::slice::from_ref(first), false).is_some()
}

pub(in crate::compile) fn free_callback_parent(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    let Expr::Call(site, name, inner, None, _) = arg else { return false };
    let Some((owner, methods)) = invoked_methods(ctx, site.as_deref(), name, inner) else { return false };
    let [method] = methods.as_slice() else { return false };
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, owner.as_ref(), method) else { return false };
    parent_callback_variables(ctx, &solver, &sig, inner).is_some_and(|(_, mid, _)| ivar(&sig.params[1]) == Some(mid))
        || matches!(inner.as_slice(), [first, second, _] if second_parent_input(ctx, &solver, &sig, first)
            && recursive_sibling(ctx, second))
}

// In <X,Y> Y f(X), the invocation target constrains Y independently
// of the argument. Such a fallback leaves the argument unbounded.
pub(in crate::compile) fn free_result_overload(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, methods: &[calls::Candidate<'_>], arg: &Expr,
) -> bool {
    let Expr::Call(_, _, inner, None, _) = arg else { return false };
    match inner.as_slice() {
        [Expr::Call(..), Expr::Call(..), Expr::Lambda(_)] => {}
        [Expr::Null, second, Expr::Lambda(_)] if recursive_sibling(ctx, second) => {}
        _ => return false,
    }
    methods.iter().any(|m| free_result_signature(ctx, receiver, m))
}

pub(in crate::compile) fn identity_parent_input(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, methods: &[calls::Candidate<'_>], args: &[Expr],
) -> bool {
    let [method] = methods else { return false };
    let [first, second, Expr::Lambda(_)] = args else { return false };
    forwarding_signature(ctx, receiver, method, 1, false).is_some()
        && (matches!(first, Expr::Null) || unconstrained_chain_input(ctx, first))
        && recursive_sibling(ctx, second)
}

pub(in crate::compile) fn free_result_signature(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, m: &calls::Candidate<'_>,
) -> bool {
    if !m.generic() || m.raw_receiver || m.fixed_parameters || m.flags & VARARGS != 0 { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(m.owner, receiver, m) else { return false };
    solver.independent_input(&sig.params, &sig.result)
}

// An array cannot implement a recursive interface. Only the generic
// identity can accept this factory, so a numeric return on the array
// overload must not force a conditional into standalone attribution.
pub(in crate::compile) fn recursive_identity_call(
    ctx: &Context<'_, '_>, expr: &Expr, methods: &[calls::Candidate<'_>],
) -> bool {
    let Expr::Call(None, _, args, None, _) = expr else { return false };
    let [child] = args.as_slice() else { return false };
    array_identity_signatures(ctx, None, methods)
        && factory_variable(ctx, child, FactoryPosition::Input).is_some_and(|f| f.vars[0].recursive_upper(0))
}

// For <X extends F<X>, Y extends X> X make(), Y has no lower bound.
// Resolving Y together with a standalone identity parameter can reject
// the only applicable overload. No array implements F<X>.
pub(in crate::compile) fn dependent_identity_argument(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, methods: &[calls::Candidate<'_>], args: &[Expr],
) -> bool {
    let [arg @ Expr::Call(None, _, inner, None, _)] = args else { return false };
    inner.is_empty() && array_identity_signatures(ctx, receiver, methods)
        && factory_variable(ctx, arg, FactoryPosition::Element)
            .is_some_and(|f| f.vars.len() == 2 && f.vars[0].recursive_upper(0))
}

// V <: U <: T. The independent factory in the callback supplies
// a lower bound on U, not on V. Do not bind U to the first input's
// fresh type. V can still be constrained by the invocation target.
pub(in crate::compile) fn dependent_factory_target(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>,
    args: &[Expr], target: Option<&Type>,
) -> Option<Type> {
    let [first @ Expr::Call(..), Expr::Call(..), callback] = args else { return None };
    if ctx.factory_callback_site.is_none() || ctx.call_parens.last().copied().flatten() != ctx.factory_callback_site
        || !method.generic() || method.flags & VARARGS != 0 || !dependent_callback(ctx, callback, first) {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    if solver.vars.len() <= 3 { return None; }
    let (_, mid, result) = parent_callback_variables(ctx, &solver, &sig, args)?;
    if ivar(&sig.params[1]) != Some(mid) || recursive_factory(ctx, first).is_none() { return None; }
    let mut output = vec![object(); solver.vars.len()];
    if let Some(t) = target.or(method.inference_target.as_ref())
        && proper(t) && t.reference()
    {
        output[result] = t.clone();
    }
    Some(uncapture(&Solver::apply(&sig.params[2], &output), callback))
}

fn dependent_callback(ctx: &Context<'_, '_>, arg: &Expr, first: &Expr) -> bool {
    let Expr::Lambda(l) = arg else { return false };
    if l.params.len() != 1 || !l.explicit_types.is_empty() { return false; }
    let mut results = specificity::lambda_results(l);
    results.retain(|e| !matches!(e, Expr::Null));
    let [result] = results.as_slice() else { return false };
    if !isolated_callback(l, result) { return false; }
    let Some(Expr::Call(None, name, items, None, _)) = sole_non_null_result(result) else { return false };
    let Some((site, methods)) = invoked_methods(ctx, None, name, items) else { return false };
    if dependent_identity_argument(ctx, site.as_ref(), &methods, items) { return true; }
    let [child] = items.as_slice() else { return false };
    varargs_forwarder(ctx, site.as_ref(), &methods)
        && factory_variable(ctx, first, FactoryPosition::Input).is_some_and(|f| f.vars[0].recursive_upper(0))
        && factory_variable(ctx, child, FactoryPosition::Element)
            .is_some_and(|f| f.vars.len() == 2 && f.vars[0].recursive_upper(0))
}

// In a single-argument call to <A> A take(A...), the fresh result of
// the nested factory supplies the component type of the synthetic array.
fn varargs_forwarder(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, methods: &[calls::Candidate<'_>],
) -> bool {
    let [method] = methods else { return false };
    matches!(forwarding_signature(ctx, receiver, method, 1, true), Some(Forwarding::Varargs))
}

fn array_identity_signatures(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, methods: &[calls::Candidate<'_>],
) -> bool {
    let [a, b] = methods else { return false };
    let (generic, fixed) = if a.generic() { (a, b) } else { (b, a) };
    generic.generic() && !fixed.generic() && fixed.flags & VARARGS == 0
        && matches!(fixed.params.as_slice(), [Type::Array(..)])
        && forwarding_signature(ctx, receiver, generic, 1, false).is_some()
}

pub(in crate::compile) fn unscoped_callback_argument(expr: &Expr) -> Option<&Expr> {
    let result = sole_non_null_result(expr)?;
    // The caller will look up the method in the enclosing scope.
    (matches!(result, Expr::Call(..)) && !scoped_branch(expr)).then_some(result)
}

pub(super) fn sole_non_null_result(expr: &Expr) -> Option<&Expr> {
    let mut result = None;
    if !specificity::all_results(expr, &mut |part| {
        matches!(part, Expr::Null) || result.replace(part).is_none()
    }) {
        return None;
    }
    result
}

// V extends U extends T with a single U -> V callback. Both target
// typing and overload selection need the declaration order of T, U, V.
pub(super) fn linked_variables(
    ctx: &Context<'_, '_>,
    solver: &Solver<'_, '_, '_>,
    sig: &MethodType,
) -> Option<(usize, usize, usize)> {
    if sig.params.len() != 3 { return None; }
    linked_callback_variables(ctx, solver, sig)
}

// The same dependency exists if the parameter of type U is omitted.
pub(super) fn linked_callback_variables(
    ctx: &Context<'_, '_>,
    solver: &Solver<'_, '_, '_>,
    sig: &MethodType,
) -> Option<(usize, usize, usize)> {
    let [first, middle @ .., formal] = sig.params.as_slice() else { return None; };
    let r = ivar(&sig.result)?;
    let mid = solver.declared_parent(r)?;
    let t = solver.declared_parent(mid)?;
    let (_, inputs, output) = ctx.functional_signature(formal).ok()?;
    if ivar(first) != Some(t) || middle.len() > 1 || middle.first().is_some_and(|p| ivar(p) != Some(mid))
        || !matches!(inputs.as_slice(), [input] if ivar(input) == Some(mid)) || output != sig.result
        || !solver.vars[t].upper.iter().all(is_object)
        || solver.vars[mid].declared_upper_count != 1 || solver.vars[r].declared_upper_count != 1
    {
        return None;
    }
    Some((t, mid, r))
}

// A superinterface may contribute another instantiation of an
// existing recursive bound (for example Comparable<String>).
pub(in crate::compile) fn plain_interface_target(ctx: &Context<'_, '_>, name: &str) -> bool {
    ctx.classes.get(name).is_ok_and(|c| {
        c.flags & INTERFACE != 0 && c.interfaces.is_empty()
            && !c.signature.as_deref().is_some_and(|s| s.starts_with('<'))
    })
}

enum ChainSite<'a> {
    Ordinary,
    InterfaceVariable,
    Unbounded { array: bool },
    Identity,
    // None denotes the implicit Object target during argument typing.
    Branch(Option<&'a Type>),
    ObjectPair { class: bool },
    Argument(&'a Type),
    ArrayTarget,
    FreeResult,
}

pub(super) fn recursive_factory<'a>(ctx: &Context<'a, '_>, first: &Expr) -> Option<Solver<'a, 'a, 'a>> {
    let input = single_variable_factory(ctx, first)?;
    input.vars[0].recursive_upper(0).then_some(input)
}

pub(super) fn single_variable_factory<'a>(ctx: &Context<'a, '_>, first: &Expr) -> Option<Solver<'a, 'a, 'a>> {
    factory_variable(ctx, first, FactoryPosition::Any)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FactoryPosition { Any, Input, FreeInput, Result, LinkedResult, Element, BoxedInput, ScalarKey }

// For a factory wrapped by an identity call we also need its invocation
// mode and upper bounds. Check them on the same solver as the result.
fn factory_variable<'a>(
    ctx: &Context<'a, '_>, first: &Expr, position: FactoryPosition,
) -> Option<Solver<'a, 'a, 'a>> {
    let Expr::Call(receiver, name, inner, None, _) = first else { return None };
    if !inner.is_empty()
        && !(position == FactoryPosition::BoxedInput && matches!(inner.as_slice(), [Expr::Null]))
        && !(position == FactoryPosition::ScalarKey && matches!(inner.as_slice(), [v] if !poly_argument(ctx, v)))
    {
        return None;
    }
    let (owner, methods) = invoked_methods(ctx, receiver.as_deref(), name, inner)?;
    let [factory] = methods.as_slice() else { return None };
    if factory.raw_receiver || factory.fixed_parameters { return None; }
    let mut input = Solver::new(ctx.classes);
    let method = input.method_type(factory.owner, owner.as_ref(), factory)?;
    if ivar(&method.result) != Some(0) { return None; }
    // A null argument to <T extends Comparable<T>> T req(T) adds
    // no lower bound, just like a factory without arguments.
    if !inner.is_empty() && (factory.flags & VARARGS != 0
        || !matches!(method.params.as_slice(), [p] if *p == method.result))
    {
        return None;
    }
    // A factory returning X may declare Y extends X with no argument constraining Y.
    // It adds no bound on X when a fixed identity forwards the result
    // directly or an expanded identity takes it as an element.
    if input.vars.len() != 1 {
        if input.vars.len() != 2 || !matches!(position, FactoryPosition::Element | FactoryPosition::LinkedResult) {
            return None;
        }
        let mut linked = false;
        for bound in input.vars[0].upper.iter() {
            visit(bound, &mut |v| linked |= v == 1);
        }
        if linked { return None; }
        let dependent = &input.vars[1];
        if !dependent.upper.iter().take(dependent.declared_upper_count).map(ivar).eq([Some(0)]) {
            return None;
        }
    }
    // A non-null scalar can supply an independent array or recursive
    // bound. Retain joint inference unless the key has one class bound.
    if position == FactoryPosition::ScalarKey && !inner.is_empty()
        && !matches!(inner.as_slice(), [Expr::Null])
    {
        let upper = &input.vars[0].upper;
        if upper.len() != 1 || is_object(&upper[0]) || !matches!(&upper[0], Type::Object(name)
            if ctx.classes.get(name).is_ok_and(|c| c.flags & (INTERFACE | FINAL) == 0))
        {
            return None;
        }
    }
    // The callback result can use the fresh varargs component. An
    // independent first argument still needs its original erasure.
    if matches!(position, FactoryPosition::Input | FactoryPosition::FreeInput | FactoryPosition::Element) && factory.flags & VARARGS != 0
        && method.params.iter().any(|p| !proper(p))
    {
        return None;
    }
    if !matches!(position, FactoryPosition::Any | FactoryPosition::FreeInput
        | FactoryPosition::BoxedInput | FactoryPosition::ScalarKey) && !input.vars[0].upper.iter().all(|bound| {
        is_object(bound) || bound.declared_name().is_some_and(|name| {
            ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE != 0)
        })
    })
    {
        return None;
    }
    Some(input)
}

// Attribute the single result in the lambda's own scope. A call such
// as id(x) forwards that type, whereas low(x) can have a fresh subtype
// that still depends on its target.
fn fits_recursive_input(
    ctx: &Context<'_, '_>,
    first: &Expr,
    lambda: &Lambda,
    inputs: &[Type],
    sam: &Method,
) -> Option<bool> {
    let input = recursive_factory(ctx, first)?;
    let results = specificity::lambda_results(lambda);
    let [expr] = results.as_slice() else { return None };
    let mut part = sole_non_null_result(expr)?;
    if let Expr::Call(None, name, args, None, _) = part {
        let (site, methods) = invoked_methods(ctx, None, name, args)?;
        let [wrapper] = methods.as_slice() else { return None };
        let mut solver = Solver::new(ctx.classes);
        let sig = solver.method_type(wrapper.owner, site.as_ref(), wrapper)?;
        if sig.params.len() != args.len() || !sig.params.iter().all(|p| *p == sig.result) {
            return None;
        }
        part = match args.as_slice() {
            [p] | [p, Expr::Null] | [Expr::Null, p] => p,
            _ => return None,
        };
    }
    if !matches!(part, Expr::Name(n, _) if lambda.params.contains(n))
        && !matches!(part, Expr::ReferenceCast(_, inner, ..) if matches!(inner.as_ref(), Expr::Null))
        && !matches!(part, Expr::Int(_) | Expr::String(_) | Expr::Long(_) | Expr::Boolean(_)
            | Expr::Char(_) | Expr::Float(_) | Expr::Double(_))
    {
        return None;
    }
    let returns = ctx.lambda_returns(lambda, inputs, sam, probes::ReturnMode::Inference)?;
    Some(!returns.types.is_empty() && returns.diamonds.is_empty() && returns.types.iter().all(|ty| {
        let ty = boxed(ty).unwrap_or_else(|| ty.clone());
        matches!(&ty, Type::Object(_)) && !input.declared_conflict(0, &ty, &mut [None], false)
    }))
}

// For V <: U <: T, return the chain when the callback consumes V but
// returns U. Its result constrains the parent, not the invocation result.
pub(super) fn parent_callback_variables(
    ctx: &Context<'_, '_>,
    solver: &Solver<'_, '_, '_>,
    sig: &MethodType,
    args: &[Expr],
) -> Option<(usize, usize, usize)> {
    if args.len() != 3 { return None; }
    parent_callback_chain(ctx, solver, sig, args)
}

fn parent_callback_chain(
    ctx: &Context<'_, '_>,
    solver: &Solver<'_, '_, '_>,
    sig: &MethodType,
    args: &[Expr],
) -> Option<(usize, usize, usize)> {
    ordered_parent_chain(ctx, solver, sig, args, false)
}

pub(super) fn ordered_parent_chain(
    ctx: &Context<'_, '_>,
    solver: &Solver<'_, '_, '_>,
    sig: &MethodType,
    args: &[Expr],
    reversed: bool,
) -> Option<(usize, usize, usize)> {
    let [_, siblings @ .., _] = args else { return None };
    parent_chain_siblings(ctx, solver, sig, siblings, reversed)
}

fn parent_chain_siblings(
    ctx: &Context<'_, '_>, solver: &Solver<'_, '_, '_>, sig: &MethodType,
    siblings: &[Expr], reversed: bool,
) -> Option<(usize, usize, usize)> {
    let [first, middle @ .., formal] = sig.params.as_slice() else { return None };
    let r = ivar(&sig.result)?;
    let mid = solver.declared_parent(r)?;
    let input = solver.declared_parent(mid)?;
    let ordered = if reversed {
        solver.vars.len() == 3 && (input, mid, r) == (2, 1, 0)
    } else {
        input < mid && mid < r
    };
    if !ordered
        || !solver.vars[input].upper.iter().all(is_object)
        || solver.vars[mid].declared_upper_count != 1 || solver.vars[r].declared_upper_count != 1
        || !simple_callback_vars(solver, solver.vars.len(), r, &sig.params)
        || ivar(first) != Some(input)
        || middle.len() > 1 || middle.len() != siblings.len()
        || middle.first().is_some_and(|next| !matches!(ivar(next), Some(n) if n == mid || n == input))
        || siblings.first().is_some_and(|sibling| !matches!(sibling, Expr::Null) && !unconstrained_chain_input(ctx, sibling))
    {
        return None;
    }
    let (_, inputs, output) = ctx.functional_signature(formal).ok()?;
    (matches!(inputs.as_slice(), [p] if ivar(p) == Some(r)) && ivar(&output) == Some(mid))
        .then_some((input, mid, r))
}

// With V <: U <: T and a recursive input, the return target of a V -> U
// callback (or U -> V with a missing or null sibling) is fresh. Its erasure is
// visible at runtime if the callback returns a generic varargs invocation.
pub(in crate::compile) fn fresh_array_site(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
) -> Option<std::num::NonZeroUsize> {
    let [first @ Expr::Call(_, _, inner, None, _), siblings @ .., Expr::Lambda(l)] = args else { return None };
    if !inner.is_empty() || l.params.len() != 1 || !l.explicit_types.is_empty()
        || method.fixed_parameters || !method.generic() || method.flags & VARARGS != 0
        || !matches!(siblings, [] | [Expr::Null]) && !matches!(siblings, [Expr::Call(_, _, a, None, _)] if a.is_empty())
    {
        return None;
    }
    let site = returned_varargs(ctx, l)?;
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    // parent_callback_chain checks that any extra type variables
    // are unconstrained and absent from the parameter types.
    parent_callback_chain(ctx, &solver, &sig, args).or_else(|| {
        if solver.vars.len() != 3 || !matches!(siblings, [] | [Expr::Null]) { return None; }
        linked_callback_variables(ctx, &solver, &sig).filter(|&(t, u, v)| t < u && u < v)
    })?;
    recursive_factory(ctx, first)?;
    Some(site)
}

// A nullary factory (possibly forwarded through id) or an expanded
// call with one fresh element. Class bounds need their own
// erasure, so only Object and interface bounds qualify.
fn returned_varargs(ctx: &Context<'_, '_>, lambda: &Lambda) -> Option<std::num::NonZeroUsize> {
    let mut results = specificity::lambda_results(lambda).into_iter().filter(|e| !matches!(e, Expr::Null));
    let mut leaf = sole_non_null_result(results.next()?)?;
    if results.next().is_some() { return None; }
    if let Expr::Call(None, _, args, None, site) = leaf
        && let [child @ Expr::Call(_, _, tail, None, _)] = args.as_slice()
        && tail.is_empty()
    {
        match forwarding_method(ctx, leaf, true)? {
            Forwarding::Fixed => leaf = child,
            Forwarding::Varargs if fresh_element(ctx, child, false) => {
                return std::num::NonZeroUsize::new(site.as_ref()?.arguments);
            }
            _ => return None,
        }
    }
    let Expr::Call(None, name, items, None, Some(site)) = leaf else { return None; };
    if !items.is_empty() { return None; }
    let (owner, methods) = invoked_methods(ctx, None, name, items)?;
    let [vararg] = methods.as_slice() else { return None; };
    if vararg.flags & VARARGS == 0 || !vararg.generic() || vararg.raw_receiver { return None; }
    let mut returned = Solver::new(ctx.classes);
    let ret = returned.method_type(vararg.owner, owner.as_ref(), vararg)?;
    if returned.vars.len() != 1 || ivar(&ret.result) != Some(0)
        || !matches!(ret.params.as_slice(), [array] if matches!(array_variable(array), Some((0, 1..))))
        || !returned.vars[0].upper.iter().all(|b| is_object(b)
            || b.declared_name().and_then(|n| ctx.classes.get(n).ok()).is_some_and(|c| c.flags & INTERFACE != 0))
    {
        return None;
    }
    std::num::NonZeroUsize::new(site.arguments)
}

// Reading an independent value in a guard does not constrain the
// callback parameter. A direct null check is also valid for every
// reference instantiation. Keep calls and assignments on the normal path.
fn isolated_condition(expr: &Expr, param: &str) -> bool {
    match expr {
        Expr::Boolean(_) | Expr::Int(_) | Expr::Long(_) | Expr::Double(_) | Expr::Float(_)
        | Expr::Char(_) | Expr::String(_) | Expr::Null | Expr::This(_) => true,
        Expr::Name(name, _) => name != param,
        Expr::Field(value, ..) | Expr::Unary(_, value, _) => isolated_condition(value, param),
        Expr::Compare(a, Compare::Eq | Compare::Ne, b, _)
            if matches!((&**a, &**b), (Expr::Name(..), Expr::Null) | (Expr::Null, Expr::Name(..))) => true,
        Expr::Compare(a, _, b, _) | Expr::Binary(a, _, b, _) | Expr::Index(a, b, _)
        | Expr::And(a, b, _) | Expr::Or(a, b, _) =>
            isolated_condition(a, param) && isolated_condition(b, param),
        _ => false,
    }
}

fn isolated_result(expr: &Expr, param: &str) -> bool {
    match expr {
        Expr::Null | Expr::Name(..) | Expr::Call(..) => true,
        Expr::Conditional(test, a, b, _) => isolated_condition(test, param) && isolated_result(a, param) && isolated_result(b, param),
        _ => false,
    }
}

fn isolated_returns(body: &[Statement], param: &str) -> bool {
    body.iter().all(|stmt| match &stmt.kind {
        Stmt::Return { value: Some(value), .. } => isolated_result(&value.expr, param),
        Stmt::If(test, a, b, _) => isolated_condition(test, param) && isolated_returns(a, param) && isolated_returns(b, param),
        _ => false,
    })
}

// An unbounded identity on the parameter or null adds no independent
// bounds. A nested factory, even inside id(...), can introduce its own.
fn forwarded_parameter<'e>(ctx: &Context<'_, '_>, expr: &'e Expr, param: &str) -> Option<&'e Expr> {
    let forwarded = |arg: &Expr| {
        matches!(arg, Expr::Null) || matches!(arg, Expr::Name(n, _) if n == param)
    };
    if forwarded(expr) { return Some(expr); }
    let Expr::Call(None, _, args, None, _) = expr else { return None };
    let [arg] = args.as_slice() else { return None };
    (forwarded(arg) && identity_method(ctx, expr)).then_some(arg)
}

// A call of <A, B extends A> B f(A) can use either callback input.
// Its result is a new variable, so it must not be folded as an identity.
fn dependent_callback_result(ctx: &Context<'_, '_>, expr: &Expr, lambda: &Lambda) -> bool {
    let Expr::Call(None, name, args, None, _) = expr else { return false };
    let [Expr::Name(n, _)] = args.as_slice() else { return false };
    if !lambda.params.contains(n) { return false; }
    let Some((site, methods)) = invoked_methods(ctx, None, name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters || method.flags & VARARGS != 0 { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    let [input] = sig.params.as_slice() else { return false };
    let (Some(a), Some(b)) = (ivar(input), ivar(&sig.result)) else { return false };
    solver.vars.len() == 2 && solver.declared_parent(b) == Some(a)
        && solver.vars[a].upper.iter().all(is_object)
}

// In V <: U <: T, a callback taking U or V and returning one of
// its parameters (or null) adds no independent lower bound to U.
// Check uses inside a block with the selected parameter types.
fn forwards_to_parent(
    ctx: &Context<'_, '_>, lambda: &Lambda, inputs: &[Type], output: &Type,
    parent: usize, result: &Type,
) -> bool {
    if ivar(output) != Some(parent) || !inputs.iter().all(|p| p == output || p == result) {
        return false;
    }
    let results = specificity::lambda_results(lambda);
    !results.is_empty() && results.into_iter().all(|expr| {
        forwarded_result(ctx, lambda, &lambda.params, expr)
    })
}

fn forwarded_callback(ctx: &Context<'_, '_>, lambda: &Lambda, params: &[String]) -> bool {
    let LambdaBody::Value(body) = &lambda.body else { return false };
    forwarded_result(ctx, lambda, params, &body.expr)
}

fn forwarded_result(ctx: &Context<'_, '_>, lambda: &Lambda, params: &[String], expr: &Expr) -> bool {
    specificity::all_results(expr, &mut |arm| {
        params.iter().any(|p| forwarded_parameter(ctx, arm, p).is_some())
            || dependent_callback_result(ctx, arm, lambda)
    })
}

// Fold only the constraints of a simple identity, never the actual
// invocation. Two independent factories can constrain one another.
pub(super) fn forwarded_arms<'e>(ctx: &Context<'_, '_>, expr: &'e Expr, param: &str) -> Option<Vec<&'e Expr>> {
    if !isolated_result(expr, param) { return None; }
    let mut arms = Vec::new();
    let mut forwarded = false;
    let mut factory = false;
    let simple = specificity::all_results(expr, &mut |part| {
        if let Some(arg) = forwarded_parameter(ctx, part, param) {
            forwarded |= matches!(part, Expr::Call(..));
            arms.push(arg);
        } else if !factory && matches!(part, Expr::Call(None, _, args, None, _) if args.is_empty())
            && forwarded_chain_result(ctx, part, ChainResult::FixedNullary)
        {
            factory = true;
            arms.push(part);
        } else {
            return false;
        }
        true
    });
    (simple && forwarded && factory).then_some(arms)
}

// At most one independent factory may constrain U. During attribution
// only specialize the Object target when a forwarded result and a
// factory meet. Returning V directly just repeats the declared V <: U.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ParentCheck { Free, Selection, Wrapped, Forwarded, Target }

fn isolated_callback(lambda: &Lambda, result: &Expr) -> bool {
    let param = &lambda.params[0];
    match &lambda.body {
        LambdaBody::Value(_) => isolated_result(result, param),
        LambdaBody::Block(body) => isolated_returns(body, param),
    }
}

fn simple_parent_result(
    ctx: &Context<'_, '_>, lambda: &Lambda, result: &Expr, first: &Expr, check: ParentCheck,
) -> bool {
    let param = &lambda.params[0];
    let mut factory = false;
    let mut identity = false;
    let mut wrapped_factory = false;
    let direct = matches!(check, ParentCheck::Selection | ParentCheck::Free | ParentCheck::Target);
    isolated_callback(lambda, result) && specificity::all_results(result, &mut |part| {
        if forwarded_parameter(ctx, part, param).is_some() {
            identity |= matches!(part, Expr::Call(..));
            return true;
        }
        if factory { return false; }
        factory = true;
        if let Expr::Call(None, _, args, None, _) = part
            && let [arg @ Expr::Call(None, _, inner, None, _)] = args.as_slice()
            && inner.is_empty() && let Some(mode) = forwarding_method(ctx, part, true)
        {
            // With no enclosing wrapper, check the recursive input and
            // the forwarded result separately during selection and typing.
            identity = true;
            wrapped_factory = true;
            return sole_non_null_result(result).is_some() && match mode {
                Forwarding::Fixed => {
                    let position = if direct { FactoryPosition::LinkedResult } else { FactoryPosition::Result };
                    factory_variable(ctx, arg, position).is_some()
                }
                Forwarding::Varargs => fresh_element(ctx, arg, matches!(check, ParentCheck::Wrapped | ParentCheck::Forwarded)),
            };
        }
        matches!(part, Expr::Call(None, _, a, None, _) if a.is_empty())
            && forwarded_chain_result(ctx, part, ChainResult::FixedNullary)
    }) && (matches!(check, ParentCheck::Free | ParentCheck::Selection | ParentCheck::Wrapped) || identity && factory)
        && if matches!(check, ParentCheck::Free) {
            // The generic fallback puts no limit on the input. A
            // wrapped result still needs the original varargs erasure.
            if wrapped_factory && matches!(first, Expr::Call(_, _, a, None, _) if a.is_empty()) {
                factory_variable(ctx, first, FactoryPosition::FreeInput)
                    .or_else(|| factory_variable(ctx, first, FactoryPosition::Element))
                    .is_some_and(|s| s.vars[0].recursive_upper(0))
            } else {
                recursive_sibling(ctx, first)
            }
        } else {
            let position = if !wrapped_factory { FactoryPosition::Any }
                else if direct { FactoryPosition::FreeInput }
                else { FactoryPosition::Input };
            factory_variable(ctx, first, position).is_some_and(|s| s.vars[0].recursive_upper(0))
        }
}

// The same test must drive overload resolution and argument attribution.
// For a V -> U callback, null arms add no bound, and a factory returning
// an interface-bounded variable can be checked against the fresh U.
// A fourth variable may change the resolution order in an enclosing call.
fn independent_parent_callback(
    ctx: &Context<'_, '_>, solver: &Solver<'_, '_, '_>, sig: &MethodType, args: &[Expr],
) -> bool {
    let [first, _, Expr::Lambda(lambda)] = args else { return false };
    if ctx.generic_overload || lambda.params.len() != 1
        || !lambda.explicit_types.is_empty() || parent_callback_variables(ctx, solver, sig, args).is_none()
        || recursive_factory(ctx, first).is_none()
    {
        return false;
    }
    // Expressions are checked directly. In a block an intervening use
    // of the parameter (for example onlyNumber(x)) can add a bound.
    let param = &lambda.params[0];
    let isolated = match &lambda.body {
        LambdaBody::Value(_) => true,
        LambdaBody::Block(body) => isolated_returns(body, param),
    };
    if solver.vars.len() != 3 {
        // With extra variables, resolution order can affect a nested
        // identity or varargs result. Only follow a single fixed-arity
        // forwarding call whose inputs are independent of the parameter.
        if !isolated { return false; }
        let results = specificity::lambda_results(lambda);
        let [expr] = results.as_slice() else { return false; };
        let Some(call @ Expr::Call(None, _, items, None, _)) = sole_non_null_result(expr) else { return false; };
        return !items.is_empty() && !identity_method(ctx, call)
            && forwarded_chain_result(ctx, call, ChainResult::FixedNullary);
    }
    if isolated && returned_varargs(ctx, lambda).is_some() {
        return true;
    }
    let results = specificity::lambda_results(lambda);
    // Returning the parameter itself only repeats V <: U. A null
    // alternative or an identity call adds no independent lower bound.
    let mut forwarded = false;
    if isolated && results.iter().all(|expr| {
        specificity::all_results(expr, &mut |part| {
            forwarded = true;
            forwarded_parameter(ctx, part, param).is_some()
        })
    }) && forwarded {
        return true;
    }
    let mut seen = false;
    results.iter().all(|result| {
        specificity::all_results(result, &mut |part| {
            if matches!(part, Expr::Null) { return true; }
            seen = true;
            !matches!(part, Expr::Call(_, _, a, None, _) if a.is_empty())
                && forwarded_chain_result(ctx, part, ChainResult::Independent(&lambda.params[0]))
                || forwarded_chain_result(ctx, part, ChainResult::FixedNullary)
        })
    }) && seen
}

pub(in crate::compile) fn unbounded_callback_branch(ctx: &Context<'_, '_>, arg: &Expr, array: bool) -> bool {
    chain_argument(ctx, arg, ChainSite::Unbounded { array })
}

fn chain_argument(ctx: &Context<'_, '_>, arg: &Expr, mode: ChainSite<'_>) -> bool {
    // Null arms add no bounds to the one invocation being targeted.
    let Some(Expr::Call(receiver, name, args, None, call)) = sole_non_null_result(arg) else { return false };
    let Some(Expr::Lambda(lambda)) = args.last() else { return false };
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args)
        else { return false };
    // A competing varargs method that requires expansion cannot
    // participate in the fixed-arity phase of overload resolution.
    let method = match methods.as_slice() {
        [method] => method,
        _ => {
            if !matches!(args.as_slice(), [_, Expr::Call(..), _]) { return false; }
            let mut fixed = methods.iter().filter(|m| m.params.len() == args.len());
            let Some(method) = fixed.next() else { return false; };
            if method.flags & VARARGS != 0 || fixed.next().is_some() { return false; }
            method
        }
    };
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    let Some(r) = ivar(&sig.result) else { return false };
    // For V <: U <: T, an implicit binary callback contributes
    // no bounds during applicability. Check the recursive input against
    // the candidate's upper bound before attributing the lambda.
    // Declaring V before U still permits an intersection with an
    // interface target, but a class or array target constrains V early.
    if matches!(mode, ChainSite::Ordinary | ChainSite::Argument(_))
        && solver.vars.len() == 3 && lambda.params.len() == 2 && lambda.explicit_types.is_empty()
        && let [Expr::Call(_, _, a, None, _), _] = args.as_slice()
        && a.is_empty()
        && let [first, callback] = sig.params.as_slice()
        && let Some(mid) = solver.declared_parent(r)
        && let Some(t) = solver.declared_parent(mid)
        && ivar(first) == Some(t)
        && let Ok((_, inputs, output)) = ctx.functional_signature(callback)
        && inputs.len() == 2
    {
        let unbounded = solver.vars[t].upper.iter().all(is_object);
        if r < mid && let ChainSite::Argument(Type::Object(name)) = mode
            && unbounded && plain_interface_target(ctx, name)
            && (output == *first || forwarded_callback(ctx, lambda, &lambda.params)
                || matches!(lambda.body, LambdaBody::Block(_))
                    && forwards_to_parent(ctx, lambda, &inputs, &output, mid, &sig.result))
        {
            // A result flowing into T can widen the common input without
            // narrowing V. Forwarding an input or null adds no new bound.
            // Leave the interface intersection to invocation typing.
            return false;
        }
        let class_target = match mode {
            ChainSite::Argument(Type::Array(..)) => true,
            ChainSite::Argument(ty) => ty.declared_name().is_some_and(|name| {
                ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0)
            }),
            _ => false,
        };
        // Forwarding U to U adds no bound on V. If V is resolved
        // first against a class or array, a callback may also forward
        // V to U. Check the recursive bounds before choosing the overload.
        if unbounded && ivar(&output) == Some(mid)
            && (mid < r && inputs.iter().all(|p| p == &output)
                || r < mid && class_target && inputs.iter().all(|p| p == &output || p == &sig.result))
            && recursive_factory(ctx, &args[0]).is_some()
            && forwarded_callback(ctx, lambda, &lambda.params)
        {
            return true;
        }
        if (mid < r || class_target) && inputs.iter().any(|p| ivar(p) == Some(mid))
            && let Some(i) = inputs.iter().position(|p| p == &sig.result)
        {
            // Returning T can widen the common input without constraining V.
            if &output == first && matches!(mode, ChainSite::Argument(_)) && unbounded {
                return true;
            }
            if output == sig.result && forwarded_callback(ctx, lambda, std::slice::from_ref(&lambda.params[i])) {
                return true;
            }
        }
    }
    if matches!(mode, ChainSite::ArrayTarget | ChainSite::FreeResult) {
        let [first, second @ Expr::Call(..), _] = args.as_slice() else { return false };
        let first = if matches!(mode, ChainSite::FreeResult) && second_parent_input(ctx, &solver, &sig, first) {
            second
        } else {
            let Some((_, mid, _)) = parent_callback_variables(ctx, &solver, &sig, args) else { return false; };
            if ivar(&sig.params[1]) != Some(mid) { return false; }
            first
        };
        let mut results = specificity::lambda_results(lambda);
        // A separate return null supplies no bounds, just like the null
        // arm of a conditional. Keep the other return paths independent.
        let multiple = results.len() > 1;
        if multiple { results.retain(|r| !matches!(r, Expr::Null)); }
        let [result] = results.as_slice() else { return false };
        // A common recursive upper bound constrains both inputs to U.
        // The array target cannot implement that bound. Independent
        // intersections still need ordinary resolution.
        if matches!(mode, ChainSite::ArrayTarget) && solver.vars.len() <= 3
            || lambda.params.len() != 1 || !lambda.explicit_types.is_empty() { return false; }
        // A parameter, null or an independent nullary call supplies no
        // nested argument bounds. Check the recursive input directly.
        if matches!(mode, ChainSite::FreeResult) || specificity::all_results(result, &mut |part| {
            !matches!(part, Expr::Call(_, _, args, _, _) if !args.is_empty())
                || forwarded_parameter(ctx, part, &lambda.params[0]).is_some()
        }) {
            let check = if matches!(mode, ChainSite::FreeResult) { ParentCheck::Free } else { ParentCheck::Selection };
            return !multiple && simple_parent_result(ctx, lambda, result, first, check);
        }
        let Some(Expr::Call(None, wrapper, items, None, _)) = sole_non_null_result(result) else { return false };
        let [child] = items.as_slice() else { return false };
        let Some(input) = factory_variable(ctx, first, FactoryPosition::Input) else { return false };
        let Some(element) = factory_variable(ctx, child, FactoryPosition::Element) else { return false };
        // The callback result and the first input can have independent
        // recursive bounds. Neither factory can supply an array.
        if input.vars[0].recursive_upper(0) && element.vars[0].recursive_upper(0)
            && isolated_callback(lambda, result)
            && let Some((owner, candidates)) = invoked_methods(ctx, None, wrapper, items)
            && (array_identity_signatures(ctx, owner.as_ref(), &candidates)
                || element.vars.len() == 2 && varargs_forwarder(ctx, owner.as_ref(), &candidates))
        {
            return true;
        }
        return !multiple && input.vars[0].upper.iter().any(|a| {
            a.declared_name().is_some_and(|name| !proper(a)
                && element.vars[0].upper.iter().any(|b| !proper(b) && b.declared_name() == Some(name)))
        }) && simple_parent_result(ctx, lambda, result, first, ParentCheck::Target);
    }
    // A free fourth variable changes the inference order for a generic
    // fallback. Other statements in a block can constrain the input.
    let mode = if let ChainSite::Unbounded { array } = mode {
        if solver.vars.len() != 3 || lambda.params.len() != 1 || !lambda.explicit_types.is_empty()
            || matches!(&lambda.body, LambdaBody::Block(body) if !isolated_returns(body, &lambda.params[0]))
        { return false; }
        // Class and interface targets can share bounds with the input.
        // A nested invocation in a return arm can constrain that input
        // even through an identity wrapper or a switch expression.
        if !array {
            return independent_parent_callback(ctx, &solver, &sig, args)
                && specificity::lambda_results(lambda).iter().all(|expr| {
                    specificity::all_results(expr, &mut |part| match part {
                        Expr::Null | Expr::Name(..) => true,
                        Expr::Call(None, _, args, None, _) => unconstrained_chain_input(ctx, part)
                            || matches!(args.as_slice(), [Expr::Null | Expr::Name(..)]) && identity_method(ctx, part),
                        _ => false,
                    })
                });
        }
        ChainSite::Branch(None)
    } else { mode };
    // If V is resolved first, a simple interface target need not
    // constrain T. Defer the result check to invocation typing.
    if let ChainSite::Argument(Type::Object(name)) = mode
        && solver.vars.len() == 3 && matches!(args.as_slice(), [Expr::Call(_, _, a, None, _), Expr::Null, _] if a.is_empty())
        && lambda.params.len() == 1 && lambda.explicit_types.is_empty()
        && solver.declared_parent(r).is_some_and(|mid| r < mid)
        && let Some((t, mid, _)) = linked_variables(ctx, &solver, &sig)
        && mid < t && plain_interface_target(ctx, name)
        && specificity::lambda_results(lambda).iter().all(|e| {
            specificity::all_results(e, &mut |part| {
                matches!(part, Expr::Call(_, _, a, None, _) if a.is_empty())
                    || simple_branch_result(ctx, part)
            })
        })
    {
        return false;
    }
    // For V <: U <: T, the callback consumes V but returns a fresh subtype of U.
    // A null or unconstrained second argument cannot fix the recursive first
    // argument, so check the candidate against the fresh chain before solving.
    if matches!(mode, ChainSite::ObjectPair { .. } | ChainSite::Argument(_) | ChainSite::Branch(None) | ChainSite::Identity)
        && (solver.vars.len() == 3 || matches!(mode, ChainSite::Argument(_)))
        && independent_parent_callback(ctx, &solver, &sig, args)
    {
        return true;
    }
    let wrapped = matches!(mode, ChainSite::Identity);
    let pair = matches!(mode, ChainSite::ObjectPair { .. } | ChainSite::Argument(_));
    let ordinary = pair || wrapped && solver.vars.len() == 3;
    let fresh = solver.vars.len() > 3 && (pair || wrapped || matches!(mode, ChainSite::Branch(Some(_))))
        && matches!(args.as_slice(), [_, Expr::Call(..), _]);
    // The callback can return null on other paths. Match the sole
    // contributing invocation by its source position in either phase.
    if !ctx.generic_overload && fresh
        && call.as_ref().is_some_and(|site| ctx.factory_callback_site == Some(site.arguments))
        && let Some((_, mid, _)) = parent_callback_variables(ctx, &solver, &sig, args)
        && ivar(&sig.params[1]) == Some(mid)
        && dependent_callback(ctx, &args[2], &args[0]) && recursive_factory(ctx, &args[0]).is_some()
    {
        return true;
    }
    if !ctx.generic_overload && (fresh || ordinary)
        && lambda.params.len() == 1 && lambda.explicit_types.is_empty()
        && let Some((_, mid, _)) = parent_callback_variables(ctx, &solver, &sig, args)
        && let results = specificity::lambda_results(lambda)
        && let [result] = results.as_slice()
    {
        // The parameter already satisfies V <: U. Returning it or null
        // adds no bound, even when unused variables change resolution
        // order. An identity wrapper can still link a repeated T to
        // the target, so only propagate through it for a fresh U.
        // Multiple factories in separate arms can jointly constrain U.
        let simple = fresh && (!wrapped || ivar(&sig.params[1]) == Some(mid))
            && simple_parent_result(ctx, lambda, result, &args[0], if wrapped { ParentCheck::Wrapped } else { ParentCheck::Selection });
        let forwarded = || ordinary && sole_non_null_result(result).is_some_and(|part| {
            forwarded_chain_result(ctx, part, ChainResult::Independent(&lambda.params[0]))
                || !wrapped && recursive_factory(ctx, part).is_some_and(|factory| {
                    let upper = &factory.vars[0].upper;
                    upper.len() == 1 && upper.iter().all(|t| matches!(t, Type::Parameterized(n, a)
                        if a.iter().all(|ty| ivar(ty) == Some(0))
                            && ctx.classes.get(n).is_ok_and(|c| c.flags & INTERFACE != 0)))
                })
        });
        if simple || forwarded() && recursive_factory(ctx, &args[0]).is_some() {
            return true;
        }
    }
    if wrapped || matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) {
        let Some(mid) = solver.declared_parent(r) else { return false };
        let Some(input) = solver.declared_parent(mid) else { return false };
        // When V is declared first, the target of the branch can
        // still impose a class bound on V. Interface targets may
        // instead form a valid intersection with the input.
        let reverse = r < mid && mid < input && solver.vars.len() == 3
            && match mode {
                ChainSite::ObjectPair { class: true } => true,
                ChainSite::Branch(Some(Type::Object(name))) if name != "java/lang/Object" =>
                    ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0),
                _ => false,
            };
        if !(input < mid && mid < r || reverse) || lambda.params.len() != 1
            || !solver.vars[input].upper.iter().all(is_object)
            || solver.vars[mid].declared_upper_count != 1 || solver.vars[r].declared_upper_count != 1
        {
            return false;
        }
        let Some(formal) = sig.params.last() else { return false };
        let Ok((sam, inputs, output)) = ctx.functional_signature(formal) else { return false };
        let [param] = inputs.as_slice() else { return false };
        if !matches!(args.as_slice(), [_, _] | [_, Expr::Null, _])
            && !(ivar(param) == Some(r) && ivar(&output) == Some(mid)
                && matches!(args.as_slice(), [_, u, _] if unconstrained_chain_input(ctx, u)))
        {
            return false;
        }
        // A lambda with a proper parameter can return null or a value
        // that already satisfies the recursive input's declared bounds.
        if !reverse && !wrapped && proper(param) && output == sig.result
            && lambda.explicit_types.is_empty() && solver.vars.len() == 3
            && sig.params.first().and_then(ivar) == Some(input)
            && (sig.params.len() == 2 || sig.params.get(1).and_then(ivar) == Some(mid))
            && (specificity::lambda_results(lambda).iter().all(|e| {
                specificity::all_results(e, &mut |part| matches!(part, Expr::Null))
            }) || fits_recursive_input(ctx, &args[0], lambda, &inputs, sam) == Some(true))
        {
            return chain_callback(ctx, args, &solver, &sig, r);
        }
        // With a V -> U callback the input is the invocation result.
        // Resolve its dependency cycle before accepting a non-array target.
        // An identity wrapper carries that same constraint to the overload.
        if !reverse && matches!(mode, ChainSite::Branch(_) | ChainSite::ObjectPair { .. } | ChainSite::Identity)
            // With an extra unused variable, only carry this dependency
            // through id when the sibling contributes its own fresh
            // variable. A literal null can change overload applicability.
            && (solver.vars.len() == 3 || wrapped && !ctx.generic_overload
                && matches!(args.as_slice(), [_, Expr::Call(..), _])
                && parent_callback_variables(ctx, &solver, &sig, args).is_some()
                && matches!(specificity::lambda_results(lambda).as_slice(), [expr]
                    if matches!(sole_non_null_result(expr), Some(part @ Expr::Call(_, _, items, None, _))
                        if items.is_empty() && forwarded_chain_result(ctx, part, ChainResult::FixedNullary))))
            && ivar(param) == Some(r)
            && ivar(&output) == Some(mid) && lambda.explicit_types.is_empty()
            && sig.params.first().and_then(ivar) == Some(input)
            && (sig.params.len() == 2 || sig.params.get(1).and_then(ivar) == Some(mid))
            && specificity::lambda_results(lambda).iter().all(|e| {
                specificity::all_results(e, &mut |part| {
                    forwarded_chain_result(ctx, part, ChainResult::Identity(&lambda.params[0]))
                        || forwarded_chain_result(ctx, part, ChainResult::Independent(&lambda.params[0]))
                        || forwarded_chain_result(ctx, part, ChainResult::Nullary)
                })
            })
            && matches!(args.first(), Some(Expr::Call(_, _, a, None, _)) if a.is_empty())
        {
            return chain_callback(ctx, args, &solver, &sig, r);
        }
        if output != sig.result || !ivar(param).is_some_and(|i| i == input || i == mid) {
            return false;
        }
        if wrapped || reverse {
            // U -> V, V extends U extends T. No sibling or additional
            // variable may constrain the result before invocation typing.
            return solver.vars.len() == 3 && ivar(param) == Some(mid)
                && sig.params.first().and_then(ivar) == Some(input)
                && (sig.params.len() == 2 || sig.params.get(1).and_then(ivar) == Some(mid))
                && lambda.explicit_types.is_empty()
                && matches!(args.first(), Some(Expr::Call(_, _, a, None, _)) if a.is_empty())
                && specificity::lambda_results(lambda).iter().all(|e| {
                    specificity::all_results(e, &mut |part| {
                        if reverse && !matches!(mode, ChainSite::ObjectPair { class: true }) {
                            // A forwarding call with its own lower bounds
                            // can constrain V independently of the input.
                            return matches!(part, Expr::Null)
                                || matches!(part, Expr::Call(_, _, a, None, _)
                                    if !a.is_empty() && a.iter().all(|arg| {
                                        matches!(arg, Expr::Null)
                                            || matches!(arg, Expr::Call(_, _, p, None, _) if p.is_empty())
                                    }))
                                    && forwarded_chain_result(ctx, part, ChainResult::Unbounded);
                        }
                        if reverse {
                            // first(null, call()) contributes just the bounds of
                            // call(). Nested arguments may add another chain.
                            if matches!(part, Expr::Null) { return true; }
                            let Expr::Call(_, _, a, None, _) = part else { return false };
                            let sibling = matches!(a.as_slice(), [_, Expr::Null] | [Expr::Null, _])
                                && a.iter().all(|arg| matches!(arg, Expr::Null)
                                    || matches!(arg, Expr::Call(_, _, p, None, _) if p.is_empty()));
                            return (sibling || simple_branch_result(ctx, part))
                                && (forwarded_chain_result(ctx, part, ChainResult::Independent(&lambda.params[0]))
                                    || forwarded_chain_result(ctx, part, ChainResult::Nullary));
                        }
                        if matches!(part, Expr::Call(_, _, args, None, _) if args.is_empty()) {
                            return forwarded_chain_result(ctx, part, ChainResult::Nullary);
                        }
                        (simple_branch_result(ctx, part) || matches!(part,
                            Expr::Call(_, _, args, None, _) if matches!(args.as_slice(), [Expr::New(..)])))
                            && (forwarded_chain_result(ctx, part, ChainResult::Independent(&lambda.params[0]))
                                || forwarded_chain_result(ctx, part, ChainResult::Nullary))
                    })
                });
        }
        if !specificity::lambda_results(lambda).iter().all(|e| {
            specificity::all_results(e, &mut |part| {
                simple_branch_result(ctx, part)
                    || solver.vars.len() == 3 && !ctx.generic_overload
                        && matches!(part, Expr::Call(_, _, args, None, _)
                            if matches!(args.as_slice(), [Expr::New(..) | Expr::Call(..) | Expr::ReferenceCast(..)]))
                        && forwarded_chain_result(ctx, part, ChainResult::Branch(&lambda.params[0]))
                    || matches!(part, Expr::Call(_, _, args, None, _)
                        if matches!(args.as_slice(), [_, Expr::Null] | [Expr::Null, _]))
                        && (forwarded_chain_result(ctx, part, ChainResult::Nullary)
                            || forwarded_chain_result(ctx, part, ChainResult::Independent(&lambda.params[0])))
                    || !ctx.generic_overload && solver.vars.len() == 3
                        && (sig.params.len() == 2 || sig.params.get(1).and_then(ivar) == Some(mid))
                        && fixed_factory(ctx, part, FactoryUse::Direct)
                    || solver.vars.len() == 3
                        && matches!(part, Expr::Call(_, _, a, None, _) if a.is_empty())
                        && forwarded_chain_result(ctx, part, ChainResult::Nullary)
            })
        }) {
            return false;
        }
    }
    chain_callback(ctx, args, &solver, &sig, r)
}

/// Whether the return type of a generic method mentions its own type parameters (JLS 15.12).
fn generic_result(method: &Method) -> bool {
    generic_result_signature(method.binary_signature.as_deref())
}

pub(in crate::compile) fn generic_result_signature(signature: Option<&str>) -> bool {
    signature.is_some_and(crate::signature::result_depends_on_formals)
}

/// JLS 15.12.2.2–.4 and 18.5.1: whether `method` is applicable to `args` in `phase`. An
/// argument not pertinent to applicability is only checked for potential compatibility.
/// `None` when an argument has no standalone type to check.
pub(in crate::compile) fn applicable(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    phase: Phase,
) -> Option<bool> {
    candidate_applicable(ctx, method, receiver, args, phase, Resolution::Method)
}

pub(in crate::compile) fn candidate_applicable(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    phase: Phase,
    resolution: Resolution,
) -> Option<bool> {
    if args.is_empty() {
        return applicable_uncached(ctx, method, receiver, args, phase, resolution);
    }
    let key = ctx.memo_key(
        args.as_ptr() as usize,
        (
            "applicable", resolution,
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
    let result = applicable_uncached(ctx, method, receiver, args, phase, resolution);
    probes.borrow_mut().applicable.insert(key, result);
    result
}

// In f(T, T, T[]) a null or a poly invocation can occupy the array
// slot without fixing T. Resolve the nested factory before the caller
// variable so that fixed-arity applicability is not lost to expansion.
fn fixed_array_factory(
    ctx: &Context<'_, '_>,
    solver: &Solver<'_, '_, '_>,
    own: usize,
    params: &[Type],
    args: &[Expr],
) -> bool {
    let Some(index) = params.first().and_then(ivar).filter(|&i| i < own) else { return false };
    let input = &solver.vars[index];
    solver.vars.len() > own && params.len() >= 3
        && params.last().is_some_and(Type::reference)
        && params[..params.len() - 1].iter().all(|p| ivar(p) == Some(index))
        && input.upper.iter().all(proper)
        && input.eq.is_empty()
        && input.lower.iter().any(|t| matches!(t, Type::Variable(..)) && proper(t))
        && input.lower.iter().filter_map(ivar).any(|i| {
            if i < own { return false; }
            let child = &solver.vars[i];
            child.lower.is_empty() && child.eq.is_empty() && child.declared_upper_count == 1
                && matches!(child.upper.first(), Some(t @ Type::Object(_)) if !is_object(t))
        })
        && args.last().is_some_and(|last| matches!(last, Expr::Null)
            || factory_variable(ctx, last, FactoryPosition::BoxedInput)
                .is_some_and(|s| s.vars[0].upper.iter().all(is_object)))
}

// Resolving T from a caller variable first can constrain a nested
// factory X to that variable and discard an applicable interface
// overload. Resolve X against the interface before joining the inputs.
fn interface_factory_overload(solver: &Solver<'_, '_, '_>, own: usize) -> bool {
    if own != 1 || solver.vars.len() <= own {
        return false;
    }
    let v = &solver.vars[0];
    if v.declared_upper_count != 1 || !v.eq.is_empty()
        || !v.upper.first().is_some_and(|t| !is_object(t) && t.class_name().is_some_and(|n|
            solver.classes.get(&n).is_ok_and(|c| c.flags & INTERFACE != 0)))
        || !v.lower.iter().any(|t| matches!(t, Type::Variable(name, _)
            if !name.starts_with(crate::syntax::FRESH_VARIABLE)) && proper(t))
    {
        return false;
    }
    let siblings: Vec<_> = v.lower.iter().filter(|t| proper(t) && **t != Type::Null).cloned().collect();
    if !siblings.iter().any(|t| !matches!(t, Type::Variable(..))) {
        return false;
    }
    let Some(join) = types::common_reference_type(solver.classes, &siblings) else { return false };
    v.lower.iter().filter_map(ivar).any(|i| {
        let child = &solver.vars[i];
        child.lower.is_empty() && child.eq.is_empty() && child.declared_upper_count == 1
            && matches!(child.upper.first(), Some(t @ Type::Object(_)) if !is_object(t)
                && types::glb(solver.classes, vec![t.clone(), join.erased()]).non_error().is_none())
    })
}

fn applicable_uncached(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    phase: Phase,
    mut resolution: Resolution,
) -> Option<bool> {
    let expand = phase == Phase::Varargs;
    let Ok(Some(declared)) = method.parameters_for(args.len(), expand) else {
        return Some(false);
    };
    // An enum constructor's name and ordinal precede the arguments.
    let hidden = types::hidden_parameters(method.owner, method);
    let args = args.get(hidden..)?;
    let mut solver = applicability_solver(ctx.classes);
    let params = if method.generic() && !method.fixed_parameters {
        let MethodType { mut params, result, .. } = solver.method_type(method.owner, receiver, method)?;
        if matches!(resolution, Resolution::Method)
            && matches!(args, [Expr::Conditional(..) | Expr::Switch(_)])
            && method.flags & VARARGS == 0 && !method.raw_receiver
            && solver.independent_input(&params, &result)
        {
            resolution = Resolution::IndependentInput;
        }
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
    arguments_applicable(ctx, solver, args, &params, phase, resolution)
}

#[derive(Clone, Copy, Hash)]
pub(in crate::compile) enum BranchPair {
    None,
    Class,
    Other,
}

#[derive(Clone, Copy, Hash)]
pub(in crate::compile) enum Resolution {
    Diamond,
    Method,
    FixedBranch(BranchPair),
    ArrayIdentity,
    IndependentInput,
    FreeResult,
}

// Array constraints reduce to constraints on the innermost component.
// Keep the rank so diagnostics can reconstruct the original argument.
pub(super) fn array_variable(mut ty: &Type) -> Option<(usize, usize)> {
    let mut rank = 0;
    while let Type::Array(component, _) = ty {
        ty = component;
        rank += 1;
    }
    Some((ivar(ty)?, rank))
}

/// The argument checks of `applicable` against instantiated formals, then 18.5.1 resolution.
pub(super) fn arguments_applicable<'e>(
    ctx: &Context<'_, '_>,
    mut solver: Solver<'_, '_, 'e>,
    args: &'e [Expr],
    params: &[Type],
    phase: Phase,
    resolution: Resolution,
) -> Option<bool> {
    let resolve = !matches!(resolution, Resolution::Diamond);
    let own = solver.vars.len();
    let mut nested_result = None;
    let mut nested_parameter = false;
    // A branch may contribute several incompatible captures to the same
    // parameter. Keep the siblings unfixed during overload selection.
    let site = if args.iter().any(|a| matches!(a, Expr::Switch(_) | Expr::Conditional(..))) {
        LiftSite::BranchSibling
    } else if resolve {
        LiftSite::MethodApplicability
    } else {
        LiftSite::Argument
    };
    for (arg, formal) in args.iter().zip(params) {
        // javac's error type accepts any argument.
        if ctx.classes.erroneous_type(formal).unwrap_or(false) {
            continue;
        }
        let fits = if phase != Phase::Varargs && solver.rules_out_array(ctx, arg, formal) {
            false
        } else if !pertinent(ctx, arg, formal) {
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
            let scopes = std::cell::LazyCell::new(|| BranchScopes::collect(ctx, arg));
            let strict_fit = || !strict
                || strict_results(ctx, arg, primitive, scopes.as_ref().unwrap_or(&BranchScopes::Outer));
            // A pattern binding can make an otherwise unresolved arm valid.
            // Only apply error recovery if the arm is unresolved in its own scope.
            let erroneous = erroneous && (!scoped_branch(arg)
                || scopes.as_ref().is_none_or(|scopes| {
                    !specificity::all_results(arg, &mut |part| {
                        scopes.with_scope(ctx, part, |ctx| {
                            !matches!(part, Expr::Erroneous(..))
                                && (poly_argument(ctx, part) || ctx.evidence(part).is_some())
                        })
                    })
                }));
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
                if !fits || !strict_fit() {
                    return Some(false);
                }
                continue;
            }
            let mut attempt = solver.clone();
            attempt.unchecked = false;
            let mut argument_result = None;
            let lifted = poly_argument(ctx, arg).then(|| {
                let ty = attempt.lifted_input(ctx, arg, formal, site)?;
                argument_result = ty.as_ref().and_then(ivar);
                if args.len() == 1 {
                    nested_result = argument_result;
                    nested_parameter = solver.vars.len() == 0
                        && matches!(formal.direct_arguments(), [Type::Extends(_)])
                        && matches!(ty.as_ref().map(Type::direct_arguments), Some([Type::Inference(0)]));
                }
                Some(())
            });
            // Lifting an entire branch expression can hide links between
            // the result of a call and its recursive interface bounds.
            // Check each arm in its own scope before selecting an overload.
            if arg.branches()
                && matches!(formal.direct_arguments(), [Type::Extends(_) | Type::Super(_) | Type::Wildcard])
                && let Some(scopes) = scopes.as_ref()
                && !specificity::all_results(arg, &mut |arm| {
                    !matches!(arm, Expr::Call(_, _, _, None, _)) || scopes.with_scope(ctx, arm, |ctx| {
                        let mut probe = solver.clone();
                        let start = solver.vars.len();
                        if probe.lifted_argument(ctx, arm, formal).is_none() {
                            return true;
                        }
                        if probe.incompatible_wildcard(start, formal)
                            || probe.wildcard_intersection(formal, false).is_some()
                        {
                            return false;
                        }
                        // A capture can hide a result like Box<? super T> from a
                        // fixed Box<? extends Number> target. Leave nested calls
                        // to joint inference to avoid resolving whole subtrees again.
                        let check_capture = matches!(formal.direct_arguments(), [Type::Extends(_) | Type::Super(_)])
                            && proper(formal)
                            && probe.vars.iter_from(start).any(|v| v.capture.is_some())
                            && !nested_calls(arg, 1);
                        !check_capture || ctx.accepts_target(arm, formal)
                    })
                })
            {
                return Some(false);
            }
            if lifted == Some(None)
                || lifted.is_some()
                    && (attempt.wildcard_intersection(formal, false).is_some()
                        || attempt.incompatible_wildcard(solver.vars.len(), formal))
            {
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
            // Eager resolution may already have fixed the result to a raw
            // class. The unchecked conversion is to the enclosing formal,
            // so do not replace this type with a standalone estimate.
            let raw = || argument_result.is_some_and(|i| attempt.vars[i].eq.iter().any(|t| {
                matches!(t, Type::Object(_)) && types::unchecked_conversion(ctx.classes, t, formal).unwrap_or(false)
            }));
            if lifted.is_some() && (!attempt.unchecked || raw() || checked_nested()) {
                solver = attempt;
                strict_fit()
            } else {
                nested_result = None;
                nested_parameter = false;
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
    // A later retry on standalone argument types can lose X <: T <: U
    // and select a descriptor whose class bound the argument cannot meet.
    if reduced && resolve && own >= 2 && solver.vars.len() > own
        && let Some((_, t)) = solver.recursive_input_conflict(own)
        && params.iter().any(|p| ivar(p) == Some(t))
    {
        return Some(false);
    }
    // Exclude an overload with an incompatible array component before
    // selecting it. A later retry on typed arguments can lose the
    // constraints from a conditional or nested poly expression.
    if reduced && resolve && own >= 2 && solver.vars.len() > own
        && params.iter().any(|p| matches!(p, Type::Array(..)))
        && let Some((i, _, _)) = solver.dependent_lower_conflict(own)
        && params.iter().any(|p| matches!(array_variable(p), Some((v, 1..)) if v == i))
    {
        return Some(false);
    }
    // Only one argument may contribute to this check. With siblings,
    // their independent variables must not participate in the same glb.
    if reduced && resolve && solver.vars.len() >= 4
        && let [arg] = args
        && match arg {
            Expr::Call(_, _, a, None, _) if matches!(a.last(), Some(Expr::Lambda(_))) =>
                solver.dependent_chain(nested_result) && match resolution {
                    Resolution::FixedBranch(_) => chain_argument(ctx, arg, ChainSite::Argument(&params[0])),
                    _ => chain_argument(ctx, arg, solver.callback_site(own, &params[0]))
                        || matches!(resolution, Resolution::FreeResult)
                            && chain_argument(ctx, arg, ChainSite::FreeResult)
                        || matches!(resolution, Resolution::ArrayIdentity)
                            && chain_argument(ctx, arg, ChainSite::ArrayTarget),
                },
            Expr::Call(..) if own == 0 && let Some(v) = nested_result
                && solver.open_recursive_chain(v, &params[0])
                && !ctx.has_nested_callback(arg) => true,
            Expr::Call(..) if matches!(resolution, Resolution::FixedBranch(_)) =>
                !is_object(&params[0]) && solver.dependent_chain(None) && identity_chain(ctx, arg),
            Expr::Conditional(..) | Expr::Switch(_) if matches!(resolution, Resolution::FreeResult) =>
                solver.dependent_chain(nested_result) && free_result_argument(ctx, args)
                    .is_some_and(|call| chain_argument(ctx, call, ChainSite::FreeResult)),
            _ => if let Resolution::FixedBranch(pair) = resolution {
                let mode = match pair {
                    BranchPair::Class | BranchPair::Other if !is_object(&params[0]) =>
                        ChainSite::ObjectPair { class: matches!(pair, BranchPair::Class) },
                    _ if matches!(params[0], Type::Object(_) | Type::Parameterized(..)) =>
                        ChainSite::Branch(Some(&params[0])),
                    _ => ChainSite::Ordinary,
                };
                solver.dependent_chain(nested_result) && chain_argument(ctx, arg, mode)
            } else { false },
        }
        && !fresh::FreshVariables::bounded(
            solver.classes, &solver.vars, 0, &vec![None; solver.vars.len()],
        )
    {
        return Some(false);
    }
    // Check an overloaded consumer against the same target as an
    // assignment, before discarding its more specific candidate.
    if reduced && resolve && nested_parameter
        && let [arg @ Expr::Call(_, _, inner, None, _)] = args
        && matches!(inner.as_slice(), [Expr::Call(..), Expr::Call(..)])
        && let [formal] = params
        && solver.open_lower_with_sibling(0, 1)
    {
        return Some(solver.solution().is_some() || ctx.accepts_target(arg, formal));
    }
    // For feed(T, Supplier<U>) with U extends T, the array target
    // constrains the result Y of low(X) with Y extends X. Check
    // both inputs before a retry can widen them to Object. An array
    // cannot implement a recursive bound such as Comparable<A>.
    if reduced && resolve && own == 0 && solver.vars.len() >= 3
        && let [formal @ Type::Array(..)] = params
        && let [arg] = args
        && let Some((t, y)) = solver.supplier_output(ctx, arg, nested_result, formal)
    {
        let conflict = |p: usize| {
            let var = &solver.vars[p];
            let mut concrete = var.lower.iter().filter(|l| proper(l));
            if let Some(bound) = concrete.next() {
                return concrete.next().is_none() && !matches!(bound, Type::Array(..))
                    && types::glb(solver.classes, vec![bound.clone(), formal.clone()])
                        .non_error().is_none();
            }
            var.lower.iter().filter_map(ivar).any(|i| {
                let input = &solver.vars[i];
                input.lower.is_empty() && input.eq.is_empty() && input.recursive_upper(i)
            })
        };
        if conflict(t) || solver.declared_parent(y).is_some_and(conflict) {
            return Some(false);
        }
    }
    // A target on U must reach Y before X is fixed by the argument
    // of low(X). A second functional argument may also constrain U.
    if reduced && resolve && own == 0 && solver.vars.len() >= 4
        && let [formal] = params
        && formal.reference() && proper(formal) && !is_object(formal)
        && !matches!(formal, Type::Array(..))
        && let [arg] = args
        && let Some((t, y)) = solver.supplier_output(ctx, arg, nested_result, formal)
    {
        // Check for a solution before selecting the overload. T can be
        // Object, even when a recursive input would narrow it too early.
        let mut attempt = solver.clone();
        if attempt.add_eq(t, object()).is_ok()
            && attempt.add_eq(y, formal.clone()).is_ok()
            && attempt.solution().is_some()
        {
            return Some(true);
        }
    }
    // A dependent result U extends T participates in overload selection
    // for a nullary callback. A separate constraint on U, or an intervening
    // type variable between U and the input, needs ordinary resolution.
    if reduced && resolve && let Some(r) = nested_result
        && let [Expr::Call(_, _, inner, None, _)] = args
        && matches!(inner.last(), Some(Expr::Lambda(l)) if l.params.is_empty())
        && solver.vars[r].has_upper_target()
        && let Some(parent) = solver.declared_parent(r)
        && solver.declared_parent(parent).is_none()
        && solver.vars[parent].lower.iter().any(proper)
    {
        if solver.vars[r].lower.len() == 1 && solver.unbounded_lower(r, r + 1) {
            return Some(solver.solve_all(true).is_some());
        }
        // With dependent outputs javac resolves the input before U.
        // A single proper lower bound fixes T. For multiple inputs or
        // conditional arms their common supertype may be wider.
        if inner.len() == 2 && solver.dependent_output(r)
            && solver.vars[parent].lower.iter().filter(|t| proper(t)).nth(1).is_none()
        {
            let bounds = solver.vars[r].upper.iter().chain(solver.vars[parent].lower.iter())
                .filter(|t| proper(t)).cloned().collect();
            if types::glb(solver.classes, bounds).non_error().is_none() {
                return Some(false);
            }
        }
    }
    // In pick(call(factory(), ...)) the target only constrains V
    // in V <: T or V <: U <: T. A lifted Y can flow to T without fixing T to
    // its upper bound. Check all bounds with a wider T before
    // discarding the overload, independent of declaration order.
    if reduced && resolve && own == 0
        && let [call @ Expr::Call(_, _, inner, None, _)] = args
        && matches!(inner.first(), Some(Expr::Call(..)))
        && let Some(r) = nested_result
        && let Some(mid) = solver.declared_parent(r)
        && let t = solver.declared_parent(mid).unwrap_or(mid)
        && matches!(params, [target] if target.reference() && !is_object(target))
        && solver.vars[t].lower.iter().filter_map(ivar).any(|y| {
            let lifted = &solver.vars[y];
            if y == mid || y == r || !lifted.lower.is_empty() || !lifted.eq.is_empty() {
                return false;
            }
            if mid == t {
                // With a direct V <: T, a recursive factory is the only
                // other lower bound. Do not widen a shared input.
                lifted.recursive_upper(y)
                    && solver.vars[t].lower.iter().all(|b| matches!(ivar(b), Some(i) if i == r || i == y))
                    && solver.vars[t].eq.is_empty()
                    && !(0..solver.vars.len()).any(|i| {
                        i != r && i != t && i != y
                            && solver.depends(i).iter().any(|&j| j == r || j == t)
                    })
                    && !ctx.has_nested_callback(call)
            } else {
                // The implicit binary callback adds no bounds during
                // applicability. A proper upper bound on the factory
                // result need not fix the common input T.
                let binary = if let [_, callback @ Expr::Lambda(l)] = inner.as_slice()
                    && implicit_lambda(callback)
                {
                    if solver.declared_parent(y).is_some() { return true; }
                    l.params.len() == 2
                } else {
                    false
                };
                let declared = || lifted.upper.iter().take(lifted.declared_upper_count);
                !solver.vars[t].lower.iter().chain(&solver.vars[t].eq).any(proper)
                    && declared().all(proper) && declared().any(|b| !is_object(b))
                    && (binary || !ctx.has_nested_callback(call))
            }
        })
    {
        return Some(solver.clone().solution().is_some()
            || solver.add_eq(t, object()).is_ok() && solver.solution().is_some());
    }
    // When V is declared before both U and T, the proper target for V
    // may still widen T. Keep that order for a linked callback before
    // rejecting the more specific overload on the first argument alone.
    if reduced && resolve && own == 0 && solver.vars.len() == 4
        && let Some(r) = nested_result
        && let Some(mid) = solver.declared_parent(r)
        && let Some(t) = solver.declared_parent(mid)
        && r < mid && r < t
        && let [Expr::Call(receiver, name, inner, None, _)] = args
        && matches!(inner.as_slice(), [Expr::Call(_, _, a, None, _), Expr::Null, Expr::Lambda(_)] if a.is_empty())
        && let [formal @ Type::Object(_)] = params
        && !is_object(formal)
    {
        if solver.clone().solution().is_some() { return Some(true); }
        return Some(solver.solve_all(true).is_some()
            && invoked_methods(ctx, receiver.as_deref(), name, inner).is_some_and(|(site, methods)| {
                matches!(methods.as_slice(), [m]
                    if matches!(linked_target(ctx, m, site.as_ref(), inner, formal, true), Some(Ok(_))))
            }));
    }
    // In <X,Y> Y f(X), widening X cannot affect the result. Recheck
    // every bound with that input before accepting the candidate.
    if reduced && matches!(resolution, Resolution::IndependentInput)
        && solver.mixed_branch_bounds() && free_result_argument(ctx, args).is_some()
    {
        return Some(solver.add_eq(0, object()).is_ok() && solver.solution().is_some());
    }
    // In f(A[], B[]) with B extends A, dep(K, V...) contributes
    // V <: B and V <: K. Fixing A from the first argument alone can
    // conflict with K even though both inputs permit a wider A.
    if reduced && resolve && ctx.generic_overload && own == 2 && solver.vars.len() == own + 2
        && let [Type::Array(a, _), Type::Array(b, _)] = params
        && let (Some(parent), Some(child)) = (ivar(a), ivar(b))
        && solver.declared_parent(child) == Some(parent)
        && solver.vars[parent].upper.iter().all(is_object)
        && let [first, arg] = args && !matches!(first, Expr::Null) && !poly_argument(ctx, first)
        && dependent_array_input(ctx, arg).is_some_and(|e| !poly_argument(ctx, e))
    {
        return Some(solver.clone().solution().is_some()
            || solver.add_eq(parent, object()).is_ok() && solver.solution().is_some());
    }
    if reduced && resolve && (interface_factory_overload(&solver, own)
        || fixed_array_factory(ctx, &solver, own, params, args))
    {
        return Some(solver.clone().solution().is_some() || solver.solve_all(true).is_some());
    }
    Some(reduced && (!resolve || solver.solution().is_some()))
}

/// Why `arg` does not fit `formal` while a method is being selected, when it depends on an
/// unchecked call erased before its callbacks are reduced, or is a call that has a `raw` type only
/// after that.
pub(in crate::compile) fn selection_mismatch(
    ctx: &Context<'_, '_>,
    arg: &Expr,
    formal: &Type,
    raw: bool,
) -> Option<String> {
    let mut solver = applicability_solver(ctx.classes);
    solver.lifted_input(ctx, arg, &object(), LiftSite::MethodApplicability)?;
    if solver.late_erasure == 0 && !raw {
        return None;
    }
    let mut check = applicability_solver(ctx.classes);
    let fits = check.lifted_input(ctx, arg, formal, LiftSite::MethodApplicability).is_some();
    if fits && solver.late_erasure == 0 {
        return None;
    }
    let reason = check.failure_message().unwrap_or_else(|| {
        let actual = solver.selection_type(ctx, arg).unwrap_or_else(object);
        format!("(compiler.misc.inconvertible.types: {}, {})", check.show(&actual), check.show(formal))
    });
    Some(format!("(compiler.misc.no.conforming.assignment.exists: {reason})"))
}

/// The result `ty` of `arg`, with captures projected as in `project_nested_captures` if `arg` is an
/// invocation nested in another inferred one.
pub(in crate::compile) fn projected_result(ctx: &Context<'_, '_>, arg: &Expr, ty: Type) -> Type {
    if !ty.direct_arguments().iter().any(|t| matches!(t, Type::Super(_) | Type::Capture(_))) || !poly_argument(ctx, arg) {
        return ty;
    }
    let captured = types::capture_conversion(ctx.classes, ty.clone(), arg);
    let projected = Solver::new(ctx.classes).project_nested_captures(captured.clone());
    if projected == captured { ty } else { projected }
}

/// Whether the type that `arg` has while a method is selected fits `bound`.
pub(in crate::compile) fn selected_fits(ctx: &Context<'_, '_>, arg: &Expr, bound: &Type) -> bool {
    is_object(bound) || applicability_solver(ctx.classes).selection_type(ctx, arg)
        .is_some_and(|actual| ctx.convertible(&actual, bound, true).unwrap_or(false))
}

/// Why `arg` of type `actual` does not fit `formal` once its callbacks have been reduced.
pub(in crate::compile) fn late_mismatch(
    ctx: &Context<'_, '_>,
    arg: &Expr,
    actual: &Type,
    formal: &Type,
) -> Option<String> {
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    if solver.rules_out_array(ctx, arg, formal) {
        return None;
    }
    let reduced = solver.lifted_input(ctx, arg, formal, LiftSite::Argument).is_some() && {
        let nodes = std::mem::take(&mut solver.deferred);
        solver.reduce_nodes_until_failure(ctx, nodes, &BranchScopes::default(), true)
            .is_some_and(|failed| failed.is_empty())
            && solver.clone().solution().is_some()
    };
    if reduced {
        return None;
    }
    let reason = solver.failure_message().unwrap_or_else(|| {
        format!("(compiler.misc.inconvertible.types: {}, {})", solver.show(actual), solver.show(formal))
    });
    Some(format!("(compiler.misc.no.conforming.assignment.exists: {reason})"))
}

/// Use the nested call's bounds before deferred callbacks contribute their constraints (JLS 18.5.2.2).
pub(in crate::compile) fn nested_callback_applicability(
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
        // Unchecked applicability erases the invocation result before it meets the enclosing target,
        // and without the results of its deferred callbacks.
        if !deferred.is_empty() && let Some(values) = solver.clone().solution() {
            return Ok(Some(Solver::apply(&result, &values).erased()));
        }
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
    for ty in std::iter::once(&result).chain(switches.iter().map(|arg| arg.formal.as_ref())) {
        visit(ty, &mut |i| {
            if !required.contains(&i) {
                required.push(i);
            }
        });
    }
    if matches!(target, Type::Array(..)) {
        solver.uninferred_nodes = true;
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
pub(in crate::compile) fn from_arguments(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[Type],
    context: CallContext,
) -> Option<generics::InferredCall> {
    invocation(None, None, classes, owner, receiver, method, actual, context, false)
}

/// `from_arguments` for a call that is an argument of an enclosing invocation.
pub(in crate::compile) fn from_arguments_in(
    ctx: &Context<'_, '_>,
    sources: &[Expr],
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[Type],
    context: CallContext,
    argument: bool,
) -> Option<generics::InferredCall> {
    invocation(Some((ctx, sources)), None, ctx.classes, owner, receiver, method, actual, context, argument)
}

/// The argument whose nested result variable fails when javac's `lub` instantiates the variable
/// of its formal (see `nested_variable`), with the name of that variable.
pub(in crate::compile) fn nested_variable_failure(
    ctx: &Context<'_, '_>,
    sources: &[Expr],
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[Type],
) -> Option<(usize, String)> {
    let failed = Cell::new(None);
    if invocation(Some((ctx, sources)), Some(&failed), ctx.classes, owner, receiver, method, actual, CallContext::Discard, false).is_some() {
        return None;
    }
    let index = failed.get()?;
    let Expr::Call(receiver, name, inputs, _, _) = sources.get(index)? else { return None };
    let methods = ctx.argument_methods(receiver.as_deref(), name, inputs).ok()??;
    let Type::Variable(variable, _) = &methods.first()?.result else { return None };
    Some((index, variable.to_string()))
}

/// javac's `isBooleanOrNumeric` types a conditional as standalone when both operands are boolean,
/// numeric or `null` (JLS 15.25).
pub(in crate::compile) fn standalone_conditional(ctx: &Context<'_, '_>, yes: &Expr, no: &Expr) -> bool {
    let operand = |e: &Expr| {
        match e {
            Expr::Null => return true,
            Expr::Conditional(_, yes, no, _) => return standalone_conditional(ctx, yes, no),
            Expr::ReferenceCast(ty, ..) => {
                return ty.numeric()
                    || *ty == Type::Boolean
                    || types::wrapper_primitive(ty).is_some();
            }
            Expr::ArrayInit(..) | Expr::NewArray(..) => return false,
            Expr::New(ty, ..) => return types::wrapper_primitive(ty).is_some(),
            Expr::Call(..) => {
                if let Some(result) = ctx.boolean_or_numeric_call(e) {
                    return result;
                }
            }
            _ if poly(e) => return false,
            _ => {}
        }
        // `isBooleanOrNumeric` attributes a switch without a target.
        let ty = match e {
            Expr::Switch(switch) => ctx.probe_value_type(e)
                .or_else(|| ctx.speculative_switch_type(switch)),
            _ => ctx.evidence(e),
        };
        ty.is_some_and(|t| {
            let t = types::wrapper_primitive(&t).unwrap_or(t);
            t.numeric() || t == Type::Boolean
        })
    };
    operand(yes) && operand(no)
}

pub(in crate::compile) fn has_implicit_call_result(arg: &Expr) -> bool {
    !specificity::all_results(arg, &mut |result| {
        !matches!(result, Expr::Call(_, _, _, None, _))
    })
}

/// Whether an argument is pertinent to applicability (JLS 15.12.2.2): its failure makes
/// the method inapplicable instead of being reported in the body.
pub(super) fn pertinent(ctx: &Context<'_, '_>, arg: &Expr, formal: &Type) -> bool {
    match arg {
        Expr::Lambda(_) | Expr::MethodReference(..) if ivar(formal).is_some() => false,
        _ => pertinent_result(ctx, arg),
    }
}

pub(in crate::compile) fn pertinent_result(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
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

pub(in crate::compile) fn poly(arg: &Expr) -> bool {
    matches!(
        arg,
        Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
    )
}

#[derive(Clone, Default)]
pub(in crate::compile) enum BranchScopes {
    #[default]
    Outer,
    Arms(std::rc::Rc<std::cell::RefCell<HashMap<usize, std::rc::Rc<BranchScope>>>>),
}

pub(in crate::compile) struct BranchScope {
    locals: super::SharedVec<(String, Type)>,
    constants: HashMap<String, Literal>,
    bindings: HashSet<usize>,
    binding_scope: usize,
    finals: FinalAssignments,
    catches: Vec<String>,
}

impl BranchScopes {
    pub(in crate::compile) fn arms() -> Self {
        Self::Arms(Default::default())
    }

    pub(in crate::compile) fn record(&self, ctx: &Context<'_, '_>, expr: &Expr) {
        let Self::Arms(scopes) = self else { return };
        scopes.borrow_mut().insert(
            std::ptr::from_ref(expr) as usize,
            std::rc::Rc::new(BranchScope {
                locals: ctx.locals.clone(),
                constants: ctx.local_constants.clone(),
                bindings: ctx.match_bindings.clone(),
                binding_scope: ctx.binding_scope,
                finals: ctx.finals.clone(),
                catches: ctx.catches.clone(),
            }),
        );
    }

    pub(in crate::compile) fn collect(ctx: &Context<'_, '_>, arg: &Expr) -> Option<Self> {
        if !scoped_branch(arg) {
            return Some(Self::Outer);
        }
        let scopes = Self::Arms(Default::default());
        ctx.type_probe(&mut Pool::default())
            .conditional_arm(arg, ConditionalContext::BranchScopes(&scopes))
            .ok()?;
        Some(scopes)
    }

    /// A standalone numeric conditional performs its own conversions. Its
    /// enclosing invocation sees one result, even inside a deferred switch.
    /// Classify each conditional with the bindings of its enclosing arm.
    pub(super) fn all_results<'e>(
        &self,
        ctx: &Context<'_, '_>,
        expr: &'e Expr,
        test: &mut impl FnMut(&'e Expr) -> bool,
    ) -> bool {
        match expr {
            Expr::Switch(switch) => specificity::switch_results(switch)
                .into_iter().all(|r| self.all_results(ctx, r, test)),
            Expr::Conditional(_, a, b, _)
                if self.with_scope(ctx, expr, |ctx| !standalone_conditional(ctx, a, b)) =>
            {
                self.all_results(ctx, a, test) && self.all_results(ctx, b, test)
            }
            _ => test(expr),
        }
    }

    pub(super) fn extend(&mut self, other: Self) {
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

    pub(super) fn inherit(&self, expr: &Expr, deferred: &[Deferred<'_>]) {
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

    /// Gives the callbacks deferred while lifting `expr` the scope of `expr`.
    pub(super) fn adopt(&self, expr: &Expr, deferred: &mut [Deferred<'_>]) {
        if matches!(self, Self::Arms(_)) {
            self.inherit(expr, deferred);
            for arg in deferred {
                if matches!(arg.scopes, Self::Outer) {
                    arg.scopes = self.clone();
                }
            }
        }
    }

    pub(in crate::compile) fn with_scope<T>(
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

// A prior bounded factory supplies its own array class even
// when unrelated arguments separate the two shared parameters.
pub(in crate::compile) fn bounded_branch_target(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>,
    prefix: &[Type], args: &[Expr], target: Option<&Type>,
) -> Option<Type> {
    let i = prefix.len();
    if method.flags & VARARGS != 0 { return None; }
    let t = method.inference_target.as_ref().or(target)?;
    let [Type::Extends(bound)] = t.direct_arguments() else { return None };
    let Type::Array(c, _) = bound.as_ref() else { return None };
    if !matches!(c.as_ref(), Type::Object(_))
        || ctx.classes.get(c.declared_name()?).ok()?.flags & INTERFACE == 0 { return None; }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    let f = sig.params.get(i)?;
    let v = ivar(f)?;
    if !solver.vars[v].upper.iter().all(is_object)
        || sig.params.len() != args.len() || sig.result.declared_name() != t.declared_name()
        || sig.result.direct_arguments() != std::slice::from_ref(f) { return None; }
    let k = sig.params.iter().position(|p| p == f)?;
    if k >= i || !sig.params.iter().enumerate().all(|(j,p)| j == k || j == i || proper(p)) { return None; }
    let Type::Array(class, _) = bounded_array_type(ctx, &args[k], ArrayBound::NullInput)? else { return None };
    if ctx.classes.get(class.declared_name()?).ok()?.flags & FINAL != 0 { return None; }
    recursive_array_branches(ctx, &args[i], None, true).then(|| (**bound).clone())
}

// The first argument may have acquired an intersection such as
// Integer & Runnable from the enclosing wildcard. Only the wildcard
// also applies to the second array. Combine it with that array's own
// class bound, keeping branch expressions in joint inference.
// A fresh first component can instead carry the class bound from
// the wildcard itself. Preserve that class for both array allocations.
pub(in crate::compile) fn paired_array_target(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>,
    prefix: &[Type], args: &[Expr], target: Option<&Type>,
) -> Option<Type> {
    let [Type::Array(first, _)] = prefix else { return None };
    let [left, right] = args else { return None };
    let fresh = matches!(first.as_ref(), Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE));
    if method.flags & VARARGS != 0 || (!fresh && first.intersection_bounds().is_none()) { return None; }
    let t = method.inference_target.as_ref().or(target)?;
    let [Type::Extends(bound)] = t.direct_arguments() else { return None };
    let Type::Array(component, _) = bound.as_ref() else { return None };
    let input = dependent_array_input(ctx, left)?;
    if poly_argument(ctx, input) || matches!(input, Expr::Null) { return None; }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    let [a, b] = sig.params.as_slice() else { return None };
    if a != b || ivar(a).is_none() || sig.result.direct_arguments() != std::slice::from_ref(a)
        || sig.result.declared_name() != t.declared_name() { return None; }
    let kind = if fresh { ArrayBound::ScalarComponent } else { ArrayBound::Own };
    let Type::Array(own, _) = bounded_array_type(ctx, right, kind)? else { return None };
    let class = if fresh { component } else { &own };
    if fresh && (is_object(class) || !class.direct_arguments().is_empty()) { return None; }
    if ctx.classes.get(class.declared_name()?).ok()?.flags & INTERFACE != 0 { return None; }
    let meet = types::glb(ctx.classes, vec![*own, (**component).clone()]).non_error()?;
    Some(meet.array_of(1))
}

impl<'e> Solver<'_, '_, 'e> {
    pub(super) fn ready_unchecked_callback(&self, ctx: &Context<'_, '_>, value: &'e Expr, param: &Type) -> bool {
        if !matches!(value, Expr::MethodReference(base, name, ..) if ctx.exact_reference(base, name))
            && !ctx.functional_signature(param).is_ok_and(|(_, inputs, _)| inputs.iter().all(proper))
        {
            return false;
        }
        let mut check = self.clone();
        check.unchecked = false;
        check.functional(ctx, value, param).is_some() && check.unchecked
    }
}

/// Whether `arg` waits for the inference variables in its parameter types, and the type of the call
/// mentions variables that join the enclosing inference.
pub(in crate::compile) fn stuck_callback(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    diamond: bool,
    arity: usize,
    index: usize,
    arg: &Expr,
) -> bool {
    if !diamond && (!method.generic() || method.fixed_parameters && !ctx.solved()) || !(implicit_lambda(arg)
        || matches!(arg, Expr::MethodReference(base, name, ..) if !ctx.exact_reference(base, name)))
    {
        return false;
    }
    let mut solver = Solver::new(ctx.classes);
    let signature = if diamond {
        let enclosing = match receiver {
            Some(Type::Member(outer, _)) => Some(outer.as_ref()),
            _ => None,
        };
        solver.constructor_type(method.owner, Some(method), enclosing)
    } else {
        solver.method_type(method.owner, receiver, method)
    };
    let Some(mut mt) = signature else { return false };
    if method.flags & VARARGS != 0 && calls::expand_varargs(&mut mt.params, arity).is_none() {
        return false;
    }
    !proper(&mt.result) && mt.params.get(index).is_some_and(|formal| {
        ivar(formal).is_some()
            || ctx.functional_signature(formal).is_ok_and(|(_, inputs, _)| !inputs.iter().all(proper))
    })
}

// Substituting Object can turn ? extends T into an unbounded wildcard,
// hiding an unchecked conversion that occurred during applicability.
// Check callbacks that did not need the target to resolve their inputs.
pub(in crate::compile) fn unchecked_callback_result(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    actual: &[Type],
    first: usize,
) -> bool {
    let mut signature = None;
    args.iter().zip(actual).enumerate().skip(first).any(|(index, (arg, ty))| {
        if !matches!(arg, Expr::MethodReference(..) | Expr::Lambda(..))
            || !ctx.functional_signature(ty).is_ok_and(|(_, _, result)| {
                wildcarded(&result) && result.reifiable()
            })
        {
            return false;
        }
        let Some((solver, params)) = signature.get_or_insert_with(|| {
            let mut solver = Solver::new(ctx.classes);
            let mut mt = solver.method_type(method.owner, receiver, method)?;
            if method.flags & VARARGS != 0 {
                calls::expand_varargs(&mut mt.params, args.len())?;
            }
            Some((solver, mt.params))
        }) else { return false };
        params.get(index).is_some_and(|formal| solver.ready_unchecked_callback(ctx, arg, formal))
    })
}

/// The target type for the argument expression `args[0]`, passed to `method` after
/// arguments of types `prefix`, inferred per JLS 18.5.2: the element type for a
/// variable-arity argument. `target` is the target type of the invocation itself.
pub(in crate::compile) fn argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Type> {
    // In <T> C<T> of(T...), a target C<F> fixes T by equality. Once an
    // earlier argument used F, later lambdas and references share that target.
    // Avoid rebuilding the inference problem for each remaining suffix.
    if method.flags & VARARGS != 0 && !method.competing_overload
        && matches!(args.first(), Some(Expr::Lambda(_) | Expr::MethodReference(..)))
        && let Some(goal @ Type::Parameterized(owner, arguments)) = target
        && method.inference_target.as_ref() == Some(goal)
        && let [element @ (Type::Object(_) | Type::Parameterized(..))] = arguments.as_slice()
        && prefix.last() == Some(element) && proper(element)
        && let [Type::Array(component, _)] = method.params.as_slice()
        && component.as_ref() == element
    {
        let mut solver = Solver::new(ctx.classes);
        solver.jls = true;
        if let Some(MethodType { params, result: Type::Parameterized(name, result), .. }) =
            solver.method_type(method.owner, receiver, method)
            && name == *owner && solver.vars.len() == 1
            && let [Type::Array(item, _)] = params.as_slice()
            && ivar(item) == Some(0)
            && let [parameter] = result.as_slice()
            && ivar(parameter) == Some(0)
        {
            return Some(element.clone());
        }
    }
    cached_argument_target(ctx, method, receiver, prefix, args, target, false, true)
}

/// Whether any of `args` is erroneous to javac before inference checks its stuck arguments.
pub(in crate::compile) fn erroneous_arguments(ctx: &Context<'_, '_>, args: &[Expr]) -> bool {
    args.iter().any(|arg| match arg {
        _ if functional_result(arg) => false,
        _ if let Some(ty) = ctx.evidence(arg) => {
            erroneous_value(arg, &ty) || ctx.classes.erroneous_type(&ty).unwrap_or(true)
        }
        // An applicable call fails only in its stuck arguments.
        Expr::Call(receiver, name, inner, None, _) if inner.iter().any(stuck_argument) => {
            erroneous_arguments(ctx, inner)
                || !invoked_methods(ctx, receiver.as_deref(), name, inner).is_some_and(
                    |(receiver, methods)| {
                        methods.iter().any(|m| {
                            [Phase::Loose, Phase::Varargs].into_iter().any(|phase| {
                                applicable(ctx, m, receiver.as_ref(), inner, phase) != Some(false)
                            })
                        })
                    },
                )
        }
        _ => true,
    })
}

/// Whether `arg` is a call that no method applies to, or nests one among its arguments.
fn failed_argument(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    let Expr::Call(receiver, name, inner, None, _) = arg else { return false };
    inner.iter().any(|arg| failed_argument(ctx, arg))
        || invoked_methods(ctx, receiver.as_deref(), name, inner).is_some_and(|(receiver, methods)| {
            !methods.iter().any(|m| {
                [Phase::Loose, Phase::Varargs].into_iter().any(|phase| applicable(ctx, m, receiver.as_ref(), inner, phase) != Some(false))
            })
        })
}

fn stuck_argument(arg: &Expr) -> bool {
    functional_result(arg)
        || matches!(arg, Expr::Call(_, _, inner, None, _) if inner.iter().any(stuck_argument))
}

/// Whether every functional argument of the nested call `arg` waits for its parameter types.
pub(in crate::compile) fn implicit_stuck_argument(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    // Keep absence distinct from a pertinent functional argument. Searching
    // each suffix for a lambda before recursing makes a chain quadratic.
    fn nested(ctx: &Context<'_, '_>, args: &[Expr]) -> Option<bool> {
        let mut result = None;
        for arg in args {
            let implicit = match arg {
                Expr::Call(_, _, inner, None, _) => nested(ctx, inner),
                _ if functional_result(arg) => Some(!pertinent_result(ctx, arg)),
                _ => None,
            };
            match implicit {
                Some(false) => return Some(false),
                Some(true) => result = Some(true),
                None => {}
            }
        }
        result
    }
    match arg {
        Expr::Call(_, _, inner, None, _) => nested(ctx, inner) == Some(true),
        _ => !pertinent_result(ctx, arg),
    }
}

pub(in crate::compile) type ArgumentTarget = fn(
    &Context<'_, '_>,
    &calls::Candidate<'_>,
    Option<&Type>,
    &[Type],
    &[Expr],
    Option<&Type>,
) -> Option<Type>;

/// `argument_target`, but only if the argument fits it: javac does not report a nested call's
/// stuck argument beside an erroneous sibling.
pub(in crate::compile) fn fitting_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Type> {
    cached_argument_target(ctx, method, receiver, prefix, args, target, false, false)
}

pub(in crate::compile) fn fixed_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Type> {
    cached_argument_target(ctx, method, receiver, prefix, args, target, true, true)
}

// A callback can forward an input or the result of a call that has
// no concrete argument to determine its type. Follow these through
// generic invocations, but stop at standalone results like x.toString().
pub(in crate::compile) fn forwards(ctx: &Context<'_, '_>, params: &[String], e: &Expr) -> bool {
    !specificity::all_results(e, &mut |part| match part {
        Expr::Name(name, _) => !params.contains(name),
        Expr::Call(receiver, name, args, None, _) if poly_argument(ctx, part) => {
            if args.is_empty() {
                return false;
            }
            let open: Vec<_> = args.iter().map(|a| forwards(ctx, params, a)).collect();
            let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args)
            else {
                return false;
            };
            // A concrete argument determines only variables in its formal.
            // For <A,B> B second(A a,B b), only b constrains the result.
            methods.iter().filter(|m| generic_result(m)).all(|m| {
                let mut probe = Solver::new(ctx.classes);
                let Some(mut signature) = probe.method_type(m.owner, site.as_ref(), m) else {
                    return false;
                };
                if m.flags & VARARGS != 0 && args.len() > signature.params.len()
                    && calls::expand_varargs(&mut signature.params, args.len()).is_none()
                {
                    return false;
                }
                let mut known = vec![false; probe.vars.len()];
                for (&forwarded, formal) in open.iter().zip(&signature.params) {
                    if !forwarded {
                        visit(formal, &mut |v| known[v] = true);
                    }
                }
                // Concrete parameters such as String provide no information
                // about a method's type variables, just like a nullary call.
                if !open.contains(&true) && known.contains(&true) {
                    return true;
                }
                let mut determined = true;
                visit(&signature.result, &mut |v| determined &= known[v]);
                determined
            })
        }
        _ => true,
    })
}

fn fresh_interface_bound(ctx: &Context<'_, '_>, ty: &Type) -> bool {
    let Type::Variable(name, bound) = ty else { return false };
    if !name.starts_with(crate::syntax::FRESH_VARIABLE) { return false; }
    let interface = |ty: &Type| ty.declared_name().is_some_and(|name| {
        ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE != 0)
    });
    match &*bound.resolved() {
        Type::Intersection(bounds) => bounds.iter().all(interface),
        ty => interface(ty),
    }
}

// Check both calls before passing the array target through a lambda.
// A bound on the supplier or a fixed array return type can determine
// a narrower runtime component independently of the target.
fn unbounded_array_supplier(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    let Expr::Call(receiver, name, args, None, _) = arg else { return false };
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters || method.flags & VARARGS == 0 { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    solver.vars.len() == 1 && solver.vars[0].upper.iter().all(is_object)
        && matches!(&sig.result, Type::Array(t, _) if ivar(t) == Some(0))
        && matches!(sig.params.as_slice(), [f, p] if p == &sig.result
            && ctx.functional_signature(f).is_ok_and(|(_, inputs, r)| inputs.is_empty() && ivar(&r) == Some(0)))
}

fn supplier_array_factory(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    let Expr::Call(receiver, name, args, None, _) = arg else { return false };
    let [input] = args.as_slice() else { return false };
    if single_variable_factory(ctx, input).is_none() { return false; }
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    solver.vars.len() == 1 && solver.vars[0].upper.iter().all(is_object)
        && matches!(&sig.result, Type::Array(t, _) if ivar(t) == Some(0))
        && matches!(sig.params.as_slice(), [p] if ivar(p) == Some(0)
            || method.flags & VARARGS != 0 && p == &sig.result)
}

// In array(box(factory())), the type variable of box can widen to
// accommodate both the recursive factory result and the array component.
// A concrete input instead gives the box its own lower bound.
fn boxed_factory(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    let Expr::Call(receiver, name, args, None, _) = arg else { return false };
    let [input] = args.as_slice() else { return false };
    if !factory_variable(ctx, input, FactoryPosition::BoxedInput)
        .is_some_and(|f| f.vars[0].recursive_upper(0))
    {
        return false;
    }
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters || method.flags & VARARGS != 0 { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    solver.vars.len() == 1 && solver.vars[0].upper.iter().all(is_object)
        && matches!(sig.params.as_slice(), [p] if ivar(p) == Some(0))
        && matches!(sig.result.direct_arguments(), [t] if ivar(t) == Some(0)
            || matches!(t, Type::Super(u) if ivar(u) == Some(0)))
}

fn contravariant_array(params: &[Type], result: &Type) -> bool {
    matches!(params, [first, last] if last == result
        && matches!(result, Type::Array(t, _) if ivar(t) == Some(0))
        && matches!(first.direct_arguments(), [Type::Super(t)] if ivar(t) == Some(0)))
}

// Every identity in a chain requests the same array target. Cache the
// result for each suffix so that checking all wrappers takes one pass.
fn boxed_array_target(ctx: &Context<'_, '_>, arg: &Expr, target: &Type) -> Option<Type> {
    let Expr::Call(_, _, args, None, _) = arg else { return None };
    if !matches!(args.first(), Some(Expr::Call(..))) { return None; }
    ctx.memo(std::ptr::from_ref(arg) as usize, "boxed array target", &[Some(target)], || {
        if let [inner] = args.as_slice() && identity_method(ctx, arg) {
            return boxed_array_target(ctx, inner, target);
        }
        boxed_array_call(ctx, arg).then(|| target.clone())
    })
}

// A class-bounded factory cannot supply the whole array for <T> T[] f(T...).
// A bound on T itself may change the component independently of the caller.
pub(super) fn plain_array_factory(
    ctx: &Context<'_, '_>, arg: &Expr, outer: &Solver<'_, '_, '_>, i: usize, site: LiftSite,
) -> bool {
    let component = &outer.vars[i];
    let Expr::Call(receiver, name, args, None, _) = arg else { return false };
    let [input] = args.as_slice() else { return false };
    let Some(nested) = single_variable_factory(ctx, input) else { return false };
    // During applicability the inherited type arguments can still
    // conflict with a sibling. Once the other arguments have supplied
    // a component target, use it for the array unless the input is raw.
    let joined = site == LiftSite::ArgumentTarget
        && component.lower.iter().filter(|t| proper(t)).nth(1).is_some();
    if !nested.vars[0].upper.iter().all(|b| nested.generic_supertypes(b).is_empty()
        || joined && matches!(b, Type::Object(n) if ctx.classes.get(n).is_ok_and(|c|
            !c.signature.as_deref().is_some_and(|s| s.starts_with('<'))))) {
        return false;
    }
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters || method.flags & VARARGS == 0 { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    // An interface bound still needs joint inference with any sibling
    // that is open or has already widened to Object.
    let allow_interface = component.lower.iter().all(|t| !is_object(t) && (proper(t)
        || ivar(t).is_some_and(|j| outer.vars[j].lower.iter().any(proper))));
    solver.vars.len() == 1 && solver.vars[0].upper.len() == 1
        && solver.vars[0].upper.iter().all(|b| is_object(b) || allow_interface && matches!(b, Type::Object(n)
            if ctx.classes.get(n).is_ok_and(|c| c.flags & INTERFACE != 0)))
        && matches!(sig.params.as_slice(), [p] if p == &sig.result)
        && matches!(&sig.result, Type::Array(t, _) if ivar(t) == Some(0))
}

pub(in crate::compile) fn boxed_array_call(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    let Expr::Call(receiver, name, args, None, _) = arg else { return false };
    let [first, rest @ ..] = args.as_slice() else { return false };
    if !rest.iter().all(|a| matches!(a, Expr::Null)) || !boxed_factory(ctx, first) { return false; }
    let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
    let [method] = methods.as_slice() else { return false };
    if method.raw_receiver || method.fixed_parameters || method.flags & VARARGS == 0 { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    solver.vars.len() == 1 && solver.vars[0].upper.iter().all(is_object)
        && contravariant_array(&sig.params, &sig.result)
}

// A wildcard left by an unresolved callback is not a component type.
// An intersection with Number would otherwise let an Object[] pass a
// Number[] conversion check and fail JVM verification.
pub(in crate::compile) fn unresolved_array_component(ty: &Type) -> bool {
    matches!(ty, Type::Array(component, _) if matches!(array_leaf(component),
        Type::Intersection(bounds) if bounds.contains(&Type::Wildcard)))
}

pub(in crate::compile) fn array_leaf(mut ty: &Type) -> &Type {
    while let Type::Array(component, _) = ty { ty = component; }
    ty
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArrayInput { Shared, Dependent, Covariant }

// In f(T, X -> T), a lambda with proper inputs contributes only a
// lower bound. Its result must not fix the runtime array type of a
// sibling dep(K, V...) where V extends K.
pub(in crate::compile) fn output_array_argument(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>, args: &[Expr],
) -> Option<(Type, Option<std::num::NonZeroUsize>)> {
    let [arg @ Expr::Call(_, _, inner, None, Some(call)), Expr::Lambda(l)] = args else { return None };
    let [input] = inner.as_slice() else { return None };
    if l.params.is_empty() || method.flags & VARARGS != 0 || method.fixed_parameters || !method.generic() {
        return None;
    }
    // Branches may introduce distinct captures during a standalone probe.
    if input.branches() { return None; }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    let [first, callback] = sig.params.as_slice() else { return None };
    if !proper(&sig.result) || solver.vars.len() != 1 || ivar(first) != Some(0)
        || !solver.vars[0].upper.iter().all(is_object) { return None; }
    let (_, inputs, output) = ctx.functional_signature(callback).ok()?;
    if output != *first || !inputs.iter().all(proper) { return None; }
    dependent_array_input(ctx, arg)?;
    if single_variable_factory(ctx, input).is_some() {
        return Some((object().array_of(1), std::num::NonZeroUsize::new(call.arguments)));
    }
    let t @ Type::Array(..) = ctx.receiver_type(arg)? else { return None };
    Some((t, None))
}

fn independent_key(ctx: &Context<'_, '_>, input: &Expr) -> bool {
    !poly_argument(ctx, input) || single_variable_factory(ctx, input)
        .is_some_and(|s| s.vars[0].upper.iter().all(is_object))
}

// Recognize <K, V extends K> V[] dep(K, V...). Erasure alone misses
// additional interface bounds on K that constrain the component.
fn dependent_array_input<'e>(ctx: &Context<'_, '_>, arg: &'e Expr) -> Option<&'e Expr> {
    let Expr::Call(base, name, inner, None, _) = arg else { return None };
    let [input] = inner.as_slice() else { return None };
    let (site, methods) = invoked_methods(ctx, base.as_deref(), name, inner)?;
    let [m] = methods.as_slice() else { return None };
    if m.flags & VARARGS == 0 || m.fixed_parameters || m.raw_receiver { return None; }
    let mut nested = Solver::new(ctx.classes);
    let sig = nested.method_type(m.owner, site.as_ref(), m)?;
    let [key, values] = sig.params.as_slice() else { return None };
    let Type::Array(element, _) = values else { return None };
    let child = ivar(element)?;
    let parent = nested.declared_parent(child)?;
    if values != &sig.result || ivar(key) != Some(parent)
        || nested.vars[child].declared_upper_count != 1 || !nested.vars[parent].upper.iter().all(is_object)
    {
        return None;
    }
    Some(input)
}

// An array can implement the component bound (e.g. Cloneable) without
// being convertible to the whole varargs array.
fn array_as_element(solver: &Solver<'_, '_, '_>, arg: &Expr, array: &Type, component: &Type) -> bool {
    matches!(arg, Expr::NewArray(ty, ..) if solver.assignable(ty, component) && !solver.assignable(ty, array))
}

// A parameterized interface can target the next element if the first
// argument already has that exact bound. Keep joint inference when an
// inherited parameterization could constrain another upper bound.
fn independent_interface_bound(
    solver: &Solver<'_, '_, '_>, input: &Solver<'_, '_, '_>, first: &Type, bound: &Type,
) -> bool {
    let Some(bounds) = first.intersection_bounds() else { return false };
    let erased = bound.erased();
    bounds.contains(bound)
        && bounds.iter().all(|b| b == bound || (!matches!(b, Type::Variable(..))
            && !solver.assignable(&erased, &b.erased())))
        && !input.vars[0].upper.iter().any(|b| solver.assignable(&erased, &b.erased()))
}

fn recursive_bounded_input(s: &Solver<'_, '_, '_>) -> bool {
    s.vars[0].recursive_upper(0) && matches!(s.vars[0].upper.first(),
        Some(Type::Object(_)))
}

enum ArrayBound<'a> { Own, Sibling, NullInput, ScalarComponent, ExactComponent(&'a Type), Covariant(&'a Type), Concrete(&'a Type) }

// A varargs factory with a bounded component and no actual elements
// needs its own erasure at the call site. Its fresh scalar input does
// not impose that erasure on a sibling sharing a covariant target.
fn bounded_array_type(ctx: &Context<'_, '_>, arg: &Expr, kind: ArrayBound<'_>) -> Option<Type> {
    let own_target = !matches!(kind, ArrayBound::Sibling);
    let Expr::Call(receiver, name, args, None, _) = arg else { return None };
    let [input] = args.as_slice() else { return None };
    let (site, methods) = invoked_methods(ctx, receiver.as_deref(), name, args)?;
    let [m] = methods.as_slice() else { return None };
    if m.flags & VARARGS == 0 || m.raw_receiver || m.fixed_parameters
        || !matches!(m.result.erased(), Type::Array(t, _) if (!is_object(&t) || matches!(kind, ArrayBound::ExactComponent(_) | ArrayBound::Covariant(_)))
            && (own_target || t.declared_name().is_some_and(|name| ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0))))
    {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(m.owner, site.as_ref(), m)?;
    // In f(array(rec()), new U[0]) with a covariant result, the
    // expanded element can have its own recursive interface bound.
    // The concrete sibling must not narrow that runtime component.
    if let ArrayBound::Covariant(c) = kind
        && solver.vars.len() == 1 && solver.vars[0].upper.iter().all(is_object)
        && matches!(sig.params.as_slice(), [a] if *a == sig.result
            && matches!(a, Type::Array(t, _) if ivar(t) == Some(0)))
    {
        let input = factory_variable(ctx, input, FactoryPosition::BoxedInput)?;
        let var = &input.vars[0];
        return (var.recursive_upper(0) && var.upper.len() == 1 && var.upper[0].erased() == c.erased())
            .then(|| c.clone().array_of(1));
    }
    (solver.vars.len() == 1 && solver.vars[0].declared_upper_count == 1
        && solver.vars[0].upper.iter().all(|t| match kind {
            ArrayBound::ExactComponent(c) => t == c,
            _ => matches!(t, Type::Object(_)),
        })
        && matches!(sig.params.as_slice(), [p, a] if a == &sig.result && ivar(p) == Some(0)
            && matches!(a, Type::Array(t, _) if **t == *p))
        && if matches!(kind, ArrayBound::NullInput) {
            matches!(input, Expr::Null)
        } else if own_target {
            factory_variable(ctx, input, FactoryPosition::BoxedInput)
                .is_some_and(|s| s.vars[0].upper.iter().all(is_object)
                    // An array already implements Cloneable and Serializable.
                    // Keep the sibling's possible array component in that case.
                    || s.vars[0].recursive_upper(0) && match kind {
                        ArrayBound::ScalarComponent | ArrayBound::ExactComponent(_) => true,
                        // A shared upper bound can determine the erasure of
                        // the enclosing parameter. Keep joint inference then.
                        ArrayBound::Concrete(c) => !s.vars[0].upper.iter()
                            .any(|bound| solver.assignable(c, &bound.erased())),
                        _ => false,
                    }
                    || recursive_bounded_input(&s)
                        && !solver.assignable(&m.result.erased(), &solver.vars[0].upper[0]))
        } else {
            single_variable_factory(ctx, input).is_some()
        })
        .then(|| match kind {
            ArrayBound::ExactComponent(t) => t.clone().array_of(1),
            _ => m.result.erased(),
        })
}

// The input of a bounded varargs factory may satisfy interfaces that
// the runtime component of its empty array does not. When joining two
// arrays in f(T, T) or f(T...), contribute the allocated array as a lower bound.
pub(in crate::compile) fn paired_array_allocation(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>,
    args: &[Expr], prefix: &[Type], target: Option<&Type>,
) -> Option<Type> {
    if method.fixed_parameters || !method.generic() { return None; }
    let [first, second] = args else { return None };
    let (arg, sibling) = match prefix {
        [] => (first, second),
        [_] => (second, first),
        _ => return None,
    };
    match sibling {
        Expr::NewArray(Type::Array(c, _), ..) if matches!(c.as_ref(), Type::Object(_)) => {}
        Expr::Call(..) => {
            let input = dependent_array_input(ctx, sibling)?;
            if poly_argument(ctx, input) || matches!(input, Expr::Null) { return None; }
        }
        _ => return None,
    }
    let target = method.inference_target.as_ref().or(target);
    // Preserve a reifiable target such as Comparable<?>[] through inference.
    // Erasing its component here would lose the exact bound of the factory.
    let kind = match target {
        Some(Type::Array(t, _)) if t.reifiable() => ArrayBound::ExactComponent(t),
        Some(t) if matches!(sibling, Expr::NewArray(..))
            && let [Type::Extends(b)] = t.direct_arguments()
            && let Type::Array(c, _) = b.as_ref()
            && matches!(c.as_ref(), Type::Parameterized(..)) && c.reifiable() => ArrayBound::Covariant(c),
        _ => ArrayBound::ScalarComponent,
    };
    let array = bounded_array_type(ctx, arg, kind)?;
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    let a = match sig.params.as_slice() {
        [a, b] if method.flags & VARARGS == 0 && a == b => a,
        [Type::Array(c, _)] if method.flags & VARARGS != 0 => c.as_ref(),
        _ => return None,
    };
    if !solver.vars[ivar(a)?].upper.iter().all(is_object) { return None; }
    // In T first(T, T), the concrete sibling is a lower bound. It must
    // not narrow an array whose declared bound matches the result target.
    if sig.result == *a && matches!(sibling, Expr::NewArray(..)) && target == Some(&array) {
        return Some(array);
    }
    if sig.result.direct_arguments() != std::slice::from_ref(a) { return None; }
    if let Some(t) = target {
        if t.declared_name() != sig.result.declared_name() { return None; }
        match t.direct_arguments() {
            [Type::Wildcard] => {}
            [Type::Extends(b)] if **b == array && matches!(sibling, Expr::NewArray(..)) => {}
            [Type::Extends(b)] if matches!(b.as_ref(), Type::Array(c, _) if is_object(c)) => {}
            [Type::Extends(b)] if matches!(sibling, Expr::Call(..))
                && matches!(prefix, [Type::Array(c, _)] if c.intersection_bounds().is_some()) => {
                let Type::Array(component, _) = b.as_ref() else { return None };
                let Type::Array(own, _) = array else { return None };
                if !component.direct_arguments().is_empty()
                    || ctx.classes.get(component.declared_name()?).ok()?.flags & INTERFACE == 0
                {
                    return None;
                }
                let meet = types::glb(ctx.classes, vec![*own, (**component).clone()]).non_error()?;
                return Some(meet.array_of(1));
            }
            _ => return None,
        }
    }
    Some(array)
}

// A nested array can be passed as either the entire varargs array or
// one element. Standalone attribution may choose a different array rank.
fn independent_array_call(ctx: &Context<'_, '_>, arg: &Expr, input_kind: ArrayInput) -> bool {
    let Some(mut call) = sole_non_null_result(arg) else { return false };
    // A forwarding call may have other arguments, but they must
    // contribute no additional bound to its result variable.
    let (args, arity) = loop {
        let Expr::Call(receiver, name, args, None, _) = call else { return false };
        let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
        let [method] = methods.as_slice() else { return false };
        if method.flags & VARARGS != 0 {
            // A non-null input to a nested invocation can introduce
            // a competing bound before the enclosing call is solved.
            if input_kind == ArrayInput::Covariant {
                // Actual varargs elements can constrain the component
                // independently of the assignment's wildcard bound.
                if args.len() >= method.params.len()
                    || !matches!(method.result.erased(), Type::Array(t, _) if is_object(&t))
                {
                    return false;
                }
                let free = |e: &Expr| factory_variable(ctx, e, FactoryPosition::BoxedInput)
                    .is_some_and(|input| input.vars[0].recursive_upper(0));
                match args.as_slice() {
                    [Expr::Lambda(l)] if l.params.is_empty()
                        && specificity::lambda_results(l).into_iter().all(free) => {}
                    [e] if free(e) => {}
                    _ => return false,
                }
            }
            // With a shared parameter, a nested call supplying a higher-rank
            // factory still needs joint inference. Resolving the input here
            // would reify its first bound instead of the fresh component.
            if input_kind != ArrayInput::Dependent && matches!(&method.result, Type::Array(t, _) if matches!(**t, Type::Array(..)))
                && matches!(args.as_slice(), [Expr::Call(..)])
            {
                return false;
            }
            if !matches!(method.result, Type::Array(..)) || ctx.has_nested_callback(call)
                && !matches!(args.as_slice(), [Expr::Lambda(l)] if l.params.is_empty())
            {
                return false;
            }
            break (args, method.params.len());
        }
        // A forwarding call can introduce another target for a branch.
        if input_kind == ArrayInput::Covariant { return false; }
        if method.raw_receiver || method.fixed_parameters || args.len() != method.params.len() { return false; }
        let mut solver = Solver::new(ctx.classes);
        let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
        if ivar(&sig.result).is_none() || !solver.vars.iter().all(|v| v.upper.iter().all(is_object)) {
            return false;
        }
        let mut input = None;
        for (param, arg) in sig.params.iter().zip(args) {
            if matches!(arg, Expr::Null) { continue; }
            if ivar(param).is_none() { return false; }
            if *param == sig.result && input.replace(arg).is_some() { return false; }
        }
        let Some(next) = input.and_then(sole_non_null_result) else { return false };
        call = next;
    };
    // With several elements their common type can itself depend on
    // the enclosing bounds. Only use a single scalar input here.
    if args.len() > 1 { return false; }
    if args.len() < arity { return true; }
    let [Expr::Call(receiver, name, inner, None, _)] = args.as_slice() else { return false };
    inner.iter().all(|a| matches!(a, Expr::Null))
        && invoked_methods(ctx, receiver.as_deref(), name, inner).is_some_and(|(_, methods)|
            matches!(methods.as_slice(), [m] if !matches!(m.result, Type::Array(..))))
}

// An unconstrained T -> T forwarding call adds no bound of its own.
// Recognize it for both the current argument and its later siblings.
fn shared_array_key<'e>(ctx: &Context<'_, '_>, mut arg: &'e Expr) -> Option<&'e Expr> {
    while let Expr::Call(_, _, args, None, _) = arg
        && matches!(args.as_slice(), [Expr::Call(..)])
        && identity_method(ctx, arg)
    {
        arg = &args[0];
    }
    dependent_array_input(ctx, arg)
}

// For join(T[], T[]), a sibling may fix the component to C & I.
// If a branch has a recursive input bounded by C, keep this intersection
// throughout the conditional so that all arms reify C[].
pub(in crate::compile) fn fixed_array_branch(
    ctx: &Context<'_, '_>, target: &Type, arg: &Expr,
) -> bool {
    let Type::Array(c, _) = target else { return false };
    let Type::Intersection(bounds) = c.as_ref() else { return false };
    let Some(class) = bounds.first() else { return false };
    matches!(arg, Expr::Conditional(..) | Expr::Switch(..))
        && class.declared_name().is_some_and(|n|
            ctx.classes.get(n).is_ok_and(|c| c.flags & INTERFACE == 0))
        && recursive_array_branches(ctx, arg, Some(class), true)
}

// Only propagate fully specified, one-dimensional reference components.
fn shared_array_component(c: &Type) -> bool {
    matches!(c, Type::Object(_) | Type::Parameterized(..) | Type::Member(..)) && !c.contains_variable(&|_| true)
}

// Only an unambiguous <T> T id(T) can pass the component through
// unchanged. An overload or a bound can impose a different erasure.
pub(in crate::compile) fn forwards_array_component(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, method: &calls::Candidate<'_>,
) -> bool {
    forwarding_signature(ctx, receiver, method, 1, false).is_some()
}

fn array_operand<'e>(ctx: &Context<'_, '_>, mut e: &'e Expr) -> &'e Expr {
    while let Expr::Call(_, _, args, None, _) = e
        && identity_method(ctx, e)
    {
        e = &args[0];
    }
    e
}

// In join(T, T) a standalone key supplies its own lower bound while
// a fresh sibling still needs the shared target. In join(T[], T[]) the
// array parameter can force both calls to use the same component.
fn fresh_array_branches(ctx: &Context<'_, '_>, args: [&Expr; 2], scalar: bool) -> bool {
    let mut recursive = false;
    let mut branch = false;
    args.into_iter().all(|arg| {
        let arm = array_operand(ctx, arg);
        if matches!(arm, Expr::Conditional(..) | Expr::Switch(..)) { branch = true; }
        specificity::all_results(arm, &mut |part| {
            let part = array_operand(ctx, part);
            if let Some(key) = dependent_array_input(ctx, part) {
                if matches!(key, Expr::Null) || scalar && !poly_argument(ctx, key) { return true; }
                let Some(input) = factory_variable(ctx, key, FactoryPosition::BoxedInput) else { return false };
                recursive |= input.vars[0].recursive_upper(0);
                true
            } else {
                matches!(part, Expr::Null) || bounded_array_type(ctx, part, ArrayBound::NullInput).is_some()
            }
        })
    }) && recursive && branch
}

pub(in crate::compile) struct SharedArrayTarget {
    pub(in crate::compile) ty: Type,
    pub(in crate::compile) positions: Vec<usize>,
    pub(in crate::compile) component: Option<crate::compile::ArrayTarget>,
}

// A pair of fresh array factories can use the same wildcard target
// after overload selection in both join(T, T) and join(T[], T[]).
pub(in crate::compile) fn shared_array_target(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, method: &calls::Candidate<'_>,
    args: &[Expr], target: Option<&Type>, overloaded: bool,
) -> Option<SharedArrayTarget> {
    if matches!(ctx.array_target, crate::compile::ArrayTarget::Component { .. })
        && !overloaded && args.len() == 1 && forwards_array_component(ctx, receiver, method)
        && let Some(t @ Type::Array(..)) = target
    {
        return Some(SharedArrayTarget { ty: t.clone(), positions: vec![0], component: Some(ctx.array_target) });
    }
    if args.len() < 2 { return None; }
    if method.flags & VARARGS != 0 || !method.generic() || method.fixed_parameters { return None; }
    let t = method.inference_target.as_ref().or(target)?;
    let [Type::Extends(bound)] = t.direct_arguments() else { return None };
    let Type::Array(c, _) = bound.as_ref() else { return None };
    if !shared_array_component(c) || is_object(c) { return None; }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    let [a] = sig.result.direct_arguments() else { return None };
    let (i, rank @ 0..=1) = array_variable(a)? else { return None };
    // In join(long, T, String[], T) the other parameters cannot constrain
    // T. Only replace the two matching targets, even if another argument
    // also produces an array.
    if sig.params.len() != args.len() || !sig.params.iter().all(|p| p == a || proper(p)) { return None; }
    let mut shared = sig.params.iter().enumerate().filter_map(|(k, p)| (p == a).then_some(k));
    let (Some(left), Some(right), None) = (shared.next(), shared.next(), shared.next()) else { return None };
    let (first, last) = (&args[left], &args[right]);
    let paired = !overloaded && c.reifiable() && fresh_array_branches(ctx, [first, last], rank == 0);
    if args.len() > 2 && !paired { return None; }
    let recursive = if paired {
        true
    } else {
        if !matches!(last, Expr::Conditional(..) | Expr::Switch(..)) { return None; }
        shared_array_inputs(ctx, first, last)?
    };
    // A recursive key fixes the runtime component. With a target such
    // as G<Integer> its own G<String> bound may conflict, so leave
    // those constraints in joint inference unless the type is reifiable.
    if recursive && !c.reifiable() { return None; }
    // Outside the paired case only an array formal fixes the component.
    // With plain T the solver may instead infer an intersection
    // requiring a cast of the first array.
    // An array overload can impose stricter bounds. Retargeting the
    // fallback T parameters would hide a conflict in that overload.
    if rank == 0 && !paired && (recursive || overloaded) { return None; }
    (solver.vars[i].upper.iter().all(is_object)
        && sig.result.declared_name() == t.declared_name())
        .then(|| SharedArrayTarget {
            ty: (**bound).clone(),
            positions: vec![left, right],
            component: recursive.then_some(crate::compile::ArrayTarget::Component { array_parameter: rank == 1 }),
        })
}

// A conditional key can be evaluated against the shared component
// when each result is independent or uses diamond with no arguments.
fn independent_array_key(ctx: &Context<'_, '_>, key: &Expr) -> bool {
    specificity::all_results(key, &mut |part|
        independent_key(ctx, part) || matches!(part, Expr::New(_, args, true, _) if args.values.is_empty()))
}

// Both arguments receive the target. A recursive key additionally
// fixes the runtime array component. Without it, the first key can
// still reify a narrower array, e.g. Integer[] under Number[].
fn shared_array_inputs(ctx: &Context<'_, '_>, first: &Expr, last: &Expr) -> Option<bool> {
    let mut recursive = false;
    if !specificity::all_results(last, &mut |part| {
        let Some(key) = dependent_array_input(ctx, part) else { return false };
        let Some(input) = factory_variable(ctx, key, FactoryPosition::BoxedInput) else { return false };
        recursive |= input.vars[0].recursive_upper(0);
        true
    }) {
        return None;
    }
    if let Some(key) = dependent_array_input(ctx, first) {
        if !poly_argument(ctx, key) { return Some(recursive); }
        if !recursive && independent_array_key(ctx, key) { return Some(false); }
        let input = factory_variable(ctx, key, FactoryPosition::BoxedInput)?;
        return Some(recursive || input.vars[0].recursive_upper(0));
    }
    (recursive && matches!(bounded_array_type(ctx, first, ArrayBound::NullInput), Some(Type::Array(c, _))
        if c.declared_name().is_some_and(|n| ctx.classes.get(n).is_ok_and(|s| s.flags & INTERFACE == 0))))
        .then_some(true)
}

fn recursive_array_branches(
    ctx: &Context<'_, '_>, arg: &Expr, class: Option<&Type>, later: bool,
) -> bool {
    // A scalar input contributes a lower bound. Leave it in joint
    // inference until the other array has supplied its constraints.
    let position = if later { FactoryPosition::ScalarKey } else { FactoryPosition::BoxedInput };
    let mut anchored = false;
    specificity::all_results(arg, &mut |part| dependent_array_input(ctx, part).is_some_and(|key| {
        if let Some(factory) = recursive_factory(ctx, key) {
            anchored |= class.is_none_or(|c| factory.vars[0].upper.contains(c));
            true
        } else {
            !poly_argument(ctx, key) || factory_variable(ctx, key, position).is_some()
        }
    })) && anchored
}

// In join(T, T), each branch of an array argument must leave a value
// compatible with the frame at the join. A branch inside the second
// factory also needs an accurate frame for the first argument.
// A call such as join(T, long, T) has the same constraint. Ignore
// unrelated arguments only if their formal types are already proper.
fn branch_array_bound(
    ctx: &Context<'_, '_>, params: &[Type], param: &Type,
    prefix: &[Type], args: &[Expr], component: &str,
) -> bool {
    let mut shared = params.iter().enumerate().filter(|(_, p)| *p == param);
    let (Some((a, _)), Some((b, _)), None) = (shared.next(), shared.next(), shared.next()) else {
        return false;
    };
    if !params.iter().all(|p| p == param || proper(p)) { return false; }
    let first = prefix.get(a);
    // The current parameter is one of the two matches. The later
    // argument is still in the untyped suffix, possibly at index 0.
    let arg = &args[0];
    let last = &args[b - prefix.len()];
    // For T[] formals the earlier argument has already fixed a
    // component. Preserve that class across a later branch, but let
    // an interface bound participate in joint inference.
    if matches!(param, Type::Array(..)) {
        return matches!(first, Some(Type::Array(c, _)) if c.erased().declared_name()
            .is_some_and(|ty| ty == component || ctx.classes.is_subtype(ty, component).unwrap_or(false)))
            && args[1..].iter().any(Expr::branches)
            && ctx.classes.get(component).is_ok_and(|class| class.flags & INTERFACE == 0)
            && dependent_array_input(ctx, arg).and_then(|key| recursive_factory(ctx, key)).is_some();
    }
    if ![arg, last].iter().any(|e| matches!(e, Expr::Conditional(..) | Expr::Switch(..))) {
        let fresh = match first {
            None => dependent_array_input(ctx, arg).and_then(|key| recursive_factory(ctx, key)).is_some(),
            Some(Type::Array(element, _)) => matches!(element.as_ref(), Type::Intersection(..)) && element.variable_first(),
            _ => false,
        };
        if fresh && shared_array_key(ctx, last).is_some_and(Expr::branches) { return true; }
        // An independent argument can branch while one or both arrays
        // are on the stack. A null input supplies no lower bound.
        if !args[1..].iter().any(Expr::branches) { return false; }
        if let Some(earlier) = first {
            return matches!(earlier, Type::Array(c, _) if c.erased().declared_name() == Some(component))
                && dependent_array_input(ctx, arg).and_then(|key| recursive_factory(ctx, key)).is_some();
        }
        if fresh { return bounded_array_type(ctx, last, ArrayBound::NullInput).is_some(); }
        return dependent_array_input(ctx, last).and_then(|key| recursive_factory(ctx, key)).is_some()
            && bounded_array_type(ctx, arg, ArrayBound::NullInput).is_some();
    }
    // A concrete sibling can fix the erasure of an intersection before
    // its interface bound. Keep those constraints in the joint solve.
    let class_bound = ctx.classes.get(component).is_ok_and(|class| class.flags & INTERFACE == 0);
    if first.is_none() && !class_bound
        && matches!(last, Expr::Conditional(..) | Expr::Switch(..))
        && dependent_array_input(ctx, arg).is_some_and(|key|
            matches!(key, Expr::Null) || factory_variable(ctx, key, FactoryPosition::BoxedInput).is_some())
        && recursive_array_branches(ctx, last, None, true)
    {
        return true;
    }
    let compatible = match first {
        None => specificity::all_results(last, &mut |part| {
            if class_bound && shared_array_key(ctx, part).is_some_and(Expr::branches) {
                return true;
            }
            if let Some(key) = dependent_array_input(ctx, part) {
                return class_bound && (!poly_argument(ctx, key) || recursive_factory(ctx, key).is_some());
            }
            let Expr::Call(base, name, inputs, None, _) = part else { return false };
            matches!(inputs.as_slice(), [Expr::Null])
                && invoked_methods(ctx, base.as_deref(), name, inputs).is_some_and(|(_, methods)|
                    matches!(methods.as_slice(), [m] if m.flags & VARARGS != 0 && matches!(m.result, Type::Array(..))))
        }),
        Some(Type::Array(a, _)) if class_bound || a.variable_first()
            || a.declared_name() == Some(component) => true,
        Some(Type::Array(a, _)) => {
            let erased = a.erased();
            if is_object(&erased) || !erased.declared_name().is_some_and(|n|
                ctx.classes.get(n).is_ok_and(|s| s.flags & (FINAL | INTERFACE) == 0))
            {
                return false;
            }
            // With extra arguments, a provisional class can come from
            // just one arm. Keep the interface constraint in joint
            // inference to avoid a premature cast of the earlier array.
            params.len() == 2
        }
        _ => false,
    };
    compatible && recursive_array_branches(ctx, arg, None, first.is_some())
}

// In f(T, int, T) the int is independent of both array arguments.
fn shared_array_arguments(
    ctx: &Context<'_, '_>, params: &[Type], param: &Type, index: usize, args: &[Expr],
) -> bool {
    matches!(args[0], Expr::Call(..))
        && params.iter().filter(|p| *p == param).nth(1).is_some()
        && params.iter().all(|p| p == param || proper(p))
        && params[index + 1..].iter().zip(&args[1..]).all(|(p, arg)| {
            p != param || standalone_sibling(arg)
                || shared_array_key(ctx, arg).is_some_and(|key| independent_key(ctx, key))
        })
}

// In f(V v, K k) and f(V v, K... rest) with V extends K, the sibling
// supplies a lower bound for K. Other parameters such as List<K> can
// fix K by equality unless the corresponding argument is null.
pub(in crate::compile) fn independent_array_parameter(
    ctx: &Context<'_, '_>, receiver: Option<&Type>, method: &calls::Candidate<'_>, args: &[Expr],
) -> bool {
    if args.len() != method.params.len() { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, receiver, method) else { return false };
    solver.independent_array_parent(&sig.params, &sig.result, args, method.flags & VARARGS != 0)
}

impl Solver<'_, '_, '_> {
    fn independent_array_parent(&self, params: &[Type], result: &Type, args: &[Expr], varargs: bool) -> bool {
        let [f, rest @ ..] = params else { return false };
        if rest.is_empty() || args.len() != params.len() { return false; }
        let Some(child) = ivar(f) else { return false };
        let Some(parent) = self.declared_parent(child) else { return false };
        let sibling = if varargs {
            matches!(rest.last(), Some(Type::Array(t, _)) if ivar(t) == Some(parent))
                && args[1..args.len() - 1].iter().all(|arg| matches!(arg, Expr::Null))
        } else {
            rest.iter().any(|p| ivar(p) == Some(parent))
                && rest.iter().zip(&args[1..]).all(|(p, a)| ivar(p) == Some(parent) || ivar(p) == Some(child) || matches!(a, Expr::Null))
        };
        sibling && self.vars[parent].upper.iter().all(is_object)
            && ivar(result).is_some_and(|i| i == parent || i == child)
            && self.vars[child].declared_upper_count == 1
    }
}

pub(super) fn argument_target_uncached(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
    force_expanded: Option<bool>,
    misfit: bool,
    mode: &memo::FreshNodes,
) -> Option<Type> {
    let fresh = Cell::new(false);
    let attempt = || {
        fresh_argument_target(ctx, method, receiver, prefix, args, target, force_expanded, misfit, mode, &fresh)
    };
    attempt().or_else(|| {
        // javac rolls a failed dependency graph node back and instantiates it with fresh variables.
        let recursive = || {
            let mut solver = Solver::new(ctx.classes);
            solver.method_type(method.owner, receiver, method).is_some()
                && solver.vars.iter().enumerate().any(|(i, v)| v.recursive_upper(i))
        };
        let retry = !fresh.get() && matches!(args.first(), Some(Expr::Lambda(lambda)) if {
            let results = specificity::lambda_results(lambda);
            !ambiguous_callback(ctx, &args[0])
            // A fresh variable is above no type of a standalone result.
            && (results.iter().any(|e| ctx.has_nested_callback(e))
                || results.iter().all(|e| specificity::all_results(e, &mut |part| {
                    matches!(part, Expr::Null) || poly_argument(ctx, part)
                })) && recursive())
        });
        fresh.set(true);
        retry.then(attempt)?
    })
}

/// An ambiguous result is an error for every target.
pub(super) fn ambiguous_callback(ctx: &Context<'_, '_>, arg: &Expr) -> bool {
    matches!(arg, Expr::Lambda(lambda) if !specificity::lambda_results(lambda).iter()
        .all(|e| specificity::all_results(e, &mut |part| !has_ambiguous_call(ctx, part))))
}

fn has_ambiguous_call(ctx: &Context<'_, '_>, expr: &Expr) -> bool {
    let Expr::Call(receiver, name, args, None, _) = expr else { return false };
    args.iter().any(|arg| has_ambiguous_call(ctx, arg))
        || invoked_methods(ctx, receiver.as_deref(), name, args).is_some_and(|(receiver, methods)| {
            methods.len() > 1
                && matches!(ctx.applicable_overload(receiver.as_ref(), &methods, args), Ok(Some((_, _, Some(_)))))
        })
}

fn fresh_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
    force_expanded: Option<bool>,
    misfit: bool,
    mode: &memo::FreshNodes,
    fresh: &Cell<bool>,
) -> Option<Type> {
    let arg = args.first()?;
    let diamond = arg.uses_diamond();
    let branch_lambda = has_branch_lambda(arg);
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    // A diamond target is checked against the remaining arguments below. Resolve
    // their wildcard return types using the invocation solver's capture rules.
    solver.infer_captures = diamond;
    let MethodType {
        params,
        result: result_type,
        ..
    } = solver.method_type(method.owner, receiver, method)?;
    let hidden = types::hidden_parameters(method.owner, method);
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
                // A trailing lambda cannot target the array. Use its element
                // type for earlier arguments too, unless a nested invocation
                // still needs the surrounding target to infer its result.
                || args.last().is_some_and(|last| matches!(last, Expr::Lambda(_))
                    && !lambda_returns(last, has_implicit_call_result))
        });
    let component = match params.last() {
        Some(Type::Array(c, _)) if expanded => Some((**c).clone()),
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
    // In T[] relay(T[]), a parameterized component can be lost when
    // an empty varargs array is first inferred as Object[]. Pass the
    // target through before computing the frame at a later branch.
    if total == 1 && !varargs && !method.competing_overload && f == result_type
        && solver.vars.len() == 1 && matches!(array_variable(&f), Some((0, 1)))
        && solver.vars[0].upper.iter().all(is_object)
        && let Some(goal @ Type::Array(c, _)) = method.inference_target.as_ref().or(target)
        && matches!(c.as_ref(), Type::Parameterized(..))
        && !c.contains_variable(&|_| true)
        && dependent_array_input(ctx, arg).is_some_and(|key| independent_array_key(ctx, key))
    {
        return Some(goal.clone());
    }
    // In f(A, A...), target the recursive scalar call at the component
    // when its sibling is fresh or supplies one array-valued element.
    if total == 2 && varargs && solver.vars.len() == 1
        && let [p, a] = params.as_slice()
        && *a == result_type && matches!(a, Type::Array(t, _) if t.as_ref() == p)
        && ivar(p) == Some(0) && solver.vars[0].declared_upper_count == 1
        && let Some(goal @ Type::Array(t, _)) = method.inference_target.as_ref().or(target)
        && !is_object(t) && solver.vars[0].upper.first() == Some(t)
        && let Some(name) = t.declared_name()
        && match (prefix, args) {
            ([Type::Variable(n, _)], [_]) => n.starts_with(crate::syntax::FRESH_VARIABLE),
            ([], [_, tail]) => array_as_element(&solver, tail, goal, t),
            _ => false,
        }
        && let Some(input) = factory_variable(ctx, arg, FactoryPosition::BoxedInput)
        && input.vars[0].recursive_upper(0)
        && !input.vars[0].upper.iter().any(|u| solver.assignable(&u.erased(), t))
        && let Ok(class) = ctx.classes.get(name)
        && (types::members_closure(ctx.classes, class).iter().all(|c| c.signature.is_none())
            || class.flags & INTERFACE != 0 && index == 1
                && independent_interface_bound(&solver, &input, &prefix[0], t))
    {
        return Some((**t).clone());
    }
    // An outer assignment fixes the component of A[][] even when the
    // supplier body is another poly call. Parameterized leaves
    // still need joint inference for their argument constraints.
    if ctx.array_target == crate::compile::ArrayTarget::Assignment
        && expanded && total == 1 && solver.vars.len() == 1
        && params.last() == Some(&result_type)
        && matches!(&result_type, Type::Array(t, _) if ivar(t) == Some(0))
        && let Some(Type::Array(component, _)) = target.or(method.inference_target.as_ref())
        && matches!(component.as_ref(), Type::Array(..)) && proper(component)
        && array_leaf(component).direct_arguments().is_empty()
        && solver.vars[0].upper.iter().all(is_object)
        && matches!(arg, Expr::Lambda(l) if l.params.is_empty())
        && ctx.functional_signature(&f).is_ok_and(|(_, _, r)| ivar(&r) == Some(0))
    {
        return Some(substitute(&f, &[Some((**component).clone())]));
    }
    // For Optional.of(make(() -> array(number()))), propagate the
    // assigned matrix type through the wrapper before typing the supplier.
    if !varargs && let Expr::Call(_, _, inner, None, _) = arg
        && let [Expr::Lambda(l)] = inner.as_slice()
        && l.params.is_empty()
        && ivar(&f).is_some()
        && let Some(t) = target.or(method.inference_target.as_ref())
        && t.declared_name() == result_type.declared_name()
        && let Some((_, a)) = result_type.direct_arguments().iter().zip(t.direct_arguments()).find(|(p, _)| **p == f)
        && matches!(a, Type::Array(c, _) if matches!(**c, Type::Array(..)))
        && array_leaf(a).direct_arguments().is_empty() && !a.contains_variable(&|_| true)
        && unbounded_array_supplier(ctx, arg)
        && specificity::lambda_results(l).iter().all(|e| specificity::all_results(e, &mut |r|
            supplier_array_factory(ctx, r)))
    {
        return Some(a.clone());
    }
    // For <A, B extends A> Box<A,B>, Box<Number[], ? super Integer[]>
    // bounds B from above by Number[]. Integer[] only supplies a lower bound.
    if matches!(arg, Expr::Call(..)) && let Some(v) = ivar(&f)
        && let Some(t) = method.inference_target.as_ref().or(target)
        && let [x, y] = t.direct_arguments()
        && let [a, b] = result_type.direct_arguments()
        && t.declared_name() == result_type.declared_name()
        && solver.vars[v].upper.len() == 1
        && let Some(parent) = solver.vars[v].upper.iter().next()
        && ivar(parent).is_some()
        && let Some(bound) = (match (x, y) {
            (Type::Super(_), bound @ Type::Array(..)) if *a == f && b == parent => Some(bound),
            (bound @ Type::Array(..), Type::Super(_)) if *b == f && a == parent => Some(bound),
            _ => None,
        })
        && params.iter().all(|p| p == parent || *p == f)
        && independent_array_call(ctx, arg, ArrayInput::Covariant)
    {
        return Some(bound.clone());
    }
    // An empty varargs array from a recursive factory can acquire a
    // fresh component. Apply the wildcard bound before a branch in the
    // next argument needs the array in its stack map. Waiting for the
    // common type can leave Object[] on the stack where C[] is required.
    if !varargs && total >= 2
        && let Some((i, rank @ 0..=1)) = array_variable(&f)
        && solver.vars[i].upper.iter().all(is_object)
        && result_type.direct_arguments() == std::slice::from_ref(&f)
        && let Some(t) = method.inference_target.as_ref().or(target)
        && t.declared_name() == result_type.declared_name()
        && let [Type::Extends(bound)] = t.direct_arguments()
        && let Type::Array(c, _) = bound.as_ref()
        && let Type::Object(name) = c.as_ref()
        && !is_object(c)
    {
        if (rank == 0 || total > 2) && branch_array_bound(ctx, &params, &f, prefix, args, name) {
            return Some((**bound).clone());
        }
        if rank == 1 && total == 2 && param_for(0) == param_for(1)
            && let [ty] = prefix && ty.erased() == **bound
            && fixed_array_branch(ctx, ty, arg)
        {
            return Some(ty.clone());
        }
    }
    // A sibling may supply a narrower array than the upper bound
    // of List<? extends Number[]>. Attribute the factory against the
    // bound only when no other parameter can constrain T by equality.
    if total > 1 && matches!(arg, Expr::Call(..)) && ivar(&f).is_some()
        && let Some(t) = method.inference_target.as_ref().or(target)
        && let Some(bound) = result_type.direct_arguments().iter().zip(t.direct_arguments())
            .find_map(|(p, a)| match a {
                Type::Extends(u) if *p == f && matches!(**u, Type::Array(..)) => Some(u),
                _ => None,
            })
        && !is_object(array_leaf(bound))
        && t.declared_name() == result_type.declared_name()
        && result_type.direct_arguments().iter().all(|p| ivar(p).is_some())
        && result_type.direct_arguments().iter().filter(|p| **p == f).count() == 1
        && solver.vars.iter().all(|v| v.upper.iter().all(is_object))
        && params[..params.len() - usize::from(expanded)].iter().all(|p| ivar(p).is_some())
        && (!expanded || component.as_ref() == Some(&f))
        // Every sibling sharing T must have its own array type. A
        // second poly call can still change the common component.
        && {
            let mut shared = false;
            (0..total).all(|j| {
                if j == index || param_for(j).as_ref() != Some(&f) {
                    return true;
                }
                shared = true;
                if j < index {
                    let ty = &prefix[j];
                    matches!(ty, Type::Array(..)) && !ty.contains_variable(&|_| true)
                        && types::assignable(ctx.classes, &ty.erased(), bound).unwrap_or(false)
                } else {
                    matches!(args[j - index], Expr::NewArray(..) | Expr::Name(..) | Expr::ReferenceCast(..))
                        || !varargs && total == 2 && array_leaf(bound).direct_arguments().is_empty()
                            && bounded_array_type(ctx, &args[j - index], ArrayBound::Sibling).is_some()
                }
            }) && shared
        }
        && (independent_array_call(ctx, arg, ArrayInput::Covariant)
            // In <K, V extends K> V[] values(K, V...), an empty tail
            // leaves the component constrained by K and the wildcard.
            // A conditional key can still depend on the enclosing target.
            || matches!(bound.as_ref(), Type::Array(c, _) if !matches!(**c, Type::Array(..)) && c.reifiable())
                && dependent_array_input(ctx, arg).is_some_and(|input|
                    !matches!(input, Expr::Conditional(..) | Expr::Switch(_)) && independent_key(ctx, input)))
    {
        return Some((**bound).clone());
    }
    // A concrete array sibling contributes a lower bound. Neither it
    // nor a wildcard accepting Object[] fixes the other component.
    let array_pair = || total == 2 && param_for(0) == param_for(1)
        && matches!((prefix, args), ([], [_, Expr::NewArray(..)]) | ([Type::Array(..)], [_]))
        && result_type.direct_arguments() == std::slice::from_ref(&f);
    let accepts_arrays = |t: &Type| t.declared_name() == result_type.declared_name()
        && match t.direct_arguments() {
            [Type::Wildcard] => true,
            [Type::Extends(b)] => matches!(b.as_ref(), Type::Array(c, _) if is_object(c)),
            _ => false,
        };
    let outer_target = method.inference_target.as_ref().or(target);
    // A one-dimensional array with a concrete component supplies no
    // additional array rank for the other factory's recursive input.
    if ivar(&f).is_some() && array_pair() && outer_target.is_none_or(accepts_arrays)
        && prefix.iter().all(|t| !t.contains_variable(&|_| true))
    {
        let kind = match (prefix, args) {
            ([], [_, Expr::NewArray(Type::Array(c, _), ..)]) | ([Type::Array(c, _)], [_])
                if matches!(c.as_ref(), Type::Object(_)) => ArrayBound::Concrete(c),
            _ => ArrayBound::Own,
        };
        if let Some(array) = bounded_array_type(ctx, arg, kind) {
            return Some(array);
        }
    }
    // For f(T, T) or f(T...), each argument supplies a lower bound.
    // Extra fixed parameters like int in f(T, int, T) leave T free,
    // as does a target Box<?> or Box<? extends Object[]> for Box<T>.
    // A sibling Runnable[] must not become the component target of an
    // independent Integer[] factory before the two bounds are joined.
    // A formal such as List<? extends T> also adds only a lower
    // bound, whereas List<T> can constrain T by equality.
    if total > 1 && total >= params.len() - usize::from(expanded)
        && let Some(v) = ivar(&f)
        && let independent = (!varargs && shared_array_arguments(ctx, &params, &f, index, args))
        && (method.inference_target.as_ref().or(target).is_none_or(is_object) || proper(&result_type)
            || (array_pair() || independent && result_type.direct_arguments() == std::slice::from_ref(&f))
                && outer_target.is_some_and(accepts_arrays)
                && shared_array_key(ctx, arg).is_some_and(|input|
                    index == 0 || independent_key(ctx, input))
            // Box<?, A> leaves the first variable free. A lower-bounded
            // wildcard adds a lower bound just like a sibling argument.
            || expanded && method.inference_target.as_ref().or(target).is_some_and(|t| {
                let vars = result_type.direct_arguments();
                vars.contains(&f) && vars.len() == t.direct_arguments().len()
                    && result_type.erased() == t.erased()
                    && vars.iter().zip(t.direct_arguments()).all(|(p, a)| {
                        ivar(p).is_some() && (*p != f || matches!(a, Type::Wildcard | Type::Super(_))
                            || matches!(a, Type::Extends(bound) if is_object(bound)))
                    })
            }))
        && solver.vars[v].upper.iter().all(|bound| is_object(bound) || expanded
            && ivar(bound).is_some_and(|parent| solver.vars[parent].upper.iter().all(is_object))
            && method.inference_target.as_ref().or(target).is_none_or(|t| {
                is_object(t) || result_type.erased() == t.erased()
                    && result_type.direct_arguments().iter().zip(t.direct_arguments())
                        .all(|(var, a)| var != bound || *a == Type::Wildcard)
            }))
        && (independent || params[..params.len() - usize::from(expanded)].iter().enumerate().all(|(j, p)| {
            *p == f || expanded && ivar(p).is_some_and(|i| solver.vars[i].upper.iter().all(is_object))
                || matches!(p, Type::Parameterized(_, xs)
                if matches!(xs.as_slice(), [Type::Extends(t)] if **t == f))
                // An implicit callback parameter can still depend on T.
                && (j < index || specificity::all_results(&args[j - index], &mut |a| {
                    !poly(a) || matches!(a, Expr::Lambda(l) if l.params.is_empty())
                }))
        }))
        && (!expanded || component.as_ref() == Some(&f))
        // Null siblings alone cannot constrain the array. Avoid walking
        // each suffix of a forwarding chain such as pick(pick(x, null),
        // null). A supplier can still introduce its own fresh bound.
        && (prefix.iter().enumerate().any(|(j, t)| matches!(t, Type::Array(..))
                || matches!(params.get(j), Some(Type::Parameterized(..))) && !matches!(t, Type::Null))
            || args[1..].iter().any(|a| !matches!(a, Expr::Null))
            || matches!(sole_non_null_result(arg), Some(Expr::Call(_, _, inputs, _, _))
                if matches!(inputs.as_slice(), [Expr::Lambda(..)])))
        && independent_array_call(ctx, arg, ArrayInput::Shared)
        // With a dependent bound the callback and its target still
        // need joint inference. Walk the call only after the cheap checks.
        && (solver.vars[v].upper.iter().all(is_object) || !ctx.has_nested_callback(arg))
        && let Some(t @ Type::Array(..)) = ctx.receiver_type(arg)
        && !t.contains_variable(&|_| true)
    {
        return Some(t);
    }
    // For Box<A[], B[]> with B extends A, both wildcard bounds
    // constrain the second component. Retain the joint inference
    // result when available, including a fresh component.
    let array_bounds = if ctx.generic_overload && index == 1 && !varargs && total == 2 && !matches!(prefix[0], Type::Null)
        && let [Type::Array(a, _), Type::Array(b, _)] = params.as_slice()
        && let (Some(parent), Some(child)) = (ivar(a), ivar(b))
        && solver.declared_parent(child) == Some(parent)
        && solver.vars[parent].upper.iter().all(is_object)
        && result_type.direct_arguments() == params.as_slice()
        && let Some(t) = outer_target
        && t.declared_name() == result_type.declared_name()
        && let [outer, Type::Extends(bound)] = t.direct_arguments()
        && let Type::Array(c, _) = bound.as_ref()
        && dependent_array_input(ctx, arg).is_some_and(|e| !poly_argument(ctx, e))
    {
        // A higher-rank target cannot supply the component type of
        // a standalone argument of lower rank.
        if matches!(c.as_ref(), Type::Array(..)) {
            let lower_rank = |mut arg: &Type| {
                let mut target = bound.as_ref();
                while let Type::Array(t, _) = target {
                    let Type::Array(a, _) = arg else { return true };
                    arg = a;
                    target = t;
                }
                false
            };
            if let Some(array) = ctx.receiver_type(arg)
                && lower_rank(&array) && !solver.assignable(bound, &array)
                && !array.contains_variable(&|_| true)
            {
                return Some(array);
            }
            None
        } else {
            Some((outer, bound))
        }
    } else {
        None
    };
    // Box<Object[], ? super R[]> contributes R[] as a lower bound.
    // It cannot constrain the component of an independent array to R.
    if !ctx.generic_overload && !varargs && index == 1 && total == 2
        && let Some(child) = ivar(&f)
        && let Some(parent) = solver.declared_parent(child)
        && ivar(&params[0]) == Some(parent)
        && result_type.direct_arguments() == params.as_slice()
        && let Some(t) = outer_target
        && t.declared_name() == result_type.declared_name()
        && matches!(t.direct_arguments(), [Type::Array(c, _), Type::Super(r)]
            if is_object(c) && matches!(r.as_ref(), Type::Array(..)))
        && dependent_array_input(ctx, arg).is_some_and(|input|
            !matches!(input, Expr::Null) && !poly_argument(ctx, input))
        && let Some(array @ Type::Array(..)) = ctx.receiver_type(arg)
        && !array.contains_variable(&|_| true)
    {
        return Some(array);
    }
    // A fixed-arity sibling adds a lower bound to the parent. A
    // more specific leaf type can still constrain the child directly.
    // For Object arrays the assignability check below enforces the rank.
    // Let an independent array-producing call retain its own component
    // type. Callbacks with input parameters still need joint inference.
    if index == 0 && !expanded
        && (varargs || !matches!(method.inference_target.as_ref().or(target), Some(Type::Array(c, _)) if !is_object(array_leaf(c))))
        && solver.independent_array_parent(&params, &result_type, args, varargs)
        && independent_array_call(ctx, arg, ArrayInput::Dependent)
        && let Some(t @ Type::Array(..)) = ctx.receiver_type(arg)
        && !t.contains_variable(&|_| true)
        && method.inference_target.as_ref().or(target).is_none_or(|target| solver.assignable(&t, target))
    {
        return Some(t);
    }
    if index == 0 && varargs && expanded && solver.vars.len() == 1
        && solver.vars[0].upper.iter().all(is_object)
        && contravariant_array(&params, &result_type)
        && let Some(Type::Array(component, _)) = method.inference_target.as_ref().or(target)
        && boxed_factory(ctx, arg)
        && args.iter().skip(1).all(|a| matches!(a, Expr::Null))
    {
        return Some(substitute(&f, &[Some((**component).clone())]));
    }
    let top_level = ctx.top_level_call();
    let identity = total == 1 && !varargs && ivar(&f) == Some(0) && f == result_type
        && solver.vars.len() == 1 && solver.vars[0].upper.iter().all(is_object);
    if let Some(t @ Type::Array(..)) = target.or(method.inference_target.as_ref())
        && !varargs && f == result_type && params.len() == total
        && let Some(result) = ivar(&f)
        && solver.vars.iter().all(|v| v.upper.iter().all(is_object))
        && params.iter().enumerate().all(|(i, p)| i == index || !p.contains_variable(&|ty| ivar(ty) == Some(result)))
        && let Some(array) = boxed_array_target(ctx, arg, t)
    {
        return Some(array);
    }
    // Preserve the invocation target through id(chain(...)) when
    // the callback returns another overloaded identity of a factory.
    if identity && let Some(site) = ctx.factory_callback_site
        && let Expr::Call(_, _, inner, None, Some(call)) = arg
        && call.arguments == site
        && let Some(t) = target.or(method.inference_target.as_ref())
        && proper(t) && t.reference() && !is_object(t)
        && matches!(inner.as_slice(), [first, .., last] if dependent_callback(ctx, last, first))
        && chain_argument(ctx, arg, ChainSite::ArrayTarget)
    {
        return Some(t.clone());
    }
    // In a direct assignment to id(make()), the identity can pass the
    // target through before the factory's Y extends X fixes X. A further
    // enclosing call must still incorporate its own argument bounds.
    if top_level && identity
        && let Some(t) = target.or(method.inference_target.as_ref())
        && proper(t) && t.reference() && !is_object(t)
        && let Some(factory) = factory_variable(ctx, arg, FactoryPosition::Element)
        && factory.vars.len() == 2 && factory.vars[0].recursive_upper(0)
        // A subtype such as List<?> also constrains Collection<X>
        // through its inherited type arguments. Keep those constraints.
        && let Some(name) = t.declared_name()
        && factory.vars[0].upper.iter().all(|bound| bound.declared_name().is_some_and(|parent| {
            name == parent || !ctx.classes.is_subtype(name, parent).unwrap_or(true)
        }))
    {
        return Some(t.clone());
    }
    if method.name == "<init>" && proper(&f) && matches!(f, Type::Parameterized(..)) {
        return Some(f);
    }
    // Preserve fresh variables in standalone calls and where the invocation
    // result determines a callback input (e.g. groupingBy). For a nested
    // callback whose output constrains the invocation, prematurely resolving
    // a recursive bound to Object can make an invalid overload applicable.
    // A nullary lambda has no input to constrain. A concrete, non-generic
    // target can still constrain its result through a nested invocation.
    let nullary = matches!(arg, Expr::Lambda(l) if l.params.is_empty());
    let unconstrained = target.is_none() && method.inference_target.is_none();
    let direct_results = |allow_calls: bool| matches!(arg, Expr::Lambda(l)
        if specificity::lambda_results(l).iter().all(|e| {
            specificity::all_results(e, &mut |expr| match expr {
                Expr::Call(_, _, args, None, _) if allow_calls =>
                    !args.iter().any(|a| poly_argument(ctx, a)),
                Expr::Null => true,
                _ => false,
            })
        }));
    // A callback with independent inputs can return a fresh recursive
    // type directly. Preserve that type for a concrete target. An earlier
    // argument linked to the result, or another poly call inside the body,
    // needs joint inference with the enclosing call.
    let independent_callback = || implicit_lambda(arg) && !prefix.is_empty()
        && target.is_some() && args.len() == 1
        && solver.vars.iter().all(|v| v.upper.iter().all(proper))
        && !params.iter().take(index).any(|p| {
            let mut linked = false;
            visit(p, &mut |i| visit(&result_type, &mut |r| linked |= r == i));
            linked
        })
        // A callback with no non-null result adds no lower bound. Keep recursive
        // inputs fresh even in a top-level probe, or its standalone
        // Object result can discard a valid overload.
        && (direct_results(!top_level || ctx.pool.emitting)
            // The independent output may also be a standalone value. Resolve each
            // arm of a conditional or switch without forwarding the input variable.
            || matches!(prefix, [Type::Variable(n, b)]
                if n.starts_with(crate::syntax::FRESH_VARIABLE)
                    && matches!(&**b, Type::Parameterized(..) | Type::Intersection(..)))
                && matches!(arg, Expr::Lambda(l) if specificity::lambda_results(l).iter().all(|e|
                    specificity::all_results(e, &mut |r| !poly_argument(ctx, r)
                        && !matches!(r, Expr::Name(n, _) if l.params.contains(n))))));
    // An array supplier can also carry constraints through the
    // component's generic supertypes. For example, IS extends I<String>
    // restricts a factory returning X[] with X extends I<? super X>.
    let independent_component = |component: &Type, rank: usize| {
        let Some(component_name) = component.declared_name() else { return false };
        let Expr::Lambda(l) = arg else { return false };
        specificity::lambda_results(l).iter().all(|expr| specificity::all_results(expr, &mut |part| {
            if matches!(part, Expr::Null) { return true; }
            let Expr::Call(receiver, name, args, None, _) = part else { return false };
            if !args.is_empty() { return false; }
            let Some((site, methods)) = invoked_methods(ctx, receiver.as_deref(), name, args) else { return false };
            let [factory] = methods.as_slice() else { return false };
            let mut input = Solver::new(ctx.classes);
            let Some(sig) = input.method_type(factory.owner, site.as_ref(), factory) else { return false };
            input.vars.len() == 1 && array_variable(&sig.result) == Some((0, rank))
                && input.vars[0].upper.iter().all(|u| !matches!(u, Type::Parameterized(..))
                    || u.declared_name().is_some_and(|parent| {
                        if component_name == parent {
                            return input.vars[0].upper.len() == 1
                                && component.direct_arguments().iter().all(|t| matches!(t, Type::Wildcard));
                        }
                        !ctx.classes.is_subtype(component_name, parent).unwrap_or(true)
                    }))
        }))
    };
    // In <A extends Bound> A[] make(Supplier<A>, A...), a target
    // Bound[] adds nothing to a direct supplier result. A nested poly
    // result or another variable still requires joint inference.
    let direct_supplier_bound = |component: &Type| {
        expanded && total == 1 && params.last() == Some(&result_type)
            && matches!(&result_type, Type::Array(t, _) if ivar(t) == Some(0))
            && solver.vars.len() == 1 && solver.vars[0].upper.len() == 1
            && solver.vars[0].upper.contains(component) && direct_results(true)
            && ctx.functional_signature(&f).is_ok_and(|(_, inputs, result)|
                inputs.is_empty() && matches!(array_variable(&result), Some((0, rank))
                    if rank == 0 || independent_component(component, rank)))
    };
    // A nullary or explicitly typed lambda with fixed descriptor inputs cannot
    // constrain the array through its parameters. Keep its result fresh
    // in a nested call until an enclosing argument supplies a target.
    // A contravariant output also needs the original lower bound to
    // determine the rank of the varargs array.
    let fresh_array_callback = expanded && total == 1
        && matches!(arg, Expr::Lambda(l) if l.params.is_empty() || !l.explicit_types.is_empty())
        && matches!(array_variable(&result_type), Some((0, 1..)))
        && solver.vars.len() == 1
        && (!top_level && unconstrained && solver.vars[0].upper.iter().all(is_object) && direct_results(true)
            || f.direct_arguments().iter().any(|a| matches!(a, Type::Super(t) if matches!(array_variable(t), Some((0, _))))))
        && ctx.functional_signature(&f).is_ok_and(|(_, inputs, result)|
            inputs.iter().all(proper) && matches!(array_variable(&result), Some((0, _))));
    // A fixed array parameter determines the supplier's target. For an
    // inferred parameter, siblings may still constrain the component.
    let standalone = fresh_array_callback || nullary && (top_level || unconstrained || matches!(target, Some(Type::Object(_)))
        || matches!((&result_type, target), (Type::Array(..), Some(Type::Array(t, _)))
            if ctx.array_target == crate::compile::ArrayTarget::Fixed
                || ctx.array_target == crate::compile::ArrayTarget::Assignment
                    && solver.vars.len() == 1 && solver.vars[0].upper.iter().all(is_object) && direct_results(true)
                    && ctx.functional_signature(&f).is_ok_and(|(_, _, r)| ivar(&r) == Some(0))
                || matches!(ctx.array_target, crate::compile::ArrayTarget::Inferred | crate::compile::ArrayTarget::Assignment)
                    && (is_object(array_leaf(t)) || direct_supplier_bound(t))))
        // A fresh sibling sharing the result variable constrains direct
        // lambda results too. Nested poly arguments still need joint inference.
        || implicit_lambda(arg) && target.is_some()
            && (target.is_some_and(is_object) && top_level && ctx.pool.emitting
                || prefix.iter().enumerate().any(|(i, ty)| {
                    matches!(ty, Type::Variable(n, _) if n.starts_with(crate::syntax::FRESH_VARIABLE))
                        && (target.is_some_and(is_object)
                            || params.get(i) == Some(&result_type) && direct_results(true))
                }))
        || independent_callback()
        // A callback that returns only null says nothing about the variables.
        || target.is_some() && args.len() == 1 && matches!(arg, Expr::Lambda(l) if specificity::lambda_results(l).iter()
            .all(|e| specificity::all_results(e, &mut |part| matches!(part, Expr::Null))))
        // A mapper on a known element type can lift a fresh recursive
        // variable into its container result. A standalone receiver
        // must keep that bound during overload probes as in emission.
        || top_level && unconstrained && (ctx.pool.emitting
            || total == 1 && !varargs && implicit_lambda(arg)
                && solver.vars.len() == 1 && solver.vars[0].upper.iter().all(is_object)
                && matches!(result_type.direct_arguments(), [r] if ivar(r) == Some(0))
                && ctx.functional_signature(&f).is_ok_and(|(_, inputs, output)|
                    inputs.iter().all(proper) && ivar(&output) == Some(0)));
    let original_vars = solver.vars.len();
    let input_from_result = || ctx.functional_signature(&f).is_ok_and(|(_, inputs, _)| {
        inputs.iter().any(|p| {
            let mut linked = false;
            visit(p, &mut |i| visit(&result_type, &mut |r| linked |= r == i));
            linked
        })
    });
    // In <T,R extends F<R>> R call(T, T -> R), applicability
    // cannot resolve R before the target and deferred lambda both
    // constrain it. A bounded input or another sibling can impose
    // additional constraints and still needs joint resolution.
    let independent_recursive_result = if implicit_lambda(arg) && !varargs
        && index == 1 && total == 2 && original_vars == 2
        && let Some(t) = ivar(&params[0])
        && let Some(r) = ivar(&result_type)
    {
        t != r && solver.vars[t].upper.iter().all(is_object)
            && solver.vars[r].recursive_upper(r) && !solver.dependent_declarations()
    } else { false };
    let open_result = || matches!(arg, Expr::Lambda(l)
        if specificity::lambda_results(l).iter().any(|e| forwards(ctx, &l.params, e)));
    if mode.required || standalone || fresh.get() || !poly(arg) || ctx.pool.emitting && !open_result() || input_from_result()
        || independent_recursive_result
        || matches!(target, Some(Type::Array(..))) && implicit_lambda(arg)
            && ivar(&result_type).is_some_and(|r| {
                solver.vars[r].upper.iter().take(solver.vars[r].declared_upper_count).any(|bound| {
                    prefix.iter().zip(&params).any(|(ty, param)| param == bound
                        && matches!(ty, Type::Variable(n, _) if n.starts_with(crate::syntax::FRESH_VARIABLE)))
                })
            })
    {
        fresh.set(true);
        solver.fresh_prefix = Some(super::fresh_prefix(""));
        solver.uninferred_nodes = true;
        solver.strict_nodes = mode.required;
        solver.diamond_argument = ctx.propagated_to_diamond(ctx.invocation_site(false, None)) == Some(true);
    } else {
        solver.uninferred_nodes = proper(&result_type);
    }
    // A nullary call passed to its own unbounded type parameter has
    // no inputs for its siblings to constrain. Only use this shortcut for
    // independent parameters and no result, leaving the enclosing invocation
    // to check all arguments together.
    let isolated = total > 1 && !varargs && result_type == Type::Void
        && target.is_none() && method.inference_target.is_none()
        && matches!(arg, Expr::Call(None, _, inner, None, _) if inner.is_empty())
        && params.iter().enumerate().all(|(i, p)| ivar(p) == Some(i))
        && solver.vars.iter().all(|v| v.upper.iter().all(is_object));
    let (prefix, args) = if isolated {
        // Keep fresh variables from different arguments distinct.
        solver.fresh_prefix = Some(format!("{}arg{index}.", super::fresh_prefix("")).into());
        (&prefix[..0], &args[..1])
    } else {
        (prefix, args)
    };
    // A standalone result does not need another lift when the target
    // is already part of the fresh intersection. An input that mentions
    // the result (even through a type argument) still needs that link.
    let keeps_target = |param: &Type, bound: &Type| {
        param == &result_type && implicit_lambda(arg)
            && matches!(bound, Type::Intersection(bounds)
                if target.is_some_and(|t| !is_object(t) && bounds.contains(t)))
            && matches!(arg, Expr::Lambda(l) if specificity::lambda_results(l).iter()
                .all(|r| !poly_argument(ctx, r)))
            && !input_from_result()
            && ctx.functional_signature(&f).is_ok_and(|(_, _, output)| output == *param)
    };
    let bare_branch = ivar(&f).is_some() && functional_branch(arg);
    solver.nested_results = method.nested_results.clone();
    for (j, actual) in prefix.iter().enumerate() {
        let rebuilt = method.rebuilt_results.contains(&(j + hidden));
        solver.position = Some(if rebuilt { REBUILT + j as u32 } else { j as u32 });
        let param = param_for(j)?;
        // Siblings can constrain a fresh result through a shared formal.
        // A dependent variable must retain its link to the original bound.
        if let Type::Variable(name, bound) = actual
            && name.starts_with(crate::syntax::FRESH_VARIABLE)
            && !matches!(&**bound, Type::Variable(..))
            && !keeps_target(&param, bound)
            && (!poly(arg)
                || matches!(&**bound, Type::Parameterized(..))
                || matches!(&**bound, Type::Intersection(..)) && implicit_lambda(arg))
            && ivar(&param).is_some_and(|a| {
                let mut used = false;
                visit(&f, &mut |i| used |= i == a);
                used && solver.vars[a].upper.iter().all(is_object)
            })
        {
            let lifted = solver.lift(actual, true)?;
            solver.argument_compatible(&lifted, &param).ok()?;
        } else if let Some((_, types)) = method.branch_types.iter().find(|(i, _)| *i == j + hidden) {
            for ty in types {
                solver.argument_compatible(ty, &param).ok()?;
            }
        } else {
            solver.argument_compatible(actual, &param).ok()?;
        }
    }
    // Arguments that are pertinent to applicability first, then the target type,
    // then the remaining (functional) arguments.
    for (k, later) in args.iter().enumerate().skip(1) {
        let pertinent = if branch_lambda {
            !ctx.deferred_result(later)
        } else {
            !poly(later)
        };
        solver.position = Some((index + k) as u32);
        let param = param_for(index + k)?;
        if varargs && !expanded && index + k + 1 == params.len()
            && poly(later) && matches!(param, Type::Array(..))
        {
            return None;
        }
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
    solver.position = Some(index as u32);
    let lifted_start = solver.vars.len();
    let mut lifted = None;
    if !poly(arg) && !branch_lambda && !bare_branch {
        if ctx.pertinent_reference_branch(arg) {
            solver.branch_operands(ctx, arg, &f)?;
        } else {
            lifted = solver.lifted_input(ctx, arg, &f, LiftSite::ArgumentTarget)?;
        }
    }
    let lifted_end = solver.vars.len();
    // An exact method reference is pertinent to applicability: it is reduced before the
    // deferred functional arguments of nested calls (JLS 18.5.1).
    let exact_reference = matches!(arg, Expr::MethodReference(base, name, _, _)
        if ivar(&f).is_none() && ctx.exact_reference(base, name));
    // A previous branch can already have been converted to the formal.
    // An unchecked reference result does not erase the enclosing call.
    let unchecked_input = solver.unchecked || (index > 0 && ctx.unchecked_argument);
    // Before applying the return target, check whether a callback
    // requires an unchecked conversion. Resolving an earlier callback can
    // otherwise make the later descriptor proper and hide that conversion.
    // An exact reference already identifies its method. Other callbacks
    // need proper input types because the target may affect overload lookup.
    let unchecked_callback = || args.iter().enumerate().any(|(k, value)| {
        if !poly(value) {
            return false;
        }
        let Some(param) = param_for(index + k) else { return false };
        solver.ready_unchecked_callback(ctx, value, &param)
    });
    let late = !unchecked_input
        && (solver.fresh_prefix.is_none() || method.inference_target.as_ref().or(target).is_some())
        && unchecked_callback();
    if late && solver.fresh_prefix.is_none() {
        // Without its target the call is inferred on its own.
        solver.fresh_prefix = Some(super::fresh_prefix(""));
        solver.uninferred_nodes = true;
    }
    let unchecked_input = unchecked_input || late;
    if exact_reference {
        let mut attempt = solver.clone();
        if attempt.functional(ctx, arg, &f).is_some() {
            solver = attempt;
        }
    }
    // So is a lambda without implicit parameters. The order only matters where its results make
    // the result variable resolve before the target is applied.
    let early = |value: &Expr| matches!(value, Expr::Lambda(_)) && !implicit_lambda(value);
    let mut reduced = false;
    if !unchecked_input && !branch_lambda
        && let Some(target) = method.inference_target.as_ref().or(target)
        && let Some(result) = ivar(&result_type)
        && args.iter().any(early)
    {
        let mut attempt = solver.clone();
        reduced = args.iter().enumerate().filter(|(_, value)| early(value)).all(|(k, value)| {
            attempt.position = Some((index + k) as u32);
            param_for(index + k).is_some_and(|param| attempt.functional(ctx, value, &param).is_some())
        }) && attempt.needs_instantiation(result, target);
        if reduced {
            attempt.position = solver.position;
            solver = attempt;
        }
    }
    let mut settled = false;
    if !unchecked_input && !bare_branch && !reduced
        && let Some(target) = method.inference_target.as_ref().or(target).filter(|t| !t.reference())
    {
        let mut attempt = solver.clone();
        for (k, value) in args.iter().enumerate().filter(|(_, value)| poly(value) || has_branch_lambda(value)) {
            attempt.deferred.push(Deferred::outer(value, &param_for(index + k)?).at(index + k));
        }
        settled = attempt.settle_primitive_result(ctx, &result_type, target, 0);
        if settled {
            solver = attempt;
        }
    }
    let mut conflict = false;
    if let Some(target) = method.inference_target.as_ref().or(target)
        && !unchecked_input
        && result_type != Type::Void
    {
        let mut attempt = solver.clone();
        if attempt.return_compatible(&result_type, target).is_ok() {
            solver = attempt;
        } else if (poly(arg) || method.branch_arguments)
            && method.inference_target.is_some()
            // A relaxed formal of the enclosing call is a guess, like the old engine's.
            && target.direct_wildcard().is_some()
        {
            // The parameters bound from this target are a better guess than none. A nested
            // call is typed without the target instead, so the enclosing call rejects it,
            // which it does not do reliably when an argument is a conditional or switch.
            return None;
        } else {
            conflict = true;
        }
    }
    // JLS 18.5.2.2: this argument, the later functional ones and those of nested
    // calls, in dependency order rather than source order.
    let mut nodes = std::mem::take(&mut solver.deferred);
    let first = nodes.len();
    // The result of a branch lambda can be the input of a sibling
    // callback. Reduce them together before fixing either descriptor.
    let grouped = branch_lambda && !bare_branch
        && args[1..].iter().any(|e| poly(e) || has_branch_lambda(e));
    if (poly(arg) || grouped) && !settled && !(reduced && early(arg)) {
        nodes.push(Deferred::outer(arg, &f).at(index));
    }
    for (k, later) in args.iter().enumerate().skip(1) {
        if (poly(later) || grouped && has_branch_lambda(later)) && !settled && !(reduced && early(later)) {
            nodes.push(Deferred::outer(later, &param_for(index + k)?).at(index + k));
        }
    }
    // For a nested call with U extends T, fixing T at its first lower
    // bound can discard the enclosing target before a lambda from T to U
    // contributes its result. Resolve that pair together first.
    // Another concrete argument or a chain of declared bounds
    // can independently constrain the pair and needs ordinary inference.
    let dependent = target.filter(|target| {
        ctx.argument_call.is_some() && !solver.uninferred_nodes
            && matches!(target, Type::Object(_)) && !is_object(target)
            && args.len() == 1 && implicit_lambda(arg)
            && prefix.iter().skip(1).all(|ty| *ty == Type::Null)
            && ivar(&result_type).is_some_and(|r| {
                let var = &solver.vars[r];
                var.upper.iter().take(var.declared_upper_count).any(|bound| {
                    ivar(bound).is_some_and(|i| {
                        let input = &solver.vars[i];
                        input.upper.iter().take(input.declared_upper_count).all(is_object)
                    }) && params.first() == Some(bound)
                        && ctx.functional_signature(&f).is_ok_and(|(_, inputs, _)| inputs.contains(bound))
                })
            })
    });
    let mut attempt = solver.clone();
    if dependent.is_some() {
        attempt.fresh_prefix = Some(super::fresh_prefix(""));
        attempt.uninferred_nodes = true;
    }
    attempt.target_first = fresh.get() && functional::waits_for_inputs(ctx, arg, &f);
    let mut failed = attempt.reduce_nodes(ctx, nodes.clone(), &BranchScopes::default());
    if let Some(target) = dependent
        && (failed.as_ref().is_none_or(|failures| !failures.is_empty())
            || attempt.fixed_callback_result(solver.vars.len(), target, None))
    {
        attempt = solver.clone();
        failed = attempt.reduce_nodes(ctx, nodes.clone(), &BranchScopes::default());
    }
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
    if bare_branch || branch_lambda && !grouped && !settled {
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
    // A generic result lifted from the lambda can introduce its own
    // unbound E extends F<E>. Resolving E to Object loses that bound even
    // when the target accepts F<?>. Keep the fresh type for resolution.
    if solver.fresh_prefix.is_none() && implicit_lambda(arg)
        && solver.vars.iter_from(original_vars).enumerate()
            .any(|(n, var)| var.only_recursive_bounds(original_vars + n))
    {
        solver.fresh_prefix = Some(super::fresh_prefix(""));
    }
    // Keep recursive variables fresh while checking a lambda result against
    // its target. An explicitly typed lambda can also stand on its own when
    // the preceding arguments have concrete types. If a nested call lifted
    // other variables too, let the solver check their dependencies together.
    let direct_recursive = matches!(arg, Expr::Lambda(l) if !l.params.is_empty())
        && ctx.pool.emitting
        && (target.is_some()
            || explicit_lambda(arg)
                && unconstrained
                && !prefix.is_empty()
                && prefix.iter().all(|t| !t.contains_variable(&|_| true)))
        && solver.vars.len() > original_vars
        && solver.vars.iter_from(original_vars).enumerate()
            .all(|(n, var)| var.upper.is_empty() || var.recursive_upper(original_vars + n));
    // A failed instantiation may already have introduced a fresh result
    // constrained by the array target. Keep it when a nested invocation
    // in the lambda body introduces more variables.
    let fresh_array_result = matches!(target, Some(Type::Array(..))) && implicit_lambda(arg)
        && ivar(&result_type).is_some_and(|i| solver.vars[i].eq.iter().any(|e| {
            matches!(e, Type::Variable(n, _) if n.starts_with(crate::syntax::FRESH_VARIABLE))
        }));
    let wildcard_target = nullary && matches!(target, Some(Type::Parameterized(_, args))
        if args.iter().all(Type::unbounded_wildcard));
    // For a lambda with inputs the lifted variable can stay fresh even
    // if its own interface also appears in an intersection.
    let repeats_bound = || target.is_some_and(|target| {
        solver.repeats_bound(original_vars, target, |_, var, _, _, same| {
            !same || var.declared_upper_count > 1
                && !(direct_recursive && target.direct_arguments().iter().all(Type::unbounded_wildcard))
        })
    });
    if fresh_array_result || (wildcard_target || direct_recursive) && !repeats_bound() {
        solver.fresh_prefix = Some(super::fresh_prefix(""));
        solver.uninferred_nodes = true;
    }
    // A sibling can resolve the enclosing invocation even when a nested
    // chain of calls or a callback would give a recursive variable
    // incompatible upper bounds during applicability (JLS 18.5.1).
    let recursive_result = matches!(arg, Expr::Call(..))
        && solver.vars.iter_from(original_vars).enumerate()
            .any(|(n, var)| var.recursive_upper(original_vars + n));
    // A proper argument or an equality below the result would constrain
    // the callback independently. Check before solving, as resolution
    // introduces its own equalities even when it fails later.
    let callback_target = target.filter(|t| !is_object(t) && implicit_lambda(arg)
        && args.len() == 1 && !prefix.is_empty() && ctx.argument_call.is_some());
    let open_lower = matches!(callback_target, Some(Type::Object(_)))
        && ivar(&result_type).is_some_and(|r| solver.declared_parent(r).is_some()
            && solver.vars[r].lower.iter().all(|b| {
                ivar(b).is_some_and(|i| i >= original_vars && solver.vars[i].eq.is_empty()
                    && solver.declared_parent(i).and_then(|p| solver.declared_parent(p)).is_none())
            }));
    let other_input = |r, allow_null| params.iter().enumerate().any(|(i, param)| {
        if i == index || allow_null && prefix.get(i) == Some(&Type::Null) { return false; }
        let mut mentions = false;
        visit(param, &mut |v| mentions |= v == r);
        mentions
    });
    // For id(mine(1, () -> low("s"))), fixing T and X to Integer
    // and String first can leave the supplier result without a common
    // subtype. Check the target for Y before choosing either input.
    if !ctx.fixed_generic_argument && solver.vars.len() > original_vars
        && let Some(t) = target.filter(|t| t.reference() && proper(t) && !matches!(t, Type::Array(..)))
        && let Some(r) = ivar(&result_type)
        && (f == result_type || nullary && ctx.functional_signature(&f)
            .is_ok_and(|(_, _, output)| output == result_type))
        && let Some(y) = solver.shared_output(r, original_vars,
            nullary && ctx.argument_call.is_some() && solver.vars[r].eq.is_empty()
                && !args.iter().skip(1).any(poly)
                && !params.iter().take(index).any(|p| matches!(p, Type::Parameterized(..))),
            || (!ctx.probing_types || ctx.argument_selector.is_some())
                && matches!(arg, Expr::Lambda(l) if simple_supplier(ctx, l)))
    {
        let mut attempt = solver.clone();
        // If X has only variable inputs, its other bounds may still
        // rule out the proposed target. Keep the ordinary solution then.
        let open = solver.declared_parent(y).is_some_and(|x| !solver.vars[x].lower.iter().any(proper));
        if (!open || !other_input(r, true)) && attempt.add_eq(y, t.clone()).is_ok()
            && (!open || attempt.clone().solution().is_some())
        {
            solver = attempt;
        }
    }
    // Recheck the selected supplier with the independent result fixed
    // to its target. A speculative target (including a varargs element)
    // or another argument that mentions the result can still change it.
    if nullary && ctx.argument_call.is_some() && !prefix.is_empty()
        && !ctx.fixed_generic_argument && (!ctx.probing_types || ctx.argument_selector.is_some())
        && let Some(t) = target.filter(|t| !is_object(t) && proper(t) && t.reference()
            && !matches!(t, Type::Array(..)))
        && let Some(r) = ivar(&result_type)
        && let Some(a) = solver.declared_parent(r)
        && solver.vars[a].upper.iter().all(is_object)
        && solver.vars[a].eq.is_empty() && solver.vars[r].eq.is_empty()
        && let Some(y) = solver.free_supplier_result(r, original_vars)
            .or_else(|| solver.empty_supplier_result(r, original_vars))
        && !other_input(r, false)
        && ctx.functional_signature(&f).is_ok_and(|(_, _, output)| output == result_type)
    {
        let mut attempt = solver.clone();
        if attempt.add_eq(a, object()).is_ok() && attempt.add_eq(y, t.clone()).is_ok() {
            solver = attempt;
        }
    }
    // In consume(Collection<? super T>), a nested factory returning List<V>
    // contributes T <: V. With no input lower bounds, javac resolves V
    // against its own upper bounds before choosing T. Fixing T first would
    // narrow the reified component of an empty or all-null varargs array.
    if let [Type::Super(t)] = f.direct_arguments()
        && let Some(t) = ivar(t)
        && let Some(result) = &lifted
        && let [component] = result.direct_arguments()
        && let Some(v) = ivar(component)
        && (lifted_start..lifted_end).contains(&v)
        && solver.vars[v].lower.first().and_then(ivar) == Some(t)
        && solver.vars[v].lower.len() == 1
        && solver.vars[t].lower.is_empty() && solver.vars[t].eq.is_empty()
    {
        solver.vars[v].factory_component = true;
    }
    // Resolve a lifted, unbounded lower variable against the target
    // before fixing the enclosing input at its first lower bound. A
    // nullary callback has no input constraints of its own. Only a
    // variable that actually flows to its result can influence the call.
    let open_argument = original_vars == 1 && !recursive_result && prefix.is_empty()
        && matches!(args, [Expr::Call(..), Expr::Call(..)])
        && target.is_some_and(|t| matches!(t.direct_arguments(), [Type::Extends(_)]))
        && matches!(result_type.direct_arguments(), [r] if *r == f)
        && params.get(1).is_some_and(|p| {
            matches!(p.direct_arguments(), [Type::Super(a)] if **a == f)
        })
        && ivar(&f).is_some_and(|i| solver.open_lower_with_sibling(i, original_vars));
    let values = if independent_recursive_result && let Some(r) = ivar(&result_type)
        && solver.open_callback_input(r, original_vars, target)
    {
        solver.solve_callback(r)
    } else if original_vars == 1 && implicit_lambda(arg)
        && matches!(result_type.direct_arguments(), [r] if ivar(r) == Some(0))
        && let Some(x) = solver.callback_result_fork()
    {
        solver.solve_callback_fork(x)
    } else if method.competing_overload && interface_factory_overload(&solver, original_vars)
        || open_argument || nullary && ctx.argument_call.is_some() && !prefix.is_empty()
        && target.is_some_and(|t| !is_object(t))
        && ivar(&result_type).and_then(|r| solver.declared_parent(r)).is_some()
        && prefix.iter().all(|t| !t.contains_variable(&|_| true))
        && ctx.functional_signature(&f).is_ok_and(|(_, _, output)| output == result_type)
        && ivar(&result_type).is_some_and(|r| solver.unbounded_lower(r, original_vars))
    {
        solver.solve_all(true)
    } else {
        solver.solution()
    };
    mode.failed.set(values.is_none() || solver.lenient.get());
    mode.uncompared.set(solver.uncompared.get());
    if solver.lenient.get() {
        ctx.unsolved_argument(arg);
    }
    let Some(values) = values else {
        if let Some((outer, bound)) = array_bounds {
            if let Type::Extends(t) = outer
                && let (Type::Array(a, _), Type::Array(b, _)) = (t.as_ref(), bound.as_ref())
                && let Some(meet) = types::glb(ctx.classes, vec![(**a).clone(), (**b).clone()]).non_error()
            {
                return Some(meet.array_of(1));
            }
            return Some((**bound).clone());
        }
        // For V -> U with V extends U extends T, two independent
        // interface bounds can be widened together. A lambda returning
        // a nullary call does not use its parameter to constrain U.
        if original_vars >= 3 && args.len() == 1 && implicit_lambda(arg)
            && target.is_none_or(is_object)
            && let Some(result) = ivar(&result_type)
            && simple_callback_vars(&solver, original_vars, result, &params)
            && let Some(mid) = solver.declared_parent(result)
            && let Some(input) = solver.declared_parent(mid)
            && input < mid && mid < result && params.first().and_then(ivar) == Some(input)
            && solver.vars[input].upper.iter().take(solver.vars[input].declared_upper_count).all(is_object)
            && solver.vars[mid].declared_upper_count == 1 && solver.vars[result].declared_upper_count == 1
            && (matches!(prefix, [v] | [v, Type::Null] if fresh_interface_bound(ctx, v))
                || matches!(prefix, [v, u] if v == u && fresh_interface_bound(ctx, v)))
            && let Expr::Lambda(l) = arg
            && let results = specificity::lambda_results(l)
            && let [expr] = results.as_slice()
            && let Some(part) = sole_non_null_result(expr)
            && (original_vars == 3 && f.direct_wildcard().is_none() || matches!(expr, Expr::Call(..)))
            && forwarded_chain_result(ctx, part, if original_vars > 3 || f.direct_wildcard().is_some() {
                ChainResult::FixedNullary
            } else {
                ChainResult::Nullary
            })
            && ctx.functional_signature(&f).is_ok_and(|(_, inputs, output)| {
                inputs.as_slice() == std::slice::from_ref(&result_type) && ivar(&output) == Some(mid)
            })
        {
            let formal = Solver::apply(&f, &[object(), object(), object()]);
            if ctx.accepts_target(arg, &formal) { return Some(formal); }
        }
        // A lifted recursive lambda result can conflict with the enclosing
        // invocation even though the callback already has a proper target.
        // Verify the whole lambda against that target before giving up.
        if let Some(target) = callback_target
            && solver.vars.iter_from(original_vars).enumerate()
                .any(|(n, v)| v.recursive_upper(original_vars + n))
            && let Some(result) = ivar(&result_type)
            && solver.declared_parent(result).is_some()
            && solver.vars.iter_from(original_vars).enumerate().all(|(n, v)| {
                v.recursive_upper(original_vars + n)
                    || v.upper.iter().take(v.declared_upper_count).all(|b| {
                        // A dependent parameter of a forwarding method may
                        // follow its returned variable. A second wrapper
                        // can impose independent constraints on that result.
                        is_object(b) || ivar(b).is_some_and(|i| {
                            i >= original_vars
                                && (solver.vars[result].lower.contains(b)
                                    || open_lower && solver.separate_output(result, original_vars + n)
                                        && solver.vars[i].lower.iter().filter_map(ivar)
                                            .any(|j| solver.vars[j].recursive_upper(j)))
                                && solver.vars[i].lower.iter().filter_map(ivar).all(|j| {
                                    solver.vars[j].recursive_upper(j) || solver.declared_parent(j).is_some()
                                })
                        })
                    })
            })
            && ctx.functional_signature(&f).is_ok_and(|(_, _, output)| output == result_type)
            && !solver.fixed_callback_result(original_vars, target, open_lower.then_some(result))
        {
            let formal = uncapture(&solver.instantiate(&f), arg);
            if proper(&formal) && ctx.accepts_target(arg, &formal) {
                return Some(formal);
            }
        }
        // A recursive return bound may conflict with the invocation target even
        // when all inputs of an exact reference are fixed. Attribute it before
        // reporting the return constraint, as javac does.
        if exact_reference && solver.upper_glb_failure && solver.recursive_upper_error().is_some() {
            let target = uncapture(&solver.instantiate(&f), arg);
            if proper(&target) && ctx.accepts_target(arg, &target) {
                return Some(target);
            }
        }
        return None;
    };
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
    let mut values = values;
    restore_array_wildcards(arg, &mut values);
    let formal = Solver::apply(&f, &values);
    // A declared T extends U anywhere in the lifted argument contributes
    // one edge. Limit the search to its own variables so a sibling cannot
    // trigger rechecking an unrelated call such as id(value()).
    let linked = recursive_result && (lifted_start..lifted_end).any(|i| {
        solver.declared_parent(i).is_some_and(|j| j >= lifted_start)
    });
    let recheck = |args: &[Expr]| {
        if recursive_result {
            // An explicit input can satisfy the recursive bounds itself,
            // even if the enclosing overload supplies a different target.
            if linked && args.iter().any(|a| {
                let Expr::Lambda(l) = a else { return false };
                let [ty] = l.explicit_types.as_slice() else { return false };
                proper(ty) && !is_object(ty)
                    && (original_vars..solver.vars.len()).all(|i| {
                        !solver.vars[i].recursive_upper(i)
                            || solver.vars[i].upper.contains(ty)
                                && !solver.declared_conflict(i, ty, &mut vec![None; solver.vars.len()], false)
                    })
            }) {
                return false;
            }
            args.iter().any(|arg| {
                ctx.has_nested_callback(arg) || nested_calls(arg, if linked { 0 } else { 1 })
            })
        } else {
            // A sibling callback body can introduce further bounds on
            // an explicitly typed input. Check the lifted invocation
            // before committing to the enclosing call's solution.
            args.len() > 1 && args.iter().any(explicit_lambda)
                && args.iter().any(|arg| matches!(arg, Expr::Lambda(l) if l.explicit_types.is_empty()))
        }
    };
    let cover = |call: &Expr, target: &Type| {
        if let Expr::Call(_, _, args, None, _) = call
            && !args.is_empty()
            // The nested call may not be applicable on its own.
            && solver.late_erasure == 0
            && !recheck(args)
            && let Some(lifted) = solver.lifted_method(call)
        {
            let key = covered_key(ctx, lifted.method, args, target);
            // Minimizing the lifted bounds can default a throws variable to
            // RuntimeException even if the call on its own would not.
            let thrown = lifted.thrown.iter().map(|t| Solver::apply(t, &values)).collect();
            let probes = ctx.probes.get_or_init(Default::default);
            probes.borrow_mut().covered.insert(key, thrown);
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
    // Checking the argument below can recurse into the entire call chain.
    // Keeping every suffix's bounds and solution alive costs quadratic space.
    drop(solver);
    drop(values);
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
    // A speculative attribution of a nested callback can lose the fresh
    // variable of its input. Use the solved functional type when checking
    // the body of a nullary lambda against the selected method.
    if let Expr::Lambda(lambda) = arg
        && lambda.params.is_empty()
        && let LambdaBody::Value(body) = &lambda.body
        && let Expr::Call(_, _, inputs, None, _) = &body.expr
        && inputs.iter().any(|input| matches!(input, Expr::Call(..)) && poly_argument(ctx, input))
        && ctx.has_nested_callback(&body.expr)
    {
        return Some(uncapture(&formal, arg));
    }
    // So is an explicit lambda whose parameter types fit the target.
    if let Expr::Lambda(lambda) = arg
        && !lambda.explicit_types.is_empty()
    {
        let target = uncapture(&formal, arg);
        let ground = generics::explicit_lambda_target(ctx, &target, &lambda.explicit_types);
        if generics::explicit_lambda_problem(ctx, &target, &lambda.explicit_types).is_none()
            && ctx
                .functional_signature(ground.as_ref().unwrap_or(&target))
                .is_ok_and(|(_, params, _)| types::same_types(&lambda.explicit_types, &params))
        {
            return Some(target);
        }
    }
    // A fresh result can hide the array shape required when checking
    // a conditional or a call against its inferred component type.
    let mut targets = own
        .filter(|t| !(matches!(t, Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
            && matches!(&formal, Type::Array(..))))
        .into_iter()
        .chain([formal])
        .map(|t| uncapture(&t, arg))
        .collect::<Vec<_>>();
    let fit = targets.iter().position(|target| {
        ctx.fits_inferred_target(arg, target)
            || matches!(arg, Expr::MethodReference(base, name, _, _) if ctx.inexact_reference(base, name))
    });
    // javac instantiates a bare variable before checking a nested call's stuck functional
    // argument against it, and reports the argument there, unless the enclosing call already
    // failed on its bounds or on an erroneous argument.
    let stuck = || {
        misfit
            && !conflict
            && matches!(arg, Expr::Call(..))
            && nodes[..first].iter().any(|n| ivar(&n.formal).is_some())
            && !erroneous_arguments(ctx, &args[1..])
    };
    fit.or_else(|| stuck().then_some(0))
        .map(|i| targets.swap_remove(i))
}

/// Why a method is not applicable (JLS 18.5.1).
#[derive(Default)]
pub(in crate::compile) struct Rejection {
    pub(super) plain: Option<Box<PlainBounds>>,
    pub(in crate::compile) reason: Option<String>,
    /// The arguments fit, but javac finds no glb for the bounds of a variable
    /// (`instantiateAsUninferredVars`).
    pub(in crate::compile) unsolvable: bool,
    /// A fresh variable of `instantiateAsUninferredVars` conflicts with a proper lower or
    /// equality bound.
    pub(in crate::compile) uninferred_conflict: bool,
}

impl<'e> Solver<'_, '_, 'e> {
    // A proper lower bound on the outer variable can supply a
    // recursive interface through a supertype, e.g. Child2 extends
    // Child implements Self<Child>. A class bound on X still leaves
    // Y with two independent class bounds during incorporation.
    fn open_recursive_input(&self, outer: usize, parent: usize, inherited: bool) -> bool {
        let root = &self.vars[outer];
        if !root.eq.is_empty() || root.capture.is_some() { return false; }
        let var = &self.vars[parent];
        let bounds = var.upper.iter().take(var.declared_upper_count);
        if inherited && bounds.clone().any(|b| !is_object(b) && b.declared_name().is_some_and(|name| {
            self.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0)
        })) {
            return true;
        }
        let mut values = vec![None; self.vars.len()];
        let Some(ty) = self.candidate(outer, &values) else { return false };
        if !self.declared_conflict(parent, &ty, &mut values, true) { return false; }
        if !inherited { return true; }
        !bounds.filter_map(|b| b.declared_name()).any(|name| {
            let Some(Type::Parameterized(_, args)) = types::as_super(self.classes, &ty, name).ok().flatten()
                else { return false };
            let mut pending: Vec<_> = args.iter().collect();
            while let Some(arg) = pending.pop() {
                if proper(arg) && self.assignable(&ty, arg)
                    && !self.declared_conflict(parent, arg, &mut values, true)
                {
                    return true;
                }
                match arg {
                    Type::Array(elem, _) | Type::Extends(elem) | Type::Super(elem) => pending.push(elem),
                    _ => pending.extend(arg.direct_arguments()),
                }
            }
            false
        })
    }

    // When an intermediate call resolves the recursive variable, the
    // enclosing call must also accommodate that call's actual input.
    fn recursive_lower_conflict(&self, x: usize, inherited: Option<usize>, own: usize, outer: usize) -> bool {
        let var = &self.vars[x];
        let parent = inherited.unwrap_or(x);
        let root = &self.vars[outer];
        if !root.eq.is_empty() || root.capture.is_some() { return false; }
        for inner in var.upper.iter().filter_map(ivar).filter(|&i| i >= own && Some(i) != inherited) {
            let lower = &self.vars[inner].lower;
            if !lower.iter().any(proper) { continue; }
            // A failed inner constraint belongs to that invocation.
            // A more distant call cannot supply its input instead.
            if self.open_recursive_input(inner, parent, inherited.is_some()) { return false; }
            return root.lower.iter().filter(|b| proper(b)).any(|outer|
                lower.iter().filter(|b| proper(b)).any(|inner|
                    !self.assignable(inner, outer) && !self.assignable(outer, inner)));
        }
        !root.lower.iter().any(proper) || self.open_recursive_input(outer, parent, inherited.is_some())
    }

    // With X extends Comparable<X> and X <: T <: U, javac replaces the
    // fresh X before T in Infer.replaceTypeVarsInBounds. T still mentions
    // the original U, so the closure used by Types.glb contains two
    // non-interface bounds. A proper lower bound can break this cycle.
    fn recursive_input_conflict(&self, own: usize) -> Option<(usize, usize)> {
        if own < 2 || self.vars.len() <= own {
            return None;
        }
        let open = |i: usize| {
            let v = &self.vars[i];
            v.eq.is_empty() && v.capture.is_none() && !v.lower.iter().any(proper)
        };
        for x in (own..self.vars.len()).rev() {
            let var = &self.vars[x];
            // For <X extends Comparable<X>, Y extends X> the lifted
            // result Y inherits the same open recursive bound from X.
            let inherited = self.declared_parent(x)
                .filter(|&p| p >= own && open(p) && self.vars[p].recursive_upper(p));
            if !open(x) || inherited.is_none() && !var.recursive_upper(x) { continue; }
            for t in var.upper.iter().filter_map(ivar).filter(|&i| i < own) {
                // When X itself was passed, incorporation also gives Y
                // every upper bound of X. Report the direct argument X.
                if !open(t) || inherited.is_some_and(|p| self.vars[p].upper.contains(&inference(t))) {
                    continue;
                }
                let parent = &self.vars[t];
                if let Some(u) = parent.upper.iter().take(parent.declared_upper_count).find_map(ivar)
                    && u < own
                    && self.recursive_lower_conflict(x, inherited, own, u)
                    && self.vars[u].upper.iter().all(|ty| is_object(ty)
                        || matches!(ty, Type::Object(name)
                            if self.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0)
                            && self.declared_conflict(x, ty, &mut vec![None; self.vars.len()], true)))
                    && var.upper.contains(&inference(u))
                {
                    return Some((x, t));
                }
            }
        }
        None
    }

    // For f(T[], T[], ...), the proper component bounds can imply a
    // parameterized interface. A nested varargs call may still carry the
    // speculative fixed-arity bound X <: U[]. When X extends a class, it
    // can only contribute an element, so X must also satisfy that interface.
    fn array_sibling_conflict(&self) -> Option<(usize, usize)> {
        let lower = &self.vars[0].lower;
        if lower.iter().filter(|t| proper(t)).nth(1).is_none() { return None; }
        let candidate = self.candidate(0, &[])?;
        let bounds = candidate.intersection_bounds().unwrap_or(std::slice::from_ref(&candidate));
        for i in 1..self.vars.len() {
            let input = &self.vars[i];
            if input.declared_upper_count != 1 || !input.lower.is_empty() { continue; }
            let Some(bound @ Type::Object(name)) = input.upper.first() else { continue };
            let Some(component) = input.upper.iter().find_map(|t| {
                let Type::Array(c, _) = t else { return None };
                ivar(c).filter(|&j| lower.contains(c) && self.vars[j].upper.first().is_some_and(is_object))
            }) else { continue };
            if self.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0)
                && (types::glb(self.classes, vec![bound.clone(), candidate.clone()]).non_error().is_none()
                    || bounds.iter().any(|t| matches!(t, Type::Parameterized(n, _)
                        if self.supertype(bound, n).is_some_and(|s| matches!(s, Type::Parameterized(..))
                            && !self.assignable(&s, t)))))
            {
                return Some((i, component));
            }
        }
        None
    }

    /// While javac selects a method, it solves a variable that only bounds the result of a call
    /// passed on through two others before it checks the array parameter.
    fn rules_out_array(&self, ctx: &Context<'_, '_>, arg: &'e Expr, formal: &Type) -> bool {
        if !matches!((arg, formal), (Expr::Call(..), Type::Array(..))) || !ctx.has_nested_callback(arg) {
            return false;
        }
        let mut node = self.clone();
        node.overload_phase = true;
        // Keep a variable for each call of an identity chain.
        node.trace = Some(Box::default());
        if node.lifted_input(ctx, arg, formal, LiftSite::Argument).is_none() {
            return false;
        }
        let array = if proper(formal) { formal.clone() } else { object().array_of(1) };
        let misfit = |t: &Type| proper(t) && !node.assignable(t, &array) && !node.assignable(&array, t);
        node.vars.iter().any(|v| {
            let mut above: Vec<usize> = v.upper.iter().filter_map(ivar).collect();
            if !above.iter().any(|&i| node.vars[i].lower.iter().any(misfit)) {
                return false;
            }
            let mut next = 0;
            while above.len() < 3 && let Some(&i) = above.get(next) {
                for j in node.vars[i].upper.iter().filter_map(ivar) {
                    if !above.contains(&j) {
                        above.push(j);
                    }
                }
                next += 1;
            }
            above.len() > 2
        })
    }

    /// JLS 18.5.1 for the driver: the bounds of the first applicable arity, or why the last
    /// one fails. `None` when the arity cannot be expanded.
    pub(super) fn applicability(
        &self,
        ctx: &Context<'_, '_>,
        method: &calls::Candidate<'_>,
        declared: &[Type],
        args: &'e [Expr],
    ) -> Option<std::result::Result<(Self, Vec<Type>, bool), Rejection>> {
        let mut rejection = Rejection::default();
        for expand in [false, true] {
            let mut params = declared.to_vec();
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
            let lift = |solver: &mut Self| {
                args.iter().zip(&params).all(|(arg, param)| {
                    poly(arg) && !pertinent(ctx, arg, param)
                        || solver.argument(ctx, arg, param).is_some()
                })
            };
            let mut attempt = self.clone();
            if !lift(&mut attempt) {
                rejection = Rejection {
                    reason: attempt.failure_message(),
                    plain: None,
                    unsolvable: attempt.uninferred_upper
                        && matches!(attempt.failure, Some((i, Bound::Upper, Bound::Upper))
                            if i >= self.vars.len()),
                    uninferred_conflict: false,
                };
                continue;
            }
            if !expand && method.flags & VARARGS != 0
                && args.last().zip(params.last()).is_some_and(|(arg, param)| {
                    // A lambda or method reference is not potentially compatible with an array (JLS 15.12.2.1).
                    poly(arg) && matches!(param, Type::Array(..)) || self.rules_out_array(ctx, arg, param)
                })
            {
                continue;
            }
            // Calls further out than the one around the call that takes the erased result are fine.
            if attempt.late_erasure & 3 != 0 && !self.overload_phase {
                let mut node = self.clone();
                node.overload_phase = true;
                if let Some(Err(early)) = node.applicability(ctx, method, declared, args) {
                    return Some(Err(Rejection { unsolvable: true, ..early }));
                }
            }
            if declared.is_empty() && let Some((failed, i)) = attempt.declared_node_failure() {
                rejection = Rejection {
                    reason: failed.failure_message(),
                    plain: failed.plain_reference_bounds(i, None, &params, None),
                    unsolvable: true,
                    uninferred_conflict: false,
                };
                continue;
            }
            if !ctx.probing_types
                && let Some((i, actual, fresh)) = attempt.dependent_lower_conflict(self.vars.len())
                && let Some((index, rank)) = params.iter().zip(args)
                    .position(|(p, arg)| ivar(p) == Some(i) && !matches!(arg, Expr::Null))
                    .map(|index| (index, 0))
                    .or_else(|| params.iter().zip(args).enumerate().find_map(|(index, (p, arg))| {
                        let (v, rank) = array_variable(p)?;
                        (v == i && !matches!(arg, Expr::Null)).then_some((index, rank))
                    }))
                    .or_else(|| params.iter().position(|p| ivar(p) == Some(i)).map(|index| (index, 0)))
            {
                let vararg = expand && index + 1 >= declared.len();
                let child = &attempt.vars[i];
                let own = self.vars.len();
                if child.lower.iter().filter_map(ivar).any(|j| j >= own)
                    && matches!(args[index], Expr::Call(..))
                {
                    // For a lifted argument such as id(1), javac reports
                    // all lower bounds on the fresh parameter, including
                    // those from the declaration and the nested call.
                    let _ = attempt.incorporate_declared(0..own);
                    let reason = attempt.lifted_lower_error(i, own);
                    let child = &attempt.vars[i];
                    let source = attempt.origins.as_ref().and_then(|_| {
                        args.iter().zip(declared).enumerate().find_map(|(index, (arg, param))| {
                            if !child.upper.contains(param) {
                                return None;
                            }
                            Some((index, ctx.diagnostic_standalone_type(arg)?))
                        })
                    });
                    rejection = Rejection {
                        reason: Some(reason),
                        plain: attempt.plain_reference_bounds(i, Some(&fresh), declared, source),
                        unsolvable: true,
                        uninferred_conflict: false,
                    };
                    continue;
                }
                let actual = types::wrapper_primitive(&actual).and_then(|prim| {
                    (ctx.type_probe(&mut Pool::default()).expr(&args[index]).ok()? == prim).then_some(prim)
                }).unwrap_or(actual);
                let actual = actual.array_of(rank);
                let fresh = fresh.array_of(rank);
                let detail = format!(
                    "(compiler.misc.inconvertible.types: {}, {})",
                    attempt.show(&actual), attempt.show(&params[index]),
                );
                rejection = Rejection {
                    reason: Some(argument_inference_error(
                        &attempt.vars, vararg, detail,
                    )),
                    plain: attempt.plain_dependent_mismatch(Some(index), declared, &actual, &fresh, vararg, None),
                    unsolvable: true,
                    uninferred_conflict: false,
                };
                continue;
            }
            // Commit the rejection during attribution. A probe for a nested
            // argument must not silently discard the enclosing overload.
            if !ctx.probing_types
                && let Some((i, t)) = attempt.recursive_input_conflict(self.vars.len())
            {
                // Incorporation appended the parent's declared bounds
                // after its name. Keep that group in declaration order.
                let inherited = attempt.declared_parent(i)
                    .filter(|&p| p >= self.vars.len() && attempt.vars[p].recursive_upper(p))
                    .map_or(0, |p| attempt.vars[p].declared_upper_count);
                let own = self.vars.len();
                let nested = attempt.vars[i].upper.iter().filter_map(ivar)
                    .any(|j| j >= own && attempt.vars[j].lower.iter().any(proper));
                let v = &mut attempt.vars[i];
                // The fresh variable's declared bounds appear in reverse
                // order after the inferred bounds in javac's diagnostic.
                let count = v.declared_upper_count + inherited;
                if (nested || count > 1) && count <= v.upper.len() {
                    let mut upper: Vec<_> = v.upper.iter().cloned().collect();
                    upper[..count].reverse();
                    // A resolved inner call contributes its own bounds
                    // as one group before the enclosing invocation.
                    if nested && let Some(end) = upper.iter().position(|b| ivar(b).is_some_and(|j| j < own)) {
                        upper[..end].reverse();
                    }
                    v.upper = upper.into();
                }
                attempt.failure = Some((i, Bound::Upper, Bound::Upper));
                let actual = attempt.origins.as_ref().and_then(|_| {
                    args.iter().zip(&params).enumerate().find_map(|(index, (arg, param))| {
                        if ivar(param) != Some(t) {
                            return None;
                        }
                        Some((index, ctx.diagnostic_standalone_type(arg)?))
                    })
                });
                rejection = Rejection {
                    reason: attempt.failure_message(),
                    plain: attempt.plain_reference_bounds(i, None, &params, actual),
                    unsolvable: true,
                    uninferred_conflict: false,
                };
                continue;
            }
            if !expand && self.vars.len() == 1 && attempt.vars.len() > 2
                && params.iter().all(|p| matches!(p, Type::Array(c, _) if ivar(c) == Some(0)))
                && let Some((i, component)) = attempt.array_sibling_conflict()
            {
                // Report the element bounds in incorporation order, replacing
                // the provisional array bound with X <: U <: T.
                let input = &mut attempt.vars[i];
                let bound = input.upper.first()?.clone();
                input.upper = vec![inference(component), object(), bound, inference(0)].into();
                input.declared_upper_count = 0;
                attempt.failure = Some((i, Bound::Upper, Bound::Upper));
                rejection = Rejection {
                    reason: attempt.failure_message(),
                    plain: attempt.plain_reference_bounds(i, None, &params, None),
                    unsolvable: true,
                    uninferred_conflict: false,
                };
                continue;
            }
            // Once the sibling bounds agree, the two arms can supply the
            // component target for a nested varargs factory. Replay the
            // branch first so the factory sees both bounds in either order.
            if !expand && self.vars.len() == 1 && attempt.vars.len() > 2
                && matches!(args, [Expr::Call(..), b] | [b, Expr::Call(..)] if b.branches())
                && params.iter().all(|p| matches!(p, Type::Array(c, _) if ivar(c) == Some(0)))
            {
                let (branch, call) = if args[0].branches() { (0, 1) } else { (1, 0) };
                let mut retry = self.clone();
                if retry.argument(ctx, &args[branch], &params[branch]).is_some()
                    && plain_array_factory(ctx, &args[call], &retry, 0, LiftSite::ArgumentTarget)
                    && retry.lifted_input(ctx, &args[call], &params[call], LiftSite::ArgumentTarget).is_some()
                {
                    attempt = retry;
                }
            }
            // Success returns the original constraints. A common class
            // lower bound or a chain of nested factories needs no solved copy.
            if attempt.common_lower().is_some() || attempt.nested_lower_chain(false) {
                return Some(Ok((attempt, params, expand)));
            }
            // Repeat the same input widening during invocation typing.
            // A deferred node may be lifted again below.
            let widen = matches!(args, [Expr::Conditional(..) | Expr::Switch(_)])
                && self.vars.len() == 2 && attempt.mixed_branch_bounds()
                && free_result_signature(ctx, None, method) && free_result_argument(ctx, args).is_some();
            if widen { attempt.add_eq(0, object()).ok()?; }
            let mut solved = attempt.clone();
            // Try the fixed array parameter with its fresh component
            // before considering the expanded parameter. Otherwise a
            // conflict in the expanded form can hide a valid fixed call.
            if !expand && self.vars.len() == 1 && self.vars[0].recursive_upper(0)
                && matches!(params.as_slice(), [Type::Array(t, _)] if ivar(t) == Some(0))
                && matches!(args, [arg] if dependent_factory_result(ctx, arg, true))
            {
                solved.fresh_prefix = Some(super::fresh_prefix(""));
            }
            let values = solved.solve().or_else(|| {
                if !expand && fixed_array_factory(ctx, &attempt, self.vars.len(), &params, args) {
                    // A separate recursive parameter of the fixed method
                    // may still need a fresh type after the factory resolves.
                    let mut retry = attempt.clone();
                    retry.fresh_prefix = Some(super::fresh_prefix(""));
                    return retry.solve_all(true);
                }
                // With T... and inputs X extends Number and A, resolving T
                // to the caller's variable A first can impose X <: A.
                // Resolve the bounded factory before joining both inputs.
                if let Some((child, Bound::Upper, Bound::Upper)) = solved.failure
                    && child >= self.vars.len()
                    && attempt.vars.iter_from(self.vars.len()).all(|v| v.lower.is_empty())
                    && let Some(i) = params.last().and_then(ivar)
                    && attempt.vars[i].declared_upper_count == 1
                    && matches!(attempt.vars[i].upper.first(), Some(Type::Object(_)))
                    && attempt.vars[i].eq.is_empty()
                    && (attempt.vars[i].lower.iter().all(|t| ivar(t).is_some() || matches!(t, Type::Variable(..) | Type::Null))
                        || matches!(method.ret, Type::Array(..)) && is_object(&attempt.vars[i].upper[0])
                            && attempt.vars[child].declared_upper_count == 1
                            && matches!(attempt.vars[child].upper.first(), Some(Type::Object(_)))
                            // Resolving the factory independently can discard
                            // an interface bound from a competing overload.
                            && !method.competing_overload)
                    && varargs_prefix(&attempt, &params, i, None).is_some_and(|(start, _)| params.len() - start >= 2)
                    && args.iter().all(|arg| !matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                        || variable_branch(ctx, arg).is_some())
                    && attempt.vars[i].lower.iter().any(|t| matches!(t, Type::Variable(name, _)
                        if !name.starts_with(crate::syntax::FRESH_VARIABLE)) && proper(t))
                    && attempt.vars[i].lower.iter().any(|t| ivar(t) == Some(child))
                {
                    return attempt.clone().solve_all(true);
                }
                // A diagnostic trace delays incorporating X extends T. If an
                // unbounded nested result acquired conflicting upper bounds,
                // retry with the capture constraining T propagated to X.
                let own = self.vars.len();
                if attempt.trace.is_some()
                    && let Some((i, Bound::Upper, Bound::Upper)) = solved.failure
                    && i >= own
                    && let child = &attempt.vars[i]
                    && child.upper.iter().take(child.declared_upper_count).all(is_object)
                    && !expand
                    && child.upper.iter().any(|u| matches!(u, Type::Capture(_))
                        && child.upper.iter().all(|v| ivar(v).is_some() || proper(v) && attempt.assignable(u, v)))
                {
                    let mut retry = attempt.clone();
                    retry.incorporate_declared(0..own)?;
                    return retry.solve();
                }
                None
            });
            if attempt.trace.is_some() && attempt.vars.len() > self.vars.len()
                && values.as_ref().is_none_or(|values| values.iter().skip(self.vars.len())
                    .any(|t| matches!(t, Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))))
                && let Some((reason, plain)) = args.iter().zip(&params).find_map(|(arg, param)| {
                    let lambda = explicit_lambda(arg);
                    if !(lambda || matches!(arg, Expr::MethodReference(..))) || !pertinent(ctx, arg, param) {
                        return None;
                    }
                    let (_, inputs, _) = ctx.functional_signature(param).ok()?;
                    input_variables(&inputs).into_iter().find_map(|i| {
                        if lambda && !attempt.vars[i].eq.iter().any(proper) {
                            return None;
                        }
                        let (reason, variable, lower) =
                            attempt.callback_input_failure(i, self.vars.len(), values.as_deref(), lambda)?;
                        let actual = attempt.origins.as_ref().and_then(|_| {
                            if !lambda || lower.is_some() { return None; }
                            args.iter().enumerate().find_map(|(at, arg)| {
                                let ty = ctx.diagnostic_standalone_type(arg)?;
                                matches!(&ty, Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
                                    .then_some((at, ty))
                            })
                        });
                        Some((reason, attempt.plain_reference_bounds(variable, lower.as_ref(), &params, actual)))
                    })
                })
            {
                rejection = Rejection { reason: Some(reason), plain, unsolvable: true, uninferred_conflict: false };
                continue;
            }
            if values.is_some() {
                return Some(Ok((attempt, params, expand)));
            }
            let mut node = attempt;
            if !node.deferred.is_empty() {
                node = self.clone();
                node.overload_phase = true;
                lift(&mut node);
                if widen { node.add_eq(0, object()).ok()?; }
            }
            node.uninferred_nodes = true;
            // Solving can add a concrete upper bound from a sibling
            // argument. Retain the original link to the outer formal so
            // that a conflict there is an applicability failure, without
            // blaming an independently constrained nested invocation.
            let own = self.vars.len();
            // In id(array(factory())), a recursive X <: A <: U inherits
            // A's declared bound. It belongs to the nested call, not to
            // the target of the enclosing invocation. Retry the entire
            // node with fresh variables before dropping the candidate.
            let array_input = !expand && own == 1
                && matches!(params.as_slice(), [Type::Array(t, _)] if ivar(t) == Some(0))
                && node.vars[0].upper.iter().all(is_object);
            let inherited = |i: usize, v: &Var| array_input && v.recursive_upper(i)
                && v.lower.is_empty() && v.eq.is_empty()
                && v.upper.iter().skip(v.declared_upper_count).all(|b|
                    !proper(b) || is_object(b) || v.upper.iter().filter_map(ivar).any(|p| {
                        let parent = &node.vars[p];
                        p >= own && parent.upper.iter().take(parent.declared_upper_count).any(|t| t == b)
                    }));
            let linked: Vec<_> = node.vars.iter_from(own).enumerate()
                .filter(|(i, v)| {
                    (!v.has_upper_target() || inherited(own + *i, v))
                        && !v.upper.iter().take(v.declared_upper_count).any(|t| ivar(t).is_some())
                        && v.upper.iter().skip(v.declared_upper_count)
                            .any(|t| ivar(t).is_some_and(|i| i < own))
                })
                .map(|(i, _)| own + i)
                .collect();
            if linked.iter().any(|&i| node.vars[i].has_upper_target()) {
                node.uninferred_nodes = false;
                node.fresh_prefix = Some(super::fresh_prefix(""));
            }
            let clean = node.failure.is_none();
            // javac instantiates the whole node of a recursive bound that has no solution.
            let mut strict = node.clone();
            strict.strict_nodes = true;
            let failed_solve = node.solve().is_none();
            let solvable = clean && (!failed_solve || strict.solve().is_some());
            let lifted = clean && failed_solve
                && matches!(node.failure, Some((i, Bound::Upper, Bound::Upper)) if linked.contains(&i));
            let failed = if node.uninferred_upper || lifted { &node } else { &solved };
            if failed.failure.is_none() && own == 1 && !expand
                && let Some(conflict) = failed.array_upper_conflict(&params, args)
            {
                rejection = conflict;
                continue;
            }
            rejection = Rejection {
                reason: if solvable { None } else { failed.failure_message() },
                plain: None,
                unsolvable: node.uninferred_upper || lifted || node.uninferred_failure.is_some()
                    || !solvable && failed.uninferred_lower.is_some(),
                uninferred_conflict: !solvable
                    && (failed.uninferred_lower.is_some() || node.uninferred_failure.is_some()),
            };
        }
        Some(Err(rejection))
    }
}

enum FactoryUse {
    Direct,
    Recursive,
    Forwarded,
}

// A proper parameter cannot contribute inference bounds to a
// factory's independent return variable. Calls with that shape
// can be checked like a factory with no arguments.
fn fixed_factory(ctx: &Context<'_, '_>, part: &Expr, usage: FactoryUse) -> bool {
    let recursive = matches!(usage, FactoryUse::Recursive);
    let Expr::Call(None, call, a, None, _) = part else { return false; };
    if !(recursive && a.is_empty())
        && !matches!(a.as_slice(), [Expr::Int(_) | Expr::String(_) | Expr::Null])
        && !matches!(a.as_slice(), [Expr::Call(None, _, args, None, _)] if args.is_empty())
    {
        return false;
    }
    let Some((site, methods)) = invoked_methods(ctx, None, call, a) else { return false; };
    let [method] = methods.as_slice() else { return false };
    if !a.is_empty() && method.flags & VARARGS != 0 { return false; }
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, site.as_ref(), method) else { return false };
    if ivar(&sig.result) != Some(0) || solver.vars.len() != 1
        || !a.is_empty() && !sig.params.iter().all(proper)
    {
        return false;
    }
    let result = &solver.vars[0];
    // With a separate output variable in the forwarding call, a
    // proper class bound can stay local to its input.
    if matches!(usage, FactoryUse::Forwarded) && !matches!(a.as_slice(), [Expr::Null])
        && result.upper.iter().all(proper)
    {
        return true;
    }
    (!recursive || result.recursive_upper(0)) && result.upper.iter().all(|ty| {
        !recursive && is_object(ty) || ty.declared_name().and_then(|n| ctx.classes.get(n).ok())
            .is_some_and(|c| c.flags & INTERFACE != 0)
    })
}

// When inferring without a target, keep the same callback descriptor
// as the unbounded Object candidate. Otherwise a forwarded factory
// may be inferred against the recursive input before U is widened.
pub(in crate::compile) fn inferred_parent_target(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>, args: &[Expr],
) -> Option<Type> {
    if matches!(args, [Expr::Null | Expr::Call(..), _, Expr::Lambda(_)])
        && let Some(formal) = unconstrained_callback_target(ctx, method, receiver, args, &object(), false)
    {
        return Some(formal);
    }
    let [first, Expr::Call(_, _, middle, None, _), Expr::Lambda(l)] = args else { return None; };
    let free = ctx.free_callback_site.is_some() && ctx.call_parens.last().copied().flatten() == ctx.free_callback_site;
    if !(matches!(first, Expr::Null)
        || matches!(first, Expr::Call(_, _, prefix, None, _) if matches!(prefix.as_slice(), [] | [Expr::Null])))
        || !matches!(middle.as_slice(), [] | [Expr::Null]) || l.params.len() != 1 || !l.explicit_types.is_empty()
        || ctx.generic_overload || method.fixed_parameters || !method.generic() || method.flags & VARARGS != 0
    {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    if free || repeated_callback_input(ctx, &solver, &sig, first) {
        return forwarded_parent_target(ctx, &solver, &sig, args, first, l, ParentCheck::Free);
    }
    let check = if ctx.generic_parent { ParentCheck::Forwarded } else { ParentCheck::Target };
    forwarded_parent_target(ctx, &solver, &sig, args, first, l, check)
}

fn forwarded_parent_target(
    ctx: &Context<'_, '_>, solver: &Solver<'_, '_, '_>, sig: &MethodType,
    args: &[Expr], first: &Expr, lambda: &Lambda, check: ParentCheck,
) -> Option<Type> {
    if !matches!(args[1], Expr::Call(..) | Expr::Null)
        || solver.vars.len() <= 3 && !matches!(check, ParentCheck::Free)
    {
        return None;
    }
    let results = specificity::lambda_results(lambda);
    let [result] = results.as_slice() else { return None; };
    let first = if matches!(check, ParentCheck::Free) && repeated_callback_input(ctx, solver, sig, first) {
        &args[1]
    } else {
        parent_callback_variables(ctx, solver, sig, args)?;
        first
    };
    // A null sibling contributes no lower bound. When the input and
    // sole non-null result are independent recursive factories, neither
    // fixes the other to its fresh type. Both can use the Object target.
    if !simple_parent_result(ctx, lambda, result, first, check) {
        // An enclosing generic call can still narrow this intermediate result.
        if ctx.generic_parent { return None; }
        if !isolated_callback(lambda, result) { return None; }
        let output = sole_non_null_result(result)?;
        let input = factory_variable(ctx, first, FactoryPosition::FreeInput)?;
        let output = factory_variable(ctx, output, FactoryPosition::LinkedResult)?;
        if !input.vars[0].recursive_upper(0) || !output.vars[0].recursive_upper(0) {
            return None;
        }
    }
    Some(substitute(sig.params.last()?, &vec![Some(object()); solver.vars.len()]))
}

// For <T,U extends T,V extends U> V link(T, U, Function<U,V>),
// null supplies no lower bound on U. A lambda returning f(factory())
// independently of its parameter can use the joint invocation target.
// The standalone type of the first argument can be too narrow for U.
pub(in crate::compile) fn linked_callback_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
) -> Option<std::result::Result<Type, ForwardConflict>> {
    // In call(low(x), f), the standalone type of low(x) can make
    // every input of f look like the target of call. Infer the two
    // invocations together before committing to that narrower type.
    // A factory with a proper upper bound can likewise narrow both
    // inputs of a binary callback before its return target is known.
    if let [first @ Expr::Call(..), callback @ Expr::Lambda(lambda)] = args
        && method.flags & VARARGS == 0
        && implicit_lambda(callback)
        && (dependent_factory_result(ctx, first, false)
            || lambda.params.len() == 2
                && single_variable_factory(ctx, first).is_some_and(|f| f.vars[0].upper.iter().all(proper)))
        && !ctx.has_nested_callback(first)
        && !specificity::lambda_results(lambda).iter().any(|r| ctx.has_nested_callback(r))
        && let Some(formal) = joint_argument_target(ctx, method, receiver, args, target, 1, false)
    {
        return Some(Ok(formal));
    }
    linked_target(ctx, method, receiver, args, target, false)
}

fn value_or_allocation(expr: &Expr, param: &str) -> bool {
    match expr {
        Expr::Boolean(_) | Expr::Int(_) | Expr::Long(_) | Expr::Double(_)
        | Expr::Float(_) | Expr::Char(_) | Expr::String(_) | Expr::New(..) => true,
        Expr::Conditional(test, a, b, _) => isolated_condition(test, param)
            && (matches!(**a, Expr::Null) || value_or_allocation(a, param))
            && (matches!(**b, Expr::Null) || value_or_allocation(b, param)),
        _ => false,
    }
}

// With unconstrained inputs, the invocation target applies only to V.
// A callback V -> U contributes a lower bound to U. Its return type
// can still be Object when V has a more specific target.
pub(super) fn unconstrained_callback_target(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>,
    args: &[Expr], target: &Type, forwarded: bool,
) -> Option<Type> {
    if let [first, Expr::Call(..) | Expr::Null, Expr::Lambda(l)] = args
        && target.reference() && proper(target)
        && method.generic() && !method.fixed_parameters && method.flags & VARARGS == 0
        && l.params.len() == 1 && l.explicit_types.is_empty()
        && (matches!(first, Expr::Null) || unconstrained_chain_input(ctx, first))
        && let [body] = specificity::lambda_results(l).as_slice()
        && (value_or_allocation(body, &l.params[0])
            || isolated_callback(l, body) && matches!(sole_non_null_result(body), Some(Expr::Call(..))))
    {
        let mut solver = Solver::new(ctx.classes);
        let sig = solver.method_type(method.owner, receiver, method)?;
        if let Some((_, mid, r)) = parent_callback_variables(ctx, &solver, &sig, args)
            // With two T inputs, an intervening generic invocation
            // can fix U before the target reaches V.
            && (solver.vars.len() == 3 || is_object(target)
                || matches!(args[1], Expr::Call(..)) && ivar(&sig.params[1]) == Some(mid)
                || !forwarded && !(ctx.generic_parent && ctx.generic_overload))
        {
            let mut values = vec![Some(object()); solver.vars.len()];
            values[r] = Some(target.clone());
            return Some(substitute(sig.params.last()?, &values));
        }
    }
    None
}

// An identity invocation forwards the target to its only non-null
// argument. A second contributing argument would add its own bounds.
pub(super) fn unconstrained_callback_site<'e>(
    ctx: &Context<'_, '_>, method: &calls::Candidate<'_>, receiver: Option<&Type>,
    args: &'e [Expr], target: &Type,
) -> Option<(&'e Expr, Type)> {
    if let [_, _, callback @ Expr::Lambda(_)] = args {
        return Some((callback, unconstrained_callback_target(ctx, method, receiver, args, target, false)?));
    }
    forwarding_signature(ctx, receiver, method, args.len(), false)?;
    let mut input = args;
    loop {
        let mut arguments = input.iter().filter(|arg| !matches!(arg, Expr::Null));
        let Expr::Call(site, name, inner, None, _) = arguments.next()? else { return None };
        if arguments.next().is_some() { return None; }
        let (owner, candidates) = invoked_methods(ctx, site.as_deref(), name, inner)?;
        let [callee] = candidates.as_slice() else { return None };
        if let [_, _, callback @ Expr::Lambda(_)] = inner.as_slice() {
            let formal = unconstrained_callback_target(ctx, callee, owner.as_ref(), inner, target, true)?;
            return Some((callback, formal));
        }
        forwarding_signature(ctx, owner.as_ref(), callee, inner.len(), false)?;
        input = inner;
    }
}

fn linked_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    overload: bool,
) -> Option<std::result::Result<Type, ForwardConflict>> {
    if let Some(formal) = unconstrained_callback_target(ctx, method, receiver, args, target, false) {
        return Some(Ok(formal));
    }
    // An independent factory call constrains U, while the enclosing
    // return target constrains V. For V <: U <: T with a proper first
    // upper bound, both T and U can accommodate V and the fresh result.
    if let [first, _, Expr::Lambda(l)] = args
        && (matches!(first, Expr::Call(_, _, prefix, None, _) if matches!(prefix.as_slice(), [] | [Expr::Null]))
            || matches!(first, Expr::Null) && is_object(target))
        && l.params.len() == 1 && l.explicit_types.is_empty()
        && !ctx.generic_overload && !method.fixed_parameters && method.flags & VARARGS == 0
        && matches!(target, Type::Object(_) | Type::Parameterized(..) | Type::Array(..))
        && proper(target) && !target.contains_variable(&|_| true)
    {
        let mut solver = Solver::new(ctx.classes);
        let sig = solver.method_type(method.owner, receiver, method)?;
        let check = if ctx.free_callback_site.is_some() && ctx.call_parens.last().copied().flatten() == ctx.free_callback_site
            || is_object(target) && repeated_callback_input(ctx, &solver, &sig, first) {
            ParentCheck::Free
        } else { ParentCheck::Target };
        if is_object(target)
            && let Some(formal) = forwarded_parent_target(ctx, &solver, &sig, args, first, l, check)
        {
            return Some(Ok(formal));
        }
        if solver.vars.len() == 3 && is_object(target) && independent_parent_callback(ctx, &solver, &sig, args) {
            return Some(Ok(substitute(sig.params.last()?, &[Some(object()), Some(object()), Some(object())])));
        }
        if solver.vars.len() == 3
            && let LambdaBody::Value(body) = &l.body
            && matches!(&body.expr, Expr::Call(None, _, values, None, _) if values.is_empty())
            && let Some((_, _, r)) = parent_callback_variables(ctx, &solver, &sig, args)
            && single_variable_factory(ctx, first).is_some_and(|f| f.vars[0].upper.iter().all(proper))
            && recursive_factory(ctx, &body.expr).is_some()
        {
            let mut values = vec![Some(object()); solver.vars.len()];
            values[r] = Some(target.clone());
            return Some(Ok(substitute(sig.params.last()?, &values)));
        }
    }
    let (first_arg, lambda) = match args {
        [first, Expr::Lambda(lambda)] | [first, Expr::Null, Expr::Lambda(lambda)] => (first, lambda),
        _ => return None,
    };
    let numeric = matches!(first_arg, Expr::Int(_) | Expr::Long(_) | Expr::Float(_) | Expr::Double(_));
    if !matches!(first_arg, Expr::Call(_, _, a, None, _) if a.is_empty())
        && !(numeric && !is_object(target))
    {
        return None;
    }
    // When V precedes U, an interface can constrain V without
    // constraining T. Keep the common input wide when the callback
    // returns T, or forwards a parameter to V. Fixing T to the fresh
    // factory X can incorrectly reject even a nested callback.
    if !numeric && !ctx.generic_overload && method.flags & VARARGS == 0
        && args.len() == 2 && lambda.params.len() == 2 && lambda.explicit_types.is_empty()
        && let Type::Object(name) = target
        && plain_interface_target(ctx, name) && recursive_factory(ctx, first_arg).is_some()
    {
        let mut solver = Solver::new(ctx.classes);
        let sig = solver.method_type(method.owner, receiver, method)?;
        let [first, formal] = sig.params.as_slice() else { return None };
        let (_, inputs, output) = ctx.functional_signature(formal).ok()?;
        if solver.vars.len() == 3 && let Some(v) = ivar(&sig.result)
            && let Some(u) = solver.declared_parent(v) && v < u
            && let Some(t) = solver.declared_parent(u)
            && ivar(first) == Some(t) && solver.vars[t].upper.iter().all(is_object)
            && (forwards_to_parent(ctx, lambda, &inputs, &output, u, &sig.result)
                || inputs.iter().all(|p| p == first || ivar(p) == Some(u))
                    && (output == *first || output == sig.result && inputs.contains(first)
                        && forwarded_callback(ctx, lambda, &lambda.params)))
        {
            let mut values = vec![Some(object()); 3];
            values[v] = Some(target.clone());
            return Some(Ok(substitute(formal, &values)));
        }
    }
    // A proper input to the callback lets the result of id(low(x))
    // be checked against the selected interface instead of a fresh V.
    // A recursive first argument still needs joint bound resolution.
    if !numeric && !ctx.generic_overload && method.flags & VARARGS == 0
        && lambda.params.len() == 1 && lambda.explicit_types.is_empty()
        && let [body @ Expr::Call(None, _, nested, None, _)] = specificity::lambda_results(lambda).as_slice()
        && let [leaf @ Expr::Call(None, _, inner, None, _)] = nested.as_slice()
        && matches!(inner.as_slice(), [arg] if !matches!(arg, Expr::Call(..) | Expr::Null))
        && target.declared_name().is_some_and(|name| ctx.classes.get(name).is_ok_and(|c| c.flags & INTERFACE != 0))
        // Concrete type arguments may constrain an inherited generic
        // supertype of the operand. Arrays also need joint inference.
        && match target {
            Type::Object(n) => plain_interface_target(ctx, n),
            Type::Parameterized(_, a) => a.iter().all(Type::unbounded_wildcard),
            _ => false,
        }
        && identity_method(ctx, body)
        && forwarded_chain_result(ctx, leaf, ChainResult::Independent(&lambda.params[0]))
        && let Expr::Call(site, input, prefix, None, _) = first_arg
    {
        let (owner, methods) = invoked_methods(ctx, site.as_deref(), input, prefix)?;
        let [factory] = methods.as_slice() else { return None; };
        let mut from = Solver::new(ctx.classes);
        if factory.fixed_parameters || factory.raw_receiver || factory.flags & VARARGS != 0 {
            return None;
        }
        ivar(&from.method_type(factory.owner, owner.as_ref(), factory)?.result)?;
        if from.vars.iter().enumerate().any(|(i, v)| v.recursive_upper(i)) { return None; }
        let mut solver = Solver::new(ctx.classes);
        let sig = solver.method_type(method.owner, receiver, method)?;
        let formal = sig.params.last()?;
        let (_, inputs, output) = ctx.functional_signature(formal).ok()?;
        if solver.vars.len() == 3 && ivar(&sig.result) == Some(2) && sig.params.len() == args.len()
            && solver.declared_parent(2) == Some(1) && solver.declared_parent(1) == Some(0)
            && (args.len() == 2 || ivar(&sig.params[1]) == Some(1))
            && ivar(&sig.params[0]) == Some(0) && solver.vars[0].upper.iter().all(is_object)
            && matches!(inputs.as_slice(), [Type::Object(_)]) && output == sig.result
        {
            return Some(Ok(substitute(formal, &[Some(object()), Some(object()), Some(target.clone())])));
        }
    }
    // In <V extends U, U extends T, T>, V may be checked against
    // an unbounded wildcard interface before U and T are fixed. Avoid
    // imposing the standalone type of the first call on the callback.
    if let Type::Parameterized(name, types) = target {
        if args.len() != 3 || numeric || method.flags & VARARGS != 0
            || lambda.params.len() != 1 || !lambda.explicit_types.is_empty()
            || !types.iter().all(|t| *t == Type::Wildcard)
            || ctx.classes.get(name).ok()?.flags & INTERFACE == 0
        {
            return None;
        }
        let LambdaBody::Value(body) = &lambda.body else { return None };
        let leaf = sole_non_null_result(&body.expr)?;
        let Expr::Call(None, _, inner, None, _) = leaf else { return None };
        let [Expr::Call(None, factory, a, None, _)] = inner.as_slice() else { return None };
        if !a.is_empty() { return None; }
        let mut solver = Solver::new(ctx.classes);
        let sig = solver.method_type(method.owner, receiver, method)?;
        let (t, mid, r) = linked_variables(ctx, &solver, &sig)?;
        if solver.vars.len() != 3 || !(r < mid && mid < t) || !simple_branch_result(ctx, leaf) {
            return None;
        }
        if !forwarded_chain_result(ctx, leaf, ChainResult::Independent(&lambda.params[0])) {
            if !forwarded_chain_result(ctx, leaf, ChainResult::Nullary) { return None; }
            // An identity call preserves the factory's bounds. A
            // common generic supertype can constrain its arguments.
            let (_, methods) = invoked_methods(ctx, None, factory, a)?;
            let [first] = methods.as_slice() else { return None };
            let mut from = Solver::new(ctx.classes);
            let x = ivar(&from.method_type(first.owner, None, first)?.result)?;
            if from.vars.len() != 1 || !from.vars[x].upper.iter().all(|bound| {
                is_object(bound) || bound.declared_name().is_some_and(|parent| {
                    !ctx.classes.is_subtype(name, parent).unwrap_or(true)
                })
            }) {
                return None;
            }
        }
        let mut values = vec![Some(object()); 3];
        values[r] = Some(target.clone());
        return Some(Ok(substitute(sig.params.last()?, &values)));
    }
    let Type::Object(name) = target else { return None; };
    // The Object target adds no bound. A recursive factory result
    // can coexist with the lifted input, as can a fresh Y from
    // <X,Y extends X> Y low(X) when X is independent of the lambda.
    let mut seen = false;
    if !ctx.generic_overload && is_object(target) && !numeric && method.flags & VARARGS == 0
        && lambda.params.len() == 1 && lambda.explicit_types.is_empty()
        && specificity::lambda_results(lambda).iter().all(|expr| {
            specificity::all_results(expr, &mut |part| {
                if matches!(part, Expr::Null) { return true; }
                seen = true;
                fixed_factory(ctx, part, FactoryUse::Recursive)
                    || forwarded_chain_result(ctx, part, ChainResult::Detached)
            })
        }) && seen
        && let Expr::Call(qual, input, prefix, None, _) = first_arg
    {
        let mut solver = Solver::new(ctx.classes);
        let sig = solver.method_type(method.owner, receiver, method)?;
        let (t, mid, r) = linked_callback_variables(ctx, &solver, &sig)?;
        if sig.params.len() != args.len() || solver.vars.len() != 3 || !(t < mid && mid < r) {
            return None;
        }
        let formal = sig.params.last()?;
        let (site, methods) = invoked_methods(ctx, qual.as_deref(), input, prefix)?;
        let [first] = methods.as_slice() else { return None };
        let mut from = Solver::new(ctx.classes);
        let x = ivar(&from.method_type(first.owner, site.as_ref(), first)?.result)?;
        if from.vars.len() != 1 || !from.vars[x].recursive_upper(x) { return None; }
        return Some(Ok(substitute(formal, &[Some(object()), Some(object()), Some(object())])));
    }
    // In <T,U extends T,V extends U> V call(T, Function<T,V>),
    // the independent result f(factory()) can share the interface
    // target of the generic overload without constraining T to it.
    if args.len() == 2 && ctx.generic_overload && ctx.fixed_generic_argument
        && plain_interface_target(ctx, name)
        && lambda.params.len() == 1 && lambda.explicit_types.is_empty()
        && let LambdaBody::Value(body) = &lambda.body
        && let Some(expr) = sole_non_null_result(&body.expr)
        && matches!(expr, Expr::Call(_, _, inner, None, _) if inner.len() == 1)
        && forwarded_chain_result(ctx, expr, ChainResult::Nullary)
    {
        let mut solver = Solver::new(ctx.classes);
        let sig = solver.method_type(method.owner, receiver, method)?;
        let r = ivar(&sig.result)?;
        if r == 2 && solver.vars.len() == 3 && chain_callback(ctx, args, &solver, &sig, r)
            && solver.declared_parent(r) == Some(1) && solver.declared_parent(1) == Some(0)
            && solver.vars[0].upper.iter().all(is_object)
            && ctx.functional_signature(sig.params.last()?).is_ok_and(|(_, inputs, output)|
                matches!(inputs.as_slice(), [t] if ivar(t) == Some(0)) && output == sig.result)
        {
            let values = [Some(object()), Some(object()), Some(target.clone())];
            return Some(Ok(substitute(sig.params.last()?, &values)));
        }
    }
    if args.len() != 3 { return None; }
    let LambdaBody::Value(body) = &lambda.body else { return None; };
    let leaf = sole_non_null_result(&body.expr)?;
    let Expr::Call(None, call, values, None, _) = leaf else { return None; };
    if lambda.params.len() != 1 || !lambda.explicit_types.is_empty()
        || method.flags & VARARGS != 0
        || !(matches!(values.as_slice(), [Expr::Null])
            || matches!(values.as_slice(), [Expr::Call(None, _, a, None, _)] if a.is_empty()))
    {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    let (t, mid, r) = linked_variables(ctx, &solver, &sig)?;
    let formal = sig.params.last()?;
    let reversed = solver.vars.len() == 3 && r < mid && mid < t && plain_interface_target(ctx, name);
    if !reversed && !std::ptr::eq(leaf, &body.expr) { return None; }
    // A concrete or array result already constrains T. Only a lifted
    // result variable can be solved jointly with the callback here.
    let recursive_input = if let Expr::Call(receiver, name, args, None, _) = first_arg {
        let (site, methods) = invoked_methods(ctx, receiver.as_deref(), name, args)?;
        let [input] = methods.as_slice() else { return None; };
        let mut first = Solver::new(ctx.classes);
        let i = ivar(&first.method_type(input.owner, site.as_ref(), input)?.result)?;
        first.vars[i].recursive_upper(i)
    } else { false };
    if !is_object(target) {
        // Parameterized bounds on X in <X> X f(X) can constrain the
        // inner call independently, even when the enclosing target fits.
        let (site, methods) = invoked_methods(ctx, None, call, values)?;
        let [forward] = methods.as_slice() else { return None; };
        let mut probe = Solver::new(ctx.classes);
        let sig = probe.method_type(forward.owner, site.as_ref(), forward)?;
        let x = ivar(&sig.result)?;
        if sig.params.as_slice() != std::slice::from_ref(&sig.result)
            || !probe.vars[x].upper.iter().all(|ty| matches!(ty, Type::Object(_)))
        {
            return None;
        }
        // A raw target can constrain a forwarded result once a parent
        // is resolved. If V is resolved first, or the forwarding method
        // has additional proper bounds, retain ordinary inference.
        let raw = ctx.classes.get(name).ok()?.signature.as_deref().is_some_and(|s| s.starts_with('<'));
        if raw && r < t && r < mid
            || (raw || overload)
                && !probe.vars.iter().all(|v| v.upper.iter().all(|t| is_object(t) || ivar(t).is_some()))
        {
            return None;
        }
        // A proper first argument contributes a lower bound that can
        // conflict with Z extends Y extends X in the forwarding call.
        // Keep ordinary inference unless that input is itself lifted.
        if let Some(z) = (0..probe.vars.len()).find(|&i| {
            probe.declared_parent(i).and_then(|j| probe.declared_parent(j)) == Some(x)
        }) {
            if !probe.vars[x].upper.iter().all(is_object) { return None; }
            if numeric { return None; }
            // In W extends Z extends Y extends X, resolving Z before
            // W can conflict with the recursive input to X. Substituting
            // the outer target first would erase that dependency.
            let deeper = (0..probe.vars.len()).any(|w| {
                let Some(z) = probe.declared_parent(w) else { return false };
                z < w && probe.declared_parent(z).and_then(|y| probe.declared_parent(y)) == Some(x)
            });
            // An unrelated W also leaves the input unresolved, but a
            // compatible target (including unchecked conversion) can
            // still instantiate its recursive bound.
            let separate = (0..probe.vars.len())
                .any(|w| w != x && probe.vars[w].upper.iter().all(is_object));
            if (deeper || separate)
                && let [Expr::Call(None, leaf, a, None, _)] = values.as_slice()
                && let Some((_, leaves)) = invoked_methods(ctx, None, leaf, a)
                && let [leaf] = leaves.as_slice()
            {
                let mut solver = Solver::new(ctx.classes);
                if let Some(ty) = solver.method_type(leaf.owner, None, leaf)
                    && let Some(i) = ivar(&ty.result)
                    && solver.vars[i].recursive_upper(i)
                    && (deeper || solver.declared_conflict(i, target, &mut vec![None; solver.vars.len()], true))
                {
                    // With an independent variable and no recursive input,
                    // the failed instantiation is the middle of Z <: Y <: X.
                    // Preserve the fresh pair for reporting after selection.
                    if !recursive_input && separate && probe.vars.len() == 4
                        && matches!(&body.expr, Expr::Call(..))
                    {
                        let y = probe.declared_parent(z)?;
                        return Some(Err(ForwardConflict {
                            inferred: probe.vars[y].name.clone(),
                            child: probe.vars[z].name.clone(),
                        }));
                    }
                    return None;
                }
            }
        }
        if reversed && !numeric && simple_branch_result(ctx, leaf)
            && forwarded_chain_result(ctx, leaf, ChainResult::Nullary)
        {
            let mut values = vec![None; solver.vars.len()];
            values[t] = Some(object());
            values[mid] = Some(object());
            values[r] = Some(target.clone());
            return Some(Ok(substitute(formal, &values)));
        }
        if !std::ptr::eq(leaf, &body.expr) { return None; }
        return driver_argument_target(ctx, method, receiver, args, target, 2).map(Ok);
    }
    // An Object target adds no constraints. Use it throughout the
    // chain only when the inner call can forward its input unchanged.
    // A reversed declaration can still select a more specific overload
    // in ordinary inference, even with the same subtype constraints.
    if !(t < mid && mid < r) || !forwarded_chain_result(ctx, &body.expr, ChainResult::Nullary) {
        return None;
    }
    let mut values = vec![None; solver.vars.len()];
    for i in [t, mid, r] { values[i] = Some(object()); }
    let substituted = substitute(formal, &values);
    proper(&substituted).then_some(Ok(substituted))
}

// In <T,U extends T,V extends U> V call(T,Function<U,U>), the
// callback input and output constrain an intermediate variable. Do
// not fix it using the standalone type of the first invocation.
pub(in crate::compile) fn dependent_callback_input(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Expr],
) -> bool {
    let mut solver = Solver::new(ctx.classes);
    let Some(sig) = solver.method_type(method.owner, receiver, method) else { return false };
    let Some(mid) = ivar(&sig.result).and_then(|r| solver.declared_parent(r)) else { return false };
    solver.declared_parent(mid).is_some_and(|i| sig.params.first().and_then(ivar) == Some(i))
        && sig.params.get(prefix.len()).is_some_and(|p| {
            ctx.functional_signature(p).is_ok_and(|(_, inputs, output)| {
                ivar(&output) == Some(mid) && inputs.as_slice() == std::slice::from_ref(&output)
            })
        })
        && prefix.iter().zip(&sig.params).skip(1).all(|(arg, param)| {
            matches!(arg, Expr::Null)
                || ivar(param) == Some(mid) && unconstrained_chain_input(ctx, arg)
        })
}

// For <T,U extends T> U feed(T, Supplier<U>), the first argument can
// leave T dependent on a fresh X extends F<X>. If joint inference did
// not instantiate the supplier, try the selected overload's target for
// U before using the standalone type of the first argument.
pub(in crate::compile) fn supplier_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
) -> Option<Type> {
    let [Expr::Call(_, _, first, None, _), Expr::Lambda(l)] = args else { return None };
    if !first.is_empty() || !l.explicit_types.is_empty() || method.flags & VARARGS != 0
        || !matches!(target, Type::Object(_))
        || !is_object(target) && !l.params.is_empty()
        // A branch of an argument may see Object before its enclosing
        // overload is known. Only use the final target for this fallback.
        || is_object(target) && ctx.argument_call.is_some() && ctx.argument_selector.is_none()
    {
        return None;
    }
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(method.owner, receiver, method)?;
    let [input, formal] = sig.params.as_slice() else { return None };
    let (sam, mut inputs, output) = ctx.functional_signature(formal).ok()?;
    if inputs.len() != l.params.len() { return None; }
    let r = ivar(&output)?;
    // For V extends U and U -> U, the callback constrains U directly.
    if !l.params.is_empty() {
        if inputs.as_slice() != std::slice::from_ref(&output)
            || ivar(&sig.result).and_then(|i| solver.declared_parent(i)) != Some(r)
        {
            return None;
        }
    } else if output != sig.result {
        return None;
    }
    let parent = solver.declared_parent(r)?;
    if parent >= r || ivar(input) != Some(parent) || !solver.vars[parent].upper.iter().all(is_object)
        || solver.vars[r].declared_upper_count != 1
    {
        return None;
    }
    let first_result = solver.lifted_argument(ctx, &args[0], input)??;
    let x = ivar(&first_result)?;
    if !solver.vars[x].recursive_upper(x) {
        return None;
    }
    let start = solver.vars.len();
    if is_object(target) {
        // Replay the body with the proposed SAM inputs in scope, including
        // when a lambda parameter shadows a field of the enclosing class.
        inputs.fill(object());
        solver.lambda_results(ctx, l, &inputs, sam, &output)?;
        // Y extends X from low(X) also flows to U extends T. A fresh
        // T and a proper lower bound on X do not fix Y. Let both
        // inputs widen before checking the callback against Object.
        solver.shared_output(r, start, true, || false)?;
    } else {
        for e in specificity::lambda_results(l) {
            solver.branch_operands(ctx, e, &output)?;
        }
    }
    // An unbounded factory or a separate subtype Y in <X,Y extends X>
    // Y low(X) can take that target. An extra lower bound from a nested
    // call such as low(id(x)) still requires joint resolution.
    if solver.vars[r].lower.iter().any(proper) {
        return None;
    }
    let mut constrained = (start..solver.vars.len()).filter(|&i| !solver.vars[i].lower.is_empty());
    let input = constrained.next();
    if constrained.next().is_some() || input.is_some_and(|i| {
        let lower = &solver.vars[i].lower;
        lower.len() > 1 && !lower.iter().filter_map(ivar).any(|j| solver.declared_parent(j) == Some(i))
    }) {
        return None;
    }
    for i in start..solver.vars.len() {
        let var = &solver.vars[i];
        if let Some(p) = solver.declared_parent(i) {
            if !solver.separate_output(r, i) || solver.vars[p].upper.contains(&output)
                || input != Some(p)
            {
                return None;
            }
        } else if !var.upper.iter().take(var.declared_upper_count).all(is_object)
            && !(solver.separate_input(r, i, start)
                && (var.recursive_upper(i) || var.lower.is_empty() && var.eq.is_empty()))
        {
            return None;
        }
    }
    let formal = crate::syntax::map_inference(formal, &mut |i| (i as usize == r).then(|| target.clone()));
    if proper(&formal) && ctx.accepts_target(&args[1], &formal) { Some(formal) } else { None }
}

// A concrete input can fix T and U before checking a lambda that
// returns <X,Y extends X> Y low(X x). Choosing X from x first can
// conflict with V even though Y has no lower bounds. Recheck the
// lambda against the driver's proper formal, without guessing T.
pub(in crate::compile) fn proper_callback_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    prefix: &[Type],
) -> Option<Type> {
    let index = prefix.len();
    if method.flags & VARARGS == 0 && index + 1 == args.len()
        && matches!(&args[..index], [Expr::Call(..)] | [Expr::Call(..), Expr::Null])
        && implicit_lambda(&args[index])
    {
        // The standalone type of the first call may not fit the type
        // inferred jointly with the callback. Only replace the fallback
        // if the whole invocation solves, including deferred arguments.
        return joint_argument_target(ctx, method, receiver, args, target, index, false);
    }
    let first = prefix.first()?;
    if method.flags & VARARGS != 0 || index + 1 != args.len()
        || !matches!(&args[..index], [_] | [_, Expr::Null])
        || !implicit_lambda(&args[index])
        // Array and parameterized bounds can conflict independently
        // of the lambda (e.g. List<String> and Collection<? super Integer>).
        || !(first.numeric() || matches!(first, Type::Object(_) | Type::Null | Type::Boolean))
        || !target.direct_arguments().iter().all(Type::unbounded_wildcard)
        || matches!(&args[0], Expr::Call(..)) || poly_argument(ctx, &args[0])
    {
        return None;
    }
    let Expr::Lambda(lambda) = &args[index] else { return None };
    let results = specificity::lambda_results(lambda);
    let [result] = results.as_slice() else { return None };
    let Expr::Call(None, name, inner, None, _) = sole_non_null_result(result)? else { return None };
    let [arg] = inner.as_slice() else { return None };
    match arg {
        Expr::Call(_, _, a, None, _) if a.is_empty() => (),
        Expr::Call(..) => return None,
        _ if poly_argument(ctx, arg) => return None,
        _ => (),
    }
    let mut outer = Solver::new(ctx.classes);
    let sig = outer.method_type(method.owner, receiver, method)?;
    let r = ivar(&sig.result)?;
    let u = outer.declared_parent(r)?;
    let t = outer.declared_parent(u)?;
    let (_, inputs, output) = ctx.functional_signature(sig.params.last()?).ok()?;
    if outer.vars.len() != 3 || ivar(sig.params.first()?) != Some(t)
        || index == 2 && sig.params.get(1).and_then(ivar) != Some(u)
        || !outer.vars[t].upper.iter().all(is_object)
        || !matches!(inputs.as_slice(), [input] if ivar(input) == Some(t) || ivar(input) == Some(u))
        || output != sig.result
    {
        return None;
    }
    let (site, methods) = invoked_methods(ctx, None, name, inner)?;
    let [callee] = methods.as_slice() else { return None };
    let mut solver = Solver::new(ctx.classes);
    let sig = solver.method_type(callee.owner, site.as_ref(), callee)?;
    let x = ivar(sig.params.first()?)?;
    let y = ivar(&sig.result)?;
    if callee.flags & VARARGS != 0 || solver.vars.len() != 2 || x == y
        || !solver.vars[x].upper.iter().all(is_object)
        || !solver.vars[y].upper.iter().all(|b| is_object(b) || ivar(b) == Some(x))
    {
        return None;
    }
    // Different inherited instantiations of the same generic type
    // still require joint inference for the input and result.
    if outer.generic_supertypes(first).iter().any(|name| {
        outer.supertype(target, name).is_some_and(|t| outer.supertype(first, name).as_ref() != Some(&t))
    }) {
        return None;
    }
    let formal = driver_argument_target(ctx, method, receiver, args, target, index)?;
    ctx.accepts_target(&args[index], &formal).then_some(formal)
}

/// The formal of `args[index]` instantiated by the driver (JLS 18.5.2), or by the equality
/// bounds it reached when invocation type inference fails.
pub(in crate::compile) fn driver_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    index: usize,
) -> Option<Type> {
    joint_argument_target(ctx, method, receiver, args, target, index, true)
}

/// Whether `ty`, one of its bounds or its array element is raw.
pub(in crate::compile) fn mentions_raw(ctx: &Context<'_, '_>, ty: &Type) -> bool {
    let ty = array_leaf(ty);
    ty.intersection_bounds().unwrap_or(std::slice::from_ref(ty)).iter().any(|t| matches!(t, Type::Object(name)
        if ctx.classes.get(name).is_ok_and(|c| c.signature.as_deref().is_some_and(|s| s.starts_with('<')))))
}

/// The formal of `args[index]` where another argument has a raw type, which does not show the
/// type arguments that its other branches and the other arguments give.
pub(in crate::compile) fn raw_prefix_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Type> {
    if !method.generic() {
        return None;
    }
    let index = prefix.len();
    let typed = prefix.iter().zip(args).any(|(ty, arg)| {
        if poly(arg) {
            ctx.functional_signature(ty).is_ok_and(|(_, _, result)| mentions_raw(ctx, &result))
        } else {
            mentions_raw(ctx, ty)
        }
    });
    // The later arguments are not typed yet.
    let later = || implicit_lambda(&args[index]) && args[index + 1..].iter().any(|arg| {
        matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) || matches!(arg, Expr::Lambda(_)) && !implicit_lambda(arg)
    });
    let raw = if typed {
        RawArguments::Typed
    } else if later() {
        RawArguments::Applicable
    } else {
        return None;
    };
    joint_target(ctx, method, receiver, args, target, index, true, raw)
}

/// Whether a call with raw arguments has a joint target.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RawArguments {
    Rejected,
    /// Only if they make the call unchecked while it is being selected.
    Applicable,
    Typed,
}

fn joint_argument_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: &Type,
    index: usize,
    recover: bool,
) -> Option<Type> {
    joint_target(ctx, method, receiver, args, Some(target), index, recover, RawArguments::Rejected)
}

fn joint_target(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: Option<&Type>,
    index: usize,
    recover: bool,
    raw: RawArguments,
) -> Option<Type> {
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.proper_first = true;
    let MethodType { mut params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    if raw != RawArguments::Rejected && method.flags & VARARGS != 0 && args.last().is_some_and(poly) {
        calls::expand_varargs(&mut params, args.len())?;
    }
    let own = solver.vars.len();
    let (mut solver, params, _) = solver.applicability(ctx, method, &params, args)?.ok()?;
    if match raw {
        RawArguments::Rejected => solver.unchecked,
        RawArguments::Applicable => !solver.unchecked,
        RawArguments::Typed => false,
    } {
        return None;
    }
    solver.incorporate_declared(0..own)?;
    let formal = params.get(index)?;
    let partial = |solver: &Solver| recover.then(|| solver.instantiate(formal)).filter(proper);
    solver.prepare_callback_result(ctx, &result, 0);
    // javac erases an unchecked invocation before its target joins.
    let unchecked = || solver.unchecked || args.iter().zip(&params).any(|(arg, param)| {
        poly(arg) && !pertinent(ctx, arg, param) && solver.ready_unchecked_callback(ctx, arg, param)
    });
    let target = target.filter(|_| raw == RawArguments::Rejected || !unchecked());
    for (arg, param) in args.iter().zip(&params) {
        if poly(arg) && !pertinent(ctx, arg, param) {
            solver.deferred.push(Deferred::outer(arg, param));
        }
    }
    if let Some(target) = target {
        solver.settle_primitive_result(ctx, &result, target, 0);
        if solver.return_compatible(&result, target).is_err() {
            return partial(&solver);
        }
    }
    let nodes = std::mem::take(&mut solver.deferred);
    if !solver
        .reduce_nodes(ctx, nodes, &BranchScopes::default())
        .is_some_and(|failed| failed.is_empty())
    {
        return partial(&solver);
    }
    let reached = recover.then(|| solver.clone());
    match solver.solve() {
        Some(values) => {
            let formal = substitute(formal, &values.into_iter().map(Some).collect::<Vec<_>>());
            proper(&formal).then_some(formal)
        }
        None => partial(&reached?),
    }
}

/// Instantiations of the type parameters of one nested invocation, by name.
#[derive(Default)]
pub(in crate::compile) struct MergedVariables {
    values: Vec<(String, Type)>,
    /// The instantiations in the targets of lambdas and method references. javac determines
    /// these targets as soon as the first variable gives a value, and the last one prevails.
    callbacks: Vec<(String, Type)>,
    /// Before JDK 25 the parameters still mention the variables that the invocation dropped. These
    /// are their erasures.
    dropped: Vec<(String, Type)>,
}

impl MergedVariables {
    /// `ty`, an instantiation of the formal `declared`, as far as it decides the cast of `arg`.
    pub(in crate::compile) fn cast(&self, declared: &Type, ty: &Type, arg: &Expr) -> Type {
        if matches!(declared, Type::Variable(..) | Type::Array(..)) && !functional_branch(arg) && !poly(arg) {
            let ty = apply_merged(declared, ty, &self.values);
            return apply_merged(declared, &ty, &self.dropped);
        }
        self.apply(declared, ty, Some(arg))
    }

    /// `ty`, an instantiation of the formal `declared` of `arg`, or of the result without one.
    pub(in crate::compile) fn apply(&self, declared: &Type, ty: &Type, arg: Option<&Expr>) -> Type {
        let callback = arg.is_some_and(|arg| functional_branch(arg) || poly(arg));
        apply_merged(declared, ty, if callback { &self.callbacks } else { &self.values })
    }
}

/// javac propagates a nested invocation without the variables that another one stands for
/// (`InferenceContext.min`) and gives these the instantiation of that variable, also when their
/// own bounds allow a narrower one. Returns those that differ for each nested invocation, by its
/// arguments.
pub(in crate::compile) fn merged_instantiations(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    args: &[Expr],
    target: Option<&Type>,
) -> Option<Vec<(usize, MergedVariables)>> {
    let mut solver = Solver::new(ctx.classes);
    solver.jls = true;
    solver.infer_captures = true;
    solver.proper_first = true;
    solver.merges = Some(Box::default());
    solver.keep_object = true;
    let MethodType { params, result, .. } = solver.method_type(method.owner, receiver, method)?;
    let own = solver.vars.len();
    let (mut solver, params, _) = solver.applicability(ctx, method, &params, args)?.ok()?;
    if solver.unchecked {
        return None;
    }
    solver.incorporate_declared(0..own)?;
    if let Some(target) = target.filter(|t| **t != Type::Void && result != Type::Void) {
        solver.prepare_callback_result(ctx, &result, 0);
        solver.return_compatible(&result, target).ok()?;
    }
    let mut nodes = std::mem::take(&mut solver.deferred);
    for (arg, param) in args.iter().zip(&params) {
        if poly(arg) && !pertinent(ctx, arg, param) {
            nodes.push(Deferred::outer(arg, param));
        }
    }
    if !solver.reduce_nodes(ctx, nodes, &BranchScopes::default())?.is_empty() {
        return None;
    }
    let merges = solver.merges.take()?;
    if merges.kept.is_empty() && merges.own.is_empty() {
        return Some(merges.sites.into_iter().map(|(site, _)| (site, MergedVariables::default())).collect());
    }
    let mut joined = solver.clone();
    let values = solver.solve()?;
    let settled = |t: &Type| !matches!(t, Type::Capture(_)) && !t.contains_variable(&|v| {
        matches!(v, Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE))
    });
    let instantiations = |first: bool| {
        let mut stands_for: Vec<_> = (0..values.len()).collect();
        for &(dropped, kept) in &merges.kept {
            if !first || stands_for[dropped] == dropped {
                stands_for[dropped] = kept;
            }
        }
        (0..values.len()).map(|i| {
            let mut kept = i;
            while stands_for[kept] != kept {
                kept = stands_for[kept];
            }
            &values[kept]
        }).collect::<Vec<_>>()
    };
    let (mut first, mut last) = (instantiations(true), instantiations(false));
    // The other variables see these instantiations through their bounds.
    let changed = |i: &usize| last[*i] != &values[*i];
    for i in (0..values.len()).filter(changed) {
        joined.add_eq(i, last[i].clone()).ok()?;
    }
    let joined = if (0..values.len()).any(|i| changed(&i)) { joined.solve()? } else { vec![] };
    let dropped: HashSet<_> = merges.kept.iter().map(|&(dropped, _)| dropped).collect();
    for (i, value) in joined.iter().enumerate().filter(|(i, _)| !dropped.contains(i)) {
        first[i] = value;
        last[i] = value;
    }
    Some(merges.sites.into_iter().map(|(site, vars)| {
        let differs = |i: &usize| (*first[*i] != values[*i] || *last[*i] != values[*i])
            && settled(first[*i]) && settled(last[*i]);
        let named = |types: &[&Type]| -> Vec<_> {
            vars.clone().filter(differs)
                .map(|i| (solver.vars[i].name.clone(), types[i].clone()))
                .collect()
        };
        let dropped = merges.own.iter().filter(|i| ctx.classes.compiler_level < 25 && vars.contains(i))
            .map(|&i| (solver.vars[i].name.clone(), solver.declared_erasure(i)))
            .collect();
        (site, MergedVariables { values: named(&last), callbacks: named(&first), dropped })
    }).collect())
}

fn apply_merged(declared: &Type, ty: &Type, merged: &[(String, Type)]) -> Type {
    let apply = |a: &Type, b: &Type| Box::new(apply_merged(a, b, merged));
    match (declared, ty) {
        (Type::Variable(name, _), _) => merged.iter()
            .find(|(n, _)| n == name.as_ref())
            .map_or_else(|| ty.clone(), |(_, t)| t.clone()),
        (Type::Array(a, n), Type::Array(b, m)) if n == m => Type::Array(apply(a, b), m.clone()),
        (Type::Extends(a), Type::Extends(b)) => Type::Extends(apply(a, b)),
        (Type::Super(a), Type::Super(b)) => Type::Super(apply(a, b)),
        (Type::Parameterized(a, declared), Type::Parameterized(b, args))
            if a == b && declared.len() == args.len() =>
        {
            let args = declared.iter().zip(args).map(|(a, b)| apply_merged(a, b, merged));
            Type::Parameterized(b.clone(), args.collect())
        }
        _ => ty.clone(),
    }
}

/// The formal of `args[index]` after a failed inference: the bounds reached by applicability
/// inference, with a variable lacking proper equality or lower bounds left unknown.
pub(in crate::compile) fn recovery_argument_target(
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
            for var in attempt.vars.iter_mut() {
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
                    && solver.vars[a].upper
                        .iter().take(solver.vars[a].declared_upper_count)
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
/// The type of a qualified creation has the capture of its qualifier and is not captured again.
fn captured_by(t: &Type, arg: &Expr) -> bool {
    t.captures_from(arg)
        || matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
            && !specificity::all_results(arg, &mut |part| {
                matches!(part, Expr::MemberNew(..)) || !t.captures_from(part)
            })
}

/// The target of a call in a lambda body if the invocation the lambda is passed to was inferred with
/// captures of the call's own result. javac infers the two together and never checks the call against
/// those captures, which another inference of it cannot produce: it fits the wildcards instead.
pub(in crate::compile) fn own_capture_target(
    ctx: &Context<'_, '_>,
    call: &Expr,
    target: &Type,
) -> Option<Type> {
    fn own<'t>(t: &'t Type, call: &Expr) -> Option<&'t CapturedType> {
        match t {
            Type::Extends(b) | Type::Super(b) if !wildcard(b) => own(b, call),
            Type::Capture(c) if t.captures_from(call) => Some(c),
            Type::Intersection(bounds) => bounds.iter().find_map(|b| own(b, call)),
            _ => None,
        }
    }
    let Expr::Call(receiver, name, args, None, _) = call else { return None };
    let owner = &target.direct_arguments().iter().find_map(|t| own(t, call))?.owner;
    let mut restored = if target.declared_name() == Some(owner) {
        target.direct_arguments().to_vec()
    } else {
        // Give the arguments of a supertype to the parameters that they stand for.
        let declared = types::instance_type(ctx.classes, ctx.classes.get(owner).ok()?).ok()?;
        let inherited = types::as_super(ctx.classes, &declared, target.declared_name()?).ok()??;
        let position = |t| inherited.direct_arguments().iter().position(|p| p == t);
        declared.direct_arguments().iter()
            .map(|t| position(t).map_or(Type::Wildcard, |i| target.direct_arguments()[i].clone()))
            .collect()
    };
    for (i, arg) in restored.iter_mut().enumerate() {
        if let Some(c) = own(arg, call).filter(|c| c.index == i) {
            *arg = c.wildcard.clone();
        }
    }
    // A wildcard that the enclosing invocation equates with a type has no capture to restore.
    // `? super Object` fits where it was solved as `Object`.
    let (site, methods) = invoked_methods(ctx, receiver.as_deref(), name, args)?;
    methods.iter().any(|m| {
        Solver::new(ctx.classes).method_type(m.owner, site.as_ref(), m).is_some_and(|mt| {
            let declared = mt.result.direct_arguments();
            let top = |d: &Type, t: &Type| matches!(d, Type::Super(_)) && is_object(t);
            let fits = declared.len() == restored.len()
                && declared.iter().zip(&restored).all(|(d, t)| !wildcard(d) || wildcard(t) || top(d, t));
            for (_, t) in declared.iter().zip(&mut restored).filter(|(d, t)| fits && top(d, t)) {
                *t = object().lower_wildcard();
            }
            fits
        })
    }).then(|| match target {
        Type::Member(outer, _) => Type::Member(outer.clone(), Type::Parameterized(owner.as_str().into(), restored).into()),
        _ => Type::Parameterized(owner.as_str().into(), restored),
    })
}

/// Replaces the capture variables that capture conversion of `arg` introduced by
/// the wildcards they capture, so that `arg` can be typed against the result again.
/// The capture site of a method reference's return type, inside its qualifier's allocation.
pub(in crate::compile) fn reference_result_site(base: &Expr) -> CaptureSite {
    CaptureSite::part(base, std::mem::size_of::<Expr>() - 1)
}

pub(super) fn replace_types(t: &Type, pairs: &[(Type, Type)]) -> Type {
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
        Type::Array(e, _) => replace_types(e, pairs).array_of(1),
        Type::Extends(b) => Type::Extends(replace_types(b, pairs).into()),
        Type::Super(b) => Type::Super(replace_types(b, pairs).into()),
        _ => t.clone(),
    }
}

pub(in crate::compile) fn uncapture(t: &Type, arg: &Expr) -> Type {
    match t {
        // The type of a qualified diamond has the capture of its qualifier.
        _ if matches!(arg, Expr::MemberNew(..)) => t.clone(),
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
        Type::Array(e, _) => uncapture(e, arg).array_of(1),
        Type::Extends(b) => Type::Extends(uncapture(b, arg).into()),
        Type::Super(b) => Type::Super(uncapture(b, arg).into()),
        _ => t.clone(),
    }
}
