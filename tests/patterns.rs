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
fn unassigned_bindings_stay_top_in_finalizer_copies() {
    let work = Workspace::new("pattern-finalizer-frames");
    let source = r#"package demo;
        class Main {
            record Box(Object value) {}
            static final java.util.concurrent.locks.Lock lock = new java.util.concurrent.locks.ReentrantLock();
            static int count;
            static int returns(Object o) {
                lock.lock();
                try { if (!(o instanceof String s)) return -1; return s.length(); }
                finally { if (count++ > 100) count = 0; lock.unlock(); }
            }
            static long loops(Object o, int x) {
                long h = 17;
                try {
                    if (!(o instanceof String s) || s.isEmpty()) return -1;
                    h += s.length();
                } finally {
                    for (int i = 0; i < 2; i++) h++;
                }
                return h;
            }
            static long either(Object o, int x) {
                long h = 17;
                try {
                    if (o instanceof String s && s.length() > x || x > 5) return -1;
                } finally {
                    if (x > 0) h++;
                }
                return h;
            }
            static long exits(Object o, int x) {
                long h = 0;
                outer:
                for (int k = 0; k < 3; k++) {
                    try {
                        try {
                            if (!(o instanceof Box(String t))) {
                                if (k == 0) continue;
                                if (k == 1) break outer;
                                throw new IllegalStateException();
                            }
                            while (!(o instanceof Integer i)) {
                                o = t.length();
                                if (x > 2) break outer;
                            }
                            h += i;
                        } finally {
                            h += x > 0 ? 10 : 20;
                        }
                    } catch (IllegalStateException e) {
                        h += 1000;
                    } finally {
                        synchronized (lock) { if (x > 1) h += 100; }
                    }
                }
                return h;
            }
            static int yields(Object o, int x) {
                return switch (o) {
                    case String s when s.length() > x -> {
                        try (java.io.StringReader r = new java.io.StringReader(s)) {
                            if (!(o instanceof CharSequence c) || c.isEmpty()) yield 1;
                            yield c.length();
                        } finally {
                            if (x > 0) count++;
                        }
                    }
                    case Box(Integer i) -> {
                        try { if (i > x) yield i; } finally { count += x > 0 ? 1 : 2; }
                        yield 2;
                    }
                    default -> 3;
                };
            }
            static int groups(Object o, int x) {
                try {
                    switch (x) {
                        case 1:
                            if (!(o instanceof String s) || s.length() > x) break;
                            long v = s.length() + x;
                            count += v;
                        case 2:
                            return x + count;
                    }
                } finally {
                    for (int w = 0; w < 2; w++) if (x > w) count++;
                }
                return -x;
            }
            public static void main(String[] args) {
                System.out.println(returns("abc") + " " + returns(1));
                System.out.println(loops("a", 1) + " " + loops(null, 2) + " " + either("ab", 1) + " " + either(null, 0));
                for (Object o : new Object[]{"s", new Box("abc"), new Box(1)})
                    for (int x = 0; x < 4; x++) System.out.print(exits(o, x) + " ");
                System.out.println();
                for (Object o : new Object[]{"", "ab", new Box(5), new Box(""), 1})
                    System.out.print(yields(o, 1) + " ");
                System.out.println(count);
                for (int x = 0; x < 4; x++) System.out.print(groups(x == 3 ? 1 : "s", x) + " ");
                System.out.println();
            }
        }"#;
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    for debug in ["-g", "-g:none"] {
        let run = |mut compiler: std::process::Command, out: &str| {
            let out = format!("{out}{debug}").replace(':', "-");
            success(compiler.current_dir(&work.0).args([
                "--release",
                "21",
                debug,
                "-d",
                &out,
                "Main.java",
            ]));
            execute(&work.0.join(out)).stdout
        };
        let ours = run(ravac(), "ours");
        assert_eq!(ours, run(jdk("javac"), "reference"));
        assert!(ours.starts_with(b"3 -1\n20 -1 -1 17\n"));
    }
}

#[test]
fn bindings_of_earlier_case_groups_leave_their_slots_unassigned() {
    let src = r#"package demo;
        class Main {
            static boolean t(boolean b) { return b; }
            static int loops(int a, boolean z, Object o) {
                int h = 0;
                switch (a) {
                    case 5:
                        Object on = o;
                        for (int i = 0; !(on instanceof String s) || s.isEmpty(); i++) on = "f" + i;
                        int u;
                        if (a <= 3 ? t(false) : z) u = 1; else u = s.length();
                        h += u;
                    case 1:
                        while (!(o instanceof Integer n)) o = h;
                        long w;
                        if (z ? t(true) : a > 1) w = n; else w = 2;
                        h += w;
                        break;
                    default:
                        int v = 3;
                        if (z) v++;
                        h += v;
                }
                return h;
            }
            static int exits(int a, boolean z, Object o) {
                int h = 0;
                switch (a) {
                    case 5:
                        if (!(o instanceof String s)) break;
                        int u = s.length();
                        h += u;
                    case 1:
                        if (z) h++;
                        double d = h;
                        h += 2;
                        if (!(o instanceof CharSequence c) || c.isEmpty()) return h;
                        long q;
                        try { if (z) return h + c.length(); q = (long) d; } finally { if (a > 1) h++; }
                        h += q;
                    default:
                        int v;
                        if (z ? t(false) : a > 5) v = 1; else v = 2;
                        h += v;
                }
                return h;
            }
            record Rec(Object o, int n) {}
            static int records(int a, boolean z, Object o) {
                int h = 0;
                switch (o) {
                    case Rec(String s, int n):
                        int u = s.length();
                        h += u + n;
                        break;
                    case Rec(Object q, int n) when n > 1:
                        if (z) h++;
                        int w = 3;
                        if (!(q instanceof Integer i)) break;
                        long y;
                        if (z ? t(true) : a > 1) y = i; else y = w;
                        h += y;
                        break;
                    case null:
                    default:
                        h--;
                }
                return h;
            }
            public static void main(String[] args) {
                for (Object o : new Object[]{new Rec("abc", 1), new Rec(4, 2), new Rec(4, 1), new Rec(null, 5), "s"})
                    System.out.print(records(2, true, o) + records(1, false, o) + " ");
                for (Object o : new Object[]{"", "ab", 7, null})
                    for (int a : new int[]{5, 1, 0})
                        System.out.print(loops(a, a > 1, o) + loops(a, a < 1, o) + " " + exits(a, a > 1, o) + exits(a, a < 5, o) + " ");
                System.out.println();
            }
        }"#;
    assert!(compare_program("pattern-case-group-frames", src).starts_with(b"8 8 -2 1 -2 6 32 "));
}

#[test]
fn bindings_assigned_on_one_path_are_unassigned_after_a_dropped_goto() {
    let src = r#"package demo;
        class Main {
            record Rec(Object o, int n) {}
            static int breaks(int a, boolean z, Object o) {
                int h = 0;
                switch (a) {
                    default:
                        if (z) h++;
                    case 1:
                        if (!(o instanceof String s)) {
                            h += 2;
                            break;
                        }
                }
                Object v = null;
                switch (a + "") {
                    default:
                        if (!(o instanceof Rec(Object q, int n))) {
                            h += 4;
                            break;
                        }
                }
                long w = a > 2 ? 8 : 16;
                return h + (int) w + (v == null ? 0 : 1);
            }
            static int continues(int a, boolean z, Object o) {
                int h = 0;
                for (int i = 0; i < a; i++)
                    switch (i) {
                        default:
                            if (!(o instanceof String s)) {
                                h += z ? 1 : 2;
                                continue;
                            }
                    }
                return h;
            }
            public static void main(String[] args) {
                Object[] values = {"x", 2, new Rec("r", 3), null};
                for (int a : new int[] {0, 1, 3})
                    for (Object o : values)
                        System.out.print(breaks(a, a > 1, o) + " " + continues(a, a < 1, o) + " ");
                System.out.println();
            }
        }"#;
    assert!(compare_program("pattern-dropped-goto-frames", src).starts_with(b"20 0 22 0 18 0 "));
}

#[test]
fn large_pattern_groups_keep_wide_slots_and_slotless_constants() {
    let chain: String = (0..24)
        .map(|i| format!("value instanceof W(long l{i}, Object x{i}) && l{i} == {i} ? l{i} : "))
        .collect();
    let source = format!(
        r#"package demo;
        class Main {{
            record W(long number, Object text) {{}}
            static long pick(Object value) {{
                final int missing = -1;
                return {chain}missing;
            }}
            public static void main(String[] args) {{
                System.out.println(pick(new W(0, "a")) + " " + pick(new W(23, "b")) + " " + pick(null));
            }}
        }}"#
    );
    assert_eq!(compare_program("large-pattern-group", &source), b"0 23 -1\n");
}

#[test]
fn blank_locals_after_wide_bindings_are_unassigned_at_their_slots() {
    let src = r#"package demo;
        class Main {
            record W(long l, Object q) {}
            static int blank(int a, boolean z, Object o) {
                int h = 0;
                switch (a) {
                    case 5:
                        if (!(o instanceof W(long l, Object q))) break;
                        int u;
                        if (z) u = 1; else u = 2;
                        h += u + l;
                }
                return h;
            }
            static int earlier(int a, Object o, Object p) {
                int h = 0;
                switch (p) {
                    case Long n:
                        break;
                    default:
                        if (!(o instanceof W(long l, Object q))) break;
                        int k = 0;
                        h += a > 1 ? a : (int) l;
                }
                return h;
            }
            public static void main(String[] args) {
                System.out.println(blank(5, true, new W(3, "q")) + " " + blank(5, false, "x") + " "
                    + earlier(1, new W(3, "q"), "p") + " " + earlier(1, "x", 2L));
            }
        }"#;
    assert_eq!(compare_program("pattern-wide-binding-blank-frames", src), b"4 0 3 0\n");
}

#[test]
fn case_bindings_in_slots_of_blank_case_locals_stay_assigned() {
    let src = r#"package demo;
        class Main {
            record P(Object a, Integer b) {}
            record Dd(double d, String s) {}
            record W(long l, double d, Object q) {}
            record R(int a) {}
            static long blank(Object o, Object p) {
                long h = 0;
                switch (o) {
                    case P(Object a, Integer i):
                        Object z;
                        if (h > 0) z = p; else z = o;
                        h++;
                        break;
                    case Dd(double d, String s):
                        h += s.length();
                        break;
                    default:
                        h += 7;
                }
                return h;
            }
            static long wide(Object o) {
                long h = 0;
                switch (o) {
                    case W(long l, double d, Object q):
                        int b = 3;
                        h += b + l;
                        break;
                    case Long n:
                        h += n;
                        break;
                    case String s:
                        h += s.length();
                        break;
                    default:
                        h += 7;
                }
                return h;
            }
            static int nested(int k, Object o) {
                int h = k;
                switch (k) {
                    case 6:
                        int a = 1;
                    case 9:
                        switch (o) {
                            case Integer p:
                                long b;
                                break;
                            case R(int p) when p > 2:
                                h += p;
                                break;
                            case R(int p):
                                int c = 4;
                            case null, default:
                                h++;
                        }
                }
                return h;
            }
            static int argument(int k, Object o) {
                return Math.max(k, switch (k) { case 1 -> 2; default -> 3; }) + switch (o) {
                    case W(long l, double d, Object q):
                        int b;
                        if (k > 1) b = 3; else b = 4;
                        yield b + (int) l;
                    case Long n:
                        yield (int) (long) n;
                    case String s:
                        yield s.length();
                    default:
                        yield 7;
                };
            }
            public static void main(String[] args) {
                for (Object o : new Object[] { new P(1, 2), new Dd(1, "xy"), new W(4, 2, "q"), 5L, "abc", 'c', 8, new R(1), new R(3) })
                    System.out.print(blank(o, o) + " " + wide(o) + " " + nested(6, o) + " " + nested(9, o) + " "
                        + argument(1, o) + " " + argument(2, o) + ", ");
            }
        }"#;
    compare_program("pattern-bindings-in-blank-slots", src);
}

#[test]
fn conditional_arms_keep_the_slots_of_negated_bindings() {
    let src = r#"package demo;
        public class Main {
            record P(Object l, Object r) {}
            static Object box(int i) { return i; }
            static Object pair(int a, int b) { return a > b ? new P(a, b) : (Object) a; }
            static long widened(int a) {
                long l = !(box(a) instanceof Integer b) ? a : b;
                return l;
            }
            static long record(int a, int e) {
                long l = !(pair(a, e) instanceof P(Integer f, Integer b)) ? e : b;
                return l;
            }
            static int nested(int a, int e) {
                return !(pair(a, e) instanceof P(Integer f, Integer b)) ? (box(e) instanceof Integer c ? e : a) : (a > 3 ? b : f) + b;
            }
            static int arm(int a, int e) {
                return !(pair(a, e) instanceof P(Integer f, Integer b)) ? (box(e) instanceof Integer c ? e : a) : switch (a) {
                    case 1 -> { int q = 5; int r = 6; yield q + r; }
                    case 2 -> { long q = b + 5; long r = 6; yield (int) (q + r); }
                    default -> b;
                } + b * 100;
            }
            static boolean condition(int a, int e) {
                boolean z = !(pair(a, e) instanceof P(Integer f, Integer b)) ? box(e) instanceof Integer c && c > 2 : (a > 3 ? b : f) + b > 3;
                return z;
            }
            static double twice(int a, int e) {
                double z = !(pair(a, e) instanceof P(Integer f, Integer b)) ? (box(e) instanceof Integer c && c > 2 ? c : 4L) : (a > 3 ? b : f) + b;
                return z + (!(pair(e, a) instanceof P(Integer f, Integer b)) ? (box(e) instanceof Integer c ? c : a) : f);
            }
            public static void main(String[] args) {
                for (int i = 0; i < 6; i++)
                    for (int j = 0; j < 5; j++)
                        System.out.print(widened(i) + " " + record(i, j) + " " + nested(i, j) + " " + arm(i, j) + " "
                            + condition(i, j) + " " + twice(i, j) + ", ");
            }
        }"#;
    compare_program("pattern-conditional-arm-bindings", src);
}

#[test]
fn joins_align_assigned_and_blank_wide_bindings() {
    let src = r#"package demo;
        public class Main {
            record Box(int v, long w) {}
            static int either(Object o, Object p, boolean c) {
                int h = 0;
                switch (o) {
                    case Integer i:
                        int k = 0;
                        if (!(p instanceof Box(int x, var y)) || !(o.equals(x) && c)) h += c ? k + 1 : 3;
                        else h += (int) y + k;
                    default:
                        h++;
                }
                return h;
            }
            public static void main(String[] args) {
                System.out.println(either(1, new Box(1, 5), true) + " " + either(1, new Box(2, 5), true) + " "
                    + either(1, "s", false) + " " + either("s", "s", true));
            }
        }"#;
    compare_program("pattern-join-wide-bindings", src);
}

#[test]
fn merged_record_cases_compile_under_held_operands() {
    let src = r#"package demo;
        public class Main {
            record A(int x) {}
            record B(A a, String s) {}
            static int operand(int k, Object o) {
                int h = k + switch (o) {
                    case B(A(int x), String s) when s.length() > 1 -> x * 2;
                    case B(A(int x), String s) -> x - 1;
                    default -> 7;
                };
                return Math.max(h, switch (o) {
                    case B(A(int x), String s) when s.isEmpty() -> 100;
                    case B(A(int x), String s) -> x;
                    default -> 0;
                });
            }
            public static void main(String[] args) {
                System.out.println(operand(1, new B(new A(4), "xy")) + " " + operand(1, new B(new A(4), "")) + " "
                    + operand(1, new B(new A(4), "x")) + " " + operand(1, "s"));
            }
        }"#;
    compare_program("merged-cases-held-operand", src);
}

#[test]
fn yielded_conditions_leave_their_bindings_before_the_branch() {
    let src = r#"package demo;
        public class Main {
            record P(int x, Object y) {}
            static int calls;
            static boolean t(int i) { calls++; return (i & 1) == 0; }
            static int crossed(int i, Object o) {
                if (switch (i) { case 1 -> t(1); default -> { try { yield o instanceof String s; } finally { calls++; } } }) i++;
                while (switch (i) { case 1 -> t(1); default -> { try { yield !(o instanceof String s) || t(s.length()); } finally { calls++; } } } && i < 9) i += 2;
                return (switch (i) { case 2 -> t(i); default -> {
                    try { yield o instanceof P(int x, String s) && x > s.length(); } catch (IllegalStateException e) { yield t(i); } finally { calls++; }
                } }) ? i : -i;
            }
            static int held(int i, Object o) {
                return i + Math.max(i, (switch (i) {
                    case 1 -> { try { yield t(i); } finally { calls++; } }
                    case 2 -> o instanceof String s && s.length() > 1;
                    case 3 -> !(o instanceof P(int x, var y)) || x > 2;
                    default -> { if (o instanceof P(var x, String s)) yield !(o instanceof P(int z, Integer k)); yield o instanceof P p && t(p.x()); }
                }) ? 10 : 20);
            }
            static int plain(int i, Object o) {
                if (switch (i) { case 1 -> t(1); default -> { t(2); yield !(o instanceof String s && s.length() > 1); } }) i++;
                return i;
            }
            public static void main(String[] args) {
                for (Object o : new Object[] { "", "ab", "abc", 1, new P(1, "s"), new P(4, "ab"), new P(3, 4) })
                    for (int i = 0; i < 5; i++)
                        System.out.print(crossed(i, o) + " " + held(i, o) + " " + plain(i, o) + " " + calls + ", ");
            }
        }"#;
    compare_program("pattern-yielded-conditions", src);
}

