use super::modules::Descriptor;
use super::{Entry, HashMap, Path, Read, Result, fs};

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
}

impl Signatures {
    pub(super) fn has_package(&self, prefix: &str, include_subpackages: bool) -> bool {
        self.classes.keys().any(|n| {
            n.strip_prefix(prefix)
                .is_some_and(|tail| include_subpackages || !tail.contains('/'))
        })
    }

    pub(super) fn open(home: &Path, release: u8) -> Result<(Self, Vec<Descriptor>)> {
        let path = home.join("lib/ct.sym");
        let mut entry = Entry::new(path.clone(), 0);
        let archive = &mut entry
            .archive()
            .map_err(|e| format!("{}: {e}", path.display()))?
            .zip;
        let code = char::from_digit(release.into(), 36)
            .unwrap()
            .to_ascii_uppercase();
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
            let Some((_, class)) = tail.split_once('/') else {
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
            let mut bytes = Vec::new();
            archive
                .by_index(index)
                .map_err(|e| e.to_string())?
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            descriptors.push(Descriptor::decode(&bytes)?);
        }
        Ok((Self { entry, classes }, descriptors))
    }

    pub(super) fn file_name(&mut self, name: &str) -> Result<Option<&str>> {
        let Some(&index) = self.classes.get(name) else {
            return Ok(None);
        };
        Ok(self.entry.archive()?.zip.name_for_index(index))
    }

    pub(super) fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(&index) = self.classes.get(name) else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        self.entry
            .archive()?
            .zip
            .by_index(index)
            .map_err(|e| e.to_string())?
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        Ok(Some(bytes))
    }
}
