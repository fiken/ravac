//! Match javac line number tables for `return` in `<clinit>` and constructors without a source
//! body, block lambdas and lambdas generated for method references.
mod common;

use common::compare_class_files;

#[test]
fn implicit_returns_get_the_line_of_the_last_initializer() {
    compare_class_files(
        "line-numbers",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.function.*;

public class Main {
    static int counter;
    int first = 1;

    static {
        counter = 3;
    }

    {
        first += counter;
    }

    static class Fields {
        static final Object LATE = new Object();
        int value =
            4;
    }

    static Runnable block() {
        return () -> {
            counter++;
        };
    }

    static IntFunction<int[]> arrays() {
        return int[]::new;
    }

    static UnaryOperator<int[]> copies() {
        return int[]::clone;
    }

    public static void main(String[] args) {
        block().run();
        int[] copy = copies().apply(arrays().apply(2));
        System.out.println(new Main().first + counter + new Fields().value + copy.length);
    }
}
"#,
        )],
        &["demo.Main", "demo.Main$Fields"],
    );
}

#[test]
fn calls_and_null_checks_mark_the_line_of_their_arguments() {
    compare_class_files(
        "line-numbers-calls",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.function.*;

public class Main {
    static class Box<T> { T[] last; }

    static String join(String a,
                       String b) {
        return a + b;
    }

    public static void main(String[] args) {
        Box<String> box = new Box<>();
        box.last = new String[] {"x"};
        System.out.println(box.last.getClass().getSimpleName());
        String text = join("a",
                           "b")
            .trim()
            .concat(
                "c");
        Supplier<String> s =
            text
                ::trim;
        System.out.println(text + s.get());
    }
}
"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn large_finally_preserves_exits_and_stack_trace_lines() {
    let source = r#"package demo;
public class Main {
    static int calls;
    static int method(int n) {
        try {
            return 12 / n;
        } finally {
            CLEANUP
            if (n < 0) throw new IllegalArgumentException();
        }
    }
    public static void main(String[] args) {
        for (int n : new int[]{2, 0, -1}) {
            try {
                System.out.println(method(n));
            } catch (RuntimeException e) {
                System.out.println(e.getStackTrace()[0]);
            }
        }
        System.out.println(calls);
    }
}"#
    .replace("CLEANUP", &"{ int unused; calls++; }\n".repeat(3450));
    common::compare_program("large-finally-lines", &source);
}

#[test]
fn pruned_statements_leave_no_line_entries() {
    use common::{Workspace, jdk, ravac, success};
    let workspace = Workspace::new("pruned-lines");
    let source = r#"public class Pruned {
    static final boolean DEBUG = false;
    static int then(int n) {
        int y = 0;
        while (y++ < n)
            if (DEBUG)
                System.out.println(y);
        return y;
    }
    static int otherwise(int n) {
        int y = 0;
        while (y++ < n)
            if (!DEBUG)
                ;
            else
                System.out.println(y);
        return y;
    }
    static int block(int n) {
        int y = 0;
        while (n-- > 0) {
            y++;
            if (DEBUG) {
                y--;
            }
        }
        if (n < -1) {
            y++;
            if (DEBUG)
                y--;
        } else {
            y--;
            ;
        }
        for (int i = 0; i < n; i++) {
            y++;
            {
            }
        }
        return y;
    }
    static int jump(int n) {
        int y = 0;
        while (n-- > 0) {
            for (;;) {
                break;
            }
        }
        while (n++ < 0) {
            while (true) {
                break;
            }
        }
        while (n-- > 0) {
            do {
                continue;
            } while (false);
        }
        if (n < -1) {
            done: {
                break done;
            }
        } else {
            y--;
        }
        if (n < -2) {
            {
                do {
                    break;
                } while (true);
            }
        } else {
            y--;
        }
        while (n++ < 0) {
            done: {
                y++;
                break done;
            }
            ;
        }
        while (n-- > 0) {
            do {
                ;
            } while (false);
        }
        while (n++ < 0) {
            y++;
            if (DEBUG) {
                while (y > n) {
                    y--;
                }
            }
        }
        return y;
    }
}"#;
    std::fs::write(workspace.0.join("Pruned.java"), source).unwrap();
    let tables = |mut tool: std::process::Command, out: &str| {
        let args = ["--release", "21", "-d", out, "Pruned.java"];
        success(tool.current_dir(&workspace.0).args(args));
        let output = success(
            jdk("javap")
                .args(["-c", "-l", "-p", "-cp"])
                .arg(workspace.0.join(out))
                .arg("Pruned"),
        );
        let listing = String::from_utf8(output.stdout).unwrap();
        let lines = listing.lines().map(str::trim);
        lines
            .filter(|line| line.starts_with("line ") || line.starts_with("static "))
            .map(String::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(tables(ravac(), "ravac"), tables(jdk("javac"), "javac"));
}

#[test]
fn coverage_records_statement_and_method_ranges() {
    use common::{Workspace, jdk, ravac, success};
    let workspace = Workspace::new("coverage-ranges");
    let source = r#"class Ranges {
    static int sum(int x) {
        /*𐐀*/ int a = x, b = a + 1;
        { b++; }
        return \u0062;
    }
    public static void main(String[] args) { System.out.print(sum(2)); }
}"#
    .replace("        return", "\treturn")
    .replace('\n', "\r\n");
    std::fs::write(workspace.0.join("Ranges.java"), source).unwrap();
    let mut reference = None;
    for (tool, out) in [(jdk("javac"), "javac"), (ravac(), "ravac")] {
        let mut tool = tool;
        success(tool.current_dir(&workspace.0).args([
            "-Xjcov",
            "-g:lines",
            "-d",
            out,
            "Ranges.java",
        ]));
        let classes = workspace.0.join(out);
        let run = success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&classes)
                .arg("Ranges"),
        );
        assert_eq!(run.stdout, b"4");
        let listing = success(jdk("javap").args(["-v", "-cp"]).arg(&classes).arg("Ranges"));
        let listing = String::from_utf8(listing.stdout).unwrap();
        assert!(listing.contains("SourceID") && listing.contains("CompilationID"));
        let rows: Vec<_> = listing
            .lines()
            .filter(|l| {
                l.contains("CharacterRangeTable:")
                    || l.contains("//") && (l.ends_with("statement") || l.ends_with("block"))
            })
            .map(|l| l.trim().to_owned())
            .collect();
        assert!(rows.len() > 8);
        if let Some(expected) = &reference {
            assert_eq!(&rows, expected);
        }
        reference = Some(rows);
    }
}

