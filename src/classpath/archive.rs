use super::Result;
use super::manifest::main_attributes;
use crate::hash::HashSet;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};
use std::{borrow::Cow, collections::HashMap, fs::File, hash::Hasher, io, path::Path};

// Accepts the archives javac accepts and words errors like the JDK. javac opens every class path
// JAR with `java.util.zip.ZipFile` for its manifest and reads classes through zipfs
// (`jdk.nio.zipfs.ZipFileSystem`). Both walk the central directory by its size, ignore unknown extra
// fields and CRC-32 values, and reject the archive for one encrypted or oddly compressed entry.
// JDK 21 means its later updates, which accept more than 21 GA. The compact directory stores names in
// one string and uses an open-addressed hash table. Positioned reads allow sharing across threads
// and forked children.
//
// Opening an archive scans the directory and retains only class packages. The first lookup builds
// names and entries. Most archives on a long classpath never receive a lookup.

const CENTRAL: usize = 46;
const LOCAL: usize = 30;
const END: usize = 22;
const CHUNK: usize = 1 << 16;
const IO: &str = "i/o error";
/// Marks a value stored in the zip64 extra field.
const MAGIC: u64 = 0xffff_ffff;
/// Largest manifest `JarFile` reads.
const MANIFEST: usize = 16_000_000;

/// Feature version of the JDK whose zip readers apply.
static JDK: AtomicU8 = AtomicU8::new(u8::MAX);

pub(crate) fn mimic(jdk: u8) {
    JDK.store(jdk, Ordering::Relaxed);
}

/// Whether the checks added after JDK 21 apply.
fn strict() -> bool {
    JDK.load(Ordering::Relaxed) >= 22
}

struct Member {
    /// Offset in `names`. The name ends at the next member's offset.
    name: u32,
    /// Uncompressed size, used only for capacity.
    size: u32,
    header: u64,
    compressed: u64,
    central: u64,
    deflated: bool,
}

pub(super) struct Archive {
    file: File,
    length: u64,
    target: u8,
    /// Directory accepted when opening the archive.
    end: End,
    /// Directories containing class files and applicable packages from versioned entries.
    packages: HashSet<Box<str>>,
    /// Whether the archive contains source files.
    sources: bool,
    pub(super) processor: bool,
    multi_release: bool,
    pub(super) class_path: Option<String>,
    /// Why zipfs rejects an archive that `ZipFile` reads. javac fails on it only after every class
    /// path archive has passed `ZipFile`.
    pub(super) unusable: Option<String>,
    /// Why `java.util.jar.Manifest` rejects the manifest read for the class path.
    pub(super) manifest_error: Option<String>,
    directory: OnceLock<Directory>,
}

fn invalid(detail: &str) -> String {
    format!("invalid CEN header ({detail})")
}

/// What javac prints for an exception from `JarFile`: the message without the class.
pub(super) fn message(exception: String) -> String {
    match exception.split_once(": ") {
        Some((class, message)) if class.starts_with("java.") => message.to_owned(),
        _ => exception,
    }
}

/// Inflates like zipfs: the stream decides where the data ends, and bytes after it are ignored.
fn inflate(raw: &[u8], hint: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(hint);
    let mut inflater = flate2::Decompress::new(false);
    loop {
        let consumed = inflater.total_in() as usize;
        let status = inflater
            .decompress_vec(&raw[consumed..], &mut out, flate2::FlushDecompress::Finish)
            .map_err(|e| {
                let detail = e.message().unwrap_or("invalid data");
                format!("java.util.zip.ZipException: {detail}")
            })?;
        if status == flate2::Status::StreamEnd {
            return Ok(out);
        }
        if out.len() < out.capacity() && inflater.total_in() as usize == raw.len() {
            return Err("java.io.EOFException: Unexpected end of ZLIB input stream".into());
        }
        out.reserve(out.len().max(1 << 10));
    }
}

/// Reads until `bytes` is full or the file ends.
fn read_at(file: &File, bytes: &mut [u8], mut offset: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < bytes.len() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut bytes[done..], offset);
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, &mut bytes[done..], offset);
        match n {
            Ok(0) => break,
            Ok(n) => {
                done += n;
                offset += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

fn read_exact_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    if read_at(file, bytes, offset)? < bytes.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn slot(name: &str, mask: usize) -> usize {
    let mut hasher = crate::hash::FxHasher::default();
    hasher.write(name.as_bytes());
    // `FxHasher` carries nothing down from a word's high bytes. Names that differ only there would
    // share slots.
    let hash = hasher.finish();
    let mixed = (hash ^ hash >> 32).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed >> 32) as usize & mask
}

/// Searches backwards for a signature between `floor` and `start`. Start with a small window
/// because the end record is usually at EOF.
struct Backward<'a> {
    file: &'a File,
    buffer: Vec<u8>,
    start: u64,
    len: usize,
    window: usize,
    floor: u64,
}

impl<'a> Backward<'a> {
    fn new(file: &'a File, end: u64, floor: u64) -> Self {
        Self {
            file,
            buffer: vec![],
            start: end,
            len: 0,
            window: 1 << 10,
            floor,
        }
    }

    fn next(&mut self, magic: &[u8; 4]) -> io::Result<Option<u64>> {
        loop {
            if let Some(i) = self.buffer[..self.len].windows(4).rposition(|w| w == magic) {
                self.len = i;
                return Ok(Some(self.start + i as u64));
            }
            if self.start <= self.floor {
                return Ok(None);
            }
            let end = self.start + self.len.min(3) as u64;
            let start = end.saturating_sub(self.window as u64).max(self.floor);
            self.window = CHUNK;
            self.buffer.resize((end - start) as usize, 0);
            read_exact_at(self.file, &mut self.buffer, start)?;
            self.start = start;
            self.len = self.buffer.len();
        }
    }

    /// Fills `bytes` from `position`, using the buffer when it holds them. Returns false if the
    /// file is too short.
    fn peek(&self, position: u64, bytes: &mut [u8]) -> bool {
        let buffered = position
            .checked_sub(self.start)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| self.buffer.get(i..i.checked_add(bytes.len())?));
        match buffered {
            Some(buffered) => bytes.copy_from_slice(buffered),
            None => return read_exact_at(self.file, bytes, position).is_ok(),
        }
        true
    }
}

/// Central directory named by the end record.
#[derive(Default)]
struct End {
    directory: u64,
    length: u64,
    /// Position of the first local header, nonzero after a prefix.
    shift: u64,
    /// Whether the end record's comment ends the file, which zipfs requires.
    exact: bool,
}

