//! javac's message templates, read at run time from the resource bundles of the JDK in
//! `JAVA_HOME`. Without them ravac prints message keys, as with `-XDrawDiagnostics`.

use crate::classformat::{self, Reader, Slot};
use crate::classpath::image::{self, Image};
use crate::hash::HashMap;
use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt::{Display, Write};
use std::sync::OnceLock;

const MODULE: &str = "jdk.compiler";
const COMPILER: &str = "com/sun/tools/javac/resources/compiler";
const LAUNCHER: &str = "com/sun/tools/javac/resources/javac";

/// One `ListResourceBundle` class: keys mapped to constant pool indices of their templates.
struct Bundle {
    pool: Vec<Slot<'static>>,
    entries: HashMap<&'static str, u16>,
}

impl Bundle {
    fn parse(bytes: &'static [u8]) -> crate::syntax::Result<Self> {
        let mut r = Reader(bytes);
        r.bytes(8)?;
        let pool = classformat::pool(&mut r)?;
        r.bytes(6)?;
        let interfaces = r.u2()?;
        r.bytes(usize::from(interfaces) * 2)?;
        for _ in 0..r.u2()? {
            r.bytes(6)?;
            r.skip_attributes()?;
        }
        for _ in 0..r.u2()? {
            r.bytes(2)?;
            let name = classformat::text(&pool, r.u2()?)?;
            r.bytes(2)?;
            for _ in 0..r.u2()? {
                let attribute = classformat::text(&pool, r.u2()?)?;
                let len = r.u4()? as usize;
                let body = r.bytes(len)?;
                if name == "getContents" && attribute == "Code" {
                    let mut code = Reader(body);
                    code.bytes(4)?;
                    let len = code.u4()? as usize;
                    return Self::contents(pool.clone(), code.bytes(len)?);
                }
            }
        }
        Err("no getContents method".into())
    }

    /// The `ldc` operands of `getContents`, which builds `{{key, value}, ...}` from string
    /// constants in order.
    fn contents(pool: Vec<Slot<'static>>, code: &[u8]) -> crate::syntax::Result<Self> {
        let mut strings = vec![];
        let mut i = 0;
        while i < code.len() {
            let (index, len) = match code[i] {
                0x12 => (code.get(i + 1).map(|&b| u16::from(b)), 2),
                0x13 => (
                    code.get(i + 1..i + 3)
                        .map(|b| u16::from_be_bytes([b[0], b[1]])),
                    3,
                ),
                0x02..=0x08 | 0x32 | 0x53 | 0x59 | 0xb0 => (None, 1),
                0x10 => (None, 2),
                0x11 | 0xbd => (None, 3),
                op => return Err(format!("unexpected opcode {op:#x} in getContents")),
            };
            if let Some(index) = index {
                strings.push(index);
            }
            i += len;
        }
        if strings.len() % 2 != 0 {
            return Err("odd number of strings in getContents".into());
        }
        let mut entries = HashMap::default();
        for pair in strings.chunks_exact(2) {
            let Some(Slot::String(key)) = pool.get(usize::from(pair[0])) else {
                return Err("key is not a string constant".into());
            };
            let Some(Slot::Utf(key)) = pool.get(usize::from(*key)) else {
                return Err("invalid key constant".into());
            };
            let key = std::str::from_utf8(key).map_err(|e| e.to_string())?;
            entries.entry(key).or_insert(pair[1]);
        }
        Ok(Self { pool, entries })
    }

    fn get(&self, key: &str) -> Option<Cow<'static, str>> {
        let index = *self.entries.get(key)?;
        let Some(Slot::String(utf)) = self.pool.get(usize::from(index)) else {
            return None;
        };
        classformat::text(&self.pool, *utf).ok()
    }
}

/// A bundle with its localized variants, most specific first, as `ResourceBundle` chains them.
struct Chain(Vec<Bundle>);

impl Chain {
    fn get(&self, key: &str) -> Option<Cow<'static, str>> {
        self.0.iter().find_map(|bundle| bundle.get(key))
    }
}

