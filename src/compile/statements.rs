//! Statement code generation.

use super::*;

impl<'a, 'p> Context<'a, 'p> {
    pub(super) fn compile_statement_inner(&mut self, stmt: &Statement) -> Result<bool> {
        crate::check_stack();
        if self.code.alive() {
            self.source_line(self.statement_position(stmt));
        }
        match &stmt.kind {
            Stmt::LocalClass(binary) => {
                self.prepare_local_class(binary)?;
            }
            Stmt::Assert(condition, detail) => {
                // Lower.visitAssert skips constant true assertions, but their
                // condition and detail still need attribution and flow checks.
                let skip = self.folded_boolean(condition, None, false)? == Some(true);
                return self.pruned_branch(skip, |s| s.assert_statement(stmt, condition, detail));
            }
            Stmt::Resource(local, init, body, offset) => {
                let falls = self.resource(local.as_deref(), init, body, *offset)?;
                self.unchecked_try_escape(&[])?;
                return Ok(falls);
            }
            Stmt::Switch(s) => return self.switch_statement(s),
            Stmt::Yield {
                value: expr,
                parenthesized,
            } => return self.yield_statement(stmt, expr, *parenthesized),
            // `Lower.visitTry` drops an empty `finally` without catch clauses. With them, Gen
            // still covers the statement with a catch-all handler.
            Stmt::Finally(body, cleanup, site)
                if cleanup.is_empty()
                    && !matches!(body.as_slice(), [Statement {
                        kind: Stmt::Try(inner, _, _),
                        ..
                    }] if !inner.is_empty()) =>
            {
                let first_site = self.final_write_sites.len();
                self.protected_writes.push(Default::default());
                let falls = self.block_to(body, Some(site.body_end));
                let writes = self.protected_writes.pop().unwrap();
                let falls = falls?;
                if !falls {
                    self.keep_abrupt_field_writes(first_site..self.final_write_sites.len());
                }
                self.finals.possible.extend(writes.possible);
                self.finals.local_writes.extend(writes.local_writes);
                self.unchecked_try_escape(&[])?;
                return Ok(falls);
            }
            Stmt::Finally(body, cleanup, site) if body.is_empty() => {
                return self.finally_block(cleanup, site.end);
            }
            Stmt::Finally(body, cleanup, site) => {
                return self.finally_statement(body, cleanup, *site);
            }
            Stmt::Synchronized(monitor, body, site) => {
                return self.synchronized_block(monitor, body, *site, stmt.offset);
            }
            Stmt::Try(body, catches, end) => return self.try_catch(body, catches, *end),
            Stmt::This(args) | Stmt::Super(_, args) => {
                let qualifier = match &stmt.kind {
                    Stmt::Super(base, _) => base.as_ref(),
                    _ => None,
                };
                self.misplaced_constructor(args, matches!(stmt.kind, Stmt::This(_)), qualifier)?;
            }
            Stmt::EnumArray(names) => {
                self.return_enum_array(names);
                return Ok(false);
            }
            Stmt::EnumValues(backing) => {
                self.return_enum_values(backing);
                return Ok(false);
            }
            Stmt::RecordObjectMethod => return self.record_object_method(),
            Stmt::EnumValueOf => {
                self.return_enum_value_of();
                return Ok(false);
            }
            Stmt::AssertionStatus => {
                let flag = self.assertion_flag(None)?;
                self.code.indexed(0xb2, flag, 1);
                let next = self.jump_if(0x99, -1);
                self.code.land(next, self.frame_locals())?;
                self.code.end_assertion_init();
            }
            Stmt::ForEach(local, iterable, body, site) => {
                let first = self.final_write_sites.len();
                self.for_each(local, iterable, stmt.offset, body, *site)?;
                self.end_loop_writes(first);
            }
            Stmt::Throw(expr) => return self.throw_statement(stmt, expr),
            Stmt::Locals(locals) => {
                for local in locals {
                    self.statement(local)?;
                }
            }
            Stmt::Labeled(name, loop_label, body) => {
                return self.labeled_statement(stmt, name, *loop_label, body);
            }
            Stmt::Break(label) => return self.break_statement(stmt, label),
            Stmt::Local(local, init) => return self.outermost(|s| s.local_statement(local, init)),
            Stmt::InitStatic(index, expr) => {
                let falls = self.init_static(*index, expr)?;
                let field = &self.class.fields[*index];
                if field.hidden_synthetic() && field.name == ASSERTIONS_DISABLED {
                    self.code.end_assertion_init();
                }
                return Ok(falls);
            }
            Stmt::Assign(lhs, rhs) => {
                self.outermost(|s| s.assignment(lhs, rhs, None))?;
            }
            Stmt::Continue(label) => {
                let target = match self.jump_destination(true, label.as_deref()) {
                    Ok(target) => target,
                    Err((key, message)) => return self.invalid_exit(stmt.offset, &key, &message),
                };
                self.branch_to(target, self.finals.clone())?;
                return Ok(false);
            }
            Stmt::Eval(expr) => match match expr {
                Expr::Increment(place, up, prefix, operator) => {
                    self.increment(place, *up, *prefix, *operator, true)?
                }
                Expr::Compound(place, op, rhs, offset) => {
                    self.compound(place, *op, rhs, *offset, true)?
                }
                _ => self.outermost(|s| s.invocation_expr(expr, CallContext::Discard))?,
            }
            .width()
            {
                1 => self.code.op(0x57, -1),
                2 => self.code.op(0x58, -2),
                _ => {}
            },
            Stmt::Return {
                value,
                parenthesized,
            } => return self.return_statement(stmt, value, *parenthesized),
            Stmt::Empty => {}
            Stmt::Block(body, end) => {
                let Some(end) = *end else {
                    return self.scoped(self.locals.len(), |s| s.block(body));
                };
                return self.scoped(self.locals.len(), |s| s.block_to(body, Some(end)));
            }
            Stmt::For(body) => {
                let first = self.final_write_sites.len();
                let falls = self.scoped(self.locals.len(), |s| s.for_with_init(body))?;
                self.end_loop_writes(first);
                return Ok(falls);
            }
            Stmt::StaticBlock(offset, end, body) => return self.initializer(body, *offset, *end),
            Stmt::DoWhile(body, condition, site) => {
                return self.do_while(body, condition, *site);
            }
            Stmt::Loop(condition, body, updates, site) => {
                return self.loop_statement(condition, body, updates, *site);
            }
            Stmt::If(condition, yes, no, has_else) => {
                return self.if_statement(stmt.offset, condition, yes, no, *has_else);
            }
        }
        Ok(true)
    }

