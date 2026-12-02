use super::{Expr, Result};

pub(super) fn length(s: &str) -> usize {
    let b = s.as_bytes();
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
