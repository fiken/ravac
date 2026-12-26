mod annotation_members;
mod archive;
mod bad_class;
mod class_path;
pub mod completion;
use bad_class::{BadClassFile, BadMember};
pub(crate) use class_path::ClassPath;
mod header_order;
pub(crate) use header_order::header_uses;
pub(crate) mod image;
mod manifest;
mod module_error;
mod module_path;
mod modules;
mod releases;
mod source_path;
mod unknown_targets;
use crate::classformat::{Reader, Slot, pool, text};
use crate::hash::{HashMap, HashSet};
use archive::Archive;
pub(crate) use archive::mimic as mimic_jdk;
pub use modules::ModuleImport;
pub(crate) use modules::{ModuleOptions, SystemModules};
use releases::Signatures;
pub(crate) use source_path::{BadSource, SourcePreference};
use source_path::{SourceBytes, SourcePath};
use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::rc::Rc;

use elsa::FrozenMap;
type FxFrozenMap<K, V> = FrozenMap<K, V, crate::hash::BuildFx>;

use crate::annotation::{Definition, Element, ElementDefault, Retention};
use crate::syntax::{
    Class, Declaration, FINAL, Field, INTERFACE, Imports, Literal, Lookup, Method, PRIVATE,
    PROTECTED, PUBLIC, PackageLookup, Result, STATIC, Type, VOLATILE,
};

pub enum HierarchyError {
    Missing(String, bool),
    Other(String),
}

pub type HierarchyResult<T> = std::result::Result<T, HierarchyError>;

impl From<String> for HierarchyError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<HierarchyError> for String {
    fn from(error: HierarchyError) -> Self {
        match error {
            HierarchyError::Missing(name, _) => format!("unknown class '{name}'"),
            HierarchyError::Other(message) => message,
        }
    }
}

/// Returns whether an archive failed to open. Its error is among `warnings`, in path order as in
/// javac.
pub(crate) fn check_search_path(
    paths: &mut Vec<PathBuf>,
    warn: bool,
    raw: bool,
    expected: &crate::diagnostics::keys::ExpectedKeys,
    warnings: &mut Vec<String>,
    probe: &dyn PathProbe,
) -> bool {
    let mut missing = HashSet::default();
    let mut archives = HashSet::default();
    let mut broken = false;
    paths.retain(|path| {
        if path.as_os_str().is_empty() {
            return false;
        }
        let mut report = |key: &str| {
            let key = format!("compiler.warn.{key}");
            if expected.active() {
                expected.report(Some(&key));
            }
            let line = crate::messages::warning_line(raw, Some("path"), &key, &[&path.display()]);
            warnings.push(line);
        };
        let Some(file) = probe.file(path) else {
            if warn && missing.insert(path.clone()) {
                report("path.element.not.found");
            }
            return false;
        };
        if !file {
            return true;
        }
        // javac drops a repeated archive. Only a warning or an error shows the difference.
        let error = probe.error(path);
        let repeatable = warn || error.is_some();
        let canonical = repeatable.then(|| path.canonicalize().ok()).flatten();
        if canonical.as_ref().is_some_and(|p| archives.contains(p)) {
            return false;
        }
        if path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
            s.eq_ignore_ascii_case("jar") || s.eq_ignore_ascii_case("zip") || s == "jmod"
        }) || path.ends_with("modules")
        {
            if let Some(error) = error {
                let key = "compiler.err.error.reading.file";
                if expected.active() {
                    expected.report(Some(key));
                }
                let args: [&dyn std::fmt::Display; 2] = [&path.display(), &error];
                warnings.push(crate::messages::error_line(raw, key, &args));
                broken = true;
            }
            archives.extend(canonical);
            return true;
        }
        let valid = probe.archive(path);
        if warn {
            if valid {
                archives.extend(canonical);
            }
            report(if valid {
                "unexpected.archive.file"
            } else {
                "invalid.archive.file"
            });
        }
        valid
    });
    broken
}

/// What `check_search_path` asks about a path.
pub(crate) trait PathProbe {
    /// Whether an existing path is a file.
    fn file(&self, path: &Path) -> Option<bool>;
    /// Whether a file opens as an archive.
    fn archive(&self, path: &Path) -> bool;
    /// Why javac cannot read a class path archive.
    fn error(&self, _: &Path) -> Option<&str> {
        None
    }
}

/// Asks the file system.
pub(crate) struct Disk;

impl PathProbe for Disk {
    fn file(&self, path: &Path) -> Option<bool> {
        Some(path.metadata().ok()?.is_file())
    }

    fn archive(&self, path: &Path) -> bool {
        Entry::new(path.to_owned(), 0).archive().is_ok()
    }
}

/// Why `Entry::read` failed.
enum ReadError {
    /// The archive does not open, or the system fails, as with too many open files.
    Failed(String),
    File(Unreadable),
}

/// A class or source file that is there but cannot be read. `cause` is the JDK's exception.
struct Unreadable {
    path: String,
    cause: String,
}

impl From<Unreadable> for String {
    fn from(Unreadable { path, cause }: Unreadable) -> Self {
        format!("{path}: unable to access file: {cause}")
    }
}

impl From<String> for ReadError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<ReadError> for String {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Failed(message) => message,
            ReadError::File(file) => file.into(),
        }
    }
}

/// Whether the file is missing or kept from us, which javac takes as no file or a bad one. Other
/// errors could hide the file that javac finds.
fn file_problem(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::PermissionDenied
    )
}

struct Entry {
    path: PathBuf,
    module_path_name: Option<String>,
    kind: EntryKind,
    archive: Option<Archive>,
    /// The files in each package of a directory. `None` if it cannot be listed.
    directories: HashMap<String, Option<HashSet<String>>>,
    /// Listings read by `prefetch` that no lookup has needed yet.
    listed: HashMap<String, HashSet<String>>,
    prefetched: HashMap<usize, Vec<u8>>,
    /// The equivalent for a directory, keyed by relative file name.
    prefetched_files: HashMap<String, Vec<u8>>,
    /// Classes already decoded by `prefetch`, keyed by binary name.
    decoded: RefCell<HashMap<String, Decoded>>,
}

/// A class decoded on a worker thread and the first bytes of its class file. The remaining bytes
/// have been released.
struct Decoded {
    class: Box<(Class, Option<BadMember>)>,
    header: [u8; 8],
}

// SAFETY: `decode` builds the class solely from the bytes, so all its `Rc`s are private. The whole
// class moves to the thread that uses it.
unsafe impl Send for Decoded {}

/// Private batch output. A module's staged packages can change only when
/// the queue runs that module again. Never cache the user's output tree.
#[derive(Default)]
pub(crate) struct StagedModules {
    roots: Vec<PathBuf>,
    packages: RefCell<HashMap<String, HashSet<String>>>,
}

impl StagedModules {
    pub fn new(output: &Path) -> Rc<Self> {
        Rc::new(Self {
            roots: vec![output.join("classes"), output.join("signatures")],
            packages: RefCell::default(),
        })
    }

    pub fn invalidate(&self, module: &str) {
        self.packages.borrow_mut().remove(module);
    }

    fn paths(&self, module: &str) -> impl Iterator<Item = PathBuf> {
        self.roots.iter().map(move |root| root.join(module))
    }

    fn add_packages(&self, module: &str, packages: &mut HashSet<String>) -> Result<()> {
        let mut cache = self.packages.borrow_mut();
        if !cache.contains_key(module) {
            let mut found = HashSet::default();
            for path in self.paths(module).filter(|path| path.is_dir()) {
                module_path::directory_packages(&path, "", &mut found)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            cache.insert(module.to_owned(), found);
        }
        packages.extend(cache[module].iter().cloned());
        Ok(())
    }
}

enum EntryKind {
    Directory,
    Jar(u8),
    Jmod,
    /// One module of the runtime image `lib/modules`.
    Image {
        image: Arc<image::Image>,
        module: String,
        packages: Arc<HashSet<String>>,
    },
}

impl Entry {
    fn module_name(&self) -> Option<&str> {
        match &self.kind {
            EntryKind::Image { module, .. } => Some(module.as_str()),
            EntryKind::Jmod if self.module_path_name.is_none() => {
                self.path.file_stem().and_then(|s| s.to_str())
            }
            _ => self.module_path_name.as_deref(),
        }
    }

    fn classfile_path(&self, name: &str) -> String {
        match self.kind {
            EntryKind::Directory => self.path.join(name).display().to_string(),
            _ => format!("{}(/{name})", self.path.display()),
        }
    }

    fn new(path: PathBuf, target: u8) -> Self {
        let directory = path.is_dir();
        Self::of(path, directory, target)
    }

    fn of(path: PathBuf, directory: bool, target: u8) -> Self {
        let kind = if directory {
            EntryKind::Directory
        } else if path.extension().is_some_and(|s| s == "jmod") {
            EntryKind::Jmod
        } else {
            EntryKind::Jar(target)
        };
        Self {
            path,
            kind,
            module_path_name: None,
            archive: None,
            directories: HashMap::default(),
            listed: HashMap::default(),
            prefetched: HashMap::default(),
            prefetched_files: HashMap::default(),
            decoded: Default::default(),
        }
    }

    /// Why a file in this directory cannot be read, as `java.nio.file` words it.
    fn unreadable(&self, file: &str, error: std::io::Error) -> Unreadable {
        let root = self.path.canonicalize().unwrap_or_else(|_| self.path.clone());
        let full = root.join(file).display().to_string();
        let cause = match error.kind() {
            ErrorKind::NotFound => format!("java.nio.file.NoSuchFileException: {full}"),
            ErrorKind::PermissionDenied => format!("java.nio.file.AccessDeniedException: {full}"),
            _ => {
                let reason = error.to_string();
                let reason = reason.split(" (os error").next().unwrap();
                let detail = match reason.ends_with("symbolic links") {
                    true => " or unable to access attributes of symbolic link",
                    false => "",
                };
                format!("java.nio.file.FileSystemException: {full}: {reason}{detail}")
            }
        };
        Unreadable {
            path: self.classfile_path(file),
            cause,
        }
    }

    fn read(
        &mut self,
        class_file: &str,
        jmod_file: &str,
    ) -> std::result::Result<Option<Vec<u8>>, ReadError> {
        let member = match &self.kind {
            EntryKind::Image { image, module, .. } => {
                return Ok(image.read(module, class_file)?);
            }
            EntryKind::Jar(_) => class_file,
            EntryKind::Jmod => jmod_file,
            EntryKind::Directory => {
                if let Some(bytes) = self.prefetched_files.remove(class_file) {
                    return Ok(Some(bytes));
                }
                let path = self.path.join(class_file);
                return match fs::read(&path) {
                    Ok(data) => Ok(Some(data)),
                    Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                    Err(e) if file_problem(&e) => {
                        Err(ReadError::File(self.unreadable(class_file, e)))
                    }
                    Err(e) => Err(format!("{}: {e}", path.display()).into()),
                };
            }
        };
        let archive = self.archive()?;
        let Some(index) = archive.index(member) else {
            return Ok(None);
        };
        if let Some(bytes) = self.prefetched.remove(&index) {
            return Ok(Some(bytes));
        }
        let bytes = self.archive.as_ref().unwrap().read(index);
        bytes.map(Some).map_err(|cause| {
            ReadError::File(Unreadable {
                path: self.classfile_path(member),
                cause,
            })
        })
    }

    fn archive(&mut self) -> Result<&mut Archive> {
        if self.archive.is_none() {
            let target = match self.kind {
                EntryKind::Jar(target) => target,
                _ => 0,
            };
            let unreadable = |e: String| format!("error reading {}; {e}", self.path.display());
            self.archive = Some(Archive::open(&self.path, target).map_err(unreadable)?);
        }
        Ok(self.archive.as_mut().unwrap())
    }

    /// The files in a package of a directory. Like javac's `JavacFileManager`, a directory that
    /// cannot be listed is empty, and its subdirectories are looked up all the same.
    fn directory(&mut self, package: &str) -> Result<&HashSet<String>> {
        static EMPTY: std::sync::LazyLock<HashSet<String>> = std::sync::LazyLock::new(Default::default);
        Ok(self.listing(package)?.as_ref().unwrap_or(&EMPTY))
    }

    fn listing(&mut self, package: &str) -> Result<&Option<HashSet<String>>> {
        if !self.directories.contains_key(package) {
            let (parent, name) = package.rsplit_once('/').unwrap_or(("", package));
            let exists = package.is_empty()
                || self
                    .listing(parent)?
                    .as_ref()
                    .is_none_or(|names| names.contains(name));
            let mut names = Some(HashSet::default());
            let listed = self.listed.remove(package);
            if exists {
                let path = self.path.join(package);
                let failed = |e: std::io::Error| format!("{}: {e}", path.display());
                match listed.map_or_else(|| fs::read_dir(&path).map(Err), |names| Ok(Ok(names))) {
                    Ok(Ok(listed)) => names = Some(listed),
                    Ok(Err(files)) => names = Some(file_names(files).map_err(failed)?),
                    Err(e) if e.kind() == ErrorKind::PermissionDenied => names = None,
                    Err(e) if file_problem(&e) => {}
                    Err(e) => return Err(failed(e)),
                }
            }
            self.directories.insert(package.to_owned(), names);
        }
        Ok(&self.directories[package])
    }

    fn contains_class(&mut self, class_file: &str, jmod_file: &str) -> Result<bool> {
        let member = match &self.kind {
            EntryKind::Image {
                image,
                module,
                packages,
            } => {
                let package = class_file.rsplit_once('/').map_or("", |(p, _)| p);
                return Ok(packages.contains(package) && image.contains(module, class_file)?);
            }
            EntryKind::Directory => {
                let (package, file) = class_file.rsplit_once('/').unwrap_or(("", class_file));
                return Ok(self.directory(package)?.contains(file));
            }
            EntryKind::Jmod => jmod_file,
            EntryKind::Jar(_) => class_file,
        };
        Ok(self.archive()?.index(member).is_some())
    }
}

/// The names in a directory, without directories named like class or source files.
fn file_names(files: fs::ReadDir) -> std::io::Result<HashSet<String>> {
    let mut names = HashSet::default();
    for file in files {
        let file = file?;
        if let Ok(name) = file.file_name().into_string()
            && !((name.ends_with(".class") || name.ends_with(".java")) && is_directory(&file))
        {
            names.insert(name);
        }
    }
    Ok(names)
}

/// Asks the file system only about symbolic links.
fn is_directory(file: &fs::DirEntry) -> bool {
    file.file_type()
        .is_ok_and(|kind| kind.is_dir() || kind.is_symlink() && file.path().is_dir())
}

/// Additional threads use more CPU and memory for little gain. Each thread mostly calls `open`.
/// Eight threads save under a millisecond and use 10% more CPU time.
const OPENERS: usize = 6;

/// Distributes jobs among threads, heaviest first.
fn spread_over<T>(mut jobs: Vec<T>, weight: impl Fn(&T) -> usize, limit: usize) -> Vec<Vec<T>> {
    let workers = crate::parallel::available().min(limit);
    jobs.sort_by_key(|job| std::cmp::Reverse(weight(job)));
    let mut buckets: Vec<(usize, Vec<T>)> =
        (0..workers.min(jobs.len())).map(|_| (0, vec![])).collect();
    for job in jobs {
        let bucket = buckets.iter_mut().min_by_key(|b| b.0).unwrap();
        bucket.0 += weight(&job);
        bucket.1.push(job);
    }
    buckets.into_iter().map(|b| b.1).collect()
}

fn in_parallel<T: Send, R: Send>(buckets: Vec<Vec<T>>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    use std::sync::{Mutex, atomic::AtomicUsize, atomic::Ordering};
    let slots: Vec<_> = buckets.into_iter().map(|b| Mutex::new(Some(b))).collect();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut out = vec![];
        while let Some(slot) = slots.get(next.fetch_add(1, Ordering::Relaxed)) {
            let bucket = slot.lock().unwrap().take().unwrap_or_default();
            out.extend(bucket.into_iter().map(&f));
        }
        out
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = (1..slots.len())
            .map_while(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let mut out = work();
        for handle in handles {
            out.extend(handle.join().expect("archive worker panicked"));
        }
        out
    })
}

/// Package names in order, to find those inside another package.
struct PackageNames(Vec<Box<str>>);

impl PackageNames {
    fn new<'n>(names: impl Iterator<Item = &'n str>) -> Self {
        let mut names: Vec<_> = names.collect();
        names.sort_unstable();
        names.dedup();
        Self(names.into_iter().map(Into::into).collect())
    }

    fn contains(&self, package: &str) -> bool {
        self.0.binary_search_by(|name| (**name).cmp(package)).is_ok()
    }

    fn inside(&self, package: &str) -> impl Iterator<Item = &str> {
        let prefix = format!("{package}/");
        let first = self.0.partition_point(|name| **name < *prefix);
        self.0[first..].iter().map(|name| &**name).take_while(move |name| name.starts_with(&prefix))
    }
}

#[derive(Default)]
struct ArchiveIndex {
    packages: HashMap<Box<str>, Vec<usize>>,
    names: std::sync::OnceLock<PackageNames>,
    directories: Vec<usize>,
}

impl ArchiveIndex {
    fn package(name: &str) -> &str {
        name.rsplit_once('/').map_or("", |(package, _)| package)
    }

    fn new(entries: &[Entry]) -> Self {
        let mut index = Self::default();
        let mut archives = vec![];
        let mut images = vec![];
        for (i, entry) in entries.iter().enumerate() {
            if let EntryKind::Image { packages, .. } = &entry.kind {
                images.push((i, packages.iter().map(String::as_str).collect()));
                continue;
            }
            match &entry.archive {
                Some(archive) => archives.push((i, archive, matches!(entry.kind, EntryKind::Jmod))),
                None => index.directories.push(i),
            }
        }
        let mut packages: Vec<(usize, Vec<&str>)> = archives
            .into_iter()
            .map(|(i, archive, jmod)| {
                let packages = archive.packages().filter_map(|package| match jmod {
                    false => Some(package),
                    true if package == "classes" => Some(""),
                    true => package.strip_prefix("classes/"),
                });
                (i, packages.collect())
            })
            .collect();
        packages.extend(images);
        packages.sort_unstable_by_key(|p| p.0);
        for (i, packages) in packages {
            for package in packages {
                index.packages.entry(package.into()).or_default().push(i);
            }
        }
        index
    }

    fn candidates(&self, name: &str) -> impl Iterator<Item = usize> + '_ {
        let mut archives = self
            .packages
            .get(Self::package(name))
            .into_iter()
            .flatten()
            .copied()
            .peekable();
        let mut directories = self.directories.iter().copied().peekable();
        std::iter::from_fn(move || match (archives.peek(), directories.peek()) {
            (Some(a), Some(d)) if d < a => directories.next(),
            (Some(_), _) => archives.next(),
            _ => directories.next(),
        })
    }
}

struct SearchPath {
    preview_classes: Vec<crate::lint::preview::ClassFile>,
    signatures: Option<Signatures>,
    entries: Vec<Entry>,
    binary_count: usize,
    sources: SourcePath,
    index: Option<ArchiveIndex>,
}

/// Patch candidates for one class. A staged binary was already selected
/// during this compilation and is never displaced by implicit sources.
#[derive(Default)]
struct PatchLookup<'a> {
    binary: Option<usize>,
    staged: bool,
    foreign_roots: Option<&'a [PathBuf]>,
}

/// Binary chosen by the class and module search paths. The ct.sym
/// archive returns the signature itself instead of a class path entry.
enum ClassLocation {
    Entry(usize),
    Signature(Vec<u8>),
}

type ClassBytes<'a> = std::result::Result<&'a [u8], Unreadable>;

/// What decides whether a module or the class path provides a package that both hold.
#[derive(Clone, Copy)]
struct Platform<'a> {
    modules: &'a OnceCell<SystemModules>,
    system_count: usize,
    /// The first entry of the class path, after those of the modules.
    class_path: usize,
    /// The sources are in the unnamed module of a modular compilation.
    unnamed: bool,
    legacy_roots: bool,
    legacy_boot: bool,
    hidden: &'a Layered<HashSet<String>>,
}

impl SearchPath {
    fn class_entry(
        &mut self,
        name: &str,
        class_file: &str,
        jmod_file: &str,
        modules: Option<&SystemModules>,
    ) -> Result<Option<usize>> {
        // A second module may contain the same binary name without
        // exporting its package to this reader.
        let eligible = |entry: &Entry| {
            entry.module_path_name.as_ref().is_none_or(|name| {
                modules.is_none_or(|m| m.provides(name, ArchiveIndex::package(class_file)))
            })
        };
        if let Some(index) = &self.index {
            for i in index.candidates(name) {
                if eligible(&self.entries[i]) && self.entries[i].contains_class(class_file, jmod_file)? {
                    return Ok(Some(i));
                }
            }
        } else {
            for (i, entry) in self.entries[..self.binary_count].iter_mut().enumerate() {
                if eligible(entry) && entry.contains_class(class_file, jmod_file)? {
                    return Ok(Some(i));
                }
            }
            self.index = Some(ArchiveIndex::new(&self.entries[..self.binary_count]));
        }
        Ok(None)
    }