    /// javac's position of members it generates.
    pub(super) fn class_start(&self) -> Option<usize> {
        self.class.generated_start()
    }

    /// javac's position of a statement.
    pub(super) fn statement_position(&self, stmt: &Statement) -> Option<usize> {
        match &stmt.kind {
            Stmt::Local(local, _) => Some(local.name_offset),
            Stmt::Locals(items) => self.statement_position(items.first()?),
            Stmt::InitStatic(index, _) if self.class.fields[*index].flags & ENUM != 0 => stmt.offset,
            Stmt::InitStatic(index, _) if !self.class.fields[*index].hidden_synthetic() => {
                self.class.fields[*index].offset.or(stmt.offset)
            }
            Stmt::InitStatic(..) | Stmt::AssertionStatus => self.class_start(),
            _ => stmt.offset,
        }
    }

    fn assert_statement(
        &mut self,
        stmt: &Statement,
        condition: &Expr,
        detail: &Option<Expr>,
    ) -> Result<bool> {
        let scope = self.locals.len();
        let before = self.finals.clone();
        let live = self.code.pruned == 0;
        self.pool.uses_assertion_status |= live;
        let start = self.code.position();
        let flag = self.assertion_flag(if live { stmt.offset } else { None })?;
        self.code.indexed(0xb2, flag, 1);
        let disabled = self.jump_if(0x9a, -1);
        let covered = self.coverage_start();
        let success = self.condition_jumps(condition, true)?;
        if let Some(covered) = covered {
            let range = self.assert_range(stmt.offset, condition);
            self.cover_assert(start, covered, range, condition, detail.is_some(), &success.jumps);
        }
        self.truncate_locals(scope);
        let covered = self.coverage_start();
        if self.code.alive() {
            self.throw_assertion_error(stmt, detail)?;
        } else {
            self.ungenerated(|s| s.throw_assertion_error(stmt, detail))?;
        }
        self.cover_detail(covered.filter(|_| detail.is_some()), stmt.offset);
        let mut exits = success.jumps;
        exits.push(disabled);
        self.land_all(exits)?;
        self.finals = success.taken;
        self.finals.merge(before);
        Ok(true)
    }

    fn throw_assertion_error(&mut self, stmt: &Statement, detail: &Option<Expr>) -> Result<()> {
        let error = "java/lang/AssertionError";
        // Lower's `new AssertionError(detail)`.
        let allocation = self.code.position();
        self.source_line(stmt.offset);
        self.code.indexed(0xbb, self.pool.class(error), 1);
        self.code.op(0x59, 1);
        let arg = if let Some(detail) = detail {
            self.code
                .hold_below(vec![Held::Uninitialized(allocation); 2])?;
            let ty = self.expr(detail);
            self.code.release(2);
            let mut ty = ty?;
            if ty == Type::Void {
                let Expr::Call(.., Some(site)) = detail else {
                    return Err("assertion detail must produce a value".into());
                };
                let offset = site.arguments;
                self.case_error(offset, BodyError::VoidNotAllowed)?;
                self.code.op(0x01, 1);
                ty = Type::Null;
            }
            Some(ty)
        } else {
            None
        };
        let parameter = match &arg {
            Some(t) if t.reference() => "Ljava/lang/Object;".into(),
            Some(Type::Short | Type::Byte) => "I".into(),
            Some(ty) => ty.descriptor(),
            None => String::new(),
        };
        self.code.indexed(
            0xb7,
            self.pool
                .method(error, "<init>", &format!("({parameter})V")),
            -1 - arg.as_ref().map_or(0, Type::width),
        );
        self.code.op(0xbf, -1);
        Ok(())
    }

