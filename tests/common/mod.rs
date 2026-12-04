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

/// `javap -v -p -c` uten konstantpool, filhode og poolindekser.
pub fn javap(classes: &Path, class: &str) -> String {
    let output = success(
        jdk("javap")
            .args(["-v", "-p", "-c", "-cp"])
            .arg(classes)
            .arg(class),
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines = vec![];
    let mut pool = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if ["Classfile ", "Last modified", "SHA-256", "Compiled from"]
            .iter()
            .any(|p| trimmed.starts_with(p))
        {
            continue;
        }
        if line == "Constant pool:" {
            pool = true;
            continue;
        }
        if pool && line != "{" {
            continue;
        }
        pool = false;
        let words: Vec<_> = line
            .split_whitespace()
            .filter(|word| !word.starts_with('#'))
            .collect();
        lines.push(words.join(" "));
    }
    lines.join("\n")
}

/// Kompilerer kildene (stier under arbeidsmappen) med javac og ravac, kjører `demo.Main` og
/// krever lik utdata og lik `javap` for `classes`.
pub fn compare_class_files(name: &str, sources: &[(&str, &str)], classes: &[&str]) {
    let workspace = Workspace::new(name);
    for (path, source) in sources {
        let file = workspace.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let compile = |mut compiler: Command, out: &str| {
        success(
            compiler
                .current_dir(&workspace.0)
                .args(["--release", "21", "-d", out])
                .args(sources.iter().map(|(path, _)| path)),
        );
        workspace.0.join(out)
    };
    let reference = compile(jdk("javac"), "reference");
    let ours = compile(ravac(), "ours");
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    for class in classes {
        assert_eq!(javap(&ours, class), javap(&reference, class), "{class}");
    }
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

/// Kompilerer kildene med javac og ravac med `--release 21 -XDrawDiagnostics` og krever lik
/// avslutningskode og rådiagnostikk.
pub fn compare_diagnostics(name: &str, sources: &[(&str, &str)], flags: &[&str]) -> String {
    let workspace = Workspace::new(name);
    for (path, source) in sources {
        let file = workspace.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let run = |mut compiler: Command, out: &str| {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "-XDrawDiagnostics", "-d", out])
            .args(flags)
            .args(sources.iter().map(|(path, _)| path))
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let reference = run(jdk("javac"), "reference");
    let ours = run(ravac(), "ours");
    assert_eq!(ours, reference);
    ours.1
}
