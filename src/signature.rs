use crate::hash::HashMap;
use crate::syntax::{ScopedTypeBound, Type, VariableDeclaration};
use std::rc::Rc;

pub(crate) type Bindings<'a> = HashMap<&'a str, Type>;

pub(crate) fn ty(s: &mut &str, bindings: &Bindings<'_>) -> Option<Type> {
    read_type(s, &mut |name| bindings.get(name).cloned())
}

/// Like `ty`, with each type variable left as a variable of that name.
pub(crate) fn read_placeholders(s: &mut &str) -> Option<Type> {
    read_type(s, &mut |name| {
        Some(Type::Variable(
            name.into(),
            Type::Object("java/lang/Object".into()).into(),
        ))
    })
}

/// Calls `visit` with the name of each type variable in `signature`.
pub(crate) fn visit_variables(signature: &str, visit: &mut dyn FnMut(&str)) {
    read_type(&mut &*signature, &mut |name| {
        visit(name);
        Some(Type::Wildcard)
    });
}

pub(crate) fn names_variable(signature: &str) -> bool {
    let mut found = false;
    visit_variables(signature, &mut |_| found = true);
    found
}

fn read_type(s: &mut &str, resolve: &mut dyn FnMut(&str) -> Option<Type>) -> Option<Type> {
    // All signature tags are ASCII. Only consume a byte after recognizing
    // the tag, so a malformed non-ASCII prefix still reaches value_type.
    match *s.as_bytes().first()? {
        sign @ (b'+' | b'-') => {
            *s = &s[1..];
            return Some(match read_type(s, resolve)? {
                bound if sign == b'+' => bound.upper_wildcard(),
                bound => bound.lower_wildcard(),
            });
        }
        b'*' => {
            *s = &s[1..];
            return Some(Type::Wildcard);
        }
        b'T' => {
            let (name, tail) = s[1..].split_once(';')?;
            *s = tail;
            return resolve(name);
        }
        b'[' => {
            *s = &s[1..];
            return Some(read_type(s, resolve)?.array_of(1));
        }
        b'V' => {
            *s = &s[1..];
            return Some(Type::Void);
        }
        b'L' => *s = &s[1..],
        _ => return crate::classpath::value_type(s),
    }
    let mut owner: Option<Type> = None;
    loop {
        let end = s.bytes().position(|b| matches!(b, b'<' | b'.' | b';'))?;
        let segment = &s[..end];
        let name: crate::syntax::ClassRef = match &owner {
            Some(t) => format!("{}${segment}", t.class_name()?).into(),
            None => segment.into(),
        };
        *s = &s[end..];
        let mut args = vec![];
        if s.as_bytes().first() == Some(&b'<') {
            *s = &s[1..];
            while s.as_bytes().first() != Some(&b'>') {
                args.push(read_type(s, resolve)?);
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
        if s.as_bytes().first() == Some(&b';') {
            *s = &s[1..];
            return Some(value);
        }
        *s = s.strip_prefix('.')?;
        owner = Some(value);
    }
}

pub(crate) fn bound<'a>(rest: &mut &'a str) -> Option<&'a str> {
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
    if signature.as_bytes().first() != Some(&b'<') {
        return None;
    }
    let mut rest = &signature[1..];
    let mut parameters = vec![];
    while rest.as_bytes().first() != Some(&b'>') {
        let (name, tail) = rest.split_once(':')?;
        rest = tail;
        let mut bounds = Vec::with_capacity(1);
        if rest.as_bytes().first() != Some(&b':') {
            bounds.push(bound(&mut rest)?);
        }
        while rest.as_bytes().first() == Some(&b':') {
            rest = &rest[1..];
            bounds.push(bound(&mut rest)?);
        }
        parameters.push((name, bounds));
    }
    Some((parameters, &rest[1..]))
}

