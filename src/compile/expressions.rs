//! Expression code generation.

use super::*;

impl<'a, 'p> Context<'a, 'p> {
    pub(super) fn unfolded_expr(&mut self, expr: &Expr) -> Result<Type> {
        match expr {
            Expr::TemplateProcessor { receiver, .. } => self.template_processor(receiver),
            Expr::TemplateLiteral(fragments, values) => self.template_literal(fragments, values),
            Expr::Anonymous(name, args) => self.new_anonymous(name, args, None, None),
            Expr::MemberNew(base, new) => self.member_new(base, new, None, CaptureSite::of(expr)),
            Expr::Index(base, index, site) => {
                if let Some((element, array)) = self.array_index(base, index, *site)? {
                    self.code.array_load(&element);
                    if let Type::Array(read, _) = array {
                        self.code.set_read_type(*read);
                    }
                    Ok(element)
                } else {
                    self.failed_value_site = Some(*site);
                    self.code.default_value(&Type::Null);
                    Ok(Type::Error(None))
                }
            }
            Expr::NewArray(ty, lengths, annotations) => {
                self.new_array_expr(ty, lengths, annotations)
            }
            Expr::Switch(s) => self.switch_value(s, YieldContext::Standalone),
            Expr::ArrayInit(ty, values, annotations, offset, _, starts) => {
                self.array_init(ty, values, annotations, *offset, starts)
            }
            Expr::ClassLiteral(ty, _) => self.class_literal(ty),
            Expr::ReferenceCast(ty, value, site, annotations) => {
                let ty = self.reference_cast_expr(ty, value, site, annotations)?;
                // The cast of a constant arm that Lower keeps is no constant itself.
                self.code.forget_constant_push();
                Ok(ty)
            }
            Expr::EnumNew(args) => self.construct(&self.class.name, args, true, None, None, None),
            Expr::Boolean(v) => {
                self.code.integer(i32::from(*v), self.pool);
                Ok(Type::Boolean)
            }
            Expr::Float(v) => {
                self.code.float(*v, self.pool);
                Ok(Type::Float)
            }
            Expr::Double(v) => {
                self.code.double(*v, self.pool);
                Ok(Type::Double)
            }
            Expr::Long(value) => {
                self.code.long(*value, self.pool);
                Ok(Type::Long)
            }
            Expr::Char(value) => {
                self.code.integer(i32::from(*value), self.pool);
                Ok(Type::Char)
            }
            Expr::Int(value) => {
                self.code.integer(*value, self.pool);
                Ok(Type::Int)
            }
            Expr::String(value) => {
                self.emit_string(value);
                Ok(Type::Object("java/lang/String".into()))
            }
            Expr::Super(..) => Err("super requires member access".into()),
            Expr::ConstructorInvocation(receiver, args) => {
                let qualifier = match receiver {
                    ConstructorReceiver::Super(base) => base.as_deref(),
                    ConstructorReceiver::This => None,
                };
                self.misplaced_constructor(
                    args,
                    matches!(receiver, ConstructorReceiver::This),
                    qualifier,
                )?;
                Ok(Type::Void)
            }
            Expr::This(offset) => {
                if self.before_super {
                    self.case_error(*offset, BodyError::BeforeConstructor("this".into()))?;
                } else if self.lexical_method.flags & STATIC != 0 {
                    self.non_static_variable("this", Some(*offset))?;
                } else {
                    return self.load_this();
                }
                self.code.op(0x01, 1);
                self.lexical_instance_type(self.class)
            }
            Expr::EnclosingThis(name, offset) => self.enclosing_this(name, *offset),
            Expr::Name(name, _)
            | Expr::ScopedName(name, ..)
            | Expr::StaticTypeVariable(name, _) => self.name_expr(expr, name),
            Expr::TypeQualifier(..) => Err("type qualifier requires a method reference".into()),
            Expr::Field(base, name, _) => self.read_field(Some(base), name, expr.member_offset()),
            Expr::Null => {
                self.code.op(0x01, 1);
                Ok(Type::Null)
            }
            Expr::InvalidWrite(target, rhs, write) => self.invalid_write(target, rhs, write),
            Expr::Erroneous(offset, operands, _) => {
                self.diagnose_argument_expressions(operands, false);
                self.failed_value_site = Some(*offset);
                self.code.op(0x01, 1);
                Ok(Type::Error(None))
            }
            Expr::Misplaced(value, _) => self.unfolded_expr(value),
            Expr::New(owner, args, diamond, annotations) => {
                self.new_object(owner, args, diamond.then_some(&Type::Wildcard), annotations)
            }
            Expr::Call(receiver, name, args, types, offset) => self.target_call(
                receiver.as_deref(),
                name,
                args,
                types.as_deref(),
                *offset,
                CallContext::Infer,
            ),
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => {
                self.standalone_functional(expr)
            }
            Expr::Conditional(c, y, n, offsets) => {
                self.conditional_value(c, y, n, Some(offsets), ConditionalContext::Standalone)
            }
            Expr::Compound(place, op, rhs, site) => self.compound(place, *op, rhs, *site, false),
            Expr::Increment(place, up, prefix, offset) => {
                self.increment(place, *up, *prefix, *offset, false)
            }
            Expr::Assign(lhs, rhs, site) => self.assignment(lhs, rhs, Some(*site)),
            Expr::InstanceOf(value, ty, annotations, site) => {
                if let Some(source) = self.type_test_operand(value, ty, None, *site)? {
                    return self.erased_test_value(&source, ty);
                }
                if !ty.reference() {
                    self.code.op(0x57, -1);
                    self.code.op(0x03, 1);
                    return Ok(Type::Boolean);
                }
                let name = ty.class_name().ok_or("invalid instanceof type")?;
                self.instruction_annotations(annotations)?;
                self.code.indexed(0xc1, self.pool.class(&name), 0);
                Ok(Type::Boolean)
            }
            Expr::Matches(value, Pattern::Bind(local, _), _) if local.name != "_" => {
                let ty = self.boolean_value(expr)?;
                // The scope of javac's temporary for `value` ends here.
                if !matches!(&**value, Expr::Name(name, _) if self.slot(name).is_some()) {
                    self.code.resolve_pending();
                }
                Ok(ty)
            }
            Expr::Matches(value, Pattern::Bind(local, _), site) => {
                let ty = local.ty.as_ref().ok_or("expected a type pattern")?;
                if self.erroneous_type_pattern(value, PatternSite::Instanceof(*site), local)? {
                    self.code.op(0x03, 1);
                    return Ok(Type::Boolean);
                }
                if let Some(source) = self.type_test_operand(value, ty, Some(local), *site)? {
                    return self.erased_test_value(&source, ty);
                }
                let class = ty.class_name().ok_or("pattern requires a reference type")?;
                self.code.indexed(0xc1, self.pool.class(&class), 0);
                Ok(Type::Boolean)
            }
            // javac's Lower keeps only the right operand after a constant that does not decide.
            Expr::And(a, b, site) | Expr::Or(a, b, site)
                if self.lowered_condition(a, Some(site.left))? == Some(matches!(expr, Expr::And(..)))
                    && self.condition_operand(a).is_none_or(|t| operators::boolean(&t))
                    && self
                        .probe_value_type(b)
                        .is_some_and(|t| operators::boolean(&t)) =>
            {
                let short_value = matches!(expr, Expr::Or(..));
                let scope = self.locals.len();
                if self.classes.compiler_level <= 21 && !self.probing_types && self.pool.emitting {
                    self.omit_dead_operand(a);
                }
                let skipped = self.pruned_branch(true, |s| {
                    s.operand_condition = true;
                    s.condition_jumps(a, short_value)
                })?;
                let (ty, mut no) =
                    self.scoped(scope, |s| s.value_outcomes(b, |s| s.target_expr(b, &Type::Boolean)))?;
                if short_value {
                    self.finals.merge(skipped.taken);
                } else {
                    no.merge(skipped.taken);
                }
                self.logical_binding_clashes(a, b, *site)?;
                self.truncate_locals(scope);
                match self.false_outcome(expr) {
                    Some(outcome) => *outcome = Some(no),
                    None => self.finals.merge(no),
                }
                self.convert_value(&ty, &Type::Boolean, b, None)?;
                Ok(Type::Boolean)
            }
            Expr::Compare(..) | Expr::And(..) | Expr::Or(..) | Expr::Matches(..) => {
                self.boolean_value(expr)
            }
            Expr::Unary(UnaryOp::Not, operand, _)
                if matches!(
                    operand.without_negations(),
                    Expr::Compare(..)
                        | Expr::And(..)
                        | Expr::Or(..)
                        | Expr::Matches(..)
                        | Expr::Switch(..)
                        | Expr::Conditional(..)
                ) =>
            {
                self.boolean_value(expr)
            }
            Expr::Unary(op, value, site) => self.unary_value(*op, value, *site),
            Expr::Binary(lhs, BinaryOp::Add, rhs, site) => self.add(lhs, rhs, *site),
            Expr::Binary(lhs, op, rhs, site) => {
                let left = self.expr(lhs)?;
                self.start_value(&left, None, lhs, Some(site.left));
                self.binary_value(left, *op, rhs, *site, false)
            }
        }
    }

