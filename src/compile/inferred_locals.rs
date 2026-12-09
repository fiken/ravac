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
            Some(expr) if let Some(reason) = missing_target(expr) => reason,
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

/// javac's `LocalInitScanner`: the last lambda, method reference or array initializer in an
/// initializer that needs a target outside casts, instance creations and calls.
fn missing_target(expr: &Expr) -> Option<&'static str> {
    let mut scan = TargetScan {
        needs_target: true,
        reason: None,
    };
    scan.expr(expr);
    scan.reason
}

struct TargetScan {
    needs_target: bool,
    reason: Option<&'static str>,
}

impl TargetScan {
    fn without_target(&mut self, f: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.needs_target, false);
        f(self);
        self.needs_target = outer;
    }

    fn found(&mut self, reason: &'static str) {
        if self.needs_target {
            self.reason = Some(reason);
        }
    }

    fn exprs<'e>(&mut self, values: impl IntoIterator<Item = &'e Expr>) {
        for value in values {
            self.expr(value);
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Lambda(_) => self.found("local.lambda.missing.target"),
            Expr::MethodReference(..) | Expr::ArrayConstructor(..) => {
                self.found("local.mref.missing.target")
            }
            Expr::ArrayInit(_, _, _, _, false, _) => self.found("local.array.missing.target"),
            Expr::ArrayInit(_, values, ..) => self.exprs(values.iter()),
            Expr::ReferenceCast(_, value, ..) => self.without_target(|s| s.expr(value)),
            // A cast to a missing type, or javac's unscanned erroneous tree.
            Expr::Erroneous(..) => {}
            Expr::Call(receiver, _, args, ..) => self.without_target(|s| {
                s.exprs(receiver.as_deref());
                s.exprs(args.iter());
            }),
            Expr::New(_, args, ..)
            | Expr::Anonymous(_, args)
            | Expr::EnumNew(args)
            | Expr::ConstructorInvocation(_, args) => {
                self.without_target(|s| s.exprs(args.values.iter()))
            }
            Expr::MemberNew(base, new) => self.without_target(|s| {
                s.expr(base);
                s.exprs(new.args.values.iter());
            }),
            Expr::Switch(switch) => self.switch(switch),
            Expr::Conditional(c, y, n, _) => self.exprs([&**c, &**y, &**n]),
            Expr::TemplateLiteral(_, args) => self.exprs(args.iter()),
            Expr::TemplateProcessor { receiver, .. } => self.expr(receiver),
            Expr::Field(value, ..)
            | Expr::Unary(_, value, _)
            | Expr::Increment(value, ..)
            | Expr::InstanceOf(value, ..)
            | Expr::Matches(value, ..) => self.expr(value),
            Expr::NewArray(_, lengths, _) => self.exprs(lengths.iter().map(|n| &n.expr)),
            Expr::InvalidWrite(lhs, rhs, _) => {
                self.expr(lhs);
                self.exprs(rhs.as_deref());
            }
            Expr::Assign(lhs, rhs, _) => self.exprs([&**lhs, &rhs.expr]),
            Expr::Binary(lhs, _, rhs, ..)
            | Expr::Compound(lhs, _, rhs, _)
            | Expr::Index(lhs, rhs, _)
            | Expr::And(lhs, rhs, _)
            | Expr::Or(lhs, rhs, _)
            | Expr::Compare(lhs, _, rhs, _) => self.exprs([&**lhs, &**rhs]),
            _ => {}
        }
    }

    fn switch(&mut self, switch: &Switch) {
        self.expr(&switch.selector);
        for group in &switch.groups {
            if let Some((guard, _)) = &group.guard {
                self.expr(guard);
            }
            self.statements(&group.body);
        }
    }

    fn statements(&mut self, statements: &[Statement]) {
        for statement in statements {
            match &statement.kind {
                Stmt::Local(_, value) => self.exprs(value.as_ref().map(|v| &v.expr)),
                Stmt::Locals(locals) | Stmt::Block(locals) | Stmt::Labeled(_, _, locals) => {
                    self.statements(locals)
                }
                Stmt::Eval(value) | Stmt::Throw(value) => self.expr(value),
                Stmt::Yield { value, .. } => self.expr(&value.expr),
                Stmt::Return { value, .. } => self.exprs(value.as_ref().map(|v| &v.expr)),
                Stmt::Assign(target, value) => self.exprs([target, &value.expr]),
                Stmt::If(condition, yes, no, _) => {
                    self.expr(condition);
                    self.statements(yes);
                    self.statements(no);
                }
                Stmt::Switch(switch) => self.switch(switch),
                _ => {}
            }
        }
    }
}
