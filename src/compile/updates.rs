use super::*;

enum UpdateTarget<'a> {
    Local(usize),
    Field {
        index: FieldRef<'a>,
        owner: Option<Type>,
        field: &'a Field,
    },
    Array,
}

impl UpdateTarget<'_> {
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
            Self::Field { index, field, .. } => {
                ctx.emit_field(*index, field, false);
                let read = ty.clone().read_type();
                if read.descriptor() != field.ty.descriptor() {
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
            Self::Field { index, field, .. } => ctx.emit_field(*index, field, true),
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

impl<'a> Context<'a, '_> {
    fn update_target(&mut self, place: &Expr) -> Result<(UpdateTarget<'a>, Type)> {
        let (receiver, name) = match place {
            Expr::Name(name, _) => {
                if let Some((slot, ty)) = self.slot(name) {
                    self.guard_reference(name, place.member_offset())?;
                    if self.finals.unassigned.remove(name) {
                        self.assignment_error(
                            AssignmentError::Uninitialized,
                            name,
                            place.member_offset(),
                        )?;
                    } else {
                        self.check_local_write(name, place.member_offset())?;
                    }
                    return Ok((UpdateTarget::Local(slot), ty));
                }
                (None, name)
            }
            Expr::Field(receiver, name, _) => (Some(receiver.as_ref()), name),
            Expr::Index(base, index) => {
                return Ok((UpdateTarget::Array, self.array_index(base, index)?));
            }
            _ => return Err("expected a variable to update".into()),
        };
        self.guard_assignment(place)?;
        let member = self.field_access(receiver, name, place.member_offset(), true)?;
        let capture = member.capture();
        if let Some(c) = capture {
            self.capture_access(c, place.member_offset(), true, true);
        }
        let (index, field, owner, ty) = member.writable()?;
        let offset = place.member_offset();
        if self.check_initializer_read(field, offset, receiver.is_some())?
            && capture.is_none()
            && field.flags & FINAL != 0
        {
            if self.initializes_final(field)
                && matches!(receiver, None | Some(Expr::This))
                && self.class.fields.iter().any(|f| std::ptr::eq(f, field))
                && self.class.field_initializer(field).is_none()
            {
                if !self.finals.definite.contains(name) {
                    self.assignment_error(AssignmentError::Uninitialized, name, offset)?;
                }
                if self.finals.possible.contains(name) {
                    self.assignment_error(AssignmentError::AlreadyAssigned, name, offset)?;
                }
                self.finals.record(name);
            } else {
                let kind = if field.flags & STATIC != 0 {
                    AssignmentError::FinalStatic
                } else {
                    AssignmentError::FinalLocal
                };
                self.assignment_error(kind, name, offset)?;
            }
        }
        Ok((
            UpdateTarget::Field {
                index,
                owner: (field.flags & STATIC == 0).then(|| Type::Object(owner.name.clone())),
                field,
            },
            ty,
        ))
    }

    pub(super) fn compound(
        &mut self,
        place: &Expr,
        op: BinaryOp,
        rhs: &Expr,
        offset: usize,
    ) -> Result<Type> {
        let (target, ty) = self.update_target(place)?;
        let scope = self.locals.len();
        let saved = if rhs.branches() {
            target.save_address(self, &ty)?
        } else {
            vec![]
        };
        target.read(self, &ty, saved.is_empty())?;
        let left = ty.clone().read_type();
        let result = self.binary_value(left, op, rhs, offset)?;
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
            self.truncate_locals(scope);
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
        self.convert(&number, &ty.erased())?;
        if prefix {
            target.copy_result(self, &ty);
        }
        target.store(self, &ty)?;
        Ok(ty)
    }
}
