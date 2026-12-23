use crate::syntax::Result;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Default)]
pub(crate) struct Processing<'a> {
    pub options: Vec<&'a OsString>,
    pub source_output: Option<&'a Path>,
    pub plugins: Vec<&'a str>,
    vm: &'a [OsString],
    mode: Option<&'a str>,
    requested: bool,
    processor_path: bool,
    processor_module_path: bool,
    print: bool,
}

impl<'a> Processing<'a> {
    pub fn new(vm: &'a [OsString]) -> Self {
        Self {
            vm,
            ..Self::default()
        }
    }

    pub fn accepts_class_names(&self) -> bool {
        self.print || self.requested || matches!(self.mode, Some("-proc:only" | "-proc:full"))
    }

    pub fn option(
        &mut self,
        arg: &'a OsString,
        args: &mut std::slice::Iter<'a, OsString>,
    ) -> std::result::Result<bool, ExitCode> {
        use crate::options::command_error;
        let Some(option) = arg.to_str() else {
            return Ok(false);
        };
        match option {
            "-proc:none" | "-proc:only" | "-proc:full" => self.mode = Some(option),
            "-processor"
            | "-processorpath"
            | "--processor-path"
            | "--processor-module-path"
            | "-s" => {
                self.processor_path |= matches!(option, "-processorpath" | "--processor-path");
                self.processor_module_path |= option == "--processor-module-path";
                self.requested |= option != "-s";
                let Some(value) = args.next() else {
                    let name = if option == "-processorpath" { "--processor-path" } else { option };
                    return Err(command_error("compiler.err.req.arg", &[&name]));
                };
                if option == "-s" {
                    self.source_output = Some(Path::new(value));
                }
                self.options.push(arg);
                self.options.push(value);
            }
            s if s.starts_with("-Xplugin:") => self.plugins.push(&s["-Xplugin:".len()..]),
            "-Xprint" => {
                self.print = true;
                self.options.push(arg);
            }
            "-XprintRounds"
            | "-XprintProcessorInfo"
            | "-XDaccessInternalAPI"
            | "-Xlint:processing"
            | "-Xlint:-processing" => self.options.push(arg),
            s if s.starts_with("-A") => {
                let key = s[2..].split('=').next().unwrap_or_default();
                if s.len() == 2 {
                    return Err(command_error("compiler.err.empty.A.argument", &[]));
                }
                if !key.split('.').all(crate::syntax::valid_identifier) {
                    return Err(command_error("compiler.err.invalid.A.key", &[&s]));
                }
                self.options.push(arg);
            }
            s if s.starts_with("--processor-path=")
                || s.starts_with("--processor-module-path=") =>
            {
                self.processor_path |= s.starts_with("--processor-path=");
                self.processor_module_path |= s.starts_with("--processor-module-path=");
                self.requested = true;
                self.options.push(arg);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn conflicting_paths(&self) -> bool {
        self.processor_path && self.processor_module_path
    }

    pub fn discover(&self, compiler: u8) -> bool {
        compiler < 23 && self.mode.is_none() && !self.requested && !self.print
    }

    /// `-proc:none`. javac then processes nothing, even with `-Xprint`.
    pub fn none(&self) -> bool {
        self.mode == Some("-proc:none")
    }

    pub fn enabled(&self) -> bool {
        if self.print {
            return true;
        }
        match self.mode {
            Some(mode) => mode != "-proc:none",
            None => self.requested,
        }
    }

    /// Whether `--processor-path` alone asks for processing and holds no processor. The host
    /// would then start a JVM to find that out. It still handles paths with anything unusual.
    pub fn finds_nothing(&self, target: u8) -> bool {
        let mut processor_path = None;
        let mut options = self.options.iter();
        while let Some(option) = options.next() {
            let Some(option) = option.to_str() else {
                return false;
            };
            match option {
                "-processorpath" | "--processor-path" => processor_path = options.next().map(|v| v.as_os_str()),
                "-processor" => return false,
                "-s" if !options.next().is_some_and(|dir| Path::new(dir).is_dir()) => return false,
                _ => {
                    if let Some(value) = option.strip_prefix("--processor-path=") {
                        processor_path = Some(value.as_ref());
                    }
                }
            }
        }
        let Some(processor_path) = processor_path else {
            return false;
        };
        if self.only() || self.processor_module_path || !self.plugins.is_empty()
            || provider_path_available(self.vm)
        {
            return false;
        }
        let paths: Vec<_> = std::env::split_paths(processor_path)
            .map(|path| if path.as_os_str().is_empty() { PathBuf::from(".") } else { path })
            .collect();
        paths.iter().all(|path| path.exists())
            && crate::classpath::ClassPath::new(paths, target).lacks_processor()
    }

    /// Like javac, -Xprint prints elements instead of generating class files.
    pub fn only(&self) -> bool {
        self.print || self.mode == Some("-proc:only")
    }

    pub fn run(&self, inputs: &[PathBuf], dest: &Path, scratch: &Scratch) -> Result<ExitCode> {
        let mode = if self.only() { "only" } else { "full" };
        host_status(
            self.host(mode, dest, scratch)?
                .arg(crate::versions::CURRENT.to_string())
                .args(inputs),
        )
    }

    pub fn check_plugins(
        &self,
        dest: &Path,
        raw: bool,
        lint: &mut crate::lint::Lint,
    ) -> Result<ExitCode> {
        let scratch = Scratch::new()?;
        let status = host_status(
            self.host("plugins", dest, &scratch)?
                .arg(raw.to_string())
                .args(&self.plugins),
        )?;
        if status != ExitCode::SUCCESS {
            return Ok(status);
        }
        let errors =
            fs::read_to_string(scratch.0.join("plugin-errors")).map_err(|e| e.to_string())?;
        for error in errors.split_terminator('\0') {
            if lint.error_count < lint.error_limit.0 {
                match error.strip_prefix('\u{1}') {
                    Some(name) => {
                        let key = "compiler.err.plugin.not.found";
                        diagnosticln!("{}", crate::messages::error_line(raw, key, &[&name]));
                    }
                    None => diagnosticln!("{error}"),
                }
            }
            lint.error_count += 1;
        }
        lint.print_counts();
        Ok(ExitCode::FAILURE)
    }

    pub fn platform<'b>(
        &self,
        spec: &str,
        arguments: impl Iterator<Item = &'b OsString>,
        inputs: &[PathBuf],
        dest: &Path,
    ) -> Result<ExitCode> {
        let scratch = Scratch::new()?;
        let mut cmd = self.host("platform", dest, &scratch)?;
        cmd.env_remove("CLASSPATH")
            .env_remove("JDK_JAVA_OPTIONS")
            .arg(spec)
            .arg(self.mode.unwrap_or(""))
            .arg(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg(inputs.len().to_string())
            .args(inputs)
            .arg(self.vm.len().to_string())
            .args(self.vm)
            .args(arguments);
        host_status(&mut cmd)
    }

    fn host(&self, mode: &str, dest: &Path, scratch: &Scratch) -> Result<Command> {
        let java = std::env::var_os("JAVA_HOME").map_or_else(
            || PathBuf::from("java"),
            |home| PathBuf::from(home).join("bin/java"),
        );
        let classes = host_classes(&java, scratch)?;
        let patch = format!("jdk.compiler={}", classes.display());
        let mut command = Command::new(java);
        command
            // Most hosts exit within a second, before optimized code pays for its compilation.
            // `-J` options come later and override this.
            .arg("-XX:TieredStopAtLevel=1")
            .args(self.vm)
            // Launching with -m would otherwise hide default roots from class-path
            // processors, including jdk.unsupported used by JMH.
            .args(["--add-modules", "ALL-DEFAULT"])
            .arg("--patch-module")
            .arg(&patch)
            .args(["-m", "jdk.compiler/ravac.host.ProcessorHost"])
            .arg(&scratch.0)
            .arg(mode)
            .arg((self.options.len() + 4).to_string())
            .arg("-classpath")
            .arg(crate::arguments::default_class_path())
            .arg("-d")
            .arg(dest)
            .args(&self.options);
        Ok(command)
    }
}

const HOST_SOURCES: [(&str, &str); 4] = [
    (
        "ProcessorHost.java",
        include_str!("processing/ProcessorHost.java"),
    ),
    (
        "PlatformHost.java",
        include_str!("processing/PlatformHost.java"),
    ),
    (
        "RoundCheck.java",
        include_str!("processing/RoundCheck.java"),
    ),
    (
        "ListenerModel.java",
        include_str!("processing/ListenerModel.java"),
    ),
];

// Select the API of the JVM running the host, independently of --release.
fn host_api(java: &Path) -> &'static str {
    let bin = if java.is_absolute() || java.components().count() > 1 {
        Some(java.to_path_buf())
    } else {
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(java))
                .find(|path| path.is_file())
        })
    };
    let version = bin
        .and_then(|bin| fs::canonicalize(bin).ok())
        .as_deref()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(crate::classpath::platform_version);
    if version == Some(11) {
        include_str!("processing/jdk11/HostApi.java")
    } else {
        include_str!("processing/HostApi.java")
    }
}

