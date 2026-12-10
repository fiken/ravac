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
        if raw {
            format!("compiler.warn.access.to.member.from.serializable.{scope}: {member}")
        } else {
            format!(
                "warning: {label}access to member {member} from serializable {scope} can be publicly accessible to untrusted code"
            )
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
            let name = if method.name == "<init>" {
                if raw {
                    &classes.qualified_name(&owner.name)
                } else {
                    owner
                        .member_name
                        .as_deref()
                        .unwrap_or_else(|| owner.name.rsplit('/').next().unwrap())
                }
            } else {
                &method.name
            };
            crate::diagnostics::display_method_symbol(classes, method, name, raw)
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
        || !classes.is_subtype(&class.name, SERIALIZABLE)?
    {
        return Ok(());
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
            let name = check.class_name();
            check.warn(
                "missing.SVUID",
                &[&name],
                format!("{name} has no serialVersionUID"),
            );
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

impl Checker<'_> {
    fn class_name(&self) -> String {
        self.class
            .local
            .as_ref()
            .map(|local| local.name.clone())
            .unwrap_or_else(|| self.classes.qualified_name(&self.class.name))
    }

    fn warn_at(
        &mut self,
        offset: usize,
        key: &'static str,
        arguments: &[&str],
        description: String,
    ) {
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

    fn warn(&mut self, key: &'static str, arguments: &[&str], description: String) {
        self.warn_at(self.member, key, arguments, description);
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
                self.warn(
                    "externalizable.missing.public.no.arg.ctor",
                    &[],
                    "an Externalizable class needs a public no-argument constructor".into(),
                );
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
                        self.warn(
                            "serializable.missing.access.no.arg.ctor",
                            &[&name],
                            format!("no accessible no-argument constructor in {name}"),
                        );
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
                self.warn(
                    "non.serializable.instance.field",
                    &[],
                    "instance field has a non-serializable type".into(),
                );
            } else {
                let name = TypePrinter::new(self.classes).print(element);
                self.warn(
                    "non.serializable.instance.field.array",
                    &[&name],
                    format!("array element type {name} is not serializable"),
                );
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
            self.warn(
                "ineffectual.serial.field.enum",
                &[name],
                format!("enum serialization ignores {name}"),
            );
        } else if name == "serialVersionUID" {
            let owner = self.class_name();
            if field.flags & (STATIC | FINAL) != STATIC | FINAL {
                self.warn(
                    "improper.SVUID",
                    &[&owner],
                    format!("{owner}.serialVersionUID must be static and final"),
                );
            }
            if field.ty != Type::Long {
                self.warn(
                    "long.SVUID",
                    &[&owner],
                    format!("{owner}.serialVersionUID must have type long"),
                );
            }
            if field.constant.get().is_none() && !self.literal_constant(field) {
                self.warn(
                    "constant.SVUID",
                    &[&owner],
                    format!("{owner}.serialVersionUID must be a compile-time constant"),
                );
            }
        } else if self.class.flags & INTERFACE != 0 {
            self.warn(
                "ineffectual.serial.field.interface",
                &[],
                format!("serialization ignores interface field {name}"),
            );
        } else if self.class.components.is_some() {
            self.warn(
                "ineffectual.serial.field.record",
                &[],
                format!("record serialization ignores {name}"),
            );
        } else {
            if field.flags & (PRIVATE | STATIC | FINAL) != PRIVATE | STATIC | FINAL {
                self.warn(
                    "improper.SPF",
                    &[],
                    format!("{name} must be private, static and final"),
                );
            }
            if field.ty != Type::Object("java/io/ObjectStreamField".into()).array_of(1) {
                self.warn(
                    "OSF.array.SPF",
                    &[],
                    format!("{name} must have type java.io.ObjectStreamField[]"),
                );
            }
            if self.external {
                self.warn(
                    "ineffectual.serial.field.externalizable",
                    &[],
                    format!("externalization ignores {name}"),
                );
            }
            if let Some(site) = self.null_fields.iter().find(|s| s.field == self.member) {
                self.warn_at(
                    site.null,
                    "SPF.null.init",
                    &[],
                    format!("{name} is initialized to null"),
                );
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
                    self.warn(
                        "ineffectual.extern.method.enum",
                        &[name],
                        format!("enum serialization ignores {name}"),
                    );
                } else if self.class.components.is_some() {
                    self.warn(
                        "ineffectual.externalizable.method.record",
                        &[name],
                        format!("record serialization ignores {name}"),
                    );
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
            self.warn(
                "ineffectual.serial.method.enum",
                &[name],
                format!("enum serialization ignores {name}"),
            );
            return Ok(());
        }
        if self.class.flags & INTERFACE != 0 {
            if !returns_object && m.flags & PRIVATE == 0 {
                self.warn(
                    "non.private.method.weaker.access",
                    &[],
                    format!("implementing {name} precludes a private serialization method"),
                );
            } else if returns_object && m.flags & (STATIC | ABSTRACT | PRIVATE) == 0 {
                self.warn(
                    "default.ineffective",
                    &[],
                    format!("serialization ignores the default method {name}"),
                );
            }
            return Ok(());
        }
        if self.class.components.is_some() && !returns_object {
            self.warn(
                "ineffectual.serial.method.record",
                &[name],
                format!("record serialization ignores {name}"),
            );
            return Ok(());
        }
        if returns_object {
            if m.flags & (STATIC | ABSTRACT) != 0 {
                self.warn(
                    "serial.concrete.instance.method",
                    &[name],
                    format!("{name} must be a concrete instance method"),
                );
            }
        } else {
            if m.flags & PRIVATE == 0 {
                self.warn(
                    "serial.method.not.private",
                    &[name],
                    format!("{name} must be private"),
                );
            }
            if m.flags & STATIC != 0 {
                self.warn(
                    "serial.method.static",
                    &[name],
                    format!("{name} must be an instance method"),
                );
            }
        }
        let ret = if returns_object {
            Type::Object("java/lang/Object".into())
        } else {
            Type::Void
        };
        if m.ret != ret {
            let mut types = TypePrinter::new(self.classes);
            let (actual, expected) = (types.print(&m.ret), types.print(&ret));
            self.warn(
                "serial.method.unexpected.return.type",
                &[name, &actual, &expected],
                format!("{name} returns {actual}, expected {expected}"),
            );
        }
        if let Some(expected) = stream {
            match m.params.as_slice() {
                [(_, ty)] if *ty == Type::Object(expected.into()) => {}
                [(_, ty)] => {
                    let actual = TypePrinter::new(self.classes).print(ty);
                    let expected = self.classes.qualified_name(expected);
                    self.warn(
                        "serial.method.parameter.type",
                        &[name, &expected, &actual],
                        format!("{name} takes a {expected} parameter"),
                    );
                }
                args => self.warn(
                    "serial.method.one.arg",
                    &[name, &args.len().to_string()],
                    format!("{name} requires one parameter"),
                ),
            }
        } else if let Some(offset) = span.first_parameter {
            self.warn_at(
                offset,
                "serial.method.no.args",
                &[name],
                format!("{name} takes no parameters"),
            );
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
                    .map_or_else(|| self.classes.qualified_name(ty), str::to_owned);
                self.warn(
                    "serial.method.unexpected.exception",
                    &[name, &exception],
                    format!("{name} declares unexpected exception {exception}"),
                );
            }
        }
        if self.external && !returns_object {
            self.warn(
                "ineffectual.serial.method.externalizable",
                &[name],
                format!("externalization ignores {name}"),
            );
        }
        Ok(())
    }
}
