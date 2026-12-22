use super::{Class, Classes, INTERFACE, Method, PUBLIC, Result, STATIC, Type};
use crate::diagnostics::plain;

pub(super) enum BadMember {
    Field(usize),
    Method(usize),
    ConstantType(String),
    Version(u16, u16, u16),
    Unreadable(String),
}

pub(super) enum BadClassFile {
    Malformed { member: BadMember, path: String },
    CompletionFailure,
}

/// javac's Symtab substitutes certain platform types when class loading fails.
pub(super) fn synthesize(name: &str) -> Option<Class> {
    let primitive = match name {
        "java/lang/Cloneable"
        | "java/io/Serializable"
        | "java/lang/AutoCloseable"
        | "java/lang/invoke/LambdaMetafactory"
        | "java/lang/invoke/SerializedLambda"
        | "java/lang/invoke/StringConcatFactory" => None,
        "java/lang/Void" => Some(("voidValue", Type::Void)),
        "java/lang/Float" => Some(("floatValue", Type::Float)),
        "java/lang/Double" => Some(("doubleValue", Type::Double)),
        _ => return None,
    };
    let flags = if primitive.is_some() {
        PUBLIC
    } else {
        PUBLIC | INTERFACE
    };
    let mut class = Class::descriptor(
        name.into(),
        Some("java/lang/Object".into()),
        flags,
        vec![],
        Default::default(),
    );
    if let Some((unbox, ty)) = primitive {
        let boxed = Type::Object(name.into());
        for (method, flags, params, ret) in [
            (
                "valueOf",
                PUBLIC | STATIC,
                vec![(String::new(), ty.clone())],
                boxed,
            ),
            (unbox, PUBLIC, vec![], ty),
        ] {
            class.methods.push(Method {
                name: method.into(),
                flags,
                params,
                ret,
                body: vec![].into(),
                deprecated: false,
                source_span: None,
                binary_metadata: None,
                parameter_annotations: Default::default(),
                annotations: Default::default(),
                override_site: None,
                binary_signature: None,
                exceptions: Default::default(),
                final_params: Default::default(),
            });
        }
    }
    Some(class)
}

