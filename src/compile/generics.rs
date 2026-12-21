use super::*;

use crate::signature::{Bindings, formals, ty};

// A classfile signature uses the same name for a hidden enclosing parameter and the visible one.
/// Type arguments without wildcards or captures, as javac's descriptor lookup checks them.
pub(super) fn plain_arguments(args: &[Type]) -> bool {
    args.iter().all(|a| {
        matches!(
            a,
            Type::Object(_)
                | Type::Variable(..)
                | Type::Inference(_)
                | Type::Parameterized(..)
                | Type::Array(..)
        ) && !a.contains_capture()
            && !a.signature().contains(['*', '+', '-'])
    })
}

pub(super) fn specialize_method(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    vars: &Bindings<'_>,
    params: &mut [Type],
    result: &mut Type,
) {
    if receiver.is_none() || owner.hierarchy_sites.is_none() {
        return;
    }
    let actual = std::cell::LazyCell::new(|| {
        types::as_super(classes, receiver?, &owner.name)
            .ok()
            .flatten()
    });
    let specialize = |declared: &Type, to: &mut Type| {
        if let Some(ty) = types::source_instantiation(classes, || actual.as_ref(), declared, vars) {
            *to = ty;
        }
    };
    specialize(&method.ret, result);
    for (value, (_, declared)) in params.iter_mut().rev().zip(method.params.iter().rev()) {
        specialize(declared, value);
    }
}

/// Member signature with the receiver's type arguments and the method's own type variables.
pub(super) fn member_signature(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: &Type,
    method: &Method,
) -> Result<Option<(Vec<Type>, Type)>> {
    let Some(signature) = method.binary_signature.as_deref() else {
        return Ok(None);
    };
    let mut vars = Bindings::default();
    let actual = types::as_super(classes, receiver, &owner.name)?;
    if let Some(actual) = &actual {
        vars = types::bindings(classes, owner, actual)?;
    }
    let mut rest = signature;
    if signature.starts_with('<') {
        let enclosing = |name: &str, hidden: Option<&str>| match hidden {
            Some(owner) => types::hidden_binding(classes, actual.as_ref()?, owner, name),
            None => vars.get(name).cloned(),
        };
        let Some((formals, tail)) = formals(signature) else {
            return Ok(None);
        };
        let erroneous = owner.erroneous_formals(Some(method));
        let declarations = types::ScopedBounds::source_bounds(owner, method).unwrap_or_default();
        let Some(own) =
            crate::signature::qualified_parameters(signature, declarations, &enclosing, &|name| {
                erroneous
                    .iter()
                    .any(|&i| formals.get(i).is_some_and(|p| p.0 == name))
                    .then(|| crate::syntax::VariableDeclaration::incomplete(None))
            })
        else {
            return Ok(None);
        };
        vars.extend(own);
        rest = tail;
    }
    Ok(read_member_types(
        classes,
        actual.as_ref(),
        method,
        rest,
        &vars,
        types::hidden_parameters(owner, method),
    ))
}

pub(super) fn method_types(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
) -> Result<Option<(Vec<Type>, Type)>> {
    let Some(signature) = method
        .binary_signature
        .as_deref()
        .filter(|s| s.starts_with('('))
    else {
        return Ok(None);
    };
    let actual = receiver
        .map(|r| types::projected_super(classes, r, owner))
        .transpose()?
        .flatten();
    let vars = match &actual {
        Some(actual) => types::bindings(classes, owner, actual)?,
        None => Bindings::default(),
    };
    Ok(read_member_types(
        classes,
        actual.as_ref(),
        method,
        signature,
        &vars,
        0,
    ))
}

fn read_member_types(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    method: &Method,
    signature: &str,
    vars: &Bindings<'_>,
    hidden: usize,
) -> Option<(Vec<Type>, Type)> {
    let mut rest = signature.strip_prefix('(')?;
    let specialize = |declared: &Type, parsed: Type| {
        types::source_instantiation(classes, || receiver, declared, vars).unwrap_or(parsed)
    };
    let mut params = Vec::with_capacity(method.params.len());
    for (_, declared) in &method.params {
        if params.len() < hidden {
            params.push(declared.clone());
        } else {
            params.push(specialize(declared, ty(&mut rest, vars)?));
        }
    }
    let mut result = specialize(&method.ret, ty(&mut rest.strip_prefix(')')?, vars)?);
    annotate_member_types(classes, method, &mut params, &mut result);
    Some((params, result))
}

/// A method's declared parameter and result types.
pub(super) fn declared_member_types(classes: &Classes<'_>, method: &Method) -> (Vec<Type>, Type) {
    let mut params: Vec<_> = method.params.iter().map(|(_, t)| t.clone()).collect();
    let mut result = method.ret.clone();
    annotate_member_types(classes, method, &mut params, &mut result);
    (params, result)
}

