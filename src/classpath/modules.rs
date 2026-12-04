use super::{Entry, Reader, Slot, pool, text};
use crate::syntax::Result;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Default)]
pub(crate) struct ModuleOptions {
    pub roots: Vec<String>,
    pub exports: Vec<String>,
    /// `--patch-module modul=sti[:sti...]` i rekkefølge.
    pub patches: Vec<String>,
}

/// Deler `modul=sti[:sti...]` fra `--patch-module`.
fn patch(option: &str) -> (&str, &str) {
    option.split_once('=').unwrap_or((option, ""))
}

impl ModuleOptions {
    /// Katalogene og arkivene som lapper moduler, i den rekkefølgen de ble oppgitt.
    pub fn patch_paths(&self) -> Result<Vec<std::path::PathBuf>> {
        let mut paths = vec![];
        for option in &self.patches {
            let (module, path) = patch(option);
            if module.is_empty() || path.is_empty() {
                return Err(format!("bad value for --patch-module option: '{option}'"));
            }
            paths.extend(std::env::split_paths(path));
        }
        Ok(paths)
    }
}

#[derive(Default)]
pub(super) struct Descriptor {
    name: String,
    requires: Vec<String>,
    exports: HashSet<String>,
    packages: HashSet<String>,
    resolution: u16,
}

impl Descriptor {
    fn read(entry: &mut Entry) -> Result<Self> {
        let bytes = entry
            .read("module-info.class", "classes/module-info.class")?
            .ok_or("missing module-info.class")?;
        Self::decode(&bytes)
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader(bytes);
        if r.u4()? != 0xcafebabe {
            return Err("invalid module-info header".into());
        }
        r.bytes(4)?;
        let constants = pool(&mut r)?;
        let symbol = |slot, module| -> Result<String> {
            let index = match (constants.get(usize::from(slot)), module) {
                (Some(Slot::Module(i)), true) | (Some(Slot::Package(i)), false) => *i,
                _ => return Err("invalid module-info constant".into()),
            };
            Ok(text(&constants, index)?.into_owned())
        };
        if r.u2()? != 0x8000 {
            return Err("expected ACC_MODULE".into());
        }
        r.u2()?;
        if r.bytes(8)? != [0; 8] {
            return Err("invalid module-info declaration".into());
        }
        let mut desc = Descriptor::default();
        for _ in 0..r.u2()? {
            let attribute = text(&constants, r.u2()?)?;
            let len = r.u4()? as usize;
            let mut data = Reader(r.bytes(len)?);
            match attribute.as_ref() {
                "Module" => {
                    desc.name = symbol(data.u2()?, true)?;
                    data.bytes(4)?;
                    for _ in 0..data.u2()? {
                        desc.requires.push(symbol(data.u2()?, true)?);
                        data.bytes(4)?;
                    }
                    for _ in 0..data.u2()? {
                        let package = symbol(data.u2()?, false)?;
                        data.u2()?;
                        let targets = data.u2()?;
                        if targets == 0 {
                            desc.exports.insert(package.clone());
                        }
                        desc.packages.insert(package);
                        data.bytes(usize::from(targets) * 2)?;
                    }
                }
                "ModulePackages" => {
                    for _ in 0..data.u2()? {
                        desc.packages.insert(symbol(data.u2()?, false)?);
                    }
                }
                "ModuleResolution" => desc.resolution = data.u2()?,
                _ => {}
            }
        }
        if desc.name.is_empty() {
            return Err("missing Module attribute".into());
        }
        Ok(desc)
    }
}

#[derive(Default)]
pub(crate) struct SystemModules {
    pub warnings: BTreeSet<String>,
    hidden: HashMap<String, String>,
}

impl SystemModules {
    pub(super) fn resolve(
        entries: &mut [Entry],
        options: ModuleOptions,
        raw: bool,
    ) -> Result<Self> {
        let descriptors = entries
            .iter_mut()
            .map(|entry| {
                Descriptor::read(entry).map_err(|e| format!("{}: {e}", entry.path.display()))
            })
            .collect::<Result<Vec<_>>>()?;
        Self::from_descriptors(descriptors, options, raw)
    }

    pub(super) fn from_descriptors(
        descriptors: Vec<Descriptor>,
        options: ModuleOptions,
        raw: bool,
    ) -> Result<Self> {
        let mut descriptors: HashMap<_, _> = descriptors
            .into_iter()
            .map(|d| (d.name.clone(), d))
            .collect();
        let mut pending = vec!["java.base".to_owned()];
        for desc in descriptors.values() {
            if !desc.exports.is_empty() && desc.resolution & 1 == 0 {
                pending.push(desc.name.clone());
            }
        }
        for root in options.roots.iter().flat_map(|arg| arg.split(',')) {
            match root {
                "ALL-SYSTEM" => pending.extend(descriptors.keys().cloned()),
                "ALL-MODULE-PATH" => {}
                _ if descriptors.contains_key(root) => pending.push(root.into()),
                _ => return Err(format!("module not found: {root}")),
            }
        }
        let mut resolved = HashSet::new();
        while let Some(name) = pending.pop() {
            if resolved.insert(name.clone())
                && let Some(desc) = descriptors.get(&name)
            {
                pending.extend(desc.requires.iter().cloned());
            }
        }
        let mut warnings = BTreeSet::new();
        let incubating: BTreeSet<_> = descriptors
            .values()
            .filter(|d| resolved.contains(&d.name) && d.resolution & 8 != 0)
            .map(|d| d.name.as_str())
            .collect();
        if !incubating.is_empty() {
            let names = incubating.into_iter().collect::<Vec<_>>().join(",");
            warnings.insert(if raw {
                format!("- compiler.warn.incubating.modules: {names}")
            } else {
                format!("warning: using incubating module(s): {names}")
            });
        }
        for export in options.exports {
            let Some((package, targets)) = export.split_once('=') else {
                return Err(format!("invalid --add-exports: {export}"));
            };
            let Some((owner, package)) = package.split_once('/') else {
                return Err(format!("invalid --add-exports: {export}"));
            };
            if owner.is_empty() || package.is_empty() || targets.is_empty() {
                return Err(format!("invalid --add-exports: {export}"));
            }
            let missing = std::iter::once(owner)
                .chain(targets.split(',').filter(|t| *t != "ALL-UNNAMED"))
                .filter(|m| !resolved.contains(*m));
            for module in missing {
                warnings.insert(if raw {
                    format!("- compiler.warn.module.for.option.not.found: --add-exports, {module}")
                } else {
                    format!("warning: module name in --add-exports option not found: {module}")
                });
            }
            if targets.split(',').any(|t| t == "ALL-UNNAMED")
                && let Some(desc) = descriptors.get_mut(owner)
            {
                desc.exports.insert(package.replace('.', "/"));
            }
        }
        // Kildene kompileres som en del av en lappet modul og ser alle pakkene i den.
        let patched: HashSet<_> = options.patches.iter().map(|p| patch(p).0).collect();
        let mut hidden = HashMap::new();
        for desc in descriptors.into_values() {
            let readable = resolved.contains(&desc.name);
            let patched = patched.contains(desc.name.as_str());
            for package in desc.packages {
                if !readable || !(patched || desc.exports.contains(&package)) {
                    hidden.insert(package, desc.name.clone());
                }
            }
        }
        Ok(Self { hidden, warnings })
    }

    pub fn check_package(&self, package: &str) -> Result<()> {
        if let Some(owner) = self.hidden.get(package) {
            return Err(format!(
                "package {} in module {owner} is not visible",
                package.replace('/', ".")
            ));
        }
        Ok(())
    }
}
