mod common;

use common::{compare_diagnostics, compare_program};

#[test]
fn anonymous_diamond_with_unbounded_wildcard_target_infers_the_bound() {
    let output = compare_program(
        "diamond-anonymous-wildcard",
        r#"package demo;
        import java.util.*;
        public class Main {
            static class Box<E> { E get() { return null; } }
            static class Num<N extends Number> { N n; }
            static class Pair<A, L extends List<A>> { }
            interface Op<A> { <B> A apply(java.util.function.IntFunction<B> f); }
            static <A> Op<A> lift(java.util.function.IntFunction<Op<A>> f) { return f.apply(7); }
            static <A> Op<A> op() {
                return lift((int arg) -> new Op<>() {
                    public <B> A apply(java.util.function.IntFunction<B> f) { return null; }
                });
            }
            public static void main(String[] args) {
                Box<?> b = new Box<>() { };
                Num<?> n = new Num<>() { };
                Pair<String, ?> p = new Pair<>() { };
                List<?> l = new ArrayList<>() { };
                System.out.println(b.getClass().getGenericSuperclass() + " "
                    + n.getClass().getGenericSuperclass() + " " + l.isEmpty() + " "
                    + p.getClass().getGenericSuperclass() + " " + (op() != null));
            }
        }"#,
    );
    assert_eq!(
        output,
        b"demo.Main$Box<java.lang.Object> demo.Main$Num<java.lang.Number> true \
          demo.Main$Pair<java.lang.String, java.util.List<java.lang.String>> true\n"
    );
}

#[test]
fn invalid_diamonds_match_javac() {
    compare_diagnostics(
        "diamond-invalid",
        &[(
            "Main.java",
            r#"class Main {
    static class Foo<E extends B<E>> {}
    static class B<V> {}
    static class F<E extends Number & Runnable> {}
    void m() {
        String s = new String<>("x");
        Foo<?> f = new Foo<>() {};
        F<?> g = new F<>() {};
        Object o = new Foo<>() {};
    }
}
"#,
        )],
        &[],
    );
}
