//! Switches and patterns.
use crate::common::{Workspace, compare_program, execute, javac_major, jdk, success};
use std::{fs, path::Path, process::Command};

#[test]
fn switch_yields_constrain_element_types_in_lambdas() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            enum Kind { A, B, EMPTY }
            record Task(Kind kind) {}
            static Kind key(Kind k) { return k; }
            public static void main(String[] args) {
                var tasks = Arrays.stream(Kind.values()).flatMap(k -> switch (key(k)) {
                    case A -> Stream.of(new Task(k));
                    case B -> { var next = new Task(k); yield Stream.of(next); }
                    case EMPTY -> Stream.empty();
                }).toList();
                System.out.println(tasks.get(0).kind());
                System.out.println(tasks.get(1).kind());
            }
        }"#;
    assert_eq!(compare_program("switch-lambda-yields", src), b"A\nB\n");
}

#[test]
fn conditional_classifies_switch_yields_before_introducing_the_pattern() {
    let source = r#"package demo;
class Main {
    record Row<T>(T x) {}
    static Integer fixed(Object x) { return (Integer)x; }
    public static void main(String[] args) {
        Object o = 102;
        double d = 1;
        Object a = o instanceof Integer x ? switch (1) {case 0 -> 0; default -> x;} : d;
        Object b = o instanceof Integer x ? switch (1) {case 0 -> x; default -> 2;} : d;
        Object c = o instanceof Integer x ? switch (1) {default -> new Row<Integer>(x).x();} : d;
        Object e = o instanceof Integer x ? switch (1) {default -> fixed(x);} : d;
        Object f = o instanceof Integer x ? switch (1) {
            case 0 -> { var k = 1; yield k; }
            default -> switch (1) { case 0 -> 2; default -> x; };
        } : d;
        System.out.println(a + " " + b + " " + c + " " + e + " " + f);
    }
}"#;
    assert_eq!(
        compare_program("switch-pattern-operand", source),
        b"102.0 2 102.0 102 102.0\n"
    );
}

#[test]
fn standalone_switch_infers_and_converts_each_result() {
    compare_program(
        "standalone-switch",
        r#"package demo;
        class Main {
            static String kind(byte n) { return "byte"; }
            static String kind(int n) { return "int"; }
            static String kind(long n) { return "long"; }
            static void check(int i) {
                var small = switch (i) { case 0 -> (byte)1; default -> 2; };
                System.out.println(kind(small));
                var wide = switch (i) { case 0 -> Integer.valueOf(3); default -> 4L; };
                System.out.println(kind(wide));
                System.out.println(wide);
                var boxed = switch (i) { case 0 -> 5; default -> null; };
                System.out.println(boxed);
                var truth = switch (i) { case 0 -> Boolean.TRUE; default -> false; };
                System.out.println(truth);
                try {
                    throw switch (i) {
                        case 0 -> new IllegalArgumentException("first");
                        default -> new IllegalStateException("second");
                    };
                } catch (RuntimeException e) { System.out.println(e.getMessage()); }
            }
            public static void main(String[] args) { check(0); check(1); }
        }"#,
    );
}

#[test]
fn local_constants_in_switches_and_captured_scopes() {
    let output = compare_program(
        "local-constants",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static final int K = 77;
    static String build(boolean flag) {
        final var a = "q";
        final String b = a + "w";
        final short n = 3;
        final Byte boxed = n;
        final byte small = n;
        final char c = (byte) 65;
        final int shift = 1 << small;
        int answer = switch ("qw") { case b -> shift; default -> 0; };
        Supplier<String> f = () -> a + b;
        Runnable r = new Runnable() {
            public void run() {
                if (("q" + b) != "qqw") throw new AssertionError();
                switch (answer) { case shift: break; default: throw new AssertionError(); }
            }
        };
        r.run();
        int other;
        { final int K = 13; other = switch (13) { case K -> 1; default -> 2; }; }
        { int K = flag ? 4 : 0; other += K; }
        return (f.get() == "qqw") + ":" + (b == "qw") + ":" + answer + ":" + c + ":"
            + boxed + ":" + other + ":" + K + ":" + r.getClass().getDeclaredFields().length
            + ":" + f.getClass().getDeclaredFields().length;
    }
    public static void main(String[] args) { System.out.println(build(true)); }
}"#,
    );
    assert_eq!(output, b"true:true:8:A:3:5:77:1:0\n");
}

