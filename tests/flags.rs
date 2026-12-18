mod common;

use std::{fs, process::Command};

use common::{Workspace, jdk, success};

#[test]
fn analyzers_patch_module_and_xprint_match_javac() {
    let w = Workspace::new("javac-flags");
    fs::write(
        w.0.join("Find.java"),
        r#"import java.util.*;
class Find {
    interface Sam { void run(); }
    static class Box<T extends Number> { Box() {} Box(T value) {} }
    List<String> names = new ArrayList<String>();
    Sam field = new Sam() { public void run() {} };
    void locals(List<String> input) {
        int count = 33;
        long wide = 1;
        Box<?> any = new Box<Number>();
        Box<?> other = new Box<Integer>();
        Box<Number> anonymous = new Box<Number>(1) {};
        for (String name : input) { }
        Runnable shadow = new Runnable() { public void run() { Object shadow; } };
        Sam generic = new Sam() { public void run() { new Object() { }; } };
        take(new Sam() { public void run() { locals(null); } });
        GenericSam typed = new GenericSam() { public <T> void run() { } };
        Inherited member = new Inherited() { public Inner get() { return new Inner() { }; } };
    }
    interface Inherited { class Inner { } Inner get(); }
    interface GenericSam { <T> void run(); }
    void take(Sam sam) { }
}
"#,
    )
    .unwrap();
    fs::create_dir_all(w.0.join("patch/java/lang")).unwrap();
    fs::write(
        w.0.join("patch/java/lang/Peek.java"),
        "package java.lang;\npublic class Peek {\n    public static Object unsafe() { return jdk.internal.misc.Unsafe.getUnsafe(); }\n}\n",
    )
    .unwrap();
    fs::write(
        w.0.join("Printed.java"),
        "public class Printed<T> {\n    protected int count;\n    public <U extends Number> U pick(U value, T fallback) { return value; }\n}\n",
    )
    .unwrap();
    let mut outputs = vec![];
    for (name, tool) in [("jdk", None), ("ravac", Some(env!("CARGO_BIN_EXE_ravac")))] {
        let compiler = || {
            let mut command = tool.map_or_else(|| jdk("javac"), Command::new);
            command.current_dir(&w.0);
            command
        };
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        let found = success(
            compiler()
                .args(["-XDrawDiagnostics", "-XDfind=all", "-Xdiags:compact", "-d"])
                .arg(&out)
                .arg("Find.java"),
        );
        let found = String::from_utf8(found.stderr).unwrap();
        assert_eq!(
            found
                .matches("compiler.warn.diamond.redundant.args")
                .count(),
            3,
            "{found}"
        );
        assert_eq!(
            found
                .matches("compiler.warn.potential.lambda.found")
                .count(),
            3,
            "{found}"
        );
        assert_eq!(
            found.matches("compiler.warn.local.redundant.type").count(),
            2,
            "{found}"
        );
        success(
            compiler()
                .args(["--patch-module", "java.base=patch", "-d"])
                .arg(&out)
                .arg("patch/java/lang/Peek.java"),
        );
        assert!(out.join("java/lang/Peek.class").is_file());
        let hidden = compiler()
            .arg("-d")
            .arg(&out)
            .arg("patch/java/lang/Peek.java")
            .output()
            .unwrap();
        assert!(!hidden.status.success());
        let printed = success(
            compiler()
                .args(["-Xprint", "-d"])
                .arg(&out)
                .arg("Printed.java"),
        );
        assert!(!out.join("Printed.class").exists());
        outputs.push((found, printed.stdout));
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn package_info_and_dumped_modifiers_match_javac() {
    let w = Workspace::new("pkginfo-dumpmodifiers");
    fs::create_dir_all(w.0.join("p")).unwrap();
    fs::write(w.0.join("p/package-info.java"), "package p;\n").unwrap();
    fs::write(
        w.0.join("p/A.java"),
        r#"package p;
public abstract class A {
    protected static final int X = 1;
    private transient volatile Object o;
    public synchronized native void n();
    protected abstract void s();
    interface I { void m(); }
    static enum E { ONE }
    class Inner { private Inner() { } }
}
"#,
    )
    .unwrap();
    let mut outputs = vec![];
    for (name, tool) in [("jdk", None), ("ravac", Some(env!("CARGO_BIN_EXE_ravac")))] {
        let out = w.0.join(name);
        let mut command = tool.map_or_else(|| jdk("javac"), Command::new);
        let output = success(
            command
                .current_dir(&w.0)
                .args([
                    "--release",
                    "21",
                    "-Xpkginfo:always",
                    "--debug=dumpmodifiers=cfim",
                    "-d",
                ])
                .arg(&out)
                .args(["p/package-info.java", "p/A.java"]),
        );
        let package_info = common::javap(&out, "p.package-info");
        outputs.push((String::from_utf8(output.stderr).unwrap(), package_info));
    }
    assert!(outputs[0].0.contains("CLASSFILE"), "{}", outputs[0].0);
    assert_eq!(outputs[1], outputs[0]);
}

#[test]
fn compiler_options_from_environment_and_files_match_javac() {
    let w = Workspace::new("argument-files");
    fs::create_dir(w.0.join("source files")).unwrap();
    fs::write(w.0.join("source files/T.java"), "class T {}").unwrap();
    fs::write(w.0.join("@Nested.java"), "class Nested {}").unwrap();
    fs::write(w.0.join("@Literal.java"), "class Literal {}").unwrap();
    fs::write(
        w.0.join("build flags"),
        "# options\r\n-d 'unused path'\r\n\"source \\\r\n    files/T.java\" @Nested.java",
    )
    .unwrap();
    for (out, mut cmd) in [("reference", jdk("javac")), ("ours", common::ravac())] {
        fs::create_dir(w.0.join(out)).unwrap();
        success(
            cmd.current_dir(&w.0)
                .env("JDK_JAVAC_OPTIONS", "\"@build flags\"")
                .args(["-d", out, "@@Literal.java"]),
        );
        for class in ["T", "Nested", "Literal"] {
            assert!(w.0.join(out).join(format!("{class}.class")).is_file());
        }
    }
    for mut compiler in [common::ravac(), jdk("javac")] {
        let output = compiler
            .current_dir(&w.0)
            .env("JDK_JAVAC_OPTIONS", r#""source files/T.java""#)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!w.0.join("source files/T.class").exists());
    }
    for (options, args) in [("'unclosed", vec!["-d", "."]), ("", vec!["@missing-file"])] {
        let run = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(&args)
                .env("JDK_JAVAC_OPTIONS", options)
                .output()
                .unwrap();
            (out.status.code(), out.stderr)
        };
        assert_eq!(run(common::ravac()), run(jdk("javac")));
    }
}

#[test]
fn diagnostic_layout_uses_original_source_positions_and_javac_messages() {
    let w = Workspace::new("diagnostic-layout");
    for (source, options, ok) in [
        (
            "package p;\r\nclass T { class N {\r\n\tvoid f() { /* 😀 */ unknown = 1; }\r\n} }",
            vec!["--diags=layout=%f:%l:%c:%o%_%t%m|%p%m"],
            false,
        ),
        (
            r#"class T { // \u000a \u000a
            Unknown x;
        }"#,
            vec!["--diags", "layout=%b:%l:%_%m"],
            false,
        ),
        (
            "class T { int a, a; { int x; int x = missing; } void f(int n, long n) {} }",
            vec!["--diags=layout=%b:%l:%c:%m"],
            false,
        ),
        (
            "strictfp class T {}",
            vec!["--diags=layout=%b:%l:%p%L%m|no position: %p%m", "-Werror"],
            false,
        ),
        (
            "class T { int f() { return 1; } }",
            vec!["--diags=layout=%m"],
            true,
        ),
        (
            "class T { int f(T t) { return t.missing++; } }",
            vec!["--diags=layout=%m"],
            false,
        ),
        (
            "class T { int f() { return missing; } }",
            vec!["--diags=layout=%m", "-XDrawDiagnostics"],
            false,
        ),
    ] {
        fs::write(w.0.join("T.java"), source).unwrap();
        let invoke = |mut cmd: Command| {
            let output = cmd
                .current_dir(&w.0)
                .args(&options)
                .arg("T.java")
                .output()
                .unwrap();
            assert_eq!(ok, output.status.success());
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(invoke(common::ravac()), invoke(jdk("javac")), "{source}");
    }
}

#[test]
fn repeated_source_arguments_match_javac() {
    let w = Workspace::new("repeated-source-arguments");
    fs::create_dir(w.0.join("other")).unwrap();
    fs::write(w.0.join("A.java"), "public class A {}").unwrap();
    fs::write(w.0.join("other/A.java"), "public class A {}").unwrap();
    let compare = |args: &[&str], ok| {
        let compile = |mut cmd: Command, out| {
            let output = cmd
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d", out])
                .args(args)
                .output()
                .unwrap();
            assert_eq!(output.status.success(), ok, "{args:?}: {output:?}");
            (output.stderr, output.stdout)
        };
        assert_eq!(
            compile(common::ravac(), "ours"),
            compile(jdk("javac"), "reference"),
            "{args:?}"
        );
    };

    compare(&["A.java", "A.java", "./A.java", "other/../A.java"], true);
    assert!(w.0.join("ours/A.class").is_file());
    fs::write(w.0.join(".java"), "class Hidden {}").unwrap();
    compare(&[".java", ".java"], true);
    compare(&["A.java", "other/A.java", "other/A.java"], false);
    #[cfg(unix)]
    {
        fs::hard_link(w.0.join("A.java"), w.0.join("Hard.java")).unwrap();
        compare(&["A.java", "Hard.java"], false);
        std::os::unix::fs::symlink("A.java", w.0.join("Alias.java")).unwrap();
        compare(&["A.java", "Alias.java"], true);
        compare(&["Alias.java", "A.java"], false);
        compare(&["-encoding", "unknown", "A.java", "Alias.java"], false);
        std::os::unix::fs::symlink("A.java", w.0.join("java.lang.Void")).unwrap();
        compare(&["-Xprint", "A.java", "java.lang.Void"], true);
    }
}

#[test]
fn explicit_plugins_resolve_on_the_processor_path_even_with_processing_disabled() {
    let w = Workspace::new("explicit-plugins");
    fs::write(w.0.join("T.java"), "class T {}").unwrap();
    fs::write(
        w.0.join("Provider.java"),
        r#"import com.sun.source.util.*;
public class Provider implements Plugin {
    public String getName() { return "chosen"; }
    public void init(JavacTask task, String... args) { }
}"#,
    )
    .unwrap();
    let service = w.0.join("providers/META-INF/services");
    fs::create_dir_all(&service).unwrap();
    fs::write(service.join("com.sun.source.util.Plugin"), "Provider\n").unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "providers", "Provider.java"]),
    );
    for path in ["-classpath", "--processor-path"] {
        let out = common::ravac()
            .current_dir(&w.0)
            .args([
                path,
                "providers",
                "-proc:none",
                "-Xplugin:chosen argument",
                "T.java",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(
            String::from_utf8(out.stderr)
                .unwrap()
                .starts_with("error: ravac: cannot run javac plug-in chosen")
        );
    }
    for options in [
        vec![
            "-classpath",
            "providers",
            "--processor-path",
            ".",
            "-XDrawDiagnostics",
            "-Xplugin:chosen a",
            "-Xplugin:chosen b",
            "-Xplugin:chosen a",
            "-Xmaxerrs",
            "1",
            "T.java",
        ],
        vec![
            "-XDrawDiagnostics",
            "--processor-path=.",
            "--processor-module-path",
            ".",
            "T.java",
        ],
        vec!["-Xplugin:chosen", "Missing.java"],
        vec!["-Xplugin:chosen", "-encoding", "bad", "T.java"],
    ] {
        let run = |mut tool: Command| tool.current_dir(&w.0).args(&options).output().unwrap();
        let ours = run(common::ravac());
        let javac = run(jdk("javac"));
        assert_eq!(ours.status.code(), javac.status.code(), "{options:?}");
        assert_eq!(ours.stderr, javac.stderr, "{options:?}");
    }
    assert!(!w.0.join("T.class").exists());
}

#[test]
fn launcher_line_separator_applies_to_help_and_diagnostics() {
    let workspace = Workspace::new("launcher-line-separator");
    fs::write(workspace.0.join("T.java"), "class T { Missing value; }").unwrap();
    fs::write(workspace.0.join("empty.args"), "").unwrap();
    fs::write(
        workspace.0.join("launcher.args"),
        "-J-Dline.separator=other",
    )
    .unwrap();
    for compiler in [common::ravac, || jdk("javac")] {
        let run = |args: &[&str]| {
            compiler()
                .current_dir(&workspace.0)
                .env_remove("JDK_JAVAC_OPTIONS")
                .args(args)
                .output()
                .unwrap()
        };
        let help = run(&["--help"]);
        let usage = run(&["-J-Xmx64m"]);
        assert!(help.status.success());
        assert_eq!(usage.status.code(), Some(2));
        assert!(usage.stderr.is_empty());
        assert_eq!(help.stdout, usage.stdout);
        let standard = String::from_utf8(help.stdout).unwrap();
        assert!(standard.lines().count() > 1);
        for marker in ["@", "", "<br>"] {
            let option = format!("-J-Dline.separator={marker}");
            let usage = run(&["-J-Dline.separator=first", &option]);
            assert_eq!(usage.status.code(), Some(2));
            assert_eq!(
                String::from_utf8(usage.stdout).unwrap(),
                standard.replace(if cfg!(windows) { "\r\n" } else { "\n" }, marker)
            );
        }
        let standard_error = String::from_utf8(run(&["T.java"]).stderr).unwrap();
        assert_eq!(
            String::from_utf8(run(&["-J-Dline.separator=@", "T.java"]).stderr).unwrap(),
            standard_error.replace(if cfg!(windows) { "\r\n" } else { "\n" }, "@")
        );
    }

    for args in [
        vec!["-J-Dline.separator=@", "@empty.args"],
        vec!["-J-Dline.separator=@", "@launcher.args"],
        vec!["-g", "-J-Dline.separator=@"],
        vec!["-XDrawDiagnostics", "-proc:only", "-J-Dline.separator=@"],
        vec!["@missing", "-J-Dline.separator=@"],
        vec!["-XDrawDiagnostics", "-J-Dline.separator=@", "T.java"],
    ] {
        let run = |mut command: Command| {
            let out = command
                .current_dir(&workspace.0)
                .args(&args)
                .output()
                .unwrap();
            (out.status.code(), out.stdout, out.stderr)
        };
        assert_eq!(run(common::ravac()), run(jdk("javac")), "{args:?}");
    }
}

#[test]
fn selected_class_completion_matches_javac() {
    let w = Workspace::new("selected-completion");
    fs::create_dir_all(w.0.join("src/p")).unwrap();
    fs::write(
        w.0.join("src/p/Lib.java"),
        "package p; public class Lib { public static class Nested {} }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "lib", "src/p/Lib.java"]),
    );
    for (name, body, options) in [
        ("java.lang.String", "String field;", &[][..]),
        ("java.lang.String", "int field;", &[]),
        ("java.lang.Object", "", &[]),
        ("java.lang.Object", "Object field;", &[]),
        (
            "java.lang.StringBuilder",
            "String m(int n) { return \"a\" + n + \"b\"; }",
            &["-XDstringConcat=inline"],
        ),
        (
            "java.lang.StringBuilder",
            "String m(int n) { return \"a\" + n; }",
            &[],
        ),
        ("p.Lib", "p.Lib v;", &["-sourcepath", "src"]),
        ("p.Lib", "p.Lib v;", &["src/p/Lib.java"]),
        ("p.Lib.Nested", "p.Lib.Nested v;", &["-classpath", "lib"]),
        ("p.Lib$Nested", "p.Lib.Nested v;", &["-classpath", "lib"]),
        ("java.lang.Void", "void m(Void v) { v.voidValue(); }", &[]),
        (
            "java.lang.Double",
            "double m(Double v) { return v.doubleValue(); }",
            &[],
        ),
    ] {
        fs::write(w.0.join("T.java"), format!("class T {{ {body} }}")).unwrap();
        let compile = |mut cmd: Command, out| {
            cmd.current_dir(&w.0)
                .args(["-d", out, "-XDrawDiagnostics"])
                .arg(format!("-XDfailcomplete={name}"))
                .args(options)
                .arg("T.java")
                .output()
                .unwrap()
        };
        let reference = compile(jdk("javac"), "reference");
        let ours = compile(common::ravac(), "ours");
        assert_eq!(
            (ours.status.code(), String::from_utf8(ours.stderr).unwrap()),
            (
                reference.status.code(),
                String::from_utf8(reference.stderr).unwrap()
            ),
            "{name} {body} {options:?}"
        );
    }
}

#[test]
fn expected_diagnostic_keys_match_javac() {
    let w = Workspace::new("expected-diagnostics");
    let missing = "class T { Missing field; }";
    let errors = "class T { Missing field; pkg.Unknown other; }";
    let unchecked = "class T { void f(java.util.List l){l.add(\"x\");} }";
    let mismatch = "class T { void m(int i) {} void f(){m(\"x\");} }";
    let preview =
        "class T { void f(Object o) { switch(o) { case String _ -> {} default -> {} } } }";
    let check = |filename: &str, source: &[u8], options: &[&str], keys: &str, raw: bool| {
        fs::write(w.0.join(filename), source).unwrap();
        let run = |mut cmd: Command, out| {
            cmd.current_dir(&w.0).args(["-d", out]).args(options);
            if raw {
                cmd.arg("-XDrawDiagnostics");
            }
            cmd.arg(format!("-XDexpectKeys={keys}"))
                .arg(filename)
                .output()
                .unwrap()
        };
        let reference = run(jdk("javac"), "reference");
        let ours = run(common::ravac(), "ours");
        let summary = |out: std::process::Output| {
            let stderr = String::from_utf8_lossy(&out.stderr);
            (
                out.status.code(),
                stderr.lines().last().unwrap_or_default().to_owned(),
            )
        };
        assert_eq!(
            summary(ours),
            summary(reference),
            "{source:?} {options:?} {keys} raw={raw}"
        );
    };
    for raw in [false, true] {
        for (source, options, keys) in [
            (
                "class T { interface F { int m(); } void use(F f) {} void go() { use(() -> {}); } }",
                &[][..],
                "compiler.err.cant.apply.symbol",
            ),
            (
                "class T { interface F { int m(); } void use(F f) {} void go() { use(() -> {}); } }",
                &[],
                "compiler.err.prob.found.req",
            ),
            (missing, &[][..], "compiler.err.cant.resolve.location"),
            (missing, &[], "compiler.misc.location"),
            (
                "class T { Runnable f = Missing::run; }",
                &[],
                "compiler.err.cant.resolve.location",
            ),
            (
                "class T {}",
                &["-Xlint:path", "-classpath", "missing"],
                "compiler.warn.path.element.not.found",
            ),
            (missing, &[], "compiler.err.cant.resolve"),
            ("class T {}", &[], "compiler.err.cant.resolve.location"),
            (
                errors,
                &["-Xmaxerrs", "1"],
                "compiler.err.cant.resolve.location, compiler.err.doesnt.exist",
            ),
            (
                unchecked,
                &[],
                "compiler.note.unchecked.filename,compiler.note.unchecked.recompile",
            ),
            (
                unchecked,
                &["-Xlint:rawtypes,unchecked", "-Xmaxwarns", "1"],
                "compiler.warn.unchecked.call.mbr.of.raw.type",
            ),
            (
                preview,
                &["--enable-preview", "--release", "21"],
                "compiler.note.preview.filename,compiler.note.preview.recompile",
            ),
            (
                preview,
                &["--enable-preview", "--release", "21", "-Xlint:preview"],
                "compiler.warn.preview.feature.use.plural",
            ),
            (
                "class T {}",
                &["-source", "8", "-target", "8"],
                "compiler.warn.source.no.bootclasspath",
            ),
        ] {
            check("T.java", source.as_bytes(), options, keys, raw);
        }
        check(
            "module-info.java",
            b"module test { requires not.found; }",
            &[],
            "compiler.err.module.not.found",
            raw,
        );
        fs::remove_file(w.0.join("module-info.java")).unwrap();
        check(
            "T.java",
            b"class T {} // \xff",
            &["-encoding", "UTF-8"],
            "compiler.err.illegal.char.for.encoding",
            raw,
        );
    }
    for key in [
        "compiler.err.cant.apply.symbol",
        "compiler.err.prob.found.req",
        "compiler.note.compressed.diags",
    ] {
        check(
            "T.java",
            mismatch.as_bytes(),
            &["-Xdiags:compact"],
            key,
            true,
        );
    }
}

#[test]
fn printsource_erases_explicit_roots_and_checks_implicit_sources() {
    let w = Workspace::new("printsource");
    let src = w.0.join("src/p");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("Api.java"),
        r#"package p;
import java.util.Map.Entry;
/** API. */ public interface Api<T extends Number> {
    T get(final T value);
    Entry<String, String> entry();
    Helper helper();
}
class Extra { public int n() { return 3; } }
class java {}
"#,
    )
    .unwrap();
    fs::write(src.join("Helper.java"), "package p; class Helper {}").unwrap();
    fs::write(src.join("package-info.java"), "@Deprecated package p;").unwrap();
    for (name, mut compiler) in [("jdk", jdk("javac")), ("native", common::ravac())] {
        let dir = w.0.join(name);
        success(
            compiler
                .current_dir(&w.0)
                .args(["-XD-printsource", "-sourcepath", "src", "-d"])
                .arg(&dir)
                .args(["src/p/Api.java", "src/p/package-info.java"]),
        );
        let mut files: Vec<_> = fs::read_dir(dir.join("p"))
            .unwrap()
            .map(|p| p.unwrap().file_name())
            .collect();
        files.sort();
        assert_eq!(files, ["Api.java", "Extra.java", "java.java"]);
        for class in ["Api.java", "Extra.java", "java.java"] {
            assert_eq!(
                fs::read(dir.join("p").join(class)).unwrap(),
                fs::read(w.0.join("jdk/p").join(class)).unwrap()
            );
        }
        success(
            jdk("javac")
                .current_dir(&w.0)
                .args(["-d", "recompiled", "-sourcepath", "src"])
                .arg(dir.join("p/Api.java"))
                .arg(dir.join("p/java.java"))
                .arg(dir.join("p/Extra.java")),
        );
    }
    fs::write(
        src.join("Helper.java"),
        "package p; class Helper { int broken() { return false; } }",
    )
    .unwrap();
    let mut results = Vec::new();
    for (name, mut compiler) in [("jdk-bad", jdk("javac")), ("native-bad", common::ravac())] {
        let run = compiler
            .current_dir(&w.0)
            .args([
                "-printsource",
                "-XDrawDiagnostics",
                "-sourcepath",
                "src",
                "-d",
                name,
                "src/p/Api.java",
            ])
            .output()
            .unwrap();
        assert!(!run.status.success());
        results.push(run.stderr);
    }
    assert_eq!(results[0], results[1]);
}