    fn index(&mut self) -> Result<&ArchiveIndex> {
        if self.index.is_none() {
            for entry in &mut self.entries[..self.binary_count] {
                if !matches!(entry.kind, EntryKind::Directory | EntryKind::Image { .. }) {
                    entry.archive()?;
                }
            }
            self.index = Some(ArchiveIndex::new(&self.entries[..self.binary_count]));
        }
        Ok(self.index.as_ref().unwrap())
    }

    fn modules<'m>(&mut self, platform: Platform<'m>) -> Result<&'m SystemModules> {
        if platform.modules.get().is_none() {
            let modules = SystemModules::resolve(
                &mut self.entries[..platform.system_count],
                vec![],
                ModuleOptions {
                    legacy_roots: platform.legacy_roots,
                    ..Default::default()
                },
                false,
            )?;
            platform.modules.get_or_init(|| modules);
        }
        Ok(platform.modules.get().unwrap())
    }

    /// javac's `Symtab.lookupPackage` from the unnamed module: a package that a module exports to
    /// it is that module's, and classes of the class path in it are never found.
    fn module_package(&mut self, package: &str, platform: Platform) -> Result<bool> {
        if !platform.unnamed {
            return Ok(false);
        }
        // The index answers for most packages without the module graph.
        if platform.modules.get().is_none() {
            let modules = self.index()?.packages.get(package);
            if modules.is_none_or(|entries| entries[0] >= platform.class_path) {
                return Ok(false);
            }
        }
        Ok(self.modules(platform)?.exports(package))
    }

    /// A package that modules hide from it is the class path's if a class file is there, and the
    /// classes of the modules in it are never found.
    fn class_path_package(&mut self, package: &str, platform: Platform) -> Result<bool> {
        let from = platform.class_path;
        if !platform.unnamed
            || from == self.binary_count
            || platform.modules.get().is_some_and(|m| !m.hides(package))
        {
            return Ok(false);
        }
        self.index()?;
        let Self { index, entries, .. } = self;
        let index = index.as_ref().unwrap();
        let mut held = index
            .packages
            .get(package)
            .is_some_and(|entries| entries.last().is_some_and(|&i| i >= from));
        for &i in &index.directories {
            held = held
                || i >= from
                    && entries[i]
                        .directory(package)?
                        .iter()
                        .any(|n| n.ends_with(".class"));
        }
        Ok(held && self.modules(platform)?.hides(package))
    }

    /// Whether the class path has only `package-info` in a package that it provides, so that
    /// javac's `PackageSymbol.members` is empty.
    fn class_path_info(&mut self, package: &str, platform: Platform) -> Result<bool> {
        if !self.class_path_package(package, platform)? {
            return Ok(false);
        }
        let member = |name: &str| name.ends_with(".class") && name != "package-info.class";
        let Self { index, entries, .. } = self;
        let index = index.as_ref().unwrap();
        for &i in index.packages.get(package).into_iter().flatten() {
            let Some(archive) = entries[i].archive.as_ref().filter(|_| i >= platform.class_path)
            else {
                continue;
            };
            let found = archive.names().any(|name| {
                let file = name.strip_prefix(package).and_then(|n| n.strip_prefix('/'));
                file.is_some_and(|file| !file.contains('/') && member(file))
            });
            if found {
                return Ok(false);
            }
        }
        for &i in index.directories.iter().filter(|&&i| i >= platform.class_path) {
            if entries[i].directory(package)?.iter().any(|name| member(name)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `class_entry` for the class path alone.
    fn class_path_entry(
        &mut self,
        from: usize,
        class_file: &str,
        jmod_file: &str,
    ) -> Result<Option<usize>> {
        self.index()?;
        let name = class_file.strip_suffix(".class").unwrap_or(class_file);
        for i in self.index.as_ref().unwrap().candidates(name) {
            if i >= from && self.entries[i].contains_class(class_file, jmod_file)? {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    fn patch_lookup<'a>(
        &mut self,
        package: &str,
        class_file: &str,
        jmod_file: &str,
        platform: Platform<'a>,
    ) -> Result<PatchLookup<'a>> {
        let Some(graph) = platform.modules.get() else { return Ok(PatchLookup::default()) };
        let patches = graph.binary_patches.iter().filter(|p| p.packages.contains(package));
        let foreign_roots = patches.clone()
            .find(|patch| !patch.roots.iter().any(|p| graph.own_patches.contains(p)))
            .map(|patch| patch.roots.as_slice());
        for patch in patches {
            // The destination can also be a patch root. Its position on the
            // class path must not change the order specified by --patch-module.
            for path in patch.staged.iter().chain(&patch.output).chain(&patch.roots) {
                for i in platform.system_count..self.binary_count {
                    let entry = &mut self.entries[i];
                    if entry.path == *path && entry.contains_class(class_file, jmod_file)? {
                        return Ok(PatchLookup {
                            binary: Some(i),
                            staged: patch.staged.contains(path),
                            foreign_roots,
                        });
                    }
                }
            }
        }
        Ok(PatchLookup { foreign_roots, ..Default::default() })
    }

    /// Resolve patches, platform signatures and ordinary binaries in that
    /// order. Return None for a missing class or a source queued for completion.
    fn class_location(
        &mut self,
        name: &str,
        class_file: &str,
        jmod_file: &str,
        platform: Platform,
    ) -> Result<Option<ClassLocation>> {
        let package = ArchiveIndex::package(name);
        // A patch can replace even a runtime image class or ct.sym
        // signature. Within a patch, sources compete with binaries.
        let patch = self.patch_lookup(package, class_file, jmod_file, platform)?;
        let mut binary = patch.binary;
        if let Some(graph) = platform.modules.get() && !patch.staged {
            let own_source = binary.is_none() && !graph.patching_source
                && !graph.own_patches.is_empty() && !graph.exports(package);
            if (patch.foreign_roots.is_some() || own_source)
                && let Some(i) = self.sources.locate(&mut self.entries, name)?
                && (patch.foreign_roots.is_some_and(|roots| roots.contains(&self.entries[i].path))
                    || graph.own_patches.contains(&self.entries[i].path))
                && self.sources.request(&mut self.entries, name, binary, source_path::Lookup::Patch)?
            {
                return Ok(None);
            }
        }
        // An unrelated source cannot displace a binary patch, even
        // with -Xprefer:source.
        if let Some(i) = binary && patch.foreign_roots.is_some() {
            return Ok(Some(ClassLocation::Entry(i)));
        }
        let mut signature = None;
        if binary.is_none() {
            if let Some(signatures) = &mut self.signatures {
                signature = signatures.read(name)?;
            }
            if signature.is_none() {
                binary = self.class_entry(name, class_file, jmod_file, platform.modules.get())?;
            }
            if signature.is_none() && binary.is_none_or(|i| i >= platform.class_path) {
                if !package.is_empty() && self.module_package(package, platform)? {
                    return Ok(None);
                }
            } else if self.class_path_package(package, platform)? {
                match self.class_path_entry(platform.class_path, class_file, jmod_file)? {
                    Some(i) => (signature, binary) = (None, Some(i)),
                    None => drop(platform.hidden.write().insert(name.to_owned())),
                }
            }
        }
        if let Some(bytes) = signature {
            return Ok(Some(ClassLocation::Signature(bytes)));
        }
        // Unlike modules, an explicit boot class path competes with
        // newer source files, even when the class is a platform class.
        if platform.legacy_boot || binary.is_none_or(|i| i >= platform.system_count) {
            let lookup = match platform.modules.get() {
                Some(graph) if graph.patching_source => source_path::Lookup::PatchedModule(&graph.own_patches),
                _ => source_path::Lookup::Ordinary,
            };
            if self.sources.request(&mut self.entries, name, binary, lookup)? {
                return Ok(None);
            }
        }
        Ok(binary.map(ClassLocation::Entry))
    }

    /// With `decoded`, `read` receives only the first bytes if `Entry::decoded` already holds the
    /// decoded class.
    fn read_class<T>(
        &mut self,
        name: &str,
        platform: Platform,
        decoded: bool,
        read: impl FnOnce(ClassBytes, Option<&Entry>, bool) -> Result<T>,
    ) -> Result<Option<T>> {
        let jmod_file = format!("classes/{name}.class");
        let class_file = &jmod_file["classes/".len()..];
        if !self.sources.patches.is_empty() && let Some(bytes) = self.sources.patches.get(name) {
            return read(Ok(bytes), None, false).map(Some);
        }
        let i = match self.class_location(name, class_file, &jmod_file, platform)? {
            None => return Ok(None),
            Some(ClassLocation::Signature(bytes)) => {
                return read(Ok(&bytes), None, true)
                    .map(Some)
                    .map_err(|e| format!("ct.sym ({name}): {e}"));
            }
            Some(ClassLocation::Entry(i)) => i,
        };
        let entry = &mut self.entries[i];
        let header = entry.decoded.get_mut().get(name).map(|d| d.header.to_vec());
        let bytes = match header.filter(|_| decoded) {
            Some(header) => header,
            None => match entry.read(class_file, &jmod_file).transpose().unwrap_or_else(|| {
                // A symbolic link to nothing.
                let missing = entry.unreadable(class_file, ErrorKind::NotFound.into());
                Err(ReadError::File(missing))
            }) {
                Ok(bytes) => bytes,
                Err(ReadError::File(file)) if i >= platform.system_count => {
                    return read(Err(file), Some(entry), false).map(Some);
                }
                Err(e) => return Err(e.into()),
            },
        };
        if bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbe, 0xff, 0xff])
            && bytes.len() >= 8
            && !self.preview_classes.iter().any(|c| c.name == class_file)
        {
            let full = entry.classfile_path(class_file);
            self.preview_classes.push(crate::lint::preview::ClassFile {
                name: class_file.into(),
                full,
                version: u16::from_be_bytes([bytes[6], bytes[7]]).saturating_sub(44),
            });
        }
        read(Ok(&bytes), Some(entry), i < platform.system_count)
            .map(Some)
            .map_err(|e| format!("{} ({name}): {e}", entry.path.display()))
    }
}

#[derive(Default)]
struct SourceHeader {
    members: HashMap<String, (String, u16)>,
    class: Option<Box<Class>>,
    id: u32,
}

/// Tracks which files read each header so the next name resolution round revisits only readers of
/// replaced headers.
#[derive(Default)]
struct HeaderReads {
    /// File currently reading, or `None` outside name resolution rounds.
    reader: std::cell::Cell<Option<u32>>,
    /// Readers per header ID. Reads for a file are contiguous, so checking the last entry avoids
    /// duplicates.
    readers: RefCell<Vec<Vec<u32>>>,
    /// Headers read during `logged`.
    log: RefCell<Option<Vec<u32>>>,
}

impl HeaderReads {
    fn record(&self, id: u32) {
        let Some(file) = self.reader.get() else {
            return;
        };
        let list = &mut self.readers.borrow_mut()[id as usize];
        if list.last() != Some(&file) {
            list.push(file);
        }
        if let Some(log) = self.log.borrow_mut().as_mut() {
            log.push(id);
        }
    }

    /// Runs `f` and returns the headers it read so subsequent readers can register cached results.
    fn logged<T>(&self, f: impl FnOnce() -> T) -> (T, Box<[u32]>) {
        if self.reader.get().is_none() {
            return (f(), Box::default());
        }
        let outer = self.log.replace(Some(vec![]));
        let value = f();
        let mut read = self.log.replace(outer).unwrap_or_default();
        read.sort_unstable();
        read.dedup();
        if let Some(outer) = self.log.borrow_mut().as_mut() {
            outer.extend(&read);
        }
        (value, read.into())
    }
}

/// Member type and the headers used to find it.
type CachedMemberType = (Option<String>, Box<[u32]>);

/// Names of member types in a class and its supertypes, with the headers used to find them.
struct MemberNames {
    names: HashSet<String>,
    read: Box<[u32]>,
}

pub struct Libraries {
    pub sibling_output: bool,
    pub source_output: Option<crate::output::source::Options>,
    pub stop: crate::phases::StopPolicy,
    pub policy: Option<crate::phases::Policy>,
    /// `-Xpkginfo:always`.
    pub package_info_always: bool,
    /// `--debug=dumpmodifiers=...`.
    pub dump_modifiers: Option<String>,
    pub verbose_resolution: crate::compile::resolution::Options,
    pub deduplicate_lambdas: bool,
    pub dump_lambda_deduplication: bool,
    pub emit_parameters: bool,
    pub debug: crate::classfile::DebugOptions,
    pub compiler_level: u8,
    pub source_level: u8,
    pub target_level: u8,
    pub preview: bool,
    pub fail_complete: Option<String>,
    pub no_system: bool,
    pub concat_mode: crate::compile::ConcatMode,
    /// Null-check the enclosing instance in inner class constructors, as
    /// javac does by default from target 25.
    pub null_check_outer_this: bool,
    /// From javac 18, omit `this$N` if it is never read.
    pub optimize_outer_this: bool,
    modules: OnceCell<SystemModules>,
    /// JARs on the module path that javac rejects, with the key of its error.
    unusable_modules: Vec<(&'static str, PathBuf)>,
    /// The errors that make javac stop once it has resolved the modules.
    pub module_failure: Option<crate::module::Report>,
    /// The error for a class path archive that javac cannot enter sources with.
    pub unusable: Option<String>,
    system_count: usize,
    /// Entries of the system and of the modules on the module path. The class path follows.
    module_count: usize,
    /// Loaded classes of modules in a package that the class path provides, where no source
    /// finds them.
    class_path_hidden: Layered<HashSet<String>>,
    platform_level: u8,
    missing: Layered<HashSet<String>>,
    legacy_packages: RefCell<HashSet<String>>,
    loaded: FxFrozenMap<String, Box<Class>>,
    /// Classes loaded by a forked child. Keeping them here avoids writes to the inherited table.
    loaded_late: FxFrozenMap<String, Box<Class>>,
    unknown_target_classes: RefCell<Vec<String>>,
    pub lint_classfile: bool,
    pub lint_restricted: bool,
    annotation_members: RefCell<Vec<Rc<annotation_members::BinaryAnnotations>>>,
    newer_classes: RefCell<Vec<(String, String)>>,
    bad_classes: FrozenMap<String, Box<BadClassFile>>,
    path: RefCell<SearchPath>,
}

impl Libraries {
    fn loaded(&self, name: &str) -> Option<&Class> {
        self.loaded.get(name).or_else(|| self.loaded_late.get(name))
    }

    pub fn set_fail_complete(&mut self, selected: Option<String>) {
        self.path.get_mut().sources.fail_complete =
            selected.as_ref().map(|name| name.replace('.', "/"));
        self.fail_complete = selected;
    }

    pub(crate) fn read_binary<T>(
        &self,
        name: &str,
        read: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<Option<T>> {
        self.path
            .borrow_mut()
            .read_class(name, self.platform(), false, |bytes, _, _| read(bytes?))
    }

    fn platform(&self) -> Platform<'_> {
        Platform {
            modules: &self.modules,
            system_count: self.system_count,
            class_path: self.module_count,
            unnamed: self.source_level >= 9
                && self.modules.get().is_none_or(|m| m.reader().is_none()),
            legacy_roots: matches!(self.target_level, 9 | 10),
            legacy_boot: self.target_level == 8 && self.no_system,
            hidden: &self.class_path_hidden,
        }
    }

    /// `class_path` gives the class path and the source roots once the platform is set up.
    /// Its argument tells whether the sources belong to a named, non-automatic module.
    pub fn new<'r>(
        class_path: impl FnOnce(bool) -> (ClassPath, &'r [PathBuf]),
        platform: (Option<&Path>, crate::versions::Versions),
        mut options: ModuleOptions,
        preference: SourcePreference,
        raw: bool,
        output: (
            bool,
            crate::classfile::DebugOptions,
            crate::compile::ConcatMode,
        ),
    ) -> Result<Self> {
        let (home, versions) = platform;
        options.legacy_roots = matches!(versions.target, 9 | 10);
        let legacy_boot = options.explicit_boot_path();
        let boot = legacy_boot.then(|| std::mem::take(&mut options.boot_path));
        let platform_version = if legacy_boot {
            Ok(Some(8))
        } else {
            home.map(releases::version).transpose()
        };
        // Without explicit levels on a JDK newer than ravac supports, read the
        // newest supported release from ct.sym, as `--release` would.
        let release = versions.release.or_else(|| {
            (versions.implicit_levels
                && matches!(platform_version, Ok(Some(v)) if v > crate::versions::CURRENT))
            .then_some(crate::versions::CURRENT)
        });
        let platform_level = release
            .or(platform_version.as_ref().ok().copied().flatten())
            .unwrap_or(0);
        // A source module replaces its binary namesake. A patch, in
        // contrast, still needs the original module's classes.
        let own = options.module.as_ref().map(|(name, _)| name.as_str());
        let siblings = std::mem::take(&mut options.siblings);
        let replaced = |name: &str| own == Some(name) || siblings.iter().any(|d| d.name == name);
        let own_base = replaced("java.base");
        let (mut system, signatures, descriptors) = match (home, release, boot) {
            (_, _, Some(paths)) => {
                // These are platform entries, but none has a module descriptor.
                let entries = boot_entries(home, paths)?;
                (entries, None, Some(Vec::new()))
            }
            (Some(home), Some(r), None) if platform_version? != Some(r) => {
                let (symbols, descriptors) = Signatures::open(home, r, replaced)?;
                (vec![], Some(symbols), Some(descriptors))
            }
            (Some(home), _, None) => (platform_entries(home)?, None, None),
            (None, Some(_), None) => return Err("--release requires JAVA_HOME".into()),
            (None, None, None) => (vec![], None, None),
        };
        if own.is_some() || !siblings.is_empty() {
            system.retain(|entry| entry.module_name().is_none_or(|name| !replaced(name)));
        }
        let mut unusable_modules = Vec::new();
        // Upgrades replace entire platform modules, including their descriptors.
        // With --system none they can supply the platform by themselves.
        let mut upgraded = HashSet::default();
        let (mut entries, descriptors) = if options.upgrade_path.is_empty() {
            (system, descriptors)
        } else {
            let mut entries = Vec::new();
            let mut platform = Vec::new();
            for (desc, entry) in module_path::locate(
                &options.upgrade_path, versions.target, &mut unusable_modules,
            )? {
                if own == Some(desc.name.as_str())
                    || options.module_source_path.as_ref()
                        .is_some_and(|layout| layout.contains_module(&desc.name))
                {
                    continue;
                }
                if upgraded.insert(desc.name.clone()) {
                    platform.push(desc);
                    entries.push(entry);
                }
            }
            for mut entry in system {
                let desc = modules::Descriptor::read(&mut entry)
                    .map_err(|e| format!("{}: {e}", entry.path.display()))?;
                if !upgraded.contains(&desc.name) {
                    platform.push(desc);
                    entries.push(entry);
                }
            }
            (entries, Some(platform))
        };
        let system_count = entries.len();
        // A previous invocation may have compiled a sibling source module
        // into the shared output tree. Its classes precede the module path.
        let mut candidates = Vec::new();
        if let (Some(output), Some(layout), Some((own, _))) =
            (&options.module_output, &options.module_source_path, &options.module)
            && let Ok(children) = std::fs::read_dir(output)
        {
            let mut paths: Vec<_> = children.flatten().map(|child| child.path()).collect();
            paths.sort();
            for path in paths {
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
                if name != own && !replaced(name) && layout.current_output(name, &path.join("module-info.class"))
                    && let Ok(Some((module, entry))) =
                        module_path::module(&path, versions.target, &mut Vec::new())
                    && module.name == name
                {
                    candidates.push((module, entry));
                }
            }
        }
        if let Some(output) = &options.module_output {
            for mut desc in siblings {
                let dir = output.join(&desc.name);
                if dir.is_dir() {
                    module_path::directory_packages(&dir, "", &mut desc.packages)
                        .map_err(|e| format!("{}: {e}", dir.display()))?;
                }
                options.staged.add_packages(&desc.name, &mut desc.packages)?;
                let mut entry = Entry::of(dir, true, versions.target);
                entry.module_path_name = Some(desc.name.clone());
                candidates.push((desc, entry));
            }
        }
        let external = module_path::locate(&options.module_path, versions.target, &mut unusable_modules)?;
        candidates.extend(external.into_iter().filter(|(module, _)| {
            // A test descriptor can redeclare a production module on the module path.
            // Its old classes must not suppress implicit compilation of patched sources.
            own != Some(module.name.as_str())
                && options.module_source_path.as_ref()
                    .is_none_or(|layout| !layout.contains_module(&module.name))
        }));
        candidates.retain(|(module, _)| !upgraded.contains(&module.name));
        let (located, located_entries): (Vec<_>, Vec<_>) = candidates.into_iter().unzip();
        let located_names: Vec<_> = located.iter().map(|d| d.name.clone()).collect();
        let compiling_patch = options.patch_reader.is_some();
        let patch_paths = if compiling_patch || options.module.is_none() {
            options.patch_paths()?
        } else {
            Vec::new()
        };
        let staged = options.staged.clone();
        let modules = if let Some(descriptors) = descriptors {
            let modules = SystemModules::from_descriptors(descriptors, located, options, raw)?;
            OnceCell::from(modules)
        } else if !options.roots.is_empty()
            || home.is_none() && located_names.iter().any(|name| name == "java.base")
            || options.limit.is_some()
            || !options.exports.is_empty()
            || !options.patches.is_empty()
            || options.module.is_some()
        {
            OnceCell::from(SystemModules::resolve(&mut entries, located, options, raw)?)
        } else {
            OnceCell::new()
        };
        // Only modules in the module graph contribute classes.
        if let Some(modules) = modules.get() {
            let mut seen = HashSet::default();
            for (entry, name) in located_entries.into_iter().zip(&located_names) {
                if !modules.resolved(name) || !seen.insert(name) {
                    continue;
                }
                for path in staged.paths(name).filter(|path| path.is_dir()) {
                    let mut stage = Entry::of(path, true, versions.target);
                    stage.module_path_name = Some(name.clone());
                    entries.push(stage);
                }
                entries.push(entry);
            }
        }
        let mut module_count = entries.len();
        let named = modules.get().is_some_and(|m| m.reader().is_some());
        let (class_path, source_roots) = class_path(named);
        entries.extend(class_path.entries(versions.target));
        // Keep binary patches out of the unnamed module. When compiling a patch,
        // its own entries also supply packages absent from the original descriptor.
        if !patch_paths.is_empty() {
            let patches: Vec<_> = entries
                .extract_if(module_count.., |entry| patch_paths.contains(&entry.path))
                .collect();
            let at = if compiling_patch { system_count } else { module_count };
            module_count += patches.len();
            entries.splice(at..at, patches);
        }
        let binary_count = entries.len();
        let mut sources = SourcePath::new(
            &mut entries, source_roots, preference, module_count, versions.target,
        );
        if let Some(graph) = modules.get() {
            for (root, packages) in &graph.forward_roots {
                sources.forward(&mut entries, root, packages, versions.target);
            }
        }
        Ok(Self {
            sibling_output: false,
            source_output: None,
            stop: crate::phases::StopPolicy::new(versions.latest),
            null_check_outer_this: false,
            optimize_outer_this: false,
            policy: None,
            package_info_always: false,
            dump_modifiers: None,
            verbose_resolution: Default::default(),
            deduplicate_lambdas: true,
            dump_lambda_deduplication: false,
            system_count,
            module_count,
            class_path_hidden: Layered::default(),
            platform_level,
            modules,
            unusable_modules,
            module_failure: None,
            unusable: None,
            emit_parameters: output.0,
            debug: output.1,
            concat_mode: output.2,
            fail_complete: None,
            no_system: legacy_boot || home.is_none() || own_base || upgraded.contains("java.base"),
            compiler_level: versions.latest,
            source_level: versions.source,
            target_level: versions.target,
            preview: versions.preview,
            legacy_packages: Default::default(),
            missing: Layered::default(),
            loaded: FrozenMap::default(),
            loaded_late: FrozenMap::default(),
            unknown_target_classes: Default::default(),
            lint_classfile: false,
            lint_restricted: false,
            annotation_members: Default::default(),
            newer_classes: Default::default(),
            bad_classes: FrozenMap::default(),
            path: RefCell::new(SearchPath {
                preview_classes: Vec::new(),
                signatures,
                entries,
                sources,
                binary_count,
                index: None,
            }),
        })
    }

    /// Opens archives in parallel and builds the package index. Returns false if an archive failed
    /// to open. The first lookup reports the error.
    pub fn open_archives(&self) -> bool {
        let mut path = self.path.borrow_mut();
        let SearchPath {
            entries,
            binary_count,
            index,
            ..
        } = &mut *path;
        let entries = &mut entries[..*binary_count];
        let closed: Vec<_> = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e.kind {
                _ if e.archive.is_some() => None,
                EntryKind::Jar(target) => Some((i, e.path.clone(), target)),
                EntryKind::Jmod => Some((i, e.path.clone(), 0)),
                _ => None,
            })
            .collect();
        let mut failed = false;
        for (i, archive) in in_parallel(spread_over(closed, |_| 1, OPENERS), |(i, path, target)| {
            (i, Archive::open(&path, target))
        }) {
            match archive {
                Ok(archive) => entries[i].archive = Some(archive),
                Err(_) => failed = true,
            }
        }
        if !failed {
            index.get_or_insert_with(|| ArchiveIndex::new(entries));
        }
        !failed
    }

    /// Opens archives and reads class files for imported names in parallel. This caches
    /// `Entry::read` results. `SearchPath::read_class` still determines search order.
    /// Returns the annotation types without a class file that the read classes mention, with
    /// `-Xlint:classfile`.
    pub fn prefetch(&self, imports: &[String]) -> Vec<String> {
        if !self.open_archives() {
            return Vec::new();
        }
        let mut path = self.path.borrow_mut();
        let SearchPath {
            entries,
            binary_count,
            index,
            signatures,
            ..
        } = &mut *path;
        let entries = &mut entries[..*binary_count];
        let Some(index) = index else { return Vec::new() };
        enum Place<'a> {
            Archive(&'a Archive, &'static str),
            /// Directory and its position among the directories.
            Directory(&'a Path, usize),
            /// Search stops here for images.
            Other,
        }
        enum Loaded {
            Class(Decoded),
            Bytes(Vec<u8>),
        }
        enum Found {
            Member(usize),
            File(Loaded),
        }
        /// A package in one directory of the class path.
        enum Listing {
            Missing,
            Files(HashSet<String>),
            /// Only opening a file tells whether it exists.
            Unreadable,
        }
        let mut directories = vec![];
        let places: Vec<_> = entries
            .iter()
            .map(|entry| match (&entry.archive, &entry.kind) {
                (Some(archive), EntryKind::Jar(_)) => Place::Archive(archive, ""),
                (Some(archive), EntryKind::Jmod) => Place::Archive(archive, "classes/"),
                (None, EntryKind::Directory) => {
                    directories.push(&*entry.path);
                    Place::Directory(&entry.path, directories.len() - 1)
                }
                _ => Place::Other,
            })
            .collect();
        let places = &places;
        // Without `-Xlint:classfile` and `-Xlint:restricted`, decoding depends only on the bytes.
        let bytes_only = Decoding {
            historical_signature: false,
            restricted_visible: false,
            lint_restricted: false,
            source_level: self.source_level,
            compiler_level: self.compiler_level,
            platform_level: self.platform_level,
        };
        let decoding = (!self.lint_classfile && !self.lint_restricted).then_some(bytes_only);
        // Decode on the worker and release the bytes immediately, or retain the bytes for later.
        let lint_classfile = self.lint_classfile;
        let annotations = std::sync::Mutex::new(HashSet::default());
        let load = |bytes: Vec<u8>, name: &str| {
            if lint_classfile {
                let mut references = annotation_members::References::default();
                if decode(&bytes, name, bytes_only, Some(&mut references)).is_ok()
                    && !references.members.is_empty()
                {
                    let types = references.members.into_iter().map(|(ty, _)| ty);
                    annotations.lock().unwrap().extend(types);
                }
            }
            let class = decoding.and_then(|decoding| decode(&bytes, name, decoding, None).ok());
            match class.zip(bytes.first_chunk()) {
                Some((class, &header)) => {
                    let class = Box::new(class);
                    Loaded::Class(Decoded { class, header })
                }
                None => Loaded::Bytes(bytes),
            }
        };
        let workers = crate::parallel::available();
        // Additional threads opening files in the same directory tree queue in the kernel.
        let finders = if directories.is_empty() {
            workers
        } else {
            workers.min(6)
        };
        // List each package once. Most names below are guesses that no file matches.
        let mut packages = HashSet::default();
        if !directories.is_empty() {
            for name in imports {
                for (split, _) in name.rmatch_indices('/') {
                    if !packages.insert(&name[..split]) {
                        break;
                    }
                }
            }
        }
        let list = |package: &str| {
            let list = |root: &&Path| match fs::read_dir(root.join(package)).and_then(file_names) {
                Ok(names) => Listing::Files(names),
                Err(e) if e.kind() == ErrorKind::NotFound => Listing::Missing,
                Err(_) => Listing::Unreadable,
            };
            directories.iter().map(list).collect::<Vec<_>>()
        };
        let buckets = spread_over(packages.into_iter().collect(), |_| 1, finders);
        let listings = in_parallel(buckets, |package| (package, list(package)));
        let listings: HashMap<&str, Vec<Listing>> = listings.into_iter().collect();
        let names = imports
            .chunks(imports.len().div_ceil(finders).max(64))
            .map(|chunk| vec![chunk])
            .collect();
        let found = in_parallel(names, |names| {
            let mut found = vec![];
            let mut seen = HashSet::default();
            let mut binary = String::new();
            let mut member = String::new();
            for name in names {
                let ends = name.char_indices().filter(|c| c.1 == '/').map(|c| c.0);
                let last = name.rfind('/').unwrap_or(0);
                for split in ends {
                    let package = &name[..split];
                    let holders = listings.get(package).map_or(&[][..], |l| l);
                    if !index.packages.contains_key(package)
                        && holders.iter().all(|l| matches!(l, Listing::Missing))
                    {
                        continue;
                    }
                    for end in [name.len(), last] {
                        if end <= split {
                            continue;
                        }
                        binary.clear();
                        binary.push_str(&name[..=split]);
                        for (k, part) in name[split + 1..end].split('/').enumerate() {
                            if k > 0 {
                                binary.push('$');
                            }
                            binary.push_str(part);
                        }
                        if !seen.insert(binary.clone()) {
                            continue;
                        }
                        for i in index.candidates(&binary) {
                            member.clear();
                            match places[i] {
                                Place::Archive(archive, prefix) => {
                                    member.push_str(prefix);
                                    member.push_str(&binary);
                                    member.push_str(".class");
                                    if let Some(member) = archive.index(&member) {
                                        found.push((i, Found::Member(member), binary.clone()));
                                        break;
                                    }
                                }
                                // `Entry::contains_class` determines whether the file belongs in
                                // the search.
                                Place::Directory(path, slot) => {
                                    member.push_str(&binary);
                                    member.push_str(".class");
                                    match &holders[slot] {
                                        Listing::Missing => continue,
                                        Listing::Files(names) if !names.contains(&member[split + 1..]) => continue,
                                        _ => {}
                                    }
                                    match fs::read(path.join(&member)) {
                                        Ok(bytes) => {
                                            let file = Found::File(load(bytes, &binary));
                                            found.push((i, file, binary.clone()));
                                            break;
                                        }
                                        Err(e) if e.kind() == ErrorKind::NotFound => {}
                                        Err(_) => break,
                                    }
                                }
                                Place::Other => break,
                            }
                        }
                    }
                }
            }
            found
        });
        let mut jobs: HashMap<usize, Vec<(usize, String)>> = HashMap::default();
        let mut files = vec![];
        let mut seen = HashSet::default();
        for (i, found, binary) in found.into_iter().flatten() {
            match found {
                Found::Member(member) => {
                    if seen.insert((i, member)) {
                        jobs.entry(i).or_default().push((member, binary));
                    }
                }
                Found::File(loaded) => files.push((i, loaded, binary)),
            }
        }
        let total: usize = jobs.values().map(Vec::len).sum();
        let chunk = total.div_ceil(workers * 2).max(16);
        let mut work = vec![];
        for (i, members) in jobs {
            let archive = entries[i].archive.as_ref().unwrap();
            for part in members.chunks(chunk) {
                work.push((i, archive, part.to_vec()));
            }
        }
        // Each thread gets its own heap, so use fewer threads for small batches of classes.
        let readers = (total / 64).max(1);
        let done = in_parallel(
            spread_over(work, |w| w.2.len(), readers),
            |(i, archive, members)| {
                let mut loaded = Vec::with_capacity(members.len());
                for (member, name) in members {
                    if let Ok(bytes) = archive.read(member) {
                        loaded.push((member, load(bytes, &name), name));
                    }
                }
                (i, loaded)
            },
        );
        let slots: Vec<_> = (0..entries.len())
            .filter(|&i| matches!(entries[i].kind, EntryKind::Directory))
            .filter(|&i| entries[i].archive.is_none())
            .collect();
        for (package, listings) in listings {
            for (&i, listing) in slots.iter().zip(listings) {
                let names = match listing {
                    Listing::Files(names) => names,
                    Listing::Missing => HashSet::default(),
                    Listing::Unreadable => continue,
                };
                let entry = &mut entries[i];
                if !entry.directories.contains_key(package) {
                    entry.listed.insert(package.to_owned(), names);
                }
            }
        }
        for (i, loaded, name) in files {
            let entry = &mut entries[i];
            match loaded {
                Loaded::Class(class) => drop(entry.decoded.get_mut().insert(name, class)),
                Loaded::Bytes(bytes) => {
                    entry
                        .prefetched_files
                        .insert(format!("{name}.class"), bytes);
                }
            }
        }
        for (i, loaded) in done {
            let entry = &mut entries[i];
            for (member, loaded, name) in loaded {
                match loaded {
                    Loaded::Class(class) => drop(entry.decoded.get_mut().insert(name, class)),
                    Loaded::Bytes(bytes) => drop(entry.prefetched.insert(member, bytes)),
                }
            }
        }
        let mut annotations = annotations.into_inner().unwrap();
        annotations.retain(|name| {
            let file = format!("classes/{name}.class");
            let class_file = &file["classes/".len()..];
            let package = ArchiveIndex::package(name);
            !signatures.as_ref().is_some_and(|s| s.has_package(package, |_| true))
                && index
                    .candidates(name)
                    .all(|i| matches!(entries[i].contains_class(class_file, &file), Ok(false)))
        });
        annotations.into_iter().collect()
    }

    pub fn historical_signatures(&self) -> bool {
        self.path.borrow().signatures.is_some()
    }

    pub fn check_package(&self, package: &str) -> Result<()> {
        match self.invisible_package(package, false)? {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }

    /// javac's `package.not.visible` for a package that its module hides from the sources, unless
    /// the class path provides the package.
    pub fn invisible_package(&self, package: &str, raw: bool) -> Result<Option<String>> {
        if self.source_level < 9 {
            return Ok(None);
        }
        let hidden = self.system_modules()?.inaccessible_package(package, raw);
        if hidden.is_some()
            && self
                .path
                .borrow_mut()
                .class_path_package(package, self.platform())?
        {
            return Ok(None);
        }
        Ok(hidden)
    }

    /// `invisible_package` for `import p.*`, which needs a class in the package.
    pub fn invisible_import(&self, package: &str, raw: bool) -> Result<Option<String>> {
        let invisible = self.invisible_package(package, raw)?;
        let platform = self.platform();
        if invisible.is_some() || !self.path.borrow_mut().class_path_info(package, platform)? {
            return Ok(invisible);
        }
        Ok(self.system_modules()?.inaccessible_package(package, raw))
    }

    pub fn system_modules(&self) -> Result<&SystemModules> {
        match self.modules.get() {
            Some(modules) => Ok(modules),
            None => self.path.borrow_mut().modules(self.platform()),
        }
    }

    /// Index only the current module's patch archives, once for all its directives.
    pub fn binary_patches(&self) -> Result<crate::module::BinaryPatches> {
        let mut patches = crate::module::BinaryPatches::default();
        let Some(modules) = self.modules.get().filter(|m| !m.own_patches.is_empty()) else {
            return Ok(patches);
        };
        let mut path = self.path.borrow_mut();
        let end = path.binary_count;
        for entry in &mut path.entries[self.module_count..end] {
            if !modules.own_patches.contains(&entry.path) {
                continue;
            }
            if matches!(entry.kind, EntryKind::Directory) {
                patches.directories.push(entry.path.clone());
                continue;
            }
            for member in entry.archive()?.names() {
                if let Some((package, file)) = member.rsplit_once('/')
                    && let Some(name) = file.strip_suffix(".class")
                    && crate::syntax::valid_identifier(name)
                {
                    patches.classes.entry(package.into()).or_default().insert(name.into());
                }
            }
        }
        Ok(patches)
    }

    pub fn patch_exports(&self, source: &Path) -> Option<&HashSet<String>> {
        self.modules.get()?.patch_exports(source)
    }

    pub fn module_warnings(&self) -> impl Iterator<Item = &String> {
        self.modules.get().into_iter().flat_map(|m| &m.warnings)
    }

    /// javac's errors for the module path and, with `graph`, for the modules it resolves, each
    /// with its key.
    pub fn module_errors(&self, graph: bool, raw: bool) -> Result<Vec<(&'static str, String)>> {
        let unusable = self.unusable_modules.iter().map(|(key, path)| {
            (*key, crate::messages::error_line(raw, key, &[&path.display()]))
        });
        let mut errors: Vec<_> = unusable.collect();
        if graph {
            errors.extend(self.system_modules()?.errors.iter().cloned());
        }
        Ok(errors)
    }

    /// The number of class files loaded with annotations and with a newer version.
    pub fn noted_class_files(&self) -> (usize, usize) {
        (self.annotation_members.borrow().len(), self.newer_classes.borrow().len())
    }

    pub fn report_class_versions(
        &self,
        raw: bool,
        lint: &mut crate::lint::Lint,
        mut error: impl FnMut(String),
    ) {
        let raw = raw && !crate::console::rich();
        let max = u16::from(self.compiler_level) + 44;
        for (name, path) in self.newer_classes.borrow().iter() {
            let key = "compiler.warn.big.major.version";
            lint.expected.report(Some(key));
            if !lint.quiet {
                if lint.warning_count < lint.warning_limit.0 {
                    let message = if raw {
                        format!("- {key}: {name}, {}, {max}", max + 1)
                    } else {
                        crate::lint::warn(false, None, key, &[path, &(max + 1), &max])
                    };
                    lint.preview.warnings.push(message);
                }
                lint.warning_count += 1;
            }
        }
        for class in &self.path.borrow().preview_classes {
            if class.version > u16::from(self.compiler_level) {
                continue;
            }
            if !self.preview {
                error(class.message(false, raw));
            } else if lint.enabled(crate::lint::Category::Preview, false)
                && lint.warning_count < lint.warning_limit.0
            {
                lint.preview.warnings.push(class.message(true, raw));
                lint.warning_count += 1;
            }
        }
    }

    pub fn request_source(&self, name: &str) -> Result<()> {
        let mut path = self.path.borrow_mut();
        let SearchPath { sources, entries, .. } = &mut *path;
        if sources.locate(entries, name)?.is_some() {
            path.read_class(name, self.platform(), true, |_, _, _| Ok(()))?;
        }
        Ok(())
    }

    pub fn install_patch(&self, name: &Path, output: &Path) -> Result<()> {
        let mut path = self.path.borrow_mut();
        let package = name.parent().unwrap();
        let dir = output.join(package);
        if !dir.is_dir() { return Ok(()); }
        for file in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let file = file.map_err(|e| e.to_string())?.path();
            if file.extension().is_some_and(|ext| ext == "class") {
                let member = package.join(file.file_stem().unwrap()).to_string_lossy().replace('\\', "/");
                let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
                self.missing.write().remove(&member);
                path.sources.requested.remove(&member);
                path.sources.patches.insert(member, bytes);
            }
        }
        Ok(())
    }

    pub fn take_sources(&self) -> Vec<(PathBuf, SourceBytes)> {
        std::mem::take(&mut self.path.borrow_mut().sources.pending)
    }

    pub fn pending_source_count(&self) -> usize {
        self.path.borrow().sources.pending.len()
    }

    pub fn discovering(&self) -> bool {
        self.pending_source_count() != 0
    }

    /// Whether no class has been looked up, so that `forget_classes` restores this state.
    pub fn untouched(&mut self) -> bool {
        let noise = self.noise();
        self.loaded.as_mut().is_empty()
            && self.missing.layers().iter().all(|names| names.borrow().is_empty())
            && self.path.borrow().sources.requested.is_empty()
            && [
                noise.preview_classes,
                noise.pending_sources,
                noise.unknown_target_classes,
                noise.annotation_members,
                noise.newer_classes,
                noise.bad_classes,
                noise.legacy_packages,
            ]
            .iter()
            .all(|&n| n == 0)
    }

    /// Forgets loaded classes and requested sources, so that the next round loads them in its own
    /// order.
    pub fn forget_classes(&mut self) {
        // Addresses of the classes may live on in caches.
        std::mem::forget(std::mem::take(&mut self.loaded));
        self.missing.clear();
        self.class_path_hidden.clear();
        self.legacy_packages.get_mut().clear();
        self.unknown_target_classes.get_mut().clear();
        self.annotation_members.get_mut().clear();
        self.newer_classes.get_mut().clear();
        self.bad_classes = FrozenMap::default();
        let path = self.path.get_mut();
        path.preview_classes.clear();
        path.sources.requested.clear();
        path.sources.pending.clear();
    }

    /// Grows when a loaded class file is invalid and changes the result of `is_bad_class`.
    pub fn bad_class_count(&self) -> usize {
        self.bad_classes.len()
    }

    /// State that produces or controls later diagnostics.
    pub fn noise(&self) -> LibraryNoise {
        // Every field is named so that a new one must be classified.
        let Self {
            path,
            unknown_target_classes,
            annotation_members,
            newer_classes,
            bad_classes,
            legacy_packages,
            // Caches and settings.
            sibling_output: _,
            source_output: _,
            stop: _,
            policy: _,
            package_info_always: _,
            dump_modifiers: _,
            verbose_resolution: _,
            deduplicate_lambdas: _,
            dump_lambda_deduplication: _,
            emit_parameters: _,
            debug: _,
            compiler_level: _,
            source_level: _,
            target_level: _,
            preview: _,
            fail_complete: _,
            no_system: _,
            concat_mode: _,
            null_check_outer_this: _,
            optimize_outer_this: _,
            modules: _,
            unusable_modules: _,
            module_failure: _,
            unusable: _,
            system_count: _,
            module_count: _,
            class_path_hidden: _,
            platform_level: _,
            missing: _,
            loaded: _,
            loaded_late: _,
            lint_classfile: _,
            lint_restricted: _,
        } = self;
        let path = path.borrow();
        LibraryNoise {
            preview_classes: path.preview_classes.len(),
            pending_sources: path.sources.pending.len(),
            unknown_target_classes: unknown_target_classes.borrow().len(),
            annotation_members: annotation_members.borrow().len(),
            newer_classes: newer_classes.borrow().len(),
            bad_classes: bad_classes.len(),
            legacy_packages: legacy_packages.borrow().len(),
        }
    }
}

/// Sizes of the `Libraries` state that produces or controls later diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryNoise {
    preview_classes: usize,
    pending_sources: usize,
    unknown_target_classes: usize,
    annotation_members: usize,
    newer_classes: usize,
    bad_classes: usize,
    legacy_packages: usize,
}

