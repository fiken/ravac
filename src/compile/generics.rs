use super::*;

type Bindings<'a> = HashMap<&'a str, Type>;

fn ty(s: &mut &str, bindings: &Bindings<'_>) -> Option<Type> {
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
