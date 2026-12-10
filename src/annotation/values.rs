use super::UseSite;
use crate::classpath::{Classes, FieldSearch};
use crate::constant::Constant;
use crate::syntax::missing::{EnterIssue, Phase};
use crate::syntax::{Class, ENUM, Expr, Field, PUBLIC, Result, STATIC, Type};
use std::rc::Rc;

const ANNOTATION_TYPE: &str = "java/lang/annotation/Annotation";
const CLASS: &str = "java/lang/Class";

/// Element value as written, with javac's preferred source positions.
pub enum ValueSite {
    Expression(usize, Rc<Expr>, Box<[usize]>),
    Array {
        offset: usize,
        new_type: Option<usize>,
        items: Vec<ValueSite>,
    },
    /// Index in the file's `UseSite` list.
    Annotation(usize),
    /// An expression the parser does not build, such as `new Object() {}`.
    Invalid(usize),
}

impl ValueSite {
    fn offset(&self, uses: &[UseSite]) -> usize {
        match self {
            Self::Expression(offset, ..) | Self::Array { offset, .. } | Self::Invalid(offset) => {
                *offset
            }
            Self::Annotation(index) => uses[*index].offset,
        }
    }
}

pub struct DefaultSite {
    pub scope: Option<String>,
    /// Class that queues the value in javac's `Annotate`, in completion order.
    pub class: usize,
    pub ty: Type,
    pub value: ValueSite,
}

impl DefaultSite {
    pub(super) fn offset(&self, uses: &[UseSite]) -> usize {
        self.value.offset(uses)
    }
}

