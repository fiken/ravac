//! Utsatte metodekropper (`Source::defer_bodies`) med tvunget fork: resultatet skal være det
//! samme som uten utsettelse, også når kroppene gir feil eller varsler.
mod common;

use common::{Workspace, execute, jdk, ravac};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

struct Build {
    code: Option<i32>,
    stderr: String,
    classes: BTreeMap<String, Vec<u8>>,
}

fn build(workspace: &Workspace, mut compiler: Command, out: &str, files: &[&str]) -> Build {
    let output = compiler
        .current_dir(&workspace.0)
        .args(["--release", "21", "-d", out])
        .args(files)
        .output()
        .unwrap();
    let mut classes = BTreeMap::new();
    collect(&workspace.0.join(out), &workspace.0.join(out), &mut classes);
    Build {
        code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        classes,
    }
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

fn ravac_with(env: &[(&str, &str)]) -> Command {
    let mut command = ravac();
    command
        .env_remove("RAVAC_DEFER")
        .env("RAVAC_JOBS_STATS", "1");
    command.envs(env.iter().copied());
    command
}

/// Bygger med utsatte kropper og tre barn, uten utsettelse og serielt, og krever samme
/// avslutningskode, diagnoser og klassefiler, og samme avslutningskode og programutdata som
/// javac. Gir bygget med utsettelse og statistikken for det.
fn compare(name: &str, sources: &[(&str, &str)]) -> (Build, String) {
    let workspace = Workspace::new(name);
    for (path, source) in sources {
        let file = workspace.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let files: Vec<_> = sources.iter().map(|(path, _)| *path).collect();
    let mut deferred = build(
        &workspace,
        ravac_with(&[("RAVAC_JOBS", "3")]),
        "deferred",
        &files,
    );
    let (stats, stderr): (Vec<_>, Vec<_>) = deferred
        .stderr
        .lines()
        .partition(|line| line.starts_with("ravac-jobs:"));
    let stats = stats.join("\n");
    deferred.stderr = stderr.iter().map(|line| format!("{line}\n")).collect();
    for (env, out) in [
        (&[("RAVAC_JOBS", "3"), ("RAVAC_DEFER", "0")][..], "eager"),
        (&[("RAVAC_JOBS", "1")][..], "serial"),
    ] {
        let mut other = build(&workspace, ravac_with(env), out, &files);
        other.stderr = other
            .stderr
            .lines()
            .filter(|line| !line.starts_with("ravac-jobs:"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(deferred.code, other.code, "{out}");
        assert_eq!(deferred.stderr, other.stderr, "{out}");
        assert!(
            deferred.classes == other.classes,
            "{out}: klassefilene avviker"
        );
    }
    // Diagnosetekstene er ikke javacs uten `-XDrawDiagnostics`, som slår av utsettelsen.
    let reference = build(&workspace, jdk("javac"), "reference", &files);
    assert_eq!(deferred.code, reference.code);
    if deferred.code == Some(0) {
        assert_eq!(
            execute(&workspace.0.join("deferred")).stdout,
            execute(&workspace.0.join("reference")).stdout
        );
    }
    (deferred, stats)
}

fn deferred_count(stats: &str) -> usize {
    let line = stats
        .lines()
        .find(|line| line.contains("method bodies deferred"))
        .unwrap_or_else(|| panic!("ingen parsestatistikk:\n{stats}"));
    line.split(", ")
        .nth(1)
        .and_then(|part| part.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap()
}

/// Filer med metoder og konstruktører av flere slag; `extra` legges i `demo/Extra.java`.
fn sources(extra: &str) -> Vec<(String, String)> {
    let mut sources = vec![(
        "demo/Main.java".to_string(),
        r#"package demo;

import java.util.*;
import java.util.function.*;

public class Main {
    public static void main(String[] args) {
        List<String> out = new ArrayList<>();
        out.add(new Shapes.Circle(2).describe());
        out.add(new Counter(3).inner().next() + "");
        out.add(Util.join(List.of("a", "b"), s -> s.toUpperCase()));
        out.add(Color.RED.label() + new Generic<>(List.of(1, 2)).first());
        out.add(String.valueOf(new Shapes.Square().area()));
        System.out.println(String.join(",", out));
    }
}
"#
        .to_string(),
    )];
    for (name, body) in [
        (
            "Shapes",
            r#"abstract class Shapes {
    abstract double area();
    String describe() { return getClass().getSimpleName() + ":" + area(); }
    static class Circle extends Shapes {
        private final double r;
        Circle(double r) { this.r = r; }
        double area() { return Math.PI * r * r; }
    }
    static class Square extends Shapes {
        private final double side;
        Square() { this(3); }
        Square(double side) { super(); this.side = side; }
        double area() { return side * side; }
    }
}"#,
        ),
        (
            "Counter",
            r#"class Counter {
    private int value;
    Counter(int start) { value = start; }
    class Inner {
        Inner() { value++; }
        int next() { return value++; }
    }
    Inner inner() { return new Inner(); }
}"#,
        ),
        (
            "Util",
            r#"final class Util {
    private Util() {}
    static <T> String join(java.util.List<T> items, java.util.function.Function<T, String> f) {
        StringBuilder b = new StringBuilder();
        for (T item : items) {
            if (b.length() > 0) b.append('-');
            b.append(f.apply(item));
        }
        var result = b.toString();
        return switch (result.length()) { case 0 -> "none"; default -> result; };
    }
}"#,
        ),
        (
            "Color",
            r#"enum Color {
    RED("r"), GREEN("g");
    private final String code;
    Color(String code) { this.code = code; }
    String label() { return code + ordinal(); }
}"#,
        ),
        (
            "Generic",
            r#"class Generic<T extends Comparable<T>> {
    private final java.util.List<T> items;
    <C extends java.util.Collection<T>> Generic(C items) { this.items = new java.util.ArrayList<>(items); }
    T first() { return items.stream().min(Comparable::compareTo).orElseThrow(); }
}"#,
        ),
    ] {
        sources.push((
            format!("demo/{name}.java"),
            format!("package demo;\n\n{body}\n"),
        ));
    }
    sources.push((
        "demo/Extra.java".into(),
        format!("package demo;\n\n{extra}\n"),
    ));
    sources
}