impl ClassNoise {
    /// Drops from `now` the binary classes recorded since `self` when reporting them would
    /// print nothing.
    pub fn forgive_annotation_members(&self, now: &mut ClassNoise, classes: &Classes<'_>) {
        let from = self.libraries.annotation_members;
        if now.libraries.annotation_members > from && classes.quiet_annotation_members(from) {
            // Looking up the annotations may have left something else.
            *now = classes.noise();
            now.libraries.annotation_members = from;
        }
    }
}

/// Like `LibraryNoise` for source state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassNoise {
    libraries: LibraryNoise,
    reported_pattern_features: u8,
    preview_uses: usize,
    generate_failed: bool,
    generate_failures: usize,
    compressed_diagnostics: bool,
    qualified_parents: usize,
    preview_errors: usize,
    plain_attr: usize,
    plain_failure: bool,
    lambda_notes: usize,
    lower_errors: usize,
    erasure_errors: usize,
    plain_flow: usize,
    warnings: usize,
    recovered_supers: usize,
    reported_bad_sources: usize,
}

#[derive(Clone, Copy)]
pub enum FieldSearch<'b> {
    Missing,
    Inaccessible(&'b Class, &'b Field),
    Found(&'b Class, &'b Field),
    /// First two fields in javac order, with their declaring classes.
    Ambiguous([(&'b Class, &'b Field); 2]),
}

