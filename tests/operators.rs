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
