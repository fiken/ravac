use super::*;

const DEFAULT: u32 = 1 << 16;

const NAMES: &[(u32, &str)] = &[
    (PUBLIC as u32, "public"),
    (PRIVATE as u32, "private"),
    (PROTECTED as u32, "protected"),
    (STATIC as u32, "static"),
    (FINAL as u32, "final"),
    (SYNCHRONIZED as u32, "synchronized"),
    (VOLATILE as u32, "volatile"),
    (TRANSIENT as u32, "transient"),
    (NATIVE as u32, "native"),
    (ABSTRACT as u32, "abstract"),
    (STRICTFP as u32, "strictfp"),
    (DEFAULT, "default"),
];

fn names(flags: u32) -> impl Iterator<Item = &'static str> {
    NAMES
        .iter()
        .filter_map(move |(bit, name)| (flags & bit != 0).then_some(*name))
}

fn access_conflict(flags: u16) -> Option<DeclarationError> {
    let access = flags & (PUBLIC | PRIVATE | PROTECTED);
    if access.count_ones() < 2 {
        return None;
    }
    let mut found = names(access.into());
    Some(DeclarationError::ConflictingModifiers(
        found.next()?,
        found.next()?,
    ))
}

pub(super) fn member_type(flags: &mut u16, kind: &str, default: bool) -> Option<DeclarationError> {
    let mut forbidden = NATIVE | SYNCHRONIZED | TRANSIENT | VOLATILE;
    forbidden |= match kind {
        "enum" => ABSTRACT | FINAL,
        "record" => ABSTRACT,
        _ => 0,
    };
    let invalid = *flags & forbidden;
    *flags &= !invalid;
    let final_conflict = *flags & FINAL != 0 && (kind == "interface" || *flags & ABSTRACT != 0);
    if final_conflict {
        *flags &= !FINAL;
    }
    if invalid != 0 || default {
        let invalid = u32::from(invalid) | if default { DEFAULT } else { 0 };
        return Some(DeclarationError::IllegalModifier(
            names(invalid).collect::<Vec<_>>().join(","),
        ));
    }
    if final_conflict {
        let modifier = if kind == "interface" {
            "interface"
        } else {
            "abstract"
        };
        return Some(DeclarationError::ConflictingModifiers(modifier, "final"));
    }
    access_conflict(*flags)
}

const STANDARD: u16 = PUBLIC
    | PRIVATE
    | PROTECTED
    | STATIC
    | FINAL
    | SYNCHRONIZED
    | VOLATILE
    | TRANSIENT
    | NATIVE
    | ABSTRACT;

/// javac's `Check.checkFlags`: modifiers outside `mask`, else conflicting ones. The caller
/// reports `strictfp`, which also warns.
pub(super) fn checked(flags: &mut u16, mask: u16) -> Option<DeclarationError> {
    let illegal = *flags & STANDARD & !mask;
    if illegal != 0 {
        *flags &= !illegal;
        return Some(DeclarationError::IllegalModifier(
            names(illegal.into()).collect::<Vec<_>>().join(","),
        ));
    }
    if let Some(conflict) = access_conflict(*flags) {
        return Some(conflict);
    }
    (*flags & (FINAL | VOLATILE) == FINAL | VOLATILE)
        .then_some(DeclarationError::ConflictingModifiers("final", "volatile"))
}

pub(super) fn field(flags: &mut u16, interface: bool) -> Option<DeclarationError> {
    let mask = if interface {
        PUBLIC | STATIC | FINAL
    } else {
        PUBLIC | PRIVATE | PROTECTED | STATIC | FINAL | VOLATILE | TRANSIENT
    };
    checked(flags, mask)
}

pub(super) fn constructor(flags: &mut u16, enumeration: bool) -> Option<DeclarationError> {
    checked(
        flags,
        if enumeration {
            PRIVATE
        } else {
            PUBLIC | PRIVATE | PROTECTED
        },
    )
}

pub(super) fn method(
    flags: &mut u16,
    interface: bool,
    default: bool,
    record: bool,
) -> Option<DeclarationError> {
    let mut forbidden = VOLATILE | TRANSIENT;
    if interface {
        forbidden |= PROTECTED | FINAL | SYNCHRONIZED | NATIVE;
        if *flags & (STATIC | PRIVATE) == 0 && !default {
            forbidden |= STRICTFP;
        }
    } else if record {
        forbidden |= NATIVE;
    }
    let invalid = *flags & forbidden;
    if invalid != 0 {
        // javac keeps `native` in the record method's tree, so a missing body is not reported.
        *flags &= !(if record { invalid & !NATIVE } else { invalid });
        return Some(DeclarationError::IllegalModifier(
            names(invalid.into()).collect::<Vec<_>>().join(","),
        ));
    }
    let explicit = u32::from(*flags) | if default { DEFAULT } else { 0 };
    if explicit.count_ones() < 2 {
        return None;
    }
    let conflicts = [
        (ABSTRACT, u32::from(PRIVATE | STATIC) | DEFAULT),
        (STATIC | PRIVATE, DEFAULT),
        (ABSTRACT, u32::from(FINAL | NATIVE | SYNCHRONIZED)),
    ];
    conflicts
        .iter()
        .find_map(|&(left, right)| {
            let a = explicit & u32::from(left);
            let b = explicit & right;
            if a == 0 || b == 0 {
                return None;
            }
            Some(DeclarationError::ConflictingModifiers(
                names(a).next()?,
                names(b).next()?,
            ))
        })
        .or_else(|| access_conflict(*flags))
}
