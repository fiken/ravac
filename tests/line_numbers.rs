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
fn coverage_ranges_match_the_lowered_tree() {
    use common::{Workspace, jdk, ravac, success};
    let source = r#"import java.util.function.*;
class Main {
    enum E { A, B; int t() { switch (this) { case A: return 1; } return 2; } }
    static final boolean T = true;
    static int started;
    static { started = 1; }
    int field = started + 1, other;
    { other = field; }
    Boolean z;
    Object o;
    Boolean gz() { return z; }
    int conditions(int k, boolean q, Boolean b, Object p, Object[] all) {
        if (k > 1 && q || !(b)) { k++; } else { }
        if ((b)) k++; else if (((Boolean) o)) { k--; }
        while (q) { k++; q = k < 9 ? k > 3 : false; }
        do k++; while (k < 20 && (gz()));
        for (int i = 0, j = 1; i < j; i++, k++) { if (i == 3) continue; }
        for (Object a : all) { if (a instanceof String s && s.length() > 1) s.trim(); }
        if (o instanceof Integer i) { i.intValue(); }
        k += b ? 1 : (k);
        assert (b) : "x";
        assert k > 0;
        return k;
    }
    int constants(int k, boolean q) {
        if (true) { k++; } else { k--; }
        if (!T) { k = 1; } else if (q) { k = 7; } else k = 6;
        if (T && q) k++;
        if (T && k > 2 && k < 9) k++;
        try { k++; } finally { }
        try { k++; if (q) { k--; } } catch (Exception e) { k++; } finally { k--; }
        synchronized (this) { k++; }
        try (java.io.StringReader w = null; java.io.StringReader x = w) { k++; if (q) return 3; }
        while (true)
        {
            if (k > 21) break;
            try
            {
            }
            catch (IllegalStateException e)
            {
                if (k > 64) return 8;
            }
            k++;
        }
        return k;
    }
    int switches(E e, String s, int k) {
        switch (e) { case A: k++; break; case B: k--; }
        switch (e) { case A -> k++; case B -> { } default -> { k = 3; k++; } }
        int z = switch (s) { case "Aa", "BB" -> 1; case "q" -> { k++; yield 2; } default -> 3; };
        switch (s) { case "Aa": k++; case "BB": k--; break; default: }
        switch (s) { case "a" -> s = "2"; default -> { } }
        switch (s) { }
        switch (42) { case 42: k++; }
        if (switch (s) { case "a" -> true; default -> k > 2; }) k++;
        return z + k;
    }
}
class Lambdas {
    int field;
    int m(Object o) { return field; }
    class In { }
    void lambdas(int p, Object x) {
        IntSupplier a = () -> field;
        IntSupplier c = () -> m(null) + p;
        Supplier<In> g = In::new;
        Runnable r = () -> { IntSupplier q = () -> p; };
        IntUnaryOperator o = n -> 2 * n;
        BiFunction<Integer, Integer, Integer> b = (k, l) -> k > l ? k : l;
        Consumer<String> d = t -> t.trim();
        BooleanSupplier e = () -> (x == null);
    }
}"#;
    let workspace = Workspace::new("coverage-lowered");
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let tables = |mut tool: std::process::Command, out: &str, class: &str| {
        success(tool.current_dir(&workspace.0).args(["-Xjcov", "-d", out, "Main.java"]));
        let classes = workspace.0.join(out);
        let listing = success(jdk("javap").args(["-v", "-p", "-cp"]).arg(classes).arg(class));
        let listing = String::from_utf8(listing.stdout).unwrap();
        let mut rows = vec![];
        let mut table = false;
        for line in listing.lines() {
            let line = line.trim();
            table = line == "CharacterRangeTable:"
                || table && line.starts_with(|c: char| c.is_ascii_digit());
            if table || line.contains("descriptor:") {
                rows.push(line.to_owned());
            }
        }
        rows
    };
    for class in ["Main", "Main$E", "Lambdas"] {
        let expected = tables(jdk("javac"), "javac", class);
        assert!(expected.iter().any(|row| row == "CharacterRangeTable:"));
        assert_eq!(tables(ravac(), "ravac", class), expected, "{class}");
    }
}

#[test]
fn coverage_survives_removed_jumps() {
    use common::{Workspace, jdk, ravac, success};
    let workspace = Workspace::new("coverage-removed-jump");
    let source = r#"class Jumps {
    public static void main(String[] args) {
        System.out.print("ok");
        for (final boolean b; true; b = true)
            break;
    }
}"#;
    std::fs::write(workspace.0.join("Jumps.java"), source).unwrap();
    success(ravac().current_dir(&workspace.0).args(["-Xjcov", "-d", "out", "Jumps.java"]));
    let classes = workspace.0.join("out");
    let run = success(jdk("java").args(["-Xverify:all", "-cp"]).arg(&classes).arg("Jumps"));
    assert_eq!(run.stdout, b"ok");
}