    fn yield_statement(
        &mut self,
        stmt: &Statement,
        expr: &LocatedExpr,
        parenthesized: Option<usize>,
    ) -> Result<bool> {
        if self.yields.is_empty() {
            self.invalid_exit(
                stmt.offset,
                if parenthesized.is_some() {
                    "no.switch.expression.qualify"
                } else {
                    "no.switch.expression"
                },
                "yield outside switch expression",
            )?;
            let ty = self.expr(&expr.expr)?;
            if ty.width() > 0 {
                self.code
                    .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
            }
            // Flow's `recordExit` still marks the code after it dead.
            return Ok(false);
        }
        self.emit_yield(expr, parenthesized)?;
        Ok(false)
    }

    fn finally_statement(
        &mut self,
        body: &[Statement],
        cleanup: &[Statement],
        site: FinallySite,
    ) -> Result<bool> {
        let falls = self.try_finally(body, cleanup, site)?;
        let caught: Vec<_> = match body {
            [
                Statement {
                    kind: Stmt::Try(_, catches, _),
                    ..
                },
            ] => catches
                .iter()
                .flat_map(|c| &c.alternatives)
                .map(|a| a.name.as_str())
                .collect(),
            _ => vec![],
        };
        self.unchecked_try_escape(&caught)?;
        Ok(falls)
    }

    fn record_object_method(&mut self) -> Result<bool> {
        let target = self.pool.record_method(self.class, self.method)?;
        self.load_this()?;
        if self.method.name == "equals" {
            self.code.local(0x19, 1, 1)?;
        }
        self.code
            .invoke_dynamic(target, -self.method.parameter_slots());
        self.code.op(
            if self.method.ret.reference() {
                0xb0
            } else {
                0xac
            },
            -1,
        );
        Ok(false)
    }

    fn throw_statement(&mut self, stmt: &Statement, expr: &Expr) -> Result<bool> {
        let ty = self.materialized_expr(expr)?;
        let throwable = Type::Object("java/lang/Throwable".into());
        if ty != Type::Null
            && !self.failed_value(expr)
            && !types::assignable(self.classes, &ty, &throwable)?
        {
            let offset = stmt.offset.ok_or("throw requires a Throwable")?;
            self.case_error(offset, BodyError::TypeMismatch(ty.clone(), throwable))?;
            self.discard(&ty);
            return Ok(false);
        }
        if ty.class_name().is_some() {
            if let Expr::Name(param, _) = expr
                && let Some(alternatives) = self.rethrow_types.get(param).cloned()
            {
                for exception in alternatives {
                    self.escape(Thrown::new(exception, stmt.offset))?;
                }
            } else {
                self.escape(Thrown::new(ty, stmt.offset))?;
            }
        } else if ty != Type::Null && !matches!(ty, Type::Error(_)) {
            return Err("throw requires a Throwable".into());
        }
        self.code.op(0xbf, -1);
        Ok(false)
    }

    fn labeled_statement(
        &mut self,
        stmt: &Statement,
        name: &str,
        loop_label: bool,
        body: &[Statement],
    ) -> Result<bool> {
        if self.labels.iter().any(|label| &label.name == name) {
            self.invalid_exit(
                stmt.offset,
                &format!("label.already.in.use: {name}"),
                &format!("duplicate statement label {name}"),
            )?;
        }
        self.labels.push(Label {
            name: name.to_string(),
            exit: self.jump_target(),
            loop_index: loop_label.then_some(self.loops.len()),
        });
        let scope = self.locals.len();
        let falls = self.statements(body)?;
        let label = self.labels.pop().unwrap();
        // `addBindings2Scope`: the body's bindings outlive the label unless a `break` leaves it.
        if label.exit.reachable_break {
            self.close_block(scope)?;
        }
        self.finish_jumps(label.exit, falls)
    }

    fn break_statement(&mut self, stmt: &Statement, label: &Option<String>) -> Result<bool> {
        let target = match self.jump_destination(false, label.as_deref()) {
            Ok(target) => target,
            Err((key, message)) => return self.invalid_exit(stmt.offset, &key, &message),
        };
        if !self.dead_code {
            match target {
                BranchTarget::Break(i) => self.breaks[i].reachable_break = true,
                BranchTarget::Label(i) => self.labels[i].exit.reachable_break = true,
                BranchTarget::Continue(_) | BranchTarget::Yield(..) => {}
            }
        }
        self.branch_to(target, self.finals.clone())?;
        Ok(false)
    }

