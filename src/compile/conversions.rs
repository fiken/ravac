use super::*;

pub(super) fn wrapper(ty: &Type) -> Option<(&'static str, &'static str)> {
    match ty {
        Type::Boolean => Some(("java/lang/Boolean", "booleanValue")),
        Type::Byte => Some(("java/lang/Byte", "byteValue")),
        Type::Short => Some(("java/lang/Short", "shortValue")),
        Type::Char => Some(("java/lang/Character", "charValue")),
        Type::Int => Some(("java/lang/Integer", "intValue")),
        Type::Float => Some(("java/lang/Float", "floatValue")),
        Type::Double => Some(("java/lang/Double", "doubleValue")),
        Type::Long => Some(("java/lang/Long", "longValue")),
        _ => None,
    }
}

pub(super) fn unboxed(ty: &Type) -> Option<Type> {
    let Type::Object(name) = ty else {
        return None;
    };
    match name.as_str() {
        "java/lang/Boolean" => Some(Type::Boolean),
        "java/lang/Byte" => Some(Type::Byte),
        "java/lang/Short" => Some(Type::Short),
        "java/lang/Character" => Some(Type::Char),
        "java/lang/Integer" => Some(Type::Int),
        "java/lang/Float" => Some(Type::Float),
        "java/lang/Double" => Some(Type::Double),
        "java/lang/Long" => Some(Type::Long),
        _ => None,
    }
}

impl Context<'_, '_> {
    pub(super) fn convertible(&self, from: &Type, to: &Type, loose: bool) -> Result<bool> {
        if assignable(self.classes, from, to)? {
            return Ok(true);
        }
        if loose {
            if to.reference()
                && let Some((class, _)) = wrapper(from)
            {
                return assignable(self.classes, &Type::Object(class.into()), to);
            }
            if !to.reference()
                && let Some(primitive) = unboxed(from)
            {
                return assignable(self.classes, &primitive, to);
            }
        }
        Ok(false)
    }

    pub(super) fn convert(&mut self, from: &Type, to: &Type) -> Result<()> {
        if !self.convertible(from, to, true)? {
            return expect(self.classes, from, to);
        }
        if to.reference()
            && let Some((class, _)) = wrapper(from)
        {
            let sig = format!("({})L{class};", from.descriptor());
            self.code.indexed(
                0xb8,
                self.pool.method(class, "valueOf", &sig),
                1 - from.width(),
            );
        } else if !to.reference()
            && let Some(primitive) = unboxed(from)
        {
            let (class, method) = wrapper(&primitive).unwrap();
            let sig = format!("(){}", primitive.descriptor());
            self.code.indexed(
                0xb6,
                self.pool.method(class, method, &sig),
                primitive.width() - 1,
            );
            self.convert_numeric(&primitive, to);
        } else {
            self.convert_numeric(from, to);
        }
        Ok(())
    }
}
