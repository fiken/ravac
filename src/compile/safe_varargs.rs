//! `@SafeVarargs` declaration checks (javac's `Check.checkVarargsMethodDecl`) and unsafe varargs
//! parameter use warnings (`Types.checkUnsafeVarargsConversion`).

use super::*;
use crate::lint::{Warning, WarningKind};

fn annotated(method: &Method) -> bool {
    method
        .annotations
        .iter()
        .any(|a| a.name == "java/lang/SafeVarargs")
}

/// javac's `isTrustMeAllowedOnMethod` for an annotated method.
pub(super) fn trusted(classes: &Classes<'_>, method: &Method) -> bool {
    let private = if classes.source_level >= 9 {
        PRIVATE
    } else {
        0
    };
    annotated(method)
        && method.flags & VARARGS != 0
        && (method.name == "<init>" || method.flags & (STATIC | FINAL | private) != 0)
}

fn element(method: &Method) -> Option<&Type> {
    match method.params.last() {
        Some((_, Type::Array(element, _))) if method.flags & VARARGS != 0 => Some(element),
        _ => None,
    }
}

/// Error for a misplaced annotation. A valid annotation on a reifiable parameter type produces
/// `varargs.redundant.trustme.anno` at `offset`.
pub(super) fn check_declaration(
    classes: &Classes<'_>,
    class: &Class,
    method: &Method,
    offset: usize,
) -> Option<String> {
    if !annotated(method) {
        return None;
    }
    let element = element(method);
    if !trusted(classes, method) {
        let hidden = types::hidden_parameters(class, method);
        let symbol = if method.name == "<init>" {
            let params: Vec<Type> = method.params[hidden..]
                .iter()
                .map(|(_, t)| t.clone())
                .collect();
            let name = classes.qualified_name(&class.name);
            crate::diagnostics::instantiated_method_symbol(classes, method, &name, &params)
        } else {
            crate::diagnostics::method_symbol(classes, method, &method.name)
        };
        let reason = match element {
            Some(_) if classes.source_level >= 9 => {
                format!("compiler.misc.varargs.trustme.on.virtual.varargs: {symbol}")
            }
            Some(_) => {
                format!("compiler.misc.varargs.trustme.on.virtual.varargs.final.only: {symbol}")
            }
            None => format!("compiler.misc.varargs.trustme.on.non.varargs.meth: {symbol}"),
        };
        return Some(format!(
            "compiler.err.varargs.invalid.trustme.anno: {}, ({reason})",
            classes.qualified_name("java/lang/SafeVarargs")
        ));
    }
    if let Some(element) = element.filter(|e| e.reifiable()) {
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::RedundantSafeVarargs(element.clone()),
        });
    }
    None
}

/// `@SafeVarargs` on a record component reaches its implicit accessor, which is never varargs.
pub(super) fn check_accessor(classes: &Classes<'_>, method: &Method) -> Option<(usize, String)> {
    if method.source_span.is_some() || !annotated(method) {
        return None;
    }
    let offset = method
        .annotations
        .iter()
        .find(|a| a.name == "java/lang/SafeVarargs")?
        .offset?;
    let symbol = crate::diagnostics::method_symbol(classes, method, &method.name);
    Some((
        offset,
        format!(
            "compiler.err.varargs.invalid.trustme.anno: {}, (compiler.misc.varargs.trustme.on.non.varargs.accessor: {symbol})",
            classes.qualified_name("java/lang/SafeVarargs")
        ),
    ))
}

fn mentions_variable(ty: &Type) -> bool {
    match ty {
        Type::Variable(..) | Type::Capture(_) => true,
        Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => mentions_variable(t),
        Type::Member(outer, inner) => mentions_variable(outer) || mentions_variable(inner),
        Type::Parameterized(_, args) | Type::Intersection(args) => {
            args.iter().any(mentions_variable)
        }
        _ => false,
    }
}

impl Context<'_, '_> {
    /// Varargs parameter name when the method being attributed has a valid `@SafeVarargs` and a
    /// non-reifiable parameter type (javac's `Check.method`).
    pub(super) fn trusted_parameter(&self) -> Option<&(String, Type)> {
        let method = self.lexical_method;
        if !self.pool.emitting || self.probing_types || !trusted(self.classes, method) {
            return None;
        }
        element(method)
            .filter(|e| !e.reifiable())
            .and(method.params.last())
    }

    /// Report `varargs.unsafe.use.varargs.param` when converting the varargs parameter itself to
    /// `to` at `offset`. `varargs_target` indicates an unchanged varargs parameter type.
    pub(super) fn warn_unsafe_varargs_use(
        &self,
        expr: &Expr,
        to: &Type,
        varargs_target: bool,
        offset: Option<usize>,
    ) {
        let Some((parameter, declared)) = self.trusted_parameter() else {
            return;
        };
        let Expr::Name(name, Some(site)) = expr else {
            return;
        };
        let unsafe_target = match to {
            Type::Array(..) => !varargs_target,
            Type::Object(_) | Type::Parameterized(..) | Type::Member(..) => true,
            _ => false,
        };
        if name == parameter
            && unsafe_target
            && self.locals.iter().any(|(n, _)| n == name)
            && self.convertible(declared, to, true).unwrap_or(false)
        {
            self.classes.warnings.borrow_mut().push(Warning {
                offset: offset.unwrap_or(*site),
                kind: WarningKind::UnsafeVarargsUse(name.clone()),
            });
        }
    }

    /// javac checks selected call arguments against instantiated parameter types. A substitution
    /// that changes the element type of a varargs parameter gives a plain array type.
    pub(super) fn warn_unsafe_varargs_arguments(
        &self,
        method: &Method,
        declared: &[Type],
        params: &[Type],
        expand: bool,
        args: &[Expr],
        positions: &[usize],
    ) {
        if self.trusted_parameter().is_none() {
            return;
        }
        let Some(last) = params.len().checked_sub(1) else {
            return;
        };
        let varargs = method.flags & VARARGS != 0;
        let formals = method.binary_signature.as_deref().and_then(crate::signature::formals);
        let own = |ty: &Type| {
            let Type::Variable(name, _) = ty else { return false };
            formals.as_ref().is_some_and(|(vars, _)| vars.iter().any(|(n, _)| *n == &**name))
        };
        for (index, arg) in args.iter().enumerate() {
            let param = &params[index.min(last)];
            let Some(declared) = declared.get(index.min(last)) else { continue };
            let replaced = mentions_variable(declared)
                && (declared != param || declared.contains_variable(&own));
            // A type variable instantiated to the argument's type keeps it.
            let kept = |declared: &Type| matches!(declared, Type::Variable(..));
            let (target, varargs_target) = match param {
                Type::Array(element, _) if expand && index >= last => (
                    &**element,
                    matches!(declared, Type::Array(e, _) if kept(e)),
                ),
                param => (param, varargs && index == last && !expand && !replaced || kept(declared)),
            };
            self.warn_unsafe_varargs_use(
                arg,
                target,
                varargs_target,
                positions.get(index).copied(),
            );
        }
    }
}