/// End record as `ZipFile.Source.findEND` and `initCEN` accept it.
fn find_end(file: &File, length: u64) -> Result<End> {
    if length == 0 {
        return Err("zip file is empty".into());
    }
    // A comment has at most 65535 bytes.
    let floor = length.saturating_sub(END as u64 + 0xffff);
    let mut candidates = Backward::new(file, length, floor);
    let mut eocd = [0; END];
    let signed = |position: u64, signature: &[u8; 4]| {
        let mut found = [0; 4];
        read_exact_at(file, &mut found, position).is_ok() && found == *signature
    };
    let (mut position, exact) = loop {
        let Some(position) = candidates.next(b"PK\x05\x06").map_err(|_| IO)? else {
            return Err("zip END header not found".into());
        };
        if !candidates.peek(position, &mut eocd) {
            continue;
        }
        let after = position + END as u64 + u64::from(u16_at(&eocd, 20));
        if after == length {
            break (position, true);
        }
        // Otherwise the directory and the first entry must be where the record says.
        let directory = position.checked_sub(u64::from(u32_at(&eocd, 12)));
        let first = directory.and_then(|at| at.checked_sub(u64::from(u32_at(&eocd, 16))));
        if let (Some(directory), Some(first)) = (directory, first)
            && signed(directory, b"PK\x01\x02")
            && signed(first, b"PK\x03\x04")
        {
            if after > length {
                return Err("java.io.EOFException".into());
            }
            break (position, false);
        }
    };
    // Entry count, directory size and directory offset.
    let mut fields = [
        u64::from(u16_at(&eocd, 10)),
        u64::from(u32_at(&eocd, 12)),
        u64::from(u32_at(&eocd, 16)),
    ];
    let (mut locator, mut record) = ([0; 20], [0; 56]);
    if position >= 20
        && candidates.peek(position - 20, &mut locator)
        && locator[..4] == *b"PK\x06\x07"
        && candidates.peek(u64_at(&locator, 8), &mut record)
        && record[..4] == *b"PK\x06\x06"
    {
        let wide = [32, 40, 48].map(|i| u64_at(&record, i));
        let magic = [0xffff, MAGIC, MAGIC];
        if (0..3).all(|i| wide[i] == fields[i] || fields[i] == magic[i]) {
            fields = wide;
            position = u64_at(&locator, 8);
        }
    }
    let [count, size, offset] = fields;
    if position == 0 {
        return Ok(End {
            exact,
            ..End::default()
        });
    }
    // A zip64 size the JDK reads as negative.
    if size > i64::MAX as u64 {
        return Err(if strict() {
            "invalid END header (total entries count too large)".into()
        } else {
            invalid("bad header size")
        });
    }
    if size > position {
        return Err("invalid END header (bad central directory size)".into());
    }
    let directory = position - size;
    // The JDK subtracts a negative zip64 offset.
    if offset > directory && offset <= i64::MAX as u64 {
        return Err("invalid END header (bad central directory offset)".into());
    }
    if strict() && count > size / CENTRAL as u64 {
        return Err("invalid END header (total entries count too large)".into());
    }
    Ok(End {
        directory,
        length: size,
        shift: directory.wrapping_sub(offset),
        exact,
    })
}

fn take<'a>(bytes: &'a [u8], at: &mut usize, n: usize) -> Option<&'a [u8]> {
    let taken = bytes.get(*at..at.checked_add(n)?)?;
    *at += n;
    Some(taken)
}

/// Whether a name is ASCII, and whether a path element starts with `/` or `.`: a leading or
/// repeated slash, or possibly a `.` or `..` element. Eight bytes at a time, since every name
/// passes through here.
fn inspect(name: &[u8]) -> (bool, bool) {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = ONES * 0x80;
    let (mut all, mut irregular) = (0, false);
    // The previous byte xored with `/`. A name starts as if after a slash.
    let mut before = 0;
    let mut check = |word: u64| {
        all |= word;
        let slash = word ^ (ONES * 0x2f);
        // A zero byte for `/` or `.` (0x2e) after `/`.
        let start = (slash & !ONES) | (slash << 8) | before;
        irregular |= start.wrapping_sub(ONES) & !start & HIGH != 0;
        before = slash >> 56;
    };
    let mut words = name.chunks_exact(8);
    words.by_ref().for_each(|word| check(u64_at(word, 0)));
    let rest = words.remainder();
    if !rest.is_empty() {
        let mut last = [b' '; 8];
        last[..rest.len()].copy_from_slice(rest);
        check(u64::from_le_bytes(last));
    }
    (all & HIGH == 0, irregular)
}

fn elements(name: &str) -> impl Iterator<Item = &str> + Clone {
    name.split('/').filter(|element| !element.is_empty())
}

/// Name without the leading and repeated slashes zipfs ignores. Returns `None` for a `.` or `..`
/// element.
fn normalized(name: &str) -> Option<Cow<'_, str>> {
    if elements(name).any(|element| matches!(element, "." | "..")) {
        return None;
    }
    if !name.starts_with('/') && !name.contains("//") {
        return Some(name.into());
    }
    let mut joined = elements(name).collect::<Vec<_>>().join("/");
    if name.ends_with('/') && !joined.is_empty() {
        joined.push('/');
    }
    Some(joined.into())
}

/// Central directory entry checked like `ZipFile.Source.checkAndAddEntry` and read like zipfs.
struct Entry<'a> {
    name: Cow<'a, str>,
    /// Whether the name has a `.` or `..` element.
    dots: bool,
    deflated: bool,
    compressed: u64,
    size: u64,
    header: u64,
    stamp: Option<u32>,
    end: usize,
}

