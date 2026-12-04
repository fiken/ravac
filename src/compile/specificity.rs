use super::*;
use crate::signature::{formals, ty};

struct Descriptor {
    bounds: Vec<Vec<Type>>,
    params: Vec<Type>,
    result: Type,
}

impl Context<'_, '_> {
    fn comparison_descriptor(&self, target: &Type) -> Option<Descriptor> {
        let (sam, params, result) = self.functional_signature(target).ok()?;
        let Some((parameters, rest)) = sam.binary_signature.as_deref().and_then(formals) else {
            return Some(Descriptor {
                bounds: vec![],
                params,
                result,
            });
        };
        let (owner, _) = self
            .functional_method(self.object(target.clone()).ok()?)
            .ok()?;
        let projected =
            generics::as_super(self.classes, &Self::ground_target(target), &owner.name).ok()??;
        let mut vars = generics::bindings(self.classes, owner, &projected).ok()?;
        for (i, (name, _)) in parameters.iter().enumerate() {
            vars.insert(
                name,
                Type::Variable(
                    format!("#sam{i}"),
                    Type::Object("java/lang/Object".into()).into(),
                ),
            );
        }
        let bounds = parameters
            .iter()
            .map(|(_, list)| list.iter().map(|b| ty(&mut &**b, &vars)).collect())
            .collect::<Option<Vec<Vec<Type>>>>()?;
        for ((name, _), upper) in parameters.iter().zip(&bounds) {
            if let Some(Type::Variable(_, bound)) = vars.get_mut(name) {
                **bound = Type::from_bounds(upper.clone());
            }
        }
        let mut rest = rest.strip_prefix('(')?;
        let mut params = Vec::new();
        while !rest.starts_with(')') {
            params.push(ty(&mut rest, &vars)?);
        }
        Some(Descriptor {
            bounds,
            params,
            result: ty(&mut &rest[1..], &vars)?,
        })
    }

    pub(super) fn more_specific_for_args(
        &self,
        left: &[Type],
        right: &[Type],
        args: &[Expr],
    ) -> Result<bool> {
        for i in 0..left.len().max(right.len()) {
            let (Some(a), Some(b)) = (left.get(i).or(left.last()), right.get(i).or(right.last()))
            else {
                return Ok(false);
            };
            if !assignable(self.classes, a, b)?
                && !args
                    .get(i)
                    .is_some_and(|arg| self.functional_preference(a, b, arg))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn functional_preference(&self, left: &Type, right: &Type, arg: &Expr) -> bool {
        if let Expr::Conditional(_, yes, no, _) = arg {
            return self.functional_preference(left, right, yes)
                && self.functional_preference(left, right, no);
        }
        let exact_result = match arg {
            Expr::Lambda(l) if l.params.is_empty() || !l.explicit_types.is_empty() => None,
            Expr::MethodReference(base, name, _, _) => {
                match self.exact_reference_result(base, name) {
                    Some(t) => Some(t),
                    None => return false,
                }
            }
            Expr::ArrayConstructor(t, _) => Some(t.clone()),
            _ => return false,
        };
        let (Some(a), Some(b)) = (left.class_name(), right.class_name()) else {
            return false;
        };
        if self.classes.is_subtype(&a, &b).unwrap_or(true)
            || self.classes.is_subtype(&b, &a).unwrap_or(true)
        {
            return false;
        }
        let (Some(l), Some(r)) = (
            self.comparison_descriptor(left),
            self.comparison_descriptor(right),
        ) else {
            return false;
        };
        if l.bounds != r.bounds || l.params != r.params {
            return false;
        }
        let captured = generics::capture_conversion(self.classes, left.clone(), arg);
        let captured = if captured == *left {
            l
        } else {
            let Some(c) = self.comparison_descriptor(&captured) else {
                return false;
            };
            if c.bounds != l.bounds
                || !r
                    .params
                    .iter()
                    .zip(&c.params)
                    .all(|(s, t)| assignable(self.classes, s, t).unwrap_or(false))
            {
                return false;
            }
            c
        };
        if r.result == Type::Void {
            return true;
        }
        if captured.result == Type::Void {
            return false;
        }
        if let Some(t) = exact_result {
            if captured.result.reference() != r.result.reference() {
                return t.reference() == captured.result.reference();
            }
        } else if let Expr::Lambda(lambda) = arg {
            let mut returns = vec![];
            match &lambda.body {
                LambdaBody::Value(value) => returns.push(value.as_ref()),
                LambdaBody::Block(stmts) => return_expressions(stmts, &mut returns),
            }
            if !returns.is_empty()
                && (captured.result.reference() != r.result.reference()
                    || returns.iter().all(|e| {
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
                for (name, ty) in lambda.params.iter().zip(&captured.params) {
                    if probe.declare(name, ty).is_err() {
                        return false;
                    }
                }
                if captured.result.reference() != r.result.reference() {
                    return returns.iter().all(|e| {
                        probe
                            .invocation_expr(e, CallContext::Standalone)
                            .is_ok_and(|t| t.reference() == captured.result.reference())
                    });
                }
                if !assignable(self.classes, &captured.result, &r.result).unwrap_or(false) {
                    return returns
                        .iter()
                        .all(|e| probe.functional_preference(&captured.result, &r.result, e));
                }
            }
        }
        assignable(self.classes, &captured.result, &r.result).unwrap_or(false)
    }
}

pub(super) fn return_expressions<'a>(statements: &'a [Statement], out: &mut Vec<&'a Expr>) {
    for statement in statements {
        match &statement.kind {
            Stmt::Return(Some(value)) => out.push(&value.expr),
            Stmt::If(_, a, b) | Stmt::Finally(a, b, _) | Stmt::Loop(_, a, b, _) => {
                return_expressions(a, out);
                return_expressions(b, out);
            }
            Stmt::Try(body, catches) => {
                return_expressions(body, out);
                for c in catches {
                    return_expressions(&c.body, out);
                }
            }
            Stmt::Switch(s) => {
                for arm in &s.groups {
                    return_expressions(&arm.body, out);
                }
            }
            Stmt::Block(body)
            | Stmt::For(body)
            | Stmt::Synchronized(_, body)
            | Stmt::Labeled(_, _, body)
            | Stmt::ForEach(_, _, body)
            | Stmt::DoWhile(body, _)
            | Stmt::Resource(_, _, body, _) => return_expressions(body, out),
            _ => {}
        }
    }
}