#[test]
fn coverage_includes_synthetic_class_files() {
    use common::{Workspace, jdk, ravac, success};
    let workspace = Workspace::new("coverage-synthetic");
    let source = r#"enum E { A }
class M {
    int f(E e) { switch(e) { case A: return 1; default: return 0; } }
}
class Old {
    private Old() {}
    static class N { Old o = new Old(); }
}"#;
    std::fs::write(workspace.0.join("M.java"), source).unwrap();
    for (tool, out) in [(jdk("javac"), "javac"), (ravac(), "ravac")] {
        let mut tool = tool;
        success(tool.current_dir(&workspace.0).args([
            "--release",
            "8",
            "-Xjcov",
            "-d",
            out,
            "M.java",
        ]));
        for (class, has_code) in [("M$1", true), ("Old$1", false)] {
            let output = success(
                jdk("javap")
                    .args(["-v", "-p", "-cp"])
                    .arg(workspace.0.join(out))
                    .arg(class),
            );
            let listing = String::from_utf8(output.stdout).unwrap();
            assert!(
                listing.contains("SourceID") && listing.contains("CompilationID"),
                "{out}: {class}"
            );
            assert_eq!(
                listing.contains("CharacterRangeTable:"),
                has_code,
                "{out}: {class}"
            );
        }
    }
}

#[test]
fn resource_closing_uses_the_end_of_the_try_body() {
    use common::{Workspace, javap, jdk, ravac, success};
    let w = Workspace::new("resource-lines");
    std::fs::write(
        w.0.join("Main.java"),
        r#"package demo;
public class Main implements AutoCloseable {
    public void close() {}

    static void empty() {
        try (Main a = new Main()) {
        }
    }

    static int result() {
        try (Main a = new Main()) {
            return 42;
        }
    }

    public static void main(String[] args) {
        try (Main a = new Main();
             Main b = new Main()) {
            System.out.println(result());
        }
    }
}
"#,
    )
    .unwrap();
    let lines = |mut compiler: std::process::Command, dest: &str| {
        success(compiler.current_dir(&w.0).args(["-d", dest, "Main.java"]));
        javap(&w.0.join(dest), "demo.Main")
            .lines()
            .filter(|line| line.starts_with("line "))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let expected = lines(jdk("javac"), "reference");
    assert!(!expected.is_empty());
    assert_eq!(lines(ravac(), "ours"), expected);
}
