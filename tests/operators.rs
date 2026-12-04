mod common;

use common::{Workspace, compare_diagnostics, jdk, ravac, success};
use std::fs;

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