/// The compiled extension host. Compiling it starts a JVM of its own, so its classes are
/// cached per JDK and host source; without a known JDK it is compiled into `scratch`.
fn host_classes(java: &Path, scratch: &Scratch) -> Result<PathBuf> {
    let api = host_api(java);
    let Some(cached) = host_cache(java, api) else {
        compile_host(java, &scratch.0, api)?;
        return Ok(scratch.0.clone());
    };
    if cached.join("complete").is_file() {
        return Ok(cached);
    }
    let partial = cached.with_extension(format!("{}.partial", std::process::id()));
    let _ = fs::remove_dir_all(&partial);
    let built = fs::create_dir_all(&partial)
        .map_err(|e| e.to_string())
        .and_then(|()| compile_host(java, &partial, api))
        .and_then(|()| fs::write(partial.join("complete"), "").map_err(|e| e.to_string()));
    if built.is_err() {
        let _ = fs::remove_dir_all(&partial);
        compile_host(java, &scratch.0, api)?;
        return Ok(scratch.0.clone());
    }
    // Another compiler may have installed the same classes first.
    if fs::rename(&partial, &cached).is_err() {
        let _ = fs::remove_dir_all(&partial);
        if !cached.join("complete").is_file() {
            compile_host(java, &scratch.0, api)?;
            return Ok(scratch.0.clone());
        }
    }
    Ok(cached)
}