#[test]
fn record_cases_in_guards_of_tested_switches_compile() {
    let src = r#"package demo;
        public class Main {
            record P(Object a, Object b) {}
            record Q(int x, Object y) {}
            static int guarded(Object o, Object p) {
                int h = 0;
                switch (o) {
                    case P(Object a, Q(int x, String s)) when switch (p) {
                        case P(Integer i, Integer j) -> i > j;
                        case P(Integer i, String t) when t.length() > 1 -> a instanceof Integer;
                        case Q(int y, P(Object q, var r)) -> y > x;
                        default -> s.isEmpty();
                    }:
                        int k = x + s.length();
                        h += k;
                        break;
                    case Q(int x, Object y) when !(p instanceof P(Object a, Integer i)) || i > x:
                        long l = x;
                        h -= (int) l;
                        break;
                    default:
                        h += 100;
                }
                return h;
            }
            public static void main(String[] args) {
                Object[] values = { new P(1, new Q(2, "ab")), new P("a", new Q(3, "")), new P(2, 1), new P(1, 2), new P(1, "abc"),
                    new Q(1, 2), new Q(5, new P(1, 2)), "s" };
                for (Object o : values) for (Object p : values) System.out.print(guarded(o, p) + " ");
            }
        }"#;
    compare_program("pattern-guard-record-cases", src);
}

#[test]
fn case_bindings_after_blank_locals_of_earlier_cases_stay_assigned() {
    let src = r#"package demo;
        public class Main {
            record D(double d, String s) {}
            static long body(int a, Object p, boolean c) {
                long h = a;
                switch (p) {
                    case D(double d, String s) when c || a > 2: {
                        double z;
                        int k = s.length();
                        h += k;
                        break;
                    }
                    case D(double d, String s) when !(!(s instanceof String t) || t.isEmpty()):
                        int k = t.length();
                        h += k + (long) d;
                        break;
                    default:
                        h += 7;
                }
                return h;
            }
            static long operand(int a, Object p, boolean c) {
                return Math.max(a, (switch (p) {
                    case D(double d, String s) when c || a > 2 -> { double z; yield (c ? a : 0) + s.length(); }
                    case D(double d, String s) when !(!(s instanceof String t)) -> { if (c) {} yield a + t.length(); }
                    default -> a;
                }));
            }
            public static void main(String[] args) {
                for (Object p : new Object[] { new D(1, "ab"), new D(2, ""), 1 })
                    for (int a = 1; a < 4; a++)
                        System.out.print(body(a, p, true) + " " + body(a, p, false) + " " + operand(a, p, true) + " " + operand(a, p, false) + ", ");
            }
        }"#;
    compare_program("pattern-slots-after-blank-locals", src);
}

#[test]
fn locals_after_wide_bindings_are_unassigned_in_their_initializers() {
    let src = r#"package demo;
        public class Main {
            record L(long w, String s, double d) {}
            record Pair(Object a, Object b) {}
            static int typed(Object o, int i) {
                switch (o) {
                    case L all:
                        int n = switch (o) {
                            case L(long w, var s, var d) when s.length() > i -> { yield (int) w + i; }
                            default -> { yield all.s().length(); }
                        };
                        var m = o instanceof L(long w, var s, double d) && (i > 0 ? w > 1 : d > 1) ? s.length() : i;
                        return n * 100 + m;
                    default:
                        return i;
                }
            }
            static Object allocated(Object o, int i) {
                return new Pair(o instanceof L(long w, var s, double d) && (i > 0 ? w > 1 : d > 1) ? s : "none",
                    switch (o) { case L(var w, var s, var d) when i < w -> { yield w; } default -> { yield i > 0 ? 1 : 2; } });
            }
            public static void main(String[] args) {
                for (Object o : new Object[] { new L(1, "ab", 2), new L(7, "", 0), "s" })
                    for (int i = 0; i < 3; i++)
                        System.out.print(typed(o, i) + " " + allocated(o, i) + ", ");
            }
        }"#;
    compare_program("pattern-wide-before-initializer", src);
}

#[test]
fn dropped_conditions_leave_no_empty_handlers() {
    let src = r#"package demo;
        public class Main {
            static boolean flag = true;
            static int conditional(int i) {
                return true ? i : (switch (i) {
                    case 1 -> { try { yield true; } catch (IllegalStateException e) { yield false; } }
                    default -> flag;
                }) ? i : 5;
            }
            static boolean shorted(int i, Object o) {
                return true || switch (o) {
                    case String s -> { try { yield true; } catch (IllegalStateException e) { yield s.isEmpty(); } }
                    default -> flag;
                };
            }
            static int live(int i) {
                int r = i;
                try { } catch (RuntimeException e) { r = 3; }
                try { return r; } finally { try { } finally { flag = !flag; } }
            }
            public static void main(String[] args) {
                System.out.println(conditional(1) + " " + shorted(1, "a") + " " + live(2) + flag);
            }
        }"#;
    compare_program("pattern-dropped-handlers", src);
}

#[test]
fn decided_conditions_declare_the_bindings_of_the_dropped_branch() {
    let src = r#"package demo;
        public class Main {
            record P(int x, Object y) {}
            static int decided(Object o, int i) {
                if (true || !(o instanceof String s)) i++; else i += s.length();
                switch (i) {
                    case 2:
                        if (!(1 > 2) || !(o instanceof P(var x, P(int z, var y)))) {} else { i += x + z; }
                    default:
                        if (true || !(o instanceof Integer n)) return i; else return n;
                }
            }
            public static void main(String[] args) {
                System.out.println(decided("ab", 1) + " " + decided(new P(1, "s"), 2));
            }
        }"#;
    compare_program("pattern-decided-bindings", src);
}

#[test]
fn erased_reference_operands_keep_their_type_below_branches() {
    let src = r#"package demo;
        public class Main {
            interface Named {}
            static class Item implements Named {}
            static class Box<T extends Named> {
                T v;
                Box(T v) { this.v = v; }
            }
            static <T> T id(T t) { return t; }
            static <T, R> R apply(T t, java.util.function.Function<T, R> f) { return f.apply(t); }
            static int fields(Box<Item> b, int n) {
                int r = 0;
                if (b.v == (n == 0 ? id(b.v) : b.v)) r++;
                if (id(b.v) != (switch (n) { case 0 -> b.v; case 1 -> { try { yield id(b.v); } finally { r += 2; } } default -> new Item(); })) r += 4;
                return r;
            }
            static boolean calls(Object o, Long l) {
                return id(l) != apply(switch (o) { case String s -> s; default -> "x"; }, x -> l);
            }
            static boolean boxed(Long l, int n) {
                return id(l) == (n > 0 ? 1 : 2L) && id(n) == (switch (n) { case 1 -> 1; default -> 0; });
            }
            public static void main(String[] args) {
                for (int n = 0; n < 3; n++)
                    System.out.print(fields(new Box<>(new Item()), n) + " " + calls("s", 1000L + n) + " " + boxed(1L, n) + ", ");
            }
        }"#;
    compare_program("erased-held-operand", src);
}

#[test]
fn assigned_operands_keep_the_type_of_their_value_below_branches() {
    let src = r#"package demo;
        public class Main {
            static class Box<T> {
                T v;
                T get() { return v; }
            }
            static <T> T id(T t) { return t; }
            static String test(Box<String> b, Box<Integer> i, Object o, int n) {
                boolean concat = (b.v = "q" + n) == (n > 0 ? b.v : "x");
                boolean read = (b.v = b.get()) == (n > 0 ? b.v : "x");
                boolean nested = (b.v = b.v = id(b.v)) != (n > 1 ? b.v : "x");
                boolean cast = (b.v = (String) o) == (n > 0 ? b.v : "x");
                boolean chosen = (b.v = n > 0 ? "a" : b.v) == (n > 0 ? b.v : "x");
                boolean boxed = (i.v = id(5)) != (n > 0 ? i.v : null);
                return concat + " " + read + " " + nested + " " + cast + " " + chosen + " " + boxed;
            }
            public static void main(String[] args) {
                for (int n = 0; n < 3; n++)
                    System.out.println(test(new Box<>(), new Box<>(), "o", n));
            }
        }"#;
    compare_program("assigned-held-operand", src);
    let [ours, reference] = compiled_by_both("assigned-held-operand-frames", src, |classes| {
        let stacks = javap(classes, "demo.Main");
        let stacks = stacks.lines().filter(|l| l.contains("stack = [ "));
        stacks.map(str::to_owned).collect::<Vec<_>>()
    });
    assert_eq!(ours, reference);
}

#[test]
fn yielded_conditions_load_their_value_like_javac() {
    let src = r#"package demo;
        public class Main {
            record P(Object a, Object b) {}
            static boolean f(Object o, int i, boolean b) {
                return switch (i) {
                    case 0 -> b;
                    case 1 -> { yield (o instanceof String s) & b; }
                    case 2 -> { yield (o instanceof String s) ^ (o instanceof P(String t, var u)); }
                    case 3 -> { yield b | (o instanceof P(var t, Integer u)); }
                    case 4 -> { yield o instanceof String s ? s.isEmpty() : b; }
                    case 5 -> { yield !(o instanceof P(String s, var t) ? b : i > 2); }
                    default -> { yield o instanceof String s && s.length() > 1; }
                } ? b : !b;
            }
            public static void main(String[] args) {
                for (Object o : new Object[] { "", "abc", 1, new P("", 1), new P(1, "") })
                    for (int i = 0; i < 7; i++)
                        System.out.print(f(o, i, true) + " " + f(o, i, false) + ", ");
            }
        }"#;
    compare_program("pattern-yielded-values", src);
    let [ours, reference] = compiled_by_both("pattern-yielded-values-code", src, |classes| {
        instructions(classes, "demo.Main")
    });
    assert_eq!(ours, reference);
}

