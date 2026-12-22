use super::*;

pub(super) fn unchecked_cast(ctx: &Context<'_, '_>, from: &Type, to: &Type) -> Result<bool> {
    let plain = matches!(to, Type::Object(name) if !name.contains('$'));
    Ok(from.reference()
        && to.reference()
        && !plain
        && types::Relations::new(ctx.classes).unsafe_pattern(from, to))
}

impl Context<'_, '_> {
    pub(super) fn int_constant_fits(&self, expr: &Expr, ty: &Type) -> Result<bool> {
        if !matches!(ty, Type::Byte | Type::Short | Type::Char) {
            return Ok(false);
        }
        let Some(n) = self.constant(expr)?.and_then(|v| v.as_int()) else {
            return Ok(false);
        };
        Ok(match ty {
            Type::Byte => i8::try_from(n).is_ok(),
            Type::Short => i16::try_from(n).is_ok(),
            _ => u16::try_from(n).is_ok(),
        })
    }

    /// Whether `isBooleanOrNumeric` accepts an arm, which may keep its type `ty` after an error in
    /// it. javac attributes the arm without the `bindings` of the condition in scope.
    pub(super) fn recovered_standalone(
        &self,
        ty: &Type,
        arm: &Expr,
        target: &Type,
        recovered: bool,
        bindings: &[&LocalDecl],
    ) -> bool {
        let uses_binding = |e: &Expr| matches!(e, Expr::Name(name, ..) if bindings.iter().any(|b| b.name == *name));
        // javac can determine a method's return type without resolving a
        // binding in its arguments, but it needs the receiver to resolve.
        let recovered_call = !bindings.is_empty()
            && matches!(arm, Expr::Call(receiver, _, args, _, _)
                if !receiver.as_deref().is_some_and(|e| e.any_operand(&uses_binding))
                    && args.iter().any(|e| e.any_operand(&uses_binding))
                    && !self.method_variable_result(arm));
        infer::standalone_conditional(self, arm, &Expr::Null)
            || (recovered || recovered_call)
                && match arm {
                    // A poly conditional has the type of its target.
                    Expr::Conditional(..) => ty != target,
                    Expr::Switch(_) => false,
                    _ => !infer::poly_argument(self, arm),
                }
                && {
                    let ty = types::wrapper_primitive(ty).unwrap_or_else(|| ty.clone());
                    ty.numeric() || ty == Type::Boolean
                }
                && (recovered_call || !arm.any_operand(&uses_binding))
    }

