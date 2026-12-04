pub(crate) mod serial;

use crate::annotation::{Annotation, Value};
use crate::classpath::Classes;
use crate::diagnostics::TypePrinter;
use crate::syntax::Type;
use crate::syntax::unicode::Translated;
use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct Lint {
    pub warning_limit: crate::diagnostics::DiagnosticLimit,
    pub error_limit: crate::diagnostics::DiagnosticLimit,
    pub unchecked: bool,
    pub quiet: bool,
    pub overrides: bool,
    pub cast: bool,
    pub warn_forward_reference: bool,
    pub serial: bool,
    pub rawtypes: bool,
    pub strictfp: Option<bool>,
    pub dep_ann: Option<bool>,
    pub options: Option<bool>,
    pub werror: bool,
    pub warning_count: usize,
    pub error_count: usize,
}

pub(crate) struct Warning {
    pub offset: usize,
    pub kind: WarningKind,
}

impl Warning {
    fn order(&self) -> (usize, usize) {
        match &self.kind {
            WarningKind::MissingDeprecatedAnnotation(end) => (*end, self.offset),
            WarningKind::Serial(w) => (w.class_end, w.member),
            WarningKind::RedundantCast(_, end) => (*end, usize::MAX - self.offset),
            WarningKind::EqualsWithoutHash { end, .. } => (*end, self.offset),
            WarningKind::Override {
                scope,
                varargs: true,
                ..
            } => (*scope, self.offset),
            _ => (self.offset, self.offset),
        }
    }
}

pub(crate) enum WarningKind {
    InitializerReference(crate::diagnostics::InitializerReference, String),
    Serial(serial::Diagnostic),
    UnreachableCatch(Vec<Type>),
    InexactVarargs(Type),
    EqualsWithoutHash {
        owner: String,
        anonymous: bool,
        end: usize,
    },
    Override {
        scope: usize,
        varargs: bool,
        diagnostic: String,
        description: String,
    },
    RestrictedType(String),
    Strictfp,
    MissingDeprecatedAnnotation(usize),
    RawType(String),
    Cast(Type, Type),
    RedundantCast(Type, usize),
    Assignment(Type, Type),
    Varargs(Type),
    Array(Type),
    RawCall {
        name: String,
        owner: String,
        formals: String,
        params: Vec<Type>,
    },
}

#[derive(Default)]
pub(crate) struct SourceWarnings {
    pub serial: bool,
    pub serial_fields: Vec<serial::FieldSite>,
    pub rawtypes: bool,
    pub events: Vec<Warning>,
    suppressed: Vec<(Range<usize>, Category)>,
    pending: Vec<(Range<usize>, Value)>,
}

impl SourceWarnings {
    pub fn new(rawtypes: bool, serial: bool) -> Self {
        Self {
            serial,
            rawtypes,
            ..Self::default()
        }
    }

    pub fn scope(&mut self, annotations: &[Annotation], span: Range<usize>) {
        for a in annotations
            .iter()
            .filter(|a| a.name == "java/lang/SuppressWarnings")
        {
            for (_, value) in a.values.iter().filter(|(k, _)| k == "value") {
                self.suppress(value, &span);
            }
        }
    }

    pub fn resolve_suppressions(
        &mut self,
        units: &[crate::syntax::Class],
        origins: &[usize],
        file: usize,
        classes: &Classes<'_>,
    ) {
        for (span, value) in std::mem::take(&mut self.pending) {
            let scope = units
                .iter()
                .zip(origins)
                .filter(|(_, f)| **f == file)
                .filter_map(|(class, _)| Some((class, class.hierarchy_sites.as_ref()?)))
                .filter(|(_, site)| (site.declaration..=site.end).contains(&span.start))
                .max_by_key(|(_, site)| site.declaration);
            if let Some((class, _)) = scope
                && let Some(key) = crate::classfile::AnnotationScope::new(class, 0)
                    .string_constant(&value, classes)
            {
                self.suppress(&Value::String(key), &span);
            }
        }
    }

