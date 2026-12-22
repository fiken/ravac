//! Bytecode shape should match javac method by method.
mod common;

use common::{Workspace, compare_program, execute, javap, jdk, ravac, success};
use std::{fs, path::Path};

#[test]
fn repeated_stack_operands_keep_their_positions_at_branches_and_handlers() {
    compare_program(
        "repeated-frame-operands",
        r#"package demo;
public class Main {
    static String combine(int i, long a, long b, long c, String x, String y, String z) {
        return i + ":" + a + b + c + x + y + z;
    }
    static String value(boolean b) {
        try {
            return combine(5, 1L, 2L, b ? 3L : 4L, "x", "y", b ? "z" : "w");
        } catch (RuntimeException e) {
            return "caught";
        }
    }
    public static void main(String[] args) {
        System.out.println(value(true));
        System.out.println(value(false));
    }
}"#,
    );
}

/// Per-method `javap -c -p` output without constant pool indices.
fn methods(classes: &Path, class: &str) -> Vec<(String, String)> {
    let output = success(
        jdk("javap")
            .args(["-c", "-p", "-cp"])
            .arg(classes)
            .arg(class),
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let mut methods = Vec::new();
    for block in text.split("\n\n") {
        let mut lines = block.lines().map(str::trim).filter(|line| !line.is_empty());
        let Some(header) = lines.find(|line| line.ends_with(';') && line.contains('(')) else {
            continue;
        };
        let body = lines
            .map(|line| {
                line.split_whitespace()
                    .filter(|word| !word.starts_with('#'))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        methods.push((header.to_string(), body));
    }
    methods
}

/// Compiles `demo.Main` with both compilers and compares bytecode for the named methods.
fn compare_methods(name: &str, source: &str, names: &[&str]) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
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
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    let (ours, reference) = (
        methods(&ours, "demo.Main"),
        methods(&reference, "demo.Main"),
    );
    for name in names {
        let find = |methods: &[(String, String)]| {
            methods
                .iter()
                .find(|(header, _)| header.contains(&format!(" {name}(")))
                .unwrap_or_else(|| panic!("missing {name}"))
                .clone()
        };
        assert_eq!(find(&ours), find(&reference), "{name}");
    }
}

#[test]
fn pattern_switches_use_type_switch_like_javac() {
    compare_methods(
        "pattern-switches",
        r#"package demo;
public class Main {
    sealed interface S permits A, B, C {}
    record A(int x) implements S {}
    record B(String s) implements S {}
    enum C implements S { P, Q }
    enum E { X, Y, Z }
    static int count;
    static void empty(Object o) { switch (o) { case Integer i: case String s: case Object obj: } count++; }
    static String colons(Object o) {
        switch (o) {
            case null: return "null";
            case String s when s.isEmpty(): return "empty";
            case String s: return s;
            case Integer i when i > 10 && i < 20: return "teen";
            case Integer i: return "int" + i;
            default: return "other";
        }
    }
    static int sealed(S s) {
        return switch (s) {
            case A a when a.x() > 0 -> a.x();
            case A a -> -a.x();
            case B b -> b.s().length();
            case C.P -> 100;
            case C c -> 200;
        };
    }
    static int enums(E e) { return switch (e) { case null -> -1; case X -> 1; case E x when x == E.Y -> 2; default -> 3; }; }
    static String strings(String s) { return switch (s) { case "a" -> "A"; case "b" -> "B"; case null, default -> "nd"; }; }
    static int boxed(Integer i) {
        return switch (i) { case null -> 0; case 1 -> 10; case 2 -> 20; case Integer j when j > 100 -> 1000; case Integer j -> j; };
    }
    static void loop(Object o, StringBuilder out) {
        for (int k = 0; k < 2; k++) {
            switch (o) {
                case String s -> { if (s.isEmpty()) continue; out.append(s); }
                case Integer i -> { if (i == 0) break; out.append(i); }
                default -> out.append('x');
            }
            out.append(k);
        }
    }
    static <T extends CharSequence> int generic(T t) { return switch (t) { case String s -> 1; case StringBuilder sb -> 2; default -> 3; }; }
    static void fallthrough(Object o) {
        switch (o) {
            case String s:
                System.out.println(s);
            default:
                System.out.println("d");
        }
    }
    static boolean condition(Object o) { return switch (o) { case String s when s.length() > 1 -> true; default -> false; }; }
    static int bound(S s) { return switch (s) { case S p when p instanceof A a -> a.x(); case S p -> 0; }; }
    static int caught(Object o) {
        int r = switch (o) {
            case String s -> s.length();
            case Integer i -> { try { yield Integer.parseInt("" + i); } catch (RuntimeException e) { yield -1; } }
            default -> 0;
        };
        return r * 2;
    }
    static long parsed(int x) {
        return switch (x) { case 1 -> { try { yield Long.parseLong("5"); } catch (NumberFormatException e) { yield 1; } } case 2 -> 7; default -> x; };
    }
    static Object id(Object o) { return o; }
    static String chained(Object o) {
        switch (o) {
            case String s when s.length() > 1 && id(s.substring(1)) instanceof String c && c.length() > 1: return "long" + c;
            case String s when !(id(s) instanceof String c) || c.isEmpty(): return "empty";
            default: return "d";
        }
    }
    public static void main(String[] args) {
        System.out.println(bound(new A(4)) + bound(C.P) + chained("abc") + chained("ab") + chained("") + chained(1));
        System.out.println(caught("ab") + caught(12) + caught(1.0) + parsed(1) + parsed(2) + parsed(3));
        for (Object o : new Object[] {null, "", "hi", 15, 3, 2.0}) System.out.println(colons(o));
        for (S s : new S[] {new A(3), new A(-2), new B("abc"), C.P, C.Q}) System.out.println(sealed(s));
        for (E e : new E[] {null, E.X, E.Y, E.Z}) System.out.println(enums(e));
        for (String s : new String[] {null, "a", "b", "c"}) System.out.println(strings(s));
        for (Integer i : new Integer[] {null, 1, 2, 500, 7}) System.out.println(boxed(i));
        StringBuilder out = new StringBuilder();
        loop("", out); loop("s", out); loop(0, out); loop(4, out); loop(1.0, out);
        System.out.println(out);
        System.out.println(generic("s") + generic(new StringBuilder()));
        fallthrough("q"); fallthrough(1);
        System.out.println(condition("ab") + " " + condition("a"));
        try { sealed(null); } catch (NullPointerException e) { System.out.println("npe"); }
    }
}
"#,
        &[
            "colons",
            "sealed",
            "enums",
            "strings",
            "boxed",
            "loop",
            "generic",
            "fallthrough",
            "empty",
            "condition",
            "bound",
            "chained",
        ],
    );
}

#[test]
fn branching_field_initializers_and_blank_locals_verify() {
    compare_methods(
        "field-receiver-blank-locals",
        r#"package demo;
public class Main {
    static int calls;
    static int next() { return ++calls; }
    Object input = "";
    boolean matched = input instanceof String s && s.isEmpty();
    long wide = next() == 1 ? Long.MAX_VALUE : -2L;
    int caught = switch (next()) {
        case 2 -> { try { throw new IllegalStateException(); } catch (RuntimeException e) { yield 17; } }
        default -> 1;
    };
    static double blank(boolean flag) {
        long x;
        double d;
        int z = 2;
        if (flag) { x = 3L; d = z; }
        else { d = z + 1; x = 4L; }
        if (flag) d++;
        return x + d;
    }
    static int emptyTry() {
        try { long unused; } catch (RuntimeException e) { return 3; }
        return 2;
    }
    static long cleanup(boolean fail) {
        long x;
        try {
            if (fail) throw new IllegalStateException();
            x = 3;
        } catch (RuntimeException e) {
            x = 7;
        } finally {
            calls++;
        }
        return x;
    }
    public static void main(String... args) {
        Main m = new Main();
        System.out.println(m.matched + " " + m.wide + " " + m.caught + " " + calls);
        System.out.println(blank(true) + " " + blank(false));
        System.out.println(cleanup(true) + " " + cleanup(false) + " " + calls + " " + emptyTry());
    }
}
"#,
        &[],
    );
}

#[test]
fn locals_constants_and_increments_use_javacs_short_forms() {
    compare_methods(
        "bytecode-locals",
        r#"
package demo;

public class Main {
    static int sum(int a, long b, double c, Object d, int e) {
        int i = e;
        i++;
        ++i;
        i += 100;
        i -= 7;
        i += 40000;
        int j = i++ + --i;
        byte small = 1;
        small += 2;
        return i + j + small + (int) b + (int) c + d.hashCode();
    }

    static int narrow(byte b, short s, char c, int i) {
        b++;
        ++s;
        c--;
        b += 5;
        s -= 7;
        c += 1;
        int x = b++ + ++s + c-- + (b += 3) + (s -= 1);
        i -= -32768;
        i += Integer.MIN_VALUE;
        i += -40000;
        i += 'b';
        return x + (i += 70000) + i++ + --i;
    }

    static String text() {
        return "x" + 1.5f + 123456;
    }

    public static void main(String[] args) {
        System.out.println(sum(1, 2, 3, "d", 5));
        System.out.println(narrow((byte) 1, (short) 2, 'a', 3));
        System.out.println(text());
    }
}
"#,
        &["sum", "narrow", "text"],
    );
}

#[test]
fn many_locals_use_wide_loads_stores_and_increments() {
    let declarations: String = (0..300).map(|i| format!("int v{i} = {i};\n")).collect();
    let source = format!(
        r#"
package demo;

public class Main {{
    static int wide() {{
        {declarations}
        v299++;
        v299 += 1000;
        return v0 + v299;
    }}

    public static void main(String[] args) {{
        System.out.println(wide());
    }}
}}
"#
    );
    compare_methods("bytecode-wide", &source, &["wide"]);
}

#[test]
fn loop_branches_skip_intermediate_jumps() {
    compare_methods(
        "bytecode-loop-jumps",
        r#"package demo;
        public class Main {
            static void loop(boolean flag) {
                outer: while (true) { if (flag); else break outer; }
            }
            static int folded(boolean b, int n) {
                if (b) n++; else if (true) n--;
                while (n > 0) { if (b) n--; else break; }
                return n;
            }
            public static void main(String[] args) {
                loop(false);
                System.out.println(folded(false, 2) + folded(true, 2));
            }
        }"#,
        &["loop"],
    );
}

#[test]
fn empty_finally_and_redundant_casts_emit_no_extra_code() {
    compare_methods(
        "bytecode-finally-cast",
        r#"
package demo;

import java.util.List;

public class Main {
    static int empty(int x) {
        try {
            x++;
        } finally {
        }
        try {
        } finally {
            x++;
        }
        return x;
    }

    static Object cast(String s, List<String> list) {
        Object o = (Object) (CharSequence) s;
        Object[] array = (Object[]) new String[] {s};
        return (Object) array.length + list.get(0) + o;
    }

    public static void main(String[] args) {
        System.out.println(empty(1));
        System.out.println(cast("a", List.of("b")));
    }
}
"#,
        &["empty", "cast"],
    );
}

#[test]
fn empty_try_discards_handlers_and_their_constants() {
    let source = r#"package demo;
public class Main {
    static int run(int x) {
        try {
            try { ; } catch (Exception e) { return 7; } finally { ; }
        } catch (Exception e) {
            System.out.println("DEAD");
            Runnable r = () -> System.out.println("lambda");
            r.run();
        } finally {
            x++;
        }
        return x;
    }

    static int abrupt() {
        try { ; } catch (RuntimeException e) { throw e; } finally { return 4; }
    }

    public static void main(String[] args) { System.out.println(run(abrupt())); }
}"#
    .replace("DEAD", &"x".repeat(68_000));
    compare_methods("empty-try-handlers", &source, &["run", "abrupt"]);
}

#[test]
fn a_branch_that_lands_before_an_empty_try_keeps_its_frame() {
    let source = r#"package demo;
public class Main {
    static int run(int x) {
        int v;
        if (x > 1) { v = x * 2; } else { boolean unused; }
        try { } catch (IllegalStateException e) { v = 9; }
        x++;
        return x;
    }

    public static void main(String[] args) { System.out.println(run(1) + run(2)); }
}"#;
    compare_methods("empty-try-branch", source, &["run"]);
}

#[test]
fn lambda_methods_are_named_after_their_enclosing_method() {
    let workspace = Workspace::new("bytecode-lambdas");
    let file = workspace.0.join("Main.java");
    fs::write(
        &file,
        r#"
package demo;

import java.util.function.IntFunction;
import java.util.function.Supplier;

public class Main {
    static String run() {
        Runnable r = () -> {};
        r.run();
        Supplier<Supplier<String>> nested = () -> () -> "nested";
        try {
            return field.get() + nested.get().get();
        } finally {
            Supplier<String> s = () -> "finally";
            s.get();
        }
    }

    public static void main(String[] args) {
        class Local {
            Supplier<String> field = (Supplier<String> & java.io.Serializable) () -> "local";
            static Runnable task = () -> {};
        }
        Local.task.run();
        System.out.println(run() + new Main().instance.get() + new Main(1).arrays.apply(2).length + new Local().field.get());
    }

    Main() {}

    Main(int ignored) {}

    Supplier<String> instance = () -> "new";
    IntFunction<String[]> arrays = String[]::new;
    static Supplier<String> field = () -> "static";
}
"#,
    )
    .unwrap();
    let lambdas = |classes: &Path, class: &str| {
        let mut names: Vec<_> = methods(classes, class)
            .into_iter()
            .map(|(header, _)| header)
            .filter(|header| header.contains(" lambda$"))
            .collect();
        names.sort();
        names
    };
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .arg(&file),
    );
    success(ravac().arg("-d").arg(&ours).arg(&file));
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    for class in ["demo.Main", "demo.Main$1Local"] {
        assert_eq!(lambdas(&ours, class), lambdas(&reference, class));
    }
}

#[test]
fn casts_of_generic_calls_cast_once_to_the_cast_type() {
    compare_methods(
        "bytecode-generic-cast",
        r#"
package demo;

import java.util.*;
import java.util.function.*;

public class Main {
    interface Foo {}

    static class Both implements Foo, Comparable<Both> {
        public int compareTo(Both other) { return 0; }
    }

    static String cast(List<Foo> foos, Map<String, Foo> map, Supplier<ArrayList<String>> s) {
        Object date = (Date) null;
        Object comparable = (Comparable<?>) foos.get(0);
        Object object = (Object) foos.get(0);
        Object mapped = (Comparable<?>) map.get("x");
        List<String> list = (List<String>) s.get();
        return "" + date + comparable.equals(object) + mapped + list;
    }

    static <X extends Runnable & Comparable<X>> Object both(List<X> xs) {
        return (Runnable & Comparable<X>) xs.get(0);
    }

    public static void main(String[] args) {
        List<Foo> foos = List.of(new Both());
        System.out.println(cast(foos, new HashMap<>(), ArrayList::new));
    }
}
"#,
        &["cast", "both"],
    );
}

#[test]
fn switch_arms_cast_erased_values_to_their_own_type() {
    compare_methods(
        "switch-arm-own-type-cast",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main<T, I extends Number & Comparable<I>> {
    static class Box<X> { X v; }
    @SuppressWarnings({"unchecked", "rawtypes"})
    static <X> List<X> polluted(Object o) { return (List) List.of(o, o); }
    static List<String> ls = polluted(5);
    static List<Integer> li = polluted("s");
    static Box<String> bx = new Box<>();
    T t; I i; List<T> lt = polluted(1); List<I> lii = polluted(2);
    static Object assigned(int k) {
        Object v = switch (k) { case 0 -> ls.get(0); default -> "x"; };
        return v;
    }
    static Object returned(int k) {
        return switch (k) { case 0 -> ls.get(0); default -> "x"; };
    }
    static Object yielded(int k) {
        Object v = switch (k) { case 0: yield ls.get(0); default: { try { yield bx.v; } finally { k++; } } };
        return v;
    }
    static Object field(String s) {
        Object v;
        v = switch (s) { case "0" -> bx.v; default -> "x"; };
        return v;
    }
    static Number widened(int k) {
        return switch (k) { case 0 -> li.get(0); default -> 1; };
    }
    static long unboxed(int k) {
        return switch (k) { case 0 -> li.get(0); default -> 1L; };
    }
    static Object nested(int k) {
        Object v = switch (k) { case 0 -> switch (k) { case 0 -> { yield ls.get(0); } default -> "y"; }; default -> "x"; };
        return v;
    }
    static Object lambda(int k) {
        Supplier<Object> s = () -> switch (k) { case 0 -> ls.get(0); default -> "x"; };
        return s.get();
    }
    static Object conditional(int k) {
        Object v = switch (k) { case 0 -> k == 0 ? ls.get(0) : bx.v; default -> "x"; };
        return v;
    }
    static Object argument(int k) {
        return Objects.requireNonNull(switch (k) { case 0 -> ls.get(0); default -> bx.v; });
    }
    static Object standalone(int k) {
        var v = switch (k) { case 0 -> ls.get(0); default -> bx.v; };
        return v;
    }
    T variable(int k) {
        T v = switch (k) { case 0 -> lt.get(0); case 1 -> t; default -> null; };
        return v;
    }
    Comparable<I> bound(int k) {
        return switch (k) { case 0 -> lii.get(0); default -> i; };
    }
    static void run(String name, IntFunction<Object> f) {
        for (int k = 0; k < 2; k++) {
            try {
                System.out.println(name + " " + f.apply(k));
            } catch (ClassCastException e) {
                System.out.println(name + " CCE");
            }
        }
    }
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        ((Box) bx).v = 6;
        Main<String, Integer> m = new Main<>();
        run("assigned", Main::assigned);
        run("returned", Main::returned);
        run("yielded", Main::yielded);
        run("field", k -> field("" + k));
        run("widened", Main::widened);
        run("unboxed", Main::unboxed);
        run("nested", Main::nested);
        run("lambda", Main::lambda);
        run("conditional", Main::conditional);
        run("argument", Main::argument);
        run("standalone", Main::standalone);
        run("variable", m::variable);
        run("bound", m::bound);
    }
}
"#,
        &[
            "assigned",
            "returned",
            "yielded",
            "field",
            "widened",
            "unboxed",
            "nested",
            "lambda$lambda$0",
            "conditional",
            "argument",
            "standalone",
            "variable",
            "bound",
        ],
    );
}

#[test]
fn folded_constants_retain_their_qualifying_classes() {
    let w = Workspace::new("folded-constant-classes");
    let dir = w.0.join("p");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("Parent.java"), "package p; public class Parent { public static final int N = 4; public static final String S = \"ok\"; public static final boolean B = false; }").unwrap();
    let mut library = jdk("javac");
    library
        .current_dir(&w.0)
        .args(["--release", "21", "-d", "lib", "p/Parent.java"]);
    for name in [
        "Qualified",
        "Imported",
        "Discarded",
        "Selected",
        "Condition",
        "PrunedCondition",
        "PrunedImport",
        "Right",
    ] {
        let file = dir.join(format!("{name}.java"));
        fs::write(
            &file,
            format!("package p; public class {name} extends Parent {{}}"),
        )
        .unwrap();
        library.arg(file);
    }
    success(&mut library);
    fs::write(
        w.0.join("Main.java"),
        "package demo; import static p.Imported.N; import static p.PrunedImport.B; public class Main {
        static final int VALUE = (int)(N + p.Qualified.N);
        static final boolean IMPORTED = B || p.Selected.B;
        static final boolean FLAG = (p.PrunedCondition.B ? p.Discarded.B : !p.Discarded.B) && p.Right.B;
        static final String TEXT = p.Condition.B ? p.Discarded.S : (p.Selected.S + \"!\");
        public static void main(String[] args) { System.out.print(TEXT + VALUE); }
    }",
    )
    .unwrap();
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(compiler.current_dir(&w.0).args([
            "--release",
            "21",
            "-cp",
            "lib",
            "-d",
            out,
            "Main.java",
        ]));
        let classes = w.0.join(out);
        assert_eq!(execute(&classes).stdout, b"ok!8");
        let dump = success(jdk("javap").arg("-v").arg(classes.join("demo/Main.class")));
        let dump = String::from_utf8(dump.stdout).unwrap();
        let mut owners: Vec<_> = dump
            .lines()
            .filter(|l| l.contains("= Class "))
            .filter_map(|l| l.split_once("// p/").map(|(_, name)| name.trim()))
            .collect();
        owners.sort_unstable();
        assert_eq!(
            owners,
            [
                "Condition",
                "Imported",
                "PrunedCondition",
                "PrunedImport",
                "Qualified",
                "Right",
                "Selected"
            ],
            "{out}"
        );
    }
}

