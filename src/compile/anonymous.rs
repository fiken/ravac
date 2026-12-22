use super::*;

pub(super) struct ScopedField<'a> {
    pub receiver: &'a Class,
    pub owner: &'a Class,
    pub field: &'a Field,
    pub capture: Option<&'a Capture>,
    /// Class declaring another inherited field of the same name when lookup is ambiguous.
    pub ambiguous_with: Option<&'a Class>,
}

impl Anonymous {
    fn binding(&self, name: &str) -> Option<&Capture> {
        self.bindings.get()?.iter().find(|c| c.local == name)
    }

    pub(super) fn thrown_by_constructor(&self, classes: &Classes<'_>) -> Result<Vec<String>> {
        let mut thrown: Vec<&Type> = vec![];
        let initializers = self.initializer_thrown.borrow();
        let supers = self
            .super_constructor
            .get()
            .into_iter()
            .flat_map(|s| &s.thrown);
        let initializers = initializers
            .iter()
            .map(|event| (&event.ty, event.unchecked_try));
        let supers = supers.map(|ty| (ty, false));
        // Flow mostly adds a try's RuntimeException and Error before checked exceptions reach the
        // front of the list.
        let mut exceptions: Vec<_> = initializers.clone().filter(|(_, u)| *u).collect();
        let initializers = initializers.filter(|(_, u)| !*u);
        if classes.compiler_level >= 24 {
            exceptions.extend(supers);
            exceptions.extend(initializers);
        } else {
            exceptions.extend(initializers);
            exceptions.extend(supers);
        }
        for (ty, unchecked_try) in exceptions {
            let name = ty.class_name().ok_or("invalid exception type")?;
            if classes.recover_missing && classes.find(&name)?.is_none() {
                continue;
            }
            if !unchecked_try
                && (classes.is_subtype(&name, "java/lang/RuntimeException")?
                    || classes.is_subtype(&name, "java/lang/Error")?)
            {
                continue;
            }
            let mut covered = false;
            for i in (0..thrown.len()).rev() {
                if types::assignable(classes, ty, thrown[i])? {
                    covered = true;
                    break;
                }
                if types::assignable(classes, thrown[i], ty)? {
                    thrown.remove(i);
                }
            }
            if !covered {
                thrown.insert(0, ty);
            }
        }
        Ok(thrown
            .into_iter()
            .map(|ty| ty.class_name().unwrap().into_owned())
            .collect())
    }

    /// javac's anonymous constructor takes the superclass constructor's parameter names and
    /// modifiers. Add the enclosing instance and captures as for other inner classes.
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
            body: vec![].into(),
            parameter_annotations: Default::default(),
            annotations: Default::default(),
            override_site: None,
            binary_signature: None,
            exceptions: self
                .exceptions
                .get()
                .cloned()
                .or_else(|| super_init.and_then(|m| generics::exception_names(&m.exceptions)))
                .unwrap_or_default()
                .into(),
            final_params: super_init
                .map(|s| s.final_params.clone())
                .unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Qualifier<'q> {
    pub code: &'q std::cell::Cell<Option<Code>>,
    pub receiver: &'q Type,
    pub site: usize,
    pub invalid_enclosing: Option<&'q Type>,
    pub parent: &'q Type,
    pub constructor: Option<&'q infer::DiamondConstructor>,
}

