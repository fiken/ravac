use super::Result;
use crate::hash::HashSet;
use std::sync::OnceLock;
use std::{borrow::Cow, collections::HashMap, fs::File, hash::Hasher, io, io::Read, path::Path};

// Matches the zip crate (4.6) in accepted input, name decoding and error text. The compact
// directory stores names in one string and uses an open-addressed hash table. Positioned reads
// allow sharing across threads and forked children.
//
// Opening an archive scans the directory and retains only class packages. The first lookup builds
// names and entries. Most archives on a long classpath never receive a lookup.

const ENCRYPTED: u8 = 1;
const AES: u8 = 2;
const CENTRAL: usize = 46;
const LOCAL: usize = 30;
const CHUNK: usize = 1 << 16;
const IO: &str = "i/o error";

struct Member {
    /// Offset in `names`. The name ends at the next member's offset.
    name: u32,
    crc: u32,
    header: u64,
    compressed: u64,
    central: u64,
    /// Uncompressed size, used only for capacity.
    size: u32,
    method: u16,
    flags: u8,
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
    directory: OnceLock<Directory>,
}

fn invalid(detail: &str) -> String {
    format!("invalid Zip archive: {detail}")
}

fn unsupported(detail: &str) -> String {
    format!("unsupported Zip archive: {detail}")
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
    (hasher.finish() >> 20) as usize & mask
}

const CP437: &str = concat!(
    "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒ",
    "áíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐",
    "└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀",
    "αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}",
);

/// Flag 11 marks UTF-8 names and comments. Otherwise use code page 437.
fn decode(raw: &[u8], utf8: bool) -> Cow<'_, str> {
    if utf8 {
        match std::str::from_utf8(raw) {
            Ok(text) => Cow::Borrowed(text),
            Err(_) => String::from_utf8_lossy(raw),
        }
    } else if let Ok(ascii) = std::str::from_utf8(raw)
        && ascii.is_ascii()
    {
        Cow::Borrowed(ascii)
    } else {
        raw.iter()
            .map(|&b| match b.checked_sub(0x80) {
                Some(high) => CP437.chars().nth(usize::from(high)).unwrap(),
                None => char::from(b),
            })
            .collect::<String>()
            .into()
    }
}

/// Searches backwards for a signature before `start`. Start with a small window because the end
/// record is usually at EOF.
struct Backward<'a> {
    file: &'a File,
    buffer: Vec<u8>,
    start: u64,
    len: usize,
    window: usize,
}

impl<'a> Backward<'a> {
    fn new(file: &'a File, end: u64) -> Self {
        Self {
            file,
            buffer: vec![],
            start: end,
            len: 0,
            window: 1 << 10,
        }
    }

    fn next(&mut self, magic: &[u8; 4]) -> io::Result<Option<u64>> {
        loop {
            if let Some(i) = self.buffer[..self.len].windows(4).rposition(|w| w == magic) {
                self.len = i;
                return Ok(Some(self.start + i as u64));
            }
            if self.start == 0 {
                return Ok(None);
            }
            let end = self.start + self.len.min(3) as u64;
            let start = end.saturating_sub(self.window as u64);
            self.window = CHUNK;
            self.buffer.resize((end - start) as usize, 0);
            read_exact_at(self.file, &mut self.buffer, start)?;
            self.start = start;
            self.len = self.buffer.len();
        }
    }
}

/// First signature in `[from, to)`.
fn forward(file: &File, mut from: u64, to: u64, magic: &[u8; 4]) -> io::Result<Option<u64>> {
    let mut buffer = vec![];
    while from < to {
        let end = (from + CHUNK as u64).min(to);
        buffer.resize((end - from) as usize, 0);
        read_exact_at(file, &mut buffer, from)?;
        if let Some(i) = buffer.windows(4).position(|w| w == magic) {
            return Ok(Some(from + i as u64));
        }
        if end == to {
            break;
        }
        from = end - 3;
    }
    Ok(None)
}

