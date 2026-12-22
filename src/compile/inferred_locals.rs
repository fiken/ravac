use super::*;
use crate::annotation::Value;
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
            Some(expr) if let Some(reason) = missing_target(self.classes, expr) => reason,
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
                if let Some(missing) = self.missing_class_path_argument(expr, &ty, true)? {
                    self.case_error(local.name_offset, BodyError::BadClass(missing))?;
                }
                self.coerce_erased_read(expr, &ty)?;
                // A value that already produced an error has javac's error type and produces no
                // further error.
                let erroneous = self.failed_since(&ty, failed) || self.erroneous_operation(expr);
                let reason = match ty {
                    _ if reported.get() || erroneous => None,
                    Type::Null => Some("local.cant.infer.null"),
                    Type::Void => Some("local.cant.infer.void"),
                    _ => {
                        let ty = self.captured_value(ty, expr);
                        // A standalone initializer has no target to constrain remaining evidence variables.
                        let local = crate::syntax::map_variables(
                            &types::upward(self.classes, ty),
                            &|name, upper| name.starts_with('#').then(|| upper.clone()),
                        );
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
        self.cant_infer(local.name_offset, &local.name, reason)?;
        self.code.op(0x01, 1);
        Ok((erroneous_local(), true))
    }

    /// javac's type of `expr` as a value of type `ty`.
    pub(super) fn captured_value(&self, ty: Type, expr: &Expr) -> Type {
        match (expr, &ty) {
            // Their arms are captured instead.
            (Expr::Conditional(..) | Expr::Switch(_), _) => ty,
            (_, Type::Parameterized(..) | Type::Member(..)) => {
                types::capture_value(self.classes, ty, expr)
            }
            _ => ty,
        }
    }

    pub(super) fn cant_infer(&mut self, offset: usize, name: &str, reason: &str) -> Result<()> {
        let message = |raw| {
            let reason = frag!(raw, &format!("compiler.misc.{reason}"));
            diag!(raw, "compiler.err.cant.infer.local.var.type", name, reason)
        };
        if self.probing_types {
            Ok(())
        } else if self.diagnostics.is_none() && self.pool.emitting {
            self.classes
                .plain_attr_error(offset, message(false), || message(true));
            Ok(())
        } else {
            self.case_error(offset, BodyError::MethodDeclaration(message(true)))
        }
    }

    /// An operator applied to an erroneous `var` local, or a conditional with one as its true arm,
    /// which has javac's error type.
    fn erroneous_operation(&self, expr: &Expr) -> bool {
        let operand = |operand: &Expr| {
            matches!(operand, Expr::Name(name, _) if self.erroneous_local(name))
                || self.erroneous_operation(operand)
        };
        match expr {
            Expr::Unary(_, value, _) => operand(value),
            Expr::Binary(lhs, _, rhs, ..)
            | Expr::Compare(lhs, _, rhs, _)
            | Expr::And(lhs, rhs, _)
            | Expr::Or(lhs, rhs, _) => operand(lhs) || operand(rhs),
            // `Attr.condType` takes the true arm's type when only the false arm is erroneous.
            Expr::Conditional(_, yes, ..) => operand(yes),
            _ => false,
        }
    }

    /// Whether `name` is a `var` local with an error type, suppressing cascading errors.
    pub(super) fn erroneous_local(&self, name: &str) -> bool {
        self.local_index(name)
            .is_some_and(|index| self.locals[index].1.is_error())
    }

    /// Whether `name` is the `var` local currently being inferred. The first reference produces
    /// javac's `local.self.ref`.
    pub(super) fn inferring_reference(&mut self, name: &str) -> Result<bool> {
        let Some(local) = self.inferring.clone().filter(|local| local.name == name) else {
            return Ok(false);
        };
        if !self.probing_types && !local.reported.replace(true) {
            self.cant_infer(local.offset, name, "local.self.ref")?;
        }
        Ok(true)
    }
}

/// Placeholder for javac's error type when inference for a `var` local fails.
fn erroneous_local() -> Type {
    Type::Object("java/lang/Object".into())
}

