use super::*;

pub(super) struct CloseError {
    pub(super) raw: String,
    pub(super) plain: String,
    pub(super) thrown: Vec<Thrown>,
}

/// javac's `GenContext` for a statement whose finalizer runs on exits that leave it.
pub(super) struct Cleanup {
    pub(super) resource_name: Option<String>,
    finalizer: Finalizer,
    scope: CopyScope,
    /// The variables not definitely assigned before the statement.
    unassigned: HashSet<String>,
    /// javac's `gaps`: ranges of finalizer copies excluded from the handlers.
    pub(super) gaps: Vec<usize>,
    missing_return_fields: Vec<(String, Option<usize>)>,
    pub(super) branches: Vec<(BranchTarget, usize, FinalAssignments)>,
}

impl Cleanup {
    pub(super) fn pending_branches(&self) -> usize {
        self.branches.len()
    }
    pub(super) fn repeat_branches(&mut self, from: usize, written: &[String]) {
        for (_, _, state) in self.branches.iter_mut().skip(from) {
            state.local_writes.extend(written.iter().cloned());
        }
    }
}

enum Finalizer {
    /// A `try` without `finally`, which only records gaps.
    Catches,
    Monitor(usize),
    Resource {
        slot: usize,
        close: Option<String>,
        checked: bool,
        body_end: usize,
    },
    /// Statements that outlive the cleanup entry.
    Finally {
        body: *const [Statement],
        end: usize,
    },
}

struct CatchAll {
    site: usize,
    handler: usize,
    exception: usize,
    reserved: usize,
    first_slot: usize,
    segment: usize,
}

