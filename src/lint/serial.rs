use super::{SourceWarnings, Warning, WarningKind};
use crate::classpath::Classes;
use crate::diagnostics::TypePrinter;
use crate::syntax::*;

const SERIALIZABLE: &str = "java/io/Serializable";

#[derive(Clone, Copy)]
pub(crate) enum AccessScope {
    Element,
    Lambda,
}

impl AccessScope {
    pub(crate) fn for_class(class: &Class, classes: &Classes<'_>) -> Result<Option<Self>> {
        if !classes.warn_serial_access && !classes.lint_serial {
            return Ok(None);
        }
        let scopes = classes.serial_scopes.borrow();
        if !scopes.is_empty() {
            let mut enclosing = Some(class);
            while let Some(owner) = enclosing {
                if let Some(scope) = scopes.get(owner.name.as_str()) {
                    return Ok(Some(*scope));
                }
                enclosing = owner
                    .enclosing
                    .as_deref()
                    .map(|name| classes.find(name))
                    .transpose()?
                    .flatten();
            }
        }
        Ok(
            (classes.warn_serial_access && classes.is_subtype(&class.name, SERIALIZABLE)?)
                .then_some(Self::Element),
        )
    }

    pub(super) fn message(self, member: &str, raw: bool) -> String {
        let (scope, label) = match self {
            Self::Element => ("element", ""),
            Self::Lambda => ("lambda", "[serial] "),
        };
        let key = format!("compiler.warn.access.to.member.from.serializable.{scope}");
        if raw {
            format!("{key}: {member}")
        } else {
            format!("warning: {label}{}", crate::messages::msg!(&key, member))
        }
    }

    pub(crate) fn method(
        self,
        classes: &Classes<'_>,
        owner: &Class,
        method: &Method,
        offset: Option<usize>,
        raw: bool,
    ) {
        self.check(classes, owner, method.flags, false, offset, || {
            if !raw {
                let simplify = crate::diagnostics::names::simplified(classes, raw);
                let mut names = crate::diagnostics::names::SimpleNames::new(simplify);
                names.add_method(classes, owner, method);
                return crate::diagnostics::simple_method_symbol(
                    classes, owner, method, false, &names,
                );
            }
            let name = if method.name == "<init>" {
                &classes.qualified_name(&owner.name)
            } else {
                &method.name
            };
            crate::diagnostics::method_symbol(classes, method, name)
        });
    }

    pub(crate) fn field(
        self,
        classes: &Classes<'_>,
        owner: &Class,
        field: &Field,
        offset: Option<usize>,
    ) {
        self.check(classes, owner, field.flags, true, offset, || {
            field.name.clone()
        });
    }

    fn check(
        self,
        classes: &Classes<'_>,
        owner: &Class,
        flags: u16,
        field: bool,
        offset: Option<usize>,
        member: impl FnOnce() -> String,
    ) {
        let Some(offset) = offset else { return };
        if matches!(self, Self::Lambda) {
            let pkg = owner.name.rsplit_once('/').map_or("", |(p, _)| p);
            if !(pkg.starts_with("java/")
                || pkg.starts_with("javax/")
                || pkg.starts_with("sun/")
                || pkg.contains("/internal/"))
            {
                return;
            }
        }
        let mut non_public = flags & PUBLIC == 0;
        let mut current = Some(owner);
        while let Some(class) = current {
            non_public |= class.flags & PUBLIC == 0;
            current = class
                .enclosing
                .as_deref()
                .and_then(|name| classes.find(name).ok().flatten());
        }
        if non_public
            && !(field && classes.is_lexically_local(owner).unwrap_or(false))
            && !classes
                .is_subtype(&owner.name, SERIALIZABLE)
                .unwrap_or(false)
        {
            classes.warnings.borrow_mut().push(Warning {
                offset,
                kind: WarningKind::SerializableAccess(self, member()),
            });
        }
    }
}

pub(crate) struct Diagnostic {
    pub(super) class_end: usize,
    pub(super) member: usize,
    key: Box<str>,
    arguments: String,
    description: String,
}

impl Diagnostic {
    pub(super) fn encode(&self, out: &mut super::events::Writer) {
        out.number(self.class_end);
        out.number(self.member);
        out.text(&self.key);
        out.text(&self.arguments);
        out.text(&self.description);
    }