impl<'a> Entry<'a> {
    /// `position` is the entry's offset in the directory.
    fn parse(bytes: &'a [u8], at: usize, position: u64) -> Result<Self> {
        let size = || invalid("bad header size");
        let fixed = bytes.get(at..at + CENTRAL).ok_or_else(size)?;
        if fixed[..4] != *b"PK\x01\x02" {
            return Err(invalid("bad signature"));
        }
        if u16_at(fixed, 8) & 1 != 0 {
            return Err(invalid("encrypted entry"));
        }
        let method = u16_at(fixed, 10);
        if !matches!(method, 0 | 8) {
            return Err(invalid(&format!("bad compression method: {method}")));
        }
        let mut end = at + CENTRAL;
        let [name, extra, comment] =
            [28, 30, 32].map(|i| take(bytes, &mut end, usize::from(u16_at(fixed, i))));
        let strict = strict();
        if strict && (extra.is_none() || comment.is_none()) {
            return Err(size());
        }
        // JDK 21 checks each part when it reaches it, with the end record after the directory.
        let name = name.ok_or_else(size)?;
        let extra = extra.ok_or_else(|| {
            String::from("Invalid CEN header (extra data field size too long)")
        })?;
        let past = (end + usize::from(u16_at(fixed, 32))).saturating_sub(bytes.len());
        let comment = match comment {
            Some(comment) => comment,
            None if past <= END && std::str::from_utf8(name).is_ok() => return Err(size()),
            None => return Err(invalid("bad entry name or comment")),
        };
        if strict && end - at > 0xffff {
            return Err(size());
        }
        let mut entry = Entry {
            name: Cow::Borrowed(""),
            dots: false,
            deflated: method == 8,
            compressed: u64::from(u32_at(fixed, 20)),
            size: u64::from(u32_at(fixed, 24)),
            header: u64::from(u32_at(fixed, 42)),
            stamp: None,
            end,
        };
        let disk = u16_at(fixed, 34);
        if !extra.is_empty() {
            entry.extra(extra, disk, position)?;
        } else if strict
            && (disk == u16::MAX || [entry.size, entry.compressed, entry.header].contains(&MAGIC))
        {
            return Err("Invalid CEN header (invalid zip64 extra len size)".into());
        }
        // Both readers decode names and comments as UTF-8, whatever flag 11 says.
        let (ascii, irregular) = inspect(name);
        let text = if ascii {
            // SAFETY: ASCII is UTF-8.
            Ok(unsafe { std::str::from_utf8_unchecked(name) })
        } else {
            std::str::from_utf8(name)
        };
        let (Ok(text), Ok(_)) = (text, std::str::from_utf8(comment)) else {
            return Err(invalid("bad entry name or comment"));
        };
        entry.name = Cow::Borrowed(text);
        if irregular {
            match normalized(text) {
                Some(name) => entry.name = name,
                None => entry.dots = true,
            }
        }
        Ok(entry)
    }