fn run(name: &str, extra: &str) -> (Build, String) {
    let sources = sources(extra);
    let borrowed: Vec<_> = sources
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    compare(name, &borrowed)
}

#[test]
fn deferred_bodies_compile_like_eager_parsing() {
    let (build, stats) = run(
        "deferred_clean",
        "class Extra { int twice(int x) { return 2 * x; } Extra() { super(); } }",
    );
    assert_eq!(build.code, Some(0));
    assert!(deferred_count(&stats) > 10, "{stats}");
    assert!(!stats.contains("restarted"), "{stats}");
}

#[test]
fn syntax_error_in_deferred_body_reports_like_eager_parsing() {
    let (build, stats) = run(
        "deferred_syntax",
        "class Extra { int twice(int x) { int y = ; return 2 * x } }",
    );
    assert_eq!(build.code, Some(1));
    assert!(build.classes.is_empty());
    assert!(build.stderr.contains("error:"), "{}", build.stderr);
    assert!(stats.contains("method bodies deferred"), "{stats}");
}

#[test]
fn missing_type_in_deferred_body_reports_like_eager_parsing() {
    let (build, stats) = run(
        "deferred_missing",
        "class Extra { Object make() { Missing m = null; java.util.List<Gone> g = null; return m; } }",
    );
    assert_eq!(build.code, Some(1));
    assert!(
        build.stderr.contains("cannot find symbol"),
        "{}",
        build.stderr
    );
    assert!(deferred_count(&stats) > 10, "{stats}");
    assert!(stats.contains("restarted"), "{stats}");
}

#[test]
fn warnings_from_deferred_bodies_match_eager_parsing() {
    let (build, stats) = run(
        "deferred_warnings",
        r#"class Extra {
    Extra() { Thread.currentThread().stop(); }
    Object gone() { return new Integer(5); }
    @SuppressWarnings("rawtypes") java.util.List raw() { return new java.util.ArrayList(); }
    void unchecked(java.util.List list) { list.add("x"); }
    void synchronize(Integer lock) { synchronized (lock) { lock.hashCode(); } }
}"#,
    );
    assert_eq!(build.code, Some(0));
    assert!(build.stderr.contains("warning:"), "{}", build.stderr);
    assert!(build.stderr.contains("Note:"), "{}", build.stderr);
    assert!(deferred_count(&stats) > 10, "{stats}");
}

/// Barna skriver klassefiler før forelderen vet at bygget feiler. Da skal også katalogene
/// de laget, bort, som ved seriell kjøring.
#[test]
fn failed_forked_build_leaves_no_package_directories() {
    let workspace = Workspace::new("deferred_failed_build_directories");
    let mut files = Vec::new();
    for i in 0..40 {
        let path = format!("p/q/F{i}.java");
        let source =
            format!("package p.q;\npublic class F{i} {{ int m(int x) {{ return x + {i}; }} }}\n");
        fs::create_dir_all(workspace.0.join("p/q")).unwrap();
        fs::write(workspace.0.join(&path), source).unwrap();
        files.push(path);
    }
    fs::write(
        workspace.0.join("p/q/Broken.java"),
        "package p.q;\nclass Broken { int b() { Missing m = null; return 0; } }\n",
    )
    .unwrap();
    files.push("p/q/Broken.java".into());
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    for (env, out) in [
        (&[("RAVAC_JOBS", "3")][..], "deferred"),
        (&[("RAVAC_JOBS", "3"), ("RAVAC_DEFER", "0")][..], "eager"),
        (&[("RAVAC_JOBS", "1")][..], "serial"),
    ] {
        fs::create_dir_all(workspace.0.join(out).join("kept")).unwrap();
        let result = build(&workspace, ravac_with(env), out, &files);
        assert_eq!(result.code, Some(1), "{out}");
        let left: Vec<_> = fs::read_dir(workspace.0.join(out))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["kept"], "{out}");
    }
}
