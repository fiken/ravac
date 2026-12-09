use super::*;

pub(super) fn unconditionally_exact(classes: &Classes<'_>, from: &Type, to: &Type) -> Result<bool> {
    if to.reference()
        && let Some((wrapper, _)) = conversions::wrapper(from)
    {
        return assignable(classes, &Type::Object(wrapper.into()), to);
    }
    Ok(assignable(classes, from, to)?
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
            let mut classes = self.classes.primitive_pattern_classes.borrow_mut();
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
            misses.push(self.code.jump(0x99, -1));
        }
        if local.name != "_" {
            self.primitive_binding_value(slot, from, to)?;
            self.store_binding(local, to)?;
        }
        Ok(misses)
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
    ) -> Result<Vec<usize>> {
        self.code.load(current, from)?;
        self.code.store(tmp, from)?;
        self.exactness_value(tmp, from, to, &[(current, from), (tmp, from)])?;
        Ok(vec![self.code.jump(0x99, -1)])
    }

    /// javac 25's exactness check of `tmp`, as a value.
    /// `temps` are javac's `let` temporaries, which its frames include.
    pub(super) fn exactness_value(
        &mut self,
        tmp: usize,
        from: &Type,
        to: &Type,
        temps: &[(usize, &Type)],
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
        let mut misses = vec![self.code.jump(0xc6, -1)];
        match conversions::unboxed(from) {
            Some(primitive) if unconditionally_exact(self.classes, &primitive, to)? => {}
            Some(primitive) => {
                self.code.load(tmp, from)?;
                self.convert(from, &primitive)?;
                self.exactness_call(&primitive, to)?;
                misses.push(self.code.jump(0x99, -1));
            }
            None => {
                self.code.load(tmp, from)?;
                let (wrapper, _) = conversions::wrapper(to).ok_or("expected primitive pattern")?;
                self.code.indexed(0xc1, self.pool.class(wrapper), 0);
                misses.push(self.code.jump(0x99, -1));
            }
        }
        self.code.op(0x04, 1);
        let end = self.code.jump(0xa7, -1);
        let mut locals = self.frame_locals();
        let mut slot = self.local_slots();
        let mut temps = temps.to_vec();
        temps.sort_by_key(|&(s, _)| s);
        for (at, ty) in temps {
            if at < slot {
                continue;
            }
            locals.extend((slot..at).map(|_| Type::Wildcard));
            locals.push(ty.clone());
            slot = at + ty.width() as usize;
        }
        self.code.finish_condition(misses, false, end, locals)
    }

    fn exactness_call(&mut self, from: &Type, to: &Type) -> Result<()> {
        let parameter = if from.int_subrange() { &Type::Int } else { from };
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
        let unboxed = conversions::unboxed(from);
        let primitive = unboxed.as_ref().unwrap_or(from);
        if from.reference() {
            self.code.load(slot, from)?;
            if unboxed.is_none() {
                let (wrapper, _) = conversions::wrapper(to).ok_or("expected primitive pattern")?;
                self.code.indexed(0xc1, self.pool.class(wrapper), 0);
                misses.push(self.code.jump(0x99, -1));
                return Ok(());
            }
            self.code.indexed(
                0xc1,
                self.pool.class(
                    conversions::wrapper(primitive)
                        .ok_or("expected wrapper type")?
                        .0,
                ),
                0,
            );
            misses.push(self.code.jump(0x99, -1));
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
        misses.push(self.code.jump(0x99, -1));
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
        if conversions::unboxed(from).is_some() {
            return self.convert(from, to);
        }
        let (wrapper, _) = conversions::wrapper(to).ok_or("expected primitive pattern")?;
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