#[test]
fn conditional_case_labels_and_guards_match_javac() {
    let output = compare_program(
        "conditional-case-labels",
        r#"package demo;
class Main {
    static final int N = 1;
    static final String KEY = "key";
    static int number(String input) {
        final boolean on = true;
        return switch (input) {
            case N < 2 ? (String) "yes" : (String) KEY -> 1;
            case N < 0 ? N > N ? "never" : "unused" : on ? KEY : "no" -> 2;
            default -> 3;
        };
    }
    static int guarded(Object o, boolean flag) {
        switch (o) {
            case String s when flag ? s.isEmpty() : flag: return 4;
            default: return 5;
        }
    }
    public static void main(String[] args) {
        System.out.println(number("yes") + ":" + number("key") + ":" + number("no"));
        System.out.println(guarded("", true) + ":" + guarded("", false));
    }
}"#,
    );
    assert_eq!(output, b"1:2:3\n4:5\n");
}

#[test]
fn guarded_pattern_and_qualified_enum_constants_cover_sealed_selector() {
    let output = compare_program(
        "qualified-enum-switch",
        r#"package demo;
class Main {
    sealed interface I permits Left, Right {}
    enum Left implements I { A, B }
    enum Right implements I { A }
    static int f(I i, boolean flag) {
        return switch (i) {
            case Left l when flag -> 1;
            case Left.A -> 2;
            case Left.B -> 3;
            case Right.A -> 4;
            case null -> 5;
        };
    }
    public static void main(String[] args) {
        System.out.println(f(Left.A,true) + ":" + f(Left.A,false) + ":" + f(Left.B,false)
            + ":" + f(Right.A,true) + ":" + f(null,true));
    }
}"#,
    );
    assert_eq!(output, b"1:2:3:4:5\n");
}

#[test]
fn colon_cases_share_local_declarations_and_check_every_entry() {
    compare_program(
        "case-locals",
        r#"package demo;
        record Pair(long whole, double fraction) {}
        class Main {
            static int calls, word = 91;
            static String next() { calls++; return "abc"; }
            static int run(int key) {
                int result = 0;
                switch (key) {
                    case 0: var word = next();
                            long a = 3, b = 4;
                            result = word.length() + (int)(a + b);
                    case 1: word = "case"; a = 8; b = 9;
                            result += word.length() + (int)(a + b); break;
                    case 2: word = "end"; result = word.length();
                }
                return result + word;
            }
            static long matched(Object v) {
                switch (v) {
                    case String text: long shared = text.length(); return shared;
                    case Pair(long size, double frac): shared = size + (long)frac;
                                var copy = shared; return copy;
                    default: shared = 100; copy = 22; return shared + copy;
                }
            }
            static int choose(int n) {
                return switch (n) {
                    case 0: final int value; value = 9; yield value;
                    case 1: value = 13; yield value;
                    default: yield -1;
                };
            }
            public static void main(String[] args) {
                System.out.println(run(0)); System.out.println(run(1));
                System.out.println(run(2)); System.out.println(run(3)); System.out.println(calls);
                System.out.println(matched("str")); System.out.println(matched(new Pair(5, 1.5)));
                System.out.println(matched(new Object())); System.out.println(choose(0) + choose(1));
            }
        }"#,
    );
    let w = Workspace::new("bad-case-locals");
    let file = w.0.join("Bad.java");
    for cases in [
        "case 0: int v=1; case 1: return v;",
        "case 0: int v=1; case 1: v=2; Runnable r=()->System.out.println(v); break;",
        "case 0: int v=1; break; case 1: int v=2; return v;",
        "case 0: final int v=1; break; case 1: v=2; return v;",
        "case 0: final int v; v=1; case 1: v=2; return v;",
        "case 0: { int v=1; } case 1: v=3; return v;",
    ] {
        fs::write(
            &file,
            format!("class Bad {{ int f(int k) {{ switch(k) {{ {cases} }} return 0; }} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !compiler
                    .arg("-d")
                    .arg(&w.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{cases}"
            );
        }
    }
}

#[test]
fn enum_switch_preserves_fallthrough_break_and_null_behavior() {
    let w = Workspace::new("enum-switch");
    let colors = w.0.join("Color.java");
    let main = w.0.join("Main.java");
    fs::write(&colors, "package demo; enum Color { RED, BLUE, GREEN; }").unwrap();
    fs::write(
        &main,
        r#"package demo; public class Main {
        static int score(Color c) {
            int n = 0;
            switch(c) { case RED: n = 3; case BLUE: n = n + 1; break; default: return 7; }
            return n;
        }
        public static void main(String[] args) {
            for (Color c : Color.values()) System.out.println(score(c));
            try { score(null); } catch (RuntimeException e) { System.out.println("null"); }
        }
    }"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "jdk"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&main).arg(&colors));
        assert_eq!(execute(&out).stdout, b"4\n1\n7\nnull\n");
    }
}