    /// Extra fields checked like `ZipFile.Source.checkExtraFields` and read like zipfs. Unknown
    /// fields are skipped.
    fn extra(&mut self, extra: &[u8], disk: u16, position: u64) -> Result<()> {
        let strict = strict();
        let size = || String::from("Invalid CEN header (invalid zip64 extra data field size)");
        // Every zip64 block is checked against the header. The first one supplies the values.
        let magic = [self.size, self.compressed, self.header].map(|value| value == MAGIC);
        let wide = magic.iter().filter(|magic| **magic).count();
        let mut first = true;
        let mut at = 0;
        while at + 4 <= extra.len() {
            let (tag, len) = (u16_at(extra, at), usize::from(u16_at(extra, at + 2)));
            at += 4;
            let Some(data) = take(extra, &mut at, len) else {
                return Err(format!(
                    "Invalid CEN header (invalid extra data field size for tag: 0x{tag:04x} at {position})"
                ));
            };
            match tag {
                0x0001 => {
                    let stored = [&mut self.size, &mut self.compressed, &mut self.header];
                    let valid = if strict {
                        len == 8 * wide + if disk == u16::MAX { 4 } else { 0 }
                    } else {
                        matches!(len, 8 | 16 | 24 | 28) || len == 0 && wide == 0
                    };
                    if !valid {
                        return Err(size());
                    }
                    let mut values = data.chunks_exact(8).map(|value| u64_at(value, 0));
                    let offset = if strict { "LOC OFFSET" } else { "LOC offset" };
                    let names = ["size", "compressed size", offset];
                    for ((value, magic), what) in stored.into_iter().zip(magic).zip(names) {
                        if magic && let Some(wide) = values.next() {
                            if wide > i64::MAX as u64 {
                                return Err(format!("Invalid zip64 extra block {what} value"));
                            }
                            if first {
                                *value = wide;
                            }
                        }
                    }
                    first = false;
                }
                // Extended timestamp: flags, then the modification time if bit 0 is set.
                0x5455 if len >= 5 && (data[0] & 1 != 0 || len == 5) => {
                    self.stamp.get_or_insert(u32_at(data, 1));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Directory {
    names: String,
    members: Vec<Member>,
    /// Index in `members` plus one, or zero for an empty slot.
    table: Box<[u32]>,
    versions: HashMap<Box<str>, (i32, usize)>,
}

/// Directory data needed when opening the archive.
#[derive(Default)]
struct Summary {
    packages: HashSet<Box<str>>,
    /// Packages with classes under `META-INF/versions/`, applicable only in multi-release archives.
    versioned: HashSet<Box<str>>,
    sources: bool,
    processor: bool,
    /// Whether the archive contains entries under `META-INF/versions/`.
    any_versioned: bool,
    manifest: Option<(Member, usize)>,
    /// Why zipfs rejects the directory.
    unusable: Option<String>,
    /// The manifest `JarFile` finds: the name matches in any case.
    jar_manifest: Option<(Member, usize)>,
}

fn versioned(path: &str, target: u8) -> Option<(i32, &str)> {
    let (version, name) = path.strip_prefix("META-INF/versions/")?.split_once('/')?;
    let version = version.parse::<i32>().ok()?;
    (version <= i32::from(target) && (name.ends_with(".class") || name.ends_with(".java")))
        .then_some((version, name))
}

fn parent(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |(parent, _)| parent)
}

impl Summary {
    fn add(&mut self, name: &str, member: &Member, target: u8) {
        if name.ends_with(".class") {
            let package = parent(name);
            if !self.packages.contains(package) {
                self.packages.insert(package.into());
            }
        } else if name.ends_with(".java") {
            self.sources = true;
        } else if name == super::class_path::PROCESSOR {
            self.processor = true;
        } else if name.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            // Duplicate names take the last entry's data, as in the table.
            if name == "META-INF/MANIFEST.MF" {
                self.manifest = Some((Member { ..*member }, name.len()));
            }
            self.jar_manifest = Some((Member { ..*member }, name.len()));
        }
        if name.starts_with("META-INF/versions/") {
            self.any_versioned = true;
            if let Some((_, name)) = versioned(name, target)
                && name.ends_with(".class")
                && !self.versioned.contains(parent(name))
            {
                self.versioned.insert(parent(name).into());
            }
        }
    }
}

/// Central directory, read in one go or in chunks.
struct Central<'a> {
    file: &'a File,
    buffer: Vec<u8>,
    /// File offsets of the start of `buffer`, the next read and the directory's end.
    base: u64,
    next: u64,
    end: u64,
}

impl<'a> Central<'a> {
    fn new(file: &'a File, end: &End, whole: bool) -> io::Result<Self> {
        let mut central = Self {
            file,
            buffer: vec![],
            base: end.directory,
            next: end.directory,
            end: end.directory + end.length,
        };
        if whole {
            let length = usize::try_from(end.length).map_err(|_| io::ErrorKind::OutOfMemory)?;
            central.buffer = vec![0; length];
            read_exact_at(file, &mut central.buffer, end.directory)?;
            central.next = central.end;
        }
        Ok(central)
    }

    /// Buffers the entire record at `at` if the directory is long enough. Returns its new
    /// position.
    fn fill(&mut self, mut at: usize) -> io::Result<usize> {
        loop {
            let have = self.buffer.len() - at;
            let need = match self.buffer.get(at..at + CENTRAL) {
                Some(fixed) => {
                    CENTRAL
                        + [28, 30, 32]
                            .iter()
                            .map(|&i| usize::from(u16_at(fixed, i)))
                            .sum::<usize>()
                }
                None => CENTRAL,
            };
            let left = self.end - self.next;
            if have >= need || left == 0 {
                return Ok(at);
            }
            self.buffer.drain(..at);
            self.base += at as u64;
            at = 0;
            let more = left.min(need.max(CHUNK) as u64) as usize;
            self.buffer.resize(have + more, 0);
            read_exact_at(self.file, &mut self.buffer[have..], self.next)?;
            self.next += more as u64;
        }
    }
}

impl Archive {
    pub(super) fn open(path: &Path, target: u8) -> Result<Self> {
        let archive = Self::open_with(path, target, false)?;
        match archive.unusable {
            Some(error) => Err(error),
            None => Ok(archive),
        }
    }

    /// Also reads the manifest's `Class-Path`.
    pub(super) fn open_class_path(path: &Path, target: u8) -> Result<Self> {
        Self::open_with(path, target, true)
    }

    fn open_with(path: &Path, target: u8, class_path: bool) -> Result<Self> {
        // Worded like `java.io.FileNotFoundException`.
        let file = File::open(path).map_err(|e| {
            let text = e.to_string();
            let reason = text.split(" (os error").next().unwrap_or_default();
            format!("{} ({reason})", path.display())
        })?;
        let length = file.metadata().map_err(|_| IO)?.len();
        let found = find_end(&file, length)?;
        let (summary, _) = Self::scan(&file, &found, target, false)?;
        let Summary {
            mut packages,
            versioned,
            sources,
            processor,
            any_versioned,
            manifest,
            unusable,
            jar_manifest,
        } = summary;
        let end = (!found.exact).then(|| "zip END header not found".to_owned());
        let mut archive = Self {
            file,
            length,
            target,
            end: found,
            packages: HashSet::default(),
            sources,
            processor,
            multi_release: false,
            class_path: None,
            unusable: end.or(unusable),
            manifest_error: None,
            directory: OnceLock::new(),
        };
        let attributes = |bytes: &[u8]| main_attributes(bytes, ["Class-Path", "Multi-Release"]);
        let read = |archive: &Self, (member, name): &(Member, usize)| {
            archive.read_member(member, *name, class_path).map_err(message)
        };
        // The `Multi-Release` value, if the class path manifest is the one zipfs reads.
        let mut multi_release = None;
        if class_path && let Some(found) = &jar_manifest {
            let size = found.0.size as usize;
            if size > MANIFEST {
                return Err(format!(
                    "Unsupported size: {size} for JarEntry META-INF/MANIFEST.MF. Allowed max size: \
                     {MANIFEST} bytes. You can use the jdk.jar.maxSignatureFileSize system property \
                     to increase the default value."
                ));
            }
            let bytes = read(&archive, found)?;
            // `JarFile` trusts the directory's size only when it is small.
            let length = if size <= 0xffff {
                bytes.len().min(size)
            } else {
                bytes.len()
            };
            if length != size {
                return Err(format!("Expected:{size}, read:{length}"));
            }
            let listed = &bytes[..length];
            let same = listed.len() == bytes.len()
                && manifest.as_ref().is_some_and(|m| m.0.central == found.0.central);
            match attributes(listed) {
                Ok([class_path, value]) => {
                    archive.class_path = class_path;
                    multi_release = same.then_some(value);
                }
                Err(error) => {
                    archive.manifest_error = Some(error);
                    multi_release = same.then_some(None);
                }
            }
        }
        // Without a class path, the manifest matters only if the archive contains versioned
        // entries.
        if target != 0 && any_versioned {
            let value = match (multi_release, &manifest) {
                (Some(value), _) => value,
                (None, Some(found)) => {
                    let [_, value] = attributes(&read(&archive, found)?).unwrap_or_default();
                    value
                }
                (None, None) => None,
            };
            if value.is_some_and(|value| value.eq_ignore_ascii_case("true")) {
                archive.multi_release = true;
                packages.extend(versioned);
            }
        }
        archive.packages = packages;
        Ok(archive)
    }

    fn add_versions(&self, directory: &mut Directory) {
        if !self.multi_release {
            return;
        }
        let mut versions = HashMap::default();
        for index in 0..directory.members.len() {
            let path = Self::name_in(&directory.names, &directory.members, index);
            if let Some((version, name)) = versioned(path, self.target) {
                let slot = versions
                    .entry(Box::<str>::from(name))
                    .or_insert((version, index));
                if version > slot.0 {
                    *slot = (version, index);
                }
            }
        }
        directory.versions = versions;
    }

    /// Names and entries reread from the directory accepted at open time. An archive that has since
    /// changed appears empty.
    fn directory(&self) -> &Directory {
        self.directory.get_or_init(|| {
            let scanned = Self::scan(&self.file, &self.end, 0, true);
            let mut directory = scanned.ok().and_then(|s| s.1).unwrap_or_default();
            if directory.table.is_empty() {
                directory.table = vec![0; 8].into_boxed_slice();
            }
            self.add_versions(&mut directory);
            directory
        })
    }

    /// Scans the central directory by its size, as the JDK does. The end record's entry count
    /// wraps at 65536.
    fn scan(
        file: &File,
        end: &End,
        target: u8,
        keep: bool,
    ) -> Result<(Summary, Option<Directory>)> {
        let mut central = Central::new(file, end, keep).map_err(|_| IO)?;
        let mut summary = Summary::default();
        let mut directory = keep.then(|| {
            let (count, name_bytes) = Self::measure(&central.buffer);
            Directory {
                names: String::with_capacity(name_bytes),
                members: Vec::with_capacity(count),
                table: vec![0u32; (count * 2).next_power_of_two().max(8)].into_boxed_slice(),
                versions: HashMap::default(),
            }
        });
        let mut at = 0;
        let mut name_bytes = 0usize;
        let mut dots = None;
        loop {
            at = central.fill(at).map_err(|_| IO)?;
            if at == central.buffer.len() {
                break;
            }
            let position = central.base - end.directory + at as u64;
            let entry = Entry::parse(&central.buffer, at, position)?;
            let member = Member {
                name: 0,
                size: u32::try_from(entry.size).unwrap_or(u32::MAX),
                header: entry.header.wrapping_add(end.shift),
                compressed: entry.compressed,
                central: central.base + at as u64,
                deflated: entry.deflated,
            };
            at = entry.end;
            let name = &*entry.name;
            // zipfs reports this once `ZipFile` has accepted every entry.
            if entry.dots && dots.is_none() {
                let name = elements(name).collect::<Vec<_>>().join("/");
                dots = Some(format!(
                    "ZIP file can't be opened as a file system because entry \"/{name}\" has a '.' or '..' element in its name"
                ));
            }
            summary.add(name, &member, target);
            name_bytes += name.len();
            let Some(Directory {
                names,
                members,
                table,
                ..
            }) = &mut directory
            else {
                continue;
            };
            let member = Member {
                name: u32::try_from(names.len()).map_err(|_| IO)?,
                ..member
            };
            let mask = table.len() - 1;
            let mut i = slot(name, mask);
            // A duplicate name keeps its position and takes the latest data, as in zipfs.
            loop {
                match table[i] {
                    0 => {
                        names.push_str(name);
                        members.push(member);
                        table[i] = members.len() as u32;
                        break;
                    }
                    n if Self::name_in(names, members, n as usize - 1) == name => {
                        let old = &mut members[n as usize - 1];
                        *old = Member {
                            name: old.name,
                            ..member
                        };
                        break;
                    }
                    _ => i = (i + 1) & mask,
                }
            }
        }
        summary.unusable = dots;
        match &directory {
            Some(directory) => drop(u32::try_from(directory.names.len()).map_err(|_| IO)?),
            // Names must fit in `u32`. Let the table count only distinct names.
            None if u32::try_from(name_bytes).is_err() => {
                return Self::scan(file, end, target, true);
            }
            None => {}
        }
        Ok((summary, directory))
    }

    /// Entry count and name lengths from the directory, used to allocate space up front.
    fn measure(central: &[u8]) -> (usize, usize) {
        let (mut at, mut count, mut total) = (0, 0, 0);
        while let Some(fixed) = central.get(at..at + CENTRAL) {
            let [name, extra, comment] = [28, 30, 32].map(|i| usize::from(u16_at(fixed, i)));
            count += 1;
            total += name;
            at += CENTRAL + name + extra + comment;
        }
        (count, total)
    }

    fn name_in<'a>(names: &'a str, members: &[Member], index: usize) -> &'a str {
        let end = members
            .get(index + 1)
            .map_or(names.len(), |m| m.name as usize);
        &names[members[index].name as usize..end]
    }

