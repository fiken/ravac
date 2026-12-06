pub(crate) mod source;

use crate::hash::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;

use crate::syntax::Result;

struct PendingFile {
    dest: PathBuf,
    temp: PathBuf,
    published: bool,
}

impl PendingFile {
    fn stage(dest: &Path, bytes: &[u8], next_id: &AtomicU64) -> io::Result<Self> {
        loop {
            let id = next_id.fetch_add(1, Ordering::Relaxed);
            let temp = dest.with_extension(format!("class.{}.{id}.tmp", std::process::id()));
            let mut file = match File::create_new(&temp) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            };
            let pending = Self {
                dest: dest.to_owned(),
                temp,
                published: false,
            };
            let result = file.write_all(bytes);
            drop(file);
            result?;
            return Ok(pending);
        }
    }

    fn publish(&mut self) -> Result<()> {
        fs::rename(&self.temp, &self.dest)
            .map_err(|err| format!("{}: {err}", self.dest.display()))?;
        self.published = true;
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// Skriver en ny fil rett på plass. `Ok(false)`: filen fantes, ingenting er skrevet.
fn create(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    let mut file = match File::create_new(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(err) => return Err(err),
    };
    let result = file.write_all(bytes);
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result.map(|()| true)
}

/// Lager `dir` med foreldre og legger til de som ble laget her, øverst først.
fn create_dirs(dir: &Path, created: &mut Vec<PathBuf>) -> io::Result<()> {
    let missing: Vec<_> = dir
        .ancestors()
        .take_while(|d| !d.as_os_str().is_empty() && !d.is_dir())
        .collect();
    for d in missing.into_iter().rev() {
        match fs::create_dir(d) {
            Ok(()) => created.push(d.to_owned()),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && d.is_dir() => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Klassefiler et fork-barn skriver før forelderen vet om bygget lykkes. Nye filer skrives rett
/// på plass; finnes målet, skrives en midlertidig fil som flyttes ved `commit`. Uten `keep`
/// fjernes alt igjen.
#[derive(Default)]
pub struct Draft {
    known: HashSet<PathBuf>,
    pub dirs: Vec<PathBuf>,
    /// Kalles for hver katalog utkastet lager.
    pub on_dir: Option<fn(&Path)>,
    created: Vec<(u64, PathBuf)>,
    pending: Vec<(u64, PendingFile)>,
    next_id: AtomicU64,
}

impl Draft {
    /// Skriver én kildefils klassefiler (nøkkel, mål, byter). Ved feil fjernes de igjen.
    pub fn write(&mut self, files: &[(u64, PathBuf, Vec<u8>)]) -> bool {
        let (created, pending) = (self.created.len(), self.pending.len());
        for (key, path, bytes) in files {
            let key = *key;
            let parent = path.parent().unwrap();
            if !self.known.contains(parent) {
                let before = self.dirs.len();
                let made = create_dirs(parent, &mut self.dirs);
                if let Some(on_dir) = self.on_dir {
                    self.dirs[before..].iter().for_each(|d| on_dir(d));
                }
                if made.is_err() {
                    self.undo(created, pending);
                    return false;
                }
                self.known.insert(parent.to_owned());
            }
            match create(path, bytes) {
                Ok(true) => self.created.push((key, path.clone())),
                Ok(false) => match PendingFile::stage(path, bytes, &self.next_id) {
                    Ok(file) => self.pending.push((key, file)),
                    Err(_) => {
                        self.undo(created, pending);
                        return false;
                    }
                },
                Err(_) => {
                    self.undo(created, pending);
                    return false;
                }
            }
        }
        true
    }

    fn undo(&mut self, created: usize, pending: usize) {
        for (_, path) in self.created.drain(created..) {
            let _ = fs::remove_file(path);
        }
        self.pending.truncate(pending);
    }

    /// Flytter de midlertidige filene på plass i nøkkelrekkefølge, men ingen etter den laveste
    /// feilen hos noen skriver (`failed`). Gir egen feil med lavest nøkkel. Mange filer fordeles
    /// på inntil `writers` tråder.
    pub fn commit(&mut self, failed: &AtomicU64, writers: usize) -> Option<(u64, String)> {
        let mut pending = std::mem::take(&mut self.pending);
        pending.sort_by_key(|(key, _)| *key);
        let writers = writers.min(pending.len() / PARALLEL_FILES);
        let work = |files: &mut [(u64, PendingFile)]| {
            let mut error = None;
            for (key, file) in files {
                if *key > failed.load(Ordering::Relaxed) {
                    break;
                }
                if let Err(message) = file.publish() {
                    failed.fetch_min(*key, Ordering::Relaxed);
                    error.get_or_insert((*key, message));
                }
            }
            error
        };
        if writers < 2 {
            return work(&mut pending);
        }
        // Hver tråd tar hver `writers`-te fil, så alle går i nøkkelrekkefølge.
        let mut lanes: Vec<Vec<(u64, PendingFile)>> = (0..writers).map(|_| vec![]).collect();
        for (i, file) in pending.into_iter().enumerate() {
            lanes[i % writers].push(file);
        }
        let errors: Vec<_> = thread::scope(|scope| {
            let mut lanes = lanes.iter_mut();
            let own = lanes.next().unwrap();
            let spawned: Vec<_> = lanes.map(|lane| scope.spawn(|| work(lane))).collect();
            let own = work(own);
            spawned
                .into_iter()
                .filter_map(|handle| handle.join().unwrap())
                .chain(own)
                .collect()
        });
        errors.into_iter().min_by_key(|(key, _)| *key)
    }

    /// Beholder filene til og med nøkkelen `limit` og fjerner resten.
    pub fn keep(mut self, limit: u64) {
        self.pending.clear();
        self.created.retain(|(key, _)| *key > limit);
        if self.created.is_empty() {
            self.dirs.clear();
        }
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        self.pending.clear();
        for (_, path) in &self.created {
            let _ = fs::remove_file(path);
        }
        remove_empty_dirs(&self.dirs);
    }
}

pub type Batch = Vec<(u64, PathBuf, Vec<u8>)>;

/// Seriell kjøring: en egen tråd skriver klassefilene til rene kildefiler mens kompileringen
/// fortsetter, som i fork-barna. Uten `finish` fjernes alt igjen.
pub struct Stream {
    sender: Option<mpsc::Sender<Batch>>,
    thread: Option<thread::JoinHandle<(Draft, Vec<Batch>)>>,
}

impl Stream {
    pub fn start() -> Option<Self> {
        let (sender, receiver) = mpsc::channel::<Batch>();
        let thread = thread::Builder::new()
            .spawn(move || {
                let mut draft = Draft::default();
                let mut failed = Vec::new();
                for files in receiver {
                    if !draft.write(&files) {
                        failed.push(files);
                    }
                }
                (draft, failed)
            })
            .ok()?;
        Some(Self {
            sender: Some(sender),
            thread: Some(thread),
        })
    }

    /// Gir filene tilbake om tråden er borte.
    pub fn send(&mut self, files: Batch) -> std::result::Result<(), Batch> {
        match &self.sender {
            Some(sender) => sender.send(files).map_err(|error| error.0),
            None => Err(files),
        }
    }

    /// Venter på tråden: utkastet, og filene den ikke fikk skrevet.
    pub fn finish(mut self) -> Option<(Draft, Vec<Batch>)> {
        self.sender = None;
        self.thread.take()?.join().ok()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.sender = None;
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

/// Skriver resten av et bygg der `draft` alt har skrevet noe: `files` (nøkkel, mål, byter,
/// sortert) skrives, og utkastets midlertidige filer flyttes på plass. Ved feil meldes den med
/// lavest nøkkel, og nye filer etter den fjernes, som seriell skriving aldri ville skrevet.
pub fn write_rest(mut draft: Draft, files: &[(u64, &Path, &[u8])]) -> Result<()> {
    let failed = AtomicU64::new(u64::MAX);
    let mut errors: Vec<_> = write_keyed(files, &failed).err().into_iter().collect();
    errors.extend(draft.commit(&failed, MAX_WRITERS));
    match errors.into_iter().min_by_key(|(key, _)| *key) {
        Some((limit, message)) => {
            draft.keep(limit);
            Err(message)
        }
        None => {
            draft.keep(u64::MAX);
            Ok(())
        }
    }
}

/// Fjerner kataloger som er tomme, dypeste først.
pub fn remove_empty_dirs(dirs: &[PathBuf]) {
    let mut dirs: Vec<_> = dirs.iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    for dir in dirs {
        let _ = fs::remove_dir(dir);
    }
}

const PARALLEL_FILES: usize = 64;
const MAX_WRITERS: usize = 4;

pub fn write_files(files: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    let files: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(i, (path, bytes))| (i as u64, path.as_path(), bytes.as_slice()))
        .collect();
    write_keyed(&files, &AtomicU64::new(u64::MAX)).map_err(|(_, message)| message)
}

/// Skriver filene i nøkkelrekkefølge: nye rett på plass, eksisterende via midlertidig fil og
/// rename. Filer med høyere nøkkel enn den laveste feilen hos noen skriver (`failed`) skrives
/// ikke; gir egen feil med lavest nøkkel.
pub fn write_keyed(
    files: &[(u64, &Path, &[u8])],
    failed: &AtomicU64,
) -> std::result::Result<(), (u64, String)> {
    let next_id = AtomicU64::new(0);
    let next = AtomicUsize::new(0);
    let work = || {
        let mut dirs = HashSet::default();
        let mut error = None;
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(&(key, path, bytes)) = files.get(index) else {
                return error;
            };
            if key > failed.load(Ordering::Relaxed) {
                return error;
            }
            let parent = path.parent().unwrap();
            let fail = |err: io::Error| format!("{}: {err}", path.display());
            let mut result = Ok(());
            if !dirs.contains(parent) {
                result = fs::create_dir_all(parent).map_err(fail);
                if result.is_ok() {
                    dirs.insert(parent);
                }
            }
            result = result.and_then(|()| match create(path, bytes).map_err(fail)? {
                true => Ok(()),
                false => PendingFile::stage(path, bytes, &next_id)
                    .map_err(fail)?
                    .publish(),
            });
            if let Err(message) = result {
                failed.fetch_min(key, Ordering::Relaxed);
                error = Some((key, message));
            }
        }
    };
    let writers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WRITERS)
        .min(files.len() / PARALLEL_FILES);
    if writers < 2 {
        return work().map_or(Ok(()), Err);
    }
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
    match errors.into_iter().min_by_key(|(key, _)| *key) {
        Some(error) => Err(error),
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
