pub(crate) mod source;

use crate::hash::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;

use crate::syntax::Result;

struct PendingFile<'a> {
    dest: &'a Path,
    temp: PathBuf,
    published: bool,
}

impl<'a> PendingFile<'a> {
    fn stage(dest: &'a Path, bytes: &[u8], next_id: &AtomicU64) -> io::Result<Self> {
        loop {
            let id = next_id.fetch_add(1, Ordering::Relaxed);
            let temp = dest.with_extension(format!("class.{}.{id}.tmp", std::process::id()));
            let mut file = match File::create_new(&temp) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            };
            let pending = Self {
                dest,
                temp,
                published: false,
            };
            let result = file.write_all(bytes);
            drop(file);
            result?;
            return Ok(pending);
        }
    }

    fn publish(mut self) -> Result<()> {
        fs::rename(&self.temp, self.dest)
            .map_err(|err| format!("{}: {err}", self.dest.display()))?;
        self.published = true;
        Ok(())
    }
}

impl Drop for PendingFile<'_> {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// Klassefiler et fork-barn har skrevet til en egen katalog i utmappen. Forelderen flytter dem
/// på plass; det som er igjen når barnet avslutter, slettes med katalogen.
pub struct Staging {
    dir: PathBuf,
    pub files: Vec<(PathBuf, PathBuf)>,
}

impl Staging {
    pub fn new(dest: &Path) -> Result<Self> {
        let dir = dest.join(format!(".ravac-{}.tmp", std::process::id()));
        // Forelderen sletter utmappen igjen hvis den forblir tom.
        fs::create_dir_all(dest)
            .and_then(|()| fs::create_dir(&dir))
            .map_err(|err| format!("{}: {err}", dir.display()))?;
        Ok(Self {
            dir,
            files: Vec::new(),
        })
    }

