//! `@SafeVarargs`: javacs `Check.checkVarargsMethodDecl` og advarselen for usikker bruk av
//! varargsparameteren (`Types.checkUnsafeVarargsConversion`).

use super::*;
use crate::lint::{Warning, WarningKind};

fn annotated(method: &Method) -> bool {
    method
        .annotations
        .iter()
        .any(|a| a.name == "java/lang/SafeVarargs")
}

/// javacs `isTrustMeAllowedOnMethod` for en annotert metode.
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
        Some((_, Type::Array(element))) if method.flags & VARARGS != 0 => Some(element),
        _ => None,
    }
}

/// Feilen for en annotasjon på feil sted. En gyldig annotasjon på en reifiserbar
/// parametertype gir advarselen `varargs.redundant.trustme.anno` ved `offset`.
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
        let hidden = generics::hidden_parameters(class, method);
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
            "compiler.err.varargs.invalid.trustme.anno: java.lang.SafeVarargs, ({reason})"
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

fn mentions_variable(ty: &Type) -> bool {
    match ty {
        Type::Variable(..) | Type::Capture(_) => true,
        Type::Array(t) | Type::Extends(t) | Type::Super(t) => mentions_variable(t),
        Type::Member(outer, inner) => mentions_variable(outer) || mentions_variable(inner),
        Type::Parameterized(_, args) | Type::Intersection(args) => {
            args.iter().any(mentions_variable)
        }
        _ => false,
    }
}

impl Context<'_, '_> {
    /// Navnet på varargsparameteren når metoden som attribueres, har en gyldig `@SafeVarargs`
    /// og en ikke-reifiserbar parametertype (javacs `Check.method`).
    pub(super) fn trusted_parameter(&self) -> Option<&(String, Type)> {
        let method = self.lexical_method;
        if !self.pool.emitting || self.probing_types || !trusted(self.classes, method) {
            return None;
        }
        element(method)
            .filter(|e| !e.reifiable())
            .and(method.params.last())
    }

    /// `varargs.unsafe.use.varargs.param` når varargsparameteren selv konverteres til `to`
    /// på `offset`. `varargs_target` er sant når målet er en uendret varargsparametertype.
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
            Type::Array(_) => !varargs_target,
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

    /// Argumentene i et valgt kall, som javac sjekker mot de instansierte parametertypene.
    /// Om en substituert parametertype fortsatt er varargstypen, avhenger av om javacs
    /// substitusjon lager en ny type; ravac advarer derfor bare mot parametre uten typevariabler.
    pub(super) fn warn_unsafe_varargs_arguments(
        &self,
        varargs: bool,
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
        for (index, arg) in args.iter().enumerate() {
            if declared.get(index.min(last)).is_none_or(mentions_variable) {
                continue;
            }
            let (target, varargs_target) = match &params[index.min(last)] {
                Type::Array(element) if expand && index >= last => (&**element, false),
                param => (param, varargs && index == last && !expand),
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
