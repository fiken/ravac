#[macro_use]
mod console;
mod alloc;
mod annotation;
mod arguments;
mod class_names;
mod classfile;
mod classpath;
mod compile;
mod constant;
mod diagnostics;
mod encoding;
mod hash;
mod late;
mod lint;
mod module;
mod output;
mod parallel;
mod phases;
mod processing;
mod restart;
mod signature;
mod syntax;
mod versions;

use phases::Phase;
use restart::{Outcome, Reason};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
};
use syntax::{Class, Result};

const USAGE: &str = "usage: ravac [-g|-g:none|-g:lines,vars,source]
             [-Werror] [-nowarn] [-Xlint|-Xlint:all|-Xlint:none|-Xlint:category,...] [-Xmaxerrs number] [-Xmaxwarns number]
             [-Xlint:unchecked] [-Xlint:rawtypes] [-Xlint:serial] [-Xlint:overrides] [-Xlint:cast]
             [-Xlint:dep-ann] [-deprecation|-Xlint:deprecation] [-Xlint:removal] [-Xlint:-strictfp]
             [-parameters] [-encoding charset] [-processor names] [--processor-path path]
             [-proc:none|only|full] [-s directory] [-XDrawDiagnostics] [-d directory]
             [-cp classpath] [--source-path path | --module-source-path path]
             [-implicit:none|class] [-p|--module-path path] [--module-version version]
             [--add-modules modules] [--add-exports module/package=targets] [--add-reads module=modules]
             [-version] [--enable-preview] [--release 8..25 | [-source 8..25] [-target 8..25] [--system jdk-home]]
             Class.java [Other.java ...]";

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

/// Name resolution rounds record types queried by header projections without answering them.
fn note_projection(
    projections: &std::cell::RefCell<crate::hash::HashMap<String, Vec<String>>>,
    decl: &str,
    ty: &syntax::Type,
) -> Option<syntax::Type> {
    if let Some(receiver) = ty.class_name() {
        let mut projections = projections.borrow_mut();
        let deps = projections.entry(decl.into()).or_default();
        if !deps.iter().any(|n| *n == receiver) {
            deps.push(receiver.into_owned());
        }
    }
    None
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
    let mut release_options = vec![];
    let mut class_operands = vec![];
    if arguments.iter().any(|a| a == "-XDrawDiagnostics") {
        console::set_raw();
    }
    let mut args = arguments.iter();
    let mut processing = processing::Processing::new(&vm);
    let mut encoding_name = "UTF-8";
    let mut explicit_dest = false;
    let mut print_source = false;
    let mut dest = PathBuf::from(".");
    let mut inputs = vec![];
    let mut draw_diagnostics = false;
    let mut lint = lint::Lint::default();
    lint.layout = Some(diagnostics::layout::Layout::javac());
    let mut emit_parameters = false;
    let mut package_info_always = false;
    let mut dump_modifiers = None;
    let mut verbose_resolution = compile::resolution::Options::default();
    let mut deduplicate_lambdas = true;
    let mut dump_lambda_deduplication = false;
    let mut debug = classfile::DebugOptions::default();
    let mut custom_debug = false;
    let mut module_options = classpath::ModuleOptions::default();
    let mut paths = env::var_os("CLASSPATH").map_or_else(
        || vec![PathBuf::from(".")],
        |p| env::split_paths(&p).collect(),
    );
    let mut source_roots = None;
    let mut class_path_pos = None;
    let mut source_path_pos = None;
    let mut emit_implicit = true;
    let mut prefer_source = false;
    let mut concat_mode = None;
    let mut fail_complete = None;
    let mut expected = diagnostics::keys::ExpectedKeys::default();
    let mut versions = versions::VersionOptions::new(
        env::var_os("JAVA_HOME").and_then(|home| classpath::platform_version(Path::new(&home))),
    );
    let mut stop = phases::StopPolicy::new(versions.latest);
    let mut policy = None;
    let mut explicit_system = false;
    let mut null_check_outer_this = None;
    let mut optimize_outer_this = false;
    let provider_system = env::var_os("RAVAC_PLATFORM_SYSTEM");
    let from_provider = provider_system.is_some();
    let mut platform = provider_system
        .or_else(|| env::var_os("JAVA_HOME"))
        .map(PathBuf::from);
    let mut analyzers = compile::Analyzers::default();
    let mut module_version = None;
    while let Some(arg) = args.next() {
        let start = arguments.len() - args.len() - 1;
        if arg == "-d" {
            explicit_dest = true;
            dest = args.next().ok_or(USAGE)?.into();
        } else if arg == "-printsource"
            || arg
                .to_str()
                .is_some_and(|s| s.split('=').next() == Some("-XD-printsource"))
        {
            print_source = true;
        } else if arg == "-Xmaxerrs" || arg == "-Xmaxwarns" {
            let limit = diagnostics::DiagnosticLimit::parse(
                args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?,
            );
            if arg == "-Xmaxerrs" {
                lint.error_limit = limit;
            } else {
                lint.warning_limit = limit;
            }
        } else if arg == "-encoding" {
            encoding_name = args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?;
        } else if arg == "--should-stop"
            || arg
                .to_str()
                .is_some_and(|s| s.starts_with("--should-stop="))
        {
            let value = match arg.to_str().and_then(|s| s.strip_prefix("--should-stop=")) {
                Some(value) => value,
                None => args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?,
            };
            for option in value.split(';') {
                stop.set(option.trim())?;
            }
        } else if let Some(option) = arg.to_str().and_then(|s| s.strip_prefix("-XDshould-stop.")) {
            stop.set(option)?;
        } else if let Some(option) = arg.to_str().filter(|s| {
            matches!(
                s.split('=').next(),
                Some("-XDverboseCompilePolicy" | "-XDcompilePolicy" | "-XDcompile.policy")
            )
        }) {
            policy
                .get_or_insert_with(phases::Policy::default)
                .set(option);
        } else if arg == "-XDdev" {
            processing.options.push(arg);
            continue;
        } else if arg == "-O" || arg == "-verbose" {
            continue;
        } else if arg == "-nowarn" {
            lint.quiet = true;
        } else if arg == "-Werror" {
            lint.werror = true;
        } else if let Some(value) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("-XDnullCheckOuterThis="))
        {
            null_check_outer_this = Some(value != "false");
        } else if let Some(value) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("-XDoptimizeOuterThis="))
        {
            optimize_outer_this = value == "true";
        } else if arg == "--diags" || arg.to_str().is_some_and(|s| s.starts_with("--diags=")) {
            let options = arg
                .to_str()
                .and_then(|s| s.strip_prefix("--diags="))
                .or_else(|| args.next().and_then(|a| a.to_str()))
                .ok_or(USAGE)?;
            for option in options.split(';') {
                if let Some(value) = option.strip_prefix("layout=") {
                    lint.layout = Some(diagnostics::layout::Layout::parse(value)?);
                } else if let Some(value) = option.strip_prefix("formatterOptions=") {
                    let formatter = lint
                        .formatter
                        .insert(diagnostics::names::FormatterOptions::default());
                    for flag in value.split(',') {
                        match flag {
                            "disambiguateTvars" => formatter.disambiguate_tvars = true,
                            "-disambiguateTvars" => formatter.disambiguate_tvars = false,
                            "where" => formatter.where_clauses = true,
                            "-where" => formatter.where_clauses = false,
                            "simpleNames" => formatter.simple_names = true,
                            "-simpleNames" => formatter.simple_names = false,
                            _ => return Err(format!("unsupported option '--diags={option}'")),
                        }
                    }
                } else {
                    return Err(format!("unsupported option '--diags={option}'"));
                }
            }
        } else if arg == "-XDrawDiagnostics" {
            draw_diagnostics = true;
        } else if arg == "--module-source-path"
            || arg
                .to_str()
                .is_some_and(|s| s.starts_with("--module-source-path="))
        {
            let value = arg
                .to_str()
                .and_then(|s| s.strip_prefix("--module-source-path="))
                .or_else(|| args.next().and_then(|a| a.to_str()))
                .ok_or(USAGE)?;
            if let Err(message) = module_options
                .module_source_path
                .get_or_insert_with(Default::default)
                .add(value)
            {
                diagnosticln!(
                    "error: {message}\nUsage: javac <options> <source files>\nuse --help for a list of possible options"
                );
                return Ok(ExitCode::from(2));
            }
        } else if arg == "-sourcepath" || arg == "--source-path" {
            source_path_pos.get_or_insert(start);
            source_roots = Some(env::split_paths(args.next().ok_or(USAGE)?).collect::<Vec<_>>());
        } else if let Some(path) = arg.to_str().and_then(|s| s.strip_prefix("--source-path=")) {
            source_path_pos.get_or_insert(start);
            source_roots = Some(env::split_paths(path).collect());
        } else if arg == "-implicit:none" || arg == "-implicit:class" {
            emit_implicit = arg == "-implicit:class";
        } else if arg == "-Xprefer:source" || arg == "-Xprefer:newer" {
            prefer_source = arg == "-Xprefer:source";
        } else if let Some(value) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("-XDdeduplicateLambdas="))
        {
            deduplicate_lambdas = value.eq_ignore_ascii_case("true");
        } else if arg == "-XDdeduplicateLambdas" {
            deduplicate_lambdas = false;
        } else if arg.to_str().is_some_and(|s| {
            s.split('=').next() == Some("-XDdebug.dumpLambdaToMethodDeduplication")
        }) {
            dump_lambda_deduplication = true;
        } else if arg == "-Xjcov" {
            debug.coverage = true;
        } else if let Some(options) = arg.to_str().and_then(classfile::DebugOptions::parse) {
            if arg != "-g" {
                if custom_debug {
                    debug.lines |= options.lines;
                    debug.vars |= options.vars;
                    debug.source |= options.source;
                } else {
                    custom_debug = true;
                    debug = classfile::DebugOptions {
                        coverage: debug.coverage,
                        ..options
                    };
                }
            } else if !custom_debug {
                debug.vars = true;
            }
        } else if let Some(mode) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("-XDstringConcat="))
        {
            concat_mode = Some(match mode {
                "inline" => compile::ConcatMode::Inline,
                "indy" => compile::ConcatMode::Indy,
                "indyWithConstants" => compile::ConcatMode::IndyWithConstants,
                _ => {
                    diagnosticln!("error: unknown string concatenation mode: {mode}");
                    return Ok(ExitCode::from(2));
                }
            });
        } else if arg
            .to_str()
            .is_some_and(|s| s.split('=').next() == Some("-XDuseBeforeDeclarationWarning"))
        {
            lint.warn_forward_reference = true;
        } else if arg
            .to_str()
            .is_some_and(|s| s.split('=').next() == Some("-XDwarnOnAccessToMembers"))
        {
            lint.warn_serial_access = true;
        } else if arg == "-XDignore.symbol.file" || arg == "-XDignore.symbol.file=true" {
            lint.ignore_symbol_file = true;
        } else if arg == "--enable-preview" {
            versions.preview = true;
        } else if let Some(mode) = arg.to_str().and_then(|s| s.strip_prefix("-Xpkginfo:")) {
            package_info_always = match mode {
                "always" => true,
                "legacy" | "nonempty" => false,
                _ => {
                    diagnosticln!("error: invalid argument for -Xpkginfo option: {mode}");
                    return Ok(ExitCode::from(2));
                }
            };
        } else if arg == "-parameters" {
            emit_parameters = true;
        } else if arg == "-cp" || arg == "-classpath" || arg == "--class-path" {
            class_path_pos.get_or_insert(start);
            paths = env::split_paths(args.next().ok_or(USAGE)?).collect();
        } else if let Some(path) = arg.to_str().and_then(|s| s.strip_prefix("--class-path=")) {
            class_path_pos.get_or_insert(start);
            paths = env::split_paths(path).collect();
        } else if arg == "--inherit-runtime-environment" {
            let options = match arguments::runtime_module_options(&vm) {
                Ok(options) => options,
                Err(code) => return Ok(code),
            };
            for (key, value) in options {
                module_options.set_graph_option(&key, &value)?;
            }
        } else if let Some((option, inline)) = arg.to_str().and_then(|s| {
            let (k, v) = s.split_once('=').map_or((s, None), |(k, v)| (k, Some(v)));
            (matches!(k, "--release" | "--source" | "--target")
                || v.is_none() && matches!(k, "-source" | "-target"))
            .then_some((k, v))
        }) {
            let value = match inline {
                Some(v) => v,
                None => args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?,
            };
            if option == "--release" {
                release_options.push((start..arguments.len() - args.len(), value));
                continue;
            }
            if let Err(error) = versions.set(option, value) {
                diagnosticln!("error: {error}");
                return Ok(ExitCode::from(2));
            }
        } else if arg == "--system" {
            explicit_system = true;
            platform = Some(PathBuf::from(args.next().ok_or(USAGE)?));
        } else if arg == "--help" || arg == "-h" {
            console::usage();
            return Ok(ExitCode::SUCCESS);
        } else if arg == "-version" || arg == "--version" {
            // Build tools such as Maven read the javac version from the first word after `javac`.
            let full = platform
                .as_deref()
                .and_then(classpath::platform_full_version)
                .filter(|v| v.split('.').next() == Some(&versions.latest.to_string()));
            let version = full.unwrap_or_else(|| versions.latest.to_string());
            println!("javac {version} (ravac {})", env!("CARGO_PKG_VERSION"));
            return Ok(ExitCode::SUCCESS);
        } else if arg == "--disable-line-doc-comments" && versions.latest >= 23 {
            lint.disable_line_doc_comments = true;
        } else if arg
            .to_str()
            .is_some_and(|arg| lint.categories(arg, versions.latest))
        {
            processing.options.push(arg);
            continue;
        } else if processing.option(arg, &mut args)? {
            continue;
        } else if let Some(kinds) = arg.to_str().and_then(|s| s.strip_prefix("-XDfind=")) {
            analyzers.set(kinds);
        } else if arg == "-Xdiags:compact" || arg == "-Xdiags:verbose" {
            lint.compact_diagnostics = Some(arg == "-Xdiags:compact");
        } else if arg == "-XDforcePreview" {
            lint.force_preview = true;
        } else if let Some((option, inline)) = arg.to_str().and_then(|s| {
            let (k, v) = s.split_once('=').map_or((s, None), |(k, v)| (k, Some(v)));
            (matches!(
                k,
                "--module-path"
                    | "--module-version"
                    | "--add-reads"
                    | "--add-modules"
                    | "--add-exports"
                    | "--patch-module"
            ) || v.is_none() && k == "-p")
                .then_some((k, v))
        }) {
            let value = match inline {
                Some(v) => v,
                None => args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?,
            };
            if option == "--add-modules" && value.trim_matches(',').is_empty() {
                let message = if value.is_empty() {
                    "no value for --add-modules option".to_owned()
                } else {
                    format!("bad value for --add-modules option: '{value}'")
                };
                diagnosticln!(
                    "error: {message}\nUsage: javac <options> <source files>\nuse --help for a list of possible options"
                );
                return Ok(ExitCode::from(2));
            }
            match option {
                "--module-version" => {
                    if !module::valid_version(value) {
                        diagnosticln!("error: bad value for --module-version option: '{value}'");
                        return Ok(ExitCode::from(2));
                    }
                    module_version = Some(value.to_owned());
                }
                _ => module_options.set_graph_option(option, value)?,
            }
        } else if arg.to_str().is_some_and(|s| {
            s == "-Xdoclint" || s.starts_with("-Xdoclint:") || s.starts_with("-Xdoclint/package:")
        }) {
            // ravac accepts this option but does not run doclint.
        } else if let Some(kinds) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("--debug=dumpmodifiers="))
        {
            dump_modifiers = Some(kinds.to_owned());
        } else if let Some(modes) = arg.to_str().and_then(|s| {
            s.strip_prefix("--debug=verboseResolution=")
                .or_else(|| s.strip_prefix("-XDdebug.verboseResolution="))
        }) {
            verbose_resolution = compile::resolution::Options::parse(modes);
        } else if let Some(value) = arg.to_str().and_then(|s| {
            s.strip_prefix("-XDexpectKeys=")
                .or_else(|| (s == "-XDexpectKeys").then_some("expectKeys"))
        }) {
            expected = diagnostics::keys::ExpectedKeys::parse(value);
        } else if let Some(name) = arg
            .to_str()
            .and_then(|s| s.strip_prefix("-XDfailcomplete="))
        {
            fail_complete = Some(name.to_owned());
        } else if arg
            .to_str()
            .is_some_and(|s| s.starts_with("-XD") || s.starts_with("--debug=") || s == "-doe")
        {
            // Like javac, accept arbitrary -XD keys and hidden debugging flags. Unrecognized keys
            // have no effect.
        } else if arg.as_encoded_bytes().starts_with(b"-J")
            || arg.as_encoded_bytes().starts_with(b"-Xlint:")
            || arg == "--disable-line-doc-comments"
        {
            diagnosticln!(
                "error: invalid flag: {}\nUsage: javac <options> <source files>\nuse --help for a list of possible options",
                arg.to_string_lossy()
            );
            return Ok(ExitCode::from(2));
        } else if arg.to_string_lossy().starts_with('-') {
            return Err(format!(
                "unsupported option '{}'\n{USAGE}",
                arg.to_string_lossy()
            ));
        } else {
            if !arg.as_encoded_bytes().ends_with(b".java") {
                class_operands.push(start);
            }
            inputs.push(PathBuf::from(arg));
            continue;
        }
        processing
            .options
            .extend(&arguments[start..arguments.len() - args.len()]);
    }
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
    if from_provider && let Some(path) = env::var_os("RAVAC_PLATFORM_DEPRECATED") {
        lint.round_deprecations.read(Path::new(&path))?;
    }
    if from_provider && let Some(path) = env::var_os("RAVAC_PLATFORM_LISTENER_MESSAGES") {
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
            compile_sources(
                &inputs,
                &texts,
                &libraries,
                &dest,
                emit_count,
                draw_diagnostics,
                &mut lint,
                &mut qualified_parents,
                &[],
                module.as_ref(),
                defer_allowed,
            )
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
                if env::var_os("RAVAC_JOBS_STATS").is_some() {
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

/// Inputs needed to reparse a file after binding the class table.
struct Reparse<'a> {
    texts: &'a [syntax::unicode::Translated],
    names: &'a elsa::sync::FrozenVec<Box<str>>,
    flags: &'a crate::hash::HashMap<&'a str, &'a syntax::Declaration>,
    import_roots: &'a syntax::ImportRoots,
    qualified_parents: &'a crate::hash::HashMap<String, Option<syntax::Type>>,
    release: u8,
    compiler_release: u8,
    rawtypes: bool,
    serial: bool,
    draw_diagnostics: bool,
    warn_internal: bool,
}

impl Reparse<'_> {
    /// Parses deferred bodies in the file and fills them in `group`. Returns body type-use
    /// warnings, or `None` if the parent needed to see another result.
    fn fill_bodies(
        &self,
        file: usize,
        classes: &classpath::Classes<'_>,
        group: &[Class],
        bodies: &[syntax::DeferredBody],
        file_warnings: &lint::SourceWarnings,
    ) -> Result<Option<Vec<lint::Warning>>> {
        let flags = self.flags;
        let type_flags = |name: &str| {
            if let Some(&value) = flags.get(name) {
                Ok((value.flags & syntax::SYNTHETIC == 0).then_some(value.flags))
            } else if let Some(flags) = classes.local_member_flags(name) {
                Ok(Some(flags))
            } else {
                Ok(classes.find(name)?.map(|c| c.flags))
            }
        };
        let inner_depth = |name: &str| -> Result<usize> {
            let mut name = name;
            let mut depth = 0;
            while let Some(decl) = flags.get(name) {
                let Some(owner) = decl
                    .owner
                    .as_deref()
                    .filter(|_| decl.flags & syntax::STATIC == 0)
                else {
                    return Ok(depth);
                };
                depth += 1;
                name = owner;
            }
            Ok(depth + classes.inner_type_depth(name)?)
        };
        let lookup = syntax::Lookup {
            import_roots: self.import_roots,
            historical_signatures: classes.historical_signatures(),
            verify_builtins: false,
            bad_class: &|n| classes.is_bad_class(n),
            bad_sources: &classes.bad_sources,
            print_type: &|t| diagnostics::TypePrinter::new(classes).print(t),
            arity: &|n| classes.class_arity(n),
            parameters: &|n| classes.class_parameters(n),
            has_package: &|p| classes.has_package(p, true),
            check_package: &|p| classes.check_package(p),
            package_type: &|n, mode| {
                if let Some(d) = flags.get(n) {
                    Ok((d.owner.is_none() && d.flags & syntax::SYNTHETIC == 0).then_some(d.flags))
                } else {
                    classes.package_type_flags(n, mode)
                }
            },
            project: &|ty, owner, entering| {
                compile::as_super_in_header(classes, ty, owner, entering)
            },
            flags: &type_flags,
            superclass: &|n| Ok(classes.find(n)?.and_then(|c| c.parent.clone())),
            inner_depth: &inner_depth,
            member: &|o, n| classes.member_type(o, n),
            import_member: None,
            static_import_types: &|o, n, package| classes.static_import_types(o, n, package),
        };
        let Ok(source) = syntax::Source::for_bodies(
            &self.texts[file],
            self.release,
            self.compiler_release,
            self.names,
            bodies,
        ) else {
            return Ok(None);
        };
        let mut checks = syntax::SourceChecks::default();
        let mut warnings = lint::SourceWarnings::new(
            self.rawtypes,
            self.serial,
            self.compiler_release,
            classes.lint_identity,
        );
        let Some(parsed) = source.parse_bodies(
            &lookup,
            self.qualified_parents,
            bodies,
            &mut checks,
            self.draw_diagnostics,
            &mut warnings,
        ) else {
            return Ok(None);
        };
        // Access checks for type names. Anything else is an error for the parent to report.
        syntax::missing::resolve_access(&mut checks.enter_issues, classes)?;
        let Some(info) = group.first().and_then(|c| c.source.as_ref()) else {
            return Ok(None);
        };
        if !checks.only_body_sites() || !warnings.only_type_uses() {
            return Ok(None);
        }
        let mut methods: crate::hash::HashMap<_, _> = group
            .iter()
            .flat_map(|class| &class.methods)
            .filter(|method| method.body.is_deferred())
            .filter_map(|method| Some((method.source_span.as_deref()?.body, method)))
            .collect();
        if methods.len() != bodies.len() {
            return Ok(None);
        }
        for (body, statements) in bodies.iter().zip(parsed) {
            let Some(method) = methods.remove(&body.offset) else {
                return Ok(None);
            };
            method.body.fill(statements);
        }
        let _ = info.bodies.set(syntax::unicode::BodySites {
            type_applications: checks.type_applications,
            call_arguments: checks.call_arguments,
            grouped_arguments: checks.grouped_arguments,
        });
        let mut events = warnings.body_type_events(file_warnings, classes, self.warn_internal);
        events.append(&mut classes.warnings.borrow_mut());
        if !classes.preview_errors.borrow().is_empty() {
            return Ok(None);
        }
        Ok(Some(events))
    }
}