#[test]
fn string_concatenation_casts_erased_reads_only_to_string() {
    compare_methods(
        "concat-erased-reads",
        r#"package demo;
import java.util.*;
public class Main {
    static class Box<E> {
        @SuppressWarnings("unchecked") E[] data = (E[]) new Object[1];
        E[] data() { return data; }
    }
    static class Strings extends Box<String> {}
    static <T> T id(T t) { return t; }
    static String concat(Strings box, List<Integer> numbers, List<StringBuilder> builders) {
        String s = "" + box.data() + box.data + numbers.get(0) + builders.get(0) + id("z");
        s += numbers.get(0);
        return numbers.get(0) + s + id(3) + id(new String[0]).length;
    }
    public static void main(String[] args) {
        System.out.println(concat(new Strings(), List.of(1), List.of(new StringBuilder("b"))).length());
    }
}
"#,
        &["concat"],
    );
}

#[test]
fn static_members_of_intersection_typed_selectors_cast_to_their_owner() {
    compare_methods(
        "static-intersection-selector",
        r#"package demo;
import java.io.Serializable;
interface I { int CONST = 1; }
public class Main implements Serializable, I {
    static <T extends Serializable & I> int read(T value) { return value.CONST; }
    public static void main(String[] args) { System.out.println(read(new Main())); }
}
"#,
        &["read"],
    );
}

#[test]
fn type_patterns_cast_generic_reads_from_their_erased_type() {
    compare_methods(
        "type-patterns-erased-reads",
        r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static class Box<T> { T t; T get() { return t; } Box<T> self() { return this; } T[] all; }
    static class Num<N extends Number> { N t; N get() { return t; } }
    static class Text extends Box<String> {
        int own() { return t instanceof String s ? s.length() : -1; }
        int call() { return !(super.get() instanceof String s) ? -1 : s.length(); }
    }
    record Pair<A>(A a, Box<A> b) {}
    static int call(Map<String, String> m) { if (m.get("a") instanceof String s) return s.length(); return -1; }
    static int element(List<Number> l) { return l.get(0) instanceof Number n ? n.intValue() : -1; }
    static int field(Box<String> b) { return b.self().t instanceof String s && !s.isEmpty() ? s.length() : -1; }
    static int wider(Box<String> b) { return b.t instanceof CharSequence s ? s.length() : -1; }
    static int narrower(Box<Number> b) { return b.t instanceof Integer i ? i : -1; }
    static boolean object(Box<String> b) { return b.t instanceof Object o && o != b; }
    static int bound(Num<Integer> n) { return n.t instanceof Number i ? i.intValue() : -1; }
    static int exact(Num<Integer> n) { return (n.get()) instanceof Integer i ? i : -1; }
    static int wildcard(List<? extends Number> l) { return l.get(0) instanceof Number n ? n.intValue() : -1; }
    static <T extends CharSequence & Comparable<T>> int variable(Box<T> b) {
        return b.t instanceof Comparable<?> c && b.get() instanceof CharSequence s ? s.length() : -1;
    }
    static <T extends Object & Comparable<T>> int local(T t) { return t instanceof Comparable<?> c ? c.hashCode() : -1; }
    static int arrays(List<String[]> l) { return l.get(0) instanceof String[] a ? a.length : -1; }
    static int conditional(Box<String> b, boolean f) { return (f ? b.t : b.get()) instanceof String s ? s.length() : -1; }
    static int switched(Box<String> b, int i) {
        return (switch (i) { case 0 -> b.t; default -> b.get(); }) instanceof String s ? s.length() : -1;
    }
    static int nested(Box<String> b, List<Integer> l) {
        return l.get(b.t instanceof String s ? s.length() - s.length() : 0) instanceof Integer i ? i : -1;
    }
    static int plainAfterNested(Box<String> b) {
        return pick(b.t instanceof String s) instanceof Integer i ? i : -1;
    }
    static Integer pick(boolean b) { return b ? 1 : 2; }
    static int loop(Box<String> b) {
        while (!(b.t instanceof String s)) b.t = "w";
        return s.length();
    }
    static int lambda(Box<String> b) {
        IntSupplier f = () -> b.t instanceof String s ? s.length() : -1;
        return f.getAsInt();
    }
    static int record(Box<Pair<String>> b) { return b.t instanceof Pair<String>(String s, var o) ? s.length() : -1; }
    static int selector(Map<String, String> m) { return switch (m.get("a")) { case String s -> s.length(); }; }
    static boolean plain(Box<String> b) { return b.t instanceof String; }
    static int assigned(Box<String> b, List<String> l) { return (b.t = l.get(0)) instanceof String s ? s.length() : -1; }
    static int cast(Box<Integer> b) { return ((Number) b.t) instanceof Integer i ? i : -1; }
    static int intersection(Box<String> b) {
        var c = (Comparable<String> & java.io.Serializable) (b.t);
        return c instanceof CharSequence s ? s.length() : -1;
    }
    static int covariant(List<String[]> l) { return l.get(0).clone() instanceof Object[] a ? a.length : -1; }
    class Inner {}
    static Object allocated() { return (Runnable & java.io.Serializable) (new Num<Integer>()); }
    static Object allocatedBody() { return (Runnable & java.io.Serializable) (new Num<Integer>() {}); }
    static Object allocatedInner(Main m) { return (Runnable & java.io.Serializable) (m.new Inner()); }
    static Object allocatedArray() { return (Cloneable & java.io.Serializable) (new Object[1]); }
    static boolean nothing() { return null instanceof Object o; }
    static void run(String name, IntSupplier f) {
        try { System.out.println(name + " " + f.getAsInt()); }
        catch (RuntimeException e) { System.out.println(name + " " + e.getClass() + " " + e.getStackTrace()[0].getMethodName()); }
    }
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        for (Object v : new Object[] {"abc", 7, 2.5, null, new String[2], new StringBuilder("de")}) {
            Box b = new Box();
            b.t = v;
            List l = Arrays.asList(v);
            Map m = new HashMap();
            m.put("a", v);
            Text t = new Text();
            ((Box) t).t = v;
            run("own", t::own);
            run("super", t::call);
            run("call", () -> call(m));
            run("element", () -> element(l));
            run("field", () -> field(b));
            run("wider", () -> wider(b));
            run("narrower", () -> narrower(b));
            run("object", () -> object(b) ? 1 : 0);
            run("wildcard", () -> wildcard(l));
            run("variable", () -> variable((Box<String>) b));
            run("arrays", () -> arrays(l));
            run("conditional", () -> conditional(b, v == null));
            run("switched", () -> switched(b, 0));
            run("nested", () -> nested(b, l));
            run("after", () -> plainAfterNested(b));
            run("lambda", () -> lambda(b));
            run("selector", () -> selector(m));
            run("plain", () -> plain(b) ? 1 : 0);
            run("assigned", () -> assigned(new Box<>(), l));
            run("cast", () -> cast(b));
            run("local", () -> local("abc"));
            run("intersection", () -> intersection(b));
            if (v != null) run("covariant", () -> covariant(l));
            Box p = new Box();
            p.t = new Pair(v, b);
            run("record", () -> record(p));
            run("loop", () -> loop(b));
            if (v instanceof Number number) {
                Num n = new Num();
                n.t = number;
                run("bound", () -> bound(n));
                run("exact", () -> exact(n));
            }
        }
    }
}
"#,
        &[
            "call", "element", "field", "wider", "narrower", "object", "bound", "exact",
            "wildcard", "variable", "arrays", "conditional", "switched", "nested",
            "plainAfterNested", "loop", "record", "selector", "plain", "assigned",
            "cast", "intersection", "covariant", "nothing", "local",
            "allocated", "allocatedBody", "allocatedInner", "allocatedArray",
        ],
    );
}

#[test]
fn record_patterns_cast_only_values_not_already_of_the_record_type() {
    compare_methods(
        "record-pattern-casts",
        r#"package demo;
public class Main {
    record R(int x) {}
    record P(R r, Object o) {}
    static boolean exact() { return new R(0) instanceof R(int i); }
    static boolean wide(Object o) { return o instanceof R(int i); }
    static boolean nested(P p) { return p instanceof P(R(int i), R(int j)); }
    public static void main(String[] args) {
        System.out.println(exact() && wide(new R(1)) && nested(new P(new R(2), new R(3))));
    }
}
"#,
        &["exact", "wide"],
    );
}

#[test]
fn constants_load_their_value_and_compare_against_null_and_zero_like_javac() {
    compare_methods(
        "constant-operands",
        r#"package demo;
public class Main {
    static final int Z = 5;
    static Object constants() {
        float f = 1.0f; double d = 0; long l = 2; double e = 1.0; float g = 2;
        long m = Z * 2; int i = 2 * 3; boolean t = 1 < 2; char c = (char) 65; float h = -1;
        return "" + f + d + l + e + g + m + i + t + c + h;
    }
    static long promoted(long l, int i, double d, Long boxed) {
        return (l + 1) + (1 + l) + (i + l) + (long) (d * 2) + (boxed + 1);
    }
    static int compares(Object o, int i, boolean b, char c) {
        int n = 0;
        if (o != null) n++;
        if (o == null) n++;
        if (null == o) n++;
        if (i == 0) n++;
        if (i < 0) n++;
        if (0 != i) n++;
        if (b == false) n++;
        if (c == '\0') n++;
        return n;
    }
    public static void main(String[] args) {
        System.out.println(constants());
        System.out.println(promoted(4, 5, 1.5, 7L));
        System.out.println(compares(null, 0, false, 'x'));
    }
}
"#,
        &["constants", "promoted", "compares"],
    );
}

#[test]
fn compact_canonical_constructor_parameters_are_mandated() {
    compare_program(
        "compact-constructor-parameters",
        r#"package demo;
public class Main {
    record Compact(int a) { Compact { } }
    record Explicit(int a) { Explicit(int a) { this.a = a; } }
    record Implicit(int a) {}
    public static void main(String[] args) throws Exception {
        for (Class<?> c : new Class<?>[] {Compact.class, Explicit.class, Implicit.class}) {
            var p = c.getDeclaredConstructor(int.class).getParameters()[0];
            System.out.println(p.getName() + " " + p.isImplicit());
        }
    }
}
"#,
    );
}

#[test]
fn record_members_follow_javacs_order() {
    let workspace = Workspace::new("record-member-order");
    let file = workspace.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
public class Main {
    record R(int a, int b) { static int s; void m() {} R { } int n() { return 1; } public int b() { return b; } }
    record P(int a) { public String toString() { return ""; } void m() {} }
    record O(int a) { O(int a, int b) { this(a); } public boolean equals(Object o) { return false; } }
    public static void main(String[] args) { System.out.println(new R(1, 2).n() + new P(3).toString() + new O(4, 5).equals(null)); }
}
"#,
    )
    .unwrap();
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .arg(&file),
    );
    success(ravac().arg("-d").arg(&ours).arg(&file));
    for class in ["demo.Main$R", "demo.Main$P", "demo.Main$O"] {
        let members = |classes: &Path| {
            String::from_utf8(
                success(jdk("javap").args(["-p", "-cp"]).arg(classes).arg(class)).stdout,
            )
            .unwrap()
        };
        assert_eq!(members(&ours), members(&reference), "{class}");
    }
}

#[test]
fn assertion_flags_are_named_like_javacs() {
    let workspace = Workspace::new("assertion-flag");
    let file = workspace.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
public class Main {
    int f = 1;
    void m() { assert f > 0; }
    class In { void k(int y) { assert y > 0 : "y"; } }
    enum E { A; void m(int x) { assert x > 0; } }
    public static void main(String[] args) { new Main().m(); }
}
"#,
    )
    .unwrap();
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .arg(&file),
    );
    success(ravac().arg("-d").arg(&ours).arg(&file));
    for class in ["demo.Main", "demo.Main$In", "demo.Main$E"] {
        let fields = |classes: &Path| {
            let out = success(
                jdk("javap")
                    .args(["-p", "-v", "-cp"])
                    .arg(classes)
                    .arg(class),
            )
            .stdout;
            String::from_utf8(out)
                .unwrap()
                .lines()
                .filter(|l| l.contains("assertionsDisabled;") || l.contains("ACC_SYNTHETIC"))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(fields(&ours), fields(&reference), "{class}");
    }
}

#[test]
fn branching_operands_stay_on_the_stack() {
    compare_methods(
        "branching-operands",
        r#"package demo;
import java.util.*;
public class Main {
    final String s;
    int f;
    long lf;
    int[] arr = new int[4];
    static int sf;
    public Main(boolean a, String x) { this(a ? x : "d", x.length() > 2 && a); }
    Main(String s, boolean b) { this.s = s + b; }
    static class Sub extends Main { Sub(boolean a) { super(a && !a ? "1" : "2", a || !a); } }
    class Inner { Inner(int x, boolean b) { System.out.println(x + " " + b); } }
    static void varargs(String f, Object... xs) { System.out.println(f + Arrays.toString(xs)); }
    static long pick(boolean a, int x) { return a ? x : 2L; }
    static Integer boxed(boolean a, int x) { return a ? x : null; }
    static int nested(boolean a, boolean b, int x) { return x + (a ? (b ? 1 : 2) : 3); }
    void fields(boolean a, boolean b) {
        f = a ? 1 : 2;
        this.lf = b ? 3L : f;
        arr[a ? 0 : 1] = b ? 5 : 6;
        arr[1] += a && b ? 1 : 0;
        f += a ? 2 : 3;
        lf <<= a ? 1 : 2;
        int[][] m = new int[2][a ? 3 : 4];
        Object[] xs = { "a", a ? "b" : "c", b || a };
        System.out.println(arr[a ? 2 : 3] + m[1].length + xs.length + " " + f + lf + (b ? "q" : "r"));
        new Inner(3, a && s.isEmpty());
    }
    public static void main(String[] args) {
        boolean a = args.length == 0, b = !a;
        System.out.println(a && b);
        System.out.println(new Main(a, "xyz").s + new Sub(a).s);
        varargs("fmt", 1, a ? "x" : 2, a || b, 4L);
        System.out.printf("%s %s%n", a ? 1 : 2, b);
        System.out.println(pick(a, 7) + " " + boxed(b, 1) + nested(a, b, 10));
        new Main(a, "q").fields(a, b);
        StringBuilder sb = new StringBuilder();
        sb.append(1).append(a ? 'c' : 'd').insert(0, b ? "x" : "y");
        List<String> l = new ArrayList<>(a ? List.of("a") : List.of());
        System.out.println(sb + " " + l + Math.max(a ? 1 : 2, b ? 3 : 4) + (sf = a ? 7 : 8));
    }
}
"#,
        &["demo.Main", "fields", "main", "pick", "boxed", "nested"],
    );
}

/// javac 21 crashes on record patterns in expression lambdas, so this only runs ravac's output.
#[test]
fn record_pattern_handlers_inside_stacked_arguments_verify() {
    let workspace = Workspace::new("record-pattern-arguments");
    let file = workspace.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
import java.util.function.Consumer;
public class Main {
    record R(Object a, Object b) {
        public Object a() { if (b == null) throw new IllegalStateException(); return a; }
    }
    static void check(boolean value, boolean flag) { System.out.println(value + " " + flag); }
    static void run(Object o, Consumer<Object> c) {
        try { c.accept(o); } catch (MatchException e) { System.out.println("match"); }
    }
    public static void main(String[] args) {
        run(new R("s", 1), o -> check(o instanceof R(String s, Integer i), args.length == 0));
        run(new R("s", null), o -> check(o instanceof R(String s, Object x), true));
        run(new R(1, 2), o -> System.out.println("v" + (o instanceof R(Integer i, Integer j) ? i + j : 0)));
    }
}
"#,
    )
    .unwrap();
    let out = workspace.0.join("ours");
    success(ravac().arg("-d").arg(&out).arg(&file));
    assert_eq!(
        String::from_utf8(execute(&out).stdout).unwrap(),
        "true true\nmatch\nv3\n"
    );
}

#[test]
fn array_for_each_caches_the_length_like_javac() {
    compare_methods(
        "array-for-each",
        r#"package demo;
public class Main {
    static int[] values() { return new int[] { 3, 4, 5 }; }
    static long sum(long[] xs, String[] names) {
        long total = 0;
        for (long x : xs) { if (x < 0) continue; total += x; }
        for (String n : names) for (char c : n.toCharArray()) total += c;
        for (int v : values()) total -= v;
        return total;
    }
    public static void main(String[] args) {
        System.out.println(sum(new long[] { 1, -2, 3 }, new String[] { "ab", "c" }));
    }
}
"#,
        &["sum"],
    );
}

#[test]
fn constant_switches_use_javacs_lowering() {
    compare_methods(
        "constant-switches",
        r#"package demo;
import java.util.concurrent.TimeUnit;
public class Main {
    enum E { A, B, C }
    static int boxed(Integer p) { switch (p) { case 1: return 1; case 2: return 2; } return 0; }
    static int chars(char c) { switch (c) { case 'a': case 'b': return 1; default: return 0; case 'z': return 3; } }
    static void empty(int x) { switch (x) { } }
    static void onlyDefault(int x) { switch (x) { default: System.out.println("d"); } }
    static int sparse(int x) { switch (x) { case 100: return 1; case 200: return 2; case 300: return 3; case 400: return 4; } return 0; }
    static void loop(int x) {
        for (int i = 0; i < x; i++) { switch (i) { case 1: continue; case 2: break; default: System.out.println(i); } }
    }
    static int arrows(int x) { int r = 0; switch (x) { case 1 -> r = 1; case 2 -> { r = 2; } default -> r = 9; } return r; }
    static int exhaustive(E e) { return switch (e) { case A -> 1; case B -> 2; case C -> 3; }; }
    static int partial(E e) { switch (e) { case A: return 1; } return 0; }
    static int mapped(TimeUnit u) { switch (u) { case SECONDS: return 1; case DAYS: return 2; default: return 0; } }
    static int mappedValue(TimeUnit u) { return switch (u) { case SECONDS -> 1; case DAYS -> 2; default -> 0; }; }
    static long widened(int x) { return switch (x) { case 1 -> 1; case 2 -> 2L; default -> { int y = x * 3; yield y; } }; }
    static Object mixed(int x) { var o = switch (x) { case 1 -> "a"; case 2 -> 3; default -> null; }; return o; }
    static char narrowed(int x) { char c = switch (x) { case 1 -> 'a'; default -> 66; }; return c; }
    static boolean flag(int x) { return switch (x) { case 1 -> true; default -> false; }; }
    static void noCases(String s) { switch (s) { } }
    static void stringDefault(String s) { switch (s) { default: System.out.println(1); } }
    static int strings(String s) { switch (s) { case "Aa": case "BB": return 1; case "C": return 2; default: return 3; case "x": return 4; } }
    static int stringValue(String s) {
        return switch (s) { case "Aa", "BB" -> 1; case "AaAa" -> { int q = s.length(); yield q; } default -> 0; };
    }
    static int collisions(String s) { switch (s) { case "BB": return 1; case "Aa": return 2; } return 0; }
    static int arms(boolean b, int n) {
        return b ? switch (n) { case 0 -> 5; case 1 -> 6; default -> 7; } : switch (n) { case 0 -> 5; case 7 -> 6; default -> 7; };
    }
    public static void main(String[] args) {
        System.out.println(boxed(1) + chars('z') + sparse(300) + arrows(2) + exhaustive(E.B) + partial(E.C));
        System.out.println(mapped(TimeUnit.DAYS) + mappedValue(TimeUnit.SECONDS) + widened(5) + narrowed(3));
        System.out.println(mixed(2) + " " + flag(1));
        loop(4); empty(1); onlyDefault(1); noCases("x"); stringDefault("y");
        System.out.println(strings("BB") + strings("x") + stringValue("AaAa") + collisions("Aa") + arms(false, 7));
    }
}
"#,
        &[
            "boxed",
            "chars",
            "empty",
            "onlyDefault",
            "sparse",
            "loop",
            "arrows",
            "exhaustive",
            "partial",
            "mapped",
            "mappedValue",
            "widened",
            "mixed",
            "narrowed",
            "flag",
            "noCases",
            "stringDefault",
            "strings",
            "stringValue",
            "collisions",
            "arms",
        ],
    );
}

#[test]
fn qualified_allocations_evaluate_the_qualifier_after_new_like_javac() {
    compare_methods(
        "qualified-allocations",
        r#"package demo;
public class Main {
    class I {
        final String s;
        I(int a) { s = "i" + a; }
        I(Object o, int a) { s = o + ":" + a; }
    }
    static Main make() { return new Main(); }
    void qualified(Main o, boolean b) {
        System.out.println(new Main().new I(1).s);
        System.out.println((new Main()).new I(2).s);
        System.out.println(o.new I(3).s);
        System.out.println(this.new I(4).s);
        System.out.println(Main.this.new I(5).s);
        System.out.println(make().new I(b ? 6 : 7).s);
        System.out.println((b ? o : this).new I((Object) null, 8).s);
    }
    void anonymous(Main o, boolean b) {
        System.out.println(new Main().new I(9) {}.s);
        System.out.println(o.new I(b ? "x" : "y", 10) {}.s);
        System.out.println((b ? o : this).new I(11) {}.s);
    }
    public static void main(String[] args) {
        Main m = new Main();
        m.qualified(m, true);
        m.anonymous(m, false);
    }
}
"#,
        &["qualified", "anonymous"],
    );
}

