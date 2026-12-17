use super::*;
use std::borrow::Borrow;

pub(super) fn unconditionally_exact(classes: &Classes<'_>, from: &Type, to: &Type) -> Result<bool> {
    if to.reference()
        && let Some((wrapper, _)) = types::wrapper(from)
    {
        return types::assignable(classes, &Type::Object(wrapper.into()), to);
    }
    Ok(types::assignable(classes, from, to)?
        && !matches!(
            (from, to),
            (Type::Int, Type::Float) | (Type::Long, Type::Float | Type::Double)
        ))
}

impl Context<'_, '_> {
    pub(super) fn primitive_tests_enabled(&self) -> bool {
        self.classes.preview && self.classes.source_level >= 23
    }

    pub(super) fn primitive_pattern_site(&self, site: usize, order: usize) {
        self.record_primitive_pattern(site, order, false);
    }

    fn record_primitive_pattern(&self, site: usize, order: usize, conversion: bool) {
        if self.pool.emitting {
            let mut classes = self.classes.preview_uses.borrow_mut();
            if !classes.contains(&self.class.name) {
                classes.insert(self.class.name.clone());
            }
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: site,
                    kind: crate::lint::WarningKind::PrimitivePattern { order, conversion },
                });
        }
    }

    pub(super) fn check_primitive_pattern_feature(&mut self, pos: usize, conversion: bool) {
        if self.primitive_tests_enabled() {
            self.record_primitive_pattern(pos, pos, conversion);
        } else {
            self.attribution_error(pos, BodyError::PrimitivePatternsDisabled);
        }
    }

    pub(super) fn primitive_binding_jumps(
        &mut self,
        slot: usize,
        from: &Type,
        to: &Type,
        local: &LocalDecl,
    ) -> Result<Vec<usize>> {
        let mut misses = Vec::new();
        self.primitive_test_misses(slot, from, to, &mut misses)?;
        if misses.is_empty() {
            self.code.op(0x04, 1);
            misses.push(self.jump_if(0x99, -1));
        }
        if local.name != "_" {
            self.primitive_binding_value(slot, from, to)?;
            self.store_binding(local, to)?;
        }
        Ok(misses)
    }

    /// The erased type of a generic operand whose read javac's `TransTypes` leaves uncast.
    pub(super) fn erased_operand(&self, value: &Expr) -> Option<Type> {
        if !self.primitive_tests_enabled() {
            return None;
        }
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let ty = probe.type_test_value(value, 0).ok().flatten()?;
        (probe.type_test_erased && ty.reference()).then(|| ty.erased())
    }

    /// javac's `TransPatterns.visitTypeTest` for a primitive test of a generic value that erasure
    /// widened: `expr instanceof T $temp && $temp instanceof p`. Leaves `$temp` on the stack.
    pub(super) fn erased_primitive_operand(&mut self, from: &Type, key: usize) -> Result<()> {
        let temp = self.erased_slot(key, from);
        let operand = self.scratch_slot();
        self.code.store(operand, from)?;
        self.code.load(operand, from)?;
        let class = from
            .erased()
            .class_name()
            .ok_or("expected a class")?
            .into_owned();
        self.code.indexed(0xc1, self.pool.class(&class), 0);
        let misses = vec![self.jump_if(0x99, -1)];
        self.code.load(operand, from)?;
        self.checkcast(from)?;
        self.code.store(temp, from)?;
        self.code.load(temp, from)?;
        self.erased_test = Some((temp, misses));
        Ok(())
    }

    /// Like `primitive_test_value`, after an erased operand's reference test.
    pub(super) fn erased_test_value(&mut self, from: &Type, to: &Type) -> Result<Type> {
        let erased = self.erased_test.take();
        self.primitive_test_value(from, to)?;
        if let Some((_, mut misses)) = erased {
            misses.push(self.jump_if(0x99, -1));
            self.code.op(0x04, 1);
            let end = self.code.jump(0xa7, -1);
            self.code
                .finish_condition(misses, false, end, self.frame_locals())?;
        }
        Ok(Type::Boolean)
    }

    pub(super) fn primitive_test_value(&mut self, from: &Type, to: &Type) -> Result<Type> {
        let slot = self.scratch_slot();
        self.code.store(slot, from)?;
        self.exactness_value(slot, from, to, &[])?;
        Ok(Type::Boolean)
    }

    /// javac 25's `Lower.visitTypeTest` for a primitive test of `current`: `let tmp = current;`
    /// then the exactness check. Returns the jumps taken when it fails.
    pub(super) fn lower_type_test(
        &mut self,
        current: usize,
        from: &Type,
        to: &Type,
        tmp: usize,
        mut temps: Vec<(usize, Type)>,
    ) -> Result<Vec<usize>> {
        self.code.load(current, from)?;
        self.code.store(tmp, from)?;
        temps.extend([(current, from.clone()), (tmp, from.clone())]);
        self.exactness_value(tmp, from, to, &temps)?;
        Ok(vec![self.jump_if_within(0x99, -1, &[(current, from)])])
    }

    /// javac 25's exactness check of `tmp`, as a value.
    /// `temps` are javac's `let` temporaries, which its frames include.
    pub(super) fn exactness_value(
        &mut self,
        tmp: usize,
        from: &Type,
        to: &Type,
        temps: &[(usize, Type)],
    ) -> Result<()> {
        if unconditionally_exact(self.classes, from, to)? {
            self.code.op(0x04, 1);
            return Ok(());
        }
        if !from.reference() {
            self.code.load(tmp, from)?;
            return self.exactness_call(from, to);
        }
        self.code.load(tmp, from)?;
        let mut misses = vec![self.jump_if_within(0xc6, -1, temps)];
        match types::unboxed(from) {
            Some(primitive) if unconditionally_exact(self.classes, &primitive, to)? => {}
            Some(primitive) => {
                self.code.load(tmp, from)?;
                self.convert(from, &primitive)?;
                self.exactness_call(&primitive, to)?;
                misses.push(self.jump_if_within(0x99, -1, temps));
            }
            None => {
                self.code.load(tmp, from)?;
                let (wrapper, _) = types::wrapper(to).ok_or("expected primitive pattern")?;
                self.code.indexed(0xc1, self.pool.class(wrapper), 0);
                misses.push(self.jump_if_within(0x99, -1, temps));
            }
        }
        self.code.op(0x04, 1);
        let end = self.code.jump(0xa7, -1);
        let locals = with_temps(self.frame_locals(), temps);
        self.code.finish_condition(misses, false, end, locals)
    }

    fn exactness_call(&mut self, from: &Type, to: &Type) -> Result<()> {
        let parameter = if from.int_subrange() {
            &Type::Int
        } else {
            from
        };
        let name = format!("is{}To{}Exact", exact_name(parameter)?, exact_name(to)?);
        let descriptor = format!("({})Z", parameter.descriptor());
        let method = self.pool.method(
            "java/lang/runtime/ExactConversionsSupport",
            &name,
            &descriptor,
        );
        self.code.indexed(0xb8, method, 1 - parameter.width());
        Ok(())
    }

    pub(super) fn primitive_test_misses(
        &mut self,
        slot: usize,
        from: &Type,
        to: &Type,
        misses: &mut Vec<usize>,
    ) -> Result<()> {
        if to.reference() {
            return Ok(());
        }
        let unboxed = types::unboxed(from);
        let primitive = unboxed.as_ref().unwrap_or(from);
        if from.reference() {
            self.code.load(slot, from)?;
            if unboxed.is_none() {
                let (wrapper, _) = types::wrapper(to).ok_or("expected primitive pattern")?;
                self.code.indexed(0xc1, self.pool.class(wrapper), 0);
                misses.push(self.jump_if(0x99, -1));
                return Ok(());
            }
            self.code.indexed(
                0xc1,
                self.pool
                    .class(types::wrapper(primitive).ok_or("expected wrapper type")?.0),
                0,
            );
            misses.push(self.jump_if(0x99, -1));
        }
        if unconditionally_exact(self.classes, primitive, to)? {
            return Ok(());
        }
        self.code.load(slot, from)?;
        if from.reference() {
            self.checkcast(from)?;
            self.convert(from, primitive)?;
        }
        let parameter = if primitive.int_subrange() {
            &Type::Int
        } else {
            primitive
        };
        let name = format!("is{}To{}Exact", exact_name(parameter)?, exact_name(to)?);
        let descriptor = format!("({})Z", parameter.descriptor());
        let method = self.pool.method(
            "java/lang/runtime/ExactConversionsSupport",
            &name,
            &descriptor,
        );
        self.code.indexed(0xb8, method, 1 - parameter.width());
        misses.push(self.jump_if(0x99, -1));
        Ok(())
    }

    pub(super) fn primitive_binding_value(
        &mut self,
        slot: usize,
        from: &Type,
        to: &Type,
    ) -> Result<()> {
        self.code.load(slot, from)?;
        if to.reference() {
            return self.convert(from, to);
        }
        if !from.reference() {
            self.convert_numeric(from, to);
            if from != to {
                self.narrow_integer(to);
            }
            return Ok(());
        }
        if types::unboxed(from).is_some() {
            return self.convert(from, to);
        }
        let (wrapper, _) = types::wrapper(to).ok_or("expected primitive pattern")?;
        let boxed = Type::Object(wrapper.into());
        self.checkcast(&boxed)?;
        self.convert(&boxed, to)
    }
}