fn compile_sources(
    inputs: &[PathBuf],
    texts: &[syntax::unicode::Translated],
    binary: &classpath::Libraries,
    dest: &Path,
    emit_count: usize,
    draw_diagnostics: bool,
    lint: &mut lint::Lint,
    qualified_parents: &mut crate::hash::HashMap<String, Option<syntax::Type>>,
    duplicates: &[class_names::Duplicate],
    module: Option<&module::Compilation<'_>>,
    defer_allowed: bool,
) -> Result<Outcome> {
    let mut libraries = classpath::Classes::new(binary);
    libraries.track_keys = lint.expected.active();
    libraries.this_escape = lint
        .enabled(lint::Category::ThisEscape, false)
        .then(Default::default);
    libraries.lint_divzero = lint.enabled(lint::Category::DivZero, false);
    libraries.lint_lossy_conversions = lint.enabled(lint::Category::LossyConversions, false);
    libraries.lint_auxiliary_class = lint.enabled(lint::Category::AuxiliaryClass, false);
    libraries.rawtypes = lint.enabled(lint::Category::Rawtypes, false);
    libraries.overrides = lint.enabled(lint::Category::Overrides, false);
    libraries.lint_try = lint.enabled(lint::Category::Try, false);
    libraries.warn_serial_access = lint.warn_serial_access;
    libraries.lint_identity =
        binary.compiler_level >= 25 && lint.enabled(lint::Category::Synchronization, true);
    libraries.lint_serial = lint.enabled(lint::Category::Serial, false);
    libraries.lint_cast = lint.enabled(lint::Category::Cast, false);
    libraries.analyzers = lint.analyzers;
    // Like javac's `compactMethodDiags`, enabled by default outside raw diagnostics.
    if draw_diagnostics || lint.formatter.is_some() {
        let default = diagnostics::names::FormatterOptions::default();
        let formatter = lint.formatter.as_ref().unwrap_or(&default);
        libraries.where_clauses = formatter.where_clauses && draw_diagnostics;
        libraries.disambiguate_tvars = formatter.disambiguate_tvars && draw_diagnostics;
        libraries.simple_names = Some(Box::new(
            diagnostics::names::SimpleNames::new(formatter.simple_names).into(),
        ));
    }
    libraries.compact_method_diagnostics = lint.compact_diagnostics.unwrap_or(!draw_diagnostics);
    libraries.warn_forward_reference = lint.warn_forward_reference;
    let release = binary.source_level;
    let compiler_release = binary.compiler_level;
    let preview = binary.preview;
    let implicit_str = binary.preview && matches!(release, 21 | 22);
    let doc_comments = (compiler_release >= 23
        && lint.enabled(lint::Category::DanglingDocComments, false))
    .then_some(!lint.disable_line_doc_comments);
    let names = elsa::sync::FrozenVec::new();
    let debug_lines = binary.debug.lines;
    let mut declarations = Vec::with_capacity(inputs.len());
    let mut line_starts = Vec::with_capacity(inputs.len());
    let prefetch = inputs.len() >= 16;
    // Defer bodies only when a fork is expected. Otherwise restart compilation.
    let defer = splittable(
        binary,
        duplicates,
        draw_diagnostics,
        lint.expected.active(),
        libraries.this_escape.is_some(),
    ) && module.is_none()
        && lint.formatter.is_none()
        && lint.default_categories()
        && doc_comments.is_none()
        && binary.source_level >= 14
        && binary.policy.is_none()
        && !binary.debug.coverage
        && parallel::defers(inputs.len().min(emit_count))
        && defer_allowed
        && env::var_os("RAVAC_DEFER").is_none_or(|v| v != "0");
    let imported = std::sync::Mutex::new(crate::hash::HashSet::default());
    let mut sources: Vec<_> = map_source_files(inputs.len(), |i| {
        let mut source = syntax::Source::with_doc_comments(
            &texts[i],
            release,
            compiler_release,
            &names,
            doc_comments,
        )
        .map_err(|err| format!("{}: {err}", inputs[i].display()))?;
        source.implicit_str = implicit_str;
        source.preview = preview;
        source.defer_bodies = defer;
        if !duplicates.is_empty() {
            let spans: Vec<_> = duplicates
                .iter()
                .filter(|d| d.file == i)
                .map(|d| &d.span)
                .collect();
            source.omit_types(&spans);
        }
        let declarations = source.declarations(&inputs[i])?;
        if !source.unnamed_sites.is_empty() || !source.lexical_errors.is_empty() {
            source.defer_bodies = false;
        }
        let starts = if debug_lines {
            texts[i].line_starts()
        } else {
            vec![]
        };
        if prefetch {
            let mut imports = vec![];
            source.import_names(&mut imports);
            imported.lock().unwrap().extend(imports);
        }
        source.seal();
        Ok((source, declarations, starts))
    })?
    .into_iter()
    .map(|(source, decls, starts)| {
        declarations.push(decls);
        line_starts.push(starts);
        source
    })
    .collect();
    console::phase("tokenize");
    if prefetch {
        let imported: Vec<_> = imported.into_inner().unwrap().into_iter().collect();
        libraries.prefetch(&imported);
    }
    console::phase("prefetch");
    for source in &mut sources {
        if release >= 25 && !source.unnamed_sites.is_empty() {
            source.base_imports = binary.system_modules()?.base_exports.clone();
        }
        for name in source.module_import_names() {
            let found = binary.system_modules()?.module_import(&name);
            source.module_imports.insert(name, found);
        }
    }
    let layout = lint.layout.clone().filter(|_| !draw_diagnostics);
    let track_keys = lint.expected.active();
    let located = |file: usize, offset, msg: String| {
        let key = (track_keys && draw_diagnostics)
            .then(|| diagnostics::keys::Message::raw_key(&msg))
            .flatten()
            .map(Into::into);
        let text = if let Some(layout) = &layout {
            layout.format(Some((&inputs[file], &texts[file], offset)), &msg)
        } else {
            let path = &inputs[file];
            let (line, column) = texts[file].position(offset);
            let path = if draw_diagnostics {
                Path::new(path.file_name().unwrap_or_default())
            } else {
                path
            };
            format!("{}:{line}:{column}: {msg}", path.display())
        };
        (
            file,
            offset,
            diagnostics::keys::Message {
                text,
                key,
                source_feature: None,
                attribution_order: None,
            },
        )
    };
    // javac enters classes of a package in another module in the unnamed module, where lookups
    // never find them.
    let mut hidden = crate::hash::HashSet::default();
    if release >= 9 {
        for (source, decls) in sources.iter().zip(&mut declarations) {
            if let Some((name, _)) = source.package_name()
                && source.package_offset().is_some()
                && binary
                    .system_modules()?
                    .package_in_other_module(&name.replace('.', "/"))
                    .is_some()
            {
                hidden.extend(decls.drain(..).map(|d| d.name));
            }
        }
    }
    let flags: crate::hash::HashMap<_, _> = declarations
        .iter()
        .flatten()
        .map(|d| (d.name.as_str(), d))
        .collect();
    libraries.check_requested_sources(|name| {
        hidden.contains(name)
            || flags
                .get(name)
                .is_some_and(|d| d.owner.is_none() && d.flags & syntax::SYNTHETIC == 0)
    });
    let mut duplicate_names = flags.len() != declarations.iter().map(Vec::len).sum::<usize>();
    let declared_files: crate::hash::HashMap<_, _> = declarations
        .iter()
        .enumerate()
        .flat_map(|(file, decls)| decls.iter().map(move |d| (d.name.as_str(), file)))
        .collect();
    let initial_lint = (lint.preview.clone(), lint.warning_count);
    let type_flags = |classes: &classpath::Classes, name: &str| {
        if let Some(&value) = flags.get(name) {
            Ok((value.flags & syntax::SYNTHETIC == 0).then_some(value.flags))
        } else if let Some(flags) = classes.local_member_flags(name) {
            Ok(Some(flags))
        } else {
            Ok(classes.find(name)?.map(|c| c.flags))
        }
    };
    let inner_depth = |classes: &classpath::Classes, name: &str| -> Result<usize> {
        let mut name = name;
        let mut depth = 0;
        while let Some(decl) = flags.get(name) {
            let Some(owner) = decl
                .owner
                .as_deref()
                .filter(|_| decl.flags & syntax::STATIC == 0)
            else {
                return Ok(depth);
            };
            depth += 1;
            name = owner;
        }
        Ok(depth + classes.inner_type_depth(name)?)
    };
    let package_type = |classes: &classpath::Classes, n: &str, mode| {
        if let Some(d) = flags.get(n) {
            Ok((d.owner.is_none() && d.flags & syntax::SYNTHETIC == 0).then_some(d.flags))
        } else {
            classes.package_type_flags(n, mode)
        }
    };
    // The direct pass counts as the first name resolution round for files whose answers still hold
    // after inherited member types and source headers become available.
    enum HeaderFact {
        Member(String, String, Option<String>),
        StaticTypes(String, String, String, Vec<String>),
        InnerDepth(String, usize),
        NoProjection(syntax::Type, String),
        NoPackage(String),
        BadClass(String),
        Failed,
    }
    let facts: std::cell::RefCell<Vec<HeaderFact>> = Default::default();
    let note = |fact| facts.borrow_mut().push(fact);
    let direct_projections = Default::default();
    let bad_classes = libraries.bad_class_count();
    // Lives until `bind`. The process exits shortly afterward, and releasing it takes measurable
    // time.
    let import_roots = std::mem::ManuallyDrop::new(syntax::ImportRoots::default());
    let direct = syntax::Lookup {
        import_roots: &import_roots,
        historical_signatures: libraries.historical_signatures(),
        verify_builtins: binary.fail_complete.is_some(),
        bad_class: &|n| {
            let bad = libraries.is_bad_class(n);
            if bad {
                note(HeaderFact::BadClass(n.into()));
            }
            bad
        },
        bad_sources: &libraries.bad_sources,
        print_type: &|t| diagnostics::TypePrinter::new(&libraries).print(t),
        arity: &|_| Ok(None),
        parameters: &|_| Ok(syntax::ClassParameters::None),
        has_package: &|p| {
            let found = libraries.has_package(p, true);
            match found {
                Ok(true) => {}
                Ok(false) => note(HeaderFact::NoPackage(p.into())),
                Err(_) => note(HeaderFact::Failed),
            }
            found
        },
        check_package: &|p| libraries.check_package(p),
        package_type: &|n, mode| package_type(&libraries, n, mode),
        project: &|ty, owner, entering| match entering {
            Some((decl, _)) => Ok(note_projection(&direct_projections, decl, ty)),
            None => {
                note(HeaderFact::NoProjection(ty.clone(), owner.into()));
                Ok(None)
            }
        },
        flags: &|name| type_flags(&libraries, name),
        superclass: &|n| Ok(libraries.find(n)?.and_then(|c| c.parent.clone())),
        inner_depth: &|name| {
            let depth = inner_depth(&libraries, name);
            if !flags.contains_key(name) {
                note(match depth {
                    Ok(depth) => HeaderFact::InnerDepth(name.into(), depth),
                    Err(_) => HeaderFact::Failed,
                });
            }
            depth
        },
        static_import_types: &|owner, name, package| {
            let binary = format!("{owner}${name}");
            let flags =
                type_flags(&libraries, &binary).inspect_err(|_| note(HeaderFact::Failed))?;
            let types: Vec<_> = flags
                .filter(|&flags| syntax::statically_importable(flags, &binary, package))
                .map(|_| binary)
                .into_iter()
                .collect();
            note(HeaderFact::StaticTypes(
                owner.into(),
                name.into(),
                package.into(),
                types.clone(),
            ));
            Ok(types)
        },
        member: &|owner, name| {
            let binary = format!("{owner}${name}");
            let flags =
                type_flags(&libraries, &binary).inspect_err(|_| note(HeaderFact::Failed))?;
            let member = flags.map(|_| binary);
            note(HeaderFact::Member(
                owner.into(),
                name.into(),
                member.clone(),
            ));
            Ok(member)
        },
        import_member: None,
    };
    // Reserve space for large tables up front. Blocks they outgrow are never reused.
    let class_count = declarations.iter().map(Vec::len).sum();
    let mut headers =
        crate::hash::HashMap::with_capacity_and_hasher(class_count, Default::default());
    let mut file_facts = Vec::with_capacity(sources.len());
    let mut preludes = Vec::with_capacity(sources.len());
    for (source, decls) in sources.iter().zip(&declarations) {
        let mut prelude = None;
        source.hierarchy(decls, &direct, &mut headers, &mut prelude);
        preludes.push(prelude);
        file_facts.push(facts.take());
    }
    libraries.index_sources(&declarations, headers);
    // Each new name resolution round visits readers of headers replaced in the last round. For
    // debugging, `RAVAC_CHECK_INCREMENTAL=1` also checks the other files and stops on a mismatch.
    let mut stale: Option<Vec<usize>> = None;
    let mut projected = direct_projections.into_inner();
    if !duplicate_names && libraries.bad_class_count() == bad_classes {
        let mut differing = vec![];
        for (i, facts) in file_facts.iter().enumerate() {
            libraries.track_header_reads(Some(i));
            let holds = facts.iter().all(|fact| match fact {
                HeaderFact::Member(owner, name, member) => libraries
                    .member_type(owner, name)
                    .is_ok_and(|m| m == *member),
                HeaderFact::StaticTypes(owner, name, package, types) => libraries
                    .static_import_types(owner, name, package)
                    .is_ok_and(|t| t == *types),
                HeaderFact::InnerDepth(name, depth) => {
                    inner_depth(&libraries, name).is_ok_and(|d| d == *depth)
                }
                HeaderFact::NoProjection(ty, owner) => matches!(
                    compile::as_super_in_header(&libraries, ty, owner, None),
                    Ok(None)
                ),
                HeaderFact::NoPackage(package) => {
                    matches!(libraries.has_package(package, true), Ok(false))
                }
                HeaderFact::BadClass(name) => libraries.is_bad_class(name),
                HeaderFact::Failed => false,
            });
            if !holds {
                // Resolve imports again even if no name resolution round visits this file.
                preludes[i] = None;
                differing.push(i);
            }
        }
        libraries.track_header_reads(None);
        stale = Some(differing);
    }
    drop(file_facts);
    #[derive(PartialEq)]
    enum HeaderPass {
        Names,
        CompletionOrder,
        Signatures,
    }
    let parsing = std::cell::Cell::new(0);
    // javac's import phase completes no source class, so their supertypes contribute members
    // only once the class completed with an earlier file.
    let import_visible = |o: &str, n: &str, found: Option<String>| {
        found.filter(|member| {
            member.strip_prefix(o).and_then(|tail| tail.strip_prefix('$')) == Some(n)
                || declared_files.get(o).is_none_or(|&f| f < parsing.get())
        })
    };
    let mut files = (0..sources.len()).collect::<Vec<_>>();
    let mut recursive = false;
    let check_incremental = env::var_os("RAVAC_CHECK_INCREMENTAL").is_some();
    for pass in [
        HeaderPass::Names,
        HeaderPass::CompletionOrder,
        HeaderPass::Signatures,
    ] {
        if files.is_empty() {
            break;
        }
        if pass == HeaderPass::CompletionOrder && !recursive {
            continue;
        }
        for _ in 0..flags.len() {
            let projections: std::cell::RefCell<crate::hash::HashMap<String, Vec<String>>> =
                Default::default();
            let inherited = syntax::Lookup {
                import_roots: &import_roots,
                historical_signatures: libraries.historical_signatures(),
                verify_builtins: binary.fail_complete.is_some(),
                bad_class: &|n| libraries.is_bad_class(n),
                bad_sources: &libraries.bad_sources,
                print_type: &|t| diagnostics::TypePrinter::new(&libraries).print(t),
                arity: &|_| Ok(None),
                parameters: &|_| Ok(syntax::ClassParameters::None),
                has_package: &|p| libraries.has_package(p, true),
                check_package: &|p| libraries.check_package(p),
                package_type: &|n, mode| package_type(&libraries, n, mode),
                project: &|ty, owner, entering| {
                    if let Some((decl, _)) = entering
                        && pass == HeaderPass::Names
                    {
                        return Ok(note_projection(&projections, decl, ty));
                    }
                    compile::as_super_in_header(&libraries, ty, owner, entering)
                },
                flags: &|name| type_flags(&libraries, name),
                superclass: &|n| Ok(libraries.find(n)?.and_then(|c| c.parent.clone())),
                inner_depth: &|name| inner_depth(&libraries, name),
                member: &|o, n| libraries.member_type(o, n),
                import_member: Some(&|o, n| Ok(import_visible(o, n, libraries.member_type(o, n)?))),
                static_import_types: &|o, n, package| libraries.static_import_types(o, n, package),
            };
            if pass == HeaderPass::CompletionOrder {
                let trace = syntax::Lookup {
                    parameters: &|n| libraries.class_parameters(n),
                    project: &|_, _, _| Ok(None),
                    ..inherited
                };
                let mut uses = crate::hash::HashMap::default();
                for source in &sources {
                    classpath::header_uses(source, &trace, &mut uses);
                }
                libraries.order_headers(&declarations, uses);
                break;
            }
            let mut refined = crate::hash::HashMap::default();
            // A new invalid class file can change answers without replacing a header.
            let tracked = pass == HeaderPass::Names
                && !duplicate_names
                && libraries.bad_class_count() == bad_classes;
            if !tracked {
                stale = None;
            }
            let run = stale.as_ref().unwrap_or(&files);
            refined.reserve(run.iter().map(|&i| declarations[i].len()).sum());
            for &i in run {
                libraries.track_header_reads(tracked.then_some(i));
                parsing.set(i);
                sources[i].hierarchy(&declarations[i], &inherited, &mut refined, &mut preludes[i]);
            }
            if tracked {
                for &i in run {
                    for decl in &declarations[i] {
                        projected.remove(&decl.name);
                    }
                }
                projected.extend(projections.take());
                if check_incremental && stale.is_some() {
                    let rest: Vec<_> = files
                        .iter()
                        .filter(|i| run.binary_search(i).is_err())
                        .collect();
                    let reads = Default::default();
                    let full = syntax::Lookup {
                        project: &|ty, owner, entering| match entering {
                            Some((decl, _)) => Ok(note_projection(&reads, decl, ty)),
                            None => compile::as_super_in_header(&libraries, ty, owner, None),
                        },
                        ..inherited
                    };
                    let mut headers = crate::hash::HashMap::default();
                    for &&i in &rest {
                        libraries.track_header_reads(Some(i));
                        sources[i].hierarchy(&declarations[i], &full, &mut headers, &mut None);
                    }
                    let reads = reads.into_inner();
                    let differing = libraries.differing_headers(&headers);
                    let unprojected: Vec<_> = rest
                        .iter()
                        .flat_map(|&&i| &declarations[i])
                        .filter(|d| reads.get(&d.name) != projected.get(&d.name))
                        .map(|d| &d.name)
                        .collect();
                    assert!(
                        differing.is_empty() && unprojected.is_empty(),
                        "incremental header pass diverged: {differing:?} {unprojected:?}"
                    );
                }
            }
            libraries.track_header_reads(None);
            let mut readers = vec![];
            let changed =
                libraries.refine_headers(refined, pass == HeaderPass::Signatures, &mut readers);
            if tracked {
                readers.sort_unstable();
                readers.dedup();
                for &i in &readers {
                    preludes[i] = None;
                }
                stale = Some(readers);
            }
            if !changed {
                if pass == HeaderPass::Names {
                    let projections = if tracked {
                        std::mem::take(&mut projected)
                    } else {
                        projections.into_inner()
                    };
                    files.retain(|&i| {
                        declarations[i]
                            .iter()
                            .any(|d| projections.contains_key(&d.name))
                    });
                    recursive = libraries.recursive_projections(&projections);
                }
                break;
            }
        }
    }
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
        package_type: &|n, mode| package_type(&libraries, n, mode),
        project: &|ty, owner, entering| {
            compile::as_super_in_header(&libraries, ty, owner, entering)
        },
        flags: &|name| type_flags(&libraries, name),
        superclass: &|n| Ok(libraries.find(n)?.and_then(|c| c.parent.clone())),
        inner_depth: &|name| inner_depth(&libraries, name),
        member: &|o, n| libraries.member_type(o, n),
        import_member: Some(&|o, n| Ok(import_visible(o, n, libraries.member_type(o, n)?))),
        static_import_types: &|o, n, package| libraries.static_import_types(o, n, package),
    };
    let mut warnings = Vec::with_capacity(inputs.len());
    let mut units = Vec::with_capacity(class_count);
    let mut origins = Vec::with_capacity(class_count);
    let mut errors = Vec::new();
    let mut diagnostics = Vec::new();
    // Early errors suppress subsequent diagnostics at the same position.
    let mut reported_positions = crate::hash::HashSet::default();
    let attribute_after_error = binary.stop.allows(Phase::Attr, true);
    let mut recoverable = attribute_after_error;
    let mut semantic_errors = 0;
    // Suppress javac's `Check` errors when a file has syntax errors.
    let mut checked = vec![];
    let mut attr_checks = crate::hash::HashSet::default();
    let mut void_parameters = crate::hash::HashMap::default();
    // javac's Check.Validator reports these while attributing the declaration.
    let mut validator_errors = crate::hash::HashSet::default();
    let mut syntax_errors = false;
    // Report javac Enter errors only when all files are free of syntax errors.
    let mut enter_errors = vec![];
    let mut hidden_classes = false;
    let has_lexical_errors = sources.iter().any(|s| !s.lexical_errors.is_empty());
    let mut recover_lexical = recoverable;

    let index_local = |class: &Class, members| libraries.index_local_parents(class, members);
    let mut source_checks = Vec::with_capacity(sources.len());
    let mut syntax_failed = false;
    let mut syntax_positions = crate::hash::HashSet::default();
    let mut grouped_names = vec![];
    // Packages with a `package-info.java` file and whether it contains annotations.
    let mut printable = Vec::new();
    let mut package_infos = crate::hash::HashMap::default();
    let package_info_always = libraries.package_info_always;
    let mut enter_warnings = vec![];
    let mut deferred_bodies: Vec<Vec<syntax::DeferredBody>> = Vec::new();
    let mut file_units = Vec::new();
    if defer {
        deferred_bodies.resize_with(sources.len(), Vec::new);
        file_units.resize(sources.len(), 0..0);
        restart::defer();
    }
    console::phase("hierarchy");
    let parse_start = std::time::Instant::now();
    for (i, source) in sources.into_iter().enumerate() {
        parsing.set(i);
        source_checks.push(syntax::SourceChecks {
            coverage_sites: binary.debug.coverage.then(Default::default),
            ..Default::default()
        });
        warnings.push(lint::SourceWarnings::new(
            lint.enabled(lint::Category::Rawtypes, false),
            lint.enabled(lint::Category::Serial, false),
            compiler_release,
            libraries.lint_identity,
        ));
        let path = &inputs[i];
        for (anchor, offset, issue) in &source.lexical_errors {
            syntax_errors = true;
            syntax_positions.insert((i, *offset));
            recover_lexical &= matches!(issue, diagnostics::LexicalError::IllegalDot);
            let (_, _, mut message) = located(i, *offset, issue.message(draw_diagnostics));
            if track_keys && !draw_diagnostics {
                message = message.with_raw(&issue.message(true));
            }
            diagnostics.push((i, *anchor, message));
        }
        let unnamed = !source.unnamed_sites.is_empty();
        let mut reported = crate::hash::HashSet::default();
        let lexical: Vec<_> = source.lexical_errors.iter().map(|e| e.1).collect();
        let package_info = path.file_name() == Some(std::ffi::OsStr::new("package-info.java"));
        let package = package_info.then(|| source.package_name()).flatten();
        let other_module = if release >= 9
            && let Some(start) = source.package_offset()
            && let Some((name, _)) = source.package_name()
        {
            let modules = binary.system_modules()?;
            modules
                .package_in_other_module(&name.replace('.', "/"))
                .map(|owner| (start, owner.to_owned()))
        } else {
            None
        };
        let parsed = source
            .parse(
                &lookup,
                &index_local,
                qualified_parents,
                &mut source_checks[i],
                draw_diagnostics,
                &mut warnings[i],
                preludes[i].take(),
                |offset, anchor, issue, member_enter| {
                    // Like javac's `Log.shouldReport`, emit one error per position.
                    if lexical.contains(&offset) || !reported.insert(offset) {
                        return;
                    }
                    reported_positions.insert((i, offset));
                    recoverable &= issue.recoverable();
                    if issue.syntax() {
                        syntax_errors = true;
                        syntax_positions.insert((i, offset));
                    }
                    if let diagnostics::DeclarationError::VoidParameter(declaration) = issue {
                        void_parameters.insert((i, anchor), declaration);
                    }
                    // javac's `Check.Validator` runs while attributing the declaration.
                    if issue.validator() {
                        validator_errors.insert((i, anchor));
                    }
                    if issue.semantic() {
                        let after_parse = attribute_after_error && issue.annotation_member_check()
                            || matches!(issue, diagnostics::DeclarationError::VoidParameter(_))
                                && binary.stop.allows(Phase::Process, true);
                        checked.push((diagnostics.len(), after_parse));
                        if !member_enter {
                            attr_checks.insert((i, anchor));
                        }
                    }
                    let (_, _, mut message) = located(i, offset, issue.message(draw_diagnostics));
                    if track_keys && !draw_diagnostics {
                        message = message.with_raw(&issue.message(true));
                    }
                    diagnostics.push((i, anchor, message));
                },
            )
            .map(|mut group| {
                let info = group.iter().position(|c| c.name.ends_with("package-info"));
                if let Some((name, offset)) = package.clone() {
                    if let Some(annotated) = package_infos.get_mut(&name) {
                        let message = if draw_diagnostics {
                            format!("compiler.warn.pkg-info.already.seen: {name}")
                        } else {
                            format!("warning: a package-info.java file has already been seen for package {name}")
                        };
                        enter_warnings.push(located(i, offset, message).2.text);
                        // Like javac's `Annotate`, allow only one set of annotations per package.
                        if let Some(index) = info
                            && std::mem::replace(annotated, true)
                        {
                            let offset = group[index].annotations[0].offset.unwrap_or(0);
                            let message = if draw_diagnostics {
                                format!("compiler.err.already.annotated: kindname.package, {name}")
                            } else {
                                format!("package {name} has already been annotated")
                            };
                            enter_errors.push(located(i, offset, message));
                            group.remove(index);
                        }
                    } else {
                        package_infos.insert(name, info.is_some());
                    }
                }
                if !package_info
                    && let Some(index) = group.iter().position(|c| c.name.ends_with("package-info"))
                {
                    let offset = group[index].annotations[0].offset.unwrap_or(0);
                    let message = if draw_diagnostics {
                        "compiler.err.pkg.annotations.sb.in.package-info.java"
                    } else {
                        "package annotations should be in file package-info.java"
                    };
                    enter_errors.push(located(i, offset, message.into()));
                    group.remove(index);
                }
                // Like javac's `-Xpkginfo:always`, emit package-info.class even without
                // annotations.
                if package_info_always
                    && info.is_none()
                    && let Some((name, _)) = &package
                {
                    let package = format!("{}/", name.replace('.', "/"));
                    group.push(syntax::Class::package_info(&package, vec![], Default::default()));
                }
                if let Some((offset, owner)) = &other_module {
                    let message = if draw_diagnostics {
                        format!("compiler.err.package.in.other.module: {owner}")
                    } else {
                        format!("package exists in another module: {owner}")
                    };
                    enter_errors.push(located(i, *offset, message));
                    // javac enters the classes in the unnamed module's package, which the
                    // module's own package hides from every lookup.
                    hidden_classes |= !group.is_empty();
                    group.clear();
                }
                for class in &group {
                    duplicate_names |= class.local.as_ref().is_some_and(|local| local.is_duplicate());
                    if let Some((offset, message)) = class_names::public_filename_error(path, class, draw_diagnostics) {
                        enter_errors.push(located(i, offset, message));
                    }
                }
                group
            });
        let deferred_here = !source_checks[i].deferred_bodies.is_empty();
        if deferred_here {
            deferred_bodies[i] = std::mem::take(&mut source_checks[i].deferred_bodies);
        }
        let checks = &mut source_checks[i];
        let vars = &mut checks.unnamed_variables;
        if binary.source_level >= 22 {
            vars.clear();
        }
        vars.sort_unstable();
        vars.dedup();
        let preview_class = unnamed && compiler_release < 25;
        let uses_preview = preview_class || !vars.is_empty() || !checks.string_templates.is_empty();
        if uses_preview {
            lint.preview_features(
                path,
                binary.preview,
                draw_diagnostics,
                [
                    if preview_class {
                        &source.unnamed_sites
                    } else {
                        &[]
                    },
                    if binary.preview { vars } else { &[] },
                    &checks.string_templates,
                ],
                |pos, msg| located(i, pos, msg),
                &mut diagnostics,
            );
        }
        if unnamed {
            if compiler_release >= 25 && release < 25 {
                syntax_errors = true;
                syntax_positions.insert((i, source.unnamed_sites[0]));
                let feature =
                    diagnostics::DeclarationError::Feature("implicit.classes", release, 25);
                diagnostics.push(located(
                    i,
                    source.unnamed_sites[0],
                    feature.message(draw_diagnostics),
                ));
            }
            for &offset in &source.invalid_unnamed_items {
                diagnostics.push(located(
                    i,
                    offset,
                    diagnostics::DeclarationError::ExpectedTopLevel(binary.source_level)
                        .message(draw_diagnostics),
                ));
            }
            if let Some(offset) = source.package_offset() {
                let msg = match (compiler_release >= 25, draw_diagnostics) {
                    (true, true) => {
                        "compiler.err.implicit.class.should.not.have.package.declaration"
                    }
                    (true, false) => "compact source file should not have package declaration",
                    (false, true) => {
                        "compiler.err.unnamed.class.should.not.have.package.declaration"
                    }
                    (false, false) => "unnamed class should not have package declaration",
                };
                diagnostics.push(located(i, offset, msg.into()));
            }
        }
        match parsed {
            Ok(mut group) => {
                if unnamed {
                    let top = group
                        .iter_mut()
                        .find(|c| c.enclosing.is_none() && !c.name.ends_with("package-info"))
                        .unwrap();
                    if preview_class {
                        top.flags |= syntax::SYNTHETIC;
                    }
                    if (binary.preview || release >= 25)
                        && diagnostics.is_empty()
                        && (!lint.werror || lint.preview.warnings.is_empty())
                        && !top.methods.iter().any(syntax::Method::launchable_main)
                    {
                        let msg = match (release >= 25, draw_diagnostics) {
                            (true, true) => "compiler.err.implicit.class.does.not.have.main.method",
                            (true, false) => {
                                "compact source file does not have main method in the form of void main() or void main(String[] args)"
                            }
                            (false, true) => "compiler.err.unnamed.class.does.not.have.main.method",
                            (false, false) => {
                                "unnamed class does not have main method in the form of void main() or void main(String[] args)"
                            }
                        };
                        let pos = if release >= 25 {
                            top.hierarchy_sites.as_ref().unwrap().declaration
                        } else {
                            source.primary_pos(top)
                        };
                        diagnostics.push(located(i, pos, msg.into()));
                    }
                }
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                for class in group.iter_mut().filter(|c| {
                    c.enclosing.is_none()
                        && c.flags & syntax::PUBLIC == 0
                        && classpath::auxiliary_source(&c.name, &file)
                }) {
                    class.auxiliary = Some(path.display().to_string());
                }
                // -XDforcePreview marks class files as if the source used a preview feature.
                let uses_preview = uses_preview || lint.force_preview && binary.preview;
                if uses_preview
                    || binary.debug.coverage
                    || binary.debug.source
                    || binary.debug.lines
                    || !source_checks[i].scoped_bounds.is_empty()
                    || !source_checks[i].erroneous_formals.is_empty()
                    || !source_checks[i].type_applications.is_empty()
                    || !source_checks[i].name_parens.is_empty()
                    || !source_checks[i].call_arguments.is_empty()
                    || !source_checks[i].grouped_arguments.is_empty()
                    || !source_checks[i].repeated_groups.is_empty()
                    || deferred_here
                    || source_checks[i]
                        .annotations
                        .iter()
                        .any(|a| a.in_body && !a.arguments.is_empty())
                {
                    let source = std::rc::Rc::new(syntax::unicode::SourceInfo {
                        scoped_bounds: std::mem::take(&mut source_checks[i].scoped_bounds),
                        erroneous_formals: std::mem::take(&mut source_checks[i].erroneous_formals),
                        invalid_repeated_annotations: Default::default(),
                        local_annotation_values: Default::default(),
                        preview: uses_preview,
                        coverage: source_checks[i]
                            .coverage_sites
                            .take()
                            .map(|sites| Box::new(texts[i].coverage(sites, path))),
                        type_applications: std::mem::take(&mut source_checks[i].type_applications),
                        name_parens: std::mem::take(&mut source_checks[i].name_parens),
                        call_arguments: std::mem::take(&mut source_checks[i].call_arguments),
                        grouped_arguments: std::mem::take(&mut source_checks[i].grouped_arguments),
                        file: binary.debug.source.then(|| {
                            path.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned()
                        }),
                        starts: std::mem::take(&mut line_starts[i]),
                        bodies: Default::default(),
                    });
                    if !source.name_parens.is_empty() {
                        grouped_names.push((i, source.clone()));
                    }
                    for class in &mut group {
                        class.source = Some(source.clone());
                    }
                }
                origins.extend(std::iter::repeat_n(i, group.len()));
                if defer {
                    file_units[i] = units.len()..units.len() + group.len();
                }
                units.extend(group);
            }
            Err(syntax::ParseFailure::Reported) => syntax_failed = true,
            Err(syntax::ParseFailure::Message(err)) => {
                errors.push(format!("{}: {err}", path.display()))
            }
        }
        if binary.source_output.is_some() {
            printable.push(source);
        }
    }
    syntax::release_token_pages();
    if env::var_os("RAVAC_JOBS_STATS").is_some() {
        let methods = units.iter().map(|c| c.methods.len()).sum::<usize>();
        let deferred: usize = deferred_bodies.iter().map(Vec::len).sum();
        eprintln!(
            "ravac-jobs: parse {:.0} ms, {deferred} of {methods} method bodies deferred",
            parse_start.elapsed().as_secs_f64() * 1e3
        );
    }
    console::phase("parse");
    let rejected = if duplicates.is_empty() && duplicate_names {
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
    let mut parse_werror = false;
    let mut after_parse_werror = vec![];
    if release < 14 {
        let before_parse = lint.warning_count;
        for (file, checks) in source_checks.iter_mut().enumerate() {
            checks.parse_warnings.sort_by_key(|w| w.0);
            checks.parse_warnings.dedup_by_key(|w| w.0);
            for &(offset, warning) in &checks.parse_warnings {
                lint.enter_warning(
                    located(file, offset, warning.message(draw_diagnostics).into())
                        .2
                        .text,
                );
            }
            if !checks
                .enter_issues
                .iter()
                .any(|issue| issue.yield_warning())
            {
                continue;
            }
            for issue in
                syntax::missing::in_order(&checks.enter_issues, syntax::missing::Phase::Declaration)
            {
                if issue.yield_warning() {
                    enter_warnings.push(
                        located(
                            file,
                            issue.offset,
                            lint::ParseWarning::YieldReference
                                .message(draw_diagnostics)
                                .into(),
                        )
                        .2
                        .text,
                    );
                }
            }
            checks.enter_issues.retain(|issue| {
                if issue.yield_warning() && issue.phase == syntax::missing::Phase::Body {
                    warnings[file].events.push(lint::Warning {
                        offset: issue.offset,
                        kind: lint::WarningKind::YieldReference,
                    });
                }
                !issue.yield_warning()
            });
        }
        parse_werror = lint.werror
            && lint.warning_count > before_parse
            && diagnostics.is_empty()
            && errors.is_empty();
    }
    if has_lexical_errors && !recover_lexical {
        if binary.discovering() {
            return Ok(Outcome::Restart(Reason::Sources));
        }
        diagnostics.sort_by_key(|(file, offset, _)| (*file, *offset));
        return Ok(Outcome::Done(print_diagnostics(&diagnostics, &[], &[], lint)));
    }
    if syntax_errors || syntax_failed {
        let mut after_parse = vec![];
        for (index, report) in checked.into_iter().rev() {
            let diagnostic = diagnostics.remove(index);
            if report {
                after_parse.push(diagnostic);
            }
        }
        if has_lexical_errors {
            diagnostics.sort_by_key(|(file, offset, _)| (*file, *offset));
        }
        diagnostics.extend(after_parse.into_iter().rev());
    } else {
        if !parse_werror || binary.stop.allows(Phase::Attr, true) {
            let parse_count = lint.preview.warnings.len();
            for warning in enter_warnings {
                lint.enter_warning(warning);
            }
            if parse_werror {
                after_parse_werror = lint.preview.warnings.split_off(parse_count);
            }
        }
        semantic_errors = checked.len();
    }
    let type_enter_count = if semantic_errors == diagnostics.len() && !enter_errors.is_empty() {
        reported_positions.extend(
            enter_errors
                .iter()
                .map(|(file, offset, _)| (*file, *offset)),
        );
        semantic_errors += enter_errors.len();
        let count = enter_errors.len();
        diagnostics.splice(0..0, enter_errors);
        count
    } else {
        0
    };
    // javac continues attribution after non-syntax errors but skips flow analysis.
    recoverable |= semantic_errors > 0
        && semantic_errors == diagnostics.len()
        && binary.stop.attributes_after_error();
    let enter_issues = (diagnostics.is_empty() || recoverable)
        && source_checks.iter().any(|c| !c.enter_issues.is_empty());
    let missing_types = enter_issues
        && source_checks
            .iter()
            .any(|c| c.enter_issues.iter().any(|i| i.unresolved()));
    // Like javac, stop before Enter after syntax errors unless the stop policy overrides this.
    if (!errors.is_empty() || syntax_failed || syntax_errors && !recoverable) && !missing_types {
        if !diagnostics.is_empty() && !binary.discovering() {
            return Ok(Outcome::Done(print_diagnostics(&diagnostics, &errors, &[], lint)));
        }
        if errors.len() > lint.error_limit.0 {
            return Ok(Outcome::Done(print_diagnostics(&[], &errors, &[], lint)));
        }
        if !console::raw() {
            for message in &errors[..errors.len().saturating_sub(1)] {
                diagnosticln!("{}", console::ravac_error(message));
            }
            return Err(errors.last().cloned().unwrap_or_default());
        }
        return Err(errors.join("\n"));
    }
    let annotations = module
        .filter(|m| m.unit.declaration.annotated || m.unit.declaration.has_imports)
        .map(|m| {
            m.unit
                .annotations(&lookup, release, &names, draw_diagnostics)
        })
        .transpose()?;
    if binary.discovering() {
        return Ok(Outcome::Restart(Reason::Sources));
    }
    if lint.werror
        && !lint.preview.warnings.is_empty()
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
        if !parse_werror || !binary.stop.allows(Phase::Attr, true) {
            return Ok(Outcome::Done(print_diagnostics(&diagnostics, &[], &[], lint)));
        }
    }
    if !rejected.is_empty() {
        // Parsing errors have already been reported. Enter sees only the first declaration of each
        // name.
        (lint.preview, lint.warning_count) = initial_lint;
        return compile_sources(
            inputs,
            texts,
            binary,
            dest,
            emit_count,
            draw_diagnostics,
            lint,
            qualified_parents,
            &rejected,
            module,
            defer_allowed,
        );
    }
    libraries.free_headers = parallel::jobs(inputs.len().min(emit_count)) <= 1;
    let mut classes = libraries.bind(&units)?;
    if !lint.quiet || lint.expected.active() {
        classes.resolution_notes = binary.verbose_resolution.notes(draw_diagnostics);
    }
    let mut name_errors = vec![];
    let mut member_errors = crate::hash::HashMap::<_, Vec<_>>::default();
    for duplicate in duplicates {
        let error = located(
            duplicate.file,
            duplicate.offset,
            class_names::message(&duplicate.issue, &classes, draw_diagnostics)?,
        );
        if let class_names::Collision::Defined(name) = &duplicate.issue
            && let previous = classes.get(name)?
            && previous.local.is_some()
        {
            member_errors
                .entry(classes.nest_host(previous)?.name.clone())
                .or_default()
                .push(error);
        } else {
            name_errors.push(error);
        }
    }
    for (class, &file) in units.iter().zip(&origins) {
        if let Some((other, local)) = class_names::enclosing_conflict(class, &classes)
            && let Some(site) = &class.hierarchy_sites
        {
            reported_positions.insert((file, site.declaration));
            let entry = located(
                file,
                site.declaration,
                class_names::defined(other, &classes, draw_diagnostics)?,
            );
            if local {
                member_errors
                    .entry(classes.nest_host(class)?.name.clone())
                    .or_default()
                    .push(entry);
            } else {
                name_errors.push(entry);
            }
        }
    }
    // javac completes members when Enter constructs the diagnostic for a name clash.
    let first_name_error = name_errors.iter().map(|(file, pos, _)| (*file, *pos)).min();
    let mut type_errors = Vec::new();
    for (file, checks) in source_checks.iter_mut().enumerate() {
        for (offset, issue, local_owner) in checks.member_type_errors.drain(..) {
            if !reported_positions.insert((file, offset)) {
                continue;
            }
            let entry = located(file, offset, issue.message(draw_diagnostics));
            if let Some(owner) = local_owner {
                let host = classes.nest_host(classes.get(&owner)?)?;
                member_errors
                    .entry(host.name.clone())
                    .or_default()
                    .push(entry);
            } else if first_name_error.is_some_and(|first| first < (file, offset)) {
                name_errors.push(entry);
            } else {
                type_errors.push(entry);
            }
        }
    }
    if binary.compiler_level >= 25 {
        type_errors.append(&mut name_errors);
    }
    if !type_errors.is_empty() || !name_errors.is_empty() {
        recoverable |= diagnostics.is_empty() && binary.stop.attributes_after_error();
        if !type_errors.is_empty() {
            let end = type_enter_count + type_errors.len();
            diagnostics.splice(type_enter_count..type_enter_count, type_errors);
            diagnostics[..end].sort_by_key(|(file, offset, _)| (*file, *offset));
        }
        name_errors.sort_by_key(|(file, offset, _)| (*file, *offset));
        diagnostics.append(&mut name_errors);
    }
    let emit_descriptor =
        binary.source_output.is_none() && module.is_some_and(|m| m.emit_descriptor);
    let module_constants = module.is_some_and(|m| m.unit.declaration.annotated);
    if module_constants {
        compile::resolve_constants(&units, &classes)?;
    }
    let exports = module.map(|m| m.unit.declaration.exports.as_slice());
    let module = module
        .map(|module| {
            let own = units.iter().map(|c| c.name.as_str()).collect();
            module.check(
                annotations,
                &classes,
                own,
                dest,
                binary.system_modules()?,
                lint,
                draw_diagnostics,
            )
        })
        .transpose()?;
    let module_report = module.as_ref().map(|m| &m.report);
    if draw_diagnostics || track_keys {
        classes.diagnostic_sources.extend(
            units
                .iter()
                .zip(&origins)
                .map(|(c, &file)| (c.name.as_str(), &texts[file])),
        );
    }
    for checks in &mut source_checks {
        syntax::missing::resolve_access(&mut checks.enter_issues, &classes)?;
    }
    let enter_issues = enter_issues && source_checks.iter().any(|c| !c.enter_issues.is_empty());
    let mut header_errors = Vec::new();
    // With missing types, javac reports duplicates among the member signatures in MemberEnter.
    let mut member_duplicates = Vec::new();
    {
        let start = diagnostics.len();
        // javac's MemberEnter reports them in member order with the other member errors.
        let merged = missing_types || enter_issues && start == 0;
        let mut duplicates = crate::hash::HashMap::default();
        for (owner, &file) in units.iter().zip(&origins) {
            let checked = compile::check_duplicate_methods(
                &classes,
                owner,
                draw_diagnostics,
                |offset, kind, message| {
                    duplicates.insert((owner.name.as_str(), offset), kind);
                    // Attr enters the members of a local class with its body.
                    let local = owner.local.is_some() || owner.anonymous.is_some();
                    if !local && !reported_positions.contains(&(file, offset)) {
                        let error = located(file, offset, message);
                        if merged {
                            member_duplicates.push(error);
                        } else {
                            diagnostics.push(error);
                        }
                    }
                },
            );
            if !missing_types {
                checked?;
            }
        }
        classes.duplicate_methods = duplicates;
        if start == 0
            && (!diagnostics.is_empty() || !missing_types && !member_duplicates.is_empty())
        {
            recoverable = true;
        }
    }
    let mut invalid_header = false;
    let mut report = |file, offset, msg| {
        invalid_header = true;
        if !reported_positions.contains(&(file, offset)) {
            diagnostics.push(located(file, offset, msg));
        }
    };
    let mut missing_supers = vec![];
    let mut final_supers = vec![];
    let mut local_supers = vec![];
    compile::check_inheritance(
        &units,
        &origins,
        &classes,
        draw_diagnostics,
        missing_types,
        &mut missing_supers,
        &mut final_supers,
        &mut local_supers,
        &mut report,
    )?;
    recoverable &= !invalid_header && errors.is_empty();
    if !final_supers.is_empty() && diagnostics.is_empty() && errors.is_empty() {
        recoverable = true;
    }
    for (file, offset, msg) in final_supers {
        if reported_positions.insert((file, offset)) {
            diagnostics.push(located(file, offset, msg));
        }
    }
    if !missing_supers.is_empty() {
        recoverable |= diagnostics.is_empty() && errors.is_empty();
        for (file, offset, kind) in missing_supers {
            let raw = kind.raw_message(&classes);
            let msg = if draw_diagnostics {
                raw.clone()
            } else {
                kind.plain_message(&classes)
            };
            let mut entry = located(file, offset, msg);
            if track_keys {
                entry.2 = entry.2.with_raw(&raw);
            }
            diagnostics.push(entry);
        }
    }
    let mut import_errors = Vec::new();
    let mut body_issues = 0..0;
    let mut body_anchored = false;
    // Signature errors of local class members by position, with the class body where javac's
    // MemberEnter reports them.
    let member_enter = std::cell::RefCell::new(crate::hash::HashMap::default());
    syntax::imports::check(&source_checks, &classes, draw_diagnostics, |f, p, m| {
        import_errors.push(located(f, p, m))
    })?;
    // javac reports Enter and MemberEnter errors first, then Annotate (including missing annotation
    // names), then Attr.
    let mut annotated = vec![crate::hash::HashSet::default(); source_checks.len()];
    let mut annotations_checked = false;
    let mut annotation_validation = annotation::Validation::default();
    let mut bad_classes = crate::hash::HashSet::default();
    let invalid_bounds = |classes: &classpath::Classes<'_>| {
        let mut bound_errors = vec![];
        for (file, checks) in source_checks.iter().enumerate() {
            for (offset, bound) in &checks.invalid_bounds {
                let msg = bound.diagnostic(classes, draw_diagnostics);
                bound_errors.push(located(file, *offset, msg));
            }
        }
        bound_errors
    };
    let entered = diagnostics.is_empty() || recoverable;
    if let Some((file, offset)) = compile::object_completion_site(&units, &origins, &classes)? {
        let name = if draw_diagnostics {
            "java.lang.Object"
        } else {
            "Object"
        };
        diagnostics.push(located(
            file,
            offset,
            diagnostics::completion_failure(name, draw_diagnostics),
        ));
    }
    if enter_issues {
        if entered {
            use syntax::missing::Phase;
            let import_slots = std::cell::RefCell::new(vec![0; source_checks.len()]);
            let file_order = syntax::missing::file_completion_order(&source_checks);
            let file_segments = syntax::missing::file_completion_segments(&source_checks);
            let anchored = std::cell::Cell::new(false);
            let mut phases = |diagnostics: &mut Vec<_>, phase| -> Result<()> {
                let order: Vec<(usize, usize, usize)> = if phase == Phase::Declaration {
                    file_segments.clone()
                } else {
                    (0..source_checks.len())
                        .map(|f| (f, 0, usize::MAX))
                        .collect()
                };
                let mut slots = vec![None; source_checks.len()];
                for (index, &(file, start, end)) in order.iter().enumerate() {
                    let checks = &source_checks[file];
                    let mut slot = slots[file];
                    let last = !order[index + 1..].iter().any(|&(f, ..)| f == file);
                    let begin = diagnostics.len();
                    let mut file_anchored = false;
                    for issue in syntax::missing::in_completion_order(checks, phase)
                        .into_iter()
                        .filter(|issue| (start..end).contains(&issue.offset))
                    {
                        if slot.is_none() && !issue.in_first_class() {
                            slot = Some(diagnostics.len());
                        }
                        if syntax_positions.contains(&(file, issue.offset)) {
                            continue;
                        }
                        if issue
                            .bad_class()
                            .is_some_and(|name| !bad_classes.insert(name.to_owned()))
                        {
                            continue;
                        }
                        if let Some(message) =
                            issue.keyed_diagnostic(&classes, draw_diagnostics, track_keys)?
                        {
                            let mut entry = located(file, issue.offset, message.text);
                            if let Some(anchor) = issue.anchor.filter(|_| phase == Phase::Body) {
                                entry.1 = anchor;
                                anchored.set(true);
                                file_anchored = true;
                            } else if let Some(open) = issue.member_enter {
                                member_enter.borrow_mut().insert((file, issue.offset), open);
                            }
                            entry.2.key = message.key;
                            diagnostics.push(entry);
                        }
                    }
                    if file_anchored {
                        diagnostics[begin..].sort_by_key(|entry| entry.1);
                    }
                    // Static imports can complete later classes of the file before the check.
                    let static_import = checks
                        .imports
                        .iter()
                        .any(|(_, c)| matches!(c, syntax::imports::Check::Static { .. }));
                    slots[file] = slot;
                    if phase == Phase::Declaration && last {
                        import_slots.borrow_mut()[file] =
                            slot.filter(|_| !static_import).unwrap_or(diagnostics.len());
                    }
                }
                Ok(())
            };
            phases(&mut diagnostics, Phase::Enter)?;
            let before_declarations = diagnostics.len();
            phases(&mut diagnostics, Phase::Declaration)?;
            for error in member_duplicates.drain(..) {
                let at = diagnostics[before_declarations..]
                    .iter()
                    .position(|(file, offset, _)| (*file, *offset) > (error.0, error.1))
                    .map_or(diagnostics.len(), |i| before_declarations + i);
                for slot in import_slots.borrow_mut().iter_mut().filter(|s| **s > at) {
                    *slot += 1;
                }
                diagnostics.insert(at, error);
            }
            let declaration_errors = diagnostics.len() - before_declarations;
            if missing_types {
                lint.preview.leading_errors = diagnostics.len();
            }
            // An incorrect receiver type allows attribution to continue, as with other semantic
            // errors.
            if !missing_types {
                recoverable |= binary.stop.attributes_after_error();
            }
            if !module_constants {
                compile::resolve_constants(&units, &classes)?;
            }
            let import_count = import_errors.len();
            recoverable |= diagnostics.is_empty() && errors.is_empty() && import_count > 0;
            // javac checks a file's imports once its first class is complete.
            let mut imports = std::mem::take(&mut import_errors);
            let slots = import_slots.take();
            for &file in file_order.iter().rev() {
                let slot = slots[file];
                // javac checks the imports of files without classes after all classes.
                let classless = units
                    .iter()
                    .zip(&origins)
                    .all(|(unit, &origin)| origin != file || unit.name.ends_with("package-info"));
                if classless {
                    continue;
                }
                let (own, rest) = imports.into_iter().partition(|e| e.0 == file);
                imports = rest;
                diagnostics.splice(slot..slot, own);
            }
            diagnostics.append(&mut imports);
            let before = diagnostics.len();
            annotation::attribute(
                &source_checks,
                &units,
                &origins,
                &classes,
                draw_diagnostics,
                false,
                &mut annotated,
                |file, offset, symbol| warnings[file].reflective_preview(offset, symbol),
                |file, offset, msg| diagnostics.push(located(file, offset, msg)),
            )?;
            let mut annotation_errors = diagnostics.len() - before;
            let start = diagnostics.len();
            recoverable |= missing_types
                && diagnostics.len() == declaration_errors + import_count + annotation_errors
                && errors.is_empty()
                && !source_checks
                    .iter()
                    .any(|checks| checks.enter_issues.iter().any(|i| i.blocks_attribution()));
            phases(&mut diagnostics, Phase::Body)?;
            body_issues = start..diagnostics.len();
            body_anchored = anchored.get();
            for (file, offset, _) in &diagnostics[body_issues.clone()] {
                let events = &mut warnings[*file].events;
                if let Some(i) = events.iter().position(|w| {
                    w.offset == *offset && matches!(w.kind, lint::WarningKind::YieldReference)
                }) {
                    events.remove(i);
                    lint.enter_warning(
                        located(
                            *file,
                            *offset,
                            lint::ParseWarning::YieldReference
                                .message(draw_diagnostics)
                                .into(),
                        )
                        .2
                        .text,
                    );
                }
            }
            let before = diagnostics.len();
            let local_anchors = annotation::attribute(
                &source_checks,
                &units,
                &origins,
                &classes,
                draw_diagnostics,
                true,
                &mut annotated,
                |file, offset, symbol| warnings[file].reflective_preview(offset, symbol),
                |file, offset, msg| diagnostics.push(located(file, offset, msg)),
            )?;
            annotation_errors += diagnostics.len() - before;
            // javac attributes annotations in bodies with their statements.
            if body_issues.end == before && diagnostics.len() > before {
                anchor_body_annotations(&mut diagnostics[before..], local_anchors);
                body_issues.end = diagnostics.len();
                body_anchored = true;
            }
            let before = diagnostics.len();
            annotation_validation = annotation::check(
                &source_checks,
                &units,
                &origins,
                &classes,
                draw_diagnostics,
                &mut annotated,
                |file, offset, msg| diagnostics.push(located(file, offset, msg)),
            )?;
            annotation_errors += diagnostics.len() - before;
            annotations_checked = true;
            // Like javac, annotation errors leave attribution of the bodies to go on.
            classes.annotation_errors |= annotation_errors > 0;
            recoverable &= !annotation_validation.stops;
        }
        if missing_types {
            if !recoverable && !binary.policy.is_some_and(|p| p.attributes_after_error()) {
                diagnostics.append(&mut import_errors);
                if entered
                    && binary.policy.is_none()
                    && binary.stop.attributes_after_error()
                    && !member_errors.is_empty()
                {
                    diagnostics.extend(member_errors.into_values().flatten());
                    diagnostics[body_issues.start..].sort_by_key(|(file, pos, _)| (*file, *pos));
                }
                if entered && !syntax_errors && binary.stop.attributes_after_error() {
                    diagnostics.extend(invalid_bounds(&classes));
                }
                let module_errors = module_report.map_or(&[][..], |r| &r.errors);
                let status = print_diagnostics(&diagnostics, module_errors, &[], lint);
                classes.report_annotation_members(draw_diagnostics, lint);
                classes.report_unknown_targets(
                    0,
                    &source_checks,
                    &units,
                    &origins,
                    draw_diagnostics,
                    lint,
                )?;
                return Ok(Outcome::Done(status));
            }
            if binary.policy.is_some_and(|p| p.attributes_after_error()) {
                recoverable = true;
            }
            classes.recover_missing = true;
        }
    }
    // javac's error types for members declared with an invalid or inaccessible type.
    if hidden_classes || source_checks.iter().any(|c| c.erroneous_declarations) {
        classes.recover_missing = true;
    }
    if diagnostics.is_empty() && errors.is_empty() && !import_errors.is_empty() {
        recoverable = true;
    }
    diagnostics.append(&mut import_errors);
    // With deferred bodies, validate declaration annotations while the children compile.
    let late_annotations = defer && !annotations_checked;
    if !annotations_checked {
        if !module_constants {
            compile::resolve_constants(&units, &classes)?;
        }
        let before = diagnostics.len();
        for body in [late_annotations, true] {
            let start = diagnostics.len();
            let local_anchors = annotation::attribute(
                &source_checks,
                &units,
                &origins,
                &classes,
                draw_diagnostics,
                body,
                &mut annotated,
                |file, offset, symbol| warnings[file].reflective_preview(offset, symbol),
                |file, offset, msg| diagnostics.push(located(file, offset, msg)),
            )?;
            if body && body_issues.is_empty() && diagnostics.len() > start {
                anchor_body_annotations(&mut diagnostics[start..], local_anchors);
                body_issues = start..diagnostics.len();
                body_anchored = true;
            }
        }
        if !late_annotations {
            annotation_validation = annotation::check(
                &source_checks,
                &units,
                &origins,
                &classes,
                draw_diagnostics,
                &mut annotated,
                |file, offset, msg| diagnostics.push(located(file, offset, msg)),
            )?;
        }
        classes.annotation_errors |= diagnostics.len() != before;
        // Signature validation errors (javac's `Check`) allow attribution to continue.
        if before == 0 && diagnostics.len() > before {
            recoverable = binary.stop.attributes_after_error();
        }
        recoverable &= !annotation_validation.stops;
        // javac's Annotate runs before the declaration checks of Attr.
        if let Some(first) = diagnostics[..before]
            .iter()
            .position(|(file, pos, _)| attr_checks.contains(&(*file, *pos)))
        {
            let added = diagnostics.len() - before;
            diagnostics[first..].rotate_right(added);
        }
    }
    let before_target_warnings = lint.warning_count;
    let checked_targets = classes.report_unknown_targets(
        0,
        &source_checks,
        &units,
        &origins,
        draw_diagnostics,
        lint,
    )?;
    let target_warnings = lint.warning_count != before_target_warnings;
    let entered_issues = diagnostics.len();
    classes.entered_with_errors = entered_issues > body_issues.len();
    let mut report = |file, offset, msg| diagnostics.push(located(file, offset, msg));
    let mut bound_errors = invalid_bounds(&classes);
    for (file, checks) in source_checks.iter().enumerate() {
        for (span, bounds, package) in &checks.intersections {
            if let Some(msg) =
                compile::bound_conflict(span.start, &classes, bounds, package, draw_diagnostics)?
            {
                bound_errors.push(located(file, span.start, msg));
            }
            warnings[file]
                .events
                .append(&mut classes.warnings.borrow_mut());
            compile::check_interface_bounds(&classes, bounds, draw_diagnostics, |msg| {
                let (_, _, message) = located(file, span.start, msg);
                bound_errors.push((file, span.end, message));
            })?;
        }
    }
    if !binary.discovering() {
        annotation::check_containers(&units, &classes, draw_diagnostics, |unit, offset, msg| {
            report(origins[unit], offset, msg)
        })?;
        let mut clashes = vec![];
        annotation::check_element_clashes(
            &units,
            &classes,
            draw_diagnostics,
            |unit, offset, msg| clashes.push(located(origins[unit], offset, msg)),
        )?;
        let mut cycles = vec![];
        annotation::check_cycles(&units, &classes, |unit, offset, name| {
            let message = if draw_diagnostics {
                format!("compiler.err.cyclic.annotation.element: {name}")
            } else {
                format!("cyclic annotation element type {name}")
            };
            cycles.push(located(origins[unit], offset, message));
        })?;
        // javac's Attr checks an element's clashes with its other declaration checks.
        for clash in clashes {
            let at = diagnostics
                .iter()
                .position(|(file, pos, _)| {
                    attr_checks.contains(&(*file, *pos)) && (*file, *pos) > (clash.0, clash.1)
                })
                .unwrap_or(diagnostics.len());
            diagnostics.insert(at, clash);
        }
        diagnostics.append(&mut cycles);
    }
    if binary.discovering() {
        return Ok(Outcome::Restart(Reason::Sources));
    }
    if !diagnostics.is_empty() && (!recoverable || diagnostics.len() != entered_issues) {
        // Without attribution, still report the supertypes of local and anonymous classes.
        for (file, offset, msg) in local_supers {
            if !reported_positions.contains(&(file, offset)) {
                diagnostics.push(located(file, offset, msg));
            }
        }
        let report = lint.report(
            &mut warnings,
            inputs,
            texts,
            &classes,
            draw_diagnostics,
            false,
            None,
        );
        return Ok(Outcome::Done(print_diagnostics(
            &diagnostics,
            &errors,
            &report.warnings,
            lint,
        )));
    }
    if !missing_types {
        for (file, checks) in source_checks.iter().enumerate() {
            compile::check_header_types(
                &checks.header_types,
                &classes,
                draw_diagnostics,
                |group, offset, msg| {
                    header_errors.push((group, located(file, offset, msg)));
                },
            );
        }
    }
    // Attribute local and anonymous classes together with their host class.
    let mut pending = Vec::new();
    let mut kept = Vec::new();
    let mut deferred: Vec<_> = diagnostics.drain(body_issues.clone()).collect();
    let mut insert_at = body_issues.start;
    if !void_parameters.is_empty() || !validator_errors.is_empty() {
        let mut index = 0;
        deferred.extend(diagnostics.extract_if(.., |(file, offset, _)| {
            let parameter = void_parameters.contains_key(&(*file, *offset))
                || validator_errors.contains(&(*file, *offset));
            if parameter && index < body_issues.start {
                insert_at -= 1;
            }
            index += 1;
            parameter
        }));
        deferred.sort_by_key(|(file, offset, _)| (*file, *offset));
    }
    if body_anchored {
        deferred.sort_by_key(|(file, offset, _)| (*file, *offset));
    }
    if !annotation_validation.body_anchors.is_empty() {
        deferred.extend(diagnostics.extract_if(insert_at.., |(file, pos, _)| {
            if let Some(anchor) = annotation_validation.body_anchors.get(&(*file, *pos)) {
                *pos = *anchor;
                true
            } else {
                false
            }
        }));
        deferred.sort_by_key(|(file, pos, _)| (*file, *pos));
    }
    for entry in deferred {
        let (file, offset, _) = entry;
        let owner = units
            .iter()
            .enumerate()
            .filter(|(i, class)| {
                origins[*i] == file
                    && class.anonymous.is_none()
                    && !classes.local_hosts.contains_key(class.name.as_str())
            })
            .filter_map(|(i, class)| {
                let sites = class.hierarchy_sites.as_ref()?;
                (sites.start <= offset && offset <= sites.end).then(|| (sites.end - sites.start, i))
            })
            .min();
        if let Some((_, i)) = owner {
            let declaration = void_parameters
                .get(&(file, offset))
                .map(|&start| (start, false))
                .or_else(|| {
                    let member_enter = member_enter.borrow();
                    member_enter.get(&(file, offset)).map(|&start| (start, true))
                });
            pending.push((i, declaration, entry));
        } else {
            attr_checks.insert((file, offset));
            kept.push(entry);
        }
    }
    diagnostics.splice(insert_at..insert_at, kept);
    let preview_errors = |file, positions: &mut crate::hash::HashSet<_>| {
        let mut errors = classes.preview_errors.take();
        errors.sort_by_key(|(pos, _)| *pos);
        errors
            .into_iter()
            .filter_map(move |(offset, symbol)| {
                positions.insert((file, offset)).then(|| {
                    let message = lint::preview::disabled_message(&symbol, draw_diagnostics);
                    located(file, offset, message)
                })
            })
            .collect::<Vec<_>>()
    };
    let mut body_preview = Vec::new();
    let mut plain_types = crate::hash::HashSet::default();
    for (file, source) in warnings.iter_mut().enumerate() {
        source.annotation_members(&source_checks[file].annotations, &classes);
        source.check_used_types(
            &classes,
            &source_checks[file].annotations,
            !lint.ignore_symbol_file,
            Some(&mut plain_types),
        );
        for error in preview_errors(file, &mut reported_positions) {
            let offset = error.1;
            if source.deferred_type_uses.iter().any(|d| d.contains(offset))
                || !source
                    .top_levels
                    .iter()
                    .any(|(_, span)| span.contains(&offset))
            {
                diagnostics.push(error);
            } else {
                body_preview.push(error);
            }
        }
        source.events.append(&mut classes.warnings.borrow_mut());
        source.resolve_suppressions(&units, &origins, file, &classes);
    }
    let before_attr = diagnostics.len();
    let has_bound_errors = !bound_errors.is_empty();
    diagnostics.append(&mut bound_errors);
    let body_start = diagnostics.len();
    diagnostics.append(&mut body_preview);
    let inner_statics: Vec<_> = source_checks
        .iter_mut()
        .enumerate()
        .filter(|(_, c)| !c.inner_statics.is_empty())
        .map(|(file, c)| (file, std::mem::take(&mut c.inner_statics)))
        .collect();
    compile::check_inner_statics(
        inner_statics,
        &classes,
        draw_diagnostics,
        |file, pos, msg, host| {
            let error = located(file, pos, msg);
            if let Some(host) = host {
                member_errors.entry(host).or_default().push(error);
            } else {
                diagnostics.push(error);
            }
        },
    )?;
    compile::resolve_enum_modifiers(&units, &classes)?;
    let create_schedule = |policy, lint: &lint::Lint| {
        phases::Schedule::new(
            policy,
            binary.stop,
            &units,
            &origins,
            emit_count,
            lint,
            draw_diagnostics,
        )
    };
    let mut schedule = binary
        .policy
        .or_else(|| {
            (binary.source_output.is_some()
                || binary.dump_lambda_deduplication
                || lint.listener_messages.needs_schedule(lint.werror)
                || classes.this_escape.is_some() && lint.werror)
                .then(Default::default)
        })
        .map(|policy| create_schedule(policy, lint));
    let mut unpositioned_files = crate::hash::HashSet::default();
    let mut body_entry =
        |file, anchor, position, message: String, reported: &mut crate::hash::HashSet<_>| {
            if let Some(pos) = position {
                return reported
                    .insert((file, pos))
                    .then(|| located(file, pos, message));
            }
            unpositioned_files.insert(file).then(|| {
                let mut diagnostic =
                    diagnostics::keys::Message::from(if let Some(layout) = &layout {
                        layout.format(None, &message)
                    } else if draw_diagnostics {
                        format!("- {message}")
                    } else {
                        format!("error: {message}")
                    });
                if track_keys && draw_diagnostics {
                    diagnostic = diagnostic.with_raw(&message);
                }
                (file, anchor, diagnostic)
            })
        };
    // javac's default byTodo policy attributes classes in completion order.
    let order = schedule
        .as_ref()
        .map(phases::Schedule::attribute_order)
        .or_else(|| {
            (units.len() > 1).then(|| create_schedule(Default::default(), lint).attribute_order())
        });
    let mut flow_errors = vec![];
    let mut capture_errors = vec![];
    let mut scheduled_flow = vec![];
    let mut resolution_notes = Vec::new();
    let mut flow_ends = crate::hash::HashSet::default();
    let mut escape_hosts = crate::hash::HashSet::default();
    let mut erasure_errors = vec![];
    let mut lower_errors = vec![];
    let mut class_start = diagnostics.len();
    let mut sort_class_diagnostics = false;
    let mut nested_class_errors = false;
    let mut compiled = vec![];
    let mut reported = crate::hash::HashSet::default();
    let files = inputs.len().min(emit_count);
    let parallel = splittable(
        binary,
        duplicates,
        draw_diagnostics,
        track_keys,
        classes.this_escape.is_some(),
    ) && schedule.is_none()
        && pending.is_empty()
        && diagnostics.is_empty()
        && errors.is_empty()
        && member_errors.is_empty()
        && header_errors.is_empty()
        && binary.source_level >= 9
        && classes.resolution_notes.is_none()
        && classes.simple_names.is_none()
        && classes.qualified_parents.is_none()
        && classes.bad_sources.is_empty()
        && parallel_safe(&units, &origins, emit_count);
    // Like javac's `Log.shouldReport`, keep one error per position to suppress cascading errors in
    // an expression.
    let mut flush = |diagnostics: &mut Vec<_>,
                     reported_positions: &mut crate::hash::HashSet<_>,
                     i: usize,
                     before: usize,
                     by_offset: bool| {
        let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut pending).into_iter().partition(
            |(owner, declaration, (_, offset, _))| {
                *owner == i
                    && declaration
                        .filter(|&(_, member_enter)| !(by_offset && member_enter))
                        .map_or(*offset < before, |(start, _)| start <= before)
            },
        );
        pending = rest;
        for (_, _, entry) in due {
            reported_positions.insert((entry.0, entry.1));
            diagnostics.push(entry);
        }
    };
    console::phase("checks");
    let sequence = hosts_first(&units, order.unwrap_or_else(|| (0..units.len()).collect()));
    let group_ends = group_ends(&units, &sequence, &classes);
    let jobs = parallel::jobs(files);
    // Build before fork so children share the tables.
    let mut prepared = (parallel && jobs > 1)
        .then(|| ChildOutputs::new(&units, &origins, &sequence, &classes, dest));
    let mut ends = vec![usize::MAX; if parallel { files } else { 0 }];
    for (position, &i) in sequence.iter().enumerate() {
        if let Some(end) = ends.get_mut(origins[i]) {
            *end = position;
        }
    }
    let mut split = match jobs {
        jobs if prepared.is_some() => parallel::start(jobs, files, ends.clone()),
        _ => parallel::Split::Serial,
    };
    // Like the children, serial compilation encodes classes once their file is complete and clean.
    let mut early = (parallel && matches!(split, parallel::Split::Serial)).then(|| {
        let mut ending = vec![vec![]; sequence.len()];
        for (file, &end) in ends.iter().enumerate() {
            if let Some(ending) = ending.get_mut(end) {
                ending.push(file);
            }
        }
        // With deferred bodies, restart the build if a step needs all classes together.
        let stream = defer
            .then(|| Streaming::start(&units, &origins, &sequence, &classes))
            .flatten();
        EarlyOutputs {
            ending,
            outputs: vec![vec![]; files],
            noisy: vec![false; files],
            last: None,
            stream,
        }
    });
    if defer && matches!(split, parallel::Split::Serial) && early.is_none() {
        return Ok(Outcome::Restart(Reason::Deferred));
    }
    if late_annotations && (split.is_parent() || early.is_some()) {
        // Any diagnostic or state from validation belongs before the bodies. Restart the build.
        let reported = std::cell::Cell::new(false);
        let before = classes.noise();
        annotation::attribute(
            &source_checks,
            &units,
            &origins,
            &classes,
            draw_diagnostics,
            false,
            &mut annotated,
            |_, _, _| reported.set(true),
            |_, _, _| reported.set(true),
        )?;
        let validation = annotation::check(
            &source_checks,
            &units,
            &origins,
            &classes,
            draw_diagnostics,
            &mut annotated,
            |_, _, _| reported.set(true),
        )?;
        if reported.get()
            || validation.stops
            || !validation.body_anchors.is_empty()
            || annotated.iter().any(|offsets| !offsets.is_empty())
            || before != classes.noise()
        {
            split.abort();
            return Ok(Outcome::Restart(Reason::Deferred));
        }
    }
    if matches!(split, parallel::Split::Serial) {
        // Without children sharing the pages, reuse the memory for bodies.
        source_checks = vec![];
    }
    console::phase("fork");
    let reparse = Reparse {
        texts,
        names: &names,
        flags: &flags,
        import_roots: &import_roots,
        qualified_parents,
        release,
        compiler_release,
        rawtypes: lint.enabled(lint::Category::Rawtypes, false),
        serial: lint.enabled(lint::Category::Serial, false),
        draw_diagnostics,
        warn_internal: !lint.ignore_symbol_file,
    };
    let _exit = split.exit_guard();
    let mut child_outputs = prepared.take_if(|_| split.is_child());
    macro_rules! noise {
        ($file:expr) => {
            Noise {
                diagnostics: diagnostics.len(),
                errors: errors.len(),
                flow_errors: flow_errors.len(),
                capture_errors: capture_errors.len(),
                scheduled_flow: scheduled_flow.len(),
                resolution_notes: resolution_notes.len(),
                erasure_errors: erasure_errors.len(),
                lower_errors: lower_errors.len(),
                flow_ends: flow_ends.len(),
                escape_hosts: escape_hosts.len(),
                bad_classes: bad_classes.len(),
                reported: reported.len(),
                reported_positions: reported_positions.len(),
                member_errors: member_errors.len(),
                schedule: schedule.is_some(),
                printed: console::printed(),
                warning_count: lint.warning_count,
                error_count: lint.error_count,
                type_name_parens: grouped_names
                    .iter()
                    .flat_map(|(_, s)| s.name_parens.values())
                    .filter(|g| g.used_as_type.get())
                    .count(),
                warnings: warnings[$file].noise(),
                classes: classes.noise(),
            }
        };
    }
    let unchecked_notes = !lint.enabled(lint::Category::Unchecked, false);
    // Mark the file dirty if anything besides its lint warnings changed, or if its warnings cannot
    // be sent. The parent recompiles it, so the child discards the diagnostics.
    macro_rules! settle {
        ($file:expr, $before:expr) => {
            if let Some((events, before)) = $before {
                let added = &warnings[$file].events[events..];
                let carried = (before == noise!($file))
                    .then(|| lint::events::encode(added, unchecked_notes))
                    .flatten();
                match carried {
                    Some(bytes) if !bytes.is_empty() => split.carry($file, bytes),
                    Some(_) => {}
                    None => {
                        split.dirty($file);
                        diagnostics.truncate(before.diagnostics);
                        errors.truncate(before.errors);
                        flow_errors.truncate(before.flow_errors);
                        capture_errors.truncate(before.capture_errors);
                        scheduled_flow.truncate(before.scheduled_flow);
                        resolution_notes.truncate(before.resolution_notes);
                        erasure_errors.truncate(before.erasure_errors);
                        lower_errors.truncate(before.lower_errors);
                        if !before.schedule {
                            schedule = None;
                        }
                        sort_class_diagnostics = false;
                        nested_class_errors = false;
                    }
                }
            }
        };
    }
    let lookups = compile::SharedLookups::default();
    // The file has been encoded. Its bodies will no longer be read.
    macro_rules! release_bodies {
        ($file:expr) => {
            if defer {
                let group = &units[file_units[$file].clone()];
                for method in group.iter().flat_map(|class| &class.methods) {
                    // SAFETY: only class compilation borrows the statements and none is in
                    // progress.
                    unsafe { method.body.release() };
                }
                if let Some(info) = group.first().and_then(|c| c.source.as_ref()) {
                    // SAFETY: as above, the positions belong to the bodies just released.
                    unsafe { info.bodies.clear() };
                }
            }
        };
    }
    // Clear lookup caches after this many completed files in forked children and serial builds.
    const TRIM_FILES: usize = 8;
    let mut emitted = 0;
    macro_rules! trim_caches {
        () => {
            emitted += 1;
            if emitted % TRIM_FILES == 0 {
                classes.trim_caches();
                *lookups.borrow_mut() = Default::default();
            }
        };
    }
    let mut bodies_filled = vec![false; if defer { files } else { 0 }];
    for (position, &i) in sequence.iter().enumerate() {
        if let Some(early) = &mut early {
            if let Some((file, before)) = early.last.take()
                && before != noise!(file)
            {
                early.noisy[file] = true;
            }
            if position > 0 {
                for file in early.encode(position - 1, &mut compiled, &classes, dest) {
                    release_bodies!(file);
                    trim_caches!();
                }
            }
            if let Some(&file) = origins.get(i).filter(|&&file| file < files) {
                early.last = Some((file, noise!(file)));
            }
        }
        for file in split.advance(position) {
            if let Some(outputs) = &mut child_outputs {
                outputs.emit(file, &mut split, &classes);
                // The child has finished the file and releases the bodies it filled.
                let group = &units[file_units[file].clone()];
                for method in group.iter().flat_map(|class| &class.methods) {
                    // SAFETY: only class compilation borrows the statements and none is in
                    // progress.
                    unsafe { method.body.release() };
                }
                if let Some(info) = group.first().and_then(|c| c.source.as_ref()) {
                    // SAFETY: as above, the positions belong to the bodies just released.
                    unsafe { info.bodies.clear() };
                }
                trim_caches!();
            }
        }
        let class = &units[i];
        let file = origins[i];
        if file >= emit_count {
            continue;
        }
        if split.skips(file) {
            if let Some(bytes) = split.take_carried(file) {
                let events = lint::events::decode(&bytes).ok_or("invalid worker message")?;
                warnings[file].events.extend(events);
            }
            continue;
        }
        let mut body_events = vec![];
        if defer && !bodies_filled[file] && !deferred_bodies[file].is_empty() {
            bodies_filled[file] = true;
            // A forked child inherits the bodies. Moving or freeing them writes to shared pages.
            // Serial builds free them.
            let taken = early
                .is_some()
                .then(|| std::mem::take(&mut deferred_bodies[file]));
            let bodies = taken.as_ref().unwrap_or(&deferred_bodies[file]);
            let group = &units[file_units[file].clone()];
            let filled = reparse.fill_bodies(file, &classes, group, bodies, &warnings[file])?;
            match filled {
                Some(events) => body_events = events,
                None if split.is_child() => {
                    split.dirty(file);
                    continue;
                }
                None => {
                    split.abort();
                    return Ok(Outcome::Restart(Reason::Deferred));
                }
            }
        }
        let before = split
            .is_child()
            .then(|| (warnings[file].events.len(), noise!(file)));
        if !body_events.is_empty() {
            warnings[file].events.append(&mut body_events);
        }
        if lint.enabled(lint::Category::Overloads, false) {
            compile::overloads::check(class, &classes, &mut warnings[file], draw_diagnostics);
        }
        if lint.enabled(lint::Category::Serial, false) {
            lint::serial::check(class, &classes, &mut warnings[file])?;
        }
        let path = &inputs[file];
        if class.anonymous.is_some() || classes.local_hosts.contains_key(class.name.as_str()) {
            settle!(file, before);
            continue;
        }
        let before_class = diagnostics.len();
        let mut mismatches = Vec::new();
        let output = compile::compile_shared(
            class,
            &classes,
            draw_diagnostics.then_some(&mut mismatches),
            &lookups,
        );
        if let Some(notes) = &classes.resolution_notes {
            for (root, order, offset, message) in notes.take() {
                if lint.quiet {
                    lint.expected.report(Some(compile::resolution::KEY));
                    continue;
                }
                let mut entry = if draw_diagnostics {
                    located(file, offset, message).2
                } else {
                    lint.layout
                        .clone()
                        .unwrap_or(diagnostics::layout::Layout::parse("OLD")?)
                        .format(Some((path, &texts[file], offset)), &message)
                        .into()
                };
                entry.key = Some(compile::resolution::KEY.into());
                resolution_notes.push((root, (file, order, entry)));
            }
        }
        for (offset, end, name, types) in classes.lambda_notes.take() {
            let params = diagnostics::TypePrinter::new(&classes)
                .qualified(draw_diagnostics)
                .print_types(&types);
            let symbol = format!("{name}({params})");
            const KEY: &str = "compiler.note.verbose.l2m.deduplicate";
            let mut entry = if draw_diagnostics {
                located(file, offset, format!("{KEY}: {symbol}")).2
            } else {
                lint.layout
                    .clone()
                    .unwrap_or(diagnostics::layout::Layout::parse("OLD")?)
                    .format(
                        Some((path, &texts[file], offset)),
                        &format!("Note: deduplicating lambda implementation method {symbol}"),
                    )
                    .into()
            };
            entry.key = Some(KEY.into());
            if let Some(schedule) = &mut schedule {
                schedule.lower_note(&class.name, offset, end, entry);
            }
        }
        let failure = classes.plain_failure.take();
        let mut attr = classes.plain_attr.take();
        attr.sort_by_key(|(order, _, _)| *order);
        for (order, offset, message) in attr {
            flush(&mut diagnostics, &mut reported_positions, i, order, false);
            if let Some(mut entry) =
                body_entry(file, order, offset, message.text, &mut reported_positions)
            {
                entry.2.key = message.key;
                entry.2.source_feature = message.source_feature;
                diagnostics.push(entry);
            }
        }
        match output {
            Ok(None) => (),
            Ok(Some(output)) => match &mut child_outputs {
                Some(outputs) => outputs.compiled(file, class, output),
                None => {
                    if let Some(early) = &mut early {
                        early.outputs[file].push(compiled.len());
                    }
                    compiled.push((class, output));
                }
            },
            Err(ref err)
                if failure
                    .as_ref()
                    .is_some_and(|(_, msg)| err.ends_with(&msg.text)) =>
            {
                let (offset, message) = failure.unwrap();
                let mut entry = located(file, offset, message.text);
                entry.2.key = message.key;
                diagnostics.push(entry);
            }
            Err(err) if schedule.is_some() => {
                let offset = class.hierarchy_sites.as_ref().map_or(0, |s| s.declaration);
                diagnostics.push((
                    file,
                    offset,
                    console::ravac_error(&format!("{}: {err}", path.display())).into(),
                ));
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
        // Leave an empty list untouched because writing to `warnings` dirties inherited pages in
        // forked children.
        if !classes.warnings.borrow().is_empty() {
            warnings[file]
                .events
                .append(&mut classes.warnings.borrow_mut());
        }
        diagnostics.extend(preview_errors(file, &mut reported_positions));
        for error in classes.lower_errors.take() {
            schedule.get_or_insert_with(|| create_schedule(Default::default(), lint));
            let raw = error.raw_message(&classes);
            let mut entry = if draw_diagnostics {
                located(file, error.offset, raw.clone())
            } else {
                located(file, error.offset, error.kind.plain_message(&classes))
            };
            if track_keys {
                entry.2 = entry.2.with_raw(&raw);
            }
            lower_errors.push(entry);
        }
        let erasure = classes.erasure_errors.take();
        if !erasure.is_empty() {
            let host = &classes.nest_host(class)?.name;
            erasure_errors.extend(
                erasure
                    .into_iter()
                    .map(|(pos, msg)| (host, located(file, pos, msg))),
            );
        }
        for (offset, message) in classes.plain_flow.take() {
            let entry = located(file, offset, message);
            if reported.insert((file, entry.2.clone())) {
                flow_errors.push(entry);
            }
        }
        nested_class_errors |= class.enclosing.is_some() && !mismatches.is_empty();
        let mut header_offsets = Vec::new();
        mismatches.sort_by_key(diagnostics::BodyDiagnostic::requires_flow_analysis);
        for error in mismatches {
            if let diagnostics::BodyError::BadClass(name) = &error.kind
                && !bad_classes.insert(name.clone())
            {
                continue;
            }
            if nested_class_errors
                && class.enclosing.is_none()
                && matches!(error.kind, diagnostics::BodyError::MethodDeclaration(_))
                && (class
                    .hierarchy_sites
                    .as_ref()
                    .is_some_and(|s| s.declaration == error.offset)
                    || class.methods.iter().any(|m| {
                        m.source_span
                            .as_deref()
                            .is_some_and(|s| s.name == error.offset)
                    }))
            {
                header_offsets.push(error.offset);
            }
            if let diagnostics::BodyError::BadSource(name) = &error.kind
                && !classes.bad_sources[name].report()
            {
                continue;
            }
            sort_class_diagnostics |=
                matches!(error.kind, diagnostics::BodyError::InitializerReference(_));
            let raw = error.raw_message(&classes);
            let rewrite_key = track_keys
                && matches!(
                    error.kind,
                    diagnostics::BodyError::RewrittenInvocation(_)
                        | diagnostics::BodyError::AnonymousConstructor { .. }
                );
            let attribution = !matches!(error.kind, diagnostics::BodyError::InvalidCapture(..))
                && !error.requires_flow_analysis();
            if attribution {
                let before = match error.kind {
                    diagnostics::BodyError::RecordPattern { end, .. }
                    | diagnostics::BodyError::IncompatibleLambdaParameters(end) => end,
                    diagnostics::BodyError::FunctionalTarget(_)
                    | diagnostics::BodyError::MethodDeclaration(_) => classes
                        .attribution_after
                        .borrow()
                        .get(&error.offset)
                        .copied()
                        .unwrap_or(error.offset),
                    _ => error.offset,
                };
                // MemberEnter checks duplicates of local class members with their signatures.
                let by_offset = matches!(error.kind, diagnostics::BodyError::MethodDeclaration(_));
                flush(
                    &mut diagnostics,
                    &mut reported_positions,
                    i,
                    before,
                    by_offset,
                );
            }
            if let Some((_, _, mut message)) = body_entry(
                file,
                error.offset,
                error.kind.position(error.offset),
                raw,
                &mut reported_positions,
            ) {
                message.source_feature = error.kind.source_feature();
                if rewrite_key {
                    message.key = Some("compiler.err.cant.apply.symbol".into());
                }
                let sort_offset = match error.kind {
                    diagnostics::BodyError::AnonymousConstructor { after_super, .. } => after_super,
                    diagnostics::BodyError::TargetMismatch { order, .. }
                    | diagnostics::BodyError::ConstructorPlacement(_, order) => order,
                    _ => error.offset,
                };
                let entry = (file, sort_offset, message);
                if matches!(error.kind, diagnostics::BodyError::InvalidCapture(..)) {
                    capture_errors.push(entry);
                    // javac's CaptureAnalyzer scans an assignment's value before its guard target.
                    let n = capture_errors.len();
                    if matches!(
                        error.kind,
                        diagnostics::BodyError::InvalidCapture(
                            diagnostics::CaptureKind::GuardAssignment,
                            _
                        )
                    ) && n > 1
                        && capture_errors[n - 2].0 == file
                        && capture_errors[n - 2].1 > capture_errors[n - 1].1
                    {
                        capture_errors[n - 1].1 = capture_errors[n - 2].1;
                    }
                } else if error.requires_flow_analysis() {
                    flow_errors.push(entry);
                } else {
                    diagnostics.push(entry);
                }
            }
        }
        flush(
            &mut diagnostics,
            &mut reported_positions,
            i,
            usize::MAX,
            false,
        );
        // javac attributes a local class at its declaration in the host's body.
        if class.local.is_some()
            && let Some(sites) = &class.hierarchy_sites
            && diagnostics.len() > before_class
        {
            let at = diagnostics[class_start.min(before_class)..before_class]
                .iter()
                .position(|(f, offset, _)| *f == file && *offset > sites.start)
                .map_or(before_class, |p| class_start.min(before_class) + p);
            let moved = diagnostics.len() - before_class;
            diagnostics[at..].rotate_right(moved);
        }
        nested_class_errors |= class.enclosing.is_some() && diagnostics.len() > before_class;
        settle!(file, before);
        if let Some(top) = group_ends[position] {
            let class = &units[top];
            if let Some(mut entries) = member_errors.remove(&class.name) {
                diagnostics.append(&mut entries);
                sort_class_diagnostics = true;
            }
            if sort_class_diagnostics {
                sort_class_diagnostics = false;
                diagnostics[class_start..].sort_by_key(|(_, offset, _)| *offset);
            } else if nested_class_errors
                && diagnostics.len() > class_start + 1
                && !class.nested.is_empty()
            {
                let mut members: Vec<_> = class
                    .nested
                    .iter()
                    .filter_map(|name| classes.find(name).ok().flatten())
                    .filter(|nested| nested.member_name.is_some())
                    .filter_map(|nested| nested.hierarchy_sites.as_ref().map(|s| s.declaration))
                    .collect();
                if !members.is_empty() {
                    members.extend(class.fields.iter().filter_map(|f| f.offset));
                    members.extend(
                        class
                            .methods
                            .iter()
                            .filter_map(|m| m.source_span.as_deref().map(|s| s.start)),
                    );
                    members.sort_unstable();
                    diagnostics[class_start..].sort_by_key(|(_, offset, _)| {
                        if header_offsets.contains(offset) {
                            0
                        } else {
                            1 + members.partition_point(|start| start <= offset)
                        }
                    });
                }
            }
            let attr_failed =
                !diagnostics.is_empty() || !errors.is_empty() || !header_errors.is_empty();
            let flow_allowed = binary.stop.allows(Phase::Flow, attr_failed);
            if classes.this_escape.is_some()
                && (schedule.is_some() || {
                    let flow_failed = !flow_errors.is_empty() || !capture_errors.is_empty();
                    binary.stop.allows(
                        binary.stop.warning_phase,
                        attr_failed || binary.stop.warning_phase == Phase::Warn && flow_failed,
                    )
                })
            {
                escape_hosts.insert(class.name.as_str());
            }
            if schedule.is_some() {
                scheduled_flow.append(&mut flow_errors);
                capture_errors.sort_by_key(|(f, pos, _)| (*f, *pos));
                scheduled_flow.append(&mut capture_errors);
            } else if flow_allowed {
                capture_errors.sort_by_key(|(f, pos, _)| (*f, *pos));
                // Flow follows attribution of the entire top-level class, including lint warnings.
                if let Some(site) = &class.hierarchy_sites {
                    if !flow_errors.is_empty() || !capture_errors.is_empty() {
                        flow_ends.insert((file, site.end));
                    }
                    for (_, order, _) in flow_errors.iter_mut().chain(&mut capture_errors) {
                        *order = site.end;
                    }
                }
                diagnostics.append(&mut flow_errors);
                diagnostics.append(&mut capture_errors);
            } else {
                flow_errors.clear();
                capture_errors.clear();
            }
            nested_class_errors = false;
            class_start = diagnostics.len();
        }
    }
    if let Some(outputs) = child_outputs {
        outputs.finish(&mut split, &classes);
        split.finish_child();
    }
    let mut stream = None;
    if let Some(mut early) = early
        && let Some(position) = sequence.len().checked_sub(1)
    {
        if let Some((file, before)) = early.last.take()
            && before != noise!(file)
        {
            early.noisy[file] = true;
        }
        for file in early.encode(position, &mut compiled, &classes, dest) {
            release_bodies!(file);
        }
        stream = early.stream;
    }
    // A phase schedule emits classes even on failure and needs them together.
    if schedule.is_some() && stream.as_ref().is_some_and(|stream| stream.sent) {
        return Ok(Outcome::Restart(Reason::Deferred));
    }
    // Compile files the child could not write. A Lower error triggers a phase schedule that emits
    // classes preceding the error, so recompile clean files too.
    if split.is_parent() {
        let mut redo = vec![false; files];
        for file in split.lost() {
            redo[file] = true;
        }
        if schedule.is_some() {
            for (file, redo) in redo.iter_mut().enumerate() {
                *redo |= split.done(file);
            }
            split.abort();
        }
        for &i in &sequence {
            let class = &units[i];
            if origins[i] >= emit_count
                || !redo[origins[i]]
                || class.anonymous.is_some()
                || classes.local_hosts.contains_key(class.name.as_str())
            {
                continue;
            }
            let file = origins[i];
            if defer && !bodies_filled[file] && !deferred_bodies[file].is_empty() {
                bodies_filled[file] = true;
                let bodies = std::mem::take(&mut deferred_bodies[file]);
                let group = &units[file_units[file].clone()];
                let filled =
                    reparse.fill_bodies(file, &classes, group, &bodies, &warnings[file])?;
                if filled.is_none() {
                    split.abort();
                    return Ok(Outcome::Restart(Reason::Deferred));
                }
            }
            if let Ok(Some(output)) = compile::compile(class, &classes, None) {
                compiled.push((class, output));
            }
            classes.plain_failure.take();
            classes.plain_attr.take();
            classes.preview_errors.take();
            classes.lower_errors.take();
            classes.erasure_errors.take();
            classes.plain_flow.take();
            classes.warnings.take();
        }
        if redo.contains(&true) {
            // Preserve serial write order to report the same first write error.
            let position: crate::hash::HashMap<_, _> = sequence
                .iter()
                .enumerate()
                .map(|(position, &i)| (units[i].name.as_str(), position))
                .collect();
            compiled.sort_by_key(|(class, _)| position[class.name.as_str()]);
        }
    }
    console::phase("bodies");
    if defer {
        restart::settle();
    }
    diagnostics.extend(pending.into_iter().map(|(_, _, entry)| entry));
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
    console::phase("report");
    for (class, file) in units.iter().zip(origins) {
        if file >= emit_count || split.done(file) {
            continue;
        }
        if stream.as_ref().is_some_and(|stream| stream.written[file]) {
            continue;
        }
        if let Some(anonymous) = &class.anonymous {
            let output = anonymous
                .bytecode
                .get()
                .and_then(|slot| slot.borrow_mut().take())
                .ok_or_else(|| format!("uncompiled anonymous class {}", class.name))?;
            compiled.push((class, output));
        }
    }
    let (stream, stream_order) = match stream {
        Some(stream) => (Some(stream.writer), Some(stream.order)),
        None => (None, None),
    };
    let order = prepared
        .filter(|_| split.is_parent())
        .map(|outputs| outputs.order)
        .or(stream_order);
    let mut files = Vec::with_capacity(compiled.len());
    let mut orders = Vec::new();
    let mut written = Vec::with_capacity(compiled.len());
    for (class, output) in compiled {
        if matches!(output, compile::ClassOutput::Written) {
            continue;
        }
        files.push((
            dest.join(format!("{}.class", class.name)),
            output.finish(class, &classes)?,
        ));
        if let Some(order) = &order {
            orders.push(order.of(class, 0));
        }
        if let Some(file) = classfile::synthetic::output(class, &classes, dest)? {
            files.push(file);
            if let Some(order) = &order {
                orders.push(order.of(class, 1));
            }
        }
        written.push(class);
    }
    if let Some(kinds) = &classes.dump_modifiers {
        for index in javac_write_order(&written) {
            let class = &written[index];
            // javac's `getQualifiedName()` is empty for anonymous classes.
            let name = if class.anonymous.is_some() {
                String::new()
            } else {
                classes.qualified_name(&class.name)
            };
            eprint!(
                "{}",
                console::text(&output::dump_modifiers(kinds, &name, &files[index].1)?)
            );
        }
    }
    if let Some(module) = module.filter(|_| emit_descriptor) {
        files.push(module.class_file(binary, &classes, dest)?);
        orders.push((3, 0, 0));
    }
    if let Some(stream) = stream {
        let (draft, unwritten) = stream
            .finish()
            .ok_or("class file writer exited unexpectedly")?;
        let mut own: Vec<_> = orders
            .into_iter()
            .zip(&files)
            .map(|(order, (path, bytes))| (parallel::key(order), path.as_path(), bytes.as_slice()))
            .chain(
                unwritten
                    .iter()
                    .flatten()
                    .map(|(key, path, bytes)| (*key, path.as_path(), bytes.as_slice())),
            )
            .collect();
        own.sort_by_key(|(key, _, _)| *key);
        output::write_rest(draft, &own)?;
    } else if split.is_parent() {
        let mut own: Vec<_> = orders
            .into_iter()
            .zip(&files)
            .map(|(order, (path, bytes))| (parallel::key(order), path.as_path(), bytes.as_slice()))
            .collect();
        own.sort_by_key(|(key, _, _)| *key);
        split.write(&own)?;
    } else {
        output::write_files(&files)?;
    }
    console::phase("write");
    drop(split);
    console::phase("wait");
    // The process exits shortly. Releasing syntax trees and the class table takes measurable time.
    std::mem::forget(files);
    std::mem::forget(deferred_bodies);
    std::mem::forget(source_checks);
    std::mem::forget(classes);
    std::mem::forget(units);
    std::mem::forget(warnings);
    std::mem::forget(plain_types);
    std::mem::forget(flags);
    std::mem::forget(declarations);
    Ok(Outcome::Done(ExitCode::SUCCESS))
}

/// Conditions for both deferred bodies and parallel compilation. Deferral expects the parallel
/// path and restarts the build without it, so the shared conditions live here.
fn splittable(
    binary: &classpath::Libraries,
    duplicates: &[class_names::Duplicate],
    draw_diagnostics: bool,
    track_keys: bool,
    this_escape: bool,
) -> bool {
    duplicates.is_empty()
        && !draw_diagnostics
        && !track_keys
        && binary.source_output.is_none()
        && binary.dump_modifiers.is_none()
        && !binary.dump_lambda_deduplication
        && !binary.preview
        && !binary.discovering()
        && binary.fail_complete.is_none()
        && binary.stop.allows(Phase::Generate, false)
        && !this_escape
        && env::var_os("RAVAC_INFER_DEBUG").is_none()
}

/// Fork conditions independent of flags. Class file names differing only in case make output
/// order-dependent. User fields named like `this$N` require all classes in one process for
/// `synthetic_conflict`.
fn parallel_safe(units: &[Class], origins: &[usize], emit_count: usize) -> bool {
    let mut names = crate::hash::HashSet::default();
    units.iter().zip(origins).all(|(class, &file)| {
        names.insert(class.name.to_lowercase())
            && (file >= emit_count
                || class
                    .fields
                    .iter()
                    .all(|f| f.offset.is_none() || !f.name.starts_with("this$")))
    })
}

/// State a forked child must preserve for a file to count as clean, including anything reported
/// later. A dirty file truncates the buffers back to it.
#[derive(Debug, PartialEq, Eq)]
struct Noise {
    diagnostics: usize,
    errors: usize,
    flow_errors: usize,
    capture_errors: usize,
    scheduled_flow: usize,
    resolution_notes: usize,
    erasure_errors: usize,
    lower_errors: usize,
    flow_ends: usize,
    escape_hosts: usize,
    bad_classes: usize,
    reported: usize,
    reported_positions: usize,
    member_errors: usize,
    schedule: bool,
    printed: usize,
    warning_count: usize,
    error_count: usize,
    type_name_parens: usize,
    warnings: lint::WarningNoise,
    classes: classpath::ClassNoise,
}

/// Serial compilation tracks each file's outputs and whether it reported diagnostics.
struct EarlyOutputs<'u> {
    /// Files completed at each position in compilation order.
    ending: Vec<Vec<usize>>,
    /// Indices into `compiled` by file.
    outputs: Vec<Vec<usize>>,
    noisy: Vec<bool>,
    /// Previous unit's file and the noise before it.
    last: Option<(usize, Noise)>,
    stream: Option<Streaming<'u>>,
}

