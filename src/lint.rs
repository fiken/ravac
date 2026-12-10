use crate::syntax::ResourceSite;
pub(crate) mod api;
mod attribution;
pub(crate) mod events;
pub(crate) use attribution::{Order as AttributionOrder, retain_first_source_features};
pub(crate) mod identity;
pub(crate) mod preview;
mod rawtypes;
pub(crate) mod this_escape;
pub(crate) use rawtypes::RawAnnotation;
pub(crate) mod serial;

use crate::annotation::{Annotation, Value};
use crate::classpath::Classes;
use crate::diagnostics::TypePrinter;
use crate::hash::HashSet;
use crate::syntax::Type;
use crate::syntax::unicode::Translated;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct Lint {
    pub expected: crate::diagnostics::keys::ExpectedKeys,
    pub listener_messages: crate::processing::ListenerMessages,
    pub round_deprecations: api::RoundDeprecations,
    pub formatter: Option<crate::diagnostics::names::FormatterOptions>,
    pub layout: Option<crate::diagnostics::layout::Layout>,
    pub warning_limit: crate::diagnostics::DiagnosticLimit,
    pub error_limit: crate::diagnostics::DiagnosticLimit,
    enabled: u64,
    disabled: u64,
    all: bool,
    disable_default: bool,
    pub quiet: bool,
    pub disable_line_doc_comments: bool,
    pub warn_forward_reference: bool,
    pub ignore_symbol_file: bool,
    pub warn_serial_access: bool,
    pub analyzers: Analyzers,
    pub force_preview: bool,
    /// `-Xdiags:compact` (`Some(true)`) or `-Xdiags:verbose`.
    pub compact_diagnostics: Option<bool>,
    pub werror: bool,
    pub preview: preview::Diagnostics,
    pub warning_count: usize,
    pub error_count: usize,
}

#[derive(Clone, Copy)]
pub(crate) enum ParseWarning {
    Underscore,
    YieldTypeName,
    YieldInvocation,
    YieldReference,
}

impl ParseWarning {
    pub(crate) fn message(self, raw: bool) -> &'static str {
        match (self, raw) {
            (Self::Underscore, true) => "compiler.warn.underscore.as.identifier",
            (Self::Underscore, false) => {
                "warning: as of release 9, '_' is a keyword, and may not be used as an identifier"
            }
            (Self::YieldTypeName, true) => "compiler.warn.restricted.type.not.allowed: yield, 14",
            (Self::YieldTypeName, false) => {
                "warning: as of release 14, 'yield' is a restricted type name and cannot be used for type declarations or as the element type of an array"
            }
            (Self::YieldInvocation, true) => "compiler.warn.invalid.yield",
            (Self::YieldInvocation, false) => {
                "warning: 'yield' may become a restricted identifier in a future release\n  (to invoke a method called yield, qualify the yield with a receiver or type name)"
            }
            (Self::YieldReference, true) => "compiler.warn.illegal.ref.to.restricted.type: yield",
            (Self::YieldReference, false) => {
                "warning: illegal reference to restricted type 'yield'"
            }
        }
    }
}

pub(crate) struct Warning {
    pub offset: usize,
    pub kind: WarningKind,
}

impl Warning {
    fn scheduled_order(
        &self,
        source: &SourceWarnings,
        classes: &Classes<'_>,
    ) -> (usize, bool, (usize, bool, usize, usize, usize)) {
        let flow = matches!(
            self.kind,
            WarningKind::Fallthrough
                | WarningKind::ThisEscape { .. }
                | WarningKind::AbruptFinally
                | WarningKind::UnusedResource(..)
        );
        let (mut anchor, group, position) = self.order();
        if matches!(self.kind, WarningKind::RawType(..)) {
            anchor = source
                .raw_order
                .get(&self.offset)
                .copied()
                .unwrap_or(anchor);
        }
        let processing_order = match &self.kind {
            WarningKind::Deprecated(usage) => usage.processing_order,
            _ => None,
        };
        let declaration_order = (
            anchor,
            !matches!(&self.kind, WarningKind::Deprecated(d) if d.annotation_scan),
            group,
            processing_order.unwrap_or(usize::MAX),
            position,
        );
        let analyzer = matches!(
            self.kind,
            WarningKind::RedundantDiamond
                | WarningKind::PotentialLambda
                | WarningKind::RedundantLocalType
        );
        if (flow || analyzer)
            && let Some((name, span)) = source
                .top_levels
                .iter()
                .find(|(_, span)| span.contains(&self.offset))
        {
            let end = classes
                .find(name)
                .ok()
                .flatten()
                .and_then(|c| c.hierarchy_sites.as_ref())
                .map_or(span.end - 1, |s| s.end);
            (end, flow, declaration_order)
        } else {
            (anchor, flow, declaration_order)
        }
    }
    fn order(&self) -> (usize, usize, usize) {
        match &self.kind {
            WarningKind::Deprecated(usage) => usage.order.unwrap_or((self.offset, self.offset, 0)),
            WarningKind::DanglingDocComment(scope) => (*scope, 0, 0),
            WarningKind::RestrictedMethod { order, .. }
            | WarningKind::IdentityExpected { order, .. }
            | WarningKind::PrimitivePattern { order, .. } => (*order, self.offset, 0),
            WarningKind::MissingDeprecatedAnnotation(end) => (*end, self.offset, 0),
            WarningKind::Serial(w) => (w.class_end, w.member, 0),
            WarningKind::ThisEscape { order, .. } => (usize::MAX, *order, 0),
            WarningKind::UnusedResource(_, site) => (site.body_end, self.offset, 0),
            WarningKind::RawCall { order, .. } | WarningKind::InexactVarargs(_, order) => {
                (*order, *order, 0)
            }
            WarningKind::Assignment(_, _, end)
            | WarningKind::Array(_, end)
            | WarningKind::UncheckedCall { end, .. } => (*end, *end, 0),
            WarningKind::Cast(_, _, end) | WarningKind::RedundantCast(_, end) => {
                (*end, usize::MAX - self.offset, 0)
            }
            WarningKind::Overload { class, .. } => (*class, *class, 0),
            WarningKind::EqualsWithoutHash { end, .. } => (*end, self.offset, 0),
            WarningKind::Override {
                scope,
                varargs: true,
                ..
            } => (*scope, self.offset, 0),
            _ => (self.offset, self.offset, 0),
        }
    }
}