#[test]
fn printsource_protects_inputs_and_existing_output_when_generation_fails() {
    let w = Workspace::new("printsource-collisions");
    fs::create_dir(w.0.join("src")).unwrap();
    let original = "\tpublic class A {}\n";
    fs::write(w.0.join("src/A.java"), original).unwrap();
    let mut errors = Vec::new();
    for mut compiler in [jdk("javac"), common::ravac()] {
        let run = compiler
            .current_dir(&w.0)
            .args([
                "-XDrawDiagnostics",
                "-printsource",
                "-d",
                "src",
                "src/A.java",
            ])
            .output()
            .unwrap();
        assert!(!run.status.success());
        errors.push(run.stderr);
        assert_eq!(
            fs::read_to_string(w.0.join("src/A.java")).unwrap(),
            original
        );
    }
    assert_eq!(errors[0], errors[1]);
    fs::create_dir(w.0.join("out")).unwrap();
    fs::write(w.0.join("out/A.java"), "previous").unwrap();
    fs::write(
        w.0.join("src/B.java"),
        "class B { void run(Object x) { synchronized (x) {} } }",
    )
    .unwrap();
    let run = common::ravac()
        .current_dir(&w.0)
        .args(["-printsource", "-d", "out", "src/A.java", "src/B.java"])
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("source output is not implemented"));
    assert_eq!(
        fs::read_to_string(w.0.join("out/A.java")).unwrap(),
        "previous"
    );
    assert!(!w.0.join("out/B.class").exists());
}

