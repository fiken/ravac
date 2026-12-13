use super::*;

pub(crate) fn assignable(classes: &Classes<'_>, actual: &Type, wanted: &Type) -> Result<bool> {
    subtype_check(classes, actual, wanted, None, true, true)
}

/// Subtyping as javac's cast check uses it: supertypes by substitution, without capture.
pub(crate) fn cast_assignable(classes: &Classes<'_>, actual: &Type, wanted: &Type) -> Result<bool> {
    subtype_check(classes, actual, wanted, None, true, false)
}

pub(crate) struct BoundCheck<'a> {
    pub(crate) variable: &'a Type,
    pub(crate) target: &'a Type,
    pub(crate) parent: Option<&'a BoundCheck<'a>>,
}

pub(crate) fn equal_with_missing(classes: &Classes<'_>, a: &Type, b: &Type) -> bool {
    if same_type_reference(a, b) || classes.missing_type(a) || classes.missing_type(b) {
        return true;
    }
    match (a, b) {
        (Type::Array(x, _), Type::Array(y, _))
        | (Type::Extends(x), Type::Extends(y))
        | (Type::Super(x), Type::Super(y)) => equal_with_missing(classes, x, y),
        (Type::Parameterized(x, xs), Type::Parameterized(y, ys)) => {
            x == y
                && xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(u, v)| equal_with_missing(classes, u, v))
        }
        (Type::Member(x, u), Type::Member(y, v)) => {
            equal_with_missing(classes, x, y) && equal_with_missing(classes, u, v)
        }
        _ => false,
    }
}

/// A class type parameter whose bound is missing has javac's error type as its bound.
pub(crate) fn erroneous_class_formal(
    classes: &Classes<'_>,
    name: &str,
    bound: &crate::syntax::VariableBound,
) -> bool {
    let Some(class) = bound
        .lexical_owner()
        .and_then(|owner| classes.find(owner).ok().flatten())
    else {
        return false;
    };
    let erroneous = class.erroneous_formals(None);
    !erroneous.is_empty()
        && class
            .signature
            .as_deref()
            .and_then(crate::signature::formals)
            .and_then(|(formals, _)| formals.iter().position(|(n, _)| *n == name))
            .is_some_and(|i| erroneous.contains(&(i as u8)))
}

