pub(crate) mod bounds;
pub(crate) mod keys;
pub(crate) mod layout;
pub(crate) mod names;
pub(crate) mod where_clauses;
use crate::classpath::Classes;
use crate::syntax::{CapturedType, Class, STATIC, Statement, Type};
use std::fmt::Write;

pub(crate) fn member_access_message(name: &str, owner: &str, flags: u16, raw: bool) -> String {
    use crate::syntax::{PRIVATE, PROTECTED};
    let access = match flags & (PRIVATE | PROTECTED) {
        0 => None,
        PRIVATE => Some("private"),
        _ => Some("protected"),
    };
    match (access, raw) {
        (Some(access), true) => format!("compiler.err.report.access: {name}, {access}, {owner}"),
        (Some(access), false) => format!("{name} has {access} access in {owner}"),
        (None, true) => format!("compiler.err.not.def.public.cant.access: {name}, {owner}"),
        (None, false) => {
            format!("{name} is not public in {owner}; cannot be accessed from outside package")
        }
    }
}

pub(crate) fn anonymous_class_name(binary: &str, raw: bool) -> String {
    let binary = binary.replace('/', ".");
    if raw {
        format!("compiler.misc.anonymous.class: {binary}")
    } else {
        format!("<anonymous {binary}>")
    }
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
    UnclosedChar,
    CharLineEnd,
    UnclosedString,
    TextBlockOpen,
    UnclosedTextBlock,
    IllegalUnicodeEscape,
}

impl LexicalError {
    pub fn message(&self, raw: bool) -> String {
        let (key, label) = match self {
            Self::IllegalChar(ch) => {
                return if raw {
                    format!("compiler.err.illegal.char: {ch}")
                } else {
                    format!("illegal character: '{ch}'")
                };
            }
            Self::IllegalDot => ("illegal.dot", "illegal '.'"),
            Self::NonasciiDigit => ("illegal.nonascii.digit", "illegal non-ASCII digit"),
            Self::IllegalEscape => ("illegal.esc.char", "illegal escape character"),
            Self::EmptyChar => ("empty.char.lit", "empty character literal"),
            Self::UnclosedChar => ("unclosed.char.lit", "unclosed character literal"),
            Self::CharLineEnd => (
                "illegal.line.end.in.char.lit",
                "illegal line end in character literal",
            ),
            Self::UnclosedString => ("unclosed.str.lit", "unclosed string literal"),
            Self::TextBlockOpen => (
                "illegal.text.block.open",
                "illegal text block open delimiter sequence, missing line terminator",
            ),
            Self::UnclosedTextBlock => ("unclosed.text.block", "unclosed text block"),
            Self::IllegalUnicodeEscape => ("illegal.unicode.esc", "illegal unicode escape"),
        };
        if raw {
            format!("compiler.err.{key}")
        } else {
            label.into()
        }
    }
}

pub enum NumberError {
    Underscore,
    InvalidBinary,
    BinaryDigit,
    InvalidHex,
    MalformedFloat,
    FloatOverflow,
    FloatUnderflow,
    IntegerRange(String),
}

