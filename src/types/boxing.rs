use super::*;

pub(crate) fn wrapper(ty: &Type) -> Option<(&'static str, &'static str)> {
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

pub(crate) fn unboxed(ty: &Type) -> Option<Type> {
    match ty {
        Type::Variable(_, upper) => unboxed(upper),
        Type::Capture(c) => unboxed(&c.upper),
        Type::Intersection(bounds) => bounds.iter().find_map(unboxed),
        // javac's `unboxedType` finds the error type below every box, `Byte` first.
        Type::Error(_) | Type::None => Some(Type::Byte),
        _ => wrapper_primitive(ty),
    }
}

pub(crate) fn wrapper_primitive(ty: &Type) -> Option<Type> {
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

pub(crate) fn unchecked_conversion(classes: &Classes<'_>, from: &Type, to: &Type) -> Result<bool> {
    match (from, to) {
        (Type::Capture(c), _) => unchecked_conversion(classes, &c.unfolded().upper, to),
        (Type::Variable(..) | Type::Inference(_), _) => {
            let bound = from.variable_bound().expect("variable");
            unchecked_conversion(classes, &upper_bound(bound, from), to)
        }
        (Type::Array(a, _), Type::Array(b, _)) => unchecked_conversion(classes, a, b),
        (_, Type::Member(_, inner)) if !to.reifiable() && to.raw_in_variable().is_none() => {
            let name = inner.class_name().ok_or("expected member class")?;
            Ok(as_super(classes, from, &name)?.is_some_and(|t| {
                matches!(t, Type::Object(_)) || t.raw_in_variable().is_some() && !lub_subtype(classes, &t, to)
            }))
        }
        (_, Type::Parameterized(name, args)) if args.iter().any(|t| *t != Type::Wildcard) => Ok(
            matches!(as_super(classes, from, name)?, Some(Type::Object(_))),
        ),
        _ => Ok(false),
    }
}

/// An unchecked conversion javac warns about: `to` is not reifiable (`isUnbounded`).
pub(crate) fn unchecked_warning(classes: &Classes<'_>, from: &Type, to: &Type) -> Result<bool> {
    let mut target = to;
    while let Type::Array(element, _) = target {
        target = element;
    }
    if let Type::Parameterized(_, args) = target
        && args.iter().all(Type::unbounded_wildcard)
    {
        return Ok(false);
    }
    unchecked_conversion(classes, from, to)
}

pub(crate) fn unchecked_bound(classes: &Classes<'_>, from: &Type, to: &Type) -> Option<bool> {
    unchecked_conversion(classes, from, to)
        .ok()?
        .then(|| unchecked_warning(classes, from, to).unwrap_or(true))
}