/// Lengths of the scopes enclosing the statement, which its finalizer sees.
#[derive(Clone, Copy)]
struct CopyScope {
    locals: usize,
    catches: usize,
    loops: usize,
    breaks: usize,
    labels: usize,
    yields: usize,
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
        let interfaces = types::interfaces(owner, &supers, classes)?;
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
                            .map(|name| Type::Object(name.into()))
                            .collect()
                    });
                let mut possible = false;
                for exception in &throws {
                    possible |= types::assignable(classes, &interrupted, exception)?;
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

impl Cleanup {
    /// The resource variable's slot, to tell it from a later duplicate of its name.
    pub(super) fn resource_slot(&self) -> Option<usize> {
        match self.finalizer {
            Finalizer::Resource { slot, .. } => Some(slot),
            _ => None,
        }
    }
}

impl Context<'_, '_> {
    pub(super) fn is_resource_variable(&self, name: &str) -> Result<bool> {
        if self.slot(name).is_some() {
            return Ok(self.resource_uses.contains_key(&*self.local_key(name)));
        }
        Ok(self
            .lexical_field(name)?
            .and_then(|f| f.capture)
            .is_some_and(|c| c.resource_use.is_some()))
    }

    fn copy_scope(&self) -> CopyScope {
        CopyScope {
            locals: self.locals.len(),
            catches: self.catches.len(),
            loops: self.loops.len(),
            breaks: self.breaks.len(),
            labels: self.labels.len(),
            yields: self.yields.len(),
        }
    }

    /// Runs `f`, and leaves the jump targets and finalizers it has open if it fails.
    pub(super) fn recovering_targets<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let scope = self.copy_scope();
        let resources = self.resources.len();
        let protected = self.protected_writes.len();
        let result = f(self);
        if result.is_err() {
            self.catches.truncate(scope.catches);
            self.loops.truncate(scope.loops);
            self.breaks.truncate(scope.breaks);
            self.labels.truncate(scope.labels);
            self.yields.truncate(scope.yields);
            self.resources.truncate(resources);
            self.protected_writes.truncate(protected);
        }
        result
    }

    fn push_cleanup(&mut self, finalizer: Finalizer, resource_name: Option<String>) -> usize {
        let scope = self.copy_scope();
        self.resources.push(Cleanup {
            resource_name,
            finalizer,
            scope,
            unassigned: self.finals.unassigned.clone(),
            gaps: vec![],
            missing_return_fields: vec![],
            branches: vec![],
        });
        self.resources.len() - 1
    }

    pub(super) fn push_catches(&mut self) -> usize {
        self.push_cleanup(Finalizer::Catches, None)
    }

    pub(super) fn pop_catches(&mut self) -> Vec<usize> {
        self.resources.pop().unwrap().gaps
    }

    /// Whether leaving entries from `depth` runs code. With `values`, only a `finally` or resource
    /// close counts: a `monitorexit` keeps the operand stack.
    pub(super) fn crosses_cleanup(&self, depth: usize, values: bool) -> bool {
        self.resources[depth..].iter().any(|c| match c.finalizer {
            Finalizer::Catches => false,
            Finalizer::Monitor(_) => !values,
            _ => true,
        })
    }

    /// javac's `unwind`: runs the finalizers from the innermost entry down to `depth`. Returns
    /// whether the code is still reachable.
    pub(super) fn unwind(&mut self, depth: usize) -> Result<bool> {
        let line = self.code.pending_line();
        for index in (depth..self.resources.len()).rev() {
            if !self.finalize(index, true)? {
                return Ok(false);
            }
        }
        self.code.set_pending_line(line);
        Ok(true)
    }

    /// javac's `endFinalizerGaps`.
    pub(super) fn end_gaps(&mut self, depth: usize) {
        let position = self.code.position();
        for cleanup in &mut self.resources[depth..] {
            if cleanup.gaps.len() % 2 == 1 {
                self.code.settle_line();
                cleanup.gaps.push(position);
            }
        }
    }

    /// javac's `genFinalizer`.
    fn finalize(&mut self, index: usize, silent: bool) -> Result<bool> {
        if !self.code.alive() && self.code.skipped == 0 {
            return self.ungenerated(|s| s.finalize(index, silent));
        }
        let position = self.code.position();
        match &self.resources[index].finalizer {
            Finalizer::Catches => {
                // `genFinalizer` does nothing in dead code.
                if self.code.alive() {
                    self.code.resolve_pending();
                }
                let position = self.code.position();
                self.resources[index].gaps.push(position);
                Ok(true)
            }
            &Finalizer::Monitor(slot) => {
                self.code
                    .load(slot, &Type::Object("java/lang/Object".into()))?;
                self.code.op(0xc3, -1);
                let position = self.code.position();
                self.resources[index].gaps.push(position);
                Ok(true)
            }
            Finalizer::Resource {
                slot,
                close,
                checked,
                body_end,
            } => {
                let body_end = *body_end;
                let (slot, close, checked) = (*slot, close.clone(), *checked);
                self.code.settle_line();
                self.resources[index].gaps.push(position);
                self.source_line(Some(body_end));
                self.close_resource(slot, close.as_deref(), checked)?;
                self.code.set_pending_line(None);
                Ok(true)
            }
            &Finalizer::Finally { body, end } => {
                self.code.settle_line();
                self.resources[index].gaps.push(position);
                // SAFETY: the statements outlive the entry, which `try_finally` pops.
                let body = unsafe { &*body };
                self.finally_copy(index, body, end, silent)
            }
        }
    }

    pub(super) fn rename_local(&mut self, index: usize, name: String) -> String {
        let old = std::mem::replace(&mut self.locals[index].0, name);
        if self.virtual_locals.get(&old) == Some(&index) {
            self.virtual_locals.remove(&old);
            self.virtual_locals
                .insert(self.locals[index].0.clone(), index);
        }
        old
    }

    /// Compiles a copy of `finally` statements in the scope enclosing the `try`. A silent copy
    /// keeps the analysis state and drops its diagnostics: the catch-all copy reports them.
    fn finally_copy(
        &mut self,
        index: usize,
        body: &[Statement],
        end: usize,
        silent: bool,
    ) -> Result<bool> {
        let scope = self.resources[index].scope;
        let inner = self.resources.split_off(index);
        let before = &inner[0].unassigned;
        let loops = self.loops.split_off(scope.loops);
        let breaks = self.breaks.split_off(scope.breaks);
        let labels = self.labels.split_off(scope.labels);
        let yields = self.yields.split_off(scope.yields);
        let catches = self.catches.split_off(scope.catches);
        let empty_finallies = std::mem::take(&mut self.empty_finallies);
        let depth = self.locals.len();
        // Reserved slots keep their names: frames record unassigned bindings as `top`.
        let mut hidden = vec![];
        for i in scope.locals..depth {
            if !self.reserved_slot(i) {
                hidden.push((i, self.rename_local(i, format!("<hidden:{i}>"))));
            }
        }
        let result = if silent {
            let finals = self.finals.clone();
            if !self.reused_addresses.is_empty() {
                self.finals.unassigned.retain(|name| before.contains(name));
            }
            let flow = (
                self.reassigned.clone(),
                self.capture_uses.clone(),
                self.lambda_inputs.clone(),
                self.lambda_input_writes.clone(),
                self.final_locals.clone(),
                self.local_constants.clone(),
                self.rethrow_types.clone(),
                self.failed_value_site,
            );
            let thrown = self.thrown.replace(vec![]);
            let protected = self.protected_writes.clone();
            let missing = self.missing_return_fields.len();
            let write_sites = self.final_write_sites.len();
            let dead = (self.dead_code, self.recovering, self.take_dead_writes());
            let diagnostics = self.diagnostic_count();
            let uncaught = self.uncaught.as_ref().map_or(0, |u| u.len());
            let classes = self.classes;
            let warnings = classes.warnings.borrow().len();
            let plain_attr = classes.plain_attr.borrow().len();
            let plain_flow = classes.plain_flow.borrow().len();
            let lower = classes.lower_errors.borrow().len();
            let erasure = classes.erasure_errors.borrow().len();
            let preview = classes.preview_errors.borrow().len();
            let notes = classes.lambda_notes.borrow().len();
            let annotations = self.code.annotation_counts();
            let covered = self.coverage_start();
            let result = self.block_to(body, Some(end));
            self.cover_block(covered, Some(end), coverage::BLOCK);
            self.code.discard_finally_copy_sites(annotations);
            classes.lambda_notes.borrow_mut().truncate(notes);
            classes.preview_errors.borrow_mut().truncate(preview);
            classes.erasure_errors.borrow_mut().truncate(erasure);
            classes.lower_errors.borrow_mut().truncate(lower);
            classes.plain_flow.borrow_mut().truncate(plain_flow);
            classes.plain_attr.borrow_mut().truncate(plain_attr);
            classes.warnings.borrow_mut().truncate(warnings);
            if let Some(errors) = &mut self.uncaught {
                errors.truncate(uncaught);
            }
            if let Some(errors) = &mut self.diagnostics {
                errors.truncate(diagnostics);
            }
            (self.dead_code, self.recovering, self.dead_writes) = dead;
            self.final_write_sites.truncate(write_sites);
            self.missing_return_fields.truncate(missing);
            self.protected_writes = protected;
            self.thrown = thrown;
            (
                self.reassigned,
                self.capture_uses,
                self.lambda_inputs,
                self.lambda_input_writes,
                self.final_locals,
                self.local_constants,
                self.rethrow_types,
                self.failed_value_site,
            ) = flow;
            self.finals = finals;
            result
        } else {
            self.finally_block(body, end)
        };
        if self.locals.len() > depth {
            self.truncate_locals(depth);
        }
        for (i, name) in hidden {
            self.rename_local(i, name);
        }
        self.catches.extend(catches);
        self.empty_finallies = empty_finallies;
        self.yields.extend(yields);
        self.labels.extend(labels);
        self.breaks.extend(breaks);
        self.loops.extend(loops);
        self.resources.extend(inner);
        result
    }

    pub(super) fn branch_to(
        &mut self,
        destination: BranchTarget,
        mut state: FinalAssignments,
    ) -> Result<()> {
        self.exit_empty_finallies(destination, &mut state);
        let depth = match destination {
            BranchTarget::Yield(i, _) => self.yields[i].resources,
            BranchTarget::Break(i) => self.breaks[i].resources,
            BranchTarget::Continue(i) => self.loops[i].resources,
            BranchTarget::Label(i) => self.labels[i].exit.resources,
        };
        if let BranchTarget::Break(i) | BranchTarget::Continue(i) | BranchTarget::Label(i) =
            destination
        {
            let target = match destination {
                BranchTarget::Break(_) => &self.breaks[i],
                BranchTarget::Continue(_) => &self.loops[i],
                _ => &self.labels[i].exit,
            };
            if target.yields != self.yields.len() && !self.code.empty_stack() {
                return Err("break or continue cannot exit a switch expression".into());
            }
            if target.tries < self.tries {
                self.code.leave_try();
            }
        }
        if self.unwind(depth)? {
            let edge = self.code.jump(0xa7, 0);
            self.end_gaps(depth);
            self.route(destination, edge, state);
        } else {
            self.end_gaps(depth);
        }
        Ok(())
    }

    /// Delivers an exit's state to its target after the `finally` blocks it crosses.
    pub(super) fn route(
        &mut self,
        destination: BranchTarget,
        edge: usize,
        state: FinalAssignments,
    ) {
        let depth = match destination {
            BranchTarget::Yield(i, _) => self.yields[i].resources,
            BranchTarget::Break(i) => self.breaks[i].resources,
            BranchTarget::Continue(i) => self.loops[i].resources,
            BranchTarget::Label(i) => self.labels[i].exit.resources,
        };
        if let Some(cleanup) = self.resources[depth..]
            .iter_mut()
            .rev()
            .find(|c| matches!(c.finalizer, Finalizer::Finally { .. }))
        {
            cleanup.branches.push((destination, edge, state));
            return;
        }
        match destination {
            BranchTarget::Yield(i, value) => self.yields[i].exit_after_cleanup(edge, value, &state),
            BranchTarget::Break(i) => self.breaks[i].add(edge, &state),
            BranchTarget::Continue(i) => self.loops[i].add(edge, &state),
            BranchTarget::Label(i) => self.labels[i].exit.add(edge, &state),
        }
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
        if let Some(cleanup) = self
            .resources
            .iter_mut()
            .rev()
            .find(|c| matches!(c.finalizer, Finalizer::Finally { .. }))
        {
            cleanup.missing_return_fields.push((name.into(), offset));
        } else {
            self.missing_return_fields.push((name.into(), offset));
        }
    }

    /// Emits a return, whose instruction gets the line of the statement after any finalizers.
    pub(super) fn emit_return_at(&mut self, line: Option<u16>) -> Result<()> {
        let ty = self.method.ret.clone();
        let op = match ty {
            Type::Void => 0xb1,
            Type::Float => 0xae,
            Type::Double => 0xaf,
            Type::Long => 0xad,
            ref t if t.reference() => 0xb0,
            _ => 0xac,
        };
        if self.resources.is_empty() {
            self.code.mark_line(line);
            self.code.op(op, -ty.width());
            return Ok(());
        }
        // javac's `hasFinally`: only `try` finalizers need the value out of the way.
        let scope = self.locals.len();
        let temporary = if ty != Type::Void
            && self.resources.iter().any(|c| {
                matches!(
                    c.finalizer,
                    Finalizer::Finally { .. } | Finalizer::Resource { .. }
                )
            }) {
            let slot = self.declare(&format!("<return:{scope}>"), &ty)?;
            self.code.store(slot, &ty)?;
            Some(slot)
        } else {
            None
        };
        if self.unwind(0)? {
            self.code.mark_line(line);
            if let Some(slot) = temporary {
                self.code.load(slot, &ty)?;
            }
            self.code.op(op, -ty.width());
        }
        self.end_gaps(0);
        self.truncate_locals(scope);
        Ok(())
    }

    fn close_resource(
        &mut self,
        slot: usize,
        name: Option<&str>,
        checked: bool,
    ) -> Result<Vec<Thrown>> {
        let skip = if checked {
            self.code.local(0x19, slot, 1)?;
            Some(self.jump_if(0xc6, -1))
        } else {
            None
        };
        let outer = self.thrown.replace(vec![]);
        if let Some(name) = name {
            let result = self.call(Some(&Expr::Name(name.into(), None)), "close", &[])?;
            self.discard(&result);
        }
        let exceptions = std::mem::replace(&mut self.thrown, outer).unwrap();
        if let Some(skip) = skip {
            // The `goto` that ends the null check's `then` branch.
            self.code.settle_dropped_goto();
            self.land(skip)?;
            self.coverage_start();
        }
        Ok(exceptions)
    }

    /// Starts javac's catch-all handler for code from `start` minus `gaps`, with the exception
    /// stored in a new register segment.
    /// `site` is the offset of the protected block.
    fn begin_catch_all(
        &mut self,
        start: usize,
        gaps: &[usize],
        site: usize,
        line: usize,
    ) -> Result<CatchAll> {
        let handler = self.code.position();
        self.code.try_site = site;
        self.code.handlers(
            std::iter::empty(),
            "java/lang/Throwable",
            self.frame_locals(),
        );
        let mut segment = start;
        for gap in gaps.chunks(2) {
            self.code.catch_all(segment, gap[0], handler);
            segment = gap[1];
        }
        self.code.enter_catch_all(segment);
        let reserved = self.locals.len();
        // Each segment placeholder contributes one slot. Count the existing slots only once.
        let first_slot = self.local_slots();
        for _ in first_slot..self.code.max_locals {
            let name = format!("<segment:{}>", self.locals.len());
            self.locals.push((name, Type::Int));
        }
        self.source_line(Some(line));
        let throwable = Type::Object("java/lang/Throwable".into());
        let scope = self.locals.len();
        let exception = self.declare(&format!("<exception:{scope}>"), &throwable)?;
        self.code.store(exception, &throwable)?;
        Ok(CatchAll {
            site,
            handler,
            exception,
            reserved,
            first_slot,
            segment,
        })
    }

    /// Rethrows after the catch-all's finalizer copy, whose gap starts at `gap`.
    fn end_catch_all(
        &mut self,
        catch_all: CatchAll,
        gap: usize,
        falls: bool,
        line: usize,
    ) -> Result<()> {
        if falls {
            self.source_line(Some(line));
            self.code.load(
                catch_all.exception,
                &Type::Object("java/lang/Throwable".into()),
            )?;
            self.code.op(0xbf, -1);
        }
        self.code.try_site = catch_all.site;
        self.code.leave_catch_all();
        self.code
            .catch_all(catch_all.segment, gap, catch_all.handler);
        for slot in catch_all.first_slot..catch_all.exception {
            self.code.mark_reserved_local(slot, catch_all.handler);
        }
        self.truncate_locals(catch_all.reserved);
        Ok(())
    }

    pub(super) fn synchronized_block(
        &mut self,
        monitor: &Expr,
        body: &[Statement],
        (site, end): (usize, usize),
        offset: Option<usize>,
    ) -> Result<bool> {
        let scope = self.locals.len();
        let mut ty = self.materialized_expr(monitor)?;
        let null = ty == Type::Null && !self.failed_value(monitor) && !erroneous_value(monitor, &ty);
        if !ty.reference() || null {
            let Some(site) = offset else {
                return Err("synchronized requires a reference".into());
            };
            self.report_body_error(site, BodyError::TypeTestOperand(ty.clone()))?;
            self.discard(&ty);
            self.code.op(0x01, 1);
            ty = Type::Object("java/lang/Object".into());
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
        let index = self.push_cleanup(Finalizer::Monitor(slot), None);
        let start = self.code.position();
        let covered = self.coverage_start();
        let normal = self.block_to(body, Some(end))?;
        self.cover_block(covered, Some(end), coverage::BLOCK);
        self.source_line(Some(end));
        let exit = if normal {
            self.finalize(index, true)?;
            let edge = self.code.jump(0xa7, 0);
            self.end_gaps(index);
            Some(edge)
        } else {
            None
        };
        let gaps = self.resources[index].gaps.clone();
        let catch_all = self.begin_catch_all(start, &gaps, site, end)?;
        self.finalize(index, false)?;
        let gap = self.resources[index].gaps[gaps.len()];
        self.end_catch_all(catch_all, gap, true, end)?;
        self.resources.pop();
        self.truncate_locals(scope);
        if let Some(exit) = exit {
            self.land(exit)?;
        }
        self.code.resolve_pending();
        Ok(normal)
    }

    pub(super) fn try_finally(
        &mut self,
        body: &[Statement],
        cleanup: &[Statement],
        site: FinallySite,
    ) -> Result<bool> {
        let end = site.end;
        let first = cleanup
            .first()
            .and_then(|stmt| self.statement_position(stmt))
            .unwrap_or(site.start);
        let scope = self.locals.len();
        let index = self.push_cleanup(
            Finalizer::Finally {
                body: cleanup as *const [Statement],
                end,
            },
            None,
        );
        let before = self.finals.clone();
        let start = self.code.position();
        self.protected_writes.push(Default::default());
        let outer = self.thrown.replace(vec![]);
        let mut dropped = false;
        let (normal, exits) = match body {
            [
                Statement {
                    kind: Stmt::Try(inner, catches, body_end),
                    offset,
                    ..
                },
            ] => {
                self.source_line(*offset);
                dropped = inner.is_empty();
                self.try_catch_exits(inner, catches, Some(index), (*body_end, end))?
            }
            _ => self.try_catch_exits(body, &[], Some(index), (site.body_end, end))?,
        };
        let body_exceptions = std::mem::replace(&mut self.thrown, outer).unwrap();
        let writes = self.protected_writes.pop().unwrap();
        let empty = self.code.empty_since(start);
        let normal_state = self.finals.clone();
        self.finals.unassigned.clear();
        self.finals.possible.clear();
        self.finals.local_writes.clear();
        self.finals.merge(before);
        self.finals.possible.extend(writes.possible);
        self.finals.local_writes.extend(writes.local_writes);
        self.take_dead_writes();
        let recovering = std::mem::take(&mut self.recovering);
        let falls = if empty {
            // Like javac, a `try` without code leaves only its finalizer.
            let falls = self.finalize(index, false)?;
            self.source_line(Some(end).filter(|_| !dropped));
            falls
        } else {
            let gaps = self.resources[index].gaps.clone();
            let catch_all = self.begin_catch_all(start, &gaps, site.body, first)?;
            let falls = self.finalize(index, false)?;
            let gap = self.resources[index].gaps[gaps.len()];
            self.end_catch_all(catch_all, gap, falls, end)?;
            falls
        };
        self.recovering =
            falls && recovering || self.recovering && !falls && (recovering || normal);
        let cleanup = self.resources.pop().unwrap();
        if !normal && falls {
            self.leave_dead_code();
        }
        if falls {
            for event in body_exceptions {
                self.escape(event)?;
            }
            for (target, edge, state) in cleanup.branches {
                let mut after = self.finals.clone();
                after.resume_after_cleanup(&state);
                self.route(target, edge, after);
            }
            for (name, offset) in cleanup.missing_return_fields {
                if !self.finals.definite.contains(&name) {
                    self.missing_return_field(&name, offset);
                }
            }
        }
        self.truncate_locals(scope);
        self.land_all(exits)?;
        // Lower replaces a `try` with an empty body by its finalizer.
        let lowered = match body {
            [Statement { kind: Stmt::Try(inner, ..), .. }] => inner.is_empty(),
            _ => body.is_empty(),
        };
        if !lowered {
            self.code.resolve_pending();
        }
        if normal && falls {
            self.finals.resume_after_cleanup(&normal_state);
        }
        if falls {
            self.protect_writes();
        }
        Ok(normal && falls)
    }

    /// Copies the finalizer of a `try`'s cleanup entry where a body or catch completes normally,
    /// and jumps past the handlers if `jump`.
    pub(super) fn finish_protected(
        &mut self,
        finally: Option<usize>,
        jump: bool,
        (end, tree_end): (usize, usize),
        exits: &mut Vec<usize>,
    ) -> Result<()> {
        self.source_line(Some(end));
        let Some(index) = finally else {
            self.code.settle_line();
            if jump {
                self.source_line(Some(tree_end));
                exits.push(self.code.jump(0xa7, 0));
            }
            return Ok(());
        };
        if self.finalize(index, true)? && self.code.alive() {
            self.source_line(Some(tree_end));
            exits.push(self.code.jump(0xa7, 0));
        }
        self.end_gaps(index);
        Ok(())
    }

    fn existing_resource(&mut self, init: &Expr) -> Result<Option<Type>> {
        let (receiver, name) = match init {
            Expr::Name(name, _) if self.slot(name).is_some() => {
                let unassigned = self.finals.unassigned.contains(&*self.local_key(name));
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
        let body_end = match body {
            [Statement { kind: Stmt::Resource(.., inner), .. }] if inner.statement == site.statement => None,
            _ => Some(site.body_end),
        };
        let covered = self.coverage_start();
        self.source_line(Some(local.map_or(site.statement, |local| local.name_offset)));
        let scope = self.locals.len();
        let temporary = format!("<resource:{scope}>");
        let name = local.map_or(temporary.as_str(), |decl| decl.name.as_str());
        self.initializing = local.map(|decl| decl.name.clone());
        let declaring = std::mem::replace(&mut self.declaring, self.initializing.clone());
        let mut erroneous = false;
        let ty = match local {
            None => match self.existing_resource(init)? {
                Some(ty) => ty,
                None => {
                    self.declaring = declaring;
                    return self.handler_block(body, body_end);
                }
            },
            Some(LocalDecl { ty: Some(ty), .. }) => {
                // Gen gives the variable its slot before the temporaries of javac 25's
                // `TransTypes` method reference lambdas.
                if self.classes.compiler_level >= 24
                    && init.any_operand(&|e| matches!(e, Expr::MethodReference(..)))
                {
                    let depth = self.locals.len();
                    let slot = self.slot_at(depth);
                    let start = self.code.position();
                    self.locals.push(("<initializer>".into(), ty.clone()));
                    let result = self.checked_expr(init, ty);
                    self.truncate_locals(depth);
                    result?;
                    self.code.mark_reserved_local(slot, start);
                } else {
                    self.checked_expr(init, ty)?;
                }
                ty.clone()
            }
            Some(decl) => {
                let failed = self.failed_value_site;
                let ty = match inferred_locals::missing_target(self.classes, init) {
                    Some(reason) => {
                        self.cant_infer(decl.name_offset, &decl.name, reason)?;
                        self.code.op(0x01, 1);
                        Type::Error(None)
                    }
                    None => self.expr(init)?,
                };
                if ty == Type::Null || matches!(ty, Type::Error(_)) {
                    // An erroneous initializer gives the variable javac's error type.
                    if self.failed_value_site == failed && !erroneous_value(init, &ty) {
                        self.cant_infer(decl.name_offset, &decl.name, "local.cant.infer.null")?;
                    }
                    erroneous = true;
                    Type::Object("java/lang/Object".into())
                } else {
                    ty
                }
            }
        };
        self.initializing = None;
        self.declaring = declaring;
        check_type(&ty, self.classes)?;
        let slot = self.declare_validated_at(name, &ty, local.map(|decl| decl.name_offset))?;
        if let Some(local) = local {
            self.share_address(local.name_offset, name);
        }
        self.code.store(slot, &ty)?;
        match (local, covered) {
            (Some(local), _) => self.cover_declaration(covered, local.name_offset),
            (None, Some(start)) => self.cover_resource(start, site.statement, init),
            _ => {}
        }
        if erroneous {
            self.mark_erroneous_local(self.locals.len() - 1);
            if local.is_some() {
                self.final_locals
                    .insert(name.into(), (self.loops.len(), AssignmentError::Resource));
            }
            let normal = self.handler_block(body, body_end)?;
            self.truncate_locals(scope);
            return Ok(normal);
        }
        if !types::assignable(
            self.classes,
            &ty,
            &Type::Object("java/lang/AutoCloseable".into()),
        )? {
            let actual = crate::diagnostics::TypePrinter::new(self.classes).print(&ty);
            self.case_error(offset, BodyError::MethodDeclaration(format!(
                "compiler.err.prob.found.req: (compiler.misc.try.not.applicable.to.type: (compiler.misc.inconvertible.types: {actual}, {}))",
                self.classes.qualified_name("java/lang/AutoCloseable")
            )))?;
            if local.is_some() {
                self.final_locals
                    .insert(name.into(), (self.loops.len(), AssignmentError::Resource));
            }
            let normal = self.handler_block(body, body_end)?;
            self.truncate_locals(scope);
            return Ok(normal);
        }
        if let Some(name) = ty.class_name()
            && let Some(bad) = self.classes.bad_supertype(&name)?
        {
            self.case_error(site.statement, BodyError::BadClass(bad))?;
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
                let mut message = crate::diagnostics::keys::Message::from(plain);
                let analyzer = BodyError::FlowException(raw).flow_analyzer();
                message.attribution_order = Some((analyzer.into(), site.statement));
                self.classes
                    .plain_flow
                    .borrow_mut()
                    .push((site.statement, message));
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
        let checked = !(local.is_some()
            && matches!(
                init,
                Expr::New(..) | Expr::Anonymous(..) | Expr::MemberNew(..)
            ));
        // Lower's cast to AutoCloseable moves the position it builds the close at.
        let close_site = if local.is_none() || types::assignable(
            self.classes,
            &ty.erased(),
            &Type::Object("java/lang/AutoCloseable".into()),
        )? {
            site.body_end
        } else {
            site.statement
        };
        let close_name = close.map(str::to_owned);
        let index = self.push_cleanup(
            Finalizer::Resource {
                slot,
                close: close_name,
                checked,
                body_end: close_site,
            },
            Some(name.into()),
        );
        let covered_try = self.coverage_start();
        if !body.is_empty() {
            self.source_line(Some(site.statement));
            self.code.settle_line();
        }
        let start = self.code.position();
        let outer = self.thrown.replace(vec![]);
        let covered = self.coverage_start();
        let normal = self.handler_block(body, body_end)?;
        self.cover_block(covered, body_end, coverage::BLOCK);
        let body_exceptions = std::mem::replace(&mut self.thrown, outer).unwrap();
        if lint_resource
            && let Some(used) = self.resource_uses.remove(name)
            && !used.get()
            && !is_unnamed_name(&name)
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::UnusedResource(name.into(), site),
                });
        }
        if body.is_empty() || normal && self.code.empty_since(start) {
            // javac drops an empty `try`, leaving the close.
            self.resources.pop();
            self.source_line(Some(close_site));
            for event in self
                .close_resource(slot, close, checked)?
                .into_iter()
                .chain(recovered_throws)
            {
                self.escape(event.at_close(local.map(|decl| decl.name.as_str()), offset))?;
            }
            for event in body_exceptions {
                self.escape(event)?;
            }
            self.annotate_resource(local, scope_start, slot)?;
            self.truncate_locals(scope);
            self.code.resolve_pending();
            self.code.set_pending_line(None);
            return Ok(normal);
        }
        let end = self.code.position();
        let gaps = self.resources[index].gaps.clone();
        let normal_exit = if normal {
            self.finalize(index, true)?;
            if !self.classes.debug.coverage {
                self.source_line(Some(site.body_end));
            }
            Some(self.code.jump(0xa7, 0))
        } else {
            None
        };
        let resource = self.resources.pop().unwrap();
        for (name, offset) in resource.missing_return_fields {
            self.missing_return_field(&name, offset);
        }
        let throwable = "java/lang/Throwable";
        let mut segments = vec![];
        let mut segment = start;
        for gap in gaps.chunks(2) {
            segments.push((segment, gap[0], throwable));
            segment = gap[1];
        }
        if segment < end {
            segments.push((segment, end, throwable));
        }
        self.code.try_site = site.statement;
        self.code.handlers(segments, throwable, self.frame_locals());
        self.source_line(Some(site.statement));
        let primary = self.declare(
            &format!("<primary:{scope}>"),
            &Type::Object(throwable.into()),
        )?;
        self.code.store(primary, &Type::Object(throwable.into()))?;
        let skip = if checked {
            self.code.local(0x19, slot, 1)?;
            Some(self.jump_if(0xc6, -1))
        } else {
            None
        };
        let close_start = self.code.position();
        for event in self
            .close_resource(slot, close, false)?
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
        self.code.try_site = site.statement;
        self.code
            .handler(close_start, close_end, throwable, self.frame_locals());
        let suppressed = self.declare(
            &format!("<suppressed:{scope}>"),
            &Type::Object(throwable.into()),
        )?;
        self.code.store(suppressed, &Type::Object(throwable.into()))?;
        self.code.local(0x19, primary, 1)?;
        self.code.local(0x19, suppressed, 1)?;
        let suppress = self
            .pool
            .method(throwable, "addSuppressed", "(Ljava/lang/Throwable;)V");
        self.code.indexed(0xb6, suppress, -2);
        self.locals.pop();
        self.land(rethrow)?;
        if let Some(skip) = skip {
            self.land(skip)?;
        }
        self.code.local(0x19, primary, 1)?;
        self.code.op(0xbf, -1);
        self.annotate_resource(local, scope_start, slot)?;
        self.truncate_locals(scope);
        if let Some(exit) = normal_exit {
            self.land(exit)?;
        }
        self.source_line(Some(site.statement));
        self.code.resolve_pending();
        self.code.set_pending_line(None);
        self.cover_try(covered_try, site.statement, body_end);
        Ok(normal)
    }

    fn annotate_resource(
        &mut self,
        local: Option<&LocalDecl>,
        scope_start: usize,
        slot: usize,
    ) -> Result<()> {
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
        Ok(())
    }
}

#[test]
fn hiding_a_slotless_local_preserves_its_width_across_shadowing() {
    with_test_context(|ctx| {
        ctx.push_local("limit", &Type::Long);
        ctx.virtual_locals.insert("limit".into(), 0);
        let name = ctx.rename_local(0, "<hidden:0>".into());
        assert_eq!(ctx.local_slots(), 0);
        assert_eq!(ctx.push_local("limit", &Type::Int), 0);
        assert_eq!(ctx.local_slots(), 1);
        ctx.truncate_locals(1);
        ctx.rename_local(0, name);
        assert_eq!(ctx.local_slots(), 0);
    });
}