#[test]
fn pattern_condition_evaluates_subject_once_and_scopes_the_binding() {
    let src = r#"package demo; public class Main {
        static int n; String name; long size;
        Main(Object obj) {
            this.name=next(obj) instanceof String s ? s : "none";
            this.size=obj instanceof String s ? s.length() : 12345678901L;
        }
        static Object next(Object o) { n=n+1; return o; }
        public static void main(String[] args) {
            Main m=new Main("value"); Main empty=new Main(null);
            System.out.println(m.name + m.size); System.out.println(empty.name + empty.size);
            if (next(m.name) instanceof String s) System.out.println(s);
            System.out.println(n);
        }
    }"#;
    assert_eq!(
        compare_program("pattern-condition", src),
        b"value5\nnone12345678901\nvalue\n3\n"
    );
}

#[test]
fn boxed_integral_switches_unbox_once_and_route_null_to_its_label() {
    let source = r#"package demo;
        class Main {
            static int calls;
            static Integer next(Integer n) { calls++; return n; }
            static int nullable(Integer n) {
                return switch (next(n)) {
                    case 8, 12 -> 3;
                    case null -> 4;
                    default -> -1;
                };
            }
            static int mixed(Integer n) {
                return switch (n) {
                    case 9 -> 2;
                    case Integer k when k > 5 -> k;
                    case null, default -> 0;
                };
            }
            static int bytes(Byte b) { return switch (b) { case -128, 127 -> 1; default -> 0; }; }
            static int shorts(Short s) { return switch (s) { case 32767 -> 6; default -> 0; }; }
            static int chars(Character c) { return switch (c) { case 'x', 65535 -> 7; default -> 0; }; }
            public static void main(String[] args) {
                System.out.println(nullable(12) + nullable(null) + nullable(256));
                System.out.println(calls);
                System.out.println(mixed(9) + mixed(8) + mixed(null));
                System.out.println(bytes((byte)-128) + shorts((short)32767) + chars('x'));
                try { bytes(null); } catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#;
    assert_eq!(
        compare_program("boxed-integral-switch", source),
        b"6\n3\n10\n14\nnull\n"
    );
    let workspace = Workspace::new("boxed-switch-range");
    let file = workspace.0.join("Bad.java");
    for (ty, label) in [
        ("Byte", "128"),
        ("Short", "32768"),
        ("Character", "-1"),
        ("Integer", "'a'"),
    ] {
        fs::write(&file, format!("class Bad {{ int f({ty} n) {{ return switch(n) {{ case {label} -> 1; default -> 0; }}; }} }}")).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !compiler
                    .arg("-d")
                    .arg(&workspace.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{ty} {label}"
            );
        }
    }
}

#[test]
fn switch_expressions_match_javac_on_the_verified_jvm() {
    let source = r#"package demo;
    import java.time.DayOfWeek;
    class Main {
        static int calls;
        static String next(String s) { calls++; return s; }
        static int text(String s) {
            return switch (next(s)) {
                case "Aa", "BB" -> 7;
                case null -> 8;
                default -> { int n = s.length(); if (n > 3) yield n; yield -1; }
            };
        }
        static long day(DayOfWeek day) {
            return switch (day) {
                case SATURDAY, SUNDAY -> 5000000000L;
                case MONDAY -> throw new IllegalArgumentException("Monday");
                case TUESDAY, WEDNESDAY, THURSDAY, FRIDAY -> 1;
            };
        }
        static String object(Object o) {
            return switch(o) {
                case String s -> s.trim();
                case Integer n -> n.toString();
                case null, default -> "other";
            };
        }
        static int number(int i) {
            return switch(i) {
                case -3: case 4: yield 10;
                default: yield switch(i + 1) { case 2 -> 42; default -> 0; };
            };
        }
        public static void main(String[] args) {
            System.out.println(text("Aa") + text("BB") + text(null) + text("longer") + text("a"));
            System.out.println(calls);
            System.out.println(day(DayOfWeek.SATURDAY));
            try { day(null); } catch (NullPointerException e) { System.out.println("null"); }
            try { day(DayOfWeek.MONDAY); } catch (IllegalArgumentException e) { System.out.println(e.getMessage()); }
            System.out.println(object(" hi ") + object(8) + object(null));
            System.out.println(number(1) + number(-3));
        }
    }"#;
    assert_eq!(
        compare_program("switch-expr", source),
        b"27\n5\n5000000000\nnull\nMonday\nhi8other\n52\n"
    );
}

#[test]
fn guarded_patterns_and_unboxed_method_references_match_javac() {
    let source = r#"package demo;
        import java.util.Comparator;
        public class Main {
            private static boolean enabled = true;
            static class Flags { static boolean ready() { return enabled; } }
            Long id;
            Main(long id) { this.id = id; }
            Long getId() { return id; }
            static final Comparator<? super Main> order = Comparator.comparingLong(Main::getId);
            boolean same(Object arg) {
                if (!(arg instanceof Main other)) return false;
                return Flags.ready() && order.compare(this, other) == 0;
            }
            public static void main(String[] args) {
                Main a = new Main(2L);
                System.out.println(a.same("x"));
                System.out.println(a.same(new Main(2L)));
                System.out.println(order.compare(a, new Main(9L)));
            }
        }"#;
    assert_eq!(
        compare_program("guarded-pattern", source),
        b"false\ntrue\n-1\n"
    );
}

#[test]
fn unnamed_bindings_and_grouped_switch_patterns_match_javac() {
    let w = Workspace::new("unnamed-bindings");
    let source = w.0.join("Main.java");
    fs::write(
        &source,
        r#"package demo;
        import java.util.function.*;
        class Main {
            sealed interface Shape permits Pair, Other {}
            record Pair(String text) implements Shape {}
            record Other() implements Shape {}
            static int calls;
            static boolean ready() { return ++calls > 1; }
            static String classify(Object value) {
                return switch (value) {
                    case String _, CharSequence _ when ready() -> "text";
                    case Pair(_), Other _ -> "shape";
                    case null -> "null";
                    default -> "other";
                };
            }
            static int exhaustive(Shape s) {
                return switch (s) { case Pair(_), Other _ -> 1; };
            }
            public static void main(String[] args) {
                System.out.println(classify("first"));
                System.out.println(classify(new StringBuilder("second")));
                System.out.println(classify(new Other()));
                System.out.println(classify(new Pair(null)));
                System.out.println(classify(null));
                System.out.println(calls + exhaustive(new Other()));
                BinaryOperator<String> pick = (_, _) -> "unused";
                Function<String, String> once = _ -> pick.apply("a", "b");
                int _ = args.length, _ = args.length;
                try (var _ = new Closer(); Closer _ = new Closer()) { }
                try { throw new IllegalArgumentException(); }
                catch (IllegalArgumentException _) { System.out.println(once.apply("c")); }
            }
            static class Closer implements AutoCloseable {
                public void close() { System.out.println("close"); }
            }
        }"#,
    )
    .unwrap();
    let version = success(jdk("javac").arg("-version"));
    let jdk21 = String::from_utf8_lossy(&version.stdout).starts_with("javac 21");
    let mut expected = std::collections::HashMap::new();
    for reference in [true, false] {
        let out = w.0.join(if reference { "javac" } else { "ravac" });
        fs::create_dir(&out).unwrap();
        let compile = |input: &Path| {
            let mut compiler = if reference {
                jdk("javac")
            } else {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            };
            if jdk21 {
                compiler.args(["--enable-preview", "--release", "21"]);
            }
            compiler.arg("-d").arg(&out).arg(input);
            compiler
        };
        success(&mut compile(&source));
        if !reference {
            assert_eq!(
                &fs::read(out.join("demo/Main.class")).unwrap()[4..8],
                if jdk21 {
                    [255, 255, 0, 65]
                } else {
                    [0, 0, 0, javac_major() + 44]
                }
            );
        }
        let result = success(
            jdk("java")
                .args(["--enable-preview", "-Xverify:all", "-cp"])
                .arg(&out)
                .arg("demo.Main"),
        );
        assert_eq!(
            result.stdout,
            b"other\ntext\nshape\nshape\nnull\n3\nclose\nclose\nunused\n"
        );
        let invalid = w.0.join("Bad.java");
        for labels in [
            "String _, Integer n",
            "Pair(var n), String _",
            "String _, 5",
            "CharSequence _, String _ when flag",
            "String _ when flag, Integer _",
            "String _, Object _",
        ] {
            fs::write(
                &invalid,
                format!(
                    "class Bad {{ record Pair(int n) {{}} int f(Object v, boolean flag) {{
                return switch(v) {{ case {labels} -> 1; default -> 0; }}; }} }}"
                ),
            )
            .unwrap();
            let accepted = compile(&invalid).output().unwrap().status.success();
            if reference {
                expected.insert(labels, accepted);
            } else {
                assert_eq!(accepted, expected[labels], "{labels}");
            }
        }
    }
}