/// Gives a source method's member types the type annotations of its declaration, which javac
/// prints in messages.
fn annotate_member_types(
    classes: &Classes<'_>,
    method: &Method,
    params: &mut [Type],
    result: &mut Type,
) {
    if method.source_span.is_none() {
        return;
    }
    // The annotations leave out the synthetic leading parameters.
    let hidden = method.params.len().saturating_sub(method.parameter_annotations.len());
    let copy = |to: &mut Type, declared: &Type, annotations: &[crate::annotation::Annotation]| {
        if !annotations.is_empty() {
            let annotated = crate::annotation::annotate_type(classes, declared, annotations, true);
            crate::syntax::copy_type_annotations(to, &annotated);
        }
    };
    for (i, (param, (_, declared))) in params.iter_mut().zip(&method.params).enumerate() {
        if let Some(annotations) = i
            .checked_sub(hidden)
            .and_then(|i| method.parameter_annotations.get(i))
        {
            copy(param, declared, annotations);
        }
    }
    copy(result, &method.ret, &method.annotations);
}

fn bind_result<'a>(
    sig: &mut &'a str,
    target: &Type,
    vars: &mut Bindings<'a>,
    argument_classes: Option<&Classes<'_>>,
    mut lower_bounds: Option<&mut Vec<(&'a str, Type)>>,
) -> Option<()> {
    if let Some(bounds) = lower_bounds.as_mut()
        && let Some((name, tail)) = sig.strip_prefix("+T").and_then(|s| s.split_once(';'))
        && !vars.contains_key(name)
    {
        bounds.push((name, target.clone().read_type()));
        *sig = tail;
        return Some(());
    }
    if let Some(classes) = argument_classes
        && sig.starts_with(['+', '-'])
    {
        let mut rest = *sig;
        let compatible = match ty(&mut rest, vars) {
            Some(Type::Super(lower)) => match target {
                Type::Super(actual) => types::assignable(classes, &lower, actual),
                _ => types::assignable(classes, &lower, target),
            },
            Some(Type::Extends(upper)) => types::assignable(classes, target, &upper),
            Some(Type::Wildcard) => {
                // The wildcard supplied no equality bound. Infer the variable from this argument.
                let (name, _) = sig[1..].strip_prefix('T')?.split_once(';')?;
                vars.remove(name);
                Ok(false)
            }
            _ => Ok(false),
        };
        if compatible.ok()? {
            *sig = rest;
            return Some(());
        }
    }
    let lower = sig.starts_with('-');
    *sig = sig.strip_prefix(['+', '-']).unwrap_or(sig);
    if *target == Type::Wildcard {
        let mut rest = *sig;
        if ty(&mut rest, vars).is_some() {
            *sig = rest;
            return Some(());
        }
    }
    if let Some(rest) = sig.strip_prefix('*') {
        *sig = rest;
        return (*target == Type::Wildcard).then_some(());
    }
    let target = match target {
        Type::Super(bound) | Type::Extends(bound) => bound,
        other => other,
    };
    if let (Some(rest), Type::Array(element, _)) = (sig.strip_prefix('['), target) {
        *sig = rest;
        return bind_result(sig, element, vars, argument_classes, lower_bounds);
    }
    if let Some(rest) = sig.strip_prefix('T') {
        let (name, tail) = rest.split_once(';')?;
        if !target.reference() {
            return None;
        }
        if let Some(old) = vars.get(name) {
            if old != target
                && !(lower && matches!(old, Type::Extends(upper) if **upper == *target))
            {
                return None;
            }
        } else {
            vars.insert(name, target.clone());
        }
        *sig = tail;
    } else if let Type::Parameterized(name, args) = target {
        *sig = sig
            .strip_prefix('L')?
            .strip_prefix(name.as_str())?
            .strip_prefix('<')?;
        for arg in args {
            bind_result(
                sig,
                arg,
                vars,
                argument_classes,
                lower_bounds.as_deref_mut(),
            )?;
        }
        *sig = sig.strip_prefix(">;")?;
    } else {
        *sig = sig.strip_prefix(&target.descriptor())?;
    }
    Some(())
}

pub(super) fn constructed_type(
    classes: &Classes<'_>,
    class: &Class,
    target: &Type,
) -> Result<Type> {
    if target.class_name().as_deref() == Some(&class.name)
        && (matches!(target, Type::Member(..))
            || matches!(target, Type::Parameterized(_, args) if args.iter().all(|t|
                !matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_)))))
    {
        return Ok(target.clone());
    }
    let raw = Type::Object(class.name.clone().into());
    let Type::Parameterized(supertype, _) = target else {
        return Ok(raw);
    };
    let declared = class.declaration_type();
    let Some(projected) = types::as_super(classes, &declared, supertype)? else {
        return Ok(raw);
    };
    let signature = projected.signature();
    let mut vars = Bindings::default();
    if bind_result(&mut signature.as_str(), target, &mut vars, None, None).is_some()
        && let Some(inferred) = ty(&mut declared.signature().as_str(), &vars)
    {
        check_type(&inferred, classes)?;
        return Ok(inferred);
    }
    Ok(raw)
}

