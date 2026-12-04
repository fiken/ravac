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
    fn binding(&self, name: &str) -> Option<&Capture> {
        self.bindings.get()?.iter().find(|c| c.local == name)
    }

    /// Unntakene initialisatorene kan kaste: skaperens håndterere og superkonstruktørens
    /// formelle `throws`. `None` når alt slippes videre til skaperen.
    pub(super) fn handlers(&self) -> Option<Vec<String>> {
        let mut handlers = self.enclosing_handlers.get()?.clone()?;
        if let Some(init) = self.super_constructor.get() {
            handlers.extend(init.exceptions.iter().cloned());
        }
        Some(handlers)
    }

    /// javacs `Flow.visitClassDef`: de sjekkede unntakene fra initialisatorene og så fra
    /// superkonstruktørens formelle `throws`, hvert lagt foran listen med `Check.incl`.
    pub(super) fn thrown_by_constructor(&self, classes: &Classes<'_>) -> Result<Vec<String>> {
        let mut thrown: Vec<(String, bool)> = vec![];
        let initializers = self.initializer_thrown.borrow();
        let supers = self.super_constructor.get().map(|s| s.thrown.as_slice());
        for (name, opaque) in initializers
            .iter()
            .map(|(name, _)| (name, false))
            .chain(supers.unwrap_or_default().iter().map(|(n, o)| (n, *o)))
        {
            if classes.is_subtype(name, "java/lang/RuntimeException")?
                || classes.is_subtype(name, "java/lang/Error")?
            {
                continue;
            }
            let subtype = |a: &(String, bool), b: &(String, bool)| -> Result<bool> {
                Ok(if a.1 || b.1 {
                    a == b
                } else {
                    classes.is_subtype(&a.0, &b.0)?
                })
            };
            let entry = (name.clone(), opaque);
            let mut covered = false;
            for existing in &thrown {
                covered |= subtype(&entry, existing)?;
            }
            if covered {
                continue;
            }
            let mut kept = vec![];
            for existing in thrown {
                if !subtype(&existing, &entry)? {
                    kept.push(existing);
                }
            }
            kept.insert(0, entry);
            thrown = kept;
        }
        Ok(thrown.into_iter().map(|(name, _)| name).collect())
    }

    /// javacs anonyme konstruktør: superkonstruktørens parametre med navn og modifikatorer.
    /// Ytre instans og fangster legges til som for andre indre klasser.
    pub(super) fn make_constructor(&self, flags: u16) -> Method {
        let super_init = self.super_constructor.get();
        let mut params = super_init.map(|s| s.params.clone()).unwrap_or_default();
        if let Some(ty) = super_init.and_then(|s| s.qualifier.as_ref()) {
            params.insert(0, ("x0".into(), ty.clone()));
        }
        Method {
            deprecated: false,
            binary_metadata: None,
            source_span: None,
            name: "<init>".into(),
            params,
            ret: Type::Void,
            flags: flags
                | if super_init.is_some_and(|s| s.varargs) {
                    VARARGS
                } else {
                    0
                },
            body: vec![],
            parameter_annotations: vec![],
            annotations: vec![],
            override_site: None,
            binary_signature: None,
            exceptions: self
                .exceptions
                .get()
                .cloned()
                .or_else(|| super_init.map(|m| m.exceptions.clone()))
                .unwrap_or_default(),
            final_params: super_init
                .map(|s| s.final_params.clone())
                .unwrap_or_default(),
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

    fn diamond_access_error(&self, ty: &Type) -> Result<Option<String>> {
        let name = match ty {
            Type::Array(inner)
            | Type::Extends(inner)
            | Type::Super(inner)
            | Type::Member(_, inner) => return self.diamond_access_error(inner),
            Type::Parameterized(name, args) => {
                for arg in args {
                    if let Some(error) = self.diamond_access_error(arg)? {
                        return Ok(Some(error));
                    }
                }
                name
            }
            Type::Object(name) => name,
            _ => return Ok(None),
        };
        let Some(class) = self.classes.find(name)? else {
            return Ok(None);
        };
        let raw = self.diagnostics.is_some();
        if !self.type_accessible(class)? {
            return crate::syntax::imports::access_message(self.classes, name, raw).map(Some);
        }
        let mut enclosing = class;
        while let Some(parent) = enclosing.outer_instance() {
            enclosing = self.classes.get(parent)?;
            if !self.type_accessible(enclosing)? {
                let member = self.classes.qualified_name(name);
                let owner = self
                    .classes
                    .qualified_name(class.enclosing.as_deref().unwrap());
                return Ok(Some(if raw {
                    format!("compiler.err.not.def.access.class.intf.cant.access: {member}, {owner}")
                } else {
                    format!("{member} is defined in an inaccessible class or interface")
                }));
            }
        }
        Ok(None)
    }

    pub(super) fn new_anonymous(
        &mut self,
        binary: &str,
        args: &InvocationArgs,
        target: Option<&Type>,
        qualifier: Option<(usize, &Type)>,
    ) -> Result<Type> {
        let entry_depth = self.code.stack_depth();
        let access_site = self.attribution_site.unwrap_or(args.offset);
        let class = self.classes.get(binary)?;
        let anon = class.anonymous.as_ref().ok_or("expected anonymous class")?;
        if self.classes.recover_missing && self.classes.find(class.anonymous_parent())?.is_none() {
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        let parent = self.classes.get(class.anonymous_parent())?;
        if anon.bindings.get().is_none() {
            anon.has_outer
                .set(self.slot("this").is_some() && !self.before_super);
        }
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
        let qualified_diamond = qualifier
            .and(anon.generic_parent.get())
            .filter(|_| anon.diamond);
        let mut inferred = if let Some(ty) = qualified_diamond {
            Some(match ty {
                Type::Member(_, leaf) => (**leaf).clone(),
                _ => ty.clone(),
            })
        } else if anon.diamond {
            let wildcards = |t: &Type| {
                matches!(t, Type::Parameterized(_, ts)
                    if ts.iter().any(|t| matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_))))
            };
            let jls = target
                .filter(|t| !args.values.is_empty() && class.interfaces.is_empty() && wildcards(t))
                .and_then(|t| infer::diamond(self, parent, Some(t), &args.values));
            match jls {
                Some(t) => Some(t),
                None => target
                    .map(|t| generics::constructed_type(self.classes, parent, t))
                    .transpose()?,
            }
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
            // En probe kan mangle målet den endelige kompileringen får; da venter vi på målet.
            if anon.diamond && inferred.is_none() && !self.probing_types {
                inferred = generics::diamond_from_bounds(parent);
            }
            self.code.indexed(0xbb, self.pool.class(binary), 1);
            self.code.op(0x59, 1);
            if anon.has_outer.get() {
                self.load_this()?;
            }
        } else {
            let receiver = qualified_diamond
                .or(inferred
                    .as_ref()
                    .filter(|t| matches!(t, Type::Parameterized(..))))
                .or_else(|| anon.generic_parent.get())
                .or(anon.diamond.then_some(&Type::Wildcard));
            let mut lookup = Context::new(class, self.classes, self.method, self.pool);
            lookup.diagnostics = self.diagnostics.as_deref_mut();
            let Some(mut candidates) = lookup.constructor_candidates(
                parent,
                receiver,
                &args.values,
                args.constructor_types.as_deref(),
                Some(args.offset),
                calls::ConstructorUse::Super,
            )?
            else {
                self.code.op(0x01, 1);
                return Ok(Type::Object(binary.into()));
            };
            let outer = AllocationOuter::Anonymous {
                enclosing: anon.has_outer.get(),
                qualifier: qualifier.map(|(slot, _)| slot),
            };
            let Some((method, actual)) =
                self.allocation_arguments(binary, parent, receiver, &mut candidates, args, outer)?
            else {
                return Ok(Type::Object(binary.into()));
            };
            let super_init = anon.super_constructor.get_or_init(|| SuperConstructor {
                qualifier: qualifier.map(|(_, t)| t.clone()),
                bridge: protected::constructor_bridge(
                    class,
                    parent,
                    method,
                    self.classes.target_level,
                ),
                descriptor: parent.binary_descriptor(method),
                params: (**method)
                    .params
                    .iter()
                    .zip(if qualifier.is_some() {
                        method.params.iter().map(Type::erased).collect()
                    } else {
                        method.declared_params()
                    })
                    .enumerate()
                    .map(|(i, ((name, _), ty))| {
                        let name = if name.is_empty() {
                            format!("arg{i}")
                        } else {
                            name.clone()
                        };
                        (name, ty)
                    })
                    .collect(),
                final_params: method.final_params.clone(),
                varargs: method.flags & VARARGS != 0,
                outer: parent.outer_instance().map(str::to_owned),
                captures: parent.local_captures().map(|c| c.local.clone()).collect(),
                exceptions: method.exceptions.clone(),
                thrown: generics::receiver_throws(self.classes, parent, receiver, method)
                    .and_then(|types| {
                        types
                            .iter()
                            .map(|t| {
                                let opaque = matches!(t, Type::Variable(..));
                                Some((t.erased().class_name()?.into_owned(), opaque))
                            })
                            .collect()
                    })
                    .unwrap_or_else(|| method_throws(parent, method)),
            });
            if self.pool.emitting {
                // Den syntetiserte konstruktøren kaller superkonstruktøren fra klassekroppen.
                crate::lint::deprecation::method(
                    self.classes,
                    class,
                    parent,
                    method,
                    class.hierarchy_sites.as_ref().map(|s| s.declaration),
                );
            }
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
            let diamond = args.diamond;
            let formals = parent
                .signature
                .as_deref()
                .and_then(crate::signature::declaration_parameters)
                .unwrap_or_default();
            // Without a target every argument is inferred from its bound alone.
            let mut inferred = inferred
                .or_else(|| {
                    (!formals.is_empty() && !self.probing_types).then(|| {
                        Type::Parameterized(
                            parent.name.clone(),
                            vec![Type::Wildcard; formals.len()],
                        )
                    })
                })
                .ok_or("cannot infer anonymous superclass type arguments")?;
            let Type::Parameterized(_, args) = &mut inferred else {
                return Err("cannot infer anonymous superclass type arguments".into());
            };
            // `?` leaves the variable at its declared bound, with the other
            // arguments substituted. A bound that still mentions a variable makes
            // inference create a fresh, non-denotable one.
            let known: Vec<_> = args.clone();
            let mut invalid = None;
            for (arg, (_, formal)) in args.iter_mut().zip(&formals) {
                if let (Type::Wildcard, Type::Variable(name, bound)) = (&*arg, formal) {
                    let open = std::cell::Cell::new(false);
                    let resolved = crate::syntax::map_variables(bound, &|n, _| {
                        let known = formals
                            .iter()
                            .position(|(f, _)| *f == n)
                            .and_then(|i| known.get(i))
                            .filter(|t| {
                                !matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_))
                            });
                        if known.is_none() {
                            open.set(true);
                        }
                        known.cloned()
                    });
                    if open.get() {
                        invalid.get_or_insert(Type::Variable(name.clone(), bound.clone()));
                    } else {
                        *arg = resolved;
                    }
                }
            }
            let args = &*args;
            let invalid = invalid.or_else(|| {
                args.iter()
                    .zip(&formals)
                    .find_map(|(t, (_, formal))| match t {
                        Type::Extends(_) | Type::Super(_) => Some(formal.clone()),
                        t if contains_intersection(t) => Some(t.clone()),
                        _ => None,
                    })
            });
            if let Some(invalid) = invalid {
                let (Some(offset), false) = (diamond, self.probing_types) else {
                    return Err("anonymous superclass type arguments are not denotable".into());
                };
                let print = |t: &Type| crate::diagnostics::TypePrinter::new(self.classes).print(t);
                let owner = print(&Type::Object(parent.name.clone()));
                let invalid = print(&invalid);
                self.case_error(
                    offset,
                    BodyError::Invocation(format!(
                        "compiler.err.cant.apply.diamond.1: (compiler.misc.diamond: {owner}), (compiler.misc.diamond.invalid.arg: {invalid}, (compiler.misc.diamond: {owner}))"
                    )),
                )?;
                while self.code.stack_depth() > entry_depth {
                    self.code.op(0x57, -1);
                }
                self.code.op(0x01, 1);
                return Ok(Type::Object(binary.into()));
            }
            if !self.probing_types {
                for arg in args {
                    if let Some(error) = self.diamond_access_error(arg)? {
                        self.case_error(access_site, BodyError::Invocation(error))?;
                        break;
                    }
                }
            }
            if let Some(Type::Member(outer, _)) = qualified_diamond {
                inferred = Type::Member(outer.clone(), Box::new(inferred));
            }
            if anon.generic_parent.get_or_init(|| inferred.clone()) != &inferred {
                return Err("inconsistent target types for anonymous class".into());
            }
        }
        if anon.bytecode.get().is_none() {
            if !self.before_super {
                let unassigned: HashSet<String> = self
                    .class
                    .fields
                    .iter()
                    .filter(|f| {
                        self.initializes_final(f)
                            && !self.finals.definite.contains(&f.name)
                            && self.class.field_initializer(f).is_none()
                    })
                    .map(|f| f.name.clone())
                    .collect();
                if !unassigned.is_empty() {
                    let _ = anon
                        .unassigned_fields
                        .set((self.class.name.clone(), unassigned.into()));
                }
            }
            let bindings = self.anonymous_bindings(class, parent)?;
            anon.bindings
                .set(bindings)
                .map_err(|_| "recursive anonymous class allocation")?;
            // javac beholder `caught` gjennom anonyme klasser, med superkonstruktørens `throws`.
            let enclosing = match &self.class.anonymous {
                Some(outer)
                    if self.method.name == "<init>" && outer.enclosing_handlers.get().is_some() =>
                {
                    outer.handlers()
                }
                _ => Some(self.method.exceptions.clone()),
            };
            let handlers = enclosing.filter(|_| self.thrown.is_none()).map(|mut h| {
                h.extend(self.catches.iter().cloned());
                h
            });
            let _ = anon.enclosing_handlers.set(handlers);
            let bytes = compile(class, self.classes, self.diagnostics.as_deref_mut())?;
            if let Some((_, remaining)) = anon.unassigned_fields.get() {
                let remaining = remaining.borrow();
                for field in self.class.fields.iter() {
                    if self.initializes_final(field)
                        && !self.finals.definite.contains(&field.name)
                        && !remaining.contains(&field.name)
                    {
                        self.finals.definite.insert(field.name.clone());
                    }
                }
            }
            anon.bytecode
                .set(std::cell::RefCell::new(bytes))
                .map_err(|_| "duplicate anonymous class")?;
        }
        // Det superkonstruktøren kaster, er alt meldt ved kallet.
        let thrown = anon.initializer_thrown.borrow().clone();
        let declared = anon
            .super_constructor
            .get()
            .map(|s| s.exceptions.as_slice());
        'thrown: for (name, offset) in thrown {
            for super_thrown in declared.unwrap_or_default() {
                if self.classes.is_subtype(&name, super_thrown)? {
                    continue 'thrown;
                }
            }
            self.escape(Thrown::new(Type::Object(name), offset))?;
        }
        for c in class.local_captures() {
            self.check_capture(c)?;
            match self.capture_slot(&c.local) {
                Some((slot, ty)) => self.code.load(slot, &ty)?,
                None => self.load_capture_argument(parent, c)?,
            }
        }
        let init = anon
            .constructor
            .get()
            .ok_or("missing anonymous constructor")?;
        let (descriptor, slots) = self.constructor_target(class, init);
        let index = self.pool.method(binary, "<init>", &descriptor);
        self.code.indexed(0xb7, index, -1 - slots);
        Ok(Type::Object(binary.into()))
    }

    /// Lokale variabler en anonym klasse kan fange, i javacs rekkefølge (`FreeVarCollector`):
    /// superklassens fangster, så navnene i klassekroppen etter første forekomst. I en konstruktør
    /// for en klasse med ytre instans fanger javac også konstruktørens `this$N`-parameter.
    fn anonymous_bindings(&self, class: &Class, parent: &Class) -> Result<Vec<Capture>> {
        let mut candidates: Vec<(String, Type, String)> = self
            .locals
            .iter()
            .filter(|(name, _)| !name.starts_with('<') && name != "this")
            .map(|(name, ty)| (name.clone(), ty.clone(), format!("val${name}")))
            .collect();
        if self.before_super {
            for c in self.class.local_captures() {
                if self.slot(&c.local).is_none()
                    && let Some((_, ty)) = self.slot(&format!("<capture:{}>", c.local))
                {
                    candidates.push((c.local.clone(), ty, format!("val${}", c.field.name)));
                }
            }
        }
        for c in parent.local_captures() {
            if !candidates.iter().any(|(n, ..)| *n == c.local) {
                let field = format!("val${}", c.local);
                candidates.push((c.local.clone(), c.field.ty.clone(), field));
            }
        }
        let quirk = self.method.name == "<init>" && self.slot("<outer>").is_some();
        let visible = candidates.iter().map(|(n, ..)| n.as_str()).collect();
        let (inherited, mut order) = local_classes::free_variables(self.classes, class, visible)?;
        if quirk {
            let at = if parent.outer_instance().is_some() {
                0
            } else {
                inherited
            };
            order.insert(at, "<outer>".into());
            let (_, ty) = self.slot("<outer>").unwrap();
            let name = format!("val${}", self.classes.outer_field(self.class)?);
            candidates.push(("<outer>".into(), ty, name));
        }
        let mut bindings = Vec::with_capacity(candidates.len());
        for name in order.iter().map(String::as_str).chain(
            candidates
                .iter()
                .map(|(n, ..)| n.as_str())
                .filter(|n| !order.iter().any(|o| o == n)),
        ) {
            let Some((local, ty, field)) = candidates.iter().find(|(n, ..)| n == name) else {
                continue;
            };
            let binding = self.capture_binding(local, ty, field.clone());
            let required = local == "<outer>" || parent.local_captures().any(|c| c.local == *local);
            binding.used.set(required);
            bindings.push(binding);
        }
        Ok(bindings)
    }

    /// Spor for en fanget variabel ved opprettelsen av en lokal eller anonym klasse.
    fn capture_slot(&self, name: &str) -> Option<(usize, Type)> {
        self.slot(name).or_else(|| {
            self.before_super
                .then(|| self.slot(&format!("<capture:{name}>")))
                .flatten()
        })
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
        self.lookup_lexical_field(name, &mut None)
    }

    pub(super) fn lookup_lexical_field(
        &self,
        name: &str,
        denied: &mut Option<&'a Class>,
    ) -> Result<Option<ScopedField<'a>>> {
        let mut scope = self.class;
        loop {
            let (found, ambiguous_with) =
                match self.classes.search_field_from(scope, name, self.class)? {
                    FieldSearch::Found(owner, field) => (Some((owner, field)), None),
                    FieldSearch::Ambiguous([first, (second, _)]) => (Some(first), Some(second)),
                    FieldSearch::PackageAccess(owner) => {
                        denied.get_or_insert(owner);
                        (None, None)
                    }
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
            let Some(next) = scope.outer_instance() else {
                return Ok(None);
            };
            scope = self.classes.get(next)?;
        }
        Ok(Some(value))
    }

    pub(super) fn load_lexical_this(&mut self, owner: &Class) -> Result<()> {
        if self.try_load_lexical_this(owner)? {
            Ok(())
        } else if self.method.flags & STATIC != 0 {
            Err("this requires an instance".into())
        } else {
            Err(format!("{} needs an enclosing instance", owner.name))
        }
    }

    pub(super) fn try_load_lexical_this(&mut self, owner: &Class) -> Result<bool> {
        let mut scope = self.class;
        if scope.name != owner.name
            && let Some(outer) = scope.outer_instance()
            && self.method.name == "<init>"
            && let Some((slot, _)) = self.slot("<outer>")
        {
            self.code.local(0x19, slot, 1)?;
            scope = self.classes.get(outer)?;
        } else if scope.name != owner.name
            && self.before_super
            && let Some((slot, ty)) = self.slot("<capture:<outer>>")
        {
            self.code.load(slot, &ty)?;
            scope = self
                .classes
                .get(ty.declared_name().ok_or("invalid enclosing instance")?)?;
        } else if self.method.flags & STATIC != 0 {
            return Ok(false);
        } else {
            self.load_this()?;
        }
        while scope.name != owner.name {
            if let Some(outer) = scope.outer_instance() {
                if self.pool.emitting && !self.probing_types {
                    scope.outer_this.used.set(true);
                }
                let field = self.pool.field(
                    &scope.name,
                    &self.classes.outer_field(scope)?,
                    &format!("L{outer};"),
                );
                self.code.indexed(0xb4, field, 0);
                scope = self.classes.get(outer)?;
                continue;
            }
            let Some(enclosing) = scope.anonymous.as_ref().and_then(|a| a.binding("<outer>"))
            else {
                self.code.op(0x57, -1);
                return Ok(false);
            };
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
        Ok(true)
    }

    /// Laster ytre instans for `class`. Som javacs `makeThis`/`makeOwnerThis`: lokale klasser
    /// krever eksakt leksikalsk klasse, nøstede klasser godtar subtyper.
    pub(super) fn load_enclosing_instance(&mut self, class: &Class) -> Result<()> {
        let scope = self.enclosing_instance(class)?.ok_or_else(|| {
            format!(
                "{} needs an enclosing instance",
                class.outer_instance().unwrap_or_default()
            )
        })?;
        self.load_lexical_this(scope)
    }

    /// Den leksikalt omsluttende klassen som gir `class` sin ytre instans, som javacs
    /// `resolveSelfContaining`.
    pub(super) fn enclosing_instance(&self, class: &Class) -> Result<Option<&'a Class>> {
        self.enclosing_instance_from(class, self.before_super)
    }

    /// Med `skip_self` søker javac fra klassen utenfor, som for den implisitte ytre instansen
    /// i et superkonstruktørkall.
    pub(super) fn enclosing_instance_from(
        &self,
        class: &Class,
        skip_self: bool,
    ) -> Result<Option<&'a Class>> {
        let outer = class
            .outer_instance()
            .ok_or_else(|| format!("{} has no enclosing instance", class.name))?;
        let precise = self.classes.is_lexically_local(class)?;
        let mut scope = self.class;
        loop {
            if (!skip_self || scope.name != self.class.name)
                && if precise {
                    scope.name == outer
                } else {
                    self.classes.is_subtype(&scope.name, outer)?
                }
            {
                return Ok(Some(scope));
            }
            // En anonym klasse uten ytre instans (i this()/super()-argumenter) når bare
            // konstruktørens ytre instans, via `val$this$N`.
            let captured = scope
                .anonymous
                .as_ref()
                .filter(|_| scope.outer_instance().is_none())
                .and_then(|a| a.binding("<outer>"))
                .and_then(|b| b.field.ty.declared_name());
            let Some(name) = captured.or(scope.enclosing.as_deref()) else {
                return Ok(None);
            };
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

fn contains_intersection(ty: &Type) -> bool {
    match ty {
        Type::Intersection(_) => true,
        Type::Array(t) | Type::Super(t) | Type::Extends(t) => contains_intersection(t),
        Type::Member(owner, t) => contains_intersection(owner) || contains_intersection(t),
        Type::Parameterized(_, ts) => ts.iter().any(contains_intersection),
        _ => false,
    }
}

/// Superkonstruktørens `throws` uten typeargumenter: konstruktørens egne typevariabler holdes
/// for seg, klassens viskes.
fn method_throws(parent: &Class, method: &Method) -> Vec<(String, bool)> {
    let class_variables = parent
        .signature
        .as_deref()
        .and_then(crate::signature::declaration_parameters)
        .unwrap_or_default();
    let signature = method.binary_signature.as_deref().unwrap_or_default();
    let throws: Vec<_> = signature.split('^').skip(1).collect();
    method
        .exceptions
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let opaque = throws
                .get(i)
                .and_then(|t| t.strip_prefix('T'))
                .is_some_and(|t| {
                    let variable = t.trim_end_matches(';');
                    !class_variables.iter().any(|(n, _)| *n == variable)
                });
            (name.clone(), opaque)
        })
        .collect()
}
