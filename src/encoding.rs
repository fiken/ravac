use std::path::Path;

use crate::diagnostics::DiagnosticLimit;

#[derive(Clone, Copy)]
enum Charset {
    Utf8,
    Ascii,
    Latin1,
    Windows1252,
    Utf16,
    Utf16Be,
    Utf16Le,
}

pub struct Encoding<'a> {
    name: &'a str,
    charset: Charset,
}

pub struct Malformed {
    text: String,
    positions: Vec<(usize, String)>,
    total: usize,
    limit: DiagnosticLimit,
}

impl Malformed {
    fn new(capacity: usize, limit: DiagnosticLimit) -> Self {
        Self {
            text: String::with_capacity(capacity),
            positions: Vec::new(),
            total: 0,
            limit,
        }
    }

    fn replace(&mut self, bytes: &[u8]) {
        if self.total < self.limit.0 {
            let hex = bytes.iter().map(|b| format!("{b:02X}")).collect();
            self.positions.push((self.text.len(), hex));
        }
        self.total += 1;
        self.text.push(char::REPLACEMENT_CHARACTER);
    }

    fn finish(self) -> Result<String, Self> {
        if self.total == 0 {
            Ok(self.text)
        } else {
            Err(self)
        }
    }
}

impl<'a> Encoding<'a> {
    pub fn named(name: &'a str) -> Option<Self> {
        let charset = match name.to_ascii_lowercase().as_str() {
            "utf-8" | "utf8" | "unicode-1-1-utf-8" => Charset::Utf8,
            "us-ascii" | "ibm367" | "ascii7" | "ansi_x3.4-1968" | "iso_646.irv:1983" | "ascii"
            | "iso-ir-6" | "cp367" | "ansi_x3.4-1986" | "us" | "646" | "iso646-us"
            | "iso_646.irv:1991" | "csascii" => Charset::Ascii,
            "iso-8859-1" | "ibm-819" | "cp819" | "iso_8859_1" | "csisolatin1" | "ibm819"
            | "latin1" | "iso8859-1" | "iso-ir-100" | "iso_8859-1:1987" | "iso8859_1" | "819"
            | "l1" | "iso_8859-1" | "8859_1" => Charset::Latin1,
            "windows-1252" | "cp5348" | "ibm-1252" | "ibm1252" | "cp1252" => Charset::Windows1252,
            "utf-16" | "utf16" | "utf_16" | "unicode" | "unicodebig" => Charset::Utf16,
            "utf-16be" | "iso-10646-ucs-2" | "utf_16be" | "unicodebigunmarked" | "x-utf-16be" => {
                Charset::Utf16Be
            }
            "utf-16le" | "x-utf-16le" | "unicodelittleunmarked" | "utf_16le" => Charset::Utf16Le,
            _ => return None,
        };
        Some(Self { name, charset })
    }

    pub fn encode_source(&self, text: String) -> Vec<u8> {
        match self.charset {
            Charset::Utf8 => text.into_bytes(),
            Charset::Utf16 | Charset::Utf16Be | Charset::Utf16Le => {
                let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
                if matches!(self.charset, Charset::Utf16) {
                    bytes.extend_from_slice(&[0xfe, 0xff]);
                }
                for unit in text.encode_utf16() {
                    bytes.extend_from_slice(&if matches!(self.charset, Charset::Utf16Le) {
                        unit.to_le_bytes()
                    } else {
                        unit.to_be_bytes()
                    });
                }
                bytes
            }
            charset => text
                .chars()
                .map(|c| {
                    let code = u32::from(c);
                    if (matches!(charset, Charset::Ascii) && code > 127)
                        || (matches!(charset, Charset::Windows1252) && (128..160).contains(&code))
                    {
                        return b'?';
                    }
                    if matches!(charset, Charset::Windows1252) && code > 255
                        && let Some(i) = CP1252.iter().position(|&ch| ch == c)
                    {
                        return 0x80 + i as u8;
                    }
                    u8::try_from(code).unwrap_or(b'?')
                })
                .collect(),
        }
    }

    pub fn decode(&self, bytes: Vec<u8>, limit: DiagnosticLimit) -> Result<String, Malformed> {
        match self.charset {
            Charset::Utf8 => String::from_utf8(bytes).map_err(|e| malformed_utf8(e, limit)),
            Charset::Utf16 | Charset::Utf16Be | Charset::Utf16Le => {
                decode_utf16(&bytes, self.charset, limit)
            }
            charset => decode_single_byte(&bytes, charset, limit),
        }
    }

