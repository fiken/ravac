use super::*;

impl Context<'_, '_> {
    pub(super) fn compound(&mut self, name: &str, op: char, rhs: &Expr) -> Result<Type> {
        let (slot, ty) = self
            .slot(name)
            .ok_or("compound assignment requires a local variable")?;
        if !ty.numeric()
            || self.method.final_params.contains(name)
            || self.finals.unassigned.contains(name)
        {
            return Err(format!(
                "cannot apply numeric compound assignment to {name}"
            ));
        }
        self.record_write(name)?;
        self.code.load(slot, &ty)?;
        let copy = self.declare(&format!("<compound:{}>", self.locals.len()), &ty)?;
        self.code.store(copy, &ty)?;
        let right = if let Expr::Conditional(c, y, n) = rhs {
            self.conditional_value(c, y, n, None)?
        } else {
            self.expr(rhs)?
        };
        if !right.numeric() {
            return Err("compound assignment requires numeric operands".into());
        }
        let tmp = self.scratch_slot();
        self.code.store(tmp, &right)?;
        self.code.load(copy, &ty)?;
        self.code.load(tmp, &right)?;
        self.locals.pop();
        let opcode = match op {
            '+' => 0x60,
            '-' => 0x64,
            '*' => 0x68,
            '/' => 0x6c,
            '%' => 0x70,
            _ => unreachable!(),
        };
        let promoted = self.arithmetic(&ty, &right, opcode)?;
        self.convert_numeric(&promoted, &ty);
        self.narrow_integer(&ty);
        self.code
            .op(if ty.width() == 1 { 0x59 } else { 0x5c }, ty.width());
        self.code.store(slot, &ty)?;
        Ok(ty)
    }

    pub(super) fn narrow_integer(&mut self, ty: &Type) {
        match ty {
            Type::Byte => self.code.op(0x91, 0),
            Type::Char => self.code.op(0x92, 0),
            Type::Short => self.code.op(0x93, 0),
            _ => {}
        }
    }
    pub(super) fn increment(&mut self, place: &Expr, up: bool, prefix: bool) -> Result<Type> {
        enum Store {
            Local(usize),
            Field(u16, bool),
            Array,
        }
        let (ty, target, addresses) = match place {
            Expr::Name(name) if let Some((slot, ty)) = self.slot(name) => {
                if self.method.final_params.contains(name) || self.finals.unassigned.contains(name)
                {
                    return Err(format!("cannot increment {name}"));
                }
                self.record_write(name)?;
                self.code.load(slot, &ty)?;
                (ty, Store::Local(slot), 0)
            }
            Expr::Index(base, index) => {
                let element = self.array_index(base, index)?;
                self.code.op(0x5c, 2);
                self.code.array_load(&element);
                (element, Store::Array, 2)
            }
            Expr::Name(_) | Expr::Field(..) => {
                let (receiver, name) = match place {
                    Expr::Name(n) => (None, n),
                    Expr::Field(base, n) => (Some(base.as_ref()), n),
                    _ => unreachable!(),
                };
                let (index, field, _, _) = self.field_access(receiver, name)?.writable()?;
                if field.flags & FINAL != 0 {
                    return Err(format!("cannot increment final field {name}"));
                }
                if receiver.is_none() {
                    self.check_forward_read(field)?;
                }
                let instance = field.flags & STATIC == 0;
                if instance {
                    self.code.op(0x59, 1);
                }
                self.code.indexed(
                    if instance { 0xb4 } else { 0xb2 },
                    index,
                    field.ty.width() - i32::from(instance),
                );
                (
                    field.ty.clone(),
                    Store::Field(index, instance),
                    u8::from(instance),
                )
            }
            _ => return Err("expected a variable for increment".into()),
        };
        if !ty.numeric() {
            return Err("increment requires a numeric variable".into());
        }
        let dup = (if ty.width() == 2 { 0x5c } else { 0x59 }) + addresses;
        if !prefix {
            self.code.op(dup, ty.width());
        }
        match ty {
            Type::Long => self.code.long(1, self.pool),
            Type::Float => self.code.float(1., self.pool),
            Type::Double => self.code.double(1., self.pool),
            _ => self.code.integer(1, self.pool),
        }
        self.arithmetic(&ty, &ty, if up { 0x60 } else { 0x64 })?;
        self.narrow_integer(&ty);
        if prefix {
            self.code.op(dup, ty.width());
        }
        match target {
            Store::Local(slot) => self.code.store(slot, &ty)?,
            Store::Field(index, instance) => self.code.indexed(
                if instance { 0xb5 } else { 0xb3 },
                index,
                -ty.width() - i32::from(instance),
            ),
            Store::Array => self.code.array_store(&ty),
        }
        Ok(ty)
    }
}
