use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SuperState {
    Valid,
    InvalidQualifier,
    Unavailable,
    Unresolved,
}

#[derive(Clone, Copy)]
pub(super) struct SuperReceiver<'a> {
    pub host: &'a Class,
    pub owner: &'a Class,
    pub state: SuperState,
    /// Dot in `C.super`.
    pub site: Option<usize>,
}

impl SuperReceiver<'_> {
    pub(super) fn unavailable(self) -> bool {
        matches!(self.state, SuperState::Unavailable | SuperState::Unresolved)
    }

    /// Lower reaches a member through an accessor from another class, and through `C.super`
    /// always, unless `C` is a direct superinterface.
    pub(super) fn bridged(self, current: &Class) -> bool {
        self.host.name != current.name || self.site.is_some() && self.owner.flags & INTERFACE == 0
    }
}

impl<'a> Context<'a, '_> {
    /// Before nestmates, javac's `Lower.access` reaches a private method through its owner's
    /// access method, even via `C.super`.
    pub(super) fn private_access_needed(&self, method: &Method) -> bool {
        self.classes.target_level < 11 && method.flags & PRIVATE != 0
    }

    /// Whether `expr` selects a field of `T.super` in javac's environment of `expr`, which sets
    /// javac's `defaultSuperCallSite`.
    pub(super) fn selects_default_super(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Field(base, ..) => match &**base {
                Expr::Super(Some(name), _) => {
                    self.lexical_method.flags & STATIC == 0
                        && !self.before_super
                        && self.class.interfaces.contains(name)
                        && self
                            .classes
                            .get(name)
                            .is_ok_and(|owner| owner.flags & INTERFACE != 0)
                }
                base => self.selects_default_super(base),
            },
            Expr::Unary(_, operand, _) | Expr::ReferenceCast(_, operand, ..) => {
                self.selects_default_super(operand)
            }
            Expr::InstanceOf(operand, ..) => self.selects_default_super(operand),
            Expr::Binary(a, _, b, _)
            | Expr::And(a, b, _)
            | Expr::Or(a, b, _)
            | Expr::Compare(a, _, b, _)
            | Expr::Index(a, b, _) => {
                self.selects_default_super(a) || self.selects_default_super(b)
            }
            Expr::Conditional(a, b, c, _) => {
                self.selects_default_super(a)
                    || self.selects_default_super(b)
                    || self.selects_default_super(c)
            }
            _ => false,
        }
    }

    pub(super) fn super_receiver(
        &mut self,
        qualifier: Option<&str>,
        offset: usize,
        args: &[Expr],
    ) -> Result<SuperReceiver<'a>> {
        let mut host = self.class;
        let mut static_only = self.lexical_method.flags & STATIC != 0;
        let site = qualifier.map(|_| offset);
        let receiver = |host, owner, state| SuperReceiver {
            host,
            owner,
            state,
            site,
        };
        if let Some(name) = qualifier {
            let owner = self.classes.get(name)?;
            if owner.flags & INTERFACE != 0 {
                if static_only || !host.interfaces.contains(&owner.name) {
                    let kind = BodyError::NotEnclosingClass(owner.name.clone());
                    if args.is_empty() || self.diagnostics.is_none() {
                        self.attribution_error(offset, kind);
                        if !args.is_empty() {
                            self.diagnose_argument_expressions(args, false);
                        }
                    } else {
                        self.unresolved_call_receiver(BodyDiagnostic { offset, kind }, args)?;
                    }
                    return Ok(receiver(host, owner, SuperState::Unresolved));
                }
                if self.before_super {
                    self.attribution_error(offset, BodyError::BeforeConstructor("super".into()));
                    return Ok(receiver(host, owner, SuperState::Unavailable));
                }
                let mut redundant = None;
                for other in host.interfaces.iter().chain(&host.parent) {
                    if other != name && self.classes.is_subtype(other, name)? {
                        redundant = Some(other);
                        break;
                    }
                }
                if let Some(other) = redundant {
                    let name = self.classes.symbol_name(name);
                    let other = self.classes.symbol_name(other);
                    self.case_error(
                        offset,
                        BodyError::Invocation(format!(
                            "compiler.err.illegal.default.super.call: {name}, (compiler.misc.redundant.supertype: {name}, {other})"
                        )),
                    )?;
                    return Ok(receiver(host, owner, SuperState::InvalidQualifier));
                }
                return Ok(receiver(host, owner, SuperState::Valid));
            }
            while host.name != name {
                static_only |= host.flags & STATIC != 0;
                let Some(enclosing) = host.enclosing.as_deref() else {
                    self.case_error(offset, BodyError::NotEnclosingClass(name.into()))?;
                    return Ok(receiver(self.class, owner, SuperState::Unavailable));
                };
                host = self.classes.get(enclosing)?;
            }
        }
        if host.name == self.class.name && self.before_super {
            self.attribution_error(offset, BodyError::BeforeConstructor("super".into()));
            let parent = self
                .classes
                .get(host.parent.as_deref().ok_or("no superclass")?)?;
            return Ok(receiver(host, parent, SuperState::Unavailable));
        }
        if host.flags & INTERFACE != 0 {
            while host.flags & INTERFACE != 0 {
                let Some(enclosing) = host.enclosing.as_deref() else {
                    let message = self.missing_variable("super", self.class, None, None, true);
                    self.unresolved_call_receiver(
                        BodyDiagnostic {
                            offset,
                            kind: BodyError::Invocation(message),
                        },
                        args,
                    )?;
                    return Ok(receiver(self.class, self.class, SuperState::Unresolved));
                };
                host = self.classes.get(enclosing)?;
            }
            self.case_error(
                offset,
                BodyError::Invocation(
                    "compiler.err.non-static.cant.be.ref: kindname.variable, super".into(),
                ),
            )?;
            let owner = self
                .classes
                .get(host.parent.as_deref().ok_or("no superclass")?)?;
            return Ok(receiver(host, owner, SuperState::Unavailable));
        }
        // javac enters no `super` for a missing or erroneous superclass, and then finds that of an
        // enclosing class.
        if qualifier.is_none() && self.erroneous_parent(host)? {
            let (mut outer, mut outer_static) = (host, static_only);
            while let Some(enclosing) = outer.enclosing.as_deref() {
                outer_static |= outer.flags & STATIC != 0
                    || outer.local.as_ref().is_some_and(|local| !local.has_outer.get());
                outer = self.classes.get(enclosing)?;
                if !self.erroneous_parent(outer)? {
                    (host, static_only) = (outer, outer_static);
                    break;
                }
            }
        }
        let parent = host.parent.as_deref().unwrap_or(&host.name);
        if self.erroneous_parent(host)? {
            let owner = self.classes.get(parent)?;
            let kind = if qualifier.is_some() {
                BodyError::NotEnclosingClass(host.name.clone())
            } else {
                BodyError::Invocation(self.missing_variable("super", self.class, None, None, true))
            };
            if args.is_empty() || self.diagnostics.is_none() {
                self.attribution_error(offset, kind);
                if !args.is_empty() {
                    self.diagnose_argument_expressions(args, false);
                }
            } else {
                self.unresolved_call_receiver(BodyDiagnostic { offset, kind }, args)?;
            }
            return Ok(receiver(host, owner, SuperState::Unresolved));
        }
        let owner = self.classes.get(parent)?;
        if static_only {
            if args.is_empty() || self.diagnostics.is_none() || self.probing_types {
                self.non_static_variable("super", Some(offset))?;
            } else {
                let kind = BodyError::NonStaticVariable("super".into());
                self.unresolved_call_receiver(BodyDiagnostic { offset, kind }, args)?;
            }
            return Ok(receiver(host, owner, SuperState::Unavailable));
        }
        Ok(receiver(host, owner, SuperState::Valid))
    }

    fn erroneous_parent(&self, class: &Class) -> Result<bool> {
        let Some(parent) = class.parent.as_deref() else { return Ok(true) };
        Ok(class.hierarchy_sites.as_ref().is_some_and(|s| s.invalid_parent)
            || class.anonymous.is_none()
                && self.classes.recover_missing
                && self.classes.find(parent)?.is_none())
    }

    pub(super) fn load_super_receiver(&mut self, target: SuperReceiver<'a>) -> Result<Type> {
        if target.unavailable() {
            self.code.op(0x01, 1);
        } else {
            self.load_lexical_this(target.host)?;
        }
        self.super_receiver_type(target)
    }

    pub(super) fn super_receiver_type(&self, target: SuperReceiver<'a>) -> Result<Type> {
        let actual = types::instance_type(self.classes, target.host)?;
        types::as_super(self.classes, &actual, &target.owner.name)?
            .or_else(|| {
                target
                    .unavailable()
                    .then(|| Type::Object(target.owner.name.clone().into()))
            })
            .ok_or_else(|| {
                format!(
                    "{} has no supertype {}",
                    target.host.name, target.owner.name
                )
            })
    }

    pub(super) fn super_field(
        &mut self,
        target: SuperReceiver<'a>,
        name: &str,
        offset: Option<usize>,
        usage: FieldUse,
    ) -> Result<Member<'a>> {
        if target.state == SuperState::Unresolved {
            return Ok(Member::Missing);
        }
        if target.owner.flags & INTERFACE != 0 {
            if !target.unavailable() {
                let site = target
                    .site
                    .ok_or("a superinterface qualifier requires a method")?;
                self.case_error(
                    site,
                    BodyError::NotEnclosingClass(target.owner.name.clone()),
                )?;
                self.super_leak |= target.state == SuperState::Valid;
            }
            return Ok(Member::Missing);
        }
        let (actual, receiver) = self.nested_code(|s| s.load_super_receiver(target));
        let actual = actual?;
        let search = self
            .classes
            .search_super_field(target.owner, name, target.host)?;
        // javac's Gen loads no `super` for a static field.
        let unloaded = target.site.is_none()
            && matches!(search, FieldSearch::Found(_, field) if field.flags & STATIC != 0);
        if !unloaded {
            self.code.append_expression(receiver)?;
        }
        if let FieldSearch::Inaccessible(declaring, field) = search {
            self.code.op(0x57, -1);
            return self.inaccessible_field(declaring, field, offset, usage, Some(&actual));
        }
        let Some((owner, field)) = self.unique_field(search, name, offset)? else {
            self.report_missing_field(
                name,
                target.owner,
                Some(&Expr::Super(None, target.site.unwrap_or_default())),
                Some(&actual),
                offset.ok_or_else(|| format!("unknown field '{}.{name}'", target.owner.name))?,
                usage,
            )?;
            self.code.op(0x57, -1);
            return Ok(Member::Missing);
        };
        self.classes
            .check_access(target.host, owner, field.flags, name)?;
        if field.flags & STATIC != 0 {
            self.warn_static_by_expression(owner, "variable", offset);
        }
        if self.pool.emitting {
            if let Some(scope) = self.serial_access {
                scope.field(self.classes, owner, field, offset);
            }
            crate::lint::api::field(self.classes, self.class, owner, field, offset);
        }
        self.check_enum_reference(owner, field, offset)?;
        let private_host = if field.flags & PRIVATE != 0 {
            self.protected_host(owner, field.flags, target.owner)?
        } else {
            None
        };
        let reference = if let Some(host) = private_host {
            FieldRef::Bridged(host, &owner.name, false, offset)
        } else if !target.bridged(self.class) {
            FieldRef::Direct(
                self.pool
                    .field(&target.owner.name, name, &field.ty.descriptor()),
            )
        } else if field.flags & STATIC != 0 {
            // Gen skips binaryQualifier for a static field in a super access method.
            FieldRef::Bridged(target.host, &owner.name, true, offset)
        } else {
            FieldRef::Bridged(target.host, &target.owner.name, true, offset)
        };
        if field.flags & STATIC != 0 && !unloaded {
            self.code.op(0x57, -1);
        }
        let site = if target.host.name != self.class.name
            && field.flags & STATIC == 0
            && matches!(actual, Type::Object(_))
        {
            let enclosing = types::instance_type(self.classes, self.class)?;
            types::as_super(self.classes, &enclosing, &target.owner.name)?.unwrap_or(actual)
        } else {
            actual
        };
        let ty = self.accessed_field_type(owner, &site, field, usage, offset)?;
        Ok(Member::Field(reference, field, target.host, ty, None))
    }

    pub(super) fn lookup_super_methods(
        &self,
        target: SuperReceiver<'a>,
        receiver: Option<&Type>,
        name: &str,
        arity: usize,
    ) -> Result<Vec<calls::Candidate<'a>>> {
        self.lookup_class_methods_from(Some(target.host), target.owner, receiver, name, Some(arity))
    }

    pub(super) fn check_super_method(
        &self,
        target: SuperReceiver<'a>,
        method: &calls::Candidate<'_>,
        arity: usize,
    ) -> Result<Option<String>> {
        let name = &method.name;
        if target.state != SuperState::Valid {
            return Ok(None);
        }
        if method.flags & ABSTRACT != 0 {
            if self.diagnostics.is_none() {
                return Err(format!("cannot call abstract superclass method {name}"));
            }
            return Ok(Some(format!(
                "compiler.err.abstract.cant.be.accessed.directly: kindname.method, {}, {}",
                crate::diagnostics::method_symbol(self.classes, method, name),
                self.classes.symbol_name(&method.owner.name),
            )));
        }
        if target.owner.flags & INTERFACE == 0 || method.owner.name == "java/lang/Object" {
            return Ok(None);
        }
        if method.flags & STATIC != 0 {
            // Attr reports `illegal.static.intf.meth.call` for it and goes on.
            if self.diagnostics.is_some() {
                return Ok(None);
            }
            return Err(format!("{name}: static interface method called via super"));
        }
        let this = types::instance_type(self.classes, target.host)?;
        for parent in target.host.interfaces.iter().chain(&target.host.parent) {
            if parent == &target.owner.name {
                continue;
            }
            for other in
                self.lookup_candidates(self.classes.get(parent)?, Some(&this), name, Some(arity))?
            {
                if other.owner.name != method.owner.name
                    && other.flags & (STATIC | PRIVATE) == 0
                    && other.params == method.params
                    && self
                        .classes
                        .is_subtype(&other.owner.name, &method.owner.name)?
                {
                    return Ok(Some(format!(
                        "compiler.err.illegal.default.super.call: {}, (compiler.misc.overridden.default: {}, {})",
                        self.classes.symbol_name(&target.owner.name),
                        crate::diagnostics::method_symbol(self.classes, method, name),
                        self.classes.symbol_name(parent),
                    )));
                }
            }
        }
        Ok(None)
    }

    pub(super) fn super_call_index(
        &mut self,
        target: SuperReceiver<'a>,
        method: &calls::Candidate<'_>,
        site: Option<usize>,
    ) -> u16 {
        // Gen skips binaryQualifier for a static method in a super access method.
        let owner = if method.flags & STATIC != 0 {
            &method.owner.name
        } else {
            &method.binary_owner().name
        };
        self.protected_index(
            target.host,
            (owner, &method.name),
            method.descriptor(),
            if method.flags & STATIC != 0 {
                0xb8
            } else {
                0xb7
            },
            method.declared_params(),
            method.ret.erased(),
            // javac clones the superclass's symbol at each access.
            (true, site),
            method.exceptions.clone(),
        )
    }
}