pub(crate) enum Problem {
    NotAnnotationType(String),
    Incompatible(String, String, bool),
    MustBeAnnotation,
    NotValidForType(String),
    NotAllowableType,
    NewNotAllowed,
    NotAllowableExpression,
    MustBeConstant,
    MustBeClassLiteral,
    MustBeEnumConstant,
    NameValue,
    NoMember(String, String),
    UnknownElement(String, String),
    InaccessibleField(String, String, u16),
    UnknownVariable(String, Option<(&'static str, String)>),
    MissingPackage(String),
    UnknownPackageClass(String, String),
    ForwardReference,
}

impl Problem {
    pub(crate) fn message(&self, raw: bool) -> String {
        match (self, raw) {
            (Self::NotAnnotationType(ty), true) => {
                format!("compiler.err.not.annotation.type: {ty}")
            }
            (Self::NotAnnotationType(ty), false) => format!("{ty} is not an annotation type"),
            (Self::Incompatible(from, to, numeric), true) => {
                let key = if *numeric {
                    "possible.loss.of.precision"
                } else {
                    "inconvertible.types"
                };
                format!("compiler.err.prob.found.req: (compiler.misc.{key}: {from}, {to})")
            }
            (Self::Incompatible(from, to, _), false) => {
                format!("incompatible types: {from} cannot be converted to {to}")
            }
            (Self::ForwardReference, true) => "compiler.err.illegal.forward.ref".into(),
            (Self::ForwardReference, false) => "illegal forward reference".into(),
            (Self::MustBeAnnotation, true) => {
                "compiler.err.annotation.value.must.be.annotation".into()
            }
            (Self::MustBeAnnotation, false) => "annotation value must be an annotation".into(),
            (Self::NotValidForType(ty), true) => {
                format!("compiler.err.annotation.not.valid.for.type: {ty}")
            }
            (Self::NotValidForType(ty), false) => {
                format!("annotation not valid for an element of type {ty}")
            }
            (Self::NotAllowableType, true) => {
                "compiler.err.annotation.value.not.allowable.type".into()
            }
            (Self::NotAllowableType, false) => "annotation value not of an allowable type".into(),
            (Self::NewNotAllowed, true) => "compiler.err.new.not.allowed.in.annotation".into(),
            (Self::NewNotAllowed, false) => "'new' not allowed in an annotation".into(),
            (Self::NotAllowableExpression, true) => {
                "compiler.err.expression.not.allowable.as.annotation.value".into()
            }
            (Self::NotAllowableExpression, false) => {
                "expression not allowed as annotation value".into()
            }
            (Self::MustBeConstant, true) => "compiler.err.attribute.value.must.be.constant".into(),
            (Self::MustBeConstant, false) => "element value must be a constant expression".into(),
            (Self::MustBeClassLiteral, true) => {
                "compiler.err.annotation.value.must.be.class.literal".into()
            }
            (Self::MustBeClassLiteral, false) => "annotation value must be a class literal".into(),
            (Self::MustBeEnumConstant, true) => {
                "compiler.err.enum.annotation.must.be.enum.constant".into()
            }
            (Self::MustBeEnumConstant, false) => {
                "an enum annotation value must be an enum constant".into()
            }
            (Self::NameValue, true) => "compiler.err.annotation.value.must.be.name.value".into(),
            (Self::NameValue, false) => {
                "annotation arguments must be named when supplying multiple values".into()
            }
            (Self::NoMember(key, owner), true) => {
                format!("compiler.err.no.annotation.member: {key}, {owner}")
            }
            (Self::NoMember(key, owner), false) => format!("no annotation member {key} in {owner}"),
            (Self::UnknownElement(key, owner), true) => format!(
                "compiler.err.cant.resolve.location.args: kindname.method, {key}, , , (compiler.misc.location: kindname.annotation, {owner}, null)"
            ),
            (Self::UnknownElement(key, owner), false) => format!("unknown @{owner} element {key}"),
            (Self::InaccessibleField(name, owner, flags), raw) => {
                crate::diagnostics::member_access_message(name, owner, *flags, raw)
            }
            (Self::UnknownVariable(name, None), true) => {
                format!("compiler.err.cant.resolve: kindname.variable, {name}, , ")
            }
            (Self::UnknownVariable(name, Some((kind, owner))), true) => format!(
                "compiler.err.cant.resolve.location: kindname.variable, {name}, , , (compiler.misc.location: kindname.{kind}, {owner}, null)"
            ),
            (Self::UnknownVariable(name, None), false) => {
                format!("cannot find symbol: variable {name}")
            }
            (Self::UnknownVariable(name, Some((kind, owner))), false) => {
                format!("cannot find symbol: variable {name} in {kind} {owner}")
            }
            (Self::MissingPackage(package), true) => {
                format!("compiler.err.doesnt.exist: {package}")
            }
            (Self::MissingPackage(package), false) => format!("package {package} does not exist"),
            (Self::UnknownPackageClass(name, package), true) => format!(
                "compiler.err.cant.resolve.location: kindname.class, {name}, , , (compiler.misc.location: kindname.package, {package}, null)"
            ),
            (Self::UnknownPackageClass(name, package), false) => {
                format!("cannot find symbol: class {name} in package {package}")
            }
        }
    }
}

enum Member<'c> {
    Field(&'c Class, &'c Field),
    /// A resolved field or expression that is not a static constant, such as `this.x`.
    Value,
    Unbound(usize, Problem),
    Missing(usize, Problem),
    /// The name resolves to something other than a type-qualified field. javac rejects it later.
    Unknown,
}

struct Operand {
    ty: Option<Type>,
    constant: Option<Constant>,
    enum_constant: bool,
}

enum AttributedOperand {
    Known(Operand),
    Deferred,
    Invalid,
    /// A member failed to resolve at the given position.
    Failed(usize),
}

pub(crate) struct DeferredValue {
    pub offset: usize,
    pub expr: Rc<Expr>,
    expected: Type,
}

impl DeferredValue {
    pub fn references_local(&self, mut bound: impl FnMut(&str) -> bool) -> bool {
        let mut found = false;
        visit_members(&self.expr, &mut |mut expr| {
            while let Expr::Field(base, _, _) = expr {
                expr = base;
            }
            if let Expr::Name(name, _) = expr {
                found |= bound(name);
            }
        });
        found
    }

