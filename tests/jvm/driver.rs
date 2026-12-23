//! Options, output, class and source paths, releases and annotation processing.
use crate::common::{Workspace, execute, javac_major, jdk, success};
use std::{env, fs, process::Command};

#[test]
fn compilation_policy_matches_javac_trace_and_published_classes() {
    let w = Workspace::new("compile-policy");
    fs::write(
        w.0.join("First.java"),
        "class First extends Base { class Inner {} } class Other {}",
    )
    .unwrap();
    fs::write(w.0.join("Rest.java"),
        "class Bad { int m(int n){switch(n){case 0:n++;case 1:return 1;default:return 2;}} } class Base {}").unwrap();
    for order in ["bytodo", "byfile", "simple"] {
        for (suffix, flags) in [
            ("trace", vec!["-XDverboseCompilePolicy"]),
            ("werror", vec!["-XDverboseCompilePolicy", "-Werror"]),
            ("plain", vec!["-Werror"]),
        ] {
            let run = |mut cmd: Command, tool| {
                let dir = w.0.join(format!("{order}-{suffix}-{tool}"));
                fs::create_dir(&dir).unwrap();
                let out = cmd
                    .current_dir(&w.0)
                    .args(["-XDrawDiagnostics", "-Xlint:fallthrough"])
                    .arg(format!("-XDcompilePolicy={order}"))
                    .args(&flags)
                    .arg("-d")
                    .arg(&dir)
                    .args(["First.java", "Rest.java"])
                    .output()
                    .unwrap();
                let mut files = fs::read_dir(dir)
                    .unwrap()
                    .map(|p| p.unwrap().file_name())
                    .collect::<Vec<_>>();
                files.sort();
                (
                    out.status.code(),
                    String::from_utf8(out.stderr).unwrap(),
                    files,
                )
            };
            assert_eq!(
                run(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
                run(jdk("javac"), "javac"),
                "{order} {suffix}"
            );
        }
    }
}

#[test]
fn large_source_batches_report_the_first_bad_file_in_argument_order() {
    let w = Workspace::new("source-order");
    let empty = w.0.join("Empty.java");
    let first = w.0.join("First.java");
    let last = w.0.join("Last.java");
    fs::write(&empty, "").unwrap();
    fs::write(&first, "/*").unwrap();
    fs::write(&last, "/*").unwrap();
    let mut paths = vec![&empty; 128];
    paths[31] = &first;
    paths[96] = &last;
    let run = |mut compiler: Command| {
        let result = compiler.current_dir(&w.0).args(&paths).output().unwrap();
        assert!(!result.status.success());
        String::from_utf8(result.stderr).unwrap()
    };
    let ours = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
    assert_eq!(ours, run(jdk("javac")));
    assert!(ours.find("First.java") < ours.find("Last.java"));
}

#[test]
fn failed_class_publication_cleans_up_staged_files() {
    let w = Workspace::new("publish-error");
    let source = w.0.join("Classes.java");
    let out = w.0.join("out");
    let blocker = out.join("C2.class");
    fs::create_dir_all(&blocker).unwrap();
    let code: String = (0..70).map(|i| format!("class C{i} {{}}\n")).collect();
    fs::write(&source, code).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .arg("-d")
        .arg(&out)
        .arg(&source)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains(&blocker.display().to_string())
    );
    assert!(out.join("C0.class").is_file() && out.join("C1.class").is_file());
    assert!(blocker.is_dir());
    assert_eq!(fs::read_dir(out).unwrap().count(), 3);
}

#[test]
fn failed_type_check_leaves_previous_output_intact() {
    let workspace = Workspace::new("invalid");
    let a = workspace.0.join("A.java");
    let b = workspace.0.join("B.java");
    let out = workspace.0.join("classes");
    fs::write(&a, "class A { static int get(B b) { return 42; } }").unwrap();
    fs::write(&b, "class B { int use() { return A.get(this); } }").unwrap();
    let mut build = Command::new(env!("CARGO_BIN_EXE_ravac"));
    build.arg("-d").arg(&out).arg(&a).arg(&b);
    success(&mut build);
    let old = fs::read(out.join("A.class")).unwrap();
    fs::write(&a, "class A { static int get(B b) { return 17; } }").unwrap();
    fs::write(&b, "class B { int use() { return A.get(0); } }").unwrap();
    let error = build.output().unwrap();
    assert!(!error.status.success());
    let message = String::from_utf8_lossy(&error.stderr);
    assert!(
        message.contains("B.java:1: error: incompatible types: int cannot be converted to B"),
        "{message}"
    );
    assert_eq!(old, fs::read(out.join("A.class")).unwrap());
}

#[test]
fn read_class_signatures_from_a_directory_and_a_jar() {
    let workspace = Workspace::new("classpath");
    let api = workspace.0.join("Api.java");
    fs::write(
        &api,
        r#"package lib;
        public interface Api {
            String TEXT = "Café 🌱";
            int score(int n);
            static Api instance() { return n -> 2*n; }
            static int count(String... values) { return values.length; }
            static int select(String s) { return s.length(); }
            static int select(int x) { return x + 1; }
        }"#,
    )
    .unwrap();
    let lib = workspace.0.join("lib");
    fs::create_dir(&lib).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&lib)
            .arg(&api),
    );
    let jar = workspace.0.join("lib.jar");
    success(jdk("jar").arg("cf").arg(&jar).arg("-C").arg(&lib).arg("."));
    let main = workspace.0.join("Main.java");
    fs::write(
        &main,
        r#"package demo; import lib.Api;
        class Main {
            public static void main(String[] args) {
                Api api = Api.instance();
                System.out.println(Api.TEXT);
                System.out.println(api.score(Api.select(3)));
                System.out.println(Api.select("abc"));
                System.out.println(Api.count());
                System.out.println(Api.count(args));
            }
        }"#,
    )
    .unwrap();
    let out = workspace.0.join("classes");
    for cp in [&lib, &jar] {
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-cp")
                .arg(cp)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        let runtime = env::join_paths([&out, cp]).unwrap();
        let result = success(
            jdk("java")
                .arg("-Xverify:all")
                .arg("-cp")
                .arg(runtime)
                .arg("demo.Main"),
        );
        assert_eq!(result.stdout, "Café 🌱\n8\n3\n0\n0\n".as_bytes());
    }
}

#[test]
fn classpath_shadowing_preserves_directory_and_archive_order() {
    let workspace = Workspace::new("classpath-order");
    let source = workspace.0.join("Choice.java");
    let extra = workspace.0.join("Extra.java");
    let client = workspace.0.join("Main.java");
    fs::write(
        &extra,
        "package lib; public class Extra { public static final String ID = \"!\"; }",
    )
    .unwrap();
    fs::write(&client, "package demo; import lib.*; class Main { public static void main(String[] args) { System.out.println(Choice.ID + Extra.ID); } }").unwrap();

    let mut paths = Vec::new();
    for id in ["directory", "first", "second"] {
        fs::write(
            &source,
            format!(
                "package lib; public class Choice {{ public static final String ID = \"{id}\"; }}"
            ),
        )
        .unwrap();
        let classes = workspace.0.join(id);
        let mut javac = jdk("javac");
        javac.arg("-d").arg(&classes).arg(&source);
        if id == "second" {
            javac.arg(&extra);
        }
        success(&mut javac);
        if id == "directory" {
            paths.push(classes);
        } else {
            let jar = classes.with_extension("jar");
            let mut pack = jdk("jar");
            pack.current_dir(&classes)
                .arg("cf")
                .arg(&jar)
                .arg("lib/Choice.class");
            if id == "second" {
                pack.arg("lib/Extra.class");
            }
            success(&mut pack);
            paths.push(jar);
        }
    }

    let out = workspace.0.join("out");
    for (order, expected) in [
        ([0, 1, 2], "directory"),
        ([1, 0, 2], "first"),
        ([2, 1, 0], "second"),
    ] {
        let cp = env::join_paths(order.map(|i| &paths[i])).unwrap();
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-cp")
                .arg(cp)
                .arg("-d")
                .arg(&out)
                .arg(&client),
        );
        assert_eq!(execute(&out).stdout, format!("{expected}!\n").as_bytes());
    }
}