fn magic_at(file: &File, at: u64, end: u64, magic: &[u8; 4]) -> io::Result<bool> {
    let mut bytes = [0; 4];
    Ok(at.saturating_add(4) <= end && {
        read_exact_at(file, &mut bytes, at)?;
        bytes == *magic
    })
}

/// End record and its central directory information.
struct End {
    position: u64,
    /// Returns `None` for an inconsistent record.
    directory: Option<u64>,
    shift: u64,
    count: u64,
    disks: (u32, u32),
}

/// First usable end record searching backwards from `end`, like `spec::find_central_directory`.
fn find_end(file: &File, length: u64, end: u64) -> Result<End> {
    let mut candidates = Backward::new(file, end);
    let mut error: Option<String> = None;
    while let Some(position) = candidates.next(b"PK\x05\x06").map_err(|_| IO)? {
        let mut eocd = [0; 22];
        if read_exact_at(file, &mut eocd, position).is_err() {
            error.get_or_insert_with(|| IO.into());
            continue;
        }
        if position + 22 + u64::from(u16_at(&eocd, 20)) > length {
            error.get_or_insert_with(|| invalid("EOCD comment exceeds file boundary"));
            continue;
        }
        let files = u16_at(&eocd, 10);
        let offset = u64::from(u32_at(&eocd, 16));
        let mut locator = [0; 20];
        let zip64 = (files == u16::MAX || offset == u64::from(u32::MAX))
            && position >= 20
            && read_exact_at(file, &mut locator, position - 20).is_ok()
            && locator[..4] == *b"PK\x06\x07";
        if !zip64 {
            let shift = if files == 0 {
                position.saturating_sub(offset)
            } else if offset >= position {
                error = Some(invalid("Invalid CDFH offset in EOCD"));
                continue;
            } else if magic_at(file, offset, position, b"PK\x01\x02").map_err(|_| IO)? {
                0
            } else if let Some(found) =
                forward(file, offset, position, b"PK\x01\x02").map_err(|_| IO)?
            {
                found - offset
            } else {
                error = Some(invalid("No CDFH found"));
                continue;
            };
            return Ok(End {
                position,
                directory: offset.checked_add(shift),
                shift,
                count: u64::from(u16_at(&eocd, 8)),
                disks: (u32::from(u16_at(&eocd, 4)), u32::from(u16_at(&eocd, 6))),
            });
        }
        let locator_position = position - 20;
        let relative = u64_at(&locator, 8);
        if relative >= locator_position {
            error = Some(invalid("Invalid EOCD64 Locator CD offset"));
            continue;
        }
        if u32_at(&locator, 16) > 1 {
            error = Some(invalid("Multi-disk ZIP files are not supported"));
            continue;
        }
        let magic = b"PK\x06\x06";
        let mut found = if magic_at(file, relative, locator_position, magic).map_err(|_| IO)? {
            Some(relative)
        } else {
            forward(file, relative, locator_position, magic).map_err(|_| IO)?
        };
        let mut local_error = None;
        while let Some(record) = found {
            match zip64_end(file, position, record, relative, &locator) {
                Ok(end) => return Ok(end),
                Err(e) => local_error = Some(e),
            }
            found = forward(file, record + 1, locator_position, magic).map_err(|_| IO)?;
        }
        error = Some(local_error.unwrap_or_else(|| invalid("Could not find EOCD64")));
    }
    Err(error.unwrap_or_else(|| invalid("Could not find EOCD")))
}

