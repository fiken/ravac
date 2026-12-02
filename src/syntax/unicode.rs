use super::Result;

pub(crate) fn translate(source: String) -> Result<String> {
    if !source.contains("\\u") {
        return Ok(source);
    }
    let mut result = Vec::with_capacity(source.len());
    let mut input = source.chars().peekable();
    let mut slashes = 0;
    let mut escaped = false;
    while let Some(ch) = input.next() {
        if ch == '\\' && (escaped || slashes % 2 == 0) && input.peek() == Some(&'u') {
            while input.peek() == Some(&'u') {
                input.next();
            }
            let mut unit = 0u16;
            for _ in 0..4 {
                let digit = input
                    .next()
                    .and_then(|c| c.to_digit(16))
                    .ok_or("invalid Unicode escape")?;
                unit = unit * 16 + digit as u16;
            }
            result.push(unit);
            escaped = true;
            slashes = if unit == 92 { slashes + 1 } else { 0 };
        } else {
            result.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
            escaped = false;
            slashes = if ch == '\\' { slashes + 1 } else { 0 };
        }
    }
    String::from_utf16(&result).map_err(|_| "isolated UTF-16 surrogate is unsupported".into())
}
