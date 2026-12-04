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
