//! Finds the modules on `--module-path`: modular JARs, JMOD files, exploded
//! modules and plain JARs, which become automatic modules.

use super::manifest::main_attributes;
use super::modules::Descriptor;
use super::{Entry, EntryKind, Result, file_problem};
use crate::hash::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const DESCRIPTOR: &str = "module-info.class";
const CANT_READ: &str = "compiler.err.locn.cant.read.file";

/// The modules on `paths`, in path order. Each element is a module or a directory of modules.
///
/// A JAR that javac rejects is skipped and added to `unusable` with the key of javac's error.
pub(super) fn locate(
    paths: &[PathBuf],
    release: u8,
    unusable: &mut Vec<(&'static str, PathBuf)>,
) -> Result<Vec<(Descriptor, Entry)>> {
    let mut modules = Vec::new();
    for path in paths {
        if !path.is_dir() {
            modules.extend(module(path, release, unusable)?);
            continue;
        }
        let files = fs::read_dir(path).and_then(|files| files.collect::<std::io::Result<Vec<_>>>());
        let Ok(files) = files else {
            unusable.push(("compiler.err.locn.cant.read.directory", path.clone()));
            continue;
        };
        if files.iter().any(|file| file.file_name() == DESCRIPTOR) {
            match fs::File::open(path.join(DESCRIPTOR)) {
                Ok(_) => modules.extend(module(path, release, unusable)?),
                Err(_) => unusable.push((CANT_READ, path.clone())),
            }
        } else {
            let mut children: Vec<_> = files.iter().map(fs::DirEntry::path).collect();
            let listed = children.clone();
            children.sort();
            let reported = unusable.len();
            for child in children {
                // An exploded module in a directory of modules must be in a directory named after
                // the module.
                let exploded = child.is_dir();
                if exploded && let Err(error) = fs::File::open(child.join(DESCRIPTOR)) {
                    if !file_problem(&error) {
                        return Err(format!("{}: {error}", child.join(DESCRIPTOR).display()));
                    }
                    // javac takes the name from the directory and reads the descriptor only if a
                    // module requires this one.
                    if child.join(DESCRIPTOR).exists()
                        && let Some(name) = child.file_name()
                    {
                        let name = name.to_string_lossy().into_owned();
                        if !crate::syntax::valid_qualified_name(&name) {
                            continue;
                        }
                        let entry = Entry::new(child, release);
                        let file = entry.unreadable(DESCRIPTOR, error);
                        modules.push((Descriptor::unreadable(name, file), entry));
                    }
                    continue;
                }
                modules.extend(module(&child, release, unusable)?.filter(|(descriptor, _)| {
                    !exploded || child.file_name().is_some_and(|n| *n == *descriptor.name)
                }));
            }
            // javac reports them in the order the directory lists its files.
            unusable[reported..].sort_by_key(|(_, path)| listed.iter().position(|p| p == path));
        }
    }
    Ok(modules)
}

pub(super) fn module(
    path: &Path,
    release: u8,
    unusable: &mut Vec<(&'static str, PathBuf)>,
) -> Result<Option<(Descriptor, Entry)>> {
    let located = |e: String| format!("{}: {e}", path.display());
    let archive = path
        .extension()
        .is_some_and(|ext| ext == "jar" || ext == "jmod");
    if !(archive && path.is_file() || path.join(DESCRIPTOR).is_file()) {
        return Ok(None);
    }
    let mut entry = Entry::new(path.to_owned(), release);
    let mut reject = |key| {
        unusable.push((key, path.to_owned()));
        Ok(None)
    };
    if !matches!(entry.kind, EntryKind::Directory) && entry.archive().is_err() {
        return reject(CANT_READ);
    }
    // javac opens a JAR with its manifest before looking for the descriptor.
    let manifest_name = match entry.kind {
        EntryKind::Jar(_) => match manifest_name(&mut entry).map_err(located)? {
            Ok(name) => name,
            Err(_) => return reject(CANT_READ),
        },
        _ => None,
    };
    let packages = packages(&mut entry).map_err(located)?;
    let descriptor = match entry
        .read(DESCRIPTOR, "classes/module-info.class")
        .map_err(|e| located(e.into()))?
    {
        Some(bytes) => {
            let mut descriptor = Descriptor::decode(&bytes).map_err(located)?;
            descriptor.packages.extend(packages);
            descriptor
        }
        None if matches!(entry.kind, EntryKind::Jar(_)) => {
            let name = match manifest_name {
                // Only a name from the manifest must be a valid module name.
                Some(name) if !crate::syntax::valid_qualified_name(&name) => String::new(),
                Some(name) => name,
                None => derived_name(path),
            };
            if name.is_empty() {
                return reject("compiler.err.locn.cant.get.module.name.for.jar");
            }
            Descriptor::automatic(name, packages)
        }
        None => return Ok(None),
    };
    entry.module_path_name = Some(descriptor.name.clone());
    Ok(Some((descriptor, entry)))
}

fn packages(entry: &mut Entry) -> Result<HashSet<String>> {
    let mut packages = HashSet::default();
    let prefix = match entry.kind {
        EntryKind::Directory => {
            directory_packages(&entry.path, "", &mut packages).map_err(|e| e.to_string())?;
            return Ok(packages);
        }
        EntryKind::Jmod => "classes/",
        _ => "",
    };
    for member in entry.archive()?.names() {
        if let Some(class) = member.strip_prefix(prefix)
            && !class.starts_with("META-INF/")
            && class.ends_with(".class")
            && let Some((package, _)) = class.rsplit_once('/')
        {
            packages.insert(package.to_owned());
        }
    }
    Ok(packages)
}

pub(super) fn directory_packages(
    directory: &Path,
    package: &str,
    packages: &mut HashSet<String>,
) -> std::io::Result<()> {
    let files = match fs::read_dir(directory) {
        Err(e) if file_problem(&e) => return Ok(()),
        files => files?,
    };
    for child in files {
        let child = child?;
        let name = child.file_name().to_string_lossy().into_owned();
        if child.path().is_dir() {
            let nested = if package.is_empty() {
                name
            } else {
                format!("{package}/{name}")
            };
            directory_packages(&child.path(), &nested, packages)?;
        } else if name.ends_with(".class") && !package.is_empty() {
            packages.insert(package.to_owned());
        }
    }
    Ok(())
}

/// The `Automatic-Module-Name` attribute of the JAR manifest, or the error in the manifest.
fn manifest_name(entry: &mut Entry) -> Result<std::result::Result<Option<String>, String>> {
    let archive = entry.archive()?;
    // Like `by_name`, a manifest that cannot be opened supplies no name. Read errors are reported.
    let Some(index) = archive
        .index_for_name("META-INF/MANIFEST.MF")
        .filter(|&index| archive.readable(index))
    else {
        return Ok(Ok(None));
    };
    let attributes = main_attributes(&archive.read(index)?, ["Automatic-Module-Name"]);
    Ok(attributes.map(|[name]| name))
}

/// The module name derived from a JAR file name, as `ModuleFinder` specifies:
/// the version suffix is dropped and other characters than letters and digits become dots.
fn derived_name(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let bytes = stem.as_bytes();
    let version = (0..bytes.len()).find(|&i| {
        let digits = bytes[i + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        bytes[i] == b'-' && digits > 0 && matches!(bytes.get(i + 1 + digits), None | Some(b'.'))
    });
    let base = &stem[..version.unwrap_or(stem.len())];
    let mut name = String::new();
    for part in base
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
    {
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(part);
    }
    name
}
