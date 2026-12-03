use super::*;

fn return_subtype(classes: &Classes<'_>, from: &Type, to: &Type) -> bool {
    if same_type(from, to) {
        return true;
    }
    if !from.reference() || !to.reference() {
        return false;
    }
    let captured = generics::capture_at(classes, from.clone(), std::ptr::from_ref(from) as usize);
    assignable(classes, &captured, to).unwrap_or(false)
        || conversions::unchecked_conversion(classes, &captured, to).unwrap_or(false)
}

pub(super) fn can_return(
    classes: &Classes<'_>,
    implementation: &Signature,
    target: &Signature,
) -> bool {
    return_subtype(classes, &implementation.result, &target.result)
        || (!implementation.same(target)
            && return_subtype(classes, &implementation.result, &target.result.erased()))
}

fn symbol(classes: &Classes<'_>, method: &Method) -> String {
    let (prefix, params) = method
        .binary_signature
        .as_deref()
        .and_then(crate::signature::warning_parameters)
        .unwrap_or_else(|| {
            (
                String::new(),
                method.params.iter().map(|(_, t)| t.clone()).collect(),
            )
        });
    let mut params = print_types(classes, &params);
    if method.flags & VARARGS != 0 && params.ends_with("[]") {
        params.truncate(params.len() - 2);
        params.push_str("...");
    }
    format!("{prefix}{}({params})", method.name)
}

pub(super) fn override_error(
    classes: &Classes<'_>,
    receiver: &Type,
    implementation: &Member<'_>,
    target: &Member<'_>,
    raw: bool,
) -> String {
    let a = implementation.signature(classes, receiver).unwrap();
    let b = target.signature(classes, receiver).unwrap();
    let actual = a.types_text(classes, std::slice::from_ref(&a.result));
    let target_names = if a.names.len() == b.names.len() { a } else { b };
    let expected = target_names.types_text(classes, std::slice::from_ref(&b.result));
    let owner = classes.qualified_name(&implementation.owner.name);
    let other = classes.qualified_name(&target.owner.name);
    let name = symbol(classes, implementation.method);
    if !raw {
        return format!("{owner}.{name} returns {actual}, incompatible with {expected} in {other}");
    }
    let key = if implementation.method.flags & STATIC != 0 {
        "cant.hide"
    } else if implementation.owner.flags & INTERFACE != 0 && target.owner.flags & INTERFACE != 0 {
        "clashes.with"
    } else if target.owner.flags & INTERFACE != 0 {
        "cant.implement"
    } else {
        "cant.override"
    };
    format!(
        "compiler.err.override.incompatible.ret: (compiler.misc.{key}: {name}, {owner}, {}, {other}), {actual}, {expected}",
        symbol(classes, target.method)
    )
}

pub(super) fn declared_return<'a>(
    classes: &Classes<'_>,
    receiver: &Type,
    m: &Member<'_>,
    ancestors: &'a [Member<'a>],
) -> Option<&'a Member<'a>> {
    ancestors
        .iter()
        .filter(|p| p.owner.flags & INTERFACE != 0)
        .chain(ancestors.iter().filter(|p| p.owner.flags & INTERFACE == 0))
        .find(|p| {
            if (m.method.flags ^ p.method.flags) & STATIC != 0 || trivial_result(m, p) {
                return false;
            }
            let (Some(sig), Some(prior)) = (
                m.signature(classes, receiver),
                p.signature(classes, receiver),
            ) else {
                return false;
            };
            sig.subsignature(prior) && !can_return(classes, sig, prior)
        })
}

fn trivial_result(a: &Member<'_>, b: &Member<'_>) -> bool {
    a.method.ret == b.method.ret
        && (matches!(a.method.ret, Type::Void)
            || a.method.binary_signature.is_none() && b.method.binary_signature.is_none())
}

pub(super) struct Inheritance<'a> {
    pub(super) classes: &'a Classes<'a>,
    pub(super) receiver: &'a Type,
    pub(super) roots: &'a [String],
    pub(super) class: Option<&'a Class>,
    pub(super) raw: bool,
}