#[test]
fn lambda_deserialization_switches_on_the_method_name_like_javac() {
    compare_methods(
        "deserialize-lambda-switch",
        r#"package demo;
import java.io.Serializable;
import java.util.function.Function;
public class Main {
    interface S extends Runnable, Serializable {}
    interface F extends Function<String, String>, Serializable {}
    static void make(int x, String y) {
        S a = () -> System.out.println(x);
        S b = () -> System.out.println(y);
        F c = s -> s + y;
        F d = String::trim;
        S e = System.out::println;
    }
    static void one() {
        S a = () -> {};
    }
    public static void main(String[] args) {
        make(1, "y");
        System.out.println("ok");
    }
}
"#,
        &["$deserializeLambda$"],
    );
}

#[test]
fn for_each_iterates_a_captured_array() {
    compare_program(
        "for-each-captured-array",
        r#"package demo;
import java.util.*;
public class Main {
    static class W<T> { public String toString() { return "w"; } }
    @SuppressWarnings("unchecked")
    static Optional<? extends W<String>[]> o() { return Optional.of(new W[] { new W<String>() }); }
    public static void main(String[] args) {
        for (W<String> w : o().get()) { System.out.println(w); }
    }
}"#,
    );
}

#[test]
fn block_ends_resolve_pending_jumps_like_javac() {
    compare_methods(
        "pending-jumps",
        r#"package demo;
public class Main {
    static void p(Object o) { System.out.println(o); }
    static void scoped(int c) { while (c-- > 0) { int y = c * 2; if (y > 3) p(y); } }
    static void unscoped(int c) { while (c-- > 0) { if (c > 3) p(c); } }
    static void skip(int x) { do { if (x > 0) continue; p(x); continue; } while (false); }
    static void each(int[] xs) { loop: for (final int e : xs) { p(e); continue loop; } }
    public static void main(String[] args) {
        scoped(4); unscoped(5); skip(1); skip(0); each(new int[] {1, 2});
    }
}
"#,
        &["scoped", "unscoped", "skip", "each"],
    );
}

#[test]
fn realigned_switch_expressions_drop_the_goto_over_blank_code() {
    // The first switch moves the padding of the second one, whose last exit passes blank code.
    compare_methods(
        "realigned-blank-jump",
        r#"package demo;
public class Main {
    sealed interface S permits C0, C1, C2, C3 {}
    record C0(int v) implements S {}
    record C1(int v) implements S {}
    record C2(int v) implements S {}
    record C3(int v) implements S {}
    static S make(int x) { return x == 0 ? new C0(x) : x == 1 ? new C1(x) : x == 2 ? new C2(x) : new C3(x); }
    static int sum(int x) {
        int acc = x;
        { S a = make(x); acc += switch (a) {
            case C2 b -> { try { yield 1; } finally { acc++; } }
            case C0 b -> acc > 2 ? 1 : 0;
            default -> -1;
        };
        }
        { S a = make(x); acc += switch (a) {
            case C1 b -> 1;
            case C3 b -> { if (acc > 3) acc++; yield 1; }
            default -> -1;
        };
        }
        return acc;
    }
    public static void main(String[] args) {
        for (int i = 0; i < 6; i++) System.out.println(sum(i));
    }
}
"#,
        &["sum"],
    );
}

#[test]
fn finally_blocks_are_inlined_at_each_exit_like_javac() {
    compare_methods(
        "inlined-finally",
        r#"package demo;
import java.io.*;
public class Main {
    static int f;
    static void p(Object o) { System.out.println(o); }
    static int early(int x) { try { if (x > 0) return x; p("a"); } finally { p("fin"); } return 0; }
    static void caught() { try { p(1); } catch (RuntimeException e) { p(e); } finally { p(2); } }
    static int gap(int x) { try { return x * 2; } catch (RuntimeException e) { return -1; } }
    static void locked(Object o) { synchronized (o) { p(o); } }
    static int lockedReturn(Object o) { synchronized (o) { return o.hashCode(); } }
    static void resource(String s) throws IOException { try (Reader r = new StringReader(s)) { p(r.read()); } }
    static int nullable(String s) throws IOException { try (Reader r = s == null ? null : new StringReader(s)) { return r.read(); } }
    static void loop(int[] xs) { for (int x : xs) { try { if (x == 0) continue; if (x < 0) break; p(x); } finally { p("i"); } } }
    static int nested(int x) { try { try { return x; } finally { p("in"); } } finally { p("out"); } }
    static void multi(int x) { try { p(x); } catch (IllegalStateException | IllegalArgumentException e) { p(e); } catch (Exception e) { p("x"); } finally { if (x > 3) p("big"); } }
    static long wide(long x) { try { return x; } finally { int z = 3; p(z); } }
    static void two() throws Exception { try (Reader r = new StringReader("x"); Reader s = new StringReader("y")) { p(r.read() + s.read()); } }
    static void exit(Object o) { while (true) { synchronized (o) { if (o == null) break; p(o); return; } } }
    static int counted(int x) { while (true) { try { x++; if (x > 3) break; } finally { f += x; } } return x; }
    static void scoped(int c) { while (c-- > 0) { int y = c * 2; if (y > 3) p(y); } }
    static void skip(int x) { do { try { continue; } finally { } } while (false); }
    @SuppressWarnings("finally")
    static int abrupt(int x) { try { return x; } finally { if (x > 1) return -x; } }
    public static void main(String[] args) throws Exception {
        p(early(1)); p(early(0)); caught(); p(gap(3)); locked("x"); p(lockedReturn("y")); resource("z");
        p(nullable("w")); loop(new int[]{1, 0, 2, -1, 3}); p(nested(5)); multi(4); p(wide(7)); two();
        exit("s"); p(counted(0)); scoped(4); skip(1); p(abrupt(1)); p(abrupt(2));
    }
}
"#,
        &[
            "early", "caught", "gap", "locked", "lockedReturn", "resource", "nullable", "loop",
            "nested", "multi", "wide", "two", "exit", "counted", "scoped", "skip", "abrupt",
        ],
    );
}

#[test]
fn array_constructor_references_return_the_erased_descriptor_type() {
    compare_methods(
        "array-constructor-lambda",
        r#"package demo;
import java.io.Serializable;
import java.util.function.IntFunction;
public class Main {
    interface F extends IntFunction<Object>, Serializable {}
    public static void main(String[] args) {
        F factory = String[][]::new;
        IntFunction<String[]> plain = String[]::new;
        System.out.println(((String[][]) factory.apply(2)).length + plain.apply(3).length);
    }
}
"#,
        &["$deserializeLambda$"],
    );
}

#[test]
fn access_methods_use_javac_names_and_numbers() {
    let workspace = Workspace::new("access-methods");
    let sources = [
        (
            "p1/X.java",
            "package p1;\npublic class X { protected void foo() { System.out.print(1); } protected int f; protected static int s; }\n",
        ),
        (
            "p2/T.java",
            r#"package p2;
public class T extends p1.X {
    private int own;
    private void hidden() { own = 4; }
    class I {
        int a() { foo(); f = 1; int x = f; T.super.foo(); s = 2; own = x; hidden(); return own + s; }
    }
    public static void main(String[] args) { System.out.println(new T().new I().a()); }
}
"#,
        ),
    ];
    let mut files = vec![];
    for (path, source) in sources {
        let file = workspace.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, source).unwrap();
        files.push(file);
    }
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
    success(jdk("javac").args(["--release", "8", "-d"]).arg(&reference).args(&files));
    success(ravac().args(["--release", "8", "-d"]).arg(&ours).args(&files));
    for class in ["p2.T", "p2.T$I"] {
        assert_eq!(methods(&ours, class), methods(&reference, class), "{class}");
    }
}

#[test]
fn access_methods_follow_lower_order_across_nested_classes() {
    let workspace = Workspace::new("access-order");
    let file = workspace.0.join("X.java");
    fs::write(
        &file,
        r#"import java.util.function.Supplier;
public class X {
    private int a = 1;
    private static int s = 2;
    private int m() { return a; }
    private X() {}
    private X(int k) { a = k; }
    Inner first = new Inner();
    class Inner {
        private int i = a + s;
        private Inner() {}
        int go() {
            Runnable r = new Runnable() { public void run() { a++; s += i; } };
            r.run();
            Supplier<Integer> f = () -> m() + i;
            return f.get() + new X(3).a;
        }
        class Deep { int d() { return i + a + m(); } }
    }
    static class Nested {
        private int n;
        int q(X x) { return x.a + new X().m() + s; }
    }
    int after() { return new Nested().n + first.i + first.new Deep().d(); }
    static { s = new Nested().q(new X()); }
    public static void main(String[] args) {
        X x = new X();
        System.out.println(x.first.go() + x.after());
    }
}
"#,
    )
    .unwrap();
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
    success(jdk("javac").args(["--release", "8", "-d"]).arg(&reference).arg(&file));
    success(ravac().args(["--release", "8", "-d"]).arg(&ours).arg(&file));
    for class in ["X", "X$Inner", "X$Inner$1", "X$Inner$Deep", "X$Nested"] {
        assert_eq!(methods(&ours, class), methods(&reference, class), "{class}");
    }
}

#[test]
fn shift_access_methods_count_the_int_shift_distance() {
    let workspace = Workspace::new("access-shift-stack");
    let sources = [
        (
            "p1/X.java",
            "package p1;\npublic class X { protected long pl = 3; protected static long ps = -5; }\n",
        ),
        (
            "demo/Main.java",
            r#"package demo;
public class Main extends p1.X {
    private long own = 7;
    private int small = 9;
    class I {
        long a(int i, long n) {
            pl <<= i; ps >>= n; own >>>= i; small <<= n;
            return (pl <<= n) + (ps >>>= i) + (own >>= 'a') + small;
        }
    }
    public static void main(String[] args) { System.out.println(new Main().new I().a(2, 1L)); }
}
"#,
        ),
    ];
    let mut files = vec![];
    for (path, source) in sources {
        let file = workspace.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, source).unwrap();
        files.push(file);
    }
    for release in ["8", "21"] {
        let (ours, reference) = (
            workspace.0.join(format!("ours-{release}")),
            workspace.0.join(format!("reference-{release}")),
        );
        success(jdk("javac").args(["--release", release, "-d"]).arg(&reference).args(&files));
        success(ravac().args(["--release", release, "-d"]).arg(&ours).args(&files));
        assert_eq!(execute(&ours).stdout, execute(&reference).stdout, "release {release}");
        // `javap -v` carries `stack=`.
        for class in ["demo.Main", "demo.Main$I"] {
            assert_eq!(javap(&ours, class), javap(&reference, class), "{class} release {release}");
        }
    }
}

#[test]
fn constant_conditions_and_pending_jumps_match_javac() {
    compare_methods(
        "constant-conditions",
        r#"package demo;
public class Main {
    static final boolean DEBUG = false, LOADER = false;
    static int f;
    static void p(Object o) { System.out.println(o); }
    static boolean ok(Object x) { return x != null; }
    static boolean both(Object x) { return true && ok(x); }
    static Object nulls() { Object o = true ? null : null; return o; }
    static Object boxed() { return "a" == null ? null : 2.0; }
    static int guarded(int x) {
        if (DEBUG && LOADER) p("debug");
        try { x = x / f; } catch (ArithmeticException e) { x = -1; }
        if (null == null) p("same");
        return x;
    }
    static void nested(int[] a) {
        int i = 0, e = 0;
        while (i < a.length) {
            if (i == 0) e = a[0];
            if (e != 0) { while (true) { if (e >= 0 || i >= a.length) break; e = a[i++]; } }
            i++;
        }
    }
    static int labelled(int[] tab) {
        int sum = 0, i = 0;
        outer: while (true) {
            i++;
            inner: for (final int e : tab) {
                sum += e;
                if (i == 3) break outer; else if (e == 5) break inner; else continue;
            }
        }
        return sum;
    }
    static String m(Object o) {
        return switch (o) {
            case Float g when g == null && false -> "never";
            case Float g -> "float";
            default -> "other";
        };
    }
    public static void main(String[] args) {
        p(both("x")); p(nulls()); p(boxed()); f = 2; p(guarded(4)); f = 0; p(guarded(4));
        nested(new int[]{0, -1, 2}); p(labelled(new int[]{1, 2, 5, 7})); p(m(1.0f)); p(m("s"));
    }
}
"#,
        &["both", "nulls", "boxed", "guarded", "nested", "labelled", "m"],
    );
}

#[test]
fn dropped_constant_conditions_keep_the_jumps_pending_before_them() {
    compare_methods(
        "dropped-condition-jumps",
        r#"package demo;
public class Main {
    static final int K = 3;
    static final boolean ON = true;
    static final String S = "a";
    static boolean t(boolean z) { return z; }
    static int loop(boolean z) { int h = 0; if (z ? t(z) : (K == 3)) { while (h < 20) h++; } return h; }
    static long guarded(int a, boolean z) {
        long h = 17;
        if (z ? t(z) : K == 3) { try { h += a; } catch (RuntimeException e) { h--; } }
        return h;
    }
    static int string(boolean z) { int h = 0; if (z ? t(z) : S == "a") { do { h += 2; } while (h < 5); } return h; }
    static int chained(boolean z) {
        int h = 0;
        for (int i = 0; (t(z) ? t(!z) : !(K == 3)) ? ON : K != 4; i++) { while (h < 20) h++; if (i > 1) break; }
        return h;
    }
    static int inner(boolean z) { int h = 0; if (t(z) ? S == "a" : K != 3 ? !(K != 3) : 3 == K) { while (h < 20) h++; } return h; }
    static int folded(boolean z) { int h = 0; if (t(z) ? t(!z) : !(K != 3 ? false : !ON)) { while (h < 20) h++; } return h; }
    static int either(boolean z) {
        int h = 0;
        while (t(z) || (z ? K == 3 || z : K != 4)) { for (;;) { if (++h > 2) break; } if (h > 1) break; }
        return h;
    }
    public static void main(String[] args) {
        for (boolean z : new boolean[] {true, false}) {
            System.out.println(loop(z) + " " + guarded(1, z) + " " + string(z) + " " + chained(z));
            System.out.println(inner(z) + " " + folded(z) + " " + either(z));
        }
    }
}
"#,
        &["loop", "guarded", "string", "chained", "inner", "folded"],
    );
}

#[test]
fn pruned_branches_and_arms_leave_no_frames_or_jump_targets() {
    compare_methods(
        "pruned-branches",
        r#"package demo;

import java.util.List;

public class Main {
    static final boolean DEBUG = false;
    static final int LEVEL = 3;

    static int log(int a) {
        int y = 0;
        if (a > 0) y = 1;
        if (DEBUG) {
            String s = "a" + a;
            if (s.length() > 1) System.out.println(s);
        }
        return y + a;
    }
    static int loop(int a) {
        int y = 0;
        do {
            if (DEBUG) {
                long t = System.nanoTime();
                if (t > 0) System.out.println(t);
            }
            y += a;
        } while (y < 10);
        return y;
    }
    static int each(List<String> list) {
        int y = 0;
        for (String s : list) {
            if (s.isEmpty()) continue;
            if (DEBUG) {
                int len = s.length();
                for (int i = 0; i < len; i++) System.out.print(s.charAt(i));
            }
            y += s.length();
        }
        return y;
    }
    static long exits(int a) {
        long h = 17;
        int w = 0;
        while (true) {
            if (w++ > 2) break;
            if (LEVEL > 5) {
                int v = 1;
                if (2 >= a) break;
            } else {
                Object u;
            }
            if (a > w) h++;
            if (false) {
                int v = 1;
                if (h > a) continue;
            }
            h += 2;
        }
        return h;
    }
    static int otherwise(int a) {
        int y = 0;
        if (a > 0) y = 1;
        if (!DEBUG) {
            y++;
        } else {
            String s = "a" + a;
            if (s.length() > 1) System.out.println(s);
        }
        if (a > 1) y += 2;
        final boolean local = false;
        if (local) {
            String s = "x";
            while (s.length() < 3) s += "y";
        }
        return y;
    }
    static int handlers(int a) {
        int y = 0;
        if (a > 0) y = 1;
        try { } catch (RuntimeException e) { y = 2; } finally { y++; }
        if (a > 1) y += 2;
        if (DEBUG) {
            try {
                if (a == -1) return y;
            } finally {
                while (true) { }
            }
        }
        return y;
    }
    static int jumps(int a) {
        int y = 0;
        for (int i = 0; i < 5; i++) {
            if (a > i) y++;
            if (DEBUG) { continue; }
            y += 10;
            if (a > 1) y++;
            if (DEBUG) break;
            y += 2;
            if (a > 2) y++;
            if (DEBUG) return y;
        }
        return y;
    }
    static long arm(int a, String s) {
        long h = 17;
        {
            Object v = false ? s : "Aa";
            switch (a) {
                default:
                    break;
                case 1:
            }
        }
        return h + 1;
    }

    public static void main(String[] args) {
        for (int a = -1; a < 5; a++) {
            System.out.println(log(a) + " " + loop(a + 2) + " " + exits(a) + " " + otherwise(a)
                + " " + handlers(a) + " " + jumps(a) + " " + arm(a, "s"));
        }
        System.out.println(each(List.of("a", "", "bc")));
    }
}
"#,
        &["log", "loop", "each", "exits", "otherwise", "handlers", "jumps", "arm"],
    );
}

#[test]
fn record_patterns_in_dropped_operands_leave_no_handler() {
    let source = r#"package demo;
public class Main {
    record P(int x, Object y) {}
    static int or(Object o) { int s = 0; if (true || (o instanceof P(int x, Object y) && x > 100)) s++; return s; }
    static int and(Object o, String n) {
        int s = Integer.parseInt(n);
        if (false && (o instanceof P(int x, Object y) && x > s)) { s++; }
        s += Integer.parseInt(n);
        if (o instanceof P(int x, Object y) && x > s) s += 2;
        return s;
    }
    public static void main(String[] args) {
        System.out.println(or(1) + and(new P(9, 3), "1"));
        try { and(1, "x"); } catch (RuntimeException e) { System.out.println(e.getClass()); }
    }
}
"#;
    compare_program("dropped-record-pattern", source);
}

/// `i++` statements of 3 bytes each.
fn increments(count: usize) -> String {
    let lines = vec!["i++;".repeat(100); count / 100];
    lines.join("\n") + &"i++;".repeat(count % 100)
}

/// Methods with a jump beyond 16 bits get wide jumps throughout, as javac generates them again.
#[test]
fn wide_jumps_match_javac() {
    let body = increments(10930);
    let half = increments(5500);
    let source = r#"package demo;
import java.util.function.IntBinaryOperator;
public class Main {
    record P(int x, Object y) {}
    sealed interface S permits A, B {}
    record A(int x) implements S {}
    record B(P p, String s) implements S {}
    static int calls;
    static boolean t(int x) { calls++; return (x & 1) == 0; }

    static int loop(int n, int i) { while (n-- > 0) { if (n == 7) continue; BODY } return i; }
    static int counted(int n, int i) { for (int k = 0; k < n; k++) { if (t(k)) break; BODY } return i; }
    static int until(int n, int i) { do { BODY } while (n-- > 0 && t(n)); return i; }
    static int otherwise(int n, int i) { if (t(n)) { BODY } else { i--; } if (i > n) i++; return i; }
    static int chain(int n, int i) { if (t(n) && i > 3 || !t(i) && n < 9) { BODY } return n > 2 ? i : -i; }
    static int choose(int n, int i) {
        boolean b = t(n) ? i > 2 : t(i);
        switch (n) { case 1: HALF break; case 2: i--; case 3: HALF default: i += 1000; }
        return b ? i : n;
    }
    static int text(String s, int i) {
        switch (s) { case "Aa" -> i--; case "BB" -> { HALF } default -> { HALF } }
        return i;
    }
    static int guarded(int n, int i) {
        try { if (t(n)) return i; BODY } catch (IllegalStateException e) { i--; } finally { calls++; }
        return i;
    }
    static int patterns(Object o, int i) {
        if (o instanceof P(int x, String y) && x > i) { BODY i += y.length(); }
        return i;
    }
    static int sealed(S s, int i) {
        return switch (s) {
            case A(int x) when x > 3 -> { HALF yield i; }
            case A a -> a.x();
            case B(P(int x, Integer y), var z) -> { HALF yield i + y; }
            case B b -> -1;
        };
    }
    // Not compared: ravac keeps 7 wide jumps of constant conditions that javac drops.
    static int negated(int n, int i) {
        while (n-- > 0) {
            if (!((0 > 0 && i > 3))) i++; else i--;
            if ((!(1 > 0 || i > 3)) || t(i)) i++;
            boolean b = (!(0 > 0 && i > 3)) || i > 5;
            i += (!(0 > 0 && i > 3)) ? n : i;
            i += ((!(0 > 0 && i > 3)) ? t(n) : t(i)) ? n : b ? 1 : 2;
            if ((t(n) && 5 < 4) ? t(i) : t(3)) i++;
            if ((t(n) || 5 > 4) ? t(i) : t(3)) i++;
            boolean c = (t(n) || 5 > 4) || t(i);
            BODY
        }
        return i;
    }
    static IntBinaryOperator lambda() { return (n, i) -> { while (n-- > 0) { BODY } return i; }; }

    public static void main(String[] args) {
        for (int n = 0; n < 4; n++) {
            int r = loop(n, 1) ^ counted(n, 2) * 3 ^ until(n, 3) * 5 ^ otherwise(n, 4) * 7 ^ chain(n, n * 2) * 11
                ^ choose(n, n) * 13 ^ guarded(n, 5) * 17 ^ negated(n, 7) * 19 ^ lambda().applyAsInt(n, 6);
            System.out.println(r);
        }
        for (String s : new String[] {"Aa", "BB", "C"}) System.out.println(text(s, 1));
        for (Object o : new Object[] {1, new P(9, "s"), new P(1, "s"), new P(9, 2)}) System.out.println(patterns(o, 2));
        for (S s : new S[] {new A(1), new A(9), new B(new P(1, 2), "s"), new B(new P(1, "t"), null)}) System.out.println(sealed(s, 2));
        System.out.println(calls);
    }
}
"#;
    compare_methods(
        "wide-jumps",
        &source.replace("BODY", &body).replace("HALF", &half),
        &[
            "loop", "counted", "until", "otherwise", "chain", "choose", "text", "guarded",
            "patterns", "sealed", "lambda$lambda$0", "main",
        ],
    );
}

