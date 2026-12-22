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
use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
use crate::classpath::Classes;
use crate::diagnostics::TypePrinter;
use crate::hash::HashSet;
use crate::messages::frag;
use crate::syntax::Type;
use crate::syntax::unicode::Translated;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;

/// Merge module and ordinary source deprecations into one note per category.
pub(crate) struct ModuleNotes {
    pub path: PathBuf,
    pub deferred: [bool; 2],
    pub reported: [bool; 2],
}

/// Files with deprecation, removal and unchecked warnings, like javac's `MandatoryWarningHandler`.
#[derive(Default)]
pub(crate) struct Mandatory {
    deferred: [BTreeSet<PathBuf>; 3],
    reported: [HashSet<PathBuf>; 3],
}

impl Mandatory {
    /// Whether to print a warning of category `k`. Otherwise a note covers it.
    pub fn report(&mut self, k: usize, path: &std::path::Path, visible: bool) -> bool {
        if visible {
            if !self.reported[k].contains(path) {
                self.reported[k].insert(path.to_owned());
            }
        } else if !self.deferred[k].contains(path) {
            self.deferred[k].insert(path.to_owned());
        }
        visible
    }

    pub fn append(&mut self, other: Self) {
        for (to, from) in self.deferred.iter_mut().zip(other.deferred) {
            to.extend(from);
        }
        for (to, from) in self.reported.iter_mut().zip(other.reported) {
            to.extend(from);
        }
    }
}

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
    /// An error javac reports between Enter and attribution, until it is printed. The caller
    /// counts it.
    pub after_enter: Option<String>,
    pub warning_count: usize,
    pub error_count: usize,
    /// Gets the counts of one module in a batch, which prints the total.
    pub batch_counts: Option<std::rc::Rc<std::cell::Cell<(usize, usize)>>>,
}

