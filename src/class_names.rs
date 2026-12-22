use crate::hash::HashMap;
use crate::{
    classpath::Classes,
    diagnostics::method_symbol,
    syntax::{self, Class},
};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

pub(crate) fn public_filename_error(
    path: &Path,
    class: &Class,
    raw: bool,
) -> Option<(usize, String)> {
    if class.enclosing.is_some() || class.flags & syntax::PUBLIC == 0 {
        return None;
    }
    let name = class.name.rsplit('/').next().unwrap();
    let name = name.strip_suffix(crate::classpath::SHADOWED_SOURCE).unwrap_or(name);
    if path.file_stem() == Some(name.as_ref()) && path.extension() == Some("java".as_ref()) {
        return None;
    }
    let kind = if class.flags & syntax::INTERFACE != 0 {
        "interface"
    } else if class.is_enum_declaration() {
        "enum"
    } else {
        "class"
    };
    let kind = crate::messages::kind(raw, kind);
    let message = crate::messages::diag!(raw, "compiler.err.class.public.should.be.in.file", kind, name);
    Some((class.hierarchy_sites.as_ref()?.declaration, message))
}

pub(crate) enum Collision {
    Filename(String),
    Duplicate(String),
    Binary(String, String),
    Defined(String),
}

fn simple(class: &Class) -> Option<&str> {
    if let Some(member) = &class.member_name {
        Some(member)
    } else if let Some(local) = &class.local {
        Some(&local.name)
    } else if class.enclosing.is_none() {
        class.name.rsplit('/').next()
    } else {
        None
    }
}

pub(crate) struct Duplicate {
    pub file: usize,
    pub offset: usize,
    pub span: RangeInclusive<usize>,
    pub issue: Collision,
}

pub(crate) fn duplicates(
    units: &[Class],
    origins: &[usize],
    paths: &[PathBuf],
    raw: bool,
) -> Vec<Duplicate> {
    let mut order: Vec<_> = units
        .iter()
        .zip(origins)
        .filter_map(|(class, &file)| Some((file, class.hierarchy_sites.as_ref()?, class)))
        .collect();
    order.sort_by_key(|(file, site, _)| (*file, site.declaration));
    let mut seen = HashMap::default();
    let mut duplicates: Vec<Duplicate> = Vec::new();
    for (file, site, class) in order {
        if duplicates
            .last()
            .is_some_and(|d| d.file == file && d.span.contains(&site.declaration))
        {
            continue;
        }
        let previous = match seen.entry(class.name.as_str()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(class);
                continue;
            }
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
        };
        let issue = if let Some((_, message)) = public_filename_error(&paths[file], class, raw) {
            Collision::Filename(message)
        } else if class.enclosing.is_none() {
            Collision::Duplicate(previous.name.clone())
        } else if class.enclosing == previous.enclosing && simple(previous) == simple(class) {
            Collision::Defined(previous.name.clone())
        } else {
            Collision::Binary(
                simple(previous).unwrap_or_default().into(),
                simple(class).unwrap_or_default().into(),
            )
        };
        duplicates.push(Duplicate {
            file,
            offset: site.declaration,
            span: site.start..=site.end,
            issue,
        });
    }
    duplicates
}

pub(crate) fn enclosing_conflict<'a>(
    class: &Class,
    classes: &'a Classes<'_>,
) -> Option<(&'a Class, bool)> {
    if let Some(syntax::LocalNameConflict::Shadowed(previous)) =
        class.local.as_ref().and_then(|l| l.name_conflict.as_ref())
    {
        return classes.find(previous).ok()?.map(|c| (c, true));
    }
    let name = simple(class)?;
    let mut parent = class.enclosing.as_deref()?;
    if !parent.contains(name) {
        return None;
    }
    let mut local = class.local.is_some();
    let mut conflict = None;
    loop {
        let enclosing = classes.find(parent).ok()??;
        local |= enclosing.local.is_some() || enclosing.anonymous.is_some();
        if conflict.is_none() && simple(enclosing) == Some(name) && !enclosing.implicitly_declared()
        {
            conflict = Some(enclosing);
        }
        let Some(next) = enclosing.enclosing.as_deref() else {
            break;
        };
        parent = next;
    }
    conflict.map(|c| (c, local))
}