    pub(super) fn len(&self) -> usize {
        self.directory().members.len()
    }

    pub(super) fn name_for_index(&self, index: usize) -> Option<&str> {
        let Directory { names, members, .. } = self.directory();
        (index < members.len()).then(|| Self::name_in(names, members, index))
    }

    pub(super) fn index_for_name(&self, name: &str) -> Option<usize> {
        let Directory {
            names,
            members,
            table,
            ..
        } = self.directory();
        let mask = table.len() - 1;
        let mut i = slot(name, mask);
        loop {
            match table[i] {
                0 => return None,
                n if Self::name_in(names, members, n as usize - 1) == name => {
                    return Some(n as usize - 1);
                }
                _ => i = (i + 1) & mask,
            }
        }
    }

    pub(super) fn index(&self, name: &str) -> Option<usize> {
        let versions = &self.directory().versions;
        versions
            .get(name)
            .map(|v| v.1)
            .or_else(|| self.index_for_name(name))
    }

    /// zipfs prepends siblings in central directory order. A versioned
    /// replacement keeps its base position. New aliases are prepended in
    /// ascending version order, walking each version's siblings in reverse.
    pub(super) fn listed_before(&self, a: &str, b: &str) -> bool {
        match (self.index_for_name(a), self.index_for_name(b)) {
            (Some(i), Some(j)) => i > j,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (None, None) => {
                let versions = &self.directory().versions;
                let order = |name| versions.get(name).map(|&(v, i)| (v, std::cmp::Reverse(i)));
                order(a) > order(b)
            }
        }
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        let Directory {
            names,
            members,
            versions,
            ..
        } = self.directory();
        (0..members.len())
            .map(|i| Self::name_in(names, members, i))
            .chain(versions.keys().map(AsRef::as_ref))
    }

    /// Directories containing class files, including applicable versioned class packages for
    /// multi-release archives.
    pub(super) fn packages(&self) -> impl Iterator<Item = &str> {
        self.packages.iter().map(AsRef::as_ref)
    }

    pub(super) fn has_sources(&self) -> bool {
        self.sources
    }

    /// Fills `bytes` from the local header up to EOF and returns the member and its data offset in
    /// `bytes`.
    fn locate(&self, index: usize, bytes: &mut Vec<u8>) -> Result<(&Member, usize)> {
        let member = self
            .directory()
            .members
            .get(index)
            .ok_or("specified file not found in archive")?;
        let start = self.locate_member(member, bytes, false)?;
        Ok((member, start))
    }

    /// Trusts the local header's lengths. zipfs checks its signature since JDK 22, `JarFile`
    /// (`jar_file`) always. Errors are worded as javac prints the exception.
    fn locate_member(&self, member: &Member, bytes: &mut Vec<u8>, jar_file: bool) -> Result<usize> {
        let n = read_at(&self.file, bytes, member.header).map_err(|_| IO)?;
        if n < LOCAL {
            if jar_file {
                return Err("java.io.EOFException".into());
            }
            let loc = if strict() { "LOC" } else { "loc" };
            let position = member.header;
            return Err(format!(
                "java.util.zip.ZipException: invalid {loc} {position} for entry reading"
            ));
        }
        bytes.truncate(n);
        if (jar_file || strict()) && bytes[..4] != *b"PK\x03\x04" {
            let reader = if jar_file { "ZipFile " } else { "" };
            return Err(format!(
                "java.util.zip.ZipException: {reader}invalid LOC header (bad signature)"
            ));
        }
        Ok(LOCAL + usize::from(u16_at(bytes, 26)) + usize::from(u16_at(bytes, 28)))
    }

