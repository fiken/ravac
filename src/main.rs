#[macro_use]
mod console;
mod alloc;
mod annotation;
mod arguments;
mod class_names;
mod classfile;
mod classformat;
mod classpath;
mod compile;
mod constant;
mod diagnostics;
mod encoding;
mod hash;
mod late;
mod lint;
mod module;
mod options;
mod output;
mod parallel;
mod phases;
mod processing;
mod restart;
mod session;
mod signature;
mod syntax;
mod types;
mod versions;

use phases::Phase;
use restart::{Outcome, Reason};
use std::{
    fs,
    ops::ControlFlow,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
};
use syntax::Result;

/// Moves body annotation errors of locals to the position javac attributes them at.
fn anchor_body_annotations(
    entries: &mut [(usize, usize, impl Sized)],
    anchors: Vec<(usize, usize, usize)>,
) {
    for (file, offset, anchor) in anchors {
        if let Some(entry) = entries.iter_mut().find(|e| e.0 == file && e.1 == offset) {
            entry.1 = anchor;
        }
    }
}

/// Returns `None` for missing files and on non-Unix platforms.
fn inode(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Included source files by canonical path. Equal canonical paths have the same inode, so
/// canonicalize only on a repeated inode.
#[derive(Default)]
struct KnownSources {
    paths: crate::hash::HashSet<PathBuf>,
    inodes: crate::hash::HashSet<(u64, u64)>,
    deferred: Vec<PathBuf>,
}

impl KnownSources {
    fn insert(&mut self, path: &Path, inode: Option<(u64, u64)>) -> bool {
        let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let Some(inode) = inode else {
            return self.paths.insert(canonical(path));
        };
        if self.inodes.insert(inode) {
            self.deferred.push(path.to_owned());
            return true;
        }
        for earlier in self.deferred.drain(..) {
            self.paths.insert(canonical(&earlier));
        }
        self.paths.insert(canonical(path))
    }
}

fn parallel_reads(count: usize) -> bool {
    let workers = thread::available_parallelism().map_or(1, |n| n.get());
    count >= 64 && count.div_ceil(workers).max(32) < count
}

fn map_source_files<T: Send>(
    count: usize,
    process: impl Fn(usize) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let collect = |start, end| (start..end).map(&process).collect::<Result<Vec<_>>>();
    if !parallel_reads(count) {
        return collect(0, count);
    }
    // Threads take small batches from a shared counter so faster cores take more work.
    let workers = thread::available_parallelism().map_or(1, |n| n.get());
    let chunk = (count / (workers * 8)).clamp(8, 64);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut done = vec![];
        loop {
            let start = next.fetch_add(chunk, std::sync::atomic::Ordering::Relaxed);
            if start >= count {
                return done;
            }
            let part = collect(start, (start + chunk).min(count));
            let failed = part.is_err();
            done.push((start, part));
            if failed {
                return done;
            }
        }
    };
    thread::scope(|scope| {
        let handles: Vec<_> = (1..workers.min(count.div_ceil(chunk)))
            .map_while(|_| thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let mut parts = work();
        for handle in handles {
            parts.extend(handle.join().expect("source worker panicked"));
        }
        parts.sort_unstable_by_key(|part| part.0);
        let mut output = Vec::with_capacity(count);
        for (_, part) in parts {
            output.extend(part?);
        }
        Ok(output)
    })
}

fn run() -> Result<ExitCode> {
    let (arguments, vm) = match arguments::read() {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    let options::Options {
        release_options,
        class_operands,
        mut processing,
        encoding_name,
        explicit_dest,
        print_source,
        mut dest,
        mut inputs,
        draw_diagnostics,
        mut lint,
        emit_parameters,
        package_info_always,
        dump_modifiers,
        verbose_resolution,
        deduplicate_lambdas,
        dump_lambda_deduplication,
        debug,
        mut module_options,
        mut paths,
        mut source_roots,
        class_path_pos,
        source_path_pos,
        emit_implicit,
        prefer_source,
        concat_mode,
        fail_complete,
        expected,
        mut versions,
        stop,
        policy,
        explicit_system,
        null_check_outer_this,
        optimize_outer_this,
        from_provider,
        platform,
        analyzers,
        module_version,
    } = match options::Options::parse(&arguments, &vm)? {
        Ok(options) => options,
        Err(code) => return Ok(code),
    };
    if let Some((range, value)) = release_options.last() {
        let name = value.split_once(':').map_or(*value, |(name, _)| name);
        if versions.set("--release", name).is_err() {
            if !processing::provider_path_available(&vm) {
                diagnosticln!("error: release version {value} not supported");
                return Ok(ExitCode::from(2));
            }
            if let Some(code) = versions.release_conflicts(explicit_system) {
                return Ok(code);
            }
            let native = arguments.iter().enumerate().filter_map(|(i, arg)| {
                (!release_options.iter().any(|(range, _)| range.contains(&i))
                    && class_operands.binary_search(&i).is_err())
                .then_some(arg)
            });
            return processing.platform(value, native, &inputs, &dest);
        }
        processing.options.extend(&arguments[range.clone()]);
    }
    if inputs.is_empty() {
        let message = match (draw_diagnostics, processing.accepts_class_names()) {
            (true, true) => "- compiler.err.no.source.files.classes",
            (true, false) => "- compiler.err.no.source.files",
            (false, true) => "error: no source files or class names",
            (false, false) => "error: no source files",
        };
        diagnosticln!("{message}");
        return Ok(ExitCode::from(2));
    }
    lint.analyzers = analyzers;
    let patches = match module_options.patch_paths() {
        Ok(patches) => patches,
        Err(error) => {
            diagnosticln!("error: {error}");
            return Ok(ExitCode::from(2));
        }
    };
    if !patches.is_empty() {
        // A patch can contain both source and class files and takes precedence over the rest.
        if let Some(roots) = &mut source_roots {
            roots.splice(0..0, patches.iter().cloned());
        }
        paths.splice(0..0, patches);
    }
    lint.expected = expected;
    let mut messages = Vec::new();
    let resolved = versions.resolve(
        explicit_system,
        from_provider,
        &module_options,
        draw_diagnostics,
        &mut lint,
        &mut messages,
    );
    if resolved.is_err() || !processing.only() || !processing.plugins.is_empty() {
        for message in messages {
            diagnosticln!("{message}");
        }
    }
    let versions = match resolved {
        Ok(v) => v,
        Err(code) => return Ok(code),
    };
    let mut invalid_roots = false;
    for root in module_options.roots.iter().flat_map(|s| s.split(',')) {
        if !matches!(root, "" | "ALL-SYSTEM" | "ALL-MODULE-PATH")
            && !syntax::valid_qualified_name(root)
        {
            if draw_diagnostics {
                diagnosticln!("- compiler.err.bad.name.for.option: --add-modules, {root}");
            } else {
                diagnosticln!("error: bad name in value for --add-modules option: '{root}'");
            }
            invalid_roots = true;
        }
    }
    if invalid_roots {
        return Ok(ExitCode::from(2));
    }
    let mut invalid = false;
    if let Some(layout) = &module_options.module_source_path {
        if let Some(name) = layout.invalid_mapping() {
            if draw_diagnostics {
                diagnosticln!(
                    "- compiler.err.illegal.argument.for.option: --module-source-path, cannot set path for module {name}"
                );
            } else {
                diagnosticln!(
                    "error: illegal argument for --module-source-path: cannot set path for module {name}"
                );
            }
            return Ok(ExitCode::from(2));
        }
        for (present, key, message) in [
            (
                source_path_pos.is_some(),
                "sourcepath.modulesourcepath.conflict",
                "cannot specify both --source-path and --module-source-path",
            ),
            (
                !explicit_dest,
                "no.output.dir",
                "no class output directory specified",
            ),
        ] {
            if present {
                if draw_diagnostics {
                    diagnosticln!("- compiler.err.{key}");
                } else {
                    diagnosticln!("error: {message}");
                }
                invalid = true;
            }
        }
    }
    if explicit_dest && dest.exists() && !dest.is_dir() {
        if draw_diagnostics {
            diagnosticln!("- compiler.err.file.not.directory: {}", dest.display());
        } else {
            diagnosticln!("error: not a directory: {}", dest.display());
        }
        invalid = true;
    }
    if processing.conflicting_paths() {
        if draw_diagnostics {
            diagnosticln!("- compiler.err.processorpath.no.processormodulepath");
        } else {
            diagnosticln!(
                "error: illegal combination of -processorpath and --processor-module-path"
            );
        }
        invalid = true;
    }
    if invalid {
        return Ok(ExitCode::from(2));
    }
    let concat_mode = match (versions.target, concat_mode) {
        (8, Some(compile::ConcatMode::Indy | compile::ConcatMode::IndyWithConstants)) => {
            diagnosticln!("error: invokedynamic string concatenation requires target 9 or later");
            return Ok(ExitCode::from(2));
        }
        (8, _) => compile::ConcatMode::Inline,
        (_, mode) => mode.unwrap_or(compile::ConcatMode::IndyWithConstants),
    };
    for path in &mut paths {
        if path.as_os_str().is_empty() {
            *path = PathBuf::from(".");
        }
    }

    let mut known_paths = KnownSources::default();
    let is_source = |path: &Path| path.as_os_str().as_encoded_bytes().ends_with(b".java");
    let mut inodes = map_source_files(inputs.len(), |i| {
        Ok(is_source(&inputs[i]).then(|| inode(&inputs[i])))
    })?
    .into_iter();
    inputs.retain(|path| {
        inodes
            .next()
            .flatten()
            .is_none_or(|inode| known_paths.insert(path, inode))
    });
    if !processing.plugins.is_empty() {
        if let Some(file) = inputs.iter().find(|path| is_source(path) && !path.exists()) {
            diagnosticln!(
                "error: file not found: {}\nUsage: javac <options> <source files>\nuse --help for a list of possible options",
                file.display()
            );
            return Ok(ExitCode::from(2));
        }
        return processing.check_plugins(&dest, draw_diagnostics, &mut lint);
    }
    let error_limit = lint.error_limit;
    let Some(encoding) = encoding::Encoding::named(encoding_name) else {
        let sources: crate::hash::HashSet<_> = inputs.iter().collect();
        for _ in 0..sources.len().min(error_limit.0) {
            if draw_diagnostics {
                diagnosticln!("- compiler.err.unsupported.encoding: {encoding_name}");
            } else {
                diagnosticln!("error: unsupported encoding: {encoding_name}");
            }
        }
        lint.expected
            .report(Some("compiler.err.unsupported.encoding"));
        lint.error_count = sources.len();
        lint.print_counts();
        return Ok(lint.expected.finish(ExitCode::FAILURE));
    };
    if from_provider && let Some(path) = &options::env().platform_deprecated {
        lint.round_deprecations.read(Path::new(&path))?;
    }
    if from_provider && let Some(path) = &options::env().platform_listener_messages {
        lint.listener_messages.read(Path::new(&path))?;
    }
    let scratch;
    if processing.enabled() {
        fs::create_dir_all(&dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        scratch = processing::Scratch::new()?;
        let status = processing.run(&inputs, &dest, &scratch)?;
        if status != ExitCode::SUCCESS || processing.only() {
            return Ok(status);
        }
        lint.round_deprecations
            .read(&scratch.0.join("deprecated"))?;
        lint.listener_messages
            .read(&scratch.0.join("listener-messages"))?;
        inputs.retain(|path| is_source(path));
        inputs.extend(
            scratch
                .sources()?
                .into_iter()
                .filter(|path| known_paths.insert(path, inode(path))),
        );
        if inputs.is_empty() {
            return Ok(ExitCode::SUCCESS);
        }
        let generated = scratch.0.join("classes");
        if generated.is_dir() {
            paths.insert(0, generated);
        }
    }
    let load = |path: &Path, bytes| -> Result<_> {
        Ok(match encoding.decode(bytes, error_limit) {
            Ok(text) => Ok(syntax::unicode::translate(text)
                .map_err(|err| format!("{}: {err}", path.display()))?),
            Err(invalid) => Err(invalid),
        })
    };
    let read_input = |path: &Path| -> Result<_> {
        let bytes = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
        load(path, bytes)
    };
    let load_module = |path: &Path| -> Result<_> {
        read_input(path)?.map_err(|_| {
            format!(
                "{}: unmappable character for encoding {encoding_name}",
                path.display()
            )
        })
    };
    let mut source_texts = crate::hash::HashMap::default();
    let multi_module_layout = module_options.module_source_path.is_some();
    let selection = if let Some(layout) = &module_options.module_source_path {
        let mut malformed = 0;
        let sources = map_source_files(inputs.len(), |i| read_input(&inputs[i]))?;
        for (path, source) in inputs.iter().zip(sources) {
            match source {
                Ok(text) => {
                    source_texts.insert(path.clone(), text);
                }
                Err(invalid) => encoding.report(path, invalid, draw_diagnostics, &mut malformed),
            }
        }
        if malformed > 0 {
            lint.expected
                .report(Some("compiler.err.illegal.char.for.encoding"));
            lint.error_count = malformed;
            lint.print_counts();
            return Ok(lint.expected.finish(ExitCode::FAILURE));
        }
        match layout.select(
            &mut inputs,
            &source_texts,
            versions.source,
            draw_diagnostics,
        )? {
            Ok(Some(selection)) => {
                dest.push(&selection.name);
                source_roots = Some(selection.roots.clone());
                Some(selection)
            }
            Ok(None) => {
                source_roots = Some(Vec::new());
                None
            }
            Err(report) => {
                let status = report.print(&mut lint);
                lint.print_counts();
                return Ok(lint.expected.finish(status));
            }
        }
    } else {
        None
    };
    let module = match module::ModuleUnit::locate(
        &mut inputs,
        source_roots.as_deref(),
        load_module,
        multi_module_layout,
        versions,
        draw_diagnostics,
    )? {
        Ok(module) => module,
        Err(error) => {
            let report = match &selection {
                Some(selection) => selection.descriptor_error(error, draw_diagnostics),
                None => module::Report::failure(error),
            };
            let status = report.print(&mut lint);
            lint.print_counts();
            return Ok(lint.expected.finish(status));
        }
    };
    if let Some(selection) = &selection {
        let report = selection.check(module.as_ref(), draw_diagnostics);
        if !report.errors.is_empty() {
            let status = report.print(&mut lint);
            lint.print_counts();
            return Ok(lint.expected.finish(status));
        }
    }
    // The kernel reads sources one at a time regardless of thread count. Start reading while
    // setting up the search path.
    let early_sources = (selection.is_none() && parallel_reads(inputs.len())).then(|| {
        let paths = inputs.clone();
        thread::spawn(move || {
            map_source_files(paths.len(), |i| {
                fs::read(&paths[i]).map_err(|err| format!("{}: {err}", paths[i].display()))
            })
        })
    });
    module_options.module = match &module {
        Some(unit) => Some(unit.dependences()),
        None if versions.source >= 9 && !multi_module_layout => {
            match classpath::compiled_module(&dest, versions.latest, draw_diagnostics) {
                Ok(module) => module,
                Err(classpath::CompiledModuleError::Read(error)) => return Err(error),
                Err(classpath::CompiledModuleError::Diagnostic(message)) => {
                    lint.expected.report(Some("compiler.err.cant.access"));
                    let status = module::Report::failure(message).print(&mut lint);
                    lint.print_counts();
                    return Ok(lint.expected.finish(status));
                }
            }
        }
        None => None,
    };
    if let Some((reader, _)) = &module_options.module {
        let reads_unnamed = module_options
            .reads
            .iter()
            .filter_map(|option| option.split_once('='))
            .any(|(module, targets)| {
                module == reader && targets.split(',').any(|t| t == "ALL-UNNAMED")
            });
        if !reads_unnamed {
            paths.clear();
        }
        if dest.is_dir() {
            paths.insert(0, dest.clone());
        }
        source_roots.get_or_insert_with(Vec::new);
    }
    let preopened = classpath::preopen(&paths, versions.target);
    let mut path_warnings = Vec::new();
    let mut check = |paths: &mut Vec<PathBuf>| {
        classpath::check_search_path(
            paths,
            !lint.quiet && lint.enabled(lint::Category::Path, false),
            draw_diagnostics,
            &lint.expected,
            &mut path_warnings,
        );
    };
    if let Some(roots) = &mut source_roots
        && source_path_pos.unwrap_or(usize::MAX) < class_path_pos.unwrap_or(usize::MAX)
    {
        check(roots);
        check(&mut paths);
    } else {
        check(&mut paths);
        if let Some(roots) = &mut source_roots {
            check(roots);
        }
    }
    check(&mut module_options.module_path);
    console::phase("args");
    let source_roots = source_roots.unwrap_or_else(|| paths.clone());
    let mut libraries = classpath::Libraries::new(
        paths,
        (platform.as_deref(), versions),
        module_options,
        &source_roots,
        prefer_source,
        draw_diagnostics,
        (emit_parameters, debug, concat_mode),
    )?;
    console::phase("libraries");
    libraries.lint_restricted =
        versions.latest >= 22 && lint.enabled(lint::Category::Restricted, false);
    if libraries.lint_restricted && versions.source >= 9 {
        libraries.system_modules()?;
    }
    libraries.lint_classfile = lint.enabled(lint::Category::Classfile, false);
    libraries.stop = stop;
    libraries.set_fail_complete(fail_complete);
    libraries.null_check_outer_this =
        versions.latest >= 25 && null_check_outer_this.unwrap_or(versions.target >= 25);
    libraries.optimize_outer_this = optimize_outer_this || versions.target >= 18;
    libraries.policy = policy.or_else(|| stop.stops_at_warn().then(Default::default));
    libraries.package_info_always = package_info_always;
    libraries.dump_modifiers = dump_modifiers;
    libraries.verbose_resolution = verbose_resolution;
    libraries.deduplicate_lambdas = deduplicate_lambdas && !debug.lines && !debug.vars;
    libraries.dump_lambda_deduplication = dump_lambda_deduplication;
    let mut graph = module::Report::default();
    if let Some(unit) = &module {
        let report = unit.check_graph(libraries.system_modules()?, &lint, draw_diagnostics);
        if !report.errors.is_empty() {
            let status = report.print(&mut lint);
            lint.print_counts();
            return Ok(lint.expected.finish(status));
        }
        graph = report;
    }
    let module = module.as_ref().map(|unit| module::Compilation {
        unit,
        emit_descriptor: emit_implicit || selection.as_ref().is_none_or(|s| s.explicit),
        version: module_version.as_deref(),
        source_roots: &source_roots,
        graph: &graph,
    });
    let mut option_warnings = lint.warning_count;
    if !lint.quiet {
        for message in path_warnings.iter().chain(libraries.module_warnings()) {
            if option_warnings < lint.warning_limit.0 {
                diagnosticln!("{}", lint.unpositioned(message, draw_diagnostics));
            }
            option_warnings += 1;
        }
    }
    if option_warnings != 0 && lint.werror {
        diagnosticln!(
            "{}",
            lint.unpositioned(lint::warnings_error(draw_diagnostics), draw_diagnostics)
        );
        lint.error_count = 1;
        lint.warning_count = option_warnings;
        lint.print_counts();
        lint.expected
            .report(Some("compiler.err.warnings.and.werror"));
        return Ok(lint.expected.finish(ExitCode::FAILURE));
    }
    // Finish checking the module declaration before its warnings can stop compilation.
    if module
        .as_ref()
        .is_some_and(|m| !m.unit.declaration.annotated)
    {
        graph.report_keys(&lint.expected);
        for message in &graph.warnings {
            if option_warnings < lint.warning_limit.0 {
                diagnosticln!("{message}");
            }
            option_warnings += 1;
        }
    }
    let sources = if selection.is_some() {
        inputs
            .iter()
            .map(|p| Ok(source_texts.remove(p).expect("explicit module source")))
            .collect()
    } else if let Some(reader) = early_sources {
        libraries.adopt(preopened);
        let bytes: Vec<_> = reader
            .join()
            .expect("source reader panicked")?
            .into_iter()
            .map(|bytes| std::sync::Mutex::new(Some(bytes)))
            .collect();
        map_source_files(inputs.len(), |i| {
            load(&inputs[i], bytes[i].lock().unwrap().take().unwrap())
        })?
    } else {
        libraries.adopt(preopened);
        map_source_files(inputs.len(), |i| read_input(&inputs[i]))?
    };
    console::phase("read");
    let mut texts = Vec::with_capacity(inputs.len());
    let expected = lint.expected.fresh();
    let mut malformed = 0;
    let append = |path: &Path, source, malformed: &mut usize| match source {
        Ok(text) => Some(text),
        Err(invalid) => {
            encoding.report(path, invalid, draw_diagnostics, malformed);
            None
        }
    };
    for (path, source) in inputs.iter().zip(sources) {
        texts.extend(append(path, source, &mut malformed));
    }
    libraries.source_output = print_source.then(|| output::source::Options {
        directory: explicit_dest.then(|| dest.clone()),
        encoding: encoding_name.to_owned(),
        roots: inputs.len(),
        bridge_owners: Default::default(),
        lambdas: Default::default(),
        calls: Default::default(),
    });
    let emit_count = if emit_implicit {
        usize::MAX
    } else {
        inputs.len()
    };
    let mut qualified_parents = crate::hash::HashMap::default();
    let mut defer_allowed = true;
    loop {
        lint.preview = Default::default();
        lint.preview.version = versions.latest;
        lint.error_count = 0;
        lint.warning_count = option_warnings;
        if malformed > 0 {
            lint.error_count = malformed;
            lint.expected
                .report(Some("compiler.err.illegal.char.for.encoding"));
            lint.print_counts();
            return Ok(lint.expected.finish(ExitCode::FAILURE));
        }
        lint.expected = expected.fresh();
        let resolved = qualified_parents.len();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let session = session::Session {
                inputs: &inputs,
                texts: &texts,
                binary: &libraries,
                dest: &dest,
                emit_count,
                draw_diagnostics,
                duplicates: &[],
                module: module.as_ref(),
                defer_allowed,
            };
            compile_sources(&session, &mut lint, &mut qualified_parents)
        }))
        .unwrap_or_else(|payload| {
            if !payload.is::<syntax::UnfilledBody>() || !restart::deferring() {
                std::panic::resume_unwind(payload);
            }
            Ok(Outcome::Restart(Reason::Deferred))
        });
        console::phase("returned");
        let result = restart::finish(result);
        match result {
            Ok(Outcome::Restart(Reason::Deferred)) => {
                defer_allowed = false;
                if options::env().jobs_stats {
                    eprintln!("ravac-jobs: restarted without deferred bodies");
                }
                continue;
            }
            Ok(Outcome::Restart(Reason::QualifiedParents)) => {
                debug_assert_ne!(qualified_parents.len(), resolved);
                continue;
            }
            _ => debug_assert_eq!(qualified_parents.len(), resolved),
        }
        // Any round that found sources restarts with them, whatever it returned.
        let pending = libraries.take_sources();
        if pending.is_empty() {
            lint.preview.flush_warnings();
            lint.preview.print_notes(draw_diagnostics, &lint.expected);
            lint.print_counts();
            // The process exits shortly. Releasing the class table and source text takes measurable
            // time.
            std::mem::forget(libraries);
            std::mem::forget(texts);
            return match result? {
                Outcome::Done(code) => Ok(lint.expected.finish(code)),
                Outcome::Restart(reason) => unreachable!("{reason:?} restart without sources"),
            };
        }
        qualified_parents.retain(|_, parent| parent.is_some());
        for (path, bytes) in pending {
            if known_paths.insert(&path, inode(&path)) {
                texts.extend(append(&path, load(&path, bytes)?, &mut malformed));
                inputs.push(path);
            }
        }
    }
}

