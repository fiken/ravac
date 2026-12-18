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

/// A named module with an explicit source path cannot take unrelated
/// inputs from outside its source, patch and generated-source locations.
pub fn check_locations(
    files: &[PathBuf],
    roots: &[PathBuf],
    load: impl Fn(&Path) -> Result<Translated>,
    raw: bool,
) -> Result<Report> {
    let roots: Vec<_> = roots.iter().filter_map(|p| p.canonicalize().ok()).collect();
    let mut report = Report::default();
    for path in files {
        let file = canonical(path);
        if !roots.iter().any(|root| file.starts_with(root)) {
            let text = load(path)?;
            let message = diag!(raw, "compiler.err.file.sb.on.source.or.patch.path.for.module");
            report.errors.push(super::located(path, &text, 0, &message, raw));
        }
    }
    Ok(report)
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

    /// Trace only requires edges that lead to source modules. Class files for
    /// those modules are requested by source lookup, not by a directory walk.
    pub fn plan<'a>(
        &self,
        jobs: &mut Vec<Selection>,
        reads: &[String],
        output: &Path,
        prefer_source: bool,
        roots: impl Iterator<Item = &'a str>,
        load: impl Fn(&Path) -> Result<Translated>,
        versions: crate::versions::Versions,
        raw: bool,
    ) -> Result<std::result::Result<(), Report>> {
        let mut seen: HashSet<_> = jobs.iter().map(|job| job.name.clone()).collect();
        let mut extra = roots;
        let mut edges = HashMap::default();
        let mut i = 0;
        while i < jobs.len() {
            let job = &mut jobs[i];
            i += 1;
            let dir = output.join(&job.name);
            let requires = if !job.explicit && !prefer_source
                && self.current_output(&job.name, &dir.join("module-info.class"))
            {
                // A current descriptor takes precedence over the source
                // even if that source would fail to parse.
                crate::classpath::compiled_module(&dir, versions.latest, raw)
                    .ok().flatten().map(|(_, requires)| requires).unwrap_or_default()
            } else {
                let mut descriptors = job.inputs.iter().filter(|p| p.ends_with(SOURCE)).cloned().collect();
                let unit = match ModuleUnit::locate(
                    &mut descriptors, Some(&job.roots), &load, true, versions, raw,
                )? {
                    Ok(unit) => unit,
                    Err(message) => return Ok(Err(job.descriptor_error(message, raw))),
                };
                let report = job.check(unit.as_ref(), raw);
                if !report.errors.is_empty() {
                    return Ok(Err(report));
                }
                let unit = unit.unwrap();
                let requires = unit.dependences().1;
                job.unit = Some(Box::new(unit));
                requires
            };
            edges.insert(job.name.clone(), requires.clone());
            for name in requires.into_iter().chain(extra.by_ref().map(str::to_owned)) {
                if !name.split('.').all(crate::syntax::valid_identifier) || !seen.insert(name.clone()) {
                    continue;
                }
                let roots = self.roots(&name);
                let Some(descriptor) = roots.iter().map(|r| r.join(SOURCE)).find(|p| p.is_file()) else {
                    continue;
                };
                let current = !prefer_source && self.current_output(&name, &output.join(&name).join("module-info.class"));
                let job = Selection {
                    name, roots, explicit: !current, implicit: true, unit: None,
                    inputs: if current { vec![] } else { vec![descriptor] },
                    first_class: usize::MAX,
                };
                jobs.push(job);
            }
        }
        if jobs.len() > 1 {
            *jobs = match Selection::ordered(std::mem::take(jobs), edges, raw, reads) {
                Ok(ordered) => ordered,
                Err(report) => return Ok(Err(report)),
            };
        }
        Ok(Ok(()))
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
        patches: &HashMap<PathBuf, String>,
        release: u8,
        raw: bool,
    ) -> Result<std::result::Result<Vec<Selection>, Report>> {
        let mut selected: Vec<Selection> = Vec::new();
        let mut report = Report::default();
        enum Unit {
            Skip,
            Error(String),
            Module(String, bool),
        }
        // Tokenization and module ownership are independent for each input.
        // Merge in source order to preserve diagnostics and the generation schedule.
        let units = crate::map_source_files(inputs.len(), |i| {
            let path = &inputs[i];
            let descriptor = path.file_name().is_some_and(|n| n == SOURCE);
            let text = &texts[path];
            let names = elsa::sync::FrozenVec::new();
            let source = Source::new(text, release, &names)?;
            // Malformed numbers leave a token to parse, so the file's other errors follow.
            let lexical = source
                .lexical_errors
                .iter()
                .find(|e| !matches!(e.2, crate::diagnostics::LexicalError::Number(_)));
            if let Some((_, offset, issue)) = lexical {
                return Ok(Unit::Error(super::located(
                    path,
                    text,
                    *offset,
                    &issue.message(raw),
                    raw,
                )));
            }
            let header = source.module_source_package();
            if header.is_none() && !descriptor {
                return Ok(Unit::Skip);
            }
            let mut owner = self.owner(path);
            let patch = if patches.is_empty() {
                None
            } else {
                canonical(path).ancestors().find_map(|dir| patches.get(dir))
            };
            if let Some(patch) = patch {
                if let Some(name) = &owner && name != patch {
                    let message = diag!(raw, "compiler.err.file.patched.and.msp", patch, name);
                    return Ok(Unit::Error(super::located(path, text, source.start(), &message, raw)));
                }
                if owner.is_none() && self.contains_module(patch) {
                    owner = Some(patch.clone());
                }
            }
            let issue = if descriptor && (header.is_none() || source.ordinary_module_source()) {
                Some("expected.module")
            } else if descriptor && patch.is_none()
                && !owner.as_deref().into_iter().flat_map(|n| self.roots(n))
                    .any(|root| canonical(&root.join(SOURCE)) == canonical(path))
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
                return Ok(Unit::Error(super::located(path, text, source.start(), &message, raw)));
            }
            Ok(Unit::Module(owner.unwrap(), descriptor))
        })?;
        for (position, (path, unit)) in inputs.into_iter().zip(units).enumerate() {
            let (name, descriptor) = match unit {
                Unit::Skip => continue,
                Unit::Error(message) => {
                    report.errors.push(message);
                    continue;
                }
                Unit::Module(name, descriptor) => (name, descriptor),
            };
            let index = selected.iter().position(|item| item.name == name).unwrap_or_else(|| {
                let roots = self.roots(&name);
                selected.push(Selection {
                    name, roots, explicit: false, implicit: false, unit: None, inputs: Vec::new(), first_class: usize::MAX,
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
    pub implicit: bool,
    /// The descriptor for the batch graph, absent for current binaries.
    pub unit: Option<Box<ModuleUnit>>,
    pub first_class: usize,
    pub inputs: Vec<PathBuf>,
}

/// Enter a requested type in its own module, then retry the reader with
/// the new signatures. Implicit bodies follow the explicitly selected
/// modules, in order of first use, and are skipped under -implicit:none.
pub(crate) struct Queue {
    pending: Vec<(usize, bool)>,
    implicit: Vec<usize>,
    emit: bool,
    order: usize,
    pub generating_implicit: bool,
}

impl Queue {
    pub fn new(jobs: &[Selection], emit: bool) -> Self {
        let pending = (0..jobs.len()).rev().filter(|&i| !jobs[i].implicit)
            .map(|i| (i, false)).collect();
        let implicit = (0..jobs.len()).filter(|&i| emit && jobs[i].implicit).collect();
        let order = jobs.iter().map(|job| job.inputs.len()).sum();
        Self { pending, implicit, emit, order, generating_implicit: false }
    }

    pub fn next(&mut self, jobs: &[Selection]) -> Option<(usize, bool)> {
        self.pending.pop().or_else(|| {
            let (position, _) = self.implicit.iter().enumerate()
                .min_by_key(|&(_, &i)| jobs[i].first_class)?;
            self.generating_implicit = true;
            Some((self.implicit.remove(position), false))
        })
    }

    pub fn retry(
        &mut self,
        task: (usize, bool),
        jobs: &mut [Selection],
        requests: Vec<(usize, PathBuf)>,
    ) {
        self.pending.push(task);
        for (owner, path) in requests {
            let job = &mut jobs[owner];
            if job.inputs.contains(&path) {
                continue;
            }
            if job.first_class == usize::MAX {
                job.first_class = self.order;
                self.order += 1;
            }
            job.inputs.push(path);
            if self.emit && !self.implicit.contains(&owner) && !self.pending.contains(&(owner, false)) {
                self.implicit.push(owner);
            }
            // Promote an already queued owner if the current request
            // needs another one of its types before it can finish.
            self.pending.retain(|&task| task != (owner, true));
            self.pending.push((owner, true));
        }
    }
}

/// Keep diagnostics until the batch has finished. A module may be reopened
/// to compile another class requested by a later module.
#[derive(Default)]
pub(crate) struct BatchDiagnostics {
    entries: Vec<(Option<usize>, Vec<String>, (usize, usize))>,
}

impl BatchDiagnostics {
    pub fn record(&mut self, owner: Option<usize>, lines: Vec<String>, counts: (usize, usize)) {
        if owner.is_some() {
            self.entries.retain(|(old, _, _)| *old != owner);
        }
        self.entries.push((owner, lines, counts));
    }

    pub fn print(self, lint: &mut crate::lint::Lint) {
        for (_, lines, (errors, warnings)) in self.entries {
            for message in lines {
                diagnosticln!("{message}");
            }
            lint.error_count += errors;
            lint.warning_count += warnings;
        }
    }
}

pub(crate) struct Batch<'a> {
    pub inputs: Vec<PathBuf>,
    pub jobs: &'a [Selection],
    pub signatures_only: bool,
    pub requested: &'a std::cell::RefCell<Vec<(usize, PathBuf)>>,
    pub generated: Option<&'a Path>,
    pub output: &'a Path,
    pub staged: &'a std::rc::Rc<crate::classpath::StagedModules>,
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
    // Signatures without code attributes live under signatures/ for lookup.
    // Never publish those files, even if body attribution fails partway.
    pub fn output(&self, root: &Path) -> PathBuf {
        root.join(if self.implicit { "implicit" } else { "classes" }).join(&self.name)
    }

    /// Each module has its own namespace and output directory. Resolve its
    /// explicit dependencies first, keeping command line order where possible.
    fn ordered(
        mut pending: Vec<Self>,
        mut edges: HashMap<String, Vec<String>>,
        raw: bool,
        reads: &[String],
    ) -> std::result::Result<Vec<Self>, Report> {
        let mut ordered = Vec::new();
        while !pending.is_empty() {
            // A read edge added on the command line can be cyclic. Prefer
            // its target first without requiring an acyclic reads graph.
            let ready = pending.iter().enumerate().filter(|(_, item)| {
                (item.name == "java.base" || !edges.contains_key("java.base"))
                    && edges[&item.name].iter()
                        .all(|r| !edges.contains_key(r))
            }).min_by_key(|(_, item)| {
                reads.iter().filter_map(|s| s.split_once('='))
                    .filter(|(from, _)| *from == item.name)
                    .flat_map(|(_, targets)| targets.split(','))
                    .any(|name| edges.contains_key(name))
            });
            if let Some((index, _)) = ready {
                let item = pending.remove(index);
                edges.remove(&item.name);
                ordered.push(item);
                continue;
            }
            // A remaining module may only depend on a cycle. Diagnose edges
            // which actually lead back to the declaring module.
            let mut report = Report::default();
            for item in &pending {
                let Some(unit) = item.unit.as_deref() else { continue };
                for req in &unit.declaration.requires {
                    let mut seen = HashSet::default();
                    let mut stack = vec![&req.module.name];
                    while let Some(name) = stack.pop() {
                        if name == &item.name || item.name == "java.base" && edges.contains_key(name) {
                            let issue = super::Issue::CyclicRequires(req.module.name.clone());
                            report.errors.push(unit.located(req.module.offset, &issue.message(raw), raw));
                            report.keys.push("compiler.err.cyclic.requires".into());
                            break;
                        }
                        if seen.insert(name) && let Some(next) = edges.get(name) {
                            stack.extend(next);
                        }
                    }
                }
            }
            if report.errors.is_empty() {
                // A cycle entirely in binaries has no source directive.
                ordered.extend(pending);
                break;
            }
            return Err(report);
        }
        Ok(ordered)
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