impl<'u> EarlyOutputs<'u> {
    /// Encodes and returns clean files completed after `position`. With `stream`, also writes them.
    fn encode(
        &mut self,
        position: usize,
        compiled: &mut [(&'u Class, compile::ClassOutput)],
        classes: &'u classpath::Classes<'_>,
        dest: &Path,
    ) -> Vec<usize> {
        let mut clean = std::mem::take(&mut self.ending[position]);
        clean.retain(|&file| !self.noisy[file]);
        for &file in &clean {
            let outputs = std::mem::take(&mut self.outputs[file]);
            for &index in &outputs {
                let (class, output) = &mut compiled[index];
                output.encode_early(class, classes);
            }
            if let Some(stream) = &mut self.stream {
                stream.write(file, &outputs, compiled, classes, dest);
            }
        }
        clean
    }
}

/// In serial builds with deferred bodies, write a clean file's classes as soon as it finishes to
/// release the bytes. The draft removes them on build failure.
struct Streaming<'u> {
    writer: output::Stream,
    order: WriteOrder<'u>,
    file_of: crate::hash::HashMap<&'u str, usize>,
    anonymous: crate::hash::HashMap<usize, Vec<&'u Class>>,
    /// Files sent to the writer.
    written: Vec<bool>,
    sent: bool,
}

impl<'u> Streaming<'u> {
    fn start(
        units: &'u [Class],
        origins: &[usize],
        sequence: &[usize],
        classes: &classpath::Classes<'_>,
    ) -> Option<Self> {
        let mut anonymous: crate::hash::HashMap<_, Vec<_>> = Default::default();
        for (class, &file) in units.iter().zip(origins) {
            if class.anonymous.is_some() {
                anonymous.entry(file).or_default().push(class);
            }
        }
        Some(Self {
            writer: output::Stream::start()?,
            order: WriteOrder::new(units, sequence, classes),
            file_of: units
                .iter()
                .zip(origins)
                .map(|(class, &file)| (class.name.as_str(), file))
                .collect(),
            anonymous,
            written: vec![false; origins.iter().max().map_or(0, |&file| file + 1)],
            sent: false,
        })
    }