#[test]
fn yielded_conditions_assign_variables_per_outcome() {
    let src = r#"package demo;
        public class Main {
            static int f(Object o, int i, boolean b) {
                int x;
                if (switch (i) { default -> { yield o instanceof String s && (x = s.length()) > 0; } }) return x;
                if (!switch (i) { default -> { yield !(o instanceof Integer n) || (x = n) > 0; } }) return x;
                if (switch (i) { default -> { yield o instanceof String s ? b && (x = i) > 1 : false; } }) return x;
                if (switch (i) { default -> { yield o instanceof Long l ? b ? (x = i) > 0 : false : (x = 7) < i; } }) return x;
                if (switch (i) { default -> { yield true && (o instanceof Long l && (x = 9) > i); } }) return x;
                final int y;
                if (switch (i) { default -> { yield o instanceof Long l && (y = i) > 1; } }) return y;
                int z;
                if (switch (i) { default -> { yield (o instanceof String m ? (z = i) > 0 : switch (i) { default -> b && (z = 8) > i; }); } }) return z;
                return -1;
            }
            public static void main(String[] args) {
                for (Object o : new Object[] {"ab", 5, 3L, 'c'})
                    for (int i = 0; i < 9; i += 4)
                        System.out.print(f(o, i, true) + " " + f(o, i, false) + " ");
            }
        }"#;
    // The JVM rejects javac's class, which forgets the assignments where it loads the value.
    let work = Workspace::new("pattern-yielded-assignments");
    std::fs::write(work.0.join("Main.java"), src).unwrap();
    success(ravac().current_dir(&work.0).args(["-d", ".", "Main.java"]));
    assert_eq!(
        String::from_utf8_lossy(&execute(&work.0).stdout),
        "2 2 2 2 2 2 8 -1 8 -1 7 7 9 9 4 9 8 9 8 -1 8 -1 7 7 "
    );
    let output = compare_program(
        "pattern-yielded-field-assignments",
        r#"package demo; class Main {
            final int f;
            Main(Object o, int i, boolean b) {
                if (switch (i) { default -> { yield (o instanceof String m ? (this.f = 1) > 0 : switch (i) { default -> { if (b) throw new IllegalStateException(); yield false; } }); } }) System.out.print(f);
                else throw new IllegalArgumentException();
            }
            public static void main(String[] args) { new Main("", 0, true); }
        }"#,
    );
    assert_eq!(output, b"1");
    compare_diagnostics(
        "pattern-yielded-assignment-errors",
        &[(
            "X.java",
            r#"class X {
    void f(Object o, int i, boolean b, Boolean w) {
        int x;
        if (switch (i) { default -> { yield o instanceof String s ? (x = 1) > 0 : w; } }) System.out.println(x);
        int y;
        if (switch (i) { default -> { yield o instanceof String s ? b || (y = 1) > 0 : false; } }) System.out.println(y);
        int z;
        if (switch (i) { default -> { yield o instanceof String s && (z = 1) > 0; } }) {} else System.out.println(z);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn mistyped_conditional_yields_in_conditions_match_javac() {
    compare_diagnostics(
        "mistyped-conditional-yields",
        &[(
            "X.java",
            r#"class X {
    String str;
    static <T> T id(T t) { return t; }
    static void none() {}
    void f(Object o, int i, boolean b, Boolean w, String t) {
        if (switch (i) { default -> { yield o instanceof String s ? s : 1; } }) {}
        if (switch (i) { default -> { yield b ? "s" : 1; } }) {}
        if (switch (i) { default -> { yield (o instanceof String s) ? 1 : 2; } }) {}
        if (switch (i) { default -> { yield o instanceof String s ? none() : true; } }) {}
        if (switch (i) { default -> { yield o instanceof String s ? missing : 1; } }) {}
        if (switch (i) { default -> { yield !(o instanceof String s ? s : true); } }) {}
        if (switch (i) { default -> "s"; }) {}
        if (b ? "s" : 1) {}
        if (b ? (b ? this.str : 1) : id(true)) {}
        while (o instanceof String s ? s : w) {}
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn decided_conditions_drop_their_record_accessors() {
    let src = r#"package demo;
        public class Main {
            record Box(int v, long w) {}
            record Pair(Object a, Object b) {}
            static int decided(Object o) {
                int h = 0;
                if (1 < 2 || !(o instanceof Pair(Box(int x, long y), String s))) h++;
                if (o instanceof Box(int v, long w)) h += v;
                return h;
            }
            static int skipped(Object o) {
                int h = o.hashCode() & 1;
                for (; false && o instanceof Pair(Box(int x, long y), String s); ) h += x;
                return h;
            }
            public static void main(String[] args) {
                Object box = new Box(3, 4);
                System.out.println(decided(new Pair(box, "s")) + " " + decided(box) + " " + skipped(box));
            }
        }"#;
    compare_program("pattern-decided-condition", src);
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

/// What `view` sees in the classes of `demo.Main` from ravac and from javac.
fn compiled_by_both<T>(name: &str, source: &str, view: impl Fn(&std::path::Path) -> T) -> [T; 2] {
    let work = Workspace::new(name);
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    [(ravac(), "ours"), (jdk("javac"), "reference")].map(|(mut compiler, out)| {
        let args = ["--release", "21", "-d", out, "Main.java"];
        success(compiler.current_dir(&work.0).args(args));
        view(&work.0.join(out))
    })
}

/// Instruction lines of `javap` for `class`.
fn instructions(classes: &std::path::Path, class: &str) -> Vec<String> {
    javap(classes, class)
        .lines()
        .filter(|line| {
            line.split_once(':')
                .is_some_and(|(pc, _)| !pc.is_empty() && pc.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn merged_record_cases_read_components_as_their_inferred_types() {
    let work = Workspace::new("merged-component-types");
    let source = r#"package demo;
        import java.io.*;
        import java.util.function.*;
        class Main {
            sealed interface R<T, E> {}
            record Ok<T, E>(T v) implements R<T, E> {}
            record Er<T, E>(E e) implements R<T, E> {}
            sealed interface S<E extends Throwable, T> {}
            record Two<E extends Throwable, T>(T t, E e) implements S<E, T> {}
            sealed interface H<B> {}
            record Box<B>(B b) implements H<B> {}
            static String wildcard(R<? extends Number, ? extends Throwable> r) {
                return switch (r) {
                    case Ok<?, ?> o -> "ok";
                    case Er(RuntimeException x) -> "rt" + x.getMessage();
                    case Er(var e) -> "e" + e.getMessage();
                };
            }
            static String typed(R<Integer, Exception> r) {
                return switch (r) {
                    case Ok(var v) -> "ok" + v.intValue();
                    case Er(RuntimeException x) when x.getMessage() != null -> "rt" + x.getMessage();
                    case Er<Integer, Exception>(IOException x) -> "io" + x.getMessage();
                    case Er(Exception e) -> "e" + e;
                };
            }
            static <N extends Number & Comparable<N>> void statement(R<N, ?> r) {
                switch (r) {
                    case Ok(Integer i) -> System.out.println(i + 1);
                    case Ok(Long l) -> System.out.println(l + 2);
                    case Ok(var n) -> System.out.println(n == null ? 0 : n.intValue() + n.compareTo(n));
                    case Er<N, ?> e -> System.out.println("e");
                }
            }
            static String two(S<Exception, Integer> s) {
                return switch (s) {
                    case Two(Integer i, RuntimeException x) when i > 1 -> "rt" + i;
                    case Two(Integer i, IOException x) -> "io" + i;
                    case Two(var i, var x) -> "x" + (i == null ? 0 : i.intValue()) + x.getMessage();
                };
            }
            static String last(S<Exception, Box<Object>> s) {
                return switch (s) {
                    case Two(Box(String t), IOException x) -> "io" + t;
                    case Two(Box(var t), RuntimeException x) -> "rt" + t;
                    case Two(var b, var x) -> "last" + b + x.getMessage();
                };
            }
            static String nested(H<Box<? extends Exception>> b) {
                Supplier<String> s = () -> switch (b) {
                    case Box(Box(RuntimeException x)) -> "rt" + x.getMessage();
                    case Box(Box(IOException x)) -> "io" + x.getMessage();
                    case Box(Box(var x)) -> "x" + x.getMessage();
                    case Box(var x) -> "box" + x;
                };
                return s.get();
            }
            public static void main(String[] args) {
                for (Exception e : new Exception[] {new Exception("a"), new RuntimeException("b"),
                        new RuntimeException(), new IOException("c")}) {
                    System.out.println(wildcard(new Er<>(e)) + " " + typed(new Er<>(e)) + " "
                            + two(new Two<>(1, e)) + " " + two(new Two<>(2, e)) + " "
                            + nested(new Box<>(new Box<>(e))));
                }
                System.out.println(typed(new Er<>(null)) + typed(new Ok<>(4)) + nested(new Box<>(null))
                        + two(new Two<>(null, new IOException("n"))));
                System.out.println(last(new Two<>(null, new IOException("l"))) + last(new Two<>(new Box<>("s"), new IOException()))
                        + last(new Two<>(new Box<>(1), new RuntimeException())) + last(new Two<>(new Box<>(1), new IOException("m"))));
                statement(new Ok<>(1));
                statement(new Ok<>(1L));
                statement(new Ok<>(1.5));
                statement(new Ok<Integer, String>(null));
                statement(new Er<Integer, String>(null));
            }
        }"#;
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    let run = |mut compiler: std::process::Command, out: &str| {
        let args = ["--release", "21", "-d", out, "Main.java"];
        success(compiler.current_dir(&work.0).args(args));
        let classes = work.0.join(out);
        (
            execute(&classes).stdout,
            instructions(&classes, "demo.Main"),
        )
    };
    assert_eq!(run(ravac(), "ours"), run(jdk("javac"), "reference"));
}

#[test]
fn record_components_are_tested_against_a_second_bound() {
    let source = r#"package demo;
        class Main {
            interface M {}
            static class X extends Exception implements M {}
            record G<E>(E e) {}
            static <T extends Exception & M> boolean first(G<T> g) { return g instanceof G<T>(Exception e); }
            static <T extends Exception & M> boolean second(G<T> g) { return g instanceof G<T>(M e); }
            static <T extends Exception & M> boolean inferred(G<T> g) { return g instanceof G(M e) && e != null; }
            static <T extends Exception & M> String cases(G<T> g) {
                return switch (g) { case G<T>(M e) -> "m" + (e != null); case G<T> x -> "other"; };
            }
            public static void main(String[] args) {
                for (X x : new X[] {new X(), null}) {
                    G<X> g = new G<>(x);
                    System.out.println(first(g) + " " + second(g) + " " + inferred(g) + " " + cases(g));
                }
            }
        }"#;
    let output = compare_program("second-bound-component", source);
    assert_eq!(output, b"true true true mtrue\ntrue false false other\n");
}

#[test]
fn bindings_in_constructor_call_arguments_verify_like_javac() {
    let work = Workspace::new("pattern-constructor-arguments");
    let source = r#"package demo;
import java.util.function.*;
class Main {
    static class B {
        final String s;
        B(int x, boolean b) { s = x + " " + b; }
        B(int x, boolean b, boolean c) { s = x + " " + b + " " + c; }
        B(String t) { s = t; }
        B(int x, Object o) { s = x + ":" + o; }
    }
    static int id(int x) { return x; }
    static Object obj(Object o) { return o; }
    static void call(int a, boolean b) { System.out.println(a + " " + b); }

    static class C0 extends B { C0(int a, Object o) { super(1, (a > 1 ? "x" : o) instanceof String pb && pb.length() > 1); } }
    static class C1 extends B {
        C1(int a, Object o) { this(a, o, (a > 1 ? "xy" : o) instanceof String pb && pb.length() > 1); }
        C1(int a, Object o, boolean b) { super(a, b); }
    }
    static class C2 extends B { C2(int a, Object o, Object p) { super(a, o instanceof String s && p instanceof Integer i && s.length() > i, !(o instanceof String s2) || s2.isEmpty() || a > 3); } }
    static class C3 extends B { C3(int a, Object o) { super(a > 0 ? (a > 1 ? 2 : 1) : 0, (a > 1 ? (a > 2 ? "xyz" : o) : (a < 0 ? 1 : o)) instanceof String s ? s.length() > 2 : a == 0); } }
    static class C4 extends B { C4(int a, Object o) { super(1, switch (a) { case 2 -> o instanceof String pb && pb.length() > 1; default -> false; }); } }
    static class C5 extends B { C5(int a, Object o) { super(1, (a > 1 ? switch (a & 3) { case 2 -> "Aa"; default -> o; } : o) instanceof String pb && pb.length() > 1); } }
    static class C8 extends B { C8(int a, Object o, Object p) { super((a > 0 ? o : p) instanceof Integer i ? i : -1, (a > 1 ? o : p) instanceof String s && s.length() > 1, (a > 2 ? p : o) instanceof Integer j && j > 0); } }
    static class C9 extends B { C9(int a, Object o) { super(a, ((Supplier<Object>) () -> a > 1 ? "lam" : o).get() instanceof String s && s.length() > id(a > 0 ? 1 : 2), obj(a > 1 ? o : "m") instanceof String t && t.length() > 1); } }
    static class C10 extends B { C10(int a, Object o) { super("v" + ((a > 1 ? "x" : o) instanceof String s ? s : "none") + (o instanceof Integer i ? i + a : a)); } }
    static class C11 extends B { C11(int a, Object o) { super(new B(a, (a > 1 ? "x" : o) instanceof String s && !s.isEmpty()) {}.s + (o instanceof String t ? t : "")); } }
    static class C12 extends B {
        final int n;
        C12(long w, double d, Object o) {
            super((w > 1 ? o : d) instanceof Double e && w + e > 2 ? e.intValue() : -1, (d > 1 ? o : "dd") instanceof String u && u.length() > 1);
            int k = 3;
            if ((k > 2 ? o : "x") instanceof String v && v.length() > 1) k += v.length();
            n = k;
        }
    }
    static class C13 extends B {
        C13(int a, Object o) { this(a, (a > 1 ? "xy" : o) instanceof String pb ? pb : o, 1L); }
        C13(int a, Object o, long l) { super(a + (int) l, o); }
    }
    static class C14<T> extends B { C14(int a, T t, Supplier<T> u) { super(a, (a > 1 ? t : u.get()) instanceof String s && s.length() > 1 ? (Object) s : u); } }

    class I0 extends B { I0(int a, Object o) { super(1, (a > 1 ? "x" : o) instanceof String pb && pb.length() > 1); } }
    class I1 extends I0 { I1(int a, Object o) { super(a > 0 ? a : -a, (a > 1 ? "x" : o) instanceof String pb && pb.length() > 1 ? o : "zz"); } }
    class Q extends I0 { Q(Object m, int a, Object o) { ((a > 0 ? m : o) instanceof Main mm ? mm : new Main()).super(a, (a > 1 ? "x" : o) instanceof String s && s.length() > 1 ? "q" : o); } }

    static String local(int cap, Object o) {
        class L extends B {
            L(int a) { super(a + cap, (a > cap ? "x" : o) instanceof String pb && pb.length() > 1); }
            L() { this(cap > 0 ? cap : 1); }
            L(Object p, boolean z) { this((cap > 0 ? p : o) instanceof Integer i ? i : cap); }
        }
        return new L().s + new L(5).s + new L("p", true).s + new L((Object) 9, false).s;
    }
    enum E {
        A(1, "s"), B(2, 3), C("cc"), D(1, (id(2) > 1 ? "x" : "yy") instanceof String pb && pb.length() > 1);
        final String s;
        E(int a, Object o) { this((a > 1 ? "x" : o) instanceof String pb && pb.length() > 0 ? pb : "n" + a); }
        E(Object o) { s = o instanceof String t && t.length() > 1 ? t : "short"; }
    }
    record R(int a, boolean b) { R(int a) { this(a, (a > 1 ? "x" : obj(a)) instanceof String pb && pb.length() > 1); } }
    static String anonymous(int a, Object o) {
        return new B(1, o instanceof String s && s.isEmpty()) {}.s + new B(a, (a > 1 ? "x" : o) instanceof String s && s.length() > 0) {}.s;
    }
    String innerAnonymous(int a, Object o) {
        return new I0(a, (a > 1 ? "x" : o) instanceof String s && s.length() > 0 ? s : o) {}.s;
    }
    static BiFunction<Integer, Object, Boolean> value = (a, o) -> (a > 1 ? "x" : o) instanceof String pb && pb.length() > 1;
    static BiConsumer<Integer, Object> statement = (a, o) -> call(1, (a > 1 ? "x" : o) instanceof String pb && pb.length() > 1);

    public static void main(String[] args) {
        Main m = new Main();
        Object[] values = { "", "abc", 3, 2.5, m, null };
        for (int a = -1; a < 4; a++) {
            for (Object o : values) {
                StringBuilder sb = new StringBuilder();
                sb.append(new C0(a, o).s).append('|').append(new C1(a, o).s).append('|').append(new C2(a, o, a).s).append('|');
                sb.append(new C3(a, o).s).append('|').append(new C4(a, o).s).append('|').append(new C5(a, o).s).append('|');
                sb.append(new C8(a, o, a + 1).s).append('|');
                sb.append(new C9(a, o).s).append('|').append(new C10(a, o).s).append('|').append(new C11(a, o).s).append('|');
                C12 c = new C12(a, a + 0.5, o);
                sb.append(c.s).append(c.n).append('|').append(new C13(a, o).s.length()).append('|');
                sb.append(new C14<>(a, o, () -> o).s.length() > 3).append('|');
                sb.append(m.new I0(a, o).s).append('|').append(m.new I1(a, o).s.length()).append('|');
                sb.append(m.new Q(o, a, o).s.length()).append('|').append(local(a, o)).append('|').append(anonymous(a, o)).append('|');
                sb.append(m.innerAnonymous(a, o).length()).append('|').append(new R(a)).append(value.apply(a, o));
                System.out.println(sb);
                statement.accept(a, o);
            }
        }
        for (E e : E.values()) System.out.println(e + " " + e.s);
    }
}"#;
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    for debug in ["-g", "-g:none"] {
        let run = |mut compiler: std::process::Command, out: &str| {
            success(compiler.current_dir(&work.0).args([
                "--release",
                "21",
                debug,
                "-d",
                out,
                "Main.java",
            ]));
            let classes = work.0.join(out);
            let code: Vec<_> = ["C0", "C1", "C2", "C8", "I1", "Q"]
                .iter()
                .map(|class| instructions(&classes, &format!("demo.Main${class}")))
                .collect();
            (execute(&classes).stdout, code)
        };
        let ours = format!("ours{debug}").replace(':', "-");
        let reference = format!("reference{debug}").replace(':', "-");
        assert_eq!(run(ravac(), &ours), run(jdk("javac"), &reference), "{debug}");
    }
}

#[test]
fn prologue_locals_keep_their_frames_in_field_initializers() {
    if javac_major() < 25 {
        return;
    }
    let work = Workspace::new("pattern-prologue-initializers");
    let source = r#"package demo;
class Main {
    record P(int x, Object y) {}
    static class B { B(int i) {} }
    static Object so = "so";
    static class C0 extends B {
        Object g = so == null ? 1 : 2;
        C0(int n, Object v) { while (!(v instanceof P(int a, Object b))) v = new P(n, "w"); super(a); g = g + "" + b; }
    }
    static class C1 extends B {
        Object g = so instanceof P(int a, Object b) ? a : "g" + so;
        C1(int n, Object v) { while (!(v instanceof P(int a, Object b))) v = new P(n, "w"); long l = a; super(a); g = g + "" + b + l; }
    }
    static class C2 extends B {
        Object g;
        { for (int i = 0; i < 3; i++) if (so instanceof String s && s.length() > i) g = s + i; }
        C2(int n, Object v) { final int q = 5; String z = "a" + n; super(q); g = g + z + q; }
    }
    static class C3 extends B {
        static int q = 8;
        Object g = so == "so" ? q : -1;
        C3(int n, Object v) { final long q = 5; if (!(v instanceof P(var a, String b)) || b.isEmpty()) v = n; super((int) q); g = g + "" + v + q; }
    }
    public static void main(String[] args) {
        for (Object o : new Object[] { "s", new P(1, 2), new P(3, "q") })
            System.out.println(new C0(1, o).g + " " + new C1(1, o).g + " " + new C2(1, o).g + " " + new C3(1, o).g);
    }
}
"#;
    let file = work.0.join("Main.java");
    std::fs::write(&file, source).unwrap();
    for debug in ["-g:lines", "-g"] {
        let run = |mut compiler: std::process::Command, name: &str| {
            let out = work.0.join(format!("{name}{}", debug.replace(':', "-")));
            success(compiler.arg(debug).arg("-d").arg(&out).arg(&file));
            success(jdk("java").arg("-cp").arg(&out).arg("demo.Main")).stdout
        };
        assert_eq!(run(ravac(), "ours"), run(jdk("javac"), "reference"), "{debug}");
    }
}

#[test]
fn prologue_bindings_reach_constructor_call_arguments() {
    if javac_major() < 25 {
        return;
    }
    let work = Workspace::new("pattern-constructor-prologue");
    let source = r#"package demo;
import java.util.function.*;
class Main {
    static class B {
        final String s;
        B(int x, boolean b) { s = x + " " + b; }
        B(int x, Object o) { s = x + ":" + o; }
    }
    record P(Object a, Object b) {}
    static class F0 extends B {
        F0(int a, Object o) {
            if (!(o instanceof String s)) throw new IllegalArgumentException("no " + o);
            super(s.length(), (a > 1 ? s : o) instanceof String t && t.length() > a);
        }
    }
    static class F1 extends B {
        final int n;
        F1(int a, Object o) {
            int k = a > 0 ? a : -a;
            boolean b = (k > 1 ? "x" : o) instanceof String pb && pb.length() > 1;
            if (!(o instanceof P(String x, Integer y))) { o = new P("pp", k); }
            this.n = k;
            super(k + (b ? 1 : 0), (a > 1 ? o : "q") instanceof P(String x, Integer y) && x.length() > y ? (Object) x : o instanceof String z ? z : b);
        }
    }
    static class F2 extends B {
        F2(int a, Object o) { this(a, o, 0L); }
        F2(int a, Object o, long l) {
            Object p = a > 2 ? o : "pre";
            if (!(p instanceof String s) || s.isEmpty()) {
                p = "empty";
            }
            long m = l + a;
            super((int) m, (m > 1 ? p : o) instanceof String t && t.length() > 2 ? t : (a > 0 ? o : p) instanceof Integer i ? i + 1 : p);
        }
    }
    static class R0 extends B { R0(int a, Object o) { super(a, (a > 1 ? o : new P("k", 1)) instanceof P(String x, Integer y) && x.length() == y); } }
    static class R1 extends B { R1(Object o) { super(1, o instanceof P(P(var x, var y), String z) && x != y && z.isEmpty()); } }
    static class R2 extends B { R2(Object o, Object p) { super(1, o instanceof String s && p instanceof P(String x, Integer y) && x.length() > y + s.length()); } }
    static class R3 extends B {
        R3(Object o, Object p) { this(1, (o != null ? o : p) instanceof P(P(String x, Integer y), Object z) && x.length() > y ? z : p instanceof P(var a, String b) ? b + a : p); }
        R3(int a, Object o) {
            if (!(o instanceof P(String x, Integer y))) { o = new P("pp", a); }
            super(a, o);
        }
    }
    class I0 extends B {
        I0(int a, Object o) {
            Object q = o instanceof String s0 ? s0 : "none";
            if (!(q instanceof String s)) throw new IllegalStateException();
            super(s.length(), (a > 1 ? s : o) instanceof String t && t.length() > a);
        }
    }
    static class F3 extends B {
        F3(int a, Object o) {
            while (!(o instanceof String s)) o = String.valueOf(o);
            Supplier<Object> u = () -> a > 1 ? s : "lam";
            super(a, u.get() instanceof String t && t.length() > (a > 0 ? 1 : 2) ? s + t : switch (a) { case 0 -> s instanceof String w && w.isEmpty(); default -> (Object) a; });
        }
    }
    public static void main(String[] args) {
        Main m = new Main();
        Object[] values = { "", "a", "abc", 0, 3, new P("abc", 3), new P("abc", 1), new P(new P("abc", 2), "z"), new P(new P(1, 2), ""), null };
        for (int a = -1; a < 4; a++) {
            for (Object o : values) {
                StringBuilder sb = new StringBuilder();
                try { sb.append(new F0(a, o).s); } catch (IllegalArgumentException e) { sb.append(e.getMessage()); }
                F1 f = new F1(a, o);
                sb.append('|').append(f.s).append(f.n).append('|').append(new F2(a, o).s).append('|').append(new F3(a, o).s);
                sb.append('|').append(m.new I0(a, o).s).append('|').append(new R0(a, o).s).append('|').append(new R1(o).s);
                System.out.println(sb.append('|').append(new R2("s", o).s).append('|').append(new R3(a > 0 ? o : null, o).s));
            }
        }
    }
}"#;
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    for debug in ["-g", "-g:none"] {
        let run = |mut compiler: std::process::Command, out: &str| {
            success(
                compiler
                    .current_dir(&work.0)
                    .args([debug, "-d", out, "Main.java"]),
            );
            execute(&work.0.join(out)).stdout
        };
        let ours = format!("ours{debug}").replace(':', "-");
        let reference = format!("reference{debug}").replace(':', "-");
        assert_eq!(run(ravac(), &ours), run(jdk("javac"), &reference), "{debug}");
    }
}

#[test]
fn parenthesized_guards_after_record_patterns_match_javac() {
    // javac 24 and newer take `R(..) when (` as a pattern, older ones as a call.
    let source = r#"package demo;
class Main {
    record R(long x, double y) {}
    record P(Object a, Object b) {}
    static String test(Object o, boolean b) {
        return switch (o) {
            case R(long x, double y) when (x > 1) -> "R" + x;
            case R(long x, var y) when (x < 0) && b -> "neg" + y;
            case P(R(var x, double y), String s) when (Object) s != null && (b ? x > 5 : y > 5) -> s + x;
            case P(var a, P(var c, final Object d)) when ((a == c)) -> "P" + d;
            case String when when (when.length() > 1) -> when;
            default -> "none";
        };
    }
    public static void main(String[] args) {
        Object r = new R(2, 7);
        Object[] values = { r, new R(1, 1), new R(-1, 2), new P(r, "s"), new P(new R(9, 1), "t"), new P(1, new P(1, 2)), "a", "ab" };
        for (Object o : values) System.out.print(test(o, true) + test(o, false) + " ");
    }
}"#;
    if common::javac_major() >= 24 {
        assert!(!compare_program("parenthesized-guards", source).is_empty());
    } else {
        let errors = compare_diagnostics("parenthesized-guards", &[("Main.java", source)], &[]);
        assert!(errors.contains("compiler.err.dot.class.expected"));
    }
}

#[test]
fn ambiguous_case_labels_match_javac() {
    let compare = |name: &str, labels: &[&str]| {
        let mut sources = vec![];
        for label in labels {
            for (selector, end) in [("Object o", "->"), ("Object o", ":"), ("int o", "->")] {
                let class = format!("L{}", sources.len());
                let source = format!(
                    "class {class} {{
    record R(Object x, double y) {{}}
    record Z() {{}}
    record G<T>(T x) {{ class In {{}} }}
    static final int X = 1;
    static int f(int n) {{ return n; }}
    static boolean when(int n) {{ return n > 1; }}
    static void test({selector}, int n, boolean b) {{
        switch (o) {{
            case {label} {end} {{ }}
            default {end} {{ }}
        }}
    }}
}}"
                );
                sources.push((format!("{class}.java"), source));
            }
        }
        let sources: Vec<_> = sources.iter().map(|(p, s)| (&**p, &**s)).collect();
        compare_diagnostics(name, &sources, &["-Xmaxerrs", "10000"]);
    };
    compare(
        "ambiguous-label-syntax",
        &[
            "R(x) when (x > 1)",
            "R(x, y)",
            "1 when (n > 1)",
            "null when b",
            "R(int x[], double y)",
            "R(int, double y)",
            "R(String)",
            "G<String>(var x) when (b)",
            "G<String>.In(var x)",
            "G<String>.In i when (b)",
            "G<G<String>> g when (b)",
            "(G<String>.In i)",
            "(String s) when b",
            "String s when x -> x",
            "String s when b ? x -> x : b",
            "String s when ((Object) x -> x) == null",
            "x -> x when (b)",
            "String... s",
            "X when b",
            "f(n) when b",
            "int when b",
        ],
    );
    compare(
        "ambiguous-label-attribution",
        &[
            "f(n)",
            "(X)",
            "L0::f",
            "L0::new",
            "Z() when b",
            "R(var x, var y) when b",
            "void v",
            "String s when b ? b : b",
            "String s when ((Object) n) == null",
            "String s when when(n)",
            "String s when 1",
            "String s when \"s\"",
            "String s when null",
            "String[] s[] when b",
            "String when",
            "n << 1",
            "true ? X : X",
        ],
    );
}

#[test]
fn bindings_named_like_the_declared_variable_match_javac() {
    let errors = compare_diagnostics(
        "binding-in-initializer",
        &[(
            "T.java",
            "class T {
    record P(Object a, Object b) {}
    void test(Object o) {
        boolean x = o instanceof String x;
        boolean y = o instanceof P(var y, var z);
        Object z = new Object() { boolean f() { return o instanceof P(var z, P(var y, var w)); } };
    }
}",
        )],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.already.defined").count(), 2);
}

#[test]
fn switch_arguments_of_tested_allocations_verify() {
    compare_program(
        "switch-argument-of-tested-allocation",
        r#"package demo;
public class Main {
    record Q(Object a, Object b) {}
    record W(long l, Object s) {}
    static Object l(Object o, int n) {
        if ((Object) new Q(0, switch (o) {
            case Long p -> { try { yield "n"; } catch (RuntimeException e) { yield o; } }
            case W(long c, var d) -> o;
            default -> n;
        }) instanceof Q p && n > 1) return p;
        return "none";
    }
    public static void main(String[] args) {
        for (Object o : new Object[] {5L, new W(3, 4), ""})
            System.out.println(l(o, 2) + " " + l(o, 1));
    }
}
"#,
    );
}

#[test]
fn component_patterns_cover_only_the_bounds_that_javac_tests() {
    let errors = compare_diagnostics(
        "component-of-intersection-type",
        &[(
            "T.java",
            "class T {
    interface M { }
    record G<T extends Exception & M>(T t) { }
    <T extends Exception & M> int second(G<T> g) { return switch (g) { case G<T>(M e) -> 1; }; }
    <T extends Exception & M> int first(G<T> g) { return switch (g) { case G<T>(Exception e) -> 1; }; }
    int wildcard(G<?> g) { return switch (g) { case G<?>(M e) -> 1; }; }
    int both(G<?> g) { return switch (g) { case G<?>(M e) -> 1; case G<?>(Exception e) -> 2; }; }
}",
        )],
        &[],
    );
    let expected = if javac_major() >= 24 { 1 } else { 2 };
    assert_eq!(errors.matches("not.exhaustive").count(), expected, "{errors}");
}

#[test]
fn primitive_instanceof_finds_the_box_below_captured_and_branching_operands() {
    if javac_major() < 25 {
        return;
    }
    let diagnostics = compare_diagnostics(
        "primitive-instanceof-operand-bounds",
        &[(
            "X.java",
            r#"class X {
    static class Box<T> { T t; }
    static boolean captured(Box<? extends Comparable<?>> b) { return b.t instanceof int; }
    static boolean promoted(Box<? extends Integer> b, Integer i, boolean c) { return (c ? b.t : i) instanceof short; }
    static boolean switched(Box<? extends Boolean> b, Comparable<?> o, int i) {
        return (switch (i) { case 0 -> o; default -> b.t; }) instanceof boolean;
    }
    static boolean wrong(Comparable<?> o) { return o instanceof int; }
}
"#,
        )],
        &["--release", "25", "--enable-preview"],
    );
    assert_eq!(diagnostics.matches("inconvertible.types").count(), 1);
}

#[test]
fn unrelated_classes_below_sealed_types_are_disjoint() {
    compare_diagnostics(
        "sealed-disjoint-classes",
        &[(
            "X.java",
            r#"class X {
    static class Box<T> { T t; }
    sealed interface I permits A, B {}
    static non-sealed class A implements I {}
    static final class B implements I {}
    static sealed class S permits T {}
    static final class T extends S {}
    static class Other {}
    interface Free {}
    static boolean captured(Box<? extends I> a, Box<? extends Other> b) { return a.t == b.t; }
    static boolean classes(Box<? extends S> a, Box<? extends Other> b) { return a.t == b.t; }
    static Object cast(Other o) { return (I) o; }
    static Object free(I i) { return (Free) i; }
    static Object tested(I i) { return i instanceof Other o ? o : null; }
    sealed interface J permits K, L {}
    sealed interface K extends J permits L {}
    static non-sealed class L implements J, K {}
    static Object twice(J j) { return (Other) j; }
}
"#,
        )],
        &[],
    );
}

#[test]
fn sealed_diamonds_are_disjoint_from_unrelated_interfaces_before_javac_24() {
    compare_diagnostics(
        "sealed-diamond-disjoint",
        &[(
            "X.java",
            r#"class X {
    interface Plugin {}
    sealed interface Node permits Expr, Literal, Leaf {}
    sealed interface Expr extends Node permits Literal, Leaf {}
    static final class Leaf implements Node, Expr {}
    static final class Literal implements Expr, Node {}
    static Object cast(Plugin p) { return (Node) p; }
    static Object back(Node n) { return (Plugin) n; }
    static boolean test(Plugin p) { return p instanceof Node; }
    sealed interface A permits B, C {}
    sealed interface B extends A permits D {}
    sealed interface C extends A permits D {}
    sealed interface D extends B, C permits E {}
    static final class E implements D {}
    sealed interface S permits T, U {}
    static final class T implements S {}
    static final class U implements S {}
    static Object both(A a) { return (S) a; }
}
"#,
        )],
        &[],
    );
}

#[test]
fn erroneous_operands_of_primitive_type_tests_are_not_checked() {
    if common::javac_major() < 25 {
        return;
    }
    let diagnostics = compare_diagnostics(
        "primitive-test-erroneous-operand",
        &[(
            "X.java",
            r#"class X {
    static <T> T id(T t) { return t; }
    static boolean a(Object o) { return id(id(o) + o) instanceof char; }
    static boolean b(Object o, Integer i) { return id(o + i) instanceof int k && k > 0; }
    static boolean c() { return id(missing) instanceof int; }
    static boolean d() { return null instanceof int; }
}
"#,
        )],
        &["--enable-preview", "--release", "25"],
    );
    assert_eq!(diagnostics.matches("inconvertible.types").count(), 1);
}

#[test]
fn record_patterns_over_generic_sealed_hierarchies_run_like_javac() {
    compare_program(
        "record-generic-sealed",
        r#"package demo;
public class Main {
    sealed interface I<T> permits A, B {}
    record A<T extends Number>(T t) implements I<T> {}
    record B<T extends CharSequence>(T t) implements I<T> {}
    sealed interface K<T, U> permits KA, KE, KD {}
    record KA<T, U>(T t, U u) implements K<T, U> {}
    record KE<T, U, V>(T t, U u, V v) implements K<T, U> {}
    record KD<T>(T t) implements K<T, T> {}
    static int bound(I<String> i) {
        return switch (i) { case B<String> b -> b.t().length(); };
    }
    static <X extends Number> int variable(I<X> i) {
        return switch (i) { case A<X> a -> a.t().intValue(); };
    }
    static int extra(K<Integer, Integer> k) {
        return switch (k) { case KA(var t, var u) -> t + u; case KE(var t, var u, var v) -> t * u; case KD(var t) -> -t; };
    }
    static int fixed(K<Integer, String> k) {
        switch (k) {
            case KA(var t, var u) -> { return t + u.length(); }
            case KE(var t, var u, var v) -> { return t - u.length(); }
        }
    }
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        System.out.println(bound(new B<>("abc")) + " " + variable(new A<>(4)) + " " + extra(new KA<>(1, 2))
            + " " + extra(new KE<>(3, 4, "v")) + " " + extra(new KD<>(5)) + " " + fixed(new KA<>(6, "xy"))
            + " " + fixed(new KE<>(7, "z", 0)));
        try {
            bound((I) new A<>(1));
        } catch (MatchException e) {
            System.out.println("no match");
        }
    }
}
"#,
    );
}

#[test]
fn record_patterns_type_components_from_the_captured_record_type() {
    compare_program(
        "record-captured-components",
        r#"package demo;
public class Main {
    sealed interface I<T> permits RN, A, E {}
    record RN<T extends Number>(T t) implements I<T> {}
    record A<T>(T t) implements I<T> {}
    record E<X extends Enum<X>>(X e) implements I<X> {}
    static int captured(I<? super Integer> s) {
        if (s instanceof RN(var x)) return x.intValue();
        if (s instanceof RN<? super Integer>(var y)) return y.intValue();
        return -1;
    }
    static int total(I<? super Integer> s) {
        return switch (s) { case RN(Number x) -> x.intValue() + 1; case A(var y) -> 0; };
    }
    static int same(RN<? super Integer> s) {
        return s instanceof RN(var x) ? x.intValue() : -1;
    }
    static String recursive(I<? extends Enum<?>> i) {
        return switch (i) { case E<?> e -> "E" + e.e().ordinal(); case A<?> a -> "A"; case RN<?> r -> "RN"; };
    }
    static String raw(I<? extends Enum<?>> i, Object o) {
        return (i instanceof E(var e) ? e.name() : "-") + (o instanceof E(var e) ? e.ordinal() : -1);
    }
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        I state = new E<>(Thread.State.BLOCKED);
        System.out.println(captured(new RN<>(41)) + " " + captured(new A<Object>("a")) + " " + total(new RN<Number>(41))
            + " " + total(new A<Object>("a")) + " " + same(new RN<Number>(7)) + " " + recursive(state)
            + " " + recursive((I) new A<>(Thread.State.NEW)) + " " + raw(state, state) + " " + raw((I) new A<>(1), "s"));
    }
}
"#,
    );
}

#[test]
fn raw_record_patterns_take_the_type_of_a_value_of_their_record() {
    compare_program(
        "record-raw-own-type",
        r#"package demo;
import java.util.*;
public class Main {
    record E<X extends Enum<X>>(X e) {}
    record C<T extends Comparable<T>>(T t) {}
    record X<T extends Number & Comparable<T>>(T t) {}
    record B<T extends Number>(T t) {}
    record RM<K, V extends List<K>>(K k, V v) {}
    static String raw(E<?> e) { return e instanceof E(var x) ? x.name() : "-"; }
    static <T extends E<?>> String variable(T e) { return e instanceof E(var x) ? x.name() : "-"; }
    static String element(List<? extends E<?>> l) { return l.get(0) instanceof E(var x) ? x.name() : "-"; }
    static String lower(C<? super String> c) { return c instanceof C(var x) ? x.toString() : "-"; }
    static int upper(X<? extends Integer> c) { return switch (c) { case X(var x) -> x.intValue(); }; }
    static int two(RM<?, List<String>> r) { return r instanceof RM(var k, var v) ? v.get(0).length() : -1; }
    static <Q extends B<? extends Comparable<?>>> int bounded(Q q) { return q instanceof B(var x) ? x.intValue() : -1; }
    @SuppressWarnings("rawtypes")
    static int erased(B b) { return b instanceof B(var x) ? x.intValue() : -1; }
    public static void main(String[] args) {
        var e = new E<>(Thread.State.NEW);
        System.out.println(raw(e) + variable(e) + element(List.of(e)) + lower(new C<>("s")) + upper(new X<>(5))
            + two(new RM<>("k", List.of("abc"))) + bounded(new B<>(7)) + erased(new B<>(8)));
    }
}
"#,
    );
}

#[test]
fn inferred_types_of_raw_record_patterns_report_like_javac() {
    compare_diagnostics(
        "record-raw-inferred-types",
        &[("U.java", r#"import java.util.*;
public class U {
    sealed interface I<T> permits C, E, L {}
    record C<T extends Comparable<T>>(T t) implements I<T> {}
    record E<X extends Enum<X>>(X e) implements I<X> {}
    record L<T extends List<? extends Number>>(T t) implements I<T> {}
    record B<T extends Number>(List<T> l, List<String> s) {}
    record P<A>(I<? extends A> a) {}
    static void same(E<?>[] e, B b) {
        if (e[0] instanceof E(var x)) { Void v = x; }
        if (b instanceof B(var x, var y)) { Void v = x; v = y; }
    }
    static <Y extends Comparable<Y>, Z extends List<String>, S extends String> void inferred(
            I<? extends Y> c, P<Y> p, I<? extends Z> l, I<? extends List<String>> m, I<? extends S> s) {
        if (c instanceof C(var x)) { Void v = x; }
        if (p instanceof P(C(var x))) { Void v = x; }
        if (l instanceof L(var x)) { Void v = x; }
        if (m instanceof L(var x)) { Void v = x; }
        if (s instanceof C(var x)) { Void v = x; }
    }
    static void uninferable(I<Number> i) {
        if (i instanceof C(var x)) { x.compareTo(null); Void v = x; }
        if (i instanceof C(String x)) { Void v = x; }
        if (i instanceof E(long x)) { }
    }
}
"#)],
        &["-Xlint:-rawtypes"],
    );
}

#[test]
fn raw_record_patterns_infer_types_with_intersection_bounds() {
    compare_program(
        "record-raw-intersection-bounds",
        r#"package demo;
public class Main {
    interface Nm {}
    record V(int n) implements Nm, Comparable<V> { public int compareTo(V v) { return n - v.n; } }
    sealed interface Range<T extends Nm & Comparable<? super T>> permits Closed, All {}
    record Closed<X extends Nm & Comparable<? super X>>(X lo, X hi) implements Range<X> {}
    record All<X extends Nm & Comparable<? super X>>() implements Range<X> {}
    sealed interface S<T> permits R {}
    record R<X extends Comparable<X>, Y extends X>(X x, Y y) implements S<X> {}
    static String range(Range<? extends V> r) {
        return switch (r) { case Closed(var lo, var hi) -> lo + ".." + hi; case All<?> a -> "all"; };
    }
    static String chained(S<?> s) { return switch (s) { case R(var x, var y) -> x + "," + y; }; }
    public static void main(String[] args) {
        System.out.println(range(new Closed<>(new V(1), new V(2))) + range(new All<V>()) + chained(new R<>("a", "b")));
    }
}
"#,
    );
}

#[test]
fn raw_record_patterns_with_two_class_bounds_are_not_inferred() {
    compare_diagnostics(
        "record-raw-class-bounds",
        &[("Main.java", r#"class Q implements Comparable<Q> { public int compareTo(Q q) { return 0; } }
interface Bx<T> {}
sealed interface S<T> permits Sa, Sab {}
sealed interface Sa<X, Y extends Comparable<? super Y>> extends S<Y> permits Sac {}
record Sac<X extends Comparable<X>, Y extends X>(Y c0) implements Sa<Q, X> {}
record Sab<X extends Comparable<? super Y>, Y extends X>(Y c0) implements S<X> {}
sealed interface T<A> permits Tb {}
sealed interface Tb<X extends Bx<? extends X>, Y> extends T<Y> permits Tbc {}
record Tbc<X, Y extends Bx<? extends Y>>(X c0) implements Tb<Y, X> {}
sealed interface U<A> permits R {}
record R<X, Y extends X>(Y c) implements U<X> {}
class Main {
    static void a(S<?> s) { switch (s) { case Sac(var v6) -> {} case Sab(var v7) -> {} default -> {} } }
    static String b(T<?> s) { return switch (s) { case Tbc(var v9) -> "a" + v9; }; }
    static void c(U<? extends Number> s) { if (s instanceof R(var v)) System.out.println(v); }
    static void d(U<?> s) { if (s instanceof R(var v)) System.out.println(v); }
}
"#)],
        &[],
    );
}

#[test]
fn fresh_variables_of_raw_record_patterns_follow_all_classes() {
    let diagnostics = compare_diagnostics(
        "record-raw-fresh-variables",
        &[("Main.java", r#"import java.util.List;
interface Nm {} interface Lg {}
class A0 {}
class A1 extends A0 implements Nm, Comparable<A1> { public int compareTo(A1 a) { return 0; } }
sealed interface S<T extends A0 & Comparable<? super T>> permits R {}
record R<X extends A0 & Comparable<? super X>, Y extends X>(X x, Y y) implements S<Y> {}
sealed interface L<T extends List<? super T>, U> permits P {}
record P<X extends List<? super X>, Y extends X>(X x, Y y) implements L<X, Y> {}
sealed interface C<T extends Comparable<? super T>> permits Q {}
record Q<Y extends X, X extends Comparable<? super X>>(X x) implements C<X> {}
sealed interface W<T extends List<? extends Nm>> permits V {}
record V<X extends List<? extends Nm> & Lg, Y extends X>(X x, Y y) implements W<X> {}
class Main {
    static Object a(S<? extends Nm> s) { return s instanceof R(var x, var y) ? x : null; }
    static Object b(S<?> s) { return s instanceof R(var x, var y) ? x : null; }
    static Object c(S<A1> s) { return s instanceof R(var x, var y) ? x : null; }
    static <M, K extends M> Object d(L<? extends K, ? extends List<A1>> s) { return s instanceof P(var x, var y) ? x : null; }
    static <M extends Nm> Object e(C<? extends M> s) { return s instanceof Q(var x) ? x : null; }
    static <M> Object f(W<? extends M> s) { return s instanceof V(var x, var y) ? x : null; }
}
"#)],
        &[],
    );
    assert!(diagnostics.contains("compiler.err.pattern.type.cannot.infer"));
}

#[test]
fn intersections_that_start_with_a_type_variable_erase_to_object() {
    compare_program(
        "variable-first-intersections",
        r#"package demo;
import java.util.*;
public class Main {
    interface Nm { default String nm() { return "nm"; } }
    static class L extends ArrayList<Object> implements Nm {}
    sealed interface S<T extends List<? super T>> permits R {}
    record R<X extends List<? super X>, Y extends Comparable<? super Y>>(X x) implements S<X> {}
    sealed interface W<T extends List<?>> permits V {}
    record V<X extends List<?>>(X x) implements W<X> {}
    static class Box<X extends List<? super X>> { X x; Box(X x) { this.x = x; } X get() { return x; } }
    static <M extends Nm> String pattern(S<? extends M> s) { return s instanceof R(var x) ? "r" + x : "no"; }
    static <M extends Nm> String single(W<? extends M> s) { return s instanceof V(var x) ? "v" + x : "no"; }
    static <M extends Nm> String field(Box<? extends M> s) { var y = s.x; return "f" + y; }
    static <M extends Nm> String uses(Box<? extends M> s) { var y = s.get(); return "u" + y.size() + y.nm(); }
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        for (List l : List.of(new L(), new ArrayList<>())) {
            System.out.println(pattern((S) new R(l)) + single((W) new V(l)) + field((Box) new Box(l)));
            try {
                System.out.println(uses((Box) new Box(l)));
            } catch (ClassCastException e) {
                System.out.println("cast");
            }
        }
    }
}
"#,
    );
}

#[test]
fn record_pattern_components_keep_the_bounds_of_the_record() {
    compare_program(
        "record-component-bounds",
        r#"package demo;
import java.util.*;
public class Main {
    record E<X extends Enum<X>>(X e) {}
    record C<T extends Comparable<T>>(T t) {}
    record B<T extends Number>(List<T> l) {}
    record M<K extends Comparable<K>, V>(Map<K, ? super V> m) {}
    record S<T extends Number>(Map<String, T> m) {}
    static class G<T> { class In { T v; In(T v) { this.v = v; } } In in(T v) { return new In(v); } }
    record N<T extends Number>(G<T>.In in) {}
    record K<T extends Comparable<T>>(List<T> l) {}
    static String ov(Object o) { return "O"; }
    static String ov(Number n) { return "N"; }
    static <Y extends Enum<Y>> String glb(E<? extends Y> e) {
        return switch (e) { case E<? extends Y>(var x) -> { var y = x; yield y.name() + y.compareTo(y); } };
    }
    static <Y extends Comparable<Y>> int self(C<? extends Y> c) {
        return c instanceof C<? extends Y>(var x) ? x.compareTo(x) : -1;
    }
    static int object(Object o) { return o instanceof B(var l) ? l.get(0).intValue() : -1; }
    static int typed(Object o) { return o instanceof B(List<? extends Number> l) ? l.get(0).intValue() : -1; }
    static String overload(B<?> b) { return switch (b) { case B<?>(var l) -> ov(l.get(0)); }; }
    static String lower(B<? super Integer> b) { return b instanceof B(var l) ? ov(l.get(0)) : "-"; }
    static int map(M<?, ?> m) { return m instanceof M(var x) ? x.keySet().iterator().next().compareTo(null) : -1; }
    static double sum(S<?> s) { return switch (s) { case S<?>(var m) -> { double d = 0; for (var v : m.values()) d += v.doubleValue(); yield d; } }; }
    static int member(N<?> n) { return n instanceof N<?>(var in) ? in.v.intValue() : -1; }
    static int keys(K<?> k) { return k instanceof K<?>(var l) ? l.get(0).compareTo(null) : 0; }
    static <Q extends B<? extends Comparable<?>>> int bounded(Q q) { return q instanceof B(var l) ? l.size() : -1; }
    @SuppressWarnings({"rawtypes", "unchecked"})
    static String erased(B b, Map m) {
        try { keys(new K<>(List.of("a"))); } catch (NullPointerException e) { m.put("npe", 1); }
        return b instanceof B(var l) ? ov(l.get(0)) + m.size() : "-";
    }
    public static void main(String[] args) {
        var b = new B<>(List.of(7));
        var e = new E<>(Thread.State.NEW);
        System.out.println(glb(e) + self(new C<>("c")) + object(b) + typed(b) + overload(b) + lower(b) + bounded(b));
        try { map(new M<>(new HashMap<>(Map.of("k", 1)))); } catch (NullPointerException x) { System.out.println("npe"); }
        System.out.println(sum(new S<>(Map.of("a", 2))) + member(new N<>(new G<Integer>().in(4))));
        System.out.println(erased(b, new HashMap<>()));
    }
}
"#,
    );
}

#[test]
fn record_pattern_component_types_report_like_javac() {
    compare_diagnostics(
        "record-component-types",
        &[("T.java", r#"import java.util.*;
public class T {
    sealed interface I<T> permits C, U {}
    record C<T extends Comparable<T>>(T t) implements I<T> {}
    record E<X extends Enum<X>>(X e) {}
    record U<T extends V, V>(T t, V v) implements I<T> {}
    record B<T extends Number>(List<T> l, List<String> s) {}
    static <Y extends Enum<Y>> void glb(E<? extends Y> e) {
        if (e instanceof E<? extends Y>(var x)) { String s = x; int i = x; x.nope(); }
    }
    static <Y extends Comparable<Y>> void self(C<? extends Y> c) {
        if (c instanceof C<? extends Y>(var x)) { Void v = x; }
    }
    static void projected(Object o, B<? super Integer> b) {
        if (o instanceof B(var x, var y)) { Void v = x; }
        if (b instanceof B(var x, var y)) { Void v = x; }
    }
    static <X, Y> void bounds(I<? extends X> i, B b) {
        if (i instanceof U<? extends X, ? extends Y>(var x, var y)) { System.out.println(y); }
        switch (b) { case B<String>(var x, var y) -> { } }
    }
}
"#)],
        &["-Xlint:-rawtypes"],
    );
}

#[test]
fn record_patterns_with_implied_wildcards_keep_the_declared_bounds() {
    compare_diagnostics(
        "record-implied-wildcards",
        &[
            ("Im.java", r#"import java.util.*;
public class Im {
    record L<T extends Number>(List<T> l, T t, Map<String, List<T>> m) {}
    record C<T extends Comparable<T>>(List<T> l, T t) {}
    record E<T extends Enum<T>>(List<T> l, T t) {}
    record O<T>(List<T> l, T t) {}
    record NC<T extends Number & Comparable<T>>(List<T> l, T t) {}
    record D<T extends List<? extends Number>>(List<T> l, T t) {}
    static <Z> Z pick(Z a, Z b) { return a; }
    static void f(Object o, L<?> l, C<?> c, E<?> e, NC<?> n, D<?> d, O<?> q) {
        if (l instanceof L<? extends Number>(var x, var y, var z)) { Void a = x; Void b = y; Void g = z; Void h = x.get(0); x.add(y); }
        if (l instanceof L<? extends Object>(var x, var y, var z)) { Void a = x; Void b = y; Void g = z; Void h = x.get(0); }
        if (l instanceof L<? extends java.io.Serializable>(var x, var y, var z)) { Void a = x; Void b = y; Void g = z; Void h = x.get(0); }
        if (c instanceof C<? extends Comparable<?>>(var x, var y)) { Void a = x; Void b = y; Void h = x.get(0); }
        if (c instanceof C<? extends Object>(var x, var y)) { Void a = x; Void b = y; }
        if (e instanceof E<? extends Enum<?>>(var x, var y)) { Void a = x; Void b = y; Void h = pick(x.get(0), y); }
        if (e instanceof E<? extends Comparable<?>>(var x, var y)) { Void a = x; Void b = y; }
        if (n instanceof NC<? extends Number>(var x, var y)) { Void a = x; Void b = y; }
        if (n instanceof NC<? extends Comparable<?>>(var x, var y)) { Void a = x; Void b = y; }
        if (d instanceof D<? extends List<?>>(var x, var y)) { Void a = x; Void b = y; Void h = y.get(0); }
        if (d instanceof D<? extends Collection<? extends Number>>(var x, var y)) { Void a = x; Void b = y; }
        if (q instanceof O<? extends Object>(var x, var y)) { Void a = x; Void b = y; }
        if (o instanceof L(var x, var y, var z)) { Void a = x; Void b = y; Void g = z; }
        if (o instanceof D(var x, var y)) { Void a = x; Void b = y; }
        if (o instanceof NC(var x, var y)) { Void a = x; Void b = y; }
    }
}
"#),
            ("Cycle.java", r#"import java.util.*;
public class Cycle {
    // Expanding these bounds must not take exponential time.
    record R<T0 extends Map<T1, T2>, T1 extends Map<T2, T3>, T2 extends Map<T3, T4>, T3 extends Map<T4, T5>, T4 extends Map<T5, T6>, T5 extends Map<T6, T7>, T6 extends Map<T7, T8>, T7 extends Map<T8, T9>, T8 extends Map<T9, T0>, T9 extends Map<T0, T1>>(
            T0 c0, T1 c1, T2 c2, T3 c3, T4 c4, T5 c5, T6 c6, T7 c7, T8 c8, T9 c9) {}
    static boolean f(Object o) {
        return o instanceof R(var v0, var v1, var v2, var v3, var v4, var v5, var v6, var v7, var v8, var v9);
    }
}
"#),
        ],
        &["-Xlint:-rawtypes"],
    );
}

#[test]
fn raw_record_patterns_keep_recursive_bounds_for_the_unchecked_test() {
    compare_diagnostics(
        "record-recursive-bounds-unchecked",
        &[("Y.java", r#"import java.util.List;
public class Y {
    sealed interface I<T> permits A, C, E {}
    record A<T>(T t) implements I<T> {}
    record C<T extends Comparable<T>>(T t) implements I<T> {}
    record E<X extends Enum<X>>(X e) implements I<X> {}
    static boolean unchecked(I<? extends Number> i, I<? extends List<?>> l) {
        return i instanceof C(var t) || l instanceof C(var u);
    }
    static boolean implied(I<?> i) {
        return i instanceof C(var t) || i instanceof E(var e);
    }
}
"#)],
        &[],
    );
}

#[test]
fn record_components_take_null_by_their_uncaptured_types() {
    let source = r#"package demo;
        class Main {
            interface M {}
            interface N {}
            static class A {}
            static class B extends A implements M {}
            static class C extends B implements N {}
            record G<T extends A>(T a) {}
            record I<T extends N>(T a) {}
            record O<T>(T a) {}
            static boolean bound(G<? extends M> o) { return o instanceof G<? extends M>(A x); }
            static boolean wildcard(G<? extends M> o) { return o instanceof G<? extends M>(M x); }
            static boolean interfaces(I<? extends M> o) { return o instanceof I<? extends M>(N x); }
            static boolean other(I<? extends M> o) { return o instanceof I<? extends M>(M x); }
            static boolean lower(G<? super C> o) { return o instanceof G<? super C>(A x); }
            static boolean open(G<?> o) { return o instanceof G<?>(A x); }
            static boolean object(G<? extends Object> o) { return o instanceof G<? extends Object>(var x); }
            static String merged(G<? extends M> o) {
                return switch (o) {
                    case G<? extends M>(B x) -> "B";
                    case G<? extends M>(A x) -> "A";
                    case G<? extends M> x -> "z";
                };
            }
            static <X extends Object & M> String uncast(O<X> o) {
                return switch (o) {
                    case O<X>(C x) -> "C";
                    case O<X>(M x) -> "M" + x;
                    case O<X> x -> "z";
                };
            }
            @SuppressWarnings({"rawtypes", "unchecked"})
            public static void main(String[] args) {
                for (C v : new C[] {null, new C()}) {
                    G g = new G(v);
                    I i = new I(v);
                    System.out.println(bound(g) + " " + wildcard(g) + " " + interfaces(i) + " " + other(i)
                        + " " + lower(g) + " " + open(g) + " " + object(g)
                        + " " + merged(g) + " " + uncast(new O(v)));
                }
            }
        }"#;
    compare_program("uncaptured-component", source);
}

/// Compiles and runs `Main` with javac and ravac on JDK 25 and compares the output.
fn compare_jdk25(name: &str, source: &str, flags: &[&str]) {
    if javac_major() < 25 {
        return;
    }
    let work = Workspace::new(name);
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    let run = |mut compiler: std::process::Command, out: &str| {
        let args = ["--release", "25", "-d", out, "Main.java"];
        success(compiler.current_dir(&work.0).args(flags).args(args));
        let args = ["-Xverify:all", "-cp", out, "Main"];
        success(jdk("java").current_dir(&work.0).args(flags).args(args)).stdout
    };
    let reference = run(jdk("javac"), "reference");
    assert_eq!(
        String::from_utf8_lossy(&run(ravac(), "ours")),
        String::from_utf8_lossy(&reference)
    );
}

#[test]
fn merged_record_cases_call_accessors_as_often_as_javac() {
    let source = r#"package demo;
        class Main {
            static int calls;
            interface M {}
            static class A {}
            static class B extends A implements M {}
            static class C extends B {}
            record P<T, U>(T a, U b) {
                public T a() { calls++; return a; }
                public U b() { calls += 100; return b; }
            }
            record Q(int a, long b, Object c) {
                public int a() { calls++; return a; }
                public long b() { calls += 100; return b; }
                public Object c() { calls += 10000; return c; }
            }
            record G<T extends M>(T a) { public T a() { calls++; return a; } }
            static String primitives(Q q) {
                return switch (q) {
                    case Q(int x, long y, String s) when x > 2 -> "0" + s;
                    case Q(int x, long y, String s) -> "1" + x + y;
                    case Q(int x, long y, Integer s) when y > 4 -> "2";
                    case Q(int x, long y, Object s) -> "4" + y;
                };
            }
            static String after(P<Object, Q> p) {
                return switch (p) {
                    case P<Object, Q>(A x, Q(int a, long b, String c)) when a > 2 -> "0";
                    case P<Object, Q>(A x, Q(int a, long b, String c)) -> "1" + a + b;
                    case P<Object, Q>(A x, Q(int a, long b, var c)) -> "2" + a + b;
                    default -> "d";
                };
            }
            static String last(P<Object, P<Object, Integer>> p) {
                return switch (p) {
                    case P<Object, P<Object, Integer>>(A x, P(String y, Integer z)) when z > 2 -> "0";
                    case P<Object, P<Object, Integer>>(A x, P(String y, Integer z)) -> "1";
                    default -> "d";
                };
            }
            static <X extends Object & M> String bounds(G<X> g) {
                return switch (g) { case G<X>(C x) -> "C"; case G<?>(B x) -> "B"; case G<?> x -> "z"; };
            }
            static <X extends Object & M> String inferred(G<X> g) {
                return switch (g) { case G<X>(C x) -> "C"; case G(B x) -> "B"; case G<?> x -> "z"; };
            }
            static void print(String result) {
                System.out.print(result + " " + calls + " ");
                calls = 0;
            }
            public static void main(String[] args) {
                for (int a = 1; a < 4; a += 2) {
                    for (long b = 1; b < 8; b += 4) {
                        for (Object c : new Object[] {null, "s", 1}) {
                            print(primitives(new Q(a, b, c)));
                            print(after(new P<>(new A(), new Q(a, b, c))));
                            print(last(new P<>(c, new P<>("y", a))));
                            print(last(new P<>(new A(), new P<>(c, a))));
                        }
                        System.out.println();
                    }
                }
                for (B v : new B[] {null, new B(), new C()}) {
                    print(bounds(new G<>(v)));
                    print(inferred(new G<>(v)));
                }
            }
        }"#;
    compare_program("merged-accessor-calls", source);
    compare_jdk25(
        "merged-unnamed-accessor-calls",
        r#"class Main {
    static int calls;
    interface M {}
    static class A {}
    static class B extends A implements M {}
    record P<T, U>(T a, U b) {
        public T a() { calls++; return a; }
        public U b() { calls += 100; return b; }
    }
    record Q(int a, long b, Object c) {
        public int a() { calls++; return a; }
        public long b() { calls += 100; return b; }
        public Object c() { calls += 10000; return c; }
    }
    static String primitives(Q q) {
        return switch (q) {
            case Q(int _, long _, String s) when s.length() > 2 -> "0" + s;
            case Q(int _, long _, String s) -> "1" + s;
            case Q(int _, long y, Integer s) when y > 4 -> "2";
            case Q(int x, _, A s) when x > 1 -> "3";
            case Q(_, long _, A s) -> "4";
            case Q(int x, long y, Object s) when s != null -> "5";
            case Q(int x, long y, Object s) -> "6" + x + y;
        };
    }
    static String nested(P<P<A, ?>, ?> p) {
        return switch (p) {
            case P<P<A, ?>, ?>(P<A, ?>(B _, String _), String _) -> "0";
            case P<P<A, ?>, ?>(P<A, ?>(B _, String _), Integer _) -> "1";
            case P<P<A, ?>, ?>(P<A, ?>(B _, Integer _), Integer _) -> "2";
            case P<P<A, ?>, ?>(P<A, ?>(M _, _), Integer _) -> "3";
            default -> "d";
        };
    }
    static void print(String result) {
        System.out.print(result + " " + calls + " ");
        calls = 0;
    }
    public static void main(String[] args) {
        for (Object c : new Object[] {null, "s", "long", 1, new A()}) {
            for (int a = 1; a < 4; a += 2) {
                for (long b = 1; b < 8; b += 4) print(primitives(new Q(a, b, c)));
            }
            for (A a : new A[] {null, new A(), new B()}) {
                for (Object b : new Object[] {null, "t", 3}) print(nested(new P<>(new P<>(a, b), c)));
            }
            System.out.println();
        }
    }
}"#,
        &[],
    );
}

#[test]
fn primitive_component_tests_keep_the_bound_records_and_bindings() {
    compare_jdk25(
        "primitive-component-frames",
        r#"class Main {
    record Q(Integer a, Object b) {}
    record P(int a, Object b) {}
    record R(Q l, P r, String s) {}
    record L(Long a, long c, Object b) {}
    record V(Q l, int r, String s) {}
    static String first(Object o) { return o instanceof Q(int x, Object y) ? "y" + x + y : "n"; }
    static String nested(Object o) {
        return o instanceof R(Q(int x, Object y), P(int z, Object w), String s) ? "y" + x + y + z + w + s : "n";
    }
    static String before(Object o) {
        return o instanceof V(Q(Integer x, String y), byte z, String s) ? "y" + x + y + z + s : "n";
    }
    static String wide(Object o) {
        final int k = 5;
        if (o instanceof L(long x, int c, Object y)) return "y" + x + y + c + k;
        return "n";
    }
    static String cases(Object o) {
        return switch (o) {
            case R(Q(int x, Object y), P(byte z, Object w), String s) when x > 1 -> "a" + x + y + z + w + s;
            case R(Q(int x, Object y), P(int z, Object w), String s) -> "b" + x + y + z + w + s;
            case Q(int x, Object y) -> "q" + x + y;
            case L(long x, float f, Object y) -> "l" + x + f + y;
            default -> "d";
        };
    }
    public static void main(String[] args) {
        for (Object o : new Object[] {
                new Q(1, "a"), new Q(null, "b"), new R(new Q(1, 2), new P(3, 4), "s"),
                new R(new Q(2, null), new P(3, 4), null), new R(new Q(2, null), new P(3000, 4), null),
                new R(new Q(2, 3), null, null), new L(1L, 2, 3), new L(1L << 40, 1L << 40, null),
                new L(null, 2, null), new V(new Q(1, "t"), 2, "s"), new V(new Q(1, "t"), 200, "s")}) {
            System.out.println(before(o) + " " + first(o) + " " + nested(o) + " " + wide(o) + " " + cases(o));
        }
    }
}"#,
        &["--enable-preview"],
    );
}

#[test]
fn record_patterns_check_the_bounds_of_their_type_arguments() {
    let errors = compare_diagnostics(
        "record-pattern-argument-bounds",
        &[(
            "T.java",
            "class T {
    record R<T extends Number>(T t) {}
    record S<T extends Comparable<? super T>, U>(T t, R<? extends Number> u) {}
    record B(Object o) {}
    int test(R<Integer> r, S<Integer, ?> s, R<? extends Number> n, Object o) {
        if (r instanceof R<String>(var x)) return 0;
        if (s instanceof S<? super Integer, ?>(var x, R<? super Object>(var y))) return 1;
        if (s instanceof S<Integer, ?>(var x, R<? extends Number>(var y))) return 2;
        return switch (n) { case R<? extends Number>(var x) -> 3; };
    }
    int nested(S<Integer, ?> s) {
        return switch (s) { case S<Integer, ?>(var x, R<Object>(var z)) -> 1; };
    }
}",
        )],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.not.within.bounds").count(), 3);
}

#[test]
fn patterns_test_components_of_records_with_erroneous_arguments() {
    let errors = compare_diagnostics(
        "record-pattern-erroneous-component",
        &[(
            "T.java",
            "class T {
    record Z<T extends Cloneable>(T t) {}
    static final class F {}
    static <M> int test(Z<M> z) {
        if (z instanceof Z<M>(F x)) return 1;
        return 2;
    }
    static <M> Object cast(Z<M> z) { return (F) z.t(); }
}",
        )],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.not.within.bounds").count(), 3);
}

#[test]
fn failed_nullable_record_case_resumes_the_enclosing_switch() {
    // Early javac 21 loops here. Check the result directly and bound retries.
    let w = Workspace::new("null-merged-pattern-restart");
    let source = r#"package demo;
class Main {
    static int attempts;
    static boolean guard() {
        if (++attempts > 4) throw new AssertionError("repeated guard");
        return false;
    }
    record Pair(Object left, Object right) {
        public Object right() {
            if (++attempts > 4) throw new AssertionError("repeated component test");
            return right;
        }
    }
    record Box(Object value) {}
    static String test(Object o) {
        return "case " + switch (o) {
            case Pair(String a, String b) -> a + b;
            case Pair(var a, String b) -> b;
            case Pair p -> "fallback";
            default -> "other";
        };
    }
    static int nested(Object o) {
        return 10 + switch (o) {
            case Box(Pair(String a, String b)) -> 1;
            case Box(Pair(var a, var b)) when guard() -> 2;
            case Box(Pair p) -> 3;
            default -> 4;
        };
    }
    public static void main(String[] args) {
        System.out.println(test(new Pair(null, null)));
        attempts = 0;
        System.out.println(test(new Pair(null, "ok")));
        attempts = 0;
        System.out.println(nested(new Box(new Pair(null, null))));
    }
}
"#;
    std::fs::write(w.0.join("Main.java"), source).unwrap();
    success(ravac().arg("-d").arg(&w.0).arg(w.0.join("Main.java")));
    assert_eq!(execute(&w.0).stdout, b"case fallback\ncase ok\n13\n");
}

#[test]
fn abrupt_record_rules_share_the_selector_across_cleanup() {
    let source = r#"package demo;
class Main {
    static int reads;
    record Box(Object value) {
        public Object value() { return ++reads == 1 ? 7 : "changed"; }
    }
    static String test(Object o) {
        return switch (o) {
            case Box(String s) -> {
                try { yield s; }
                finally { reads++; }
            }
            case Box(Integer i) -> "integer " + i;
            default -> "other";
        };
    }
    public static void main(String[] args) {
        System.out.println(test(new Box(0)) + " " + reads);
    }
}
"#;
    assert_eq!(compare_program("merged-record-cleanup", source), b"integer 7 1\n");
}

#[test]
fn concrete_record_selectors_use_the_target_release_type() {
    let w = Workspace::new("record-selector-release");
    let source = r#"package demo;
class Main {
    static int reads;
    record Row(Object key, Object value) {
        public Object value() {
            if (++reads > 8) throw new AssertionError("repeated match");
            return value;
        }
    }
    static int choose(Row row) {
        return switch (row) {
            case Row(String k, Integer v) -> 1;
            case Row(Object k, Integer v) -> 2;
            case Row(Object k, Object v) -> 3;
        };
    }
    public static void main(String[] args) {
        System.out.println(choose(new Row("s", 7)));
        System.out.println(choose(new Row(null, 7)));
        System.out.println(choose(new Row(null, "s")));
    }
}"#;
    std::fs::write(w.0.join("Main.java"), source).unwrap();
    let compile = |mut compiler: std::process::Command, out: &str| {
        success(compiler.current_dir(&w.0).args(["--release", "21", "-d", out, "Main.java"]));
        w.0.join(out)
    };
    let ours = compile(ravac(), "ours");
    assert_eq!(execute(&ours).stdout, b"1\n2\n3\n");
    // javac 21 repeatedly selects the second case for the last input.
    if javac_major() >= 23 {
        let reference = compile(jdk("javac"), "reference");
        assert_eq!(instructions(&ours, "demo.Main"), instructions(&reference, "demo.Main"));
    }
}

#[test]
fn nullable_record_fallback_reads_the_component_as_often_as_host_javac() {
    compare_program(
        "nullable-record-fallback",
        r#"package demo;
        class Main {
            record Box(Object value) {
                static int reads;
                public Object value() { reads++; return value; }
            }
            static String pick(Box b) {
                return switch (b) {
                    case Box(String s) -> s;
                    case Box(var x) -> "other";
                };
            }
            public static void main(String[] args) {
                System.out.println(pick(new Box(42)) + Box.reads);
            }
        }"#,
    );
}

#[test]
fn a_local_after_a_for_loop_clears_its_pattern_variable() {
    for source in [
        (
            "Q3.java",
            r#"class Q3 { static void a(Object o) { for (; !(o instanceof Long l);) { } long q = 1;
    q += l; } static void d(Object o) { for (; !(o instanceof Long l);) { } int q; q = 1;
    long r = l; } static void g(Object o) { while (!(o instanceof Long l)) { }
    long r = l; } static void i(Object o) { for (int i = 0; !(o instanceof Long l);
    i++) { } long r = l; long s = 5; System.out.println(l + s); }
    public static void main(String[] a) { i(4L); } }"#,
        ),
        (
            "N02.java",
            r#"import java.util.function.*;
class N02 { static void m(Object o) { int n=0; for (; !(o instanceof Long l); n++) { }
    long q = l; } }"#,
        ),
    ] {
        common::compare_diagnostics("cleared-pattern-variable", &[source], &[]);
    }
}

#[test]
fn a_cleared_pattern_variable_is_assigned_again_by_a_write() {
    common::compare_program(
        "rewritten-pattern-variable",
        r#"package demo; class Main { static long a(Object o) { for (; !(o instanceof Long l);) { } int q; l = 5L; System.out.println(l); q = 2; return l + q; }
 static long b(Object o) { for (; !(o instanceof Long l);) { } int q; if (o != null) { l = 7L; System.out.println(l); } else l = 8L; System.out.println(l); q = 1; return q + l; }
 static int c(Object o) { for (; !(o instanceof Long l);) { } int q; for (int i = 0; i < 2; i++) { l = 1L * i; System.out.println(l); } q = 1; return q; }
 static long d(Object o) { for (; !(o instanceof Long l);) { } int q; q = 1; l++; l += 2; return l + q; }
 static long e(Object o) { for (; !(o instanceof Long l);) { } long q = (l = 5L) + l; return l + q; }
 static long f(Object o) { for (; !((switch (o instanceof Integer i ? 1 : 2) { default -> o instanceof String s || true; }) && o instanceof Long l);) { } int a = 1; int b; long r = l; b = 2; return r + a + b; }
 static long g(Object o) { for (; !(o instanceof Long l);) { } int a = switch (1) { default -> { if (o instanceof Long m) yield 1; yield 2; } }; int b; long r = l; b = 2; return r + a + b; }
 static long h(Object o) { boolean x; for (x = o instanceof Integer i; !(o instanceof Long l); ) { } int a = 1; int b; b = 2; return l + a + b; }
 static long i(Object o) { for (; !(o instanceof Long l);) { } int q; try { l = 3L; System.out.println(l); } finally { q = 1; } return l + q; }
 public static void main(String[] x) { Object o = 4L; System.out.println(a(o) + b(o) + c(o) + d(o) + e(o) + f(o) + g(o) + h(o) + i(o)); } }"#,
    );
    common::compare_diagnostics(
        "updated-cleared-pattern-variable",
        &[(
            "Z2.java",
            r#"class Z2 { static void a(Object o) { for (; !(o instanceof Long l);) { } int q; l++; System.out.println(l); q = 1; }
 static void b(Object o) { for (; !(o instanceof Long l);) { } int q; l += 2; System.out.println(l); q = 1; }
 static void c(Object o) { for (; !(o instanceof Long l);) { } int q; l = l + 1; System.out.println(l); q = 1; }
 static void d(Object o) { for (; !(o instanceof Long l);) { } int q; long r = l++; q = 1; }
 static void e(Object o) { for (int i = 0; !(o instanceof Long l); i++) { } long a = l = 5L; int b; System.out.println(l); b = 1; } }"#,
        )],
        &[],
    );
}

#[test]
fn bindings_outlive_a_labeled_statement_without_a_break() {
    let main = |body: &str| {
        format!(
            "package demo;\nclass Main {{\n    static void run(Object o) {{\n{body}\n    }}\n    public static void main(String[] a) {{ run(\"abc\"); }}\n}}"
        )
    };
    let source = main(
        r#"
        int n = 1;
        a: b: if (!(o instanceof String s && s.length() > n)) { n++; return; }
        int m = 2;
        System.out.println(s + m);
        c: while (!(o instanceof CharSequence t)) { o = "x"; continue c; }
        Runnable r = () -> System.out.println(t + s);
        r.run();"#,
    );
    compare_instructions("labeled-bindings", &source, &["demo.Main"]);
    let source = main(
        r#"
        a: if (!(o instanceof String s)) break a;
        System.out.println(s);"#,
    );
    let raw = compare_diagnostics("labeled-binding-break", &[("Main.java", &source)], &[]);
    assert!(raw.contains("cant.resolve"), "{raw}");
}

#[test]
fn later_variables_reuse_the_address_of_a_pattern_variable_after_a_for_loop() {
    common::compare_program(
        "reused-binding-address",
        r#"package demo; import java.util.function.*; class Main { static int n;
 static class C implements AutoCloseable { public void close() { } }
 static long a(Object o) { for (; !(o instanceof Long l);) { } int q; l = 3L; Supplier<Long> r = () -> l; q = 1; return r.get() + q; }
 static long b(Object o, Object p) { for (; !(o instanceof Long l);) { } { int q; } for (; !(p instanceof Long m);) { } return l + m; }
 static long c(Object o) { for (; !(o instanceof Long l);) { } try { n++; } finally { int q; } return l; }
 static long d(Object o) { for (; !(o instanceof Long l);) { } { int q; } try (C c = new C()) { n++; } return l; }
 static long e(Object o) { for (; !(o instanceof Long l);) { } { int q; } switch (n) { case 1: int z; default: l = 4L; } return l; }
 static long f(Object o) { for (int i = 0; !(o instanceof Long l);) { } while (n < 3 && o instanceof Long k) { int q; l = 5L; n++; } return get(() -> l); }
 static long get(Supplier<Long> s) { return s.get(); }
 static long g(Object o, Object p) { for (; !(o instanceof Long l);) { } { int q; } switch (p) { case Long k -> { return l; } default -> { } } return 7; }
 public static void main(String[] x) { Object o = 4L; System.out.println(a(o) + b(o, 5L) + c(o) + d(o) + e(o) + f(o) + g(o, "")); } }"#,
    );
    common::compare_diagnostics(
        "reused-binding-addresses",
        &[(
            "U.java",
            r#"import java.util.function.*;
class U { int n;
 static void p(long x) { } static void run(Runnable r) { } static void app(LongConsumer c) { }
 void a(Object o) { for (; !(o instanceof Long l);) { } p(1); long q = l; }
 void b(Object o) { for (; !(o instanceof Long l);) { } class X { } long q = l; }
 void c(Object o) { for (; !(o instanceof Long l);) { } int q; run(() -> p(l)); }
 void d(Object o) { for (; !(o instanceof Long l);) { return; } Runnable r = () -> p(l); }
 void e(Object o) { for (; !(o instanceof Long l);) { } { int q; } p(l); }
 void f(Object o) { for (; !(o instanceof Long l);) { } for (long x : new long[1]) { l = x; } p(l); }
 void g(Object o) { for (; !(o instanceof Long l);) { } int q; try { l = 3L; } catch (RuntimeException e) { } p(l); }
 void h(Object o) { for (; !(o instanceof Long l);) { } int q; switch (n) { case 4: l = 1L; case 5: p(l); } }
 void i(Object o, Object k) { for (; !(o instanceof Long l);) { } for (; !(k instanceof Long m) && k != null;) { break; } long z = l; }
 void j(Object o) { int i; for (i = 0; !(o instanceof Long l); i++) { } int q; int w; long z = l; }
 void k(Object o, Object k) { for (; !(o instanceof Long l && k instanceof Long m);) { } app(x -> { int q; p(m); }); p(m); }
 void m(Object o) { L: for (; !(o instanceof Long l);) { } int q; p(l); }
 void n(Object o) { for (; !(o instanceof Long l);) { } switch (n) { case 1: int q; case 2: p(l); default: } p(l); }
}"#,
        )],
        &[],
    );
}

#[test]
fn exceptions_thrown_by_guards_are_not_checked() {
    common::compare_program(
        "guard-exceptions",
        r#"package demo; import java.util.function.*; class Main { record R(Object a) { } enum E { A, B }
 static boolean t(Object o) throws java.io.IOException { return true; }
 static int a(Object o) { return switch (o) { case R(String s) when t(s) -> 1; case String s when t(s) -> 2;
  case Integer i when ((BooleanSupplier) () -> t(i)).getAsBoolean() -> 3;
  case Long l when new Object() { boolean x() { return t(l); } }.x() -> 4;
  case Character c when switch (1) { default -> { try { yield true; } catch (java.io.IOException e) { yield false; } } } -> 5; default -> 0; }; }
 static int b(E x) { switch (x) { case E y when y == E.A && t(y) -> { return 6; } case A, B -> { return 7; } } }
 public static void main(String[] x) { System.out.println("" + a(new R("")) + a("") + a(1) + a(1L) + a('c') + b(E.A)); } }"#,
    );
    common::compare_diagnostics(
        "guard-exceptions-uncaught",
        &[(
            "V.java",
            r#"class V { static boolean t(Object o) throws java.io.IOException { return true; }
 static int f(Object o) { try { return switch (o) { case String s when t(s) -> 1; default -> 0; }; } catch (java.io.IOException e) { return 5; } }
 static int g(Object o) { return switch (o) { case String s when t(s) -> t(s) ? 1 : 2; default -> 0; }; } }"#,
        )],
        &[],
    );
}

#[test]
fn a_binding_clash_is_reported_after_a_folded_null_comparison() {
    common::compare_diagnostics(
        "folded-binding-clash",
        &[(
            "V.java",
            r#"class V { static void f(Object o) {
  boolean q = (null == null || !(o instanceof String s)) && !(o instanceof String s);
  boolean r = (null != null && (o instanceof String s)) || (o instanceof String s); } }"#,
        )],
        &[],
    );
}

#[test]
fn a_for_each_variable_assigns_the_pattern_variable_at_its_address() {
    common::compare_program(
        "for-each-binding-address",
        r#"package demo; class Main { static void run(Runnable r) { r.run(); }
 static void a(Object o) { for (; !(o instanceof Long l);) { } run(() -> System.out.println(l)); for (long z : new long[0]) { throw new RuntimeException(); } l = 3L; }
 public static void main(String[] x) { a(4L); } }"#,
    );
    common::compare_diagnostics(
        "for-each-binding-addresses",
        &[(
            "U.java",
            r#"class U {
 static void p(long x) { } static void run(Runnable r) { }
 void a(Object o) { for (; !(o instanceof Long l);) { } run(() -> p(l)); for (long z : new long[0]) { } l = 3L; }
 void b(Object o) { for (; !(o instanceof Long l);) { } run(() -> p(l)); for (Object z : java.util.List.of()) { } l = 3L; }
 void c(Object o, boolean b) { for (; !(o instanceof Long l);) { } run(() -> p(l)); for (long z : new long[0]) { if (b) break; return; } l = 3L; }
}"#,
        )],
        &[],
    );
}

#[test]
fn a_case_local_clears_the_pattern_variable_at_its_address_in_later_cases() {
    common::compare_program(
        "case-binding-address",
        r#"package demo; class Main { static void run(Runnable r) { r.run(); }
 static void a(Object o, int n) { for (; !(o instanceof Long l);) { } run(() -> System.out.println(l)); switch (n) { case 1: long q; case 2: l = 5L; break; default: } }
 static void b(Object o, int n) { for (; !(o instanceof Long l);) { } run(() -> System.out.println(l)); switch (n) { case 1: long q; case 2: break; } l = 5L; }
 public static void main(String[] x) { for (int i = 0; i < 3; i++) { a(4L, i); b(5L, i); } } }"#,
    );
    common::compare_diagnostics(
        "case-binding-addresses",
        &[(
            "U.java",
            r#"class U {
 static void p(long x) { } static void run(Runnable r) { }
 void a(Object o, int n) { for (; !(o instanceof Long l);) { } switch (n) { case 1: case 2: long w; l = 5L; } p(l); }
 void b(Object o, int n) { for (; !(o instanceof Long l);) { } run(() -> p(l)); switch (n) { case 1: long q; l = 4L; case 2: l = 5L; } }
}"#,
        )],
        &[],
    );
}

#[test]
fn operands_with_bindings_stay_after_a_null_comparison_that_decides() {
    common::compare_program(
        "dropped-operand-bindings",
        r#"package demo; class Main { static void u(int i) { System.out.println(i); } record R(String a) { }
 static void a(Object o) { u(!(null != null && o instanceof String s && s.length() > 2) ? 3 : 4); }
 static void b(Object o) { u((null == null || !(o instanceof String s) || s.length() > 2) ? 3 : 4); }
 static void c(Object o) { boolean q = !(null != null && o instanceof R(var s) && s.length() > 2); u(q ? 3 : 4); }
 static boolean g(java.util.function.BooleanSupplier s) { return s.getAsBoolean(); }
 static void d(Object o, int n) { u(g(() -> null == null || !(o instanceof String s)) ? 3 : 4); u(g(() -> !(null != null && o instanceof String s) || new Object() { int q = n; }.q > 2) ? 3 : 4); }
 public static void main(String[] x) { a("abc"); b("abc"); c("abc"); d("abc", 1); } }"#,
    );
    common::compare_diagnostics(
        "dropped-operand-binding",
        &[(
            "U.java",
            r#"class U { static void u(boolean b) { }
 void a(Object o) { u(!(null != null && o instanceof final String s && (s = "") == "")); }
 void b(Object o) { u(!(null != null && o instanceof String s || s == "")); }
}"#,
        )],
        &[],
    );
}