static VM_OPTIONS: OnceLock<Vec<String>> = OnceLock::new();
static COMPILER_BUNDLE: OnceLock<Option<Chain>> = OnceLock::new();
static LAUNCHER_BUNDLE: OnceLock<Option<Chain>> = OnceLock::new();

/// Records `-J` options; `-Duser.language` and friends select the locale like in the JVM.
pub fn configure(vm: &[OsString]) {
    let _ = VM_OPTIONS.set(
        vm.iter()
            .filter_map(|o| o.to_str())
            .filter(|o| o.starts_with("-Duser."))
            .map(str::to_owned)
            .collect(),
    );
}

fn image() -> Option<&'static Image> {
    static FOUND: OnceLock<bool> = OnceLock::new();
    let image = image::java_home()?;
    FOUND
        .get_or_init(|| {
            image
                .contains(MODULE, &format!("{COMPILER}.class"))
                .unwrap_or(false)
        })
        .then_some(image)
}

/// Whether the JDK has javac's messages. Plain diagnostics need them.
pub fn available() -> bool {
    image().is_some()
}

fn load(cell: &'static OnceLock<Option<Chain>>, name: &str) -> Option<&'static Chain> {
    static CANDIDATES: OnceLock<Vec<String>> = OnceLock::new();
    cell.get_or_init(|| {
        let image = image()?;
        let mut chain = vec![];
        for suffix in CANDIDATES.get_or_init(locale::candidates) {
            if let Ok(Some(bytes)) = image.read(MODULE, &format!("{name}_{suffix}.class"))
                && let Ok(bundle) = Bundle::parse(bytes.leak())
            {
                chain.push(bundle);
            }
        }
        let bytes = image.read(MODULE, &format!("{name}.class")).ok()??;
        chain.push(Bundle::parse(bytes.leak()).ok()?);
        Some(Chain(chain))
    })
    .as_ref()
}

/// `java.text.MessageFormat.format` with string arguments.
fn format(pattern: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(pattern.len() + 16 * args.len());
    let mut chars = pattern.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' if chars.peek() == Some(&'\'') => {
                chars.next();
                out.push('\'');
            }
            '\'' => quoted = !quoted,
            '{' if !quoted => {
                let mut spec = String::new();
                let mut depth = 1;
                for c in chars.by_ref() {
                    match c {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    spec.push(c);
                }
                let index = spec.split(',').next().unwrap_or_default().trim();
                match index.parse::<usize>().ok().and_then(|i| args.get(i)) {
                    Some(arg) => write!(out, "{arg}").unwrap(),
                    None => write!(out, "{{{index}}}").unwrap(),
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn raw(key: &str, args: &[&dyn Display]) -> String {
    let mut out = key.to_owned();
    for (i, arg) in args.iter().enumerate() {
        out.push_str(if i == 0 { ": " } else { ", " });
        write!(out, "{arg}").unwrap();
    }
    out
}

/// The template for `key` formatted with `args`, like javac's `JavacMessages.getLocalizedString`.
pub fn text(key: &str, args: &[&dyn Display]) -> String {
    match load(&COMPILER_BUNDLE, COMPILER).and_then(|chain| chain.get(key)) {
        Some(pattern) => format(&pattern, args),
        None => raw(key, args),
    }
}

/// Whether the user's JDK has a template for `key`.
pub fn exists(key: &str) -> bool {
    load(&COMPILER_BUNDLE, COMPILER).is_some_and(|chain| chain.get(key).is_some())
}

/// A message from javac's launcher bundle (`javac.properties`).
pub fn launcher(key: &str, args: &[&dyn Display]) -> String {
    match load(&LAUNCHER_BUNDLE, LAUNCHER).and_then(|chain| chain.get(key)) {
        Some(pattern) => format(&pattern, args),
        None => raw(key, args),
    }
}

/// javac's `BasicDiagnosticFormatter.formatMessage`: the first line of the text, then the
/// details indented by two spaces. Nested diagnostics are arguments formatted the same way.
pub fn message(key: &str, args: &[&dyn Display]) -> String {
    multiline(key, args, &[])
}

/// `message` followed by subdiagnostics, each indented four spaces past the details.
pub fn multiline(key: &str, args: &[&dyn Display], subdiagnostics: &[String]) -> String {
    let text = text(key, args);
    let lines = split(&text);
    let mut out = String::with_capacity(text.len() + 8);
    out.push_str(lines.first().copied().unwrap_or_default());
    let mut indentation = 0;
    if lines.len() > 1 {
        indentation += 2;
        for line in &lines[1..] {
            out.push('\n');
            indent(&mut out, line, indentation);
        }
    }
    indentation += 4;
    for sub in subdiagnostics {
        for line in split(sub) {
            out.push('\n');
            indent(&mut out, line, indentation);
        }
    }
    out
}

/// `String.split("\n")` without trailing empty lines, and at least one line.
fn split(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    while lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

fn indent(out: &mut String, line: &str, n: usize) {
    out.extend(std::iter::repeat_n(' ', n));
    out.push_str(line);
}

/// A diagnostic as javac's raw formatter prints it (`key: arg, arg`) when `raw`, else its text.
pub fn diagnostic(raw: bool, key: &str, args: &[&dyn Display]) -> String {
    if raw {
        self::raw(key, args)
    } else {
        message(key, args)
    }
}

/// `diagnostic` behind a kind prefix such as `Note: ` that the layout recognizes.
pub fn prefixed(raw: bool, prefix: &str, key: &str, args: &[&dyn Display]) -> String {
    if raw {
        self::raw(key, args)
    } else {
        format!("{prefix}{}", message(key, args))
    }
}

/// An unpositioned error: `- key: args` when `raw`, else `error: text`.
pub fn error_line(raw: bool, key: &str, args: &[&dyn Display]) -> String {
    if raw {
        format!("- {}", self::raw(key, args))
    } else {
        format!("error: {}", message(key, args))
    }
}

/// An unpositioned warning: `- key: args` when `raw`, else `warning: [category] text`.
pub fn warning_line(raw: bool, category: Option<&str>, key: &str, args: &[&dyn Display]) -> String {
    if raw {
        format!("- {}", self::raw(key, args))
    } else {
        crate::lint::warn(false, category, key, args)
    }
}

/// javac's usage hint after an invalid command line.
pub fn usage() -> String {
    launcher("javac.msg.usage", &[&"javac"])
}

/// A nested `compiler.misc` diagnostic as an argument: `(key: args)` when `raw`, else its text.
pub fn fragment(raw: bool, key: &str, args: &[&dyn Display]) -> String {
    if raw {
        format!("({})", self::raw(key, args))
    } else {
        message(key, args)
    }
}

/// javac's `KindName` argument: `kindname.class` when `raw`, else its localized name.
pub fn kind(raw: bool, name: &str) -> String {
    if raw {
        format!("kindname.{name}")
    } else {
        text(&format!("compiler.misc.kindname.{name}"), &[])
    }
}

/// `message` with the arguments inline: `msg!("compiler.err.cant.deref", ty)`.
macro_rules! msg {
    ($key:expr $(, $arg:expr)* $(,)?) => {
        $crate::messages::message($key, &[$(&$arg as &dyn ::std::fmt::Display),*])
    };
}

/// `diagnostic` with the arguments inline: `diag!(raw, "compiler.err.cant.deref", ty)`.
macro_rules! diag {
    ($raw:expr, $key:expr $(, $arg:expr)* $(,)?) => {
        $crate::messages::diagnostic($raw, $key, &[$(&$arg as &dyn ::std::fmt::Display),*])
    };
}
/// `fragment` with the arguments inline: `frag!(raw, "compiler.misc.type.req.class")`.
macro_rules! frag {
    ($raw:expr, $key:expr $(, $arg:expr)* $(,)?) => {
        $crate::messages::fragment($raw, $key, &[$(&$arg as &dyn ::std::fmt::Display),*])
    };
}
#[allow(unused_imports)]
pub(crate) use {diag, frag, msg};

mod locale {
    /// Bundle suffixes for the default locale, most specific first, as `ResourceBundle.Control`
    /// lists candidate locales.
    pub(super) fn candidates() -> Vec<String> {
        let (language, script, region) = default();
        let language = match language.as_str() {
            "" => return vec![],
            "iw" => "he".to_owned(),
            "ji" => "yi".to_owned(),
            "in" => "id".to_owned(),
            _ => language,
        };
        let mut script = script;
        let mut region = region;
        if language == "zh" {
            if script.is_empty() {
                script = match region.as_str() {
                    "TW" | "HK" | "MO" => "Hant",
                    "CN" | "SG" => "Hans",
                    _ => "",
                }
                .to_owned();
            } else if region.is_empty() {
                region = match script.as_str() {
                    "Hans" => "CN",
                    "Hant" => "TW",
                    _ => "",
                }
                .to_owned();
            }
        }
        let mut out = vec![];
        if !script.is_empty() {
            if !region.is_empty() {
                out.push(format!("{language}_{script}_{region}"));
            }
            out.push(format!("{language}_{script}"));
        }
        if !region.is_empty() {
            out.push(format!("{language}_{region}"));
        }
        out.push(language);
        out
    }

    /// The JVM's default locale: `user.language` and friends from `-J-D`, else the system's.
    fn default() -> (String, String, String) {
        let option = |name: &str| {
            super::VM_OPTIONS.get().and_then(|options| {
                options
                    .iter()
                    .rev()
                    .find_map(|o| o.strip_prefix(name)?.strip_prefix('='))
                    .map(str::to_owned)
            })
        };
        let (language, mut script, mut region) = match option("-Duser.language") {
            Some(language) => (language, String::new(), String::new()),
            None => system(),
        };
        if let Some(value) = option("-Duser.script") {
            script = value;
        }
        if let Some(value) = option("-Duser.country").or_else(|| option("-Duser.region")) {
            region = value;
        }
        (
            language.to_ascii_lowercase(),
            script,
            region.to_ascii_uppercase(),
        )
    }

    /// Splits `ll[-_]Ssss[-_]RR...` into language, script and region.
    fn parse(id: &str) -> (String, String, String) {
        let id = id.split(['.', '@']).next().unwrap_or_default();
        let mut parts = id.split(['_', '-']);
        let language = parts.next().unwrap_or_default().to_owned();
        let mut script = String::new();
        let mut region = String::new();
        for part in parts {
            if part.len() == 4 && script.is_empty() && region.is_empty() {
                script = part.to_owned();
            } else if region.is_empty() && (part.len() == 2 || part.len() == 3) {
                region = part.to_owned();
            }
        }
        (language, script, region)
    }

    #[cfg(target_os = "macos")]
    fn system() -> (String, String, String) {
        mac::preferred().map_or_else(|| posix(), |id| parse(&id))
    }

    #[cfg(not(target_os = "macos"))]
    fn system() -> (String, String, String) {
        posix()
    }

    /// `setlocale(LC_MESSAGES, "")`.
    fn posix() -> (String, String, String) {
        let value = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
            .unwrap_or_default();
        match value.as_str() {
            "" | "C" | "POSIX" => ("en".into(), String::new(), String::new()),
            _ if value.starts_with("C.") => ("en".into(), String::new(), String::new()),
            _ => parse(&value),
        }
    }

    /// The macOS language preferences, read from the global preferences file. Core Foundation
    /// would give the same answer but takes milliseconds to start.
    #[cfg(target_os = "macos")]
    mod mac {
        use std::path::PathBuf;

        /// The first preferred language with the region of the current locale when it names
        /// none, as the JDK's `getMacOSXLocale` builds it.
        pub(super) fn preferred() -> Option<String> {
            let user = std::env::var_os("HOME").map(|home| {
                PathBuf::from(home).join("Library/Preferences/.GlobalPreferences.plist")
            });
            let system = PathBuf::from("/Library/Preferences/.GlobalPreferences.plist");
            let files: Vec<Vec<u8>> = user
                .into_iter()
                .chain([system])
                .filter_map(|path| std::fs::read(path).ok())
                .collect();
            let lookup = |key: &str| {
                files
                    .iter()
                    .find_map(|bytes| Plist::new(bytes)?.string(key))
            };
            let mut language = lookup("AppleLanguages")?;
            let hyphen = language.find('-');
            if hyphen.is_none_or(|h| language.len() - h == 5)
                && let Some(locale) = lookup("AppleLocale")
                && let Some((_, region)) = locale.split('@').next()?.rsplit_once('_')
            {
                language.push('-');
                language.push_str(region);
            }
            Some(language)
        }

        /// A binary property list (`bplist00`).
        struct Plist<'a> {
            bytes: &'a [u8],
            offsets: &'a [u8],
            offset_size: usize,
            ref_size: usize,
            top: usize,
        }

        fn number(bytes: &[u8]) -> usize {
            bytes.iter().fold(0, |n, &b| n << 8 | usize::from(b))
        }

        impl<'a> Plist<'a> {
            fn new(bytes: &'a [u8]) -> Option<Self> {
                if !bytes.starts_with(b"bplist00") || bytes.len() < 40 {
                    return None;
                }
                let trailer = &bytes[bytes.len() - 32..];
                let offset_size = usize::from(trailer[6]);
                let ref_size = usize::from(trailer[7]);
                let count = number(&trailer[8..16]);
                let top = number(&trailer[16..24]);
                let table = number(&trailer[24..32]);
                let offsets =
                    bytes.get(table..table.checked_add(count.checked_mul(offset_size)?)?)?;
                Some(Self {
                    bytes,
                    offsets,
                    offset_size,
                    ref_size,
                    top,
                })
            }

            fn object(&self, index: usize) -> Option<usize> {
                let at = index.checked_mul(self.offset_size)?;
                Some(number(self.offsets.get(at..at + self.offset_size)?))
            }

            /// The marker, length and contents start of object `index`.
            fn header(&self, index: usize) -> Option<(u8, usize, usize)> {
                let at = self.object(index)?;
                let marker = *self.bytes.get(at)?;
                let mut len = usize::from(marker & 0xf);
                let mut start = at + 1;
                if len == 0xf && marker >> 4 != 0 {
                    let int = *self.bytes.get(start)?;
                    let size = 1usize << (int & 0xf);
                    len = number(self.bytes.get(start + 1..start + 1 + size)?);
                    start += 1 + size;
                }
                Some((marker >> 4, len, start))
            }

            fn text(&self, index: usize) -> Option<String> {
                let (kind, len, start) = self.header(index)?;
                match kind {
                    0x5 => {
                        Some(String::from_utf8_lossy(self.bytes.get(start..start + len)?).into())
                    }
                    0x6 => {
                        let units = self.bytes.get(start..start + 2 * len)?;
                        let units: Vec<u16> = units
                            .chunks_exact(2)
                            .map(|c| u16::from_be_bytes([c[0], c[1]]))
                            .collect();
                        Some(String::from_utf16_lossy(&units))
                    }
                    _ => None,
                }
            }

            fn reference(&self, at: usize) -> Option<usize> {
                Some(number(self.bytes.get(at..at + self.ref_size)?))
            }

            /// The top dictionary's value for `key`: a string or an array's first string.
            fn string(&self, key: &str) -> Option<String> {
                let (kind, len, start) = self.header(self.top)?;
                if kind != 0xd {
                    return None;
                }
                let value = (0..len).find_map(|i| {
                    let name = self.reference(start + i * self.ref_size)?;
                    (self.text(name)? == key)
                        .then(|| self.reference(start + (len + i) * self.ref_size))?
                })?;
                match self.header(value)? {
                    (0xa, n, first) if n > 0 => self.text(self.reference(first)?),
                    _ => self.text(value),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_format_quotes_and_arguments() {
        assert_eq!(format("a ''{0}'' b", &[&"x"]), "a 'x' b");
        assert_eq!(format("'{0}' {1}", &[&"x"]), "{0} {1}");
        assert_eq!(format("{0}{0}", &[&1]), "11");
    }

    #[test]
    fn details_are_indented() {
        assert_eq!(split("a\nb\n\n"), ["a", "b"]);
        assert_eq!(split("\n"), [""]);
    }
}
