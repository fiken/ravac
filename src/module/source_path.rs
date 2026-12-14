use super::{ModuleUnit, Report, SOURCE};
use crate::hash::{HashMap, HashSet};
use crate::messages::{diag, frag, msg};
use crate::syntax::{Result, Source, unicode::Translated};
use std::env;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(crate) struct ModuleSourcePath {
    prefixes: Vec<PathBuf>,
    patterns: Option<Vec<(PathBuf, PathBuf)>>,
    modules: Vec<(String, Vec<PathBuf>)>,
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

impl ModuleSourcePath {
    pub fn add(&mut self, value: &str) -> Result<()> {
        if value.is_empty() {
            return Err(msg!(
                "compiler.err.no.value.for.option",
                "--module-source-path"
            ));
        }
        if let Some((name, paths)) = value.split_once('=') {
            if self.modules.iter().any(|(m, _)| m == name) {
                return Err(msg!(
                    "compiler.err.repeated.value.for.module.source.path",
                    name
                ));
            }
            if name.is_empty() || paths.is_empty() || paths.contains('*') {
                return Err(format!("invalid module-specific source path: {value}"));
            }
            self.modules.push((
                name.into(),
                env::split_paths(paths).map(|p| canonical(&p)).collect(),
            ));
        } else {
            if self.patterns.is_some() {
                return Err(msg!("compiler.err.multiple.values.for.module.source.path"));
            }
            let mut patterns = Vec::new();
            for path in env::split_paths(value) {
                let mut prefix = PathBuf::new();
                let mut suffix = PathBuf::new();
                let mut star = false;
                for component in path.components() {
                    let word = component.as_os_str();
                    if word == "*" && !star {
                        star = true;
                    } else if word.to_string_lossy().contains(['*', '{', '}']) {
                        return Err(format!(
                            "unsupported --module-source-path pattern: {}",
                            path.display()
                        ));
                    } else if star {
                        suffix.push(word);
                    } else {
                        prefix.push(word);
                    }
                }
                if prefix.as_os_str().is_empty() {
                    prefix.push(".");
                }
                patterns.push((canonical(&prefix), suffix));
                self.prefixes.push(prefix);
            }
            self.patterns = Some(patterns);
        }
        Ok(())
    }

    pub fn prefixes(&self) -> &[PathBuf] {
        &self.prefixes
    }

    pub fn current_output(&self, name: &str, class: &Path) -> bool {
        let Some(compiled) = class.metadata().and_then(|m| m.modified()).ok() else {
            return false;
        };
        self.roots(name).iter()
            .find_map(|root| root.join(SOURCE).metadata().ok()?.modified().ok())
            .is_some_and(|source| source <= compiled)
    }

    pub fn invalid_mapping(&self) -> Option<&str> {
        self.modules
            .iter()
            .find(|(_, roots)| roots.iter().any(|root| !root.is_dir()))
            .map(|(name, _)| name.as_str())
    }

    pub(crate) fn roots(&self, name: &str) -> Vec<PathBuf> {
        if let Some((_, roots)) = self.modules.iter().find(|(n, _)| n == name) {
            return roots.clone();
        }
        self.patterns
            .iter()
            .flatten()
            .map(|(root, suffix)| root.join(name).join(suffix))
            .collect()
    }

    /// -m adds source files whose corresponding class file is absent or
    /// older. Explicit operands are always compiled, including duplicates
    /// later removed by the normal file identity check.
    pub fn outdated(&self, name: &str, output: &Path) -> Result<Vec<(PathBuf, std::fs::Metadata)>> {
        let mut sources = Vec::new();
        let mut seen = HashSet::default();
        for root in self.roots(name) {
            let mut stack = vec![root.clone()];
            while let Some(dir) = stack.pop() {
                if !dir.is_dir() || !seen.insert(canonical(&dir)) {
                    continue;
                }
                let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                for entry in entries {
                    let path = entry.map_err(|e| e.to_string())?.path();
                    if path.is_dir() {
                        if path.file_name().and_then(|n| n.to_str()).is_some_and(crate::syntax::valid_identifier) {
                            stack.push(path);
                        }
                        continue;
                    }
                    if path.extension().is_none_or(|ext| ext != "java") {
                        continue;
                    }
                    let metadata = path.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
                    let relative = path.strip_prefix(&root).unwrap().with_extension("class");
                    let class = output.join(name).join(relative);
                    let current = class.metadata().and_then(|m| m.modified()).ok()
                        .zip(metadata.modified().ok()).is_some_and(|(class, source)| class >= source);
                    if !current && metadata.is_file() {
                        sources.push((path, metadata));
                    }
                }
            }
        }
        sources.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok(sources)
    }

    pub fn contains_module(&self, name: &str) -> bool {
        self.roots(name)
            .iter()
            .any(|root| root.join(SOURCE).is_file())
    }

    fn owner(&self, path: &Path) -> Option<String> {
        let path = canonical(path);
        if let Some((name, _)) = self
            .modules
            .iter()
            .find(|(_, roots)| roots.iter().any(|r| path.starts_with(r)))
        {
            return Some(name.clone());
        }
        for (root, suffix) in self.patterns.iter().flatten() {
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let mut components = relative.components();
            let Some(name) = components.next().and_then(|p| p.as_os_str().to_str()) else {
                continue;
            };
            if components.as_path().starts_with(suffix)
                && !self.modules.iter().any(|(n, _)| n == name)
                && self.contains_module(name)
            {
                return Some(name.to_owned());
            }
        }
        None
    }

    pub fn select(
        &self,
        inputs: Vec<PathBuf>,
        texts: &HashMap<PathBuf, Translated>,
        release: u8,
        raw: bool,
    ) -> Result<std::result::Result<Vec<Selection>, Report>> {
        let mut selected: Vec<Selection> = Vec::new();
        let mut report = Report::default();
        for (position, path) in inputs.into_iter().enumerate() {
            let descriptor = path.file_name().is_some_and(|n| n == SOURCE);
            let text = &texts[&path];
            let names = elsa::sync::FrozenVec::new();
            let source = Source::new(text, release, &names)?;
            // Malformed numbers leave a token to parse, so the file's other errors follow.
            let lexical = source
                .lexical_errors
                .iter()
                .find(|e| !matches!(e.2, crate::diagnostics::LexicalError::Number(_)));
            if let Some((_, offset, issue)) = lexical {
                report.errors.push(super::located(
                    &path,
                    text,
                    *offset,
                    &issue.message(raw),
                    raw,
                ));
                continue;
            }
            let header = source.module_source_package();
            if header.is_none() && !descriptor {
                continue;
            }
            let owner = self.owner(&path);
            let roots = owner.as_deref().map(|n| self.roots(n)).unwrap_or_default();
            let issue = if descriptor && (header.is_none() || source.ordinary_module_source()) {
                Some("expected.module")
            } else if descriptor
                && !roots
                    .iter()
                    .any(|root| canonical(&root.join(SOURCE)) == canonical(&path))
            {
                Some("module.not.found.on.module.source.path")
            } else if owner.is_none() {
                Some("not.in.module.on.module.source.path")
            } else if !descriptor && header == Some(false) {
                Some("unnamed.pkg.not.allowed.named.modules")
            } else {
                None
            };
            if let Some(key) = issue {
                let message = diag!(raw, &format!("compiler.err.{key}"));
                report
                    .errors
                    .push(super::located(&path, text, source.start(), &message, raw));
                continue;
            }
            let name = owner.unwrap();
            let index = selected.iter().position(|item| item.name == name).unwrap_or_else(|| {
                selected.push(Selection {
                    name, roots, explicit: false, inputs: Vec::new(), first_class: usize::MAX,
                });
                selected.len() - 1
            });
            if descriptor {
                selected[index].explicit = true;
            } else {
                selected[index].first_class = selected[index].first_class.min(position);
            }
            selected[index].inputs.push(path);
        }
        Ok(if report.errors.is_empty() {
            Ok(selected)
        } else {
            Err(report)
        })
    }
}

pub(crate) struct Selection {
    pub name: String,
    pub roots: Vec<PathBuf>,
    pub explicit: bool,
    pub first_class: usize,
    pub inputs: Vec<PathBuf>,
}

pub(crate) struct Batch<'a> {
    pub inputs: Vec<PathBuf>,
    pub modules: &'a [ModuleUnit],
    pub generated: Option<&'a Path>,
    pub output: &'a Path,
    pub headers: &'a crate::session::BatchHeaders,
    pub generation_started: &'a std::cell::Cell<bool>,
}