#[test]
fn a_final_pattern_variable_after_a_for_loop_is_never_assigned_again() {
    common::compare_diagnostics(
        "final-binding-address",
        &[(
            "U.java",
            r#"class U { static boolean c() { return true; }
 void a(Object o) { for (; !(o instanceof final Long v);) { } long q; v = 3L; }
 void b(Object o) { for (; !(o instanceof final Long v);) { } { long q; } v = 3L; }
 void c(Object o) { for (; !(o instanceof final Long v);) { } long q; for (; c(); v = 2L) { } }
 int d(Object o, int n) { for (; !(o instanceof final Long v);) { } return switch (n) { default -> { long q; v = 3L; yield 1; } }; }
}"#,
        )],
        &[],
    );
    common::compare_diagnostics(
        "final-binding-address-update",
        &[(
            "U.java",
            r#"class U { static void run(Runnable r) { }
 void a(Object o) { for (; !(o instanceof final Long v);) { } { long q; } --v; }
 void b(Object o) { for (; !(o instanceof final Long v);) { } long q; v += 2; }
 void c(Object o) { for (; !(o instanceof final Long v);) { } long q; run(() -> { v++; }); }
}"#,
        )],
        &[],
    );
}

#[test]
fn a_switch_without_default_keeps_the_assignments_before_its_cases() {
    common::compare_program(
        "switch-binding-address",
        r#"package demo; class Main { static void p(long x) { System.out.println(x); }
 static void a(Object o, int n) { for (; !(o instanceof Long l);) { } switch (n) { case 1: { long q; } } p(l); }
 static void b(Object o, int n) { for (; !(o instanceof Long l);) { } switch (n) { case 1: if (n > 0) { long q; } } p(l); }
 static void c(Object o, int n) { for (; !(o instanceof Long l);) { } switch (n) { case 1: try { long q; } catch (RuntimeException e) { } } p(l); }
 static void d(Object o, int n) { for (; !(o instanceof Long l);) { } switch (n) { case 1: switch (n) { case 2: long q; } } p(l); }
 static void e(Object o, int n) { for (; !(o instanceof Long l);) { } switch ("" + n) { case "1": { long q; } } p(l); }
 public static void main(String[] x) { for (int i = 0; i < 2; i++) { a(4L, i); b(5L, i); c(6L, i); d(7L, i); e(8L, i); } } }"#,
    );
    common::compare_diagnostics(
        "switch-binding-addresses",
        &[(
            "U.java",
            r#"class U { static void p(long x) { }
 void a(Object o, int n) { for (; !(o instanceof Long l);) { } switch (n) { case 1: { long q; } break; case 2: } p(l); }
 void b(Object o, int n) { for (; !(o instanceof Long l);) { } switch (n) { case 1: default: { long q; } } p(l); }
 void c(int n) { long l; switch (n) { case 1: l = 1; } p(l); }
}"#,
        )],
        &[],
    );
}

