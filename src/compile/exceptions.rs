use super::*;

#[derive(PartialEq)]
pub(super) struct Thrown {
    pub(super) ty: Type,
    offset: Option<usize>,
    resource: Option<String>,
}

impl Thrown {
    pub(super) fn new(ty: Type, offset: Option<usize>) -> Self {
        Self {
            ty,
            offset,
            resource: None,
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
        offset: Option<usize>,
        diagnostic: String,
        description: impl FnOnce() -> String,
    ) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        if let (Some(errors), Some(offset)) = (&mut self.diagnostics, offset) {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::Exception(diagnostic),
            });
            Ok(())
        } else {
            Err(description())
        }
    }
    pub(super) fn escape(&mut self, event: Thrown) -> Result<()> {
        if let Some(events) = &mut self.thrown {
            if !events.contains(&event) {
                events.push(event)
            }
            return Ok(());
        }
        let name = event.ty.class_name().ok_or("invalid exception type")?;
        for allowed in self
            .method
            .exceptions
            .iter()
            .chain(&self.catches)
            .map(String::as_str)
            .chain(["java/lang/RuntimeException", "java/lang/Error"])
        {
            if self.classes.is_subtype(&name, allowed)? {
                return Ok(());
            }
        }
        let display =
            crate::diagnostics::print_types(self.classes, std::slice::from_ref(&event.ty));
        let message = match event.resource {
            Some(local) => {
                format!("compiler.err.unreported.exception.implicit.close: {display}, {local}")
            }
            None => format!("compiler.err.unreported.exception.need.to.catch.or.throw: {display}"),
        };
        self.flow_issue(event.offset, BodyError::FlowException(message), || {
            format!("unhandled checked exception {name}")
        })
    }
    pub(super) fn try_catch(&mut self, body: &[Statement], catches: &[Catch]) -> Result<bool> {
        let outer = self.catches.len();
        let mut invalid = false;
        let mut common_types = vec![];
        for catch in catches {
            let group = self.catches.len();
            let mut common = catch.alternatives[0].name.as_str();
            for alternative in &catch.alternatives {
                let exception = &alternative.name;
                if !self.classes.is_subtype(exception, "java/lang/Throwable")? {
                    return Err(format!("{exception} is not throwable"));
                }
                for index in outer..self.catches.len() {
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
                            self.classes.qualified_name(small),
                            self.classes.qualified_name(large)
                        );
                        self.exception_error(Some(alternative.offset), msg, || {
                            format!("overlapping catch types for {exception}")
                        })?;
                        invalid = true;
                        break;
                    } else if sub {
                        let msg = format!(
                            "compiler.err.except.already.caught: {}",
                            self.classes.qualified_name(exception)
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
                while !self.classes.is_subtype(exception, common)? {
                    common = self
                        .classes
                        .get(common)?
                        .parent
                        .as_deref()
                        .ok_or("invalid exception hierarchy")?;
                }
                self.catches.push(exception.clone());
            }
            common_types.push(common.to_owned());
        }
        let before = self.conditional;
        let initial = self.finals.clone();
        let start = self.code.position();
        self.protected_writes.push(Default::default());
        let enclosing = self.thrown.replace(vec![]);
        let normal = self.block(body)?;
        let thrown = std::mem::replace(&mut self.thrown, enclosing).unwrap();
        let mut handled = vec![false; thrown.len()];
        let writes = self.protected_writes.pop().unwrap();
        if self.code.position() == start {
            self.code.op(0x00, 0);
        }
        let end = self.code.position();
        self.catches.truncate(outer);
        let mut exits = vec![];
        if normal {
            exits.push(self.code.jump(0xa7, 0));
        }
        let mut joined = normal.then(|| self.finals.clone());
        self.conditional = true;
        let outer_events = self.thrown.replace(vec![]);
        for (i, (catch, common)) in catches.iter().zip(common_types).enumerate() {
            self.finals = initial.clone();
            self.finals.possible.extend(writes.possible.iter().cloned());
            self.finals
                .local_writes
                .extend(writes.local_writes.iter().cloned());
            self.code.annotate_catch(
                &catch.alternatives,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
            self.code.handlers(
                catch
                    .alternatives
                    .iter()
                    .map(|alternative| (start, end, alternative.name.as_str())),
                &common,
                self.locals.iter().map(|(_, t)| t.clone()).collect(),
            );
            let alternatives: Vec<_> = catch
                .alternatives
                .iter()
                .map(|a| Type::Object(a.name.clone()))
                .collect();
            let ty = match &alternatives[..] {
                [_, _, ..] => generics::common_reference_type(self.classes, &alternatives)
                    .filter(|t| t.erased() == Type::Object(common.clone())),
                _ => None,
            }
            .unwrap_or(Type::Object(common));
            let slot = self.declare_validated_at(&catch.name, &ty, Some(catch.name_offset))?;
            let mut caught = vec![];
            for alternative in &catch.alternatives {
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
                            Type::Object(name.clone())
                        });
                        handled[i] = sub;
                    }
                    if !matched.contains(&event.ty) {
                        matched.push(event.ty.clone());
                    }
                }
                if !invalid && caught.len() == start && !self.unchecked_catch(name)? {
                    let offset = catch.site(alternative);
                    if matched.is_empty() {
                        let msg = format!(
                            "compiler.err.except.never.thrown.in.try: {}",
                            self.classes.qualified_name(name)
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
            self.code.local(0x3a, slot, -1)?;
            let start = self.code.position();
            if self.block(&catch.body)? {
                if let Some(state) = &mut joined {
                    state.merge(self.finals.clone());
                } else {
                    joined = Some(self.finals.clone());
                }
                if i + 1 < catches.len() {
                    exits.push(self.code.jump(0xa7, 0));
                }
            }
            self.locals.pop();
            if self.classes.debug.vars && !catch.name.starts_with('<') {
                self.code.local_range(start, slot, &catch.name, &ty);
            }
            self.rethrow_types.remove(&catch.name);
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
        self.conditional = before;
        let continues = joined.is_some();
        self.finals = joined.unwrap_or(initial);
        for exit in exits {
            self.land(exit)?;
        }
        Ok(continues)
    }
}
