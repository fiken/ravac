//! Command line options.

use crate::messages::msg;
use crate::syntax::Result;
use crate::{
    arguments, classfile, classpath, compile, console, diagnostics, lint, module, phases,
    processing, versions,
};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::OnceLock,
};

const NOT_UNICODE: &str = "option value is not valid Unicode";

/// javac options that ravac does not implement.
const UNSUPPORTED: [&str; 17] = [
    "-Xbootclasspath/p:", "-Xbootclasspath/a:", "-extdirs", "-Djava.ext.dirs=", "-endorseddirs",
    "-Djava.endorsed.dirs=", "-profile", "--full-version", "-fullversion",
    "--default-module-for-created-files", "-moreinfo", "-prompt", "-warnunchecked",
    "-XXuserPathsFirst", "--debug", "--add-opens",
    "--multi-release",
];

fn unsupported(arg: &str) -> bool {
    UNSUPPORTED.iter().any(|name| match arg.strip_prefix(name) {
        Some(_) if name.ends_with([':', '=']) => true,
        Some(rest) => rest.is_empty() || name.starts_with("--") && rest.starts_with('='),
        None => false,
    })
}

/// javac's report for an invalid command line: the error and its usage hint, with exit code 2.
pub fn command_error(key: &str, args: &[&dyn std::fmt::Display]) -> ExitCode {
    let line = crate::messages::error_line(false, key, args);
    diagnosticln!("{line}\n{}", crate::messages::usage());
    ExitCode::from(2)
}

fn is_source(arg: &std::ffi::OsStr) -> bool {
    arg.as_encoded_bytes().ends_with(b".java")
}

/// The path of a source file argument as javac's `Path` keeps it, without repeated slashes.
fn source_path(arg: &std::ffi::OsStr) -> PathBuf {
    match arg.to_str() {
        Some(text) if text.contains("//") => {
            let mut path = String::with_capacity(text.len());
            for c in text.chars() {
                if c != '/' || !path.ends_with('/') {
                    path.push(c);
                }
            }
            PathBuf::from(path)
        }
        _ => PathBuf::from(arg),
    }
}

/// javac's `Option.SOURCEFILE.matches` for an operand that is not a source file.
fn class_name(arg: &str) -> bool {
    let (module, name) = arg.split_once('/').map_or((None, arg), |(m, n)| (Some(m), n));
    use crate::syntax::valid_qualified_name;
    module.is_none_or(valid_qualified_name) && valid_qualified_name(name)
}

