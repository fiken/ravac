mod common;

use common::{Workspace, compare_diagnostics, jdk, ravac, success};
use std::fs;

#[test]
fn null_and_numeric_conditional_boxes_before_unboxing() {
    let output = common::compare_program(
        "nullable-conditional",
        r#"package demo;
public class Main {
    interface LongValue { long get(boolean flag); }
    static int pick(Number n) { return 1; }
    static int pick(long n) { return 2; }
    public static void main(String[] args) {
        LongValue value = b -> { return b ? 4 : null; };
        System.out.println(value.get(true));
        try { value.get(false); } catch (NullPointerException expected) { System.out.println("null"); }
        Integer boxed = 3;
        System.out.println(pick(false ? null : boxed));
        boolean flag = false ? null : true;
        System.out.println(flag);
    }
}"#,
    );
    assert_eq!(output, b"4\nnull\n1\ntrue\n");
    let diagnostics = compare_diagnostics(
        "nullable-narrowing",
        &[(
            "Bad.java",
            "class Bad { static Byte narrow(boolean b) { return b ? 1 : null; } }",
        )],
        &[],
    );
    assert!(diagnostics.contains("java.lang.Integer, java.lang.Byte"));
}

#[test]
fn invalid_operands_are_reported_at_the_operator() {
    compare_diagnostics(
        "operators",
        &[(
            "Ops.java",
            r#"class Ops {
    void v() {}
    String s;
    Object o;
    Integer boxed;
    Long wide;
    void a(int i, double d, boolean b, float f) {
        Object r1 = i & d;
        Object r2 = b | i;
        Object r3 = d << 1;
        Object r4 = i >> 2.0;
        Object r5 = o - 1;
        Object r6 = s * 2;
        Object r7 = b / i;
        Object r8 = o % o;
        Object r9 = o + 1;
        Object r10 = null + null;
        Object r11 = b + 1;
        boolean r12 = !i;
        boolean invalid = b & !1;
        int r13 = ~d;
        int r14 = -b;
        o++;
        --b;
        s -= 1;
        o += null;
        b += 1;
        boolean r16 = i < b;
        boolean r17 = o >= 1;
        boolean r20 = i && b;
        boolean r21 = b || o;
        int r22 = boxed & 1.5;
        long r23 = wide ^ 2.0;
        if (!i) {}
        if (o instanceof String t && !d) {}
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn void_operands_are_reported_at_the_operand() {
    compare_diagnostics(
        "void-operands",
        &[(
            "Void.java",
            r#"class Void {
    void v() {}
    String s;
    int x = 10 + v();
    int y = v() + 10;
    int z = v() + v();
    Object a = s + v();
    Object b = v() + s;
    Object c = "a" + 1 + v();
    boolean d = v() < 1;
    boolean e = (v()) && d;
    void m() {
        s += v();
        int n = -v();
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn inherited_and_imported_fields_can_be_ambiguous() {
    compare_diagnostics(
        "ambiguous-fields",
        &[
            (
                "p/Amb.java",
                r#"package p;

import static java.lang.Integer.*;
import static java.lang.Long.*;
import static p.Amb.C.x;

class Amb {
    interface A { int x = 1; }
    interface B { int x = 2; }
    interface C extends A, B {}
    static class D { public static final int x = 0; }
    static class E extends D implements C {}
    int z = C.x;
    final int w = E.x + 1;
    void n() { Object o = SIZE; Object p = x; }
}
"#,
            ),
            (
                "p/Imports.java",
                r#"package p;

import static p.Imports.Left.*;
import static p.Imports.Right.*;
import static p.Imports.Up.k;
import static p.Imports.Down.k;

class Imports {
    interface Left { int K = 3; }
    interface Right { int K = 4; }
    static class Up { static int k; }
    static class Down { static int k; }
    void f() { int x = K; k = 1; }
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn invalid_operators_do_not_cascade() {
    compare_diagnostics(
        "operator-cascades",
        &[(
            "Cascade.java",
            r#"class Cascade {
    Object v;
    void f(Object o, String s, Double d) {
        boolean b = !o; int x = -o; int y = o * 2; int z = s - 1;
        String t = ~s; long w = o << 1; Object r = ~d;
        x += o;
        if (o && b) {}
        while (b || s) {}
        if (o instanceof Boolean v && v) {}
        if (!(o instanceof Boolean v) || v) {}
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn star_imports_of_one_field_use_the_last_import_as_owner() {
    let workspace = Workspace::new("star-import-owner");
    let file = workspace.0.join("Main.java");
    fs::write(
        &file,
        r#"package p;

import static p.Main.B.*;
import static p.Main.C.*;

class Main {
    static class A { static int X; }
    static class B extends A {}
    static class C extends A {}
    int f() { return X; }
}
"#,
    )
    .unwrap();
    let disassembled = |compiler: &mut std::process::Command, out: &str| {
        let out = workspace.0.join(out);
        success(compiler.arg("-d").arg(&out).arg(&file));
        let javap = success(jdk("javap").arg("-c").arg("-cp").arg(&out).arg("p.Main"));
        String::from_utf8(javap.stdout)
            .unwrap()
            .lines()
            .filter(|line| line.contains("getstatic"))
            .map(|line| line.split("//").nth(1).unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let reference = disassembled(&mut jdk("javac"), "reference");
    assert_eq!(reference, [" Field p/Main$C.X:I"]);
    assert_eq!(disassembled(&mut ravac(), "ours"), reference);
}

#[test]
fn package_fields_compete_only_when_accessible_and_inherited() {
    let parent = (
        "p/A.java",
        "package p; public class A { static int x = 1; }",
    );
    let interface = (
        "p/I.java",
        "package p; public interface I { int x = Integer.valueOf(2); }",
    );
    let bridge = (
        "q/B.java",
        "package q; public class B extends p.A implements p.I { public int read() { return x; } public int local(int x) { class Unused extends p.A {} class L extends p.A { int get() { return x; } } return new L().get(); } }",
    );
    common::compare_class_files(
        "package-field-choice",
        &[
            parent,
            interface,
            bridge,
            (
                "p/C.java",
                "package p; public class C extends q.B { public int again() { return this.x + q.B.x; } }",
            ),
            (
                "demo/Main.java",
                "package demo; public class Main { public static void main(String[] args) { p.C c = new p.C(); System.out.println(c.read() + c.again() + c.local(7)); } }",
            ),
        ],
        &[],
    );
    let diagnostics = compare_diagnostics(
        "package-field-errors",
        &[
            parent,
            interface,
            (
                "p/Same.java",
                "package p; class Same extends A implements I { int read() { return x; } }",
            ),
            (
                "q/Other.java",
                "package q; public class Other extends p.A {}",
            ),
            (
                "p/Back.java",
                "package p; class Back extends q.Other { int read() { return x; } }",
            ),
        ],
        &[],
    );
    assert!(diagnostics.contains("compiler.err.ref.ambiguous"));
    assert!(diagnostics.contains("compiler.err.not.def.public.cant.access"));
}

#[test]
fn protected_fields_compete_only_through_an_accessible_qualifier() {
    let base = (
        "p/Base.java",
        "package p; public class Base { protected int x; protected static int y; protected int only; protected static final int N = 7; }",
    );
    let iface = (
        "p/I.java",
        "package p; public interface I { int x = 3; int y = 4; }",
    );
    let parent = (
        "p/Parent.java",
        "package p; public class Parent extends Base implements I {}",
    );
    common::compare_class_files(
        "protected-field-choice",
        &[
            base,
            iface,
            parent,
            (
                "demo/Main.java",
                r#"package demo;
import p.Parent;
import p.Base;
@interface Number { int value() default Parent.x; }
@Number(Parent.y)
public class Main extends Parent {
    @Number(Base.N)
    class Inner { int read(Parent p) { return switch(p.x) { case Base.N -> 1; default -> p.x + Main.this.only; }; } }
    public static void main(String[] args) {
        Main m = new Main();
        Parent p = m;
        System.out.println(Parent.x + p.x + m.new Inner().read(p));
    }
}"#,
            ),
        ],
        &[],
    );
    let errors = compare_diagnostics(
        "protected-field-ambiguity",
        &[
            base,
            iface,
            parent,
            (
                "demo/Test.java",
                r#"package demo;
import p.Parent;
class Test extends Parent {
    void f(Parent p, Test t) {
        int a = t.x, b = this.x, c = super.x;
        int d = p.y, e = p.only;
    }
    static int g() { return x; }
}"#,
            ),
        ],
        &[],
    );
    assert!(errors.contains("compiler.err.report.access: only, protected, p.Base"));
    compare_diagnostics(
        "protected-annotation-constant",
        &[
            base,
            (
                "demo/Test.java",
                "package demo; @interface Value { int value(); } @Value(p.Base.N) class Test extends p.Base {}",
            ),
        ],
        &[],
    );
}

#[test]
fn comparisons_propagate_invalid_operands_to_the_enclosing_expression() {
    compare_diagnostics(
        "comparison-error-recovery",
        &[(
            "C.java",
            r#"class C {
    void n(int i) {}
    void empty() {}
    void test() {
        n(missing < unknown);
        n(true == (missing < 1));
        n(!(missing >= 1) || (2 < unknown));
        n(missing == empty());
        n(empty() < missing);
        n("x" > 1);
        int i = missing <= 1;
        n(1 < 2);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn invalid_writes_attribute_the_target_and_rhs() {
    compare_diagnostics(
        "invalid-write-operands",
        &[(
            "Write.java",
            r#"class Write {
            int get() { return 1; }
            void varargs(Object... args) {}
            void one(int n) {}
            void f(boolean b) {
                ++(get() + 1);
                get()++;
                (get() + 1) *= missing();
                if ((get() + 1) = 2) {}
                int n = (get() = 1) + 2;
                unknown() = missing();
                varargs(get()++);
                Runnable r = () -> (get()++);
                one(get(), (b && b) += missing());
                throw new RuntimeException();
                1 = 2;
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn equality_operands_follow_javacs_comparison_kinds() {
    compare_diagnostics(
        "equality-comparison-kinds",
        &[(
            "X.java",
            r#"public class X {
  <T extends Integer> boolean t(T a, int b) { return a == b; }
  boolean m(Boolean b, Object o, int i, Integer w, long l, boolean z, String s, Character c) {
    boolean r = b == true;
    r = o == true;
    r = i != null;
    r = w == l;
    r = i == z;
    r = o == i;
    r = s == 1;
    r = c == 'a'; r = w == z;
    r = null == 3;
    r = w == null;
    return r;
  }
}"#,
        )],
        &[],
    );
}

#[test]
fn comparisons_of_generic_reads_check_their_declared_types() {
    compare_diagnostics(
        "generic-read-comparisons",
        &[(
            "M.java",
            r#"import java.util.*;
class M {
    static class Box<T> { T v; T get() { return v; } }
    enum E { A } enum G { B }
    static <T> T id(T t) { return t; }
    static boolean lists(List<String> a, List<Integer> b) { return a.get(0) == b.get(0); }
    static boolean maps(Map<String, Long> m, Integer i) { return m.get("k") != i; }
    static void f(Box<String> b, Box<Integer> i, Box<E> e, Box<int[]> ia, Box<? extends Number> w, List<String> ls, List<Integer> li, Object o, boolean q) {
        boolean r = id(b.v) == i.v;
        r = b.v == 1;
        r = b.v < i.v;
        r = b.v == (q ? i.v : i.get());
        r = id(ls) == li;
        r = e.v == G.B;
        r = ia.v == b.v;
        r = ia.v == null;
        r = w.v == b.v;
        r = w.v == i.v;
        r = w.v == 1;
        r = (b.v = "s") == i.v;
        r = i.v == (Runnable) o;
        r = b.v == (Runnable) o;
        r = b.v == switch (1) { default -> { try { yield i.v; } finally { } } };
        if (id(b.v) == i.v) {}
        while (b.v != i.v) {}
        String s = "" + (b.v == i.v);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn casts_to_primitives_unbox_then_widen() {
    compare_diagnostics(
        "primitive-cast-unboxing",
        &[(
            "X.java",
            r#"import java.io.Serializable;
public class X implements Serializable {
  static <S extends Boolean & Serializable> int test(S b) { return (int) b; }
  static <T extends Integer> long ok(T t) { return (long) t; }
  void m(Float f, Number n, Object o, Integer i, Character c) {
    int a = (int) f;
    int b = (int) n;
    int d = (int) o;
    long e = (long) i;
    int g = (int) c;
    byte h = (byte) i;
    double k = (double) c;
  }
}"#,
        )],
        &[],
    );
}

/// Compiles sources, which takes far longer than the deadline if the time doubles per level.
fn compile_before_deadline(name: &str, source: &str, flags: &[&str]) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let mut compiler = ravac()
        .args(flags)
        .arg("-d")
        .arg(&workspace.0)
        .arg(&file)
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while compiler.try_wait().unwrap().is_none() {
        if start.elapsed().as_secs() >= 120 {
            compiler.kill().unwrap();
            compiler.wait().unwrap();
            panic!("{name}: compilation is not linear in the nesting depth");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn nest(before: &str, inner: &str, after: &str) -> String {
    const DEPTH: usize = 40;
    format!("{}{inner}{}", before.repeat(DEPTH), after.repeat(DEPTH))
}

#[test]
fn nested_operands_are_typed_once() {
    let shapes = [
        ("int", "a + (", "a", ")"),
        ("int", "(", "a", ") + a"),
        ("long", "a + (", "l", ")"),
        ("double", "l * 2 + (", "1.5", ")"),
        ("int", "boxed + (", "boxed", ")"),
        ("int", "1 + (", "1", ")"),
        ("int", "FIELD + (", "FIELD", ")"),
        ("int", "FIELD + (", "a", ")"),
        ("int", "local + (", "local", ")"),
        ("int", "(", "local", ") + local"),
        ("String", "s + (", "s", ")"),
        ("String", "a + (", "s", ")"),
        ("String", "TEXT + (", "TEXT", ")"),
        ("String", "TEXT + (", "s", ")"),
        ("String", "s + (a + ", "1", ")"),
        ("boolean", "p && (", "p", ")"),
        ("boolean", "true && (", "p", ")"),
        ("boolean", "false || (", "p", ")"),
        ("boolean", "p == (a < 2 == ", "p", ")"),
        ("boolean", "!(p || ", "p", ")"),
        ("int", "a - (", "a", ")"),
        ("int", "a << (", "a", ")"),
        ("int", "-(a + ", "a", ")"),
        ("long", "(long) (a + ", "a", ")"),
        ("int", "a + (p ? a : ", "a", ")"),
        ("int", "array[a + ", "0", "]"),
        ("int", "Math.max(a, 1 + ", "a", ")"),
        ("int", "call(a + ", "a", ")"),
        ("int", "a + switch (a) { case 1 -> ", "a", "; default -> 2; }"),
        ("int", "(a += a + ", "a", ")"),
        ("int", "(a <<= 1 + ", "a", ")"),
        ("String", "(s += ", "s", ")"),
        ("String", "(s += a + ", "s", ")"),
        ("Integer", "(boxed += ", "a", ")"),
        ("int", "new int[] {a + ", "a", "}[0]"),
        (
            "Object",
            "java.util.Optional.of(s).map(y -> y + (a + ",
            "y",
            ")).get()",
        ),
    ];
    // Only the body of the lambda nests.
    let shapes: Vec<_> = shapes
        .iter()
        .map(|&(ty, before, inner, after)| {
            if let Some(call) = before.strip_suffix("y + (a + ") {
                (ty, format!("{call}{})", nest("y + (a + ", inner, ")")) + ".get()")
            } else {
                (ty, nest(before, inner, after))
            }
        })
        .collect();
    let methods: String = shapes
        .iter()
        .enumerate()
        .map(|(i, (ty, expr))| {
            format!(
                "static Object m{i}(int a, long l, Integer boxed, boolean p, String s, int[] array) {{
                    final int local = 2;
                    {ty} value = {expr};
                    return value;
                }}\n"
            )
        })
        .collect();
    let calls: String = (0..shapes.len())
        .map(|i| format!("System.out.println(m{i}(0, 2L, 3, true, \"s\", new int[] {{0}}));\n"))
        .collect();
    let source = format!(
        "package demo;
public class Main {{
    static final int FIELD = 3;
    static final String TEXT = \"t\";
    static int call(int x) {{ return x; }}
    {methods}
    public static void main(String[] args) {{
        {calls}
    }}
}}"
    );
    compile_before_deadline("nested-operands", &source, &[]);
    common::compare_program("nested-operands", &source);
}

#[test]
fn errors_in_nested_operands_are_found_in_time() {
    let shapes = [
        ("int", "a + (", "missing", ")"),
        ("int", "a + (", "o", ")"),
        ("int", "a + (", "p", ")"),
        ("String", "s + (", "call()", ")"),
        ("String", "s + (a - ", "s", ")"),
        ("int", "ZERO + (", "a / ZERO", ")"),
        ("int", "ZERO + (", "1 % (ZERO + 0)", ")"),
        ("int", "ZERO + (", "(int) ZERO", ")"),
        ("int", "ZERO + (", "p ? 1 : missing", ")"),
        ("boolean", "true && (", "a", ")"),
        ("boolean", "p && (", "o", ")"),
        ("int", "a * (", "p", ")"),
        ("byte", "1 + (", "a", ")"),
        ("String", "(s += ", "missing", ")"),
    ];
    let methods: String = shapes
        .iter()
        .enumerate()
        .map(|(i, (ty, before, inner, after))| {
            let expr = nest(before, inner, after);
            format!("void m{i}(int a, boolean p, String s, Object o) {{ {ty} value = {expr}; }}\n")
        })
        .collect();
    let source = format!(
        "class Main {{
    static final int ZERO = 0;
    static void call() {{ }}
    {methods}
}}"
    );
    compile_before_deadline("nested-errors", &source, &["-Xlint:all"]);
    compare_diagnostics(
        "nested-errors",
        &[("Main.java", &source)],
        &["-Xlint:all", "-Xmaxerrs", "1000"],
    );
}

/// The same expression has another type or constant value where its names mean something else.
#[test]
fn nested_operands_follow_the_names_in_scope() {
    common::compare_program(
        "nested-operand-scopes",
        r#"package demo;
import java.util.function.*;
public class Main {
    static final int X = 1;
    final int own = 5;
    interface Text { Object text(String y); }
    interface Number { Object number(Integer y); }
    static String pick(Text t, int unused) { return "text " + t.text("a"); }
    static String pick(Number n, String unused) { return "number " + n.number(1); }
    static Object show(byte x) { return "byte " + x; }
    static Object show(int x) { return "int " + x; }
    static <T, R> R apply(T value, Function<? super T, ? extends R> f) { return f.apply(value); }
    static String bindings(Object o) {
        return 1 + (X + (2 + "")) + (o instanceof String X && (1 + (X + (2 + X))).length() > 3)
            + (1 + (X + (2 + X)));
    }
    static int labels(int k) {
        switch (k) {
            case 1 + (X + (2 + X)): final int later = 4; return later + (later + (later + k));
            case -(X + (2 + X)): return X + (k + (X + k));
            default: return k;
        }
    }
    Object instance(boolean p) {
        Supplier<Object> s = () -> show((byte) (own + (own + (own + 1)))) + "" + (own + (own + own));
        return s.get() + "" + show(p ? (byte) 1 : own + (own + own));
    }
    public static void main(String[] args) {
        System.out.println(pick(y -> y + (y + (y + 1)), 1));
        System.out.println(pick(y -> y + (y + (y + 1)), ""));
        System.out.println(Main.<Integer, Object>apply(3, y -> y + (y + (y + 1))));
        System.out.println(Main.<String, Object>apply("3", y -> y + (y + (y + 1))));
        System.out.println(bindings("text") + labels(5) + labels(-4) + labels(0));
        System.out.println(new Main().instance(true));
        final byte small = 1;
        boolean p = args.length == 0;
        System.out.println(show(p ? small : 1 + (1 + (1 + 1))));
        System.out.println(show(p ? small : args.length + (1 + (1 + 1))));
        Object result = apply(p, q -> q && (q || (q && (!q || (q == (q != (q ^ p)))))));
        System.out.println(result);
    }
}"#,
    );
}

#[test]
fn nested_constants_in_probed_initializers_report_forward_references() {
    for (name, source) in [
        (
            "nested-forward-field",
            "class M {
    static int n;
    static int a = n + switch (n) { case 1 + (B + 1) -> 1; default -> 3; };
    static final int B = 1;
}",
        ),
        (
            "nested-forward-block",
            "class M {
    int n;
    { n = n + switch (n) { case 1 + (B + (1 + B)) -> 1; default -> 3; }; }
    final int B = 1;
}",
        ),
        (
            "nested-forward-loop",
            "class M {
    static { while (1 + (B + (1 + B)) > 1) { } }
    static final int B = 1;
}",
        ),
    ] {
        let errors = compare_diagnostics(name, &[("M.java", source)], &[]);
        assert!(errors.contains("illegal.forward.ref"), "{errors}");
    }
}

#[test]
fn null_arms_in_condition_operands_are_typed_without_a_target() {
    let output = common::compare_program(
        "null-condition-arms",
        r#"package demo;
public class Main {
    static Boolean B = true;
    static boolean t() { return true; }
    static void f(int i) {
        try {
            if (!(switch (i) { case 1 -> i > 1; default -> null; })) System.out.println("a" + i);
            if (t() && switch (i) { case 1 -> i == 1; case 2 -> null; default -> B; }) System.out.println("b" + i);
            if ((switch (i) { case 1 -> null; default -> { yield i > 2; } }) || t()) System.out.println("c" + i);
        } catch (NullPointerException e) { System.out.println("null" + i); }
    }
    public static void main(String[] args) { f(1); f(2); }
}"#,
    );
    assert_eq!(output, b"a1\nb1\nnull1\nnull2\n");
}

#[test]
fn operators_reject_null_operands_and_check_the_other_one() {
    compare_diagnostics(
        "null-logical-operands",
        &[(
            "T.java",
            r#"class T {
    static Boolean B = true;
    void a(int i) { boolean b = null || i > 1; }
    void b(int i) { boolean b = (i > 1 ? null : null) || B; }
    void c(int i) { if (null && (i > 0)) { } }
}"#,
        )],
        &[],
    );
}

#[test]
fn results_of_nested_block_lambdas_are_typed_once_per_comparison() {
    let mut body = "return 1;".to_owned();
    for i in 0..16 {
        body = format!("int k{i} = 1; return q((String s{i}) -> {{ {body} }});");
    }
    let source = format!(
        "import java.util.function.*; class Main {{
  static <X> int q(Function<String, X> f) {{ return 1; }}
  static int q(ToIntFunction<String> f) {{ return 2; }}
  int m() {{ {body} }} }}"
    );
    compile_before_deadline("nested-block-lambdas", &source, &[]);
}

#[test]
fn loops_that_leave_pattern_variables_are_numbered_once() {
    let loops: String = (0..2500).map(|i| format!("for (; !(o instanceof Long v{i}); ) {{ }}\n")).collect();
    let source = format!("class Main {{ static void m(Object o) {{ {loops}{} }} }}", "{ int k = 1; }\n".repeat(2500));
    compile_before_deadline("numbered-binding-loops", &source, &[]);
}
