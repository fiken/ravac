use super::modules::Descriptor;
use super::{Entry, PackageNames, HashMap, Path, Result, fs};

/// Full `JAVA_VERSION` from the JDK's `release` file, such as `25.0.4`.
pub(super) fn full_version(home: &Path) -> Option<String> {
    fs::read_to_string(home.join("release"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("JAVA_VERSION=\""))
        .and_then(|v| v.strip_suffix('"'))
        .map(Into::into)
}

pub(super) fn version(home: &Path) -> Result<u8> {
    let path = home.join("release");
    let data = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let version = data
        .lines()
        .find_map(|line| line.strip_prefix("JAVA_VERSION=\""))
        .and_then(|v| v.split(['.', '"', '-', '+']).next())
        .and_then(|v| v.parse::<u8>().ok())
        .ok_or("missing JDK version")?;
    Ok(version)
}

pub(super) struct Signatures {
    entry: Entry,
    classes: HashMap<String, usize>,
    packages: std::sync::OnceLock<PackageNames>,
}

impl Signatures {
    pub(super) fn has_package(&self, package: &str, visible: impl Fn(&str) -> bool) -> bool {
        let packages = self.packages.get_or_init(|| {
            PackageNames::new(self.classes.keys().filter_map(|n| Some(n.rsplit_once('/')?.0)))
        });
        packages.contains(package) && visible(package) || packages.inside(package).any(visible)
    }

    pub(super) fn open(home: &Path, release: u8, replaced: impl Fn(&str) -> bool) -> Result<(Self, Vec<Descriptor>)> {
        let path = home.join("lib/ct.sym");
        let mut entry = Entry::new(path.clone(), 0);
        let archive = entry
            .archive()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let code = char::from_digit(release.into(), 36)
            .unwrap()
            .to_ascii_uppercase();
        // Older ct.sym archives put only module descriptors under module names.
        let legacy = archive.index_for_name("9-modules/java.base/module-info.sig").is_some();
        let mut classes = HashMap::default();
        let mut modules = Vec::new();
        for index in 0..archive.len() {
            let member = archive
                .name_for_index(index)
                .ok_or("missing ct.sym entry")?;
            let Some((versions, tail)) = member.split_once('/') else {
                continue;
            };
            if !versions.contains(code) {
                continue;
            }
            let class = if legacy && !versions.ends_with("-modules") {
                tail
            } else if let Some((module, class)) = tail.split_once('/') {
                if replaced(module) {
                    continue;
                }
                class
            } else {
                continue;
            };
            let Some(name) = class.strip_suffix(".sig") else {
                continue;
            };
            if name == "module-info" {
                modules.push(index);
            } else {
                classes.insert(name.to_owned(), index);
            }
        }
        if classes.is_empty() || release >= 9 && modules.is_empty() {
            return Err(format!(
                "{} has no symbols for release {release}",
                path.display()
            ));
        }
        let mut descriptors = Vec::with_capacity(modules.len());
        for index in modules {
            let bytes = archive.read(index)?;
            descriptors.push(Descriptor::decode(&bytes)?);
        }
        Ok((Self { entry, classes, packages: Default::default() }, descriptors))
    }

    pub(super) fn file_name(&mut self, name: &str) -> Result<Option<&str>> {
        let Some(&index) = self.classes.get(name) else {
            return Ok(None);
        };
        Ok(self.entry.archive()?.name_for_index(index))
    }

    pub(super) fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(&index) = self.classes.get(name) else {
            return Ok(None);
        };
        Ok(Some(self.entry.archive()?.read(index)?))
    }
}