fn zip64_end(
    file: &File,
    position: u64,
    record: u64,
    relative: u64,
    locator: &[u8],
) -> Result<End> {
    let expected = (position - 20).saturating_sub(record);
    let mut eocd64 = [0; 56];
    read_exact_at(file, &mut eocd64, record).map_err(|_| IO)?;
    let size = u64_at(&eocd64, 4);
    if size < 44 {
        return Err(invalid("Low EOCD64 record size"));
    }
    if size.saturating_add(12) > expected {
        return Err(invalid("EOCD64 extends beyond EOCD64 locator"));
    }
    if u32_at(&eocd64, 20) != u32_at(locator, 4) {
        return Err(invalid("Invalid EOCD64: inconsistency with Locator data"));
    }
    if size + 12 != expected {
        return Err(invalid("Invalid EOCD64: inconsistent length"));
    }
    let (on_disk, count, offset) = (
        u64_at(&eocd64, 24),
        u64_at(&eocd64, 32),
        u64_at(&eocd64, 48),
    );
    if record < count.saturating_mul(CENTRAL as u64).saturating_add(offset) {
        return Err(invalid("Invalid EOCD64: inconsistent number of files"));
    }
    let shift = record - relative;
    Ok(End {
        position,
        directory: (on_disk <= count)
            .then(|| offset.checked_add(shift))
            .flatten(),
        shift,
        count,
        disks: (u32_at(&eocd64, 16), u32_at(&eocd64, 20)),
    })
}

fn take<'a>(bytes: &'a [u8], at: &mut usize, n: usize) -> Option<&'a [u8]> {
    let taken = bytes.get(*at..at.checked_add(n)?)?;
    *at += n;
    Some(taken)
}

/// Central directory entry interpreted like `central_header_to_zip_file_inner`.
struct Entry<'a> {
    name: Cow<'a, str>,
    encrypted: bool,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    header: u64,
    stamp: Option<u32>,
    aes: bool,
    end: usize,
}