    pub(super) fn readable(&self, index: usize) -> bool {
        self.locate(index, &mut vec![0; LOCAL]).is_ok()
    }

    /// Entry contents as zipfs reads them: the compressed size comes from the central directory
    /// and the CRC-32 is not checked.
    pub(super) fn read(&self, index: usize) -> Result<Vec<u8>> {
        let member = self
            .directory()
            .members
            .get(index)
            .ok_or("specified file not found in archive")?;
        let name = self.name_for_index(index).unwrap_or_default().len();
        self.read_member(member, name, false)
    }

    fn read_member(&self, member: &Member, name: usize, jar_file: bool) -> Result<Vec<u8>> {
        // Read the local header and data together when the local extra field is small.
        let local = LOCAL + name + 64;
        let available = self.length.saturating_sub(member.header);
        let guess = usize::try_from(
            member
                .compressed
                .saturating_add(local as u64)
                .min(available),
        )
        .map_err(|_| IO)?;
        let mut raw = vec![0; guess.max(LOCAL)];
        let start = self.locate_member(member, &mut raw, jar_file)?;
        let compressed = member
            .compressed
            .min(available.saturating_sub(start as u64));
        let end = start + usize::try_from(compressed).map_err(|_| IO)?;
        if raw.len() < end {
            let have = raw.len();
            raw.resize(end, 0);
            let n = read_at(&self.file, &mut raw[have..], member.header + have as u64)
                .map_err(|e| e.to_string())?;
            raw.truncate(have + n);
        }
        let raw = raw.get(start..end).unwrap_or_default();
        if !member.deflated {
            return Ok(raw.to_vec());
        }
        let hint = usize::try_from(member.size)
            .unwrap_or(usize::MAX)
            .min(raw.len().saturating_mul(1032).saturating_add(64));
        inflate(raw, hint)
    }

    /// Directory modification time in Unix seconds from the extended timestamp, plus DOS date and
    /// time.
    pub(super) fn modified(&self, index: usize) -> Result<(Option<u32>, u16, u16)> {
        let (member, _) = self.locate(index, &mut vec![0; LOCAL])?;
        let mut header = vec![0; CENTRAL];
        read_exact_at(&self.file, &mut header, member.central).map_err(|_| IO)?;
        let variable: usize = [28, 30, 32]
            .map(|i| usize::from(u16_at(&header, i)))
            .iter()
            .sum();
        header.resize(CENTRAL + variable, 0);
        read_exact_at(&self.file, &mut header, member.central).map_err(|_| IO)?;
        let entry = Entry::parse(&header, 0, 0)?;
        Ok((entry.stamp, u16_at(&header, 14), u16_at(&header, 12)))
    }
}

#[cfg(test)]
mod tests {
    use super::{Archive, CENTRAL, Entry, inspect, normalized, slot};
    use std::collections::BTreeSet;
    use std::io::{Cursor, Read, Write};
    use std::path::{Path, PathBuf};
    use zip::{CompressionMethod, DateTime, ZipWriter, write::SimpleFileOptions};

    /// Compares names, packages, lookup, contents and modification times with the zip crate for an
    /// archive both accept.
    fn compare(path: &Path) -> usize {
        let at = path.display();
        let mut theirs = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        let ours = Archive::open(path, 0).unwrap();
        let names: Vec<_> = theirs
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        // Opening supplies the packages without loading the full directory into memory.
        assert!(ours.directory.get().is_none(), "{at}");
        let packages: BTreeSet<&str> = names
            .iter()
            .filter(|name| name.ends_with(".class"))
            .map(|name| name.rsplit_once('/').map_or("", |n| n.0))
            .collect();
        assert_eq!(packages, ours.packages().collect(), "{at}");
        let sources = names.iter().any(|name| name.ends_with(".java"));
        assert_eq!(sources, ours.has_sources(), "{at}");
        assert_eq!(names, ours.names().collect::<Vec<_>>(), "{at}");
        for (i, name) in names.iter().enumerate() {
            assert_eq!(
                theirs.index_for_name(name),
                ours.index_for_name(name),
                "{at} {name}"
            );
            let expected = theirs
                .by_index(i)
                .map_err(|e| e.to_string())
                .and_then(|mut file| {
                    let mut bytes = vec![];
                    file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
                    Ok(bytes)
                });
            let actual = ours.read(i);
            if expected != actual {
                let (expected, actual) = (expected.map(|b| b.len()), actual.map(|b| b.len()));
                panic!("{at} {name}: {expected:?} != {actual:?}");
            }
            let expected = theirs.by_index(i).map_err(|e| e.to_string()).map(|file| {
                let stamp = file.extra_data_fields().find_map(|field| match field {
                    zip::ExtraField::ExtendedTimestamp(stamp) => stamp.mod_time(),
                    _ => None,
                });
                (
                    stamp,
                    file.last_modified().map(|d| (d.datepart(), d.timepart())),
                )
            });
            let actual = ours
                .modified(i)
                .map(|(stamp, date, time)| (stamp, (date, time)));
            match (expected, actual) {
                (Ok((stamp, dos)), Ok((ours_stamp, ours_dos))) => {
                    assert_eq!(stamp, ours_stamp, "{at} {name}");
                    assert!(dos.is_none_or(|dos| dos == ours_dos), "{at} {name}");
                }
                (expected, actual) => assert_eq!(expected.err(), actual.err(), "{at} {name}"),
            }
        }
        names.len()
    }