    pub fn check(
        &self,
        classes: &Classes,
        ty: Option<Type>,
        constant: Option<Constant>,
    ) -> Result<Option<Problem>> {
        Operand {
            ty,
            constant,
            enum_constant: false,
        }
        .check(classes, &self.expr, &self.expected)
    }
}

impl Operand {
    fn check(mut self, classes: &Classes, expr: &Expr, expected: &Type) -> Result<Option<Problem>> {
        // javac's error type for a value of a missing class fits any element.
        if let Some(found) = &self.ty
            && !matches!(found, Type::Array(..))
            && let Some(name) = found.class_name()
            && classes.find(&name)?.is_none()
        {
            return Ok(None);
        }
        let erased = match expected {
            Type::Parameterized(name, _) => Some(name.as_str()),
            Type::Object(name) => Some(name.as_str()),
            _ => None,
        };
        if expected.numeric()
            || *expected == Type::Boolean
            || matches!(expected, Type::Object(name) if name == "java/lang/String")
        {
            let constant = self.constant.take();
            let known = constant.is_some();
            if let Some(found) = &self.ty
                && !constant_compatible(classes, found, constant, expected)?
            {
                return Ok(Some(incompatible(classes, found, expected)));
            } else if !known {
                return Ok(Some(Problem::MustBeConstant));
            }
        } else if erased == Some(CLASS) {
            if let Some(found) = &self.ty
                && (found.class_name().as_deref() != Some(CLASS)
                    || !crate::types::assignable(classes, found, expected)?)
            {
                return Ok(Some(incompatible(classes, found, expected)));
            } else if !matches!(expr, Expr::ClassLiteral(..)) {
                return Ok(Some(Problem::MustBeClassLiteral));
            }
        } else if let Some(name) = erased
            && classes.find(name)?.is_some_and(|c| c.flags & ENUM != 0)
        {
            if let Some(found) = &self.ty
                && !crate::types::assignable(classes, found, expected)?
            {
                return Ok(Some(incompatible(classes, found, expected)));
            } else if !self.enum_constant {
                return Ok(Some(Problem::MustBeEnumConstant));
            }
        } else {
            return Ok(Some(Problem::NotAllowableType));
        }
        Ok(None)
    }
}

fn incompatible(classes: &Classes, found: &Type, expected: &Type) -> Problem {
    let print = |t: &Type| crate::diagnostics::print_types(classes, std::slice::from_ref(t));
    Problem::Incompatible(
        print(found),
        print(expected),
        found.numeric() && expected.numeric(),
    )
}

fn constant_compatible(
    classes: &Classes,
    found: &Type,
    constant: Option<Constant>,
    expected: &Type,
) -> Result<bool> {
    if let Some(value) = constant {
        return Ok(value.into_field(expected).is_some());
    }
    Ok(crate::types::assignable(classes, found, expected)?
        || crate::types::unboxed(found)
            .map(|p| crate::types::assignable(classes, &p, expected))
            .transpose()?
            .unwrap_or(false))
}

/// Attributes annotation values like javac's `Annotate` before type checking bodies.
pub(super) struct Attribution<'u, 'c, 'e> {
    uses: &'u [UseSite],
    issues: &'u [EnterIssue],
    classes: &'c Classes<'c>,
    host: Option<&'c Class>,
    raw: bool,
    /// The current annotation occurs in a method body, so unknown names may be local variables.
    body: bool,
    static_field: bool,
    parameters: Option<std::rc::Rc<[String]>>,
    pub(super) local_declaration: Option<usize>,
    /// The variable a body annotation declares, which is in scope in its values.
    pub(super) declared: Option<&'c str>,
    emit: &'e mut dyn FnMut(usize, String),
    warn_preview: &'e mut dyn FnMut(usize, String),
}

impl<'u, 'c, 'e> Attribution<'u, 'c, 'e> {
    pub(super) fn new(
        uses: &'u [UseSite],
        issues: &'u [EnterIssue],
        classes: &'c Classes<'c>,
        host: Option<&'c Class>,
        raw: bool,
        emit: &'e mut dyn FnMut(usize, String),
        warn_preview: &'e mut dyn FnMut(usize, String),
    ) -> Self {
        Self {
            uses,
            issues,
            classes,
            host,
            raw,
            body: false,
            static_field: false,
            parameters: None,
            local_declaration: None,
            declared: None,
            emit,
            warn_preview,
        }
    }

