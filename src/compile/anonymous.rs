use super::*;

pub(super) struct ScopedField<'a> {
    pub receiver: &'a Class,
    pub owner: &'a Class,
    pub field: &'a Field,
    pub capture: Option<&'a Capture>,
    /// Klassen som deklarerer et annet arvet felt med samme navn, når oppslaget er tvetydig.
    pub ambiguous_with: Option<&'a Class>,
}

impl Anonymous {
    pub(crate) fn captures(&self) -> impl Iterator<Item = &Capture> {
        self.bindings
            .get()
            .into_iter()
            .flatten()
            .filter(|c| c.used.get())
    }

    fn binding(&self, name: &str) -> Option<&Capture> {
        self.bindings.get()?.iter().find(|c| c.local == name)
    }

    pub(super) fn make_constructor(&self, flags: u16) -> Method {
        let super_init = self.super_constructor.get();
        let params = super_init
            .into_iter()
            .flat_map(|m| &m.params)
            .enumerate()
            .map(|(i, ty)| (format!("<super:{i}>"), ty.clone()))
            .chain(
                self.captures()
                    .map(|c| (c.field.name.clone(), c.field.ty.clone())),
            )
            .collect();
        Method {
            deprecated: false,
            binary_metadata: None,
            source_span: None,
            name: "<init>".into(),
            params,
            ret: Type::Void,
            flags,
            body: vec![],
            parameter_annotations: vec![],
            annotations: vec![],
            override_site: None,
            binary_signature: None,
            exceptions: super_init.map(|m| m.exceptions.clone()).unwrap_or_default(),
            final_params: HashSet::new(),
        }
    }
}

