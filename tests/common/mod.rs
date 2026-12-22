//! Shared integration test helpers, imported by each test file with `mod common;`.
#![allow(dead_code)]

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// Temporary work directory removed when the test finishes.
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

pub fn javac_major() -> u8 {
    let output = success(jdk("javac").arg("-version"));
    let version = std::str::from_utf8(&output.stdout).unwrap().trim();
    version
        .strip_prefix("javac ")
        .unwrap()
        .split(['.', '-'])
        .next()
        .unwrap()
        .parse()
        .unwrap()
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

/// `javap -v -p -c` output without the constant pool, file header or pool indices.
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

/// Compiles sources relative to the work directory with javac and ravac, runs `demo.Main` and
/// compares program output and `javap` for `classes`.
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

/// Like `compare_class_files` for one source, comparing only the instructions.
pub fn compare_instructions(name: &str, source: &str, classes: &[&str]) {
    let workspace = Workspace::new(name);
    fs::write(workspace.0.join("Main.java"), source).unwrap();
    let compile = |mut compiler: Command, out: &str| {
        success(compiler.current_dir(&workspace.0).args(["-d", out, "Main.java"]));
        workspace.0.join(out)
    };
    let reference = compile(jdk("javac"), "reference");
    let ours = compile(ravac(), "ours");
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    let code = |classes: &Path, class: &str| -> Vec<String> {
        let text = javap(classes, class);
        let lines = text.lines().filter(|line| {
            line.split_once(':')
                .is_some_and(|(pc, _)| pc.parse::<usize>().is_ok())
        });
        lines.map(str::to_owned).collect()
    };
    for class in classes {
        assert_eq!(code(&ours, class), code(&reference, class), "{class}");
    }
}

/// Compiles `demo.Main` with javac and ravac, runs both and compares standard output.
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
    success(
        ravac()
            .args(["--release", "21", "-d"])
            .arg(&ours)
            .arg(&file),
    );
    let output = execute(&ours).stdout;
    assert_eq!(output, execute(&reference).stdout);
    output
}

/// Compiles the sources with javac and ravac using `--release 21 -XDrawDiagnostics` and compares
/// exit codes and raw diagnostics.
pub fn compare_diagnostics(name: &str, sources: &[(&str, &str)], flags: &[&str]) -> String {
    compare_diagnostics_by(name, sources, flags, str::to_owned)
}

/// Like `compare_diagnostics`, after `normalize` has removed what varies between javac runs.
pub fn compare_diagnostics_by(
    name: &str,
    sources: &[(&str, &str)],
    flags: &[&str],
    normalize: fn(&str) -> String,
) -> String {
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
            normalize(&String::from_utf8_lossy(&output.stderr)),
        )
    };
    let reference = run(jdk("javac"), "reference");
    let ours = run(ravac(), "ours");
    assert_eq!(ours, reference);
    ours.1
}

const ENCLOSING_TYPES: &str = r#"
    static class Out<O> {
        O o;
        Out(O o) { this.o = o; }
        class Plain { O p = o; }
        class In<A> { O p = o; A a; In(A a) { this.a = a; } }
    }
    static <T> T last(T a, T b) { return b; }
    static <T> T id(T t) { return t; }
    static <T> T run(Supplier<T> s) { return s.get(); }
"#;

/// `demo.Main` with a generic class `Out` that has inner classes, and the given members.
pub fn enclosing_types(main: &str) -> String {
    format!("package demo;\nimport java.util.*;\nimport java.util.function.*;\npublic class Main {{{ENCLOSING_TYPES}{main}\n}}")
}
