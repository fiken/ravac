use crate::syntax::unicode::Translated;
use std::{fmt::Write, path::Path};

#[derive(Clone)]
pub(crate) struct Layout {
    positioned: String,
    unpositioned: String,
}

impl Layout {
    /// javac's default format prints `file:line: error: message`, the source line and a caret.
    pub fn javac() -> Self {
        Self {
            positioned: "%f:%l:%_%p%L%m".into(),
            unpositioned: "%p%L%m".into(),
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        let mut formats = value.split('|');
        let pos = formats.next().unwrap_or_default();
        let no_pos = formats.next().filter(|s| !s.is_empty()).unwrap_or("%p%L%m");
        let pos = if value == "OLD" {
            "%f:%l:%_%t%L%m"
        } else {
            pos
        };
        for fmt in [pos, no_pos] {
            let mut chars = fmt.chars();
            while let Some(c) = chars.next() {
                if c == '%' && matches!(chars.next(), Some('e' | 's')) {
                    return Err(format!(
                        "unsupported option '--diags=layout={value}' (source ranges)"
                    ));
                }
            }
        }
        Ok(Self {
            positioned: pos.into(),
            unpositioned: no_pos.into(),
        })
    }

    pub fn format(&self, site: Option<(&Path, &Translated, usize)>, message: &str) -> String {
        let (kind, body) = if let Some(warning) = message.strip_prefix("warning: ") {
            ("warning: ", warning)
        } else if let Some(note) = message.strip_prefix("Note: ") {
            ("Note: ", note)
        } else {
            (
                "error: ",
                message.strip_prefix("error: ").unwrap_or(message),
            )
        };
        let (category, body) = if kind == "warning: "
            && body.starts_with('[')
            && let Some(end) = body.find("] ")
        {
            body.split_at(end + 2)
        } else {
            ("", body)
        };
        let mut result = String::new();
        let pos = site.map(|(path, text, byte)| (path, text, byte, text.position(byte)));
        let fmt = if site.is_some() {
            &self.positioned
        } else {
            &self.unpositioned
        };
        let mut chars = fmt.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                result.push(c);
                continue;
            }
            match (chars.next().unwrap_or('%'), pos) {
                ('b', Some((path, ..))) => {
                    result.push_str(&path.file_name().unwrap_or_default().to_string_lossy())
                }
                ('f', Some((path, ..))) => result.push_str(&path.to_string_lossy()),
                ('l', Some((_, _, _, (line, _)))) => write!(result, "{line}").unwrap(),
                ('c', Some((_, _, _, (_, col)))) => write!(result, "{col}").unwrap(),
                ('o', Some((_, text, byte, _))) => {
                    write!(result, "{}", text.original_position(byte).1).unwrap()
                }
                ('b' | 'f' | 'l' | 'c' | 'o', None) => {}
                ('t', Some(_)) if kind == "error: " => {}
                ('p' | 't', _) => result.push_str(kind),
                ('L', _) => result.push_str(category),
                ('m', _) => result.push_str(body),
                ('_', _) => result.push(' '),
                (c, _) => result.push(c),
            }
        }
        if let Some((_, text, byte)) = site {
            let (original, units) = text.original_position(byte);
            let byte = original
                .char_indices()
                .scan(0, |used, (pos, c)| {
                    let before = *used;
                    *used += c.len_utf16();
                    Some((before, pos))
                })
                .find(|(n, _)| *n >= units)
                .map_or(original.len(), |(_, b)| b);
            let before = original[..byte].rsplit(['\n', '\r']).next().unwrap();
            let after = original[byte..].split(['\n', '\r']).next().unwrap();
            let mut source = format!("\n{before}{after}\n");
            source.extend(
                before
                    .encode_utf16()
                    .map(|c| if c == 9 { '\t' } else { ' ' }),
            );
            source.push('^');
            result.insert_str(result.find('\n').unwrap_or(result.len()), &source);
        }
        result
    }
}
