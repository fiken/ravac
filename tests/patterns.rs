mod common;

use common::*;

#[test]
fn inherited_inner_classes_of_unbounded_wildcard_qualifiers_are_reifiable() {
    compare_diagnostics(
        "inherited-inner-wildcard-qualifier",
        &[(
            "B.java",
            r#"interface Q<R> {}
interface Rec {}
interface URec<U extends URec<U>> extends Rec {}
class Base<R extends Rec, U extends URec<U>, T> {
    final class Inner implements Q<U> {}
    Q<R> q() { return null; }
    Object m() { return q() instanceof Sub<?, ?, ?>.Inner u ? u : null; }
    static Object s(Base<?, ?, ?> f) { return f.q() instanceof Sub<?, ?, ?>.Inner u ? u : null; }
}
class Sub<R extends Rec, U extends URec<U>, T> extends Base<R, U, T> {}
"#,
        )],
        &[],
    );
}

#[test]
fn primitive_instanceof_operands_are_checked_in_every_condition() {
    compare_diagnostics(
        "primitive-instanceof-operands",
        &[(
            "Operands.java",
            r#"class Operands {
    record R(String value) {}
    void skip() {}
    boolean check(long wide, boolean flag) {
        if ((wide + 1) instanceof Number number) return number != null;
        if (skip() instanceof R(String text)) return text != null;
        return (flag ? wide : 2) instanceof java.util.List<String>;
    }
    void loop(int i) {
        do { break; } while (i instanceof Object);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn record_accessors_wrap_only_component_failures_outside_field_initializers() {
    let work = Workspace::new("record-accessor-failures");
    std::fs::write(work.0.join("Main.java"), r#"package demo;
class Main {
    record R(String value) {
        public String value() { throw new IllegalStateException("accessor"); }
    }
    record Good(String value) {}
    static Object good() { return new Good("x"); }
    static Object input() { return new R("x"); }
    static boolean guard() { throw new IllegalArgumentException("guard"); }
    static Object badInput() { throw new IllegalArgumentException("subject"); }
    static class Instance { boolean b = input() instanceof R(String s); }
    static class Static { static boolean b = input() instanceof R(String s); }
    public static void main(String[] args) {
        try { new Instance(); } catch (Throwable t) { show(t); }
        try { System.out.println(Static.b); } catch (ExceptionInInitializerError t) { show(t.getCause()); }
        try { boolean x = input() instanceof R(String s); } catch (Throwable t) { show(t); }
        try { boolean x = badInput() instanceof R(String s); } catch (Throwable t) { show(t); }
        try { boolean x = good() instanceof Good(String value) && guard(); } catch (Throwable t) { show(t); }
    }
    static void show(Throwable t) {
        System.out.println(t.getClass().getSimpleName() + " " + (t.getCause() == null ? "-" : t.getCause().getClass().getSimpleName()));
    }
}
"#).unwrap();
    success(
        ravac()
            .current_dir(&work.0)
            .args(["--release", "21", "-d", ".", "Main.java"]),
    );
    assert_eq!(
        String::from_utf8(execute(&work.0).stdout).unwrap(),
        concat!(
            "IllegalStateException -\n",
            "IllegalStateException -\n",
            "MatchException IllegalStateException\n",
            "IllegalArgumentException -\n",
            "IllegalArgumentException -\n",
        )
    );
}

#[test]
fn nested_record_accessors_run_after_the_outer_components() {
    let source = r#"package demo;
        class Main {
            static int order;
            record Outer(Object inner, double n) {
                public Object inner() { order = order * 10 + 1; return inner; }
                public double n() { order = order * 10 + 2; return n; }
            }
            record Inner(long n) {
                public long n() { order = order * 10 + 3; return n; }
            }
            public static void main(String[] args) {
                for (Object o : new Object[] { new Outer(new Inner(7), 2.0), new Outer("", 2.0) }) {
                    order = 0;
                    if (o instanceof Outer(Inner(var l), var d)) System.out.println(l + d);
                    System.out.println(order);
                }
            }
        }"#;
    let work = Workspace::new("nested-record-accessor-order");
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    for (mut compiler, output) in [(jdk("javac"), "ref"), (ravac(), "ours")] {
        success(
            compiler
                .current_dir(&work.0)
                .args(["--release", "21", "-d", output, "Main.java"]),
        );
        assert_eq!(execute(&work.0.join(output)).stdout, b"9.0\n123\n1\n");
    }
}

#[test]
fn pattern_boolean_values_join_on_the_stack() {
    let work = Workspace::new("pattern-boolean-stack");
    let source = r#"package demo;
        class Main {
            static boolean empty(Object o) { return o instanceof String s && s.isEmpty(); }
            static boolean value(Object o, long n) {
                try { return (!(o instanceof String s) || s.length() == n) == empty(o); }
                finally { System.out.print('.'); }
            }
            public static void main(String[] args) {
                for (Object o : new Object[]{null, "", "x"}) System.out.println(value(o, 0));
            }
        }"#;
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    let run = |mut compiler: std::process::Command, out| {
        success(compiler.current_dir(&work.0).args([
            "--release",
            "21",
            "-g",
            "-d",
            out,
            "Main.java",
        ]));
        let classes = work.0.join(out);
        let assembly = javap(&classes, "demo.Main");
        let (_, empty) = assembly
            .split_once("static boolean empty(java.lang.Object);")
            .unwrap();
        let (_, code) = empty.split_once("Code:").unwrap();
        let (instructions, attributes) = code.split_once("ireturn").unwrap();
        let binding = attributes
            .lines()
            .find(|line| line.ends_with(" s Ljava/lang/String;"))
            .unwrap();
        (
            execute(&classes).stdout,
            instructions.to_owned(),
            binding.to_owned(),
        )
    };
    assert_eq!(run(ravac(), "ours"), run(jdk("javac"), "reference"));
}

#[test]
fn bindings_after_loops_and_in_conditions_match_javac() {
    let src = r#"package demo;
        class Main {
            record Box(Object value) {}
            static String loop(Object o) {
                while (!(o instanceof String s)) {
                    o = String.valueOf(o);
                }
                return s;
            }
            static int labeled(Object o) {
                outer: for (; !(o instanceof Integer i); ) {
                    o = 7;
                    continue outer;
                }
                return i;
            }
            static boolean condition(Object o) {
                if (switch (o) { case String s -> s.isEmpty(); default -> false; }) return true;
                return false;
            }
            static boolean guarded(Object o) {
                return switch (o) {
                    case Integer i when i > 2 -> true;
                    default -> o instanceof Box(String t) && t.length() > 1;
                };
            }
            static int array(Object o) {
                return switch (o) {
                    case int[] a -> a.length;
                    default -> -1;
                };
            }
            static String initialized(Object o) {
                for (int i = 0; !(o instanceof String s); i++) {
                    o = "i" + i;
                }
                int i = 9;
                return s + i;
            }
            static String shadowed(Object o) {
                while (!(o instanceof String s)) {
                    final String s = "w";
                    o = s;
                }
                s += "!";
                return s;
            }
            static int fall(Object o) {
                switch (o) {
                    case String s:
                        return 1;
                    case null:
                    default:
                        return 2;
                }
            }
            public static void main(String[] args) {
                System.out.println(loop(42) + labeled("x"));
                System.out.println(condition("") + " " + guarded(3) + " " + guarded(new Box("ab")));
                System.out.println(array(new int[3]) + fall("s") + fall(null));
                Object local = "direct";
                if (local instanceof final String text) System.out.println(text);
                System.out.println(initialized(1) + shadowed(2));
            }
        }"#;
    assert_eq!(
        compare_program("pattern-bindings", src),
        b"427\ntrue true true\n6\ndirect\ni09w!\n"
    );
}

#[test]
fn binding_clashes_and_modifiers_report_like_javac() {
    for (body, flags) in [
        (
            "if (a instanceof String s && b instanceof String s) {}
             if (!(a instanceof String s) && !(b instanceof String s)) {} else { s.length(); }
             if (a instanceof String s || b instanceof Integer s) { s.length(); }
             if (n > 0 ? a instanceof Integer x : b instanceof String x) { x.intValue(); }
             boolean f = a instanceof String s ? b instanceof String s : true;
             f &= a instanceof String s && b instanceof String s;",
            &[][..],
        ),
        (
            "String s2 = \"\";
             if (a instanceof String s2) {}
             if (!(a instanceof String s3)) return;
             if (b instanceof Integer s3) {}
             if (a instanceof String s4) { String s4 = \"\"; }",
            &[],
        ),
        (
            "if (a instanceof static String s) {}
             if (a instanceof final final String t) {}
             if (a instanceof final String) {}",
            &[],
        ),
        (
            "while (!(a instanceof String s)) { while (true); break; }
             s.length();
             for (; a instanceof String j || n > 0; j.length()) { System.out.println(j); }
             if (u.length() > 0) System.out.println(u);",
            &["-XDshould-stop.at=FLOW"],
        ),
        (
            "switch (a) {
                 case String s: System.out.println(s);
                 case Integer i: break;
                 default: break;
             }
             switch (a) {
                 case String s, Integer i -> {}
                 default -> {}
             }",
            &[],
        ),
        (
            "if (a instanceof String s) { if (b instanceof String s) {} }
             if (a instanceof String s) if (b instanceof String s) {}
             if (a instanceof String s && (n > 0 && b instanceof Integer s)) {}
             if (a instanceof R(String s, String s)) {}
             if (a instanceof R(R(var s, var t), String s)) {}
             do {} while (!(a instanceof String s)); if (b instanceof String s) {}
             switch (a) { case String s: if (n > 0) if (b instanceof String s) {} default: }
             switch (a) { case String s -> { if (b instanceof String s) {} } default -> {} }
             switch (a) { case R(String s, R(var s, var t)) -> {} default -> {} }
             String q = \"\"; boolean f = u instanceof String q;
             n = undefined;",
            &[],
        ),
        (
            "int x; for (int i = 0; i < 3; x++) { int y; System.out.println(y); }",
            &[],
        ),
        (
            "if (a instanceof G(String s)) {}
             if (a instanceof G(G(var s))) {}
             if (a instanceof G(G g)) {}
             n = undefined;",
            &["-Xlint:rawtypes"],
        ),
        (
            "int i2 = 0;
             final int i1;
             switch (a) {
                 case Integer v when v > n -> {}
                 case String v when (i1 = 0) == i2++ -> {}
                 case Long v when v != null -> { v = null; }
                 default -> {}
             }
             n = 1;",
            &[],
        ),
    ] {
        compare_diagnostics(
            "pattern-diagnostics",
            &[(
                "Bad.java",
                &format!(
                    "class Bad {{ record R(Object a, Object b) {{}} record G<T>(T t) {{}} void t(Object a, Object b, int n) {{ {body} }} }}"
                ),
            )],
            flags,
        );
    }
}

#[test]
fn record_patterns_infer_from_bounds_and_wildcards_like_javac() {
    compare_program(
        "record-pattern-bounds",
        r#"package demo;
        public class Main {
            sealed interface I<T> {}
            record Box<V>(V v) implements I<V> {}
            record Num<V extends Number>(V v) implements I<V> {}
            static <Z extends I<String>> int bound(Z b) {
                return b instanceof Box(var s) ? s.length() : -1;
            }
            static <B extends CharSequence & Runnable, Z extends I<B>> int both(Z b) {
                return b instanceof Box(var s) ? s.length() : -1;
            }
            static int lower(I<? super String> b) {
                return b instanceof Box(var v) ? v.toString().length() : -1;
            }
            static int any(I<?> b) {
                return b instanceof Num(var v) ? v.intValue() : -1;
            }
            public static void main(String[] args) {
                System.out.println(bound(new Box<>("abc")) + " " + lower(new Box<>(new StringBuilder("xy")))
                    + " " + any(new Num<>(5L)));
            }
        }
    "#,
    );
}

#[test]
fn erroneous_record_patterns_report_like_javac() {
    const FLOW: &[&str] = &["-XDshould-stop.at=FLOW"];
    for (body, flags) in [
        ("if (o instanceof R(String s, var t)) {}", FLOW),
        ("if (o instanceof R(var a)) {}", FLOW),
        ("if (o instanceof R(var a, var b, int c, var d)) {}", FLOW),
        (
            "if (o instanceof P(byte b)) {} if (o instanceof P(Integer b)) {}",
            FLOW,
        ),
        (
            "if (o instanceof P(String s)) {} if (o instanceof R(P(var x), var y)) {}",
            FLOW,
        ),
        ("if (o instanceof G<String>(var v)) {}", FLOW),
        ("if (o instanceof R(G<String>(Integer v), var b)) {}", FLOW),
        (
            "if (o instanceof L(java.util.ArrayList<Integer> l)) {}",
            FLOW,
        ),
        ("switch (o) { case P(long l) -> {} default -> {} }", FLOW),
        ("if (o instanceof var(var x)) {}", FLOW),
        (
            "if (o instanceof R(var(var x), var y)) { y.hashCode(); }",
            FLOW,
        ),
        ("if (o instanceof String(var x)) {}", FLOW),
        ("if (o instanceof R(Integer(int x), var y)) {}", FLOW),
        ("if (o instanceof R(var(var x), var y)) {}", &[][..]),
        (
            "if (o instanceof R(var a, var b, var c)) { c.foo(); }",
            FLOW,
        ),
        (
            "if (o instanceof P(final String s)) {} if (o instanceof R(final P(var x), var y)) {}",
            FLOW,
        ),
        (
            "switch (o) { case final R(var a) -> {} default -> {} }",
            FLOW,
        ),
        (
            "if (o instanceof P(Undefined u)) {} if (o instanceof L(java.util.List<Undefined> l)) {}",
            FLOW,
        ),
    ] {
        compare_diagnostics(
            "erroneous-record-patterns",
            &[(
                "Bad.java",
                &format!(
                    "class Bad {{ record R(Object a, Object b) {{}} record P(int i) {{}} record G<T>(T t) {{}} record L(java.util.List<String> l) {{}} void t(Object o) {{ {body} }} }}"
                ),
            )],
            flags,
        );
    }
}

#[test]
fn pattern_feature_errors_continue_attribution_like_javac() {
    compare_diagnostics(
        "pattern-feature-recovery",
        &[(
            "Bad.java",
            "class Bad { void t(Object o) { switch (o) { case String: break; case Object x: break; } } }",
        )],
        &["--release", "20", "-XDshould-stop.at=FLOW"],
    );
}

#[test]
fn raw_record_patterns_on_wildcard_selectors_run_like_javac() {
    compare_program(
        "raw-record-wildcards",
        r#"package demo;
        public class Main {
            record Box<T>(T t) {}
            sealed interface S<T> permits Impl, Other {}
            record Impl<T>(T t) implements S<T> {}
            record Other<T>(java.util.List<T> l) implements S<T> {}
            static String a(Box<? extends CharSequence> b) { return b instanceof Box(var cs) ? "a" + cs : ""; }
            static String e(S<? extends Number> s) {
                return switch (s) { case Impl(var t) -> "" + t; case Other(var l) -> "" + l; };
            }
            static String g(Box<? extends Box<? extends Number>> b) { return b instanceof Box(Box(var n)) ? "" + n : ""; }
            static String i(Box<? extends CharSequence> b) {
                return switch (b) { case Box(String s) -> s; case Box(var x) -> "" + x; };
            }
            public static void main(String[] args) {
                System.out.println(a(new Box<>("x")) + e(new Impl<>(1)) + e(new Other<>(java.util.List.of(2)))
                    + g(new Box<>(new Box<>(3))) + i(new Box<>("s")) + i(new Box<>(new StringBuilder("b"))));
            }
        }
    "#,
    );
}

#[test]
fn uninferable_and_primitive_patterns_report_like_javac() {
    const FLOW: &[&str] = &["-XDshould-stop.at=FLOW"];
    for body in [
        "record R<T extends Number>() implements A<T> {} A<String> i = null; if (i instanceof R()) {}",
        "if (o instanceof int x) {}",
        "if (o instanceof Undefined x && x.foo()) {} int y = missing;",
        "switch (o) { case Undefined x when x.ok() -> {} default -> {} }",
    ] {
        compare_diagnostics(
            "uninferable-patterns",
            &[(
                "P.java",
                &format!("class P {{ interface A<T> {{}} void t(Object o) {{ {body} }} }}"),
            )],
            FLOW,
        );
    }
}

#[test]
fn erroneous_record_patterns_still_attribute_components_and_following_statements() {
    compare_diagnostics(
        "erroneous-record-components",
        &[(
            "Test.java",
            r#"class Test {
            record Empty() {}
            record Cell<T>(T value) {}
            void check(Object input) {
                if (input instanceof final (Cell<String>(int first, int extra))) {}
                if (input instanceof (int)) {}
                if (input instanceof Empty(Cell<Missing>())) {}
                if (input instanceof Empty(int a, int a)) {}
                if (input instanceof String(int[](), Unknown())) {}
                boolean b = input instanceof Cell<>(String s) input;
                String bad = 1;
            }
        }"#,
        )],
        &["-XDshould-stop.at=FLOW"],
    );
}

#[test]
fn final_on_record_patterns_and_component_bindings_matches_javac() {
    for pattern in [
        "final Box(String s)",
        "Box(final Box(String s))",
        "Box(@A Box(final))",
        "Box(final Box(final))",
        "Box(final , String s)",
    ] {
        let source = format!(
            "class P {{ @interface A {{}} record Box(Object x) {{}} boolean f(Object x) {{ return x instanceof {pattern}; }} }}"
        );
        compare_diagnostics("final-record-pattern", &[("P.java", &source)], &[]);
    }
    if success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        for body in ["return s;", "s = s.trim(); return s;"] {
            let source = format!(
                "class P {{ record Box(Object x) {{}} String f(Object x) {{ switch (x) {{ case Box(Box(final String s)) -> {{ {body} }} default -> {{ return null; }} }} }} }}"
            );
            compare_diagnostics("final-pattern-binding", &[("P.java", &source)], &[]);
        }
    }
}

#[test]
fn distinguishes_parenthesized_constants_from_case_patterns() {
    let output = compare_diagnostics(
        "parenthesized-case-constants",
        &[(
            "Test.java",
            r#"
        class Test {
            static final int N = 2;
            int select(int n) {
                return switch (n) { case (N), ((int) 3), (4 + 1) -> 1; default -> 0; };
            }
        }
    "#,
        )],
        &[],
    );
    assert!(output.is_empty());
}

#[test]
fn missing_pattern_types_recover_across_branches_and_captures() {
    compare_diagnostics(
        "missing-pattern-types",
        &[(
            "Test.java",
            r#"
        class Test {
            record Box<T>(T value) {}
            void check(Integer num, Object input) {
                if (num instanceof String text) {}
                if (input instanceof Box(Missing<String> value)) {
                    Runnable r = () -> value.run();
                }
                switch (input) {
                    case Missing value -> { int i = value; }
                    default -> {}
                }
                if (input instanceof Box(String first, Missing extra)) {}
                if (!(input instanceof Missing value)) return;
                value.run();
                String last = 1;
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn primitive_test_conversions_and_preview_metadata_match_jdk25() {
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        return;
    }
    let work = Workspace::new("primitive-instanceof-preview");
    std::fs::write(
        work.0.join("Main.java"),
        r#"class Earlier {}
class Main {
    enum E { A }
    static int calls;
    static Integer value() { calls++; return 16777217; }
    static <T extends Number> int unbox(T n) { return n instanceof int i ? i : -1; }
    static int narrow(long n) { if (n instanceof int i) return i; return -1; }
    static long widen(int n) { if (n instanceof long l) return l; return -1; }
    static boolean record(Object o) { return o instanceof Pair(byte b) && b == 42; }
    record Pair(int n) {}
    public static void main(String[] args) {
        System.out.println(value() instanceof float);
        System.out.println(calls + ":" + unbox(null) + ":" + unbox(42)
            + ":" + narrow(Long.MAX_VALUE) + ":" + widen(5) + ":" + record(new Pair(42)));
    }
}"#,
    )
    .unwrap();
    let mut results = Vec::new();
    for (mut compiler, out) in [(jdk("javac"), "javac"), (ravac(), "ravac")] {
        success(compiler.current_dir(&work.0).args([
            "--enable-preview",
            "--release",
            "25",
            "-d",
            out,
            "Main.java",
        ]));
        for name in ["Main", "Main$Pair", "Main$E"] {
            let bytes = std::fs::read(work.0.join(out).join(format!("{name}.class"))).unwrap();
            assert_eq!(&bytes[4..8], &[255, 255, 0, 69], "{name}");
        }
        let earlier = std::fs::read(work.0.join(out).join("Earlier.class")).unwrap();
        assert_eq!(&earlier[4..8], &[0, 0, 0, 69]);
        results.push(
            success(jdk("java").current_dir(&work.0).args([
                "--enable-preview",
                "-Xverify:all",
                "-cp",
                out,
                "Main",
            ]))
            .stdout,
        );
    }
    assert_eq!(results[0], results[1]);
    compare_diagnostics(
        "primitive-pattern-preview-werror",
        &[(
            "C.java",
            "class C { boolean f(int x) { return x instanceof float; } }",
        )],
        &[
            "--release",
            "25",
            "--enable-preview",
            "-Xlint:preview",
            "-Werror",
        ],
    );
}

#[test]
fn primitive_instanceof_checks_the_boxed_type_for_unchecked_casts() {
    if javac_major() < 25 {
        return;
    }
    compare_diagnostics(
        "primitive-instanceof-boxed",
        &[(
            "X.java",
            r#"public class X {
    static Comparable<Byte> exact(byte b) { return b instanceof Comparable<Byte> r ? r : null; }
    static Object raw(short s) { return s instanceof Comparable r ? r : null; }
    static Object unrelated(int i) { return i instanceof Comparable<String> r ? r : null; }
}
"#,
        )],
        &["--release", "25", "--enable-preview"],
    );
}