    fn report(&mut self, offset: usize, problem: Problem) {
        (self.emit)(offset, problem.message(self.raw));
    }

    fn print(&self, ty: &Type) -> String {
        crate::diagnostics::print_types(self.classes, std::slice::from_ref(ty))
    }

    /// `expected` is the element type for a nested annotation and `None` for a declaration
    /// annotation.
    pub(super) fn annotation(
        &mut self,
        index: usize,
        expected: Option<Option<&Type>>,
    ) -> Result<()> {
        let uses = self.uses;
        let site = &uses[index];
        if expected.is_none() {
            self.body = site.in_body;
            self.static_field = site.static_field;
            self.parameters.clone_from(&site.parameters);
        }
        // Name lookup fails at the first component or at a dot within the name.
        let name = site.offset..=site.name_offset;
        for issue in self.issues {
            if issue.phase == Phase::Annotation
                && name.contains(&issue.offset)
                && let Some(message) = issue.diagnostic(self.classes, self.raw)?
            {
                (self.emit)(issue.offset, message);
            }
        }
        let class = match expected {
            Some(None) => None,
            Some(Some(ty)) => self.annotation_class(site, ty)?,
            None => self.annotation_class(site, &Type::Object(ANNOTATION_TYPE.into()))?,
        };
        for arg in &site.arguments {
            let element = match site.key(arg) {
                None => {
                    self.report(arg.offset, Problem::NameValue);
                    None
                }
                Some(key) => match class {
                    Some(class) => self.element(class, key, arg.offset)?,
                    None => None,
                },
            };
            self.value(element.as_ref(), &arg.value, site.scope.as_deref())?;
        }
        Ok(())
    }

