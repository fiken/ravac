use super::{
    Archive, Entry, HashMap, HashSet, OPENERS, Path, PathBuf, PathProbe, in_parallel, spread_over,
};
use std::path::Component;
use std::sync::{Arc, Mutex};

pub(crate) struct ClassPath {
    pub paths: Vec<PathBuf>,
    files: HashMap<PathBuf, Found>,
}

/// An existing path. Later steps reuse this instead of asking the file system again.
pub(super) struct Found {
    directory: bool,
    file: bool,
    /// Device and inode, which tell whether two paths name the same file.
    identity: Option<(u64, u64)>,
    archive: Option<Archive>,
    /// Why the archive failed to open.
    error: Option<String>,
}

impl PathProbe for HashMap<PathBuf, Found> {
    fn file(&self, path: &Path) -> Option<bool> {
        Some(self.get(path)?.file)
    }

    fn archive(&self, path: &Path) -> bool {
        self.get(path).is_some_and(|found| found.archive.is_some())
    }

    fn error(&self, path: &Path) -> Option<&str> {
        let found = self.get(path)?;
        let manifest = || found.archive.as_ref()?.manifest_error.as_deref();
        found.error.as_deref().or_else(manifest)
    }
}

fn find(path: &Path, target: u8) -> Option<Found> {
    let metadata = path.metadata().ok()?;
    let file = metadata.is_file();
    let archive = file && !path.ends_with("modules") && path.extension() != Some("jmod".as_ref());
    let (archive, error) = match archive.then(|| Archive::open_class_path(path, target)) {
        Some(Ok(archive)) => (Some(archive), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    Some(Found {
        directory: metadata.is_dir(),
        file,
        identity: identity(&metadata),
        archive,
        error,
    })
}

#[cfg(unix)]
fn identity(metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn identity(_: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

fn each<R: Send>(paths: &[PathBuf], f: impl Fn(&PathBuf) -> R + Sync) -> Vec<(&PathBuf, R)> {
    let jobs = spread_over(paths.iter().collect(), |_| 1, OPENERS);
    in_parallel(jobs, |path| (path, f(path)))
}

/// A class path whose JARs open on another thread.
pub(crate) enum Opening {
    Thread(std::thread::JoinHandle<ClassPath>),
    Ready(ClassPath),
}

impl Opening {
    pub fn join(self) -> ClassPath {
        match self {
            Self::Thread(thread) => thread.join().expect("archive opener panicked"),
            Self::Ready(class_path) => class_path,
        }
    }
}

pub(super) const PROCESSOR: &str = "META-INF/services/javax.annotation.processing.Processor";

impl ClassPath {
    /// Whether javac runs processors it finds here. It does not once an archive is unreadable.
    pub fn has_processor(&self) -> bool {
        self.readable() && self.lists_processor()
    }

    /// Whether javac certainly finds no processors here.
    pub fn lacks_processor(&self) -> bool {
        self.readable() && !self.lists_processor()
    }

    fn readable(&self) -> bool {
        self.files.keys().all(|path| self.files.error(path).is_none())
    }

    fn lists_processor(&self) -> bool {
        self.files.iter().any(|(path, found)| {
            (found.directory && path.join(PROCESSOR).is_file())
                || found.archive.as_ref().is_some_and(|a| a.processor)
        })
    }

    pub fn spawn(paths: Vec<PathBuf>, target: u8) -> Opening {
        // An unstarted thread leaves the paths in the slot.
        let slot = Arc::new(Mutex::new(Some(paths)));
        let paths = slot.clone();
        let take = move || paths.lock().unwrap().take().expect("class path");
        let work = {
            let take = take.clone();
            move || Self::new(take(), target)
        };
        match std::thread::Builder::new().spawn(work) {
            Ok(thread) => Opening::Thread(thread),
            Err(_) => Opening::Ready(Self::new(take(), target)),
        }
    }

    pub fn new(paths: Vec<PathBuf>, target: u8) -> Self {
        let mut files: HashMap<_, _> = each(&paths, |path| find(path, target))
            .into_iter()
            .filter_map(|(path, found)| Some((path.clone(), found?)))
            .collect();
        let class_path =
            |found: &Found| matches!(&found.archive, Some(a) if a.class_path.is_some());
        if !files.values().any(class_path) {
            return Self { paths, files };
        }

        let mut references: HashMap<PathBuf, Vec<PathBuf>> = HashMap::default();
        let mut known: HashSet<_> = paths.iter().cloned().collect();
        let mut opened: Vec<_> = files.keys().cloned().collect();
        while !opened.is_empty() {
            let mut next = vec![];
            for jar in opened {
                let archive = files.get_mut(&jar).and_then(|found| found.archive.as_mut());
                let Some(value) = archive.and_then(|archive| archive.class_path.take()) else {
                    continue;
                };
                let list = manifest_paths(&jar, &value);
                next.extend(list.iter().filter(|p| known.insert((*p).clone())).cloned());
                references.insert(jar, list);
            }
            opened = vec![];
            for (path, found) in each(&next, |path| find(path, target)) {
                if let Some(found) = found {
                    files.insert(path.clone(), found);
                    opened.push(path.clone());
                }
            }
        }

        // Each manifest inserts its dependencies immediately after the referring JAR. A path that
        // names an earlier file again is dropped, which also ends cycles.
        let mut pending = paths;
        pending.reverse();
        let mut paths = Vec::new();
        let mut seen = HashSet::default();
        while let Some(path) = pending.pop() {
            let identity = files.get(&path).and_then(|found| found.identity);
            if !seen.insert(identity.ok_or_else(|| path.clone())) {
                continue;
            }
            if let Some(list) = references.get(&path) {
                pending.extend(list.iter().rev().cloned());
            }
            paths.push(path);
        }
        Self { paths, files }
    }

    /// The first archive that `ZipFile` reads and zipfs rejects, and why.
    pub fn unusable(&self) -> Option<(&Path, &str)> {
        self.paths.iter().find_map(|path| {
            let archive = self.files.get(path)?.archive.as_ref()?;
            Some((path.as_path(), archive.unusable.as_deref()?))
        })
    }

    pub fn opened(self) -> Opening {
        Opening::Ready(self)
    }

    /// Runs `check` on the paths with what opening them found.
    pub fn check(&mut self, check: &mut dyn FnMut(&mut Vec<PathBuf>, &dyn PathProbe)) {
        check(&mut self.paths, &self.files);
    }

    pub(super) fn entries(mut self, target: u8) -> impl Iterator<Item = Entry> {
        self.paths.into_iter().map(move |path| {
            let found = self.files.get_mut(&path);
            let directory = found.as_ref().is_some_and(|found| found.directory);
            let archive = found.and_then(|found| found.archive.take());
            let mut entry = Entry::of(path, directory, target);
            entry.archive = archive;
            entry
        })
    }
}

fn manifest_paths(jar: &Path, value: &str) -> Vec<PathBuf> {
    let Some(base) = std::path::absolute(jar).ok() else {
        return vec![];
    };
    let Some(base) = base.parent() else {
        return vec![];
    };
    let entries = value.split_ascii_whitespace();
    entries.filter_map(|s| manifest_path(base, s)).collect()
}

fn manifest_path(base: &Path, value: &str) -> Option<PathBuf> {
    let value = match value.split_once(':') {
        Some((scheme, path)) if scheme.eq_ignore_ascii_case("file") => path,
        Some((scheme, _)) if !scheme.contains('/') => return None,
        _ => value,
    };
    if value.starts_with("//") && !value.starts_with("///") {
        return None;
    }
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value;
    while let Some((prefix, escape)) = rest.split_once('%') {
        bytes.extend_from_slice(prefix.as_bytes());
        let hex = escape.get(..2)?;
        if !hex.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        bytes.push(u8::from_str_radix(hex, 16).ok()?);
        rest = &escape[2..];
    }
    bytes.extend_from_slice(rest.as_bytes());
    // javac resolves the entry as a URL against the JAR, which gives a normalized absolute path.
    let mut path = PathBuf::new();
    for component in base.join(String::from_utf8(bytes).ok()?).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                path.pop();
            }
            other => path.push(other),
        }
    }
    Some(path)
}

#[test]
fn manifest_paths_resolve_local_urls_against_the_jar_directory() {
    let resolve = |value| manifest_path(Path::new("/lib"), value);
    assert_eq!(resolve("a%20b.jar"), Some(PathBuf::from("/lib/a b.jar")));
    assert_eq!(resolve("../x/./a.jar"), Some(PathBuf::from("/x/a.jar")));
    assert_eq!(resolve("sub/").unwrap().as_os_str(), "/lib/sub");
    assert_eq!(
        resolve("file:/other/a.jar"),
        Some(PathBuf::from("/other/a.jar"))
    );
    assert_eq!(resolve("https://example.org/ignore.jar"), None);
    assert_eq!(resolve("malformed%"), None);
    let paths = manifest_paths(Path::new("app.jar"), "a.jar");
    assert_eq!(paths, [std::env::current_dir().unwrap().join("a.jar")]);
}