    fn local_statement(&mut self, local: &LocalDecl, init: &Option<LocatedExpr>) -> Result<bool> {
        let mut reserved = None;
        let mut slotless = false;
        let writes = self.first_writes.len();
        let mut erroneous = local.erroneous_type;
        let declaring = self.declaring.replace(local.name.clone());
        // javac gives a declared type it reports inaccessible its error type.
        if let Some(ty) = &local.ty
            && self.inaccessible_receiver_class(ty)?.is_some()
        {
            erroneous = true;
        }
        // javac attributes the initializer in an environment of its own.
        let leak = self.super_leak;
        if let Some(ty) = &local.ty {
            self.check_declared_type(ty, Some(TypeUseSite::At(local.name_offset)))?;
            self.check_local_annotations(local, init.as_ref())?;
        }
        self.check_unique_local(&local.name, Some(local.name_offset), false)?;
        let ty = match (&local.ty, init) {
            (Some(ty), Some(expr)) => {
                if local.name_in_initializer {
                    let slot = self.push_declared_local(local, ty, true);
                    self.finals.unassigned.insert(local.name.clone());
                    self.finals.local_writes.insert(local.name.clone());
                    // Gen declares the variable before its initializer, like a blank one.
                    self.store_declared_local(local, ty, false, slot, self.locals.len())?;
                    if erroneous {
                        self.mark_erroneous_local(self.locals.len() - 1);
                    }
                    reserved = Some(slot);
                }
                if erroneous {
                    self.check_erroneous_initializer(&expr.expr)?;
                    self.code.default_value(ty);
                } else if reserved.is_none() && self.slotless_constant(local, ty, expr)? {
                    // Compile the initializer only for its diagnostics.
                    let scratch = self.code.nested();
                    let outer = std::mem::replace(&mut self.code, scratch);
                    let result = self.located_assignment(expr, ty);
                    self.code = outer;
                    result?;
                    slotless = true;
                } else if reserved.is_none()
                    && (expr.expr.branches()
                        || expr.expr.has_update_temporaries()
                        || self.classes.compiler_level >= 24
                            && expr
                                .expr
                                .any_operand(&|e| matches!(e, Expr::MethodReference(..))))
                {
                    let depth = self.locals.len();
                    let slot = self.slot_at(depth);
                    let start = self.code.position();
                    self.locals.push(("<initializer>".into(), ty.clone()));
                    let result = self.located_assignment(expr, ty);
                    self.truncate_locals(depth);
                    result?;
                    self.code.mark_reserved_local(slot, start);
                } else {
                    self.located_assignment(expr, ty)?;
                }
                ty.clone()
            }
            (None, init) => {
                self.initializing = Some(local.name.clone());
                // Gen gives the variable its slot before the initializer, like a typed one.
                let probed = match init {
                    Some(expr) if expr.expr.branches() || expr.expr.has_update_temporaries() => {
                        self.type_probe(&mut Pool::default())
                            .inferred_local_type(local, Some(expr))
                            .ok()
                            .filter(|(ty, erroneous)| !erroneous && ty.width() > 0)
                            .map(|(ty, _)| ty)
                    }
                    _ => None,
                };
                let depth = self.locals.len();
                let slot = self.slot_at(depth);
                let start = self.code.position();
                if let Some(ty) = &probed {
                    self.locals.push(("<initializer>".into(), ty.clone()));
                }
                let inferred = self.inferred_local_type(local, init.as_ref());
                if probed.is_some() {
                    self.truncate_locals(depth);
                    self.code.mark_reserved_local(slot, start);
                }
                self.initializing = None;
                let ty;
                (ty, erroneous) = inferred?;
                ty
            }
            (Some(ty), None) => ty.clone(),
        };
        self.declaring = declaring;
        self.super_leak = leak;
        if self.pool.emitting
            && let Some(span) = &local.identity_span
        {
            let scope = local
                .annotations
                .iter()
                .filter_map(|a| a.offset)
                .min()
                .unwrap_or(span.start)
                .saturating_sub(1);
            crate::lint::identity::declaration(self.classes, &ty, span.start, span.end, scope);
        }
        let constant = if local.readonly
            && let Some(init) = init
            && (ty.numeric()
                || ty == Type::Boolean
                || ty == Type::Object("java/lang/String".into()))
        {
            self.constant(&init.expr)?.and_then(|v| v.into_field(&ty))
        } else {
            None
        };
        if slotless {
            self.push_virtual_local(local, &ty);
        } else {
            if let Some(slot) = reserved {
                if self.first_writes[writes..].iter().any(|(name, ..)| *name == local.name) {
                    self.mark_reassigned(&local.name)?;
                }
                self.finals.unassigned.remove(&local.name);
                self.code.blank_store(slot);
                self.code.store(slot, &ty)?;
            } else {
                let slot = self.push_declared_local(local, &ty, init.is_some());
                self.store_declared_local(local, &ty, init.is_some(), slot, self.locals.len())?;
            }
        }
        if erroneous {
            self.mark_erroneous_local(self.locals.len() - 1);
        }
        if let Some(value) = constant {
            self.local_constants.insert(local.name.clone(), value);
        }
        Ok(true)
    }