pub(super) fn needs_diamond(owner: &Class, receiver: Option<&Type>) -> bool {
    match receiver {
        Some(Type::Wildcard) => true,
        Some(Type::Member(_, inner)) if matches!(inner.as_ref(), Type::Object(_)) => owner
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<')),
        _ => false,
    }
}

pub(super) fn diamond_from_arguments(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    ctor: &Method,
    actual: &[Type],
) -> Option<Type> {
    infer_diamond(classes, owner, receiver, ctor, actual)
}

pub(super) fn uninferred_diamond(
    classes: &Classes<'_>,
    owner: &Class,
    enclosing: Option<&Type>,
    ctor: &Method,
    site: usize,
    known: &[Option<Type>],
) -> Option<Vec<Type>> {
    let (class_parameters, _) = formals(owner.signature.as_deref()?)?;
    let mut vars = match enclosing {
        Some(outer) => types::enclosing_bindings(classes, owner, outer).ok()?,
        None => Bindings::default(),
    };
    types::bind_local_scope(owner, &mut vars);
    let mut values = Vec::new();
    let constructor = ctor.binary_signature.as_deref().and_then(formals);
    for (params, signature, method) in std::iter::once((class_parameters, "", None))
        .chain(constructor.map(|(params, signature)| (params, signature, Some(ctor))))
    {
        for ((name, _), value) in params.iter().zip(&known[values.len()..]) {
            vars.remove(name);
            if let Some(value) = value {
                vars.insert(name, value.clone());
            }
        }
        let pending = params
            .iter()
            .filter(|(name, _)| !vars.contains_key(name))
            .map(|(name, bounds)| (*name, bounds.as_slice()))
            .collect();
        let scoped = method.map_or_else(types::ScopedBounds::default, |method| {
            types::ScopedBounds::from_site(owner, method, || {
                let receiver = Type::Parameterized(owner.name.clone().into(), values.clone());
                Some(super::infer::qualify_diamond(enclosing, receiver))
            })
        });
        default_bounds(classes, &scoped, pending, signature, &mut vars);
        let scope = if method.is_some() { "ctor." } else { "" };
        let prefix = format!("{}{site}.{scope}", crate::syntax::FRESH_VARIABLE);
        vars = crate::signature::resolve_parameters(&params, vars, &prefix, &|_| None)?;
        values.extend(params.iter().map(|(name, _)| vars[name].clone()));
    }
    Some(values)
}

/// Ground the type arguments of a diamond when each has a single resolvable bound.
pub(super) fn diamond_from_bounds(owner: &Class) -> Option<Type> {
    let (formals, _) = formals(owner.signature.as_deref()?)?;
    let mut vars = Bindings::default();
    for (name, bounds) in &formals {
        let [mut bound] = bounds[..] else {
            return None;
        };
        let limit = ty(&mut bound, &vars)?;
        vars.insert(name, limit);
    }
    Some(Type::Parameterized(
        owner.name.clone().into(),
        formals.iter().map(|(n, _)| vars[n].clone()).collect(),
    ))
}

fn infer_diamond(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    ctor: &Method,
    actual: &[Type],
) -> Option<Type> {
    let (formals, _) = formals(owner.signature.as_deref()?)?;
    let mut vars = match receiver {
        Some(t @ Type::Member(..)) => types::bindings(classes, owner, t).ok()?,
        _ => Bindings::default(),
    };
    types::bind_local_scope(owner, &mut vars);
    for (name, _) in &formals {
        vars.remove(name);
    }
    if let Some(inputs) = ctor
        .binary_signature
        .as_deref()
        .and_then(|s| s.strip_prefix('('))
    {
        let mut symbols = vars.clone();
        for (name, bounds) in &formals {
            symbols.insert(name, inference_variable(name, bounds, &symbols));
        }
        let mut rest = inputs;
        for arg in actual {
            let mut formal = rest;
            ty(&mut rest, &symbols)?;
            if *arg != Type::Null {
                bind_argument(classes, &mut formal, &arg.capture_upper_bound(), &mut vars);
            }
        }
    }
    for (name, bounds) in &formals {
        if !vars.contains_key(name) {
            let mut bound = *bounds.first()?;
            let limit = ty(&mut bound, &vars)?;
            vars.insert(name, limit);
        }
    }
    check_bounds(
        classes,
        &formals,
        &vars,
        false,
        owner.erroneous_formals(None),
        &types::ScopedBounds::default(),
    )?;
    let inner = Type::Parameterized(
        owner.name.clone().into(),
        formals.iter().map(|(n, _)| vars[n].clone()).collect(),
    );
    Some(match receiver {
        Some(Type::Member(outer, _)) => Type::Member(outer.clone(), Box::new(inner)),
        _ => inner,
    })
}