pub(crate) enum WarningKind {
    Proprietary(String),
    ProcessorMessage(bool, crate::diagnostics::keys::Message),
    UnusedResource(String, ResourceSite),
    ExplicitClose,
    InterruptedClose(Type, usize),
    DanglingDocComment(usize),
    EmptyIf,
    Fallthrough,
    AbruptFinally,
    DivisionByZero,
    IdentityExpected {
        order: usize,
        scope: usize,
    },
    Synchronization,
    LossyConversion(Type, Type),
    AuxiliaryClass(String, String),
    Deprecated(api::Deprecation),
    RestrictedMethod {
        owner: String,
        method: usize,
        order: usize,
    },
    ReflectivePreview(String),
    PrimitivePattern {
        order: usize,
        conversion: bool,
    },
    IneffectiveDeprecated(&'static str),
    InitializerReference(crate::diagnostics::InitializerReference, String),
    Serial(serial::Diagnostic),
    ThisEscape {
        order: usize,
        location: bool,
    },
    SerializableAccess(serial::AccessScope, String),
    UnreachableCatch(Vec<Type>),
    InexactVarargs(Type, usize),
    Overload {
        class: usize,
        methods: [(String, String); 2],
    },
    EqualsWithoutHash {
        owner: String,
        anonymous: bool,
        end: usize,
    },
    FunctionalThrows {
        diagnostic: String,
        description: String,
    },
    Override {
        scope: usize,
        varargs: bool,
        diagnostic: String,
        description: String,
    },
    RestrictedType(String),
    YieldReference,
    ExtraneousSemicolon,
    Strictfp,
    MissingDeprecatedAnnotation(usize),
    RawType(String, Vec<RawAnnotation>),
    Cast(Type, Type, usize),
    RedundantCast(Type, usize),
    Assignment(Type, Type, usize),
    /// Element type and the offset whose lint scope applies (javac checks the method's).
    Varargs(Type, usize),
    Array(Type, usize),
    UnsafeVarargsUse(String),
    /// Static member selected through an expression, with its `kindname` and owner (`None` for an
    /// anonymous class).
    StaticByExpression(&'static str, Option<String>),
    RedundantSafeVarargs(Type),
    RawField {
        name: String,
        owner: String,
    },
    RawCall {
        order: usize,
        name: String,
        owner: String,
        formals: String,
        params: Vec<Type>,
        varargs: bool,
    },
    UncheckedCall {
        end: usize,
        name: String,
        formals: Vec<Type>,
        actuals: Vec<Type>,
        owner: String,
        kind: &'static str,
    },
    PotentialLambda,
    RedundantDiamond,
    RedundantLocalType,
    /// Unchecked warning sent by a forked child when only a note can be emitted. Records its
    /// suppression scope.
    UncheckedNote(usize),
}

/// Type uses javac reports together during declaration attribution, like `deferredLintHandler`.
/// Signature types precede annotations and parameters follow the method. Order by (`anchor`,
/// `group`, position).
pub(crate) struct Deferral {
    start: u32,
    end: u32,
    anchor: u32,
    group: u32,
}

impl Deferral {
    pub fn new(span: Range<usize>, anchor: usize, group: usize) -> Self {
        // Positions above 4 GiB saturate. They only order warnings.
        let short = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            start: short(span.start),
            end: short(span.end),
            anchor: short(anchor),
            group: short(group),
        }
    }

    pub fn contains(&self, offset: usize) -> bool {
        (self.start as usize..self.end as usize).contains(&offset)
    }

    pub fn set_anchor(&mut self, anchor: usize) {
        self.anchor = u32::try_from(anchor).unwrap_or(u32::MAX);
    }

    pub fn order(&self, offset: usize) -> (usize, usize, usize) {
        (self.anchor as usize, self.group as usize, offset)
    }
}

/// Sizes of `SourceWarnings` state other than `events`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WarningNoise {
    identity_types: usize,
    serial_fields: usize,
    raw_order: usize,
    preview_imports: usize,
    expression_annotations: usize,
    used_types: usize,
    used_type_sites: usize,
    top_levels: usize,
    deferred_type_uses: usize,
    suppressed: usize,
    pending: usize,
}

#[derive(Default)]
pub(crate) struct SourceWarnings {
    pub compiler_level: u8,
    pub check_identity: bool,
    pub identity_types: Vec<identity::TypeSite>,
    pub serial: bool,
    pub serial_fields: Vec<serial::FieldSite>,
    pub rawtypes: bool,
    pub raw_order: crate::hash::HashMap<usize, usize>,
    pub events: Vec<Warning>,
    pub preview_imports: Vec<(String, usize)>,
    expression_annotations: crate::hash::HashMap<usize, api::ExpressionAnnotation>,
    pub used_types: crate::hash::HashMap<std::rc::Rc<str>, Vec<usize>>,
    pub top_levels: Vec<(String, Range<usize>)>,
    pub deferred_type_uses: Vec<Deferral>,
    suppressed: Vec<(Range<usize>, Category)>,
    pending: Vec<(Range<usize>, Value)>,
}