    fn suppress(&mut self, value: &Value, span: &Range<usize>) {
        match value {
            Value::String(key) => {
                let category = match key.as_str() {
                    "unchecked" => Category::Unchecked,
                    "overrides" => Category::Overrides,
                    "cast" => Category::Cast,
                    "strictfp" => Category::Strictfp,
                    "rawtypes" => Category::Rawtypes,
                    "serial" => Category::Serial,
                    "dep-ann" => Category::DepAnn,
                    _ => return,
                };
                self.suppressed.push((span.clone(), category));
            }
            Value::Member(..) | Value::Expression(_) => {
                self.pending.push((span.clone(), value.clone()))
            }
            Value::Array(values) => {
                for value in values {
                    self.suppress(value, span);
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
    InitializerReference,
    DepAnn,
    Cast,
    Overrides,
    Serial,
    UnreachableCatch,
    InexactVarargs,
    RestrictedType,
    Rawtypes,
    Unchecked,
    Strictfp,
}

impl WarningKind {
    fn message(&self, classes: &Classes<'_>, raw: bool) -> Option<String> {
        let mut printer = TypePrinter::new(classes);
        let (source, target, key, label) = match self {
            Self::InitializerReference(kind, field) => {
                return Some(if raw {
                    format!("compiler.warn.{}: {field}", kind.key())
                } else {
                    format!("warning: {}", kind.description(field))
                });
            }
            Self::MissingDeprecatedAnnotation(_) => {
                return Some(
                    if raw {
                        "compiler.warn.missing.deprecated.annotation"
                    } else {
                        "warning: [dep-ann] deprecated item is not annotated with @Deprecated"
                    }
                    .into(),
                );
            }
            Self::EqualsWithoutHash {
                owner, anonymous, ..
            } => {
                let owner = if *anonymous {
                    if raw {
                        format!("compiler.misc.anonymous.class: {owner}")
                    } else {
                        format!("<anonymous {owner}>")
                    }
                } else {
                    owner.clone()
                };
                return Some(if raw {
                    format!("compiler.warn.override.equals.but.not.hashcode: {owner}")
                } else {
                    format!(
                        "warning: [overrides] Class {owner} overrides equals, but neither it nor any superclass overrides hashCode method"
                    )
                });
            }
            Self::RedundantCast(ty, _) => {
                let ty = printer.print(ty);
                return Some(if raw {
                    format!("compiler.warn.redundant.cast: {ty}")
                } else {
                    format!("warning: [cast] redundant cast to {ty}")
                });
            }
            Self::Serial(warning) => return Some(warning.message(raw)),
            Self::UnreachableCatch(types) => {
                let names = crate::diagnostics::print_types(classes, types);
                let suffix = if types.len() > 1 { ".1" } else { "" };
                return Some(if raw {
                    format!("compiler.warn.unreachable.catch{suffix}: {names}")
                } else {
                    format!("warning: preceding catch blocks already handle {names}")
                });
            }
            Self::Override {
                diagnostic,
                description,
                ..
            } => return Some(if raw { diagnostic } else { description }.clone()),
            Self::RawType(name) => {
                let mut class = classes.find(name).ok()??;
                let mut parts = Vec::new();
                let mut generic = false;
                loop {
                    let outer = class.outer_instance();
                    let mut part = if outer.is_some() {
                        class.member_name.clone()?
                    } else {
                        classes.qualified_name(&class.name)
                    };
                    if let Some((params, _)) = class
                        .signature
                        .as_deref()
                        .and_then(crate::signature::formals)
                        && !params.is_empty()
                    {
                        generic = true;
                        part.push('<');
                        part.push_str(
                            &params
                                .into_iter()
                                .map(|(name, _)| name)
                                .collect::<Vec<_>>()
                                .join(","),
                        );
                        part.push('>');
                    }
                    parts.push(part);
                    let Some(outer) = outer else { break };
                    class = classes.find(outer).ok()??;
                }
                if !generic {
                    return None;
                }
                parts.reverse();
                let declaration = parts.join(".");
                let name = classes.qualified_name(name);
                return Some(if raw {
                    format!("compiler.warn.raw.class.use: {name}, {declaration}")
                } else {
                    format!(
                        "warning: [rawtypes] found raw type: {name} (missing type arguments for {declaration})"
                    )
                });
            }
            Self::RestrictedType(name) => {
                return Some(if raw {
                    match name.as_str() {
                        "var" => "compiler.warn.restricted.type.not.allowed: var, 10".into(),
                        "yield" => "compiler.warn.restricted.type.not.allowed: yield, 14".into(),
                        "record" => {
                            "compiler.warn.restricted.type.not.allowed.preview: record, 14".into()
                        }
                        _ => {
                            format!("compiler.warn.restricted.type.not.allowed.preview: {name}, 15")
                        }
                    }
                } else {
                    format!(
                        "warning: '{name}' may become a restricted type name in a future release"
                    )
                });
            }
            Self::Strictfp => {
                return Some(if raw {
                    "compiler.warn.strictfp".into()
                } else {
                    "warning: [strictfp] as of release 17, all floating-point expressions are evaluated strictly and 'strictfp' is not required".into()
                });
            }
            Self::InexactVarargs(ty) => {
                let ty = printer.print(ty);
                return Some(if raw {
                    format!("compiler.warn.inexact.non-varargs.call: {ty}, {ty}[]")
                } else {
                    format!(
                        "warning: non-varargs call of varargs method with inexact argument type for last parameter (cast to {ty} for a varargs call or to {ty}[] for a non-varargs call)"
                    )
                });
            }
            Self::Array(ty) => {
                let ty = printer.print(ty);
                return Some(if raw {
                    format!("compiler.warn.unchecked.generic.array.creation: {ty}")
                } else {
                    format!(
                        "warning: unchecked generic array creation for varargs parameter of type {ty}"
                    )
                });
            }
            Self::RawCall {
                name,
                owner,
                formals,
                params,
            } => {
                let owner = classes.qualified_name(owner);
                let params = params
                    .iter()
                    .map(|t| printer.print(t))
                    .collect::<Vec<_>>()
                    .join(",");
                return Some(if raw {
                    format!(
                        "compiler.warn.unchecked.call.mbr.of.raw.type: {formals}{name}({params}), {owner}"
                    )
                } else {
                    format!(
                        "warning: unchecked call to {formals}{name}({params}) as a member of raw type {owner}"
                    )
                });
            }
            Self::Varargs(ty) => {
                let ty = printer.print(ty);
                return Some(if raw {
                    format!("compiler.warn.unchecked.varargs.non.reifiable.type: {ty}")
                } else {
                    format!("warning: possible heap pollution from parameterized vararg type {ty}")
                });
            }
            Self::Cast(source, target) => (source, target, "unchecked.cast.to.type", "cast"),
            Self::Assignment(source, target) => (source, target, "unchecked.assign", "conversion"),
        };
        let from = printer.print(source);
        let to = printer.print(target);
        Some(if raw {
            format!("compiler.warn.prob.found.req: (compiler.misc.{key}), {from}, {to}")
        } else {
            format!("warning: unchecked {label} from {from} to {to}")
        })
    }
}

pub(crate) type Located = (usize, usize, String);

#[derive(Default)]
pub(crate) struct Report {
    pub warnings: Vec<Located>,
    pub notes: Vec<String>,
}

impl Lint {
    pub fn print_counts(&self) {
        self.error_limit.report_count(self.error_count, "error");
        self.warning_limit
            .report_count(self.warning_count, "warning");
        self.error_limit
            .report_truncation(self.error_count, "error", "-Xmaxerrs");
        self.warning_limit
            .report_truncation(self.warning_count, "warning", "-Xmaxwarns");
    }

    pub fn categories(&mut self, arg: &str) -> bool {
        let Some(names) = arg.strip_prefix("-Xlint:") else {
            return false;
        };
        for option in names.split(',') {
            let name = option.strip_prefix('-').unwrap_or(option);
            let enabled = name == option;
            match name {
                "none" if enabled => self.quiet = true,
                "options" => self.options = Some(self.options.unwrap_or(false) || enabled),
                "dep-ann" => self.dep_ann = Some(self.dep_ann.unwrap_or(false) || enabled),
                "serial" => self.serial |= enabled,
                "overrides" => self.overrides |= enabled,
                "cast" => self.cast |= enabled,
                "strictfp" => self.strictfp = Some(self.strictfp.unwrap_or(false) || enabled),
                "rawtypes" => self.rawtypes |= enabled,
                "unchecked" => self.unchecked |= enabled,
                _ => return false,
            }
        }
        true
    }

    pub fn report(
        &mut self,
        sources: &mut [SourceWarnings],
        paths: &[PathBuf],
        texts: &[Translated],
        classes: &Classes<'_>,
        raw: bool,
    ) -> Report {
        let mut result = Report::default();
        let mut deferred = BTreeSet::new();
        let mut reported = HashSet::new();
        let mut seen = HashSet::new();
        for (i, source) in sources.iter_mut().enumerate() {
            source.events.sort_by_key(Warning::order);
            for event in &source.events {
                let category = match event.kind {
                    WarningKind::InitializerReference(..) => Category::InitializerReference,
                    WarningKind::InexactVarargs(_) => Category::InexactVarargs,
                    WarningKind::UnreachableCatch(_) => Category::UnreachableCatch,
                    WarningKind::RestrictedType(_) => Category::RestrictedType,
                    WarningKind::Strictfp => Category::Strictfp,
                    WarningKind::MissingDeprecatedAnnotation(_) => Category::DepAnn,
                    WarningKind::Serial(_) => Category::Serial,
                    WarningKind::RedundantCast(..) => Category::Cast,
                    WarningKind::EqualsWithoutHash { .. }
                    | WarningKind::Override { varargs: true, .. } => Category::Overrides,
                    WarningKind::RawType(_) => Category::Rawtypes,
                    _ => Category::Unchecked,
                };
                let scope_offset = match &event.kind {
                    WarningKind::Serial(w) => w.member,
                    WarningKind::Override { scope, .. } => *scope,
                    _ => event.offset,
                };
                if source
                    .suppressed
                    .iter()
                    .any(|(span, kind)| *kind == category && span.contains(&scope_offset))
                {
                    continue;
                }
                if self.quiet && category != Category::Unchecked {
                    continue;
                }
                if category == Category::Unchecked && !self.unchecked {
                    deferred.insert(i);
                    continue;
                }
                if match category {
                    Category::InitializerReference
                    | Category::UnreachableCatch
                    | Category::RestrictedType
                    | Category::InexactVarargs => true,
                    Category::Serial => self.serial,
                    Category::DepAnn => self.dep_ann.unwrap_or(classes.source_level >= 9),
                    Category::Cast => self.cast,
                    Category::Overrides => self.overrides,
                    Category::Rawtypes => self.rawtypes,
                    Category::Unchecked => self.unchecked,
                    Category::Strictfp => self.strictfp.unwrap_or(true),
                } {
                    let path = &paths[i];
                    let name = if raw {
                        path.file_name().unwrap_or_default()
                    } else {
                        path.as_os_str()
                    };
                    let Some(message) = event.kind.message(classes, raw) else {
                        continue;
                    };
                    if seen.insert((i, event.offset, message.clone())) {
                        let visible = self.warning_count < self.warning_limit.0;
                        if category == Category::Unchecked {
                            if !visible {
                                deferred.insert(i);
                                continue;
                            }
                            reported.insert(i);
                        }
                        self.warning_count += 1;
                        if !visible {
                            continue;
                        }
                        let (line, col) = texts[i].position(event.offset);
                        result.warnings.push((
                            i,
                            event.order().0,
                            format!("{}:{line}:{col}: {message}", name.to_string_lossy()),
                        ));
                    }
                }
            }
        }
        if let Some(&first) = deferred.first() {
            let multiple = deferred.len() > 1;
            let additional = self.unchecked && (multiple || reported.contains(&first));
            let note = if raw {
                let suffix = if additional { ".additional" } else { "" };
                if multiple {
                    format!("- compiler.note.unchecked.plural{suffix}")
                } else {
                    format!(
                        "- compiler.note.unchecked.filename{suffix}: {}",
                        paths[first]
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    )
                }
            } else if multiple {
                let verb = if additional {
                    "additionally use"
                } else {
                    "use"
                };
                format!("Note: Some input files {verb} unchecked or unsafe operations.")
            } else {
                let verb = if additional { "has additional" } else { "uses" };
                format!(
                    "Note: {} {verb} unchecked or unsafe operations.",
                    paths[first].display()
                )
            };
            result.notes.push(note);
            if !self.unchecked {
                result.notes.push(
                    if raw {
                        "- compiler.note.unchecked.recompile"
                    } else {
                        "Note: Recompile with -Xlint:unchecked for details."
                    }
                    .into(),
                );
            }
        }
        result
    }
}

pub(crate) fn warnings_error(raw: bool) -> &'static str {
    if raw {
        "- compiler.err.warnings.and.werror"
    } else {
        "error: warnings found and -Werror specified"
    }
}
