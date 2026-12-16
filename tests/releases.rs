//! Tests for `--release 22` to `--release 25` and for reading the JDK from `lib/modules`.
mod common;

use common::{Workspace, execute, jdk, success};
use std::{env, fs, path::PathBuf, process::Command};

#[test]
fn releases_22_to_25_match_javac_class_versions_and_outer_null_checks() {
    let w = Workspace::new("releases-22-25");
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        return;
    }
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        "package demo;
import java.lang.reflect.InvocationTargetException;
public class Main {
    int value = 5;
    class Inner { int get() { return value; } }
    class Unused { }
    void local(int captured) throws Exception {
        class Local { int get() { return value + captured; } }
        System.out.println(new Local().get());
        check(Local.class.getDeclaredConstructors()[0], null, captured);
        Runnable anonymous = new Runnable() { public void run() { System.out.println(value); } };
        anonymous.run();
        check(anonymous.getClass().getDeclaredConstructors()[0], new Object[] { null });
    }
    static void check(java.lang.reflect.Constructor<?> constructor, Object... arguments) throws Exception {
        constructor.setAccessible(true);
        try {
            constructor.newInstance(arguments);
            System.out.println(\"created\");
        } catch (InvocationTargetException e) {
            System.out.println(e.getCause().getClass().getName());
        }
    }
    public static void main(String[] args) throws Exception {
        Main main = new Main();
        System.out.println(main.new Inner().get());
        check(Inner.class.getDeclaredConstructor(Main.class), new Object[] { null });
        main.local(2);
        java.util.List<String> names = java.util.List.of(\"a\", \"b\");
        System.out.println(names.getFirst() + names.reversed());
    }
}",
    )
    .unwrap();
    let home = env::var_os("JAVA_HOME");
    for (release, checked) in [("22", false), ("23", false), ("24", false), ("25", true)] {
        let mut outputs = vec![];
        for tool in ["javac", "ravac"] {
            let out = w.0.join(format!("{tool}-{release}"));
            let mut command = if tool == "javac" {
                jdk("javac")
            } else {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            };
            success(
                command
                    .args(["--release", release, "-d"])
                    .arg(&out)
                    .arg(&file),
            );
            let class = fs::read(out.join("demo/Main$Inner.class")).unwrap();
            assert_eq!(
                u16::from_be_bytes([class[6], class[7]]),
                release.parse::<u16>().unwrap() + 44
            );
            outputs.push(execute(&out).stdout);
        }
        assert_eq!(outputs[0], outputs[1], "--release {release}");
        let text = String::from_utf8(outputs.remove(0)).unwrap();
        assert_eq!(
            text.contains("java.lang.NullPointerException"),
            checked,
            "--release {release}: {text}"
        );
    }
    for tool in ["javac", "ravac"] {
        let out = w.0.join(format!("{tool}-unchecked"));
        let mut command = if tool == "javac" {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        success(
            command
                .args(["--release", "25", "-XDnullCheckOuterThis=false", "-d"])
                .arg(&out)
                .arg(&file),
        );
        let text = String::from_utf8(execute(&out).stdout).unwrap();
        assert!(
            !text.contains("java.lang.NullPointerException"),
            "{tool}: {text}"
        );
    }
    // Without version options, the JDK in JAVA_HOME decides the class file version.
    if home.is_some() {
        let out = w.0.join("default");
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-d")
                .arg(&out)
                .arg(&file),
        );
        assert_eq!(fs::read(out.join("demo/Main.class")).unwrap()[7], 69);
    }
    let rejected = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .args(["--release", "26", "-d"])
        .arg(w.0.join("rejected"))
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&rejected.stderr),
        "error: release version 26 not supported\nUsage: javac <options> <source files>\nuse --help for a list of possible options\n"
    );
}

