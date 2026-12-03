use super::*;

#[derive(Clone)]
pub(super) struct Candidate<'a> {
    method: &'a Method,
    raw_receiver: bool,
    pub(super) fixed_parameters: bool,
    pub(super) inferred_exceptions: Option<Vec<String>>,
    pub(super) access_from: &'a Class,
    pub(super) owner: &'a Class,
    pub(super) qualifier: &'a Class,
    pub(super) params: Vec<Type>,
    pub(super) result: Type,
    pub(super) boxed_target: Option<(Vec<Type>, Type)>,
    pub(super) inference_target: Option<Type>,
}

pub(super) struct SelectedCall<'m, 'a> {
    pub(super) method: &'m Candidate<'a>,
    pub(super) unchecked_inference: bool,
    actual: Vec<Type>,
    code: Vec<Code>,
    pub(super) expand: bool,
}

impl SelectedCall<'_, '_> {
    pub(super) fn report_warnings(&self, classes: &Classes<'_>, offset: usize) {
        use crate::lint::{Warning, WarningKind};
        let method = self.method;
        method.report_raw_call(classes, offset);
        if self.expand
            && let Some(array) = method.params.last()
            && !array.reifiable()
            && !method
                .annotations
                .iter()
                .any(|a| a.name == "java/lang/SafeVarargs")
        {
            classes.warnings.borrow_mut().push(Warning {
                offset,
                kind: WarningKind::Array(array.clone()),
            });
        }
    }

    pub(super) fn emit_arguments(self, ctx: &mut Context<'_, '_>) -> Result<Vec<Type>> {
        ctx.emit_arguments(self.method, &self.actual, self.code, self.expand)?;
        Ok(self.actual)
    }
}

impl Candidate<'_> {
    pub(super) fn report_raw_call(&self, classes: &Classes<'_>, offset: usize) {
        use crate::lint::{Warning, WarningKind};
        if self.raw_receiver
            && let Some(sig) = &self.binary_signature
            && let Some((formals, params)) = crate::signature::warning_parameters(sig)
            && params.iter().any(|t| t.signature() != t.descriptor())
        {
            classes.warnings.borrow_mut().push(Warning {
                offset,
                kind: WarningKind::RawCall {
                    owner: self.owner.name.clone(),
                    name: self.name.clone(),
                    formals,
                    params,
                },
            });
        }
    }

    pub(super) fn binary_owner(&self) -> &Class {
        if self.owner.name == "java/lang/Object" && self.qualifier.flags & INTERFACE == 0 {
            self.owner
        } else {
            self.qualifier
        }
    }

    fn generic(&self) -> bool {
        self.binary_signature
            .as_ref()
            .is_some_and(|s| s.starts_with('<'))
    }

    fn fixed_object_result(&self) -> Option<&Type> {
        if !matches!(self.result, Type::Object(_)) || self.generic() {
            return None;
        }
        if let Some(sig) = &self.binary_signature {
            let (_, result) = sig.split_once(')')?;
            if !result.starts_with(&self.result.descriptor()) {
                return None;
            }
        }
        Some(&self.result)
    }

    fn erase(&mut self) {
        self.raw_receiver = true;
        self.params = self.declared_params();
        self.result = self.method.ret.erased();
        self.inferred_exceptions = None;
        self.fixed_parameters = true;
    }

    fn functional_parameter(&self, index: usize) -> Option<&Type> {
        if let Some((Type::Array(element), fixed)) = self.params.split_last()
            && self.flags & VARARGS != 0
            && index >= fixed.len()
        {
            return Some(element);
        }
        self.params.get(index)
    }

    pub(super) fn parameters_for(&self, arity: usize, expand: bool) -> Result<Option<Vec<Type>>> {
        if !expand {
            return Ok((self.params.len() == arity).then(|| self.params.clone()));
        }
        if self.flags & VARARGS == 0 {
            return Ok(None);
        }
        let mut params = self.params.clone();
        let Some(Type::Array(element)) = params.pop() else {
            return Err("invalid varargs descriptor".into());
        };
        if arity < params.len() {
            return Ok(None);
        }
        // Keep the element type for specificity when the varargs tail is empty.
        params.resize(arity.max(params.len() + 1), *element);
        Ok(Some(params))
    }

    pub(super) fn declared_params(&self) -> Vec<Type> {
        self.method
            .params
            .iter()
            .map(|(_, ty)| ty.erased())
            .collect()
    }
}

