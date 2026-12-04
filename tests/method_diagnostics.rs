mod common;

use common::compare_diagnostics;

const CALLS: &str = r#"class Calls {
    void one(String s) {}
    void two(int i) {}
    void two(int i, int j) {}
    void three(int i) {}
    void three(String s) {}

    void m(boolean b, Integer x) {
        one(1);
        two("");
        three(1.0);
        new Calls().one(1L);
        one(b ? 1 : 2);
        one(b ? "" : x);
        one(b ? x
                : "");
        one(b ? 1 : null);
    }
}
"#;

const POSITIONS: &str = r#"class Positions {
    static class D { String f; }
    void n(int i) {}
    <T> void n(T a, T b) {}
    void m(Runnable r) {}
    void m2(int a, String b) {}
    void s(String s) {}
    Positions(String s) {}
    Positions(int i) { this("a", 1); }
    Positions() { this(1L); }
    void t(boolean b, int a, D d, boolean c) {
        n("a");
        m(() -> 1);
        m2(1, (2));
        s(b ? a + 1 : "x");
        s(b ? "x" : d.f.length());
        s(b ? (c ? "" : a) : "y");
    }
}
class Sub extends Positions {
    Sub(int x) { super(x == 1 ? "" : 2L); }
}
"#;

#[test]
fn compact_method_diagnostics_point_at_the_argument() {
    compare_diagnostics(
        "compact_calls",
        &[("Calls.java", CALLS), ("Positions.java", POSITIONS)],
        &["-Xdiags:compact"],
    );
}

#[test]
fn raw_method_diagnostics_are_verbose_by_default() {
    for flags in [&[][..], &["-Xdiags:verbose"]] {
        compare_diagnostics("verbose_calls", &[("Calls.java", CALLS)], flags);
    }
}

#[test]
fn compact_constructor_diagnostics_point_at_the_argument() {
    compare_diagnostics(
        "compact_constructors",
        &[(
            "New.java",
            "class New {\n    New(String s) {}\n    New(int a, int b) {}\n    Object o = new New(1);\n}\n",
        )],
        &["-Xdiags:compact"],
    );
}
