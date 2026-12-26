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
mod messages;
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

use messages::msg;
use restart::{Outcome, Reason};
use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
};
use syntax::Result;

/// Moves body annotation errors of locals to the position javac attributes them at.

/// Returns `None` on non-Unix platforms.
fn inode_of(metadata: &fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// Returns `None` for missing files and on non-Unix platforms.
fn inode(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path).ok().as_ref().and_then(inode_of)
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
    count >= 64 && parallel::available() > 1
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
    let workers = parallel::available();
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

fn is_error(line: &str) -> bool {
    line.starts_with("error:") || line.starts_with("- compiler.err.")
}

/// Prints warnings and errors of search paths, each kind up to its limit. Returns how many errors
/// there are, and warnings with the `warnings` before them.
fn print_path_lines(
    lines: &[String],
    mut warnings: usize,
    lint: &lint::Lint,
    raw: bool,
) -> (usize, usize) {
    let mut errors = 0;
    for line in lines {
        let (count, limit) = match is_error(line) {
            true => (&mut errors, lint.error_limit.0),
            false => (&mut warnings, lint.warning_limit.0),
        };
        if *count < limit {
            diagnosticln!("{}", lint.unpositioned(line, raw));
        }
        *count += 1;
    }
    (errors, warnings)
}

fn run() -> Result<ExitCode> {
    let (arguments, vm) = match arguments::read() {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    compile_inputs(&arguments, &vm, None, None)
}

/// An implicit source belonging to another module is checked with that
/// module's reads, even with -implicit:none. Its binaries stay private
/// to this compilation. Use the original path for diagnostics in JARs.
struct PatchJob<'a> {
    root: &'a Path,
    file: &'a Path,
    output: &'a Path,
    bytes: Vec<u8>,
}

fn compile_inputs(
    arguments: &[std::ffi::OsString],
    vm: &[std::ffi::OsString],
    batch: Option<module::batch::Job<'_>>,
    patch_job: Option<PatchJob<'_>>,
) -> Result<ExitCode> {
    let options::Options {
        release_options,
        class_operands,
        mut processing,
        encoding_name,
        explicit_dest,
        print_source,
        mut dest,
        mut header_dir,
        full_headers,
        mut inputs,
        files,
        fault,
        informed,
        mut draw_diagnostics,
        mut lint,
        emit_parameters,
        package_info_always,
        dump_modifiers,
        verbose_resolution,
        deduplicate_lambdas,
        dump_lambda_deduplication,
        debug,
        module_names,
        mut module_options,
        mut paths,
        mut source_roots,
        class_path_pos,
        module_path_pos,
        source_path_pos,
        emit_implicit,
        prefer_source,
        concat_mode,
        fail_complete,
        expected,
        mut versions,
        mut stop,
        policy,
        explicit_system,
        null_check_outer_this,
        optimize_outer_this,
        from_provider,
        platform,
        analyzers,
        module_version,
    } = match options::Options::parse(arguments, vm, batch.is_some() || patch_job.is_some())? {
        Ok(options) => options,
        Err(code) => return Ok(code),
    };
    let single_module = batch.is_some();
    let mut jobs = &[][..];
    let mut signatures_only = false;
    let mut parse_only = false;
    let mut ordered_messages = false;
    let mut requested = None;
    let mut staged = None;
    let mut header_names = None;
    let mut recorded = None;
    let explicit_dest = explicit_dest || patch_job.is_some();
    let print_source = print_source && patch_job.is_none();
    let mut files = if let Some(job) = &patch_job {
        inputs = vec![job.file.to_owned()];
        dest = job.output.to_owned();
        header_dir = None;
        source_roots = Some(Vec::new());
        processing = Default::default();
        vec![job.file.metadata().ok()]
    } else if let Some(batch) = batch {
        inputs = batch.inputs;
        jobs = batch.jobs;
        signatures_only = batch.signatures_only;
        parse_only = batch.parse_only;
        if signatures_only {
            lint.werror = false;
        }
        requested = Some(batch.requested);
        staged = Some(batch.output);
        recorded = Some(batch.recorded);
        lint.batch_counts = Some(batch.counts.clone());
        lint.error_limit.0 = lint.error_limit.0.saturating_sub(batch.errors);
        // A later module may request another type from a module whose
        // explicit classes are ready. Keep signature-only files out of
        // the directories used for publishing, even under -implicit:none.
        module_options.staged = batch.staged.clone();
        if header_dir.is_some() {
            header_dir = Some(batch.output.join("headers"));
        }
        if header_dir.is_some() || emit_implicit && jobs.iter().any(|job| job.implicit) {
            header_names = Some(batch.headers);
        }
        if let Some(generated) = batch.generated {
            paths.insert(0, generated.to_owned());
        }
        inputs.iter().map(|p| p.metadata().ok()).collect()
    } else {
        files
    };
    let is_source = |path: &Path| path.as_os_str().as_encoded_bytes().ends_with(b".java");
    // javac applies `--release` only after it has read every argument.
    versions.unapplied_release = fault && !release_options.is_empty();
    if let Some((range, value)) = release_options.last().filter(|_| !fault) {
        let name = value.split_once(':').map_or(*value, |(name, _)| name);
        let mut invalid = versions.release_conflicts(explicit_system, &module_options);
        let supported = versions.set("--release", name).is_ok();
        if !supported && !processing::provider_path_available(vm) {
            let key = "compiler.err.unsupported.release.version";
            diagnosticln!("{}", messages::error_line(false, key, &[&value]));
            invalid = true;
        }
        if invalid {
            diagnosticln!("{}", messages::usage());
            return Ok(ExitCode::from(2));
        }
        if !supported {
            let native = arguments.iter().enumerate().filter_map(|(i, arg)| {
                (!release_options.iter().any(|(range, _)| range.contains(&i))
                    && class_operands.binary_search(&i).is_err())
                .then_some(arg)
            });
            return processing.platform(value, native, &inputs, &dest);
        }
        processing.options.extend(&arguments[range.clone()]);
    }
    if fault {
        // javac has not configured its log yet.
        draw_diagnostics = false;
        lint.quiet = false;
        lint.error_limit = Default::default();
        lint.warning_limit = Default::default();
    }
    lint.expected = expected;
    // javac accepts directories, JARs and JMOD files on the module path.
    let misplaced = [
        ("--module-path", &module_options.module_path),
        ("--upgrade-module-path", &module_options.upgrade_path),
    ]
    .into_iter()
    .flat_map(|(option, paths)| paths.iter().map(move |p| (option, p)))
    .find(|(_, path)| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let archive = name
            .rfind('.')
            .is_some_and(|dot| dot > 0 && matches!(&name[dot..], ".jar" | ".jmod"));
        !archive && path.metadata().is_ok_and(|found| !found.is_dir())
    });
    let misplaced = misplaced.map(|(option, path)| {
        let key = "compiler.err.illegal.argument.for.option";
        let arguments: [&dyn std::fmt::Display; 2] = [&option, &path.display()];
        messages::error_line(draw_diagnostics, key, &arguments)
    });
    let latest = versions.latest;
    let warn = !lint.quiet && lint.enabled(lint::Category::Path, false);
    // javac passes the search paths to its file manager in option order before it validates the
    // options, also after a bad value. Prints what that reports, the warnings only here. Returns
    // the numbers of errors and warnings and the class path.
    let read_paths = |paths: &[PathBuf],
                      source_roots: Option<&[PathBuf]>,
                      module_path: &[PathBuf],
                      target: u8,
                      lint: &lint::Lint| {
        let mut found: [(Option<usize>, Vec<String>); 4] = Default::default();
        // The paths are checked again where they are used.
        let check = |paths: &[PathBuf], probe: &dyn classpath::PathProbe, lines: &mut _| {
            let (mut paths, raw, expected) = (paths.to_vec(), draw_diagnostics, &lint.expected);
            classpath::check_search_path(&mut paths, warn, raw, expected, lines, probe)
        };
        let mut opened = None;
        if class_path_pos.is_some() {
            classpath::mimic_jdk(latest);
            let mut class_path = classpath::ClassPath::spawn(paths.to_vec(), target).join();
            class_path.check(&mut |paths, probe| {
                check(paths, probe, &mut found[0].1);
            });
            found[0].0 = class_path_pos;
            opened = Some((paths.to_vec(), class_path));
        }
        if let Some(roots) = source_roots.filter(|_| warn && source_path_pos.is_some()) {
            check(roots, &classpath::Disk, &mut found[1].1);
            found[1].0 = source_path_pos;
        }
        if misplaced.is_some() || warn {
            match &misplaced {
                Some(line) => found[2].1.push(line.clone()),
                None => {
                    check(module_path, &classpath::Disk, &mut found[2].1);
                    check(&module_options.upgrade_path, &classpath::Disk, &mut found[2].1);
                }
            }
            found[2].0 = module_path_pos;
        }
        if warn && module_options.explicit_boot_path() {
            check(&module_options.boot_path, &classpath::Disk, &mut found[3].1);
            found[3].0 = module_options.boot_path_pos.or(module_options.xboot_path_pos);
        }
        found.sort_by_key(|(position, _)| *position);
        let lines: Vec<_> = found.into_iter().flat_map(|(_, lines)| lines).collect();
        (print_path_lines(&lines, 0, lint, draw_diagnostics), opened)
    };
    if !single_module && !fault && let Some(names) = module_names {
        let layout = module_options.module_source_path.as_ref();
        let issue = if !explicit_dest {
            Some("compiler.err.output.dir.must.be.specified.with.dash.m.option")
        } else if layout.is_none() {
            Some("compiler.err.modulesourcepath.must.be.specified.with.dash.m.option")
        } else {
            None
        };
        if let Some(key) = issue {
            diagnosticln!("{}", messages::error_line(draw_diagnostics, key, &[]));
            return Ok(ExitCode::from(2));
        }
        let layout = layout.unwrap();
        let names = if names.is_empty() { names } else { names.trim_end_matches(',') };
        for name in names.split(',') {
            if name.is_empty() || name.contains(['/', '\\']) || matches!(name, "." | "..")
                || !layout.contains_module(name)
            {
                let key = "compiler.err.module.not.found.in.module.source.path";
                diagnosticln!("{}", messages::error_line(draw_diagnostics, key, &[&name]));
                return Ok(ExitCode::from(2));
            }
            for (path, metadata) in layout.outdated(name, &dest)? {
                inputs.push(path);
                files.push(Some(metadata));
            }
        }
        if inputs.is_empty() {
            return Ok(ExitCode::SUCCESS);
        }
    }
    if inputs.is_empty() {
        let module_path = &module_options.module_path;
        let ((errors, _), _) =
            read_paths(&paths, source_roots.as_deref(), module_path, 0, &lint);
        if informed && errors == 0 {
            return Ok(ExitCode::SUCCESS);
        }
        let key = if processing.accepts_class_names() {
            "compiler.err.no.source.files.classes"
        } else {
            "compiler.err.no.source.files"
        };
        if !fault && !informed && errors < lint.error_limit.0 {
            diagnosticln!("{}", messages::error_line(draw_diagnostics, key, &[]));
        }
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
        paths.splice(0..0, patches.iter().cloned());
    }
    for path in &mut paths {
        if path.as_os_str().is_empty() {
            *path = PathBuf::from(".");
        }
    }
    let mut messages = Vec::new();
    let resolved = versions.resolve(
        explicit_system,
        from_provider,
        &module_options,
        draw_diagnostics,
        &mut lint,
        &mut messages,
    );
    let mut invalid = resolved.is_err();
    let invalid_output = [
        explicit_dest.then_some(dest.as_path()),
        processing.source_output,
        header_dir.as_deref(),
    ]
        .into_iter()
        .flatten()
        .find(|path| path.exists() && !path.is_dir());
    if let Some(path) = invalid_output {
        // javac looks at the other options only after this.
        let key = "compiler.err.file.not.directory";
        messages = vec![messages::error_line(draw_diagnostics, key, &[&path.display()])];
        invalid = true;
    }
    if !invalid {
        let added = module_options.roots.iter().map(|s| ("--add-modules", s));
        let limits = module_options.limit.iter().map(|s| ("--limit-modules", s));
        for (option, root) in added.chain(limits)
            .flat_map(|(option, names)| names.split(',').map(move |s| (option, s)))
        {
            if !root.is_empty()
                && !(option == "--add-modules" && matches!(root, "ALL-SYSTEM" | "ALL-MODULE-PATH"))
                && !syntax::valid_qualified_name(root)
            {
                let key = "compiler.err.bad.name.for.option";
                let arguments: [&dyn std::fmt::Display; 2] = [&option, &root];
                messages.push(messages::error_line(draw_diagnostics, key, &arguments));
                invalid = true;
            }
        }
    }
    if !invalid {
        let mapping = module_options.module_source_path.as_ref();
        let mut errors = Vec::new();
        if let Some(name) = mapping.and_then(|layout| layout.invalid_mapping()) {
            let key = "compiler.err.illegal.argument.for.option";
            let detail = format!("cannot set path for module {name}");
            let args: [&dyn std::fmt::Display; 2] = [&"--module-source-path", &detail];
            errors.push(messages::error_line(draw_diagnostics, key, &args));
        } else {
            for (present, key) in [
                (
                    mapping.is_some() && source_path_pos.is_some(),
                    "compiler.err.sourcepath.modulesourcepath.conflict",
                ),
                (
                    mapping.is_some() && !explicit_dest,
                    "compiler.err.no.output.dir",
                ),
                (
                    processing.conflicting_paths(),
                    "compiler.err.processorpath.no.processormodulepath",
                ),
            ] {
                if present {
                    errors.push(messages::error_line(draw_diagnostics, key, &[]));
                }
            }
        }
        invalid = !errors.is_empty();
        messages.extend(errors);
    }
    let encoding = encoding::Encoding::named(encoding_name);
    // Otherwise the class path opens while the sources are read. It can then only give errors, which
    // are printed before the deferred messages.
    let early = fault
        || invalid
        || warn
        || misplaced.is_some()
        || class_path_pos.is_some()
            && (processing.enabled()
                || processing.discover(latest)
                || !processing.plugins.is_empty()
                || encoding.is_none());
    let mut opened = None;
    if early {
        let target = resolved.as_ref().map_or(latest, |versions| versions.target);
        let module_path = &module_options.module_path;
        let roots = source_roots.as_deref();
        let ((errors, warnings), class_path) =
            read_paths(&paths, roots, module_path, target, &lint);
        let mut counts = [errors, warnings];
        let limits = [lint.error_limit.0, lint.warning_limit.0];
        messages.retain(|line| {
            let kind = usize::from(!is_error(line));
            counts[kind] += 1;
            counts[kind] <= limits[kind]
        });
        lint.warning_count += warnings;
        invalid |= errors > 0;
        opened = class_path;
    }
    invalid |= fault;
    if invalid || !processing.only() || !processing.plugins.is_empty() {
        console::defer(messages);
    }
    let versions = match resolved {
        Ok(versions) if !invalid => versions,
        _ => return Ok(ExitCode::from(2)),
    };
    // ct.sym marks proprietary classes itself. javac 22 reads it for its own release too.
    if versions.release.is_some_and(|r| r != versions.latest || r >= 22) {
        lint.ignore_symbol_file = false;
    }
    let concat_mode = match (versions.target, concat_mode) {
        (8, Some(compile::ConcatMode::Indy | compile::ConcatMode::IndyWithConstants)) => {
            diagnosticln!("error: invokedynamic string concatenation requires target 9 or later");
            return Ok(ExitCode::from(2));
        }
        (8, _) => compile::ConcatMode::Inline,
        (_, mode) => mode.unwrap_or(compile::ConcatMode::IndyWithConstants),
    };
    let mut known_paths = KnownSources::default();
    let mut inodes = files.iter().map(|file| file.as_ref().map(inode_of));
    inputs.retain(|path| {
        inodes
            .next()
            .flatten()
            .is_none_or(|inode| known_paths.insert(path, inode))
    });
    if !processing.plugins.is_empty() {
        return processing.check_plugins(&dest, draw_diagnostics, &mut lint);
    }
    let error_limit = lint.error_limit;
    if from_provider && let Some(path) = &options::env().platform_deprecated {
        lint.round_deprecations.read(Path::new(&path))?;
    }
    if from_provider && let Some(path) = &options::env().platform_listener_messages {
        lint.listener_messages.read(Path::new(&path))?;
    }
    // Without annotation processing javac rejects class names after Enter and still attributes
    // the sources.
    let class_names = "compiler.err.proc.no.explicit.annotation.processing.requested";
    let processes = processing.enabled() && !processing.none();
    let class_names_error = (!processes && !class_operands.is_empty()).then(|| {
        let mut names = Vec::new();
        for &i in &class_operands {
            let name = arguments[i].to_string_lossy();
            if !names.contains(&name) {
                names.push(name);
            }
        }
        inputs.retain(|path| is_source(path));
        stop.fail();
        messages::error_line(draw_diagnostics, class_names, &[&names.join(",")])
    });
    // Prints the counts on a return before the sources are entered.
    let print_counts = |lint: &mut lint::Lint| {
        if let Some(error) = &class_names_error {
            if lint.error_count < lint.error_limit.0 {
                diagnosticln!("{error}");
            }
            lint.expected.report(Some(class_names));
            lint.error_count += 1;
        }
        lint.print_counts();
    };
    let encoding = match encoding {
        Some(encoding) => encoding,
        // javac looks the encoding up for each source.
        None if !inputs.iter().any(|path| is_source(path)) => {
            encoding::Encoding::named("UTF-8").expect("UTF-8")
        }
        None if lint.werror && lint.warning_count > 0 => {
            let error = lint::warnings_error(draw_diagnostics);
            diagnosticln!("{}", lint.unpositioned(&error, draw_diagnostics));
            lint.expected.report(Some("compiler.err.warnings.and.werror"));
            lint.error_count = 1;
            print_counts(&mut lint);
            return Ok(lint.expected.finish(ExitCode::FAILURE));
        }
        None => {
            let key = "compiler.err.unsupported.encoding";
            let sources = inputs.iter().filter(|path| is_source(path));
            let sources: crate::hash::HashSet<_> = sources.collect();
            for _ in 0..sources.len().min(error_limit.0) {
                let line = messages::error_line(draw_diagnostics, key, &[&encoding_name]);
                diagnosticln!("{line}");
            }
            lint.expected.report(Some(key));
            lint.error_count = sources.len();
            print_counts(&mut lint);
            return Ok(lint.expected.finish(ExitCode::FAILURE));
        }
    };
    let scratch;
    classpath::mimic_jdk(versions.latest);
    let discover = class_names_error.is_none() && processing.discover(versions.latest);
    if discover && opened.is_none() {
        let class_path = classpath::ClassPath::new(paths.clone(), versions.target);
        opened = Some((paths.clone(), class_path));
    }
    let found = || opened.as_ref().is_some_and(|(_, class_path)| class_path.has_processor());
    // Keep only the command-line sources for the single-module location
    // check. Module discovery removes descriptors and processing adds files.
    let explicit_sources = (source_path_pos.is_some() && versions.source >= 9 && patch_job.is_none())
        .then(|| inputs.clone());
    let mut generated_classes = None;
    if !single_module && patch_job.is_none()
        && (class_names_error.is_none() && processing.enabled()
            && !(class_operands.is_empty() && processing.finds_nothing(versions.target))
            || discover && found())
    {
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
            generated_classes = Some(generated.clone());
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
            let key = "compiler.warn.illegal.char.for.encoding";
            format!("{}: {}", path.display(), msg!(key, encoding_name))
        })
    };
    let mut source_texts = crate::hash::HashMap::default();
    let multi_module_layout = module_options.module_source_path.is_some();
    let no_system = explicit_system && platform.as_deref() == Some(Path::new("none"));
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
            print_counts(&mut lint);
            return Ok(lint.expected.finish(ExitCode::FAILURE));
        }
        let headers = session::BatchHeaders::new(&inputs);
        let mut selected = layout.select(
            std::mem::take(&mut inputs),
            &source_texts,
            &module_options.patch_owners(),
            versions.source,
            draw_diagnostics,
        )?;
        if !single_module && let Ok(items) = &mut selected {
            let roots = module_options.roots.iter().flat_map(|arg| arg.split(','))
                .chain(module_options.limit.iter().flat_map(|arg| arg.split(',')))
                .chain(no_system.then_some("java.base"));
            if let Err(report) = layout.plan(
                items, &module_options.reads, &dest, prefer_source, roots, load_module, versions, draw_diagnostics,
            )? {
                selected = Err(report);
            }
        }
        match selected {
            Ok(mut jobs) if jobs.len() > 1 => {
                for job in &mut jobs {
                    job.roots.extend(module_options.patches_for(&job.name));
                }
                if header_dir.is_none() {
                    source_texts.clear();
                }
                let batch = module::batch::Batch {
                    jobs,
                    headers,
                    dest: &dest,
                    header_dir: header_dir.as_deref(),
                    generated: generated_classes.as_deref(),
                    emit_implicit,
                    source_texts: &source_texts,
                    draw_diagnostics,
                    policy: policy.unwrap_or_default(),
                    stop,
                    compiler_level: versions.latest,
                };
                return batch.run(&mut lint, print_counts, |job| compile_inputs(arguments, vm, Some(job), None));
            }
            Ok(mut items) => {
                if let Some(mut selection) = items.pop() {
                    inputs = std::mem::take(&mut selection.inputs);
                    module_options.select_siblings(&selection.name, jobs);
                    module_options.module_output = Some(dest.clone());
                    dest.push(&selection.name);
                    if let Some(dir) = &mut header_dir {
                        dir.push(&selection.name);
                    }
                    let mut roots = module_options.patches_for(&selection.name);
                    roots.extend(selection.roots.iter().cloned());
                    source_roots = Some(roots);
                    Some(selection)
                } else {
                    source_roots = Some(Vec::new());
                    None
                }
            }
            Err(report) => {
                let status = report.print(&mut lint);
                print_counts(&mut lint);
                return Ok(lint.expected.finish(status));
            }
        }
    } else {
        None
    };
    // A current module-info.class supplies the graph for an incremental
    // module build, unless the descriptor is explicit or source is preferred.
    let current_descriptor = !prefer_source && selection.as_ref().is_some_and(|item| {
        !item.explicit && module_options.module_source_path.as_ref().is_some_and(|layout| {
            layout.current_output(&item.name, &dest.join("module-info.class"))
        })
    });
    let emit_descriptor = emit_implicit || inputs.iter().any(|path| path.ends_with("module-info.java"));
    let module = if current_descriptor {
        None
    } else {
        let unit = match module::ModuleUnit::locate(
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
                print_counts(&mut lint);
                return Ok(lint.expected.finish(status));
            }
        };
        if let Some(selection) = &selection {
            let report = selection.check(unit.as_ref(), draw_diagnostics);
            if !report.errors.is_empty() {
                let status = report.print(&mut lint);
                print_counts(&mut lint);
                return Ok(lint.expected.finish(status));
            }
        }
        unit
    };
    let extra_declarations = module.as_ref().is_some_and(|unit| unit.has_extra_declarations());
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
    // javac checks a class path even if the module being compiled cannot see it.
    let mut hide_unnamed = false;
    module_options.suppress_option_warnings = !lint.enabled(lint::Category::Options, true);
    module_options.module = match &module {
        Some(unit) => Some(unit.dependences()),
        None if explicit_dest && versions.source >= 9 && (!multi_module_layout || current_descriptor) => {
            match classpath::compiled_module(&dest, versions.latest, draw_diagnostics) {
                Ok(module) => module,
                Err(classpath::CompiledModuleError::Read(error)) => return Err(error),
                Err(classpath::CompiledModuleError::Diagnostic(message)) => {
                    lint.expected.report(Some("compiler.err.cant.access"));
                    let status = module::Report::failure(message).print(&mut lint);
                    print_counts(&mut lint);
                    return Ok(lint.expected.finish(status));
                }
            }
        }
        None => None,
    };
    if let Some((name, _)) = &module_options.module
        && let Some(files) = &explicit_sources
        && !multi_module_layout
    {
        // The source path has all patches prepended for lookup. Only
        // patches of this module are locations for its explicit sources.
        let mut roots = module_options.patches_for(name);
        roots.extend(source_roots.iter().flatten().skip(patches.len()).cloned());
        let output = processing.source_output.or_else(|| explicit_dest.then_some(dest.as_path()));
        roots.extend(output.map(Path::to_owned));
        let report = module::source_path::check_locations(files, &roots, load_module, draw_diagnostics)?;
        if !report.errors.is_empty() {
            let status = report.print(&mut lint);
            print_counts(&mut lint);
            return Ok(lint.expected.finish(status));
        }
    }
    if !patches.is_empty() && module_options.module.is_none() && versions.source >= 9 && !multi_module_layout {
        module_options.patch_reader = if let Some(job) = &patch_job {
            module_options.patches.iter().find_map(|option| {
                let (name, paths) = option.split_once('=')?;
                std::env::split_paths(paths).any(|p| p == job.root).then(|| name.to_owned())
            })
        } else {
            module_options.patch_for_sources(&inputs)
        };
    }
    let reader = module_options.module.as_ref().map(|(name, _)| name)
        .or(module_options.patch_reader.as_ref());
    // Without -d the output is next to each source, not the working directory.
    let has_output = explicit_dest && reader.is_some() && dest.is_dir();
    if let Some(reader) = reader {
        if reader == "java.base" && module.is_some() && inputs.is_empty() && !extra_declarations {
            let key = "compiler.err.no.java.lang";
            lint.expected.report(Some(key));
            let report = module::Report::failure(messages::error_line(draw_diagnostics, key, &[]));
            let status = report.print(&mut lint);
            print_counts(&mut lint);
            return Ok(lint.expected.finish(status));
        }
        let reads_unnamed = module_options
            .reads
            .iter()
            .filter_map(|option| option.split_once('='))
            .any(|(module, targets)| {
                module == reader && targets.split(',').any(|t| t == "ALL-UNNAMED")
            });
        if has_output {
            paths.insert(0, dest.clone());
        }
        hide_unnamed = !reads_unnamed;
        if module_options.patch_reader.is_none() {
            source_roots.get_or_insert_with(|| module_options.patches_for(reader));
        }
    }
    let opening = match opened {
        Some((early, class_path)) if early == paths => class_path.opened(),
        _ => classpath::ClassPath::spawn(paths, versions.target),
    };
    // `read_paths` has printed the warnings for the paths of options.
    let check = |paths: &mut Vec<PathBuf>,
                 option: bool,
                 probe: &dyn classpath::PathProbe,
                 lines: &mut Vec<String>| {
        let (warn, expected) = (warn && !option, &lint.expected);
        classpath::check_search_path(paths, warn, draw_diagnostics, expected, lines, probe)
    };
    check(&mut module_options.boot_path, true, &classpath::Disk, &mut Vec::new());
    check(&mut module_options.upgrade_path, true, &classpath::Disk, &mut Vec::new());
    let module_path = &mut module_options.module_path;
    check(module_path, true, &classpath::Disk, &mut Vec::new());
    console::phase("args");
    let mut path_warnings = Vec::new();
    if warn && let Some(layout) = &module_options.module_source_path {
        for prefix in layout.prefixes().iter().filter(|p| !p.is_dir()) {
            let key = if prefix.exists() {
                "compiler.warn.dir.path.element.not.directory"
            } else {
                "compiler.warn.dir.path.element.not.found"
            };
            lint.expected.report(Some(key));
            path_warnings.push(messages::warning_line(
                draw_diagnostics, Some("path"), key, &[&prefix.display()],
            ));
        }
    }
    let mut broken_archive = false;
    let mut unusable = None;
    let check_modules = versions.source >= 9;
    let add_modules = !module_options.roots.is_empty() || module_options.limit.is_some()
        || module_options.patch_reader.is_some();
    let preference = classpath::SourcePreference {
        prefer_source,
        class_path_order: source_roots.is_none(),
        module_output: (has_output && module_options.module.is_some()).then(|| dest.clone()),
    };
    let roots = std::cell::OnceCell::new();
    // The JARs open while the platform is set up.
    let class_path = |named| {
        let mut class_path = opening.join();
        class_path.check(&mut |paths, probe| {
            broken_archive |= check(paths, class_path_pos.is_some(), probe, &mut path_warnings);
        });
        if let Some(roots) = &mut source_roots {
            let option = source_path_pos.is_some() || multi_module_layout;
            check(roots, option, &classpath::Disk, &mut path_warnings);
        }
        // A patched automatic module can read the unnamed module.
        if named && hide_unnamed {
            if patches.is_empty() {
                class_path.paths.truncate(usize::from(has_output));
            } else {
                class_path.paths.retain(|p| has_output && p == &dest || patches.contains(p));
            }
        }
        // Once it enters the sources, zipfs opens the archives javac can see and fails on the first
        // one it rejects.
        unusable = class_path.unusable().map(|(path, error)| {
            let key = "compiler.err.error.reading.file";
            let args: [&dyn std::fmt::Display; 2] = [&path.display(), &error];
            messages::error_line(draw_diagnostics, key, &args)
        });
        let roots = roots.get_or_init(|| source_roots.unwrap_or_else(|| class_path.paths.clone()));
        (class_path, roots.as_slice())
    };
    let libraries = classpath::Libraries::new(
        class_path,
        (if no_system { None } else { platform.as_deref() }, versions),
        module_options,
        preference,
        draw_diagnostics,
        (emit_parameters, debug, concat_mode),
    );
    // Like javac, stop before compiling when a class path archive cannot be read.
    if broken_archive {
        // javac reads a class path option before it reports on the other options.
        let held = match class_path_pos.is_some() {
            true => console::deferred(),
            false => Vec::new(),
        };
        let before = lint.warning_count;
        let (errors, warnings) = print_path_lines(&path_warnings, before, &lint, draw_diagnostics);
        console::defer(held);
        if class_path_pos.is_some() {
            return Ok(ExitCode::from(2));
        }
        // javac reads a class path from the environment only when it starts compiling.
        lint.error_count = errors;
        lint.warning_count = warnings;
        if check_modules && let Ok(libraries) = &libraries {
            for (key, error) in libraries.module_errors(add_modules, draw_diagnostics)? {
                lint.expected.report(Some(key));
                diagnosticln!("{error}");
                lint.error_count += 1;
            }
        }
        print_counts(&mut lint);
        return Ok(lint.expected.finish(ExitCode::FAILURE));
    }
    console::flush();
    let mut libraries = libraries?;
    let source_roots = roots.into_inner().expect("class path");
    console::phase("libraries");
    libraries.lint_restricted =
        versions.latest >= 22 && lint.enabled(lint::Category::Restricted, false);
    if libraries.lint_restricted && versions.source >= 9 {
        libraries.system_modules()?;
    }
    libraries.lint_classfile = lint.enabled(lint::Category::Classfile, false);
    libraries.unusable = unusable.filter(|_| !inputs.is_empty());
    libraries.stop = stop;
    libraries.set_fail_complete(fail_complete);
    libraries.null_check_outer_this =
        versions.latest >= 25 && null_check_outer_this.unwrap_or(versions.target >= 25);
    libraries.optimize_outer_this = optimize_outer_this || versions.target >= 18;
    libraries.policy = policy.or_else(|| stop.stops_at_warn().then(Default::default));
    // -Werror stops in the middle of the phase order.
    let mut warning_policy = policy.filter(|policy| {
        policy.orders_only_warnings() && !stop.stops_at_warn()
            && stop.allows(phases::Phase::Generate, false) && !lint.werror && !draw_diagnostics
            && recorded.is_none() && module.is_none() && header_dir.is_none() && !current_descriptor
            && !signatures_only && !parse_only
    });
    libraries.package_info_always = package_info_always;
    libraries.dump_modifiers = dump_modifiers;
    libraries.verbose_resolution = verbose_resolution;
    libraries.deduplicate_lambdas = deduplicate_lambdas && !debug.lines && !debug.vars;
    libraries.dump_lambda_deduplication = dump_lambda_deduplication;
    let mut graph = module::Report::default();
    let module_errors = match check_modules {
        true => libraries.module_errors(add_modules || module.is_some(), draw_diagnostics)?,
        false => Vec::new(),
    };
    if !module_errors.is_empty() && !extra_declarations {
        // javac stops once the modules are resolved, after it has parsed the sources.
        let mut report = match &module {
            Some(unit) => unit.check_graph(libraries.system_modules()?, &lint, draw_diagnostics),
            None => module::Report::default(),
        };
        report.insert_errors(0, module_errors);
        libraries.module_failure = Some(report);
    } else if let Some(unit) = &module {
        let modules = libraries.system_modules()?;
        let mut report = unit.check_graph(modules, &lint, draw_diagnostics);
        if extra_declarations {
            report.insert_errors(report.errors.len(), module_errors);
        }
        for dependency in jobs.iter().filter(|job| job.implicit && job.name != unit.name())
            .filter_map(|job| job.unit.as_deref())
        {
            if dependency.declaration.requires.iter().any(|req| req.module.name == unit.name())
            {
                continue;
            }
            let mut check = dependency.check_graph(modules, &lint, draw_diagnostics);
            if !check.errors.is_empty() {
                if dependency.declaration.requires.iter().any(|req| modules.excluded(&req.module.name)) {
                    report.errors.extend(check.errors);
                } else {
                    unit.missing_dependency(&mut check, dependency.name(), draw_diagnostics);
                    report = check;
                    break;
                }
            }
        }
        if !report.errors.is_empty() && !parse_only {
            let status = report.print(&mut lint);
            print_counts(&mut lint);
            return Ok(lint.expected.finish(status));
        }
        graph = report;
    }
    let module = module.as_ref().filter(|_| !signatures_only).map(|unit| module::Compilation {
        unit,
        emit_descriptor,
        version: module_version.as_deref(),
        source_roots: &source_roots,
        graph: &graph,
        siblings: jobs,
        emit_implicit,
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
            lint.unpositioned(&lint::warnings_error(draw_diagnostics), draw_diagnostics)
        );
        lint.error_count = 1;
        lint.warning_count = option_warnings;
        if let Some(report) = &libraries.module_failure {
            let _ = report.print(&mut lint);
        }
        print_counts(&mut lint);
        lint.expected
            .report(Some("compiler.err.warnings.and.werror"));
        return Ok(lint.expected.finish(ExitCode::FAILURE));
    }
    let werror = lint.werror;
    // Finish checking the module declaration before its warnings can stop compilation.
    if module
        .as_ref()
        .is_some_and(|m| !m.unit.declaration.annotated && recorded.is_none())
    {
        graph.report_keys(&lint.expected);
        for message in &graph.warnings {
            if option_warnings < lint.warning_limit.0 {
                diagnosticln!("{message}");
            }
            option_warnings += 1;
        }
    }
    let checking_patch = patch_job.is_some();
    let sources = if let Some(job) = patch_job {
        libraries.open_archives();
        vec![load(job.file, job.bytes)?]
    } else if selection.is_some() {
        inputs
            .iter()
            .map(|p| Ok(source_texts.remove(p).expect("explicit module source")))
            .collect()
    } else if let Some(reader) = early_sources {
        libraries.open_archives();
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
        libraries.open_archives();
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
    if let (Some(output), Some(selection)) = (staged, &selection) {
        dest = if signatures_only {
            output.join("signatures").join(&selection.name)
        } else {
            jobs.iter().find(|j| j.name == selection.name).unwrap().output(output)
        };
    }
    libraries.sibling_output = !explicit_dest;
    libraries.source_output = print_source.then(|| output::source::Options {
        directory: explicit_dest.then(|| dest.clone()),
        encoding: encoding_name.to_owned(),
        roots: inputs.len(),
        bridge_owners: Default::default(),
        lambdas: Default::default(),
        calls: Default::default(),
    });
    let mut emit_count = if signatures_only {
        0
    } else if emit_implicit {
        usize::MAX
    } else {
        inputs.len()
    };
    let mut qualified_parents = crate::hash::HashMap::default();
    let source_requests = std::cell::Cell::new(Vec::new());
    let mut scanned_files = 0;
    let mut previous_inputs = 0;
    let mut cache_tokens = false;
    let mut source_names = crate::hash::HashSet::default();
    // Without the Unix output-path checks a deferred header build
    // would always restart in generation order.
    let keeps_load_order = lint.keeps_load_order();
    let mut defer_allowed = !signatures_only && !parse_only && header_names.is_none()
        && (header_dir.is_none() || cfg!(unix) && !full_headers)
        && (!keeps_load_order || libraries.untouched());
    let mut restarted = false;
    let mut replay = false;
    let mut first_failure = None;
    let settled = std::cell::RefCell::<Vec<Option<(Vec<u8>, Vec<u8>)>>>::default();
    let certain = std::cell::Cell::new(false);
    let flow_errors = std::cell::Cell::new(0);
    // The first round stopped at an error before the bodies, so it has no text to fall back to.
    let mut unconfirmed = false;
    let mut confirm = false;
    if !draw_diagnostics {
        console::set_rich(false);
        diagnostics::plain::clear_inferred();
    }
    loop {
        if warning_policy.is_some() {
            // Only a build that forks gains from it.
            let forks = parallel::jobs(inputs.len().min(emit_count)) > 1;
            warning_policy = warning_policy.filter(|_| forks);
            libraries.policy = policy.filter(|_| !forks);
        }
        lint.preview = Default::default();
        lint.preview.version = versions.latest;
        lint.error_count = 0;
        lint.warning_count = option_warnings;
        lint.after_enter = class_names_error.clone();
        lint.werror = werror;
        if malformed > 0 {
            lint.error_count = malformed;
            lint.expected
                .report(Some("compiler.err.illegal.char.for.encoding"));
            print_counts(&mut lint);
            return Ok(lint.expected.finish(ExitCode::FAILURE));
        }
        lint.expected = expected.fresh();
        let resolved = qualified_parents.len();
        let printed = console::printed();
        let rich = console::rich();
        if !rich {
            settled.borrow_mut().clear();
        }
        certain.set(false);
        flow_errors.set(0);
        let held = !draw_diagnostics && (!rich || unconfirmed || first_failure.is_some());
        if held {
            console::hold();
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let rich = console::rich();
            let session = session::Session {
                source_requests: &source_requests,
                previous_inputs,
                cache_tokens,
                inputs: &inputs,
                texts: &texts,
                binary: &libraries,
                dest: &dest,
                header_dir: header_dir.as_deref(),
                header_names,
                full_headers,
                encoding: &encoding,
                emit_count,
                signatures_only,
                parse_only,
                ordered_output: !signatures_only
                    && (header_dir.is_some() || current_descriptor || module.is_some()),
                recorded,
                draw_diagnostics: draw_diagnostics || rich,
                duplicates: &[],
                module: module.as_ref(),
                defer_allowed,
                warning_policy,
                replay,
                settled: &settled,
                certain: &certain,
                flow_errors: &flow_errors,
                ordered_messages,
            };
            session::compile(&session, &mut lint, &mut qualified_parents)
        }))
        .unwrap_or_else(|payload| {
            if payload.is::<syntax::UnfilledBody>() && console::rich() {
                return Ok(Outcome::Restart(Reason::Settled));
            }
            if !payload.is::<syntax::UnfilledBody>() || !restart::deferring() {
                std::panic::resume_unwind(payload);
            }
            Ok(Outcome::Restart(Reason::Deferred))
        });
        console::phase("returned");
        let mut result = restart::finish(result);
        if warning_policy.is_some()
            && !matches!(
                result,
                Ok(Outcome::Done(ExitCode::SUCCESS)
                    | Outcome::Restart(Reason::Deferred | Reason::QualifiedParents
                        | Reason::Regenerate | Reason::CompleteBodies | Reason::Sources))
            )
        {
            warning_policy = None;
            libraries.policy = policy;
            // A round that found sources restarts with them below.
            if !libraries.discovering() {
                console::release(false);
                settled.borrow_mut().clear();
                diagnostics::plain::clear_inferred();
                if keeps_load_order || versions.source < 9 {
                    libraries.forget_classes();
                    qualified_parents.clear();
                }
                if options::env().jobs_stats {
                    eprintln!("ravac-jobs: restarted with the compile policy");
                }
                continue;
            }
        }
        if !draw_diagnostics && !rich {
            // The raw messages are complete and in order. Make them again to print as plain text.
            let failed = match &result {
                Ok(Outcome::Done(code)) => *code != ExitCode::SUCCESS && !libraries.discovering(),
                Ok(Outcome::Restart(reason)) => *reason == Reason::OrderedOutput,
                Err(_) => true,
            };
            // The first round names the fresh variables of its inference failures itself.
            if !failed || certain.get() || lint.error_count > 0 && lint.error_count == diagnostics::plain::inferred_count() {
                console::release(true);
            } else {
                let mut located = console::held_errors();
                // Another error can stop the replay before the flow analysis of these classes.
                if lint.error_count > flow_errors.get() {
                    located = located.saturating_sub(flow_errors.get());
                }
                let held = console::take_held();
                unconfirmed = !confirm && matches!(result, Ok(Outcome::Restart(_)));
                if !matches!(result, Ok(Outcome::Restart(_))) {
                    first_failure = Some((held, result, (lint.error_count, located), lint.warning_count));
                }
                console::set_rich(true);
                if let Some(headers) = header_names {
                    headers.discard_module(&dest);
                }
                // Loaded classes make packages exist.
                if keeps_load_order || versions.source < 9 {
                    libraries.forget_classes();
                    qualified_parents.clear();
                }
                ordered_messages = true;
                defer_allowed = false;
                replay = true;
                continue;
            }
        } else if rich {
            let clean = matches!(result, Ok(Outcome::Done(ExitCode::SUCCESS)));
            let lost = matches!(result, Ok(Outcome::Done(_)) | Err(_)) && !libraries.discovering()
                && (clean || first_failure.as_ref().is_some_and(|&(_, _, (_, located), _)| console::held_errors() < located));
            if matches!(result, Ok(Outcome::Restart(Reason::Settled))) || lost && !settled.borrow().is_empty() {
                console::release(false);
                settled.borrow_mut().clear();
                continue;
            }
            if unconfirmed && (lost || diagnostics::plain::lacks_inferred()) {
                console::release(false);
                console::set_rich(false);
                diagnostics::plain::clear_inferred();
                if keeps_load_order || versions.source < 9 {
                    libraries.forget_classes();
                    qualified_parents.clear();
                }
                (unconfirmed, confirm) = (false, true);
                (ordered_messages, replay) = (false, false);
                continue;
            }
            if lost && let Some((first_held, first, (errors, _), warnings)) = first_failure.take() {
                // Never lose an error that only the first round found.
                if options::env().jobs_stats {
                    eprintln!("ravac-jobs: kept the first round, {} errors became {}", errors, lint.error_count);
                }
                console::release(false);
                console::put_back(first_held);
                (lint.error_count, lint.warning_count) = (errors, warnings);
                result = first;
            } else if held {
                console::release(true);
            }
        }
        match result {
            Ok(Outcome::Restart(Reason::Deferred)) => {
                defer_allowed = false;
                if keeps_load_order {
                    libraries.forget_classes();
                    qualified_parents.clear();
                } else {
                    restarted = true;
                    replay = libraries.discovering();
                }
                if options::env().jobs_stats {
                    eprintln!("ravac-jobs: restarted without deferred bodies");
                }
                continue;
            }
            Ok(Outcome::Restart(Reason::CompleteBodies | Reason::Settled)) => continue,
            Ok(Outcome::Restart(Reason::OrderedOutput)) => {
                debug_assert!(!ordered_messages);
                ordered_messages = true;
                defer_allowed = false;
                replay = true;
                console::skip(console::printed() - printed);
                continue;
            }
            Ok(Outcome::Restart(Reason::QualifiedParents)) => {
                debug_assert_ne!(qualified_parents.len(), resolved);
                continue;
            }
            Ok(Outcome::Restart(Reason::Regenerate)) => {
                console::skip(console::printed() - printed);
                continue;
            }
            _ => debug_assert_eq!(qualified_parents.len(), resolved),
        }
        // Any round that found sources restarts with them, whatever it returned.
        let mut pending = libraries.take_sources();
        if parse_only {
            pending.clear();
        }
        if let Some(requests) = requested && !pending.is_empty() {
            let mut more = requests.borrow_mut();
            for (path, _) in &pending {
                if let Some(owner) = jobs.iter().position(|job| {
                    job.roots.iter().any(|root| path.starts_with(root)) && !job.inputs.contains(path)
                })
                    && selection.as_ref().is_some_and(|s| s.name != jobs[owner].name)
                {
                    more.push((owner, path.clone()));
                }
            }
            if !more.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
        }
        if pending.is_empty() {
            lint.preview.flush_imports(usize::MAX);
            lint.preview.flush_warnings();
            if class_names_error.is_some() {
                lint.report_after_enter(lint.error_count);
                lint.expected.report(Some(class_names));
                lint.error_count += 1;
            }
            if let Some(recorded) = recorded.map(|r| r.borrow_mut()).as_deref_mut().and_then(Option::as_mut) {
                recorded.preview = std::mem::take(&mut lint.preview);
            } else {
                lint.preview.print_notes(draw_diagnostics, &lint.expected);
            }
            lint.print_counts();
            // The process exits shortly. Releasing the class table and source text takes measurable
            // time.
            if !single_module && !checking_patch {
                std::mem::forget(libraries);
                std::mem::forget(texts);
            }
            return match result? {
                Outcome::Done(_) if class_names_error.is_some() => {
                    Ok(lint.expected.finish(ExitCode::FAILURE))
                }
                Outcome::Done(code) => Ok(lint.expected.finish(code)),
                Outcome::Restart(reason) => unreachable!("{reason:?} restart without sources"),
            };
        }
        qualified_parents.retain(|_, parent| parent.is_some());
        defer_allowed &= !keeps_load_order;
        replay |= restarted;
        // The typical single discovery round has no further use for tokens.
        cache_tokens = previous_inputs != 0;
        previous_inputs = inputs.len();
        while !pending.is_empty() {
            let first_new = inputs.len();
            for (path, bytes) in pending {
                let bytes = match bytes {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        let key = "compiler.err.error.reading.file";
                        lint.expected.report(Some(key));
                        let args: [&dyn std::fmt::Display; 2] = [&path.display(), &error];
                        let line = messages::error_line(draw_diagnostics, key, &args);
                        let status = module::Report::failure(line).print(&mut lint);
                        lint.print_counts();
                        return Ok(lint.expected.finish(status));
                    }
                };
                if !patches.is_empty() && !checking_patch && !single_module
                    && let Some(root) = libraries.system_modules()?.foreign_patch_source(&path)
                {
                    let tmp = processing::Scratch::new()?;
                    let job = PatchJob { root, file: &path, output: &tmp.0, bytes };
                    let status = compile_inputs(arguments, vm, None, Some(job))?;
                    if status != ExitCode::SUCCESS { return Ok(status); }
                    let member = path.strip_prefix(root).unwrap().with_extension("");
                    libraries.install_patch(&member, &tmp.0)?;
                    continue;
                }
                if known_paths.insert(&path, inode(&path)) {
                    let Some(text) = append(&path, load(&path, bytes)?, &mut malformed) else {
                        continue;
                    };
                    // javac can read a patch archive, but a source entry
                    // inside it cannot belong to a module source directory.
                    if multi_module_layout && let Some((root, member)) = patches.iter().find_map(|root| {
                        path.strip_prefix(root).ok().filter(|_| root.is_file()).map(|p| (root, p))
                    }) {
                        let key = "compiler.err.not.in.module.on.module.source.path";
                        let file = format!("{}(/{})", root.display(), member.display());
                        let message = messages::diag!(draw_diagnostics, key);
                        let display = if draw_diagnostics { member } else { Path::new(&file) };
                        let line = module::located(display, &text, 0, &message, draw_diagnostics);
                        let status = module::Report::failure(line).print(&mut lint);
                        print_counts(&mut lint);
                        return Ok(lint.expected.finish(status));
                    }
                    // A forward reference to a sibling supplies types only.
                    // Its own compilation is responsible for its outputs.
                    if single_module && emit_implicit && libraries.system_modules()?.forward_source(&path) {
                        emit_count = emit_count.min(inputs.len());
                    } else if single_module && emit_implicit && emit_count < inputs.len() {
                        texts.insert(emit_count, text);
                        inputs.insert(emit_count, path);
                        emit_count += 1;
                        continue;
                    }
                    texts.push(text);
                    inputs.push(path);
                }
            }
            if inputs.len() == first_new || malformed != 0 || module.is_some() || signatures_only {
                break;
            }
            let mut dependencies = vec![];
            for i in scanned_files..inputs.len() {
                let names = Default::default();
                let Ok(mut source) = syntax::Source::with_doc_comments(
                    &texts[i], versions.source, versions.latest, &names, None,
                ) else { continue };
                let Ok(declarations) = source.declarations(&inputs[i]) else { continue };
                if i >= first_new {
                    source.direct_member_types(&declarations, &mut dependencies);
                }
                source_names.extend(declarations.into_iter().map(|d| d.name));
            }
            scanned_files = inputs.len();
            for name in dependencies {
                if !source_names.contains(&name) {
                    libraries.request_source(&name)?;
                }
            }
            pending = libraries.take_sources();
        }
    }
}