#[test]
fn printsource_preserves_nested_bodies_and_qualified_allocations_after_erasure() {
    let w = Workspace::new("printsource-member-new");
    fs::write(
        w.0.join("Test.java"),
        r#"package example;
import java.util.Date;
class Scope<T extends java.util.Date> { class Date{} T[] id(T[] value) { return value; } }
class Holder<T> { T value; }
class Outer {
    class Member { Member() {} Member(int n, String label) {} }
    private class Nested { class Leaf {} }
}
interface Api { class Implicit {} }
class Test extends Holder<Outer> {
    static { new Outer(); }
    { value = new Outer(); ((Outer)value).new Member() {}; value.new Member() {}; }
    Outer get() { return (value); }
    void build(Outer owner) {
        (owner).new Member(1, "one") { int id() { return 1; } class Nested {} };
        new Outer().new Member() {};
        value.new Member();
    }
    public static void main(String[] args) { new Test(); }
}
"#,
    )
    .unwrap();
    for (name, mut compiler) in [("jdk", jdk("javac")), ("native", common::ravac())] {
        success(
            compiler
                .current_dir(&w.0)
                .args(["-printsource", "-d", name, "Test.java"]),
        );
        let dir = w.0.join(name).join("example");
        let mut files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        files.sort();
        assert_eq!(
            files,
            [
                "Api.java",
                "Holder.java",
                "Outer.java",
                "Scope.java",
                "Test.java"
            ]
        );
        for file in files {
            assert_eq!(
                fs::read_to_string(dir.join(&file)).unwrap(),
                fs::read_to_string(w.0.join("jdk/example").join(&file)).unwrap()
            );
        }
    }
    success(
        common::ravac()
            .current_dir(&w.0)
            .args(["-d", "classes", "Test.java"]),
    );
    success(
        jdk("java")
            .current_dir(&w.0)
            .args(["-Xverify:all", "-cp", "classes", "example.Test"]),
    );
    fs::write(w.0.join("Bridge.java"), "class Parent<T> { T get(){ return null; } } class Bridge extends Parent<String> { String get(){ return null; } }").unwrap();
    let sentinel = w.0.join("native/example/Test.java");
    fs::write(&sentinel, "prior output").unwrap();
    let run = common::ravac()
        .current_dir(&w.0)
        .args(["-printsource", "-d", "native", "Test.java", "Bridge.java"])
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("source output is not implemented"));
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "prior output");
    assert!(!w.0.join("native/Parent.java").exists());
}