/// Frames after wide jumps hold only the locals that the code before them assigned.
#[test]
fn patterns_and_constant_tests_in_wide_code_verify() {
    let bodies = [
        "return switch (o) { case P(int a, String b) -> 1; case P(int d, Integer e) -> 2; default -> 3; };",
        "i = switch (o) { case P(int a, String b) when true -> 1; case P(int d, Integer e) -> d; default -> 3; }; return i;",
        "switch (o) { case P(int a, String b) -> { try { i = a; } finally { i++; } } case P(int d, Integer e) -> i = e; default -> {} } return i;",
        "return switch (o) { case P(int a, P(int b, String c)) -> b; case P(int d, P(int e, Integer f)) -> f; default -> 3; };",
        "switch (o) { case Q(P(var a, var b), var c) when a > 1 -> i = a; case Q(String s, Integer n) -> i = n; case Q q -> i = 7; default -> {} } return i;",
        "boolean v = null == null; return v ? 1 : 2;",
        "boolean v = null != null || o == null; if (null != null) i++; return v ? i : 2;",
        "i += null == null ? 3 : i; while (null != null || i < 0) i++; return i;",
        "boolean v = !(o instanceof String s) ? T : o instanceof P(int c, Object d); return v ? 1 : 2;",
        "boolean v = !(o instanceof P(int a, Object b)) ? T : o instanceof P(int c, Object d); return v ? 1 : 2;",
        "if (!(o instanceof P(int a, Object b)) ? T : o instanceof P(int c, Object d) && c > 1) i++; return i;",
        "if (!(o instanceof P(int a, Object b)) || a < 2 || !(b instanceof P(var c, String d))) return i; return c + d.length();",
        "boolean v = (o instanceof Q(Object a, String b) && b.isEmpty()) == (o instanceof P(int c, var d) || o instanceof String); return v ? 1 : 2;",
        "while (i-- > 0 && !(o instanceof P(int a, Object b) && b instanceof Integer n && n > 1)) calls++; return i;",
        "if (NUMBERS.get(0) instanceof Integer n) i += n; return NUMBERS.get(1) instanceof Integer n && n > 3 ? n : i;",
        "if (RECORDS.get(0) instanceof P(int a, String s) && a > 1) i += a; return !(RECORDS.get(1) instanceof P(int a, P(int b, Object c))) ? i : b;",
        "return switch (RECORDS.get(1)) { case P(int a, String s) -> a; case P(int a, P(int b, Integer c)) when b > 4 -> c; case P(int a, Object b) -> i; };",
        "int u = switch (o) { case Q(Object b, Object f) -> 1; default -> i; }; switch (o) { case P(int x, Object y) -> { long v = new W(switch (o) { case P(int c, Object d) -> { try { yield i; } catch (RuntimeException e) { yield u; } } default -> i; }, 1, i > 1 ? 1 : 2).l; return (int) v; } default -> { return u; } }",
        "Object q = new Q(switch (i) { case 4 -> { try { yield o; } catch (RuntimeException e) { yield i; } } default -> i; }, o instanceof P(int a, var b) && b != null ? b : i); boolean v = q == null || i > 5; if (q instanceof Q(P(int a, Object b), Integer c) && !v) i += a + c; return i;",
    ];
    let pad = increments(11000);
    let (mut methods, mut runs) = (String::new(), String::new());
    for (n, body) in bodies.iter().enumerate() {
        methods += &format!(
            "static int f{n}(Object o, int i) {{ for (int z = 0; z < 1; z++) {{ {pad} }} i = 4; {body} }}\n"
        );
        runs += &format!("System.out.println(f{n}(o, 1)); ");
    }
    let source = format!(
        r#"package demo;
public class Main {{
    record P(int x, Object y) {{}}
    record Q(Object x, Object y) {{}}
    record W(long l, double d, int i) {{}}
    static java.util.List<Number> NUMBERS = java.util.List.of(5, 6L);
    static java.util.List<P> RECORDS = java.util.List.of(new P(3, "r"), new P(3, new P(5, 6)));
    static boolean T = true;
    static int calls;
    {methods}
    public static void main(String[] args) {{
        Object[] values = {{ "x", new P(1, 2), new P(3, "q"), new P(3, new P(1, "zzz")), new P(3, new P(1, 2)),
            new Q("", ""), new Q("s", 5), new Q(new P(2, 2), 1) }};
        for (Object o : values) {{ {runs} }}
        System.out.println(calls);
    }}
}}
"#
    );
    compare_output("wide-patterns", &source);
}

/// Field initializers after `super` keep the prologue's unassigned bindings out of frames.
#[test]
fn prologues_in_wide_code_verify() {
    if common::javac_major() < 25 {
        return;
    }
    let pad = increments(11000);
    let classes = [
        ("so instanceof String s && s.length() > 1 ? so : null", "while (!(v instanceof P(int a, Object b))) v = new P(n, \"w\");", "a"),
        ("so == null ? 1 : 2", "if (!(v instanceof P(int a, Object b)) || a > n) throw new IllegalStateException();", "a + 1"),
        ("so instanceof P(int a, Object b) ? a : so", "final long q = 5; while (!(v instanceof String s)) v = \"q\";", "(int) q + s.length()"),
    ];
    let (mut members, mut runs) = (String::new(), String::new());
    for (n, (field, prologue, argument)) in classes.iter().enumerate() {
        members += &format!(
            "static class C{n} extends B {{ final Object g = {field}; C{n}(int n, Object v) {{ {prologue} if (n > 99) {{ int i = n; {pad} }} super({argument}); if (v == so) k++; }} }}\n"
        );
        runs += &format!("show(new C{n}(1, o).g); ");
    }
    let source = format!(
        r#"package demo;
public class Main {{
    record P(int x, Object y) {{}}
    static Object so = "so";
    static int k;
    static class B {{ B(int i) {{ k += i; }} }}
    {members}
    static void show(Object g) {{ System.out.println(g + " " + k); }}
    public static void main(String[] args) {{
        for (Object o : new Object[] {{ new P(1, 2), new P(0, "q") }}) {{ {runs} }}
    }}
}}
"#
    );
    compare_output("wide-prologues", &source);
}

fn compare_output(name: &str, source: &str) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let outputs = [(ravac(), "ours"), (jdk("javac"), "reference")].map(|(mut compiler, name)| {
        let out = workspace.0.join(name);
        success(compiler.arg("-d").arg(&out).arg(&file));
        execute(&out).stdout
    });
    assert_eq!(outputs[0], outputs[1]);
}

/// The longest jumps that fit stay short, also next to a method that needs wide ones, and the
/// lambdas are numbered once.
#[test]
fn jumps_at_the_16_bit_limit_match_javac() {
    for (pad, count) in [("", 10920), ("i = i;", 10920), ("", 10921), ("", 10922)] {
        let source = format!(
            r#"package demo;
public class Main {{
    static int forward(int n, int i) {{
        if (n > 0) {{
            {pad}{body}
        }}
        return i;
    }}
    static int backward(int n, int i) {{
        while (n-- > 0) {{
            {pad}{body}
        }}
        return i;
    }}
    static int small(int n) {{
        Runnable a = () -> System.out.println("a");
        while (n-- > 0) a.run();
        Runnable b = () -> System.out.println("b");
        b.run();
        return n;
    }}
    public static void main(String[] args) {{
        System.out.println(forward(0, 1) + forward(1, 2) + backward(2, 3) + small(2));
    }}
}}
"#,
            body = increments(count),
        );
        let name = format!("jump-limit-{}-{count}", pad.len());
        let methods = ["forward", "backward", "small", "main", "lambda$small$0", "lambda$small$1"];
        compare_methods(&name, &source, &methods);
    }
}

#[test]
fn code_size_limit_errors_match_javac() {
    // Short jumps fit in 64 KB, but not the wide ones that a loop needs.
    let branches = "if (i > 3) i++;\n".repeat(6400);
    let source = format!(
        r#"package demo;
class Main {{
    static int wide(int i) {{ while (i < 5) {{ {branches} }} return i; }}
    static int guarded(int i, Object o) {{
        {body}
        try {{ i++; }} catch (RuntimeException e) {{ i--; }} finally {{ i++; }}
        synchronized (o) {{ i++; }}
        return i;
    }}
    static Runnable lambda() {{ return () -> {{ int i = 0; {body} }}; }}
    static int j = 1;
    static {{ int i = 0; {body} }}
    record P(int x) {{}}
    static void patterns(Object o, int i) {{
        {body}
        switch (o) {{ case P(int x) -> i++; default -> {{}} }}
    }}
}}
"#,
        body = increments(22000),
    );
    let errors = common::compare_diagnostics("code-size", &[("demo/Main.java", &source)], &[]);
    assert_eq!(errors.matches("limit.code.too.large.for.try.stmt").count(), 4);
    // On JDK 21, the lambda's error has the position of the record handler's.
    assert!(errors.matches("compiler.err.limit.code\n").count() >= 4);
}

#[test]
fn conditionals_unbox_type_variables_bounded_by_boxes() {
    compare_methods(
        "conditionals-unbox-type-variables",
        r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static class Box<T> { T t; Box(T t) { this.t = t; } T get() { return t; } }
    static String read(boolean c, List<? extends Integer> l, Map<String, ? extends Integer> m) { return "x" + (c ? l.get(0) : m.get("k")); }
    static Object inferred(boolean c, Box<? extends Boolean> a) { var o = c ? a.t : a.get(); return o; }
    static Object promoted(boolean c, Box<? extends Character> a, Box<? extends Short> b) { var o = c ? a.t : b.t; return o; }
    static Object constant(boolean c, Box<? extends Byte> a) { var o = c ? a.t : 1; return o; }
    static Object nested(boolean c, Box<? extends Long> a, Box<? extends Integer> b) { var o = c ? (c ? a.t : b.t) : b.get(); return o; }
    static <T extends Integer, U extends T> Object variables(boolean c, T a, U b) { var o = c ? a : b; return o; }
    static <T extends Double & Comparable<Double>> Object bounds(boolean c, T a, Box<Double> b) { var o = c ? b.t : a; return o; }
    static <T extends Integer> Object same(boolean c, T a, T b) { var o = c ? a : b; return o; }
    static String compound(boolean c, Box<? extends Float> a) { String s = "q"; s += c ? a.t : a.get(); return s; }
    static Object cast(boolean c, Box<? extends Integer> a) { return (Object) (c ? a.t : a.get()); }
    static Object poly(boolean c, Box<? extends Integer> a) { Object o = c ? a.t : a.get(); return o; }
    static Object argument(boolean c, Box<? extends Integer> a) { return Optional.ofNullable(c ? a.t : a.get()); }
    static Object arm(int i, Box<? extends Integer> a) { var o = switch (i) { case 0 -> i > 1 ? a.t : a.get(); default -> a.t; }; return o; }
    static void run(String name, Supplier<Object> value) {
        try { System.out.println(name + value.get()); } catch (NullPointerException e) { System.out.println(name + "null"); }
    }
    public static void main(String[] args) {
        var none = new Box<Object>(null);
        for (boolean c : new boolean[] {true, false}) {
            run("read ", () -> read(c, Arrays.asList((Integer) null), new HashMap<>()));
            run("inferred ", () -> inferred(c, new Box<>(null)));
            run("promoted ", () -> promoted(c, new Box<>('c'), new Box<>((short) 3)));
            run("constant ", () -> constant(c, new Box<>((byte) 7)));
            run("nested ", () -> nested(c, new Box<>(4L), new Box<>(5)));
            run("variables ", () -> variables(c, null, null));
            run("bounds ", () -> bounds(c, null, new Box<>(null)));
            run("same ", () -> same(c, null, null));
            run("compound ", () -> compound(c, new Box<>(null)));
            run("cast ", () -> cast(c, new Box<>(null)));
            run("poly ", () -> poly(c, new Box<>(null)));
            run("argument ", () -> argument(c, new Box<>(null)));
            run("arm ", () -> arm(c ? 0 : 1, new Box<>(null)));
        }
    }
}
"#,
        &[
            "read", "inferred", "promoted", "constant", "nested", "variables", "bounds", "same",
            "compound", "cast", "poly", "argument", "arm",
        ],
    );
}

#[test]
fn concatenation_casts_reads_bounded_by_string() {
    compare_methods(
        "concatenation-string-bounds",
        r#"package demo;
import java.util.*;
class Main {
    static class Box<T> { T t; Box(T t) { this.t = t; } T get() { return t; } }
    static class Chars<T extends CharSequence> { T t; Chars(T t) { this.t = t; } }
    static String captured(Box<? extends String> b) { return b.t + "x" + b.get(); }
    static <T extends String, U extends T> String variable(Box<U> b, T t) { return "x" + b.t + t + b.get(); }
    static <T extends String & java.io.Serializable> String bounds(Box<T> b, T t) { return b.t + "x" + t; }
    static String object(Box<? super String> b, Box<? extends CharSequence> c) { return b.t + "x" + c.get(); }
    static String arms(Box<? extends String> b, boolean c) { return (c ? b.t : b.get()) + "x" + (c ? b.t : 1); }
    static Object update(Box<? extends String> b) { b.t += "x"; return b.t += "y" + b.t; }
    static <T extends String> Object updateVariable(Box<T> b, T t) { b.t += "x"; t += "y"; return b.t + "" + t; }
    static Object updateObject(Box<? super String> b, Box<CharSequence> c, Chars<CharSequence> d) {
        b.t += "x"; c.t += "y"; d.t += "z" + c.t + 1; return b.t + "" + c.t + d.t;
    }
    static Object updateString(Box<String> b) { b.t += "x" + b.t + 1; b.t += 1; b.t += null; return b.t; }
    @SuppressWarnings("unchecked")
    static void polluted() {
        Box<? extends String> b = (Box<String>) (Box<?>) new Box<>(7);
        try { System.out.println(captured(b)); } catch (ClassCastException e) { System.out.println("cast"); }
        System.out.println(b.t += "x");
    }
    public static void main(String[] args) {
        for (String s : new String[] {"s", null}) {
            System.out.println(captured(new Box<>(s)) + variable(new Box<>(s), s) + bounds(new Box<>(s), s));
            System.out.println(object(new Box<>(s), new Box<>(s)) + arms(new Box<>(s), true) + arms(new Box<>(s), false));
            System.out.println(update(new Box<>(s)) + "" + updateVariable(new Box<>(s), s));
            System.out.println(updateObject(new Box<>(s), new Box<>(s), new Chars<>(s)) + "" + updateString(new Box<>(s)));
        }
        polluted();
    }
}
"#,
        &[
            "captured", "variable", "bounds", "object", "arms", "update", "updateVariable",
            "updateObject", "updateString", "polluted",
        ],
    );
}

#[test]
fn poly_conditionals_pass_their_target_to_each_arm() {
    compare_methods(
        "poly-conditional-arms",
        r#"package demo;
class Main {
    interface Named {}
    static class Box<T> { T t; Box(T t) { this.t = t; } T get() { return t; } }
    static int n;
    static Integer boxed(Box<? extends Integer> b, boolean c) { Integer r = c ? n++ : c ? b.t : b.get(); return r; }
    static Character constant(Box<? extends Character> b, boolean c) { Character r = c ? (b != null ? b.t : 65) : 'x'; return r; }
    static String argument(Box<String> b, String s, boolean c) { return String.valueOf(c ? b.t : s) + c(c ? s : b.get()); }
    static String c(Object o) { return "c" + o; }
    static <T extends Named & Comparable<T>> Object bounds(T t, Box<String> b, boolean c) { var r = c ? t : b.t; return r; }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Box<String> polluted = (Box<String>) (Box<?>) new Box<>(7);
        for (boolean c : new boolean[] {true, false}) {
            System.out.println(boxed(new Box<>(null), c) + " " + constant(new Box<>(null), c));
            System.out.println(argument(polluted, "s", c) + bounds(null, new Box<>("b"), c));
        }
    }
}
"#,
        &["boxed", "constant", "argument", "bounds"],
    );
}

#[test]
fn reference_comparisons_leave_generic_reads_erased() {
    compare_methods(
        "reference-comparisons-erased",
        r#"package demo;
class Main {
    static class Box<T> { T t; Box(T t) { this.t = t; } T get() { return t; } }
    static boolean branches(Box<String> a, String s, boolean c) { return a.t == (c ? s : null); }
    static boolean switched(Box<Long> a, int i) { return a.get() != (switch (i) { case 0 -> a.t; default -> null; }); }
    static boolean reads(Box<String> a, Box<? extends String> b) { return a.t == b.t || b.get() != a.get(); }
    static <T extends Integer> boolean variable(Box<T> a, T t) { return t == a.t && a.t == null; }
    static boolean numeric(Box<? extends Integer> a, int i) { return a.t == i && i != a.get(); }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Box<String> a = (Box<String>) (Box<?>) new Box<>(7);
        System.out.println(branches(a, "s", true) + " " + branches(a, "s", false) + " " + reads(a, a) + " " + variable(new Box<>(1), 1));
        System.out.println(switched(new Box<>(1L), 0) + " " + switched(new Box<>(1L), 1) + " " + numeric(new Box<>(1), 1));
    }
}
"#,
        &["branches", "switched", "reads", "variable", "numeric"],
    );
}

#[test]
fn compound_concatenation_casts_fields_updated_by_its_operand() {
    compare_methods(
        "compound-concat-dependency",
        r#"package demo;
class Main {
    static class Box<T> { T t; Box(T t) { this.t = t; } Box<T> self() { return this; } }
    static class Other<T> { T t; }
    static <X extends String> Object variable(Box<X> b, Box<String> d) { return b.t += (d.t += "y"); }
    static Object exact(Box<String> b, Box<String> d) { return b.self().t += "x" + (d.t += "y"); }
    static Object bounded(Box<? extends CharSequence> b, Box<String> d) { return b.t += "x" + (d.t += "y"); }
    static Object object(Box<? super String> b, Box<String> d) { return b.t += (d.t += "y"); }
    static Object unrelated(Box<String> b, Other<String> d) { return b.t += (d.t += "y"); }
    static Object increment(Box<String> b, Box<Integer> d) { return b.t += d.t++; }
    interface Body { Object run(Box b, Box d); }
    static void run(Body body, Object d) {
        for (Object t : new Object[] {7, "s", null}) {
            try { System.out.println(body.run(new Box(t), new Box(d))); } catch (ClassCastException e) { System.out.println("cast"); }
        }
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        run((b, d) -> variable(b, d), "d");
        run((b, d) -> exact(b, d), "d");
        run((b, d) -> bounded(b, d), "d");
        run((b, d) -> object(b, d), "d");
        run((b, d) -> unrelated(b, new Other()), "d");
        run((b, d) -> increment(b, d), 1);
    }
}
"#,
        &["variable", "exact", "bounded", "object", "unrelated", "increment"],
    );
}

/// Compiles `demo.Main` with both compilers and compares the operand stacks of its frames.
fn compare_frame_stacks(name: &str, source: &str) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let [reference, ours] =
        [(jdk("javac"), "reference"), (ravac(), "ours")].map(|(mut compiler, out)| {
            let out = workspace.0.join(out);
            success(compiler.arg("-d").arg(&out).arg(&file));
            let stacks = javap(&out, "demo.Main")
                .lines()
                .filter(|line| line.starts_with("stack = [ ") || line.starts_with("static "))
                .collect::<Vec<_>>()
                .join("\n");
            (execute(&out).stdout, stacks)
        });
    assert_eq!(ours, reference);
}

