use super::*;

pub(crate) fn wrapper(ty: &Type) -> Option<(&'static str, &'static str)> {
    match ty {
        Type::Boolean => Some(("java/lang/Boolean", "booleanValue")),
        Type::Byte => Some(("java/lang/Byte", "byteValue")),
        Type::Short => Some(("java/lang/Short", "shortValue")),
        Type::Char => Some(("java/lang/Character", "charValue")),
        Type::Int => Some(("java/lang/Integer", "intValue")),
        Type::Float => Some(("java/lang/Float", "floatValue")),
        Type::Double => Some(("java/lang/Double", "doubleValue")),
        Type::Long => Some(("java/lang/Long", "longValue")),
        _ => None,
    }
}

pub(crate) fn unboxed(ty: &Type) -> Option<Type> {
    match ty {
        Type::Variable(_, upper) => unboxed(upper),
        Type::Capture(c) => unboxed(&c.upper),
        Type::Intersection(bounds) => bounds.iter().find_map(unboxed),
        _ => wrapper_primitive(ty),
    }
}

pub(super) fn wrapper_primitive(ty: &Type) -> Option<Type> {
    let Type::Object(name) = ty else {
        return None;
    };
    match name.as_str() {
        "java/lang/Boolean" => Some(Type::Boolean),
        "java/lang/Byte" => Some(Type::Byte),
        "java/lang/Short" => Some(Type::Short),
        "java/lang/Character" => Some(Type::Char),
        "java/lang/Integer" => Some(Type::Int),
        "java/lang/Float" => Some(Type::Float),
        "java/lang/Double" => Some(Type::Double),
        "java/lang/Long" => Some(Type::Long),
        _ => None,
    }
}

pub(super) fn unchecked_conversion(classes: &Classes<'_>, from: &Type, to: &Type) -> Result<bool> {
    match (from, to) {
        (Type::Capture(c), _) => unchecked_conversion(classes, &c.upper, to),
        (Type::Variable(_, bound), _) => {
            unchecked_conversion(classes, &generics::upper_bound(bound, from), to)
        }
        (Type::Array(a), Type::Array(b)) => unchecked_conversion(classes, a, b),
        (_, Type::Member(_, inner)) if !to.reifiable() => {
            let name = inner.class_name().ok_or("expected member class")?;
            Ok(matches!(
                generics::as_super(classes, from, &name)?,
                Some(Type::Object(_))
            ))
        }
        (_, Type::Parameterized(name, args)) if args.iter().any(|t| *t != Type::Wildcard) => {
            Ok(matches!(
                generics::as_super(classes, from, name)?,
                Some(Type::Object(_))
            ))
        }
        _ => Ok(false),
    }
}

/// An unchecked conversion javac warns about: `to` is not reifiable (`isUnbounded`).
pub(super) fn unchecked_warning(classes: &Classes<'_>, from: &Type, to: &Type) -> Result<bool> {
    let mut target = to;
    while let Type::Array(element) = target {
        target = element;
    }
    if let Type::Parameterized(_, args) = target
        && args.iter().all(Type::unbounded_wildcard)
    {
        return Ok(false);
    }
    unchecked_conversion(classes, from, to)
}

pub(super) fn unchecked_bound(classes: &Classes<'_>, from: &Type, to: &Type) -> Option<bool> {
    unchecked_conversion(classes, from, to)
        .ok()?
        .then(|| unchecked_warning(classes, from, to).unwrap_or(true))
}