#[test]
fn unnamed_module_reads_resolved_modules_and_exported_packages() {
    let w = Workspace::new("system-modules");
    let source = w.0.join("Test.java");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .unwrap();
    let compare = |options: &[&str], accepted: bool| {
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler
                .current_dir(&w.0)
                .args(["--system", home])
                .args(options)
                .arg("Test.java")
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                accepted,
                "{compiler:?}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    };
    fs::write(
        &source,
        "import com.sun.tools.javac.util.Context; class Test { Context context; }",
    )
    .unwrap();
    compare(&[], false);
    compare(&["--add-modules=jdk.compiler"], false);
    compare(
        &[
            "--add-exports",
            "jdk.compiler/com.sun.tools.javac.util=java.compiler",
        ],
        false,
    );
    compare(
        &[
            "--add-modules",
            "java.compiler,jdk.compiler",
            "--add-exports=jdk.compiler/com.sun.tools.javac.util=ALL-UNNAMED",
        ],
        true,
    );
    fs::write(
        &source,
        "class Test { jdk.incubator.vector.IntVector vector; }",
    )
    .unwrap();
    compare(&[], false);
    compare(&["--add-modules", "jdk.incubator.vector"], true);
    compare(&["--add-modules", "ravac.missing.module"], false);
}

#[test]
fn source_path_compiles_reachable_units_from_directories_and_jars() {
    let w = Workspace::new("source-path");
    let src = w.0.join("src/p");
    let dependency = w.0.join("lib/q");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dependency).unwrap();
    fs::write(w.0.join("Main.java"), "import p.*; class Main { public static void main(String[] args) { System.out.println(A.value()); } }").unwrap();
    fs::write(src.join("A.java"), "package p; public class A { public static int value() { return q.B.value(); } } class Secondary {}").unwrap();
    fs::write(src.join("Unrelated.java"), "broken {").unwrap();
    fs::write(
        dependency.join("B.java"),
        "package q; public class B { p.A cycle; public static int value() { return 42; } }",
    )
    .unwrap();
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "source.jar", "-C", "lib", "q"]),
    );
    let roots = env::join_paths(["src", "source.jar"]).unwrap();
    for (compiler, out) in [
        (jdk("javac"), "jdk"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "rust"),
    ] {
        for implicit in [true, false] {
            let dest = format!("{out}-{implicit}");
            let mut cmd = Command::new(compiler.get_program());
            success(
                cmd.current_dir(&w.0)
                    .args([
                        "-d",
                        &dest,
                        if implicit {
                            "-implicit:class"
                        } else {
                            "-implicit:none"
                        },
                        "--source-path",
                    ])
                    .arg(&roots)
                    .arg("Main.java"),
            );
            for file in ["p/A.class", "p/Secondary.class", "q/B.class"] {
                assert_eq!(
                    w.0.join(&dest).join(file).exists(),
                    implicit,
                    "{dest}/{file}"
                );
            }
            assert!(w.0.join(&dest).join("Main.class").exists());
            if implicit {
                let run = success(jdk("java").current_dir(&w.0).args([
                    "-Xverify:all",
                    "-cp",
                    &dest,
                    "Main",
                ]));
                assert_eq!(run.stdout, b"42\n");
            }
        }
    }
}

#[test]
fn source_path_reports_files_missing_the_requested_type() {
    let w = Workspace::new("bad-source");
    fs::create_dir_all(w.0.join("src/p")).unwrap();
    fs::write(w.0.join("src/p/A.java"), "package q; class A {}").unwrap();
    fs::create_dir_all(w.0.join("src/java/lang")).unwrap();
    fs::write(
        w.0.join("src/java/lang/Bork.java"),
        "package java.lang; class Other {}",
    )
    .unwrap();
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "source.jar", "-C", "src", "p"]),
    );
    for (path, source, flags) in [
        (
            "src",
            "package p; class Use { void f() { A a; } p.A.Inner first; p.Missing other; }",
            &[][..],
        ),
        ("src", "import p.*; class Use { A first; A again; }", &[]),
        (
            "source.jar",
            "class Use { int f() { return p.A.Inner.VALUE + p.A.VALUE; } }",
            &[],
        ),
        (
            "src",
            "import java.lang.*; class Use { Bork x; }",
            &["--release", "8", "-Xlint:-options"],
        ),
    ] {
        fs::write(w.0.join("Use.java"), source).unwrap();
        let diagnose = |mut compiler: Command| {
            let result = compiler
                .current_dir(&w.0)
                .args(flags)
                .args(["--source-path", path, "-XDrawDiagnostics", "Use.java"])
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            result.stderr
        };
        assert_eq!(
            diagnose(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            diagnose(jdk("javac")),
            "{path}"
        );
    }
}

#[test]
fn source_encoding_applies_to_explicit_directory_and_archived_sources() {
    let w = Workspace::new("source-encoding");
    fs::create_dir(w.0.join("src")).unwrap();
    fs::create_dir(w.0.join("lib")).unwrap();
    fs::write(w.0.join("Main.java"), b"class Main { public static void main(String[] args) { System.out.println(\"\x80\" + A.value() + B.value()); } }").unwrap();
    fs::write(
        w.0.join("src/A.java"),
        b"class A { static String value() { return \"\x9c\"; } }",
    )
    .unwrap();
    fs::write(
        w.0.join("lib/B.java"),
        b"class B { static String value() { return \"\xe9\"; } }",
    )
    .unwrap();
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "src.jar", "-C", "lib", "B.java"]),
    );
    let roots = env::join_paths(["src", "src.jar"]).unwrap();
    for (mut cc, out) in [
        (jdk("javac"), "javac"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        success(
            cc.current_dir(&w.0)
                .args(["-d", out, "-encoding", "Cp1252", "--source-path"])
                .arg(&roots)
                .arg("Main.java"),
        );
        assert_eq!(
            success(jdk("java").current_dir(&w.0).args([
                "-Dfile.encoding=UTF-8",
                "-Xverify:all",
                "-cp",
                out,
                "Main"
            ]))
            .stdout,
            "€œé\n".as_bytes()
        );
    }
}