    pub(super) fn conditional_type(
        &self,
        a: &Type,
        left: &Expr,
        b: &Type,
        right: &Expr,
        context: ConditionalContext<'_>,
    ) -> Result<Type> {
        if let ConditionalContext::Argument(target) = context
            && a == b
            && a.reference()
            && types::assignable(self.classes, a, target)?
        {
            return Ok(a.clone());
        }
        // `conditional_value` gave a standalone conditional its own context.
        match context {
            ConditionalContext::Assignment(target) | ConditionalContext::Argument(target) => {
                return Ok(target.clone());
            }
            _ => {}
        }
        // JLS 15.25 classifies a generic method operand by its type before
        // instantiation, which only matters where the conditional can be a poly
        // expression. `isBooleanOrNumeric` also rejects type variables, which `condType` unboxes.
        let pending = matches!(context, ConditionalContext::PendingArgument);
        let variable =
            |t: &Type| matches!(t, Type::Variable(..) | Type::Capture(_) | Type::Intersection(_));
        let unboxable = !matches!(
            context,
            ConditionalContext::PendingArgument
                | ConditionalContext::Evidence
                | ConditionalContext::ReturnEvidence
        );
        let unboxed = |t: &Type| {
            if variable(t) && unboxable {
                types::unboxed(t)
            } else {
                types::wrapper_primitive(t)
            }
            .unwrap_or_else(|| t.clone())
        };
        // javac joins the captured types of the arms.
        let captured = |t: &Type, arm| {
            if unboxable && !types::uncaptured(arm) {
                types::capture_conversion(self.classes, t.clone(), arm)
            } else {
                t.clone()
            }
        };
        let (x, y) = (unboxed(a), unboxed(b));
        let primitive = (x.numeric() && y.numeric() || x == Type::Boolean && y == Type::Boolean)
            && !(pending
                && (self.method_variable_result(left) || self.method_variable_result(right)));
        if a == b {
            let captured = [captured(a, left), captured(b, right)];
            if captured[0] == captured[1] {
                return Ok(a.clone());
            }
            return Ok(types::common_reference_type(self.classes, &captured).unwrap_or_else(|| a.clone()));
        }
        if primitive && x == y {
            return Ok(x);
        }
        if primitive && x.numeric() {
            if matches!(
                (&x, &y),
                (Type::Byte, Type::Short) | (Type::Short, Type::Byte)
            ) {
                return Ok(Type::Short);
            }
            if a == &Type::Int && self.int_constant_fits(left, &y)? {
                return Ok(y);
            }
            if b == &Type::Int && self.int_constant_fits(right, &x)? {
                return Ok(x);
            }
            return Ok([Type::Int, Type::Long, Type::Float, Type::Double]
                [x.numeric_kind().max(y.numeric_kind()) as usize]
                .clone());
        }
        let boxed =
            |t: &Type| types::wrapper(t).map_or_else(|| t.clone(), |(n, _)| Type::Object(n.into()));
        let arms = [captured(&boxed(a), left), captured(&boxed(b), right)];
        if let Some(ty) = switches::accepting_type(self.classes, &arms)? {
            return Ok(ty.clone());
        }
        types::common_reference_type(self.classes, &arms)
            .or_else(|| {
                matches!(context, ConditionalContext::StringOperand)
                    .then(|| Type::Object("java/lang/Object".into()))
            })
            .ok_or_else(|| "cannot determine common type of conditional operands".into())
    }

    pub(super) fn record_unchecked(
        &mut self,
        from: &Type,
        to: &Type,
        offset: Option<usize>,
        expr: Option<&Expr>,
        argument: bool,
    ) -> Result<()> {
        if argument {
            self.unchecked_argument |= types::unchecked_warning(self.classes, from, to)?;
        } else if let Some(offset) = offset {
            self.warn_assignment(from, to, offset, expr)?;
        }
        Ok(())
    }

