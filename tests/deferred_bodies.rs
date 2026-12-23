//! Deferred method bodies (`Source::defer_bodies`) with forced fork must match eager compilation,
//! including errors and warnings from bodies.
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

/// Compares exit codes, diagnostics and class files for deferred three-child, eager and serial
/// builds. Checks exit code and program output against javac. Returns the deferred build and its
/// statistics.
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
    assert_children_succeeded(&deferred, &stats);
    deferred.stderr = stderr.iter().map(|line| format!("{line}\n")).collect();
    for (env, out) in [
        (&[("RAVAC_JOBS", "3"), ("RAVAC_DEFER", "0")][..], "eager"),
        (&[("RAVAC_JOBS", "1")][..], "serial"),
    ] {
        let mut other = build(&workspace, ravac_with(env), out, &files);
        assert_children_succeeded(&other, &other.stderr);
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
            "{out}: class files differ"
        );
    }
    // Diagnostic text differs from javac without `-XDrawDiagnostics`, which disables deferral.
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

/// In a successful build, a crashed child leaves its files to the parent. The output stays the same
/// and only time is lost. A restart kills the children of earlier rounds.
fn assert_children_succeeded(build: &Build, stats: &str) {
    if build.code != Some(0) {
        return;
    }
    if let Some(line) = stats.lines().rfind(|line| line.contains("abnormal exits")) {
        assert!(line.ends_with("abnormal exits 0"), "{line}");
    }
}

