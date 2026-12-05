use super::{Annotation, Definition, TypeTarget, UseSite};
use crate::classpath::Classes;
use crate::syntax::{Class, Method, Type};
use std::collections::HashMap;

#[derive(Clone, Copy)]
enum Symbol<'a> {
    Class(&'a Class),
    Method(&'a Class, &'a Method),
    Variable(&'a str),
}

impl Symbol<'_> {
    fn label(self, classes: &Classes<'_>) -> String {
        match self {
            Self::Class(c) => classes.qualified_name(&c.name),
            Self::Variable(name) => name.into(),
            Self::Method(c, m) => {
                let (prefix, params) = m
                    .binary_signature
                    .as_deref()
                    .and_then(crate::signature::warning_parameters)
                    .unwrap_or_else(|| {
                        (
                            String::new(),
                            m.params.iter().map(|(_, t)| t.clone()).collect(),
                        )
                    });
                let name = if m.name == "<init>" {
                    c.name.rsplit(['/', '$']).next().unwrap()
                } else {
                    &m.name
                };
                format!(
                    "{prefix}{name}({})",
                    crate::diagnostics::print_types(classes, &params)
                )
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct Site<'a> {
    kind: &'static str,
    type_use: bool,
    symbol: Option<Symbol<'a>>,
}

impl<'a> Site<'a> {
    pub(super) fn class(self) -> Option<&'a Class> {
        match self.symbol {
            Some(Symbol::Class(class)) if matches!(self.kind, "TYPE" | "ANNOTATION_TYPE") => {
                Some(class)
            }
            _ => None,
        }
    }

    pub(super) fn check(
        self,
        def: &Definition,
        name: &str,
        repeated: bool,
        raw: bool,
        classes: &Classes<'_>,
    ) -> Option<String> {
        if self.kind != "TYPE_USE"
            && let Some(target) = def
                .binary_target_checks
                .iter()
                .find(|t| super::target_since(t).is_none())
        {
            let name = classes.qualified_name(name);
            return Some(if raw {
                format!("compiler.err.annotation.unrecognized.attribute.name: {name}, {target}")
            } else {
                format!("annotation @{name} has an unknown attribute named '{target}'")
            });
        }
        let allows = def.targets.as_ref().map_or_else(
            || match self.kind {
                "TYPE_USE" | "RECEIVER" => false,
                "TYPE_PARAMETER" => classes.source_level >= 14,
                _ => true,
            },
            |targets| {
                targets.contains(self.kind)
                    || self.type_use && targets.contains("TYPE_USE")
                    || self.kind == "ANNOTATION_TYPE" && targets.contains("TYPE")
                    || self.kind == "RECORD_COMPONENT"
                        && ["FIELD", "METHOD", "PARAMETER"]
                            .iter()
                            .any(|t| targets.contains(*t))
            },
        );
        if allows {
            return None;
        }
        let name = classes.qualified_name(name);
        Some(if !raw {
            format!("@{name} does not apply to {}", self.kind)
        } else if repeated {
            if let Some(symbol) = self.symbol {
                format!(
                    "compiler.err.invalid.repeatable.annotation.not.applicable: {name}, {}",
                    symbol.label(classes)
                )
            } else {
                format!(
                    "compiler.err.invalid.repeatable.annotation.not.applicable.in.context: {name}"
                )
            }
        } else if matches!(self.kind, "TYPE_USE" | "TYPE_PARAMETER")
            || (self.kind == "RECEIVER"
                && def.targets.as_ref().is_none_or(|s| s.contains("PARAMETER")))
        {
            format!("compiler.err.annotation.type.not.applicable.to.type: {name}")
        } else {
            "compiler.err.annotation.type.not.applicable".into()
        })
    }
}

pub(super) fn placement<'a>(site: &UseSite, sites: &HashMap<usize, Site<'a>>) -> Option<Site<'a>> {
    sites.get(&site.offset).copied().or_else(|| {
        site.type_position.then_some(Site {
            kind: "TYPE_USE",
            type_use: true,
            symbol: None,
        })
    })
}

pub fn declaration_sites<'a>(
    units: &'a [Class],
    origins: &[usize],
    checks: &'a [crate::syntax::SourceChecks],
) -> Vec<HashMap<usize, Site<'a>>> {
    let mut files: Vec<HashMap<_, _>> = checks
        .iter()
        .map(|file| {
            file.variables
                .iter()
                .map(|v| {
                    (
                        v.offset,
                        Site {
                            kind: v.kind,
                            type_use: v.typed,
                            symbol: Some(Symbol::Variable(&v.name)),
                        },
                    )
                })
                .collect()
        })
        .collect();
    for (c, &file) in units.iter().zip(origins) {
        let mut insert = |items: &[Annotation], kind, type_use, symbol| {
            for a in items {
                let Some(offset) = a.offset else { continue };
                if a.from_component && kind != "RECORD_COMPONENT" {
                    continue;
                }
                let (kind, type_use) = match a.type_use.as_ref().map(|t| t.target) {
                    Some(TypeTarget::Parameter { .. }) => ("TYPE_PARAMETER", true),
                    Some(TypeTarget::Receiver) => ("RECEIVER", true),
                    Some(_) => continue,
                    None => (kind, type_use),
                };
                files[file].insert(
                    offset,
                    Site {
                        kind,
                        type_use,
                        symbol: Some(symbol),
                    },
                );
            }
        };
        let kind = if c.definition.is_some() {
            "ANNOTATION_TYPE"
        } else if c.name == "module-info" {
            "MODULE"
        } else if c.name.rsplit('/').next() == Some("package-info") {
            "PACKAGE"
        } else {
            "TYPE"
        };
        insert(
            &c.annotations,
            kind,
            !matches!(kind, "PACKAGE" | "MODULE"),
            Symbol::Class(c),
        );
        for field in &c.fields {
            insert(
                &field.annotations,
                "FIELD",
                true,
                Symbol::Variable(&field.name),
            );
        }
        for m in &c.methods {
            let ctor = m.name == "<init>";
            insert(
                &m.annotations,
                if ctor { "CONSTRUCTOR" } else { "METHOD" },
                ctor || m.ret != Type::Void,
                Symbol::Method(c, m),
            );
            for (annotations, (name, _)) in m.parameter_annotations.iter().zip(&m.params) {
                insert(annotations, "PARAMETER", true, Symbol::Variable(name));
            }
        }
        for component in c.components.iter().flatten() {
            insert(
                &component.annotations,
                "RECORD_COMPONENT",
                true,
                Symbol::Variable(&component.name),
            );
        }
    }
    files
}
