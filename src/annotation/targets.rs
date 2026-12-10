use super::{Annotation, Definition, TypeTarget, UseSite};
use crate::classpath::Classes;
use crate::hash::HashMap;
use crate::syntax::{Class, Method, Type};

#[derive(Clone, Copy)]
enum Symbol<'a> {
    Class(&'a Class),
    Method(&'a Class, &'a Method),
    Variable(&'a str),
    Component(&'a str, bool, bool),
}

impl Symbol<'_> {
    fn label(self, classes: &Classes<'_>) -> String {
        match self {
            Self::Class(c) => classes.qualified_name(&c.name),
            Self::Variable(name) | Self::Component(name, ..) => name.into(),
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

impl super::ScopingAnnotations {
    pub(super) fn message(
        &self,
        site: &UseSite,
        sites: &HashMap<usize, Site<'_>>,
        host: Option<&Class>,
        classes: &Classes<'_>,
        raw: bool,
    ) -> crate::syntax::Result<Option<String>> {
        let host = match &site.scope {
            Some(name) => classes.find(name)?,
            None => host,
        };
        let scope = host.map(|c| crate::classfile::AnnotationScope::new(c, 0));
        let modern = classes.compiler_level >= 23;
        let mut annotations = Vec::new();
        for (index, annotation) in self.annotations.iter().enumerate() {
            let mut only_type = true;
            if self.modifiers || modern {
                let Some(def) = classes
                    .find(&annotation.name)?
                    .and_then(|c| c.definition.as_ref())
                else {
                    continue;
                };
                let Some(targets) = def.targets.as_ref().filter(|t| t.contains("TYPE_USE")) else {
                    continue;
                };
                if self.modifiers {
                    only_type =
                        annotation
                            .offset
                            .and_then(|p| sites.get(&p))
                            .is_none_or(|s| match s.symbol {
                                Some(Symbol::Component(_, accessor, parameter)) => {
                                    !(targets.contains("FIELD")
                                        || targets.contains("RECORD_COMPONENT"))
                                        || accessor && !targets.contains("METHOD")
                                        || parameter && !targets.contains("PARAMETER")
                                }
                                _ if s.kind == "RECEIVER" => !targets.contains("PARAMETER"),
                                _ => !targets.contains(s.kind),
                            });
                    if !only_type && !modern {
                        continue;
                    }
                    let same = |a: &Annotation| a.name == annotation.name;
                    if self.annotations[..index].iter().any(same) {
                        continue;
                    }
                    if self.annotations[index + 1..].iter().any(same) {
                        if let Some(container) = &def.container {
                            let repeated = self.annotations[index..]
                                .iter()
                                .filter(|a| same(a))
                                .map(|a| a.display(classes, scope))
                                .collect::<Vec<_>>()
                                .join(", ");
                            annotations.push((
                                format!("@{}({{{repeated}}})", classes.qualified_name(container)),
                                only_type,
                            ));
                        }
                        continue;
                    }
                }
            }
            annotations.push((annotation.display(classes, scope), only_type));
        }
        let names: Vec<_> = annotations
            .iter()
            .filter(|(_, only_type)| *only_type)
            .map(|(name, _)| name.as_str())
            .collect();
        if names.is_empty() {
            return Ok(None);
        }
        let single = names.len() == 1;
        let names = names.join(",");
        if modern {
            let suffix = if single { ".1" } else { "" };
            let marks = annotations
                .into_iter()
                .map(|(a, _)| a)
                .collect::<Vec<_>>()
                .join(" ");
            let (owner, annotated) = self.ty.suggestion(&marks, self.modifiers, raw, classes)?;
            let mut message = if raw {
                format!(
                    "compiler.err.type.annotation.inadmissible: (compiler.misc.type.annotation{suffix}: {names}), {owner}, {annotated}"
                )
            } else {
                let description = if single {
                    format!("type annotation {names} is")
                } else {
                    format!("type annotations {names} are")
                };
                format!(
                    "{description} not expected here\n  (to annotate a qualified type, write {owner}.{annotated})"
                )
            };
            if (classes.where_clauses || !raw)
                && let super::ScopingType::Resolved(ty) = &self.ty
                && let Some(host) = host
            {
                use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
                let method = host.methods.iter().find(|m| {
                    m.source_span
                        .as_deref()
                        .is_some_and(|span| (span.start..=span.end).contains(&site.offset))
                });
                let mut clauses = WhereClauses::default();
                clauses.visit(classes, ty, Declaration(host, method));
                let details = if raw {
                    clauses.render(classes)
                } else {
                    clauses.render_plain(classes)
                };
                message.push_str(&details);
            }
            return Ok(Some(message));
        }
        Ok(Some(if raw {
            let suffix = if single { ".1" } else { "" };
            format!("compiler.err.cant.type.annotate.scoping{suffix}: {names}")
        } else {
            let plural = if single { "" } else { "s" };
            format!(
                "scoping construct cannot be annotated with type-use annotation{plural}: {names}"
            )
        }))
    }
}

impl super::ScopingType {
    fn suggestion(
        &self,
        marks: &str,
        on_outer: bool,
        raw: bool,
        classes: &Classes<'_>,
    ) -> crate::syntax::Result<(String, String)> {
        Ok(match self {
            super::ScopingType::Resolved(ty) => {
                let name = ty.declared_name().unwrap();
                let class = classes.get(name)?;
                let owner = if let Some(outer) = &class.enclosing {
                    annotated_scoping_type(
                        &Type::Object(outer.clone().into()),
                        classes.get(outer)?,
                        "",
                        false,
                        raw,
                        classes,
                    )?
                } else {
                    name.rsplit_once('/')
                        .map_or_else(String::new, |(package, _)| package.replace('/', "."))
                };
                (
                    owner,
                    annotated_scoping_type(ty, class, marks, on_outer, raw, classes)?,
                )
            }
            super::ScopingType::Unresolved(name) => {
                let (owner, leaf) = name.rsplit_once('/').unwrap_or(("", name));
                let owner = if raw {
                    owner.replace('/', ".")
                } else {
                    owner.rsplit('/').next().unwrap().to_owned()
                };
                (owner, leaf.to_owned())
            }
        })
    }
}

fn simple_type_name(class: &Class) -> &str {
    class
        .member_name
        .as_deref()
        .unwrap_or_else(|| class.name.rsplit('/').next().unwrap())
}

fn annotated_scoping_type(
    ty: &Type,
    class: &Class,
    annotations: &str,
    on_outer: bool,
    raw: bool,
    classes: &Classes<'_>,
) -> crate::syntax::Result<String> {
    let mut name = String::new();
    if let Some(outer) = class.outer_instance() {
        let owner = classes.get(outer)?;
        let outer_ty;
        let enclosing = if let Type::Member(enclosing, _) = ty {
            enclosing.as_ref()
        } else {
            outer_ty = Type::Object(outer.into());
            &outer_ty
        };
        name = annotated_scoping_type(
            enclosing,
            owner,
            if on_outer { annotations } else { "" },
            on_outer,
            raw,
            classes,
        )?;
        name.push('.');
    }
    if !annotations.is_empty() && (!on_outer || name.is_empty()) {
        name.push_str(annotations);
        name.push(' ');
    }
    if raw && class.outer_instance().is_none() {
        name.push_str(&classes.qualified_name(&class.name));
    } else {
        name.push_str(simple_type_name(class));
    }
    let args = ty.direct_arguments();
    if !args.is_empty() {
        name.push('<');
        name.push_str(
            &crate::diagnostics::TypePrinter::new(classes)
                .qualified(raw)
                .print_types(args),
        );
        name.push('>');
    }
    Ok(name)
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
        let mut propagated = HashMap::default();
        let mut insert = |items: &[Annotation], kind, type_use, symbol| {
            for a in items {
                let Some(offset) = a.offset else { continue };
                if a.from_component && kind != "RECORD_COMPONENT" {
                    if !checks[file].scoping_annotations.is_empty()
                        && matches!(kind, "METHOD" | "PARAMETER")
                    {
                        let (accessor, parameter) =
                            propagated.entry(offset).or_insert((false, false));
                        *accessor |= kind == "METHOD";
                        *parameter |= kind == "PARAMETER";
                    }
                    continue;
                }
                let (kind, type_use) = match a.type_use.as_ref().map(|t| t.target) {
                    Some(TypeTarget::Parameter { .. }) => ("TYPE_PARAMETER", true),
                    Some(TypeTarget::Receiver) => ("RECEIVER", true),
                    Some(_) => continue,
                    None => (kind, type_use),
                };
                let symbol = if let Symbol::Variable(name) = symbol
                    && kind == "RECORD_COMPONENT"
                {
                    let (accessor, parameter) =
                        propagated.get(&offset).copied().unwrap_or_default();
                    Symbol::Component(name, accessor, parameter)
                } else {
                    symbol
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