#[test]
fn printsource_lambdas_use_lowered_methods_and_capture_order() {
    let w = Workspace::new("printsource-lambdas");
    fs::write(
        w.0.join("Methods.java"),
        r#"import java.util.function.*;
import java.util.concurrent.Callable;
import java.lang.invoke.LambdaMetafactory;
class Methods {
  int value;
  interface Nested { default Supplier<Nested> id(){return () -> this;} }
  static Function<int[],int[]> array(){return x->x;}
  static Supplier<String> local(String x){return () -> x;}
  IntSupplier field(){return () -> value;}
  Supplier<Methods> receiver(){return ()->this;}
  static UnaryOperator<String> sam(){return (final String x) -> {return x;};}
  Supplier<Supplier<String>> nested(String s){return () -> () -> s;}
  static Callable<String> checked(){return ()->"yes";}
}
"#,
    )
    .unwrap();
    for (name, mut compiler) in [("jdk", jdk("javac")), ("native", common::ravac())] {
        success(
            compiler
                .current_dir(&w.0)
                .args(["-printsource", "-d", name, "Methods.java"]),
        );
        assert_eq!(
            fs::read_to_string(w.0.join(name).join("Methods.java")).unwrap(),
            fs::read_to_string(w.0.join("jdk/Methods.java")).unwrap()
        );
    }
    fs::write(
        w.0.join("Run.java"),
        r#"
class Run {
    public static void main(String[] args) throws Exception {
        Methods m = new Methods();
        m.value = 9;
        if (!"x".equals(Methods.local("x").get()) || m.field().getAsInt() != 9 ||
            m.receiver().get() != m || !"y".equals(Methods.sam().apply("y")) ||
            !"z".equals(m.nested("z").get().get()) || !"yes".equals(Methods.checked().call())) {
            throw new AssertionError();
        }
    }
}
"#,
    )
    .unwrap();
    success(
        common::ravac()
            .current_dir(&w.0)
            .args(["-d", "classes", "Methods.java", "Run.java"]),
    );
    success(
        jdk("java")
            .current_dir(&w.0)
            .args(["-Xverify:all", "-cp", "classes", "Run"]),
    );
}

