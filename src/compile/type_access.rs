use super::*;

#[derive(Clone, Copy)]
pub(super) enum TypeAccess {
    Inferred,
    QualifiedNew,
}

impl Context<'_, '_> {
    pub(super) fn type_access_error(
        &self,
        ty: &Type,
        usage: TypeAccess,
    ) -> Result<Option<BodyError>> {
        let (name, args) = match ty {
            Type::Array(inner, _) | Type::Extends(inner) | Type::Super(inner) => {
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
            TypeAccess::Inferred => {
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

    pub(super) fn argument_access_error(
        &self,
        args: &[Type],
        usage: TypeAccess,
    ) -> Result<Option<BodyError>> {
        for arg in args {
            if let Some(error) = self.type_access_error(arg, usage)? {
                return Ok(Some(error));
            }
        }
        Ok(None)
    }

    fn class_access_error(&self, name: &str, usage: TypeAccess) -> Result<Option<BodyError>> {
        let Some(class) = self.classes.find(name)? else {
            return Ok(None);
        };
        if !self.type_accessible(class)? {
            return Ok(Some(BodyError::inaccessible_type(self.classes, class)));
        }
        let mut enclosing = class;
        while let Some(parent) = match usage {
            TypeAccess::Inferred => enclosing.outer_instance(),
            TypeAccess::QualifiedNew => enclosing.enclosing.as_deref(),
        } {
            enclosing = self.classes.get(parent)?;
            if !self.type_accessible(enclosing)? {
                let member = self.classes.qualified_name(name);
                let owner = self
                    .classes
                    .qualified_name(class.enclosing.as_deref().unwrap());
                return Ok(Some(BodyError::InaccessibleEnclosingType(member, owner)));
            }
        }
        Ok(None)
    }

    pub(super) fn qualifier_argument_error(&self, ty: &Type) -> Result<Option<BodyError>> {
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