fn throws_types(signature: &str, vars: &Bindings<'_>) -> Option<Vec<Type>> {
    let (_, throws) = signature.split_once('^')?;
    throws.split('^').map(|mut s| ty(&mut s, vars)).collect()
}

pub(super) fn receiver_throws(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
) -> Option<Vec<Type>> {
    let sig = method.binary_signature.as_deref()?;
    if !sig.starts_with('(') || !sig.contains('^') {
        return None;
    }
    throws_types(sig, &types::receiver_bindings(classes, owner, receiver)?)
}

pub(super) fn declared_throws(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
) -> Vec<Type> {
    let from_signature = || {
        let sig = method.binary_signature.as_deref()?;
        if !sig.contains('^') {
            return None;
        }
        let mut vars = types::receiver_bindings(classes, owner, receiver)?;
        if sig.starts_with('<') {
            let parameters =
                crate::signature::scoped_parameters(sig, &|name| vars.get(name).cloned())?;
            vars.extend(parameters);
        }
        throws_types(sig, &vars)
    };
    from_signature().unwrap_or_else(|| {
        method
            .exceptions
            .iter()
            .cloned()
            .map(|name| Type::Object(name.into()))
            .collect()
    })
}

pub(super) fn exception_names(types: &[Type]) -> Option<Vec<String>> {
    types
        .iter()
        .map(|t| t.clone().read_type().class_name().map(|n| n.into_owned()))
        .collect()
}

fn bind_argument<'a>(
    classes: &Classes<'_>,
    sig: &mut &'a str,
    arg: &Type,
    vars: &mut Bindings<'a>,
) -> Option<()> {
    infer_argument(classes, sig, arg, vars, None)
}

fn infer_argument<'a>(
    classes: &Classes<'_>,
    sig: &mut &'a str,
    arg: &Type,
    vars: &mut Bindings<'a>,
    lower: Option<&mut HashMap<&'a str, Vec<Type>>>,
) -> Option<()> {
    let mut next = *sig;
    let projection = if let Some(formal) = next.strip_prefix('L')
        && let Some((owner, _)) = formal.split_once('<')
        && !owner.contains(';')
        && (matches!(arg, Type::Capture(_)) || arg.class_name().is_some_and(|name| name != owner))
    {
        types::as_super(classes, arg, owner).ok()?
    } else {
        None
    };
    let boxed = if next.starts_with('T') {
        types::wrapper(arg).map(|(name, _)| Type::Object(name.into()))
    } else {
        None
    };
    if let Some((name, tail)) = next.strip_prefix('T').and_then(|s| s.split_once(';'))
        && !vars.contains_key(name)
        && let Some(lower) = lower
    {
        if *arg != Type::Null {
            lower
                .entry(name)
                .or_default()
                .push(boxed.unwrap_or_else(|| match arg {
                    Type::Capture(capture) => capture.unfolded().upper.clone(),
                    other => other.clone(),
                }));
        }
        *sig = tail;
        return Some(());
    }
    let mut inferred = vars.clone();
    let mut bounds = Vec::new();
    bind_result(
        &mut next,
        projection.as_ref().or(boxed.as_ref()).unwrap_or(arg),
        &mut inferred,
        Some(classes),
        lower.as_ref().map(|_| &mut bounds),
    )?;
    if let Some(lower) = lower {
        for (name, bound) in bounds {
            lower.entry(name).or_default().push(bound);
        }
    }
    *sig = next;
    *vars = inferred;
    Some(())
}

fn inference_variable(name: &str, bounds: &[&str], vars: &Bindings<'_>) -> Type {
    let upper = bounds.iter().filter_map(|s| ty(&mut &**s, vars)).collect();
    Type::Variable(format!("#{name}").into(), Type::from_bounds(upper).into())
}

fn throws_variable(signature: &str, name: &str) -> bool {
    signature
        .split('^')
        .skip(1)
        .any(|s| s.strip_prefix('T').and_then(|s| s.strip_suffix(';')) == Some(name))
}

pub(super) fn runtime_exception_bound<'t>(
    classes: &Classes<'_>,
    upper: impl IntoIterator<Item = &'t Type>,
) -> Option<Type> {
    let runtime = Type::Object("java/lang/RuntimeException".into());
    upper
        .into_iter()
        .all(|t| types::assignable(classes, &runtime, t).unwrap_or(false))
        .then_some(runtime)
}

pub(super) fn contains_wildcard(ty: &Type) -> bool {
    match ty {
        Type::Wildcard | Type::Super(_) | Type::Extends(_) => true,
        Type::Array(t, _) => contains_wildcard(t),
        Type::Member(outer, inner) => contains_wildcard(outer) || contains_wildcard(inner),
        Type::Parameterized(_, args) => args.iter().any(contains_wildcard),
        _ => false,
    }
}