/// Whether a generic method signature names no type variables beyond its own.
pub(crate) fn uses_only_formals(signature: &str) -> bool {
    let Some((parameters, rest)) = formals(signature) else {
        return false;
    };
    let mut own = |name: &str| {
        parameters
            .iter()
            .any(|(formal, _)| *formal == name)
            .then(|| Type::Object("java/lang/Object".into()))
    };
    for (_, bounds) in &parameters {
        for bound in bounds {
            let mut text = *bound;
            if read_type(&mut text, &mut own).is_none() {
                return false;
            }
        }
    }
    let Some(mut text) = rest.strip_prefix('(') else {
        return false;
    };
    while !text.starts_with(')') {
        if read_type(&mut text, &mut own).is_none() {
            return false;
        }
    }
    text = &text[1..];
    text.starts_with('V') || read_type(&mut text, &mut own).is_some()
}

pub(crate) fn result_depends_on_formals(signature: &str) -> bool {
    let Some((parameters, rest)) = formals(signature) else {
        return false;
    };
    let Some((_, mut result)) = rest.split_once(')') else {
        return true;
    };
    read_type(&mut result, &mut |name| {
        (!parameters.iter().any(|(formal, _)| *formal == name))
            .then(|| Type::Object("java/lang/Object".into()))
    })
    .is_none()
}

pub(crate) fn declaration_parameters(signature: &str) -> Option<Vec<(&str, Type)>> {
    scoped_parameters(signature, &|_| None)
}

pub(crate) fn scoped_parameters<'a>(
    signature: &'a str,
    enclosing: &dyn Fn(&str) -> Option<Type>,
) -> Option<Vec<(&'a str, Type)>> {
    qualified_parameters(signature, &[], &|name, _| enclosing(name), &|_| None)
}

pub(crate) fn qualified_parameters<'a>(
    signature: &'a str,
    scoped: &[ScopedTypeBound],
    enclosing: &dyn Fn(&str, Option<&str>) -> Option<Type>,
    declaration: &dyn Fn(&str) -> Option<Rc<VariableDeclaration>>,
) -> Option<Vec<(&'a str, Type)>> {
    let (formals, _) = formals(signature)?;
    let origins = formals
        .iter()
        .filter_map(|(name, _)| Some((*name, declaration(name)?)))
        .collect();
    let mut resolved = resolve_parameters_in(
        &formals,
        Bindings::default(),
        "",
        enclosing,
        origins,
        scoped,
    )?;
    if formals.len() != resolved.len() {
        return formals
            .into_iter()
            .map(|(name, _)| Some((name, resolved.get(name)?.clone())))
            .collect();
    }
    formals
        .into_iter()
        .map(|(name, _)| Some((name, resolved.remove(name)?)))
        .collect()
}

pub(crate) fn resolve_parameters<'a>(
    formals: &[(&'a str, Vec<&'a str>)],
    initial: Bindings<'a>,
    prefix: &str,
    enclosing: &dyn Fn(&str) -> Option<Type>,
) -> Option<Bindings<'a>> {
    resolve_parameters_in(
        formals,
        initial,
        prefix,
        &|name, _| enclosing(name),
        HashMap::default(),
        &[],
    )
}

fn resolve_parameters_in<'a>(
    formals: &[(&'a str, Vec<&'a str>)],
    initial: Bindings<'a>,
    prefix: &str,
    enclosing: &dyn Fn(&str, Option<&str>) -> Option<Type>,
    origins: HashMap<&'a str, Rc<VariableDeclaration>>,
    scoped: &[ScopedTypeBound],
) -> Option<Bindings<'a>> {
    let mut resolver = ParameterResolver {
        declarations: formals
            .iter()
            .rev()
            .map(|(name, bounds)| (*name, bounds.as_slice()))
            .collect(),
        resolved: initial,
        visiting: Vec::new(),
        links: origins,
        scoped,
        prefix,
        enclosing,
    };
    for (name, _) in formals {
        resolver.resolve(name)?;
    }
    Some(resolver.resolved)
}

