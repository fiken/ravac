use super::Result;

pub(crate) struct Translated {
    pub text: String,
    pub surrogates: std::collections::BTreeMap<usize, u16>,
    /// Byte offsets of the first invalid digit of each broken Unicode escape, which javac's
    /// `UnicodeReader` reports and skips.
    pub broken_escapes: Vec<usize>,
    original: Option<(String, Vec<(usize, usize)>)>,
}

#[derive(Default)]
pub(crate) struct NameParens {
    pub openings: Vec<usize>,
    pub used_as_type: std::cell::Cell<bool>,
}

pub(crate) struct SourceInfo {
    pub sibling_dir: Option<std::path::PathBuf>,
    pub scoped_bounds: std::collections::BTreeMap<usize, Vec<super::ScopedTypeBound>>,
    pub erroneous_formals: std::collections::BTreeMap<usize, Vec<u8>>,
    pub invalid_repeated_annotations: std::cell::RefCell<crate::hash::HashSet<usize>>,
    pub local_annotation_values:
        std::cell::RefCell<crate::hash::HashMap<usize, Vec<crate::annotation::DeferredValue>>>,
    pub preview: bool,
    pub coverage: Option<Box<Coverage>>,
    pub type_applications: super::TypeApplications,
    pub name_parens: std::collections::BTreeMap<usize, NameParens>,
    pub call_arguments: crate::hash::HashMap<usize, std::rc::Rc<[usize]>>,
    pub grouped_arguments: std::collections::BTreeMap<usize, usize>,
    pub file: Option<String>,
    pub starts: Vec<u32>,
    /// Positions in bodies parsed after the rest of the file.
    pub bodies: crate::late::Late<BodySites>,
}

pub(crate) struct BodySites {
    pub type_applications: super::TypeApplications,
    pub call_arguments: crate::hash::HashMap<usize, std::rc::Rc<[usize]>>,
    pub grouped_arguments: std::collections::BTreeMap<usize, usize>,
}

impl SourceInfo {
    pub fn type_application(
        &self,
        site: &super::TypeUseSite,
    ) -> Option<&std::rc::Rc<[super::TypeApplication]>> {
        let body = self
            .bodies
            .get()
            .and_then(|b| b.type_applications.get(site));
        body.or_else(|| self.type_applications.get(site))
    }

    pub fn call_argument_sites(&self, open: usize) -> Option<&std::rc::Rc<[usize]>> {
        let body = self.bodies.get().and_then(|b| b.call_arguments.get(&open));
        body.or_else(|| self.call_arguments.get(&open))
    }

    pub fn grouped_argument(&self, offset: usize) -> Option<&usize> {
        let body = self
            .bodies
            .get()
            .and_then(|b| b.grouped_arguments.get(&offset));
        body.or_else(|| self.grouped_arguments.get(&offset))
    }
}

pub(crate) struct CoverageSite {
    pub start: usize,
    pub end: usize,
    pub flags: u16,
}

pub(crate) fn source_id(path: &std::path::Path) -> i128 {
    path.metadata()
        .and_then(|m| m.modified())
        .map_or(0, |time| {
            time.duration_since(std::time::UNIX_EPOCH).map_or_else(
                |e| -(e.duration().as_millis() as i128),
                |d| d.as_millis() as i128,
            )
        })
}

pub(crate) struct Coverage {
    positions: Vec<u32>,
    pub sites: crate::hash::HashMap<usize, CoverageSite>,
    pub source_id: i128,
}

impl Coverage {
    pub fn range(&self, start: usize, end: usize) -> Option<(u32, u32)> {
        let start = *self.positions.get(start)?;
        let end = *self.positions.get(end)?;
        (start != 0 && end != 0).then_some((start, end))
    }
}

impl SourceInfo {
    pub fn line(&self, byte: usize) -> Option<u16> {
        let line = self.starts.partition_point(|&start| start as usize <= byte);
        u16::try_from(line).ok().filter(|n| *n > 0)
    }
}