    fn annotation_class(&mut self, site: &UseSite, expected: &Type) -> Result<Option<&'c Class>> {
        if site.type_variable {
            self.report(
                site.name_offset,
                Problem::NotAnnotationType(site.name.to_string()),
            );
            return Ok(None);
        }
        let Some(class) = self.classes.find(&site.name)? else {
            return Ok(None);
        };
        if site.inaccessible(class, self.host, self.classes)? {
            return Ok(None);
        }
        let found = Type::Object(class.name.clone().into());
        if !crate::types::assignable(self.classes, &found, expected)? {
            let problem = Problem::Incompatible(self.print(&found), self.print(expected), false);
            self.report(site.name_offset, problem);
            return Ok(None);
        }
        if class.definition.is_none() {
            let name = self.classes.qualified_name(&class.name);
            self.report(site.name_offset, Problem::NotAnnotationType(name));
            return Ok(None);
        }
        Ok(Some(class))
    }

    fn element(&mut self, class: &'c Class, key: &str, offset: usize) -> Result<Option<Type>> {
        let def = class
            .definition
            .as_ref()
            .ok_or("expected annotation type")?;
        if def.elements.contains_key(key) {
            let method = class
                .methods
                .iter()
                .find(|m| m.name == key && m.params.is_empty());
            // A class file element keeps its generic type in the signature.
            let generic = method
                .and_then(|m| m.binary_signature.as_deref())
                .and_then(|s| s.strip_prefix("()"))
                .and_then(|mut s| crate::signature::ty(&mut s, &Default::default()));
            let ret = generic.or_else(|| method.map(|m| m.ret.clone()));
            return Ok(match ret {
                Some(ty) if self.resolved(&ty)? => Some(ty),
                _ => None,
            });
        }
        let mut inherited = false;
        for owner in [ANNOTATION_TYPE, "java/lang/Object"] {
            inherited |= self.classes.find(owner)?.is_some_and(|c| {
                c.methods
                    .iter()
                    .any(|m| m.name == key && m.params.is_empty() && m.flags & PUBLIC != 0)
            });
        }
        let owner = self.classes.qualified_name(&class.name);
        let problem = if inherited {
            Problem::NoMember(key.into(), owner)
        } else {
            Problem::UnknownElement(key.into(), owner)
        };
        self.report(offset, problem);
        Ok(None)
    }

    pub(super) fn default(&mut self, default: &DefaultSite) -> Result<()> {
        self.body = false;
        self.static_field = false;
        self.parameters = None;
        let ty = self.resolved(&default.ty)?.then_some(&default.ty);
        self.value(ty, &default.value, default.scope.as_deref())
    }

    fn value(
        &mut self,
        expected: Option<&Type>,
        value: &ValueSite,
        scope: Option<&str>,
    ) -> Result<()> {
        if let Some(Type::Array(component, _)) = expected {
            return match value {
                ValueSite::Array {
                    new_type, items, ..
                } => {
                    if let Some(offset) = new_type {
                        self.report(*offset, Problem::NewNotAllowed);
                    }
                    for item in items {
                        self.value(Some(component), item, scope)?;
                    }
                    Ok(())
                }
                single => self.value(Some(component), single, scope),
            };
        }
        if let ValueSite::Array {
            offset,
            new_type,
            items,
        } = value
        {
            if expected.is_some() {
                self.report(*offset, Problem::NotAllowableType);
            }
            if let Some(offset) = new_type {
                self.report(*offset, Problem::NewNotAllowed);
            }
            for item in items {
                self.value(None, item, scope)?;
            }
            return Ok(());
        }
        let mut expected = expected;
        if let Some(ty) = expected
            && self.is_annotation(ty)?
        {
            if let ValueSite::Annotation(index) = value {
                return self.annotation(*index, Some(Some(ty)));
            }
            self.report(value.offset(self.uses), Problem::MustBeAnnotation);
            expected = None;
        }
        match value {
            ValueSite::Annotation(index) => {
                if let Some(ty) = expected {
                    let problem = Problem::NotValidForType(self.print(ty));
                    self.report(self.uses[*index].offset, problem);
                }
                self.annotation(*index, Some(None))
            }
            ValueSite::Invalid(offset) => {
                self.report(*offset, Problem::NotAllowableExpression);
                Ok(())
            }
            ValueSite::Expression(offset, expr, _) if !allowable(expr) => {
                self.report(*offset, Problem::NotAllowableExpression);
                Ok(())
            }
            ValueSite::Expression(offset, expr, literal_errors) => {
                if let Expr::ClassLiteral(_, Some(end)) = expr.as_ref() {
                    for issue in self.issues {
                        if issue.phase == Phase::AnnotationValue
                            && issue.anchor == Some(*end)
                            && let Some(message) = issue.diagnostic(self.classes, self.raw)?
                        {
                            (self.emit)(issue.offset, message);
                        }
                    }
                }
                for &dot in literal_errors {
                    (self.emit)(
                        dot,
                        crate::diagnostics::DeclarationError::TypeVariableDereference
                            .message(self.raw),
                    );
                }
                if !literal_errors.is_empty() && matches!(expr.as_ref(), Expr::ClassLiteral(..)) {
                    return Ok(());
                }
                self.expression(expected, *offset, expr, scope)
            }
            ValueSite::Array { .. } => unreachable!("array values are handled above"),
        }
    }

    /// javac attributes an unresolved element type as an error type without further diagnostics.
    fn resolved(&self, ty: &Type) -> Result<bool> {
        Ok(match ty {
            Type::Array(component, _) => self.resolved(component)?,
            Type::Object(name) | Type::Parameterized(name, _) => self.classes.find(name)?.is_some(),
            _ => true,
        })
    }

    fn is_annotation(&self, ty: &Type) -> Result<bool> {
        Ok(match ty {
            Type::Object(name) => self
                .classes
                .find(name)?
                .is_some_and(|c| c.definition.is_some()),
            _ => false,
        })
    }

    fn expression(
        &mut self,
        expected: Option<&Type>,
        offset: usize,
        expr: &Rc<Expr>,
        scope: Option<&str>,
    ) -> Result<()> {
        match (self.operand(expr, scope)?, expected) {
            (AttributedOperand::Known(operand), Some(expected)) => {
                if let Some(problem) = operand.check(self.classes, expr, expected)? {
                    self.report(offset, problem);
                }
            }
            // javac still checks an enum value whose qualifier failed to resolve.
            (AttributedOperand::Failed(failure), Some(expected))
                if failure != offset
                    && matches!(**expr, Expr::Field(..))
                    && let Some(name) = expected.class_name()
                    && self
                        .classes
                        .find(&name)?
                        .is_some_and(|class| class.flags & ENUM != 0) =>
            {
                self.report(offset, Problem::MustBeEnumConstant);
            }
            (AttributedOperand::Deferred, Some(expected))
                if let Some(declaration) = self.local_declaration
                    && let Some(source) = self.host.and_then(|c| c.source.as_deref()) =>
            {
                source
                    .local_annotation_values
                    .borrow_mut()
                    .entry(declaration)
                    .or_default()
                    .push(DeferredValue {
                        offset,
                        expr: expr.clone(),
                        expected: expected.clone(),
                    });
            }
            _ => {}
        }
        Ok(())
    }

    fn operand(&mut self, expr: &Expr, scope: Option<&str>) -> Result<AttributedOperand> {
        let mut complete = true;
        let mut failure = None;
        visit_members(expr, &mut |member| {
            if failure.is_some() {
                return;
            }
            match self.member(member, scope) {
                Ok(Member::Field(owner, field)) => {
                    // javac's `checkInit` in a static field's annotations.
                    if self.static_field
                        && let Expr::Name(..) = member
                        && let Some(offset) = member.member_offset()
                        && field.flags & STATIC != 0
                        && scope == Some(owner.name.as_str())
                        && field.offset.is_some_and(|at| at > offset)
                    {
                        failure = Some((offset, Problem::ForwardReference));
                        return;
                    }
                    if let Some(offset) = member.member_offset()
                        && let Some(reflective) = crate::lint::preview::reflective(
                            self.classes,
                            &field.annotations,
                            &owner.name,
                        )
                    {
                        if reflective {
                            (self.warn_preview)(offset, field.name.clone());
                        } else {
                            (self.emit)(
                                offset,
                                crate::lint::preview::disabled_message(&field.name, self.raw),
                            );
                        }
                    }
                }
                Ok(Member::Value) => {}
                Ok(Member::Missing(offset, problem) | Member::Unbound(offset, problem)) => {
                    failure = Some((offset, problem))
                }
                Ok(Member::Unknown) | Err(_) => complete = false,
            }
        });
        if let Some((offset, problem)) = failure {
            self.report(offset, problem);
            return Ok(AttributedOperand::Failed(offset));
        }
        if !complete {
            return Ok(AttributedOperand::Deferred);
        }
        if let Expr::ClassLiteral(ty, _) = expr {
            if !self.resolved(ty)? {
                return Ok(AttributedOperand::Invalid);
            }
            let argument = match crate::types::wrapper(ty) {
                Some((wrapper, _)) => Type::Object(wrapper.into()),
                None if *ty == Type::Void => Type::Object("java/lang/Void".into()),
                None => ty.clone(),
            };
            return Ok(AttributedOperand::Known(Operand {
                ty: Some(Type::Parameterized(CLASS.into(), vec![argument])),
                constant: None,
                enum_constant: false,
            }));
        }
        let constant = crate::constant::evaluate(expr, &|member| {
            let Member::Field(_, field) = self.member(member, scope)? else {
                return Ok(None);
            };
            Ok(field
                .constant
                .get()
                .map(|value| Constant::from_field(value, &field.ty)))
        })
        .unwrap_or(None);
        let mut operand = Operand {
            ty: constant.as_ref().map(Constant::ty),
            constant,
            enum_constant: false,
        };
        if operand.ty.is_none() {
            match expr {
                Expr::Null => operand.ty = Some(Type::Null),
                Expr::Name(..) | Expr::Field(..) => {
                    if let Member::Field(_, field) = self.member(expr, scope)? {
                        operand.ty = Some(field.ty.clone());
                        operand.enum_constant = field.flags & ENUM != 0;
                    }
                }
                _ => {}
            }
        }
        Ok(AttributedOperand::Known(operand))
    }

    fn member(&self, expr: &Expr, scope: Option<&str>) -> Result<Member<'c>> {
        let scope = match scope {
            Some(name) => match self.classes.find(name)? {
                Some(class) => Some(class),
                None => return Ok(Member::Unknown),
            },
            None => None,
        };
        let Some(context) = scope.or(self.host) else {
            return Ok(Member::Unknown);
        };
        match expr {
            Expr::Name(name, offset) => self.simple(name, offset.unwrap_or(0), scope, context),
            Expr::Field(base, _, _)
                if matches!(
                    base.as_ref(),
                    Expr::This(_) | Expr::Super(..) | Expr::EnclosingThis(..)
                ) =>
            {
                Ok(Member::Value)
            }
            Expr::Field(base, name, offset) => {
                let Some((Some(qualifier), _)) = crate::constant::member(expr) else {
                    return Ok(Member::Unknown);
                };
                let package = context.name.rsplit_once('/').map_or("", |p| p.0);
                let owner = self
                    .classes
                    .resolve_class(&context.imports, package, &qualifier)
                    .ok()
                    .flatten();
                if owner.is_none()
                    && let Expr::Field(inner, class_name, inner_site) = base.as_ref()
                    && let Some((package, _)) = qualifier.rsplit_once('/')
                    && !self.qualifier_resolves(inner, package, context, scope)?
                {
                    let site = inner_site.map_or(0, |site| site.selector);
                    let dotted = package.replace('/', ".");
                    let problem = if self.classes.has_package(package, false)? {
                        Problem::UnknownPackageClass(class_name.clone(), dotted)
                    } else {
                        Problem::MissingPackage(dotted)
                    };
                    return Ok(Member::Missing(site, problem));
                }
                let Some(owner) = owner else {
                    // An unknown package prefix is reported elsewhere.
                    return Ok(match self.member(base, scope.map(|c| c.name.as_str()))? {
                        Member::Field(..) | Member::Value => Member::Value,
                        missing @ Member::Missing(..) => missing,
                        unbound @ Member::Unbound(..)
                            if matches!(base.as_ref(), Expr::Name(..)) =>
                        {
                            unbound
                        }
                        _ => Member::Unknown,
                    });
                };
                let search = if scope.is_some() {
                    self.classes.search_field_from(owner, name, context)?
                } else {
                    self.classes.search_package_field(owner, name, context)?
                };
                let inaccessible = match search {
                    FieldSearch::Inaccessible(owner, field) => Some((owner, field)),
                    // Outside every class body, as for a top-level class's annotations, no private
                    // member is accessible.
                    FieldSearch::Found(owner, field)
                        if field.flags & crate::syntax::PRIVATE != 0
                            && (scope.is_none()
                                || !self.classes.member_accessible(
                                    context,
                                    owner,
                                    field.flags,
                                )?) =>
                    {
                        Some((owner, field))
                    }
                    _ => None,
                };
                if let Some((declaring, field)) = inaccessible {
                    return Ok(Member::Missing(
                        offset.map_or(0, |site| site.selector),
                        Problem::InaccessibleField(
                            name.clone(),
                            self.classes.qualified_name(&declaring.name),
                            field.flags,
                        ),
                    ));
                }
                Ok(match search.unique(name)? {
                    Some((owner, field)) => Member::Field(owner, field),
                    None => Member::Missing(
                        offset.map_or(0, |site| site.selector),
                        Problem::UnknownVariable(
                            name.clone(),
                            Some((
                                owner.location_kind(),
                                crate::diagnostics::location_name(self.classes, owner, true),
                            )),
                        ),
                    ),
                })
            }
            _ => Ok(Member::Unknown),
        }
    }

    /// Whether `inner`, the qualifier of a qualifier, names a class or a value, so that javac
    /// does not read it as a package.
    fn qualifier_resolves(
        &self,
        inner: &Expr,
        package: &str,
        context: &'c Class,
        scope: Option<&'c Class>,
    ) -> Result<bool> {
        let enclosing = context.name.rsplit_once('/').map_or("", |p| p.0);
        let mut prefix = package;
        loop {
            if self
                .classes
                .resolve_class(&context.imports, enclosing, prefix)
                .ok()
                .flatten()
                .is_some()
            {
                return Ok(true);
            }
            match prefix.rsplit_once('/') {
                Some((head, _)) => prefix = head,
                None => break,
            }
        }
        let mut first = inner;
        while let Expr::Field(base, ..) = first {
            first = base;
        }
        Ok(match first {
            Expr::Name(..) => !matches!(
                self.member(first, scope.map(|c| c.name.as_str()))?,
                Member::Unbound(..) | Member::Missing(..)
            ),
            _ => true,
        })
    }

    fn simple(
        &self,
        name: &str,
        offset: usize,
        scope: Option<&'c Class>,
        context: &'c Class,
    ) -> Result<Member<'c>> {
        let local = self.declared == Some(name)
            || self
                .parameters
                .as_deref()
                .is_some_and(|names| names.iter().any(|n| n == name));
        // Locals are checked with the body, see `local_annotation_values`.
        if self.body && (local || self.parameters.is_none()) {
            return Ok(Member::Unknown);
        }
        // A parameter is no constant.
        if local {
            return Ok(Member::Value);
        }
        let mut current = scope;
        while let Some(class) = current {
            if let Some((owner, field)) = self
                .classes
                .search_field_from(class, name, context)?
                .unique(name)?
            {
                return Ok(Member::Field(owner, field));
            }
            current = class
                .enclosing
                .as_deref()
                .map(|outer| self.classes.get(outer))
                .transpose()?;
        }
        if let Some((owner, field)) = self.classes.imported_field(context, name)? {
            return Ok(Member::Field(owner, field));
        }
        let location = scope
            .filter(|class| class.anonymous.is_none())
            .map(|class| {
                let name = crate::diagnostics::location_name(self.classes, class, false);
                (class.location_kind(), name)
            });
        Ok(Member::Unbound(
            offset,
            Problem::UnknownVariable(name.into(), location),
        ))
    }
}

