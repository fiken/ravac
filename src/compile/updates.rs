use super::*;
use crate::constant::Constant;

enum UpdateTarget<'a> {
    ClassLiteral,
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
            Self::ClassLiteral => {}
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
            Self::ClassLiteral => ctx.code.op(0x57, -1),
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
    fn update_target(&mut self, place: &Expr) -> Result<Option<(UpdateTarget<'a>, Type)>> {
        let (receiver, name) = match place {
            Expr::Erroneous(_) => return Ok(None),
            Expr::ClassLiteral(_, Some(offset)) => {
                return Ok(Some((
                    UpdateTarget::ClassLiteral,
                    self.class_literal_target(place, *offset)?,
                )));
            }
            Expr::Name(name, _) => {
                if let Some((slot, ty)) = self.slot(name) {
                    if self.erroneous_local(name) {
                        return Ok(None);
                    }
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
                    return Ok(Some((UpdateTarget::Local(slot), ty)));
                }
                (None, name)
            }
            Expr::Field(receiver, name, _) => (Some(receiver.as_ref()), name),
            Expr::Index(base, index, _) => {
                return Ok(self
                    .array_index(base, index)?
                    .map(|ty| (UpdateTarget::Array, ty)));
            }
            _ => return Err("expected a variable to update".into()),
        };
        self.guard_assignment(place)?;
        let member = self.field_access(receiver, name, place.member_offset(), FieldUse::Write)?;
        if matches!(member, Member::Missing) {
            return Ok(None);
        }
        let capture = member.capture();
        if let Some(c) = capture {
            self.capture_access(c, place.member_offset(), true, true);
            if c.erroneous {
                self.code.op(0x57, -1);
                return Ok(None);
            }
        }
        let (index, field, owner, ty) = member.writable()?;
        let offset = place.member_offset();
        if self.check_initializer_read(field, offset, receiver.is_some())?
            && capture.is_none()
            && field.flags & FINAL != 0
        {
            if self.initializes_final(field)
                && matches!(receiver, None | Some(Expr::This(_)))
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
        Ok(Some((
            UpdateTarget::Field {
                index,
                owner: (field.flags & STATIC == 0).then(|| Type::Object(owner.name.clone())),
                field,
            },
            ty,
        )))
    }

    /// Javacs `LocalItem.incr`: lokale heltall oppdatert med en konstant blir `iinc` når typen
    /// er `int` og verdien får plass, ellers `iadd`/`isub` med absoluttverdien. `load` laster
    /// verdien før (`Some(false)`) eller etter (`Some(true)`) oppdateringen.
    fn local_increment(
        &mut self,
        target: &UpdateTarget<'_>,
        ty: &Type,
        delta: i32,
        load: Option<bool>,
    ) -> Result<bool> {
        let UpdateTarget::Local(slot) = *target else {
            return Ok(false);
        };
        if !ty.int_subrange() {
            return Ok(false);
        }
        if load == Some(false) {
            self.code.load(slot, ty)?;
        }
        match i16::try_from(delta) {
            Ok(delta) if *ty == Type::Int => self.code.iinc(slot, delta)?,
            _ => {
                self.code.load(slot, ty)?;
                self.code.integer(delta.unsigned_abs() as i32, self.pool);
                self.code.op(if delta >= 0 { 0x60 } else { 0x64 }, -1);
                self.narrow_integer(ty);
                self.code.store(slot, ty)?;
            }
        }
        if load == Some(true) {
            self.code.load(slot, ty)?;
        }
        Ok(true)
    }

    /// Konstant `int`-verdi for `+=`/`-=` på en lokal, som javac gjør om til `incr`.
    fn increment_constant(&mut self, op: BinaryOp, rhs: &Expr) -> Result<Option<i32>> {
        if !matches!(op, BinaryOp::Add | BinaryOp::Sub) {
            return Ok(None);
        }
        let value = match self.constant(rhs)? {
            Some(Constant::Byte(v)) => i32::from(v),
            Some(Constant::Short(v)) => i32::from(v),
            Some(Constant::Char(v)) => i32::from(v),
            Some(Constant::Int(v)) => v,
            _ => return Ok(None),
        };
        if !matches!(rhs, Expr::Int(_) | Expr::Char(_)) {
            // Kompilerer uttrykket for kontrollene og advarslene, men forkaster koden.
            let outer = std::mem::take(&mut self.code);
            let checked = self.expr(rhs);
            self.code = outer;
            checked?;
        }
        Ok(Some(if op == BinaryOp::Add {
            value
        } else {
            value.wrapping_neg()
        }))
    }

    /// javacs `checkLossOfPrecision` for sammensatt tilordning (`-Xlint:lossy-conversions`).
    fn warn_lossy_compound(&self, target: &Type, rhs: &Expr, offset: usize) -> Result<()> {
        if !self.classes.lint_lossy_conversions || !self.pool.emitting || !target.numeric() {
            return Ok(());
        }
        let Ok(found) = self.type_probe(&mut Pool::default()).expr(rhs) else {
            return Ok(());
        };
        if !found.numeric()
            || self.convertible(&found, target, false)?
            || (matches!(found, Type::Byte | Type::Short | Type::Char | Type::Int)
                && self.int_constant_fits(rhs, target)?)
        {
            return Ok(());
        }
        self.classes
            .warnings
            .borrow_mut()
            .push(crate::lint::Warning {
                offset,
                kind: crate::lint::WarningKind::LossyConversion(found, target.clone()),
            });
        Ok(())
    }

    /// `discard` betyr at resultatet ikke brukes; da returneres `Type::Void`.
    pub(super) fn compound(
        &mut self,
        place: &Expr,
        op: BinaryOp,
        rhs: &Expr,
        site: OperatorSite,
        discard: bool,
    ) -> Result<Type> {
        let Some((target, ty)) = self.update_target(place)? else {
            let result = self.expr(rhs)?;
            if discard {
                self.discard(&result);
                return Ok(Type::Void);
            }
            self.failed_value_site = Some(site.operator);
            return Ok(result);
        };
        self.warn_lossy_compound(&ty, rhs, site.right)?;
        if matches!(target, UpdateTarget::Local(_))
            && ty.int_subrange()
            && let Some(delta) = self.increment_constant(op, rhs)?
            && self.local_increment(&target, &ty, delta, (!discard).then_some(true))?
        {
            return Ok(if discard { Type::Void } else { ty });
        }
        let scope = self.locals.len();
        let saved = if rhs.branches() {
            target.save_address(self, &ty)?
        } else {
            vec![]
        };
        target.read(self, &ty, saved.is_empty())?;
        let left = ty.clone().read_type();
        let result = self.binary_value(left, op, rhs, site, true)?;
        if result.numeric() && ty.numeric() {
            self.convert_numeric(&result, &ty);
            self.narrow_integer(&ty);
        } else {
            self.convert_at(&result, &ty, Some(site.right), None)?;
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
        if discard {
            target.store(self, &ty)?;
            return Ok(Type::Void);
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

    pub(super) fn increment(
        &mut self,
        place: &Expr,
        up: bool,
        prefix: bool,
        operator: usize,
        discard: bool,
    ) -> Result<Type> {
        let Some((target, ty)) = self.update_target(place)? else {
            if discard {
                return Ok(Type::Void);
            }
            self.failed_value_site = Some(operator);
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        };
        let number = conversions::unboxed(&ty).unwrap_or_else(|| ty.clone());
        if !number.numeric() {
            let op = if up { "++" } else { "--" };
            self.report_body_error(operator, BodyError::Operator(op, vec![ty.clone()]))?;
            target.read(self, &ty, true)?;
            target.store(self, &ty)?;
            if discard {
                return Ok(Type::Void);
            }
            self.code.default_value(&ty);
            return Ok(ty);
        }
        if self.local_increment(
            &target,
            &ty,
            if up { 1 } else { -1 },
            (!discard).then_some(prefix),
        )? {
            return Ok(if discard { Type::Void } else { ty });
        }
        target.read(self, &ty, true)?;
        if !prefix && !discard {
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
        if prefix && !discard {
            target.copy_result(self, &ty);
        }
        target.store(self, &ty)?;
        Ok(if discard { Type::Void } else { ty })
    }
}