#[test]
fn system_classes_are_read_from_the_runtime_image_without_jmods() {
    let w = Workspace::new("runtime-image");
    let Some(home) = env::var_os("JAVA_HOME").map(PathBuf::from) else {
        return;
    };
    if !home.join("lib/modules").is_file() {
        return;
    }
    // A JDK linked without JMOD files (JEP 493) only has lib/modules.
    let image = w.0.join("jdk");
    fs::create_dir_all(image.join("lib")).unwrap();
    fs::copy(home.join("release"), image.join("release")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(home.join("lib/modules"), image.join("lib/modules")).unwrap();
    #[cfg(not(unix))]
    fs::copy(home.join("lib/modules"), image.join("lib/modules")).unwrap();
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        "package demo;
import java.net.http.HttpClient;
import java.sql.Types;
public class Main {
    public static void main(String[] args) {
        System.out.println(HttpClient.Version.HTTP_2 + \" \" + Types.VARCHAR + \" \" + java.util.List.of(1, 2));
    }
}",
    )
    .unwrap();
    let out = w.0.join("out");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .env("JAVA_HOME", &image)
            .arg("-d")
            .arg(&out)
            .arg(&file),
    );
    assert_eq!(execute(&out).stdout, b"HTTP_2 12 [1, 2]\n");
    fs::write(
        w.0.join("Internal.java"),
        "class Internal { Object o = jdk.internal.misc.Unsafe.getUnsafe(); }",
    )
    .unwrap();
    let hidden = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .env("JAVA_HOME", &image)
        .arg("-d")
        .arg(&out)
        .arg(w.0.join("Internal.java"))
        .output()
        .unwrap();
    assert!(!hidden.status.success());
    assert!(
        String::from_utf8_lossy(&hidden.stderr).contains("jdk.internal.misc"),
        "{}",
        String::from_utf8_lossy(&hidden.stderr)
    );
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .env("JAVA_HOME", &image)
            .args([
                "--add-exports",
                "java.base/jdk.internal.misc=ALL-UNNAMED",
                "-d",
            ])
            .arg(&out)
            .arg(w.0.join("Internal.java")),
    );
}

#[test]
fn dead_constructor_prologue_store_is_removed_with_its_bytecode() {
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        return;
    }
    let w = Workspace::new("unreachable-outer-store");
    fs::write(
        w.0.join("State.java"),
        "package demo; public enum State { A, B }",
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
        public class Main {
            int value;
            class Inner {
                Inner(State s) {
                    switch (s) { case A: break; case B: break; }
                    if (true) throw new IllegalStateException("hit");
                    super();
                }
                int read() { return value; }
            }
            public static void main(String[] args) {
                try { new Main().new Inner(State.A); }
                catch (IllegalStateException e) { System.out.println(e.getMessage()); }
            }
        }"#,
    )
    .unwrap();
    for (mut compiler, dir) in [(jdk("javac"), "reference"), (common::ravac(), "ours")] {
        let out = w.0.join(dir);
        success(jdk("javac").arg("-d").arg(&out).arg(w.0.join("State.java")));
        success(
            compiler
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(w.0.join("Main.java")),
        );
        assert_eq!(execute(&out).stdout, b"hit\n");
    }
}

#[test]
fn historical_preview_api_diagnostics_match_javac() {
    let api = [(
        "T.java",
        r#"import java.lang.Record;
import com.sun.source.tree.Tree.Kind;
@interface K { Kind value() default Kind.RECORD; }
@K(Kind.RECORD) class T {
    Record r;
    java.util.function.Supplier<String> s = ""::stripIndent;
}"#,
    )];
    common::compare_diagnostics("release-preview-api", &api, &["--release", "14"]);
    let reflective = [(
        "T.java",
        "import com.sun.source.tree.Tree.Kind; class T { Kind r = Kind.RECORD; }",
    )];
    common::compare_diagnostics(
        "release-preview-note",
        &reflective,
        &["--release", "14", "-Xlint:-preview"],
    );
    common::compare_diagnostics("release-preview-final", &api, &["--release", "17"]);
}

#[test]
fn compact_sources_keep_their_class_flags_and_import_java_base() {
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        return;
    }
    let w = Workspace::new("compact-source");
    let source = w.0.join("Compact.java");
    fs::write(
        &source,
        r#"import java.sql.*;
enum State { OK }
class Compact {}
void main() {
    List<State> states = List.of(State.OK);
    System.out.println(states.get(0));
    System.out.println(Date.class.getName());
    System.out.println(getClass().isSynthetic());
}"#,
    )
    .unwrap();
    let mut outputs = vec![];
    for (name, mut compiler) in [("javac", jdk("javac")), ("ravac", common::ravac())] {
        let out = w.0.join(name);
        success(
            compiler
                .args(["--release", "25", "-d"])
                .arg(&out)
                .arg(&source),
        );
        assert_eq!(
            &fs::read(out.join("Compact.class")).unwrap()[4..8],
            &[0, 0, 0, 69]
        );
        assert!(out.join("Compact$State.class").is_file());
        outputs.push(
            success(
                jdk("java")
                    .args(["-Xverify:all", "-cp"])
                    .arg(out)
                    .arg("Compact"),
            )
            .stdout,
        );
    }
    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(outputs[0], b"OK\njava.sql.Date\nfalse\n");
    for (name, code) in [
        ("var.java", "void main() {}"),
        ("bad-name.java", "void main() {}"),
        ("Compact.java", "void main() { Compact.this.hashCode(); }"),
        ("Compact.java", "<T> Compact(T value) {} void main() {}"),
        ("Compact.java", "private void main() {}"),
    ] {
        common::compare_diagnostics("compact-source-name", &[(name, code)], &["--release", "25"]);
    }
    common::compare_diagnostics(
        "compact-source-release",
        &[("Compact.java", "enum E {}\nvoid main() {}")],
        &["--release", "24"],
    );
}

