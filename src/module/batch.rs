//! Schedule modules in one compilation and publish only the resulting outputs.

use super::source_path::Selection;
use crate::hash::{HashMap, HashSet};
use crate::lint::{Lint, Mandatory};
use crate::phases::{self, Recorded};
use crate::session::{BatchHeaders, belongs};
use crate::syntax::{Result, unicode::Translated};
use crate::{classpath, console, processing};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Enter a requested type in its own module, then retry the reader with
/// the new signatures. Implicit bodies follow the explicitly selected
/// modules, in order of first use, and are skipped under -implicit:none.
struct Queue {
    pending: Vec<(usize, bool)>,
    implicit: Vec<usize>,
    emit: bool,
    order: usize,
    generating_implicit: bool,
}

impl Queue {
    fn new(jobs: &[Selection], emit: bool) -> Self {
        let pending = (0..jobs.len()).rev().filter(|&i| !jobs[i].implicit)
            .map(|i| (i, false)).collect();
        let implicit = (0..jobs.len()).filter(|&i| emit && jobs[i].implicit).collect();
        let order = jobs.iter().map(|job| job.inputs.len()).sum();
        Self { pending, implicit, emit, order, generating_implicit: false }
    }

    fn next(&mut self, jobs: &[Selection]) -> Option<(usize, bool)> {
        self.pending.pop().or_else(|| {
            let (position, _) = self.implicit.iter().enumerate()
                .min_by_key(|&(_, &i)| jobs[i].first_class)?;
            self.generating_implicit = true;
            Some((self.implicit.remove(position), false))
        })
    }

