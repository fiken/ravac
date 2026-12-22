use super::infer::Solver;
use super::*;
use crate::signature::{Bindings, formals, resolve_parameters, ty};
use crate::syntax::map_variables;

struct Descriptor {
    variables: Vec<Type>,
    bounds: Vec<Vec<Type>>,
    params: Vec<Type>,
    result: Type,
}

impl Context<'_, '_> {
    fn comparison_descriptor(
        &self,
        target: &Type,
        variables: Option<&[Type]>,
    ) -> Option<Descriptor> {
        let (sam, params, result) = self.functional_signature(target).ok()?;
        let Some((parameters, rest)) = sam.binary_signature.as_deref().and_then(formals) else {
            return Some(Descriptor {
                variables: vec![],
                bounds: vec![],
                params,
                result,
            });
        };
        let (owner, _) = self
            .functional_method(self.object(target.clone()).ok()?, None)
            .ok()?;
        let projected = types::as_super(
            self.classes,
            self.ground_target(target).ok()?.as_ref(),
            &owner.name,
        )
        .ok()??;
        let mut vars = types::bindings(self.classes, owner, &projected).ok()?;
        let variables = match variables {
            Some(variables) if variables.len() != parameters.len() => return None,
            Some(variables) => variables.to_vec(),
            None => {
                let resolved =
                    resolve_parameters(&parameters, Bindings::default(), "#sam", &|name| {
                        vars.get(name).cloned()
                    })?;
                parameters
                    .iter()
                    .map(|(name, _)| resolved[name].clone())
                    .collect()
            }
        };
        vars.extend(
            parameters
                .iter()
                .zip(&variables)
                .map(|((name, _), var)| (*name, var.clone())),
        );
        let bounds = parameters
            .iter()
            .map(|(_, list)| {
                let mut bounds = list
                    .iter()
                    .map(|b| ty(&mut &**b, &vars))
                    .collect::<Option<Vec<_>>>()?;
                if bounds.len() > 1 {
                    bounds.retain(|bound| bound.declared_name() != Some("java/lang/Object"));
                }
                Some(bounds)
            })
            .collect::<Option<Vec<_>>>()?;
        let mut rest = rest.strip_prefix('(')?;
        let mut params = Vec::new();
        while !rest.starts_with(')') {
            params.push(ty(&mut rest, &vars)?);
        }
        Some(Descriptor {
            variables,
            bounds,
            params,
            result: ty(&mut &rest[1..], &vars)?,
        })
    }

    fn related_interfaces(&self, left: &Type, right: &Type) -> bool {
        if let Some(bounds) = left.intersection_bounds() {
            return bounds
                .iter()
                .filter(|t| t.declared_name() != Some("java/lang/Object"))
                .any(|t| self.related_interfaces(t, right));
        }
        if let Some(bounds) = right.intersection_bounds() {
            return bounds
                .iter()
                .filter(|t| t.declared_name() != Some("java/lang/Object"))
                .any(|t| self.related_interfaces(left, t));
        }
        let (Some(a), Some(b)) = (left.class_name(), right.class_name()) else {
            return true;
        };
        self.classes.is_subtype(&a, &b).unwrap_or(true)
            || self.classes.is_subtype(&b, &a).unwrap_or(true)
    }

