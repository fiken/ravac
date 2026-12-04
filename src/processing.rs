use crate::syntax::Result;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Default)]
pub(crate) struct Processing<'a> {
    pub options: Vec<&'a OsString>,
    vm: Vec<&'a str>,
    mode: Option<&'a str>,
    requested: bool,
    print: bool,
}

impl<'a> Processing<'a> {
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
            "-processor" | "-processorpath" | "--processor-path" | "-s" => {
                self.requested |= option != "-s";
                self.options.push(arg);
                self.options.push(args.next().ok_or(crate::USAGE)?);
            }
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
            s if s.starts_with("--processor-path=") => {
                self.requested = true;
                self.options.push(arg);
            }
            s if s.starts_with("-J") && s.len() > 2 => self.vm.push(&s[2..]),
            _ => return Ok(false),
        }
        Ok(true)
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
        let java = std::env::var_os("JAVA_HOME").map_or_else(
            || PathBuf::from("java"),
            |home| PathBuf::from(home).join("bin/java"),
        );
        let host = scratch.0.join("ProcessorHost.java");
        fs::write(&host, include_str!("processing/ProcessorHost.java"))
            .map_err(|e| e.to_string())?;
        let status = Command::new(java)
            .args(&self.vm)
            .arg("--class-path")
            .arg(&scratch.0)
            .arg(host)
            .arg(&scratch.0)
            .arg(if self.only() { "only" } else { "full" })
            .arg((self.options.len() + 4).to_string())
            .arg("-classpath")
            .arg(std::env::var_os("CLASSPATH").unwrap_or_else(|| ".".into()))
            .arg("-d")
            .arg(dest)
            .args(&self.options)
            .args(inputs)
            .status()
            .map_err(|e| format!("cannot launch annotation processor host: {e}"))?;
        Ok(ExitCode::from(
            status
                .code()
                .and_then(|n| u8::try_from(n).ok())
                .unwrap_or(1),
        ))
    }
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