fn nested_wildcard(ty: &Type) -> bool {
    ty.direct_arguments().iter().any(|arg| {
        let inner = match arg {
            Type::Super(t) | Type::Extends(t) => &**t,
            t => t,
        };
        match inner {
            Type::Array(t, _) => contains_wildcard(t),
            _ => inner.direct_arguments().iter().any(contains_wildcard),
        }
    })
}

pub(super) fn input_context(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    method: &calls::Candidate<'_>,
    prefix: &[Type],
    argument: &Expr,
    mut probe: impl FnMut(usize) -> Vec<Type>,
) -> Option<(Type, bool)> {
    let (parameters, sig) = formals(method.binary_signature.as_deref()?)?;
    let inputs = sig.strip_prefix('(')?.split_once(')')?.0;
    let mut sig = inputs;
    let mut vars = types::receiver_bindings(classes, method.owner, receiver)?;
    let mut unresolved = vars.clone();
    for (name, _) in &parameters {
        vars.remove(name);
        unresolved.insert(name, Type::Wildcard);
    }
    let mut lower = HashMap::default();
    for input in prefix.get(types::hidden_parameters(method.owner, method)..)? {
        if infer_argument(classes, &mut sig, input, &mut vars, Some(&mut lower)).is_none() {
            ty(&mut sig, &unresolved)?;
        }
    }
    let mut tail = sig;
    ty(&mut tail, &unresolved)?;
    let parameter = &sig[..sig.len() - tail.len()];
    let conditional = matches!(argument, Expr::Conditional(..) | Expr::Switch(_));
    let shared: Vec<_> = parameters
        .iter()
        .filter_map(|(name, _)| {
            let variable = format!("T{name};");
            (parameter.contains(&variable)
                && (conditional || lower.contains_key(name) || tail.contains(&variable)))
            .then_some(variable)
        })
        .collect();
    if !shared.is_empty() {
        let mut remaining = sig;
        let mut index = prefix.len();
        while !remaining.is_empty() {
            let formal = remaining;
            ty(&mut remaining, &unresolved)?;
            let head = &formal[..formal.len() - remaining.len()];
            if shared.iter().any(|v| head.contains(v)) {
                for actual in probe(index) {
                    let mut input = formal;
                    infer_argument(classes, &mut input, &actual, &mut vars, Some(&mut lower));
                }
            }
            index += 1;
        }
    }
    for &(name, _) in &parameters {
        if !vars.contains_key(name) {
            let provisional = lower
                .get(name)
                .and_then(|types| types::common_reference_type(classes, types));
            vars.insert(name, provisional.unwrap_or(Type::Wildcard));
        }
    }
    let target = ty(&mut sig, &vars)?;
    let nested_variance = matches!(argument, Expr::New(_, _, true, _))
        && !method.fixed_parameters
        && nested_wildcard(&target)
        && parameters.iter().any(|(name, _)| {
            if vars.get(name) != Some(&Type::Wildcard) {
                return false;
            }
            let variable = format!("T{name};");
            parameter.contains(&variable)
                && inputs
                    .match_indices(&variable)
                    .any(|(i, _)| i > 0 && matches!(inputs.as_bytes()[i - 1], b'+' | b'-'))
        });
    Some((target, nested_variance))
}
#[derive(Default, Clone)]
struct TargetBounds {
    exact: Option<Type>,
    lower: Vec<Type>,
    upper: Vec<Type>,
}

impl TargetBounds {
    fn constrain(&mut self, target: &Type) -> Option<()> {
        match target {
            Type::Extends(t) => self.upper.push((**t).clone()),
            Type::Super(t) => self.lower.push((**t).clone()),
            t if t.reference() && self.exact.as_ref().is_none_or(|prev| prev == t) => {
                self.exact = Some(t.clone());
            }
            _ => return None,
        }
        Some(())
    }

    fn resolve(self, classes: &Classes<'_>) -> Option<Type> {
        let fits = |t: &Type| {
            self.lower
                .iter()
                .all(|a| types::assignable(classes, a, t).unwrap_or(false))
                && self
                    .upper
                    .iter()
                    .all(|b| types::assignable(classes, t, b).unwrap_or(false))
        };
        if let Some(t) = self.exact {
            return fits(&t).then_some(t);
        }
        types::common_reference_type(classes, &self.lower)
            .filter(&fits)
            .or_else(|| self.upper.iter().find(|t| fits(t)).cloned())
    }
}

