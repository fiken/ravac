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
        ty: Option<&Type>,
        patterns: &[Pattern],
        offset: usize,
        outer: usize,
        when_true: bool,
    ) -> Result<Vec<usize>> {
        let scope = self.locals.len();
        let (_, misses) = self.record_case(value, ty, patterns, offset, outer)?;
        if when_true {
            let yes = self.code.jump(0xa7, 0);
            self.truncate_locals(scope);
            self.land_all(misses)?;
            Ok(vec![yes])
        } else {
            Ok(misses)
        }
    }

    /// Kollisjonene javac finner for `c ? y : z` (JLS 6.3.1.4).
    pub(super) fn conditional_binding_clashes(
        &mut self,
        condition: &Expr,
        yes: &Expr,
        no: &Expr,
        offset: usize,
    ) -> Result<bool> {
        let pairs = [
            (0, true, 2, true),
            (0, false, 1, true),
            (1, true, 2, true),
            (0, true, 2, false),
            (0, false, 1, false),
            (1, false, 2, false),
        ];
        self.binding_clashes(offset, &[condition, yes, no], &pairs)
    }

    /// javacs `MatchBindingsComputer`: et navn som innføres av begge sidene i et par
    /// `(side, utfall, side, utfall)`, gir `match.binding.exists` ved operatoren, med mindre en
    /// av bindingene alt har gitt feilen.
    pub(super) fn binding_clashes(
        &mut self,
        offset: usize,
        sides: &[&Expr],
        pairs: &[(usize, bool, usize, bool)],
    ) -> Result<bool> {
        let mut found = false;
        for &(left, left_outcome, right, right_outcome) in pairs {
            let ours = sides[left].bindings(left_outcome);
            for other in sides[right].bindings(right_outcome) {
                if ours.iter().any(|local| {
                    local.name == other.name && !self.clashed_bindings.contains(&local.name_offset)
                }) && self.clashed_bindings.insert(other.name_offset)
                {
                    self.match_binding_exists(offset)?;
                    found = true;
                }
            }
        }
        Ok(found)
    }

    /// Gjør bindingene uttrykket innfører når det er `outcome`, synlige uten å kompilere det:
    /// etter en `match.binding.exists`-feil (som javac) eller når uttrykket er unåelig.
    pub(super) fn recover_bindings(
        &mut self,
        expr: &Expr,
        outcome: bool,
        scope: usize,
        match_binding: bool,
    ) {
        let mut recovered = vec![];
        expr.collect_bindings(outcome, true, &mut recovered);
        for local in recovered {
            if let Some(ty) = &local.ty
                && !self.locals[scope..]
                    .iter()
                    .any(|(name, _)| *name == local.name)
            {
                self.push_local(&local.name, ty);
                if match_binding {
                    self.match_bindings.insert(self.locals.len() - 1);
                }
            }
        }
    }

    /// Kollisjonen påvirker ikke typene, så typeprober hopper over den.
    pub(super) fn match_binding_exists(&mut self, offset: usize) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        let error = "compiler.err.match.binding.exists".into();
        self.case_error(offset, BodyError::MethodDeclaration(error))
    }

    pub(super) fn record_case(
        &mut self,
        value: &Expr,
        ty: Option<&Type>,
        patterns: &[Pattern],
        offset: usize,
        outer: usize,
    ) -> Result<(TypedPattern, Vec<usize>)> {
        let scope = self.locals.len();
        let source = self.expr(value)?;
        let mut pattern = RecordMatch::default();
        let shape = self.deconstruct(&source, ty, patterns, offset, outer, &mut pattern)?;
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

    /// Hvert recordmønster er et eget javac-skop for bindingene sine. `outer` er der javac melder
    /// at verdien ikke kan matche mønsteret.
    fn deconstruct(
        &mut self,
        source: &Type,
        declared: Option<&Type>,
        patterns: &[Pattern],
        offset: usize,
        outer: usize,
        pattern: &mut RecordMatch,
    ) -> Result<TypedPattern> {
        self.scoped(self.locals.len(), |s| {
            let Some(declared) = s.record_type(declared, offset)? else {
                s.discard(source);
                s.erroneous_bindings(patterns)?;
                return Ok(TypedPattern {
                    ty: Type::Null,
                    components: None,
                });
            };
            s.deconstruct_components(source, declared, patterns, (offset, outer), pattern)
        })
    }

    /// Recordtypen et mønster dekonstruerer, eller `None` etter javacs feil for `var(..)` og
    /// typer som ikke er recorder.
    fn record_type<'t>(
        &mut self,
        declared: Option<&'t Type>,
        offset: usize,
    ) -> Result<Option<&'t Type>> {
        let key = match declared {
            Some(Type::Null) => return Ok(None),
            Some(ty) if self.object(ty.clone())?.components.is_some() => return Ok(Some(ty)),
            Some(ty) => {
                let name = crate::diagnostics::TypePrinter::new(self.classes).print(ty);
                format!("compiler.err.deconstruction.pattern.only.records: {name}")
            }
            None => "compiler.err.deconstruction.pattern.var.not.allowed".into(),
        };
        if !self.probing_types {
            self.case_error(offset, BodyError::MethodDeclaration(key))?;
        }
        Ok(None)
    }

    /// Bindingene i et feilaktig recordmønster. javac gir `var`-bindinger typen none, så bruk
    /// gir `cant.deref`; den sjekken mangler, så her gir de ingen følgefeil.
    fn erroneous_bindings(&mut self, patterns: &[Pattern]) -> Result<()> {
        for child in patterns {
            match child {
                Pattern::Record(_, children, _) => self.erroneous_bindings(children)?,
                Pattern::Bind(local, _) if local.name != "_" => {
                    let ty = local
                        .ty
                        .clone()
                        .unwrap_or_else(|| Type::Object("java/lang/Object".into()));
                    self.check_binding(local)?;
                    self.code.default_value(&ty);
                    self.store_binding(local, &ty)?;
                    if local.ty.is_none() {
                        self.erroneous_locals.insert(self.locals.len() - 1);
                    }
                }
                Pattern::Bind(..) => {}
            }
        }
        Ok(())
    }

    fn deconstruct_components(
        &mut self,
        source: &Type,
        declared: &Type,
        patterns: &[Pattern],
        (offset, outer): (usize, usize),
        pattern: &mut RecordMatch,
    ) -> Result<TypedPattern> {
        let owner = self.object(declared.clone())?;
        let components = owner
            .components
            .as_ref()
            .ok_or_else(|| format!("{} is not a record", owner.name))?;
        let mut inferred = Type::Object(owner.name.clone());
        for bound in source_bounds(source) {
            // Typeargumentene til et rått mønster må passe grensene (javacs `infer`).
            let Ok(ty) = generics::constructed_type(self.classes, owner, &bound) else {
                if !matches!(declared, Type::Object(_)) {
                    continue;
                }
                self.pattern_error(offset, "compiler.err.pattern.type.cannot.infer".into())?;
                self.discard(source);
                self.erroneous_bindings(patterns)?;
                return Ok(TypedPattern {
                    ty: Type::Null,
                    components: None,
                });
            };
            if !matches!(ty, Type::Object(_)) {
                inferred = ty;
                break;
            }
        }
        let target = if matches!(declared, Type::Object(_)) {
            &inferred
        } else {
            declared
        };
        let mut accessors = Vec::with_capacity(components.len());
        for component in components {
            let descriptor = format!("(){}", component.ty.descriptor());
            let accessor = owner
                .methods
                .iter()
                .find(|m| m.name == component.name && m.descriptor() == descriptor)
                .ok_or_else(|| format!("missing record accessor {}", component.name))?;
            let ty = generics::method_types(self.classes, owner, Some(target), accessor)?
                .map(|(_, result)| result.read_type())
                .unwrap_or_else(|| component.ty.erased());
            accessors.push((component, descriptor, ty));
        }
        // Som javac melder vi en uforenlig verdi først etter feilene i komponentene.
        // Et rått mønster får typen fra verdien, så javac finner ingen ukontrollert test.
        let raw = matches!(declared, Type::Object(_));
        let mismatch = self.pattern_cast_error(source, target, !raw)?;
        if mismatch.is_none() {
            self.narrow_pattern(source, target, pattern)?;
        } else {
            self.discard(source);
            self.code.op(0x01, 1);
        }
        let record_depth = self.locals.len();
        let slot = self.declare(&format!("<record:{}>", self.local_slots()), target)?;
        self.code.store(slot, target)?;
        let mut children = Vec::with_capacity(patterns.len());
        for (i, ((component, descriptor, ty), child)) in accessors.iter().zip(patterns).enumerate()
        {
            self.code.load(slot, target)?;
            let start = self.code.position();
            self.code.indexed(
                0xb6,
                self.pool.method(&owner.name, &component.name, descriptor),
                ty.width() - 1,
            );
            pattern.accessors.push((start, self.code.position()));
            if ty.descriptor() != component.ty.descriptor() {
                self.checkcast(ty)?;
            }
            if i + 1 == components.len() && self.locals.len() == record_depth + 1 {
                self.truncate_locals(record_depth);
            }
            let branch = match child {
                Pattern::Record(record, children, offset) => {
                    self.deconstruct(ty, record.as_ref(), children, *offset, *offset, pattern)?
                }
                Pattern::Bind(local, at) => {
                    let target = local.ty.as_ref().unwrap_or(ty);
                    if !self.resolved_type(target)? {
                        // javac har meldt typen; som feiltype matcher den alt.
                        self.discard(ty);
                        self.code.default_value(target);
                    } else if target != ty
                        && *target != Type::Null
                        && !(ty.reference()
                            && target.reference()
                            && assignable(self.classes, ty, target)?)
                    {
                        if let Some(error) = self.pattern_cast_error(ty, target, true)? {
                            self.pattern_error(*at, error)?;
                            self.discard(ty);
                            self.code.default_value(target);
                        } else {
                            self.narrow_pattern(ty, target, pattern)?;
                        }
                    }
                    if local.name == "_" {
                        self.code.op(
                            if target.width() == 2 { 0x58 } else { 0x57 },
                            -target.width(),
                        );
                    } else {
                        self.check_declared_type(target, Some(TypeUseSite::At(local.name_offset)))?;
                        self.check_binding(local)?;
                        self.store_binding(local, target)?;
                    }
                    TypedPattern::binding(target)
                }
            };
            children.push((ty.clone(), branch));
        }
        let wrong_count = components.len() != patterns.len();
        if wrong_count {
            let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
            let expected: Vec<_> = accessors
                .iter()
                .map(|(_, _, ty)| printer.print(ty))
                .collect();
            let actual: Vec<_> = patterns
                .iter()
                .enumerate()
                .map(|(i, child)| match child {
                    Pattern::Bind(LocalDecl { ty: Some(ty), .. }, _)
                    | Pattern::Record(Some(ty), ..) => printer.print(ty),
                    Pattern::Bind(..) if i < accessors.len() => printer.print(&accessors[i].2),
                    _ => "compiler.misc.type.none".into(),
                })
                .collect();
            let error = format!(
                "compiler.err.incorrect.number.of.nested.patterns: {}, {}",
                expected.join(","),
                actual.join(",")
            );
            self.pattern_error(offset, error)?;
        }
        if let Some(error) = mismatch {
            self.pattern_error(outer, error)?;
        }
        if wrong_count {
            return Ok(TypedPattern {
                ty: Type::Null,
                components: None,
            });
        }
        Ok(TypedPattern {
            ty: target.erased(),
            components: Some(children),
        })
    }

    /// javacs `checkCastablePattern`: feilen når en verdi av typen `from` ikke kan testes mot et
    /// mønster av typen `to`.
    pub(super) fn pattern_cast_error(
        &self,
        from: &Type,
        to: &Type,
        unchecked: bool,
    ) -> Result<Option<String>> {
        // En uløst type har javac alt meldt; feiltypen kan testes mot alt.
        if !self.resolved_type(from)? || !self.resolved_type(to)? {
            return Ok(None);
        }
        let castable = match (from.reference(), to.reference()) {
            (true, true) => reference_cast(self.classes, from, to)?,
            (false, false) => (*from == Type::Boolean) == (*to == Type::Boolean),
            (false, true) => self.convertible(from, to, true)?,
            (true, false) => {
                self.convertible(from, to, true)?
                    || match conversions::wrapper(to) {
                        Some((class, _)) => {
                            assignable(self.classes, &Type::Object(class.into()), from)?
                        }
                        None => false,
                    }
            }
        };
        let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
        let (from_name, to_name) = (printer.print(from), printer.print(to));
        Ok(if !castable {
            Some(format!(
                "compiler.err.prob.found.req: (compiler.misc.inconvertible.types: {from_name}, {to_name})"
            ))
        } else if (!from.reference() || !to.reference()) && from != to {
            Some(format!(
                "compiler.err.prob.found.req: (compiler.misc.not.applicable.types: {from_name}, {to_name})"
            ))
        } else if unchecked && conversions::unchecked_cast(self.classes, from, to)? {
            Some(format!(
                "compiler.err.instanceof.reifiable.not.safe: {from_name}, {to_name}"
            ))
        } else {
            None
        })
    }

    /// Et typemønster javac gir feiltypen: en primitiv type (`type.found.req`, før Java 23) eller
    /// en uløst type (alt meldt). Verdien beregnes, men testes ikke.
    pub(super) fn erroneous_type_pattern(
        &mut self,
        value: &Expr,
        local: &LocalDecl,
        at: usize,
    ) -> Result<bool> {
        let ty = local.ty.as_ref().ok_or("expected a type pattern")?;
        let primitive = !ty.reference();
        if !primitive && self.resolved_type(ty)? {
            return Ok(false);
        }
        let source = self.expr(value)?;
        self.discard(&source);
        // javac attribuerer bindingen før typen sjekkes.
        self.check_binding(local)?;
        if primitive {
            let name = crate::diagnostics::TypePrinter::new(self.classes).print(ty);
            self.pattern_error(
                at,
                format!(
                    "compiler.err.type.found.req: {name}, (compiler.misc.type.req.class.array)"
                ),
            )?;
        }
        Ok(true)
    }

    pub(super) fn resolved_type(&self, ty: &Type) -> Result<bool> {
        Ok(match ty {
            Type::Array(inner) | Type::Extends(inner) | Type::Super(inner) => {
                self.resolved_type(inner)?
            }
            Type::Object(name) => self.classes.find(name)?.is_some(),
            Type::Parameterized(name, args) => {
                self.classes.find(name)?.is_some()
                    && args
                        .iter()
                        .map(|arg| self.resolved_type(arg))
                        .collect::<Result<Vec<_>>>()?
                        .into_iter()
                        .all(|ok| ok)
            }
            _ => true,
        })
    }

    pub(super) fn pattern_error(&mut self, offset: usize, error: String) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        self.case_error(offset, BodyError::MethodDeclaration(error))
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

/// Typene en mønsterkilde avgrenses av: typevariabler og fangster gir sine øvre grenser.
fn source_bounds(source: &Type) -> Vec<Type> {
    match source {
        Type::Variable(_, bound) => source_bounds(&bound.resolved()),
        Type::Capture(c) => source_bounds(&c.upper),
        Type::Intersection(bounds) => bounds.iter().flat_map(source_bounds).collect(),
        // Et `? super`-argument gir ingen øvre grense for komponenten.
        Type::Parameterized(name, args) => vec![Type::Parameterized(
            name.clone(),
            args.iter()
                .map(|arg| match arg {
                    Type::Super(_) => Type::Wildcard,
                    arg => arg.clone(),
                })
                .collect(),
        )],
        other => vec![other.clone()],
    }
}