#[test]
fn malformed_source_encodings_match_javac() {
    let w = Workspace::new("malformed-encoding");
    let encode = |s: &str| {
        s.encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>()
    };
    let mut utf16 = encode("class C {\r\n//🦀\t");
    utf16.extend_from_slice(&[0xd8, 0x00, 0x00, 0x61]);
    utf16.extend(encode("\n}"));
    for (name, data) in [
        ("unicodeBIG", utf16),
        ("utf8", b"class C {\n//a\xed\xa0\x80\xff\n}".to_vec()),
        ("ascii", b"class C {\r//\t\xff\x80\r}".to_vec()),
        ("cp5348", b"class C {\n//\x81\n}".to_vec()),
    ] {
        fs::write(w.0.join("C.java"), data).unwrap();
        let compare = |mut cc: Command| {
            let result = cc
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-encoding", name, "C.java"])
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            assert!(!w.0.join("C.class").exists());
            result.stderr
        };
        assert_eq!(
            compare(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            compare(jdk("javac"))
        );
    }
}

#[test]
fn implicit_source_selection_respects_classpath_order_and_timestamps() {
    use std::time::{Duration, UNIX_EPOCH};
    let w = Workspace::new("source-preference");
    fs::create_dir(w.0.join("bin")).unwrap();
    let helper = w.0.join("Helper.java");
    fs::write(
        &helper,
        "class Helper { static int oldMethod() { return 1; } }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "bin", "Helper.java"]),
    );
    fs::write(
        &helper,
        "class Helper { static int newMethod() { return 2; } }",
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        "class Main { int i = Helper.newMethod(); }",
    )
    .unwrap();
    fs::File::open(&helper)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    let paths = env::join_paths(["bin", "."]).unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        for (flag, expected) in [("-Xprefer:newer", false), ("-Xprefer:source", true)] {
            let result = Command::new(compiler.get_program())
                .current_dir(&w.0)
                .args(["-cp"])
                .arg(&paths)
                .args([flag, "-d", "out", "Main.java"])
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                expected,
                "{compiler:?}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let result = compiler
            .current_dir(&w.0)
            .args(["-cp"])
            .arg(&paths)
            .args(["--source-path", "", "-d", "out", "Main.java"])
            .output()
            .unwrap();
        assert!(!result.status.success());
    }
}

#[test]
fn equal_timestamps_keep_the_first_constant_seen_by_javac() {
    let w = Workspace::new("equal-timestamps");
    let helper = w.0.join("Helper.java");
    fs::write(&helper, "class Helper { static final int X = 1; }").unwrap();
    success(jdk("javac").current_dir(&w.0).args(["-d", "bin", "Helper.java"]));
    fs::write(&helper, "class Helper { static final int X = 2; }").unwrap();
    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    for file in [helper, w.0.join("bin/Helper.class")] {
        fs::OpenOptions::new().write(true).open(file).unwrap()
            .set_modified(stamp).unwrap();
    }
    fs::write(
        w.0.join("Main.java"),
        "class Main { public static void main(String[] a) { System.out.print(Helper.X); } }",
    )
    .unwrap();
    success(jdk("jar").current_dir(&w.0).args([
        "cf", "both.jar", "-C", "bin", "Helper.class", "Helper.java",
    ]));
    for (paths, separate, expected) in [
        (env::join_paths([".", "bin"]).unwrap(), false, b"2"),
        (env::join_paths(["bin", "."]).unwrap(), false, b"1"),
        (env::join_paths([".", "bin"]).unwrap(), true, b"1"),
        ("both.jar".into(), false, b"2"),
    ] {
        for mut compiler in [jdk("javac"), crate::common::ravac()] {
            compiler.current_dir(&w.0).arg("-cp").arg(&paths);
            if separate {
                compiler.args(["--source-path", "."]);
            }
            success(compiler.args(["-implicit:none", "-d", "out", "Main.java"]));
            let run = success(jdk("java").current_dir(&w.0).args(["-cp", "out", "Main"]));
            assert_eq!(run.stdout, expected, "{compiler:?}");
        }
    }
}

#[test]
fn classpath_lookup_distinguishes_type_and_package_case() {
    let w = Workspace::new("package-case");
    fs::write(
        w.0.join("Tools.java"),
        "package tools; public class Tools { public static int n() { return 42; } }",
    )
    .unwrap();
    fs::write(
        w.0.join("Client.java"),
        "package tools; class Client { int i = tools.Tools.n(); }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "bin", "Tools.java"]),
    );
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        success(
            compiler
                .current_dir(&w.0)
                .args(["-cp", "bin", "-d", "out", "Client.java"]),
        );
    }
}

#[test]
fn stop_policies_match_javac_diagnostics_and_output() {
    let w = Workspace::new("stop-policy");
    let valid =
        "class Unit { static Runnable f() { return new Runnable() { public void run() {} }; } }";
    let flow = "class Unit { int f() {} void g() { int n; System.out.println(n); } }";
    let mixed = "class Unit { int f() {} int n = \"bad\"; }";
    for (i, (text, options)) in [
        (valid, vec!["--should-stop=at=FLOW", "-XDdev"]),
        (valid, vec!["--should-stop", "ifNoError=FLOW"]),
        (valid, vec!["-XDshould-stop.ifNoError=ATTR"]),
        (flow, vec!["-XDshould-stop.ifError=ATTR"]),
        (flow, vec!["--should-stop=ifNoError=ATTR"]),
        (
            mixed,
            vec!["-XDshould-stop.at=FLOW", "--should-stop=ifError=ATTR"],
        ),
        (mixed, vec!["--should-stop=ifNoError=ATTR;ifError=FLOW"]),
        (
            "class Unit { Missing f; int t() {} }",
            vec!["--should-stop=at=FLOW"],
        ),
        ("class Unit { { break; } }", vec!["--should-stop=at=FLOW"]),
        (
            "class Unit { void f() throws Exception {} void g() { f(); } }",
            vec!["--should-stop=ifNoError=ATTR"],
        ),
    ]
    .into_iter()
    .chain((javac_major() >= 25).then_some((
        "class Unit {} class Bad { void f(){return; System.out.println();} }",
        vec!["--release", "21", "--should-stop=ifError=WARN"],
    )))
    .enumerate()
    {
        fs::write(w.0.join("Unit.java"), text).unwrap();
        let run = |mut compiler: Command, label| {
            let dest = w.0.join(format!("{label}-{i}"));
            let result = compiler
                .current_dir(&w.0)
                .args(&options)
                .args(["-XDrawDiagnostics", "-d"])
                .arg(&dest)
                .arg("Unit.java")
                .output()
                .unwrap();
            let files = ["Unit.class", "Unit$1.class"].map(|f| dest.join(f).is_file());
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
                files,
            )
        };
        let expected = run(jdk("javac"), "jdk");
        assert_eq!(
            run(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
            expected,
            "{text} {options:?}"
        );
    }
}

#[test]
fn source_target_and_platform_are_independent() {
    let w = Workspace::new("source-target");
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
strictfp class Main {
    private static String value() { return java.util.List.of("ok").get(0); }
    static class Nested { static String read() { return value(); } }
    public static void main(String[] args) { System.out.println(Nested.read()); }
}"#,
    )
    .unwrap();
    for (args, target) in [
        (vec!["-source", "1.8", "-target", "8"], 8),
        (vec!["--source=8", "--target=11"], 11),
        (vec!["--source", "16"], javac_major()),
    ] {
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .current_dir(&w.0)
                .args(args)
                .args(["-Xlint:-options", "-d", ".", "Main.java"]),
        );
        for name in ["Main", "Main$Nested"] {
            let class = w.0.join("demo").join(format!("{name}.class"));
            assert_eq!(&fs::read(&class).unwrap()[6..8], &[0, target + 44]);
            let dump =
                String::from_utf8(success(jdk("javap").arg("-v").arg(class)).stdout).unwrap();
            assert_eq!(dump.contains("ACC_STRICT"), target < 17);
            assert_eq!(
                dump.contains("NestHost:") || dump.contains("NestMembers:"),
                target >= 11
            );
        }
        assert_eq!(execute(&w.0).stdout, b"ok\n");
    }
    fs::write(w.0.join("Pair.java"), "record Pair(int x) {}").unwrap();
    for (args, valid) in [
        (vec!["--source=15", "--target=21"], false),
        (vec!["--source=16", "--target=21"], true),
        (vec!["--source=17", "--target=16"], false),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(&args)
            .args(["-Xlint:-options", "Pair.java"])
            .output()
            .unwrap();
        assert_eq!(run.status.success(), valid, "{args:?}");
    }
}

