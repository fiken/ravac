use super::returns::{can_return, class_label, trivial_result};
use super::*;

pub(super) fn symbol(classes: &Classes<'_>, method: &Method) -> String {
    crate::diagnostics::method_symbol(classes, method, &method.name)
}

pub(super) enum OverrideProblem {
    Static,
    Forbidden(u16),
    Access(&'static str),
    Return,
    Throws(String),
    UncheckedReturn,
    Varargs,
    UncheckedThrows(String),
    DefaultObject,
}

fn access(flags: u16) -> (u8, &'static str) {
    if flags & PUBLIC != 0 {
        (3, "public")
    } else if flags & PROTECTED != 0 {
        (2, "protected")
    } else if flags & PRIVATE != 0 {
        (0, "private")
    } else {
        (1, "package")
    }
}

impl OverrideProblem {
    pub(super) fn message(
        &self,
        classes: &Classes<'_>,
        receiver: &Type,
        m: &Member<'_>,
        p: &Member<'_>,
        raw: bool,
    ) -> String {
        self.labeled_message(classes, receiver, m, p, raw, None)
    }

    /// `message` for an overrider in a class without a symbol of its own, such as javac's
    /// synthetic functional interface class.
    pub(super) fn labeled_message(
        &self,
        classes: &Classes<'_>,
        receiver: &Type,
        m: &Member<'_>,
        p: &Member<'_>,
        raw: bool,
        label: Option<&str>,
    ) -> String {
        // A warning's plain text names classes as javac's rich formatter does.
        let plain = !raw
            && matches!(
                self,
                Self::Varargs | Self::UncheckedReturn | Self::UncheckedThrows(_)
            );
        let simplify = plain && crate::diagnostics::names::simplified(classes, raw);
        let mut names = crate::diagnostics::names::SimpleNames::new(simplify);
        if plain {
            names.add_method(classes, m.owner, m.method);
            names.add_method(classes, p.owner, p.method);
            if let Some((a, b)) = m
                .signature(classes, receiver)
                .zip(p.signature(classes, receiver))
            {
                match self {
                    Self::UncheckedReturn => {
                        names.add(classes, &a.result);
                        names.add(classes, &b.result);
                    }
                    Self::UncheckedThrows(_) => {
                        if let Some((t, _)) = incompatible_throws(classes, &a.throws, &b.throws) {
                            names.add(classes, t);
                        }
                    }
                    _ => {}
                }
            }
        }
        let symbol = |member: &Member<'_>| {
            if plain {
                let (owner, method) = (member.owner, member.method);
                crate::diagnostics::simple_method_symbol(classes, owner, method, false, &names)
            } else {
                symbol(classes, member.method)
            }
        };
        let owner = match label {
            Some(label) => label.to_owned(),
            None if plain && m.owner.anonymous.is_some() => {
                crate::diagnostics::anonymous_class_name(&m.owner.name, false)
            }
            None if plain => names.display_symbol(classes, &m.owner.name),
            None => class_label(classes, m.owner, raw),
        };
        let interface = label.is_none() && m.owner.flags & INTERFACE != 0;
        let other = names.display_symbol(classes, &p.owner.name);
        let name = symbol(m);
        if matches!(self, Self::DefaultObject) {
            return if raw {
                format!(
                    "compiler.err.default.overrides.object.member: {}, kindname.interface, {owner}",
                    m.method.name
                )
            } else {
                format!("default method {owner}.{name} overrides a method in Object")
            };
        }
        if matches!(self, Self::Varargs) {
            let prior = symbol(p);
            let relation = if p.owner.flags & INTERFACE == 0 {
                "override"
            } else if !interface {
                "implement"
            } else {
                "clash.with"
            };
            let key = if m.method.flags & VARARGS != 0 {
                "missing"
            } else {
                "extra"
            };
            return if raw {
                format!(
                    "compiler.warn.override.varargs.{key}: (compiler.misc.varargs.{relation}: {name}, {owner}, {prior}, {other})"
                )
            } else {
                let relation = format!("compiler.misc.varargs.{relation}");
                let relation = msg!(&relation, name, owner, prior, other);
                let key = format!("compiler.warn.override.varargs.{key}");
                crate::lint::warn(false, None, &key, &[&relation])
            };
        }
        let unchecked = matches!(self, Self::UncheckedReturn);
        let key = if matches!(self, Self::Return) && m.method.flags & STATIC != 0 {
            "cant.hide"
        } else if interface && p.owner.flags & INTERFACE != 0 {
            if unchecked {
                "unchecked.clash.with"
            } else {
                "clashes.with"
            }
        } else if p.owner.flags & INTERFACE != 0 {
            if unchecked {
                "unchecked.implement"
            } else {
                "cant.implement"
            }
        } else {
            if unchecked {
                "unchecked.override"
            } else {
                "cant.override"
            }
        };
        let prior = symbol(p);
        let relation = format!("(compiler.misc.{key}: {name}, {owner}, {prior}, {other})");
        let plain_warning = |detail: &str, rest: &[&dyn std::fmt::Display]| {
            let relation = msg!(&format!("compiler.misc.{key}"), name, owner, prior, other);
            let mut arguments: Vec<&dyn std::fmt::Display> = vec![&relation];
            arguments.extend(rest);
            let key = format!("compiler.warn.override.unchecked.{detail}");
            crate::lint::warn(false, Some("unchecked"), &key, &arguments)
        };
        let detail = match self {
            Self::DefaultObject | Self::Varargs => unreachable!(),
            Self::Static if raw => return format!("compiler.err.override.static: {relation}"),
            Self::Static => "is static".into(),
            Self::Forbidden(flags) => {
                let modifiers = match flags & (FINAL | STATIC) {
                    FINAL => "final",
                    STATIC => "static",
                    _ => "static,final",
                };
                if raw {
                    return format!("compiler.err.override.meth: {relation}, {modifiers}");
                }
                format!("overrides a {modifiers} method")
            }
            Self::Access(level) => {
                if raw {
                    return format!("compiler.err.override.weaker.access: {relation}, {level}");
                }
                if key == "cant.implement" {
                    let names = crate::diagnostics::names::SimpleNames::new(true);
                    let owner = names.display(classes, &m.owner.name);
                    let other = names.display(classes, &p.owner.name);
                    let relation = msg!("compiler.misc.cant.implement", name, owner, prior, other);
                    return msg!("compiler.err.override.weaker.access", relation, level);
                }
                format!("has weaker access than {level}")
            }
            Self::Return | Self::UncheckedReturn => {
                let a = m.signature(classes, receiver).unwrap();
                let b = p.signature(classes, receiver).unwrap();
                let mut printer = crate::diagnostics::TypePrinter::new(classes);
                if plain {
                    printer = printer.names(&names);
                }
                let actual = a.restore_names(printer.print(&a.result));
                let names = if a.names.len() == b.names.len() { a } else { b };
                let expected = names.restore_names(printer.print(&b.result));
                if unchecked {
                    if raw {
                        return format!(
                            "compiler.warn.override.unchecked.ret: {relation}, {actual}, {expected}"
                        );
                    }
                    return plain_warning("ret", &[&actual, &expected]);
                }
                if raw {
                    return format!(
                        "compiler.err.override.incompatible.ret: {relation}, {actual}, {expected}"
                    );
                }
                format!("returns {actual}, incompatible with {expected}")
            }
            Self::UncheckedThrows(exception) => {
                if raw {
                    return format!(
                        "compiler.warn.override.unchecked.thrown: {relation}, {exception}"
                    );
                }
                let a = m.signature(classes, receiver).unwrap();
                let b = p.signature(classes, receiver).unwrap();
                let exception = match incompatible_throws(classes, &a.throws, &b.throws) {
                    Some((t, _)) => {
                        let printer = crate::diagnostics::TypePrinter::new(classes);
                        a.restore_names(printer.names(&names).print(t))
                    }
                    None => exception.clone(),
                };
                return plain_warning("thrown", &[&exception]);
            }
            Self::Throws(exception) => {
                if raw {
                    return format!(
                        "compiler.err.override.meth.doesnt.throw: {relation}, {exception}"
                    );
                }
                format!("declares incompatible checked exception {exception}")
            }
        };
        format!(
            "{owner}.{name} {detail} in override of {other}.{}",
            p.method.name
        )
    }
}