/// javac's isSameType between a descriptor parameter with inference variables (`#name`) and an
/// explicit lambda parameter type.
fn target_bindings(
    classes: &Classes<'_>,
    pattern: &Type,
    target: &Type,
    values: &mut HashMap<String, TargetBounds>,
) -> Option<()> {
    match (pattern, target) {
        (Type::Variable(name, _), _) if name.starts_with('#') => values
            .entry(name[1..].into())
            .or_default()
            .constrain(target),
        (Type::Parameterized(a, xs), Type::Parameterized(b, ys)) => {
            if a != b || xs.len() != ys.len() {
                return None;
            }
            for (x, y) in xs.iter().zip(ys) {
                argument_bindings(classes, x, y, values)?;
            }
            Some(())
        }
        (Type::Array(a, _), Type::Array(b, _)) => target_bindings(classes, a, b, values),
        _ => types::same_type(pattern, target).then_some(()),
    }
}

fn argument_bindings(
    classes: &Classes<'_>,
    pattern: &Type,
    target: &Type,
    values: &mut HashMap<String, TargetBounds>,
) -> Option<()> {
    let object = |t: &Type| matches!(t, Type::Object(n) if n == "java/lang/Object");
    match (pattern, target) {
        (Type::Wildcard, Type::Wildcard) => Some(()),
        // `?` is `? extends Object`; a variable bounded only from below keeps the target's argument.
        (Type::Extends(p), Type::Wildcard) | (Type::Wildcard, Type::Extends(p)) => (object(p)
            || matches!(p.as_ref(), Type::Variable(n, _) if n.starts_with('#')))
        .then_some(()),
        (Type::Extends(p), Type::Extends(t)) | (Type::Super(p), Type::Super(t)) => {
            target_bindings(classes, p, t, values)
        }
        (Type::Variable(name, _), Type::Wildcard | Type::Extends(_) | Type::Super(_))
            if name.starts_with('#') =>
        {
            Some(())
        }
        (Type::Wildcard | Type::Extends(_) | Type::Super(_), _)
        | (_, Type::Wildcard | Type::Extends(_) | Type::Super(_)) => None,
        _ => target_bindings(classes, pattern, target, values),
    }
}

/// javac's `checkValidGenericType`, which does not look into the type arguments.
fn well_formed(ctx: &Context<'_, '_>, ty: &Type) -> bool {
    types::Relations::new(ctx.classes).first_incompatible(ty).is_none()
}

pub(super) fn explicit_lambda_target(
    ctx: &Context<'_, '_>,
    target: &Type,
    declared: &[Type],
) -> Option<Type> {
    let ground = explicit_lambda_parameterization(ctx, target, declared)?;
    (types::assignable(ctx.classes, &ground, target).ok()?
        && well_formed(ctx, &ground))
    .then_some(ground)
}

pub(super) fn explicit_lambda_parameterization(
    ctx: &Context<'_, '_>,
    target: &Type,
    declared: &[Type],
) -> Option<Type> {
    explicit_lambda_ground(ctx, target, declared)?.filter(|ground| ground != target)
}

/// javac's instantiateFunctionalInterface failure for an explicit lambda: the reason, and
/// whether it is only the later compatibility check with the wildcard target.
pub(super) fn explicit_lambda_problem(
    ctx: &Context<'_, '_>,
    target: &Type,
    declared: &[Type],
) -> Option<(String, bool)> {
    let mut printer = crate::diagnostics::TypePrinter::new(ctx.classes);
    let ground = match explicit_lambda_ground(ctx, target, declared)? {
        Some(ground) if well_formed(ctx, &ground) => ground,
        _ => {
            return Some((
                format!(
                    "(compiler.misc.no.suitable.functional.intf.inst: {})",
                    printer.print(target)
                ),
                false,
            ));
        }
    };
    if types::assignable(ctx.classes, &ground, target).ok()? {
        return None;
    }
    // javac's getTargetInfo removes the wildcards left in the inferred type.
    Some((
        format!(
            "(compiler.misc.inconvertible.types: {}, {})",
            printer.print(&ctx.non_wildcard_target(&ground)),
            printer.print(target)
        ),
        true,
    ))
}

/// The ground target inferred from an explicit lambda's parameter types (JLS 18.5.3): `None`
/// when no inference applies, `Some(None)` when the parameter types admit no instance.
fn explicit_lambda_ground(
    ctx: &Context<'_, '_>,
    target: &Type,
    declared: &[Type],
) -> Option<Option<Type>> {
    let Type::Parameterized(owner, args) = target else {
        return None;
    };
    if declared.is_empty()
        || !args
            .iter()
            .any(|t| matches!(t, Type::Wildcard | Type::Super(_) | Type::Extends(_)))
    {
        return None;
    }
    // javac infers every type argument of the interface; unbound ones keep the target's.
    let formals = (0..args.len())
        .map(|i| {
            Type::Variable(
                format!("#lambda{i}").into(),
                Type::Object("java/lang/Object".into()).into(),
            )
        })
        .collect();
    let (_, params, _) = ctx
        .functional_signature(&Type::Parameterized(owner.clone(), formals))
        .ok()?;
    if params.len() != declared.len() {
        return None;
    }
    let mut values = HashMap::default();
    for (formal, actual) in params.iter().zip(declared) {
        if target_bindings(ctx.classes, formal, actual, &mut values).is_none() {
            return Some(None);
        }
    }
    let mut inferred = args.clone();
    for (i, t) in inferred.iter_mut().enumerate() {
        if let Some(bound) = values.remove(&format!("lambda{i}")) {
            let Some(bound) = bound.resolve(ctx.classes) else {
                return Some(None);
            };
            *t = bound;
        }
    }
    Some(Some(Type::Parameterized(owner.clone(), inferred)))
}