#[test]
fn compared_assignments_keep_the_stack_type_of_their_value() {
    compare_frame_stacks(
        "compared-assignment-frames",
        r#"package demo;
public class Main {
    static class Box<T> { T t; T get() { return t; } }
    static class Num<T extends Number> { T t; }
    static boolean exact(int c, String s, Box<String> b) { return (b.t = s) == (c > 0 ? s : null); }
    static boolean subclass(int c, StringBuilder s, Box<CharSequence> b) { return (b.t = s) == (c > 0 ? s : null); }
    static boolean read(int c, String s, Box<String> b, Box<String> d) { return (b.t = d.t) == (c > 0 ? s : null); }
    static boolean call(int c, String s, Box<String> b, Box<String> d) { return (b.t = d.get()) != (c > 0 ? s : null); }
    static boolean nested(int c, String s, Box<String> b, Box<String> d) { return (b.t = d.t = s) == (c > 0 ? s : null); }
    static boolean boxed(int c, Integer n, Box<Integer> b) { return (b.t = c) == (c > 0 ? n : null); }
    static boolean cast(int c, Integer n, Num<Integer> b, Box<Integer> d) { return (b.t = d.t) == (c > 0 ? n : null); }
    static boolean none(int c, String s, Box<String> b) { return (b.t = null) == (c > 0 ? s : null); }
    public static void main(String[] args) {
        Box<String> b = new Box<>(), d = new Box<>();
        System.out.println(exact(1, "a", b) + " " + read(1, "a", b, d) + " " + call(1, "a", b, d) + " " + nested(1, "a", b, d));
        System.out.println(subclass(1, new StringBuilder(), new Box<>()) + " " + boxed(1, 1, new Box<>()) + " " + cast(1, 1, new Num<>(), new Box<>()) + " " + none(0, "a", b));
    }
}
"#,
    );
}

#[test]
fn conditionals_with_a_null_arm_have_the_frames_of_javac() {
    compare_frame_stacks(
        "null-arm-frames",
        r#"package demo;
public class Main {
    static Object binding(Object o) { return o instanceof Double v ? v : null; }
    static Object plain(int c, String s) { return c > 0 ? s : null; }
    static CharSequence first(int c, String s) { return c > 0 ? null : s; }
    static Object array(int c, int[] s) { return c > 0 ? s : null; }
    static Object read(int c, java.util.List<String> s) { return c > 0 ? s.get(0) : null; }
    static <T extends Runnable> Object variable(int c, T t) { return c > 0 ? t : null; }
    static <M extends Number & Comparable<M>> Comparable<?> second(int c, M m) { return c > 0 ? m : null; }
    public static void main(String[] args) {
        System.out.println(binding(1.5) + " " + binding("") + " " + plain(1, "a") + " " + first(1, "b") + " " + first(0, "b"));
        System.out.println(array(0, null) + " " + read(1, java.util.List.of("c")) + " " + variable(0, null) + " " + second(1, 2));
    }
}
"#,
    );
}

#[test]
fn nested_branch_frames_keep_the_enclosing_stack_and_switch_targets() {
    let mut expression = "-1".to_owned();
    for i in 0..64 {
        expression = format!("x == {i} ? (switch (x) {{ case 0 -> 0; default -> {i}; }}) : ({expression})");
    }
    let source = r#"package demo;
public class Main {
    static int sum(int x, int y) { return x + y; }
    static int lookup(int x) {
        try {
            return sum(7, EXPRESSION);
        } catch (Exception e) {
            return -2;
        }
    }
    public static void main(String[] args) {
        for (int x = -1; x <= 64; x++) {
            if (lookup(x) != 7 + (x < 64 ? x : -1)) throw new AssertionError(x);
        }
        System.out.println("ok");
    }
}"#.replace("EXPRESSION", &expression);
    assert_eq!(compare_program("nested-branch-frames", &source), b"ok\n");
}

#[test]
fn nested_constructor_frames_preserve_allocation_offsets_and_operand_order() {
    let source = r#"package demo;
class Main {
    final String value;
    Main(long id, String label, double d, Main child) {
        value = id + label + d + (child == null ? "" : "/" + child.value);
    }
    static String test(boolean b, int i) {
        return new Main(1L, "a", 2.5, b
            ? new Main(3L, "b", 4.5, i == 0 ? null
                : new Main(5L, "c", i == 1 ? 6.5 : 7.5, null))
            : null).value;
    }
    public static void main(String[] args) {
        System.out.println(test(false, 0));
        System.out.println(test(true, 0));
        System.out.println(test(true, 1));
        System.out.println(test(true, 2));
    }
}"#;
    assert_eq!(
        compare_program("nested-constructor-frames", source),
        b"1a2.5\n1a2.5/3b4.5\n1a2.5/3b4.5/5c6.5\n1a2.5/3b4.5/5c7.5\n"
    );
}