    pub fn report(&self, path: &Path, invalid: Malformed, raw: bool, count: &mut usize) {
        let path = if raw {
            Path::new(path.file_name().unwrap_or_default())
        } else {
            path
        };
        let (mut line, mut start, mut at) = (1, 0, 0);
        let bytes = invalid.text.as_bytes();
        for (pos, hex) in invalid
            .positions
            .into_iter()
            .take(invalid.limit.0.saturating_sub(*count))
        {
            while at < pos {
                if bytes[at] == b'\n' || (bytes[at] == b'\r' && bytes.get(at + 1) != Some(&b'\n')) {
                    line += 1;
                    start = at + 1;
                }
                at += 1;
            }
            let prefix = &invalid.text[start..pos];
            if raw {
                let col = prefix.encode_utf16().fold(1, |col, c| {
                    if c == 9 {
                        col + 8 - (col - 1) % 8
                    } else {
                        col + 1
                    }
                });
                diagnosticln!(
                    "{}:{line}:{col}: compiler.err.illegal.char.for.encoding: {hex}, {}",
                    path.display(),
                    self.name
                );
            } else {
                let source = invalid.text[start..].split(['\r', '\n']).next().unwrap();
                let caret: String = prefix
                    .encode_utf16()
                    .map(|c| if c == 9 { '\t' } else { ' ' })
                    .collect();
                let key = "compiler.err.illegal.char.for.encoding";
                diagnosticln!(
                    "{}:{line}: error: {}\n{source}\n{caret}^",
                    path.display(),
                    crate::messages::msg!(key, hex, self.name)
                );
            }
        }
        *count += invalid.total;
    }
}

fn malformed_utf8(err: std::string::FromUtf8Error, limit: DiagnosticLimit) -> Malformed {
    let mut error = err.utf8_error();
    let mut rest = err.as_bytes();
    let mut decoded = Malformed::new(rest.len(), limit);
    loop {
        let (prefix, tail) = rest.split_at(error.valid_up_to());
        decoded.text.push_str(std::str::from_utf8(prefix).unwrap());
        let n = if matches!(tail, [0xed, 0xa0..=0xbf, ..]) {
            if matches!(tail.get(2), Some(0x80..=0xbf)) {
                3
            } else {
                2
            }
        } else {
            error.error_len().unwrap_or(tail.len())
        };
        decoded.replace(&tail[..n]);
        rest = &tail[n..];
        match std::str::from_utf8(rest) {
            Ok(s) => {
                decoded.text.push_str(s);
                return decoded;
            }
            Err(e) => error = e,
        }
    }
}

fn decode_utf16(
    bytes: &[u8],
    charset: Charset,
    limit: DiagnosticLimit,
) -> Result<String, Malformed> {
    let mut out = Malformed::new(bytes.len(), limit);
    let mut rest = bytes;
    let mut little = matches!(charset, Charset::Utf16Le);
    if matches!(charset, Charset::Utf16)
        && (rest.starts_with(&[0xff, 0xfe]) || rest.starts_with(&[0xfe, 0xff]))
    {
        little = rest[0] == 0xff;
        rest = &rest[2..];
    }
    let unit = |b, c| {
        if little {
            u16::from_le_bytes([b, c])
        } else {
            u16::from_be_bytes([b, c])
        }
    };
    while let [a, b, tail @ ..] = rest {
        let first = unit(*a, *b);
        if (0xd800..=0xdbff).contains(&first) {
            let [c, d, next @ ..] = tail else {
                out.replace(rest);
                rest = &[];
                break;
            };
            let second = unit(*c, *d);
            if (0xdc00..=0xdfff).contains(&second) {
                let scalar =
                    0x10000 + (u32::from(first - 0xd800) << 10) + u32::from(second - 0xdc00);
                out.text.push(char::from_u32(scalar).unwrap());
            } else {
                out.replace(&rest[..4]);
            }
            rest = next;
        } else {
            match char::from_u32(first.into()) {
                Some(ch) => out.text.push(ch),
                None => out.replace(&rest[..2]),
            }
            rest = tail;
        }
    }
    if !rest.is_empty() {
        out.replace(rest);
    }
    out.finish()
}

const CP1252: &[char; 32] = &[
    '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0', '\0',
    '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\0', 'ž', 'Ÿ',
];

fn decode_single_byte(
    bytes: &[u8],
    charset: Charset,
    limit: DiagnosticLimit,
) -> Result<String, Malformed> {
    let mut out = Malformed::new(bytes.len(), limit);
    for b in bytes {
        let ch = match charset {
            Charset::Ascii if !b.is_ascii() => None,
            Charset::Windows1252 if (0x80..0xa0).contains(b) => {
                Some(CP1252[(b - 0x80) as usize]).filter(|&c| c != '\0')
            }
            _ => Some(char::from(*b)),
        };
        match ch {
            Some(c) => out.text.push(c),
            None => out.replace(std::slice::from_ref(b)),
        }
    }
    out.finish()
}
