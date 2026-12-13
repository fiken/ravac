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
        (_, Type::Member(_, inner)) if !to.reifiable() => {
            let name = inner.class_name().ok_or("expected member class")?;
            Ok(matches!(
                as_super(classes, from, &name)?,
                Some(Type::Object(_))
            ))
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

/// javac's `Types.sideCast` between unrelated non-final types, one an interface: the cast is
/// unchecked unless the common superinterfaces carry `to`'s type arguments over from `from`.
pub(crate) fn side_cast_warning(
    classes: &Classes<'_>,
    from: &Type,
    to: &Type,
) -> Result<Option<bool>> {
    let (Some(from_name), Some(to_name)) = (from.class_name(), to.class_name()) else {
        return Ok(None);
    };
    if !matches!(
        from,
        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
    ) {
        return Ok(None);
    }
    let (Some(from_class), Some(to_class)) = (classes.find(&from_name)?, classes.find(&to_name)?)
    else {
        return Ok(None);
    };
    if (from_class.flags | to_class.flags) & FINAL != 0
        || (from_class.flags | to_class.flags) & INTERFACE == 0
        || classes.is_subtype(&from_name, &to_name)?
        || classes.is_subtype(&to_name, &from_name)?
    {
        return Ok(None);
    }
    let reverse = to_class.flags & INTERFACE == 0;
    let (from, to, from_name) = if reverse {
        (to, from, to_name)
    } else {
        (from, to, from_name)
    };
    fn super_closure(classes: &Classes<'_>, t: &Type, s: &str, out: &mut Vec<Type>) -> Result<()> {
        let Some(class) = t.class_name().map(|n| classes.get(&n)).transpose()? else {
            return Ok(());
        };
        for parent in direct_parents(classes, class, t)? {
            let Some(name) = parent.class_name() else {
                continue;
            };
            if classes.get(&name)?.flags & INTERFACE == 0 {
                continue;
            }
            if classes.is_subtype(s, &name)? {
                if !out.contains(&parent) {
                    out.push(parent);
                }
            } else {
                super_closure(classes, &parent, s, out)?;
            }
        }
        Ok(())
    }
    let mut common = vec![];
    super_closure(classes, to, &from_name, &mut common)?;
    let mut warn = common.is_empty();
    for t2 in &common {
        let Some(name) = t2.class_name() else {
            continue;
        };
        let Some(t1) = as_super(classes, from, &name)? else {
            return Ok(None);
        };
        let (a, b) = if reverse { (t2, &t1) } else { (&t1, t2) };
        warn |= match b {
            Type::Parameterized(_, args) => {
                !args.iter().all(|arg| *arg == Type::Wildcard) && !assignable(classes, a, b)?
            }
            _ => false,
        };
    }
    Ok(Some(warn))
}