impl<'b> FieldSearch<'b> {
    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Missing, other) => other,
            (Self::Inaccessible(..), other @ (Self::Found(..) | Self::Ambiguous(..))) => other,
            (Self::Found(a, f), Self::Found(b, g)) if !std::ptr::eq(f, g) => {
                Self::Ambiguous([(a, f), (b, g)])
            }
            (Self::Found(a, f), Self::Ambiguous([first, _])) => Self::Ambiguous([(a, f), first]),
            (best, _) => best,
        }
    }

    pub fn unique(self, name: &str) -> Result<Option<(&'b Class, &'b Field)>> {
        match self {
            Self::Missing | Self::Inaccessible(..) => Ok(None),
            Self::Found(owner, field) => Ok(Some((owner, field))),
            Self::Ambiguous(_) => Err(format!("reference to {name} is ambiguous")),
        }
    }
}

struct LocalMember {
    name: String,
    flags: u16,
    inner_depth: usize,
    generic: bool,
}

pub struct LocalParents {
    inner_depth: usize,
    pub declaration: Type,
    pub types: Vec<Type>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DuplicateMethod {
    Hidden,
    Clash,
}

/// Distinguish a hidden declaration in the unnamed module from its namesake
/// during error recovery. A colon is invalid in a class path lookup.
pub(crate) const SHADOWED_SOURCE: &str = ":unnamed";

/// Lexicographic translation order for pre-nestmate access methods.
/// Calls visit arguments in order, then the receiver, then the method.
/// Before javac 24, lambda bodies follow ordinary members in reverse order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LowerStep {
    Position(usize),
    Receiver,
    Method,
    Lambda(std::cmp::Reverse<usize>),
}

pub struct Classes<'a> {
    pub duplicate_methods: HashMap<(&'a str, usize), DuplicateMethod>,
    pub qualified_parents: Option<RefCell<HashMap<String, Type>>>,
    pub where_clauses: Cell<bool>,
    pub disambiguate_tvars: Cell<bool>,
    /// Simple names from `formatterOptions`. Read them through `simple_names`.
    pub formatter_names: Option<Box<RefCell<crate::diagnostics::names::SimpleNames>>>,
    /// Raw diagnostics formatted like javac's rich formatter, to render them as plain text.
    rich: Cell<bool>,
    rich_names: OnceCell<RefCell<crate::diagnostics::names::SimpleNames>>,
    pub diagnostic_sources: HashMap<&'a str, &'a crate::syntax::unicode::Translated>,
    pub bad_sources: HashMap<String, BadSource>,
    /// Top-level source classes in a package of another module. javac enters them in the unnamed
    /// module, where package lookups never find them.
    pub hidden_sources: crate::hash::HashSet<String>,
    /// Classes of hidden packages that an import names, which javac makes erroneous types.
    pub hidden_imports: crate::hash::HashSet<String>,
    /// Hidden packages that an import on demand names.
    pub hidden_packages: crate::hash::HashSet<String>,
    recovered_supers: FrozenMap<String, Box<Class>>,
    pub recover_missing: bool,
    /// Keep code for classes scheduled before a later body with an unresolved type.
    pub preserve_output: std::cell::Cell<bool>,
    pub entered_with_errors: bool,
    /// How many of `annotation_members` and `newer_classes` were loaded before attribution.
    pub entered_class_files: (usize, usize),
    /// Annotation values had errors; their class files are never written.
    pub annotation_errors: bool,
    pub reported_pattern_features: std::cell::Cell<u8>,
    pub preview_uses: RefCell<crate::hash::HashSet<String>>,
    /// Like `nerrs` in javac's `Gen`, suppress further string limit diagnostics after the first
    /// limit error.
    pub generate_failed: std::cell::Cell<bool>,
    /// Calls that javac's `Gen` cannot generate.
    pub generate_failures: RefCell<Vec<crate::classfile::MissingParameter>>,
    /// javac's `Gen` crashed after such a call.
    pub generate_crashed: std::cell::Cell<bool>,
    pub synthetic_helpers: RefCell<HashMap<String, crate::classfile::synthetic::Helper>>,
    /// javac's `Lower.accessed` symbols by top-level class, which number access methods.
    pub access_numbers: RefCell<HashMap<String, Vec<String>>>,
    pub access_placeholders: std::cell::Cell<usize>,
    pub access_sequence: std::cell::Cell<usize>,
    /// Where javac's `Lower` translates the code being compiled: the source offsets of the
    /// enclosing members from the top-level class down.
    pub lower_path: RefCell<Vec<LowerStep>>,
    /// Position of the current local class group within its enclosing member.
    pub local_lower_path: RefCell<Vec<LowerStep>>,
    /// The `lower_path` and order of each entry of `access_numbers`.
    pub access_positions: RefCell<HashMap<String, Vec<Vec<LowerStep>>>>,
    /// The number each access method gets in `Lower` order, by top-level class.
    pub access_renumbering: RefCell<HashMap<String, Vec<usize>>>,
    /// The `lower_path` at each `access_sequence`.
    pub sequence_paths: RefCell<Vec<Vec<LowerStep>>>,
    /// Private constructors of local classes that javac makes package-private when another
    /// class calls them.
    pub relaxed_constructors: RefCell<crate::hash::HashSet<(String, String)>>,
    /// Access methods first used in each class's lambda bodies, by lambda.
    pub lambda_accesses: RefCell<HashMap<String, Vec<Vec<(String, String, usize)>>>>,
    /// Each local or anonymous class with its member classes, which compile with it, itself last.
    pub local_groups: HashMap<&'a str, Vec<&'a Class>>,
    /// Large source nests in reverse declaration order, grouped by direct owner.
    pub nest_children: HashMap<&'a str, HashMap<&'a str, Vec<&'a Class>>>,
    pub local_hosts: HashMap<&'a str, &'a str>,
    pub local_outputs: RefCell<HashMap<String, crate::compile::ClassOutput>>,
    pub track_keys: bool,
    pub plain_failure: RefCell<Option<(usize, crate::diagnostics::keys::Message)>>,
    /// Duplicate declarations that probes found without reporting them.
    pub hidden_duplicates: std::cell::Cell<usize>,
    pub preview_errors: RefCell<Vec<(usize, String)>>,
    pub plain_attr: RefCell<Vec<(usize, Option<usize>, crate::diagnostics::keys::Message)>>,
    /// Anonymous diamonds whose super call `check_anonymous_super_variables` has checked: the class,
    /// the allocation, and where an error in its target or in that of a call around it is.
    pub anonymous_checks: RefCell<Vec<(usize, usize, Vec<usize>)>>,
    /// Attribution errors reported after the source position in the value, such as a lambda's
    /// target error after its explicit parameter types.
    pub attribution_after: RefCell<HashMap<usize, usize>>,
    /// Source ranges of unresolved receivers and their eager arguments.
    /// Missing types are reported in Enter, other errors in Attr.
    pub failed_receivers: RefCell<Vec<crate::compile::FailedReceiver>>,
    pub resolution_notes: Option<Box<crate::compile::resolution::Notes>>,
    pub lambda_notes: RefCell<Vec<(usize, usize, String, Vec<Type>)>>,
    pub lower_errors: RefCell<Vec<crate::diagnostics::BodyDiagnostic>>,
    pub erasure_errors: RefCell<Vec<(usize, String)>>,
    pub plain_flow: RefCell<Vec<(usize, crate::diagnostics::keys::Message)>>,
    pub lint_unchecked: bool,
    pub rawtypes: bool,
    pub overrides: bool,
    pub lint_cast: bool,
    pub analyzers: crate::lint::Analyzers,
    pub lint_try: bool,
    pub lint_identity: bool,
    pub lint_serial: bool,
    pub warn_serial_access: bool,
    pub serial_scopes: RefCell<HashMap<String, crate::lint::serial::AccessScope>>,
    pub this_escape: Option<Box<RefCell<crate::lint::this_escape::Calls>>>,
    pub lint_divzero: bool,
    pub lint_lossy_conversions: bool,
    pub lint_auxiliary_class: bool,
    /// Whether classes of `jdk.unsupported` are proprietary. `-XDignore.symbol.file` disables it.
    pub lint_proprietary: bool,
    pub free_headers: bool,
    /// javac's `-Xdiags:compact` reports call argument errors as `prob.found.req` at the argument.
    pub compact_method_diagnostics: bool,
    /// Whether a diagnostic was simplified, triggering javac's `compiler.note.compressed.diags`.
    pub compressed_diagnostics: std::cell::Cell<bool>,
    pub warn_forward_reference: bool,
    pub warnings: RefCell<Vec<crate::lint::Warning>>,
    libraries: &'a Libraries,
    headers: HashMap<String, SourceHeader>,
    /// Whether any header may still hold its class. Bodies are compiled after the classes go.
    header_classes: bool,
    /// Static import owners (by address) per field name they and the searched supertypes lack.
    /// Kept only once the headers are gone and classes no longer move.
    no_static_fields: RefCell<HashMap<Box<str>, Vec<usize>>>,
    /// Packages of `headers`, with and without their subpackages, for `headers.len()` entries.
    source_packages: RefCell<(usize, SourcePackages)>,
    header_order: HashMap<String, [usize; 3]>,
    local_members: FxFrozenMap<String, Box<LocalMember>>,
    has_local_members: Cell<bool>,
    missing_member_types: Layered<HashMap<String, HashSet<String>>>,
    member_type_cache: Layered<HashMap<String, HashMap<String, CachedMemberType>>>,
    /// `is_subtype` by target and source. Used only after `bind` fixes the source class hierarchy.
    subtype_cache: Layered<HashMap<String, HashMap<String, bool>>>,
    /// `crate::types::as_super` by target and actual type, under the same conditions.
    pub(crate) super_cache: Layered<HashMap<String, HashMap<Type, Option<Type>>>>,
    /// Captured variables whose bounds refer to each other, for `CapturedType::unfolded`.
    pub(crate) linked_captures: RefCell<Vec<Rc<crate::syntax::CapturedType>>>,
    /// Offsets of each class formal's name and first bound in the class signature, by class
    /// address.
    pub(crate) class_formals: RefCell<HashMap<usize, Rc<[[u32; 4]]>>>,
    /// Parent types of class signatures with their variables unresolved, by class address.
    pub(crate) parent_templates: RefCell<HashMap<usize, Rc<[Option<Type>]>>>,
    /// `Member::adapt` results for `shared_signature`, by member class, method and site.
    pub(crate) adapted_signatures: RefCell<
        HashMap<(usize, usize, Type), Option<Rc<crate::types::Signature>>>,
    >,
    /// Functional method by interface (interface address, owner, method index).
    pub(crate) functional_cache: Layered<HashMap<String, (usize, String, usize)>>,
    /// Bridges the lambda factory creates for an interface: ([interface, method], descriptors).
    pub(crate) bridge_cache: Layered<HashMap<String, KnownBridges>>,
    header_reads: HeaderReads,
    member_names: RefCell<HashMap<String, Option<Rc<MemberNames>>>>,
    pub local_parents: FxFrozenMap<String, Box<LocalParents>>,
    /// A bad class whose supertypes a search asked for. javac fails to complete it there.
    passed_bad_class: RefCell<Option<String>>,
    /// Whether a method, by address, mentions a missing class.
    missing_signatures: RefCell<HashMap<usize, bool>>,
    /// Classes of the class path without missing supertypes.
    whole_classes: RefCell<HashSet<String>>,
    /// A search for a supertype ended at a missing class.
    pub missing_supertype: std::cell::Cell<bool>,
    source: HashMap<&'a str, &'a Class>,
}

impl std::ops::Deref for Classes<'_> {
    type Target = Libraries;

    fn deref(&self) -> &Libraries {
        self.libraries
    }
}

impl<'a> Classes<'a> {
    pub fn missing_type(&self, ty: &Type) -> bool {
        self.recover_missing
            && ty
                .declared_name()
                .is_some_and(|name| self.find(name).is_ok_and(|class| class.is_none()))
    }

    pub fn erroneous_type(&self, ty: &Type) -> Result<bool> {
        Ok(self.recover_missing && ty.erroneous(&|name| Ok(self.find(name)?.is_none()))?)
    }

    pub fn duplicate_method(&self, owner: &Class, method: &Method) -> Option<DuplicateMethod> {
        if self.duplicate_methods.is_empty() {
            return None;
        }
        self.duplicate_methods
            .get(&(owner.name.as_str(), method.source_span.as_deref()?.name))
            .copied()
    }

    pub fn diagnostic_message(
        &self,
        text: String,
        raw: impl FnOnce() -> String,
    ) -> crate::diagnostics::keys::Message {
        let message = crate::diagnostics::keys::Message::from(text);
        if self.track_keys {
            message.with_raw(&raw())
        } else {
            message
        }
    }

    /// Like `Libraries::noise` for source state.
    pub fn noise(&self) -> ClassNoise {
        // Every field is named so that a new one must be classified.
        let Self {
            libraries,
            reported_pattern_features,
            preview_uses,
            generate_failed,
            generate_failures,
            generate_crashed: _,
            compressed_diagnostics,
            qualified_parents,
            preview_errors,
            plain_attr,
            plain_failure,
            lambda_notes,
            lower_errors,
            erasure_errors,
            plain_flow,
            warnings,
            recovered_supers,
            bad_sources,
            // Caches, code generation state and settings.
            anonymous_checks: _,
            hidden_duplicates: _,
            duplicate_methods: _,
            where_clauses: _,
            disambiguate_tvars: _,
            formatter_names: _,
            rich: _,
            rich_names: _,
            diagnostic_sources: _,
            hidden_sources: _,
            hidden_imports: _,
            hidden_packages: _,
            recover_missing: _,
            preserve_output: _,
            entered_with_errors: _,
            entered_class_files: _,
            annotation_errors: _,
            synthetic_helpers: _,
            access_numbers: _,
            access_placeholders: _,
            access_sequence: _,
            lower_path: _,
            local_lower_path: _,
            access_positions: _,
            access_renumbering: _,
            sequence_paths: _,
            relaxed_constructors: _,
            lambda_accesses: _,
            local_groups: _,
            nest_children: _,
            local_hosts: _,
            local_outputs: _,
            track_keys: _,
            attribution_after: _,
            failed_receivers: _,
            resolution_notes: _,
            lint_unchecked: _,
            rawtypes: _,
            overrides: _,
            lint_cast: _,
            analyzers: _,
            lint_try: _,
            lint_identity: _,
            lint_serial: _,
            warn_serial_access: _,
            serial_scopes: _,
            this_escape: _,
            lint_divzero: _,
            lint_lossy_conversions: _,
            lint_auxiliary_class: _,
            lint_proprietary: _,
            free_headers: _,
            compact_method_diagnostics: _,
            warn_forward_reference: _,
            headers: _,
            header_classes: _,
            no_static_fields: _,
            source_packages: _,
            header_order: _,
            local_members: _,
            has_local_members: _,
            missing_member_types: _,
            member_type_cache: _,
            subtype_cache: _,
            super_cache: _,
            linked_captures: _,
            adapted_signatures: _,
            parent_templates: _,
            class_formals: _,
            functional_cache: _,
            bridge_cache: _,
            header_reads: _,
            member_names: _,
            local_parents: _,
            passed_bad_class: _,
            missing_signatures: _,
            missing_supertype: _,
            whole_classes: _,
            source: _,
        } = self;
        ClassNoise {
            libraries: libraries.noise(),
            reported_pattern_features: reported_pattern_features.get(),
            preview_uses: preview_uses.borrow().len(),
            generate_failed: generate_failed.get(),
            generate_failures: generate_failures.borrow().len(),
            compressed_diagnostics: compressed_diagnostics.get(),
            qualified_parents: qualified_parents.as_ref().map_or(0, |p| p.borrow().len()),
            preview_errors: preview_errors.borrow().len(),
            plain_attr: plain_attr.borrow().len(),
            plain_failure: plain_failure.borrow().is_some(),
            lambda_notes: lambda_notes.borrow().len(),
            lower_errors: lower_errors.borrow().len(),
            erasure_errors: erasure_errors.borrow().len(),
            plain_flow: plain_flow.borrow().len(),
            warnings: warnings.borrow().len(),
            recovered_supers: recovered_supers.len(),
            reported_bad_sources: bad_sources.values().filter(|s| s.reported()).count(),
        }
    }

    /// Simple names of javac's rich formatter, when raw diagnostics use them.
    pub fn simple_names(&self) -> Option<&RefCell<crate::diagnostics::names::SimpleNames>> {
        match self.formatter_names.as_deref() {
            None if self.rich.get() => Some(self.rich_names.get_or_init(|| {
                RefCell::new(crate::diagnostics::names::SimpleNames::new(true))
            })),
            names => names,
        }
    }

    /// Whether raw diagnostics are made to be rendered as plain text.
    pub fn plain_from_raw(&self) -> bool {
        self.rich.get()
    }

    pub fn set_rich(&self, rich: bool) {
        self.rich.set(rich);
    }

    /// Whether a compact diagnostic was made, also in the round before the one that prints raw
    /// messages as plain text.
    pub fn compressed(&self) -> bool {
        crate::diagnostics::plain::compressed(self.compressed_diagnostics.get())
    }

    /// `plain_attr_error` for a text that names the fresh variables of an inference.
    pub fn plain_inferred_error(&self, offset: usize, text: String) {
        self.plain_attr_error(offset, text, || "compiler.err.prob.found.req".into());
        if let Some((_, _, message)) = self.plain_attr.borrow_mut().last_mut() {
            message.inferred = true;
        }
    }

    pub fn plain_attr_error(&self, offset: usize, text: String, raw: impl FnOnce() -> String) {
        self.plain_attr.borrow_mut().push((
            offset,
            Some(offset),
            self.diagnostic_message(text, raw),
        ));
    }