#[test]
fn an_empty_finally_restores_the_assignments_before_the_try() {
    common::compare_program(
        "empty-finally-binding-address",
        r#"package demo; class Main { static void p(long x) { System.out.println(x); }
 static void a(Object o) { for (; !(o instanceof Long l);) { } try { long q; } finally { } p(l); }
 static void b(Object o, int n) { for (; !(o instanceof Long l);) { } x: { try { long q; if (n > 0) break x; } finally { } } p(l); }
 static void c(Object o, int n) { for (; !(o instanceof Long l);) { } int k = switch (n) { case 1 -> { try { long q; yield 2; } finally { } } default -> 1; }; p(l + k); }
 public static void main(String[] x) { a(4L); b(5L, 0); b(5L, 1); c(6L, 1); c(7L, 2); } }"#,
    );
    common::compare_diagnostics(
        "empty-finally-binding-addresses",
        &[(
            "U.java",
            r#"class U { static void p(long x) { } static boolean c() { return true; }
 void a(Object o) { for (; !(o instanceof Long l);) { } try { long q; p(l); } finally { } }
 void b(Object o) { long z; try { for (; !(o instanceof Long l);) { } { long k = 1; } } finally { } p(z); }
 void c(Object o) { for (; !(o instanceof Long l);) { } x: { long z; try { if (c()) break x; } finally { } } p(l); }
 void d(Object o, int n) { for (; !(o instanceof Long l);) { } if (switch (n) { case 1 -> { try { long z; yield c(); } finally { } } default -> c(); }) { } p(l); }
}"#,
        )],
        &[],
    );
}

