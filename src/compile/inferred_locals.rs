use super::*;
use std::cell::Cell;
use std::rc::Rc;

/// A `var` local whose type comes from the initializer currently being compiled.
#[derive(Clone)]
pub(super) struct InferredLocal {
    name: String,
    offset: usize,
    /// javac assigns the local an error type on the first self-reference and reports only that
    /// reference.
    reported: Rc<Cell<bool>>,
}

impl InferredLocal {
    pub(super) fn name(&self) -> &str {
        &self.name
    }
}

impl Context<'_, '_> {
    /// Type of a `var` local, with javac's `cant.infer.local.var.type` if inference fails.
    pub(super) fn inferred_local_type(
        &mut self,
        local: &LocalDecl,
        init: Option<&LocatedExpr>,
    ) -> Result<(Type, bool)> {
        let reason = match init.map(|init| &init.expr) {
            None => "local.missing.init",
            Some(Expr::Lambda(_)) => "local.lambda.missing.target",
            Some(Expr::MethodReference(..)) => "local.mref.missing.target",
            Some(Expr::ArrayInit(_, _, _, _, false, _)) => "local.array.missing.target",
            Some(expr) => {
                self.check_local_annotations(local, init)?;
                let reported = Rc::new(Cell::new(false));
                let outer = self.inferring.replace(InferredLocal {
                    name: local.name.clone(),
                    offset: local.name_offset,
                    reported: reported.clone(),
                });
                let failed = self.failed_value_site;
                let ty = self.invocation_expr(expr, CallContext::LocalInitializer);
                self.inferring = outer;
                let ty = ty?;
                self.coerce_erased_read(expr, &ty)?;
                // A value that already produced an error has javac's error type and produces no
                // further error.
                let erroneous = ty == Type::Null && self.failed_value_site != failed;
                let reason = match ty {
                    _ if reported.get() || erroneous => None,
                    Type::Null => Some("local.cant.infer.null"),
                    Type::Void => Some("local.cant.infer.void"),
                    _ => {
                        let local = ty.upward_projection().map_or(ty, |projected| {
                            // A standalone initializer has no target to constrain remaining evidence variables.
                            crate::syntax::map_variables(&projected, &|name, upper| {
                                name.starts_with('#').then(|| upper.clone())
                            })
                        });
                        return Ok((local, false));
                    }
                };
                if ty.width() > 0 {
                    self.code
                        .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
                }
                let Some(reason) = reason else {
                    self.code.op(0x01, 1);
                    return Ok((erroneous_local(), true));
                };
                reason
            }
        };
        if !self.probing_types {
            self.case_error(
                local.name_offset,
                BodyError::MethodDeclaration(format!(
                    "compiler.err.cant.infer.local.var.type: {}, (compiler.misc.{reason})",
                    local.name
                )),
            )?;
        }
        self.code.op(0x01, 1);
        Ok((erroneous_local(), true))
    }

    /// Whether `name` is a `var` local with an error type, suppressing cascading errors.
    pub(super) fn erroneous_local(&self, name: &str) -> bool {
        self.locals
            .iter()
            .rposition(|(n, _)| n == name)
            .is_some_and(|index| self.erroneous_locals.contains(&index))
    }

    /// Whether `name` is the `var` local currently being inferred. The first reference produces
    /// javac's `local.self.ref`.
    pub(super) fn inferring_reference(&mut self, name: &str) -> Result<bool> {
        let Some(local) = self.inferring.clone().filter(|local| local.name == name) else {
            return Ok(false);
        };
        if !self.probing_types && !local.reported.replace(true) {
            self.case_error(
                local.offset,
                BodyError::MethodDeclaration(format!(
                    "compiler.err.cant.infer.local.var.type: {name}, (compiler.misc.local.self.ref)"
                )),
            )?;
        }
        Ok(true)
    }
}

/// Placeholder for javac's error type when inference for a `var` local fails.
fn erroneous_local() -> Type {
    Type::Object("java/lang/Object".into())
}
