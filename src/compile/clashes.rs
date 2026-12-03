use super::*;
use crate::diagnostics::print_types;
use crate::signature::{formals, ty};
use std::cell::OnceCell;

struct Signature {
    params: Vec<Type>,
    bounds: Vec<Vec<Type>>,
    names: Vec<String>,
}

impl Signature {
    fn same(&self, other: &Self) -> bool {
        same_types(&self.params, &other.params)
            && self.bounds.len() == other.bounds.len()
            && self
                .bounds
                .iter()
                .zip(&other.bounds)
                .all(|(a, b)| same_bounds(a, b))
    }
    fn subsignature(&self, other: &Self) -> bool {
        self.same(other)
            || self.bounds.is_empty()
                && self.params.len() == other.params.len()
                && self
                    .params
                    .iter()
                    .zip(&other.params)
                    .all(|(a, b)| same_type(a, &b.erased()))
    }
    fn params_text(&self, classes: &Classes<'_>) -> String {
        let mut text = print_types(classes, &self.params);
        for (i, name) in self.names.iter().enumerate() {
            text = text.replace(&format!("#M{i}#"), name);
        }
        text
    }
    fn display(&self, member: &Member<'_>, classes: &Classes<'_>) -> String {
        let prefix = if self.names.is_empty() {
            String::new()
        } else {
            format!("<{}>", self.names.join(","))
        };
        let mut params = self.params_text(classes);
        if member.method.flags & VARARGS != 0 && params.ends_with("[]") {
            params.truncate(params.len() - 2);
            params.push_str("...");
        }
        format!("{prefix}{}({params})", member.name(classes))
    }
}

fn same_types(a: &[Type], b: &[Type]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_type(a, b))
}

fn same_bounds(a: &[Type], b: &[Type]) -> bool {
    a.len() == b.len() && a.iter().all(|t| b.iter().any(|u| same_type(t, u)))
}

fn same_type(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Variable(a, _), Type::Variable(b, _)) => a == b,
        (Type::Wildcard, Type::Extends(t)) | (Type::Extends(t), Type::Wildcard) => {
            matches!(t.as_ref(),Type::Object(n) if n=="java/lang/Object")
        }
        (Type::Array(a), Type::Array(b))
        | (Type::Extends(a), Type::Extends(b))
        | (Type::Super(a), Type::Super(b)) => same_type(a, b),
        (Type::Parameterized(a, x), Type::Parameterized(b, y)) => a == b && same_types(x, y),
        (Type::Member(a, x), Type::Member(b, y)) => same_type(a, b) && same_type(x, y),
        (Type::Member(outer, inner), t) | (t, Type::Member(outer, inner))
            if **outer == outer.erased() =>
        {
            same_type(inner, t)
        }
        (Type::Intersection(a), Type::Intersection(b)) => same_bounds(a, b),
        _ => a == b,
    }
}

struct Member<'a> {
    owner: &'a Class,
    method: &'a Method,
    signature: OnceCell<Option<Signature>>,
}

impl Member<'_> {
    fn name(&self, classes: &Classes<'_>) -> String {
        if self.method.name == "<init>" {
            classes
                .qualified_name(&self.owner.name)
                .rsplit('.')
                .next()
                .unwrap()
                .into()
        } else {
            self.method.name.clone()
        }
    }
    fn erased_matches(&self, other: &Self) -> bool {
        self.method
            .params
            .iter()
            .zip(&other.method.params)
            .all(|((_, a), (_, b))| a == b || a.descriptor() == b.descriptor())
    }
    fn signature(&self, classes: &Classes<'_>, receiver: &Type) -> Option<&Signature> {
        self.signature
            .get_or_init(|| self.adapt(classes, receiver))
            .as_ref()
    }
    fn adapt(&self, classes: &Classes<'_>, receiver: &Type) -> Option<Signature> {
        let plain = |erase: bool| Signature {
            params: self
                .method
                .params
                .iter()
                .map(|(_, t)| if erase { t.erased() } else { t.clone() })
                .collect(),
            bounds: vec![],
            names: vec![],
        };
        let Some(sig) = self.method.binary_signature.as_deref() else {
            return Some(plain(false));
        };
        let projected = generics::as_super(classes, receiver, &self.owner.name).ok()??;
        if self.method.flags & STATIC == 0
            && self
                .owner
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
            && matches!(projected, Type::Object(_))
        {
            return Some(plain(true));
        }
        let mut vars = generics::bindings(classes, self.owner, &projected).ok()?;
        let (parameters, rest) = formals(sig).unwrap_or_else(|| (vec![], sig));
        let mut names = vec![];
        for (name, _) in &parameters {
            vars.remove(name);
        }
        let declared =
            crate::signature::resolve_parameters(&parameters, vars.clone(), "", &|_| None)?;
        for (i, (name, _)) in parameters.iter().enumerate() {
            names.push((*name).into());
            vars.insert(
                name,
                Type::Variable(format!("#M{i}#"), Box::new(declared.get(name)?.erased())),
            );
        }
        let mut bounds = vec![];
        for (_, list) in &parameters {
            bounds.push(
                list.iter()
                    .map(|s| ty(&mut &**s, &vars))
                    .collect::<Option<Vec<_>>>()?,
            );
        }
        let mut rest = rest.strip_prefix('(')?;
        let mut params = vec![];
        while !rest.starts_with(')') {
            params.push(ty(&mut rest, &vars)?);
        }
        if params.len() != self.method.params.len() {
            return None;
        }
        Some(Signature {
            params,
            bounds,
            names,
        })
    }
}