/// `-Xstdout`: sends the diagnostics of the compiler and its processor host to `path`.
fn redirect_output(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::create(path)?;
        if unsafe { libc::dup2(file.as_raw_fd(), 2) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

pub const USAGE: &str = "usage: ravac [-g|-g:none|-g:lines,vars,source]
             [-Werror] [-nowarn] [-Xlint|-Xlint:all|-Xlint:none|-Xlint:category,...] [-Xmaxerrs number] [-Xmaxwarns number]
             [-Xlint:unchecked] [-Xlint:rawtypes] [-Xlint:serial] [-Xlint:overrides] [-Xlint:cast]
             [-Xlint:dep-ann] [-deprecation|-Xlint:deprecation] [-Xlint:removal] [-Xlint:-strictfp]
             [-parameters] [-encoding charset] [-processor names] [--processor-path path]
             [-proc:none|only|full] [-s directory] [-h directory] [-XDrawDiagnostics] [-d directory]
             [-cp classpath] [--source-path path | --module-source-path path]
             [-implicit:none|class] [-p|--module-path path] [--upgrade-module-path path] [--module-version version]
             [--limit-modules modules] [--add-modules modules] [--add-exports module/package=targets] [--add-reads module=modules]
             [-version] [--enable-preview] [--release 8..25 | [-source 8..25] [-target 8..25] [--system jdk-home]]
             Class.java [Other.java ...]";

/// Developer switches and platform host settings from `RAVAC_*` variables.
pub struct Env {
    /// `RAVAC_JOBS`: child count. See `parallel::jobs`.
    pub jobs: Option<usize>,
    /// `RAVAC_JOBS_STATS`: print phase times and fork statistics.
    pub jobs_stats: bool,
    /// `RAVAC_DEFER=0` parses all method bodies before attribution.
    pub defer: bool,
    /// `RAVAC_INFER_DEBUG`: trace inference. Compilation stays serial.
    pub infer_debug: bool,
    /// `RAVAC_CHECK_INCREMENTAL`: check every file in each name resolution round.
    pub check_incremental: bool,
    /// `RAVAC_CHECK_IMPORTS`: resolve imports again and stop on a mismatch.
    pub check_imports: bool,
    /// `RAVAC_PLATFORM_SYSTEM`: system image when run by the platform host for another release.
    pub platform_system: Option<OsString>,
    /// `RAVAC_PLATFORM_DEPRECATED`: deprecations from the host's annotation processing rounds.
    pub platform_deprecated: Option<OsString>,
    /// `RAVAC_PLATFORM_LISTENER_MESSAGES`: messages from the host's task listeners.
    pub platform_listener_messages: Option<OsString>,
    /// `RAVAC_PLATFORM_MESSAGES=keys`: print counts as message keys.
    pub platform_message_keys: bool,
}

/// Reads the `RAVAC_*` variables once.
pub fn env() -> &'static Env {
    static ENV: OnceLock<Env> = OnceLock::new();
    ENV.get_or_init(|| {
        let set = |name| env::var_os(name).is_some();
        Env {
            jobs: env::var("RAVAC_JOBS")
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok()),
            jobs_stats: set("RAVAC_JOBS_STATS"),
            defer: env::var_os("RAVAC_DEFER").is_none_or(|v| v != "0"),
            infer_debug: set("RAVAC_INFER_DEBUG"),
            check_incremental: set("RAVAC_CHECK_INCREMENTAL"),
            check_imports: set("RAVAC_CHECK_IMPORTS"),
            platform_system: env::var_os("RAVAC_PLATFORM_SYSTEM"),
            platform_deprecated: env::var_os("RAVAC_PLATFORM_DEPRECATED"),
            platform_listener_messages: env::var_os("RAVAC_PLATFORM_LISTENER_MESSAGES"),
            platform_message_keys: env::var_os("RAVAC_PLATFORM_MESSAGES")
                .is_some_and(|mode| mode == "keys"),
        }
    })
}

/// Options read from the command line, before validation.
pub struct Options<'a> {
    /// `--release` values with their argument ranges. They apply after the other options.
    pub release_options: Vec<(std::ops::Range<usize>, &'a str)>,
    /// Indices of operands that are not `.java` files.
    pub class_operands: Vec<usize>,
    pub processing: processing::Processing<'a>,
    pub encoding_name: &'a str,
    pub explicit_dest: bool,
    pub print_source: bool,
    pub dest: PathBuf,
    pub header_dir: Option<PathBuf>,
    pub full_headers: bool,
    pub inputs: Vec<PathBuf>,
    /// The file behind each of `inputs`. `None` for a class name.
    pub files: Vec<Option<std::fs::Metadata>>,
    /// An option value or source file was invalid. Like javac, reading stopped there with the
    /// error printed, and the options before it are still validated.
    pub fault: bool,
    /// The help or the version was printed, so there may be nothing to compile.
    pub informed: bool,
    pub draw_diagnostics: bool,
    pub lint: lint::Lint,
    pub emit_parameters: bool,
    pub package_info_always: bool,
    pub dump_modifiers: Option<String>,
    pub verbose_resolution: compile::resolution::Options,
    pub deduplicate_lambdas: bool,
    pub dump_lambda_deduplication: bool,
    pub debug: classfile::DebugOptions,
    pub module_names: Option<&'a str>,
    pub module_options: classpath::ModuleOptions,
    pub paths: Vec<PathBuf>,
    pub source_roots: Option<Vec<PathBuf>>,
    /// Index of the first class path option. Path checks follow the option order.
    pub class_path_pos: Option<usize>,
    pub module_path_pos: Option<usize>,
    pub source_path_pos: Option<usize>,
    pub emit_implicit: bool,
    pub prefer_source: bool,
    pub concat_mode: Option<compile::ConcatMode>,
    pub fail_complete: Option<String>,
    pub expected: diagnostics::keys::ExpectedKeys,
    pub versions: versions::VersionOptions<'a>,
    pub stop: phases::StopPolicy,
    pub policy: Option<phases::Policy>,
    pub explicit_system: bool,
    pub null_check_outer_this: Option<bool>,
    pub optimize_outer_this: bool,
    /// Run by the platform host for another `--release`.
    pub from_provider: bool,
    pub platform: Option<PathBuf>,
    pub analyzers: lint::Analyzers,
    pub module_version: Option<String>,
}