#[test]
fn version_option_diagnostics_and_exit_codes() {
    let w = Workspace::new("version-options");
    fs::write(w.0.join("A.java"), "class A {}").unwrap();
    let usage = "Usage: javac <options> <source files>\nuse --help for a list of possible options\n";
    let (conflict, explicit_conflict) = if javac_major() >= 22 {
        (
            format!("- compiler.err.target.default.source.conflict: {}, 1.8\n", javac_major()),
            "- compiler.err.source.target.conflict: 1.8, 1.7\n",
        )
    } else {
        (
            format!("- compiler.warn.target.default.source.conflict: 1.8, {}\n", javac_major()),
            "- compiler.warn.source.target.conflict: 1.8, 8\n",
        )
    };
    let release_conflict =
        format!("error: option --target cannot be used together with --release\n{usage}");
    let invalid_source = format!("error: invalid source release: 1.11\n{usage}");
    let (boot_detail, system_detail) = if javac_major() >= 22 {
        (
            ", (compiler.misc.source.no.bootclasspath: 8)",
            ", (compiler.misc.source.no.system.modules.path.with.target: 16, 16)",
        )
    } else {
        ("", "")
    };
    let boot = format!(
        "- compiler.warn.source.no.bootclasspath: 8{boot_detail}\n- compiler.err.warnings.and.werror\n1 error\n1 warning\nonly showing the first 1 warnings, of 3 total; use -Xmaxwarns if you would like to see more\n"
    );
    let system =
        format!("- compiler.warn.source.no.system.modules.path: 16{system_detail}\n1 warning\n");
    for (args, status, message) in [
        ("--source=1.8 -Werror -Xmaxwarns 1", 1, boot.as_str()),
        ("-source 16 --target=16", 0, system.as_str()),
        ("-source 1.8 -target 8 -Werror -Xlint:-options", 0, ""),
        ("--target=1.8", 2, conflict.as_str()),
        ("-source 1.8 -target 1.7", 2, explicit_conflict),
        (
            "--source=7 --target=7 -nowarn",
            2,
            "- compiler.err.option.removed.source: 7, 8\n- compiler.err.option.removed.target: 7, 8\n",
        ),
        ("--release=11 -target 11", 2, release_conflict.as_str()),
        ("--source=1.11", 2, invalid_source.as_str()),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(args.split_whitespace())
            .args(["-XDrawDiagnostics", "A.java"])
            .output()
            .unwrap();
        assert_eq!(run.status.code(), Some(status), "{args}");
        assert_eq!(String::from_utf8_lossy(&run.stderr), message, "{args}");
    }
}

#[test]
fn version_option_validation_matches_javac() {
    let w = Workspace::new("version-validation");
    fs::write(w.0.join("A.java"), "class A {}").unwrap();
    let latest = javac_major();
    let preview_release = format!("--enable-preview --release {latest}");
    let preview_target = format!("--enable-preview -source {latest} -target 17");
    let cases = [
        "-target 17",
        "-target 17 -XDrawDiagnostics",
        "-source 17 -target 11",
        "-source 17 -target 11 -XDrawDiagnostics",
        "--release 17 -source 17 -target 17",
        "--release 26 -source 17",
        "--enable-preview -source 1.8",
        "-source 8 -target 1.8",
        "-target 17 -nowarn",
        "-source 1.9 -target 1.8",
        "--release abc",
        "--release 7",
        "-source abc",
        "-target 26",
        "-source 17",
        "-source 17 -Xlint:-options",
        "-source 11 -target 17",
        "-source 11 -target 17 -XDrawDiagnostics",
        "-source 8 -Xlint:-options",
        "-source 7 -target 7",
        "-source 1.3 -target 1.1",
        "-target 8",
        "--enable-preview",
        "--enable-preview --release 17 -XDrawDiagnostics",
        "--enable-preview -target 17",
        preview_release.as_str(),
        preview_target.as_str(),
    ];
    for (i, args) in cases.into_iter().enumerate() {
        for argfile in [false, true] {
            if argfile && i >= 8 {
                continue;
            }
            let run = |mut command: Command, tool: &str| {
                command
                    .current_dir(&w.0)
                    .arg("-d")
                    .arg(w.0.join(format!("out-{tool}")));
                if argfile {
                    fs::write(w.0.join("options"), args).unwrap();
                    command.arg("@options");
                } else {
                    command.args(args.split_whitespace());
                }
                let output = command.arg("A.java").output().unwrap();
                (
                    output.status.code(),
                    String::from_utf8(output.stdout).unwrap(),
                    String::from_utf8(output.stderr).unwrap(),
                )
            };
            assert_eq!(
                run(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
                run(jdk("javac"), "javac"),
                "{args} (argument file: {argfile})"
            );
        }
    }
}

#[test]
fn release_selects_platform_methods_and_classfile_version() {
    let w = Workspace::new("release-symbols");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .unwrap();
    let source = w.0.join("Main.java");
    let compile = |release: &str| {
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .env("JAVA_HOME", home)
            .current_dir(&w.0)
            .arg(format!("--release={release}"))
            .arg(&source)
            .output()
            .unwrap()
    };
    fs::write(
        &source,
        "class Main { public static void main(String[] a) { System.out.println(42); } }",
    )
    .unwrap();
    for release in 8u8..=21 {
        let result = compile(&release.to_string());
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            &fs::read(w.0.join("Main.class")).unwrap()[6..8],
            &[0, 44 + release]
        );
        assert_eq!(
            success(
                jdk("java")
                    .arg("-Xverify:all")
                    .arg("-cp")
                    .arg(&w.0)
                    .arg("Main")
            )
            .stdout,
            b"42\n"
        );
    }
    fs::write(
        &source,
        "class Main { Object f() { return java.util.List.of(); } }",
    )
    .unwrap();
    assert!(!compile("8").status.success());
    assert!(compile("9").status.success());
    fs::write(
        &source,
        "class Main { Object f() { return java.util.HexFormat.of(); } }",
    )
    .unwrap();
    assert!(!compile("16").status.success());
    assert!(compile("17").status.success());
    fs::write(
        &source,
        "class Main { int f(String s) { return s.indexOf(65, 0, 2); } }",
    )
    .unwrap();
    for (release, expected) in [("17", false), ("20", false), ("21", true)] {
        assert_eq!(compile(release).status.success(), expected);
        assert_eq!(
            jdk("javac")
                .current_dir(&w.0)
                .args(["--release", release])
                .arg(&source)
                .output()
                .unwrap()
                .status
                .success(),
            expected
        );
    }
}

#[test]
fn debug_options_control_stack_traces_and_variable_tables() {
    let w = Workspace::new("debug-tables");
    let source = r#"class Debug<T> implements Comparable<Debug<T>> {
    static final long CONSTANT = 42;
    public int compareTo(Debug<T> other) { return 0; }
    T pick(T input, long count) {
        T chosen = input;
        if (count > 1) {
            int local = 2;
            System.out.println(local);
        }
        return chosen;
    }
    static class Helper {
        void fail() {
            // end comment\u000a throw new IllegalStateException();
        }
    }
    public static void main(String[] args) {
        new Helper().fail();
    }
}"#;
    fs::write(w.0.join("Other.java"), source.replace('\n', "\r\n")).unwrap();
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|s| s.trim().strip_prefix("java.home = "))
        .unwrap();
    for (flags, file, lines, vars) in [
        (vec![], true, true, false),
        (vec!["-g"], true, true, true),
        (vec!["-g", "-g:none"], false, false, false),
        (vec!["-g:source,vars"], true, false, true),
        (vec!["-g:lines"], false, true, false),
    ] {
        let mut traces = Vec::new();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            success(
                compiler
                    .current_dir(&w.0)
                    .env("JAVA_HOME", home)
                    .args(&flags)
                    .arg("Other.java"),
            );
            let result = success(jdk("javap").current_dir(&w.0).args(["-v", "Debug.class"]));
            let dump = String::from_utf8(result.stdout).unwrap();
            assert_eq!(dump.contains("SourceFile: \"Other.java\""), file);
            assert_eq!(dump.contains("LineNumberTable:"), lines);
            assert_eq!(dump.contains("LocalVariableTable:"), vars);
            assert_eq!(dump.contains("LocalVariableTypeTable:"), vars);
            assert!(!dump.contains("static {};"));
            if vars {
                let entries: Vec<Vec<_>> = dump
                    .lines()
                    .map(|s| s.split_whitespace().collect())
                    .collect();
                for fields in [
                    ["5", "local", "I"],
                    ["4", "chosen", "TT;"],
                    ["2", "count", "J"],
                ] {
                    assert!(
                        entries.iter().any(|e| e.len() == 5 && e[2..] == fields),
                        "{fields:?}"
                    );
                }
            }
            let run = jdk("java")
                .current_dir(&w.0)
                .args(["-Xverify:all", "Debug"])
                .output()
                .unwrap();
            let trace = String::from_utf8(run.stderr).unwrap();
            assert!(trace.contains("java.lang.IllegalStateException"));
            if file && lines {
                assert!(trace.contains("Debug$Helper.fail(Other.java:14)"));
            }
            traces.push(trace);
        }
        assert_eq!(traces[0], traces[1]);
    }
}

