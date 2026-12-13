use super::Expr;
use crate::diagnostics::NumberError;
use std::borrow::Cow;

// Non-ASCII code points for which JDK 21 Character.digit(cp, 10) == 0.
const ZEROS: &[u32] = &[
    0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66, 0xde6,
    0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90, 0x1b50,
    0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0, 0x11650,
    0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50, 0x16a60, 0x16ac0,
    0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e950,
    0x1fbf0,
];

fn nonascii_digit(ch: char) -> Option<u32> {
    match ch {
        'Ａ'..='Ｆ' => Some(10 + ch as u32 - 'Ａ' as u32),
        'ａ'..='ｆ' => Some(10 + ch as u32 - 'ａ' as u32),
        _ => {
            let cp = ch as u32;
            let index = ZEROS.partition_point(|&zero| zero <= cp).checked_sub(1)?;
            let value = cp - ZEROS[index];
            (value < 10).then_some(value)
        }
    }
}

fn digit_width(text: &str, radix: u32) -> Option<usize> {
    let &first = text.as_bytes().first()?;
    if first.is_ascii() {
        return (first as char).is_digit(radix).then_some(1);
    }
    let ch = text.chars().next()?;
    (nonascii_digit(ch)? < radix).then_some(ch.len_utf8())
}

pub(super) fn is_literal(text: &str) -> bool {
    digit_width(text.strip_prefix('.').unwrap_or(text), 10).is_some()
}

pub(super) fn length(s: &str, compiler_release: u8) -> usize {
    let b = s.as_bytes();
    let hex = matches!(b, [b'0', b'x' | b'X', ..]);
    let binary = matches!(b, [b'0', b'b' | b'B', ..]);
    let digits = |start: usize, radix: u32| {
        let mut i = start;
        while i < b.len() {
            if b[i] == b'_' {
                i += 1;
            } else if let Some(width) = digit_width(&s[i..], radix) {
                i += width;
            } else {
                break;
            }
        }
        i
    };
    if binary {
        let mut first = 2;
        while b.get(first) == Some(&b'_') {
            first += 1;
        }
        let end = if let Some(width) = digit_width(&s[first..], 10) {
            digits(first + width, if compiler_release >= 23 { 10 } else { 2 })
        } else {
            first
        };
        return end + usize::from(matches!(b.get(end), Some(b'l' | b'L')));
    }
    let radix = if hex { 16 } else { 10 };
    let mut i = digits(if hex { 2 } else { 0 }, radix);
    let point = b.get(i) == Some(&b'.');
    if point {
        i = digits(i + 1, radix);
    }
    let marker = if hex { b'p' } else { b'e' };
    let exponent = b.get(i).is_some_and(|c| c.to_ascii_lowercase() == marker)
        && (!hex || b[2..i].iter().any(|&c| !matches!(c, b'_' | b'.')));
    if exponent {
        i += 1;
        while b.get(i) == Some(&b'_') {
            i += 1;
        }
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = digits(i, 10);
    }
    let float_suffix =
        (!hex || point || exponent) && matches!(b.get(i), Some(b'f' | b'F' | b'd' | b'D'));
    if float_suffix {
        return i + 1;
    }
    if !hex && !point && !exponent && b[0] == b'0' && compiler_release < 23 {
        i = digits(0, 8);
    }
    i + usize::from(!point && !exponent && matches!(b.get(i), Some(b'l' | b'L')))
}

/// A hexadecimal fraction without digits, which javac's scanner leaves as an error token.
pub(super) fn empty_hex_fraction(token: &str) -> bool {
    let b = token.as_bytes();
    matches!(b, [b'0', b'x' | b'X', ..])
        && b.contains(&b'.')
        && b[2..].iter().all(|c| matches!(c, b'_' | b'.'))
}

pub(super) fn decimal_integer(text: &str) -> bool {
    let digits = text.trim_end_matches(['l', 'L']);
    !digits.starts_with('0')
        && digit_width(digits, 10).is_some()
        && digits.chars().all(|ch| {
            ch == '_'
                || ch.is_ascii_digit()
                || !ch.is_ascii() && nonascii_digit(ch).is_some_and(|n| n < 10)
        })
}