#[test]
fn unboxed_generic_reads_start_at_the_cast_or_its_parentheses() {
    compare_lines(
        "line-numbers-generic-reads",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<T> {
        T value;
        T get() { return value; }
    }
    static int field;
    static int local(Map<String, Integer> m) {
        int x = m
            .get("k");
        return x;
    }
    static long widened(Box<Integer> b) {
        long x = b
            .get();
        return x;
    }
    static int grouped(Box<Integer> b) {
        int x = (b
            .get());
        return x;
    }
    static int receiver(Box<Integer> b) {
        int x = (b)
            .get();
        return x + ((b)
            .get());
    }
    static int member(Box<Integer> b) {
        int x = b
            .value;
        return x;
    }
    static void assigned(Box<Integer> b) {
        int x;
        x = b
            .get();
        field = b
            .get();
        field = (b
            .get());
    }
    static int returned(Box<Integer> b) {
        return b
            .get();
    }
    static void stored(int[] a, Box<Integer> b) {
        a[0] = b
            .get();
        a[b
            .get()] = 1;
    }
    static int[] elements(Box<Integer> b) {
        return new int[] {
            1,
            b
                .get() };
    }
    static int[] dimension(Box<Integer> b) {
        return new int[b
            .get()];
    }
    static void loop(Box<Integer> b) {
        for (int i = b
                .get(); i < 1; i++) { }
    }
    static int yielded(int k, Box<Integer> b) {
        return switch (k) {
            case 0 -> b
                .get();
            default -> {
                yield b
                    .get();
            }
        };
    }
    static IntSupplier lambda(Box<Integer> b) {
        return () -> b
            .get();
    }
    static IntSupplier groupedLambda(Box<Integer> b) {
        return () -> (b
            .get());
    }
    static LongSupplier longLambda(Box<Integer> b) {
        return () -> b
            .get();
    }
    static IntSupplier calls(Box<Integer> b) {
        return () -> take(b
            .get());
    }
    static IntSupplier block(Box<Integer> b) {
        return () -> {
            return b
                .get();
        };
    }
    static int take(int i) { return i; }
    static int takeAll(int... i) { return i[0]; }
    static int arguments(Box<Integer> b) {
        return take((b
            .get())) + takeAll(1, b
            .get(), (b
            .get()));
    }
    static int conditions(Box<Boolean> z) {
        if (z
            .get()) return 1;
        while (z
            .get()) { }
        do { field++; } while (z
            .get());
        for (; z
            .get(); ) { }
        if (!z
            .get()) return 2;
        if (!(z
            .get())) return 2;
        if (z
            .get() && (z
            .get()) || z
            .get()) return 3;
        return (z
            .get()) ? 1 : z
            .get() ? 2 : 3;
    }
    static boolean conditional(boolean c, Box<Boolean> z) {
        boolean r = c && (z
            .get());
        return c || z
            .get();
    }
    static int selectors(Box<Integer> b) {
        switch (b
            .get()) {
            case 1: return 1;
        }
        return switch (b
            .get()) {
            case 1 -> 1;
            default -> 2;
        };
    }
    static int arithmetic(boolean c, Box<Integer> b) {
        int x = c ? b
            .get() : (b
            .get());
        x += b
            .get();
        x += (b
            .get());
        x = -b
            .get() + -(b
            .get());
        x = b
            .get() * 2 + (b
            .get()) * 3;
        return (int) b
            .get() + (int) (b
            .get());
    }
    static void run(String name, Runnable r) {
        try {
            r.run();
            System.out.println(name);
        } catch (RuntimeException e) {
            for (StackTraceElement s : e.getStackTrace()) {
                if (!s.getClassName().equals("demo.Main")) continue;
                System.out.println(name + " " + s.getLineNumber());
                break;
            }
        }
    }
    public static void main(String[] args) {
        Box<Integer> b = new Box<>();
        Box<Boolean> z = new Box<>();
        run("local", () -> local(new HashMap<>()));
        run("widened", () -> widened(b));
        run("grouped", () -> grouped(b));
        run("receiver", () -> receiver(b));
        run("member", () -> member(b));
        run("assigned", () -> assigned(b));
        run("returned", () -> returned(b));
        run("stored", () -> stored(new int[1], b));
        run("elements", () -> elements(b));
        run("dimension", () -> dimension(b));
        run("loop", () -> loop(b));
        run("yielded", () -> yielded(0, b));
        run("yielded", () -> yielded(1, b));
        run("lambda", () -> lambda(b).getAsInt());
        run("lambda", () -> groupedLambda(b).getAsInt());
        run("lambda", () -> longLambda(b).getAsLong());
        run("calls", () -> calls(b).getAsInt());
        run("arguments", () -> arguments(b));
        run("conditions", () -> conditions(z));
        run("conditional", () -> conditional(true, z));
        run("selectors", () -> selectors(b));
        run("arithmetic", () -> arithmetic(true, b));
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn unassigned_locals_do_not_keep_the_line_of_a_branch_end() {
    compare_lines(
        "line-numbers-unassigned-locals",
        r#"package demo;
public class Main {
    static int scan(boolean narrow, int[] in, int i, int end) {
        while (true) {
            if (narrow) {
                int b;
                while (i < end) {
                    b = in[i++];
                    if (b == 3)
                        return i;
                }
                if (i == end) {
                    end = in.length;
                    if (end <= 5)
                        return -1;
                    i = 0;
                }
            } else {
                i++;
                narrow = i > 2;
            }
        }
    }
    static String normalize(String s, boolean replace) {
        StringBuilder sb = new StringBuilder();
        if (replace) {
            char ch;
            for (int i = 0; i < s.length(); i++) {
                ch = s.charAt(i);
                if (ch != 'a')
                    sb.append(ch);
                else
                    sb.append('b');
            }
        } else {
            sb.append(s);
        }
        return sb.toString();
    }
    static int joined(int k) {
        while (k < 10) {
            if (k > 2) {
                int x;
                if (k > 5) {
                    x = 1;
                    k += x;
                }
            } else {
                k++;
            }
            k++;
        }
        return k;
    }
    public static void main(String[] args) {
        System.out.println(scan(false, new int[] {1, 2, 4, 5, 6, 3}, 0, 5));
        System.out.println(normalize("abc", true) + joined(0));
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn code_after_an_empty_try_keeps_its_lines() {
    compare_lines(
        "line-numbers-empty-try",
        r#"package demo;
public class Main {
    static int k = 4;
    static int zero;
    static int divided() {
        try {
        } catch (RuntimeException e) {
            return 9;
        } finally {
            k++;
            k = k / zero;
        }
        return k;
    }
    static int dropped(int n) {
        while (n < 3)
            try {
            } catch (RuntimeException e) {
                return 9;
            }
        return n;
    }
    public static void main(String[] args) {
        try {
            divided();
        } catch (ArithmeticException e) {
            System.out.println(e.getStackTrace()[0].getLineNumber());
        }
        System.out.println(dropped(3));
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn blank_locals_get_no_line() {
    compare_lines(
        "line-numbers-blank-local",
        r#"package demo;
public class Main {
    static int k;
    static boolean c() {
        return k++ < 3;
    }
    static void u(int i) {
        System.out.print(i);
    }
    static void last() {
        while (c()) {
            u(1);
            int v1;
        }
        u(2);
    }
    public static void main(String[] args) {
        last();
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn blank_locals_resolve_pending_jumps() {
    compare_lines(
        "line-numbers-blank-jumps",
        r#"package demo;
public class Main {
    static boolean c(int i) {
        return i > 1;
    }
    static void u(int i) {
        System.out.print(i);
    }
    static int nested(boolean c) {
        {
            int v;
            if (c)
                v = 3;
            else {
                int w;
            }
        }
        return 1;
    }
    static void alone(boolean c) {
        if (c)
            u(1);
        else {
            int w;
        }
    }
    static void loop(boolean d, boolean c) {
        do {
            int v;
            if (d)
                v = 2;
            if (c)
                continue;
            int w;
        } while (d);
    }
    static void negated(int a) {
        if (!(switch (a) {
            case 0 -> { u(2); yield c(0); }
            default -> false;
        })) {
            int v;
        }
        u(3);
    }
    static void joined(int a) {
        if (c(1) && switch (a) {
            case 0 -> { yield c(0); }
            default -> false;
        }) {
        }
        int v;
        u(4);
    }
    public static void main(String[] args) {
        u(nested(true) + nested(false));
        alone(true);
        alone(false);
        loop(false, true);
        negated(0);
        joined(0);
    }
}
"#,
        &["demo.Main"],
    );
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

/// Compares output, instructions and line tables of `classes`, without the stack map frames.
fn compare_lines(name: &str, source: &str, classes: &[&str]) {
    compare_lines_at(name, "21", source, classes);
}

fn compare_lines_at(name: &str, release: &str, source: &str, classes: &[&str]) {
    compare_lines_with(name, &["--release", release], source, classes);
}

fn compare_lines_with(name: &str, options: &[&str], source: &str, classes: &[&str]) {
    use common::{Workspace, execute, jdk, ravac, success};
    let workspace = Workspace::new(name);
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let compile = |mut tool: std::process::Command, out: &str| {
        let args = ["-nowarn", "-d", out, "Main.java"];
        success(tool.current_dir(&workspace.0).args(options).args(args));
        let classes = workspace.0.join(out);
        let output = execute(&classes).stdout;
        (classes, output)
    };
    let (ours, output) = compile(ravac(), "ravac");
    let (reference, expected) = compile(jdk("javac"), "javac");
    assert_eq!(output, expected);
    for class in classes {
        let listing = |classes: &std::path::Path| {
            let args = ["-c", "-l", "-p", "-cp"];
            let output = success(jdk("javap").args(args).arg(classes).arg(class));
            let listing = String::from_utf8(output.stdout).unwrap();
            let lines = listing.lines().map(|line| {
                let words = line.split_whitespace().filter(|word| !word.starts_with('#'));
                words.collect::<Vec<_>>().join(" ")
            });
            lines.collect::<Vec<_>>()
        };
        assert_eq!(listing(&ours), listing(&reference), "{class}");
    }
}

#[test]
fn boxing_and_unboxing_get_the_line_of_the_converted_value() {
    compare_lines(
        "line-numbers-boxing",
        r#"package demo;
import java.util.*;
class Main {
  int n; Integer w;
  static void a(Main t) {
    int i = 0;
    do {
      i++;
    } while (t.n < 5);
  }
  static void b(Integer i) {
    System.out.println(
        i + 1);
  }
  static void c(Integer i) {
    List<Object> l = List.of(1,
        i * 2);
  }
  static void d(Main t) {
    Object o = Map.of("a",
        t.w + 1);
  }
  static void e(Main t) {
    if (t.n == 0
        && t.w > 0) { }
  }
  static void f(Main t) {
    foo("x",
        t.w);
  }
  static void foo(String s, int i) {}
  static void g(Main t) {
    Object[] o = {
        "a",
        t.w + 1 };
  }
  static void h(Main t) {
    foo2("x",
        t.n);
  }
  static void foo2(String s, Integer i) {}
  static void t(String n, Runnable r) { try { r.run(); System.out.println(n + " ok"); } catch (Throwable e) { StringBuilder s = new StringBuilder(n); for (var x : e.getStackTrace()) if (x.getClassName().equals("demo.Main") && !x.getMethodName().matches("main|t|lambda.*")) s.append(":").append(x.getLineNumber()); System.out.print(s + " "); } }
  public static void main(String[] v) { t("a", () -> a(null)); t("b", () -> b(null)); t("c", () -> c(null)); t("d", () -> d(new Main())); t("e", () -> e(new Main())); t("f", () -> f(new Main())); t("g", () -> g(new Main())); t("h", () -> h(null)); System.out.println(); }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn operands_and_exits_get_their_own_lines() {
    compare_lines(
        "line-numbers-operands",
        r#"package demo;
import java.util.*;
class Main {
  static int z(int i) { if (i > 0) throw new RuntimeException("x"); return i; }
  static Object n;
  int[] arr = {
    1,
    z(0)
  };
  static int a(int k) {
    int r = k > 0
      ? z(0)
      : z(1);
    return r +
      z(k > 5
        ? 1
        : 0) +
      n.hashCode();
  }
  static String b(String s) {
    try {
      return s
        .trim()
        .concat(
          n.toString()
        );
    } finally {
      s = null;
    }
  }
  static void c(int[] q) {
    q[
      0
    ] =
      q[1] /
      q[0];
    q[0]++; q
      [5] = 1;
  }
  static Object d() {
    synchronized (Main.class) {
      return new ArrayList<Object>(
        List.of(1))
        .get(
          z(1));
    }
  }
  static boolean e(Object o) {
    return o == null
      || o.hashCode() == 0
      && n.hashCode() == 1
      || z(1) > 0;
  }
  static void f(Object o) {
    for (int i = 0;
         i < n.hashCode();
         i++) { }
  }
  static void g(Object o) {
    while (true) {
      switch (o) {
        case String s
          when n.equals(s) -> { }
        default -> n.notify();
      }
    }
  }
  static void h(Object o) {
    Runnable r = () ->
      n.hashCode();
    if (o != null)
      r.run();
    else
      throw
        new IllegalStateException(
          "" + z(1));
  }
  static void t(Runnable r) { try { r.run(); } catch (Throwable e) { StringBuilder s = new StringBuilder(e.getClass().getSimpleName()); for (var x : e.getStackTrace()) if (x.getClassName().startsWith("demo.Main") && !x.getMethodName().equals("main")) s.append(" ").append(x.getMethodName().replaceAll("lambda.*", "l")).append(":").append(x.getLineNumber()); System.out.println(s); } }
  public static void main(String[] v) { t(() -> a(0)); t(() -> a(1)); t(() -> a(9)); t(() -> b("s")); t(() -> b(null)); t(() -> c(new int[]{0, 1})); t(() -> c(new int[]{1, 1})); t(() -> d()); t(() -> e("")); t(() -> e("a")); t(() -> f(null)); t(() -> g("s")); t(() -> h(1)); t(() -> h(null)); }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn pattern_bindings_get_the_line_of_their_test() {
    compare_lines(
        "line-numbers-bindings",
        r#"package demo;
class Main {
  sealed interface S permits A, B {}
  record A(String s) implements S { public String s() { if (s == null) throw new RuntimeException("acc"); return s; } }
  record B(Main o) implements S {}
  Main head; Object pat; int n; int[] arr;
  static boolean a(Main t) {
    boolean r = t != null &&
        t.head.pat instanceof String s &&
        s.length() > 0;
    return r;
  }
  static boolean b(Main t, Main u) {
    if ((t.n == 1 || t.n == 0) &&
        t.pat instanceof String s &&
        u.head.n > 0 &&
        s.isEmpty()) {
      return true;
    }
    return false;
  }
  static void c(Main t) {
    if (t.n == 0 &&
        t.head.pat instanceof String s &&
        s.length() == 1) {
      System.out.println();
    }
  }
  static int d(S x, Main q) {
    return switch (x) {
      case A(String s)
          when s.length() > 5 -> 1;
      case A a -> q.n;
      case B(Main o) -> o
          .head.n;
    };
  }
  static String e(Main t) {
    return "a"
        + t.n
        + t.head
            .n
        + t.head.pat;
  }
  static void f(Main t) {
    t.arr = new int[] {1,
        t.head == null ? 1 : 2,
        t.head.n};
  }
  static void g(Integer i, Main t) {
    throw new IllegalStateException(String.format("a %s %s",
        i + 1, t.n));
  }
  static int h(Object o, Main t) {
    return switch (o) {
      case Integer i -> t.head.n;
      case String s -> s.length() +
          t.head.n;
      default -> 0;
    };
  }
  static void i(Main t) { Object o = t;
    do {
      t = t.head;
    } while (t.n
        < 5);
  }
  static void t(String n, Runnable r) { try { r.run(); System.out.println(n + " ok"); } catch (Throwable e) { StringBuilder s = new StringBuilder(n + e.getClass().getSimpleName()); for (var x : e.getStackTrace()) if (x.getClassName().startsWith("demo.Main") && !x.getMethodName().equals("main")) s.append(" ").append(x.getMethodName().replaceAll("lambda.*", "l")).append(":").append(x.getLineNumber()); System.out.println(s); } }
  public static void main(String[] v) { Main z = new Main(), y = new Main(); y.pat = "s"; Main w = new Main(); w.head = y;
    t("a", () -> a(z)); t("b1", () -> b(null, z)); t("c", () -> c(z)); t("d", () -> d(new A(null), z)); t("e", () -> e(z)); t("f", () -> f(z)); t("g", () -> g(null, z)); t("h", () -> h(1, z)); t("h3", () -> h("s", null)); t("i", () -> i(w)); }
}
"#,
        &["demo.Main", "demo.Main$A"],
    );
}

#[test]
fn merged_record_cases_follow_the_positions_of_trans_patterns() {
    compare_lines(
        "line-numbers-merged-cases",
        r#"package demo;
public class Main {
    sealed interface I permits A, B { String name(); }
    record A(String name) implements I {}
    record B(String name) implements I {}
    record R(I a, I b) {
        public I b() {
            if (b == null) throw new IllegalStateException();
            return b;
        }
    }
    static String merged(R r) {
        return switch (r) {
            case R(A a, A b) -> "aa" + a.name();
            case R(A a, B b) when b.name() != null -> "ab";
            case R(A a, B b) -> "a?";
            case R(B a, A b) -> "ba";
            case R(B a, B b) -> b.name();
        };
    }
    static int statement(Object o) {
        int result = 0;
        switch (o) {
            case R(A(String a), A b):
                result = 1;
                break;
            case R(A(String a), B b):
                result = 2;
                break;
            case Integer i when i > 3:
                result = 3;
            default:
                result += 4;
        }
        return result;
    }
    static void run(Runnable r) {
        try {
            r.run();
        } catch (RuntimeException e) {
            for (var x : e.getStackTrace()) {
                String m = x.getMethodName();
                if (m.equals("merged") || m.equals("statement")) {
                    System.out.println(m + ":" + x.getLineNumber());
                }
            }
        }
    }
    public static void main(String[] args) {
        A a = new A("a");
        B b = new B(null);
        System.out.println(merged(new R(a, a)) + merged(new R(a, b)) + merged(new R(b, a)));
        System.out.println(statement(new R(a, b)) + statement(5) + statement(1));
        run(() -> merged(new R(a, null)));
        run(() -> statement(new R(a, null)));
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn generated_members_have_line_numbers() {
    compare_lines(
        "line-numbers-generated",
        r#"package demo;
import java.util.function.*;

public class Main {
    @Deprecated
    record Point(
        int x, int y) {
        Point {
            assert
                x > 0;
        }
    }

    enum Color {
        RED,
        GREEN
    }

    interface Shape<T> { T area(T t); }

    static class Square
        implements Shape<Integer> {
        private int side;
        public Integer area(Integer n) { return n * side; }
        class Part { int read() { return side++; } }
    }

    static int colors(Color c) {
        int n = 0;
        do {
            switch (c) {
                case RED -> n += 2;
                case GREEN -> n++;
            }
        } while (
            n < 3);
        try {
            n /= n - 3;
        } catch (ArithmeticException e) {
            n = 7;
        } finally {
            n++;
        }
        return n;
    }

    static int policy(java.lang.annotation.RetentionPolicy p) {
        switch (p) {
            case CLASS:
                return 1;
            default:
                return 0;
        }
    }

    static int text(String s) {
        return switch (s) {
            case "a" ->
                1;
            case "b" -> 2;
            default -> 3;
        };
    }

    public static void main(String[] args) {
        System.out.println(new Point(1, 2) + " " + new Point(1, 2).equals(new Point(1, 3)));
        System.out.println(colors(Color.RED) + colors(Color.GREEN) + text("b")
            + policy(java.lang.annotation.RetentionPolicy.CLASS));
        Shape<Integer> shape = new Square();
        System.out.println(shape.area(4) + new Square().new Part().read());
    }
}
"#,
        &[
            "demo.Main",
            "demo.Main$Point",
            "demo.Main$Color",
            "demo.Main$Square",
            "demo.Main$Square$Part",
            "demo.Main$1",
        ],
    );
}

#[test]
fn a_compact_constructor_may_always_throw() {
    common::compare_program(
        "throwing-compact-constructor",
        r#"package demo;
class Main {
    record R(String s, int i) {
        R {
            throw new IllegalStateException();
        }
    }
    public static void main(String[] a) {
        try {
            new R("", 1);
        } catch (IllegalStateException e) {
            System.out.println(e.getStackTrace()[0].getLineNumber());
        }
    }
}"#,
    );
}

#[test]
fn jumps_that_leave_a_resource_or_an_empty_branch_keep_their_lines() {
    compare_lines(
        "line-numbers-dropped-jumps",
        r#"package demo;
public class Main {
    boolean ready;
    int count;
    AutoCloseable open() { return null; }
    boolean test(int i) { return i > 0; }
    void await() throws InterruptedException {}
    void resource() throws Exception {
        while (true) {
            try (AutoCloseable a = open()) {
                if (ready)
                    continue;
                count = 3;
                break;
            }
        }
    }
    void nested() throws Exception {
        while (test(1) && !test(2)) {
            try (AutoCloseable a = open()) {
                if (!ready && test(3)) {
                    await();
                    continue;
                }
            } catch (InterruptedException e) {
                continue;
            }
            count = 3;
        }
    }
    void empty_else(int[] v) {
        for (int i : v) {
            if (test(1)) {
                if (test(2)) {
                    if (test(3)) {
                        test(4);
                    } else {
                    }
                    continue;
                } else {
                    count = 1;
                }
            }
            count = 2;
        }
    }
    void empty_try() {
        if (test(1)) {
            try {
                int unused;
            } catch (RuntimeException e) {
                test(2);
            }
        } else {
            test(3);
        }
    }
    public static void main(String[] args) {
        System.out.println(1);
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn bindings_that_outlive_their_statement_do_not_read_the_position() {
    compare_lines(
        "line-numbers-outliving-bindings",
        r#"package demo;
public class Main {
    Object next(Object o) { return o; }
    boolean open(Object o) { return o == this; }
    Object unwrap(Object o) {
        while (o instanceof Main m) {
            if (m.open(o))
                return m;
            else
                o = m.next(o);
        }
        return o;
    }
    Object early(Object o) {
        if (!(o instanceof Main m)) {
            if (open(o))
                return null;
            throw new IllegalStateException();
        }
        return m;
    }
    public static void main(String[] args) {
        System.out.println(1);
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn a_break_after_an_inner_switch_keeps_its_line() {
    compare_lines(
        "line-numbers-switch-locals",
        r#"package demo;
public class Main {
    int x;
    void p() {}
    int q() { return 1; }
    void a(int k, int j) {
        for (;;) {
            switch (k) {
                case 1:
                    switch (j) {
                        case 1:
                            p();
                            break;
                        default:
                            int z = q();
                            x = z;
                    }
                    break;
                case 2:
                    switch (j) {
                        case 1:
                            p();
                            break;
                        default:
                            int z = q();
                            x = z;
                            break;
                    }
                    break;
                default:
                    p();
            }
        }
    }
    boolean arm(int k, boolean b) {
        return b ?
            switch (k) {
                case 1 -> q() == 3;
                default -> false;
            } :
            k == 9;
    }
    public static void main(String[] args) {
        System.out.println(1);
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn blocks_alone_leave_the_return_at_the_first_line() {
    compare_lines(
        "line-numbers-block-return",
        r#"package demo;
public class Main {
    int n;
    {
        n = 3;
    }
    public static void main(String[] args) {
        System.out.println(1);
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn access_methods_are_called_on_the_line_of_the_field() {
    compare_lines_at(
        "line-numbers-access-methods",
        "8",
        r#"package demo;
public class Main {
    private int a;
    private static int s;
    private Main n;
    private Integer b;
    static int z(int... i) { return 1; }
    class In {
        int f(Main p) {
            z(1,
                a,
                s,
                p
                    .n
                    .a);
            p
                .a
                = 3;
            p
                .a
                += a
                    + 2;
            p
                .a
                ++;
            p
                .b
                += 2;
            return s;
        }
    }
    public static void main(String[] args) {
        System.out.println(1);
    }
}
"#,
        &["demo.Main", "demo.Main$In"],
    );
}

#[test]
fn values_start_where_javac_starts_their_tree() {
    compare_lines(
        "line-numbers-value-starts",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    class In { int v() { return 1; } }
    List<Integer> list = new ArrayList<>();
    Integer[] boxes;
    int[] ints;
    Integer box;
    List<Set<String>> sets;
    Main next;
    Main(Object o) {}
    Main() {}
    Integer get(int i) { return i; }
    Boolean ok() { return true; }
    static void take(Object... o) {}
    int created() {
        return new Main(
            null)
            .get(1);
    }
    Integer inner(Main e) {
        return e
            .new In()
            .v();
    }
    int erased() {
        return list
            .get(1)
            + 1;
    }
    Integer literal() {
        return
            1;
    }
    void grouped() {
        if
            (ok())
            box = 2;
        take(1,
            (box),
            3);
    }
    void updates() {
        ints[1] += boxes[2]
            ++;
        take(1,
            box
                ++,
            --
                next
                    .box);
        next
            .next
            .box
            +=
            3;
        boxes
            [get(1)]
            ++;
    }
    Supplier<Integer> chain() {
        return () -> list
            .stream()
            .map(x -> x)
            .findFirst()
            .get();
    }
    Predicate<String> reference() {
        return sets
            .get(
                1)
            ::contains;
    }
    public static void main(String[] args) {
        System.out.println(1);
    }
}
"#,
        &["demo.Main", "demo.Main$In"],
    );
}

#[test]
fn a_folded_conditional_keeps_the_line_before_it() {
    compare_lines(
        "line-numbers-folded-conditional",
        r#"package demo;
public class Main {
    static final boolean DEBUG = false;
    static int n;
    static boolean c(int i) { return i > 0; }
    static Boolean x(int i) { return i > 0; }
    static void u(Object... o) {}
    static Object nulls() {
        return (true
            ? null
            : null);
    }
    static void conditions(Boolean b) {
        boolean q = ((true
            ? x(22) : b)
            || c(19));
        u((null == null
            ? !(c(30)) : (true ? c(78) : true)) ? 5 : 6);
        if (false
            ? c(1)
            : c(2)) n = 1;
    }
    static void dropped(int i) {
        if (i > 2) {
            n = 3;
            if (DEBUG)
                n = 4;
        } else
            n = 5;
    }
    public static void main(String[] args) {
        System.out.println(1);
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn outer_instance_used_after_the_constructor_moves_its_return() {
    compare_lines(
        "line-numbers-late-outer-instance",
        r#"package demo;
public class Main {
    boolean on = true;
    class Used {
        int n = 1;
        boolean on() { return on; }
    }
    class Unused {
        int n = 1;
    }
    public static void main(String[] args) {
        System.out.println(new Main().new Used().on());
    }
}
"#,
        &["demo.Main$Used", "demo.Main$Unused"],
    );
}

#[test]
fn a_lone_jump_leaves_the_binding_before_it_open() {
    compare_lines(
        "line-numbers-open-binding",
        r#"package demo;
public class Main {
    static int calls;
    static boolean c(int i) { return ++calls % 3 != 0; }
    static int f(int i) { return i; }
    static int inCase(int k, Object o) {
        switch (k) {
        case 0 -> {
            f(1);
            if (o instanceof String p2 && p2.length() > 0)
            {
            }
            else
                break;
        }
        case 1 -> {
            f(2);
        }
        }
        return 1;
    }
    static int inLoop(int k, Object o) {
        while (c(k)) {
            f(1);
            if (o instanceof String p2 && p2.length() > 0)
            {
            }
            else
                break;
        }
        return 1;
    }
    static int plain(int k, Object o) {
        switch (k) {
        case 0 -> {
            f(1);
            if (k > 3)
            {
            }
            else
                break;
        }
        case 1 -> {
            f(2);
        }
        }
        return 1;
    }
    static int e(int k, Object o) {
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2))
                break;
        }
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2))
                break;
            else { }
        }
        return 1;
    }
    static int g(int k, Object o) {
        switch (k) {
        case 0 -> {
            f(1);
            if (!(o instanceof String p2))
                break;
            p2.length();
        }
        case 1 -> {
            f(2);
            if (!(o instanceof String p2))
                break;
        }
        default -> f(3);
        }
        return 1;
    }
    static void a(int k, Object o) {
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2)) {
                f(3);
                break;
            }
        }
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2 && c(3)) || c(2))
                break;
        }
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2) || c(2))
                break;
        }
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2) || c(2))
                continue;
        }
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2) || c(2))
                return;
        }
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2) || c(2)) {
                k = 3;
                return;
            }
        }
    }
    static void b(int k, Object o) {
        while (c(k)) {
            f(1);
            while (!(o instanceof String p2)) {
            }
        }
        while (c(k)) {
            f(1);
            while (!(o instanceof String p2)) {
                f(3);
            }
        }
        while (c(k)) {
            f(1);
            for (; !(o instanceof String p2); k++) {
            }
        }
        while (c(k)) {
            f(1);
            while (!(o instanceof String p2)) {
                continue;
            }
        }
        while (c(k)) {
            f(1);
            while (!(o instanceof String p2)) {
                f(3);
                if (c(5)) continue;
                f(4);
            }
        }
        while (c(k)) {
            f(1);
            do {
                f(3);
            } while (!(o instanceof String p2));
        }
    }
    static void d(int k, Object o) {
        while (c(k)) {
            f(1);
            if (o instanceof String p2) {
                f(3);
            } else {
                break;
            }
        }
        while (c(k)) {
            f(1);
            if (o instanceof String p2) {
                f(3);
            } else {
                f(4);
                break;
            }
        }
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2)) {
                f(3);
                break;
            } else {
                f(4);
            }
        }
        while (c(k)) {
            f(1);
            if (!(o instanceof String p2)) {
                break;
            } else if (c(3)) {
                continue;
            }
        }
        while (c(k)) {
            f(1);
            if (o instanceof String p2) {
                f(3);
            } else if (c(3)) {
                break;
            } else {
                continue;
            }
        }
        while (c(k)) {
            f(1);
            if (o instanceof String p2) {
                continue;
            } else {
                break;
            }
        }
    }
    public static void main(String[] args) {
        System.out.println(inCase(0, "a") + inLoop(0, 1) + g(1, "b"));
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn a_constant_yield_that_reloads_the_stack_leaves_no_jump() {
    compare_lines(
        "line-numbers-constant-yield",
        r#"package demo;
public class Main {
    int f(int i) { return i; }
    static int run(int p) {
        return new Main().f(switch (p) {
            case 0 -> true;
            default -> {
                try {
                    yield false;
                } catch (Throwable ex) {
                    yield true;
                }
            }
        } ? 5 : -1);
    }
    public static void main(String[] args) {
        System.out.println(run(0) + run(1));
    }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn lambda_bodies_start_at_the_first_line_their_value_marks() {
    compare_lines(
        "line-numbers-lambda-starts",
        r#"package demo;
import java.util.function.*;
class Main {
    int fld; static Main nx; static Integer bx = 3; static boolean q;
    static void x() {
        IntUnaryOperator g = i -> (
            i > nx.fld ? 1 : 2);
        IntUnaryOperator h = i ->
            (q ? bx : 2)
            + bx;
        IntSupplier k = () -> (
            q ? bx : 2) + bx;
        IntSupplier k2 = () -> (
            (q ? bx : 2)) * bx;
        IntSupplier k3 = () -> (
            nx.fld + 2);
        IntSupplier k4 = () -> (
            nx.fld + 2) * 3;
        Runnable r = () -> (
            q ? nx : nx).foo();
        IntSupplier k5 = () -> (
            nx).fld;
        IntSupplier k6 = () -> (
            q ? nx : nx).fld;
        IntSupplier k7 = () -> (
            q ? nx.fld > 1 ? 1 : 2 : 2) + 1;
        IntSupplier k8 = () -> -(
            q ? 1 : 2);
        BooleanSupplier k9 = () -> (
            q ? nx.fld > 1 : q);
        BooleanSupplier l1 = () -> (
            q ? nx.fld > 1 : q) && q;
        IntSupplier l2 = () -> (
            switch (nx.fld) { case 1 -> 2; default -> 3; });
        IntSupplier l3 = () -> (
            true ? nx.fld : 2);
        IntSupplier l4 = () -> (
            q) ? 1 : 2;
        IntSupplier l5 = () -> (
            q = true) ? 1 : 2;
    }
    Object foo() {
        Supplier<Object> s = () -> (
            q ? this : nx);
        Supplier<Object> s2 = () -> (
            (q ? this : nx));
        Supplier<Object> s3 = () -> (
            this);
        Supplier<Integer> s4 = () -> (
            q ? 1 : 2);
        Supplier<Integer> s5 = () -> (Integer) (
            q ? 1 : 2);
        return s;
    }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn arms_that_lower_replaces_start_at_what_is_left() {
    compare_lines(
        "line-numbers-replaced-arms",
        r#"package demo;
class Main {
    int fld; static Main nx; static Integer bx = 3; static final boolean T = true;
    static Object a(boolean q) {
        return q ?
            (false ?
                bx :
                nx.fld)
            : bx;
    }
    static Object b(boolean q) {
        return q ? true ?
            nx.fld : bx : bx;
    }
    static Object c(boolean q) {
        return q ? bx :
            (T ?
                nx.fld :
                bx);
    }
    static int d(boolean q) {
        return q ?
            (T ?
                nx.fld :
                2)
            : 4;
    }
    static boolean e(boolean q) {
        return q ?
            (T ?
                nx.fld > 1 :
                q)
            : q;
    }
    static void f(boolean q) {
        if (q ?
            (T ?
                nx.fld > 1 :
                q)
            : q) bx++;
        if (q ?
            q :
            (T ?
                nx.fld > 1 :
                q)
            ) bx++;
    }
    static int g(boolean q) {
        return q ?
            (T ?
              (T ?
                nx.fld :
                2) : 3)
            : 4;
    }
    static int h(boolean q) {
        return q ?
            (T ?
              (q ?
                nx.fld :
                2) : 3)
            : 4;
    }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn coverage_of_long_conditions_is_fast() {
    use common::{Workspace, jdk, ravac, success};
    let operands = |operator: &str| {
        let operand = |i: usize| match i % 3 {
            0 => format!("(c >= {i} && c != {})", 2 * i),
            1 => format!("c == {i}"),
            _ => format!("!(c < {i})"),
        };
        (0..400).map(operand).collect::<Vec<_>>().join(operator)
    };
    let source = format!(
        "class Main {{ boolean a(int c) {{ return {}; }} int b(int c) {{ if ({}) return 1; return 2; }} }}",
        operands(" ||\n "),
        operands(" &&\n "),
    );
    let workspace = Workspace::new("coverage-chain");
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let args = ["-Xjcov", "-d"];
    success(jdk("javac").current_dir(&workspace.0).args(args).args(["javac", "Main.java"]));
    let mut child =
        ravac().current_dir(&workspace.0).args(args).args(["ravac", "Main.java"]).spawn().unwrap();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed().as_secs() > 60 {
            child.kill().unwrap();
            panic!("the conditions take too long");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(status.success());
    let ranges = |out: &str| {
        let classes = workspace.0.join(out);
        let listing = success(jdk("javap").args(["-v", "-p", "-cp"]).arg(classes).arg("Main"));
        let listing = String::from_utf8(listing.stdout).unwrap();
        listing.split_once("Code:").unwrap().1.replace(' ', "")
    };
    let rows = |listing: String| {
        let rows = listing.lines().filter(|row| row.starts_with(|c: char| c.is_ascii_digit()));
        rows.filter(|row| !row.contains('#')).map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(rows(ranges("ravac")), rows(ranges("javac")));
}

#[test]
fn unboxing_starts_at_what_lower_rewrites() {
    compare_lines(
        "line-numbers-rewritten-operands",
        r#"package demo;
class Main {
    public static void main(String[] args) {}
    Integer fld; static Integer bx = 2; Integer[] ar; Main nx; String s; static Integer st() { return 1; }
    static int g(int i) { return i; }
    int a() {
        return (
            nx.fld += 3);
    }
    int b() {
        return (
            nx
            .fld++);
    }
    int c() {
        return (
            ++
            nx
            .fld);
    }
    int d() {
        return (
            ar
            [2] += 3) + (
            this
            .fld++);
    }
    int e() {
        return (
            nx.nx
            .fld -=
            3) * g((
            fld--));
    }
    boolean f() { return (
        bx += 2) > 4; }
    int h() { return g((
        fld)); }
    String i() { return (
        s += "a"); }
    int j() { int k = (
        bx++) + 1; k += (
        bx--); return -(
          --bx); }
    java.util.function.IntSupplier k() { return () -> (
        bx++); }
    java.util.function.IntSupplier k1() { return () -> (
        ++bx); }
    java.util.function.IntSupplier k2() { return () -> (
        bx += 1); }
    java.util.function.Supplier<Integer> k3() { return () -> (
        bx += 1); }
    class In {
        int a() { return (
            fld); }
        int b() { return (
            fld += 1); }
        int c() { return (
            fld) + 1; }
        int d() { return g((
            bx)); }
        int e() { return (
            nx.fld); }
    }
}
class L6c {
    int a() { return (
            Main.bx); }
    int b() { return (
            Main.st()); }
}
"#,
        &["demo.Main", "demo.Main$In", "demo.L6c"],
    );
}

#[test]
fn open_bindings_keep_the_jumps_around_them() {
    compare_lines(
        "line-numbers-open-bindings",
        r#"package demo;
class Main {
    static boolean c(int i) { return i > 40; }
    static void f(int i) { }
    static void a(Object o) {
        while (c(1)) { while (!(o instanceof String w)) if (o instanceof String v) ; }
    }
    static void a2(Object o) {
        while (c(1)) { while (!(o instanceof String w)) if (o instanceof String v) f(1); }
    }
    static void a3(Object o) {
        while (c(1)) { while (!(o instanceof String w)) { f(2); if (o instanceof String v) ; } }
    }
    static void a4(Object o) {
        while (c(1)) { while (!(o instanceof String w)) { if (c(2)) ; } }
    }
    static void a5(Object o) {
        while (c(1)) { while (!(o instanceof String w)) { if (c(2)) f(2); } }
    }
    static void a6(Object o) {
        while (c(1)) { while (!(o instanceof String w)) { if (c(2)) f(2); else f(3); } }
    }
    static void a7(Object o) {
        while (c(1)) { while (!(o instanceof String w)) { while (c(2)) f(2); } }
    }
    static void a8(Object o) {
        while (c(1)) { while (!(o instanceof String w)) { while (!(o instanceof String v)) f(2); } }
    }
    static void b(int k, Object o) {
        switch (k) {
            case 3 -> { while (!(o instanceof String w)) if (!(o instanceof String v) || c(4)) throw new RuntimeException(); else { int l = k; } }
            case 4 -> f(3);
        }
    }
    static void d(Object o) {
        try { f(1); while (!(o instanceof String w)) if (o instanceof String v) ; } finally { f(3); }
    }
    static void e(Object o) {
        while (c(1)) { if (!(o instanceof String w)) { if (o instanceof String v) return; else break; } }
    }
    static void e2(Object o) {
        while (c(1)) { if (!(o instanceof String w)) { if (o instanceof String v) ; break; } }
    }
    static void e3(Object o) {
        while (c(1)) { if (!(o instanceof String w)) { if (c(2)) return; else break; } }
    }
    static void e4(Object o) {
        while (c(1)) { if (!(o instanceof String w)) { if (o instanceof String v) return; return; } }
    }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn dropped_jumps_keep_their_lines() {
    compare_lines(
        "line-numbers-dropped-jump-lines",
        r#"package demo;
class Main {
    static boolean c(int i) { return i > 40; }
    static Integer bx = 2;
    static class Res implements AutoCloseable { public void close() { } }
    static Res op(int i) { return new Res(); }
    static void a(int k, Object o) {
        switch (k) {
            case 3 -> { if (!(o instanceof String v) || c(3)) ; else { }
              break; }
            case 4 -> c(3);
        }
    }
    static int b() {
        return (
            bx += 3);
    }
    static int b1() {
        return (
            ++bx);
    }
    static int b2() {
        return (
            bx++);
    }
    static int b3() {
        return ((
            ++bx));
    }
    static int b4(Integer z) {
        return (
            z += 3);
    }
    static int b5() {
        return (
            bx) + (
            ++bx);
    }
    static int b6() {
        int z = (
            bx = 3);
        z = (
            bx -= 3);
        c((
            bx -= 3));
        return z;
    }
    static void d(int k, Object o) {
        switch (k) {
            case 3 -> {
                try { c(1); }
                catch (RuntimeException x) { try (Res r = op(2)) { break
                  ; } }
            }
            case 4 -> c(3);
        }
    }
    static void d2(int k, Object o) {
        switch (k) {
            case 3 -> {
                try (Res r = op(2)) { break
                  ; }
            }
            case 4 -> c(3);
        }
    }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main", "demo.Main$Res"],
    );
}

#[test]
fn constant_conditionals_leave_nothing() {
    compare_lines(
        "line-numbers-constant-conditionals",
        r#"package demo;
class Main { static final boolean D=true, F=false; static boolean c(int i){return i>40;} static boolean v(int i){return c(i);} public static void main(String[] a) {} static int n; static Runnable r;
 static void a(int k){ if (D ? v(k) : false) { r = () -> n++; } }
 static void a1(int k){ if (F ? v(k) : false) { r = () -> n++; } c(1); }
 static void b(int k){ do { k++; if (k > 9) break; } while (D ? k > 3 : true); }
 static void b1(int k){ do { k++; if (k > 9) break; } while (F ? k > 3 : true); }
 static void b2(int k){ do { k++; if (k > 9) break; } while (F ? k > 3 : false); c(2); }
 static void d(int k, Object o){ while (D ? !(o instanceof String s) : false) { int l = k; c(l); } c(3); }
 static int e(int k){ return (F ? c(1) : true) ? k : 4; }
 static int e1(int k){ for (;F ? c(1) : true;) { k++; if (k > 3) return k; } return 0; }
 static int e2(int k){ for (;(F ? c(1) : false) || k > 3;) { int q = k; k++; if (k > 3) return q; } return 2; }
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn operands_that_lower_replaces_start_at_what_is_left() {
    compare_lines(
        "line-numbers-replaced-operands",
        r#"package demo;
class Main { public static void main(String[] a) {}
} class First { static boolean c(int i){return i>0;} static int f(int i){return i;} static final boolean T=true;
 static boolean a(int k){ return !c(3)
  ? c(14) : (null == null && (true ? f(3)
 > 4 : c(5))); }
 static boolean b(int k){ return !c(3)
  ? c(14) : (true ? f(3)
 > 4 : c(5)); }
 static boolean b2(int k){ return !c(3)
  ? c(14) : (T && f(3)
 > 4); }
 static boolean b3(int k){ return !c(3)
  ? c(14) : (null == null && f(3)
 > 4); }
 static void d(int k){ boolean q = !c(3)
  ? c(14) : (null == null && (true ? f(3)
 > 4 : c(5))); }
 static void e(int k){ boolean q = (!((T
 ? c(31) : !c(3))) ? c(14) : (null == null && (true ? f(3)
 > 4 : c(60)))); }
 static void e2(int k){ boolean q = 
 (T && (true ? f(3)
 > 4 : c(60))); }
}
class Other { static boolean c(int i){return i>0;} static int f(int i){return i;} static final boolean T=true; static boolean fl; static Other nx;
 static boolean a(int k){ return (T &&
  c(1)); }
 static boolean a2(int k){ return (T &&
  fl); }
 static boolean a3(int k){ return (T &&
  nx.fl); }
 static boolean a4(int k){ return (
   !T || (
  nx.fl)); }
 static boolean a5(int k){ return (
   T && 
  k > 3) & fl; }
 static void a6(int k){ boolean b = (
   T && 
  k > 3) ? c(1) :
   c(2); }
 static void a7(int k){ Boolean b = (
   T && 
  k > 3); c(
  3); b = (
   T && 
  k > 3); }
 static void a8(int k){ java.util.function.BooleanSupplier s = () -> (
   T && 
  k > 3); }
 static void a9(int k){ c( (
   T && 
  k > 3) ? 1 : 2); }
 static void b1(int k){ if ((
   T && 
  k > 3) || (T &&
   k > 4) ) c(2); }
}
"#,
        &["demo.Main", "demo.First", "demo.Other"],
    );
}

#[test]
fn conditions_that_lower_replaces_start_at_what_is_left() {
    compare_lines(
        "line-numbers-replaced-conditions",
        r#"package demo;
class Main { static final boolean K=true; static int c; static boolean c(int x){return true;} static boolean B; static void u(int i){} static int f(int i){return i;}
static void m1(int a){ boolean v = (
 (true || c(1))
 ? c(a)
 : new Object() { boolean f() { return c(2); } }.f())
 ? B
 : c(a); }
static void m2(int a){ boolean v = (
 (true || c(1))
 ? c(a)
 : c(4))
 ? B
 : c(a); }
static void m3(int a){ u(
 (false && c(9))
 ? 5
 : 4); 
 u(((false && c(9))
 ?
 B : c(8)) ? 4 : f(5)); }
static void m4(boolean a,int i){ int n=(null!=null?i>1:!K)
 ?(
 ((false&&a)
 ?c(1)
 :!K))
 ?1:c
 :2; }
static void m5(boolean a,int i){ int n=1; n+=((null!=null?i>1:!K)?(((false&&a)?switch(i){ case 1->a; default->{
int k9=i; yield k9>c; } } :!K)):!(a))?1:c; }
static void m6(boolean a,boolean b,int i){ int n=1; n+=(((null==null||b)?(true?true:b):switch(i){ default->{ int k9=i; yield k9>c;
} } )&&!(a))?1:c; }
static void m7(boolean a,boolean b,int i){ int n=1; n+=(((null==null||b)?(true?true:b):c(
1))&&!(a))?1:c; }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

fn compare_coverage(name: &str, source: &str, classes: &[&str]) {
    use common::{Workspace, jdk, ravac, success};
    let workspace = Workspace::new(name);
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let ranges = |mut tool: std::process::Command, out: &str, class: &str| {
        success(tool.current_dir(&workspace.0).args(["-Xjcov", "-d", out, "Main.java"]));
        let classes = workspace.0.join(out);
        let listing = success(jdk("javap").args(["-v", "-p", "-cp"]).arg(classes).arg(class));
        let listing = String::from_utf8(listing.stdout).unwrap();
        let rows = listing.lines().map(str::trim);
        let rows = rows.filter(|row| {
            row.contains("descriptor:")
                || row.split_once(',').is_some_and(|(pc, _)| pc.parse::<u32>().is_ok())
        });
        rows.map(str::to_owned).collect::<Vec<_>>()
    };
    for class in classes {
        let expected = ranges(jdk("javac"), "javac", class);
        assert!(expected.iter().any(|row| row.contains("statement")));
        assert_eq!(ranges(ravac(), "ravac", class), expected, "{class}");
    }
}

#[test]
fn coverage_of_captures_starts_at_the_last_enum_map() {
    compare_coverage(
        "coverage-captures",
        r#"enum E1 { A, B }
enum E2 { A, B }
class Main {
    java.util.function.Supplier<Object> g(int k) {
        return () -> f(k);
    }
    Object f(int k) { return null; }
    int h(E1 e) { switch (e) { case A: return 1; default: return 2; } }
    java.util.function.Supplier<Object> g2(int k) {
        return () -> f(k);
    }
    int h2(E2 e) { switch (e) { case A: return 1; default: return 2; } }
    java.util.function.Supplier<Object> g3(int k) {
        return () -> f(k);
    }
    int h3(E1 e) { switch (e) { case A: return 1; default: return 2; } }
    java.util.function.Supplier<Object> g4(int k) {
        return () -> f(k);
    }
    static class N {
      java.util.function.Supplier<Object> g3(int k) {
        return () -> f2(k);
      }
      Object f2(int k) { return null; }
    }
}
class Late {
    java.util.function.Supplier<Object> g(int k) {
        return () -> f(k);
    }
    Object f(int k) { return null; }
    static class N {
      java.util.function.Supplier<Object> g3(int k) {
        return () -> f2(k);
      }
      Object f2(int k) { return null; }
      int h(E1 e) { return switch (e) { case A -> 1; default -> 2; }; }
      java.util.function.Supplier<Object> g4(int k) {
        return () -> f2(k);
      }
    }
}
class Mixed {
    java.util.function.Supplier<Object> g(int k) {
        return () -> f(k);
    }
    Object f(int k) { return null; }
    int h(E1 e) { switch (e) { case A: return 1; default: return 2; } }
    Mixed(int i) { }
    static class P { private P() { } private int z; }
    void m() { new P().z++; assert f(1) == null; }
    java.util.function.Supplier<Object> g3(int k) {
        return () -> f(k);
    }
}
class Alone {
    java.util.function.Supplier<Object> g(int k) {
        return () -> f(k);
    }
    Object f(int k) { return null; }
}"#,
        &["Main", "Main$N", "Late", "Late$N", "Mixed", "Alone"],
    );
}

#[test]
fn unreached_statements_leave_no_binding_open() {
    compare_lines(
        "line-numbers-unreached-bindings",
        r#"package demo;
class Main { static boolean c(int i){return i>4;} static int n;
 static void a(Object o, boolean a){ do { n++; if (true||a) break; if (c(1) && o instanceof String s) ; } while (c(3)); c(2); }
 static void b(Object o, boolean a){ do { n++; if (true||a) break; while (!(o instanceof String s)) ; } while (c(3)); c(2); }
 static void b1(Object o, boolean a){ do { n++; if (true||a) break; do n++; while (!(o instanceof String s)) ; } while (c(3)); c(2); }
 static void d(Object o, boolean a){ do { n++; if (true||a) break; if (!(o instanceof String s)) return; c(s.length()); } while (c(3)); c(2); }
 static void d1(Object o, boolean a){ while (c(4)) { n++; if (true||a) continue; if (!(o instanceof String s)) return; c(s.length()); } c(2); }
 static void d2(Object o, boolean a){ for (;;) { n++; if (true||a) break; if (!(o instanceof String s)) return; c(s.length()); } c(2); }
 static void e(Object o, boolean a, int k){ switch (k) { case 1 -> { n++; if (true||a) break; if (!(o instanceof String s)) break; } case 2 -> n++; default -> { } } c(2); }
 static void x(Object o, boolean a){ for (;;) { n++; if (true||a) break; if (!(o instanceof String s)) return; } c(2); }
 static void y(Object o, boolean a){ for (;;) { n++; if (true||a) break; int s = 1; } c(2); }
 static void z(Object o, boolean a){ do { n++; if (true||a) break; } while (c(1) && o instanceof String s); c(2); }
 static void z1(Object o, boolean a){ do { n++; if (true||a) break; } while (!(o instanceof String s)); c(2); }
 static void z2(Object o, boolean a){ do { n++; break; } while (c(1) && o instanceof String s); c(2); }
 static void z3(Object o, boolean a){ do { n++; if (true) break; } while (c(1)); c(2); }
 static void z4(Object o, boolean a){ do { n++; if (c(1)) break; } while (o instanceof String s && c(1)); c(2); }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn coverage_of_decided_loop_conditions_keeps_the_jump() {
    compare_coverage(
        "coverage-decided-loops",
        r#"class Main { static final boolean F=false; static boolean c(int i){return i>4;}
 static void b1(int k){ do { k++; if (k > 9) break; } while (F ? k > 3 : true); }
 static void b2(int k){ do { k++; if (k > 9) break; } while (F || !!(F?c(1):true)); }
 static void b3(int k){ do { k++; if (c(k)) return; } while (F ? k > 3 : true); }
 static void b4(int k){ do { k++; } while (F ? k > 3 : true); }
 static void b5(int k){ while (F ? k > 3 : true) { k++; if (k > 9) break; } }
 static void b6(int k){ for (;F ? k > 3 : true;) { k++; if (k > 9) break; } }
}"#,
        &["Main"],
    );
}

#[test]
fn blocks_without_code_leave_bindings_before_them_open() {
    compare_lines(
        "line-numbers-empty-blocks",
        r#"package demo;
class Main { static boolean c(int i){return i>4;} static int n;
 static void a(Object o, boolean q, int k){ switch (k) { case 2: if (!(o instanceof String v) || q) break; { } break; default: break; } c(1); }
 static void a2(Object o, boolean q, int k){ while (c(1)) { if (!(o instanceof String v) || q) break; { } break; } c(1); }
 static void a3(Object o, boolean q, int k){ while (c(1)) { if (!(o instanceof String v) || q) continue; { { } } } c(1); }
 static void a4(Object o, boolean q, int k){ while (c(1)) { if (!(o instanceof String v) || q) continue; { ; } if (q) ; } c(1); }
 static int b(Object o){ c(1); if (o instanceof String v) { L: while (!(o instanceof String w)) break L; } c(3); return 1; }
 static int b1(Object o){ c(1); if (o instanceof String v) { while (!(o instanceof String w)) break; } c(3); return 1; }
 static int b2(Object o){ c(1); if (o instanceof String v) { while (!(o instanceof String w)) { break; } } ; c(3); return 1; }
 static int b3(Object o){ c(1); { do { break; } while (c(1) && (!(o instanceof String v) || c(2))); } c(3); return 1; }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn code_that_is_left_out_keeps_bindings_as_they_are() {
    compare_lines(
        "line-numbers-left-out",
        r#"package demo;
class Main { static final boolean T = true; int fld; boolean bb; Main nx; static boolean c(int i){return i>4;} static int f(int i){return i;}
 static void a(Object o,int k){ while (true) { while (!(o instanceof String w)) { k++; } if (!T) { if (o instanceof String v && v.length()>0) break; else {;} } } }
 static void a1(Object o,int k){ while (true) { while (!(o instanceof String w)) { k++; } if (!T) { if (o instanceof String v) break; } } }
 static void a2(Object o,int k){ while (true) { while (!(o instanceof String w)) { k++; } if (!T) { k++; } } }
 static void a3(Object o,int k){ while (true) { while (!(o instanceof String w)) { k++; } } }
 static void a4(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { k++; } if (!T) { if (o instanceof String v) break; } } }
 static void a5(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { k++; } if (!T) { if (o instanceof String v) k++; else k--; } } }
 static void a6(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { k++; } if (!T) break; } }
 static void a7(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { k++; } if (!T) while (c(3)) k++; } }
 static void a8(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { k++; } if (!T) { while (o instanceof String v) k++; } } }
 static void b(Object o,int k){ switch (k) { case 1 -> { f(1); while (!(o instanceof String w)) { try { } catch (RuntimeException x) { if (o instanceof String v) k++; else { f(2); } } } } default -> f(3); } f(4); }
 static void b1(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { try { } catch (RuntimeException x) { if (o instanceof String v) k++; } } } }
 static void b2(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { try { } catch (RuntimeException x) { f(2); } } } }
 static void b3(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { } } }
 static void b4(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { {} } } }
 void d(Object o,int k){ switch (k) { case 1 -> f(1); case 9 -> { if (o instanceof String v) { if (!(o instanceof String w)) assert k > fld; else throw new RuntimeException(); assert nx.bb; } else for (int i = 0; i < 3 && (o instanceof String x && x.length() > 0); i++, k++) { ; k++; break; } } default -> f(2); } f(3); }
 void d1(Object o,int k){ switch (k) { case 1 -> f(1); case 9 -> { if (o instanceof String v) { f(5); assert nx.bb; } else { f(6); } } default -> f(2); } f(3); }
 void d2(Object o,int k){ switch (k) { case 1 -> f(1); case 9 -> { if (o instanceof String v) { f(5); assert nx.bb; } else for (int i = 0; i < 3; i++) { k++; break; } } default -> f(2); } f(3); }
 void d3(Object o,int k){ switch (k) { case 1 -> f(1); case 9 -> { if (o instanceof String v) { f(5); assert nx.bb; } else while (o instanceof String x) { k++; break; } } default -> f(2); } f(3); }
 void d4(Object o,int k){ switch (k) { case 1 -> f(1); case 9 -> { if (o instanceof String v) { f(5); assert nx.bb; } else while (c(1)) { k++; break; } } default -> f(2); } f(3); }
 static void t0(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { {} } } }
 static void t2(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { try { } catch (RuntimeException x) { f(2); } } } }
 static void t3(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { try { } finally { } } } }
 static void t4(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { if (false) k++; } } }
 static void t5(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { int y; } } }
 static void t6(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { ; } } }
 static void t7(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) ; } }
 static void t8(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { try { } catch (RuntimeException x) { } } } }
 static void t9(Object o,int k){ while (c(1)) { while (!(o instanceof String w)) { try { ; } catch (RuntimeException x) { f(3);} } } }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn bindings_declared_around_a_body_stay_open() {
    compare_lines(
        "line-numbers-around-body",
        r#"package demo;
class Main { static boolean c(int i){return i>4;} static int f(int i){return i;}
 static void a(Object o,int k){ f(1); for (int i = 0; i < 3 && (!(o instanceof String v) || c(1)); i++, k++) if (!(o instanceof String w) || k > 2) continue; throw new RuntimeException(); }
 static void a1(Object o,int k){ for (int i = 0; i < 3; i++, k++) if (!(o instanceof String w) || k > 2) continue; f(1); }
 static void a2(Object o,int k){ for (int i = 0; i < 3; i++, k++) if (k > 2) continue; f(1); }
 static void a3(Object o,int k){ while (c(1)) if (!(o instanceof String w) || k > 2) continue; f(1); }
 static void a4(Object o,int k){ while (c(1)) { if (!(o instanceof String w) || k > 2) continue; } f(1); }
 static void a5(Object o,int k){ for (int i = 0; i < 3; i++, k++) if (o instanceof String w && k > 2) continue; f(1); }
 static void a6(Object o,int k){ for (int i = 0; i < 3 && !(o instanceof String v); i++, k++) if (o instanceof String w && k > 2) continue; f(1); }
 static void a7(Object o,int k){ for (; !(o instanceof String v); ) if (!(o instanceof String w) || k > 2) continue; f(1); }
 static void a8(Object o,int k){ for (; !(o instanceof String v) || c(1); k++) if (!(o instanceof String w) || k > 2) continue; f(1); }
 static void b(Object o,int k){ L: for (int i = 0; i < 3 && (o instanceof String v); i++, k++) { do { if (!(o instanceof String w) || c(4)) { int l = k; break; } else break L; } while (c(7) && (o instanceof String x)); ; } f(1); }
 static void b1(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { do { if (!(o instanceof String w) || c(4)) { int l = k; break; } else break L; } while (c(7)); } f(1); }
 static void b2(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { do { if (c(4)) { int l = k; break; } else break L; } while (c(7) && (o instanceof String x)); } f(1); }
 static void b3(Object o,int k){ L: while (c(1)) { do { if (!(o instanceof String w) || c(4)) { break; } else break L; } while (c(7) && (o instanceof String x)); } f(1); }
 static void b4(Object o,int k){ L: while (c(1)) { while (c(2)) { if (!(o instanceof String w) || c(4)) { int l = k; break; } else break L; } } f(1); }
 static void b5(Object o,int k){ L: while (c(1)) { if (!(o instanceof String w) || c(4)) { int l = k; } else break L; } f(1); }
 static void b6(Object o,int k){ L: while (c(1)) { for (;;) { if (!(o instanceof String w) || c(4)) { int l = k; break; } else break L; } } f(1); }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn a_fixed_position_stays_fixed_over_dead_code() {
    compare_lines(
        "line-numbers-fixed-dead",
        r#"package demo;
class Main { static boolean c(int i){return i>4;} static int f(int i){return i;}
 static void b2(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { do { if (c(4)) { int l = k; break; } else break L; } while (c(7)); } f(1); }
 static void b3(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { do { if (c(4)) { int l = k; break; } else break L; } while (true); } f(1); }
 static void b4(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { for (;;) { if (c(4)) { int l = k; break; } else break L; } } f(1); }
 static void b5(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { for (;c(3);) { if (c(4)) { int l = k; break; } else break L; } } f(1); }
 static void b6(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { do { if (c(4)) { int l = k; break; } else return; } while (c(7)); } f(1); }
 static void b7(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { do { int l = k; break; } while (c(7)); } f(1); }
 static void b8(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { do { { int l = k; break; } } while (c(7)); } f(1); }
 static void b9(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { M: { int l = k; break M; } } f(1); }
 static void a(Object o,int k){ L: for (int i = 0; i < 3; i++, k++) { M: if (c(4)) { int l = k; break M; } else break L; } f(1); }
 static void a1(Object o,int k){ L: while (c(1)) { M: if (c(4)) { int l = k; break M; } else break L; } f(1); }
 static void a2(Object o,int k){ L: while (c(1)) { M: if (c(4)) { int l = k; break M; } else break L; f(6); } f(1); }
 static void a3(Object o,int k){ L: { M: if (c(4)) { int l = k; break M; } else break L; f(6); } f(1); }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn bindings_of_an_if_and_its_loop_keep_their_order() {
    compare_lines(
        "line-numbers-if-loop-order",
        r#"package demo;
class Main { static boolean c(int i){return i>4;} static int f(int i){return i;}
 static int b0(Object o,int k){ if (o instanceof String v) L: while (!(o instanceof String w)) f(1); else throw new RuntimeException(); f(2); return k; }
 static int b1(Object o,int k){ if (o instanceof String v) while (!(o instanceof String w)) f(1); else throw new RuntimeException(); f(2); return k; }
 static int b2(Object o,int k){ if (o instanceof String v) L: while (!(o instanceof String w)) f(1); f(2); return k; }
 static int b3(Object o,int k){ while (o instanceof String v) L: while (!(o instanceof String w)) f(1); f(2); return k; }
 static int b4(Object o,int k){ while (o instanceof String v) while (!(o instanceof String w)) f(1); f(2); return k; }
 static int b5(Object o,int k){ if (o instanceof String v) L: if (!(o instanceof String w)) return 3; f(2); return k; }
 static int b6(Object o,int k){ L: if (o instanceof String v) M: while (!(o instanceof String w)) f(1); f(2); return k; }
 static int b7(Object o,int k){ if (c(1) && o instanceof String v) L: while (!(o instanceof String w)) f(1); else { return 1; } f(2); return k; }
 static int b8(Object o,int k){ if (o instanceof String v) for (;!(o instanceof String w);) f(1); else { return 1; } f(2); return k; }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn constants_under_bindings_convert_at_run_time() {
    compare_lines(
        "line-numbers-let-constant",
        r#"package demo;
class Main { static final boolean T = true, F = false; static int c; static short sh; static boolean z; static Integer I=1; static Long L=1L; static Short Sh=1; static Byte Bt=1; static long lo; static void p(Object o){} static void p(double o){}
 static void a(Object o){ double x=(F ? (o instanceof String t ? (F ? sh : 5L) : (L)) : 1.5f); p(x); }
 static void a1(Object o){ double x=(F ? L : 1.5f); p(x); }
 static void a2(Object o){ double x=F ? 5L : 1.5f; p(x); }
 static void b(Object o){ java.util.function.Supplier<Object> u=()->{ double x=o instanceof String t ? (z ? (z||c<9 ? c : 3) : L) : T ? (F ? (byte)c : 1.5f) : (c>3 ? c : Bt); return x; }; p(u.get()); }
 static void b1(){ double x=T ? (F ? (byte)c : 1.5f) : (c>3 ? c : Bt); p(x); }
 static void b2(){ double x=z ? 3 : T ? (F ? (byte)c : 1.5f) : (c>3 ? c : Bt); p(x); }
 static void d(){ double x; x=T ? L : (F ? 5L : c>3 ? lo : 2.0); p(x); }
 static void e(Object o){ p((z ? o instanceof String t && z ? (I) : o instanceof String t && z ? 2.0 : 2.0 : Sh)); }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn dropped_constant_operands_leave_the_line() {
    compare_lines(
        "line-numbers-dropped-operand",
        r#"package demo;
class Main { static final boolean F=false,T=true,K=true; static Object O; static int c,x; static boolean tick(){return c++>4;} static int W;
 static boolean a(boolean b,int i){ boolean z=((switch(W){
  case 1->F; default->(x=i)>1;
  } )||(true||b)); c++; return z; }
 static boolean a1(boolean b,int i){ boolean z=((tick(
  ) )||(
  true||b)); c++; return z; }
 static boolean a2(boolean b,int i){ boolean z=((switch(W){
  case 1->F; default->(x=i)>1;
  } )||true); c++; return z; }
 static boolean a3(boolean b,int i){ boolean z=(switch(W){
  case 1->F; default->(x=i)>1;
  } )||b; c++; return z; }
 static boolean a4(boolean b,int i){ boolean z=(switch(W){
  case 1->F; default->(x=i)>1;
  } )||(
  true||b); c++; return z; }
 static boolean a5(boolean b,int i){ boolean z=(switch(W){
  case 1->F; default->(x=i)>1;
  } )&&(
  false&&b); c++; return z; }
 static boolean a6(boolean b,int i){ boolean z=(switch(W){
  case 1->F; default->(x=i)>1;
  } )||
  T; c++; return z; }
 static void d(boolean a,boolean b){ do { c++; if ((((false&&a)?c>1:null!=null)||(O instanceof String q&&(true?true:b)))) break; } while(tick()&&!((a?a:!K))); }
 static void d1(boolean a,boolean b){ do { c++; if (((O instanceof String q&&(true?true:b)))) break; } while(tick()); }
 static void d2(boolean a,boolean b){ do { c++; if (((O instanceof String q&&true))) break; } while(tick()); }
 static void d3(boolean a,boolean b){ do { c++; if (O instanceof String q&&(true||b)) break; } while(tick()); }
 static void d4(boolean a,boolean b){ while(tick()) { c++; if (O instanceof String q&&(true?true:b)) break; } }
 static void d5(boolean a,boolean b){ do { c++; if ((false?c>1:null!=null)||(O instanceof String q&&b)) break; } while(tick()); }
 static void d6(boolean a,boolean b){ do { c++; if (O instanceof String q&&b) break; } while(tick()); }
 static void d7(boolean a,boolean b){ do { c++; if (O instanceof String q) break; } while(tick()); }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn dropped_conditions_define_no_bindings() {
    compare_lines(
        "line-numbers-dropped-bindings",
        r#"package demo;
class Main { static final boolean K=true; static Object O; static int c; static boolean tick(){return c++>4;}
 static void a(boolean b){ for (int j=0; j<3&&!(b||null!=null); j++) { if (!((!K?O instanceof String q:!K))) continue; c++; } }
 static void b(boolean b){ while (tick()) { if (!((!K?O instanceof String q:!K))) continue; c++; } }
 static void d(boolean b){ L: { if (!((!K?O instanceof String q:!K))) break L; c++; } c=4; }
 static void e(boolean b){ for (int j=0; j<3; j++) { if (K||O instanceof String q) continue; c++; } }
 static void f(boolean b){ for (int j=0; j<3; j++) { if (K?b:O instanceof String q) continue; c++; } }
 static void g(boolean b){ for (int j=0; j<3; j++) { if (!K&&O instanceof String q) c++; else continue; c++; } }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn kept_arms_need_no_jump_over_the_dropped_one() {
    compare_lines(
        "line-numbers-kept-arm",
        r#"package demo;
class Main { static final boolean K=true; static Object O; static int c;
 static boolean a(boolean b){ boolean z=!(O instanceof String q)?K:(K?b:c>3); return z; }
 static boolean a1(boolean b){ boolean z=!(O instanceof String q)?K:b; return z; }
 static boolean a2(boolean b){ boolean z=!(O instanceof String q)?c>2:b; return z; }
 static boolean a3(boolean b){ boolean z=O instanceof String q?K:b; return z; }
 static boolean a4(boolean b){ return !(O instanceof String q)?K:b; }
 static int a5(int b){ return !(O instanceof String q)?1:b; }
 static int a6(int b){ return !(O instanceof String q)?1:2; }
 static int a7(int b){ int z=c>1||!(O instanceof String q)?1:2; return z; }
 static boolean a8(boolean b){ boolean z=!(O instanceof String q)?K:c>1; return z; }
 static boolean a9(boolean b){ boolean z=!(O instanceof String q)?K:b&&c>1; return z; }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn dead_statements_leave_blank_locals_alone() {
    compare_lines(
        "line-numbers-blank-local",
        r#"package demo;
class Main { static int n; static boolean c(int i){return i>n;} static void u(int i){}
 static void f(int a) { if (c(85)) { int v3; if (null == null && (n > 4 || true)) { } else { u(4); } } else u(a); u(a); }
 static void f1(int a) { if (c(85)) { int v3; if (n > 4 || true) { } else { u(4); } } else u(a); u(a); }
 static void f3(int a) { if (c(85)) { int v3=1; if (null == null && (n > 4 || true)) { } } else u(a); u(a); }
 static void f5(int a, long b) { if (c(85)) { int v3; if (null == null && (n > 4 || true)) { } else { u(4); u((int) b); } } else u(a); u(a); }
 static void f6(int a) { while (c(85)) { int v3, v4; if (n > 4 || true) { } else { a = 4; u(4); } } u(a); }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn arms_that_nothing_follows_need_no_jump() {
    compare_lines(
        "line-numbers-last-arm",
        r#"package demo;
class Main { static final boolean K=true; static Object O; static int c; static boolean s(java.util.function.BooleanSupplier x){return true;}
 static boolean a(boolean b){ boolean z=!(O instanceof String q)?K:(c>1||true?b:c>3); return z; }
 static boolean a1(boolean b){ boolean z=!(O instanceof String q)?K:(K?b:s(()->b)); return z; }
 static boolean a2(boolean b){ boolean z=!(O instanceof String q)?K:((K)?b:new Object(){ boolean g(){ return b; } }.g()); return z; }
 static int a3(int b){ int z=!(O instanceof String q)?2:(c>1||true?b:c); return z; }
 static long a4(int b){ long z=!(O instanceof String q)?2:(c>1||true?b:c); return z; }
 static long a5(int b){ return c>1||true?b:c; }
 static boolean a6(boolean b){ if (!(O instanceof String q)?b:(c>1||true?b:c>3)) c++; return b; }
 static int a7(int b){ return (c>1||true?(c>2||true?b:c):c)+1; }
 static Object a8(Object b){ Object z=!(O instanceof String q)?b:(c>1||true?q:O); return z; }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn bindings_end_where_javac_closes_their_ranges() {
    compare_lines(
        "line-numbers-binding-ranges",
        r#"package demo;
class Main { static int n; static boolean c(int i) { return i > n; } static void f(int i) { }
 static Object next(Object o, int i) { return i < 3 ? o : ""; }
 static void a(Object o) {
  while (c(1)) { for (int q = 0; !(o instanceof String w); q++) ; }
 }
 static void b(Object o) {
  if (c(1)) { for (Object p = o; !(p instanceof String w); p = next(p, 1)) { f(2); } } else f(1);
 }
 static int d(Object o, int k) {
  while (c(1)) {
   if (!(o instanceof String w))
    return k;
  }
  return 1;
 }
 static void e(Object o, int k) {
  switch (k) {
   case 1:
    if (o instanceof String v) { while (k < 10) k++; } else break;
    break;
   case 2:
    f(9);
  }
 }
 static void g(Object o) {
  while (c(1)) { if (true) L: while (c(2) && !(o instanceof String v)) break L; else f(3); }
 }
 static void h(Object o) {
  while (c(1)) { do { if (!(o instanceof String v)) break; } while (!(o instanceof String w) || c(4)); }
 }
 static void i(Object o) {
  while (c(1)) { while (o instanceof String w) { } }
 }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn bindings_outlive_statements_by_javac_liveness() {
    compare_lines(
        "line-numbers-binding-liveness",
        r#"package demo;
class Main { static int n; static boolean c(int i) { return i > n; } static void f(int i) { }
 record R(Object a, int b) { }
 static void a(Object o, int k) {
  while (!(o instanceof String w))
   switch (k) { case 1: if (!(o instanceof String v)) continue; break; default: }
  int z = n;
  f(z);
 }
 static void b(Object o) {
  while (c(1)) {
   L: if (!(o instanceof String w)) { break L; }
   int z = n;
   f(z);
  }
 }
 static void d(Object o) {
  do L: if (!(o instanceof R(var w, int z))) break L; while (c(1));
 }
 static void e(Object o) {
  M: if (true) { L: while (!(o instanceof R(var w, int z))) break L; }
 }
 static void g(Object o) {
  while (c(1)) { if (!(o instanceof String w) || c(4)) f(6); else { int l; } }
 }
 static void h(Object o, int k) {
  if (!(o instanceof String w)) try { throw new RuntimeException(); } finally { while (true) { if (k++ > 3) return; } }
  int z = n;
  f(z);
 }
 static void i(Object o, int k) {
  if (!(o instanceof String w)) switch (k) { case 1: return; default: throw new RuntimeException(); }
  int z = n;
  f(z);
 }
 static void j(Object o, int k) {
  if (!(o instanceof String w)) do { if (k++ > 3) continue; return; } while (true);
  int z = n;
  f(z);
 }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn conversions_start_at_the_let_expression_of_bindings() {
    compare_lines(
        "line-numbers-let-start",
        r#"package demo;
class Main { int n; void p(Object x){} Integer bx; boolean q; Object o;
 Integer a() {
  return (
   o instanceof Integer i
    ? i
    : 2) 
     + bx;
 }
 Integer b() {
  return (
   (
   o instanceof Integer i
    ? i
    : 2)) 
     + bx;
 }
 Integer c() {
  return (
   o instanceof Integer i
    ? i
    : 2);
 }
 Integer d() {
  return (
   o instanceof Integer i
    && i > 2) ? 3
     : 2;
 }
 Object e() {
  return (
   (
   o instanceof Integer i)
    && i > 2);
 }
 Object f() {
  return (
   (
   o instanceof Integer i ? i : 1)
    > 2);
 }
 Object g() {
  return (
   (
   o instanceof String s ? s : "1")
    + "a").length();
 }

 Integer a2() {
  return
   o instanceof Integer i
    ? i
    : 2; 
 }
 Integer b2() {
  return
   o instanceof Integer i
    ? i + bx
    : 2; 
 }
 Object c2() {
  return
   o instanceof Integer i
    && i > 2;
 }
 Object d2() {
  return
   o instanceof Integer i
    && i > 2
     == q;
 }
 void e2() {
  if (
   (o instanceof Integer i
    ? i
    : 2) 
     + bx > 3) n++;
 }
 void f2() {
  p(
   (
   o instanceof Integer i
    ? i
    : 2) 
     + bx);
 }
 void g2() {
  Integer z =
   (
   o instanceof Integer i
    ? i
    : 2) 
     + bx;
  z = n > 1
     ? (
   o instanceof Integer i
    ? i
    : 2) 
     + bx
     : bx;
 }
 void h2() {
  while (q) {
  bx = (
   o instanceof Integer i
    ? i
    : 2) 
     + bx;
  bx += (
   o instanceof Integer i
    ? i
    : 2) 
     + bx;
  }
 }
 Integer j2() {
  if (!(o instanceof String s)) return (
   o instanceof Integer i
    ? i
    : 2) 
     + bx;
  return s
   .length()
    + (
   o instanceof Integer i
    ? i
    : 2);
 }
 java.util.function.Supplier<Integer> k2() {
  return () -> (
   o instanceof Integer i
    ? i
    : 2) 
     + bx;
 }
 Object l2() {
  return
   (o instanceof Integer i && i > 1)
    ==
     (o instanceof String s && s.isEmpty());
 }
 Object m2() {
  return
   ((Object)
     (o instanceof Integer i ? "a" + i : "b"))
      .hashCode();
 }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn labeled_bindings_position_the_match_exception() {
    compare_lines(
        "line-numbers-labeled-pattern",
        r#"package demo;
class Main { record R(Object a, int b) {} static boolean c(int i){return i>3;} static void f(int i){} 
 static void a(int k,Object o){
  while (!(o instanceof String w)) {
   if (!(o instanceof R(var w1, int z1)))
    f(6);
  }
 }
 static void b(int k,Object o){
  L: while (!(o instanceof String w)) {
   if (!(o instanceof R(var w1, int z1)))
    f(6);
  }
 }
 static void d(int k,Object o){
  if (!(o instanceof String w)) {
   if (!(o instanceof R(var w1, int z1)))
    f(6);
   return;
  }
 }
 static void e(int k,Object o){
  if (o instanceof String w) {
   if (!(o instanceof R(var w1, int z1)))
    f(6);
  }
 }
 static void g(int k,Object o){
  if (c(k)) {
   if (!(o instanceof R(var w1, int z1)))
    f(6);
  }
 }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn coverage_of_assertions_follows_what_lower_leaves() {
    compare_coverage(
        "coverage-assertions",
        r#"class Main { static final boolean D=false; static int n; static boolean v(int k){return k>n;}
 static void a(int k) {
  assert D ? v(k) : false; n = 2;
 }
 static void b(int k) {
  assert D ? v(k) : false;
  n = 2;
 }
 static void d(int k) {
  assert false; n = 2;
 }
 static void e(int k) {
  assert !D ? v(k) : false; n = 2;
 }
 static void g(int k) {
  assert D ? v(k) : true; n = 2;
 }
 static void h(int k) {
  assert D && v(k) : "x"; n = 2;
 }
 static void i(int k) {
  assert D : v(k); n = 2;
 }
 static void j(int k) {
  assert (D ? v(k) : false) : "a" + k; n = 2;
 }
 static void l(int k) {
  assert (!D && v(k)) : "a" + k; n = 2;
 }
 static void m(int k) {
  assert D || v(k); n = 2;
 }
 static void o(int k) {
  assert D || v(k) && k > 1; n = 2;
 }
 static void p(int k) {
  assert !(D || v(k)); n = 2;
 }
 static void q(int k) {
  assert !!D; n = 2;
 }
 static void r(int k) {
  assert k > 2 ? v(k) : false : "b"; n = 2;
 }
 static void s(int k) {
  assert (D ? v(k) : (false)); n = 2;
 }
 static void t(int k) {
  assert v(k) && false; n = 2;
 }
}
"#,
        &["Main"],
    );
}

#[test]
fn coverage_of_captures_before_patterns_starts_at_the_statement() {
    compare_coverage(
        "coverage-captures-patterns",
        r#"class Main {
    static boolean c(int i) { return i > 3; }
    static void f(int i) { }
    static void a(int k, Object o) {
        Runnable r = () -> { if (c(k)) f(3); };
        Runnable r2 = () -> f(k);
        int q = 2;
    }
    static void b(int k, Object o) {
        if (o instanceof String w) f(3);
    }
}
"#,
        &["Main"],
    );
}

#[test]
fn bindings_live_until_after_the_jump_over_else() {
    compare_lines_with(
        "line-numbers-binding-locals",
        &["-g", "--release", "21"],
        r#"package demo;
class Main { static boolean c(int i){return i>3;} static void f(int i){} 
 static void a(int k,Object o){
  if (o instanceof Integer u) f(1); else f(9);
 }
 static void b(int k,Object o){
  if (o instanceof Integer u) { f(1); } else f(9);
 }
 static void d(int k,Object o){
  if (o instanceof Integer u) { if (c(k)) f(1); } else f(9);
 }
 static void e(int k,Object o){
  if (o instanceof Integer u) { while (c(3)) f(2); } else f(9);
 }
 static void g(int k,Object o){
  if (o instanceof Integer u) { if (c(k)) f(1); else f(2); } else f(9);
 }
 static void h(int k,Object o){
  while (!(o instanceof Integer u)) if (c(k)) f(1); else f(2);
 }
 static void i(int k,Object o){
  if (o instanceof Integer u) { L: { if (c(k)) break L; f(3); } } else f(9);
 }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn dropped_operands_keep_the_line_of_a_jump_before_them() {
    compare_lines(
        "line-numbers-dropped-operand-class",
        r#"package demo;
class Main { static int c;
 static void a(boolean a){ L: { if (a) break L;
   if (false ? new Object() { boolean g() { return a; } }
     .g() : false && a) c++; }
  c--; }
 static void b(boolean a){ while (a) {
   if (false ? new Object() { boolean g() { return a; } }
     .g() : false && a) c++; }
  c--; }
    public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn declared_bindings_take_the_line_when_a_range_closes() {
    compare_lines(
        "line-numbers-declared-bindings",
        r#"package demo;
class Main { static boolean c(int i){return i>3;} static void f(int i){}
 static void a(int k,Object o){
  while (!(o instanceof Integer u)) {
   if (null != null && o instanceof String w)
    ;
  }
 }
 static void b(int k,Object o){
  if (!(o instanceof String w) || c(4))
   L1: {
    if (null != null && o instanceof String w1) { }
   }
  else
   f(6);
 }
 static void d(int k,Object o){
  while (!(o instanceof Integer u)) {
   if (false && o instanceof String w)
    ;
  }
 }
 static void e(int k,Object o){
  while (!(o instanceof Integer u)) {
   int q;
   if (k > 2) f(1);
  }
 }
 static void b2(int k,Object o){
  if (c(1)) {
   if (!(o instanceof String w))
    { if (null != null && o instanceof String w1) { } }
   else
    f(6);
  }
 }
 static void d2(int k,Object o){
  if (c(1)) {
   if (c(2))
    { if (null != null && o instanceof String w1) { } }
   else
    f(6);
  }
 }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn dropped_loop_conditions_leave_their_line_to_the_next_code() {
    compare_lines(
        "line-numbers-dropped-loop-condition",
        r#"package demo;
class Main { static boolean c(int i){return i>3;} static void f(int i){}
 static void a(int k,Object o){
  if (c(1))
   do
    k++;
   while (false && !(o instanceof String w));
  else
   f(9);
 }
 static void a2(int k,Object o){
  if (c(1))
   do
    k++;
   while (false && c(k));
  else
   f(9);
 }
 static void a3(int k,Object o){
  if (c(1))
   do
    k++;
   while (false);
  else
   f(9);
 }
 static void a4(int k,Object o){
  if (c(1))
   do
    k++;
   while (false && o instanceof String w && w.length() > 1);
  else
   f(9);
 }
 static void a5(int k,Object o){
  if (c(1))
   do
    k++;
   while (null != null && c(1));
  else
   f(9);
 }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn hoisted_bindings_resolve_a_dropped_goto() {
    compare_lines(
        "line-numbers-hoisted-after-goto",
        r#"package demo;
class Main { static boolean c(int i){return i>3;} static void f(int i){}
 static void h(int k,Object o){
  switch (k) { case 1:
   for (; false && !(o instanceof String w2); k++) ;
   if (null != null && o instanceof String w3) f(3);
   break; case 2: f(9); }
 }
 static void h2(int k,Object o){
  switch (k) { case 1:
   for (; false && c(2); k++) ;
   if (null != null && c(3)) f(3);
   break; case 2: f(9); }
 }
 static void h3(int k,Object o){
  switch (k) { case 1:
   while (false && c(2)) ;
   break; case 2: f(9); }
 }
 static void h4(int k,Object o){
  switch (k) { case 1:
   while (false && c(2)) ;
   if (false && c(3)) f(3);
   break; case 2: f(9); }
 }
 static void h5(int k,Object o){
  switch (k) { case 1:
   while (false && c(2)) ;
   if (false && o instanceof String w) f(3);
   break; case 2: f(9); }
 }
 static void h6(int k,Object o){
  switch (k) { case 1:
   while (false && !(o instanceof String w2)) ;
   if (false && c(3)) f(3);
   break; case 2: f(9); }
 }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn coverage_of_false_loop_conditions_keeps_the_jump() {
    compare_coverage(
        "coverage-false-loops",
        r#"class Main { static boolean c(int i){return i>3;} static void f(int i){}
 static void a(Object o){ while (false && c(2)) f(1); f(3); }
 static void b(Object o){ while (false && !(o instanceof String w)) f(1); f(3); }
 static void d(Object o){ while (c(1)) { while (false && c(2)) ; } }
 static void e(Object o){ if (c(1)) while (false && o instanceof String w && c(2)) f(w.length()); else f(3); }
}
"#,
        &["Main"],
    );
}

#[test]
fn bindings_end_at_a_loop_with_an_overridden_break() {
    compare_lines(
        "line-numbers-overridden-break",
        r#"package demo;
class Main { static boolean c(int i){return i>3;} static void f(int i){}
 static void a(Object o){ while (!(o instanceof String w)) { try { break; } finally { throw new RuntimeException(); } } int z = 2; f(z); }
 static void b(Object o){ while (!(o instanceof String w)) { try { if (c(1)) break; } finally { return; } } int z = 2; f(z); }
 static void d(Object o){ L: while (!(o instanceof String w)) { while (c(2)) try { break L; } finally { return; } } int z = 2; f(z); }
 static void e(Object o){ L: if (!(o instanceof String w)) { try { break L; } finally { return; } } int z = 2; f(z); }
 static void h(Object o){ while (!(o instanceof String w)) { try { f(1); } finally { throw new RuntimeException(); } } int z = 2; f(z); }
 static void i(Object o){ while (!(o instanceof String w)) { try { continue; } finally { return; } } int z = 2; f(z); }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn pattern_bindings_after_many_jumps_compile_fast() {
    const N: usize = 700;
    let list = |one: &dyn Fn(usize) -> String| (0..N).map(one).collect::<String>();
    let end = "}".repeat(N);
    let exits = list(&|i| format!("if (!(o instanceof String v{i})) return;\n"));
    let nested = list(&|i| format!("if (o instanceof String v{i}) {{\n"));
    let loops = list(&|i| format!("while (!(o instanceof String v{i})) {{ f({i}); }}\n"));
    let after = list(&|i| format!("if (k > {i}) f({i});\n"));
    let source = format!(
        "class Main {{
            static void f(int i) {{}}
            static void exits(Object o) {{ {exits} }}
            static void nested(Object o) {{ {nested} f(1); {end} }}
            static void loops(Object o) {{ {loops} }}
            static void after(Object o, int k) {{ if (!(o instanceof String s)) {{ f(1); return; }} {after} }}
        }}"
    );
    compile_in_time("line-numbers-many-bindings", &source);
}

fn compile_in_time(name: &str, source: &str) {
    use common::{Workspace, ravac};
    let workspace = Workspace::new(name);
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let mut compiler = ravac()
        .current_dir(&workspace.0)
        .args(["-d", "ours", "Main.java"])
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = compiler.try_wait().unwrap() {
            break status;
        }
        if start.elapsed().as_secs() >= 15 {
            compiler.kill().unwrap();
            compiler.wait().unwrap();
            panic!("{name} takes too long");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(status.success());
}

#[test]
fn nested_selectors_are_typed_once_for_bindings_that_outlive_a_statement() {
    let nested = |depth: usize, open: &str, close: &str| {
        let selector = (0..depth).fold("fh".to_string(), |selector, i| {
            let open = open.replace('#', &i.to_string());
            let binding = format!("if (!(o instanceof String w{i})) {{ switch (");
            let cases = ") { case E.A: return fh; case E.B: return fh; } }";
            let cases = if open.contains("yield") { cases.replace("return", "yield") } else { cases.into() };
            format!("{open} {binding}{selector}{cases} int z{i} = k; {close}")
        });
        format!("return {selector};")
    };
    let lambdas = |depth| nested(depth, "run(() -> {", "return fh; })");
    let source = |lambdas: &str, switches: &str| {
        format!(
            "package demo;
class Main {{
    sealed interface H permits E {{}}
    enum E implements H {{ A, B }}
    static H fh;
    static <T> T run(java.util.function.Supplier<T> s) {{ return s.get(); }}
    static H lambdas(Object o, int k) {{ {lambdas} }}
    static H switches(Object o, int k) {{ {switches} }}
    public static void main(String[] args) {{}}
}}"
        )
    };
    compare_lines("line-numbers-nested-selectors", &source(&lambdas(2), "return fh;"), &["demo.Main"]);
    let switches = nested(18, "switch (k) { case #: yield fh; default:", "yield fh; }");
    compile_in_time("line-numbers-deep-selectors", &source(&lambdas(18), &switches));
}

#[test]
fn bindings_outlive_statements_as_the_flow_analysis_has_it() {
    compare_lines(
        "line-numbers-binding-flow",
        r#"package demo;
class Main {
 static boolean c(int i){return i>0;} static void f(int i){}
 sealed interface I permits E, G {} enum E implements I {A,B} enum G implements I {C}
 static void a(Object o,int k){ while (!(o instanceof String w)) { while (true) { if (c(1)) break; } break; } int z = k; }
 static void b(Object o,int k){ while (!(o instanceof String w)) { while (true) { if (c(1)) break; } break; } int z = k; }
 static void d(Object o,int k){ if (!(o instanceof String w)) { L: do { if (c(1)) continue L; return; } while (c(2)); } int z = k; }
 static void d2(Object o,int k){ if (!(o instanceof String w)) { L: do { if (c(1)) continue L; return; } while (true); } int z = w.length(); }
 static void e(Object o,I i,int k){ if (!(o instanceof String w)) { switch (i) { case E.A: case E.B: case G.C: return; } } int z = w.length(); }
 static void e2(Object o,I i,int k){ if (!(o instanceof String w)) { I j = i; var h = j; switch (h) { case E.A -> { return; } case E.B, G.C -> throw new RuntimeException(); } } int z = w.length(); }
 static void e3(Object o,E i,int k){ if (!(o instanceof String w)) { switch (i) { case E.A: case E.B: return; } } int z = k; }
 static void e4(Object o,E i,int k){ if (!(o instanceof String w)) { switch (i) { case A: case B: return; } } int z = k; }
 static void g(Object o,int k){ L: if (!(o instanceof String w)) { for (;;) { if (c(1)) break; } break L; } int z = k; }
 static void g2(Object o,int k){ L: if (!(o instanceof String w)) { for (;;) { if (c(1)) break L; } } int z = k; }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn gotos_that_only_take_over_jumps_leave_none_before_them() {
    compare_lines(
        "line-numbers-adopting-gotos",
        r#"package demo;
class Main { static boolean c(int i){return i>0;} static void f(int i){}
 static void a(Object o,int k){ switch (o) { case Integer i -> f(2); default -> { if (!(o instanceof String v)) { if (k > 1) f(3); } else break; break; } } }
 static void b(Object o,int k){ switch (o) { case Integer i -> f(2); default -> { if (c(1)) { if (k > 1) f(3); } else break; break; } } }
 static void c(Object o,int k){ switch (o) { case Integer i -> f(2); default -> { if (c(1)) { if (k > 1) f(3); } else break; } } }
 static void d(Object o,int k){ switch (k) { case 1 -> f(2); default -> { if (c(1)) { if (k > 1) f(3); } else break; break; } } f(9); }
 static void e(Object o,int k){ switch (k) { case 1: f(2); default: { if (c(1)) { if (k > 1) f(3); } else break; break; } } f(9); }
 static void g(Object o,int k){ while (c(k)) { if (c(1)) { if (k > 1) f(3); } else break; break; } f(9); }
 static void h(Object o,int k){ L: { if (c(1)) { if (k > 1) f(3); } else break L; break L; } f(9); }
 static void i(Object o,int k){ switch (o) { case Integer i -> f(2); default -> { if (c(1)) { if (k > 1) f(3); } else { if (c(2)) { if (c(4)) f(4); } else break; break;} break; } } }
 static void n(Object o){ switch (o) { case Integer i: f(2); break; case Long l: if (c(1)) { f(8); } else break; default: f(5); } }
 static void n2(Object o){ switch (o) { case Integer i: f(2); break; case Long l: if (c(1)) { f(8); } else break; default: } }
 static void n3(Object o){ switch (o) { case Integer i: f(2); break; case Long l: if (c(1)) { if (c(2)) f(8); } default: } }
 static void n4(Object o){ switch (o) { case Integer i: f(2); break; case Long l: if (c(1)) { if (c(2)) f(8); } else { if (c(3)) f(5); } default: } }
 static void n5(Object o){ switch (o) { case Integer i: f(2); break; case Long l: if (c(1)) { if (c(2)) f(8); else break; } else break; default: } }
 static void n6(Object o){ switch (o) { case Integer i: f(2); break; case Long l: if (c(1)) { if (c(2)) f(8); else break; } else break; default: f(4); } }
 static void n7(Object o,int k){ switch (k) { case 3: f(2); break; case 4: if (c(1)) { if (c(2)) f(8); else break; } else break; default: f(4); } }
 static void p(Object o){ switch (o) { case Integer i: f(2); break; case Long l: if (!(o instanceof Number v)) { try { f(1); } catch (Error x) { } } else break; default: } }
 public static void main(String[] args) {}
}
"#,
        &["demo.Main"],
    );
}

#[test]
fn constant_switches_in_conditions_keep_the_goto_that_javac_keeps() {
    let conditions = [
        "SW { default -> false; } && SW { default -> false; }",
        "SW { default -> false; } && SW { default -> false; } && c()",
        "SW { default -> false; } && !(SW { default -> false; })",
        "SW { default -> true; } || SW { default -> true; }",
        "SW { default -> true; } && F && SW { default -> false; }",
        "c() && SW { default -> false; } && c()",
        "(c() && F) && c() && SW { default -> false; }",
        "(c() && (F && F)) && SW { default -> false; }",
        "SW { default: int v = n; yield false; } && c()",
        "SW { default: int v = n; yield false; }",
        "SW { default: int v; yield false; } && c()",
        "SW { case 1: int w = n; default: yield false; } && c()",
        "SW { default -> o instanceof String s; }",
        "c() || SW { default -> o instanceof String s; }",
    ];
    let loops = [
        "do { } while (C);",
        "do { u(); } while (C);",
        "while (C) ;",
        "for (; C; ) ;",
        "for (; C; n++) { u(); }",
        "boolean r = C;",
    ];
    let next = [
        "",
        "u();",
        "try { u(); } finally { n++; }",
        "try { u(); } catch (Error e) { }",
        "while (c()) u();",
        "do { u(); } while (c());",
        "for (;;) { u(); }",
    ];
    let mut methods = String::new();
    for (i, condition) in conditions.iter().enumerate() {
        let condition = condition.replace("SW", "switch (n)");
        for (j, code) in loops.iter().enumerate() {
            // javac's range for the binding wraps around when code follows the dropped `goto`.
            if condition.contains("instanceof") && code.contains("n++") {
                continue;
            }
            let code = code.replace('C', &condition);
            for (k, next) in next.iter().enumerate() {
                methods.push_str(&format!("static void m{i}_{j}_{k}(Object o) {{ {code} {next} }}\n"));
            }
        }
    }
    let source = format!(
        "package demo; class Main {{ static int n; static final boolean F = false; static boolean c() {{ return n++ > 3; }} static void u() {{ }}
{methods} public static void main(String[] a) {{ }} }}"
    );
    for option in ["-g", "-g:none"] {
        compare_lines_with("constant-switch-goto", &[option], &source, &["demo.Main"]);
    }
}

#[test]
fn a_binding_has_no_range_over_a_goto_that_javac_drops() {
    let source = r#"package demo; class Main { static int n; static boolean c(int i) { return n++ > 3; } static void f(int i) { }
 static void a(Object o) { while (c(1)) { if (c(2)) { if (!(o instanceof String w)) f(6); else if (c(4) && !(o instanceof String w1)) try { } finally { } } } }
 static void b(Object o) { while (c(1)) { if (c(2)) { L: if (c(3) ? !(o instanceof String w) : c(5)) { for (int q = 0; o instanceof String w1; q++) { break; } } } } }
 static void d(Object o) { while (c(1)) { if (c(2)) { for (int q = 0; o instanceof String w && c(4); q++) { L: while (o instanceof String w1) { break; } } } } }
 static void e(Object o) { while (c(1)) { if (!(o instanceof String w)) { if (!(o instanceof String w1)) try { } finally { } if (true) { try { f(1); } finally { n++; } } else f(6); } } }
 public static void main(String[] a) { }
}"#;
    compare_lines_with("dropped-goto-range", &["-g"], source, &["demo.Main"]);
}