#[test]
fn nested_record_switch_preserves_component_combinations() {
    let w = Workspace::new("nested-record-coverage");
    let source = w.0.join("Main.java");
    let template = r#"package demo;
class Main {
    sealed interface I permits A, B {}
    record A() implements I {}
    record B() implements I {}
    record Pair(I x, I y) {}
    record Box(Pair p) {}
    static int score(Box box) {
        return switch (box) {
            case Box(Pair(A a, A b)) -> 1;
            case Box(Pair(A a, B b)) -> 2;
            case Box(Pair(B a, A b)) -> 3;
            case Box(Pair(B a, B b)) -> 4;
        };
    }
    public static void main(String[] args) {
        I[] values = {new A(), new B()};
        for (I x : values) for (I y : values)
            System.out.println(score(new Box(new Pair(x, y))));
        try { score(new Box(new Pair(null, new A()))); }
        catch (MatchException expected) { System.out.println("unmatched"); }
    }
}"#;
    let mut expected_errors = Vec::new();
    for reference in [true, false] {
        let out = w.0.join(if reference { "javac" } else { "ravac" });
        fs::create_dir(&out).unwrap();
        let compile = || {
            let mut cmd = if reference {
                jdk("javac")
            } else {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            };
            cmd.current_dir(&w.0)
                .args(["--release", "21", "-XDrawDiagnostics", "-d"])
                .arg(&out)
                .arg("Main.java");
            cmd
        };
        fs::write(&source, template).unwrap();
        success(&mut compile());
        assert_eq!(execute(&out).stdout, b"1\n2\n3\n4\nunmatched\n");
        for (index, replacement) in [
            "",
            "case Box(Pair(A x, B y)) -> 4;",
            "case Box(Pair(B x, B y)) when false -> 4;",
        ]
        .iter()
        .enumerate()
        {
            fs::write(
                &source,
                template.replace("case Box(Pair(B a, B b)) -> 4;", replacement),
            )
            .unwrap();
            let result = compile().output().unwrap();
            assert!(!result.status.success());
            if reference {
                expected_errors.push(result.stderr);
            } else {
                assert_eq!(
                    String::from_utf8_lossy(&result.stderr),
                    String::from_utf8_lossy(&expected_errors[index])
                );
            }
        }
    }
}

