use super::Expr;
use crate::diagnostics::NumberError;
use std::borrow::Cow;

pub(super) fn is_literal(text: &str) -> bool {
    matches!(text.as_bytes(), [b'0'..=b'9', ..] | [b'.', b'0'..=b'9', ..])
}

pub(super) fn length(s: &str) -> usize {
    let b = s.as_bytes();
    let hex = matches!(b, [b'0', b'x' | b'X', ..]);
    let binary = matches!(b, [b'0', b'b' | b'B', ..]);
    let digits = |start: usize, radix: u32| {
        start
            + b[start..]
                .iter()
                .take_while(|&&c| c == b'_' || (c as char).is_digit(radix))
                .count()
    };
    if binary {
        let mut first = 2;
        while b.get(first) == Some(&b'_') {
            first += 1;
        }
        let end = if b.get(first).is_some_and(u8::is_ascii_digit) {
            digits(first + 1, 2)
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
        && (!hex || b[2..i].iter().any(u8::is_ascii_hexdigit));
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
    if !hex && !point && !exponent && b[0] == b'0' {
        i = digits(0, 8);
    }
    i + usize::from(!point && !exponent && matches!(b.get(i), Some(b'l' | b'L')))
}

pub(super) fn decimal_integer(text: &str) -> bool {
    matches!(text.as_bytes().first(), Some(b'1'..=b'9'))
        && text
            .trim_end_matches(['l', 'L'])
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'_')
}

pub(super) fn literal(
    text: &str,
    negative: bool,
    mut report: impl FnMut(usize, NumberError),
) -> Expr {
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