#[test]
fn variables_in_class_bodies_reuse_the_address_of_a_pattern_variable() {
    common::compare_program(
        "class-body-binding-address",
        r#"package demo; class Main { static void p(long x) { System.out.println(x); }
 static void a(Object o) { for (; !(o instanceof Long l);) { } { long z; } new Object() { { long x = 5L; p(l); } }; }
 static void b(Object o) { for (; !(o instanceof Long l);) { } { long z; } new Object() { void f(long x) { p(l); } }.f(1); }
 static void c(Object o) { for (; !(o instanceof Long l);) { } { long z; } new Object() { final long f; { f = 1; p(l); } }; }
 static void d(Object o) { for (; !(o instanceof Long l);) { } { long z; } class Q { { long x = 5; p(l); } class M { M(long k) { p(l + k); } } } new Q().new M(2); }
 static void e(Object o) { for (; !(o instanceof Long l);) { } { long z; } new Object() { { long x = 5; new Object() { { p(l); } }; } }; }
 public static void main(String[] x) { a(4L); b(5L); c(6L); d(7L); e(8L); } }"#,
    );
    // Before javac 24 the initializers assign it for the code after the class too.
    common::compare_diagnostics(
        "class-initializer-binding-address",
        &[(
            "L.java",
            r#"class L { static void p(long x) { }
 void a(Object o) { for (; !(o instanceof Long l);) { } { long z; } class Q { final long f; { f = 1; } } p(l); }
 void b(Object o) { for (; !(o instanceof Long l);) { } { long z; } new Object() { { new Object() { final long f; { f = 1; } }; p(l); } }; }
}"#,
        )],
        &[],
    );
    common::compare_diagnostics(
        "class-body-binding-addresses",
        &[(
            "U.java",
            r#"class U { static void p(long x) { }
 void a(Object o) { for (; !(o instanceof Long l);) { } { long z; } new Object() { { long x; p(l); } }; }
 void b(Object o) { for (; !(o instanceof Long l);) { } { long z; } class Q { { { long x = 5; } { long y; } p(l); } } }
 void c(Object o) { { for (; !(o instanceof Long l);) { } { long z; } } Long l; new Object() { { p(l); } }; }
}"#,
        )],
        &[],
    );
}

