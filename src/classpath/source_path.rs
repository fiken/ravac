use crate::messages::msg;
use super::{ArchiveIndex, Entry, EntryKind, ReadError, archive};
use crate::hash::{HashMap, HashSet};
use crate::syntax::Result;
use std::{fs, path::PathBuf};

/// The content of a source file, or the message of the exception from reading it.
pub(crate) type SourceBytes = std::result::Result<Vec<u8>, String>;

pub(crate) struct BadSource {
    path: String,
    reported: std::cell::Cell<bool>,
}

impl BadSource {
    pub fn report(&self) -> bool {
        !self.reported.replace(true)
    }

    pub fn reported(&self) -> bool {
        self.reported.get()
    }

    pub fn message(&self, binary: &str, raw: bool) -> String {
        let name = binary.replace('/', ".");
        let simple = binary.rsplit('/').next().unwrap();
        if raw {
            format!(
                "compiler.err.cant.access: {name}, (compiler.misc.bad.source.file.header: {simple}.java, (compiler.misc.file.doesnt.contain.class: {name}))"
            )
        } else {
            let cause = msg!("compiler.misc.file.doesnt.contain.class", name);
            let header = msg!("compiler.misc.bad.source.file.header", self.path, cause);
            msg!("compiler.err.cant.access", simple, header)
        }
    }
}

pub(crate) enum SourcePreference {
    Source,
    Newer,
    NewerOnClassPath,
    ModuleOutput { path: PathBuf, prefer_source: bool },
}

pub(super) enum Lookup<'a> {
    Ordinary,
    Patch,
    PatchedModule(&'a HashSet<PathBuf>),
}

pub(super) struct SourcePath {
    roots: Vec<usize>,
    forward: HashMap<usize, HashSet<String>>,
    archives_indexed: bool,
    packages: HashSet<String>,
    files: HashMap<String, usize>,
    pub(super) requested: HashSet<String>,
    pub(super) patches: HashMap<String, Vec<u8>>,
    preference: SourcePreference,
    class_path_start: usize,
    pub fail_complete: Option<String>,
    pub pending: Vec<(PathBuf, SourceBytes)>,
}

impl SourcePath {
    pub fn new(
        entries: &mut Vec<Entry>,
        paths: &[PathBuf],
        preference: SourcePreference,
        class_path_start: usize,
        target: u8,
    ) -> Self {
        let mut roots = Vec::new();
        let mut known: HashMap<PathBuf, usize> = HashMap::default();
        for (i, entry) in entries.iter().enumerate() {
            known.entry(entry.path.clone()).or_insert(i);
        }
        let mut rooted = HashSet::default();
        for path in paths {
            // The entries exist.
            let index = match known.get(path) {
                Some(&index) => index,
                None if path.exists() => {
                    entries.push(Entry::new(path.to_owned(), target));
                    known.insert(path.clone(), entries.len() - 1);
                    entries.len() - 1
                }
                None => continue,
            };
            if rooted.insert(index) {
                roots.push(index);
            }
        }
        Self {
            roots,
            forward: HashMap::default(),
            archives_indexed: false,
            packages: HashSet::default(),
            files: HashMap::default(),
            requested: HashSet::default(),
            patches: HashMap::default(),
            preference,
            class_path_start,
            fail_complete: None,
            pending: Vec::new(),
        }
    }

    pub(super) fn forward(
        &mut self,
        entries: &mut Vec<Entry>,
        root: &std::path::Path,
        packages: &HashSet<String>,
        target: u8,
    ) {
        if root.is_dir() {
            let index = entries.iter().position(|entry| entry.path == root).unwrap_or_else(|| {
                entries.push(Entry::new(root.to_owned(), target));
                entries.len() - 1
            });
            self.forward.insert(index, packages.clone());
            self.roots.push(index);
        }
    }

    fn index_archives(&mut self, entries: &mut [Entry]) -> Result<()> {
        if !self.archives_indexed {
            for (order, &i) in self.roots.iter().enumerate() {
                if matches!(entries[i].kind, EntryKind::Jar(_)) {
                    let archive = entries[i].archive()?;
                    if !archive.has_sources() {
                        continue;
                    }
                    for member in archive.names() {
                        if let Some(binary) = member.strip_suffix(".java") {
                            self.files.entry(binary.to_owned()).or_insert(order);
                        }
                    }
                }
            }
            self.archives_indexed = true;
        }
        Ok(())
    }