    fn init_static(&mut self, index: usize, expr: &LocatedExpr) -> Result<bool> {
        let field = &self.class.fields[index];
        let name = &field.name;
        if field.constant.get().is_some() {
            self.record_constant_classes(&expr.expr, true, strings::ConstantUse::Field)?;
            if self.classes.lint_cast || self.classes.warn_forward_reference {
                self.initializing_field = Some(field);
                self.constant(&expr.expr)?;
                self.initializing_field = None;
            }
            return Ok(true);
        }
        if field.flags & FINAL != 0
            && self.finals.possible.contains(name)
            && !self.class.fields[..index]
                .iter()
                .any(|prior| prior.name == *name)
        {
            return Err(format!("cannot assign final field '{name}' twice"));
        }
        self.initialize_field_value(field, expr)?;
        if field.flags & FINAL != 0 {
            self.finals.record(name);
        }
        let reference = self
            .pool
            .field(&self.class.name, name, &field.ty.descriptor());
        self.emit_field(FieldRef::Direct(reference), field, true, None);
        Ok(true)
    }

    fn return_statement(
        &mut self,
        stmt: &Statement,
        value: &Option<LocatedExpr>,
        parenthesized: Option<usize>,
    ) -> Result<bool> {
        let line = self.code.pending_line();
        let initializer = match self.method.name.as_str() {
            "<clinit>" => true,
            "<init>" => self.in_initializer_block || self.initializing_field.is_some(),
            _ => false,
        };
        if initializer && self.lambda_site.is_none() {
            return self.invalid_exit(
                stmt.offset,
                "ret.outside.meth",
                "return in initializer",
            );
        }
        if self.before_super && self.method.name == "<init>" {
            if let Some(offset) = stmt.offset {
                self.early_return.get_or_insert(offset);
            }
            return Ok(true);
        }
        if !self.yields.is_empty() {
            return self.invalid_exit(
                stmt.offset,
                "return.outside.switch.expression",
                "return cannot exit a switch expression",
            );
        }
        if self.lambda_site.is_none()
            && self.method.name == "<init>"
            && let Some(span) = self.method.source_span.as_deref()
            && span.compact_constructor
        {
            self.attribution_error(
                span.name,
                BodyError::MethodDeclaration("compiler.err.invalid.canonical.constructor.in.record: (compiler.misc.compact), <init>, (compiler.misc.canonical.cant.have.return.statement)".into()),
            );
            return Ok(true);
        }
        self.check_return_finals(stmt.offset);
        let ty = &self.method.ret;
        match (ty, value) {
            (Type::Null, value) if self.lambda_site.is_some() => {
                if let Some(expr) = value {
                    self.check_erroneous_initializer(&expr.expr)?;
                }
                return Ok(false);
            }
            (Type::Void, None) => {}
            (Type::Void, Some(expr)) => {
                let Some(offset) = parenthesized.or(expr.offset).or(stmt.offset) else {
                    return Err("void method cannot return an expression".into());
                };
                let lambda = self.lambda_site;
                self.case_error(
                    offset,
                    BodyError::VoidTarget(VoidTargetError::Return, lambda),
                )?;
                if self.lambda_argument {
                    let actual = self.expr(&expr.expr)?;
                    self.discard(&actual);
                } else if let Some(why) = self.poly_void_error(&expr.expr) {
                    if let Some(inner) = expr.offset.filter(|pos| *pos != offset) {
                        self.case_error(inner, BodyError::VoidTarget(why, lambda))?;
                    }
                } else {
                    let first = self.diagnostic_count();
                    let outer = std::mem::take(&mut self.code);
                    let result = self.located_assignment(expr, ty);
                    self.code = outer;
                    result?;
                    self.wrap_lambda_returns(first, &expr.expr);
                }
                return Ok(false);
            }
            (_, None)
                if let Some(returns) = &mut self.inferred_returns
                    && returns.mode == probes::ReturnMode::Shape =>
            {
                returns.block = probes::ValueBlock::BareReturn;
                self.code.default_value(ty);
            }
            (_, None)
                if matches!(self.capture_context, CaptureKind::Lambda)
                    && let Some(at) = stmt.offset =>
            {
                self.case_error(
                    at,
                    BodyError::MissingLambdaReturn(ty.clone(), self.lambda_site),
                )?;
                self.code.default_value(ty);
            }
            (_, None) => {
                let Some(at) = stmt.offset else {
                    return Err(crate::messages::msg!("compiler.misc.missing.ret.val"));
                };
                self.case_error(at, BodyError::MissingReturnValue(ty.clone()))?;
                self.code.default_value(ty);
            }
            (_, Some(expr)) if self.inferred_returns.is_some() => {
                let actual = self.probe_return(&expr.expr)?;
                // A void result bounds the return type like an expression body's.
                if actual == Type::Void {
                    self.code.op(0x01, 1);
                } else {
                    self.convert_value(&actual, ty, &expr.expr, expr.offset)?;
                }
            }
            (_, Some(expr)) => {
                let first = self.diagnostic_count();
                self.return_value(expr, ty)?;
                self.wrap_lambda_returns(first, &expr.expr);
            }
        }
        self.emit_return_at(line)?;
        Ok(false)
    }