#[test]
fn annotation_processors_generate_sources_resources_and_binary_dependencies() {
    let w = Workspace::new("processing-rounds");
    fs::write(
        w.0.join("Value.java"),
        "package dep; public class Value { public static int answer() { return 42; } }",
    )
    .unwrap();
    fs::write(w.0.join("Gen.java"), r#"
import com.sun.source.tree.ReturnTree;
import com.sun.source.util.*;
import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.*;
import javax.tools.StandardLocation;
@SupportedAnnotationTypes("*")
@SupportedOptions({"label", "fail"})
public class Gen extends AbstractProcessor {
    private int rounds;
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        Filer filer = processingEnv.getFiler();
        try {
            // JMH's annotation processor, used by Vavr, loads this class.
            Class.forName("sun.misc.Unsafe");
            if (round.processingOver()) {
                var trees = Trees.instance(processingEnv);
                JavacTask.instance(processingEnv).addTaskListener(new TaskListener() {
                    public void finished(TaskEvent e) {
                        if (e.getKind() != TaskEvent.Kind.ANALYZE ||
                            !e.getTypeElement().getQualifiedName().contentEquals("p.First")) return;
                        new TreePathScanner<Void,Void>() {
                            public Void visitReturn(ReturnTree tree, Void p) {
                                System.out.println(trees.getTypeMirror(new TreePath(getCurrentPath(), tree.getExpression())));
                                return null;
                            }
                        }.scan(trees.getPath(e.getTypeElement()), null);
                        if (processingEnv.getOptions().containsKey("fail")) {
                            processingEnv.getMessager().printMessage(javax.tools.Diagnostic.Kind.ERROR, "listener failed");
                            return;
                        }
                        try (var out = filer.createSourceFile("p.Late").openWriter()) {
                            out.write("package p; class Late { Missing value; }");
                        } catch (java.io.IOException ex) { throw new AssertionError(ex); }
                    }
                });
                try (var out = filer.createResource(StandardLocation.CLASS_OUTPUT, "", "result.txt").openWriter()) {
                    out.write(processingEnv.getOptions().get("label") + ":" + rounds);
                }
            } else if (++rounds == 1) {
                try (var in = getClass().getResourceAsStream("/dep/Value.class");
                     var out = filer.createClassFile("dep.Value").openOutputStream()) {
                    in.transferTo(out);
                }
                try (var out = filer.createSourceFile("p.First").openWriter()) {
                    out.write("package p; public class First { public static int f() { return Next.f(); } }");
                }
            } else if (rounds == 2) {
                try (var out = filer.createSourceFile("p.Next").openWriter()) {
                    out.write("package p; public class Next { public static int f() { return dep.Value.answer(); } }");
                }
            }
        } catch (Exception e) { throw new AssertionError(e); }
        return true;
    }
}
"#).unwrap();
    fs::write(w.0.join("Main.java"), "package p; public class Main { public static void main(String[] a) { System.out.println(First.f()); } }").unwrap();
    success(jdk("javac").current_dir(&w.0).args([
        "--release",
        "17",
        "-proc:none",
        "-d",
        "processors",
        "Gen.java",
        "Value.java",
    ]));
    let services = w.0.join("processors/META-INF/services");
    fs::create_dir_all(&services).unwrap();
    fs::write(
        services.join("javax.annotation.processing.Processor"),
        "Gen\n",
    )
    .unwrap();
    for disabled in [false, true] {
        let dest = if disabled { "disabled" } else { "automatic" };
        let mut cmd = crate::common::ravac();
        cmd.current_dir(&w.0).args(["-cp", "processors", "-Alabel=ran", "-d", dest]);
        if disabled {
            cmd.arg("-proc:none");
        }
        let result = cmd.arg("Main.java").output().unwrap();
        let auto = !disabled && javac_major() < 23;
        assert_eq!(result.status.success(), auto, "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(w.0.join(dest).join("result.txt").is_file(), auto);
    }
    fs::write(w.0.join("Plain.java"), "package p; class Plain {}").unwrap();
    for mut cmd in [jdk("javac"), crate::common::ravac()] {
        // Rejected class names keep a discovered processor from running.
        let args = ["-cp", "processors", "-Alabel=ran", "-d", ".", "Nope", "Plain.java"];
        let result = cmd.current_dir(&w.0).args(args).output().unwrap();
        let errors = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(1), "{errors}");
        assert!(errors.contains("error: Class names, 'Nope', are only accepted"), "{errors}");
        assert!(!w.0.join("result.txt").exists());
    }
    for (dir, mut cmd) in [("named-javac", jdk("javac")), ("named-ravac", crate::common::ravac())] {
        // With processing, class names and sources compile without a destination.
        fs::create_dir_all(w.0.join(dir).join("sub")).unwrap();
        fs::write(w.0.join(dir).join("sub/Plain.java"), "package p; class Plain {}").unwrap();
        success(cmd.current_dir(w.0.join(dir)).args([
            "-cp", "../processors", "-processor", "Gen", "java.lang.Runnable", "sub/Plain.java",
        ]));
        assert!(w.0.join(dir).join("sub/Plain.class").is_file(), "{dir}");
        assert!(!w.0.join(dir).join("p/Plain.class").exists(), "{dir}");
    }
    for (dest, mode, mut compiler) in [
        (
            "only",
            "-proc:only",
            Command::new(env!("CARGO_BIN_EXE_ravac")),
        ),
        (
            "full",
            "-proc:full",
            Command::new(env!("CARGO_BIN_EXE_ravac")),
        ),
        ("reference", "-proc:full", jdk("javac")),
    ] {
        let generated = w.0.join(dest).join("generated");
        fs::create_dir_all(&generated).unwrap();
        fs::write(generated.join("Old.java"), "invalid stale source").unwrap();
        let output = success(
            compiler
                .current_dir(&w.0)
                .env("JDK_JAVAC_OPTIONS", "--release 17")
                .args([
                    mode,
                    "--processor-path",
                    "processors",
                    "-Alabel=ran",
                    "-d",
                    dest,
                    "-s",
                ])
                .arg(&generated)
                .arg("Main.java"),
        );
        assert_eq!(
            output.stdout,
            if mode == "-proc:full" {
                &b"int\n"[..]
            } else {
                &[]
            }
        );
        let out = w.0.join(dest);
        assert_eq!(fs::read_to_string(out.join("result.txt")).unwrap(), "ran:3");
        assert!(out.join("dep/Value.class").exists());
        assert!(generated.join("p/Next.java").exists());
        assert_eq!(generated.join("p/Late.java").exists(), mode == "-proc:full");
        assert!(!out.join("p/Late.class").exists());
        for class in ["Main", "First", "Next"] {
            assert_eq!(
                out.join(format!("p/{class}.class")).exists(),
                mode == "-proc:full"
            );
        }
        if mode == "-proc:full" {
            assert_eq!(
                success(
                    jdk("java")
                        .args(["-Xverify:all", "-cp"])
                        .arg(out)
                        .arg("p.Main")
                )
                .stdout,
                b"42\n"
            );
        }
    }
    fs::write(w.0.join("Good.java"), "class Good {}").unwrap();
    for (dest, mut compiler) in [
        ("listener-error", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ("reference-error", jdk("javac")),
    ] {
        let output = compiler
            .current_dir(&w.0)
            .args([
                "-proc:full",
                "-XDrawDiagnostics",
                "--processor-path",
                "processors",
                "-Alabel=ran",
                "-Afail",
                "-d",
                dest,
                "Good.java",
                "Main.java",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            output.stderr,
            b"- compiler.err.proc.messager: listener failed\n1 error\n"
        );
        assert!(w.0.join(dest).join("Good.class").exists());
        assert!(!w.0.join(dest).join("p/First.class").exists());
    }
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args([
                "-proc:none",
                "-processor",
                "Missing",
                "--release",
                "17",
                "-d",
                "direct",
                "-cp",
                "full",
                "Main.java",
                "full/generated/p/First.java",
                "full/generated/p/Next.java",
            ]),
    );
    for class in ["Main", "First", "Next"] {
        let path = format!("p/{class}.class");
        assert_eq!(
            fs::read(w.0.join("direct").join(&path)).unwrap(),
            fs::read(w.0.join("full").join(path)).unwrap()
        );
    }
}

#[test]
fn annotation_processing_preserves_deprecation_across_rounds() {
    let w = Workspace::new("processing-deprecation");
    fs::write(
        w.0.join("Generate.java"),
        r#"
import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.TypeElement;
@SupportedAnnotationTypes("*")
@SupportedOptions("deprecated")
public class Generate extends AbstractProcessor {
    boolean generated;
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        if (!generated) {
            generated = true;
            try (var out = processingEnv.getFiler().createSourceFile("Base").openWriter()) {
                String mark = processingEnv.getOptions().containsKey("deprecated") ? "@Deprecated " : "";
                out.write(mark + "class Base { " + mark + "static class Nested {} }");
            } catch (java.io.IOException e) { throw new RuntimeException(e); }
        }
        return false;
    }
}
"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-proc:none", "-d", "proc", "Generate.java"]),
    );
    fs::write(
        w.0.join("Use.java"),
        r#"/*🦀*/ class Use extends \u0042ase {
        java.util.Map<Base,Base> value;
        @SuppressWarnings("deprecation") Base ignored;
        void body() { Base local; Base.Nested nested; }
    }
    record Pair(Base value) { Pair(Base value) { this.value = value; } }"#,
    )
    .unwrap();
    for folder in ["javac", "ravac"] {
        fs::create_dir(w.0.join(folder)).unwrap();
        fs::write(w.0.join(folder).join("keep"), b"untouched").unwrap();
    }
    for (raw, deprecated) in [true, false]
        .into_iter()
        .flat_map(|raw| [true, false, false].map(|deprecated| (raw, deprecated)))
    {
        let compile = |mut cmd: Command, dir: &str| {
            cmd.current_dir(&w.0).args([
                "--release",
                "21",
                "-processorpath",
                "proc",
                "-processor",
                "Generate",
                "-d",
                dir,
                "-cp",
                dir,
                "-Xlint:deprecation",
            ]);
            if raw {
                cmd.arg("-XDrawDiagnostics");
            }
            if deprecated {
                cmd.arg("-Adeprecated");
            }
            let result = cmd.arg("Use.java").output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stderr).unwrap()
        };
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
            compile(jdk("javac"), "javac")
        );
        assert_eq!(fs::read(w.0.join("ravac/keep")).unwrap(), b"untouched");
        assert_eq!(
            fs::read(w.0.join("ravac/Base.java")).unwrap(),
            fs::read(w.0.join("javac/Base.java")).unwrap()
        );
    }
}