impl<'a> Entry<'a> {
    /// Returns `None` when the zip crate rejects the entry.
    fn parse(bytes: &'a [u8], at: usize) -> Option<Self> {
        let fixed = bytes.get(at..at + CENTRAL)?;
        if fixed[..4] != *b"PK\x01\x02" {
            return None;
        }
        let flags = u16_at(fixed, 8);
        let mut end = at + CENTRAL;
        let [raw_name, extra, comment] =
            [28, 30, 32].map(|i| take(bytes, &mut end, usize::from(u16_at(fixed, i))));
        let (mut raw_name, extra, comment) = (raw_name?, extra?, comment?);
        let utf8 = flags & 1 << 11 != 0;
        let mut comment = decode(comment, utf8);
        let mut entry = Entry {
            name: decode(raw_name, utf8),
            encrypted: flags & 1 != 0,
            method: u16_at(fixed, 10),
            crc: u32_at(fixed, 16),
            compressed: u64::from(u32_at(fixed, 20)),
            size: u64::from(u32_at(fixed, 24)),
            header: u64::from(u32_at(fixed, 42)),
            stamp: None,
            aes: false,
            end,
        };
        // Like `parse_extra_field`, use a cursor over the entire extra field. Reading past its end
        // stops parsing without an error.
        let mut at = 0;
        'fields: while at < extra.len() {
            let Some(head) = take(extra, &mut at, 4) else {
                break;
            };
            let (kind, len) = (u16_at(head, 0), usize::from(u16_at(head, 2)));
            let skipped = match kind {
                0x0001 => {
                    let mut consumed = 0;
                    for value in [&mut entry.size, &mut entry.compressed, &mut entry.header] {
                        if len >= 24 || *value == u64::from(u32::MAX) {
                            let Some(bytes) = take(extra, &mut at, 8) else {
                                break 'fields;
                            };
                            *value = u64_at(bytes, 0);
                            consumed += 8;
                        }
                    }
                    take(extra, &mut at, len.checked_sub(consumed)?)
                }
                0x000a => {
                    if len != 32 {
                        return None;
                    }
                    for (skip, value) in [(4, None), (2, Some(1)), (2, Some(24)), (24, None)] {
                        let Some(field) = take(extra, &mut at, skip) else {
                            break 'fields;
                        };
                        if value.is_some_and(|v| u16_at(field, 0) != v) {
                            return None;
                        }
                    }
                    Some(&[][..])
                }
                0x9901 => {
                    if len != 7 {
                        return None;
                    }
                    let field = take(extra, &mut at, 7);
                    if let Some(field) = field {
                        if u16_at(field, 2) != 0x4541
                            || !matches!(u16_at(field, 0), 1 | 2)
                            || !matches!(field[4], 1..=3)
                        {
                            return None;
                        }
                        entry.aes = true;
                        entry.method = u16_at(field, 5);
                    }
                    field
                }
                0x5455 => {
                    let Some(&[flags]) = take(extra, &mut at, 1) else {
                        break;
                    };
                    if len != 5 && len != 1 + 4 * flags.count_ones() as usize {
                        return None;
                    }
                    let mut rest = len - 1;
                    let mut modified = None;
                    let present = [flags & 1 != 0 || len == 5, flags & 2 != 0, flags & 4 != 0];
                    for (i, present) in present.into_iter().enumerate() {
                        if present && (i == 0 || len > 5) {
                            let Some(time) = take(extra, &mut at, 4) else {
                                break 'fields;
                            };
                            if i == 0 {
                                modified = Some(u32_at(time, 0));
                            }
                            rest -= 4;
                        }
                    }
                    let skipped = take(extra, &mut at, rest);
                    if skipped.is_some() && entry.stamp.is_none() {
                        entry.stamp = modified;
                    }
                    skipped
                }
                0x6375 | 0x7075 => {
                    let Some(head) = take(extra, &mut at, 5) else {
                        break;
                    };
                    let len = len.checked_sub(5)?;
                    let Some(content) = take(extra, &mut at, len) else {
                        break;
                    };
                    let mut crc = flate2::Crc::new();
                    crc.update(if kind == 0x7075 {
                        raw_name
                    } else {
                        comment.as_bytes()
                    });
                    if crc.sum() != u32_at(head, 1) {
                        return None;
                    }
                    let text = std::str::from_utf8(content).ok()?;
                    if kind == 0x7075 {
                        raw_name = content;
                        entry.name = Cow::Borrowed(text);
                    } else {
                        comment = Cow::Borrowed(text);
                    }
                    Some(content)
                }
                _ => take(extra, &mut at, len),
            };
            if skipped.is_none() {
                break;
            }
        }
        // Method 99 denotes AES. The zip crate rejects the whole directory if the AES field is
        // missing.
        if entry.method == 99 && !entry.aes {
            return None;
        }
        Some(entry)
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
        } else if name == "META-INF/MANIFEST.MF" {
            // Duplicate names take the last entry's data, as in the table.
            self.manifest = Some((Member { ..*member }, name.len()));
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
    /// File offsets of the start of `buffer` and the next read.
    base: u64,
    next: u64,
    length: u64,
}

impl<'a> Central<'a> {
    fn new(file: &'a File, start: u64, length: u64, whole: bool) -> Option<Self> {
        let mut central = Self {
            file,
            buffer: vec![],
            base: start,
            next: start,
            length,
        };
        if whole {
            central.buffer = vec![0; usize::try_from(length.saturating_sub(start)).ok()?];
            read_exact_at(file, &mut central.buffer, start).ok()?;
            central.next = length.max(start);
        }
        Some(central)
    }

    /// Buffers the entire record at `at` if the file is long enough. Returns its new position.
    fn fill(&mut self, mut at: usize) -> Option<usize> {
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
            let left = self.length.saturating_sub(self.next);
            if have >= need || left == 0 {
                return Some(at);
            }
            self.buffer.drain(..at);
            self.base += at as u64;
            at = 0;
            let more = usize::try_from(left.min(need.max(CHUNK) as u64)).ok()?;
            self.buffer.resize(have + more, 0);
            read_exact_at(self.file, &mut self.buffer[have..], self.next).ok()?;
            self.next += more as u64;
        }
    }
}

