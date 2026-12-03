use crate::syntax::Type;
use std::collections::HashMap;

pub(crate) type Bindings<'a> = HashMap<&'a str, Type>;

pub(crate) fn ty(s: &mut &str, bindings: &Bindings<'_>) -> Option<Type> {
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
        return Some(ty(s, bindings)?.array_of(1));
    }
    if let Some(rest) = s.strip_prefix('L') {
        *s = rest;
        let mut owner: Option<Type> = None;
        loop {
            let end = s.find(['<', '.', ';'])?;
            let segment = &s[..end];
            let name = match &owner {
                Some(t) => format!("{}${segment}", t.class_name()?),
                None => segment.to_owned(),
            };
            *s = &s[end..];
            let mut args = vec![];
            if let Some(tail) = s.strip_prefix('<') {
                *s = tail;
                while !s.starts_with('>') {
                    args.push(ty(s, bindings)?);
                }
                *s = &s[1..];
            }
            let inner = if args.is_empty() {
                Type::Object(name)
            } else {
                Type::Parameterized(name, args)
            };
            let value = match owner {
                Some(outer) => Type::Member(Box::new(outer), Box::new(inner)),
                None => inner,
            };
            if let Some(rest) = s.strip_prefix(';') {
                *s = rest;
                return Some(value);
            }
            *s = s.strip_prefix('.')?;
            owner = Some(value);
        }
    }
    if let Some(tail) = s.strip_prefix('V') {
        *s = tail;
        return Some(Type::Void);
    }
    crate::classpath::value_type(s)
}

fn bound<'a>(rest: &mut &'a str) -> Option<&'a str> {
    let text = *rest;
    let mut depth = 0usize;
    for (i, b) in text.bytes().enumerate() {
        match b {
            b'<' => depth += 1,
            b'>' => depth = depth.checked_sub(1)?,
            b';' if depth == 0 => {
                *rest = &text[i + 1..];
                return Some(&text[..=i]);
            }
            _ => {}
        }
    }
    None
}

type Formals<'a> = (Vec<(&'a str, Vec<&'a str>)>, &'a str);
pub(crate) fn formals(signature: &str) -> Option<Formals<'_>> {
    let mut rest = signature.strip_prefix('<')?;
    let mut parameters = vec![];
    while !rest.starts_with('>') {
        let (name, tail) = rest.split_once(':')?;
        rest = tail;
        let mut bounds = vec![];
        if !rest.starts_with(':') {
            bounds.push(bound(&mut rest)?);
        }
        while let Some(tail) = rest.strip_prefix(':') {
            rest = tail;
            bounds.push(bound(&mut rest)?);
        }
        parameters.push((name, bounds));
    }
    Some((parameters, &rest[1..]))
}

pub(crate) fn declaration_parameters(signature: &str) -> Option<Vec<(&str, Type)>> {
    let (formals, _) = formals(signature)?;
    let mut vars = Bindings::new();
    for (name, _) in &formals {
        vars.insert(
            *name,
            Type::Variable(
                (*name).into(),
                Box::new(Type::Object("java/lang/Object".into())),
            ),
        );
    }
    let mut args = vec![];
    for (name, bounds) in formals {
        let bound = Type::from_bounds(
            bounds
                .iter()
                .map(|s| ty(&mut &**s, &vars))
                .collect::<Option<Vec<_>>>()?,
        );
        let parameter = Type::Variable(name.into(), Box::new(bound));
        vars.insert(name, parameter.clone());
        args.push((name, parameter));
    }
    Some(args)
}