#[test]
fn annotation_processing_with_release_11_on_the_host_jdk() {
    let w = Workspace::new("process-release11");
    fs::write(
        w.0.join("Generator.java"),
        r#"import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.TypeElement;
@SupportedAnnotationTypes("*")
public class Generator extends AbstractProcessor {
    private boolean written;
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        if (!written) {
            written = true;
            try (var out = processingEnv.getFiler().createSourceFile("Base").openWriter()) {
                out.write("@Deprecated class Base { static int value() { return 42; } }");
            } catch (java.io.IOException e) { throw new RuntimeException(e); }
        }
        return true;
    }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        "class Main extends Base { public static void main(String[] a) { System.out.println(value()); } }",
    )
    .unwrap();
    success(jdk("javac").current_dir(&w.0).args([
        "--release", "11", "-proc:none", "-d", "proc", "Generator.java",
    ]));
    let compile = |mut compiler: Command, out: &str| {
        success(compiler.current_dir(&w.0).args([
            "--release", "11", "-XDrawDiagnostics", "-Xlint:deprecation",
            "-processorpath", "proc", "-processor", "Generator",
            "-s", out, "-d", out, "Main.java",
        ]))
    };
    let expected = compile(jdk("javac"), "reference");
    let actual = compile(crate::common::ravac(), "out");
    assert_eq!(actual.stderr, expected.stderr);
    let run = success(jdk("java").current_dir(&w.0).args(["-Xverify:all", "-cp", "out", "Main"]));
    assert_eq!(String::from_utf8(run.stdout).unwrap().trim(), "42");
}

#[test]
fn processors_observe_compiler_source_and_preview_options() {
    let w = Workspace::new("processor-source-version");
    fs::write(
        w.0.join("Levels.java"),
        r#"import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.TypeElement;
@SupportedAnnotationTypes("*")
public class Levels extends AbstractProcessor {
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        if (!round.processingOver())
            System.out.println(processingEnv.getSourceVersion() + " " + processingEnv.isPreviewEnabled());
        return true;
    }
}"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-proc:none", "Levels.java"]),
    );
    let compile = |mut compiler: Command, flags: &[&str]| {
        success(
            compiler
                .current_dir(&w.0)
                .args(["-processor", "Levels", "-proc:only", "-XDrawDiagnostics"])
                .args(flags)
                .arg("Levels.java"),
        )
    };
    let default = compile(jdk("javac"), &[]);
    let latest = std::str::from_utf8(&default.stdout)
        .unwrap()
        .trim()
        .strip_prefix("RELEASE_")
        .unwrap()
        .strip_suffix(" false")
        .unwrap();
    let mut cases = vec![vec!["--source=17", "--target=21"], vec!["--release", "17"]];
    if latest.parse::<u8>().unwrap() <= 25 {
        cases.extend([
            vec![],
            vec!["--target", latest],
            vec!["-source", latest, "--enable-preview"],
        ]);
    }
    for flags in cases {
        let expected = compile(jdk("javac"), &flags);
        let actual = compile(Command::new(env!("CARGO_BIN_EXE_ravac")), &flags);
        assert_eq!(actual.stdout, expected.stdout, "{flags:?}");
        assert_eq!(actual.stderr, expected.stderr, "{flags:?}");
    }
}