pub(super) fn override_problem(
    classes: &Classes<'_>,
    receiver: &Type,
    m: &Member<'_>,
    p: &Member<'_>,
    warnings: &mut Vec<OverrideProblem>,
) -> Option<OverrideProblem> {
    let (flags, prior) = (m.method.flags, p.method.flags);
    let default_object = m.owner.flags & INTERFACE != 0
        && flags & (ABSTRACT | STATIC | PRIVATE) == 0
        && p.owner.name == "java/lang/Object"
        && prior & PUBLIC != 0;
    let varargs = classes.overrides && (flags ^ prior) & VARARGS != 0;
    if !varargs
        && (flags ^ prior) & STATIC == 0
        && prior & FINAL == 0
        && access(flags).0 >= access(prior).0
        && !default_object
        && trivial_result(m, p)
        && m.method.exceptions.is_empty()
    {
        return None;
    }
    let a = m.signature(classes, receiver)?;
    let b = p.signature(classes, receiver)?;
    if !a.subsignature(b) {
        return None;
    }
    if flags & STATIC != 0 && prior & STATIC == 0 {
        return Some(OverrideProblem::Static);
    }
    if prior & FINAL != 0 || prior & STATIC != 0 && flags & STATIC == 0 {
        return Some(OverrideProblem::Forbidden(prior));
    }
    if access(flags).0 < access(prior).0 {
        return Some(OverrideProblem::Access(access(prior).1));
    }
    if !types::same_type(&a.result, &b.result) {
        let actual = types::capture_at(classes, a.result.clone(), CaptureSite::of(&a.result));
        if !a.result.reference() || !b.result.reference() {
            return Some(OverrideProblem::Return);
        }
        if !types::assignable(classes, &actual, &b.result).unwrap_or(false) {
            if !can_return(classes, a, b) {
                return Some(OverrideProblem::Return);
            }
            warnings.push(OverrideProblem::UncheckedReturn);
        }
    }
    if let Some((t, unchecked)) = incompatible_throws(classes, &a.throws, &b.throws) {
        let text = a.types_text(classes, std::slice::from_ref(t));
        if !unchecked {
            return Some(OverrideProblem::Throws(text));
        }
        warnings.push(OverrideProblem::UncheckedThrows(text));
    } else if varargs {
        warnings.push(OverrideProblem::Varargs);
    }
    default_object.then_some(OverrideProblem::DefaultObject)
}