#[test]
fn printsource_uses_attributed_calls_and_enclosing_lambda_receivers() {
    let w = Workspace::new("printsource-enclosing-calls");
    fs::write(
        w.0.join("Suite.java"),
        r#"package example;
import java.util.function.Supplier;
class Holder<T> { T value; }
class Suite extends Holder<String> {
    String root() {return "r";}
    String fromField() {return value.trim();}
    class Middle {
        String part = "m";
        class Item {
            static final String expected = "r" + "m" + "!";
            Item(String text, Supplier<String> message) {
                if (!message.get().equals(text)) throw new AssertionError(text);
            }
            Item(String suffix) {
                this(expected, () -> {
                    String body = root() + Middle.this.part;
                    return body + suffix;
                });
            }
        }
    }
}"#,
    )
    .unwrap();
    for (name, mut compiler) in [("jdk", jdk("javac")), ("native", common::ravac())] {
        success(
            compiler
                .current_dir(&w.0)
                .args(["-printsource", "-d", name, "Suite.java"]),
        );
        for file in ["example/Holder.java", "example/Suite.java"] {
            assert_eq!(
                fs::read_to_string(w.0.join(name).join(file)).unwrap(),
                fs::read_to_string(w.0.join("jdk").join(file)).unwrap()
            );
        }
    }
    fs::write(w.0.join("Run.java"), "package example; class Run { public static void main(String[] args){ Suite root = new Suite(); root.new Middle().new Item(\"!\"); } }").unwrap();
    success(
        common::ravac()
            .current_dir(&w.0)
            .args(["-d", "classes", "Suite.java", "Run.java"]),
    );
    success(
        jdk("java")
            .current_dir(&w.0)
            .args(["-Xverify:all", "-cp", "classes", "example.Run"]),
    );
}

