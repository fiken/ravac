use crate::syntax::Result;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Default)]
pub(crate) struct Processing<'a> {
    pub options: Vec<&'a OsString>,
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
    ) -> Result<bool> {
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
                self.options.push(arg);
                self.options.push(args.next().ok_or(crate::USAGE)?);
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
            s if s.starts_with("-A") => self.options.push(arg),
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

    pub fn enabled(&self) -> bool {
        if self.print {
            return true;
        }
        match self.mode {
            Some(mode) => mode != "-proc:none",
            None => self.requested,
        }
    }

    /// Som javac skriver -Xprint ut elementene i stedet for å lage klassefiler.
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
                diagnosticln!("{error}");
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
        let host = scratch.0.join("ProcessorHost.java");
        fs::write(&host, include_str!("processing/ProcessorHost.java"))
            .map_err(|e| e.to_string())?;
        let platform = scratch.0.join("PlatformHost.java");
        fs::write(&platform, include_str!("processing/PlatformHost.java"))
            .map_err(|e| e.to_string())?;
        let check = scratch.0.join("RoundCheck.java");
        fs::write(&check, include_str!("processing/RoundCheck.java")).map_err(|e| e.to_string())?;
        let listener = scratch.0.join("ListenerModel.java");
        fs::write(&listener, include_str!("processing/ListenerModel.java"))
            .map_err(|e| e.to_string())?;
        let patch = format!("jdk.compiler={}", scratch.0.display());
        let compiler = Command::new(&java)
            .env_remove("JDK_JAVAC_OPTIONS")
            .args(["-m", "jdk.compiler/com.sun.tools.javac.Main", "-proc:none"])
            .arg("--patch-module")
            .arg(&patch)
            .arg("-classpath")
            .arg(&scratch.0)
            .arg("-d")
            .arg(&scratch.0)
            .arg(host)
            .arg(platform)
            .arg(check)
            .arg(listener)
            .status()
            .map_err(|e| format!("cannot compile compiler extension host: {e}"))?;
        if !compiler.success() {
            return Err("cannot compile compiler extension host".into());
        }
        let mut command = Command::new(java);
        command
            .args(self.vm)
            .arg("--patch-module")
            .arg(&patch)
            .args(["-m", "jdk.compiler/ravac.host.ProcessorHost"])
            .arg(&scratch.0)
            .arg(mode)
            .arg((self.options.len() + 4).to_string())
            .arg("-classpath")
            .arg(std::env::var_os("CLASSPATH").unwrap_or_else(|| ".".into()))
            .arg("-d")
            .arg(dest)
            .args(&self.options);
        Ok(command)
    }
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
    std::collections::HashMap<PathBuf, Vec<(usize, bool, crate::diagnostics::keys::Message)>>,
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