impl Classes<'_> {
    pub fn is_bad_class(&self, name: &str) -> bool {
        !self.bad_classes.is_empty()
            && self.bad_classes.get(name).is_some()
            && self.source_class(name).is_none()
            && !self.headers.contains_key(name)
    }

    pub fn bad_member_owner(&self, owner: &Class) -> Result<Option<String>> {
        if self.bad_classes.is_empty() {
            return Ok(None);
        }
        self.bad_supertype(&owner.name)
    }

    /// The class itself or the first of its supertypes that cannot be loaded.
    pub fn bad_supertype(&self, name: &str) -> Result<Option<String>> {
        if let Some(missing) = self.missing_supertype_of(name)? {
            return Ok(Some(missing));
        }
        if self.bad_classes.is_empty() {
            return Ok(None);
        }
        let mut pending = vec![name];
        let mut seen = crate::hash::HashSet::default();
        while let Some(name) = pending.pop() {
            if seen.insert(name)
                && let Some(class) = self.find(name)?
            {
                if self.is_bad_class(name) {
                    return Ok(Some(name.to_owned()));
                }
                pending.extend(class.interfaces.iter().map(String::as_str));
                pending.extend(class.parent.as_deref());
            }
        }
        Ok(None)
    }

    /// Notes the bad class that javac's `Types.asSuper` fails to complete on its way from
    /// `source` to `target`, which are subtypes if `found`.
    pub(super) fn pass_bad_class(&self, source: &str, target: &str, found: bool) -> Result<bool> {
        enum Search {
            Found,
            Missing,
            Bad(String),
        }
        fn search<'a>(
            classes: &'a Classes<'_>,
            name: &'a str,
            target: &str,
            seen: &mut crate::hash::HashSet<&'a str>,
        ) -> Result<Search> {
            if name == target {
                return Ok(Search::Found);
            }
            if !seen.insert(name) {
                return Ok(Search::Missing);
            }
            let Some(class) = classes.find(name)? else {
                return Ok(Search::Missing);
            };
            if classes.is_bad_class(name) {
                return Ok(Search::Bad(name.to_owned()));
            }
            if let Some(parent) = &class.parent {
                match search(classes, parent, target, seen)? {
                    Search::Missing => {}
                    end => return Ok(end),
                }
            }
            let interface = classes.find(target)?.is_some_and(|c| c.flags & INTERFACE != 0);
            if classes.is_bad_class(target) {
                return Ok(Search::Bad(target.to_owned()));
            }
            for parent in class.interfaces.iter().filter(|_| interface) {
                match search(classes, parent, target, seen)? {
                    Search::Missing => {}
                    end => return Ok(end),
                }
            }
            Ok(Search::Missing)
        }
        // Only the way to an interface may have skipped a superclass.
        let interface = matches!(self.find(target), Ok(Some(c)) if c.flags & INTERFACE != 0);
        if self.bad_classes.is_empty() && !(found && interface) {
            return Ok(false);
        }
        let Search::Bad(name) = search(self, source, target, &mut Default::default())? else {
            return Ok(false);
        };
        self.passed_bad_class.replace(Some(name));
        Ok(true)
    }

    /// Runs a search that goes on past bad classes. javac finds only the first of them.
    pub fn pass_first<T>(&self, types: &[Type], search: impl FnOnce() -> T) -> T {
        let before = self.passed_bad_class.take();
        let result = search();
        let noted = self.passed_bad_class.take().map(|bad| {
            let mut names = types.iter().filter_map(Type::declared_name);
            let first = names.find_map(|name| self.bad_supertype(name).ok().flatten());
            first.unwrap_or(bad)
        });
        self.passed_bad_class.replace(before.or(noted));
        result
    }

    /// Like `pass_bad_class` where javac asks for all supertypes. Whether one of them is bad.
    pub fn pass_supertypes(&self, name: &str) -> Result<bool> {
        if let Some(bad) = self.bad_supertype(name)? {
            if !self.is_bad_class(&bad) {
                return Err(super::completion::unknown_class_error(&bad));
            }
            self.passed_bad_class.replace(Some(bad));
            return Ok(true);
        }
        Ok(false)
    }

    /// Like `pass_bad_class` for a type argument of a functional interface.
    pub fn pass_type_argument(&self, argument: &Type) -> Result<()> {
        let ty = match argument {
            Type::Extends(ty) | Type::Super(ty) => ty,
            ty => ty,
        };
        if let Some(bad) = self.bad_signature_type(ty)? {
            self.passed_bad_class.replace(Some(bad));
        }
        Ok(())
    }

    pub fn take_passed_bad_class(&self) -> Option<String> {
        if self.bad_classes.is_empty() {
            return None;
        }
        self.passed_bad_class.take()
    }

    pub fn bad_signature_type(&self, ty: &Type) -> Result<Option<String>> {
        let mut element = ty;
        while let Type::Array(t, _) = element {
            element = t;
        }
        let Some(name) = element.declared_name() else {
            return Ok(None);
        };
        Ok((self.find(name)?.is_some() && self.is_bad_class(name)).then(|| name.to_owned()))
    }

    /// The message for a class that cannot be loaded or is missing.
    pub fn bad_class_message(&self, name: &str, raw: bool) -> String {
        let (Some(class), Some(bad)) = (self.loaded(name), self.bad_classes.get(name)) else {
            return crate::diagnostics::missing_class_message(self, name, raw);
        };
        let BadClassFile::Malformed { member, path } = bad else {
            return crate::diagnostics::completion_failure(&self.display_name(name, raw), raw);
        };
        let cause = match member {
            BadMember::Version(major, minor, max) => {
                crate::messages::diag!(raw, "compiler.misc.wrong.version", major, minor, max, 0)
            }
            BadMember::Unreadable(cause) => {
                crate::messages::diag!(raw, "compiler.misc.unable.to.access.file", cause)
            }
            BadMember::ConstantType(ty) => {
                let ty = self.display_name(ty, raw);
                crate::messages::diag!(raw, "compiler.misc.bad.constant.value.type", ty)
            }
            BadMember::Field(index) => {
                let field = &class.fields[*index];
                bad_flags_message(field.flags, "field", &field.name, raw)
            }
            BadMember::Method(index) => {
                let method = &class.methods[*index];
                let name = if method.name == "<init>" {
                    self.display_name(&class.name, raw)
                } else {
                    method.name.clone()
                };
                let member = crate::diagnostics::method_symbol(self, method, &name);
                bad_flags_message(method.flags, "method", &member, raw)
            }
        };
        let mut name = if raw { self.qualified_name(&class.name) } else { self.display_name(&class.name, false).into() };
        // Only the outer class tells the simple name of a class that cannot be read.
        if let BadMember::Unreadable(_) = member
            && let Some((outer, simple)) = class.name.rsplit_once('$')
            && self.loaded(outer).is_some()
            && !self.is_bad_class(outer)
        {
            name = match raw {
                true => plain::class_name(format!("{}.{simple}", self.display_name(outer, true)), simple),
                false => simple.to_owned(),
            };
        }
        if raw {
            let file = format!("{}.class", class.name.rsplit('/').next().unwrap());
            let file = plain::file(&file, path);
            format!(
                "compiler.err.cant.access: {name}, (compiler.misc.bad.class.file.header: {file}, ({cause}))"
            )
        } else {
            let header = crate::messages::msg!("compiler.misc.bad.class.file.header", path, cause);
            crate::messages::msg!("compiler.err.cant.access", name, header)
        }
    }
}

fn bad_flags_message(flags: u16, kind: &str, member: &str, raw: bool) -> String {
    let flags = [
        "public",
        "private",
        "protected",
        "static",
        "final",
        "synchronized",
        "volatile",
        "transient",
        "native",
        "interface",
        "abstract",
        "strictfp",
        "synthetic",
        "annotation",
        "enum",
        "mandated",
    ]
    .into_iter()
    .enumerate()
    .filter_map(|(bit, name)| (flags & (1 << bit) != 0).then_some(name))
    .collect::<Vec<_>>()
    .join(" ");
    crate::messages::diag!(raw, "compiler.misc.illegal.flag.combo", flags, kind, member)
}