fn default_bounds<'a>(
    classes: &Classes<'_>,
    scoped: &types::ScopedBounds<'_>,
    mut pending: Vec<(&'a str, &[&str])>,
    result: &str,
    vars: &mut Bindings<'a>,
) {
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|(name, bounds)| {
            let Some(upper) = scoped.resolve(classes, name, bounds, vars) else {
                return true;
            };
            let runtime = if throws_variable(result, name) {
                runtime_exception_bound(classes, &upper)
            } else {
                None
            };
            vars.insert(name, runtime.unwrap_or_else(|| Type::from_bounds(upper)));
            false
        });
        if before == pending.len() {
            break;
        }
    }
}

fn check_bounds(
    classes: &Classes<'_>,
    parameters: &[(&str, Vec<&str>)],
    vars: &Bindings<'_>,
    allow_pending: bool,
    erroneous: &[usize],
    scoped: &types::ScopedBounds<'_>,
) -> Option<()> {
    for (index, (name, bounds)) in parameters.iter().enumerate() {
        if erroneous.contains(&index) {
            continue;
        }
        check_argument_bounds(
            classes,
            vars.get(name)?,
            bounds
                .iter()
                .enumerate()
                .map(|(i, b)| scoped.read(classes, name, i, b, vars)),
            allow_pending,
            None,
        )?;
    }
    Some(())
}

fn check_argument_bounds(
    classes: &Classes<'_>,
    actual: &Type,
    bounds: impl Iterator<Item = Option<Type>>,
    allow_pending: bool,
    mut unchecked: Option<&mut bool>,
) -> Option<()> {
    if *actual == Type::Wildcard || allow_pending && actual.signature().contains("T#") {
        return Some(());
    }
    for bound in bounds {
        let limit = bound?;
        if allow_pending && limit.signature().contains("T#") {
            continue;
        }
        if !types::assignable(classes, actual, &limit).ok()? {
            *unchecked.as_deref_mut()? |= types::unchecked_bound(classes, actual, &limit)?;
        }
    }
    Some(())
}

pub(super) enum ExplicitArgumentError {
    Count(usize),
    Bounds(usize),
    Signature,
}

pub(super) fn explicit_arguments(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    method: &mut calls::Candidate<'_>,
    args: &[Type],
) -> std::result::Result<(), ExplicitArgumentError> {
    if method.raw_receiver {
        return Ok(());
    }
    let Some(sig) = method
        .binary_signature
        .as_deref()
        .filter(|s| s.starts_with('<'))
    else {
        return Ok(());
    };
    let (formals, signature) = formals(sig).ok_or(ExplicitArgumentError::Signature)?;
    if formals.len() != args.len() {
        return Err(ExplicitArgumentError::Count(formals.len()));
    }
    let mut vars = types::receiver_bindings(classes, method.owner, receiver)
        .ok_or(ExplicitArgumentError::Signature)?;
    types::bind_formals(&mut vars, &formals, args);
    let mut unchecked = false;
    let erroneous = method.owner.erroneous_formals(Some(method));
    let scoped = types::ScopedBounds::method(classes, method.owner, method, receiver);
    for (i, ((name, bounds), arg)) in formals.iter().zip(args).enumerate() {
        if erroneous.contains(&i) {
            continue;
        }
        if check_argument_bounds(
            classes,
            arg,
            bounds
                .iter()
                .enumerate()
                .map(|(j, b)| scoped.read(classes, name, j, b, &vars)),
            false,
            Some(&mut unchecked),
        )
        .is_none()
        {
            return Err(ExplicitArgumentError::Bounds(i));
        }
    }
    let (mut inputs, mut result) = signature
        .strip_prefix('(')
        .and_then(|s| s.split_once(')'))
        .ok_or(ExplicitArgumentError::Signature)?;
    let mut params = vec![];
    while !inputs.is_empty() {
        params.push(ty(&mut inputs, &vars).ok_or(ExplicitArgumentError::Signature)?);
    }
    let mut ret = ty(&mut result, &vars).ok_or(ExplicitArgumentError::Signature)?;
    specialize_method(
        classes,
        method.owner,
        receiver,
        method,
        &vars,
        &mut params,
        &mut ret,
    );
    if !result.is_empty() {
        let mut exceptions = vec![];
        while !result.is_empty() {
            result = result
                .strip_prefix('^')
                .ok_or(ExplicitArgumentError::Signature)?;
            exceptions.push(ty(&mut result, &vars).ok_or(ExplicitArgumentError::Signature)?);
        }
        method.inferred_exceptions = Some(exceptions);
    }
    method.params = params;
    method.result = ret;
    method.unchecked_inference = unchecked;
    method.fixed_parameters = true;
    Ok(())
}

