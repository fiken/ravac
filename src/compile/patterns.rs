use super::*;

#[derive(Clone, Copy)]
pub(super) enum PatternSite {
    Instanceof(TypeTestSite),
    Case(usize),
}

impl PatternSite {
    pub(super) fn positions(self) -> TypeTestSite {
        match self {
            Self::Instanceof(site) => site,
            Self::Case(pos) => TypeTestSite {
                value: pos,
                target: pos,
                operator: pos,
            },
        }
    }
}

pub(super) struct TypedPattern {
    pub ty: Type,
    components: Option<Vec<(Column, TypedPattern)>>,
}

/// The type of a value that patterns must cover.
#[derive(Clone)]
struct Column {
    ty: Type,
    /// javac compares the patterns with the erased type instead of each of its bounds.
    erased: bool,
}

impl TypedPattern {
    pub fn binding(ty: &Type) -> Self {
        Self {
            ty: ty.erased(),
            components: None,
        }
    }

    pub fn dominates(&self, other: &Self, classes: &Classes<'_>) -> Result<bool> {
        if !primitive_tests::unconditionally_exact(classes, &other.ty, &self.ty)? {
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
    /// javac's `let` temporary for an operand that is not a local.
    operand_temp: usize,
    /// javac's `let` temporary for each component value.
    component_temp: usize,
    /// The next `record_input` reads the instanceof or case operand.
    top: bool,
    /// Where the pattern that `narrow_pattern` binds starts.
    start: usize,
    /// Local holding the instanceof operand, which javac tests without a temporary.
    source_local: Option<(usize, Type)>,
    misses: Vec<usize>,
    accessors: Vec<(usize, usize)>,
    /// Next slot for a synthetic record outside javac's hoisted contexts.
    record_temp: Option<usize>,
    /// Slot and type of a `typeSwitch` selector that the record `case` label binds.
    case_selector: Option<(usize, Type)>,
    /// The operand is a generic read whose cast javac's `TransTypes` leaves to the pattern.
    erased_operand: Option<Type>,
    /// Component tests that enclosing merged switches already made, by path.
    consumed: Vec<Vec<usize>>,
    /// Path of the record being deconstructed.
    path: Vec<usize>,
    /// The next `record_input` finds its record already bound.
    bound_input: bool,
    /// Collects the types of each component by path.
    component_types: Option<HashMap<Vec<usize>, ComponentType>>,
    /// Slots of the records and bindings stored so far, for the frames of primitive tests.
    stored: Vec<(usize, Type)>,
    /// Slots that nested records' tests store later, untyped.
    pending: Vec<(usize, Type)>,
}

/// The erased types of a record pattern's component.
#[derive(Clone)]
pub(super) struct ComponentType {
    /// javac's `fullComponentTypes`, which decides whether a nested pattern takes null.
    pub erased: Type,
    /// What the accessor call leaves on the stack, after the cast to `erased` if it needs one.
    pub value: Type,
    /// The type of a `var` binding.
    pub inferred: Type,
}

#[derive(Default)]
struct RecordFragment {
    code: Code,
    misses: Vec<usize>,
    accessors: Vec<(usize, usize)>,
    stored: Vec<(usize, Type)>,
    pending: Vec<(usize, Type)>,
}

impl RecordFragment {
    fn swap(&mut self, code: &mut Code, pattern: &mut RecordMatch) {
        std::mem::swap(&mut self.code, code);
        std::mem::swap(&mut self.misses, &mut pattern.misses);
        std::mem::swap(&mut self.accessors, &mut pattern.accessors);
        std::mem::swap(&mut self.stored, &mut pattern.stored);
        std::mem::swap(&mut self.pending, &mut pattern.pending);
    }

    fn append(mut self, code: &mut Code, pattern: &mut RecordMatch) -> Result<()> {
        let base = code.position();
        // Frames must keep what the tests before the fragment stored.
        self.code
            .map_frame_locals(|locals| primitive_tests::with_temps(locals, &pattern.stored));
        code.append_expression(self.code)?;
        pattern.stored.extend(self.stored);
        pattern
            .misses
            .extend(self.misses.into_iter().map(|pc| base + pc));
        pattern.accessors.extend(
            self.accessors
                .into_iter()
                .map(|(s, e)| (base + s, base + e)),
        );
        Ok(())
    }
}

struct RecordInput<'a> {
    owner: &'a Class,
    ty: Type,
    slot: usize,
    mismatch: Option<String>,
}

impl LocalDecl {
    pub(super) fn binding_type(&self) -> Option<std::borrow::Cow<'_, Type>> {
        self.ty.as_ref().map(|ty| {
            if self.erroneous_type {
                std::borrow::Cow::Owned(Type::Object("java/lang/Object".into()))
            } else {
                std::borrow::Cow::Borrowed(ty)
            }
        })
    }

    /// A lone `_`, which javac 22+ parses as an any pattern. `var _` is a binding pattern.
    pub(super) fn any_pattern(&self, compiler_level: u8) -> bool {
        self.name == "_"
            && self.ty.is_none()
            && self.type_offset == self.name_offset
            && compiler_level >= 22
    }
}

