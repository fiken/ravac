//! ravac's JLS 18.5.2.2 inference driver (`RAVAC_INFER=jls`) against javac.
mod common;

use common::{compare_program, with_jls_inference};

#[test]
fn functional_arguments_are_reduced_once_their_inputs_are_resolved() {
    with_jls_inference(|| {
        compare_program(
            "jls-inference-dependency-order",
            r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <T, R> R m(Function<T, R> f, Supplier<T> s) { return f.apply(s.get()); }
    static <T, U, R> R m3(BiFunction<T, U, R> f, Function<U, T> g, U u) { return f.apply(g.apply(u), u); }
    static <X> X id(X x) { return x; }
    static <X> List<X> one(X x) { return List.of(x); }
    static void take(Object o) { System.out.println(o); }
    public static void main(String[] args) {
        m(x -> x.length(), () -> "abc");
        take(m(x -> x.length(), () -> "abc").intValue());
        Integer i = id(m(x -> x.length(), () -> "abcd"));
        take(i + 1);
        var v = id(m(x -> x.length(), () -> "abcde"));
        take(v + 1);
        take(Optional.of(m(x -> x.length(), () -> "ab")).get());
        var r = one(m3((t, u) -> t.length() + u, u -> "x".repeat(u), 3));
        take(r.get(0) + 1);
    }
}
"#,
        );
    });
}

#[test]
fn nested_calls_choose_the_most_specific_overload_without_their_target() {
    with_jls_inference(|| {
        compare_program(
            "jls-inference-nested-overload",
            r#"package demo;
import java.util.*;
public class Main {
    static <T> List<T> ov(T a, Object b) { return new ArrayList<>(); }
    static <T> List<T> ov(T a, String b) { return new LinkedList<>(); }
    static <X> void same(List<X> a, List<X> b) { System.out.println(a.getClass().getSimpleName() + b); }
    public static void main(String[] args) {
        same(ov("a", "b"), new ArrayList<CharSequence>());
        same(ov("a", 1), new ArrayList<CharSequence>());
    }
}
"#,
        );
    });
}

#[test]
fn block_lambda_results_are_reduced_in_their_scope() {
    with_jls_inference(|| {
        compare_program(
            "jls-inference-block-lambda-results",
            r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <T, R> R ap(T t, Function<T, R> f) { return f.apply(t); }
    public static void main(String[] args) {
        var l = ap(1, i -> { int k = i; return Collections.emptyList(); });
        List<Object> lo = l;
        System.out.println(lo);
        var m = ap("a", s -> { if (s.isEmpty()) return List.of(s); String t = s + s; return List.of(t); });
        System.out.println(m.get(0).length());
    }
}
"#,
        );
    });
}

#[test]
fn switch_arguments_constrain_the_parameter_with_each_result() {
    with_jls_inference(|| {
        compare_program(
            "jls-inference-switch-arguments",
            r#"package demo;
public class Main {
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        for (int k = 0; k < 2; k++) {
            Object o = id(switch (k) { case 0 -> 1; default -> 2L; });
            System.out.println(o + " " + o.getClass().getSimpleName());
        }
    }
}
"#,
        );
    });
}