    fn do_while(&mut self, body: &[Statement], condition: &Expr, site: usize) -> Result<bool> {
        let scope = self.locals.len();
        let reached = self.code.alive();
        let head = self.loop_head();
        let writes = self.begin_loop_writes();
        let writes_before = self.finals.local_writes.clone();
        let start = self.code.entry();
        let reaches_test = self.loop_body_in(body, None)?;
        let branch = self.branch_keys(start, None, true);
        let tested = reaches_test && self.code.alive();
        let mut falls = reaches_test;
        let mut folded = false;
        let constant =
            if reaches_test || (self.lambda_site.is_some() && self.initializer_static.is_some()) {
                self.loop_constant(condition)?
            } else {
                None
            };
        if reaches_test {
            self.source_line(Some(site));
            if constant.is_some() {
                self.record_constant_classes(condition, true, strings::ConstantUse::Code)?;
            }
            match constant {
                Some(crate::constant::Constant::Bool(true)) => {
                    self.check_loop_backedge(&writes_before, &writes)?;
                    self.back_edge(head)?;
                    falls = false;
                }
                Some(crate::constant::Constant::Bool(false)) => {}
                _ => {
                    let alive = self.code.alive();
                    folded = self.folded_boolean(condition, None, false)?.is_some();
                    self.lower_conditional = folded;
                    self.condition_start = Some(site);
                    self.coverage_role = CoverageRole::STATEMENT;
                    let edges =
                        self.condition_arm(!alive, |s| s.condition_jumps(condition, true))?;
                    let exit = std::mem::replace(&mut self.finals, edges.taken);
                    self.check_loop_backedge(&writes_before, &writes)?;
                    self.finals = exit;
                    if alive && self.code.any_emitted(&edges.jumps) {
                        self.code.restore_goto();
                        self.code.fix_position();
                    }
                    for edge in edges.jumps {
                        self.code.patch_jump(edge, head)?;
                    }
                }
            }
        } else {
            if self.ends_in_abrupt_cleanup(body, &writes)
                && !matches!(
                    self.loop_constant(condition)?,
                    Some(crate::constant::Constant::Bool(false))
                )
            {
                self.check_loop_backedge(&writes_before, &writes)?;
            }
            let mut diagnostics = Vec::new();
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            probe.diagnostics = Some(&mut diagnostics);
            let result = probe.checked_expr(condition, &Type::Boolean);
            for diagnostic in diagnostics {
                self.attribution_error(diagnostic.offset, diagnostic.kind);
            }
            result?;
            self.keep_dead_field_writes(&writes, &[], Some(condition));

            if !self.loop_breaks() {
                self.recover_bindings(condition, false, scope, false);
            }
        }
        if matches!(constant, Some(crate::constant::Constant::Bool(true))) {
            self.impossible_loop_exit();
        }
        if self.loop_breaks() {
            self.truncate_locals(scope);
        } else {
            self.match_bindings.retain(|&i| i < scope);
        }
        self.repeat_abrupt_field_writes(&writes)?;
        self.end_loop_writes(writes.first_site);
        let falls = self.finish_break_target(falls)?;
        let (test, branch) = if tested && constant.is_none() {
            (Some(condition).filter(|_| !folded), None)
        } else {
            (None, branch)
        };
        self.note_open_bindings(reached, test, branch, &[], scope)?;
        Ok(falls)
    }

    /// AssignAnalyzer still visits the `for` updates and the `do` condition after an abrupt loop
    /// body: a field assigned there is possibly assigned when the body repeats.
    pub(super) fn keep_dead_field_writes(
        &mut self,
        writes: &LoopWrites,
        updates: &[Statement],
        condition: Option<&Expr>,
    ) {
        let fields = std::cell::RefCell::new(Vec::new());
        let target = |target: &Expr| match target {
            Expr::Name(name, _) if self.slot(name).is_none() => {
                fields.borrow_mut().push(name.clone())
            }
            Expr::Field(base, name, _) if matches!(**base, Expr::This(_)) => {
                fields.borrow_mut().push(name.clone())
            }
            _ => {}
        };
        let visit = |expr: &Expr| {
            expr.any_operand(&|e| {
                if let Expr::Assign(to, ..) | Expr::Increment(to, ..) | Expr::Compound(to, ..) = e
                {
                    target(to);
                }
                false
            });
        };
        for update in updates {
            match &update.kind {
                Stmt::Assign(to, value) => {
                    target(to);
                    visit(&value.expr);
                }
                Stmt::Eval(expr) => visit(expr),
                _ => {}
            }
        }
        condition.map(visit);
        let fields = fields.into_inner();
        for site in &mut self.final_write_sites[writes.first_site..] {
            site.in_abrupt_cleanup |= site.field && fields.contains(&site.name);
        }
        self.repeat_field_exits(&fields, writes);
    }

