use super::*;

pub(super) struct CloseError {
    pub(super) raw: String,
    pub(super) plain: String,
    pub(super) thrown: Vec<Thrown>,
}

pub(super) struct Cleanup {
    pub(super) resource_name: Option<String>,
    value: Option<usize>,
    returns: Vec<usize>,
    return_line: Option<u16>,
    missing_return_fields: Vec<(String, Option<usize>)>,
    branches: Vec<(BranchTarget, usize, FinalAssignments)>,
}

pub(super) fn warn_interrupted_close(
    classes: &Classes<'_>,
    ty: &Type,
    offset: usize,
    scope: usize,
) -> Result<()> {
    if matches!(ty, Type::Object(n) if n == "java/lang/AutoCloseable") {
        return Ok(());
    }
    let interrupted = Type::Object("java/lang/InterruptedException".into());
    for bound in ty.intersection_bounds().unwrap_or(std::slice::from_ref(ty)) {
        let Some(name) = bound.class_name() else {
            return Ok(());
        };
        let owner = classes.get(&name)?;
        let supers = classes.superclasses(&name)?;
        let interfaces = hierarchy::interfaces(owner, &supers, classes)?;
        for class in std::iter::once(owner).chain(supers).chain(interfaces) {
            for method in class.methods.iter().filter(|m| {
                m.name == "close"
                    && m.params.is_empty()
                    && m.flags & (PUBLIC | STATIC | 0x0040) == PUBLIC
            }) {
                let throws = generics::receiver_throws(classes, class, Some(ty), method)
                    .unwrap_or_else(|| {
                        method
                            .exceptions
                            .iter()
                            .cloned()
                            .map(Type::Object)
                            .collect()
                    });
                let mut possible = false;
                for exception in &throws {
                    possible |= assignable(classes, &interrupted, exception)?;
                }
                if !possible {
                    return Ok(());
                }
            }
        }
    }
    classes.warnings.borrow_mut().push(crate::lint::Warning {
        offset,
        kind: crate::lint::WarningKind::InterruptedClose(ty.clone(), scope),
    });
    Ok(())
}

impl Context<'_, '_> {
    pub(super) fn is_resource_variable(&self, name: &str) -> Result<bool> {
        if self.slot(name).is_some() {
            return Ok(self.resource_uses.contains_key(name));
        }
        Ok(self
            .lexical_field(name)?
            .and_then(|f| f.capture)
            .is_some_and(|c| c.resource_use.is_some()))
    }

    pub(super) fn branch_to(
        &mut self,
        destination: BranchTarget,
        state: FinalAssignments,
    ) -> Result<()> {
        let target = match destination {
            BranchTarget::Break(i) => &mut self.breaks[i],
            BranchTarget::Continue(i) => &mut self.loops[i],
            BranchTarget::Label(i) => &mut self.labels[i].exit,
            BranchTarget::Yield(i, value) => {
                let edge = self.code.jump(0xa7, 0);
                if self.yields[i].resources < self.resources.len() {
                    let cleanup = self.resources.last_mut().unwrap();
                    cleanup.branches.push((destination, edge, state));
                } else {
                    self.yields[i].exit_after_cleanup(edge, value, &state);
                }
                return Ok(());
            }
        };
        if target.yields != self.yields.len() && !self.code.empty_stack() {
            return Err("break or continue cannot exit a switch expression".into());
        }
        let edge = self.code.jump(0xa7, 0);
        if target.resources < self.resources.len() {
            self.resources
                .last_mut()
                .unwrap()
                .branches
                .push((destination, edge, state));
        } else {
            target.add(edge, &state);
        }
        Ok(())
    }

    pub(super) fn check_return_finals(&mut self, offset: Option<usize>) {
        if self.method.name == "<init>" {
            for field in &self.class.fields {
                if self.tracks_final(field) && !self.finals.definite.contains(&field.name) {
                    self.missing_return_field(&field.name, offset);
                }
            }
        }
    }

    fn missing_return_field(&mut self, name: &str, offset: Option<usize>) {
        if let Some(cleanup) = self.resources.last_mut() {
            cleanup.missing_return_fields.push((name.into(), offset));
        } else {
            self.missing_return_fields.push((name.into(), offset));
        }
    }