    fn template_processor(&mut self, receiver: &Expr) -> Result<Type> {
        let actual = self.materialized_expr(receiver)?;
        match types::as_super(self.classes, &actual, "java/lang/StringTemplate$Processor")? {
            Some(ty @ Type::Parameterized(..)) => Ok(ty),
            Some(_) => Err("template processor type cannot be raw".into()),
            None => {
                Err("template processor must implement java.lang.StringTemplate.Processor".into())
            }
        }
    }

    fn new_array_expr(
        &mut self,
        ty: &Type,
        lengths: &[LocatedExpr],
        annotations: &[Annotation],
    ) -> Result<Type> {
        self.code.annotate_instruction(
            annotations,
            self.pool,
            AnnotationScope::new(self.class, self.method.flags),
            self.classes,
        )?;
        check_type(ty, self.classes)?;
        // A switch expression with `try` in a later length stashes the held lengths itself.
        let stacked = lengths.iter().skip(1).any(|n| n.expr.branches());
        for (i, length) in lengths.iter().enumerate() {
            if stacked && i > 0 {
                self.code.hold_below(vec![Held::Value(Type::Int); i])?;
            }
            let value = self.checking_operand(|s| s.located_assignment(length, &Type::Int));
            if stacked && i > 0 {
                self.code.release(i);
            }
            value?;
        }
        self.code
            .allocate_array(&ty.descriptor(), lengths.len(), self.pool)?;
        Ok(ty.clone())
    }