    /// The loop body ends in a `try` whose body is abrupt and whose finalizer writes a blank
    /// final: AssignAnalyzer carries those writes to the back edge.
    fn ends_in_abrupt_cleanup(&self, body: &[Statement], writes: &LoopWrites) -> bool {
        fn ends_in_finally(body: &[Statement]) -> bool {
            match body.last().map(|stmt| &stmt.kind) {
                Some(Stmt::Finally(..)) => true,
                Some(
                    Stmt::Block(b, _)
                    | Stmt::Locals(b)
                    | Stmt::Labeled(_, _, b)
                    | Stmt::Synchronized(_, b, _),
                ) => ends_in_finally(b),
                Some(Stmt::If(_, yes, no, _)) => ends_in_finally(yes) || ends_in_finally(no),
                _ => false,
            }
        }
        ends_in_finally(body)
            && self.final_write_sites[writes.first_site..]
                .iter()
                .any(|site| site.in_abrupt_cleanup)
    }

    fn loop_statement(
        &mut self,
        condition: &Option<Expr>,
        body: &[Statement],
        updates: &[Statement],
        site: LoopSite,
    ) -> Result<bool> {
        let scope = self.locals.len();
        let reached = self.code.alive();
        let head = self.loop_head();
        let writes = self.begin_loop_writes();
        let writes_before = self.finals.local_writes.clone();
        let end = if let Some(test) = condition {
            self.source_line(Some(site.condition));
            match self.loop_constant(test)? {
                Some(crate::constant::Constant::Bool(true)) => {
                    self.record_constant_classes(test, true, strings::ConstantUse::Code)?;
                    None
                }
                other => {
                    if matches!(other, Some(crate::constant::Constant::Bool(false))) {
                        self.unreachable_statement(Some(site.body))?;
                    }
                    self.condition_start = Some(site.condition);
                    self.coverage_role = CoverageRole::STATEMENT;
                    Some(self.condition_jumps(test, false)?)
                }
            }
        } else {
            None
        };
        let start = self.code.entry();
        // With `-Xjcov`, `genStat` reads the position before the body.
        if self.classes.debug.coverage && self.code.alive() {
            self.code.resolve_pending();
        }
        let repeats = self.scoped(scope, |s| s.loop_body_and_updates(body, updates, site))?;
        let branch = self.branch_keys(start, condition.as_ref(), true);
        if repeats {
            self.check_loop_backedge(&writes_before, &writes)?;
            self.back_edge(head)?;
        } else {
            if self.ends_in_abrupt_cleanup(body, &writes) {
                self.check_loop_backedge(&writes_before, &writes)?;
            }
            if !updates.is_empty() && self.flow_errors == writes.flow_errors {
                // Resolve nested assignments in the update scope without emitting dead code.
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                probe.final_locals.clone_from(&self.final_locals);
                probe.finals.local_writes.clear();
                let _ = probe.block(updates);
                let mut assigned = probe.finals.local_writes;
                assigned.extend(updates.iter().filter_map(assigned_name).map(String::from));
                assigned.retain(|name| self.slot(name).is_some());
                for i in writes.first_site..self.final_write_sites.len() {
                    let site = &self.final_write_sites[i];
                    if !site.field
                        && writes.id >= site.first_repeating_loop
                        && assigned.contains(&site.name)
                    {
                        self.repeated_write_error(i)?;
                    }
                }
                // The second pass leaves through the jumps with the updates' writes; the
                // condition's exit keeps the state of the first.
                let written: Vec<_> = assigned.into_iter().collect();
                self.repeat_loop_exits(&written, &writes);
            }
            self.keep_dead_field_writes(&writes, updates, None);
        }
        self.truncate_locals(scope);
        let falls = end.is_some();
        let mut introduced = vec![];
        if let Some(exit) = end {
            // Bindings of a false condition stay visible if no `break` exits the loop.
            if let Some(test) = condition
                && !self.loop_breaks()
            {
                introduced = test.recovered_bindings(false);
                self.push_outcome_bindings(&introduced, false);
            }
            self.land_all(exit.jumps)?;
            self.finals = exit.taken;
        } else {
            self.impossible_loop_exit();
        }
        self.repeat_abrupt_field_writes(&writes)?;
        self.end_loop_writes(writes.first_site);
        let falls = self.finish_break_target(falls)?;
        self.note_open_bindings(reached, condition.as_ref(), branch, &introduced, scope)?;
        Ok(falls)
    }

    /// Compiles a branch or loop body, which is empty for `{}`.
    pub(super) fn branch_body(&mut self, body: &[Statement]) -> Result<bool> {
        if body.is_empty() {
            self.code.set_pending_line(None);
        }
        let falls = self.block(body)?;
        // Only the end of a block drops the line.
        if !matches!(body, [Statement { kind: Stmt::Empty | Stmt::If(..), .. }]) {
            self.code.set_pending_line(None);
        }
        Ok(falls)
    }