pub(super) fn literal(
    text: &str,
    negative: bool,
    compiler_release: u8,
    mut report: impl FnMut(usize, NumberError),
) -> Expr {
    let raw = text;
    let normalized;
    let text = if raw.is_ascii() {
        raw
    } else {
        normalized = raw
            .chars()
            .map(|ch| {
                if ch.is_ascii() {
                    ch
                } else {
                    char::from_digit(nonascii_digit(ch).unwrap(), 16).unwrap()
                }
            })
            .collect::<String>();
        &normalized
    };
    let mut report = |offset: usize, error| {
        let byte = if text.len() == raw.len() || offset == 0 {
            offset
        } else {
            raw.char_indices().nth(offset).map_or(raw.len(), |(i, _)| i)
        };
        report(byte, error)
    };
    let hex = matches!(text.as_bytes(), [b'0', b'x' | b'X', ..]);
    let binary = matches!(text.as_bytes(), [b'0', b'b' | b'B', ..]);
    let prefix = if hex || binary { 2 } else { 0 };
    let float = if hex {
        text.contains(['.', 'p', 'P'])
    } else {
        !binary && text.contains(['.', 'e', 'E', 'f', 'F', 'd', 'D'])
    };
    let body = &text[prefix..];
    let digits = if float {
        body.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(body)
    } else {
        body.strip_suffix(['l', 'L']).unwrap_or(body)
    };
    let digits = if digits.contains('_') {
        let mut start = 0;
        for part in digits.split(|c| {
            matches!(c, '.' | '+' | '-')
                || if hex {
                    matches!(c, 'p' | 'P')
                } else {
                    matches!(c, 'e' | 'E')
                }
        }) {
            if part.starts_with('_') {
                report(prefix + start, NumberError::Underscore);
            }
            if part.ends_with('_') && part.bytes().any(|b| b != b'_') {
                report(prefix + start + part.len() - 1, NumberError::Underscore);
            }
            start += part.len() + 1;
        }
        Cow::Owned(digits.replace('_', ""))
    } else {
        Cow::Borrowed(digits)
    };

    if binary
        && compiler_release >= 23
        && let Some(offset) = digits.find(|c: char| matches!(c, '2'..='9'))
    {
        report(offset, NumberError::BinaryDigit);
        return Expr::Int(0);
    }
    if prefix == 0
        && !float
        && compiler_release >= 23
        && digits.starts_with('0')
        && let Some(offset) = digits.find(['8', '9'])
    {
        report(offset, NumberError::OctalDigit);
        return Expr::Int(0);
    }
    let value = if float {
        floating(&digits, hex, text.ends_with(['f', 'F']))
    } else {
        integer(&digits, hex, binary, negative, text.ends_with(['l', 'L']))
    };
    value.unwrap_or_else(|err| {
        report(0, err);
        Expr::Int(0)
    })
}

fn integer(
    digits: &str,
    hex: bool,
    binary: bool,
    negative: bool,
    long: bool,
) -> Result<Expr, NumberError> {
    if digits.is_empty() {
        return Err(if binary {
            NumberError::InvalidBinary
        } else {
            NumberError::InvalidHex
        });
    }
    if binary && !matches!(digits.as_bytes()[0], b'0' | b'1') {
        return Err(NumberError::InvalidBinary);
    }
    let radix = if hex {
        16
    } else if binary {
        2
    } else if digits.starts_with('0') {
        8
    } else {
        10
    };
    let too_large = || {
        NumberError::IntegerRange(if negative {
            format!("-{digits}")
        } else {
            digits.to_owned()
        })
    };
    let value = u64::from_str_radix(digits, radix).map_err(|_| too_large())?;
    if radix == 10 {
        let max = if long {
            i64::MAX as u64
        } else {
            i32::MAX as u64
        };
        if value > max + u64::from(negative) {
            return Err(too_large());
        }
    } else if !long && value > u32::MAX.into() {
        return Err(too_large());
    }
    let bits = if negative {
        value.wrapping_neg()
    } else {
        value
    };
    Ok(if long {
        Expr::Long(bits as i64)
    } else {
        Expr::Int(bits as i32)
    })
}