impl Archive {
    pub(super) fn open(path: &Path, target: u8) -> Result<Self> {
        Self::open_with(path, target, false)
    }

    /// Also reads the manifest's `Class-Path`.
    pub(super) fn open_class_path(path: &Path, target: u8) -> Result<Self> {
        Self::open_with(path, target, true)
    }

    fn open_with(path: &Path, target: u8, class_path: bool) -> Result<Self> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let length = file.metadata().map_err(|_| IO)?.len();
        // Like `ZipArchive::get_metadata`, resume searching before an end record if its directory
        // is invalid.
        let mut end = length;
        let (found, summary) = loop {
            let found = find_end(&file, length, end)?;
            if let Some((summary, _)) = Self::scan(&file, length, &found, target, false) {
                break (found, summary);
            }
            end = found.position;
        };
        let Summary {
            mut packages,
            versioned,
            sources,
            processor,
            any_versioned,
            manifest,
        } = summary;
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
            directory: OnceLock::new(),
        };
        // Without a class path, the manifest matters only if the archive contains versioned
        // entries.
        let versions = target != 0 && any_versioned;
        if (class_path || versions)
            && let Some((member, name)) = manifest
        {
            let bytes = archive.read_member(&member, name)?;
            if class_path {
                archive.class_path = manifest_attribute(&bytes, b"Class-Path: ");
            }
            if versions
                && manifest_attribute(&bytes, b"Multi-Release: ")
                    .is_some_and(|value| value.eq_ignore_ascii_case("true"))
            {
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
            let scanned = Self::scan(&self.file, self.length, &self.end, 0, true);
            let mut directory = scanned.and_then(|s| s.1).unwrap_or_default();
            if directory.table.is_empty() {
                directory.table = vec![0; 8].into_boxed_slice();
            }
            self.add_versions(&mut directory);
            directory
        })
    }

    /// Scans the central directory. Returns `None` if the zip crate would reject it.
    fn scan(
        file: &File,
        length: u64,
        end: &End,
        target: u8,
        keep: bool,
    ) -> Option<(Summary, Option<Directory>)> {
        let start = end.directory?;
        if end.disks.0 != end.disks.1 {
            return None;
        }
        usize::try_from(length.saturating_sub(start)).ok()?;
        let mut central = Central::new(file, start, length, keep)?;
        let mut summary = Summary::default();
        let mut directory = keep.then(|| {
            let count = usize::try_from(end.count)
                .unwrap_or(usize::MAX)
                .min(central.buffer.len() / CENTRAL);
            Directory {
                names: String::with_capacity(Self::name_bytes(&central.buffer, count)),
                members: Vec::with_capacity(count),
                table: vec![0u32; (count * 2).next_power_of_two().max(8)].into_boxed_slice(),
                versions: HashMap::default(),
            }
        });
        let mut at = 0;
        let mut name_bytes = 0usize;
        for _ in 0..end.count {
            at = central.fill(at)?;
            let entry = Entry::parse(&central.buffer, at)?;
            let member = Member {
                name: 0,
                crc: entry.crc,
                header: entry.header.checked_add(end.shift)?,
                compressed: entry.compressed,
                central: central.base + at as u64,
                size: u32::try_from(entry.size).unwrap_or(u32::MAX),
                method: entry.method,
                flags: u8::from(entry.encrypted) * ENCRYPTED + u8::from(entry.aes) * AES,
            };
            at = entry.end;
            let name = &*entry.name;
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
                name: u32::try_from(names.len()).ok()?,
                ..member
            };
            let mask = table.len() - 1;
            let mut i = slot(name, mask);
            // Like `IndexMap::insert`, a duplicate name keeps its position and takes the latest
            // data.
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
        match &directory {
            Some(directory) => drop(u32::try_from(directory.names.len()).ok()?),
            // Names must fit in `u32`. Let the table count only distinct names.
            None if u32::try_from(name_bytes).is_err() => {
                return Self::scan(file, length, end, target, true);
            }
            None => {}
        }
        Some((summary, directory))
    }

    /// Name lengths from the directory, used to allocate space up front.
    fn name_bytes(central: &[u8], count: usize) -> usize {
        let (mut at, mut total) = (0, 0);
        for _ in 0..count {
            let Some(fixed) = central.get(at..at + CENTRAL) else {
                break;
            };
            let [name, extra, comment] = [28, 30, 32].map(|i| usize::from(u16_at(fixed, i)));
            total += name;
            at += CENTRAL + name + extra + comment;
        }
        total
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

    /// Checks performed by `by_index` before reading content. Fills `bytes` from the local header
    /// up to EOF and returns the member and its data offset in `bytes`.
    fn locate(&self, index: usize, bytes: &mut Vec<u8>) -> Result<(&Member, usize)> {
        let member = self
            .directory()
            .members
            .get(index)
            .ok_or("specified file not found in archive")?;
        let start = self.locate_member(member, bytes)?;
        Ok((member, start))
    }

    fn locate_member(&self, member: &Member, bytes: &mut Vec<u8>) -> Result<usize> {
        if member.flags & ENCRYPTED != 0 {
            return Err(unsupported("Password required to decrypt file"));
        }
        let n = read_at(&self.file, bytes, member.header).map_err(|_| IO)?;
        if n < LOCAL {
            return Err(IO.into());
        }
        bytes.truncate(n);
        if bytes[..4] != *b"PK\x03\x04" {
            return Err(invalid("Invalid local file header"));
        }
        if !matches!(member.method, 0 | 8) {
            return Err(unsupported("Compression method not supported"));
        }
        if member.flags & AES != 0 {
            return Err("provided password is incorrect".into());
        }
        Ok(LOCAL + usize::from(u16_at(bytes, 26)) + usize::from(u16_at(bytes, 28)))
    }

    pub(super) fn readable(&self, index: usize) -> bool {
        self.locate(index, &mut vec![0; LOCAL]).is_ok()
    }

    /// Entry contents verified against the central directory CRC-32.
    pub(super) fn read(&self, index: usize) -> Result<Vec<u8>> {
        let member = self
            .directory()
            .members
            .get(index)
            .ok_or("specified file not found in archive")?;
        self.read_member(member, self.name_for_index(index).unwrap_or_default().len())
    }

    fn read_member(&self, member: &Member, name: usize) -> Result<Vec<u8>> {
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
        let start = self.locate_member(member, &mut raw)?;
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
        let bytes = if member.method == 0 {
            raw.to_vec()
        } else {
            let hint = usize::try_from(member.size)
                .unwrap_or(usize::MAX)
                .min(raw.len().saturating_mul(1032).saturating_add(64));
            let mut out = Vec::with_capacity(hint);
            flate2::bufread::DeflateDecoder::new(raw)
                .read_to_end(&mut out)
                .map_err(|e| e.to_string())?;
            out
        };
        let mut crc = flate2::Crc::new();
        crc.update(&bytes);
        if crc.sum() != member.crc {
            return Err("Invalid checksum".into());
        }
        Ok(bytes)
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
        let entry = Entry::parse(&header, 0).ok_or(IO)?;
        Ok((entry.stamp, u16_at(&header, 14), u16_at(&header, 12)))
    }
}

