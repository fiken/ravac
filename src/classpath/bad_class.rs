use super::{Class, Classes, Result, Type};

pub(super) enum BadMember {
    Field(usize),
    Method(usize),
}

pub(super) struct BadClassFile {
    pub member: BadMember,
    pub path: String,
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
        let mut seen = std::collections::HashSet::new();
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
        while let Type::Array(t) = element {
            element = t;
        }
        let Some(name) = element.declared_name() else {
            return Ok(None);
        };
        Ok((self.find(name)?.is_some() && self.is_bad_class(name)).then(|| name.to_owned()))
    }

    pub fn bad_class_message(&self, name: &str, raw: bool) -> String {
        let class = self.loaded.get(name).unwrap();
        let error = self.bad_classes.get(name).unwrap();
        let (kind, flags, member) = match error.member {
            BadMember::Field(index) => {
                let field = &class.fields[index];
                ("field", field.flags, field.name.clone())
            }
            BadMember::Method(index) => {
                let method = &class.methods[index];
                let name = if method.name == "<init>" {
                    self.display_name(&class.name, raw)
                } else {
                    method.name.clone()
                };
                (
                    "method",
                    method.flags,
                    crate::diagnostics::method_symbol(self, method, &name),
                )
            }
        };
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
        let name = self.display_name(&class.name, raw);
        if raw {
            let file = class.name.rsplit('/').next().unwrap();
            format!(
                "compiler.err.cant.access: {name}, (compiler.misc.bad.class.file.header: {file}.class, (compiler.misc.illegal.flag.combo: {flags}, {kind}, {member}))"
            )
        } else {
            let path = &error.path;
            format!(
                "cannot access {name}\n  bad class file: {path}\n    class file contains illegal flag combination {flags} for {kind} {member}\n    Please remove or make sure it appears in the correct subdirectory of the classpath."
            )
        }
    }
}
