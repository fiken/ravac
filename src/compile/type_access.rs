use super::*;

#[derive(Clone, Copy)]
pub(super) enum TypeAccess {
    AnonymousDiamond,
    QualifiedNew,
}

impl Context<'_, '_> {
    pub(super) fn type_access_error(&self, ty: &Type, usage: TypeAccess) -> Result<Option<String>> {
        let (name, args) = match ty {
            Type::Array(inner) | Type::Extends(inner) | Type::Super(inner) => {
                return self.type_access_error(inner, usage);
            }
            Type::Member(outer, inner) => {
                if matches!(usage, TypeAccess::QualifiedNew)
                    && let Some(error) = self.qualifier_argument_error(outer)?
                {
                    return Ok(Some(error));
                }
                return self.type_access_error(inner, usage);
            }
            Type::Intersection(parts) if matches!(usage, TypeAccess::QualifiedNew) => {
                return self.argument_access_error(parts, usage);
            }
            Type::Parameterized(name, args) => (name, args.as_slice()),
            Type::Object(name) => (name, &[][..]),
            _ => return Ok(None),
        };
        match usage {
            TypeAccess::AnonymousDiamond => {
                if let Some(error) = self.argument_access_error(args, usage)? {
                    return Ok(Some(error));
                }
                self.class_access_error(name, usage)
            }
            TypeAccess::QualifiedNew => {
                if let Some(error) = self.class_access_error(name, usage)? {
                    return Ok(Some(error));
                }
                self.argument_access_error(args, usage)
            }
        }
    }

    fn argument_access_error(&self, args: &[Type], usage: TypeAccess) -> Result<Option<String>> {
        for arg in args {
            if let Some(error) = self.type_access_error(arg, usage)? {
                return Ok(Some(error));
            }
        }
        Ok(None)
    }

    fn class_access_error(&self, name: &str, usage: TypeAccess) -> Result<Option<String>> {
        let Some(class) = self.classes.find(name)? else {
            return Ok(None);
        };
        let raw = self.diagnostics.is_some();
        if !self.type_accessible(class)? {
            return crate::syntax::imports::access_message(self.classes, name, raw).map(Some);
        }
        let mut enclosing = class;
        while let Some(parent) = match usage {
            TypeAccess::AnonymousDiamond => enclosing.outer_instance(),
            TypeAccess::QualifiedNew => enclosing.enclosing.as_deref(),
        } {
            enclosing = self.classes.get(parent)?;
            if !self.type_accessible(enclosing)? {
                let member = self.classes.qualified_name(name);
                let owner = self
                    .classes
                    .qualified_name(class.enclosing.as_deref().unwrap());
                return Ok(Some(if raw {
                    format!("compiler.err.not.def.access.class.intf.cant.access: {member}, {owner}")
                } else {
                    format!("{member} is defined in an inaccessible class or interface")
                }));
            }
        }
        Ok(None)
    }

    pub(super) fn qualifier_argument_error(&self, ty: &Type) -> Result<Option<String>> {
        match ty {
            Type::Member(outer, inner) => {
                if let Some(error) = self.qualifier_argument_error(outer)? {
                    return Ok(Some(error));
                }
                self.qualifier_argument_error(inner)
            }
            Type::Parameterized(_, args) => {
                self.argument_access_error(args, TypeAccess::QualifiedNew)
            }
            _ => Ok(None),
        }
    }
}