    fn array_init(
        &mut self,
        ty: &Type,
        values: &[Expr],
        annotations: &[Annotation],
        offset: usize,
        starts: &[usize],
    ) -> Result<Type> {
        self.code.annotate_instruction(
            annotations,
            self.pool,
            AnnotationScope::new(self.class, self.method.flags),
            self.classes,
        )?;
        check_type(ty, self.classes)?;
        if !matches!(ty, Type::Array(..)) {
            self.illegal_initializer(Some(ty), values, offset);
            self.failed_value_site = Some(offset);
            self.code.default_value(ty);
            return Ok(ty.clone());
        }
        self.array_initializer(ty, values, starts, Some(offset))?;
        Ok(ty.clone())
    }

    fn class_literal(&mut self, ty: &Type) -> Result<Type> {
        check_type(ty, self.classes)?;
        let argument = if let Some(name) = ty.class_name() {
            self.code.ldc(self.pool.class(&name));
            ty.clone()
        } else {
            let wrapper = if *ty == Type::Void {
                "java/lang/Void"
            } else {
                types::wrapper(ty).ok_or("unsupported class literal")?.0
            };
            let field = self.pool.field(wrapper, "TYPE", "Ljava/lang/Class;");
            self.code.indexed(0xb2, field, 1);
            Type::Object(wrapper.into())
        };
        Ok(Type::Parameterized(
            "java/lang/Class".into(),
            vec![argument],
        ))
    }

