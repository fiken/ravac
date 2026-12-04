use super::*;

impl<'a> Context<'a, '_> {
    pub(super) fn protected_host(
        &self,
        owner: &'a Class,
        flags: u16,
        qualifier: &Class,
    ) -> Result<Option<&'a Class>> {
        if self.classes.target_level < 11
            && flags & PRIVATE != 0
            && self.class.name != owner.name
            && self.classes.member_accessible(self.class, owner, flags)?
        {
            return Ok(Some(owner));
        }
        if flags & PROTECTED == 0
            || self.class.enclosing.is_none()
            || owner.name.rsplit_once('/').map(|p| p.0)
                == self.class.name.rsplit_once('/').map(|p| p.0)
        {
            return Ok(None);
        }
        Ok(self
            .classes
            .protected_scope(self.class, owner, flags, qualifier)?
            .filter(|scope| scope.name != self.class.name))
    }

    pub(super) fn field_reference(
        &mut self,
        owner: &'a Class,
        qualifier: &'a Class,
        field: &Field,
        offset: Option<usize>,
    ) -> Result<(FieldRef<'a>, &'a Class)> {
        if self.pool.emitting {
            if let Some(scope) = self.serial_access {
                scope.field(self.classes, owner, field, offset);
            }
            crate::lint::deprecation::field(self.classes, self.class, owner, field, offset);
        }
        self.check_enum_reference(owner, field, offset)?;
        if let Some(host) = self.protected_host(owner, field.flags, qualifier)? {
            let target = if field.flags & (STATIC | PRIVATE) == STATIC {
                qualifier
            } else {
                host
            };
            return Ok((FieldRef::Bridged(host, &target.name), host));
        }
        self.access(owner, field.flags, &field.name)?;
        if field.flags & (PROTECTED | STATIC) == PROTECTED
            && owner.name.rsplit_once('/').map(|p| p.0)
                != self.class.name.rsplit_once('/').map(|p| p.0)
            && !self.classes.is_subtype(&qualifier.name, &self.class.name)?
        {
            return Err(format!(
                "'{}.{}' is inaccessible through {}",
                owner.name, field.name, qualifier.name
            ));
        }
        Ok((
            FieldRef::Direct(
                self.pool
                    .field(&qualifier.name, &field.name, &field.ty.descriptor()),
            ),
            qualifier,
        ))
    }

    pub(super) fn emit_field(&mut self, reference: FieldRef<'_>, field: &Field, write: bool) {
        let instance = field.flags & STATIC == 0;
        let opcode = match (instance, write) {
            (false, false) => 0xb2,
            (false, true) => 0xb3,
            (true, false) => 0xb4,
            (true, true) => 0xb5,
        };
        let (opcode, index) = match reference {
            FieldRef::Direct(index) => (opcode, index),
            FieldRef::Bridged(host, target) => {
                let (params, ret) = if write {
                    (vec![field.ty.erased()], Type::Void)
                } else {
                    (vec![], field.ty.erased())
                };
                (
                    0xb8,
                    self.protected_index(
                        host,
                        (target, &field.name),
                        field.ty.descriptor(),
                        opcode,
                        params,
                        ret,
                    ),
                )
            }
        };
        let change = if write {
            -field.ty.width()
        } else {
            field.ty.width()
        };
        self.code
            .indexed(opcode, index, change - i32::from(instance));
    }

    pub(super) fn protected_call_index(&mut self, method: &calls::Candidate<'_>) -> u16 {
        let is_static = method.flags & STATIC != 0;
        self.protected_index(
            method.access_from,
            (&method.access_from.name, &method.name),
            method.descriptor(),
            if is_static {
                0xb8
            } else if method.flags & PRIVATE != 0 {
                0xb7
            } else {
                0xb6
            },
            method.declared_params(),
            method.ret.erased(),
        )
    }

    pub(super) fn protected_index(
        &mut self,
        host: &Class,
        (owner, name): (&str, &str),
        descriptor: String,
        opcode: u8,
        args: Vec<Type>,
        ret: Type,
    ) -> u16 {
        let mut bridges = host.protected_calls.borrow_mut();
        let index = bridges
            .iter()
            .position(|b| {
                b.owner == owner
                    && b.name == name
                    && b.descriptor == descriptor
                    && b.opcode == opcode
            })
            .unwrap_or_else(|| {
                let index = bridges.len();
                let mut params = vec![];
                if matches!(opcode, 0xb4..=0xb7) {
                    params.push(("receiver".into(), Type::Object(host.name.clone())));
                }
                params.extend(
                    args.into_iter()
                        .enumerate()
                        .map(|(i, ty)| (format!("arg{i}"), ty)),
                );
                let bridge = Method {
                    deprecated: false,
                    binary_metadata: None,
                    source_span: None,
                    name: format!("-access-{index}"),
                    flags: STATIC
                        | 0x1000
                        | if self.classes.target_level >= 11 {
                            PRIVATE
                        } else if host.flags & INTERFACE != 0 {
                            PUBLIC
                        } else {
                            0
                        },
                    params,
                    ret,
                    binary_signature: None,
                    final_params: Default::default(),
                    body: vec![],
                    exceptions: vec![],
                    annotations: vec![],
                    parameter_annotations: vec![],
                    override_site: None,
                };
                bridges.push(ProtectedCall {
                    used: true,
                    owner: owner.into(),
                    name: name.into(),
                    descriptor,
                    opcode,
                    bridge,
                });
                index
            });
        let bridge = &bridges[index].bridge;
        if host.flags & INTERFACE != 0 {
            self.pool
                .interface_method(&host.name, &bridge.name, &bridge.descriptor())
        } else {
            self.pool
                .method(&host.name, &bridge.name, &bridge.descriptor())
        }
    }
}