    pub fn plain_error(&self, offset: usize, text: String, raw: impl FnOnce() -> String) -> String {
        self.plain_failure
            .replace(Some((offset, self.diagnostic_message(text.clone(), raw))));
        text
    }

    pub fn new(libraries: &'a Libraries) -> Self {
        Self {
            libraries,
            duplicate_methods: Default::default(),
            qualified_parents: None,
            where_clauses: Cell::new(false),
            disambiguate_tvars: Cell::new(false),
            formatter_names: None,
            rich: Cell::new(false),
            rich_names: OnceCell::new(),
            diagnostic_sources: Default::default(),
            bad_sources: Default::default(),
            hidden_sources: Default::default(),
            hidden_imports: Default::default(),
            hidden_packages: Default::default(),
            recovered_supers: FrozenMap::default(),
            recover_missing: false,
            preserve_output: Default::default(),
            entered_with_errors: false,
            entered_class_files: (0, 0),
            annotation_errors: false,
            reported_pattern_features: Default::default(),
            preview_uses: Default::default(),
            generate_failed: Default::default(),
            generate_failures: Default::default(),
            generate_crashed: Default::default(),
            track_keys: false,
            plain_failure: Default::default(),
            hidden_duplicates: Default::default(),
            preview_errors: Default::default(),
            plain_attr: Default::default(),
            anonymous_checks: Default::default(),
            attribution_after: Default::default(),
            failed_receivers: Default::default(),
            erasure_errors: Default::default(),
            lambda_notes: Default::default(),
            resolution_notes: None,
            lower_errors: Default::default(),
            plain_flow: Default::default(),
            synthetic_helpers: Default::default(),
            access_numbers: Default::default(),
            access_placeholders: Default::default(),
            access_sequence: Default::default(),
            lower_path: Default::default(),
            local_lower_path: Default::default(),
            access_positions: Default::default(),
            access_renumbering: Default::default(),
            sequence_paths: Default::default(),
            relaxed_constructors: Default::default(),
            lambda_accesses: Default::default(),
            local_groups: Default::default(),
            nest_children: Default::default(),
            local_hosts: Default::default(),
            local_outputs: Default::default(),
            lint_unchecked: false,
            rawtypes: false,
            overrides: false,
            lint_cast: false,
            analyzers: Default::default(),
            lint_try: false,
            lint_serial: false,
            lint_identity: false,
            warn_serial_access: false,
            serial_scopes: Default::default(),
            this_escape: None,
            lint_divzero: false,
            lint_lossy_conversions: false,
            lint_auxiliary_class: false,
            lint_proprietary: false,
            free_headers: false,
            compact_method_diagnostics: false,
            compressed_diagnostics: Default::default(),
            warn_forward_reference: false,
            warnings: Default::default(),
            headers: HashMap::default(),
            header_classes: false,
            no_static_fields: Default::default(),
            source_packages: Default::default(),
            header_order: HashMap::default(),
            local_members: FxFrozenMap::default(),
            has_local_members: Cell::new(false),
            missing_member_types: Layered::default(),
            member_type_cache: Layered::default(),
            subtype_cache: Layered::default(),
            super_cache: Layered::default(),
            linked_captures: RefCell::default(),
            adapted_signatures: Default::default(),
            parent_templates: Default::default(),
            class_formals: Default::default(),
            functional_cache: Layered::default(),
            bridge_cache: Layered::default(),
            header_reads: HeaderReads::default(),
            member_names: RefCell::default(),
            local_parents: FrozenMap::default(),
            passed_bad_class: Default::default(),
            missing_signatures: Default::default(),
            missing_supertype: Default::default(),
            whole_classes: Default::default(),
            source: HashMap::default(),
        }
    }

    pub fn index_sources(
        &mut self,
        declarations: &[Vec<Declaration>],
        mut classes: HashMap<String, Box<Class>>,
    ) {
        self.member_type_cache.clear();
        self.member_names.get_mut().clear();
        self.headers
            .reserve(declarations.iter().map(Vec::len).sum());
        self.header_classes = true;
        for decl in declarations.iter().flatten() {
            self.headers.entry(decl.name.clone()).or_default().class = classes.remove(&decl.name);
            if let Some(owner) = &decl.owner {
                let simple = &decl.name[owner.len() + 1..];
                self.headers
                    .entry(owner.clone())
                    .or_default()
                    .members
                    .insert(simple.into(), (decl.name.clone(), decl.flags));
            }
        }
        for (id, header) in self.headers.values_mut().enumerate() {
            header.id = id as u32;
        }
        *self.header_reads.readers.get_mut() = vec![vec![]; self.headers.len()];
    }

    /// Records source header reads against `file` until the next call.
    pub fn track_header_reads(&self, file: Option<usize>) {
        self.header_reads.reader.set(file.map(|f| f as u32));
    }

    /// Replaces headers whose supertypes resolved differently and reports whether any changed. Adds
    /// readers of replaced headers to `stale`.
    pub fn refine_headers(
        &mut self,
        classes: HashMap<String, Box<Class>>,
        signatures: bool,
        stale: &mut Vec<usize>,
    ) -> bool {
        let mut changed = false;
        for (name, class) in classes {
            if let Some(header) = self.headers.get_mut(&name)
                && let Some(old) = &header.class
                && (old.parent != class.parent
                    || old.interfaces != class.interfaces
                    || old.signature != class.signature)
            {
                let parents = old.parent != class.parent || old.interfaces != class.interfaces;
                if parents {
                    self.member_type_cache.clear();
                    self.member_names.get_mut().clear();
                }
                changed |= signatures || parents;
                let readers = &mut self.header_reads.readers.get_mut()[header.id as usize];
                stale.extend(readers.drain(..).map(|file| file as usize));
                header.class = Some(class);
            }
        }
        changed
    }