impl<'a> std::ops::Deref for Candidate<'a> {
    type Target = Method;
    fn deref(&self) -> &Method {
        self.method
    }
}

impl<'a> Context<'a, '_> {
    pub(super) fn imported_methods(&self, name: &str, arity: usize) -> Result<Vec<Candidate<'a>>> {
        let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
        for owners in self.class.imports.static_sources(name) {
            let mut methods: Vec<Candidate<'a>> = vec![];
            let mut found_name = false;
            for import in owners {
                let Some(owner) = self.classes.find(import)? else {
                    continue;
                };
                let supers = self.classes.superclasses(&owner.name)?;
                found_name |= std::iter::once(owner).chain(supers).any(|c| {
                    c.methods
                        .iter()
                        .any(|m| m.name == name && statically_importable(m.flags, &c.name, package))
                });
                for m in self.lookup_candidates(owner, None, name, arity)? {
                    if statically_importable(m.flags, &m.owner.name, package)
                        && !methods
                            .iter()
                            .any(|other| std::ptr::eq(other.method, m.method))
                    {
                        methods.push(m);
                    }
                }
            }
            if found_name {
                return Ok(methods);
            }
        }
        Ok(vec![])
    }

    pub(super) fn candidates(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: usize,
    ) -> Result<Vec<Candidate<'a>>> {
        let mut methods = self.lookup_candidates(owner, receiver, name, arity)?;
        if methods.is_empty() {
            return Err(format!(
                "no method '{}.{name}' with {arity} supported parameters",
                owner.name
            ));
        }
        if name == "<init>"
            && owner.signature.as_ref().is_some_and(|s| s.starts_with('<'))
            && match receiver {
                None => true,
                Some(ty) => matches!(
                    generics::as_super(self.classes, ty, &owner.name)?,
                    Some(Type::Object(_))
                ),
            }
        {
            for method in &mut methods {
                method.erase();
            }
        }
        Ok(methods)
    }
    pub(super) fn lookup_candidates(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: usize,
    ) -> Result<Vec<Candidate<'a>>> {
        if name != "<init>"
            && let Some(bounds) = receiver.and_then(Type::intersection_bounds)
            && bounds[0].class_name().as_deref() == Some(&owner.name)
        {
            let mut group: Vec<Candidate<'a>> = vec![];
            for bound in bounds {
                let class = self.object(bound.clone())?;
                for candidate in self.lookup_class_methods(class, receiver, name, arity)? {
                    if let Some(prior) = group.iter_mut().find(|m| m.params == candidate.params) {
                        if prior.result != candidate.result
                            && assignable(self.classes, &candidate.result, &prior.result)?
                        {
                            *prior = candidate;
                        }
                    } else {
                        group.push(candidate);
                    }
                }
            }
            return Ok(group);
        }
        self.lookup_class_methods(owner, receiver, name, arity)
    }
    pub(super) fn lookup_class_methods(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: usize,
    ) -> Result<Vec<Candidate<'a>>> {
        self.lookup_class_methods_from(None, owner, receiver, name, arity)
    }

    pub(super) fn lookup_class_methods_from(
        &self,
        super_host: Option<&'a Class>,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: usize,
    ) -> Result<Vec<Candidate<'a>>> {
        let scope = super_host.unwrap_or(self.class);
        let mut owners = vec![owner];
        if name != "<init>" {
            let supers = self.classes.superclasses(&owner.name)?;
            let interfaces = hierarchy::interfaces(owner, &supers, self.classes)?;
            owners.extend(supers);
            owners.extend(interfaces);
            if owner.name != "java/lang/Object"
                && let Some(object) = self.classes.find("java/lang/Object")?
            {
                owners.push(object);
            }
        }
        let mut methods: Vec<Candidate<'a>> = vec![];
        let mut seen = HashSet::new();
        for declaring in owners {
            for method in declaring.methods.iter().filter(|m| m.name == name) {
                if method.flags & 0x0040 != 0
                    || (method.params.len() != arity
                        && !(method.flags & VARARGS != 0 && method.params.len() <= arity + 1))
                {
                    continue;
                }
                if !hierarchy::method_in_scope(method, declaring, owner) {
                    continue;
                }
                let signature: Vec<_> = method.params.iter().map(|(_, t)| t.descriptor()).collect();
                if seen.insert(signature) {
                    let (params, result) =
                        generics::method_types(self.classes, declaring, receiver, method)?
                            .unwrap_or_else(|| {
                                (
                                    method.params.iter().map(|(_, t)| t.clone()).collect(),
                                    method.ret.clone(),
                                )
                            });
                    let mut overridden = false;
                    for prior in &methods {
                        if prior.owner.name != declaring.name
                            && prior.params == params
                            && self
                                .classes
                                .is_subtype(&prior.owner.name, &declaring.name)?
                        {
                            overridden = true;
                            break;
                        }
                    }
                    if overridden {
                        continue;
                    }
                    let mut candidate = Candidate {
                        raw_receiver: false,
                        boxed_target: None,
                        inference_target: None,
                        inferred_exceptions: generics::receiver_throws(
                            self.classes,
                            declaring,
                            receiver,
                            method,
                        )
                        .and_then(|ts| generics::exception_names(&ts)),
                        fixed_parameters: false,
                        access_from: scope,
                        owner: declaring,
                        qualifier: owner,
                        method,
                        params,
                        result,
                    };
                    if super_host.is_none()
                        && name != "<init>"
                        && let Some(host) = self.protected_host(declaring, method.flags, owner)?
                    {
                        candidate.access_from = host;
                    } else if !self
                        .classes
                        .member_accessible(scope, declaring, method.flags)?
                    {
                        continue;
                    }
                    if name != "<init>"
                        && method.flags & STATIC == 0
                        && declaring
                            .signature
                            .as_ref()
                            .is_some_and(|s| s.starts_with('<'))
                        && let Some(ty) = receiver
                        && matches!(
                            generics::as_super(self.classes, ty, &declaring.name)?,
                            Some(Type::Object(_))
                        )
                    {
                        candidate.erase();
                    }
                    methods.push(candidate);
                }
            }
        }
        Ok(methods)
    }
    fn more_specific_for_args(
        &self,
        params: &[Type],
        other: &[Type],
        args: &[Expr],
    ) -> Result<bool> {
        for (i, (left, right)) in params.iter().zip(other).enumerate() {
            if assignable(self.classes, left, right)? {
                continue;
            }
            if assignable(self.classes, right, left)?
                || !matches!(args.get(i), Some(Expr::Lambda(l)) if l.params.is_empty() || !l.explicit_types.is_empty())
            {
                return Ok(false);
            }
            let (Ok((_, left_inputs, result)), Ok((_, right_inputs, wanted))) = (
                self.functional_signature(left),
                self.functional_signature(right),
            ) else {
                return Ok(false);
            };
            if left_inputs != right_inputs
                || result == Type::Void
                || !(wanted == Type::Void
                    || result.reference()
                        && wanted.reference()
                        && assignable(self.classes, &result, &wanted)?)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn prune_overloads(&self, methods: &mut Vec<Candidate<'a>>, args: &[Expr]) {
        for (i, expr) in args.iter().enumerate() {
            if methods.len() < 2 {
                return;
            }
            let ty = match expr {
                Expr::Int(_) => Type::Int,
                Expr::Long(_) => Type::Long,
                Expr::Float(_) => Type::Float,
                Expr::Double(_) => Type::Double,
                Expr::Char(_) => Type::Char,
                Expr::Boolean(_) => Type::Boolean,
                Expr::String(_) => Type::Object("java/lang/String".into()),
                Expr::Null => Type::Null,
                _ => continue,
            };
            let possible = |m: &Candidate<'_>| {
                if m.flags & VARARGS != 0 && i + 1 >= m.params.len() {
                    return true;
                }
                m.params
                    .get(i)
                    .is_some_and(|p| self.convertible(&ty, &p.erased(), true).unwrap_or(true))
            };
            if methods.iter().any(possible) {
                methods.retain(possible);
            }
        }
    }

    fn known_expression_type(&self, base: &Expr) -> Result<Option<Type>> {
        match base {
            Expr::New(ty, _, false, _) | Expr::ReferenceCast(ty, _, _) => Ok(Some(ty.clone())),
            Expr::Name(name, _) => Ok(self.slot(name).map(|(_, ty)| ty)),
            Expr::Call(receiver, name, args, _, _) => {
                let methods = self.argument_methods(receiver.as_deref(), name, args)?;
                Ok(methods.as_deref().and_then(|methods| {
                    let result = methods.first()?.fixed_object_result()?;
                    methods
                        .iter()
                        .all(|m| m.fixed_object_result() == Some(result))
                        .then(|| result.clone())
                }))
            }
            _ => Ok(None),
        }
    }

    fn argument_methods(
        &self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<Vec<Candidate<'a>>>> {
        let mut methods = match receiver {
            Some(base) => {
                if let Some(owner) = self.class_qualifier(base)? {
                    self.lookup_candidates(owner, None, name, args.len())?
                } else if let Some(ty) = self.known_expression_type(base)?
                    && let Ok(owner) = self.object(ty.clone())
                {
                    self.lookup_candidates(owner, Some(&ty), name, args.len())?
                } else {
                    return Ok(None);
                }
            }
            None => match self.lexical_method_owner(name)? {
                Some(owner) => {
                    let ty = generics::instance_type(self.classes, owner)?;
                    self.lookup_candidates(owner, Some(&ty), name, args.len())?
                }
                None => self.imported_methods(name, args.len())?,
            },
        };
        self.prune_overloads(&mut methods, args);
        Ok(Some(methods))
    }

    fn standalone_call(&self, arg: &Expr) -> Result<bool> {
        let Expr::Call(receiver, name, args, types, _) = arg else {
            return Ok(false);
        };
        Ok(types.is_some()
            || self
                .argument_methods(receiver.as_deref(), name, args)?
                .is_some_and(|methods| !methods.is_empty() && methods.iter().all(|m| !m.generic())))
    }

    fn needs_overload_target(&self, arg: &Expr) -> bool {
        match arg {
            Expr::Call(..) => self
                .type_probe(&mut Pool::default())
                .invocation_expr(arg, CallContext::Evidence)
                .is_ok_and(|t| t.signature().contains("T#")),
            Expr::New(_, _, diamond, _) => *diamond,
            _ => false,
        }
    }
    fn most_specific_targets<'m, T: Clone + PartialEq>(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        candidates: impl Iterator<Item = (&'m Candidate<'a>, T)>,
        args: &[Expr],
        context: CallContext,
    ) -> Result<Vec<T>>
    where
        'a: 'm,
    {
        let mut applicable = Vec::new();
        for (method, target) in candidates {
            let mut candidate = method.clone();
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            if let Ok(call) = probe.select(
                owner,
                receiver,
                std::slice::from_mut(&mut candidate),
                args,
                context,
            ) && let Some(params) = call.method.parameters_for(args.len(), call.expand)?
            {
                let phase = if call.expand {
                    2
                } else {
                    u8::from(!self.compatible(&call.actual, &params, false)?)
                };
                applicable.push((target, params, phase));
            }
        }
        let Some(first) = applicable.iter().map(|(_, _, phase)| *phase).min() else {
            return Ok(vec![]);
        };
        applicable.retain(|(_, _, phase)| *phase == first);
        let mut targets = vec![];
        for (target, params, _) in &applicable {
            let mut specific = true;
            for (_, other, _) in &applicable {
                if !self.more_specific_for_args(params, other, args)? {
                    specific = false;
                    break;
                }
            }
            if specific && !targets.contains(target) {
                targets.push(target.clone());
            }
        }
        if targets.is_empty() {
            return Err(format!("ambiguous overload in {}", owner.name));
        }
        Ok(targets)
    }
    pub(super) fn argument_evidence(&self, expr: &Expr, types: &mut Vec<Type>) {
        if let Expr::Conditional(_, yes, no, _) = expr {
            self.argument_evidence(yes, types);
            self.argument_evidence(no, types);
        } else if let Ok(ty) = self
            .type_probe(&mut Pool::default())
            .invocation_expr(expr, CallContext::Evidence)
            && ty != Type::Null
            && !ty.signature().contains("T#")
        {
            types.push(ty);
        }
    }

    pub(super) fn select<'m>(
        &mut self,
        owner: &'a Class,
        receiver_type: Option<&Type>,
        methods: &'m mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
    ) -> Result<SelectedCall<'m, 'a>> {
        let outer = std::mem::take(&mut self.code);
        let mut actual = vec![];
        let mut code = vec![];
        let capture = methods.iter().any(|m| {
            !m.fixed_parameters
                && m.binary_signature
                    .as_ref()
                    .is_some_and(|s| s.starts_with('<'))
        });
        let mut evidence = HashMap::new();
        for (index, arg) in args.iter().enumerate() {
            let ty = if matches!(
                arg,
                Expr::MethodReference(..) | Expr::ArrayConstructor(_) | Expr::Lambda(_)
            ) {
                for method in methods.iter_mut() {
                    let param_index = index.min(method.params.len().saturating_sub(1));
                    if !method.fixed_parameters
                        && method
                            .params
                            .get(param_index)
                            .is_some_and(|param| *param == method.method.params[param_index].1)
                        && let Some(target) = generics::argument_context(
                            self,
                            method,
                            receiver_type,
                            &actual,
                            &args[index..],
                        )
                    {
                        method.params[param_index] = target;
                    }
                }
                let mut targets = Vec::new();
                for param in methods.iter().filter_map(|m| m.functional_parameter(index)) {
                    let Ok(interface) = self.object(param.clone()) else {
                        continue;
                    };
                    let Ok((_, sam)) = self.functional_method(interface) else {
                        continue;
                    };
                    if matches!(arg, Expr::Lambda(lambda) if lambda.params.len() != sam.params.len())
                    {
                        continue;
                    }
                    if !targets.contains(&param) {
                        targets.push(param);
                    }
                }
                if targets.len() > 1
                    && let Expr::Lambda(lambda) = arg
                    && lambda.params.is_empty()
                    && let LambdaBody::Value(body) = &lambda.body
                    && let Some(output) = self.known_expression_type(body)?
                    && output.reference()
                {
                    targets.retain(|target| {
                        self.functional_signature(target)
                            .is_ok_and(|(_, _, result)| {
                                result == Type::Void
                                    || self.convertible(&output, &result, true).unwrap_or(true)
                            })
                    });
                }
                if targets.len() > 1 {
                    targets.retain(|ty| {
                        let check = || {
                            self.type_probe(&mut Pool::default())
                                .checked_expr(arg, ty)
                                .is_ok()
                        };
                        match arg {
                            Expr::Lambda(lambda) => self.probe_lambda(
                                lambda,
                                probes::Query::Accepts((*ty).clone()),
                                |p| &mut p.accepts,
                                check,
                            ),
                            _ => check(),
                        }
                    });
                }
                if targets.len() > 1 {
                    let candidates = methods.iter().filter_map(|m| {
                        let target = m
                            .functional_parameter(index)
                            .filter(|p| targets.contains(p))?;
                        Some((m, target))
                    });
                    targets = self.most_specific_targets(
                        owner,
                        receiver_type,
                        candidates,
                        args,
                        context,
                    )?;
                }
                let param = match targets.as_slice() {
                    [ty] => *ty,
                    [] => return Err("no applicable functional parameter".into()),
                    _ => return Err("ambiguous functional argument".into()),
                };
                self.checked_expr(arg, param)?;
                param.clone()
            } else if let Expr::Anonymous(name, arguments) = arg
                && let class = self.classes.get(name)?
                && class.anonymous.as_ref().is_some_and(|a| a.diamond)
            {
                let mut target = None;
                for method in methods.iter() {
                    let param = if !method.fixed_parameters && method.result == method.ret {
                        generics::argument_context(
                            self,
                            method,
                            receiver_type,
                            &actual,
                            &args[index..],
                        )
                    } else {
                        None
                    }
                    .or_else(|| method.params.get(index).cloned());
                    if let Some(param @ Type::Parameterized(..)) = param
                        && self
                            .classes
                            .is_subtype(class.anonymous_parent(), &param.class_name().unwrap())?
                    {
                        if target.as_ref().is_some_and(|t| *t != param) {
                            return Err("ambiguous target for anonymous diamond".into());
                        }
                        target = Some(param);
                    }
                }
                self.new_anonymous(name, arguments, target.as_ref())?
            } else if matches!(
                arg,
                Expr::New(_, _, true, _) | Expr::Call(..) | Expr::Conditional(..)
            ) {
                let mut argument_target = |m: &Candidate<'a>| {
                    if let Some((array @ Type::Array(element), fixed)) = m.params.split_last()
                        && m.flags & VARARGS != 0
                        && index >= fixed.len()
                        && matches!(element.as_ref(), Type::Parameterized(..))
                        && (m.fixed_parameters
                            || !m
                                .binary_signature
                                .as_ref()
                                .is_some_and(|s| s.starts_with('<'))
                            || m.method.params.last().is_some_and(|(_, t)| t != array))
                    {
                        if args.len() == m.params.len()
                            && self
                                .type_probe(&mut Pool::default())
                                .checked_expr(arg, array)
                                .is_ok()
                        {
                            return Some(array.clone());
                        }
                        return Some((**element).clone());
                    }
                    let param = m.params.get(index)?;
                    if param.captures_from(arg) {
                        let Type::Parameterized(owner, args) = param else {
                            return None;
                        };
                        let mut projected = args.clone();
                        for ty in &mut projected {
                            if ty.captures_from(arg) {
                                let Type::Capture(capture) = ty else {
                                    return None;
                                };
                                *ty = capture.wildcard.clone();
                            }
                        }
                        return Some(Type::Parameterized(owner.clone(), projected));
                    }
                    if matches!(param, Type::Parameterized(..))
                        && (m.fixed_parameters || *param != m.method.params[index].1)
                    {
                        return Some(param.clone());
                    }
                    let mut probe = |i: usize| {
                        let Some(argument) = args.get(i) else {
                            return vec![];
                        };
                        if matches!(argument, Expr::New(_, inputs, true, _) if i == index || inputs.is_empty())
                        {
                            return vec![];
                        }
                        evidence
                            .entry(i)
                            .or_insert_with(|| {
                                let mut types = vec![];
                                self.argument_evidence(argument, &mut types);
                                types
                            })
                            .clone()
                    };
                    generics::input_context(self.classes, m.owner, receiver_type, m, &actual, matches!(arg, Expr::Conditional(..)), &mut probe)
                    .or_else(|| Some(param.clone()))
                    .filter(|t| {
                        matches!(t, Type::Parameterized(..))
                            || matches!(t, Type::Object(name) if name != "java/lang/Object")
                            || matches!(t, Type::Array(_) if m.flags & VARARGS == 0 || index + 1 < m.params.len())
                            || t.numeric()
                            || *t == Type::Boolean
                    })
                };
                let first = argument_target(&methods[0]);
                let expected = if methods[1..].iter().all(|m| argument_target(m) == first) {
                    first
                } else if self.standalone_call(arg)? {
                    None
                } else if self.needs_overload_target(arg) {
                    let candidates = methods.iter().map(|m| (m, argument_target(m)));
                    let targets = self.most_specific_targets(
                        owner,
                        receiver_type,
                        candidates,
                        args,
                        context,
                    )?;
                    match targets.as_slice() {
                        [target] => target.clone(),
                        [] => {
                            return Err(format!(
                                "no applicable overload of '{}.{}'",
                                owner.name, methods[0].name
                            ));
                        }
                        _ => {
                            return Err(format!(
                                "ambiguous overload of '{}.{}'",
                                owner.name, methods[0].name
                            ));
                        }
                    }
                } else if methods
                    .iter()
                    .all(|m| !matches!(m.params.get(index), Some(Type::Parameterized(..))))
                {
                    None
                } else {
                    let mut viable = methods.iter().filter_map(|m| {
                        let target = argument_target(m);
                        let param = target.as_ref().or_else(|| m.params.get(index))?;
                        self.type_probe(&mut Pool::default())
                            .checked_expr(arg, param)
                            .ok()?;
                        Some(target)
                    });
                    match viable.next() {
                        Some(first) if viable.all(|t| t == first) => first,
                        Some(_) => {
                            let candidates = methods.iter().map(|m| (m, argument_target(m)));
                            let targets = self.most_specific_targets(
                                owner,
                                receiver_type,
                                candidates,
                                args,
                                context,
                            )?;
                            if let [target] = targets.as_slice() {
                                target.clone()
                            } else {
                                None
                            }
                        }
                        None => None,
                    }
                };
                if let Some(target) = expected.as_ref() {
                    self.conditional_arm(arg, ConditionalContext::Argument(target))?
                } else {
                    self.invocation_expr(arg, CallContext::Infer)?
                }
            } else {
                self.expr(arg)?
            };
            actual.push(
                if (capture
                    || methods
                        .iter()
                        .any(|m| m.params.get(index).is_some_and(|t| t.captures_from(arg))))
                    && !matches!(
                        arg,
                        Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(_)
                    )
                {
                    generics::capture_conversion(self.classes, ty, arg)
                } else {
                    ty
                },
            );
            code.push(std::mem::take(&mut self.code));
        }
        self.code = outer;
        for method in methods.iter_mut() {
            if method.name == "<init>"
                && generics::needs_diamond(owner, receiver_type)
                && let Some(inferred) = generics::diamond_from_arguments(
                    self.classes,
                    owner,
                    receiver_type,
                    method,
                    &actual,
                )
                && let Some((params, _)) =
                    generics::method_types(self.classes, owner, Some(&inferred), method)?
            {
                method.params = params;
            }
            if !method.fixed_parameters
                && let Some(call) = generics::from_arguments(
                    self.classes,
                    method.owner,
                    receiver_type,
                    method,
                    &actual,
                    context,
                )
                && (method.result == method.ret
                    || self.convertible(
                        &call.result,
                        method.inference_target.as_ref().unwrap_or(&method.result),
                        false,
                    )? && self.compatible(&actual, &call.params, true)?)
            {
                method.params = call.params;
                method.result = call.result;
                if call.exceptions.is_some() {
                    method.inferred_exceptions = call.exceptions;
                }
            }
            if conversions::unboxed(&method.result).is_none()
                && let Some((params, result)) = &method.boxed_target
            {
                method.params.clone_from(params);
                method.result.clone_from(result);
            }
        }
        for (loose, expand) in [(false, false), (true, false), (true, true)] {
            let mut applicable = vec![];
            for method in methods.iter() {
                let Some(params) = method.parameters_for(actual.len(), expand)? else {
                    continue;
                };
                if self.compatible(&actual, &params, loose)? {
                    applicable.push((method, params));
                }
            }
            if applicable.is_empty() {
                continue;
            }
            let mut best = None;
            for (method, types) in &applicable {
                let mut specific = true;
                for (candidate, other) in &applicable {
                    if !self.at_least_as_specific(method, types, candidate, other, expand)? {
                        specific = false;
                        break;
                    }
                }
                if specific && best.replace((*method, types)).is_some() {
                    return Err(format!(
                        "ambiguous overload of '{}.{}'",
                        owner.name, method.name
                    ));
                }
            }
            let (selected, params) = best.ok_or_else(|| {
                format!("ambiguous overload of '{}.{}'", owner.name, methods[0].name)
            })?;
            let mut unchecked_inference = false;
            if !selected.fixed_parameters
                && selected
                    .binary_signature
                    .as_ref()
                    .is_some_and(|s| s.starts_with('<'))
            {
                for (from, to) in actual.iter().zip(params) {
                    if conversions::unchecked_conversion(self.classes, from, to)? {
                        unchecked_inference = true;
                        break;
                    }
                }
            }
            let exceptions = if unchecked_inference {
                &selected.exceptions
            } else {
                selected
                    .inferred_exceptions
                    .as_ref()
                    .unwrap_or(&selected.exceptions)
            };
            for exception in exceptions {
                self.check_exception(exception)?;
            }
            return Ok(SelectedCall {
                method: selected,
                unchecked_inference,
                actual,
                code,
                expand,
            });
        }
        if methods.len() == 1 {
            for (expected, got) in methods[0].params.iter().zip(&actual) {
                expect(self.classes, got, expected)?;
            }
        }
        Err(format!(
            "no applicable overload of '{}.{}' for {actual:?}",
            owner.name, methods[0].name
        ))
    }
    pub(super) fn at_least_as_specific(
        &self,
        method: &Candidate<'_>,
        params: &[Type],
        other: &Candidate<'_>,
        other_params: &[Type],
        expand: bool,
    ) -> Result<bool> {
        if !self.compatible(params, other_params, false)? {
            return Ok(false);
        }
        if !expand && params == other_params && !std::ptr::eq(method.method, other.method) {
            for ((_, a), (_, b)) in method.method.params.iter().zip(&other.method.params) {
                if !assignable(self.classes, &a.erased(), &b.erased())? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    pub(super) fn compatible(&self, actual: &[Type], params: &[Type], loose: bool) -> Result<bool> {
        for (ty, param) in actual.iter().zip(params) {
            if !self.convertible(ty, param, loose)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub(super) fn emit_arguments(
        &mut self,
        method: &Candidate<'_>,
        actual: &[Type],
        code: Vec<Code>,
        expand: bool,
    ) -> Result<()> {
        let fixed = method.params.len() - usize::from(expand);
        let mut args = code.into_iter().zip(actual);
        for param in &method.params[..fixed] {
            let (code, ty) = args.next().unwrap();
            self.code.append_expression(code)?;
            self.convert(ty, param)?;
        }
        if !expand {
            return Ok(());
        }
        let Type::Array(element) = &method.params[fixed] else {
            return Err("invalid varargs descriptor".into());
        };
        self.code.integer(args.len() as i32, self.pool);
        self.code
            .new_array(&method.params[fixed].descriptor(), self.pool)?;
        for (i, (code, ty)) in args.enumerate() {
            self.code.op(0x59, 1);
            self.code.integer(i as i32, self.pool);
            self.code.append_expression(code)?;
            self.convert(ty, element)?;
            self.code.array_store(element);
        }
        Ok(())
    }
}