#[global_allocator]
static GLOBAL: alloc::Allocator = alloc::Allocator;

/// Like the JVM, uses as many file descriptors as the system permits. Every archive holds one.
#[cfg(unix)]
fn raise_file_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        let mut max = limit.rlim_max;
        // macOS refuses more than OPEN_MAX.
        if cfg!(target_os = "macos") {
            max = max.min(10240);
        }
        if limit.rlim_cur < max {
            limit.rlim_cur = max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

/// Long call chains and deeply nested code recurse further than the main thread's 1 to 8 MiB
/// allow. Only the pages a build reaches take memory.
const STACK: usize = 256 << 20;

// Keep room for helper calls and cleanup while unwinding. The compiler thread
// requests STACK bytes. Threads without that reservation leave the marker unset.
thread_local! {
    static STACK_START: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct NestingLimit;

#[inline]
fn check_stack() {
    let start = STACK_START.get();
    if start != 0 && start.abs_diff(std::ptr::from_ref(&start) as usize) >= STACK - (16 << 20) {
        // An ordinary type error can be discarded by overload resolution.
        // Stop the entire compilation, including speculative checks.
        std::panic::resume_unwind(Box::new(NestingLimit));
    }
}

/// Linux doubles a process's file table as descriptors fill it. With several threads, each time
/// waits for an RCU grace period, which takes over 10 ms and stops all threads opening JARs. Grow
/// it while there is only one thread.
#[cfg(target_os = "linux")]
fn widen_file_table() {
    const FILES: libc::c_int = 1023;
    // SAFETY: plain system calls. The duplicate is closed again, and failure changes nothing.
    unsafe {
        for file in 0..3 {
            let copy = libc::fcntl(file, libc::F_DUPFD_CLOEXEC, FILES);
            if copy >= 0 {
                libc::close(copy);
                break;
            }
        }
    }
}

fn main() -> ExitCode {
    console::phase("start");
    #[cfg(unix)]
    raise_file_limit();
    #[cfg(target_os = "linux")]
    widen_file_table();
    let compiler = thread::Builder::new().name("main".into()).stack_size(STACK);
    match compiler.spawn(|| {
        let mark = 0u8;
        STACK_START.set(std::ptr::from_ref(&mark) as usize);
        compile_and_exit()
    }) {
        Ok(compiler) => {
            parallel::allow_fork();
            compiler.join().unwrap_or(ExitCode::from(101))
        }
        Err(_) => {
            parallel::allow_fork();
            compile_and_exit()
        }
    }
}

fn compile_and_exit() -> ExitCode {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !info.payload().is::<syntax::UnfilledBody>() || !restart::deferring() && !console::rich() {
            report(info);
        }
    }));
    let result = std::panic::catch_unwind(run).unwrap_or_else(|payload| {
        if payload.is::<NestingLimit>() {
            // A deferred body pass or module batch may still be holding output.
            // Discard its incomplete diagnostics and always print the fatal error.
            console::discard();
            console::skip(0);
            drop(console::deferred());
            Err("source code nested too deeply".into())
        } else {
            std::panic::resume_unwind(payload)
        }
    });
    let code = match result {
        Ok(code) => {
            console::flush();
            code
        }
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
