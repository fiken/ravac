use super::*;

enum UpdateTarget {
    Local(usize),
    Field {
        index: u16,
        owner: Option<Type>,
        declared: Type,
    },
    Array,
}

impl UpdateTarget {
    fn address_width(&self) -> u8 {
        match self {
            Self::Field { owner: Some(_), .. } => 1,
            Self::Array => 2,
            _ => 0,
        }
    }

    fn read(&self, ctx: &mut Context<'_, '_>, ty: &Type, keep_address: bool) -> Result<()> {
        if keep_address {
            match self.address_width() {
                1 => ctx.code.op(0x59, 1),
                2 => ctx.code.op(0x5c, 2),
                _ => {}
            }
        }
        match self {
            Self::Local(slot) => ctx.code.load(*slot, ty)?,
            Self::Field {
                index,
                owner,
                declared,
            } => {
                let instance = owner.is_some();
                ctx.code.indexed(
                    if instance { 0xb4 } else { 0xb2 },
                    *index,
                    declared.width() - i32::from(instance),
                );
                let read = ty.clone().read_type();
                if read.descriptor() != declared.descriptor() {
                    ctx.checkcast(&read)?;
                }
            }
            Self::Array => ctx.code.array_load(ty),
        }
        Ok(())
    }

    fn copy_result(&self, ctx: &mut Context<'_, '_>, ty: &Type) {
        let dup = if ty.width() == 2 { 0x5c } else { 0x59 };
        ctx.code.op(dup + self.address_width(), ty.width());
    }

    fn store(&self, ctx: &mut Context<'_, '_>, ty: &Type) -> Result<()> {
        match self {
            Self::Local(slot) => ctx.code.store(*slot, ty)?,
            Self::Field { index, owner, .. } => {
                let instance = owner.is_some();
                ctx.code.indexed(
                    if instance { 0xb5 } else { 0xb3 },
                    *index,
                    -ty.width() - i32::from(instance),
                );
            }
            Self::Array => ctx.code.array_store(ty),
        }
        Ok(())
    }

    fn save_address(&self, ctx: &mut Context<'_, '_>, ty: &Type) -> Result<Vec<(usize, Type)>> {
        let address = match self {
            Self::Field {
                owner: Some(owner), ..
            } => vec![owner.clone()],
            Self::Array => vec![ty.clone().array_of(1), Type::Int],
            _ => return Ok(vec![]),
        };
        let mut saved = vec![];
        for part in address.into_iter().rev() {
            let slot = ctx.declare(&format!("<update-address:{}>", ctx.locals.len()), &part)?;
            ctx.code.store(slot, &part)?;
            saved.push((slot, part));
        }
        saved.reverse();
        for (slot, part) in &saved {
            ctx.code.load(*slot, part)?;
        }
        Ok(saved)
    }
}

impl Context<'_, '_> {
    fn update_target(&mut self, place: &Expr) -> Result<(UpdateTarget, Type)> {
        let (receiver, name) = match place {
            Expr::Name(name) => {
                if let Some((slot, ty)) = self.slot(name) {
                    if self.method.final_params.contains(name)
                        || self.finals.unassigned.contains(name)
                    {
                        return Err(format!("cannot update {name}"));
                    }
                    self.record_write(name)?;
                    return Ok((UpdateTarget::Local(slot), ty));
                }
                (None, name)
            }
            Expr::Field(receiver, name) => (Some(receiver.as_ref()), name),
            Expr::Index(base, index) => {
                return Ok((UpdateTarget::Array, self.array_index(base, index)?));
            }
            _ => return Err("expected a variable to update".into()),
        };
        let (index, field, owner, ty) = self.field_access(receiver, name)?.writable()?;
        if field.flags & FINAL != 0 {
            return Err(format!("cannot update final field {name}"));
        }
        if receiver.is_none() {
            self.check_forward_read(field)?;
        }
        Ok((
            UpdateTarget::Field {
                index,
                owner: (field.flags & STATIC == 0).then(|| Type::Object(owner.name.clone())),
                declared: field.ty.clone(),
            },
            ty,
        ))
    }

    pub(super) fn compound(&mut self, place: &Expr, op: BinaryOp, rhs: &Expr) -> Result<Type> {
        let (target, ty) = self.update_target(place)?;
        let scope = self.locals.len();
        let saved = if rhs.branches() {
            target.save_address(self, &ty)?
        } else {
            vec![]
        };
        target.read(self, &ty, saved.is_empty())?;
        let left = ty.clone().read_type();
        let result = self.binary_value(left, op, rhs)?;
        if result.numeric() && ty.numeric() {
            self.convert_numeric(&result, &ty);
            self.narrow_integer(&ty);
        } else {
            self.convert(&result, &ty)?;
        }
        if !saved.is_empty() {
            let result_slot = self.scratch_slot();
            self.code.store(result_slot, &ty)?;
            for (slot, part) in saved {
                self.code.load(slot, &part)?;
            }
            self.code.load(result_slot, &ty)?;
            self.locals.truncate(scope);
        }
        target.copy_result(self, &ty);
        target.store(self, &ty)?;
        Ok(ty.read_type())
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
        let (target, ty) = self.update_target(place)?;
        let number = conversions::unboxed(&ty).unwrap_or_else(|| ty.clone());
        if !number.numeric() {
            return Err("increment requires a numeric variable".into());
        }
        target.read(self, &ty, true)?;
        if !prefix {
            target.copy_result(self, &ty);
        }
        self.convert(&ty, &number)?;
        match number {
            Type::Long => self.code.long(1, self.pool),
            Type::Float => self.code.float(1., self.pool),
            Type::Double => self.code.double(1., self.pool),
            _ => self.code.integer(1, self.pool),
        }
        self.arithmetic(&number, &number, if up { 0x60 } else { 0x64 })?;
        self.narrow_integer(&number);
        self.convert(&number, &ty)?;
        if prefix {
            target.copy_result(self, &ty);
        }
        target.store(self, &ty)?;
        Ok(ty)
    }
}
