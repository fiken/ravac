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
        *flags &= !invalid;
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
        (PUBLIC, u32::from(PRIVATE | PROTECTED)),
        (PRIVATE, u32::from(PROTECTED)),
    ];
    conflicts.iter().find_map(|&(left, right)| {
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
}