fn deferred_count(stats: &str) -> usize {
    let line = stats
        .lines()
        .find(|line| line.contains("method bodies deferred"))
        .unwrap_or_else(|| panic!("missing parser statistics:\n{stats}"));
    line.split(", ")
        .nth(1)
        .and_then(|part| part.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap()
}

/// Files with several kinds of methods and constructors. Place `extra` in `demo/Extra.java`.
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
fn grouped_name_qualifiers_do_not_restart_deferred_builds() {
    let (build, stats) = run(
        "deferred_qualifiers",
        r#"class Extra {
            String text;
            int size(String value) { return (value).length(); }
            Runnable printer(Extra e) { return ((e.text))::trim; }
            int own() { return (this.text).length() + (Extra.this.text).length(); }
            int element(Extra[] all, int i) { return (all[i].text).length() + ((String) (all[i].text)).length(); }
        }"#,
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
fn statement_cut_off_in_deferred_body_reports_like_eager_parsing() {
    for (i, extra) in [
        "class Extra { int twice(int x) { if (x > 0) } int thrice(int x) { return 3 * x; } }",
        "class Extra { int twice(int x) { return 2 * x; } void last() { x: } }",
        "class Extra { int twice(int x) { do } }",
        "class Extra { int twice(int x) { return 2 * x; } void last() { if (true)",
    ]
    .iter()
    .enumerate()
    {
        let (build, _) = run(&format!("deferred_cut_off_{i}"), extra);
        assert_eq!(build.code, Some(1));
        assert!(build.classes.is_empty());
        assert!(build.stderr.contains("error:"), "{}", build.stderr);
    }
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
    assert_eq!(stats.matches("ravac-jobs: returned").count(), 2, "{stats}");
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

/// The parent reports proprietary classes in imports and declarations, and the children those in
/// bodies. Each reference warns once, in javac's order, and the file stays clean.
#[test]
fn proprietary_warnings_from_deferred_bodies_are_reported_once() {
    let (build, stats) = run(
        "deferred_proprietary",
        r#"import sun.misc.Unsafe;

class Extra {
    static final Unsafe UNSAFE = Unsafe.getUnsafe();
    Unsafe load(Object o) throws Exception {
        java.lang.reflect.Field f = Unsafe.class.getDeclaredField("theUnsafe");
        return o == null ? Unsafe.getUnsafe() : (Unsafe) f.get(null);
    }
}"#,
    );
    assert_eq!(build.code, Some(0));
    let lines: Vec<_> = build
        .stderr
        .lines()
        .filter(|line| line.contains("internal proprietary API"))
        .filter_map(|line| line.split(": warning:").next()?.rsplit(':').next())
        .collect();
    assert_eq!(lines, ["3", "6", "6", "7", "8", "9", "9"], "{}", build.stderr);
    assert!(build.stderr.contains("7 warnings"), "{}", build.stderr);
    assert!(deferred_count(&stats) > 10, "{stats}");
    assert!(!stats.contains("restarted"), "{stats}");
    assert!(stats.contains("clean 7/7 files"), "{stats}");
}

/// Children write class files before the parent knows the build failed. Remove the directories they
/// created too, matching serial compilation.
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

/// Serial builds with deferred bodies write clean files' classes as they finish. Failed builds must
/// leave the output directory untouched. A phase schedule (Lower error) must write the same classes
/// as eager compilation.
#[test]
fn serial_build_writes_early_and_leaves_failed_output_untouched() {
    let workspace = Workspace::new("deferred_serial_stream");
    let source = |i: usize, extra: &str| {
        format!(
            "package p;\npublic class F{i} {{\n    int m(int x) {{ return x + F{}.n(); }}\n    static int n() {{ return {i}; }}\n    Runnable r() {{ return new Runnable() {{ public void run() {{ class L {{ int v = {i}; }} System.out.println(new L().v); }} }}; }}\n    int sw(E e) {{ switch (e) {{ case A: return 1; default: return 2; }} }}\n    enum E {{ A, B }}\n{extra}}}\n",
            (i + 1) % 40
        )
    };
    let write = |broken: Option<(usize, &str)>| {
        fs::create_dir_all(workspace.0.join("p")).unwrap();
        for i in 0..40 {
            let extra = broken.filter(|b| b.0 == i).map_or("", |b| b.1);
            fs::write(workspace.0.join(format!("p/F{i}.java")), source(i, extra)).unwrap();
        }
    };
    let files: Vec<_> = (0..40).map(|i| format!("p/F{i}.java")).collect();
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let serial = &[("RAVAC_JOBS", "1")][..];
    let eager = &[("RAVAC_JOBS", "1"), ("RAVAC_DEFER", "0")][..];
    let old = |out: &str| {
        fs::create_dir_all(workspace.0.join(out).join("p")).unwrap();
        for name in ["F3.class", "F38.class", "F3$E.class"] {
            fs::write(workspace.0.join(out).join("p").join(name), b"old").unwrap();
        }
    };

    write(Some((35, "    int bad() { return \"x\"; }\n")));
    for (env, out) in [(serial, "failed"), (eager, "failed-eager")] {
        old(out);
        let result = build(&workspace, ravac_with(env), out, &files);
        assert_eq!(result.code, Some(1), "{out}");
        let names: Vec<_> = result.classes.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            ["p/F3$E.class", "p/F3.class", "p/F38.class"],
            "{out}"
        );
        assert!(result.classes.values().all(|bytes| bytes == b"old"));
    }

    // The error occurs in Lower, so javac and ravac write classes from the preceding files.
    write(Some((
        20,
        "    class I { I(int a) {} }\n    static class S extends I { S() { super(1); } }\n",
    )));
    old("lower");
    old("lower-eager");
    let lower = build(&workspace, ravac_with(serial), "lower", &files);
    let lower_eager = build(&workspace, ravac_with(eager), "lower-eager", &files);
    assert_eq!(lower.code, Some(1));
    assert!(lower.stderr.contains("restarted"), "{}", lower.stderr);
    assert!(lower.classes.len() > 3, "{:?}", lower.classes.keys());
    assert_eq!(
        lower.classes.keys().collect::<Vec<_>>(),
        lower_eager.classes.keys().collect::<Vec<_>>()
    );
    assert!(lower.classes == lower_eager.classes);

    write(None);
    old("clean");
    old("clean-eager");
    let clean = build(&workspace, ravac_with(serial), "clean", &files);
    let clean_eager = build(&workspace, ravac_with(eager), "clean-eager", &files);
    assert_eq!(clean.code, Some(0), "{}", clean.stderr);
    assert!(!clean.stderr.contains("restarted"), "{}", clean.stderr);
    assert!(clean.classes.len() > 150, "{}", clean.classes.len());
    assert!(clean.classes.values().all(|bytes| bytes != b"old"));
    assert!(clean.classes == clean_eager.classes);
}

/// Children print unchecked warnings with types and send the text to the parent. The output must
/// match serial compilation while the files stay clean.
#[test]
fn unchecked_warnings_from_children_match_serial() {
    let workspace = Workspace::new("forked_unchecked_warnings");
    let mut files = Vec::new();
    fs::create_dir_all(workspace.0.join("p")).unwrap();
    for i in 0..12 {
        let path = format!("p/U{i}.java");
        let source = format!(
            r#"package p;

import java.util.*;

public class U{i} implements java.io.Serializable {{
    List raw = new ArrayList();
    Map<String, ? extends Number> wild = new HashMap<>();
    static class Box<T> {{ Box(T value) {{}} }}
    static <T> void many(T... values) {{}}
    static <T extends Comparable<T>> void sort(List<T> list) {{}}
    void varargs(List<String>... lists) {{}}
    @SuppressWarnings("unchecked") <T> T quiet(Object o) {{ return (T) o; }}
    <T> T cast(Object o) {{ return (T) o; }}
    List<String> assign() {{ List list = raw; return list; }}
    void call() {{ raw.add("x{i}"); }}
    void array() {{ many(new ArrayList<String>(), new ArrayList<String>()); }}
    void invoke() {{ sort(raw); }}
    void captured() {{ Map<String, Integer> m = (Map<String, Integer>) wild; }}
    void anonymous() {{ new Box<List<String>>(raw) {{}}; }}
    void field() {{ U{i} u = new U{i}(); List l = u.raw; l.add(1); }}
}}
"#
        );
        fs::write(workspace.0.join(&path), source).unwrap();
        files.push(path);
    }
    let flags = [
        "-Xlint:unchecked",
        "-Xlint:rawtypes",
        "-Xlint:serial",
        "-Xlint:varargs",
    ];
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let run = |jobs, out| {
        let mut compiler = ravac_with(&[("RAVAC_JOBS", jobs)]);
        compiler.args(flags);
        let mut result = build(&workspace, compiler, out, &files);
        let (stats, stderr): (Vec<_>, Vec<_>) = result
            .stderr
            .lines()
            .partition(|line| line.starts_with("ravac-jobs:"));
        let stats = stats.join("\n");
        let stderr = stderr.iter().map(|line| format!("{line}\n")).collect();
        result.stderr = stderr;
        (result, stats)
    };
    let (forked, stats) = run("3", "forked");
    let (serial, _) = run("1", "serial");
    assert_eq!(forked.code, Some(0), "{}", forked.stderr);
    assert!(forked.stderr.contains("[unchecked]"), "{}", forked.stderr);
    assert_eq!(forked.stderr, serial.stderr);
    assert!(forked.classes == serial.classes, "class files differ");
    assert!(stats.contains("clean 12/12 files"), "{stats}");
}

#[test]
fn this_escape_with_werror_replays_ordered_outputs_only_on_failure() {
    let workspace = Workspace::new("forked_this_escape");
    let files = ["First.java", "Middle.java", "Last.java"];
    for warning in [false, true] {
        for file in files {
            let name = file.trim_end_matches(".java");
            let call = if warning && name == "Middle" { "hook();" } else { "" };
            fs::write(workspace.0.join(file), format!(
                "public class {name} {{ public {name}() {{ {call} }} public void hook() {{}} public native int f(); }}"
            )).unwrap();
        }
        let run = |jobs| {
            let mut compiler = ravac_with(&[("RAVAC_JOBS", jobs)]);
            let out = format!("out-{jobs}-{warning}");
            let headers = format!("headers-{jobs}-{warning}");
            compiler.args(["-h", &headers, "-Werror", "-Xlint:this-escape"]);
            let mut result = build(&workspace, compiler, &out, &files);
            let dir = workspace.0.join(headers);
            collect(&dir, &dir, &mut result.classes);
            if jobs == "3" && !warning {
                assert!(result.stderr.contains("clean 3/3 files"), "{}", result.stderr);
            }
            result.stderr = result.stderr.lines().filter(|s| !s.starts_with("ravac-jobs:"))
                .map(|s| format!("{s}\n")).collect();
            result
        };
        let serial = run("1");
        let parallel = run("3");
        assert_eq!(parallel.code, Some(i32::from(warning)), "{}", parallel.stderr);
        assert_eq!(parallel.code, serial.code);
        assert_eq!(parallel.stderr, serial.stderr);
        assert!(parallel.classes == serial.classes, "classes or headers differ");
        assert_eq!(parallel.classes.contains_key("Last.class"), !warning);
        assert_eq!(parallel.classes.contains_key("Last.h"), !warning);
        if !warning {
            fs::create_dir_all(workspace.0.join("blocked/Middle.h")).unwrap();
            let mut compiler = ravac_with(&[("RAVAC_JOBS", "3")]);
            compiler.args(["-h", "blocked", "-Werror", "-Xlint:this-escape"]);
            let failed = build(&workspace, compiler, "partial", &files);
            assert_eq!(failed.code, Some(1), "{}", failed.stderr);
            assert!(failed.stderr.contains("Middle.h"), "{}", failed.stderr);
            assert_eq!(failed.classes.keys().collect::<Vec<_>>(), ["First.class"]);
            assert!(workspace.0.join("blocked/First.h").is_file());
            assert!(!workspace.0.join("blocked/Last.h").exists());
        }
    }
}

#[test]
fn failed_class_or_header_keeps_preceding_outputs_in_generation_order() {
    let workspace = Workspace::new("partial_headers");
    let files = ["First.java", "Outer.java", "Last.java"];
    for name in ["First", "Outer", "Last"] {
        let inner = if name == "Outer" { "static class Inner { native int f(); }" } else { "" };
        fs::write(workspace.0.join(format!("{name}.java")), format!(
            "public class {name} {{ {inner} public native int g(); }}"
        )).unwrap();
    }
    for jobs in ["1", "3"] {
        let mut compiler = ravac_with(&[("RAVAC_JOBS", jobs)]);
        let headers = format!("headers-{jobs}");
        let dir = workspace.0.join(&headers);
        fs::create_dir_all(dir.join("Outer.h")).unwrap();
        compiler.args(["-h", &headers, "-Werror", "-Xlint:-this-escape"]);
        let failed = build(&workspace, compiler, &format!("out-{jobs}"), &files);
        assert_eq!(failed.code, Some(1), "{}", failed.stderr);
        assert!(failed.stderr.contains("Outer.h"), "{}", failed.stderr);
        assert_eq!(failed.classes.keys().collect::<Vec<_>>(), ["First.class", "Outer$Inner.class"]);
        assert!(dir.join("First.h").is_file());
        assert!(dir.join("Outer_Inner.h").is_file());
        assert!(!dir.join("Last.h").exists());

        let mut compiler = ravac_with(&[("RAVAC_JOBS", jobs)]);
        let headers = format!("partial-{jobs}");
        let dir = workspace.0.join(&headers);
        let out = format!("obstructed-{jobs}");
        fs::create_dir_all(workspace.0.join(&out).join("Outer$Inner.class")).unwrap();
        compiler.args(["-h", &headers, "-Werror", "-Xlint:-this-escape"]);
        let failed = build(&workspace, compiler, &out, &files);
        assert_eq!(failed.code, Some(1), "{}", failed.stderr);
        assert!(failed.stderr.contains("Outer$Inner.class"), "{}", failed.stderr);
        assert_eq!(failed.classes.keys().collect::<Vec<_>>(), ["First.class"]);
        assert!(dir.join("First.h").is_file());
        assert!(dir.join("Outer_Inner.h").is_file());
        assert!(!dir.join("Outer.h").exists());
        assert!(!dir.join("Last.h").exists());
    }
}

/// Token lists of this size are unmapped by a separate thread. Debug builds check that no such
/// thread is alive at fork, since a child could inherit a lock it holds.
#[test]
fn forks_without_other_threads() {
    let workspace = Workspace::new("fork-threads");
    let mut files = vec![];
    for i in 0..6 {
        let methods: String = (0..60)
            .map(|m| format!("    static int m{m}(int a) {{ return a * {m} + {i}; }}\n"))
            .collect();
        let path = format!("T{i}.java");
        fs::write(
            workspace.0.join(&path),
            format!("class T{i} {{\n{methods}}}\n"),
        )
        .unwrap();
        files.push(path);
    }
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let result = build(&workspace, ravac_with(&[("RAVAC_JOBS", "3")]), "out", &files);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(result.classes.len(), 6);
    assert!(
        result.stderr.contains("clean 6/6 files"),
        "{}",
        result.stderr
    );
    assert_children_succeeded(&result, &result.stderr);
}

/// A header write can fail after the children have reported clean files
/// and are waiting for the parent to commit them.
#[cfg(unix)]
#[test]
fn failed_header_write_releases_waiting_children() {
    use std::time::{Duration, Instant};
    let workspace = Workspace::new("forked_header_failure");
    let files = ["A.java", "B.java", "C.java", "D.java", "E.java", "F.java"];
    for file in files {
        let name = file.trim_end_matches(".java");
        let source = format!("public class {name} {{ public native int f(); }}");
        fs::write(workspace.0.join(file), source).unwrap();
    }
    fs::create_dir_all(workspace.0.join("headers/C.h")).unwrap();
    let mut compiler = ravac_with(&[("RAVAC_JOBS", "3")]);
    let mut child = compiler
        .current_dir(&workspace.0)
        .args(["-h", "headers", "-d", "out"])
        .args(files)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("compiler hung after failing to write a JNI header");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("headers/C.h"), "{stderr}");
    assert!(stderr.contains("clean 6/6 files"), "{stderr}");
    assert!(stderr.contains("abnormal exits 0"), "{stderr}");
}

/// A killed child cannot remove its temporary files, so the parent does.
#[cfg(unix)]
#[test]
fn killed_child_leaves_no_temporary_files() {
    let workspace = Workspace::new("killed-child");
    let out = workspace.0.join("out");
    fs::create_dir(&out).unwrap();
    let mut files = vec![];
    for i in 0..60 {
        let path = format!("T{i}.java");
        let source = format!("class T{i} {{ int f(int a) {{ return a * {i}; }} }}\n");
        fs::write(workspace.0.join(&path), source).unwrap();
        fs::write(out.join(format!("T{i}.class")), "old").unwrap();
        files.push(path);
    }
    // The name of a temporary file ends in the writing process, a number and `.tmp`.
    let temporary = || {
        let names = fs::read_dir(&out).unwrap().flatten();
        let mut names = names.map(|entry| entry.file_name().into_string().unwrap());
        names.find(|name| name.ends_with(".tmp"))
    };
    let killed = (0..50).any(|_| {
        let mut compiler = ravac()
            .env("RAVAC_JOBS", "3")
            .current_dir(&workspace.0)
            .args(["-d", "out"])
            .args(&files)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut killed = false;
        while compiler.try_wait().unwrap().is_none() {
            if !killed && let Some(name) = temporary() {
                let pid = name.rsplit('.').nth(2).unwrap().parse().unwrap();
                // SAFETY: no preconditions.
                killed = pid != compiler.id() as i32 && unsafe { libc::kill(pid, libc::SIGKILL) } == 0;
            }
        }
        assert_eq!(temporary(), None);
        killed
    });
    assert!(killed, "no temporary file was seen during compilation");
}

/// Builds the files with three children, eagerly and serially. Returns the first build, whose
/// diagnostics and output the others must match, and its statistics.
fn compare_options(workspace: &Workspace, options: &[&str], files: &[&str]) -> (Build, String) {
    let mut builds = [
        &[("RAVAC_JOBS", "3")][..],
        &[("RAVAC_JOBS", "3"), ("RAVAC_DEFER", "0")],
        &[("RAVAC_JOBS", "1"), ("RAVAC_DEFER", "0")],
    ]
    .into_iter()
    .enumerate()
    .map(|(i, env)| {
        let mut compiler = ravac_with(env);
        compiler.args(options);
        let mut result = build(workspace, compiler, &format!("out-{i}"), files);
        let (stats, stderr): (Vec<_>, Vec<_>) =
            result.stderr.lines().partition(|line| line.starts_with("ravac-jobs:"));
        let stats = stats.join("\n");
        result.stderr = stderr.join("\n");
        assert_children_succeeded(&result, &stats);
        (result, stats)
    });
    let first = builds.next().unwrap();
    for (other, _) in builds {
        assert_eq!(first.0.code, other.code);
        assert_eq!(first.0.stderr, other.stderr);
        assert!(first.0.classes == other.classes, "class files differ");
    }
    first
}

fn write_all(workspace: &Workspace, sources: &[(&str, &str)]) {
    for (path, source) in sources {
        let file = workspace.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
}

/// Overrides of interface methods are ordered by descending index, from `usize::MAX`.
#[test]
fn deprecated_overrides_in_children_match_serial() {
    let workspace = Workspace::new("deferred_deprecated_overrides");
    write_all(&workspace, &[
        ("Old.java", "public interface Old { @Deprecated void first(); @Deprecated void second(); }"),
        ("A.java", "public abstract class A implements Old { public void second() { } public void first() { } }"),
        ("B.java", "@SuppressWarnings(\"removal\") class B { void f() { Thread.currentThread().stop(); } }"),
    ]);
    let files = ["Old.java", "A.java", "B.java"];
    let (build, _) = compare_options(&workspace, &["-Xlint:deprecation"], &files);
    assert_eq!(build.code, Some(0), "{}", build.stderr);
    assert_eq!(build.stderr.matches("[deprecation]").count(), 2, "{}", build.stderr);
}

#[test]
fn qualified_anonymous_classes_do_not_restart_deferred_builds() {
    let (build, stats) = run(
        "deferred_qualified_anonymous",
        r#"class Extra {
            class Inner { int value() { return 1; } }
            Object make(Extra e) { return e.new Inner() { int value() { return 2; } }; }
        }"#,
    );
    assert_eq!(build.code, Some(0));
    assert!(deferred_count(&stats) > 10, "{stats}");
    assert!(!stats.contains("restarted"), "{stats}");
}

/// A pattern guard starting with a grouped name still restarts the build.
#[test]
fn restarted_module_builds_fork_again() {
    let workspace = Workspace::new("deferred_module_restart");
    let guard = "class A { int f(Object o) { return switch (o) { case String s when (s).isEmpty() -> 1; default -> 2; }; } }";
    write_all(&workspace, &[
        ("module-info.java", "module m { }"),
        ("p/A.java", &format!("package p; {guard}")),
        ("p/B.java", "package p; class B { int f() { return 1; } }"),
        ("p/C.java", "package p; class C { int f() { return 2; } }"),
        ("p/D.java", "package p; class D { int f() { return 3; } }"),
        ("bad/C.java", "package p; class C { int f() { return \"\"; } }"),
    ]);
    let files = ["module-info.java", "p/A.java", "p/B.java", "p/C.java", "p/D.java"];
    let (build, stats) = compare_options(&workspace, &[], &files);
    assert_eq!(build.code, Some(0), "{}", build.stderr);
    let (_, second) = stats.split_once("restarted").expect(&stats);
    assert!(second.contains("clean"), "{stats}");

    let files = ["module-info.java", "p/A.java", "p/B.java", "bad/C.java", "p/D.java"];
    let (build, _) = compare_options(&workspace, &["-Xlint:all"], &files);
    assert_eq!(build.code, Some(1), "{}", build.stderr);
}

#[test]
fn lint_warnings_in_deferred_bodies_match_eager_parsing() {
    let workspace = Workspace::new("deferred_lint");
    write_all(&workspace, &[
        ("Old.java", "public interface Old { @Deprecated void first(); @Deprecated void second(); }"),
        ("Raw.java", r#"import java.util.*;
class Raw {
    List field;
    List method(Map m) {
        Map<List, Map<Set, String>> nested = new HashMap<List, Map<Set, String>>();
        Object o = (List) m.get(new ArrayList());
        for (Map.Entry e : (Set<Map.Entry>) m.entrySet()) { o = e; }
        return o instanceof Set ? null : new ArrayList();
    }
}"#),
        ("Override.java", r#"public abstract class Override implements Old {
    @java.lang.Override public void first() { java.util.List l = null; }
    @java.lang.Override public void second() { Thread.currentThread().stop(); }
}"#),
        ("Escape.java", r#"public class Escape {
    static final java.util.List<Object> ALL = new java.util.ArrayList<>();
    public Escape() { register(1); }
    private void register(int i) { add(i, (this)); if (i > 1) helper(); }
    private void helper() { ALL.add(this); }
    public void add(int i, Object o) { }
}"#),
        ("Docs.java", r#"public class Docs {
    /** Method. */ public int a() { /** Dangling. */ return 1; }
    /** One. */ /** Two. */ public int b() { return 2; }
    public int c() { return 3; } /** After. */
}"#),
    ]);
    let files = ["Old.java", "Raw.java", "Override.java", "Escape.java", "Docs.java"];
    for (options, expected) in [
        (&["-Xlint:rawtypes"][..], &["[rawtypes]"][..]),
        (&["-Xlint:classfile"], &[]),
        (&["-Xlint:all"], &["[rawtypes]", "[this-escape]", "[deprecation]", "[unchecked]"]),
        (&["-Xlint:all", "-Werror"], &["[rawtypes]"]),
    ] {
        let (build, stats) = compare_options(&workspace, options, &files);
        assert_eq!(build.code, Some(i32::from(options.contains(&"-Werror"))), "{}", build.stderr);
        for warning in expected {
            assert!(build.stderr.contains(warning), "{options:?} {warning}\n{}", build.stderr);
        }
        if build.code == Some(0) {
            assert!(deferred_count(&stats) > 3, "{options:?}\n{stats}");
            assert!(!stats.contains("restarted"), "{options:?}\n{stats}");
        }
    }
}

#[test]
fn classfile_warnings_follow_the_eager_load_order() {
    let workspace = Workspace::new("deferred_classfile");
    let missing = "public @interface Gone { int value(); }";
    write_all(&workspace, &[
        ("lib/Gone.java", missing),
        ("lib/L1.java", "@Gone(1) public class L1 { public static int f() { return 1; } }"),
        ("lib/L2.java", "@Gone(2) public class L2 { public static int f() { return 2; } }"),
        ("lib/L3.java", "@Gone(3) public class L3 { }"),
        ("A.java", "class A { int f() { return L2.f(); } }"),
        ("B.java", "class B { L3 field; int f() { return L1.f(); } }"),
        ("C.java", "class C { int f() { return 1; } int g() { return f(); } }"),
    ]);
    let compiled = jdk("javac").current_dir(workspace.0.join("lib"))
        .args(["--release", "21", "-d", "../bin", "Gone.java", "L1.java", "L2.java", "L3.java"])
        .status().unwrap();
    assert!(compiled.success());
    fs::remove_file(workspace.0.join("bin/Gone.class")).unwrap();
    let options = ["-cp", "bin", "-Xlint:classfile"];
    let (build, stats) = compare_options(&workspace, &options, &["A.java", "B.java", "C.java"]);
    assert_eq!(build.code, Some(0), "{}", build.stderr);
    assert_eq!(build.stderr.matches("Cannot find annotation method").count(), 3, "{}", build.stderr);
    // The restart comes before the rest of the files are parsed.
    let (first, _) = stats.split_once("restarted").expect(&stats);
    assert!(!first.contains("method bodies deferred"), "{stats}");

    // Compiled with the others, the annotation is not missing.
    let files = ["A.java", "B.java", "C.java", "lib/Gone.java"];
    let (build, stats) = compare_options(&workspace, &options, &files);
    assert_eq!((build.code, build.stderr.as_str()), (Some(0), ""));
    assert!(!stats.contains("restarted"), "{stats}");
}

/// Before Java 9, a loaded class makes its parent packages exist. Annotations that only the
/// class file checks load must not hide the error for the import.
#[test]
fn annotations_loaded_for_classfile_warnings_create_no_packages() {
    let workspace = Workspace::new("deferred_legacy_packages");
    write_all(&workspace, &[
        ("lib/x/y/Ann.java", "package x.y; public @interface Ann { int value(); }"),
        ("lib/k/K.java", "package k; @x.y.Ann(1) public class K { }"),
        ("A.java", "class A { k.K f; }"),
        ("B.java", "class B { int f() { return 1; } }"),
        ("Z.java", "import x.*; class Z { }"),
    ]);
    let compiled = jdk("javac").current_dir(&workspace.0)
        .args(["--release", "8", "-Xlint:-options", "-d", "bin", "lib/x/y/Ann.java", "lib/k/K.java"])
        .status().unwrap();
    assert!(compiled.success());
    for release in ["8", "9", "21"] {
        for (mut compiler, jobs) in [(jdk("javac"), "1"), (ravac(), "1"), (ravac(), "3")] {
            let out = compiler.current_dir(&workspace.0).env("RAVAC_JOBS", jobs)
                .args(["--release", release, "-Xlint:classfile", "-Xlint:-options"])
                .args(["-cp", "bin", "-d", "out", "A.java", "B.java", "Z.java"]).output().unwrap();
            let stderr = String::from_utf8(out.stderr).unwrap();
            assert_eq!(out.status.code(), Some(1), "{compiler:?}\n{stderr}");
            assert!(stderr.starts_with("Z.java:1: error: package x does not exist\n"), "{compiler:?}\n{stderr}");
        }
    }
}

#[test]
fn imported_classes_with_missing_annotations_need_no_restart() {
    let workspace = Workspace::new("deferred_prefetched_annotations");
    write_all(&workspace, &[
        ("lib/x/Gone.java", "package x; public @interface Gone { int value(); }"),
        ("lib/k/K.java", "package k; @x.Gone(1) public class K { }"),
        ("lib/k/N.java", "package k; @x.Gone(1) public @interface N { }"),
    ]);
    let compiled = jdk("javac").current_dir(&workspace.0)
        .args(["-d", "bin", "lib/x/Gone.java", "lib/k/K.java", "lib/k/N.java"])
        .status().unwrap();
    assert!(compiled.success());
    std::fs::remove_file(workspace.0.join("bin/x/Gone.class")).unwrap();
    for first in ["import k.K; class C0 { K k; }", "@k.N class C0 { }"] {
        let files: Vec<String> = (0..17).map(|i| format!("C{i}.java")).collect();
        for (i, file) in files.iter().enumerate() {
            let source = format!("class C{i} {{ int f() {{ return 1; }} }}");
            std::fs::write(workspace.0.join(file), if i == 0 { first } else { &source }).unwrap();
        }
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        let options = ["-Xlint:classfile", "-cp", "bin"];
        let (build, stats) = compare_options(&workspace, &options, &files);
        assert_eq!(build.stderr.matches("Cannot find annotation method").count(), 1, "{}", build.stderr);
        assert!(!stats.contains("restarted"), "{stats}");
    }
}

#[test]
fn class_file_warnings_of_failed_builds_match_javac() {
    let workspace = Workspace::new("deferred_classfile_failure");
    write_all(&workspace, &[
        ("lib/Gone.java", "public @interface Gone { int value(); }"),
        ("lib/Moved.java", "public @interface Moved { int value(); }"),
        ("source/Moved.java", "public @interface Moved { int value(); }"),
        ("lib/L1.java", "@Gone(1) public class L1 { }"),
        ("lib/L2.java", "@Moved(1) public class L2 { }"),
        ("A.java", "class A { L1 field; }"),
        ("B.java", "class B { java.util.List raw; }"),
        ("C.java", "class C { L2 field; java.util.List raw; }"),
        ("D.java", "class D { int f() { return 1; } int g() { return f(); } }"),
    ]);
    let compiled = jdk("javac").current_dir(&workspace.0)
        .args(["-d", "bin", "lib/Gone.java", "lib/Moved.java", "lib/L1.java", "lib/L2.java"])
        .status().unwrap();
    assert!(compiled.success());
    for name in ["Gone", "Moved"] {
        fs::remove_file(workspace.0.join(format!("bin/{name}.class"))).unwrap();
    }
    for (files, options) in [
        (["A.java", "B.java", "D.java"], &["-cp", "bin"][..]),
        (["A.java", "B.java", "D.java"], &["-cp", "bin", "-h", "headers"]),
        (["C.java", "B.java", "D.java"], &["-cp", "bin", "-sourcepath", "source", "-h", "headers"]),
    ] {
        for raw in [&[][..], &["-XDrawDiagnostics"]] {
            let run = |(mut compiler, jobs): (std::process::Command, &str)| {
                let out = compiler.current_dir(&workspace.0).env("RAVAC_JOBS", jobs)
                    .args(["-Xlint:classfile,rawtypes", "-Werror", "-d", "out"])
                    .args(options).args(raw).args(files).output().unwrap();
                (out.status.code(), String::from_utf8(out.stderr).unwrap())
            };
            let expected = run((jdk("javac"), "1"));
            for jobs in ["1", "3"] {
                assert_eq!(run((ravac(), jobs)), expected, "{options:?} {raw:?} {jobs}");
            }
        }
    }
}

#[test]
fn failed_forked_builds_print_javac_text_in_javac_order() {
    let clean = |i: usize| match i % 4 {
        0 => format!("class C{i} {{ java.util.List raw; void f(int i) {{ switch (i) {{ case 1: i++; case 2: i++; }} }} }}"),
        1 => format!("class C{i} extends C{} {{ void g(java.util.List l) {{ l.add(1); }} sun.misc.Unsafe u; }}", i + 2),
        2 => format!("class C{i} {{ int f() {{ return 1; }} static class In {{ int g() {{ return 2; }} }} }}"),
        _ => format!("class C{i} {{ void f() {{ new Thread().stop(); }} <T> void g(java.util.List<T> a) {{ g((java.util.List) a); }} }}"),
    };
    let flow = "class Bad { void f() { int u; u++; } int g() { } void h() { throw new Exception(); } }";
    for (first, bad, replays) in [
        (None, "class Bad { int f() { return \"\"; } }", true),
        (None, flow, false),
        (None, "class Bad { static class E extends Exception {} void f() { throw new E(); } }", true),
        (None, "class Bad { <X extends Exception> void f(X x) { throw x; } }", true),
        (None, "class Bad { int f() { return 1 } }", true),
        (None, "class Bad { void f() { Missing m; } }", true),
        (None, "import nope.Missing; class Bad { Missing m; int f() { return \"\"; } }", true),
        (Some("class C0 { int f() { return \"\"; } }"), flow, true),
        (Some("class C0 { int f() { } }"), flow, false),
        (None, "class Bad { void f(Object o, int k) { k++; switch (o) { case String s when k > 1 -> {} default -> {} } } }", true),
        (Some("class C0 extends Bad { void a() { int u; u++; } void b() { throw new Exception(); } }"),
            "class Bad { void f() { final int k = 1; k = 2; } }", true),
        (None, "class Bad extends C1 { void x() { int u; u++; } }", false),
    ] {
        let workspace = Workspace::new("deferred_failure");
        let mut files = vec!["Bad.java".to_owned()];
        fs::write(workspace.0.join("Bad.java"), bad).unwrap();
        for i in 0..12 {
            let source = first.filter(|_| i == 0).map_or_else(|| clean(i), str::to_owned);
            fs::write(workspace.0.join(format!("C{i}.java")), source).unwrap();
            files.insert(files.len() - i % 3 % files.len(), format!("C{i}.java"));
        }
        for options in [&["-nowarn"][..], &[], &["-Xlint:all"], &["-Xlint:all", "-Werror"]] {
            let run = |mut compiler: Command| {
                let out = compiler.current_dir(&workspace.0).args(options)
                    .args(["-d", "out"]).args(&files).output().unwrap();
                (out.status.code(), String::from_utf8(out.stderr).unwrap())
            };
            let expected = run(jdk("javac"));
            for (jobs, defer) in [("1", "0"), ("3", "0"), ("3", "1")] {
                let mut compiler = ravac();
                compiler.env("RAVAC_JOBS", jobs).env("RAVAC_DEFER", defer);
                assert_eq!(run(compiler), expected, "{bad} {options:?} {jobs} {defer}");
            }
            // A guard restarts the replay itself.
            if bad.contains("when") {
                continue;
            }
            let mut compiler = ravac();
            compiler.envs([("RAVAC_JOBS", "3"), ("RAVAC_DEFER", "1"), ("RAVAC_JOBS_STATS", "1")]);
            let rounds = run(compiler).1.matches("ravac-jobs: returned").count();
            assert!(rounds <= 2, "{bad} {options:?}: {rounds} rounds");
            if !options.contains(&"-Xlint:all") {
                assert_eq!(rounds, 1 + usize::from(replays), "{bad} {options:?}");
            }
        }
    }
}

/// An explicit policy compiles in parallel and orders its warnings afterwards. Any error falls
/// back to compiling with the policy from the start.
#[test]
fn compile_policy_keeps_javac_order_in_parallel_builds() {
    let w = Workspace::new("parallel-policy");
    let files: Vec<_> = (0..40).map(|i| format!("C{i}.java")).collect();
    let write = |broken: &str| {
        for (i, file) in files.iter().enumerate() {
            // Extends a later class, so that attribution leaves the argument order.
            let parent = if i % 5 == 0 && i < 35 { format!(" extends C{}", i + 3) } else { String::new() };
            let body = if i == 21 { broken } else { "" };
            fs::write(
                w.0.join(file),
                format!(
                    "import java.util.*; class C{i}{parent} {{
    int flow{i}(int n) {{ switch (n) {{ case 0: n++; case 1: return n; default: return 2; }} }}
    List<String> attr{i}(List raw) {{ return raw; }}
    Object boxed{i}() {{ return new Integer({i}); }}
    {body}
}}
class Extra{i} {{ int m(int n) {{ switch (n) {{ case 0: n++; default: return n; }} }} }}"
                ),
            )
            .unwrap();
        }
    };
    let mut run = 0;
    for (kind, broken) in [
        ("clean", ""),
        ("attr", "int bad() { return \"\"; }"),
        ("flow", "int bad() { }"),
    ] {
        write(broken);
        for policy in ["simple", "bytodo", "byfile"] {
            for flags in [
                &["-Xlint:all"][..],
                &["-Xlint:all", "--should-stop=ifError=FLOW"],
                &["-Xlint:all", "-Xmaxwarns", "7"],
                &["-Xlint:all", "-Werror"],
                &[],
            ] {
                run += 1;
                let compile = |mut compiler: std::process::Command, tool: &str| {
                    let dir = w.0.join(format!("{run}-{tool}"));
                    let output = compiler
                        .current_dir(&w.0)
                        .env("RAVAC_JOBS", if tool == "serial" { "1" } else { "4" })
                        .arg(format!("-XDcompilePolicy={policy}"))
                        .args(flags)
                        .arg("-d")
                        .arg(&dir)
                        .args(&files)
                        .output()
                        .unwrap();
                    let mut classes: Vec<_> = fs::read_dir(&dir)
                        .into_iter()
                        .flatten()
                        .map(|entry| entry.unwrap().path())
                        .map(|path| (path.file_name().unwrap().to_owned(), fs::read(&path).unwrap()))
                        .collect();
                    classes.sort();
                    (output.status.code(), String::from_utf8(output.stderr).unwrap(), classes)
                };
                let names = |classes: &[(std::ffi::OsString, Vec<u8>)]| {
                    classes.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>()
                };
                let context = format!("{kind} {policy} {flags:?}");
                let ours = compile(ravac(), "parallel");
                let reference = compile(jdk("javac"), "javac");
                assert_eq!((ours.0, &ours.1), (reference.0, &reference.1), "{context}");
                assert_eq!(names(&ours.2), names(&reference.2), "{context}");
                assert!(ours == compile(ravac(), "serial"), "{context}");
            }
        }
    }

    write("");
    let mut stats = ravac();
    let output = stats
        .current_dir(&w.0)
        .env("RAVAC_JOBS", "4")
        .env("RAVAC_JOBS_STATS", "1")
        .args(["-XDcompilePolicy=simple", "-d", "stats"])
        .args(&files)
        .output()
        .unwrap();
    let stats = String::from_utf8(output.stderr).unwrap();
    assert!(stats.contains("clean 40/40 files"), "{stats}");
}