    /// Debugging aid showing the headers `refine_headers` would replace.
    pub fn differing_headers<'c>(&self, classes: &'c HashMap<String, Box<Class>>) -> Vec<&'c str> {
        let mut names: Vec<_> = classes
            .iter()
            .filter(|(name, class)| {
                self.headers
                    .get(*name)
                    .and_then(|h| h.class.as_ref())
                    .is_some_and(|old| {
                        old.parent != class.parent
                            || old.interfaces != class.interfaces
                            || old.signature != class.signature
                    })
            })
            .map(|(name, _)| name.as_str())
            .collect();
        names.sort_unstable();
        names
    }

    pub fn local_member_flags(&self, name: &str) -> Option<u16> {
        self.local_members.get(name).map(|m| m.flags)
    }

    /// `member` is the type of a member class within a local class, whose outer class is not in the
    /// class table either.
    pub fn index_local_parents(
        &self,
        class: &Class,
        member: Option<Type>,
        members: &[Declaration],
    ) -> Result<()> {
        // Before attribution, local types have no entry in the class
        // table. Preserve the enclosing instance depth for annotation
        // paths, including any member types declared inside the local.
        let inner_depth = match self.local_members.get(&class.name) {
            Some(member) => member.inner_depth,
            None => class.hierarchy_sites.as_ref().map_or(0, |s| s.inner_depth),
        };
        for m in members {
            self.has_local_members.set(true);
            let depth = if m.flags & crate::syntax::STATIC != 0 {
                0
            } else {
                1 + m.owner.as_deref().and_then(|n| self.local_members.get(n))
                    .map_or(inner_depth, |owner| owner.inner_depth)
            };
            let member = LocalMember {
                name: m.name.clone(),
                flags: m.flags,
                inner_depth: depth,
                generic: m.generic,
            };
            self.local_members.insert(member.name.clone(), Box::new(member));
        }
        let (declaration, types) = match member {
            Some(declaration) => (declaration, class.declared_parents()),
            None => {
                let declaration = class.declaration_type();
                let types = crate::types::direct_parents(self, class, &declaration)?;
                (declaration, types)
            }
        };
        self.local_parents.insert(
            class.name.clone(),
            Box::new(LocalParents { inner_depth, declaration, types }),
        );
        Ok(())
    }

    pub fn class_arity(&self, name: &str) -> Result<Option<usize>> {
        if let Some(local) = self.local_parents.get(name) {
            return Ok(Some(local.declaration.direct_arguments().len()));
        }
        Ok(self.find(name)?.map(Class::arity))
    }

    pub fn inner_type_depth(&self, name: &str) -> Result<usize> {
        if let Some(local) = self.local_parents.get(name) {
            return Ok(local.inner_depth);
        }
        if let Some(member) = self.local_members.get(name) {
            return Ok(member.inner_depth);
        }
        let mut next = self.find(name)?;
        let mut depth = 0;
        while let Some(owner) = next.and_then(Class::outer_instance) {
            depth += 1;
            next = self.find(owner)?;
        }
        Ok(depth)
    }

    pub fn class_parameters(&self, name: &str) -> Result<crate::syntax::ClassParameters> {
        use crate::syntax::ClassParameters;
        let declared = |current: &str| {
            if current == name { ClassParameters::Declared } else { ClassParameters::Enclosing }
        };
        let mut next = Some(name);
        while let Some(current) = next {
            if let Some(member) = self.local_members.get(current) {
                if member.generic {
                    return Ok(declared(current));
                }
                let outer = current.rsplit_once('$').map(|(outer, _)| outer);
                next = outer.filter(|_| member.flags & crate::syntax::STATIC == 0);
                continue;
            }
            if let Some(local) = self.local_parents.get(current) {
                if !local.declaration.direct_arguments().is_empty() {
                    return Ok(declared(current));
                }
                break;
            }
            let Some(class) = self.find(current)? else {
                break;
            };
            if class
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
            {
                return Ok(declared(current));
            }
            next = class.enclosing_member_type();
        }
        Ok(ClassParameters::None)
    }

    /// Clears lookup caches to limit growth during the body phase. A forked child clears only its
    /// own layer. Most hits occur within related files.
    pub fn trim_caches(&self) {
        self.member_type_cache.trim();
        self.subtype_cache.trim();
        self.super_cache.trim();
    }

    pub(crate) fn member_type(
        &self,
        owner: &str,
        name: &str,
    ) -> std::result::Result<Option<String>, crate::syntax::TypeLookupError> {
        for cache in self.member_type_cache.layers() {
            if let Some((hit, read)) = cache.borrow().get(owner).and_then(|names| names.get(name)) {
                for &id in read {
                    self.header_reads.record(id);
                }
                return Ok(hit.clone());
            }
        }
        // Most lookups concern names absent from both the owner and its supertypes.
        if self.source.is_empty()
            && let Some(names) = self.member_names(owner)
        {
            for &id in &names.read {
                self.header_reads.record(id);
            }
            if !names.names.contains(name) {
                return Ok(None);
            }
        }
        let mut local = false;
        let (matches, read) = self
            .header_reads
            .logged(|| self.member_types_with(owner, name, &mut local));
        let mut matches = matches?;
        if let [(first, _), (second, _), ..] = matches.as_slice() {
            let candidates = [(*first).to_owned(), (*second).to_owned()];
            return Err(crate::syntax::TypeLookupError::Ambiguous(name.to_owned(), candidates));
        }
        let result = matches.pop().map(|(binary, _)| binary.to_owned());
        // Local classes appear during compilation. Cache only fixed owners.
        if !local && (self.headers.contains_key(owner) || self.loaded(owner).is_some()) {
            self.member_type_cache
                .write()
                .entry(owner.to_owned())
                .or_default()
                .insert(name.to_owned(), (result.clone(), read));
        }
        Ok(result)
    }

    /// Names `collect_members` can find from `owner`, or `None` if a local or unknown class is
    /// involved.
    fn member_names(&self, owner: &str) -> Option<Rc<MemberNames>> {
        if let Some(known) = self.member_names.borrow().get(owner) {
            return known.clone();
        }
        let collect = || {
            let mut names = HashSet::default();
            let mut read = vec![];
            let mut seen = HashSet::default();
            let mut pending = vec![owner];
            while let Some(current) = pending.pop() {
                if !seen.insert(current) {
                    continue;
                }
                let class = if let Some(header) = self.headers.get(current) {
                    read.push(header.id);
                    names.extend(header.members.keys().cloned());
                    header.class.as_deref()
                } else if self.local_parents.get(current).is_some() {
                    return None;
                } else {
                    let class = self.find(current).ok()??;
                    let nested = class.nested.iter();
                    let simple = nested.filter_map(|n| n.get(current.len() + 1..));
                    names.extend(simple.map(str::to_owned));
                    Some(class)
                };
                if let Some(class) = class {
                    pending.extend(
                        class
                            .parent
                            .iter()
                            .chain(&class.interfaces)
                            .map(String::as_str),
                    );
                }
            }
            read.sort_unstable();
            read.dedup();
            Some(Rc::new(MemberNames {
                names,
                read: read.into(),
            }))
        };
        let names = collect();
        self.member_names
            .borrow_mut()
            .insert(owner.to_owned(), names.clone());
        names
    }

    pub fn member_types<'b>(&'b self, owner: &'b str, name: &str) -> Result<Vec<(&'b str, u16)>> {
        self.member_types_with(owner, name, &mut false)
    }

    fn member_types_with<'b>(
        &'b self,
        owner: &'b str,
        name: &str,
        local: &mut bool,
    ) -> Result<Vec<(&'b str, u16)>> {
        // Binding fixes the source classes and their inheritance order.
        let bound = !self.source.is_empty();
        if bound
            && self
                .missing_member_types
                .find(owner, |names| names.contains(name).then_some(()))
                .is_some()
        {
            return Ok(Vec::new());
        }
        let mut matches = Vec::new();
        self.collect_members(owner, name, &mut HashSet::default(), &mut matches, local)?;
        if bound && matches.is_empty() {
            self.missing_member_types.update(owner, |names| {
                names.insert(name.to_owned());
            });
        }
        Ok(matches)
    }

    pub fn static_import_types(
        &self,
        owner: &str,
        name: &str,
        package: &str,
    ) -> Result<Vec<String>> {
        let mut members = self.member_types(owner, name)?;
        members.retain(|&(binary, flags)| {
            crate::syntax::statically_importable(flags, binary, package)
        });
        self.order_static_imports(owner, &mut members, |(binary, _)| {
            &binary[..binary.len() - name.len() - 1]
        })?;
        Ok(members
            .into_iter()
            .map(|(binary, _)| binary.to_owned())
            .collect())
    }

    fn order_static_imports<T>(
        &self,
        owner: &str,
        members: &mut [T],
        declaring: impl Fn(&T) -> &str,
    ) -> Result<()> {
        if members.len() > 1
            && let Some(class) = self.find(owner)?
        {
            let mut order = HashMap::default();
            self.static_import_order(class, &mut order, &mut 0)?;
            members.sort_unstable_by_key(|member| order.get(declaring(member)).copied());
        }
        Ok(())
    }

    fn static_import_order<'b>(
        &'b self,
        class: &'b Class,
        order: &mut HashMap<&'b str, usize>,
        next: &mut usize,
    ) -> Result<()> {
        if order.contains_key(class.name.as_str()) {
            return Ok(());
        }
        order.insert(&class.name, 0);
        for parent in class.parent.iter().chain(&class.interfaces) {
            if let Some(parent) = self.find(parent)? {
                self.static_import_order(parent, order, next)?;
            }
        }
        order.insert(&class.name, *next);
        *next += 1;
        Ok(())
    }

    fn collect_members<'b>(
        &'b self,
        owner: &'b str,
        name: &str,
        visiting: &mut HashSet<&'b str>,
        matches: &mut Vec<(&'b str, u16)>,
        local: &mut bool,
    ) -> Result<()> {
        if !visiting.insert(owner) {
            return Ok(());
        }
        let parents: Vec<&str>;
        let direct = if let Some(header) = self.headers.get(owner) {
            self.header_reads.record(header.id);
            parents = self
                .source
                .get(owner)
                .copied()
                .or(header.class.as_deref())
                .into_iter()
                .flat_map(|c| c.parent.iter().chain(&c.interfaces))
                .map(String::as_str)
                .collect();
            header.members.get(name).map(|(n, f)| (n.as_str(), *f))
        } else if self.has_local_members.get()
            && let Some(m) = self.local_members.get(&format!("{owner}${name}"))
        {
            *local = true;
            parents = vec![];
            Some((m.name.as_str(), m.flags))
        } else if let Some(parents_of) = self.local_parents.get(owner) {
            *local = true;
            parents = parents_of
                .types
                .iter()
                .filter_map(Type::declared_name)
                .collect();
            None
        } else if let Some(class) = self.find(owner)? {
            parents = class
                .parent
                .iter()
                .chain(&class.interfaces)
                .map(String::as_str)
                .collect();
            let candidate = class
                .nested
                .iter()
                .find(|n| n.get(owner.len() + 1..) == Some(name));
            if let Some(binary) = candidate {
                self.find(binary)?.map(|c| (c.name.as_str(), c.flags))
            } else {
                None
            }
        } else {
            visiting.remove(owner);
            return Ok(());
        };
        if let Some(member) = direct {
            matches.push(member);
        } else {
            for parent in parents {
                let mut inherited = Vec::new();
                self.collect_members(parent, name, visiting, &mut inherited, local)?;
                for (binary, flags) in inherited {
                    let visible = flags & PRIVATE == 0
                        && (flags & (PUBLIC | PROTECTED) != 0
                            || binary.rsplit_once('/').map(|p| p.0)
                                == owner.rsplit_once('/').map(|p| p.0));
                    if visible && !matches.iter().any(|m| m.0 == binary) {
                        matches.push((binary, flags));
                    }
                }
            }
        }
        visiting.remove(owner);
        Ok(())
    }

    /// javac can load a member type directly from a class file during simple name lookup.
    pub fn package_type_flags(&self, name: &str, mode: PackageLookup) -> Result<Option<u16>> {
        if self.hidden_sources.contains(name) || self.hidden_by_source_package(name) {
            return Ok(None);
        }
        Ok(self
            .find(name)?
            .filter(|_| {
                let invisible = || self.invisible_import(ArchiveIndex::package(name), false);
                !self.class_path_hidden.contains(name)
                    || mode == PackageLookup::OnDemand && matches!(invisible(), Ok(Some(_)))
            })
            .filter(|class| {
                if class.enclosing.is_none() {
                    !class.implicitly_declared()
                } else {
                    mode != PackageLookup::Qualified
                        && !self.headers.contains_key(name)
                        && self.source_class(name).is_none()
                }
            })
            .map(|class| class.flags))
    }

    pub fn resolve_type(&self, imports: &Imports, package: &str, name: &str) -> Result<String> {
        Ok(self
            .resolve_type_with(imports, package, name, &|p| self.check_package(p))?
            .0)
    }

    pub fn resolve_class(
        &self,
        imports: &Imports,
        package: &str,
        name: &str,
    ) -> std::result::Result<Option<&Class>, crate::syntax::TypeLookupError> {
        let (binary, found) =
            self.resolve_type_with(imports, package, name, &|p| self.check_package(p))?;
        if found {
            Ok(self.find(&binary)?)
        } else {
            Ok(None)
        }
    }

    pub fn check_requested_sources(&mut self, declared: impl Fn(&str) -> bool) {
        let path = self.libraries.path.borrow();
        self.bad_sources = path.sources.missing_declarations(&path.entries, declared);
    }

    pub fn resolve_type_with(
        &self,
        imports: &Imports,
        package: &str,
        name: &str,
        check_package: &dyn Fn(&str) -> Result<()>,
    ) -> std::result::Result<(String, bool), crate::syntax::TypeLookupError> {
        imports.resolve_qualified(
            package,
            name,
            &Lookup {
                body: None,
                import_roots: &Default::default(),
                historical_signatures: self.historical_signatures(),
                verify_builtins: self.no_system || self.fail_complete.is_some(),
                bad_class: &|n| self.is_bad_class(n),
                bad_sources: &self.bad_sources,
                print_type: &|t| crate::diagnostics::TypePrinter::new(self).print(t),
                arity: &|n| self.class_arity(n),
                parameters: &|n| self.class_parameters(n),
                has_package: &|p| self.has_package(p, true),
                check_package,
                check_import: check_package,
                package_type: &|n, mode| self.package_type_flags(n, mode),
                flags: &|n| Ok(self.find(n)?.map(|c| c.flags)),
                superclass: &|n| Ok(self.find(n)?.and_then(|c| c.parent.clone())),
                inner_depth: &|n| self.inner_type_depth(n),
                member: &|o, n| self.member_type(o, n),
                import_member: None,
                static_import_types: &|o, n, package| self.static_import_types(o, n, package),
                project: &|ty, owner, entering| {
                    crate::types::as_super_in_header(self, ty, owner, entering)
                },
            },
            None,
            crate::syntax::ImportPhase::Attr,
        )
    }

    pub fn bind(mut self, units: &'a [Class]) -> Result<Self> {
        let mut source = HashMap::default();
        for unit in units {
            if source.insert(unit.name.as_str(), unit).is_some() {
                return Err(format!("duplicate class {}", unit.name));
            }
        }
        if units
            .iter()
            .any(|c| c.anonymous.is_some() || c.local.is_some() && c.flags & STATIC == 0)
        {
            for c in units.iter().rev() {
                let host = if c.anonymous.is_some() || c.local.is_some() && c.flags & STATIC == 0 {
                    Some(c.name.as_str())
                } else {
                    c.enclosing
                        .as_deref()
                        .and_then(|p| self.local_hosts.get(p).copied())
                };
                if let Some(host) = host {
                    self.local_hosts.insert(c.name.as_str(), host);
                    self.local_groups.entry(host).or_default().push(c);
                }
            }
            for members in self.local_groups.values_mut() {
                members.reverse();
            }
        }
        for h in self.headers.values_mut() {
            // Releasing headers takes measurable time in large builds. Serial and batch
            // builds reuse the space for bodies and subsequent modules.
            let class = h.class.take();
            if !self.free_headers {
                std::mem::forget(class);
            }
        }
        self.header_classes = false;
        self.local_parents = FrozenMap::default();
        self.member_type_cache.clear();
        self.subtype_cache.clear();
        self.super_cache.clear();
        self.functional_cache.clear();
        self.bridge_cache.clear();
        self.member_names.get_mut().clear();
        // Each class writer visits its direct children, and the host walks
        // the entire nest again. Leave incomplete nests to normal lookup.
        for host in units.iter().filter(|c| c.nested.len() > 16) {
            if host.nested.iter().all(|name| source.contains_key(name.as_str())) {
                let children = self.nest_children.entry(&host.name).or_default();
                for name in host.nested.iter().rev() {
                    let c = source[name.as_str()];
                    if let Some(owner) = c.enclosing.as_deref() {
                        children.entry(owner).or_default().push(c);
                    }
                }
            }
        }
        self.source = source;
        Ok(self)
    }

    /// Whether the hierarchy is fixed, allowing results that depend only on it to be cached.
    pub(crate) fn hierarchy_bound(&self) -> bool {
        !self.source.is_empty()
    }

    /// Whether classes keep their addresses: the hierarchy is bound and no header holds a class.
    pub(crate) fn classes_settled(&self) -> bool {
        self.hierarchy_bound() && !self.header_classes
    }

    pub fn is_subtype(&self, source: &str, target: &str) -> Result<bool> {
        if source == target || target == "java/lang/Object" {
            return Ok(true);
        }
        let bound = self.hierarchy_bound();
        // After the identity check a source class with no direct interfaces
        // has exactly its parent's supertypes, including the parent itself.
        // Share the cache entry across siblings in large overload sets.
        let key = if bound && source != "java/lang/Object"
            && let Some(class) = self.source_class(source)
            && class.interfaces.is_empty()
            && let Some(parent) = &class.parent
        {
            parent.as_str()
        } else {
            source
        };
        if bound
            && let Some(known) = self
                .subtype_cache
                .find(target, |sources| sources.get(key).copied())
        {
            return Ok(known);
        }
        let result = self.is_subtype_uncached(source, target)?;
        if bound && !self.pass_bad_class(source, target, result)? {
            self.subtype_cache.update(target, |sources| {
                sources.insert(key.to_owned(), result);
            });
        }
        Ok(result)
    }

    /// Before modules, completing a package also enters its parents.
    pub fn record_legacy_package(&self, mut package: &str) {
        if self.source_level >= 9 {
            return;
        }
        let mut seen = self.legacy_packages.borrow_mut();
        while let Some((parent, _)) = package.rsplit_once('/') {
            if !seen.insert(parent.to_owned()) {
                break;
            }
            package = parent;
        }
    }

    pub fn legacy_subpackage_seen(&self, package: &str) -> bool {
        self.source_level < 9
            && (package == "java"
                || self.legacy_packages.borrow().contains(package)
                || self
                    .headers
                    .keys()
                    .any(|n| Self::subpackage_of(ArchiveIndex::package(n), package)))
    }

    fn subpackage_of(child: &str, parent: &str) -> bool {
        child
            .strip_prefix(parent)
            .is_some_and(|tail| tail.starts_with('/'))
    }

    /// Whether a source class is in the package or a subpackage. javac marks these packages as
    /// existing in Enter; others exist only once completed.
    fn source_package(&self, package: &str, include_subpackages: bool) -> bool {
        let mut cache = self.source_packages.borrow_mut();
        if cache.0 != self.headers.len() {
            let mut packages = SourcePackages::default();
            for name in self.headers.keys() {
                let mut prefix = name.as_str();
                let mut direct = true;
                while let Some((outer, _)) = prefix.rsplit_once('/') {
                    if direct {
                        packages.direct.insert(outer.to_owned());
                        direct = false;
                    }
                    if !packages.nested.insert(outer.to_owned()) {
                        break;
                    }
                    prefix = outer;
                }
            }
            *cache = (self.headers.len(), packages);
        }
        let packages = &cache.1;
        if include_subpackages {
            packages.nested.contains(package)
        } else {
            packages.direct.contains(package)
        }
    }

    /// A source package hides a module's unexported package of the same name: javac then sees
    /// only the source classes there.
    fn hidden_by_source_package(&self, name: &str) -> bool {
        name.rsplit_once('/').is_some_and(|(package, simple)| {
            let top = simple.split('$').next().unwrap_or(simple);
            self.source_package(package, false)
                && !self.headers.contains_key(name)
                && !self.headers.contains_key(&format!("{package}/{top}"))
                && self.source_class(name).is_none()
                && self.libraries.check_package(package).is_err()
        })
    }

    pub fn check_package(&self, package: &str) -> Result<()> {
        self.libraries.check_package(package).or_else(|err| {
            if self.source_package(package, false) {
                Ok(())
            } else {
                Err(err)
            }
        })
    }

    pub fn invisible_package(&self, package: &str, raw: bool) -> Result<Option<String>> {
        if self.source_package(package, false) {
            return Ok(None);
        }
        self.libraries.invisible_package(package, raw)
    }

    pub fn invisible_import(&self, package: &str, raw: bool) -> Result<Option<String>> {
        if self.source_package(package, false) {
            return Ok(None);
        }
        self.libraries.invisible_import(package, raw)
    }

    pub fn check_import(&self, package: &str) -> Result<()> {
        match self.invisible_import(package, false)? {
            Some(message) => Err(message),
            None => Ok(()),
        }
    }

    pub fn has_source_package(&self, package: &str) -> bool {
        self.source_package(package, true)
    }

    pub fn has_package(&self, package: &str, include_subpackages: bool) -> Result<bool> {
        if self.source_package(package, include_subpackages) {
            return Ok(true);
        }
        let mut path = self.path.borrow_mut();
        let modules = if self.source_level >= 9 {
            Some(path.modules(self.platform())?)
        } else {
            None
        };
        // A package hidden by its module only exists here if the class path
        // also provides it. This applies equally to ct.sym and the JDK image.
        let visible = |p: &str| modules.is_none_or(|m| !m.hides(p));
        if let Some(signatures) = &path.signatures
            && signatures.has_package(package, |p| (p == package || include_subpackages) && visible(p))
        {
            return Ok(true);
        }
        let exists = |package: &str, entries: &[usize]| {
            entries.last().is_some_and(|&i| i >= self.module_count) || visible(package)
        };
        let SearchPath {
            index,
            entries,
            sources,
            binary_count,
            ..
        } = &mut *path;
        if index.is_none() {
            for entry in &mut entries[..*binary_count] {
                if !matches!(entry.kind, EntryKind::Directory | EntryKind::Image { .. }) {
                    entry.archive()?;
                }
            }
            *index = Some(ArchiveIndex::new(&entries[..*binary_count]));
        }
        let index = index.as_ref().unwrap();
        if index
            .packages
            .get(package)
            .is_some_and(|entries| exists(package, entries))
            || include_subpackages && {
                let names = index.names.get_or_init(|| {
                    PackageNames::new(index.packages.keys().map(|name| &**name))
                });
                names
                    .inside(package)
                    .any(|p| index.packages[p][0] < self.system_count && visible(p))
            }
        {
            return Ok(true);
        }
        for &i in &index.directories {
            if entries[i]
                .directory(package)?
                .iter()
                .any(|n| n.ends_with(".class"))
            {
                return Ok(true);
            }
        }
        sources.has_package(entries, package)
    }

    pub fn resolved_type(&self, ty: &Type) -> Result<bool> {
        match ty {
            Type::Array(inner, _) | Type::Extends(inner) | Type::Super(inner) => {
                self.resolved_type(inner)
            }
            Type::Object(name) => Ok(self.find(name)?.is_some()),
            Type::Parameterized(name, args) => {
                if self.find(name)?.is_none() {
                    return Ok(false);
                }
                for arg in args {
                    if !self.resolved_type(arg)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Ok(true),
        }
    }

    /// The name of a class for raw diagnostics. For plain text, `plain::render` chooses between
    /// the qualified and the simple name.
    pub fn qualified_name(&self, binary: &str) -> String {
        let name = self.display_name(binary, true);
        match self.simple_names().filter(|_| self.rich.get()) {
            Some(names) => {
                crate::diagnostics::notes::named(binary);
                names.borrow().marked(self, binary, &name)
            }
            None => name,
        }
    }

    /// A class symbol in a raw diagnostic, simplified for plain text.
    pub fn symbol_name(&self, binary: &str) -> String {
        if self.simple_names().is_some() {
            crate::diagnostics::TypePrinter::new(self).class_name(binary)
        } else {
            self.qualified_name(binary)
        }
    }

    pub fn display_name(&self, binary: &str, qualified: bool) -> String {
        let mut name = binary;
        let mut members = Vec::new();
        let mut local = None;
        while let Ok(Some(class)) = self.find(name) {
            if let (Some(parent), Some(member)) = (&class.enclosing, &class.member_name) {
                members.push(member.as_str());
                name = parent;
            } else {
                // javac uses only the simple name for a local class.
                local = class.local.as_ref().map(|l| l.name.clone());
                break;
            }
        }
        let mut qualified = local.unwrap_or_else(|| {
            let name = name.strip_suffix(SHADOWED_SOURCE).unwrap_or(name);
            if qualified {
                name.replace('/', ".")
            } else {
                name.rsplit('/').next().unwrap().into()
            }
        });
        for member in members.into_iter().rev() {
            qualified.push('.');
            qualified.push_str(member);
        }
        qualified
    }

    pub fn nest_host<'b>(&'b self, mut class: &'b Class) -> Result<&'b Class> {
        while let Some(owner) = &class.enclosing {
            class = self.get(owner)?;
        }
        Ok(class)
    }

    pub fn member_accessible(&self, caller: &Class, owner: &Class, flags: u16) -> Result<bool> {
        if flags & PUBLIC != 0 {
            return Ok(true);
        }
        if flags & PRIVATE != 0 {
            return Ok(self.nest_host(owner)?.name == self.nest_host(caller)?.name);
        }
        Ok(
            owner.name.rsplit_once('/').map(|p| p.0) == caller.name.rsplit_once('/').map(|p| p.0)
                || flags & PROTECTED != 0 && self.is_subtype(&caller.name, &owner.name)?,
        )
    }

    /// A class path member may name a class which is missing, or is only
    /// available inside a module that does not export the package.
    pub fn missing_binary_result(&self, ty: &Type) -> Result<Option<String>> {
        let mut ty = ty;
        while let Type::Array(element, ..) = ty {
            ty = element;
        }
        let Some(name) = ty.declared_name() else {
            return Ok(None);
        };
        let Some(found) = self.find(name)? else {
            return Ok(Some(name.to_owned()));
        };
        if self.source_level >= 9
            && !found.binary_on_class_path
            && found.source.is_none()
            && let Some((package, _)) = name.rsplit_once('/')
            && self.system_modules()?.hidden_from_class_path(package)
        {
            return Ok(Some(name.to_owned()));
        }
        Ok(None)
    }

    /// javac's `Resolve.isAccessible` for a type viewed from `from` or an enclosing class.
    pub fn type_accessible(&self, class: &Class, from: &Class) -> Result<bool> {
        if class.flags & PUBLIC != 0 {
            if let Some(graph) = self.modules.get()
                && let Some((package, _)) = class.name.rsplit_once('/')
                && graph.hides(package)
                && self.invisible_package(package, true)?.is_some()
            {
                return Ok(false);
            }
            return Ok(true);
        }
        let owner = match &class.enclosing {
            Some(name) => self.get(name)?,
            None => class,
        };
        let mut scope = from;
        loop {
            if self.member_accessible(scope, owner, class.flags)? {
                return Ok(true);
            }
            let Some(enclosing) = &scope.enclosing else {
                return Ok(false);
            };
            scope = self.get(enclosing)?;
        }
    }

    pub fn protected_receiver_accessible(
        &self,
        scope: &Class,
        owner: &Class,
        flags: u16,
        qualifier: &Class,
    ) -> Result<bool> {
        Ok(flags & (STATIC | PROTECTED) != PROTECTED
            || owner.name.rsplit_once('/').map(|p| p.0) == scope.name.rsplit_once('/').map(|p| p.0)
            || self.is_subtype(&qualifier.name, &scope.name)?)
    }

    pub fn protected_scope<'b>(
        &'b self,
        mut scope: &'b Class,
        owner: &Class,
        flags: u16,
        qualifier: &Class,
    ) -> Result<Option<&'b Class>> {
        loop {
            if scope.flags & INTERFACE == 0
                && self.is_subtype(&scope.name, &owner.name)?
                && (flags & STATIC != 0 || self.is_subtype(&qualifier.name, &scope.name)?)
            {
                return Ok(Some(scope));
            }
            let Some(parent) = &scope.enclosing else {
                return Ok(None);
            };
            scope = self.get(parent)?;
        }
    }

    pub fn check_access(
        &self,
        caller: &Class,
        owner: &Class,
        flags: u16,
        name: &str,
    ) -> Result<()> {
        if !self.member_accessible(caller, owner, flags)? {
            let reason = if flags & PRIVATE != 0 {
                "private"
            } else {
                "inaccessible"
            };
            return Err(format!("'{}.{name}' is {reason}", owner.name));
        }
        Ok(())
    }

    pub fn find_field<'b>(
        &'b self,
        owner: &'b Class,
        name: &str,
    ) -> Result<Option<(&'b Class, &'b Field)>> {
        self.search_field(owner, name)?.unique(name)
    }

    /// Looks up a field in the class, then its superclass and interfaces in declaration order.
    /// Fields from two different owners make the lookup ambiguous.
    pub fn search_field<'b>(&'b self, owner: &'b Class, name: &str) -> Result<FieldSearch<'b>> {
        self.search_field_from(owner, name, owner)
    }

    pub fn search_field_from<'b>(
        &'b self,
        owner: &'b Class,
        name: &str,
        caller: &Class,
    ) -> Result<FieldSearch<'b>> {
        self.search_inherited_field(owner, name, caller, Some(owner), true, 0)
    }

    pub fn search_bound_field<'b>(
        &'b self,
        bound: &Type,
        name: &str,
        caller: &Class,
        qualifier: &'b Class,
    ) -> Result<FieldSearch<'b>> {
        if let Some(bounds) = bound.intersection_bounds() {
            let mut best = FieldSearch::Missing;
            for component in bounds {
                best = best.or(self.search_bound_field(component, name, caller, qualifier)?);
                if matches!(best, FieldSearch::Ambiguous(..)) {
                    break;
                }
            }
            return Ok(best);
        }
        let owner = match bound.class_name() {
            Some(name) => self.get(&name)?,
            None => return Ok(FieldSearch::Missing),
        };
        self.search_inherited_field(owner, name, caller, Some(qualifier), true, 1)
    }

    pub fn search_package_field<'b>(
        &'b self,
        owner: &'b Class,
        name: &str,
        caller: &Class,
    ) -> Result<FieldSearch<'b>> {
        self.search_inherited_field(owner, name, caller, None, true, 0)
    }

    pub fn search_super_field<'b>(
        &'b self,
        owner: &'b Class,
        name: &str,
        host: &Class,
    ) -> Result<FieldSearch<'b>> {
        self.search_inherited_field(owner, name, host, Some(host), true, 0)
    }

    pub fn entered_field<'b>(
        &self,
        class: &'b Class,
        name: &str,
        before: Option<usize>,
    ) -> Result<Option<&'b Field>> {
        if before.is_none()
            && !class
                .hierarchy_sites
                .as_ref()
                .is_some_and(|s| s.duplicate_fields)
        {
            return Ok(class.visible_field(name));
        }
        let mut selected = None;
        for field in class.fields.iter().filter(|f| {
            f.name == name
                && !f.hidden_synthetic()
                && before.is_none_or(|limit| f.offset.is_some_and(|p| p < limit))
        }) {
            if selected.is_none()
                || field.flags & (PRIVATE | FINAL) != 0
                || !self.resolved_type(&field.ty)?
            {
                selected = Some(field);
            }
        }
        Ok(selected)
    }

    fn search_inherited_field<'b>(
        &'b self,
        class: &'b Class,
        name: &str,
        caller: &Class,
        qualifier: Option<&Class>,
        same_package_path: bool,
        depth: usize,
    ) -> Result<FieldSearch<'b>> {
        if depth > 1000 {
            return Err(crate::messages::msg!(
                "compiler.err.cyclic.inheritance",
                class.name
            ));
        }
        if let Some(field) = self.entered_field(class, name, None)? {
            let visible = match field.flags & (PUBLIC | PROTECTED | PRIVATE) {
                PRIVATE => depth == 0 && self.member_accessible(caller, class, field.flags)?,
                PROTECTED => {
                    ArchiveIndex::package(&caller.name) == ArchiveIndex::package(&class.name)
                        || if let Some(site) = qualifier {
                            self.protected_scope(caller, class, field.flags, site)?
                                .is_some()
                        } else {
                            false
                        }
                }
                0 => {
                    same_package_path
                        && ArchiveIndex::package(&caller.name) == ArchiveIndex::package(&class.name)
                }
                _ => true,
            };
            return Ok(if visible {
                FieldSearch::Found(class, field)
            } else {
                FieldSearch::Inaccessible(class, field)
            });
        }
        let search = |parent: &str| -> Result<FieldSearch<'b>> {
            if parent == "java/lang/Object" {
                return Ok(FieldSearch::Missing);
            }
            let same_package = same_package_path
                && ArchiveIndex::package(&class.name) == ArchiveIndex::package(parent);
            self.search_inherited_field(
                self.get(parent)?,
                name,
                caller,
                qualifier,
                same_package,
                depth + 1,
            )
        };
        let mut best = match &class.parent {
            Some(parent) => search(parent)?,
            None => FieldSearch::Missing,
        };
        for interface in &class.interfaces {
            if matches!(best, FieldSearch::Ambiguous(..)) {
                break;
            }
            best = best.or(search(interface)?);
        }
        Ok(best)
    }

    pub fn static_import_fields<'b>(
        &'b self,
        owner: &'b Class,
        name: &str,
        package: &str,
    ) -> Result<Vec<(&'b Class, &'b Field)>> {
        let key = (!self.header_classes).then(|| (std::ptr::from_ref(owner) as usize, name));
        if let Some((address, name)) = key
            && self
                .no_static_fields
                .borrow()
                .get(name)
                .is_some_and(|owners| owners.contains(&address))
        {
            return Ok(vec![]);
        }
        let mut fields: Vec<(&Class, &Field)> = Vec::new();
        let mut pending = vec![(owner, true)];
        let mut seen = HashSet::default();
        let mut any = false;
        while let Some((class, same_package_path)) = pending.pop() {
            if !seen.insert((class.name.as_str(), same_package_path)) {
                continue;
            }
            if let Some(field) = self.entered_field(class, name, None)? {
                any = true;
                if crate::syntax::statically_importable(field.flags, &class.name, package)
                    && (same_package_path || field.flags & (PUBLIC | PROTECTED) != 0)
                    && !fields.iter().any(|(_, f)| std::ptr::eq(*f, field))
                {
                    fields.push((class, field));
                }
            } else {
                for parent in class.parent.iter().chain(&class.interfaces) {
                    if let Some(parent) = self.find(parent)? {
                        pending.push((
                            parent,
                            same_package_path
                                && ArchiveIndex::package(&class.name)
                                    == ArchiveIndex::package(&parent.name),
                        ));
                    }
                }
            }
        }
        if !any && let Some((address, name)) = key {
            let mut absent = self.no_static_fields.borrow_mut();
            match absent.get_mut(name) {
                Some(owners) => owners.push(address),
                None => drop(absent.insert(name.into(), vec![address])),
            }
        }
        self.order_static_imports(&owner.name, &mut fields, |(class, _)| &class.name)?;
        Ok(fields)
    }

    pub fn imported_field<'b>(
        &'b self,
        caller: &Class,
        name: &str,
    ) -> Result<Option<(&'b Class, &'b Field)>> {
        self.search_imported_field(caller, name)?.unique(name)
    }

    /// Looks up a statically imported field. javac searches single imports in declaration order and
    /// wildcard imports in reverse. Returns the type from the first import that finds the field.
    pub fn search_imported_field<'b>(
        &'b self,
        caller: &Class,
        name: &str,
    ) -> Result<FieldSearch<'b>> {
        let (search, site) = self.imported_field_with_site(caller, name)?;
        Ok(match (search, site) {
            (FieldSearch::Found(_, field), Some(site)) => FieldSearch::Found(site, field),
            (search, _) => search,
        })
    }

    pub fn imported_field_with_site<'b>(
        &'b self,
        caller: &Class,
        name: &str,
    ) -> Result<(FieldSearch<'b>, Option<&'b Class>)> {
        let package = caller.name.rsplit_once('/').map_or("", |p| p.0);
        let [single, wildcards] = caller.imports.static_sources(name);
        for owners in [
            single.iter().collect::<Vec<_>>(),
            wildcards.iter().rev().collect(),
        ] {
            let mut best: Option<(&Class, &Class, &Field)> = None;
            for owner in owners {
                let Some(import) = self.find(owner)? else {
                    continue;
                };
                for (declaring, field) in self.static_import_fields(import, name, package)? {
                    if let Some((_, first, prior)) = best
                        && !std::ptr::eq(prior, field)
                    {
                        return Ok((
                            FieldSearch::Ambiguous([(first, prior), (declaring, field)]),
                            None,
                        ));
                    }
                    if best.is_none() {
                        best = Some((import, declaring, field));
                    }
                }
            }
            if let Some((import, declaring, field)) = best {
                return Ok((FieldSearch::Found(declaring, field), Some(import)));
            }
        }
        Ok((FieldSearch::Missing, None))
    }

    pub fn recover_supertype(&self, name: &str, interface: bool) -> bool {
        if self.recovered_supers.get(name).is_some() {
            return false;
        }
        self.recovered_supers.insert(
            name.into(),
            Box::new(Class::descriptor(
                name.into(),
                Some("java/lang/Object".into()),
                PUBLIC | if interface { INTERFACE } else { 0 },
                vec![],
                Default::default(),
            )),
        );
        true
    }
    pub fn supertype(&self, owner: &Class, name: &str, interface: bool) -> HierarchyResult<&Class> {
        match self.find(name)? {
            Some(class) => Ok(class),
            None if let Some(class) = self.recovered_supers.get(name) => Ok(class),
            None if self.loaded(&owner.name).is_some() => {
                Err(HierarchyError::Missing(name.into(), interface))
            }
            None => Err(HierarchyError::Other(format!("unknown class '{name}'"))),
        }
    }
    pub fn superclasses(&self, name: &str) -> HierarchyResult<Vec<&Class>> {
        let mut result = vec![];
        let mut seen = HashSet::from_iter([name]);
        let mut owner = self.get(name)?;
        while let Some(name) = owner.parent.as_deref() {
            if name == "java/lang/Object" {
                break;
            }
            if !seen.insert(name) {
                return Err(format!("cyclic superclass {name}").into());
            }
            let class = self.supertype(owner, name, false)?;
            result.push(class);
            owner = class;
        }
        Ok(result)
    }

    /// javac's `outerThisName` is `this$N`, where N counts the outer class's own enclosing
    /// instances. Append `$` on name conflicts.
    pub fn outer_field(&self, class: &Class) -> Result<String> {
        if let Some(name) = class.outer_this.name.get() {
            return Ok(name.clone());
        }
        // javac counts the outer class's enclosing types. A class created before its enclosing
        // instance's constructor call has no outer instance but keeps its lexical enclosing type.
        fn enclosing_type(c: &Class) -> Option<&str> {
            if c.outer_this.early_enclosing.get().is_some()
                || c.anonymous
                    .as_ref()
                    .is_some_and(|a| a.created_before_super.get())
            {
                c.enclosing.as_deref()
            } else {
                c.outer_instance()
            }
        }
        let mut level = 0;
        let mut outer = class.outer_instance();
        while let Some(name) = outer {
            outer = enclosing_type(self.get(name)?);
            if outer.is_some() {
                level += 1;
            }
        }
        let mut name = format!("this${level}");
        while class.fields.iter().any(|f| f.name == name) {
            name.push('$');
        }
        Ok(class.outer_this.name.get_or_init(|| name).clone())
    }

    /// Whether an unread `this$N` can be omitted (javac's `shouldEmitOuterThis`).
    pub fn may_omit_outer_this(&self, class: &Class) -> Result<bool> {
        Ok(self.optimize_outer_this
            && class.outer_instance().is_some()
            && !self.is_subtype(&class.name, "java/io/Serializable")?)
    }

    /// Whether to emit the `this$N` field. Final once all classes have compiled.
    pub fn emits_outer_this(&self, class: &Class) -> Result<bool> {
        Ok(class.outer_instance().is_some()
            && (class.outer_this.used.get() || !self.may_omit_outer_this(class)?))
    }
    /// Local, anonymous or nested in either (javac's `isDirectlyOrIndirectlyLocal`).
    pub fn is_lexically_local<'c>(&'c self, mut class: &'c Class) -> Result<bool> {
        loop {
            if class.local.is_some() || class.anonymous.is_some() {
                return Ok(true);
            }
            let Some(outer) = &class.enclosing else {
                return Ok(false);
            };
            class = self.get(outer)?;
        }
    }
    pub fn get(&self, name: &str) -> Result<&Class> {
        self.find(name)?
            .or_else(|| self.recovered_supers.get(name))
            .ok_or_else(|| format!("unknown class '{name}'"))
    }
    /// javac's `Lower` dropped the class, or one enclosing it, with a dead branch.
    pub fn omitted(&self, class: &Class) -> bool {
        let mut class = class;
        loop {
            if class.anonymous.as_ref().is_some_and(|a| a.omitted.get())
                || class.local.as_ref().is_some_and(|l| l.omitted.get())
            {
                return true;
            }
            match class.enclosing.as_deref().map(|outer| self.find(outer)) {
                Some(Ok(Some(outer))) => class = outer,
                _ => return false,
            }
        }
    }

    pub fn hides_imports(&self) -> bool {
        !self.hidden_imports.is_empty() || !self.hidden_packages.is_empty()
    }

    /// Whether javac makes the class `name` an erroneous type, as an import of it failed.
    pub fn hidden_import(&self, name: &str) -> bool {
        self.hidden_imports.contains(name)
            || self.hidden_packages.contains(ArchiveIndex::package(name))
    }

    /// Whether the class file of `name` has the class `other` in its constant pool.
    pub fn refers_to(&self, name: &str, other: &str) -> Result<bool> {
        let refers = self.path.borrow_mut().read_class(name, self.platform(), false, |bytes, _, _| {
            let Ok(bytes) = bytes else { return Ok(false) };
            let pool = pool(&mut Reader(bytes.get(8..).ok_or("truncated class file")?))?;
            Ok((0..pool.len()).any(|i| pool_class_bytes(&pool, i as u16) == Some(other.as_bytes())))
        })?;
        Ok(refers.unwrap_or(false))
    }

    /// Whether an import on demand of a hidden package names a class `simple`.
    pub fn hidden_on_demand(&self, imports: &Imports, simple: &str) -> Result<bool> {
        for package in imports.on_demand_packages().filter(|p| self.hidden_packages.contains(*p)) {
            let name = format!("{package}/{simple}");
            if self.find_hidden(&name)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn source_classes(&self) -> impl Iterator<Item = &Class> {
        self.source.values().copied()
    }

    pub fn source_class(&self, name: &str) -> Option<&Class> {
        self.source.get(name).copied()
    }
    pub fn find(&self, name: &str) -> Result<Option<&Class>> {
        if let Some(class) = self.source_class(name) {
            return Ok(Some(class));
        }
        if self.header_classes
            && let Some(header) = self.headers.get(name)
            && let Some(class) = &header.class
        {
            self.header_reads.record(header.id);
            return Ok(Some(class));
        }
        if self.hides_imports() && self.hidden_import(name) {
            return Ok(None);
        }
        self.find_hidden(name)
    }

    /// Finds a class that is not declared in the sources, also when a failed import hides it.
    fn find_hidden(&self, name: &str) -> Result<Option<&Class>> {
        if let Some(class) = self.loaded(name) {
            return Ok(Some(class));
        }
        if self.missing.contains(name) {
            return Ok(None);
        }
        if name
            .split('/')
            .any(|part| part.is_empty() || part.contains(['.', '\\', ':']))
        {
            return Err(format!("invalid binary class name '{name}'"));
        }
        let class = self.path.borrow_mut().read_class(
            name,
            self.platform(),
            !self.lint_classfile,
            |bytes, entry, platform| {
                let bytes = match bytes {
                    Ok(bytes) => bytes,
                    Err(Unreadable { path, cause }) => {
                        let member = BadMember::Unreadable(cause);
                        let bad = BadClassFile::Malformed { member, path };
                        self.bad_classes.insert(name.to_owned(), Box::new(bad));
                        let object = Some("java/lang/Object".into());
                        return Ok(Class::descriptor(
                            name.into(),
                            object,
                            PUBLIC,
                            vec![],
                            Default::default(),
                        ));
                    }
                };
                let mut references = self
                    .lint_classfile
                    .then(annotation_members::References::default);
                // Borrow mutably only on a hit. The borrow counter resides on a page inherited by
                // forked children. SAFETY: nothing mutates the table during this read.
                let ready = entry
                    .filter(|_| references.is_none())
                    .filter(|entry| unsafe { (*entry.decoded.as_ptr()).contains_key(name) })
                    .and_then(|entry| entry.decoded.borrow_mut().remove(name));
                let (class, invalid) = match ready {
                    Some(ready) => *ready.class,
                    None => decode(
                        bytes,
                        name,
                        Decoding::new(entry, self.libraries),
                        references.as_mut(),
                    )?,
                };
                if let Some(references) = references.filter(|r| !r.members.is_empty()) {
                    let file = format!("{name}.class");
                    let path = entry.map_or_else(|| file.clone(), |e| e.classfile_path(&file));
                    self.annotation_members.borrow_mut().push(Rc::new(
                        annotation_members::BinaryAnnotations {
                            owner: name.into(),
                            path,
                            references,
                        },
                    ));
                }
                let invalid = if !platform {
                    let minor = u16::from_be_bytes([bytes[4], bytes[5]]);
                    let major = u16::from_be_bytes([bytes[6], bytes[7]]);
                    let max = u16::from(self.compiler_level) + 44;
                    if (major, minor) < (45, 3)
                        || major > max + 1
                        || (major == max + 1 && minor == u16::MAX)
                    {
                        Some(BadMember::Version(major, minor, max))
                    } else {
                        if major == max + 1 && let Some(entry) = entry {
                            self.newer_classes.borrow_mut().push((
                                format!("{}.class", name.rsplit('/').next().unwrap()),
                                entry.classfile_path(&format!("{name}.class")),
                            ));
                        }
                        invalid
                    }
                } else {
                    invalid
                };
                if let Some(member) = invalid {
                    let path = entry.map_or_else(
                        || "ct.sym".into(),
                        |entry| entry.classfile_path(&format!("{name}.class")),
                    );
                    self.bad_classes.insert(
                        name.to_owned(),
                        Box::new(BadClassFile::Malformed { member, path }),
                    );
                }
                let mut class = class;
                class.binary_on_class_path = !platform && entry.is_some_and(|e| e.module_name().is_none());
                Ok(class)
            },
        )?;
        if let Some(mut class) = class {
            if let Some(selected) = &self.fail_complete {
                let fullname = match (&class.enclosing, &class.member_name) {
                    (Some(outer), Some(member)) => {
                        format!("{}.{member}", self.qualified_name(outer))
                    }
                    _ => name.replace('/', "."),
                };
                if selected == &fullname {
                    if let Some(fallback) = bad_class::synthesize(name) {
                        class = fallback;
                    } else if class.member_name.is_some() {
                        self.bad_classes
                            .insert(name.to_owned(), Box::new(BadClassFile::CompletionFailure));
                    } else {
                        self.missing.write().insert(name.into());
                        return Ok(None);
                    }
                }
            }
            self.record_legacy_package(ArchiveIndex::package(name));
            if class
                .definition
                .as_ref()
                .is_some_and(|def| !def.binary_target_checks.is_empty())
            {
                self.unknown_target_classes.borrow_mut().push(name.into());
            }
            let loaded = if crate::parallel::in_child() {
                &self.loaded_late
            } else {
                &self.loaded
            };
            return Ok(Some(loaded.insert(name.into(), Box::new(class))));
        }
        self.missing.write().insert(name.into());
        Ok(None)
    }
}

/// Addresses of the interface and functional method, and the bridge descriptors.
pub(crate) type KnownBridges = ([usize; 2], Vec<String>);

#[derive(Default)]
struct SourcePackages {
    direct: HashSet<String>,
    nested: HashSet<String>,
}

/// Two-layer table. A forked child adds entries to its own layer to avoid writing to inherited
/// tables.
#[derive(Default)]
pub(crate) struct Layered<T> {
    base: RefCell<T>,
    child: RefCell<T>,
}

impl<T: Default> Layered<T> {
    fn layers(&self) -> [&RefCell<T>; 2] {
        [&self.base, &self.child]
    }

    fn write(&self) -> std::cell::RefMut<'_, T> {
        if crate::parallel::in_child() {
            self.child.borrow_mut()
        } else {
            self.base.borrow_mut()
        }
    }

    fn clear(&mut self) {
        *self.base.get_mut() = T::default();
        *self.child.get_mut() = T::default();
    }

}