#[test]
fn processor_failures_stop_compilation_and_preserve_exit_codes() {
    let w = Workspace::new("processor-errors");
    fs::write(
        w.0.join("Check.java"),
        r#"
import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.*;
@SupportedAnnotationTypes("*")
@SupportedOptions("crash")
public class Check extends AbstractProcessor {
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        if (!round.processingOver()) {
            if (processingEnv.getSourceVersion() != SourceVersion.RELEASE_21)
                throw new AssertionError(processingEnv.getSourceVersion());
            if (processingEnv.getOptions().containsKey("crash"))
                throw new IllegalStateException("processor crashed");
            processingEnv.getMessager().printError("processor rejected source");
        }
        return true;
    }
}
"#,
    )
    .unwrap();
    fs::write(w.0.join("App.java"), "class App {}").unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-proc:none", "-d", "processors", "Check.java"]),
    );
    for (options, code, diagnostic) in [
        (&[][..], 1, "processor rejected source"),
        (&["-Acrash"][..], 3, "processor crashed"),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args([
                "--release",
                "21",
                "-processor",
                "Check",
                "--processor-path=processors",
                "-d",
                "out",
            ])
            .args(options)
            .arg("App.java")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(code), "{stderr}");
        assert!(stderr.contains(diagnostic), "{stderr}");
        assert!(!w.0.join("out/App.class").exists());
    }
    fs::write(w.0.join("App.java"), "class App { int f(){ Missing x; } }").unwrap();
    for flags in [
        vec![],
        vec!["-proc:only", "-XDshould-stop.ifError=ATTR"],
        vec!["-XDshould-stop.ifError=ATTR"],
        vec!["-XDshould-stop.ifError=FLOW", "-Xmaxerrs", "1"],
        vec!["-XDshould-stop.ifError=GENERATE"],
    ] {
        if flags.contains(&"-XDshould-stop.ifError=GENERATE") {
            fs::write(w.0.join("App.java"), "class App {}").unwrap();
        }
        let compile = |mut cmd: Command| {
            cmd.current_dir(&w.0)
                .args([
                    "--release",
                    "21",
                    "-processor",
                    "Check",
                    "--processor-path=processors",
                    "-XDrawDiagnostics",
                    "-d",
                    "out",
                ])
                .args(&flags)
                .arg("App.java")
                .output()
                .unwrap()
        };
        let expected = compile(jdk("javac"));
        let actual = compile(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert_eq!(actual.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&actual.stderr),
            String::from_utf8_lossy(&expected.stderr),
            "{flags:?}"
        );
        assert!(!w.0.join("out/App.class").exists());
    }
    fs::write(w.0.join("App.java"), "class App {}").unwrap();
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(["-proc:full", "-Werror", "-d", "out", "App.java"]),
    );
    assert!(w.0.join("out/App.class").exists());
}

#[test]
fn lint_path_keeps_usable_archives_and_reports_search_paths_in_option_order() {
    let w = Workspace::new("lint-path");
    fs::write(w.0.join("D.java"), "package lib; public class D {}").unwrap();
    fs::create_dir(w.0.join("libout")).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "libout", "D.java"]),
    );
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "valid.data", "-C", "libout", "."]),
    );
    fs::write(w.0.join("C.java"), "class C { lib.D field; }").unwrap();
    fs::write(w.0.join("loose.file"), "text").unwrap();
    let cp = env::join_paths(["absent", "absent", "valid.data", "loose.file"]).unwrap();
    let cp = cp.to_str().unwrap();
    for options in [
        vec!["-Xlint:path", "-cp", cp, "--source-path", "absent"],
        vec!["-Xlint:path", "--source-path", "absent", "-cp", cp],
        vec!["-Xlint:path", "-cp", cp, "-Werror"],
        vec!["-Xlint:all,-path", "-Werror", "-cp", cp],
    ] {
        let compile = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(&options)
                .args(["-XDrawDiagnostics", "C.java"])
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stderr).unwrap())
        };
        let reference = compile(jdk("javac"));
        assert_eq!(
            reference.0,
            Some(i32::from(
                options.contains(&"-Werror") && options.contains(&"-Xlint:path")
            ))
        );
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            reference,
            "{options:?}"
        );
    }
}

#[test]
fn preview_classes_match_javac_and_require_the_preview_vm() {
    let w = Workspace::new("preview-classes");
    fs::write(
        w.0.join("Main.java"),
        r#"import java.util.function.IntUnaryOperator;
enum Value { FIRST }
int seed = 40;
void main(String[] args) {
    IntUnaryOperator op = (var _) -> seed + 2;
    System.out.println(Value.FIRST + ":" + op.applyAsInt(0));
}
"#,
    )
    .unwrap();
    fs::write(w.0.join("Plain.java"), "class Plain {}").unwrap();
    let jdk21 = success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 21");
    // The source uses the preview features of Java 21, which only javac 21 accepts.
    if !jdk21 {
        return;
    }
    for (out, mut compiler) in [
        ("ours", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ("reference", jdk("javac")),
    ] {
        let dest = w.0.join(out);
        fs::create_dir(&dest).unwrap();
        let compiled = success(compiler.current_dir(&w.0).args([
            "--release",
            "21",
            "--enable-preview",
            "-XDrawDiagnostics",
            "-g:none",
            "-d",
            out,
            "Main.java",
            "Plain.java",
        ]));
        assert_eq!(compiled.stderr,b"- compiler.note.preview.filename: Main.java, DEFAULT\n- compiler.note.preview.recompile\n");
        for (file, minor) in [
            ("Main.class", 65535u16),
            ("Main$Value.class", 65535),
            ("Plain.class", 0),
        ] {
            let bytes = fs::read(dest.join(file)).unwrap();
            assert_eq!(u16::from_be_bytes([bytes[4], bytes[5]]), minor);
            assert_eq!(u16::from_be_bytes([bytes[6], bytes[7]]), 65);
        }
        assert!(
            !jdk("java")
                .current_dir(&dest)
                .args(["-cp", ".", "Main"])
                .output()
                .unwrap()
                .status
                .success()
        );
        if jdk21 {
            assert_eq!(
                success(jdk("java").current_dir(&dest).args([
                    "--enable-preview",
                    "-Xverify:all",
                    "-cp",
                    ".",
                    "Main"
                ]))
                .stdout,
                b"FIRST:42\n"
            );
        }
    }
}

#[test]
fn preview_options_diagnostics_and_classpath_match_javac_21() {
    let w = Workspace::new("preview-diagnostics");
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 21")
    {
        return;
    }
    fs::write(w.0.join("P.java"), "void main() {} int x;").unwrap();
    fs::write(w.0.join("Q.java"), "private void main() {}").unwrap();
    fs::write(w.0.join("Ctor.java"), "void main() {} Ctor() {}").unwrap();
    fs::write(
        w.0.join("Hidden.java"),
        "void main() { System.out.println(Hidden.class); }",
    )
    .unwrap();
    fs::write(w.0.join("Use.java"), "class Use { pkg.Dep value; }").unwrap();
    fs::write(
        w.0.join("Dep.java"),
        "package pkg; public class Dep { void run(){ int _=1; } }",
    )
    .unwrap();
    fs::create_dir(w.0.join("lib")).unwrap();
    success(jdk("javac").current_dir(&w.0).args([
        "--enable-preview",
        "--release",
        "21",
        "-d",
        "lib",
        "Dep.java",
    ]));
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "dep.jar", "-C", "lib", "."]),
    );
    for opts in [
        &["P.java"][..],
        &["--enable-preview", "--release", "21", "Ctor.java"],
        &["--enable-preview", "--release", "21", "Hidden.java"],
        &["--enable-preview", "P.java"],
        &["--enable-preview", "-target", "21", "P.java"],
        &["--enable-preview", "--release", "17", "P.java"],
        &["--enable-preview", "-source", "21", "-Werror", "P.java"],
        &[
            "--enable-preview",
            "-source",
            "21",
            "-Xlint:preview",
            "Q.java",
        ],
        &[
            "--enable-preview",
            "-source",
            "21",
            "-Xlint:preview",
            "-Werror",
            "Q.java",
        ],
        &[
            "--enable-preview",
            "-source",
            "21",
            "-Xlint:preview",
            "-Xmaxwarns",
            "1",
            "P.java",
            "Q.java",
        ],
        &["-cp", "lib", "-sourcepath", "", "Use.java"],
        &["-cp", "dep.jar", "-sourcepath", "", "Use.java"],
        &[
            "--enable-preview",
            "--release",
            "21",
            "-cp",
            "lib",
            "Use.java",
        ],
        &[
            "--enable-preview",
            "--release",
            "21",
            "-Xlint:preview",
            "-Werror",
            "-cp",
            "dep.jar",
            "Use.java",
        ],
    ] {
        let check = |mut compiler: Command| {
            let result = compiler
                .current_dir(&w.0)
                .arg("-XDrawDiagnostics")
                .args(opts)
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        assert_eq!(
            check(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            check(jdk("javac")),
            "{opts:?}"
        );
    }
}

#[test]
fn invalid_invocations_report_each_call_and_publish_no_classes() {
    let workspace = Workspace::new("invalid-invocations");
    let source = workspace.0.join("Calls.java");
    fs::write(
        &source,
        r#"import java.util.function.Supplier;
class Calls {
    Calls(String s) {}
    void accept(Supplier<String> s) {}
    void count(int i) {}
    void count(double d, int j) {}
    int value(String s) { return 1; }
    void test(Calls receiver) {
        count();
        receiver.count(true);
        new Calls(1) {};
        accept((x) -> "");
        accept(this::testVoid);
        value(true ? 1 : 2);
        receiver.missing(2L);
        Hidden<String> h = new Hidden<>("arg");
        java.util.function.Function<String, Hidden<String>> f = Hidden::new;
        testVoid();
    }
    void testVoid() {}
}
class Hidden<T> { private <X> Hidden(X x) {} }"#,
    )
    .unwrap();
    let mut results = Vec::new();
    for (mut compiler, name) in [
        (jdk("javac"), "javac"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        let out = workspace.0.join(name);
        fs::create_dir(&out).unwrap();
        let run = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "-XDrawDiagnostics", "-d"])
            .arg(&out)
            .arg(&source)
            .output()
            .unwrap();
        assert_eq!(run.status.code(), Some(1));
        assert!(fs::read_dir(out).unwrap().next().is_none());
        results.push(String::from_utf8(run.stderr).unwrap());
    }
    assert!(results[0].ends_with("9 errors\n"));
    assert_eq!(results[0], results[1]);
}