    fn retry(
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

/// The diagnostics of one compiled module.
struct Entry {
    owner: Option<usize>,
    /// Printed before the method bodies, or everything if `recorded` is empty.
    lines: Vec<String>,
    counts: (usize, usize),
    recorded: Option<Recorded>,
    /// From an implicit module that a method body asked for.
    late: bool,
}

/// Keep diagnostics until the batch has finished. A module may be reopened
/// to compile another class requested by a later module.
#[derive(Default)]
struct BatchDiagnostics {
    entries: Vec<Entry>,
}

impl BatchDiagnostics {
    fn record(&mut self, entry: Entry) {
        if entry.owner.is_some() {
            self.entries.retain(|old| old.owner != entry.owner);
        }
        self.entries.push(entry);
    }

    /// The errors so far, except in `module`, which is compiled again.
    fn errors(&self, module: usize) -> usize {
        self.entries.iter().filter(|entry| entry.owner != Some(module))
            .map(|entry| entry.recorded.as_ref().map_or(entry.counts, |r| r.counts).0)
            .sum()
    }

    fn print(&mut self, late: bool, lint: &mut Lint) -> Vec<Recorded> {
        let mut bodies = vec![];
        for Entry { lines, counts, recorded, .. } in self.entries.extract_if(.., |entry| entry.late == late) {
            for message in lines {
                diagnosticln!("{message}");
            }
            let (errors, warnings) = recorded.as_ref().map_or(counts, |r| r.counts);
            lint.error_count += errors;
            lint.warning_count += warnings;
            bodies.extend(recorded);
        }
        bodies
    }
}

pub(crate) struct Job<'a> {
    pub inputs: Vec<PathBuf>,
    pub jobs: &'a [Selection],
    pub signatures_only: bool,
    pub parse_only: bool,
    pub requested: &'a std::cell::RefCell<Vec<(usize, PathBuf)>>,
    pub generated: Option<&'a Path>,
    pub output: &'a Path,
    pub staged: &'a std::rc::Rc<classpath::StagedModules>,
    pub headers: &'a BatchHeaders,
    pub recorded: &'a std::cell::RefCell<Option<Recorded>>,
    pub counts: std::rc::Rc<std::cell::Cell<(usize, usize)>>,
    /// Reported by the other modules.
    pub errors: usize,
}

/// Keep intermediate outputs visible to subsequent modules, but do not
/// install them in the requested directory on a graph or resolution error.
fn publish(root: &Path, output: &Path, omitted: &HashSet<PathBuf>) -> Result<()> {
    if omitted.contains(root) || belongs(root, |top| omitted.contains(top)) || !root.exists() {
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

pub(crate) struct Batch<'a> {
    pub jobs: Vec<Selection>,
    pub headers: BatchHeaders,
    pub dest: &'a Path,
    pub header_dir: Option<&'a Path>,
    pub generated: Option<&'a Path>,
    pub emit_implicit: bool,
    pub source_texts: &'a HashMap<PathBuf, Translated>,
    pub draw_diagnostics: bool,
    pub policy: phases::Policy,
    pub stop: phases::StopPolicy,
    pub compiler_level: u8,
}

impl Batch<'_> {
    pub fn run(
        self,
        lint: &mut Lint,
        print_counts: impl FnOnce(&mut Lint),
        compile: impl Fn(Job<'_>) -> Result<ExitCode>,
    ) -> Result<ExitCode> {
        let Self {
            mut jobs, mut headers, dest, header_dir, generated, emit_implicit, source_texts, draw_diagnostics,
            policy, stop, compiler_level,
        } = self;
        let output = processing::Scratch::new()?;
        let stages = classpath::StagedModules::new(&output.0);
        let published = |item: &Selection| item.output(&output.0);
        let mut failure = None;
        let mut messages = BatchDiagnostics::default();
        let mut queue = Queue::new(&jobs, emit_implicit);
        let mut descriptors_only = false;
        let mut graph_errors = BatchDiagnostics::default();
        let mut parse_only = false;
        while let Some((index, signatures_only)) = queue.next(&jobs) {
            let item = &jobs[index];
            let mut inputs = item.inputs.clone();
            if descriptors_only {
                if signatures_only { continue; }
                inputs.retain(|path| path.ends_with("module-info.java"));
            }
            if inputs.is_empty() {
                continue;
            }
            // A newly discovered type can reopen a module already
            // generated. Keep only its final headers and diagnostics.
            if queue.generating_implicit && !signatures_only {
                headers.discard_module(&published(item));
            }
            let requests = std::cell::RefCell::new(Vec::new());
            let recorded = std::cell::RefCell::new(None);
            let counts = std::rc::Rc::default();
            stages.invalidate(&item.name);
            let job = Job {
                staged: &stages,
                recorded: &recorded,
                counts: std::rc::Rc::clone(&counts),
                inputs,
                jobs: &jobs,
                signatures_only,
                parse_only,
                requested: &requests,
                output: &output.0,
                headers: &headers,
                generated,
                errors: messages.errors(index),
            };
            let (result, lines) = console::capture(|| compile(job));
            let status = result?;
            if parse_only {
                if status != ExitCode::SUCCESS {
                    messages.entries.push(Entry {
                        owner: Some(index), lines, counts: counts.get(), recorded: None, late: false,
                    });
                }
                continue;
            }
            let recorded = recorded.take();
            let entered = recorded.is_some();
            let more = requests.into_inner();
            if !more.is_empty() {
                queue.retry((index, signatures_only), &mut jobs, more);
                continue;
            }
            if !signatures_only || status != ExitCode::SUCCESS {
                messages.record(Entry {
                    owner: (!signatures_only).then_some(index),
                    lines,
                    counts: counts.get(),
                    recorded,
                    late: queue.generating_implicit && signatures_only,
                });
            }
            if status != ExitCode::SUCCESS {
                // An Enter error prevents all output. A later error
                // leaves the descriptors and preceding classes.
                if queue.generating_implicit && signatures_only {
                    // A type first used by a method body can fail
                    // after the caller's class has been generated.
                    descriptors_only = true;
                    // A reopened explicit module already completed its
                    // original inputs before the new source was found.
                    let first = if item.implicit { item.first_class } else { usize::MAX };
                    failure = Some(failure.map_or(first, |f: usize| f.min(first)));
                } else if !entered {
                    // javac parses all modules and resolves their graph before it enters any.
                    messages.entries.retain(|entry| entry.recorded.is_none());
                    graph_errors = std::mem::take(&mut messages);
                    parse_only = true;
                    queue = Queue::new(&jobs, false);
                }
            }
        }
        if parse_only {
            if messages.entries.is_empty() {
                messages = graph_errors;
            }
            messages.print(false, lint);
            print_counts(lint);
            return Ok(ExitCode::FAILURE);
        }
        let mut omitted = HashSet::default();
        if let Some(first) = failure {
            for item in jobs.iter().filter(|job| job.first_class > first) {
                headers.discard_module(&published(item));
            }
        }
        let mut mandatory = Mandatory::default();
        let mut modules = vec![];
        let mut units = vec![];
        for recorded in messages.print(false, lint) {
            mandatory.append(recorded.mandatory);
            lint.preview.append(recorded.preview);
            modules.extend(recorded.module);
            units.extend(recorded.units);
        }
        // javac loads descriptors that are not on the command line first.
        modules.sort_by_key(|module| headers.position(&module.path).wrapping_add(1));
        units.sort_by_key(|unit| headers.position(&unit.path));
        let mandatory = phases::publish_modules(
            (policy, stop), modules, units, mandatory, lint, draw_diagnostics, &mut omitted,
            |top, omitted| headers.generate(top, source_texts, draw_diagnostics, omitted),
        )?;
        headers.finish(&mut omitted);
        messages.print(true, lint);
        if lint.error_count > 0 {
            failure = Some(failure.unwrap_or(usize::MAX));
        }
        for note in lint.mandatory_notes(&mandatory, compiler_level, draw_diagnostics) {
            diagnosticln!("{}", lint.unpositioned(&note, draw_diagnostics));
        }
        lint.preview.print_notes(draw_diagnostics, &lint.expected);
        print_counts(lint);
        for item in &jobs {
            if item.implicit && !emit_implicit { continue; }
            let from = published(item);
            let to = dest.join(&item.name);
            if failure.is_some_and(|first| item.first_class > first) {
                let descriptor = Path::new("module-info.class");
                publish(&from.join(descriptor), &to.join(descriptor), &omitted)?;
                continue;
            }
            publish(&from, &to, &omitted)?;
            if let Some(dir) = header_dir {
                let headers = output.0.join("headers").join(&item.name);
                publish(&headers, &dir.join(&item.name), &omitted)?;
            }
        }
        Ok(if failure.is_some() { ExitCode::FAILURE } else { ExitCode::SUCCESS })
    }
}
