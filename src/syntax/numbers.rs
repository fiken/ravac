use super::{Expr, Result};

pub(super) fn is_literal(text: &str) -> bool {
    matches!(text.as_bytes(), [b'0'..=b'9', ..] | [b'.', b'0'..=b'9', ..])
}

pub(super) fn length(s: &str) -> usize {
    let b = s.as_bytes();
    if matches!(b.get(..2), Some([b'0', b'x' | b'X' | b'b' | b'B'])) {
        let n = 2 + b[2..]
            .iter()
            .take_while(|ch| ch.is_ascii_hexdigit() || **ch == b'_')
            .count();
        return n + usize::from(matches!(b.get(n), Some(b'l' | b'L')));
    }
    let digits = |n: usize| {
        n + b[n..]
            .iter()
            .take_while(|c| c.is_ascii_digit() || **c == b'_')
            .count()
    };
    let mut i = digits(0);
    if b.get(i) == Some(&b'.') {
        i = digits(i + 1);
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = digits(i);
    }
    if matches!(b.get(i), Some(b'f' | b'F' | b'd' | b'D' | b'l' | b'L')) {
        i += 1;
    }
    i
}

pub(super) fn literal(text: &str) -> Result<Expr> {
    let unsuffixed = text.strip_suffix(['l', 'L']).unwrap_or(text);
    let nondecimal = match unsuffixed.as_bytes() {
        [b'0', b'x' | b'X', ..] => Some((16, &unsuffixed[2..])),
        [b'0', b'b' | b'B', ..] => Some((2, &unsuffixed[2..])),
        [b'0', b'0'..=b'9' | b'_', ..] if !text.contains(['e', 'E', '.', 'f', 'F', 'd', 'D']) => {
            Some((8, unsuffixed))
        }
        _ => None,
    };
    if let Some((radix, digits)) = nondecimal {
        let err = || format!("invalid base-{radix} integer {text}");
        if digits.starts_with('_') || digits.ends_with('_') {
            return Err(err());
        }
        let value = u64::from_str_radix(&digits.replace('_', ""), radix).map_err(|_| err())?;
        return if unsuffixed.len() < text.len() {
            Ok(Expr::Long(value as i64))
        } else {
            Ok(Expr::Int(u32::try_from(value).map_err(|_| err())? as i32))
        };
    }
    let raw = text.trim_end_matches(['f', 'F', 'd', 'D', 'l', 'L']);
    for part in raw.split(['.', 'e', 'E', '+', '-']) {
        if part.starts_with('_') || part.ends_with('_') {
            return Err(format!("invalid digit separator in {text}"));
        }
    }
    let digits = raw.replace('_', "");
    if text.contains(['.', 'e', 'E', 'f', 'F', 'd', 'D']) {
        let nonzero = digits
            .split(['e', 'E'])
            .next()
            .unwrap()
            .bytes()
            .any(|b| matches!(b, b'1'..=b'9'));
        let err = || format!("invalid floating-point literal {text}");
        if text.ends_with(['l', 'L']) {
            return Err(err());
        }
        return if text.ends_with(['f', 'F']) {
            let value: f32 = digits.parse().map_err(|_| err())?;
            if !value.is_finite() || value == 0.0 && nonzero {
                return Err(err());
            }
            Ok(Expr::Float(value))
        } else {
            let value: f64 = digits.parse().map_err(|_| err())?;
            if !value.is_finite() || value == 0.0 && nonzero {
                return Err(err());
            }
            Ok(Expr::Double(value))
        };
    }
    if digits.len() > 1 && digits.starts_with('0') {
        return Err("only decimal integer literals are supported".into());
    }
    if text.ends_with(['l', 'L']) {
        digits
            .parse()
            .map(Expr::Long)
            .map_err(|_| format!("unsupported long literal '{text}'"))
    } else {
        digits
            .parse()
            .map(Expr::Int)
            .map_err(|_| format!("unsupported integer literal '{text}'"))
    }
}
