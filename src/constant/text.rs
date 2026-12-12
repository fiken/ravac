use super::Constant;
use std::fmt::LowerExp;
use std::str::FromStr;

fn decimal<T: LowerExp + FromStr + PartialEq>(value: T) -> String {
    let shortest = format!("{value:e}");
    let (mantissa, _) = shortest.split_once('e').unwrap();
    let places = mantissa.split_once('.').map_or(1, |(_, tail)| tail.len());
    let nearest = format!("{value:.places$e}");
    let chosen = if nearest.parse::<T>().ok().as_ref() == Some(&value) {
        &nearest
    } else {
        &shortest
    };
    let (mantissa, exponent) = chosen.split_once('e').unwrap();
    let exponent = exponent.parse::<i32>().unwrap();
    let (sign, mantissa) = mantissa
        .strip_prefix('-')
        .map_or(("", mantissa), |m| ("-", m));
    let digits = mantissa.replace('.', "");
    let digits = digits.trim_end_matches('0');
    if digits.is_empty() {
        return format!("{sign}0.0");
    }
    if !(-3..7).contains(&exponent) {
        let tail = digits.get(1..).filter(|s| !s.is_empty()).unwrap_or("0");
        return format!("{sign}{}.{tail}E{exponent}", &digits[..1]);
    }
    if exponent < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-exponent - 1) as usize));
    }
    let point = exponent as usize + 1;
    if point < digits.len() {
        format!("{sign}{}.{}", &digits[..point], &digits[point..])
    } else {
        format!("{sign}{digits}{}.0", "0".repeat(point - digits.len()))
    }
}

impl Constant {
    pub(crate) fn java_text(&self) -> Option<String> {
        use Constant::*;
        Some(match self {
            Byte(n) => n.to_string(),
            Short(n) => n.to_string(),
            Int(n) => n.to_string(),
            Long(n) => n.to_string(),
            Bool(b) => b.to_string(),
            Char(c) => char::from_u32(u32::from(*c))
                .unwrap_or_else(|| crate::syntax::unicode::surrogate_char(*c))
                .to_string(),
            Text(s) => s.clone(),
            Float(n) if n.is_finite() => decimal(*n),
            Double(n) if n.is_finite() => decimal(*n),
            Float(n) => special(f64::from(*n)).into(),
            Double(n) => special(*n).into(),
        })
    }

    pub(crate) fn concat(&self, other: &Self) -> Option<String> {
        if !matches!(self, Self::Text(_)) && !matches!(other, Self::Text(_)) {
            return None;
        }
        let mut text = self.java_text()?;
        text.push_str(&other.java_text()?);
        Some(text)
    }
}

fn special(n: f64) -> &'static str {
    if n.is_nan() {
        "NaN"
    } else if n.is_sign_negative() {
        "-Infinity"
    } else {
        "Infinity"
    }
}
