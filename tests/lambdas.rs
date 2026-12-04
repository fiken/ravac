mod common;

use common::{compare_diagnostics, compare_program};

#[test]
fn lambdas_in_super_arguments_capture_the_enclosing_instance() {
    let output = compare_program(
        "lambda-super-outer",
        r#"package demo;
        import java.util.function.*;
        public class Main {
            String name = "outer";
            class Base {
                Base(Supplier<String> s) { System.out.println(s.get()); }
            }
            class Direct extends Base {
                Direct() { super(() -> name); }
            }
            class Nested extends Base {
                Nested(int n) { super(() -> ((Supplier<String>) () -> name + n).get()); }
            }
            class Locals extends Base {
                Locals(int n, String s) { super(() -> s + name + n); }
            }
            public static void main(String[] args) {
                Main m = new Main();
                m.new Direct();
                m.new Nested(2);
                m.new Locals(3, "x");
            }
        }"#,
    );
    assert_eq!(output, b"outer\nouter2\nxouter3\n");
}

#[test]
fn merged_abstract_methods_take_the_subsignature_and_specific_return() {
    let output = compare_program(
        "lambda-sam-merge",
        r#"package demo;
        import java.util.*;
        public class Main {
            interface A { Iterable m(List<String> ls); }
            interface B { Iterable<String> m(List l); }
            interface AB extends A, B {}
            interface P<T> extends java.util.function.Predicate<T> {
                boolean apply(T t);
                default boolean test(T t) { return apply(t); }
            }
            static Iterable<String> run(AB ab, List l) { return ab.m(l); }
            static <T> boolean check(P<? super T> p, T t) { return p.apply(t); }
            public static void main(String[] args) {
                AB ab = (List list) -> new ArrayList<String>(list);
                java.util.function.Predicate<String> q = s -> s.isEmpty();
                System.out.println(ab.m(List.of("a")) + " " + run(l -> List.of("b"), null)
                    + " " + check(q::test, ""));
            }
        }"#,
    );
    assert_eq!(output, b"[a] [b] true\n");
}

#[test]
fn lambdas_and_method_references_without_target_match_javac() {
    compare_diagnostics(
        "lambda-unexpected",
        &[(
            "Main.java",
            r#"class Main {
    interface SAM { int m(int a, int b); }
    void test(Object x) {}
    static boolean t() { return true; }
    void v() {}
    void run(boolean b, Main q) {
        test((int x) -> { } + (int x) -> { });
        boolean i = (int x) -> { } instanceof Object;
        (b ? "" : () -> { return null; }).toString();
        SAM s = (SAM) (true ? (a, c) -> a + c : (a, c) -> a - c);
        Object o = Main::t;
        int n = undefined + 1;
        Object c = q.missing + v();
        int d = (() -> {}) + v();
        (() -> {}).run();
    }
}
"#,
        )],
        &[],
    );
}