impl SourceWarnings {
    /// Everything except `events`, which a forked child can forward.
    pub fn noise(&self) -> WarningNoise {
        let Self {
            identity_types,
            serial_fields,
            raw_order,
            preview_imports,
            expression_annotations,
            used_types,
            top_levels,
            deferred_type_uses,
            suppressed,
            pending,
            events: _,
            compiler_level: _,
            check_identity: _,
            serial: _,
            rawtypes: _,
        } = self;
        WarningNoise {
            identity_types: identity_types.len(),
            serial_fields: serial_fields.len(),
            raw_order: raw_order.len(),
            preview_imports: preview_imports.len(),
            expression_annotations: expression_annotations.len(),
            used_types: used_types.len(),
            used_type_sites: used_types.values().map(Vec::len).sum(),
            top_levels: top_levels.len(),
            deferred_type_uses: deferred_type_uses.len(),
            suppressed: suppressed.len(),
            pending: pending.len(),
        }
    }

    /// Whether parsing deferred bodies produced only type uses, reported via `body_type_events`.
    pub fn only_type_uses(&self) -> bool {
        [
            self.serial_fields.len(),
            self.raw_order.len(),
            self.preview_imports.len(),
            self.expression_annotations.len(),
            self.top_levels.len(),
            self.deferred_type_uses.len(),
            self.suppressed.len(),
            self.pending.len(),
            self.events.len(),
        ]
        .iter()
        .all(|&len| len == 0)
    }

    pub fn reflective_preview(&mut self, offset: usize, symbol: String) {
        self.events.push(Warning {
            offset,
            kind: WarningKind::ReflectivePreview(symbol),
        });
    }

    pub fn new(rawtypes: bool, serial: bool, compiler_level: u8, check_identity: bool) -> Self {
        Self {
            serial,
            rawtypes,
            compiler_level,
            check_identity,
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
            if let Some((class, _)) = scope {
                self.suppress_constant(class, classes, &value, &span);
            }
        }
    }

    pub fn descriptor_scope(class: &crate::syntax::Class, classes: &Classes<'_>) -> Self {
        let mut warnings = Self {
            compiler_level: classes.compiler_level,
            ..Self::default()
        };
        warnings.scope(&class.annotations, 0..usize::MAX);
        for (span, value) in std::mem::take(&mut warnings.pending) {
            warnings.suppress_constant(class, classes, &value, &span);
        }
        warnings
    }

    fn suppress_constant(
        &mut self,
        class: &crate::syntax::Class,
        classes: &Classes<'_>,
        value: &Value,
        span: &Range<usize>,
    ) {
        if let Some(crate::constant::Constant::Text(key)) =
            crate::classfile::AnnotationScope::new(class, 0).constant(value, classes)
        {
            self.suppress(&Value::String(key), span);
        }
    }

    pub fn is_suppressed(&self, category: Category, offset: usize) -> bool {
        self.suppressed
            .iter()
            .any(|(span, kind)| *kind == category && span.contains(&offset))
    }