fn host_cache(java: &Path, api: &str) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let java = fs::canonicalize(java).ok()?;
    let home = java.parent()?.parent()?;
    let release = fs::read(home.join("release")).ok()?;
    let modules = fs::metadata(home.join("lib/modules")).ok()?;
    let mut hasher = crate::hash::FxHasher::default();
    java.hash(&mut hasher);
    release.hash(&mut hasher);
    modules.len().hash(&mut hasher);
    modules.modified().ok()?.hash(&mut hasher);
    HOST_SOURCES.hash(&mut hasher);
    api.hash(&mut hasher);
    let root = std::env::var_os("XDG_CACHE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    let dir = root.join("ravac/processor-host");
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("{:016x}", hasher.finish())))
}

fn compile_host(java: &Path, dir: &Path, api: &str) -> Result<()> {
    let mut sources = vec![];
    for (name, source) in HOST_SOURCES.into_iter().chain([("HostApi.java", api)]) {
        let path = dir.join(name);
        fs::write(&path, source).map_err(|e| e.to_string())?;
        sources.push(path);
    }
    let compiler = Command::new(java)
        .env_remove("JDK_JAVAC_OPTIONS")
        .env_remove("JDK_JAVA_OPTIONS")
        .args(["-m", "jdk.compiler/com.sun.tools.javac.Main", "-proc:none"])
        .arg("--patch-module")
        .arg(format!("jdk.compiler={}", dir.display()))
        .arg("-classpath")
        .arg(dir)
        .arg("-d")
        .arg(dir)
        .args(&sources)
        .status()
        .map_err(|e| format!("cannot compile compiler extension host: {e}"))?;
    if !compiler.success() {
        return Err("cannot compile compiler extension host".into());
    }
    Ok(())
}