impl<'a> Context<'a, '_> {
    /// javac selects the superclass constructor without the arguments that are not pertinent to
    /// applicability, then checks them against the anonymous class's own constructor.
    fn anonymous_constructor_mismatch(&mut self, first: usize, parent: &Class, args: &[Expr]) {
        let deferred = args.iter().any(|arg| {
            matches!(arg, Expr::Lambda(_) | Expr::MethodReference(..))
                && !infer::pertinent_result(self, arg)
        });
        if !deferred {
            return;
        }
        let simple = parent.name.rsplit(['/', '$']).next().unwrap_or_default();
        let qualified = self.classes.qualified_name(&parent.name);
        let prefix = format!("compiler.err.cant.apply.symbol: kindname.constructor, {simple}, ");
        let location = format!(", kindname.class, {qualified}, (");
        let Some(errors) = self.diagnostics.as_deref_mut() else {
            return;
        };
        for error in &mut errors[first..] {
            if let BodyError::Invocation(message) = &mut error.kind
                && let Some(rest) = message.strip_prefix(&prefix)
                && (rest.contains(".in.lambda:") || rest.contains(".in.mref:"))
                && let Some((types, reason)) = rest.split_once(&location)
            {
                *message = format!(
                    "compiler.err.cant.apply.symbol: kindname.constructor, , {types}, kindname.class, compiler.misc.anonymous.class: {qualified}, ({reason}"
                );
            }
        }
    }

    /// javac captures the type of a creation that inference checks, its enclosing type included,
    /// and an anonymous class cannot name the captured type.
    pub(super) fn check_inferred_creations(&mut self, args: &[Expr]) -> Result<()> {
        if !self.pool.emitting || self.probing_types {
            return Ok(());
        }
        let mut creations = vec![];
        for arg in args {
            specificity::all_results(arg, &mut |part| {
                let parts = match part {
                    Expr::Lambda(lambda) => specificity::lambda_results(lambda),
                    _ => vec![part],
                };
                for part in parts {
                    specificity::all_results(part, &mut |part| {
                        creations.push(part);
                        true
                    });
                }
                true
            });
        }
        for creation in creations {
            let Expr::MemberNew(_, new) = creation else {
                continue;
            };
            let (Some(name), Some(diamond)) = (&new.anonymous, new.args.diamond) else {
                continue;
            };
            let class = self.classes.get(name)?;
            let parent = class.anonymous.as_ref().and_then(|a| a.generic_parent.get());
            let Some(Type::Member(outer, _)) = parent else {
                continue;
            };
            let site = CaptureSite::of(creation);
            let captured = types::capture_at(self.classes, (**outer).clone(), site);
            if captured == **outer {
                continue;
            }
            self.report_body_error(new.base_site, BodyError::NonDenotableEnclosing(captured.clone()))?;
            let mut invalid = vec![];
            invalid_type_arguments(&captured, &mut invalid);
            let parent = self.classes.get(class.anonymous_parent())?;
            self.undenotable_diamond(diamond, parent, &invalid)?;
        }
        Ok(())
    }

    fn undenotable_diamond(&mut self, offset: usize, parent: &Class, invalid: &[Type]) -> Result<()> {
        let owner = crate::diagnostics::TypePrinter::new(self.classes)
            .print(&Type::Object(parent.name.clone().into()));
        let reason = if invalid.len() == 1 { "arg" } else { "args" };
        let invalid = crate::diagnostics::print_types(self.classes, invalid);
        self.case_error(
            offset,
            BodyError::Invocation(format!(
                "compiler.err.cant.apply.diamond.1: (compiler.misc.diamond: {owner}), (compiler.misc.diamond.invalid.{reason}: {invalid}, (compiler.misc.diamond: {owner}))"
            )),
        )
    }

    pub(super) fn capture_binding(
        &self,
        index: Option<usize>,
        local: &str,
        ty: &Type,
        field_name: String,
        variable: String,
    ) -> Capture {
        let key = index.map_or(local, |i| &self.locals[i].0);
        Capture {
            erroneous: index.is_some_and(|i| self.locals[i].1.is_error()),
            resource_use: self.resource_uses.get(key).cloned(),
            initially_unassigned: self.finals.unassigned.contains(key)
                || self.initializing.as_deref() == Some(local),
            readonly: self.final_locals.contains_key(key)
                || self.method.final_params.contains(local),
            reads: Default::default(),
            writes: Default::default(),
            uninitialized: Default::default(),
            local: local.to_owned(),
            variable,
            field: Field {
                offset: None,
                binary_signature: None,
                name: field_name,
                ty: ty.clone(),
                flags: FINAL | 0x1000,
                annotations: Default::default(),
                initializer: None,
                deprecated: false,
                constant: self
                    .local_constants
                    .get(key)
                    .filter(|_| {
                        !self.finals.unassigned.contains(key)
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
        qualifier: Option<Qualifier<'_>>,
    ) -> Result<Type> {
        let created = self.create_anonymous(binary, args, target, qualifier);
        let class = self.classes.get(binary)?;
        if let Some(anon) = &class.anonymous
            && anon.bindings.get().is_none()
            && self.pool.emitting
            && !self.probing_types
            && let Some(parent) = self.classes.find(class.anonymous_parent())?
        {
            let bindings = self.anonymous_bindings(class, parent)?;
            anon.failed_bindings.set(Some(bindings));
        }
        created
    }

    fn create_anonymous(
        &mut self,
        binary: &str,
        args: &InvocationArgs,
        target: Option<&Type>,
        qualifier: Option<Qualifier<'_>>,
    ) -> Result<Type> {
        let entry_depth = self.code.stack_depth();
        let mut trace_actual = None;
        let mut _body_trace = None;
        let access_site = self.attribution_site.unwrap_or(args.offset);
        let class = self.classes.get(binary)?;
        let anon = class.anonymous.as_ref().ok_or("expected anonymous class")?;
        if let Some(name) = self.classes.bad_supertype(&class.name)? {
            self.case_error(args.offset, BodyError::BadClass(name))?;
        }
        let enum_parent = class.flags & ENUM == 0
            && self.diagnostics.is_some()
            && !self.probing_types
            && self
                .classes
                .find(class.anonymous_parent())?
                .is_some_and(|p| p.flags & ENUM != 0);
        if enum_parent {
            self.diagnose_argument_expressions(&args.values, false);
            self.case_error(
                args.offset,
                BodyError::Invocation("compiler.err.enum.cant.be.instantiated".into()),
            )?;
        }
        if enum_parent
            || self.classes.recover_missing
                && self.classes.find(class.anonymous_parent())?.is_none()
        {
            if !enum_parent {
                self.diagnose_argument_expressions(&args.values, false);
            }
            // javac attributes the body of an anonymous class with an erroneous supertype.
            if self.diagnostics.is_some()
                && self.pool.emitting
                && !self.probing_types
                && anon.bindings.get().is_none()
            {
                if !enum_parent {
                    self.classes
                        .recover_supertype(class.anonymous_parent(), false);
                }
                let parent = self.classes.get(class.anonymous_parent())?;
                let has_outer = self.local_class_has_outer(class);
                super::local_classes::set_has_outer(&anon.has_outer, has_outer);
                let bindings = self.anonymous_bindings(class, parent)?;
                let _ = anon.bindings.set(bindings);
                let throwable = Type::Object("java/lang/Throwable".into());
                let _ = anon.enclosing_handlers.set(vec![throwable]);
                let _ = self.compile_group(class);
            }
            self.failed_value_site = Some(args.offset);
            self.code.op(0x01, 1);
            return Ok(Type::Error(None));
        }
        if !anon.diamond
            && let Some(ty) = anon.generic_parent.get()
            && self.reject_wildcard_creation(ty, args, Some(class))?
        {
            return Ok(Type::Null);
        }
        if !anon.diamond
            && let Some(ty) = anon.generic_parent.get()
        {
            if let Type::Member(outer, _) = ty
                && let Some(sites) = &class.hierarchy_sites
            {
                // javac validates the qualifier's arguments of the superclass at the body.
                let mut applications = vec![];
                super::outer_applications(outer, sites.declaration, &mut applications);
                if let Some(inner) = args.type_arguments.and_then(|k| {
                    self.class
                        .source
                        .as_ref()?
                        .type_application(&TypeUseSite::At(k))
                }) {
                    applications.extend(inner.iter().map(|a| TypeApplication {
                        ty: a.ty.clone(),
                        open: a.open,
                        arguments: a.arguments.clone(),
                    }));
                }
                super::validate_type(
                    ty,
                    self.classes,
                    &mut applications.iter().peekable(),
                    &mut self.diagnostics.as_deref_mut(),
                )?;
            } else {
                self.check_declared_type(ty, args.type_arguments.map(TypeUseSite::At))?;
            }
        }
        let parent = self.classes.get(class.anonymous_parent())?;
        if qualifier.is_none() && self.local_before_super(parent) {
            self.case_error(args.offset, BodyError::BeforeConstructor("this".into()))?;
        } else if qualifier.is_none()
            && self.classes.compiler_level >= 24
            && self.uninitialized_enclosing_instance(parent)?
        {
            self.case_error(args.offset, BodyError::BeforeConstructor("this".into()))?;
            self.code.op(0x01, 1);
            return Ok(Type::Object(binary.into()));
        }
        if qualifier.is_none()
            && self.crosses_static_member(parent, self.lexical_method.flags & STATIC != 0)?
        {
            self.case_error(
                args.offset,
                BodyError::LocalInStatic(parent.local.as_ref().unwrap().name.clone()),
            )?;
        }
        // Before javac 24, both `new` and the anonymous class's `super()` look for the instance.
        if qualifier.is_none()
            && self.classes.compiler_level < 24
            && self.diagnostics.is_some()
            && let Some(outer) = parent.outer_instance()
            && self.lexically_encloses(outer)?
            && self
                .type_probe(&mut Pool::default())
                .load_enclosing_instance(parent)
                .is_err()
        {
            self.non_static_variable("this", Some(args.offset))?;
        }
        if self.reject_nongeneric_diamond(
            parent,
            args,
            anon.diamond_outer.as_deref(),
            Some(class),
        )? {
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        if self.reject_explicit_diamond(parent, args, None)? {
            if parent.flags & INTERFACE != 0
                && !anon.qualified
                && let Some(sites) = &class.hierarchy_sites
            {
                self.attribution_error(
                    sites.start,
                    BodyError::Invocation("compiler.err.no.intf.expected.here".into()),
                );
            }
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        if parent.flags & INTERFACE != 0 {
            if let Some(site) = anon.first_argument {
                for arg in args
                    .values
                    .iter()
                    .filter(|arg| !calls::deferred_argument(arg))
                {
                    let ty = self.expr(arg)?;
                    self.discard(&ty);
                }
                self.attribution_error(site, BodyError::AnonymousInterfaceArgs);
            }
            if let Some(types) = &args.constructor_types {
                self.attribution_error(types.sites[0], BodyError::AnonymousInterfaceTypeArgs);
            }
        }
        // javac's Attr.visitNewClass checks for an outer instance of the superclass
        // (Resolve.resolveImplicitThis).
        if qualifier.is_none()
            && parent.local.is_none()
            && parent.flags & INTERFACE == 0
            && let Some(outer) = parent.outer_instance()
            && !self.probing_types
            && let found = self.enclosing_instance(parent)?.is_some()
            && (!found || self.method.flags & STATIC != 0)
        {
            if found || self.lexically_encloses(outer)? {
                self.non_static_variable("this", Some(args.offset))?;
            } else {
                self.attribution_error(
                    args.offset,
                    BodyError::EnclosingInstanceRequired(parent.name.clone()),
                );
            }
        }
        if anon.bindings.get().is_none() {
            super::local_classes::set_has_outer(&anon.has_outer, self.local_class_has_outer(class));
        }
        // javac drops these annotations when the class is created inside a lambda body.
        if !self.method.name.starts_with("lambda$") {
            self.code.annotate_instruction(
                &anon.new_annotations,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
        }
        if anon.diamond && self.classes.source_level < 9 {
            let error = BodyError::AnonymousDiamondSource(parent.declaration_type());
            let Some((errors, offset)) = self.diagnostics.as_deref_mut().zip(args.diamond) else {
                return Err(error.plain_message(self.classes));
            };
            errors.push(BodyDiagnostic {
                offset,
                kind: error,
            });
        }
        let check_enclosing = |ctx: &mut Self| -> Result<()> {
            if let Some(q) = qualifier
                && let Some(ty) = q.invalid_enclosing
            {
                ctx.report_body_error(q.site, BodyError::NonDenotableEnclosing(ty.clone()))?;
            }
            Ok(())
        };
        let mut diamond_arguments = None;
        let qualified_diamond = qualifier.filter(|_| anon.diamond).and_then(|q| {
            (matches!(q.parent, Type::Parameterized(..) | Type::Member(..))
                || q.constructor.is_some_and(|d| d.unchecked_params.is_some()))
            .then_some(q.parent)
            .or_else(|| anon.generic_parent.get())
        });
        let mut constructor = qualifier.and_then(|q| q.constructor.cloned());
        let mut inferred = if let Some(ty) = qualified_diamond {
            Some(match ty {
                Type::Member(_, leaf) => (**leaf).clone(),
                _ => ty.clone(),
            })
        } else if anon.diamond {
            if self.classes.compiler_level <= 21 {
                for arg in &args.values {
                    if let Expr::Anonymous(name, site) = arg
                        && let Ok(child) = self.classes.get(name)
                        && child.anonymous.as_ref().is_some_and(|a| a.diamond)
                        && let Ok(base) = self.classes.get(child.anonymous_parent())
                        && base.flags & (INTERFACE | ABSTRACT) != 0
                    {
                        self.case_error(
                            site.offset,
                            BodyError::Invocation(format!(
                                "compiler.err.abstract.cant.be.instantiated: {}",
                                self.classes.symbol_name(&base.name)
                            )),
                        )?;
                    }
                }
            }
            let enclosing = anon.diamond_outer.as_deref();
            let constructor_arguments = !args.values.is_empty()
                || parent
                    .methods
                    .iter()
                    .any(|m| m.name == "<init>" && m.flags & VARARGS != 0 && m.params.len() == 1);
            let jls = if !class.interfaces.is_empty()
                || enclosing.is_some()
                || constructor_arguments
                || matches!(target, Some(Type::Parameterized(..)))
            {
                match infer::diamond(self, parent, enclosing, target, args, true) {
                    Ok(inferred) => inferred,
                    Err(message) => return self.rejected_diamond(parent, target, args, message),
                }
            } else {
                None
            };
            match jls {
                Some(d) => {
                    constructor = d.constructor;
                    Some(d.ty)
                }
                None => target
                    .map(|t| generics::constructed_type(self.classes, parent, t))
                    .transpose()?,
            }
        } else {
            None
        };
        let unchecked_params = constructor
            .as_ref()
            .and_then(|d| d.unchecked_params.clone());
        if !class.interfaces.is_empty()
            || parent.name == "java/lang/Object" && args.values.is_empty()
        {
            // A probe may lack the target available during final compilation. Wait for that target.
            if anon.diamond && inferred.is_none() && !self.probing_types {
                inferred = generics::diamond_from_bounds(parent);
            }
            self.code.indexed(0xbb, self.pool.class(binary), 1);
            self.code.op(0x59, 1);
            if class.outer_instance().is_some() {
                self.load_anonymous_outer(class, args.offset)?;
            }
        } else {
            let member = anon
                .diamond_outer
                .as_ref()
                .zip(inferred.as_ref().filter(|_| unchecked_params.is_none()))
                .map(|(outer, inner)| Type::Member(outer.clone(), Box::new(inner.clone())));
            let receiver = qualified_diamond
                .or(member.as_ref())
                .or(inferred
                    .as_ref()
                    .filter(|t| unchecked_params.is_some() || matches!(t, Type::Parameterized(..))))
                .or_else(|| anon.generic_parent.get())
                .or(anon.diamond.then_some(&Type::Wildcard));
            let raw = match qualifier {
                _ if !matches!(receiver, None | Some(Type::Object(_))) => false,
                Some(q) => self.raw_qualifier(parent, q.receiver)?,
                None => true,
            };
            let mut lookup = Context::new(class, self.classes, self.method, self.pool);
            lookup.method_owners = self.method_owners.clone();
            lookup.diagnostics = self.diagnostics.as_deref_mut();
            let Some(mut candidates) = lookup.constructor_candidates(
                parent,
                receiver,
                &args.values,
                args.constructor_types.as_deref(),
                Some(args.offset),
                calls::ConstructorUse::Super { raw },
            )?
            else {
                self.code.op(0x01, 1);
                check_enclosing(self)?;
                return Ok(Type::Object(binary.into()));
            };
            if let Some(choice) = &constructor {
                self.select_diamond_constructor(
                    parent,
                    &mut candidates,
                    choice,
                    class.hierarchy_sites.as_ref().map(|s| s.declaration),
                    args.offset,
                )?;
            }
            if let (Some(params), [candidate]) =
                (unchecked_params.as_deref(), candidates.as_slice())
                && !self.check_erased_anonymous_arguments(
                    candidate,
                    params,
                    args,
                    class.hierarchy_sites.as_ref().map(|s| s.declaration),
                    qualifier.map(|q| q.receiver),
                    constructor.as_ref().is_some_and(|c| c.varargs),
                )?
            {
                self.code.op(0x01, 1);
                return Ok(Type::Null);
            }
            let outer = AllocationOuter::Anonymous {
                body_end: class.hierarchy_sites.as_ref().map_or(args.end, |s| s.end),
                enclosing: class.outer_instance().is_some(),
                qualifier: qualifier.and_then(|q| Some((q.code.take()?, q.receiver.clone()))),
            };
            let trace_candidates = (self.classes.resolution_notes.is_some()
                && !self.probing_types
                && self.pool.emitting)
                .then(|| candidates.clone());
            if let (Some(params), [candidate]) =
                (unchecked_params.as_deref(), candidates.as_mut_slice())
            {
                let expand = constructor.as_ref().is_some_and(|c| c.varargs);
                Self::keep_callback_targets(candidate, params, &args.values, expand);
            }
            let first = self.diagnostic_count();
            let single = candidates.len() == 1;
            let Some((method, actual)) =
                self.allocation_arguments(binary, parent, receiver, &mut candidates, args, outer)?
            else {
                if single {
                    self.anonymous_constructor_mismatch(first, parent, &args.values);
                }
                check_enclosing(self)?;
                return Ok(Type::Object(binary.into()));
            };
            if self.pool.emitting
                && !self.probing_types
                && let Some(q) = qualifier
                && let Some(site) = class.hierarchy_sites.as_ref().map(|s| s.declaration)
            {
                self.check_passed_parameters(parent, method, q.parent, site)?;
            }
            if self.pool.emitting
                && !self.probing_types
                && qualifier.is_none()
                && unchecked_params.is_none()
                && let Some(site) = class.hierarchy_sites.as_ref().map(|s| s.declaration)
                && let Some(message) =
                    self.ambiguous_anonymous_super(class, parent, receiver, method, raw, site)?
            {
                self.case_error(site, BodyError::AnonymousConstructor { message, after_super: site + 1 })?;
            }
            if self.pool.emitting
                && !self.probing_types
                && unchecked_params.is_none()
                && let Some(receiver @ (Type::Parameterized(..) | Type::Member(..))) = receiver
                && let Some(site) = class.hierarchy_sites.as_ref().map(|s| s.declaration)
                && let Some((variables, params)) =
                    generics::foreign_type_variables(self.classes, receiver, method, |class| {
                        Ok(class.name == self.class.name || self.lexically_encloses(&class.name)?)
                    })?
            {
                let around = args.diamond.into_iter().chain(self.call_parens.iter().copied().flatten());
                self.classes.anonymous_checks.borrow_mut().push((site, args.offset, around.collect()));
                let mut body = Context::new(class, self.classes, self.method, self.pool);
                body.method_owners = self.method_owners.clone();
                body.diagnostics = self.diagnostics.as_deref_mut();
                body.check_anonymous_super_variables(parent, receiver, &variables, &params, site)?;
                let enclosing = qualifier.map(|q| q.receiver);
                self.check_anonymous_arguments(method, receiver, params, args, enclosing, site)?;
            }
            if let Some(mut candidates) = trace_candidates
                && let Some(sites) = &class.hierarchy_sites
            {
                _body_trace = self
                    .classes
                    .resolution_notes
                    .as_ref()
                    .map(|n| n.anonymous_body(args.offset));
                let params = &method.params;
                let phase = if method.flags & VARARGS != 0
                    && !self.compatible(&actual, params, true).unwrap_or(false)
                {
                    "VARARITY"
                } else if self.compatible(&actual, params, false).unwrap_or(false) {
                    "BASIC"
                } else {
                    "BOX"
                };
                let mut actual = actual.clone();
                if let Some(q) = qualifier {
                    actual.insert(0, q.receiver.clone());
                }
                trace_actual = Some((actual, phase));
                let _ = self.trace_super_constructor(
                    class,
                    parent,
                    receiver,
                    &mut candidates,
                    params,
                    sites.declaration,
                );
            }
            if !self.probing_types {
                let bridge = protected::constructor_bridge(class, parent, method, self.classes)?;
                let params: Vec<Type> = if qualifier.is_some() {
                    method.params.iter().map(Type::erased).collect()
                } else {
                    // javac's `memberType` of the superclass constructor in the anonymous class's
                    // supertype, erased.
                    match method.declared_parameters(self.classes, receiver)? {
                        Some(params) => params.iter().map(Type::erased).collect(),
                        None => method.declared_params(),
                    }
                };
                let super_init = anon.super_constructor.get_or_init(|| SuperConstructor {
                    qualifier: qualifier.map(|q| q.receiver.clone()),
                    bridge,
                    descriptor: parent.binary_descriptor(method),
                    params: (**method)
                        .params
                        .iter()
                        .zip(params)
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
                    captures: parent.local_captures().map(|c| c.variable.clone()).collect(),
                    exceptions: method.throws().into_owned(),
                    thrown: generics::declared_throws(self.classes, parent, receiver, method),
                });
                if super_init.descriptor != parent.binary_descriptor(method) {
                    return Err("inconsistent superclass constructor for anonymous class".into());
                }
            }
            if self.pool.emitting {
                if unchecked_params.is_none()
                    && let Some(site) = class.hierarchy_sites.as_ref().map(|s| s.declaration)
                {
                    method.report_raw_call(self.classes, site);
                }
                // The synthesized constructor calls the superclass constructor from the class body.
                crate::lint::api::method(
                    self.classes,
                    class,
                    parent,
                    method,
                    class.hierarchy_sites.as_ref().map(|s| s.declaration),
                    None,
                );
            }
            if anon.diamond
                && unchecked_params.is_none()
                && !matches!(inferred, Some(Type::Parameterized(..)))
            {
                inferred =
                    generics::diamond_from_arguments(self.classes, parent, None, method, &actual);
            } else if self.observe == Some(args.offset) {
                diamond_arguments =
                    generics::diamond_from_arguments(self.classes, parent, None, method, &actual);
            }
        }
        if self.observe == Some(args.offset) && !anon.diamond {
            // The analyzer asks what diamond would infer for the explicit supertype.
            self.observed = target
                .map(|t| generics::constructed_type(self.classes, parent, t))
                .transpose()?
                .filter(|t| matches!(t, Type::Parameterized(..)))
                .or(diamond_arguments);
        }
        check_enclosing(self)?;
        if anon.diamond && unchecked_params.is_none() {
            let mut invalid_arguments = Vec::new();
            if let Some(enclosing) = qualifier.and_then(|q| q.invalid_enclosing) {
                invalid_type_arguments(enclosing, &mut invalid_arguments);
            }
            let diamond = args.diamond;
            let outer = qualifier
                .and_then(|q| match q.parent {
                    Type::Member(outer, _) => Some(outer.as_ref()),
                    _ => None,
                })
                .or(anon.diamond_outer.as_deref());
            let bindings = outer.and_then(|t| types::enclosing_bindings(self.classes, parent, t).ok());
            let formals = parent
                .signature
                .as_deref()
                .and_then(|s| {
                    crate::signature::scoped_parameters(s, &|n| bindings.as_ref()?.get(n).cloned())
                })
                .unwrap_or_default();
            // Without a target every argument is inferred from its bound alone.
            let mut inferred = inferred
                .or_else(|| {
                    (!formals.is_empty() && !self.probing_types).then(|| {
                        Type::Parameterized(
                            parent.name.clone().into(),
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
            for (i, arg) in args.iter_mut().enumerate() {
                let formal = formals.get(i).map(|(_, t)| t);
                if let (Type::Wildcard, Some(formal @ Type::Variable(_, bound))) = (&*arg, formal) {
                    let open = std::cell::Cell::new(false);
                    let mut resolved = crate::syntax::map_variables(bound, &|n, _| {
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
                        invalid_arguments.push(formal.clone());
                        continue;
                    }
                    if let Type::Intersection(bounds) = &mut resolved {
                        types::order_intersection(self.classes, bounds);
                    }
                    *arg = resolved;
                }
                match arg {
                    Type::Extends(_) | Type::Super(_) => {
                        invalid_arguments.push(formal.unwrap_or(arg).clone())
                    }
                    t if !t.denotable() => invalid_arguments.push(t.clone()),
                    _ => {}
                }
            }
            let args = &*args;
            if !invalid_arguments.is_empty() {
                let (Some(offset), false) = (diamond, self.probing_types) else {
                    return Err("anonymous superclass type arguments are not denotable".into());
                };
                self.undenotable_diamond(offset, parent, &invalid_arguments)?;
            }
            if !self.probing_types {
                for arg in args {
                    if let Some(error) = self.type_access_error(arg, TypeAccess::Inferred)? {
                        self.recover_access_error(access_site, error)?;
                        break;
                    }
                }
            }
            let outer = match qualified_diamond {
                Some(Type::Member(outer, _)) => Some(outer),
                _ => anon.diamond_outer.as_ref(),
            };
            if let Some(outer) = outer {
                inferred = Type::Member(outer.clone(), Box::new(inferred));
            }
            if self.probing_types {
                self.anonymous_parents.bind(anon, inferred);
            } else if anon.generic_parent.get_or_init(|| inferred.clone()) != &inferred
                && invalid_arguments.is_empty()
            {
                return Err("inconsistent target types for anonymous class".into());
            }
        }
        if self.probing_types {
            while self.code.stack_depth() > entry_depth {
                self.code.op(0x57, -1);
            }
            self.code.op(0x01, 1);
            return Ok(Type::Object(binary.into()));
        }
        if anon.bytecode.get().is_none() {
            anon.created_before_super.set(self.before_super);
            if !self.before_super {
                let unassigned: HashSet<String> = self
                    .class
                    .fields
                    .iter()
                    .filter(|f| {
                        self.tracks_final(f)
                            && !self.finals.definite.contains(&f.name)
                            && self.class.field_initializer(f).is_none()
                    })
                    .map(|f| f.name.clone())
                    .collect();
                let _ = anon
                    .unassigned_fields
                    .set((self.class.name.clone(), unassigned.into()));
            }
            let bindings = self.anonymous_bindings(class, parent)?;
            anon.bindings
                .set(bindings)
                .map_err(|_| "recursive anonymous class allocation")?;
            self.copy_captures(class)?;
            let mut handlers = match &self.class.anonymous {
                Some(outer) if matches!(self.method.name.as_str(), "<init>" | "<clinit>") => {
                    outer.enclosing_handlers.get().cloned().unwrap_or_default()
                }
                _ => self.enclosing_throws()?,
            };
            handlers.extend(self.catches.iter().cloned().map(|name| Type::Object(name.into())));
            if let Some(init) = anon.super_constructor.get() {
                handlers.extend(init.exceptions.iter().cloned());
            }
            let _ = anon.enclosing_handlers.set(handlers);
            anon.in_guard.set(self.ignore_thrown);
            let scope = if self.serial_access.is_some() {
                self.serial_access
            } else {
                crate::lint::serial::AccessScope::for_class(class, self.classes)?
            };
            if let Some(scope) = scope {
                self.classes
                    .serial_scopes
                    .borrow_mut()
                    .insert(class.name.clone(), scope);
            }
            let bytes = self.compile_group(class)?;
            self.check_capture_field_names(class);
            if let Some((_, remaining)) = anon.unassigned_fields.get() {
                let remaining = remaining.borrow();
                for field in self.class.fields.iter() {
                    if self.tracks_final(field)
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
        } else if !self.before_super && anon.unassigned_fields.get().is_some() {
            // javac's `Flow` analyzes the initializers again for each constructor.
            let mut reads = anon.outer_reads.borrow_mut();
            for (name, offset, reported) in reads.iter_mut().filter(|(.., r)| !*r) {
                if self.class.fields.iter().any(|f| {
                    f.name == *name
                        && self.tracks_final(f)
                        && !self.finals.definite.contains(&f.name)
                        && self.class.field_initializer(f).is_none()
                }) {
                    *reported = true;
                    self.assignment_error(AssignmentError::Uninitialized, name, Some(*offset))?;
                    self.finals.definite.insert(name.clone());
                }
            }
        }
        // The call site already reported exceptions thrown by the superclass constructor.
        let thrown = anon.initializer_thrown.borrow();
        let declared = anon
            .super_constructor
            .get()
            .map(|s| s.exceptions.as_slice());
        'thrown: for event in thrown.iter().filter(|event| !event.unchecked_try) {
            for super_thrown in declared.unwrap_or_default() {
                if types::assignable(self.classes, &event.ty, super_thrown)? {
                    continue 'thrown;
                }
            }
            self.escape(event.clone())?;
        }
        for c in anon.bindings.get().into_iter().flatten() {
            self.check_capture(c)?;
        }
        self.leave_class_bodies(class);
        for c in class.local_captures() {
            match self.capture_slot(&c.local).filter(|_| c.local == "<outer>") {
                Some((slot, ty)) => self.code.load(slot, &ty)?,
                None => self.load_captured(c)?,
            }
        }
        let init = anon
            .constructor
            .get()
            .ok_or("missing anonymous constructor")?;
        if let Some(notes) = &self.classes.resolution_notes
            && self.pool.emitting
            && let Some(sites) = &class.hierarchy_sites
        {
            let (actual, phase) = trace_actual
                .as_ref()
                .map_or((&[][..], "BASIC"), |(types, phase)| {
                    (types.as_slice(), *phase)
                });
            notes.anonymous_constructor(
                self.classes,
                class,
                init,
                args.offset,
                sites.end,
                actual,
                phase,
            );
        }
        let (descriptor, slots) = self.constructor_target(class, init)?;
        let index = self.pool.method(binary, "<init>", &descriptor);
        self.code.indexed(0xb7, index, -1 - slots);
        Ok(Type::Object(binary.into()))
    }

    /// The ambiguity of the super call in the constructor that javac adds to an anonymous class,
    /// which passes on the parameters of the chosen constructor.
    fn ambiguous_anonymous_super(
        &self,
        class: &'a Class,
        parent: &'a Class,
        receiver: Option<&Type>,
        method: &calls::Candidate<'a>,
        raw: bool,
        site: usize,
    ) -> Result<Option<String>> {
        // javac's constructor keeps the type parameters of a generic constructor.
        let declared = if method.generic() && !method.raw_receiver {
            let supertype = receiver.filter(|t| matches!(t, Type::Parameterized(..) | Type::Member(..)));
            method.declared_parameters(self.classes, supertype).ok().flatten()
        } else {
            None
        };
        let params = declared.as_ref().unwrap_or(&method.params);
        let mut pool = Pool::default();
        let mut errors = vec![];
        let mut probe = Context::new(class, self.classes, self.method, &mut pool);
        probe.method_owners = self.method_owners.clone();
        probe.probing_types = true;
        probe.diagnostics = Some(&mut errors);
        let mut inputs = Vec::new();
        for (i, ty) in params.iter().enumerate() {
            let name = format!("<super-parameter-{i}>");
            probe.declare(&name, ty)?;
            inputs.push(Expr::Name(name, None));
        }
        let Ok(Some(mut candidates)) = probe.constructor_candidates(
            parent,
            receiver,
            &inputs,
            None,
            None,
            calls::ConstructorUse::Super { raw },
        ) else {
            return Ok(None);
        };
        if candidates.len() < 2 {
            return Ok(None);
        }
        let _ = probe.select(
            parent,
            calls::ReceiverType::Lexical(receiver),
            &mut candidates,
            &inputs,
            CallContext::Infer,
            Some(site),
            calls::ArgumentCheck::Applicability,
        );
        drop(probe);
        Ok(errors.into_iter().find_map(|e| match e.kind {
            BodyError::Invocation(m) if m.starts_with("compiler.err.ref.ambiguous") => Some(m),
            _ => None,
        }))
    }

    fn trace_super_constructor(
        &self,
        class: &'a Class,
        parent: &'a Class,
        receiver: Option<&Type>,
        candidates: &mut [calls::Candidate<'a>],
        params: &[Type],
        site: usize,
    ) -> Result<()> {
        let mut pool = Pool::default();
        let mut probe = Context::new(class, self.classes, self.method, &mut pool);
        probe.method_owners = self.method_owners.clone();
        probe.probing_types = true;
        let mut inputs = Vec::new();
        for (i, ty) in params.iter().enumerate() {
            let name = format!("<super-parameter-{i}>");
            probe.declare(&name, ty)?;
            inputs.push(Expr::Name(name, None));
        }
        probe.select(
            parent,
            calls::ReceiverType::Lexical(receiver),
            candidates,
            &inputs,
            CallContext::Infer,
            Some(site),
            calls::ArgumentCheck::TraceSuper,
        )?;
        Ok(())
    }

    /// Locals an anonymous class can capture, in javac's `FreeVarCollector` order. Start with
    /// superclass captures, then names in the class body by first occurrence. In a constructor with
    /// an enclosing instance, javac also captures its `this$N` parameter.
    fn anonymous_bindings(&self, class: &Class, parent: &Class) -> Result<Vec<Capture>> {
        let modern = self.classes.compiler_level >= 24;
        let locals = self.visible_locals();
        let mut visible = self.visible_variables()?;
        // The type, field name and local of each variable that can be captured.
        let mut candidates: indexmap::IndexMap<String, (Type, String, Option<usize>)> =
            Default::default();
        for (index, (name, ty)) in self.locals.iter().enumerate() {
            let name = local_classes::variable_name(name);
            if locals.get(name) == Some(&index) {
                let variable = format!("{name}@{}", visible[name]);
                candidates.insert(variable, (ty.clone(), format!("val${name}"), Some(index)));
            }
        }
        let early = self.class.local_captures().filter(|_| self.before_super);
        for c in self.capturable().chain(early) {
            if self.slot(&c.local).is_none() && self.capture_key(c)? == c.local {
                let name = match modern {
                    true => local_classes::variable_name(&c.local),
                    false => &c.field.name,
                };
                let field = format!("val${name}");
                let ty = c.field.ty.clone();
                candidates.entry(c.variable.clone()).or_insert((ty, field, None));
                visible.insert(&c.local, local_classes::declaring_class(&c.variable));
            }
        }
        let quirk = self.classes.compiler_level < 24
            && self.method.name == "<init>"
            && self.slot("<outer>").is_some()
            && class.outer_this.early_enclosing.get().is_none();
        let (inherited, used) =
            local_classes::free_variables(self.classes, class, &visible, vec![])?;
        let mut order = indexmap::IndexSet::<String>::default();
        let known = !local_classes::needed_first(self.classes, class, parent);
        let created = parent.local_captures().filter(|_| known);
        let created = created.map(|c| (&c.variable, Some(&c.field.ty)));
        for (variable, ty) in used.iter().map(|(v, ty)| (v, ty.as_ref())).chain(created) {
            order.insert(variable.clone());
            if let Some(ty) = ty
                && !candidates.contains_key(variable)
            {
                let field = format!("val${}", local_classes::variable_name(variable));
                candidates.insert(variable.clone(), (ty.clone(), field, None));
            }
        }
        if quirk {
            let at = if parent.outer_instance().is_some() {
                0
            } else {
                inherited
            };
            order.shift_insert(at, "<outer>".into());
            let (_, ty) = self.slot("<outer>").unwrap();
            let name = format!("val${}", self.classes.outer_field(self.class)?);
            candidates.insert("<outer>".into(), (ty, name, self.local_index("<outer>")));
        }
        let mut bindings = Vec::with_capacity(candidates.len());
        for variable in order
            .iter()
            .chain(candidates.keys().filter(|v| !order.contains(*v)))
        {
            let Some((ty, field, index)) = candidates.get(variable) else {
                continue;
            };
            let name = local_classes::variable_name(variable);
            let mut binding = match index {
                Some(_) => {
                    self.capture_binding(*index, name, ty, field.clone(), variable.clone())
                }
                None => self.variable_binding(variable.clone(), ty)?,
            };
            binding.field.name.clone_from(field);
            binding.used.set(order.contains(variable));
            bindings.push(binding);
        }
        // Fields of variables the class does not capture do not count.
        let captured = bindings.iter().filter(|b| b.used.get()).count();
        local_classes::name_capture_fields(&mut bindings[..captured]);
        Ok(bindings)
    }

    /// Slot for a captured variable when creating a local or anonymous class.
    pub(super) fn capture_slot(&self, name: &str) -> Option<(usize, Type)> {
        self.slot(name).or_else(|| {
            self.before_super
                .then(|| self.slot(&format!("<capture:{name}>")))
                .flatten()
        })
    }

    pub(super) fn check_capture(&mut self, c: &Capture) -> Result<()> {
        if c.reads.borrow().is_empty()
            && c.writes.borrow().is_empty()
            && c.uninitialized.borrow().is_empty()
        {
            return Ok(());
        }
        let name = &c.local;
        if self.slot(name).is_none()
            && let Some((_, outer)) = self.enclosing_capture(&c.variable)?
        {
            for read in c.uninitialized.borrow_mut().iter_mut() {
                read.class.clone_from(&self.class.name);
                read.initializer &= self.in_initializer();
            }
            outer.add_uses(c);
            return Ok(());
        }
        for read in c.uninitialized.borrow().iter() {
            self.assignment_error(AssignmentError::Uninitialized, name, Some(read.offset))?;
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
            && !self.assigned_outer(&capture.local)
        {
            capture.uninitialized.borrow_mut().push(UninitializedUse {
                offset,
                class: self.class.name.clone(),
                initializer: self.in_initializer(),
            });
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
        denied: &mut Option<(&'a Class, &'a Field)>,
    ) -> Result<Option<ScopedField<'a>>> {
        let mut scope = self.class;
        loop {
            let (found, ambiguous_with) = match self.search_field_cached(scope, name)? {
                    FieldSearch::Found(owner, field) => (Some((owner, field)), None),
                    FieldSearch::Ambiguous([first, (second, _)]) => (Some(first), Some(second)),
                    FieldSearch::Inaccessible(owner, field) => {
                        denied.get_or_insert((owner, field));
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
                .or_else(|| {
                    scope
                        .copied_captures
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
            let enclosing = if scope.outer_this.early_enclosing.get().is_some() {
                scope.enclosing.as_deref()
            } else {
                scope.outer_instance()
            };
            let Some(next) = enclosing else {
                return Ok(None);
            };
            scope = self.classes.get(next)?;
        }
        Ok(Some(value))
    }

    pub(super) fn uninitialized_receiver(&self, owner: &Class) -> Result<bool> {
        if self.lexical_method.flags & STATIC != 0 {
            return Ok(false);
        }
        let mut scope = self.class;
        if scope.name == owner.name {
            return Ok(self.before_super);
        }
        while let Some(enclosing) = &scope.enclosing {
            if *enclosing == owner.name
                && (scope.outer_this.early_enclosing.get().is_some()
                    || scope
                        .anonymous
                        .as_ref()
                        .is_some_and(|a| a.created_before_super.get()))
            {
                return Ok(true);
            }
            if scope.outer_instance().is_none() {
                break;
            }
            scope = self.classes.get(enclosing)?;
        }
        Ok(false)
    }

    pub(super) fn load_lexical_this(&mut self, owner: &Class) -> Result<()> {
        if self.try_load_lexical_this(owner, None)? {
            Ok(())
        } else if self.method.flags & STATIC != 0 {
            Err("this requires an instance".into())
        } else {
            Err(format!("{} needs an enclosing instance", owner.name))
        }
    }

    pub(super) fn try_load_lexical_this(
        &mut self,
        owner: &Class,
        site: Option<usize>,
    ) -> Result<bool> {
        let mut scope = self.class;
        // Lower discarded this call before receiver capture. Its arguments
        // still need attribution, but the static lambda has no receiver slot.
        if let references::ReceiverUses::Pruned(uses) = self.lambda_receivers
            && self.omitted_lambda_receiver(owner)?
            && site.is_some_and(|offset| {
                uses.iter()
                    .any(|(at, name)| *at == offset && name == &owner.name)
            })
        {
            self.code.op(0x01, 1);
            return Ok(true);
        }
        if self.observe_constructor_receiver(owner, site) {
            self.code.op(0x01, 1);
            return Ok(true);
        }
        let captured =
            self.before_super && scope.name != owner.name && self.method.flags & STATIC != 0;
        let probing = captured && self.probing_types;
        if probing {
            let Some(outer) = scope.outer_instance() else {
                return Ok(false);
            };
            self.code.op(0x01, 1);
            scope = self.classes.get(outer)?;
        } else if captured
            && let Some((slot, ty)) = self.slot(&format!("<enclosing:{}>", owner.name))
        {
            self.code.load(slot, &ty)?;
            return Ok(true);
        } else if scope.name != owner.name
            && let Some(outer) = scope.outer_instance()
            && self.method.name == "<init>"
            && let Some((slot, _)) = self.slot("<outer>")
        {
            self.code.local(0x19, slot, 1)?;
            scope = self.classes.get(outer)?;
        } else if scope.name != owner.name
            && let Some((slot, ty)) = self.slot("<capture:<outer>>")
        {
            self.code.load(slot, &ty)?;
            scope = self
                .classes
                .get(ty.declared_name().ok_or("invalid enclosing instance")?)?;
        } else if self.method.flags & STATIC != 0 || self.before_super {
            return Ok(false);
        } else {
            self.load_this()?;
        }
        while scope.name != owner.name {
            if let Some(outer) = scope.outer_instance() {
                if self.pool.emitting && !self.probing_types && !self.constant_receiver {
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
            if !self.constant_receiver {
                enclosing.used.set(true);
            }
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
        if probing
            && let references::ReceiverUses::Observe(receivers) = self.lambda_receivers
            && let Some(site) = site.or(self.attribution_site)
        {
            receivers.borrow_mut().push((site, owner.name.clone()));
        }
        Ok(true)
    }

    pub(super) fn load_anonymous_outer(&mut self, class: &Class, site: usize) -> Result<()> {
        if class.outer_this.early_enclosing.get().is_some() {
            self.load_enclosing_instance_at(class, Some(site))
        } else {
            self.load_this().map(|_| ())
        }
    }

    /// Loads the enclosing instance for `class`. Like javac's `makeThis`/`makeOwnerThis`, local
    /// classes require the exact lexical class and nested classes accept subtypes.
    pub(super) fn load_enclosing_instance(&mut self, class: &Class) -> Result<()> {
        self.load_enclosing_instance_at(class, None)
    }

    pub(super) fn load_enclosing_instance_at(
        &mut self,
        class: &Class,
        site: Option<usize>,
    ) -> Result<()> {
        let outer = class.outer_instance().unwrap_or_default();
        let Some(scope) = self.enclosing_instance(class)? else {
            // The enclosing class is in scope only from a static context.
            if let Some(site) = site
                && self.lexically_encloses(outer)?
            {
                self.missing_instance(class, outer, site)?;
                self.code.op(0x01, 1);
                return Ok(());
            }
            // javac's Resolve.resolveSelfContaining.
            if let Some(site) = site
                && class.local.is_none()
                && !self.probing_types
            {
                self.attribution_error(
                    site,
                    BodyError::EnclosingInstanceRequired(class.name.clone()),
                );
                self.code.op(0x01, 1);
                return Ok(());
            }
            return Err(format!("{outer} needs an enclosing instance"));
        };
        if self.try_load_lexical_this(scope, site)? {
            return Ok(());
        }
        if let Some(site) = site
            && (self.method.flags & STATIC != 0 || self.lexically_encloses(&scope.name)?)
        {
            self.missing_instance(class, outer, site)?;
            self.code.op(0x01, 1);
            return Ok(());
        }
        self.load_lexical_this(scope)
    }

    /// Reports an enclosing instance that is out of reach in a static context. javac 25 misses
    /// that of a local class until `Lower`.
    pub(super) fn missing_instance(
        &mut self,
        class: &Class,
        outer: &str,
        site: usize,
    ) -> Result<()> {
        if class.local.is_none() || self.classes.compiler_level < 24 {
            return self.non_static_variable("this", Some(site));
        }
        self.lower_error(site, BodyError::NoEnclosingInstance(outer.into()));
        Ok(())
    }

    pub(super) fn lower_error(&mut self, offset: usize, kind: BodyError) {
        if self.pool.emitting && !self.probing_types {
            let mut errors = self.classes.lower_errors.borrow_mut();
            errors.push(BodyDiagnostic { offset, kind });
        }
    }

    pub(super) fn lexically_encloses(&self, name: &str) -> Result<bool> {
        let mut scope = self.class;
        while let Some(enclosing) = &scope.enclosing {
            if enclosing == name {
                return Ok(true);
            }
            scope = self.classes.get(enclosing)?;
        }
        Ok(false)
    }

    /// javac 25's `findLocalClassOwner`: whether a static member, unlike a mere static class, lies
    /// between here and the method declaring the local class `target`.
    pub(super) fn crosses_static_member(
        &self,
        target: &Class,
        static_method: bool,
    ) -> Result<bool> {
        if self.classes.compiler_level < 24 || target.local.is_none() || target.flags & STATIC != 0
        {
            return Ok(false);
        }
        let mut class = self.class;
        let mut in_static = static_method
            && !(self.lexical_method.name == "<clinit>"
                && !self.initializing_written_static()
                && self.instance_like_fields(class)?);
        while class.within_declarer(target) {
            if in_static {
                return Ok(true);
            }
            let Some(enclosing) = &class.enclosing else {
                break;
            };
            let enclosing = self.classes.get(enclosing)?;
            in_static = class.in_static_member()
                && !(class.declaring_method().is_none()
                    && !class.hierarchy_sites.as_ref().is_some_and(|s| s.in_static_field)
                    && self.instance_like_fields(enclosing)?);
            class = enclosing;
        }
        Ok(false)
    }

    fn initializing_written_static(&self) -> bool {
        self.initializing_field
            .and_then(|field| field.offset)
            .zip(self.class.hierarchy_sites.as_ref())
            .is_some_and(|(offset, sites)| sites.static_fields.contains(&offset))
    }

    /// javac's `MemberEnter.initEnv` does not count the initializers of an interface within a
    /// method as static, unless the field has the modifier.
    fn instance_like_fields(&self, class: &Class) -> Result<bool> {
        if class.flags & INTERFACE == 0 {
            return Ok(false);
        }
        let mut class = class;
        loop {
            if class.declaring_method().is_some() {
                return Ok(true);
            }
            let Some(enclosing) = &class.enclosing else {
                return Ok(false);
            };
            class = self.classes.get(enclosing)?;
        }
    }

    /// javac 22 and earlier reject a local class of a lambda or a switch expression in an explicit
    /// constructor call: its enclosing instance is not constructed yet.
    fn local_before_super(&self, class: &Class) -> bool {
        self.before_super
            && self.classes.compiler_level <= 22
            && class.local.is_some()
            && class.flags & STATIC == 0
            && class.enclosing.as_deref() == Some(&self.class.name)
    }

    pub(super) fn uninitialized_enclosing_instance(&self, class: &Class) -> Result<bool> {
        if self.local_before_super(class) {
            return Ok(true);
        }
        if class.outer_instance().is_none()
            || (!self.before_super
                && (self.classes.compiler_level < 24 || self.class.enclosing.is_none()))
        {
            return Ok(false);
        }
        let Some((scope, _)) = self.enclosing_instance_from(class, false)? else {
            return Ok(false);
        };
        if scope.name == self.class.name {
            return Ok(self.before_super);
        }
        Ok(self.classes.compiler_level >= 24 && self.uninitialized_receiver(scope)?)
    }

    /// Lexically enclosing class that supplies the enclosing instance of `class`, like javac's
    /// `resolveSelfContaining`.
    pub(super) fn enclosing_instance(&self, class: &Class) -> Result<Option<&'a Class>> {
        Ok(self
            .enclosing_instance_from(class, self.before_super)?
            .map(|(provider, _)| provider))
    }

    /// With `skip_self`, javac searches from the enclosing class, as for the implicit enclosing
    /// instance in a superclass constructor call.
    pub(super) fn enclosing_instance_from(
        &self,
        class: &Class,
        skip_self: bool,
    ) -> Result<Option<(&'a Class, bool)>> {
        let outer = class
            .outer_instance()
            .ok_or_else(|| format!("{} has no enclosing instance", class.name))?;
        let precise = self.classes.is_lexically_local(class)?;
        let mut static_only = false;
        let mut scope = self.class;
        loop {
            if (!skip_self || scope.name != self.class.name)
                && if precise {
                    scope.name == outer
                } else {
                    self.classes.is_subtype(&scope.name, outer)?
                }
            {
                return Ok(Some((scope, static_only)));
            }
            // An anonymous class without an enclosing instance (in this()/super() arguments) can
            // reach only the constructor's enclosing instance via `val$this$N`.
            let captured = scope
                .anonymous
                .as_ref()
                .filter(|_| scope.outer_instance().is_none())
                .and_then(|a| a.binding("<outer>"))
                .and_then(|b| b.field.ty.declared_name());
            if (!skip_self
                || scope.name != self.class.name
                || class.local.is_some()
                || scope.local.is_some())
                && captured.is_none()
                && scope.outer_instance().is_none()
            {
                static_only = true;
            }
            let Some(name) = captured.or(scope.enclosing.as_deref()) else {
                return Ok(None);
            };
            scope = self.classes.get(name)?;
        }
    }

    fn search_field_cached(
        &self,
        scope: &'a Class,
        name: &str,
    ) -> Result<crate::classpath::FieldSearch<'a>> {
        let key = (
            std::ptr::from_ref(scope) as usize,
            std::ptr::from_ref(self.class) as usize,
            name.to_owned(),
        );
        if !self.lasting {
            return self.classes.search_field_from(scope, name, self.class);
        }
        if let Some(&found) = self.method_owners.borrow().fields.get(&key) {
            return Ok(found);
        }
        let found = self.classes.search_field_from(scope, name, self.class)?;
        self.method_owners.borrow_mut().fields.insert(key, found);
        Ok(found)
    }

    pub(super) fn lexical_method_owner(&self, name: &str) -> Result<Option<&'a Class>> {
        let key = (std::ptr::from_ref(self.class) as usize, name.to_owned());
        if !self.lasting {
            return self.lexical_method_owner_uncached(name);
        }
        if let Some(&owner) = self.method_owners.borrow().method_scopes.get(&key) {
            return Ok(owner);
        }
        let owner = self.lexical_method_owner_uncached(name)?;
        self.method_owners
            .borrow_mut()
            .method_scopes
            .insert(key, owner);
        Ok(owner)
    }

    fn lexical_method_owner_uncached(&self, name: &str) -> Result<Option<&'a Class>> {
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
            let interfaces = types::interfaces(scope, &parents, self.classes)?;
            if std::iter::once(scope)
                .chain(parents.iter().copied())
                .chain(interfaces)
                .chain(self.classes.find("java/lang/Object")?)
                .any(|owner| {
                    owner.methods.iter().any(|m| {
                        m.name == name && hierarchy::method_in_scope(m, owner, scope, &parents)
                    })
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

fn invalid_type_arguments(ty: &Type, invalid: &mut Vec<Type>) {
    match ty {
        Type::Member(owner, member) => {
            invalid_type_arguments(owner, invalid);
            invalid_type_arguments(member, invalid);
        }
        Type::Parameterized(_, args) => {
            invalid.extend(args.iter().filter(|t| !t.denotable()).cloned());
        }
        _ => {}
    }
}