    pub(super) fn warn_assignment(
        &self,
        from: &Type,
        to: &Type,
        offset: usize,
        expr: Option<&Expr>,
    ) -> Result<()> {
        if self.pool.emitting
            && !to.reifiable()
            && types::unchecked_warning(self.classes, from, to)?
            && !types::assignable(self.classes, from, to)?
        {
            let order = expr.map_or(offset, |e| last_site(e, offset));
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::Assignment(from.clone(), to.clone(), order, crate::lint::WarningScopes::body(self.class, self.lexical_method)),
                });
        }
        Ok(())
    }

    pub(super) fn convert_assignment(&mut self, from: &Type, to: &Type, expr: &Expr) -> Result<()> {
        self.convert_assignment_at(from, to, expr, None)
    }

    pub(super) fn convert_assignment_at(
        &mut self,
        from: &Type,
        to: &Type,
        expr: &Expr,
        offset: Option<usize>,
    ) -> Result<()> {
        if matches!(from, Type::Byte | Type::Short | Type::Char | Type::Int) {
            let unboxed = types::wrapper_primitive(to);
            let narrow = unboxed.as_ref().unwrap_or(to);
            if self.int_constant_fits(expr, narrow)? {
                return self.convert_value(narrow, to, expr, offset);
            }
        }
        if let Some(offset) = offset {
            self.warn_assignment(from, to, offset, Some(expr))?;
        }
        let offset = offset.or_else(|| match expr {
            Expr::Call(_, _, _, _, Some(site))
                if self.target_errors.contains_key(&site.arguments) =>
            {
                Some(site.arguments)
            }
            _ => None,
        });
        if infer::unresolved_array_component(from) {
            return self.convert_at(&from.erased(), to, offset, Some(expr));
        }
        self.convert_at(from, to, offset, Some(expr))
    }

    pub(super) fn convertible(&self, from: &Type, to: &Type, loose: bool) -> Result<bool> {
        if types::assignable(self.classes, from, to)?
            || types::unchecked_conversion(self.classes, from, to)?
        {
            return Ok(true);
        }
        // javac compares the captured type, where `? super T` with bound T is T itself.
        if let Type::Parameterized(_, args) = from
            && types::has_wildcard(args)
        {
            let captured = types::capture_at(self.classes, from.clone(), CaptureSite::None);
            if captured != *from && types::assignable(self.classes, &captured, to)? {
                return Ok(true);
            }
        }
        if loose {
            if to.reference()
                && let Some((class, _)) = types::wrapper(from)
            {
                return types::assignable(self.classes, &Type::Object(class.into()), to);
            }
            if !to.reference()
                && let Some(primitive) = types::unboxed(from)
            {
                return types::assignable(self.classes, &primitive, to);
            }
        }
        Ok(false)
    }

    /// What `TransTypes` converts an arm of a standalone conditional or switch to. A `lub` takes
    /// the first type's enclosing type, so only its erasure is a supertype of every arm.
    pub(super) fn joined_target(&self, from: &Type, joined: &Type) -> Result<Type> {
        Ok(if from.reference()
            && joined.reference()
            && !self.convertible(from, joined, false)?
            && types::assignable(self.classes, &from.erased(), &joined.erased())?
        {
            joined.erased()
        } else {
            joined.clone()
        })
    }

    pub(super) fn convert(&mut self, from: &Type, to: &Type) -> Result<()> {
        self.convert_at(from, to, None, None)
    }

    /// Wraps lambda return type mismatches like javac
    /// (`compiler.misc.incompatible.ret.type.in.lambda`).
    pub(super) fn wrap_lambda_returns(&mut self, first: usize, expr: &Expr) {
        if !self.method.name.starts_with("lambda$") {
            return;
        }
        // Errors in the body of a class created here stand alone.
        let mut bodies = vec![];
        if self.diagnostics.as_ref().is_some_and(|d| d.len() > first) {
            for (name, host) in &self.classes.local_hosts {
                if name == host
                    && let Some(class) = self.classes.source_class(name)
                    && class.enclosing.as_ref() == Some(&self.class.name)
                    && let Some(sites) = &class.hierarchy_sites
                {
                    bodies.push(sites.declaration..sites.end);
                }
            }
        }
        if let Some(errors) = self.diagnostics.as_deref_mut() {
            for error in errors.iter_mut().skip(first) {
                if bodies.iter().any(|body| body.contains(&error.offset)) {
                    continue;
                }
                match &mut error.kind {
                    BodyError::TypeMismatch(from, to) => {
                        error.kind =
                            BodyError::LambdaReturn(from.clone(), to.clone(), self.lambda_site);
                    }
                    BodyError::FunctionalTarget(reason)
                        if expr.functional_site() == Some(error.offset) =>
                    {
                        error.kind = BodyError::TargetMismatch {
                            site: self.lambda_site.unwrap_or(error.offset),
                            order: error.offset,
                            reason: format!(
                                "(compiler.misc.incompatible.ret.type.in.lambda: {reason})"
                            ),
                            clauses: String::new(),
                        };
                    }
                    // A nested lambda's mismatch is wrapped once per enclosing lambda.
                    BodyError::LambdaReturn(from, to, site)
                        if matches!(expr, Expr::Lambda(_)) && *site != self.lambda_site =>
                    {
                        let (from, to) = (from.clone(), to.clone());
                        let why = error.kind.mismatch_detail(self.classes, &from, &to);
                        error.kind = BodyError::Inference(
                            format!("(compiler.misc.incompatible.ret.type.in.lambda: {why})"),
                            String::new(),
                        );
                    }
                    BodyError::VoidTarget(why, site)
                        if matches!(expr, Expr::Lambda(_))
                            && site.is_some()
                            && *site != self.lambda_site =>
                    {
                        let why = why.reason(true, true);
                        error.kind = BodyError::Inference(
                            format!("(compiler.misc.incompatible.ret.type.in.lambda: {why})"),
                            String::new(),
                        );
                    }
                    BodyError::MissingLambdaReturn(result, _) => {
                        let why = crate::diagnostics::missing_lambda_return(self.classes, result);
                        error.kind = BodyError::Inference(
                            format!("(compiler.misc.incompatible.ret.type.in.lambda: {why})"),
                            String::new(),
                        );
                    }
                    BodyError::TargetMismatch { site, reason, .. }
                        if match expr {
                            Expr::Call(_, _, _, _, Some(s)) => *site == s.arguments,
                            Expr::Conditional(_, _, _, s) => *site == s.question,
                            Expr::Switch(s) => *site == s.offset,
                            _ => false,
                        } =>
                    {
                        *reason =
                            format!("(compiler.misc.incompatible.ret.type.in.lambda: {reason})");
                        if let Some(pos) = self.lambda_site {
                            *site = pos;
                        }
                    }
                    BodyError::Inference(reason, _) => {
                        *reason =
                            format!("(compiler.misc.incompatible.ret.type.in.lambda: {reason})");
                    }
                    _ => {}
                }
            }
        }
    }

    /// Wraps a type mismatch in a poly expression branch like javac.
    pub(super) fn wrap_arm_mismatches(
        &mut self,
        first: usize,
        expr: &Expr,
        offset: Option<usize>,
        parent: usize,
        kind: &'static str,
    ) {
        let Some(errors) = self.diagnostics.as_deref_mut().filter(|v| v.len() > first) else {
            return;
        };
        let target = match expr {
            Expr::Call(_, _, _, _, Some(site)) => Some(site.arguments),
            Expr::Conditional(_, _, _, site) => Some(site.question),
            Expr::Switch(switch) => Some(switch.offset),
            _ => expr.functional_site().or(offset),
        };
        for error in &mut errors[first..] {
            let site = match &error.kind {
                BodyError::LambdaReturn(_, _, site)
                | BodyError::VoidTarget(_, site)
                | BodyError::MissingLambdaReturn(_, site) => *site,
                BodyError::TargetMismatch { site, .. } => Some(*site),
                BodyError::TypeMismatch(..)
                | BodyError::Inference(..)
                | BodyError::FunctionalTarget(_)
                | BodyError::IncompatibleLambdaParameters(_) => Some(error.offset),
                _ => continue,
            };
            if site != target
                && !matches!(expr, Expr::ReferenceCast(_, value, ..)
                    if site.is_some() && value.functional_site() == site)
            {
                continue;
            }
            let (reason, clauses) = match &error.kind {
                BodyError::TargetMismatch {
                    reason, clauses, ..
                }
                | BodyError::Inference(reason, clauses) => (reason.clone(), clauses.clone()),
                BodyError::TypeMismatch(from, to) | BodyError::LambdaReturn(from, to, _) => (
                    error.kind.mismatch_detail(self.classes, from, to),
                    String::new(),
                ),
                BodyError::FunctionalTarget(reason) => (reason.clone(), String::new()),
                BodyError::VoidTarget(why, lambda) => (why.reason(lambda.is_some(), true), String::new()),
                BodyError::MissingLambdaReturn(ty, _) => (
                    crate::diagnostics::missing_lambda_return(self.classes, ty),
                    String::new(),
                ),
                BodyError::IncompatibleLambdaParameters(_) => (
                    "(compiler.misc.incompatible.arg.types.in.lambda)".into(),
                    String::new(),
                ),
                _ => continue,
            };
            let order = match (&error.kind, expr) {
                (BodyError::TargetMismatch { order, .. }, _) => *order,
                (BodyError::TypeMismatch(..), Expr::ReferenceCast(_, _, site, _)) => {
                    site.end.saturating_add(1)
                }
                _ => error.offset,
            };
            error.kind = BodyError::TargetMismatch {
                site: parent,
                order,
                reason: format!("(compiler.misc.incompatible.type.in.{kind}: {reason})"),
                clauses,
            };
        }
    }

    pub(super) fn diagnostic_count(&self) -> usize {
        self.diagnostics.as_ref().map_or(0, |d| d.len())
    }

    pub(super) fn report_mismatch(
        &mut self,
        from: &Type,
        to: &Type,
        offset: Option<usize>,
    ) -> bool {
        if let (Some(errors), Some(offset)) = (&mut self.diagnostics, offset) {
            errors.push(BodyDiagnostic {
                offset,
                kind: match self.target_errors.get(&offset) {
                    Some((reason, clauses)) => {
                        BodyError::Inference(reason.clone(), clauses.clone())
                    }
                    None => BodyError::TypeMismatch(from.clone(), to.clone()),
                },
            });
            match from.width() {
                1 => self.code.op(0x57, -1),
                2 => self.code.op(0x58, -2),
                _ => {}
            }
            self.code.default_value(to);
            return true;
        }
        false
    }

    pub(super) fn convert_at(
        &mut self,
        from: &Type,
        to: &Type,
        offset: Option<usize>,
        expr: Option<&Expr>,
    ) -> Result<()> {
        let start = self.value_start.take();
        let forced = offset.is_some_and(|o| {
            self.forced_target_errors.contains(&o) && self.target_errors.contains_key(&o)
        });
        if forced || !self.convertible(from, to, true)? {
            if !forced
                && let Some((site, reason)) =
                    expr.and_then(|e| self.diamond_conversion_reason(e, to))
            {
                self.case_error(site, BodyError::Inference(reason, String::new()))?;
                self.discard(from);
                self.code.default_value(to);
                return Ok(());
            }
            if self.report_mismatch(from, to, offset) {
                return Ok(());
            }
            let result = expect(self.classes, from, to);
            let result = match result {
                Ok(()) if forced => Err(msg!(
                    "compiler.err.prob.found.req",
                    self.target_errors[&offset.unwrap()].0
                )),
                result => result,
            };
            let forced_array = || forced && to.direct_arguments().iter().any(|t| {
                matches!(t, Type::Extends(upper) if matches!(&**upper, Type::Array(..)))
            });
            // Replay the lifted bounds for the plain diagnostic only when
            // neither overload selection nor varargs expansion is ambiguous.
            if result.is_err() && !self.probing_types && !crate::console::raw()
                && let Some(offset) = offset.filter(|o| self.target_errors.contains_key(o))
                && let Some(Expr::Call(base, name, args, None, _)) = expr
                && let Some((site, methods)) = infer::invoked_methods(self, base.as_deref(), name, args)
                && let Some(method) = (match methods.as_slice() {
                    [method] => Some(method),
                    [_, _, ..] if forced_array() => match self.applicable_overload(site.as_ref(), &methods, args) {
                        Ok(Some((index, _, None))) => Some(&methods[index]),
                        _ => None,
                    },
                    _ => None,
                })
                && (method.flags & VARARGS == 0 || forced_array()
                    && infer::applicable(self, method, site.as_ref(), args, infer::Phase::Loose) == Some(true))
                && let Some((reason, suffix)) = infer::nested_target_error(
                    self, method, site.as_ref(), args, to, infer::InvocationPhase::Selected { expanded: false },
                )
            {
                let message = crate::messages::text("compiler.err.prob.found.req", &[&reason.replace('\n', "\n    ")]);
                self.classes.plain_inferred_error(offset, format!("{message}{suffix}"));
                self.discard(from);
                self.code.default_value(to);
                return Ok(());
            }
            if result.is_err()
                && !self.probing_types
                && !crate::console::raw()
                && let Some(offset) = offset.filter(|o| !self.target_errors.contains_key(o))
            {
                let kind = BodyError::TypeMismatch(from.clone(), to.clone());
                let text = kind.plain_message(self.classes);
                return Err(self
                    .classes
                    .plain_error(offset, text, || kind.raw_message(self.classes)));
            }
            return result;
        }
        // An array of an intersection also erases to its first bound. A
        // conversion to an array of a secondary bound needs a runtime cast.
        // An inferred intersection starting with a variable erases to
        // Object. Its other bounds may come from sibling arguments and
        // do not determine the runtime component of a fresh varargs array.
        let leaf = infer::array_leaf(from);
        if leaf.intersection_bounds().is_some()
            && !(matches!(from, Type::Array(..)) && leaf.variable_first())
            && to.reference()
            && !types::assignable(self.classes, &self.code.stack_type(from), &to.erased())?
        {
            self.checkcast(&to.erased())?;
        } else if to.reference()
            && let Some((class, _)) = types::wrapper(from)
        {
            let sig = format!("({})L{class};", from.descriptor());
            self.mark_value(start, expr, offset);
            self.code.indexed(
                0xb8,
                self.pool.method(class, "valueOf", &sig),
                1 - from.width(),
            );
        } else if !to.reference()
            && let Some(primitive) = types::unboxed(from)
        {
            let (class, method) = types::wrapper(&primitive).unwrap();
            if from.intersection_bounds().is_some()
                && self.code.stack_type(from).class_name().as_deref() != Some(class)
            {
                self.checkcast(&Type::Object(class.into()))?;
            }
            let sig = format!("(){}", primitive.descriptor());
            self.mark_value(start, expr, offset);
            self.code.indexed(
                0xb6,
                self.pool.method(class, method, &sig),
                primitive.width() - 1,
            );
            self.convert_numeric(&primitive, to);
            self.byte_to_short(&primitive, to);
        } else {
            self.convert_numeric(from, to);
            self.byte_to_short(from, to);
        }
        Ok(())
    }

    /// Gives a boxing or unboxing call javac's position, the start of the converted value.
    fn mark_value(&mut self, start: Option<usize>, expr: Option<&Expr>, offset: Option<usize>) {
        let start = start
            .or_else(|| expr.and_then(|e| self.converted_start(e, offset)))
            .or(offset);
        self.source_line(start);
    }

    /// Records where `value`, on the stack, starts for its conversion.
    pub(super) fn start_value(
        &mut self,
        from: &Type,
        to: Option<&Type>,
        value: &Expr,
        at: Option<usize>,
    ) {
        let converts = match to {
            Some(to) => from.reference() != to.reference(),
            None => types::unboxed(from).is_some(),
        };
        self.value_start = if converts {
            self.converted_start(value, at)
        } else {
            None
        };
    }

    /// javac's `getStartPos` stops at the cast that TransTypes puts around an erased read, which
    /// has the read's position.
    pub(super) fn erased_read_start(&self, value: &Expr) -> Option<usize> {
        self.read_start(value).filter(|_| self.code.ends_in_cast())
    }

    /// Where a cast of the read starts, which is inside any parentheses.
    pub(super) fn read_start(&self, value: &Expr) -> Option<usize> {
        let site = value.read_site()?;
        let source = self.class.source.as_ref()?;
        Some(source.grouped_read(site).unwrap_or(site))
    }

    fn converted_start(&mut self, value: &Expr, at: Option<usize>) -> Option<usize> {
        self.converted_read = self.erased_read_start(value);
        self.converted_read
            .or_else(|| self.operand_start(value, at, true))
            .or_else(|| value.start(at))
    }

    /// The `pos` of a compiled expression, which for parentheses is where they open.
    pub(super) fn tree_site(&self, value: &Expr) -> Option<usize> {
        let site = value_site(value)?;
        let source = self.class.source.as_ref();
        Some(source.and_then(|s| s.grouped_read(site)).unwrap_or(site))
    }

    /// javac's `getStartPos` of a compiled expression after TransTypes.
    pub(super) fn tree_start(&self, value: &Expr) -> Option<usize> {
        let cast = |site: &usize| self.cast_reads.contains(site);
        if value.read_site().as_ref().is_some_and(cast) {
            return self.read_start(value);
        }
        self.operand_start(value, None, true).or_else(|| value.start(value_site(value)))
    }

    /// What `expr` assigns if Lower rewrites it as an assignment to unbox and box the operand.
    fn boxed_place<'e>(&self, expr: &'e Expr) -> Option<&'e Expr> {
        let (Expr::Compound(place, ..) | Expr::Increment(place, ..)) = expr else { return None };
        let ty = self.probe_value_type(place)?;
        (ty.reference() && types::unboxed(&ty).is_some()).then_some(&**place)
    }

    /// Where the statement that LambdaToMethod makes of `value` starts.
    pub(super) fn lambda_value_start(&self, value: &Expr, at: Option<usize>) -> Option<usize> {
        // From JDK 25, Lower runs first.
        self.operand_start(value, at, self.classes.compiler_level >= 25)
    }

    /// The position of the `LetExpr` that TransPatterns puts around `expr`, which hides what its
    /// first operand is.
    fn let_site(&self, expr: &Expr) -> Option<usize> {
        value_site(expr).filter(|site| self.let_sites.contains(site))
    }

    /// Where `value` starts if its first operand is, or starts with, a read that erasure cast, a
    /// `LetExpr` or a value that has parentheses. `lowered` tells whether Lower has moved the qualifiers of `new`.
    pub(super) fn operand_start(
        &self,
        value: &Expr,
        at: Option<usize>,
        lowered: bool,
    ) -> Option<usize> {
        let source = self.class.source.as_ref()?;
        let group = |e: &Expr| source.grouped_read(value_site(e)?);
        let kept = |e| self.kept_arm(e).filter(|_| lowered);
        // Lower drops the parentheses around an expression it replaces.
        if let Some(arm) = kept(value) {
            return self.tree_start(arm).or_else(|| self.lowered_site(value));
        }
        let rewritten = |e: &Expr| match e {
            _ if !lowered => None,
            Expr::Name(_, site) => site.filter(|_| self.replaced(e)),
            _ => self.boxed_place(e).and_then(|place| self.tree_start(place)),
        };
        if let Some(start) = rewritten(value) {
            return Some(start);
        }
        if let Some(group) = group(value) {
            return Some(group);
        }
        if let Some(site) = self.let_site(value) {
            return Some(site);
        }
        let mut first = value.first_operand()?;
        let start = loop {
            if let Some(arm) = kept(first) {
                break self.tree_start(arm).or_else(|| self.lowered_site(first))?;
            }
            if let Some(start) = rewritten(first) {
                break start;
            }
            if let Some(group) = group(first) {
                break group;
            }
            if let Some(site) = self.let_site(first) {
                break site;
            }
            if let Some(site) = first.read_site().filter(|site| self.cast_reads.contains(site)) {
                break site;
            }
            if let Expr::MemberNew(_, new) = first
                && lowered
            {
                break new.args.offset;
            }
            first = first.first_operand()?;
        };
        // Parentheses around the whole value come first.
        let dropped = group(first);
        let whole = at.is_some_and(|at| {
            value.start(None).is_some_and(|start| at < start) && dropped.is_none_or(|own| at < own)
        });
        (!whole).then_some(start)
    }

    /// Converts the value of `value`, which javac positions at `at`.
    pub(super) fn convert_value(
        &mut self,
        from: &Type,
        to: &Type,
        value: &Expr,
        at: Option<usize>,
    ) -> Result<()> {
        self.start_value(from, Some(to), value, at);
        self.convert(from, to)
    }

    /// Gen's `coerce` truncates a `byte` widened to `short` unless it is a constant.
    fn byte_to_short(&mut self, from: &Type, to: &Type) {
        if *from != Type::Byte || *to != Type::Short {
            return;
        }
        match self.code.take_constant_push() {
            Some(value) => {
                self.code.numeric_constant(value, to, self.pool);
            }
            None => self.code.op(0x93, 0),
        }
    }
}

/// A position after the warnings of `expr`'s parts. javac checks the whole expression last.
fn last_site(expr: &Expr, offset: usize) -> usize {
    match expr {
        Expr::Call(_, _, _, _, Some(site)) => site.end,
        Expr::New(_, args, ..) | Expr::Anonymous(_, args) => args.end,
        Expr::MemberNew(_, new) => new.args.end,
        Expr::NewArray(_, lengths, _) => lengths.last().and_then(|n| n.offset).unwrap_or(offset),
        Expr::ArrayInit(.., starts) => starts.last().map_or(offset, |end| offset.max(*end)),
        Expr::Assign(_, value, _) => offset.max(last_site(&value.expr, offset)),
        _ => offset,
    }
}
