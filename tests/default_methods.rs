mod common;

use common::*;

#[test]
fn illegal_interface_super_and_static_calls_report_like_javac() {
    for body in [
        "interface I { default void m() {} }
         interface J extends I { default void m() {} }
         interface K extends I {}
         static class C implements J, K { void f() { K.super.m(); } }",
        "interface I { default void m() {} }
         interface J extends I { default void m() {} }
         static class C implements I, J { void f() { I.super.m(); } }",
        "interface I { default void m() {} }
         interface J extends I { default void m() {} }
         interface K extends I {}
         static abstract class A implements J {}
         static class C extends A implements K { Runnable r() { return K.super::m; } }",
        "interface I { static void s() {} }
         void f(I i) { I.s(); i.s(); }",
    ] {
        compare_diagnostics(
            "default-super",
            &[("Bad.java", &format!("class Bad {{ {body} }}"))],
            &[],
        );
    }
}
