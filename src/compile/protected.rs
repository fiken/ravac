use super::*;

impl<'a> Context<'a, '_> {
    pub(super) fn protected_call_host(
        &self,
        method: &calls::Candidate<'a>,
    ) -> Result<Option<&'a Class>> {
        if method.flags & PROTECTED == 0
            || self.class.enclosing.is_none()
            || method.owner.name.rsplit_once('/').map(|p| p.0)
                == self.class.name.rsplit_once('/').map(|p| p.0)
            || self
                .classes
                .is_subtype(&self.class.name, &method.owner.name)?
        {
            return Ok(None);
        }
        let mut scope = self.class;
        while let Some(name) = &scope.enclosing {
            scope = self.classes.get(name)?;
            if self.classes.is_subtype(name, &method.owner.name)?
                && (method.flags & STATIC != 0
                    || self.classes.is_subtype(&method.qualifier.name, name)?)
            {
                return Ok(Some(scope));
            }
        }
        Ok(None)
    }

    pub(super) fn protected_call_index(&mut self, method: &calls::Candidate<'_>) -> u16 {
        let host = method.access_from;
        let mut bridges = host.protected_calls.borrow_mut();
        let descriptor = method.descriptor();
        let index = bridges
            .iter()
            .position(|b| b.name == method.name && b.descriptor == descriptor)
            .unwrap_or_else(|| {
                let index = bridges.len();
                let is_static = method.flags & STATIC != 0;
                let mut params = vec![];
                if !is_static {
                    params.push(("receiver".into(), Type::Object(host.name.clone())));
                }
                params.extend(
                    method
                        .declared_params()
                        .into_iter()
                        .enumerate()
                        .map(|(i, ty)| (format!("arg{i}"), ty)),
                );
                let bridge = Method {
                    name: format!("-access-{index}"),
                    flags: PRIVATE | STATIC | 0x1000,
                    params,
                    ret: method.ret.erased(),
                    binary_signature: None,
                    final_params: Default::default(),
                    body: vec![],
                    exceptions: vec![],
                    annotations: vec![],
                    parameter_annotations: vec![],
                    overrides: false,
                };
                bridges.push(ProtectedCall {
                    name: method.name.clone(),
                    descriptor,
                    is_static,
                    bridge,
                });
                index
            });
        let bridge = &bridges[index].bridge;
        self.pool
            .method(&host.name, &bridge.name, &bridge.descriptor())
    }
}

pub(super) fn emit(class: &Class, classes: &Classes<'_>, pool: &mut Pool) -> Result<()> {
    for call in class.protected_calls.take() {
        let mut ctx = Context::new(class, classes, &call.bridge, pool);
        let mut slot = 0;
        for (_, ty) in &call.bridge.params {
            ctx.code.load(slot, ty)?;
            slot += ty.width() as usize;
        }
        let index = ctx.pool.method(&class.name, &call.name, &call.descriptor);
        ctx.code.indexed(
            if call.is_static { 0xb8 } else { 0xb6 },
            index,
            call.bridge.ret.width() - slot as i32,
        );
        ctx.emit_return()?;
        let code = ctx.code;
        pool.add_synthetic(call.bridge, code);
    }
    Ok(())
}