impl<'a> Context<'a, '_> {
    pub(super) fn capture_binding(&self, local: &str, ty: &Type, field_name: String) -> Capture {
        Capture {
            resource_use: self.resource_uses.get(local).cloned(),
            initially_unassigned: self.finals.unassigned.contains(local)
                || self.initializing.as_deref() == Some(local),
            readonly: self.final_locals.contains_key(local)
                || self.method.final_params.contains(local),
            reads: Default::default(),
            writes: Default::default(),
            uninitialized: Default::default(),
            local: local.to_owned(),
            field: Field {
                offset: None,
                binary_signature: None,
                name: field_name,
                ty: ty.clone(),
                flags: FINAL | 0x1000,
                annotations: vec![],
                initializer: None,
                deprecated: false,
                constant: self
                    .local_constants
                    .get(local)
                    .filter(|_| {
                        !self.finals.unassigned.contains(local)
                            && self.initializing.as_deref() != Some(local)
                    })
                    .cloned()
                    .map(Into::into)
                    .unwrap_or_default(),
            },
            used: Default::default(),
        }
    }

    pub(super) fn new_anonymous(
        &mut self,
        binary: &str,
        args: &InvocationArgs,
        target: Option<&Type>,
    ) -> Result<Type> {
        let class = self.classes.get(binary)?;
        let anon = class.anonymous.as_ref().ok_or("expected anonymous class")?;
        if self.classes.recover_missing && self.classes.find(class.anonymous_parent())?.is_none() {
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        let parent = self.classes.get(class.anonymous_parent())?;
        // javac mister disse annotasjonene når klassen opprettes i en lambdakropp.
        if !self.method.name.starts_with("lambda$") {
            self.code.annotate_instruction(
                &anon.new_annotations,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
        }
        if anon.diamond && self.classes.source_level < 9 {
            let Some((errors, offset)) = self.diagnostics.as_deref_mut().zip(args.diamond) else {
                return Err("diamond with an anonymous class requires Java 9".into());
            };
            let owner = crate::diagnostics::TypePrinter::new(self.classes)
                .print(&parent.declaration_type());
            errors.push(BodyDiagnostic { offset, kind: BodyError::Invocation(format!(
                "compiler.err.cant.apply.diamond.1: {owner}, (compiler.misc.feature.not.supported.in.source: (compiler.misc.feature.diamond.and.anon.class), {}, 9)", self.classes.source_level)) });
        }
        let mut diamond_arguments = None;
        let mut inferred = if anon.diamond {
            target
                .map(|t| generics::constructed_type(self.classes, parent, t))
                .transpose()?
        } else {
            None
        };
        if !class.interfaces.is_empty()
            || parent.name == "java/lang/Object" && args.values.is_empty()
        {
            if !args.values.is_empty() {
                return Err(
                    "anonymous interface implementation cannot take constructor arguments".into(),
                );
            }
            self.code.indexed(0xbb, self.pool.class(binary), 1);
            self.code.op(0x59, 1);
        } else {
            let receiver = inferred
                .as_ref()
                .filter(|t| matches!(t, Type::Parameterized(..)))
                .or_else(|| anon.generic_parent.get())
                .or(anon.diamond.then_some(&Type::Wildcard));
            let mut lookup = Context::new(class, self.classes, self.method, self.pool);
            lookup.diagnostics = self.diagnostics.as_deref_mut();
            let Some(mut candidates) = lookup.constructor_candidates(
                parent,
                receiver,
                &args.values,
                Some(args.offset),
                calls::ConstructorUse::Super,
            )?
            else {
                self.code.op(0x01, 1);
                return Ok(Type::Object(binary.into()));
            };
            let Some((method, actual)) =
                self.allocation_arguments(binary, parent, receiver, &mut candidates, args, None)?
            else {
                return Ok(Type::Object(binary.into()));
            };
            for c in parent.local_captures() {
                self.load_capture_argument(parent, c)?;
            }
            let super_init = anon.super_constructor.get_or_init(|| SuperConstructor {
                bridge: protected::constructor_bridge(
                    class,
                    parent,
                    method,
                    self.classes.target_level,
                ),
                descriptor: parent.binary_descriptor(method),
                params: parent
                    .outer_instance()
                    .map(|n| Type::Object(n.into()))
                    .into_iter()
                    .chain(method.declared_params())
                    .chain(parent.local_captures().map(|c| c.field.ty.clone()))
                    .collect(),
                exceptions: method
                    .inferred_exceptions
                    .as_ref()
                    .unwrap_or(&method.exceptions)
                    .clone(),
            });
            if super_init.descriptor != parent.binary_descriptor(method) {
                return Err("inconsistent superclass constructor for anonymous class".into());
            }
            if anon.diamond && !matches!(inferred, Some(Type::Parameterized(..))) {
                inferred =
                    generics::diamond_from_arguments(self.classes, parent, None, method, &actual);
            } else if self.observe == Some(args.offset) {
                diamond_arguments =
                    generics::diamond_from_arguments(self.classes, parent, None, method, &actual);
            }
        }
        if self.observe == Some(args.offset) && !anon.diamond {
            // Analysatoren spør hva diamant ville utledet for den eksplisitte supertypen.
            self.observed = target
                .map(|t| generics::constructed_type(self.classes, parent, t))
                .transpose()?
                .filter(|t| matches!(t, Type::Parameterized(..)))
                .or(diamond_arguments);
        }
        if anon.diamond {
            let inferred = inferred.ok_or("cannot infer anonymous superclass type arguments")?;
            let Type::Parameterized(_, args) = &inferred else {
                return Err("cannot infer anonymous superclass type arguments".into());
            };
            if args
                .iter()
                .any(|t| matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_)))
            {
                return Err("anonymous superclass needs concrete type arguments".into());
            }
            if anon.generic_parent.get_or_init(|| inferred.clone()) != &inferred {
                return Err("inconsistent target types for anonymous class".into());
            }
        }
        if anon.bytecode.get().is_none() {
            let mut bindings: Vec<_> = self
                .locals
                .iter()
                .filter(|(name, _)| {
                    !name.starts_with('<') && (name != "this" || !self.before_super)
                })
                .map(|(name, ty)| self.capture_binding(name, ty, format!("-capture-{name}")))
                .collect();
            if self.before_super {
                if let Some((_, ty)) = self.slot("<outer>") {
                    bindings.push(self.capture_binding("<outer>", &ty, "-capture-outer".into()));
                }
                for c in self
                    .class
                    .local_captures()
                    .filter(|c| self.slot(&c.local).is_none())
                {
                    bindings.push(self.capture_binding(
                        &c.local,
                        &c.field.ty,
                        format!("-capture-{}", c.local),
                    ));
                }
            }
            anon.bindings
                .set(bindings)
                .map_err(|_| "recursive anonymous class allocation")?;
            let bytes = compile(class, self.classes, self.diagnostics.as_deref_mut())?;
            anon.bytecode
                .set(std::cell::RefCell::new(bytes))
                .map_err(|_| "duplicate anonymous class")?;
        }
        for c in anon.captures() {
            let name = &c.local;
            self.check_capture(c)?;
            let (slot, ty) = self
                .slot(name)
                .or_else(|| {
                    self.before_super
                        .then(|| self.slot(&format!("<capture:{name}>")))
                        .flatten()
                })
                .ok_or_else(|| format!("missing capture {name}"))?;
            self.code.load(slot, &ty)?;
        }
        let init = anon
            .constructor
            .get()
            .ok_or("missing anonymous constructor")?;
        let index = self.pool.method(binary, "<init>", &init.descriptor());
        self.code.indexed(0xb7, index, -1 - init.parameter_slots());
        Ok(Type::Object(binary.into()))
    }

    pub(super) fn check_capture(&mut self, c: &Capture) -> Result<()> {
        let name = &c.local;
        for &offset in c.uninitialized.borrow().iter() {
            self.assignment_error(AssignmentError::Uninitialized, name, Some(offset))?;
        }
        let writes = c.writes.borrow();
        for &(offset, kind) in writes.iter() {
            if c.readonly {
                self.assignment_error(AssignmentError::FinalLocal, name, Some(offset))?;
            } else {
                self.capture_error(name, kind, offset)?;
            }
        }
        if !c.readonly {
            self.remember_capture(name, c.reads.borrow().iter().copied())?;
        }
        Ok(())
    }

    pub(super) fn capture_access(
        &mut self,
        capture: &Capture,
        offset: Option<usize>,
        write: bool,
        read: bool,
    ) {
        let Some(offset) = offset else { return };
        if self.probing_types {
            return;
        }
        if read && let Some(used) = &capture.resource_use {
            used.set(true);
        }
        if read
            && !(write && capture.readonly)
            && capture.initially_unassigned
            && !self.finals.definite.contains(&capture.field.name)
        {
            capture.uninitialized.borrow_mut().push(offset);
            self.finals.definite.insert(capture.field.name.clone());
        } else if write {
            capture
                .writes
                .borrow_mut()
                .push((offset, self.capture_context));
        } else {
            capture
                .reads
                .borrow_mut()
                .push((offset, self.capture_context));
        }
    }

    pub(super) fn lexical_field(&self, name: &str) -> Result<Option<ScopedField<'a>>> {
        let mut scope = self.class;
        loop {
            let (found, ambiguous_with) = match self.classes.search_field(scope, name)? {
                FieldSearch::Found(owner, field) => (Some((owner, field)), None),
                FieldSearch::Ambiguous([first, (second, _)]) => (Some(first), Some(second)),
                FieldSearch::Missing => (None, None),
            };
            if let Some((owner, field)) = found {
                return Ok(Some(ScopedField {
                    receiver: scope,
                    owner,
                    field,
                    capture: None,
                    ambiguous_with,
                }));
            }
            if let Some(c) = scope
                .anonymous
                .as_ref()
                .and_then(|a| a.binding(name))
                .or_else(|| {
                    scope
                        .local
                        .as_ref()?
                        .bindings
                        .get()?
                        .iter()
                        .find(|c| c.local == name)
                })
            {
                return Ok(Some(ScopedField {
                    receiver: scope,
                    owner: scope,
                    field: &c.field,
                    capture: Some(c),
                    ambiguous_with: None,
                }));
            }
            let Some(outer) = &scope.enclosing else {
                return Ok(None);
            };
            scope = self.classes.get(outer)?;
        }
    }

    pub(super) fn capture_constant(&self, scoped: &ScopedField<'a>) -> Result<Option<&'a Literal>> {
        let Some(value) = scoped.capture.and_then(|c| c.field.constant.get()) else {
            return Ok(None);
        };
        if self.method.flags & STATIC != 0 {
            return Ok(None);
        }
        let mut scope = self.class;
        while scope.name != scoped.receiver.name {
            let next = scope.outer_instance().or_else(|| {
                scope.anonymous.as_ref()?.binding("this")?;
                scope.enclosing.as_deref()
            });
            let Some(next) = next else { return Ok(None) };
            scope = self.classes.get(next)?;
        }
        Ok(Some(value))
    }

    pub(super) fn load_lexical_this(&mut self, owner: &Class) -> Result<()> {
        let mut scope = self.class;
        if self.before_super
            && let Some(outer) = scope.outer_instance()
        {
            self.code.op(0x2b, 1);
            scope = self.classes.get(outer)?;
        } else {
            self.load_this()?;
        }
        while scope.name != owner.name {
            if let Some(outer) = scope.outer_instance() {
                let field =
                    self.pool
                        .field(&scope.name, &scope.outer_field(), &format!("L{outer};"));
                self.code.indexed(0xb4, field, 0);
                scope = self.classes.get(outer)?;
                continue;
            }
            let enclosing = scope
                .anonymous
                .as_ref()
                .and_then(|a| a.binding("this").or_else(|| a.binding("<outer>")))
                .ok_or_else(|| format!("{} needs an enclosing instance", owner.name))?;
            enclosing.used.set(true);
            let field = &enclosing.field;
            let index = self
                .pool
                .field(&scope.name, &field.name, &field.ty.descriptor());
            self.code.indexed(0xb4, index, 0);
            scope = self.classes.get(
                field
                    .ty
                    .declared_name()
                    .ok_or("invalid enclosing instance")?,
            )?;
        }
        Ok(())
    }

    pub(super) fn load_enclosing_instance(&mut self, outer: &str) -> Result<()> {
        let mut scope = self.class;
        loop {
            if (!self.before_super || scope.name != self.class.name)
                && self.classes.is_subtype(&scope.name, outer)?
            {
                return self.load_lexical_this(scope);
            }
            let name = scope
                .enclosing
                .as_deref()
                .ok_or_else(|| format!("{outer} needs an enclosing instance"))?;
            scope = self.classes.get(name)?;
        }
    }

    pub(super) fn lexical_method_owner(&self, name: &str) -> Result<Option<&'a Class>> {
        let mut scope = self.class;
        if scope.enclosing.is_none()
            && scope
                .imports
                .static_sources(name)
                .iter()
                .all(|s| s.is_empty())
        {
            return Ok(Some(scope));
        }
        loop {
            let parents = self.classes.superclasses(&scope.name)?;
            let interfaces = hierarchy::interfaces(scope, &parents, self.classes)?;
            if std::iter::once(scope)
                .chain(parents)
                .chain(interfaces)
                .chain(self.classes.find("java/lang/Object")?)
                .any(|owner| {
                    owner
                        .methods
                        .iter()
                        .any(|m| m.name == name && hierarchy::method_in_scope(m, owner, scope))
                })
            {
                return Ok(Some(scope));
            }
            let Some(outer) = &scope.enclosing else { break };
            scope = self.classes.get(outer)?;
        }
        Ok(None)
    }
}
