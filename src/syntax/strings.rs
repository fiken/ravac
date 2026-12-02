use super::Result;

const DELIMITER: &str = "\"\"\"";

pub(super) fn text_block_length(tail: &str) -> Result<usize> {
    let mut chars = tail[3..].char_indices();
    while let Some((offset, ch)) = chars.next() {
        if ch == '\\' {
            chars.next();
        } else if ch == '"' && tail[offset + 3..].starts_with(DELIMITER) {
            return Ok(offset + 6);
        }
    }
    Err("unterminated text block".into())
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
    let mut chars = content.chars().peekable();
    let mut value = String::with_capacity(content.len());
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            value.push(ch);
            continue;
        }
        let escaped = match chars.next() {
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
