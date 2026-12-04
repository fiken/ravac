mod common;

use common::*;

#[test]
fn uninferable_var_locals_match_javac() {
    let src = r#"import java.util.function.*;
        class Main {
            int m(int t) { return t; }
            void use(String s) {}
            void t(boolean c) {
                var a;
                var b = null;
                var f = () -> {};
                var r = String::length;
                var k = { 1, 2 };
                var v = use("x");
                var x = c ? x : x;
                var d = d = 1;
                a.length(); b.foo(); f.run(); r.apply("s"); k.length(); v.x(); x.y(); d.z();
                int i = m(a); use(b);
                Function<Integer, Integer> a2 = a -> a;
                var y = (Function<Integer, Integer>) (Integer y) -> y;
                var g = new Object() { int g = 42; int h() { return g; } };
                var b2 = a;
                var b3 = c ? a.foo() : null;
                var s = s.toString();
                Runnable run = () -> a.length();
            }
        }
    "#;
    compare_diagnostics("lvti-errors", &[("Main.java", src)], &[]);
}

#[test]
fn restricted_type_names_match_javac() {
    let src = r#"import java.util.*;
        class Main<var, yield> {
            class record {}
            interface permits {}
            var f;
            List<? extends var> l;
            var[] m(Object o) {
                var a = 1, b = 2;
                var c[] = null;
                var[] d = null;
                for (var i = 0, j = 1; ;) {}
                Object q = (var) o;
                if (o instanceof var v) {}
                try { } catch (var e) { }
                return null;
            }
        }
    "#;
    compare_diagnostics("restricted-types", &[("Main.java", src)], &[]);
}

#[test]
fn var_type_before_java_10_warns_at_local_names() {
    let src = r#"class Main<var extends AutoCloseable> {
            var field;
            void m(var r) throws Exception {
                final var x = r;
                var y[] = null;
                try (var z = r) {}
            }
        }
    "#;
    compare_diagnostics("var-before-10", &[("Main.java", src)], &["--release", "9"]);
}

#[test]
fn mixed_lambda_parameters_match_javac() {
    let src = r#"import java.util.function.*;
        class Main {
            IntBinaryOperator f1 = (x, var y) -> x + y;
            IntBinaryOperator f2 = (var x, y) -> x + y;
            IntBinaryOperator f3 = (int x, var y) -> x + y;
            IntBinaryOperator f4 = (int x, y) -> x + y;
            BiFunction<String[], String, String> f5 = (var s1[], var s2) -> s2;
            IntBinaryOperator ok = (var x, var y) -> x + y;
        }
    "#;
    compare_diagnostics("lambda-var", &[("Main.java", src)], &[]);
}

#[test]
fn var_locals_run_like_javac() {
    compare_program(
        "lvti-run",
        r#"package demo;
        import java.util.function.*;
        public class Main {
            public static void main(String[] args) {
                var supplier = new Supplier<>() {
                    public Object get() { return "anonym"; }
                };
                var list = new java.util.ArrayList<String>();
                list.add("a");
                for (var s : list) System.out.println(s);
                BinaryOperator<Integer> add = (var x, var y) -> x + y;
                System.out.println(supplier.get() + " " + add.apply(2, 3));
            }
        }
    "#,
    );
}