    fn reference_cast_expr(
        &mut self,
        ty: &Type,
        value: &Expr,
        site: &CastSite,
        annotations: &[Annotation],
    ) -> Result<Type> {
        let target = self.cast_target.take();
        if ty.reference() {
            self.check_declared_type(ty, Some(TypeUseSite::At(site.cast)))?;
            self.check_intersection_implementation(ty, site.cast, site.operand)?;
            for bound in ty.intersection_bounds().unwrap_or_default() {
                self.classes.pass_supertypes(&bound.class_name().unwrap_or_default())?;
            }
        }
        if let Some(offset) = value.functional_site() {
            if matches!(ty, Type::Intersection(_))
                && self.report_functional_target(ty, offset, None)?
            {
                return Ok(ty.clone());
            }
            self.early_lambda = false;
            self.checked_expr(value, ty)?;
            // javac 25 types the lambda it makes of a method reference with the cast's
            // intersection, which needs no casts.
            let typed = self.classes.compiler_level >= 24
                && matches!(*value, Expr::MethodReference(..))
                && self.early_lambda;
            if let Type::Intersection(bounds) = ty {
                let class = Type::Object(self.functional_descriptor(ty, None)?.owner.name.clone().into());
                if !types::reference_cast(self.classes, &class, ty)? {
                    if self.report_mismatch(&class, ty, Some(site.operand)) {
                        return Ok(ty.clone());
                    }
                    return Err(format!("invalid cast from {class:?} to {ty:?}"));
                }
                if !typed {
                    self.intersection_casts(&class, bounds, target.as_ref(), annotations)?;
                    return Ok(ty.clone());
                }
            }
            self.instruction_annotations(annotations)?;
            return Ok(ty.clone());
        }
        if ty.numeric()
            && let Expr::Switch(switch) = value
            && let Some(own) = self.coerced_switch_type(switch, ty, site.grouped || site.operand != switch.offset)?
        {
            self.switch_value(switch, YieldContext::Coerce(ty.clone(), own))?;
            self.instruction_annotations(annotations)?;
            return Ok(ty.clone());
        }
        let (actual, erased) = self.cast_operand(value, ty, *site, annotations)?;
        if ty.numeric() || *ty == Type::Boolean {
            if self.discard_failed_value(value, &actual) {
                self.code.default_value(ty);
                return Ok(ty.clone());
            }
            if actual.numeric() && ty.numeric() {
                self.convert_numeric(&actual, ty);
                // Gen's `coerce` keeps a value of the same type code.
                if actual != *ty {
                    self.narrow_integer(ty);
                }
            } else if actual == *ty
                || types::unboxed(&actual)
                    .is_some_and(|p| types::assignable(self.classes, &p, ty).unwrap_or(false))
            {
                self.convert_value(&actual, ty, value, Some(site.operand))?;
            } else {
                let (name, _) = types::wrapper(ty).unwrap();
                let boxed = Type::Object(name.into());
                if actual == Type::Null || !types::reference_cast(self.classes, &actual, &boxed)? {
                    if self.report_mismatch(&actual, ty, Some(site.operand)) {
                        return Ok(ty.clone());
                    }
                    return Err(format!("invalid cast from {actual:?} to {ty:?}"));
                }
                self.checkcast(&boxed)?;
                self.convert_value(&boxed, ty, value, Some(site.operand))?;
            }
            self.instruction_annotations(annotations)?;
            return Ok(ty.clone());
        }
        let name = ty.class_name().ok_or("expected reference cast")?;
        if types::wrapper(&actual).is_some() && self.convertible(&actual, ty, true)? {
            self.convert_value(&actual, ty, value, Some(site.operand))?;
            self.instruction_annotations(annotations)?;
            return Ok(ty.clone());
        }
        let capture = !matches!(value, Expr::Index(..));
        let cast = match (&actual, &*ty) {
            (Type::Object(a), Type::Object(b))
                if !b.contains('$')
                    && (self.classes.is_subtype(a, b)? || self.classes.is_subtype(b, a)?) =>
            {
                Some(false)
            }
            _ => types::Relations::new(self.classes).cast(&actual, ty, capture),
        };
        let Some(unchecked) = cast else {
            let captured = types::capture_value(self.classes, actual.clone(), value);
            if self.report_mismatch(&captured, ty, Some(site.operand)) {
                // javac's failed cast has an erroneous type.
                self.failed_value_site = Some(site.cast);
                return Ok(ty.clone());
            }
            return Err(format!("invalid cast from {actual:?} to {ty:?}"));
        };
        self.warn_unsafe_varargs_use(value, ty, false, Some(site.operand));
        if (self.pool.emitting || self.argument_warnings) && unchecked {
            let from = types::capture_value(self.classes, actual.clone(), value);
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: site.operand,
                    kind: crate::lint::WarningKind::Cast(from, ty.clone(), site.end, crate::lint::WarningScopes::body(self.class, self.lexical_method)),
                });
        }
        let mut stack = erased.unwrap_or_else(|| self.code.stack_type(&actual));
        if let Type::Intersection(bounds) = ty {
            // TransTypes keeps its cast to the erasure inside a parenthesized operand, but casts no
            // compound assignment.
            if site.grouped
                && stack != Type::Null
                && !matches!(
                    value,
                    Expr::Compound(..) | Expr::New(..) | Expr::Anonymous(..) | Expr::MemberNew(..)
                )
                && !self.needless_checkcast(&stack, ty)?
            {
                self.code.indexed(0xc0, self.pool.class(&name), 0);
                stack = ty.erased();
            }
            self.intersection_casts(&stack, bounds, target.as_ref(), annotations)?;
        } else {
            self.instruction_annotations(annotations)?;
            if !self.needless_checkcast(&stack, ty)? {
                self.code.indexed(0xc0, self.pool.class(&name), 0);
            }
        }
        Ok(ty.clone())
    }

    fn enclosing_this(&mut self, name: &String, offset: usize) -> Result<Type> {
        let class = self.classes.get(name)?;
        let error = if class.name != self.class.name && !self.class.lexically_within(class) {
            Some(BodyError::NotEnclosingClass(name.clone()))
        } else if (class.name == self.class.name && self.before_super)
            || (self.classes.compiler_level >= 24 && self.uninitialized_receiver(class)?)
        {
            Some(BodyError::BeforeConstructor("this".into()))
        } else {
            None
        };
        if let Some(error) = error {
            self.case_error(offset, error)?;
            self.code.op(0x01, 1);
        } else if !self.try_load_lexical_this(class, Some(offset))? {
            self.non_static_variable("this", Some(offset))?;
            self.code.op(0x01, 1);
        }
        self.lexical_instance_type(class)
    }

    fn name_expr(&mut self, expr: &Expr, name: &String) -> Result<Type> {
        if self.slot(name).is_none() && self.inferring_reference(name)? {
            self.failed_value_site = expr.member_offset();
            self.code.op(0x01, 1);
            return Ok(Type::Error(None));
        }
        if self.initializing.as_ref() == Some(name) {
            return Err(format!("local '{name}' used in its initializer"));
        }
        if let Some((slot, ty)) = self.slot(name) {
            let name = &*self.local_key(name);
            if self.classes.lint_try
                && expr.member_offset().is_some()
                && let Some(used) = self.resource_uses.get(name)
            {
                used.set(true);
            }
            if self.assume_assigned(name) {
                self.assignment_error(AssignmentError::Uninitialized, name, expr.member_offset())?;
            } else if let Some(sites) = self.lambda_inputs.get_mut(name) {
                sites.extend(expr.member_offset().map(|p| (p, CaptureKind::Lambda)));
            }
            self.guard_reference(name, expr.member_offset())?;
            if name.starts_with(STACKED_ARGUMENT) {
                return Ok(ty);
            }
            // javac's `Gen.genExpr` loads a constant variable's value.
            if let Some(value) = self.local_constants.get(name) {
                self.code.literal(value, self.pool);
                return Ok(ty);
            }
            self.load_lambda_local(name, slot, &ty)?;
            if self.erroneous_local(name) {
                self.failed_value_site = expr.member_offset();
                return Ok(Type::Error(None));
            }
            return Ok(ty);
        }
        if (self.before_super || self.classes.compiler_level >= 24 && self.method.name == "<init>")
            && let Some(c) = self.class.local_captures().find(|c| c.local == *name)
            && let Some((slot, ty)) = self.slot(&format!("<capture:{name}>"))
            && self.variable(name)?.as_ref() == Some(&c.variable)
        {
            self.capture_access(c, expr.member_offset(), false, true);
            self.code.load(slot, &ty)?;
            return Ok(ty);
        }
        self.read_field(None, name, expr.member_offset())
    }

    fn invalid_write(
        &mut self,
        target: &Expr,
        rhs: &Option<Box<Expr>>,
        InvalidWrite { op, site }: &InvalidWrite,
    ) -> Result<Type> {
        if !self.probing_types {
            let ty = self.expr(target)?;
            self.discard(&ty);
            if !self.failed_value(target) {
                let error = match target {
                    Expr::This(_) | Expr::EnclosingThis(..) => BodyError::AssignedThis,
                    _ => BodyError::ExpectedVariable,
                };
                self.case_error(site.left, error)?;
            }
            // `this` keeps its type, unlike a value that is not a variable.
            if let Some(op) = op.filter(|_| matches!(target, Expr::This(_) | Expr::EnclosingThis(..))) {
                self.operand_of_this(op, ty, rhs.as_deref(), site)?;
            } else if let Some(r) = rhs {
                self.check_erroneous_initializer(r)?;
            }
        }
        self.failed_value_site = Some(site.operator);
        self.code.default_value(&Type::Null);
        Ok(Type::Error(None))
    }

    fn operand_of_this(&mut self, op: &'static str, this: Type, rhs: Option<&Expr>, site: &OperatorSite) -> Result<()> {
        let mut operands = vec![this];
        if let Some(rhs) = rhs {
            if matches!(rhs, Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)) {
                return self.check_erroneous_initializer(rhs);
            }
            let ty = self.expr(rhs)?;
            if self.failed_value(rhs) || ty.is_error() {
                self.discard(&ty);
                return Ok(());
            }
            if op == "+" && ty.class_name().as_deref() == Some("java/lang/String") {
                self.convert_at(&ty, &operands[0], Some(site.right), None)?;
                self.discard(&operands[0]);
                return Ok(());
            }
            self.discard(&ty);
            operands.push(ty);
        }
        self.case_error(site.operator, BodyError::Operator(op, operands))
    }

    fn standalone_functional(&mut self, expr: &Expr) -> Result<Type> {
        let (offset, kind) = match expr {
            Expr::Lambda(lambda) => (lambda.offset, "lambda"),
            Expr::MethodReference(_, _, offset, _) | Expr::ArrayConstructor(_, offset, ..) => {
                (*offset, "mref")
            }
            _ => unreachable!(),
        };
        if self.diagnostics.is_none() || self.probing_types {
            return Err("method reference requires a target interface".into());
        }
        self.case_error(offset, BodyError::UnexpectedFunctional(kind))?;
        self.failed_value_site = Some(offset);
        self.code.op(0x01, 1);
        Ok(Type::Object("java/lang/Object".into()))
    }
}
