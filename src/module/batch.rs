//! Schedule modules in one compilation and publish only the resulting outputs.

use super::source_path::Selection;
use crate::hash::{HashMap, HashSet};
use crate::lint::Lint;
use crate::session::BatchHeaders;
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

/// Keep diagnostics until the batch has finished. A module may be reopened
/// to compile another class requested by a later module.
#[derive(Default)]
struct BatchDiagnostics {
    entries: Vec<(Option<usize>, Vec<String>, (usize, usize))>,
}

impl BatchDiagnostics {
    fn record(&mut self, owner: Option<usize>, lines: Vec<String>, counts: (usize, usize)) {
        if owner.is_some() {
            self.entries.retain(|(old, _, _)| *old != owner);
        }
        self.entries.push((owner, lines, counts));
    }

    fn print(self, lint: &mut crate::lint::Lint) {
        for (_, lines, (errors, warnings)) in self.entries {
            for message in lines {
                diagnosticln!("{message}");
            }
            lint.error_count += errors;
            lint.warning_count += warnings;
        }
    }
}

pub(crate) struct Job<'a> {
    pub inputs: Vec<PathBuf>,
    pub jobs: &'a [Selection],
    pub signatures_only: bool,
    pub requested: &'a std::cell::RefCell<Vec<(usize, PathBuf)>>,
    pub generated: Option<&'a Path>,
    pub output: &'a Path,
    pub staged: &'a std::rc::Rc<classpath::StagedModules>,
    pub headers: &'a BatchHeaders,
    pub generation_started: &'a std::cell::Cell<bool>,
}

/// Keep intermediate outputs visible to subsequent modules, but do not
/// install them in the requested directory on a graph or resolution error.
fn publish(root: &Path, output: &Path, omitted: &HashSet<PathBuf>) -> Result<()> {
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

pub(crate) struct Batch<'a> {
    pub jobs: Vec<Selection>,
    pub headers: BatchHeaders,
    pub dest: &'a Path,
    pub header_dir: Option<&'a Path>,
    pub generated: Option<&'a Path>,
    pub emit_implicit: bool,
    pub source_texts: &'a HashMap<PathBuf, Translated>,
    pub draw_diagnostics: bool,
}

impl Batch<'_> {
    pub fn run(
        self,
        lint: &mut Lint,
        print_counts: impl FnOnce(&mut Lint),
        compile: impl Fn(Job<'_>) -> Result<ExitCode>,
    ) -> Result<ExitCode> {
        let Self {
            mut jobs, headers, dest, header_dir, generated, emit_implicit, source_texts, draw_diagnostics,
        } = self;
        let output = processing::Scratch::new()?;
        let stages = classpath::StagedModules::new(&output.0);
        let published = |item: &Selection| item.output(&output.0);
        let mut failure = None;
        let mut messages = BatchDiagnostics::default();
        let capture = header_dir.is_some() || emit_implicit;
        let mut queue = Queue::new(&jobs, emit_implicit);
        let mut descriptors_only = false;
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
            let generation_started = std::cell::Cell::new(false);
            stages.invalidate(&item.name);
            let job = Job {
                staged: &stages,
                generation_started: &generation_started,
                inputs,
                jobs: &jobs,
                signatures_only,
                requested: &requests,
                output: &output.0,
                headers: &headers,
                generated,
            };
            let run = || compile(job);
            let (status, lines) = if capture || signatures_only {
                let (result, lines) = console::capture(run);
                (result?, lines)
            } else {
                (run()?, Vec::new())
            };
            let counts = headers.counts.take();
            let more = requests.into_inner();
            if !more.is_empty() {
                queue.retry((index, signatures_only), &mut jobs, more);
                continue;
            }
            if !signatures_only || status != ExitCode::SUCCESS {
                messages.record((!signatures_only).then_some(index), lines, counts);
            }
            if status != ExitCode::SUCCESS {
                // An Enter error prevents all output. A later error
                // leaves the descriptors and preceding classes.
                if queue.generating_implicit && signatures_only {
                    // A type first used by a method body can fail
                    // after the caller's class has been generated.
                    descriptors_only = true;
                } else if !generation_started.get() {
                    messages.print(lint);
                    lint.print_counts();
                    return Ok(status);
                }
                // A reopened explicit module already completed its
                // original inputs before the new source was found.
                let first = if queue.generating_implicit && !item.implicit {
                    usize::MAX
                } else {
                    item.first_class
                };
                failure = Some(failure.map_or(first, |f: usize| f.min(first)));
            }
        }
        let mut omitted = HashSet::default();
        if let Some(first) = failure {
            for item in jobs.iter().filter(|job| job.first_class > first) {
                headers.discard_module(&published(item));
            }
        }
        if let Some(message) = headers.check(source_texts, draw_diagnostics, &mut omitted) {
            let report = super::Report::failure(message);
            let _ = report.print(lint);
            failure = Some(failure.unwrap_or(usize::MAX));
        }
        if capture {
            messages.print(lint);
            print_counts(lint);
        }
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