fn line_starts(text: &str) -> Vec<u32> {
    let bytes = text.as_bytes();
    let mut starts = vec![0];
    starts.extend(bytes.iter().enumerate().filter_map(|(i, &b)| {
        (b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))).then_some(i as u32 + 1)
    }));
    let mut exact = Vec::with_capacity(starts.len());
    exact.append(&mut starts);
    exact
}

impl Translated {
    pub fn coverage(
        &self,
        sites: crate::hash::HashMap<usize, CoverageSite>,
        path: &std::path::Path,
    ) -> Coverage {
        let (raw, escapes) = self
            .original
            .as_ref()
            .map_or((self.text.as_str(), &[][..]), |(raw, escapes)| {
                (raw.as_str(), escapes.as_slice())
            });
        let mut positions = vec![0; self.text.len() + 1];
        let mut units = raw.encode_utf16();
        let mut escapes = escapes.iter().peekable();
        let (mut line, mut col) = (1usize, 1usize);
        let (mut decoded, mut original, mut extra) = (0, 0, 0);
        let mut cr = false;
        for (byte, ch) in self
            .text
            .char_indices()
            .chain(std::iter::once((self.text.len(), '\0')))
        {
            while let Some(&&(_, n)) = escapes.peek().filter(|&&(at, _)| *at <= decoded) {
                extra = n;
                escapes.next();
            }
            for unit in units.by_ref().take(decoded + extra - original) {
                match unit {
                    13 => {
                        line += 1;
                        col = 1;
                    }
                    10 if cr => {}
                    10 => {
                        line += 1;
                        col = 1;
                    }
                    _ => col += 1,
                }
                cr = unit == 13;
            }
            original = decoded + extra;
            decoded += ch.len_utf16();
            if line < (1 << 22) && col < (1 << 10) {
                positions[byte] = ((line << 10) | col) as u32;
            }
        }
        Coverage {
            positions,
            sites,
            source_id: source_id(path),
        }
    }

    pub fn line_starts(&self) -> Vec<u32> {
        let Some((raw, _)) = &self.original else {
            return line_starts(&self.text);
        };
        let mut starts = line_starts(raw);
        let (mut previous, mut units) = (0, 0);
        let mut offset = self.translated_offsets();
        for start in &mut starts {
            units += raw[previous..*start as usize].encode_utf16().count();
            previous = *start as usize;
            *start = offset(units).unwrap() as u32;
        }
        starts
    }