impl<'a> Context<'a, '_> {
    pub(super) fn record_jumps(
        &mut self,
        value: &Expr,
        record: &RecordPattern,
        site: TypeTestSite,
        when_true: bool,
    ) -> Result<Vec<usize>> {
        let scope = self.locals.len();
        let outer = site.value;
        self.start_pattern_operand(value, site);
        let source = self.type_test_value(value, outer)?.unwrap_or(Type::Null);
        let erased = std::mem::take(&mut self.type_test_erased);
        let erased = self.type_test_source.take().filter(|_| erased);
        let local = match value {
            Expr::Name(name, _) => self.slot(name).filter(|(_, ty)| ty.reference()),
            _ => None,
        };
        let (_, misses) = self.record_match(&source, record, outer, (local, erased), true)?;
        if when_true {
            let yes = self.code.jump(0xa7, 0);
            self.truncate_locals(scope);
            self.land_all(misses)?;
            Ok(vec![yes])
        } else {
            Ok(misses)
        }
    }

    /// Clashes javac finds in `c ? y : z` (JLS 6.3.1.4).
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

    pub(super) fn logical_binding_clashes(
        &mut self,
        a: &Expr,
        b: &Expr,
        site: OperatorSite,
    ) -> Result<bool> {
        let pairs = [(0, true, 1, true), (0, false, 1, false)];
        self.binding_clashes(site.operator, &[a, b], &pairs)
    }

    /// javac's `MatchBindingsComputer` reports `match.binding.exists` at the operator when both
    /// sides of a (side, outcome, side, outcome) pair introduce the same name, unless either
    /// binding already triggered the error.
    pub(super) fn binding_clashes(
        &mut self,
        offset: usize,
        sides: &[&Expr],
        pairs: &[(usize, bool, usize, bool)],
    ) -> Result<bool> {
        let mut found = false;
        for &(left, left_outcome, right, right_outcome) in pairs {
            // A left-associative && or || chain has its entire prefix on
            // the left. Only walk it if the new operand introduces a binding.
            let theirs = sides[right].bindings(right_outcome);
            if theirs.is_empty() {
                continue;
            }
            let ours = sides[left].bindings(left_outcome);
            for other in theirs {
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

    /// Exposes bindings introduced when the expression evaluates to `outcome` without compiling it,
    /// after `match.binding.exists` (as in javac) or for an unreachable expression.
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
            if let Some(ty) = local.binding_type()
                && !self.locals[scope..]
                    .iter()
                    .any(|(name, _)| *name == local.name)
            {
                self.push_local(&local.name, &ty);
                if local.erroneous_type {
                    self.mark_erroneous_local(self.locals.len() - 1);
                }
                if match_binding {
                    self.match_bindings.insert(self.locals.len() - 1);
                }
            }
        }
    }

    /// A clash leaves types intact, so type probes skip it.
    pub(super) fn match_binding_exists(&mut self, offset: usize) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        let error = "compiler.err.match.binding.exists".into();
        self.case_error(offset, BodyError::MethodDeclaration(error))
    }

    pub(super) fn record_case(
        &mut self,
        source: &Type,
        record: &RecordPattern,
        outer: usize,
    ) -> Result<(TypedPattern, Vec<usize>)> {
        self.record_match(source, record, outer, (None, None), false)
    }

    fn record_match(
        &mut self,
        source: &Type,
        record: &RecordPattern,
        outer: usize,
        (source_local, erased_operand): (Option<(usize, Type)>, Option<Type>),
        expression: bool,
    ) -> Result<(TypedPattern, Vec<usize>)> {
        let scope = self.locals.len();
        if expression {
            self.hoist_record(record, true);
        }
        let hoisted = self.hoisted_slot(hoisting::record_key(record)).is_some();
        let operand_temp = self.local_slots();
        // Without hoisting, synthetic records follow the bindings like javac 21's temporaries.
        let (bindings, records) = self.record_slots(record);
        let component_temp = operand_temp
            + if !hoisted {
                bindings + records
            } else if source_local.is_some() {
                0
            } else {
                source.width() as usize
            };
        let mut pattern = RecordMatch {
            source_local,
            operand_temp,
            component_temp,
            record_temp: (!hoisted).then_some(operand_temp + bindings),
            top: true,
            erased_operand,
            ..RecordMatch::default()
        };
        let shape = self.deconstruct(source, record, outer, &mut pattern)?;
        self.record_accessor_ranges(pattern.accessors, scope)?;
        Ok((shape, pattern.misses))
    }

    /// javac's `handleSwitch` for a record `case` label: the selector binds to the record's
    /// synthetic local and the unrolled guard tests the components. Returns the jumps taken when a
    /// component does not match.
    pub(super) fn record_case_label(
        &mut self,
        (slot, selector): (usize, &Type),
        record: &RecordPattern,
    ) -> Result<Vec<usize>> {
        let scope = self.locals.len();
        self.hoist_record(record, false);
        self.hoisted_slot(hoisting::record_key(record))
            .ok_or("record case without a hoisted slot")?;
        let temp = self.local_slots();
        let consumed = self.merged_prefix.take();
        let mut pattern = RecordMatch {
            operand_temp: temp,
            component_temp: temp,
            top: true,
            bound_input: consumed.is_some(),
            case_selector: consumed.is_none().then(|| (slot, selector.clone())),
            consumed: consumed.unwrap_or_default(),
            ..RecordMatch::default()
        };
        self.deconstruct(selector, record, record.span.start, &mut pattern)?;
        self.record_accessor_ranges(pattern.accessors, scope)?;
        Ok(pattern.misses)
    }

    /// Frames after wide conditional jumps include the synthetic local of a matched record.
    fn bind_wide_record(&mut self, slot: usize, ty: &Type) {
        if self.code.wide() {
            self.wide_records.push((slot, ty.clone()));
        }
    }

    /// Types of the components of a record pattern and its nested ones, by path.
    pub(super) fn record_component_types(
        &self,
        source: &Type,
        record: &RecordPattern,
    ) -> Result<HashMap<Vec<usize>, ComponentType>> {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let temp = probe.local_slots();
        let mut pattern = RecordMatch {
            operand_temp: temp,
            component_temp: temp,
            record_temp: Some(temp),
            top: true,
            component_types: Some(HashMap::default()),
            ..RecordMatch::default()
        };
        probe.code.default_value(source);
        probe.deconstruct(source, record, record.span.start, &mut pattern)?;
        Ok(pattern.component_types.unwrap_or_default())
    }

    pub(super) fn record_accessor_ranges(
        &mut self,
        accessors: Vec<(usize, usize)>,
        scope: usize,
    ) -> Result<()> {
        if accessors.is_empty() {
            return Ok(());
        }
        if let Some(ranges) = self
            .code
            .record_accessors
            .as_mut()
            .filter(|_| !self.before_super)
        {
            ranges.extend(accessors);
            Ok(())
        } else {
            self.record_handler(accessors, scope, true)
        }
    }

    pub(super) fn finish_record_region(&mut self, scope: usize, falls: bool) -> Result<()> {
        if let Some(ranges) = self.code.record_accessors.take()
            && !ranges.is_empty()
        {
            self.record_handler(ranges, scope, falls)?;
        }
        Ok(())
    }

    fn record_handler(
        &mut self,
        ranges: Vec<(usize, usize)>,
        scope: usize,
        falls: bool,
    ) -> Result<()> {
        let continuation = falls.then(|| self.code.jump(0xa7, 0));
        let throwable = "java/lang/Throwable";
        // Bindings matched since `scope` are unassigned where an accessor throws.
        let scope = scope.min(self.locals.len());
        let bound = self.locals.split_off(scope);
        let locals = self.frame_locals();
        self.locals.extend(bound);
        self.code.try_site = self.pool.pattern_site;
        self.code.handlers(
            ranges
                .into_iter()
                .map(|(start, end)| (start, end, throwable)),
            throwable,
            locals,
        );
        self.source_line(Some(self.pool.pattern_site));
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
        if let Some(jump) = continuation {
            self.land(jump)?;
        }
        Ok(())
    }

    /// javac's test of a `let` temporary (or the operand local) against a pattern type, leaving
    /// the narrowed value on the stack unless `discard`.
    fn narrow_pattern(
        &mut self,
        source: &Type,
        target: &Type,
        pattern: &mut RecordMatch,
        local: Option<(usize, Type)>,
        temp: usize,
        discard: bool,
    ) -> Result<()> {
        if self.primitive_tests_enabled() && (!source.reference() || !target.reference()) {
            let slot = temp;
            self.code.store(slot, source)?;
            let tmp = slot + source.width() as usize;
            let known = [&pattern.pending[..], &pattern.stored].concat();
            let misses = self.lower_type_test(slot, source, target, tmp, known)?;
            pattern.misses.extend(misses);
            self.source_line(Some(pattern.start));
            return self.primitive_binding_value(slot, source, target);
        }
        // The callers checked the cast. `source` can rule it out below an erroneous argument.
        if !source.reference() || !target.reference() {
            return Err(format!("incompatible pattern {target:?} for {source:?}"));
        }
        let name = target.class_name().ok_or("expected reference pattern")?;
        let erased = pattern.erased_operand.take();
        let source = erased.as_ref().unwrap_or(source);
        let (slot, source) = match local {
            Some(local) => local,
            None => {
                let slot = temp;
                self.code.store(slot, source)?;
                self.code.load(slot, source)?;
                (slot, source.clone())
            }
        };
        let source = &source;
        self.code.indexed(0xc1, self.pool.class(&name), 0);
        let miss = self.jump_if_within(0x99, -1, &[(slot, source)]);
        pattern.misses.push(miss);
        if discard {
            return Ok(());
        }
        self.source_line(Some(pattern.start));
        self.code.load(slot, source)?;
        if erased.is_none() && self.needless_checkcast(source, target)? {
            return Ok(());
        }
        self.checkcast(target)
    }

    /// Each record pattern has a separate javac scope for its bindings. `outer` is where javac
    /// reports a value incompatible with the pattern.
    fn deconstruct<'p>(
        &mut self,
        source: &Type,
        record: &'p RecordPattern,
        outer: usize,
        pattern: &mut RecordMatch,
    ) -> Result<TypedPattern> {
        self.scoped(self.locals.len(), |s| {
            let Some(input) = s.record_input(source, source, record, pattern)? else {
                return Ok(TypedPattern::binding(&Type::Null));
            };
            s.deconstruct_components(input, record, outer, pattern)
        })
    }

    /// Record type deconstructed by the pattern, or `None` after javac's error for `var(..)` or a
    /// non-record type.
    fn record_type<'t>(
        &mut self,
        declared: &'t RecordPatternType,
        offset: usize,
        open: usize,
    ) -> Result<Option<&'t Type>> {
        let invalid = match declared {
            RecordPatternType::Erroneous(name) => Some((*name).to_owned()),
            RecordPatternType::Named(ty) => {
                if !matches!(ty, Type::Array(..))
                    && let Some(name) = ty.class_name()
                {
                    let Some(class) = self.classes.find(&name)? else {
                        // A simple name's error falls at the cant.resolve position, where Log
                        // drops it.
                        if name.contains(['/', '$']) {
                            let printed = crate::diagnostics::TypePrinter::new(self.classes)
                                .print(&ty.erased());
                            self.record_type_error(Some(printed), offset, open)?;
                        }
                        return Ok(None);
                    };
                    if class.components.is_some() {
                        return Ok(Some(ty));
                    }
                }
                let name = if matches!(ty, Type::Array(..)) {
                    "Array".into()
                } else {
                    crate::diagnostics::TypePrinter::new(self.classes).print(&ty.erased())
                };
                Some(name)
            }
            RecordPatternType::Var => None,
        };
        self.record_type_error(invalid, offset, open)?;
        Ok(None)
    }

    fn record_type_error(
        &mut self,
        invalid: Option<String>,
        offset: usize,
        open: usize,
    ) -> Result<()> {
        if !self.probing_types {
            let raw = || match &invalid {
                Some(name) => format!("compiler.err.deconstruction.pattern.only.records: {name}"),
                None => "compiler.err.deconstruction.pattern.var.not.allowed".into(),
            };
            if self.diagnostics.is_some() {
                // After the errors of attributing the type.
                self.record_pattern_error(offset, open, raw())?;
            } else if self.pool.emitting {
                let message = match &invalid {
                    Some(name) => msg!("compiler.err.deconstruction.pattern.only.records", name),
                    None => msg!("compiler.err.deconstruction.pattern.var.not.allowed"),
                };
                self.classes.plain_attr_error(offset, message, raw);
            }
        }
        Ok(())
    }

    /// Bindings in an erroneous record pattern. javac gives `var` bindings type none and reports
    /// `cant.deref` on a member access.
    fn erroneous_bindings<'p>(
        &mut self,
        patterns: &'p [Pattern],
        pattern: &mut RecordMatch,
    ) -> Result<()> {
        for child in patterns {
            match child {
                Pattern::Record(record) => {
                    let source = record.ty.declared().unwrap_or(&Type::Null);
                    self.code.default_value(source);
                    self.deconstruct(source, record, record.span.start, pattern)?;
                }
                Pattern::Bind(local, _) if local.name != "_" => {
                    let ty = local
                        .binding_type()
                        .map(|t| t.into_owned())
                        .unwrap_or_else(|| Type::Object("java/lang/Object".into()));
                    self.check_binding(local)?;
                    self.code.default_value(&ty);
                    self.store_binding(local, &ty)?;
                    if local.ty.is_none() {
                        self.mark_none_local(self.locals.len() - 1);
                    }
                }
                Pattern::Bind(..) => {}
            }
        }
        Ok(())
    }

    /// `value` is the type on the stack, for a component the erasure of `source` or a supertype.
    fn record_input<'p>(
        &mut self,
        source: &Type,
        value: &Type,
        record: &'p RecordPattern,
        pattern: &mut RecordMatch,
    ) -> Result<Option<RecordInput<'a>>> {
        let offset = record.span.start;
        let bound = std::mem::take(&mut pattern.bound_input);
        let case_selector = pattern.case_selector.take();
        if let Some((slot, ty)) = &case_selector {
            self.source_line(Some(offset));
            self.code.load(*slot, ty)?;
        }
        let local = pattern.source_local.take();
        let top = std::mem::take(&mut pattern.top);
        let temp = if top {
            pattern.operand_temp
        } else {
            pattern.component_temp
        };
        let Some(declared) = self.record_type(&record.ty, offset, record.open)? else {
            self.discard(source);
            self.erroneous_bindings(&record.components, pattern)?;
            return Ok(None);
        };
        let owner = self.object(declared.clone())?;
        for component in owner.components.iter().flatten() {
            let unusable = if owner.binary_on_class_path {
                self.classes.missing_class_of(&component.ty)?
            } else {
                self.classes.bad_signature_type(&component.ty)?
            };
            if let Some(name) = unusable {
                self.case_error(offset, BodyError::BadClass(name))?;
            }
        }
        // The matched expression's type is captured.
        let captured = if top {
            types::capture_at(self.classes, source.clone(), CaptureSite::of(record))
        } else {
            source.clone()
        };
        let mut inferred = Type::Object(owner.name.clone().into());
        if matches!(declared, Type::Object(_))
            && let Type::Parameterized(name, params) = owner.declaration_type()
        {
            // javac infers the record's own type parameters too when the value mentions them.
            match infer::pattern_type(self.classes, owner, &captured) {
                Some(ty)
                    if owner.name == self.class.name
                        && source_bounds(source)
                            .iter()
                            .all(|bound| bound.class_name().as_deref() != Some(&owner.name))
                        && ty == owner.declaration_type() =>
                {
                    inferred = Type::Parameterized(name, vec![Type::Wildcard; params.len()]);
                }
                Some(ty) => inferred = ty,
                // javac goes on with the raw type.
                None => {
                    self.pattern_error(offset, "compiler.err.pattern.type.cannot.infer".into())?;
                }
            }
        }
        let target = if matches!(declared, Type::Object(_)) {
            &inferred
        } else {
            declared
        };
        // Like javac, report an incompatible value after component errors.
        let unchecked = !unbounded(self.classes, target)?;
        let mismatch = self.pattern_cast_error(&captured, target, unchecked)?;
        let slot = match (
            self.hoisted_slot(hoisting::record_key(record)),
            &mut pattern.record_temp,
        ) {
            (Some(slot), _) => slot,
            (None, Some(next)) => {
                *next += 1;
                *next - 1
            }
            (None, None) => return Err("record pattern without a slot".into()),
        };
        if bound {
            // An enclosing merged switch bound the record.
        } else if mismatch.is_none() && case_selector.is_some() {
            self.cast_case_selector(source, target)?;
            self.code.store(slot, target)?;
            self.bind_wide_record(slot, target);
        } else if mismatch.is_none() {
            pattern.start = offset;
            self.narrow_pattern(value, target, pattern, local, temp, false)?;
            self.code.store(slot, target)?;
            self.bind_wide_record(slot, target);
        } else {
            self.discard(source);
            self.code.op(0x01, 1);
            self.code.store(slot, target)?;
        }
        pattern.stored.push((slot, target.clone()));
        Ok(Some(RecordInput {
            owner,
            ty: target.clone(),
            slot,
            mismatch,
        }))
    }

    fn deconstruct_components<'p>(
        &mut self,
        input: RecordInput<'a>,
        record: &'p RecordPattern,
        outer: usize,
        pattern: &mut RecordMatch,
    ) -> Result<TypedPattern> {
        let patterns = &record.components;
        let owner = input.owner;
        let target = &input.ty;
        let components = owner.components.as_deref().expect("validated record");
        let mut accessors = Vec::with_capacity(components.len());
        // javac types the components from the captured record type, projected upwards.
        let site = CaptureSite::part(record, 1);
        let captured = types::capture_at(self.classes, implied_bounds(self.classes, target)?, site);
        let raw = matches!(target, Type::Object(_)) && owner.declaration_type() != *target
            || unreported_error_bound(self.classes, &captured);
        for component in components {
            let descriptor = format!("(){}", component.ty.descriptor());
            let accessor = owner
                .methods
                .iter()
                .find(|m| m.name == component.name && m.descriptor() == descriptor)
                .ok_or_else(|| format!("missing record accessor {}", component.name))?;
            if raw {
                let ty = component.ty.erased();
                let types = ComponentType {
                    erased: ty.clone(),
                    value: ty.clone(),
                    inferred: ty.clone(),
                };
                accessors.push((component, descriptor, ty.clone(), types, ty));
                continue;
            }
            let ty = generics::method_types(self.classes, owner, Some(&captured), accessor)?
                .map(|(_, result)| result.read_type())
                .map(|result| types::upward(self.classes, result))
                .unwrap_or_else(|| component.ty.erased());
            // javac's `Flow` takes them from the uncaptured type, where a wildcard argument
            // stands for its own upper bound.
            let plain = generics::method_types(self.classes, owner, Some(target), accessor)?;
            let erased = match &plain {
                Some((_, result)) if !unbounded_argument(result) => result.erased(),
                _ => component.ty.erased(),
            };
            let accessed = component.ty.erased();
            // javac's `convert` casts unless the accessor's type is already a subtype.
            let subtype = accessed == erased || types::assignable(self.classes, &accessed, &erased)?;
            let types = ComponentType {
                value: if subtype { accessed } else { erased.clone() },
                erased,
                inferred: ty.erased(),
            };
            let column = match plain {
                Some((_, Type::Super(_) | Type::Wildcard)) | None => ty.clone(),
                Some((_, result)) => result.read_type(),
            };
            accessors.push((component, descriptor, ty, types, column));
        }
        let pending = pattern.pending.len();
        let mut nested = Vec::new();
        let mut children = Vec::with_capacity(patterns.len());
        for (index, ((component, descriptor, ty, types, column), child)) in
            accessors.iter().zip(patterns).enumerate()
        {
            pattern.path.push(index);
            if let Some(collected) = &mut pattern.component_types {
                collected.insert(pattern.path.clone(), types.clone());
            }
            let consumed = pattern.consumed.contains(&pattern.path);
            if !consumed {
                self.source_line(Some(record.span.start));
                self.code.load(input.slot, target)?;
                let start = self.code.position();
                self.code.indexed(
                    0xb6,
                    self.pool.method(&owner.name, &component.name, descriptor),
                    ty.width() - 1,
                );
                pattern.accessors.push((start, self.code.position()));
                if types.value.descriptor() != component.ty.descriptor() {
                    self.checkcast(&types.value)?;
                }
            }
            let branch = match child {
                Pattern::Bind(local, _) if consumed => {
                    // The merged switch's label stored the binding.
                    let binding = local.binding_type();
                    let target = binding.as_deref().unwrap_or(ty).clone();
                    if let Some(slot) = self.hoisted_slot(local.name_offset)
                        && local.name != "_"
                    {
                        self.pending_alias = Some(slot);
                        self.push_declared_local(local, &target, true);
                        self.match_bindings.insert(self.locals.len() - 1);
                    }
                    TypedPattern::binding(&target)
                }
                Pattern::Record(record) => {
                    pattern.bound_input = consumed;
                    self.scoped(self.locals.len(), |s| {
                        let Some(head) = s.record_input(ty, &types.value, record, pattern)? else {
                            return Ok(TypedPattern::binding(&Type::Null));
                        };
                        // Attribute in source order, but run nested accessors after this record's direct tests.
                        let defer = !nested.is_empty() || children.len() + 1 < patterns.len();
                        if !defer {
                            return s.deconstruct_components(
                                head,
                                record,
                                record.span.start,
                                pattern,
                            );
                        }
                        let mut fragment = RecordFragment::default();
                        fragment.code.use_wide_jumps(s.code.wide());
                        fragment.swap(&mut s.code, pattern);
                        let shape =
                            s.deconstruct_components(head, record, record.span.start, pattern);
                        fragment.swap(&mut s.code, pattern);
                        let slots = fragment.stored.iter().map(|&(at, _)| (at, Type::Wildcard));
                        pattern.pending.extend(slots);
                        nested.push(fragment);
                        shape
                    })?
                }
                Pattern::Bind(local, at) => {
                    let binding = local.binding_type();
                    let target = binding.as_deref().unwrap_or(ty);
                    let unnamed = local.name == "_";
                    // javac 22+ parses a lone `_` as an any pattern.
                    let any = local.any_pattern(self.classes.compiler_level);
                    let mut on_stack = true;
                    if local.erroneous_type
                        || !self.classes.resolved_type(target)?
                        || target != ty && matches!(ty, Type::Error(_))
                    {
                        // javac already reported the type. Its error type matches anything.
                        self.discard(ty);
                        self.code.default_value(target);
                    } else if *target != Type::Null
                        && !self.accepts_component(ty, types, target, any)?
                    {
                        let primitive = self.classes.compiler_level >= 23
                            && (!ty.reference() || !target.reference());
                        if let Some(error) = self.pattern_cast_error(ty, target, true)? {
                            self.pattern_error(*at, error)?;
                            self.discard(ty);
                            self.code.default_value(target);
                        } else {
                            if primitive {
                                self.check_primitive_pattern_feature(*at, false);
                            }
                            if primitive && !self.primitive_tests_enabled() {
                                self.discard(ty);
                                self.code.default_value(target);
                            } else {
                                let discard = unnamed && !primitive;
                                let temp = pattern.component_temp;
                                let value = &types.value;
                                pattern.start = local.type_offset;
                                self.narrow_pattern(value, target, pattern, None, temp, discard)?;
                                on_stack = !discard;
                            }
                        }
                    } else {
                        // javac's `let` temporary for a component its pattern accepts.
                        let temp = pattern.component_temp;
                        self.code.store(temp, &types.value)?;
                        if self.classes.compiler_level >= 23 && !ty.reference() && !any {
                            // javac 25 Lower: `let tmp = temp; true` for an exact primitive test.
                            self.code.load(temp, ty)?;
                            self.code.store(temp + ty.width() as usize, ty)?;
                            self.code.op(0x04, 1);
                            let miss = self.jump_if_within(0x99, -1, &[(temp, ty)]);
                            pattern.misses.push(miss);
                        }
                        if !unnamed {
                            self.source_line(Some(local.type_offset));
                            self.code.load(temp, &types.value)?;
                        }
                        on_stack = !unnamed;
                    }
                    if unnamed {
                        if on_stack {
                            self.code.op(
                                if target.width() == 2 { 0x58 } else { 0x57 },
                                -target.width(),
                            );
                        }
                    } else {
                        if binding.is_some() {
                            let site = TypeUseSite::At(local.name_offset);
                            self.check_declared_type(target, Some(site))?;
                        }
                        self.check_binding(local)?;
                        self.store_binding(local, target)?;
                        if let Some((_, slot)) = self.declared_bindings.get(&local.name_offset) {
                            pattern.stored.push((*slot, target.clone()));
                        }
                    }
                    TypedPattern::binding(target)
                }
            };
            let column = self.covered_column(owner, &record.ty, &component.ty, column);
            children.push((column, branch));
            pattern.path.pop();
        }
        for fragment in nested {
            fragment.append(&mut self.code, pattern)?;
        }
        pattern.pending.truncate(pending);
        if patterns.len() > components.len() {
            let scope = self.locals.len();
            for extra in &patterns[components.len()..] {
                self.erroneous_bindings(std::slice::from_ref(extra), pattern)?;
                self.truncate_locals(scope);
            }
        }
        let wrong_count = components.len() != patterns.len();
        if wrong_count && (self.classes.source_level >= 21 || self.classes.compiler_level < 22) {
            let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
            let expected: Vec<_> = accessors
                .iter()
                .map(|(_, _, ty, ..)| printer.print(ty))
                .collect();
            let actual: Vec<_> = patterns
                .iter()
                .enumerate()
                .map(|(i, child)| match child {
                    Pattern::Bind(local, _) if local.ty.is_some() => {
                        printer.print(local.ty.as_ref().unwrap())
                    }
                    Pattern::Record(record) if matches!(record.ty, RecordPatternType::Named(_)) => {
                        let RecordPatternType::Named(ty) = &record.ty else {
                            unreachable!()
                        };
                        printer.print(ty)
                    }
                    Pattern::Bind(..) if i < accessors.len() => printer.print(&accessors[i].2),
                    Pattern::Bind(local, _)
                        if self.classes.compiler_level >= 22 && is_error_name(&local.name) =>
                    {
                        "<any>".into()
                    }
                    _ => "compiler.misc.type.none".into(),
                })
                .collect();
            let error = format!(
                "compiler.err.incorrect.number.of.nested.patterns: {}, {}",
                expected.join(","),
                actual.join(",")
            );
            self.record_pattern_error(record.span.start, record.span.end, error)?;
        }
        if let RecordPatternType::Named(declared) = &record.ty {
            let site = TypeUseSite::At(record.open);
            self.check_declared_type(declared, Some(site))?;
        }
        if let Some(error) = input.mismatch {
            self.record_pattern_error(outer, record.span.end, error)?;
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

    /// Whether a component matches a type pattern without a test, null included.
    fn accepts_component(
        &self,
        ty: &Type,
        types: &ComponentType,
        target: &Type,
        any: bool,
    ) -> Result<bool> {
        if !ty.reference() || !target.reference() {
            return Ok(ty == target);
        }
        let value = if any {
            // javac 23+ still tests an any pattern that the value's static type does not fit.
            if self.classes.compiler_level < 23 {
                return Ok(true);
            }
            &types.value
        } else {
            &types.erased
        };
        Ok((ty == target || types::assignable(self.classes, ty, target)?)
            && types::assignable(self.classes, value, &target.erased())?)
    }

    /// The value of a component declared with type `declared` and read with type `ty`. An explicit
    /// wildcard argument stays a wildcard, which javac covers through its erased bound.
    fn covered_column(
        &self,
        owner: &Class,
        record: &RecordPatternType,
        declared: &Type,
        ty: &Type,
    ) -> Column {
        let wildcard = if let Type::Variable(name, _) = declared
            && let Some(Type::Parameterized(_, args)) = record.declared()
            && let Type::Parameterized(_, formals) = owner.declaration_type()
        {
            let named = |f: &Type| matches!(f, Type::Variable(n, _) if n == name);
            let argument = formals.iter().position(named).and_then(|i| args.get(i));
            argument.filter(|a| matches!(a, Type::Wildcard | Type::Extends(_) | Type::Super(_)))
        } else {
            None
        };
        Column {
            ty: match wildcard {
                Some(Type::Extends(bound)) => bound.as_ref().clone(),
                _ => ty.clone(),
            },
            erased: wildcard.is_some() || self.classes.compiler_level < 23,
        }
    }

    /// javac's `checkCastablePattern` error when a value of type `from` cannot be tested against a
    /// pattern of type `to`.
    pub(super) fn pattern_cast_error(
        &self,
        from: &Type,
        to: &Type,
        unchecked: bool,
    ) -> Result<Option<String>> {
        // javac already reported the unresolved type. The error type can be tested against
        // anything.
        if matches!(from, Type::Error(_))
            || !self.classes.resolved_type(from)?
            || !self.classes.resolved_type(to)?
        {
            return Ok(None);
        }
        let castable = match (from.reference(), to.reference()) {
            (true, true) => types::reference_cast(self.classes, from, to)?,
            (false, false) => (*from == Type::Boolean) == (*to == Type::Boolean),
            (false, true) => self.convertible(from, to, true)?,
            (true, false) => {
                self.convertible(from, to, true)?
                    || match types::wrapper(to) {
                        Some((class, _)) => types::assignable(
                            self.classes,
                            &Type::Object(class.into()),
                            from.member_lookup_bound(),
                        )?,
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
        } else if self.classes.compiler_level < 23
            && (!from.reference() || !to.reference())
            && from != to
        {
            Some(format!(
                "compiler.err.prob.found.req: (compiler.misc.not.applicable.types: {from_name}, {to_name})"
            ))
        } else if unchecked && {
            // javac's `isCastable` converts a primitive by boxing first.
            let boxed = match types::wrapper(from) {
                Some((class, _)) if to.reference() => Type::Object(class.into()),
                _ => from.clone(),
            };
            conversions::unchecked_cast(self, &boxed, to)?
        } {
            Some(format!(
                "compiler.err.instanceof.reifiable.not.safe: {from_name}, {to_name}"
            ))
        } else {
            None
        })
    }

    /// javac gives this type pattern an error type for a primitive (`type.found.req` before Java
    /// 23) or an already reported unresolved type. Evaluate the value and skip the test.
    pub(super) fn erroneous_type_pattern(
        &mut self,
        value: &Expr,
        site: PatternSite,
        local: &LocalDecl,
    ) -> Result<bool> {
        let ty = local.ty.as_ref().ok_or("expected a type pattern")?;
        let primitive = !ty.reference();
        if !local.erroneous_type
            && (!primitive || self.primitive_tests_enabled())
            && self.classes.resolved_type(ty)?
        {
            return Ok(false);
        }
        let source = self.expr(value)?;
        if let PatternSite::Instanceof(site) = site
            && !source.reference()
        {
            self.primitive_pattern_error(site.value, BodyError::TypeTestOperand(source.clone()))?;
        }
        self.discard(&source);
        // javac attributes the binding before checking the type.
        self.check_binding(local)?;
        if primitive {
            self.primitive_pattern_error(
                site.positions().target,
                BodyError::PrimitivePatternTarget(ty.clone()),
            )?;
            if let PatternSite::Instanceof(site) = site
                && self.classes.compiler_level >= 23
                && self.classes.source_level < 21
                && !source.reference()
                && source != Type::Void
                && types::assignable(self.classes, &source, ty)?
            {
                self.legacy_pattern_feature(
                    2,
                    "unconditional.patterns.in.instanceof",
                    21,
                    site.operator,
                )?;
            }
        }
        Ok(true)
    }

    fn record_pattern_error(&mut self, offset: usize, end: usize, message: String) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        self.case_error(offset, BodyError::RecordPattern { message, end })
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
        let selector = Column {
            ty: types::capture_at(classes, selector.clone(), CaptureSite::None),
            erased: false,
        };
        covers_rows(classes, &[selector], &rows, &mut Sealed::default())
    }

    /// The first class that javac's `Flow.exhausts` fails to load when it climbs from the patterns
    /// to the sealed types they cover.
    pub fn bad_supertype(
        classes: &Classes<'_>,
        selector: &Type,
        patterns: &[Self],
    ) -> Result<Option<String>> {
        // Since javac 25 the climb goes on from the type of the selector.
        Self::climb(classes, selector, patterns, classes.compiler_level >= 25)
    }

    fn climb(
        classes: &Classes<'_>,
        selector: &Type,
        patterns: &[Self],
        beyond: bool,
    ) -> Result<Option<String>> {
        let bounds = source_bounds(selector);
        let ends = |name: &str| {
            !beyond && bounds.iter().any(|b| b.declared_name() == Some(name))
        };
        let mut pending = Vec::new();
        for pattern in patterns {
            for (column, nested) in pattern.components.iter().flatten() {
                let nested = std::slice::from_ref(nested);
                if let Some(bad) = Self::climb(classes, &column.ty, nested, false)? {
                    return Ok(Some(bad));
                }
            }
            let name = pattern.ty.declared_name();
            pending.extend(name.filter(|n| pattern.components.is_none() || !ends(n)));
        }
        let mut seen = HashSet::default();
        while let Some(name) = pending.pop() {
            let Some(class) = classes.find(name)?.filter(|_| seen.insert(name)) else {
                continue;
            };
            for parent in class.parent.iter().chain(&class.interfaces) {
                let Some(class) = classes.find(parent)? else {
                    continue;
                };
                if classes.is_bad_class(parent) {
                    return Ok(Some(parent.clone()));
                }
                if class.flags & ABSTRACT != 0
                    && matches!(class.sealing, Sealing::Sealed(_))
                    && !ends(parent)
                {
                    for bound in bounds.iter().filter_map(Type::declared_name) {
                        if classes.is_subtype(parent, bound)? {
                            pending.push(parent);
                            break;
                        }
                    }
                }
            }
        }
        Ok(None)
    }
}

type PatternRow<'a> = Vec<Option<&'a TypedPattern>>;

/// The sealed classes being expanded, and the selector type their permitted subtypes must fit.
#[derive(Default)]
struct Sealed {
    path: Vec<String>,
    selector: Option<Type>,
}

fn covers_rows(
    classes: &Classes<'_>,
    columns: &[Column],
    rows: &[PatternRow<'_>],
    sealed: &mut Sealed,
) -> Result<bool> {
    if rows.is_empty() {
        return Ok(false);
    }
    let Some(first) = columns.first() else {
        return Ok(true);
    };
    // Like javac's `Flow.components`, a variable or intersection is covered when one of its bounds
    // is. Permitted subtypes must still be castable to the whole type.
    if matches!(
        first.ty,
        Type::Variable(..) | Type::Capture(_) | Type::Intersection(_)
    ) {
        let bounds = source_bounds(&first.ty);
        let mut specialized = columns.to_vec();
        for i in 0..if first.erased { 1 } else { bounds.len() } {
            let mut rotated = bounds.clone();
            rotated.rotate_left(i);
            specialized[0].ty = if rotated.len() == 1 {
                rotated.pop().unwrap()
            } else {
                Type::Intersection(rotated)
            };
            if !first.erased {
                sealed.selector = Some(first.ty.clone());
            }
            if covers_columns(classes, &specialized, rows, sealed)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    covers_columns(classes, columns, rows, sealed)
}

fn covers_columns(
    classes: &Classes<'_>,
    columns: &[Column],
    rows: &[PatternRow<'_>],
    sealed: &mut Sealed,
) -> Result<bool> {
    let Some((first, rest)) = columns.split_first() else {
        return Ok(true);
    };
    let first = &first.ty;
    let erased = first.erased();
    let unboxed = types::unboxed(&erased);
    let mut wildcards = Vec::new();
    let mut records = Vec::new();
    for row in rows {
        match row[0] {
            None => wildcards.push(row[1..].to_vec()),
            Some(p)
                if p.components.is_none()
                    && primitive_tests::unconditionally_exact(
                        classes,
                        if p.ty.reference() {
                            &erased
                        } else {
                            unboxed.as_ref().unwrap_or(&erased)
                        },
                        &p.ty,
                    )? =>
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
    if !wildcards.is_empty() && covers_rows(classes, rest, &wildcards, &mut Sealed::default())? {
        return Ok(true);
    }
    if wildcards.len() == rows.len() {
        return Ok(false);
    }
    if let Some((fields, _)) = records.first() {
        let mut columns: Vec<_> = fields.iter().map(|(column, _)| column.clone()).collect();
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
        return covers_rows(classes, &columns, &expanded, &mut Sealed::default());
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
    if sealed.path.iter().any(|name| name == owner) {
        return Err("cyclic sealed hierarchy".into());
    }
    // javac's `Flow.reduceBindingPatterns` tests every permitted subtype, nested ones too,
    // against the selector: it counts when a parameterization of it can be cast from that type.
    let selector = sealed.selector.get_or_insert_with(|| first.clone()).clone();
    sealed.path.push(owner.into());
    let mut specialized = columns.to_vec();
    let mut exhaustive = true;
    let mut possible = false;
    for child in children {
        let subclass = classes.get(child)?;
        let instance = types::instance_type(classes, subclass)?;
        let ty = if matches!(instance, Type::Parameterized(..) | Type::Member(..)) {
            match infer::pattern_type(classes, subclass, &selector) {
                Some(ty) => ty,
                None => continue,
            }
        } else {
            Type::Object(subclass.name.clone().into())
        };
        if !types::reference_cast(classes, &selector, &ty)? {
            continue;
        }
        possible = true;
        specialized[0].ty = ty;
        if !covers_rows(classes, &specialized, rows, sealed)? {
            exhaustive = false;
            break;
        }
    }
    sealed.path.pop();
    // Without any subtype that counts, the type is covered by a pattern below it, from which javac
    // climbs to it. As a permitted subtype it also is by one that shares a subtype with it.
    if !possible {
        exhaustive = false;
        for name in rows.iter().filter_map(|row| row[0]?.ty.declared_name()) {
            exhaustive |= classes.is_subtype(name, owner)?
                || !sealed.path.is_empty() && shares_subtype(classes, name, owner)?;
        }
    }
    if sealed.path.is_empty() {
        sealed.selector = None;
    }
    Ok(exhaustive)
}

/// Whether a subtype that the sealed type `pattern` permits, nested ones too, is below `owner`.
fn shares_subtype(classes: &Classes<'_>, pattern: &str, owner: &str) -> Result<bool> {
    let mut pending = vec![pattern];
    let mut seen = HashSet::default();
    while let Some(name) = pending.pop() {
        let class = classes.get(name)?;
        let Sealing::Sealed(children) = &class.sealing else {
            continue;
        };
        for child in children.iter().filter(|_| class.flags & ABSTRACT != 0) {
            if classes.is_subtype(child, owner)? {
                return Ok(true);
            }
            if seen.insert(child) {
                pending.push(child);
            }
        }
    }
    Ok(false)
}

/// Whether a component's member type is a type argument without an upper bound, or an array of one.
/// javac's erasure then takes the type parameter's bound.
fn unbounded_argument(ty: &Type) -> bool {
    match ty {
        Type::Super(_) | Type::Wildcard => true,
        Type::Array(element, _) => unbounded_argument(element),
        _ => false,
    }
}

/// `ty` with every wildcard argument that its parameter's bound implies made unbounded.
fn implied_bounds(classes: &Classes<'_>, ty: &Type) -> Result<Type> {
    let mut ty = ty.clone();
    if let Type::Parameterized(name, args) = &mut ty
        && let Type::Parameterized(_, formals) = classes.get(name)?.declaration_type()
    {
        for (arg, formal) in args.iter_mut().zip(&formals) {
            if let (Type::Extends(bound), Type::Variable(_, declared)) = (&*arg, formal) {
                let declared = types::upper_bound(&declared.resolved(), formal);
                if types::assignable(classes, &declared, bound)? {
                    *arg = Type::Wildcard;
                }
            }
        }
    }
    Ok(ty)
}

/// javac's `isUnbounded`: each type argument is a wildcard that the parameter's bound implies.
fn unbounded(classes: &Classes<'_>, ty: &Type) -> Result<bool> {
    Ok(match implied_bounds(classes, ty)? {
        Type::Parameterized(_, args) => args.iter().all(|arg| *arg == Type::Wildcard),
        _ => false,
    })
}

/// Whether the captured type `ty` has an error bound although its arguments pass the bounds check,
/// which reports every other one.
fn unreported_error_bound(classes: &Classes<'_>, ty: &Type) -> bool {
    let Type::Parameterized(name, args) = ty else {
        return false;
    };
    let erroneous =
        |arg: &Type| matches!(arg, Type::Capture(c) if matches!(c.upper, Type::Error(_)));
    let written = |arg: &Type| match arg {
        Type::Capture(c) => c.wildcard.clone(),
        arg => arg.clone(),
    };
    args.iter().any(erroneous)
        && check_type(
            &Type::Parameterized(name.clone(), args.iter().map(written).collect()),
            classes,
        )
        .is_ok()
}

/// Bounds on a pattern's source type. Variables and captures contribute their upper bounds.
fn source_bounds(source: &Type) -> Vec<Type> {
    match source {
        Type::Variable(_, bound) => source_bounds(&bound.resolved()),
        Type::Capture(c) => source_bounds(&c.upper),
        Type::Intersection(bounds) => bounds.iter().flat_map(source_bounds).collect(),
        // A `? super` argument contributes no upper bound for the component.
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
