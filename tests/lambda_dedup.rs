mod common;

use common::{Workspace, execute, jdk, ravac, success};
use std::{fs, process::Command};

#[test]
fn lambda_implementation_methods_preserve_captures_and_debug_lines() {
    let workspace = Workspace::new("lambda-dedup");
    fs::write(
        workspace.0.join("Main.java"),
        r#"package demo;
import java.io.Serializable;
import java.util.Arrays;
import java.util.function.*;
public class Main {
    static void fail() { throw new IllegalStateException(); }
    static int line(Runnable r) {
        try { r.run(); return 0; }
        catch (IllegalStateException e) { return e.getStackTrace()[1].getLineNumber(); }
    }
    static void test(int a, int b) {
        IntSupplier x = () -> a + 3;
        IntSupplier y = () -> b + (1 + 2);
        IntSupplier z = () -> b * 3;
        Runnable first = () -> fail();
        Runnable second = () -> fail();
        Runnable serialA = (Runnable & Serializable) () -> fail();
        Runnable serialB = (Runnable & Serializable) () -> fail();
        System.out.println(x.getAsInt() + "," + y.getAsInt() + "," + z.getAsInt());
        System.out.println(line(first) + "," + line(second) + "," + line(serialA) + "," + line(serialB));
    }
    public static void main(String[] args) {
        test(7, 11);
        String[] names = new String[Main.class.getDeclaredMethods().length];
        int i = 0;
        for (var m : Main.class.getDeclaredMethods()) names[i++] = m.getName();
        Arrays.sort(names);
        System.out.println(Arrays.toString(names));
    }
}"#,
    )
    .unwrap();
    for flags in [
        &["-g:none"][..],
        &["-g:lines"][..],
        &["-g:none", "-XDdeduplicateLambdas=false"][..],
    ] {
        let compile = |mut compiler: Command, output: &str| {
            let classes = workspace.0.join(output);
            fs::create_dir_all(&classes).unwrap();
            let built = success(
                compiler
                    .current_dir(&workspace.0)
                    .args([
                        "--release",
                        "21",
                        "-XDrawDiagnostics",
                        "-XDdebug.dumpLambdaToMethodDeduplication",
                    ])
                    .args(flags)
                    .arg("-d")
                    .arg(&classes)
                    .arg("Main.java"),
            );
            (built.stderr, execute(&classes).stdout)
        };
        let reference = compile(jdk("javac"), "reference");
        assert_eq!(compile(ravac(), "native"), reference, "{flags:?}");
        assert_eq!(reference.0.is_empty(), flags != ["-g:none"]);
        assert!(reference.1.starts_with(b"10,14,33\n"));
    }
}

#[test]
fn numeric_constant_sums_still_report_deprecated_fields() {
    let diagnostics = common::compare_diagnostics(
        "lambda-sum-deprecation",
        &[
            (
                "p/Dep.java",
                "package p; public class Dep { @Deprecated public static final int OLD = 2; }",
            ),
            (
                "Main.java",
                "class Main { int sum() { return 1 + p.Dep.OLD; } }",
            ),
        ],
        &["-Xlint:deprecation", "-Werror"],
    );
    assert!(diagnostics.contains("compiler.warn.has.been.deprecated"));
    assert!(diagnostics.contains("compiler.err.warnings.and.werror"));
}

#[test]
fn first_lambda_in_source_order_keeps_its_method() {
    let workspace = Workspace::new("lambda-dedup-finally");
    fs::write(
        workspace.0.join("Main.java"),
        r#"package demo;
class Main {
    static void run(Runnable r) { r.run(); }
    static void shared() {
        System.out.println(new Throwable().getStackTrace()[1].getMethodName());
    }
    static void test(int x) {
        try {
            if (x == 1) return;
            run(() -> run(() -> shared()));
            run(() -> System.out.println("body"));
        } finally {
            run(() -> shared());
            run(() -> run(() -> shared()));
            run(() -> System.out.println("finally"));
        }
    }
    public static void main(String[] args) {
        test(0);
        test(1);
        java.util.Arrays.stream(Main.class.getDeclaredMethods()).filter(m -> m.isSynthetic())
            .map(m -> m.getName()).sorted().forEach(System.out::println);
    }
}"#,
    )
    .unwrap();
    let compile = |mut compiler: Command, output: &str| {
        let classes = workspace.0.join(output);
        fs::create_dir(&classes).unwrap();
        success(
            compiler
                .current_dir(&workspace.0)
                .args(["-g:none", "-d", output, "Main.java"]),
        );
        String::from_utf8(execute(&classes).stdout).unwrap()
    };
    assert_eq!(
        compile(ravac(), "native"),
        compile(jdk("javac"), "reference")
    );
}
