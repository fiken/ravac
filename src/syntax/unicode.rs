use super::Result;

pub(crate) struct Translated {
    pub text: String,
    pub(super) token_spans: std::sync::OnceLock<Box<[(u16, u16)]>>,
    pub surrogates: std::collections::BTreeMap<usize, u16>,
    /// Byte offsets of the first invalid digit of each broken Unicode escape, which javac's
    /// `UnicodeReader` reports and skips.
    pub broken_escapes: Vec<usize>,
    index: std::sync::OnceLock<Box<PositionIndex>>,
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
    pub erroneous_formals: std::collections::BTreeMap<usize, Vec<usize>>,
    pub invalid_repeated_annotations: std::cell::RefCell<crate::hash::HashSet<usize>>,
    pub local_annotation_values:
        std::cell::RefCell<crate::hash::HashMap<usize, Vec<crate::annotation::DeferredValue>>>,
    pub preview: bool,
    pub coverage: Option<Box<Coverage>>,
    pub type_applications: super::TypeApplications,
    pub name_parens: std::collections::BTreeMap<usize, NameParens>,
    pub call_arguments: crate::hash::HashMap<usize, std::rc::Rc<[usize]>>,
    pub grouped_arguments: std::collections::BTreeMap<usize, usize>,
    pub grouped_reads: std::collections::BTreeMap<usize, usize>,
    pub file: Option<String>,
    pub starts: Vec<u32>,
    /// Positions in bodies parsed after the rest of the file.
    pub bodies: crate::late::Late<BodySites>,
}

#[derive(Default)]
pub(crate) struct BodySites {
    pub type_applications: super::TypeApplications,
    pub call_arguments: crate::hash::HashMap<usize, std::rc::Rc<[usize]>>,
    pub grouped_arguments: std::collections::BTreeMap<usize, usize>,
    pub grouped_reads: std::collections::BTreeMap<usize, usize>,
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

    pub fn grouped_read(&self, offset: usize) -> Option<usize> {
        let body = self.bodies.get().and_then(|b| b.grouped_reads.get(&offset));
        body.or_else(|| self.grouped_reads.get(&offset)).copied()
    }
}

pub(crate) struct CoverageSite {
    pub start: usize,
    pub end: usize,
    pub flags: u16,
}

/// The source ranges for `CharacterRangeTable`.
#[derive(Default)]
pub(crate) struct CoverageSites {
    pub statements: crate::hash::HashMap<usize, CoverageSite>,
    /// Where the blocks start, by their closing brace.
    pub blocks: crate::hash::HashMap<usize, usize>,
    /// Expressions by their preferred position, or by their start if they have none.
    pub expressions: crate::hash::HashMap<usize, (usize, usize)>,
    /// The parentheses of a statement around its condition or selector, and an `assert`, by its
    /// start, up to its semicolon.
    pub controls: crate::hash::HashMap<usize, (usize, usize)>,
    /// The last dot of a qualified type, by its start, and the number of names in it.
    pub qualified_types: crate::hash::HashMap<usize, (usize, usize)>,
    /// The outermost parentheses around those expressions.
    pub groups: crate::hash::HashMap<usize, (usize, usize)>,
    /// Where the patterns are.
    pub patterns: Vec<usize>,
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
    pub sites: CoverageSites,
    pub source_id: i128,
}

impl Coverage {
    pub fn range(&self, start: usize, end: usize) -> Option<(u32, u32)> {
        let start = *self.positions.get(start)?;
        let end = *self.positions.get(end)?;
        (start != 0 && end != 0).then_some((start, end))
    }

    pub fn block(&self, end: usize) -> Option<(u32, u32)> {
        self.range(*self.sites.blocks.get(&end)?, end + 1)
    }