#[test]
fn verbose_resolution_reports_committed_calls_in_attribution_order() {
    let src = [(
        "Trace.java",
        r#"
import java.util.*;
import static java.util.Objects.requireNonNull;
class Trace {
    Trace() {}
    Trace(Object o) {}
    Trace(String s) {}
    int val() { return 1; }
    int pick(int x) { return x; }
    void take(Runnable body) {}
    <T> T identity(T arg) { return arg; }
    void run() {
        pick(val() + pick(val()));
        take(() -> System.out.println("x"));
        requireNonNull(identity(2));
        new Trace("x") { int n = val(); };
        List<String> xs = new ArrayList<>();
    }
}
"#,
    )];
    for options in [
        vec!["--debug=verboseResolution=success,applicable"],
        vec!["-XDdebug.verboseResolution=success"],
        vec!["--debug=verboseResolution=success,applicable", "-nowarn"],
        vec![
            "--debug=verboseResolution=success,applicable",
            "-XDexpectKeys=compiler.note.verbose.resolve.multi",
        ],
        vec![
            "--debug=verboseResolution=applicable,success",
            "-nowarn",
            "-XDexpectKeys=compiler.note.verbose.resolve.multi",
        ],
        vec![],
    ] {
        common::compare_diagnostics("verbose-resolution", &src, &options);
    }
}

#[test]
fn header_directory_option_takes_a_value() {
    let w = Workspace::new("header-directory");
    fs::write(w.0.join("T.java"), "class T { native void f(); }").unwrap();
    let mut command = common::ravac();
    command.current_dir(&w.0).args(["-d", "out", "-h", "headers", "T.java"]);
    success(&mut command);
    assert!(w.0.join("out/T.class").exists());
    for help in ["--help", "-help", "-?"] {
        let output = success(common::ravac().arg(help));
        assert!(output.stdout.starts_with(b"usage: ravac"));
    }
    let missing = common::ravac().arg("-h").output().unwrap();
    assert!(!missing.status.success());
}

