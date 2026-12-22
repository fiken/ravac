pub(crate) mod bounds;
pub(crate) mod keys;
pub(crate) mod layout;
pub(crate) mod names;
pub(crate) mod notes;
pub(crate) mod plain;
pub(crate) mod where_clauses;
use crate::classpath::Classes;
use crate::messages::{diag, frag, msg};
use crate::syntax::{CapturedType, Class, STATIC, Statement, Type};

pub(crate) fn member_access_message(name: &str, owner: &str, flags: u16, raw: bool) -> String {
    use crate::syntax::{PRIVATE, PROTECTED};
    let access = match flags & (PRIVATE | PROTECTED) {
        0 => None,
        PRIVATE => Some("private"),
        _ => Some("protected"),
    };
    match access {
        Some(access) => diag!(raw, "compiler.err.report.access", name, access, owner),
        None => diag!(raw, "compiler.err.not.def.public.cant.access", name, owner),
    }
}

pub(crate) fn anonymous_class_name(binary: &str, raw: bool) -> String {
    diag!(
        raw,
        "compiler.misc.anonymous.class",
        binary.replace('/', ".")
    )
}

#[derive(Clone, Copy)]
pub struct DiagnosticLimit(pub usize);

impl Default for DiagnosticLimit {
    fn default() -> Self {
        Self(100)
    }
}

impl DiagnosticLimit {
    pub fn parse(value: &str) -> Self {
        match value.parse::<i32>() {
            Ok(n) if n <= 0 => Self(usize::MAX),
            Ok(n) => Self(n as usize),
            Err(_) => Self::default(),
        }
    }

    pub fn report_count(self, total: usize, label: &str) {
        let shown = total.min(self.0);
        if shown > 0 {
            let key = if label == "warning" { "warn" } else { label };
            let plural = if shown == 1 { "" } else { ".plural" };
            if crate::options::env().platform_message_keys {
                diagnosticln!("compiler.misc.count.{key}{plural}");
            } else {
                diagnosticln!(
                    "{}",
                    crate::messages::text(&format!("compiler.misc.count.{key}{plural}"), &[&shown])
                );
            }
        }
    }

    pub fn report_truncation(self, total: usize, label: &str) {
        let shown = total.min(self.0);
        if shown < total {
            let key = if label == "warning" { "warn" } else { label };
            diagnosticln!(
                "{}",
                crate::messages::text(
                    &format!("compiler.misc.count.{key}.recompile"),
                    &[&shown, &total]
                )
            );
        }
    }
}

pub enum LexicalError {
    IllegalChar(String),
    IllegalDot,
    NonasciiDigit,
    IllegalEscape,
    EmptyChar,
    MultipleSurrogates,
    SpaceEscape(u8),
    UnclosedChar,
    CharLineEnd,
    UnclosedString,
    TextBlockOpen,
    UnclosedTextBlock,
    IllegalUnicodeEscape,
    UnclosedComment,
    Number(NumberError),
}

impl LexicalError {
    pub fn message(&self, raw: bool) -> String {
        let key = match self {
            Self::IllegalChar(ch) => return diag!(raw, "compiler.err.illegal.char", ch),
            Self::Number(error) => return error.message(raw),
            Self::IllegalDot => "illegal.dot",
            Self::NonasciiDigit => "illegal.nonascii.digit",
            Self::IllegalEscape => "illegal.esc.char",
            Self::EmptyChar => "empty.char.lit",
            Self::MultipleSurrogates => "illegal.char.literal.multiple.surrogates",
            Self::SpaceEscape(level) => {
                return DeclarationError::Feature("text.blocks", *level, 15).message(raw);
            }
            Self::UnclosedChar => "unclosed.char.lit",
            Self::CharLineEnd => "illegal.line.end.in.char.lit",
            Self::UnclosedString => "unclosed.str.lit",
            Self::TextBlockOpen => "illegal.text.block.open",
            Self::UnclosedTextBlock => "unclosed.text.block",
            Self::IllegalUnicodeEscape => "illegal.unicode.esc",
            Self::UnclosedComment => "unclosed.comment",
        };
        diag!(raw, &format!("compiler.err.{key}"))
    }
}

pub enum NumberError {
    Underscore,
    InvalidBinary,
    BinaryDigit,
    OctalDigit,
    InvalidHex,
    MalformedFloat,
    FloatOverflow,
    FloatUnderflow,
    IntegerRange(String),
}

impl NumberError {
    /// Whether javac's scanner reports the error, rather than its parser.
    pub fn lexical(&self) -> bool {
        matches!(
            self,
            Self::Underscore | Self::InvalidBinary | Self::InvalidHex | Self::MalformedFloat
        )
    }

    fn message(&self, raw: bool) -> String {
        let key = match self {
            Self::Underscore => "illegal.underscore",
            Self::BinaryDigit => "illegal.digit.in.binary.literal",
            Self::OctalDigit => "illegal.digit.in.octal.literal",
            Self::InvalidBinary => "invalid.binary.number",
            Self::InvalidHex => "invalid.hex.number",
            Self::MalformedFloat => "malformed.fp.lit",
            Self::FloatOverflow => "fp.number.too.large",
            Self::FloatUnderflow => "fp.number.too.small",
            Self::IntegerRange(value) => {
                return diag!(raw, "compiler.err.int.number.too.large", value);
            }
        };
        diag!(raw, &format!("compiler.err.{key}"))
    }
}

