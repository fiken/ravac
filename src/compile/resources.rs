use super::*;

pub(super) struct ActiveResource {
    pub(super) name: String,
    value: Option<usize>,
    returns: Vec<usize>,
}

impl Context<'_, '_> {
    pub(super) fn emit_return(&mut self) -> Result<()> {
        let ty = &self.method.ret;
        if let Some(resource) = self.resources.last_mut() {
            if let Some(slot) = resource.value {
                self.code.store(slot, ty)?;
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

    fn close_resource(&mut self, slot: usize, name: &str) -> Result<()> {
        self.code.local(0x19, slot, 1)?;
        let skip = self.code.jump(0xc6, -1);
        self.call(Some(&Expr::Name(name.into())), "close", &[])?;
        self.land(skip)
    }

    pub(super) fn resource(
        &mut self,
        ty: &Type,
        name: &str,
        init: &Expr,
        body: &[Stmt],
    ) -> Result<bool> {
        let scope = self.locals.len();
        expect(
            self.classes,
            ty,
            &Type::Object("java/lang/AutoCloseable".into()),
        )?;
        let slot = self.declare(name, ty)?;
        self.initializing = Some(name.into());
        self.checked_expr(init, ty)?;
        self.initializing = None;
        self.code.store(slot, ty)?;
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
        self.resources.push(ActiveResource {
            name: name.into(),
            value,
            returns: vec![],
        });
        let start = self.code.position();
        let normal = self.block(body)?;
        let resource = self.resources.pop().unwrap();
        if self.code.position() == start {
            self.code.op(0x00, 0);
        }
        let end = self.code.position();
        let normal_exit = if normal {
            self.close_resource(slot, name)?;
            Some(self.code.jump(0xa7, 0))
        } else {
            None
        };

        if !resource.returns.is_empty() {
            self.land_all(resource.returns)?;
            self.close_resource(slot, name)?;
            if let Some(v) = value {
                self.code.load(v, ret)?;
            }
            self.emit_return()?;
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
        self.close_resource(slot, name)?;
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
        self.locals.truncate(scope);
        if let Some(exit) = normal_exit {
            self.land(exit)?;
        }
        Ok(normal)
    }
}
