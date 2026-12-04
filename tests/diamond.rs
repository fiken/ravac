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

#[test]
fn anonymous_diamond_with_wildcard_target_infers_from_arguments() {
    let output = compare_program(
        "diamond-anonymous-arguments",
        r#"package demo;
        public class Main<X> {
            X x;
            Main(X x) { this.x = x; }
            <Z> Main(X x, Z z) { this.x = x; }
            public static void main(String[] args) {
                Main<?> a = new Main<>(1) { };
                Main<? extends Number> b = new Main<>(2L, "") { };
                Main<? super Integer> c = new Main<>(3) { };
                for (Main<?> m : java.util.List.of(a, b, c)) {
                    System.out.println(m.getClass().getGenericSuperclass() + " " + m.x);
                }
            }
        }"#,
    );
    assert_eq!(
        output,
        b"demo.Main<java.lang.Integer> 1\ndemo.Main<java.lang.Long> 2\ndemo.Main<java.lang.Integer> 3\n"
    );
}

#[test]
fn anonymous_diamond_argument_has_its_inferred_superclass_type() {
    compare_diagnostics(
        "diamond-anonymous-argument-type",
        &[(
            "demo/Main.java",
            r#"package demo;
            import java.util.*;
            abstract class Main<T> {
                abstract void m();
                void test() {
                    Collections.singletonList(new Main<>() { void m() { } }).get(0).m();
                    Collections.singletonList(new Main<>() { void m() { } private void n() { } }).get(0).n();
                    String s = Collections.singletonList(new Main<>() { void m() { } }).get(0);
                }
            }"#,
        )],
        &[],
    );
}