    pub fn has_package(&mut self, entries: &mut [Entry], package: &str) -> Result<bool> {
        self.index_archives(entries)?;
        if self
            .files
            .keys()
            .any(|name| ArchiveIndex::package(name) == package)
        {
            return Ok(true);
        }
        for &i in &self.roots {
            if self.forward.get(&i).is_some_and(|allowed| !allowed.contains(package)) {
                continue;
            }
            let entry = &mut entries[i];
            if matches!(entry.kind, EntryKind::Directory)
                && entry
                    .directory(package)?
                    .iter()
                    .any(|n| n.ends_with(".java"))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn locate(&mut self, entries: &mut [Entry], name: &str) -> Result<Option<usize>> {
        self.index_archives(entries)?;
        let package = ArchiveIndex::package(name);
        if !self.packages.contains(package) {
            for (order, &i) in self.roots.iter().enumerate() {
                if self.forward.get(&i).is_some_and(|allowed| !allowed.contains(package))
                    || !matches!(entries[i].kind, EntryKind::Directory)
                {
                    continue;
                }
                for file in entries[i].directory(package)? {
                    if let Some(simple) = file.strip_suffix(".java") {
                        let binary = if package.is_empty() {
                            simple.to_owned()
                        } else {
                            format!("{package}/{simple}")
                        };
                        let value = self.files.entry(binary).or_insert(order);
                        *value = (*value).min(order);
                    }
                }
            }
            self.packages.insert(package.to_owned());
        }
        Ok(self.files.get(name).map(|&order| self.roots[order]))
    }

    pub fn missing_declarations(
        &self,
        entries: &[Entry],
        declared: impl Fn(&str) -> bool,
    ) -> HashMap<String, BadSource> {
        self.requested
            .iter()
            .filter(|name| !declared(name))
            .map(|name| {
                let entry = &entries[self.roots[self.files[name]]];
                let member = format!("{name}.java");
                let file = match entry.kind {
                    EntryKind::Directory => entry.path.join(member).display().to_string(),
                    _ => format!("{}(/{member})", entry.path.display()),
                };
                (
                    name.clone(),
                    BadSource {
                        path: file,
                        reported: Default::default(),
                    },
                )
            })
            .collect()
    }

    pub fn request(
        &mut self,
        entries: &mut [Entry],
        name: &str,
        binary: Option<usize>,
        lookup: Lookup<'_>,
    ) -> Result<bool> {
        let Some(i) = self.locate(entries, name)? else {
            return Ok(false);
        };
        // Only complete a missing type across a module boundary. A sibling
        // with its own output uses that binary regardless of source timestamps.
        if binary.is_some() && self.forward.contains_key(&i) && !matches!(lookup, Lookup::Patch) {
            return Ok(false);
        }
        // In a module being built, compare its output and binary
        // patches with patch sources before considering regular sources.
        let patch = match lookup {
            Lookup::Ordinary => false,
            Lookup::Patch => true,
            Lookup::PatchedModule(roots) => {
                let patched = roots.contains(&entries[i].path);
                if !patched && binary.is_some_and(|b| roots.contains(&entries[b].path)) {
                    return Ok(false);
                }
                patched
            }
        };
        let member = format!("{name}.java");
        let path = entries[i].path.join(&member);
        // ClassFinder searches a named module's output before its
        // sources. Explicit files (including those selected by -m)
        // have already taken precedence over the output.
        if let Some(b) = binary
            && let SourcePreference::ModuleOutput { path, .. } = &self.preference
            && !patch && entries[b].path == *path
        {
            return Ok(false);
        }
        if let Some(b) = binary
            && !matches!(self.preference, SourcePreference::Source
                | SourcePreference::ModuleOutput { prefer_source: true, .. })
        {
            let class = format!("{name}.class");
            let class_time = modified(&mut entries[b], &class)?;
            let source_time = modified(&mut entries[i], &member)?;
            // javac keeps the first file on a tie. With a separate source path
            // it searches binaries first. Module patches precede the class path
            // and use separate lookup.
            let source_first = class_time == source_time
                && (patch || matches!(self.preference, SourcePreference::NewerOnClassPath)
                    && i >= self.class_path_start)
                && (i < b || (i == b && matches!(entries[i].kind, EntryKind::Jar(_))
                    && entries[i].archive()?.listed_before(&member, &class)));
            if class_time >= source_time && !source_first {
                return Ok(false);
            }
        }
        if self.fail_complete.as_deref() == Some(name) {
            return Ok(true);
        }
        if self.requested.insert(name.to_owned()) {
            let entry = &mut entries[i];
            let bytes = entry.read(&member, &member).transpose().unwrap_or_else(|| {
                let missing = entry.unreadable(&member, std::io::ErrorKind::NotFound.into());
                Err(ReadError::File(missing))
            });
            let bytes = match bytes {
                Ok(bytes) => Ok(bytes),
                Err(ReadError::File(file)) => Err(archive::message(file.cause)),
                Err(e) => return Err(e.into()),
            };
            self.pending.push((path, bytes));
        }
        Ok(true)
    }
}

fn modified(entry: &mut Entry, member: &str) -> Result<i64> {
    use chrono::{DateTime, Local, TimeZone, Utc};
    if matches!(entry.kind, EntryKind::Directory) {
        let path = entry.path.join(member);
        let stamp = fs::metadata(&path).and_then(|m| m.modified());
        return Ok(stamp.map_or(0, |stamp| DateTime::<Utc>::from(stamp).timestamp_millis()));
    }
    let archive = entry.archive()?;
    let index = archive
        .index(member)
        .ok_or_else(|| format!("missing {member}"))?;
    let (stamp, date, time) = archive.modified(index)?;
    if let Some(seconds) = stamp {
        return Ok(i64::from(seconds) * 1000);
    }
    Ok(Local
        .with_ymd_and_hms(
            i32::from(date >> 9) + 1980,
            u32::from(date >> 5 & 15),
            u32::from(date & 31),
            u32::from(time >> 11),
            u32::from(time >> 5 & 63),
            u32::from(time & 31) * 2,
        )
        .earliest()
        .map_or(0, |t| t.timestamp_millis()))
}