fn visit_members<'x>(expr: &'x Expr, visit: &mut impl FnMut(&'x Expr)) {
    match expr {
        Expr::Name(..) | Expr::Field(..) => visit(expr),
        Expr::Unary(_, e, _) | Expr::ReferenceCast(_, e, ..) => {
            visit_members(e, visit);
        }
        Expr::Binary(a, _, b, _)
        | Expr::Compare(a, _, b, _)
        | Expr::And(a, b, _)
        | Expr::Or(a, b, _) => {
            visit_members(a, visit);
            visit_members(b, visit);
        }
        Expr::Conditional(c, a, b, _) => {
            visit_members(c, visit);
            visit_members(a, visit);
            visit_members(b, visit);
        }
        _ => {}
    }
}

/// Expressions accepted by javac's `MemberEnter.InitTreeVisitor` in an annotation value.
fn allowable(expr: &Expr) -> bool {
    match expr {
        Expr::Int(_)
        | Expr::Long(_)
        | Expr::Float(_)
        | Expr::Double(_)
        | Expr::Char(_)
        | Expr::String(_)
        | Expr::Boolean(_)
        | Expr::Null
        | Expr::This(_)
        | Expr::Super(..)
        | Expr::EnclosingThis(..)
        | Expr::ClassLiteral(..)
        | Expr::Name(..)
        | Expr::ScopedName(..)
        | Expr::StaticTypeVariable(..)
        | Expr::TypeQualifier(..) => true,
        Expr::Field(base, ..) | Expr::Unary(_, base, _) | Expr::ReferenceCast(_, base, ..) => {
            allowable(base)
        }
        Expr::Binary(a, _, b, _)
        | Expr::Compare(a, _, b, _)
        | Expr::And(a, b, _)
        | Expr::Or(a, b, _) => allowable(a) && allowable(b),
        Expr::Conditional(c, a, b, _) => allowable(c) && allowable(a) && allowable(b),
        _ => false,
    }
}
