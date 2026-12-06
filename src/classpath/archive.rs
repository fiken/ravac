use super::Result;
use crate::hash::HashSet;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{borrow::Cow, collections::HashMap, fs::File, hash::Hasher, io, io::Read, path::Path};

// Leseren følger zip-craten (4.6) i hva den godtar, hvordan navn dekodes og hvilke feiltekster
// den gir, men holder bare en kompakt katalog: navnene i én streng og en åpen hashtabell.
// All lesing er posisjonert, så arkivet kan deles mellom tråder og fork-barn.
//
// Åpningen leser hele katalogen, men beholder bare pakkene med klasser. Navn og oppføringer
// bygges første gang noe slås opp i arkivet, eller med en gang når `keep_directories` er satt.

static KEEP: AtomicBool = AtomicBool::new(false);

/// Større bygg slår opp i de fleste arkivene, og fork-barn skal arve katalogene ferdige.
pub(super) fn keep_directories(keep: bool) {
    KEEP.store(keep, Ordering::Relaxed);
}

pub(super) fn keeps_directories() -> bool {
    KEEP.load(Ordering::Relaxed)
}

const ENCRYPTED: u8 = 1;
const AES: u8 = 2;
const CENTRAL: usize = 46;
const LOCAL: usize = 30;
const CHUNK: usize = 1 << 16;
const IO: &str = "i/o error";

struct Member {
    /// Start i `names`; navnet slutter der neste medlems navn starter.
    name: u32,
    crc: u32,
    header: u64,
    compressed: u64,
    central: u64,
    /// Ukomprimert størrelse, bare som kapasitet.
    size: u32,
    method: u16,
    flags: u8,
}

pub(super) struct Archive {
    file: File,
    length: u64,
    target: u8,
    /// Katalogen åpningen godtok.
    end: End,
    /// Katalogene med klassefiler, og pakkene fra versjonerte oppføringer som gjelder.
    packages: HashSet<Box<str>>,
    /// Arkivet har kildefiler.
    sources: bool,
    multi_release: bool,
    directory: OnceLock<Directory>,
}

fn invalid(detail: &str) -> String {
    format!("invalid Zip archive: {detail}")
}

fn unsupported(detail: &str) -> String {
    format!("unsupported Zip archive: {detail}")
}

/// Leser til `bytes` er fylt eller filen slutter.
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

/// Navn og kommentarer er UTF-8 med flagg 11, ellers kodetabell 437.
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

/// Bakoversøk etter en signatur foran `start`. Første vindu er lite, for sluttposten ligger
/// som regel helt sist.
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

/// Første signatur i `[from, to)`.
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

/// Sluttposten og det den sier om den sentrale katalogen.
struct End {
    position: u64,
    /// `None` når posten er selvmotsigende.
    directory: Option<u64>,
    shift: u64,
    count: u64,
    disks: (u32, u32),
}

/// Første brukbare sluttpost bakover fra `end`, som `spec::find_central_directory`.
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

/// En post i den sentrale katalogen, tolket som `central_header_to_zip_file_inner`.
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
    /// `None` når zip-craten avviser posten.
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
        // Som `parse_extra_field`: en markør over hele ekstrafeltet, der lesing forbi slutten
        // avbryter tolkningen uten feil.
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
        // Metode 99 er AES, og uten AES-feltet avviser zip-craten hele katalogen.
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
    /// Indeks + 1 i `members`, 0 for ledig plass.
    table: Box<[u32]>,
    versions: HashMap<Box<str>, (i32, usize)>,
}