pub(super) fn explicit_bounds(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    method: &calls::Candidate<'_>,
    args: &[Type],
    i: usize,
) -> Option<Vec<Type>> {
    let (formals, _) = formals(method.binary_signature.as_deref()?)?;
    let mut vars = types::receiver_bindings(classes, method.owner, receiver)?;
    types::bind_formals(&mut vars, &formals, args);
    let scoped = types::ScopedBounds::method(classes, method.owner, method, receiver);
    scoped.resolve(classes, formals[i].0, &formals[i].1, &vars)
}

/// The type variables that `method` declares, as the constructor of an anonymous subclass of
/// `receiver` names them, and its parameters. javac copies the variables if their bounds change in
/// `receiver`, but the generated constructor still names the declared ones. `None` if the bounds
/// stay the same.
pub(super) fn foreign_type_variables(
    classes: &Classes<'_>,
    receiver: &Type,
    method: &calls::Candidate<'_>,
    in_scope: impl Fn(&Class) -> Result<bool>,
) -> Result<Option<(Vec<Type>, Vec<Type>)>> {
    let owner = method.owner;
    let Some(signature) = method.binary_signature.as_deref().filter(|s| s.starts_with('<')) else {
        return Ok(None);
    };
    if method.raw_receiver {
        return Ok(None);
    }
    let declaration = types::instance_type_in(
        classes,
        owner,
        Some(crate::diagnostics::where_clauses::Declaration(owner, None)),
    )?;
    let Some((formals, parameters)) = formals(signature) else { return Ok(None) };
    let Some(vars) = types::receiver_bindings(classes, owner, Some(&declaration)) else {
        return Ok(None);
    };
    let Some(declared) = crate::signature::scoped_parameters(signature, &|name| vars.get(name).cloned()) else {
        return Ok(None);
    };
    let variables: Vec<_> = declared.into_iter().map(|(_, ty)| ty).collect();
    let bounds = |site: &Type| -> Option<Vec<_>> {
        (0..formals.len()).map(|i| explicit_bounds(classes, Some(site), method, &variables, i)).collect()
    };
    // Variables in scope can be their own arguments.
    let mut hidden = HashMap::<&str, bool>::default();
    let mut scope = Some(owner);
    while let Some(class) = scope {
        let outside = !in_scope(class)?;
        for (name, _) in class.signature.as_deref().and_then(crate::signature::formals).into_iter().flat_map(|f| f.0) {
            hidden.entry(name).or_insert(outside);
        }
        scope = class.outer_instance().map(|name| classes.get(name)).transpose()?;
    }
    let unchanged = crate::syntax::map_variables(&declaration, &|name, bound| {
        hidden.get(name).copied().unwrap_or(false).then(|| {
            let name = format!("{}{name}", crate::syntax::FRESH_VARIABLE);
            Type::Variable(name.into(), bound.clone().into())
        })
    });
    if bounds(receiver) == bounds(&unchanged) {
        return Ok(None);
    }
    let Some(mut vars) = types::receiver_bindings(classes, owner, Some(receiver)) else {
        return Ok(None);
    };
    types::bind_formals(&mut vars, &formals, &variables);
    let Some((mut inputs, _)) = parameters.strip_prefix('(').and_then(|s| s.split_once(')')) else {
        return Ok(None);
    };
    let mut params = vec![];
    while !inputs.is_empty() {
        let Some(param) = ty(&mut inputs, &vars) else { return Ok(None) };
        params.push(param);
    }
    Ok(Some((variables, params)))
}

#[derive(Clone)]
pub(super) struct InferredCall {
    pub unchecked: bool,
    pub expanded: bool,
    pub params: Vec<Type>,
    pub result: Type,
    pub exceptions: Option<Vec<Type>>,
    /// Why the return type is incompatible with the target type, when inference gave up on
    /// it (javac reports it at the invocation).
    pub target_error: Option<String>,
    /// The target error holds even though the result converts to the target.
    pub forced_target: bool,
}

impl InferredCall {
    /// The formal of argument `index`.
    pub(super) fn parameter(&self, index: usize) -> Option<&Type> {
        match self.params.last() {
            Some(Type::Array(component, _)) if self.expanded && index + 1 >= self.params.len() => {
                Some(component)
            }
            _ => self.params.get(index),
        }
    }
}
