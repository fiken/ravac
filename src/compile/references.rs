use super::*;

fn descriptor(params: &[Type], result: &Type) -> String {
    format!(
        "({}){}",
        params.iter().map(Type::descriptor).collect::<String>(),
        result.descriptor()
    )
}

fn lambda_method(name: String, is_static: bool, ret: Type, sam: &Method) -> Method {
    Method {
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        name,
        flags: PRIVATE | 0x1000 | if is_static { STATIC } else { 0 },
        ret,
        exceptions: sam.exceptions.clone(),
        params: vec![],
        final_params: HashSet::new(),
        parameter_annotations: vec![],
        body: vec![],
        override_site: None,
        binary_signature: None,
        annotations: vec![],
    }
}

pub(super) enum ReferenceError {
    Invalid(String),
    /// En hel javac-feil ved referansen.
    Diagnostic(String),
    Other(String),
}

impl From<String> for ReferenceError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

pub(super) enum AbstractMethods<'a> {
    None,
    One(&'a Class, &'a Method),
    Multiple,
}

impl<'a> Context<'a, '_> {
    pub(super) fn functional_method(
        &self,
        interface: &'a Class,
    ) -> Result<(&'a Class, &'a Method)> {
        if interface.flags & INTERFACE == 0 {
            return Err(format!("{} is not a functional interface", interface.name));
        }
        match self.abstract_methods(interface)? {
            AbstractMethods::One(owner, method) => Ok((owner, method)),
            AbstractMethods::None => Err(format!("{} has no abstract method", interface.name)),
            AbstractMethods::Multiple => {
                Err(format!("{} has multiple abstract methods", interface.name))
            }
        }
    }

    /// Rå javac-diagnostikk når `target` ikke er et funksjonelt grensesnitt.
    pub(super) fn functional_target_error(&self, target: &Type) -> Result<Option<String>> {
        let printed = |ty: &Type| crate::diagnostics::TypePrinter::new(self.classes).print(ty);
        let not_functional = |ty: &Type| {
            Ok(Some(format!(
                "compiler.err.prob.found.req: (compiler.misc.not.a.functional.intf: {})",
                printed(ty)
            )))
        };
        let Some(name) = target
            .class_name()
            .filter(|_| !matches!(target, Type::Array(_)))
        else {
            return if target.intersection_bounds().is_some() {
                Ok(None)
            } else {
                not_functional(target)
            };
        };
        let interface = self.classes.get(&name)?;
        if interface.flags & INTERFACE == 0 {
            return not_functional(target);
        }
        let reason = match self.abstract_methods(interface)? {
            AbstractMethods::One(..) => return Ok(None),
            AbstractMethods::None => "no.abstracts",
            AbstractMethods::Multiple => "incompatible.abstracts",
        };
        let symbol = printed(&Type::Object(name.into_owned()));
        Ok(Some(format!(
            "compiler.err.prob.found.req: (compiler.misc.not.a.functional.intf.1: {symbol}, (compiler.misc.{reason}: kindname.interface, {symbol}))"
        )))
    }

    /// Rapporterer et ugyldig funksjonelt mål som posisjonert diagnostikk og
    /// legger `null` på stakken. Gir `false` når feilen må gå som vanlig `Err`.
    pub(super) fn report_functional_target(
        &mut self,
        target: &Type,
        offset: usize,
    ) -> Result<bool> {
        if self.diagnostics.is_none() || self.probing_types {
            return Ok(false);
        }
        let Some(message) = self.functional_target_error(target)? else {
            return Ok(false);
        };
        self.case_error(offset, BodyError::Invocation(message))?;
        self.code.op(0x01, 1);
        Ok(true)
    }

    pub(super) fn abstract_methods(&self, interface: &'a Class) -> Result<AbstractMethods<'a>> {
        let parents = hierarchy::interfaces(interface, &[], self.classes)?;
        let mut seen = HashSet::new();
        let mut found: Option<(&'a Class, &'a Method)> = None;
        for owner in std::iter::once(interface).chain(parents) {
            for method in &owner.methods {
                if method.flags & (STATIC | PRIVATE | 0x0040) != 0 {
                    continue;
                }
                let key = (method.name.as_str(), method.descriptor());
                if matches!(
                    (key.0, key.1.as_str()),
                    ("equals", "(Ljava/lang/Object;)Z")
                        | ("toString", "()Ljava/lang/String;")
                        | ("hashCode", "()I")
                ) {
                    continue;
                }
                let is_abstract = method.flags & ABSTRACT != 0;
                if !seen.insert(key) {
                    // Of abstract methods with one erasure, the function type takes
                    // the subsignature and the most specific return (JLS 9.9).
                    if is_abstract
                        && let Some((_, chosen)) = found
                        && chosen.name == method.name
                        && chosen.descriptor() == method.descriptor()
                        && self.better_signature(method, chosen)?
                    {
                        found = Some((owner, method));
                    }
                    continue;
                }
                if !is_abstract {
                    continue;
                }
                if found.replace((owner, method)).is_some() {
                    return Ok(AbstractMethods::Multiple);
                }
            }
        }
        Ok(found.map_or(AbstractMethods::None, |(owner, method)| {
            AbstractMethods::One(owner, method)
        }))
    }

    /// Whether `a` has raw parameters where `b` has parameterized ones, or the same
    /// parameters and a more specific return type.
    fn better_signature(&self, a: &Method, b: &Method) -> Result<bool> {
        let params = |m: &Method| m.params.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>();
        let (pa, pb) = (params(a), params(b));
        if pa != pb {
            return Ok(pa.iter().zip(&pb).all(|(x, y)| x == y || *x == y.erased()));
        }
        Ok(a.ret != b.ret && assignable(self.classes, &a.ret, &b.ret)?)
    }

    pub(super) fn ground_target(target: &Type) -> Type {
        if let Type::Parameterized(name, args) = target {
            Type::Parameterized(
                name.clone(),
                args.iter()
                    .map(|t| match t {
                        Type::Extends(bound) | Type::Super(bound) => (**bound).clone().read_type(),
                        Type::Wildcard => Type::Object("java/lang/Object".into()),
                        other => other.clone(),
                    })
                    .collect(),
            )
        } else {
            target.clone()
        }
    }

    pub(super) fn functional_signature(
        &self,
        target: &Type,
    ) -> Result<(&'a Method, Vec<Type>, Type)> {
        let interface = self.object(target.clone())?;
        let (declaring, sam) = self.functional_method(interface)?;
        if matches!(target, Type::Object(_))
            && interface
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            return Ok((
                sam,
                sam.params.iter().map(|(_, ty)| ty.erased()).collect(),
                sam.ret.erased(),
            ));
        }
        let ground = Self::ground_target(target);
        let (params, result) = generics::method_types(self.classes, declaring, Some(&ground), sam)?
            .unwrap_or_else(|| {
                (
                    sam.params.iter().map(|(_, t)| t.clone()).collect(),
                    sam.ret.clone(),
                )
            });
        Ok((sam, params, result))
    }

    fn lambda_needs_receiver(&self, lambda: &Lambda) -> Result<bool> {
        if lambda.names.contains("this") {
            return Ok(true);
        }
        for name in &lambda.names {
            if !lambda.params.contains(name)
                && self.slot(name).is_none()
                && self
                    .lexical_field(name)?
                    .is_some_and(|f| f.field.flags & STATIC == 0)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn lambda(&mut self, lambda: &Lambda, target: &Type) -> Result<()> {
        let ground = generics::explicit_lambda_target(self, target, &lambda.explicit_types);
        let target = ground.as_ref().unwrap_or(target);
        if self.report_functional_target(target, lambda.offset)? {
            return Ok(());
        }
        let (sam, params, result) = self.functional_signature(target)?;
        if lambda.params.len() != params.len() {
            return Err("lambda parameter count mismatch".into());
        }
        if !lambda.explicit_types.is_empty() && lambda.explicit_types != params {
            if self.diagnostics.is_some() && !self.probing_types {
                self.case_error(
                    lambda.offset,
                    BodyError::Invocation(
                        "compiler.err.prob.found.req: (compiler.misc.incompatible.arg.types.in.lambda)"
                            .into(),
                    ),
                )?;
                self.code.op(0x01, 1);
                return Ok(());
            }
            return Err(
                "declared lambda parameter types differ from the functional interface".into(),
            );
        }
        for (name, offset) in lambda.params.iter().zip(&lambda.parameter_offsets) {
            if self.slot(name).is_some() && !self.erroneous_local(name)
                || self.forbidden_locals.contains(name)
                || self
                    .inferring
                    .as_ref()
                    .is_some_and(|local| local.name() == name)
            {
                self.duplicate_local(name, *offset)?;
            }
        }
        let is_static = self.before_super
            || self.method.flags & STATIC != 0
            || !self.lambda_needs_receiver(lambda)?;
        let mut captures = vec![];
        let mut method_params = vec![];
        let mut constants = vec![];
        if !is_static {
            captures.push(self.load_this()?);
        }
        let mut implicit = HashSet::new();
        for binary in &lambda.local_constructors {
            for c in self.classes.get(binary)?.local_captures() {
                implicit.insert(&c.local);
            }
        }
        for (name, ty) in &self.locals {
            if name == "this"
                || lambda.params.contains(name)
                || !(lambda.names.contains(name) || implicit.contains(name))
            {
                continue;
            }
            if let Some(value) = self.local_constants.get(name) {
                constants.push((name, ty, value));
                continue;
            }
            self.code.load(self.slot(name).unwrap().0, ty)?;
            captures.push(ty.clone());
            method_params.push((name.clone(), ty.clone()));
        }
        // Before super() a lambda reaches the enclosing instance through the
        // constructor's, which it captures after the locals like javac.
        if self.before_super && self.lambda_needs_receiver(lambda)? {
            let outer = self
                .slot("<outer>")
                .filter(|_| self.method.name == "<init>")
                .or_else(|| self.slot("<capture:<outer>>"));
            if let Some((slot, ty)) = outer {
                self.code.load(slot, &ty)?;
                captures.push(ty.clone());
                method_params.push(("<capture:<outer>>".to_string(), ty));
            }
        }
        let mut method = lambda_method("lambda$".into(), is_static, result.clone(), sam);
        method.flags |= self.method.flags & STRICTFP;
        if let Some(types) = self.functional_throws(target, sam)
            && let Some(names) = generics::exception_names(&types)
        {
            method.exceptions = names;
        }
        let capture_count = method_params.len();
        method_params.extend(lambda.params.iter().cloned().zip(params.iter().cloned()));
        method.params = method_params;
        method
            .parameter_annotations
            .clone_from(&lambda.parameter_annotations);
        if method.parameter_slots() + i32::from(!is_static) > 255 {
            return Err("too many lambda parameters".into());
        }
        let erroneous_captures: Vec<String> = method.params[..capture_count]
            .iter()
            .map(|(name, _)| name)
            .filter(|name| self.erroneous_local(name))
            .cloned()
            .collect();
        let mut inner = Context::new(self.class, self.classes, &method, self.pool);
        if self.classes.lint_try {
            for (name, _) in &method.params[..capture_count] {
                if let Some(used) = self.resource_uses.get(name) {
                    inner.resource_uses.insert(name.clone(), used.clone());
                }
            }
        }
        inner.lexical_method = self.lexical_method;
        inner.probes = self.probes.clone();
        inner.diagnostics = self.diagnostics.as_deref_mut();
        if !is_static {
            inner.declare("this", &Type::Object(self.class.name.clone()))?;
        }
        for (n, t) in &method.params {
            inner.declare(n, t)?;
        }
        for name in &erroneous_captures {
            if let Some(index) = inner.locals.iter().rposition(|(n, _)| n == name) {
                inner.erroneous_locals.insert(index);
            }
        }
        inner.probing_types = self.probing_types;
        inner.before_super = self.before_super;
        inner.capture_context = CaptureKind::Lambda;
        inner.initializer_static = self.initializer_static;
        inner.initializing_field = self.initializing_field;
        inner.inferring.clone_from(&self.inferring);
        inner.in_initializer_block = self.in_initializer_block;
        if inner.initializer_static.is_some() {
            inner.finals.definite.clone_from(&self.finals.definite);
        }
        for (name, _) in &method.params[..capture_count] {
            inner.lambda_inputs.insert(name.clone(), Vec::new());
            if self.finals.unassigned.contains(name) || self.initializing.as_ref() == Some(name) {
                inner.finals.unassigned.insert(name.clone());
            }
            let final_kind = self.final_locals.get(name).map(|v| v.1).or_else(|| {
                self.method
                    .final_params
                    .contains(name)
                    .then_some(AssignmentError::FinalParameter)
            });
            if let Some(kind) = final_kind {
                inner.final_locals.insert(name.clone(), (0, kind));
            }
        }
        for (name, ty, value) in constants {
            let slot = inner.declare(name, ty)?;
            inner.code.literal(value, inner.pool);
            inner.code.store(slot, ty)?;
            inner.local_constants.insert(name.clone(), value.clone());
            inner
                .final_locals
                .insert(name.clone(), (0, AssignmentError::FinalLocal));
        }
        inner.forbidden_locals.extend(
            self.locals
                .iter()
                .filter(|(n, _)| !n.starts_with('<'))
                .map(|(n, _)| n.clone()),
        );
        inner
            .forbidden_locals
            .extend(self.forbidden_locals.iter().cloned());
        inner.source_line(Some(lambda.body_offset));
        match &lambda.body {
            LambdaBody::Value(expr) => {
                if result == Type::Void {
                    if let Some(offset) = lambda.statement_error {
                        if let Some(errors) = &mut inner.diagnostics {
                            errors.push(BodyDiagnostic {
                                offset,
                                kind: BodyError::LambdaStatementExpected,
                            });
                        } else {
                            return Err("void lambda needs a statement expression".into());
                        }
                    } else {
                        match inner.expr(expr)?.width() {
                            1 => inner.code.op(0x57, -1),
                            2 => inner.code.op(0x58, -2),
                            _ => {}
                        }
                    }
                } else {
                    let first = inner.diagnostic_count();
                    inner.checked_assignment(expr, &result)?;
                    inner.wrap_lambda_returns(first);
                }
                inner.emit_return()?;
            }
            LambdaBody::Block(stmts) => {
                if inner.statements(stmts)? {
                    if result != Type::Void {
                        return Err("lambda can finish without returning a value".into());
                    }
                    inner.emit_return()?;
                }
            }
        }
        let code = inner.code;
        let writes = inner.reassigned;
        for (name, sites) in inner.lambda_inputs {
            if writes.contains(&name) {
                self.mark_reassigned(&name)?;
            }
            if !sites.is_empty() {
                self.remember_capture(&name, sites.into_iter())?;
            }
        }
        let interface = self.class.flags & INTERFACE != 0;
        let member = self.shared_synthetic(std::ptr::from_ref(lambda) as usize, method, code);
        let kind = if is_static {
            6
        } else if self.classes.target_level < 11 {
            7
        } else if interface {
            9
        } else {
            5
        };
        let index = self.pool.lambda_factory(
            &sam.name,
            &descriptor(&captures, target),
            &sam.descriptor(),
            (kind, member),
            &descriptor(&params, &result),
        )?;
        self.code
            .invoke_dynamic(index, 1 - captures.iter().map(Type::width).sum::<i32>());
        Ok(())
    }
    fn reference_class(&self, ty: &Type) -> Result<&'a Class> {
        if matches!(ty, Type::Array(_)) {
            self.classes.get("java/lang/Object")
        } else {
            self.object(ty.clone())
        }
    }

    fn array_reference_methods(
        &self,
        array: &Type,
        name: &str,
        arity: Option<usize>,
    ) -> Result<Vec<calls::Candidate<'a>>> {
        let object = self.classes.get("java/lang/Object")?;
        let mut methods =
            self.lookup_class_methods_from(Some(object), object, None, name, arity)?;
        methods.retain(|m| m.name == "clone" || (m.name != "<init>" && m.flags & PUBLIC != 0));
        for m in &mut methods {
            m.access_from = self.class;
            if name == "clone" {
                m.result = array.clone();
                m.inferred_exceptions = Some(Vec::new());
                m.fixed_parameters = true;
            }
        }
        Ok(methods)
    }

    pub(super) fn referenced_method(
        &self,
        base: &Expr,
        owner_type: &Type,
        name: &str,
        params: &[Type],
        qualified: bool,
        super_target: Option<SuperReceiver<'a>>,
    ) -> std::result::Result<(calls::Candidate<'a>, bool), ReferenceError> {
        let owner = self.reference_class(owner_type)?;
        let constructor = name == "<init>";
        if constructor
            && (!qualified
                || matches!(owner_type, Type::Variable(..))
                || owner.flags & (ABSTRACT | ENUM | INTERFACE) != 0)
        {
            return Err(format!("invalid constructor reference to {}", owner.name).into());
        }
        let mut possibilities = vec![(qualified && !constructor, owner_type, params)];
        if qualified
            && !constructor
            && let Some((first, rest)) = params.split_first()
            && assignable(self.classes, first, owner_type)?
        {
            possibilities.push((false, first, rest));
        }
        let mut candidates = vec![];
        for (is_static, receiver, args) in possibilities {
            if is_static && matches!(owner_type, Type::Parameterized(..)) {
                continue;
            }
            let captured;
            let receiver = if !constructor && !is_static {
                captured = generics::capture_conversion(self.classes, receiver.clone(), base);
                &captured
            } else {
                receiver
            };
            let methods = if matches!(owner_type, Type::Array(_)) {
                self.array_reference_methods(owner_type, name, Some(args.len()))?
            } else if let Some(target) = super_target {
                self.lookup_super_methods(target, Some(receiver), name, args.len())?
            } else if owner_type.intersection_bounds().is_some() {
                self.lookup_candidates(owner, Some(owner_type), name, Some(args.len()))?
            } else if qualified {
                self.lookup_class_methods(owner, Some(receiver), name, args.len())?
            } else {
                self.lookup_candidates(owner, Some(receiver), name, Some(args.len()))?
            };
            for mut method in methods {
                if (method.flags & STATIC != 0) == is_static {
                    if !method.fixed_parameters
                        && let Some(call) = generics::from_arguments(
                            self.classes,
                            method.owner,
                            Some(receiver),
                            &method,
                            args,
                            CallContext::Infer,
                        )
                    {
                        method.params = call.params;
                        method.result = call.result;
                        if call.exceptions.is_some() {
                            method.inferred_exceptions = call.exceptions;
                        }
                    }
                    if constructor {
                        method.result = owner_type.clone();
                        if !args.is_empty()
                            && matches!(owner_type, Type::Object(_))
                            && let Some(inferred) = generics::diamond_from_arguments(
                                self.classes,
                                owner,
                                Some(receiver),
                                &method,
                                args,
                            )
                            && let Some((parameters, _)) = generics::method_types(
                                self.classes,
                                owner,
                                Some(&inferred),
                                &method,
                            )?
                        {
                            method.params = parameters;
                            method.result = inferred;
                        }
                    }
                    candidates.push((method, args));
                }
            }
        }
        let mut hidden = None;
        for (loose, expand) in [(false, false), (true, false), (true, true)] {
            let mut applicable = vec![];
            for (method, args) in &candidates {
                if let Some(params) = method.parameters_for(args.len(), expand)?
                    && self.compatible(args, &params, loose)?
                {
                    if super_target.is_none()
                        && !constructor
                        && !matches!(owner_type, Type::Array(_))
                        && method.flags & (PROTECTED | STATIC) == PROTECTED
                        && method.owner.name.rsplit_once('/').map(|p| p.0)
                            != method.access_from.name.rsplit_once('/').map(|p| p.0)
                        && !self
                            .classes
                            .is_subtype(&owner.name, &method.access_from.name)?
                    {
                        hidden = Some(method);
                    } else {
                        applicable.push((method, params));
                    }
                }
            }
            if applicable.is_empty() {
                continue;
            }
            let mut best = None;
            for (method, types) in &applicable {
                let mut specific = true;
                for (candidate, other) in &applicable {
                    if types.len() != other.len()
                        || !self.at_least_as_specific(method, types, candidate, other, expand)?
                    {
                        specific = false;
                        break;
                    }
                }
                if specific && best.replace(*method).is_some() {
                    return Err(format!("ambiguous method reference {name}").into());
                }
            }
            let mut method = best
                .ok_or_else(|| format!("ambiguous method reference {name}"))?
                .clone();
            if method.name == "getClass" && method.owner.name == "java/lang/Object" {
                method.result = owner_type.runtime_class_type();
                method.fixed_parameters = true;
            }
            if let Some(target) = super_target {
                if let Some(message) = self.check_super_method(target, &method, params.len())? {
                    return Err(ReferenceError::Diagnostic(message));
                }
            }
            return Ok((method, expand));
        }
        if let Some(method) = hidden {
            let symbol = crate::diagnostics::method_symbol(self.classes, method, name);
            let owner = self.classes.qualified_name(&method.owner.name);
            return Err(ReferenceError::Invalid(format!(
                "(compiler.misc.invalid.mref: kindname.method, (compiler.misc.report.access: {symbol}, protected, {owner}))"
            )));
        }
        Err(format!("no compatible method reference {name}").into())
    }

    pub(super) fn functional_throws(&self, target: &Type, sam: &Method) -> Option<Vec<Type>> {
        if sam.exceptions.is_empty() {
            return None;
        }
        let interface = self.object(target.clone()).ok()?;
        let (owner, _) = self.functional_method(interface).ok()?;
        let declared = generics::receiver_throws(self.classes, owner, Some(target), sam);
        if owner.name == interface.name {
            return declared;
        }
        let clause = |method: &Method| {
            method
                .exceptions
                .iter()
                .cloned()
                .map(Type::Object)
                .collect::<Vec<_>>()
        };
        let mut common = declared.unwrap_or_else(|| clause(sam));
        let descriptor = sam.descriptor();
        for parent in hierarchy::interfaces(interface, &[], self.classes).ok()? {
            for method in &parent.methods {
                if method.flags & ABSTRACT == 0
                    || method.name != sam.name
                    || std::ptr::eq(method, sam)
                    || method.descriptor() != descriptor
                {
                    continue;
                }
                let other = generics::receiver_throws(self.classes, parent, Some(target), method)
                    .unwrap_or_else(|| clause(method));
                common =
                    calls::intersect_throws(&common, &other, |a, b| assignable(self.classes, a, b))
                        .ok()?;
                if common.is_empty() {
                    return Some(common);
                }
            }
        }
        Some(common)
    }

    pub(super) fn callback_checked_exceptions(
        &self,
        arg: &Expr,
        formal: &Type,
        variable: &Type,
    ) -> Option<Vec<Type>> {
        let (sam, params, result) = self.functional_signature(formal).ok()?;
        let allowed = self.functional_throws(formal, sam)?;
        if !allowed.contains(variable) {
            return None;
        }
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let thrown = match arg {
            Expr::Lambda(lambda) => {
                let result = if result.signature().contains('#') {
                    result.erased()
                } else {
                    result
                };
                let method = lambda_method(
                    "<lambda>".into(),
                    self.method.flags & STATIC != 0,
                    result.clone(),
                    sam,
                );
                probe.method = &method;
                probe.before_super = false;
                probe.catches = vec!["java/lang/Throwable".into()];
                probe.thrown = Some(vec![]);
                for (name, ty) in lambda.params.iter().zip(&params) {
                    probe.declare(name, ty).ok()?;
                }
                match &lambda.body {
                    LambdaBody::Value(expr) if result == Type::Void => {
                        if lambda.statement_error.is_some() {
                            return None;
                        }
                        probe.expr(expr).ok()?;
                    }
                    LambdaBody::Value(expr) => probe.checked_assignment(expr, &result).ok()?,
                    LambdaBody::Block(body) => {
                        probe.block(body).ok()?;
                    }
                }
                probe
                    .thrown
                    .take()?
                    .into_iter()
                    .filter_map(|event| event.ty.class_name().map(|n| n.into_owned()))
                    .collect::<HashSet<_>>()
            }
            Expr::MethodReference(base, name, _) => {
                let (owner, qualified, super_target) = probe.reference_receiver(base, None).ok()?;
                let (m, _) = self
                    .referenced_method(base, &owner, name, &params, qualified, super_target)
                    .ok()?;
                m.inferred_exceptions
                    .as_ref()
                    .unwrap_or(&m.exceptions)
                    .iter()
                    .cloned()
                    .collect()
            }
            _ => return None,
        };
        let mut lower = Vec::new();
        for name in thrown {
            if self
                .classes
                .is_subtype(&name, "java/lang/RuntimeException")
                .ok()?
                || self.classes.is_subtype(&name, "java/lang/Error").ok()?
            {
                continue;
            }
            let ty = Type::Object(name);
            if !allowed
                .iter()
                .filter(|t| !t.signature().contains('#'))
                .any(|bound| assignable(self.classes, &ty, bound).unwrap_or(false))
            {
                lower.push(ty);
            }
        }
        Some(lower)
    }

    pub(super) fn probe_return(&mut self, expr: &Expr) -> Result<Type> {
        let start = self.inferred_returns.as_ref().unwrap().len();
        let value = match expr {
            Expr::Conditional(condition, yes, no, offsets) => self.conditional_value(
                condition,
                yes,
                no,
                Some(offsets),
                ConditionalContext::ReturnEvidence,
            )?,
            Expr::Switch(switch) => self.switch_value(switch, YieldContext::ReturnEvidence)?,
            _ => self.invocation_expr(expr, CallContext::Evidence)?,
        };
        if matches!(expr, Expr::Conditional(..) | Expr::Switch(_)) {
            if value.reference() && conversions::unboxed(&value).is_none() {
                return Ok(value);
            }
            self.inferred_returns.as_mut().unwrap().truncate(start);
        }
        if value != Type::Null {
            let boxed = conversions::wrapper(&value)
                .map_or_else(|| value.clone(), |(n, _)| Type::Object(n.into()));
            self.inferred_returns.as_mut().unwrap().push(boxed);
        }
        Ok(value)
    }

    pub(super) fn lambda_returns(
        &self,
        lambda: &Lambda,
        params: &[Type],
        sam: &Method,
    ) -> Option<Vec<Type>> {
        self.probe_lambda(
            lambda,
            probes::Query::Returns(params.to_vec(), sam.exceptions.clone()),
            |p| &mut p.returns,
            || {
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                let block_method;
                probe.catches.clone_from(&sam.exceptions);
                if lambda.params.len() != params.len() {
                    return None;
                }
                for (name, input) in lambda.params.iter().zip(params) {
                    probe.declare(name, input).ok()?;
                }
                probe.inferred_returns = Some(vec![]);
                match &lambda.body {
                    LambdaBody::Value(body) => {
                        probe.probe_return(body).ok()?;
                    }
                    LambdaBody::Block(statements) => {
                        block_method = lambda_method(
                            "<lambda>".into(),
                            self.before_super || self.method.flags & STATIC != 0,
                            Type::Object("java/lang/Object".into()),
                            sam,
                        );
                        probe.method = &block_method;
                        probe.before_super = false;
                        if probe.block(statements).ok()? {
                            return None;
                        }
                    }
                }
                probe.inferred_returns
            },
        )
    }

    pub(super) fn callback_result(
        &self,
        method: &Method,
        arg: &Expr,
        formal: &Type,
        variable: &Type,
    ) -> Option<Type> {
        let (sam, params, result) = self.functional_signature(formal).ok()?;
        if !result.signature().contains(&variable.signature())
            || params.iter().any(|t| t.signature().contains('#'))
        {
            return None;
        }
        let output = match arg {
            Expr::Lambda(lambda) => {
                let returns = self.lambda_returns(lambda, &params, sam)?;
                if returns.is_empty() {
                    return generics::callback_default(method, variable);
                }
                let bounds: Vec<_> = returns
                    .iter()
                    .filter_map(|t| generics::callback_binding(self.classes, &result, t, variable))
                    .map(Type::read_type)
                    .collect();
                return generics::callback_return_type(self.classes, bounds);
            }
            Expr::ArrayConstructor(array, _)
                if params.len() == 1 && self.convertible(&params[0], &Type::Int, true).ok()? =>
            {
                array.clone()
            }
            Expr::MethodReference(base, name, _) => {
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                let (owner, qualified, super_target) = probe.reference_receiver(base, None).ok()?;
                self.referenced_method(base, &owner, name, &params, qualified, super_target)
                    .ok()?
                    .0
                    .result
            }
            _ => return None,
        };
        if output == Type::Null {
            return generics::callback_default(method, variable);
        }
        let output = if let Some((class, _)) = conversions::wrapper(&output) {
            Type::Object(class.into())
        } else {
            output
        };
        generics::callback_binding(self.classes, &result, &output, variable)
    }

    pub(super) fn exact_reference_result(&self, base: &Expr, name: &str) -> Option<Type> {
        let (ty, qualified, super_target) = self
            .type_probe(&mut Pool::default())
            .reference_receiver(base, None)
            .ok()?;
        let owner = self.reference_class(&ty).ok()?;
        if name == "<init>"
            && matches!(ty, Type::Object(_))
            && owner
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            return None;
        }
        let methods = if matches!(ty, Type::Array(_)) {
            self.array_reference_methods(&ty, name, None)
        } else if let Some(target) = super_target {
            self.lookup_class_methods_from(Some(target.host), owner, Some(&ty), name, None)
        } else {
            self.lookup_candidates(owner, Some(&ty), name, None)
        }
        .ok()?;
        let mut members = methods
            .iter()
            .filter(|m| qualified || m.flags & STATIC == 0);
        let method = members.next()?;
        if members.next().is_some()
            || method.flags & VARARGS != 0
            || method
                .binary_signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            return None;
        }
        Some(if name == "<init>" {
            ty
        } else if name == "getClass" && method.owner.name == "java/lang/Object" {
            ty.runtime_class_type()
        } else {
            method.result.clone()
        })
    }

    pub(super) fn reference_inputs(
        &self,
        base: &Expr,
        name: &str,
        arity: usize,
    ) -> Option<Vec<Type>> {
        let (ty, qualified, super_target) = self
            .type_probe(&mut Pool::default())
            .reference_receiver(base, None)
            .ok()?;
        let owner = self.reference_class(&ty).ok()?;
        let mut found = None;
        for unbound in [false, true] {
            if unbound && (arity == 0 || !qualified || name == "<init>") {
                continue;
            }
            let n = arity - usize::from(unbound);
            let static_call = qualified && !unbound && name != "<init>";
            if static_call && matches!(ty, Type::Parameterized(..)) {
                continue;
            }
            let methods = match super_target {
                Some(target) => self.lookup_super_methods(target, Some(&ty), name, n),
                None if matches!(ty, Type::Array(_)) => {
                    self.array_reference_methods(&ty, name, Some(n))
                }
                None => self.lookup_candidates(owner, Some(&ty), name, Some(n)),
            }
            .ok()?;
            for m in methods {
                if (m.flags & STATIC != 0) != static_call {
                    continue;
                }
                if found.is_some() || m.flags & VARARGS != 0 {
                    return None;
                }
                let mut params = m.params;
                if unbound {
                    params.insert(0, ty.clone());
                }
                found = Some(params);
            }
        }
        found
    }

    /// Whether `base::name` is an exact method reference (JLS 15.13.1): its type
    /// has exactly one such member, neither variable arity nor generic.
    pub(super) fn exact_reference(&self, base: &Expr, name: &str) -> bool {
        let Ok((ty, _, None)) = self
            .type_probe(&mut Pool::default())
            .reference_receiver(base, None)
        else {
            return false;
        };
        if matches!(ty, Type::Array(_)) {
            return false;
        }
        let Ok(owner) = self.reference_class(&ty) else {
            return false;
        };
        if name == "<init>"
            && !matches!(ty, Type::Parameterized(..))
            && owner
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            return false;
        }
        match self.lookup_candidates(owner, Some(&ty), name, None) {
            Ok(methods) => match methods.as_slice() {
                [only] => only.flags & VARARGS == 0 && !only.generic(),
                _ => false,
            },
            Err(_) => false,
        }
    }

    pub(super) fn infer_callback(
        &self,
        method: &mut calls::Candidate<'a>,
        receiver: Option<&Type>,
        arg: &Expr,
    ) -> Result<()> {
        let Some(initial) =
            generics::callback_call(self.classes, method.owner, receiver, method, None)?
        else {
            return Ok(());
        };
        let Some(output) = self.callback_result(method, arg, &initial.parameter, &initial.variable)
        else {
            return Ok(());
        };
        if let Some(call) =
            generics::callback_call(self.classes, method.owner, receiver, method, Some(&output))?
        {
            method.params = vec![call.parameter];
            method.result = call.result;
            method.inferred_exceptions = Some(call.exceptions);
        }
        Ok(())
    }

    pub(super) fn array_constructor(&mut self, array: &Type, target: &Type) -> Result<()> {
        let key = std::ptr::from_ref(array) as usize;
        let (sam, params, result) = self.functional_signature(target)?;
        if params.len() != 1
            || !self.convertible(&params[0], &Type::Int, true)?
            || result != Type::Void && !self.convertible(array, &result, true)?
        {
            return Err("incompatible array constructor reference".into());
        }
        check_type(array, self.classes)?;
        let method = Method {
            deprecated: false,
            binary_metadata: None,
            source_span: None,
            name: "lambda$".into(),
            flags: PRIVATE | STATIC | 0x1000 | (self.method.flags & STRICTFP),
            params: vec![("length".into(), Type::Int)],
            ret: array.clone(),
            annotations: vec![],
            parameter_annotations: vec![],
            final_params: Default::default(),
            body: vec![],
            override_site: None,
            exceptions: vec![],
            binary_signature: None,
        };
        let mut code = Code::default();
        code.local(0x15, 0, 1)?;
        code.max_locals = 1;
        code.new_array(&array.descriptor(), self.pool)?;
        code.op(0xb0, -1);
        let member = self.shared_synthetic(key, method, code);
        let index = self.pool.lambda_factory(
            &sam.name,
            &descriptor(&[], target),
            &sam.descriptor(),
            (6, member),
            &descriptor(&params, &result),
        )?;
        self.code.invoke_dynamic(index, 1);
        Ok(())
    }
    fn lambda_name(&mut self) -> String {
        self.pool.lambda_name(self.class, &self.lexical_method.name)
    }

    /// Initialiserere og `finally`-blokker kompileres én gang per kopi, men javac lager én
    /// syntetisk metode per lambda eller metodereferanse. `key` identifiserer kildeuttrykket.
    fn shared_synthetic(&mut self, key: usize, mut method: Method, code: Code) -> u16 {
        let signature = format!("{}{}", method.flags & STATIC, method.descriptor());
        if let Some(member) = self.pool.synthetic_body(key, &signature) {
            return member;
        }
        method.name = self.lambda_name();
        let member = self.synthetic_member(method, code);
        self.pool.remember_synthetic_body(key, signature, member);
        member
    }
    fn synthetic_member(&mut self, method: Method, code: Code) -> u16 {
        let member = if self.class.flags & INTERFACE != 0 {
            self.pool
                .interface_method(&self.class.name, &method.name, &method.descriptor())
        } else {
            self.pool
                .method(&self.class.name, &method.name, &method.descriptor())
        };
        self.pool.add_synthetic(method, code);
        member
    }

    #[allow(clippy::too_many_arguments)]
    fn reference_adapter(
        &mut self,
        key: usize,
        target: &calls::Candidate<'_>,
        inputs: &[Type],
        result: &Type,
        sam: &Method,
        expand: bool,
        bridge: Option<u16>,
    ) -> Result<u16> {
        let owner = &target.binary_owner().name;
        let constructor = target.name == "<init>";
        let instance = !constructor && target.flags & STATIC == 0;
        let outer = constructor && target.qualifier.outer_instance().is_some();
        let mut adapter = lambda_method("lambda$".into(), true, result.clone(), sam);
        adapter.flags |= self.method.flags & STRICTFP;
        adapter.params = inputs
            .iter()
            .enumerate()
            .map(|(i, t)| (format!("arg{i}"), t.clone()))
            .collect();
        let mut inner = Context::new(self.class, self.classes, &adapter, self.pool);
        if constructor {
            inner.code.indexed(0xbb, inner.pool.class(owner), 1);
            inner.code.op(0x59, 1);
            if outer {
                inner.code.load(0, &inputs[0])?;
            }
        } else if instance {
            inner.code.load(0, &inputs[0])?;
            inner.convert(&inputs[0], &Type::Object(owner.clone()))?;
        }
        let start = usize::from(instance || outer);
        let hidden = if constructor {
            target.owner.local_captures().count()
        } else {
            0
        };
        let args = &inputs[start + hidden..];
        let mut slot = inputs[..start + hidden]
            .iter()
            .map(|t| t.width() as usize)
            .sum();
        let mut loads = vec![];
        for arg in args {
            let mut load = Code::default();
            load.load(slot, arg)?;
            loads.push(load);
            slot += arg.width() as usize;
        }
        inner.emit_arguments(target, args, loads, expand)?;
        let interface = target.binary_owner().flags & INTERFACE != 0;
        let mut capture_slot = start;
        for ty in &inputs[start..start + hidden] {
            inner.code.load(capture_slot, ty)?;
            capture_slot += ty.width() as usize;
        }
        let constructor_call = constructor.then(|| inner.constructor_target(target.owner, target));
        let member = if let Some((desc, _)) = &constructor_call {
            inner.pool.method(owner, "<init>", desc)
        } else if let Some(index) = bridge {
            index
        } else if interface {
            inner
                .pool
                .interface_method(owner, &target.name, &target.descriptor())
        } else {
            inner.pool.method(
                owner,
                &target.name,
                &target.qualifier.binary_descriptor(target),
            )
        };
        let delta = target.ret.width()
            - i32::from(instance || constructor)
            - constructor_call.map_or(target.parameter_slots(), |(_, slots)| slots);
        let special = instance
            && bridge.is_none()
            && self.classes.target_level < 11
            && target.flags & PRIVATE != 0;
        if interface && instance && !special && bridge.is_none() {
            inner
                .code
                .invoke_interface(member, target.parameter_slots() as usize, delta)?;
        } else {
            let opcode = if constructor || special {
                0xb7
            } else if instance && bridge.is_none() {
                0xb6
            } else {
                0xb8
            };
            inner.code.indexed(opcode, member, delta);
        }
        if *result == Type::Void {
            match target.result.width() {
                1 => inner.code.op(0x57, -1),
                2 => inner.code.op(0x58, -2),
                _ => {}
            }
        } else {
            if !constructor && target.ret.descriptor() != target.result.descriptor() {
                inner.checkcast(&target.result)?;
            }
            inner.convert(&target.result, result)?;
        }
        inner.emit_return()?;
        let code = inner.code;
        Ok(self.shared_synthetic(key, adapter, code))
    }

    pub(super) fn reference_receiver(
        &mut self,
        base: &Expr,
        constructor_target: Option<&Type>,
    ) -> Result<(Type, bool, Option<SuperReceiver<'a>>)> {
        if let Expr::Super(qualifier) = base {
            let target = self.super_receiver(qualifier.as_ref())?;
            return Ok((self.load_super_receiver(target)?, false, Some(target)));
        }
        if let Expr::TypeQualifier(ty, offset) = base {
            if let Type::Variable(name, _) = ty
                && constructor_target.is_none()
                && self.bound_name(name)?
            {
                let value = self.expr(&Expr::Name(name.clone(), Some(*offset)))?;
                return Ok((value, false, None));
            }
            check_type(ty, self.classes)?;
            return Ok((ty.clone(), true, None));
        }
        if let Some(owner) = self.class_qualifier(base)? {
            let ty = match constructor_target {
                Some(target) => generics::constructed_type(self.classes, owner, target)?,
                None => Type::Object(owner.name.clone()),
            };
            Ok((ty, true, None))
        } else {
            Ok((self.expr(base)?, false, None))
        }
    }
    fn infer_reference_result(
        &self,
        method: &mut calls::Candidate<'_>,
        owner_type: &Type,
        actual: &[Type],
        result: &Type,
    ) {
        if !method.fixed_parameters
            && method.name != "<init>"
            && let Some(call) = generics::from_arguments(
                self.classes,
                method.owner,
                Some(owner_type),
                method,
                actual,
                CallContext::ReferenceResult(result),
            )
        {
            method.result = call.result;
            method.inferred_exceptions = call
                .exceptions
                .or_else(|| method.inferred_exceptions.take());
        }
    }

    pub(super) fn reference_return_type(
        &self,
        base: &Expr,
        name: &str,
        params: &[Type],
        result: &Type,
    ) -> std::result::Result<Type, ReferenceError> {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let (owner, qualified, super_target) =
            probe.reference_receiver(base, (name == "<init>").then_some(result))?;
        let (mut method, _) =
            self.referenced_method(base, &owner, name, params, qualified, super_target)?;
        let unbound = qualified && method.flags & STATIC == 0 && name != "<init>";
        self.infer_reference_result(&mut method, &owner, &params[usize::from(unbound)..], result);
        Ok(method.result)
    }

    fn reference_diagnostic(
        &mut self,
        offset: usize,
        qualified: bool,
        message: String,
    ) -> Result<()> {
        self.case_error(offset, BodyError::Invocation(message))?;
        if !qualified {
            self.code.op(0x57, -1);
        }
        self.code.op(0x01, 1);
        Ok(())
    }

    pub(super) fn method_reference(
        &mut self,
        base: &Expr,
        name: &str,
        target: &Type,
        offset: usize,
        argument: bool,
    ) -> Result<()> {
        if !argument && self.report_functional_target(target, offset)? {
            return Ok(());
        }
        let key = std::ptr::from_ref(base) as usize;
        let (sam, params, result) = self.functional_signature(target)?;
        let (owner_type, qualified, super_target) =
            self.reference_receiver(base, (name == "<init>").then_some(&result))?;
        if name == "<init>"
            && qualified
            && let Type::Variable(var, _) = &owner_type
        {
            return self.reference_diagnostic(offset, true, format!("compiler.err.type.found.req: (compiler.misc.type.parameter: {var}), (compiler.misc.type.req.class.array)"));
        }
        let receiver = self.reference_class(&owner_type)?;
        let (mut method, expand) =
            match self.referenced_method(base, &owner_type, name, &params, qualified, super_target)
            {
                Ok(found) => found,
                Err(error) => {
                    let recover = !argument && self.diagnostics.is_some() && !self.probing_types;
                    let reason = match error {
                        ReferenceError::Invalid(reason) if recover => reason,
                        ReferenceError::Diagnostic(message) if recover => {
                            return self.reference_diagnostic(offset, qualified, message);
                        }
                        ReferenceError::Other(_)
                            if recover
                                && qualified
                                && name == "<init>"
                                && receiver.flags & (ABSTRACT | ENUM | INTERFACE) == 0
                                && let Some(reason) = self.constructor_reference_error(
                                    receiver,
                                    &owner_type,
                                    &params,
                                    base,
                                )? =>
                        {
                            reason
                        }
                        ReferenceError::Other(message)
                        | ReferenceError::Invalid(message)
                        | ReferenceError::Diagnostic(message) => {
                            return Err(message);
                        }
                    };
                    return self.reference_diagnostic(
                        offset,
                        qualified,
                        format!("compiler.err.prob.found.req: {reason}"),
                    );
                }
            };
        if self.pool.emitting {
            crate::lint::deprecation::method(
                self.classes,
                self.class,
                method.owner,
                &method,
                Some(offset),
            );
        }
        let unbound = qualified && method.flags & STATIC == 0 && name != "<init>";
        if self.pool.emitting
            && let Some(offset) = base.member_offset()
        {
            method.report_raw_call(self.classes, offset);
            if self.classes.rawtypes
                && unbound
                && matches!(owner_type, Type::Object(_))
                && matches!(
                    generics::as_super(self.classes, &params[0], &receiver.name)?,
                    Some(Type::Object(_))
                )
            {
                self.classes
                    .warnings
                    .borrow_mut()
                    .push(crate::lint::Warning {
                        offset,
                        kind: crate::lint::WarningKind::RawType(receiver.name.clone()),
                    });
            }
        }
        let actual = &params[usize::from(unbound)..];
        self.infer_reference_result(&mut method, &owner_type, actual, &result);
        if result != Type::Void && !self.convertible(&method.result, &result, true)? {
            if !argument
                && !self.probing_types
                && self.diagnostics.is_some()
                && let Some(reason) = self.conversion_reason(&method.result, &result)?
            {
                return self.reference_diagnostic(offset, qualified, format!("compiler.err.prob.found.req: (compiler.misc.incompatible.ret.type.in.mref: {reason})"));
            }
            return Err(format!(
                "incompatible return type for method reference {name}"
            ));
        }
        let allowed_names = self
            .functional_throws(target, sam)
            .and_then(|ts| generics::exception_names(&ts));
        let exceptions = method
            .inferred_exceptions
            .as_ref()
            .unwrap_or(&method.exceptions);
        for exception in exceptions {
            let mut allowed = false;
            for bound in allowed_names
                .as_ref()
                .unwrap_or(&sam.exceptions)
                .iter()
                .map(String::as_str)
                .chain(["java/lang/RuntimeException", "java/lang/Error"])
            {
                allowed |= self.classes.is_subtype(exception, bound)?;
            }
            if !allowed && !self.probing_types {
                if self.diagnostics.is_some() {
                    let types = exceptions
                        .iter()
                        .map(|n| self.classes.qualified_name(n))
                        .collect::<Vec<_>>()
                        .join(",");
                    return self.reference_diagnostic(
                        offset,
                        qualified,
                        format!("compiler.err.incompatible.thrown.types.in.mref: {types}"),
                    );
                }
                return Err(format!(
                    "unhandled checked exception {exception} in method reference"
                ));
            }
        }
        let mut captures = vec![];
        if let Some(target) = super_target {
            captures.push(Type::Object(target.host.name.clone()));
        } else if !qualified {
            self.check_not_null();
            captures.push(owner_type);
        } else if name == "<init>"
            && let Some(outer) = receiver.outer_instance()
        {
            self.load_enclosing_instance(receiver)?;
            captures.push(Type::Object(outer.into()));
        }
        if name == "<init>" {
            for c in receiver.local_captures() {
                self.load_capture_argument(receiver, c)?;
                captures.push(c.field.ty.clone());
            }
        }
        let is_static = method.flags & STATIC != 0;
        let bridge = if let Some(target) = super_target {
            Some(self.super_call_index(target, &method))
        } else {
            (method.access_from.name != self.class.name).then(|| self.protected_call_index(&method))
        };
        let unbox_erased = !result.reference()
            && result != Type::Void
            && method.ret.reference()
            && method.ret.descriptor() != method.result.descriptor();
        let implementation = if name == "clone"
            && matches!(method.result, Type::Array(_))
            && method.owner.name == "java/lang/Object"
        {
            let array = &method.result;
            let mut adapter = lambda_method("lambda$".into(), true, array.clone(), sam);
            adapter.exceptions.clear();
            adapter.params.push(("array".into(), array.clone()));
            let mut code = Code::default();
            code.load(0, array)?;
            code.clone_array(array, self.pool);
            code.op(0xb0, -1);
            (6, self.shared_synthetic(key, adapter, code))
        } else if expand
            || (name == "<init>" && receiver.local_captures().next().is_some())
            || name == "<init>"
                && self.classes.target_level < 11
                && method.flags & PRIVATE != 0
                && self.class.name != method.owner.name
            || unbox_erased
            || captures
                .iter()
                .chain(&params)
                .chain(std::iter::once(&result))
                .any(|t| t.intersection_bounds().is_some())
        {
            let inputs: Vec<_> = captures.iter().chain(&params).cloned().collect();
            (
                6,
                self.reference_adapter(key, &method, &inputs, &result, sam, expand, bridge)?,
            )
        } else if let Some(index) = bridge {
            (6, index)
        } else {
            let interface = method.binary_owner().flags & INTERFACE != 0;
            let kind = if name == "<init>" {
                8
            } else if is_static {
                6
            } else if self.classes.target_level < 11 && method.flags & PRIVATE != 0 {
                7
            } else if interface {
                9
            } else {
                5
            };
            let member = if interface {
                self.pool
                    .interface_method(&receiver.name, name, &method.descriptor())
            } else {
                self.pool.method(
                    &method.binary_owner().name,
                    name,
                    &receiver.binary_descriptor(&method),
                )
            };
            (kind, member)
        };
        let index = self.pool.lambda_factory(
            &sam.name,
            &descriptor(&captures, target),
            &sam.descriptor(),
            implementation,
            &descriptor(&params, &result),
        )?;
        self.code
            .invoke_dynamic(index, 1 - captures.iter().map(Type::width).sum::<i32>());
        Ok(())
    }
}