pub(crate) fn subtype_check(
    classes: &Classes<'_>,
    actual: &Type,
    wanted: &Type,
    active: Option<&BoundCheck<'_>>,
    allow_raw: bool,
    capture: bool,
) -> Result<bool> {
    let subtype =
        |from: &Type, to: &Type| subtype_check(classes, from, to, active, allow_raw, capture);
    if same_type_reference(actual, wanted)
        || classes.missing_type(actual)
        || classes.missing_type(wanted)
    {
        return Ok(true);
    }
    match (actual, wanted) {
        (Type::Variable(name, bound), _)
            if wanted.reference()
                && (bound.incomplete() || erroneous_class_formal(classes, name, bound)) =>
        {
            Ok(true)
        }
        (Type::Null, target) => Ok(target.reference()),
        // javac's error type is related to every reference type.
        (Type::Error(_) | Type::None, other) | (other, Type::Error(_) | Type::None) => {
            Ok(other.reference())
        }
        (Type::Capture(c), target) if target.reference() && c.upper.is_error() => Ok(true),
        (Type::Capture(from), Type::Capture(_)) if subtype(&from.unfolded().upper, wanted)? => {
            Ok(true)
        }
        (_, Type::Capture(c)) => {
            if let Type::Intersection(bounds) = actual {
                for bound in bounds {
                    if subtype(bound, wanted)? {
                        return Ok(true);
                    }
                }
            }
            if let Type::Super(lower) = &c.wildcard
                && subtype(actual, lower)?
            {
                return Ok(true);
            }
            match actual.variable_bound() {
                Some(bound) => subtype(&upper_bound(&bound.resolved(), actual), wanted),
                None => Ok(false),
            }
        }
        (Type::Capture(c), target) if c.linked() => {
            let mut checks = std::iter::successors(active, |check| check.parent);
            if checks.any(|check| check.variable == actual && check.target == target) {
                return Ok(false);
            }
            let check = BoundCheck {
                variable: actual,
                target,
                parent: active,
            };
            let upper = &c.unfolded().upper;
            subtype_check(classes, upper, target, Some(&check), allow_raw, capture)
        }
        (Type::Capture(c), target) => subtype(&c.upper, target),
        (source, Type::Intersection(bounds)) => {
            for bound in bounds {
                if !subtype(source, bound)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Type::Intersection(bounds), target) => {
            for bound in bounds {
                if subtype(bound, target)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        (a, b) if a.numeric() && b.numeric() && a.numeric_kind() < b.numeric_kind() => Ok(true),
        (Type::Byte, Type::Short) | (Type::Byte | Type::Char | Type::Short, Type::Int) => Ok(true),
        (source, Type::Super(lower)) => subtype(source, lower),
        (Type::Extends(upper), target) => subtype(upper, target),
        (Type::Variable(..) | Type::Inference(_), wanted) => {
            let bound = actual.variable_bound().expect("variable");
            let mut entry = active;
            while let Some(check) = entry {
                if check.variable == actual && check.target == wanted {
                    return Ok(false);
                }
                entry = check.parent;
            }
            let check = BoundCheck {
                variable: actual,
                target: wanted,
                parent: active,
            };
            subtype_check(
                classes,
                &upper_bound(&bound.resolved(), actual),
                wanted,
                Some(&check),
                allow_raw,
                capture,
            )
        }
        (_, Type::Member(outer, inner)) => {
            let name = inner.class_name().ok_or("expected member class")?;
            Ok(match as_super(classes, actual, &name)? {
                Some(Type::Member(owner, member)) => {
                    subtype(&owner, outer)? && subtype(&member, inner)?
                }
                Some(Type::Object(_)) => allow_raw && wanted.reifiable(),
                _ => false,
            })
        }
        (
            Type::Member(..) | Type::Parameterized(..) | Type::Object(_),
            Type::Parameterized(target, args),
        ) => Ok(match captured_as_super(classes, actual, target, capture)? {
            Some(Type::Parameterized(_, got)) => {
                if got.len() != args.len() {
                    return Ok(false);
                }
                // Type argument containment requires subtyping without unchecked conversion.
                let subtype = |from: &Type, to: &Type| {
                    subtype_check(classes, from, to, active, false, capture)
                };
                for (i, (arg, bound)) in got.iter().zip(args).enumerate() {
                    let compatible = match bound {
                        Type::Wildcard => true,
                        Type::Extends(t) => match arg {
                            Type::Extends(a) => subtype(a, t)?,
                            Type::Wildcard | Type::Super(_) => {
                                matches!(t.as_ref(), Type::Object(n) if n == "java/lang/Object")
                                    || match wildcard_upper(classes, target, &got, i) {
                                        Some(upper) => subtype(&upper, t)?,
                                        None => false,
                                    }
                            }
                            _ => subtype(arg, t)?,
                        },
                        Type::Super(t) => match arg {
                            Type::Super(a) => subtype(t, a)?,
                            _ => subtype(t, arg)?,
                        },
                        Type::Parameterized(name, _) if matches!(arg, Type::Parameterized(n, _) if n == name) => {
                            same_instantiation(classes, arg, bound)?
                                || subtype(arg, bound)? && subtype(bound, arg)?
                        }
                        t => {
                            same_type_reference(arg, t)
                                || classes.recover_missing && equal_with_missing(classes, arg, t)
                        }
                    };
                    if !compatible {
                        return Ok(false);
                    }
                }
                true
            }
            // javac compares the enclosing types separately; a raw one holds any outer type.
            Some(Type::Member(_, member)) => subtype(&member, wanted)?,
            Some(Type::Object(_)) => allow_raw && args.iter().all(|t| *t == Type::Wildcard),
            _ => false,
        }),
        (Type::Object(source) | Type::Parameterized(source, _), Type::Object(target)) => {
            classes.is_subtype(source, target)
        }
        (Type::Member(_, inner), Type::Object(_)) => subtype(inner, wanted),
        (Type::Array(a, _), Type::Array(b, _)) if a.reference() && b.reference() => subtype(a, b),
        (Type::Array(..), Type::Object(target)) => Ok(matches!(
            target.as_str(),
            "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
        )),
        _ => Ok(false),
    }
}

/// JLS 4.10.2: the supertypes of a wildcard-parameterized type are those of its capture.
pub(crate) fn captured_as_super(
    classes: &Classes<'_>,
    actual: &Type,
    target: &str,
    capture: bool,
) -> Result<Option<Type>> {
    match actual {
        Type::Parameterized(name, args) if capture && name != target && has_wildcard(args) => {
            let site = CaptureSite::of(actual);
            let captured = capture_at(classes, actual.clone(), site);
            as_super(classes, &captured, target)
        }
        _ => as_super(classes, actual, target),
    }
}

pub(crate) fn reference_cast(classes: &Classes<'_>, source: &Type, target: &Type) -> Result<bool> {
    reference_cast_in(classes, source, target, None)
}

pub(crate) fn reference_cast_in(
    classes: &Classes<'_>,
    source: &Type,
    target: &Type,
    active: Option<&BoundCheck>,
) -> Result<bool> {
    if !source.reference() {
        return Ok(false);
    }
    if let Type::Intersection(bounds) = target {
        for bound in bounds {
            if !reference_cast_in(classes, source, bound, active)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if cast_assignable(classes, source, target)? || cast_assignable(classes, target, source)? {
        return Ok(true);
    }
    if let Some(upper) = source.variable_bound() {
        return reference_cast_in(classes, &upper_bound(upper, source), target, active);
    }
    if let Type::Capture(capture) = source {
        return reference_cast_in(classes, &capture.upper, target, active);
    }
    if let Some(upper) = target.variable_bound() {
        return reference_cast_in(classes, source, &upper_bound(upper, target), active);
    }
    if let Type::Intersection(bounds) = source {
        for bound in bounds {
            if !reference_cast_in(classes, bound, target, active)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let (Type::Array(a, _), Type::Array(b, _)) = (source, target) {
        return reference_cast_in(classes, a, b, active);
    }
    if matches!(
        source,
        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
    ) && matches!(
        target,
        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
    ) {
        let left = source.class_name().unwrap();
        let right = target.class_name().unwrap();
        if left == right {
            return same_class_cast_arguments(classes, source, target, active);
        }
        if !may_share_subtype(classes, classes.get(&left)?, classes.get(&right)?)? {
            return Ok(false);
        }
        return compatible_cast_arguments(classes, source, target, active);
    }
    Ok(false)
}

/// Primitive widening (JLS 5.1.2) between distinct numeric types.
pub(crate) fn widens(from: &Type, to: &Type) -> bool {
    if !from.numeric() || !to.numeric() {
        return false;
    }
    match (from, to) {
        (Type::Byte, Type::Short) => true,
        (Type::Byte | Type::Short | Type::Char, Type::Byte | Type::Short | Type::Char) => false,
        _ => {
            from.numeric_kind() < to.numeric_kind()
                || from.numeric_kind() == 0 && *to == Type::Int && *from != Type::Int
        }
    }
}

/// Subtyping without unchecked conversion: a raw type is no subtype of a reifiable
/// parameterization.
pub(crate) fn signature_subtype(
    classes: &Classes<'_>,
    actual: &Type,
    required: &Type,
) -> Result<bool> {
    if actual == required {
        return Ok(true);
    }
    // Subtyping relates primitive types only to primitive types (JLS 4.10).
    if actual.reference() != required.reference() && *actual != Type::Null {
        return Ok(false);
    }
    if let (Type::Array(from, _), Type::Array(to, _)) = (actual, required) {
        return Ok(from.reference() && to.reference() && signature_subtype(classes, from, to)?);
    }
    if matches!(required, Type::Parameterized(..) | Type::Member(..))
        && required.reifiable()
        && let Some(name) = required.class_name()
        && matches!(as_super(classes, actual, &name)?, Some(Type::Object(_)))
    {
        return Ok(false);
    }
    assignable(classes, actual, required)
}

/// javac's `returnTypeSubstitutable`: the same type, or reference types related by
/// `isSubtypeUnchecked` after capture.
pub(crate) fn return_substitutable(
    classes: &Classes<'_>,
    actual: &Type,
    required: &Type,
) -> Result<bool> {
    if same_type(actual, required) {
        return Ok(true);
    }
    if !actual.reference() || !required.reference() {
        return Ok(false);
    }
    let captured = capture_at(classes, actual.clone(), CaptureSite::of(actual));
    Ok(assignable(classes, &captured, required)?
        || unchecked_conversion(classes, &captured, required)?)
}
