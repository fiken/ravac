use super::*;
use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
use crate::lint::{Category, SourceWarnings, Warning, WarningKind};
use std::collections::BTreeMap;

pub(crate) fn check(
    class: &Class,
    classes: &Classes<'_>,
    warnings: &mut SourceWarnings,
    raw: bool,
) {
    let Some(site) = &class.hierarchy_sites else {
        return;
    };
    if warnings.is_suppressed(Category::Overloads, site.declaration) {
        return;
    }
    let Ok(receiver) = types::instance_type(classes, class) else {
        return;
    };
    let parents: Vec<_> = class
        .parent
        .iter()
        .chain(&class.interfaces)
        .filter(|p| *p != "java/lang/Object")
        .filter_map(|p| classes.find(p).ok().flatten())
        .collect();
    for members in method_groups(class, classes)
        .values()
        .filter(|g| g.len() > 1)
    {
        let overrides = |a: &Member<'_>, b: &Member<'_>| {
            a.owner.name != b.owner.name
                && (a.method.flags | b.method.flags) & PRIVATE == 0
                && a.method.params.len() == b.method.params.len()
                && (classes.is_subtype(&a.owner.name, &b.owner.name) == Ok(true)
                    || a.owner.flags & INTERFACE == 0 && b.owner.flags & INTERFACE != 0)
                && a.signature(classes, &receiver)
                    .zip(b.signature(classes, &receiver))
                    .is_some_and(|(a, b)| a.subsignature(b))
        };
        let mut visible: Vec<_> = members
            .iter()
            .filter(|m| {
                !members.iter().any(|other| overrides(other, m))
                    && !(m.owner.name == class.name
                        && m.method
                            .source_span
                            .as_deref()
                            .is_some_and(|s| warnings.is_suppressed(Category::Overloads, s.name)))
            })
            .collect();
        visible.reverse();
        let ancestors = |m: &Member<'_>| -> Vec<&Member<'_>> {
            members
                .iter()
                .filter(|other| {
                    if m.owner.name != class.name {
                        return std::ptr::eq(m, *other);
                    }
                    overrides(m, other)
                        && !members
                            .iter()
                            .any(|mid| overrides(m, mid) && overrides(mid, other))
                })
                .collect()
        };
        while let Some(a) = visible.pop() {
            let matched = visible.iter().rposition(|b| {
                ambiguous(classes, &receiver, a, b)
                    && !ambiguous_in_parent(classes, &parents, &ancestors(a), &ancestors(b))
            });
            if let Some(i) = matched {
                let b = visible.remove(i);
                // javac's rich formatter collects the classes of both methods.
                let simplify = crate::diagnostics::names::simplified(classes, raw);
                let mut names = crate::diagnostics::names::SimpleNames::new(simplify);
                for m in [a, b].iter().filter(|_| !raw) {
                    let signature = m.signature(classes, &receiver).unwrap();
                    names.add_symbol(classes, &m.owner.name);
                    for ty in signature.params.iter().chain([&signature.result]) {
                        names.add(classes, ty);
                    }
                }
                let mut clauses = WhereClauses::default();
                clauses.simple_names = simplify;
                if !raw {
                    for m in [a, b] {
                        let signature = m.signature(classes, &receiver).unwrap();
                        let method = Declaration(m.owner, Some(m.method));
                        let scope = signature.scope(method, Some(class));
                        clauses.formals(classes, method);
                        for ty in signature.params.iter().chain([&signature.result]) {
                            clauses.visit_in(classes, &signature.named(ty), &scope);
                        }
                    }
                }
                let methods = [a, b].map(|m| {
                    let signature = m.signature(classes, &receiver).unwrap();
                    if raw {
                        (
                            signature.display(m, classes),
                            class_label(classes, m.owner, true),
                        )
                    } else {
                        let method = Declaration(m.owner, Some(m.method));
                        let scope = signature.scope(method, Some(class));
                        let params: Vec<_> = signature
                            .params
                            .iter()
                            .map(|p| clauses.plain_type_in(classes, &signature.named(p), &scope))
                            .collect();
                        let mut printer =
                            crate::diagnostics::TypePrinter::new(classes).names(&names);
                        let params = params
                            .iter()
                            .map(|p| printer.print(p))
                            .collect::<Vec<_>>()
                            .join(",");
                        let owner = if m.owner.anonymous.is_some() {
                            format!("<anonymous {}>", m.owner.name.replace('/', "."))
                        } else {
                            names.display_symbol(classes, &m.owner.name)
                        };
                        (
                            signature.display_params(m, classes, signature.restore_names(params)),
                            owner,
                        )
                    }
                });
                let offset = [a, b]
                    .iter()
                    .find_map(|m| {
                        (m.owner.name == class.name)
                            .then_some(m.method.source_span.as_deref()?.name)
                    })
                    .unwrap_or(site.declaration);
                warnings.events.push(Warning {
                    offset,
                    kind: WarningKind::Overload {
                        class: site.declaration,
                        methods,
                        clauses: clauses.render_plain(classes),
                    },
                });
            }
        }
    }
}