/// Keep intermediate outputs visible to subsequent modules, but do not
/// install them in the requested directory on a graph or resolution error.
pub fn publish(root: &Path, output: &Path, omitted: &HashSet<PathBuf>) -> Result<()> {
    if omitted.contains(root) || !root.exists() {
        return Ok(());
    }
    if root.is_file() {
        let bytes = std::fs::read(root).map_err(|e| e.to_string())?;
        return crate::output::write_files(&[(output.to_owned(), bytes)]);
    }
    for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let dest = output.join(entry.file_name());
        let path = entry.path();
        publish(&path, &dest, omitted)?;
    }
    Ok(())
}

impl Selection {
    /// Each module has its own namespace and output directory. Resolve its
    /// explicit dependencies first, keeping command line order where possible.
    pub fn ordered(
        selected: Vec<Self>,
        load: impl Fn(&Path) -> Result<Translated>,
        versions: crate::versions::Versions,
        raw: bool,
        reads: &[String],
    ) -> Result<std::result::Result<Vec<(Self, ModuleUnit)>, Report>> {
        let mut units = HashMap::default();
        for item in &selected {
            let mut inputs = item.inputs.clone();
            let unit = match ModuleUnit::locate(&mut inputs, Some(&item.roots), &load, true, versions, raw)? {
                Ok(unit) => unit,
                Err(message) => return Ok(Err(item.descriptor_error(message, raw))),
            };
            let report = item.check(unit.as_ref(), raw);
            if !report.errors.is_empty() {
                return Ok(Err(report));
            }
            units.insert(item.name.clone(), unit.unwrap());
        }
        let mut pending = selected;
        let mut ordered = Vec::new();
        while !pending.is_empty() {
            // A read edge added on the command line can be cyclic. Prefer
            // its target first without requiring an acyclic reads graph.
            let ready = pending.iter().enumerate().filter(|(_, item)| {
                (item.name == "java.base" || !units.contains_key("java.base"))
                    && units[&item.name].declaration.requires.iter()
                        .all(|r| !units.contains_key(&r.module.name))
            }).min_by_key(|(_, item)| {
                reads.iter().filter_map(|s| s.split_once('='))
                    .filter(|(from, _)| *from == item.name)
                    .flat_map(|(_, targets)| targets.split(','))
                    .any(|name| units.contains_key(name))
            });
            if let Some((index, _)) = ready {
                let item = pending.remove(index);
                let unit = units.remove(&item.name).unwrap();
                ordered.push((item, unit));
                continue;
            }
            // A remaining module may only depend on a cycle. Diagnose edges
            // which actually lead back to the declaring module.
            let mut report = Report::default();
            for item in &pending {
                let unit = &units[&item.name];
                for req in &unit.declaration.requires {
                    let mut seen = HashSet::default();
                    let mut stack = vec![&req.module.name];
                    while let Some(name) = stack.pop() {
                        if name == &item.name || item.name == "java.base" && units.contains_key(name) {
                            let issue = super::Issue::CyclicRequires(req.module.name.clone());
                            report.errors.push(unit.located(req.module.offset, &issue.message(raw), raw));
                            report.keys.push("compiler.err.cyclic.requires".into());
                            break;
                        }
                        if seen.insert(name) && let Some(next) = units.get(name) {
                            stack.extend(next.declaration.requires.iter().map(|r| &r.module.name));
                        }
                    }
                }
            }
            return Ok(Err(report));
        }
        Ok(Ok(ordered))
    }

    pub fn check(&self, unit: Option<&ModuleUnit>, raw: bool) -> Report {
        let name = &self.name;
        let Some(unit) = unit else {
            let key = "compiler.err.module.not.found";
            return Report::failure(crate::messages::error_line(raw, key, &[name]));
        };
        if unit.name() == name {
            return Report::default();
        }
        let actual = unit.name();
        let message =
            crate::messages::diag!(raw, "compiler.err.module.name.mismatch", actual, name);
        self.descriptor_error(
            unit.located(
                if self.explicit {
                    unit.declaration.name_offset
                } else {
                    unit.declaration.start
                },
                &message,
                raw,
            ),
            raw,
        )
    }

    pub fn descriptor_error(&self, message: String, raw: bool) -> Report {
        let mut report = Report::failure(message);
        let name = &self.name;
        if !self.explicit {
            let symbol = format!("{name}.module-info");
            let reason = frag!(raw, "compiler.misc.cant.resolve.modules");
            let key = "compiler.err.cant.access";
            let message = crate::messages::error_line(raw, key, &[&symbol, &reason]);
            report.errors.push(message);
        }
        report
    }
}
