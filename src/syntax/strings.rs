use super::Result;
use crate::diagnostics::LexicalError;

const DELIMITER: &str = "\"\"\"";

pub(super) fn length(
    tail: &str,
    template: bool,
    continuation: Option<bool>,
    recover_char: bool,
    previous_error: bool,
    mut report: impl FnMut(usize, LexicalError),
) -> usize {
    let bytes = tail.as_bytes();
    let character = bytes[0] == b'\'';
    let block = continuation.unwrap_or_else(|| tail.starts_with(DELIMITER));
    let opening_block = block && continuation.is_none();
    let mut at = if opening_block { 3 } else { 1 };
    if character {
        if bytes.get(at) == Some(&b'\'') {
            report(0, LexicalError::EmptyChar);
            return at + 1;
        }
        let newline = matches!(bytes.get(at), Some(b'\r' | b'\n'));
        if newline {
            report(0, LexicalError::CharLineEnd);
        }
        let mut invalid = previous_error || newline;
        at = if bytes.get(at) == Some(&b'\\') {
            escape_end(bytes, at, false, &mut |pos, error| {
                invalid = true;
                report(pos, error);
            })
        } else {
            at + tail[at..].chars().next().map_or(0, char::len_utf8)
        };
        if recover_char && invalid {
            while at < bytes.len() && bytes[at] != 39 {
                if bytes[at] == 92 {
                    at += 1;
                }
                at += 1;
            }
            return (at + 1).min(bytes.len());
        }
        if bytes.get(at) == Some(&b'\'') {
            return at + 1;
        }
        if !newline {
            report(0, LexicalError::UnclosedChar);
        }
        return at;
    }
    if opening_block {
        while matches!(bytes.get(at), Some(b' ' | b'\t' | 12)) {
            at += 1;
        }
        if !matches!(bytes.get(at), Some(b'\r' | b'\n')) {
            report(at, LexicalError::TextBlockOpen);
            return at;
        }
        at += if bytes[at..].starts_with(b"\r\n") {
            2
        } else {
            1
        };
    }
    let mut first_line_end = None;
    while let Some(&b) = bytes.get(at) {
        match b {
            b'"' if !block => return at + 1,
            b'"' if bytes[at..].starts_with(b"\"\"\"") => return at + 3,
            b'\r' | b'\n' if !block => break,
            b'\r' | b'\n' => {
                at += if bytes[at..].starts_with(b"\r\n") {
                    2
                } else {
                    1
                };
                first_line_end.get_or_insert(at);
            }
            b'\\' if template && bytes.get(at + 1) == Some(&b'{') => return at + 2,
            b'\\' => at = escape_end(bytes, at, block, &mut report),
            _ => at += 1,
        }
    }
    report(
        0,
        if block {
            LexicalError::UnclosedTextBlock
        } else {
            LexicalError::UnclosedString
        },
    );
    first_line_end.unwrap_or(at)
}

fn escape_end(
    bytes: &[u8],
    slash: usize,
    block: bool,
    report: &mut impl FnMut(usize, LexicalError),
) -> usize {
    let at = slash + 1;
    match bytes.get(at) {
        Some(b'0'..=b'7') => {
            let max = if bytes[at] <= b'3' { 2 } else { 1 };
            at + 1
                + bytes[at + 1..]
                    .iter()
                    .take(max)
                    .take_while(|b| matches!(b, b'0'..=b'7'))
                    .count()
        }
        Some(b'b' | b't' | b'n' | b'f' | b'r' | b'\'' | b'"' | b'\\' | b's') => at + 1,
        Some(b'\r' | b'\n') if block => {
            at + if bytes[at..].starts_with(b"\r\n") {
                2
            } else {
                1
            }
        }
        _ => {
            report(at, LexicalError::IllegalEscape);
            at
        }
    }
}

fn java_whitespace(ch: char) -> bool {
    matches!(ch, '\t'..='\r' | '\u{1c}'..=' ' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{205f}' | '\u{3000}')
}

fn strip_indent(content: &str) -> Result<String> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let (opening, body) = normalized
        .split_once('\n')
        .ok_or("expected newline after text block delimiter")?;
    if !opening.trim_matches([' ', '\t', '\x0c']).is_empty() {
        return Err("expected newline after text block delimiter".into());
    }
    let lines: Vec<_> = body.split('\n').collect();
    let indent = lines
        .iter()
        .enumerate()
        .filter(|(i, line)| i + 1 == lines.len() || !line.trim_matches(java_whitespace).is_empty())
        .map(|(_, line)| line.chars().take_while(|&c| java_whitespace(c)).count())
        .min()
        .unwrap_or(0);
    let mut stripped = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            stripped.push('\n');
        }
        let mut chars = line.chars();
        for _ in 0..indent {
            chars.next();
        }
        stripped.push_str(chars.as_str().trim_end_matches(java_whitespace));
    }
    Ok(stripped)
}

pub(super) fn decode(token: &str) -> Result<String> {
    let block = token.starts_with(DELIMITER);
    let stripped;
    let content = if block {
        stripped = strip_indent(&token[3..token.len() - 3])?;
        stripped.as_str()
    } else {
        &token[1..token.len() - 1]
    };
    let mut fragments = Vec::new();
    decode_content(content, block, &mut fragments)
}

pub(super) fn template(parts: &[&str]) -> Result<Vec<String>> {
    let block = parts[0].starts_with(DELIMITER);
    let delimiter = if block { 3 } else { 1 };
    let mut body = String::new();
    for (i, part) in parts.iter().enumerate() {
        let start = if i == 0 { delimiter } else { 1 };
        let end = if i + 1 == parts.len() {
            part.len()
                .checked_sub(delimiter)
                .ok_or("unterminated template")?
        } else {
            part.len()
        };
        body.push_str(part.get(start..end).ok_or("unterminated template")?);
    }
    if block {
        body = strip_indent(&body)?;
    }
    let mut fragments = Vec::with_capacity(parts.len());
    let last = decode_content(&body, block, &mut fragments)?;
    fragments.push(last);
    Ok(fragments)
}

fn decode_content(content: &str, block: bool, fragments: &mut Vec<String>) -> Result<String> {
    let mut chars = content.chars().peekable();
    let mut value = String::with_capacity(content.len());
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            value.push(ch);
            continue;
        }
        let escaped = match chars.next() {
            Some('{') => {
                fragments.push(std::mem::take(&mut value));
                continue;
            }
            Some('\n') if block => continue,
            Some('n') => '\n',
            Some('r') => '\r',
            Some('t') => '\t',
            Some('f') => '\x0c',
            Some('b') => '\x08',
            Some('s') => ' ',
            Some(ch @ ('"' | '\'' | '\\')) => ch,
            Some(ch @ '0'..='7') => {
                let mut octal = ch as u8 - b'0';
                for _ in 0..if octal < 4 { 2 } else { 1 } {
                    let Some(next) = chars.next_if(|ch| matches!(ch, '0'..='7')) else {
                        break;
                    };
                    octal = octal * 8 + (next as u8 - b'0');
                }
                char::from(octal)
            }
            _ => return Err("unsupported string escape".into()),
        };
        value.push(escaped);
    }
    Ok(value)
}