struct ParameterResolver<'a, 'b> {
    declarations: HashMap<&'a str, &'b [&'a str]>,
    resolved: Bindings<'a>,
    visiting: Vec<&'a str>,
    links: HashMap<&'a str, Rc<VariableDeclaration>>,
    scoped: &'b [ScopedTypeBound],
    prefix: &'b str,
    enclosing: &'b dyn Fn(&str, Option<&str>) -> Option<Type>,
}

impl ParameterResolver<'_, '_> {
    fn resolve(&mut self, name: &str) -> Option<Type> {
        if let Some(known) = self.resolved.get(name) {
            return Some(known.clone());
        }
        let Some((&name, &bounds)) = self.declarations.get_key_value(name) else {
            return (self.enclosing)(name, None);
        };
        let variable = format!("{}{name}", self.prefix);
        if self.visiting.contains(&name) {
            let bound = crate::syntax::VariableBound::recursive(
                self.recursive_erasure(name)?,
                self.links.entry(name).or_default().clone(),
            );
            return Some(Type::Variable(variable.into(), bound));
        }
        self.visiting.push(name);
        let upper = bounds
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if let Some(source) = self
                    .scoped
                    .iter()
                    .find(|b| b.parameter == name && b.index == i)
                {
                    return Some(crate::syntax::map_variable_bounds(
                        &source.ty,
                        &mut |n, b| {
                            if let Some(owner) = b.hidden_owner() {
                                (self.enclosing)(n, Some(owner))
                            } else {
                                self.resolve(n)
                            }
                        },
                    ));
                }
                read_type(&mut &**s, &mut |n| self.resolve(n))
            })
            .collect::<Option<Vec<_>>>()?;
        self.visiting.pop();
        let bound = crate::syntax::VariableBound::complete(
            Type::from_bounds(upper),
            self.links.get(name).cloned(),
        );
        let result = Type::Variable(variable.into(), bound);
        self.resolved.insert(name, result.clone());
        Some(result)
    }

    fn recursive_erasure(&self, name: &str) -> Option<Type> {
        let mut current = name;
        let mut seen = Vec::new();
        while let Some(bounds) = self.declarations.get(current) {
            if seen.contains(&current) {
                return None;
            }
            seen.push(current);
            let mut first = *bounds.first()?;
            if let Some(parent) = first.strip_prefix('T').and_then(|s| s.strip_suffix(';')) {
                current = parent;
            } else {
                return Some(
                    read_type(&mut first, &mut |_| {
                        Some(Type::Object("java/lang/Object".into()))
                    })?
                    .erased(),
                );
            }
        }
        Some((self.enclosing)(current, None)?.erased())
    }
}

/// The types a method signature mentions: type parameter bounds, parameters and the result.
pub(crate) fn mentioned_types(signature: &str) -> Vec<Type> {
    let mut types = vec![];
    let mut rest = signature;
    if let Some((parameters, tail)) = formals(signature) {
        for mut bound in parameters.into_iter().flat_map(|(_, bounds)| bounds) {
            types.extend(read_placeholders(&mut bound));
        }
        rest = tail;
    }
    rest = rest.strip_prefix('(').unwrap_or(rest);
    while !rest.is_empty() && !rest.starts_with('^') {
        rest = rest.strip_prefix(')').unwrap_or(rest);
        match read_placeholders(&mut rest) {
            Some(ty) => types.push(ty),
            None => break,
        }
    }
    types
}

pub(crate) fn warning_parameters(signature: &str) -> Option<(String, Vec<Type>)> {
    warning_types(signature).map(|(prefix, params, _)| (prefix, params))
}

/// The type parameters, parameter types and result of a method.
pub(crate) fn warning_types(signature: &str) -> Option<(String, Vec<Type>, Option<Type>)> {
    let (prefix, signature) = if let Some((vars, rest)) = formals(signature) {
        (
            format!(
                "<{}>",
                vars.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(",")
            ),
            rest,
        )
    } else {
        (String::new(), signature)
    };
    let mut rest = signature.strip_prefix('(')?;
    let mut params = vec![];
    let mut variable = |name: &str| {
        Some(Type::Variable(
            name.into(),
            Type::Object("java/lang/Object".into()).into(),
        ))
    };
    while !rest.starts_with(')') {
        params.push(read_type(&mut rest, &mut variable)?);
    }
    let mut rest = &rest[1..];
    let result = (!rest.starts_with('V')).then(|| read_type(&mut rest, &mut variable)).flatten();
    Some((prefix, params, result))
}
