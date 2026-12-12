//! A build must not change when the reader of ravac's output goes away. javac's `PrintWriter`
//! ignores write errors.
#![cfg(unix)]
mod common;

use common::{Workspace, jdk, ravac};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Command, Stdio},
};

const WARNING: &str =
    "void m#() { new java.util.Date(#, 2, 3); java.util.List l = new java.util.ArrayList(); l.add(#); }";
const ERROR: &str = "int m#() { return missing#; }";

/// Writes `files` classes with `members` copies of `member` each. The diagnostics fill a pipe
/// many times over.
fn sources(workspace: &Workspace, files: usize, members: usize, member: &str) -> Vec<String> {
    fs::create_dir(workspace.0.join("p")).unwrap();
    (0..files)
        .map(|i| {
            let mut source = format!("package p;\npublic class C{i} {{\n");
            for k in 0..members {
                source += &format!("    {}\n", member.replace('#', &k.to_string()));
            }
            source += "}\n";
            let path = format!("p/C{i}.java");
            fs::write(workspace.0.join(&path), source).unwrap();
            path
        })
        .collect()
}

fn collect(root: &Path, dir: &Path, classes: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, classes);
        } else {
            let name = path.strip_prefix(root).unwrap().display().to_string();
            classes.insert(name, fs::read(&path).unwrap());
        }
    }
}

struct Build {
    code: Option<i32>,
    stderr: String,
    classes: BTreeMap<String, Vec<u8>>,
}

/// Compiles into `out`. With `close`, the read end of standard error closes after one line.
fn build(workspace: &Workspace, mut compiler: Command, out: &str, close: bool) -> Build {
    let mut child = compiler
        .current_dir(&workspace.0)
        .args(["--release", "21", "-d", out])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stderr.take().unwrap());
    let mut stderr = String::new();
    if close {
        reader.read_line(&mut stderr).unwrap();
    } else {
        reader.read_to_string(&mut stderr).unwrap();
    }
    drop(reader);
    let code = child.wait().unwrap().code();
    let mut classes = BTreeMap::new();
    collect(&workspace.0.join(out), &workspace.0.join(out), &mut classes);
    Build {
        code,
        stderr,
        classes,
    }
}

/// Compares a ravac build whose standard error closes early with one that is read to the end,
/// and with javac's exit code and class files.
fn compare(name: &str, jobs: &str, flags: &[&str], files: usize, members: usize, member: &str) {
    let workspace = Workspace::new(name);
    let files = sources(&workspace, files, members, member);
    let compiler = |mut command: Command| {
        command.env("RAVAC_JOBS", jobs).args(flags).args(&files);
        command
    };
    let reference = build(&workspace, compiler(jdk("javac")), "reference", false);
    let mut stats = compiler(ravac());
    stats.env("RAVAC_JOBS_STATS", "1");
    let read = build(&workspace, stats, "read", false);
    let closed = build(&workspace, compiler(ravac()), "closed", true);
    assert!(read.stderr.len() > 200_000, "{}", read.stderr.len());
    assert_eq!(read.stderr.contains(" ms, children ["), jobs != "1");
    assert!(!closed.stderr.is_empty());
    assert_eq!(closed.code, reference.code);
    assert_eq!(read.code, reference.code);
    assert!(closed.classes == read.classes, "class files differ");
    assert!(closed.classes.keys().eq(reference.classes.keys()));
    assert_eq!(closed.classes.is_empty(), member == ERROR);
    assert_eq!(closed.code, Some(i32::from(member == ERROR)));
}

const LINT: &[&str] = &["-Xlint:all", "-Xmaxwarns", "100000"];

#[test]
fn serial_build_ignores_closed_stderr() {
    compare("closed-stderr-serial", "1", LINT, 3, 100, WARNING);
}

#[test]
fn forked_build_ignores_closed_stderr() {
    compare("closed-stderr-forked", "3", LINT, 40, 10, WARNING);
}

/// Without lint options the bodies are deferred and their diagnostics held until the restart.
#[test]
fn failing_build_keeps_its_exit_code_with_closed_stderr() {
    let flags = &["-Xmaxerrs", "100000"];
    compare("closed-stderr-errors-serial", "1", flags, 40, 40, ERROR);
    compare("closed-stderr-errors-forked", "3", flags, 40, 40, ERROR);
}

#[test]
fn help_and_version_ignore_closed_stdout() {
    for option in ["--help", "--version", "-version"] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let status = ravac().arg(option).stdout(writer).status().unwrap();
        assert_eq!(status.code(), Some(0), "{option}");
    }
}

#[test]
fn build_runs_without_standard_streams() {
    let workspace = Workspace::new("closed-descriptors");
    let files = sources(&workspace, 3, 20, WARNING);
    for (close, out) in [("2>&-", "error"), (">&-", "output"), ("<&- >&- 2>&-", "all")] {
        let status = Command::new("sh")
            .current_dir(&workspace.0)
            .args(["-c", &format!("exec \"$0\" \"$@\" {close}")])
            .arg(env!("CARGO_BIN_EXE_ravac"))
            .args(LINT)
            .args(["--release", "21", "-d", out])
            .args(&files)
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(0), "{close}");
        let mut classes = BTreeMap::new();
        collect(&workspace.0.join(out), &workspace.0.join(out), &mut classes);
        assert_eq!(classes.len(), 3, "{close}");
    }
}