    /// Skriver én kildefils klasser og gir indeksene i `files`. Ved feil slettes de som kom
    /// med i dette kallet.
    pub fn stage(&mut self, files: Vec<(PathBuf, Vec<u8>)>) -> Result<std::ops::Range<usize>> {
        let start = self.files.len();
        for (path, bytes) in files {
            let temp = self.dir.join(self.files.len().to_string());
            if let Err(err) = fs::write(&temp, bytes) {
                let _ = fs::remove_file(&temp);
                for (temp, _) in self.files.drain(start..) {
                    let _ = fs::remove_file(temp);
                }
                return Err(format!("{}: {err}", path.display()));
            }
            self.files.push((temp, path));
        }
        Ok(start..self.files.len())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        for (temp, _) in &self.files {
            let _ = fs::remove_file(temp);
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Innholdet i en klassefil: bytene, eller en fil et fork-barn har skrevet.
pub enum Content<'a> {
    Bytes(&'a [u8]),
    Staged(&'a Path),
}

const PARALLEL_FILES: usize = 64;
const MAX_WRITERS: usize = 4;

pub fn write_files(files: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    let files: Vec<_> = files
        .iter()
        .map(|(path, bytes)| (path.as_path(), Content::Bytes(bytes)))
        .collect();
    write_contents(&files)
}

pub fn write_contents(files: &[(&Path, Content<'_>)]) -> Result<()> {
    let mut parents = HashSet::default();
    for (path, _) in files {
        let parent = path.parent().unwrap();
        if parents.insert(parent) {
            fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", path.display()))?;
        }
    }
    let next_id = AtomicU64::new(0);
    let write = |(path, content): &(&Path, Content<'_>)| match content {
        Content::Bytes(bytes) => PendingFile::stage(path, bytes, &next_id)
            .map_err(|err| format!("{}: {err}", path.display()))?
            .publish(),
        Content::Staged(temp) => {
            fs::rename(temp, path).map_err(|err| format!("{}: {err}", path.display()))
        }
    };
    let writers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WRITERS)
        .min(files.len() / PARALLEL_FILES);
    if writers < 2 {
        return files.iter().try_for_each(write);
    }
    // Første feil i filrekkefølgen vinner, slik at meldingen er den samme som ved seriell skriving.
    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(usize::MAX);
    let work = || {
        let mut error = None;
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            if index >= files.len() || index > failed.load(Ordering::Relaxed) {
                return error;
            }
            if let Err(message) = write(&files[index]) {
                failed.fetch_min(index, Ordering::Relaxed);
                error = Some((index, message));
            }
        }
    };
    let errors: Vec<_> = thread::scope(|scope| {
        let spawned: Vec<_> = (1..writers)
            .filter_map(|_| thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let own = work();
        spawned
            .into_iter()
            .filter_map(|handle| handle.join().unwrap())
            .chain(own)
            .collect()
    });
    match errors.into_iter().min_by_key(|(index, _)| *index) {
        Some((_, message)) => Err(message),
        None => Ok(()),
    }
}

/// Som javacs `--debug=dumpmodifiers=cfim`: flaggene klassen, feltene, metodene og
/// InnerClasses-oppføringene har i den skrevne klassefilen.
pub fn dump_modifiers(kinds: &str, name: &str, bytes: &[u8]) -> Result<String> {
    let mut r = Reader { bytes, pos: 8 };
    let mut utf = vec![None; usize::from(r.u2()?)];
    let mut index = 1;
    while index < utf.len() {
        let tag = r.u1()?;
        match tag {
            1 => {
                let len = usize::from(r.u2()?);
                utf[index] = Some(String::from_utf8_lossy(r.take(len)?).into_owned());
            }
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => r.pos += 4,
            5 | 6 => {
                r.pos += 8;
                index += 1;
            }
            7 | 8 | 16 | 19 | 20 => r.pos += 2,
            15 => r.pos += 3,
            _ => return Err(format!("unknown constant pool tag {tag}")),
        }
        index += 1;
    }
    let text = |i: u16| {
        utf.get(usize::from(i))
            .cloned()
            .flatten()
            .unwrap_or_default()
    };
    let mut out = String::new();
    let mut line = |kind: &str, name: &str, flags: u16| {
        out.push_str(&format!("{kind}  {name}\n---{}\n", flag_names(flags)));
    };
    let access = r.u2()?;
    if kinds.contains('c') {
        line("\nCLASSFILE", name, access);
    }
    r.pos += 4;
    let interfaces = usize::from(r.u2()?);
    r.pos += 2 * interfaces;
    for (kind, label, mask) in [('f', "FIELD", 0xfff), ('m', "METHOD", 0xfff & !0xc0)] {
        for _ in 0..r.u2()? {
            let flags = r.u2()?;
            let member = r.u2()?;
            r.pos += 2;
            r.skip_attributes()?;
            if kinds.contains(kind) {
                line(label, &text(member), flags & mask);
            }
        }
    }
    for _ in 0..r.u2()? {
        let attribute = text(r.u2()?);
        let len = r.u4()? as usize;
        let end = r.pos + len;
        if attribute == "InnerClasses" && kinds.contains('i') {
            for _ in 0..r.u2()? {
                r.pos += 4;
                let inner = r.u2()?;
                let flags = r.u2()?;
                line("INNERCLASS", &text(inner), flags);
            }
        }
        r.pos = end;
    }
    Ok(out)
}

fn flag_names(flags: u16) -> String {
    const NAMES: [&str; 12] = [
        "PUBLIC",
        "PRIVATE",
        "PROTECTED",
        "STATIC",
        "FINAL",
        "SUPER",
        "VOLATILE",
        "TRANSIENT",
        "NATIVE",
        "INTERFACE",
        "ABSTRACT",
        "STRICTFP",
    ];
    NAMES
        .iter()
        .enumerate()
        .filter(|(bit, _)| flags & (1 << bit) != 0)
        .map(|(_, name)| format!(" {name}"))
        .collect()
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8]> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + len)
            .ok_or("truncated class file")?;
        self.pos += len;
        Ok(slice)
    }
    fn u1(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u2(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u4(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn skip_attributes(&mut self) -> Result<()> {
        for _ in 0..self.u2()? {
            self.pos += 2;
            let len = self.u4()? as usize;
            self.pos += len;
        }
        Ok(())
    }
}