fn method_groups<'a>(
    class: &'a Class,
    classes: &'a Classes<'_>,
) -> BTreeMap<&'a str, Vec<Member<'a>>> {
    let mut groups: BTreeMap<&str, Vec<Member<'_>>> = BTreeMap::new();
    let package = class.name.rsplit_once('/').map(|p| p.0);
    let mut pending = vec![(class, true)];
    let mut seen = HashSet::default();
    while let Some((owner, package_visible)) = pending.pop() {
        if owner.name == "java/lang/Object" || !seen.insert(&owner.name) {
            continue;
        }
        for method in owner.methods.iter().rev() {
            if !method.name.starts_with('<')
                && method.flags & (SYNTHETIC | 0x0040) == 0
                && hierarchy::visible_method(method, owner, class, || package_visible)
            {
                groups
                    .entry(&method.name)
                    .or_default()
                    .push(Member::new(owner, method));
            }
        }
        for parent in owner.interfaces.iter().chain(&owner.parent) {
            if let Ok(Some(parent)) = classes.find(parent) {
                pending.push((
                    parent,
                    package_visible && parent.name.rsplit_once('/').map(|p| p.0) == package,
                ));
            }
        }
    }
    groups
}

fn ambiguous_in_parent(
    classes: &Classes<'_>,
    parents: &[&Class],
    left: &[&Member<'_>],
    right: &[&Member<'_>],
) -> bool {
    for p in parents {
        let receiver = p.declaration_type();
        for a in left
            .iter()
            .filter(|a| classes.is_subtype(&p.name, &a.owner.name) == Ok(true))
        {
            let a = Member::new(a.owner, a.method);
            for b in right
                .iter()
                .filter(|b| classes.is_subtype(&p.name, &b.owner.name) == Ok(true))
            {
                if std::ptr::eq(a.method, b.method) {
                    continue;
                }
                let b = Member::new(b.owner, b.method);
                if ambiguous(classes, &receiver, &a, &b) {
                    return true;
                }
            }
        }
    }
    false
}

fn ambiguous(classes: &Classes<'_>, receiver: &Type, a: &Member<'_>, b: &Member<'_>) -> bool {
    fn param<'a>(m: &Method, s: &'a Signature, i: usize) -> Option<&'a Type> {
        if m.flags & VARARGS != 0 && i + 1 >= s.params.len() {
            let Type::Array(item, _) = s.params.last()? else {
                return None;
            };
            Some(item)
        } else {
            s.params.get(i)
        }
    }
    let Some((sa, sb)) = a
        .signature(classes, receiver)
        .zip(b.signature(classes, receiver))
    else {
        return false;
    };
    let distinct;
    let sb = if !sa.bounds.is_empty() && !sb.bounds.is_empty() && !sa.same_bounds(sb) {
        let Some(signature) = b.adapt(classes, receiver, "N") else {
            return false;
        };
        distinct = signature;
        &distinct
    } else {
        sb
    };
    let mut found = false;
    for i in 0..sa.params.len().max(sb.params.len()) {
        let Some((x, y)) = param(a.method, sa, i).zip(param(b.method, sb, i)) else {
            return false;
        };
        if types::same_type(x, y)
            || types::assignable(classes, x, y) == Ok(true)
            || types::assignable(classes, y, x) == Ok(true)
        {
            continue;
        }
        let arity = |t: &Type| {
            let c = classes.find(t.declared_name()?).ok()??;
            if c.flags & (INTERFACE | ANNOTATION) != INTERFACE
                || matches!(c.sealing, Sealing::Sealed(_))
            {
                return None;
            }
            match references::joint_abstract_methods(classes, &[c]).ok()? {
                references::AbstractMethods::One(_, m) if !m.params.is_empty() => {
                    Some(m.params.len())
                }
                _ => None,
            }
        };
        if !arity(x).zip(arity(y)).is_some_and(|(x, y)| x == y) {
            return false;
        }
        found = true;
    }
    found
}
