//! JAR manifests, read as `java.util.jar.Manifest` reads them.

/// The longest line `Manifest` reads, with its line ending.
const LINE: usize = 512;

struct Lines<'a> {
    rest: &'a [u8],
    number: usize,
}

impl<'a> Lines<'a> {
    /// The next line without its ending, which is LF, CRLF or CR. A last line without an ending
    /// is dropped.
    fn next(&mut self, too_long: &str) -> Result<Option<&'a [u8]>, String> {
        let window = &self.rest[..self.rest.len().min(LINE)];
        let Some(end) = window.iter().position(|b| matches!(b, b'\r' | b'\n')) else {
            if window.len() < LINE {
                self.rest = &[];
                return Ok(None);
            }
            return Err(format!("{too_long} (line {})", self.number + 1));
        };
        self.number += 1;
        let ending = if window[end..].starts_with(b"\r\n") { 2 } else { 1 };
        let line = &self.rest[..end];
        self.rest = &self.rest[end + ending..];
        Ok(Some(line))
    }

    fn continues(&self) -> bool {
        self.rest.first() == Some(&b' ')
    }

    /// Reads a section up to its blank line and gives `put` each attribute.
    fn section(&mut self, mut put: impl FnMut(&str, &[u8])) -> Result<(), String> {
        let mut name = None;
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
                value.extend_from_slice(more);
            } else {
                let colon = line.iter().position(|&b| b == b':');
                let Some(colon) = colon.filter(|&colon| line.get(colon + 1) == Some(&b' ')) else {
                    return Err(format!("invalid header field (line {at})"));
                };
                name = Some(String::from_utf8_lossy(&line[..colon]));
                value.clear();
                value.extend_from_slice(&line[colon + 2..]);
            }
            if self.continues() {
                continue;
            }
            let name = name.as_deref().unwrap_or_default();
            let valid = (1..=70).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
            if !valid {
                return Err(format!("invalid header field name: {name} (line {at})"));
            }
            put(name, &value);
        }
        Ok(())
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
    };
    let mut values = [const { None }; N];
    lines.section(|name, value| {
        if let Some(index) = names.iter().position(|n| n.eq_ignore_ascii_case(name)) {
            values[index] = Some(String::from_utf8_lossy(value).into_owned());
        }
    })?;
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
        lines.section(|_, _| {})?;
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
}
