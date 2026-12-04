use super::Result;

pub(crate) struct Translated {
    pub text: String,
    pub surrogates: std::collections::BTreeMap<usize, u16>,
    original: Option<(String, Vec<(usize, usize)>)>,
}

#[derive(Default)]
pub(crate) struct NameParens {
    pub openings: Vec<usize>,
    pub used_as_type: std::cell::Cell<bool>,
}

pub(crate) struct SourceInfo {
    pub preview: bool,
    pub type_applications: super::TypeApplications,
    pub name_parens: std::collections::BTreeMap<usize, NameParens>,
    pub call_arguments: std::collections::HashMap<usize, std::rc::Rc<[usize]>>,
    pub file: Option<String>,
    pub starts: Vec<usize>,
}

impl SourceInfo {
    pub fn line(&self, byte: usize) -> Option<u16> {
        let line = self.starts.partition_point(|&start| start <= byte);
        u16::try_from(line).ok().filter(|n| *n > 0)
    }
}

fn line_starts(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut starts = vec![0];
    starts.extend(bytes.iter().enumerate().filter_map(|(i, &b)| {
        (b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))).then_some(i + 1)
    }));
    starts
}

impl Translated {
    pub fn line_starts(&self) -> Vec<usize> {
        let Some((raw, escapes)) = &self.original else {
            return line_starts(&self.text);
        };
        let mut starts = line_starts(raw);
        let (mut previous, mut units) = (0, 0);
        let mut translated = self.text.char_indices();
        let (mut next_byte, mut decoded_units) = (0, 0);
        for start in &mut starts {
            units += raw[previous..*start].encode_utf16().count();
            previous = *start;
            let n = escapes.partition_point(|&(end, extra)| end + extra <= units);
            let target = units - n.checked_sub(1).map_or(0, |i| escapes[i].1);
            while decoded_units < target {
                let (byte, ch) = translated.next().unwrap();
                next_byte = byte + ch.len_utf8();
                decoded_units += ch.len_utf16();
            }
            *start = next_byte;
        }
        starts
    }

    pub fn original_position(&self, byte: usize) -> (&str, usize) {
        let mut end = self.text[..byte].encode_utf16().count();
        let raw = if let Some((original, escapes)) = &self.original {
            let count = escapes.partition_point(|&(decoded, _)| decoded <= end);
            if count > 0 {
                end += escapes[count - 1].1;
            }
            original
        } else {
            &self.text
        };
        (raw, end)
    }

    pub fn position(&self, byte: usize) -> (usize, usize) {
        let (raw, end) = self.original_position(byte);
        let (mut line, mut column) = (1, 1);
        let mut cr = false;
        for ch in raw.encode_utf16().take(end) {
            match ch {
                13 => {
                    line += 1;
                    column = 1;
                }
                10 if cr => {}
                10 => {
                    line += 1;
                    column = 1;
                }
                9 => column += 8 - (column - 1) % 8,
                _ => column += 1,
            }
            cr = ch == 13;
        }
        (line, column)
    }
}

pub(crate) fn translate(source: String) -> Result<Translated> {
    if !source.contains("\\u") {
        return Ok(Translated {
            text: source,
            original: None,
            surrogates: Default::default(),
        });
    }
    let mut result = Vec::with_capacity(source.len());
    let mut input = source.chars().peekable();
    let mut slashes = 0;
    let mut escaped = false;
    let mut escapes = Vec::new();
    let mut extra = 0;
    while let Some(ch) = input.next() {
        if ch == '\\' && (escaped || slashes % 2 == 0) && input.peek() == Some(&'u') {
            extra += 4;
            while input.peek() == Some(&'u') {
                extra += 1;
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
            escapes.push((result.len(), extra));
            escaped = true;
            slashes = if unit == 92 { slashes + 1 } else { 0 };
        } else {
            result.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
            escaped = false;
            slashes = if ch == '\\' { slashes + 1 } else { 0 };
        }
    }
    let mut text = String::with_capacity(result.len());
    let mut surrogates = std::collections::BTreeMap::new();
    for scalar in char::decode_utf16(result) {
        match scalar {
            Ok(ch) => text.push(ch),
            Err(err) => {
                surrogates.insert(text.len(), err.unpaired_surrogate());
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }
    }
    Ok(Translated {
        text,
        surrogates,
        original: Some((source, escapes)),
    })
}