#[test]
fn short_circuit_patterns_follow_the_evaluated_branch() {
    let source = r#"package demo;
        class Main {
            static int calls;
            static Object next(Object x) { calls++; return x; }
            static boolean matches(Object x, boolean skip) {
                return skip || (next(x) instanceof String s && s.length() > 1 && s.startsWith("a"));
            }
            static int guarded(Object x) {
                if (!(next(x) instanceof String s) || s.isEmpty()) return 0;
                return s.length();
            }
            static int last(Object x) {
                return !(x instanceof String s) || s.isEmpty() ? -1 : s.length();
            }
            static int loop(Object x) {
                int n = 0;
                while (x instanceof String s && !s.isEmpty()) {
                    n++; x = s.substring(1);
                }
                return n;
            }
            public static void main(String[] args) {
                System.out.println(matches(null, true));
                System.out.println(matches("ab", false));
                System.out.println(matches(7, false));
                System.out.println(guarded("abc") + guarded(null));
                System.out.println(last("12") + last(null));
                System.out.println(loop("four"));
                System.out.println(calls);
            }
        }"#;
    assert_eq!(
        compare_program("short-circuit-patterns", source),
        b"true\ntrue\nfalse\n3\n1\n4\n4\n"
    );

    let workspace = Workspace::new("pattern-scope-error");
    let file = workspace.0.join("Invalid.java");
    for stmt in [
        "return x instanceof String s || s.isEmpty();",
        "return x instanceof String s || x instanceof String s;",
        "return !(x instanceof String s) && !(x instanceof String s);",
        "boolean b = x instanceof String s; return s.isEmpty();",
        "while (x instanceof String s) { x = null; } return s.isEmpty();",
    ] {
        fs::write(
            &file,
            format!("class Invalid {{ boolean f(Object x) {{ {stmt} }} }}"),
        )
        .unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = cmd.arg("-d").arg(&workspace.0).arg(&file).output().unwrap();
            assert!(!out.status.success(), "{stmt}");
        }
    }
}