#[test]
fn command_line_errors_match_javac() {
    let w = Workspace::new("command-line-errors");
    fs::write(w.0.join("T.java"), "class T {}").unwrap();
    fs::write(w.0.join("E.java"), "class E { Missing m; }").unwrap();
    fs::write(w.0.join("S.java"), "class S { int x = ; }").unwrap();
    fs::write(w.0.join("B.java"), "class B { void f() { Missing m; } }").unwrap();
    fs::write(w.0.join("F.java"), "class F { int f() { } }").unwrap();
    fs::write(w.0.join("W.java"), "class W { int x = 1 / 0; }").unwrap();
    fs::write(w.0.join("-.java"), "class Dash {}").unwrap();
    fs::write(w.0.join("Uni.java"), "class Uni { String s = \"æ\"; }").unwrap();
    fs::write(w.0.join("Y.java"), "class Y { void yield() {} void f() { yield(); } }").unwrap();
    fs::create_dir(w.0.join("m2")).unwrap();
    fs::write(w.0.join("m2/module-info.java"), "module m2 { requires no.such; }").unwrap();
    fs::write(w.0.join("afile"), "").unwrap();
    fs::create_dir(w.0.join("a")).unwrap();
    fs::create_dir(w.0.join("dir.java")).unwrap();
    fs::write(w.0.join("flag.args"), "-foo").unwrap();
    fs::write(w.0.join("value.args"), "T.java -d").unwrap();
    let run = |mut cmd: Command, line: &str| {
        let out = cmd
            .current_dir(&w.0)
            .env_remove("JDK_JAVAC_OPTIONS")
            .args(line.split(' '))
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    for (code, lines) in [
        (
            2,
            &[
                "Missing.java",
                "T.java Missing.java -foo",
                "-foo Missing.java",
                "-XDrawDiagnostics dir.java",
                "-foo T.java",
                "T.java -Xfoo",
                "--bogus=1 T.java",
                "-g:bogus T.java",
                "-proc:bogus T.java",
                "-implicit:bogus T.java",
                "-Xlint:bogus T.java",
                "-Xpkginfo:bogus T.java",
                "-d=out T.java",
                "a-b T.java",
                "@flag.args T.java",
                "@value.args",
                "T.java -d",
                "T.java -cp",
                "T.java -sourcepath",
                "T.java -encoding",
                "T.java -source",
                "T.java --target",
                "T.java --release",
                "T.java -s",
                "T.java -h",
                "T.java -processor",
                "T.java -processorpath",
                "T.java -p",
                "T.java --add-modules",
                "T.java -Xmaxerrs",
                "T.java -Xstdout",
                "T.java -A",
                "T.java -A1x=v",
                "--release abc T.java",
                "-source abc T.java",
                "-Xstdout missing/log T.java",
                "-g",
                "-proc:only",
                // Nothing after a faulty source file takes effect.
                "Missing.java -version",
                "Missing.java --help",
                "Missing.java -d afile",
                "Missing.java -source 8",
                // The options before a bad value are still validated.
                "-source 8 T.java -d",
                "-target 8 T.java -d",
                "-Xlint:path -cp nonexistent Missing.java",
                "-nowarn -Xmaxwarns 1 -XDrawDiagnostics -Xlint:path -cp nonexistent T.java -d",
                "-d afile T.java Missing.java",
                "--enable-preview T.java -cp",
                "Nope T.java -d",
                "--module-version x T.java",
                // An unknown option ending in .java is a source file.
                "-foo.java",
                "-g.java T.java",
                "-d.java",
                "--x.java",
                "-Xlint:x.java",
                "-Xpkginfo:x.java",
                "a//Missing.java",
                ".//dir.java",
                "//nonexistent//Missing.java",
                "-g: T.java",
                "-g:,lines T.java",
            ][..],
        ),
        (
            1,
            &[
                "Nope T.java",
                "-XDrawDiagnostics Nope a.B Nope",
                "-processor Nope T.java",
                "-encoding bogus T.java",
                // javac goes on to attribute the sources after rejecting class names.
                "Nope E.java",
                "Nope S.java",
                "Nope W.java",
                "Nope E.java B.java T.java",
                "Nope F.java",
                "Nope -Xmaxerrs 1 E.java",
                "Nope -Werror W.java",
                "Nope",
                "-Xlint:path -cp nonexistent Nope T.java",
                "-Werror -Xlint:path -cp nonexistent Nope T.java",
                "-Xprint -proc:none java.lang.Runnable",
                "a//../E.java",
                // The class names error also follows errors that end the compilation early.
                "-XDrawDiagnostics Nope -encoding US-ASCII Uni.java",
                "-XDrawDiagnostics -Xmaxerrs 1 Nope -encoding US-ASCII Uni.java",
                "Nope m2/module-info.java",
                // -Werror applies to warnings from before the class names error.
                "-Werror --release 11 Nope Y.java",
                "-Werror -Xmaxerrs 1 --release 11 Nope Y.java",
                "-Werror -Xmaxerrs 1 -Xlint:path -cp nonexistent Nope T.java",
            ],
        ),
        (3, &["@missing.args"]),
        (
            0,
            &[
                "-Xmaxerrs abc -Akey=v T.java",
                "-.java",
                "-g:lines, T.java",
                "-g:, T.java",
                "--system=$JAVA_HOME T.java",
            ],
        ),
    ] {
        for line in lines {
            let line = &line.replace("$JAVA_HOME", &std::env::var("JAVA_HOME").unwrap());
            let expected = run(jdk("javac"), line);
            assert_eq!(expected.0, Some(code), "{line}");
            assert_eq!(run(common::ravac(), line), expected, "{line}");
        }
    }
    assert!(!w.0.join("W.class").exists());
    // javac does not count a bad option value as an error: with an informational option and
    // nothing to compile it exits with 0.
    for (code, line) in [
        (0, "-version Missing.java"),
        (0, "-version Missing.java -foo"),
        (0, "-version -d"),
        (0, "--help -d"),
        (0, "--help Missing.java"),
        (0, "--help-lint -A"),
        (0, "-X -source abc"),
        (2, "-version -foo"),
        (2, "-version T.java Missing.java"),
    ] {
        let (expected, actual) = (run(jdk("javac"), line), run(common::ravac(), line));
        assert_eq!(expected.0, Some(code), "{line}");
        assert_eq!((actual.0, &actual.2), (expected.0, &expected.2), "{line}");
        assert!(!actual.1.is_empty(), "{line}");
    }
    // Like javac, the informational options do not stop a compilation.
    for info in ["-version", "--help", "-X"] {
        let out = format!("out{info}");
        success(common::ravac().current_dir(&w.0).args([info, "-d", &out, "T.java"]));
        assert!(w.0.join(out).join("T.class").is_file(), "{info}");
        assert_eq!(run(common::ravac(), info).0, Some(0));
        let invalid = run(common::ravac(), &format!("{info} -foo"));
        assert_eq!(invalid.0, Some(2));
        assert!(invalid.2.starts_with("error: invalid flag: -foo\n"), "{invalid:?}");
    }
    for line in ["--limit-modules java.base T.java", "--limit-modules=com.example.java T.java"] {
        assert_eq!(run(common::ravac(), line), run(common::jdk("javac"), line));
    }
    // An unsupported option stays one when its value ends in .java.
    for line in [
        "-Xbootclasspath/p:patch.java",
        "-Djava.ext.dirs=x.java",
    ] {
        let unsupported = run(common::ravac(), line);
        assert_eq!(unsupported.0, Some(1), "{line}");
        let option = line.split(' ').next().unwrap();
        assert_eq!(unsupported.2, format!("error: ravac: unsupported option '{option}'\n"));
    }
}

#[cfg(unix)]
#[test]
fn xstdout_redirects_compiler_output_like_javac() {
    let w = Workspace::new("xstdout");
    fs::write(w.0.join("T.java"), "class T { Missing m; }").unwrap();
    fs::create_dir(w.0.join("dir.java")).unwrap();
    for args in [
        &["-Xstdout", "log.txt", "T.java"][..],
        &["T.java", "-Xstdout", "log.txt", "-foo"],
        &["-foo", "-Xstdout", "log.txt"],
        &["-Xstdout", "log.txt", "-Xprint", "java.lang.Runnable"],
        &["Missing.java", "-Xstdout", "log.txt"],
        &["T.java", "dir.java", "-Xstdout", "log.txt", "T.java"],
        &["-Xstdout", "log.txt", "Nope", "T.java"],
    ] {
        let run = |mut cmd: Command| {
            let _ = fs::remove_file(w.0.join("log.txt"));
            let out = cmd.current_dir(&w.0).args(args).output().unwrap();
            let log = fs::read_to_string(w.0.join("log.txt")).ok();
            (out.status.code(), out.stdout, out.stderr, log)
        };
        assert_eq!(run(common::ravac()), run(jdk("javac")), "{args:?}");
    }
    let version = common::ravac()
        .current_dir(&w.0)
        .args(["-Xstdout", "log.txt", "-version"])
        .output()
        .unwrap();
    assert!(version.status.success() && version.stdout.is_empty());
    let log = fs::read_to_string(w.0.join("log.txt")).unwrap();
    assert!(log.starts_with("javac "), "{log}");
    // The version reaches the log before the error of a later argument.
    let run = |mut cmd: Command| {
        let args = ["-Xstdout", "log.txt", "-version", "Missing.java", "-foo"];
        let out = cmd.current_dir(&w.0).args(args).output().unwrap();
        let log = fs::read_to_string(w.0.join("log.txt")).unwrap();
        let (version, rest) = log.split_once('\n').unwrap();
        assert!(version.starts_with("javac "), "{log}");
        (out.status.code(), out.stdout, out.stderr, rest.to_owned())
    };
    assert_eq!(run(common::ravac()), run(jdk("javac")));
}

#[test]
fn boot_class_path_replaces_the_platform_for_target_eight() {
    let w = Workspace::new("boot-class-path");
    fs::write(
        w.0.join("Object.java"),
        "package java.lang; public class Object { public int custom() { return 9; } }",
    ).unwrap();
    success(jdk("javac").current_dir(&w.0).args([
        "--release", "8", "-Xlint:-options", "-d", "platform", "Object.java",
    ]));
    fs::write(w.0.join("Use.java"), "class Use { int f() { return custom(); } }").unwrap();
    fs::write(w.0.join("Missing.java"), "class Missing { java.time.Instant time; }").unwrap();
    for (line, code) in [
        ("-bootclasspath platform Use.java", 2),
        ("--release 8 --boot-class-path platform Use.java", 2),
        ("-source 8 -target 8 -bootclasspath platform Use.java", 0),
        ("-source 8 -target 8 --boot-class-path=platform Missing.java", 1),
        ("-source 8 -target 8 -Xbootclasspath:platform Use.java", 0),
        ("-source 8 -target 8 -bootclasspath platform -bootclasspath empty Use.java", 1),
    ] {
        let run = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .arg("-XDrawDiagnostics")
                .args(line.split(' '))
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stderr).unwrap())
        };
        let expected = run(jdk("javac"));
        assert_eq!(expected.0, Some(code), "{line}: {expected:?}");
        assert_eq!(run(common::ravac()), expected, "{line}");
    }
}

#[test]
fn boot_class_path_distinguishes_the_runtime_image_from_jmods() {
    let Some(home) = std::env::var_os("JAVA_HOME") else { return };
    let home = std::path::PathBuf::from(home);
    let w = Workspace::new("boot-platform-archives");
    fs::write(w.0.join("Use.java"), "class Use { String s; }").unwrap();
    for (path, code) in [("lib/modules", 0), ("jmods/java.base.jmod", 1)] {
        let path = home.join(path);
        if !path.is_file() {
            continue;
        }
        // The test JDK can expose the real platform through symlinked directories.
        let path = path.canonicalize().unwrap();
        let run = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-source", "8", "-target", "8", "-bootclasspath"])
                .arg(&path)
                .arg("Use.java")
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stderr).unwrap())
        };
        let expected = run(jdk("javac"));
        assert_eq!(expected.0, Some(code), "{path:?}: {expected:?}");
        assert_eq!(run(common::ravac()), expected, "{path:?}");
    }
}