/// javac's `LocalInitScanner`: the last lambda, method reference or array initializer in an
/// initializer that needs a target outside casts, creations and calls.
pub(super) fn missing_target(classes: &Classes<'_>, expr: &Expr) -> Option<&'static str> {
    let mut scan = TargetScan {
        classes,
        needs_target: true,
        reason: None,
    };
    scan.expr(expr);
    scan.reason.map(|(_, reason)| reason)
}

struct TargetScan<'a, 'c> {
    classes: &'a Classes<'c>,
    needs_target: bool,
    /// The reason found last in source order, with its position.
    reason: Option<(usize, &'static str)>,
}

impl TargetScan<'_, '_> {
    fn without_target(&mut self, f: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.needs_target, false);
        f(self);
        self.needs_target = outer;
    }

    fn found(&mut self, offset: usize, reason: &'static str) {
        if self.needs_target && self.reason.is_none_or(|(last, _)| offset >= last) {
            self.reason = Some((offset, reason));
        }
    }

    fn exprs<'e>(&mut self, values: impl IntoIterator<Item = &'e Expr>) {
        for value in values {
            self.expr(value);
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Lambda(lambda) => self.found(lambda.offset, "local.lambda.missing.target"),
            Expr::MethodReference(_, _, offset, _) | Expr::ArrayConstructor(_, offset, _) => {
                self.found(*offset, "local.mref.missing.target")
            }
            Expr::ArrayInit(_, _, _, offset, false, _) => {
                self.found(*offset, "local.array.missing.target")
            }
            // `visitNewArray` scans neither the dimensions nor the elements, whose target is the
            // element type.
            Expr::ArrayInit(..) | Expr::NewArray(..) => {}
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
            | Expr::Increment(value, ..) => self.expr(value),
            Expr::Matches(value, pattern, _) => {
                self.expr(value);
                self.pattern(pattern);
            }
            Expr::InstanceOf(value, _, annotations, _) => {
                self.expr(value);
                self.annotations(annotations);
            }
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

    fn annotations(&mut self, annotations: &[Annotation]) {
        fn bare_array(annotation: &Annotation) -> bool {
            annotation.bare_array
                || annotation
                    .values
                    .iter()
                    .any(|(_, v)| matches!(v, Value::Annotation(nested) if bare_array(nested)))
        }
        for annotation in annotations.iter().filter(|a| bare_array(a)) {
            self.found(annotation.offset.unwrap_or(0), "local.array.missing.target");
        }
    }

    fn pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Bind(local, _) => self.annotations(&local.annotations),
            Pattern::Record(record) => record.components.iter().for_each(|p| self.pattern(p)),
        }
    }

    fn switch(&mut self, switch: &Switch) {
        self.expr(&switch.selector);
        for group in &switch.groups {
            for label in &group.labels {
                match label {
                    CaseLabel::Value { expr, .. } => self.expr(expr),
                    CaseLabel::Pattern(pattern, _) => self.pattern(pattern),
                    CaseLabel::Default(_) => {}
                }
            }
            if let Some((guard, _)) = &group.guard {
                self.expr(guard);
            }
            self.statements(&group.body);
        }
    }

    /// A local class of a switch expression's block, with its member classes. `found` orders the
    /// members by position.
    fn class(&mut self, class: &Class) {
        self.annotations(&class.annotations);
        for field in &class.fields {
            self.annotations(&field.annotations);
            self.exprs(field.initializer.as_ref().map(|value| &value.expr));
        }
        for block in &class.initializer_blocks {
            self.statements(&block.body);
        }
        for method in &class.methods {
            self.annotations(&method.annotations);
            for parameter in method.parameter_annotations.iter() {
                self.annotations(parameter);
            }
            self.statements(&method.body);
        }
        let classes = self.classes;
        let members = classes.local_hosts.get(class.name.as_str());
        for member in members.into_iter().flat_map(|host| &classes.local_groups[host]) {
            if member.member_name.is_some() && member.enclosing.as_deref() == Some(&class.name) {
                self.class(member);
            }
        }
    }

    fn statements(&mut self, statements: &[Statement]) {
        for statement in statements {
            match &statement.kind {
                Stmt::LocalClass(name) => {
                    if let Ok(class) = self.classes.get(name) {
                        self.class(class);
                    }
                }
                Stmt::Local(local, value) => {
                    self.annotations(&local.annotations);
                    self.exprs(value.as_ref().map(|v| &v.expr));
                }
                Stmt::Locals(body)
                | Stmt::Block(body, _)
                | Stmt::Labeled(_, _, body)
                | Stmt::StaticBlock(_, _, body)
                | Stmt::For(body) => self.statements(body),
                Stmt::InitStatic(_, value) => self.expr(&value.expr),
                Stmt::Eval(value) | Stmt::Throw(value) => self.expr(value),
                Stmt::Assert(condition, detail) => {
                    self.expr(condition);
                    self.exprs(detail);
                }
                Stmt::Synchronized(lock, body, _) => {
                    self.expr(lock);
                    self.statements(body);
                }
                Stmt::Try(body, catches, _) => {
                    self.statements(body);
                    for catch in catches {
                        for alternative in &catch.alternatives {
                            self.annotations(&alternative.annotations);
                        }
                        self.statements(&catch.body);
                    }
                }
                Stmt::Finally(body, cleanup, _) => {
                    self.statements(body);
                    self.statements(cleanup);
                }
                Stmt::Resource(local, value, body, _) => {
                    if let Some(local) = local {
                        self.annotations(&local.annotations);
                    }
                    self.expr(value);
                    self.statements(body);
                }
                Stmt::ForEach(local, iterable, body, _) => {
                    self.annotations(&local.annotations);
                    self.expr(&iterable.expr);
                    self.statements(body);
                }
                Stmt::Loop(condition, body, update, _) => {
                    self.exprs(condition);
                    self.statements(update);
                    self.statements(body);
                }
                Stmt::DoWhile(body, condition, _) => {
                    self.statements(body);
                    self.expr(condition);
                }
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