impl NumberError {
    fn message(&self, raw: bool) -> String {
        let (key, description) = match self {
            Self::Underscore => ("illegal.underscore", "illegal underscore"),
            Self::BinaryDigit => (
                "illegal.digit.in.binary.literal",
                "illegal digit in a binary literal",
            ),
            Self::InvalidBinary => ("invalid.binary.number", "invalid binary number"),
            Self::InvalidHex => ("invalid.hex.number", "invalid hexadecimal number"),
            Self::MalformedFloat => ("malformed.fp.lit", "malformed floating-point literal"),
            Self::FloatOverflow => ("fp.number.too.large", "floating-point number too large"),
            Self::FloatUnderflow => ("fp.number.too.small", "floating-point number too small"),
            Self::IntegerRange(value) => {
                return if raw {
                    format!("compiler.err.int.number.too.large: {value}")
                } else {
                    format!("integer number too large: {value}")
                };
            }
        };
        if raw {
            format!("compiler.err.{key}")
        } else {
            description.to_owned()
        }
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
    NonStaticMemberType(String),
    SizedArrayInitializer,
    MissingArrayDimension,
    ConflictingModifiers(&'static str, &'static str),
    IllegalModifier(String),
    /// javac's parser-side `checkNoMods`.
    ModifierNotAllowed(String),
    RepeatedModifier,
    RecordPatternAnnotation,
    DefaultLabelNotAllowed,
    SwitchCaseUnexpectedStatement,
    NativeBody,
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
    /// Method or lambda whose parameters are checked before the rest of the declaration.
    VoidParameter(usize),
    RestrictedType(String, RestrictedUse),
    LambdaParameters(&'static str),
    UnderscoreAsIdentifier(bool),
    UnderscoreNotVariable,
    UnderscoreBrackets,
    UnnamedPreviewDisabled,
    UnnamedClassPreview,
    UnnamedClassPackage,
    MissingUnnamedInitializer,
    KeywordAsIdentifier(&'static str),
}

/// Token as rendered in diagnostics by javac's `TokenKind.toString`.
fn token_name(token: &str, raw: bool) -> String {
    match token {
        "<identifier>" if raw => "token.identifier".into(),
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
                | Self::UnnamedClassPackage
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
                | Self::ElseWithoutIf
                | Self::FinallyWithoutTry
                | Self::CatchWithoutTry
                | Self::EnumConstantExpected
                | Self::EnumConstantNotExpected
                | Self::EnumGeneric
                | Self::ExtraneousSemicolon
                | Self::VariableNotAllowed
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
                match (names.as_slice(), raw) {
                    ([one], true) => format!("compiler.err.expected: {one}"),
                    (names, true) => {
                        format!("compiler.err.expected{}: {}", names.len(), names.join(", "))
                    }
                    ([one], false) => format!("{one} expected"),
                    ([first, second], false) => format!("{first} or {second} expected"),
                    ([init @ .., last], false) => format!("{}, or {last} expected", init.join(", ")),
                    ([], false) => unreachable!(),
                }
            }
            (Self::StatementNotExpected, true) => "compiler.err.statement.not.expected".into(),
            (Self::StatementNotExpected, false) => "statement not expected here".into(),
            (Self::PrematureEof, true) => "compiler.err.premature.eof".into(),
            (Self::PrematureEof, false) => "reached end of file while parsing".into(),
            (Self::ExpectedTypeOrMember, true) => {
                "compiler.err.class.method.or.field.expected".into()
            }
            (Self::ExpectedTypeOrMember, false) => {
                "class, interface, annotation type, enum, record, method or field expected".into()
            }
            (Self::ExpectedTopLevel(release), _) => {
                let mut kinds = vec!["class".into(), "interface".into(), "enum".into()];
                if *release >= 16 {
                    kinds.push("record".into());
                }
                Self::Expected(kinds).message(raw)
            }
            (Self::VariableNotAllowed, true) => "compiler.err.variable.not.allowed".into(),
            (Self::VariableNotAllowed, false) => "variable declaration not allowed here".into(),
            (Self::EnumConstantExpected, true) => "compiler.err.enum.constant.expected".into(),
            (Self::EnumConstantExpected, false) => "enum constant expected here".into(),
            (Self::EnumConstantNotExpected, true) => "compiler.err.enum.constant.not.expected".into(),
            (Self::EnumConstantNotExpected, false) => "enum constant not expected here".into(),
            (Self::EnumGeneric, true) => "compiler.err.enum.cant.be.generic".into(),
            (Self::EnumGeneric, false) => "enums cannot be generic".into(),
            (Self::ExtraneousSemicolon, true) => "compiler.err.extraneous.semicolon".into(),
            (Self::ExtraneousSemicolon, false) => "extraneous semicolon".into(),
            (Self::ElseWithoutIf, true) => "compiler.err.else.without.if".into(),
            (Self::ElseWithoutIf, false) => "'else' without 'if'".into(),
            (Self::FinallyWithoutTry, true) => "compiler.err.finally.without.try".into(),
            (Self::FinallyWithoutTry, false) => "'finally' without 'try'".into(),
            (Self::CatchWithoutTry, true) => "compiler.err.catch.without.try".into(),
            (Self::CatchWithoutTry, false) => "'catch' without 'try'".into(),
            (Self::CaseLabelEnd, _) => Self::Expected(vec![":".into(), "->".into()]).message(raw),
            (Self::IllegalStartOfType | Self::EmptyTypeArguments | Self::MissingPatternType, true) => {
                "compiler.err.illegal.start.of.type".into()
            }
            (Self::IllegalStartOfType | Self::EmptyTypeArguments | Self::MissingPatternType, false) => {
                "illegal start of type".into()
            }
            (Self::VoidParameter(_), true) => "compiler.err.void.not.allowed.here".into(),
            (Self::VoidParameter(_), false) => "'void' type not allowed here".into(),
            (Self::ParenthesizedQualifier, true) => {
                "compiler.err.illegal.parenthesized.expression".into()
            }
            (Self::ParenthesizedQualifier, false) => {
                "illegal parenthesized type or package name".into()
            }
            (Self::NotStatement(_), true) => "compiler.err.not.stmt".into(),
            (Self::NotStatement(_), false) => "not a statement".into(),
            (Self::ConditionEnd, _) => Self::Expected(vec![")".into()]).message(raw),
            (Self::ParameterDelimiter, true) => "compiler.err.expected3: ',', ')', '['".into(),
            (Self::ParameterDelimiter, false) => "expected ',', ')' or '['".into(),
            (Self::MissingType, true) => "compiler.err.illegal.start.of.type".into(),
            (Self::MissingType, false) => "illegal start of type".into(),
            (Self::VarargsNotLast, true) => "compiler.err.varargs.must.be.last".into(),
            (Self::VarargsNotLast, false) => "varargs parameter must be last".into(),
            (Self::VarargsOldArray, true) => "compiler.err.varargs.and.old.array.syntax".into(),
            (Self::VarargsOldArray, false) => "array brackets after varargs parameter".into(),
            (Self::RecordInstanceInitializer, true) => "compiler.err.instance.initializer.not.allowed.in.records".into(),
            (Self::RecordInstanceInitializer, false) => "instance initializers not allowed in records".into(),
            (Self::RecordComponentModifiers, true) => "compiler.err.record.cant.declare.field.modifiers".into(),
            (Self::RecordComponentModifiers, false) => "record components cannot have modifiers".into(),
            (Self::RecordInstanceField, true) => "compiler.err.record.cannot.declare.instance.fields".into(),
            (Self::RecordInstanceField, false) => "field declaration must be static\n  (consider replacing field with record component)".into(),
            (Self::RecordOldArray, true) => {
                "compiler.err.record.component.and.old.array.syntax".into()
            }
            (Self::RecordOldArray, false) => "array brackets after record component".into(),
            (Self::MissingImportDot, true) => "compiler.err.expected: '.'".into(),
            (Self::MissingImportDot, false) => "expected '.' in import".into(),
            (Self::MissingSemicolon, true) => "compiler.err.expected: ';'".into(),
            (Self::MissingSemicolon, false) => "expected ';'".into(),
            (Self::BadFileName(name), true) => format!("compiler.err.bad.file.name: {name}"),
            (Self::BadFileName(name), false) => format!("bad file name: {name}"),
            (Self::MissingReturnType, true) => "compiler.err.invalid.meth.decl.ret.type.req".into(),
            (Self::MissingReturnType, false) => "invalid method declaration; return type required".into(),
            (Self::MissingIdentifier | Self::MissingBindingName, true) => "compiler.err.expected: token.identifier".into(),
            (Self::MissingIdentifier | Self::MissingBindingName, false) => "<identifier> expected".into(),
            (Self::ResourceVariableExpected, true) => {
                "compiler.err.try.with.resources.expr.needs.var".into()
            }
            (Self::ResourceVariableExpected, false) => "expected a resource variable".into(),
            (Self::PlainTry, true) => {
                "compiler.err.try.without.catch.finally.or.resource.decls".into()
            }
            (Self::PlainTry, false) => {
                "try requires a catch, finally or resource declaration".into()
            }
            (Self::MissingAnnotationElementValue, true) => "compiler.err.annotation.missing.element.value".into(),
            (Self::MissingAnnotationElementValue, false) => "annotation is missing element value".into(),
            (Self::MissingExpression | Self::ErroneousExpression, true) => {
                "compiler.err.illegal.start.of.expr".into()
            }
            (Self::MissingExpression | Self::ErroneousExpression, false) => {
                "expected an expression".into()
            }
            (Self::RepeatedAnnotationTarget, true) => {
                "compiler.err.repeated.annotation.target".into()
            }
            (Self::RepeatedAnnotationTarget, false) => "duplicate annotation target".into(),
            (Self::AnnotationMemberType, true) => {
                "compiler.err.invalid.annotation.member.type".into()
            }
            (Self::AnnotationMemberType, false) => "invalid annotation element type".into(),
            (Self::AnnotationParameters, true) => {
                "compiler.err.intf.annotation.members.cant.have.params".into()
            }
            (Self::AnnotationParameters, false) => {
                "annotation elements cannot have parameters".into()
            }
            (Self::AnnotationTypeParameters, true) => {
                "compiler.err.intf.annotation.members.cant.have.type.params".into()
            }
            (Self::AnnotationTypeParameters, false) => {
                "annotation elements cannot have type parameters".into()
            }
            (Self::AnnotationThrows, true) => {
                "compiler.err.throws.not.allowed.in.intf.annotation".into()
            }
            (Self::AnnotationThrows, false) => {
                "annotation elements cannot declare exceptions".into()
            }
            (Self::GenericAnnotation(name), true) => {
                format!("compiler.err.intf.annotation.cant.have.type.params: {name}")
            }
            (Self::GenericAnnotation(name), false) => {
                format!("annotation interface {name} cannot be generic")
            }
            (Self::AnnotationExtends, true) => "compiler.err.cant.extend.intf.annotation".into(),
            (Self::AnnotationExtends, false) => "'extends' not allowed for @interfaces".into(),
            (Self::DefaultOutsideAnnotation, true) => {
                "compiler.err.default.allowed.in.intf.annotation.member".into()
            }
            (Self::DefaultOutsideAnnotation, false) => {
                "default value only allowed in an annotation interface declaration".into()
            }
            (Self::AnnotatedClassLiteral, true) => {
                "compiler.err.no.annotations.on.dot.class".into()
            }
            (Self::AnnotatedClassLiteral, false) => {
                "no annotations are allowed in the type of a class literal".into()
            }
            (Self::ThisAsIdentifier, true) => "compiler.err.this.as.identifier".into(),
            (Self::ThisAsIdentifier, false) => {
                "as of release 8, 'this' is allowed as the parameter name for the receiver type only\n  which has to be the first parameter, and cannot be a lambda parameter".into()
            }
            (Self::WrongReceiver, true) => "compiler.err.wrong.receiver".into(),
            (Self::WrongReceiver, false) => "wrong receiver parameter name".into(),
            (Self::VarargsAndReceiver, true) => "compiler.err.varargs.and.receiver".into(),
            (Self::VarargsAndReceiver, false) => {
                "varargs notation not allowed on receiver parameter".into()
            }
            (Self::ArrayAndReceiver, true) => "compiler.err.array.and.receiver".into(),
            (Self::ArrayAndReceiver, false) => {
                "legacy array notation not allowed on receiver parameter".into()
            }
            (Self::InterfaceMethodBody, true) => "compiler.err.intf.meth.cant.have.body".into(),
            (Self::InterfaceMethodBody, false) => {
                "interface abstract methods cannot have body".into()
            }
            (Self::ArrayDimensions, true) => "compiler.err.limit.dimensions".into(),
            (Self::ArrayDimensions, false) => "array exceeds JVM dimension limit".into(),
            (Self::GenericArray, true) => "compiler.err.generic.array.creation".into(),
            (Self::MissingMemberArguments, true) => {
                "compiler.err.improperly.formed.type.param.missing".into()
            }
            (Self::MissingMemberArguments, false) => {
                "improperly formed type, some parameters are missing".into()
            }
            (Self::RawEnclosingType, true) => {
                "compiler.err.improperly.formed.type.inner.raw.param".into()
            }
            (Self::RawEnclosingType, false) => {
                "improperly formed type, type arguments given on a raw type".into()
            }
            (Self::NonStaticMemberType(name), true) => {
                format!("compiler.err.non-static.cant.be.ref: kindname.class, {name}")
            }
            (Self::NonStaticMemberType(name), false) => {
                format!("non-static class {name} cannot be referenced from a static context")
            }
            (Self::StaticMemberOfParameterizedType, true) => {
                "compiler.err.cant.select.static.class.from.param.type".into()
            }
            (Self::StaticMemberOfParameterizedType, false) => {
                "cannot select a static class from a parameterized type".into()
            }
            (Self::GenericArray, false) => "generic array creation".into(),
            (Self::SizedArrayInitializer, true) => {
                "compiler.err.illegal.array.creation.both.dimension.and.initialization".into()
            }
            (Self::SizedArrayInitializer, false) => {
                "array creation with both dimension expression and initialization is illegal".into()
            }
            (Self::ConflictingModifiers(a, b), true) => {
                format!("compiler.err.illegal.combination.of.modifiers: {a}, {b}")
            }
            (Self::MissingArrayDimension, true) => "compiler.err.array.dimension.missing".into(),
            (Self::MissingArrayDimension, false) => "array dimension missing".into(),
            (Self::ArrayDiamond, true) => "compiler.err.cannot.create.array.with.diamond".into(),
            (Self::ArrayDiamond, false) => "cannot create array with '<>'".into(),
            (Self::ArrayTypeArguments, true) => {
                "compiler.err.cannot.create.array.with.type.arguments".into()
            }
            (Self::ArrayTypeArguments, false) => {
                "cannot create array with type arguments".into()
            }
            (Self::TypeVariableDereference, true) => "compiler.err.type.var.cant.be.deref".into(),
            (Self::TypeVariableDereference, false) => "type variable cannot be dereferenced".into(),
            (Self::ClassRequired(name), true) => format!(
                "compiler.err.type.found.req: (compiler.misc.type.parameter: {name}), (compiler.misc.type.req.class)"
            ),
            (Self::ClassRequired(name), false) => {
                format!("unexpected type: type parameter {name}, class required")
            }
            (Self::InvalidSupertype(ty), true) => format!(
                "compiler.err.type.found.req: {ty}, (compiler.misc.type.req.class)"
            ),
            (Self::InvalidSupertype(ty), false) => {
                format!("unexpected type: class required, found {ty}")
            }
            (Self::WildcardSupertype(ty), true) => {
                format!("compiler.err.type.found.req: {ty}, (compiler.misc.type.req.exact)")
            }
            (Self::WildcardSupertype(ty), false) => format!(
                "unexpected type\n  required: class or interface without bounds\n  found:    {ty}"
            ),
            (Self::ReferenceTypeRequired(ty), true) => {
                format!("compiler.err.type.found.req: {ty}, (compiler.misc.type.req.class.array)")
            }
            (Self::ReferenceTypeRequired(ty), false) => {
                format!("reference type required, found {ty}")
            }
            (Self::ConflictingModifiers(a, b), false) => format!("illegal combination of modifiers: {a} and {b}"),
            (Self::NativeBody, true) => "compiler.err.native.meth.cant.have.body".into(),
            (Self::NativeBody, false) => "native methods cannot have a body".into(),
            (Self::StaticReceiver, true) => {
                "compiler.err.non-static.cant.be.ref: kindname.variable, this".into()
            }
            (Self::StaticReceiver, false) => "static methods cannot declare a receiver".into(),
            (Self::StaticImportOwner, true) => {
                "compiler.err.static.imp.only.classes.and.interfaces".into()
            }
            (Self::StaticImportOwner, false) => {
                "static import only from classes and interfaces".into()
            }
            (Self::IllegalModifier(m) | Self::ModifierNotAllowed(m), true) => {
                format!("compiler.err.mod.not.allowed.here: {m}")
            }
            (Self::IllegalModifier(m) | Self::ModifierNotAllowed(m), false) => {
                format!("modifier {m} not allowed here")
            }
            (Self::RepeatedModifier, true) => "compiler.err.repeated.modifier".into(),
            (Self::RepeatedModifier, false) => "repeated modifier".into(),
            (Self::DefaultLabelNotAllowed, true) => "compiler.err.default.label.not.allowed".into(),
            (Self::DefaultLabelNotAllowed, false) => "default label not allowed here".into(),
            (Self::SwitchCaseUnexpectedStatement, true) => {
                "compiler.err.switch.case.unexpected.statement".into()
            }
            (Self::SwitchCaseUnexpectedStatement, false) => {
                "unexpected statement in case, expected is an expression, a block or a throw statement"
                    .into()
            }
            (Self::RecordPatternAnnotation, true) => {
                "compiler.err.record.patterns.annotations.not.allowed".into()
            }
            (Self::RecordPatternAnnotation, false) => {
                "annotations not allowed on record patterns".into()
            }
            (Self::SealedLocalClass, true) => {
                "compiler.err.sealed.or.non.sealed.local.classes.not.allowed".into()
            }
            (Self::SealedLocalClass, false) => "sealed or non-sealed local classes not allowed".into(),
            (Self::LocalAnnotation, true) => "compiler.err.annotation.decl.not.allowed.here".into(),
            (Self::LocalAnnotation, false) => "annotation interface declaration not allowed here".into(),
            (Self::LocalEnum, true) => "compiler.err.local.enum".into(),
            (Self::LocalEnum, false) => "enum types must not be local".into(),
            (Self::LocalInterface, true) => "compiler.err.intf.not.allowed.here".into(),
            (Self::LocalInterface, false) => "interface not allowed here".into(),
            (Self::Feature(feature, release, since), true) => {
                let suffix = if matches!(*feature, "case.null" | "pattern.matching.instanceof") {
                    ""
                } else {
                    ".plural"
                };
                format!(
                    "compiler.err.feature.not.supported.in.source{suffix}: (compiler.misc.feature.{feature}), {release}, {since}"
                )
            }
            (Self::Feature(feature, release, since), false) => {
                format!(
                    "{} requires Java {since} (source release {release})",
                    feature.replace('.', " ")
                )
            }
            (Self::CyclicBound(name), true) => format!("compiler.err.cyclic.inheritance: {name}"),
            (Self::PermitsWithoutSealed(kind), true) => format!("compiler.err.invalid.permits.clause: (compiler.misc.class.is.not.sealed: {kind})"),
            (Self::PermitsWithoutSealed(kind), false) => format!("invalid permits clause\n  ({kind} must be sealed)"),
            (Self::CompactConstructorThrows(name), true) => format!("compiler.err.invalid.canonical.constructor.in.record: (compiler.misc.compact), {name}, (compiler.misc.throws.clause.not.allowed.for.canonical.constructor: (compiler.misc.compact))"),
            (Self::CompactConstructorThrows(name), false) => format!("invalid compact constructor in record {name}\n  (throws clause not allowed for compact constructor)"),
            (Self::CyclicBound(name), false) => {
                format!("cyclic type variable bound involving {name}")
            }
            (Self::RepeatedInterface, true) => "compiler.err.repeated.interface".into(),
            (Self::RepeatedInterface, false) => "repeated interface".into(),
            (Self::BoundAfterVariable, true) => {
                "compiler.err.type.var.may.not.be.followed.by.other.bounds".into()
            }
            (Self::BoundAfterVariable, false) => {
                "a type variable cannot be followed by another bound".into()
            }
            (Self::ReferenceBoundRequired(ty), true) => {
                format!("compiler.err.type.found.req: {ty}, (compiler.misc.type.req.ref)")
            }
            (Self::ReferenceBoundRequired(ty), false) => {
                format!("unexpected type\n  required: reference\n  found:    {ty}")
            }
            (Self::InterfaceExpected, true) => "compiler.err.intf.expected.here".into(),
            (Self::InterfaceExpected, false) => "expected an interface bound".into(),
            (Self::VariableAsInterface(name), true) => format!(
                "compiler.err.type.found.req: (compiler.misc.type.parameter: {name}), (compiler.misc.type.req.class)"
            ),
            (Self::VariableAsInterface(name), false) => {
                format!("type variable {name} cannot be used as an interface bound")
            }
            (Self::RestrictedType(name, usage), true) => match usage {
                RestrictedUse::Declaration(since) => {
                    format!("compiler.err.restricted.type.not.allowed: {name}, {since}")
                }
                RestrictedUse::Here => {
                    format!("compiler.err.restricted.type.not.allowed.here: {name}")
                }
                RestrictedUse::Array => {
                    format!("compiler.err.restricted.type.not.allowed.array: {name}")
                }
                RestrictedUse::Compound => {
                    format!("compiler.err.restricted.type.not.allowed.compound: {name}")
                }
            },
            (Self::InvalidYield, true) => "compiler.err.invalid.yield".into(),
            (Self::InvalidYield, false) => "invalid use of a restricted identifier 'yield'\n  (to invoke a method called yield, qualify the yield with a receiver or type name)".into(),
            (Self::UnderscoreNotVariable, true) => "compiler.err.use.of.underscore.not.allowed.non.variable".into(),
            (Self::UnderscoreNotVariable, false) => "underscore not allowed here".into(),
            (Self::UnderscoreAsIdentifier(false), true) => "compiler.err.underscore.as.identifier".into(),
            (Self::UnderscoreAsIdentifier(false), false) => "as of release 9, '_' is a keyword, and may not be used as an identifier".into(),
            (Self::UnderscoreAsIdentifier(true), true) => "compiler.err.use.of.underscore.not.allowed".into(),
            (Self::UnderscoreAsIdentifier(true), false) => "as of release 21, the underscore keyword '_' is only allowed to declare\n  unnamed patterns, local variables, exception parameters or lambda parameters".into(),
            (Self::UnnamedClassPreview, true) => "compiler.err.preview.feature.disabled.plural: (compiler.misc.feature.unnamed.classes)".into(),
            (Self::UnnamedClassPreview, false) => "unnamed classes are a preview feature and are disabled by default.\n  (use --enable-preview to enable unnamed classes)".into(),
            (Self::UnnamedClassPackage, true) => "compiler.err.unnamed.class.should.not.have.package.declaration".into(),
            (Self::UnnamedClassPackage, false) => "unnamed class should not have package declaration".into(),
            (Self::UnnamedPreviewDisabled, true) => "compiler.err.preview.feature.disabled.plural: (compiler.misc.feature.unnamed.variables)".into(),
            (Self::UnnamedPreviewDisabled, false) => "unnamed variables are a preview feature and are disabled by default.\n  (use --enable-preview to enable unnamed variables)".into(),
            (Self::MissingUnnamedInitializer, _) => Self::Expected(vec!["=".into()]).message(raw),
            (Self::UnderscoreBrackets, true) => "compiler.err.use.of.underscore.not.allowed.with.brackets".into(),
            (Self::UnderscoreBrackets, false) => "the underscore keyword '_' is not allowed to be followed by brackets".into(),
            (Self::KeywordAsIdentifier(keyword), true) => {
                format!("compiler.err.{keyword}.as.identifier")
            }
            (Self::KeywordAsIdentifier(keyword), false) => {
                let release = if *keyword == "enum" { "5" } else { "1.4" };
                format!(
                    "as of release {release}, '{keyword}' is a keyword, and may not be used as an identifier"
                )
            }
            (Self::LambdaParameters(fragment), true) => format!(
                "compiler.err.invalid.lambda.parameter.declaration: (compiler.misc.{fragment})"
            ),
            (Self::LambdaParameters(fragment), false) => {
                let reason = match *fragment {
                    "var.and.implicit.not.allowed" => {
                        "cannot mix 'var' and implicitly-typed parameters"
                    }
                    "var.and.explicit.not.allowed" => {
                        "cannot mix 'var' and explicitly-typed parameters"
                    }
                    _ => "cannot mix implicitly-typed and explicitly-typed parameters",
                };
                format!("invalid lambda parameter declaration\n  ({reason})")
            }
            (Self::RestrictedType(name, usage), false) => match usage {
                RestrictedUse::Declaration(since) => format!(
                    "'{name}' not allowed here\n  as of release {since}, '{name}' is a restricted type name and cannot be used for type declarations"
                ),
                RestrictedUse::Here => format!("'{name}' is not allowed here"),
                RestrictedUse::Array => {
                    format!("'{name}' is not allowed as an element type of an array")
                }
                RestrictedUse::Compound => {
                    format!("'{name}' is not allowed in a compound declaration")
                }
            },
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
                | Self::DefaultConstructor
                | Self::AlreadyAssigned
                | Self::AssignedInLoop
                | Self::FinalParameter
                | Self::MultiCatch
        )
    }

    pub fn message(self, name: &str, raw: bool) -> String {
        let key = match self {
            Self::Uninitialized => "var.might.not.have.been.initialized",
            Self::DefaultConstructor => "var.not.initialized.in.default.constructor",
            Self::AlreadyAssigned => "var.might.already.be.assigned",
            Self::AssignedInLoop => "var.might.be.assigned.in.loop",
            Self::FinalLocal => "cant.assign.val.to.var: final",
            Self::FinalStatic => "cant.assign.val.to.var: static final",
            Self::FinalParameter => "final.parameter.may.not.be.assigned",
            Self::MultiCatch => "multicatch.parameter.may.not.be.assigned",
            Self::Resource => "try.resource.may.not.be.assigned",
        };
        if raw {
            let separator = if matches!(self, Self::FinalLocal | Self::FinalStatic) {
                ", "
            } else {
                ": "
            };
            format!("compiler.err.{key}{separator}{name}")
        } else {
            match self {
                Self::Uninitialized => format!("variable {name} might not have been initialized"),
                Self::DefaultConstructor => {
                    format!("variable {name} not initialized in the default constructor")
                }
                Self::AssignedInLoop => format!("variable {name} might be assigned in loop"),
                Self::AlreadyAssigned => {
                    format!("variable {name} might already have been assigned")
                }
                Self::FinalStatic => {
                    format!("cannot assign a value to static final variable {name}")
                }
                _ => format!("cannot assign final variable {name}"),
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum CaptureKind {
    Lambda,
    InnerClass,
    Resource,
    Guard,
    /// Assignment in a guard to a variable declared outside it.
    GuardAssignment,
}

pub type CaptureSites = Vec<(usize, CaptureKind)>;

impl CaptureKind {
    pub fn message(self, name: &str, raw: bool) -> String {
        match (self, raw) {
            (Self::InnerClass, true) => format!(
                "compiler.err.cant.ref.non.effectively.final.var: {name}, (compiler.misc.inner.cls)"
            ),
            (Self::InnerClass, false) => format!("captured local {name} must be effectively final"),
            (Self::Lambda, true) => format!(
                "compiler.err.cant.ref.non.effectively.final.var: {name}, (compiler.misc.lambda)"
            ),
            (Self::Resource, true) => {
                format!("compiler.err.try.with.resources.expr.effectively.final.var: {name}")
            }
            (Self::Guard, true) => format!(
                "compiler.err.cant.ref.non.effectively.final.var: {name}, (compiler.misc.guard)"
            ),
            (Self::Guard, false) => {
                format!("local {name} referenced from a guard must be effectively final")
            }
            (Self::GuardAssignment, true) => {
                format!("compiler.err.cannot.assign.not.declared.guard: {name}")
            }
            (Self::GuardAssignment, false) => {
                format!("cannot assign to {name}, as it was not declared inside the guard")
            }
            (Self::Lambda, false) => format!("captured local {name} must be effectively final"),
            (Self::Resource, false) => {
                format!("resource {name} must be final or effectively final")
            }
        }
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
        match self {
            Self::SameField => format!("self-reference in initializer of variable '{field}'"),
            Self::LaterField => {
                format!("reference to variable '{field}' before it has been initialized")
            }
        }
    }
}

pub fn static_type_variable(name: &str, raw: bool) -> String {
    if raw {
        format!("compiler.err.non-static.cant.be.ref: kindname.type.variable, {name}")
    } else {
        format!("non-static type variable {name} cannot be referenced from a static context")
    }
}

pub fn completion_failure(name: &str, raw: bool) -> String {
    if raw {
        format!(
            "compiler.err.cant.access: {name}, (compiler.misc.user.selected.completion.failure)"
        )
    } else {
        format!("cannot access {name}\n  user-selected completion failure by class name")
    }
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
    pub fn reason(self, lambda: bool) -> String {
        let key = match self {
            Self::Statement => return "(compiler.misc.stat.expr.expected)".into(),
            Self::Functional => "not.a.functional.intf: void",
            Self::Conditional => "conditional.target.cant.be.void",
            Self::Switch => "switch.expression.target.cant.be.void",
            Self::Return => "unexpected.ret.val",
        };
        let fragment = format!("(compiler.misc.{key})");
        if lambda {
            format!("(compiler.misc.incompatible.ret.type.in.lambda: {fragment})")
        } else {
            fragment
        }
    }

    fn plain(self, lambda: bool) -> String {
        let detail = match self {
            Self::Statement => return "incompatible types: lambda body is not compatible with a void functional interface\n    (consider using a block lambda body, or use a statement expression instead)".into(),
            Self::Functional => "void is not a functional interface",
            Self::Conditional => "target-type for conditional expression cannot be void",
            Self::Switch => "target-type for switch expression cannot be void",
            Self::Return => "unexpected return value",
        };
        if lambda {
            format!("incompatible types: bad return type in lambda expression\n    {detail}")
        } else {
            format!("incompatible types: {detail}")
        }
    }
}

fn missing_class_message(classes: &Classes<'_>, binary: &str, raw: bool) -> String {
    let file = binary.replace('/', ".");
    let mut symbol = classes.display_name(binary, raw);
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
    if raw {
        format!("compiler.err.cant.access: {symbol}, (compiler.misc.class.file.not.found: {file})")
    } else {
        format!("cannot access {symbol}\n  class file for {file} not found")
    }
}

pub enum MissingQualifier {
    Variable { name: String, owner: String },
    Type { name: String, package: String },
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
            && let Some((method, descriptor)) = c.declaring_method()
            && let Some(sites) = &c.hierarchy_sites
            && let Some(m) = outer
                .methods
                .iter()
                .find(|m| m.name == *method && m.descriptor() == *descriptor)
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
            Stmt::Block(b)
            | Stmt::For(b)
            | Stmt::Labeled(_, _, b)
            | Stmt::Synchronized(_, b)
            | Stmt::DoWhile(b, _) => visible_locals(b, at, out),
            Stmt::Loop(_, b, u, _) => inner(&[b, u], out),
            Stmt::If(_, a, b, _) | Stmt::Finally(a, b, _) => inner(&[a, b], out),
            Stmt::ForEach(local, _, b) => {
                out.push(&local.name);
                visible_locals(b, at, out);
            }
            Stmt::Resource(local, _, b, _) => {
                if let Some(local) = local {
                    out.push(&local.name);
                }
                visible_locals(b, at, out);
            }
            Stmt::Try(b, catches) => {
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
        return if raw {
            format!("compiler.err.non-static.cant.be.ref: kindname.variable, {name}")
        } else {
            format!("non-static variable {name} cannot be referenced from a static context")
        };
    }
    if owner.anonymous.is_some() {
        return if raw {
            format!("compiler.err.cant.resolve: kindname.variable, {name}, , ")
        } else {
            missing_symbol("variable", name, None)
        };
    }
    let kind = owner.location_kind();
    if raw {
        let location = crate::diagnostics::location_name(classes, owner, false);
        format!(
            "compiler.err.cant.resolve.location: kindname.variable, {name}, , , (compiler.misc.location: kindname.{kind}, {location}, null)"
        )
    } else {
        let location = TypePrinter::new(classes)
            .qualified(false)
            .print(&owner.declaration_type());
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
            "<null>".to_owned()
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
            let prefix = if explicit.is_empty() {
                explicit
            } else {
                format!("<{explicit}>")
            };
            format!(
                "invalid method reference\n  cannot find symbol\n    symbol:   method {prefix}{name}({params})\n    location: class {ty}"
            )
        }
    }
}

pub enum BodyError {
    LocalInStatic(String),
    TypeArity(bounds::TypeArity),
    ExpectedVariable,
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
    NonGenericDiamond(Type),
    AnonymousDiamondSource(Type),
    BadClass(String),
    MissingClassFile(String),
    BadSource(String),
    MissingReturn,
    InitializerCompletion,
    UnreachableStatement,
    SwitchFlow(&'static str),
    VoidTarget(VoidTargetError, Option<usize>),
    InvalidCapture(CaptureKind, String),
    FlowException(String),
    Exception(String),
    MethodDeclaration(String),
    RecordPattern {
        message: String,
        end: usize,
    },
    Invocation(String),
    RewrittenInvocation(String),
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
    FunctionalTarget(String),
    IncompatibleLambdaParameters(usize),
    IncompatibleLambdaBlock,
    /// Type mismatch in a poly expression branch (`conditional` or `switch.expression`).
    ArmMismatch(&'static str, Type, Type),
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
    ImplicitParameterType(Box<BodyError>),
}

impl BodyDiagnostic {
    pub fn requires_flow_analysis(&self) -> bool {
        matches!(
            self.kind,
            BodyError::MissingReturn
                | BodyError::InitializerCompletion
                | BodyError::SwitchFlow(_)
                | BodyError::UnreachableStatement
                | BodyError::InvalidCapture(..)
                | BodyError::FlowException(_)
        ) || matches!(self.kind, BodyError::Assignment(kind, _) if kind.requires_flow())
    }

    pub fn raw_message(&self, classes: &Classes<'_>) -> String {
        self.kind.raw_message(classes)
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

    pub fn plain_message(&self, classes: &Classes<'_>) -> String {
        match self {
            Self::ExpectedVariable => {
                "unexpected type\n  required: variable\n  found:    value".into()
            }
            Self::TypeArity(error) => error.message(classes, false),
            Self::InvalidReferenceReceiver(error) => error.message(classes, false),
            Self::MissingQualifier(error) => error.message(classes, false),
            Self::AnnotationValue(error) => error.message(false),
            Self::RestrictedTypeReference(name) => {
                format!("illegal reference to restricted type '{name}'")
            }
            Self::VoidTarget(error, lambda) => error.plain(lambda.is_some()),
            Self::AmbiguousTypes(name, [first, other]) => {
                crate::syntax::imports::ambiguous_type_message(classes, name, first, other, false)
                    .unwrap_or_else(|e| e)
            }
            Self::Assignment(kind, name) => kind.message(name, false),
            Self::MemberTypeQualifier(kind) => {
                format!("unexpected type\n  required: class,package\n  found:    {kind}")
            }
            Self::IncompatibleLambdaParameters(_) => {
                "incompatible types: incompatible parameter types in lambda expression".into()
            }
            Self::IncompatibleLambdaBlock => {
                "lambda body is neither value nor void compatible".into()
            }
            Self::MissingLambdaReturn(..) => {
                "incompatible types: bad return type in lambda expression\n    missing return value"
                    .into()
            }
            Self::ConstructorQualifier(kind) => {
                format!("unexpected type\n  required: class\n  found:    {kind}")
            }
            Self::ParameterizedStaticReference => {
                "invalid method reference\n  parameterized qualifier on static method reference"
                    .into()
            }
            Self::GenericArray => DeclarationError::GenericArray.message(false),
            Self::InvalidFunctionalGround(ty) => format!(
                "incompatible types: cannot infer functional interface descriptor for {}",
                TypePrinter::new(classes).qualified(false).print(ty)
            ),
            Self::AnonymousDiamondSource(ty) => format!(
                "cannot infer type arguments for {}\n  reason: '<>' with anonymous inner classes is not supported in -source {}\n    (use -source 9 or higher to enable '<>' with anonymous inner classes)",
                TypePrinter::new(classes).qualified(false).print(ty),
                classes.source_level
            ),
            Self::NonGenericDiamond(name) => {
                let owner = TypePrinter::new(classes).qualified(false).print(name);
                format!(
                    "cannot infer type arguments for {owner}\n  reason: cannot use '<>' with non-generic class {owner}"
                )
            }
            Self::TypeTestOperand(Type::Void) => DeclarationError::IllegalStartOfType.message(false),
            Self::PrimitivePatternsDisabled => {
                "primitive patterns are a preview feature and are disabled by default.\n  (use --enable-preview to enable primitive patterns)".into()
            }
            Self::PrimitivePatternTarget(ty) => DeclarationError::ReferenceTypeRequired(
                TypePrinter::new(classes).print(ty)
            ).message(false),
            Self::TypeTestOperand(ty) => format!(
                "unexpected type\n  required: reference\n  found:    {}",
                TypePrinter::new(classes).print(ty)
            ),
            Self::ArrayRequired(ty) => format!(
                "array required, but {} found",
                TypePrinter::new(classes).print(ty)
            ),
            Self::ForeachNotApplicable(ty) => format!(
                "for-each not applicable to expression type\n  required: array or java.lang.Iterable\n  found:    {}",
                TypePrinter::new(classes).print(ty)
            ),
            Self::IllegalInitializer(ty) => format!(
                "illegal initializer for {}",
                ty.as_ref().map_or("<none>".into(), |ty| TypePrinter::new(classes)
                    .qualified(false)
                    .print(ty))
            ),
            Self::EnumSuperCall(_) => "call to super not allowed in enum constructor".into(),
            Self::ExactTypeRequired(ty) => format!(
                "unexpected type\n  required: class or interface without bounds\n  found:    {}",
                TypePrinter::new(classes).qualified(false).print(ty)
            ),
            Self::CompletionFailure(name) => {
                completion_failure(name.rsplit('.').next().unwrap(), false)
            }
            Self::MissingClassFile(name) => missing_class_message(classes, name, false),
            Self::BadClass(name) => classes.bad_class_message(name, false),
            Self::Operator(op, operands) => {
                let mut printer = TypePrinter::new(classes);
                match operands.as_slice() {
                    [operand] => format!(
                        "bad operand type {} for unary operator '{op}'",
                        printer.print(operand)
                    ),
                    [left, right] => format!(
                        "bad operand types for binary operator '{op}': {} and {}",
                        printer.print(left),
                        printer.print(right)
                    ),
                    _ => unreachable!(),
                }
            }
            Self::BadSource(binary) => classes.bad_sources[binary].message(binary, false),
            Self::StaticTypeVariable(name) => static_type_variable(name, false),
            Self::Dereference(Type::Null) => "<nulltype> cannot be dereferenced".into(),
            Self::Dereference(ty) => format!(
                "{} cannot be dereferenced",
                TypePrinter::new(classes).print(ty)
            ),
            Self::VoidNotAllowed => "'void' type not allowed here".into(),
            Self::InitializedBeforeConstructor(name) => format!("cannot assign initialized field '{name}' before supertype constructor has been called"),
            Self::FlexibleConstructorsDisabled if classes.compiler_level < 25 => "flexible constructors is a preview feature and is disabled by default.\n  (use --enable-preview to enable flexible constructors)".into(),
            Self::FlexibleConstructorsDisabled => format!("flexible constructors is not supported in -source {}\n  (use -source 25 or higher to enable flexible constructors)", classes.source_level),
            Self::NonCanonicalConstructor(name) => {
                let class = classes.qualified_name(name);
                let simple = class.rsplit('.').next().unwrap();
                if classes.compiler_level < 22 {
                    format!("constructor is not canonical, so its first statement must invoke another constructor of class {simple}")
                } else {
                    format!("constructor is not canonical, so it must invoke another constructor of class {simple}")
                }
            }
            Self::ConstructorPlacement(error, _) => match error {
                ConstructorPlacement::Outside => "explicit constructor invocation may only appear within a constructor body".into(),
                ConstructorPlacement::Nested => "explicit constructor invocation not allowed here".into(),
                ConstructorPlacement::Redundant => "redundant explicit constructor invocation".into(),
                ConstructorPlacement::Return(_) => "'return' not allowed before explicit constructor invocation".into(),
                ConstructorPlacement::First(own) => format!("call to {} must be first statement in constructor", if *own { "this" } else { "super" }),
            },
            Self::BeforeConstructor(name) => {
                format!("cannot reference {name} before supertype constructor has been called")
            }
            Self::NonStaticVariable(name) => {
                format!("non-static variable {name} cannot be referenced from a static context")
            }
            Self::NonStaticMethod(symbol) => {
                format!("non-static method {symbol} cannot be referenced from a static context")
            }
            Self::NotEnclosingClass(class) => {
                format!("not an enclosing class: {}", classes.qualified_name(class))
            }
            Self::NonDenotableEnclosing(ty) => format!(
                "enclosing class type: {} is non-denotable, try casting to a denotable type",
                TypePrinter::new(classes).plain().print(ty)
            ),
            Self::IllegalQualifiedSuper(binary) => format!(
                "illegal qualifier; {} is not an inner class",
                classes.qualified_name(binary).rsplit('.').next().unwrap()
            ),
            Self::AnonymousInterfaceQualifier => {
                "anonymous class implements interface; cannot have qualifier for new".into()
            }
            Self::AnonymousInterfaceArgs => {
                "anonymous class implements interface; cannot have arguments".into()
            }
            Self::AnonymousInterfaceTypeArgs => {
                "anonymous class implements interface; cannot have type arguments".into()
            }
            Self::StaticMemberOfParameterizedType => {
                DeclarationError::StaticMemberOfParameterizedType.message(false)
            }
            Self::QualifiedNewOfStatic(_) => "qualified new of static class".into(),
            Self::NoEnclosingInstance(class) => format!(
                "no enclosing instance of type {} is in scope",
                classes.qualified_name(class)
            ),
            Self::LocalInStatic(name) => format!("local class {name} cannot be instantiated in this static context"),
            Self::EnclosingInstanceRequired(class) => format!(
                "an enclosing instance that contains {} is required",
                classes.qualified_name(class)
            ),
            Self::ImplicitParameterType(error) => error.plain_message(classes),
            Self::InaccessibleEnclosingType(member, _) => {
                return format!("{member} is defined in an inaccessible class or interface");
            }
            Self::InaccessibleMember(name, owner, flags) => {
                member_access_message(name, owner, *flags, false)
            }
            Self::TypeMismatch(from, to) => {
                let mut printer = TypePrinter::new(classes).plain();
                let (found, required) = (printer.print(from), printer.print(to));
                if from.numeric() && to.numeric() {
                    format!("incompatible types: possible lossy conversion from {found} to {required}")
                } else {
                    format!("incompatible types: {found} cannot be converted to {required}")
                }
            }
            Self::AmbiguousField(name, [first, second]) => format!(
                "reference to {name} is ambiguous: both variable {name} in {} and variable {name} in {} match",
                classes.qualified_name(first),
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
            Self::MissingClassFile(name) => return missing_class_message(classes, name, true),
            Self::BadClass(name) => {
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
            BodyError::MissingLambdaReturn(result, _) => return format!("compiler.err.prob.found.req: {}", missing_lambda_return(classes, result)),
            BodyError::MissingReturn => return "compiler.err.missing.ret.stmt".into(),
            BodyError::UnreachableStatement => return "compiler.err.unreachable.stmt".into(),
            BodyError::MethodDeclaration(message)
            | BodyError::RecordPattern { message, .. }
            | BodyError::Invocation(message)
            | BodyError::RewrittenInvocation(message)
            | BodyError::AnonymousConstructor { message, .. }
            | BodyError::FlowException(message)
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
                return format!("compiler.err.prob.found.req: {}", error.reason(lambda.is_some()));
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
            BodyError::NoEnclosingInstance(class) => return format!("compiler.err.no.encl.instance.of.type.in.scope: {}", classes.qualified_name(class)),
            BodyError::EnclosingInstanceRequired(class) => {
                return format!(
                    "compiler.err.encl.class.required: {}",
                    classes.qualified_name(class)
                );
            }
            BodyError::ImplicitParameterType(error) => return error.raw_message(classes),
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
            | BodyError::LambdaReturn(from, to, _)
            | BodyError::ArmMismatch(_, from, to) => (from, to),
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
        if let BodyError::ArmMismatch(kind, ..) = self {
            format!("(compiler.misc.incompatible.type.in.{kind}: {mismatch})")
        } else if matches!(self, BodyError::LambdaReturn(..)) {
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
    } else {
        classes.display_name(&class.name, raw)
    };
    (kind, name)
}

pub(crate) fn duplicate_variable(
    name: &str,
    kind: &str,
    owner: &str,
    initializer: Option<bool>,
    raw: bool,
) -> String {
    if let Some(is_static) = initializer {
        let init = if is_static { "static" } else { "instance" };
        if raw {
            format!(
                "compiler.err.already.defined.in.clinit: kindname.variable, {name}, kindname.{init}.init, kindname.{kind}, {owner}"
            )
        } else {
            format!("variable {name} is already defined in {init} initializer of {kind} {owner}")
        }
    } else if raw {
        format!("compiler.err.already.defined: kindname.variable, {name}, kindname.{kind}, {owner}")
    } else {
        format!("variable {name} is already defined in {kind} {owner}")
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
    format_method_symbol(classes, method, name, &prefix, &params, TypePrinter::new(classes))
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
    format_method_symbol(classes, method, name, &prefix, params, TypePrinter::new(classes))
}

fn format_method_symbol<'a>(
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
    let prefix = if classes.disambiguate_tvars && !prefix.is_empty() {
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
        if self.simple {
            names::SimpleNames::new(true).display(self.classes, binary)
        } else if self.qualified
            && let Some(names) = &self.classes.simple_names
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
                format!("{}.{member}", self.print(outer))
            }
            Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE) => {
                name.rsplit('.').next().unwrap().to_owned()
            }
            Type::Variable(name, bound) => self
                .classes
                .simple_names
                .as_ref()
                .and_then(|names| names.borrow().variable(name, bound).map(str::to_owned))
                .unwrap_or_else(|| name.clone()),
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
                let names = self.classes.simple_names.as_ref().map(|n| n.borrow());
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
                    .simple_names
                    .as_ref()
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
            Type::Null if self.plain => "<null>".into(),
            Type::Null => "compiler.misc.type.null".into(),
        }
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
    // javac pads `symbol:` only to align with a location line.
    let pad = if location.is_some() { "   " } else { " " };
    let mut msg = format!("cannot find symbol\n  symbol:{pad}{kind} {name}");
    if let Some((kind, owner)) = location {
        write!(msg, "\n  location: {kind} {owner}").unwrap();
    }
    msg
}

/// Class name as rendered in javac's `compiler.misc.location`.
pub(crate) fn location_name(classes: &Classes, owner: &Class, qualified: bool) -> String {
    if let Some(local) = &owner.local {
        local.name.clone()
    } else if qualified {
        classes.qualified_name(&owner.name)
    } else {
        TypePrinter::new(classes).print(&owner.declaration_type())
    }
}