#[test]
fn record_switch_arms_keep_bindings_and_evaluate_guards_in_order() {
    let source = r#"package demo;
        import java.util.List;
        sealed interface Result permits Pair, Empty {}
        record Pair(String key, int count) implements Result {
            public int count() { System.out.println("read"); return count; }
        }
        record Empty() implements Result {}
        class Main {
            static int run(Result r) {
                return switch (r) {
                    case Pair(String k, int n) when n > 0 && k != null -> k.length() + n;
                    case Pair(String k, int n) -> n;
                    case Empty() -> 0;
                };
            }
            static int size(Object value) {
                return switch (value) {
                    case List<?> xs when xs.size() > 1 -> xs.size();
                    case Object x when x instanceof String s -> s.length();
                    default -> 0;
                };
            }
            public static void main(String[] args) {
                System.out.println(run(new Pair("ab", 3)));
                System.out.println(run(new Pair(null, -2)));
                System.out.println(run(new Empty()));
                System.out.println(size(List.of(1, 2)));
                System.out.println(size("abc"));
            }
        }"#;
    assert_eq!(
        compare_program("record-switch-guards", source),
        b"read\n5\nread\nread\n-2\n0\n2\n3\n"
    );
}

#[test]
fn sealed_hierarchies_support_separate_compilation_and_exhaustive_switches() {
    let w = Workspace::new("sealed-hierarchies");
    let root = w.0.join("Root.java");
    let leaf = w.0.join("Leaf.java");
    let main = w.0.join("Main.java");
    fs::write(
        &root,
        r#"package demo;
        public sealed interface Root permits Root.Group, Leaf {
            sealed interface Group extends Root {}
            record Item(int n) implements Group {}
            non-sealed class Other implements Group {}
        }"#,
    )
    .unwrap();
    fs::write(
        &leaf,
        "package demo; public final class Leaf implements Root {}",
    )
    .unwrap();
    fs::write(&main, r#"package demo;
        enum Mode { ONE, TWO }
        class Main {
            static int value(Root root) {
                return switch(root) {
                    case Root.Other o -> 1;
                    case Root.Item i -> i.n();
                    case Leaf leaf -> 3;
                };
            }
            static int choose(Mode mode) {
                switch(mode) {
                    case null -> { return 0; }
                    case ONE -> { return 1; }
                    case TWO -> { return 2; }
                }
            }
            public static void main(String[] args) {
                System.out.println(Root.class.isSealed());
                System.out.println(Root.class.getPermittedSubclasses().length);
                System.out.println(Root.Group.class.getPermittedSubclasses().length);
                System.out.println(Root.Other.class.isSealed());
                System.out.println(value(new Root.Other()) + value(new Root.Item(6)) + value(new Leaf()));
                System.out.println(choose(null));
                try { System.out.println(choose(Mode.valueOf("THREE"))); }
                catch (MatchException e) { System.out.println("new constant"); }
            }
        }"#).unwrap();
    let newer = w.0.join("Mode.java");
    fs::write(&newer, "package demo; enum Mode { ONE, TWO, THREE }").unwrap();
    for (mut library, mut client, dir) in [
        (
            Command::new(env!("CARGO_BIN_EXE_ravac")),
            jdk("javac"),
            "our-library",
        ),
        (
            jdk("javac"),
            Command::new(env!("CARGO_BIN_EXE_ravac")),
            "our-client",
        ),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(library.arg("-d").arg(&out).arg(&leaf).arg(&root));
        success(
            client
                .arg("-classpath")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        success(jdk("javac").arg("-d").arg(&out).arg(&newer));
        assert_eq!(
            execute(&out).stdout,
            b"true\n2\n2\nfalse\n10\n0\nnew constant\n"
        );
    }
    for source in [
        "sealed class A {}",
        "non-sealed class A {}",
        "class A permits B {} final class B extends A {}",
        "sealed class A permits B {} final class B {}",
        "sealed class A permits B {} class B extends A {}",
        "sealed class A permits B {} final class B extends A {} final class C extends A {}",
        "enum E { A,B } class T { void f(E e) { switch(e) { case null -> {} case A -> {} } } }",
        "enum E { A,B } class T { int f(E e) { switch(e) { case A -> { return 1; } case B -> { return 2; } } } }",
    ] {
        fs::write(&root, source).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler.arg("-d").arg(&w.0).arg(&root).output().unwrap();
            assert!(!result.status.success(), "{source}");
        }
    }
}

#[test]
fn record_patterns_match_javac_for_source_and_binary_records() {
    let w = Workspace::new("record-patterns");
    let pair = w.0.join("Pair.java");
    let main = w.0.join("Main.java");
    fs::write(
        &pair,
        r#"package demo;
        public record Pair<T>(T left, Object right) {
            public static int reads;
            public T left() { reads = reads * 10 + 1; return left; }
            public Object right() {
                reads = reads * 10 + 2;
                if ("throw".equals(right)) throw new IllegalStateException("accessor");
                return right;
            }
        }"#,
    )
    .unwrap();
    fs::write(&main, r#"package demo;
        class Main {
            record Value(long n, String label) {}
            static int evaluations;
            static Object once(Object o) { evaluations++; return o; }
            static long read(Object o) {
                if (!(once(o) instanceof Pair(Value(final long n, String label), String text))) return -1;
                return n + text.length() + (label == null ? 10 : 0);
            }
            static int generic(Pair<String> pair) {
                return pair instanceof Pair(var s, Object other) && s != null ? s.length() : 0;
            }
            static void show(Object o) {
                Pair.reads = 0;
                System.out.println(read(o));
                System.out.println(Pair.reads);
            }
            public static void main(String[] args) {
                show(new Pair<>(new Value(4, null), "abc")); show(null);
                show(new Pair<>(null, "throw")); show(new Pair<>(new Value(0, ""), null));
                System.out.println(generic(new Pair<>("abcd", null)));
                try { read(new Pair<>(new Value(1, ""), "throw")); }
                catch (MatchException ex) { System.out.println(ex.getMessage()); System.out.println(ex.getCause().getMessage()); }
                System.out.println(evaluations);
            }
        }"#).unwrap();
    let reference = w.0.join("javac");
    fs::create_dir(&reference).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .args([&pair, &main]),
    );
    let output = execute(&reference).stdout;
    assert_eq!(output, b"17\n12\n-1\n0\n-1\n1\n-1\n12\n4\njava.lang.IllegalStateException: accessor\naccessor\n5\n");
    for binary in [false, true] {
        let out = w.0.join(if binary { "binary" } else { "source" });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ravac"));
        cmd.arg("-d").arg(&out);
        if binary {
            fs::create_dir(&out).unwrap();
            success(
                jdk("javac")
                    .args(["--release", "21", "-d"])
                    .arg(&out)
                    .arg(&pair),
            );
            cmd.arg("-cp").arg(&out);
        } else {
            cmd.arg(&pair);
        }
        success(cmd.arg(&main));
        assert_eq!(execute(&out).stdout, output);
    }
}

#[test]
fn strict_methods_box_primitives_and_switch_on_narrow_constants() {
    compare_program(
        "strict-methods",
        r#"package demo;
        import java.lang.reflect.Modifier;
        strictfp class Main {
            static class Tags { static final byte FIRST = -2; static final short LAST = FIRST + 200; }
            static strictfp Object value(short tag, char ch) {
                switch (tag) {
                    case Tags.FIRST: return (Character) ch;
                    case Tags.LAST: return (Number) 200L;
                    default: return null;
                }
            }
            public static void main(String[] args) throws Exception {
                System.out.println(value(Tags.FIRST, 'x'));
                System.out.println(value(Tags.LAST, 'y'));
                System.out.println(Modifier.isStrict(Main.class.getDeclaredMethod("value", short.class, char.class).getModifiers()));
            }
        }"#,
    );
}