// Jakarta Inject uses --release 9. In JDK 11's ct.sym only module descriptors
// have a module directory. Ordinary signatures start with the package name.
#[test]
fn release_nine_reads_signatures_in_jdk_eleven_layout() {
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    let w = Workspace::new("jdk11-signatures");
    let root = &w.0;
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::write(root.join("release"), "JAVA_VERSION=\"11\"\n").unwrap();
    fs::write(
        root.join("Use.java"),
        "import java.lang.annotation.Retention; class Use { Retention r; }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(root)
            .args(["--release", "9", "-d", "reference", "Use.java"]),
    );

    // Generate just the platform types used by the example, without requiring JDK 11.
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("src/module-info.java"),
        "module java.base { exports java.lang; exports java.lang.annotation; }",
    )
    .unwrap();
    fs::write(
        root.join("src/Object.java"),
        "package java.lang; public class Object {}",
    )
    .unwrap();
    fs::write(
        root.join("src/Retention.java"),
        "package java.lang.annotation; public interface Retention {}",
    )
    .unwrap();
    success(jdk("javac").current_dir(root).args([
        "--system",
        "none",
        "-d",
        "platform",
        "src/module-info.java",
        "src/Object.java",
        "src/Retention.java",
    ]));
    let mut zip = ZipWriter::new(fs::File::create(root.join("lib/ct.sym")).unwrap());
    for (prefix, class) in [
        ("9-modules/java.base", "module-info"),
        ("9A", "java/lang/Object"),
        ("8769A", "java/lang/annotation/Retention"),
    ] {
        zip.start_file(
            format!("{prefix}/{class}.sig"),
            SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(&fs::read(root.join(format!("platform/{class}.class"))).unwrap())
            .unwrap();
    }
    zip.finish().unwrap();
    success(
        common::ravac()
            .current_dir(root)
            .env("JAVA_HOME", root)
            .args(["--release", "9", "-d", "ours", "Use.java"]),
    );
}

#[test]
fn preview_api_uses_mark_the_files_in_scope_when_the_use_is_checked() {
    let release = common::javac_major();
    let api = match release {
        21 => "StringTemplate",
        25 => "StableValue<?>",
        _ => return,
    };
    let w = Workspace::new("preview-api-stages");
    for (case, source, before) in [
        ("member", "API x;", u16::MAX),
        ("local", "static { @SuppressWarnings(\"preview\") API x = null; }", 0),
        ("lambda", "Runnable r = () -> { @SuppressWarnings(\"preview\") API x = null; };", 0),
        ("inner", "void run() { class Local { API field; } }", 0),
        ("inner-field", "void run() { class Local { @SuppressWarnings(\"preview\") API field; } }", 0),
    ] {
        let text = format!("class Before {{}} class Test {{ {} }} class After {{}}", source.replace("API", api));
        fs::write(w.0.join("Test.java"), text).unwrap();
        let compile = |mut compiler: Command, out: &str| {
            let output = success(compiler.current_dir(&w.0)
                .args(["--enable-preview", "--release", &release.to_string(), "-Xlint:preview",
                    "-XDrawDiagnostics", "-d", out, "Test.java"]));
            for (name, minor) in [("Before", before), ("Test", u16::MAX), ("After", u16::MAX)] {
                let bytes = fs::read(w.0.join(out).join(format!("{name}.class"))).unwrap();
                assert_eq!(bytes[4..6], minor.to_be_bytes(), "{case} {out} {name}");
            }
            output.stderr
        };
        assert_eq!(compile(jdk("javac"), "reference"), compile(common::ravac(), "ours"), "{case}");
    }
}

#[test]
fn preview_api_method_flags_are_read_from_the_current_platform() {
    let (release, source) = match common::javac_major() {
        21 => ("21", "class T { boolean f(Class<?> c) { return c.isUnnamedClass(); } }"),
        25 => ("25", "class T { Object f(javax.crypto.EncryptedPrivateKeyInfo i) throws Exception { return i.getKey(new char[0]); } }"),
        _ => return,
    };
    let files = [("T.java", source)];
    for extra in [vec![], vec!["--enable-preview"]] {
        let mut flags = vec!["--release", release, "-Xlint:preview"];
        flags.extend(extra);
        let errors = common::compare_diagnostics("preview-api-method", &files, &flags);
        assert!(errors.contains("is.preview"), "{errors}");
    }
}