/// A warning: `key: args` when `raw`, else `warning: [category] text`.
pub(crate) fn warn(
    raw: bool,
    category: Option<&str>,
    key: &str,
    args: &[&dyn std::fmt::Display],
) -> String {
    if raw {
        return crate::messages::diagnostic(true, key, args);
    }
    let text = crate::messages::message(key, args);
    match category {
        Some(category) => format!("warning: [{category}] {text}"),
        None => format!("warning: {text}"),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ParseWarning {
    Underscore,
    RestrictedType(&'static str),
    YieldInvocation,
    YieldReference,
}

impl ParseWarning {
    pub(crate) fn message(self, raw: bool) -> String {
        match self {
            Self::Underscore => warn(raw, None, "compiler.warn.underscore.as.identifier", &[]),
            Self::RestrictedType(name) => {
                let (key, release) = match name {
                    "var" => ("compiler.warn.restricted.type.not.allowed", 10),
                    "yield" => ("compiler.warn.restricted.type.not.allowed", 14),
                    "record" => ("compiler.warn.restricted.type.not.allowed.preview", 14),
                    _ => ("compiler.warn.restricted.type.not.allowed.preview", 15),
                };
                warn(raw, None, key, &[&name, &release])
            }
            Self::YieldInvocation => warn(raw, None, "compiler.warn.invalid.yield", &[]),
            Self::YieldReference => warn(
                raw,
                None,
                "compiler.warn.illegal.ref.to.restricted.type",
                &[&"yield"],
            ),
        }
    }
}

pub(crate) struct Warning {
    pub offset: usize,
    pub kind: WarningKind,
}

/// What reporting needs from an unchecked warning: its text without raw diagnostics, its order,
/// its lint scope and whether it is reported before errors.
pub(crate) struct RenderedUnchecked {
    pub text: String,
    pub order: (usize, usize, usize),
    pub scope: usize,
    pub before_errors: bool,
}

impl Warning {
    /// Prints an unchecked warning for a forked child to send. Forked builds never print raw
    /// diagnostics.
    pub(crate) fn render_unchecked(&self, classes: &Classes<'_>) -> Option<RenderedUnchecked> {
        let scope = match &self.kind {
            WarningKind::Varargs(_, scope, _) => *scope,
            WarningKind::Cast(..)
            | WarningKind::Assignment(..)
            | WarningKind::Array(..)
            | WarningKind::RawCall { .. }
            | WarningKind::UncheckedCall { .. }
            | WarningKind::RawField { .. } => self.offset,
            _ => return None,
        };
        Some(RenderedUnchecked {
            text: self.kind.message(classes, false)?,
            order: self.order(),
            scope,
            before_errors: matches!(self.kind, WarningKind::RawCall { .. }),
        })
    }

    /// Whether javac's flow analysis reports the warning.
    fn is_flow(&self) -> bool {
        matches!(
            self.kind,
            WarningKind::Fallthrough
                | WarningKind::ThisEscape { .. }
                | WarningKind::AbruptFinally
                | WarningKind::UnusedResource(..)
        )
    }

    /// Whether only a phase schedule puts the warning in javac's order.
    pub fn needs_schedule(&self) -> bool {
        self.is_flow() || matches!(self.kind, WarningKind::AuxiliaryClass(.., true))
    }

    fn scheduled_order(
        &self,
        source: &SourceWarnings,
        classes: &Classes<'_>,
    ) -> (usize, bool, (usize, bool, usize, usize, usize)) {
        let flow = self.is_flow();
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
    pub(crate) fn order(&self) -> (usize, usize, usize) {
        match &self.kind {
            WarningKind::Unchecked(rendered) => rendered.order,
            WarningKind::Deprecated(usage) => usage.order.unwrap_or((self.offset, self.offset, 0)),
            WarningKind::Proprietary(usage) => usage.order.unwrap_or((self.offset, self.offset, 0)),
            WarningKind::DanglingDocComment(scope) => (*scope, 0, 0),
            WarningKind::RestrictedMethod { order, .. }
            | WarningKind::IdentityExpected { order, .. }
            | WarningKind::PrimitivePattern { order, .. } => (*order, self.offset, 0),
            WarningKind::MissingDeprecatedAnnotation(end) => (*end, self.offset, 0),
            WarningKind::Serial(w) => (w.class_end, w.member, 0),
            WarningKind::ThisEscape { order, .. } => (usize::MAX, *order, 0),
            WarningKind::UnusedResource(_, site) => (site.body_end, self.offset, 0),
            WarningKind::RawCall { order, .. } | WarningKind::InexactVarargs(_, order, _) => {
                (*order, *order, 0)
            }
            WarningKind::Assignment(_, _, end, _)
            | WarningKind::Array(_, end, _)
            | WarningKind::UncheckedCall { end, .. } => (*end, *end, 0),
            WarningKind::Cast(_, _, end, _) | WarningKind::RedundantCast(_, end, _) => {
                (*end, usize::MAX - self.offset, 0)
            }
            WarningKind::Overload { class, .. } => (*class, *class, 0),
            WarningKind::EqualsWithoutHash { end, .. } => (*end, self.offset, 0),
            WarningKind::Override { order, .. } => *order,
            _ => (self.offset, self.offset, 0),
        }
    }
}

pub(crate) enum WarningKind {
    Proprietary(api::Proprietary),
    /// An unchecked warning printed by a forked child, which sends it to the parent as text.
    Unchecked(Box<RenderedUnchecked>),
    ProcessorMessage(bool, crate::diagnostics::keys::Message),
    UnusedResource(String, ResourceSite),
    ExplicitClose,
    InterruptedClose(Type, usize),
    DanglingDocComment(usize),
    /// A class with only a default constructor, in a package that a module exports.
    MissingConstructor { class: String, module: String },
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
    /// The class, its file and whether the use is outside bodies.
    AuxiliaryClass(String, String, bool),
    Deprecated(api::Deprecation),
    RestrictedMethod {
        owner: String,
        method: usize,
        order: usize,
    },
    /// A reflective preview API as printed, or with the flag the binary name of a class.
    ReflectivePreview(String, bool),
    PreviewApi(String, bool),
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
    InexactVarargs(Type, usize, TypeScope),
    Overload {
        class: usize,
        methods: [(String, String); 2],
        clauses: String,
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
        order: (usize, usize, usize),
        scope: usize,
        varargs: bool,
        diagnostic: String,
        description: String,
    },
    YieldReference,
    ExtraneousSemicolon,
    Strictfp,
    MissingDeprecatedAnnotation(usize),
    RawType(String, Vec<RawAnnotation>),
    Cast(Type, Type, usize, TypeScope),
    RedundantCast(Type, usize, TypeScope),
    Assignment(Type, Type, usize, TypeScope),
    /// Element type and the offset whose lint scope applies (javac checks the method's).
    Varargs(Type, usize, TypeScope),
    Array(Type, usize, TypeScope),
    UnsafeVarargsUse(String),
    /// Static member selected through an expression, with its `kindname` and owner (`None` for an
    /// anonymous class).
    StaticByExpression(&'static str, Option<String>),
    RedundantSafeVarargs(Type),
    /// `RedundantSafeVarargs` with the printed type, as a forked child sends it.
    PrintedSafeVarargs(String),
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
        declaration: Option<MethodIndex>,
        /// A constructor reference adds the parameters of its class.
        class_parameters: bool,
    },
    UncheckedCall {
        end: usize,
        declaration: Option<std::rc::Rc<WarningScopes>>,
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
    /// Locals and their members are resolved during attribution of the enclosing body.
    pub in_body: bool,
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
            in_body: false,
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

/// Where javac's Validator visits raw types that it does not visit in source order.
pub(crate) type RawOrder = crate::hash::HashMap<usize, usize>;

/// Sizes of `SourceWarnings` state other than `events`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WarningNoise {
    identity_types: usize,
    serial_fields: usize,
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
    pub raw_order: RawOrder,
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
            preview_imports,
            expression_annotations,
            used_types,
            top_levels,
            deferred_type_uses,
            suppressed,
            pending,
            events: _,
            // Set by the parser. Bodies parsed later send it with their raw types.
            raw_order: _,
            compiler_level: _,
            check_identity: _,
            serial: _,
            rawtypes: _,
        } = self;
        WarningNoise {
            identity_types: identity_types.len(),
            serial_fields: serial_fields.len(),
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

    /// Whether parsing deferred bodies produced only raw types and type uses, reported via
    /// `body_type_events`.
    pub fn only_type_uses(&self) -> bool {
        [
            self.serial_fields.len(),
            self.preview_imports.len(),
            self.expression_annotations.len(),
            self.top_levels.len(),
            self.deferred_type_uses.len(),
            self.suppressed.len(),
            self.pending.len(),
        ]
        .iter()
        .all(|&len| len == 0)
            && self.events.iter().all(|w| {
                matches!(&w.kind, WarningKind::RawType(_, annotations) if annotations.is_empty())
            })
    }

    pub fn annotation_constant(&mut self, offset: usize, constant: crate::annotation::ConstantUse) {
        use crate::annotation::ConstantUse;
        let kind = match constant {
            ConstantUse::Preview(symbol) => WarningKind::ReflectivePreview(symbol, false),
            ConstantUse::Deprecated(usage) => WarningKind::Deprecated(usage),
        };
        self.events.push(Warning { offset, kind });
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
    MissingConstructor,
    Opens,
    RequiresTransitiveAutomatic,
    ThisEscape,
    Classfile,
}

/// Lint keys recognized by javac 21 for which ravac has no warnings.
const UNIMPLEMENTED: &[&str] = &[
    "exports",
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
            "missing-explicit-ctor" => Self::MissingConstructor,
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
            Self::Deprecation => "deprecation",
            Self::Removal => "removal",
            Self::Opens => "opens",
            Self::RequiresTransitiveAutomatic => "requires-transitive-automatic",
            _ => "module",
        }
    }
}

/// The method, field or class whose type variables a warning's types name.
pub(crate) type TypeScope = Option<std::rc::Rc<WarningScopes>>;

enum MemberIndex {
    Class,
    Method(usize),
    /// The method around this offset.
    Offset(usize),
}

pub(crate) struct MethodIndex(String, MemberIndex);

impl MethodIndex {
    pub(crate) fn new(owner: &crate::syntax::Class, method: &crate::syntax::Method) -> Option<Self> {
        let index = owner.methods.iter().position(|m| std::ptr::eq(m, method))?;
        Some(Self(owner.name.clone(), MemberIndex::Method(index)))
    }

    fn lookup<'a>(&self, classes: &'a Classes<'_>) -> Option<Declaration<'a>> {
        let owner = classes.find(&self.0).ok().flatten()?;
        let method = match self.1 {
            MemberIndex::Class => None,
            MemberIndex::Method(index) => Some(owner.methods.get(index)?),
            MemberIndex::Offset(at) => owner
                .methods
                .iter()
                .find(|m| m.source_span.as_ref().is_some_and(|s| s.start <= at && at <= s.name)),
        };
        Some(Declaration(owner, method))
    }
}

/// Formal parameters belong to the callee, actual arguments to the caller.
/// The invocation warning and the conversions of individual arguments share both.
pub(crate) struct WarningScopes {
    callee: MethodIndex,
    caller: Option<MethodIndex>,
}

struct WarningTypes<'a> {
    clauses: WhereClauses<'a>,
    callee: Declaration<'a>,
    caller: Option<Declaration<'a>>,
}

impl WarningScopes {
    /// The scope of code in `method`, which is not in `owner` for an initializer.
    pub(crate) fn body(owner: &crate::syntax::Class, method: &crate::syntax::Method) -> TypeScope {
        let scope = MethodIndex::new(owner, method)
            .unwrap_or_else(|| MethodIndex(owner.name.clone(), MemberIndex::Class));
        Some(std::rc::Rc::new(Self { callee: scope, caller: None }))
    }

    /// The scope of the declaration of the method of `owner` that has its name at `offset`.
    pub(crate) fn declaration(owner: &str, offset: usize) -> TypeScope {
        let scope = MethodIndex(owner.to_owned(), MemberIndex::Offset(offset));
        Some(std::rc::Rc::new(Self { callee: scope, caller: None }))
    }

    pub(crate) fn shared(
        owner: &crate::syntax::Class,
        method: &crate::syntax::Method,
        caller: &crate::syntax::Class,
        current: &crate::syntax::Method,
        actual: &[Type],
    ) -> Option<std::rc::Rc<Self>> {
        let callee = MethodIndex::new(owner, method)?;
        let caller = if actual.iter().any(|ty| ty.contains_variable(&|_| true)) {
            MethodIndex::new(caller, current)
        } else {
            None
        };
        Some(std::rc::Rc::new(Self { callee, caller }))
    }

    fn clauses<'a>(
        &self,
        classes: &'a Classes<'_>,
        formals: &[Type],
        actuals: &[Type],
        simplify: bool,
    ) -> Option<WarningTypes<'a>> {
        let callee = self.callee.lookup(classes)?;
        let caller = self.caller.as_ref().and_then(|m| m.lookup(classes));
        let mut clauses = WhereClauses::default();
        clauses.simple_names = simplify;
        for ty in formals {
            clauses.visit(classes, ty, callee);
        }
        for ty in actuals {
            clauses.visit(classes, ty, caller.unwrap_or(callee));
        }
        Some(WarningTypes { clauses, callee, caller })
    }
}

impl WarningKind {
    /// The classes of the message's arguments, as javac's rich formatter collects them.
    pub(crate) fn names(&self, classes: &Classes<'_>) -> crate::diagnostics::names::SimpleNames {
        let mut names = crate::diagnostics::names::SimpleNames::new(true);
        match self {
            Self::InterruptedClose(ty, _)
            | Self::RedundantCast(ty, ..)
            | Self::InexactVarargs(ty, ..)
            | Self::RedundantSafeVarargs(ty)
            | Self::Array(ty, ..)
            | Self::Varargs(ty, ..) => names.add(classes, ty),
            Self::Cast(source, target, ..) | Self::Assignment(source, target, ..) => {
                names.add(classes, source);
                names.add(classes, target);
            }
            Self::UnreachableCatch(types) => types.iter().for_each(|ty| names.add(classes, ty)),
            Self::RawCall { owner, params, .. } => {
                names.add_class(classes, owner);
                params.iter().for_each(|ty| names.add(classes, ty));
            }
            Self::UncheckedCall {
                formals,
                actuals,
                owner,
                ..
            } => {
                names.add_symbol(classes, owner);
                for ty in formals.iter().chain(actuals) {
                    names.add(classes, ty);
                }
            }
            _ => {}
        }
        names
    }

    fn message(&self, classes: &Classes<'_>, raw: bool) -> Option<String> {
        let basic = |category, key: &str| {
            Some(warn(
                raw,
                Some(category),
                &format!("compiler.warn.{key}"),
                &[],
            ))
        };
        // javac's rich formatter prints a class by its simple name unless the message has another
        // class of that name.
        let simplify = crate::diagnostics::names::simplified(classes, raw);
        let names = simplify.then(|| self.names(classes));
        let class_name = |binary: &str| match &names {
            Some(names) => names.display_symbol(classes, binary),
            None => classes.qualified_name(binary),
        };
        let mut printer = TypePrinter::new(classes);
        if let Some(names) = &names {
            printer = printer.names(names);
        }
        // javac names and explains the types in the order found, required.
        let scoped = |scope: &TypeScope, types: &[&Type], message: &dyn Fn(Vec<String>) -> String| {
            let printed = || {
                let mut printer = TypePrinter::new(classes);
                if let Some(names) = &names {
                    printer = printer.names(names);
                }
                message(types.iter().map(|ty| printer.print(ty)).collect())
            };
            let Some((callee, caller)) = scope.as_ref().filter(|_| !raw).and_then(|scope| {
                Some((scope.callee.lookup(classes)?, scope.caller.as_ref().and_then(|m| m.lookup(classes))))
            }) else {
                return printed();
            };
            let mut clauses = WhereClauses::default();
            clauses.simple_names = simplify;
            // An argument's type belongs to the caller, its parameter's to the callee.
            let last = types.len() - 1;
            let scoped: Vec<_> = types
                .iter()
                .enumerate()
                .map(|(i, ty)| (*ty, caller.filter(|_| i < last).unwrap_or(callee)))
                .collect();
            for (ty, scope) in &scoped {
                clauses.visit(classes, ty, *scope);
            }
            let mut printer = TypePrinter::new(classes).plain().qualified(!simplify);
            if let Some(names) = &names {
                printer = printer.names(names);
            }
            let labeled: Vec<_> =
                scoped.iter().map(|(ty, scope)| clauses.caller_type(classes, ty, *scope)).collect();
            let mut text = message(labeled.iter().map(|ty| printer.print(ty)).collect());
            text.push_str(&clauses.render_plain_in(classes, Some(caller.unwrap_or(callee))));
            text
        };
        let (source, target, scope, key) = match self {
            Self::UncheckedNote(_) => return None,
            Self::Unchecked(rendered) => return Some(rendered.text.clone()),
            Self::Proprietary(name) => {
                // javac's rich formatter prints a class symbol by its simple name.
                let name = if simplify { crate::diagnostics::names::simple(&name.name) } else { &name.name };
                return Some(warn(raw, None, "compiler.warn.sun.proprietary", &[&name]));
            }
            Self::ProcessorMessage(_, message) => return Some(message.text.clone()),
            Self::PrimitivePattern { .. } => {
                let feature = frag!(raw, "compiler.misc.feature.primitive.patterns");
                return Some(warn(
                    raw,
                    Some("preview"),
                    "compiler.warn.preview.feature.use.plural",
                    &[&feature],
                ));
            }
            Self::RestrictedMethod { owner, method, .. } => {
                let owner = classes.get(owner).ok()?;
                let method = owner.methods.get(*method)?;
                return Some(api::restricted_message(classes, owner, method, raw));
            }
            Self::PreviewApi(symbol, class) => {
                let symbol = if *class { &class_name(symbol) } else { symbol };
                return Some(warn(raw, Some("preview"), "compiler.warn.is.preview", &[&symbol]));
            }
            Self::ReflectivePreview(symbol, class) => {
                let symbol = if *class {
                    &class_name(symbol)
                } else {
                    symbol
                };
                return Some(preview::reflective_message(symbol, raw));
            }
            Self::IdentityExpected { .. } => {
                return basic(
                    "identity",
                    "attempt.to.use.value.based.where.identity.expected",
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
                );
            }
            Self::ExplicitClose => {
                return basic("try", "try.explicit.close.call");
            }
            Self::UnusedResource(name, _) => {
                return Some(warn(
                    raw,
                    Some("try"),
                    "compiler.warn.try.resource.not.referenced",
                    &[&name],
                ));
            }
            Self::InterruptedClose(ty, _) => {
                let name = printer.print(ty);
                return Some(warn(
                    raw,
                    Some("try"),
                    "compiler.warn.try.resource.throws.interrupted.exc",
                    &[&name],
                ));
            }
            Self::SerializableAccess(scope, member) => return Some(scope.message(member, raw)),
            Self::ThisEscape { location, .. } => {
                return if *location {
                    basic("this-escape", "possible.this.escape.location")
                } else {
                    basic("this-escape", "possible.this.escape")
                };
            }
            Self::EmptyIf => return basic("empty", "empty.if"),
            Self::PotentialLambda => {
                return Some(warn(raw, None, "compiler.warn.potential.lambda.found", &[]));
            }
            Self::RedundantDiamond => {
                return Some(warn(raw, None, "compiler.warn.diamond.redundant.args", &[]));
            }
            Self::RedundantLocalType => {
                return Some(warn(raw, None, "compiler.warn.local.redundant.type", &[]));
            }
            Self::Fallthrough => {
                return basic("fallthrough", "possible.fall-through.into.case");
            }
            Self::AbruptFinally => {
                return basic("finally", "finally.cannot.complete");
            }
            Self::DivisionByZero => return basic("divzero", "div.zero"),
            Self::Deprecated(usage) => return usage.message(classes, raw),
            Self::IneffectiveDeprecated(kind) => {
                return Some(warn(
                    raw,
                    Some("deprecation"),
                    "compiler.warn.deprecated.annotation.has.no.effect",
                    &[&crate::messages::kind(raw, kind)],
                ));
            }
            Self::InitializerReference(kind, field) => {
                return Some(warn(
                    raw,
                    None,
                    &format!("compiler.warn.{}", kind.key()),
                    &[field],
                ));
            }
            Self::MissingConstructor { class, module } => {
                let package = class.rsplit_once('/').map_or("", |(p, _)| p).replace('/', ".");
                let name = match raw {
                    true => classes.qualified_name(class),
                    false => printer.class_name(class),
                };
                return Some(warn(
                    raw,
                    Some("missing-explicit-ctor"),
                    "compiler.warn.missing-explicit-ctor",
                    &[&name, &package, module],
                ));
            }
            Self::DanglingDocComment(_) => {
                return Some(warn(
                    raw,
                    Some("dangling-doc-comments"),
                    "compiler.warn.dangling.doc.comment",
                    &[],
                ));
            }
            Self::MissingDeprecatedAnnotation(_) => {
                return Some(warn(
                    raw,
                    Some("dep-ann"),
                    "compiler.warn.missing.deprecated.annotation",
                    &[],
                ));
            }
            Self::EqualsWithoutHash {
                owner, anonymous, ..
            } => {
                let owner = if *anonymous {
                    let name = owner.replace('/', ".");
                    crate::messages::diag!(raw, "compiler.misc.anonymous.class", name)
                } else {
                    class_name(owner)
                };
                return Some(warn(
                    raw,
                    Some("overrides"),
                    "compiler.warn.override.equals.but.not.hashcode",
                    &[&owner],
                ));
            }
            Self::RedundantCast(ty, _, scope) => {
                return Some(scoped(scope, &[ty], &|types| {
                    warn(raw, Some("cast"), "compiler.warn.redundant.cast", &[&types[0]])
                }));
            }
            Self::Serial(warning) => return Some(warning.message(raw)),
            Self::UnreachableCatch(types) => {
                let names = printer.print_types(types);
                let suffix = if types.len() > 1 { ".1" } else { "" };
                return Some(warn(
                    raw,
                    None,
                    &format!("compiler.warn.unreachable.catch{suffix}"),
                    &[&names],
                ));
            }
            Self::FunctionalThrows {
                diagnostic,
                description,
            }
            | Self::Override {
                diagnostic,
                description,
                ..
            } => {
                return Some(if raw { diagnostic } else { description }.clone());
            }
            Self::RawType(name, annotations) => {
                return rawtypes::message(classes, name, annotations, raw);
            }
            Self::Overload {
                methods: [(a, owner_a), (b, owner_b)],
                clauses,
                ..
            } => {
                let key = "compiler.warn.potentially.ambiguous.overload";
                let text = warn(raw, Some("overloads"), key, &[&a, &owner_a, &b, &owner_b]);
                return Some(text + clauses);
            }
            Self::YieldReference => return Some(ParseWarning::YieldReference.message(raw).into()),
            Self::ExtraneousSemicolon => {
                return Some(warn(raw, None, "compiler.warn.extraneous.semicolon", &[]));
            }
            Self::Strictfp => {
                return Some(warn(raw, Some("strictfp"), "compiler.warn.strictfp", &[]));
            }
            Self::AuxiliaryClass(class, file, _) => {
                let file = if raw {
                    file.rsplit_once('/').map_or(file.as_str(), |(_, f)| f)
                } else {
                    file
                };
                return Some(warn(
                    raw,
                    (classes.compiler_level >= 25).then_some("auxiliaryclass"),
                    "compiler.warn.auxiliary.class.accessed.from.outside.of.its.source.file",
                    &[&class_name(class), &file],
                ));
            }
            Self::LossyConversion(from, to) => {
                let (from, to) = (printer.print(from), printer.print(to));
                return Some(warn(
                    raw,
                    Some("lossy-conversions"),
                    "compiler.warn.possible.loss.of.precision",
                    &[&from, &to],
                ));
            }
            Self::InexactVarargs(ty, _, scope) => {
                return Some(scoped(scope, &[ty], &|types| {
                    let array = format!("{}[]", types[0]);
                    warn(raw, None, "compiler.warn.inexact.non-varargs.call", &[&types[0], &array])
                }));
            }
            Self::UnsafeVarargsUse(name) => {
                return Some(warn(
                    raw,
                    Some("varargs"),
                    "compiler.warn.varargs.unsafe.use.varargs.param",
                    &[&name],
                ));
            }
            Self::StaticByExpression(kind, owner) => {
                let owner = owner.as_deref().map(class_name);
                let kind = crate::messages::kind(raw, kind);
                return Some(match owner {
                    Some(owner) => warn(
                        raw,
                        Some("static"),
                        "compiler.warn.static.not.qualified.by.type",
                        &[&kind, &owner],
                    ),
                    None => warn(
                        raw,
                        Some("static"),
                        "compiler.warn.static.not.qualified.by.type2",
                        &[&kind],
                    ),
                });
            }
            Self::RedundantSafeVarargs(_) | Self::PrintedSafeVarargs(_) => {
                let ty = match self {
                    Self::RedundantSafeVarargs(ty) => printer.print(ty),
                    Self::PrintedSafeVarargs(ty) => ty.clone(),
                    _ => unreachable!(),
                };
                let annotation = if raw {
                    "java.lang.SafeVarargs"
                } else {
                    "SafeVarargs"
                };
                let reason = frag!(
                    raw,
                    "compiler.misc.varargs.trustme.on.reifiable.varargs",
                    ty
                );
                return Some(warn(
                    raw,
                    Some("varargs"),
                    "compiler.warn.varargs.redundant.trustme.anno",
                    &[&annotation, &reason],
                ));
            }
            Self::Array(ty, _, scope) => {
                let key = "compiler.warn.unchecked.generic.array.creation";
                return Some(scoped(scope, &[ty], &|types| {
                    warn(raw, Some("unchecked"), key, &[&types[0]])
                }));
            }
            Self::RawField { name, owner } => {
                let owner =
                    crate::diagnostics::names::SimpleNames::new(!raw).display(classes, owner);
                return Some(warn(
                    raw,
                    Some("unchecked"),
                    "compiler.warn.unchecked.assign.to.var",
                    &[&name, &owner],
                ));
            }
            Self::RawCall {
                name,
                owner,
                formals,
                params,
                varargs,
                declaration,
                class_parameters,
                ..
            } => {
                // The raw type is a type, which names an inner class after its outer class.
                let owner = match &names {
                    Some(names) => names.display(classes, owner),
                    None => classes.qualified_name(owner),
                };
                let name = if name == "<init>" {
                    owner.as_str()
                } else {
                    name
                };
                let mut where_clauses = String::new();
                let mut symbol = None;
                if !raw && let Some(scope) = declaration.as_ref().and_then(|d| d.lookup(classes)) {
                    let mut clauses = WhereClauses::default();
                    clauses.simple_names = simplify;
                    if *class_parameters {
                        clauses.formals(classes, Declaration(scope.0, None));
                    }
                    clauses.formals(classes, scope);
                    if let Some(method) = scope.1 {
                        clauses.signature(classes, method, scope);
                    }
                    where_clauses = clauses.render_plain(classes);
                    symbol = (!class_parameters).then(|| clauses.plain_symbol(classes, scope, name));
                }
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
                let method = symbol.unwrap_or_else(|| format!("{formals}{name}({params})"));
                let mut message = warn(
                    raw,
                    Some("unchecked"),
                    "compiler.warn.unchecked.call.mbr.of.raw.type",
                    &[&method, &owner],
                );
                message.push_str(&where_clauses);
                return Some(message);
            }
            Self::UncheckedCall {
                name,
                declaration,
                formals,
                actuals,
                owner,
                kind: owner_kind,
                ..
            } => {
                let mut suffix = String::new();
                let mut formals = formals.as_slice();
                let mut actuals = actuals.as_slice();
                let (left, right);
                if !raw {
                    printer = printer.plain();
                    if let Some(WarningTypes { clauses, callee, caller }) = declaration.as_ref()
                        .and_then(|d| d.clauses(classes, formals, actuals, simplify))
                    {
                        suffix = clauses.render_plain_in(classes, caller);
                        if let Some(caller) = caller {
                            left = formals.iter().map(|t| clauses.caller_type(classes, t, callee)).collect::<Vec<_>>();
                            right = actuals.iter().map(|t| clauses.caller_type(classes, t, caller)).collect::<Vec<_>>();
                            formals = &left;
                            actuals = &right;
                        }
                    }
                }
                let [formals, actuals] = [formals, actuals].map(|types| {
                    if types.is_empty() {
                        return crate::messages::diag!(raw, "compiler.misc.no.args").into();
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
                let owner = if anonymous {
                    crate::diagnostics::anonymous_class_name(owner, raw)
                } else {
                    class_name(owner)
                };
                let mut message = warn(
                    raw,
                    Some("unchecked"),
                    "compiler.warn.unchecked.meth.invocation.applied",
                    &[
                        &crate::messages::kind(raw, kind),
                        &name,
                        &formals,
                        &actuals,
                        &crate::messages::kind(raw, owner_kind),
                        &owner,
                    ],
                );
                message.push_str(&suffix);
                return Some(message);
            }
            Self::Varargs(ty, _, scope) => {
                let key = "compiler.warn.unchecked.varargs.non.reifiable.type";
                return Some(scoped(scope, &[ty], &|types| {
                    warn(raw, Some("unchecked"), key, &[&types[0]])
                }));
            }
            Self::Cast(source, target, _, scope) => (source, target, scope, "unchecked.cast.to.type"),
            Self::Assignment(source, target, _, scope) => (source, target, scope, "unchecked.assign"),
        };
        Some(scoped(scope, &[source, target], &|types| {
            let reason = frag!(raw, &format!("compiler.misc.{key}"));
            warn(raw, Some("unchecked"), "compiler.warn.prob.found.req", &[&reason, &types[0], &types[1]])
        }))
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
    /// Warnings that a schedule reports before attribution.
    pub entered: Vec<Located>,
    /// Whether some of `warnings` need a schedule for javac's order.
    pub needs_schedule: bool,
    pub mandatory: Mandatory,
}

impl Lint {
    pub fn unpositioned(&self, text: &str, raw: bool) -> String {
        let rendered;
        let (text, raw) = if raw && crate::console::rich() {
            rendered = crate::diagnostics::plain::render(text);
            (rendered.as_str(), false)
        } else {
            (text, raw)
        };
        if let Some(layout) = self.layout.as_ref().filter(|_| !raw) {
            layout.format(None, text)
        } else {
            text.into()
        }
    }

    /// Prints `after_enter`, which follows `shown` errors.
    pub fn report_after_enter(&mut self, shown: usize) {
        if let Some(error) = self.after_enter.take().filter(|_| shown < self.error_limit.0) {
            diagnosticln!("{error}");
        }
    }

    /// Warning from javac's Enter phase, outside lint. Like preview warnings, it precedes errors.
    pub fn enter_warning(&mut self, message: String) {
        if !self.quiet && self.warning_count < self.warning_limit.0 {
            self.preview.warnings.push(message);
            self.warning_count += 1;
        }
    }

    /// Reports proprietary classes in imports. javac resolves imports during Enter, before it
    /// attributes any class. `entered` holds the Enter errors so far and `deferred` the positions
    /// of import errors javac reports after it resolves the file's imports.
    pub fn import_warnings(
        &mut self,
        sources: &mut [SourceWarnings],
        classes: &Classes<'_>,
        raw: bool,
        entered: &[Located],
        deferred: &HashSet<(usize, usize)>,
        located: impl Fn(usize, usize, String) -> Located,
    ) {
        // Imports are checked after parsing, including when attribution
        // continues past a recoverable parse error.
        let floor = self.preview.imports.last().map_or(0, |(i, _)| *i);
        let (start, end) = self.preview.completion_errors;
        let end = end.min(entered.len());
        let start = start.min(end);
        for (file, source) in sources.iter_mut().enumerate() {
            source.check_imports(classes);
            let SourceWarnings {
                events, top_levels, ..
            } = source;
            let mut imports: Vec<_> = events
                .extract_if(.., |e| {
                    matches!(e.kind, WarningKind::Proprietary(_))
                        && !top_levels.iter().any(|(_, span)| span.contains(&e.offset))
                })
                .collect();
            imports.sort_by_key(|e| e.offset);
            for event in imports {
                let slot = entered[start..end]
                    .iter()
                    .position(|d| {
                        (d.0, d.1) > (file, event.offset)
                            || d.0 == file && deferred.contains(&(d.0, d.1))
                    })
                    .map_or(end, |i| start + i);
                let Some(message) = event.kind.message(classes, raw) else {
                    continue;
                };
                self.expected.report(Some("compiler.warn.sun.proprietary"));
                if self.warning_count < self.warning_limit.0 {
                    self.preview
                        .imports
                        .push((slot.max(floor), located(file, event.offset, message).2.text));
                }
                self.warning_count += 1;
            }
        }
    }

    pub fn print_counts(&self) {
        if let Some(batch) = &self.batch_counts {
            batch.set((self.error_count, self.warning_count));
            return;
        }
        self.error_limit.report_count(self.error_count, "error");
        self.warning_limit
            .report_count(self.warning_count, "warning");
        self.error_limit
            .report_truncation(self.error_count, "error");
        self.warning_limit
            .report_truncation(self.warning_count, "warning");
    }

    /// Whether warnings can depend on the order classes load in, which deferred bodies change.
    /// Such builds restart without deferral, and without the classes already loaded, when
    /// `Classes::load_order_matters`.
    pub fn keeps_load_order(&self) -> bool {
        self.enabled(Category::Rawtypes, false)
            || self.enabled(Category::Classfile, false)
            || self.enabled(Category::ThisEscape, false)
            || self.enabled(Category::DanglingDocComments, false)
    }

    pub fn enabled(&self, category: Category, default: bool) -> bool {
        self.category_enabled(category, default && !self.quiet)
    }

    pub(crate) fn removal_enabled(&self, compiler_level: u8) -> bool {
        self.category_enabled(Category::Removal, compiler_level >= 25 || !self.quiet)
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
        first_error: Option<(usize, usize)>,
        module: Option<&ModuleNotes>,
    ) -> Report {
        let raw = raw && !crate::console::rich();
        let removal = self.removal_enabled(classes.compiler_level);
        let mut result = Report::default();
        if let Some(notes) = module {
            for k in 0..2 {
                if notes.deferred[k] {
                    result.mandatory.report(k, &notes.path, false);
                }
                if notes.reported[k] {
                    result.mandatory.report(k, &notes.path, true);
                }
            }
        }
        let mut seen = HashSet::default();
        let mut attr_warned = false;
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
        let multiple = events.len() > 1;
        // Parsing records possible raw uses before all source declarations
        // are available. Discard known non-generic uses before sorting.
        events.retain(|(_, event)| {
            let WarningKind::RawType(name, annotations) = &event.kind else { return true; };
            !annotations.is_empty() || classes.source_class(name).is_none_or(|c| {
                c.signature.as_deref().is_some_and(|s| s.starts_with('<'))
                    || c.member_name.is_some() && c.outer_instance().is_some()
            })
        });
        let attribution = attribution.unwrap_or_else(|| {
            if multiple && !events.is_empty() {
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
                        classes.entered_with_errors
                            || self.werror && attr_warned
                            || first_error.is_some_and(|error| error < (i, pos)),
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
                    WarningKind::ReflectivePreview(..)
                    | WarningKind::PreviewApi(..)
                    | WarningKind::PrimitivePattern { .. } => Category::Preview,
                    WarningKind::RestrictedMethod { .. } => Category::Restricted,
                    WarningKind::Deprecated(usage) if usage.removal => Category::Removal,
                    WarningKind::Deprecated(_) | WarningKind::IneffectiveDeprecated(_) => {
                        Category::Deprecation
                    }
                    WarningKind::InitializerReference(..) => Category::InitializerReference,
                    WarningKind::InexactVarargs(..) => Category::InexactVarargs,
                    WarningKind::UnreachableCatch(_) => Category::UnreachableCatch,
                    WarningKind::YieldReference => Category::RestrictedType,
                    WarningKind::ExtraneousSemicolon => Category::Parser,
                    WarningKind::Strictfp => Category::Strictfp,
                    WarningKind::DanglingDocComment(_) => Category::DanglingDocComments,
                    WarningKind::MissingConstructor { .. } => Category::MissingConstructor,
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
                    WarningKind::UnsafeVarargsUse(_)
                    | WarningKind::RedundantSafeVarargs(_)
                    | WarningKind::PrintedSafeVarargs(_) => Category::Varargs,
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
                    WarningKind::Varargs(_, scope, _) => *scope,
                    WarningKind::Unchecked(rendered) => rendered.scope,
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
                        WarningKind::PreviewApi(..) if classes.compiler_level >= 25 => {
                            // Resolve the local type before applying its own suppression.
                            let declaration = source.deferred_type_uses.iter()
                                .find(|d| d.in_body && d.contains(scope_offset));
                            source.suppressed.iter().any(|(span, kind)| {
                                *kind == category && span.contains(&scope_offset)
                                    && declaration.is_none_or(|d| {
                                        span.start != d.start as usize && span.start != d.anchor as usize
                                    })
                            })
                        }
                        _ => source.is_suppressed(category, scope_offset),
                    }
                {
                    continue;
                }
                if matches!(event.kind, WarningKind::PrimitivePattern { .. } | WarningKind::PreviewApi(..)) {
                    let verbose = self.enabled(Category::Preview, false);
                    let visible =
                        verbose && (scheduled || self.warning_count < self.warning_limit.0);
                    self.preview.record(&paths[i], visible, verbose);
                    if !visible {
                        continue;
                    }
                }
                if matches!(event.kind, WarningKind::ReflectivePreview(..))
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
                    result.mandatory.report(k, &paths[i], false);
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
                    // Two symbols can print alike by simple name. The raw text tells them apart.
                    let identity = (!raw)
                        .then(|| event.kind.message(classes, true))
                        .flatten()
                        .unwrap_or_else(|| message.clone());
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
                            identity,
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
                        if let Some((k, _)) = mandatory.filter(|_| !scheduled)
                            && !result.mandatory.report(k, &paths[i], visible)
                        {
                            continue;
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
                        ) || matches!(&event.kind, WarningKind::Unchecked(r) if r.before_errors)
                        {
                            result.before_errors.insert((file, anchor));
                        }
                        let (line, col) = texts[i].position(event.offset);
                        let warnings = if scheduled
                            && category == Category::ThisEscape
                            && classes.stop.warning_phase == crate::phases::Phase::Warn
                        {
                            &mut result.warn_warnings
                        } else if scheduled && matches!(event.kind, WarningKind::AuxiliaryClass(.., true)) {
                            &mut result.entered
                        } else if flow && scheduled {
                            &mut result.flow_warnings
                        } else {
                            &mut result.warnings
                        };
                        result.needs_schedule |= event.needs_schedule();
                        warnings.push((
                            file,
                            anchor,
                            crate::diagnostics::keys::Message {
                                key,
                                source_feature: None,
                                bad_class: None,
                                mandatory: mandatory.map(|(k, _)| k),
                                inferred: false,
                                attribution_order: if sequence != usize::MAX {
                                    Some((sequence, pos))
                                } else if matches!(event.kind, WarningKind::PrimitivePattern { .. })
                                {
                                    Some((usize::MAX - 1, event.offset))
                                } else if flow
                                    && !matches!(event.kind, WarningKind::ThisEscape { .. })
                                {
                                    let analyzer =
                                        1 + usize::from(matches!(event.kind, WarningKind::UnusedResource(..)));
                                    Some((analyzer, event.order().0))
                                } else {
                                    None
                                },
                                text: if matches!(&event.kind, WarningKind::Proprietary(p) if !p.positioned)
                                {
                                    if raw {
                                        format!("- {message}")
                                    } else {
                                        self.unpositioned(&message, false)
                                    }
                                } else if let Some(layout) =
                                    self.layout.as_ref().filter(|_| !raw)
                                {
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
        result
    }

    /// The notes that replace the deferred warnings.
    pub fn mandatory_notes(&self, warnings: &Mandatory, compiler_level: u8, raw: bool) -> Vec<String> {
        let removal = self.removal_enabled(compiler_level);
        let Mandatory { deferred, reported } = warnings;
        let mut notes = vec![];
        for (k, (key, enabled)) in [
            ("deprecated", self.enabled(Category::Deprecation, false)),
            ("removal", removal),
            ("unchecked", self.enabled(Category::Unchecked, false)),
        ]
        .into_iter()
        .enumerate()
        {
            let Some(path) = deferred[k].first() else {
                continue;
            };
            let multiple = deferred[k].len() > 1;
            let additional = enabled && (multiple || reported[k].contains(path));
            let suffix = if additional { ".additional" } else { "" };
            let subject = if multiple { "plural" } else { "filename" };
            if self.expected.active() {
                self.expected
                    .report(Some(&format!("compiler.note.{key}.{subject}{suffix}")));
            }
            let file = if raw {
                path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            } else {
                path.as_os_str().to_string_lossy()
            };
            let args: &[&dyn std::fmt::Display] = if multiple { &[] } else { &[&file] };
            let text = note(raw, &format!("compiler.note.{key}.{subject}{suffix}"), args);
            notes.push(text);
            if !enabled {
                if self.expected.active() {
                    self.expected
                        .report(Some(&format!("compiler.note.{key}.recompile")));
                }
                notes.push(note(raw, &format!("compiler.note.{key}.recompile"), &[]));
            }
        }
        notes
    }
}

pub(crate) fn warnings_error(raw: bool) -> String {
    if raw {
        "- compiler.err.warnings.and.werror".into()
    } else {
        crate::messages::prefixed(false, "error: ", "compiler.err.warnings.and.werror", &[])
    }
}

/// A note without position: `- key: args` when `raw`, else `Note: text`.
pub(crate) fn note(raw: bool, key: &str, args: &[&dyn std::fmt::Display]) -> String {
    if raw {
        format!("- {}", crate::messages::diagnostic(true, key, args))
    } else {
        crate::messages::prefixed(false, "Note: ", key, args)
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