fn manifest_attribute(mut input: &[u8], key: &[u8]) -> Option<String> {
    let mut value: Option<Vec<u8>> = None;
    let mut selected = false;
    while let Some(end) = input.iter().position(|b| matches!(b, b'\r' | b'\n')) {
        let (line, rest) = input.split_at(end);
        input = rest.strip_prefix(b"\r\n").unwrap_or(&rest[1..]);
        if line.is_empty() {
            break;
        }
        if let Some(part) = line.strip_prefix(b" ") {
            if selected && let Some(bytes) = &mut value {
                bytes.extend_from_slice(part);
            }
        } else {
            selected = line
                .get(..key.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(key));
            if selected {
                value = Some(line[key.len()..].to_vec());
            }
        }
    }
    String::from_utf8(value?).ok()
}

#[cfg(test)]
mod tests {
    use super::{Archive, manifest_attribute};
    use std::collections::BTreeSet;
    use std::io::{Cursor, Read, Write};
    use std::path::{Path, PathBuf};
    use zip::{CompressionMethod, DateTime, ZipWriter, write::SimpleFileOptions};

    #[test]
    fn manifest_attributes_unfold_before_decoding_and_ignore_named_sections() {
        let manifest = b"Class-path: a\xc3\r\n \xa5.jar b.jar\r\n\r\nName: x\r\nClass-Path: c.jar\r\nMulti-Release: true\r\n";
        assert_eq!(
            manifest_attribute(manifest, b"Class-Path: ").as_deref(),
            Some("aå.jar b.jar")
        );
        assert_eq!(manifest_attribute(manifest, b"Multi-Release: "), None);
    }

