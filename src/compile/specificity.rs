use super::*;
use crate::signature::{formals, ty};
use crate::syntax::map_variables;
use std::collections::HashMap;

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

    /// Whether `left` is more specific than `right` for `args` (JLS 15.12.2.5). When the method
    /// of `right` is generic, its type parameters are inferred from the comparison (JLS 18.5.4).
    pub(super) fn more_specific_for_args(
        &self,
        left: &[Type],
        right: &[Type],
        generic: Option<(Vec<String>, Vec<Type>)>,
        args: &[Expr],
    ) -> Result<bool> {
        let mut inferred = HashMap::new();
        let mut instantiated = vec![];
        for i in 0..left.len().max(right.len()) {
            let (Some(a), Some(b)) = (left.get(i).or(left.last()), right.get(i).or(right.last()))
            else {
                return Ok(false);
            };
            if assignable(self.classes, a, b)? {
                continue;
            }
            let Some(arg) = args.get(i) else {
                return Ok(false);
            };
            if self.functional_preference(a, b, arg) {
                continue;
            }
            let declared = generic
                .as_ref()
                .and_then(|(vars, params)| Some((vars, params.get(i)?)));
            let Some((vars, declared)) = declared else {
                return Ok(false);
            };
            let Some(right) = self.infer_functional(a, declared, vars, &mut inferred) else {
                return Ok(false);
            };
            if !self.functional_preference(a, &right, arg) {
                return Ok(false);
            }
            instantiated.push(i);
        }
        // The other parameters were compared without this instantiation.
        if let Some((vars, params)) = &generic
            && !instantiated.is_empty()
        {
            for (i, param) in params.iter().enumerate() {
                let mentions = std::cell::Cell::new(false);
                map_variables(param, &|name, _| {
                    mentions.set(mentions.get() || vars.iter().any(|v| v == name));
                    None
                });
                if !instantiated.contains(&i) && mentions.get() {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Instantiates the method type parameters `vars` in `declared` so that its function
    /// descriptor has the type parameters and parameter types of `left`'s.
    fn infer_functional(
        &self,
        left: &Type,
        declared: &Type,
        vars: &[String],
        inferred: &mut HashMap<String, Type>,
    ) -> Option<Type> {
        let l = self.comparison_descriptor(left)?;
        let r = self.comparison_descriptor(declared)?;
        if l.bounds.len() != r.bounds.len() || l.params.len() != r.params.len() {
            return None;
        }
        for (a, b) in l.bounds.iter().zip(&r.bounds) {
            if a.len() != b.len() {
                return None;
            }
            for (a, b) in a.iter().zip(b) {
                unify(b, a, vars, inferred)?;
            }
        }
        for (a, b) in l.params.iter().zip(&r.params) {
            unify(b, a, vars, inferred)?;
        }
        Some(map_variables(declared, &|name, _| {
            inferred.get(name).cloned()
        }))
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

    pub(super) fn functional_preference(&self, left: &Type, right: &Type, arg: &Expr) -> bool {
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
        if self.related_interfaces(left, right) {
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

/// The unbounded type parameter names and declared parameter types of a generic method.
/// Bounded type parameters are left alone, as their bounds are not checked.
pub(super) fn generic_parameters(
    method: &calls::Candidate<'_>,
) -> Option<(Vec<String>, Vec<Type>)> {
    let signature = method.binary_signature.as_deref()?;
    let (vars, _) = formals(signature)?;
    let (_, params) = crate::signature::warning_parameters(signature)?;
    let vars = vars
        .iter()
        .filter(|(_, bounds)| bounds.iter().all(|b| *b == "Ljava/lang/Object;"))
        .map(|(n, _)| (*n).to_owned())
        .collect();
    Some((vars, params))
}

/// Matches `pattern` against `actual`, binding the variables named in `vars`.
fn unify(
    pattern: &Type,
    actual: &Type,
    vars: &[String],
    inferred: &mut HashMap<String, Type>,
) -> Option<()> {
    match (pattern, actual) {
        (Type::Variable(name, _), _) if vars.contains(name) => match inferred.get(name) {
            Some(known) => (known == actual).then_some(()),
            // The descriptor's own type parameters are out of scope for the method's.
            None if mentions_sam_parameter(actual) => None,
            None => {
                inferred.insert(name.clone(), actual.clone());
                Some(())
            }
        },
        (Type::Parameterized(a, xs), Type::Parameterized(b, ys))
            if a == b && xs.len() == ys.len() =>
        {
            xs.iter()
                .zip(ys)
                .try_for_each(|(x, y)| unify(x, y, vars, inferred))
        }
        (Type::Array(x), Type::Array(y))
        | (Type::Extends(x), Type::Extends(y))
        | (Type::Super(x), Type::Super(y)) => unify(x, y, vars, inferred),
        (Type::Intersection(xs), Type::Intersection(ys)) if xs.len() == ys.len() => xs
            .iter()
            .zip(ys)
            .try_for_each(|(x, y)| unify(x, y, vars, inferred)),
        (Type::Variable(a, _), Type::Variable(b, _)) => (a == b).then_some(()),
        _ => (pattern == actual).then_some(()),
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
