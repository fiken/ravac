use super::*;
use crate::constant::Constant;

/// A part of an address that javac's `Lower.abstractLval` evaluates once: kept as code to
/// evaluate again, or stored in a temporary.
#[derive(Clone)]
pub(super) enum LvalPart {
    Pure(Vec<u8>),
    Temp(usize, Type),
}

impl LvalPart {
    pub(super) fn load(&self, ctx: &mut Context<'_, '_>) -> Result<()> {
        match self {
            Self::Pure(bytes) => ctx.code.emit_pure(bytes),
            Self::Temp(slot, ty) => ctx.code.load(*slot, ty)?,
        }
        Ok(())
    }
}

enum UpdateTarget<'a> {
    ClassLiteral,
    Local(usize),
    Field {
        index: FieldRef<'a>,
        owner: Option<Type>,
        field: &'a Field,
        parts: Option<Vec<LvalPart>>,
        site: Option<usize>,
    },
    Array(Option<Vec<LvalPart>>),
}

impl UpdateTarget<'_> {
    fn parts(&self) -> Option<&[LvalPart]> {
        match self {
            Self::Field { parts, .. } | Self::Array(parts) => parts.as_deref(),
            _ => None,
        }
    }

    /// Whether javac's `Lower` wraps the update in a `LetExpr`, whose value Gen loads even when
    /// discarded.
    fn let_expr(&self) -> bool {
        self.parts()
            .is_some_and(|parts| parts.iter().any(|p| matches!(p, LvalPart::Temp(..))))
    }

    fn address_width(&self) -> u8 {
        match self {
            Self::Field { owner: Some(_), .. } => 1,
            Self::Array(_) => 2,
            _ => 0,
        }
    }

    fn read(&self, ctx: &mut Context<'_, '_>, ty: &Type, keep_address: bool) -> Result<()> {
        self.read_cast(ctx, ty, keep_address, true)
    }

    /// Creates the access method that stores the field before the one that reads it, as
    /// javac's `Lower.visitAssign` translates the left side of its rewrite first.
    fn reserve_store(&self, ctx: &mut Context<'_, '_>) {
        if let Self::Field {
            index: index @ FieldRef::Bridged(..),
            field,
            ..
        } = self
        {
            ctx.reserve_access(|ctx| {
                ctx.field_access_index(*index, field, true);
            });
        }
    }

    /// The target read through a new access method, as javac gives each translated use of a
    /// symbol through another class its own.
    fn reread(&self) -> Option<Self> {
        match self {
            Self::Field {
                index: FieldRef::Bridged(host, owner, qualified_super, Some(site)),
                owner: address,
                field,
                parts,
                site: place,
            } => Some(Self::Field {
                index: FieldRef::Bridged(host, owner, *qualified_super, Some(!site)),
                owner: address.clone(),
                field,
                parts: parts.clone(),
                site: *place,
            }),
            _ => None,
        }
    }

    fn read_cast(
        &self,
        ctx: &mut Context<'_, '_>,
        ty: &Type,
        keep_address: bool,
        cast: bool,
    ) -> Result<()> {
        if keep_address {
            match (self.parts(), self.address_width()) {
                (Some(parts), _) => {
                    for part in parts {
                        part.load(ctx)?;
                    }
                }
                (_, 1) => ctx.code.op(0x59, 1),
                (_, 2) => ctx.code.op(0x5c, 2),
                _ => {}
            }
        }
        match self {
            Self::ClassLiteral => {}
            Self::Local(slot) => ctx.code.load(*slot, ty)?,
            Self::Field { index, field, site, .. } => {
                ctx.emit_field(*index, field, false, *site);
                let read = ty.clone().read_type();
                if cast && read.descriptor() != field.ty.descriptor() {
                    ctx.checkcast(&read)?;
                }
            }
            Self::Array(_) => ctx.code.array_load(ty),
        }
        Ok(())
    }

    fn copy_result(&self, ctx: &mut Context<'_, '_>, ty: &Type) {
        let dup = if ty.width() == 2 { 0x5c } else { 0x59 };
        ctx.code.op(dup + self.address_width(), ty.width());
    }

    /// Stores the value and leaves it on the stack, as an access method returns it.
    fn store_kept(&self, ctx: &mut Context<'_, '_>, ty: &Type) -> Result<()> {
        if let Self::Field {
            index: index @ FieldRef::Bridged(..),
            field,
            site,
            ..
        } = self
        {
            ctx.emit_field(*index, field, true, *site);
            return Ok(());
        }
        self.copy_result(ctx, ty);
        self.store(ctx, ty)
    }

    fn store(&self, ctx: &mut Context<'_, '_>, ty: &Type) -> Result<()> {
        match self {
            Self::ClassLiteral => ctx.code.op(0x57, -1),
            Self::Local(slot) => ctx.code.store(*slot, ty)?,
            Self::Field { index, field, site, .. } => {
                ctx.emit_field(*index, field, true, *site);
                if matches!(index, FieldRef::Bridged(..)) {
                    ctx.discard(&field.ty);
                }
            }
            Self::Array(_) => ctx.code.array_store(ty),
        }
        Ok(())
    }

    fn address(&self, ty: &Type) -> Vec<Type> {
        match self {
            Self::Field {
                owner: Some(owner), ..
            } => vec![owner.clone()],
            Self::Array(_) => vec![ty.clone().array_of(1), Type::Int],
            _ => vec![],
        }
    }

    fn save_address(&self, ctx: &mut Context<'_, '_>, ty: &Type) -> Result<Vec<(usize, Type)>> {
        let address = self.address(ty);
        if address.is_empty() {
            return Ok(vec![]);
        }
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
    /// With `abstract_boxed`, a boxed field or array element gets its address as `LvalPart`s,
    /// like javac's `Lower.abstractLval` for boxed updates, as does a field that the operand of
    /// a compound assignment updates.
    fn update_target(
        &mut self,
        place: &Expr,
        abstract_boxed: bool,
        operand: Option<&Expr>,
    ) -> Result<Option<(UpdateTarget<'a>, Type)>> {
        let start = self.code.position();
        let line = self.code.pending_line();
        let (receiver, name) = match place {
            Expr::Erroneous(..) => return Ok(None),
            Expr::ClassLiteral(_, Some(offset)) => {
                return Ok(Some((
                    UpdateTarget::ClassLiteral,
                    self.class_literal_target(place, *offset)?,
                )));
            }
            Expr::Name(name, _) => {
                if let Some((slot, ty)) = self.slot(name) {
                    let name = &*self.local_key(name);
                    if self.erroneous_local(name) {
                        return Ok(None);
                    }
                    self.guard_reference(name, place.member_offset())?;
                    // Attr rejects a write to these before flow analysis.
                    let readonly = self
                        .final_locals
                        .get(name)
                        .is_some_and(|(_, e)| !matches!(e, AssignmentError::AlreadyAssigned));
                    if !readonly && self.assume_assigned(name) {
                        self.assignment_error(
                            AssignmentError::Uninitialized,
                            name,
                            place.member_offset(),
                        )?;
                        let first = self.finals.local_writes.insert(name.to_owned());
                        if self.final_locals.contains_key(name) {
                        } else if self.lambda_inputs.contains_key(name) {
                            self.reassigned.insert(name.to_owned());
                        } else if !first {
                            self.mark_reassigned(name)?;
                        }
                    } else {
                        self.check_local_write(name, place.member_offset())?;
                    }
                    return Ok(Some((UpdateTarget::Local(slot), ty)));
                }
                (None, name)
            }
            Expr::Field(receiver, name, _) => (Some(receiver.as_ref()), name),
            Expr::Index(base, index, site) => {
                let mut parts = abstract_boxed.then(Vec::new);
                let ty = self.array_address(base, index, *site, parts.as_mut())?;
                return Ok(
                    ty.map(|(ty, _)| (UpdateTarget::Array(parts.filter(|p| !p.is_empty())), ty))
                );
            }
            _ => return Err("expected a variable to update".into()),
        };
        self.guard_assignment(place, operand)?;
        let member = self.field_access(receiver, name, place.member_offset(), FieldUse::Write)?;
        if matches!(member, Member::Missing) {
            self.inaccessible_write = None;
            return Ok(None);
        }
        // javac 23+ reads `super` and then rejects the write to a superclass field.
        if self.before_super
            && self.classes.compiler_level >= 23
            && matches!(receiver, Some(Expr::Super(None, _)))
            && let Member::Field(_, field, ..) = &member
            && field.flags & STATIC == 0
            && let Some(offset) = place.member_offset()
        {
            self.attribution_error(offset, BodyError::BeforeConstructor(name.clone()));
        }
        if matches!(member, Member::ArrayLength) {
            self.assignment_error(AssignmentError::FinalLocal, name, place.member_offset())?;
            self.code.op(0x57, -1);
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
            if self.blank_final_target(field, receiver, offset) {
                if !self.finals.definite.contains(name) {
                    self.assignment_error(AssignmentError::Uninitialized, name, offset)?;
                }
                self.check_blank_field_write(name, offset)?;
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
        let owner = (field.flags & STATIC == 0).then(|| Type::Object(owner.name.clone().into()));
        let parts = match &owner {
            Some(owner)
                if abstract_boxed
                    && (types::unboxed(&ty).is_some()
                        || operand.is_some_and(|rhs| self.updates_field(rhs, field))) =>
            {
                let part = match receiver {
                    None => self.code.cut_pure(start).map(LvalPart::Pure),
                    Some(receiver) => self.abstract_rval(receiver, start, owner)?,
                };
                match part {
                    Some(part) => {
                        if matches!(part, LvalPart::Temp(..)) {
                            let at = receiver.and_then(|r| self.tree_start(r));
                            self.code.begin_line_at(start, line, self.line_at(at));
                        }
                        self.parts_start = (self.code.position(), None);
                        part.load(self)?;
                        Some(vec![part])
                    }
                    None => None,
                }
            }
            _ => None,
        };
        Ok(Some((
            UpdateTarget::Field {
                index,
                owner,
                field,
                site: match receiver {
                    // `convert` leaves the position it builds the new access at.
                    Some(receiver) if matches!(parts.as_deref(), Some([LvalPart::Temp(..)])) => {
                        value_site(receiver)
                    }
                    _ => offset,
                },
                parts,
            },
            ty,
        )))
    }

    /// javac's `Lower.abstractRval` for the value pushed since `start`: evaluates a literal,
    /// `this` or a final local again, and stores anything else in a temporary.
    pub(super) fn abstract_rval(
        &mut self,
        expr: &Expr,
        start: usize,
        ty: &Type,
    ) -> Result<Option<LvalPart>> {
        if self.kept_rval(expr) && let Some(bytes) = self.code.cut_pure(start) {
            return Ok(Some(LvalPart::Pure(bytes)));
        }
        if self.code.empty_stack() {
            return Ok(None);
        }
        let slot = self.declare(&format!("<let:{}>", self.locals.len()), ty)?;
        self.code.store(slot, ty)?;
        Ok(Some(LvalPart::Temp(slot, ty.clone())))
    }

    /// Whether `abstractRval` evaluates `expr` again instead of storing it.
    pub(super) fn kept_rval(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Int(_)
            | Expr::Long(_)
            | Expr::Float(_)
            | Expr::Double(_)
            | Expr::Char(_)
            | Expr::Boolean(_)
            | Expr::String(_)
            | Expr::Null
            | Expr::This(..)
            | Expr::EnclosingThis(..)
            | Expr::Super(..) => true,
            Expr::Unary(UnaryOp::Neg, value, _) => matches!(**value, Expr::Int(_) | Expr::Long(_)),
            Expr::Name(name, _) => {
                self.slot(name).is_some()
                    && (self.final_locals.contains_key(&*self.local_key(name))
                        || self.final_parameter(name))
            }
            _ => false,
        }
    }

    /// javac's `LocalItem.incr` uses `iinc` for constant updates to an `int` local when the value
    /// fits. Otherwise use `iadd`/`isub` with the absolute value. `load` reads before
    /// (`Some(false)`) or after (`Some(true)`) the update.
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

    /// Constant `int` value for `+=`/`-=` on a local that javac converts to `incr`.
    fn increment_constant(&mut self, op: BinaryOp, rhs: &Expr) -> Result<Option<i32>> {
        if !matches!(op, BinaryOp::Add | BinaryOp::Sub) {
            return Ok(None);
        }
        let value = match self.lowered_constant(rhs)? {
            Some(Constant::Byte(v)) => i32::from(v),
            Some(Constant::Short(v)) => i32::from(v),
            Some(Constant::Char(v)) => i32::from(v),
            Some(Constant::Int(v)) => v,
            _ => return Ok(None),
        };
        if !matches!(rhs, Expr::Int(_) | Expr::Char(_)) {
            // Compiles the expression for checks and warnings, then discards the code.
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

    /// The constant `Lower` leaves of `expr`, also where it keeps one arm of an int conditional.
    fn lowered_constant(&mut self, expr: &Expr) -> Result<Option<Constant>> {
        let mut arm = expr;
        while !self.binding_root(arm)
            && let Expr::Conditional(condition, yes, no, site) = arm
            && let Some(value) = self.lowered_condition(condition, Some(site.start))?
        {
            let (taken, other) = if value { (yes, no) } else { (no, yes) };
            if !self.droppable_arm(other) {
                return Ok(None);
            }
            arm = taken;
        }
        if !std::ptr::eq(arm, expr) && !self.probe_value_type(expr).is_some_and(|t| t.int_subrange()) {
            return self.constant(expr);
        }
        self.constant(arm)
    }

    /// javac's `checkLossOfPrecision` for compound assignment (`-Xlint:lossy-conversions`).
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

    /// With `discard` the result is unused, so return `Type::Void`.
    pub(super) fn compound(
        &mut self,
        place: &Expr,
        op: BinaryOp,
        rhs: &Expr,
        site: OperatorSite,
        discard: bool,
    ) -> Result<Type> {
        let scope = self.locals.len();
        let writes = self.first_writes.len();
        let result = self.compound_target(place, op, rhs, site, discard);
        self.truncate_locals(scope);
        if let Expr::Name(name, _) = place
            && self.first_writes[writes..].iter().filter(|(local, ..)| local == name).count() > 1
        {
            self.mark_reassigned(name)?;
        }
        result
    }

    fn compound_target(
        &mut self,
        place: &Expr,
        op: BinaryOp,
        rhs: &Expr,
        site: OperatorSite,
        discard: bool,
    ) -> Result<Type> {
        let start = self.code.position();
        let Some((target, ty)) = self.update_target(place, true, Some(rhs))? else {
            let result = self.expr(rhs)?;
            if discard {
                self.discard(&result);
                return Ok(Type::Void);
            }
            self.failed_value_site = Some(site.operator);
            return Ok(result);
        };
        self.warn_lossy_compound(&ty, rhs, site.right)?;
        if let Some(result) = self.inline_compound_concat(&target, &ty, op, rhs, site, start)? {
            if discard {
                target.store(self, &ty)?;
                return Ok(Type::Void);
            }
            target.store_kept(self, &ty)?;
            return Ok(result);
        }
        // javac's `Lower.visitAssignop` passes the operand to the access method that updates
        // the field: converted to the operator's type, or for a concatenation as is or as a
        // string from `String.valueOf`.
        if let UpdateTarget::Field {
            index: FieldRef::Bridged(host, owner, qualified_super, access_site),
            field,
            parts: None,
            site: place_site,
            ..
        } = target
            && !rhs.contains_switch()
            && !self.updates_field(rhs, field)
            && let Some(update) =
                if op == BinaryOp::Add && field.ty.descriptor() == "Ljava/lang/String;" {
                    Some(FieldUpdate::Concat)
                } else {
                    self.accessed_assignop(&ty, op, rhs)
                        .map(|(opcode, left, right)| FieldUpdate::Assign {
                            opcode,
                            left,
                            right,
                        })
                }
        {
            // Lower numbers the access method as it translates the left side.
            let access = (qualified_super, access_site);
            self.reserve_access(|ctx| {
                ctx.update_access_index(host, (owner, &field.name), field, access, update.clone());
            });
            let held = if rhs.branches_on_stack() {
                target.address(&ty)
            } else {
                vec![]
            };
            if !held.is_empty() {
                self.code
                    .hold_below(held.iter().cloned().map(Held::Value).collect())?;
            }
            let value = self.expr(rhs).and_then(|value| match &update {
                FieldUpdate::Assign { right, .. } if value != Type::Boolean => {
                    self.start_value(&value, Some(right), rhs, Some(site.right));
                    self.convert_at(&value, right, Some(site.right), None)
                }
                FieldUpdate::Concat => self.value_of_primitive(&value),
                _ => Ok(()),
            });
            self.code.release(held.len());
            value?;
            let argument = match &update {
                FieldUpdate::Assign { right, .. } => right.width(),
                _ => 1,
            };
            self.source_line(place_site);
            let index = self.update_access_index(
                host,
                (owner, &field.name),
                field,
                (qualified_super, access_site),
                update,
            );
            let instance = i32::from(field.flags & STATIC == 0);
            self.code
                .indexed(0xb8, index, ty.width() - instance - argument);
            if discard {
                self.discard(&ty);
                return Ok(Type::Void);
            }
            return Ok(ty.read_type());
        }
        if matches!(target, UpdateTarget::Local(_))
            && ty.int_subrange()
            && let Some(delta) = self.increment_constant(op, rhs)?
            && self.local_increment(&target, &ty, delta, (!discard).then_some(true))?
        {
            return Ok(if discard { Type::Void } else { ty });
        }
        let scope = self.locals.len();
        let held = if rhs.branches_on_stack() {
            target.address(&ty)
        } else {
            vec![]
        };
        let saved = if rhs.branches() && held.is_empty() {
            target.save_address(self, &ty)?
        } else {
            vec![]
        };
        if !held.is_empty() {
            self.code
                .hold_below(held.iter().cloned().map(Held::Value).collect())?;
        }
        let start = if types::unboxed(&ty).is_some() {
            self.tree_start(place)
        } else {
            None
        };
        let result = self.compound_value(&target, &ty, op, rhs, (site, start), saved.is_empty());
        self.code.release(held.len());
        result?;
        if !saved.is_empty() {
            let result_slot = self.scratch_slot();
            self.code.store(result_slot, &ty)?;
            for (slot, part) in saved {
                self.code.load(slot, &part)?;
            }
            self.code.load(result_slot, &ty)?;
            self.truncate_locals(scope);
        }
        if discard && !target.let_expr() {
            target.store(self, &ty)?;
            return Ok(Type::Void);
        }
        target.store_kept(self, &ty)?;
        if discard {
            self.discard(&ty);
            return Ok(Type::Void);
        }
        Ok(ty.read_type())
    }

    /// javac's `Inline` concatenation for `x += y`: the `StringBuilder` comes before the
    /// variable's address, which `dup_x1` copies below it.
    fn inline_compound_concat(
        &mut self,
        target: &UpdateTarget<'_>,
        ty: &Type,
        op: BinaryOp,
        rhs: &Expr,
        site: OperatorSite,
        start: usize,
    ) -> Result<Option<Type>> {
        let string = Type::Object("java/lang/String".into());
        if self.classes.concat_mode != strings::ConcatMode::Inline
            || op != BinaryOp::Add
            || !ty.reference()
            || rhs.branches()
            || target.parts().is_some()
        {
            return Ok(None);
        }
        // Like javac's `Lower`, a generic field is read and appended as its erased type.
        let (eligible, read) = match target {
            UpdateTarget::Local(_) | UpdateTarget::Array(_) => (true, None),
            UpdateTarget::Field { index, field, .. } => (
                !matches!(index, FieldRef::Bridged(..)),
                (field.ty.descriptor() != ty.clone().read_type().descriptor())
                    .then(|| field.ty.erased()),
            ),
            UpdateTarget::ClassLiteral => (false, None),
        };
        if !eligible
            || *ty != string
                && self.type_probe(&mut Pool::default()).expr(rhs).ok() != Some(string.clone())
        {
            return Ok(None);
        }
        let width = i32::from(target.address_width());
        // A static field's discarded receiver follows the builder too.
        let mut discarded = None;
        let address = if width == 0 {
            if self.code.position() > start {
                discarded = self.code.cut_discarded_value(start);
            }
            vec![]
        } else {
            match self.code.cut_pure_values(start, width) {
                Some(bytes) => bytes,
                None => return Ok(None),
            }
        };
        self.start_builder();
        if let Some(bytes) = &discarded {
            self.code.emit_pure_values(bytes, 1);
            self.code.op(0x57, -1);
        }
        if width > 0 {
            self.code.emit_pure_values(&address, width);
            self.code.op(if width == 1 { 0x5a } else { 0x5d }, width);
        }
        if let Some(erased) = &read {
            target.read_cast(self, ty, false, false)?;
            self.append_string(erased)?;
        } else {
            target.read(self, ty, false)?;
            self.append_string(&ty.clone().read_type())?;
        }
        self.append_compound_operand(ty, rhs, site)?;
        self.builder_string();
        Ok(Some(ty.clone().read_type()))
    }

    fn compound_value(
        &mut self,
        target: &UpdateTarget<'_>,
        ty: &Type,
        op: BinaryOp,
        rhs: &Expr,
        (site, start): (OperatorSite, Option<usize>),
        duplicate: bool,
    ) -> Result<()> {
        let left = ty.clone().read_type();
        // Like javac's `Lower`, concatenation reads a generic field as its erased type and
        // converts it with `String.valueOf`.
        let string = Type::Object("java/lang/String".into());
        // Its `AssignopDependencyScanner` rewrites `x += y` to `x = (T) x + y`.
        let rewritten = op == BinaryOp::Add
            && ty.reference()
            && matches!(target, UpdateTarget::Field { field, .. } if self.updates_field(rhs, field));
        if op == BinaryOp::Add && ty.reference() && !rewritten {
            self.concat_result = Some(ty.erased());
        }
        target.reserve_store(self);
        let result = if op == BinaryOp::Add
            && let UpdateTarget::Field { field, .. } = target
            && left.reference()
            && types::unboxed(&left).is_none()
            && field.ty.descriptor() != left.descriptor()
            && (left == string
                || self.type_probe(&mut Pool::default()).expr(rhs).ok() == Some(string))
        {
            target.read_cast(self, ty, duplicate, rewritten)?;
            let read = if rewritten { left } else { field.ty.clone() };
            self.compound_concat(read.erased(), rhs, site)
        } else {
            target.read(self, ty, duplicate)?;
            self.value_start = types::unboxed(&left).and(start);
            self.binary_value(left, op, rhs, site, true)
        };
        self.concat_result = None;
        let result = result?;
        if result.numeric() && ty.numeric() {
            self.convert_numeric(&result, ty);
            self.narrow_integer(ty);
            Ok(())
        } else if result.reference()
            && ty.reference()
            && !self.convertible(&result, ty, true)?
            && types::reference_cast(self.classes, &result, ty)?
        {
            // javac's `visitAssignop` only requires the result to be castable to the variable.
            if self.pool.emitting && conversions::unchecked_cast(self, &result, ty)? {
                self.classes
                    .warnings
                    .borrow_mut()
                    .push(crate::lint::Warning {
                        offset: site.right,
                        kind: crate::lint::WarningKind::Cast(
                            result.clone(),
                            ty.clone(),
                            site.right,
                            crate::lint::WarningScopes::body(self.class, self.lexical_method),
                        ),
                    });
            }
            if !self.needless_checkcast(&result, ty)?
                && let Some(name) = ty.erased().class_name()
            {
                self.code.indexed(0xc0, self.pool.class(&name), 0);
            }
            Ok(())
        } else {
            self.value_start = start;
            self.convert_at(&result, ty, Some(site.right), None)
        }
    }

    /// javac's `Lower.lowerBoxedPostop`: `tmp1 = lval(e); tmp2 = tmp1; tmp1 op= 1; tmp2`. The
    /// address is on the stack, and `tmp2` is left there.
    fn boxed_postfix(
        &mut self,
        target: &UpdateTarget<'_>,
        (ty, number): (&Type, &Type),
        up: bool,
        (site, start): (Option<usize>, Option<usize>),
    ) -> Result<()> {
        target.read(self, ty, false)?;
        let old = ty.erased();
        let value = self.declare(&format!("<let:{}>", self.locals.len()), &old)?;
        self.code.store(value, &old)?;
        self.source_line(site);
        for part in target.parts().unwrap_or_default() {
            part.load(self)?;
        }
        target.reserve_store(self);
        target
            .reread()
            .as_ref()
            .unwrap_or(target)
            .read(self, ty, true)?;
        self.value_start = start;
        self.convert(ty, number)?;
        match number {
            Type::Long => self.code.long(1, self.pool),
            Type::Float => self.code.float(1., self.pool),
            Type::Double => self.code.double(1., self.pool),
            _ => self.code.integer(1, self.pool),
        }
        self.arithmetic(number, number, if up { 0x60 } else { 0x64 })?;
        self.narrow_integer(number);
        self.value_start = start;
        self.convert(number, &old)?;
        target.store(self, ty)?;
        self.code.load(value, &old)?;
        Ok(())
    }

    /// The opcode and operand types of a compound assignment through an access method to a
    /// primitive field.
    fn accessed_assignop(
        &self,
        field: &Type,
        op: BinaryOp,
        rhs: &Expr,
    ) -> Option<(u8, Type, Type)> {
        if !field.numeric() && *field != Type::Boolean {
            return None;
        }
        let value = self.probe_value_type(rhs)?;
        let value = types::unboxed(&value).unwrap_or(value);
        let promote = |a: &Type, b: &Type| {
            let kind = a.numeric_kind().max(b.numeric_kind());
            [Type::Int, Type::Long, Type::Float, Type::Double][usize::from(kind)].clone()
        };
        let integral = |t: &Type| t.numeric() && t.numeric_kind() <= 1;
        let base = match op {
            BinaryOp::Add => 0x60,
            BinaryOp::Sub => 0x64,
            BinaryOp::Mul => 0x68,
            BinaryOp::Div => 0x6c,
            BinaryOp::Rem => 0x70,
            BinaryOp::BitAnd => 0x7e,
            BinaryOp::BitOr => 0x80,
            BinaryOp::BitXor => 0x82,
            BinaryOp::Shift(shift) => {
                if !integral(field) || !integral(&value) {
                    return None;
                }
                let left = promote(field, &Type::Int);
                let base = match shift {
                    Shift::Left => 0x78,
                    Shift::Right => 0x7a,
                    Shift::UnsignedRight => 0x7c,
                };
                return Some((
                    base + left.numeric_kind(),
                    left,
                    promote(&value, &Type::Int),
                ));
            }
        };
        if matches!(op, BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor) {
            // binaryAccessOperator finds the `int` operator for `boolean` too.
            if *field == Type::Boolean && value == Type::Boolean {
                return Some((base, Type::Int, Type::Int));
            }
            if !integral(field) || !integral(&value) {
                return None;
            }
        } else if !field.numeric() || !value.numeric() {
            return None;
        }
        let ty = promote(field, &value);
        Some((base + ty.numeric_kind(), ty.clone(), ty))
    }

    /// Numbers an access method now, as javac's `Lower` does, while Gen adds its pool entries
    /// later.
    pub(super) fn reserve_access(&mut self, f: impl FnOnce(&mut Self)) {
        let checkpoint = self.pool.checkpoint();
        f(self);
        self.pool.discard_unused(checkpoint);
    }

    /// javac's `AssignopDependencyScanner`: whether `expr` updates `field` by a compound
    /// assignment or has it as the operand of a unary operator.
    fn updates_field(&self, expr: &Expr, field: &Field) -> bool {
        expr.any_operand(&|e| {
            let (place, increment): (&Expr, _) = match e {
                Expr::Compound(place, ..) => (place, false),
                Expr::Increment(place, ..) | Expr::Unary(_, place, _) => (place, true),
                _ => return false,
            };
            let receiver = match place {
                Expr::Name(n, _) if *n == field.name && self.slot(n).is_none() => None,
                Expr::Field(receiver, n, _) if *n == field.name => Some(receiver.as_ref()),
                _ => return false,
            };
            match self.type_probe(&mut Pool::default()).field_access(
                receiver,
                &field.name,
                place.member_offset(),
                FieldUse::Write,
            ) {
                // TransTypes casts an incremented generic field, which hides its symbol.
                Ok(Member::Field(_, other, _, ty, _)) => {
                    std::ptr::eq(other, field)
                        && !(increment && ty.read_type().descriptor() != field.ty.descriptor())
                }
                _ => true,
            }
        })
    }

    /// javac's `Lower.makeString`: `String.valueOf` for a primitive.
    fn value_of_primitive(&mut self, ty: &Type) -> Result<()> {
        let parameter = match ty {
            Type::Byte | Type::Short | Type::Int => "I",
            Type::Long => "J",
            Type::Float => "F",
            Type::Double => "D",
            Type::Boolean => "Z",
            Type::Char => "C",
            _ => return Ok(()),
        };
        let value_of = self.pool.method(
            "java/lang/String",
            "valueOf",
            &format!("({parameter})Ljava/lang/String;"),
        );
        self.code.indexed(0xb8, value_of, 1 - ty.width());
        Ok(())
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
        let scope = self.locals.len();
        let result = self.increment_target(place, up, prefix, operator, discard);
        self.truncate_locals(scope);
        result
    }

    fn increment_target(
        &mut self,
        place: &Expr,
        up: bool,
        prefix: bool,
        operator: usize,
        discard: bool,
    ) -> Result<Type> {
        let (pc, line) = (self.code.position(), self.code.pending_line());
        let Some((target, ty)) = self.update_target(place, true, None)? else {
            if discard {
                return Ok(Type::Void);
            }
            self.failed_value_site = Some(operator);
            self.code.op(0x01, 1);
            return Ok(Type::Error(None));
        };
        let start = self.tree_start(place).or(Some(operator));
        if !prefix
            && let Some(number) = types::unboxed(&ty)
            && number.numeric()
            && (target.address_width() == 0 || target.parts().is_some())
        {
            // Each of the `LetExpr`'s statements starts at the operand.
            let (pc, line, site) = match self.parts_start {
                (at, converted) if target.let_expr() => (at, None, converted.or(start)),
                _ => (pc, line, start),
            };
            if self.code.position() == pc {
                self.source_line(site);
            } else {
                self.code.begin_line_at(pc, line, self.line_at(site));
            }
            self.boxed_postfix(&target, (&ty, &number), up, (site, start))?;
            if discard {
                self.code.op(0x57, -1);
                return Ok(Type::Void);
            }
            return Ok(ty);
        }
        if let UpdateTarget::Field {
            index: FieldRef::Bridged(host, owner, qualified_super, access_site),
            field,
            parts: None,
            site: place_site,
            ..
        } = target
            && ty.numeric()
        {
            let update = FieldUpdate::Increment {
                opcode: if up { 0x60 } else { 0x64 },
                post: !prefix,
            };
            self.source_line(place_site);
            let index = self.update_access_index(
                host,
                (owner, &field.name),
                field,
                (qualified_super, access_site),
                update,
            );
            let instance = i32::from(field.flags & STATIC == 0);
            self.code.indexed(0xb8, index, ty.width() - instance);
            if discard {
                self.discard(&ty);
                return Ok(Type::Void);
            }
            return Ok(ty);
        }
        let number = types::unboxed(&ty).unwrap_or_else(|| ty.clone());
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
        target.reserve_store(self);
        target.read(self, &ty, true)?;
        if !prefix && !discard {
            target.copy_result(self, &ty);
        }
        self.value_start = start;
        self.convert(&ty, &number)?;
        match number {
            Type::Long => self.code.long(1, self.pool),
            Type::Float => self.code.float(1., self.pool),
            Type::Double => self.code.double(1., self.pool),
            _ => self.code.integer(1, self.pool),
        }
        self.arithmetic(&number, &number, if up { 0x60 } else { 0x64 })?;
        self.narrow_integer(&number);
        self.value_start = start;
        self.convert(&number, &ty.erased())?;
        let let_expr = target.let_expr();
        if prefix && (!discard || let_expr) {
            target.store_kept(self, &ty)?;
        } else {
            target.store(self, &ty)?;
        }
        if discard && let_expr {
            self.discard(&ty);
        }
        Ok(if discard { Type::Void } else { ty })
    }
}