pub(in crate::compile) fn incompatible_throws<'a>(
    classes: &Classes<'_>,
    thrown: &'a [Type],
    bounds: &[Type],
) -> Option<(&'a Type, bool)> {
    let mut unchecked = None;
    for t in thrown.iter().rev() {
        if bounds.iter().any(|allowed| {
            types::same_type(t, allowed) || types::assignable(classes, t, allowed).unwrap_or(false)
        }) {
            continue;
        }
        let Some(name) = t.class_name() else { continue };
        if classes
            .is_subtype(&name, "java/lang/RuntimeException")
            .unwrap_or(false)
            || classes
                .is_subtype(&name, "java/lang/Error")
                .unwrap_or(false)
        {
            continue;
        }
        if !bounds
            .iter()
            .any(|allowed| types::assignable(classes, t, &allowed.erased()).unwrap_or(false))
        {
            return Some((t, false));
        }
        unchecked.get_or_insert(t);
    }
    unchecked.map(|t| (t, true))
}

pub(super) fn record_warnings(
    classes: &Classes<'_>,
    receiver: &Type,
    m: &Member<'_>,
    p: &Member<'_>,
    offset: usize,
    scope: usize,
    warnings: Vec<OverrideProblem>,
) {
    for warning in warnings {
        classes.warnings.borrow_mut().push(crate::lint::Warning {
            offset,
            kind: crate::lint::WarningKind::Override {
                scope,
                varargs: matches!(warning, OverrideProblem::Varargs),
                diagnostic: warning.message(classes, receiver, m, p, true),
                description: warning.message(classes, receiver, m, p, false),
            },
        });
    }
}