fn print_diagnostics(
    diagnostics: &[lint::Located],
    errors: &[String],
    warnings: &[lint::Located],
    lint: &mut lint::Lint,
) -> ExitCode {
    for (_, _, msg) in diagnostics.iter().chain(warnings) {
        lint.expected.report(msg.key.as_deref());
    }
    let leading = lint.preview.leading_errors;
    for (index, message) in diagnostics
        .iter()
        .map(|(_, _, msg)| &msg.text)
        .take(lint.error_limit.0)
        .enumerate()
    {
        if index == leading {
            lint.preview.flush_warnings();
        }
        diagnosticln!("{message}");
    }
    lint.preview.flush_warnings();
    let shown = diagnostics.len().min(lint.error_limit.0);
    for message in errors.iter().take(lint.error_limit.0 - shown) {
        if console::raw() {
            diagnosticln!("{message}");
        } else {
            diagnosticln!("{}", console::ravac_error(message));
        }
    }
    for (_, _, message) in warnings {
        diagnosticln!("{message}");
    }
    lint.error_count = diagnostics.len() + errors.len();
    ExitCode::FAILURE
}

fn compile_sources(
    session: &session::Session,
    lint: &mut lint::Lint,
    qualified_parents: &mut crate::hash::HashMap<String, Option<syntax::Type>>,
) -> Result<Outcome> {
    let session::Session {
        inputs,
        texts,
        binary,
        dest,
        emit_count,
        draw_diagnostics,
        duplicates,
        ..
    } = *session;
    let mut libraries = session.classes(lint);
    let release = binary.source_level;
    let compiler_release = binary.compiler_level;
    let names = elsa::sync::FrozenVec::new();
    let mut headers = session::headers::Headers::read(session, &names, &mut libraries, lint)?;
    let defer = headers.defer;
    let locate = session::Locate::new(session, lint);
    let located = |file: usize, offset: usize, msg: String| locate.at(file, offset, msg);
    let declared = session::Declared::new(&headers.declarations);
    libraries.check_requested_sources(|name| {
        headers.hidden.contains(name)
            || declared
                .flags
                .get(name)
                .is_some_and(|d| d.owner.is_none() && d.flags & syntax::SYNTHETIC == 0)
    });
    let duplicate_names =
        declared.flags.len() != headers.declarations.iter().map(Vec::len).sum::<usize>();
    let initial_lint = (lint.preview.clone(), lint.warning_count);
    // Lives until `bind`. The process exits shortly afterward, and releasing it takes measurable
    // time.
    let import_roots = std::mem::ManuallyDrop::new(syntax::ImportRoots::default());
    let class_count = headers.declarations.iter().map(Vec::len).sum();
    let preludes = headers.resolve(
        &mut libraries,
        binary,
        &declared,
        &import_roots,
        duplicate_names,
    );
    let lookup = syntax::Lookup {
        import_roots: &import_roots,
        historical_signatures: libraries.historical_signatures(),
        verify_builtins: binary.fail_complete.is_some(),
        bad_class: &|n| libraries.is_bad_class(n),
        bad_sources: &libraries.bad_sources,
        print_type: &|t| diagnostics::TypePrinter::new(&libraries).print(t),
        arity: &|n| libraries.class_arity(n),
        parameters: &|n| libraries.class_parameters(n),
        has_package: &|p| libraries.has_package(p, true),
        check_package: &|p| libraries.check_package(p),
        package_type: &|n, mode| declared.package_type(&libraries, n, mode),
        project: &|ty, owner, entering| types::as_super_in_header(&libraries, ty, owner, entering),
        flags: &|name| declared.type_flags(&libraries, name),
        superclass: &|n| Ok(libraries.find(n)?.and_then(|c| c.parent.clone())),
        inner_depth: &|name| declared.inner_depth(&libraries, name),
        member: &|o, n| libraries.member_type(o, n),
        import_member: Some(&|o, n| {
            Ok(declared.import_visible(o, n, libraries.member_type(o, n)?))
        }),
        static_import_types: &|o, n, package| libraries.static_import_types(o, n, package),
    };
    let parsed = session::parse::Parsed::parse(
        session,
        headers.sources,
        &mut headers.line_starts,
        preludes,
        &lookup,
        &libraries,
        &declared,
        qualified_parents,
        &locate,
        lint,
        class_count,
        duplicate_names,
        defer,
    )?;
    let session::parse::Parsed {
        units,
        origins,
        printable,
        mut state,
    } = parsed;
    let rejected = if duplicates.is_empty() && state.duplicate_names {
        class_names::duplicates(&units, &origins, inputs, draw_diagnostics)
    } else {
        Vec::new()
    };
    // The qualifier q determines the member type in q.new I() {}. Resolve it before binding names
    // in the class body.
    let unresolved: Vec<_> = units
        .iter()
        .filter(|c| {
            c.anonymous.as_ref().is_some_and(|a| a.qualified)
                && !qualified_parents.contains_key(&c.name)
        })
        .collect();
    if defer && (!rejected.is_empty() || !unresolved.is_empty()) {
        return Ok(Outcome::Restart(Reason::Deferred));
    }
    if rejected.is_empty() && !unresolved.is_empty() {
        let mut probe = libraries.bind(&units)?;
        probe.qualified_parents = Some(Default::default());
        let mut hosts = crate::hash::HashSet::default();
        for class in &unresolved {
            let mut host = *class;
            while host.local.is_some() || host.anonymous.is_some() {
                host = probe.get(host.enclosing.as_deref().ok_or("missing enclosing class")?)?;
            }
            if hosts.insert(&host.name) {
                let _ = compile::compile(host, &probe, Some(&mut vec![]));
            }
        }
        let mut found = probe.qualified_parents.take().unwrap().into_inner();
        let prior = qualified_parents.len();
        for class in &unresolved {
            if let Some(ty) = found.remove(&class.name) {
                qualified_parents.insert(class.name.clone(), Some(ty));
            }
        }
        if prior == qualified_parents.len() {
            qualified_parents.extend(unresolved.iter().map(|class| (class.name.clone(), None)));
        }
        return Ok(Outcome::Restart(Reason::QualifiedParents));
    }
    let checks = match state.before_enter(session, lint, &locate, &lookup, &names)? {
        ControlFlow::Continue(checks) => checks,
        ControlFlow::Break(outcome) => return Ok(outcome),
    };
    if !rejected.is_empty() {
        // Parsing errors have already been reported. Enter sees only the first declaration of each
        // name.
        (lint.preview, lint.warning_count) = initial_lint;
        let session = session::Session {
            duplicates: &rejected,
            ..*session
        };
        return compile_sources(&session, lint, qualified_parents);
    }
    let entered = match session::enter::Entered::enter(
        session, &units, &origins, libraries, state, checks, &locate, lint, defer,
    )? {
        ControlFlow::Continue(entered) => entered,
        ControlFlow::Break(outcome) => return Ok(outcome),
    };
    let session::enter::Entered {
        classes,
        module,
        emit_descriptor,
        state,
    } = entered;
    let module_report = module.as_ref().map(|m| &m.report);
    let exports = session
        .module
        .map(|m| m.unit.declaration.exports.as_slice());
    let reparse = session::bodies::Reparse {
        texts,
        names: &names,
        declared: &declared,
        import_roots: &import_roots,
        qualified_parents,
        release,
        compiler_release,
        rawtypes: lint.enabled(lint::Category::Rawtypes, false),
        serial: lint.enabled(lint::Category::Serial, false),
        draw_diagnostics,
        warn_internal: !lint.ignore_symbol_file,
    };
    let bodies = match session::bodies::Bodies::compile(
        session, &units, &origins, &classes, state, &reparse, &locate, lint, defer,
    )? {
        ControlFlow::Continue(bodies) => bodies,
        ControlFlow::Break(outcome) => return Ok(outcome),
    };
    let session::bodies::Bodies {
        mut warnings,
        source_checks,
        mut errors,
        mut diagnostics,
        attr_checks,
        mut header_errors,
        checked_targets,
        target_warnings,
        entered_issues,
        plain_types,
        before_attr,
        has_bound_errors,
        body_start,
        grouped_names,
        deferred_bodies,
        after_parse_werror,
        schedule,
        scheduled_flow,
        resolution_notes,
        flow_ends,
        escape_hosts,
        mut erasure_errors,
        lower_errors,
        outputs,
    } = bodies;
    let session::write::Outputs {
        mut compiled,
        stream,
        prepared,
        split,
    } = outputs;
    lint::retain_first_source_features(&mut diagnostics, &warnings, &classes);
    if binary.discovering() {
        return Ok(Outcome::Restart(Reason::Sources));
    }
    // javac detects synthetic field conflicts in Lower, which runs only without earlier errors.
    if schedule.is_none()
        && binary.stop.allows(Phase::Lower, false)
        && diagnostics.is_empty()
        && errors.is_empty()
        && header_errors.is_empty()
    {
        for (class, &file) in units.iter().zip(&origins) {
            if file < emit_count
                && let Some((offset, message)) =
                    compile::synthetic_conflict(class, &classes, draw_diagnostics)?
            {
                diagnostics.push(located(file, offset, message));
            }
        }
    }
    if !header_errors.is_empty() {
        // javac validates a header type's arguments before its qualifier.
        header_errors.sort_by_key(|(group, h)| (h.0, *group));
        let mut headers = header_errors.into_iter().peekable();
        for body in diagnostics.split_off(body_start) {
            while let Some((_, header)) =
                headers.next_if(|(group, h)| (h.0, *group) <= (body.0, body.1))
            {
                diagnostics.push(header);
            }
            diagnostics.push(body);
        }
        diagnostics.extend(headers.map(|(_, h)| h));
    }
    let attribution = (diagnostics.len() > body_start).then(|| {
        let order = lint::AttributionOrder::new(&warnings, &classes);
        order.order_body_errors(&mut diagnostics, body_start, &flow_ends, binary.stop);
        order
    });
    if let Some(calls) = &classes.this_escape {
        let count = emit_count.min(warnings.len());
        lint::this_escape::check(
            &units,
            &origins,
            &classes,
            &calls.borrow(),
            &mut warnings[..count],
            &escape_hosts,
            |file, class| {
                let package = class.name.rsplit_once('/').map_or("", |(p, _)| p);
                if let Some(exports) = exports {
                    let dotted = package.replace('/', ".");
                    exports.iter().any(|e| e.package.name == dotted)
                } else {
                    binary
                        .patch_exports(&inputs[file])
                        .is_none_or(|p| p.contains(package))
                }
            },
        );
    }
    if !classes.primitive_pattern_classes.borrow().is_empty() {
        if let Some(schedule) = &schedule {
            schedule.mark_preview_classes(&classes);
        } else {
            phases::Schedule::new(
                Default::default(),
                binary.stop,
                &units,
                &origins,
                emit_count,
                lint,
                draw_diagnostics,
            )
            .mark_preview_classes(&classes);
        }
    }
    let before_parens = diagnostics.len();
    for (file, source) in grouped_names {
        if file >= emit_count {
            continue;
        }
        for (&name, group) in &source.name_parens {
            if group.used_as_type.get() {
                for &offset in &group.openings {
                    let (_, _, message) = located(
                        file,
                        offset,
                        crate::diagnostics::DeclarationError::ParenthesizedQualifier
                            .message(draw_diagnostics),
                    );
                    diagnostics.push((file, name, message));
                }
            }
        }
    }
    let has_paren_errors = diagnostics.len() != before_parens;
    let module_errors = module_report.map_or(0, module::Report::error_count);
    let before = lint.warning_count;
    classes.report_annotation_members(draw_diagnostics, lint);
    classes.report_unknown_targets(
        checked_targets,
        &[],
        &units,
        &origins,
        draw_diagnostics,
        lint,
    )?;
    binary.report_preview_classes(draw_diagnostics, lint, |message| {
        diagnostics.push((0, 0, message.into()))
    });
    if lint.werror
        && module_errors == 0
        && (target_warnings || lint.warning_count > before)
        && diagnostics.is_empty()
        && errors.is_empty()
    {
        diagnostics.push((
            0,
            0,
            diagnostics::keys::Message::from(
                lint.unpositioned(lint::warnings_error(draw_diagnostics), draw_diagnostics),
            )
            .with_raw(lint::warnings_error(true)),
        ));
    }
    let mut report = lint.report(
        &mut warnings,
        inputs,
        texts,
        &classes,
        draw_diagnostics,
        schedule.is_some(),
        attribution,
    );
    // When attribution continues after -Werror, Enter warnings precede positioned body warnings.
    report.warnings.splice(
        ..0,
        after_parse_werror
            .into_iter()
            .map(|message| (0, 0, message.into())),
    );
    if schedule.is_none()
        && lint.werror
        && module_errors == 0
        && errors.is_empty()
        && let Some((file, pos, _)) = report.warnings.iter().find(|(_, _, msg)| !msg.is_note())
    {
        let end = warnings[*file]
            .top_levels
            .iter()
            .find(|(_, span)| span.contains(pos))
            .and_then(|(name, _)| classes.find(name).ok().flatten())
            .and_then(|c| c.hierarchy_sites.as_ref())
            .map_or(*pos, |s| s.end);
        if !diagnostics.iter().any(|(f, p, _)| (*f, *p) <= (*file, end)) {
            diagnostics.push((
                *file,
                end.saturating_add(1),
                diagnostics::keys::Message::from(
                    lint.unpositioned(lint::warnings_error(draw_diagnostics), draw_diagnostics),
                )
                .with_raw(lint::warnings_error(true)),
            ));
        }
    }
    let count = report.warnings.len();
    for (name, output) in classes.local_outputs.take() {
        compiled.push((classes.get(&name)?, output));
    }
    if schedule.is_none()
        && binary.stop.allows(
            Phase::TransTypes,
            module_errors != 0 || !diagnostics.is_empty() || !errors.is_empty(),
        )
    {
        let first_host = erasure_errors.first().map(|&(host, _)| host);
        diagnostics.extend(
            erasure_errors
                .drain(..)
                .filter(|&(host, _)| {
                    Some(host) == first_host || binary.stop.allows(Phase::TransTypes, true)
                })
                .map(|(_, error)| error),
        );
    }
    let leading_warnings = if report.before_errors.is_empty() || diagnostics.is_empty() {
        Vec::new()
    } else {
        report
            .warnings
            .extract_if(.., |(file, pos, _)| {
                report.before_errors.contains(&(*file, *pos))
            })
            .collect()
    };
    let source_output = binary.source_output.as_ref().map(|options| {
        output::source::Output::new(options, inputs, texts, &printable, draw_diagnostics)
    });
    if let Some(mut schedule) = schedule {
        let entered = before_attr.min(diagnostics.len());
        let leading = lint.preview.leading_errors.min(entered);
        schedule.entered(diagnostics.drain(..leading).collect());
        lint.preview.flush_warnings();
        schedule.entered(diagnostics.drain(..entered - leading).collect());
        schedule.messages(
            erasure_errors.into_iter().map(|(_, error)| error).collect(),
            &warnings,
            Phase::TransTypes,
            true,
        );
        schedule.messages(lower_errors, &warnings, Phase::Lower, true);
        schedule.messages(leading_warnings, &warnings, Phase::Attr, false);
        compile::resolution::merge_notes(&mut diagnostics, resolution_notes);
        schedule.messages(diagnostics, &warnings, Phase::Attr, true);
        schedule.messages(scheduled_flow, &warnings, Phase::Flow, true);
        let listener_warnings = report
            .listeners
            .iter()
            .filter(|((_, _, m), _)| !m.is_error() && !m.is_note())
            .count();
        lint.warning_count -=
            count + report.flow_warnings.len() + report.warn_warnings.len() + listener_warnings;
        schedule.listeners(report.listeners, &warnings);
        schedule.messages(report.warnings, &warnings, Phase::Attr, false);
        schedule.messages(report.flow_warnings, &warnings, Phase::Flow, false);
        schedule.messages(report.warn_warnings, &warnings, Phase::Warn, false);
        if let Some(report) = module_report {
            report.print(lint);
        }
        let (errors_seen, warnings_seen) = schedule.publish(
            compiled,
            &classes,
            dest,
            module_errors,
            source_output.as_ref(),
        )?;
        lint.error_count = errors_seen;
        lint.warning_count += warnings_seen;
        for message in errors {
            if lint.error_count < lint.error_limit.0 {
                diagnosticln!("{}", console::ravac_error(&message));
            }
            lint.error_count += 1;
        }
        for note in report.notes {
            diagnosticln!("{}", lint.unpositioned(&note, draw_diagnostics));
        }
        if lint.error_count != 0 {
            return Ok(Outcome::Done(ExitCode::FAILURE));
        }
        if let Some(module) = module.filter(|_| emit_descriptor) {
            output::write_files(&[module.class_file(binary, &classes, dest)?])?;
        }
        return Ok(Outcome::Done(ExitCode::SUCCESS));
    }
    let attr_start = if (count > 0 || has_bound_errors) && before_attr > 0 {
        let early = &mut diagnostics[..before_attr];
        early.sort_by_key(|(file, pos, _)| (attr_checks.contains(&(*file, *pos)), *file, *pos));
        early.partition_point(|(file, pos, _)| !attr_checks.contains(&(*file, *pos)))
    } else {
        0
    };
    let error_count = diagnostics.len() + errors.len() + module_errors;
    let has_located_errors = !diagnostics.is_empty() || module_errors != 0;
    for (_, _, msg) in &diagnostics {
        lint.expected.report(msg.key.as_deref());
    }
    if error_count > lint.error_limit.0 {
        if count > 0 || has_bound_errors || has_paren_errors {
            diagnostics[attr_start..]
                .sort_by_key(|(file, offset, msg)| (*file, *offset, msg.attribution_key()));
        }
        diagnostics.truncate(lint.error_limit.0);
        errors.truncate(lint.error_limit.0 - diagnostics.len());
    }
    let attr_start = attr_start.min(diagnostics.len());
    if count > 0 {
        diagnostics.splice(attr_start..attr_start, leading_warnings);
        diagnostics.extend(report.warnings);
    }
    if count > 0 || has_bound_errors || has_paren_errors {
        diagnostics[attr_start..]
            .sort_by_key(|(file, offset, msg)| (*file, *offset, msg.attribution_key()));
    }
    // javac checks the module declaration after class headers and before bodies.
    let module_position = entered_issues.min(diagnostics.len());
    if !resolution_notes.is_empty() {
        lint.expected.report(Some(compile::resolution::KEY));
    }
    compile::resolution::merge_notes(&mut diagnostics, resolution_notes);
    let leading = lint.preview.leading_errors.min(entered_issues);
    for (i, (_, _, message)) in diagnostics.iter().enumerate() {
        if i == leading {
            lint.preview.flush_warnings();
        }
        if let Some(report) = module_report.filter(|_| i == module_position) {
            report.print(lint);
        }
        diagnosticln!("{message}");
    }
    lint.preview.flush_warnings();
    if let Some(report) = module_report.filter(|_| module_position == diagnostics.len()) {
        report.print(lint);
    }
    if draw_diagnostics && has_located_errors {
        for message in &errors {
            diagnosticln!("{message}");
        }
    } else if draw_diagnostics && !errors.is_empty() {
        diagnosticln!("ravac: {}", errors.join("\n"));
    } else {
        for message in &errors {
            diagnosticln!("{}", console::ravac_error(message));
        }
    }
    for note in report.notes {
        diagnosticln!("{}", lint.unpositioned(&note, draw_diagnostics));
    }
    if classes.compressed_diagnostics.get() {
        lint.expected.report(Some("compiler.note.compressed.diags"));
        diagnosticln!(
            "{}",
            if draw_diagnostics {
                "- compiler.note.compressed.diags"
            } else {
                "Note: Some messages have been simplified; recompile with -Xdiags:verbose to get full output"
            }
        );
    }
    if error_count > 0 {
        if has_located_errors || error_count > lint.error_limit.0 {
            lint.error_count = error_count;
        }
        return Ok(Outcome::Done(ExitCode::FAILURE));
    }
    if !binary.stop.allows(Phase::Generate, false) {
        return Ok(Outcome::Done(ExitCode::SUCCESS));
    }
    let descriptor = module.as_ref().filter(|_| emit_descriptor);
    session::write::Outputs {
        compiled,
        stream,
        prepared,
        split,
    }
    .write(
        &units,
        &origins,
        emit_count,
        &classes,
        descriptor,
        binary,
        dest,
    )?;
    // The process exits shortly. Releasing syntax trees and the class table takes measurable time.
    std::mem::forget(deferred_bodies);
    std::mem::forget(source_checks);
    std::mem::forget(classes);
    std::mem::forget(units);
    std::mem::forget(warnings);
    std::mem::forget(plain_types);
    std::mem::forget(declared);
    std::mem::forget(headers.declarations);
    Ok(Outcome::Done(ExitCode::SUCCESS))
}




#[global_allocator]
static GLOBAL: alloc::Allocator = alloc::Allocator;

fn main() -> ExitCode {
    console::phase("start");
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !info.payload().is::<syntax::UnfilledBody>() || !restart::deferring() {
            report(info);
        }
    }));
    let code = match run() {
        Ok(code) => code,
        Err(error) => {
            diagnosticln!("{}", console::ravac_error(&error));
            ExitCode::FAILURE
        }
    };
    console::phase("end");
    // Allocator cleanup on normal exit takes measurable time for large builds.
    #[cfg(unix)]
    if let Some(status) = [ExitCode::SUCCESS, ExitCode::FAILURE]
        .iter()
        .position(|known| *known == code)
    {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        #[cfg(ravac_pgo)]
        unsafe {
            unsafe extern "C" {
                fn __llvm_profile_write_file() -> i32;
            }
            __llvm_profile_write_file();
        }
        unsafe { libc::_exit(status as i32) }
    }
    code
}