impl<'a> Options<'a> {
    /// Reads `arguments`. `Ok(Err(code))` means exit with `code`, after printing help, the version
    /// or an error.
    pub fn parse(
        arguments: &'a [OsString],
        vm: &'a [OsString],
        nested: bool,
    ) -> Result<std::result::Result<Self, ExitCode>> {
        let mut release_options = vec![];
        let mut class_operands = vec![];
        if arguments.iter().any(|a| a == "-XDrawDiagnostics") || !crate::messages::available() {
            console::set_raw();
        }
        let mut args = arguments.iter();
        let mut processing = processing::Processing::new(vm);
        let mut encoding_name = "UTF-8";
        let mut explicit_dest = false;
        let mut print_source = false;
        let mut dest = PathBuf::from(".");
        let mut header_dir = None;
        let mut full_headers = false;
        let mut inputs = vec![];
        let mut files = vec![];
        let mut draw_diagnostics = console::raw();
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
        let mut module_names = None;
        let mut module_options = classpath::ModuleOptions::default();
        let mut paths: Vec<_> = env::split_paths(&arguments::default_class_path()).collect();
        let mut source_roots = None;
        let mut class_path_pos = None;
        let mut module_path_pos = None;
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
        let provider_system = self::env().platform_system.clone();
        let from_provider = provider_system.is_some();
        let mut platform = provider_system
            .or_else(|| env::var_os("JAVA_HOME"))
            .map(PathBuf::from);
        let mut analyzers = lint::Analyzers::default();
        let mut module_version = None;
        let (mut help_shown, mut version_shown) = (false, false);
        // Nested module compilations share the driver's console. Opening
        // -Xstdout again would truncate diagnostics from earlier rounds.
        let inherit_output = nested || from_provider;
        // After `-Xstdout` javac writes the help and the version to the file as well.
        let mut redirected = false;
        // javac checks a source file when it reads the argument. The files are read ahead here.
        let mut stats = crate::map_source_files(arguments.len(), |i| {
            Ok(is_source(&arguments[i]).then(|| std::fs::metadata(&arguments[i]).ok()))
        })?;
        let mut fault = false;
        // Reports a bad option value or source file and stops reading.
        macro_rules! invalid {
            ($key:expr $(, $arg:expr)*) => {{
                let _ = command_error($key, &[$(&$arg),*]);
                fault = true;
                break;
            }};
        }
        // The next argument as the value of the option javac calls `$option`.
        macro_rules! value {
            ($option:expr) => {
                match args.next() {
                    Some(value) => value,
                    None => invalid!("compiler.err.req.arg", $option),
                }
            };
        }
        macro_rules! text {
            ($option:expr) => {
                value!($option).to_str().ok_or(NOT_UNICODE)?
            };
        }
        while let Some(arg) = args.next() {
            let start = arguments.len() - args.len() - 1;
            if arg == "-d" {
                explicit_dest = true;
                dest = value!("-d").into();
            } else if arg == "-printsource"
                || arg
                    .to_str()
                    .is_some_and(|s| s.split('=').next() == Some("-XD-printsource"))
            {
                print_source = true;
            } else if arg == "-Xmaxerrs" || arg == "-Xmaxwarns" {
                let limit = value!(arg.to_string_lossy()).to_string_lossy();
                let limit = diagnostics::DiagnosticLimit::parse(&limit);
                if arg == "-Xmaxerrs" {
                    lint.error_limit = limit;
                } else {
                    lint.warning_limit = limit;
                }
            } else if arg == "-encoding" {
                encoding_name = text!("-encoding");
            } else if arg == "--should-stop"
                || arg
                    .to_str()
                    .is_some_and(|s| s.starts_with("--should-stop="))
            {
                let value = match arg.to_str().and_then(|s| s.strip_prefix("--should-stop=")) {
                    Some(value) => value,
                    None => text!("--should-stop"),
                };
                for option in value.split(';') {
                    stop.set(option.trim())?;
                }
            } else if let Some(option) =
                arg.to_str().and_then(|s| s.strip_prefix("-XDshould-stop."))
            {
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
            } else if arg == "--diags"
                || arg.to_str().is_some_and(|s| {
                    s.starts_with("--diags=") || s.starts_with("-XDdiags.formatterOptions=")
                })
            {
                let hidden = arg.to_str().and_then(|s| s.strip_prefix("-XDdiags."));
                let attached = arg.to_str().and_then(|s| s.strip_prefix("--diags="));
                let options = match hidden.or(attached) {
                    Some(options) => options,
                    None => text!("--diags"),
                };
                // Only `--diags` takes several options.
                for option in options.split(|c| c == ';' && hidden.is_none()) {
                    if let Some(value) = option.strip_prefix("layout=") {
                        lint.layout = Some(diagnostics::layout::Layout::parse(value)?);
                    } else if let Some(value) = option.strip_prefix("formatterOptions=") {
                        // Like javac's `RichConfiguration`, which ignores other flags.
                        let formatter = lint
                            .formatter
                            .insert(diagnostics::names::FormatterOptions::new(draw_diagnostics));
                        for flag in value.split(',') {
                            match flag {
                                "disambiguateTvars" => formatter.disambiguate_tvars = true,
                                "-disambiguateTvars" => formatter.disambiguate_tvars = false,
                                "where" => formatter.where_clauses = true,
                                "-where" => formatter.where_clauses = false,
                                "simpleNames" => formatter.simple_names = true,
                                "-simpleNames" => formatter.simple_names = false,
                                _ => {}
                            }
                        }
                    } else {
                        return Err(format!("unsupported option '--diags={option}'"));
                    }
                }
            } else if arg == "-XDrawDiagnostics" {
                draw_diagnostics = true;
            } else if arg == "--module" || arg == "-m" {
                module_names = Some(text!("--module"));
            } else if let Some(names) = arg.to_str().and_then(|s| s.strip_prefix("--module=")) {
                module_names = Some(names);
            } else if arg == "--module-source-path"
                || arg
                    .to_str()
                    .is_some_and(|s| s.starts_with("--module-source-path="))
            {
                let inline = arg
                    .to_str()
                    .and_then(|s| s.strip_prefix("--module-source-path="));
                let value = match inline {
                    Some(value) => value,
                    None => text!("--module-source-path"),
                };
                if let Err(message) = module_options
                    .module_source_path
                    .get_or_insert_with(Default::default)
                    .add(value)
                {
                    diagnosticln!("error: {message}\n{}", crate::messages::usage());
                    fault = true;
                    break;
                }
            } else if arg == "-sourcepath" || arg == "--source-path" {
                source_roots =
                    Some(env::split_paths(value!("--source-path")).collect::<Vec<_>>());
                source_path_pos.get_or_insert(start);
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
                        return Ok(Err(ExitCode::from(2)));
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
            } else if arg
                .to_str()
                .is_some_and(|s| s.split('=').next() == Some("-XDignore.symbol.file"))
            {
                lint.ignore_symbol_file = true;
            } else if arg == "--enable-preview" {
                versions.preview = true;
            } else if let Some(mode) = arg
                .to_str()
                .and_then(|s| s.strip_prefix("-Xpkginfo:"))
                .filter(|mode| matches!(*mode, "always" | "legacy" | "nonempty"))
            {
                package_info_always = mode == "always";
            } else if arg == "-parameters" {
                emit_parameters = true;
            } else if arg == "-bootclasspath" || arg == "--boot-class-path" {
                module_options.boot_path = env::split_paths(value!("--boot-class-path")).collect();
                module_options.boot_path_pos.get_or_insert(start);
            } else if let Some(path) = arg.to_str().and_then(|s| s.strip_prefix("--boot-class-path=")) {
                module_options.boot_path = env::split_paths(path).collect();
                module_options.boot_path_pos.get_or_insert(start);
            } else if let Some(path) = arg.to_str().and_then(|s| s.strip_prefix("-Xbootclasspath:")) {
                module_options.boot_path = env::split_paths(path).collect();
                module_options.xboot_path_pos.get_or_insert(start);
            } else if arg == "-cp" || arg == "-classpath" || arg == "--class-path" {
                paths = env::split_paths(value!("--class-path")).collect();
                class_path_pos.get_or_insert(start);
            } else if let Some(path) = arg.to_str().and_then(|s| s.strip_prefix("--class-path=")) {
                class_path_pos.get_or_insert(start);
                paths = env::split_paths(path).collect();
            } else if arg == "--inherit-runtime-environment" {
                let options = match arguments::runtime_module_options(vm) {
                    Ok(options) => options,
                    Err(code) => return Ok(Err(code)),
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
                    None => text!(format_args!("--{}", option.trim_start_matches('-'))),
                };
                if option == "--release" {
                    release_options.push((start..arguments.len() - args.len(), value));
                    continue;
                }
                if let Err(error) = versions.set(option, value) {
                    diagnosticln!("error: {error}\n{}", crate::messages::usage());
                    fault = true;
                    break;
                }
            } else if arg == "--system" {
                explicit_system = true;
                platform = Some(PathBuf::from(value!("--system")));
            } else if let Some(path) = arg.to_str().and_then(|s| s.strip_prefix("--system=")) {
                explicit_system = true;
                platform = Some(PathBuf::from(path));
            } else if arg.to_str().is_some_and(|s| s == "-XDjavah:full" || s.starts_with("-XDjavah:full=")) {
                full_headers = true;
            } else if arg == "-h" {
                header_dir = Some(PathBuf::from(value!("-h")));
            } else if matches!(
                arg.to_str(),
                Some("--help" | "-help" | "-?" | "--help-extra" | "-X" | "--help-lint")
            ) {
                // Like javac, print once and compile any sources. The platform host passes the
                // option on to the compiler that already printed.
                if !std::mem::replace(&mut help_shown, true) && !inherit_output {
                    if redirected {
                        diagnosticln!("{USAGE}");
                    } else {
                        console::usage();
                    }
                }
                continue;
            } else if arg == "-version" || arg == "--version" {
                if !std::mem::replace(&mut version_shown, true) && !inherit_output {
                    // Build tools such as Maven read the javac version from the first word after
                    // `javac`.
                    let full = platform
                        .as_deref()
                        .and_then(classpath::platform_full_version)
                        .filter(|v| v.split('.').next() == Some(&versions.latest.to_string()));
                    let version = full.unwrap_or_else(|| versions.latest.to_string());
                    let line = format!("javac {version} (ravac {})", env!("CARGO_PKG_VERSION"));
                    if redirected {
                        diagnosticln!("{line}");
                    } else {
                        println!("{line}");
                    }
                }
                continue;
            } else if arg == "-Xstdout" {
                let file = Path::new(value!("-Xstdout"));
                if !inherit_output && let Err(error) = redirect_output(file) {
                    let reason = error.to_string();
                    let reason = reason.split(" (os error").next().unwrap_or_default();
                    let detail = format!("{} ({reason})", file.display());
                    invalid!("compiler.err.error.writing.file", file.display(), detail);
                }
                redirected = true;
                continue;
            } else if arg == "--disable-line-doc-comments" && versions.latest >= 23 {
                lint.disable_line_doc_comments = true;
            } else if arg
                .to_str()
                .is_some_and(|arg| lint.categories(arg, versions.latest))
            {
                processing.options.push(arg);
                continue;
            } else if match processing.option(arg, &mut args) {
                Ok(known) => known,
                Err(_) => {
                    fault = true;
                    break;
                }
            } {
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
                        | "--upgrade-module-path"
                        | "--module-version"
                        | "--add-reads"
                        | "--add-modules"
                        | "--limit-modules"
                        | "--add-exports"
                        | "--patch-module"
                ) || v.is_none() && k == "-p")
                    .then_some((k, v))
            }) {
                let value = match inline {
                    Some(v) => v,
                    None => text!(if option == "-p" { "--module-path" } else { option }),
                };
                if matches!(option, "--add-modules" | "--limit-modules") && value.trim_matches(',').is_empty() {
                    let message = if value.is_empty() {
                        msg!("compiler.err.no.value.for.option", option)
                    } else {
                        msg!("compiler.err.bad.value.for.option", option, value)
                    };
                    diagnosticln!("error: {message}\n{}", crate::messages::usage());
                    fault = true;
                    break;
                }
                match option {
                    "--module-version" => {
                        if value.is_empty() {
                            invalid!("compiler.err.no.value.for.option", option);
                        }
                        if !module::valid_version(value) {
                            invalid!("compiler.err.bad.value.for.option", option, value);
                        }
                        module_version = Some(value.to_owned());
                    }
                    _ => {
                        if matches!(option, "-p" | "--module-path" | "--upgrade-module-path") {
                            module_path_pos.get_or_insert(start);
                        }
                        module_options.set_graph_option(option, value)?
                    }
                }
            } else if arg.to_str().is_some_and(|s| {
                s == "-Xdoclint"
                    || s.starts_with("-Xdoclint:")
                    || s.starts_with("-Xdoclint/package:")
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
            } else if let Some(file) = stats[start]
                .take()
                .filter(|_| !arg.to_str().is_some_and(unsupported))
            {
                let path = source_path(arg);
                match file {
                    None => invalid!("compiler.err.file.not.found", path.display()),
                    Some(file) if !file.is_file() => {
                        invalid!("compiler.err.file.not.file", path.display())
                    }
                    Some(file) => files.push(Some(file)),
                }
                inputs.push(path);
                continue;
            } else if arg.to_str().is_some_and(class_name) {
                class_operands.push(start);
                inputs.push(PathBuf::from(arg));
                files.push(None);
                continue;
            } else {
                let flag = arg.to_string_lossy();
                if unsupported(&flag) {
                    return Err(format!("unsupported option '{flag}'"));
                }
                return Ok(Err(command_error("compiler.err.invalid.flag", &[&flag])));
            }
            processing
                .options
                .extend(&arguments[start..arguments.len() - args.len()]);
        }
        Ok(Ok(Self {
            release_options,
            class_operands,
            processing,
            encoding_name,
            explicit_dest,
            print_source,
            dest,
            header_dir,
            full_headers,
            inputs,
            files,
            fault,
            informed: help_shown || version_shown,
            draw_diagnostics,
            lint,
            emit_parameters,
            package_info_always,
            dump_modifiers,
            verbose_resolution,
            deduplicate_lambdas,
            dump_lambda_deduplication,
            debug,
            module_names,
            module_options,
            paths,
            source_roots,
            class_path_pos,
            module_path_pos,
            source_path_pos,
            emit_implicit,
            prefer_source,
            concat_mode,
            fail_complete,
            expected,
            versions,
            stop,
            policy,
            explicit_system,
            null_check_outer_this,
            optimize_outer_this,
            from_provider,
            platform,
            analyzers,
            module_version,
        }))
    }
}
