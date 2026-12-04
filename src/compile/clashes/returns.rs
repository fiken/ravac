use super::overrides::{OverrideProblem, override_problem, record_warnings, symbol};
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

pub(super) fn trivial_result(a: &Member<'_>, b: &Member<'_>) -> bool {
    a.method.ret == b.method.ret
        && (matches!(a.method.ret, Type::Void)
            || a.method.binary_signature.is_none() && b.method.binary_signature.is_none())
}

pub(super) struct Inheritance<'a> {
    pub(super) classes: &'a Classes<'a>,
    pub(super) receiver: &'a Type,
    pub(super) roots: &'a [String],
    pub(super) site: Option<usize>,
    pub(super) class: Option<&'a Class>,
    pub(super) raw: bool,
}

impl Inheritance<'_> {
    pub(super) fn shares_branch(&self, a: &Class, b: &Class) -> bool {
        self.roots.iter().any(|p| {
            self.classes.is_subtype(p, &a.name).unwrap_or(false)
                && self.classes.is_subtype(p, &b.name).unwrap_or(false)
        })
    }
    fn shadowed(&self, member: &Member<'_>, group: &[Member<'_>], interfaces_only: bool) -> bool {
        group.iter().any(|m| {
            if m.owner.name == member.owner.name || m.method.flags & (STATIC | PRIVATE) != 0 {
                return false;
            }
            let interface = m.owner.flags & INTERFACE != 0;
            let prior_interface = member.owner.flags & INTERFACE != 0;
            if interfaces_only && !interface || interface && !prior_interface {
                return false;
            }
            if interface == prior_interface
                && !self
                    .classes
                    .is_subtype(&m.owner.name, &member.owner.name)
                    .unwrap_or(false)
            {
                return false;
            }
            m.signature(self.classes, self.receiver)
                .zip(member.signature(self.classes, self.receiver))
                .is_some_and(|(a, b)| a.subsignature(b))
        })
    }
    pub(super) fn concrete_conflict(&self, group: &[Member<'_>], n: usize) -> Option<String> {
        let parent = self.class?.parent.as_deref()?;
        if !self
            .classes
            .find(parent)
            .ok()??
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
        {
            return None;
        }
        let projected = |m: &Member<'_>| {
            generics::as_super(self.classes, self.receiver, &m.owner.name)
                .ok()
                .flatten()
        };
        let concrete = |m: &Member<'_>| {
            m.owner.flags & INTERFACE == 0 && m.method.flags & (STATIC | ABSTRACT) == 0
        };
        let overridden = |m: &Member<'_>| {
            group.iter().any(|other| {
                other.owner.name != m.owner.name
                    && other.method.flags & (STATIC | PRIVATE) == 0
                    && self.classes.is_subtype(&other.owner.name, &m.owner.name) == Ok(true)
                    && adapted_return(
                        self.classes,
                        &other.owner.declaration_type(),
                        other.owner,
                        other.method,
                        m.owner,
                        m.method,
                    )
            })
        };
        for a in group[n..]
            .iter()
            .rev()
            .filter(|m| concrete(m) && m.method.binary_signature.is_some())
        {
            let site = a.signature(self.classes, self.receiver)?;
            let declared = a.adapt(self.classes, &a.owner.declaration_type(), "M")?;
            if site.same(&declared) {
                continue;
            }
            for b in group[n..].iter().rev().filter(|m| concrete(m)) {
                if std::ptr::eq(a, b) || a.erased_matches(b) {
                    continue;
                }
                let other = b.signature(self.classes, self.receiver)?;
                if !(site.subsignature(other) || other.subsignature(site))
                    || overridden(a)
                    || overridden(b)
                {
                    continue;
                }
                let owners = [
                    projected(a)?,
                    projected(b)?,
                    generics::as_super(self.classes, self.receiver, parent).ok()??,
                ];
                let mut names = crate::diagnostics::TypePrinter::new(self.classes);
                let [left, right, owner] = owners.each_ref().map(|t| names.print(t));
                let (first, second) = (
                    symbol(self.classes, a.method),
                    symbol(self.classes, b.method),
                );
                return Some(if self.raw {
                    format!(
                        "compiler.err.concrete.inheritance.conflict: {first}, {left}, {second}, {right}, {owner}"
                    )
                } else {
                    format!(
                        "{owner} inherits {first} from {left} and {second} from {right} with the same signature"
                    )
                });
            }
        }
        None
    }
    pub(super) fn returns(&self, group: &[Member<'_>], n: usize) -> Option<String> {
        let classes = self.classes;
        let receiver = self.receiver;
        for (i, second) in group[n..].iter().enumerate() {
            for first in &group[n..n + i] {
                let pair = if first.owner.flags & INTERFACE == 0
                    && second.owner.flags & INTERFACE != 0
                {
                    Some((first, second))
                } else if second.owner.flags & INTERFACE == 0 && first.owner.flags & INTERFACE != 0
                {
                    Some((second, first))
                } else {
                    None
                };
                if let Some((m, p)) = pair
                    && m.method.flags & ABSTRACT == 0
                {
                    let mut warnings = vec![];
                    let problem = override_problem(classes, receiver, m, p, &mut warnings);
                    let class_receiver = self.class.is_some_and(|c| c.flags & INTERFACE == 0);
                    let inherited_warning = class_receiver && problem.is_none();
                    if (problem.is_some() || !warnings.is_empty())
                        && (inherited_warning
                            || !self.shares_branch(m.owner, p.owner)
                            || class_receiver && m.owner.name == "java/lang/Object")
                        && !self.shadowed(m, group, false)
                        && (inherited_warning || !self.shadowed(p, group, true))
                    {
                        if let Some(site) = self.site {
                            record_warnings(classes, receiver, m, p, site, site, warnings)
                        }
                        let Some(problem) = problem else { continue };
                        if matches!(problem, OverrideProblem::Return)
                            && let Some(class) = self.class
                            && class.flags & ABSTRACT == 0
                            && p.method.flags & ABSTRACT != 0
                        {
                            return Some(missing_method(
                                classes, class, p.owner, p.method, self.raw,
                            ));
                        }
                        return Some(problem.message(classes, receiver, m, p, self.raw));
                    }
                    continue;
                }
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
                let same_owner = a.owner.name == b.owner.name;
                if i == j
                    || same_owner && a.owner.hierarchy_sites.is_some()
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
                    || !same_owner && self.shares_branch(a.owner, b.owner)
                    || self.shadowed(a, group, false)
                    || self.shadowed(b, group, false)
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

/// Klassenavnet javac bruker i diagnostikk; anonyme klasser er egne fragmenter i råformat.
pub(in crate::compile) fn class_label(classes: &Classes<'_>, class: &Class, raw: bool) -> String {
    if raw && class.anonymous.is_some() {
        format!(
            "compiler.misc.anonymous.class: {}",
            class.name.replace('/', ".")
        )
    } else {
        classes.qualified_name(&class.name)
    }
}

/// `method` skrevet som medlem av `class` (javacs `memberType`): slettet, uten typeparametre,
/// gjennom en rå supertype.
fn member_symbol(
    classes: &Classes<'_>,
    class: &Class,
    declaring: &Class,
    method: &Method,
) -> Result<Option<String>> {
    let site = generics::instance_type(classes, class)?;
    let generic = declaring
        .signature
        .as_deref()
        .is_some_and(|s| s.starts_with('<'));
    if generic
        && matches!(
            generics::as_super(classes, &site, &declaring.name)?,
            Some(Type::Object(_))
        )
    {
        let params: Vec<_> = method.params.iter().map(|(_, t)| t.erased()).collect();
        return Ok(Some(format!(
            "{}({})",
            method.name,
            crate::diagnostics::print_types(classes, &params)
        )));
    }
    Ok(
        generics::member_signature(classes, declaring, &site, method)?.map(|(params, _)| {
            crate::diagnostics::instantiated_method_symbol(classes, method, &method.name, &params)
        }),
    )
}

pub(in crate::compile) fn missing_method(
    classes: &Classes<'_>,
    class: &Class,
    declaring: &Class,
    method: &Method,
    raw: bool,
) -> String {
    let owner = class_label(classes, class, raw);
    let other = class_label(classes, declaring, raw);
    let name = match member_symbol(classes, class, declaring, method) {
        Ok(Some(name)) => name,
        _ => symbol(classes, method),
    };
    if raw {
        format!("compiler.err.does.not.override.abstract: {owner}, {name}, {other}")
    } else {
        format!("{owner} must implement {other}.{name}")
    }
}