    pub(super) fn emit_return(&mut self) -> Result<()> {
        self.emit_return_at(None)
    }

    pub(super) fn emit_return_at(&mut self, line: Option<u16>) -> Result<()> {
        let ty = &self.method.ret;
        if let Some(resource) = self.resources.last_mut() {
            if let Some(slot) = resource.value {
                self.code.store(slot, ty)?;
            }
            if resource.returns.is_empty() {
                resource.return_line = line;
            } else if resource.return_line != line {
                resource.return_line = None;
            }
            resource.returns.push(self.code.jump(0xa7, 0));
        } else {
            let op = match ty {
                Type::Void => 0xb1,
                Type::Float => 0xae,
                Type::Double => 0xaf,
                Type::Long => 0xad,
                t if t.reference() => 0xb0,
                _ => 0xac,
            };
            self.code.op(op, -ty.width());
        }
        Ok(())
    }

    fn close_resource(&mut self, slot: usize, name: Option<&str>) -> Result<Vec<Thrown>> {
        self.code.local(0x19, slot, 1)?;
        let skip = self.code.jump(0xc6, -1);
        let outer = self.thrown.replace(vec![]);
        if let Some(name) = name {
            let result = self.call(Some(&Expr::Name(name.into(), None)), "close", &[])?;
            self.discard(&result);
        }
        let exceptions = std::mem::replace(&mut self.thrown, outer).unwrap();
        self.land(skip)?;
        Ok(exceptions)
    }

    fn begin_cleanup(&mut self, name: Option<&str>) -> Result<Option<usize>> {
        self.code.shared_cleanup();
        let scope = self.locals.len();
        let ret = &self.method.ret;
        let value = if *ret == Type::Void {
            None
        } else {
            let v = self.declare(&format!("<return:{scope}>"), ret)?;
            match ret {
                Type::Float => self.code.op(0x0b, 1),
                Type::Double => self.code.op(0x0e, 2),
                Type::Long => self.code.long(0, self.pool),
                t if t.reference() => self.code.op(0x01, 1),
                _ => self.code.integer(0, self.pool),
            }
            self.code.store(v, ret)?;
            Some(v)
        };
        self.resources.push(Cleanup {
            resource_name: name.map(str::to_owned),
            value,
            returns: vec![],
            return_line: None,
            missing_return_fields: vec![],
            branches: vec![],
        });
        Ok(value)
    }

