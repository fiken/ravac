use super::*;

type Bindings<'a> = HashMap<&'a str, Type>;

fn ty(s: &mut &str, bindings: &Bindings<'_>) -> Option<Type> {
    if let Some(rest) = s.strip_prefix('+') {
        *s = rest;
        return Some(Type::Extends(Box::new(ty(s, bindings)?)));
    }
    if let Some(rest) = s.strip_prefix('-') {
        *s = rest;
        return Some(Type::Super(Box::new(ty(s, bindings)?)));
    }
    if let Some(rest) = s.strip_prefix('*') {
        *s = rest;
        return Some(Type::Wildcard);
    }
    if let Some(rest) = s.strip_prefix('T') {
        let (name, tail) = rest.split_once(';')?;
        *s = tail;
        return bindings.get(name).cloned();
    }
    if let Some(rest) = s.strip_prefix('[') {
        *s = rest;
        return Some(Type::Array(format!("[{}", ty(s, bindings)?.descriptor())));
    }
    if let Some(rest) = s.strip_prefix('L') {
        let end = rest.find(['<', ';'])?;
        let name = rest[..end].to_owned();
        *s = &rest[end..];
        let mut args = vec![];
        if let Some(tail) = s.strip_prefix('<') {
            *s = tail;
            while !s.starts_with('>') {
                args.push(ty(s, bindings)?);
            }
            *s = &s[1..];
        }
        *s = s.strip_prefix(';')?;
        return Some(if args.is_empty() {
            Type::Object(name)
        } else {
            Type::Parameterized(name, args)
        });
    }
    if let Some(tail) = s.strip_prefix('V') {
        *s = tail;
        return Some(Type::Void);
    }
    crate::classpath::value_type(s)
}

fn bindings<'a>(class: &'a Class, actual: &Type) -> Bindings<'a> {
    if let Type::Parameterized(_, args) = actual
        && let Ok((names, _)) = unbounded_parameters(class)
    {
        return names.into_iter().zip(args.iter().cloned()).collect();
    }
    Bindings::new()
}

pub(super) fn as_super(classes: &Classes<'_>, actual: &Type, target: &str) -> Result<Option<Type>> {
    let mut pending = vec![actual.clone()];
    let mut seen = HashSet::new();
    while let Some(t) = pending.pop() {
        let (Type::Object(name) | Type::Parameterized(name, _)) = &t else {
            continue;
        };
        if name == target {
            return Ok(Some(t));
        }
        if !seen.insert(name.clone()) || !classes.is_subtype(name, target)? {
            continue;
        }
        let class = classes.get(name)?;
        let vars = bindings(class, &t);
        let mut sig = class.signature.as_deref().unwrap_or("");
        if sig.starts_with('<') {
            sig = unbounded_parameters(class).map_or("", |(_, s)| s);
        }
        let mut parents = HashMap::new();
        while let Some(parent) = ty(&mut sig, &vars) {
            if let Type::Parameterized(n, _) = &parent {
                parents.insert(n.clone(), parent);
            }
        }
        for parent in class.parent.iter().chain(&class.interfaces) {
            pending.push(
                parents
                    .remove(parent)
                    .unwrap_or_else(|| Type::Object(parent.clone())),
            );
        }
    }
    Ok(None)
}

pub(super) fn method_types(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
) -> Result<Option<(Vec<Type>, Type)>> {
    let Some(mut sig) = method
        .binary_signature
        .as_deref()
        .and_then(|s| s.strip_prefix('('))
    else {
        return Ok(None);
    };
    let mut vars = Bindings::new();
    if let Some(receiver) = receiver
        && let Some(actual) = as_super(classes, receiver, &owner.name)?
    {
        vars = bindings(owner, &actual);
    }
    let mut params = vec![];
    while !sig.starts_with(')') {
        let Some(param) = ty(&mut sig, &vars) else {
            return Ok(None);
        };
        params.push(param);
    }
    let result = ty(&mut &sig[1..], &vars);
    Ok(result
        .filter(|_| params.len() == method.params.len())
        .map(|r| (params, r)))
}

fn bind_result<'a>(sig: &mut &'a str, target: &Type, vars: &mut Bindings<'a>) -> Option<()> {
    *sig = sig.strip_prefix(['+', '-']).unwrap_or(sig);
    if let (Some(rest), Type::Array(desc)) = (sig.strip_prefix('['), target) {
        *sig = rest;
        let item = crate::classpath::value_type(&mut &desc[1..])?;
        return bind_result(sig, &item, vars);
    }
    if let Some(rest) = sig.strip_prefix('T') {
        let (name, tail) = rest.split_once(';')?;
        if !target.reference() || *target == Type::Wildcard {
            return None;
        }
        if let Some(old) = vars.insert(name, target.clone())
            && old != *target
        {
            return None;
        }
        *sig = tail;
    } else if let Type::Parameterized(name, args) = target {
        *sig = sig
            .strip_prefix('L')?
            .strip_prefix(name)?
            .strip_prefix('<')?;
        for arg in args {
            bind_result(sig, arg, vars)?;
        }
        *sig = sig.strip_prefix(">;")?;
    } else {
        *sig = sig.strip_prefix(&target.descriptor())?;
    }
    Some(())
}