pub(crate) fn message(
    issue: &Collision,
    classes: &Classes<'_>,
    raw: bool,
) -> crate::syntax::Result<String> {
    Ok(match issue {
        Collision::Filename(message) => message.clone(),
        Collision::Duplicate(binary) => {
            let name = classes.display_name(binary, true);
            crate::messages::diag!(raw, "compiler.err.duplicate.class", name)
        }
        Collision::Binary(first, second) => {
            crate::messages::diag!(raw, "compiler.err.same.binary.name", first, second)
        }
        Collision::Defined(name) => defined(classes.get(name)?, classes, raw)?,
    })
}

pub(crate) fn defined(
    class: &Class,
    classes: &Classes<'_>,
    raw: bool,
) -> crate::syntax::Result<String> {
    let name = if raw {
        let symbol = crate::diagnostics::names::raw_symbol(classes, &class.name);
        if symbol == *classes.display_name(&class.name, true) {
            crate::diagnostics::TypePrinter::new(classes).class_name(&class.name)
        } else {
            symbol
        }
    } else {
        simple(class).unwrap_or_default().into()
    };
    let kind_of = |class: &Class| {
        if class.definition.is_some() {
            "class"
        } else {
            class.diagnostic_kind()
        }
    };
    let kind = kind_of(class);
    let (owner_kind, owner) = if let Some(parent) = &class.enclosing {
        let parent = classes.get(parent)?;
        let parent_name = if parent.anonymous.is_some() {
            crate::diagnostics::anonymous_class_name(&parent.name, raw)
        } else {
            crate::diagnostics::TypePrinter::new(classes)
                .qualified(raw)
                .class_name(&parent.name)
        };
        if let Some(local) = &class.local {
            use syntax::LocalInitializer;
            let site = class.hierarchy_sites.as_ref().map(|s| s.declaration);
            let method = match local.initializer {
                Some(LocalInitializer::Lambda { is_static: false }) => {
                    parent.methods.iter().rfind(|m| m.name == "<init>")
                }
                None => parent.methods.iter().find(|m| {
                    m.source_span
                        .as_deref()
                        .zip(site)
                        .is_some_and(|(span, pos)| span.body <= pos && pos < span.end)
                }),
                _ => None,
            };
            if let Some(LocalInitializer::Field(offset)) = local.initializer
                && let Some(field) = parent.fields.iter().find(|f| f.offset == Some(offset))
            {
                ("variable", field.name.clone())
            } else if let Some(method) = method {
                let constructor = method.name == "<init>";
                (
                    if constructor { "constructor" } else { "method" },
                    method_symbol(
                        classes,
                        method,
                        if constructor {
                            &parent_name
                        } else {
                            &method.name
                        },
                    ),
                )
            } else {
                let is_static = matches!(
                    local.initializer,
                    Some(
                        LocalInitializer::Block { is_static: true }
                            | LocalInitializer::Lambda { is_static: true }
                    )
                );
                let init = if is_static { "static" } else { "instance" };
                use crate::messages::kind as k;
                return Ok(crate::messages::diag!(
                    raw,
                    "compiler.err.already.defined.in.clinit",
                    k(raw, kind),
                    name,
                    k(raw, &format!("{init}.init")),
                    k(raw, kind_of(parent)),
                    parent_name
                ));
            }
        } else {
            (kind_of(parent), parent_name)
        }
    } else {
        let package = class
            .name
            .rsplit_once('/')
            .map(|(p, _)| p.replace('/', "."))
            .unwrap_or_else(|| {
                crate::messages::diag!(raw, "compiler.misc.unnamed.package")
                .to_owned()
            });
        ("package", package)
    };
    use crate::messages::kind as k;
    Ok(crate::messages::diag!(
        raw,
        "compiler.err.already.defined",
        k(raw, kind),
        name,
        k(raw, owner_kind),
        owner
    ))
}