    pub(super) fn decode(input: &mut super::events::Reader<'_>) -> Option<Self> {
        Some(Self {
            class_end: input.number()?,
            member: input.number()?,
            key: input.text()?.into(),
            arguments: input.text()?,
            description: input.text()?,
        })
    }

    pub(super) fn message(&self, raw: bool) -> String {
        if raw {
            let separator = if self.arguments.is_empty() { "" } else { ": " };
            format!("compiler.warn.{}{separator}{}", self.key, self.arguments)
        } else {
            format!("warning: [serial] {}", self.description)
        }
    }
}

pub(crate) struct FieldSite {
    pub field: usize,
    pub null: usize,
}

struct Checker<'a> {
    null_fields: &'a [FieldSite],
    class: &'a Class,
    classes: &'a Classes<'a>,
    events: &'a mut Vec<Warning>,
    class_end: usize,
    member: usize,
    external: bool,
}

pub(crate) fn check(
    class: &Class,
    classes: &Classes<'_>,
    warnings: &mut SourceWarnings,
) -> Result<()> {
    let Some(sites) = &class.hierarchy_sites else {
        return Ok(());
    };
    if class.anonymous.is_some() && !(class.flags & ENUM != 0 && classes.compiler_level >= 22)
        || class.flags & ANNOTATION != 0
    {
        return Ok(());
    }
    match classes.is_subtype(&class.name, SERIALIZABLE) {
        Ok(true) => {}
        // A supertype is missing or hidden, which is reported elsewhere.
        Err(_) if classes.recover_missing => return Ok(()),
        other => return other.map(|_| ()),
    }
    let mut check = Checker {
        class,
        classes,
        events: &mut warnings.events,
        null_fields: &warnings.serial_fields,
        class_end: sites.end,
        member: sites.declaration,
        external: classes.is_subtype(&class.name, "java/io/Externalizable")?,
    };
    let ordinary = class.flags & (INTERFACE | ENUM) == 0 && class.components.is_none();
    if ordinary {
        check.constructor()?;
        if !class.fields.iter().any(|f| f.name == "serialVersionUID") {
            check.warn_symbols("missing.SVUID", &[Argument::Class(&class.name)]);
        }
    }
    let check_fields = ordinary
        && !class
            .fields
            .iter()
            .any(|f| f.name == "serialPersistentFields");
    for field in &class.fields {
        if let Some(offset) = field.offset {
            check.member = offset;
            if check_fields && field.flags & (STATIC | TRANSIENT) == 0 {
                check.instance_field(&field.ty)?;
            }
            check.field(field);
        }
    }
    for method in &class.methods {
        if let Some(span) = method.source_span.as_deref() {
            check.member = span.name;
            check.method(method, span.clone())?;
        }
    }
    Ok(())
}