    fn suppress(&mut self, value: &Value, span: &Range<usize>) {
        match value {
            Value::String(key) => {
                let Some(category) = Category::named(key, self.compiler_level) else {
                    return;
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
pub(crate) enum Category {
    Options,
    Preview,
    Path,
    Empty,
    Fallthrough,
    Try,
    Finally,
    DivZero,
    Synchronization,
    LossyConversions,
    AuxiliaryClass,
    Deprecation,
    Removal,
    InitializerReference,
    DanglingDocComments,
    Restricted,
    DepAnn,
    Cast,
    Overrides,
    Overloads,
    Serial,
    UnreachableCatch,
    InexactVarargs,
    RestrictedType,
    Parser,
    Rawtypes,
    Unchecked,
    Strictfp,
    Varargs,
    Static,
    Uncategorized,
    Module,
    Opens,
    RequiresTransitiveAutomatic,
    ThisEscape,
    Classfile,
}

/// Lint keys recognized by javac 21 for which ravac has no warnings.
const UNIMPLEMENTED: &[&str] = &[
    "exports",
    "missing-explicit-ctor",
    "output-file-clash",
    "processing",
    "requires-automatic",
    "text-blocks",
];

impl Category {
    fn named(name: &str, compiler_level: u8) -> Option<Self> {
        Some(match name {
            "unchecked" => Self::Unchecked,
            "rawtypes" => Self::Rawtypes,
            "deprecation" => Self::Deprecation,
            "removal" => Self::Removal,
            "restricted" => Self::Restricted,
            "dangling-doc-comments" => Self::DanglingDocComments,
            "dep-ann" => Self::DepAnn,
            "cast" => Self::Cast,
            "this-escape" => Self::ThisEscape,
            "classfile" => Self::Classfile,
            "overloads" => Self::Overloads,
            "overrides" => Self::Overrides,
            "preview" => Self::Preview,
            "options" => Self::Options,
            "path" => Self::Path,
            "serial" => Self::Serial,
            "strictfp" => Self::Strictfp,
            "empty" => Self::Empty,
            "fallthrough" => Self::Fallthrough,
            "try" => Self::Try,
            "finally" => Self::Finally,
            "divzero" => Self::DivZero,
            "synchronization" => Self::Synchronization,
            "identity" if compiler_level >= 25 => Self::Synchronization,
            "lossy-conversions" => Self::LossyConversions,
            "auxiliaryclass" => Self::AuxiliaryClass,
            "varargs" => Self::Varargs,
            "static" => Self::Static,
            "module" => Self::Module,
            "opens" => Self::Opens,
            "requires-transitive-automatic" => Self::RequiresTransitiveAutomatic,
            _ => return None,
        })
    }

    /// The `-Xlint` key of the categories that module declarations warn in.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Opens => "opens",
            Self::RequiresTransitiveAutomatic => "requires-transitive-automatic",
            _ => "module",
        }
    }
}

impl WarningKind {
    fn message(&self, classes: &Classes<'_>, raw: bool) -> Option<String> {
        let basic = |category, key, message| {
            Some(if raw {
                format!("compiler.warn.{key}")
            } else {
                format!("warning: [{category}] {message}")
            })
        };
        let mut printer = TypePrinter::new(classes);
        let (source, target, key, label) = match self {
            Self::UncheckedNote(_) => return None,
            Self::Proprietary(name) => {
                return Some(if raw {
                    format!("compiler.warn.sun.proprietary: {name}")
                } else {
                    format!(
                        "warning: {name} is internal proprietary API and may be removed in a future release"
                    )
                });
            }
            Self::ProcessorMessage(_, message) => return Some(message.text.clone()),
            Self::PrimitivePattern { .. } => {
                return Some(if raw {
                    "compiler.warn.preview.feature.use.plural: (compiler.misc.feature.primitive.patterns)".into()
                } else {
                    "warning: [preview] primitive patterns are a preview feature and may be removed in a future release.".into()
                });
            }
            Self::RestrictedMethod { owner, method, .. } => {
                let owner = classes.get(owner).ok()?;
                let method = owner.methods.get(*method)?;
                return Some(api::restricted_message(classes, owner, method, raw));
            }
            Self::ReflectivePreview(symbol) => {
                return Some(preview::reflective_message(symbol, raw));
            }
            Self::IdentityExpected { .. } => {
                return basic(
                    "identity",
                    "attempt.to.use.value.based.where.identity.expected",
                    "use of a value-based class with an operation that expects reliable identity",
                );
            }
            Self::Synchronization => {
                return basic(
                    if classes.compiler_level >= 25 {
                        "identity"
                    } else {
                        "synchronization"
                    },
                    "attempt.to.synchronize.on.instance.of.value.based.class",
                    "attempt to synchronize on an instance of a value-based class",
                );
            }
            Self::ExplicitClose => {
                return basic(
                    "try",
                    "try.explicit.close.call",
                    "explicit call to close() on an auto-closeable resource",
                );
            }
            Self::UnusedResource(name, _) => {
                return Some(if raw {
                    format!("compiler.warn.try.resource.not.referenced: {name}")
                } else {
                    format!(
                        "warning: [try] auto-closeable resource {name} is never referenced in body of corresponding try statement"
                    )
                });
            }
            Self::InterruptedClose(ty, _) => {
                let name = printer.print(ty);
                return Some(if raw {
                    format!("compiler.warn.try.resource.throws.interrupted.exc: {name}")
                } else {
                    format!(
                        "warning: [try] auto-closeable resource {name} has a member method close() that could throw InterruptedException"
                    )
                });
            }
            Self::SerializableAccess(scope, member) => return Some(scope.message(member, raw)),
            Self::ThisEscape { location, .. } => {
                return if *location {
                    basic(
                        "this-escape",
                        "possible.this.escape.location",
                        "previous possible 'this' escape happens here via invocation",
                    )
                } else {
                    basic(
                        "this-escape",
                        "possible.this.escape",
                        "possible 'this' escape before subclass is fully initialized",
                    )
                };
            }
            Self::EmptyIf => return basic("empty", "empty.if", "empty statement after if"),
            Self::PotentialLambda => {
                return Some(if raw {
                    "compiler.warn.potential.lambda.found".into()
                } else {
                    "warning: This anonymous inner class creation can be turned into a lambda expression.".into()
                });
            }
            Self::RedundantDiamond => {
                return Some(if raw {
                    "compiler.warn.diamond.redundant.args".into()
                } else {
                    "warning: Redundant type arguments in new expression (use diamond operator instead).".into()
                });
            }
            Self::RedundantLocalType => {
                return Some(if raw {
                    "compiler.warn.local.redundant.type".into()
                } else {
                    "warning: Redundant type for local variable (replace explicit type with 'var')."
                        .into()
                });
            }
            Self::Fallthrough => {
                return basic(
                    "fallthrough",
                    "possible.fall-through.into.case",
                    "possible fall-through into case",
                );
            }
            Self::AbruptFinally => {
                return basic(
                    "finally",
                    "finally.cannot.complete",
                    "finally clause cannot complete normally",
                );
            }
            Self::DivisionByZero => return basic("divzero", "div.zero", "division by zero"),
            Self::Deprecated(usage) => return Some(usage.message(raw)),
            Self::IneffectiveDeprecated(kind) => {
                return Some(if raw {
                    format!("compiler.warn.deprecated.annotation.has.no.effect: kindname.{kind}")
                } else {
                    format!(
                        "warning: [deprecation] @Deprecated annotation has no effect on this {kind} declaration"
                    )
                });
            }
            Self::InitializerReference(kind, field) => {
                return Some(if raw {
                    format!("compiler.warn.{}: {field}", kind.key())
                } else {
                    format!("warning: {}", kind.description(field))
                });
            }
            Self::DanglingDocComment(_) => {
                return Some(if raw {
                    "compiler.warn.dangling.doc.comment"
                } else {
                    "warning: [dangling-doc-comments] documentation comment is not attached to any declaration"
                }.into());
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
            Self::FunctionalThrows {
                diagnostic,
                description,
            }
            | Self::Override {
                diagnostic,
                description,
                ..
            } => return Some(if raw { diagnostic } else { description }.clone()),
            Self::RawType(name, annotations) => {
                return rawtypes::message(classes, name, annotations, raw);
            }
            Self::Overload {
                methods: [(a, owner_a), (b, owner_b)],
                ..
            } => {
                return Some(if raw {
                    format!(
                        "compiler.warn.potentially.ambiguous.overload: {a}, {owner_a}, {b}, {owner_b}"
                    )
                } else {
                    format!(
                        "warning: [overloads] {a} in {owner_a} is potentially ambiguous with {b} in {owner_b}"
                    )
                });
            }
            Self::YieldReference => return Some(ParseWarning::YieldReference.message(raw).into()),
            Self::RestrictedType(name) => {
                return Some(if raw {
                    match name.as_str() {
                        "var" => "compiler.warn.restricted.type.not.allowed: var, 10".into(),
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
            Self::ExtraneousSemicolon => {
                return Some(if raw {
                    "compiler.warn.extraneous.semicolon".into()
                } else {
                    "warning: extraneous semicolon".into()
                });
            }
            Self::Strictfp => {
                return Some(if raw {
                    "compiler.warn.strictfp".into()
                } else {
                    "warning: [strictfp] as of release 17, all floating-point expressions are evaluated strictly and 'strictfp' is not required".into()
                });
            }
            Self::AuxiliaryClass(class, file) => {
                return Some(if raw {
                    let file = file.rsplit_once('/').map_or(file.as_str(), |(_, f)| f);
                    format!(
                        "compiler.warn.auxiliary.class.accessed.from.outside.of.its.source.file: {class}, {file}"
                    )
                } else {
                    format!(
                        "warning: auxiliary class {class} in {file} should not be accessed from outside its own source file"
                    )
                });
            }
            Self::LossyConversion(from, to) => {
                let (from, to) = (printer.print(from), printer.print(to));
                return Some(if raw {
                    format!("compiler.warn.possible.loss.of.precision: {from}, {to}")
                } else {
                    format!(
                        "warning: [lossy-conversions] implicit cast from {from} to {to} in compound assignment is possibly lossy"
                    )
                });
            }
            Self::InexactVarargs(ty, _) => {
                let ty = printer.print(ty);
                return Some(if raw {
                    format!("compiler.warn.inexact.non-varargs.call: {ty}, {ty}[]")
                } else {
                    format!(
                        "warning: non-varargs call of varargs method with inexact argument type for last parameter (cast to {ty} for a varargs call or to {ty}[] for a non-varargs call)"
                    )
                });
            }
            Self::UnsafeVarargsUse(name) => {
                return Some(if raw {
                    format!("compiler.warn.varargs.unsafe.use.varargs.param: {name}")
                } else {
                    format!(
                        "warning: [varargs] Varargs method could cause heap pollution from non-reifiable varargs parameter {name}"
                    )
                });
            }
            Self::StaticByExpression(kind, owner) => {
                let owner = owner.as_deref().map(|o| classes.qualified_name(o));
                return Some(match (owner, raw) {
                    (Some(owner), true) => {
                        format!(
                            "compiler.warn.static.not.qualified.by.type: kindname.{kind}, {owner}"
                        )
                    }
                    (None, true) => {
                        format!("compiler.warn.static.not.qualified.by.type2: kindname.{kind}")
                    }
                    (Some(owner), false) => format!(
                        "warning: [static] static {kind} should be qualified by type name, {owner}, instead of by an expression"
                    ),
                    (None, false) => format!(
                        "warning: [static] static {kind} should not be used as a member of an anonymous class"
                    ),
                });
            }
            Self::RedundantSafeVarargs(ty) => {
                let ty = printer.print(ty);
                return Some(if raw {
                    format!(
                        "compiler.warn.varargs.redundant.trustme.anno: java.lang.SafeVarargs, (compiler.misc.varargs.trustme.on.reifiable.varargs: {ty})"
                    )
                } else {
                    format!(
                        "warning: [varargs] Redundant SafeVarargs annotation. Varargs element type {ty} is reifiable."
                    )
                });
            }
            Self::Array(ty, _) => {
                let ty = printer.print(ty);
                return Some(if raw {
                    format!("compiler.warn.unchecked.generic.array.creation: {ty}")
                } else {
                    format!(
                        "warning: unchecked generic array creation for varargs parameter of type {ty}"
                    )
                });
            }
            Self::RawField { name, owner } => {
                let owner =
                    crate::diagnostics::names::SimpleNames::new(!raw).display(classes, owner);
                return Some(if raw {
                    format!("compiler.warn.unchecked.assign.to.var: {name}, {owner}")
                } else {
                    format!(
                        "warning: [unchecked] unchecked assignment to variable {name} as member of raw type {owner}"
                    )
                });
            }
            Self::RawCall {
                name,
                owner,
                formals,
                params,
                varargs,
                ..
            } => {
                let owner = classes.qualified_name(owner);
                let name = if name == "<init>" {
                    owner.as_str()
                } else {
                    name
                };
                let params = params
                    .iter()
                    .enumerate()
                    .map(|(i, ty)| {
                        if *varargs
                            && i + 1 == params.len()
                            && let Type::Array(element, _) = ty
                        {
                            format!("{}...", printer.print(element))
                        } else {
                            printer.print(ty)
                        }
                    })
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
            Self::UncheckedCall {
                name,
                formals,
                actuals,
                owner,
                kind: owner_kind,
                ..
            } => {
                let [formals, actuals] = [formals, actuals].map(|types| {
                    if types.is_empty() {
                        return if raw {
                            "compiler.misc.no.args"
                        } else {
                            "no arguments"
                        }
                        .into();
                    }
                    types
                        .iter()
                        .map(|t| printer.print(t).to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                });
                let kind = if name == "<init>" {
                    "constructor"
                } else {
                    "method"
                };
                let anonymous = classes
                    .find(owner)
                    .ok()
                    .flatten()
                    .is_some_and(|c| c.anonymous.is_some());
                let owner = if anonymous && raw {
                    format!("compiler.misc.anonymous.class: {}", owner.replace('/', "."))
                } else if anonymous {
                    format!("<anonymous {}>", owner.replace('/', "."))
                } else {
                    classes.qualified_name(owner)
                };
                return Some(if raw {
                    format!(
                        "compiler.warn.unchecked.meth.invocation.applied: kindname.{kind}, {name}, {formals}, {actuals}, kindname.{owner_kind}, {owner}"
                    )
                } else {
                    let name = if name == "<init>" {
                        owner.rsplit('.').next().unwrap_or(&owner).to_owned()
                    } else {
                        name.clone()
                    };
                    format!(
                        "warning: unchecked method invocation: {kind} {name} in {owner_kind} {owner} is applied to given types\n  required: {formals}\n  found:    {actuals}"
                    )
                });
            }
            Self::Varargs(ty, _) => {
                let ty = printer.print(ty);
                return Some(if raw {
                    format!("compiler.warn.unchecked.varargs.non.reifiable.type: {ty}")
                } else {
                    format!("warning: possible heap pollution from parameterized vararg type {ty}")
                });
            }
            Self::Cast(source, target, _) => (source, target, "unchecked.cast.to.type", "cast"),
            Self::Assignment(source, target, _) => {
                (source, target, "unchecked.assign", "conversion")
            }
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

pub(crate) type Located = (usize, usize, crate::diagnostics::keys::Message);

#[derive(Default)]
pub(crate) struct Report {
    pub warnings: Vec<Located>,
    pub listeners: Vec<(Located, bool)>,
    pub before_errors: HashSet<(usize, usize)>,
    pub flow_warnings: Vec<Located>,
    pub warn_warnings: Vec<Located>,
    pub notes: Vec<String>,
}

impl Lint {
    pub fn unpositioned(&self, text: &str, raw: bool) -> String {
        if let Some(layout) = self.layout.as_ref().filter(|_| !raw) {
            layout.format(None, text)
        } else {
            text.into()
        }
    }

    /// Warning from javac's Enter phase, outside lint. Like preview warnings, it precedes errors.
    pub fn enter_warning(&mut self, message: String) {
        if !self.quiet && self.warning_count < self.warning_limit.0 {
            self.preview.warnings.push(message);
            self.warning_count += 1;
        }
    }

    pub fn print_counts(&self) {
        self.error_limit.report_count(self.error_count, "error");
        self.warning_limit
            .report_count(self.warning_count, "warning");
        self.error_limit
            .report_truncation(self.error_count, "error", "-Xmaxerrs");
        self.warning_limit
            .report_truncation(self.warning_count, "warning", "-Xmaxwarns");
    }

    /// Whether only default categories are enabled.
    pub fn default_categories(&self) -> bool {
        self.enabled == 0 && !self.all
    }

    pub fn enabled(&self, category: Category, default: bool) -> bool {
        self.category_enabled(category, default && !self.quiet)
    }

    fn category_enabled(&self, category: Category, default: bool) -> bool {
        let bit = 1 << category as u32;
        if category == Category::Options && self.disabled & bit != 0 {
            return false;
        }
        self.enabled & bit != 0
            || self.disabled & bit == 0 && (self.all || !self.disable_default && default)
    }

    pub fn categories(&mut self, arg: &str, compiler_release: u8) -> bool {
        let names = match arg {
            "-Xlint" => "all",
            "-deprecation" => "deprecation",
            _ => match arg.strip_prefix("-Xlint:") {
                Some(names) => names,
                None => return false,
            },
        };
        for option in names.split(',') {
            match option {
                "all" => self.all = true,
                "none" if compiler_release >= 25 => {
                    self.disable_default = true;
                    self.disabled |= 1 << Category::Options as u32;
                }
                "none" => self.quiet = true,
                _ => {
                    let name = option.strip_prefix('-').unwrap_or(option);
                    let Some(category) = Category::named(name, compiler_release) else {
                        // Accept javac's additional categories even when ravac implements no
                        // warnings for them.
                        if UNIMPLEMENTED.contains(&name)
                            || name == "incubating" && compiler_release >= 25
                        {
                            continue;
                        }
                        return false;
                    };
                    if category == Category::DanglingDocComments && compiler_release < 23
                        || category == Category::Restricted && compiler_release < 22
                    {
                        return false;
                    }
                    let bit = 1 << category as u32;
                    if name == option {
                        self.enabled |= bit;
                    } else {
                        self.disabled |= bit;
                    }
                }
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
        scheduled: bool,
        attribution: Option<AttributionOrder>,
    ) -> Report {
        let removal = self.category_enabled(
            Category::Removal,
            classes.compiler_level >= 25 || !self.quiet,
        );
        let mut result = Report::default();
        let mut deferred: [BTreeSet<usize>; 3] = Default::default();
        let mut reported: [HashSet<usize>; 3] = Default::default();
        let mut seen = HashSet::default();
        let mut attr_warned = false;
        let listener_limits = scheduled && self.listener_messages.needs_schedule(self.werror);
        for (i, source) in sources.iter_mut().enumerate() {
            identity::resolve(source, classes);
            self.listener_messages.apply(&paths[i], &texts[i], source);
            self.round_deprecations.apply(&paths[i], &texts[i], source);
        }
        let mut events: Vec<_> = sources
            .iter()
            .enumerate()
            .flat_map(|(file, s)| s.events.iter().map(move |e| (file, e)))
            .collect();
        let attribution = attribution.unwrap_or_else(|| {
            if events.len() > 1 {
                attribution::Order::new(sources, classes)
            } else {
                Default::default()
            }
        });
        events.sort_by_cached_key(|&(file, event)| {
            let key = event.scheduled_order(&sources[file], classes);
            (attribution.key(file, key.0, key.1), key)
        });
        for group in events.chunk_by(|a, b| a.0 == b.0) {
            let i = group[0].0;
            let source = &sources[i];
            for &(_, event) in group {
                let (pos, flow, _) = event.scheduled_order(source, classes);
                if let WarningKind::ProcessorMessage(start, message) = &event.kind {
                    let (file, offset, _) = attribution.key(i, pos, false);
                    if !message.is_note() && !message.is_error() {
                        self.warning_count += 1;
                        if !scheduled && self.warning_count > self.warning_limit.0 {
                            continue;
                        }
                    }
                    if scheduled {
                        result.listeners.push(((i, pos, message.clone()), *start));
                    } else {
                        self.expected.report(message.key.as_deref());
                        result.warnings.push((file, offset, message.clone()));
                    }
                    continue;
                }
                if flow
                    && !scheduled
                    && !classes.stop.allows(
                        if matches!(event.kind, WarningKind::ThisEscape { .. }) {
                            classes.stop.warning_phase
                        } else {
                            crate::phases::Phase::Flow
                        },
                        classes.entered_with_errors || self.werror && attr_warned,
                    )
                {
                    continue;
                }
                let category = match &event.kind {
                    WarningKind::UnusedResource(..)
                    | WarningKind::ExplicitClose
                    | WarningKind::InterruptedClose(..) => Category::Try,
                    WarningKind::EmptyIf => Category::Empty,
                    WarningKind::ThisEscape { .. } => Category::ThisEscape,
                    WarningKind::Fallthrough => Category::Fallthrough,
                    WarningKind::AbruptFinally => Category::Finally,
                    WarningKind::DivisionByZero => Category::DivZero,
                    WarningKind::Synchronization | WarningKind::IdentityExpected { .. } => {
                        Category::Synchronization
                    }
                    WarningKind::LossyConversion(..) => Category::LossyConversions,
                    WarningKind::AuxiliaryClass(..) => Category::AuxiliaryClass,
                    WarningKind::ReflectivePreview(_) | WarningKind::PrimitivePattern { .. } => {
                        Category::Preview
                    }
                    WarningKind::RestrictedMethod { .. } => Category::Restricted,
                    WarningKind::Deprecated(usage) if usage.removal => Category::Removal,
                    WarningKind::Deprecated(_) | WarningKind::IneffectiveDeprecated(_) => {
                        Category::Deprecation
                    }
                    WarningKind::InitializerReference(..) => Category::InitializerReference,
                    WarningKind::InexactVarargs(..) => Category::InexactVarargs,
                    WarningKind::UnreachableCatch(_) => Category::UnreachableCatch,
                    WarningKind::YieldReference | WarningKind::RestrictedType(_) => {
                        Category::RestrictedType
                    }
                    WarningKind::ExtraneousSemicolon => Category::Parser,
                    WarningKind::Strictfp => Category::Strictfp,
                    WarningKind::DanglingDocComment(_) => Category::DanglingDocComments,
                    WarningKind::MissingDeprecatedAnnotation(_) => Category::DepAnn,
                    WarningKind::SerializableAccess(..) if self.warn_serial_access => {
                        Category::Uncategorized
                    }
                    WarningKind::Serial(_) | WarningKind::SerializableAccess(..) => {
                        Category::Serial
                    }
                    WarningKind::RedundantCast(..) => Category::Cast,
                    WarningKind::EqualsWithoutHash { .. }
                    | WarningKind::Override { varargs: true, .. } => Category::Overrides,
                    WarningKind::Overload { .. } => Category::Overloads,
                    WarningKind::RawType(..) => Category::Rawtypes,
                    WarningKind::UnsafeVarargsUse(_) | WarningKind::RedundantSafeVarargs(_) => {
                        Category::Varargs
                    }
                    WarningKind::StaticByExpression(..) => Category::Static,
                    WarningKind::Proprietary(_)
                    | WarningKind::PotentialLambda
                    | WarningKind::RedundantDiamond
                    | WarningKind::RedundantLocalType => Category::Uncategorized,
                    _ => Category::Unchecked,
                };
                let scope_offset = match &event.kind {
                    WarningKind::DanglingDocComment(scope) => *scope,
                    WarningKind::UnusedResource(_, site) => site.statement,
                    WarningKind::InterruptedClose(_, scope) => *scope,
                    WarningKind::Serial(w) => w.member,
                    WarningKind::Override { scope, .. } => *scope,
                    WarningKind::UncheckedNote(scope) => *scope,
                    WarningKind::Varargs(_, scope) => *scope,
                    _ => event.offset,
                };
                if category != Category::ThisEscape
                    && !matches!(event.kind, WarningKind::PrimitivePattern { .. })
                    && match event.kind {
                        WarningKind::IdentityExpected { scope, .. } => {
                            source.suppressed.iter().any(|(span, kind)| {
                                *kind == category
                                    && span.start <= scope
                                    && span.contains(&event.offset)
                            })
                        }
                        _ => source.is_suppressed(category, scope_offset),
                    }
                {
                    continue;
                }
                if matches!(event.kind, WarningKind::PrimitivePattern { .. }) {
                    let verbose = self.enabled(Category::Preview, false);
                    let visible =
                        verbose && (scheduled || self.warning_count < self.warning_limit.0);
                    self.preview.record(&paths[i], visible, verbose);
                    if !visible {
                        continue;
                    }
                }
                if matches!(event.kind, WarningKind::ReflectivePreview(_))
                    && !self.report_reflective_preview(
                        &paths[i],
                        classes.source_level,
                        scheduled || self.warning_count < self.warning_limit.0,
                    )
                {
                    continue;
                }
                let mandatory = match category {
                    Category::Deprecation
                        if matches!(event.kind, WarningKind::IneffectiveDeprecated(_)) =>
                    {
                        None
                    }
                    Category::Deprecation => Some((0, self.enabled(Category::Deprecation, false))),
                    Category::Removal => Some((1, removal)),
                    Category::Unchecked => Some((2, self.enabled(Category::Unchecked, false))),
                    _ => None,
                };
                if let Some((k, enabled)) = mandatory
                    && !enabled
                {
                    deferred[k].insert(i);
                    continue;
                }
                if self.quiet
                    && mandatory.is_none()
                    && !matches!(event.kind, WarningKind::Proprietary(_))
                {
                    continue;
                }
                if match category {
                    Category::InitializerReference
                    | Category::UnreachableCatch
                    | Category::RestrictedType
                    | Category::Parser
                    | Category::InexactVarargs
                    | Category::Uncategorized => true,
                    Category::Removal | Category::Unchecked | Category::Preview => true,
                    Category::DepAnn => self.enabled(category, classes.source_level >= 9),
                    _ => self.enabled(
                        category,
                        matches!(category, Category::Strictfp | Category::Synchronization),
                    ),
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
                    let previous_round = matches!(&event.kind, WarningKind::Deprecated(usage) if usage.processing_order.is_some());
                    if previous_round
                        || category == Category::ThisEscape
                        || seen.insert((
                            i,
                            event.offset,
                            match event.kind {
                                WarningKind::IdentityExpected { order, .. } => order,
                                _ => 0,
                            },
                            matches!(&event.kind, WarningKind::Deprecated(d) if d.annotation_scan)
                                || matches!(
                                    event.kind,
                                    WarningKind::PrimitivePattern {
                                        conversion: true,
                                        ..
                                    }
                                ),
                            message.clone(),
                        ))
                    {
                        let key = self
                            .expected
                            .active()
                            .then(|| event.kind.message(classes, true))
                            .flatten()
                            .and_then(|msg| {
                                crate::diagnostics::keys::Message::raw_key(&msg)
                                    .map(Box::<str>::from)
                            });
                        let visible = scheduled || self.warning_count < self.warning_limit.0;
                        if let Some((k, _)) = mandatory {
                            if !visible
                                || listener_limits && self.warning_count >= self.warning_limit.0
                            {
                                deferred[k].insert(i);
                                continue;
                            }
                            reported[k].insert(i);
                        }
                        if !scheduled {
                            self.expected.report(key.as_deref());
                        }
                        attr_warned |= !flow;
                        self.warning_count += 1;
                        if !visible {
                            continue;
                        }
                        let (file, anchor, sequence) = attribution.key(i, pos, flow);
                        if matches!(
                            event.kind,
                            WarningKind::FunctionalThrows { .. } | WarningKind::RawCall { .. }
                        ) {
                            result.before_errors.insert((file, anchor));
                        }
                        let (line, col) = texts[i].position(event.offset);
                        let warnings = if scheduled
                            && category == Category::ThisEscape
                            && classes.stop.warning_phase == crate::phases::Phase::Warn
                        {
                            &mut result.warn_warnings
                        } else if flow && scheduled {
                            &mut result.flow_warnings
                        } else {
                            &mut result.warnings
                        };
                        warnings.push((
                            file,
                            anchor,
                            crate::diagnostics::keys::Message {
                                key,
                                source_feature: None,
                                attribution_order: if sequence != usize::MAX {
                                    Some((sequence, pos))
                                } else if matches!(event.kind, WarningKind::PrimitivePattern { .. })
                                {
                                    Some((usize::MAX - 1, event.offset))
                                } else {
                                    None
                                },
                                text: if let Some(layout) = self.layout.as_ref().filter(|_| !raw) {
                                    layout.format(Some((path, &texts[i], event.offset)), &message)
                                } else {
                                    format!("{}:{line}:{col}: {message}", name.to_string_lossy())
                                },
                            },
                        ));
                    }
                }
            }
        }
        for (k, (key, label, option, enabled)) in [
            (
                "deprecated",
                "a deprecated API",
                "deprecation",
                self.enabled(Category::Deprecation, false),
            ),
            (
                "removal",
                "a deprecated API that is marked for removal",
                "removal",
                removal,
            ),
            (
                "unchecked",
                "unchecked or unsafe operations",
                "unchecked",
                self.enabled(Category::Unchecked, false),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let Some(&first) = deferred[k].first() else {
                continue;
            };
            let multiple = deferred[k].len() > 1;
            let additional = enabled && (multiple || reported[k].contains(&first));
            let suffix = if additional { ".additional" } else { "" };
            if self.expected.active() {
                let subject = if multiple { "plural" } else { "filename" };
                self.expected
                    .report(Some(&format!("compiler.note.{key}.{subject}{suffix}")));
            }
            let note = if raw {
                if multiple {
                    format!("- compiler.note.{key}.plural{suffix}")
                } else {
                    format!(
                        "- compiler.note.{key}.filename{suffix}: {}",
                        paths[first]
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    )
                }
            } else {
                let subject = if multiple {
                    "Some input files".into()
                } else {
                    paths[first].display().to_string()
                };
                let verb = match (k, multiple, additional) {
                    (2, false, true) => "has additional",
                    (2, true, true) => "additionally use",
                    (2, false, false) => "uses",
                    (2, true, false) => "use",
                    (_, false, false) => "uses or overrides",
                    (_, true, false) => "use or override",
                    (_, false, true) => "has additional uses or overrides of",
                    (_, true, true) => "additionally use or override",
                };
                format!("Note: {subject} {verb} {label}.")
            };
            result.notes.push(note);
            if !enabled {
                if self.expected.active() {
                    self.expected
                        .report(Some(&format!("compiler.note.{key}.recompile")));
                }
                result.notes.push(if raw {
                    format!("- compiler.note.{key}.recompile")
                } else {
                    format!("Note: Recompile with -Xlint:{option} for details.")
                });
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

/// javac's `-XDfind=` analyzers.
#[derive(Clone, Copy, Default)]
pub struct Analyzers {
    pub lambda: bool,
    pub diamond: bool,
    pub local: bool,
}

impl Analyzers {
    pub fn set(&mut self, kinds: &str) {
        for kind in kinds.split(',').map(str::trim) {
            let (enable, name) = match kind.strip_prefix('-') {
                Some(name) => (false, name),
                None => (true, kind),
            };
            match name {
                "all" => (self.lambda, self.diamond, self.local) = (enable, enable, enable),
                "none" => *self = Self::default(),
                "lambda" => self.lambda = enable,
                "diamond" => self.diamond = enable,
                "local" => self.local = enable,
                _ => {}
            }
        }
    }

    pub fn any(self) -> bool {
        self.lambda || self.diamond || self.local
    }
}