impl Inheritance<'_> {
    fn shares_branch(&self, a: &Class, b: &Class) -> bool {
        self.roots.iter().any(|p| {
            self.classes.is_subtype(p, &a.name).unwrap_or(false)
                && self.classes.is_subtype(p, &b.name).unwrap_or(false)
        })
    }
    fn shadowed(&self, member: &Member<'_>, group: &[Member<'_>]) -> bool {
        group.iter().any(|m| {
            if m.owner.name == member.owner.name || m.method.flags & (STATIC | PRIVATE) != 0 {
                return false;
            }
            if !(m.owner.flags & INTERFACE == 0 && member.owner.flags & INTERFACE != 0
                || self
                    .classes
                    .is_subtype(&m.owner.name, &member.owner.name)
                    .unwrap_or(false))
            {
                return false;
            }
            match (
                m.signature(self.classes, self.receiver),
                member.signature(self.classes, self.receiver),
            ) {
                (Some(a), Some(b)) => a.subsignature(b),
                _ => false,
            }
        })
    }
    pub(super) fn returns(&self, group: &[Member<'_>], n: usize) -> Option<String> {
        let classes = self.classes;
        let receiver = self.receiver;
        for (i, second) in group[n..].iter().enumerate() {
            for first in &group[n..n + i] {
                if (first.method.flags | second.method.flags) & STATIC != 0
                    || trivial_result(first, second)
                {
                    continue;
                }
                let (Some(a), Some(b)) = (
                    first.signature(classes, receiver),
                    second.signature(classes, receiver),
                ) else {
                    continue;
                };
                if !(a.subsignature(b) || b.subsignature(a)) {
                    continue;
                }
                let same_owner = first.owner.name == second.owner.name;
                if same_owner {
                    if first.erased_matches(second)
                        || !first
                            .owner
                            .signature
                            .as_deref()
                            .is_some_and(|s| s.starts_with('<'))
                    {
                        continue;
                    }
                } else if self.shares_branch(first.owner, second.owner) {
                    continue;
                }
                let impl_pair = [(first, second, a, b), (second, first, b, a)]
                    .into_iter()
                    .find(|(m, t, _, _)| {
                        m.owner.flags & INTERFACE == 0
                            && m.method.flags & ABSTRACT == 0
                            && t.owner.flags & INTERFACE != 0
                    });
                if let Some((m, target, own, required)) = impl_pair {
                    if self.shadowed(m, group) || can_return(classes, own, required) {
                        continue;
                    }
                    if let Some(class) = self.class
                        && class.flags & ABSTRACT == 0
                        && target.method.flags & ABSTRACT != 0
                    {
                        return Some(missing_method(
                            classes,
                            class,
                            target.owner,
                            target.method,
                            self.raw,
                        ));
                    }
                    return Some(override_error(classes, receiver, m, target, self.raw));
                }
                if return_subtype(classes, &a.result, &b.result)
                    || return_subtype(classes, &b.result, &a.result)
                {
                    continue;
                }
                if group
                    .iter()
                    .filter(|m| {
                        !std::ptr::eq(*m, first)
                            && !std::ptr::eq(*m, second)
                            && m.method.flags & (STATIC | PRIVATE) == 0
                    })
                    .any(|m| {
                        m.signature(classes, receiver).is_some_and(|s| {
                            s.subsignature(a)
                                && s.subsignature(b)
                                && can_return(classes, s, a)
                                && can_return(classes, s, b)
                        })
                    })
                {
                    continue;
                }
                let projected = |m: &Member<'_>| {
                    generics::as_super(classes, receiver, &m.owner.name)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| Type::Object(m.owner.name.clone()))
                };
                let owners = [projected(second), projected(first)];
                let mut printer = crate::diagnostics::TypePrinter::new(classes);
                let left = printer.print(&owners[0]);
                let right = printer.print(&owners[1]);
                let params = a.params_text(classes);
                let name = &first.method.name;
                if !self.raw {
                    return Some(format!(
                        "{left} and {right} give {name}({params}) incompatible return types"
                    ));
                }
                if same_owner {
                    return Some(format!(
                        "compiler.err.incompatible.diff.ret.same.type: {left}, {name}, {params}"
                    ));
                }
                return Some(format!(
                    "compiler.err.types.incompatible: {left}, {right}, (compiler.misc.incompatible.diff.ret: {name}, {params})"
                ));
            }
        }
        None
    }
    pub(super) fn defaults(&self, group: &[Member<'_>]) -> Option<String> {
        let classes = self.classes;
        let receiver = self.receiver;
        for (i, a) in group.iter().enumerate() {
            if a.owner.flags & INTERFACE == 0 || a.method.flags & (STATIC | PRIVATE | ABSTRACT) != 0
            {
                continue;
            }
            for (j, b) in group.iter().enumerate() {
                if a.owner.name == b.owner.name
                    || b.owner.flags & INTERFACE == 0
                    || b.method.flags & (PRIVATE | STATIC) != 0
                    || b.method.flags & ABSTRACT == 0 && j < i
                {
                    continue;
                }
                let (Some(l), Some(r)) = (
                    a.signature(classes, receiver),
                    b.signature(classes, receiver),
                ) else {
                    continue;
                };
                if !(l.subsignature(r) || r.subsignature(l))
                    || self.shares_branch(a.owner, b.owner)
                    || self.shadowed(a, group)
                    || self.shadowed(b, group)
                {
                    continue;
                }
                let name = &a.method.name;
                let owners = [
                    classes.qualified_name(&a.owner.name),
                    classes.qualified_name(&b.owner.name),
                ];
                let [left, right] = owners;
                let site = print_types(classes, std::slice::from_ref(receiver));
                if !self.raw {
                    return Some(format!(
                        "{site} inherits conflicting implementations of {name} from {left} and {right}"
                    ));
                }
                let kind = if self.class.is_some_and(|c| c.flags & INTERFACE != 0) {
                    "interface"
                } else if self.class.is_some_and(Class::is_enum_declaration) {
                    "enum"
                } else if self.class.is_some_and(|c| c.components.is_some()) {
                    "record"
                } else {
                    "class"
                };
                let reason = if b.method.flags & ABSTRACT == 0 {
                    "unrelated.defaults"
                } else {
                    "abstract.default"
                };
                return Some(format!(
                    "compiler.err.types.incompatible: {left}, {right}, (compiler.misc.incompatible.{reason}: kindname.{kind}, {site}, {name}, {}, {left}, {right})",
                    l.params_text(classes)
                ));
            }
        }
        None
    }
}

pub(in crate::compile) fn missing_method(
    classes: &Classes<'_>,
    class: &Class,
    declaring: &Class,
    method: &Method,
    raw: bool,
) -> String {
    let owner = classes.qualified_name(&class.name);
    let other = classes.qualified_name(&declaring.name);
    let name = symbol(classes, method);
    if raw {
        format!("compiler.err.does.not.override.abstract: {owner}, {name}, {other}")
    } else {
        format!("{owner} must implement {other}.{name}")
    }
}