    pub(super) fn synchronized_block(
        &mut self,
        monitor: &Expr,
        body: &[Statement],
        offset: Option<usize>,
    ) -> Result<bool> {
        let scope = self.locals.len();
        let ty = self.materialized_expr(monitor)?;
        if !ty.reference() {
            return Err("synchronized requires a reference".into());
        }
        if self.pool.emitting
            && let Some(offset) = offset
            && let Some(name) = ty.declared_name()
            && let Some(class) = self.classes.find(name)?
            && crate::lint::identity::value_based(class)
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::Synchronization,
                });
        }
        let object = Type::Object("java/lang/Object".into());
        let slot = self.declare(&format!("<monitor:{scope}>"), &object)?;
        self.code.op(0x59, 1);
        self.code.store(slot, &object)?;
        self.code.op(0xc2, -1);
        let falls = self.try_finally(body, None, |ctx| {
            ctx.code.load(slot, &object)?;
            ctx.code.op(0xc3, -1);
            Ok(true)
        })?;
        self.truncate_locals(scope);
        Ok(falls)
    }

    pub(super) fn try_finally(
        &mut self,
        body: &[Statement],
        cleanup_span: Option<(usize, usize)>,
        cleanup: impl FnOnce(&mut Self) -> Result<bool>,
    ) -> Result<bool> {
        let scope = self.locals.len();
        let prologue = self.code.position();
        let value = self.begin_cleanup(None)?;
        let throwable = Type::Object("java/lang/Throwable".into());
        let primary = self.declare(&format!("<exception:{scope}>"), &throwable)?;
        self.code.op(0x01, 1);
        self.code.store(primary, &throwable)?;
        let action = self.declare(&format!("<cleanup-action:{scope}>"), &Type::Int)?;
        self.code.integer(0, self.pool);
        self.code.store(action, &Type::Int)?;
        let before = self.finals.clone();
        let start = self.code.position();
        self.protected_writes.push(Default::default());
        let outer = self.thrown.replace(vec![]);
        let normal = self.block(body)?;
        let body_exceptions = std::mem::replace(&mut self.thrown, outer).unwrap();
        let writes = self.protected_writes.pop().unwrap();
        let protected = self.resources.pop().unwrap();
        let empty = cleanup_span.is_some() && self.code.empty_since(start);
        if start == self.code.position() {
            self.code.op(0x00, 0);
        }
        let end = self.code.position();
        let mut paths = vec![];
        if normal {
            paths.push(self.code.jump(0xa7, 0));
        }
        let has_return = !protected.returns.is_empty();
        if has_return {
            self.land_all(protected.returns)?;
            self.code.integer(1, self.pool);
            self.code.store(action, &Type::Int)?;
            paths.push(self.code.jump(0xa7, 0));
        }
        for (i, (_, edge, _)) in protected.branches.iter().enumerate() {
            self.land(*edge)?;
            self.code.integer(i as i32 + 2, self.pool);
            self.code.store(action, &Type::Int)?;
            paths.push(self.code.jump(0xa7, 0));
        }
        let has_paths = !paths.is_empty();
        let handler = |ctx: &mut Self| -> Result<()> {
            ctx.source_line(cleanup_span.map(|(first, _)| first));
            ctx.code.handler(
                start,
                end,
                "java/lang/Throwable",
                ctx.locals.iter().map(|(_, t)| t.clone()).collect(),
            );
            ctx.code.store(primary, &throwable)
        };
        if has_paths {
            self.land_all(paths)?;
        } else {
            handler(self)?;
        }
        let entry = self.code.position();
        let normal_state = self.finals.clone();
        self.finals.merge(before);
        self.finals.possible.extend(writes.possible);
        self.finals.local_writes.extend(writes.local_writes);
        for (_, _, state) in &protected.branches {
            self.finals.merge(state.clone());
        }
        let cleanup_entry = self.finals.clone();
        if empty {
            self.code.discard_empty_try(prologue);
            self.truncate_locals(scope);
        }
        let falls = cleanup(self)?;
        let dispatch = self.code.position();
        let mut rethrow = None;
        if falls {
            for event in body_exceptions {
                self.escape(event)?;
            }
            if has_paths {
                self.code.load(primary, &throwable)?;
                rethrow = Some(self.code.jump(0xc7, -1));
                let branch_count = protected.branches.len();
                for (i, (target, _, state)) in protected.branches.into_iter().enumerate() {
                    let next = if normal || has_return || i + 1 < branch_count {
                        self.code.load(action, &Type::Int)?;
                        self.code.integer(i as i32 + 2, self.pool);
                        Some(self.code.jump(0xa0, -2))
                    } else {
                        None
                    };
                    let mut after = self.finals.clone();
                    after.resume_after_cleanup(&state, &cleanup_entry);
                    self.branch_to(target, after)?;
                    if let Some(next) = next {
                        self.land(next)?;
                    }
                }
                if has_return {
                    for (name, offset) in protected.missing_return_fields {
                        if !self.finals.definite.contains(&name) {
                            self.missing_return_field(&name, offset);
                        }
                    }
                    let continuing = if normal {
                        self.code.load(action, &Type::Int)?;
                        Some(self.code.jump(0x99, -1))
                    } else {
                        None
                    };
                    self.code.mark_line(protected.return_line);
                    if let Some(slot) = value {
                        self.code.load(slot, &self.method.ret)?;
                    }
                    self.emit_return_at(protected.return_line)?;
                    if let Some(edge) = continuing {
                        self.land(edge)?;
                    }
                }
            }
        }
        let continuing = (normal && falls).then(|| {
            self.source_line(cleanup_span.map(|(_, end)| end));
            self.code.jump(0xa7, 0)
        });
        if has_paths {
            handler(self)?;
            self.code.goto(entry)?;
        }
        if falls {
            if let Some(edge) = rethrow {
                self.land(edge)?;
            }
            self.source_line(cleanup_span.map(|(_, end)| end));
            self.code.load(primary, &throwable)?;
            self.code.op(0xbf, -1);
        }
        if let Some(edge) = continuing {
            self.land(edge)?;
        }
        if normal {
            self.finals
                .resume_after_cleanup(&normal_state, &cleanup_entry);
        }
        if empty {
            self.code.discard_empty_try(dispatch);
        }
        self.truncate_locals(scope);
        Ok(normal && falls)
    }

    fn existing_resource(&mut self, init: &Expr) -> Result<Option<Type>> {
        let (receiver, name) = match init {
            Expr::Name(name, _) if self.slot(name).is_some() => {
                let unassigned = self.finals.unassigned.contains(name);
                let ty = self.expr(init)?;
                if self.discard_failed_value(init, &ty) {
                    return Ok(None);
                }
                if !unassigned {
                    self.remember_capture(
                        name,
                        init.member_offset()
                            .into_iter()
                            .map(|p| (p, CaptureKind::Resource)),
                    )?;
                }
                return Ok(Some(ty));
            }
            Expr::Name(name, _) => (None, name),
            Expr::Field(base, name, _) => (Some(base.as_ref()), name),
            Expr::This(_) | Expr::EnclosingThis(..) => {
                let ty = self.expr(init)?;
                return Ok((!self.discard_failed_value(init, &ty)).then_some(ty));
            }
            _ => return Err("expected a resource variable".into()),
        };
        let field = self.field_access(receiver, name, init.member_offset(), FieldUse::Read)?;
        if matches!(field, Member::Missing) {
            return Ok(None);
        }
        if !matches!(field, Member::Field(_, f, _, _, _) if f.flags & FINAL != 0) {
            self.flow_issue(
                init.member_offset(),
                BodyError::InvalidCapture(CaptureKind::Resource, name.clone()),
                || CaptureKind::Resource.message(name, false),
            )?;
        }
        self.load_field(field, receiver, name, init.member_offset())
            .map(Some)
    }

    pub(super) fn resource(
        &mut self,
        local: Option<&LocalDecl>,
        init: &Expr,
        body: &[Statement],
        site: ResourceSite,
    ) -> Result<bool> {
        let offset = site.variable;
        let scope = self.locals.len();
        let temporary = format!("<resource:{scope}>");
        let name = local.map_or(temporary.as_str(), |decl| decl.name.as_str());
        self.initializing = local.map(|decl| decl.name.clone());
        let declaring = std::mem::replace(&mut self.declaring, self.initializing.clone());
        let ty = match local {
            None => match self.existing_resource(init)? {
                Some(ty) => ty,
                None => {
                    self.declaring = declaring;
                    return self.block(body);
                }
            },
            Some(LocalDecl { ty: Some(ty), .. }) => {
                self.checked_expr(init, ty)?;
                ty.clone()
            }
            Some(_) => {
                let ty = self.expr(init)?;
                if ty == Type::Null {
                    return Err("cannot infer resource type from null".into());
                }
                ty
            }
        };
        self.initializing = None;
        self.declaring = declaring;
        check_type(&ty, self.classes)?;
        let slot = self.declare_validated_at(name, &ty, local.map(|decl| decl.name_offset))?;
        self.code.store(slot, &ty)?;
        if !assignable(
            self.classes,
            &ty,
            &Type::Object("java/lang/AutoCloseable".into()),
        )? {
            let actual = crate::diagnostics::TypePrinter::new(self.classes).print(&ty);
            self.case_error(offset, BodyError::MethodDeclaration(format!(
                "compiler.err.prob.found.req: (compiler.misc.try.not.applicable.to.type: (compiler.misc.inconvertible.types: {actual}, java.lang.AutoCloseable))"
            )))?;
            if local.is_some() {
                self.final_locals
                    .insert(name.into(), (self.loops.len(), AssignmentError::Resource));
            }
            let normal = self.block(body)?;
            self.truncate_locals(scope);
            return Ok(normal);
        }
        let (close, recovered_throws) = if let Some(CloseError { raw, plain, thrown }) =
            self.resource_close_error(&ty, site.statement)?
        {
            if let Some(errors) = &mut self.diagnostics {
                errors.push(BodyDiagnostic {
                    offset: site.statement,
                    kind: BodyError::FlowException(raw),
                });
            } else if !self.probing_types {
                self.classes
                    .plain_flow
                    .borrow_mut()
                    .push((site.statement, plain));
            }
            (None, thrown)
        } else {
            (Some(name), vec![])
        };
        let scope_start = self.code.position();
        if self.classes.debug.vars && local.is_some() {
            self.code.start_local(self.locals.len(), slot, name, &ty);
        }
        let lint_resource = self.classes.lint_try && self.pool.emitting && local.is_some();
        if lint_resource {
            if close.is_some() {
                warn_interrupted_close(self.classes, &ty, offset, site.statement)?;
            }
            self.resource_uses.insert(name.into(), Default::default());
        }
        let value = self.begin_cleanup(Some(name))?;
        let ret = &self.method.ret;
        let start = self.code.position();
        let outer = self.thrown.replace(vec![]);
        let normal = self.block(body)?;
        let body_exceptions = std::mem::replace(&mut self.thrown, outer).unwrap();
        if lint_resource
            && let Some(used) = self.resource_uses.remove(name)
            && !used.get()
            && !name.starts_with("<unnamed:")
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::UnusedResource(name.into(), site),
                });
        }
        let resource = self.resources.pop().unwrap();
        if self.code.position() == start {
            self.code.op(0x00, 0);
        }
        let end = self.code.position();
        let normal_exit = if normal {
            self.close_resource(slot, close)?;
            Some(self.code.jump(0xa7, 0))
        } else {
            None
        };

        for (destination, edge, state) in resource.branches {
            self.land(edge)?;
            self.close_resource(slot, close)?;
            self.branch_to(destination, state)?;
        }

        if !resource.returns.is_empty() {
            for (name, offset) in resource.missing_return_fields {
                self.missing_return_field(&name, offset);
            }
            self.land_all(resource.returns)?;
            self.close_resource(slot, close)?;
            if let Some(v) = value {
                self.code.load(v, ret)?;
            }
            self.emit_return_at(resource.return_line)?;
        }

        let throwable = "java/lang/Throwable";
        self.code.handler(
            start,
            end,
            throwable,
            self.locals.iter().map(|(_, t)| t.clone()).collect(),
        );
        let primary = self.declare(
            &format!("<primary:{scope}>"),
            &Type::Object(throwable.into()),
        )?;
        self.code.local(0x3a, primary, -1)?;
        let close_start = self.code.position();
        for event in self
            .close_resource(slot, close)?
            .into_iter()
            .chain(recovered_throws)
        {
            self.escape(event.at_close(local.map(|decl| decl.name.as_str()), offset))?;
        }
        for event in body_exceptions {
            self.escape(event)?;
        }
        let close_end = self.code.position();
        let rethrow = self.code.jump(0xa7, 0);
        self.code.handler(
            close_start,
            close_end,
            throwable,
            self.locals.iter().map(|(_, t)| t.clone()).collect(),
        );
        self.code.local(0x19, primary, 1)?;
        self.code.op(0x5f, 0);
        let suppress = self
            .pool
            .method(throwable, "addSuppressed", "(Ljava/lang/Throwable;)V");
        self.code.indexed(0xb6, suppress, -2);
        self.land(rethrow)?;
        self.code.local(0x19, primary, 1)?;
        self.code.op(0xbf, -1);
        if let Some(local) = local
            && !local.annotations.is_empty()
        {
            self.code.annotate_local(
                local,
                (scope_start, slot),
                classfile::LocalTarget::Resource,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
        }
        self.truncate_locals(scope);
        if let Some(exit) = normal_exit {
            self.land(exit)?;
        }
        Ok(normal)
    }
}