pub(super) fn from_target(
    method: &Method,
    target: &Type,
    args: &[Expr],
) -> Option<(Vec<Type>, Type)> {
    let (mut formals, signature) = method
        .binary_signature
        .as_deref()?
        .strip_prefix('<')?
        .split_once('>')?;
    let (mut parameters, mut result) = signature.strip_prefix('(')?.split_once(')')?;
    let mut vars = Bindings::new();
    bind_result(&mut result, target, &mut vars)?;
    let mut formals_count = 0;
    while !formals.is_empty() {
        let (name, rest) = formals.split_once(':')?;
        vars.get(name)?;
        formals_count += 1;
        formals = rest.strip_prefix("Ljava/lang/Object;")?;
    }
    if formals_count != vars.len() {
        return None;
    }
    let mut params = vec![];
    for arg in args {
        if matches!(arg, Expr::BoundReference(..))
            && let Some(rest) = parameters.strip_prefix('L')
        {
            let (name, inner) = rest.split_once('<')?;
            if name.contains(';') {
                return None;
            }
            parameters = inner;
            let mut arguments = vec![];
            while !parameters.starts_with('>') {
                parameters = parameters.strip_prefix(['+', '-']).unwrap_or(parameters);
                arguments.push(ty(&mut parameters, &vars)?);
            }
            parameters = parameters.strip_prefix(">;")?;
            params.push(Type::Parameterized(name.to_owned(), arguments));
        } else {
            params.push(ty(&mut parameters, &vars)?);
        }
    }
    parameters.is_empty().then(|| (params, target.clone()))
}

pub(super) fn from_arguments(method: &Method, actual: &[Type]) -> Option<(Vec<Type>, Type)> {
    let (mut formals, signature) = method
        .binary_signature
        .as_deref()?
        .strip_prefix('<')?
        .split_once('>')?;
    let (parameters, result) = signature.strip_prefix('(')?.split_once(')')?;
    let mut vars = Bindings::new();
    let mut rest = parameters;
    for (index, arg) in actual.iter().enumerate() {
        let mut next = rest;
        if bind_result(&mut next, arg, &mut vars).is_some() {
            rest = next;
        } else if method.flags & VARARGS != 0
            && index + 1 == method.params.len()
            && rest.starts_with("[T")
        {
            rest = &rest[1..];
            bind_result(&mut rest, arg, &mut vars)?;
            break;
        } else {
            ty(&mut rest, &vars)?;
        }
    }
    if !rest.is_empty() {
        return None;
    }
    while !formals.is_empty() {
        let (name, tail) = formals.split_once(':')?;
        vars.get(name)?;
        formals = tail.strip_prefix("Ljava/lang/Object;")?;
    }
    let mut rest = parameters;
    let mut params = vec![];
    while !rest.is_empty() {
        params.push(ty(&mut rest, &vars)?);
    }
    Some((params, ty(&mut &*result, &vars)?))
}

pub(super) struct CallbackCall {
    pub parameter: Type,
    pub result: Type,
    pub exceptions: Vec<String>,
}

// Specialize one method variable from a functional argument's return type.
pub(super) fn callback_call(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    output: Option<&Type>,
) -> Result<Option<CallbackCall>> {
    let Some((formals, sig)) = method
        .binary_signature
        .as_deref()
        .and_then(|s| s.strip_prefix('<'))
        .and_then(|s| s.split_once('>'))
    else {
        return Ok(None);
    };
    let Some((variable, mut limit)) = formals.split_once(':') else {
        return Ok(None);
    };
    let Some(bound) = ty(&mut limit, &Bindings::new()) else {
        return Ok(None);
    };
    if !limit.is_empty() {
        return Ok(None);
    }
    let actual = output.unwrap_or(&bound);
    if !assignable(classes, actual, &bound)? {
        return Ok(None);
    }
    let mut vars = Bindings::new();
    if let Some(receiver) = receiver
        && let Some(projected) = as_super(classes, receiver, &owner.name)?
    {
        vars = bindings(owner, &projected);
    }
    vars.insert(variable, actual.clone());
    let Some(mut sig) = sig.strip_prefix('(') else {
        return Ok(None);
    };
    let Some(parameter) = ty(&mut sig, &vars) else {
        return Ok(None);
    };
    let Some(mut sig) = sig.strip_prefix(')') else {
        return Ok(None);
    };
    let Some(result) = ty(&mut sig, &vars) else {
        return Ok(None);
    };
    let mut exceptions = vec![];
    if sig.is_empty() {
        exceptions.clone_from(&method.exceptions);
    } else {
        while let Some(tail) = sig.strip_prefix('^') {
            sig = tail;
            let Some(Type::Object(name)) = ty(&mut sig, &vars) else {
                return Ok(None);
            };
            exceptions.push(name);
        }
        if !sig.is_empty() {
            return Ok(None);
        }
    }
    Ok(Some(CallbackCall {
        parameter,
        result,
        exceptions,
    }))
}
