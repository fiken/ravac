mod common;

use common::{compare_diagnostics, compare_program};

#[test]
fn local_inner_constructors_accept_receivers() {
    let output = compare_program(
        "local-receiver",
        r#"package demo;
        public class Main {
            void run() {
                class Inner {
                    Inner(Main Main.this) {}
                    public String toString() { return "inner"; }
                }
                System.out.println(new Inner());
            }
            public static void main(String[] args) { new Main().run(); }
        }"#,
    );
    assert_eq!(String::from_utf8(output).unwrap(), "inner\n");
}

#[test]
fn malformed_receivers_are_reported_like_javac() {
    for (name, source) in [
        (
            "Final.java",
            "class Final { void m() { class Inner { Inner(final Final Final.this) {} } } }",
        ),
        (
            "Wrong.java",
            "class Wrong { Wrong w; void f(Wrong w.w) {} }",
        ),
        (
            "Late.java",
            "class Late { void a(int x, Late Late.this) {} void b(int x, Late this, int y) {} }",
        ),
        (
            "Array.java",
            "class Array { void f(Array a.b[]) {} void g(int x, int this[]) {} }",
        ),
        (
            "Varargs.java",
            "class Varargs { void f(Varargs... a.b) {} }",
        ),
    ] {
        compare_diagnostics("malformed-receivers", &[(name, source)], &[]);
    }
}

#[test]
fn qualified_lambda_parameters_recover_at_the_next_parameter() {
    let source = r#"class Unit {
    enum Kind { VALUE }
    interface F { void run(Kind k); }
    Runnable r = (Missing Outer.Inner.this) -> {};
    F missing = (Kind.VALUE) -> {};
}"#;
    for flags in [&[][..], &["-XDshould-stop.at=FLOW"][..]] {
        compare_diagnostics(
            "qualified-lambda-parameters",
            &[("Unit.java", source)],
            flags,
        );
    }
    compare_diagnostics(
        "mixed-qualified-lambda-parameter",
        &[(
            "Unit.java",
            "class Unit { Runnable r = (String x, java.lang.String) -> {}; }",
        )],
        &[],
    );
}

#[test]
fn mismatched_receivers_are_reported_like_javac() {
    compare_diagnostics(
        "mismatched-receivers",
        &[(
            "A.java",
            r#"class A<T> {
                @interface X {}
                void m1(A.B this) {}
                void m2(java.util.List<String> this) {}
                void m3(A<String> this) {}
                void m4(@X A.B this) {}
                void m5(A this) {}
                <T> void m6(A<T> this) {}
                class B {
                    void n2(B A.this) {}
                    B(A<T> B.this) {}
                    B(A<T> A.this, int x) {}
                    B(B A.this, long x) {}
                }
                static class S { S(A A.this) {} }
                A(A A.this) {}
            }"#,
        )],
        &[],
    );
}

#[test]
fn local_records_have_no_enclosing_receiver() {
    compare_diagnostics(
        "local-record-receiver",
        &[(
            "L.java",
            "class L { void m() { record R(int x) { R(L L.this, int x) { this.x = x; } } } }",
        )],
        &[],
    );
}

#[test]
fn unresolved_receiver_types_are_not_compared() {
    compare_diagnostics(
        "missing-receiver",
        &[(
            "M.java",
            "class M { void m(Missing this) {} void n(Object this) {} }",
        )],
        &[],
    );
}