fn floating(digits: &str, hex: bool, single: bool) -> Result<Expr, NumberError> {
    if hex {
        let (fraction, bias) = if single { (23, 127) } else { (52, 1023) };
        let bits = hex_bits(digits, fraction, bias)?;
        return Ok(if single {
            Expr::Float(f32::from_bits(bits as u32))
        } else {
            Expr::Double(f64::from_bits(bits))
        });
    }
    let value = if single {
        f64::from(
            digits
                .parse::<f32>()
                .map_err(|_| NumberError::MalformedFloat)?,
        )
    } else {
        digits
            .parse::<f64>()
            .map_err(|_| NumberError::MalformedFloat)?
    };
    if value.is_infinite() {
        return Err(NumberError::FloatOverflow);
    }
    if value == 0.0
        && digits
            .split(['e', 'E'])
            .next()
            .unwrap()
            .bytes()
            .any(|b| matches!(b, b'1'..=b'9'))
    {
        return Err(NumberError::FloatUnderflow);
    }
    Ok(if single {
        Expr::Float(value as f32)
    } else {
        Expr::Double(value)
    })
}

fn hex_bits(digits: &str, fraction: u32, bias: i64) -> Result<u64, NumberError> {
    if digits == "." {
        return Err(NumberError::InvalidHex);
    }
    let (mantissa, power) = digits
        .split_once(['p', 'P'])
        .ok_or(NumberError::MalformedFloat)?;
    let unsigned = power.strip_prefix(['+', '-']).unwrap_or(power);
    if unsigned.is_empty() || !unsigned.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NumberError::MalformedFloat);
    }
    let mut exponent = unsigned.bytes().fold(0i64, |n, b| {
        n.saturating_mul(10).saturating_add((b - b'0').into())
    });
    if power.starts_with('-') {
        exponent = -exponent;
    }
    if mantissa.is_empty() || mantissa == "." {
        return Err(NumberError::InvalidHex);
    }
    let mut top = 0u64;
    let mut kept = 0;
    let mut discarded = 0i64;
    let mut sticky = false;
    for c in mantissa.chars().filter(|&c| c != '.') {
        let nibble = c.to_digit(16).ok_or(NumberError::InvalidHex)?;
        if kept == 0 && nibble == 0 {
            continue;
        }
        if kept < 16 {
            top = (top << 4) | u64::from(nibble);
            kept += 1;
        } else {
            discarded += 1;
            sticky |= nibble != 0;
        }
    }
    if top == 0 {
        return Ok(0);
    }
    let decimals = mantissa.split_once('.').map_or(0, |(_, s)| s.len() as i64);
    let leading = top.leading_zeros();
    let exponent = exponent.saturating_add((discarded - decimals) * 4 + i64::from(63 - leading));
    let min = 1 - bias;
    if exponent > bias {
        return Err(NumberError::FloatOverflow);
    }
    if exponent < min - i64::from(fraction) - 1 {
        return Err(NumberError::FloatUnderflow);
    }
    // Keep a guard bit and all remaining nonzero bits for ties-to-even, including subnormals.
    let normalized = top << leading;
    let precision = (i64::from(fraction) + 1 + (exponent - min).min(0)) as u32;
    let guard = 1u64 << (63 - precision);
    let significand = normalized.checked_shr(64 - precision).unwrap_or(0);
    let round_up = normalized & guard != 0
        && (normalized & (guard - 1) != 0 || sticky || significand & 1 != 0);
    let bits = (((exponent.max(min) - min) as u64) << fraction) + significand + u64::from(round_up);
    if bits == 0 {
        return Err(NumberError::FloatUnderflow);
    }
    if bits == ((bias as u64 * 2 + 1) << fraction) {
        return Err(NumberError::FloatOverflow);
    }
    Ok(bits)
}