/// javac's `Types.sideCast` between unrelated non-final types, one an interface: the cast is
/// unchecked unless the common superinterfaces carry `to`'s type arguments over from `from`.
fn side_cast_warning(classes: &Classes<'_>, from: &Type, to: &Type) -> Result<Option<bool>> {
    let (Some(from_name), Some(to_name)) = (from.class_name(), to.class_name()) else {
        return Ok(None);
    };
    if !matches!(
        from,
        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
    ) {
        return Ok(None);
    }
    let (Some(from_class), Some(to_class)) = (classes.find(&from_name)?, classes.find(&to_name)?)
    else {
        return Ok(None);
    };
    if (from_class.flags | to_class.flags) & FINAL != 0
        || (from_class.flags | to_class.flags) & INTERFACE == 0
        || classes.is_subtype(&from_name, &to_name)?
        || classes.is_subtype(&to_name, &from_name)?
    {
        return Ok(None);
    }
    let reverse = to_class.flags & INTERFACE == 0;
    let (from, to, from_name) = if reverse {
        (to, from, to_name)
    } else {
        (from, to, from_name)
    };
    fn super_closure(classes: &Classes<'_>, t: &Type, s: &str, out: &mut Vec<Type>) -> Result<()> {
        let Some(class) = t.class_name().map(|n| classes.get(&n)).transpose()? else {
            return Ok(());
        };
        for parent in generics::direct_parents(classes, class, t)? {
            let Some(name) = parent.class_name() else {
                continue;
            };
            if classes.get(&name)?.flags & INTERFACE == 0 {
                continue;
            }
            if classes.is_subtype(s, &name)? {
                if !out.contains(&parent) {
                    out.push(parent);
                }
            } else {
                super_closure(classes, &parent, s, out)?;
            }
        }
        Ok(())
    }
    let mut common = vec![];
    super_closure(classes, to, &from_name, &mut common)?;
    let mut warn = common.is_empty();
    for t2 in &common {
        let Some(name) = t2.class_name() else {
            continue;
        };
        let Some(t1) = generics::as_super(classes, from, &name)? else {
            return Ok(None);
        };
        let (a, b) = if reverse { (t2, &t1) } else { (&t1, t2) };
        warn |= match b {
            Type::Parameterized(_, args) => {
                !args.iter().all(|arg| *arg == Type::Wildcard) && !assignable(classes, a, b)?
            }
            _ => false,
        };
    }
    Ok(Some(warn))
}