pub enum DeclarationError {
    TypeVariableDereference,
    ArrayTypeArguments,
    ArrayDiamond,
    /// Type parameter where javac requires a class.
    ClassRequired(String),
    InvalidSupertype(String),
    /// Wildcard as a direct type argument of a supertype.
    WildcardSupertype(String),
    ReferenceTypeRequired(String),
    Number(NumberError),
    MissingSemicolon,
    MissingImportDot,
    ParameterDelimiter,
    MissingType,
    VarargsNotLast,
    VarargsOldArray,
    RecordOldArray,
    RecordInstanceField,
    RecordComponentModifiers,
    RecordInstanceInitializer,
    NotStatement(usize),
    ParenthesizedQualifier,
    ConditionEnd,
    MissingIdentifier,
    MissingReturnType,
    BadFileName(String),
    MissingExpression,
    MissingAnnotationElementValue,
    /// Missing expression replaced with an error tree so attribution can continue.
    ErroneousExpression,
    InvalidYield,
    /// `T<>` in a type. Continue with its raw type.
    EmptyTypeArguments,
    MissingPatternType,
    MissingBindingName,
    /// Missing `:` or `->` after case labels. Continue parsing the group.
    CaseLabelEnd,
    ResourceVariableExpected,
    PlainTry,
    ArrayDimensions,
    GenericArray,
    StaticMemberOfParameterizedType,
    MissingMemberArguments,
    RawEnclosingType,
    SizedArrayInitializer,
    MissingArrayDimension,
    ConflictingModifiers(&'static str, &'static str),
    IllegalModifier(String),
    /// javac's parser-side `checkNoMods`.
    ModifierNotAllowed(String),
    RepeatedModifier,
    RecordPatternAnnotation,
    DefaultLabelNotAllowed,
    GuardNotAllowed,
    DotClassExpected,
    IllegalStartOfStatement,
    /// `case` or `default` outside a `switch`.
    OrphanedLabel(&'static str),
    SwitchCaseUnexpectedStatement,
    NativeBody,
    AbstractBody,
    StaticReceiver,
    StaticImportOwner,
    AnnotationMemberType,
    AnnotationParameters,
    AnnotationTypeParameters,
    AnnotationThrows,
    GenericAnnotation(String),
    AnnotationExtends,
    DefaultOutsideAnnotation,
    InterfaceMethodBody,
    AnnotatedClassLiteral,
    ThisAsIdentifier,
    WrongReceiver,
    VarargsAndReceiver,
    ArrayAndReceiver,
    RepeatedAnnotationTarget,
    LocalEnum,
    LocalInterface,
    LocalAnnotation,
    SealedLocalClass,
    Feature(&'static str, u8, u8),
    CyclicBound(String),
    /// `throws` after a compact constructor's name, rejected by javac's parser.
    CompactConstructorThrows(String),
    /// `permits` on a class or interface that is not sealed, rejected by javac's parser.
    PermitsWithoutSealed(&'static str),
    RepeatedInterface,
    BoundAfterVariable,
    InterfaceExpected,
    /// A primitive first bound of an intersection cast.
    ReferenceBoundRequired(String),
    VariableAsInterface(String),
    /// Tokens expected by javac as reported by `JavacParser.accept`.
    Expected(Vec<String>),
    PrematureEof,
    StatementNotExpected,
    ExpectedTopLevel(u8),
    ExpectedTypeOrMember,
    IllegalStartOfType,
    ElseWithoutIf,
    ExtraneousSemicolon,
    EnumGeneric,
    EnumConstantExpected,
    EnumConstantNotExpected,
    FinallyWithoutTry,
    CatchWithoutTry,
    /// Variable declaration where javac requires a statement, as in `if (b) int x;`.
    VariableNotAllowed,
    ClassNotAllowed,
    /// Method or lambda whose parameters are checked before the rest of the declaration.
    VoidParameter(usize),
    RestrictedType(String, RestrictedUse),
    LambdaParameters(&'static str),
    UnderscoreAsIdentifier(bool),
    UnderscoreNotVariable,
    UnderscoreBrackets,
    UnnamedPreviewDisabled,
    UnnamedClassPreview,
    /// Holds the compiler release.
    UnnamedClassPackage(u8),
    MissingUnnamedInitializer,
    KeywordAsIdentifier(&'static str),
}

/// Token as rendered in diagnostics by javac's `TokenKind.toString`.
fn token_name(token: &str, raw: bool) -> String {
    match token {
        "<identifier>" if raw => "token.identifier".into(),
        "<identifier>" => crate::messages::text("compiler.misc.token.identifier", &[]),
        "." | "," | ";" | "(" | ")" | "[" | "]" | "{" | "}" => format!("'{token}'"),
        _ => token.into(),
    }
}

/// Where javac rejects a restricted type name such as `var`.
#[derive(Clone, Copy)]
pub enum RestrictedUse {
    /// Type or type parameter name, with the release in which it became restricted.
    Declaration(u8),
    Here,
    Array,
    Compound,
}

impl DeclarationError {
    /// Errors after which javac can continue attribution if the stop policy permits.
    pub fn recoverable(&self) -> bool {
        matches!(
            self,
            Self::UnderscoreAsIdentifier(_)
                | Self::CompactConstructorThrows(_)
                | Self::PermitsWithoutSealed(_)
                | Self::ThisAsIdentifier
                | Self::UnderscoreNotVariable
                | Self::UnnamedPreviewDisabled
                | Self::MissingUnnamedInitializer
                | Self::UnderscoreBrackets
                | Self::MissingSemicolon
                | Self::StatementNotExpected
                | Self::ParameterDelimiter
                | Self::MissingType
                | Self::RecordInstanceField
                | Self::RecordComponentModifiers
                | Self::RecordInstanceInitializer
                | Self::NotStatement(_)
                | Self::InvalidYield
                | Self::RestrictedType(_, RestrictedUse::Here)
                | Self::DefaultLabelNotAllowed
                | Self::ErroneousExpression
                | Self::EmptyTypeArguments
                | Self::MissingPatternType
                | Self::ModifierNotAllowed(_)
                | Self::MissingBindingName
                | Self::ConditionEnd
                | Self::CaseLabelEnd
        ) || matches!(self, Self::RestrictedType(name, RestrictedUse::Declaration(_)) if name == "yield")
            || matches!(self, Self::Feature(feature, ..) if *feature != "records")
            || self.semantic()
    }

    /// Errors reported by javac's parser. javac then stops before `Check`, suppressing
    /// [`Self::semantic`].
    pub fn syntax(&self) -> bool {
        matches!(
            self,
            Self::UnderscoreAsIdentifier(_)
                | Self::ThisAsIdentifier
                | Self::UnderscoreNotVariable
                | Self::UnnamedPreviewDisabled
                | Self::UnnamedClassPreview
                | Self::UnnamedClassPackage(_)
                | Self::MissingUnnamedInitializer
                | Self::UnderscoreBrackets
                | Self::MissingSemicolon
                | Self::StatementNotExpected
                | Self::ParameterDelimiter
                | Self::MissingType
                | Self::InvalidYield
                | Self::MissingImportDot
                | Self::MissingIdentifier
                | Self::MissingReturnType
                | Self::MissingAnnotationElementValue
                | Self::MissingExpression
                | Self::RecordInstanceField
                | Self::RecordComponentModifiers
                | Self::RecordInstanceInitializer
                | Self::ErroneousExpression
                | Self::NotStatement(_)
                | Self::RepeatedModifier
                | Self::ModifierNotAllowed(_)
                | Self::Expected(_)
                | Self::PrematureEof
                | Self::ExpectedTopLevel(_)
                | Self::ExpectedTypeOrMember
                | Self::ArrayDiamond
                | Self::ArrayTypeArguments
                | Self::SizedArrayInitializer
                | Self::MissingArrayDimension
                | Self::IllegalStartOfType
                | Self::EmptyTypeArguments
                | Self::MissingPatternType
                | Self::MissingBindingName
                | Self::ConditionEnd
                | Self::CaseLabelEnd
                | Self::GuardNotAllowed
                | Self::DotClassExpected
                | Self::IllegalStartOfStatement
                | Self::OrphanedLabel(_)
                | Self::ElseWithoutIf
                | Self::FinallyWithoutTry
                | Self::CatchWithoutTry
                | Self::EnumConstantExpected
                | Self::EnumConstantNotExpected
                | Self::EnumGeneric
                | Self::ExtraneousSemicolon
                | Self::VariableNotAllowed
                | Self::ClassNotAllowed
                | Self::SwitchCaseUnexpectedStatement
                | Self::RestrictedType(..)
                | Self::LambdaParameters(_)
                | Self::KeywordAsIdentifier(_)
        )
    }

    pub fn annotation_member_check(&self) -> bool {
        matches!(
            self,
            Self::AnnotationMemberType | Self::AnnotationParameters | Self::AnnotationThrows
        )
    }

    /// Errors from javac's semantic checks.
    /// Errors of javac's `Check.Validator`, reported while attributing the declaration.
    pub fn validator(&self) -> bool {
        matches!(
            self,
            Self::RawEnclosingType
                | Self::MissingMemberArguments
                | Self::StaticMemberOfParameterizedType
        )
    }

    pub fn semantic(&self) -> bool {
        matches!(
            self,
            Self::GenericArray
                | Self::ClassRequired(_)
                | Self::InvalidSupertype(_)
                | Self::WildcardSupertype(_)
                | Self::CyclicBound(_)
                | Self::RepeatedInterface
                | Self::RawEnclosingType
                | Self::MissingMemberArguments
                | Self::IllegalModifier(_)
                | Self::ConflictingModifiers(..)
                | Self::LocalAnnotation
                | Self::VoidParameter(_)
                | Self::StaticReceiver
                | Self::StaticMemberOfParameterizedType
        ) || self.annotation_member_check()
    }

    pub fn message(&self, raw: bool) -> String {
        match (self, raw) {
            (Self::Number(e), _) => e.message(raw),
            (Self::Expected(tokens), _) => {
                let names: Vec<_> = tokens.iter().map(|t| token_name(t, raw)).collect();
                let key = match names.len() {
                    1 => "compiler.err.expected".to_owned(),
                    n => format!("compiler.err.expected{n}"),
                };
                let args: Vec<&dyn std::fmt::Display> =
                    names.iter().map(|n| n as &dyn std::fmt::Display).collect();
                crate::messages::diagnostic(raw, &key, &args)
            }
            (Self::StatementNotExpected, _) => diag!(raw, "compiler.err.statement.not.expected"),
            (Self::PrematureEof, _) => diag!(raw, "compiler.err.premature.eof"),
            (Self::ExpectedTypeOrMember, _) => {
                diag!(raw, "compiler.err.class.method.or.field.expected")
            }
            (Self::ExpectedTopLevel(release), _) => {
                let mut kinds = vec!["class".into(), "interface".into(), "enum".into()];
                if *release >= 16 {
                    kinds.push("record".into());
                }
                Self::Expected(kinds).message(raw)
            }
            (Self::VariableNotAllowed, _) => diag!(raw, "compiler.err.variable.not.allowed"),
            (Self::ClassNotAllowed, _) => diag!(raw, "compiler.err.class.not.allowed"),
            (Self::EnumConstantExpected, _) => diag!(raw, "compiler.err.enum.constant.expected"),
            (Self::EnumConstantNotExpected, _) => {
                diag!(raw, "compiler.err.enum.constant.not.expected")
            }
            (Self::EnumGeneric, _) => diag!(raw, "compiler.err.enum.cant.be.generic"),
            (Self::ExtraneousSemicolon, _) => diag!(raw, "compiler.err.extraneous.semicolon"),
            (Self::ElseWithoutIf, _) => diag!(raw, "compiler.err.else.without.if"),
            (Self::FinallyWithoutTry, _) => diag!(raw, "compiler.err.finally.without.try"),
            (Self::CatchWithoutTry, _) => diag!(raw, "compiler.err.catch.without.try"),
            (Self::CaseLabelEnd, _) => Self::Expected(vec![":".into(), "->".into()]).message(raw),
            (Self::IllegalStartOfType | Self::EmptyTypeArguments | Self::MissingPatternType, _) => {
                diag!(raw, "compiler.err.illegal.start.of.type")
            }
            (Self::VoidParameter(_), _) => diag!(raw, "compiler.err.void.not.allowed.here"),
            (Self::ParenthesizedQualifier, _) => {
                diag!(raw, "compiler.err.illegal.parenthesized.expression")
            }
            (Self::NotStatement(_), _) => diag!(raw, "compiler.err.not.stmt"),
            (Self::ConditionEnd, _) => Self::Expected(vec![")".into()]).message(raw),
            (Self::ParameterDelimiter, _) => {
                Self::Expected(vec![",".into(), ")".into(), "[".into()]).message(raw)
            }
            (Self::MissingType, _) => diag!(raw, "compiler.err.illegal.start.of.type"),
            (Self::VarargsNotLast, _) => diag!(raw, "compiler.err.varargs.must.be.last"),
            (Self::VarargsOldArray, _) => diag!(raw, "compiler.err.varargs.and.old.array.syntax"),
            (Self::RecordInstanceInitializer, _) => diag!(
                raw,
                "compiler.err.instance.initializer.not.allowed.in.records"
            ),
            (Self::RecordComponentModifiers, _) => {
                diag!(raw, "compiler.err.record.cant.declare.field.modifiers")
            }
            (Self::RecordInstanceField, _) => {
                diag!(raw, "compiler.err.record.cannot.declare.instance.fields")
            }
            (Self::RecordOldArray, _) => {
                diag!(raw, "compiler.err.record.component.and.old.array.syntax")
            }
            (Self::MissingImportDot, _) => Self::Expected(vec![".".into()]).message(raw),
            (Self::MissingSemicolon, _) => Self::Expected(vec![";".into()]).message(raw),
            (Self::BadFileName(name), _) => diag!(raw, "compiler.err.bad.file.name", name),
            (Self::MissingReturnType, _) => {
                diag!(raw, "compiler.err.invalid.meth.decl.ret.type.req")
            }
            (Self::MissingIdentifier | Self::MissingBindingName, _) => {
                Self::Expected(vec!["<identifier>".into()]).message(raw)
            }
            (Self::ResourceVariableExpected, _) => {
                diag!(raw, "compiler.err.try.with.resources.expr.needs.var")
            }
            (Self::PlainTry, _) => diag!(
                raw,
                "compiler.err.try.without.catch.finally.or.resource.decls"
            ),
            (Self::MissingAnnotationElementValue, _) => {
                diag!(raw, "compiler.err.annotation.missing.element.value")
            }
            (Self::MissingExpression | Self::ErroneousExpression, _) => {
                diag!(raw, "compiler.err.illegal.start.of.expr")
            }
            (Self::RepeatedAnnotationTarget, _) => {
                diag!(raw, "compiler.err.repeated.annotation.target")
            }
            (Self::AnnotationMemberType, _) => {
                diag!(raw, "compiler.err.invalid.annotation.member.type")
            }
            (Self::AnnotationParameters, _) => {
                diag!(raw, "compiler.err.intf.annotation.members.cant.have.params")
            }
            (Self::AnnotationTypeParameters, _) => diag!(
                raw,
                "compiler.err.intf.annotation.members.cant.have.type.params"
            ),
            (Self::AnnotationThrows, _) => {
                diag!(raw, "compiler.err.throws.not.allowed.in.intf.annotation")
            }
            (Self::GenericAnnotation(name), _) => diag!(
                raw,
                "compiler.err.intf.annotation.cant.have.type.params",
                name
            ),
            (Self::AnnotationExtends, _) => diag!(raw, "compiler.err.cant.extend.intf.annotation"),
            (Self::DefaultOutsideAnnotation, _) => diag!(
                raw,
                "compiler.err.default.allowed.in.intf.annotation.member"
            ),
            (Self::AnnotatedClassLiteral, _) => {
                diag!(raw, "compiler.err.no.annotations.on.dot.class")
            }
            (Self::ThisAsIdentifier, _) => diag!(raw, "compiler.err.this.as.identifier"),
            (Self::WrongReceiver, _) => diag!(raw, "compiler.err.wrong.receiver"),
            (Self::VarargsAndReceiver, _) => diag!(raw, "compiler.err.varargs.and.receiver"),
            (Self::ArrayAndReceiver, _) => diag!(raw, "compiler.err.array.and.receiver"),
            (Self::InterfaceMethodBody, _) => diag!(raw, "compiler.err.intf.meth.cant.have.body"),
            (Self::ArrayDimensions, _) => diag!(raw, "compiler.err.limit.dimensions"),
            (Self::GenericArray, _) => diag!(raw, "compiler.err.generic.array.creation"),
            (Self::MissingMemberArguments, _) => {
                diag!(raw, "compiler.err.improperly.formed.type.param.missing")
            }
            (Self::RawEnclosingType, _) => {
                diag!(raw, "compiler.err.improperly.formed.type.inner.raw.param")
            }
            (Self::StaticMemberOfParameterizedType, _) => {
                diag!(raw, "compiler.err.cant.select.static.class.from.param.type")
            }
            (Self::SizedArrayInitializer, _) => diag!(
                raw,
                "compiler.err.illegal.array.creation.both.dimension.and.initialization"
            ),
            (Self::ConflictingModifiers(a, b), _) => {
                diag!(raw, "compiler.err.illegal.combination.of.modifiers", a, b)
            }
            (Self::MissingArrayDimension, _) => diag!(raw, "compiler.err.array.dimension.missing"),
            (Self::ArrayDiamond, _) => diag!(raw, "compiler.err.cannot.create.array.with.diamond"),
            (Self::ArrayTypeArguments, _) => {
                diag!(raw, "compiler.err.cannot.create.array.with.type.arguments")
            }
            (Self::TypeVariableDereference, _) => diag!(raw, "compiler.err.type.var.cant.be.deref"),
            (Self::ClassRequired(name) | Self::VariableAsInterface(name), _) => diag!(
                raw,
                "compiler.err.type.found.req",
                frag!(raw, "compiler.misc.type.parameter", notes::name(name)),
                frag!(raw, "compiler.misc.type.req.class")
            ),
            (Self::InvalidSupertype(ty), _) => diag!(
                raw,
                "compiler.err.type.found.req",
                ty,
                frag!(raw, "compiler.misc.type.req.class")
            ),
            (Self::WildcardSupertype(ty), _) => diag!(
                raw,
                "compiler.err.type.found.req",
                ty,
                frag!(raw, "compiler.misc.type.req.exact")
            ),
            (Self::ReferenceTypeRequired(ty), _) => diag!(
                raw,
                "compiler.err.type.found.req",
                ty,
                frag!(raw, "compiler.misc.type.req.class.array")
            ),
            (Self::NativeBody, _) => diag!(raw, "compiler.err.native.meth.cant.have.body"),
            (Self::AbstractBody, _) => diag!(raw, "compiler.err.abstract.meth.cant.have.body"),
            (Self::StaticReceiver, _) => diag!(
                raw,
                "compiler.err.non-static.cant.be.ref",
                crate::messages::kind(raw, "variable"),
                "this"
            ),
            (Self::StaticImportOwner, _) => {
                diag!(raw, "compiler.err.static.imp.only.classes.and.interfaces")
            }
            (Self::IllegalModifier(m) | Self::ModifierNotAllowed(m), _) => {
                diag!(raw, "compiler.err.mod.not.allowed.here", m)
            }
            (Self::RepeatedModifier, _) => diag!(raw, "compiler.err.repeated.modifier"),
            (Self::DefaultLabelNotAllowed, _) => {
                diag!(raw, "compiler.err.default.label.not.allowed")
            }
            (Self::GuardNotAllowed, _) => diag!(raw, "compiler.err.guard.not.allowed"),
            (Self::OrphanedLabel(label), _) => diag!(raw, "compiler.err.orphaned", label),
            (Self::DotClassExpected, _) => diag!(raw, "compiler.err.dot.class.expected"),
            (Self::IllegalStartOfStatement, _) => diag!(raw, "compiler.err.illegal.start.of.stmt"),
            (Self::SwitchCaseUnexpectedStatement, _) => {
                diag!(raw, "compiler.err.switch.case.unexpected.statement")
            }
            (Self::RecordPatternAnnotation, _) => {
                diag!(raw, "compiler.err.record.patterns.annotations.not.allowed")
            }
            (Self::SealedLocalClass, _) => diag!(
                raw,
                "compiler.err.sealed.or.non.sealed.local.classes.not.allowed"
            ),
            (Self::LocalAnnotation, _) => {
                diag!(raw, "compiler.err.annotation.decl.not.allowed.here")
            }
            (Self::LocalEnum, _) => diag!(raw, "compiler.err.local.enum"),
            (Self::LocalInterface, _) => diag!(raw, "compiler.err.intf.not.allowed.here"),
            (Self::Feature(feature, release, since), _) => {
                let suffix = if matches!(*feature, "case.null" | "pattern.matching.instanceof") {
                    ""
                } else {
                    ".plural"
                };
                diag!(
                    raw,
                    &format!("compiler.err.feature.not.supported.in.source{suffix}"),
                    frag!(raw, &format!("compiler.misc.feature.{feature}")),
                    release,
                    since
                )
            }
            (Self::CyclicBound(name), _) => diag!(raw, "compiler.err.cyclic.inheritance", notes::name(name)),
            (Self::PermitsWithoutSealed(kind), _) => diag!(
                raw,
                "compiler.err.invalid.permits.clause",
                frag!(raw, "compiler.misc.class.is.not.sealed", kind)
            ),
            (Self::CompactConstructorThrows(name), _) => {
                let compact = frag!(raw, "compiler.misc.compact");
                diag!(
                    raw,
                    "compiler.err.invalid.canonical.constructor.in.record",
                    compact,
                    name,
                    frag!(
                        raw,
                        "compiler.misc.throws.clause.not.allowed.for.canonical.constructor",
                        compact
                    )
                )
            }
            (Self::RepeatedInterface, _) => diag!(raw, "compiler.err.repeated.interface"),
            (Self::BoundAfterVariable, _) => diag!(
                raw,
                "compiler.err.type.var.may.not.be.followed.by.other.bounds"
            ),
            (Self::ReferenceBoundRequired(ty), _) => diag!(
                raw,
                "compiler.err.type.found.req",
                ty,
                frag!(raw, "compiler.misc.type.req.ref")
            ),
            (Self::InterfaceExpected, _) => diag!(raw, "compiler.err.intf.expected.here"),

            (Self::RestrictedType(name, usage), _) => match usage {
                RestrictedUse::Declaration(since) => {
                    diag!(raw, "compiler.err.restricted.type.not.allowed", name, since)
                }
                RestrictedUse::Here => {
                    diag!(raw, "compiler.err.restricted.type.not.allowed.here", name)
                }
                RestrictedUse::Array => {
                    diag!(raw, "compiler.err.restricted.type.not.allowed.array", name)
                }
                RestrictedUse::Compound => {
                    diag!(
                        raw,
                        "compiler.err.restricted.type.not.allowed.compound",
                        name
                    )
                }
            },
            (Self::InvalidYield, _) => diag!(raw, "compiler.err.invalid.yield"),
            (Self::UnderscoreNotVariable, _) => diag!(
                raw,
                "compiler.err.use.of.underscore.not.allowed.non.variable"
            ),
            (Self::UnderscoreAsIdentifier(false), _) => {
                diag!(raw, "compiler.err.underscore.as.identifier")
            }
            (Self::UnderscoreAsIdentifier(true), _) => {
                diag!(raw, "compiler.err.use.of.underscore.not.allowed")
            }
            (Self::UnnamedClassPreview, _) => diag!(
                raw,
                "compiler.err.preview.feature.disabled.plural",
                frag!(raw, "compiler.misc.feature.unnamed.classes")
            ),
            (Self::UnnamedClassPackage(25..), _) => diag!(
                raw,
                "compiler.err.implicit.class.should.not.have.package.declaration"
            ),
            (Self::UnnamedClassPackage(_), _) => diag!(
                raw,
                "compiler.err.unnamed.class.should.not.have.package.declaration"
            ),
            (Self::UnnamedPreviewDisabled, _) => diag!(
                raw,
                "compiler.err.preview.feature.disabled.plural",
                frag!(raw, "compiler.misc.feature.unnamed.variables")
            ),
            (Self::MissingUnnamedInitializer, _) => Self::Expected(vec!["=".into()]).message(raw),
            (Self::UnderscoreBrackets, _) => diag!(
                raw,
                "compiler.err.use.of.underscore.not.allowed.with.brackets"
            ),
            (Self::KeywordAsIdentifier(keyword), _) => {
                diag!(raw, &format!("compiler.err.{keyword}.as.identifier"))
            }
            (Self::LambdaParameters(fragment), _) => diag!(
                raw,
                "compiler.err.invalid.lambda.parameter.declaration",
                frag!(raw, &format!("compiler.misc.{fragment}"))
            ),
        }
    }
}

pub struct BodyDiagnostic {
    pub offset: usize,
    pub kind: BodyError,
}

#[derive(Clone, Copy)]
pub enum AssignmentError {
    Uninitialized,
    /// A field at a `return`. javac checks it at the end of the constructor, given here.
    UninitializedAtReturn(usize),
    DefaultConstructor,
    AlreadyAssigned,
    AssignedInLoop,
    FinalLocal,
    FinalStatic,
    FinalParameter,
    MultiCatch,
    Resource,
}

impl AssignmentError {
    pub fn requires_flow(self) -> bool {
        matches!(
            self,
            Self::Uninitialized
                | Self::UninitializedAtReturn(_)
                | Self::DefaultConstructor
                | Self::AlreadyAssigned
                | Self::AssignedInLoop
                | Self::FinalParameter
                | Self::MultiCatch
        )
    }

    pub fn message(self, name: &str, raw: bool) -> String {
        let key = match self {
            Self::Uninitialized | Self::UninitializedAtReturn(_) => "var.might.not.have.been.initialized",
            Self::DefaultConstructor => "var.not.initialized.in.default.constructor",
            Self::AlreadyAssigned => "var.might.already.be.assigned",
            Self::AssignedInLoop => "var.might.be.assigned.in.loop",
            Self::FinalLocal => {
                return diag!(raw, "compiler.err.cant.assign.val.to.var", "final", name);
            }
            Self::FinalStatic => {
                return diag!(
                    raw,
                    "compiler.err.cant.assign.val.to.var",
                    "static final",
                    name
                );
            }
            Self::FinalParameter => "final.parameter.may.not.be.assigned",
            Self::MultiCatch => "multicatch.parameter.may.not.be.assigned",
            Self::Resource => "try.resource.may.not.be.assigned",
        };
        diag!(raw, &format!("compiler.err.{key}"), name)
    }
}

#[derive(Clone, Copy)]
pub enum CaptureKind {
    Lambda,
    InnerClass,
    Resource,
    Guard,
    /// Assignment in a guard to a variable declared outside it. javac reports it after the value,
    /// which ends here.
    GuardAssignment(usize),
}

pub type CaptureSites = Vec<(usize, CaptureKind)>;

impl CaptureKind {
    pub fn message(self, name: &str, raw: bool) -> String {
        let site = match self {
            Self::InnerClass => "compiler.misc.inner.cls",
            Self::Lambda => "compiler.misc.lambda",
            Self::Guard => "compiler.misc.guard",
            Self::Resource => {
                return diag!(
                    raw,
                    "compiler.err.try.with.resources.expr.effectively.final.var",
                    name
                );
            }
            Self::GuardAssignment(_) => {
                return diag!(raw, "compiler.err.cannot.assign.not.declared.guard", name);
            }
        };
        diag!(
            raw,
            "compiler.err.cant.ref.non.effectively.final.var",
            name,
            frag!(raw, site)
        )
    }
}

#[derive(Clone, Copy)]
pub enum InitializerReference {
    SameField,
    LaterField,
}

impl InitializerReference {
    pub fn key(self) -> &'static str {
        match self {
            Self::SameField => "self.ref",
            Self::LaterField => "forward.ref",
        }
    }

    pub fn description(self, field: &str) -> String {
        msg!(&format!("compiler.warn.{}", self.key()), field)
    }
}

pub fn static_type_variable(name: &str, raw: bool) -> String {
    diag!(
        raw,
        "compiler.err.non-static.cant.be.ref",
        crate::messages::kind(raw, "type.variable"),
        name
    )
}

pub fn completion_failure(name: &str, raw: bool) -> String {
    diag!(
        raw,
        "compiler.err.cant.access",
        name,
        frag!(raw, "compiler.misc.user.selected.completion.failure")
    )
}

#[derive(Clone, Copy, Debug)]
pub enum ConstructorPlacement {
    Outside,
    Nested,
    Redundant,
    Return(usize),
    First(bool),
}

#[derive(Clone, Copy)]
pub enum VoidTargetError {
    Functional,
    Statement,
    Conditional,
    Switch,
    Return,
}

impl VoidTargetError {
    pub fn reason(self, lambda: bool, raw: bool) -> String {
        let fragment = match self {
            Self::Statement => return frag!(raw, "compiler.misc.stat.expr.expected"),
            Self::Functional => frag!(raw, "compiler.misc.not.a.functional.intf", "void"),
            Self::Conditional => frag!(raw, "compiler.misc.conditional.target.cant.be.void"),
            Self::Switch => frag!(raw, "compiler.misc.switch.expression.target.cant.be.void"),
            Self::Return => frag!(raw, "compiler.misc.unexpected.ret.val"),
        };
        if lambda {
            frag!(
                raw,
                "compiler.misc.incompatible.ret.type.in.lambda",
                fragment
            )
        } else {
            fragment
        }
    }

    fn plain(self, lambda: bool) -> String {
        msg!("compiler.err.prob.found.req", self.reason(lambda, false))
    }
}

pub(crate) fn missing_class_message(classes: &Classes<'_>, binary: &str, raw: bool) -> String {
    let file = binary.replace('/', ".");
    let mut symbol = match raw {
        true => classes.qualified_name(binary),
        false => classes.display_name(binary, false),
    };
    for (split, _) in binary.rmatch_indices('$') {
        let outer = &binary[..split];
        if let Ok(Some(class)) = classes.find(outer)
            && class.nested.iter().any(|member| member == binary)
        {
            let member = &binary[split + 1..];
            symbol = if raw {
                format!("{}.{member}", classes.qualified_name(outer))
            } else {
                member.into()
            };
            break;
        }
    }
    diag!(
        raw,
        "compiler.err.cant.access",
        symbol,
        frag!(raw, "compiler.misc.class.file.not.found", file)
    )
}

pub enum MissingQualifier {
    Variable { name: String, owner: String },
    Type { name: String, package: String },
    /// Package of a class that its module hides from the sources.
    Package(String),
}

impl MissingQualifier {
    fn message(&self, classes: &Classes<'_>, raw: bool) -> String {
        match self {
            Self::Type { name, package } => {
                crate::syntax::missing::package_message(classes, package, name, raw)
                    .unwrap_or_else(|error| error)
            }
            Self::Variable { name, owner } => match classes.get(owner) {
                Ok(owner) => missing_lexical_variable(classes, owner, name, raw),
                Err(error) => error,
            },
            Self::Package(package) => match classes.invisible_package(package, raw) {
                Ok(Some(message)) => message,
                Ok(None) => diag!(raw, "compiler.err.doesnt.exist", package.replace('/', ".")),
                Err(error) => error,
            },
        }
    }
}

/// javac's `Resolve.findVar` reports a local of a method enclosing a local record, enum or
/// interface as a static error.
fn local_beyond_static_class(classes: &Classes<'_>, owner: &Class, name: &str) -> bool {
    let mut class = Some(owner);
    while let Some(c) = class {
        let enclosing = c
            .enclosing
            .as_deref()
            .and_then(|e| classes.find(e).ok().flatten());
        if c.local.is_some()
            && c.flags & STATIC != 0
            && let Some(outer) = enclosing
            && let Some(sites) = &c.hierarchy_sites
            && let Some(m) = c.declaring_method_in(outer)
        {
            let mut locals: Vec<&str> = m.params.iter().map(|(n, _)| n.as_str()).collect();
            visible_locals(&m.body, sites.declaration, &mut locals);
            if locals.contains(&name) {
                return true;
            }
        }
        class = enclosing;
    }
    false
}

fn visible_locals<'a>(body: &'a [Statement], at: usize, out: &mut Vec<&'a str>) {
    use crate::syntax::Stmt;
    let before = |s: &Statement| s.offset.is_some_and(|o| o <= at);
    for (i, s) in body.iter().enumerate() {
        if s.offset.is_some_and(|o| o > at) {
            break;
        }
        let contains = body
            .get(i + 1)
            .is_none_or(|next| next.offset.is_none_or(|o| at < o));
        let inner = |lists: &[&'a [Statement]], out: &mut Vec<&'a str>| {
            if let Some(list) = lists.iter().rev().find(|l| l.first().is_some_and(before)) {
                visible_locals(list, at, out);
            }
        };
        match &s.kind {
            Stmt::Local(local, _) => out.push(&local.name),
            Stmt::Locals(list) => visible_locals(list, at, out),
            _ if !contains => {}
            Stmt::Block(b, _)
            | Stmt::For(b)
            | Stmt::Labeled(_, _, b)
            | Stmt::Synchronized(_, b, _)
            | Stmt::DoWhile(b, _, _) => visible_locals(b, at, out),
            Stmt::Loop(_, b, u, _) => inner(&[b, u], out),
            Stmt::If(_, a, b, _) | Stmt::Finally(a, b, _) => inner(&[a, b], out),
            Stmt::ForEach(local, _, b, _) => {
                out.push(&local.name);
                visible_locals(b, at, out);
            }
            Stmt::Resource(local, _, b, _) => {
                if let Some(local) = local {
                    out.push(&local.name);
                }
                visible_locals(b, at, out);
            }
            Stmt::Try(b, catches, _) => {
                let mut lists = vec![&b[..]];
                lists.extend(catches.iter().map(|c| &c.body[..]));
                if let Some(c) = catches.iter().rev().find(|c| c.offset <= at) {
                    out.push(&c.name);
                }
                inner(&lists, out);
            }
            _ => {}
        }
    }
}

pub(crate) fn missing_lexical_variable(
    classes: &Classes<'_>,
    owner: &Class,
    name: &str,
    raw: bool,
) -> String {
    if local_beyond_static_class(classes, owner, name) {
        return diag!(
            raw,
            "compiler.err.non-static.cant.be.ref",
            crate::messages::kind(raw, "variable"),
            name
        );
    }
    if owner.anonymous.is_some() {
        return if raw {
            format!("compiler.err.cant.resolve: kindname.variable, {name}, , ")
        } else {
            missing_symbol("variable", name, None)
        };
    }
    let kind = owner.location_kind();
    // A lexical lookup starts in the enclosing instance, including the
    // type arguments of each non-static enclosing class.
    let site = crate::types::instance_type(classes, owner)
        .unwrap_or_else(|_| owner.declaration_type());
    if raw {
        let location = TypePrinter::new(classes).print(&site);
        format!(
            "compiler.err.cant.resolve.location: kindname.variable, {name}, , , (compiler.misc.location: kindname.{kind}, {location}, null)"
        )
    } else {
        let location = TypePrinter::new(classes).qualified(false).print(&site);
        missing_symbol("variable", name, Some((kind, &location)))
    }
}

pub struct InvalidReferenceReceiver {
    pub ty: Type,
    pub name: String,
    pub explicit: Vec<Type>,
    pub params: Vec<Type>,
}

impl InvalidReferenceReceiver {
    fn message(&self, classes: &Classes<'_>, raw: bool) -> String {
        let mut printer = TypePrinter::new(classes).qualified(raw);
        let ty = if !raw && self.ty == Type::Null {
            crate::messages::text("compiler.misc.type.null", &[])
        } else {
            printer.print(&self.ty)
        };
        if self.name == "<init>" {
            return DeclarationError::ReferenceTypeRequired(ty).message(raw);
        }
        let name = &self.name;
        let explicit = printer.print_types(&self.explicit);
        let params = printer.print_types(&self.params);
        if raw {
            let suffix = if explicit.is_empty() { "" } else { ".params" };
            format!(
                "compiler.err.invalid.mref: kindname.method, (compiler.misc.cant.resolve.location.args{suffix}: kindname.method, {name}, {explicit}, {params}, (compiler.misc.location: kindname.class, {ty}, null))"
            )
        } else {
            let suffix = if explicit.is_empty() { "" } else { ".params" };
            msg!(
                "compiler.err.invalid.mref",
                crate::messages::kind(false, "method"),
                msg!(
                    &format!("compiler.misc.cant.resolve.location.args{suffix}"),
                    crate::messages::kind(false, "method"),
                    name,
                    explicit,
                    params,
                    msg!(
                        "compiler.misc.location",
                        crate::messages::kind(false, "class"),
                        ty
                    )
                )
            )
        }
    }
}

pub enum BodyError {
    LocalInStatic(String),
    TypeArity(bounds::TypeArity),
    ExpectedVariable,
    AssignedThis,
    AnnotationValue(crate::annotation::ValueError),
    InvalidReferenceReceiver(Box<InvalidReferenceReceiver>),
    MissingQualifier(MissingQualifier),
    RestrictedTypeReference(String),
    CompletionFailure(String),
    ConstructorQualifier(&'static str),
    MemberTypeQualifier(&'static str),
    AmbiguousTypes(String, [String; 2]),
    ParameterizedStaticReference,
    GenericArray,
    InvalidFunctionalGround(Type),
    UnexpectedFunctional(&'static str),
    ExactTypeRequired(Type),
    ForeachNotApplicable(Type),
    ArrayRequired(Type),
    /// `None` for javac's `Type.noType` inside an erroneous initializer.
    IllegalInitializer(Option<Type>),
    EnumSuperCall(String),
    TypeTestOperand(Type),
    PrimitivePatternTarget(Type),
    PrimitivePatternsDisabled,
    InvalidSelector(Type),
    PatternSwitchDisabled,
    NonGenericDiamond(Type),
    AnonymousDiamondSource(Type),
    BadClass(String),
    /// A use of an erroneous imported type, which javac does not report.
    HiddenImport,
    /// A bad class that javac's Flow asks for.
    FlowBadClass(String),
    BadSource(String),
    MissingReturn,
    InitializerCompletion,
    UnreachableStatement,
    SwitchFlow(&'static str),
    VoidTarget(VoidTargetError, Option<usize>),
    InvalidCapture(CaptureKind, String),
    FlowException(String),
    /// An exception that nothing catches in a lambda. javac reports it at the end, given here.
    LambdaException(String, usize),
    Exception(String),
    MethodDeclaration(String),
    RecordPattern {
        message: String,
        end: usize,
    },
    Invocation(String),
    RewrittenInvocation(String),
    InvocationAfterArguments(String, usize),
    AnonymousConstructor {
        message: String,
        after_super: usize,
    },
    NonStaticVariable(String),
    NonStaticMethod(String),
    StaticTypeVariable(String),
    Assignment(AssignmentError, String),
    TypeMismatch(Type, Type),
    /// An invocation whose inference failed with the target type (`prob.found.req`).
    Inference(String, String),
    InferredArgument(Box<where_clauses::InferredArgument>),
    LambdaReturn(Type, Type, Option<usize>),
    TargetMismatch {
        site: usize,
        order: usize,
        reason: String,
        clauses: String,
    },
    MissingLambdaReturn(Type, Option<usize>),
    MissingReturnValue(Type),
    FunctionalTarget(String),
    IncompatibleLambdaParameters(usize),
    IncompatibleLambdaBlock,
    Incomparable(Type, Type),
    EnumStaticReference,
    InitializerReference(InitializerReference),
    Operator(&'static str, Vec<Type>),
    VoidNotAllowed,
    Dereference(Type),
    /// Superclass is an inner class without an enclosing instance (javac's `encl.class.required`).
    EnclosingInstanceRequired(String),
    NoEnclosingInstance(String),
    /// `this`, `super` or a member used before the superclass constructor call
    /// (`cant.ref.before.ctor.called`).
    BeforeConstructor(String),
    InitializedBeforeConstructor(String),
    FlexibleConstructorsDisabled,
    ConstructorPlacement(ConstructorPlacement, usize),
    NonCanonicalConstructor(String),
    /// `C.this` or `C.super` where `C` is not an enclosing class (binary name).
    NotEnclosingClass(String),
    /// `q.new C()` where `C` is static (binary name).
    QualifiedNewOfStatic(String),
    IllegalQualifiedSuper(String),
    StaticMemberOfParameterizedType,
    AnonymousInterfaceQualifier,
    AnonymousInterfaceArgs,
    AnonymousInterfaceTypeArgs,
    NonDenotableEnclosing(Type),
    /// Field name and binary names of the two candidate declaring classes.
    AmbiguousField(String, [String; 2]),
    InaccessibleMember(String, String, u16),
    InaccessibleEnclosingType(String, String),
    ReceiverMember(String, String),
    ImplicitParameterType(Box<BodyError>),
}

impl BodyDiagnostic {
    pub fn requires_flow_analysis(&self) -> bool {
        matches!(
            self.kind,
            BodyError::MissingReturn
                | BodyError::InitializerCompletion
                | BodyError::SwitchFlow(_)
                | BodyError::FlowBadClass(_)
                | BodyError::UnreachableStatement
                | BodyError::InvalidCapture(..)
                | BodyError::FlowException(_)
                | BodyError::LambdaException(..)
        ) || matches!(self.kind, BodyError::Assignment(kind, _) if kind.requires_flow())
    }

    pub fn raw_message(&self, classes: &Classes<'_>) -> String {
        self.kind.raw_message(classes)
    }

    /// The where clauses of a type mismatch in the body of `class`.
    pub fn mismatch_clauses(&self, classes: &Classes<'_>, class: &crate::syntax::Class) -> String {
        let types: Vec<_> = match &self.kind {
            BodyError::TypeMismatch(from, to)
            | BodyError::LambdaReturn(from, to, _)
            | BodyError::Incomparable(from, to) => vec![from, to],
            BodyError::Operator(_, operands) => operands.iter().collect(),
            _ => return String::new(),
        };
        let method = class.methods.iter().find(|m| {
            m.source_span
                .as_deref()
                .is_some_and(|s| (s.start..s.end).contains(&self.offset))
        });
        let mut clauses = where_clauses::WhereClauses::default();
        for ty in types {
            clauses.visit(classes, ty, where_clauses::Declaration(class, method));
        }
        clauses.render(classes)
    }
}

pub(crate) fn missing_lambda_return(classes: &Classes<'_>, result: &Type) -> String {
    format!(
        "(compiler.misc.incompatible.ret.type.in.lambda: (compiler.misc.missing.ret.val: {}))",
        TypePrinter::new(classes).print(result)
    )
}

impl BodyError {
    pub(crate) fn source_feature(&self) -> Option<keys::SourceFeature> {
        match self {
            Self::PatternSwitchDisabled => Some(keys::SourceFeature::PatternSwitch),
            Self::PrimitivePatternsDisabled => Some(keys::SourceFeature::PrimitivePatterns),
            Self::FlexibleConstructorsDisabled => Some(keys::SourceFeature::FlexibleConstructors),
            _ => None,
        }
    }

    pub(crate) fn position(&self, anchor: usize) -> Option<usize> {
        (!matches!(self, Self::ImplicitParameterType(_))).then_some(anchor)
    }

    pub(crate) fn inaccessible_type(classes: &Classes<'_>, class: &Class) -> Self {
        let owner = class.enclosing.as_deref().map_or_else(
            || {
                class
                    .name
                    .rsplit_once('/')
                    .map_or("", |p| p.0)
                    .replace('/', ".")
            },
            |name| classes.qualified_name(name),
        );
        Self::InaccessibleMember(classes.qualified_name(&class.name), owner, class.flags)
    }

    /// The position of the `Flow` analyzer that reports this error.
    pub fn flow_analyzer(&self) -> u8 {
        match self {
            Self::MissingReturn
            | Self::InitializerCompletion
            | Self::SwitchFlow(_)
            | Self::FlowBadClass(_)
            | Self::UnreachableStatement => 1,
            Self::Assignment(..) => 2,
            Self::FlowException(_) | Self::LambdaException(..) => 3,
            _ => 4,
        }
    }

    /// Where the `Flow` analyzer is when it reports this error at `offset`.
    pub fn flow_order(&self, offset: usize) -> (usize, usize) {
        let at = match self {
            Self::Assignment(AssignmentError::UninitializedAtReturn(end), _)
            | Self::LambdaException(_, end)
            | Self::InvalidCapture(CaptureKind::GuardAssignment(end), _) => *end,
            _ => offset,
        };
        (self.flow_analyzer().into(), at)
    }

    pub fn plain_message(&self, classes: &Classes<'_>) -> String {
        use crate::messages::kind;
        let printer = || TypePrinter::new(classes);
        let unqualified = |ty: &Type| TypePrinter::new(classes).qualified(false).print(ty);
        match self {
            Self::AssignedThis => msg!("compiler.err.cant.assign.val.to.this"),
            Self::ExpectedVariable => {
                msg!(
                    "compiler.err.unexpected.type",
                    kind(false, "variable"),
                    kind(false, "value")
                )
            }
            Self::TypeArity(error) => error.message(classes, false),
            Self::InvalidReferenceReceiver(error) => error.message(classes, false),
            Self::MissingQualifier(error) => error.message(classes, false),
            Self::AnnotationValue(error) => error.message(false),
            Self::RestrictedTypeReference(name) => {
                msg!("compiler.err.illegal.ref.to.restricted.type", name)
            }
            Self::VoidTarget(error, lambda) => error.plain(lambda.is_some()),
            Self::AmbiguousTypes(name, [first, other]) => {
                crate::syntax::imports::ambiguous_type_message(classes, name, first, other, false)
                    .unwrap_or_else(|e| e)
            }
            Self::Assignment(kind, name) => kind.message(name, false),
            Self::MemberTypeQualifier(found) => msg!(
                "compiler.err.unexpected.type",
                format!("{},{}", kind(false, "class"), kind(false, "package")),
                kind(false, found)
            ),
            Self::IncompatibleLambdaParameters(_) => msg!(
                "compiler.err.prob.found.req",
                msg!("compiler.misc.incompatible.arg.types.in.lambda")
            ),
            Self::IncompatibleLambdaBlock => {
                msg!("compiler.err.lambda.body.neither.value.nor.void.compatible")
            }
            Self::MissingLambdaReturn(result, _) => msg!(
                "compiler.err.prob.found.req",
                msg!(
                    "compiler.misc.incompatible.ret.type.in.lambda",
                    msg!("compiler.misc.missing.ret.val", printer().print(result))
                )
            ),
            Self::MissingReturnValue(result) => msg!(
                "compiler.err.prob.found.req",
                msg!("compiler.misc.missing.ret.val", printer().print(result))
            ),
            Self::ConstructorQualifier(found) => {
                msg!(
                    "compiler.err.unexpected.type",
                    kind(false, "class"),
                    kind(false, found)
                )
            }
            Self::ParameterizedStaticReference => msg!(
                "compiler.err.invalid.mref",
                kind(false, "method"),
                msg!("compiler.misc.static.mref.with.targs")
            ),
            Self::GenericArray => DeclarationError::GenericArray.message(false),
            Self::InvalidFunctionalGround(ty) => msg!(
                "compiler.err.prob.found.req",
                msg!(
                    "compiler.misc.no.suitable.functional.intf.inst",
                    unqualified(ty)
                )
            ),
            Self::AnonymousDiamondSource(ty) => msg!(
                "compiler.err.cant.apply.diamond.1",
                unqualified(ty),
                msg!(
                    "compiler.misc.feature.not.supported.in.source",
                    msg!("compiler.misc.feature.diamond.and.anon.class"),
                    classes.source_level,
                    9
                )
            ),
            Self::NonGenericDiamond(name) => {
                let owner = unqualified(name);
                msg!(
                    "compiler.err.cant.apply.diamond.1",
                    owner,
                    msg!("compiler.misc.diamond.non.generic", owner)
                )
            }
            Self::TypeTestOperand(Type::Void) => {
                DeclarationError::IllegalStartOfType.message(false)
            }
            Self::PatternSwitchDisabled => {
                DeclarationError::Feature("pattern.switch", classes.source_level, 21).message(false)
            }
            Self::InvalidSelector(ty) => msg!(
                "compiler.err.selector.type.not.allowed",
                printer().print(ty)
            ),
            Self::PrimitivePatternsDisabled => msg!(
                "compiler.err.preview.feature.disabled.plural",
                msg!("compiler.misc.feature.primitive.patterns")
            ),
            Self::PrimitivePatternTarget(ty) => {
                DeclarationError::ReferenceTypeRequired(printer().print(ty)).message(false)
            }
            Self::TypeTestOperand(ty) => msg!(
                "compiler.err.type.found.req",
                printer().print(ty),
                msg!("compiler.misc.type.req.ref")
            ),
            Self::ArrayRequired(ty) => {
                msg!("compiler.err.array.req.but.found", printer().print(ty))
            }
            Self::ForeachNotApplicable(ty) => msg!(
                "compiler.err.foreach.not.applicable.to.type",
                printer().print(ty),
                msg!("compiler.misc.type.req.array.or.iterable")
            ),
            Self::IllegalInitializer(ty) => msg!(
                "compiler.err.illegal.initializer.for.type",
                ty.as_ref().map_or_else(
                    || crate::messages::text("compiler.misc.type.none", &[]),
                    |ty| unqualified(ty)
                )
            ),
            Self::EnumSuperCall(name) => msg!(
                "compiler.err.call.to.super.not.allowed.in.enum.ctor",
                printer().class_name(name)
            ),
            Self::ExactTypeRequired(ty) => msg!(
                "compiler.err.type.found.req",
                unqualified(ty),
                msg!("compiler.misc.type.req.exact")
            ),
            Self::CompletionFailure(name) => {
                completion_failure(name.rsplit('.').next().unwrap(), false)
            }
            Self::HiddenImport => String::new(),
            Self::BadClass(name) | Self::FlowBadClass(name) => {
                classes.bad_class_message(name, false)
            }
            Self::Operator(op, operands) => {
                let mut printer = printer();
                match operands.as_slice() {
                    [operand] => {
                        msg!(
                            "compiler.err.operator.cant.be.applied",
                            op,
                            printer.print(operand)
                        )
                    }
                    [left, right] => msg!(
                        "compiler.err.operator.cant.be.applied.1",
                        op,
                        printer.print(left),
                        printer.print(right)
                    ),
                    _ => unreachable!(),
                }
            }
            Self::BadSource(binary) => classes.bad_sources[binary].message(binary, false),
            Self::StaticTypeVariable(name) => static_type_variable(name, false),
            Self::Dereference(Type::Null) => msg!("compiler.err.cant.deref", "<nulltype>"),
            Self::Dereference(ty) => msg!("compiler.err.cant.deref", printer().print(ty)),
            Self::VoidNotAllowed => msg!("compiler.err.void.not.allowed.here"),
            Self::InitializedBeforeConstructor(name) => {
                msg!(
                    "compiler.err.cant.assign.initialized.before.ctor.called",
                    name
                )
            }
            Self::FlexibleConstructorsDisabled if classes.compiler_level < 25 => msg!(
                "compiler.err.preview.feature.disabled",
                msg!("compiler.misc.feature.flexible.constructors")
            ),
            Self::FlexibleConstructorsDisabled => msg!(
                "compiler.err.feature.not.supported.in.source",
                msg!("compiler.misc.feature.flexible.constructors"),
                classes.source_level,
                25
            ),
            Self::NonCanonicalConstructor(name) => {
                let class = classes.qualified_name(name);
                let simple = class.rsplit('.').next().unwrap();
                if classes.compiler_level < 22 {
                    msg!(
                        "compiler.err.first.statement.must.be.call.to.another.constructor",
                        simple
                    )
                } else {
                    msg!(
                        "compiler.err.non.canonical.constructor.invoke.another.constructor",
                        simple
                    )
                }
            }
            Self::ConstructorPlacement(error, _) => match error {
                ConstructorPlacement::Outside => msg!("compiler.err.call.must.only.appear.in.ctor"),
                ConstructorPlacement::Nested => msg!("compiler.err.ctor.calls.not.allowed.here"),
                ConstructorPlacement::Redundant => msg!("compiler.err.redundant.superclass.init"),
                ConstructorPlacement::Return(_) => {
                    msg!("compiler.err.return.before.superclass.initialized")
                }
                ConstructorPlacement::First(own) => msg!(
                    "compiler.err.call.must.be.first.stmt.in.ctor",
                    if *own { "this" } else { "super" }
                ),
            },
            Self::BeforeConstructor(name) => msg!("compiler.err.cant.ref.before.ctor.called", name),
            Self::NonStaticVariable(name) => {
                msg!(
                    "compiler.err.non-static.cant.be.ref",
                    kind(false, "variable"),
                    name
                )
            }
            Self::NonStaticMethod(symbol) => {
                msg!(
                    "compiler.err.non-static.cant.be.ref",
                    kind(false, "method"),
                    symbol
                )
            }
            Self::NotEnclosingClass(class) => {
                msg!("compiler.err.not.encl.class", classes.qualified_name(class))
            }
            Self::NonDenotableEnclosing(ty) => msg!(
                "compiler.err.enclosing.class.type.non.denotable",
                printer().plain().print(ty)
            ),
            Self::IllegalQualifiedSuper(binary) => msg!(
                "compiler.err.illegal.qual.not.icls",
                names::simple(&classes.qualified_name(binary))
            ),
            Self::AnonymousInterfaceQualifier => {
                msg!("compiler.err.anon.class.impl.intf.no.qual.for.new")
            }
            Self::AnonymousInterfaceArgs => msg!("compiler.err.anon.class.impl.intf.no.args"),
            Self::AnonymousInterfaceTypeArgs => {
                msg!("compiler.err.anon.class.impl.intf.no.typeargs")
            }
            Self::StaticMemberOfParameterizedType => {
                DeclarationError::StaticMemberOfParameterizedType.message(false)
            }
            Self::QualifiedNewOfStatic(class) => {
                msg!(
                    "compiler.err.qualified.new.of.static.class",
                    classes.qualified_name(class)
                )
            }
            Self::NoEnclosingInstance(class) => no_enclosing_instance(classes, class, false),
            Self::LocalInStatic(name) => {
                msg!(
                    "compiler.err.local.cant.be.inst.static",
                    kind(false, "class"),
                    name
                )
            }
            Self::EnclosingInstanceRequired(class) => {
                msg!(
                    "compiler.err.encl.class.required",
                    classes.qualified_name(class)
                )
            }
            Self::ImplicitParameterType(error) => error.plain_message(classes),
            Self::ReceiverMember(member, owner) => receiver_member(classes, member, owner, false),
            Self::InaccessibleEnclosingType(member, owner) => {
                msg!(
                    "compiler.err.not.def.access.class.intf.cant.access",
                    member,
                    owner
                )
            }
            Self::InaccessibleMember(name, owner, flags) => {
                member_access_message(name, owner, *flags, false)
            }
            Self::TypeMismatch(from, to) => {
                let mut printer = printer().plain();
                let (found, required) = (printer.print(from), printer.print(to));
                let key = if from.numeric() && to.numeric() {
                    "compiler.misc.possible.loss.of.precision"
                } else {
                    "compiler.misc.inconvertible.types"
                };
                msg!("compiler.err.prob.found.req", msg!(key, found, required))
            }
            Self::AmbiguousField(name, [first, second]) => msg!(
                "compiler.err.ref.ambiguous",
                name,
                kind(false, "variable"),
                name,
                classes.qualified_name(first),
                kind(false, "variable"),
                name,
                classes.qualified_name(second)
            ),
            _ => self.raw_message(classes),
        }
    }

    pub fn raw_message(&self, classes: &Classes<'_>) -> String {
        let _names = names::NameScope::enter(classes, |names| match self {
            Self::Incomparable(from, to) => {
                names.add(classes, from);
                names.add(classes, to);
            }
            Self::Operator(_, operands) => {
                for ty in operands {
                    names.add(classes, ty);
                }
            }
            _ => {}
        });
        let (from, to) = match self {
            Self::AssignedThis => return "compiler.err.cant.assign.val.to.this".into(),
            Self::ExpectedVariable => return "compiler.err.unexpected.type: kindname.variable, kindname.value".into(),
            Self::TypeArity(error) => return error.message(classes, true),
            Self::InvalidReferenceReceiver(error) => return error.message(classes, true),
            Self::MissingQualifier(error) => return error.message(classes, true),
            Self::AnnotationValue(error) => return error.message(true),
            Self::RestrictedTypeReference(name) => return format!("compiler.err.illegal.ref.to.restricted.type: {name}"),
            Self::InvalidFunctionalGround(ty) => {
                return format!(
                    "compiler.err.prob.found.req: (compiler.misc.no.suitable.functional.intf.inst: {})",
                    TypePrinter::new(classes).print(ty)
                );
            }
            Self::AmbiguousTypes(name,[first, other]) => return crate::syntax::imports::ambiguous_type_message(classes, name, first, other, true).unwrap_or_else(|e| e),
            Self::MemberTypeQualifier(kind) => return format!("compiler.err.unexpected.type: kindname.class,kindname.package, kindname.{kind}"),
            Self::ConstructorQualifier(kind) => {
                return format!("compiler.err.unexpected.type: kindname.class, kindname.{kind}");
            }
            Self::ParameterizedStaticReference => return "compiler.err.invalid.mref: kindname.method, (compiler.misc.static.mref.with.targs)".into(),
            Self::GenericArray => return DeclarationError::GenericArray.message(true),
            Self::UnexpectedFunctional(kind) => return format!("compiler.err.unexpected.{kind}"),
            Self::AnonymousDiamondSource(ty) => return format!(
                "compiler.err.cant.apply.diamond.1: {}, (compiler.misc.feature.not.supported.in.source: (compiler.misc.feature.diamond.and.anon.class), {}, 9)",
                TypePrinter::new(classes).print(ty), classes.source_level
            ),
            Self::NonGenericDiamond(name) => {
                let owner = TypePrinter::new(classes).print(name);
                return format!("compiler.err.cant.apply.diamond.1: {owner}, (compiler.misc.diamond.non.generic: {owner})");
            }
            Self::TypeTestOperand(Type::Void) => return DeclarationError::IllegalStartOfType.message(true),
            Self::PatternSwitchDisabled => return DeclarationError::Feature(
                "pattern.switch", classes.source_level, 21
            ).message(true),
            Self::InvalidSelector(ty) => return format!("compiler.err.selector.type.not.allowed: {}", TypePrinter::new(classes).print(ty)),
            Self::PrimitivePatternsDisabled => return "compiler.err.preview.feature.disabled.plural: (compiler.misc.feature.primitive.patterns)".into(),
            Self::PrimitivePatternTarget(ty) => return DeclarationError::ReferenceTypeRequired(
                TypePrinter::new(classes).print(ty)
            ).message(true),
            Self::TypeTestOperand(ty) => return format!(
                "compiler.err.type.found.req: {}, (compiler.misc.type.req.ref)",
                TypePrinter::new(classes).print(ty)
            ),
            Self::ArrayRequired(ty) => {
                return format!(
                    "compiler.err.array.req.but.found: {}",
                    TypePrinter::new(classes).print(ty)
                );
            }
            Self::ForeachNotApplicable(ty) => {
                return format!(
                    "compiler.err.foreach.not.applicable.to.type: {}, (compiler.misc.type.req.array.or.iterable)",
                    TypePrinter::new(classes).print(ty)
                );
            }
            Self::IllegalInitializer(ty) => {
                return format!(
                    "compiler.err.illegal.initializer.for.type: {}",
                    ty.as_ref().map_or("compiler.misc.type.none".into(), |ty| TypePrinter::new(
                        classes
                    )
                    .print(ty))
                );
            }
            Self::EnumSuperCall(name) => {
                return format!(
                    "compiler.err.call.to.super.not.allowed.in.enum.ctor: {}",
                    TypePrinter::new(classes).class_name(name)
                );
            }
            Self::ExactTypeRequired(ty) => {
                return format!(
                    "compiler.err.type.found.req: {}, (compiler.misc.type.req.exact)",
                    TypePrinter::new(classes).print(ty)
                );
            }
            Self::CompletionFailure(name) => return completion_failure(name, true),
            Self::HiddenImport => return String::new(),
            Self::BadClass(name) | Self::FlowBadClass(name) => {
                return classes.bad_class_message(name, true);
            }
            BodyError::BadSource(binary) => {
                return classes.bad_sources[binary].message(binary, true);
            }
            BodyError::LocalInStatic(name) => return format!("compiler.err.local.cant.be.inst.static: kindname.class, {name}"),
            BodyError::StaticTypeVariable(name) => return static_type_variable(name, true),
            BodyError::InvalidCapture(kind, name) => return kind.message(name, true),
            BodyError::SwitchFlow(code) => return (*code).into(),
            BodyError::InitializerCompletion => {
                return "compiler.err.initializer.must.be.able.to.complete.normally".into();
            }
            BodyError::IncompatibleLambdaParameters(_) => return "compiler.err.prob.found.req: (compiler.misc.incompatible.arg.types.in.lambda)".into(),
            BodyError::IncompatibleLambdaBlock => return "compiler.err.lambda.body.neither.value.nor.void.compatible".into(),
            BodyError::MissingReturnValue(result) => {
                return format!(
                    "compiler.err.prob.found.req: (compiler.misc.missing.ret.val: {})",
                    TypePrinter::new(classes).print(result)
                );
            }
            BodyError::MissingLambdaReturn(result, _) => return format!("compiler.err.prob.found.req: {}", missing_lambda_return(classes, result)),
            BodyError::MissingReturn => return "compiler.err.missing.ret.stmt".into(),
            BodyError::UnreachableStatement => return "compiler.err.unreachable.stmt".into(),
            BodyError::MethodDeclaration(message)
            | BodyError::RecordPattern { message, .. }
            | BodyError::Invocation(message)
            | BodyError::InvocationAfterArguments(message, _)
            | BodyError::RewrittenInvocation(message)
            | BodyError::AnonymousConstructor { message, .. }
            | BodyError::FlowException(message)
            | BodyError::LambdaException(message, _)
            | BodyError::Exception(message) => {
                return message.clone();
            }
            BodyError::NonStaticVariable(name) => {
                return format!("compiler.err.non-static.cant.be.ref: kindname.variable, {name}");
            }
            BodyError::NonStaticMethod(symbol) => {
                return format!("compiler.err.non-static.cant.be.ref: kindname.method, {symbol}");
            }
            BodyError::Assignment(error, name) => return error.message(name, true),
            BodyError::VoidTarget(error, lambda) => {
                return format!("compiler.err.prob.found.req: {}", error.reason(lambda.is_some(), true));
            }
            BodyError::EnumStaticReference => return "compiler.err.illegal.enum.static.ref".into(),
            BodyError::Dereference(ty) => {
                return format!(
                    "compiler.err.cant.deref: {}",
                    TypePrinter::new(classes).print(ty)
                );
            }
            BodyError::VoidNotAllowed => return "compiler.err.void.not.allowed.here".into(),
            BodyError::InitializedBeforeConstructor(name) => return format!("compiler.err.cant.assign.initialized.before.ctor.called: {name}"),
            BodyError::FlexibleConstructorsDisabled if classes.compiler_level < 25 => return "compiler.err.preview.feature.disabled: (compiler.misc.feature.flexible.constructors)".into(),
            BodyError::FlexibleConstructorsDisabled => return format!("compiler.err.feature.not.supported.in.source: (compiler.misc.feature.flexible.constructors), {}, 25", classes.source_level),
            BodyError::NonCanonicalConstructor(name) => {
                let key = if classes.compiler_level < 22 {
                    "first.statement.must.be.call.to.another.constructor"
                } else {
                    "non.canonical.constructor.invoke.another.constructor"
                };
                return format!("compiler.err.{key}: {}", classes.qualified_name(name));
            }
            BodyError::ConstructorPlacement(error, _) => return match error {
                ConstructorPlacement::Outside => "compiler.err.call.must.only.appear.in.ctor".into(),
                ConstructorPlacement::Nested => "compiler.err.ctor.calls.not.allowed.here".into(),
                ConstructorPlacement::Redundant => "compiler.err.redundant.superclass.init".into(),
                ConstructorPlacement::Return(_) => "compiler.err.return.before.superclass.initialized".into(),
                ConstructorPlacement::First(own) => format!("compiler.err.call.must.be.first.stmt.in.ctor: {}", if *own { "this" } else { "super" }),
            },
            BodyError::BeforeConstructor(name) => {
                return format!("compiler.err.cant.ref.before.ctor.called: {name}");
            }
            BodyError::NotEnclosingClass(class) => {
                return format!(
                    "compiler.err.not.encl.class: {}",
                    classes.qualified_name(class)
                );
            }
            BodyError::NonDenotableEnclosing(ty) => {
                return format!(
                    "compiler.err.enclosing.class.type.non.denotable: {}",
                    TypePrinter::new(classes).print(ty)
                );
            }
            Self::IllegalQualifiedSuper(binary) => return format!("compiler.err.illegal.qual.not.icls: {}", classes.qualified_name(binary)),
            Self::AnonymousInterfaceQualifier => return "compiler.err.anon.class.impl.intf.no.qual.for.new".into(),
            Self::AnonymousInterfaceArgs => return "compiler.err.anon.class.impl.intf.no.args".into(),
            Self::AnonymousInterfaceTypeArgs => return "compiler.err.anon.class.impl.intf.no.typeargs".into(),
            Self::StaticMemberOfParameterizedType => return DeclarationError::StaticMemberOfParameterizedType.message(true),
            BodyError::QualifiedNewOfStatic(class) => {
                return format!(
                    "compiler.err.qualified.new.of.static.class: {}",
                    classes.qualified_name(class)
                );
            }
            BodyError::NoEnclosingInstance(class) => return no_enclosing_instance(classes, class, true),
            BodyError::EnclosingInstanceRequired(class) => {
                return format!(
                    "compiler.err.encl.class.required: {}",
                    classes.qualified_name(class)
                );
            }
            BodyError::ImplicitParameterType(error) => return error.raw_message(classes),
            BodyError::ReceiverMember(member, owner) => return receiver_member(classes, member, owner, true),
            BodyError::InaccessibleEnclosingType(member, owner) => {
                return format!("compiler.err.not.def.access.class.intf.cant.access: {member}, {owner}");
            }
            BodyError::InaccessibleMember(name, owner, flags) => {
                return member_access_message(name, owner, *flags, true);
            }
            BodyError::AmbiguousField(name, [first, second]) => {
                return format!(
                    "compiler.err.ref.ambiguous: {name}, kindname.variable, {name}, {}, kindname.variable, {name}, {}",
                    classes.qualified_name(first),
                    classes.qualified_name(second)
                );
            }
            BodyError::Operator(op, operands) => {
                let mut printer = TypePrinter::new(classes);
                let operands: Vec<_> = operands.iter().map(|t| printer.print(t)).collect();
                let suffix = if operands.len() == 2 { ".1" } else { "" };
                return format!(
                    "compiler.err.operator.cant.be.applied{suffix}: {op}, {}",
                    operands.join(", ")
                );
            }
            BodyError::InitializerReference(kind) => {
                return format!("compiler.err.illegal.{}", kind.key());
            }
            BodyError::FunctionalTarget(reason) => return format!("compiler.err.prob.found.req: {reason}"),
            BodyError::InferredArgument(mismatch) => {
                let (reason, clauses) = mismatch.diagnostic(classes);
                return format!("compiler.err.prob.found.req: {reason}{clauses}");
            }
            BodyError::Inference(reason, clauses) | BodyError::TargetMismatch {reason, clauses, ..} => {
                return format!("compiler.err.prob.found.req: {reason}{clauses}");
            }
            BodyError::Incomparable(left, right) => {
                let mut printer = TypePrinter::new(classes);
                return format!(
                    "compiler.err.incomparable.types: {}, {}",
                    printer.print(left),
                    printer.print(right)
                );
            }
            BodyError::TypeMismatch(from, to)
            | BodyError::LambdaReturn(from, to, _) => (from, to),
        };
        format!(
            "compiler.err.prob.found.req: {}",
            self.mismatch_detail(classes, from, to)
        )
    }

    pub(crate) fn mismatch_detail(&self, classes: &Classes<'_>, from: &Type, to: &Type) -> String {
        let _names = names::NameScope::enter(classes, |names| {
            names.add(classes, from);
            names.add(classes, to);
        });
        let key = if from.numeric() && to.numeric() {
            "possible.loss.of.precision"
        } else {
            "inconvertible.types"
        };
        let mut printer = TypePrinter::new(classes);
        let mismatch = format!(
            "(compiler.misc.{key}: {}, {})",
            printer.print(from),
            printer.print(to)
        );
        if matches!(self, BodyError::LambdaReturn(..)) {
            format!("(compiler.misc.incompatible.ret.type.in.lambda: {mismatch})")
        } else {
            mismatch
        }
    }
}

pub(crate) fn variable_owner(
    classes: &Classes<'_>,
    class: &crate::syntax::Class,
    raw: bool,
) -> (&'static str, String) {
    let kind = if class.definition.is_some() {
        "class"
    } else {
        class.diagnostic_kind()
    };
    let name = if class.anonymous.is_some() {
        anonymous_class_name(&class.name, raw)
    } else if raw {
        names::raw_symbol(classes, &class.name)
    } else {
        classes.display_name(&class.name, raw)
    };
    (kind, name)
}

fn no_enclosing_instance(classes: &Classes<'_>, name: &str, raw: bool) -> String {
    let name = match classes.source_class(name) {
        Some(class) if class.anonymous.is_some() => anonymous_class_name(name, raw),
        _ => classes.qualified_name(name),
    };
    diag!(raw, "compiler.err.no.encl.instance.of.type.in.scope", name)
}

pub(crate) fn duplicate_variable(
    name: &str,
    kind: &str,
    owner: &str,
    initializer: Option<bool>,
    raw: bool,
) -> String {
    if let Some(is_static) = initializer {
        let init = if is_static {
            "static.init"
        } else {
            "instance.init"
        };
        diag!(
            raw,
            "compiler.err.already.defined.in.clinit",
            crate::messages::kind(raw, "variable"),
            name,
            crate::messages::kind(raw, init),
            crate::messages::kind(raw, kind),
            owner
        )
    } else {
        diag!(
            raw,
            "compiler.err.already.defined",
            crate::messages::kind(raw, "variable"),
            name,
            crate::messages::kind(raw, kind),
            owner
        )
    }
}

pub fn method_symbol(classes: &Classes<'_>, method: &crate::syntax::Method, name: &str) -> String {
    display_method_symbol(classes, method, name, true)
}

pub fn display_method_symbol(
    classes: &Classes<'_>,
    method: &crate::syntax::Method,
    name: &str,
    qualified: bool,
) -> String {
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
    let printer = TypePrinter::new(classes).qualified(qualified);
    format_method_symbol(classes, method, name, &prefix, &params, printer)
}

/// Class type parameters precede constructor type parameters, as in javac's synthetic diamond
/// constructor.
pub fn diamond_constructor_symbol(
    classes: &Classes<'_>,
    owner: &crate::syntax::Class,
    method: &crate::syntax::Method,
    name: &str,
) -> String {
    let (prefix, params) = diamond_parameters(owner, method);
    format_method_symbol(
        classes,
        method,
        name,
        &prefix,
        &params,
        TypePrinter::new(classes),
    )
}

fn diamond_parameters(
    owner: &crate::syntax::Class,
    method: &crate::syntax::Method,
) -> (String, Vec<Type>) {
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
    let class_formals = owner
        .signature
        .as_deref()
        .and_then(crate::signature::formals)
        .map(|(formals, _)| {
            formals
                .iter()
                .map(|(n, _)| *n)
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let own = prefix.trim_start_matches('<').trim_end_matches('>');
    let prefix = match (class_formals.is_empty(), own.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("<{class_formals}>"),
        (true, false) => format!("<{own}>"),
        (false, false) => format!("<{class_formals},{own}>"),
    };
    (prefix, params)
}

/// A method of `owner` as javac's rich formatter prints it in a message with the classes of
/// `names`, or with `diamond` the synthetic diamond constructor.
pub(crate) fn simple_method_symbol(
    classes: &Classes<'_>,
    owner: &crate::syntax::Class,
    method: &crate::syntax::Method,
    diamond: bool,
    names: &names::SimpleNames,
) -> String {
    let (prefix, params) = if diamond {
        diamond_parameters(owner, method)
    } else {
        method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
            .unwrap_or_else(|| {
                (
                    String::new(),
                    method.params.iter().map(|(_, t)| t.clone()).collect(),
                )
            })
    };
    let name = if method.name == "<init>" {
        names.display_symbol(classes, &owner.name)
    } else {
        method.name.clone()
    };
    let printer = TypePrinter::new(classes).names(names);
    format_method_symbol(classes, method, &name, &prefix, &params, printer)
}

pub fn instantiated_method_symbol(
    classes: &Classes<'_>,
    method: &crate::syntax::Method,
    name: &str,
    params: &[Type],
) -> String {
    let prefix = method
        .binary_signature
        .as_deref()
        .and_then(crate::signature::warning_parameters)
        .map(|(prefix, _)| prefix)
        .unwrap_or_default();
    notes::members(|| {
        format_method_symbol(classes, method, name, &prefix, params, TypePrinter::new(classes))
    })
}

fn format_method_symbol<'a>(
    classes: &Classes<'_>,
    method: &crate::syntax::Method,
    name: &str,
    prefix: &str,
    params: &'a [Type],
    printer: TypePrinter<'a>,
) -> String {
    let print = || print_method_symbol(classes, method, name, prefix, params, printer);
    if classes.plain_from_raw() { notes::symbol(method, print) } else { print() }
}

fn print_method_symbol<'a>(
    classes: &Classes<'_>,
    method: &crate::syntax::Method,
    name: &str,
    prefix: &str,
    params: &'a [Type],
    mut printer: TypePrinter<'a>,
) -> String {
    let mut params = printer.print_types(params);
    if method.flags & crate::syntax::VARARGS != 0 && params.ends_with("[]") {
        params.truncate(params.len() - 2);
        params.push_str("...");
    }
    let prefix = if classes.disambiguate_tvars.get() && !prefix.is_empty() {
        format!(
            "<{}>",
            names::type_parameters(
                classes,
                prefix.trim_start_matches('<').trim_end_matches('>')
            )
        )
    } else {
        prefix.into()
    };
    format!("{prefix}{name}({params})")
}

pub fn print_types(classes: &Classes<'_>, types: &[Type]) -> String {
    TypePrinter::new(classes).print_types(types)
}

pub(crate) struct TypePrinter<'a> {
    classes: &'a Classes<'a>,
    captures: Vec<&'a CapturedType>,
    capture_base: usize,
    qualified: bool,
    plain: bool,
    simple: bool,
    names: Option<&'a names::SimpleNames>,
    /// Inside a raw capture's wildcard, which javac prints with `toString`.
    wildcard_text: bool,
}

impl<'a> TypePrinter<'a> {
    pub fn new(classes: &'a Classes<'a>) -> Self {
        Self {
            classes,
            captures: Vec::new(),
            capture_base: 0,
            qualified: true,
            plain: false,
            simple: false,
            names: None,
            wildcard_text: false,
        }
    }

    pub fn print_types(&mut self, types: &'a [Type]) -> String {
        types
            .iter()
            .map(|ty| self.print(ty))
            .collect::<Vec<_>>()
            .join(",")
    }

    pub(crate) fn plain(mut self) -> Self {
        self.plain = true;
        self.qualified = false;
        self
    }

    /// `plain` with the class names of javac's rich formatter, for a message in which no two
    /// classes share a simple name.
    pub(crate) fn simple(mut self) -> Self {
        self.simple = true;
        self.plain()
    }

    /// Prints class names as javac's rich formatter does in a message with the classes of `names`.
    pub(crate) fn names(mut self, names: &'a names::SimpleNames) -> Self {
        self.names = Some(names);
        self
    }

    /// Numbers the captures it prints after `count` others the message shows.
    pub(crate) fn captures_after(mut self, count: usize) -> Self {
        self.capture_base = count;
        self
    }

    /// The captures printed so far.
    pub(crate) fn capture_count(&self) -> usize {
        self.captures.len()
    }

    pub fn qualified(mut self, enabled: bool) -> Self {
        self.qualified = enabled;
        self
    }

    pub(crate) fn class_name(&self, binary: &str) -> String {
        if let Some(names) = self.names {
            names.display(self.classes, binary)
        } else if self.simple {
            names::SimpleNames::new(true).display(self.classes, binary)
        } else if self.qualified
            && let Some(names) = self.classes.simple_names()
        {
            names.borrow().display(self.classes, binary)
        } else {
            self.classes.display_name(binary, self.qualified)
        }
    }

    pub fn print(&mut self, ty: &'a Type) -> String {
        if let Type::Object(class) | Type::Parameterized(class, _) = ty
            && !class.annotations().is_empty()
            && self.annotations_shown()
        {
            let plain = self.print_unannotated(ty);
            return format!("{} {plain}", class.annotations().join(" "));
        }
        self.print_unannotated(ty)
    }

    /// javac 25's printer leaves type annotations out; `Type.toString` keeps them.
    fn annotations_shown(&self) -> bool {
        self.classes.compiler_level < 25 || self.wildcard_text
    }

    fn print_unannotated(&mut self, ty: &'a Type) -> String {
        if self.classes.plain_from_raw()
            && matches!(ty, Type::Variable(..) | Type::Capture(_) | Type::Intersection(_))
        {
            if let Type::Variable(name, bound) = ty
                && let Some((scope, name)) = notes::scoped_variable(name)
            {
                return notes::declared_in(scope, || {
                    let ty = Type::Variable(name.into(), bound.clone());
                    TypePrinter::new(self.classes).print(&ty)
                });
            }
            let text = self.print_type(ty);
            return notes::of_type(ty, &text);
        }
        self.print_type(ty)
    }

    fn print_type(&mut self, ty: &'a Type) -> String {
        match ty {
            Type::Object(name) => {
                if name.contains('$')
                    && let Some(class) = self.classes.find(name).ok().flatten()
                    && let Some(anon) = &class.anonymous
                {
                    let parent = match anon.generic_parent.get() {
                        Some(ty) => self.print(ty),
                        None => self.class_name(class.anonymous_parent()),
                    };
                    return format!("compiler.misc.anonymous.class: {parent}");
                }
                // javac's erroneous type for a simple name has no package.
                if self.classes.recover_missing
                    && let Some((package, simple)) = name.rsplit_once('/')
                    && matches!(self.classes.find(name), Ok(None))
                    && self.classes.has_package(package, false).unwrap_or(false)
                {
                    return self.class_name(simple);
                }
                self.class_name(name)
            }
            Type::Error(Some(original)) => self.print(original),
            Type::Error(None) => "<any>".into(),
            Type::None => "compiler.misc.type.none".into(),
            // javac's erroneous type for a missing generic class prints as `<any>`.
            Type::Parameterized(name, _)
                if self.classes.recover_missing && matches!(self.classes.find(name), Ok(None)) =>
            {
                "<any>".into()
            }
            Type::Parameterized(name, args) => {
                let name = self.class_name(name);
                self.parameterized(name, args)
            }
            Type::Member(outer, inner) if outer.type_variable() => self.print(inner),
            Type::Member(outer, inner) => {
                let binary = inner.class_name().unwrap();
                let simple = self
                    .classes
                    .find(&binary)
                    .ok()
                    .flatten()
                    .and_then(|c| c.member_name.as_deref())
                    .unwrap_or_else(|| binary.rsplit('$').next().unwrap());
                let member = if let Type::Parameterized(_, args) = inner.as_ref() {
                    self.parameterized(simple.into(), args)
                } else {
                    simple.into()
                };
                format!("{}.{member}", self.print_outer(outer))
            }
            Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE) => {
                name.rsplit('.').next().unwrap().to_owned()
            }
            Type::Variable(name, bound) => self
                .classes
                .simple_names()
                .and_then(|names| names.borrow().variable(name, bound).map(str::to_owned))
                .unwrap_or_else(|| name.to_string()),
            Type::Inference(index) => format!("\u{1}{index}"),
            // javac prints the dimensions from the outermost, each after its annotations.
            Type::Array(..) => {
                let mut dimensions = vec![];
                let mut element = ty;
                while let Type::Array(inner, annotations) = element {
                    dimensions.push(annotations.list());
                    element = inner;
                }
                let mut text = self.print(element);
                let shown = self.annotations_shown();
                for annotations in dimensions {
                    if shown && !annotations.is_empty() {
                        text.push(' ');
                        text.push_str(&annotations.join(" "));
                        text.push(' ');
                    }
                    text.push_str("[]");
                }
                text
            }
            Type::Wildcard => "?".into(),
            Type::Extends(bound) => format!("? extends {}", self.print(bound)),
            Type::Super(bound) => format!("? super {}", self.print(bound)),
            Type::Capture(c) => {
                let names = self.classes.simple_names().map(|n| n.borrow());
                // Captures not collected beforehand are numbered after the collected ones.
                // Captures of another capture conversion follow the message's own.
                let (names, collected) = if self.capture_base > 0 {
                    (None, self.capture_base)
                } else {
                    let collected = names.as_ref().map_or(0, |n| n.capture_count());
                    (names, collected)
                };
                let index = names
                    .and_then(|names| names.capture_index(c))
                    .or_else(|| {
                        self.captures
                            .iter()
                            .position(|other| *other == c.as_ref())
                            .map(|i| collected + i)
                    })
                    .unwrap_or_else(|| {
                        self.captures.push(c);
                        collected + self.captures.len() - 1
                    });
                if self.plain {
                    return format!("CAP#{}", index + 1);
                }
                if let Some(i) = self
                    .classes
                    .simple_names()
                    .and_then(|names| names.borrow().abbreviated_capture(c))
                {
                    return format!("compiler.misc.captured.type: {}", i + 1);
                }
                let outer = std::mem::replace(&mut self.wildcard_text, true);
                let wildcard = self.print(&c.wildcard);
                self.wildcard_text = outer;
                format!("compiler.misc.type.captureof: {}, {wildcard}", index + 1)
            }
            Type::Intersection(bounds) => {
                // javac's `makeIntersectionType` places Object first when the first component is an
                // interface.
                let interface = bounds
                    .first()
                    .and_then(Type::class_name)
                    .and_then(|name| self.classes.find(&name).ok().flatten())
                    .is_some_and(|class| class.flags & crate::syntax::INTERFACE != 0);
                interface
                    .then(|| self.class_name("java/lang/Object"))
                    .into_iter()
                    .chain(bounds.iter().map(|t| self.print(t)))
                    .collect::<Vec<_>>()
                    .join("&")
            }
            Type::Boolean => "boolean".into(),
            Type::Byte => "byte".into(),
            Type::Char => "char".into(),
            Type::Short => "short".into(),
            Type::Int => "int".into(),
            Type::Long => "long".into(),
            Type::Float => "float".into(),
            Type::Double => "double".into(),
            Type::Void => "void".into(),
            Type::Null if self.plain => crate::messages::text("compiler.misc.type.null", &[]),
            Type::Null => "compiler.misc.type.null".into(),
        }
    }

    /// The enclosing type of a member type. When its arguments are the type parameters of
    /// its class, they name those parameters, which the member's own may shadow.
    fn print_outer(&mut self, outer: &'a Type) -> String {
        if let Type::Parameterized(class, args) = outer
            && let Some(names) = self.classes.simple_names()
            && !names.borrow().class_variables.is_empty()
            && let Some(declared) = self.classes.find(class).ok().flatten()
            && let Some((formals, _)) =
                declared.signature.as_deref().and_then(crate::signature::formals)
            && formals.len() == args.len()
            && formals
                .iter()
                .zip(args)
                .all(|((name, _), arg)| matches!(arg, Type::Variable(v, _) if **v == **name))
        {
            let names = names.borrow();
            let args = formals
                .iter()
                .map(|(name, _)| {
                    names.class_variable(&declared.name, name).unwrap_or(name).to_owned()
                })
                .collect::<Vec<_>>()
                .join(",");
            return format!("{}<{args}>", self.class_name(class));
        }
        self.print(outer)
    }

    fn parameterized(&mut self, name: String, args: &'a [Type]) -> String {
        let args = args
            .iter()
            .map(|t| self.print(t))
            .collect::<Vec<_>>()
            .join(",");
        format!("{name}<{args}>")
    }
}

pub(crate) fn missing_symbol(kind: &str, name: &str, location: Option<(&str, &str)>) -> String {
    use crate::messages::kind as kind_name;
    match location {
        None => msg!("compiler.err.cant.resolve", kind_name(false, kind), name),
        Some((location, owner)) => msg!(
            "compiler.err.cant.resolve.location",
            kind_name(false, kind),
            name,
            "",
            "",
            msg!("compiler.misc.location", kind_name(false, location), owner)
        ),
    }
}

/// Class name as rendered in javac's `compiler.misc.location`.
pub(crate) fn location_name(classes: &Classes, owner: &Class, qualified: bool) -> String {
    if let Some(local) = &owner.local {
        local.name.clone()
    } else if qualified {
        classes.qualified_name(&owner.name)
    } else {
        declared_type(classes, owner)
    }
}

/// The type of `owner` with its own type parameters.
pub(crate) fn declared_type(classes: &Classes, owner: &Class) -> String {
    let print = || TypePrinter::new(classes).print(&owner.declaration_type());
    match classes.plain_from_raw() {
        true => notes::within(where_clauses::Declaration(owner, None), print),
        false => print(),
    }
}

pub(crate) fn receiver_member(classes: &Classes<'_>, member: &str, owner: &str, raw: bool) -> String {
    let location = if raw {
        classes.qualified_name(owner)
    } else {
        TypePrinter::new(classes).plain().class_name(owner)
    };
    if let Some((package, _)) = owner.rsplit_once('/')
        && let Ok(graph) = classes.system_modules()
        && let Some(reason) = graph.access_reason(package, raw)
    {
        return crate::messages::diag!(
            raw,
            "compiler.err.not.def.access.class.intf.cant.access.reason",
            member,
            location,
            package.replace('/', "."),
            reason
        );
    }
    crate::messages::diag!(raw, "compiler.err.not.def.access.class.intf.cant.access", member, location)
}