#[test]
fn a_finalizer_starts_with_the_assignments_before_the_try() {
    common::compare_program(
        "finalizer-binding-address",
        r#"package demo; class Main { static void p(long x) { System.out.println(x); }
 static void a(Object o) { for (; !(o instanceof Long l);) { } try { long z; return; } finally { new Object() { { p(l); } }; } }
 static void b(Object o, int n) { for (; !(o instanceof Long l);) { } while (n-- > 0) { try { long z; if (n > 0) break; } finally { class Q { { p(l); } } new Q(); } } }
 public static void main(String[] x) { a(4L); b(5L, 1); b(6L, 2); } }"#,
    );
}

#[test]
fn a_local_class_in_a_guard_throws_unreported_exceptions() {
    common::compare_diagnostics(
        "guard-local-class-exceptions",
        &[(
            "U.java",
            r#"class U { static boolean g(Runnable r) { return true; } static void t() throws Exception { }
 void a(Object o) { switch (o) { case String s when g(() -> { class Q { { t(); } void f() { t(); } } new Q().f(); }) -> { } default -> { } } }
 void b() { class Q { void f() { t(); } } }
}"#,
        )],
        &[],
    );
}

#[test]
fn dead_code_keeps_the_state_of_pattern_variables_beyond_the_next_address() {
    common::compare_diagnostics(
        "dead-binding-address",
        &[
            (
                "C.java",
                r#"class C { static boolean c() { return true; } static void run(Runnable r) { }
 void a(Object o) { for (; !(o instanceof Long v);) { } if (false) while (c()) { v = 4L; { int y; } } new Object() { long f = v; }; }
 void b(Object o) { for (; !(o instanceof Long v);) { } if (false) while (c()) { v = 4L; { int y; } } run(() -> v.intValue()); }
 void d(Object o) { for (; !(o instanceof Long v);) { } if (false) { v = 4L; } run(() -> v.intValue()); }
}"#,
            ),
            (
                "U.java",
                r#"class U { static void p(long x) { }
 void a(Object o) { for (; !(o instanceof Long v);) { } { int z; } if (false) { p(v); } }
 void b(Object o) { for (; !(o instanceof Long v);) { } { int z; } Runnable r = () -> { if (false) { p(v); } }; }
}"#,
            ),
        ],
        &[],
    );
    common::compare_program(
        "dead-binding-address-taken",
        r#"package demo; class Main { static boolean c() { return true; } static void run(Runnable r) { r.run(); }
static void a(Object o) { for (; !(o instanceof Long v);) { } int z; if (false) { System.out.println(v); } z = 1; System.out.println(z); }
static void b(Object o) { for (; !(o instanceof Long v);) { } int z; if (false) { v = 4L; } z = 1; System.out.println(z); }
static void d(Object o) { for (; !(o instanceof Long v);) { } { int z; } v = 2L; if (false) { System.out.println(v); } run(() -> System.out.println(v)); }
static void e(Object o) { for (; !(o instanceof Long v);) { } for (int i : new int[1]) { } if (false) { System.out.println(v); } }
public static void main(String[] args) { a(1L); b(1L); d(1L); e(1L); } }"#,
    );
}