    pub(super) fn functional_preference(
        &self,
        solver: &mut Solver<'_, '_, '_>,
        left: &Type,
        right: &Type,
        arg: &Expr,
    ) -> Option<bool> {
        if let Expr::Conditional(_, yes, no, _) = arg {
            return Some(
                self.functional_preference(solver, left, right, yes)?
                    && self.functional_preference(solver, left, right, no)?,
            );
        }
        let exact_result = match arg {
            Expr::Lambda(l) if l.params.is_empty() || !l.explicit_types.is_empty() => None,
            Expr::MethodReference(base, name, _, _) => {
                match self.exact_reference_result(base, name) {
                    Some(t) => Some(t),
                    None => return None,
                }
            }
            Expr::ArrayConstructor(t, _, ..) => Some(t.clone()),
            _ => return None,
        };
        if self.related_interfaces(left, right) {
            return None;
        }
        let l = self.comparison_descriptor(left, None)?;
        let r = self.comparison_descriptor(right, Some(&l.variables))?;
        let equal = |solver: &mut Solver<'_, '_, '_>, a: &Type, b: &Type| {
            (infer::proper(b) || !mentions_sam_parameter(a)) && solver.equal(a, b).is_ok()
        };
        if l.bounds.len() != r.bounds.len()
            || l.params.len() != r.params.len()
            || !l.bounds.iter().zip(&r.bounds).all(|(a, b)| {
                if a.len() != b.len() {
                    return false;
                }
                if a.len() <= 1 {
                    return a.iter().zip(b).all(|(a, b)| equal(solver, a, b));
                }
                a.iter().all(|x| {
                    b.iter()
                        .find(|y| x.declared_name() == y.declared_name())
                        .is_some_and(|y| equal(solver, x, y))
                })
            })
            || !l
                .params
                .iter()
                .zip(&r.params)
                .all(|(a, b)| equal(solver, a, b))
        {
            return Some(false);
        }
        let captured = types::capture_conversion(self.classes, left.clone(), arg);
        let captured = if captured == *left {
            l
        } else {
            let Some(c) = self.comparison_descriptor(&captured, Some(&l.variables)) else {
                return Some(false);
            };
            if c.bounds != l.bounds
                || !r
                    .params
                    .iter()
                    .zip(&c.params)
                    .all(|(s, t)| solver.subtype(s, t).is_ok())
            {
                return Some(false);
            }
            c
        };
        if !infer::proper(&r.result) && mentions_sam_parameter(&captured.result) {
            return Some(false);
        }
        if r.result == Type::Void {
            return Some(true);
        }
        if captured.result == Type::Void {
            return Some(false);
        }
        if let Some(t) = exact_result {
            if captured.result.reference() != r.result.reference() {
                return Some(t.reference() == captured.result.reference());
            }
        } else if let Expr::Lambda(lambda) = arg {
            // Each result, and whether it is in parentheses.
            let mut returns = vec![];
            match &lambda.body {
                LambdaBody::Value(value) => returns
                    .push((&value.expr, lambda.grouped_body.then_some(lambda.body_offset))),
                // javac's `LambdaReturnScanner` does not enter labeled statements.
                LambdaBody::Block(stmts) => visit_exits(
                    stmts,
                    &mut |value, grouped| returns.push((&value.expr, grouped)),
                    false,
                    false,
                ),
            }
            if !returns.is_empty()
                && (captured.result.reference() != r.result.reference()
                    || returns.iter().all(|(e, _)| {
                        matches!(
                            e,
                            Expr::Lambda(_)
                                | Expr::ArrayConstructor(..)
                                | Expr::MethodReference(..)
                        )
                    }))
            {
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                // The results are typed with the lambda's own parameter types (JLS 15.12.2.5).
                for (name, ty) in lambda.params.iter().zip(&lambda.explicit_types) {
                    if probe.declare(name, ty).is_err() {
                        return Some(false);
                    }
                }
                let scopes = match &lambda.body {
                    LambdaBody::Block(body)
                        if !matches!(body.as_slice(), [only] if matches!(only.kind, Stmt::Return { .. })) =>
                    {
                        let (sam, ..) = self.functional_signature(left).ok()?;
                        self.return_scopes(body, &lambda.explicit_types, lambda, sam)
                            .unwrap_or_default()
                    }
                    _ => infer::BranchScopes::default(),
                };
                if captured.result.reference() != r.result.reference() {
                    // javac: a poly expression is never a standalone primitive.
                    return Some(returns.iter().all(|&(e, grouped)| {
                        scopes.with_scope(&probe, e, |scope| {
                            let source = scope.class.source.as_ref();
                            let doubled = grouped
                                .is_some_and(|at| source.is_some_and(|s| s.grouped_read(at).is_some()));
                            let grouped = grouped.is_some();
                            let poly = doubled || match e {
                                Expr::Switch(_) => true,
                                // `ArgumentAttr` leaves the parentheses with a deferred type.
                                Expr::Call(_, _, _, None, _) if grouped => true,
                                Expr::Conditional(_, yes, no, _) => {
                                    grouped || !infer::standalone_conditional(scope, yes, no)
                                }
                                _ => false,
                            };
                            if poly {
                                return captured.result.reference();
                            }
                            scope
                                .type_probe(&mut Pool::default())
                                .invocation_expr(e, CallContext::standalone(e))
                                .is_ok_and(|t| t.reference() == captured.result.reference())
                        })
                    }));
                }
                if !self.related_interfaces(&captured.result, &r.result) {
                    return Some(returns.iter().all(|(e, _)| {
                        scopes
                            .with_scope(&probe, e, |scope| {
                                scope.functional_preference(solver, &captured.result, &r.result, e)
                            })
                            .unwrap_or(false)
                    }));
                }
            }
        }
        Some(solver.subtype(&captured.result, &r.result).is_ok())
    }
}