    /// Compares opening, names, packages, lookup, contents and modification times with the zip
    /// crate.
    fn compare(path: &Path) -> usize {
        let at = path.display();
        let theirs = std::fs::File::open(path)
            .map_err(|e| e.to_string())
            .and_then(|file| zip::ZipArchive::new(file).map_err(|e| e.to_string()));
        let ours = Archive::open(path, 0);
        let (mut theirs, ours) = match (theirs, ours) {
            (Ok(theirs), Ok(ours)) => (theirs, ours),
            (theirs, ours) => {
                assert_eq!(theirs.err(), ours.err(), "{at}");
                return 0;
            }
        };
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
            ("empty", vec![]),
            ("not-zip", b"not an archive\n".repeat(40)),
            ("truncated", good[..good.len() / 2].to_vec()),
        ];
        let mut shifted = b"#!/bin/sh\n".to_vec();
        shifted.extend_from_slice(&good);
        cases.push(("shifted", shifted));
        let a = "p/A.class";
        cases.push(("encrypted", patched(&good, a, 8, 9)));
        cases.push(("crc", patched(&good, a, 16, 1)));
        cases.push(("header", patched(&good, a, 42, 3)));
        let dir = std::env::temp_dir().join(format!("ravac-archive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in cases {
            let path = dir.join(format!("{name}.jar"));
            std::fs::write(&path, bytes).unwrap();
            compare(&path);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preserves_zip_4_behavior_where_zip_9_differs() {
        let dir = std::env::temp_dir().join(format!("ravac-zip-compat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let open = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            Archive::open(&path, 0)
        };
        let good = written(b"", "", false);
        let a = "p/A.class";
        let tail = open("tail.jar", &good[..good.len() - 5]);
        assert_eq!(tail.err().unwrap(), "i/o error");
        let aes = open("aes.jar", &patched(&good, a, 10, 99));
        assert_eq!(
            aes.err().unwrap(),
            "invalid Zip archive: Could not find EOCD"
        );
        let bzip2 = open("bzip2.jar", &patched(&good, a, 10, 12)).unwrap();
        let i = bzip2.index_for_name(a).unwrap();
        let error = "unsupported Zip archive: Compression method not supported";
        assert_eq!(bzip2.read(i).unwrap_err(), error);
        assert_eq!(bzip2.modified(i).unwrap_err(), error);
        let size = open("size.jar", &patched(&good, a, 24, 7)).unwrap();
        let body = size.read(size.index_for_name(a).unwrap()).unwrap();
        assert_eq!(body, format!("{a} {}", "abc".repeat(300)).as_bytes());
        let cp437 = open("cp437.jar", &patched(&good, "p/Café.class", 8, 0)).unwrap();
        assert_eq!(cp437.index_for_name("p/Caf├⌐.class"), Some(4));
        std::fs::remove_dir_all(dir).unwrap();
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