    fn written(prefix: &[u8], comment: &str, large: bool) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(prefix.to_vec()));
        zip.set_comment(comment).unwrap();
        let time = DateTime::from_date_and_time(2024, 2, 29, 13, 37, 42).unwrap();
        for (i, (name, method)) in [
            ("META-INF/MANIFEST.MF", CompressionMethod::Deflated),
            ("p/A.class", CompressionMethod::Deflated),
            ("p/B.class", CompressionMethod::Stored),
            ("p/", CompressionMethod::Stored),
            ("p/Café.class", CompressionMethod::Deflated),
        ]
        .into_iter()
        .enumerate()
        {
            let options = SimpleFileOptions::default()
                .compression_method(method)
                .last_modified_time(time)
                .large_file(large);
            if name.ends_with('/') {
                zip.add_directory(name, options).unwrap();
                continue;
            }
            zip.start_file(name, options).unwrap();
            let body = format!("{name} {}", "abc".repeat(i * 300));
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    /// Modifies the central directory entry for `name`.
    fn patched(input: &[u8], name: &str, offset: usize, value: u16) -> Vec<u8> {
        let mut bytes = input.to_vec();
        let mut at = 0;
        while let Some(i) = bytes[at..].windows(4).position(|w| w == b"PK\x01\x02") {
            let start = at + i;
            let len = usize::from(u16::from_le_bytes([bytes[start + 28], bytes[start + 29]]));
            if bytes.get(start + 46..start + 46 + len) == Some(name.as_bytes()) {
                bytes[start + offset..start + offset + 2].copy_from_slice(&value.to_le_bytes());
                return bytes;
            }
            at = start + 4;
        }
        panic!("missing entry {name}");
    }

    #[test]
    fn matches_zip_crate() {
        let good = written(b"", "", false);
        let mut cases = vec![
            ("good", good.clone()),
            ("zip64", written(b"", "", true)),
            (
                "comment",
                written(b"", "comment PK\x05\x06 with a false signature", false),
            ),
            (
                "prefix",
                written(b"#!/bin/sh\nexec java -jar \"$0\"\n", "", false),
            ),
        ];
        let mut shifted = b"#!/bin/sh\n".to_vec();
        shifted.extend_from_slice(&good);
        cases.push(("shifted", shifted));
        let dir = std::env::temp_dir().join(format!("ravac-archive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in cases {
            let path = dir.join(format!("{name}.jar"));
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(compare(&path), 5, "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The JDK's readers reject an archive for one bad entry, ignore the CRC-32 and the
    /// uncompressed size, and decode names as UTF-8 whatever flag 11 says.
    #[test]
    fn accepts_and_rejects_like_the_jdk() {
        let dir = std::env::temp_dir().join(format!("ravac-zip-jdk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let open = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            Archive::open(&path, 0)
        };
        let good = written(b"", "", false);
        let a = "p/A.class";
        let body = format!("{a} {}", "abc".repeat(300));
        let mut trailing = good.clone();
        trailing.push(0);
        // The end record's entry count.
        let counted = |count: u16| {
            let mut bytes = good.clone();
            let at = bytes.len() - 12;
            bytes[at..at + 2].copy_from_slice(&count.to_le_bytes());
            bytes
        };
        for (name, bytes, error) in [
            ("empty.jar", vec![], "zip file is empty"),
            (
                "not-zip.jar",
                b"not an archive\n".repeat(40),
                "zip END header not found",
            ),
            (
                "tail.jar",
                good[..good.len() - 5].to_vec(),
                "zip END header not found",
            ),
            ("trailing.jar", trailing, "zip END header not found"),
            (
                "encrypted.jar",
                patched(&good, a, 8, 9),
                "invalid CEN header (encrypted entry)",
            ),
            (
                "bzip2.jar",
                patched(&good, a, 10, 12),
                "invalid CEN header (bad compression method: 12)",
            ),
            (
                "name.jar",
                patched(&good, a, 28, 9000),
                "invalid CEN header (bad header size)",
            ),
            (
                "count.jar",
                counted(900),
                "invalid END header (total entries count too large)",
            ),
        ] {
            assert_eq!(open(name, &bytes).err().unwrap(), error, "{name}");
        }
        for (name, bytes) in [
            ("crc.jar", patched(&good, a, 16, 1)),
            ("size.jar", patched(&good, a, 24, 7)),
            ("few.jar", counted(1)),
        ] {
            let archive = open(name, &bytes).unwrap();
            let index = archive.index_for_name(a).unwrap();
            assert_eq!(archive.read(index).unwrap(), body.as_bytes(), "{name}");
        }
        let header = open("header.jar", &patched(&good, a, 42, 3)).unwrap();
        assert_eq!(
            header.read(header.index_for_name(a).unwrap()).unwrap_err(),
            "java.util.zip.ZipException: invalid LOC header (bad signature)"
        );
        let unflagged = open("unflagged.jar", &patched(&good, "p/Café.class", 8, 0)).unwrap();
        assert_eq!(unflagged.index_for_name("p/Café.class"), Some(4));
        // `ZipFile` reads an archive with trailing bytes. Only zipfs rejects it.
        let trailing = Archive::open_class_path(&dir.join("trailing.jar"), 0).unwrap();
        assert_eq!(trailing.unusable.as_deref(), Some("zip END header not found"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn zip64_blocks_are_checked_against_the_header() {
        let size = |extra: &[u8]| {
            let mut bytes = b"PK\x01\x02".to_vec();
            bytes.resize(CENTRAL, 0);
            bytes[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
            bytes[28] = 1;
            bytes[30] = extra.len() as u8;
            bytes.push(b'a');
            bytes.extend(extra);
            Entry::parse(&bytes, 0, 0).map(|entry| entry.size)
        };
        let block = |value: u64| [&[1, 0, 8, 0][..], &value.to_le_bytes()].concat();
        // A repeated block is valid. The first one counts.
        assert_eq!(size(&[block(5), block(7)].concat()), Ok(5));
        let error = "Invalid CEN header (invalid zip64 extra data field size)";
        assert_eq!(size(&[block(5), vec![1, 0, 0, 0]].concat()).unwrap_err(), error);
        let error = "Invalid CEN header (invalid extra data field size for tag: 0x1234 at 0)";
        assert_eq!(size(&[0x34, 0x12, 3, 0, 0, 0]).unwrap_err(), error);
    }

    #[test]
    fn names_are_keyed_like_zipfs() {
        for name in ["p/A.class", "META-INF/MANIFEST.MF", "a", "", "a.b/c..d/e.", "p/"] {
            assert_eq!(inspect(name.as_bytes()), (true, false), "{name}");
        }
        // Every position of a name, across word boundaries.
        let plain = "abcdefg/ijklmnopq/s.uvw";
        for at in 0..plain.len() {
            for byte in *b"/.\xe9 " {
                let mut name = plain.as_bytes().to_vec();
                name[at] = byte;
                let starts = at == 0 || name[at - 1] == b'/';
                let next = name.get(at + 1).is_some_and(|b| matches!(b, b'/' | b'.'));
                let irregular = match byte {
                    b'/' => starts || next,
                    b'.' => starts,
                    _ => false,
                };
                assert_eq!(inspect(&name), (byte.is_ascii(), irregular), "{name:?}");
            }
        }
        for (name, key) in [
            ("/p/A.class", Some("p/A.class")),
            ("p//A.class", Some("p/A.class")),
            ("a/long/enough/path//A.class", Some("a/long/enough/path/A.class")),
            ("//p///q//", Some("p/q/")),
            ("p/.hidden/...", Some("p/.hidden/...")),
            ("./p/A.class", None),
            ("a/long/enough/path/../A.class", None),
            ("p/.", None),
        ] {
            assert_eq!(inspect(name.as_bytes()), (true, true), "{name}");
            assert_eq!(normalized(name).as_deref(), key, "{name}");
        }
    }

    fn archive(dir: &Path, name: &str, members: &[(&str, &str)]) -> PathBuf {
        let mut zip = ZipWriter::new(Cursor::new(vec![]));
        for (member, body) in members {
            zip.start_file(*member, SimpleFileOptions::default())
                .unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        let path = dir.join(name);
        std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        path
    }

    #[test]
    fn similar_names_get_different_slots() {
        const COUNT: usize = 1 << 16;
        for (before, after) in [
            ("a/b", "/C.class"),
            ("n", ""),
            ("abcdef", ""),
            ("org/example/Some", "Name.class"),
        ] {
            let slots: std::collections::HashSet<_> = (0..COUNT)
                .map(|i| slot(&format!("{before}{i}{after}"), 2 * COUNT - 1))
                .collect();
            // Random slots give 79%.
            let percent = slots.len() * 100 / COUNT;
            assert!(percent > 70, "{before}<i>{after}: {percent}%");
        }
    }

    #[test]
    fn versioned_files_keep_base_positions_and_prepend_new_names() {
        let dir = std::env::temp_dir().join(format!("ravac-listing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jar = archive(&dir, "multi.jar", &[
            ("META-INF/MANIFEST.MF", "Multi-Release: true\n\n"),
            ("p/A.java", "source"),
            ("p/A.class", "class"),
            ("META-INF/versions/9/p/A.java", "replacement"),
            ("META-INF/versions/9/p/B.java", "new"),
            ("META-INF/versions/9/p/B.class", "new"),
            ("META-INF/versions/11/p/C.class", "new"),
            ("META-INF/versions/17/p/B.java", "replacement"),
        ]);
        let jar = Archive::open(&jar, 17).unwrap();
        let order = ["p/B.java", "p/C.class", "p/B.class", "p/A.class", "p/A.java"];
        for pair in order.windows(2) {
            assert!(jar.listed_before(pair[0], pair[1]), "{pair:?}");
            assert!(!jar.listed_before(pair[1], pair[0]), "{pair:?}");
        }
        drop(jar);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Packages found at open time match those derived from names, including multi-release archives
    /// and directories larger than one read chunk.
    #[test]
    fn summary_matches_directory() {
        let dir = std::env::temp_dir().join(format!("ravac-summary-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = ("META-INF/MANIFEST.MF", "Multi-Release: true\n\n");
        let versioned = [
            ("p/A.class", "base"),
            ("META-INF/versions/9/p/A.class", "nine"),
            ("META-INF/versions/17/p/A.class", "seventeen"),
            ("META-INF/versions/9/q/New.class", "new"),
            ("META-INF/versions/21/r/Late.class", "late"),
            ("META-INF/versions/11/s/Source.java", "source"),
            ("META-INF/versions/x/t/Bad.class", "bad"),
            ("Root.class", "root"),
        ];
        let mut multi = vec![manifest];
        multi.extend(versioned);
        let multi = archive(&dir, "multi.jar", &multi);
        let plain = archive(&dir, "plain.jar", &versioned);
        for (target, a, packages) in [
            (17, "seventeen", vec!["", "p", "q"]),
            (9, "nine", vec!["", "p", "q"]),
            (8, "base", vec!["", "p"]),
            (0, "base", vec!["", "p"]),
        ] {
            let ours = Archive::open(&multi, target).unwrap();
            let found: BTreeSet<&str> = ours
                .packages()
                .filter(|p| !p.starts_with("META-INF"))
                .collect();
            assert_eq!(found, packages.into_iter().collect(), "{target}");
            // How the package index used to be built from names.
            let derived: BTreeSet<&str> = ours
                .names()
                .filter_map(|name| name.strip_suffix(".class"))
                .map(|name| name.rsplit_once('/').map_or("", |n| n.0))
                .collect();
            assert_eq!(derived, ours.packages().collect(), "{target}");
            let index = ours.index("p/A.class").unwrap();
            assert_eq!(ours.read(index).unwrap(), a.as_bytes(), "{target}");
            assert_eq!(ours.index("q/New.class").is_some(), target >= 9);
            assert_eq!(ours.index("s/Source.java").is_some(), target >= 11);
            assert!(ours.index("r/Late.class").is_none());
            assert!(ours.has_sources());
        }
        let ours = Archive::open(&plain, 17).unwrap();
        assert!(ours.index("q/New.class").is_none());
        assert!(!ours.packages().any(|p| p == "q"));
        // Enough entries to require multiple directory reads.
        let mut zip = ZipWriter::new(Cursor::new(vec![]));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for i in 0..4000 {
            let name = format!("package{}/a/rather/long/path/Class{i}.class", i % 37);
            zip.start_file(name, options).unwrap();
            zip.write_all(i.to_string().as_bytes()).unwrap();
        }
        let big = dir.join("big.jar");
        std::fs::write(&big, zip.finish().unwrap().into_inner()).unwrap();
        assert_eq!(compare(&big), 4000);
        let lazy = Archive::open(&big, 0).unwrap();
        assert_eq!(lazy.packages().count(), 37);
        let index = lazy
            .index("package3/a/rather/long/path/Class3999.class")
            .unwrap();
        assert_eq!(lazy.read(index).unwrap(), b"3999");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `RAVAC_ZIP_COMPARE` is a path list like a classpath.
    #[test]
    #[ignore]
    fn matches_zip_crate_on_listed_archives() {
        let list = std::env::var_os("RAVAC_ZIP_COMPARE").expect("RAVAC_ZIP_COMPARE");
        let paths: Vec<PathBuf> = std::env::split_paths(&list).collect();
        let entries: usize = paths.iter().map(|path| compare(path)).sum();
        eprintln!("{} archives, {entries} entries", paths.len());
    }
}