pub(super) fn simple_fallthrough(statements: &[Statement]) -> Option<bool> {
    let mut falls = true;
    for statement in statements {
        // Flow resumes at an unreachable statement when checking lambda compatibility.
        falls = match &statement.kind {
            Stmt::Empty => falls,
            Stmt::Return { value: Some(_), .. } | Stmt::Throw(_) => false,
            Stmt::If(_, a, b, _) => simple_fallthrough(a)? | simple_fallthrough(b)?,
            Stmt::Block(body, _) | Stmt::Synchronized(_, body, _) | Stmt::Resource(_, _, body, _) => {
                simple_fallthrough(body)?
            }
            Stmt::Try(body, catches, _) => {
                let mut any = simple_fallthrough(body)?;
                for handler in catches {
                    any |= simple_fallthrough(&handler.body)?;
                }
                any
            }
            Stmt::Finally(body, cleanup, _) => {
                simple_fallthrough(body)? & simple_fallthrough(cleanup)?
            }
            Stmt::Local(..)
            | Stmt::Locals(_)
            | Stmt::LocalClass(_)
            | Stmt::Assert(..)
            | Stmt::Assign(..)
            | Stmt::Eval(_) => true,
            _ => return None,
        };
    }
    Some(falls)
}

pub(super) fn return_expressions<'a>(statements: &'a [Statement], out: &mut Vec<&'a Expr>) {
    exit_expressions(statements, &mut |value, _| out.push(&value.expr), false);
}

pub(super) fn all_results<'e>(expr: &'e Expr, test: &mut impl FnMut(&'e Expr) -> bool) -> bool {
    match expr {
        Expr::Conditional(_, yes, no, _) => all_results(yes, test) && all_results(no, test),
        Expr::Switch(s) => switch_results(s)
            .into_iter()
            .all(|result| all_results(result, test)),
        _ => test(expr),
    }
}

/// The only result of a conditional or switch that is not `null`. Both have the same type, so a
/// capture of one is a capture of the other.
pub(crate) fn sole_result(expr: &Expr) -> &Expr {
    if !matches!(expr, Expr::Conditional(..) | Expr::Switch(_)) {
        return expr;
    }
    let mut sole = None;
    all_results(expr, &mut |part| matches!(part, Expr::Null) || sole.replace(part).is_none())
        .then_some(sole)
        .flatten()
        .unwrap_or(expr)
}

pub(super) fn lambda_results(lambda: &crate::syntax::Lambda) -> Vec<&Expr> {
    match &lambda.body {
        LambdaBody::Value(body) => vec![&body.expr],
        LambdaBody::Block(body) => {
            let mut out = vec![];
            return_expressions(body, &mut out);
            out
        }
    }
}

pub(super) fn switch_results(switch: &Switch) -> Vec<&Expr> {
    let mut out = vec![];
    for arm in &switch.groups {
        exit_expressions(&arm.body, &mut |value, _| out.push(&value.expr), true);
    }
    out
}

pub(super) fn exit_expressions<'a>(
    statements: &'a [Statement],
    out: &mut impl FnMut(&'a LocatedExpr, bool),
    yields: bool,
) {
    visit_exits(statements, &mut |value, at| out(value, at.is_some()), yields, true);
}

fn visit_exits<'a>(
    statements: &'a [Statement],
    out: &mut impl FnMut(&'a LocatedExpr, Option<usize>),
    yields: bool,
    labeled: bool,
) {
    for statement in statements {
        match &statement.kind {
            Stmt::Return {
                value: Some(value),
                parenthesized,
            } if !yields => out(value, *parenthesized),
            Stmt::Yield {
                value,
                parenthesized,
            } if yields => out(value, *parenthesized),
            Stmt::If(_, a, b, _) | Stmt::Finally(a, b, _) | Stmt::Loop(_, a, b, _) => {
                visit_exits(a, out, yields, labeled);
                visit_exits(b, out, yields, labeled);
            }
            Stmt::Try(body, catches, _) => {
                visit_exits(body, out, yields, labeled);
                for c in catches {
                    visit_exits(&c.body, out, yields, labeled);
                }
            }
            Stmt::Switch(s) => {
                for arm in &s.groups {
                    visit_exits(&arm.body, out, yields, labeled);
                }
            }
            Stmt::Block(body, _)
            | Stmt::For(body)
            | Stmt::Synchronized(_, body, _)
            | Stmt::ForEach(_, _, body, _)
            | Stmt::DoWhile(body, _, _)
            | Stmt::Resource(_, _, body, _) => visit_exits(body, out, yields, labeled),
            Stmt::Labeled(_, _, body) if labeled => visit_exits(body, out, yields, labeled),
            _ => {}
        }
    }
}

fn mentions_sam_parameter(t: &Type) -> bool {
    let found = std::cell::Cell::new(false);
    map_variables(t, &|name, _| {
        found.set(found.get() || name.starts_with("#sam"));
        None
    });
    found.get()
}
