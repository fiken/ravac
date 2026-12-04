//! Felles hjelpere for integrasjonstestene. Hver testfil henter dem med `mod common;`.
#![allow(dead_code)]

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// Midlertidig arbeidsmappe som slettes når testen er ferdig.
pub struct Workspace(pub PathBuf);

impl Workspace {
    pub fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("ravac-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn jdk(tool: &str) -> Command {
    let executable = env::var_os("JAVA_HOME")
        .map(|home| PathBuf::from(home).join("bin").join(tool))
        .unwrap_or_else(|| tool.into());
    Command::new(executable)
}

pub fn ravac() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ravac"))
}

pub fn success(command: &mut Command) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|err| panic!("{command:?}: {err}"));
    assert!(
        output.status.success(),
        "{command:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

pub fn execute(classpath: &Path) -> Output {
    success(
        jdk("java")
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(classpath)
            .arg("demo.Main"),
    )
}

/// Kompilerer `demo.Main` med javac og ravac, kjører begge og krever lik standardutdata.
pub fn compare_program(name: &str, source: &str) -> Vec<u8> {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let ours = workspace.0.join("ours");
    let reference = workspace.0.join("reference");
    fs::create_dir(&reference).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .arg(&file),
    );
    success(ravac().arg("-d").arg(&ours).arg(&file));
    let output = execute(&ours).stdout;
    assert_eq!(output, execute(&reference).stdout);
    output
}

/// Kompilerer `file_name` med javac og ravac med `-XDrawDiagnostics` og krever lik
/// avslutningskode og rådiagnostikk.
pub fn compare_diagnostics(name: &str, file_name: &str, source: &str, flags: &[&str]) -> String {
    let workspace = Workspace::new(name);
    fs::write(workspace.0.join(file_name), source).unwrap();
    let mut outputs = vec![];
    for (out, mut compiler) in [("reference", jdk("javac")), ("ours", ravac())] {
        let output = compiler
            .current_dir(&workspace.0)
            .arg("-XDrawDiagnostics")
            .args(flags)
            .arg("-d")
            .arg(out)
            .arg(file_name)
            .output()
            .unwrap();
        outputs.push((
            output.status.success(),
            String::from_utf8(output.stderr).unwrap(),
        ));
    }
    assert_eq!(outputs[1], outputs[0]);
    outputs.pop().unwrap().1
}