pub(super) fn constructor_bridge(
    caller: &Class,
    owner: &Class,
    target: &Method,
    classes: &Classes<'_>,
) -> Result<Option<(String, usize)>> {
    if classes.target_level >= 11 || target.flags & PRIVATE == 0 || caller.name == owner.name {
        return Ok(None);
    }
    let descriptor = owner.binary_descriptor(target);
    let mut bridges = owner.protected_calls.borrow_mut();
    if let Some(index) = bridges
        .iter()
        .position(|b| b.name == "<init>" && b.descriptor == descriptor)
    {
        return Ok(Some((
            owner.binary_descriptor(&bridges[index].bridge),
            index,
        )));
    }
    let mut params: Vec<_> = target
        .params
        .iter()
        .map(|(n, t)| (n.clone(), t.erased()))
        .collect();
    let mut marker = Type::Object(crate::classfile::synthetic::constructor_tag(
        owner, classes,
    )?);
    while owner.methods.iter().any(|m| {
        m.name == "<init>"
            && m.params.len() == params.len() + 1
            && m.params[..params.len()]
                .iter()
                .zip(&params)
                .all(|((_, a), (_, b))| a.erased() == *b)
            && m.params.last().unwrap().1.erased() == marker
    }) {
        marker = Type::Array(Box::new(marker));
    }
    params.extend(
        owner
            .local_captures()
            .map(|c| (c.field.name.clone(), c.field.ty.erased())),
    );
    params.push(("<access>".into(), marker));
    let outer = usize::from(owner.outer_instance().is_some());
    for (i, (name, _)) in params.iter_mut().enumerate() {
        *name = format!("x{}", i + outer);
    }
    let bridge = Method {
        name: "<init>".into(),
        params,
        ret: Type::Void,
        flags: 0x1000,
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        binary_signature: None,
        final_params: Default::default(),
        body: vec![],
        exceptions: target.exceptions.clone(),
        annotations: vec![],
        parameter_annotations: vec![],
        override_site: None,
    };
    let result = (owner.binary_descriptor(&bridge), bridges.len());
    bridges.push(ProtectedCall {
        used: false,
        owner: owner.name.clone(),
        name: bridge.name.clone(),
        descriptor,
        opcode: 0xb7,
        bridge,
    });
    Ok(Some(result))
}

pub(super) fn emit(class: &Class, classes: &Classes<'_>, pool: &mut Pool) -> Result<()> {
    for call in class.protected_calls.take().into_iter().filter(|b| b.used) {
        let mut ctx = Context::new(class, classes, &call.bridge, pool);
        let mut slot = 0;
        let mut params = call.bridge.params.as_slice();
        if call.name == "<init>" {
            ctx.source_line(class.hierarchy_sites.as_ref().map(|s| s.declaration));
            ctx.code.local(0x19, slot, 1)?;
            slot += 1;
            if class.outer_instance().is_some() {
                ctx.code.local(0x19, slot, 1)?;
                slot += 1;
            }
            ctx.code.max_locals = slot + call.bridge.parameter_slots() as usize;
            params = &params[..params.len() - 1];
        }
        for (_, ty) in params {
            ctx.code.load(slot, ty)?;
            slot += ty.width() as usize;
        }
        let index = if matches!(call.opcode, 0xb2..=0xb5) {
            ctx.pool.field(&call.owner, &call.name, &call.descriptor)
        } else if classes.get(&call.owner)?.flags & INTERFACE != 0 {
            ctx.pool
                .interface_method(&call.owner, &call.name, &call.descriptor)
        } else {
            ctx.pool.method(&call.owner, &call.name, &call.descriptor)
        };
        ctx.code
            .indexed(call.opcode, index, call.bridge.ret.width() - slot as i32);
        ctx.emit_return()?;
        let code = ctx.code;
        pool.add_access_method(call.bridge, code);
    }
    Ok(())
}
