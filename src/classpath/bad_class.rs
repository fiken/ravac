use super::{Class, Classes, INTERFACE, Method, PUBLIC, Result, STATIC, Type};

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
        let mut pending = vec![owner.name.as_str()];
        let mut seen = crate::hash::HashSet::default();
        while let Some(name) = pending.pop() {
            if self.is_bad_class(name) {
                return Ok(Some(name.to_owned()));
            }
            if seen.insert(name)
                && let Some(class) = self.find(name)?
            {
                pending.extend(class.interfaces.iter().map(String::as_str));
                pending.extend(class.parent.as_deref());
            }
        }
        Ok(None)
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

    pub fn bad_class_message(&self, name: &str, raw: bool) -> String {
        let class = self.loaded(name).unwrap();
        let BadClassFile::Malformed { member, path } = self.bad_classes.get(name).unwrap() else {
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
        let name = self.display_name(&class.name, raw);
        if raw {
            let file = class.name.rsplit('/').next().unwrap();
            format!(
                "compiler.err.cant.access: {name}, (compiler.misc.bad.class.file.header: {file}.class, ({cause}))"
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