/// Det åpningen trenger fra katalogen.
#[derive(Default)]
struct Summary {
    packages: HashSet<Box<str>>,
    /// Pakkene med klasser under `META-INF/versions/`, som bare gjelder i et
    /// flerversjonsarkiv.
    versioned: HashSet<Box<str>>,
    sources: bool,
    /// Arkivet har oppføringer under `META-INF/versions/`.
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
        } else if name == "META-INF/MANIFEST.MF" {
            // Som i tabellen: et gjentatt navn får de siste dataene.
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

/// Den sentrale katalogen, lest samlet eller i biter.
struct Central<'a> {
    file: &'a File,
    buffer: Vec<u8>,
    /// Hvor i filen `buffer` starter, og hvor neste lesing starter.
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

    /// Sørger for at posten på `at` ligger samlet i `buffer` når filen rekker; gir postens nye
    /// plass.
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
        Self::open_with(path, target, keeps_directories())
    }

    fn open_with(path: &Path, target: u8, keep: bool) -> Result<Self> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let length = file.metadata().map_err(|_| IO)?.len();
        // Som `ZipArchive::get_metadata`: en sluttpost med ugyldig katalog gjør at søket
        // fortsetter foran den.
        let mut end = length;
        let (found, summary, directory) = loop {
            let found = find_end(&file, length, end)?;
            if let Some((summary, directory)) = Self::scan(&file, length, &found, target, keep) {
                break (found, summary, directory);
            }
            end = found.position;
        };
        let Summary {
            mut packages,
            versioned,
            sources,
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
            multi_release: false,
            directory: OnceLock::new(),
        };
        // Manifestet avgjør bare noe når arkivet har versjonerte oppføringer.
        if target != 0
            && any_versioned
            && let Some((member, name)) = manifest
            && multi_release(&archive.read_member(&member, name)?)
        {
            archive.multi_release = true;
            packages.extend(versioned);
        }
        archive.packages = packages;
        if let Some(mut directory) = directory {
            archive.add_versions(&mut directory);
            let _ = archive.directory.set(directory);
        }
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

    /// Navn og oppføringer, lest på nytt fra katalogen åpningen godtok. Et arkiv som er endret
    /// siden da, blir tomt.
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

    /// Går gjennom den sentrale katalogen. `None` når zip-craten avviser den.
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
            // Som `IndexMap::insert`: et gjentatt navn beholder plassen og får de siste dataene.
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
            // Navnene må få plass i `u32`; gjentatte navn teller ikke, så la tabellen avgjøre.
            None if u32::try_from(name_bytes).is_err() => {
                return Self::scan(file, length, end, target, true);
            }
            None => {}
        }
        Some((summary, directory))
    }

    /// Navnelengdene i katalogen, så navnene får plassen sin med en gang.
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

    /// Katalogene med klassefiler, og for et flerversjonsarkiv også pakkene til de versjonerte
    /// klassene som gjelder.
    pub(super) fn packages(&self) -> impl Iterator<Item = &str> {
        self.packages.iter().map(AsRef::as_ref)
    }

    pub(super) fn has_sources(&self) -> bool {
        self.sources
    }

    /// Kontrollene `by_index` gjør før innholdet leses. `bytes` fylles fra den lokale headeren
    /// og så langt filen rekker; gir medlemmet og hvor i `bytes` dataene starter.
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

    /// Innholdet i en oppføring, kontrollert mot CRC-32 fra katalogen.
    pub(super) fn read(&self, index: usize) -> Result<Vec<u8>> {
        let member = self
            .directory()
            .members
            .get(index)
            .ok_or("specified file not found in archive")?;
        self.read_member(member, self.name_for_index(index).unwrap_or_default().len())
    }

    fn read_member(&self, member: &Member, name: usize) -> Result<Vec<u8>> {
        // Lokal header og data i én lesing når det lokale ekstrafeltet er lite.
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

    /// Endringstiden fra katalogen: Unix-sekunder fra det utvidede tidsstempelet, og DOS-dato
    /// og -tid.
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

fn multi_release(mut input: &[u8]) -> bool {
    const KEY: &[u8] = b"Multi-Release: ";
    let mut value = Vec::new();
    let mut selected = false;
    let mut enabled = false;
    while let Some(end) = input.iter().position(|b| matches!(b, b'\r' | b'\n')) {
        let (line, rest) = input.split_at(end);
        input = rest.strip_prefix(b"\r\n").unwrap_or(&rest[1..]);
        if line.is_empty() {
            break;
        }
        if let Some(part) = line.strip_prefix(b" ") {
            if selected {
                value.extend_from_slice(part);
            }
        } else {
            selected = line
                .get(..KEY.len())
                .is_some_and(|key| key.eq_ignore_ascii_case(KEY));
            if selected {
                value.clear();
                value.extend_from_slice(&line[KEY.len()..]);
            }
        }
        if selected && !input.starts_with(b" ") {
            enabled = value.eq_ignore_ascii_case(b"true");
        }
    }
    enabled
}

#[cfg(test)]
mod tests {
    use super::Archive;
    use std::collections::BTreeSet;
    use std::io::{Cursor, Read, Write};
    use std::path::{Path, PathBuf};
    use zip::{CompressionMethod, DateTime, ZipWriter, write::SimpleFileOptions};

    /// Sammenligner med zip-craten, både med katalogen lest ved åpning og ved første oppslag.
    fn compare(path: &Path) -> usize {
        let count = compare_with(path, true);
        assert_eq!(count, compare_with(path, false));
        count
    }

    /// Åpning, navneliste, pakker, oppslag, innhold og endringstid.
    fn compare_with(path: &Path, keep: bool) -> usize {
        let at = path.display();
        let theirs = std::fs::File::open(path)
            .map_err(|e| e.to_string())
            .and_then(|file| zip::ZipArchive::new(file).map_err(|e| e.to_string()));
        let ours = Archive::open_with(path, 0, keep);
        let (mut theirs, ours) = match (theirs, ours) {
            (Ok(theirs), Ok(ours)) => (theirs, ours),
            (theirs, ours) => {
                assert_eq!(theirs.err(), ours.err(), "{at}");
                return 0;
            }
        };
        let names: Vec<String> = theirs.file_names().map(Into::into).collect();
        // Pakkene kommer fra åpningen og skal ikke ha lest inn katalogen.
        assert_eq!(ours.directory.get().is_some(), keep, "{at}");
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
        zip.set_comment(comment);
        let time = DateTime::from_date_and_time(2024, 2, 29, 13, 37, 42).unwrap();
        for (i, (name, method)) in [
            ("META-INF/MANIFEST.MF", CompressionMethod::Deflated),
            ("p/A.class", CompressionMethod::Deflated),
            ("p/B.class", CompressionMethod::Stored),
            ("p/", CompressionMethod::Stored),
            ("p/Ærlig.class", CompressionMethod::Deflated),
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

    /// Endrer posten for `name` i den sentrale katalogen.
    fn patched(mut bytes: Vec<u8>, name: &[u8], patch: impl Fn(&mut [u8])) -> Vec<u8> {
        let mut at = 0;
        while let Some(i) = bytes[at..].windows(4).position(|w| w == b"PK\x01\x02") {
            let start = at + i;
            let len = usize::from(u16::from_le_bytes([bytes[start + 28], bytes[start + 29]]));
            if bytes.get(start + 46..start + 46 + len) == Some(name) {
                patch(&mut bytes[start..]);
            }
            at = start + 4;
        }
        bytes
    }

    #[test]
    fn matches_zip_crate() {
        let good = written(b"", "", false);
        let mut cases = vec![
            ("good", good.clone()),
            ("zip64", written(b"", "", true)),
            (
                "comment",
                written(b"", "kommentar PK\x05\x06 med falsk signatur", false),
            ),
            (
                "prefix",
                written(b"#!/bin/sh\nexec java -jar \"$0\"\n", "", false),
            ),
            ("empty", vec![]),
            ("not-zip", b"ikke et arkiv\n".repeat(40)),
            ("truncated", good[..good.len() / 2].to_vec()),
            ("tail", good[..good.len() - 5].to_vec()),
        ];
        let mut shifted = b"#!/bin/sh\n".to_vec();
        shifted.extend_from_slice(&good);
        cases.push(("shifted", shifted));
        let a = b"p/A.class";
        let set = |at: usize, value: u16| {
            move |b: &mut [u8]| b[at..at + 2].copy_from_slice(&value.to_le_bytes())
        };
        cases.push(("encrypted", patched(good.clone(), a, set(8, 9))));
        cases.push(("bzip2", patched(good.clone(), a, set(10, 12))));
        cases.push(("aes", patched(good.clone(), a, set(10, 99))));
        cases.push(("crc", patched(good.clone(), a, set(16, 1))));
        cases.push(("size", patched(good.clone(), a, set(24, 7))));
        cases.push(("header", patched(good.clone(), a, set(42, 3))));
        // Ikke-ASCII-navn uten UTF-8-flagg leses som kodetabell 437.
        cases.push((
            "cp437",
            patched(good.clone(), "p/Ærlig.class".as_bytes(), set(8, 0)),
        ));
        let dir = std::env::temp_dir().join(format!("ravac-archive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in cases {
            let path = dir.join(format!("{name}.jar"));
            std::fs::write(&path, bytes).unwrap();
            compare(&path);
        }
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

    /// Pakkene og oppslagene er like enten katalogen leses ved åpning eller senere, også for
    /// flerversjonsarkiver, gjentatte navn og kataloger større enn én lesebit.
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
        for keep in [true, false] {
            for (target, a, packages) in [
                (17, "seventeen", vec!["", "p", "q"]),
                (9, "nine", vec!["", "p", "q"]),
                (8, "base", vec!["", "p"]),
                (0, "base", vec!["", "p"]),
            ] {
                let ours = Archive::open_with(&multi, target, keep).unwrap();
                let found: BTreeSet<&str> = ours
                    .packages()
                    .filter(|p| !p.starts_with("META-INF"))
                    .collect();
                assert_eq!(found, packages.into_iter().collect(), "{target} {keep}");
                // Slik pakkeindeksen før ble bygget fra navnelisten.
                let derived: BTreeSet<&str> = ours
                    .names()
                    .filter_map(|name| name.strip_suffix(".class"))
                    .map(|name| name.rsplit_once('/').map_or("", |n| n.0))
                    .collect();
                assert_eq!(derived, ours.packages().collect(), "{target} {keep}");
                let index = ours.index("p/A.class").unwrap();
                assert_eq!(ours.read(index).unwrap(), a.as_bytes(), "{target} {keep}");
                assert_eq!(ours.index("q/New.class").is_some(), target >= 9);
                assert_eq!(ours.index("s/Source.java").is_some(), target >= 11);
                assert!(ours.index("r/Late.class").is_none());
                assert!(ours.has_sources());
            }
            let ours = Archive::open_with(&plain, 17, keep).unwrap();
            assert!(ours.index("q/New.class").is_none());
            assert!(!ours.packages().any(|p| p == "q"));
        }
        // Mange nok oppføringer til at katalogen leses i flere biter, med gjentatte navn.
        let mut zip = ZipWriter::new(Cursor::new(vec![]));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for i in 0..4000 {
            let name = format!("pakke{}/en/ganske/lang/sti/Klasse{i}.class", i % 37);
            zip.start_file(name, options).unwrap();
            zip.write_all(i.to_string().as_bytes()).unwrap();
        }
        let big = dir.join("big.jar");
        std::fs::write(&big, zip.finish().unwrap().into_inner()).unwrap();
        assert_eq!(compare(&big), 4000);
        let lazy = Archive::open_with(&big, 0, false).unwrap();
        assert_eq!(lazy.packages().count(), 37);
        let index = lazy
            .index("pakke3/en/ganske/lang/sti/Klasse3999.class")
            .unwrap();
        assert_eq!(lazy.read(index).unwrap(), b"3999");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `RAVAC_ZIP_COMPARE` er en stiliste, som en classpath.
    #[test]
    #[ignore]
    fn matches_zip_crate_on_listed_archives() {
        let list = std::env::var_os("RAVAC_ZIP_COMPARE").expect("RAVAC_ZIP_COMPARE");
        let paths: Vec<PathBuf> = std::env::split_paths(&list).collect();
        let entries: usize = paths.iter().map(|path| compare(path)).sum();
        eprintln!("{} arkiver, {entries} oppføringer", paths.len());
    }
}