fn exact_name(ty: &Type) -> Result<&'static str> {
    match ty {
        Type::Byte => Ok("Byte"),
        Type::Short => Ok("Short"),
        Type::Char => Ok("Char"),
        Type::Int => Ok("Int"),
        Type::Long => Ok("Long"),
        Type::Float => Ok("Float"),
        Type::Double => Ok("Double"),
        _ => Err("expected numeric pattern conversion".into()),
    }
}

/// Frame locals with javac's `let` temporaries assigned.
pub(super) fn with_temps(
    locals: Vec<Type>,
    temps: &[(usize, impl Borrow<Type>)],
) -> Vec<Type> {
    if temps.is_empty() {
        return locals;
    }
    // One entry per slot; `None` continues a two-slot type.
    let mut slots: Vec<Option<Type>> = vec![];
    let mut slotless = vec![];
    for ty in locals {
        if ty == Type::Void {
            slotless.push(slots.len());
            continue;
        }
        let wide = ty.width() == 2;
        slots.push(Some(ty));
        if wide {
            slots.push(None);
        }
    }
    for (at, ty) in temps {
        let (at, ty) = (*at, ty.borrow());
        let end = at + ty.width() as usize;
        if slots.len() < end {
            slots.resize(end, Some(Type::Wildcard));
        }
        if matches!(slots[at], None) && at > 0 {
            slots[at - 1] = Some(Type::Wildcard);
        }
        if let Some(Some(next)) = slots.get(end - 1).filter(|_| ty.width() == 1)
            && next.width() == 2
            && end < slots.len()
        {
            slots[end] = Some(Type::Wildcard);
        }
        slots[at] = Some(ty.clone());
        if ty.width() == 2 {
            if end < slots.len() && matches!(slots[end], None) {
                slots[end] = Some(Type::Wildcard);
            }
            slots[at + 1] = None;
        }
    }
    for at in slotless.into_iter().rev() {
        slots.insert(at, Some(Type::Void));
    }
    slots.into_iter().flatten().collect()
}