    /// Sends all class files for `file` together. If any are missing or encoding fails, leave
    /// everything for the normal writer to report the error.
    fn write(
        &mut self,
        file: usize,
        outputs: &[usize],
        compiled: &mut [(&'u Class, compile::ClassOutput)],
        classes: &'u classpath::Classes<'_>,
        dest: &Path,
    ) {
        use compile::ClassOutput::{Encoded, Written};
        let anonymous = self.anonymous.get(&file).map_or(&[][..], Vec::as_slice);
        let slot = |class: &'u Class| class.anonymous.as_ref().and_then(|a| a.bytecode.get());
        let mut local = Vec::new();
        {
            let mut outputs = classes.local_outputs.borrow_mut();
            for (name, output) in outputs.iter_mut() {
                if self.file_of.get(name.as_str()) != Some(&file) {
                    continue;
                }
                let Ok(class) = classes.get(name) else { return };
                output.encode_early(class, classes);
                local.push(class);
            }
            if local
                .iter()
                .any(|class| !matches!(outputs[&class.name], Encoded(_)))
            {
                return;
            }
        }
        for &class in anonymous {
            match slot(class).map(|slot| slot.borrow_mut()) {
                Some(mut slot) if slot.is_some() => {
                    let output = slot.as_mut().unwrap();
                    output.encode_early(class, classes);
                    if !matches!(output, Encoded(_)) {
                        return;
                    }
                }
                _ => return,
            }
        }
        if outputs
            .iter()
            .any(|&index| !matches!(compiled[index].1, Encoded(_)))
        {
            return;
        }
        let named = outputs.iter().map(|&index| compiled[index].0);
        let all: Vec<&'u Class> = named
            .chain(local.iter().copied())
            .chain(anonymous.iter().copied())
            .collect();
        let mut synthetic = Vec::with_capacity(all.len());
        for &class in &all {
            match classfile::synthetic::output(class, classes, dest) {
                Ok(output) => synthetic.push(output),
                Err(_) => return,
            }
        }
        let mut bytes = Vec::with_capacity(all.len());
        for &index in outputs {
            bytes.push(std::mem::replace(&mut compiled[index].1, Written));
        }
        for class in &local {
            bytes.extend(classes.local_outputs.borrow_mut().remove(&class.name));
        }
        for &class in anonymous {
            bytes.extend(slot(class).and_then(|slot| slot.borrow_mut().take()));
        }
        let mut list = Vec::with_capacity(all.len());
        for ((class, output), synthetic) in all.into_iter().zip(bytes).zip(synthetic) {
            let Encoded(bytes) = output else {
                unreachable!()
            };
            list.push((
                parallel::key(self.order.of(class, 0)),
                dest.join(format!("{}.class", class.name)),
                bytes,
            ));
            if let Some((path, bytes)) = synthetic {
                list.push((parallel::key(self.order.of(class, 1)), path, bytes));
            }
        }
        self.written[file] = true;
        self.sent = true;
        // If the writer thread is unavailable, the build fails when collecting the draft.
        let _ = self.writer.send(list);
    }
}

/// A forked child's class files. Write a clean file once all its units have compiled. Its outputs
/// depend only on classes in that file.
struct ChildOutputs<'u, 'd> {
    file_of: crate::hash::HashMap<&'u str, usize>,
    anonymous: crate::hash::HashMap<usize, Vec<&'u Class>>,
    compiled: crate::hash::HashMap<usize, Vec<(&'u Class, compile::ClassOutput)>>,
    local: crate::hash::HashMap<usize, Vec<(&'u Class, compile::ClassOutput)>>,
    emitted: crate::hash::HashSet<usize>,
    order: WriteOrder<'u>,
    dest: &'d Path,
}

impl<'u, 'd> ChildOutputs<'u, 'd> {
    fn new(
        units: &'u [Class],
        origins: &[usize],
        sequence: &[usize],
        classes: &classpath::Classes<'_>,
        dest: &'d Path,
    ) -> Self {
        let mut anonymous: crate::hash::HashMap<_, Vec<_>> = Default::default();
        for (class, &file) in units.iter().zip(origins) {
            if class.anonymous.is_some() {
                anonymous.entry(file).or_default().push(class);
            }
        }
        Self {
            file_of: units
                .iter()
                .zip(origins)
                .map(|(class, &file)| (class.name.as_str(), file))
                .collect(),
            anonymous,
            compiled: Default::default(),
            local: Default::default(),
            emitted: Default::default(),
            order: WriteOrder::new(units, sequence, classes),
            dest,
        }
    }

    fn compiled(&mut self, file: usize, class: &'u Class, output: compile::ClassOutput) {
        self.compiled.entry(file).or_default().push((class, output));
    }

    fn emit(
        &mut self,
        file: usize,
        split: &mut parallel::Split,
        classes: &'u classpath::Classes<'_>,
    ) {
        for (name, output) in classes.local_outputs.take() {
            let Some(&owner) = self.file_of.get(name.as_str()) else {
                continue;
            };
            match classes.get(&name) {
                Ok(class) => self.local.entry(owner).or_default().push((class, output)),
                Err(_) => split.dirty(owner),
            }
        }
        if !self.emitted.insert(file) || split.is_dirty(file) {
            return;
        }
        let mut entries = self.compiled.remove(&file).unwrap_or_default();
        entries.extend(self.local.remove(&file).unwrap_or_default());
        for &class in self.anonymous.get(&file).into_iter().flatten() {
            match class
                .anonymous
                .as_ref()
                .and_then(|a| a.bytecode.get())
                .and_then(|s| s.borrow_mut().take())
            {
                Some(output) => entries.push((class, output)),
                None => return split.dirty(file),
            }
        }
        let mut list = Vec::with_capacity(entries.len());
        for (class, output) in entries {
            let bytes = output.finish(class, classes).and_then(|bytes| {
                Ok((
                    bytes,
                    classfile::synthetic::output(class, classes, self.dest)?,
                ))
            });
            let Ok((bytes, synthetic)) = bytes else {
                return split.dirty(file);
            };
            list.push((
                parallel::key(self.order.of(class, 0)),
                self.dest.join(format!("{}.class", class.name)),
                bytes,
            ));
            if let Some((path, bytes)) = synthetic {
                list.push((parallel::key(self.order.of(class, 1)), path, bytes));
            }
        }
        split.write_file(file, list);
    }

    /// Writes clean files that were not reported during compilation.
    fn finish(mut self, split: &mut parallel::Split, classes: &'u classpath::Classes<'_>) {
        for file in split.clean_files() {
            self.emit(file, split, classes);
        }
        // Freeing inherited tables would write to shared pages.
        std::mem::forget(self);
    }
}

/// Serial class file write order. Named classes follow compilation order, then local classes,
/// anonymous classes in unit order and finally the module.
struct WriteOrder<'u> {
    position: crate::hash::HashMap<&'u str, u64>,
    index: crate::hash::HashMap<&'u str, u64>,
    local: crate::hash::HashSet<&'u str>,
}

impl<'u> WriteOrder<'u> {
    fn new(units: &'u [Class], sequence: &[usize], classes: &classpath::Classes<'_>) -> Self {
        Self {
            position: sequence
                .iter()
                .enumerate()
                .map(|(position, &i)| (units[i].name.as_str(), position as u64))
                .collect(),
            index: units
                .iter()
                .enumerate()
                .map(|(i, class)| (class.name.as_str(), i as u64))
                .collect(),
            local: units
                .iter()
                .map(|class| class.name.as_str())
                .filter(|name| classes.local_hosts.contains_key(name))
                .collect(),
        }
    }

    fn of(&self, class: &Class, sub: u8) -> parallel::Order {
        let name = class.name.as_str();
        if class.anonymous.is_some() {
            (2, self.index.get(name).copied().unwrap_or(u64::MAX), sub)
        } else if self.local.contains(name) {
            // Serial order comes from a hash table. Stable sorting preserves it.
            (1, 0, 0)
        } else {
            (0, self.position.get(name).copied().unwrap_or(u64::MAX), sub)
        }
    }
}

/// Compile classes nested inside anonymous or local classes immediately after the class whose
/// method contains them. Only then is it known whether their enclosing classes have an enclosing
/// instance.
/// For each position in `sequence`, the top-level class whose attribution ends there. Local
/// static classes compile after their host but belong to its top-level class.
fn group_ends(
    units: &[Class],
    sequence: &[usize],
    classes: &classpath::Classes,
) -> Vec<Option<usize>> {
    let index: crate::hash::HashMap<_, _> = units
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    let outermost = |mut i: usize| {
        while let Some(&j) = units[i].enclosing.as_deref().and_then(|e| index.get(e)) {
            i = j;
        }
        i
    };
    let standalone = |i: usize| {
        units[i].anonymous.is_none() && !classes.local_hosts.contains_key(units[i].name.as_str())
    };
    // A local class, or a member class inside one.
    let in_local = |mut i: usize| loop {
        if units[i].local.is_some() || units[i].anonymous.is_some() {
            return true;
        }
        match units[i].enclosing.as_deref().and_then(|e| index.get(e)) {
            Some(&j) => i = j,
            None => return false,
        }
    };
    let mut ends = vec![None; sequence.len()];
    for (p, &i) in sequence.iter().enumerate() {
        if units[i].enclosing.is_some() {
            continue;
        }
        let mut end = p;
        for (q, &j) in sequence.iter().enumerate().skip(p + 1) {
            if !standalone(j) {
                continue;
            }
            if !in_local(j) || outermost(j) != i {
                break;
            }
            end = q;
        }
        ends[end] = Some(i);
    }
    ends
}

fn hosts_first(units: &[Class], order: Vec<usize>) -> Vec<usize> {
    let index: crate::hash::HashMap<_, _> = units
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    let host = |mut i: usize| {
        let mut inside = false;
        loop {
            let class = &units[i];
            if class.anonymous.is_some() || class.local.is_some() {
                inside = true;
            } else if inside {
                return Some(i);
            }
            i = *index.get(class.enclosing.as_deref()?)?;
        }
    };
    let mut pending: crate::hash::HashMap<usize, Vec<usize>> = Default::default();
    let mut direct = vec![];
    for i in order {
        match host(i) {
            Some(h) if h != i => pending.entry(h).or_default().push(i),
            _ => direct.push(i),
        }
    }
    fn emit(i: usize, pending: &mut crate::hash::HashMap<usize, Vec<usize>>, out: &mut Vec<usize>) {
        out.push(i);
        for j in pending.remove(&i).unwrap_or_default() {
            emit(j, pending, out);
        }
    }
    let mut sequence = Vec::with_capacity(units.len());
    for i in direct {
        emit(i, &mut pending, &mut sequence);
    }
    let mut rest: Vec<_> = pending.into_values().flatten().collect();
    rest.sort_unstable();
    sequence.extend(rest);
    sequence
}

/// javac writes each top-level class after its nested classes. `Lower` adds them while translating
/// the class body.
fn javac_write_order(classes: &[&Class]) -> Vec<usize> {
    fn visit(index: usize, classes: &[&Class], done: &mut [bool], order: &mut Vec<usize>) {
        done[index] = true;
        let name = &classes[index].name;
        for child in 0..classes.len() {
            if !done[child] && classes[child].enclosing.as_ref() == Some(name) {
                visit(child, classes, done, order);
            }
        }
        order.push(index);
    }
    let names: crate::hash::HashSet<_> = classes.iter().map(|c| &c.name).collect();
    let mut done = vec![false; classes.len()];
    let mut order = Vec::with_capacity(classes.len());
    for root in 0..classes.len() {
        let enclosed = classes[root]
            .enclosing
            .as_ref()
            .is_some_and(|e| names.contains(e));
        if !done[root] && !enclosed {
            visit(root, classes, &mut done, &mut order);
        }
    }
    order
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