/// A warning argument. The plain text names classes and types as javac's rich formatter does.
enum Argument<'a> {
    Text(&'a str),
    Class(&'a str),
    Type(&'a Type),
}

impl Checker<'_> {
    fn warn_symbols(&mut self, key: &'static str, arguments: &[Argument<'_>]) {
        let simplify = crate::diagnostics::names::simplified(self.classes, false);
        let mut names = crate::diagnostics::names::SimpleNames::new(simplify);
        for argument in arguments {
            match argument {
                Argument::Text(_) => {}
                Argument::Class(class) => names.add_symbol(self.classes, class),
                Argument::Type(ty) => names.add(self.classes, ty),
            }
        }
        let print = |plain: bool| -> Vec<String> {
            let mut printer = TypePrinter::new(self.classes);
            if plain {
                printer = printer.names(&names);
            }
            arguments
                .iter()
                .map(|argument| match argument {
                    Argument::Text(text) => (*text).to_owned(),
                    Argument::Class(class) if plain => names.display_symbol(self.classes, class),
                    Argument::Class(class) => self.classes.qualified_name(class),
                    Argument::Type(ty) => printer.print(ty),
                })
                .collect()
        };
        self.push(self.member, key, &print(false), &print(true));
    }

    fn warn_at(&mut self, offset: usize, key: &'static str, arguments: &[&str]) {
        self.push(offset, key, arguments, arguments);
    }

    fn push<T: std::borrow::Borrow<str> + std::fmt::Display>(
        &mut self,
        offset: usize,
        key: &'static str,
        arguments: &[T],
        plain: &[T],
    ) {
        let args: Vec<&dyn std::fmt::Display> = plain.iter().map(|a| a as _).collect();
        let description = crate::messages::message(&format!("compiler.warn.{key}"), &args);
        self.events.push(Warning {
            offset,
            kind: WarningKind::Serial(Diagnostic {
                class_end: self.class_end,
                member: self.member,
                key: key.into(),
                arguments: arguments.join(", "),
                description,
            }),
        });
    }

    fn warn(&mut self, key: &'static str, arguments: &[&str]) {
        self.warn_at(self.member, key, arguments);
    }

    fn constructor(&mut self) -> Result<()> {
        let no_args = |m: &Method| m.name == "<init>" && m.params.is_empty();
        if self.external {
            if !self
                .class
                .methods
                .iter()
                .any(|m| no_args(m) && m.flags & PUBLIC != 0)
            {
                self.warn("externalizable.missing.public.no.arg.ctor", &[]);
            }
        } else {
            let mut parent = self.class.parent.as_deref();
            while let Some(name) = parent {
                let class = self.classes.get(name)?;
                if !self.classes.is_subtype(name, SERIALIZABLE)? {
                    if class.methods.iter().any(|m| {
                        no_args(m) && (m.flags & PRIVATE != 0 || class.outer_instance().is_some())
                    }) {
                        let name = self.classes.qualified_name(name);
                        self.warn("serializable.missing.access.no.arg.ctor", &[&name]);
                    }
                    break;
                }
                parent = class.parent.as_deref();
            }
        }
        Ok(())
    }

    fn instance_field(&mut self, ty: &Type) -> Result<()> {
        let mut element = ty;
        while let Type::Array(t, _) = element {
            element = t;
        }
        if element.reference()
            && !crate::types::assignable(self.classes, element, &Type::Object(SERIALIZABLE.into()))?
        {
            if element == ty {
                self.warn("non.serializable.instance.field", &[]);
            } else {
                let key = "non.serializable.instance.field.array";
                self.warn_symbols(key, &[Argument::Type(element)]);
            }
        }
        Ok(())
    }

    fn literal_constant(&self, field: &Field) -> bool {
        if field.flags & FINAL == 0 || !matches!(field.ty, Type::Float | Type::Double | Type::Char)
        {
            return false;
        }
        let init = field.initializer.as_deref().or_else(|| {
            self.class
                .methods
                .iter()
                .find(|m| m.name == "<clinit>")?
                .body
                .iter()
                .find_map(|s| match &s.kind {
                    Stmt::InitStatic(index, e)
                        if std::ptr::eq(&self.class.fields[*index], field) =>
                    {
                        Some(e)
                    }
                    _ => None,
                })
        });
        let Some(init) = init else { return false };
        let mut expr = &init.expr;
        while let Expr::Unary(UnaryOp::Neg | UnaryOp::Plus, value, _) = expr {
            expr = value;
        }
        matches!(
            expr,
            Expr::Float(_) | Expr::Double(_) | Expr::Char(_) | Expr::Int(_) | Expr::Long(_)
        )
    }

    fn field(&mut self, field: &Field) {
        let name = field.name.as_str();
        if !matches!(name, "serialVersionUID" | "serialPersistentFields") {
            return;
        }
        if self.class.flags & ENUM != 0 {
            self.warn("ineffectual.serial.field.enum", &[name]);
        } else if name == "serialVersionUID" {
            let owner = [Argument::Class(&self.class.name)];
            if field.flags & (STATIC | FINAL) != STATIC | FINAL {
                self.warn_symbols("improper.SVUID", &owner);
            }
            if field.ty != Type::Long {
                self.warn_symbols("long.SVUID", &owner);
            }
            if field.constant.get().is_none() && !self.literal_constant(field) {
                self.warn_symbols("constant.SVUID", &owner);
            }
        } else if self.class.flags & INTERFACE != 0 {
            self.warn("ineffectual.serial.field.interface", &[]);
        } else if self.class.components.is_some() {
            self.warn("ineffectual.serial.field.record", &[]);
        } else {
            if field.flags & (PRIVATE | STATIC | FINAL) != PRIVATE | STATIC | FINAL {
                self.warn("improper.SPF", &[]);
            }
            if field.ty != Type::Object("java/io/ObjectStreamField".into()).array_of(1) {
                self.warn("OSF.array.SPF", &[]);
            }
            if self.external {
                self.warn("ineffectual.serial.field.externalizable", &[]);
            }
            if let Some(site) = self.null_fields.iter().find(|s| s.field == self.member) {
                self.warn_at(site.null, "SPF.null.init", &[]);
            }
        }
    }

    fn method(&mut self, m: &Method, span: MethodSpan) -> Result<()> {
        let name = m.name.as_str();
        if self.external && self.classes.compiler_level >= 22 {
            let external_param = match name {
                "writeExternal" => "java/io/ObjectOutput",
                "readExternal" => "java/io/ObjectInput",
                _ => "",
            };
            if m.ret == Type::Void
                && m.flags & PUBLIC != 0
                && matches!(m.params.as_slice(), [(_, ty)] if ty.declared_name() == Some(external_param))
            {
                if self.class.flags & ENUM != 0 {
                    self.warn("ineffectual.extern.method.enum", &[name]);
                } else if self.class.components.is_some() {
                    self.warn("ineffectual.externalizable.method.record", &[name]);
                }
            }
        }
        let (stream, returns_object, exceptions): (_, _, &[_]) = match name {
            "writeObject" => (
                Some("java/io/ObjectOutputStream"),
                false,
                &["java/io/IOException"],
            ),
            "readObject" => (
                Some("java/io/ObjectInputStream"),
                false,
                &["java/io/IOException", "java/lang/ClassNotFoundException"],
            ),
            "readObjectNoData" => (None, false, &["java/io/ObjectStreamException"]),
            "writeReplace" | "readResolve" => (None, true, &["java/io/ObjectStreamException"]),
            _ => return Ok(()),
        };
        if self.class.flags & ENUM != 0 {
            self.warn("ineffectual.serial.method.enum", &[name]);
            return Ok(());
        }
        if self.class.flags & INTERFACE != 0 {
            if !returns_object && m.flags & PRIVATE == 0 {
                self.warn("non.private.method.weaker.access", &[]);
            } else if returns_object && m.flags & (STATIC | ABSTRACT | PRIVATE) == 0 {
                self.warn("default.ineffective", &[]);
            }
            return Ok(());
        }
        if self.class.components.is_some() && !returns_object {
            self.warn("ineffectual.serial.method.record", &[name]);
            return Ok(());
        }
        if returns_object {
            if m.flags & (STATIC | ABSTRACT) != 0 {
                self.warn("serial.concrete.instance.method", &[name]);
            }
        } else {
            if m.flags & PRIVATE == 0 {
                self.warn("serial.method.not.private", &[name]);
            }
            if m.flags & STATIC != 0 {
                self.warn("serial.method.static", &[name]);
            }
        }
        let ret = if returns_object {
            Type::Object("java/lang/Object".into())
        } else {
            Type::Void
        };
        if m.ret != ret {
            self.warn_symbols(
                "serial.method.unexpected.return.type",
                &[
                    Argument::Text(name),
                    Argument::Type(&m.ret),
                    Argument::Type(&ret),
                ],
            );
        }
        if let Some(expected) = stream {
            match m.params.as_slice() {
                [(_, ty)] if *ty == Type::Object(expected.into()) => {}
                [(_, ty)] => {
                    self.warn_symbols(
                        "serial.method.parameter.type",
                        &[
                            Argument::Text(name),
                            Argument::Class(expected),
                            Argument::Type(ty),
                        ],
                    );
                }
                args => self.warn("serial.method.one.arg", &[name, &args.len().to_string()]),
            }
        } else if let Some(offset) = span.first_parameter {
            self.warn_at(offset, "serial.method.no.args", &[name]);
        }
        let mut signatures = m
            .binary_signature
            .as_deref()
            .unwrap_or("")
            .split('^')
            .skip(1);
        for ty in &m.exceptions {
            let signature = signatures.next();
            let mut permitted = false;
            for allowed in exceptions
                .iter()
                .copied()
                .chain(["java/lang/RuntimeException", "java/lang/Error"])
            {
                if self.classes.is_subtype(ty, allowed)? {
                    permitted = true;
                    break;
                }
            }
            if !permitted {
                let exception = signature
                    .and_then(|s| s.strip_prefix('T')?.strip_suffix(';'))
                    .map_or(Argument::Class(ty), Argument::Text);
                let key = "serial.method.unexpected.exception";
                self.warn_symbols(key, &[Argument::Text(name), exception]);
            }
        }
        if self.external && !returns_object {
            self.warn("ineffectual.serial.method.externalizable", &[name]);
        }
        Ok(())
    }
}