pub(super) fn unchecked_cast(ctx: &Context<'_, '_>, from: &Type, to: &Type) -> Result<bool> {
    let classes = ctx.classes;
    let to_type = generics::local_cast_type(classes, to)?;
    let to = to_type.as_ref().unwrap_or(to);
    if to.reifiable() {
        return Ok(false);
    }
    let from_type = generics::local_cast_type(classes, from)?;
    let from = from_type.as_ref().unwrap_or(from);
    if from == to {
        return Ok(false);
    }
    if let (Type::Array(element), Type::Array(target)) = (from, to) {
        return unchecked_cast(ctx, element, target);
    }
    if !matches!(to, Type::Variable(..) | Type::Capture(_))
        && let Some(last) = from.intersection_bounds().and_then(|bounds| bounds.last())
    {
        return match from {
            Type::Variable(..) => unchecked_cast(ctx, &generics::upper_bound(last, from), to),
            _ => unchecked_cast(ctx, last, to),
        };
    }
    if assignable(classes, from, to)? {
        return Ok(false);
    }
    if to_type.is_some()
        && let Some(name) = to.class_name()
        && let Some(site) = generics::cast_supertype(classes, from, &name)?
        && assignable(classes, &site, to)?
    {
        return Ok(false);
    }
    match (from, to) {
        // javac resets the cast warning for each explicit bound.
        (_, Type::Intersection(bounds)) => bounds
            .last()
            .map_or(Ok(false), |last| unchecked_cast(ctx, from, last)),
        (Type::Variable(_, bound), _) => {
            unchecked_cast(ctx, &generics::upper_bound(bound, from), to)
        }
        (Type::Capture(c), _) => unchecked_cast(ctx, &c.upper, to),
        (_, Type::Parameterized(..) | Type::Member(..)) => {
            if let Some(warn) = side_cast_warning(classes, from, to)? {
                return Ok(warn);
            }
            if let Some(inferred) = generics::narrowing_type(ctx, to, from)? {
                return Ok(!assignable(classes, &inferred, to)?);
            }
            Ok(true)
        }
        _ => Ok(true),
    }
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

    pub(super) fn conditional_type(
        &self,
        a: &Type,
        left: &Expr,
        b: &Type,
        right: &Expr,
        context: ConditionalContext<'_>,
    ) -> Result<Type> {
        let x = wrapper_primitive(a).unwrap_or_else(|| a.clone());
        let y = wrapper_primitive(b).unwrap_or_else(|| b.clone());
        // JLS 15.25 classifies a generic method operand by its type before
        // instantiation, which only matters where the conditional can be a poly
        // expression.
        let poly = matches!(
            context,
            ConditionalContext::Assignment(_)
                | ConditionalContext::Argument(_)
                | ConditionalContext::PendingArgument
        ) && (self.method_variable_result(left) || self.method_variable_result(right));
        let primitive =
            (x.numeric() && y.numeric() || x == Type::Boolean && y == Type::Boolean) && !poly;
        let nullable_primitive = !poly
            && match (&x, &y) {
                (Type::Null, other) | (other, Type::Null) => {
                    other.numeric() || *other == Type::Boolean
                }
                _ => false,
            };
        if let ConditionalContext::Argument(target) = context
            && a == b
            && a.reference()
            && assignable(self.classes, a, target)?
        {
            return Ok(a.clone());
        }
        if let ConditionalContext::Assignment(target) | ConditionalContext::Argument(target) =
            context
            && !primitive
            && !nullable_primitive
        {
            return Ok(target.clone());
        }
        if a == b {
            return Ok(a.clone());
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
            |t: &Type| wrapper(t).map_or_else(|| t.clone(), |(n, _)| Type::Object(n.into()));
        let a = boxed(a);
        let b = boxed(b);
        if assignable(self.classes, &a, &b)? {
            return Ok(b);
        }
        if assignable(self.classes, &b, &a)? {
            return Ok(a);
        }
        if matches!(context, ConditionalContext::StringOperand) {
            return Ok(Type::Object("java/lang/Object".into()));
        }
        generics::common_reference_type(self.classes, &[a, b])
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
            self.unchecked_argument |= unchecked_warning(self.classes, from, to)?;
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
            && unchecked_warning(self.classes, from, to)?
            && !assignable(self.classes, from, to)?
        {
            let order = match expr {
                Some(Expr::Call(_, _, _, _, Some(site))) => site.end,
                Some(Expr::New(_, args, ..) | Expr::Anonymous(_, args)) => args.end,
                Some(Expr::MemberNew(_, new)) => new.args.end,
                _ => offset,
            };
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::Assignment(from.clone(), to.clone(), order),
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
            let unboxed = wrapper_primitive(to);
            let narrow = unboxed.as_ref().unwrap_or(to);
            if self.int_constant_fits(expr, narrow)? {
                return self.convert(narrow, to);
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
        self.convert_at(from, to, offset, Some(expr))
    }

    pub(super) fn convertible(&self, from: &Type, to: &Type, loose: bool) -> Result<bool> {
        if assignable(self.classes, from, to)? || unchecked_conversion(self.classes, from, to)? {
            return Ok(true);
        }
        // javac compares the captured type, where `? super T` with bound T is T itself.
        if let Type::Parameterized(_, args) = from
            && generics::has_wildcard(args)
        {
            let captured = generics::capture_at(self.classes, from.clone(), 0);
            if captured != *from && assignable(self.classes, &captured, to)? {
                return Ok(true);
            }
        }
        if loose {
            if to.reference()
                && let Some((class, _)) = wrapper(from)
            {
                return assignable(self.classes, &Type::Object(class.into()), to);
            }
            if !to.reference()
                && let Some(primitive) = unboxed(from)
            {
                return assignable(self.classes, &primitive, to);
            }
        }
        Ok(false)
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
        if let Some(errors) = self.diagnostics.as_deref_mut() {
            for error in errors.iter_mut().skip(first) {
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
                        let why = why.reason(true);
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
                BodyError::VoidTarget(why, lambda) => (why.reason(lambda.is_some()), String::new()),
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
                Ok(()) if forced => Err(format!(
                    "incompatible types: {}",
                    self.target_errors[&offset.unwrap()].0
                )),
                result => result,
            };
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
        if from.intersection_bounds().is_some()
            && to.reference()
            && !assignable(self.classes, &from.erased(), &to.erased())?
        {
            self.checkcast(&to.erased())?;
        } else if to.reference()
            && let Some((class, _)) = wrapper(from)
        {
            let sig = format!("({})L{class};", from.descriptor());
            self.code.indexed(
                0xb8,
                self.pool.method(class, "valueOf", &sig),
                1 - from.width(),
            );
        } else if !to.reference()
            && let Some(primitive) = unboxed(from)
        {
            let (class, method) = wrapper(&primitive).unwrap();
            if from.intersection_bounds().is_some()
                && from.erased().class_name().as_deref() != Some(class)
            {
                self.checkcast(&Type::Object(class.into()))?;
            }
            let sig = format!("(){}", primitive.descriptor());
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
