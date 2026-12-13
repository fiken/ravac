//! JAR manifests, read as `java.util.jar.Manifest` reads them.

use std::borrow::Cow;

/// The longest line `Manifest` reads, with its line ending.
const LINE: usize = 512;
/// The size of the buffer `Manifest` reads lines from.
const BUFFER: usize = 8192;

struct Lines<'a> {
    rest: &'a [u8],
    number: usize,
    /// Offset of `rest` in the manifest.
    offset: usize,
}

impl<'a> Lines<'a> {
    /// The next line without its ending, which is LF, CRLF or CR. A last line without an ending
    /// is dropped.
    fn next(&mut self, too_long: &str) -> Result<Option<&'a [u8]>, String> {
        let window = &self.rest[..self.rest.len().min(LINE)];
        let Some(end) = window.iter().position(|&b| b == b'\n' || b == b'\r') else {
            if window.len() < LINE {
                self.rest = &[];
                return Ok(None);
            }
            return Err(format!("{too_long} (line {})", self.number + 1));
        };
        self.number += 1;
        // A CR that fills the line takes its LF only if it also ends the buffer.
        let crlf = window[end] == b'\r'
            && self.rest.get(end + 1) == Some(&b'\n')
            && (end + 1 < LINE || (self.offset + LINE) % BUFFER == 0);
        let line = &self.rest[..end];
        let taken = end + 1 + usize::from(crlf);
        self.rest = &self.rest[taken..];
        self.offset += taken;
        Ok(Some(line))
    }

    fn continues(&self) -> bool {
        self.rest.first() == Some(&b' ')
    }

    /// Reads a section up to its blank line and stores the values of the attributes `names`.
    fn section<const N: usize>(
        &mut self,
        names: [&str; N],
        values: &mut [Option<String>; N],
    ) -> Result<(), String> {
        let mut name: Option<&[u8]> = None;
        // The index in `names` of the attribute being read, and its value so far.
        let mut wanted = None;
        let mut value = Vec::new();
        while let Some(line) = self.next("line too long")? {
            if line.is_empty() {
                break;
            }
            let at = self.number;
            if let Some(more) = line.strip_prefix(b" ") {
                if name.is_none() {
                    return Err(format!("misplaced continuation line (line {at})"));
                }
                if wanted.is_some() {
                    value.extend_from_slice(more);
                }
            } else {
                let colon = line.iter().position(|&b| b == b':');
                let Some(colon) = colon.filter(|&colon| line.get(colon + 1) == Some(&b' ')) else {
                    return Err(format!("invalid header field (line {at})"));
                };
                let header = &line[..colon];
                name = Some(header);
                wanted = names
                    .iter()
                    .position(|name| name.as_bytes().eq_ignore_ascii_case(header));
                if wanted.is_some() {
                    value.clear();
                    value.extend_from_slice(&line[colon + 2..]);
                }
            }
            if self.continues() {
                continue;
            }
            let name = name.unwrap_or_default();
            let valid = (1..=70).contains(&name.len())
                && name
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
            if !valid {
                let name = decode(name);
                return Err(format!("invalid header field name: {name} (line {at})"));
            }
            if let Some(index) = wanted {
                values[index] = Some(decode(&value).into_owned());
            }
        }
        Ok(())
    }
}

/// Decodes UTF-8 like `new String(bytes, UTF_8)`, which replaces an encoded surrogate as a whole.
fn decode(bytes: &[u8]) -> Cow<'_, str> {
    let Err(mut error) = std::str::from_utf8(bytes) else {
        return String::from_utf8_lossy(bytes);
    };
    let mut text = String::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        let (valid, invalid) = rest.split_at(error.valid_up_to());
        text.push_str(&String::from_utf8_lossy(valid));
        text.push(char::REPLACEMENT_CHARACTER);
        let surrogate = matches!(invalid, [0xed, 0xa0..=0xbf, ..]);
        let length = match (surrogate, invalid.get(2)) {
            (true, Some(0x80..=0xbf)) => 3,
            (true, _) => 2,
            (false, _) => error.error_len().unwrap_or(invalid.len()),
        };
        rest = &invalid[length..];
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                text.push_str(valid);
                return text.into();
            }
            Err(next) => error = next,
        }
    }
}