fn clash(
    classes: &Classes<'_>,
    receiver: &Type,
    a: &Member<'_>,
    b: &Member<'_>,
    indirect: Option<&Class>,
    raw: bool,
) -> String {
    let left = a.signature(classes, receiver).unwrap();
    let right = b.signature(classes, receiver).unwrap();
    let owner = classes.qualified_name(&a.owner.name);
    let other = classes.qualified_name(&b.owner.name);
    if !raw {
        return format!(
            "{owner}.{} and {other}.{} clash after type erasure",
            left.display(a, classes),
            right.display(b, classes)
        );
    }
    if a.method.flags & STATIC != 0 {
        return format!(
            "compiler.err.name.clash.same.erasure.no.hide: {}, {owner}, {}, {other}",
            left.display(a, classes),
            right.display(b, classes)
        );
    }
    let pair = format!(
        "{}, {}, {owner}, {}, {}, {other}",
        a.method.name,
        left.params_text(classes),
        b.method.name,
        right.params_text(classes)
    );
    if let Some(site) = indirect {
        let kind = if site.flags & INTERFACE != 0 {
            "interface"
        } else {
            "class"
        };
        let name = classes.qualified_name(&site.name);
        format!(
            "compiler.err.name.clash.same.erasure.no.override.1: {kind}, {}, {pair}",
            name.rsplit('.').next().unwrap()
        )
    } else {
        format!("compiler.err.name.clash.same.erasure.no.override: {pair}")
    }
}

pub(crate) fn duplicate(
    classes: &Classes<'_>,
    owner: &Class,
    first: usize,
    second: usize,
) -> Result<String> {
    let receiver = generics::instance_type(classes, owner)?;
    let member = |index: usize| Member {
        owner,
        method: &owner.methods[index],
        signature: OnceCell::new(),
    };
    let prior = &member(first);
    let m = &member(second);
    let a = m.signature(classes, &receiver);
    let b = prior.signature(classes, &receiver);
    let (Some(a), Some(b)) = (a, b) else {
        return Err(format!("duplicate method '{}'", m.method.name));
    };
    let class = m.owner;
    let name = classes.qualified_name(&class.name);
    let message = if (m.method.flags ^ prior.method.flags) & VARARGS != 0 {
        format!(
            "compiler.err.array.and.varargs: {}, {}, {name}",
            a.display(m, classes),
            b.display(prior, classes)
        )
    } else if a.same(b) {
        let kind = if m.method.name == "<init>" {
            "constructor"
        } else {
            "method"
        };
        let owner_kind = if class.components.is_some() {
            "record"
        } else if class.is_enum_declaration() {
            "enum"
        } else if class.flags & INTERFACE != 0 && class.definition.is_none() {
            "interface"
        } else {
            "class"
        };
        format!(
            "compiler.err.already.defined: kindname.{kind}, {}, kindname.{owner_kind}, {name}",
            b.display(prior, classes)
        )
    } else {
        format!(
            "compiler.err.name.clash.same.erasure: {}, {}",
            a.display(m, classes),
            b.display(prior, classes)
        )
    };
    Ok(message)
}