    /// Maps ascending UTF-16 offsets in the original source to translated byte offsets.
    pub fn translated_offsets(&self) -> impl FnMut(usize) -> Option<usize> + '_ {
        let escapes = self
            .original
            .as_ref()
            .map_or(&[][..], |(_, escapes)| escapes.as_slice());
        let mut chars = self.text.char_indices();
        let (mut byte, mut decoded) = (0, 0);
        move |units| {
            let n = escapes.partition_point(|&(end, extra)| end + extra <= units);
            let target = units - n.checked_sub(1).map_or(0, |i| escapes[i].1);
            while decoded < target {
                let (index, ch) = chars.next()?;
                byte = index + ch.len_utf8();
                decoded += ch.len_utf16();
            }
            Some(byte)
        }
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
        self.position_with_tabs(byte, true)
    }

    pub fn position_with_tabs(&self, byte: usize, expand_tabs: bool) -> (usize, usize) {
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
                9 if expand_tabs => column += 8 - (column - 1) % 8,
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
            broken_escapes: Vec::new(),
        });
    }
    let mut result = Vec::with_capacity(source.len());
    let mut input = source.chars().peekable();
    let mut slashes = 0;
    let mut escaped = false;
    let mut escapes = Vec::new();
    let mut broken = Vec::new();
    let mut extra = 0;
    while let Some(ch) = input.next() {
        if ch == '\\' && (escaped || slashes % 2 == 0) && input.peek() == Some(&'u') {
            let mut skipped = 1;
            while input.peek() == Some(&'u') {
                skipped += 1;
                input.next();
            }
            let mut unit = Some(0u16);
            for _ in 0..4 {
                match input.peek().and_then(|c| c.to_digit(16)) {
                    Some(digit) => {
                        input.next();
                        skipped += 1;
                        unit = unit.map(|u| u * 16 + digit as u16);
                    }
                    None => {
                        unit = None;
                        break;
                    }
                }
            }
            let Some(unit) = unit else {
                extra += skipped;
                escapes.push((result.len(), extra));
                broken.push(result.len());
                escaped = false;
                slashes = 0;
                continue;
            };
            extra += skipped - 1;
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
    let mut broken_escapes = Vec::with_capacity(broken.len());
    let mut broken = broken.into_iter().peekable();
    let mut units = 0;
    for scalar in char::decode_utf16(result) {
        while broken.next_if(|&at| at <= units).is_some() {
            broken_escapes.push(text.len());
        }
        units += scalar.as_ref().map_or(1, |ch| ch.len_utf16());
        match scalar {
            Ok(ch) => text.push(ch),
            Err(err) => {
                surrogates.insert(text.len(), err.unpaired_surrogate());
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }
    }
    broken_escapes.extend(broken.map(|_| text.len()));
    Ok(Translated {
        text,
        surrogates,
        broken_escapes,
        original: Some((source, escapes)),
    })
}

/// String values hold an unpaired UTF-16 surrogate as one private-use character in
/// U+10F800..=U+10FFFF, since Rust strings cannot contain surrogates. Class files and UTF-16
/// views turn it back into the surrogate.
const SURROGATE_BASE: u32 = 0x10F800;

pub(crate) fn surrogate_char(unit: u16) -> char {
    char::from_u32(SURROGATE_BASE + u32::from(unit - 0xD800)).unwrap()
}

pub(crate) fn is_reserved(ch: char) -> bool {
    u32::from(ch) >= SURROGATE_BASE
}

fn has_reserved(s: &str) -> bool {
    // U+10F800..=U+10FFFF is F4 8F A0..BF xx in UTF-8.
    s.as_bytes()
        .windows(3)
        .any(|w| w[0] == 0xF4 && w[1] == 0x8F && w[2] >= 0xA0)
}

/// UTF-16 code units of a string value, as in `java.lang.String`.
pub(crate) fn utf16_units(s: &str) -> impl Iterator<Item = u16> + '_ {
    s.chars().flat_map(|ch| {
        let mut buf = [0; 2];
        let units: &[u16] = if is_reserved(ch) {
            buf[0] = (u32::from(ch) - SURROGATE_BASE + 0xD800) as u16;
            &buf[..1]
        } else {
            ch.encode_utf16(&mut buf)
        };
        let (first, second) = (units[0], units.get(1).copied());
        std::iter::once(first).chain(second)
    })
}

pub(crate) fn utf16_len(s: &str) -> usize {
    if has_reserved(s) {
        utf16_units(s).count()
    } else {
        s.encode_utf16().count()
    }
}

/// Modified UTF-8 for a class file constant.
pub(crate) fn java_utf8(s: &str) -> std::borrow::Cow<'_, [u8]> {
    if !has_reserved(s) {
        return cesu8::to_java_cesu8(s);
    }
    let mut out = Vec::with_capacity(s.len() + 8);
    for unit in utf16_units(s) {
        match unit {
            1..=0x7F => out.push(unit as u8),
            0 | 0x80..=0x7FF => {
                out.push(0xC0 | (unit >> 6) as u8);
                out.push(0x80 | (unit & 0x3F) as u8);
            }
            _ => {
                out.push(0xE0 | (unit >> 12) as u8);
                out.push(0x80 | ((unit >> 6) & 0x3F) as u8);
                out.push(0x80 | (unit & 0x3F) as u8);
            }
        }
    }
    out.into()
}