#[test]
fn loops_keep_the_bindings_after_a_null_comparison_that_decides() {
    common::compare_program(
        "dropped-loop-bindings",
        r#"package demo; class Main { static boolean b; static Object o = "x"; static void u(int i) { System.out.println(i); }
 static void a() { while (null != null && o instanceof Integer p) { u(1); if (b) u(2); u(3); } }
 static void c() { if (null == null || !(o instanceof Integer p)) { u(1); } else u(p); }
 public static void main(String[] x) { a(); c(); } }"#,
    );
}

#[test]
fn do_loops_end_at_the_scope_of_their_bindings() {
    let mut source = String::from(
        "package demo; class T { static final boolean K = true; static Object o; static boolean a, b; static int i; record R(String a, int b) { }\n",
    );
    let conditions = [
        "o instanceof String p && p.length() > 1",
        "!(o instanceof String p) || p.length() > 1",
        "a || o instanceof String p",
        "o instanceof R(String p, int q) && q > 1",
        "true || o instanceof String p",
        "o instanceof String",
    ];
    for (i, test) in conditions.iter().enumerate() {
        source.push_str(&format!(
            "static void a{i}() {{ while (b) {{ do {{ i++; }} while ({test}); }} }}
static void b{i}() {{ if (b) {{ do {{ i++; if (a) break; }} while ({test}); }} else i--; }}
static void c{i}() {{ do {{ i++; if (a) break; }} while ({test}); }}\n"
        ));
    }
    source.push_str(
        "static void d() { while (b) { do { if (a) break; if (K || b) return; } while (o instanceof String p); } }",
    );
    source.push_str("} class Main { public static void main(String[] a) { } }");
    common::compare_instructions("do-binding-scope", &source, &["demo.T"]);
}

#[test]
fn declared_bindings_keep_the_goto_before_a_dropped_condition() {
    let source = r#"package demo;
class N1 { static final boolean K = true, F = false; static boolean a, b; static Object O; static void u() {} static boolean s(boolean q) { return q; }
 static void a() { if (s(a)) { u(); } else { if (null != null && O instanceof String p && p.length() > 1) {} } }
 static void b() { if (s(a)) { u(); } else { if (null != null && O instanceof String p) {} } }
 static void c() { if (s(a)) { u(); } else { if (F && O instanceof String p) {} } }
 static void d() { if (s(a)) { u(); } else { if (null != null && a) {} } }
 static void e() { if (s(a)) { u(); } else { if (null != null && O instanceof String p) { u(); } } }
 static void f() { if (s(a)) { u(); } else { if (null != null && O instanceof String p) { u(); } else { u(); } } }
 static void g() { if (s(a)) { if (null != null && O instanceof String p) { u(); } } else { u(); } }
 static void h() { if (s(a)) { u(); } else { if (null == null || O instanceof String p) { } else u(); } }
 static void i() { if (s(a)) { u(); } else { if (null == null || !(O instanceof String p)) { } else u(); } }
 static void k() { l: { if (a) break l; if (O instanceof String p ? b : (null != null && F)) { } } }
 static void l() { l: { if (a) break l; if (null != null && O instanceof String p) { } } }
 static void o() { l: { if (a) break l; int k; if (null != null && O instanceof String p) { } } }
 static void q() { while (s(a)) { if (b) continue; if (null != null && O instanceof String p) { } } }
}
class Main { public static void main(String[] x) { N1.a(); N1.h(); N1.l(); } }"#;
    common::compare_instructions("declared-binding-goto", source, &["demo.N1"]);
}

#[test]
fn guards_that_lower_folds_to_true_leave_no_restart() {
    let source = r#"package demo;
class G1 { static final boolean K = true, F = false; static boolean a, b; static int k; static Object o() { return null; } static void u() {}
 static void a(Object o) { switch (o) { case String p when K || a -> { int z; u(); } default -> {} } }
 static void b(Object o) { switch (o) { case String p when K || a -> { if (o() instanceof String q) u(); } default -> {} } }
 static void c(Object o) { switch (o) { case String p when K || a && b -> { if (o() instanceof String q) u(); } default -> {} } }
 static void d(Object o) { switch (o) { case String p when a || K -> { if (o() instanceof String q) u(); } default -> {} } }
 static void e(Object o) { switch (o) { case String p when !F -> { if (o() instanceof String q) u(); } default -> {} } }
 static void f(Object o) { switch (o) { case String p when a -> { if (o() instanceof String q) u(); } default -> {} } }
 static void g(Object o) { switch (o) { case String p when a || b -> { if (o() instanceof String q) u(); } default -> {} } }
 static void h(Object o) { switch (o) { case String p when null == null -> { if (o() instanceof String q) u(); } default -> {} } }
 static void i(Object o) { switch (o) { case String p when (K) || (a) && b -> { u(); if (o() instanceof String q) u(); } default -> {} } }
 static void j(Object o) { switch (o) { case String p when K || a && b -> { int z; if (a) z = 1; } default -> {} } }
 static void l(Object o) { switch (o) { case String p when K || a && b -> { while (o() instanceof String q) u(); } default -> {} } }
 static void m(Object o) { if (K || a) { if (o() instanceof String q) u(); } u(); if (a) { if (K || b) { int z; u(); } } }
 static void n(Object o) { while (K || a) { if (o() instanceof String q) u(); } }
 static void p(Object o) { if (a && (K || b)) { if (o() instanceof String q) u(); } if (a && (K || b)) { int z; u(); } }
 static void q(Object o) { for (; K || a; ) { int z; if (o() instanceof String q) u(); } }
 static int r(Object o) { return switch (o) { case String p when K || a -> { if (o() instanceof String q) u(); yield 1; } default -> 2; }; }
}
class G2 { static final boolean K = true, F = false; static boolean a, b; static int k; static Object o() { return null; } static void u() {}
 record R(Object x, Object y) {} sealed interface I {} record A(int x) implements I {} record B(String s) implements I {}
 static void a(Object o) { switch (o) { case R(String p, var q) when K || a -> { int z; u(); } default -> {} } }
 static void b(Object o) { switch (o) { case R(String p, var q) when K || a -> { if (o() instanceof String s) u(); } case R(Integer p, var q) when a || K -> u(); case R(Long p, var q) when a -> u(); default -> {} } }
 static void c(Object o) { switch (o) { case String p when a -> u(); case String p when K || a && b -> { if (o() instanceof String q) u(); } default -> {} } }
 static int d(I o) { return switch (o) { case A(int x) when K || a -> { int y = x; yield y; } case A(var x) -> 1; case B(var s) when a || K -> 3; case B b -> 2; }; }
 static int f(Object o) { switch (o) { case String p when K || o() instanceof String q -> { return 1; } case Integer i when !(o() instanceof String q) || K -> { return 2; } default -> { return 3; } } }
 static void g(Object o) { switch (o) { case String p when a && (K || b) -> { int z; u(); } case Integer i when (a || K) && b -> u(); case Long l when K && (a || K) -> u(); default -> u(); } }
 static void h(Object o) { switch (o) { case String p when K ? K || a : a -> { int z; u(); } case Integer i when a ? K : K -> u(); case Long l when !(F && a) -> { int z; u(); } default -> u(); } }
 static void i(Object o) { for (;;) { switch (o) { case String p when K || a: int z; if (a) continue; case null: default: u(); break; } } }
 static boolean j(Object o) { return switch (o) { case String p when K || a -> a || b; default -> !a; } && b; }
}
class Main { public static void main(String[] x) { G1.a("s"); G1.b("s"); G1.i(1); System.out.println(G1.r("s") + G2.f("s") + G2.f(1)); } }"#;
    common::compare_instructions("always-true-guard", source, &["demo.G1", "demo.G2"]);
}

#[test]
fn bindings_of_a_switch_below_a_statement_keep_their_slots() {
    let source = r#"package demo;
class K4 { static boolean c() { return true; } static void f() {} static int bx;
 static void a(Object o) { while (!(o instanceof String w)) switch (bx) { case 1: if (!(o instanceof String v)) continue; try {} finally {} } try {} catch (RuntimeException x) {} int u; }
 static void b(Object o) { while (!(o instanceof String w)) switch (bx) { case 1: if (!(o instanceof String v)) continue; f(); } int u = 1; }
 static void d(Object o) { while (c()) switch (bx) { case 1: if (!(o instanceof String v)) continue; f(); } int u = 1; }
 static void e(Object o) { while (c()) switch (bx) { case 1: if (!(o instanceof String v)) continue; try {} finally {} } int u = 1; }
 static void g(Object o) { while (c()) { if (!(o instanceof String v)) continue; try {} finally {} } int u = 1; }
 static void h(Object o) { while (c()) { if (!(o instanceof String v)) continue; f(); } int u = 1; }
 static void i(Object o) { switch (bx) { case 1: if (!(o instanceof String v)) return; try {} finally {} } int u = 1; }
 static void j(Object o) { while (!(o instanceof String w)) switch (bx) { case 1: if (!(o instanceof String v)) continue; try {} finally {} } int u = 1; }
 static void k(Object o) { while (!(o instanceof String w)) switch (bx) { case 1: if (!(o instanceof String v)) continue; } int u = 1; }
 static void l(Object o) { while (!(o instanceof String w)) switch (bx) { case 1: if (!(o instanceof String v)) continue; try {} finally {} } try {} catch (RuntimeException x) {} int u = 1; }
 static void m(Object o) { while (!(o instanceof String w)) f(); try {} catch (RuntimeException x) {} int u = 1; }
 static void n(Object o) { while (!(o instanceof String w)) { switch (bx) { case 1: if (!(o instanceof String v)) continue; f(); } } int u = 1; }
 static void p(Object o) { while (!(o instanceof String w)) switch (bx) { case 1: String t = o + ""; if (c()) continue; try {} finally {} } int u = 1; }
 static void q(Object o) { while (!(o instanceof String w)) switch (bx) { case 1: if (!(o instanceof String v)) break; f(); } int u = 1; }
 static void r(Object o) { while (!(o instanceof String w)) switch (bx) { case 1: if (!(o instanceof String v)) continue; f(); default: } int u = 1; }
 static void s(Integer b, Object o) { while (!(o instanceof String w)) switch (b) { case 1: if (!(o instanceof String v)) continue; try {} finally {} } int u = 1; }
 static void t(Object o) { while (c()) for (int z : new int[1]) if (!(o instanceof String v)) return; int u = 1; }
 static void u(Object o) { for (int z : new int[1]) switch (bx) { case 1: if (!(o instanceof String v)) return; f(); } int u = 1; }
 static void v(Object o) { switch (bx) { case 1: switch (bx + 1) { case 2: if (!(o instanceof String v)) break; f(); } int k = 1; } int u = 1; }
 static void w(Object o) { if (c()) switch (bx) { case 1: if (!(o instanceof String v)) return; int k = v.length(); } else f(); int u = 1; }
 static void x(Object o) { if (c()) switch (bx) { case 1 -> { if (!(o instanceof String v)) return; int k = v.length(); } } int u = 1; }
 static void y(Object o) { do switch (bx) { case 1: if (!(o instanceof String v)) continue; int k = v.length(); default: while (!(o instanceof Integer i)) f(); } while (c()); int u = 1; }
 static void z(Object o) { L: while (c()) switch (bx) { case 1: if (o instanceof String v) { } else continue L; synchronized (o) { int k = v.length(); } } int u = 1; }
}
class Main { public static void main(String[] x) { K4.bx = 1; K4.i("s"); K4.v("s"); K4.w("s"); K4.b("s"); } }"#;
    common::compare_instructions("nested-switch-bindings", source, &["demo.K4"]);
}

#[test]
fn variables_of_a_for_statement_end_before_the_bindings_it_leaves() {
    common::compare_program(
        "for-variables-binding-slots",
        r#"package demo; class Main { static int n; static boolean c() { return n++ > 3; } static void u(long i) { System.out.println(i); }
 static void a(Object o) { for (long v = 0, w = 1; !(o instanceof Long x);) { n++; } long z = 1; if (c()) u(z); u(x); }
 static void b(Object o) { for (long v, w = 1; !(o instanceof Long x);) { n++; } long z = 1; if (c()) u(z); u(x); }
 static void d(Object o) { int q = 2; for (long v = 5; !(o instanceof Long x && c());) { u(v); } for (int k = 0; k < 2; k++) u(x); u(q); }
 static void e(Object o) { while (c() && n > 1) { for (long v, w = 1; !(o instanceof Long x);) { return; } } }
 static void f(Object o) { switch (n) { case 2: for (long v, w = 1; !(o instanceof Long x);) u(1); default: if (false) switch (n) { case 2 -> { } } } }
 static void g(Object o) { switch (n) { case 1: u(1); case 2: n++; for (long v, w = 1; !(o instanceof Long x);) { { int y; } } return; } for (long v, w = 1; !(o instanceof Long x);) { } }
 public static void main(String[] x) { a(1L); b(2L); d(3L); e(4L); f(5L); n = 1; g(6L); } }"#,
    );
}

#[test]
fn bindings_end_with_an_if_whose_branch_a_do_loop_revives() {
    let source = r#"package demo;
class D1 { static int n; static boolean c() { return n++ > 3; } static void f() {}
 static void a(Object o) { if (!(o instanceof String v)) L: do { if (c()) continue L; return; } while (c()); int u = 1; }
 static void b(Object o) { if (!(o instanceof String v)) { do return; while (switch (n) { default -> c(); }); } int u = 1; }
 static void e(Object o) { if (!(o instanceof String v)) L: do { do { continue L; } while (c()); } while (c()); else return; int u = 1; }
 static void g(Object o) { if (!(o instanceof String v)) L: do { do { continue L; } while (c()); } while (true); int u = v.length(); }
}
class Main { public static void main(String[] x) { D1.a("s"); D1.b("s"); D1.e(1); D1.g("s"); } }"#;
    common::compare_instructions("do-revives-branch", source, &["demo.D1"]);
}