#[test]
fn default_output_is_next_to_each_source() {
    let w = Workspace::new("sibling-output");
    for (dir, jobs, count) in [("single", "1", 1), ("stream", "1", 40), ("fork", "3", 40)] {
        let cwd = w.0.join(dir);
        let mut cmd = crate::common::ravac();
        cmd.current_dir(&cwd).env("RAVAC_JOBS", jobs).arg("-g:none");
        for i in 0..count {
            let folder = cwd.join(format!("src{i}"));
            fs::create_dir_all(&folder).unwrap();
            let file = folder.join(format!("C{i}.java"));
            fs::write(&file, format!("package p; class C{i} {{ class Inner {{}} }}")).unwrap();
            cmd.arg(file);
        }
        success(&mut cmd);
        for i in 0..count {
            for suffix in ["", "$Inner"] {
                assert!(cwd.join(format!("src{i}/C{i}{suffix}.class")).is_file());
            }
        }
        assert!(!cwd.join("p").exists());
    }
}

#[test]
fn source_path_batches_member_dependencies_without_loading_shadowed_types() {
    let w = Workspace::new("source-path-chain");
    for i in 0..64 {
        fs::write(w.0.join(format!("F{i}.java")),
            format!("class F{i} {{ private F{} next; }}", i + 1)).unwrap();
    }
    fs::write(w.0.join("F64.java"), "class F64<Other> { Other member; F0 cycle; }").unwrap();
    fs::write(w.0.join("Other.java"), "invalid").unwrap();
    let output = success(crate::common::ravac().current_dir(&w.0)
        .env("RAVAC_JOBS_STATS", "1").env("RAVAC_JOBS", "1")
        .args(["--source-path", ".", "-d", "out", "F0.java"]));
    assert!(w.0.join("out/F64.class").is_file());
    assert!(String::from_utf8_lossy(&output.stderr).matches("ravac-jobs: tokenize").count() < 6);
}

#[test]
fn implicit_none_does_not_load_types_used_only_in_dependency_bodies() {
    let w = Workspace::new("implicit-body");
    fs::create_dir(w.0.join("lib")).unwrap();
    fs::write(w.0.join("Main.java"), r#"
class Main {
    lib.Helper helper;
    Runnable task = new Runnable() { public void run() {} };
}"#).unwrap();
    fs::write(w.0.join("lib/Helper.java"), r#"
package lib;
public class Helper {
    void use() { Hidden h = new Hidden(); }
}"#).unwrap();
    fs::write(w.0.join("lib/Hidden.java"), "package lib; class Hidden extends Missing {}").unwrap();
    for (compiler, dest) in [
        (jdk("javac"), "jdk"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "rust"),
    ] {
        let compile = |mode: &str, source: &str| {
            let mut cmd = Command::new(compiler.get_program());
            cmd.current_dir(&w.0).args(["-d", dest, "-sourcepath", ".", mode, source]);
            cmd
        };
        success(&mut compile("-implicit:none", "Main.java"));
        assert!(w.0.join(dest).join("Main$1.class").exists());
        assert!(!w.0.join(dest).join("lib/Helper.class").exists());
        for (mode, source) in [("-implicit:class", "Main.java"), ("-implicit:none", "lib/Helper.java")] {
            let result = compile(mode, source).output().unwrap();
            assert_eq!(result.status.code(), Some(1));
        }
    }
}

#[test]
fn implicit_field_owners_in_a_call_chain_are_discovered_together() {
    let w = Workspace::new("source-path-call-chain");
    let package = w.0.join("demo");
    fs::create_dir(&package).unwrap();
    let mut chain = String::from("new Main()");
    for i in 0..48 {
        fs::write(
            package.join(format!("F{i}.java")),
            format!("package demo; class F{i} {{ static int VALUE = {i}; }}"),
        ).unwrap();
        chain.push_str(&format!(".add(F{i}.VALUE)"));
    }
    fs::write(package.join("Hidden.java"), "invalid").unwrap();
    fs::write(package.join("Main.java"), format!(r#"package demo;
class Main {{
    int VALUE;
    Main add(int value) {{ VALUE += value; return this; }}
    public static void main(String[] args) {{
        Main Hidden = new Main();
        System.out.println({chain}.add(Hidden.VALUE).VALUE);
    }}
}}"#)).unwrap();
    let output = success(crate::common::ravac().current_dir(&w.0)
        .env("RAVAC_JOBS_STATS", "1").env("RAVAC_JOBS", "1")
        .args(["--source-path", ".", "-d", "out", "demo/Main.java"]));
    assert_eq!(execute(&w.0.join("out")).stdout, b"1128\n");
    assert!(String::from_utf8_lossy(&output.stderr).matches("ravac-jobs: tokenize").count() < 6);
}

/// A processor path without processors must not change anything, though ravac then starts no JVM.
#[test]
fn processor_path_without_processors_compiles_like_javac() {
    let w = Workspace::new("empty-processor-path");
    fs::write(
        w.0.join("Main.java"),
        "import java.util.*; class Main { @Deprecated int f; List<String> m(List raw) { return raw; } }",
    )
    .unwrap();
    fs::create_dir(w.0.join("empty")).unwrap();
    fs::create_dir(w.0.join("generated")).unwrap();
    fs::write(w.0.join("broken.jar"), "not a zip").unwrap();
    for (i, flags) in [
        &["-processorpath", "empty"][..],
        &["-processorpath", "empty:"],
        &["--processor-path=empty", "-proc:full", "-Akey=value"],
        &["-processorpath", "empty", "-s", "generated"],
        &["-processorpath", "empty", "-s", "missing"],
        &["-processorpath", "broken.jar"],
        &["-processorpath", "empty", "-processor", "Missing"],
        &["-processorpath", "empty", "-proc:only"],
    ]
    .iter()
    .enumerate()
    {
        let run = |mut compiler: Command, tool: &str| {
            let dest = w.0.join(format!("{tool}-{i}"));
            fs::create_dir(&dest).unwrap();
            let output = compiler
                .current_dir(&w.0)
                .args(["-Xlint:all", "-d"])
                .arg(&dest)
                .args(*flags)
                .arg("Main.java")
                .output()
                .unwrap();
            (
                output.status.code(),
                String::from_utf8(output.stderr).unwrap(),
                dest.join("Main.class").exists(),
            )
        };
        let ours = run(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac");
        assert_eq!(ours, run(jdk("javac"), "javac"), "{flags:?}");
    }
}