impl<V> Layered<HashMap<String, V>> {
    /// Clears the current writable layer, keeping its capacity.
    fn trim(&self) {
        self.write().clear();
    }

    pub(crate) fn find<R>(&self, key: &str, read: impl Fn(&V) -> Option<R>) -> Option<R> {
        self.layers()
            .iter()
            .find_map(|layer| layer.borrow().get(key).and_then(&read))
    }

    pub(crate) fn update(&self, key: &str, write: impl FnOnce(&mut V))
    where
        V: Default,
    {
        let mut layer = self.write();
        match layer.get_mut(key) {
            Some(value) => write(value),
            None => write(layer.entry(key.to_owned()).or_default()),
        }
    }
}

impl Layered<HashSet<String>> {
    fn contains(&self, name: &str) -> bool {
        self.layers().iter().any(|set| set.borrow().contains(name))
    }
}

pub fn value_type(desc: &mut &str) -> Option<Type> {
    let ty = match *desc.as_bytes().first()? {
        b'Z' => Type::Boolean,
        b'D' => Type::Double,
        b'F' => Type::Float,
        b'J' => Type::Long,
        b'C' => Type::Char,
        b'B' => Type::Byte,
        b'S' => Type::Short,
        b'I' => Type::Int,
        b'[' => {
            let leaf = desc.trim_start_matches('[');
            let dimensions = desc.len() - leaf.len();
            if dimensions > 255 {
                return None;
            }
            *desc = leaf;
            return Some(value_type(desc)?.array_of(dimensions));
        }
        b'L' => {
            let (name, rest) = desc[1..].split_once(';')?;
            *desc = rest;
            return Some(Type::Object(name.into()));
        }
        _ => return None,
    };
    *desc = &desc[1..];
    Some(ty)
}

fn method_types(desc: &str) -> Option<(Vec<(String, Type)>, Type)> {
    let mut rest = desc.strip_prefix('(')?;
    // Count one parameter per `L…;` or primitive letter. Each `[` prefixes the next type.
    let (mut arity, mut in_class) = (0, false);
    for b in rest.bytes() {
        match b {
            b')' if !in_class => break,
            b';' => in_class = false,
            b'L' if !in_class => {
                in_class = true;
                arity += 1;
            }
            b'[' => {}
            _ if !in_class => arity += 1,
            _ => {}
        }
    }
    let mut params = Vec::with_capacity(arity);
    while !rest.starts_with(')') {
        params.push((String::new(), value_type(&mut rest)?));
    }
    rest = &rest[1..];
    let ret = if rest == "V" {
        Type::Void
    } else {
        let ty = value_type(&mut rest)?;
        if !rest.is_empty() {
            return None;
        }
        ty
    };
    Some((params, ret))
}

fn skip_annotation_values(r: &mut Reader<'_>) -> Result<()> {
    crate::classformat::walk_pairs(r, 0, &mut crate::classformat::Skip)
}

fn skip_element(r: &mut Reader<'_>) -> Result<()> {
    crate::classformat::walk_element(r, &mut crate::classformat::Skip)
}

fn value_based_annotation(data: &[u8], pool: &[Slot<'_>]) -> Result<bool> {
    let mut r = Reader(data);
    for _ in 0..r.u2()? {
        if matches!(
            text(pool, r.u2()?)?.as_ref(),
            "Ljdk/internal/ValueBased;" | "Ljdk/internal/ValueBased+Annotation;"
        ) {
            return Ok(true);
        }
        skip_annotation_values(&mut r)?;
    }
    Ok(false)
}

fn marker_annotation(
    data: &[u8],
    pool: &[Slot<'_>],
    name: &str,
    option: &str,
) -> Result<Option<crate::annotation::Annotation>> {
    let mut r = Reader(data);
    for _ in 0..r.u2()? {
        let desc = text(pool, r.u2()?)?;
        if desc.strip_prefix('L').and_then(|t| t.strip_suffix(';')) != Some(name) {
            skip_annotation_values(&mut r)?;
            continue;
        }
        let mut values = vec![];
        for _ in 0..r.u2()? {
            if text(pool, r.u2()?)? != option {
                skip_element(&mut r)?;
                continue;
            }
            if r.u1()? != b'Z' {
                return Err(format!("invalid @{name}.{option} value"));
            }
            if matches!(pool.get(usize::from(r.u2()?)), Some(Slot::Int(n)) if *n != 0) {
                values.push((option.into(), crate::annotation::Value::Bool(true)));
            }
        }
        return Ok(Some(crate::annotation::Annotation {
            name: name.into(),
            offset: None,
            type_use: None,
            from_component: false,
            bare_array: false,
            inner_depth: 0,
            values,
        }));
    }
    Ok(None)
}

fn annotation_definition(
    data: &[u8],
    pool: &[Slot<'_>],
    definition: &mut Definition,
    platform_level: u8,
) -> Result<()> {
    let mut r = Reader(data);

    for _ in 0..r.u2()? {
        let name = text(pool, r.u2()?)?;
        match name.as_ref() {
            "Ljava/lang/annotation/Documented;" => definition.documented = true,
            "Ljava/lang/annotation/Inherited;" => definition.inherited = true,
            _ => {}
        }
        for _ in 0..r.u2()? {
            let key = text(pool, r.u2()?)?;
            if name == "Ljava/lang/annotation/Retention;" && key == "value" {
                if r.u1()? != b'e' {
                    return Err("invalid @Retention value".into());
                }
                r.u2()?;
                definition.retention = match text(pool, r.u2()?)?.as_ref() {
                    "RUNTIME" => Retention::Runtime,
                    "CLASS" => Retention::Class,
                    "SOURCE" => Retention::Source,
                    _ => return Err("unknown annotation retention".into()),
                };
            } else if name == "Ljava/lang/annotation/Repeatable;" && key == "value" {
                if r.u1()? != b'c' {
                    return Err("invalid @Repeatable container".into());
                }
                definition.set_container(&text(pool, r.u2()?)?)?;
            } else if name == "Ljava/lang/annotation/Target;" && key == "value" {
                if r.u1()? != b'[' {
                    return Err("invalid @Target array".into());
                }
                let mut targets = HashSet::default();
                for _ in 0..r.u2()? {
                    if r.u1()? != b'e'
                        || text(pool, r.u2()?)? != "Ljava/lang/annotation/ElementType;"
                    {
                        return Err("invalid @Target element".into());
                    }
                    let target = text(pool, r.u2()?)?.into_owned();
                    if crate::annotation::target_since(&target).is_none_or(|v| v > platform_level) {
                        definition.binary_target_checks.push(target.clone());
                    }
                    targets.insert(target);
                }
                definition.targets = Some(targets);
            } else {
                skip_element(&mut r)?;
            }
        }
    }
    Ok(())
}

fn pool_class<'a>(pool: &[Slot<'a>], index: u16) -> Result<Cow<'a, str>> {
    let Some(Slot::Class(name)) = pool.get(usize::from(index)) else {
        return Err("invalid class index".into());
    };
    text(pool, *name)
}

/// The undecoded name of the class at `index`.
fn pool_class_bytes<'a>(pool: &[Slot<'a>], index: u16) -> Option<&'a [u8]> {
    let Some(Slot::Class(name)) = pool.get(usize::from(index)) else {
        return None;
    };
    match pool.get(usize::from(*name)) {
        Some(Slot::Utf(bytes)) => Some(bytes),
        _ => None,
    }
}

/// Inputs to `decode` besides the bytes.
#[derive(Clone, Copy)]
struct Decoding {
    historical_signature: bool,
    restricted_visible: bool,
    lint_restricted: bool,
    source_level: u8,
    compiler_level: u8,
    platform_level: u8,
}

