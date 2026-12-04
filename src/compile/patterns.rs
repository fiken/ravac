use super::*;

pub(super) struct TypedPattern {
    pub ty: Type,
    components: Option<Vec<(Type, TypedPattern)>>,
}

impl TypedPattern {
    pub fn binding(ty: &Type) -> Self {
        Self {
            ty: ty.erased(),
            components: None,
        }
    }

    pub fn dominates(&self, other: &Self, classes: &Classes<'_>) -> Result<bool> {
        if !self.ty.reference() || !other.ty.reference() {
            return Ok(self.ty == other.ty);
        }
        if !assignable(classes, &other.ty, &self.ty)? {
            return Ok(false);
        }
        let Some(prior) = &self.components else {
            return Ok(true);
        };
        let Some(current) = &other.components else {
            return Ok(false);
        };
        if prior.len() != current.len() {
            return Ok(false);
        }
        for ((_, a), (_, b)) in prior.iter().zip(current) {
            if !a.dominates(b, classes)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[derive(Default)]
struct RecordMatch {
    misses: Vec<usize>,
    accessors: Vec<(usize, usize)>,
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
        let (_, misses) = self.record_case(value, ty, patterns)?;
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
    ) -> Result<(TypedPattern, Vec<usize>)> {
        let scope = self.locals.len();
        let source = self.expr(value)?;
        let mut pattern = RecordMatch::default();
        let shape = self.deconstruct(&source, ty, patterns, &mut pattern)?;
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
        Ok((shape, pattern.misses))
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
    ) -> Result<TypedPattern> {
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
        let mut children = Vec::with_capacity(patterns.len());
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
            let branch = match child {
                ComponentPattern::Record(record, children) => {
                    self.deconstruct(&ty, record, children, pattern)?
                }
                ComponentPattern::Bind(local) => {
                    let target = local.ty.as_ref().unwrap_or(&ty);
                    if target != &ty
                        && !(target.reference() && assignable(self.classes, &ty, target)?)
                    {
                        if conversions::unchecked_cast(self.classes, &ty, target)? {
                            return Err("unchecked component pattern".into());
                        }
                        self.narrow_pattern(&ty, target, pattern)?;
                    }
                    if local.name == "_" {
                        self.code.op(
                            if target.width() == 2 { 0x58 } else { 0x57 },
                            -target.width(),
                        );
                    } else {
                        self.store_local(local, target, true)?;
                    }
                    TypedPattern::binding(target)
                }
            };
            children.push((ty, branch));
        }
        Ok(TypedPattern {
            ty: target.erased(),
            components: Some(children),
        })
    }
}

impl TypedPattern {
    pub fn exhaustive(classes: &Classes<'_>, selector: &Type, patterns: &[Self]) -> Result<bool> {
        if patterns.is_empty() {
            return Ok(false);
        }
        let rows = patterns.iter().map(|p| vec![Some(p)]).collect::<Vec<_>>();
        covers_rows(
            classes,
            std::slice::from_ref(selector),
            &rows,
            &mut Vec::new(),
        )
    }
}

type PatternRow<'a> = Vec<Option<&'a TypedPattern>>;

fn covers_rows(
    classes: &Classes<'_>,
    columns: &[Type],
    rows: &[PatternRow<'_>],
    sealed: &mut Vec<String>,
) -> Result<bool> {
    if rows.is_empty() {
        return Ok(false);
    }
    let Some((first, rest)) = columns.split_first() else {
        return Ok(true);
    };
    let erased = first.erased();
    let mut wildcards = Vec::new();
    let mut records = Vec::new();
    for row in rows {
        match row[0] {
            None => wildcards.push(row[1..].to_vec()),
            Some(p)
                if p.components.is_none()
                    && (p.ty == erased
                        || erased.reference() && assignable(classes, &erased, &p.ty)?) =>
            {
                wildcards.push(row[1..].to_vec())
            }
            Some(p)
                if p.ty == erased
                    && let Some(children) = &p.components =>
            {
                records.push((children, &row[1..]))
            }
            _ => {}
        }
    }
    if !wildcards.is_empty() && covers_rows(classes, rest, &wildcards, &mut Vec::new())? {
        return Ok(true);
    }
    if wildcards.len() == rows.len() {
        return Ok(false);
    }
    if let Some((fields, _)) = records.first() {
        let mut columns: Vec<_> = fields.iter().map(|(t, _)| t.clone()).collect();
        columns.extend_from_slice(rest);
        let mut expanded = Vec::with_capacity(records.len() + wildcards.len());
        for (fields, tail) in records {
            let mut row: Vec<_> = fields.iter().map(|(_, p)| Some(p)).collect();
            row.extend_from_slice(tail);
            expanded.push(row);
        }
        for tail in wildcards {
            let mut row = vec![None; columns.len() - rest.len()];
            row.extend(tail);
            expanded.push(row);
        }
        return covers_rows(classes, &columns, &expanded, &mut Vec::new());
    }
    let Some(owner) = erased.declared_name() else {
        return Ok(false);
    };
    let class = classes.get(owner)?;
    let Sealing::Sealed(children) = &class.sealing else {
        return Ok(false);
    };
    if class.flags & ABSTRACT == 0 || children.is_empty() {
        return Ok(false);
    }
    if sealed.iter().any(|name| name == owner) {
        return Err("cyclic sealed hierarchy".into());
    }
    sealed.push(owner.into());
    let mut specialized = columns.to_vec();
    let mut exhaustive = true;
    for child in children {
        let subclass = classes.get(child)?;
        let ty = generics::constructed_type(classes, subclass, first)?;
        if !reference_cast(classes, first, &ty)? {
            continue;
        }
        specialized[0] = ty;
        if !covers_rows(classes, &specialized, rows, sealed)? {
            exhaustive = false;
            break;
        }
    }
    sealed.pop();
    Ok(exhaustive)
}