pub fn provider_path_available(vm: &[OsString]) -> bool {
    fn changes_loader(arg: &str) -> bool {
        matches!(
            arg.split('=').next(),
            Some(
                "-cp"
                    | "-classpath"
                    | "--class-path"
                    | "-p"
                    | "--module-path"
                    | "--upgrade-module-path"
                    | "--patch-module"
                    | "-Djava.class.path"
            )
        ) || arg.starts_with("-Xbootclasspath/a:")
    }
    vm.iter().filter_map(|arg| arg.to_str()).any(changes_loader)
        || ["JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS"].iter().any(|name| {
            std::env::var(name).is_ok_and(|options| options.split_whitespace().any(changes_loader))
        })
}

fn host_status(command: &mut Command) -> Result<ExitCode> {
    crate::console::flush();
    let status = command
        .status()
        .map_err(|e| format!("cannot launch compiler extension host: {e}"))?;
    Ok(ExitCode::from(
        status
            .code()
            .and_then(|n| u8::try_from(n).ok())
            .unwrap_or(1),
    ))
}

pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Result<Self> {
        let mut dir = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        for i in 0u64.. {
            let path =
                std::env::temp_dir().join(format!("ravac-processing-{}-{i}", std::process::id()));
            match dir.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        unreachable!()
    }

    pub fn sources(&self) -> Result<Vec<PathBuf>> {
        let manifest = fs::read_to_string(self.0.join("sources")).map_err(|e| e.to_string())?;
        Ok(manifest.split_terminator('\0').map(PathBuf::from).collect())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
pub(crate) struct ListenerMessages(
    crate::hash::HashMap<PathBuf, Vec<(usize, bool, crate::diagnostics::keys::Message)>>,
);

impl ListenerMessages {
    pub fn read(&mut self, path: &Path) -> Result<()> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        let mut input = bytes.as_slice();
        fn word(input: &mut &[u8]) -> Result<usize> {
            let (bytes, rest) = input.split_first_chunk().ok_or("invalid listener record")?;
            *input = rest;
            Ok(u32::from_be_bytes(*bytes) as usize)
        }
        fn field(input: &mut &[u8]) -> Result<String> {
            let len = word(input)?;
            let bytes = input.split_off(..len).ok_or("invalid listener record")?;
            String::from_utf8(bytes.to_vec()).map_err(|e| e.to_string())
        }
        while !input.is_empty() {
            let pos = word(&mut input)?;
            let start = *input.split_off_first().ok_or("invalid listener record")? != 0;
            let path = PathBuf::from(field(&mut input)?);
            let key = field(&mut input)?;
            let message =
                crate::diagnostics::keys::Message::from(field(&mut input)?).with_raw(&key);
            self.0
                .entry(path.canonicalize().unwrap_or(path))
                .or_default()
                .push((pos, start, message));
        }
        Ok(())
    }

    pub fn needs_schedule(&self, werror: bool) -> bool {
        self.0
            .values()
            .flatten()
            .any(|(_, _, msg)| msg.is_error() || werror && !msg.is_note())
    }

    pub fn apply(
        &self,
        path: &Path,
        text: &crate::syntax::unicode::Translated,
        source: &mut crate::lint::SourceWarnings,
    ) {
        if self.0.is_empty() {
            return;
        }
        let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        if let Some(messages) = self.0.get(&path) {
            for (pos, start, message) in messages {
                if let Some(offset) = text.translated_offsets()(*pos) {
                    source.events.push(crate::lint::Warning {
                        offset,
                        kind: crate::lint::WarningKind::ProcessorMessage(*start, message.clone()),
                    });
                }
            }
        }
    }
}