    fn if_statement(
        &mut self,
        offset: Option<usize>,
        condition: &Expr,
        yes: &[Statement],
        no: &[Statement],
        has_else: bool,
    ) -> Result<bool> {
        let scope = self.locals.len();
        let reached = self.code.alive();
        let false_bindings = condition.recovered_bindings(false);
        // javac's Lower keeps only the branch a constant condition takes, unless the other
        // declares a class.
        // The parentheses start before the condition.
        let grouped = Some(usize::MAX);
        let lowered = self.lowered_condition(condition, grouped)?.filter(|&value| {
            let other = if value { no } else { yes };
            if self.classes.compiler_level <= 21 && !self.probing_types && self.pool.emitting {
                self.omit_dead_classes(other);
                // Lower drops the branch anyway, which `-Xjcov` shows.
                if self.classes.debug.coverage {
                    return true;
                }
            }
            match self.classes.compiler_level {
                ..=21 => true,
                22 | 23 => analyzers::declares_no_class(other),
                _ => analyzers::declares_no_class_with_lambdas(other),
            }
        });
        let start = self.code.position();
        self.lower_condition = lowered.is_some();
        let line = self.code.pending_line().filter(|_| lowered.is_some());
        if line.is_some() {
            self.code.set_pending_line(None);
        }
        let group = |at| self.class.source.as_ref()?.grouped_read(at);
        self.condition_start = offset.and_then(group).or(offset);
        self.coverage_role = CoverageRole::STATEMENT;
        let otherwise = self.condition_jumps(condition, false)?;
        let lowered = lowered.filter(|_| self.code.position() == start);
        let before = otherwise.taken;
        let tested = Some(condition).filter(|_| lowered.is_none());
        let arm = self.code.entry();
        let yes_continues = self.pruned_branch(lowered == Some(false), |s| {
            s.scoped(scope, |s| s.branch_body(yes))
        })?;
        let yes_keys = self.branch_keys(arm, tested, true);
        // With `-Xjcov`, `genStat` reads the position before an empty `else`.
        let coverage = self.classes.debug.coverage;
        let otherwise_part = !no.is_empty() || has_else && coverage;
        if !otherwise_part && yes_continues && lowered.is_none() && self.code.alive() {
            self.code.settle_dropped_goto();
        }
        // Without `else`, javac elides the `goto`, unless jumps are wide.
        let wide_end = (self.code.wide() && yes_continues && lowered.is_none())
            .then(|| self.code.jump(0xa7, 0));
        self.code.close_locals(scope);
        let bindings = self.hide_bindings(scope);
        let mut yes_finals = std::mem::replace(&mut self.finals, before);
        let end = wide_end.or_else(|| {
            (yes_continues && otherwise_part && lowered.is_none()).then(|| self.code.jump(0xa7, 0))
        });
        // Where the `then` branch falls through, it joins without the bindings.
        if !no.is_empty() || !yes_continues {
            self.push_outcome_bindings(&false_bindings, true);
        }
        self.land_all(otherwise.jumps)?;
        if coverage && otherwise_part && lowered.is_none() {
            self.code.resolve_pending();
        }
        let arm = self.code.entry();
        let no_continues =
            self.pruned_branch(lowered == Some(true), |s| s.scoped(scope, |s| s.branch_body(no)))?;
        let branch = self.branch_keys(arm, tested, false).or(yes_keys);
        // Lower leaves an empty statement of an `if` it drops.
        if !has_else && lowered == Some(false) {
            self.code.set_pending_line(line);
        }
        self.code.close_locals(scope);
        self.hide_bindings(scope);
        let mut introduced = vec![];
        if yes_continues && !no_continues {
            introduced = condition.recovered_bindings(true);
            self.restore_bindings(scope, bindings);
        } else if !yes_continues && no_continues {
            self.push_outcome_bindings(&false_bindings, false);
            introduced = false_bindings;
        }
        // An abrupt exit from a lambda only marks its own locals dead.
        if self.lambda_site.is_some()
            && self.initializer_static.is_some()
            && yes_continues != no_continues
        {
            let (live, abrupt) = if yes_continues {
                (&mut yes_finals, &mut self.finals)
            } else {
                (&mut self.finals, &mut yes_finals)
            };
            live.definite.retain(|f| abrupt.definite.contains(f));
            live.possible.extend(abrupt.possible.drain());
        }
        if yes_continues {
            if no_continues {
                self.finals.merge(yes_finals);
            } else {
                self.finals = yes_finals;
            }
        }
        if let Some(end) = end {
            self.land(end)?;
        }
        if lowered.is_some() && self.code.position() == start {
            // Gen gets no code that could change what is defined.
            self.close_bindings(introduced.len(), scope);
        } else {
            self.note_open_bindings(reached, tested, branch, &introduced, scope)?;
        }
        Ok(yes_continues || no_continues)
    }
}

/// The variable an update statement assigns.
fn assigned_name(update: &Statement) -> Option<&str> {
    let target = match &update.kind {
        Stmt::Assign(target, _) => target,
        Stmt::Eval(Expr::Increment(target, ..) | Expr::Compound(target, ..)) => &**target,
        Stmt::Eval(Expr::Assign(target, ..)) => &**target,
        _ => return None,
    };
    match target {
        Expr::Name(name, _) => Some(name),
        _ => None,
    }
}