    /// The range of the expression at `key`, with its parentheses if `grouped`.
    pub fn expression(&self, key: usize, grouped: bool) -> Option<(u32, u32)> {
        let group = self.sites.groups.get(&key).filter(|_| grouped);
        let &(start, end) = group.or_else(|| self.sites.expressions.get(&key))?;
        self.range(start, end)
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

#[derive(Default)]
struct PositionIndex {
    decoded: Vec<(usize, usize)>,
    raw: Vec<(usize, usize)>,
    lines: Vec<(usize, usize)>,
    tabs: Vec<(usize, usize)>,
}

impl PositionIndex {
    fn new(source: &Translated) -> Self {
        let mut index = Self::default();
        let raw = source
            .original
            .as_ref()
            .map_or(&source.text, |(raw, _)| raw);
        let mut units = 0;
        let mut start = 0;
        let mut extra = 0;
        let mut cr = false;
        for (byte, ch) in raw.char_indices() {
            units += ch.len_utf16();
            if !ch.is_ascii() {
                index.raw.push((byte + ch.len_utf8(), units));
            }
            match ch {
                '\n' if cr => {
                    start = units;
                    index.lines.last_mut().unwrap().1 = units;
                }
                '\r' | '\n' => {
                    start = units;
                    extra = 0;
                    index.lines.push((units, units));
                }
                '\t' => {
                    extra += 7 - (units - 1 - start + extra) % 8;
                    index.tabs.push((units, extra));
                }
                _ => {}
            }
            cr = ch == '\r';
        }
        if source.original.is_some() {
            let mut units = 0;
            for (byte, ch) in source.text.char_indices() {
                units += ch.len_utf16();
                if !ch.is_ascii() {
                    index.decoded.push((byte + ch.len_utf8(), units));
                }
            }
        }
        index
    }
}

impl Translated {
    fn index(&self) -> &PositionIndex {
        self.index
            .get_or_init(|| Box::new(PositionIndex::new(self)))
    }

    pub fn coverage(
        &self,
        sites: CoverageSites,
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
        let index = self.index();
        let offsets = if self.original.is_some() {
            &index.decoded
        } else {
            &index.raw
        };
        let n = offsets.partition_point(|&(b, _)| b <= byte);
        let mut end = offsets[..n].last().map_or(byte, |&(b, u)| byte - b + u);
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

    pub fn original_byte(&self, byte: usize) -> (&str, usize) {
        let (raw, end) = self.original_position(byte);
        let offsets = &self.index().raw;
        let n = offsets.partition_point(|&(_, u)| u <= end);
        let pos = offsets[..n].last().map_or(end, |&(b, u)| end - u + b);
        (raw, raw.ceil_char_boundary(pos))
    }

    pub fn position_with_tabs(&self, byte: usize, expand_tabs: bool) -> (usize, usize) {
        let (_, end) = self.original_position(byte);
        let index = self.index();
        let line = index.lines.partition_point(|&(at, _)| at <= end);
        let start = index.lines[..line].last().map_or(0, |&(_, start)| start);
        let mut column = end.saturating_sub(start) + 1;
        if expand_tabs {
            let n = index.tabs.partition_point(|&(at, _)| at <= end);
            if let Some(&(at, extra)) = index.tabs[..n].last()
                && at > start
            {
                column += extra;
            }
        }
        (line + 1, column)
    }
}

pub(crate) fn translate(source: String) -> Result<Translated> {
    if !source.contains("\\u") {
        return Ok(Translated {
            text: source,
            token_spans: Default::default(),
            index: Default::default(),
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
        token_spans: Default::default(),
        index: Default::default(),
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

fn is_reserved(ch: char) -> bool {
    u32::from(ch) >= SURROGATE_BASE
}

/// Encode a real character in the placeholder range as two surrogate placeholders.
/// This is applied once, at the source and class-file input boundaries.
pub(crate) fn push_scalar(out: &mut String, ch: char) {
    if is_reserved(ch) {
        out.extend(ch.encode_utf16(&mut [0; 2]).iter().copied().map(surrogate_char));
    } else {
        out.push(ch);
    }
}

pub(crate) fn has_reserved(s: &str) -> bool {
    // U+10F800..=U+10FFFF is F4 8F A0..BF xx in UTF-8.
    s.as_bytes().contains(&0xF4) && s.as_bytes()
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

#[test]
fn indexed_positions_match_utf16_scan() {
    for raw in [
        "\tå😄\t\t\r\nx\t\n\r測試",
        "å\\u0061\t\\uD800\\uDC00\r\n\\u000a😄\t\\uu00FF",
    ] {
        let source = translate(raw.into()).unwrap();
        for byte in source
            .text
            .char_indices()
            .map(|(i, _)| i)
            .chain([source.text.len()])
        {
            let mut end = source.text[..byte].encode_utf16().count();
            if let Some((_, escapes)) = &source.original {
                if let Some((_, extra)) = escapes.iter().rev().find(|&&(at, _)| at <= end) {
                    end += extra;
                }
            }
            assert_eq!(source.original_position(byte), (raw, end));
            assert_eq!(
                raw[..source.original_byte(byte).1].encode_utf16().count(),
                end
            );
            for expand_tabs in [false, true] {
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
                assert_eq!(source.position_with_tabs(byte, expand_tabs), (line, column));
            }
        }
    }
}