impl Decoding {
    fn new(entry: Option<&Entry>, libraries: &Libraries) -> Self {
        // ClassReader resolves the real annotation from the module that declares the method.
        let restricted_visible = libraries.lint_restricted
            && (libraries.source_level < 9
                || entry.is_some_and(|entry| {
                    let module = entry.module_name();
                    module == Some("java.base")
                        || libraries
                            .modules
                            .get()
                            .is_some_and(|m| m.exports_internal_annotations_to(module))
                }));
        Self {
            historical_signature: entry.is_none(),
            restricted_visible,
            lint_restricted: libraries.lint_restricted,
            source_level: libraries.source_level,
            compiler_level: libraries.compiler_level,
            platform_level: libraries.platform_level,
        }
    }
}

fn decode(
    bytes: &[u8],
    expected: &str,
    libraries: Decoding,
    mut annotation_members: Option<&mut annotation_members::References>,
) -> Result<(Class, Option<BadMember>)> {
    let Decoding {
        historical_signature,
        restricted_visible,
        ..
    } = libraries;
    let mut r = Reader(bytes);
    if r.u4()? != 0xcafebabe {
        return Err("invalid class header".into());
    }
    r.bytes(4)?;
    let pool = pool(&mut r)?;
    let flags = r.u2()?;
    let identity = libraries.compiler_level >= 25
        && pool
            .iter()
            .any(|s| annotation_members::identity_descriptor(s, historical_signature));
    let class_name = |i| pool_class(&pool, i).map(Cow::into_owned);
    let this_index = r.u2()?;
    let name = class_name(this_index)?;
    if name != expected {
        return Err(format!("file declares '{name}'"));
    }
    let super_index = r.u2()?;
    let parent = if super_index == 0 {
        None
    } else {
        Some(class_name(super_index)?)
    };
    let interfaces = (0..r.u2()?)
        .map(|_| class_name(r.u2()?))
        .collect::<Result<_>>()?;
    let mut class = Class {
        declaration_type_cache: Default::default(),
        field_index: Default::default(),
        binary_on_class_path: false,
        binary_throws_parameters: vec![],
        source: None,
        outer_this: Default::default(),
        auxiliary: None,
        deprecated: false,
        hierarchy_sites: None,
        sealing: crate::syntax::Sealing::Open,
        initializer_blocks: vec![],
        protected_calls: Default::default(),
        local: None,
        copied_captures: Default::default(),
        free_variable_order: Default::default(),
        anonymous: None,
        components: None,
        member_name: None,
        enclosing: None,
        nested: vec![],
        signature: None,
        annotations: vec![],
        definition: (flags & 0x2000 != 0).then(Box::default),
        name,
        parent,
        interfaces,
        flags,
        imports: Default::default(),
        fields: vec![],
        methods: vec![],
    };
    let mut bad = None;
    let mut field_signatures = Vec::new();
    for is_method in [false, true] {
        let count = usize::from(r.u2()?);
        if is_method {
            class.methods.reserve_exact(count);
        } else {
            class.fields.reserve_exact(count);
        }
        for _ in 0..count {
            let start = bytes.len() - r.0.len();
            let mut binary_metadata = None;
            let mut parameter_annotations = Vec::new();
            let mut identity_parameters = vec![];
            let flags = r.u2()?;
            let name = text(&pool, r.u2()?)?;
            let descriptor = text(&pool, r.u2()?)?;
            let mut binary_signature = None;
            let mut deprecated = false;
            let mut visible = None;
            let mut has_default = false;
            let mut annotations = vec![];
            let mut constant = None;
            let mut exceptions = vec![];
            for _ in 0..r.u2()? {
                let attribute = r.u2()?;
                let length = r.u4()? as usize;
                let data = r.bytes(length)?;
                let attr = text(&pool, attribute)?;
                if let Some(members) = annotation_members.as_deref_mut() {
                    if matches!(
                        attr.as_ref(),
                        "RuntimeVisibleParameterAnnotations"
                            | "RuntimeInvisibleParameterAnnotations"
                    ) {
                        parameter_annotations.push(Reader(data));
                    } else {
                        annotation_members::read(&attr, data, &pool, &mut members.members)?;
                    }
                }
                if identity && is_method {
                    match attr.as_ref() {
                        "RuntimeVisibleTypeAnnotations" => {
                            annotation_members::identity_type_parameters(
                                data,
                                &pool,
                                historical_signature,
                                true,
                                &mut annotations,
                            )?
                        }
                        "RuntimeVisibleParameterAnnotations" => {
                            identity_parameters = annotation_members::identity_parameters(
                                data,
                                &pool,
                                historical_signature,
                            )?
                        }
                        _ => {}
                    }
                }
                if is_method && (attr.starts_with("Runtime") || attr == "MethodParameters") {
                    binary_metadata = std::num::NonZeroUsize::new(start);
                }
                if attr == "RuntimeVisibleAnnotations" {
                    visible = Some(data);
                }
                if attr == "RuntimeInvisibleAnnotations" {
                    annotations.extend(marker_annotation(
                        data,
                        &pool,
                        if historical_signature {
                            crate::lint::preview::SIGNATURE_ANNOTATION
                        } else {
                            crate::lint::preview::PREVIEW_ANNOTATION
                        },
                        "reflective",
                    )?);
                }
                if attr == "Deprecated" {
                    deprecated = true;
                } else if attr == "AnnotationDefault" {
                    has_default = true;
                }
                if attr == "Signature" {
                    binary_signature = Some(Box::<str>::from(text(&pool, Reader(data).u2()?)?));
                } else if is_method
                    && (flags & crate::syntax::VARARGS != 0 && attr == "RuntimeVisibleAnnotations"
                        || libraries.lint_restricted
                            && matches!(
                                attr.as_ref(),
                                "RuntimeVisibleAnnotations" | "RuntimeInvisibleAnnotations"
                            ))
                {
                    let mut r = Reader(data);
                    for _ in 0..r.u2()? {
                        let marker = match text(&pool, r.u2()?)?.as_ref() {
                            "Ljava/lang/SafeVarargs;"
                                if flags & crate::syntax::VARARGS != 0
                                    && attr == "RuntimeVisibleAnnotations" =>
                            {
                                Some("java/lang/SafeVarargs")
                            }
                            "Ljdk/internal/javac/Restricted;" if restricted_visible => {
                                Some("jdk/internal/javac/Restricted")
                            }
                            "Ljdk/internal/javac/Restricted+Annotation;"
                                if libraries.lint_restricted =>
                            {
                                Some("jdk/internal/javac/Restricted")
                            }
                            _ => None,
                        };
                        if let Some(marker) = marker {
                            annotations.push(crate::annotation::Annotation {
                                offset: None,
                                name: marker.into(),
                                values: vec![],
                                type_use: None,
                                from_component: false,
                                bare_array: false,
                                inner_depth: 0,
                            });
                        }
                        skip_annotation_values(&mut r)?;
                    }
                } else if is_method && attr == "Exceptions" {
                    let mut list = Reader(data);
                    for _ in 0..list.u2()? {
                        exceptions.push(class_name(list.u2()?)?);
                    }
                } else if !is_method && attr == "ConstantValue" {
                    let index = usize::from(Reader(data).u2()?);
                    let value = match pool.get(index) {
                        Some(Slot::String(i)) => {
                            Some(Literal::String(text(&pool, *i)?.into_owned()))
                        }
                        Some(Slot::Float(v)) => Some(Literal::Float(*v)),
                        Some(Slot::Double(v)) => Some(Literal::Double(*v)),
                        Some(Slot::Long(v)) => Some(Literal::Long(*v)),
                        Some(Slot::Int(v)) => Some(Literal::Int(*v)),
                        _ => None,
                    };
                    if flags & FINAL != 0 && !descriptor.starts_with('[') {
                        if let Some(name) = descriptor
                            .strip_prefix('L')
                            .and_then(|s| s.strip_suffix(';'))
                            && name != "java/lang/String"
                        {
                            bad.get_or_insert_with(|| BadMember::ConstantType(name.to_owned()));
                        } else {
                            constant = value;
                        }
                    }
                }
            }
            if !parameter_annotations.is_empty()
                && let Some(members) = annotation_members.as_deref_mut()
            {
                annotation_members::read_parameters(
                    &mut parameter_annotations,
                    &pool,
                    &mut members.members,
                )?;
            }
            if deprecated
                && let Some(data) = visible
                && let Some(annotation) =
                    marker_annotation(data, &pool, "java/lang/Deprecated", "forRemoval")?
                        .filter(|a| !a.values.is_empty())
            {
                annotations.push(annotation);
            }
            if is_method {
                if let Some(def) = &mut class.definition
                    && name != "<clinit>"
                    && let Some(ret) = descriptor.strip_prefix("()")
                {
                    def.elements.insert(
                        name.to_string(),
                        Element {
                            offset: None,
                            descriptor: ret.into(),
                            default: if has_default {
                                ElementDefault::Binary
                            } else {
                                ElementDefault::Required
                            },
                        },
                    );
                }
                if let Some((params, ret)) = method_types(&descriptor) {
                    if let Some(signature) =
                        binary_signature.as_deref().filter(|s| s.contains("^T"))
                    {
                        let formals = crate::signature::formals(signature)
                            .map(|(vars, _)| vars)
                            .unwrap_or_default();
                        for thrown in signature.split('^').skip(1) {
                            if let Some(var) =
                                thrown.strip_prefix('T').and_then(|t| t.strip_suffix(';'))
                                && !formals.iter().any(|(name, _)| *name == var)
                                && !class.binary_throws_parameters.iter().any(|s| s == var)
                            {
                                class.binary_throws_parameters.push(var.to_owned());
                            }
                        }
                    }
                    if bad.is_none() && (flags & (PUBLIC | PRIVATE | PROTECTED)).count_ones() > 1 {
                        bad = Some(BadMember::Method(class.methods.len()));
                    }
                    class.methods.push(Method {
                        deprecated,
                        binary_metadata,
                        source_span: None,
                        parameter_annotations: identity_parameters.into(),
                        annotations: annotations.into(),
                        binary_signature,
                        override_site: None,
                        exceptions: exceptions.into(),
                        name: name.into_owned(),
                        flags,
                        final_params: Default::default(),
                        params,
                        ret,
                        body: vec![].into(),
                    });
                }
            } else {
                let mut rest = descriptor.as_ref();
                if let Some(ty) = value_type(&mut rest)
                    && rest.is_empty()
                {
                    if bad.is_none()
                        && ((flags & (PUBLIC | PRIVATE | PROTECTED)).count_ones() > 1
                            || flags & (FINAL | VOLATILE) == FINAL | VOLATILE)
                    {
                        bad = Some(BadMember::Field(class.fields.len()));
                    }
                    if let Some(signature) = binary_signature {
                        field_signatures.push((class.fields.len(), signature));
                    }
                    class.fields.push(Field {
                        offset: None,
                        binary_signature: None,
                        initializer: None,
                        annotations: annotations.into(),
                        name: name.into_owned(),
                        flags,
                        ty,
                        deprecated,
                        constant: constant.map(std::cell::OnceCell::from).unwrap_or_default(),
                    });
                }
            }
        }
    }
    let mut visible = None;
    let mut source_file = None;
    let mut inner_classes = None;
    // A pool may hold several entries for one class, so indices do not identify it.
    let this_bytes = pool_class_bytes(&pool, this_index);
    let is_this = |index: u16| {
        index == this_index
            || pool_class_bytes(&pool, index).is_some_and(|name| Some(name) == this_bytes)
    };
    let member_count = annotation_members.as_ref().map_or(0, |m| m.members.len());
    for _ in 0..r.u2()? {
        let name = text(&pool, r.u2()?)?;
        let len = r.u4()? as usize;
        let data = r.bytes(len)?;
        if let Some(members) = annotation_members.as_deref_mut() {
            annotation_members::read(&name, data, &pool, &mut members.members)?;
        }
        if identity && name == "RuntimeVisibleTypeAnnotations" {
            annotation_members::identity_type_parameters(
                data,
                &pool,
                historical_signature,
                false,
                &mut class.annotations,
            )?;
        }
        if name == "Signature" {
            class.signature = Some(text(&pool, Reader(data).u2()?)?.into_owned());
        } else if name == "Deprecated" {
            class.deprecated = true;
        } else if name == "SourceFile" {
            source_file = Some(text(&pool, Reader(data).u2()?)?.into_owned());
        } else if name == "Record" {
            let mut entries = Reader(data);
            let mut components = vec![];
            for _ in 0..entries.u2()? {
                let name = text(&pool, entries.u2()?)?.into_owned();
                let descriptor = text(&pool, entries.u2()?)?;
                let ty = value_type(&mut descriptor.as_ref()).ok_or("invalid record component")?;
                components.push(crate::syntax::RecordComponent {
                    name,
                    offset: None,
                    type_offset: 0,
                    ty,
                    annotations: vec![],
                    varargs: false,
                });
                for _ in 0..entries.u2()? {
                    let name = entries.u2()?;
                    let len = entries.u4()? as usize;
                    let data = entries.bytes(len)?;
                    if libraries.source_level >= 16
                        && let Some(members) = annotation_members.as_deref_mut()
                    {
                        annotation_members::read(
                            &text(&pool, name)?,
                            data,
                            &pool,
                            &mut members.members,
                        )?;
                    }
                }
            }
            class.components = Some(components);
        } else if name == "PermittedSubclasses" {
            let mut entries = Reader(data);
            let names = (0..entries.u2()?)
                .map(|_| class_name(entries.u2()?))
                .collect::<Result<_>>()?;
            class.sealing = crate::syntax::Sealing::Sealed(names);
        } else if name == "EnclosingMethod" {
            class.enclosing = Some(class_name(Reader(data).u2()?)?);
        } else if name == "InnerClasses" {
            inner_classes = Some(data);
            let mut entries = Reader(data);
            for _ in 0..entries.u2()? {
                let inner = entries.u2()?;
                let outer = entries.u2()?;
                let simple = entries.u2()?;
                let flags = entries.u2()?;
                if is_this(inner) {
                    if simple != 0 {
                        let name = text(&pool, simple)?.into_owned();
                        if outer != 0 {
                            class.enclosing = Some(class_name(outer)?);
                            class.member_name = Some(name);
                        } else {
                            class.local = Some(Box::new(crate::syntax::LocalClass {
                                name,
                                ..Default::default()
                            }));
                        }
                    }
                    let mask = PUBLIC | PRIVATE | PROTECTED | STATIC;
                    class.flags = (class.flags & !mask) | (flags & mask);
                } else if is_this(outer) && simple != 0 {
                    class.nested.push(class_name(inner)?);
                }
            }
        } else if name == "RuntimeVisibleAnnotations" || name == "RuntimeInvisibleAnnotations" {
            if name == "RuntimeInvisibleAnnotations" {
                class.annotations.extend(marker_annotation(
                    data,
                    &pool,
                    if historical_signature {
                        crate::lint::preview::SIGNATURE_ANNOTATION
                    } else {
                        crate::lint::preview::PREVIEW_ANNOTATION
                    },
                    "reflective",
                )?);
            }
            if value_based_annotation(data, &pool)? {
                class.annotations.push(crate::annotation::Annotation {
                    name: "jdk/internal/ValueBased".into(),
                    offset: None,
                    type_use: None,
                    from_component: false,
                    bare_array: false,
                    inner_depth: 0,
                    values: vec![],
                });
            }
            if name == "RuntimeVisibleAnnotations" {
                visible = Some(data);
                if let Some(def) = &mut class.definition {
                    annotation_definition(data, &pool, def, libraries.platform_level)?;
                }
            }
        }
    }
    if let Some(members) = annotation_members {
        // javac completes class annotations before field and method annotations.
        members.members.rotate_left(member_count);
        if let Some(data) = inner_classes
            && members.members.iter().any(|(ty, _)| ty.contains('$'))
        {
            let mut entries = Reader(data);
            for _ in 0..entries.u2()? {
                let inner = entries.u2()?;
                let outer = entries.u2()?;
                let simple = entries.u2()?;
                entries.u2()?;
                if outer != 0 && simple != 0 {
                    members.nested.insert(
                        class_name(inner)?,
                        (class_name(outer)?, text(&pool, simple)?.into_owned()),
                    );
                }
            }
        }
    }
    if class.enclosing.is_none() {
        class.auxiliary = source_file.filter(|f| auxiliary_source(&class.name, f));
    }
    if class.deprecated
        && let Some(data) = visible
        && let Some(a) = marker_annotation(data, &pool, "java/lang/Deprecated", "forRemoval")?
            .filter(|a| !a.values.is_empty())
    {
        class.annotations.push(a);
    }
    if class.outer_instance().is_some() {
        for method in class
            .methods
            .iter_mut()
            .filter(|m| m.name == "<init>" && !m.params.is_empty())
        {
            method.params.remove(0);
        }
    }
    if !field_signatures.is_empty() {
        let vars = class
            .signature
            .as_deref()
            .and_then(crate::signature::declaration_parameters)
            .unwrap_or_default()
            .into_iter()
            .collect();
        for (index, signature) in field_signatures {
            let field = &mut class.fields[index];
            let mut rest = &*signature;
            if let Some(ty) = crate::signature::ty(&mut rest, &vars)
                && rest.is_empty()
                && ty.descriptor() == field.ty.descriptor()
            {
                field.ty = ty;
            } else {
                field.binary_signature = Some(signature);
            }
        }
    }
    Ok((class, bad))
}

/// Whether a top-level class in `file` is auxiliary (the source file has a different name).
pub(crate) fn auxiliary_source(class: &str, file: &str) -> bool {
    let simple = class.rsplit_once('/').map_or(class, |(_, s)| s);
    file.strip_suffix(".java")
        .is_some_and(|stem| stem != simple)
}

/// Feature version of the JDK at `home`, from its `release` file.
pub fn platform_version(home: &Path) -> Option<u8> {
    releases::version(home).ok()
}

pub fn platform_full_version(home: &Path) -> Option<String> {
    releases::full_version(home)
}

pub(crate) enum CompiledModuleError {
    Diagnostic(String),
    Read(String),
}

/// The module whose descriptor is already compiled into `output`, with the modules it requires.
pub(crate) fn compiled_module(
    output: &Path,
    latest: u8,
    raw: bool,
) -> std::result::Result<Option<(String, Vec<String>)>, CompiledModuleError> {
    let path = output.join("module-info.class");
    match fs::read(&path) {
        Ok(bytes) => modules::Descriptor::decode(&bytes)
            .map(|descriptor| Some((descriptor.name, descriptor.requires)))
            .map_err(
                |error| match module_error::diagnostic(&bytes, &path, latest, raw) {
                    Some(message) => CompiledModuleError::Diagnostic(message),
                    None => CompiledModuleError::Read(format!("{}: {error}", path.display())),
                },
            ),
        Err(_) if !path.exists() => Ok(None),
        Err(e) => {
            let file = Entry::of(output.to_owned(), true, 0).unreadable("module-info.class", e);
            let message = module_error::unreadable("<error>", &file, raw);
            Err(CompiledModuleError::Diagnostic(message))
        }
    }
}

/// On the legacy boot path, only the running JDK's own image is
/// special. Other archives, including JMODs, are searched from the root.
fn boot_entries(home: Option<&Path>, paths: Vec<PathBuf>) -> Result<Vec<Entry>> {
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        if path.ends_with("lib/modules")
            && let Some(lib) = home.and_then(|p| p.join("lib").canonicalize().ok())
            && lib.join("modules").as_os_str() == path.as_os_str()
            && let Some(home) = lib.parent()
            && path.is_file()
        {
            entries.extend(platform_entries(home)?);
            continue;
        }
        let mut entry = Entry::new(path, 0);
        if matches!(entry.kind, EntryKind::Jmod) {
            entry.kind = EntryKind::Jar(0);
        }
        entries.push(entry);
    }
    Ok(entries)
}

/// The system modules of the JDK at `home`: one entry per module of the
/// runtime image `lib/modules`, or the `jmods` files when there is no image.
fn platform_entries(home: &Path) -> Result<Vec<Entry>> {
    let path = home.join("lib/modules");
    if path.is_file() {
        let image = match image::java_home() {
            Some(shared) if shared.path() == path => Arc::clone(shared),
            _ => Arc::new(image::Image::open(&path)?),
        };
        return Ok(image
            .contents()?
            .iter()
            .map(|(module, packages)| Entry {
                path: image.path().to_owned(),
                module_path_name: None,
                kind: EntryKind::Image {
                    image: Arc::clone(&image),
                    module: module.clone(),
                    packages: Arc::clone(packages),
                },
                archive: None,
                directories: HashMap::default(),
                listed: HashMap::default(),
                prefetched: HashMap::default(),
                prefetched_files: HashMap::default(),
                decoded: Default::default(),
            })
            .collect());
    }
    Ok(platform_paths(home)?
        .into_iter()
        .map(|p| Entry::new(p, 0))
        .collect())
}

fn platform_paths(home: &Path) -> Result<Vec<PathBuf>> {
    let directory = home.join("jmods");
    let entries = fs::read_dir(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    let mut paths = vec![];
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_some_and(|s| s == "jmod") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}