fn declared_clash(
    classes: &Classes<'_>,
    receiver: &Type,
    m: &Member<'_>,
    ancestors: &[Member<'_>],
    raw: bool,
) -> Option<String> {
    for overridden in std::iter::once(m).chain(ancestors) {
        let direct = std::ptr::eq(m, overridden);
        if !direct && (m.method.flags & STATIC != 0 || overridden.method.flags & STATIC != 0) {
            continue;
        }
        let conflict = ancestors.iter().find(|other| {
            if std::ptr::eq(*other, overridden)
                || (other.method.flags ^ m.method.flags) & STATIC != 0
                || (m.method.binary_signature.is_none()
                    && overridden.method.binary_signature.is_none()
                    && other.method.binary_signature.is_none())
                || !overridden.erased_matches(other)
            {
                return false;
            }
            let (Some(own), Some(a), Some(b)) = (
                m.signature(classes, receiver),
                overridden.signature(classes, receiver),
                other.signature(classes, receiver),
            ) else {
                return false;
            };
            (direct || own.subsignature(a)) && !own.subsignature(b)
        });
        if let Some(other) = conflict {
            return Some(clash(
                classes,
                receiver,
                overridden,
                other,
                (!direct).then_some(m.owner),
                raw,
            ));
        }
    }
    None
}

fn inherited_clash(
    classes: &Classes<'_>,
    receiver: &Type,
    class: &Class,
    group: &[Member<'_>],
    n: usize,
    raw: bool,
) -> Option<String> {
    for (i, b) in group[n..].iter().enumerate() {
        for a in &group[n..n + i] {
            if a.owner.name == b.owner.name
                || (a.method.flags | b.method.flags) & STATIC != 0
                || a.method.binary_signature.is_none() && b.method.binary_signature.is_none()
                || !a.erased_matches(b)
            {
                continue;
            }
            let (Some(left), Some(right)) = (
                a.signature(classes, receiver),
                b.signature(classes, receiver),
            ) else {
                continue;
            };
            if left.subsignature(right) || right.subsignature(left) {
                continue;
            }
            if class.parent.iter().chain(&class.interfaces).any(|p| {
                classes.is_subtype(p, &a.owner.name).unwrap_or(false)
                    && classes.is_subtype(p, &b.owner.name).unwrap_or(false)
            }) {
                continue;
            }
            if group
                .iter()
                .filter_map(|m| m.signature(classes, receiver))
                .any(|s| s.subsignature(left) && s.subsignature(right))
            {
                continue;
            }
            return Some(clash(classes, receiver, b, a, None, raw));
        }
    }
    None
}

pub(super) fn check(
    class: &Class,
    inherited: &[&Class],
    classes: &Classes<'_>,
    raw: bool,
) -> Result<Vec<(usize, String)>> {
    if class
        .methods
        .iter()
        .chain(inherited.iter().flat_map(|owner| &owner.methods))
        .all(|m| {
            m.binary_signature
                .as_deref()
                .is_none_or(|s| s.starts_with("()") || m.name.starts_with('<'))
        })
    {
        return Ok(vec![]);
    }
    let mut groups: Vec<Vec<Member<'_>>> = vec![];
    let mut indices = HashMap::new();
    let multiple_parents = class.interfaces.len() > 1
        || (!class.interfaces.is_empty()
            && class
                .parent
                .as_deref()
                .is_some_and(|p| p != "java/lang/Object"));
    let mut package_visible = true;
    let package = class.name.rsplit_once('/').map(|p| p.0);
    for owner in
        std::iter::once(class).chain(inherited.iter().copied().filter(|c| c.name != class.name))
    {
        let declared = std::ptr::eq(owner, class);
        if owner.flags & INTERFACE == 0 {
            package_visible &= owner.name.rsplit_once('/').map(|p| p.0) == package;
        }
        for method in &owner.methods {
            if method.flags & (0x0040 | 0x1000) != 0
                || if declared {
                    method.source_span.is_none()
                } else {
                    method.name.starts_with('<')
                        || (!package_visible && method.flags & (PUBLIC | PROTECTED) == 0)
                        || !hierarchy::method_in_scope(method, owner, class)
                }
            {
                continue;
            }
            let key = (method.name.as_str(), method.params.len());
            if !declared && !multiple_parents && !indices.contains_key(&key) {
                continue;
            }
            let index = indices.entry(key).or_insert_with(|| {
                groups.push(vec![]);
                groups.len() - 1
            });
            groups[*index].push(Member {
                owner,
                method,
                signature: OnceCell::new(),
            });
        }
    }
    let receiver = generics::instance_type(classes, class)?;
    let mut errors = vec![];
    for group in groups.iter().filter(|g| g.len() > 1) {
        let before = errors.len();
        let n = group
            .iter()
            .take_while(|m| m.owner.name == class.name)
            .count();
        for m in &group[..n] {
            let site = m.method.source_span.unwrap().name;
            if let Some(message) = declared_clash(classes, &receiver, m, &group[n..], raw) {
                errors.push((site, message));
            }
        }
        if errors.len() == before
            && let Some(sites) = &class.hierarchy_sites
            && multiple_parents
            && let Some(message) = inherited_clash(classes, &receiver, class, group, n, raw)
        {
            errors.push((sites.declaration, message));
        }
    }
    errors.sort_by_key(|(site, _)| *site);
    Ok(errors)
}