/// `isDeprecatedOverrideIgnorable` in javac: the superclass already warned about an interface
/// method it implements. javac compares types by identity, so a generic interface never counts
/// as a direct one.
pub(super) fn deprecated_methods(
    classes: &Classes<'_>,
    class: &Class,
    receiver: &Type,
    group: &[Member<'_>],
    declared: usize,
) {
    let Some(site) = &class.hierarchy_sites else {
        return;
    };
    for prior in group[declared..].iter().filter(|p| p.method.deprecated) {
        let interface = prior.owner.flags & INTERFACE != 0;
        let direct = interface
            && class.interfaces.contains(&prior.owner.name)
            && !prior.owner.signature.as_deref().is_some_and(|s| s.starts_with('<'));
        let Some(base) = prior.signature(classes, receiver) else {
            continue;
        };
        let mut implementations = group.iter().filter(|m| {
            m.owner.name != prior.owner.name
                && (m.method.flags ^ prior.method.flags) & STATIC == 0
                && (m.owner.name == class.name || m.owner.flags & INTERFACE == 0)
                && m.signature(classes, receiver)
                    .is_some_and(|sig| sig.subsignature(base))
        });
        let Some(implementation) = implementations.next() else {
            continue;
        };
        let own = implementation.owner.name == class.name;
        if !direct
            && (!own
                || implementations.any(|m| {
                    interface && m.method.flags & ABSTRACT == 0
                        || classes
                            .is_subtype(&m.owner.name, &prior.owner.name)
                            .unwrap_or(false)
                }))
        {
            continue;
        }
        let Some(mut usage) =
            crate::lint::api::method_use(classes, class, prior.owner, prior.method)
        else {
            continue;
        };
        if !usage.removal && implementation.method.deprecated {
            continue;
        }
        usage.overriding = true;
        if let Some((_, declaration)) = &mut usage.missing {
            *declaration = Some(site.declaration);
        }
        let offset = if own {
            implementation.site()
        } else {
            site.declaration
        };
        if interface {
            let index = prior
                .owner
                .methods
                .iter()
                .position(|m| std::ptr::eq(m, prior.method))
                .unwrap();
            usage.order = Some((site.declaration, usize::MAX - index, 0));
        }
        classes.warnings.borrow_mut().push(crate::lint::Warning {
            offset,
            kind: crate::lint::WarningKind::Deprecated(usage),
        });
    }
}

pub(super) fn declared_problem<'a>(
    classes: &Classes<'_>,
    receiver: &Type,
    m: &Member<'_>,
    ancestors: &'a [Member<'a>],
) -> Option<(&'a Member<'a>, OverrideProblem)> {
    // javac's checkImplementations reaches abstract methods first, in closure order; its
    // checkFlags also marks default methods abstract. checkOverride then walks the superclass
    // chain from the nearest class.
    let mut ranks = HashMap::default();
    let is_abstract = |p: &&Member<'_>| {
        if p.owner.flags & INTERFACE != 0 {
            p.method.flags & (STATIC | PRIVATE) == 0
        } else {
            p.method.flags & (ABSTRACT | STATIC) == ABSTRACT && p.owner.flags & ABSTRACT != 0
        }
    };
    let mut abstracts: Vec<_> = ancestors.iter().filter(is_abstract).collect();
    abstracts.sort_by_cached_key(|p| {
        (
            std::cmp::Reverse(types::hierarchy_rank(classes, &p.owner.name, &mut ranks)),
            classes.qualified_name(&p.owner.name),
        )
    });
    let mut superclasses: Vec<_> = ancestors
        .iter()
        .filter(|p| p.owner.flags & INTERFACE == 0 && !is_abstract(p))
        .collect();
    superclasses.sort_by_cached_key(|p| {
        std::cmp::Reverse(types::hierarchy_rank(classes, &p.owner.name, &mut ranks))
    });
    abstracts
        .into_iter()
        .chain(
            ancestors
                .iter()
                .filter(|p| p.owner.flags & INTERFACE != 0 && !is_abstract(p)),
        )
        .chain(superclasses)
        .find_map(|p| {
            let mut warnings = vec![];
            let issue = override_problem(classes, receiver, m, p, &mut warnings);
            record_warnings(
                classes,
                receiver,
                m,
                p,
                m.site(),
                // javac's Check.checkImplementations checks abstract methods with the class's lint.
                if p.owner.flags & INTERFACE != 0 || p.owner.flags & p.method.flags & ABSTRACT != 0
                {
                    m.owner
                        .hierarchy_sites
                        .as_ref()
                        .map_or(m.site(), |s| s.declaration)
                } else {
                    m.site()
                },
                warnings,
            );
            issue.map(|problem| (p, problem))
        })
}
