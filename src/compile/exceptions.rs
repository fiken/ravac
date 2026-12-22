use super::*;

#[derive(Clone, PartialEq)]
pub(crate) struct Thrown {
    pub(super) ty: Type,
    offset: Option<usize>,
    resource: Option<String>,
    /// Flow's `thrownInTry` also holds RuntimeException and Error.
    pub(super) unchecked_try: bool,
}

impl Thrown {
    pub(super) fn new(ty: Type, offset: Option<usize>) -> Self {
        Self {
            ty,
            offset,
            resource: None,
            unchecked_try: false,
        }
    }
    pub(super) fn at_close(mut self, name: Option<&str>, offset: usize) -> Self {
        self.offset = Some(offset);
        self.resource = name.map(str::to_owned);
        self
    }
}
impl Catch {
    fn site(&self, alt: &CatchType) -> usize {
        if self.alternatives.len() == 1 {
            self.offset
        } else {
            alt.offset
        }
    }
}
impl Context<'_, '_> {
    fn unchecked_catch(&self, name: &str) -> Result<bool> {
        Ok(
            matches!(name, "java/lang/Exception" | "java/lang/Throwable")
                || self
                    .classes
                    .is_subtype(name, "java/lang/RuntimeException")?
                || self.classes.is_subtype(name, "java/lang/Error")?,
        )
    }
    fn exception_error(
        &mut self,
        offset: usize,
        kind: BodyError,
        description: impl FnOnce() -> String,
    ) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        if let Some(errors) = &mut self.diagnostics {
            errors.push(BodyDiagnostic { offset, kind });
            Ok(())
        } else {
            Err(description())
        }
    }
    pub(super) fn enclosing_throws(&self) -> Result<Vec<Type>> {
        Ok(match self.lambda_throws {
            Some(types) => types.to_vec(),
            None if self.method.exceptions.is_empty() => vec![],
            None => generics::declared_throws(
                self.classes,
                self.class,
                Some(&types::instance_type(self.classes, self.class)?),
                self.method,
            ),
        })
    }
    /// Runs `f` for a guard, which javac's `FlowAnalyzer` does not scan.
    pub(super) fn unscanned<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let thrown = self.thrown.take();
        let outer = std::mem::replace(&mut self.ignore_thrown, true);
        let result = f(self);
        self.ignore_thrown = outer;
        self.thrown = thrown;
        result
    }

    pub(super) fn escape(&mut self, event: Thrown) -> Result<()> {
        // javac's Flow asks first whether the exception is checked.
        if let Some(name) = event.ty.class_name()
            && !self.classes.recover_missing
            && let Some(missing) = self.classes.missing_supertype_of(&name)?
        {
            let missing = self.classes.missing_class_name(&missing).to_owned();
            if self.diagnostics.is_none() || self.probing_types {
                return Err(crate::classpath::completion::unknown_class_error(&missing));
            }
            if let Some(offset) = event.offset {
                return self.flow_issue(Some(offset), BodyError::FlowBadClass(missing), String::new);
            }
        }
        if let Some(events) = &mut self.thrown {
            if !events.contains(&event) {
                events.push(event)
            }
            return Ok(());
        }
        if self.ignore_thrown {
            return Ok(());
        }
        let name = event.ty.class_name().ok_or("invalid exception type")?;
        if self.classes.recover_missing && self.classes.find(&name)?.is_none() {
            return Ok(());
        }
        match self.anonymous_initializer_escape(&name, &event)? {
            Some(true) => return Ok(()),
            Some(false) => {}
            None => {
                for allowed in self
                    .catches
                    .iter()
                    .map(String::as_str)
                    .chain(["java/lang/RuntimeException", "java/lang/Error"])
                {
                    if self.classes.is_subtype(&name, allowed)? {
                        return Ok(());
                    }
                }
                if !self.method.exceptions.is_empty() {
                    for allowed in self.enclosing_throws()? {
                        if types::assignable(self.classes, &event.ty, &allowed)? {
                            return Ok(());
                        }
                    }
                }
            }
        }
        let display =
            crate::diagnostics::print_types(self.classes, std::slice::from_ref(&event.ty));
        // javac compares the positions of the exception and the class.
        let default = event.offset.is_some()
            && event.offset == self.class.hierarchy_sites.as_ref().map(|sites| sites.declaration);
        let key = if default {
            "compiler.err.unreported.exception.default.constructor"
        } else {
            "compiler.err.unreported.exception.need.to.catch.or.throw"
        };
        let message = match &event.resource {
            Some(local) => {
                format!("compiler.err.unreported.exception.implicit.close: {display}, {local}")
            }
            None => format!("{key}: {display}"),
        };
        let kind = match self.lambda_end {
            Some(end) => BodyError::LambdaException(message, end),
            None => BodyError::FlowException(message),
        };
        if self.diagnostics.is_some()
            && !self.probing_types
            && let Some(offset) = event.offset
            && let Some(uncaught) = &mut self.uncaught
        {
            uncaught.push(BodyDiagnostic { offset, kind });
            return Ok(());
        }
        let plain = crate::diagnostics::TypePrinter::new(self.classes)
            .plain()
            .print(&event.ty);
        self.flow_issue(event.offset, kind, || match &event.resource {
            Some(local) => msg!("compiler.err.unreported.exception.implicit.close", plain, local),
            None => msg!(key, plain),
        })
    }
    fn anonymous_initializer_escape(&self, name: &str, event: &Thrown) -> Result<Option<bool>> {
        if !matches!(self.method.name.as_str(), "<init>" | "<clinit>") {
            return Ok(None);
        }
        let Some(anon) = &self.class.anonymous else {
            return Ok(None);
        };
        let Some(handlers) = anon.enclosing_handlers.get() else {
            return Ok(None);
        };
        if self
            .classes
            .is_subtype(name, "java/lang/RuntimeException")?
            || self.classes.is_subtype(name, "java/lang/Error")?
        {
            return Ok(Some(true));
        }
        let mut handled = false;
        for allowed in handlers {
            handled |= types::assignable(self.classes, &event.ty, allowed)?;
        }
        let mut thrown = anon.initializer_thrown.borrow_mut();
        if !thrown.contains(event) {
            thrown.push(event.clone());
        }
        Ok(Some(handled))
    }

    pub(super) fn try_catch(
        &mut self,
        body: &[Statement],
        catches: &[Catch],
        end: usize,
    ) -> Result<bool> {
        let tree_end = catches.last().map_or(end, |c| c.body_end);
        let falls = self
            .try_catch_exits(body, catches, None, (end, tree_end))?
            .0;
        let caught: Vec<_> = catches
            .iter()
            .flat_map(|c| &c.alternatives)
            .map(|a| a.name.as_str())
            .collect();
        self.unchecked_try_escape(&caught)?;
        Ok(falls)
    }

    /// Flow adds RuntimeException and Error to what a `try` throws, so they reach an anonymous
    /// class constructor's `throws` unless a catch takes them.
    pub(super) fn unchecked_try_escape(&mut self, caught: &[&str]) -> Result<()> {
        if self.method.name != "<init>" || self.probing_types {
            return Ok(());
        }
        let Some(anon) = &self.class.anonymous else {
            return Ok(());
        };
        if anon.enclosing_handlers.get().is_none() {
            return Ok(());
        }
        for name in ["java/lang/Error", "java/lang/RuntimeException"] {
            let mut handled = false;
            for catch in caught
                .iter()
                .copied()
                .chain(self.catches.iter().map(String::as_str))
            {
                handled |= self.classes.is_subtype(name, catch)?;
            }
            if handled {
                continue;
            }
            let mut event = Thrown::new(Type::Object(name.into()), None);
            event.unchecked_try = true;
            let mut thrown = anon.initializer_thrown.borrow_mut();
            if !thrown.contains(&event) {
                thrown.push(event);
            }
        }
        Ok(())
    }

    /// Compiles a `try` with catches, copying the finalizer of cleanup entry `finally` where the
    /// body or a catch completes normally. Returns the jumps past the handlers.
    pub(super) fn try_catch_exits(
        &mut self,
        body: &[Statement],
        catches: &[Catch],
        finally: Option<usize>,
        ends: (usize, usize),
    ) -> Result<(bool, Vec<usize>)> {
        let tries = self.tries;
        self.tries += usize::from(!catches.is_empty());
        let ungenerated = self.ungenerated.len();
        let exits = self.caught_exits(body, catches, finally, ends);
        while self.ungenerated.len() > ungenerated {
            self.end_ungenerated();
        }
        self.tries = tries;
        exits
    }

    fn caught_exits(
        &mut self,
        body: &[Statement],
        catches: &[Catch],
        finally: Option<usize>,
        (body_end, tree_end): (usize, usize),
    ) -> Result<(bool, Vec<usize>)> {
        let outer = self.catches.len();
        let mut invalid = false;
        let mut common_types = vec![];
        let mut rejected = vec![];
        for catch in catches {
            let group = self.catches.len();
            let first_diagnostic = self.diagnostic_count();
            let mut common = None;
            for alternative in &catch.alternatives {
                let exception = &alternative.name;
                if alternative.erroneous {
                    invalid = true;
                    rejected.push(alternative.offset);
                    continue;
                }
                let missing =
                    self.classes.recover_missing && self.classes.find(exception)?.is_none();
                if missing || !self.classes.is_subtype(exception, "java/lang/Throwable")? {
                    if !missing {
                        self.exception_error(
                            alternative.offset,
                            BodyError::TypeMismatch(
                                Type::Object(exception.clone().into()),
                                Type::Object("java/lang/Throwable".into()),
                            ),
                            || format!("{exception} is not throwable"),
                        )?;
                    }
                    invalid = true;
                    rejected.push(alternative.offset);
                    continue;
                }
                // Attr checks the alternatives of one catch before Flow checks earlier catches.
                for index in (group..self.catches.len()).chain(outer..group) {
                    let previous = &self.catches[index];
                    let sub = self.classes.is_subtype(exception, previous)?;
                    if index >= group && (sub || self.classes.is_subtype(previous, exception)?) {
                        let (small, large) = if sub {
                            (exception, previous)
                        } else {
                            (previous, exception)
                        };
                        let msg = format!(
                            "compiler.err.multicatch.types.must.be.disjoint: {}, {}",
                            self.classes.symbol_name(small),
                            self.classes.symbol_name(large)
                        );
                        self.exception_error(
                            alternative.offset,
                            BodyError::Exception(msg),
                            || format!("overlapping catch types for {exception}"),
                        )?;
                        invalid = true;
                        break;
                    } else if sub {
                        let msg = format!(
                            "compiler.err.except.already.caught: {}",
                            self.classes.symbol_name(exception)
                        );
                        self.flow_issue(
                            Some(catch.site(alternative)),
                            BodyError::FlowException(msg),
                            || format!("{exception} already caught"),
                        )?;
                        invalid = true;
                        break;
                    }
                }
                let mut parent = common.unwrap_or(exception.as_str());
                while !self.classes.is_subtype(exception, parent)? {
                    parent = self
                        .classes
                        .get(parent)?
                        .parent
                        .as_deref()
                        .ok_or("invalid exception hierarchy")?;
                }
                common = Some(parent);
                self.catches.push(exception.clone());
            }
            let diagnostics = self
                .diagnostics
                .as_mut()
                .map(|d| d.split_off(first_diagnostic));
            common_types.push((common, diagnostics));
        }
        let initial = self.finals.clone();
        // javac's genTry reads the position before and after the body. Lower drops an empty one.
        if body.is_empty() {
            self.code.set_pending_line(None);
        } else {
            self.code.resolve_pending();
        }
        let covered = self.coverage_start();
        let start = self.code.position();
        self.protected_writes.push(Default::default());
        let enclosing = self.thrown.replace(vec![]);
        self.push_catches();
        let normal = self.handler_block(body, Some(body_end));
        if !body.is_empty() {
            self.code.resolve_pending();
        }
        self.cover_block(covered, Some(body_end), coverage::BLOCK);
        let gaps = self.pop_catches();
        let normal = normal?;
        let thrown = std::mem::replace(&mut self.thrown, enclosing).unwrap();
        let mut handled = vec![false; thrown.len()];
        let mut writes = self.protected_writes.pop().unwrap();
        let mut dead_writes = self.take_dead_writes();
        writes.keep_dead_writes(&dead_writes);
        if finally.is_some()
            && let Some(outer) = self.protected_writes.last_mut()
        {
            outer.keep_dead_writes(&dead_writes);
            if normal {
                outer.possible.extend(self.finals.possible.iter().cloned());
                outer.local_writes.extend(self.finals.local_writes.iter().cloned());
            }
        }
        if normal {
            writes
                .local_writes
                .extend(self.finals.local_writes.iter().cloned());
        }
        let empty = self.code.empty_since(start);
        let checkpoint = empty.then(|| self.pool.checkpoint());
        let outer_discard = self.discarded_catch;
        self.discarded_catch |= empty;
        let end = if empty { start } else { self.code.position() };
        self.catches.truncate(outer);
        let mut exits = vec![];
        let mut joined = normal.then(|| self.finals.clone());
        if normal && !empty {
            self.finish_protected(finally, true, (body_end, tree_end), &mut exits)?;
            if let Some(state) = &joined {
                self.finals = state.clone();
            }
        }
        if empty {
            // Gen skips the handlers of an empty range.
            self.begin_ungenerated();
        }
        // Lower drops the handlers of an empty body.
        let dropped = body.is_empty().then(|| self.pool.lambda_mark());
        if dropped.is_some() {
            self.code.pruned += 1;
            if !self.probing_types && self.pool.emitting {
                for catch in catches {
                    self.omit_dead_statements(catch.body.clone());
                }
            }
        }
        let mut ranges = vec![];
        let mut segment = start;
        for gap in gaps.chunks(2) {
            ranges.push((segment, gap[0]));
            segment = gap[1];
        }
        if segment < end {
            ranges.push((segment, end));
        }
        let outer_events = self.thrown.replace(vec![]);
        for (i, (catch, (common, pending))) in catches.iter().zip(common_types).enumerate() {
            if let (Some(errors), Some(pending)) = (&mut self.diagnostics, pending) {
                errors.extend(pending);
            }
            self.finals = initial.clone();
            self.finals.possible.extend(writes.possible.iter().cloned());
            self.finals
                .local_writes
                .extend(writes.local_writes.iter().cloned());
            let valid = || {
                catch
                    .alternatives
                    .iter()
                    .filter(|a| !rejected.contains(&a.offset))
            };
            let frame_type = common.unwrap_or("java/lang/Throwable");
            let counts = self.code.annotation_counts();
            self.code.annotate_catch(
                &catch.alternatives,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
            if ranges.is_empty() {
                // javac generates no handler, so the annotations have no target.
                self.code.truncate_annotations(counts);
            }
            self.code.try_site = catch.offset;
            self.code.handlers(
                ranges.iter().flat_map(|&(start, end)| {
                    valid().map(move |alternative| (start, end, alternative.name.as_str()))
                }),
                frame_type,
                self.frame_locals(),
            );
            let alternatives: Vec<_> = valid().map(|a| Type::Object(a.name.clone().into())).collect();
            let ty = match alternatives.as_slice() {
                [] if catch.alternatives.len() > 1 => Type::Null,
                [] => Type::Object(catch.alternatives[0].name.clone().into()),
                [single] => single.clone(),
                _ => types::common_reference_type(self.classes, &alternatives)
                    .filter(|t| t.erased().declared_name() == common)
                    .unwrap_or_else(|| Type::Object(frame_type.into())),
            };
            let slot = self.declare_validated_at(&catch.name, &ty, Some(catch.name_offset))?;
            self.share_address(catch.name_offset, &catch.name);
            let mut caught = vec![];
            for alternative in valid() {
                let name = &alternative.name;
                let mut matched = vec![];
                let start = caught.len();
                for (i, event) in thrown.iter().enumerate() {
                    let thrown_name = event.ty.class_name().unwrap();
                    let sub = self.classes.is_subtype(&thrown_name, name)?;
                    if !sub && !self.classes.is_subtype(name, &thrown_name)? {
                        continue;
                    }
                    if !handled[i] {
                        caught.push(if sub {
                            event.ty.clone()
                        } else {
                            Type::Object(name.clone().into())
                        });
                        handled[i] = sub;
                    }
                    if !matched.contains(&event.ty) {
                        matched.push(event.ty.clone());
                    }
                }
                if !invalid && caught.len() == start && !self.ignore_thrown && !self.unchecked_catch(name)? {
                    let offset = catch.site(alternative);
                    if matched.is_empty() {
                        let msg = format!(
                            "compiler.err.except.never.thrown.in.try: {}",
                            self.classes.symbol_name(name)
                        );
                        self.flow_issue(Some(offset), BodyError::FlowException(msg), || {
                            format!("{name} is never thrown in try block")
                        })?;
                    } else if self.pool.emitting {
                        self.classes
                            .warnings
                            .borrow_mut()
                            .push(crate::lint::Warning {
                                offset,
                                kind: crate::lint::WarningKind::UnreachableCatch(matched),
                            });
                    }
                }
            }
            if catch.effectively_final || catch.readonly {
                self.rethrow_types.insert(catch.name.clone(), caught);
            }
            if catch.readonly {
                let error = if catch.alternatives.len() > 1 {
                    AssignmentError::MultiCatch
                } else {
                    AssignmentError::FinalParameter
                };
                self.final_locals
                    .insert(catch.name.clone(), (self.loops.len(), error));
                self.finals.local_writes.insert(catch.name.clone());
            }
            let caught = self.locals.last().unwrap().1.clone();
            self.source_line(Some(catch.offset));
            self.code.store(slot, &caught)?;
            let start = self.code.position();
            let covered = self.coverage_start();
            self.push_catches();
            let falls = self.block_to(&catch.body, Some(catch.body_end));
            self.pop_catches();
            let falls = falls?;
            dead_writes.extend(self.take_dead_writes());
            self.cover_block(covered, Some(catch.body_end), coverage::BLOCK);
            // javac's endScopes for the parameter reads the position.
            self.code.resolve_pending();
            if falls {
                if let Some(state) = &mut joined {
                    state.merge(self.finals.clone());
                } else {
                    joined = Some(self.finals.clone());
                }
            }
            self.locals.pop();
            if self.classes.debug.vars && !catch.name.starts_with('<') {
                self.code.local_range(start, slot, &catch.name, &ty);
            }
            self.rethrow_types.remove(&catch.name);
            if falls && !(empty && finally.is_some()) {
                let state = self.finals.clone();
                let jump = finally.is_some() || i + 1 < catches.len();
                self.finish_protected(finally, jump, (catch.body_end, tree_end), &mut exits)?;
                self.finals = state;
            } else if !falls {
                self.source_line(Some(catch.body_end));
            }
        }
        let catch_events = std::mem::replace(&mut self.thrown, outer_events).unwrap();
        for (event, handled) in thrown.into_iter().zip(handled) {
            if !handled {
                self.escape(event)?;
            }
        }
        for event in catch_events {
            self.escape(event)?;
        }
        if let Some(lambdas) = dropped {
            self.drop_pruned_lambdas(lambdas);
        }
        if empty {
            self.end_ungenerated();
            exits.clear();
        }
        let continues = joined.is_some();
        self.finals = joined.unwrap_or(initial);
        self.dead_writes = dead_writes;
        if finally.is_none() && continues {
            self.protect_writes();
        }
        if finally.is_none() {
            self.land_all(std::mem::take(&mut exits))?;
        }
        self.discarded_catch = outer_discard;
        if let Some(checkpoint) = checkpoint {
            self.pool.discard_unused(checkpoint);
            self.code.set_pending_line(None);
            if !body.is_empty() {
                // `endFinalizerGap` reads the position.
                self.source_line(Some(tree_end));
                self.code.resolve_pending();
            }
        }
        Ok((continues, exits))
    }
}
