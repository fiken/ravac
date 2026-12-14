use super::{ModuleUnit, Report, SOURCE};
use crate::hash::HashMap;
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

    fn roots(&self, name: &str) -> Vec<PathBuf> {
        if let Some((_, roots)) = self.modules.iter().find(|(n, _)| n == name) {
            return roots.clone();
        }
        self.patterns
            .iter()
            .flatten()
            .map(|(root, suffix)| root.join(name).join(suffix))
            .collect()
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
        inputs: &mut Vec<PathBuf>,
        texts: &HashMap<PathBuf, Translated>,
        release: u8,
        raw: bool,
    ) -> Result<std::result::Result<Option<Selection>, Report>> {
        let mut selected: Option<Selection> = None;
        let mut report = Report::default();
        let mut retained = Vec::with_capacity(inputs.len());
        for path in inputs.drain(..) {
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
            if let Some(other) = selected.as_ref()
                && other.name != name
            {
                return Err(
                    "compiling several source modules together is not yet supported".into(),
                );
            }
            selected
                .get_or_insert_with(|| Selection {
                    name,
                    roots,
                    explicit: false,
                })
                .explicit |= descriptor;
            retained.push(path);
        }
        *inputs = retained;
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
}

impl Selection {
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
