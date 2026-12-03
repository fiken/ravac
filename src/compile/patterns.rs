use super::*;

#[derive(Default)]
struct RecordMatch {
    misses: Vec<usize>,
    accessors: Vec<(usize, usize)>,
    partial: bool,
}

impl Context<'_, '_> {
    pub(super) fn record_jumps(
        &mut self,
        value: &Expr,
        ty: &Type,
        patterns: &[ComponentPattern],
        when_true: bool,
    ) -> Result<Vec<usize>> {
        let scope = self.locals.len();
        let (misses, _) = self.record_case(value, ty, patterns)?;
        if when_true {
            let yes = self.code.jump(0xa7, 0);
            self.truncate_locals(scope);
            self.land_all(misses)?;
            Ok(vec![yes])
        } else {
            Ok(misses)
        }
    }

    pub(super) fn record_case(
        &mut self,
        value: &Expr,
        ty: &Type,
        patterns: &[ComponentPattern],
    ) -> Result<(Vec<usize>, bool)> {
        let scope = self.locals.len();
        let source = self.expr(value)?;
        let mut pattern = RecordMatch::default();
        self.deconstruct(&source, ty, patterns, &mut pattern)?;
        if !pattern.accessors.is_empty() {
            let matched = self.code.jump(0xa7, 0);
            let throwable = "java/lang/Throwable";
            self.code.handlers(
                pattern
                    .accessors
                    .into_iter()
                    .map(|(start, end)| (start, end, throwable)),
                throwable,
                self.locals[..scope]
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect(),
            );
            let cause = self.scratch_slot();
            let ty = Type::Object(throwable.into());
            self.code.store(cause, &ty)?;
            let error = "java/lang/MatchException";
            self.code.indexed(0xbb, self.pool.class(error), 1);
            self.code.op(0x59, 1);
            self.code.load(cause, &ty)?;
            self.code.indexed(
                0xb6,
                self.pool
                    .method(throwable, "toString", "()Ljava/lang/String;"),
                0,
            );
            self.code.load(cause, &ty)?;
            self.code.indexed(
                0xb7,
                self.pool.method(
                    error,
                    "<init>",
                    "(Ljava/lang/String;Ljava/lang/Throwable;)V",
                ),
                -3,
            );
            self.code.op(0xbf, -1);
            self.land(matched)?;
        }
        Ok((pattern.misses, !pattern.partial))
    }

    fn narrow_pattern(
        &mut self,
        source: &Type,
        target: &Type,
        pattern: &mut RecordMatch,
    ) -> Result<()> {
        if !reference_cast(self.classes, source, target)? {
            return Err(format!("incompatible pattern {target:?} for {source:?}"));
        }
        let name = target.class_name().ok_or("expected reference pattern")?;
        let slot = self.local_slots();
        self.code.op(0x59, 1);
        self.code.store(slot, source)?;
        self.code.indexed(0xc1, self.pool.class(&name), 0);
        pattern.misses.push(self.code.jump(0x99, -1));
        self.code.load(slot, source)?;
        self.checkcast(target)
    }

    fn deconstruct(
        &mut self,
        source: &Type,
        declared: &Type,
        patterns: &[ComponentPattern],
        pattern: &mut RecordMatch,
    ) -> Result<()> {
        let owner = self.object(declared.clone())?;
        let components = owner
            .components
            .as_ref()
            .ok_or_else(|| format!("{} is not a record", owner.name))?;
        if components.len() != patterns.len() {
            return Err(format!(
                "wrong number of component patterns for {}",
                owner.name
            ));
        }
        let inferred = generics::constructed_type(self.classes, owner, source)?;
        let target = if matches!(declared, Type::Object(_)) {
            &inferred
        } else {
            declared
        };
        if !target.reifiable() && !assignable(self.classes, &inferred, target)? {
            return Err("unchecked record pattern".into());
        }
        self.narrow_pattern(source, target, pattern)?;
        let slot = self.declare(&format!("<record:{}>", self.local_slots()), target)?;
        self.code.store(slot, target)?;
        for (component, child) in components.iter().zip(patterns) {
            let descriptor = format!("(){}", component.ty.descriptor());
            let accessor = owner
                .methods
                .iter()
                .find(|m| m.name == component.name && m.descriptor() == descriptor)
                .ok_or_else(|| format!("missing record accessor {}", component.name))?;
            let ty = generics::method_types(self.classes, owner, Some(target), accessor)?
                .map(|(_, result)| result.read_type())
                .unwrap_or_else(|| component.ty.erased());
            self.code.load(slot, target)?;
            let start = self.code.position();
            self.code.indexed(
                0xb6,
                self.pool.method(&owner.name, &component.name, &descriptor),
                ty.width() - 1,
            );
            pattern.accessors.push((start, self.code.position()));
            if ty.descriptor() != component.ty.descriptor() {
                self.checkcast(&ty)?;
            }
            match child {
                ComponentPattern::Record(record, children) => {
                    pattern.partial |= !assignable(self.classes, &ty, record)?;
                    self.deconstruct(&ty, record, children, pattern)?
                }
                ComponentPattern::Bind(local) => {
                    let target = local.ty.as_ref().unwrap_or(&ty);
                    if target != &ty
                        && !(target.reference() && assignable(self.classes, &ty, target)?)
                    {
                        if !target.reifiable() {
                            return Err("unchecked component pattern".into());
                        }
                        self.narrow_pattern(&ty, target, pattern)?;
                        pattern.partial = true;
                    }
                    if local.name == "_" {
                        self.code.op(
                            if target.width() == 2 { 0x58 } else { 0x57 },
                            -target.width(),
                        );
                    } else {
                        self.store_local(local, target, true)?;
                    }
                }
            }
        }
        Ok(())
    }
}