/// The values of the main attributes `names`, or the message of the `IOException` that
/// `new Manifest` throws. Names are case-insensitive and the last value of a name applies. The
/// sections of individual entries are only checked.
pub(super) fn main_attributes<const N: usize>(
    manifest: &[u8],
    names: [&str; N],
) -> Result<[Option<String>; N], String> {
    let mut lines = Lines {
        rest: manifest,
        number: 0,
        offset: 0,
    };
    let mut values = [const { None }; N];
    lines.section(names, &mut values)?;
    loop {
        let Some(line) = lines.next("manifest line too long")? else {
            return Ok(values);
        };
        if line.is_empty() {
            continue;
        }
        let named = line.len() >= 6 && line[..4].eq_ignore_ascii_case(b"name") && line[4..6] == *b": ";
        if !named {
            return Err(format!("invalid manifest format (line {})", lines.number));
        }
        while lines.continues() && lines.next("manifest line too long")?.is_some() {}
        lines.section([], &mut [])?;
    }
}

#[test]
fn main_attributes_follow_java_util_jar_manifest() {
    let read = |manifest: &[u8]| main_attributes(manifest, ["Class-Path", "Multi-Release"]);
    let class_path = |manifest: &[u8]| read(manifest).map(|[value, _]| value);
    let found = |value: &str| Ok(Some(value.to_owned()));
    // Continuation lines are joined before decoding. Named sections do not apply.
    let manifest = b"Class-path: a\xc3\r\n \xa5.jar b.jar\r\n\r\nName: x\r\nClass-Path: c.jar\r\nMulti-Release: true\r\n";
    assert_eq!(read(manifest), Ok([Some("aå.jar b.jar".into()), None]));
    assert_eq!(class_path(b"CLASS-PATH: a\n  b\nclass-path: c\r d\r\r"), found("cd"));
    assert_eq!(class_path(b"X: 1\nClass-Path: a \n"), found("a "));
    // An unterminated last line is dropped, also when it would continue an attribute.
    assert_eq!(class_path(b"Class-Path: a"), Ok(None));
    assert_eq!(class_path(b"Class-Path: a\n b"), Ok(None));
    let error = |manifest: &[u8]| class_path(manifest).unwrap_err();
    assert_eq!(error(b"Class-Path:a\n"), "invalid header field (line 1)");
    assert_eq!(error(b"X: 1\n\nNombre: x\n"), "invalid manifest format (line 3)");
    assert_eq!(error(b" a\n"), "misplaced continuation line (line 1)");
    assert_eq!(error(b"a b: c\n"), "invalid header field name: a b (line 1)");
    assert_eq!(error(b"X: 1\n\nName: a\n b\nX y\n"), "invalid header field (line 5)");
    let long = |length: usize, ending: &str| [&b"X: "[..], &vec![b'y'; length - 3], ending.as_bytes()].concat();
    assert_eq!(class_path(&long(511, "\nClass-Path: a\n")), found("a"));
    assert_eq!(error(&long(512, "\n")), "line too long (line 1)");
    assert_eq!(error(&long(511, "\r\nClass-Path: a\n")), "invalid manifest format (line 3)");
    assert_eq!(error(&[b"\n\n".to_vec(), long(512, "\n")].concat()), "manifest line too long (line 3)");
    // The LF after a CR that fills the line belongs to it only at the end of an 8192-byte buffer.
    let filler = |length: usize| b"P: ppppp\r\n".repeat(length / 10);
    let at_end = [filler(BUFFER - LINE), long(511, "\r\nClass-Path: a\n")].concat();
    assert_eq!(class_path(&at_end), found("a"));
    let before_end = [filler(BUFFER - LINE - 10), long(511, "\r\nClass-Path: a\n")].concat();
    assert_eq!(error(&before_end), "invalid manifest format (line 770)");
    // An encoded surrogate becomes one replacement character, other bytes one each.
    assert_eq!(decode(b"a\xed\xa0\x80b\xed\xa0c\xff\xe0\x80"), "a\u{fffd}b\u{fffd}c\u{fffd}\u{fffd}\u{fffd}");
    assert_eq!(error(b"\xed\xa0\x80: x\n"), "invalid header field name: \u{fffd} (line 1)");
}