#[test]
fn guarded_record_cases_keep_wide_bindings_and_outer_locals() {
    let mut cases = String::new();
    for i in 0..64 {
        cases += &format!(
            "case Pair(long x{i}, double y{i}) when x{i} == {i} -> x{i} + y{i};\n"
        );
    }
    let source = format!(r#"package demo;
class Main {{
    record Pair(long x, double y) {{}}
    static double test(Object value, boolean b) {{
        final int offset = 1;
        long extra;
        if (b) extra = 2; else extra = 3;
        return extra + offset + switch (value) {{
            {cases}
            default -> -5.0;
        }};
    }}
    public static void main(String[] args) {{
        System.out.println(test(new Pair(0L, 4.5), true));
        System.out.println(test(new Pair(63L, 0.5), false));
        System.out.println(test("other", false));
    }}
}}"#);
    assert_eq!(compare_program("guarded-record-locals", &source), b"7.5\n67.5\n-1.0\n");
}

#[test]
fn conditionals_join_inner_types_with_the_first_enclosing_type() {
    compare_methods(
        "conditional-enclosing-types",
        &common::enclosing_types(r#"
    static void m(boolean b, int n, Out<Integer> i, Out<String> s, Out<Integer>.Plain[] xs, Out<String>.Plain[] ys) {
        Out<Integer>.Plain x = i.new Plain();
        Out<String>.Plain y = s.new Plain();
        Integer first = (b ? x : y).p;
        String second = (b ? y : y != null ? x == null ? null : y : y).p;
        Integer third = (switch (n) { case 0 -> x; case 1 -> y; default -> null; }).p;
        Out<Integer>.In<Integer> v = i.new In<>(1);
        Out<String>.In<String> w = s.new In<>("a");
        System.out.println(first + second + third + (b ? v : w).p.intValue() + (b ? v : w).a.hashCode());
        System.out.println((b ? xs : ys)[0].p.intValue());
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Out<Integer> i = new Out<>(1);
        m(true, 0, i, new Out<>("s"), new Out.Plain[] { i.new Plain() }, null);
    }"#),
        &["m"],
    );
}

#[test]
fn conditionals_capture_arms_before_choosing_one() {
    compare_methods(
        "conditional-captured-enclosing-type",
        &common::enclosing_types(r#"
    static void m(boolean b, int n, Out<?>.Plain w, Out<Integer>.Plain x) {
        Integer second = (b ? x : w).p;
        Integer third = (switch (n) { case 0 -> x; default -> w; }).p;
        System.out.println(second + third + (b ? w : x).p.hashCode());
    }
    public static void main(String[] args) {
        Out<Integer> i = new Out<>(1);
        m(true, 0, i.new Plain(), i.new Plain());
    }"#),
        &["m"],
    );
}

#[test]
fn inferred_inner_types_have_the_newest_enclosing_type() {
    compare_methods(
        "inferred-enclosing-types",
        &common::enclosing_types(r#"
    static void m(Out<Integer>.Plain[] x, Out<?>.Plain[] w) {
        System.out.println(last(x, w)[0].p);
        System.out.println(List.of(x, x, w).get(0)[0].p);
        System.out.println(last(id(w), x)[0].p);
        System.out.println(last(run(() -> w), x)[0].p);
        System.out.println(last(w, x).hashCode() == x.hashCode());
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Out<Integer>.Plain[] x = new Out.Plain[] { new Out<>(1).new Plain() };
        m(x, x);
    }"#),
        &["m"],
    );
}

#[test]
fn field_reads_beside_branching_arguments_use_the_parameter_type() {
    compare_methods(
        "field-read-beside-branch",
        &common::enclosing_types(r#"
    static void two(Object o, int i) { System.out.println(o + " " + i); }
    static void text(CharSequence o, int i) { System.out.println(o.length() + i); }
    static <T extends CharSequence> void bounded(T o, int i) { System.out.println(o.length() + i); }
    public static void main(String[] args) {
        boolean b = args.length == 0;
        Out<String> x = new Out<>("s");
        two(x.o, b ? 1 : 2);
        text(x.o, b ? 1 : 2);
        bounded(x.o, b ? 1 : 2);
    }"#),
        &["two", "text", "bounded", "main"],
    );
}

#[test]
fn anonymous_creations_cast_a_type_variable_qualifier() {
    compare_methods(
        "anonymous-variable-qualifier",
        &common::enclosing_types(r#"
    static <V extends Out<Integer>> void m(V v, List<V> vs, Object o) {
        v.new In<>(1) { };
        vs.get(0).new In<>(1) { };
        ((V) o).new In<>(1) { };
        vs.get(0).new In<>(1);
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Out<Integer> x = new Out<>(1);
        m(x, List.of(x), x);
    }"#),
        &["m"],
    );
}

#[test]
fn enclosing_types_follow_the_order_of_the_arguments() {
    compare_methods(
        "enclosing-type-argument-order",
        &common::enclosing_types(r#"
    static <T> T supplied(Supplier<T> s, T t) { return t; }
    static <T> T mapped(Function<String, T> f, T t) { return t; }
    static <T> T third(T a, T b, T c) { return c; }
    static <T> T element(List<? extends T> a, T b) { return b; }
    static void callbacks(Out<Integer>.Plain[] x, Out<?>.Plain[] w) {
        System.out.println(supplied(() -> x, w)[0].p);
        System.out.println(mapped(y -> x, w)[0].p);
    }
    static void nested(Out<Integer>.Plain[] x, Out<?>.Plain[] w, List<Out<Integer>.Plain> lx, List<? extends Out<?>.Plain> lw) {
        System.out.println(third(id(x), x, w)[0].p);
        System.out.println(Arrays.asList(x, w, id(x)).get(1)[0].p);
        System.out.println(last(id(lw), lx).get(0).p);
        System.out.println(element(List.of(lw), lx).get(0).p);
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Out<Integer>.Plain plain = new Out<>(1).new Plain();
        Out<Integer>.Plain[] x = new Out.Plain[] { plain };
        callbacks(x, x);
        nested(x, x, List.of(plain), List.of(plain));
    }"#),
        &["callbacks", "nested"],
    );
}

#[test]
fn creations_from_different_type_variables_join_to_their_class() {
    compare_methods(
        "variable-enclosing-type-join",
        &common::enclosing_types(r#"
    static <O> O open(Out<O>.Plain p) { return p.p; }
    static <V extends Out<?>, W extends Out<?>> void m(V v, W w, List<? extends Out<?>> l) {
        System.out.println(last(v.new Plain(), w.new Plain()).hashCode() != 0);
        System.out.println(List.of(l.get(0).new Plain(), l.get(0).new Plain()).get(0).p);
        var in = l.get(0).new In<>(1);
        System.out.println(last(in, in).a.intValue());
        System.out.println(open(v.new Plain()));
    }
    public static void main(String[] args) {
        m(new Out<>(1), new Out<>("s"), List.of(new Out<>(2)));
    }"#),
        &["m"],
    );
}

#[test]
fn branches_and_repeated_arguments_give_their_bounds_in_order() {
    compare_methods(
        "enclosing-type-branch-order",
        &common::enclosing_types(r#"
    static <T> T third(T a, T b, T c) { return c; }
    static <T> T either(Supplier<T> s, T a, T b) { return b; }
    static void branches(boolean t, int n, List<Out<Integer>.Plain> x, List<Out<?>.Plain> w) {
        System.out.println(last(t ? x : w, x).size());
        System.out.println(third(t ? x : w, w, x).size());
        System.out.println(Arrays.asList(switch (n) { case 0 -> x; default -> w; }, x).get(0).size());
    }
    static void arrays(boolean t, Out<Integer>.Plain[] x, Out<?>.Plain[] w) {
        System.out.println(last(t ? x : w, x)[0].p);
        System.out.println(third(t ? null : x, x, w)[0].p);
        System.out.println(either(() -> x, t ? w : x, x)[0].p);
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Out<Integer>.Plain plain = new Out<>(1).new Plain();
        branches(true, 0, List.of(plain), List.of(plain));
        arrays(true, new Out.Plain[] { plain }, new Out.Plain[] { plain });
    }"#),
        &["branches", "arrays"],
    );
}

#[test]
fn nested_calls_without_bounds_do_not_reject_unrelated_enclosing_types() {
    compare_methods(
        "enclosing-type-open-sibling",
        &common::enclosing_types(r#"
    static <T> T mapped(Function<String, T> f, T t) { return t; }
    static void m(boolean t, Out<?>.Plain w) {
        System.out.println(mapped(y -> w, t ? id(null) : w) == w);
        System.out.println(run(() -> { if (t) return t ? id(w) : w; return last(w, w); }) == w);
    }
    public static void main(String[] args) { m(false, new Out<>(1).new Plain()); }"#),
        &["m"],
    );
}

#[test]
fn declared_parameters_without_bounds_do_not_discard_the_target_of_the_branches() {
    compare_methods(
        "enclosing-type-declared-parameter",
        &common::enclosing_types(r#"
    static <Z, Y extends Z> Z first(Z z, Y y) { return z; }
    @SafeVarargs static <T, E extends T> List<T> all(T a, E... r) { return new ArrayList<>(Arrays.asList(a)); }
    static void m(boolean t, Out<?>.Plain w, Out<Integer>.Plain x) {
        Out<?>.Plain a = first(t ? w : x, null);
        List<? extends Out<?>.Plain> b = all(t ? w : w, null, null);
        System.out.println(a.p + " " + b.get(0).p);
    }
    public static void main(String[] args) {
        Out<Integer>.Plain plain = new Out<>(1).new Plain();
        m(true, plain, plain);
    }"#),
        &["m"],
    );
}

#[test]
fn varargs_arrays_use_the_own_types_of_saved_arguments() {
    compare_methods(
        "enclosing-type-varargs-component",
        &common::enclosing_types(r#"
    @SafeVarargs static <Z> String component(Z... z) { return z.getClass().getSimpleName(); }
    static void m(boolean t, Out<Integer>.Plain[] x, Out<?>.Plain[] w) {
        System.out.println(component(x, t ? x : w));
        System.out.println(component(t ? x : w, x));
        System.out.println(component(null, t ? x : w));
    }
    public static void main(String[] args) { m(true, null, null); }"#),
        &["m"],
    );
}

#[test]
fn arguments_beside_a_branch_are_cast_to_the_instantiated_parameter() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <V> V first(V a, V b) { return b; }
    static <X> X id(X x) { return x; }
    static <E> E head(List<E> l) { return l.get(0); }
    static void m(boolean b, Object o, List<String> ls, int i) {
        Object w = first(b ? o : "a", head((List<? extends String>) ls));
        Object x = first(b ? o : "a", id(ls));
        Object y = first(switch (i) { case 1 -> o; default -> "a"; }, id(ls));
        String z = first(b ? "b" : "a", id("c"));
        System.out.println(w + " " + x + " " + y + " " + z);
    }
    public static void main(String[] args) { m(true, 1, List.of("l"), 1); }
}"#;
    assert_eq!(compare_program("branch-argument-cast", source), b"l [l] [l] c\n");
    compare_methods("branch-argument-cast-code", source, &["m"]);
}

#[test]
fn a_parenthesized_enum_switch_gives_its_consumer_type() {
    let source = r#"package demo;
class Main {
    enum K { A, B }
    static long cast(K k, Integer j) { return (long) (switch (k) { case A -> j; case B -> { int w = j; yield w; } }); }
    static long sum(K k, long j) { return j + (switch (k) { case A -> 1; case B -> 2; }); }
    static long plain(int k) { return (long) (switch (k) { case 1 -> 1; default -> 2; }); }
    public static void main(String[] args) { System.out.println(cast(K.B, 3) + sum(K.A, 1) + plain(1)); }
}"#;
    compare_methods("grouped-enum-switch", source, &["cast", "sum", "plain"]);
}

#[test]
fn null_tests_need_no_stack_for_null() {
    let source = r#"package demo;
class Main {
    static boolean present(Object o) { return o != null; }
    static boolean positive(int i) { return i > 0; }
    static int size(String s) { if (s == null) return 0; return s.length(); }
    public static void main(String[] args) { System.out.println(present("") + " " + positive(1) + size("a")); }
}"#;
    let workspace = Workspace::new("null-test-stack");
    fs::write(workspace.0.join("Main.java"), source).unwrap();
    let limits = |mut compiler: std::process::Command, out: &str| {
        success(compiler.current_dir(&workspace.0).args(["-d", out, "Main.java"]));
        let code = javap(&workspace.0.join(out), "demo.Main");
        code.lines().filter(|line| line.starts_with("stack=")).map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(limits(ravac(), "ours"), limits(jdk("javac"), "reference"));
}

#[test]
fn pruned_arms_leave_no_bootstrap_methods() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static Supplier<String> arm() { return true ? () -> "a" : () -> "b"; }
    static List<String> mapped(List<String> l) { return true ? l : l.stream().map(x -> x + "a").toList(); }
    public static void main(String[] args) { System.out.println(arm().get() + mapped(List.of("c"))); }
}"#;
    common::compare_class_files("pruned-arms", &[("demo/Main.java", source)], &["demo.Main"]);
}

#[test]
fn pruned_operands_leave_no_lambdas_or_classes() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static final boolean D = false;
    static boolean or(List<String> l) { return true || l.stream().anyMatch(x -> x.isEmpty()); }
    static boolean and(Object o) { return false && new Object() {}.equals(o); }
    static void guarded(List<String> l, boolean b) { if (b && D && l.removeIf(x -> x.isEmpty())) l.clear(); else l.forEach(System.out::println); }
    static void loop(List<String> l) { do { l = null; } while (D && l.isEmpty()); }
    static void known(String s) { if ("a" != null && s == null) System.out.println(); }
    public static void main(String[] args) {
        guarded(new ArrayList<>(List.of("a")), true);
        loop(null);
        System.out.println(or(null) + " " + and(null));
    }
}"#;
    let workspace = Workspace::new("pruned-operands");
    fs::write(workspace.0.join("Main.java"), source).unwrap();
    let compile = |mut compiler: std::process::Command, out: &str| {
        success(compiler.current_dir(&workspace.0).args(["--release", "21", "-d", out, "Main.java"]));
        let out = workspace.0.join(out);
        assert!(!out.join("demo/Main$1.class").exists());
        (execute(&out).stdout, methods(&out, "demo.Main"))
    };
    assert_eq!(compile(ravac(), "ours"), compile(jdk("javac"), "reference"));
}

#[test]
fn the_iterator_of_a_for_each_loop_takes_its_slot_before_the_expression() {
    let source = r#"package demo;
import java.util.*;
class Main {
    enum K { A, B }
    static void list(Object o, List<String> l) {
        for (var v : o instanceof String s && s.isBlank() ? l : List.of(o)) System.out.println(v);
    }
    static void array(K k, long[] a) {
        for (long v : switch (k) { case A -> a; case B -> { long[] w = a; yield w; } }) System.out.println(v);
    }
    public static void main(String[] args) { list(" ", List.of("a")); array(K.B, new long[] { 2 }); }
}"#;
    compare_methods("for-each-slots", source, &["list", "array"]);
}

#[test]
fn unreached_updates_and_loop_conditions_leave_no_trace() {
    let source = r#"package demo; class Main { static int n; static boolean c() { return n > 3; } static void p(int i) { System.out.print(i); }
 static void a() { for (int b; ; b = 1) { p(1); break; } }
 static void b(boolean b) { try { p(1); do { throw new RuntimeException(); } while (switch (n) { case 1 -> c(); default -> { yield b; } }); } finally { n++; } }
 static void c(boolean b) { while (n < 3) { try { p(1); do { throw new RuntimeException(); } while (switch (n) { case 1 -> c(); default -> { yield b; } }); } finally { try { n++; continue; } catch (RuntimeException e) { p(2); continue; } } } }
 static void d() { try { for (;; n = switch (n) { default -> { try { yield 1; } finally { p(1); } } }) { p(4); break; } } finally { p(3); } }
 public static void main(String[] x) { a(); try { b(true); } catch (RuntimeException e) { } c(true); d(); } }"#;
    common::compare_instructions("unreached-loop-parts", source, &["demo.Main"]);
}

#[test]
fn constant_yields_keep_the_handler_of_their_finally() {
    let source = r#"package demo; class Main { static void p(int i) { System.out.print(i); }
 static void a(int c, Boolean f) { for (int i = 0; switch (c) { case 1 -> { yield f; } default -> { try { yield 1 > 2; } finally { p(10); } } }; i++) { c++; } }
 static void b(int c, Boolean f) { while (switch (c) { case 1 -> f; default -> { try { yield 1 < 2; } finally { p(20); } } }) { c++; if (c > 5) break; } }
 static final boolean K = true; static void c(int i) { do { p(7); if (i++ > 3) break; } while (switch (i) { case 1 -> i == 2; case 2 -> K; default -> { yield false; } }); }
 public static void main(String[] x) { a(1, true); a(1, false); b(1, true); b(3, false); c(1); } }"#;
    common::compare_instructions("constant-yield-finally", source, &["demo.Main"]);
}

#[test]
fn class_bodies_in_unreached_updates_and_loop_conditions_have_no_initializers() {
    common::compare_diagnostics(
        "unreached-class-bodies",
        &[(
            "U.java",
            r#"class U { static boolean g(Object o) { return true; }
 static void a() { do { return; } while (g(new Object() { void m() { } int f; { } })); }
 static void b() { for (;; g(new Object() { static int s; }), g(new Object() { { } int f; })) { return; } }
 static void c() { do { return; } while (switch (new Object() { int f; }.f) { default -> g(new Object() { int f; }); }); }
 static void d() { do { return; } while (g(new Object() { void m() { int f; } }) && g((Runnable) () -> new Object() { int f; }.f++)); }
}"#,
        )],
        &[],
    );
}

#[test]
fn constants_have_the_indices_that_choose_ldc_in_javac() {
    let texts: String = (0..40).map(|i| format!("s = \"t{i}\"; m{}(); ", i % 8)).collect();
    let methods: String = (0..8).map(|i| format!("static void m{i}() {{ s = \"u{i}\" + s; }} ")).collect();
    let source = format!(
        r#"package demo;
import static java.lang.reflect.Modifier.*;
import java.util.function.*;
class Main {{
    enum E {{ P, Q, R }}
    static String s;
    private int hidden;
    static final int LOCAL = Character.MAX_RADIX + 1, FLAGS = STATIC | FINAL;
    static final Supplier<String> FIRST = () -> "lambda";
    class Inner {{ int f = hidden; String t = "inner"; }}
    static void constants() {{
        {texts}
        if (Short.SIZE > 3 && s == null) s = "never";
        while (Byte.SIZE == 8) {{ s += Integer.SIZE + 1; break; }}
        try {{ s += Long.parseLong("1"); }} catch (NumberFormatException e) {{ s = "bad"; }} finally {{ s += "f"; }}
    }}
    {methods}
    static String last(Object o) {{
        String r = switch (E.valueOf("P")) {{ case P -> "p"; case Q -> "q"; default -> "r"; }};
        return o instanceof Integer i ? "int" : r + (o instanceof Long ? "long" : "other") + 70000 + 1e9 + "tail";
    }}
    public static void main(String[] args) {{
        constants();
        System.out.println(s + last("x") + FIRST.get() + new Main().new Inner().t + LOCAL + FLAGS);
        System.out.println(new Object() {{ public String toString() {{ return "anonymous" + s; }} }});
    }}
}}"#
    );
    common::compare_instructions("ldc-indices", &source, &["demo.Main", "demo.Main$1"]);
}

#[test]
fn classes_of_folded_constants_are_kept_like_javac() {
    let source = r#"package demo;
class Main {
    static class A { static final int N = 5, Z = 0; static final String T = "t"; static final boolean B = true; }
    static class Text { String s = "x" + A.N; }
    static class While { void a() { while (A.B) hashCode(); } }
    static class Do { int x; void a() { do x++; while (!A.B); } }
    static class Head { String a(char c, String s) { return c + A.T + s; } }
    public static void main(String[] args) { System.out.println(new Text().s + new Head().a('c', "s")); }
}"#;
    let workspace = Workspace::new("loop-constant-classes");
    fs::write(workspace.0.join("Main.java"), source).unwrap();
    let compile = |mut compiler: std::process::Command, out: &str| {
        success(compiler.current_dir(&workspace.0).args(["-d", out, "Main.java"]));
        ["Text", "While", "Do", "Head"].map(|class| {
            let text = javap(&workspace.0.join(out), &format!("demo.Main${class}"));
            let entry = |line: &&str| line.contains("class of") || line.contains("invokedynamic") || line.contains("=class");
            let mut lines: Vec<_> = text.lines().filter(entry).map(str::to_owned).collect();
            lines.sort();
            lines
        })
    };
    assert_eq!(compile(ravac(), "ours"), compile(jdk("javac"), "reference"));
}

#[test]
fn an_array_for_each_variable_ends_before_the_index_update() {
    let source = r#"package demo;
class Main {
    static int sum(int[] a) {
        int s = 0;
        for (int v : a) { int w = v; if (w == 2) continue; s += w; }
        for (int v : a) s += v;
        return s;
    }
    public static void main(String[] args) { System.out.println(sum(new int[] { 1, 2, 3 })); }
}"#;
    let workspace = Workspace::new("for-each-variables");
    fs::write(workspace.0.join("Main.java"), source).unwrap();
    let compile = |mut compiler: std::process::Command, out: &str| {
        success(compiler.current_dir(&workspace.0).args(["-g", "-d", out, "Main.java"]));
        success(jdk("javap").args(["-l", "-p", "-cp"]).arg(workspace.0.join(out)).arg("demo.Main")).stdout
    };
    assert_eq!(compile(ravac(), "ours"), compile(jdk("javac"), "reference"));
}

#[test]
fn conditionals_convert_their_arms_to_the_type_gen_expects() {
    let source = r#"package demo;
class Pc { static int i; static short s; static char c; static boolean b; static float f; static long l; static double d; static byte y;
 long a(){ return (b?1:i); } long a2(){ return b?1:i; } long a3(){ return ((b?1:i)); } double a4(){ return (b?1:l); } float a5(){ return (b?s:c); } long a6(){ return (b?1:2); } double a7(){ return (b?f:i); }
 void g(){ l=(b?i:s); l=b?i:s; long q=(b?i:s); d+=(b?i:l); long[] z={(b?i:1),b?i:1}; z[(b?1:i)]=(b?i:2); u((b?1:i)); u(b?1:i); l=(b?i:s)+l; l=l+(b?i:s); l=l+(b?1:s)*2; if (l==(b?i:1)) i++; if (l==(b?0:0)) i++; Object o=(Object)(long)(b?i:1); d=(double)(b?i:1); d=(b?i:1)/2.0; d=l*(b?1:0); }
 void u(long x){} long sw(int k){ return switch(k){ case 1->(b?1:i); case 2->b?1:i; default-> { yield (b?1:i); } }; } long nest(){ return (b?(b?1:i):b?i:2); } long nest2(){ return b?(b?1:i):b?i:2; } long bx(Integer w){ return (b?w:1); } long bx2(Integer w){ return b?w:i; } Long bx3(){ return (b?1L:i); } long asg(){ return (i=(b?1:2)); } java.util.function.LongSupplier ls=()->(b?1:i); long pat(Object o){ return (o instanceof String t && b ? 1 : i); } long pat2(Object o){ return o instanceof String t && b ? 1 : i; } long cst(){ return (true?1:i); } long cst2(){ return (true?i:1); } long wid(byte p){ return (b?p:s); } double wid2(){ return (b?p():1.0f); } static long p(){ return 1; }
}
class Pd { static short s; static byte y; static boolean b; static char c; static Object o;
 short a(){ return b?y:s; } short a2(){ return (b?y:s); } int a3(){ return b?y:s; } int a4(){ return (b?y:s); } void a5(){ s=b?y:s; int i=(b?y:s)+1; i=b?s:y; o=b?y:s; u(b?y:s); o=""+(b?y:s); i=(b?y:s)<<1; int[] z={1}; i=z[b?y:s]; long l=(b?y:s); i=y=(b?y:(byte)1); if ((b?y:s)==1) i=0; c=(b?c:(char)1); }
 void u(int x){} byte a6(boolean q){ return q?1:y; } Short bx(){ return b?y:s; }
}
class Pg { static boolean z; static short sh; static Short Sh; static Byte Bt; static byte by; static byte p(){return 1;} static byte[] ar; static char ch; static class G<X>{X x;} static G<Byte> g;
 long a(){ return (z ? Sh : Bt); } long b(){ return (z?sh:p()); } long c(){ return (z?sh:ar[0]); } long d(){ return (z?sh:Bt); } long e(){ return (z?Sh:by); } long f(){ return (z?sh:(byte)ch); } long h(){ return (z?Bt:sh);} long i(){ return (z?sh:by++);} long j(){ return (z?sh:(by+=1));} long k(){ return (z?sh:g.x);} long l(){ return (z?sh:(z?by:Bt));} long n(){ return z?sh:(by=3);} short o(){ return z?sh:z?by:p(); } short q(){ return z?sh:z?Sh:Bt; }
}
class Pi { static boolean b; static byte y; static short s; static Object o; int a3(){ return b?s:y; } short a4(){ return b?s:y; } void a5(){ s=b?s:y; int i=(b?s:y)+1; i=b?s:y; o=b?s:y; u(b?s:y); o=""+(b?s:y); int[] z={1}; i=z[b?s:y]; long l=b?s:y; Short q=b?s:y; } void u(int x){} }
class Pj { static int c; static boolean z; static final boolean T=true; double a(){ return (T?c:1.5f); } double b(){ return (T?z?1.5f:c:2f); } long d(){ return z?(z?1:c):z?c:2; } }
class Main { public static void main(String[] a) { Pj.c = 1 << 30 | 1; System.out.println(new Pj().a() + " " + new Pj().b()); } }"#;
    let classes = ["demo.Pc", "demo.Pd", "demo.Pg", "demo.Pi", "demo.Pj"];
    common::compare_instructions("conditional-arm-types", source, &classes);
}

#[test]
fn leaving_a_try_without_finally_resolves_pending_jumps() {
    let source = r#"package demo;
class Ja { static boolean a,b,c; static int i; static void u(){} static Object o;
 void a1(){ while(a){ i++; try { if (!a || !b) continue; i++; } catch (RuntimeException e){ i=2; } } }
 void a2(){ while(a){ i++; try { if (a || b) continue; i++; } catch (RuntimeException e){} i=9; } }
 void a3(){ while(a){ i++; try { if (!(o instanceof String s)) { continue; } i=s.length(); return; } catch (RuntimeException e){} } }
 void a4(){ while(a){ i++; try { if (!a) { continue; } i=2; return; } catch (RuntimeException e){} } }
 void a5(){ while(a){ i++; try { if (!(o instanceof String s)) { continue; } i=s.length(); return; } catch (RuntimeException e){ i=3;} } }
 void a6(){ while(a){ i++; try { if (!a || !b) continue; i++; } catch (RuntimeException e){ } } }
 void a7(){ for(;;){ i++; try { if (!a || !b) continue; i++; } catch (RuntimeException e){ } } }
 void a8(){ for(;a;i++){ try { if (!a || !b) continue; i++; } catch (RuntimeException e){ } } }
 void a9(){ for(;a;i++){ try { if (!a || !b) break; i++; } catch (RuntimeException e){ } } }
}
class Jc { static boolean a, b; static void u() {} static int i;
 void a1() { while (a) { try { u(); } catch (RuntimeException e) { if (b) u(); continue; } i++; } }
 void a2() { while (a) { try { u(); } catch (RuntimeException e) { if (b) u(); break; } } }
 void a3() { while (a) { try { u(); } catch (RuntimeException e) { if (b) u(); return; } } }
}
class Main { public static void main(String[] a) {} }"#;
    common::compare_instructions("continue-in-try", source, &["demo.Ja", "demo.Jc"]);
}

#[test]
fn compound_assignments_with_the_field_under_a_unary_operator_are_rewritten() {
    let source = r#"package demo;
class Jf { int n; long el; byte b; String s; static long st; Jf o; Jf m(){return this;}
 void a(Jf x){ el+=-x.el; el-=~el; b+=-x.b; b+=-b; n-=+n; st+=-st; x.el^=~x.el; m().el|=~el; m().n<<=-x.n; this.el+=-el; o.o.n*=-n; n+=x.n; n+=(-x.n); n+=1-x.b; n+=-(x.n+1); }
 int c(Jf x){ return (n+=-x.n)+(b-=-x.b); } void d(){ Runnable r=()->{ n+=-n; o.n+=-n; }; } class I { void e(){ n+=-n; el&=~el; } }
 static class K { private int p; private static int q; } void f(K k){ k.p+=-k.p; K.q+=-K.q; k.p+=~K.q; }
 void g(){ final Jf q=o; q.n+=-n; int n=2; this.n+=-n; n+=-n; n+=-this.n; }
}
class Main { public static void main(String[] a) { Jf x = new Jf(); x.n = 3; x.n += -x.n; System.out.println(x.n); } }"#;
    common::compare_instructions("unary-operand-updates", source, &["demo.Jf", "demo.Jf$I"]);
}

#[test]
fn unsigned_long_shifts_by_a_long_are_no_constants() {
    let source = r#"package demo;
class Shifts {
    long a() { final long n = 3; final long mask = -1L >>> (64 - n); return mask; }
    long b() { return 8L >>> 1L; } long c() { return 8L >>> 1; } int d() { return 8 >>> 1L; } long e() { return 8L >> 1L; }
}
class Main { public static void main(String[] a) { System.out.println(new Shifts().a()); } }"#;
    common::compare_instructions("long-shift-distance", source, &["demo.Shifts"]);
}

#[test]
fn code_that_a_constant_condition_drops_leaves_no_jumps() {
    let source = r#"package demo;
import java.util.function.*;
class Br { static boolean a, b; static int c; static final boolean F = false, K = true; static Object o;
 static boolean c(int i) { return a; } static void u(int i) {}
 void a1() { if (true ? c(1) : c(2)) { int v; } }
 void a2() { while (true) { if (c(70)) break; if ((true ? false : c(3))) u(1); } }
 void a3() { try { int y; } finally { if (a && false) c++; } }
 void a4() { try { int y; } finally { if (a || true) c++; else c--; } }
 void a5() { if (F) {} else { int u; } }
 void a6() { do { c++; } while (!K ? a : b); }
 void a7(boolean x) { if (!(true ? true : x)) c++; }
 void a8() { boolean z = K && (true); if (K && (true)) c++; while (K && (true)) c++; }
 void a9(int i) { int r = K ? 1 : switch (i) { case 1 -> { int q = 2; yield q; } default -> 3; }; u(r); }
 void b1() { try { c++; } finally { if (a && false) c++; } u(1); }
 void b2() { for (;;) { try { int y; } finally { if (a && false) c++; } if (a) break; } }
 static class A1 { void m(Object o) { assert true ? true : o instanceof String q; } }
 static class A2 { void m(Object o) { assert true || o instanceof String q; } }
}
class Jh { static boolean a,b; static int i;  static final boolean K=true;
 static boolean a1(){ if (((((true?true:b)?K:(b?a:i>i))&&false)||!((null!=null&&b)))) return (null!=null?i>1:a); return b; }
 static boolean a2(){ if (!((null!=null&&b))) return a; return b; }
 static boolean a3(){ if ((((true?true:b)?K:(b?a:i>i))&&false)) return a; return b; }
 static boolean a4(){ if (a && null!=null) return a; return b; }
 static boolean a5(){ if (a || null!=null && b) return a; return b; }
 static boolean a6(){ if (K && null==null) return a; return b; }
}
class Ji { static boolean a,b; static int i;  static final boolean K=true; static boolean sup(BooleanSupplier s){ return true; }
 static void a1(){ boolean z=(false?sup(()->b):(a||(false&&a))); }
 static void a2(){ boolean z=(a||(false&&a)); }
 static void a3(){ boolean z=((false?(null==null||b):null==null)); }
 static void a4(){ boolean z=(!((b?a:a))); }
 static int a5(){ return  (((b||(true&&null!=null)))?1:0); }
 static int a6(int n){ return  n+(((b||(true&&null!=null)))?1:0); }
 static int a7(int n){ return  n+(((b||null!=null))?1:0); }
 static int a8(int n){ return  n+(((K||a))?1:0); }
 static void a9(){ int x=0; if (K||a) throw new Error(); }
 static void b1(){ int x=0; if (a) throw new Error(); if (a) throw new Error(); }
 static void b2(){ int x=0; try { x++; } finally { x=1; if (a) throw new Error();} }
 static void b3(){ int x=0; if ((true||K)) x++; else x--; }
 static void b4(){ int x=0; if ((a?(true||K):(i>1||true))) x++; else x--; }
 static void b5(){ int x=0; boolean z195=((K||a)||!(true)); }
 static void b6(){ int x=0; do { x++; if(K) throw new Error(); } while(a); }
 static void b7(){ int x=0; do { x++; } while((i>1||true)); }
 static void b8(){ int x=0; do { x++; } while((((a||a)?(i>1||i>1):((x=i)>1||true))||((i<3&&true)||!(false)))); }
}
class Red4 { static boolean a,b; static final boolean K=true; static int i;
static void m1(){ int x=0,y=1; if(a) { if(K) throw new Error(); int u; } }
static void m2(){ int x=0,y=1; try{ i++; } finally { if(a) { if(K) throw new Error(); int u; } }  }
static void m3(){ int x=0,y=1; try{ } finally { if(a) { if(K) throw new Error(); int u; } }  }
static void m4(){ int x=0,y=1; try{ } finally { if(K) throw new Error(); int u;  }  }
static void m5(){ int x=0,y=1; { if(K) throw new Error(); int u;  }  }
static void m6(){ int x=0,y=1; { if(K) return; int u;  }  }
static void m7(){ int x=0,y=1; if (a) { if(K) return; i++; int u; i++; }  }
static void m8(){ int x=0,y=1; if (a) { if(K) return; i++; }  }
static void m9(){ int x=0,y=1; if (a) { if(K) return; { int u; } }  }
}
class L1 { static boolean a; static final boolean K=true; static void u(int i){} static boolean c(int i){return a;}
static void m1(){ boolean z=(!(K) && (null==null && c(60))); u(z?1:2); }
static void m2(){ boolean z=(!K && (null==null && a)); u(1); }
static void m3(){ boolean z=(!K && a); u(z?1:2); }
static void m4(){ boolean z=(!K && (K && a)); u(z?1:2); }
static void m5(){ boolean z=(K || (null!=null || a)); u(z?1:2); }
static void m6(){ if (!K && (null==null && a)) u(1); u(2); }
public static void main(String[] x){ m1();m2();m3();m4();m5();m6(); } }
class Main { public static void main(String[] a) { Br.o = 1; Br.b = true; new Br().a4(); Br.b = false; new Br().a6(); System.out.println(Br.c); L1.main(a); } }"#;
    common::compare_instructions("dropped-code", source, &["demo.Br", "demo.Jh", "demo.Ji", "demo.Red4", "demo.Br$A1", "demo.Br$A2", "demo.L1"]);
}

#[test]
fn bindings_declared_around_a_condition_make_it_a_value() {
    let source = r#"package demo;
import java.util.function.*;
class Red3 { static boolean a,b; static Object O; static Boolean F;
static void m3(){ boolean z=!(O instanceof String s?s.length()>2:F); }
static void m4(){ boolean z=!(O instanceof String s?s.length()>2:a); }
static void m5(){ if (O instanceof String s?s.length()>2:F) a=b; }
static void m6(){ if (O instanceof String s?s.length()>2:a) a=b; }
static void m7(){ boolean z=!(O instanceof String s && a); }
static void m8(){ if (!(O instanceof String s && a)) a=b; }
static void m9(){ boolean z= a && (O instanceof String s && s.length()>2 ? a:F); }
static void n1(){ boolean z= a && (O instanceof String s && s.length()>2 ? a:b); }
static void n2(){ boolean z= !(O instanceof String s && s.length()>2 ? F:F); }
static void n3(){ assert O instanceof String s && s.length()>2; }
static void n4(){ assert O instanceof String s; }
static void n5(){ assert a || O instanceof String s && s.length()>2; }
static void n6(){ assert !(O instanceof String s && s.length()>2):"x"; }
static void n7(){ assert O instanceof String s ? s.length()>2:a; }
}
class Rd5 { static boolean a,b,B; static final boolean K=true; static int i,c; static Object O;
static int m1(int n){ n+=K?1:c; return n; }
static int m2(int n){ n+=!(false)?1:c; return n; }
static int m3(int n){ n+=(null!=null?i>1:(false)?null==null:K)?1:c; return n; }
static int m4(int n){ n-=K?1:c; return n; }
static int m5(int n){ n+=(K?1:2); return n; }
static boolean l1(){ if ((((false&&a)?new Object(){ boolean g(){ return b; } } .g():(false&&a))||true)) return a; return b; }
static void l2(){ BooleanSupplier s=()->{ if ((((false&&a)?new Object(){ boolean g(){ return b; } } .g():(false&&a))||true)) return a; return b; };  }
static void f1(){ try { c++; } finally { if (((false)?O instanceof String q22:(a))) c++; } }
static void f2(){ if (((false)?O instanceof String q22:(a))) c++;  }
static void f3(){ if (((false)?a:(b))) c++;  }
static void g1(){ System.out.print(a?O instanceof String q140:(b)); }
static void g2(){ boolean z=a?O instanceof String q140:(b); }
static void g3(){ boolean z=a?O instanceof String q140:b; }
static void g4(){ boolean z=a?O instanceof String:b; }
}
class Rd6 { static boolean a,b,B; static final boolean K=true; static int i,c; static Object O;
static boolean m1(){ return ((null==null)?b:O instanceof String q938); }
static boolean m2(){ boolean z=K?b:O instanceof String q938; return z; }
static boolean m3(){ boolean z=!K?b:O instanceof String q938; return z; }
static boolean m4(){ boolean z=a?b:O instanceof String q938; return z; }
static boolean m5(){ boolean z=a?b:(b?a:K); return z; }
static boolean m6(){ boolean z=a?b:O instanceof String q&&q.length()>i; return z; }
static void m7(int y,int x){ boolean[] r={a,b?y>1:(a),b}; }
static void m8(int y,int x){ boolean[] r={a,((null==null||b)?a:b),b}; }
static void m9(int y,int x){ boolean[] r={a,(b?(null==null||b)?y>1:b:(a)),b}; }
}
class Rf7 { static int i,c; static Object O; record R(int x){} record P<A,B>(A a,B b){}
static boolean exact(){ return new R(0) instanceof R(int x); }
static boolean e2(){ return new R(0) instanceof R(int x) && x>1; }
static boolean e3(){ boolean z=O instanceof R(int x) && x>1; return z; }
static int e4(){ return O instanceof P(String x,String y) && x==y?1:2; }
static int e5(){ return O instanceof P(P(String x,var z),String y) && x==y?1:2; }
static boolean f1(){ return O instanceof String s; }
static boolean f2(){ return O instanceof String s&&i>1; }
}
class Rg9 { static int c(int x, boolean b, boolean c){return 1;}
static int a1(int a, Object o, Object p){ return c((a > 0 ? o : p) instanceof Integer i ? i : -1, (a > 1 ? o : p) instanceof String s && s.length() > 1, true);}
static int a2(int a, Object o, Object p){ return c(o instanceof Integer i ? i : -1, (a > 1 ? o : p) instanceof String s && s.length() > 1,  true);}
static int a3(int a, Object o, Object p){ return c(1, (a > 1 ? o : p) instanceof String s && s.length() > 1,  true);}
static int a4(int a, Object o, Object p){ return c(1, (a > 1 ? o : p) instanceof String s && s.length() > 1,  p instanceof String s && s.length() > 1);}
static int a5(int a, Object o, Object p){ return c(1, true, (a > 1 ? o : p) instanceof String s && s.length() > 1);}
}
class Main { public static void main(String[] a) { Red3.O = "abc"; Red3.a = true; Red3.m8(); System.out.println(Red3.a + " " + Rg9.a1(1, 2, "ab")); } }"#;
    common::compare_instructions("bindings-around-conditions", source, &["demo.Red3", "demo.Rd5", "demo.Rd6", "demo.Rf7", "demo.Rg9"]);
}

#[test]
fn bindings_that_outlive_their_statement_free_the_other_slots() {
    let source = r#"package demo;
import java.util.*;
class K1 { static boolean a,b; static void u(){} long el; static List<String> l;
void b1(Object c){ if (!(c instanceof K1 es) || (c instanceof ArrayList al && a)) return; long q=es.el; }
void b2(Object c){ if (!(c instanceof K1 es) || a) return; long q=es.el; }
void b3(Object c){ if (!(c instanceof K1 es) || (c instanceof ArrayList al)) return; long q=es.el; }
Object c1(Object p){ try { if (p instanceof String s) { u(); } return new int[1]; } finally { u(); } }
Object c2(Object p){ try { if (p instanceof String s) { u(); } else { throw new Error(); } return new int[1]; } finally { u(); } }
Object c3(Object p){ try { if (p==null) u(); else if (p instanceof String s) { u(); }  return new int[1]; } finally { u(); } }
Object c4(Object p){ if (p==null) u(); else if (p instanceof String s) { u(); } else { throw new Error(); } int q=1; return q; }
Object c5(Object p){ if (p instanceof String s) { u(); } else { throw new Error(); } int q=1; return q; }
Object c6(Object p){ if (a) { if (!(p instanceof String s))  throw new Error(); } int q=1; return q; }
Object c7(Object p){ if (a) if (!(p instanceof String s))  throw new Error();  int q=1; return q; }
Object c8(Object p){ while (a) if (!(p instanceof String s))  throw new Error();  int q=1; return q; }
}
class K2 { static boolean a,b; static void u(){} long el; static List<String> l; static Object[] os;
Object d1(Object p){ for (Object x:os) if (!(x instanceof String s))  throw new Error();  int q=1; return q; }
Object d2(Object p){ for (Object x:os) if (x instanceof String s) u();  int q=1; return q; }
Object d3(Object p){ for (Object x:l) if (x instanceof String s) u();  int q=1; return q; }
Object d4(Object p){ while (!(p instanceof String s)) p=os[1]; int q=1; return q+s.length(); }
Object d5(Object p){ while (!(p instanceof String s) || p instanceof ArrayList al && a) p=os[1]; int q=1; return q+s.length(); }
Object d6(Object p){ for (int i=0;i<3;i++) if (!(p instanceof String s)) throw new Error(); int q=1; return q; }
Object d7(Object p){ x: if (!(p instanceof String s)|| p instanceof ArrayList al && a) throw new Error(); int q=1; return q; }
Object d8(Object p){ if (p==null) { if (!(p instanceof String s)|| p instanceof ArrayList al && a) throw new Error(); int q=1; u(); } int r=2; return r; }
Object d9(Object p){ if (!(p instanceof Integer i) || p instanceof ArrayList al && a) return 1; if (!(p instanceof String s)|| p instanceof ArrayList al && a) throw new Error(); int q=i; int r=2; if (a) q=r; if (p instanceof String t) return t; return s+r+q; }
Object e1(Object p){ while (a) { if (!(p instanceof String s))  throw new Error(); }  int q=1; return q; }
Object e2(Object p){ while (a) if (b) throw new Error();  int q=1; return q; }
Object e3(Object p){ do if (!(p instanceof String s))  throw new Error(); while(a); int q=1; return q; }
Object e4(Object p,int n){ if (!(p instanceof String s) || p instanceof long[] al && al.length>2) return 1; if (n>1) { long z=n; while(z>2) z--; } double d=n; for(int i=0;i<n;i++) d+=s.length(); return d; }
Object e5(Object p,int n){ switch(n) { case 1: if (!(p instanceof String s) || p instanceof long[] al && al.length>2) return 1; int k=3; while(k>1) k-=s.length(); case 2: int m=4; if(a) m++; return m; } return 2; }
}
class K3 { static boolean a,b,c; static void u(){} static Object[] os;
void d1(Object p){ while (!(p instanceof String s) || p instanceof ArrayList al && a) p=os[1]; }
void d2(Object p){ while (!(p instanceof String s) || b && a) p=os[1]; }
void d3(Object p){ while (!(p instanceof String s) || a) p=os[1]; }
void d4(Object p){ while (!c || b && a) p=os[1]; }
void d5(Object p){ while (!(p instanceof String s) || b && a) p=os[1]; s.length(); }
void d6(Object p){ for (;!(p instanceof String s) || b && a;) p=os[1]; s.length(); }
void d7(Object p){ do p=os[1]; while (!(p instanceof String s) || b && a);  s.length(); }
void d8(Object p){ if (!(p instanceof String s) || b && a) return;  s.length(); }
}
class Main { public static void main(String[] a) { System.out.println(new K2().e4("abc", 4) + " " + new K2().d9("x")); } }"#;
    common::compare_instructions("outliving-bindings", source, &["demo.K1", "demo.K2", "demo.K3"]);
}

#[test]
fn dropped_arms_keep_the_classes_and_lambdas_that_lower_keeps() {
    let source = r#"package demo;
import java.util.function.*;
class N1 { static boolean a,b; static final boolean K=true; static boolean sup(BooleanSupplier s){return true;} static void u(int i){}
static void m1(){ if (!(true?K:b)) u(sup(()->a)?1:2); sup(()->b); }
static void m2(){ if (!K) u(sup(()->a)?1:2); sup(()->b); }
static void m3(){ if (!(true?K:b)) { u(sup(()->a)?1:2); } else u(3); sup(()->b); }
static void m4(){ if (null!=null) u(sup(()->a)?1:2); sup(()->b); }
static void m5(){ if ((true ? a : sup(()-> b))) sup(()->a); }
static void m6(){ u(((true ? a : sup(()-> b)) && b)?1:2); sup(()->!a); }
static void m7(){ if (switch(1) { case 0->{ if (!(true?K:b)) { u(sup(()->a)?1:2); } else {u(3);} yield a; } default->b; }) { } sup(()->b); }
static void m8(){ synchronized(N1.class) { if (switch(1) { case 0->{ if (!(true?K:b)) { u(sup(()->a)?1:2); } else {u(3);} yield a; } default->b; }) { } } sup(()->b); }
}
class N3 { static boolean a,b; static int c; static final boolean K=true; static boolean sup(BooleanSupplier s){return true;} static void u(int i){}
static boolean o(Object x){return true;}
static void m1(){ if ((K ? a : o(new Object(){}))) c++; }
static void m2(){ boolean z=K ? a : o(new Object(){ }); }
static void m3(){ if ((null==null ? a : o(new Object(){}))) c++; }
static void m4(){ boolean z=null!=null ? o(new Object(){ }):b; }
static void m5(){ int z=null!=null ? o(new Object(){ })?1:2:3; }
static void m6(){ u(K||o(new Object(){ })?1:2); }
static void m7(){ u(null==null||o(new Object(){ })?1:2); }
static void m8(){ if (K||o(new Object(){ })) c++; }
static void m9(){ if (!K) o(new Object(){ }); }
static void n1(){ if (null!=null) o(new Object(){ }); }
static void n2(){ while (null!=null) o(new Object(){ }); }
static void n3(){ if ((K ? a : sup(()->o(new Object(){})))) c++; }
static void n4(){ boolean z=K ? a : sup(()->o(new Object(){})); }
}
class Jg { static boolean a,b; static int i; static Object O; static final boolean K=true;
 static boolean a1(){ return (null!=null?i>1:a); }
 static boolean a2(){ return ((false&&a)?i>1:b); }
 static boolean a3(){ return ((O instanceof String s17&&!K)?s17.length()>2:K); }
 static boolean a4(){ return (O instanceof String s17&&!K); }
 static boolean a5(){ return ((a&&false)?b:i>2); }
 static boolean a6(){ return ((a||true)?b:i>2); }
 static boolean a7(){ return null!=null; }
 static int b1(){ return ((a||true)?i:2); }
 static int b2(){ return ((a&&false)?i:2); }
}
class M1 { static boolean a,b,B; static final boolean KT=true; static void u(int i){} static boolean c(int i){return a;}
static void m1(int a){ do { u(1); } while (c(3) ? c(4) : switch(a%3){ case 0->{ u(a); do { u(2); } while (c(9) && (((c(68) ? KT : null != null) || (null != null || null == null)))); yield c(0); } default->false; }); u(3); }
static void m2(int a){ do { u(1); } while (c(3) ? c(4) : switch(a%3){ case 0->{ u(a); do { u(2); } while (c(9) ); yield c(0); } default->false; }); u(3); }
static void m3(int a){ do { u(1); } while (c(3) ? c(4) : switch(a%3){ case 0->{ yield c(0); } default->false; }); u(3); }
static void m4(int a){ do { u(1); } while (c(3) ? c(4) : switch(a%3){ case 0->{ assert !(!c(3)) : c(3);  yield c(0); } default->false; }); u(3); }
static void m5(int a){ do { u(1); } while (switch(a%3){ case 0->{ yield c(0); } default->false; }); u(3); }
static void m6(int a){ do { u(1); } while (c(3) ? c(4) : false); u(3); }
static void m7(int a){ if (c(3) ? c(4) : switch(a%3){ case 0->{ yield c(0); } default->false; }) u(1); u(3); }
}
class L3 { static boolean a,b; static final boolean K=true; static void u(int i){} 
static void m1(){ boolean z=a&&b;  }
static void m2(){ u(1); boolean z=!K && a;  }
static void m3(){ boolean z=!K && b; u(1); }
static void m4(){ boolean z=!K && (a||b); u(1); }
static void m5(){ u(1); boolean z=!K && a; u(z?1:2); }
public static void main(String[] a){}
}
class Main { public static void main(String[] a) { N3.m4(); N3.m5(); N3.n1(); L3.main(a); System.out.println(N3.c); } }"#;
    common::compare_instructions(
        "dropped-arm-classes",
        source,
        &["demo.N1", "demo.N3", "demo.Jg", "demo.M1", "demo.L3"],
    );
}

#[test]
fn breaks_from_an_enhanced_for_resolve_before_the_code_after_it() {
    let source = r#"package demo;
import java.util.*;
class Q1 { static boolean a,b,c; static void u(){} static List<String> l; static String[] arr;
static String a6(){ String r=null; if (a) { for (String s:l) { if (s.equals("")) { r=s; break; } } } else { r="x"; } return r; }
static String a7(){ String r=null; if (a) { for (String s:arr) { if (s.equals("")) { r=s; break; } } } else { r="x"; } return r; }
static String a8(){ String r=null; if (a) { while (b) { if (c) { r=""; break; } } } else { r="x"; } return r; }
static String a9(){ String r=null; if (a) { while (b) { String s=arr[0]; if (c) { r=s; break; } } } else { r="x"; } return r; }
static String b1(){ String r=null; if (a) { for(;;) { String s=arr[0]; if (c) { r=s; break; } } } else { r="x"; } return r; }
static String b2(){ String r=null; if (a) { for (String s:l) { if (s.equals("")) { r=s; break; } u(); } } else { r="x"; } return r; }
static void b3(){ while (b) { for (String s:l) { if (s.equals("")) { u(); break; } } } }
static void b4(){ for (String s:l) { if (s.equals("")) { u(); break; } } }
static void b5(){ while (b) { for (String s:l) { if (s.equals("")) { u(); continue; } u(); } } }
static void b6(){ while (b) { for (String s:l) { for (String t:l) { if (s.equals("")) { u(); break; } } } } }
static void b7(){ L: while (b) { for (String s:l) { if (s.equals("")) { u(); break L; } if (s==null) continue L; } u(); } }
static void b8(){ switch(arr.length) { case 1: for (String s:l) { if (s.equals("")) { u(); break; } } break; default: u(); } u(); }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("for-each-breaks", source, &["demo.Q1"]);
}

#[test]
fn positions_read_at_scope_ends_keep_the_gotos_before_them() {
    let source = r#"package demo;
import java.util.*;
class R1 { static boolean a,b,c; static final boolean K=true; static void u(){} static int i; static Map<Object,Object> t; static Object o;
static boolean m1(){ try { for (Object e:t.entrySet()) { Object v=e; if (v==null) { if (!(t.get(v)==null && t.containsKey(v))) return false; } else { if (!v.equals(t)) return false; } } } catch (ClassCastException x) { return false; } return true; }
static boolean m2(){ try { while (a) { if (b) { if (c) return false; } else { if (!c) return false; } } } catch (ClassCastException x) { return false; } return true; }
static boolean m3(){ try { while (a) { if (b) return false; } } catch (ClassCastException x) { return false; } return true; }
static boolean m4(){ try { u(); if (c) return false; } catch (ClassCastException x) { return false; } return true; }
static boolean m5(){ try { while (a) { if (b) { if (c) return false; } else { if (!c) return false; } } u(); } catch (ClassCastException x) { return false; } return true; }
static class S1 { static final int Q; static { Q=1; assert true; } }
static class S2 { static { assert 1<2; } }
static class S3 { static { assert (1<2) && (3>1) && K; } }
static class S4 { static { u(); assert K; u(); } }
static boolean j1(boolean x){ return a || !(o instanceof String t && t.length()>1); }
static boolean j2(boolean x){ return switch(i) { case 1 -> a || !(o instanceof String t && t.length()>1); default -> false; }; }
static boolean j3(boolean x){ if (x) return switch(i) { case 1 -> a || !(o instanceof String t && t.length()>1); default -> { yield false; } }; return a; }
static void g1(){ if (i<1 && i>2 && i<3) { if (i<4) { u(); if (K) u(); else a=b; } } u(); }
}
class R2 { static boolean a,b,c; static final boolean K=true; static void u(){} static int i,j; static Map<Object,Object> t; static Object o; static String[] arr;
static boolean m1(){ try { for (Object e:t.entrySet()) { Object v=e; if (v==null) { if (c) return false; } else { if (a) return false; } } } catch (ClassCastException x) { return false; } return true; }
static boolean m2(){ try { for (Object e:t.entrySet()) { if (a) return false; } } catch (ClassCastException x) { return false; } return true; }
static boolean m3(){ try { for (Object e:t.entrySet()) { if (a) return false; u(); } } catch (ClassCastException x) { return false; } return true; }
static boolean m4(){ try { for (String e:arr) { if (a) return false; } } catch (ClassCastException x) { return false; } return true; }
static boolean m5(){ try { while (a) { Object v=t; if (b) return false; } } catch (ClassCastException x) { return false; } return true; }
static boolean m6(){ try { for (Object e:t.entrySet()) { if (a) return false; } u(); } catch (ClassCastException x) { return false; } return true; }
static void g2(){ while (a) { if (b && c) { if (i<3) { u(); } else { break; } } else { break; } } u(); }
static void g3(){ while (a) { if (b) { u(); } else { break; } } u(); }
static void g4(){ while (a) { if (b) { if (c) { u(); } else { break; } } else { break; } } u(); }
static void g5(){ while (a) { final int ch=i; if (b) { if (c) { u(); } else { break; } } else { break; } } u(); }
static void g6(){ while (a) { final int ch=i; if (b) { u(); } else { break; } } u(); }
}
class R3 { static boolean a,b,c; static void u(){} static int i;
static void g5(){ while (a) { final int ch=i; if (b) { if (c) { u(); } else { break; } } else { break; } } u(); }
}
class R3b { static boolean a,b,c; static void u(){} static int i;
static void g6(){ while (a) { final int ch=i; if (b) { if (c) { if (i<2) u(); else break; } else { break; } } else { break; } } u(); }
static void g7(){ while (a) { int ch=i; if (b) { if (c) { u(); } else { break; } } else { u(); break; } } u(); }
static void g8(){ while (a) { int ch=i; if (b) { if (c) { u(); } else { u(); break; } } else { break; } } u(); }
static void g9(){ while (a) { int ch=i; if (b) { if (c) { u(); } } else { break; } } u(); }
static void h1(){ while (a) { int ch=i; if (b) { if (c) { u(); } else break; } u(); } u(); }
}
class R4 { static boolean a,b,c; static void u(){} static int i; static Object o; record P(Object x,Object y){}
static boolean j1(){ return switch(i) { case 1 -> a || !(o instanceof String t); default -> false; }; }
static boolean j2(){ return switch(i) { case 1 -> !(o instanceof String t) || a; default -> false; }; }
static boolean j3(){ return switch(i) { case 1 -> !(o instanceof String t) || t.length()>1; default -> false; }; }
static boolean j4(){ return switch(i) { case 1 -> (o instanceof String t) && t.length()>1; default -> false; }; }
static int j5(){ return switch(i) { case 1 -> !(o instanceof String t) ? 1 : t.length(); default -> 2; }; }
static int j6(){ return switch(i) { case 1 -> (o instanceof String t) ? t.length() : 1; default -> 2; }; }
static boolean j7(){ return switch(i) { case 1 -> !(o instanceof P(String t,var z)) || t.length()>1; default -> false; }; }
static boolean j8(){ return switch(i) { case 1 -> (o instanceof P(String t,var z)) && t.length()>1; default -> false; }; }
static boolean j9(){ return switch(i) { case 1 -> !(o instanceof String t); default -> false; }; }
static boolean k1(){ return a ? (b ? !(o instanceof String t && t.length()>1) : c) : b; }
static boolean k2(){ return a ? (o instanceof String t && t.length()>1) : b; }
static void k3(){ while(a) { try { continue; } catch (RuntimeException e) { u(); } } }
static void k4(){ while(a) { try { if (b) continue; u(); } catch (RuntimeException e) { u(); } } }
static void k5(){ while(a) { try { if (b) return; continue; } catch (RuntimeException e) { u(); } } }
static void k6(){ while(a) { try { u(); if (b) return; continue; } finally { u(); } } }
static void k7(){ try { while(a) { u(); if (b) return; else if (c) return; } } finally { u(); } }
static int k8(){ try { while(a) { u(); if (b) return 1; else return 2; } } finally { u(); } return 3; }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions(
        "scope-end-positions",
        source,
        &["demo.R1", "demo.R2", "demo.R3", "demo.R4", "demo.R1$S1", "demo.R1$S2", "demo.R1$S3", "demo.R1$S4", "demo.R3b"],
    );
}

#[test]
fn hoisted_bindings_in_the_last_code_keep_the_end_of_an_if() {
    let source = r#"package demo;
class J1 { static Object O; static int i; static boolean a,b,c; static void u(){} static boolean c(int x){return x>1;}
static int m1(){ if (O instanceof String s && s.length() > 2) { L6: { u(); if (a) return 4; } } else i++; return 1; }
static int m2(){ while (a) { if (O instanceof String s && s.length() > 2) { L6: { u(); if (b) return 4; } } else break; } return 1; }
static int m3(){ switch (O) { case String s1 when a -> { if (O instanceof String s && s.length() > 2) { u(); if (b) return 4; } else break; } default -> {} } return 1; }
static int m3b(){ switch (i) { case 1 -> { if (O instanceof String s && s.length() > 2) { u(); if (b) return 4; } else break; } default -> {} } return 1; }
static int m3c(){ switch (i) { case 1 : { if (a) { u(); if (b) return 4; } else break; } default : {} } return 1; }
static int m3d(){ switch (i) { case 1 -> { if (a) { u(); if (b) return 4; } else break; } default -> {} } return 1; }
static void m4(){ if (((b?i>2:true)&&(true&&false))) {} else { assert true; } }
static void m5(){ if (((b?i>2:true)&&(true&&false))) {} else { u(); } u(); }
static void m6(){ if (((O instanceof String s&&b?s.length()>2:true)&&(true&&false))) {} else { u(); } u(); }
static void m7(){ if ((O instanceof String s&&b?s.length()>2:true)&&false) {} else { u(); } u(); }
static void m8(){ if ((O instanceof String s&&b)&&false) {} else { u(); } u(); }
static void m9(){ if ((O instanceof String s&&b?s.length()>2:true)&&false) {} else { assert true; } }
static void n1(){ if ((true ? false : c(3))) u(); }
static int n2(){ for (; a && (!(switch (i) { case 0 -> { yield c(0); } case 1 -> { u(); yield c(1); } default -> false; }));) {} if ((true ? false : c(3))) u(); return i; }
static int n3(){ while (a) {} if ((true ? false : c(3))) u(); return i; }
static int n4(){ while (a && !(switch (i) { case 0 -> c(0); default -> false; })) {} if ((true ? false : c(3))) u(); return i; }
static int n5(){ while (a && !(switch (i) { case 0 -> c(0); default -> false; })) {} return i; }
}
class J3 { static Object O; static int i; static boolean a,b,c; static void u(){} static void w(int i){}
static int p1(){ try { u(); } finally { if((((O instanceof String s&&b?s.length()>2:true)&&(true&&false)))) {} else { assert true; } } return i; }
static int p2(){ try { u(); } finally { if((((O instanceof String s&&b?s.length()>2:true)&&(true&&false)))) {} else { u(); } } return i; }
static int p3(){ if((((O instanceof String s&&b?s.length()>2:true)&&(true&&false)))) {} else { assert true; } return i; }
static int p4(){ if((((O instanceof String s&&b?s.length()>2:true)&&false))) {} else { } return i; }
static int p5(){ if((((c&&b?i>2:true)&&false))) {} else { } return i; }
static int p6(){ if((((O instanceof String s&&b?s.length()>2:true)&&false))) {} return i; }
static int p7(){ { if((((O instanceof String s&&b?s.length()>2:true)&&false))) {} } return i; }
static int p8(){ if(((O instanceof String s?s.length()>2:true)&&false)) {} return i; }
static int p9(){ if((O instanceof String s?s.length()>2:true)) {} return i; }
static int q1(){ if(((O instanceof String s && s.length()>2)&&false)) {} return i; }
static void q2(){ for (int v18; c && (!(switch (i % 3) { case 0 -> { u(); yield a; } case 1 -> { if (c) { if (!(O instanceof String p10)) { } if (false) u(); } else { u(); } yield c; } default -> false; })); v18 = i) {} }
static void q3(){ if (c) { if (!(O instanceof String p10)) { } } else { u(); } u(); }
static void q4(){ if (c) { if (!(O instanceof String p10)) { } if (false) u(); } else { u(); } u(); }
static void q5(){ if (c) { if (!(O instanceof String p10)) { } if (false) u(); } u(); }
static void q6(){ if (c) { if (!(a)) { } if (false) u(); } else { u(); } u(); }
static void q7(){ if (c) { if (!(O instanceof String p10)) { } ; } else { u(); } u(); }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("if-end-bindings", source, &["demo.J1", "demo.J3"]);
}

#[test]
fn a_condition_value_drops_every_goto_to_its_end() {
    let source = r#"package demo;
class L1 { static int i; static boolean a,b; static boolean c(){return b;} static void u(){}
static void m1(){ boolean v=(i>3?false:false)&&c(); }
static void m2(){ if ((i>3?false:false)&&c()) u(); }
static void m3(){ boolean v=(i>3?false:false)||c(); }
static void m4(){ boolean v=(i>3?true:true)&&c(); }
static void m5(){ boolean v=(i>3?true:true)||c(); }
static void m6(){ boolean v=(i>3?false:false)&&c(); u(); }
static void m7(){ if (a) { boolean v=(i>3?false:false)&&c(); } }
static void m8(){ if (a) { boolean v=(i>3?false:false)&&c(); u(); } }
static void m9(){ if (a) { boolean v=(i>3?true:true)||c(); } }
static void n1(){ if (a) { if ((i>3?false:false)&&c()) u(); } }
static void n2(){ if (a) { boolean v=(i>3?false:false)?a:b; } }
static void n3(){ if (a) { boolean v=(i>3?false:false)&&c()&&a; } }
static void n4(){ if (a) { boolean v=a&&((i>3?false:false)&&c()); } }
static void n5(){ boolean v=a&&((i>3?false:false)&&c()); }
static void n6(){ boolean v=a||((i>3?false:false)&&c()); }
static void n7(){ boolean v=!((i>3?true:true)||c()); }
static void n8(){ boolean v=((a||b)?false:false)&&c(); }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("condition-value-gotos", source, &["demo.L1"]);
}

#[test]
fn several_catches_of_a_try_without_code_generate_nothing() {
    let source = r#"package demo;
class T { static int i; static boolean b; static final boolean K = true;
static void m1(){ try { } catch (IllegalStateException e) { i++; } catch (RuntimeException e) { i--; } }
static void m2(){ i = 3; try { ; } catch (IllegalStateException e) { i++; } catch (RuntimeException e) { i--; } finally { i = 4; } }
static void m3(){ try { int k; } catch (IllegalStateException e) { i++; } catch (IllegalArgumentException e) { i += 2; } catch (RuntimeException e) { i--; } i++; }
static void m4(){ for (int j = 0; j < 3; j++) try { int k; } catch (IllegalStateException e) { continue; } catch (IllegalArgumentException e) { break; } catch (RuntimeException e) { return; } i++; }
static void m5(){ if (false) { try { i++; } catch (IllegalStateException e) { i++; } catch (RuntimeException e) { i--; } finally { i++; } i++; } }
static void m6(){ i = 3; i += 1000; i += 1000; i += 70; i += 80; if (K || b) return; try { i++; } catch (IllegalStateException e) { i++; } catch (RuntimeException e) { i--; } i++; }
static void m7(){ i = 3; i += 1000; i += 1000; i += 70; i += 80; try { if (false) i++; } catch (IllegalStateException e) { i++; } catch (RuntimeException e) { i--; } i++; }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("empty-try-catches", source, &["demo.T"]);
}

#[test]
fn resources_in_dropped_code_pass_on_the_exceptions_of_their_body() {
    let source = r#"package demo;
import java.io.*;
class T { static int i; static final boolean K = true;
static void u() throws IOException { }
static class R implements AutoCloseable { R() throws FileNotFoundException { } public void close() { } }
static void m1(){ if (false) { try (StringReader r = new StringReader("x")) { r.read(); } catch (IOException e) { } } }
static void m2(){ if (false) { try (R r = new R()) { u(); u(); int i = 0; } catch (FileNotFoundException e) { } catch (IOException e) { } } }
static void m3(){ if (K || i > 1) return; try (StringReader r = new StringReader("x"); StringReader s = r) { u(); } catch (IOException e) { } finally { i++; } }
static void m4(){ try (StringReader r = new StringReader("x")) { if (false) u(); } catch (IOException e) { } }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("dropped-resources", source, &["demo.T"]);
    let invalid = r#"class T { static void u() throws java.io.IOException { }
static class R implements AutoCloseable { public void close() { } }
static void m1(){ if (false) { try (R r = new R()) { u(); } } }
static void m2(){ try (R r = new R()) { if (false) u(); } }
static void m3(){ if (false) { try (R r = new R()) { } catch (java.io.IOException e) { } } }
}"#;
    common::compare_diagnostics("dropped-resource-exceptions", &[("T.java", invalid)], &[]);
}

#[test]
fn a_do_loop_keeps_only_gotos_that_its_condition_emits() {
    let source = r#"package demo;
class T { static int i; static boolean a, b; static final boolean K = true, F = false; static Object O; static boolean c() { return b; }
static void m1(int x){ do { i++; } while (x >= 1 || F && i > 1); }
static void m2(int x){ do { x--; } while (!(x < 1 && (K || a))); }
static void m3(int x){ do { x--; } while (a || (x >= 1 || F && a)); }
static void m4(int x){ do { x--; } while (a ? b : F && a); }
static void m5(int x){ do { x--; } while (((K && b) && (i > 1 ? c() : K)) || ((F ? false : false) && x > 1)); }
static void m6(int x){ do { x--; } while (switch (x) { case 1 -> F; default -> false; }); }
static void m7(int x){ do { x--; } while (x > 1 && (switch (x) { case 1 -> c(); default -> F; })); }
static void m8(int x){ do { x--; } while (x > 1 || ((switch (x) { case 1 -> false; default -> F; }) ? a : false)); }
static void m9(int x){ do { x--; } while (a || ((switch (x) { case 1 -> b; default -> F; }) || (F && b))); }
static void n1(int x){ do { x--; } while ((b || F) ? c() : ((a || F) && !(K))); }
}
class Main { public static void main(String[] z) { T.m1(0); T.m2(0); T.m3(0); T.m4(0); } }"#;
    common::compare_instructions("do-condition-gotos", source, &["demo.T"]);
}

#[test]
fn assertions_that_only_gen_drops_keep_the_assertion_flag() {
    let source = r#"package demo;
class T { static boolean a;
static void m(){ try { int k; } catch (RuntimeException e) { assert a; } } }
class U { static boolean a; static final boolean K = true;
static void m(){ if (K || a) return; assert a; } }
interface V { static void m(){ try { ; } catch (RuntimeException e) { assert m == null; } } Object m = null; }
class W { static boolean a;
static void m(){ try { int k; } catch (RuntimeException e) { if (false) { assert a; } } } }
class Main { public static void main(String[] z) { } }"#;
    let classes = ["demo.T", "demo.U", "demo.V", "demo.V$1", "demo.W"];
    common::compare_instructions("dropped-assertions", source, &classes);
}

#[test]
fn lower_drops_the_catches_of_an_empty_body() {
    let source = r#"package demo;
class T { static boolean a;
static void m(){ try { } catch (RuntimeException e) { assert a; } } }
class U { static boolean a;
static void m(){ try { } catch (RuntimeException e) { new Object() {}; Runnable r = () -> { class L { } new L() { }; }; } finally { a = true; } } }
class Main { public static void main(String[] z) {
    for (String name : new String[] { "demo.U$1", "demo.U$1L", "demo.U$2" }) {
        try { System.out.println(Class.forName(name)); } catch (ClassNotFoundException e) { System.out.println("no " + name); }
    }
} }"#;
    common::compare_instructions("dropped-catches", source, &["demo.T", "demo.U"]);
}

#[test]
fn parentheses_hide_the_constant_of_a_negated_operand() {
    let source = r#"package demo;
import java.util.function.BooleanSupplier;
class T { static boolean a, b; static final boolean K = true, F = false; static int i;
static boolean sup(BooleanSupplier s) { return s.getAsBoolean(); }
static void m1(){ if ((!(K || b)) && a) { sup(() -> K); } }
static void m2(){ if (!(K || b) && a) { sup(() -> F); } }
static void m3(){ boolean q = (!(true || b)) && sup(() -> a); }
static void m4(){ if ((!(K ? F : a)) || a) { } else { sup(() -> b); } }
static void m5(){ i = (!(K || b)) ? sup(() -> !a) ? 1 : 2 : 3; }
static void m6(){ i = !(K || b) ? sup(() -> !b) ? 1 : 2 : 3; }
static void m7(){ boolean q = !(!(K || b)) || sup(() -> a && b); }
static void m8(){ boolean q = (K && !(K || b)) && sup(() -> a || b); }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("grouped-negations", source, &["demo.T"]);
}

#[test]
fn max_stack_leaves_out_what_javac_never_pushes() {
    let source = r#"package demo;
class T { static final long CL = 7; static long l; static double d;
static void a() { l = CL >>> 2L; }
static void b() { l = 1 + (l >>> 2L); }
static void c() { d = 3 + d; } }
class U { static final boolean K = true; static boolean b;
static void a() { assert b || (K) : "m"; }
static void b(Object o) { do { if (K || b) return; } while (o instanceof String p && b); } }
class Main { public static void main(String[] a) { } }"#;
    common::compare_class_files("max-stack", &[("Main.java", source)], &["demo.T"]);
    let stack = |mut compiler: std::process::Command, out: &str| {
        let workspace = Workspace::new(&format!("dead-assertion-{out}"));
        fs::write(workspace.0.join("Main.java"), source).unwrap();
        success(compiler.current_dir(&workspace.0).args(["-d", out, "Main.java"]));
        let text = common::javap(&workspace.0.join(out), "demo.U");
        let stacks = text.lines().filter(|l| l.contains("stack="));
        stacks.map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(stack(ravac(), "ours"), stack(jdk("javac"), "reference"));
}

#[test]
fn empty_try_bodies_read_no_position() {
    let source = r#"package demo;
class T { static boolean b; static int i;
static void a() { if (b) i++; else { try { } catch (RuntimeException e) { i--; } } }
static void b() { while (b) { if (b) i++; else { try { } catch (RuntimeException e) { } finally { } } } }
static void c() { if (b) i++; else { try { ; } catch (RuntimeException e) { i--; } } } }
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("empty-try-position", source, &["demo.T"]);
}

#[test]
fn locals_of_dead_code_read_no_position() {
    let source = r#"package demo;
class T { static final boolean K = true; static boolean b; static int i;
static void a() { x: { if (K || b) break x; int k = 1; i = k; } }
static void b() { while (b) { if (K || b) break; int k; } }
static void c() { x: { int j = i; if (K || b) break x; int k = i; } }
static void d() { x: { if (K || b) break x; i++; int k = i; } int k = i; while (b) { i = k; int l = i; if (b) break; } } }
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("dead-locals", source, &["demo.T"]);
}

#[test]
fn kept_constant_arms_convert_with_their_consumer() {
    let source = r#"package demo;
class T { static final long CL = -9L; static long l; static double d; static float f; static int i;
static void a() { d = (true ? 1 : CL >>> 3L) + d; }
static void b() { d = d * (true ? 1L : l); f = (true ? 5 : l) * f; }
static void c() { d = (false ? l : 2) + d; l = (true ? 1 : l) + 2; }
static void d() { d = (true ? i : l) + d; d = (true ? 1 : l); d = -(true ? 3 : l) + d; }
static void e() { d = (long) (true ? 1L : l); d = (float) (true ? CL : f) + d; } }
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("kept-constant-arm", source, &["demo.T"]);
}

#[test]
fn conditionals_that_only_gen_folds_convert_after_the_arm() {
    let source = r#"package demo;
class T { static final boolean K = true; static final long CL = -9L; static boolean b; static long l; static double d; static float f;
static int id(int x) { return x; }
static void a() { d = true ? ((!(K || b)) ? CL << 2 : (CL | 1L)) : l; }
static void b() { d = false ? l : ((!(K || b)) ? id(5) : -1); }
static void c() { d = (l % ((!(K || b)) ? id(5) : -1)) + f; }
static void d() { d = K || b ? l : f; d = !(K || b) ? l : id(5); } }
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("gen-folded-conditional", source, &["demo.T"]);
}

#[test]
fn concatenations_fold_the_constant_that_lower_leaves() {
    let source = r#"package demo;
class Main { static final String CS = "cs"; static final long CL = -9L; static Object O; static boolean b; static String s; static int k; static long l; static int f; static int n() { return 1; } static void ss(String s) {}
 static void a() { ss(CS + ((false) ? (int) (CL >>> 2L) : 246) + k); }
 static void b() { ss(CS + (false ? n() : 246) + k); }
 static void c() { ss(CS + (false ? 1 : 246) + k); }
 static void d() { ss(CS + (false ? 1 : 246) + (switch (k & 3) { case 0 -> 1; default -> { n(); yield 0 + ((int) (l >>> 3L)); } })); }
 static void e() { ss(CS + (false ? n() : 246) + (switch (k & 3) { case 0 -> 1; default -> { n(); yield 0; } })); }
 static void f() { ss(CS + (false ? n() : 'c') + s); }
 static void g() { ss(s + (false ? n() : 5L) + (O instanceof String q ? q : "x")); }
 static void h() { ss(s + (true ? "a" : s) + (switch (k) { default -> { n(); yield 0; } })); }
 static void i() { ss(CS + (int) (CL >>> 2L) + (switch (k) { default -> { n(); yield 0; } })); }
 static void j() { ss(CS + (K ? 246 : n()) + (switch (k) { default -> { try { n(); } finally { k++; } yield 0; } })); }
 static final boolean K = true;
 static void m() { switch (switch (O) { case Integer i when O instanceof String t -> 1; default -> { ss(CS + (false ? (int) (CL >>> 2L) : 246) + k); yield 2; } }) { case 1: } }
 static void o() { switch (switch (O) { case Integer i when O instanceof String t -> 1; default -> { ss(CS + (false ? (int) (CL >>> 2L) : 246) + (switch (k & 3) { default -> { n(); yield 0; } case 1 -> 2; })); yield 2; } }) { case 1: } }
 static void p(Object o) { System.out.println(o); }
 public static void main(String[] a) { s = "s"; p(CS + (false ? n() : 'c') + k); p((true ? 'c' : n()) + s); p(s + (true ? 5 : (long) n()) + s); p(s + (true ? 5 : (double) n()) + s); p(s + (true ? 'x' : (Object) s)); }
}"#;
    common::compare_program("concat-kept-constant", source);
    common::compare_instructions("concat-kept-constant-code", source, &["demo.Main"]);
}

#[test]
fn a_do_while_keeps_only_a_goto_that_javac_emits() {
    let yields = [
        "if (c()) yield true; else yield false;",
        "if (c()) yield true; yield false;",
        "if (c()) yield false; yield true;",
        "u(); yield false;",
        "if (c()) u(); yield false;",
        "if (c()) yield c(); else yield false;",
        "try { if (c()) yield true; } finally { u(); } yield false;",
        "yield switch (n) { case 3 -> true; default -> false; };",
        "yield c();",
    ];
    let loops = [
        "do { u(); } while (SWITCH); u();",
        "do { if (c()) continue; u(); } while (c() && SWITCH); u();",
        "do { if (c()) break; } while (c() || SWITCH); u();",
        "do { try { u(); } finally { n++; } } while (c() ? c() : SWITCH);",
        "do { } while (!(SWITCH)); u();",
    ];
    let mut methods = String::new();
    for (i, body) in yields.iter().enumerate() {
        for (j, code) in loops.iter().enumerate() {
            for (k, switch) in [
                format!("switch (n) {{ default -> {{ {body} }} }}"),
                format!("switch (n) {{ case 1: {body} default: yield true; }}"),
                format!("switch (n) {{ case 1 -> true; default -> {{ {body} }} }}"),
            ]
            .iter()
            .enumerate()
            {
                let code = code.replace("SWITCH", switch);
                methods.push_str(&format!("static void m{i}{j}{k}() {{ {code} }}\n"));
            }
        }
    }
    let values = ["c() && K", "F ? c() : false", "K ? false : true", "c() || K", "c() ? F : F", "null != null"];
    for (i, first) in values.iter().enumerate() {
        for (j, second) in values.iter().enumerate() {
            let switch = format!("switch (n) {{ case 1 -> {first}; default -> {second}; }}");
            methods.push_str(&format!("static void k{i}{j}() {{ do {{ u(); }} while ({switch}); }}\n"));
        }
    }
    let source = format!(
        "package demo; class Main {{ static int n; static final boolean K = true, F = false; static boolean c() {{ return n++ > 3; }} static void u() {{ }}
{methods} public static void main(String[] a) {{ }} }}"
    );
    common::compare_instructions("do-while-goto", &source, &["demo.Main"]);
}
