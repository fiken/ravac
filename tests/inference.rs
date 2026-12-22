mod common;

use common::{Workspace, compare_class_files, compare_diagnostics, compare_program, execute, ravac, success};

#[test]
fn nested_factory_bounds_retain_key_and_element_types() {
    let source = r#"package demo;
import java.util.List;
import java.util.Map;
public class Main {
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "string"; }
    public static void main(String[] args) {
        var nested = Map.of(0, Map.of(1, Map.of(2, Map.of(3, Map.of(4, "ok")))));
        var lists = List.of(List.of(List.of(List.of(List.of(List.of(List.of(List.of("ok"))))))));
        System.out.println(pick(nested.get(0).get(1).get(2).get(3).get(4)));
        System.out.println(pick(lists.get(0).get(0).get(0).get(0).get(0).get(0).get(0).get(0)));
    }
}"#;
    let output = compare_program("nested-factory-bounds", source);
    assert_eq!(output, b"string\nstring\n");
}

#[test]
fn a_fresh_sibling_keeps_callback_parameter_bounds_through_conditionals() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Function<V,U> f) { return null; }
    static <T,U extends T,V extends U,W> V repeat(T t, T t2, Function<V,U> f) { return null; }
    static String pick(Object value) { return "object"; }
    static String pick(Double value) { return "specific"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(call(num(), any(), x -> flag ? x : null)));
        System.out.println(pick(id(call(num(), any(), x -> flag ? x : null))));
        System.out.println(pick(flag ? call(num(), any(), x -> flag ? x : null) : null));
        System.out.println(pick(flag ? repeat(num(), any(), x -> flag ? x : null) : null));
    }
}"#;
    assert_eq!(compare_program("fresh-conditional-parameter", source), b"object\nobject\nobject\nobject\n");

    let bad = r#"import java.util.function.Function;
class Guard {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U,W> V repeat(T t, T t2, Function<V,U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "specific"; }
    static <T,U extends T,V extends U,W,Z> V many(T t, U u, Function<V,U> f) { return null; }
    static boolean acceptsNum(Number x) { return true; }
    static String condition(boolean flag) {
        return pick(flag ? many(num(), any(), x -> acceptsNum(x) ? x : null) : null);
    }
    static String test(boolean flag) {
        return pick(id(repeat(num(), any(), x -> flag ? x : null)));
    }
}"#;
    let w = Workspace::new("fresh-repeated-parent");
    std::fs::write(w.0.join("Guard.java"), bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Guard.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        for (line, method) in [(12, "acceptsNum"), (15, "pick")] {
            assert!(errors.lines().any(|msg| msg.starts_with(&format!("Guard.java:{line}:"))
                && msg.contains(&format!("kindname.method, {method},"))), "{errors}");
        }
    }
}

#[test]
fn a_fresh_forwarded_subtype_in_a_callback_uses_the_joint_object_target() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <X,Y extends X> Y low(X x) { return null; }
    static String pick(Object value) { return "object"; }
    static String pick(String value) { return "specific"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(link(str(), null, x -> flag ? low("s") : null)));
    }
}"#;
    assert_eq!(compare_program("callback-forwarded-subtype", source), b"object\n");
}

#[test]
fn identity_preserves_fresh_sibling_bounds_with_an_unused_variable() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U,W> V call(T a, U b, Function<V,U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Double x) { return "specific"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(id(call(num(), any(), x -> flag ? sup() : null))));
    }
}"#;
    assert_eq!(compare_program("identity-fresh-sibling", source), b"object\n");

    let bad = r#"import java.util.function.Function;
class Guard {
    static <T,U extends T,V extends U,W> V call(T t, U u, Function<V,U> f) { return null; }
    static <X extends Comparable<? super X>> X a() { return null; }
    static <X> X id(X x) { return x; }
    static String pick(Object x) { return "object"; }
    static String pick(int[] x) { return "array"; }
    static String test() { return pick(id(call(a(), null, x -> a()))); }
}"#;
    let w = Workspace::new("identity-null-sibling");
    std::fs::write(w.0.join("Guard.java"), bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).arg("Guard.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn a_free_fourth_variable_preserves_the_direct_callback_overload() {
    let source = r#"package demo;
import java.util.List;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X> X any() { return null; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Function<V,U> f) { return null; }
    static String pick(Object value) { return "object"; }
    static String pick(Runnable value) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(call(num(), any(), x -> fwd(list()))));
    }
}"#;
    assert_eq!(compare_program("direct-free-fourth-variable", source), b"object\n");

    let bad = r#"import java.util.function.Function;
class Guard {
    static <T,U extends T,V extends U,W> V many(T t, U u, Function<V,U> fn) { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static boolean onlyN(Number x) { return true; }
    static String pick(Throwable a) { return "specific"; }
    static String pick(Object a) { return "object"; }
    static String test() {
        return pick(many(num(), any(), x -> { if (onlyN(x)) return id(null); return null; }));
    }
}"#;
    let w = Workspace::new("extra-parameter-guard");
    std::fs::write(w.0.join("Guard.java"), bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Guard.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("kindname.method, onlyN") && errors.contains("1 error"), "{errors}");
    }
}

#[test]
fn unbounded_fallback_competes_with_fixed_reference_types_in_a_branch() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V nested(T t, U u, Function<V,U> fn) { return null; }
    static <A> String select(A x) { return "generic"; }
    static String select(Enum<?> x) { return "specific"; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U> V call(T t, T u, Function<V,U> fn) { return null; }
    static <A> String pick(A x) { return "generic"; }
    static String pick(Runnable a) { return "specific"; }
    static <A> String read(A x) { return "generic"; }
    static String read(Comparable<?> a) { return "specific"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(flag ? call(val(), any(), x -> any()) : null));
        System.out.println(read(switch (args.length) { case 0 -> call(val(), null, x -> null); default -> null; }));
        // A forwarded call inside a switch can contribute another bound.
        System.out.println(select(flag ? nested(text(), any(), x -> switch (args.length) {
            case 0 -> id(low(1));
            default -> null;
        }) : null));
    }
}"#;
    assert_eq!(compare_program("fixed-branch-fallback", source), b"generic\ngeneric\ngeneric\n");
}

#[test]
fn nested_array_overload_keeps_an_unbounded_generic_fallback() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X id(X x) { return x; }
    static <X> X any() { return null; }
    static <X> X arr(X... xs) { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Function<V,U> fn) { fn.apply(null); return null; }
    static <A> String pick(A o) { return "base"; }
    static String pick(String[] t) { return "array"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(flag ? call(num(), any(), x -> arr()) : null));
        System.out.println(pick(switch (args.length) { case 0 -> call(num(), null, x -> id(x)); default -> null; }));
    }
}"#;
    assert_eq!(compare_program("generic-array-branch", source), b"base\nbase\n");
    let invalid = r#"import java.util.function.Function;
class Invalid {
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,W,V extends U> V extra(T t, U u, Function<U,V> f) { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<V,U> f) { return null; }
    static <A> String pick(A x) { return "generic"; }
    static String pick(String[] x) { return "array"; }
    static void only(Number n) {}
    void test(boolean flag) {
        pick(flag ? extra(val(), null, x -> null) : null);
        pick(switch (flag ? 0 : 1) {
            case 0 -> call(num(), any(), x -> { if (flag) only(x); return any(); });
            default -> null;
        });
    }
}"#;
    let w = Workspace::new("generic-array-extra-bounds");
    std::fs::write(w.0.join("Invalid.java"), invalid).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Invalid.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("Invalid.java:12:") && errors.contains("2 errors"), "{errors}");
    }
}

#[test]
fn linked_callback_returns_use_the_erasure_of_the_fresh_result() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X> X array(X... xs) { System.out.println(xs.getClass().getName()); return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T a, U b, Function<U,V> fn) { fn.apply(null); return null; }
    static <T,U extends T,V extends U> V direct(T a, Function<U,V> fn) { return fn.apply(null); }
    static <T,U extends T,V extends U> V reverse(T a, Function<V,U> fn) { fn.apply(null); return null; }
    public static void main(String[] args) {
        Object result = call(value(), null, x -> array());
        call(value(), null, x -> id(array()));
        direct(value(), x -> array());
        reverse(value(), x -> array());
        boolean flag = args.length == 0;
        call(value(), null, x -> flag ? array() : null);
    }
}"#;
    assert_eq!(compare_program("fresh-linked-result", source), "[Ljava.lang.Object;\n".repeat(5).as_bytes());
}

#[test]
fn conditional_callback_results_keep_the_object_overload_beside_an_array() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X id(X x) { return x; }
    static <X> X any() { return null; }
    static <X> X arr(X... xs) { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Function<V,U> fn) { fn.apply(null); return null; }
    static String pick(Object o) { return "base"; }
    static String pick(String[] t) { return "array"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(flag ? call(num(), any(), x -> arr()) : null));
        System.out.println(pick(id(call(num(), null, x -> flag ? arr() : null))));
        System.out.println(pick(id(call(num(), any(), x -> { if (x == null) return arr(); return null; }))));
        System.out.println(pick(flag ? call(num(), any(), x -> x) : null));
        System.out.println(pick(flag ? call(num(), any(), x -> id(x)) : null));
        System.out.println(pick(flag ? call(num(), any(), x -> null) : null));
        System.out.println(pick(flag ? call(num(), any(), x -> id(null)) : null));
    }
}"#;
    assert_eq!(compare_program("conditional-callback-array", source), "base\n".repeat(7).as_bytes());

    // The additional statement uses the callback parameter as a Number.
    let bad = r#"import java.util.function.Function;
class Bad {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends Runnable> X job(X... xs) { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Function<V,U> fn) { return null; }
    static void only(Number x) {}
    static void pick(Object o) {}
    static void pick(String[] t) {}
    void test(boolean flag) {
        pick(id(call(num(), null, x -> { if (flag) only(x); return job(); })));
    }
}"#;
    let w = Workspace::new("callback-parameter-use");
    std::fs::write(w.0.join("Bad.java"), bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Bad.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("Bad.java:11:") && errors.contains("1 error"), "{errors}");
    }
}

#[test]
fn empty_varargs_callback_preserves_fresh_bounds_during_overload_resolution() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    interface Self<S> {}
    static <X extends Comparable<X> & Runnable> X up() { return null; }
    static <X> X any() { return null; }
    static <X> X value(X... xs) { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Function<V,U> f) { f.apply(null); return null; }
    static String pick(Self<?> x) { return "specific"; }
    static String pick(Object x) { return "base"; }
    public static void main(String[] args) {
        System.out.println(pick(call(up(), any(), x -> { return value(); })));
        System.out.println(pick(call(up(), any(), x -> value())));
    }
}"#;
    assert_eq!(compare_program("callback-array-selection", source), b"base\nbase\n");
}

#[test]
fn unused_callback_variables_preserve_the_fresh_varargs_component() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X input() { return null; }
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X values(X... xs) { System.out.println(xs.getClass()); return null; }
    static <T,U extends T,V extends U> V three(T a, U b, Function<V,U> f) { f.apply(null); return null; }
    static <T,U extends T,V extends U,W> V call(T a, U b, Function<V,U> f) { f.apply(null); return null; }
    static <T,U extends T,V extends U,W,Z> V repeat(T a, T b, Function<V,U> f) { f.apply(null); return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Double d) { return "double"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(call(num(), any(), x -> flag ? values() : null)));
        System.out.println(pick(repeat(num(), any(), x -> values())));
        Main.<String,String,String>three(input(), null, x -> values());
        Main.<String,String,String,Void>call(input(), null, x -> values());
    }
}"#;
    let output = compare_program("fresh-array-extra-variables", source);
    assert_eq!(output, concat!(
        "class [Ljava.lang.Object;\nobject\nclass [Ljava.lang.Object;\nobject\n",
        "class [Ljava.lang.String;\nclass [Ljava.lang.String;\n",
    ).as_bytes());
}

#[test]
fn a_single_recursive_argument_keeps_the_fresh_callback_varargs_array() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X> X any() { return null; }
    static <X> X first(X... xs) {
        System.out.println(xs.getClass().getName()); return xs[0];
    }
    static <T,U extends T,V extends U,W> V call(T a, U b, Function<V,U> f) {
        f.apply(null); return null;
    }
    static String pick(Object o) { return "object"; }
    static String pick(Runnable r) { return "runnable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(flag ? call(value(), any(), x -> flag ? first(value()) : null) : null));
        Main.<String,String,String,Void>call(value(), null, x -> first(value()));
        first(Main.<String>value());
    }
}"#;
    assert_eq!(compare_program("recursive-varargs-element", source),
        b"[Ljava.lang.Object;\nobject\n[Ljava.lang.String;\n[Ljava.lang.String;\n");
}

#[test]
fn lifted_varargs_result_in_callback_uses_the_joint_target() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    interface Self<X> {}
    static class Child implements Self<Child> {}
    static <X extends Comparable<X>> X val() { return null; }
    static <X> X id(X x) { return x; }
    static <X> X any() { return null; }
    static <X extends Self<X>> X values(X... xs) {
        System.out.println(xs.getClass().getName()); return null;
    }
    static <T,U extends T,V extends U,W> V call(T a, U b, Function<V,U> f) {
        f.apply(null); return null;
    }
    static String pick(Object o) { return "object"; }
    static String pick(Child c) { return "child"; }
    public static void main(String[] args) {
        System.out.println(pick(call(Main.val(), any(), x -> { return id(values()); })));
        System.out.println(pick(call(val(), any(), x -> id(values()))));
    }
}"#;
    assert_eq!(compare_program("lifted-identity-varargs", source),
        b"[Ljava.lang.Object;\nobject\n[Ljava.lang.Object;\nobject\n");
}

#[test]
fn independent_recursive_callback_keeps_the_enclosing_identity_target() {
    let source = r#"package demo;
public class Main {
    interface Self<X> {}
    interface Job<X> extends Runnable {}
    interface Op<A,B> { B apply(A a); }
    static <X extends Self<X>> X self() { return null; }
    static <X extends Job<X> & Self<X>, Y extends X> X job() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U,W> V call(T t,U u,Op<? super V,U> fn) {
        fn.apply(null);
        return null;
    }
    static <X> X wrap(X x) { return x; }
    static Integer id(int[] a) { throw new AssertionError(); }
    static <X> X id(X a) { System.out.print("g"); return a; }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    public static void main(String[] args) {
        System.out.println(pick(id(call(self(), any(), x -> id(job())))));
        boolean skip = args.length > 0;
        System.out.println(pick(id(call(self(), any(), x -> {
            if (skip) return null;
            return id(job());
        }))));
    }
}"#;
    assert_eq!(compare_program("independent-callback-target", source), b"ggrunnable\nggrunnable\n");

    let w = Workspace::new("nested-callback-target");
    let file = w.0.join("Main.java");
    let direct = "call(self(), any(), x -> id(job()))";
    let wrapped = format!("id({direct})");
    let variants = source.replace(&wrapped, direct);
    assert_eq!(compare_program("direct-callback-target", &variants), b"gobject\nggrunnable\n");
    let forwarded = source.replace(&wrapped, &format!("wrap({direct})"));
    assert_eq!(compare_program("forwarded-callback-target", &forwarded), b"grunnable\nggrunnable\n");

    let fixed = variants.replace("static String pick(Object x) { return \"object\"; }", "");
    for invalid in [
        fixed,
        source.replace(&wrapped, &format!("wrap({wrapped})")),
        source.replace(&wrapped, &format!("id({wrapped})")),
    ] {
        let line = invalid.lines().position(|s| s.contains(direct)).unwrap() + 1;
        std::fs::write(&file, invalid).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(errors.contains(&format!("Main.java:{line}:")), "{errors}");
        }
    }
}

#[test]
fn generic_fallback_with_independent_result_keeps_the_callback_bounds() {
    let source = r#"package demo;
class Parent {
    static <X,Y> Y use(X x) { System.out.print("generic "); return null; }
}
public class Main extends Parent {
    interface Op<A,B> { B apply(A arg); }
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Op<? super V,U> f) { return null; }
    static String use(String[] a) { return "array"; }
    static String use(CharSequence a) { return "sequence"; }
    public static void main(String[] args) {
        String result = use(call(job(), any(), x -> x));
        System.out.println(result);
        System.out.println(use(new String[0]));
        System.out.println(use("text"));
    }
}"#;
    assert_eq!(compare_program("free-result-fallback", source), b"generic null\narray\nsequence\n");
    let single = source
        .replace("    static String use(CharSequence a) { return \"sequence\"; }", "")
        .replace("        System.out.println(use(\"text\"));", "");
    assert_eq!(compare_program("free-result-array", &single), b"generic null\narray\n");
}

#[test]
fn generic_fallback_preserves_recursive_result_bounds() {
    let source = r#"package demo;
class Parent {
    static <X,Y> Y use(X x) { System.out.print("generic "); return null; }
}
public class Main extends Parent {
    interface Op<A,B> { B apply(A arg); }
    static <X extends Comparable<? super X>> X job() { return null; }
    static <X extends Comparable<X>,Y extends X> X d1() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Op<? super V,? extends U> f) { return null; }
    static Object use(String a) { return "fixed"; }
    public static void main(String[] args) {
        Object result = use(call(job(), any(), x -> d1()));
        System.out.println(result);
    }
}"#;
    assert_eq!(compare_program("free-result-recursive", source), b"generic null\n");
}

#[test]
fn generic_fallback_with_conditional_varargs_result() {
    let source = r#"package demo;
class Parent {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Parent {
    interface Self<X> {}
    interface Op<A,B> { B apply(A arg); }
    static <X extends Self<X>> X self() { return null; }
    static <X> X any() { return null; }
    static <X extends Comparable<? super X> & java.io.Serializable,Y extends X> X more() { return null; }
    static <A> A take(A... args) { return args[0]; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Op<V,U> f) { return null; }
    static String use(Runnable a) { return "runnable"; }
    static String use(java.io.Serializable a) { return "serializable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        String result = use(call(self(), any(), x -> flag ? take(more()) : null));
        System.out.println(result);
    }
}"#;
    assert_eq!(compare_program("free-result-conditional", source), b"null\n");
    let inline = source.replace("flag ?", "args.length == 0 ?");
    assert_eq!(compare_program("free-result-inline", &inline), b"null\n");
    let combined = source.replace("flag ?", "x == null || (!flag && args.length > 0) ?");
    assert_eq!(compare_program("free-result-combined", &combined), b"null\n");
}

#[test]
fn a_null_sibling_does_not_fix_the_return_of_a_direct_callback() {
    let source = r#"package demo;
public class Main {
    interface Op<A,B> { B apply(A x); }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U,W> V call(T a, U b, Op<V,U> op) {
        System.out.println(op.apply(null)); return null;
    }
    static String use(Integer a) { return "integer"; }
    static String use(Object a) { return "object"; }
    public static void main(String[] args) {
        System.out.println(use(call(any(), null, x -> "text")));
        Runnable r = call(null, null, x -> 1);
    }
}"#;
    assert_eq!(compare_program("direct-null-callback", source), b"text\ninteger\n1\n");
}

#[test]
fn unconstrained_callback_result_does_not_narrow_its_input() {
    let source = r#"package demo;
public class Main {
    interface Op<A,B> { B apply(A a); }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends Comparable<X>,Y extends X> X value() { return null; }
    static <A> A take(A... a) { return a[0]; }
    static <T,U extends T,V extends U> V call(T t, T u, Op<V,U> f) {
        System.out.println(f.apply(null)); return null;
    }
    static <T,U extends T,V extends U,W> V repeat(T t, T u, Op<V,U> f) {
        f.apply(null); return null;
    }
    static void accept(Object o) { System.out.println("object"); }
    static String show(Object o) { return "object"; }
    static String show(Runnable r) { return "runnable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        Runnable r = id(call(any(), null, x -> flag ? "value" : null));
        int[] a = id(call(any(), any(), x -> "array"));
        accept(id(repeat(any(), null, x -> take(value()))));
        Runnable b = id(call(any(), null, x -> show(x)));
    }
}"#;
    assert_eq!(compare_program("open-callback-result", source), b"value\narray\nobject\nrunnable\n");
}

#[test]
fn unconstrained_callback_inputs_allow_a_conditional_result_with_an_array_target() {
    let source = r#"package demo;
public class Main {
    interface Op<A,B> { B apply(A arg); }
    interface Self<X> {}
    static <X extends Self<X>> X self() { return null; }
    static <X> X any() { return null; }
    static <X extends Comparable<? super X> & java.io.Serializable,Y extends X> X more() { return null; }
    static <A> A take(A... a) { return a[0]; }
    static <T,U extends T,V extends U,W> V one(T t, U u, Op<V,U> f) { f.apply(null); return null; }
    static <T,U extends T,V extends U,W> V two(T t, T u, Op<V,U> f) { f.apply(null); return null; }
    static Object[][] id(Object[][] a) { return a; }
    static <X> X id(X a) { return a; }
    static String pick(Object o) { return "object"; }
    static String pick(Runnable r) { return "runnable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        int[] a = one(any(), any(), x -> flag ? take(more()) : null);
        System.out.println(a == null);
        System.out.println(pick(id(one(self(), any(), x -> take(more())))));
        System.out.println(pick(id(two(any(), any(), x -> flag ? take(more()) : null))));
    }
}"#;
    assert_eq!(compare_program("array-conditional-callback", source), b"true\nrunnable\nobject\n");
}

#[test]
fn array_target_leaves_the_parent_callback_result_open() {
    let source = r#"package demo;
public class Main {
    interface Op<A,B> { B apply(A a); }
    interface Job<T> extends Runnable {}
    static <X extends Job<X>> X job() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X> X first(X a, X b) { return a; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Op<V,U> fn) {
        fn.apply(null);
        return null;
    }
    static Integer mix(int[] a) { System.out.print("a"); return null; }
    static <X> X mix(X a) { System.out.print("g"); return a; }
    static <X> X[] arr(X... xs) { System.out.println(xs.getClass().getName()); return xs; }
    static void ints(int[] value) { System.out.println("ints"); }
    static void ints(Object value) { throw new AssertionError(); }
    static void use(String[] value) { System.out.println("strings"); }
    static void use(Object value) { throw new AssertionError(); }
    static String pick(Object value) { return "object"; }
    static String pick(Number value) { return "number"; }
    public static void main(String[] args) {
        use(call(any(), any(), x -> id(arr())));
        ints(id(call(any(), any(), x -> id(arr()))));
        ints(id(id(call(null, any(), x -> id(arr())))));
        ints(first(call(any(), any(), x -> arr(1)), null));
        ints(first(null, id(call(any(), any(), x -> arr(1)))));
        System.out.println(pick(id(mix(call(any(), any(), x -> mix(job()))))));
        System.out.println(pick(id(mix(call(null, any(), x -> mix(any()))))));
    }
}"#;
    assert_eq!(
        compare_program("array-callback-parent", source),
        concat!(
            "[Ljava.lang.Object;\nstrings\n",
            "[Ljava.lang.Object;\nints\n[Ljava.lang.Object;\nints\n",
            "[Ljava.lang.Integer;\nints\n[Ljava.lang.Integer;\nints\n",
            "ganumber\naanumber\n"
        ).as_bytes()
    );
}

#[test]
fn enclosing_identity_checks_fresh_bounds_before_deferring_the_lambda() {
    let source = r#"class Bad {
    interface Op<A,B> { B apply(A a); }
    interface Job<T> extends Runnable {}
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X extends Job<X>,Y extends X> X other() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Op<V,U> fn) { return null; }
    static Integer mix(int[] a) { return null; }
    static <X> X mix(X a) { return a; }
    static void pick(Object value) {}
    static void pick(Number value) {}
    static void test() {
        pick(id(mix(call(job(), any(), x -> mix(other())))));
        pick(id(mix(call(any(), any(), x -> null))));
    }
}"#;
    let errors = compare_diagnostics("nested-identity-bounds", &[("Bad.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: V, X,T,java.lang.Object,U,X"));
    let w = Workspace::new("nested-identity-plain");
    std::fs::write(w.0.join("Bad.java"), source).unwrap();
    let plain = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&w.0).arg("Bad.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(plain(ravac()), plain(common::jdk("javac")));

    let explicit = source.replace("Comparable<X> & Runnable> X job()", "Comparable<X>> X job(X... xs)")
        .replace("pick(id(mix(call(job(), any(), x -> mix(other())))));",
            "Object value = id(mix(call(job(), any(), (String x) -> null)));");
    std::fs::write(w.0.join("Bad.java"), explicit).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        success(compiler.current_dir(&w.0).arg("Bad.java"));
    }
}

#[test]
fn null_branches_keep_the_callback_target_during_emission() {
    let source = r#"package demo;
public class Main {
    interface Self<T> {}
    static class Child implements Self<Child> {}
    interface Op<A,B> { B apply(A value); }
    static <X extends Self<X>> X self() { return null; }
    static <X extends Comparable<? super X>,Y extends X> X other() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Op<V,? extends U> fn) {
        fn.apply(null);
        return null;
    }
    static Integer mix(int[] x) { throw new AssertionError(); }
    static <X> X mix(X x) { System.out.print("g"); return x; }
    static String pick(Object x) { return "object"; }
    static String pick(Child x) { return "child"; }
    static void test(boolean flag) {
        System.out.println(pick(flag ? call(self(), any(), x -> mix(other())) : null));
        System.out.println(pick(switch (flag ? 0 : 1) {
            case 0 -> null;
            default -> call(self(), any(), x -> mix(other()));
        }));
    }
    public static void main(String[] args) {
        test(true);
        test(false);
    }
}"#;
    let expected = b"gobject\nobject\nobject\ngobject\n";
    assert_eq!(compare_program("branch-callback-target", source), expected);
    let bounded = source.replace("X extends Self<X>", "X extends Number & Comparable<X>");
    assert_eq!(compare_program("class-bound-callback-target", &bounded), expected);
}

#[test]
fn recursive_parent_shares_its_target_class_with_a_dependent_variable() {
    let source = r#"package demo;
public class Main {
    interface Self<T> {}
    static <X extends Self<X>, Y extends X> X make() { return null; }
    static <T> T id(T value) { return value; }
    public static void main(String[] args) {
        String direct = make();
        Integer wrapped = id(make());
        System.out.println(direct + "/" + wrapped);
    }
}"#;
    assert_eq!(compare_program("recursive-parent-target", source), b"null/null\n");

    let w = Workspace::new("recursive-parent-conflict");
    let file = w.0.join("Main.java");
    for (bound, target) in [
        ("java.util.Collection<X>", "java.util.ArrayList<?>"),
        ("Number & Self<X>", "CharSequence"),
    ] {
        let invalid = source.replace("extends Self<X>", &format!("extends {bound}"))
            .replace("String direct", &format!("{target} direct"))
            .replace("id(make())", "null");
        std::fs::write(&file, invalid).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn identity_passes_the_assignment_target_to_a_dependent_factory() {
    let source = r#"package demo;
import java.util.List;
public class Main {
    static <X extends Comparable<X>, Y extends X> X make() { return null; }
    static <T> T id(T t) { System.out.println("generic"); return t; }
    static String id(String[] a) { throw new AssertionError(); }
    public static void main(String[] args) {
        List<?> value = id(make());
        if (value != null) throw new AssertionError();
    }
}"#;
    assert_eq!(compare_program("dependent-factory-assignment", source), b"generic\n");

    let w = Workspace::new("dependent-factory-invalid");
    let file = w.0.join("Main.java");
    for invalid in [
        source.replace("id(make())", "id(id(make()))"),
        source.replace("Comparable<X>", "java.util.Collection<X>"),
    ] {
        std::fs::write(&file, invalid).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn array_overload_does_not_capture_a_recursive_callback_result() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X extends Comparable<X>, Y extends X> X dep() { return null; }
    interface Self<X> {}
    static <X extends Self<X>> X self() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static String[] id(String[] xs) { throw new AssertionError(); }
    static <A> A at(A... a) { return null; }
    static <T,U extends T,V extends U,W> V call(T a,U b,Function<? super V,U> f) {
        f.apply(null); return null;
    }
    static String pick(Object o) { return "object"; }
    static String pick(Runnable o) { return "runnable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(id(call(job(), any(), x -> flag ? at(dep()) : null))));
        System.out.println(pick(id(call(job(), any(), x -> x))));
        System.out.println(pick(id(call(job(), any(), x -> null))));
        System.out.println(pick(id(call(job(), any(), x -> any()))));
        System.out.println(pick(id(call(job(), any(), x -> id(self())))));
        System.out.println(pick(id(call(job(), any(), x -> id(dep())))));
        System.out.println(pick(id(call(job(), any(), x -> flag ? id(self()) : null))));
        System.out.println(pick(id(call(job(), any(), x -> {
            if (flag) return id(self());
            return null;
        }))));
    }
}"#;
    assert_eq!(compare_program("array-overload-recursive-callback", source),
        b"runnable\n".repeat(8));
}

#[test]
fn callback_with_multiple_results_preserves_nested_call_constraints() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    interface Self<X> {}
    static <X extends Self<X>> X self() { return null; }
    static <X extends Comparable<? extends X>> X other() { return null; }
    static <X> X any() { return null; }
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X extends Comparable<? super X> & Runnable> X task() { return null; }
    static <X extends Comparable<X>> X value() { return null; }
    static Integer inner(String[] xs) { throw new AssertionError(); }
    static <X> X inner(X x) { return x; }
    static <X> X wrap(X x) { return x; }
    static <X> X mix(X x) { return x; }
    static Runnable mix(int[] xs) { throw new AssertionError(); }
    static <T,U extends T,V extends U,W> V call(T a,U b,Function<? super V,U> f) {
        f.apply(null); return null;
    }
    static String pick(Object o) { return "object"; }
    static String pick(Runnable o) { return "runnable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(mix(call(job(), any(), x -> { return flag ? inner(self()) : null; }))));
        System.out.println(pick(mix(call(self(), any(), x -> flag ? wrap(null) : other()))));
        System.out.println(pick(call(task(), any(), x -> flag ? wrap(x) : flag ? self() : value())));
    }
}"#;
    assert_eq!(compare_program("array-overload-multiple-results", source), b"runnable\nrunnable\nobject\n");
}

#[test]
fn forwarded_lambda_parameter_preserves_class_overload_constraints() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    interface Self<X> {}
    static <X extends Self<X>> X self() { return null; }
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T a,U b,Function<V,U> f) {
        f.apply(null); return null;
    }
    static <X extends Comparable<? super X>> X up() { return null; }
    static <X extends Self<X>> X vary(X... xs) { return null; }
    static <T,U extends T,V extends U,W> V one(T a,U b,Function<V,U> f) {
        f.apply(null); return null;
    }
    static String number(Object o) { return "object"; }
    static String number(Number n) { return "number"; }
    static String pick(Object o) { return "object"; }
    static String pick(String s) { return "string"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(call(self(), any(), x -> flag ? id(x) : job())));
        System.out.println(number(one(up(), any(), x -> { return flag ? id(null) : vary(); })));
    }
}"#;
    assert_eq!(compare_program("forwarded-lambda-class-overload", source), b"object\nobject\n");
}

#[test]
fn dependent_varargs_element_keeps_the_target_of_a_forwarded_callback() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X extends Comparable<X>, Y extends X> X dep() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <A> A at(A... a) { return null; }
    static <X> X tri(X a, X b, X c) { return a; }
    static <T,U extends T,V extends U,W> V call(T t,U u,Function<? super V,U> f) {
        f.apply(null); return null;
    }
    static String pick(Object o) { return "object"; }
    static String pick(Runnable o) { return "runnable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(id(call(job(), any(), x -> flag ? at(dep()) : null))));
        System.out.println(pick(tri(call(job(), any(), x -> at(dep())), null, null)));
        System.out.println(pick(id(flag ? call(job(), any(), x -> at(dep())) : null)));
    }
}"#;
    assert_eq!(compare_program("dependent-varargs-target", source), b"runnable\nrunnable\nrunnable\n");
}

#[test]
fn dependent_varargs_element_uses_the_fresh_return_target() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends Comparable<? super X> & java.io.Serializable, Y extends X> X dep() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X> X varId(X... xs) {
        System.out.println(xs.getClass().getName()); return xs[0];
    }
    static <T,U extends T,V extends U,W> V call(T a,U b,Function<? super V,U> f) {
        f.apply(null); return null;
    }
    static void pick(Object o) { System.out.println("object"); }
    static void pick(String s) { System.out.println("string"); }
    static void test(boolean flag) {
        pick(call(val(), any(), x -> flag ? varId(dep()) : null));
    }
    public static void main(String[] args) {
        test(true);
    }
}"#;
    assert_eq!(compare_program("callback-intersection-erasures", source),
        b"[Ljava.lang.Object;\nobject\n");
}

#[test]
fn forwarded_callback_inputs_keep_their_interface_array_erasure() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    interface Self<X> {}
    static <X extends Runnable & Comparable<X>> X input(X... xs) {
        System.out.println(xs.getClass().getName()); return null;
    }
    static <X extends Self<X>> X vary(X... xs) {
        System.out.println(xs.getClass().getName()); return null;
    }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X> X first(X x, X y) { return x; }
    static <T,U extends T,V extends U,W> V call(T a,U b,Function<? super V,U> f) {
        f.apply(null); return null;
    }
    static void pick(Object o) {}
    static void pick(Runnable r) {}
    static void take(Object o) {}
    static void take(Number n) {}
    public static void main(String[] args) {
        take(id(call(input(), any(), x -> x)));
        pick(first(null, call(vary(), any(), x -> id(any()))));
        pick(call(vary(), any(), x -> id(any())));
        pick(id(call(vary(), any(), x -> id(any()))));
        pick(first(null, call(vary(), any(), x -> vary())));
        Runnable outer = () -> pick(id(call(vary(), any(), x -> id(any()))));
        outer.run();
    }
}"#;
    assert_eq!(compare_program("callback-input-erasure", source), concat!(
        "[Ljava.lang.Comparable;\n",
        "[Ldemo.Main$Self;\n[Ldemo.Main$Self;\n[Ldemo.Main$Self;\n",
        "[Ldemo.Main$Self;\n[Ljava.lang.Object;\n[Ldemo.Main$Self;\n",
    ).as_bytes());
}

#[test]
fn fresh_callback_erases_only_the_component_of_multidimensional_varargs() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    interface Self<X> {}
    static <X extends Comparable<X>> X up() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends Self<X>> X rows(X[]... xs) {
        System.out.println(xs.getClass().getName()); return null;
    }
    static <X extends Self<X>> X planes(X[][]... xs) {
        System.out.println(xs.getClass().getName()); return null;
    }
    static <T,U extends T,V extends U> V call(T a,T b,Function<V,U> f) {
        f.apply(null); return null;
    }
    static void pick(Object o) {}
    public static void main(String[] args) {
        pick(call(up(), null, x -> rows()));
        pick(call(up(), null, x -> id(rows())));
        pick(call(up(), null, x -> planes()));
        Object c = rows();
    }
}"#;
    assert_eq!(compare_program("fresh-array-rank", source),
        b"[[Ljava.lang.Object;\n[[Ljava.lang.Object;\n[[[Ljava.lang.Object;\n[[Ldemo.Main$Self;\n");
}

#[test]
fn empty_varargs_array_preserves_the_erasure_of_a_fresh_callback_result() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<? super X>> X up() { return null; }
    static <X> X id(X x) { return x; }
    static <X> X value(X... xs) { System.out.println(xs.getClass().getName()); return null; }
    static <X extends Runnable> X task(X... xs) { System.out.println(xs.getClass().getName()); return null; }
    static <X extends Number> X num(X... xs) { System.out.println(xs.getClass().getName()); return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Function<V,U> f) { f.apply(null); return null; }
    static void pick(Object o) {}
    public static void main(String[] args) {
        pick(call(up(), null, x -> value()));
        pick(call(up(), null, x -> id(value())));
        pick(call(up(), null, x -> { task(); return task(); }));
        pick(call(new Object(), null, x -> num()));
        pick(call(new Object(), null, x -> task()));
    }
}"#;
    assert_eq!(
        compare_program("callback-array-erasure", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Runnable;\n[Ljava.lang.Object;\n[Ljava.lang.Number;\n[Ljava.lang.Runnable;\n"
    );
}

#[test]
fn recursive_callback_branches_use_the_same_target_during_selection_and_attribution() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    @SafeVarargs static <X extends Runnable> X observe(X... items) {
        System.out.println(items.getClass().getName());
        return null;
    }
    static <X extends Comparable<? super X>> X up() { return null; }
    static void take(Object x) {}
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends java.util.Set<X>> X set() { return null; }
    static <X> X id(X x) { return x; }
    static <X> X first(X x, X y) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<V,U> f) { f.apply(null); return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Double n) { return "double"; }
    static String branch(boolean b) {
        return pick(b ? call(value(), any(), x -> b ? id(set()) : value()) : null);
    }
    public static void main(String[] args) {
        take(call(up(), null, x -> observe()));
        System.out.println(branch(true));
        System.out.println(pick(call(set(), any(), x -> {
            if (args.length > 0) return low(x);
            return value();
        })));
        System.out.println(pick(call(value(), any(), x -> first(set(), null))));
    }
}"#;
    assert_eq!(compare_program("recursive-callback-branches", source), b"[Ljava.lang.Object;\nobject\nobject\nobject\n");

    // An additional variable changes resolution order through the enclosing id().
    let bad = r#"import java.util.function.Function;
class Extra {
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends Comparable<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U,W> V call(T a, U b, Function<V,U> f) { return null; }
    static void pick(Object x) {}
    static void test(boolean b) { pick(id(call(list(), null, x -> { if (b) return value(); return null; }))); }
}"#;
    let w = Workspace::new("recursive-callback-extra");
    let file = w.0.join("Extra.java");
    std::fs::write(&file, bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn independent_callback_result_can_widen_the_target_of_its_input() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X> X any() { return null; }
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X extends Enum<X>> X val() { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Function<V,U> f) { f.apply(null); return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Number n) { return "number"; }
    static String choose(Object o) { return "object"; }
    static String choose(String[] n) { return "array"; }
    public static void main(String[] args) {
        System.out.println(pick(call(any(), any(), x -> val())));
        System.out.println(choose(call(fixed(), null, x -> val())));
    }
}"#;
    assert_eq!(compare_program("independent-callback-upper", source), b"number\narray\n");

    // A fourth variable can change inference order through an enclosing
    // identity call. Both compilers reject this invocation.
    let bad = r#"import java.util.function.Function;
class Chain {
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends Comparable<? super X>> X value() { return null; }
    static <T,U extends T,V extends U,W> V call(T a, U b, Function<V,U> f) { return null; }
    static void pick(Object x) {}
    static void pick(String[] x) {}
    static void test() { pick(id(call(any(), null, x -> value()))); }
}"#;
    let w = Workspace::new("independent-callback-wrapper");
    let file = w.0.join("Chain.java");
    std::fs::write(&file, bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn recursive_interface_callback_independent_of_the_consumer_target() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <X> X any() { return null; }
    static <T, U extends T, V extends U> V call(T x, T y, Function<V,U> fn) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "specific"; }
    static String test(boolean flag) {
        return pick(flag ? call(val(), any(), x -> val()) : null);
    }
    public static void main(String[] args) {
        System.out.println(test(true));
    }
}"#;
    assert_eq!(compare_program("independent-recursive-interface", source), b"object\n");

    // A recursive class bound can make the callback incompatible with
    // the chosen overload. The diagnostics differ between compilers.
    let bad = source.replace("Comparable<X>", "Enum<X>").replace("pick(Runnable", "pick(Integer");
    let w = Workspace::new("recursive-class-callback");
    let file = w.0.join("Main.java");
    std::fs::write(&file, bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn identity_wrapped_callback_keeps_the_fresh_overload_constraint() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T, V extends U> V call(T x, T y, Function<V,U> fn) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Double x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(id(call(val(), any(), x -> low(x)))));
    }
}"#;
    let output = compare_program("identity-wrapped-callback", source);
    assert_eq!(output, b"object\n");
    let three = source.replace("public static void main", r#"
    static String pick(String x) { return "string"; }
    public static void main"#);
    assert_eq!(compare_program("identity-wrapped-three", &three), output);

    // A fourth variable can change how the wrapper and U are resolved.
    // Both compilers reject the call, with different diagnostics.
    let bad = source
        .replace("V extends U> V call(T x, T y", "V extends U, W> V call(T x, U y")
        .replace("pick(Double", "pick(String[]")
        .replace("any(), x -> low(x)", "null, x -> low(any())");
    let w = Workspace::new("identity-wrapped-callback-extra");
    let file = w.0.join("Main.java");
    std::fs::write(&file, bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn independent_callback_result_preserves_recursive_input_during_overload_selection() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <X> X any() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V call(T x, T y, Function<V,U> fn) { return null; }
    static <T,U extends T,V extends U,W> V other(T x, U y, Function<V,U> fn) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Double x) { return "specific"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(call(val(), any(), x -> low(x))));
        System.out.println(pick(flag ? call(val(), any(), x -> low(val())) : null));
        System.out.println(pick(other(val(), any(), x -> flag ? low(x) : null)));
        System.out.println(pick(call(any(), any(), x -> low(x))));
    }
}"#;
    let out = compare_program("independent-callback-overload", source);
    assert_eq!(out, b"object\nobject\nobject\nspecific\n");

    // A single competing interface target can be ruled out too.
    let interface = source.replace("pick(Double", "pick(Runnable");
    assert_eq!(compare_program("independent-callback-interface", &interface), out);

    // Without an Object fallback, removing just the interface candidate
    // would incorrectly allow a call for which neither target is valid.
    let (prefix, _) = source.split_once("    static String pick").unwrap();
    let bad = format!(r#"{prefix}
    static void pick(Double x) {{}}
    static void pick(Runnable x) {{}}
    void test(boolean flag) {{
        pick(flag ? call(val(), any(), x -> low(null)) : null);
    }}
}}"#);
    let w = Workspace::new("independent-callback-overload-error");
    let file = w.0.join("Main.java");
    std::fs::write(&file, bad).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn linked_result_is_constrained_before_the_first_argument_during_overload_selection() {
    let source = r#"package demo;
import java.util.ArrayList;
import java.util.function.Function;
public class Main {
    static <X extends ArrayList<String>> X fixed() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X, Y extends X> X forward(X x) { return x; }
    static <V extends U, T, U extends T> V call(T t, U u, Function<U,V> f) { return null; }
    static String pick(Comparable x) { return "fallback"; }
    static String pick(Double x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(call(fixed(), null, x -> forward(num()))));
    }
}"#;
    let out = compare_program("linked-result-overload", source);
    assert_eq!(out, b"specific\n");

    // The implicitly typed lambda is checked against the selected overload.
    // A conflict in its result must not cause a retry with Comparable.
    let bad = source.replace("pick(Double", "pick(String");
    let diagnostics = compare_diagnostics(
        "linked-result-overload-error",
        &[("demo/Main.java", &bad)],
        &[],
    );
    assert!(diagnostics.contains("compiler.misc.incompatible.bounds"));

    // A further class bound in the forwarding method can prevent joint
    // resolution. Both compilers reject this, with different diagnostics.
    let bounded = source
        .replace("X, Y extends X", "X, Y extends X, Z extends Y, W extends Number")
        .replace("pick(Comparable", "pick(Object")
        .replace("pick(Double", "pick(Number");
    let w = Workspace::new("linked-result-independent-bound");
    let file = w.0.join("Main.java");
    std::fs::write(&file, bounded).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn explicit_lambda_inputs_keep_lifted_callback_bounds() {
    let source = r#"import java.util.function.*;
class Bad {
    static <X> X any() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T> U sink(T t, Supplier<U> f, Consumer<U> g) { return f.get(); }
    static <T, U extends T> U wild(T t, Supplier<? extends U> f, Consumer<? super U> g) { return f.get(); }
    static String pick(Object o) { return "object"; }
    static String pick(String s) { return "specific"; }
    String bad() { return pick(sink(any(), () -> low(1), (String x) -> {})); }
    String recursive() { return pick(sink(list(), () -> low(1), (Integer x) -> {})); }
    String good() { return pick(sink(any(), () -> low(1), (Integer x) -> {})); }
    String wildcard() { return pick(wild(new String[0], () -> low(1), (String x) -> {})); }
}"#;
    let errors = compare_diagnostics("explicit-input-lifted-bounds", &[("Bad.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 2);

    let dir = Workspace::new("explicit-input-plain");
    std::fs::write(dir.0.join("Bad.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&dir.0).arg("Bad.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::jdk("javac")), run(ravac()));
}

#[test]
fn enclosing_inference_preserves_explicit_callback_constraints() {
    let errors = compare_diagnostics(
        "explicit-input-enclosing-call",
        &[("Bad.java", r#"import java.util.function.*;
class Bad {
    static <A> A id(A a) { return a; }
    static <X> X any() { return null; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends Comparable<? super X>> X sup(Object x) { return null; }
    static <T, U extends T> U sink(T t, Supplier<U> f, Consumer<U> g) { return f.get(); }
    static <T, U extends T> U both(T t, Supplier<? extends U> f, Consumer<? super U> g) { return f.get(); }
    static String pick(Object o) { return "object"; }
    static String pick(String s) { return "specific"; }
    Object bad() { return id(sink(any(), () -> low(1), (String[] x) -> {})); }
    Object good() { return id(sink(any(), () -> low(1), (Integer x) -> {})); }
    String recursive() { return pick(id(both(null, () -> sup(1), (String x) -> {}))); }
    String wide() { return pick(id(both(null, () -> sup(1), (Object x) -> {}))); }
    Object nested() { return id(sink(any(), () -> low(sup(1)), (String x) -> {})); }
    Object conflict() { return id(sink(list(), () -> sup(1), (String x) -> {})); }
}"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 4);
}

#[test]
fn proper_callback_inputs_preserve_the_object_overload() {
    let output = compare_program("proper-callback-input", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<? super String,? extends V> f) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(CharSequence s) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), null, x -> "s")));
        System.out.println(pick(call(value(), null, x -> { return x; })));
        System.out.println(pick(call("s", null, x -> "s")));
    }
}"#);
    assert_eq!(output, b"object\nobject\nspecific\n");
}

#[test]
fn lifted_conditional_array_uses_the_formal_array_target() {
    let output = compare_program("conditional-array-target", r#"package demo;
class Main {
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T> String pick(T[] a, U[] b, U[] c) { return "specific"; }
    static String pick(Object a, Object b, Object c) { return "fallback"; }
    static String test(boolean flag) {
        return pick(flag ? low(new String[0]) : null, low(new Integer[0]), new String[0]);
    }
    public static void main(String[] args) {
        System.out.println(test(true));
        System.out.println(test(false));
        System.out.println(pick(low(new String[0]), low(new Integer[0]), new int[0]));
    }
}"#);
    assert_eq!(output, b"specific\nspecific\nfallback\n");
}

#[test]
fn conditional_callbacks_check_boxed_results_against_recursive_bounds() {
    let output = compare_program("recursive-boxed-callback", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <X> X id(X x) { return x; }
    static <T, U extends T, V extends U> V link(T t, Function<Integer, V> f) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Integer i) { return "integer"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(flag ? link(sup(), x -> 1) : null));
        System.out.println(pick(flag ? link(sup(), x -> id(x)) : null));
        System.out.println(pick(flag ? link(1, x -> id(x)) : null));
    }
}"#);
    assert_eq!(output, b"object\nobject\ninteger\n");
}

#[test]
fn unconstrained_middle_argument_preserves_inverse_callback_selection() {
    let output = compare_program("inverse-middle-argument", r#"package demo;
import java.util.function.Function;
class Main {
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <T, U extends T, V extends U> V link(T t, U u, Function<V, U> fn) {
        fn.apply(null);
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    static String other(Object x) { return "object"; }
    static <W extends CharSequence> String other(W x) { return "generic"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(id(link(list(), any(), x -> val()))));
        System.out.println(pick(id(link(val(), null, x -> list()))));
        System.out.println(pick(flag ? link(val(), any(), x -> val()) : null));
        System.out.println(pick(link(val(), any(), x -> id(list()))));
        System.out.println(other(link(val(), any(), x -> val())));
    }
}"#);
    assert_eq!(output, b"object\nobject\nobject\nobject\ngeneric\n");
}

#[test]
fn independent_recursive_interfaces_can_share_the_object_target() {
    let output = compare_program("recursive-interface-inputs", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends java.util.Map<X,X>> X map() { return null; }
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<V,U> f) {
        f.apply(null);
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(java.util.List<?> x) { return "list"; }
    static String run(boolean flag) {
        return pick(flag ? call(map(), null, x -> sup()) : null);
    }
    public static void main(String[] args) {
        System.out.println(run(true));
        System.out.println(run(false));
        System.out.println(pick(call(map(), null, x -> sup())));
    }
}"#);
    assert_eq!(output, b"object\nobject\nobject\n");
}

#[test]
fn null_lambda_with_a_fixed_input_preserves_conditional_overload_selection() {
    let output = compare_program("null-lambda-fixed-input", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T, U extends T, V extends U> V link(T t, Function<Integer, V> f) { return f.apply(1); }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    public static void main(String[] args) {
        System.out.println(pick(args.length == 0 ? link(value(), x -> null) : null));
        System.out.println(pick(args.length == 0 ? link((Runnable) null, x -> null) : null));
    }
}"#);
    assert_eq!(output, b"object\nrunnable\n");
}

#[test]
fn fresh_array_bounds_keep_the_parent_argument_link() {
    let output = compare_program("fresh-array-parent", r#"package demo;
public class Main {
    static <X> X id(X x) { return x; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <X> X first(X a, X b) { return a; }
    static <X, Y extends X> Y fixed(X x, Class<Y> y) { return null; }
    static <T, U extends T> U direct(T t, U[] u) { return null; }
    static <U extends T, T> U reverse(T t, U[] u) { return null; }
    static String pick(Cloneable n) { return "specific"; }
    static String pick(Object n) { return "fallback"; }
    public static void main(String[] args) {
        Number n = direct("s", low(new String[0]));
        CharSequence pinned = direct(id(new String[0]), fixed(new String[0], String[].class));
        Thread combined = direct(first(1, new Object()), low(new Object[0]));
        System.out.println(combined);
        System.out.println(n);
        System.out.println(pinned);
        System.out.println(pick(reverse(id("s"), low(new Integer[0]))));
    }
}"#);
    assert_eq!(output, b"null\nnull\nnull\nspecific\n");

    let source = r#"class Bad {
    static <X> X id(X x) { return x; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T> U m(T t, U[] u) { return null; }
    Number bad() { return m(id("s"), low(new Number[0])); }
    String boxed() { return m(id(1), low(new Integer[0])); }
}"#;
    let errors = compare_diagnostics("fresh-array-conflict", &[("Bad.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.infer.no.conforming.assignment.exists").count(), 2);
}

#[test]
fn array_argument_does_not_erase_parameterized_sibling() {
    let dir = Workspace::new("fresh-array-parameterized");
    let file = dir.0.join("Test.java");
    let source = r#"import java.util.List;
class Test {
    interface Ints extends List<Integer> {}
    static <X> X erased(Class<X> type) { return null; }
    static <X> X id(X x) { return x; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T> U m(T t, U[] u) { return null; }
    METHOD
}"#;
    for method in [
        "Ints bad(List<String> strings) { return m(id(strings), low(new Integer[0])); }",
        "Float bad() { return m(erased(String.class), low(new String[0])); }",
    ] {
        std::fs::write(&file, source.replace("METHOD", method)).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let result = compiler.arg(&file).output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{result:?}");
        }
    }
}

#[test]
fn identity_call_preserves_fresh_callback_constraints() {
    let output = compare_program("identity-callback-bounds", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends Comparable<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T, V extends U> V link(T t, U u, Function<U, V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String array(Object x) { return "object"; }
    static String array(String x) { return "string"; }
    static String array(String[] x) { return "array"; }
    static String text(Object x) { return "object"; }
    static String text(CharSequence x) { return "text"; }
    public static void main(String[] args) {
        System.out.println(pick(id(link(number(), null, x -> low(new Object())))));
        System.out.println(pick(id(link(number(), null, x -> value()))));
        System.out.println(array(id(link(value(), null, x -> low("s")))));
        System.out.println(text(id(link(value(), null, x -> low(null)))));
    }
}"#);
    assert_eq!(output, b"object\nobject\nobject\ntext\n");
}

#[test]
fn fresh_callback_output_can_share_an_unbounded_input() {
    let output = compare_program("fresh-callback-output", r#"package demo;
import java.util.function.*;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T> U feed(T t, Supplier<U> s) { return s.get(); }
    static <T, U extends T, V extends U> V link(T t, Function<U, U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    static Object direct() { return feed(value(), () -> low(1)); }
    static Object scoped() { return link(num(), x -> low(x.toString())); }
    public static void main(String[] args) {
        System.out.println(direct());
        System.out.println(scoped());
        System.out.println(pick(link(num(), x -> low("s"))));
    }
}"#);
    assert_eq!(output, b"null\nnull\nobject\n");
}

#[test]
fn fresh_callback_output_retains_a_nested_input_constraint() {
    let w = Workspace::new("fresh-callback-constraint");
    let source = w.0.join("Bad.java");
    std::fs::write(&source, r#"import java.util.function.Supplier;
class Bad {
    static <X extends Comparable<X>> X value() { return null; }
    static <X, Y extends X> X fwd(X x) { return x; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T> U feed(T t, Supplier<U> s) { return s.get(); }
    Object m() { return feed(fwd(value()), () -> low(1)); }
}"#).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let output = compiler.arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn nested_callback_bounds_can_constrain_the_identity_result() {
    let w = Workspace::new("identity-callback-conflicts");
    let source = w.0.join("Bad.java");
    let template = r#"import java.util.function.Function;
class Bad {
    static <X extends Comparable<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <X, Y extends X, Z extends Y, W extends Z> X four(X x) { return x; }
    static <X, Y extends X, Z extends Y> X three(X x) { return x; }
    static <T, U extends T, V extends U> V link(T t, U u, Function<U, V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String bad() { return pick(id(link(value(), null, x -> RESULT))); }
}"#;
    for result in ["four(value())", "id(three(value()))"] {
        std::fs::write(&source, template.replace("RESULT", result)).unwrap();
        let mut raw = ravac();
        raw.arg("-XDrawDiagnostics");
        for mut compiler in [common::jdk("javac"), ravac(), raw] {
            let output = compiler.arg(&source).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{result}: {output:?}");
        }
    }
}

#[test]
fn large_method_tables_preserve_interleaved_overloads() {
    let mut source = String::from(r#"package demo;
import static demo.Api.*;
class Api {
    static String pick(Object x) { return "O"; }
    static String pick(String x) { return "S"; }
    static String unrelated(Integer x) { return "X"; }
"#);
    for i in 0..160 {
        source.push_str(&format!("    static int f{i}(int x) {{ return x + 1; }}\n"));
    }
    source.push_str(r#"    static String pick(Integer x) { return "I"; }
    static String pick(String... xs) { return "V"; }
}
class Child extends Api {}
class Main {
    public static void main(String[] args) {
        int n = 0;
"#);
    for i in 0..32 {
        source.push_str(&format!("        n = f{i}(n);\n"));
    }
    source.push_str(r#"        java.util.function.Function<Integer,String> ref = Api::pick;
        System.out.print(Api.pick(new Object()) + pick("s") + Child.pick(n) + pick("a", "b") + ref.apply(n) + n);
    }
}"#);
    assert_eq!(compare_program("large-method-table", &source), b"OSIVI32");
}

#[test]
fn wildcard_lambda_conversion_uses_the_instantiated_function_type() {
    compare_diagnostics(
        "inference-wildcard-lambda-conversion",
        &[(
            "T.java",
            r#"import java.util.function.Function;
class T<X> {
    static <K extends Comparable<? super K>> T<K> make() { return null; }
    <U> void map(Function<? super X, ? extends U> key, U other) {}
    <V extends Number> void number(Function<? super String,V> fn) {}
    X get() { return null; }
    void put(X x) {}
    void test(T<String> strings) {
        make().put(make().get());
        make().put(null);
        number((String v) -> v);
        strings.map((Integer i) -> i.intValue(), 1);
        strings.map((Object o) -> o.hashCode(), 1);
        make().map((String s) -> s.length(), 1);
    }
}"#,
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn nested_comparator_keys_wait_for_the_selected_constructor() {
    let output = compare_program(
        "inference-nested-comparator-key",
        r#"package demo;
import java.util.TreeSet;
import static java.util.Comparator.comparing;
class Main {
    public static void main(String[] args) {
        var classes = new TreeSet<Class<? extends Number>>(comparing(Class::getSimpleName));
        classes.add(Integer.class);
        classes.add(Double.class);
        var other = new TreeSet<Class<? extends Number>>(comparing(c -> c.getSimpleName()));
        other.addAll(classes);
        System.out.println(classes.first().getSimpleName());
        System.out.println(other.last().getSimpleName());
    }
}"#,
    );
    assert_eq!(output, b"Double\nInteger\n");
}

#[test]
fn unchecked_nested_callbacks_are_typed_without_the_outer_target() {
    let workspace = common::Workspace::new("inference-unchecked-nested-callback");
    let file = workspace.0.join("T.java");
    let source = r#"class T {
    interface F<X,R> { R get(X x); }
    interface Order<X> {}
    static <X,K extends Comparable<K>> Order<X> make(F<X,K> first, F<X,K> other) {return null;}
    static void use(Order<? super Class<?>> order) {}
    static void use(String s) {}
    void test(F raw) { use(make(raw, REFERENCE)); }
}"#;
    for (reference, status) in [("Class::getSimpleName", 1), ("Object::toString", 0)] {
        std::fs::write(&file, source.replace("REFERENCE", reference)).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler
                .current_dir(&workspace.0)
                .args(["--release", "21", "-XDrawDiagnostics"])
                .arg(&file)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(status),
                "{reference}, {compiler:?}"
            );
        }
    }
}

#[test]
fn nested_wildcard_bounds_allow_unconstrained_diamond_arguments() {
    let output = compare_program(
        "inference-nested-wildcard-bounds",
        r#"package demo;
class Main {
    static class Box<E> {
        Box() {}
        Box(E value) {}
    }
    static <T> String choose(Box<? extends Box<T>> source, Box<? super T> sink) {
        return "generic";
    }
    static String choose(Object... args) { return "fallback"; }
    static <T extends Number> String bounded(Box<? super Box<T>> first, Box<? extends T> second) {
        return "bounded";
    }
    static String bounded(Object... args) { return "fallback"; }
    static <T,U extends T> String related(Box<Box<T>> a, Box<U> b, Box<? extends T> c) {
        return "related";
    }
    static String related(Object... args) { return "fallback"; }
    public static void main(String[] args) {
        System.out.println(choose(new Box<>(), new Box<>()));
        System.out.println(choose(new Box<Box<String>>(), new Box<Integer>()));
        System.out.println(bounded(new Box<>(new Box<>()), new Box<>(new Box<>())));
        Box<Integer> ints = new Box<>(1);
        Box<?> any = ints;
        System.out.println(related(new Box<>(), args.length == 0 ? any : ints, null));
    }
}"#,
    );
    assert_eq!(output, b"generic\nfallback\nfallback\nfallback\n");
}

#[test]
fn wildcard_diamond_does_not_resolve_an_ambiguous_method_reference() {
    let workspace = common::Workspace::new("wildcard-diamond-ambiguous-reference");
    let source = workspace.0.join("Demo.java");
    std::fs::write(
        &source,
        r#"import java.util.function.*;
class Demo {
    static class Box<E> {}
    static <T> void choose(Box<Box<? extends T>> box, Function<? super T, ? extends T> f) {}
    static void choose(Object box, UnaryOperator<Integer> f) {}
    void test() { choose(new Box<>(), Integer::valueOf); }
}"#,
    )
    .unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .args(["--release", "21", "-XDrawDiagnostics"])
            .arg(&source)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{compiler:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("compiler.err.ref.ambiguous"));
    }
}

#[test]
fn diamond_arguments_share_inference_with_wildcard_captures() {
    let output = compare_program(
        "inference-diamond-capture",
        r#"package demo;
import java.util.*;
class Main {
    static <T> int copy(List<T> to, List<T> from) {
        to.addAll(from);
        return to.size();
    }
    static void copy(String s) {}
    static <T> String pick(List<T> first, List<T> second) { return "generic"; }
    static String pick(Object... values) { return "varargs"; }
    static <T extends Number> int sum(List<T> to, List<T> from) {
        to.addAll(from);
        return to.stream().mapToInt(Number::intValue).sum();
    }
    public static void main(String[] args) {
        List<?> values = List.of("a", "b");
        List<? extends Number> numbers = List.of(2, 3);
        System.out.println(copy(new ArrayList<>(values), new ArrayList<>(values)));
        System.out.println(copy(new ArrayList<>(), numbers));
        System.out.println(sum(new ArrayList<>(), numbers));
        List<? super Integer> sink = new ArrayList<Number>();
        System.out.println(pick(new ArrayList<>(), args.length == 0 ? values : sink));
    }
}"#,
    );
    assert_eq!(output, b"4\n2\n5\nvarargs\n");
}

#[test]
fn diamond_in_lambda_uses_both_constructor_and_wildcard_bounds() {
    let output = compare_program(
        "inference-lambda-diamond-wildcard",
        r#"package demo;
public class Main {
    record Box<X>(X value) {}
    interface Make<X> { X make(Integer i); }
    static <T> Box<T> build(Make<Box<T>> f) { return f.make(1); }
    public static void main(String[] args) {
        Box<? super Integer> box = build(i -> new Box<>("text"));
        System.out.println(box.value());
    }
}"#,
    );
    assert_eq!(output, b"text\n");
}

#[test]
fn block_lambda_returns_share_the_inferred_function_result() {
    let output = compare_program(
        "block-lambda-return-target",
        r#"package demo;
        import java.util.function.*;
        class Main {
            static <T> T read(String key, Function<String, Supplier<T>> f) {
                return f.apply(key).get();
            }
            static <T> Supplier<T> again(Function<T, Supplier<T>> f) {
                return f.apply(null);
            }
            static class Box<T> implements Supplier<T> {
                T value;
                Box(T value) { this.value = value; }
                public T get() { return value; }
            }
            static <X> Supplier<String> known(X unused) { return () -> "direct"; }
            public static void main(String[] args) {
                Supplier<String> value = () -> "ok";
                for (String key : new String[]{"nested", "direct"}) {
                    var result = read(key, (String k) -> {
                        switch (k) {
                            case "nested": return again(a -> value);
                            case "empty": return new Box<>(null);
                            default: int local = k.length(); return known(local);
                        }
                    });
                    System.out.println(result.length());
                }
            }
        }"#,
    );
    assert_eq!(output, b"2\n6\n");
}

#[test]
fn generic_calls_infer_from_nested_calls_lambdas_and_diamonds() {
    let output = compare_program(
        "inference-nested",
        r#"package demo;
        import java.util.*;
        import java.util.function.*;
        import java.util.stream.*;
        class Main {
            static <T, R> List<R> map(List<T> in, Function<? super T, ? extends R> f) {
                List<R> out = new ArrayList<>();
                for (T t : in) out.add(f.apply(t));
                return out;
            }
            static <T> T first(List<? extends T> list) { return list.get(0); }
            static <T extends Comparable<? super T>> T max(Collection<? extends T> c) {
                return Collections.max(c);
            }
            public static void main(String[] args) {
                List<Integer> lengths = map(Arrays.asList("a", "bb", "ccc"), String::length);
                Map<Integer, List<String>> byLength = Stream.of("x", "yy", "zz")
                    .collect(Collectors.groupingBy(String::length, TreeMap::new, Collectors.toList()));
                String joined = first(map(map(lengths, i -> i * 2), i -> "n" + i));
                System.out.println(lengths + " " + byLength + " " + joined + " " + max(lengths));
            }
        }"#,
    );
    assert_eq!(output, b"[1, 2, 3] {1=[x], 2=[yy, zz]} n2 3\n");
}

#[test]
fn conditional_with_generic_call_arm_is_a_reference_conditional() {
    compare_program(
        "inference-conditional",
        r#"package demo;
        class Main {
            static String f(Object o) { return "O"; }
            static String f(int i) { return "I"; }
            static <X extends Integer> X id() { return null; }
            static Integer boxed() { return 1; }
            public static void main(String[] args) {
                boolean c = args.length == 0;
                Object standalone = c ? Main.<Integer>id() : 0;
                System.out.println(f(c ? 0 : boxed()) + f(c ? "x" : 1) + standalone);
            }
        }"#,
    );
    compare_diagnostics(
        "inference-conditional-ambiguous",
        &[(
            "T.java",
            r#"class T {
            <N extends Long> N pick() { return null; }
            Long g(long n) { return null; }
            String g(Object o) { return null; }
            void m(boolean flag) {
                g(flag ? 0L : pick());
                g(flag ? pick() : 0L);
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn diamond_analysis_reinfers_each_statement() {
    let found = compare_diagnostics(
        "inference-diamond-analysis",
        &[(
            "A.java",
            r#"public class A {
            void test(Sub1 c1, Sub2 c2, Base b) {
                t(new C<Base>(c1).set(c2));
                t(new C<Base>(b).set(c2));
            }
            static class Base {}
            static class Sub1 extends Base {}
            static class Sub2 extends Base {}
            class C<T extends Base> {
                C(T t) {}
                C<T> set(T t) { return this; }
            }
            void t(C<? extends Base> l) {}
        }"#,
        )],
        &["-XDfind=diamond"],
    );
    assert_eq!(
        found
            .matches("compiler.warn.diamond.redundant.args")
            .count(),
        1
    );
}

#[test]
fn nested_collectors_conditionals_and_varargs_infer_like_javac() {
    let output = compare_program(
        "inference-collectors",
        r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        import static java.util.Comparator.comparing;
        import static java.util.stream.Collectors.*;
        class Main {
            record R(String s) {}
            static Stream<R> wrap(String s) { return Stream.of(new R(s), new R(s + s)); }
            @SafeVarargs
            static <T> Stream<T> concat(Stream<? extends T>... streams) {
                return Stream.of(streams).flatMap(s -> s);
            }
            public static void main(String[] args) {
                List<String> words = List.of("a", "bb", "cc");
                var copied = words.stream().map(R::new).collect(toCollection(ArrayList::new));
                List<R> list = copied;
                Map<Integer, Set<String>> sets =
                    new TreeMap<>(words.stream().collect(groupingBy(String::length, toCollection(TreeSet::new))));
                Map<Integer, List<R>> flat = words.stream()
                    .collect(groupingBy(String::length, TreeMap::new, flatMapping(w -> wrap(w), toList())))
                    .entrySet()
                    .stream()
                    .collect(toMap(Map.Entry::getKey, Map.Entry::getValue, (x, y) -> x, TreeMap::new));
                List<String> extra = args.length > 5 ? null : List.of("ddd");
                List<String> longest = new ArrayList<>(
                    concat(words.stream(), extra == null ? Stream.empty() : extra.stream())
                        .sorted(comparing(String::length).reversed())
                        .toList());
                System.out.println(list + " " + sets + " " + flat + " " + longest);
            }
        }"#,
    );
    assert!(output.starts_with(b"[R[s=a], R[s=bb], R[s=cc]] {1=[a], 2=[bb, cc]}"));
}
#[test]
fn lambda_parameters_keep_their_type_in_blocks_with_generic_calls_and_conditionals() {
    compare_program(
        "lambda-parameters-keep-their-type-in-blo",
        r#"package demo;
        import java.util.*;
        class Main {
            static String name(long id, String x) { return "n" + id + x; }
            static List<String> names(Set<Long> ids, Map<Long, String> m) {
                List<String> out = new ArrayList<>();
                ids.stream().map(id -> {
                    String s = Objects.requireNonNull(m.get(id));
                    String t = s.isEmpty() ? s : null;
                    return name(id, t);
                }).forEach(out::add);
                return out;
            }

            record In(Long id, String type) {}
            record Out(Long id, String type, String status) {}
            static List<Out> conv(List<In> in, Map<Long, String> status) {
                return in.stream().map(p -> {
                    String k = Objects.requireNonNull(status.get(p.id()));
                    return new Out(p.id(), p.type(), k.isEmpty() ? null : k);
                }).toList();
            }
            public static void main(String[] args) throws Exception {
                System.out.println(names(new TreeSet<>(Set.of(1L, 2L)), Map.of(1L, "a", 2L, "")));
                System.out.println(conv(List.of(new In(1L, "t")), Map.of(1L, "k")));
            }
        }"#,
    );
}

#[test]
fn bound_method_reference_on_a_lambda_parameter_in_a_block() {
    compare_program(
        "bound-method-reference-on-a-lambda-param",
        r#"package demo;
        import java.util.*;
        import java.util.stream.Stream;
        class Main {
            record Zone(String nr, String name, int year) {
                boolean same(Zone prev) { return year == prev.year() + 1 && nr.equals(prev.nr()); }
                boolean sameName(Zone prev) { return name.equals(prev.name()); }
            }
            static List<Map.Entry<String, String>> a(Collection<Zone> now, Map<String, Zone> prev) {
                return now.stream().flatMap(z -> {
                    if (prev.values().stream().anyMatch(z::same)) {
                        return Stream.of(Map.entry(z.nr(), z.nr()));
                    }
                    List<String> named = prev.values().stream().filter(z::sameName).map(Zone::nr).distinct().toList();
                    return named.size() == 1 ? Stream.of(Map.entry(named.getFirst(), z.nr())) : Stream.empty();
                }).toList();
            }
            public static void main(String[] args) throws Exception {
                Zone a = new Zone("1", "x", 2000), b = new Zone("1", "x", 2001), c = new Zone("2", "x", 2001);
                System.out.println(a(List.of(b, c), Map.of("1", a)));
            }
        }"#,
    );
}

#[test]
fn nested_lambdas_with_conditional_arguments() {
    compare_program(
        "nested-lambdas-with-conditional-argument",
        r#"package demo;
        import java.util.*;
        class Main {
            static class Special {
                static final Map<Integer, Special> byNr = new HashMap<>();
                String name = "s";
                static boolean isSpecial(int nr) { return nr > 10; }
            }
            record Key(int nr) {
                static Key of(int nr) { return new Key(nr); }
                static Key of(Special s) { return new Key(1); }
            }
            record Code(int nr) {}
            record Info(Code code, String name, Long amount) {}
            static <T> T req(T t) { return t; }
            static class Sum {
                private final Map<Key, Map<Integer, Long>> sums = new HashMap<>();
                private final List<Integer> accounts = new ArrayList<>();
                private boolean negative = false;
                List<Info> a() {
                    return this.accounts.stream()
                        .flatMap(k -> {
                            Map<Integer, Long> m = this.sums.getOrDefault(Key.of(k), Collections.emptyMap());
                            return m.keySet().stream().map(nr ->
                                new Info(
                                    new Code(nr),
                                    Special.isSpecial(nr) ? req(Special.byNr.get(nr)).name : null,
                                    negative ? m.getOrDefault(nr, 0L) : m.getOrDefault(nr, 1L)
                                )
                            );
                        })
                        .toList();
                }
            }
            public static void main(String[] args) throws Exception {
                Sum sum = new Sum();
                sum.accounts.add(3);
                sum.sums.put(Key.of(3), new TreeMap<>(Map.of(5, 7L)));
                System.out.println(sum.a());
            }
        }"#,
    );
}

#[test]
fn generic_lambda_nested_in_a_generic_lambda_with_a_conditional_argument() {
    compare_program(
        "generic-lambda-nested-in-a-generic-lambd",
        r#"package demo;
        import java.util.*;
        import java.util.function.Function;
        import java.util.function.Predicate;
        import static java.util.Objects.requireNonNullElse;
        class Main {
            record Contact(String name) {}
            record Draft(String kind, Contact contact, boolean cash) {}
            record Holder(List<Draft> drafts) {}
            static <A, B> B ifPresent(A value, Function<A, B> mapper) {
                return value == null ? null : mapper.apply(value);
            }
            static <A, B> B ifPresentOr(A value, Function<A, B> mapper, B other) {
                return value == null ? other : mapper.apply(value);
            }
            static List<String> links(Holder h) {
                List<String> out = new ArrayList<>();
                ifPresent(h.drafts(), hu ->
                    out.addAll(
                        hu.stream()
                            .map(u -> u.kind() + ifPresentOr(u.contact(), k -> " to " + k.name(), u.cash() ? " (cash)" : ""))
                            .toList()
                    )
                );
                return out;
            }

            record Group(int rate, Map<String, Integer> parts) {
                int sum() { return rate; }
                int carry() { return 0; }
            }
            record Form(int sum, int rate, int carry, boolean open, List<String> all, List<String> some) {}
            static <T> List<T> filterList(Collection<T> in, Predicate<T> p) { return in.stream().filter(p).toList(); }
            static boolean can(int year) { return year > 0; }
            static List<Form> a(Map<String, List<Group>> byType, int year) {
                List<Form> forms = requireNonNullElse(byType.remove("S"), List.<Group>of())
                    .stream()
                    .map(g ->
                        new Form(
                            g.sum(),
                            g.rate,
                            g.carry(),
                            !g.parts.keySet().stream().allMatch(e -> e.length() > year),
                            new ArrayList<>(g.parts.keySet()),
                            can(year) ? filterList(g.parts.keySet(), e -> e.length() > year) : List.of()
                        )
                    )
                    .toList();
                return forms;
            }
            public static void main(String[] args) throws Exception {
                System.out.println(links(new Holder(List.of(new Draft("k", new Contact("c"), false), new Draft("l", null, true)))));
                Map<String, List<Group>> byType = new HashMap<>();
                byType.put("S", List.of(new Group(2, new TreeMap<>(Map.of("ab", 1, "abcd", 2)))));
                System.out.println(a(byType, 3));
            }
        }"#,
    );
}

#[test]
fn conditionals_in_arguments_of_calls_nested_in_generic_calls() {
    compare_program(
        "conditionals-in-arguments-of-calls-nested",
        r#"package demo;
        import java.util.HashMap;
        import java.util.LinkedHashMap;
        import java.util.List;
        import java.util.Map;
        class Main {
            static Map<String, Object> model(StringBuilder name, Long id) {
                Map<String, Object> m = new HashMap<>(Map.of("name", name.toString(), "created", id != null));
                return m;
            }

            record Line(String text, int code) {}
            static Line line(String text, int code) { return new Line(text, code); }
            static List<Line> lines(StringBuilder text, boolean vat) {
                return List.of(line(text.toString(), vat ? 1 : 2));
            }

            static Map<String, Object> copy(Map<String, Object> in) {
                Map<String, Object> out = new LinkedHashMap<>(in == null ? Map.of() : in);
                return out;
            }
            public static void main(String[] args) throws Exception {
                System.out.println(new java.util.TreeMap<>(model(new StringBuilder("n"), 1L)));
                System.out.println(lines(new StringBuilder("t"), true));
                System.out.println(copy(null) + " " + copy(Map.of("a", 1)));
            }
        }"#,
    );
}

#[test]
fn anonymous_diamond_argument_waits_for_the_target_type() {
    compare_program(
        "anonymous-diamond-argument-waits-for-the",
        r#"package demo;
        import java.util.Map;
        class Main {
            abstract static class Ref<T> {}
            static <T> T read(String json, Ref<T> ref) { return null; }
            static Map<String, String> load(StringBuilder json) {
                Map<String, String> m = read(json.toString(), new Ref<>() {});
                return m;
            }
            public static void main(String[] args) throws Exception {
                System.out.println(load(new StringBuilder("j")));
            }
        }"#,
    );
}

#[test]
fn anonymous_diamond_after_a_static_call_argument() {
    compare_program(
        "anonymous-diamond-after-a-static-call-ar",
        r#"package demo;
        import java.io.IOException;
        import java.nio.file.Files;
        import java.nio.file.Path;
        import java.util.Map;
        class Main {
            abstract static class Ref<T> {}
            static <T> T read(byte[] json, Ref<T> ref) { return null; }
            static int load(Path file) throws IOException {
                Map<String, Map<Long, Integer>> buckets = read(Files.readAllBytes(file), new Ref<>() {});
                return buckets.size();
            }
            public static void main(String[] args) throws Exception {
                System.out.println(new Ref<String>() {}.getClass().getGenericSuperclass());
            }
        }"#,
    );
}

#[test]
fn anonymous_diamond_nested_in_a_constructor_argument() {
    compare_program(
        "anonymous-diamond-nested-in-a-constructo",
        r#"package demo;
        import java.util.List;
        class Main {
            abstract static class Ref<T> {}
            record Source(long id, String text) {}
            record Info(long id, List<String> lines, String name) {}
            static <T> T read(String json, Ref<T> ref) { return null; }
            static Info info(Source s) {
                return new Info(s.id(), read(s.text(), new Ref<>() {}), "n");
            }
            public static void main(String[] args) throws Exception {
                System.out.println(info(new Source(1, "t")));
            }
        }"#,
    );
}

#[test]
fn entry_set_after_grouping_by_with_a_downstream_collector() {
    compare_program(
        "entry-set-after-grouping-by-with-a-downs",
        r#"package demo;
        import java.util.*;
        import java.util.stream.Stream;
        import static java.util.stream.Collectors.*;
        class Main {
            record Account(Long id, List<String> files) {
                Long getId() { return id; }
            }
            static Map<Long, List<String>> nonEmpty(List<Account> in) {
                return in.stream()
                    .collect(groupingBy(Account::getId, flatMapping(a -> a.files().stream(), toList())))
                    .entrySet()
                    .stream()
                    .filter(e -> !e.getValue().isEmpty())
                    .collect(toMap(Map.Entry::getKey, Map.Entry::getValue));
            }

            record Row(Long owner, String name) {
                Long getOwner() { return owner; }
            }
            record Out(Long owner, List<String> names) {}
            static List<Out> group(List<Row> rows) {
                return rows.stream()
                    .collect(groupingBy(Row::getOwner, mapping(r -> r.name(), toCollection(ArrayList::new))))
                    .entrySet()
                    .stream()
                    .map(e -> new Out(e.getKey(), e.getValue()))
                    .toList();
            }
            public static void main(String[] args) throws Exception {
                System.out.println(nonEmpty(List.of(new Account(1L, List.of("f")), new Account(2L, List.of()))));
                System.out.println(group(List.of(new Row(1L, "a"), new Row(1L, "b"))));
            }
        }"#,
    );
}

#[test]
fn block_lambda_selects_the_value_callback() {
    compare_program(
        "block-lambda-selects-the-value-callback",
        r#"package demo;
        import java.util.*;
        class Main {
            interface Callback<T, E extends Exception> { T run() throws E; }
            interface Effect<E extends Exception> { void run() throws E; }
            static <T, E extends Exception> T with(String user, Callback<T, E> c) throws E { return c.run(); }
            static <E extends Exception> void with(String user, Effect<E> c) throws E { c.run(); }
            record Info(boolean present, String id) {}
            static Info a(Map<Long, String> m) {
                return with("sys", () -> {
                    String s = m.get(1L);
                    return new Info(s != null, s == null ? null : s.trim());
                });
            }
            public static void main(String[] args) throws Exception {
                System.out.println(a(Map.of(1L, " x ")));
            }
        }"#,
    );
}

#[test]
fn void_block_lambda_selects_the_effect_callback() {
    compare_program(
        "void-block-lambda-selects-the-effect-cal",
        r#"package demo;
        import java.util.*;
        class Main {
            interface Callback<T, E extends Exception> { T run() throws E; }
            interface Effect<E extends Exception> { void run() throws E; }
            interface Repo<T> { T findOne(Long id); T findByKey(String key); }
            record Msg(Long id, String key) {}
            static <T, E extends Exception> T with(String user, Callback<T, E> c) throws E { return c.run(); }
            static <E extends Exception> void with(String user, Effect<E> c) throws E { c.run(); }
            static void a(Msg msg, Repo<String> repo, List<String> out) {
                with("sys", () -> {
                    String f = msg.id() != null ? repo.findOne(msg.id()) : msg.key() != null ? repo.findByKey(msg.key()) : null;
                    if (f == null) {
                        return;
                    }
                    out.add(f);
                });
            }
            public static void main(String[] args) throws Exception {
                List<String> out = new ArrayList<>();
                a(new Msg(1L, null), new Repo<>() {
                    public String findOne(Long id) { return "one" + id; }
                    public String findByKey(String key) { return key; }
                }, out);
                System.out.println(out);
            }
        }"#,
    );
}

#[test]
fn nested_generic_callbacks_returning_through_a_block_lambda() {
    compare_program(
        "nested-generic-callbacks-returning-throu",
        r#"package demo;
        import java.util.*;
        class Main {
            interface Callback<T, E extends Exception> { T run() throws E; }
            interface TxCallback<T> { T in(Object status); }
            record Inv(String due, boolean paid) {}
            static <T, E extends Exception> T with(Callback<T, E> c) throws E { return c.run(); }
            static <T> T execute(TxCallback<T> c) { return c.in(null); }
            static String item(String due, boolean done) { return due + done; }
            static List<String> a(List<Inv> invs) {
                return execute(status ->
                    with(() -> {
                        if (invs == null) {
                            return Collections.emptyList();
                        }
                        return invs.stream().map(i -> item(i.due(), i.paid() || i.paid())).toList();
                    })
                );
            }
            public static void main(String[] args) throws Exception {
                System.out.println(a(List.of(new Inv("d", true))) + " " + a(null));
            }
        }"#,
    );
}

#[test]
fn bounded_type_parameter_result_selects_the_overload() {
    compare_program(
        "bounded-type-parameter-result-selects-th",
        r#"package demo;
        class Main {
            static class Node {}
            static class Location {}
            static String get(Location location) { return "l"; }
            static String get(Node node) { return "n"; }
            static <T extends Node> T tree(Object value) { return null; }
            static String a(Object v) {
                return get(tree(v));
            }
            public static void main(String[] args) throws Exception {
                System.out.println(a("v"));
            }
        }"#,
    );
}

#[test]
fn nested_collector_lambdas_wait_for_the_enclosing_call() {
    compare_program(
        "inference-nested-collector-lambdas",
        r#"package demo;
        import static java.util.stream.Collectors.*;
        import java.util.*;
        import java.util.function.Function;
        import java.util.stream.Stream;
        class Main {
            static class Base { Long getId() { return 1L; } }
            static class Account extends Base { List<String> files() { return List.of("f"); } }
            static Map<Long, List<String>> inherited(List<Account> l) {
                return l.stream()
                    .collect(groupingBy(Base::getId, flatMapping(b -> b.files().stream(), toList())))
                    .entrySet().stream()
                    .collect(toMap(Map.Entry::getKey, Map.Entry::getValue));
            }
            static Map<String, Integer> identityKey(List<String> l) {
                var perKey = l.stream().collect(toMap(v -> v, v -> 1));
                return perKey;
            }
            static Map<Integer, Long> asArgument(Map<Integer, Long> m) {
                return Optional.of(m.entrySet().stream().collect(toMap(Map.Entry::getKey, Map.Entry::getValue))).get();
            }
            static String byValue(Map<Integer, String> m) {
                return m.entrySet().stream().collect(groupingBy(Map.Entry::getValue)).keySet().iterator().next().trim();
            }
            static String identityFunction(List<String> l) {
                return l.stream().collect(toMap(Function.identity(), x -> 1)).keySet().iterator().next().trim();
            }
            static Map<String, Long> counted(List<String> l) {
                return l.stream().collect(groupingBy(s -> s, counting())).entrySet().stream()
                    .filter(e -> e.getValue() > 1)
                    .collect(toMap(Map.Entry::getKey, Map.Entry::getValue));
            }
            @SafeVarargs
            static <T> Stream<T> concat(Stream<? extends T>... streams) {
                return Stream.of(streams).flatMap(s -> s);
            }
            static List<String> sorted(Stream<String> words) {
                return concat(words, Stream.empty()).sorted(Comparator.comparing(String::length)).toList();
            }
            public static void main(String[] args) {
                System.out.println(inherited(List.of(new Account())));
                System.out.println(identityKey(List.of("a")));
                System.out.println(asArgument(Map.of(1, 2L)));
                System.out.println(byValue(Map.of(1, " v ")));
                System.out.println(identityFunction(List.of(" k ")));
                System.out.println(counted(List.of("a", "a", "b")));
                System.out.println(sorted(Stream.of("bb", "a")));
            }
        }"#,
    );
}

#[test]
fn method_references_on_generic_and_super_types_in_collectors() {
    compare_program(
        "inference-collector-method-references",
        r#"package demo;
        import static java.util.stream.Collectors.*;
        import java.util.*;
        import java.util.stream.Stream;
        class Main {
            interface Callback<T, E extends Exception> { T call() throws E; }
            interface Effect<E extends Exception> { void run() throws E; }
            static <T, E extends Exception> T with(Callback<T, E> c) throws E { return c.call(); }
            static <E extends Exception> void with(Effect<E> c) throws E { c.run(); }
            static void send(Integer length, List<String> words) { System.out.println(length + " " + words); }
            static void grouped(List<String> s) {
                with(() -> {
                    s.stream().collect(groupingBy(CharSequence::length)).forEach(Main::send);
                });
            }
            static Map<String, String> copied(Stream<Map.Entry<String, String>> s) {
                return new HashMap<>(s.collect(toMap(Map.Entry::getKey, Map.Entry::getValue)));
            }
            record Pair<L, R>(L key, R value) implements Map.Entry<L, R> {
                public L getKey() { return key; }
                public R getValue() { return value; }
                public R setValue(R value) { throw new UnsupportedOperationException(); }
            }
            static String keyed(Stream<Pair<String, Integer>> s) {
                return s.collect(groupingBy(Pair::getKey)).keySet().iterator().next().trim();
            }
            public static void main(String[] args) {
                grouped(List.of("a", "b"));
                System.out.println(copied(Stream.of(Map.entry("k", "v"))));
                System.out.println(keyed(Stream.of(new Pair<>(" p ", 1))));
            }
        }"#,
    );
}

#[test]
fn generic_calls_in_variable_arity_position() {
    compare_program(
        "inference-varargs-generic-calls",
        r#"package demo;
        import java.util.*;
        import java.util.stream.Stream;
        class Main {
            @SafeVarargs
            static <T> Stream<T> concat(Stream<? extends T>... streams) {
                return Stream.of(streams).flatMap(s -> s);
            }
            static <T> int length(List<T>... values) { return values == null ? -1 : values.length; }
            static class Batch<X> {
                <T> int count(X... xs) { return xs == null ? -1 : xs.length; }
                <T extends X> String shape(T... xs) {
                    return xs == null ? "null" : xs.getClass().getName() + "/" + xs.length;
                }
                <T> String rows(T[]... rows) { return rows.getClass().getName() + "/" + rows.length; }
            }
            static <T> T id(T x) { return x; }
            static <A,R> R get(R x, java.util.function.Function<A,R> f) { return x; }
            static List<String> whole(String[] values) {
                return Arrays.asList(Objects.requireNonNull(values));
            }
            static List<String> conditional(Stream<String> words, boolean empty) {
                return concat(words, empty ? Stream.empty() : Stream.of("ccc"))
                    .sorted(Comparator.comparing(String::length))
                    .toList();
            }
            public static void main(String[] args) {
                Batch<String> batch = new Batch<>();
                System.out.println(batch.count(args.length == 0 ? id(null) : id(null)));
                System.out.println(batch.count(switch (args.length) { default -> id(null); }));
                for (boolean flag : new boolean[] {true, false}) {
                    System.out.println(batch.shape(flag ? id(null) : id(new String[] {"a", "b"})));
                }
                System.out.println(batch.rows(get(null, t -> null), get(null, t -> null)));
                System.out.println(batch.rows(switch (args.length) {
                    case 0 -> id(null);
                    default -> id(null);
                }, new String[] {"x"}));
                System.out.println(batch.shape(switch ((Object) args) {
                    case String[] array -> id(array);
                    default -> id(null);
                }));
                System.out.println(length(id(null)));
                System.out.println(length(get(null, t -> null)));
                System.out.println(length(get(null, t -> List.of("x")), List.of("y")));
                System.out.println(whole(new String[] {"a", "b"}));
                System.out.println(conditional(Stream.of("bb", "a"), false));
            }
        }"#,
    );
}

#[test]
fn wildcard_results_keep_fixed_arity_varargs_arrays() {
    compare_program(
        "inference-captured-varargs",
        r#"package demo;
        class Main {
            record Box<T>(T value) {}
            static <T> Box<? extends T> box(T x) { return new Box<>(x); }
            @SafeVarargs static <T> Box<T>[] tail(Box<T> first, Box<T>... rest) { return rest; }
            @SafeVarargs static <T> T[] values(Box<T> first, T... rest) { return rest; }
            static void check(Box<Integer>[] entries) {
                System.out.println(tail(box(1), entries) == entries);
                System.out.println(tail(box(2), (Box<Integer>[]) null) == null);
                System.out.println(tail(box(3), new Box<>(4))[0].value());
                System.out.println(tail(box(5)).length);
                String[] words = {"a", "b"};
                String[][] rows = values(box(words), words);
                System.out.println(rows.length == 1 && rows[0] == words);
            }
            public static void main(String[] args) { check(new Box[] {new Box<>(6)}); }
        }"#,
    );
}

#[test]
fn poly_switch_results_select_the_overload_in_their_scope() {
    compare_program(
        "inference-switch-varargs-overloads",
        r#"package demo;
        class Main {
            static <T> T id(T value) { return value; }
            static class Source { <T> T get() { return null; } }
            static <T> String pick(T... xs) { return "generic"; }
            static String pick(CharSequence... xs) {
                return xs == null ? "null" : xs.getClass().getName() + "/" + xs.length;
            }
            public static void main(String[] args) {
                for (int i = 0; i < 2; i++) {
                    System.out.println(pick(switch (i) {
                        case 0 -> id(null);
                        default -> id(new String[] {"a", "b"});
                    }));
                    System.out.println(pick(switch (i) {
                        case 0 -> id(null);
                        default -> id("s");
                    }));
                }
                Object obj = new Source();
                System.out.println(pick(switch (obj) {
                    case Source source -> source.get();
                    default -> null;
                }));
                System.out.println(pick(obj instanceof Source source ? source.get() : null));
            }
        }"#,
    );
}

#[test]
fn wildcard_capture_keeps_an_applicable_fixed_arity_array() {
    let source = r#"class Test {
    interface P<T> {}
    static <X> P<X> box(X x) { return null; }
    static <X> P<? super X> pen(X x) { return null; }
    @SafeVarargs static <X> void take(P<P<X>> p, X... rest) {}
    static void run(Integer[] ints) {
        take(box(pen(1)), ints);
        take(box(pen(1)), (Number[]) null);
        take(box(pen(1L)), ints);
    }
}"#;
    let diagnostics = compare_diagnostics(
        "nested-capture-fixed-arity",
        &[("Test.java", source)],
        &["-Werror"],
    );
    assert_eq!(
        diagnostics
            .matches("compiler.warn.inexact.non-varargs.call")
            .count(),
        2
    );
}

#[test]
fn an_unrelated_invocation_result_keeps_competing_generic_overloads() {
    let source = r#"class Test {
    interface L<T> {} interface R<T> {}
    record Both<T>(T value) implements L<T>, R<T> {}
    static <T> Both<T> both(T x) { return new Both<>(x); }
    static <T> Both<? extends T> cage(T x) { return both(x); }
    static <X> String pick(L<Both<X>> a, Object b, X x) { return "left"; }
    static <Y> String pick(Object a, R<Y> b, Y y) { return "right"; }
    static Object test() { return pick(both(cage(1)), both("s"), 1); }
}"#;
    let errors = compare_diagnostics("competing-generic-captures", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.err.ref.ambiguous"));
}

#[test]
fn overloads_share_nested_wildcard_results_across_arguments() {
    let output = compare_program(
        "inference-overloaded-nested-wildcards",
        r#"package demo;
class Main {
    record P<T>(T value) {}
    static <T> P<T> box(T value) { return new P<>(value); }
    static <T> P<? extends T> cage(T value) { return box(value); }
    static <X> String pick(P<P<X>> first, P<X> second, X x) { return "generic"; }
    static String pick(Object first, Object second, Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(box(cage(1)), cage(2), 3));
        System.out.println(pick(box(cage(1)), cage("s"), 3));
    }
}"#,
    );
    assert_eq!(output, b"generic\nobject\n");
}

#[test]
fn recursive_lower_bound_is_resolved_before_wildcard_capture() {
    let output = compare_program(
        "recursive-wildcard-lower",
        r#"package demo;
import java.util.List;
class Main {
    static <A extends Comparable<A>> A value() { return null; }
    static <T> List<? super T> box(T t) { return null; }
    static <T> T read(List<? super T> xs) { return null; }
    static <T> T first(T a, T b) { return a; }
    public static void main(String[] args) {
        String a = read(box(value()));
        String b = first(null, read(box(value())));
        System.out.println(a + ":" + b);
    }
}"#,
    );
    assert_eq!(output, b"null:null\n");
}

#[test]
fn wildcard_arguments_keep_their_shared_constraint() {
    let w = Workspace::new("shared-wildcard-lower");
    let source = w.0.join("Negative.java");
    let template = r#"import java.util.List;
class Negative {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <T> List<? super T> box(T x) { return null; }
    static <T> T read(List<? super T> x) { return null; }
    static <T> T both(List<? super T> x, List<? super T> y) { return null; }
    static <T extends CharSequence> T text(List<? super T> xs) { return null; }
    TARGET test(boolean flag) { return CALL; }
}"#;
    for (target, call) in [
        ("Runnable", r#"both(box(value()), box("s"))"#),
        ("Runnable", r#"read(flag ? box(value()) : box("s"))"#),
        ("Integer", "text(box(value()))"),
    ] {
        let program = template.replace("TARGET", target).replace("CALL", call);
        std::fs::write(&source, program).unwrap();
        let mut raw = ravac();
        raw.arg("-XDrawDiagnostics");
        for mut compiler in [common::jdk("javac"), ravac(), raw] {
            let result = compiler.arg(&source).output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{call}: {result:?}");
        }
    }
}

#[test]
fn nested_calls_preserve_wildcard_results_for_sibling_arguments() {
    compare_program(
        "inference-nested-wildcard-results",
        r#"package demo;
        class Main {
            record Box<T>(T value) {}
            static <T> Box<T> box(T value) { return new Box<>(value); }
            static <T> Box<? extends T> cage(T value) { return box(value); }
            static <T> T deep(Box<Box<T>> a, Box<T> b, T value) { return a.value().value(); }
            static <T> T triple(Box<Box<Box<T>>> a, Box<T> b, T value) {
                return a.value().value().value();
            }
            public static void main(String[] args) {
                System.out.println(deep(box(cage(1)), cage(2), 3).intValue());
                System.out.println(triple(box(box(cage("ab"))), cage("c"), "d").length());
            }
        }"#,
    );
}

#[test]
fn lambda_parameter_type_selects_the_overload_in_its_body() {
    let output = compare_program(
        "inference-lambda-parameter-overload",
        r#"package demo;
        import static java.util.stream.Collectors.*;
        import java.util.*;
        import java.util.function.BinaryOperator;
        class Main {
            static String kind(Object o) { return "Object"; }
            static String kind(String s) { return "String"; }
            static class Base { long id() { return 0; } }
            static class Sub extends Base { String k() { return "k"; } }
            static Map<String, Sub> smallest(List<Sub> l) {
                Map<String, Sub> m = l.stream()
                    .collect(toMap(s -> s.k(), s -> s, BinaryOperator.minBy(Comparator.comparing(Base::id))));
                return m;
            }
            static Map<String, List<Integer>> grouped(List<Map.Entry<String, Integer>> p) {
                return p.stream().collect(groupingBy(Map.Entry::getKey, mapping(Map.Entry::getValue, toList())));
            }
            public static void main(String[] args) {
                Map<String, String> map = new HashMap<>();
                map.putAll(List.of("x").stream().collect(toMap(i -> i, i -> kind(i))));
                System.out.println(map.get("x"));
                System.out.println(smallest(List.of(new Sub())).keySet());
                System.out.println(grouped(List.of(Map.entry("a", 1), Map.entry("a", 2))));
            }
        }"#,
    );
    assert!(output.starts_with(b"String\n"));
}

#[test]
fn implicit_lambda_result_and_yielded_call_follow_javac_types() {
    let output = compare_program(
        "inference-lambda-result-yield",
        r#"package demo;
        import java.lang.reflect.Method;
        import java.util.*;
        import java.util.function.*;
        class Main {
            static class B {}
            static class R extends B {}
            static <T> T exec(Supplier<? extends T> s) { return s.get(); }
            static <T> T read(Class<T> c) { return null; }
            @SuppressWarnings("unchecked")
            static <T extends CharSequence> T text(Object o) { return (T) o; }
            static B made() { return exec(() -> read(R.class)); }
            static <K, V> HashMap<K, V> mapOf(K k, V v) { return new HashMap<>(Map.of(k, v)); }
            static Map<String, List<String>> mapped() {
                return exec(() -> mapOf("a", new ArrayList<String>()));
            }
            static Object yielded(int k, Object o) {
                return switch (k) {
                    case 1 -> text(o);
                    default -> null;
                };
            }
            public static void main(String[] args) {
                made();
                mapped();
                List<String> results = new ArrayList<>();
                for (Method m : Main.class.getDeclaredMethods()) {
                    if (m.getName().startsWith("lambda$")) {
                        results.add(m.getReturnType().getSimpleName());
                    }
                }
                Collections.sort(results);
                try {
                    yielded(1, 42);
                    results.add("no cast");
                } catch (ClassCastException e) {
                    results.add("cast");
                }
                System.out.println(results);
            }
        }"#,
    );
    assert_eq!(output, b"[HashMap, R, cast]\n");
}

#[test]
fn generic_arguments_and_inexact_method_references_keep_their_own_types() {
    let output = compare_program(
        "inference-argument-own-type",
        r#"package demo;
        import java.util.*;
        import java.util.function.Function;
        class Main {
            static <T> T both(T a, List<T> b) { return a; }
            static <T> T first(List<T> l) { return l.get(0); }
            static <T> int size(Function<T, char[]> f, T t) { return f.apply(t).length; }
            interface Index<T> { T find(int n); T find(String s); }
            record Info(String s) {
                Info(StringBuilder b) { this("b"); }
                Info(Integer i) { this("i"); }
            }
            static <A, B> B evt(A v, Function<A, B> f) { return v == null ? null : f.apply(v); }
            public static void main(String[] args) {
                Map<String, List<String>> m = new HashMap<>(Map.of("k", List.of("x")));
                List<List<String>> lists = List.of(List.of("y"));
                Collection<String> c = both(m.get("k"), lists);
                Collection<String> d = both(first(lists), lists);
                Iterable<String> e = both(Objects.requireNonNull(m.get("k")), lists);
                Index<StringBuilder> index = new Index<>() {
                    public StringBuilder find(int n) { return null; }
                    public StringBuilder find(String s) { return new StringBuilder(s); }
                };
                Info info = evt(evt("o", o -> evt(o.trim(), index::find)), Info::new);
                System.out.println(c + " " + d + " " + e + " " + size(Character::toChars, 'a') + " " + info.s());
            }
        }"#,
    );
    assert_eq!(output, b"[x] [y] [x] 1 b\n");
}

/// javac itself overflows its stack somewhere above 1,400 calls, depending on the JIT.
#[test]
fn long_call_chains_and_deep_expressions_fit_on_the_stack() {
    let cases: String = (1..1800)
        .map(|i| format!("if (n == {i}) return {i}; else "))
        .collect();
    let source = format!(
        r#"package demo;
        import java.util.Optional;
        public class Main {{
            static int pick(int n) {{ {cases} return -1; }}
            public static void main(String[] args) {{
                var text = new StringBuilder(){};
                System.out.println(text.length());
                var mapped = Optional.of(1){};
                System.out.println(mapped.get());
                int n = args.length + 7;
                System.out.println({}n{});
                System.out.println(pick(1500));
            }}
        }}"#,
        r#".append("a")"#.repeat(3000),
        ".map(x -> x + 1)".repeat(3000),
        "(".repeat(3000),
        ")".repeat(3000),
    );
    let workspace = Workspace::new("long-call-chains");
    let file = workspace.0.join("Main.java");
    std::fs::write(&file, source).unwrap();
    let classes = workspace.0.join("classes");
    success(ravac().arg("-d").arg(&classes).arg(&file));
    assert_eq!(execute(&classes).stdout, b"3000\n3001\n7\n1500\n");
}

#[test]
fn excessive_call_nesting_reports_an_error_instead_of_aborting() {
    let workspace = Workspace::new("excessive-call-nesting");
    let file = workspace.0.join("Main.java");
    let depth = if cfg!(debug_assertions) { 8_192 } else { 24_576 };
    let source = format!(
        "class Main {{ double f(double x) {{ return {}x{}; }} }}",
        "Math.sqrt(1.0 + ".repeat(depth),
        ")".repeat(depth),
    );
    std::fs::write(&file, source).unwrap();
    // A parallel pass may be holding diagnostics until all bodies are filled.
    let result = ravac().env("RAVAC_JOBS", "4").arg(&file).output().unwrap();
    let errors = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{errors}");
    assert!(errors.contains("nested too deeply") || errors.contains("code too large"), "{errors}");
    assert!(!workspace.0.join("Main.class").exists());
}

#[test]
fn nested_numeric_calls_keep_type_probes_off_the_recursive_stack() {
    // Debug builds use substantially larger stack frames.
    let depth = if cfg!(debug_assertions) { 512 } else { 6144 };
    let source = format!(
        r#"package demo;
        public class Main {{
            static double compute(int n) {{ return {}n{}; }}
            public static void main(String[] args) {{
                System.out.println(compute(args.length));
            }}
        }}"#,
        "Math.sqrt(1.0 + ".repeat(depth),
        ")".repeat(depth),
    );
    let workspace = Workspace::new("nested-numeric-calls");
    let file = workspace.0.join("Main.java");
    std::fs::write(&file, source).unwrap();
    let classes = workspace.0.join("classes");
    success(ravac().arg("-d").arg(&classes).arg(&file));
    assert_eq!(execute(&classes).stdout, b"1.618033988749895\n");
}

#[test]
fn long_chains_of_nested_generic_calls_propagate_minimal_contexts() {
    // JDK-8046685: each nested call adds only the variables its result reaches.
    let chain = "and(even, ".repeat(48) + "even" + &")".repeat(48);
    let source = format!(
        r#"package demo;
public class Main {{
    interface Predicate<T, U> {{
        boolean apply(T t, U u);
    }}
    static <X1, X2> Predicate<X1, X2> and(Predicate<? super X1, ? super X2> first, Predicate<? super X1, ? super X2> second) {{
        return (x, y) -> first.apply(x, y) && second.apply(x, y);
    }}
    public static void main(String[] args) {{
        Predicate<Integer, Integer> even = (x, y) -> (x + y) % 2 == 0;
        Predicate<Integer, Integer> all = {chain};
        System.out.println(all.apply(1, 3) + " " + all.apply(1, 2));
    }}
}}"#
    );
    assert_eq!(
        compare_program("inference-minimal-nested-contexts", &source),
        b"true false\n"
    );
}

#[test]
fn overloaded_generic_calls_nested_through_lambdas_choose_like_javac() {
    // JDK-8078093: each level reuses the lifted inner chain and the enclosing inference.
    let mut chain = String::from("\"end\"");
    for i in 0..24 {
        let arg = ["\"s\"", "1", "new StringBuilder()"][i % 3];
        chain = format!("m({arg}, () -> {chain})");
    }
    let source = format!(
        r#"package demo;
import java.util.concurrent.Callable;
public class Main {{
    static StringBuilder trace = new StringBuilder();
    static <Z extends CharSequence> Z m(CharSequence t, Callable<Z> c) throws Exception {{
        trace.append('c');
        return c.call();
    }}
    static <Z> Z m(Object o, Callable<Z> c) throws Exception {{
        trace.append('o');
        return c.call();
    }}
    public static void main(String[] args) throws Exception {{
        String s = {chain};
        System.out.println(s + " " + trace);
    }}
}}"#
    );
    assert_eq!(
        compare_program("inference-nested-lambda-overloads", &source),
        b"end coccoccoccoccoccoccoccoc\n"
    );
}

#[test]
fn nested_suppliers_preserve_the_result_after_reusing_lifted_bounds() {
    let source = format!(
        r#"package demo;
        import java.util.function.Supplier;
        public class Main {{
            static <T> T get(Supplier<T> source) {{ return source.get(); }}
            public static void main(String[] args) {{
                System.out.println({}"abc"{}.length());
            }}
        }}"#,
        "get(() -> ".repeat(160),
        ")".repeat(160),
    );
    let workspace = Workspace::new("nested-supplier-bounds");
    let file = workspace.0.join("Main.java");
    std::fs::write(&file, source).unwrap();
    // javac can exhaust its default stack while attributing these lambdas.
    let mut reference = common::jdk("javac");
    reference.arg("-J-Xss8m");
    for (mut compiler, name) in [(reference, "reference"), (ravac(), "ours")] {
        let out = workspace.0.join(name);
        std::fs::create_dir(&out).unwrap();
        success(compiler.args(["--release", "21", "-d"]).arg(&out).arg(&file));
        assert_eq!(execute(&out).stdout, b"3\n");
    }
}

#[test]
fn deeply_nested_generic_calls_infer_from_the_innermost_argument() {
    let nested = |inner: &str| format!("{}{inner}{}", "compute(".repeat(17), ")".repeat(17));
    let source = format!(
        r#"package demo;
        import java.util.*;
        public class Main {{
            static <T> Set<T> compute(Set<T> t) {{ return t; }}
            static <T> T join(Set<T> a, Set<T> b) {{ return b.iterator().next(); }}
            public static void main(String[] args) {{
                System.out.println(join({}, {}).length());
            }}
        }}"#,
        nested("new HashSet<>()"),
        nested("new HashSet<String>(List.of(\"abc\"))"),
    );
    assert_eq!(compare_program("inference-deep-nesting", &source), b"3\n");
}

#[test]
fn thrown_variables_choose_an_unchecked_type_below_every_upper_bound() {
    let output = compare_program(
        "inferred-runtime-exception",
        r#"package demo;
import java.io.Serializable;
class Main {
    static <E extends Throwable> E read(Class<? super E> input) throws E { return null; }
    static String kind(RuntimeException e) { return "unchecked"; }
    static String kind(Throwable e) { return "checked"; }
    public static void main(String[] args) {
        var inferred = read(Serializable.class);
        System.out.println(kind(inferred));
    }
}"#,
    );
    assert_eq!(output, b"unchecked\n");
}

#[test]
fn sibling_generic_invocations_share_their_result_constraints() {
    let work = common::Workspace::new("sibling-generic-calls");
    let api = work.0.join("Api.java");
    std::fs::write(
        &api,
        r#"import java.util.*;
import java.util.function.*;
class Api {
    static <I,O> Iterator<O> join(Iterable<I> xs, Function<I,Iterator<O>> f) {
        Iterator<I> items = xs.iterator();
        return items.hasNext() ? f.apply(items.next()) : Collections.emptyIterator();
    }
    static <I,O> Iterator<O> wide(Iterable<? extends I> xs, Function<? super I, ? extends Iterator<? extends O>> f) {
        return Collections.emptyIterator();
    }
}"#,
    )
    .unwrap();
    common::success(
        common::jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&work.0)
            .arg(api),
    );
    let client = work.0.join("Client.java");
    let prelude = r#"import java.util.*;
import java.util.function.*;
class Client {
    static String pick(Iterator<?> x) { return "iterator"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {"#;
    for (body, valid) in [
        (
            r#"Iterator<?> x = Api.join(List.of(), Function.identity());
            var y = Api.join(Collections.emptyList(), Function.identity());
            var wide = Api.wide(List.of(), Function.identity());
            System.out.println(pick(x) + pick(y) + pick(wide));
            System.out.println(Api.join(List.of(Collections.emptyIterator()), Function.identity()).hasNext());
            System.out.println(Api.join(List.of(List.of("ok").iterator()), Function.identity()).next());"#,
            true,
        ),
        (
            "Object x = Api.join(List.of(1), Function.identity());",
            false,
        ),
        (
            "Object x = Api.join(List.of(), Function.<String>identity());",
            false,
        ),
    ] {
        std::fs::write(&client, format!("{prelude}{body} }} }}")).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let result = compiler
                .args(["--release", "21", "-cp"])
                .arg(&work.0)
                .arg("-d")
                .arg(&work.0)
                .arg(&client)
                .output()
                .unwrap();
            assert_eq!(
                result.status.code(),
                Some(if valid { 0 } else { 1 }),
                "{body}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            if valid {
                let output = common::success(
                    common::jdk("java")
                        .args(["-Xverify:all", "-cp"])
                        .arg(&work.0)
                        .arg("Client"),
                );
                assert_eq!(output.stdout, b"iteratoriteratoriterator\nfalse\nok\n");
            }
        }
    }
}

#[test]
fn binary_callback_keeps_its_checked_exception_bound() {
    let work = common::Workspace::new("binary-callback-throws");
    let api = work.0.join("Api.java");
    std::fs::write(
        &api,
        r#"interface Action<E extends Throwable> { void run() throws E; }
interface Producer<E> { E get(); }
interface Mapper<S,E> { E apply(S value); }
class Api<X extends Throwable> {
    static <T> T nothing() { return null; }
    static <E extends S,S extends Exception & java.io.Serializable> E read(Producer<E> f) throws E { return f.get(); }
    static <E extends S,S extends Exception & java.io.Serializable> E map(Mapper<S,E> f) throws E { return null; }
    static void only(RuntimeException e) {}
    static <E extends S,S extends java.io.IOException> E overloaded(Producer<E> f, Class<S> c) throws E { return f.get(); }
    static RuntimeException overloaded(Object a, Object b) { return null; }
    <E extends X> E call(Action<E> r) throws E { r.run(); return null; }
    static void io() throws java.io.IOException {}
}"#,
    )
    .unwrap();
    let lib = work.0.join("lib");
    common::success(
        common::jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&lib)
            .arg(api),
    );
    let client = work.0.join("Client.java");
    for (body, valid) in [
        ("a.call(() -> {})", true),
        ("a.call(() -> Api.io())", false),
        ("a.call(Api::io)", false),
        ("Api.read(() -> null)", true),
        ("Api.read(Api::nothing)", false),
        ("Api.only(Api.map(x -> null))", true),
        ("Api.only(Api.map(x -> x))", false),
        (
            "try { RuntimeException v = Api.overloaded(() -> null, java.io.IOException.class); } catch (Throwable e) {}",
            false,
        ),
        (
            "try { java.io.IOException v = Api.overloaded(() -> null, java.io.IOException.class); } catch (java.io.IOException e) {}",
            true,
        ),
        (
            "try { RuntimeException v = Api.overloaded(Api::nothing, Throwable.class); } catch (Throwable e) {}",
            false,
        ),
        (
            "RuntimeException v = Api.overloaded((Object) null, Throwable.class)",
            true,
        ),
    ] {
        std::fs::write(
            &client,
            format!("class Client {{ void run(Api<? super RuntimeException> a) {{ {body}; }} }}"),
        )
        .unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler
                .args(["--release", "21", "-cp"])
                .arg(&lib)
                .arg("-d")
                .arg(&work.0)
                .arg(&client)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(if valid { 0 } else { 1 }),
                "{body}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn nested_call_preserves_the_inferred_throws_bound() {
    let source = r#"import java.io.IOException;
        import java.sql.SQLException;
        class Main {
            interface Pair<T, E extends Exception> {}
            static <T, E extends Exception> T read(Pair<T, E> x) throws IOException, E { return null; }
            static <T> T any() { return null; }
            static <T> void use(T value) {}
            static <T, E extends Exception> Pair<T, E> pair() { return null; }
            void ok() throws IOException { use(read(any())); String s = read(any()); }
            void unconstrained() throws IOException { read(pair()); }
            void missing() { use(read(any())); }
            void checked(Pair<String, SQLException> p) throws IOException { use(read(p)); }
        }"#;
    let diagnostics = compare_diagnostics("inferred-throws-bound", &[("Main.java", source)], &[]);
    assert!(diagnostics.contains("java.io.IOException"));
    assert!(diagnostics.contains("java.sql.SQLException"));
}

#[test]
fn wildcard_overloads_infer_specificity_from_the_candidates() {
    let output = compare_program(
        "inference-specificity-wildcards",
        r#"package demo;
        class Main {
            interface Parent<T> {}
            interface Child<T> extends Parent<T> {}
            interface Box<T> {}
            interface SubBox<T> extends Box<T> {}

            interface Action extends Runnable {}

            static <T> int flat(Parent<? extends T> x) { return 1; }
            static int flat(Child<?> x) { return 2; }
            static int nested(SubBox<Child<?>> x) { return 3; }
            static <T> int nested(Box<? extends Parent<? extends T>> x) { return 4; }

            static <T> int withAction(Runnable a, Parent<? extends T> x) { return 5; }
            static int withAction(Action a, Child<?> x) { return 6; }

            static <V> int spread(V... values) { return 7; }
            static int spread(Number... values) { return 8; }

            public static void main(String[] args) {
                Child<?> child = null;
                SubBox<Child<?>> box = null;
                System.out.println(flat(child));
                System.out.println(nested(box));
                System.out.println(withAction(() -> {}, child));
                System.out.println(Main.<Integer>spread(null));
            }
        }"#,
    );
    assert_eq!(output, b"2\n3\n6\n8\n");
}

#[test]
fn wildcard_specificity_requires_all_parameters_to_match() {
    let diagnostics = compare_diagnostics(
        "inference-specificity-wildcards-ambiguous",
        &[(
            "Test.java",
            r#"class Test {
            interface P<X> {}
            interface C<X> extends P<X> {}
            static <T extends Number> void choose(P<? extends T> arg, String value) {}
            static void choose(C<?> arg, Object value) {}
            static void test(C<Integer> child) { choose(child, "x"); }
        }"#,
        )],
        &[],
    );
    assert!(diagnostics.contains("compiler.err.ref.ambiguous"));
}

#[test]
fn nested_lambda_uses_the_most_specific_overload_before_typing_its_body() {
    let output = compare_program(
        "nested-lambda-overload",
        r#"package demo;
import java.util.function.Supplier;
import java.util.function.UnaryOperator;
class Main {
    static class B { B value() { return this; } }
    static <T> T apply(UnaryOperator<T> f) { return null; }
    static <T> T join(UnaryOperator<T> f, Supplier<T> s) { return f.apply(s.get()); }
    static String pick(Object o) { return "Object"; }
    static String pick(B b) { return "B"; }
    static String name(String s) { return "String"; }
    static String name(Object o) { return "Object"; }
    public static void main(String[] args) {
        System.out.println(pick(apply(x -> x.value())));
        System.out.println(name(join(x -> x, String::new)));
    }
}"#,
    );
    assert_eq!(output, b"B\nString\n");
}

#[test]
fn cyclic_capture_rejects_only_the_inapplicable_overload() {
    let output = common::compare_program(
        "cyclic-capture-overload",
        r#"package demo;
import java.util.function.Function;
public class Main {
    static class Pair<A,B> {
        final String choice;
        Pair(String choice) { this.choice = choice; }
    }
    static <I> Function<I,? super I> lower() { return i -> i; }
    static <I> Function<I,I> id() { return i -> i; }
    static <A,B> Pair<A,B> choose(A s, Function<? super A,? extends B> cb) { return new Pair<>("function"); }
    static <A> Pair<A,Object> choose(A s, Object cb) { return new Pair<>("object"); }
    static <X,Y> String array(Function<? super X,? extends Y> f, X... xs) { return "fixed"; }
    static String array(Object f, Object xs) { return "object"; }
    static <X,Y> String tail(X x, Function<? super X, ? extends Y> f, java.util.function.Supplier<String>... more) {
        return more[0].get();
    }
    static String tail(Object x, Object f, Object more) { return "object"; }
    public static void main(String[] args) {
        Pair<String,Object> a = choose("s", args.length == 0 ? lower() : id());
        var b = choose("s", switch (args.length) { case 0 -> id(); default -> lower(); });
        Pair<String,Object> c = choose("s", args.length == 0 ? Main.<String>lower() : id());
        String d = array(args.length == 0 ? lower() : id(), new Object[0]);
        String e = array(args.length == 0 ? lower() : id(), new String[0]);
        String f = tail("s", args.length == 0 ? Main.<String>lower() : id(), () -> "tail");
        System.out.println(a.choice + "/" + b.choice + "/" + c.choice + "/" + d + "/" + e + "/" + f);
    }
}"#,
    );
    assert_eq!(output, b"object/object/function/fixed/object/tail\n");
}

#[test]
fn wildcard_function_targets_follow_conditional_and_switch_results() {
    let out = common::compare_program(
        "inference-branch-function-target",
        r#"package demo;
import java.util.List;
import static java.util.stream.Collectors.joining;
public class Main {
    String name() { return "full"; }
    String name(boolean ignored) { return "other"; }
    String shortName() { return "short"; }
    String render(List<Main> values, boolean full) {
        return values.stream().map(full ? Main::name : Main::shortName).collect(joining(","));
    }
    String renderSwitch(List<Main> values, int mode) {
        return values.stream().map(switch (mode) {
            case 0 -> Main::name;
            default -> Main::shortName;
        }).collect(joining(","));
    }
    public static void main(String[] args) {
        Main m = new Main();
        List<Main> values = List.of(m, m);
        System.out.println(m.render(values, false) + "/" + m.renderSwitch(values, 0));
    }
}"#,
    );
    assert_eq!(out, b"short,short/full,full\n");
}

#[test]
fn conditional_function_arguments_keep_their_own_constraints() {
    let workspace = common::Workspace::new("inference-branch-external-wildcard");
    let source = workspace.0.join("C.java");
    let template = r#"class C {
        interface F<T> { void apply(T value); }
        static void take(long value) {}
        static <T> F<? super T> select(F<? super T> f) { return f; }
        F<? super Integer> test(boolean b, F<? super Integer> other) {
            return select(ARGUMENT);
        }
    }"#;
    for argument in ["b ? C::take : C::take", "b ? C::take : other"] {
        std::fs::write(&source, template.replace("ARGUMENT", argument)).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler.arg(&source).output().unwrap();
            assert!(!output.status.success(), "{argument}");
        }
    }
}

#[test]
fn varargs_use_the_element_type_for_erased_method_results() {
    let output = compare_program(
        "varargs-erased-result",
        r#"package demo;
import java.util.List;
class Main {
    @SuppressWarnings("unchecked")
    static <T> List<T> list(T hint) { return (List<T>) List.of(42); }
    static void print(Object... values) { System.out.println(values[1].getClass().getSimpleName()); }
    public static void main(String[] args) { print("first", list("").get(0)); }
}"#,
    );
    assert_eq!(output, b"Integer\n");
}

#[test]
fn explicit_type_arguments_target_nested_generic_calls() {
    let output = compare_program(
        "explicit-nested-invocations",
        r#"package demo;
import java.util.function.UnaryOperator;
class Main {
    static class B { B self() { return this; } }
    static <T> T id(T x) { return x; }
    static <T> T single(UnaryOperator<T> f) { return null; }
    static Object mix(Object x) { return x; }
    static B mix(B x) { return x; }
    static String pick(Object x) { return "Object"; }
    static String pick(B x) { return "B"; }
    static <Q extends B> String run() { return pick(Main.<Q>id(single(x -> x))); }
    public static void main(String[] args) {
        System.out.println(pick(Main.<B>id(single(x -> x.self()))));
        System.out.println(pick(Main.<B>id(single(Main::mix))));
        System.out.println(run());
    }
}"#,
    );
    assert_eq!(output, b"B\nB\nB\n");
}

#[test]
fn nested_method_reference_uses_the_enclosing_overload_target() {
    let output = compare_program(
        "nested-reference-overload",
        r#"package demo;
class Main {
    interface F<T> { T run(T value); }
    static class B {}
    static B mixed(B value) { return value; }
    static Object mixed(Object value) { return value; }
    @SafeVarargs static <T> T apply(F<T>... fs) { return null; }
    static String pick(B value) { return "B"; }
    static String pick(Object value) { return "Object"; }
    static <T> T value(java.util.function.Supplier<T> s) { return s.get(); }
    static <T> T none() { return null; }
    static Integer number() { return 1; }
    static String boxed(Object x) { return "Object"; }
    static String boxed(int x) { return "int"; }
    public static void main(String[] args) {
        System.out.println(pick(apply(Main::mixed)));
        System.out.println(boxed(args.length > 0 ? value(Main::none) : value(Main::number)));
        System.out.println(boxed(switch (args.length) {
            case 0 -> value(Main::number);
            default -> value(Main::none);
        }));
    }
}"#,
    );
    assert_eq!(output, b"B\nObject\nObject\n");
}

#[test]
fn nested_inexact_reference_defers_overload_choice() {
    let source = r#"class Test {
    interface F<T> { T run(T value); }
    static class B {}
    static class C {}
    static B mixed(B value) { return value; }
    static Object mixed(Object value) { return value; }
    static <T> T apply(F<T> f) { return null; }
    static void pick(B value) {}
    static void pick(C value) {}
    void run() { pick(apply(Test::mixed)); }
}"#;
    let diagnostics =
        compare_diagnostics("nested-reference-ambiguous", &[("Test.java", source)], &[]);
    assert!(diagnostics.contains("compiler.err.ref.ambiguous"));
}

#[test]
fn branch_lambda_inputs_are_fixed_before_typing_the_other_branch() {
    let source = r#"class Test {
    interface F<I,R> { R get(I x); }
    static <I,R> void take(F<I,R> f) {}
    static <I,R> void other(F<I,R> f, int n) {}
    @SafeVarargs static <I,R> void spread(F<I,R> f, F<I,R>... tail) {}
    static String exact(String s) { return s; }
    static void test(boolean flag, F<String,String> f) {
        take(flag ? x -> null : f);
        take(flag ? f : x -> null);
        take((String x) -> flag ? y -> null : f);
        other(flag ? x -> null : f, "bad");
        spread(flag ? Test::exact : f, (String x) -> (String y) -> y);
    }
}"#;
    let errors = compare_diagnostics("branch-lambda-inputs", &[("Test.java", source)], &[]);
    assert!(errors.contains("Test.F<java.lang.Object,R>"));
}

#[test]
fn branch_lambdas_use_the_other_arguments_including_varargs() {
    let output = compare_program(
        "branch-lambda-valid",
        r#"package demo;
class Main {
    interface F<I,R> { R get(I x); }
    static <I,R> void use(I input, F<I,R> f) { System.out.println(f.get(input)); }
    @SafeVarargs static <I,R> void spread(F<I,R>... fs) {
        System.out.println(fs[0].get(null));
    }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        F<String,Integer> length = String::length;
        F<Object,String> name = ignored -> "typed";
        use("abc", flag ? x -> x.length() : length);
        spread(flag ? x -> "implicit" : name);
        spread(flag ? name : x -> "implicit");
    }
}"#,
    );
    assert_eq!(output, b"3\nimplicit\ntyped\n");
}

#[test]
fn a_branch_cannot_supply_its_own_functional_target_variable() {
    let source = r#"class Test {
    interface F { boolean get(); }
    static boolean ok() { return true; }
    static boolean ok(int n) { return false; }
    static <T> void one(T a) {}
    static <T> void two(T a, T b) {}
    static <T> void other(T a, int b) {}
    static <T> void linked(T a, T b, int n) {}
    void test(boolean p, F good) {
        one(p ? Test::ok : good);
        one(p ? good : () -> true);
        one(switch (p ? 1 : 0) { case 1 -> good; default -> Test::ok; });
        two(() -> true, p ? Test::ok : good);
        two(p ? Test::ok : good, () -> true);
        other(p ? Test::ok : good, "bad");
        linked(() -> true, p ? Test::ok : good, "bad");
    }
}"#;
    let errors = compare_diagnostics(
        "unconstrained-functional-branch",
        &[("Test.java", source)],
        &[],
    );
    assert!(errors.contains("compiler.misc.not.a.functional.intf: java.lang.Object"));
}

#[test]
fn a_sibling_argument_or_invocation_target_can_supply_a_functional_type() {
    let output = compare_program(
        "functional-variable-arguments",
        r#"package demo;
class Main {
    interface F { String get(); }
    static <T> T first(T a, T b) { return a; }
    @SafeVarargs static <T> T spread(T... xs) { return xs[0]; }
    static <T> T id(T x) { return x; }
    static String run(boolean flag) {
        F f = () -> "f";
        Object a = first(flag ? () -> "a" : f, f);
        Object b = spread(flag ? () -> "b" : f, f);
        Object c = spread(f, flag ? () -> "c" : f);
        F d = id(flag ? () -> "d" : f);
        return ((F) a).get() + ((F) b).get() + ((F) c).get() + d.get();
    }
    public static void main(String[] args) { System.out.println(run(true) + "/" + run(false)); }
}"#,
    );
    assert_eq!(output, b"abfd/ffff\n");
}

#[test]
fn nested_callback_results_are_checked_against_the_selected_overload() {
    compare_diagnostics(
        "selected-overload-callback-result",
        &[(
            "Test.java",
            r#"import java.util.function.Function;
class Test {
    static <R> R map(Function<String,R> f) { return f.apply("4"); }
    static void pick(int arg) {}
    static void pick(double arg) {}
    static void text(String arg) {}
    static void text(Object arg) {}
    static void rest(String x, int... xs) {}
    static void rest(String x, double... xs) {}
    static void test() {
        pick(map(s -> Double.valueOf(s)));
        text(map(s -> new StringBuilder(s)));
        rest("", map(s -> Double.valueOf(s)), map(s -> Double.valueOf(s)));
    }
}"#,
        )],
        &[],
    );
    let output = compare_program(
        "selected-overload-callback-evidence",
        r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <R> R map(Function<String,R> f) { return f.apply("4"); }
    static <T,R> R merge(Function<T,R> a, Function<T,R> b) { return a.apply(null); }
    static String pick(int x) { return "int"; }
    static String pick(double x) { return "double"; }
    static <A> String pick(List<A> xs, A value) { return "list"; }
    static String pick(Object xs, Object value) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(map((String s) -> Double.valueOf(s))));
        System.out.println(pick(map(s -> Integer.valueOf(s))));
        System.out.println(pick(map(Double::parseDouble)));
        pick(merge(x -> List.of(1), y -> List.of("s")), "s");
    }
}"#,
    );
    assert_eq!(output, b"double\nint\ndouble\n");
}

#[test]
fn branched_callback_results_are_checked_against_the_selected_overload() {
    compare_diagnostics(
        "selected-overload-branch-callback",
        &[(
            "Test.java",
            r#"import java.util.function.Function;
class Test {
    static <R> R map(Function<String,R> f) { return f.apply("4"); }
    static void pick(int value) {}
    static void pick(double value) {}
    static Double read(String s) { return Double.valueOf(s); }
    static void text(Object value) {}
    static void text(String value) {}
    static void bad(boolean p, int n) {
        pick(map(p ? s -> 2.0 : (String s) -> 2.0));
        pick(map(switch (n) { case 1 -> Test::read; default -> s -> 2.0; }));
        text(map(switch (n) { case 0 -> { int k = n + 1; yield s -> k; } default -> s -> k; }));
    }
}"#,
        )],
        &[],
    );
    let result = compare_program(
        "selected-overload-branch-callback-runtime",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <R> R map(Function<String,R> f) { return f.apply("4"); }
    static String pick(int x) { return "int"; }
    static String pick(double x) { return "double"; }
    static Double read(String s) { return Double.valueOf(s); }
    public static void main(String[] args) {
        boolean p = args.length == 0;
        System.out.println(pick(map(p ? (String s) -> 2.0 : Main::read)));
        System.out.println(pick(map(switch (args.length) { case 0 -> Main::read; default -> (String s) -> 3.0; })));
        System.out.println(pick(map(switch (args.length) { case 0 -> s -> 1; default -> s -> 2; })));
    }
}"#,
    );
    assert_eq!(result, b"double\ndouble\nint\n");
}

#[test]
fn captured_arguments_keep_the_target_of_inherited_binary_overloads() {
    let work = common::Workspace::new("binary-overload-capture");
    let base = work.0.join("Base.java");
    let main = work.0.join("Main.java");
    let classes = work.0.join("classes");
    std::fs::write(&base, r#"import java.util.function.Function;
class Base {
    record Pair<A,B>(String choice) {}
    <I> Function<I,? super I> lower() { return i -> i; }
    <I> Function<I,I> id() { return i -> i; }
    <A,B> Pair<A,B> marked(A seed, String tag, Function<? super A,? extends B> f) { return new Pair<>("string"); }
    <A,B> Pair<A,B> marked(A seed, Object tag, Function<? super A,? extends B> f) { return new Pair<>("object"); }
}"#).unwrap();
    std::fs::write(
        &main,
        r#"class Main extends Base {
    public static void main(String[] args) { new Main().run(args.length == 0); }
    void run(boolean flag) {
        Pair<String,Object> p = marked("a", "tag", flag ? this.<String>lower() : id());
        System.out.println(p.choice());
    }
}"#,
    )
    .unwrap();
    common::success(common::jdk("javac").arg("-d").arg(&classes).arg(base));
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        common::success(
            compiler
                .arg("-cp")
                .arg(&classes)
                .arg("-d")
                .arg(&classes)
                .arg(&main),
        );
        let run = common::success(
            common::jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&classes)
                .arg("Main"),
        );
        assert_eq!(run.stdout, b"string\n");
    }
}

#[test]
fn overload_specificity_ignores_independent_recursive_bounds() {
    let output = compare_program(
        "specificity-independent-recursive-bounds",
        r#"package demo;
class Parent {
    String pick(String s) { return "specific"; }
}
class Main extends Parent {
    <T extends Comparable<T>> String pick(Object o) { return "generic"; }
    public static void main(String[] args) {
        Main m = new Main();
        System.out.println(m.pick("x"));
        System.out.println(m.pick(new Object()));
    }
}"#,
    );
    assert_eq!(output, b"specific\ngeneric\n");
}

#[test]
fn nested_wildcard_capture_keeps_constraints_from_other_type_arguments() {
    let diagnostics = common::compare_diagnostics(
        "nested-capture-sibling",
        &[(
            "C.java",
            r#"
import java.util.Map;
class C {
    static class Box<T> {}
    static <S> Map<S, ? extends Box<S>> make(S value) { return null; }
    static <T> void accept(Map<T, ? extends Box<T>> boxes) {}
    void test() { accept(make("value")); }
}"#,
        )],
        &[],
    );
    assert!(diagnostics.is_empty());
}

#[test]
fn nested_generic_calls_join_inference_when_the_target_guess_does_not_fit() {
    compare_class_files(
        "inference-nested-call-target-guess",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
import java.util.function.Predicate;
public class Main<R, V> {
    static <T> Predicate<T> in(Collection<? extends T> c) { return c::contains; }
    static <T> Predicate<T> not(Predicate<T> p) { return p.negate(); }
    final List<Map.Entry<R, V>> entries = new ArrayList<>();
    boolean removeIf(Predicate<? super Map.Entry<R, V>> p) { return entries.removeIf(p); }
    boolean retainAll(Collection<?> c) { return removeIf(not(in(c))); }
    static boolean number(Predicate<? super Number> p) { return p.test(1); }
    public static void main(String[] args) {
        Main<String, Integer> m = new Main<>();
        m.entries.add(Map.entry("a", 1));
        m.entries.add(Map.entry("b", 2));
        System.out.println(m.retainAll(List.of(Map.entry("a", 1))) + " " + m.entries);
        Predicate<? super Number> p = not(in(List.of("x")));
        System.out.println(p.test(2) + " " + number(not(in(Set.of("y")))));
    }
}"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn nested_calls_join_inference_despite_captured_guesses_and_overloads() {
    let output = compare_program(
        "inference-nested-capture-overload",
        r#"package demo;
import java.util.*;
import java.util.Map.Entry;
import java.util.function.Function;
public class Main<K, V1, V2> {
    interface Transformer<K, V1, V2> { V2 apply(K k, V1 v); }
    static <F, T> Iterator<T> transform(Iterator<F> it, Function<? super F, ? extends T> f) {
        List<T> out = new ArrayList<>();
        it.forEachRemaining(e -> out.add(f.apply(e)));
        return out.iterator();
    }
    static <K, V1, V2> Function<Entry<K, V1>, Entry<K, V2>> entries(
            Transformer<? super K, ? super V1, V2> t) {
        return e -> Map.entry(e.getKey(), t.apply(e.getKey(), e.getValue()));
    }
    final Map<K, V1> from;
    final Transformer<? super K, ? super V1, V2> transformer;
    Main(Map<K, V1> from, Transformer<? super K, ? super V1, V2> transformer) {
        this.from = from;
        this.transformer = transformer;
    }
    Iterator<Entry<K, V2>> iterator() {
        return transform(from.entrySet().iterator(), entries(transformer));
    }
    static final class Indexed<E> {
        final Iterator<E> iterator;
        final int index;
        Indexed(Iterator<E> iterator, int index) { this.iterator = iterator; this.index = index; }
    }
    interface Peeking<E> extends Iterator<E> {}
    static <T> Peeking<T> peeking(Iterator<? extends T> it) {
        return new Peeking<T>() {
            public boolean hasNext() { return it.hasNext(); }
            public T next() { return it.next(); }
        };
    }
    static <T> Peeking<T> peeking(Peeking<T> it) { return it; }
    static <T> Queue<Indexed<T>> merge(Iterable<? extends Iterator<? extends T>> iterators) {
        Queue<Indexed<T>> queue = new ArrayDeque<>();
        int index = 0;
        for (Iterator<? extends T> iterator : iterators) {
            queue.add(new Indexed<>(peeking(iterator), index++));
        }
        return queue;
    }
    public static void main(String[] args) {
        Map<String, Integer> map = new TreeMap<>(Map.of("a", 1, "b", 2));
        Main<String, Integer, String> m = new Main<>(map, (Object k, Number v) -> k + "=" + v);
        m.iterator().forEachRemaining(System.out::println);
        Queue<Indexed<Number>> q = merge(List.of(List.of(1).iterator(), List.of(2.5).iterator()));
        for (Indexed<Number> i : q) System.out.println(i.index + " " + i.iterator.next());
    }
}"#,
    );
    assert_eq!(output, b"a=a=1\nb=b=2\n0 1\n1 2.5\n");
}

#[test]
fn captured_arrays_constructor_references_and_explicit_lambdas_infer_like_javac() {
    let output = compare_program(
        "inference-captured-array-constructor-reference",
        r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
public class Main {
    @SuppressWarnings("unchecked")
    static <T> T[] copy(Object[] source, int from, int to, T[] arrayOfType) {
        return Arrays.copyOfRange(source, from, to, (Class<? extends T[]>) arrayOfType.getClass());
    }
    static <A, B, R> Stream<R> zip(List<A> a, List<B> b, BiFunction<? super A, ? super B, R> f) {
        return IntStream.range(0, a.size()).mapToObj(i -> f.apply(a.get(i), b.get(i)));
    }
    static final class Pair<A, B> {
        final A a;
        final B b;
        Pair(A a, B b) { this.a = a; this.b = b; }
    }
    static <A, B> void forEachPair(List<A> a, List<B> b, BiConsumer<? super A, ? super B> c) {
        zip(a, b, Pair::new).forEach(p -> c.accept(p.a, p.b));
    }
    static <E> TreeSet<E> create(Comparator<? super E> c) { return new TreeSet<>(c); }
    static <T, E> Collector<T, ?, List<E>> sorted(
            Comparator<? super E> comparator, Function<? super T, ? extends E> f) {
        return Collector.of(
            () -> create(comparator),
            (set, t) -> set.add(f.apply(t)),
            (x, y) -> { x.addAll(y); return x; },
            (Set<E> set) -> new ArrayList<>(set));
    }
    public static void main(String[] args) {
        String[] s = copy(new Object[] {"a", "b", "c"}, 1, 3, new String[0]);
        System.out.println(s.getClass().getSimpleName() + Arrays.toString(s));
        forEachPair(List.of(1, 2), List.of("x", "y"), (n, t) -> System.out.println(n + t));
        System.out.println(Stream.of("b", "a", "c").collect(sorted(Comparator.reverseOrder(), String::trim)));
    }
}"#,
    );
    assert_eq!(output, b"String[][b, c]\n1x\n2y\n[c, b, a]\n");
}

#[test]
fn anonymous_diamond_argument_without_target_implements_object_instantiation() {
    compare_class_files(
        "inference-anonymous-diamond-statement",
        &[(
            "demo/Main.java",
            r#"package demo;
public class Main {
    interface Retryable<R> { R execute() throws Throwable; default String name() { return "default"; } }
    static <R> R execute(Retryable<R> r) {
        try { return r.execute(); } catch (Throwable t) { throw new RuntimeException(t); }
    }
    static void invoke() {
        execute(new Retryable<>() {
            @Override public Void execute() { System.out.println(name()); return null; }
            @Override public String name() { return "void"; }
        });
    }
    public static void main(String[] args) {
        invoke();
        execute(new Retryable<>() { public String execute() { System.out.println("string"); return ""; } });
    }
}"#,
        )],
        &["demo.Main$1", "demo.Main$2"],
    );
}

#[test]
fn exact_reference_argument_precedes_nested_deferred_references() {
    compare_class_files(
        "inference-exact-reference-before-nested",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    final String name;
    final List<String> params;
    Main(String name, List<String> params) { this.name = name; this.params = params; }
    String getName() { return name; }
    List<String> getParams() { return params; }
    static <U> int pick(Function<Main, ? extends U> key, Comparator<? super U> order, Main a, Main b) {
        return order.compare(key.apply(a), key.apply(b));
    }
    public static void main(String[] args) {
        Main a = new Main("a", List.of("x")), b = new Main("A", List.of());
        System.out.println(Comparator.comparing(Main::getName, String::compareToIgnoreCase)
            .thenComparing(Main::getParams, Comparator.comparingInt(List::size))
            .compare(a, b));
        System.out.println(pick(Main::getParams, Comparator.comparingInt(List::size), b, a));
    }
}"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn conditional_argument_arms_are_captured_for_inference() {
    let output = compare_program(
        "inference-conditional-captured-arm",
        r#"package demo;
public class Main {
    static <T> T convert(Object value, Class<T> type) { return type == null ? null : type.cast(value); }
    static Class<?> type() { return String.class; }
    static Object pick(Object element, boolean known) {
        Object converted = convert(element, known ? type() : null);
        return converted;
    }
    public static void main(String[] args) {
        System.out.println(pick("x", true) + " " + pick("y", false));
    }
}"#,
    );
    assert_eq!(output, b"x null\n");
}

#[test]
fn generic_call_arguments_take_variable_and_capture_parameters_as_target() {
    compare_class_files(
        "inference-variable-parameter-target",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
public class Main {
    static class Holder<T> { final T value; Holder(String name, T value) { this.value = value; } }
    @SuppressWarnings("unchecked")
    static <T> T adapt(Object bean) { return (T) bean; }
    static <T> Holder<T> diamond(Object bean) { return new Holder<>("d", adapt(bean)); }
    static <T> Holder<T> explicit(Object bean) { return new Holder<T>("e", adapt(bean)); }
    static List<?> replace(List<?> list) {
        list.set(0, adapt("z"));
        return list;
    }
    public static void main(String[] args) {
        Holder<String> d = diamond("a");
        Holder<String> e = explicit("b");
        Object o = new Holder<>("o", adapt("c")).value;
        System.out.println(d.value + e.value + o + replace(new ArrayList<>(List.of("y"))));
    }
}"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn lambda_results_with_wildcards_are_captured_for_inference() {
    compare_class_files(
        "inference-captured-lambda-result",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <T> List<T> defer(Function<String, ? extends Collection<T>> f) { return new ArrayList<>(f.apply("x")); }
    static List<?> source() { return List.of(1, 2); }
    public static void main(String[] args) {
        List<?> a = defer(s -> source());
        List<?> b = defer(s -> {
            List<?> found = source();
            System.out.println(s);
            return found;
        });
        System.out.println(a + " " + b);
    }
}"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn switch_results_in_lambdas_are_poly_for_most_specific() {
    let output = compare_program(
        "inference-switch-lambda-most-specific",
        r#"package demo;
class Main {
    interface IntS { int f(); }
    interface ObjS { Integer f(); }
    static void m(IntS s) { System.out.println("int " + s.f()); }
    static void m(ObjS s) { System.out.println("obj " + s.f()); }
    public static void main(String[] args) {
        int k = args.length;
        m(() -> switch (k) { case 0 -> 1; default -> 2; });
        m(() -> { return switch (k) { case 0: yield 3; default: yield 4; }; });
        m(() -> k + 5);
    }
}"#,
    );
    assert_eq!(output, b"obj 1\nobj 3\nint 5\n");
}

#[test]
fn numeric_conditionals_with_generic_class_members_ignore_the_target() {
    let output = compare_program(
        "inference-numeric-conditional-member",
        r#"package demo;
import java.util.*;
public class Main {
    static class Box<V> { V v; V get() { return v; } }
    public static void main(String[] args) {
        Map<String, Integer> m = new HashMap<>();
        Box<Integer> b = new Box<>();
        boolean c = args.length == 0;
        try { Object o = c ? m.get("x") : 0; System.out.println(o); } catch (NullPointerException e) { System.out.println("npe1"); }
        try { Object o = c ? b.get() : 0; System.out.println(o); } catch (NullPointerException e) { System.out.println("npe2"); }
        try { Number o = c ? m.get("x") : 0L; System.out.println(o); } catch (NullPointerException e) { System.out.println("npe3"); }
        try { List<Object> l = new ArrayList<>(); l.add(c ? m.get("x") : 0); System.out.println(l); } catch (NullPointerException e) { System.out.println("npe4"); }
        try { Object o = c ? Optional.<Integer>empty().orElse(null) : 0; System.out.println(o); } catch (NullPointerException e) { System.out.println("npe5"); }
        m.put("y", 7);
        Object o = !c ? 1.5 : m.get("y");
        System.out.println(o);
    }
}"#,
    );
    assert_eq!(output, b"npe1\nnpe2\nnpe3\nnpe4\nnpe5\n7.0\n");
}

#[test]
fn unchecked_calls_erase_a_fresh_variable_for_self_bounded_results() {
    compare_class_files(
        "inference-unchecked-self-bound",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
public class Main {
    static void p(Object o) { System.out.println("Object"); }
    static void p(Comparable<?> c) { System.out.println("Comparable"); }
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        List raw = new ArrayList(List.of(1, 2));
        p(Collections.max(raw));
        var x = Collections.min(raw);
        p(x);
        Object o = Collections.max(raw);
        p(o);
    }
}"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn erased_reads_are_cast_only_to_what_their_context_needs() {
    compare_class_files(
        "inference-erased-read-casts",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
public class Main {
    static class Box<T> { T v; T get() { return v; } }
    static void p(Object o) { System.out.println("p " + o); }
    static void q(CharSequence o) { System.out.println("q " + o); }
    public static void main(String[] args) {
        List<String> l = new ArrayList<>(List.of("a"));
        Box<String> b = new Box<>();
        b.v = "b";
        p(l.get(0));
        Object o = b.v;
        Object g = b.get();
        System.out.println(o);
        System.out.println(g);
        l.get(0);
        Runnable r = () -> l.get(0);
        r.run();
        q(l.get(0));
        CharSequence cs = l.get(0);
        System.out.println(cs);
        List<Integer> li = new ArrayList<>(List.of(5));
        int x = li.get(0);
        System.out.println(x);
    }
}"#,
        )],
        &["demo.Main"],
    );
    let output = compare_program(
        "inference-erased-read-pollution",
        r#"package demo;
import java.util.*;
class Main {
    static class Box<T> { T v; }
    static void p(Object o) { System.out.println("p " + o); }
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        List<String> l = (List) new ArrayList<>(List.of(1));
        Box raw = new Box();
        raw.v = 1;
        Box<String> b = raw;
        p(l.get(0));
        Object o = b.v;
        System.out.println(o);
        l.get(0);
        Runnable r = () -> l.get(0);
        r.run();
        System.out.println(l.get(0) == null);
        System.out.println(b.v != null);
        try { String s = l.get(0); } catch (ClassCastException e) { System.out.println("cce"); }
    }
}"#,
    );
    assert_eq!(output, b"p 1\n1\nfalse\ntrue\ncce\n");
}

#[test]
fn lub_orders_intersection_members_by_rank_then_name() {
    let output = compare_program(
        "inference-lub-rank-order",
        r#"package demo;
class Main {
    @SafeVarargs static <T> String m(T... ts) { return ts.getClass().getComponentType().getSimpleName(); }
    public static void main(String[] args) {
        System.out.println(m(java.time.Instant.EPOCH, java.time.LocalTime.NOON));
        System.out.println(m(1, "s"));
        System.out.println(m(1L, 2.0));
    }
}"#,
    );
    assert_eq!(output, b"Temporal\nSerializable\nNumber\n");
}

#[test]
fn supertypes_of_wildcard_types_are_taken_from_their_capture() {
    compare_diagnostics(
        "inference-capture-before-supertype",
        &[(
            "T.java",
            r#"import java.util.*;
class T {
    interface Sup<X> {}
    static class Foo<T> implements Sup<List<T>> {}
    static class Num<T extends Number> implements Sup<List<T>> {}
    static class Bar<T> extends ArrayList<List<T>> {}
    static void take(Sup<List<?>> s) {}
    static void number(Sup<List<? extends Number>> s) {}
    static void list(List<List<?>> s) {}
    static void ok(Collection<? extends List<?>> s) {}
    void t(Foo<?> foo, Num<?> num, Bar<?> bar, ArrayList<? extends Number> numbers) {
        take(foo);
        number(num);
        list(bar);
        ok(bar);
        List<? extends Number> view = numbers;
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn lub_merges_each_pair_of_parameterizations_once() {
    compare_diagnostics(
        "inference-lub-merge-pairs",
        &[(
            "T.java",
            r#"class T {
    void t(Comparable<Integer> a, Comparable<String> b, boolean c) {
        var x = c ? a : b;
        Comparable<? extends Comparable<? extends Comparable<?>>> y = x;
    }
    interface C1 extends Comparable<C1> {}
    interface C2 extends Comparable<C2> {}
    static class A implements Comparable<C1> { public int compareTo(C1 o) { return 0; } }
    static class B implements Comparable<C2> { public int compareTo(C2 o) { return 0; } }
    void u(A a, B b, boolean c) {
        var x = c ? a : b;
        Comparable<? extends Comparable<? extends Comparable<?>>> y = x;
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn inexact_method_references_do_not_constrain_parameters() {
    compare_diagnostics(
        "inference-inexact-reference-parameters",
        &[(
            "T.java",
            r#"import java.util.function.*;
class T {
    static <U> void two(String s, U u) {}
    static <X> X m(BiConsumer<X, Integer> c) { return null; }
    void t() { Object o = m(T::two); }
}"#,
        )],
        &[],
    );
}

#[test]
fn static_overloads_make_expression_method_references_inexact() {
    compare_diagnostics(
        "inference-inexact-expression-reference",
        &[(
            "T.java",
            r#"class T {
    interface IntS { int f(); }
    interface ObjS { Integer f(); }
    static void m(IntS s) {}
    static void m(ObjS s) {}
    int foo() { return 1; }
    static int foo(int x) { return x; }
    int bar() { return 1; }
    void run(T c) { m(c::foo); m(this::foo); m(c::bar); }
}"#,
        )],
        &[],
    );
}

#[test]
fn functional_arguments_are_reduced_once_their_inputs_are_resolved() {
    compare_program(
        "inference-jls-dependency-order",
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
}

#[test]
fn nested_calls_choose_the_most_specific_overload_without_their_target() {
    compare_program(
        "inference-jls-nested-overload",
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
}

#[test]
fn block_lambda_results_are_reduced_in_their_scope() {
    compare_program(
        "inference-jls-block-lambda-results",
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
}

#[test]
fn switch_arguments_constrain_the_parameter_with_each_result() {
    compare_program(
        "inference-jls-switch-arguments",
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
}

#[test]
fn overloads_are_selected_by_applicability_before_arguments_are_typed() {
    compare_program(
        "inference-jls-overload-applicability",
        r#"package demo;
import java.util.*;
import java.util.concurrent.Callable;
import java.util.function.Supplier;
public class Main {
    record P<T>(T value) {}
    static <T> P<T> box(T value) { return new P<>(value); }
    static <T> P<? extends T> cage(T value) { return box(value); }
    static String m(List<String> l) { return "L"; }
    static String m(Collection<String> c) { return "C"; }
    static String run(Runnable r) { return "run"; }
    static <T> String run(Callable<T> c) { return "call"; }
    static <T extends Number> String choose(Number n, Supplier<T> f) { return "number"; }
    static <T> String choose(Object key, Supplier<T> f) { return "object"; }
    static <X> String pick(P<P<X>> first, P<X> second, X x) { return "generic"; }
    static String pick(Object first, Object second, Object x) { return "fallback"; }
    static String size(int x) { return "int"; }
    static String size(Object x) { return "object"; }
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        System.out.println(m(new ArrayList<>() {}));
        System.out.println(run(() -> {}) + " " + run(() -> "x") + " " + run(() -> System.out.println()));
        System.out.println(choose(null, () -> "text") + " " + choose(null, () -> 1));
        System.out.println(pick(box(cage(1)), cage(2), 3) + " " + pick(box(cage(1)), cage("s"), 3));
        System.out.println(size(args.length == 0 ? 1 : 2) + " " + size(id(1)));
        System.out.println(String.valueOf(Objects.requireNonNullElse(null, "x")));
    }
}
"#,
    );
}

#[test]
fn nested_lambda_overloads_are_resolved_once_per_call() {
    let mut call = "(Callable<String>) null".to_string();
    for _ in 0..30 {
        call = format!("m(null, () -> {call})");
    }
    compare_program(
        "inference-jls-nested-lambda-overloads",
        &format!(
            r#"package demo;
import java.util.concurrent.Callable;
public class Main {{
    static class A0 {{}} static class A1 {{}} static class A2 {{}}
    static <Z extends A0> Z m(A0 t, Callable<Z> c) {{ return null; }}
    static <Z extends A1> Z m(A1 t, Callable<Z> c) {{ return null; }}
    static <Z extends A2> Z m(A2 t, Callable<Z> c) {{ return null; }}
    static <Z> Z m(Object o, Callable<Z> c) {{ System.out.println("object"); return null; }}
    public static void main(String[] args) {{
        {call};
    }}
}}
"#
        ),
    );
}

#[test]
fn conditional_functional_arguments_and_null_select_by_applicability() {
    compare_program(
        "inference-jls-conditional-functional-overloads",
        r#"package demo;
public class Main {
    interface A<X> { X m(); }
    interface B<X> extends A<X> {}
    static String m(A<Integer> a) { return "A" + a.m(); }
    static String m(B<String> b) { return "B" + b.m(); }
    static int intRes() { return 42; }
    static class Fox { String keys; Fox(int a) { keys = "int"; } Fox(String... k) { keys = "varargs"; } }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(m(flag ? (() -> 23) : (() -> 42)) + m(flag ? Main::intRes : Main::intRes));
        System.out.println(new Fox(null) {}.keys + new Fox(1) {}.keys);
    }
}
"#,
    );
}

#[test]
fn array_constructor_references_need_a_function_of_the_length() {
    compare_program(
        "inference-jls-array-constructor-arity",
        r#"package demo;
import java.util.function.*;
public class Main {
    static <T> T copy(T source, int length, Function<Integer, T> allocator) { return allocator.apply(length); }
    static <T> T copy(T source, int length, Supplier<T> allocator) { return allocator.get(); }
    public static void main(String[] args) {
        char[] chars = copy(new char[1], 3, char[]::new);
        int[] ints = copy(new int[1], 2, () -> new int[5]);
        System.out.println(chars.length + " " + ints.length);
    }
}
"#,
    );
}

#[test]
fn sole_candidates_type_arguments_against_the_instantiated_formal() {
    compare_program(
        "inference-jls-sole-candidate-targets",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <T> int nameLength(Class<T> type) { return type.getSimpleName().length(); }
    static <T> int size(Class<T> type, Map<String, ToIntFunction<Class<T>>> functions) {
        return functions.get("name").applyAsInt(type);
    }
    static <A, B> List<B> map(Iterable<A> items, Function<? super A, ? extends B> fn) {
        List<B> out = new ArrayList<>();
        for (A item : items) out.add(fn.apply(item));
        return out;
    }
    static void print(List<Integer> lengths) { System.out.println(lengths); }
    public static void main(String[] args) {
        System.out.println(size(String.class, Map.of("name", Main::nameLength)));
        Collection<String> words = List.of("abc", "de");
        print(map(Objects.requireNonNullElse(words, List.of()), String::length));
    }
}
"#,
    );
}

#[test]
fn least_upper_bounds_keep_the_enclosing_parameterization_of_member_types() {
    let output = compare_program(
        "member-type-lub",
        r#"package demo;
public class Main<T> {
    class Box<V> { V v; Box(V v) { this.v = v; } V get() { return v; } }
    static <Z> Z pick(Z a, Z b) { return a; }
    public static void main(String[] args) {
        Main<String> o = new Main<>();
        var x = args.length == 0 ? o.new Box<Long>(1L) : o.new Box<Integer>(2);
        var y = pick(o.new Box<Long>(3L), o.new Box<Integer>(4));
        System.out.println(x.get().intValue() + y.get().intValue());
    }
}"#,
    );
    assert_eq!(output, b"4\n");
}

#[test]
fn nested_calls_and_returned_diamonds_join_the_enclosing_inference() {
    let output = compare_program(
        "nested-returned-diamonds",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Token<T> {
        static <T> Token<T> of(Class<T> c) { return new Token<>(); }
        static Token<?> of(java.lang.reflect.Type t) { return new Token<>(); }
        Set<Class<? super T>> raw() { return new HashSet<>(); }
    }
    static class Loader<K, V> {
        static <K, V> Loader<K, V> from(Function<K, V> f) { return new Loader<>(); }
        static <V> Loader<Object, V> from(Supplier<V> s) { return new Loader<>(); }
    }
    static class Cache<K, V> {}
    static class Builder<K, V> {
        static Builder<Object, Object> newBuilder() { return new Builder<>(); }
        <K1 extends K, V1 extends V> Cache<K1, V1> build(Loader<? super K1, V1> loader) { return new Cache<>(); }
        Builder<K, V> weakKeys() { return this; }
    }
    static final Cache<Class<?>, Set<Class<?>>> cache =
        Builder.newBuilder().weakKeys().build(Loader.from(c -> new HashSet<>(Token.of(c).raw())));
    static <V> Supplier<V> supply(Supplier<V> f) { return f; }
    static Class<?> k = String.class;
    static <C> C get(Supplier<C> s) { return s.get(); }
    static <T, R> R fold(Iterable<T> it, R init, BiFunction<R, ? super T, R> f) {
        R r = init;
        for (T t : it) r = f.apply(r, t);
        return r;
    }
    static <T> T choose(boolean b, T t1, T t2) { return b ? t1 : t2; }
    static <T> Class<? extends T> narrow(Class<T> c) { return c; }
    static <T> Class<? extends T> pick(Class<? extends T> clazz) { return choose(clazz.isInterface(), narrow(clazz), clazz); }
    public static void main(String[] args) {
        Supplier<Set<Class<?>>> s = supply(() -> new HashSet<>(Token.of(k).raw()));
        TreeSet<String> ts = get(() -> new TreeSet<>(Comparator.reverseOrder()));
        ts.add("a"); ts.add("b");
        List<String> l = fold(List.of("x", "y"), new ArrayList<>(), (acc, x) -> { acc.add(x); return acc; });
        Map<String, Integer> m = java.util.stream.Stream.of("q").reduce(new HashMap<>(), (mm, q) -> { mm.put(q, 1); return mm; }, (x, y) -> { x.putAll(y); return x; });
        System.out.println(s.get() + " " + ts + l + m + pick(String.class).getSimpleName() + (cache != null));
    }
}"#,
    );
    assert_eq!(output, b"[] [b, a][x, y]{q=1}Stringtrue\n");
}

fn bound_chain(n: usize) -> String {
    let parameters: Vec<String> = (1..n).map(|i| format!("T{i} extends T{}", i + 1)).collect();
    let formals: Vec<String> = (1..=n).map(|i| format!("T{i} x{i}")).collect();
    let actuals: Vec<String> = (1..=n).map(|i| i.to_string()).collect();
    format!(
        "package demo;\npublic class Main {{\n    static <{}, T{n} extends Integer> T1 foo({}) {{ return x1; }}\n    public static void main(String[] args) {{ Object o = foo({}); System.out.println(o); }}\n}}\n",
        parameters.join(", "),
        formals.join(", "),
        actuals.join(", ")
    )
}

#[test]
fn long_bound_chains_resolve_within_the_step_budget() {
    assert_eq!(compare_program("long-bound-chain", &bound_chain(100)), b"1\n");
}

#[test]
fn rediscovered_variable_bounds_do_not_exhaust_the_step_budget() {
    // javac 21 and 25 both print 1, but take over a minute on this chain.
    let w = Workspace::new("dense-bound-chain");
    let file = w.0.join("Main.java");
    std::fs::write(&file, bound_chain(200)).unwrap();
    success(ravac().arg("-d").arg(&w.0).arg(&file));
    assert_eq!(execute(&w.0).stdout, b"1\n");
}

#[test]
fn lambdas_are_potentially_compatible_with_generic_formals_of_nested_calls() {
    let output = compare_program(
        "nested-lambda-generic-formals",
        r#"package demo;
import java.util.*;
import java.util.concurrent.*;
import java.util.function.*;
public class Main {
    static <T> T first(Collection<? extends Callable<T>> tasks) throws Exception {
        return tasks.iterator().next().call();
    }
    static <T> Predicate<T> all(List<Predicate<? super T>> ps) {
        return t -> ps.stream().allMatch(p -> p.test(t));
    }
    public static void main(String[] args) throws Exception {
        Integer any = first(List.of(() -> 5));
        Predicate<String> p = all(List.of(s -> !s.isEmpty(), (Object o) -> o != null));
        System.out.println(any + " " + p.test("x"));
    }
}
"#,
    );
    assert_eq!(output, b"5 true\n");
}

#[test]
fn lambda_targets_with_wildcard_inference_variables_have_function_types() {
    let output = compare_program(
        "wildcard-ivar-function-type",
        r#"package demo;
import java.lang.reflect.Array;
public class Main {
    interface FailableFunction<T, R, E extends Throwable> { R apply(T t) throws E; }
    interface FailableIntFunction<R, E extends Throwable> { R apply(int v) throws E; }
    static <T, E extends Throwable> T[] fill(T[] array, FailableIntFunction<? extends T, E> generator) throws E {
        for (int i = 0; i < array.length; i++) array[i] = generator.apply(i);
        return array;
    }
    static Object[] fill(Object[] a, Object val) { return a; }
    @SuppressWarnings("unchecked")
    static <T> T[] newInstance(Class<T> c, int n) { return (T[]) Array.newInstance(c, n); }
    static <T, R, E extends Throwable> R[] map(T[] array, Class<R> type, FailableFunction<? super T, ? extends R, E> mapper) throws E {
        return fill(newInstance(type, array.length), i -> mapper.apply(array[i]));
    }
    public static void main(String[] args) {
        String[] r = map(new Integer[] {1, 2}, String.class, e -> "v" + e);
        System.out.println(r[0] + r[1]);
    }
}
"#,
    );
    assert_eq!(output, b"v1v2\n");
}

#[test]
fn functional_arguments_take_their_result_types_after_driver_failures() {
    let output = compare_program(
        "functional-result-recovery",
        r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
public class Main {
    interface A { long getA(); }
    static class Info { final long a; <H extends A> Info(H h) { a = h.getA(); } }
    interface Pub<T> { T get(); }
    static class Flux<T> implements Pub<T> {
        final T value;
        Flux(T value) { this.value = value; }
        public T get() { return value; }
        static <T> Flux<T> from(Pub<? extends T> p) { return new Flux<>(p.get()); }
        <V> Flux<V> map(Function<? super T, ? extends V> f) { return new Flux<>(f.apply(value)); }
    }
    static <H extends A> List<Info> infos(List<H> list) {
        return list.stream().map(Info::new).collect(Collectors.toList());
    }
    static Flux<Integer> lengths(Pub<? extends byte[]> in) {
        return Flux.from(in).map((byte[] bytes) -> bytes.length);
    }
    static <S, T, R> R chain(List<S> list, Function<S, T> f, Function<T, R> g) {
        return g.apply(f.apply(list.get(0)));
    }
    public static void main(String[] args) {
        A a = () -> 7L;
        System.out.println(infos(List.of(a)).get(0).a + " " + lengths(() -> new byte[3]).get()
            + " " + chain(List.of(4), s -> s.intValue(), t -> t + 1));
    }
}
"#,
    );
    assert_eq!(output, b"7 3 5\n");
}

#[test]
fn captures_of_mutually_recursive_bounds_refer_to_each_other() {
    compare_diagnostics(
        "inference-mutually-recursive-captures",
        &[(
            "G.java",
            r#"class Node<N extends Node<N,E>, E extends Edge<N,E>> {}
class Edge<N extends Node<N,E>, E extends Edge<N,E>> {}
class G<N extends Node<N,E>, E extends Edge<N,E>> {
    static <N extends Node<N,E>, E extends Edge<N,E>> G<N,E> copy(G<N,E> g) { return g; }
    G<?,?> b(G<?,?> g) { return copy(g); }
}"#,
        )],
        &[],
    );
}

#[test]
fn fresh_variables_see_instantiated_variables_in_their_bounds() {
    compare_diagnostics(
        "inference-fresh-after-instantiation",
        &[(
            "X.java",
            r#"public class X {
    void m(EntityKey k) { condense(k); }
    <I, E extends EntityType<I, E, K>, K extends EntityKey<I>> void condense(K entityKey) {}
    public class EntityKey<I> {}
    public interface EntityType<I, E extends EntityType<I, E, K>, K extends EntityKey<I>> {}
}"#,
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn recursive_wildcard_bounds_capture_without_recursion() {
    compare_diagnostics(
        "capture-recursive-wildcard-bounds",
        &[
            ("C.java", r#"class C {
	class A<T> {}
	public class B<T extends B<? extends A<?>>> extends A<T> {
		void foo() {
			bar((T)this);
		}
	}
	<T extends B<?>> void bar(T t) {}
}"#),
            ("PermissionDrivenPresenter.java", r#"abstract class PermissionDrivenPresenter<V extends BaseView<? extends Presenter<V>>> extends BasePresenter<V> {
    public void updatePermissions() { getView().setReadOnly(true); }
}
interface View<P extends Presenter<? extends View<P>>> { }
interface Presenter<V extends View<? extends Presenter<V>>> { }
abstract class BaseView<P extends Presenter<? extends View<P>>> implements View<P> { void setReadOnly(boolean f) {} }
abstract class BasePresenter<V extends View<? extends Presenter<V>>> implements Presenter<V> { public V getView() { return null; } }"#),
        ],
        &[],
    );
}

#[test]
fn captured_call_arguments_of_binary_generic_methods_keep_the_return_target() {
    let output = compare_program(
        "inference-binary-collect-to-map",
        r#"package demo;
import java.util.*;
import java.util.function.Function;
import java.util.stream.Collectors;
class Main {
    static Map<Object, List<String>> index(List<String> items) {
        return items.stream().collect(Collectors.toMap(Function.identity(), t -> Arrays.asList(t)));
    }
    public static void main(String[] args) {
        System.out.println(index(List.of("a")));
    }
}"#,
    );
    assert_eq!(output, b"{a=[a]}\n");
}

#[test]
fn functional_conditional_arguments_do_not_feed_their_captured_target_back() {
    let output = compare_program(
        "inference-functional-conditional-target",
        r#"package demo;
import java.math.BigDecimal;
import java.util.Optional;
import java.util.function.Function;
class Main {
    static <U> U apply(Function<? super String, ? extends U> f) { return f.apply("x"); }
    public static void main(String[] args) {
        boolean c = args.length == 0;
        BigDecimal b = Optional.of(BigDecimal.ONE).map(c ? BigDecimal::negate : Function.identity()).orElse(BigDecimal.ZERO);
        String d = apply(c ? (String s) -> s + "!" : null);
        String e = Optional.of("y").map(c ? (String s) -> s + "?" : Function.identity()).get();
        System.out.println(b + " " + d + " " + e);
    }
}"#,
    );
    assert_eq!(output, b"-1 x! y?\n");
}

#[test]
fn super_method_references_are_exact() {
    compare_diagnostics(
        "inference-exact-super-reference",
        &[(
            "X.java",
            r#"interface I { void foo(); }
interface J { void foo(); }
abstract class Y {
    abstract void foo();
    void m(String s) throws Exception {}
}
public class X extends Y {
    interface TC<T> { void accept(T t) throws Exception; }
    static <T> TC<T> wrap(TC<T> c) { return c; }
    void f(I i) {}
    void f(J j) {}
    void foo() {}
    void run() {
        wrap(super::m).hashCode();
        f(super::foo);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn arguments_bounded_by_captures_are_checked_by_their_captured_upper_bound() {
    let output = compare_program(
        "inference-capture-bounded-by-capture",
        r#"package demo;
class Main {
    static class TypeLiteral<T> {}
    static class Box<T extends TypeLiteral<?>, U extends T> {
        U u;
        Box(U u) { this.u = u; }
        U getU() { return u; }
    }
    static <K> String m(TypeLiteral<K> k) { return "m"; }
    static <K, V> String m2(TypeLiteral<K> k, TypeLiteral<V> v) { return "m2"; }
    static String f(Box<?, ?> b) { return m(b.getU()) + m2(b.getU(), b.u); }
    public static void main(String[] args) {
        System.out.println(f(new Box<TypeLiteral<String>, TypeLiteral<String>>(new TypeLiteral<String>())));
    }
}"#,
    );
    assert_eq!(output, b"mm2\n");
}

#[test]
fn method_reference_return_types_are_captured_for_inference() {
    compare_diagnostics(
        "inference-captured-reference-result",
        &[(
            "Test.java",
            r#"import java.util.List;
interface I<U> { List<U> foo(int i); }
class X<T> {
    X(I<T> i) {}
    static <T> X<T> make(I<T> i) { return null; }
}
class Z {
    static List<?> method(int... i) { return null; }
    static List<?> exact(int i) { return null; }
}
public class Test {
    static X a = new X<>(Z::method);
    static X b = X.make(Z::method);
    static X c = new X<>(Z::exact);
    static X d = X.make(Z::exact);
}"#,
        )],
        &[],
    );
}

#[test]
fn binary_overloads_make_an_argument_call_poly_only_when_the_chosen_method_is_generic() {
    let work = common::Workspace::new("binary-chosen-overload-poly");
    let api = work.0.join("Api.java");
    std::fs::write(
        &api,
        r#"interface F<T> {}
interface P<T> extends F<T> {}
class Api {
    static <T> F<T> nvl(T value, F<T> defaultValue) { return null; }
    static <T> F<T> nvl(F<T> value, F<T> defaultValue) { return null; }
    static <T> P<T> inline(T value) { return null; }
    static P<String> inline(String value) { return null; }
}"#,
    )
    .unwrap();
    let lib = work.0.join("lib");
    common::success(
        common::jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&lib)
            .arg(api),
    );
    let client = work.0.join("Client.java");
    std::fs::write(
        &client,
        "class Client { F<String> run(F<String> v) { return Api.nvl(v, Api.inline(\"\")); } }",
    )
    .unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .args(["--release", "21", "-cp"])
            .arg(&lib)
            .arg("-d")
            .arg(&work.0)
            .arg(&client)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    }
}

#[test]
fn lub_of_separate_captures_keeps_their_shared_bound_variable() {
    common::compare_diagnostics(
        "lub-separate-captures",
        &[(
            "A.java",
            r#"import java.util.function.*;
import java.util.stream.*;
abstract class A<R> {
    static <E> E[] arr(Class<? extends E> c, Supplier<? extends E> f) { return null; }
    static <E, Q> Collector<Q, ?, E[]> intoArray(Class<? extends E> c, Function<? super Q, ? extends E> f) { return null; }
    abstract <U> Supplier<U> sup(Class<? extends U> type);
    abstract <U> Function<R, U> mapper(Class<? extends U> type);
    abstract <X> X id(X c);
    abstract <X, Y> X collect(Collector<? super R, Y, X> c);
    <U> U[] direct(Class<? extends U> type) { return arr(type, sup(type)); }
    <U> U[] nested(Class<? extends U> type) { return id(arr(type, sup(type))); }
    <U> U[] collected(Class<? extends U> type) { return collect(intoArray(type, mapper(type))); }
    <U extends Number> Number[] bounded(Class<? extends U> type) { return id(arr(type, sup(type))); }
}
"#,
        )],
        &[],
    );
}

#[test]
fn lambda_bodies_calling_a_non_generic_overload_among_generic_ones_are_standalone() {
    common::compare_diagnostics(
        "lambda-body-chosen-overload",
        &[(
            "B.java",
            r#"import java.util.*;
import java.util.function.*;
interface Row {}
interface R1<T> extends Row {}
interface RowN extends Row {}
class B {
    static <T, U> U[] map(Collection<? extends T> c, Function<? super T, ? extends U> f, IntFunction<U[]> k) { return null; }
    static <T1> R1<T1> row(T1 t1) { return null; }
    static RowN row(Object... v) { return null; }
    RowN[] rows(List<String> values) { return map(values, v -> row((Object[]) null), RowN[]::new); }
}
"#,
        )],
        &[],
    );
}

#[test]
fn saved_branching_arguments_keep_the_captures_the_enclosing_inference_saw() {
    // Frames for saved branching arguments still differ from javac's; compare behavior.
    compare_program(
        "saved-branching-argument-captures",
        r#"package demo;
import java.util.*;
import java.util.function.*;
interface H<T> {}
public class Main {
    record Box<T>(T value) implements H<T> {}
    static <T> H<T> un(H<T> v) { return v; }
    static H<?> cast(H<?> f) { return f; }
    static <X> X id(X x) { return x; }
    static Object nested(H<?> f, boolean agg) { return id(un(cast(agg ? f : f))); }
    static Object lambda(H<?> h, boolean agg) { return Optional.of(h).map(f -> un(cast(agg ? f : f))).get(); }
    public static void main(String[] args) {
        H<?> b = new Box<>("x");
        System.out.println(nested(b, true) + " " + lambda(b, false));
    }
}
"#,
    );
    compare_diagnostics(
        "saved-branching-argument-captures-in-lambdas",
        &[(
            "B.java",
            r#"import java.util.*;
import java.util.function.*;
interface F<T> {}
interface TOI<T, U, E extends Exception> { U apply(T t, int i) throws E; }
interface TF<T, U, E extends Exception> { U apply(T t) throws E; }
class B {
    static <T, U, E extends Exception> List<U> map(T[] array, TOI<? super T, ? extends U, E> f) throws E { return null; }
    static <T, U, E extends Exception> List<U> map(T[] array, TF<? super T, ? extends U, E> f) throws E { return null; }
    static <T> F<T> unescape(Object ctx, F<T> v) { return v; }
    static F<?> cast(Object ctx, F<?> f) { return f; }
    static <U> U run(Function<F<?>, U> f) { return null; }
    static Object m(F<?>[] fields, Object ctx, boolean agg) {
        return map(fields, (f, i) -> unescape(ctx, cast(ctx, agg ? f : fields[i])));
    }
    static Object r(Object ctx, boolean agg) { return run(f -> unescape(ctx, cast(ctx, agg ? f : f))); }
}
"#,
        )],
        &[],
    );
}

#[test]
fn fresh_cycle_variables_see_earlier_fresh_bounds() {
    compare_diagnostics(
        "inference-fresh-cycle-order",
        &[(
            "T.java",
            r#"import java.time.LocalDateTime;
import java.util.*;
import java.util.function.Function;
import static java.util.Comparator.*;
class T {
    static class L { Long getId() { return 1L; } }
    static <X> Function<X, X> id() { return null; }
    static <A, K extends Comparable<? super K>> Comparator<A> cmp(Function<? super A, ? extends K> f) { return null; }
    static Comparator<String> a() { return cmp(id()); }
    static Optional<LocalDateTime> b(List<LocalDateTime> l) { return l.stream().max(comparing(Function.identity())); }
    static Comparator<L> c() { return comparing(L::getId, nullsLast(naturalOrder())); }
    static Comparator<L> d() { return comparing(l -> l.getId(), nullsLast(naturalOrder())); }
}"#,
        )],
        &[],
    );
}

#[test]
fn explicit_lambda_supertype_parameters_keep_the_enclosing_instantiation() {
    compare_class_files(
        "inference-explicit-lambda-supertype",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
public class Main {
    static <T> T id(T t) { return t; }
    static <T, R> Function<T, R> fn(Function<? super T, ? extends R> f) { return f::apply; }
    static <T> Predicate<T> is(Predicate<? super T> p) { return p::test; }
    static Stream<String> s() { return Stream.of("bb", "a", "ccc"); }
    public static void main(String[] args) {
        var m = s().collect(Collectors.toMap(x -> x, (CharSequence x) -> x.length()));
        System.out.println(new TreeMap<>(m).firstKey().trim() + m.get("bb").intValue());
        var c = Collectors.toMap((CharSequence x) -> x.length(), (Object x) -> x);
        System.out.println(s().collect(c).get(1));
        var n = s().collect(id(Collectors.toMap(x -> x.trim(), (Object x) -> 1, Integer::sum)));
        System.out.println(n.get("a").intValue());
        var f = s().filter(is((CharSequence x) -> x.isEmpty())).map(fn((Object x) -> x.hashCode()));
        System.out.println(f.mapToInt(x -> x).sum());
        Function<? super String, ? extends Number> k = fn((CharSequence x) -> x.length());
        System.out.println(k.apply("abc"));
    }
}"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn uninferred_variables_keep_their_lower_bounds() {
    compare_class_files(
        "inference-uninferred-lower-bounds",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
public class Main {
    @SuppressWarnings("unchecked")
    static <V> V attr(Object o, String k) { return (V) (o + k); }
    static <T> T any() { return null; }
    static <T> void o(Supplier<T> s) { System.out.println(s.get()); }
    static <T extends Comparable<? super T>> T c2s(Supplier<? extends T> s) { return s.get(); }
    static <E extends Enum<E>> E en(Supplier<? extends E> s) { return s.get(); }
    interface Foo<X> {} interface Bar<X> {}
    static <A extends Foo<B>, B extends Bar<A>> A mut(Supplier<? extends A> s) { return s.get(); }
    static <A extends Foo<B>, B extends Bar<A>> B mut2(Supplier<? extends A> a, Supplier<? extends B> b) { return b.get(); }
    static <T extends Comparable<T>> T c1n() { return null; }
    static <T, U extends Comparable<? super U>> Comparator<T> by(Function<? super T, ? extends U> f) { return (a, b) -> 0; }
    static void sort(List<String> l) { l.sort(Comparator.comparing(x -> attr(x, "k"))); }
    static Comparator<String> nulls() { Comparator<String> c = Comparator.comparing(x -> null); return c; }
    static Object max() { Object m = Collections.max(new ArrayList<>()); return m; }
    static Object grouping() {
        var c = Collectors.groupingBy(Object::toString, Collectors.maxBy(Comparator.naturalOrder()));
        return c;
    }
    static Object nested() {
        Object x = c2s(() -> any());
        String s = c2s(() -> any());
        var m = mut(() -> any());
        var n = mut2(() -> any(), () -> c1n());
        var c = by(Function.identity());
        Comparator<String> d = by(Function.identity());
        System.out.println(c.compare(null, null) + d.compare("a", "b"));
        return en(() -> null);
    }
    public static void main(String[] args) {
        List<String> l = new ArrayList<>(List.of("b", "a"));
        sort(l);
        System.out.println(l);
        o(() -> Comparator.naturalOrder());
        System.out.println(nested());
    }
}
"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn explicit_lambdas_below_wrapped_functions_keep_the_collected_types() {
    compare_class_files(
        "inference-explicit-lambda-below-wrapper",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
import java.util.stream.*;
public class Main {
    static <T> T id(T t) { return t; }
    static Stream<String> s() { return Stream.of("bb", "a", "ccc"); }
    public static void main(String[] args) {
        var a = s().collect(Collectors.groupingBy(id(String::valueOf), Collectors.mapping((String x) -> x.length(), Collectors.toList())));
        System.out.println(new TreeMap<>(a).values());
        var b = s().collect(Collectors.groupingBy(id(x -> x.length()), id(Collectors.mapping((CharSequence x) -> x.charAt(0), Collectors.toList()))));
        System.out.println(b.get(1).get(0).charValue());
        Map<Object, List<Integer>> c = s().collect(Collectors.groupingBy(id(x -> x), Collectors.mapping((Object x) -> 1, Collectors.toList())));
        System.out.println(c.get("a"));
        Collector<? super String, ?, ? extends Map<?, ?>> d = Collectors.groupingBy(id(x -> x), Collectors.mapping((CharSequence x) -> x.length(), Collectors.toList()));
        System.out.println(s().collect(d).size());
        var e = Stream.of(1, 2).collect(Collectors.teeing(Collectors.mapping((Number x) -> x.intValue(), Collectors.toList()), Collectors.groupingBy(id(Object::toString)), (x, y) -> x));
        System.out.println(e.get(0).intValue());
    }
}"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn variables_are_solved_before_those_that_depend_on_them() {
    for (index, statement) in [
        "var l = List.of(Arrays.asList(any(), \"a\"), \"b\"); System.out.println(l);",
        "var m = Map.of(\"k\", Arrays.asList(attr(row, \"age\"), \"a\"), \"n\", 1); System.out.println(m.get(\"k\"));",
        "var l = List.of(Box.of(attr(row, \"name\"), \"a\"), Box.of(1, 2)); Comparable<?>[] c = l.get(0).a(); System.out.println(c.getClass());",
    ]
    .into_iter()
    .enumerate()
    {
        compare_class_files(
            &format!("inference-dependency-order-{index}"),
            &[(
                "demo/Main.java",
                &format!(
                    r#"package demo;
import java.util.*;
public class Main {{
    static Map<String, Object> row = Map.of("age", "1", "name", "n");
    static <T> T any() {{ return null; }}
    @SuppressWarnings("unchecked")
    static <V> V attr(Map<String, ?> m, String k) {{ return (V) m.get(k); }}
    record Box<T>(T[] a) {{ @SafeVarargs static <T> Box<T> of(T... a) {{ return new Box<>(a); }} }}
    public static void main(String[] args) {{ {statement} }}
}}
"#
                ),
            )],
            &["demo.Main"],
        );
    }
}

#[test]
fn nested_calls_with_lambdas_leave_the_enclosing_wildcards_uncaptured() {
    for (index, statements) in [
        // One to three identity-like calls, with a message, a supplier and varargs.
        r#"p(o.map(requireNonNull(x -> x.length())).orElse(3));
        p(o.map(id(id(id(x -> x)))).orElse(3));
        p(o.map(requireNonNull(x -> x.length(), "m")).orElse("w"));
        p(o.map(get(() -> x -> x.length())).orElse(3));
        p(o.map(first(x -> x.length(), x -> "s")).orElse(3));
        p(o.map(id(String::length)).orElse("w"));
        p(o.map(id(StringBuilder::new)).map(id(x -> x.equals("a"))).orElse("w"));
        p(o.map(id((String x) -> x.length())).orElse("w"));"#,
        // Conditional results on both sides of the call.
        r#"p(o.map(id(x -> { if (x.isEmpty()) return 1; return "s"; })).orElse(3));
        p(o.map(id(B ? x -> x.length() : x -> 1)).orElse("w"));
        p(o.map(B ? id(x -> x.length()) : id(x -> 1)).orElse("w"));
        p(o.map(id(switch (K) { case 1 -> x -> x.length(); default -> String::trim; })).orElse(4));
        p(o.map(switch (K) { case 1 -> id(x -> x.length()); default -> id(x -> 1); }).orElse("w"));
        p(o.map(id(B ? x -> "s" : F)).orElse(3));
        p(all("abc", id(B ? x -> "s" : F), id(B ? x -> "s" : F)));"#,
        // Formals without wildcards still take a captured instantiation.
        r#"List<? extends Number> l = List.of(1, 2);
        List<Integer> m = List.of(3);
        p(only(first(l, m)));
        p(only(first(l, l)));
        p(o.map(first(W, F)).orElse(3));"#,
        // The inferred type is the bound, not a capture of it.
        r#"var a = o.map(id(x -> x.length()));
        a = Optional.of("reassigned");
        Optional<Object> b = o.map(id(x -> x.length()));
        Optional<Integer> c = o.map(id(x -> x.length()));
        p(a.get() + " " + b.get() + " " + (c.get() + 1));
        var d = all("abc", id(x -> x.length()), id(x -> x.isEmpty()));
        d.add("s");
        p(d);
        p(number(id(x -> x.length()), "abc").intValue());
        Object e = new Cell<>(id(x -> x.length()), "abc").value;
        p(e);"#,
        r#"p(s().map(id(x -> x.length())).reduce(0, (x, y) -> y));
        p(s().flatMap(id(x -> Stream.of(x, 1))).reduce("", (x, y) -> y));
        p(s().collect(Collectors.mapping(id(x -> x.length()), Collectors.reducing(0, (x, y) -> y))));
        var m = s().collect(Collectors.toMap(id(x -> x), id(x -> x.length())));
        m.put("k", 1);
        p(new TreeMap<>(m));
        p(CompletableFuture.completedFuture("abc").thenApply(id(x -> x.length())).exceptionally(t -> "s").join());"#,
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            r#"package demo;
import java.util.*;
import java.util.concurrent.*;
import java.util.function.*;
import java.util.stream.*;
import static java.util.Objects.requireNonNull;
public class Main {{
    static boolean B = true;
    static int K = 1;
    static Optional<String> o = Optional.of("abc");
    static class Cell<X, Y> {{ Object value; Cell(Function<? super X, ? extends Y> f, X x) {{ value = f.apply(x); }} }}
    static Function<String, Integer> F = x -> 8;
    static Function<? super String, ? extends Integer> W = x -> 7;
    static <T> T id(T t) {{ return t; }}
    static <E> E only(List<E> l) {{ return l.get(0); }}
    static <T> T get(Supplier<? extends T> s) {{ return s.get(); }}
    @SafeVarargs static <T> T first(T... t) {{ return t[0]; }}
    static <A, N extends Number> N number(Function<? super A, ? extends N> f, A a) {{ return f.apply(a); }}
    @SafeVarargs static <A, R> List<R> all(A a, Function<? super A, ? extends R>... fs) {{
        List<R> l = new ArrayList<>();
        l.add(fs[0].apply(a));
        l.add(fs[1].apply(a));
        return l;
    }}
    static Stream<String> s() {{ return Stream.of("bb", "a", "ccc"); }}
    static void p(Object value) {{ System.out.println(value); }}
    public static void main(String[] args) {{
        {statements}
    }}
}}
"#
        );
        let name = format!("inference-nested-lambda-uncaptured-{index}");
        if statements.contains("B ?") {
            // Ravac writes full stack map frames.
            compare_program(&name, &source);
        } else {
            compare_class_files(&name, &[("demo/Main.java", &source)], &["demo.Main"]);
        }
    }
}

#[test]
fn nested_calls_without_arguments_resolve_their_own_overload() {
    let errors = compare_diagnostics(
        "nested-calls-without-arguments",
        &[(
            "T.java",
            "import java.util.*; import java.util.function.*; class T {
    static <A, R> R fold(A a, Function<? super A, ? extends R> f, Function<? super A, ? extends R> g) { return null; }
    static <A> List<A> id(List<A> a) { return a; }
    Object o = id(id(List.of())).equals(1);
    Object p = fold(List.of(), Function.isEqualTo(), String::valueOf);
}",
        )],
        &[],
    );
    assert!(errors.contains("isEqualTo"), "{errors}");
    let output = compare_program(
        "nested-overloads-without-arguments",
        "package demo; import java.util.*; class Main {
            static <X> Set<X> a(X... x) { return null; }
            static <X> List<X> a() { return new ArrayList<>(); }
            static <X> List<X> b() { return new LinkedList<>(); }
            static <X> Set<X> b(X... x) { return null; }
            static <X> X pick(X x, X y) { return y; }
            static <X> X one(X x) { return x; }
            public static void main(String[] args) {
                List<String> l = pick(one(a()), one(b()));
                List<String> m = pick(a(), b());
                System.out.print(l.getClass().getName() + m.getClass().getName());
            }
        }",
    );
    assert_eq!(output, b"java.util.LinkedListjava.util.LinkedList");
}

#[test]
fn null_results_exclude_primitive_parameters() {
    let output = compare_program(
        "null-results-primitive-parameters",
        r#"package demo;
import java.util.*;
public class Main {
    static String pick(Object... o) { return "objects"; }
    static String pick(int i) { return "int"; }
    static <T extends Short> String nested(T t, boolean c) { return String.valueOf(c ? null : c ? t : (short) 2); }
    static String read(Map<String, ? extends Integer> m, boolean c) { return String.valueOf(c ? m.get("k") : null); }
    static String varargs(List<? extends Byte> l, boolean c) { return pick(c ? l.get(0) : null); }
    public static void main(String[] args) {
        System.out.println(nested((short) 1, false) + read(Map.of("k", 1), true) + read(Map.of(), false));
        System.out.println(varargs(List.of((byte) 1), true));
    }
}"#,
    );
    assert_eq!(output, b"21null\nobjects\n");
}

#[test]
fn poly_conditional_results_in_lambdas_prefer_reference_returns() {
    let output = compare_program(
        "poly-conditional-specificity",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static String f(Supplier<Integer> s) { return "Supplier " + s.get(); }
    static String f(IntSupplier s) { return "IntSupplier " + s.getAsInt(); }
    static String g(Function<String, Object> s) { return "Function " + s.apply("k"); }
    static String g(ToIntFunction<String> s) { return "ToIntFunction " + s.applyAsInt("k"); }
    static <T> String h(Supplier<T> s) { return "Supplier " + s.get(); }
    static String h(BooleanSupplier s) { return "BooleanSupplier " + s.getAsBoolean(); }
    static <T> T id(T t) { return t; }
    static <T extends Integer> String block(boolean c, T t, Integer i) { return f(() -> { return c ? t : i; }); }
    static String wild(boolean c, Map<String, ? extends Integer> m, List<? extends Integer> l) {
        return f(() -> c ? m.get("k") : l.get(0)) + g((String k) -> c ? m.get(k) : l.get(0)) + f(() -> (c ? (c ? l.get(0) : null) : 1));
    }
    static String bool(boolean c, List<? extends Boolean> l) { return h(() -> c ? l.get(0) : l.get(0)); }
    static String generic(boolean c, Integer i) { return h(() -> c ? id(i) : (byte) 1) + f(() -> c ? 1 : i); }
    public static void main(String[] args) {
        System.out.println(block(true, null, 1) + wild(true, new HashMap<>(), Arrays.asList((Integer) null)));
        System.out.println(bool(true, Arrays.asList((Boolean) null)) + generic(true, 2));
    }
}"#,
    );
    let output = String::from_utf8(output).unwrap();
    assert_eq!(output.matches("IntSupplier").count(), 1, "{output}");
}

#[test]
fn array_lambda_result_cannot_replace_a_nested_type_variable_with_a_wildcard() {
    let workspace = Workspace::new("inference-array-lambda-nested-variable");
    let source = workspace.0.join("C.java");
    std::fs::write(&source, r#"import java.util.*;
        import java.util.function.Function;
        class C {
            static <T> List<T> defer(Function<String, ? extends Collection<T>> f) { return null; }
            void test(List<?>[] lists) {
                List<?> result = defer(s -> lists[0]);
            }
        }"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&source).output().unwrap();
        assert!(!output.status.success());
    }
}

#[test]
fn nested_overload_with_recursive_bound_beats_applicable_object_overload() {
    let output = compare_program("nested-overload-recursive-specific", r#"package demo;
        import java.util.Optional;
        abstract class Kind<E extends Kind<E>> {
            static class Base<T> {
                static <X> Base<X> of(Object a, Object b) { throw new AssertionError(); }
            }
            static class Desc<E extends Kind<E>> extends Base<E> {
                static <E extends Kind<E>> Desc<E> of(String a, String b) { return new Desc<>(); }
            }
            Optional<Desc<E>> typed(Optional<String> value) {
                return value.map(s -> Desc.of(s, "name"));
            }
            Optional<Object> wide(Optional<String> value) {
                return value.map(s -> Desc.of(s, "name"));
            }
        }
        class Main extends Kind<Main> {
            public static void main(String[] args) {
                var value = Optional.of("x");
                var m = new Main();
                System.out.println(m.typed(value).get().getClass() == m.wide(value).get().getClass());
            }
        }"#);
    assert_eq!(output, b"true\n");
}

#[test]
fn diamond_lifts_returned_calls_in_the_scope_of_locals_and_patterns() {
    let output = compare_program("diamond-lambda-return-scope", r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Main {
            static class Col<T,A,R> {
                final R result;
                Col(Supplier<A> create, BiConsumer<A,T> add, Function<A,R> finish) {
                    result = finish.apply(create.get());
                }
            }
            static <T> List<T> copy(Object[] a) { return Collections.emptyList(); }
            static <T> Col<T,?,List<T>> pattern() {
                return new Col<>(ArrayList::new, List::add, list -> {
                    if (list instanceof ArrayList<?> items) {
                        return copy(items.toArray());
                    }
                    throw new AssertionError();
                });
            }
            static <T> Col<T,?,List<T>> local() {
                return new Col<>(ArrayList::new, List::add, list -> {
                    Object[] items = list.toArray();
                    return copy(items);
                });
            }
            public static void main(String[] args) {
                System.out.println(pattern().result + " " + local().result);
            }
        }"#);
    assert_eq!(output, b"[] []\n");
}

#[test]
fn returned_method_reference_uses_inputs_fixed_by_implicit_lambda() {
    let w = Workspace::new("ecj-435689-returned-reference");
    let source = w.0.join("Test.java");
    let template = r#"import java.util.function.*;
        class Test {
            static class Receiver { void set(String value) {} }
            static <U> void use(Function<Receiver, Consumer<U>> f) {}
            void run() { CALL; }
        }"#;
    for (call, accepted) in [
        ("use(r -> r::set)", false),
        ("use(r -> { return r::set; })", false),
        ("use(r -> { if (r == null) return null; return r::set; })", false),
        ("use((Receiver r) -> r::set)", true),
        ("Test.<String>use(r -> r::set)", true),
    ] {
        std::fs::write(&source, template.replace("CALL", call)).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let result = compiler.arg(&source).output().unwrap();
            assert_eq!(result.status.success(), accepted, "{call}: {result:?}");
        }
    }
}

#[test]
fn later_lambda_constrains_returned_reference_before_overload_selection() {
    let out = compare_program("returned-reference-sibling", r#"package demo;
        import java.util.function.*;
        class Main {
            static void take(Object o) {}
            static <T> T test(Function<Integer,Consumer<T>> maker, Function<Integer,T> f) {
                return f.apply(1);
            }
            static String pick(Object o) { return "Object"; }
            static String pick(String o) { return "String"; }
            public static void main(String[] args) {
                var v = test(b -> Main::take, i -> "abc");
                System.out.println(pick(v));
            }
        }"#);
    assert_eq!(out, b"String\n");
}

#[test]
fn returned_reference_keeps_checked_exception_inference() {
    compare_program("returned-reference-throws", r#"package demo;
        import java.util.function.Function;
        import java.io.IOException;
        class Main {
            interface Sink<T,E extends Exception> { void call(T x) throws E; }
            void take(Object value) throws IOException { System.out.println(value); }
            static <T,E extends Exception> void use(Function<Main,Sink<T,E>> maker) throws E {
                maker.apply(new Main()).call(null);
            }
            public static void main(String[] args) throws Exception {
                use(b -> b::take);
            }
        }"#);
}

#[test]
fn returned_reference_waits_for_sibling_before_inferring_throws() {
    compare_program("returned-reference-input-throws", r#"package demo;
        import java.util.function.Function;
        import java.io.IOException;
        class Main {
            interface Sink<T,E extends Exception> { void call(T x) throws E; }
            void take(String value) throws IOException { System.out.println(value); }
            static <T,E extends Exception> void use(Function<Main,Sink<T,E>> maker,
                                                   Function<Integer,T> later) throws E {
                maker.apply(new Main()).call(later.apply(1));
            }
            public static void main(String[] args) throws IOException {
                use(b -> b::take, i -> "ok");
            }
        }"#);
}

#[test]
fn calls_with_undetermined_arguments_select_the_overload_javac_selects() {
    compare_program(
        "undetermined-argument-overloads",
        r#"package demo;
        import java.util.*;
        public class Main {
            static Object value = "v";
            @SuppressWarnings("unchecked")
            static <V> V attr(Object o, String k) { return (V) value; }
            @SuppressWarnings("unchecked")
            static <T extends Comparable<? super T>> T col(String s) { return (T) value; }
            @SuppressWarnings("unchecked")
            static <T extends Number> T num() { return (T) (Object) 7; }
            static <T> List<T> lst(T t) { return Arrays.asList(t); }
            static <T extends Comparable<? super T>> T maxOf(Collection<? extends T> c) {
                return c.iterator().next();
            }
            static void c2(Comparable<?> c) { System.out.println("Comparable"); }
            static void c2(Object c) { System.out.println("Object"); }
            static void n2(Number n) { System.out.println("Number"); }
            static void n2(Object n) { System.out.println("Object"); }
            static void s3(String s) { System.out.println("String"); }
            static void s3(StringBuffer s) { System.out.println("StringBuffer"); }
            static void s3(Object s) { System.out.println("Object"); }
            public static void main(String[] args) {
                var sb = new StringBuilder();
                sb.append(lst(maxOf(lst(attr(3, "k")))).get(0));
                sb.append(Optional.of(maxOf(lst(attr(3, "k")))).get());
                sb.append(Optional.of(col("a")).get());
                System.out.println(sb);
                System.out.println(Optional.of(col("a")).get());
                System.out.println(String.valueOf(lst(col("a")).get(0)));
                s3(Optional.of(col("a")).get());
                s3(lst(lst(col("a"))).get(0).get(0));
                c2(Optional.of(col("a")).get());
                c2(lst(maxOf(lst(attr(3, "k")))).get(0));
                n2(Optional.of(num()).get());
                n2(lst(num()).get(0));
                var v = Optional.of(num()).get();
                n2(v);
            }
        }"#,
    );
}

#[test]
fn undetermined_arguments_keep_their_enclosing_calls_applicable() {
    compare_program(
        "undetermined-argument-applicability",
        r#"package demo;
        import java.util.*;
        import java.util.concurrent.CompletableFuture;
        import java.util.function.*;
        import java.util.stream.*;
        public class Main {
            static Object value = 7;
            @SuppressWarnings("unchecked")
            static <V> V attr(String k) { return (V) value; }
            @SuppressWarnings("unchecked")
            static <N extends Number> N num() { return (N) value; }
            static <T> T id(T t) { return t; }
            static <T> T first(T a, T b) { return a; }
            static <T> List<T> lst(T t) { return Arrays.asList(t); }
            static <A, R> R let(A a, Function<? super A, ? extends R> f) { return f.apply(a); }
            static <A> A tap(A a, Consumer<? super A> f) { f.accept(a); return a; }
            static <A> void pair(A a, List<A> l) { System.out.println(a + " " + l); }
            interface Matcher<T> {}
            static <T> Matcher<T> equalTo(T t) { return null; }
            static <T> void assertThat(T a, Matcher<? super T> m) { System.out.println(a); }
            static void o(Object x) { System.out.println(x); }
            public static void main(String[] args) {
                List<Integer> li = new ArrayList<>(List.of(1, 2));
                List<String> ls = List.of("a");
                Collections.fill(new ArrayList<>(li), attr("i"));
                assertThat(num(), equalTo(attr("s")));
                o(let(first(li, List.of()), x -> x.size()));
                o(let(num(), x -> "a"));
                var r = tap(num(), x -> o(x));
                o(ls.stream().reduce(num(), (a, b) -> a, (a, b) -> a));
                o(CompletableFuture.completedFuture(1)
                    .thenCombine(CompletableFuture.completedFuture(num()), (x, y) -> "s").join());
                pair(num(), List.of());
                o(Collections.max(lst(id(attr("i")))));
                o(lst(Collections.max(lst(id(attr("i"))))).get(0));
                o(let(let("a", wid(x -> 1)), id(y -> y)));
                o(let(let("a", wid(x -> 1)), y -> y));
                Collector<? super String, ?, ?> c = first(
                    sorted(Comparator.reverseOrder()), Collectors.groupingBy((String x) -> "k"));
                o(ls.stream().collect(c));
            }
            static <X extends Function<? super String, ? extends Integer>> X wid(X x) { return x; }
            static <T> Collector<T, ?, List<T>> sorted(Comparator<? super T> c) {
                return Collectors.toList();
            }
            static <T> Collector<T, ?, List<T>> sorted(Predicate<? super T> p) {
                return Collectors.filtering(p, Collectors.toList());
            }
        }"#,
    );
}

/// javac finds no common bound for `T` below another variable below a third one, so the
/// `Callable` is not applicable.
#[test]
fn recursive_bounds_of_undetermined_arguments_select_the_overload_of_javac() {
    compare_program(
        "recursive-bound-arguments",
        r#"package demo;
        import java.util.*;
        import java.util.concurrent.Callable;
        import java.util.function.*;
        public class Main {
            @SuppressWarnings("unchecked")
            static <T extends Comparable<? super T>> T col(String s) { return (T) s; }
            @SuppressWarnings("unchecked")
            static <V> V setting(String s) { return (V) s; }
            static <E> List<E> one(E e) { return Arrays.asList(e); }
            static <T extends Comparable<? super T>> T largest(Collection<? extends T> c) {
                return c.iterator().next();
            }
            static <A, R> R let(A a, Function<? super A, ? extends R> f) { return f.apply(a); }
            static void submit(Runnable r) { System.out.println("Runnable"); }
            static <T> void submit(Callable<T> c) { System.out.println("Callable"); }
            static void show(Comparable<?> c) { System.out.println("Comparable"); }
            static void show(Object o) { System.out.println("Object"); }
            public static void main(String[] args) {
                submit(() -> Objects.requireNonNull(col("id")));
                submit(() -> col("id"));
                var r = let(largest(one(setting("k"))), x -> Optional.of(x));
                r.ifPresent(x -> show(x));
                String waiting = largest(one(with(x -> "lambda")));
                System.out.println(waiting);
                show(fold(col("fold"), List.of(), x -> x));
            }
            @SuppressWarnings("unchecked")
            static <M> M with(Function<M, String> f) { return (M) f.apply(null); }
            static <X> X fold(X x, List<X> l, Function<X, X> f) { return f.apply(x); }
        }"#,
    );
}

#[test]
fn nested_recursive_bounds_keep_concrete_targets_and_sibling_constraints() {
    compare_program(
        "nested-recursive-siblings",
        r#"package demo;
        import java.util.*;
        import java.util.concurrent.Callable;
        import java.util.function.*;
        public class Main {
            @SuppressWarnings("unchecked") static <T> T any(String s) { return (T) s; }
            @SuppressWarnings("unchecked") static <T extends Comparable<? super T>> T key(String s) { return (T) s; }
            static <K extends Comparable<? super K>, V extends K> V get(String k) { return (V) k; }
            static <T extends Comparable<? super T>> T max(T a, T b) { return a; }
            static <X> X fold(X x, List<X> xs, Function<X, X> f) { return x; }
            static <T> T tx(Supplier<T> s) { return s.get(); }
            static <T> T first(T a, T b) { return a; }
            static void submit(Runnable r) { System.out.println("runnable"); }
            static <T> void submit(Callable<T> c) { System.out.println("callable"); }
            static void show(Object o) { System.out.println("object"); }
            static void show(String s) { System.out.println("string"); }
            static void show(Collection<?> c) { System.out.println("collection"); }
            static void check(Object o) { System.out.println("object"); }
            static void check(Number o) { System.out.println("number"); }
            static void check(CharSequence o) { System.out.println("chars"); }
            static void check(Comparable<?> o) { System.out.println("comparable"); }
            public static void main(String[] args) {
                show(Objects.requireNonNull(max(any("a"), any("b"))));
                show(first(max(any("a"), any("b")), any("c")));
                show(tx(() -> max(any("a"), any("b"))));
                check(first(max(any("a"), any("b")), any("c")));
                submit(() -> fold(Objects.requireNonNull(key("id")), List.of(), Object::toString));
                System.out.println(Arrays.asList("a", Objects.requireNonNullElse(get("b"), null)));
            }
        }"#,
    );
}

#[test]
fn varargs_array_in_a_forwarded_lambda_uses_the_inferred_component() {
    let output = compare_program("forwarded-varargs-component", r#"package demo;
import java.util.function.Function;
public class Main {
    static <X> X id(X x) { return x; }
    static <X extends Number & Comparable<X>> X numbers(X... xs) {
        System.out.println(xs.getClass().getComponentType());
        return null;
    }
    static <T,U extends T,V extends U> V call(T t, U u, Function<? super V,? extends U> f) {
        f.apply(null);
        return null;
    }
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends Iterable<X>> X elements(X... xs) {
        System.out.println(xs.getClass().getComponentType());
        return null;
    }
    static <X> X any() { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    static String test(boolean flag) {
        return pick(flag ? call(1, any(), x -> flag ? id(numbers()) : null) : null);
    }
    static String select(Object x) { return "object"; }
    static String select(java.util.List<?> x) { return "specific"; }
    static String direct(boolean flag) {
        return pick(call(1, null, x -> flag ? id(numbers(null, null)) : null));
    }
    static String branch(boolean flag) {
        return select(flag ? call(1, null, x -> flag ? id(numbers(null, flag ? null : null)) : null) : null);
    }
    static <X extends Number & Comparable<X>> X rows(X[]... xs) {
        System.out.println(xs.getClass().getComponentType());
        return null;
    }
    static String matrix(boolean flag) {
        return pick(call(1, null, x -> flag ? id(rows(null, flag ? null : null)) : null));
    }
    static String withInterface(boolean flag) {
        return pick(flag ? call(value(), null, x -> flag ? id(elements()) : null) : null);
    }
    public static void main(String[] args) {
        System.out.println(test(false));
        System.out.println(test(true));
        System.out.println(withInterface(true));
        System.out.println(direct(true));
        System.out.println(branch(true));
        System.out.println(matrix(true));
    }
}"#);
    assert_eq!(output, concat!(
        "specific\nclass java.lang.Integer\nspecific\nclass java.lang.Object\nobject\n",
        "class java.lang.Integer\nspecific\nclass java.lang.Integer\nspecific\n",
        "class [Ljava.lang.Integer;\nspecific\n",
    ).as_bytes());
}

#[test]
fn nested_recursive_arguments_use_the_expanded_varargs_target() {
    compare_program(
        "recursive-expanded-varargs",
        r#"package demo;
        import java.util.*;
        import java.util.function.Consumer;
        public class Main {
            @SuppressWarnings("unchecked") static <T extends Comparable<? super T>> T key(String s) { return (T) s; }
            static <T> T any(String s) { return null; }
            static <E extends Enum<E>> E enm(String s) { return null; }
            static <A> A also(A a, Consumer<? super A> f) { f.accept(a); return a; }
            static void show(Object o) { System.out.println("object"); }
            static void show(Comparable<?> o) { System.out.println("comparable"); }
            static <O> O either(O a, O b, O... c) { return a; }
            static <T extends Comparable<? super T>> void check(T t) { System.out.println("comparable"); }
            static <T> void check(List<? extends T> t) { System.out.println("list"); }
            static <T> void check(T t) { System.out.println("object"); }
            static void check(String t) { System.out.println("string"); }
            public static void main(String[] args) {
                Arrays.asList(key("a"), also(any("b"), p -> show(p)));
                try { check(either(key("a"), key("b"), enm("c"))); }
                catch (ClassCastException e) { System.out.println("cast"); }
                check(Objects.requireNonNull(max(key("a"), key("b"))));
            }
            static <T extends Comparable<? super T>> T max(T a, T b) { return a; }
        }"#,
    );
}

#[test]
fn grouping_lambda_with_recursive_result_keeps_its_input_type() {
    compare_program(
        "grouping-recursive-result",
        r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        public class Main {
            @SuppressWarnings("unchecked")
            static <T extends Comparable<? super T>> T key(String s) { return (T) s; }
            @SuppressWarnings("unchecked")
            static <T> T any(String s) { return (T) s; }
            static <T> T either(T a, T b) { return a; }
            public static void main(String[] args) {
                var a = Stream.of(1, 2).collect(Collectors.groupingBy(x -> {
                    if (x == 1) return "one";
                    return either(any("two"), key("b"));
                }));
                var b = Stream.of(1, 2).collect(Collectors.groupingBy(x -> {
                    if (x == 1) return "one";
                    return Objects.requireNonNull(key("two"));
                }));
                System.out.println(a.get("two"));
                System.out.println(b.get("one"));
            }
        }"#,
    );
}

#[test]
fn concrete_and_dependent_bounds_survive_nested_overload_resolution() {
    compare_program(
        "nested-call-bound-dependencies",
        r#"package demo;
        import java.util.*;
        import java.util.concurrent.Callable;
        import java.util.function.Function;
        public class Main {
            static class X extends ArrayList<X> {}
            @SuppressWarnings("unchecked")
            static <T extends List<T>> T list() { return (T) new X(); }
            static <T extends Number & Comparable<T>> T num() { return null; }
            static <K extends Comparable<? super K>, V extends K> V sub() { return null; }
            static <T> T any() { return null; }
            static <T extends CharSequence> T cs() { return null; }
            static <T extends Comparable<? super T>> T max(T a, T b) { return a; }
            static <T> T id(T a) { return a; }
            static <T> T first(T a, T b) { return a; }
            static <T> T same(T a, Function<T, T> f) { return a; }
            static void task(Runnable r) { System.out.println("runnable"); }
            static <T> void task(Callable<T> c) { System.out.println("callable"); }
            static void show(Object x) { System.out.println("object"); }
            static void show(Comparable<?> x) { System.out.println("comparable"); }
            static void text(Object x) { System.out.println("object"); }
            static void text(CharSequence x) { System.out.println("chars"); }
            public static void main(String[] args) {
                var v = first(list(), "s");
                text(v);
                task(() -> first(list(), "s"));
                task(() -> id(num()));
                task(() -> same(sub(), Object::toString));
                task(() -> same(max(cs(), any()), Object::toString));
                show(id(sub()));
                show(max(cs(), any()));
                text(max(any(), any()));
            }
        }"#,
    );
}

#[test]
fn nested_identity_calls_retain_the_target_and_value() {
    let chain = "id(".repeat(100) + "s" + &")".repeat(100);
    let source = format!(
        r#"package demo;
        public class Main {{
            static <T> T id(T t) {{ return t; }}
            static Object f(String s) {{ return {chain}; }}
            public static void main(String[] args) {{ System.out.println(f("ok")); }}
        }}"#
    );
    compare_program("nested-identity-target", &source);
}

#[test]
fn joint_inference_preserves_wildcards_of_lambda_array_reads() {
    compare_program("joint-array-wildcard", r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Main {
            static <X> X get() { return null; }
            static <A,T> T let(A a, Function<? super A,T> f) { return f.apply(a); }
            public static void main(String[] args) {
                List<?>[] lists = { List.of("ok") };
                var x = let(get(), s -> lists[0]);
                System.out.println(x.get(0));
            }
        }"#);
}

#[test]
fn exact_reference_return_constrains_a_recursive_input() {
    let output = compare_program(
        "recursive-reference-input",
        r#"package demo;
import java.io.Serializable;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X get() { return null; }
    static <T> T id(T x) { return x; }
    static <A> A same(A a, Function<A, A> f) { return f.apply(a); }
    static Integer number(Serializable x) { return 17; }
    static String text(CharSequence x) { return "ok"; }
    public static void main(String[] args) {
        var x = same(id(get()), Main::number);
        var y = same(id(get()), Main::text);
        System.out.println(x + " " + y);
    }
}"#,
    );
    assert_eq!(output, b"17 ok\n");
}

#[test]
fn recursive_callback_results_do_not_hide_incompatible_bounds() {
    let w = Workspace::new("recursive-callback-rejection");
    let source = w.0.join("Test.java");
    let template = r#"import java.util.*;
        import java.util.function.*;
        class Test {
            static <A extends BOUND> A value() { return null; }
            static <A extends BOUND> A from(String s) { return null; }
            static <T> T id(T t) { return t; }
            static <T> List<T> list(T t) { return null; }
            static <T> T last(List<? extends T> values) { return null; }
            static <T> T get(Supplier<T> s) { return s.get(); }
            static <T> T first(T t, T u) { return t; }
            static Integer number(java.io.Serializable x) { return 1; }
            static <T> T withResult(T t, Function<T,T> f, Supplier<T> s) { return t; }
            static <T> T same(T t, T u, List<T> ts) { return t; }
            static <T extends java.io.Serializable> T serial(T t, T u) { return t; }
            static <T,R> R map(T t, Function<? super T,? extends R> f) { return null; }
            static <T,U> U with(T t, U u, Function<T,U> f) { return f.apply(t); }
            static <T,U extends T,V extends U> U link(T t, Function<T,U> f) { return f.apply(t); }
            static <T,U extends T,V extends U> V deep(T t, U u, Function<T,V> f) { return null; }
            static <A> A any() { return null; }
            static <T,U extends T> T both(T t, Function<T,U> f) { return t; }
            static <T,U extends T> T via(T t, Function<? super T,? extends U> f) { return t; }
            static <T> void all(T... values) {}
            static void use(Comparable<?> c) {}
            static void use(Object o) {}
            void run() { CALL; }
        }"#;
    for (bound, call) in [
        ("CharSequence & Comparable<A>", "var x = first(id(value()), new Integer[0])"),
        ("Comparable<A>", "var x = serial(id(new Integer[0]), value())"),
        ("Comparable<A>", r#"var x = withResult(id(value()), Test::number, () -> "s")"#),
        ("Comparable<? super A>", r#"var x = same(id(1), id("s"), list(value()))"#),
        ("Comparable<A>", r#"var x = first(id(id(value())), "s")"#),
        ("Comparable<? super A>", r#"var x = first(last(list(value())), "s")"#),
        ("Number & Comparable<A>", "use(get(() -> value()))"),
        ("Runnable & Comparable<? super A>", "use(get(() -> value()))"),
        ("List<A>", "var x = first(get(() -> value()), \"s\")"),
        ("Comparable<A>", "var x = id(map(value(), v -> value()))"),
        ("Comparable<A>", "Object x = id(map(value(), v -> from(null)))"),
        ("Comparable<A>", r#"Object x = id(map("s", v -> value()))"#),
        ("Comparable<A>", r#"Object x = id(map("s", v -> from("text")))"#),
        ("Comparable<? super A>", "all(map(value(), v -> v))"),
        ("Number & Comparable<A>", r#"Comparable<?> x = map("s", (String v) -> value())"#),
        ("Comparable<A>", r#"Number x = map("s", v -> id(value()))"#),
        ("Comparable<A>", "Object[] x = link(value(), v -> value())"),
        ("Comparable<A>", "Integer[] x = deep(value(), null, v -> any())"),
        ("java.io.Serializable & Comparable<A>", "Comparable<?> o = via(value(), x -> value())"),
        ("Comparable<A>", "use(both(value(), x -> x))"),
        ("Comparable<A>", "Comparable<?> o = both(id(value()), x -> value())"),
        ("Comparable<A>", "Object o = both(value(), x -> 1)"),
        ("Number & Comparable<A>", "Object o = both(value(), x -> value())"),
        ("Comparable<A>", "String[] x = with(1, null, v -> value())"),
        ("Comparable<A>", "CharSequence x = with(1, value(), v -> id(value()))"),
    ] {
        std::fs::write(&source, template.replace("BOUND", bound).replace("CALL", call)).unwrap();
        let mut raw = ravac();
        raw.arg("-XDrawDiagnostics");
        for mut compiler in [common::jdk("javac"), ravac(), raw] {
            let result = compiler.arg(&source).output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{bound} {call}: {result:?}");
        }
    }
}

#[test]
fn fresh_lambda_result_must_accept_its_lower_bound_after_rollback() {
    let source = r#"import java.util.List;
import java.util.function.Function;
class Test {
    static <A extends Comparable<A>> A value() { return null; }
    static <T> List<T> list(T t) { return null; }
    static <T, R> R map(T t, Function<T, R> f) { return f.apply(t); }
    static <T> void pair(T a, List<T> b) {}
    void check(boolean flag) {
        pair(map(value(), x -> x), list(value()));
        pair(map(value(), x -> flag ? x : null), list(value()));
        pair(map(value(), x -> x), list(null));
        pair(map(value(), x -> "s"), list(value()));
    }
}
"#;
    let diagnostics = compare_diagnostics("fresh-lambda-result", &[("Test.java", source)], &[]);
    assert_eq!(diagnostics.matches("incompatible.ret.type.in.lambda").count(), 2);
}

#[test]
fn sibling_dependent_bounds_do_not_narrow_nested_call_results() {
    let out = compare_program("dependent-sibling-cast", r#"package demo;
        class Main {
            static <X extends Number> X num() { return null; }
            @SuppressWarnings("unchecked")
            static <X extends CharSequence> X seq() { return (X) "ok"; }
            static <X extends Comparable<? super X>, Y extends X> Y sub() { return null; }
            static <X> X pick(X x, X y) { return y; }
            static <A,B> void accept(A a, B b) { System.out.println(a); }
            public static void main(String[] args) {
                accept(pick(num(), seq()), sub());
            }
        }"#);
    assert_eq!(out, b"ok\n");
}

#[test]
fn nested_callbacks_with_concrete_results_preserve_fresh_inputs() {
    let w = Workspace::new("concrete-callback-results");
    let source = w.0.join("Test.java");
    std::fs::write(&source, r#"import java.util.function.*;
        class Test {
            static <X extends Comparable<X>> X key() { return null; }
            static <X extends Number> X number() { return null; }
            static String fixed() { return "s"; }
            static <V,W> W second(V v, W w) { return w; }
            static <W> W first(W... values) { return values[0]; }
            static <T> T id(T t) { return t; }
            static <A,T> T map(A a, Function<? super A,? extends T> f) { return null; }
            static <T> T merge(T t, Supplier<T> f) { return t; }
            static void take(Comparable<?> c) {}
            static void take(Object o) {}
            void run() {
                var x = id(map(key(), Object::toString));
                take(map(key(), s -> s.toString()));
                take(map(key(), s -> fixed()));
                take(map(key(), s -> second(s, "s")));
                take(map(key(), s -> first(key(), "s")));
                take(map(key(), s -> id(second(s, fixed()))));
                take(map(key(), s -> id("s")));
                take(map(key(), s -> id(s.toString())));
                take(merge(number(), () -> "s"));
            }
        }"#).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let result = compiler.arg(&source).output().unwrap();
        assert!(result.status.success(), "{result:?}");
    }
}

#[test]
fn mixed_callback_returns_require_consistent_descriptor_inputs() {
    let w = Workspace::new("mixed-return-inputs");
    let source = w.0.join("Test.java");
    let template = r#"import java.util.function.*;
        class Test {
            void take(String s) {}
            static <T> void use(Function<Test, Consumer<T>> f, Supplier<T> value) {}
            void run(boolean b) { CALL; }
        }"#;
    for (call, accepted) in [
        ("use((Test r) -> { if (b) return x -> {}; return r::take; }, () -> null)", false),
        ("use((Test r) -> { if (b) return r::take; return x -> {}; }, () -> null)", false),
        ("use((Test r) -> { if (b) return x -> {}; return r::take; }, () -> \"s\")", true),
        ("use(r -> { if (b) return r::take; return (String x) -> {}; }, () -> null)", false),
        ("use(r -> { if (b) return x -> {}; return (Object x) -> {}; }, () -> \"s\")", false),
    ] {
        std::fs::write(&source, template.replace("CALL", call)).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let result = compiler.arg(&source).output().unwrap();
            assert_eq!(result.status.code(), Some(i32::from(!accepted)), "{call}: {result:?}");
        }
    }
}

#[test]
fn supplier_results_keep_recursive_bounds_in_assignments() {
    let out = compare_program("supplier-recursive-assignment", r#"package demo;
        import java.util.function.Supplier;
        class Main {
            static <X extends Number & Comparable<X>> X value() { return null; }
            static <T> T get(Supplier<T> s) { return s.get(); }
            static <T> T read(Supplier<? extends T> s) { return s.get(); }
            static String pick(Object o) { return "object"; }
            static String pick(Number n) { return "number"; }
            public static void main(String[] args) {
                Object a = get(() -> value());
                Number b = read(() -> { return value(); });
                var c = get(() -> value());
                System.out.println(pick(a) + " " + pick(b) + " " + pick(c));
            }
        }"#);
    assert_eq!(out, b"object number object\n");
}

#[test]
fn nested_lambda_probes_restore_the_stack_before_exception_handlers() {
    let output = compare_program(
        "inference-lambda-catch-stack",
        r#"package demo;
import java.util.function.Supplier;
import java.util.stream.IntStream;
class Main {
    static <X> Supplier<X> wrap(Supplier<X> s) { return s; }
    public static void main(String[] args) {
        var r = IntStream.range(0, 2).mapToObj(i -> {
            var x = i + 1;
            return wrap(() -> {
                System.out.print(x);
                String s;
                try { s = "ok"; } catch (RuntimeException e) { throw e; }
                return s;
            }).get();
        }).toList();
        System.out.println(r);
    }
}"#,
    );
    assert_eq!(output, b"12[ok, ok]\n");
}

#[test]
fn recursive_factory_result_in_a_lambda_keeps_its_wildcard_target() {
    let output = compare_program("recursive-factory-in-map", r#"package demo;
import java.util.Optional;
class Main<E extends Main<E>> {
    static class Base<T> {
        static <X> Base<X> of(Object a, Object b) { throw new AssertionError(); }
    }
    static class Desc<E extends Main<E>> extends Base<E> {
        static <E extends Main<E>> Desc<E> of(String a, String b) { return new Desc<>(); }
    }
    static Optional<Desc<?>> describe(Optional<String> name) {
        return name.map(s -> Desc.of(s, "x"));
    }
    public static void main(String[] args) {
        System.out.println(describe(Optional.of("a")).isPresent());
    }
}"#);
    assert_eq!(output, b"true\n");
}

#[test]
fn recursive_results_in_identity_lambdas_and_nested_suppliers() {
    let output = compare_program("recursive-lambda-targets", r#"package demo;
import java.util.function.*;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <T, U> U map(T value, Function<T,U> f) { return f.apply(value); }
    static <T> T get(Supplier<T> s) { return s.get(); }
    static <T> T first(T a, T b) { return a; }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    static Object direct() { return map(value(), x -> x); }
    static Object nested() { return first(map(value(), x -> x), "s"); }
    static String conditional(boolean flag) { return pick(get(() -> flag ? value() : null)); }
    public static void main(String[] args) {
        System.out.println(pick(direct()) + " " + pick(nested()));
        System.out.println(conditional(true) + " " + conditional(false));
    }
}"#);
    assert_eq!(output, b"object object\nnumber number\n");
}

#[test]
fn lifted_upper_bound_conflicts_depend_on_the_enclosing_formal() {
    let w = Workspace::new("lifted-upper-conflict");
    let source = w.0.join("Test.java");
    let template = r#"import java.util.*;
        class Test {
            static <X extends Number> X value() { return null; }
            static <T> T first(T a, T b) { return a; }
            static <T> T id(T a) { return a; }
            static Object test() { return CALL; }
        }"#;
    for (call, valid) in [
        (r#"first(value(), "s")"#, true),
        (r#"id(first(value(), "s"))"#, false),
        (r#"first(List.of(id(value())), List.of("s"))"#, true),
    ] {
        std::fs::write(&source, template.replace("CALL", call)).unwrap();
        let mut raw = ravac();
        raw.arg("-XDrawDiagnostics");
        for mut compiler in [common::jdk("javac"), ravac(), raw] {
            let result = compiler.arg(&source).output().unwrap();
            assert_eq!(result.status.code(), Some(i32::from(!valid)), "{call}: {result:?}");
        }
    }
}

#[test]
fn numeric_overloads_keep_the_nested_conditional_diagnostic() {
    compare_diagnostics(
        "numeric-overload-nested-callback",
        &[("Test.java", r#"import java.util.function.Function;
class Test {
    static Double read(Function<String, Double> fn) { return fn.apply("x"); }
    static void pick(int x) {}
    static void pick(double x) {}
    static void test(boolean p) { pick(p ? read(s -> missing) : 1); }
}"#)],
        &[],
    );
}

#[test]
fn recursive_supplier_results_keep_wildcard_overloads_and_intersection_checks() {
    let source = r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T get(Supplier<T> f) { return f.get(); }
    static String pick(Object x) { return "object"; }
    static String pick(Comparable<?> x) { return "comparable"; }
    public static void main(String[] args) {
        System.out.println(pick(get(() -> value())));
    }
}"#;
    assert_eq!(compare_program("recursive-supplier-wildcard-overload", source), b"comparable\n");
    let w = Workspace::new("recursive-supplier-intersection");
    let file = w.0.join("Main.java");
    let template = r#"import java.util.function.Supplier;
class Main {
    static <X extends BOUND> X value() { return null; }
    static <T> T get(Supplier<T> f) { return f.get(); }
    static void pick(TARGET x) {}
    void test() { pick(get(() -> value())); }
}"#;
    for (bound, target) in [
        ("Number & Comparable<X>", "Comparable<?>"),
        ("Iterable<X>", "java.util.List<?>"),
    ] {
        std::fs::write(&file, template.replace("BOUND", bound).replace("TARGET", target)).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let result = compiler.arg(&file).output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{bound} -> {target}: {result:?}");
        }
    }
}

#[test]
fn nested_suppliers_keep_fresh_variables_without_an_inference_target() {
    compare_program(
        "unconstrained-recursive-supplier",
        r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends Number & Comparable<X>> List<X> items() { return List.of(); }
    static <T> T get(Supplier<T> s) { return s.get(); }
    static <T> T read(Supplier<? extends T> s) { return s.get(); }
    static String check(Object o) { return "object"; }
    static String pick(Object o) { return "object"; }
    static String pick(String s) { return "string"; }
    public static void main(String[] args) {
        System.out.println(check(get(() -> value())));
        System.out.println(pick(read(() -> items())));
    }
}"#,
    );
}

#[test]
fn dependent_lambda_results_keep_the_fixed_arity_array_target() {
    let output = compare_program(
        "dependent-array-target",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T id(T t) { return t; }
    static <T,U extends T> U mix(T t, Function<T,U> f) { return f.apply(t); }
    static String pick(Object o) { return "object"; }
    static String pick(Object... a) { return a == null ? "null" : "length " + a.length; }
    public static void main(String[] args) {
        System.out.println(pick(mix(value(), x -> null)));
        System.out.println(pick(mix(value(), x -> value())));
        System.out.println(pick(mix(value(), x -> id(value()))));
        System.out.println(pick(mix(new int[0], x -> null)));
        System.out.println(pick(mix(1, x -> null)));
        System.out.println(pick(mix(1, x -> value())));
        System.out.println(pick(mix(1, x -> id(value()))));
        System.out.println(pick(mix("s", x -> args.length == 0 ? value() : null)));
    }
}"#,
    );
    assert_eq!(output, b"null\n".repeat(8));
}

#[test]
fn concrete_lambda_result_keeps_the_target_of_a_fresh_intersection() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends CharSequence & Comparable<X>> X value() { return null; }
    static <T,U> U f(T t, U u, Function<T,U> h) { return h.apply(t); }
    static String pick(Object o) { return "Object"; }
    static String pick(Number o) { return "Number"; }
    public static void main(String[] args) {
        System.out.println(pick(f(1, value(), x -> 1)));
    }
}"#;
    let output = compare_program("fresh-intersection-target", source);
    assert_eq!(output, b"Number\n");
    compare_diagnostics("fresh-intersection-target-raw", &[("Main.java", source)], &[]);
}

#[test]
fn intersection_target_shared_through_a_parameterized_callback_input() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <T,U> U f(T t, U u, Function<java.util.List<U>,U> h) { return null; }
    static String pick(Object o) { return "Object"; }
    static String pick(Number o) { return "Number"; }
    public static void main(String[] args) {
        System.out.println(pick(f(1, text(), x -> 1)));
    }
}"#;
    let output = compare_program("shared-intersection-target", source);
    assert_eq!(output, b"Number\n");
    compare_diagnostics("shared-intersection-target-raw", &[("Main.java", source)], &[]);
}

#[test]
fn independent_recursive_arguments_do_not_reject_the_callback() {
    let source = r#"import java.util.function.Function;
class T {
    static <X extends Enum<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <R> R empty(Object x) { return null; }
    static <T,U extends T,V extends U> V link(T t, Function<U,V> f) { return f.apply(null); }
    static <T,U extends T,V extends U> V both(T t, Function<U,V> f, Function<String,Object> g) {
        return f.apply(null);
    }
    static void pick(Object x) {}
    static void pick(String x) {}
    void test() {
        pick(link(value(), x -> empty(value())));
        pick(link(value(), x -> id(empty(value()))));
        pick(both(value(), x -> null, y -> id(value())));
    }
}"#;
    let workspace = Workspace::new("independent-callback-inputs");
    let file = workspace.0.join("T.java");
    std::fs::write(&file, source).unwrap();
    success(ravac().arg(&file));
    compare_diagnostics("independent-callback-inputs-raw", &[("T.java", source)], &[]);
}

#[test]
fn forwarded_callback_results_keep_the_original_target_constraints() {
    let output = compare_program(
        "forwarded-callback-bounds",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X> X id(X x) { return x; }
    static <X> X any() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(link(list(), null, x -> id(any()))));
        System.out.println(pick(link(list(), null, x -> id(id(any())))));
    }
}"#,
    );
    assert_eq!(output, b"object\nobject\n");
}

#[test]
fn forwarded_callback_results_still_check_parameterized_class_bounds() {
    let workspace = Workspace::new("forwarded-callback-class-bounds");
    let source = workspace.0.join("T.java");
    let template = r#"import java.util.function.Function;
class T {
    static <X> X id(X x) { return x; }
    static <X extends BOUND> X value() { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static void pick(Object x) {}
    static void pick(String x) {}
    void test() { pick(link(value(), null, x -> id(value()))); }
}"#;
    for bound in ["java.util.ArrayList<X>", "Enum<X>"] {
        std::fs::write(&source, template.replace("BOUND", bound)).unwrap();
        let rejected = |mut compiler: std::process::Command| {
            let result = compiler.arg(&source).output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{bound}: {result:?}");
            String::from_utf8(result.stderr).unwrap()
        };
        assert_eq!(rejected(ravac()), rejected(common::jdk("javac")));
        let mut raw = ravac();
        raw.arg("-XDrawDiagnostics");
        rejected(raw);
    }
}

#[test]
fn chained_variable_bounds_preserve_the_overload_and_lambda_stack_map() {
    let output = compare_program(
        "chained-bounds-lambda-stack-map",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X> X any() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X value() { return null; }
    static <T,U extends T,V extends U> V deep(T t, U u, Function<T,V> f) { return f.apply(t); }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(deep(value(), null, x -> null)));
        System.out.println(pick(link(num(), null, x -> flag ? any() : null)));
        System.out.println(pick(deep(any(), null, x -> null)));
    }
}"#,
    );
    assert_eq!(output, b"object\nobject\nrunnable\n");
}

#[test]
fn dependent_lambda_results_keep_the_more_specific_enclosing_target() {
    let output = compare_program(
        "dependent-lambda-overload",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X value() { return null; }
    static <T,U extends T> U mix(T t, Function<T,U> f) { return f.apply(t); }
    static <T,U extends T,V extends U> V deep(T t, U u, Function<T,V> f) { return f.apply(t); }
    static String text(Object o) { return "object"; }
    static String text(String o) { return "string"; }
    static String number(Object o) { return "object"; }
    static String number(Number o) { return "number"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(text(mix(1, x -> any())));
        System.out.println(number(mix(value(), x -> flag ? value() : null)));
        System.out.println(number(deep(value(), null, x -> flag ? value() : null)));
    }
}"#,
    );
    assert_eq!(output, b"string\nnumber\nobject\n");
}

#[test]
fn a_concrete_sibling_still_constrains_the_dependent_callback_result() {
    let workspace = Workspace::new("dependent-callback-sibling");
    let file = workspace.0.join("Negative.java");
    let source = r#"import java.util.List;
import java.util.function.Function;
class Negative {
    static <X extends List<X>> X list() { return null; }
    static <T,U extends T> U side(T t, U u, Function<T,U> f) { return f.apply(t); }
    static void pick(Object o) {}
    static void pick(Number o) {}
    void test(boolean flag) { pick(side(list(), 1, x -> flag ? list() : null)); }
}"#;
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{compiler:?}: {output:?}");
    }
}

#[test]
fn null_lambda_results_preserve_fresh_inputs_during_overload_selection() {
    let output = compare_program(
        "fresh-input-null-result",
        r#"package demo;
import java.util.function.*;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T id(T t) { return t; }
    static <T> T get(Supplier<T> f) { return f.get(); }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static String pick(Object o) { return "object"; }
    static String pick(Comparable<?> o) { return "comparable"; }
    public static void main(String[] args) {
        System.out.println(pick(args.length == 0 ? map(value(), x -> null) : null));
        System.out.println(pick(id(get(() -> map(value(), x -> null)))));
    }
}"#,
    );
    assert_eq!(output, b"comparable\ncomparable\n");
}

#[test]
fn fresh_sibling_preserves_the_overload_for_conditional_lambda_results() {
    let output = compare_program(
        "fresh-sibling-conditional",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T,U> U map(T t, U u, Function<T,U> f) { return f.apply(t); }
    static String pick(Object o) { return "object"; }
    static String pick(CharSequence o) { return "sequence"; }
    static String run(boolean flag) {
        return pick(map(1, value(), x -> flag ? value() : null));
    }
    public static void main(String[] args) {
        System.out.println(run(true) + " " + run(false));
    }
}"#,
    );
    assert_eq!(output, b"sequence sequence\n");
}

#[test]
fn mapped_recursive_results_keep_the_overload_target() {
    compare_program(
        "mapped-recursive-results",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T,R> R map(T t, Function<? super T, ? extends R> f) { return f.apply(t); }
    static String pick(Object o) { return "object"; }
    static String pick(Number n) { return "number"; }
    static Object direct() { return map("s", (String x) -> value()); }
    static Number number() { return map("s", x -> value()); }
    public static void main(String[] args) {
        System.out.println(pick(direct()) + " " + pick(number()));
        System.out.println(pick(map("s", x -> value())));
    }
}"#,
    );
}

#[test]
fn a_receiver_is_inferred_independently_of_the_enclosing_invocation() {
    compare_program(
        "standalone-recursive-receiver",
        r#"package demo;
import java.util.function.Function;
class Main {
    @SuppressWarnings("unchecked")
    static <X extends Comparable<X>> X value() { return (X) Integer.valueOf(42); }
    static <T, R> R map(T t, Function<? super T, ? extends R> f) { return f.apply(t); }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(map("s", x -> value()).toString());
        System.out.println(map("s", x -> { return value(); }).equals(42));
        System.out.println(pick(map("s", x -> value()).hashCode()));
    }
}"#,
    );
}

#[test]
fn wildcard_target_precedes_declared_intersection_bounds() {
    let output = compare_program("intersection-wildcard-overload", r#"package demo;
        public class Main {
            static <X extends Number & Comparable<X>> X value() { return null; }
            static <X extends Comparable<X> & Runnable> X reversed() { return null; }
            static String pick(Object value) { return "object"; }
            static String pick(Comparable<?> value) { return "comparable"; }
            public static void main(String[] args) {
                System.out.println(pick(value()));
                System.out.println(pick(reversed()));
            }
        }"#);
    assert_eq!(output, b"object\ncomparable\n");
}

#[test]
fn value_lambda_keeps_the_selected_overload_with_recursive_inputs() {
    let output = compare_program("recursive-callable", r#"package demo;
        import java.util.concurrent.Callable;
        import java.util.function.Function;
        public class Main {
            static <A extends Comparable<A>> A value() { return null; }
            static <T,R> R map(T t, Function<? super T,? extends R> f) { return f.apply(t); }
            static void submit(Runnable r) { System.out.println("Runnable"); }
            static <T> void submit(Callable<T> c) { System.out.println("Callable"); }
            public static void main(String[] args) {
                submit(() -> map(value(), v -> v));
                submit(() -> { map(value(), v -> v); });
            }
        }"#);
    assert_eq!(output, b"Callable\nRunnable\n");
}

#[test]
fn lifted_wildcard_overloads_check_inherited_and_repeated_bounds() {
    let output = compare_program("lifted-wildcard-overloads", r#"package demo;
        import java.util.List;
        import java.util.function.*;
        @SuppressWarnings("unchecked")
        public class Main {
            interface Parent<X> {}
            interface Raw<X> extends Parent {}
            static <A extends Parent<A>> A direct() { return null; }
            static String raw(Object o) { return "object"; }
            static String raw(Raw<?> o) { return "raw"; }
            interface Child<X> extends Parent<Child<X>> {}
            static <A extends Parent<? super A>> A value() { return null; }
            static String child(Object o) { return "object"; }
            static String child(Child<?> o) { return "child"; }
            static <A extends Iterable<? extends A>> A seq() { return null; }
            static <A extends Iterable<?>> A any() { return null; }
            static <A extends Comparable<? super A> & java.io.Serializable> A key() { return null; }
            static <T> T get(Supplier<T> s) { return s.get(); }
            static <T,R> R map(T x, Function<? super T,? extends R> f) { return f.apply(x); }
            static <T> T first(T t, T u) { return t; }
            static String list(Object o) { return "object"; }
            static String list(List<?> o) { return "list"; }
            static String pick(Object o) { return "object"; }
            static String pick(Comparable<?> o) { return "comparable"; }
            public static void main(String[] args) {
                System.out.println(child(value()));
                System.out.println(raw(direct()));
                System.out.println(list(seq()));
                System.out.println(list(get(() -> seq())));
                System.out.println(list(get(() -> any())));
                System.out.println(pick(key()));
                System.out.println(pick(get(() -> key())));
                System.out.println(pick(map(1, x -> key())));
                System.out.println(pick(first(key(), 1)));
            }
        }"#);
    assert_eq!(output, b"child\nraw\nobject\nobject\nlist\ncomparable\nobject\ncomparable\ncomparable\n");
}

#[test]
fn deferred_lambda_result_is_resolved_before_concrete_siblings_fix_the_return_type() {
    let output = compare_program(
        "deferred-lambda-sibling",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends CharSequence> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static String pick(Object o) { return "object"; }
    static String pick(CharSequence o) { return "text"; }
    public static void main(String[] args) {
        var a = first(map(value(), x -> x), "s");
        var b = first("s", map(value(), x -> x));
        var c = first(first(map(map(value(), x -> x), x -> x), "s"), null);
        var d = first(map("s", x -> x), "s");
        System.out.println(pick(a) + " " + pick(b) + " " + pick(c) + " " + pick(d));
    }
}"#,
    );
    assert_eq!(output, b"object object object text\n");
}

#[test]
fn bounded_nested_results_share_inference_with_concrete_arguments() {
    let output = compare_program(
        "nested-bounded-results",
        r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X extends Number> X plain() { return null; }
    static <T> T first(T a, T b) { return a; }
    static String pick(Object o) { return "object"; }
    static String pick(Comparable<?> o) { return "comparable"; }
    static String serial(Object o) { return "object"; }
    static String serial(java.io.Serializable o) { return "serial"; }
    public static void main(String[] args) {
        var a = first(number(), "s");
        var b = first("s", number());
        var c = first(text(), 1);
        var d = first(number(), 1);
        var e = first(text(), "s");
        var f = first(plain(), "s");
        System.out.println(pick(a) + " " + pick(b) + " " + pick(c));
        System.out.println(pick(d) + " " + pick(e) + " " + serial(f));
    }
}"#,
    );
    assert_eq!(output, b"object object object\ncomparable comparable object\n");
}

#[test]
fn recursive_arguments_respect_all_concrete_lower_bounds() {
    let output = compare_program(
        "recursive-common-lower-bounds",
        r#"package demo;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T first(T a, T b, T c) { return a; }
    static String pick(Object o) { return "object"; }
    static String pick(Comparable<?> o) { return "comparable"; }
    public static void main(String[] args) {
        var mixed = first(1, value(), "s");
        var same = first(1, value(), 2);
        System.out.println(pick(mixed) + " " + pick(same));
    }
}"#,
    );
    assert_eq!(output, b"object comparable\n");
}

#[test]
fn inherited_upper_bound_does_not_block_recursive_inference() {
    let output = compare_program(
        "inherited-upper-bound",
        r#"package demo;
class Main {
    interface Tag {}
    static class Base implements Tag {}
    static class Item extends Base implements Comparable<Item> {
        public int compareTo(Item other) { return 0; }
    }
    static <X extends Comparable<X>> X value() { return null; }
    static <T extends Tag> T first(T a, T b) { return a; }
    static String pick(Tag o) { return "tag"; }
    static String pick(Base o) { return "base"; }
    public static void main(String[] args) {
        var a = first(value(), new Base());
        var b = first(value(), new Item());
        System.out.println(pick(a) + " " + pick(b));
    }
}"#,
    );
    assert_eq!(output, b"tag base\n");
}

#[test]
fn recursive_result_and_array_argument_are_resolved_together() {
    let output = compare_program(
        "recursive-array-sibling",
        r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <T> T first(T x, T y) { return x; }
    static String pick(Object o) { return "object"; }
    static String pick(java.io.Serializable s) { return "serial"; }
    public static void main(String[] args) {
        var a = first(number(), new Integer[0]);
        var b = first(new Integer[0], number());
        var c = first(1, new Integer[0]);
        System.out.println(pick(a) + " " + pick(b) + " " + pick(c));
    }
}"#,
    );
    assert_eq!(output, b"object object serial\n");
}

#[test]
fn nested_calls_keep_the_common_lower_bound_until_an_argument_changes_it() {
    let mut nested = String::from("\"value\"");
    for _ in 0..16 {
        nested = format!("first(id({nested}), \"other\")");
    }
    let source = format!(r#"package demo;
        public class Main {{
            static <T> T id(T x) {{ return x; }}
            static <T> T first(T x, T y) {{ return x; }}
            static String pick(Object x) {{ return "object"; }}
            static String pick(CharSequence x) {{ return "text"; }}
            static String pick(String x) {{ return "string"; }}
            public static void main(String[] args) {{
                System.out.println(pick({nested}));
                System.out.println(pick(first({nested}, new StringBuilder())));
                System.out.println(pick(first({nested}, new Object())));
            }}
        }}"#);
    assert_eq!(compare_program("common-lower-bound", &source), b"string\ntext\nobject\n");
}

#[test]
fn nested_lambdas_keep_the_component_type_of_a_varargs_call() {
    compare_program(
        "varargs-fresh-inputs",
        r#"package demo;
import java.util.Arrays;
import java.util.function.Function;
class Main {
    @SuppressWarnings("unchecked")
    static <A extends Comparable<A>> A val() { return (A) Integer.valueOf(17); }
    static <T, R> R map(T t, Function<? super T, ? extends R> f) { return f.apply(t); }
    @SafeVarargs static <T> void all(T... args) {
        System.out.println(args.getClass().getComponentType() + " " + Arrays.toString(args));
    }
    public static void main(String[] args) {
        all(map(val(), x -> x), map(val(), x -> x));
        all(map(val(), x -> { return x; }), 1);
        all(map(1, x -> new String[]{"s"}));
        System.out.println(Arrays.asList(map(val(), x -> x), map(val(), x -> x)));
    }
}"#,
    );
}

#[test]
fn object_target_keeps_nested_generic_arguments_unconstrained() {
    let output = compare_program("object-target-nested-bounds", r#"package demo;
        public class Main {
            static <N extends Number> N num() { return null; }
            static <T> T id(T value) { return value; }
            @SuppressWarnings("unchecked")
            static <T> T replace(T value) { return (T) "ok"; }
            @SafeVarargs static <T> Object component(T... values) {
                return values.getClass().getComponentType();
            }
            public static void main(String[] args) {
                var value = id(id(replace(num())));
                System.out.println(value);
                Object wide = component(id(num()), null);
                Object narrow = component(id(1), null);
                System.out.println(wide);
                System.out.println(narrow);
            }
        }"#);
    assert_eq!(output, b"ok\nclass java.lang.Object\nclass java.lang.Integer\n");
}

#[test]
fn recursive_lambda_return_uses_the_selected_reference_target() {
    let out = compare_program(
        "recursive-lambda-reference-target",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <T,R> R map(T t, Function<T,R> f) { return f.apply(t); }
    static String pick(Object x) { return "Object"; }
    static String pick(String x) { return "String"; }
    static String number(Object x) { return "Object"; }
    static String number(int x) { return "int"; }
    public static void main(String[] args) {
        System.out.println(pick(map(value(), x -> value())));
        System.out.println(number(map("abc", x -> value())));
        System.out.println(number(map(value(), x -> value())));
        System.out.println(number(map(args.length == 0 ? value() : null, x -> value())));
    }
}"#,
    );
    assert_eq!(out, b"String\nObject\nObject\nObject\n");
}

#[test]
fn unconstrained_nested_invocations_infer_object_until_a_target_is_supplied() {
    let mut expr = String::from("get()");
    for _ in 0..16 {
        expr = format!("pair({expr}, get())");
    }
    let source = format!(r#"package demo;
class Main {{
    static <T> T get() {{ return null; }}
    static <T> T pair(T x, T y) {{ return x; }}
    static String pick(Object x) {{ return "object"; }}
    static String pick(String x) {{ return "string"; }}
    public static void main(String[] args) {{
        var standalone = {expr};
        String targeted = {expr};
        System.out.println(pick(standalone));
        System.out.println(pick(targeted));
    }}
}}"#);
    assert_eq!(compare_program("unconstrained-pairs", &source), b"object\nstring\n");
}

#[test]
fn nested_identity_calls_resolve_outer_variables_before_the_bounded_result() {
    let output = compare_program(
        "nested-identity-outer-bounds",
        r#"package demo;
class Main {
    static <T> T id(T t) { return t; }
    static <N extends Number> N number() { return null; }
    static <C extends CharSequence> C text() { return null; }
    static String pick(Object o) { return "O"; }
    static String pick(Number n) { return "N"; }
    static String pick(CharSequence s) { return "C"; }
    public static void main(String[] args) {
        var a = number();
        var b = id(number());
        var c = id(id(id(text())));
        var d = text();
        System.out.println(pick(a) + pick(b) + pick(c) + pick(d));
    }
}"#,
    );
    assert_eq!(output, b"NOOC\n");
}

#[test]
fn lifted_recursive_lambda_keeps_the_enclosing_overload_target() {
    let output = compare_program(
        "recursive-lambda-selected-target",
        r#"package demo;
import java.util.function.Function;
import java.util.List;
class Main {
    static <X extends List<X>> X list() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static void pick(Object x) { System.out.println("object"); }
    static void pick(Integer x) { System.out.println("integer"); }
    public static void main(String[] args) { pick(link(1, null, x -> id(list()))); }
}"#,
    );
    assert_eq!(output, b"integer\n");
}

#[test]
fn lifted_recursive_lambda_respects_an_intermediate_class_bound() {
    let source = r#"import java.util.function.Function;
class T {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends Number> X bounded(X x) { return x; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return null; }
    static void pick(Object x) {}
    static void pick(Number x) {}
    static void test() { pick(link(num(), null, x -> bounded(list()))); }
}"#;
    let workspace = Workspace::new("recursive-lambda-intermediate-bound");
    let file = workspace.0.join("T.java");
    std::fs::write(&file, source).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let result = compiler.arg(&file).output().unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
    }
}

#[test]
fn substituted_intersection_does_not_make_a_fresh_variable_its_own_bound() {
    let source = r#"import java.util.function.Supplier;
class T {
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <T,U extends T,V extends U> V tied(T t, V u, Supplier<V> f) { return f.get(); }
    static void pick(Object x) {}
    static void pick(Runnable x) {}
    static void test() { pick(tied(str(), null, () -> thru(str()))); }
}"#;
    let workspace = Workspace::new("recursive-substituted-intersection");
    let file = workspace.0.join("T.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let result = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr)
            .contains("compiler.misc.incompatible.upper.bounds"), "{result:?}");
    }
    let result = ravac().arg(file).output().unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
}

#[test]
fn nested_callback_inference_propagates_the_selected_return_target() {
    let output = compare_program(
        "lifted-callback-lower-bound",
        r#"package demo;
import java.util.function.Function;
import java.util.function.Supplier;
class Main {
    static <X> X any() { return null; }
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static <X extends Number> X bounded(X x) { return x; }
    static <T,U extends T,V extends U> V chain(T t, Supplier<V> f) { return f.get(); }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(chain(fixed(), () -> fwd(any()))));
        System.out.println(pick(chain(fixed(), () -> bounded(any()))));
        System.out.println(pick(link(1, null, x -> fwd(list()))));
    }
}"#,
    );
    assert_eq!(output, b"number\nnumber\nnumber\n");
}

#[test]
fn lifted_dependencies_do_not_relax_unrelated_parameters_or_nested_wrappers() {
    let workspace = Workspace::new("lifted-callback-dependencies");
    for (name, source) in [
        ("Unrelated.java", r#"import java.util.function.Supplier;
class Unrelated {
    static <X> X any() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X,Y> X first(X x, Y y) { return x; }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    static void test() { pick(feed("s", () -> first(nums(), any()))); }
}"#),
        ("Forward.java", r#"import java.util.function.Function;
class Forward {
    static <X extends Enum<X>> X en() { return null; }
    static <X> X id(X x) { return x; }
    static <A,B extends A,C extends B> A thru(A x) { return x; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static void pick(Object x) {}
    static void pick(java.io.Serializable x) {}
    static void test() { pick(link(null, null, x -> thru(id(en())))); }
}"#),
    ] {
        let file = workspace.0.join(name);
        std::fs::write(&file, source).unwrap();
        let mut raw = ravac();
        raw.arg("-XDrawDiagnostics");
        for mut compiler in [common::jdk("javac"), ravac(), raw] {
            let output = compiler.arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{name}: {output:?}");
        }
    }
}

#[test]
fn callback_result_uses_only_its_own_constraints_for_overload_selection() {
    let output = compare_program(
        "callback-result-overload",
        r#"package demo;
import java.util.function.*;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <X, Y extends X> X forward(X x) { return x; }
    static <X, Y> Y consume(X arg) { return null; }
    static <T, U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static <T, U extends T, V extends U> V chain(T t, Supplier<V> f) { return f.get(); }
    static <T, U extends T, V extends U> V link(T t, U u, Function<U, V> f) { return f.apply(u); }
    static String pick(String s) { return "string"; }
    static String pick(Object o) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(feed(1, () -> consume(num()))));
        System.out.println(pick(chain(1, () -> consume(num()))));
        System.out.println(pick(link("s", null, x -> forward(low(num())))));
        System.out.println(pick(link("s", null, x -> forward(low(list())))));
    }
}
"#,
    );
    assert_eq!(output, b"string\nobject\nstring\nstring\n");
}

#[test]
fn a_concrete_lower_bound_on_the_callback_result_still_rejects_the_overload() {
    let workspace = Workspace::new("callback-result-concrete-bound");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, r#"
import java.util.function.Function;
class Bad {
    static <X extends Enum<X>> X num() { return null; }
    static <X, Y extends X> Y second(X x, Y y) { return y; }
    static <T, U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static void pick(Object x) {}
    static void pick(String x) {}
    static void test() { pick(link(null, null, x -> second(num(), 1))); }
}
"#).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn unbounded_supplier_result_does_not_bind_the_invocation_result() {
    let output = compare_program(
        "supplier-intermediate-result",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <T,U extends T,V extends U> V sep(T t, Supplier<U> f) { return null; }
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(java.io.Serializable x) { return "serial"; }
    public static void main(String[] args) {
        System.out.println(pick(sep(str(), () -> id(null))));
        System.out.println(pick(sep("s", () -> id(str()))));
        System.out.println(pick(sep(str(), () -> low(null))));
    }
}"#,
    );
    assert_eq!(output, b"object\nserial\nobject\n");
}

#[test]
fn intermediate_type_used_as_a_callback_input_remains_constrained() {
    let source = r#"import java.util.function.Function;
class T {
    static <T,U extends T,V extends U> V call(T t, Function<U,U> f) { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X id(X x) { return x; }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    static void test() { pick(call(num(), x -> id(num()))); }
}"#;
    for source in [source.to_owned(), source.replace("Function<U,U>", "Function<java.util.List<U>,U>")] {
        let workspace = Workspace::new("dependent-callback-input");
        let file = workspace.0.join("T.java");
        std::fs::write(&file, source).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn stack_map_uses_the_lambda_descriptor_erasure_for_variable_first_intersections() {
    let output = compare_program(
        "lambda-variable-first-verification",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X,Y> Y consume(X arg) { return null; }
    static <T,U extends T,V extends U> V call(T t, Function<V,U> f) { return null; }
    static void pick(Object x) {}
    static void pick(CharSequence x) {}
    static void test(boolean flag) {
        pick(call(num(), x -> flag ? consume("s") : null));
    }
    public static void main(String[] args) {
        test(false);
        System.out.println("ok");
    }
}"#,
    );
    assert_eq!(output, b"ok\n");
}

#[test]
fn stack_map_uses_the_erasure_of_a_capture_with_a_variable_first_bound() {
    let output = compare_program(
        "capture-variable-first-verification",
        r#"package demo;
class Main {
    static class Base {}
    interface Named { String name(); }
    static class Impl extends Base implements Named {
        public String name() { return "ok"; }
    }
    static class Box<X extends Named> {
        X x;
        Box(X x) { this.x = x; }
        X get() { return x; }
    }
    static <M extends Base> String read(Box<? extends M> box, boolean flag) {
        var value = box.x;
        if (flag) value = box.get();
        return value.name();
    }
    public static void main(String[] args) {
        Box<Impl> box = new Box<>(new Impl());
        System.out.println(read(box, false) + read(box, true));
    }
}"#,
    );
    assert_eq!(output, b"okok\n");
}

#[test]
fn callback_result_bound_respects_type_parameter_order() {
    let output = compare_program(
        "dependent-callback-declaration-order",
        r#"package demo;
import java.util.function.*;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <T,U extends T,V extends U> V forward(T t, BiFunction<U,V,U> f) { return null; }
    static <T,U extends T,V extends U> V call(T t, Function<V,U> f) { return null; }
    static <V extends U,U extends T,T> V reverse(T t, Function<V,U> f) { return null; }
    static String pick(CharSequence x) { return "specific"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(forward(value(), (x,y) -> x)));
        System.out.println(pick(call(num(), x -> x)));
        System.out.println(pick(reverse(num(), x -> x)));
    }
}"#,
    );
    assert_eq!(output, b"object\nobject\nspecific\n");
}

#[test]
fn deferred_lambda_errors_follow_conditional_and_switch_results() {
    let source = r#"import java.util.function.Function;
class Branches {
    static <X extends Iterable<? extends X>> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    void test(boolean flag, int n) {
        Object a = first(first(flag ? map(value(), x -> x) : null, 1), "s");
        Object b = first(first(flag ? null : map(value(), x -> x), 1), "s");
        Object c = first(first(switch (n) {
            case 0 -> null;
            default -> map(value(), x -> x);
        }, 1), "s");
        Object d = first(first(flag ? map(value(), x -> null) : null, 1), "s");
        Object e = first(first(flag ? map(value(), x -> flag ? x : null) : null, 1), "s");
        Object f = first(first(flag ? map(value(), x -> switch (n) {
            case 0 -> null;
            default -> x;
        }) : null, 1), "s");
    }
}
"#;
    let errors = compare_diagnostics("branch-callback-argument", &[("Branches.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.ret.type.in.lambda").count(), 5);
}

#[test]
fn switch_in_a_conditional_lambda_keeps_the_enclosing_pattern() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    String value = "field";
    static <A,B> B map(A a, Function<A,B> f) { return f.apply(a); }
    Object test(Object o, int n) {
        return map(o, x -> x instanceof Integer value
            ? switch (n) {
                case 0 -> value;
                default -> null;
            } : null);
    }
    public static void main(String[] args) {
        Main d = new Main();
        System.out.println(d.test(42, 0));
        System.out.println(d.test(42, 1));
        System.out.println(d.test("hello", 0));
    }
}
"#;
    assert_eq!(compare_program("nested-switch-pattern", source), b"42\nnull\nnull\n");
}

#[test]
fn deferred_switch_returns_use_locals_and_patterns_before_fields() {
    let source = r#"import java.util.function.Function;
class Shadow {
    Integer t = 1;
    String s = "";
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    void test(Object obj, int n) {
        Object a = first(first(map(value(), x -> switch (n) {
            case 0 -> { String t = ""; yield t; }
            default -> null;
        }), 1), "s");
        Object b = first(first(map(value(), x -> switch (obj) {
            case String t -> t;
            default -> null;
        }), 1), "s");
        Object c = first(first(map(value(), x -> switch (obj) {
            case Integer s -> s;
            default -> null;
        }), 1), "s");
    }
}
"#;
    let errors = compare_diagnostics("shadowed-switch-returns", &[("Shadow.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.type.in.switch.expression").count(), 2);
}

#[test]
fn nested_callbacks_are_checked_before_falling_back_to_standalone_arguments() {
    let source = r#"
import java.util.function.*;
class Nested {
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static <T> T get(Supplier<T> f) { return f.get(); }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static <T extends Number> T num(T n) { return n; }
    @SafeVarargs static <A> A gather(A... xs) {return xs[0];}
    void test() {
        var ok = first(first(map(value(), x -> x), 1), "s");
        var outer = map(first(first(map(value(), x -> x), 1), "s"), x -> x);
        Object inner = first(first(get(() -> map(value(), x -> x)), 1), "s");
        Object block = first(first(get(() -> {return map(value(), x -> x);}), 1), "s");
        var bounded = num(first(first(map(value(), x -> "a"), 1), "s"));
        var many = gather("s", first(first(get(() -> { return map(value(), x -> x); }), 1), 2L));
    }
}
"#;
    let errors = compare_diagnostics("eager-callback-argument", &[("Nested.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.ret.type.in.lambda").count(), 4);
    assert_eq!(errors.matches("compiler.misc.infer.varargs.argument.mismatch").count(), 1);
    assert_eq!(errors.matches("compiler.err.cant.apply.symbol").count(), 1);
}

#[test]
fn recursive_callback_bounds_are_checked_against_fixed_targets() {
    let source = r#"import java.util.function.*;
class T {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <T,U extends T,V extends U> V call(T t, Function<V,U> f) { return null; }
    static <T,U extends T,V extends U> V both(T t, BiFunction<U,V,U> f) { return null; }
    static void pick(CharSequence s) {}
    void test(boolean flag) {
        CharSequence x = call(num(), v -> flag ? consume("s") : null);
        pick(call(num(), v -> flag ? consume("s") : null));
        String y = both(num(), (u,v) -> u);
    }
}"#;
    let errors = compare_diagnostics("recursive-callback-targets", &[("T.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 3);
    let workspace = Workspace::new("recursive-callback-targets-plain");
    let file = workspace.0.join("T.java");
    std::fs::write(&file, source).unwrap();
    let compile = |mut compiler: std::process::Command| {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(compile(ravac()), compile(common::jdk("javac")));
}

#[test]
fn callback_targets_respect_constrained_inputs_and_reversed_bounds() {
    let output = compare_program(
        "constrained-callback-inputs",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Number & Comparable<X>> X value(X x) { return x; }
    static <X extends Comparable<X>> X from(Function<String,X> f) { return null; }
    static <T,U extends T,V extends U> V call(T t, Function<V,U> f) { return null; }
    static <T extends Number,U extends T,V extends U> V bounded(T t, Function<U,U> f) { return null; }
    static <V extends U,U extends T,T> V reverse(T t, Function<V,U> f) { return null; }
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <A> A first(A a, A b) { return a; }
    static void pick(Integer v) { System.out.println(v); }
    public static void main(String[] args) {
        pick(call(value(1), x -> null));
        Integer a = call(from(x -> 1), x -> null);
        Number b = bounded(num(), x -> null);
        java.io.Serializable c = reverse(num(), x -> null);
        Runnable d = call(first(str(), "s"), x -> x);
        System.out.println(a + ":" + b + ":" + c + ":" + d);
    }
}"#,
    );
    assert_eq!(output, b"null\nnull:null:null:null\n");
}

#[test]
fn nested_supplier_rejection_is_independent_of_diagnostic_mode() {
    let source = r#"import java.util.function.Supplier;
class Bad {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, Supplier<U> f) { return null; }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    void test() { pick(call(num(), () -> id(id(nums())))); }
}"#;
    let workspace = Workspace::new("nested-supplier-rejection");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let message = String::from_utf8(output.stderr).unwrap();
            assert!(message.contains("call") && message.contains("upper"), "{message}");
        }
    }
}

#[test]
fn concrete_input_bound_preserves_a_valid_nested_supplier() {
    let source = r#"import java.util.function.Supplier;
class Good {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X extends Number> X bounded(X x) { return x; }
    static <T extends Number,U extends T,V extends U> V call(T t, Supplier<? extends U> f) { return null; }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    void test() { pick(call(num(), () -> bounded(nums()))); }
}"#;
    let workspace = Workspace::new("nested-supplier-concrete-bound");
    let file = workspace.0.join("Good.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        success(compiler.arg(&file));
    }
    compare_diagnostics("nested-supplier-concrete-raw", &[("Good.java", source)], &[]);
}

#[test]
fn nullary_lambda_keeps_the_overload_target_of_the_lifted_call() {
    let source = r#"package demo;
import java.util.ArrayList;
import java.util.function.Supplier;
class Main {
    static <X extends ArrayList<String>> X list() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <T,U extends T,V extends U> V call(T t, Supplier<U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "specific"; }
    static String number(Object x) { return "object"; }
    static String number(Integer x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(call(list(), () -> list())));
        System.out.println(number(call(nums(), () -> list())));
    }
}"#;
    let output = compare_program("lifted-supplier-overload", source);
    assert_eq!(output, b"specific\nspecific\n");
    compare_diagnostics("lifted-supplier-raw", &[("Main.java", source)], &[]);
}

#[test]
fn recursive_supplier_inputs_only_force_fresh_bounds_while_unconstrained() {
    let source = r#"package demo;
import java.io.Serializable;
import java.util.function.Supplier;
class Main {
    static <X extends Number & Comparable<X>> X recursive() { return null; }
    static <X extends Number & Comparable<X>> X constant(X x) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X,Y extends X> Y pair(X x, X y) { return null; }
    static <T,U extends T,V extends U> V call(T t, Supplier<U> f) { return null; }
    static <V extends U,U extends T,T> V reverse(T t, Supplier<? extends U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    static String serial(Object x) { return "object"; }
    static String serial(Serializable x) { return "serial"; }
    public static void main(String[] args) {
        System.out.println(pick(call(1, () -> low(recursive()))));
        System.out.println(pick(call(1, () -> low(constant(1)))));
        System.out.println(pick(call(1, () -> pair(recursive(), 1))));
        System.out.println(serial(reverse(1, () -> low(recursive()))));
    }
}"#;
    let output = compare_program("supplier-recursive-input", source);
    assert_eq!(output, b"object\ninteger\ninteger\nserial\n");
    compare_diagnostics("supplier-recursive-input-raw", &[("Main.java", source)], &[]);
}

#[test]
fn recursive_lower_bounds_do_not_overflow_when_combining_supplier_bounds() {
    let source = r#"import java.util.function.Supplier;
class Bad {
    static <X extends java.util.ArrayList<X>> X arr() { return null; }
    static <X extends Number & Comparable<X>> X numbers(X... xs) { return null; }
    static <X> X all(X... xs) { return null; }
    static <T,U extends T,V extends U> V call(T t, Supplier<? extends U> f) { return null; }
    static Integer pick(Integer x) { return x; }
    Integer test() { return pick(call(all(arr()), () -> numbers(1))); }
}"#;
    let workspace = Workspace::new("recursive-lower-supplier");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let message = String::from_utf8(output.stderr).unwrap();
            assert!(message.contains("call") && message.contains("upper"), "{message}");
        }
    }
}

#[test]
fn supplier_upper_bound_conflict_is_checked_before_overload_fallback() {
    let source = r#"import java.util.function.Supplier;
class Bad {
    static <X extends java.util.List<X>> X list() { return null; }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, Supplier<U> f) { return null; }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    void test() { pick(call(1, () -> thru(list()))); }
}"#;
    let workspace = Workspace::new("supplier-overload-fallback");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let message = String::from_utf8(output.stderr).unwrap();
            assert!(message.contains("call") && message.contains("upper"), "{message}");
        }
    }
}

#[test]
fn unconstrained_middle_argument_respects_declaration_order_in_callback_overloads() {
    let output = compare_program(
        "unconstrained-middle-argument",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<String,U> f) { return null; }
    static <V extends U,U extends T,T> V reverse(T t, U u, Function<String,U> f) { return null; }
    static String pick(String x) { return "specific"; }
    static String pick(Object x) { return "object"; }
    static String choose(Comparable<?> x) { return "specific"; }
    static String choose(Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), any(), x -> 1)));
        System.out.println(choose(reverse(list(), any(), x -> null)));
    }
}"#,
    );
    assert_eq!(output, b"object\nspecific\n");
}

#[test]
fn identity_callback_propagates_a_recursive_input_without_losing_concrete_bounds() {
    let output = compare_program(
        "identity-callback-inputs",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Number & Comparable<X>> X fixed(X n) { return n; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, Function<U,U> fn) { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<U,U> fn) { return null; }
    static String pick(Integer x) { return "specific"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(call(num(), x -> id(x))));
        System.out.println(pick(call(num(), any(), x -> args.length == 0 ? x : null)));
        System.out.println(pick(call(fixed(1), x -> x)));
    }
}"#,
    );
    assert_eq!(output, b"object\nobject\nspecific\n");
}

#[test]
fn callback_result_forwarded_to_a_fresh_subtype_preserves_overload_selection() {
    let output = compare_program(
        "forwarded-subtype-callback",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V call(T t, Function<U,U> fn) { return null; }
    static String pick(Integer x) { return "specific"; }
    static String pick(Object x) { return "object"; }
    static String other(String x) { return "specific"; }
    static String other(Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(call(num(), x -> consume(x))));
        System.out.println(pick(call(num(), x -> low(x))));
        System.out.println(pick(call(num(), x -> consume(1))));
        System.out.println(pick(call(num(), x -> consume("s"))));
        System.out.println(pick(call(num(), x -> consume(num()))));
        System.out.println(other(call(num(), x -> low(num()))));
    }
}"#,
    );
    assert_eq!(output, b"object\nobject\nobject\nobject\nobject\nobject\n");
}

#[test]
fn independent_return_type_does_not_hide_an_invalid_callback_argument() {
    let source = r#"import java.util.function.Function;
class Bad {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <T,U extends T,V extends U> V call(T t, Function<U,U> fn) { return null; }
    static void pick(Integer x) {}
    static void pick(Object x) {}
    void test() { pick(call(num(), x -> consume(x.intValue()))); }
}"#;
    let workspace = Workspace::new("invalid-callback-argument");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(message.contains("cant.resolve") && message.contains("intValue"), "{message}");
    }
}

#[test]
fn lift_preceding_calls_when_a_callback_parameter_depends_on_the_result_target() {
    let output = compare_program(
        "joint-callback-input",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<U,U> fn) { return null; }
    static String pick(String x) { return "specific"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(call(low(1), null, x -> x)));
        System.out.println(pick(call(low(1), null, x -> args.length == 0 ? x : 1)));
        System.out.println(pick(call(any(), any(), x -> id(num()))));
    }
}"#,
    );
    assert_eq!(output, b"specific\nspecific\nspecific\n");
}

#[test]
fn callback_on_the_first_type_parameter_still_rejects_incompatible_bounds_in_plain_mode() {
    let source = r#"import java.util.function.Function;
class Bad {
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T> U call(T t, Function<T,U> f) { return null; }
    static void pick(Object x) {}
    static void pick(String x) {}
    void test() { pick(call(low(1), x -> id(x))); }
}"#;
    let workspace = Workspace::new("incompatible-callback-input");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(message.contains("incompatible bounds"), "{message}");
    }
}

#[test]
fn two_lambda_inputs_keep_distinct_bounds_when_the_first_is_the_return_variable() {
    let output = compare_program(
        "distinct-callback-inputs",
        r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, BiFunction<V,U,U> f) {
        System.out.println(f.apply(null, null));
        return null;
    }
    static <V extends U,U extends T,T> V outer(T t, BiFunction<V,T,T> f) { return null; }
    static <T,U extends T,V extends U> V middle(T t, BiFunction<V,T,U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "string"; }
    public static void main(String[] args) {
        boolean flag = args.length != 0;
        System.out.println(pick(call(low(1), (x,y) -> flag ? x : id(1))));
        System.out.println(pick(call(id(1), (x,y) -> flag ? x : id(1))));
        System.out.println(pick(call(low(""), (x,y) -> flag ? x : id(1))));
        System.out.println(pick(outer(low(1), (x,y) -> x.toString())));
        System.out.println(pick(middle(low(1), (x,y) -> y)));
        System.out.println(pick(middle(null, (x,y) -> y)));
        String fixed = call(low(1), (x,y) -> flag ? x : id(1));
    }
}"#,
    );
    assert_eq!(output, b"1\nstring\n1\nobject\n1\nstring\nstring\nstring\nstring\n1\n");
}

#[test]
fn lifted_input_keeps_the_callback_result_open_for_a_single_child_input() {
    let output = compare_program(
        "single-child-lambda-input",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, Function<V,U> f) {
        System.out.println(f.apply(null));
        return null;
    }
    static <T,U extends T,V extends U> V both(T t, Function<V,U> f, Function<T,U> g) {
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "string"; }
    public static void main(String[] args) {
        boolean flag = args.length != 0;
        System.out.println(pick(call(low(1), x -> flag ? x : id(1))));
        System.out.println(pick(call(id(1), x -> flag ? x : id(1))));
        System.out.println(pick(both(low(new Object()), x -> x, z -> z)));
    }
}"#,
    );
    assert_eq!(output, b"1\nstring\n1\nobject\nstring\n");
}

#[test]
fn parent_input_is_not_narrowed_to_the_child_return_type() {
    let source = r#"import java.util.function.BiFunction;
class Bad {
    static <T,U extends T,V extends U> V call(T t, BiFunction<V,U,V> f) { return null; }
    static void pick(Object x) {}
    static void pick(String x) {}
    void test() { pick(call(null, (x,y) -> y)); }
}"#;
    let workspace = Workspace::new("independent-parent-lambda-input");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn nested_lower_bound_can_determine_a_recursive_input_before_an_array_sibling() {
    let output = compare_program(
        "nested-lower-before-array",
        r#"package demo;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <Y> Y first(Y a, Y b) { return a; }
    static <T,U extends T> U pick(T a, U b) { return b; }
    public static void main(String[] args) {
        Object result = pick(first(first(value(), null), 1), new String[0][]);
        System.out.println(result.getClass().getName());
    }
}"#,
    );
    assert_eq!(output, b"[[Ljava.lang.String;\n");
}

#[test]
fn independent_lambda_results_keep_the_parent_and_child_constraints_separate() {
    let output = compare_program(
        "callback-subtype-overload",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V one(T t, Function<U,V> f) { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return null; }
    static <T extends java.io.Serializable,U extends T,V extends U> V bounded(T t, U u, Function<U,V> f) { return null; }
    static String pick(Number x) { return "number"; }
    static String pick(Object x) { return "object"; }
    static String check(java.io.Serializable x) { return "specific"; }
    static String check(Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(link(num(), null, x -> low(str()))));
        System.out.println(pick(one(num(), x -> low(str()))));
        System.out.println(check(bounded(str(), null, x -> low(str()))));
    }
}"#,
    );
    assert_eq!(output, b"object\nobject\nspecific\n");
}

#[test]
fn a_fresh_subtype_result_can_take_a_lambda_parameter_or_a_constructor_call() {
    let output = compare_program(
        "fresh-subtype-input",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V one(T t, Function<U,V> f) { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return null; }
    static String pick(Runnable x) { return "specific"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(link(value(), null, x -> low(x))));
        System.out.println(pick(one(value(), x -> low(new Object()))));
    }
}"#,
    );
    assert_eq!(output, b"object\nobject\n");
}

#[test]
fn recursive_input_keeps_the_selected_target_of_a_supplier() {
    let output = compare_program(
        "recursive-supplier-target",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(feed(num(), () -> low(any()))));
        System.out.println(pick(feed(num(), () -> id(id(any())))));
    }
}"#,
    );
    assert_eq!(output, b"specific\nspecific\n");
}

#[test]
fn null_middle_argument_does_not_fix_the_supplier_result() {
    let output = compare_program(
        "null-middle-supplier",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X> X any() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V join(T t, U u, Supplier<V> f) { return f.get(); }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(join(fixed(), null, () -> low(null))));
        System.out.println(pick(join(fixed(), null, () -> low(any()))));
    }
}"#,
    );
    assert_eq!(output, b"specific\nspecific\n");
}

#[test]
fn dependent_supplier_outputs_use_the_single_input_bound() {
    let output = compare_program(
        "supplier-output-bounds",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static <T,U extends T> U pair(T t, T other, Supplier<U> f) { return f.get(); }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <X,Y extends X,Z extends X> X fork(X x) { return x; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static String pick(Object x) { return "O"; }
    static String pick(Number x) { return "N"; }
    public static void main(String[] args) {
        boolean b = args.length == 0;
        System.out.print(pick(feed("s", () -> thru(null)))
            + pick(feed(new int[0], () -> fork(null)))
            + pick(feed(1, () -> thru(null)))
            + pick(feed("s", () -> b ? fwd(null) : fwd(null)))
            + pick(pair("s", new Object(), () -> thru(null)))
            + pick(feed(b ? "s" : new Object(), () -> thru(null))));
    }
}"#,
    );
    assert_eq!(output, b"OONNNN");
}

#[test]
fn an_independent_supplier_result_can_take_a_bounded_factory_input() {
    let output = compare_program(
        "bounded-factory-supplier",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends java.util.ArrayList<X>> X array() { return null; }
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(feed(array(), () -> low(fixed()))));
    }
}"#,
    );
    assert_eq!(output, b"specific\n");
}

#[test]
fn an_overload_target_does_not_constrain_a_variable_declared_in_the_callback() {
    let output = compare_program(
        "overload-callback-chain",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <X, Y extends X, Z extends Y> X thru(X x) { return x; }
    static <T, U extends T, V extends U> V join(T t, U u, Supplier<V> f) { return f.get(); }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(join("s", null, () -> thru(str()))));
    }
}"#,
    );
    assert_eq!(output, b"specific\n");
}

#[test]
fn a_supplier_subtype_can_share_the_target_without_sharing_input_types() {
    let output = compare_program(
        "shared-supplier-subtype",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X id(X x) { return x; }
    @SafeVarargs static <X> X first(X... xs) { return xs[0]; }
    static <T,U extends T> U take(T t, Supplier<U> f) { return f.get(); }
    static <T,U extends T,V extends U> U mine(T t, Object o, Supplier<? extends U> f) {
        return f.get();
    }
    public static void main(String[] args) {
        Number n = first(mine(1, null, () -> low("s")), null);
        String s = id(take(1, () -> low("s")));
        System.out.println(n == null && s == null);
    }
}"#,
    );
    assert_eq!(output, b"true\n");
}

#[test]
fn a_fixed_generic_parameter_does_not_supply_a_shared_target_to_switch_arms() {
    let workspace = Workspace::new("fixed-generic-switch");
    let source = workspace.0.join("Test.java");
    std::fs::write(&source, r#"import java.util.function.Supplier;
class Test {
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T> U take(T t, Supplier<U> f) { return f.get(); }
    static <T> String wrap(String x) { return x; }
    String test(int k) {
        return wrap(switch (k) { case 1 -> take(1, () -> low("s")); default -> null; });
    }
}"#).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let result = compiler.arg(&source).output().unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
    }
}

#[test]
fn a_lifted_consumer_accepts_the_upper_target_of_a_sibling_argument() {
    let output = compare_program(
        "consumer-sibling-target",
        r#"package demo;
import java.util.List;
class Main {
    static class Field<A> {}
    static <X> X any() { return null; }
    static <X> Field<X> field(X x) { return new Field<>(); }
    static <A> Field<A> sup(A a, Field<? super A> f) { return new Field<>(); }
    static <A> List<A> add(A a, List<? super A> xs) { return List.of(); }
    static <Q> Field<? extends Integer> test(Q q) { return sup(any(), field(q)); }
    public static void main(String[] args) {
        Field<? extends Integer> a = sup(any(), field((String) null));
        List<? extends Integer> b = add(any(), List.of("s"));
        System.out.println(a != null && test("s") != null && b.isEmpty());
    }
}"#,
    );
    assert_eq!(output, b"true\n");
}

#[test]
fn a_second_pair_argument_can_also_constrain_the_consumer() {
    let workspace = Workspace::new("consumer-pair-constraint");
    let source = workspace.0.join("Bad.java");
    std::fs::write(&source, r#"class Bad {
    static class Field<A> {}
    static class Pair<A,B> {}
    static <X> X any() { return null; }
    static <X,Y> Pair<X,Y> pair(X x, Y y) { return null; }
    static <A> Field<A> both(A x, Pair<? super A,A> pair) { return null; }
    Field<? extends Integer> demand() { return both(any(), pair("x", any())); }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn an_overloaded_consumer_uses_the_same_nested_target_as_an_assignment() {
    let output = compare_program(
        "consumer-overload-target",
        r#"package demo;
class Main {
    static class Field<A> {}
    static <X> X any() { return null; }
    static <X> Field<X> field(X x) { return null; }
    static <A> Field<A> sup(A a, Field<? super A> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Field<? extends Integer> x) { return "field"; }
    public static void main(String[] args) {
        System.out.println(pick(sup(any(), field("s"))));
        System.out.println(pick(sup("s", field("s"))));
    }
}"#,
    );
    assert_eq!(output, b"field\nobject\n");
}

#[test]
fn rejected_component_overloads_leave_the_fallback_applicable() {
    let output = compare_program(
        "fresh-array-overloads",
        r#"package demo;
class Main {
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <T,U extends T> String pick(T t, U[][] u) { return "array"; }
    static String pick(Object t, Object u) { return "object"; }
    static <T,U extends T> String choose(T t, U[] u) { return "array"; }
    static String choose(Object t, Object u) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(list(), new String[0][]));
        System.out.println(choose(num(), args.length == 0 ? new Object[0] : null));
        System.out.println(choose("s", new String[0]));
    }
}"#,
    );
    assert_eq!(output, b"object\nobject\narray\n");
}

#[test]
fn an_isolated_fresh_array_argument_supplies_its_component_type() {
    let output = compare_program(
        "fresh-array-bound",
        r#"package demo;
class Main {
    static <X extends CharSequence> X text() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T> U first(T[] xs, U u) { return u; }
    static <T,U extends T> String pick(T t, U[][] v, U[] y) { return "specific"; }
    static String pick(Object x, Object z, java.io.Serializable y) { return "fallback"; }
    public static void main(String[] args) {
        Object result = first(low(text()), new int[0][]);
        System.out.println(result.getClass().getName());
        System.out.println(pick(list(), new String[0][], low(new short[0])));
    }
}"#,
    );
    assert_eq!(output, b"[[I\nfallback\n");
}

#[test]
fn pending_array_upper_bound_affects_overload_selection() {
    let output = compare_program(
        "pending-array-overloads",
        r#"package demo;
class Main {
    static class Box<T> {}
    static <A> Box<A> take(A a, Box<? super A> b) { return null; }
    static <X> X any() { return null; }
    static <Y> Box<Y> box(Y y) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Box<? extends String[]> x) { return "box"; }
    public static void main(String[] args) {
        System.out.println(pick(take(any(), box(1))));
        System.out.println(pick(take(any(), box(new int[0]))));
        System.out.println(pick(take(any(), box(new Object[0]))));
        System.out.println(pick(take(any(), box((Cloneable) null))));
        System.out.println(pick(take(null, box(1))));
    }
}
"#,
    );
    assert_eq!(output, b"object\nobject\nbox\nbox\nbox\n");
}

#[test]
fn pending_array_upper_bound_reports_original_variables() {
    let source = r#"class T {
    static class Box<A> {}
    static <A> Box<A> take(A a, Box<? super A> b) { return null; }
    static <A> Box<A> take(A[] a, Number b) { return null; }
    static <X> X any() { return null; }
    static <X> Box<X> box(X x) { return null; }
    static <A> Box<A> collect(A a, Box<? super A>... rest) { return null; }
    static <Y> Box<Y>[] boxes(Y value) { return null; }
    Box<? extends String[]> test() { return take(any(), box(1)); }
    Box<? extends String[]> fixed() { return collect(any(), boxes(1)); }
    Box<? extends String[]> compatible() { return collect(any(), boxes(new String[0])); }
}"#;
    let errors = compare_diagnostics("pending-array-upper", &[("T.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 2);
    let workspace = Workspace::new("pending-array-upper-plain");
    let file = workspace.0.join("T.java");
    std::fs::write(&file, source).unwrap();
    let compile = |mut compiler: std::process::Command| {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(compile(ravac()), compile(common::jdk("javac")));
}

#[test]
fn a_supplier_with_a_dependent_result_can_reach_the_overload_target() {
    let output = compare_program(
        "supplier-overload-target",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static <U extends T,T> U rev(T t, Supplier<U> f) { return f.get(); }
    static <V extends U,T,U extends T> U pre(T t, Supplier<U> f) { return f.get(); }
    static <T,U extends T,V> U pad(T t, V v, Supplier<U> f) { return f.get(); }
    static String pick(Object o) { return "object"; }
    static String pick(String s) { return "string"; }
    static String other(Object o) { return "object"; }
    static String other(Cloneable c) { return "cloneable"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(feed(any(), () -> flag ? low(1) : null)));
        System.out.println(other(rev(val(), () -> flag ? low(new int[0]) : null)));
        System.out.println(pick(pad(val(), 1, () -> low(new int[0]))));
        System.out.println(pick(flag ? pre(val(), () -> low(1)) : null));
    }
}
"#,
    );
    assert_eq!(output, b"string\ncloneable\nstring\nstring\n");
}

#[test]
fn an_explicit_consumer_still_pins_the_supplier_result() {
    let workspace = Workspace::new("supplier-explicit-consumer");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, r#"import java.util.function.*;
class Bad {
    static <X extends java.util.List<X>> X list(){return null;}
    static <X,Y extends X> Y low(X x){return null;}
    static <T,U extends T> U sink(T t,Supplier<U> f,Consumer<U> g){return f.get();}
    static void pick(Object o) {}
    static void pick(String s) {}
    void run() {
        pick(sink(list(), () -> low(1), (String x) -> {}));
    }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn independent_supplier_result_reaches_the_selected_non_array_target() {
    let output = compare_program(
        "supplier-independent-result",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends Enum<X>> X en() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <U extends T,T> U rev(T t, Supplier<U> f) { return f.get(); }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String pickInt(Object x) { return "object"; }
    static String pickInt(Integer x) { return "integer"; }
    static String pickArray(Object x) { return "object"; }
    static String pickArray(Number[] x) { return "array"; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <T,U extends T> U out(T t, Supplier<? extends U> f) { return null; }
    static String args(Object x) { return "object"; }
    static String args(Number... xs) { return "varargs"; }
    static String generic(Object x) { return "object"; }
    static <K> String generic(String x) { return "generic"; }
    static <T> T id(T x) { return x; }
    static <X,Y> Y inverse(X x, java.util.function.Consumer<? super Y> c) { return null; }
    static void use(Object x) {}
    static void use(String x) {}
    static void nested(boolean flag) {
        use(flag ? feed(1, () -> inverse(1, x -> {})) : null);
    }
    public static void main(String[] args) {
        System.out.println(pick(rev(en(), () -> consume(nums()))));
        System.out.println(id(pick(args.length > 0 ? null : rev(en(), () -> consume(num())))));
        System.out.println(pickInt(rev(fixed(), () -> consume(num()))));
        System.out.println(pickArray(feed(val(), () -> consume(1))));
        System.out.println(args(out(str(), () -> consume(num()))));
        System.out.println(generic(feed(list(), () -> consume(num()))));
    }
}
"#,
    );
    assert_eq!(output, b"number\nnumber\ninteger\nobject\nobject\nobject\n");
}

#[test]
fn a_class_argument_still_constrains_the_result_of_a_supplier() {
    let workspace = Workspace::new("supplier-class-bounds");
    let file = workspace.0.join("Pin.java");
    std::fs::write(&file, r#"import java.util.function.Supplier;
class Pin {
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <T,U extends T,V> U pad(T t, V v, Supplier<U> f) { return null; }
    static <T,U extends T> U guard(T t, Supplier<U> f, Class<? super U> c) { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <X,Y> Y widen(X x, Class<? super Y> c) { return null; }
    static void pick(Object x) {}
    static void pick(String x) {}
    static void other(Object x) {}
    static void other(Integer x) {}
    void inner() { pick(pad(val(), 1, () -> widen(num(), String.class))); }
    void outer() { other(guard(str(), () -> consume(1), Integer.class)); }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        for method in ["pad", "guard"] {
            assert!(errors.contains(&format!("compiler.err.cant.apply.symbol: kindname.method, {method},")), "{errors}");
        }
    }
}

#[test]
fn a_supplier_can_infer_a_dependent_result_from_an_unresolved_input() {
    let output = compare_program(
        "supplier-dependent-open-input",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends java.util.ArrayList<X>> X arr() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static <T,U extends T,V> U extra(T t, Supplier<U> f) { return f.get(); }
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static <U extends T,T> U rev(T t, Supplier<U> f) { return f.get(); }
    static <T,U extends T> U over(T t, U v, Supplier<U> f) { return f.get(); }
    static String numeric(Object x) { return "object"; }
    static String numeric(Number x) { return "number"; }
    static String select(Object x) { return "object"; }
    static String select(Double x) { return "double"; }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    static String other(Object x) { return "object"; }
    static String other(String x) { return "string"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(feed(arr(), () -> flag ? low(nums()) : null)));
        System.out.println(pick(extra(nums(), () -> flag ? low(str()) : null)));
        System.out.println(other(feed(arr(), () -> flag ? low(null) : null)));
        System.out.println(other(feed(sup(), () -> fwd(null))));
        System.out.println(numeric(rev(arr(), () -> flag ? null : null)));
        System.out.println(select(over("s", null, () -> flag ? low(val()) : null)));
    }
}
"#,
    );
    assert_eq!(output, b"integer\ninteger\nstring\nstring\nnumber\ndouble\n");
}

#[test]
fn upper_bounds_from_class_literals_still_constrain_dependent_supplier_results() {
    let workspace = Workspace::new("supplier-dependent-upper");
    let file = workspace.0.join("Guard.java");
    std::fs::write(&file, r#"import java.util.function.Supplier;
class Guard {
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <T,U extends T> U out(T t, Supplier<? extends U> f) { return null; }
    static <T,U extends T> U guard(T t, Supplier<U> f, Class<? super U> c) { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X,Y extends X> Y pin(X x, Class<? super Y> c) { return null; }
    static <X extends java.util.ArrayList<X>> X arr() { return null; }
    static <T,U extends T,V> U pad(T t, V v, Supplier<U> f) { return f.get(); }
    static <X,Y extends X> Y one(Class<? super Y> c) { return null; }
    static void select(Object x) {}
    static void select(Integer x) {}
    void third() { select(pad(arr(), 1, () -> one(Number.class))); }
    static void pick(Object x) {}
    static void pick(String x) {}
    static void other(Object x) {}
    static void other(Double x) {}
    void first(boolean flag) { pick(flag ? guard(str(), () -> low(sup()), String.class) : null); }
    void second(boolean flag) { other(out(str(), () -> flag ? pin(nums(), Number.class) : null)); }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("3 errors"), "{errors}");
    }
}

#[test]
fn a_raw_projection_keeps_the_least_upper_bound_raw() {
    let source = r#"import java.util.*;
class Mix {
    static class Box<T> {}
    static <T> Box<T> merge(Box<? extends T> left, Box<? extends T> right) { return null; }
    static void check(Box<ArrayList> raw, Box<List<?>> wild, Box<List> same, Box<List<String>> strings) {
        var first = merge(raw, wild);
        var second = merge(wild, raw);
        var third = merge(wild, same);
        var generic = merge(wild, strings);
        Box<List> a = first, b = second, c = third;
        Box<List<?>> d = generic;
        Box<List<?>> invalid = third;
    }
    static void add(boolean flag, LinkedList<?> left, ArrayList right) {
        var common = flag ? left : right;
        common.add("x");
    }
}
"#;
    let errors = compare_diagnostics("lub-raw", &[("Mix.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.").count(), 1);
    assert!(errors.contains("Mix.Box<java.util.List>, Mix.Box<java.util.List<?>>"));
}

#[test]
fn a_class_argument_fixing_an_upper_bound_to_object_leaves_the_result_free() {
    let output = compare_program(
        "supplier-input-object",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <X,Y extends X> Y make(Class<X> c) { return null; }
    static <T,U extends T> U prop(T t, T v, Supplier<U> f) { return f.get(); }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(prop(str(), null, () -> make(Object.class))));
    }
}
"#,
    );
    assert_eq!(output, b"number\n");
}

#[test]
fn equivalent_wildcards_satisfy_inference_equalities_and_nested_array_arguments() {
    let result = compare_program(
        "equivalent-wildcards",
        r#"package demo;
import java.util.List;
class Main {
    static class Box<T> {}
    static class N<T extends Number> {}
    static <T> Box<T> same(Box<T> a, Box<T> b) { return a; }
    public static void main(String[] args) {
        Box<List<?>> a = new Box<>();
        Box<List<? extends Object>> b = new Box<>();
        Box<List<?>> c = same(a, b);
        Box<N<? extends Number>[]> d = new Box<>();
        Box<N<?>[]> e = d;
        Box<N<?>[]> f = same(d, e);
        System.out.println(c == a && f == e);
    }
}
"#,
    );
    assert_eq!(result, b"true\n");
}

#[test]
fn wildcard_equality_does_not_convert_raw_bounds_or_change_member_types() {
    let source = r#"import java.util.*;
class Clash {
    static class Outer<X> { class Inner<T extends Number> {} }
    static class Raw<T extends Collection> {}
    static <T> void same(List<T> a, List<T> b) {}
    List<Outer<Number>.Inner<? extends Number>> member(List<Outer<Number>.Inner<?>> x) {
        return x;
    }
    void raw(List<Raw<? extends Collection<?>>> x, List<Raw<?>> y) { same(x, y); }
}
"#;
    let errors = compare_diagnostics("wildcard-equality", &[("Clash.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.").count(), 2);
}

#[test]
fn array_overloads_check_both_inputs_of_a_dependent_supplier() {
    let result = compare_program(
        "supplier-array-overloads",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X extends Number & Comparable<X>> X rec() { return null; }
    static <X> X any() { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(String[] s) { return "array"; }
    static String second() { return pick(feed(new Object(), () -> low(rec()))); }
    public static void main(String[] args) {
        System.out.println(pick(feed("s", () -> low(any()))));
        System.out.println(second());
        System.out.println(pick(feed(new Object(), () -> low(any()))));
        System.out.println(pick(feed(new String[0], () -> low(new String[0]))));
        System.out.println(pick(feed("s", () -> null)));
    }
}
"#,
    );
    assert_eq!(result, b"object\nobject\narray\narray\narray\n");
}

#[test]
fn member_wildcard_bounds_follow_the_order_of_enclosing_formals() {
    let source = r#"class Member {
    static class Box<T> {}
    static class Outer<X extends Number> {
        class Inner<Y extends CharSequence, Z> {}
        class Middle<T extends CharSequence> { class Leaf<U> {} }
    }
    static <T> Box<T> same(Box<T> a, Box<T> b) { return a; }
    void captured(Box<Outer<?>.Middle<String>.Leaf<?>> a,
                  Box<Outer<?>.Middle<String>.Leaf<? super Object>> b,
                  Box<Outer<? extends Integer>.Inner<?, ?>> c) {
        Box<Outer<?>.Middle<String>.Leaf<? extends Number>> invalid = a;
        Box<Outer<?>.Middle<String>.Leaf<Object>> concrete = b;
        Box<Outer<? extends Integer>.Inner<? extends CharSequence, ?>> bounded = c;
    }
    void compare(Box<Outer<Integer>.Inner<?, ?>> a,
                 Box<Outer<Integer>.Inner<? extends Number, ?>> b,
                 Box<Outer<Integer>.Inner<?, ? extends CharSequence>> c,
                 Box<Outer<Integer>.Inner<? extends CharSequence, ?>> d) {
        var inferred = same(a, b);
        Box<Outer<Integer>.Inner<?, ?>> valid = c;
        Box<Outer<Integer>.Inner<?, ?>> invalid = d;
    }
}
"#;
    let errors = compare_diagnostics("member-wildcard", &[("Member.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.").count(), 2);
}

#[test]
fn a_linked_lambda_can_forward_a_result_independent_of_its_parameter() {
    let output = compare_program(
        "linked-callback-forward",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X extends java.util.ArrayList<X>> X arr() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static <X extends Number> X bounded(X x) { return x; }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "sequence"; }
    static String choose(Object x) { return "object"; }
    static String choose(String x) { return "string"; }
    static String other(Object x) { return "object"; }
    static String other(java.io.Serializable x) { return "serializable"; }
    public static void main(String[] args) {
        System.out.println(pick(link(arr(), null, x -> thru(str()))));
        System.out.println(choose(link(nums(), null, x -> fwd(null))));
        System.out.println(other(link(nums(), null, x -> bounded(list()))));
        System.out.println(other(link(1, null, x -> bounded(list()))));
    }
}
"#,
    );
    assert_eq!(output, b"object\nstring\nserializable\nserializable\n");
}

#[test]
fn a_bound_on_the_forwarding_method_can_invalidate_a_conditional_branch() {
    let workspace = Workspace::new("linked-callback-bound");
    let file = workspace.0.join("Reject.java");
    std::fs::write(&file, r#"import java.util.function.Function;
class Reject {
    static <X extends Enum<X>> X en() { return null; }
    static <X extends Number> X bounded(X x) { return x; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static void pick(Object x) {}
    static void pick(Double x) {}
    void call(boolean b) { pick(b ? link(en(), null, x -> bounded(null)) : null); }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("Reject.java:8:41: compiler.err."), "{errors}");
    }
}

#[test]
fn proper_inputs_constrain_the_full_chain_of_a_forwarded_result() {
    let workspace = Workspace::new("linked-callback-proper");
    let file = workspace.0.join("Proper.java");
    std::fs::write(&file, r#"import java.util.List;
import java.util.function.Function;
class Proper {
    static int one() { return 1; }
    static Integer boxed() { return 1; }
    static <X extends List<X>> X list() { return null; }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <X extends Number> X bounded(X x) { return x; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    Cloneable primitive() { return link(one(), null, x -> thru(list())); }
    Cloneable wrapper() { return link(boxed(), null, x -> thru(list())); }
    Cloneable literal() { return link(1, null, x -> thru(list())); }
    java.io.Serializable valid() { return link(1, null, x -> bounded(list())); }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("3 errors"), "{errors}");
        for pos in ["10:40", "11:38", "12:38"] {
            assert!(errors.contains(&format!("Proper.java:{pos}: compiler.err.prob.found.req")), "{errors}");
        }
    }
}

#[test]
fn a_null_branch_preserves_overload_constraints_on_a_linked_callback() {
    let output = compare_program(
        "conditional-linked-callback",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends java.io.Serializable & Comparable<X>> X serialVal() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <T extends java.io.Serializable,U extends T,V extends U> V ser(T t, U u, Function<U,V> f) { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends java.util.ArrayList<X>> X arr() { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <V extends U,U extends T,T> V rev(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    static String choose(Object x) { return "object"; }
    static String choose(Integer x) { return "integer"; }
    static String other(Object x) { return "object"; }
    static String other(Number x) { return "number"; }
    static String last(Object x) { return "object"; }
    static String last(java.io.Serializable x) { return "serializable"; }
    static void test(boolean flag) {
        System.out.println(pick(flag ? link(val(), null, x -> null) : null));
        System.out.println(choose(flag ? null : link(val(), null, x -> consume(1))));
        System.out.println(other(switch (flag ? 1 : 0) {
            case 1 -> link(num(), null, x -> fwd(val()));
            default -> null;
        }));
        System.out.println(last(flag ? rev(arr(), null, x -> flag ? null : null) : null));
        System.out.println(last(flag ? ser(serialVal(), null, x -> { return fwd(list()); }) : null));
    }
    public static void main(String[] args) {
        test(true);
        test(false);
    }
}
"#,
    );
    assert_eq!(output, b"object\nobject\nobject\nserializable\nserializable\nobject\nobject\nobject\nserializable\nserializable\n");
}

#[test]
fn a_null_sibling_does_not_remove_nested_callback_bounds() {
    let workspace = Workspace::new("null-sibling-callback-bounds");
    let file = workspace.0.join("Test.java");
    std::fs::write(&file, r#"import java.util.function.Function;
class Test {
    static <X extends Comparable<X>> X value() { return null; }
    static <X,Y extends X> X forward(X x) { return x; }
    static <X> X first(X x, X y) { return x; }
    static <V extends U,U extends T,T> V rev(T t, U u, Function<U,V> f) { return null; }
    static void pick(Object o) {}
    static void pick(Long n) {}
    void test(boolean flag) {
        pick(flag ? rev(value(), null, x -> first(null, forward(value()))) : null);
    }
}
"#).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn a_nested_callback_result_can_still_conflict_with_a_conditional_target() {
    let workspace = Workspace::new("nested-conditional-callback");
    let file = workspace.0.join("Test.java");
    std::fs::write(&file, r#"import java.util.function.Function;
class Test {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    void test(boolean flag) {
        pick(flag ? null : link(num(), null, x -> id(fwd(val()))));
    }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn declaration_order_matters_in_a_forwarded_recursive_chain() {
    let workspace = Workspace::new("forwarded-recursive-chain");
    let file = workspace.0.join("Test.java");
    std::fs::write(&file, r#"import java.util.function.Function;
class Test {
    static <V extends U,U extends T,T> V call(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X,Y extends X,Z extends Y,W extends Z> X forward(X x) { return x; }
    static <W extends Z,Z extends Y,Y extends X,X> X back(X x) { return x; }
    static void pick(Object x) {}
    static void pick(java.io.Serializable x) {}
    void invalid() { pick(call(nums(), null, x -> forward(num()))); }
    static String g() { return null; }
    static <X> X g(Object... args) { return null; }
    java.io.Serializable overload() { return call(nums(), null, x -> forward(g())); }
    Number valid() { return call(nums(), null, x -> back(num())); }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("Test.java:10:") && errors.contains("1 error"), "{errors}");
        assert!(errors.contains("compiler.err.cant.apply.symbol"), "{errors}");
    }
}

#[test]
fn unrelated_type_parameter_preserves_recursive_and_unchecked_bounds() {
    let workspace = Workspace::new("recursive-unchecked-bound");
    let file = workspace.0.join("Test.java");
    let source = r#"import java.util.function.Function;
import java.util.List;
class Test {
    static <T,U extends T,V extends U> V call(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X,Y extends X,Z extends Y,W> X forward(X x) { return x; }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    void valid() { pick(call(fixed(), null, x -> forward(num()))); }
    static abstract class Raw extends Number implements Comparable {}
    Raw validRaw() { return call(fixed(), null, x -> forward(num())); }
}
"#;
    for (argument, status) in [("num", 0), ("list", 1)] {
        let input = source.replace("pick(call(fixed(), null, x -> forward(num())))",
            &format!("pick(call(fixed(), null, x -> forward({argument}())))"));
        std::fs::write(&file, input).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(status), "{output:?}");
        }
    }
}

#[test]
fn reversed_callback_variables_can_accept_an_interface_target() {
    let output = compare_program(
        "reversed-callback-interface",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends CharSequence & Comparable<X>> X str() { return null; }
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <X extends Enum<X>> X en() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <X extends Number & Comparable<X>> X var(X... xs) { return null; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <V extends U,U extends T,T> V rev(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    static String other(Object x) { return "object"; }
    static String other(java.io.Serializable x) { return "serializable"; }
    public static void main(String[] args) {
        System.out.println(other(rev(num(), null, x -> fwd(sup()))));
        System.out.println(pick(rev(var(), null, x -> thru(str()))));
        for (boolean flag : new boolean[]{true, false}) {
            System.out.println(pick(rev(en(), null, x -> flag ? thru(str()) : null)));
        }
    }
}
"#,
    );
    assert_eq!(output, b"serializable\nrunnable\nrunnable\nrunnable\n");
}

#[test]
fn fixed_lambda_inputs_allow_independent_result_inference() {
    let output = compare_program(
        "fixed-lambda-inputs",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <T,U extends T,V extends U> V deep(T t, U u, Function<T,V> f) { return f.apply(t); }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    public static void main(String[] args) {
        System.out.println(pick(link(1, null, x -> low("s"))));
        System.out.println(pick(deep("s", null, x -> low(2L))));
        for (boolean flag : new boolean[] {true, false}) {
            System.out.println(pick(flag ? link(1, null, x -> consume(num())) : null));
            System.out.println(pick(deep(1, null, x -> { return flag ? low("s") : null; })));
        }
    }
}
"#,
    );
    assert_eq!(output, b"integer\nobject\ninteger\ninteger\ninteger\ninteger\n");
}

#[test]
fn fixed_lambda_inputs_reject_unrelated_array_bounds() {
    let workspace = Workspace::new("fixed-lambda-inputs-array");
    let source = workspace.0.join("Test.java");
    std::fs::write(&source, r#"import java.util.function.Function;
class Test {
    static <T,U extends T,V extends U> V deep(T t, U u, Function<T,V> f) { return f.apply(t); }
    static <X,Y extends X> Y low(X x) { return null; }
    Runnable invalid() { return deep(new int[0], null, x -> low("s")); }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn fixed_lambda_inputs_reject_conflicting_collection_bounds() {
    let workspace = Workspace::new("fixed-lambda-inputs-wildcard");
    let source = workspace.0.join("W.java");
    std::fs::write(&source, r#"import java.util.*;
import java.util.function.Function;
class W {
    interface S extends List<String> {}
    interface I extends List<Integer> {}
    static <T> T id(T x) { return x; }
    static <X extends Comparable<X>> X rec() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V apply(T t, U u, Function<U,V> f) { return null; }
    I inherited() { return id(apply((S)null, null, x -> low(rec()))); }
    static <T,U extends T,V extends U> V link(T t,U u,Function<? super U,? extends V> f) { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    Collection<? super Integer> invalid() { return link((Set<?>)null, null, x -> consume(num())); }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(errors.matches("upper.bounds:").count(), 2, "{errors}");
    }
}

#[test]
fn recursive_inputs_keep_independent_lambda_results_in_branches() {
    let output = compare_program(
        "recursive-standalone-branch",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static <T> T first(T a, T b) { return a; }
    static String pick(Object o) { return "object"; }
    static String pick(String s) { return "string:" + s; }
    public static void main(String[] args) {
        Object o = "ok";
        boolean flag = args.length == 0;
        System.out.println(pick(flag ? map(value(), x -> "a") : null));
        System.out.println(pick(first(o instanceof String s ? map(value(), x -> s) : null, null)));
        System.out.println(pick(switch (o) {
            case String s -> map(num(), x -> flag ? s : null);
            default -> null;
        }));
    }
}
"#,
    );
    assert_eq!(output, b"string:a\nstring:ok\nstring:ok\n");
}

#[test]
fn recursive_interface_results_keep_the_object_overload_across_branches() {
    let output = compare_program(
        "recursive-interface-branches",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends java.util.ArrayList<X>> X arr() { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <T,U extends T,V extends U> V omit(T t, Function<U,V> f) { return f.apply(null); }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    static <E extends Number> String generic(E x) { return "number"; }
    static String generic(Object x) { return "object"; }
    static String single(Object x) { return "single"; }
    public static void main(String[] args) {
        System.out.println(pick(link(sup(), null, x -> val())));
        System.out.println(pick(link(arr(), null, x -> { return val(); })));
        for (boolean flag : new boolean[] {true, false}) {
            System.out.println(pick(flag ? omit(sup(), x -> val()) : null));
            System.out.println(pick(switch (flag ? 1 : 0) {
                case 1 -> link(arr(), null, x -> sup());
                default -> null;
            }));
            System.out.println(pick(flag ? omit(sup(), x -> { if (flag) return null; return val(); }) : null));
            System.out.println(generic(pick(flag ? omit(sup(), x -> flag ? val() : null) : null)));
            System.out.println(single(link(arr(), null, x -> flag ? sup() : null)));
        }
    }
}
"#,
    );
    assert_eq!(output, b"object\nobject\nobject\nobject\nobject\nobject\nsingle\nobject\nobject\nobject\nobject\nsingle\n");
}

#[test]
fn fixed_factory_parameters_do_not_bind_the_recursive_result_of_a_callback() {
    let output = compare_program(
        "fixed-factory-callback",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X input() { return null; }
    static <X extends Comparable<X>> X from(int i) { return null; }
    static <X extends java.util.List<X>> X factory(Integer i) { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U> V omit(T t, Function<U,V> f) { return f.apply(null); }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    public static void main(String[] args) {
        System.out.println(pick(omit(input(), x -> {return from(1);})));
        for (boolean flag : new boolean[]{true, false}) {
            System.out.println(pick(flag ? link(input(), null, x -> factory(any())) : null));
            System.out.println(pick(switch (1) {
                case 1 -> omit(input(), x -> flag ? from(1) : null);
                default -> null;
            }));
        }
    }
}
"#,
    );
    assert_eq!(output, b"object\nobject\nobject\nobject\nobject\n");
}

#[test]
fn a_forwarding_call_keeps_the_fixed_input_independent() {
    let output = compare_program(
        "forwarded-fixed-factory",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X val(int i) { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    public static void main(String[] args) {
        System.out.println(pick(link(num(), null, x -> low(val(1)))));
        for (boolean flag : new boolean[]{true, false}) {
            System.out.println(pick(flag ? link(num(), null, x -> consume(val(1))) : null));
        }
    }
}
"#,
    );
    assert_eq!(output, b"object\nobject\nobject\n");
}

#[test]
fn a_class_bound_on_an_independent_input_stays_local_to_the_factory() {
    let output = compare_program(
        "forwarded-class-factory",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends Number> X number(int i) { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V omit(T t,Function<U,V> f) { return f.apply(null); }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        for (boolean flag : new boolean[] {true, false}) {
            System.out.println(pick(flag ? omit(val(), x -> flag ? low(number(1)) : null) : null));
        }
    }
}
"#,
    );
    assert_eq!(output, b"object\nobject\n");
}

#[test]
fn callback_receiver_in_a_branch_can_shadow_a_field() {
    let output = compare_program("callback-branch-scope", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static class Bad {
        <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return null; }
    }
    static class Good {
        Object link(Object t, Object u, Function<Object,Object> f) { return "ok"; }
    }
    static Bad alias;
    static String pick(Object o) { return "object"; }
    static String pick(String s) { return "specific"; }
    public static void main(String[] args) {
        Object obj = new Good();
        System.out.println(pick(obj instanceof Good alias ? alias.link(num(), null, x -> num()) : null));
        System.out.println(pick(switch (obj) {
            case Good alias -> alias.link(num(), null, x -> num());
            default -> null;
        }));
    }
}
"#);
    assert_eq!(output, b"object\nobject\n");
}

#[test]
fn wildcard_upper_bounds_select_the_applicable_overload() {
    let output = compare_program("wildcard-upper-overload", r#"package demo;
class Main {
    interface Box<T> {}
    interface I<T> {}
    interface J<T> extends I<T> {}
    interface K<T> extends I<java.util.List<T>> {}
    static <T extends I<Integer>> String pick(Box<? super T> x) { return "box"; }
    static String pick(Object x) { return "object"; }
    static <T extends K<?>> void nested(Box<? super T> x) {}
    static <T extends I<java.util.List<?>>> void projected(Box<? super T> x) {}
    static <T extends I<Object>> void same(Box<? super T> x) {}
    static <V> V id(V v) { return v; }
    public static void main(String[] args) {
        Box<J<?>> unknown = null;
        Box<J<Integer>> exact = null;
        Box<K<Integer>> valid = null;
        nested(valid);
        Box<? extends K<?>> inherited = null;
        projected(inherited);
        Box<? extends I<? super Object>> matching = null;
        same(matching);
        Box<? extends J<?>> captured = null;
        System.out.println(pick(id(captured)));
        System.out.println(pick(unknown));
        System.out.println(pick(exact));
    }
}
"#);
    assert_eq!(output, b"object\nobject\nbox\n");
}

#[test]
fn captured_bounds_apply_to_nonleading_variables_and_declared_children() {
    let output = compare_program("captured-upper-declarations", r#"package demo;
class Main {
    interface Box<T> {}
    interface I<T> {}
    interface J<T> extends I<T> {}
    interface Z<X extends J<? extends Number>> {}
    static <X, T extends I<Integer>> String second(Box<? super T> a) { return "box"; }
    static String second(Object a) { return "object"; }
    static <T extends I<Integer>, X extends T> String child(Box<? super T> a) { return "box"; }
    static String child(Object a) { return "object"; }
    static <T extends I<Number>> String bounded(Z<? super T> a) { return "z"; }
    static String bounded(Object a) { return "object"; }
    public static void main(String[] args) {
        Box<? extends J<?>> a = null;
        Box<? extends J<Integer>> b = null;
        Z<?> z = null;
        System.out.println(second(a) + second(b));
        System.out.println(child(a) + child(b));
        System.out.println(bounded(z));
    }
}
"#);
    assert_eq!(output, b"objectbox\nobjectbox\nobject\n");
}

#[test]
fn inherited_capture_bounds_follow_the_declaring_interface() {
    let output = compare_program("inherited-capture-path", r#"package demo;
class Main {
    interface Box<T> {}
    interface I<T> {}
    interface Free<X> extends I<X> {}
    interface Bounded<X extends Number> extends I<X> {}
    interface Left<X extends Number> extends Bounded<X>, Free<X> {}
    interface Right<X extends Number> extends Free<X>, Bounded<X> {}
    interface Both<X extends Number> extends Free<X>, I<X> {}
    static class Parent<X> implements Free<X> {}
    static class Child<X extends Number> extends Parent<X> implements I<X> {}
    interface Pair<X,Y> {}
    interface Sub<X extends Number,Y> extends Pair<X,Y> {}
    static <T extends Pair<Number,? extends CharSequence>> void accept(Box<? super T> a) {}
    static <T extends I<? extends Number>> String pick(Box<? super T> a) { return "box"; }
    static String pick(Object a) { return "object"; }
    public static void main(String[] args) {
        Box<? extends Left<? super Integer>> left = null;
        Box<? extends Right<? super Integer>> right = null;
        Box<? extends Both<?>> both = null;
        Box<? extends Bounded<? extends Object>> explicit = null;
        Box<? extends Child<? super Integer>> child = null;
        Box<? extends Sub<? super Number,? extends String>> mixed = null;
        accept(mixed);
        System.out.println(pick(child));
        System.out.println(pick(left) + pick(right));
        System.out.println(pick(both) + pick(explicit));
    }
}
"#);
    assert_eq!(output, b"box\nobjectbox\nobjectobject\n");
}

#[test]
fn a_nested_wildcard_keeps_both_its_declaration_and_its_implicit_bound() {
    let output = compare_program("nested-capture-bound", r#"package demo;
import java.util.List;
class Main {
    interface Box<T> {}
    interface I<T> {}
    interface K<X extends Number> extends I<List<X>> {}
    static <T extends I<List<? extends java.io.Serializable>>> String pick(Box<? super T> a) { return "box"; }
    static String pick(Object a) { return "object"; }
    static <T extends I<List<? extends Integer>>> String narrow(Box<? super T> a) { return "integer"; }
    static String narrow(Object a) { return "object"; }
    static <T extends I<List<?>>> void accept(Box<? super T> a) {}
    public static void main(String[] args) {
        Box<? extends K<?>> input = null;
        accept(input);
        System.out.println(pick(input) + narrow(input));
    }
}
"#);
    assert_eq!(output, b"boxobject\n");
}

#[test]
fn wildcard_bounds_survive_nested_map_and_list_projections() {
    compare_program("nested-wildcard-map", r#"package demo;
import java.util.*;
class Main {
    interface Box<T> {}
    interface I<T> {}
    interface Pair<X extends Number,Y extends CharSequence> extends I<Map<X,List<Y>>> {}
    interface Nested<X extends Number,Y extends CharSequence> extends I<Map<List<X>,Y>> {}
    static <T extends I<? extends Map<? extends Number,List<?>>>> void mixed(Box<? super T> a) {}
    static <T extends I<Map<List<?>,? extends CharSequence>>> void nested(Box<? super T> a) {}
    static <T extends I<? super Map<List<? extends Number>,?>>> void lower(Box<? super T> a) {}
    public static void main(String[] args) {
        Box<? extends Pair<? super Integer,?>> pair = null;
        Box<? extends Nested<?,?>> input = null;
        mixed(pair);
        nested(input);
        lower(input);
    }
}
"#);
}

#[test]
fn captured_parent_arguments_constrain_the_declared_subinterface() {
    let output = compare_program("capture-parent-conflict", r#"package demo;
import java.util.List;
class Main {
    interface I<X> {}
    interface J<X> extends I<X> {}
    static <T extends J<Number>> String pick(List<? super T> x) { return "list"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        List<? extends I<Integer>> conflict = null;
        List<? extends I<Number>> exact = null;
        List<? extends I<?>> wildcard = null;
        System.out.println(pick(conflict) + pick(exact) + pick(wildcard));
    }
}
"#);
    assert_eq!(output, b"objectlistlist\n");
}

#[test]
fn captured_parent_retains_the_formal_bound_inside_nested_wildcards_and_arrays() {
    compare_program("nested-capture-parent", r#"package demo;
import java.util.List;
class Main {
    interface Box<T> {}
    interface I<X> {}
    interface Above<X extends Number> extends I<List<? extends X>> {}
    interface Below<X> extends I<List<? super X>> {}
    interface Nested<X extends Integer> extends I<List<? super List<X>>> {}
    interface Array<X extends Number> extends I<X[]> {}
    interface Dependent<X extends Number, Y extends X> extends I<List<Y>> {}
    static <T extends Above<? super Integer>> void above(Box<? super T> a) {}
    static <T extends Below<? super Integer>> void below(Box<? super T> a) {}
    static <T extends Nested<?>> void nested(Box<? super T> a) {}
    static <T extends Array<? super Number>> void array(Box<? super T> a) {}
    static <T extends Dependent<?,?>> void dependent(Box<? super T> a) {}
    public static void main(String[] args) {
        Box<? extends I<List<? extends Number>>> a = null;
        Box<? extends I<List<? super Integer>>> b = null;
        Box<? extends I<List<? super List<? extends Number>>>> c = null;
        Box<? extends I<Number[]>> d = null;
        above(a);
        below(b);
        nested(c);
        array(d);
        dependent(a);
    }
}
"#);
}

#[test]
fn a_switch_arm_with_a_callback_from_the_result_to_its_parent_constrains_overloads() {
    let output = compare_program("inverse-branch-overload", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V inverse(T t, U u, Function<V,U> f) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(java.io.Serializable s) { return "specific"; }
    static String test(boolean flag) {
        return pick(switch (flag ? 1 : 0) {
            case 1 -> inverse(value(), null, x -> id(id(null)));
            default -> null;
        });
    }
    public static void main(String[] args) {
        System.out.println(test(true) + test(false));
    }
}
"#);
    assert_eq!(output, b"objectobject\n");
}

#[test]
fn a_null_sibling_does_not_change_the_forwarded_lambda_result() {
    let output = compare_program("forwarded-null-sibling", r#"package demo;
import java.util.List;
import java.util.function.Function;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X> X first(X x, X y) { return x; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object o) { return "object"; }
    static String pick(List<?> s) { return "specific"; }
    static String test(boolean flag) {
        return pick(link(value(), null, x -> flag ? first(text(), null) : null));
    }
    public static void main(String[] args) {
        System.out.println(test(true) + test(false));
    }
}
"#);
    assert_eq!(output, b"objectobject\n");
}

#[test]
fn lifted_input_and_block_lambda_can_select_a_more_specific_overload() {
    compare_program("joint-block-target", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <Z extends X,X> X forward(X x) { return x; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "specific"; }
    static String test(boolean flag) {
        return pick(flag ? null : link(nums(), null, x -> { return forward(val()); }));
    }
    public static void main(String[] args) {
        System.out.println(test(true) + test(false));
    }
}
"#);
}

#[test]
fn a_failed_joint_solution_must_not_hide_a_conflicting_lambda_bound() {
    let workspace = Workspace::new("joint-callback-conflict");
    let file = workspace.0.join("Test.java");
    let source = r#"import java.util.List;
import java.util.function.Function;
class Test {
    static <X extends List<X>> X list() { return null; }
    static <X extends Number> X narrow(X x) { return x; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static void pick(Object x) {}
    static void pick(List<?> x) {}
    void test(boolean flag) {
        pick(flag ? link(nums(), null, x -> flag ? narrow(list()) : null) : null);
    }
}
"#;
    for mut compiler in [common::jdk("javac"), ravac()] {
        compiler.arg("-XDrawDiagnostics").arg(&file);
        std::fs::write(&file, source).unwrap();
        let output = compiler.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        std::fs::write(&file, source.replace("narrow(list())", "narrow(nums())")).unwrap();
        success(&mut compiler);
    }
}

#[test]
fn forwarding_a_lambda_result_twice_keeps_the_switch_overload() {
    compare_program("twice-forwarded-switch", r#"package demo;
import java.util.function.Function;
class Main {
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<? super U,? extends V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "specific"; }
    static String test(boolean flag) {
        return pick(switch (flag ? 1 : 0) {
            case 1 -> call(sup(), null, x -> id(id(any())));
            default -> null;
        });
    }
    public static void main(String[] args) {
        System.out.println(test(true) + test(false));
    }
}
"#);
}

#[test]
fn a_cast_null_in_an_independent_result_does_not_fix_the_callback_input() {
    compare_program("independent-cast-null", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    static String test(boolean flag) {
        return pick(flag ? link(text(), null, x -> flag ? consume((Number)null) : null) : null);
    }
    public static void main(String[] args) {
        System.out.println(test(true) + test(false));
    }
}
"#);
}

#[test]
fn a_reversed_chain_in_a_branch_can_rule_out_a_class_overload() {
    compare_program("reverse-class-branch", r#"package demo;
import java.util.function.Function;
class Main {
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X any() { return null; }
    static <X> X first(X a, X b) { return a; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <X extends Number & Comparable<X>> X var(X... xs) { return null; }
    static <V extends U,U extends T,T> V rev(T t, U u, Function<U,V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String other(Object x) { return "object"; }
    static String other(java.io.Serializable x) { return "serializable"; }
    static void test(boolean flag) {
        System.out.println(pick(flag ? rev(var(), null, x -> flag ? first(any(), null) : null) : null));
        System.out.println(pick(flag ? rev(var(), null, x -> first(null, null)) : null));
        System.out.println(pick(flag ? rev(num(), null, x -> low(var())) : null));
        System.out.println(other(flag ? null : rev(num(), null, x -> flag ? any() : null)));
    }
    public static void main(String[] args) {
        test(true);
        test(false);
    }
}
"#);
}

#[test]
fn a_null_arm_inside_an_identity_wrapped_callback_adds_no_bounds() {
    compare_program("null-arm-wrapped-callback", r#"package demo;
import java.util.function.Function;
class Main {
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> X fwd(X x) { return x; }
    @SafeVarargs static <X extends Number & Comparable<X>> X var(X... xs) { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    static String test(boolean flag) {
        return pick(id(link(var(), null, x -> flag ? fwd(any()) : null)));
    }
    public static void main(String[] args) {
        System.out.println(test(true) + test(false));
    }
}
"#);
}

#[test]
fn a_wildcard_interface_can_target_the_first_declared_result_variable() {
    compare_program("reversed-wildcard-target", r#"package demo;
import java.util.List;
import java.util.ArrayList;
import java.util.function.Function;
class Main {
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X extends ArrayList<X>> X arr() { return null; }
    @SafeVarargs static <X extends Number & Comparable<X>> X var(X... xs) { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <V extends U,U extends T,T> V rev(T t, U u, Function<U,V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(List<?> x) { return "list"; }
    static void test(boolean flag) {
        System.out.println(pick(flag ? null : rev(var(), null, x -> thru(val()))));
        System.out.println(pick(flag ? rev(list(), null, x -> flag ? low(arr()) : null) : null));
    }
    public static void main(String[] args) {
        test(true);
        test(false);
    }
}
"#);
}

#[test]
fn a_third_overload_can_constrain_a_reversed_callback_branch() {
    let workspace = Workspace::new("third-branch-target");
    let file = workspace.0.join("Test.java");
    std::fs::write(&file, r#"import java.util.List;
import java.util.function.Function;
class Test {
    static <X extends Enum<X>> X en() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X> X first(X x, X y) { return x; }
    static <V extends U,U extends T,T> V rev(T t, U u, Function<U,V> f) { return null; }
    static void pick(Object x) {}
    static void pick(Number x) {}
    static void pick(List<?> x) {}
    void test(boolean flag) {
        pick(flag ? null : rev(en(), null, x -> flag ? first(list(), null) : null));
    }
}
"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Test.java"), "{output:?}");
    }
}

#[test]
fn typed_argument_keeps_the_capture_of_its_sibling() {
    let output = compare_program("sibling-capture", r#"package demo;
class Main {
    interface A<T> {}
    interface I<T> {}
    interface M<T> extends I<java.util.List<T>> {}
    static <V> V id(V v) { return v; }
    static <T extends I<?>, X extends T> String pick(A<? super T> a, X x) { return "first"; }
    static <T extends I<?>, X extends T> String rev(X x, A<? super T> a) { return "last"; }
    static String pick(Object a, Object x) { return "object"; }
    static String rev(Object x, Object a) { return "object"; }
    public static void main(String[] args) {
        A<? extends M<?>> a = null;
        System.out.println(pick(a, id(null)));
        System.out.println(rev(id(null), a));
        System.out.println(pick(args.length == 0 ? a : null, null));
    }
}"#);
    assert_eq!(output, b"first\nlast\nfirst\n");
}

#[test]
fn delayed_parent_bound_still_constrains_nested_identity() {
    let output = compare_program("captured-parent-identity", r#"package demo;
class Main {
    interface A<T> {}
    interface I<T> {}
    static <V> V id(V v) { return v; }
    static <X extends T, T extends I<?>> String pick(A<? super T> a, X x) { return "specific"; }
    static String pick(Object a, Object x) { return "object"; }
    public static void main(String[] args) {
        A<? extends I<Integer>> a = null;
        System.out.println(pick(args.length == 0 ? a : null, id(null)));
    }
}"#);
    assert_eq!(output, b"specific\n");
}

#[test]
fn captured_upper_bound_projects_through_nested_type_arguments() {
    let output = compare_program("project-captured-argument", r#"package demo;
import java.util.List;
class Main {
    interface A<T> {}
    interface I<T> {}
    interface M<T> extends I<List<T>> {}
    static <T extends I<List<?>>, U extends T> String pick(A<? super T> x) { return "specific"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        A<? extends M<?>> a = null;
        A<M<?>> b = null;
        System.out.println(pick(a));
        System.out.println(pick(args.length == 0 ? a : null));
        System.out.println(pick(b));
    }
}"#);
    assert_eq!(output, b"specific\nspecific\nobject\n");
}

#[test]
fn captured_result_still_has_to_meet_the_outer_bound() {
    let w = Workspace::new("project-captured-result");
    let source = w.0.join("Bad.java");
    std::fs::write(&source, r#"import java.util.List;
class Bad {
    interface A<T> {}
    interface I<T> {}
    interface M<T extends Number> extends I<List<T>> {}
    static <X extends T,T extends I<List<?>>> T pick(A<? super T> a) { return null; }
    static <X extends I<List<?>>> String want(X x) { return "specific"; }
    static String want(Object x) { return "object"; }
    String test(A<? extends M<? extends Object>> a) { return want(pick(a)); }
}"#).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let output = compiler.arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn generic_overload_keeps_the_conditional_target_for_a_linked_callback() {
    let output = compare_program("generic-branch-overload", r#"package demo;
import java.util.List;
import java.util.Map;
import java.util.function.Function;

public class Main {
    static <X extends List<X>> X list() { return null; }
    static <X extends Map<String,X>> X tree() { return null; }
    static <X, Y extends X, Z extends Y> X thru(X x) { return x; }
    static <T, U extends T, V extends U> V omit(T t, Function<U,V> f) { return null; }
    static <T, U extends T, V extends U> V top(T t, Function<T,V> f) { return null; }

    static String pick(Object x) { return "object"; }
    static <W extends Runnable> String pick(W x) { return "generic"; }
    static String fixed(Object x) { return "object"; }
    static String fixed(Runnable x) { return "fixed"; }
    static String which(Object x) { return "object"; }
    static String which(Integer... x) { return "array"; }
    static <W extends CharSequence> String which(W x) { return "sequence"; }

    static void test(boolean flag) {
        System.out.println(pick(flag ? omit(list(), x -> flag ? tree() : null) : null));
        System.out.println(fixed(flag ? omit(list(), x -> flag ? tree() : null) : null));
        System.out.println(which(flag ? null : top(list(), x -> thru(tree()))));
        System.out.println(which(flag ? null : new Integer[0]));
    }
    public static void main(String[] args) { test(true); test(false); }
}"#);
    assert_eq!(output, b"generic\nobject\nsequence\narray\ngeneric\nobject\nsequence\narray\n");
}

#[test]
fn inherited_parameterized_bounds_still_constrain_the_callback_result() {
    let w = Workspace::new("generic-branch-parent");
    let source = w.0.join("Bad.java");
    std::fs::write(&source, r#"import java.util.List;
import java.util.function.Function;
class Bad {
    interface ID extends Comparable<Integer> {}
    static <X extends List<X>> X list() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X, Y extends X> X fwd(X x) { return x; }
    static <T, U extends T, V extends U> V omit(T t, Function<U,V> f) { return null; }
    static void pick(Object x) {}
    static <W extends ID> void pick(W x) {}
    static void pick(Integer... x) {}
    static void pick(String[] x) {}
    void bad(boolean flag) { pick(flag ? omit(list(), x -> fwd(val())) : null); }
}"#).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let output = compiler.arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn raw_target_can_constrain_a_forwarded_lambda_result() {
    let output = compare_program("raw-link-forward", r#"package demo;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Function;

public class Main {
    static <X extends ArrayList<String>> X fixed() { return null; }
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X, Y extends X, Z extends Y, W> X forward(X x) { return x; }
    static <T, U extends T, V extends U> V call(T t, U u, Function<U,V> fn) { return null; }
    static Comparable asComparable() { return call(fixed(), null, x -> forward(text())); }
    static ArrayList asList() { return call(fixed(), null, x -> forward(list())); }
    static String pick(Comparable c) { return "specific"; }
    static String pick(Object o) { return "fallback"; }

    public static void main(String[] args) {
        System.out.println(asComparable() == null);
        System.out.println(asList() == null);
        System.out.println(pick(call(fixed(), null, x -> forward(text()))));
    }
}"#);
    assert_eq!(output, b"true\ntrue\nspecific\n");
}

#[test]
fn an_unused_trailing_type_parameter_preserves_callback_selection() {
    let output = compare_program("unused-chain-variable", r#"package demo;
import java.util.List;
import java.util.Set;
import java.util.function.Function;
public class Main {
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X extends Set<X>> X set() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X, Y extends X> X forward(X x) { return x; }
    static <T, U extends T, V extends U, W> V call(T t, U u, Function<V,U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    static String choose(Object x) { return "object"; }
    static String choose(Integer x) { return "integer"; }
    public static void main(String[] args) {
        System.out.println(pick(call(task(), any(), x -> forward(text()))));
        System.out.println(choose(call(list(), any(), x -> { return id(set()); })));
    }
}"#);
    assert_eq!(output, b"object\nobject\n");
}

#[test]
fn an_unconstrained_second_parent_does_not_narrow_the_callback() {
    let output = compare_program("inverse-repeat-parent", r#"package demo;
import java.util.List;
import java.util.function.Function;
public class Main {
    static <X extends List<Integer>> X integers() { return null; }
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X comparable() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X> X first(X x, X y) { return x; }
    static <T, U extends T, V extends U> V call(T t, T other, Function<V,U> f) { return null; }
    static String accept(Object x) { return "ok"; }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(call(comparable(), any(), x -> first(list(), null))));
        System.out.println(accept(call(integers(), any(), x -> first(list(), null))));
    }
}"#);
    assert_eq!(output, b"object\nok\n");
}

#[test]
fn forwarded_interface_factories_widen_inverse_wildcard_callbacks() {
    let output = compare_program("inverse-wildcard-factories", r#"package demo;
import java.util.Set;
import java.util.function.Function;
public class Main {
    static <X> X any() { return null; }
    static <X extends Comparable<? super X>> X comparable() { return null; }
    static <X extends Set<X>> X set() { return null; }
    static <X> X first(X x, X y) { return x; }
    static <X> X id(X x) { return x; }
    static <T, U extends T, V extends U> V call(T t, U u, Function<? super V, U> f) { return null; }
    static <T, U extends T, V extends U> V map(T t, U u, Function<V, ? extends U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Double x) { return "double"; }
    public static void main(String[] args) {
        System.out.println(pick(id(call(comparable(), any(), x -> { return first(set(), null); }))));
        System.out.println(pick(map(comparable(), any(), x -> id(set()))));
    }
}"#);
    assert_eq!(output, b"object\nobject\n");
}

#[test]
fn a_second_forwarder_can_constrain_the_wildcard_result() {
    let dir = Workspace::new("inverse-wildcard-nested");
    let file = dir.0.join("Invalid.java");
    std::fs::write(&file, r#"import java.util.function.Function;
class Invalid {
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends java.util.Set<X>> X set() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X, Y extends X, Z extends Y> X thru(X x) { return x; }
    static <T, U extends T, V extends U> V call(T t, U u, Function<V, ? extends U> f) { return null; }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    void test() { pick(id(call(list(), any(), x -> id(thru(set()))))); }
}"#).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn raw_callback_target_respects_result_order_and_independent_bounds() {
    let w = Workspace::new("raw-link-bounds");
    let source = w.0.join("Bad.java");
    let declarations = r#"import java.util.*;
import java.util.function.Function;
class Bad {
    static <X extends ArrayList<String>> X fixed() { return null; }
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X extends List<String>> X strings() { return null; }
    static <X, Y extends X, Z extends Y, W> X forward(X x) { return x; }
    static <X, Y extends X, Z extends Y, W extends Number> X bounded(X x) { return x; }
    static <T, U extends T, V extends U> V call(T t, U u, Function<U,V> fn) { return null; }
    static <V extends U, T, U extends T> V first(T t, U u, Function<U,V> fn) { return null; }
    static void pick(Comparable c) {}
    static void pick(Double d) {}
"#;
    for body in [
        "void test() { pick(first(fixed(), null, x -> forward(text()))); }",
        "Iterable test() { return call(strings(), null, x -> bounded(list())); }",
    ] {
        std::fs::write(&source, format!("{declarations}{body}\n}}")).unwrap();
        let mut raw = ravac();
        raw.arg("-XDrawDiagnostics");
        for mut compiler in [common::jdk("javac"), ravac(), raw] {
            let output = compiler.arg(&source).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{body}: {output:?}");
        }
    }
}

#[test]
fn a_forwarded_null_cast_keeps_its_declared_type_in_conditional_overload_selection() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <Z extends Y,Y extends X,X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Number n) { return "number"; }
    static String other(Object o) { return "object"; }
    static String other(String s) { return "string"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(flag ? apply(value(), x -> id((Integer)null)) : null));
        System.out.println(other(flag ? apply(value(), x -> id((Integer)null)) : null));
    }
}
"#;
    let out = compare_program("forwarded-null-cast", source);
    assert_eq!(out, b"object\nobject\n");
}

#[test]
fn nested_callbacks_with_uniform_class_bounds_keep_the_specific_target() {
    let output = compare_program(
        "uniform-callback-bounds",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<U,U> f) { return null; }
    static String pick(String value) { return "string"; }
    static String pick(Object value) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(call(low(1), null, x ->
            low(call(low(1), null, y ->
                low(call(low(1), null, z -> low(1))))))));
    }
}"#,
    );
    assert_eq!(output, b"string\n");
}

#[test]
fn identity_preserves_the_interface_target_of_a_fresh_callback_subtype() {
    let source = r#"package demo;
import java.util.function.Function;
import java.util.List;
class Main {
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return fn.apply(5); }
    static <T,U extends T,V extends U> V other(T t, U u, Function<String,V> fn) { return fn.apply("s"); }
    static String pick(Object o) { return "object"; }
    static String pick(List<?> v) { return "list"; }
    static String choose(Object o) { return "object"; }
    static String choose(Runnable v) { return "task"; }
    public static void main(String[] args) {
        System.out.println(pick(apply(fixed(), x -> { return id(low(1L)); })));
        System.out.println(choose(other(nums(), null, x -> id(low(x)))));
    }
}
"#;
    assert_eq!(compare_program("interface-callback-subtype", source), b"list\ntask\n");
}

#[test]
fn concrete_interface_arguments_can_conflict_with_a_forwarded_lower_bound() {
    let source = r#"import java.util.function.Function;
class Lost {
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V f(T t, Function<Integer,V> g) { return null; }
    static void pick(Object x) {}
    static void pick(Comparable<String> x) {}
    void test(boolean flag) { pick(flag ? f(any(), x -> id(low(1))) : null); }
}"#;
    let w = Workspace::new("concrete-interface-lower-bound");
    std::fs::write(w.0.join("Lost.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Lost.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("compiler.misc.incompatible.type.in.conditional"), "{errors}");
        assert!(errors.contains("1 error"), "{errors}");
    }
}

#[test]
fn a_null_branch_keeps_the_independent_generic_fallback() {
    let source = r#"package demo;
class Parent {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Parent {
    interface Self<X> {}
    interface Op<A,B> { B apply(A arg); }
    static <X extends Self<X>> X self() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends Comparable<? super X>,Y extends X> X value() { return null; }
    static <A> A take(A... args) { return args[0]; }
    static <T,U extends T,V extends U,W,Z> V call(T t, U u, Op<V,U> f) {
        f.apply(null);
        return null;
    }
    static String use(Number a) { return "number"; }
    static String use(Double a) { return "double"; }
    static void test(boolean flag) {
        String a = use(flag ? call(self(), any(), x -> id(x)) : null);
        String b = use(switch (flag ? 1 : 0) {
            case 0 -> null;
            default -> call(self(), any(), x -> take(value()));
        });
        System.out.println(a + "/" + b);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(compare_program("free-result-branch", source), b"null/null\nnull/null\n");
    let inherited = source.replace("class Parent {", "class Parent<E> {")
        .replace("static <X,Y>", "<X extends E,Y>")
        .replace("extends Parent {", "extends Parent<Object> {")
        .replace("static String use", "String use")
        .replace(" = use(", " = new Main().use(");
    assert_eq!(compare_program("free-result-receiver", &inherited), b"null/null\nnull/null\n");
}

#[test]
fn sibling_branches_keep_the_generic_fallback_for_a_short_chain() {
    let source = r#"package demo;
class Parent {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Parent {
    interface Op<A,B> { B apply(A a); }
    static <X> X any() { return null; }
    static <X extends java.util.ArrayList<X>> X deep() { return null; }
    static <X extends Comparable<X>> X comparable() { return null; }
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X extends Comparable<? super X>, Y extends X> X value() { return null; }
    static <A> A take(A... items) { return items[0]; }
    static <T,U extends T,V extends U> V call(T t, U u, Op<V,U> op) {
        op.apply(null);
        return null;
    }
    static <T,U extends T,V extends U,W> V lower(T t, U u, Op<? super V,U> op) {
        op.apply(null);
        return null;
    }
    static String use(Integer x) { return "integer"; }
    static void test(boolean flag) {
        String a = use(flag ? call(job(), any(), x -> x) : any());
        String b = use(switch(flag ? 1 : 0) {
            case 0 -> any();
            default -> call(deep(), any(), x -> take(value()));
        });
        String c = use(flag ? lower(deep(), any(), x -> take(comparable())) : null);
        System.out.println(a + "/" + b + "/" + c);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    let expected = b"null/null/null\nnull/null/null\n";
    assert_eq!(compare_program("free-result-sibling", source), expected);
    let boxed = source.replace(" : any());", " : 1);")
        .replace("case 0 -> any();", "case 0 -> 3;")
        .replace(" : null);", " : 2);");
    assert_eq!(compare_program("free-result-boxed", &boxed), expected);
    let text = source.replace("use(Integer", "use(String")
        .replace(" : any());", " : \"hi\");")
        .replace("case 0 -> any();", "case 0 -> \"hi\";");
    assert_eq!(compare_program("free-result-text", &text), expected);
}

#[test]
fn nested_null_arms_keep_the_call_target_and_pattern_scope() {
    let mut expression = "make(() -> text)".to_string();
    for i in 0..64 {
        expression = if i % 2 == 0 {
            format!("flag ? ({expression}) : null")
        } else {
            format!("!flag ? null : ({expression})")
        };
    }
    let source = r#"package demo;
public class Main {
    static <T> T make(java.util.function.Supplier<T> f) { return f.get(); }
    static <T> T pass(T t) { return t; }
    static String test(boolean flag, String text) {
        return pass(EXPRESSION);
    }
    static String scoped(Object o, boolean flag) {
        return pass(o instanceof String s ? (flag ? make(() -> s) : null) : null);
    }
    public static void main(String[] args) {
        System.out.println(test(true, "yes") + "/" + test(false, "no"));
        System.out.println(scoped("bound", true) + "/" + scoped(42, true));
    }
}"#.replace("EXPRESSION", &expression);
    assert_eq!(compare_program("nested-null-arms", &source), b"yes/null\nbound/null\n");
}

#[test]
fn recursive_sibling_does_not_force_the_fixed_overload() {
    let source = r#"package demo;
class Base {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Base {
    interface Op<A,B> { B apply(A a); }
    static <X> X any() { return null; }
    static <X extends java.util.ArrayList<X>> X deep() { return null; }
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X extends Runnable> X limited(X x) { return x; }
    static <X extends Comparable<? super X>, Y extends X> X value() { return null; }
    static <T,U extends T,V extends U,W,Z> V call(T t, U u, Op<V,U> op) {
        op.apply(null);
        return null;
    }
    static String use(CharSequence x) { return "fixed"; }
    static void test(boolean flag) {
        String a = use(flag ? call(job(), any(), x -> null) : flag ? "s" : deep());
        String b = use(flag ? call(job(), any(), x -> x) : limited(null));
        String c = use(switch (flag ? 1 : 0) {
            case 0 -> value();
            default -> call(job(), any(), x -> null);
        });
        System.out.println(a + "/" + b + "/" + c);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(compare_program("recursive-sibling-overloads", source), b"null/null/null\nnull/null/null\n");
}

#[test]
fn repeated_input_overload_checks_the_recursive_second_argument() {
    let source = r#"package demo;
class Base {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Base {
    interface Self<S> {}
    interface Op<A,B> { B apply(A x); }
    static <X> X any() { return null; }
    static <X extends Self<X>> X self() { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Op<V,U> f) { return null; }
    static String use(Runnable value) { return "fixed"; }
    static void test(boolean flag) {
        String a = use(call(any(), self(), x -> null));
        String b = use(flag ? call(any(), self(), x -> null) : self());
        String c = use(flag ? call(null, self(), x -> null) : self());
        System.out.println(a + "/" + b + "/" + c);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(compare_program("repeated-input-overload", source), b"null/null/null\nnull/null/null\n");
}

#[test]
fn repeated_input_keeps_the_independent_lambda_result_unbounded() {
    let source = r#"package demo;
class Parent {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Parent {
    interface Op<A,B> { B apply(A a); }
    static <X> X any() { return null; }
    static <X extends java.util.ArrayList<X>> X deep() { return null; }
    static <X extends Comparable<X>,Y extends X> X value() { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Op<V,U> f) {
        f.apply(null);
        return null;
    }
    static String use(Integer value) { return "fixed"; }
    static void test(boolean flag) {
        String a = use(call(any(), deep(), x -> value()));
        String b = use(flag ? call(null, deep(), x -> value()) : any());
        System.out.println(a + "/" + b);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(compare_program("recursive-second-callback", source), b"null/null\nnull/null\n");
    let fixed = source.replace("use(Integer value)", "use(Object value)");
    assert_eq!(compare_program("recursive-second-object", &fixed), b"fixed/fixed\nfixed/fixed\n");
}

#[test]
fn a_null_argument_to_a_recursive_factory_does_not_fix_the_overload() {
    let source = r#"package demo;
class Base {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Base {
    interface Op<A,B> { B apply(A a); }
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X require(X x) { return x; }
    static <X extends Comparable<X>,Y extends X> X value() { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Op<V,U> f) { return null; }
    static String use(Runnable value) { return "fixed"; }
    static void test(boolean flag) {
        String a = use(call(any(), require(null), x -> null));
        String b = use(flag ? call(null, value(), x -> null) : any());
        System.out.println(a + "/" + b);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(compare_program("bounded-factory-overload", source), b"null/null\nnull/null\n");
}

#[test]
fn a_raw_receiver_erases_the_recursive_factory_bound() {
    let source = r#"package demo;
class Base {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Base {
    static class Box<A> {
        <X extends Comparable<X>, Y extends X> X value() { return null; }
    }
    static Box raw = new Box();
    interface Op<A,B> { B apply(A a); }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U,W> V call(T a, T b, Op<V,U> f) { return null; }
    static String use(Integer value) { return "fixed"; }
    static String test(boolean flag) {
        return use(flag ? call(any(), raw.value(), x -> flag ? x : null) : any());
    }
    public static void main(String[] args) { System.out.println(test(true) + "/" + test(false)); }
}"#;
    assert_eq!(compare_program("raw-factory-overload", source), b"fixed/fixed\n");
}

#[test]
fn a_dependent_return_preserves_the_recursive_input_for_overload_selection() {
    let source = r#"package demo;
class Base {
    static <X,Y> Y use(X x) { return null; }
}
public class Main extends Base {
    interface Op<A,B> { B apply(A a); }
    static <X extends Comparable<X>,Y extends X> Y child(X x) { return null; }
    static <X extends Comparable<X>,Y extends X> X value() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U> V call(T t, T b, Op<V,U> f) { return null; }
    static String use(Comparable<?> x) { return "fixed"; }
    public static void main(String[] args) {
        String a = use(call(null, child(null), x -> null));
        String b = use(call(any(), child(null), x -> value()));
        System.out.println(a + "/" + b);
    }
}"#;
    assert_eq!(compare_program("dependent-result-overload", source), b"null/null\n");
}

#[test]
fn an_inner_call_can_resolve_an_inherited_recursive_bound_first() {
    let source = r#"package demo;
public class Main {
    interface Self<A> {}
    static class Parent implements Self<java.util.List<Parent>> {}
    static class Child extends Parent {}
    static class Node implements Self<Node[]> {}
    static class Leaf extends Node {}
    static <X extends Self<java.util.List<X>>,Y extends X> Y nested(X x) { return null; }
    static <X extends Self<X[]>,Y extends X> Y array(X x) { return null; }
    static <X extends Comparable<X>,Y extends X> Y value(X x) { return null; }
    static <T,U extends T> U pick(T t, U u) { return u; }
    static <T,U extends T> U feed(T t, java.util.function.Supplier<U> f) { return f.get(); }
    public static void main(String[] args) {
        Object a = pick(new Child(), nested(null));
        Object b = pick(new Leaf(), array(null));
        Object c = pick(null, pick("s", value(null)));
        Object d = feed((Object)null, () -> pick("s", value(null)));
        System.out.println(a + "/" + b + "/" + c + "/" + d);
    }
}"#;
    assert_eq!(compare_program("nested-recursive-lower", source), b"null/null/null/null\n");
}

#[test]
fn a_class_bounded_wildcard_checks_lifted_results_before_implicit_lambda_returns() {
    let source = r#"package demo;
import java.util.function.Function;
import java.util.function.Supplier;
public class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <T> T id(T t) { return t; }
    static <T> T first(T a, T b) { return a; }
    @SafeVarargs static <T> T tail(T a, Function<String,T>... fs) { return a; }
    @SafeVarargs static <T> T supply(T a, Supplier<T>... fs) { return a; }
    static String pick(Object o) { return "Object"; }
    static String pick(Comparable<? extends Number> o) { return "Comparable"; }
    public static void main(String[] args) {
        System.out.println(pick(id(value())));
        System.out.println(pick(first(value(), null)));
        System.out.println(pick(first(value(), 1)));
        System.out.println(pick(tail(value(), s -> 1, s -> 1)));
        System.out.println(pick(supply(value(), () -> 1)));
    }
}
"#;
    assert_eq!(
        compare_program("lifted-class-wildcard", source),
        b"Object\nObject\nComparable\nObject\nComparable\n"
    );
}

#[test]
fn recursive_class_bounds_keep_their_parameterization_through_identity() {
    let source = r#"package demo;
public class Main {
    static class G<T> {}
    static <X extends G<X>> X value() { return null; }
    static <T> T id(T t) { return t; }
    static String pick(G<? extends G<?>> x) { return "G"; }
    static String pick(Object x) { return "Object"; }
    public static void main(String[] args) {
        System.out.println(pick(id(value())));
    }
}
"#;
    assert_eq!(compare_program("recursive-class-wildcard", source), b"G\n");
}

#[test]
fn a_trailing_lambda_constrains_earlier_varargs_inputs_after_overload_selection() {
    let source = r#"package demo;
import java.io.Serializable;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <X extends Serializable & Comparable<X>> X serial() { return null; }
    static <X extends Number & Comparable<? super X> & Runnable> X task() { return null; }
    @SafeVarargs static <T> T tail(T a, Function<String,T>... fs) { return a; }
    static String pick(Object o) { return "Object"; }
    static String pick(Comparable<?> o) { return "Comparable"; }
    static String number(Object o) { return "Object"; }
    static String number(Comparable<? extends Number> o) { return "Number"; }
    static String text(Object o) { return "Object"; }
    static String text(Comparable<? extends CharSequence> o) { return "CharSequence"; }
    public static void main(String[] args) {
        System.out.println(pick(tail(value(), s -> 1)));
        System.out.println(number(switch (args.length) {
            case 0 -> tail(value(), s -> 1);
            default -> null;
        }));
        System.out.println(text(tail(serial(), s -> "s")));
        System.out.println(pick(switch (args.length) {
            case 0 -> tail(task(), s -> 1);
            default -> null;
        }));
    }
}
"#;
    assert_eq!(
        compare_program("varargs-lambda-input", source),
        b"Comparable\nObject\nObject\nObject\n"
    );
}

#[test]
fn the_selected_object_parameter_targets_callbacks_in_switch_arms() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <T> T tail(T a, Function<String,T>... fs) { return a; }
    static String pick(Object o) { return "Object"; }
    static String pick(Comparable<? extends Number> o) { return "Number"; }
    static String test(Object o) {
        return pick(switch (o) {
            case Integer i -> i;
            case String s -> { int n = s.length(); yield n; }
            default -> tail(value(), s -> s);
        });
    }
    public static void main(String[] args) {
        System.out.println(test(1));
        System.out.println(test(""));
        System.out.println(test(1L));
    }
}
"#;
    assert_eq!(compare_program("switch-object-callback", source), b"Object\nObject\nObject\n");
}

#[test]
fn object_varargs_target_branch_callbacks_only_after_fixed_arity() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    @SafeVarargs static <T> T tail(T a, Function<String,T>... fs) { return a; }
    static <X extends Number & Comparable<X>> X value() { return null; }
    static int count(Object... xs) { return xs == null ? -1 : xs.length; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(count(flag ? tail(value(), s -> s) : null));
        System.out.println(count(switch (args.length) {
            case 0 -> tail(value(), s -> s);
            default -> null;
        }));
        System.out.println(count(flag ? tail(new String[2], s -> null) : null));
    }
}
"#;
    assert_eq!(compare_program("object-varargs-callback", source), b"1\n1\n2\n");
}

#[test]
fn the_first_expanded_varargs_argument_uses_the_element_as_its_target() {
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <T> T series(T... ts) { return null; }
    static void pick(Comparable<? super Integer> t) {}
    static void pick(Object t) {}
    void test(boolean flag) {
        pick(series(flag ? value() : null, null));
        pick(series(null, flag ? value() : null));
    }
}
"#;
    assert!(compare_diagnostics("first-expanded-vararg", &[("Test.java", source)], &[]).is_empty());
}

#[test]
fn nested_array_factory_preserves_the_suppliers_target() {
    let source = r#"package demo;
public class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <A> A[] array(java.util.function.Supplier<A> s, A... xs) { return xs; }
    @SafeVarargs static <T> String gather(T... xs) { return xs.getClass().getName(); }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(gather(array(() -> value()), null));
        System.out.println(gather(switch (args.length) { case 0 -> array(() -> value()); default -> null; }, null));
        System.out.println(gather(flag ? array(() -> value()) : null, null));
        System.out.println(gather(array(() -> value()), new Integer[2]));
    }
}
"#;
    let output = compare_program("nested-array-supplier", source);
    assert_eq!(output, b"[[Ljava.lang.Object;\n".repeat(4));
}

#[test]
fn a_sibling_can_constrain_the_component_of_a_supplied_array() {
    // Both compilers reject the call, with different diagnostics.
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <A> A[] array(java.util.function.Supplier<A> s, A... xs) { return xs; }
    static <T, U extends T> T[] lock(U[] xs, java.util.List<T> list) { return xs; }
    Object[] test(java.util.List<Object> list) { return lock(array(() -> value()), list); }
}
"#;
    let w = Workspace::new("supplied-array-sibling");
    let file = w.0.join("Test.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn array_components_with_a_declared_parent_keep_the_sibling_target() {
    let source = r#"package demo;
public class Main {
    @SafeVarargs static <T, U extends T> U[] arrays(T t, U... xs) { return xs; }
    @SafeVarargs static <T> String gather(T... xs) { return xs.getClass().getName(); }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(gather(flag ? arrays(1) : null, new Integer[2]));
        System.out.println(gather(flag ? arrays(1) : null, new Number[2]));
    }
}
"#;
    let output = compare_program("dependent-array-component", source);
    assert_eq!(output, b"[[Ljava.lang.Integer;\n[[Ljava.lang.Number;\n");
}

#[test]
fn fixed_array_parameters_target_suppliers_in_direct_and_branch_calls() {
    let source = r#"package demo;
public class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <A> A[] array(java.util.function.Supplier<A> s, A... xs) { return xs; }
    static String type(Number[] xs) { return xs.getClass().getName(); }
    public static void main(String[] args) {
        System.out.println(type(array(() -> value())));
        System.out.println(type(args.length == 0 ? array(() -> value()) : null));
        System.out.println(type(switch (args.length) { case 0 -> array(() -> value()); default -> null; }));
    }
}
"#;
    let output = compare_program("fixed-array-supplier", source);
    assert_eq!(output, b"[Ljava.lang.Number;\n".repeat(3));
}

#[test]
fn fixed_array_target_does_not_flow_through_an_intermediate_generic_call() {
    // Both compilers reject the call, with different diagnostics.
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <A> A[] array(java.util.function.Supplier<A> s, A... xs) { return xs; }
    static <T> T[] lock(T[] xs, java.util.List<T> list) { return xs; }
    static void check(Number[] xs) {}
    void test(boolean flag, java.util.List<Number> list) {
        check(lock(flag ? array(() -> value()) : null, list));
    }
}
"#;
    let w = Workspace::new("fixed-array-nested-call");
    let file = w.0.join("Test.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn overloaded_lambda_is_selected_before_solving_recursive_siblings() {
    let source = r#"package demo;
import java.util.List;
import java.util.function.Function;
public class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <I> I id(I x) { return x; }
    static <T> T[] hold(T t, T[] a, List<T> list) { return a; }
    @SafeVarargs static <A> A[] array(Function<String,A> f, A... xs) { return xs; }
    @SafeVarargs static <X> X array(X... xs) { throw new AssertionError(); }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <T> String gather(T... xs) { return xs.getClass().getName(); }
    static <W extends CharSequence & Comparable<W>> W word() { return null; }
    @SafeVarargs static <T> String collect(T v, T... xs) { return xs.getClass().getName(); }
    static String check() { return collect(word(), array(s -> id(1)), new Object[0]); }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        List<String> list = null;
        Object a = hold(id(value()), flag ? array(s -> null) : null, list);
        Object b = hold(value(), flag ? array((String s) -> null) : null, list);
        System.out.println(a.getClass().getName());
        System.out.println(b.getClass().getName());
        System.out.println(gather(array((String s) -> num()), new Object[0]));
        System.out.println(check());
    }
}"#;
    let output = compare_program("overloaded-recursive-sibling", source);
    assert_eq!(output, b"[Ljava.lang.String;\n[Ljava.lang.String;\n[[Ljava.lang.Object;\n[Ljava.lang.Object;\n");
}

#[test]
fn deeply_nested_lambda_targets_prefer_the_fixed_method_over_varargs() {
    let mut expression = String::from("s31");
    for i in (0..32).rev() {
        expression = format!("apply(s{i} -> {expression})");
    }
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <T> T apply(Function<String,T> f) { return f.apply("fixed"); }
    @SafeVarargs static <T> T apply(T... values) { throw new AssertionError(); }
    static <T> T id(T x) { return x; }
    public static void main(String[] args) {
        String result = id(EXPRESSION);
        System.out.println(result);
    }
}"#.replace("EXPRESSION", &expression);
    assert_eq!(compare_program("nested-fixed-varargs-lambda", &source), b"fixed\n");

    // The recursive sibling still needs the enclosing invocation's constraints.
    let guard = r#"class Guard {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <T> T id(T x) { return x; }
    static <T> T[] array(java.util.function.Function<String,T> f) { return null; }
    @SafeVarargs static <T> T array(T... xs) { return null; }
    @SafeVarargs static <T> String both(T t, T... xs) { return xs.getClass().getName(); }
    static String test() { return both(num(), array(s -> id(1)), new Object[0]); }
}
"#;
    assert!(compare_diagnostics("nested-recursive-varargs", &[("Guard.java", guard)], &[]).is_empty());
}

#[test]
fn fresh_varargs_array_uses_the_target_component_at_runtime() {
    let source = r#"package demo;
public class Main {
    static <X extends Comparable<X>> X value() { return null; }
    @SafeVarargs static <T extends Object & java.io.Serializable> T[] serial(T... xs) { return xs; }
    static <X extends Number & Comparable<X>> java.util.List<X> nums() { return null; }
    @SafeVarargs static <T> T[] limited(java.util.List<? super T> list, T... xs) { return xs; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <A> A[] array(A... values) { return values; }
    @SafeVarargs static <K,V extends K> K outer(V v, K... ks) { return v; }
    public static void main(String[] args) {
        Object[] objects = array(num());
        Number[] numbers = array(num());
        java.io.Serializable[] serializable = array(num());
        Integer[] integers = array(num());
        Object[] bounded = serial(value());
        Object[] constrained = limited(nums());
        Object nested = outer(array(num()), new Integer[2]);
        for (Object value : new Object[]{objects, numbers, serializable, integers, bounded, constrained, nested}) {
            System.out.println(value.getClass().getComponentType().getName());
        }
    }
}"#;
    let output = compare_program("fresh-varargs-array-target", source);
    assert_eq!(output, b"java.lang.Object\njava.lang.Number\njava.io.Serializable\njava.lang.Integer\njava.io.Serializable\njava.lang.Number\njava.lang.Object\n");
}

#[test]
fn boxed_recursive_factory_preserves_varargs_array_target() {
    let source = r#"package demo;
import java.util.List;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <A> List<A> box(A value) { return null; }
    static <A> A id(A value) { return value; }
    @SafeVarargs static <T> T[] array(List<? super T> list, T... xs) { return xs; }

    public static void main(String[] args) {
        String[] direct = array(box(num()));
        String[] nested = id(array(box(num()), null, null));
        Object[] concrete = array(box(1));
        for (Object[] a : new Object[][] { direct, nested, concrete }) {
            System.out.println(a.getClass().getComponentType().getName() + a.length);
        }
    }
}"#;
    let output = compare_program("boxed-recursive-array-target", source);
    assert_eq!(output, b"java.lang.String0\njava.lang.String2\njava.lang.Integer0\n");
}

#[test]
fn nested_identities_preserve_contravariant_factory_array_targets() {
    let source = r#"package demo;
import java.util.List;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <A> List<? super A> box(A value) { return null; }
    static <A> A id(A value) { return value; }
    @SafeVarargs static <T> T[] array(List<? super T> list, T... xs) { return xs; }
    public static void main(String[] args) {
        String[] words = id(id(array(box(num()))));
        Number[] numbers = id(id(id(array(box(num()), null, null))));
        Object[] concrete = array(box(1));
        System.out.println(words.getClass());
        System.out.println(numbers.getClass());
        System.out.println(concrete.getClass());
    }
}"#;
    let output = compare_program("nested-contravariant-factory", source);
    assert_eq!(output, b"class [Ljava.lang.String;\nclass [Ljava.lang.Number;\nclass [Ljava.lang.Object;\n");
}

#[test]
fn nested_wildcard_lifts_preserve_both_capture_bounds() {
    let source = r#"package demo;
import java.util.List;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <A> List<? super A> sink(A x) { return null; }
    static <A> List<? extends A> source(A x) { return null; }
    static <T> T id(T x) { return x; }
    @SafeVarargs static <T> T[] array(List<? super T> x, T... xs) { return xs; }
    public static void main(String[] args) {
        Number[] lower = STARTarray(sink(num()))END;
        Number[] upper = STARTarray(source(num()))END;
        System.out.println(lower.getClass());
        System.out.println(upper.getClass());
    }
}"#.replace("START", &"id(".repeat(16)).replace("END", &")".repeat(16));
    let output = compare_program("nested-wildcard-lifts", &source);
    assert_eq!(output, b"class [Ljava.lang.Number;\nclass [Ljava.lang.Number;\n");
}

#[test]
fn unrelated_arguments_do_not_hide_the_array_target_from_a_factory() {
    let source = r#"package demo;
import java.util.List;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <A> List<? super A> sink(A x) { return null; }
    static <T> T id(T x) { return x; }
    static <T,U> U second(T t, U u) { return u; }
    static <T> T first(T t, Object ignored) { return t; }
    @SafeVarargs static <T> T[] array(List<? super T> x, T... xs) { return xs; }
    public static void main(String[] args) {
        Number[] a = second(id(1), id(id(array(sink(num())))));
        String[] b = first(array(sink(num())), "ignored");
        System.out.println(a.getClass());
        System.out.println(b.getClass());
    }
}"#;
    let output = compare_program("unrelated-array-target", source);
    assert_eq!(output, b"class [Ljava.lang.Number;\nclass [Ljava.lang.String;\n");
}

#[test]
fn nested_generic_identities_still_invoke_each_method() {
    let source = r#"package demo;
import java.util.List;
public class Main {
    static int calls;
    static <T> T id(T x) { calls++; return x; }
    static <T> T checked(T x) throws java.io.IOException { calls++; return x; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <A> List<? super A> sink(A x) { return null; }
    @SafeVarargs static <T> T[] array(List<? super T> x, T... xs) { return xs; }
    public static void main(String[] args) throws java.io.IOException {
        String[] a = EXPRESSION;
        String s = id(id(checked("ok")));
        System.out.println(a.getClass());
        System.out.println(s + calls);
    }
}"#.replace("EXPRESSION", &format!("{}array(sink(num())){}", "id(".repeat(24), ")".repeat(24)));
    let output = compare_program("nested-generic-identities", &source);
    assert_eq!(output, b"class [Ljava.lang.String;\nok27\n");
}

#[test]
fn fixed_varargs_sibling_keeps_the_nested_arrays_own_component() {
    let source = r#"package demo;
public class Main {
    @SafeVarargs static <K,V extends K> K outer(V v, K... ks) { return v; }
    @SafeVarargs static <A> A[] array(A... a) { return a; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <A> A id(A a) { return a; }
    public static void main(String[] args) {
        Object a = outer(array(num()), new Integer[1][]);
        Object b = outer(id(array(num())), new Number[0][]);
        Object c = outer(array(1), new Number[0][]);
        Object d = outer(array(array(num())), new String[0][]);
        Object e = outer(array(num(), array(num())), new Number[0][]);
        System.out.println(a.getClass());
        System.out.println(b.getClass());
        System.out.println(c.getClass());
        System.out.println(d.getClass());
        System.out.println(e.getClass());
    }
}"#;
    let output = compare_program("fixed-varargs-sibling-array", source);
    assert_eq!(output, b"class [Ljava.lang.Object;\nclass [Ljava.lang.Object;\nclass [Ljava.lang.Integer;\nclass [[Ljava.lang.Object;\nclass [Ljava.lang.Object;\n");
}

#[test]
fn resolve_recursive_array_inputs_before_joining_their_parent_bounds() {
    let source = r#"package demo;
import java.util.function.Supplier;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X req(X x) { return x; }
    @SafeVarargs static <K,V extends K> K outer(V v, K... xs) { return v; }
    @SafeVarargs static <K,V extends K> V child(V v, K... xs) { return v; }
    @SafeVarargs static <A> A[] array(A... xs) { return xs; }
    @SafeVarargs static <A> A[] supply(Supplier<A> s, A... xs) { return xs; }
    @SafeVarargs static <A extends Number> A[] bounded(Supplier<A> s, A... xs) { return xs; }
    @SafeVarargs static <K,V extends K> K middle(V v, java.util.List<K> list, K... xs) { return v; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        Object a = outer(flag ? array(num()) : null, new String[1][]);
        Object b = outer(supply(() -> num()), new Integer[1][]);
        Object c = outer(flag ? supply(() -> req(null)) : null, new Number[0][]);
        Object[] d = child(flag ? array(num()) : null, new Number[1][]);
        Object e = middle(flag ? array(num()) : null, null, new Number[0][]);
        Object bounded = outer(bounded(() -> num()), new Integer[1][]);
        for (Object o : new Object[]{a, b, c, d, e}) System.out.println(o.getClass());
        System.out.println(bounded.getClass());
    }
}"#;
    let output = compare_program("recursive-array-parent-bounds", source);
    let mut expected = b"class [Ljava.lang.Object;\n".repeat(5);
    expected.extend_from_slice(b"class [Ljava.lang.Number;\n");
    assert_eq!(output, expected);
}

#[test]
fn forwarded_arrays_keep_their_component_before_parent_inference() {
    let source = r#"package demo;
public class Main {
    static <T> T id(T x) { return x; }
    static <A,B> B pass(A a, B b) { return b; }
    static <A> A join(A a, A b) { return a; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X req(X x) { return x; }
    @SafeVarargs static <K,V extends K> K outer(V v, K... xs) { return v; }
    @SafeVarargs static <A> A[] array(A... xs) { return xs; }
    @SafeVarargs static <A extends Number> A[] bounded(java.util.function.Supplier<A> s, A... xs) {
        return xs;
    }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        Object a = outer(flag ? id(array(num())) : null, new String[1][]);
        Object[] b = outer(flag ? pass(1, array(req(null))) : null, new Number[0][]);
        Object c = outer(flag ? join(array(num()), null) : null, new Number[0][]);
        Object d = outer(flag ? id(flag ? array(num()) : null) : null, new Number[0][]);
        Object e = outer(flag ? id(array(1)) : null, new Number[1][]);
        Object f = outer(id(flag ? bounded(() -> num()) : null), new Integer[1][]);
        Object g = outer(pass(1, flag ? bounded(() -> num()) : null), new Integer[1][]);
        for (Object o : new Object[]{a, b, c, d, e, f, g}) System.out.println(o.getClass());
    }
}"#;
    let output = compare_program("forwarded-array-component", source);
    let mut expected = b"class [Ljava.lang.Object;\n".repeat(4);
    expected.extend_from_slice(b"class [Ljava.lang.Integer;\n");
    expected.extend_from_slice(&b"class [Ljava.lang.Number;\n".repeat(2));
    assert_eq!(output, expected);
}

#[test]
fn forwarded_suppliers_still_check_nested_and_dependent_bounds() {
    let workspace = Workspace::new("forwarded-supplier-bounds");
    let file = workspace.0.join("Bad.java");
    for (declaration, call) in [
        ("<A extends Number> A[] make(Supplier<A> s, A... xs)",
         "Number[] x = id(make(() -> id(num())));"),
        ("<A extends java.io.Serializable, B extends A> A[] make(Supplier<B> s, A... xs)",
         "java.io.Serializable[] x = join(make(() -> num()), null);"),
        ("<A extends Comparable<?>> A[] make(Supplier<A[]> s, A... xs)",
         "Comparable<?>[] x = id(make(() -> arr()));"),
    ] {
        let source = format!(r#"import java.util.function.Supplier;
class Bad {{
    static <X extends Number & Comparable<X>> X num() {{ return null; }}
    static <X extends Number & Comparable<X>> X[] arr() {{ return null; }}
    static <T> T id(T x) {{ return x; }}
    static <T> T join(T a, T b) {{ return a; }}
    @SafeVarargs static {declaration} {{ return xs; }}
    void test() {{ {call} }}
}}"#);
        std::fs::write(&file, source).unwrap();
        for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
            for mut compiler in [common::jdk("javac"), ravac()] {
                let output = compiler.args(flags).arg(&file).output().unwrap();
                assert_eq!(output.status.code(), Some(1), "{call}: {output:?}");
            }
        }
    }
}

#[test]
fn bounded_array_supplier_keeps_the_declared_component_through_identity() {
    let source = r#"package demo;
import java.io.Serializable;
import java.util.function.Supplier;
public class Main {
    static <X extends Number & Comparable<X>> X[] arr() { return null; }
    static <X extends Number & Comparable<X>> X[][] matrix() { return null; }
    static <X extends CharSequence & Comparable<X>> X[] chars() { return null; }
    @SafeVarargs static <A extends Number> A[] numbers(Supplier<A[]> s, A... xs) { return xs; }
    @SafeVarargs static <A extends Serializable> A[] objects(Supplier<A[]> s, A... xs) { return xs; }
    @SafeVarargs static <A extends CharSequence> A[] text(Supplier<A[]> s, A... xs) { return xs; }
    @SafeVarargs static <A extends Number> A[] matrices(Supplier<A[][]> s, A... xs) { return xs; }
    static <T> T id(T x) { return x; }
    public static void main(String[] args) {
        Number[] a = id(numbers(() -> arr()));
        Serializable[] b = id(objects(() -> arr()));
        CharSequence[] c = id(text(() -> chars()));
        Number[] d = id(matrices(() -> matrix()));
        for (Object o : new Object[]{a, b, c, d}) System.out.println(o.getClass());
    }
}"#;
    let output = compare_program("bounded-array-supplier", source);
    assert_eq!(output, b"class [Ljava.lang.Number;\nclass [Ljava.io.Serializable;\nclass [Ljava.lang.CharSequence;\nclass [Ljava.lang.Number;\n");
}

#[test]
fn array_supplier_respects_inherited_generic_bounds() {
    let source = r#"import java.util.function.Supplier;
class Bad {
    interface I<T> {}
    interface Strings extends I<String> {}
    static <T> T id(T t) { return t; }
    @SafeVarargs static <A extends Strings> A[] make(Supplier<A[]> s, A... xs) { return xs; }
    static <X extends I<? super X>> X[] array() { return null; }
    Strings[] test() { return id(make(() -> array())); }
}"#;
    let workspace = Workspace::new("array-supplier-inherited-bound");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn wildcard_component_allows_independent_recursive_array_suppliers() {
    let source = r#"package demo;
import java.util.function.Supplier;
public class Main {
    interface I<T> {}
    static <X extends Comparable<X>> X[] array() { return null; }
    static <X extends Number & Comparable<X>> X[][] matrix() { return null; }
    @SafeVarargs static <A extends Comparable<?>> A[] same(Supplier<A[]> s, A... xs) { return xs; }
    @SafeVarargs static <A extends I<?>> A[] other(Supplier<A[][]> s, A... xs) { return xs; }
    static <T> T id(T x) { return x; }
    public static void main(String[] args) {
        Comparable<?>[] a = id(same(() -> array()));
        I<?>[] b = id(other(() -> matrix()));
        System.out.println(a.getClass());
        System.out.println(b.getClass());
    }
}"#;
    let output = compare_program("wildcard-array-supplier", source);
    assert_eq!(output, b"class [Ljava.lang.Comparable;\nclass [Ldemo.Main$I;\n");
}

#[test]
fn wildcard_array_targets_check_the_inferred_intersection_component() {
    let source = r#"class Bounds {
    static <X extends Number & Comparable<X>> X[] array() { return null; }
    static <X extends Number & Comparable<X>> X[][] matrix() { return null; }
    static <X extends Comparable<X>> X[] single() { return null; }
    Comparable<?>[] a = array();
    Comparable<?>[][] b = matrix();
    Comparable<?>[] c = single();
    Number[] d = array();
}"#;
    let raw = compare_diagnostics("wildcard-array-intersection", &[("Bounds.java", source)], &[]);
    assert_eq!(raw.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds").count(), 2);
    let workspace = Workspace::new("plain-wildcard-array-intersection");
    std::fs::write(workspace.0.join("Bounds.java"), source).unwrap();
    let plain = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Bounds.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(plain(ravac()), plain(common::jdk("javac")));
}

#[test]
fn wildcard_array_targets_check_lifted_factory_results() {
    let source = r#"import java.util.function.Supplier;
class Lifted {
    static <T> T make(Supplier<T> f) { return null; }
    static <T> T id(T t) { return t; }
    static <X extends Number & Comparable<X>> X[] array() { return null; }
    Comparable<?>[] a() { return make(() -> array()); }
    Comparable<?>[] b() { return id(array()); }
    Number[] c() { return make(() -> array()); }
}"#;
    let raw = compare_diagnostics("lifted-wildcard-array", &[("Lifted.java", source)], &[]);
    assert_eq!(raw.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds").count(), 2);
}

#[test]
fn parent_siblings_leave_recursive_array_results_independent() {
    let source = r#"package demo;
import java.util.function.Supplier;
public class Main {
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <A> A[] array(A... xs) { return xs; }
    @SafeVarargs static <A> A[] supply(Supplier<A> s, A... xs) { return xs; }
    static <T,U extends T> T join(U u, T t) { return u; }
    static <T,U extends T> U child(U u, T t) { return u; }
    static <T,U extends T> T both(U u, T t, U other) { return u; }
    static Object conditional(boolean flag) {
        return join(flag ? supply(() -> array(num())) : null, new Integer[0][]);
    }
    public static void main(String[] args) {
        Object a = join(array(num()), new Number[0]);
        Object b = child(array(num()), new Integer[0]);
        Object c = both(args.length == 0 ? array(num()) : null, new Integer[0], null);
        Object d = join(supply(() -> num()), new Integer[0]);
        Object e = join(array(1), new Number[0]);
        Number[] f = join(array(num()), new Number[0]);
        Number[] g = join(args != null ? array(task()) : null, new Number[0]);
        Object h = both(array(num()), new Number[0], new Integer[0]);
        Object[] i = join(supply(() -> array(num())), new Number[2][]);
        for (Object x : new Object[]{a, b, c, d, e, f, g, h, i}) System.out.println(x.getClass());
    }
}"#;
    let output = compare_program("independent-parent-sibling", source);
    let mut expected = b"class [Ljava.lang.Object;\n".repeat(4);
    expected.extend_from_slice(b"class [Ljava.lang.Integer;\n");
    expected.extend_from_slice(&b"class [Ljava.lang.Number;\n".repeat(2));
    expected.extend_from_slice(b"class [Ljava.lang.Object;\nclass [[Ljava.lang.Object;\n");
    assert_eq!(output, expected);
}

#[test]
fn nested_supplier_arrays_preserve_their_component_across_conditionals() {
    let source = r#"package demo;
import java.util.function.Supplier;
public class Main {
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <A> A[] array(A... xs) { return xs; }
    @SafeVarargs static <A> A[] supply(Supplier<A> s, A... xs) { return xs; }
    static <T,U extends T> T join(U u, T t) { return u; }
    static <T> T id(T t) { return t; }
    static Object[] first(boolean flag) {
        return join(flag ? supply(() -> array(task())) : null, new Integer[0][]);
    }
    static Object[] second(boolean flag) {
        return join(id(flag ? supply(() -> array(num())) : null), new Integer[0][]);
    }
    public static void main(String[] args) {
        Object[][] a = join(supply(() -> array(num())), new Number[0][]);
        Number[][] b = join(supply(() -> array(num())), new Number[0][]);
        Object[][] c = join(supply(() -> array(1)), new Number[0][]);
        for (Object x : new Object[]{first(true), second(true), a, b, c}) System.out.println(x.getClass());
    }
}"#;
    let output = compare_program("nested-supplier-arrays", source);
    let mut expected = b"class [[Ljava.lang.Object;\n".repeat(3);
    expected.extend_from_slice(b"class [[Ljava.lang.Number;\nclass [[Ljava.lang.Integer;\n");
    assert_eq!(output, expected);
}

#[test]
fn switch_arms_check_recursive_interface_bounds_before_overload_selection() {
    let source = r#"package demo;
public class Main {
    static <X extends Number & Comparable<X> & Runnable> X last() { return null; }
    static <T> T id(T x) { return x; }
    static String pick(Object x) { return "O"; }
    static String pick(Comparable<?> x) { return "S"; }
    static String test(boolean flag) {
        return pick(switch (flag ? 1 : 0) { case 0 -> null; default -> id(last()); });
    }
    static String nested(boolean flag) {
        return pick(switch (flag ? 1 : 0) { case 0 -> null; default -> flag ? id(last()) : null; });
    }
    static String outer(boolean flag) {
        return pick(flag ? switch (flag ? 1 : 0) { case 0 -> null; default -> id(last()); } : null);
    }
    public static void main(String[] args) {
        System.out.println(test(true) + test(false) + nested(true) + nested(false) + outer(true) + outer(false));
    }
}"#;
    assert_eq!(compare_program("switch-recursive-interface", source), b"OOOOOO\n");
}

#[test]
fn lifted_intersections_check_extends_wildcards_after_inference() {
    let source = r#"class Bounds {
    static <X extends Number & Runnable & Comparable<X>> X task() { return null; }
    static <T> T id(T x) { return x; }
    Comparable<? extends Runnable> a = id(task());
    Comparable<? extends Number> b = id(task());
    Comparable<? extends Runnable> c(boolean flag) { return flag ? id(task()) : null; }
}"#;
    let raw = compare_diagnostics("lifted-extends-intersection", &[("Bounds.java", source)], &[]);
    assert_eq!(raw.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds").count(), 3);
}

#[test]
fn recursive_wildcard_overloads_check_the_sibling_against_intersection_bounds() {
    let source = r#"package demo;
public class Main {
    static <X extends Number & Runnable & Comparable<X>> X task() { return null; }
    static <X extends Number & Comparable<? super X> & Runnable> X lower() { return null; }
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <T> T first(T a, T b) { return a; }
    static String pick(Comparable<? extends Number> x) { return "S"; }
    static String pick(Object x) { return "O"; }
    public static void main(String[] args) {
        System.out.println(pick(first(task(), 1)));
        System.out.println(pick(first(lower(), 1)));
        System.out.println(pick(first(number(), 1)));
    }
}"#;
    assert_eq!(compare_program("wildcard-sibling-intersection", source), b"O\nS\nS\n");
}

#[test]
fn explicit_function_arguments_preserve_nested_varargs_array_types() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <A> A[] arr(Function<String,A> f, A... xs) { return xs; }
    @SafeVarargs static <A> A[] only(Function<String,A> f, A... xs) { return xs; }
    @SafeVarargs static <X> X arr(X... xs) { return null; }
    @SafeVarargs static <V,T> String g(V v,T... xs) { return xs.getClass().getName(); }
    public static void main(String[] args) {
        System.out.println(g(num(), arr((String s) -> num()), null));
        System.out.println(g(num(), only((String s) -> num()), null));
        System.out.println(g(num(), arr((String s) -> 1), null));
    }
}"#;
    let output = compare_program("explicit-function-nested-varargs", source);
    assert_eq!(output, b"[[Ljava.lang.Object;\n[[Ljava.lang.Object;\n[[Ljava.lang.Integer;\n");
}

#[test]
fn bounded_callback_arrays_still_check_nested_poly_results() {
    let source = r#"import java.util.function.Function;
class Guard {
    static <A> A id(A t) { return t; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <A extends Number> A[] array(Function<String,A> f, A... xs) { return xs; }
    @SafeVarargs static <T> String g(T... xs) { return xs.getClass().getName(); }
    static String test() { return g(array((String s) -> id(num())), null); }
}"#;
    let w = Workspace::new("bounded-nested-array-callback");
    std::fs::write(w.0.join("Guard.java"), source).unwrap();
    let mut raw = ravac();
    raw.arg("-XDrawDiagnostics");
    for mut compiler in [common::jdk("javac"), ravac(), raw] {
        let output = compiler.current_dir(&w.0).arg("Guard.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn lifted_intersection_checks_the_parameterization_of_the_class_bound() {
    let source = r#"class Bounds {
    static class Base<T> {}
    static class Good extends Base<String> implements Comparable<Good> {
        public int compareTo(Good other) { return 0; }
    }
    static class Bad extends Base<Integer> implements Comparable<Bad> {
        public int compareTo(Bad other) { return 0; }
    }
    static <X extends Base<String> & Comparable<X>> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static String pick(Object x) { return "O"; }
    static String pick(Comparable<?> x) { return "S"; }
    Comparable<?> a = first(value(), (Good) null);
    Comparable<?> b = first(value(), (Bad) null);
    String c = pick(first(value(), (Good) null));
    String d = pick(first(value(), (Bad) null));
}"#;
    let raw = compare_diagnostics("lifted-class-parameterization", &[("Bounds.java", source)], &[]);
    assert_eq!(raw.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds").count(), 2);
}

#[test]
fn contravariant_callbacks_keep_the_rank_of_a_nested_array() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    @SafeVarargs static <A> A[] array(A... xs) { return xs; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <A> A[] make(Function<String, ? super A> f, A... xs) { return xs; }
    static <T> T id(T x) { return x; }
    static String fixed(Object[] x) { return x.getClass().getName(); }
    static String numbers(Number[] x) { return x.getClass().getName(); }
    public static void main(String[] args) {
        System.out.println(fixed(make((String s) -> array(num()))));
        System.out.println(numbers(id(make((String s) -> num()))));
    }
}"#;
    assert_eq!(compare_program("contravariant-array-rank", source),
        b"[[Ljava.lang.Object;\n[Ljava.lang.Number;\n");
}

#[test]
fn unresolved_callback_results_cannot_pass_an_object_array_as_a_number_array() {
    let source = r#"import java.util.function.Function;
class Invalid {
    @SafeVarargs static <A> A[] array(A... xs) { return xs; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <A> A[] make(Function<String, ? super A> f, A... xs) { return xs; }
    @SafeVarargs static <A extends Number> A[] bounded(Function<String, ? super A> f, A... xs) { return xs; }
    static void fixed(Number[] values) {}
    static void accept(Object[] values) {}
    /* declaration */
}"#;
    let w = Workspace::new("invalid-contravariant-array");
    for declaration in [
        "static void test() { fixed(make((String s) -> array(num()))); }",
        "static Number[] result = make((String s) -> array(num()));",
        "static void test() { accept(bounded((String s) -> array(num()))); }",
    ] {
        let code = source.replace("/* declaration */", declaration);
        std::fs::write(w.0.join("Invalid.java"), code).unwrap();
        let mut raw = ravac();
        raw.arg("-XDrawDiagnostics");
        for mut compiler in [common::jdk("javac"), ravac(), raw] {
            let output = compiler.current_dir(&w.0).arg("Invalid.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(!w.0.join("Invalid.class").exists());
        }
    }
}

#[test]
fn forwarded_array_callbacks_retain_their_bounds_during_inference() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    @SafeVarargs static <A extends Number> A[] bounded(Function<String,? super A> f, A... xs) { return xs; }
    @SafeVarargs static <A> A[][] matrix(Function<String,? super A> f, A[]... xs) { return xs; }
    @SafeVarargs static <A> A[] nested(Function<String,? super A[]> f, A... xs) { return xs; }
    @SafeVarargs static <A extends java.io.Serializable> A[] serialBound(Function<String,? super A> f, A... xs) { return xs; }
    @SafeVarargs static <A> A[] wrap(A... xs) { return xs; }
    static <T> T id(T x) { return x; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Number & Comparable<X>> X[] array() { return null; }
    static String serial(java.io.Serializable[] x) { return x.getClass().getName(); }
    static String numbers(Number[][] x) { return x.getClass().getName(); }
    static Number[][] fixed(Number[][] x) { return x; }
    static Number[][] conditional(boolean flag) {
        return fixed(flag ? matrix((String s) -> num()) : null);
    }
    public static void main(String[] args) {
        Object[] result = serialBound((String s) -> wrap(num()));
        System.out.println(result.getClass().getName());
        System.out.println(conditional(true).getClass().getName());
        System.out.println(serial(id(bounded((String s) -> num()))));
        System.out.println(numbers(id(matrix((String s) -> num()))));
        System.out.println(serial(id(nested((String s) -> array()))));
    }
}"#;
    let output = compare_program("forwarded-contravariant-array", source);
    let w = Workspace::new("forwarded-contravariant-array-raw");
    std::fs::write(w.0.join("Main.java"), source).unwrap();
    success(ravac().current_dir(&w.0).args(["-XDrawDiagnostics", "-d", ".", "Main.java"]));
    assert_eq!(execute(&w.0).stdout, output);
    assert_eq!(output, b"[[Ljava.lang.Object;\n[[Ljava.lang.Number;\n[Ljava.lang.Number;\n[[Ljava.lang.Number;\n[Ljava.io.Serializable;\n");
}

#[test]
fn arrays_of_intersections_check_secondary_bounds_at_runtime() {
    let source = r#"package demo;
public class Main<T extends Number & Runnable> {
    Runnable[] copy(T[] xs) { return xs; }
    Runnable[][] nested(T[][] xs) { return xs; }
    static void take(Runnable[] xs) {}
    void use(T[] xs) { take(xs); }
    static <X extends Number & Comparable<? super X>> X lower() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K k, V... vs) { return vs; }
    static <U> String pair(U a, U b) { return a.getClass().getName(); }
    public static void main(String[] args) {
        Main raw = new Main();
        try { raw.use(new Number[0]); }
        catch (ClassCastException ex) { System.out.println("use"); }
        System.out.println(pair(dep(lower()), new Runnable[0]));
        System.out.println(pair(args.length == 0 ? dep(lower()) : null, new Runnable[0]));
        try { System.out.println(raw.copy(new Number[0]).length); }
        catch (ClassCastException ex) { System.out.println("copy"); }
        try { System.out.println(raw.nested(new Number[0][]).length); }
        catch (ClassCastException ex) { System.out.println("nested"); }
    }
}"#;
    assert_eq!(compare_program("intersection-array-casts", source), b"use\n[Ljava.lang.Object;\n[Ljava.lang.Object;\ncopy\nnested\n");
}

#[test]
fn fixed_array_formal_reifies_the_dependent_varargs_component() {
    let source = r#"package demo;
public class Main {
    static <X extends Number & Comparable<? super X>> X lower() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K k, V... vs) { return vs; }
    static String fixed(Runnable[] xs) { return xs.getClass().getName(); }
    static String choose(int i) {
        return fixed(switch (i) { case 0 -> dep(lower()); default -> null; });
    }
    public static void main(String[] args) {
        System.out.println(fixed(dep(lower())));
        System.out.println(fixed(args.length == 0 ? dep(lower()) : null));
        System.out.println(choose(0));
    }
}"#;
    assert_eq!(compare_program("fixed-dependent-arrays", source), b"[Ljava.lang.Runnable;\n".repeat(3));
}

#[test]
fn nested_callback_inputs_do_not_fix_an_array_overload() {
    let source = r#"class Min {
    interface Self<S> {}
    interface Op<A,B> { B fn(A in); }
    static <X> X any() { return null; }
    static <X> X id(X a) { return a; }
    static <X extends Self<X>> X self() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <T,U extends T,V extends U,W> V one(T t, U u, Op<V,U> f) { f.fn(null); return null; }
    static String use(String[] x) { return "s"; }
    static String use(Double a) { return "d"; }
    static String test() { return use(id(one(val(), any(), x -> self()))); }
}"#;
    let w = Workspace::new("nested-callback-array-overload");
    std::fs::write(w.0.join("Min.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Min.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!w.0.join("Min.class").exists());
    }
}

#[test]
fn sibling_array_arguments_join_after_reifying_their_own_components() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.List;
class Main {
    @SafeVarargs static <K,V extends K> V[] dep(K k, V... vs) { return vs; }
    @SafeVarargs static <K,V extends K> V[] with(java.util.function.Supplier<K> k, V... vs) { return vs; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <K,V extends K> V[][] matrix(K k, V[]... rows) { return rows; }
    static <X extends Number & Comparable<X>> X value(Object arg) { return null; }
    static <T> String pair(T a, T b) { return b.getClass().getName(); }
    @SafeVarargs static <T> String gather(T... a) { return a.getClass().getName(); }
    static <T> String fixed(T x, T y, List<T> values) { return x.getClass().getName(); }
    public static void main(String[] args) {
        System.out.println(List.of(new Runnable[0], dep(1)).get(1).getClass().getName());
        System.out.println(Arrays.asList(dep(1), new Runnable[0]).get(0).getClass().getName());
        System.out.println(pair(new Runnable[0], args.length == 0 ? dep("text") : null));
        System.out.println(gather(dep(1), new Runnable[0]));
        System.out.println(pair(null, with(() -> num())));
        System.out.println(pair(new String[0], matrix(num())));
        System.out.println(pair(new String[0], matrix(value(null))));
        List<String[]> strings = null;
        System.out.println(fixed(dep(1), null, strings));
    }
}"#;
    let output = compare_program("sibling-array-components", source);
    assert_eq!(output, b"[Ljava.lang.Integer;\n[Ljava.lang.Integer;\n[Ljava.lang.String;\n[[Ljava.lang.Object;\n[Ljava.lang.Object;\n[[Ljava.lang.Object;\n[[Ljava.lang.Object;\n[Ljava.lang.String;\n");
}

#[test]
fn assignment_targets_reify_dependent_array_components_through_generic_calls() {
    let source = r#"package demo;
import java.util.*;
import java.io.Serializable;
import java.util.function.Supplier;
class Main {
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    @SafeVarargs static <T> T[] supply(Supplier<T> f, T... values) { return values; }
    static <X extends Comparable<X>> X req(X x) { return x; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <T> T[] ordinary(T... values) { return values; }
    static <T,U extends T> U child(U u, T t) { return u; }
    static <T> T id(T x) { return x; }
    public static void main(String[] args) {
        Number[][] nested = child(supply(() -> ordinary(num())), new Number[0][]);
        System.out.println(nested.getClass().getName());
        List<Serializable[]> list = List.of(dep(req(null)), new Integer[0]);
        System.out.println(list.get(0).getClass().getName());
        Runnable[] direct = dep(num());
        Runnable[] forwarded = id(dep(num()));
        Runnable[] callback = id(supply(() -> num()));
        Optional<Runnable[]> opt = Optional.of(dep(num()));
        Map<String,Runnable[]> map = Map.of("a", dep(num()));
        List<Runnable[]> branch = Collections.singletonList(args.length == 0 ? dep(num()) : null);
        for (Runnable[] xs : List.of(direct, forwarded, callback, opt.get(), map.get("a"), branch.get(0))) {
            System.out.println(xs.getClass().getName());
        }
    }
}"#;
    let expected = format!("[[Ljava.lang.Number;\n[Ljava.io.Serializable;\n{}", "[Ljava.lang.Runnable;\n".repeat(6));
    assert_eq!(compare_program("array-assignment-target", source), expected.as_bytes());
}

#[test]
fn array_target_only_fixes_the_corresponding_generic_result_argument() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static class Box<A,B> {
        final B value;
        Box(B x) { value = x; }
    }
    static <A,B> Box<A,B> pick(A a, B b, B c) { return new Box<A,B>(b); }
    static <A,B> Box<A,B> pick(A a, A b, Integer c) { return null; }
    public static void main(String[] args) {
        Box<Runnable[],?> box = pick(null, args.length == 0 ? dep(num()) : null, new Runnable[0]);
        System.out.println(box.value.getClass().getName());
    }
}"#;
    assert_eq!(compare_program("independent-array-result", source), b"[Ljava.lang.Object;\n");
}

#[test]
fn wildcard_lower_bounds_preserve_independent_varargs_components_in_either_order() {
    let source = r#"package demo;
import java.util.List;
import java.util.function.Supplier;
class Main {
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static <T> T first(T a, List<? extends T> others) { return a; }
    static <T> T last(Supplier<? extends T> fallback, T a) { return a; }
    static <T> T exact(List<T> others, T a) { return a; }
    public static void main(String[] args) {
        List<Runnable[]> tasks = List.of();
        Supplier<Runnable[]> fallback = () -> new Runnable[0];
        System.out.println(first(dep(1), tasks).getClass().getName());
        System.out.println(last(fallback, dep("text")).getClass().getName());
        List<String[]> strings = List.of();
        System.out.println(exact(strings, dep(1)).getClass().getName());
    }
}"#;
    let output = compare_program("array-wildcard-lower-bound", source);
    assert_eq!(output, b"[Ljava.lang.Integer;\n[Ljava.lang.String;\n[Ljava.lang.String;\n");
}

#[test]
fn wildcard_result_keeps_varargs_storage_wide_enough_for_fresh_arrays() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static class Box<A,B> {
        final Object[] values;
        Box(Object[] values) { this.values = values; }
    }
    @SafeVarargs static <A,B> Box<B,A> put(A a, B... bs) { return new Box<B,A>(bs); }
    public static void main(String[] args) {
        Box<?,Runnable[]> free = put(null, dep(num()), new Runnable[0]);
        Box<? super String[],?> lower = put(1, new Runnable[0], dep(num()));
        Box<? extends Object,?> upper = put(null, dep(num()), new Integer[0]);
        Box<? extends Runnable[],?> bounded = put(1, dep(num()), new Runnable[0]);
        System.out.println(bounded.values[0].getClass().getName());
        System.out.println(free.values.getClass().getName());
        System.out.println(lower.values[1].getClass().getName());
        System.out.println(upper.values[0].getClass().getName());
    }
}"#;
    let output = compare_program("wildcard-varargs-storage", source);
    assert_eq!(output, b"[Ljava.lang.Runnable;\n[[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n");
}

#[test]
fn dependent_varargs_follow_fixed_parent_array_bounds() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static class Box<A,B> {
        final Object value;
        Box(Object value) { this.value = value; }
    }
    @SafeVarargs static <A,B extends A> Box<B,A> put(A a, B... values) { return new Box<B,A>(values[0]); }
    static <A,B extends A> Box<A,B> pair(A a, B b) { return new Box<A,B>(b); }
    public static void main(String[] args) {
        Box<?,Runnable[]> fixed = put(null, dep(num()), new Runnable[0]);
        Box<Runnable[],?> right = pair(new Runnable[0], dep(num()));
        Box<?,?> free = put(null, dep(num()), new Runnable[0]);
        System.out.println(fixed.value.getClass().getName());
        System.out.println(right.value.getClass().getName());
        System.out.println(free.value.getClass().getName());
    }
}"#;
    let output = compare_program("dependent-varargs-parent", source);
    assert_eq!(output, b"[Ljava.lang.Runnable;\n[Ljava.lang.Runnable;\n[Ljava.lang.Object;\n");
}

#[test]
fn recursive_factory_with_null_input_keeps_the_forwarded_array_target() {
    let source = r#"package demo;
import java.io.Serializable;
import java.util.List;
class Main {
    static <A> List<? super A> box(A a) { return null; }
    @SafeVarargs static <T> T[] array(List<? super T> list, T... xs) { return xs; }
    static <X extends Comparable<X>> X req(X x) { return x; }
    static <X> X id(X x) { return x; }
    public static void main(String[] args) {
        Serializable[] a = id(array(box(req(null)), null, null));
        Serializable[] b = id(id(array(box(req(null)))));
        System.out.println(a.getClass().getName());
        System.out.println(b.getClass().getName());
    }
}"#;
    let output = compare_program("boxed-null-factory-array", source);
    assert_eq!(output, b"[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n");
}

#[test]
fn overload_selection_targets_boxed_array_factories() {
    let source = r#"package demo;
import java.io.Serializable;
import java.util.List;
class Main {
    static <A> List<? super A> box(A a) { return null; }
    @SafeVarargs static <T> T[] array(List<? super T> list, T... xs) { return xs; }
    static <X extends Comparable<X>> X req(X x) { return x; }
    static String over(Serializable[] a) { return "array " + a.getClass().getName(); }
    static String over(Object a) { return "object"; }
    public static void main(String[] args) {
        System.out.println(over(array(box(req(null)))));
    }
}"#;
    let output = compare_program("boxed-array-overload", source);
    assert_eq!(output, b"array [Ljava.io.Serializable;\n");
}

#[test]
fn inherited_result_projects_array_targets_in_supertype_order() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    interface View<A,B> { A get(); }
    static class Box<A,B> implements View<A,B> {
        final A value;
        Box(A value) { this.value = value; }
        public A get() { return value; }
    }
    static class Sub<A,B> extends Box<B,A> {
        Sub(B value) { super(value); }
    }
    static <A,B> Sub<A,B> put(A a, B b, B c) { return new Sub<A,B>(b); }
    static <A,B extends A> Sub<A,B> child(A a, B b, B c) { return new Sub<A,B>(b); }
    public static void main(String[] args) {
        Box<Runnable[],?> box = put(null, dep(num()), new Runnable[0]);
        View<Runnable[],?> view = put(null, dep(num()), new Runnable[0]);
        Box<Runnable[],?> dependent = child(null, dep(num()), new Runnable[0]);
        Box<?,Runnable[]> other = put(null, dep(num()), new Runnable[0]);
        System.out.println(box.value.getClass().getName());
        System.out.println(view.get().getClass().getName());
        System.out.println(dependent.value.getClass().getName());
        System.out.println(other.value.getClass().getName());
    }
}"#;
    let output = compare_program("inherited-array-target-order", source);
    let expected = format!("{}[Ljava.lang.Object;\n", "[Ljava.lang.Runnable;\n".repeat(3));
    assert_eq!(output, expected.as_bytes());
}

#[test]
fn covariant_array_bound_preserves_fresh_components_and_respects_exact_siblings() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) {
        return Arrays.copyOf(values, 1);
    }
    static <T> List<T> collect(T x, List<T> xs) { return Collections.singletonList(x); }
    static class Box<A> {
        final Object value;
        Box(A x) { value = x; }
    }
    static <X> X id(X x) { return x; }
    static <T> Box<T> put(T a, T b) { return new Box<T>(a); }
    public static void main(String[] args) {
        List<? extends Number[]> fresh = List.of(dep(num()), new Integer[0]);
        Number[] numbers = fresh.get(0);
        numbers[0] = 0.5;
        List<Integer[]> xs = null;
        List<? extends Number[]> exact = collect(dep(num()), xs);
        Box<? extends Runnable[]> branch = put(args.length == 0 ? dep(1) : null, null);
        Box<? extends Runnable[]> wrapped = put(id(args.length == 0 ? dep(1) : null), null);
        Box<? extends Runnable[]> inside = put(dep(args.length == 0 ? 1 : null), dep(1));
        System.out.println(numbers[0]);
        System.out.println(exact.get(0).getClass().getName());
        System.out.println(branch.value.getClass().getName());
        System.out.println(wrapped.value.getClass().getName());
        System.out.println(inside.value.getClass().getName());
    }
}"#;
    let output = compare_program("covariant-array-factory", source);
    let expected = format!("0.5\n{}", "[Ljava.lang.Integer;\n".repeat(4));
    assert_eq!(output, expected.as_bytes());
}

#[test]
fn lower_wildcard_preserves_the_parent_array_bound_for_fresh_factories() {
    let source = r#"package demo;
import java.util.Arrays;
class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) {
        return Arrays.copyOf(values, 1);
    }
    static class Box<A,B extends A> {
        final B value;
        Box(B value) { this.value = value; }
    }
    static <A,B extends A> Box<A,B> put(A a, B b) { return new Box<A,B>(b); }
    public static void main(String[] args) {
        Box<Number[],? super Integer[]> box = put(null, dep(num()));
        Number[] xs = box.value;
        xs[0] = 0.5;
        System.out.println(xs[0]);
    }
}"#;
    assert_eq!(compare_program("lower-wildcard-parent-array", source), b"0.5\n");
}

#[test]
fn wildcard_bounds_preserve_actual_varargs_elements_and_generic_siblings() {
    let source = r#"package demo;
import java.util.List;
class Main {
    static <T> T id(T x) { return x; }
    static <X extends Integer> X integer() { return null; }
    static <X extends Number> X numeric() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static class Duo<A,B> {
        final Object value;
        Duo(A value) { this.value = value; }
    }
    static <B,A extends B> Duo<A,B> reverse(A a, B b) { return new Duo<A,B>(a); }
    public static void main(String[] args) {
        List<? extends Object[]> elements = List.of(array(numeric()), new Number[0]);
        List<? extends Object[]> mixed = List.of(dep(num()), dep(numeric()));
        Duo<? super Number[],Object[]> lower = reverse(array(numeric()), null);
        List<? extends CharSequence[]> basic = List.of(dep(numeric()), new String[0]);
        List<? extends CharSequence[]> three = List.of(dep(numeric()), dep(num()), new String[0]);
        List<? extends CharSequence[]> reverse = List.of(dep(num()), dep(integer()), new String[0]);
        List<? extends CharSequence[]> wrapped = List.of(dep(num()), id(dep(num())), new String[0]);
        System.out.println(basic.get(0).length + three.get(0).length + reverse.get(0).length + wrapped.get(0).length);
        System.out.println(elements.get(0).getClass().getName());
        System.out.println(mixed.get(0).getClass().getName());
        System.out.println(mixed.get(1).getClass().getName());
        System.out.println(lower.value.getClass().getName());
    }
}"#;
    let output = compare_program("wildcard-array-elements", source);
    let expected = format!("0\n{}", "[Ljava.lang.Object;\n".repeat(4));
    assert_eq!(output, expected.as_bytes());
}

#[test]
fn fresh_varargs_arguments_satisfy_the_erased_invocation_descriptor() {
    let source = r#"package demo;
class Main {
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K k, V... values) { return values; }
    @SafeVarargs static <A extends Number> A[] numbers(A x, A... xs) { return xs; }
    static class Box<A> {
        final Object value;
        Box(Object value) { this.value = value; }
    }
    static <A> Box<A> first(A a, A b) { return new Box<A>(a); }
    public static void main(String[] args) {
        Box<? extends Runnable[]> box = first(numbers(task()), dep(1));
        System.out.println(box.value.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("fresh-varargs-descriptor", source),
        b"[Ljava.lang.Number;\n"
    );
}

#[test]
fn enclosing_assignment_fixes_the_array_returned_by_a_nested_supplier() {
    let source = r#"package demo;
import java.util.function.Supplier;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A> A[] array(A... values) { return values; }
    @SafeVarargs static <A> A[] make(Supplier<A> supplier, A... values) { return values; }
    static class Box<A,B> {
        final A value;
        Box(A value) { this.value = value; }
    }
    static <T,U extends T> Box<U,T> child(U value, T other) { return new Box<U,T>(value); }
    public static void main(String[] args) {
        Box<Number[][],?> box = child(make(() -> array(number())), new Number[0][]);
        System.out.println(box.value.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("nested-array-supplier", source),
        b"[[Ljava.lang.Number;\n"
    );
}

#[test]
fn assigned_supplier_array_target_respects_the_nested_factory_result() {
    let source = r#"package demo;
import java.util.Optional;
import java.util.function.Supplier;
class Main {
    static <X extends Number> X number() { return null; }
    static Number[] fixed(Number n) { return new Number[0]; }
    static <X extends Number> X[] numbers() { return null; }
    static <A> A id(A value) { return value; }
    @SafeVarargs static <A> A[] array(A... values) { return values; }
    @SafeVarargs static <A> A[] make(Supplier<A> supplier, A... values) { return values; }
    public static void main(String[] args) {
        Optional<Number[][]> box = Optional.of(make(() -> array(number())));
        Optional<Object[][]> fixed = Optional.of(make(() -> array(id(1))));
        Optional<Object[][]> nested = Optional.of(make(() -> id(numbers())));
        Optional<Object[][]> declared = Optional.of(make(() -> fixed(number())));
        System.out.println(box.get().getClass().getName());
        System.out.println(fixed.get().getClass().getName());
        System.out.println(nested.get().getClass().getName());
        System.out.println(declared.get().getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("supplier-array-factory-result", source),
        b"[[Ljava.lang.Number;\n[[Ljava.lang.Integer;\n[[Ljava.lang.Number;\n[[Ljava.lang.Number;\n"
    );
}

#[test]
fn fresh_sibling_keeps_the_bounded_varargs_descriptor_verifiable() {
    let source = r#"package demo;
class Main {
    static class Box<T> {
        final Object value;
        Box(Object value) { this.value = value; }
    }
    static <A> Box<A> pair(A a, A b) { return new Box<A>(b); }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    @SafeVarargs static <A extends Number> A[] numbers(A x, A... values) { return values; }
    static <X> X any() { return null; }
    static <X extends Number & Comparable<X>> X number() { return null; }
    public static void main(String[] args) {
        try {
            Box<? extends Runnable[]> box = pair(dep(number()), numbers(any()));
            System.out.println(box.value.getClass());
        } catch (ClassCastException expected) {
            System.out.println("cast");
        }
    }
}"#;
    assert_eq!(compare_program("bounded-sibling-descriptor", source), b"cast\n");
}

#[test]
fn array_element_operators_and_overloads_keep_joint_inference() {
    let source = r#"package demo;
import java.util.function.UnaryOperator;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static <A> void element(A[] a, UnaryOperator<? extends A> step) { System.out.println("element"); }
    static <A> void op(A a, UnaryOperator<? extends A> step) { System.out.println("value"); }
    static <A> void op(A[] a, UnaryOperator<? extends A[]> step) { System.out.println("array"); }
    public static void main(String[] args) {
        element(dep(number()), p -> new Runnable[0]);
        op(dep(number()), p -> new Runnable[0]);
    }
}"#;
    assert_eq!(compare_program("array-operator-overload", source), b"element\narray\n");
}

#[test]
fn a_callback_with_fixed_inputs_does_not_retype_an_independent_array() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <T> T id(T t) { return t; }
    static java.util.List<? extends Number> wild;
    static <A> void read(A value, Function<Object,A> fn) {
        System.out.println(value.getClass().getName());
    }
    static <X extends Number> X number() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static <A> void accept(A value, Function<Object,? extends A> fn) {
        System.out.println(value.getClass().getName());
    }
    public static void main(String[] args) {
        accept(dep(number()), p -> new Runnable[0]);
        accept(dep(number()), p -> new Integer[0]);
        accept(dep(1), p -> new Runnable[0]);
        accept(dep("x"), p -> new Integer[0]);
        read(dep(args.length == 1 ? wild : null), p -> null);
        read(dep(id(args.length == 1 ? wild : null)), p -> null);
    }
}"#;
    assert_eq!(
        compare_program("independent-callback-array", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Integer;\n[Ljava.lang.String;\n[Ljava.util.List;\n[Ljava.util.List;\n"
    );
}

#[test]
fn dependent_varargs_reify_the_array_target_for_a_fresh_scalar_key() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends Integer> X integer() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static class Box<A> {
        A first;
        A second;
        Box(A a, A b) { first = a; second = b; }
    }
    static <A> Box<A> pair(A a, A b) { return new Box<A>(a, b); }
    public static void main(String[] args) {
        Runnable[] tasks = dep(integer());
        Object[] objects = dep(integer());
        Box<? extends Runnable[]> box = pair(dep(integer()), dep(number()));
        System.out.println(tasks.getClass().getName());
        System.out.println(objects.getClass().getName());
        System.out.println(box.first.length + box.second.length);
    }
}"#;
    assert_eq!(
        compare_program("dependent-fresh-key", source),
        b"[Ljava.lang.Runnable;\n[Ljava.lang.Object;\n0\n"
    );
}

#[test]
fn object_array_wildcards_preserve_dependent_factories_in_both_orders() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.List;
class Main {
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    @SafeVarargs static <K extends Number,V extends K> V[] bound(K key, V... values) { return values; }
    static <X extends Integer> X integer() { return null; }
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    @SafeVarargs static <K extends Object & Runnable,V extends K> V[] tasks(K key, V... values) { return values; }
    public static void main(String[] args) {
        List<? extends Object[]> a = List.of(dep(1), new Runnable[0]);
        List<? extends Object[]> b = Arrays.asList(new Runnable[0], dep("s"));
        List<?> c = List.of(bound(integer()), new String[0]);
        List<? extends Object[]> d = List.of(tasks(task()), new Object[0][]);
        System.out.println(a.get(0).getClass().getName());
        System.out.println(b.get(1).getClass().getName());
        System.out.println(c.get(0).getClass().getName());
        System.out.println(d.get(0).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("object-array-wildcard-siblings", source),
        b"[Ljava.lang.Integer;\n[Ljava.lang.String;\n[Ljava.lang.Number;\n[Ljava.lang.Runnable;\n"
    );
}

#[test]
fn wildcard_array_sibling_preserves_empty_varargs_interface_bound() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.List;
class Main {
    static <X> X any() { return null; }
    @SafeVarargs static <A extends CharSequence> A[] texts(A a, A... xs) { return xs; }
    public static void main(String[] args) {
        List<?> a = List.of(texts(any()), new Runnable[0]);
        List<? extends Object[]> b = Arrays.asList(new Runnable[0], texts(any()));
        System.out.println(a.get(0).getClass().getName());
        System.out.println(b.get(1).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("wildcard-array-interface-bound", source),
        b"[Ljava.lang.CharSequence;\n[Ljava.lang.CharSequence;\n"
    );
}

#[test]
fn recursive_class_input_keeps_the_declared_varargs_array_at_wildcard_calls() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.List;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A extends CharSequence> A[] texts(A a, A... xs) { return xs; }
    public static void main(String[] args) {
        List<?> a = List.of(texts(number()), new Runnable[0]);
        List<? extends Object[]> b = Arrays.asList(new Runnable[0], texts(number()));
        System.out.println(a.get(0).getClass().getName());
        System.out.println(b.get(1).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("recursive-class-varargs-array", source),
        b"[Ljava.lang.CharSequence;\n[Ljava.lang.CharSequence;\n"
    );
}

#[test]
fn recursive_interface_input_keeps_the_declared_array_component_at_runtime() {
    let source = r#"package demo;
import java.io.Serializable;
import java.util.Arrays;
class Main {
    static <X extends Serializable & Comparable<X>> X item() { return null; }
    static <X extends Object & Serializable & Comparable<X>> X other() { return null; }
    @SafeVarargs static <A extends Comparable> A[] array(A key, A... values) { return values; }
    public static void main(String[] args) {
        Comparable[] a = array(item());
        Comparable[] b = array(other());
        System.out.println(Arrays.copyOf(a, 1).getClass().getName());
        System.out.println(Arrays.copyOf(b, 1).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("recursive-interfaces-array-copy", source),
        b"[Ljava.lang.Comparable;\n[Ljava.lang.Comparable;\n"
    );
}

#[test]
fn recursive_interface_inputs_keep_the_array_type_across_sibling_arguments() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.List;
class Main {
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    @SafeVarargs static <A extends Number> A[] numbers(A a, A... xs) { return xs; }
    public static void main(String[] args) {
        List<?> a = List.of(numbers(task()), new Runnable[0]);
        List<? extends Object[]> b = Arrays.asList(new Runnable[0], numbers(task()));
        System.out.println(a.get(0).getClass().getName());
        System.out.println(b.get(1).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("recursive-interface-varargs-siblings", source),
        b"[Ljava.lang.Number;\n[Ljava.lang.Number;\n"
    );
}

#[test]
fn lower_array_wildcard_does_not_cast_an_independent_argument_to_its_bound() {
    let source = r#"package demo;
class Main {
    record Box<A, B>(B value) {}
    static <A, B extends A> Box<A, B> put(A first, B second) { return new Box<>(second); }
    @SafeVarargs static <K, V extends K> V[] array(K key, V... values) { return values; }
    public static void main(String[] args) {
        Box<Object[], ? super Runnable[]> a = put(new String[0], array(1));
        Box<Object[], ? super Runnable[]> b = put(null, array("s"));
        System.out.println(a.value().getClass().getName());
        System.out.println(b.value().getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("lower-array-wildcard-argument", source),
        b"[Ljava.lang.Integer;\n[Ljava.lang.String;\n"
    );
}

#[test]
fn array_overload_remains_applicable_when_the_second_component_can_widen() {
    let source = r#"package demo;
class Main {
    record Box<A, B>(Object value) {}
    static <A, B extends A> Box<A, B> pick(A a, B b) { return new Box<>(b); }
    static <A, B extends A> Box<A[], B[]> pick(A[] a, B[] b) { return new Box<>(a); }
    static <A, B extends A> Box<A, B> last(A a, B b) { return new Box<>(a); }
    static <A, B extends A> Box<A[], B[]> last(A[] a, B[] b) { return new Box<>(b); }
    @SafeVarargs static <K, V extends K> V[] array(K key, V... values) { return values; }
    @SafeVarargs static <A> A[] wrap(A... values) { return values; }
    static <A, B extends A> String select(A[] a, B[] b) { return "array"; }
    static <A> String select(A a, A b) { return "scalar"; }
    public static void main(String[] args) {
        Box<Object[], ? super Number[]> box = pick(new String[0], array(1));
        System.out.println(box.value().getClass().getName());
        Box<Object[], ? extends Number[]> upper = pick(new String[0], array("s"));
        System.out.println(upper.value().getClass().getName());
        Box<? extends Object[], ? extends Number[]> result = last(new String[0], array(1));
        System.out.println(result.value().getClass().getName());
        Box<Object[], ? extends String[][]> nested = last(new String[0], array(new Object[0]));
        Box<? extends Number[], ? extends Comparable<?>[]> cross = last(new Integer[0], array("s"));
        System.out.println(nested.value().getClass().getName());
        System.out.println(cross.value().getClass().getName());
        Box<? extends Object[], ? extends Comparable<?>[][]> sameRank = last(new String[0][], array(new CharSequence[0]));
        System.out.println(sameRank.value().getClass().getName());
        System.out.println(select(wrap(1), array("s")));
    }
}"#;
    assert_eq!(
        compare_program("array-overload-component-widening", source),
        b"[Ljava.lang.String;\n[Ljava.lang.String;\n[Ljava.lang.Number;\n[[Ljava.lang.String;\n[Ljava.lang.Number;\n[[Ljava.lang.String;\nscalar\n"
    );
}

#[test]
fn sibling_intersection_does_not_narrow_an_independent_bounded_array() {
    let source = r#"package demo;
class Main {
    record Box<T>(Object first, Object second) {}
    static <T> Box<T> pair(T a, T b) { return new Box<>(a, b); }
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <K, V extends K> V[] array(K key, V... values) { return values; }
    @SafeVarargs static <A extends Number> A[] numbers(A key, A... values) { return values; }
    public static void main(String[] args) {
        Box<? extends Runnable[]> box = pair(array(1), numbers(number()));
        System.out.println(box.first().getClass().getName());
        System.out.println(box.second().getClass().getName());
        try {
            Box<? extends Runnable[]> other =
                    pair(args.length == 0 ? array(number()) : array(1), numbers(number()));
            System.out.println(other.second().getClass().getName());
        } catch (ClassCastException expected) {
            System.out.println("cast");
        }
    }
}"#;
    assert_eq!(
        compare_program("independent-bounded-array-intersection", source),
        b"[Ljava.lang.Integer;\n[Ljava.lang.Number;\ncast\n"
    );
}

#[test]
fn fresh_array_component_keeps_the_enclosing_class_bound_for_both_inputs() {
    let source = r#"package demo;
import java.io.Serializable;
class Main {
    record Box<T>(Object first, Object second) {}
    static <T> Box<T> pair(T a, T b) { return new Box<>(a, b); }
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends Comparable<X>> X value(X x) { return x; }
    @SafeVarargs static <K, V extends K> V[] array(K key, V... values) { return values; }
    @SafeVarargs static <A extends Runnable> A[] tasks(A key, A... values) { return values; }
    @SafeVarargs static <A extends Serializable> A[] items(A key, A... values) { return values; }
    public static void main(String[] args) {
        Box<? extends Number[]> a = pair(array("s"), tasks(number()));
        Box<? extends Number[]> b = pair(array("s"), items(value(null)));
        System.out.println(a.first().getClass().getName());
        System.out.println(a.second().getClass().getName());
        System.out.println(b.second().getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("fresh-component-pair", source),
        b"[Ljava.lang.Number;\n[Ljava.lang.Number;\n[Ljava.lang.Number;\n"
    );
}

#[test]
fn parameterized_array_component_keeps_the_recursive_input_constraints() {
    let source = r#"class Test {
    static class P<T> {}
    record Box<T>() {}
    static <T> Box<T> pair(T a, T b) { return null; }
    static <X extends P<String> & Comparable<X>> X value() { return null; }
    @SafeVarargs static <K, V extends K> V[] array(K key, V... values) { return values; }
    @SafeVarargs static <A extends Runnable> A[] tasks(A key, A... values) { return values; }
    Box<? extends P<?>[]> test() { return pair(array("s"), tasks(value())); }
}"#;
    let w = Workspace::new("parameterized-component-pair");
    let file = w.0.join("Test.java");
    std::fs::write(&file, source).unwrap();
    // The compilers report different incompatible bounds.
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("compiler.err.prob.found.req"));
    }
}

#[test]
fn concrete_array_sibling_does_not_determine_recursive_varargs_erasure() {
    let source = r#"package demo;
import java.io.Serializable;
class Main {
    interface Self extends Comparable<Self> {}
    record Box<T>(Object first, Object second) {}
    static <T> Box<T> pair(T a, T b) { return new Box<>(a, b); }
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends Comparable<X>> X value(X x) { return x; }
    @SafeVarargs static <A extends Serializable> A[] items(A key, A... values) { return values; }
    @SafeVarargs static <A extends Number> A[] numbers(A key, A... values) { return values; }
    static <X extends Comparable<? super X>> X lower(X x) { return x; }
    @SafeVarargs static <A extends Cloneable> A[] copies(A key, A... values) { return values; }
    public static void main(String[] args) {
        Box<?> a = pair(items(number()), new Runnable[0]);
        Box<? extends Object[]> b = pair(new Runnable[0], numbers(value(null)));
        Box<? extends Object[]> c = pair(new Self[0], copies(lower(null)));
        System.out.println(((Object[]) c.second()).length);
        System.out.println(a.first().getClass().getName());
        System.out.println(b.second().getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("recursive-array-sibling", source),
        b"0\n[Ljava.io.Serializable;\n[Ljava.lang.Number;\n"
    );
}

#[test]
fn recursive_element_bounds_do_not_require_a_cast_of_the_whole_array() {
    let source = r#"package demo;
class Main {
    interface I {}
    interface K extends I {}
    interface Raw extends Comparable {}
    record Box<T>(Object first, Object second) {}
    static <T> Box<T> pair(T a, T b) { return new Box<>(a, b); }
    @SafeVarargs static <T> Box<T> pack(T... xs) { return new Box<>(xs[0], xs[1]); }
    static <X extends Comparable<X>> X value(X x) { return x; }
    static <X extends Comparable<? super X>> X key(X x) { return x; }
    @SafeVarargs static <A extends Cloneable> A[] copies(A key, A... rest) { return rest; }
    static <X extends Comparable<? super X> & I> X lower(X x) { return x; }
    @SafeVarargs static <A extends CharSequence> A[] texts(A key, A... rest) { return rest; }
    @SafeVarargs static <A extends Raw> A[] items(A key, A... rest) { return rest; }
    public static void main(String[] args) {
        Box<?> c = pack(new Integer[0], copies(key(null)));
        System.out.println(c.second().getClass().getName());
        Box<?> a = pair(texts(value(null)), new Integer[0]);
        Box<? extends Object[]> b = pair(new K[0], items(lower(null)));
        System.out.println(a.first().getClass().getName());
        System.out.println(b.second().getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("recursive-array-join", source),
        b"[Ljava.lang.Cloneable;\n[Ljava.lang.CharSequence;\n[Ldemo.Main$Raw;\n"
    );
}

#[test]
fn wildcard_interface_array_join_uses_the_erased_factory_bound() {
    let source = r#"package demo;
import java.io.Serializable;
class Main {
    record Box<T>(Object first, Object second) {}
    static <T> Box<T> pair(T a, T b) { return new Box<>(a, b); }
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends Comparable<X>> X value(X x) { return x; }
    @SafeVarargs static <K, V extends K> V[] array(K key, V... rest) { return rest; }
    @SafeVarargs static <A extends Serializable> A[] items(A key, A... rest) { return rest; }
    @SafeVarargs static <A extends CharSequence> A[] texts(A key, A... rest) { return rest; }
    public static void main(String[] args) {
        Box<? extends Runnable[]> a = pair(array(1), items(number()));
        Box<? extends Runnable[]> b = pair(array("s"), texts(value(null)));
        System.out.println(a.first().getClass().getName());
        System.out.println(a.second().getClass().getName());
        System.out.println(b.second().getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("wildcard-interface-array-join", source),
        b"[Ljava.lang.Integer;\n[Ljava.io.Serializable;\n[Ljava.lang.CharSequence;\n"
    );
}

#[test]
fn expanded_varargs_keep_the_declared_array_type_for_fresh_inputs() {
    let source = r#"package demo;
import java.io.Serializable;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X> X any() { return null; }
    @SafeVarargs static <A extends Serializable> A[] make(A key, A... values) { return values; }
    static void store(Serializable[] values) {
        values[0] = "text";
        System.out.println(values.getClass().getName());
    }
    public static void main(String[] args) {
        Serializable[] a = make(number(), null, null);
        Serializable[] b = make(number(), null, any());
        Serializable[] c = make(number(), number());
        store(a);
        store(b);
        store(c);
        Integer[] fixed = make(1, 2, 3);
        System.out.println(fixed.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("expanded-fresh-varargs", source),
        b"[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n[Ljava.lang.Integer;\n"
    );
}

#[test]
fn recursive_varargs_element_uses_the_bound_of_the_returned_array() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    @SafeVarargs static <A extends Runnable> A[] tasks(A key, A... rest) { return rest; }
    public static void main(String[] args) {
        Runnable[] result = tasks(task(), number());
        result[0] = () -> System.out.println("run");
        result[0].run();
        System.out.println(result.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("recursive-varargs-element", source),
        b"run\n[Ljava.lang.Runnable;\n"
    );
}

#[test]
fn recursive_varargs_keep_inherited_parameterization_constraints() {
    let source = r#"class Test {
    interface Q<T> {}
    interface Strings extends Comparable<String> {}
    static <X extends Number & Q<X>> X number() { return null; }
    static <X extends Comparable<? super X>> X low(X x) { return x; }
    @SafeVarargs static <A extends Strings> A[] make(A key, A... values) { return values; }
    Strings[] test() { return make(low(null), number()); }
    static <X extends Q<String> & Comparable<X>> X text() { return null; }
    static <X extends Number & Comparable<X>> X other() { return null; }
    @SafeVarargs static <A extends Q<?>> A[] many(A key, A... rest) { return rest; }
    Q<?>[] wildcard() { return many(text(), other()); }
}"#;
    let w = Workspace::new("recursive-inherited-varargs");
    let file = w.0.join("Test.java");
    std::fs::write(&file, source).unwrap();
    // Both compilers reject the call but describe different conflicting bounds.
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr).matches("compiler.err.cant.apply.symbol").count(), 2);
    }
}

#[test]
fn array_implementing_the_component_bound_can_be_a_single_vararg() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A extends Cloneable> A[] make(A key, A... values) { return values; }
    public static void main(String[] args) {
        Cloneable[] one = make(number(), new Integer[0]);
        Cloneable[] fixed = make(number(), new Cloneable[2]);
        System.out.println(one.getClass().getName());
        System.out.println(one.length);
        System.out.println(one[0].getClass().getName());
        System.out.println(fixed.length);
    }
}"#;
    assert_eq!(
        compare_program("single-array-vararg", source),
        b"[Ljava.lang.Cloneable;\n1\n[Ljava.lang.Integer;\n2\n"
    );
}

#[test]
fn recursive_varargs_allow_matching_parameterized_component_bounds() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends List<String> & Comparable<X>> X list() { return null; }
    @SafeVarargs static <A extends List<String>> A[] make(A key, A... rest) { return rest; }
    public static void main(String[] args) {
        List<String>[] values = make(list(), number());
        values[0] = List.of("ok");
        System.out.println(values.getClass().getName());
        System.out.println(values[0].get(0));
    }
}"#;
    assert_eq!(
        compare_program("matching-recursive-list", source),
        b"[Ljava.util.List;\nok\n"
    );
}

#[test]
fn returning_one_of_two_arrays_does_not_narrow_its_runtime_component() {
    let source = r#"package demo;
import java.util.Arrays;
class Main {
    static <T> T first(T a, T b) { return a; }
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A extends Number> A[] make(A key, A... rest) { return rest; }
    @SafeVarargs static <A> A[] plain(A key, A... rest) { return rest; }
    public static void main(String[] args) {
        Number[] result = first(make(number()), new Integer[0]);
        Number[] copy = Arrays.copyOf(result, 1);
        copy[0] = 1.5;
        System.out.println(copy.getClass().getName());
        System.out.println(copy[0]);
        Object[] objects = first(plain(number()), new Integer[0]);
        System.out.println(objects.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("returned-array-pair", source),
        b"[Ljava.lang.Number;\n1.5\n[Ljava.lang.Object;\n"
    );
}

#[test]
fn independent_recursive_inputs_keep_the_object_array_target() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<? super X>> X lower() { return null; }
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <T> T[] make(T key, T... rest) { return rest; }
    public static void main(String[] args) {
        Object[] result = make(lower(), number());
        result[0] = new Object();
        System.out.println(result.getClass().getName());
        Object[] mixed = make(lower(), null, number());
        mixed[0] = new Object();
        System.out.println(mixed.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("recursive-object-array", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n"
    );
}

#[test]
fn incompatible_scalar_does_not_narrow_a_recursive_varargs_array() {
    let source = r#"package demo;
class Main {
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A> A[] make(A key, A... rest) { return rest; }
    public static void main(String[] args) {
        Object[] boxed = make(task(), 1);
        boxed[0] = new Object();
        Object[] reference = make(number(), "text");
        reference[0] = new Object();
        Object[] compatible = make(number(), 1);
        System.out.println(boxed.getClass().getName());
        System.out.println(reference.getClass().getName());
        System.out.println(compatible.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("recursive-scalar-array", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Integer;\n"
    );
}

#[test]
fn returned_array_preserves_a_reifiable_wildcard_bound() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.ArrayList;
import java.util.List;
class Main {
    static <T> T first(T a, T b) { return a; }
    static <X extends Comparable<X>> X rec() { return null; }
    @SafeVarargs static <A extends Comparable<?>> A[] make(A key, A... rest) { return rest; }
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A extends List<?>> A[] lists(A key, A... rest) { return rest; }
    interface Q<T> {}
    interface S extends Q<String> {}
    static class B implements Q<Integer> {}
    static <X extends S & Comparable<X>> X sub() { return null; }
    @SafeVarargs static <A extends Q<?>> A[] values(A key, A... rest) { return rest; }
    public static void main(String[] args) {
        Comparable<?>[] result = first(make(rec()), new Integer[0]);
        Comparable<?>[] copy = Arrays.copyOf(result, 1);
        copy[0] = "text";
        System.out.println(copy.getClass().getName());
        List<?>[] lists = first(lists(number()), new ArrayList[0]);
        Arrays.copyOf(lists, 1)[0] = new ArrayList<>();
        System.out.println(lists.getClass().getName());
        Q<?>[] values = first(values(sub()), new B[0]);
        Arrays.copyOf(values, 1)[0] = new B();
        System.out.println(values.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("wildcard-array-pair", source),
        b"[Ljava.lang.Comparable;\n[Ljava.util.List;\n[Ldemo.Main$Q;\n"
    );
}

#[test]
fn covariant_list_keeps_the_recursive_varargs_component() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.List;
class Main {
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    static <X extends Comparable<X>> X req(X x) { return x; }
    static void write(Comparable<?>[] row) {
        row[0] = "ok";
        System.out.println(row.getClass().getName());
    }
    public static void main(String[] args) {
        List<? extends Comparable<?>[]> a = Arrays.asList(array(req(null)), new Integer[0]);
        List<? extends Comparable<?>[]> b = List.of(new Integer[0], array(req(null)));
        write(a.get(0));
        write(b.get(1));
    }
}"#;
    assert_eq!(
        compare_program("covariant-list-array", source),
        b"[Ljava.lang.Comparable;\n[Ljava.lang.Comparable;\n"
    );
}

#[test]
fn dependent_array_uses_the_list_bound_before_joining_a_narrower_sibling() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.List;
class Main {
    @SafeVarargs static <K, V extends K> V[] values(K key, V... xs) { return xs; }
    static <T> T any() { return null; }
    static void write(Number[] row) {
        Number[] copy = Arrays.copyOf(row, 1);
        copy[0] = 1.5;
        System.out.println(copy[0]);
    }
    public static void main(String[] args) {
        List<? extends Number[]> a = Arrays.asList(values(new Object()), new Integer[0]);
        List<? extends Number[]> b = List.of(new Integer[0], values(any()));
        List<? extends Number[]> c = List.of(values(1.5), new Integer[0]);
        List<? extends Object[]> d = List.of(new Integer[0], values(null));
        Object[] objects = Arrays.copyOf(d.get(1), 1);
        objects[0] = "text";
        List<? extends Object[]> e = Arrays.asList(new Runnable[0], values(args.length == 0 ? null : 1));
        System.out.println(e.get(1).getClass().getName());
        write(a.get(0));
        write(b.get(1));
        System.out.println(c.get(0).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("dependent-array-sibling", source),
        b"[Ljava.lang.Integer;\n1.5\n1.5\n[Ljava.lang.Double;\n"
    );
}

#[test]
fn fresh_number_input_does_not_require_a_number_array() {
    let source = r#"package demo;
import java.util.Arrays;
class Main {
    static <T extends Number> T number() { return null; }
    static <T extends Number> T pass(T t) { return t; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    @SafeVarargs static <T> T[] pack(T key, T... xs) { return xs; }
    static void write(Object[] result) {
        result[0] = new Object();
        System.out.println(result.getClass().getName());
    }
    public static void main(String[] args) {
        Object[] a = array(number());
        Object[] b = array(number(), "text");
        Object[] c = Arrays.asList(array(number()), new Integer[0]).get(0);
        Object[] d = pack(number(), "text");
        Object[] reference = array(number(), new String[0]);
        Object[] e = array(pass(1));
        Object[] f = array((Number) null);
        write(a);
        write(b);
        write(c);
        write(d);
        reference[0] = new Object();
        System.out.println(e.getClass().getName());
        System.out.println(f.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("fresh-number-array", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Integer;\n[Ljava.lang.Number;\n"
    );
}

#[test]
fn lifted_number_factory_is_a_varargs_element_in_a_nested_call() {
    let source = r#"package demo;
import java.util.List;
class Main {
    static class Value {}
    static <X extends Value> X value() { return null; }
    static <T> T[] typed(Class<T> type, T[] array) { return array; }
    static <X extends Number> X number() { return null; }
    static <X extends Number, Y extends X> Y child() { return null; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    static <T> T[] get(List<T> list, T[] array) { return array; }
    static <T> T[] fixed(T[] array) { return array; }
    static Object list() { return get(List.of(1), array(number())); }
    public static void main(String[] args) {
        System.out.println(list().getClass().getName());
        Object accepted = get(List.<Cloneable>of(), array(number()));
        System.out.println(accepted.getClass().getName());
        Object typed = typed(java.io.Serializable.class, array(value()));
        System.out.println(typed.getClass().getName());
        Object indirect = fixed(array(child()));
        ((Object[]) indirect)[0] = "ok";
        System.out.println(indirect.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("lifted-number-element", source),
        b"[Ljava.lang.Integer;\n[Ljava.lang.Cloneable;\n[Ljava.io.Serializable;\n[Ljava.lang.Object;\n"
    );
}

#[test]
fn unrelated_type_arguments_do_not_narrow_nested_varargs_arrays() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.Supplier;
class Main {
    static <X extends Number> X number() { return null; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    static <T,U> List<T> pair(Class<U> type, T a, T b) { return Arrays.asList(a, b); }
    static <T> T apply(Supplier<T> fn) { return fn.get(); }
    public static void main(String[] args) {
        List<? extends Object[]> a = pair(String.class, array(number()), new Number[0]);
        List<? extends Object[]> b = apply(() -> List.of(array(number()), new Number[0]));
        for (Object[] row : List.of(a.get(0), b.get(0))) {
            row[0] = "ok";
            System.out.println(row.getClass().getName());
        }
    }
}"#;
    assert_eq!(
        compare_program("unrelated-array-bound", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n"
    );
}

#[test]
fn caller_variable_and_bounded_factory_resolve_before_varargs_allocation() {
    let source = r#"package demo;
import java.util.List;
class Main {
    static <T extends Number> T number() { return null; }
    static <T extends Integer> T integer() { return null; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    @SafeVarargs static <T> Object loose(T... xs) { return xs; }
    @SafeVarargs static <T> Object typed(Class<T> c, T... xs) { return xs; }
    static <T> Object mix(T a, T b) { return "fixed"; }
    @SafeVarargs static <T> T[] mix(T... xs) { return xs; }
    static <A> void test(A a, List<A> list) {
        Object x = array(number(), a);
        Object y = array(list.get(0), number());
        System.out.println(x.getClass().getName());
        System.out.println(y.getClass().getName());
        System.out.println(mix(number(), a));
    }
    static <A extends Number> void bounded(A a) {
        Object[] x = (Object[]) loose(integer(), a);
        x[0] = "ok";
        System.out.println(x.getClass().getName());
        System.out.println(typed(Number.class, integer(), a).getClass().getName());
    }
    public static void main(String[] args) {
        test("x", List.of("y"));
        bounded(1);
    }
}"#;
    assert_eq!(
        compare_program("caller-and-factory", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\nfixed\n[Ljava.lang.Object;\n[Ljava.lang.Number;\n"
    );
}

#[test]
fn wildcard_list_and_exact_list_reify_different_varargs_components() {
    let source = r#"package demo;
import java.util.Arrays;
import java.util.List;
class Main {
    static Object[] last;
    static <T> T id(T value) { return value; }
    static <T extends Integer> T integer() { return null; }
    @SafeVarargs static <T> List<T> collect(T... xs) {
        last = xs;
        return Arrays.asList(xs);
    }
    static <A extends Number> void test(A value) {
        List<?> any = collect(integer(), value);
        last[0] = "ok";
        System.out.println(any);
        List<Number> exact = collect(integer(), value);
        System.out.println(last.getClass().getName());
        List<Object> objects = Arrays.asList(integer(), value);
        objects.set(0, "ok");
        System.out.println(objects);
        var local = Arrays.asList(integer(), value);
        local.set(0, "ok");
        System.out.println(local);
        List<? extends Number> nested = id(Arrays.asList(integer(), value));
        System.out.println(nested.get(1));
    }
    public static void main(String[] args) { test(42); }
}"#;
    assert_eq!(
        compare_program("factory-list-components", source),
        b"[ok, 42]\n[Ljava.lang.Number;\n[ok, 42]\n[ok, 42]\n42\n"
    );
}

#[test]
fn independent_keys_do_not_constrain_the_repeated_element_type() {
    let source = r#"package demo;
class Main {
    static <X extends Integer> X integer() { return null; }
    @SafeVarargs static <K,T> T[] keyed(K key, T... values) { return values; }
    @SafeVarargs static <T> T[] head(String key, T first, T... values) { return values; }
    @SafeVarargs static <T,K extends T> Object linked(K key, T... values) { return values; }
    @SafeVarargs static <T> Object mixed(T key, String label, T... values) { return values; }
    static <A extends Number> void test(A value) {
        Object a = keyed("k", integer(), value);
        Object b = head("k", value, integer());
        Object c = linked(1, integer(), value);
        Object d = mixed(1, "k", integer(), value);
        ((Object[]) a)[0] = "ok";
        ((Object[]) b)[0] = "ok";
        System.out.println(a.getClass().getName());
        System.out.println(b.getClass().getName());
        System.out.println(c.getClass().getName());
        System.out.println(d.getClass().getName());
    }
    public static void main(String[] args) { test(1); }
}"#;
    assert_eq!(
        compare_program("independent-varargs-keys", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Number;\n[Ljava.lang.Number;\n"
    );
}

#[test]
fn nullable_caller_variables_keep_their_type_in_varargs_calls() {
    let source = r#"package demo;
class Main {
    static <X extends Integer> X integer() { return null; }
    static <X extends Number> X number() { return null; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    static <A extends Number> void test(A value, boolean flag) {
        Object a = array(integer(), flag ? null : value);
        Object b = array(flag ? value : null, integer());
        Object c = array(number(), flag ? null : value);
        Object d = array(integer(), switch (flag ? 1 : 0) {
            case 1 -> value;
            default -> null;
        });
        System.out.println(a.getClass().getName());
        System.out.println(b.getClass().getName());
        System.out.println(c.getClass().getName());
        System.out.println(d.getClass().getName());
        ((Object[]) a)[0] = "ok";
        ((Object[]) d)[0] = "ok";
    }
    public static void main(String[] args) { test(1, false); }
}"#;
    assert_eq!(
        compare_program("varargs-branches-caller", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Number;\n[Ljava.lang.Object;\n"
    );
}

#[test]
fn varargs_inference_respects_locals_shadowing_a_generic_field() {
    let source = r#"package demo;
class Main<A> {
    A value;
    static <T extends Integer> T integer() { return null; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    Object local(int i) {
        return array(integer(), switch (i) {
            case 1 -> { Integer value = 1; yield value; }
            default -> null;
        });
    }
    Object pattern(Object x) {
        return array(integer(), x instanceof Integer value ? value : null);
    }
    public static void main(String[] args) {
        Main<String> m = new Main<>();
        System.out.println(m.local(1).getClass().getName());
        System.out.println(m.pattern(1).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("varargs-shadow-caller", source),
        b"[Ljava.lang.Integer;\n[Ljava.lang.Integer;\n"
    );
}

#[test]
fn a_nullable_caller_variable_preserves_the_bounded_varargs_overload() {
    let source = r#"package demo;
class Main {
    static <T extends Integer> T integer() { return null; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    @SafeVarargs static <T extends Number> T[] array(T... xs) { return xs; }
    static <A extends Number> Object call(A value) {
        return array(integer(), value == null ? null : value);
    }
    public static void main(String[] args) {
        System.out.println(call(1).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("varargs-over-caller", source),
        b"[Ljava.lang.Number;\n"
    );
}

#[test]
fn nullable_varargs_preserve_the_declared_bound_under_a_wider_array_target() {
    let source = r#"package demo;
import java.io.Serializable;
class Main {
    static <T extends Integer> T integer() { return null; }
    @SafeVarargs static <T extends Serializable> T[] array(T... xs) { return xs; }
    static <A extends Number> Object loose(A value) {
        return array(integer(), value == null ? null : value);
    }
    static <A extends Number> Object[] wide(A value) {
        return array(integer(), value == null ? null : value);
    }
    static <A extends Number> Number[] narrow(A value) {
        return array(integer(), value == null ? null : value);
    }
    @SafeVarargs static <T extends Comparable> T[] comparable(T... xs) { return xs; }
    static <A extends Number & Comparable<Integer>> Serializable[] cross(A value) {
        return comparable(integer(), value == null ? null : value);
    }
    public static void main(String[] args) {
        Object[] a = (Object[]) loose(1);
        Object[] b = wide(1);
        Object[] c = cross(1);
        a[0] = b[0] = c[0] = "ok";
        System.out.println(c.getClass().getName());
        System.out.println(a.getClass().getName());
        System.out.println(b.getClass().getName());
        System.out.println(narrow(1).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("nullable-serializable-array", source),
        b"[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n[Ljava.lang.Number;\n"
    );
}

#[test]
fn intersecting_array_bounds_keep_a_component_that_survives_the_return_cast() {
    // javac 21 and 25 allocate Alpha[] and fail the cast to Zed[].
    let source = r#"package demo;
class Main {
    interface Alpha {}
    interface Zed {}
    static class Base implements Alpha, Zed {}
    static class Child extends Base {}
    static <X extends Child> X make() { return null; }
    @SafeVarargs static <T extends Alpha> T[] array(T... xs) { return xs; }
    static <X extends Base> Zed[] test(X x) { return array(make(), x); }
    public static void main(String[] args) {
        System.out.println(test(new Base()).length);
    }
}"#;
    let w = Workspace::new("intersecting-array-return");
    std::fs::write(w.0.join("Main.java"), source).unwrap();
    success(ravac().current_dir(&w.0).args(["-d", ".", "Main.java"]));
    assert_eq!(execute(&w.0).stdout, b"2\n");
}

#[test]
fn concrete_siblings_roll_back_an_incompatible_factory_bound() {
    let source = r#"package demo;
class Main {
    static <T extends String> T text() { return null; }
    static <T extends Number & Runnable> T task() { return null; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    static <A extends Number & Comparable<A>> Object mixed(A a) {
        return array(text(), a, 1, task());
    }
    static <A extends Number & Comparable<A>> Comparable<?>[] targeted(A a) {
        return array(text(), a, 1);
    }
    static <A extends Number & Comparable<A>> void test(A a) {
        Object triple = array(text(), a, 1);
        Object twice = array(text(), a, 1, text());
        Object branch = array(text(), a, 1, a == null ? null : a);
        for (Object row : new Object[] {triple, twice, branch, mixed(a)}) {
            ((Object[]) row)[0] = new Object();
            System.out.println(row.getClass().getName());
        }
        System.out.println(targeted(a).getClass().getName());
    }
    public static void main(String[] args) { test(1); }
}"#;
    assert_eq!(
        compare_program("factory-siblings-mixed", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Comparable;\n"
    );
}

#[test]
fn a_conflicting_factory_retries_fixed_arity_before_varargs() {
    let source = r#"package demo;
class Main {
    static <T> T[] pick(T a, T b, T c, T d) { return null; }
    @SafeVarargs static <T> T[] pick(T... xs) { return xs; }
    static <T> T[] equal(T a, T b, T c) { return null; }
    @SafeVarargs static <T> T[] equal(T a, T b, T... xs) { return xs; }
    static <T extends String> T text() { return null; }
    static <A extends Number & Comparable<A>> boolean call(A value) {
        return pick(text(), value, 1, text()) == null && equal(text(), value, 1) == null;
    }
    public static void main(String[] args) { System.out.println(call(1)); }
}"#;
    assert_eq!(
        compare_program("factory-siblings-fixed", source),
        b"true\n"
    );
}

#[test]
fn overload_inference_preserves_the_interface_bound_of_a_nested_factory() {
    let source = r#"package demo;
class Main {
    static class A {}
    static <T extends A> T make() { return null; }
    static <T> T[] choose(T a, T b, T c) { System.out.println("object"); return null; }
    static <T extends java.io.Serializable> T[] choose(T a, T b, T c) {
        System.out.println("serializable");
        return null;
    }
    static <X extends Number & Comparable<X>> Object test(X x) {
        var a = choose(make(), x, 1);
        Object b = choose(make(), x, 1);
        choose(make(), x, 1);
        return (Object[]) choose(make(), x, 1);
    }
    public static void main(String[] args) { test(1); }
}"#;
    assert_eq!(
        compare_program("factory-interface-overloads", source),
        b"serializable\nserializable\nserializable\nserializable\n"
    );
}

#[test]
fn overloaded_varargs_array_uses_the_applicable_interface_erasure() {
    let source = r#"package demo;
class Main {
    static <T extends java.util.ArrayList> T task() { return null; }
    @SafeVarargs static <T> T[] pick(T... ts) { return ts; }
    @SafeVarargs static <T extends Comparable<?>> T[] pick(T... ts) { return ts; }
    static <X extends Number & Comparable<X>> Comparable<?>[] test(X x) {
        return pick(task(), x, 1);
    }
    public static void main(String[] args) {
        Comparable<?>[] data = test(1);
        data[0] = (Comparable<String>) (value -> 0);
        System.out.println(data.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("factory-interface-erasure", source),
        b"[Ljava.lang.Comparable;\n"
    );
}

#[test]
fn fixed_arity_competes_with_varargs_only_for_possible_array_arguments() {
    let source = r#"package demo;
class Main {
    static <T> T[] pick(T a, T b, T c) { return null; }
    @SafeVarargs static <T> T[] pick(T a, T b, T... xs) { return xs; }
    static <T extends String> T text() { return null; }
    static <A extends Number & Comparable<A>> void test(A a) {
        int n = 1;
        Object[] array = new Object[0];
        Object first = pick(text(), a, n);
        System.out.println(first == null);
        Object second = pick(text(), a, Integer.valueOf(n));
        System.out.println(second == null);
        System.out.println(pick(text(), a, array) == array);
    }
    public static void main(String[] args) { test(1); }
}"#;
    assert_eq!(
        compare_program("factory-overload-last-argument", source),
        b"true\ntrue\ntrue\n"
    );
}

#[test]
fn null_array_arguments_keep_the_more_specific_fixed_arity_candidate() {
    let source = r#"package demo;
class Main {
    static <T> T id(T t) { return t; }
    static <T extends String> T text() { return null; }
    static <T> T[] pick(T a, T b, T c) { throw new AssertionError(); }
    @SafeVarargs static <T> T[] pick(T a, T b, T... xs) { return xs; }
    static <T> T[] other(T a, T b, T c, T d) { throw new AssertionError(); }
    @SafeVarargs static <T> T[] other(T a, T b, T c, T... xs) { return xs; }
    static <A extends Number & Comparable<A>> Object poly(A a) {
        return pick(text(), a, id(null));
    }
    static <A extends Number & Comparable<A>> Object plain(A a) {
        return other(text(), a, 1, null);
    }
    public static void main(String[] args) {
        System.out.println(poly(1) == null);
        System.out.println(plain(1) == null);
    }
}"#;
    assert_eq!(
        compare_program("factory-null-array-overload", source),
        b"true\ntrue\n"
    );
}

#[test]
fn an_unrelated_reference_overload_still_makes_a_null_argument_ambiguous() {
    let workspace = Workspace::new("factory-null-array-ambiguous");
    let source = workspace.0.join("Test.java");
    std::fs::write(&source, r#"class Test {
    static <T extends String> T text() { return null; }
    static <T, U extends Comparable<U>> T[] pick(T a, T b, T c, U d) { return null; }
    @SafeVarargs static <T> T[] pick(T a, T b, T c, T... xs) { return xs; }
    static <A extends Number & Comparable<A>> Object test(A a) {
        return pick(text(), a, 1, null);
    }
}
"#).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&source).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn covariant_prefix_keeps_distinct_lower_bounds_in_varargs_inference() {
    let source = r#"package demo;
import java.util.List;
class Main {
    static class Strings<X> extends java.util.ArrayList<String> {}
    static <T extends String> T text() { return null; }
    static <T extends Integer> T number() { return null; }
    @SafeVarargs static <T> T[] array(List<? extends T> prefix, T... values) { return values; }
    static <A extends Number & Comparable<A>> void test(A value) {
        List<A> repeated = List.of(value);
        List<Integer> integers = List.of(1);
        Strings<A> strings = new Strings<>();
        List<? extends A> wildcard = repeated;
        List raw = repeated;
        Object first = array(repeated, number(), value);
        Object second = array(integers, number(), value);
        Object third = array(strings, number(), value);
        Object fourth = array(wildcard, number(), value);
        Object fifth = array(integers, text(), value);
        Object sixth = array(raw, number(), value);
        ((Object[]) first)[0] = "text";
        ((Object[]) sixth)[0] = "text";
        for (Object row : new Object[] {first, second, third, fourth, fifth, sixth}) {
            System.out.println(row.getClass().getName());
        }
    }
    public static void main(String[] args) { test(1); }
}"#;
    assert_eq!(
        compare_program("factory-covariant-prefix", source),
        b"[Ljava.lang.Object;\n[Ljava.lang.Number;\n[Ljava.io.Serializable;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n"
    );
}

#[test]
fn factory_array_results_inherit_branch_and_callback_targets() {
    let source = r#"package demo;
import java.util.function.*;
class Main {
    static <X extends Number> X number() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T id(T t) { return t; }
    static <T> T apply(Supplier<T> s) { return s.get(); }
    static <T> T map(Function<Integer, T> f) { return f.apply(1); }
    static <T> T one(Supplier<T> s, T other) { return s.get(); }
    static Object test() { return apply(() -> array(number())); }
    static Number[] numbers() { return apply(() -> array(number())); }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        Object branch = id(flag ? array(number()) : new Number[0]);
        Object block = apply(() -> {
            if (flag) return array(number());
            return new Number[0];
        });
        Object primitive = id(flag ? array(number()) : new int[0]);
        Object sibling = one(() -> array(number()), new Number[0]);
        for (Object row : new Object[] {test(), branch, block, sibling, primitive}) {
            ((Object[]) row)[0] = "text";
            System.out.println(row.getClass().getName());
        }
        Number[] data = id(flag ? array(number()) : new Integer[0]);
        data[0] = 1.5;
        Comparable<?>[] mapped = map((Integer x) -> array(number()));
        mapped[0] = (Comparable<String>) s -> 0;
        Comparable<Integer>[] typed = map((Integer x) -> array(number()));
        typed[0] = 1;
        System.out.println(typed.getClass().getName());
        System.out.println(numbers().getClass().getName());
        System.out.println(data.getClass().getName());
        System.out.println(mapped.getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("factory-array-result-targets", source),
        concat!(
            "[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n",
            "[Ljava.lang.Object;\n[Ljava.lang.Comparable;\n",
            "[Ljava.lang.Number;\n[Ljava.lang.Number;\n[Ljava.lang.Comparable;\n",
        ).as_bytes()
    );
}

#[test]
fn invariant_list_fixes_the_intersection_component_of_a_varargs_array() {
    let source = r#"package demo;
import java.util.List;
class Main {
    static class A {}
    static <X extends A> X value() { return null; }
    static <X extends Number> X number() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] copy(List<T> list, T[] values) {
        values[0] = list.get(0);
        return values;
    }
    public static void main(String[] args) {
        var mixed = List.of("text", 1);
        Object first = copy(mixed, array(value()));
        Object second = copy(mixed, array(number()));
        for (Object row : new Object[] {first, second}) {
            System.out.println(row.getClass().getName());
            System.out.println(((Object[]) row)[0]);
        }
    }
}"#;
    assert_eq!(
        compare_program("factory-array-intersection", source),
        b"[Ljava.io.Serializable;\ntext\n[Ljava.io.Serializable;\ntext\n"
    );
}

#[test]
fn array_siblings_constrain_the_component_of_a_nested_factory() {
    let source = r#"package demo;
import java.util.List;
class Main {
    static class A {}
    static <X extends A> X value() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] pair(T[] first, T[] second) { return first; }
    static <T> T[] three(T[] first, T[] second, T[] third) { return first; }
    static <T> T[] id(T[] values) { return values; }
    static <T> T[] fixed(List<T> list, T[] values) { return values; }
    public static void main(String[] args) {
        String[] strings = new String[0];
        Integer[] integers = new Integer[0];
        Object a = pair(array(value()), args.length == 0 ? strings : integers);
        Object b = three(array(value()), strings, integers);
        var mixed = List.of("text", 1);
        Object c = fixed(mixed, id(array(value())));
        for (Object row : new Object[] {a, b, c}) {
            ((Object[]) row)[0] = "text";
            System.out.println(row.getClass().getName());
        }
    }
}"#;
    assert_eq!(
        compare_program("factory-array-sibling-intersection", source),
        b"[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n"
    );
}

#[test]
fn array_siblings_can_be_poly_expressions_themselves() {
    let source = r#"package demo;
class Main {
    static class Base {}
    static class Child extends Base {}
    static <X extends Base> X value() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] replace(T[] source, T[] dest) {
        dest[0] = source[0];
        return dest;
    }
    static <T> T[] middle(T[] first, T[] dest, T[] last) {
        dest[0] = first[0];
        dest[0] = last[0];
        return dest;
    }
    public static void main(String[] args) {
        Object a = replace(args.length == 0 ? array(new Base()) : array(new Child()), array(value()));
        Object b = middle(array(new Base()), array(value()), array(new Child()));
        Object c = middle(array(value()), array(value()), array(new Child()));
        for (Object row : new Object[] {a, b, c}) {
            System.out.println(row.getClass().getName());
        }
    }
}"#;
    assert_eq!(
        compare_program("poly-array-siblings", source),
        b"[Ldemo.Main$Base;\n[Ldemo.Main$Base;\n[Ldemo.Main$Child;\n"
    );
}

#[test]
fn interface_bounded_varargs_reify_the_shared_component_before_array_stores() {
    let source = r#"package demo;
import java.io.Serializable;
class Main {
    static class Base {}
    static class Parent extends Base implements Serializable {}
    static final class Item extends Parent implements Cloneable {}
    static <X extends Item> X item() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    @SafeVarargs static <T extends Serializable> T[] serial(T... values) { return values; }
    @SafeVarargs static <T extends Cloneable> T[] cloneable(T... values) { return values; }
    static <T> T[] replace(T[] first, T[] other) {
        first[0] = other[0];
        return first;
    }
    public static void main(String[] args) {
        Object a = replace(serial(item()), array(new Base()));
        Object b = replace(cloneable(item()), array(new Base()));
        Object c = replace(array(item()), array(new Base()));
        Object d = replace(serial(item()), array(new Parent()));
        Object e = replace(serial(item()), array((Object) new Parent()));
        Object[] f = serial(item());
        f[0] = "text";
        for (Object row : new Object[] {a, b, c, d, e, f}) {
            System.out.println(row.getClass().getName());
        }
    }
}"#;
    assert_eq!(
        compare_program("factory-interface-array-stores", source),
        concat!(
            "[Ldemo.Main$Base;\n[Ldemo.Main$Base;\n[Ldemo.Main$Base;\n",
            "[Ldemo.Main$Parent;\n[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n"
        ).as_bytes()
    );
}

#[test]
fn callback_result_keeps_parent_bound_before_input_target() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <T, U extends T, V extends U> V apply(T t, U u, Function<? super V, ? extends U> fn) {
        System.out.println(fn.apply(null));
        return null;
    }
    static <V extends U, U extends T, T> V reverse(T t, U u, Function<V, U> fn) {
        System.out.println(fn.apply(null));
        return null;
    }
    static String pick(Object value) { return "object"; }
    static String pick(CharSequence value) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(apply(1, null, x -> 2)));
        System.out.println(pick(reverse(1, null, x -> 3)));
    }
}"#;
    assert_eq!(compare_program("callback-parent-bound", source), b"2\nspecific\n3\nspecific\n");
}

#[test]
fn expanded_varargs_competitor_preserves_fixed_callback_bounds() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <X> X any() { return null; }
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X extends Comparable<X>, Y extends X> X value() { return null; }
    @SafeVarargs static <X> X first(X... values) { return values[0]; }
    @SafeVarargs static <X extends Comparable<? super X>> X apply(X... xs) {
        throw new AssertionError();
    }
    static <T, U extends T, V extends U, W> V apply(T t, U u, Function<? super V, ? extends U> fn) {
        fn.apply(null);
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    public static void main(String[] args) {
        System.out.println(pick(switch (args.length) {
            case 0 -> apply(job(), any(), x -> {
                if (args.length == 0) return first(value());
                return null;
            });
            default -> null;
        }));
    }
}"#;
    assert_eq!(compare_program("fixed-callback-over-varargs", source), b"object\n");
}

#[test]
fn bounded_factory_does_not_fix_the_supertype_of_a_dependent_result() {
    let source = r#"package demo;
class Main {
    static <X extends Number> X number() { return null; }
    static <V extends U,T,U extends T> V one(T t) { return null; }
    static <T,U extends T,V extends U> V pair(T t, T other) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "string"; }
    public static void main(String[] args) {
        System.out.println(pick(one(number())));
        System.out.println(pick(pair(number(), 1)));
    }
}"#;
    assert_eq!(compare_program("bounded-factory-overload", source), b"string\nobject\n");
}

#[test]
fn recursive_factory_input_allows_a_wider_parent_in_both_declaration_orders() {
    let source = r#"package demo;
class Main {
    static <X extends Enum<X>> X value() { return null; }
    static <T,V extends T> V forward(T t) { return null; }
    static <V extends T,T> V reverse(T t) { return null; }
    static <V extends T,T> V shared(T t, T other) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "string"; }
    public static void main(String[] args) {
        System.out.println(pick(forward(value())));
        System.out.println(pick(reverse(value())));
        System.out.println(pick(shared(value(), 1)));
    }
}"#;
    let output = compare_program("recursive-factory-wider-parent", source);
    assert_eq!(output, b"string\nstring\nstring\n");
}

#[test]
fn a_second_argument_with_a_nested_parent_bound_still_compiles_in_diagnostic_mode() {
    let source = r#"class Main {
    static <X extends Enum<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <V extends T,T> V one(T t, java.util.List<T> list) { return null; }
    static void pick(Object x) {}
    static void pick(String x) {}
    void test() { pick(one(value(), id(null))); }
}"#;
    let diagnostics = compare_diagnostics(
        "recursive-factory-shared-list",
        &[("Main.java", source)],
        &[],
    );
    assert!(diagnostics.is_empty(), "{diagnostics}");
}

#[test]
fn recursive_input_constrains_an_overload_even_without_a_lambda() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Enum<X>> X value() { return null; }
    static <X extends Comparable<? super X>> X seeded(X seed) { return null; }
    static <T,U extends T,V extends U> V pair(T t, T u) { return null; }
    static <R> R empty(Object o) { return null; }
    static <T,U extends T,V extends U> V one(T t, Function<U,V> f) { return null; }
    static <V extends U,U extends T,T> V reverse(T t) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "runnable"; }
    static String text(Object x) { return "object"; }
    static String text(String x) { return "string"; }
    public static void main(String[] args) {
        System.out.println(pick(one(value(), empty(value()))));
        System.out.println(text(one(value(), empty(value()))));
        System.out.println(text(one(value(), null)));
        System.out.println(pick(reverse(value())));
        System.out.println(pick(pair(seeded(1), null)));
        System.out.println(pick(pair(seeded(null), 1)));
    }
}"#;
    let output = compare_program("recursive-overload-without-lambda", source);
    assert_eq!(output, b"object\nobject\nobject\nrunnable\nrunnable\nrunnable\n");
    let diagnostics = compare_diagnostics(
        "recursive-overload-without-lambda-diagnostics",
        &[("Main.java", source)],
        &[],
    );
    assert!(diagnostics.is_empty(), "{diagnostics}");
}

#[test]
fn recursive_callback_inputs_preserve_the_object_overload() {
    let source = r#"package demo;
import java.util.ArrayList;
import java.util.function.Function;
class Main {
    interface Self<T> {}
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends ArrayList<X>> X list() { return null; }
    static <X extends Comparable<? super X>> X up() { return null; }
    static <X extends Self<? super X>> X self() { return null; }
    static <X extends Comparable<X>, Y extends X> X value() { return null; }
    @SafeVarargs static <X extends Comparable<X>> X var(X... args) { return null; }
    static <T, U extends T, V extends U, W> V one(T t, U u, Function<V, U> f) {
        f.apply(null);
        return null;
    }
    static <T, U extends T, V extends U, W, Z> V two(T t, T other, Function<V, U> f) {
        f.apply(null);
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    static String array(Object x) { return "object"; }
    static String array(Object[] x) { return "array"; }
    public static void main(String[] args) {
        System.out.println(pick(one(list(), any(), x -> id(up()))));
        System.out.println(pick(two(self(), any(), x -> args.length == 0 ? id(value()) : null)));
        System.out.println(array(one(self(), any(), x -> id(var()))));
    }
}"#;
    assert_eq!(compare_program("recursive-callback-overload", source), b"object\nobject\nobject\n");
}

#[test]
fn null_sibling_leaves_recursive_callback_factories_independent() {
    let source = r#"package demo;
import java.util.ArrayList;
import java.util.function.Function;
class Main {
    interface Self<T> {}
    static <X extends ArrayList<X>> X list() { return null; }
    static <X extends Comparable<? super X>> X up() { return null; }
    static <X extends Self<? super X>> X self() { return null; }
    static <X extends Comparable<X>, Y extends X> X value() { return null; }
    static <T, U extends T, V extends U, W> V one(T t, U u, Function<V, U> f) {
        f.apply(null);
        return null;
    }
    static <T, U extends T, V extends U, W, Z> V two(T t, T other, Function<V, U> f) {
        f.apply(null);
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "integer"; }
    public static void main(String[] args) {
        System.out.println(pick(one(list(), null, x -> up())));
        System.out.println(pick(two(self(), null, x -> args.length == 0 ? value() : null)));
    }
}"#;
    assert_eq!(compare_program("recursive-callback-null", source), b"object\nobject\n");
}

#[test]
fn nested_lambda_with_fixed_parameter_contributes_before_result_instantiation() {
    compare_program(
        "fixed-parameter-lambda-inference",
        r#"package demo;
import java.util.function.Function;
class Main {
    static <T> T choose(T a, T b) { return b; }
    static <T> T output(Function<String, T> f) { return f.apply("ready"); }
    static void number(Number value) { System.out.println(value); }
    public static void main(String[] args) {
        number(choose(4L, choose(1, output(s -> 5L))));
        Object result = choose(4L, choose(1, output(s -> s)));
        System.out.println(result);
    }
}"#,
    );
}

#[test]
fn lifted_conditional_and_lambda_results_preserve_earlier_varargs_constraints() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <T> T choose(T a, T b) { return b; }
    static <T> T output(Function<String, T> f) { return f.apply("ready"); }
    static <T> T[] pack(T... args) { return args; }
    static <T> String show(T... args) {
        return args.getClass().getComponentType().getName();
    }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(show(choose(flag ? 1 : "a", output(s -> new Object())), 1));
        System.out.println(show(pack(output(s -> s.length()), choose(flag ? 1 : "a", output(s -> new Object())))));
    }
}"#;
    assert_eq!(compare_program("lifted-lambda-varargs", source), b"java.lang.Object\njava.lang.Object\n");
}

#[test]
fn switch_callback_uses_the_same_inferred_target_for_diagnostics_and_codegen() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <T> T output(Function<String, T> f) { return f.apply("ok"); }
    static <T> T last(T... xs) { return xs[xs.length - 1]; }
    static String pick(Number n) { return n == null ? "null" : n.getClass().getSimpleName(); }
    static String pick(Object o) { return "object"; }
    public static void main(String[] args) {
        for (int i = 0; i < 2; i++) {
            System.out.println(pick(last(4L, switch (i) {
                case 0 -> output(s -> (short) 1);
                default -> (Integer) null;
            })));
        }
    }
}"#;
    assert_eq!(compare_program("switch-callback-target", source), b"Short\nnull\n");
}

#[test]
fn nested_lambda_failure_does_not_reopen_generic_overload_selection() {
    let source = r#"import java.util.function.Function;
class Bad {
    static <T> T choose(T a, T b) { return b; }
    static <T> T output(Function<String, T> f) { return f.apply("ok"); }
    static <T> void pick(T x) {}
    static <T extends Number> void pick(T x) {}
    void test(boolean flag) { pick(choose(4L, flag ? output(s -> s) : 1)); }
}"#;
    let workspace = Workspace::new("nested-lambda-generic-overload");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn selected_callback_bounds_are_enforced_in_both_diagnostic_modes() {
    let source = r#"import java.util.function.Function;
class Bad {
    static <T> T output(Function<String, T> f) { return f.apply("ok"); }
    static <T> String pick(T value) { return "object"; }
    static <T extends CharSequence> String pick(T value) { return "text"; }
    String test() { return pick(output(s -> 1)); }
}"#;
    let workspace = Workspace::new("selected-callback-diagnostics");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn an_implicit_lambda_failure_cannot_reopen_the_object_overload() {
    let source = r#"import java.util.function.BiFunction;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, BiFunction<U,V,V> f) { return null; }
    static void pick(Object x) {}
    static void pick(CharSequence x) {}
    void test(boolean flag) { pick(call(value(), (x,y) -> BODY)); }
}"#;
    let workspace = Workspace::new("implicit-lambda-overload-failure");
    let file = workspace.0.join("Main.java");
    for (body, status) in [
        ("flag ? null : id(x)", 1),
        ("switch (1) { default -> id(1); }", 1),
        ("flag ? null : id(y)", 0),
    ] {
        std::fs::write(&file, source.replace("BODY", body)).unwrap();
        for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
            for mut compiler in [common::jdk("javac"), ravac()] {
                let output = compiler.args(flags).arg(&file).output().unwrap();
                assert_eq!(output.status.code(), Some(status), "{body} {flags:?}: {output:?}");
                if status != 0 {
                    let message = String::from_utf8_lossy(&output.stderr);
                    assert!(message.contains("Main.java:"), "{message}");
                    assert!(!message.contains("#fresh"), "{message}");
                }
            }
        }
    }
}

#[test]
fn an_independent_result_variable_can_still_make_the_narrower_overload_inapplicable() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, BiFunction<V,U,V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String test(boolean flag) { return pick(call(value(), (x,y) -> flag ? null : id(low(x)))); }
    public static void main(String[] args) { System.out.println(test(true)); }
}"#;
    assert_eq!(compare_program("linked-callback-poly-result", source), b"object\n");
}

#[test]
fn a_block_forwarding_the_result_parameter_can_select_the_object_overload() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <T,U extends T,V extends U> V call(T t, BiFunction<V,U,V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> { return x; })));
    }
}"#;
    assert_eq!(compare_program("linked-callback-block", source), b"object\n");
}

#[test]
fn recursive_lambda_inputs_keep_their_distinct_return_constraints_in_both_modes() {
    let source = r#"import java.util.function.BiFunction;
class Test {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <T,U extends T,V extends U> V call(T t, BiFunction<U,V,V> f) { return null; }
    static void pick(Object x) {}
    static void pick(Number x) {}
    void test() { pick(call(value(), (x,y) -> BODY)); }
}"#;
    let workspace = Workspace::new("recursive-lambda-return-constraints");
    let file = workspace.0.join("Test.java");
    for (body, status) in [("x", 1), ("new Object()", 1), ("new StringBuilder(x.toString())", 1), ("y", 0)] {
        std::fs::write(&file, source.replace("BODY", body)).unwrap();
        for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
            for mut compiler in [common::jdk("javac"), ravac()] {
                let output = compiler.args(flags).arg(&file).output().unwrap();
                assert_eq!(output.status.code(), Some(status), "{body} {flags:?}: {output:?}");
            }
        }
    }
}

#[test]
fn recursive_input_cannot_hide_a_callback_failure_in_plain_mode() {
    let source = r#"import java.util.function.Function;
class Bad {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <T,U extends T,V extends U> V one(T t, Function<U,V> f) { return null; }
    static void pick(Runnable x) {}
    static void pick(Object x) {}
    void test() { pick(one(value(), x -> new Object())); }
}"#;
    let workspace = Workspace::new("recursive-callback-diagnostics");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn forwarded_lambda_results_keep_the_recursive_overload_applicable() {
    let source = r#"package demo;
import java.util.function.Function;
import java.util.function.Supplier;
class Main {
    static <T> T from(Supplier<T> f) { return f.get(); }
    static <T> T choose(T a, T b) { return b; }
    static <T> T id(T x) { return x; }
    static <U,T> T map(U u, Function<U,T> f) { return f.apply(u); }
    static <T> String pick(T x) { return "object"; }
    static <T extends Comparable<? super T>> String pick(T x) { return "comparable"; }
    public static void main(String[] args) {
        System.out.println(pick(id(map(1, s -> s.hashCode()))));
        System.out.println(pick(map(1, s -> s.hashCode())));
        System.out.println(pick(from(() -> map(1, s -> s.hashCode()))));
        System.out.println(pick(choose(map(1, x -> 1), map(1, x -> 1))));
    }
}"#;
    assert_eq!(
        compare_program("recursive-overload-lambda", source),
        b"comparable\ncomparable\ncomparable\nobject\n",
    );
}

#[test]
fn recursive_result_bounds_still_constrain_the_enclosing_invocation() {
    let source = r#"import java.util.function.Function;
class Bad {
    static <T> T output(Function<String, T> f) { return f.apply("ok"); }
    static <T extends Comparable<? super T>> T comp(T value) { return value; }
    static <T> T id(T x) { return x; }
    static <T> String pick(T x) { return "object"; }
    static <T extends Comparable<T>> String pick(T x) { return "cmp"; }
    Object test() { return pick(id(comp(id(output(s -> 1))))); }
}"#;
    let workspace = Workspace::new("nested-recursive-result");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.args(flags).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn implicit_lambda_results_preserve_recursive_bounds_with_a_class_constraint() {
    let source = r#"package demo;
import java.util.ArrayList;
import java.util.Collection;
import java.util.function.Function;
import java.util.function.Supplier;
class Main {
    static <T> T from(Supplier<T> s) { return s.get(); }
    static <T> T elem(Collection<? extends T> values) { return null; }
    static <T> T empty() { return null; }
    static <T> T id(T x) { return x; }
    static <U,T> T map(U u, Function<U,T> f) { return f.apply(u); }
    static <T> String pick(T x) { return "object"; }
    static <T extends Number & Comparable<? super T>> String pick(T x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(map(1, s -> s)));
        System.out.println(pick(map(map(1, x -> x),s -> s)));
        System.out.println(pick(id(map(1, s -> s))));
        System.out.println(pick(args.length == 0 ? map(1, s -> s) : null));
        System.out.println(pick(elem(new ArrayList<>())));
        System.out.println(pick(empty()));
        System.out.println(pick(from(() -> null)));
        System.out.println(pick(switch (args.length) {
            case 0 -> from(() -> null);
            default -> null;
        }));
    }
}"#;
    assert_eq!(
        compare_program("recursive-class-overload", source),
        b"number\nnumber\nnumber\nnumber\nobject\nnumber\nnumber\nnumber\n",
    );
}

#[test]
fn recursive_overload_distinguishes_source_and_binary_factories() {
    let work = Workspace::new("recursive-source-binary-factory");
    let api = work.0.join("Api.java");
    let client = work.0.join("Main.java");
    std::fs::write(&api, r#"package demo;
import java.util.List;
import java.util.function.Function;
public class Api {
    public static <X,Y extends X> Y child(X x) { return null; }
    public static <T> T id(T x) { return x; }
    public static <T> T call(Function<String, T> fn) { return fn.apply("hi"); }
    public static <T> List<T> values() { return null; }
}"#).unwrap();
    std::fs::write(&client, r#"package demo;
import java.util.Collection;
class Main {
    static <T> T id(T x) { return x; }
    static <T> T value() { return null; }
    static <T> T elem(Collection<? extends T> c) { return null; }
    static <T> String pick(T t) { return "object"; }
    static <T extends Number & Comparable<T>> String pick(T t) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(elem(Api.values())));
        System.out.println(pick(Api.id(id(value()))));
        System.out.println(pick(Api.id(Api.call(s -> 1))));
        System.out.println(pick(id(Api.child(1))));
        System.out.println(pick(Api.id(Api.child(1))));
        System.out.println(pick(Api.child(1)));
        System.out.println(pick(id(Api.child(null))));
    }
}"#).unwrap();
    for (mode, expected) in [
        ("source", "number\nnumber\nnumber\nobject\nobject\nnumber\nnumber\n"),
        ("binary", "object\nobject\nnumber\nobject\nobject\nnumber\nobject\n"),
    ] {
        for (name, mut compiler) in [("javac", common::jdk("javac")), ("ravac", ravac())] {
            let dir = work.0.join(format!("{name}-{mode}"));
            std::fs::create_dir(&dir).unwrap();
            if mode == "binary" {
                success(common::jdk("javac").arg("-d").arg(&dir).arg(&api));
            } else {
                compiler.arg(&api);
            }
            success(compiler.arg("-cp").arg(&dir).arg("-d").arg(&dir).arg(&client));
            assert_eq!(execute(&dir).stdout, expected.as_bytes(), "{name} {mode}");
        }
    }
}

#[test]
fn fixed_arguments_satisfy_the_erased_descriptor_across_stack_map_frames() {
    let source = r#"package demo;
class Main {
    static <X extends CharSequence, Y extends X> Y chars(X x) { return null; }
    static <T> String pick(T t) { return "object"; }
    static <T extends Number & Comparable<? super T>> String pick(T t) { return "number"; }
    static <X extends CharSequence, Y extends X> Y[] array(X x) { return null; }
    static <T> String pair(T[] t, int n) { return "object"; }
    static <T extends Number & Comparable<? super T>> String pair(T[] t, int n) { return "number"; }
    static <T> String exact(T[] t, int n) { return "object"; }
    static <T extends Number & Comparable<T>> String exact(T[] t, int n) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(chars("hello")));
        System.out.println(pair(array("hello"), args.length == 0 ? 1 : 2));
        System.out.println(exact(array(null), args.length == 0 ? 1 : 2));
    }
}"#;
    assert_eq!(
        compare_program("fixed-intersection-descriptor", source),
        b"number\nnumber\nnumber\n"
    );
}

#[test]
fn independent_array_arguments_keep_their_components_with_unrelated_parameters() {
    let source = r#"package demo;
class Main {
    record Box<T>(Object first, Object second) {}
    static <T> Box<T> pair(T a, T b, int n) { return new Box<>(a, b); }
    static <T> T id(T x) { return x; }
    static <T> Box<T> two(T a, T b) { return new Box<>(a, b); }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    public static void main(String[] args) {
        Box<?> x = pair(dep(1), dep("s"), args.length == 0 ? 1 : 0);
        System.out.println(x.first().getClass().getName());
        System.out.println(x.second().getClass().getName());
        Box<?> y = pair(dep(1), new Runnable[0], 1);
        System.out.println(y.first().getClass().getName());
        Box<? extends Object[]> z = two(dep(1), dep("s"));
        System.out.println(z.first().getClass().getName());
        Box<?> wrapped = two(dep(1), id(dep("hi")));
        System.out.println(((String[]) wrapped.second()).getClass().getName());
    }
}"#;
    assert_eq!(
        compare_program("independent-array-arguments", source),
        b"[Ljava.lang.Integer;\n[Ljava.lang.String;\n[Ljava.lang.Integer;\n[Ljava.lang.Integer;\n[Ljava.lang.String;\n"
    );
}

#[test]
fn wildcard_list_arguments_keep_their_nested_array_targets() {
    let source = r#"package demo;
import java.util.*;
class Main {
    record Box<T>(Object value) {}
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static <T> Box<T> pair(T a, List<? extends T> b) { return new Box<>(b.get(0)); }
    static <T> String read(T a, List<? extends T> b, int n) {
        return ((String[]) b.get(0)).getClass().getName();
    }
    public static void main(String[] args) {
        Box<?> x = pair(dep(1), Collections.singletonList(dep("hi")));
        System.out.println(((String[]) x.value()).getClass().getName());
        System.out.println(read(dep(1), Collections.singletonList(dep("hi")), 1));
    }
}"#;
    assert_eq!(
        compare_program("wildcard-list-array-arguments", source),
        b"[Ljava.lang.String;\n[Ljava.lang.String;\n"
    );
}

#[test]
fn recursive_overloads_resolve_dependent_factory_results_before_forwarding() {
    let source = r#"package demo;
import java.util.function.Supplier;
class Main {
    static <T> T id(T t) { return t; }
    static <X,Y extends X> Y narrow(X x) { return null; }
    static <Y extends X,X> Y reverse(X x) { return null; }
    static <X,Y extends X> Y take(X x, Supplier<Y> f) { return f.get(); }
    static <T> String pick(T t) { return "object"; }
    static <T extends Comparable<? super T>> String pick(T t) { return "cmp"; }
    static <T> String number(T t) { return "object"; }
    static <T extends Number & Comparable<T>> String number(T t) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(narrow(1)));
        System.out.println(pick(id(narrow(1))));
        System.out.println(pick(id(narrow(null))));
        System.out.println(number(reverse("s")));
        System.out.println(number(id(reverse(null))));
        System.out.println(number(args.length == 0 ? take(1, () -> null) : null));
    }
}"#;
    assert_eq!(
        compare_program("dependent-factory-overloads", source),
        b"cmp\nobject\ncmp\nnumber\nnumber\nnumber\n"
    );
}

#[test]
fn dependent_factory_results_supply_a_single_fixed_varargs_array() {
    let source = r#"package demo;
class Main {
    static <X,Y extends X> Y narrow(X x) { return null; }
    static <X,Y extends X> Y from(X x, int n) { return null; }
    static <T> T id(T x) { return x; }
    static <T> T via(T x, int i) { return x; }
    @SafeVarargs static <T> String pick(T... a) {
        return a == null ? "object" : a.getClass().getName();
    }
    @SafeVarargs static <T extends Number & Comparable<? super T>> String pick(T... a) {
        return a == null ? "number" : a.getClass().getName();
    }
    public static void main(String[] args) {
        System.out.println(pick(narrow(1)));
        System.out.println(pick(id(narrow(1))));
        System.out.println(pick(via(narrow(1), 2)));
        System.out.println(pick(from(1, 2)));
        System.out.println(pick(id(id(narrow(1)))));
        System.out.println(pick(via(id(from(1, 2)), 1)));
    }
}"#;
    assert_eq!(
        compare_program("dependent-factory-varargs", source),
        b"number\nnumber\nnumber\nnumber\n[Ljava.lang.Object;\n[Ljava.lang.Object;\n"
    );
}

#[test]
fn array_factory_projection_keeps_the_generic_result_target() {
    let source = r#"package demo;
class Main {
    static <X,Y extends X> Y narrow(X x) { return null; }
    static <T> T id(T x) { return x; }
    @SafeVarargs static <T> T pick(T... a) {
        System.out.println(a == null ? "obj" : a.getClass().getName());
        return null;
    }
    @SafeVarargs static <T extends Comparable<T>> T pick(T... a) {
        System.out.println(a == null ? "cmp" : a.getClass().getName());
        return null;
    }
    public static void main(String[] args) {
        Object a = pick(narrow(1));
        Object b = pick(id(narrow(1)));
        Object c = pick(id(id(narrow(1))));
        Integer d = pick(narrow(1));
        String e = pick(narrow("x"));
        var f = pick(narrow(1));
    }
}"#;
    assert_eq!(
        compare_program("dependent-array-return-target", source),
        b"cmp\ncmp\n[Ljava.lang.Object;\ncmp\ncmp\ncmp\n"
    );
}

#[test]
fn wildcard_and_enclosing_bounds_still_constrain_the_varargs_component() {
    let workspace = Workspace::new("wildcard-array-return-target");
    let source = workspace.0.join("Test.java");
    for (bound, method) in [
        ("Number & Comparable<T>", "Comparable<?> invalid() { return pick(id(narrow(1))); }"),
        ("Number & Comparable<T>", "Comparable<?> invalid() { return id(pick(id(narrow(1)))); }"),
        ("Comparable<T>", "Integer invalid() { return comp(pick(narrow(1))); }"),
    ] {
        let program = r#"class Test {
    static <T> T id(T x) { return x; }
    static <T extends Comparable<T>> T comp(T x) { return x; }
    static <X,Y extends X> Y narrow(X x) { return null; }
    @SafeVarargs static <T> T pick(T... args) { return null; }
    @SafeVarargs static <T extends BOUND> T pick(T... args) { return null; }
    METHOD
}"#;
        std::fs::write(&source, program.replace("BOUND", bound).replace("METHOD", method)).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.arg(&source).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{method}: {output:?}");
        }
    }
}

#[test]
fn forwarded_array_factories_keep_each_siblings_runtime_component() {
    let source = r#"package demo;
class Main {
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    static <T> T id(T x) { return x; }
    record Trio<T>(Object a,Object b,Object c) {}
    static <T> Trio<T> triple(T a, int i,T b,T c) { return new Trio<>(a,b,c); }
    static <T> Trio<T> pair(T a,T b) { return new Trio<>(a,b,null); }
    public static void main(String[] args) {
        Trio<?> t = triple(arr(1), 0, arr("a"), id(arr("b")));
        System.out.println(((Integer[])t.a()).length + ((String[])t.b()).length + ((String[])t.c()).length);
        Trio<? extends Object[]> u = pair(arr(1), id(id(arr("s"))));
        System.out.println(((Integer[])u.a()).length + ((String[])u.b()).length);
    }
}"#;
    assert_eq!(compare_program("forwarded-array-components", source), b"0\n0\n");
}

#[test]
fn bounded_array_arguments_agree_with_frames_inside_the_second_argument() {
    let source = r#"package demo;
class Main {
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    static <T extends Number & Comparable<T>> T n() { return null; }
    static <T> T id(T value) { return value; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> join(T a,T b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends Number[]> v = join(arr(n()), id(arr(flag ? 1 : "x")));
        System.out.println(v.a().getClass() == Number[].class && v.b().getClass() == Number[].class);
        try {
            Box<? extends Runnable[]> w = join(arr(n()), arr(flag ? 1 : (Number)2));
            System.out.println(w);
        } catch (ClassCastException expected) {
            System.out.println("cast");
        }
        Box<? extends Runnable[]> u = join(arr(1), arr(flag ? 1 : 2));
        System.out.println(u.a().getClass() == Integer[].class && u.b().getClass() == Integer[].class);
        Box<? extends Runnable[]> z = join(id(arr(n())), arr(n()));
        System.out.println(z.a() != null && z.b() != null);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("array-bound-argument-frames", source),
        b"true\ncast\ntrue\ntrue\ntrue\ncast\ntrue\ntrue\n"
    );
}

#[test]
fn conditional_array_factories_use_the_bound_at_the_frame_join() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X n() { return null; }
    static <T> T id(T t) { return t; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    @SafeVarargs static <T extends Number> T[] num(T t,T... values) { return values; }
    @SafeVarargs static <T extends CharSequence> T[] seq(T t,T... values) { return values; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> join(T a,T b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends Number[]> v = join(seq(null), flag ? arr(n()) : arr(1));
        System.out.println(v.a().getClass().getComponentType().getSimpleName() + "/"
                + v.b().getClass().getComponentType().getSimpleName());
        Box<? extends Number[]> w = join(switch (flag ? 1 : 0) {
            case 1 -> arr(id(null));
            default -> arr(n());
        }, seq(null));
        System.out.println(w.a().getClass().getComponentType().getSimpleName());
        try {
            Box<? extends Runnable[]> u = join(num(null), flag ? arr(n()) : arr(1));
            System.out.println(u);
        } catch (ClassCastException expected) {
            System.out.println("cast");
        }
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("conditional-factory-frames", source),
        b"Number/Number\nNumber\ncast\nNumber/Integer\nNumber\ncast\n"
    );
}

#[test]
fn array_parameter_keeps_the_sibling_intersection_in_recursive_branches() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X n() { return null; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    @SafeVarargs static <T extends CharSequence> T[] seq(T t,T... values) { return values; }
    record Box<T>(Object a, Object b) {}
    static <T> Box<T[]> join(T[] a, T[] b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends Number[]> v = join(seq(null), flag ? arr(n()) : arr(1));
        System.out.println(v.a().getClass() == Number[].class && v.b().getClass() == Number[].class);
        Box<? extends Number[]> w = join(seq(null), switch (flag ? 1 : 0) {
            case 1 -> arr(1);
            default -> arr(n());
        });
        System.out.println(w.b().getClass() == Number[].class);
        Box<? extends Number[]> z = join(seq(null), flag ? arr(1) : arr(2));
        System.out.println(z.b().getClass() == Integer[].class);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("array-parameter-branch-intersection", source),
        b"true\ntrue\ntrue\ntrue\ntrue\ntrue\n"
    );
}

#[test]
fn array_argument_frames_skip_independent_parameters() {
    let source = r#"package demo;
class Main {
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    static <X extends Number & Comparable<X>> X n() { return null; }
    static <T> T id(T t) { return t; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> pair(T a, long k, T b) { return new Box<>(a,b); }
    static <T> Box<T> surround(String s, T a, T b, double d) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends Number[]> v = pair(arr(n()), 1L, id(arr(flag ? 1 : "s")));
        System.out.println(v.a().getClass() == Number[].class && v.b().getClass() == Number[].class);
        Box<? extends Number[]> w = surround("s", flag ? arr(n()) : arr(1),
                id(arr(flag ? 1 : "s")), 1.0);
        System.out.println(w.a().getClass().getComponentType().getSimpleName() + "/"
                + w.b().getClass().getComponentType().getSimpleName());
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("independent-array-argument-frames", source),
        b"true\nNumber/Number\ntrue\nInteger/Number\n"
    );
}

#[test]
fn interface_array_cast_stays_in_the_selected_factory_branch() {
    let source = r#"package demo;
class Main {
    static class A {}
    static class B extends A {}
    static <X extends A & Comparable<X>> X key() { return null; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> pair(T a,T b) { return new Box<>(a,b); }
    static <T> Box<T> triple(T a,T b,int i) { return new Box<>(a,b); }
    static void test(boolean flag) {
        try {
            Box<? extends Runnable[]> v = pair(arr(key()), flag ? arr(key()) : arr(new B()));
            System.out.println(v.a().getClass() == Runnable[].class && v.b().getClass() == Runnable[].class);
        } catch (ClassCastException e) { System.out.println("pair"); }
        try {
            Box<? extends Runnable[]> w = triple(arr(key()), flag ? arr(key()) : arr(new B()), 1);
            System.out.println(w.a().getClass() == Runnable[].class && w.b().getClass() == Runnable[].class);
        } catch (ClassCastException e) { System.out.println("triple"); }
        try {
            Box<? extends Runnable[]> u = triple(arr(null), flag ? arr(key()) : arr(new B()), 1);
            System.out.println(u.a().getClass() == Runnable[].class && u.b().getClass() == Runnable[].class);
        } catch (ClassCastException e) { System.out.println("null"); }
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("interface-array-branch-cast", source),
        b"true\ntrue\ntrue\npair\ntriple\nnull\n"
    );
}

#[test]
fn class_bounded_array_before_a_branch_keeps_its_runtime_cast() {
    let source = r#"package demo;
class Main {
    @SafeVarargs static <T extends Number> T[] num(T t,T... values) { return values; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    static <X extends Number & Comparable<X>> X n() { return null; }
    record Box<T>(Object a, Object b) {}
    static <T> Box<T> pair(T a, long k, T b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        try {
            Box<? extends Runnable[]> v = pair(num(null), 1, flag ? arr(n()) : arr(1));
            System.out.println(v);
        } catch (ClassCastException expected) { System.out.println("cast"); }
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("bounded-array-before-branch", source),
        b"cast\ncast\n"
    );
}

#[test]
fn null_input_factories_keep_the_target_of_the_conditional_array() {
    let source = r#"package demo;
class Main {
    static class A {}
    interface I {}
    static <X extends A & Comparable<X>> X rec() { return null; }
    static <X extends A> X key(X x) { return x; }
    static <X extends A> X free() { return null; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    @SafeVarargs static <T extends CharSequence> T[] seq(T t,T... values) { return values; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> join(T a,T b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends I[]> v = join(arr(key(null)), flag ? arr(rec()) : arr(free()));
        System.out.println(v.a().getClass() == I[].class && v.b().getClass() == I[].class);
        try {
            Box<? extends Runnable[]> w = join(seq(null), flag ? arr(rec()) : arr(key(null)));
            System.out.println(w);
        } catch (ClassCastException expected) { System.out.println("cast"); }
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("null-input-array-branch", source),
        b"true\ncast\ntrue\ncast\n"
    );
}

#[test]
fn scalar_factory_in_a_later_branch_retains_its_own_component() {
    let source = r#"package demo;
class Main {
    static <X extends Number & Comparable<X>> X n() { return null; }
    static <X extends Number> X number(X x) { return x; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    @SafeVarargs static <T extends CharSequence> T[] seq(T t,T... values) { return values; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> join(T a,T b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends Number[]> v = join(seq(null), flag ? arr(n()) : arr(number(1)));
        System.out.println(v.a().getClass().getComponentType().getSimpleName() + "/"
                + v.b().getClass().getComponentType().getSimpleName());
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("scalar-factory-branch", source),
        b"Number/Number\nNumber/Integer\n"
    );
}

#[test]
fn scalar_factories_do_not_hide_incompatible_bounds() {
    let source = r#"class Bad {
    static class A {}
    static <X extends Number & Comparable<X>> X n() { return null; }
    static <X extends Runnable & Comparable<X>> X r() { return null; }
    static <X extends Number> X number(X x) { return x; }
    static <X extends String> X text(X x) { return x; }
    static <X extends Comparable<X>> X self(X x) { return x; }
    static <X> X id(X x) { return x; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> join(T a,T b) { return new Box<>(a,b); }
    static <T> Box<T> run(T a,int i,T b) { return new Box<>(a,b); }
    void test(boolean flag) { BODY }
}"#;
    let workspace = Workspace::new("scalar-factory-incompatible-branch");
    let file = workspace.0.join("Bad.java");
    for body in [
        "Box<? extends A[]> v = join(flag ? arr(n()) : arr(number(1)), arr(n()));",
        r#"Box<? extends A[]> v = run(arr(1), 1, flag ? arr(self("s")) : arr(r()));"#,
        r#"Box<? extends Integer[]> v = run(arr(1), 1, flag ? arr(text("s")) : arr(r()));"#,
        "Box<? extends Comparable[]> v = run(arr(null), 1, flag ? arr(id(new int[0])) : arr(r()));",
    ] {
        std::fs::write(&file, source.replace("BODY", body)).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{body}: {output:?}");
        }
    }
}

#[test]
fn saved_array_arguments_share_the_component_of_fresh_switch_results() {
    let source = r#"package demo;
class Main {
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    static <X extends Number & Comparable<X>> X n() { return null; }
    static <X extends CharSequence> X text() { return null; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T[]> join(T[] a,T[] b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends Runnable[]> v = join(arr(1), switch (flag ? 1 : 0) {
            case 1 -> arr(n());
            default -> arr(text());
        });
        System.out.println(v.a().getClass() == Runnable[].class && v.b().getClass() == Runnable[].class);
        Box<? extends Runnable[]> w = join(arr(1), flag ? arr(n()) : arr(text()));
        System.out.println(w.a().getClass() == Runnable[].class && w.b().getClass() == Runnable[].class);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("saved-array-switch-component", source),
        b"true\ntrue\ntrue\ntrue\n"
    );
}

#[test]
fn overloaded_and_single_array_factories_preserve_the_interface_component() {
    let source = r#"package demo;
class Main {
    interface I {}
    static <X extends I & Comparable<X>> X key() { return null; }
    static <T> T id(T x) { return x; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T[]> single(T[] a,T[] b) { return new Box<>(a,b); }
    static <T> Box<T[]> pair(T[] a,T[] b) { return new Box<>(a,b); }
    static <T> Box<T[]> pair(T a,T b) { throw new AssertionError(); }
    static void test(boolean flag) {
        Box<? extends I[]> v = pair(arr("s"), flag ? arr(key()) : arr(id(null)));
        Box<? extends I[]> w = single(arr("s"), flag ? arr(key()) : arr(id(null)));
        System.out.println(v.a().getClass() == I[].class && v.b().getClass() == I[].class);
        System.out.println(w.a().getClass() == I[].class && w.b().getClass() == I[].class);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("overloaded-array-component", source),
        b"true\ntrue\ntrue\ntrue\n"
    );
}

#[test]
fn unrelated_array_keys_cannot_narrow_the_shared_class_bound() {
    let source = r#"package demo;
class Main {
    static class A {}
    interface I {}
    static class G<T> { class H<U> {} }
    static <X extends G<String> & Comparable<X>> X key() { return null; }
    static <X extends A> X a() { return null; }
    static <X extends I> X i() { return null; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T[]> join(T[] a,T[] b) { return new Box<>(a,b); }
    static void print(Box<?> b) {
        System.out.println(b.a().getClass().getComponentType().getSimpleName() + "/"
                + b.b().getClass().getComponentType().getSimpleName());
    }
    static void test(boolean flag) {
        Box<? extends Number[]> v = join(arr("s"), flag ? arr(a()) : arr(i()));
        Box<? extends Number[]> w = join(arr(1), flag ? arr(a()) : arr(i()));
        Box<? extends Integer[]> z = join(arr(new int[0]), flag ? arr(a()) : arr(i()));
        Box<? extends G<?>[]> g = join(arr("s"), flag ? arr(a()) : arr(i()));
        Box<? extends java.util.List<?>[]> l = join(arr(new int[1]), flag ? arr(a()) : arr(key()));
        Box<? extends G<String>[]> exact = join(arr("s"), flag ? arr(a()) : arr(i()));
        Box<? extends G<?>.H<?>[]> member = join(arr("s"), flag ? arr(a()) : arr(i()));
        print(v); print(w); print(z); print(g); print(l); print(exact); print(member);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("unrelated-array-key", source),
        b"Number/Number\nInteger/Number\nInteger/Integer\nG/G\nList/List\nG/G\nH/H\n".repeat(2)
    );
}

#[test]
fn trailing_branch_preserves_both_recursive_array_arguments() {
    let source = r#"package demo;
class Main {
    static class A {}
    static class B extends A {}
    interface I {}
    static <X extends A & Comparable<X>> X key() { return null; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... v) { return v; }
    @SafeVarargs static <T extends A> T[] as(T t,T... v) { return v; }
    @SafeVarargs static <T extends CharSequence> T[] seq(T t,T... v) { return v; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> join(T a,T b,long x) { return new Box<>(a,b); }
    static <T> Box<T[]> arrays(T[] a,T[] b,long x) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends A[]> v = join(arr(key()),seq(null),flag ? 2 : 4);
        System.out.println(v.a().getClass() == A[].class && v.b().getClass() == A[].class);
        Box<? extends A[]> u = join(seq(null),arr(key()),flag ? 2 : 4);
        System.out.println(u.a().getClass() == A[].class && u.b().getClass() == A[].class);
        Box<? extends A[]> z = arrays(seq(null),arr(key()),flag ? 2 : 4);
        System.out.println(z.a().getClass() == A[].class && z.b().getClass() == A[].class);
        Box<? extends A[]> sub = arrays(new B[0],arr(key()),flag ? 2 : 4);
        System.out.println(sub.a().getClass() == B[].class && sub.b().getClass() == A[].class);
        try {
            Box<? extends I[]> w = join(as(null),arr(key()),flag ? 2 : 4);
            throw new AssertionError(w);
        } catch (ClassCastException ok) { System.out.println("cast"); }
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("trailing-array-branch", source),
        b"true\ntrue\ntrue\ntrue\ncast\n".repeat(2)
    );
}

#[test]
fn shared_type_argument_keeps_the_array_bound_unless_a_recursive_key_constrains_it() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static class A {}
    interface I {}
    static <X extends A & Comparable<X>> X key() { return null; }
    static <X extends I> X i() { return null; }
    static <X extends List<?>> X list() { return null; }
    static <X extends List<Number>> X numbers() { return null; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... v) { return v; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T> join(T a,T b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Box<? extends ArrayList<? extends Number>[]> v =
            join(arr(new LinkedList<String>()),flag ? arr(list()) : arr(numbers()));
        System.out.println(v.a().getClass() == ArrayList[].class && v.b().getClass() == ArrayList[].class);
        try {
            Box<? extends java.io.Serializable[]> w =
                join(arr(new A()),flag ? arr(key()) : arr(i()));
            throw new AssertionError(w);
        } catch (ClassCastException ok) { System.out.println("cast"); }
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("shared-type-array-bound", source),
        b"true\ncast\ntrue\ncast\n"
    );
}

#[test]
fn shared_array_target_cannot_hide_an_overload_bound_conflict() {
    let workspace = Workspace::new("shared-array-overload-bound");
    let source = workspace.0.join("Bad.java");
    std::fs::write(&source, r#"class Bad {
    static <T> T id(T x) { return x; }
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... v) { return v; }
    record Box<T>() {}
    static <T> Box<T> opt(T a,T b) { return new Box<>(); }
    static <T extends Number> Box<T[]> opt(T[] a,T[] b) { return new Box<>(); }
    static void test(boolean flag) {
        Box<? extends String[]> v = opt(arr(id(null)),flag ? arr(id(null)) : arr(id(null)));
    }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("compiler.err.prob.found.req"));
    }
}

#[test]
fn incompatible_parameterization_cannot_narrow_a_varargs_array() {
    let source = r#"package demo;
import java.util.*;
class Main {
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    static <T extends List<?>> T list() { return null; }
    static <T extends List<Number>> T numbers() { return null; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T[]> join(T[] a,T[] b) { return new Box<>(a,b); }
    static void test(boolean flag) {
        Iterable<? super Integer>[] direct = arr(new ArrayList<Double>());
        Box<? extends Iterable<? super Integer>[]> a =
            join(arr(new ArrayList<Double>()),flag ? arr(list()) : arr(numbers()));
        Box<? extends Iterable<? super Integer>[]> b =
            join(arr(new ArrayList<Number>()),flag ? arr(list()) : arr(numbers()));
        System.out.println(direct.getClass().getComponentType().getSimpleName());
        System.out.println(a.a().getClass().getComponentType().getSimpleName());
        System.out.println(b.a().getClass().getComponentType().getSimpleName());
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("array-component-parameterization", source),
        b"Iterable\nIterable\nArrayList\n".repeat(2)
    );
}

#[test]
fn array_targets_reach_independent_keys_and_forwarded_arguments() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static class E<X> extends ArrayList<X> {}
    static class F<X> extends ArrayList<String> {}
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... values) { return values; }
    static <T extends List<?>> T list() { return null; }
    static <T extends List<Number>> T numbers() { return null; }
    record Box<T>(Object a,Object b) {}
    static <T> Box<T[]> join(T[] a,T[] b) { return new Box<>(a,b); }
    static <T> T[] relay(T[] a) { return a; }
    static void test(boolean flag) {
        ArrayList<? super Integer> key = null;
        Box<? extends E<Number>[]> a = join(arr(flag ? key : null),flag ? arr(list()) : arr(numbers()));
        Box<? extends E<Number>[]> b = join(arr(new ArrayList<>()),flag ? arr(list()) : arr(numbers()));
        Collection<? extends Number> input = null;
        F<?>[] c = flag ? relay(arr(input)) : null;
        System.out.println(a.a().getClass() == E[].class && a.b().getClass() == E[].class);
        System.out.println(b.a().getClass() == E[].class && b.b().getClass() == E[].class);
        System.out.println(flag ? c.getClass() == F[].class : c == null);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("independent-array-key-branches", source),
        b"true\n".repeat(6)
    );
}

#[test]
fn overloaded_array_forwarder_retains_the_stricter_bound() {
    let workspace = Workspace::new("overloaded-array-forwarder");
    let source = workspace.0.join("Bad.java");
    std::fs::write(&source, r#"import java.util.*;
class Bad {
    @SafeVarargs static <K,V extends K> V[] arr(K k,V... v) { return v; }
    static <T> T[] select(T[] x) { return x; }
    static <T extends List<Integer>> T[] select(T[] x) { return x; }
    static <T> T[] relay(T[] x) { return x; }
    static void test(boolean flag) {
        Iterable<? extends String>[] x = relay(select(arr(flag ? (List<String>) null : null)));
    }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
    }
}

#[test]
fn identity_lambda_preserves_a_recursive_stream_capture() {
    let source = r#"package demo;
import java.util.function.Function;
import java.util.stream.*;
class Main {
    record Data<T,S extends BaseStream<T,S>>(S value) {}
    record Builder<T,S extends BaseStream<T,S>>(S value) {
        <U,R extends BaseStream<U,R>> R stream(Function<S,R> f) { return f.apply(value); }
        <U,R extends BaseStream<U,R>> R pair(Function<S,R> f, R other) { return f.apply(value); }
    }
    static <T,S extends BaseStream<T,S>> Builder<T,S> with(Data<T,S> d) {
        return new Builder<>(d.value());
    }
    static <X> X id(X x) { return x; }
    static <T> void test(Data<T,?> data) {
        System.out.println(with(data).stream(s -> s) == data.value());
        System.out.println(with(data).stream(BaseStream::sequential) == data.value());
        System.out.println(with(data).stream(s -> s.sequential()) == data.value());
        System.out.println(with(data).pair(s -> s, id(null)) == data.value());
    }
    public static void main(String[] args) {
        test(new Data<>(Stream.of("x")));
        test(new Data<>(IntStream.of(42)));
    }
}"#;
    assert_eq!(compare_program("recursive-stream-capture", source), b"true\n".repeat(8));
}

#[test]
fn captured_lambda_argument_keeps_its_upper_bound_for_ordinary_parameters() {
    let workspace = Workspace::new("captured-lambda-argument");
    let source = workspace.0.join("Example.java");
    std::fs::write(&source, r#"import java.util.List;
import java.util.function.BiConsumer;
class Example {
    static <E> void put(List<E> list, E e) { list.add(e); }
    static <E> void each(List<E> list, BiConsumer<List<E>, E> f) {}
    void test(List<? extends List<?>> items) {
        each(items, (list, e) -> put(list, e));
    }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&source).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
    }
}

#[test]
fn recursive_overload_preserves_target_typed_arguments() {
    let source = r#"package demo;
import java.util.function.Function;
import java.util.function.Supplier;
class Main {
    interface Node<T extends Node<T>> { T self(); }
    record Leaf() implements Node<Leaf> {
        public Leaf self() { return this; }
    }
    record Box<T extends Node<T>>(T value) {
        <R extends Node<R>> String pick(Function<T,R> f, R other) {
            return "node";
        }
        String pick(Function<T,?> f, Object other) {
            return "object";
        }
    }
    static class Source { <T> T get() { return null; } }
    static <T> T first(T a, T b) { return a; }
    static <T> T item(Supplier<T> f) { return f.get(); }
    static <T> T id(T value) { return value; }
    public static void main(String[] args) {
        Box<?> box = new Box<>(new Leaf());
        Object obj = new Source();
        System.out.println(box.pick(s -> s, obj instanceof Source src ? src.get() : null));
        System.out.println(box.pick(s -> s, first(null, null)));
        System.out.println(box.pick(s -> s, id(first(null, null))));
        System.out.println(box.pick(s -> s, id(item(() -> null))));
        System.out.println(box.pick(s -> s, item(() -> null)));
        System.out.println(box.pick(s -> s, args.length == 0 ? id(null) : null));
    }
}"#;
    assert_eq!(compare_program("recursive-overload", source), b"node\n".repeat(6));
}

#[test]
fn nested_calls_with_a_constraining_argument_keep_their_own_bounds() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    interface N<X extends N<X>> {}
    static class A implements N<A> {}
    static class W<X extends N<X>> {
        X value;
        <R extends N<R>> R pick(Function<X,R> f, R other) {
            System.out.println("node");
            return other;
        }
        Object pick(Function<X,?> f, Object other) {
            System.out.println("object");
            return other;
        }
    }
    static <S,T extends S> T second(S x, T y) { return y; }
    static <T> T item(java.util.function.Supplier<T> f) { return f.get(); }
    static <T> T id(T x) { return x; }
    public static void main(String[] args) {
        W<?> box = new W<A>();
        Object a = box.pick(s -> null, id(second(box.value, null)));
        Object b = box.pick(s -> s, id(id(null)));
        Object c = box.pick(s -> null, id(item(() -> box.value)));
        Object d = box.pick(s -> null, id(item(() -> second(box.value, null))));
    }
}"#;
    assert_eq!(compare_program("nested-capture-input", source), b"object\nnode\nnode\nobject\n");
}

#[test]
fn local_diamond_resolves_enclosing_variables_used_only_in_the_constructor() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main<T> {
    interface Source<U> { Collection<U> data(); }
    void add(Supplier<Source<?>> make) {
        System.out.println(make.get().data());
    }
    void test(Map<T,T> map) {
        class View<U> implements Source<U> {
            final Collection<U> data;
            View(Function<Map<T,T>, Collection<U>> f) { data = f.apply(map); }
            public Collection<U> data() { return data; }
        }
        add(() -> new View<>(m -> m.keySet()));
        add(() -> new View<>(m -> m.entrySet()));
    }
    public static void main(String[] args) {
        new Main<String>().test(Map.of("k", "v"));
    }
}"#;
    assert_eq!(compare_program("local-diamond-map-views", source), b"[k]\n[k=v]\n");
}

#[test]
fn nested_forwarding_calls_keep_the_supplier_capture_during_overload_selection() {
    let source = r#"package demo;
import java.util.function.*;
class Main {
    static class Box<T extends Number> {
        T value;
        Box(T value) { this.value = value; }
        <R extends Number> R pick(Function<T,R> f, R v) { return v; }
        Object pick(Function<T,?> f, Object v) { return f.apply(value); }
    }
    static <T> T id(T x) { return x; }
    static <T> T item(Supplier<T> f) { return f.get(); }
    public static void main(String[] args) {
        Box<?> a = new Box<>(1);
        Box<?> b = new Box<>(2d);
        Object x = a.pick(t -> null, id(id(item(() -> b.value))));
        System.out.println(x);
    }
}"#;
    assert_eq!(compare_program("nested-supplier-argument", source), b"2.0\n");
}

#[test]
fn lambda_return_descriptor_fixes_the_component_of_dependent_varargs() {
    let source = r#"package demo;
import java.util.function.Supplier;
class Main {
    record Box<T>(Object a, Object b) {}
    static <T> Box<T> both(Supplier<? extends T> a, Supplier<? extends T> b) {
        return new Box<>(a.get(), b.get());
    }
    @SafeVarargs static <K,V extends K> V[] array(K key, V... values) { return values; }
    @SafeVarargs static <T extends CharSequence> T[] text(T key, T... values) { return values; }
    static <T extends Number & Comparable<T>> T number() { return null; }
    static <T> T take(Supplier<T> s) { return s.get(); }
    static <T extends Comparable<T>> T comparable() { return null; }
    interface Tag {}
    static <T extends Tag> T tagged() { return null; }
    static class Base {}
    static <T extends Base & Comparable<T>> T base() { return null; }
    static void test(boolean flag) {
        Box<? extends Number[]> a = both(() -> array(number()), () -> text(null));
        Box<? extends Integer[]> b = both(() -> { return array(tagged()); },
                () -> switch (flag ? 1 : 0) { case 1 -> array(base()); default -> array("x"); });
        System.out.println(a.a().getClass() == Number[].class && a.b().getClass() == Number[].class);
        System.out.println(b.a().getClass() == Integer[].class && b.b().getClass() == Integer[].class);
    }
    public static void main(String[] args) {
        test(true);
        test(false);
        try {
            Box<? extends Runnable[]> nested = both(() -> text(null), () -> take(() -> array(comparable())));
            System.out.println(nested.b());
        } catch (ClassCastException expected) {
            System.out.println(true);
        }
    }
}"#;
    assert_eq!(
        compare_program("lambda-return-array-erasure", source),
        b"true\n".repeat(5)
    );
}

#[test]
fn fresh_array_branches_keep_the_shared_component_through_identity_calls() {
    let source = r#"package demo;
class Main {
    record Box<T>(Object a, Object b) {}
    static <T> Box<T> join(T a, T b) { return new Box<>(a, b); }
    static <T> Box<T[]> arrays(T[] a, T[] b) { return new Box<>(a, b); }
    static <T> T id(T t) { return t; }
    @SafeVarargs static <K,V extends K> V[] array(K k, V... values) { return values; }
    @SafeVarargs static <T extends Number> T[] nums(T k, T... values) { return values; }
    @SafeVarargs static <T extends CharSequence> T[] text(T k, T... values) { return values; }
    static <T extends Number & Comparable<T>> T num() { return null; }
    static <T extends java.io.Serializable & Comparable<T>> T key() { return null; }
    static void test(boolean flag) {
        Box<? extends Number[]> x = arrays(array(key()),
                id(switch (flag ? 1 : 0) { case 1 -> id(array(num())); default -> text(null); }));
        System.out.println(x.a().getClass() == Number[].class && x.b().getClass() == Number[].class);
        try {
            Box<? extends Runnable[]> y = join(flag ? array(num()) : nums(null),
                    id(switch (flag ? 1 : 0) { case 1 -> id(array(num())); default -> nums(null); }));
            System.out.println(y.a().getClass() == Runnable[].class && y.b().getClass() == Runnable[].class);
        } catch (ClassCastException expected) {
            System.out.println("cast");
        }
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(
        compare_program("forwarded-array-branch", source),
        b"true\ntrue\ntrue\ncast\n"
    );
}

#[test]
fn shared_array_branches_preserve_unrelated_parameters() {
    let source = r#"package demo;
class Main {
    record Box<T>(Object a, Object b) {}
    static <T> Box<T> join(long n, T a, String[] label, T b, String[] extra) {
        if (n != 42L || label.getClass() != String[].class) throw new AssertionError();
        return new Box<>(a,b);
    }
    static <T> T id(T t) { return t; }
    @SafeVarargs static <K,V extends K> V[] array(K k, V... values) { return values; }
    @SafeVarargs static <T extends Runnable> T[] run(T k, T... values) { return values; }
    static <T extends Number & Comparable<T>> T num() { return null; }
    static void test(boolean flag) {
        Box<? extends Number[]> box = join(42L,
                switch (flag ? 1 : 0) { case 1 -> id(array(num())); default -> run(null); },
                array("s"), null, null);
        System.out.println(box.a().getClass() == Number[].class);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(compare_program("array-branch-positions", source), b"true\ntrue\n");
}

#[test]
fn standalone_array_keys_distinguish_plain_and_array_parameters() {
    let source = r#"package demo;
class Main {
    record Box<T>(Object a, Object b) {}
    static <T> Box<T> join(T a, T b) { return new Box<>(a, b); }
    static <T> Box<T[]> arrays(T[] a, T[] b) { return new Box<>(a, b); }
    static <T> T id(T t) { return t; }
    @SafeVarargs static <K,V extends K> V[] array(K k, V... values) { return values; }
    @SafeVarargs static <T extends Runnable> T[] run(T k, T... values) { return values; }
    static <T extends Number & Comparable<T>> T num() { return null; }
    static void test(boolean flag) {
        Box<? extends Number[]> x = join(array(1),
                switch (flag ? 1 : 0) { case 1 -> id(array(num())); default -> run(null); });
        Box<? extends Number[]> y = arrays(array(1), flag ? array(num()) : array(num()));
        System.out.println(x.a().getClass() == Integer[].class && x.b().getClass() == Number[].class);
        System.out.println(y.a().getClass() == Number[].class && y.b().getClass() == Number[].class);
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(compare_program("standalone-array-key", source), b"true\n".repeat(4));
}

#[test]
fn lifted_diamond_captures_the_result_of_an_invariant_list_lookup() {
    let source = r#"package demo;
import java.util.*;
class Main {
    interface Node<T> {}
    static class Root<T> implements Node<T> {}
    static class Box<T> {
        final Node<T> value;
        Box(Node<T> value) { this.value = value; }
    }
    static <T> T first(List<T> values) { return values.get(0); }
    static List<Box<?>> boxes(List<Root<? extends CharSequence>> roots) {
        return Collections.singletonList(new Box<>(first(roots)));
    }
    public static void main(String[] args) {
        Root<String> root = new Root<>();
        System.out.println(boxes(List.of(root)).get(0).value == root);
    }
}"#;
    assert_eq!(compare_program("lifted-diamond-list-capture", source), b"true\n");
}

#[test]
fn diamond_overload_selection_preserves_repeated_captures() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.Supplier;
class Main {
    interface Pair<A,B> {}
    static class Same<T> implements Pair<T,T> {}
    static <T> T first(List<T> values) { return values.get(0); }
    static class Choice<T> {
        Choice(Pair<T,T> pair, T t) { System.out.println("pair"); }
        Choice(Object pair, Object t) { System.out.println("object"); }
    }
    static class Single<T> {
        Single(Pair<T,T> pair, T t) { System.out.println("single"); }
    }
    static class Convert<T> {
        Convert(Pair<T,T> p, Supplier<T> s) { System.out.println(s.get()); }
    }
    static void test(boolean flag) {
        List<Same<? super Integer>> values = Collections.singletonList(null);
        List<Choice<?>> result = List.of(new Choice<>(first(values), null));
        Object single = new Single<>(first(values), null);
        List<Convert<?>> other = List.of(new Convert<>(flag ? first(values) : null, () -> 1));
    }
    public static void main(String[] args) { test(true); test(false); }
}"#;
    assert_eq!(compare_program("repeated-diamond-capture", source), b"pair\nsingle\n1\npair\nsingle\n1\n");
}

#[test]
fn diamond_lambda_shape_keeps_outer_inference_variables_out_of_nested_calls() {
    let source = r#"package demo;
import java.util.function.Function;
class Main<T> {
    final Function<T,String> callback;
    Main(Function<T,String> callback) { this.callback = callback; }
    static void log(Throwable t) { System.out.println("throwable"); }
    static void log(Object... args) { System.out.println("varargs"); }
    public static void main(String[] args) {
        Main<String> strings = new Main<>(x -> {
            log(x);
            for (String s : args) System.out.println(s);
            return x;
        });
        Main<Exception> errors = new Main<>(x -> {
            log(x);
            for (String s : args) System.out.println(s);
            return x.getMessage();
        });
        System.out.println(strings.callback.apply("value"));
        System.out.println(errors.callback.apply(new Exception("error")));
    }
}"#;
    assert_eq!(compare_program("diamond-lambda-shape", source), b"varargs\nvalue\nthrowable\nerror\n");
}

#[test]
fn recursive_diamond_bounds_ground_lambda_parameters_at_branches() {
    let source = r#"package demo;
class Main {
    interface Fn<T> { Object apply(T t); }
    static class Upper<T extends Comparable<? super T>> {
        Upper(Fn<? extends T> f) { System.out.println(f.apply(null)); }
    }
    static class Lower<T extends Comparable<T>> {
        Lower(Fn<? super T> f) { System.out.println(f.apply(null)); }
    }
    interface BoundedFn<T extends Comparable<? super T>> { String apply(T t); }
    static class Bounded<T extends Comparable<? super T>> {
        Bounded(BoundedFn<? extends T> f) { System.out.println(f.apply(null)); }
    }
    static String select(Object o) { return "object"; }
    static String select(Comparable<?> c) { return "comparable"; }
    public static void main(String[] args) {
        Upper<?> a = new Upper<>(x -> {
            for (String s : args) System.out.println(s);
            return select(x);
        });
        Bounded<?> c = new Bounded<>(x -> select(x));
        Lower<?> b = new Lower<>(x -> {
            if (x != null) return "value";
            return select(x);
        });
    }
}"#;
    assert_eq!(compare_program("recursive-diamond-frame", source), b"comparable\ncomparable\ncomparable\n");
}

#[test]
fn diamond_callback_retains_recursive_intersection_for_overload_resolution() {
    let source = r#"package demo;
class Main {
    interface Fn<T> { String apply(T t); }
    static class Box<T extends Number & Comparable<? super T>> {
        Box(Fn<? extends T> fn) { System.out.println(fn.apply(null)); }
    }
    static String select(Object o) { return "object"; }
    static String select(Comparable<?> c) { return "comparable"; }
    public static void main(String[] args) {
        Box<?> direct = new Box<>(x -> select(x));
        Box<?> block = new Box<>(x -> {
            if (x != null) return "value";
            return select(x);
        });
    }
}"#;
    assert_eq!(compare_program("recursive-lambda-overload", source), b"comparable\ncomparable\n");

    let w = Workspace::new("recursive-lambda-ambiguity");
    let ambiguous = source.replace("select(Object o)", "select(Number n)");
    std::fs::write(w.0.join("Main.java"), ambiguous).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).arg("Main.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("ambiguous") && errors.contains("select"), "{errors}");
    }
}

// Guava's MapMakerInternalMapTest.makeMap forwards a generic factory result.
#[test]
fn factory_wildcards_use_dependent_declaration_bounds_in_return_context() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static class Pair<A,B extends List<A>> {}
    static <T> Pair<T,?> pair() { return new Pair<T,ArrayList<T>>(); }
    static <K> Pair<K,? extends List<K>> forward() { return pair(); }

    interface Entry<K,E extends Entry<K,E>> {}
    static class Segment<K,E extends Entry<K,E>,S extends Segment<K,E,S>> {}
    static class Table<K,E extends Entry<K,E>,S extends Segment<K,E,S>> {
        static <K> Table<K,? extends Entry<K,?>,?> create() { return null; }
    }
    static <K> Table<K,? extends Entry<K,?>,? extends Segment<K,?,?>> make() {
        return Table.create();
    }
    static class Triple<A,B,C> {}
    static <T> Triple<T,?,? super T> triple(T value) { return null; }
    static void keepLowerBound(boolean flag) {
        Triple<Object,? extends Object,? super Integer> t = flag ? triple("x") : null;
    }
    public static void main(String[] args) {
        System.out.println(forward() != null && make() == null);
    }
}"#;
    assert_eq!(compare_program("dependent-wildcard-factory", source), b"true\n");
}

#[test]
fn nested_factory_tracks_inferred_types_through_recursive_capture_bounds() {
    let source = r#"package demo;
import java.util.Objects;
class Main {
    static class Node<V,N extends Node<V,N>> {
        final V value;
        Node(V value) { this.value = value; }
    }
    static class Leaf<V> extends Node<V,Leaf<V>> {
        Leaf(V value) { super(value); }
    }
    static <V> Node<V,?> create(V value) { return new Leaf<>(value); }
    static <T> T id(T t) { return t; }

    static <T> String pick(Node<T,? extends Node<T,?>> x, T t) { return "node"; }
    static String pick(Object x, Object y) { return "object"; }
    static <T> T or(T x, T y) { return x != null ? x : y; }
    static Node<Object,?> maybe(boolean b) {
        return or(b ? create(null) : null, null);
    }

    public static void main(String[] args) {
        Node<String,?> first = id(create(null));
        Node<Number,? extends Node<Number,?>> second = Objects.requireNonNull(create(42));
        System.out.println(pick(id(create(null)), null));
        System.out.println(maybe(true).value);
        System.out.println(first.value);
        System.out.println(second.value.intValue());
    }
}"#;
    assert_eq!(compare_program("nested-recursive-capture", source), b"node\nnull\nnull\n42\n");
}

#[test]
fn nested_factories_cannot_unify_independent_wildcards() {
    let source = r#"class Main {
    static class Node<V,N extends Node<V,N,Z>,Z> { Z value; }
    static <T> Node<T,?,? super T> lower(T t) { return null; }
    static <T> Node<T,?,?> any(T t) { return null; }
    static <T,S> Node<T,?,S> copy(Node<T,?,S> x, Node<T,?,S> y) {
        y.value = x.value;
        return y;
    }
    Node<Object,?,Object> result = copy(lower(null), any(1));
}"#;
    let w = Workspace::new("independent-node-captures");
    std::fs::write(w.0.join("Main.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).arg("Main.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn recursive_argument_with_a_fixed_self_type_selects_the_specific_overload() {
    let source = r#"package demo;
class Main {
    static class Node<T,N extends Node<T,N>> {}
    static class Leaf<T> extends Node<T,Leaf<T>> {}
    static <T> Node<T,? extends Leaf<T>> leaf(T v) { return new Leaf<T>(); }
    static <T> Node<T,?> node(T v) { return new Leaf<T>(); }
    static <T,N extends Node<T,N>> String pair(Node<T,N> a, Node<T,N> b) {
        return "specific";
    }
    static String pair(Object a, Object b) { return "fallback"; }
    static class Other<T> extends Node<T,Other<T>> {}
    static <T> Node<T,? extends Other<T>> other(T v) { return new Other<T>(); }
    static String mixed(boolean b) { return pair(leaf(1), b ? leaf(1) : other(1)); }
    static String nested(boolean b) { return pair(b ? b ? leaf(1) : null : null, b ? leaf(1) : other(1)); }
    public static void main(String[] args) {
        System.out.println(pair(leaf(1), leaf(2)));
        System.out.println(pair(node(1), node(2)));
        System.out.println(mixed(false));
        System.out.println(nested(false));
    }
}"#;
    assert_eq!(
        compare_program("recursive-self-type-pair", source),
        b"specific\nfallback\nfallback\nfallback\n"
    );

    // Fixing the first argument too early used to reject the fallback in
    // diagnostic mode when the second argument had incompatible branches.
    let w = Workspace::new("recursive-self-type-fallback");
    std::fs::write(w.0.join("Main.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0)
            .args(["-XDrawDiagnostics", "-d", ".", "Main.java"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let output = common::jdk("java").current_dir(&w.0)
            .args(["-cp", ".", "demo.Main"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"specific\nfallback\nfallback\nfallback\n");
    }

    // A concrete formal still requires an invariant type argument.
    let bad = source.replace("public static void main", r#"
    static <T> void direct(Node<T,Leaf<T>> n) {}
    void invalid() { direct(leaf(1)); }
    public static void main"#);
    // Two alternatives of a conditional or switch must agree on a single self type.
    let mixed = source.replace("public static void main", r#"
    static <T,N extends Node<T,N>> void same(Node<T,N> x, Node<T,N> y) {}
    static void invalid(boolean b) { same(b ? leaf(1) : other(1), null); }
    public static void main"#);
    let switch = mixed.replace(
        "b ? leaf(1) : other(1)",
        "switch (b ? 1 : 0) { case 1 -> leaf(1); default -> other(1); }",
    );
    let w = Workspace::new("invariant-recursive-parameter");
    for invalid in [bad, mixed, switch] {
        std::fs::write(w.0.join("Main.java"), invalid).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.current_dir(&w.0).arg("Main.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn recursive_wildcard_factory_shares_the_widened_argument_type() {
    let source = r#"package demo;
public class Main {
    static class Node<T,N extends Node<T,N>> {}
    static class Leaf<T> extends Node<T,Leaf<T>> {}
    static <T> Node<T,?> make(T value) { return new Leaf<T>(); }
    static <T> String pick(Node<T,? extends Node<T,?>> n, T value) { return "specific"; }
    static String pick(Object n, Object value) { return "fallback"; }
    static <T> String consume(Node<T,?> n, T value) { return "accepted"; }
    static <T,N extends Node<T,N>> String pair(Node<T,N> a, Node<T,N> b) { return "pair"; }
    static String pair(Object a, Object b) { return "other"; }
    static class Triple<T,N extends Triple<T,N,U>,U> {}
    static <T,U> Triple<T,?,U> make(T t, U u) { return null; }
    static <T,U> String bound(Triple<T,? extends Triple<T,?,U>,U> x,
                              Triple<T,? extends Triple<T,?,U>,U> y) { return "bound"; }
    static String bound(Object a, Object b) { return "other"; }
    static <T> T id(T v) { return v; }
    static <T,U> String repeated(Triple<T,? extends Triple<T,?,T>,U> n, T t, U u) { return "same"; }
    static String repeated(Object x, Object y, Object z) { return "other"; }
    public static void main(String[] args) {
        System.out.println(pick(make("abc"), 1));
        System.out.println(pick(make(null), null));
        System.out.println(consume(make("abc"), new Object()));
        Node<String,?> fixed = make("abc");
        System.out.println(pick(fixed, 1));
        System.out.println(pair(args.length == 0 ? make(1) : null, null));
        System.out.println(bound(make(1, null), make(1, null)));
        System.out.println(repeated(id(make(1, "s")), 1, "s"));
    }
}"#;
    assert_eq!(
        compare_program("recursive-widened-wildcard", source),
        b"specific\nspecific\naccepted\nfallback\npair\nbound\nother\n"
    );
}

#[test]
fn supplier_factory_confirms_a_recursive_self_type_from_another_argument() {
    let source = r#"package demo;
import java.util.function.Supplier;
public class Main {
    static class Node<T,N extends Node<T,N>> {}
    static class Leaf<T> extends Node<T,Leaf<T>> {}
    static class Other<T> extends Node<T,Other<T>> {}
    static <T> Node<T,? extends Leaf<T>> leaf(T v) { return new Leaf<T>(); }
    static <T> Node<T,? extends Other<T>> other(T v) { return new Other<T>(); }
    static <T,N extends Node<T,N>> String pair(Node<T,N> a, Supplier<Node<T,N>> b) {
        return b.get().getClass().getSimpleName();
    }
    static String pair(Object a, Supplier<?> b) { return "fallback"; }
    static <T,N extends Node<T,N>> String covariant(Node<T,N> a, Supplier<? extends Node<T,N>> b) {
        return b.get().getClass().getSimpleName();
    }
    interface Tag {}
    static class Tagged<T> extends Node<T,Tagged<T>> implements Tag {}
    static <T> Node<T,? extends Tagged<T>> tagged(T t) { return new Tagged<T>(); }
    static <T,N extends Node<T,N> & Tag> String bounded(Node<T,N> n, Supplier<Node<T,N>> b) {
        return b.get().getClass().getSimpleName();
    }
    static String bounded(Object a, Supplier<?> b) { return "fallback"; }
    public static void main(String[] args) {
        System.out.println(bounded(tagged(1), () -> tagged(2)));
        System.out.println(bounded(leaf(1), () -> leaf(2)));
        System.out.println(pair(leaf(1), () -> leaf(2)));
        System.out.println(covariant(leaf(1), () -> leaf(2)));
        System.out.println(pair(leaf(1), () -> other(2)));
        System.out.println(Main.<Integer,Leaf<Integer>>pair(new Leaf<>(), () -> leaf(2)));
    }
}"#;
    assert_eq!(
        compare_program("recursive-supplier-factory", source),
        b"Tagged\nfallback\nLeaf\nLeaf\nfallback\nfallback\n"
    );
    let w = Workspace::new("recursive-supplier-invariant");
    for invalid in [
        "Supplier<Node<Integer,Leaf<Integer>>> s = () -> leaf(1);",
        "static <T,N extends Node<T,N>> void check(Node<T,N> a, Node<T,N> b) {}
         void bad(boolean b) { check(b ? leaf(1) : other(1), null); }",
        "static <T,N extends Node<T,N>> void check(Node<T,N> a, Node<T,N> b) {}
         void bad(int i) { check(switch(i) { case 1 -> leaf(1); default -> other(1); }, null); }",
    ] {
        let source = source.replace("public static void main", &format!("{invalid} public static void main"));
        std::fs::write(w.0.join("Main.java"), source).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.current_dir(&w.0).arg("Main.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn conditional_factories_share_the_extends_bound_of_a_varargs_element() {
    // Reduced from Guava Futures.successfulAsList(...).get().
    let source = r#"package demo;
import java.util.*;
public class Main {
    record Box<T>(T get) {}
    static <T> Box<T> of(T t) { return new Box<>(t); }
    static <T> Box<T> copy(Box<T> b) { return b; }
    @SafeVarargs static <T> Box<List<T>> all(Box<? extends T>... items) {
        return new Box<>(Arrays.asList(items[0].get(), items[1].get()));
    }
    static <T> Box<List<T>> all(Iterable<? extends Box<? extends T>> items) { return null; }
    static Object values(boolean flag) {
        return all(flag ? of((Number) 2) : flag ? of((Number) 2) : of(1), copy(of(null))).get();
    }
    public static void main(String[] args) {
        System.out.println(values(true));
        System.out.println(values(false));
    }
}"#;
    assert_eq!(compare_program("conditional-factory-varargs", source), b"[2, null]\n[1, null]\n");
}

#[test]
fn wildcard_factory_arms_must_fit_a_fixed_overload_before_selection() {
    let source = r#"package demo;
public class Main {
    record Box<T>(T value) {}
    static <T> Box<T> of(T t) { return new Box<>(t); }
    static <T> Box<? extends T> upper(T t) { return of(t); }
    static <T> Box<? super T> lower(T t) { return of(t); }
    static Number read(Box<? extends Number> n) { return n.value(); }
    static String read(Object o) { return "fallback"; }
    static String sink(Box<? super Integer> n) { return "super"; }
    static String sink(Object n) { return "object"; }
    static Object third(boolean b) { return sink(b ? upper(1) : of(2)); }
    static Object first(boolean b) { return read(b ? of(1) : lower(1)); }
    static Object second(boolean b) { return read(b ? upper("x") : of(2)); }
    static Object valid(boolean b) { return read(b ? upper(3) : of(4)); }
    public static void main(String[] args) {
        System.out.println(first(true));
        System.out.println(second(false));
        System.out.println(third(true));
        System.out.println(valid(true));
    }
}"#;
    assert_eq!(
        compare_program("wildcard-factory-arm-overload", source),
        b"fallback\nfallback\nobject\n3\n"
    );
}

#[test]
fn forwarding_calls_keep_the_same_capture_of_a_branch_result() {
    let source = r#"package demo;
class Main {
    record Pair<A,B>(A a,B b) {}
    static <A,B> Pair<A,B> of(A a,B b) { return new Pair<>(a,b); }
    static <T> T id(T t) { return t; }
    static String pick(Pair<? extends Number,? extends String> v) { return "specific"; }
    static String pick(Object v) { return "object"; }
    static Object two(boolean flag) {
        return pick(id(id(flag ? of("a",1) : of(1,"q"))));
    }
    static Object three(int i) {
        return pick(id(id(id(switch (i) {
            case 0 -> of("a",1);
            default -> of(1,"q");
        }))));
    }
    public static void main(String[] args) {
        System.out.println(two(true));
        System.out.println(three(1));
        System.out.println(pick(id(id(args.length == 0 ? of(1,"a") : of(2L,"b")))));
    }
}"#;
    assert_eq!(
        compare_program("forwarded-branch-capture", source),
        b"object\nobject\nspecific\n"
    );
}

#[test]
fn forwarding_an_unbounded_branch_checks_its_wildcard_before_capture() {
    let source = r#"package demo;
class Main {
    record Box<T>(T value) {}
    static <T> T id(T t) { return t; }
    static <T> Box<T> of(T t) { return new Box<>(t); }
    static <T> Box<? super T> lower(T t) { return of(t); }
    static <T> Box<?> forget(Box<T> x) { return x; }
    static String read(Box<? extends String> x) { return x.value(); }
    static String read(Object x) { return "fallback"; }
    static Object test(boolean flag) { return read(id(id(flag ? lower(1) : lower(1L)))); }
    static Object nested(boolean flag) { return read(id(id(id(flag ? lower(1L) : of(1L))))); }
    public static void main(String[] args) {
        System.out.println(test(true));
        System.out.println(nested(false));
    }
}"#;
    assert_eq!(
        compare_program("unbounded-forwarded-branch", source),
        b"fallback\nfallback\n"
    );
    let w = Workspace::new("invariant-forwarded-branch");
    std::fs::write(w.0.join("Main.java"), source.replace("read(id(id(flag", "read(forget(id(flag")).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).arg("Main.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn forwarded_lower_wildcards_preserve_the_selected_overload() {
    let source = r#"package demo;
class Main {
    record Box<T>(T value) {}
    static <T> Box<? super T> lower(T t) { return new Box<>(t); }
    static <T> T id(T x) { return x; }
    @SafeVarargs
    static <T extends Box<?>> T first(T... xs) { return xs[0]; }
    static String pick(Box<? super Integer> x) { return "integer"; }
    static String pick(Object x) { return "object"; }
    static Object direct(boolean flag) { return pick(id(id(flag ? lower(1L) : lower("x")))); }
    static Object array(boolean flag) { return pick(id(first(flag ? lower(1L) : lower("x")))); }
    static Object fixed(boolean flag) { return pick(id(id(flag ? lower(1) : lower(1)))); }
    public static void main(String[] args) {
        System.out.println(direct(true));
        System.out.println(array(false));
        System.out.println(fixed(true));
    }
}"#;
    assert_eq!(
        compare_program("lower-wildcard-overload", source),
        b"integer\ninteger\nobject\n"
    );
}

#[test]
fn an_empty_diamond_shares_a_wildcard_branch_capture_in_an_invariant_formal() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static class Items<T extends Number> extends ArrayList<T> {}
    static <T extends Number> List<T> copy(List<T> xs) { return xs; }
    static <T extends Number> List<T> copy(Collection<T> xs) { throw new AssertionError(); }
    static List<? extends Integer> choose(boolean flag, List<? extends Integer> xs) {
        return copy(flag ? new Items<>() : xs);
    }
    static List<? extends Integer> pick(int n, List<? extends Integer> xs) {
        return copy(switch (n) { case 0 -> xs; default -> new ArrayList<>(); });
    }
    public static void main(String[] args) {
        List<Integer> xs = List.of(7);
        System.out.println(choose(true, xs));
        System.out.println(choose(false, xs));
        System.out.println(pick(0, xs));
        System.out.println(pick(1, xs));
    }
}"#;
    assert_eq!(compare_program("diamond-wildcard-branch", source), b"[]\n[7]\n[7]\n[]\n");
}

#[test]
fn raw_branches_give_no_bounds_beside_a_wildcard_branch() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <T> List<T> same(List<T> xs) { return xs; }
    static <T> T last(List<T> xs, List<T> ys) { return ys.get(0); }
    static <K> int size(Map<K, String> m) { return m.size(); }
    @SuppressWarnings({"rawtypes", "unchecked"})
    static void m(boolean b, int n, List raw, List<? extends Number> xs, ArrayList<? super Integer> ys, Map map, Map<? extends Number, String> typed) {
        System.out.println(same(b ? raw : xs));
        System.out.println(last((b ? raw : b ? xs : raw), raw) + "" + last(b ? raw : raw, b ? raw : xs));
        System.out.println(same((switch (n) { case 0 -> raw; default -> ys; })));
        List<? extends String> strings = same(b ? xs : raw);
        System.out.println(size(b ? map : typed) + strings.size());
    }
    public static void main(String[] args) {
        m(true, 1, List.of("a"), List.of(1), new ArrayList<>(List.of(2)), Map.of(), Map.of(1, "b"));
    }
}"#;
    assert_eq!(compare_program("raw-wildcard-branches", source), b"[a]\naa\n[2]\n1\n");
    for line in ["last(b ? raw : xs, ys);", "last(xs, b ? raw : xs);", "List<String> l = same(b ? null : xs);"] {
        let source = format!(r#"import java.util.*;
class Main {{
    static <T> List<T> same(List<T> xs) {{ return xs; }}
    static <T> T last(List<T> xs, List<T> ys) {{ return ys.get(0); }}
    static void m(boolean b, List raw, List<? extends Number> xs, List<? super Integer> ys) {{ {line} }}
}}"#);
        let w = Workspace::new("wildcard-branch-captures");
        let file = w.0.join("Main.java");
        std::fs::write(&file, &source).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{line}");
        }
    }
}

#[test]
fn an_argument_for_a_bare_variable_joins_an_empty_diamond_and_a_wildcard_branch() {
    let source = r#"package demo;
import java.util.*;
import java.util.concurrent.*;
import java.util.stream.*;
class Main {
    @SuppressWarnings({"rawtypes", "unchecked"})
    static void m(boolean b, int n, List raw, List<?> any, List<? extends Number> xs, List<String> ls, Map<String, Integer> map) {
        System.out.println(Optional.of(b ? new ArrayList<>() : ls).orElseGet(() -> List.of("a")));
        System.out.println(Stream.of(b ? new ArrayList<>() : ls).reduce(ls, (x, y) -> ls));
        System.out.println(Optional.of(switch (n) { case 1 -> new HashMap<>(); default -> map; }).orElse(Map.of("a", 1)));
        System.out.println(Optional.of(b ? raw : xs).orElse(ls));
        System.out.println(CompletableFuture.completedFuture(b ? List.of() : ls).exceptionally(t -> ls).join());
        var kept = Optional.of(b ? null : any);
        System.out.println(kept.map(List::size).orElse(0));
    }
    public static void main(String[] args) {
        m(false, 2, List.of(3), List.of(4), List.of(1), List.of("b"), Map.of("c", 2));
    }
}"#;
    assert_eq!(compare_program("bare-variable-branches", source), b"[b]\n[b]\n{c=2}\n[1]\n[b]\n1\n");
    let diagnostics = compare_diagnostics(
        "bare-variable-branches-errors",
        &[("T.java", r#"import java.util.*;
class T {
    void m(boolean b, List<?> any, List<String> ls) {
        Optional.of(b ? null : any).orElse(ls);
        List<String> l = Optional.of(b ? new ArrayList<>() : any).get();
    }
}"#)],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err").count(), 2, "{diagnostics}");
}

#[test]
fn an_empty_diamond_cannot_narrow_a_sibling_capture() {
    let source = r#"import java.util.*;
class Main {
    static class Narrow<T extends Integer> extends ArrayList<T> {}
    static <T extends Number> List<T> copy(List<T> xs) { return xs; }
    static List<? extends Number> pick(boolean b, List<? extends Number> xs) {
        return copy(b ? new Narrow<>() : xs);
    }
}"#;
    let w = Workspace::new("diamond-capture-bounds");
    let file = w.0.join("Main.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
    }
}

#[test]
fn a_lower_bounded_branch_still_allows_writes_through_the_result() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <T> List<T> copy(List<T> xs) { return xs; }
    static List<? super Integer> choose(boolean flag, List<? super Integer> xs) {
        return copy(flag ? new ArrayList<>() : xs);
    }
    public static void main(String[] args) {
        List<Number> xs = new ArrayList<>();
        choose(true, xs).add(1);
        choose(false, xs).add(42);
        System.out.println(xs);
    }
}"#;
    assert_eq!(compare_program("lower-bounded-branch", source), b"[42]\n");
}

#[test]
fn a_sibling_argument_can_write_to_a_lower_bounded_branch() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <T> List<T> append(List<T> xs, T value) { xs.add(value); return xs; }
    static List<? super Integer> choose(boolean flag, List<? super Integer> xs) {
        return append(flag ? new ArrayList<>() : xs, 1);
    }
    public static void main(String[] args) {
        List<Number> xs = new ArrayList<>();
        choose(false, xs).add(42);
        System.out.println(xs);
    }
}"#;
    assert_eq!(compare_program("lower-bounded-sibling", source), b"[1, 42]\n");
}

#[test]
fn invariant_result_fixes_the_target_of_repeated_varargs_callbacks() {
    let args = vec!["() -> 1, Main::value"; 128].join(", ");
    let source = format!(r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {{
    static int value() {{ return 2; }}
    static String value(String s) {{ return s; }}
    public static void main(String[] args) {{
        List<Supplier<Integer>> items = Arrays.asList({args});
        int sum = 0;
        for (Supplier<Integer> item : items) sum += item.get();
        System.out.println(sum);
    }}
}}"#);
    assert_eq!(compare_program("invariant-varargs-callbacks", &source), b"384\n");
}

#[test]
fn nested_calls_retry_varargs_after_a_fixed_arity_bound_conflict() {
    let mut chain = String::from("first");
    for _ in 0..5 {
        chain = format!("choose(flag ? {chain} : second, second)");
    }
    let source = format!(r#"package demo;
class Main {{
    record Box<T>(T value) {{}}
    static <T> Box<T> choose(T first, T... rest) {{ return new Box<>(first); }}
    static <T> Box<T> choose(Box<T> box, T value) {{ return new Box<>(value); }}
    static <T> Box<T> choose(Box<T> box, Box<?>... rest) {{ return box; }}
    static int test(boolean flag) {{
        Box<Integer> first = new Box<>(1);
        Box<Integer> second = new Box<>(2);
        Box<Integer> result = {chain};
        return result.value();
    }}
    public static void main(String[] args) {{
        System.out.println(test(true) + " " + test(false));
    }}
}}"#);
    assert_eq!(compare_program("retry-varargs-after-conflict", &source), b"1 2\n");
}

#[test]
fn a_nested_varargs_choice_can_make_the_outer_call_fixed_arity() {
    let source = r#"package demo;
class Main {
    record Box<T>(T value) {}
    static <T> Box<T> choose(T first, T... rest) {
        System.out.print("V");
        return new Box<>(first);
    }
    static <T> Box<T> choose(Box<T> box, T value) {
        System.out.print("F");
        return box;
    }
    static <T> Box<T> choose(Box<T> box, Box<?>... rest) {
        System.out.print("B");
        return box;
    }
    static Object test(boolean flag) {
        Box<Integer> n = new Box<>(1);
        Box<String> s = new Box<>("s");
        return choose(choose(flag ? s : n, n), "x");
    }
    public static void main(String[] args) {
        System.out.println(test(true));
        System.out.println(test(false));
    }
}"#;
    assert_eq!(compare_program("nested-arity", source),
        b"VFBox[value=Box[value=s]]\nVFBox[value=Box[value=1]]\n");
}

#[test]
fn rechecking_a_lambda_preserves_the_captured_argument_in_its_result() {
    let source = r#"package demo;
import java.util.function.Supplier;
class Main {
    record Box<T>(T value) {}
    static <T> Box<T> box(T t) { return new Box<>(t); }
    static <T> T read(Box<T> b) { return b.value(); }
    static <T> T get(Supplier<T> s) { return s.get(); }
    static Object test(Box<? extends Number> b) {
        return get(() -> box(read(b)));
    }
    public static void main(String[] args) {
        System.out.println(test(new Box<>(1)));
    }
}"#;
    assert_eq!(compare_program("lambda-return-capture", source), b"Box[value=1]\n");
}

#[test]
fn nested_branches_share_a_concrete_parameterization_until_an_argument_changes() {
    let mut nested = String::from("n");
    for _ in 0..8 {
        nested = format!("id(flag ? {nested} : n)");
    }
    let source = format!(r#"package demo;
class Main {{
    record Field<T>(T value) {{}}
    static <T> T id(T x) {{ return x; }}
    static <T> T first(T x, T y) {{ return x; }}
    static String pick(Field<Integer> f) {{ return "integer"; }}
    static String pick(Object o) {{ return "object"; }}
    public static void main(String[] args) {{
        boolean flag = args.length == 0;
        Field<Integer> n = new Field<>(1);
        Field<String> s = new Field<>("s");
        System.out.println(pick({nested}));
        System.out.println(pick(first({nested}, s)));
    }}
}}"#);
    assert_eq!(compare_program("common-parameterized-lower", &source), b"integer\nobject\n");
}

#[test]
fn linked_equalities_in_nested_calls_keep_the_innermost_type_constraint() {
    let mut nested = String::from("n");
    for _ in 0..12 {
        nested = format!("choose({nested}, n)");
    }
    let source = format!(r#"package demo;
class Main {{
    record Field<T>(T value) {{}}
    static <T> Field<T> choose(Field<T> a, Field<T> b) {{ return a; }}
    static <T> String pick(Field<T> a, Field<T> b) {{ return "same"; }}
    static String pick(Object a, Object b) {{ return "different"; }}
    public static void main(String[] args) {{
        Field<Integer> n = new Field<>(1);
        Field<String> s = new Field<>("s");
        System.out.println(pick({nested}, n));
        System.out.println(pick({nested}, s));
    }}
}}"#);
    assert_eq!(compare_program("linked-equalities", &source), b"same\ndifferent\n");
}

#[test]
fn unchecked_calls_contribute_their_erased_result_but_checked_wrappers_do_not() {
    let source = r#"package demo;
import java.util.function.Supplier;
class Main {
    record Box<T>(T value) {}
    static <T> Box<T> both(Box<T> a, Box<T> b) { return a; }
    static <T> Box<T> wrap(T t) { return new Box<>(t); }
    static <T> Box<T> from(Box<T> a, Supplier<T> s) { return wrap(s.get()); }
    static <T> T read(Box<T> a) { return a.value(); }
    static String pick(Object x) { return "object"; }
    static String pick(Box<Integer> x) { return "box"; }
    public static void main(String[] args) {
        Box<String> s = wrap("s");
        Box raw = wrap(1);
        System.out.println(pick(both(s, raw)));
        System.out.println(pick(both(both(s, raw), s)));
        System.out.println(pick(from(both(s, raw), () -> read(raw))));
        System.out.println(pick(wrap(args.length == 0 ? both(s, raw) : s)));
    }
}"#;
    assert_eq!(compare_program("unchecked-nested-erasure", source), b"box\nbox\nbox\nobject\n");
}

#[test]
fn unchecked_branch_keeps_a_sibling_varargs_array_independent_of_the_target() {
    let source = r#"package demo;
class Main {
    record Field<T>(T value) {}
    static <T> Field<T> both(Field<T> a, Field<T> b) { return a; }
    static <A,T> Field<T> other(Field<A> a, Field<T> b) { return b; }
    static <A,T> Field<T> empty(Field<A> a, T... rest) {
        System.out.println(rest.getClass().getComponentType());
        return null;
    }
    static <T> Field<T> src(T... args) {
        Object[] array = args;
        array[0] = "str";
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(Field<Integer> x) { return "field"; }
    public static void main(String[] args) {
        Field<Integer> n = new Field<>(1);
        Field<String> s = new Field<>("s");
        Field raw = n;
        System.out.println(pick(other(args.length == 0 ? both(s, raw) : n, src(null, null))));
        System.out.println(pick(empty(args.length == 0 ? both(s, raw) : n)));
    }
}"#;
    assert_eq!(compare_program("unchecked-branch-array", source), b"field\nclass java.lang.Object\nfield\n");
}

#[test]
fn inner_method_reference_keeps_the_target_of_the_enclosing_call() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.Function;
class Main<T> {
    class Node {
        List<Node> children = new ArrayList<>();
        Iterator<T> values() {
            return flatMap(children.iterator(), Node::values);
        }
    }
    static <K,V> Iterator<V> flatMap(Iterator<? extends K> in, Function<K,Iterator<? extends V>> f) {
        return Collections.emptyIterator();
    }
    public static void main(String[] args) {
        System.out.println(new Main<String>().new Node().values().hasNext());
    }
}"#;
    assert_eq!(compare_program("inner-reference-target", source), b"false\n");
}

#[test]
fn unchecked_lambda_result_does_not_narrow_the_varargs_array() {
    let source = r#"package demo;
import java.util.function.Supplier;
class Main {
    record Box<T>(T value) {}
    static <T> Box<T> both(Box<T> a, Box<T> b) { return a; }
    static <T> Box<T> rep(Supplier<Box<T>> f, T... rest) {
        System.out.println(rest.getClass().getComponentType());
        return f.get();
    }
    public static void main(String[] args) {
        Box<Object> s = new Box<>("s");
        Box raw = new Box<>(1);
        Box<Integer> a = rep(() -> both(s, raw), null, null);
        Box<Integer> b = rep(() -> new Box<>(1), null, null);
    }
}"#;
    assert_eq!(compare_program("unchecked-lambda-array", source),
        b"class java.lang.Object\nclass java.lang.Integer\n");
}

#[test]
fn an_unchecked_result_variable_is_erased_after_instantiation() {
    let source = r#"package demo;
class Main {
    record Box<T>(T value) {}
    static <T> T id(T t) { return t; }
    static <T> T get(Box<T> a, T t) { return t; }
    static <A,T> Box<T> other(Box<A> a, Box<T> b) { return b; }
    static <T> Box<T> empty(T... args) { return null; }
    static String pick(Box<Integer> x) { return "box"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        Box raw = new Box<>(1);
        Box<String> s = new Box<>("s");
        System.out.println(pick(id(get(raw, s))));
        System.out.println(pick(id(other(raw, args.length == 0 ? empty() : null))));
        System.out.println(pick(id(get(new Box<>(s), s))));
    }
}"#;
    assert_eq!(compare_program("unchecked-result-variable", source), b"box\nbox\nobject\n");
}

#[test]
fn erased_diamond_result_flows_through_a_supplier() {
    let source = r#"package demo;
import java.util.function.Supplier;
class Main {
    static class Base<T> { Base(T x) {} }
    static class Sub<T> extends Base<T> { Sub(T x) { super(x); } }
    static <A,T> T value(Base<A> a, T t) { return t; }
    static <T> T source(Supplier<T> s) { return s.get(); }
    static String pick(Base<Integer> x) { return "base"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        Base raw = new Sub<>(1);
        System.out.println(pick(source(() -> value(raw, new Sub<>("s")))));
        System.out.println(pick(source(() -> value(new Sub<>(1), new Sub<>("s")))));
    }
}"#;
    assert_eq!(compare_program("erased-diamond-supplier", source), b"base\nobject\n");
}

#[test]
fn a_raw_forwarded_result_can_share_a_formal_with_a_typed_sibling() {
    let source = r#"package demo;
class Main {
    interface Mark<T> {}
    static class A<T> implements Mark<T> {}
    static class B<T> extends A<T> {}
    static <X,T> T raw(A<X> a, T b) { return b; }
    static <T> T id(T x) { return x; }
    static <T> String tie(Mark<T> i, Mark<T> j) { return "typed"; }
    static String tie(Object i, Object j) { return "object"; }
    public static void main(String[] args) {
        B<Integer> n = new B<>();
        A<String> s = new A<>();
        A r = n;
        System.out.println(tie(id(raw(r, args.length == 0 ? s : n)), n));
        System.out.println(tie(id(raw(n, s)), n));
    }
}"#;
    assert_eq!(compare_program("raw-forwarded-sibling", source), b"typed\nobject\n");
}

#[test]
fn imported_overloads_keep_literal_types_separate_in_nested_calls() {
    let source = r#"package demo;
import static demo.Picks.pick;
class Picks {
    static String pick(int x) { return "I"; }
    static String pick(long x) { return "J"; }
    static String pick(float x) { return "F"; }
    static String pick(double x) { return "D"; }
    static String pick(char x) { return "C"; }
    static String pick(boolean x) { return "Z"; }
    static String pick(String x) { return "S"; }
    static String pick(Object x) { return "O"; }
}
class Main {
    static <T> T id(T x) { return x; }
    public static void main(String[] args) {
        String[] tags = {
            id(pick(1)), id(pick(1L)), id(pick(1f)), id(pick(1d)), id(pick('a')),
            id(pick(true)), id(pick("s")), id(pick(null)), id(pick(new Object())),
            id(pick(2L)), id(pick(2)), id(pick(false)), id(pick(2d)), id(pick(2f))
        };
        System.out.println(String.join("", tags));
    }
}"#;
    assert_eq!(compare_program("imported-overload-literals", source), b"IJFDCZSSOJIZDF\n");
}

#[test]
fn nested_constructor_branches_keep_the_selected_overload_at_each_level() {
    let depth = 22;
    let mut nested = String::from("b.t");
    for _ in 0..depth {
        nested = format!("new K(c ? {nested} : b.t)");
    }
    let source = format!(r#"package demo;
class Main {{
    static class Box<T> {{ T t; }}
    static class K {{
        K(Object x) {{ System.out.print("O"); }}
        K(Integer x) {{ System.out.print("I"); }}
        K(String x) {{ System.out.print("S"); }}
    }}
    static Object test(boolean c, Box<? extends Integer> b) {{
        return {nested};
    }}
    public static void main(String[] args) {{
        test(true, new Box<Integer>());
        test(false, new Box<Integer>());
    }}
}}"#);
    let expected = format!("I{}", "O".repeat(depth));
    assert_eq!(compare_program("nested-constructor-branches", &source), expected.as_bytes());
}

#[test]
fn overloaded_calls_in_nested_branches_keep_their_argument_types() {
    let mut nested = String::from("b.t");
    for _ in 0..8 {
        nested = format!("pick(c ? {nested} : b.t)");
    }
    let source = format!(r#"package demo;
class Main {{
    static class Box<T> {{ T t; }}
    static Main pick(Object x) {{ System.out.print("O"); return null; }}
    static Main pick(Integer x) {{ System.out.print("I"); return null; }}
    static Main pick(String x) {{ System.out.print("S"); return null; }}
    static Object test(boolean c, Box<? extends Integer> b) {{
        return {nested};
    }}
    public static void main(String[] args) {{
        test(true, new Box<Integer>());
        test(false, new Box<Integer>());
    }}
}}"#);
    assert_eq!(compare_program("nested-call-branches", &source), b"IOOOOOOOO");
}

#[test]
fn unchecked_supplier_results_do_not_reify_varargs_from_the_return_target() {
    let source = r#"package demo;
import java.util.function.*;
class Main {
    record Box<T>(T value) {}
    static <T> Box<T> empty() { return null; }
    static Box raw() { return new Box<>(1); }
    static Box raw(int n) { return new Box<>(n); }
    static Box from(Object x) { return new Box<>(x); }
    static Box<Integer> from(Integer x) { return new Box<>(x); }
    static <T> Box<T> duo(Supplier<Box<T>> a, Supplier<Box<T>> b, T... rest) {
        System.out.println(rest.getClass().getComponentType().getSimpleName());
        return null;
    }
    static <T> Box<T> apply(Function<T, Box<T>> f, T... rest) {
        System.out.println(rest.getClass().getComponentType().getSimpleName());
        return null;
    }
    public static void main(String[] args) {
        Box<Integer> a = duo(Main::empty, Main::raw, null, null);
        Box<Integer> b = duo(Main::raw, Main::empty);
        Box<Integer> c = duo(Main::empty, Main::empty);
        Box<Integer> d = apply(Main::from);
    }
}"#;
    assert_eq!(
        compare_program("unchecked-supplier-varargs", source),
        b"Object\nObject\nInteger\nInteger\n"
    );
}

#[test]
fn lower_bounded_branch_preserves_the_inferred_varargs_component() {
    let source = r#"package demo;
class Main {
    record Box<T>(T value) {}
    static <T> Box<T> down(Box<? super T> input, T... rest) {
        System.out.println(rest.getClass().getComponentType().getSimpleName());
        return null;
    }
    static String down(String input, String... rest) { return "unused"; }
    static Object select(boolean flag, Box<Integer> n) {
        return down(flag ? n : null);
    }
    static Object choose(int i, Box<Integer> n) {
        return down(switch (i) { case 0 -> n; default -> new Box<>(2); });
    }
    public static void main(String[] args) {
        select(true, new Box<>(1));
        choose(1, new Box<>(1));
    }
}"#;
    assert_eq!(compare_program("lower-bound-branch-array", source), b"Integer\nInteger\n");
}

#[test]
fn deferred_unchecked_lambda_keeps_the_target_used_to_infer_its_input() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    record Box<T>(T value) {}
    static Box raw(Object x) { return new Box<>(x); }
    static <T> Box<T> call(Function<T, Box<T>> f, T... rest) {
        System.out.println(rest.getClass().getComponentType().getSimpleName());
        return null;
    }
    public static void main(String[] args) {
        Box<Integer> a = call(x -> raw(x));
        Box<String> b = call(x -> raw(x), null, null);
        Box<Integer> c = call(Main::raw);
    }
}"#;
    assert_eq!(
        compare_program("unchecked-lambda-input", source),
        b"Integer\nString\nObject\n"
    );
}

#[test]
fn unchecked_callback_inputs_respect_target_dependent_overload_lookup() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    record Box<T>(T value) {}
    static <T> Box<T> empty(Object x) { return null; }
    static Box direct(Object x) { return new Box<>(1); }
    static Box raw(Object x) { return direct(x); }
    static Box<Integer> raw(Integer x) { return new Box<>(x); }
    static <T> Box<T> exact(Function<T, Box<T>> f, Function<T, Box<T>> g, T... rest) {
        System.out.println(rest.getClass().getComponentType().getSimpleName());
        return null;
    }
    static <T> Box<T> fixed(Function<Object, Box<T>> f, T... rest) {
        System.out.println(rest.getClass().getComponentType().getSimpleName());
        return null;
    }
    public static void main(String[] args) {
        Box<Integer> a = exact(Main::empty, Main::direct);
        Box<Integer> b = exact(Main::empty, Main::raw);
        Box<Integer> c = fixed(Main::raw);
        Box<Integer> d = fixed(x -> raw(x));
    }
}"#;
    assert_eq!(
        compare_program("unchecked-callback-inputs", source),
        b"Object\nInteger\nObject\nObject\n"
    );
}

#[test]
fn target_conflicts_precede_unchecked_results_of_deferred_callbacks() {
    let source = r#"import java.util.function.Function;
class Bad {
    record Box<T>(T value) {}
    static Box raw(Object x) { return new Box<>(x); }
    static Box<String> raw(String x) { return new Box<>(x); }
    static <T> Box<T> call(Function<T, Box<T>> f, T... rest) { return null; }
    static <T> Box<T> fixed(Function<Object, Box<T>> f, T... rest) { return null; }
    static <T> Box<T> pair(Function<T, Box<T>> f, T second) { return null; }
    void test() {
        Box<String> a = call(x -> raw(x), 1, 2);
        Box<String> b = call(Bad::raw, 1, 2);
        Box<String> c = fixed(x -> raw(x), 1, 2);
        Box<String> d = fixed(Bad::raw, 1, 2);
        Box<String> e = pair(x -> raw(x), 1);
    }
}"#;
    let errors = compare_diagnostics("early-callback-bounds", &[("Bad.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.bounds").count(), 3);
}

#[test]
fn unchecked_method_reference_results_preserve_the_varargs_component() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    record Box<T>(T value) {}
    static Box raw(Object x) { return new Box<>(x); }
    static Box<Integer> raw(Integer x) { return new Box<>(x); }
    static Box direct(Object x) { return raw(x); }
    static <T> Box<T> fixed(Function<T, Box<String>> f, T... rest) {
        System.out.println(rest.getClass().getComponentType().getSimpleName());
        return null;
    }
    static <A,T> Box<T> generic(Function<T, Box<A>> f, T... rest) {
        System.out.println(rest.getClass().getComponentType().getSimpleName());
        return null;
    }
    public static void main(String[] args) {
        Box<Integer> a = fixed(Main::direct);
        Box<String> b = generic(Main::raw);
        Box<Integer> c = generic(Main::raw);
    }
}"#;
    assert_eq!(
        compare_program("reference-varargs-component", source),
        b"Object\nString\nInteger\n"
    );
}

#[test]
fn unchecked_callback_results_still_erase_after_wildcard_instantiation() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    record Box<T>(T value) {}
    interface Reader<T> { Box<? extends T> read(T x); }
    static Box raw(Object x) { return new Box<>(x); }
    static <T> Box<T> read(Reader<T> fn, T... rest) { return null; }
    static <T> Box<T> fixed(Function<Object, Box<? extends T>> fn, T... rest) { return null; }
    static String pick(Box<Integer> x) { return "integer"; }
    static String pick(Object x) { return "object"; }
    public static void main(String[] args) {
        System.out.println(pick(read(Main::raw)));
        System.out.println(pick(fixed(x -> raw(x))));
        System.out.println(pick(fixed(Main::raw)));
    }
}"#;
    assert_eq!(
        compare_program("callback-wildcard-overload", source),
        b"integer\ninteger\ninteger\n"
    );
}

#[test]
fn unchecked_callback_results_at_any_varargs_position_erase_the_result() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    record Box<T>(T value) {}
    static Box raw(Object x) { return new Box<>(x); }
    static String pick(Box<Integer> x) { return "integer"; }
    static String pick(Object x) { return "object"; }
    static <T> Box<T> several(Function<Object, Box<? extends T>>... fs) { return null; }
    public static void main(String[] args) {
        Box<Integer> a = several(x -> { return raw(x); });
        System.out.println(pick(several(x -> null, Main::raw)));
        System.out.println(pick(several(Main::raw, x -> null)));
    }
}"#;
    assert_eq!(
        compare_program("callback-varargs-overload", source),
        b"integer\ninteger\n"
    );
}

#[test]
fn repeated_resolved_bounds_keep_the_last_distinct_constraint() {
    let mut params = String::new();
    let mut formals = String::new();
    let mut args = String::new();
    for i in 0..24 {
        params.push_str(&format!(", X{i} extends T"));
        formals.push_str(&format!(", X{i} x{i}"));
        args.push_str(", 1");
    }
    let source = format!(r#"package demo;
class Main {{
    static <T{params}, Y extends T> T first(T a{formals}, Y y) {{ return a; }}
    static String pick(Integer i) {{ return "integer"; }}
    static String pick(Number n) {{ return "number"; }}
    public static void main(String[] args) {{
        System.out.println(pick(first(0{args}, 2)));
        System.out.println(pick(first(0{args}, 2L)));
    }}
}}"#);
    assert_eq!(
        compare_program("repeated-resolved-bounds", &source),
        b"integer\nnumber\n"
    );
}

#[test]
fn repeated_t_in_a_type_parameter_does_not_hide_a_poly_invocation() {
    let source = r#"package demo;
import java.util.function.Supplier;
public class Main {
    static <TT extends Comparable<TT>> TT value() { return null; }
    static <TT> TT get(Supplier<TT> f) { return f.get(); }
    static String pick(Object x) { return "object"; }
    static String pick(Comparable<?> x) { return "comparable"; }
    public static void main(String[] args) {
        System.out.println(pick(get(() -> value())));
    }
}"#;
    assert_eq!(compare_program("repeated-t-poly", source), b"comparable\n");
}

#[test]
fn nested_covariant_calls_keep_fixed_and_widened_element_types() {
    let mut source = r#"package demo;
import java.util.stream.Stream;
public class Main {
    static Stream<Integer> one() { return Stream.of(1); }
    public static void main(String[] args) {
        var ints = INTS;
        System.out.println(ints.reduce(0, Integer::sum));
        Stream<Number> mixed = MIXED;
        System.out.println(mixed.mapToDouble(Number::doubleValue).sum());
    }
}"#.to_owned();
    for (key, leaf) in [("INTS", "one()"), ("MIXED", "Stream.of(0.5)")] {
        let nested = format!("{}{}{}", "Stream.concat(one(), ".repeat(24), leaf, ")".repeat(24));
        source = source.replace(key, &nested);
    }
    assert_eq!(compare_program("nested-covariant", &source), b"25\n24.5\n");
}

#[test]
fn nested_calls_mix_deferred_lambdas_and_exact_references() {
    let source = r#"package demo;
import java.util.function.Function;
import static java.util.Objects.requireNonNullElseGet;
public class Main {
    static <T> T apply(T x, Function<T,T> f) { return f.apply(x); }
    static String pick(String s) { return s; }
    static String pick(Object o) { return "object"; }
    public static void main(String[] args) {
        String s = null;
        System.out.println(pick(apply(CHAIN, String::trim)));
        System.out.println(pick(apply(apply("ok", x -> x), (String x) -> x + "!")));
    }
}"#;
    let nested = format!("{}s{}", "requireNonNullElseGet(".repeat(20), ", () -> \" ok \")".repeat(20));
    assert_eq!(compare_program("nested-deferred", &source.replace("CHAIN", &nested)), b"ok\nok!\n");
}

#[test]
fn nested_callbacks_follow_dependencies_before_choosing_an_overload() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <T,R> R apply(Function<T,R> fn, T value) { return fn.apply(value); }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "string"; }
    public static void main(String[] args) {
        var result = apply(n -> n.substring(1),
                     apply(n -> n.toString(),
                     apply(n -> n + 20,
                     apply(n -> n * 2,
                     apply(n -> n.length(), "hello")))));
        System.out.println(pick(result) + result);
    }
}"#;
    let output = compare_program("nested-callback-dependencies", source);
    assert_eq!(output, b"string0\n");
}

#[test]
fn branch_lambdas_resolve_before_the_callbacks_that_consume_their_results() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <A,B,C> C forward(A x, Function<A,B> f, Function<B,C> g) {
        return g.apply(f.apply(x));
    }
    static <A,B,C> C reverse(A x, Function<B,C> g, Function<A,B> f) {
        return g.apply(f.apply(x));
    }
    public static void main(String[] args) {
        boolean b = args.length == 0;
        Object x = forward("a", b ? s -> s.trim() : s -> s.toString(), t -> t + 1);
        Object y = reverse("abc", b ? t -> t + 1 : t -> t + 2,
            switch (args.length) { case 0 -> s -> s.length(); default -> s -> s.indexOf('a'); });
        System.out.println(x + ":" + y);
    }
}"#;
    let output = compare_program("branch-callback-order", source);
    assert_eq!(output, b"a1:4\n");
}

#[test]
fn wildcard_child_must_satisfy_the_substituted_generic_parent() {
    let source = r#"package demo;
import java.util.*;
import java.util.stream.*;
class Main {
    static <T,C extends Collection<T>> C free() { return null; }
    static <T,C extends Collection<T>> C from(T x, C c) { return c; }
    static <S> String pass(S s) { return pick(from(s, null)); }
    static String pick(Object x) { return "object"; }
    static String pick(List<?> x) { return "list"; }
    static String exact(Object x) { return "object"; }
    static String exact(List<String> x) { return "strings"; }
    static String numbers(Object x) { return "object"; }
    static String numbers(Set<? extends Number> x) { return "numbers"; }
    public static void main(String[] args) {
        System.out.println(pick(free()));
        System.out.println(pass(null));
        System.out.println(pick(Stream.of("x").collect(Collectors.toCollection(ArrayList::new))));
        System.out.println(pick(Stream.of("x").collect(Collectors.toCollection(() -> new ArrayList<>()))));
        System.out.println(exact(Stream.of("x").collect(Collectors.toCollection(ArrayList::new))));
        System.out.println(numbers(Stream.of("x").collect(Collectors.toCollection(HashSet::new))));
    }
}"#;
    let output = compare_program("substituted-wildcard-parent", source);
    assert_eq!(output, b"object\nobject\nobject\nlist\nstrings\nobject\n");
}

#[test]
fn collector_result_must_satisfy_wildcard_targets_on_the_same_type_and_its_parents() {
    let source = r#"package demo;
import java.util.*;
import java.util.stream.*;
class Main {
    static String pick(Object x) { return "object"; }
    static String pick(Collection<? super String> x) { return "strings"; }
    static String read(Object x) { return "object"; }
    static String read(Iterable<? extends Number> x) { return "numbers"; }
    static <T,C extends List<? extends T>> C free() { return null; }
    static String take(Object x) { return "object"; }
    static String take(List<? extends Number> x) { return "list"; }
    public static void main(String[] args) {
        System.out.println(pick(Stream.of(1).collect(Collectors.toCollection(HashSet::new))));
        System.out.println(pick(Stream.of(1).collect(Collectors.toCollection(() -> new HashSet<>()))));
        System.out.println(read(Stream.of("x").collect(Collectors.toCollection(ArrayList::new))));
        System.out.println(read(Stream.of(1).collect(Collectors.toCollection(ArrayList::new))));
        System.out.println(take(free()));
    }
}"#;
    let output = compare_program("wildcard-collector-target", source);
    assert_eq!(output, b"object\nstrings\nobject\nnumbers\nlist\n");
}

#[test]
fn recursive_lambda_conditional_matches_javac_acceptance_in_both_modes() {
    let source = r#"import java.util.function.BiFunction;
class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, BiFunction<U,V,V> f) { return null; }
    static void pick(Object x) {}
    static void pick(Number x) {}
    void test(boolean b) { pick(call(value(), (x,y) -> b ? null : id(ARG))); }
}"#;
    let workspace = Workspace::new("recursive-conditional-overload");
    let file = workspace.0.join("Test.java");
    for (arg, status) in [("1", 1), ("y", 0), ("null", 0)] {
        std::fs::write(&file, source.replace("ARG", arg)).unwrap();
        for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
            for mut compiler in [common::jdk("javac"), ravac()] {
                let output = compiler.args(flags).arg(&file).output().unwrap();
                assert_eq!(output.status.code(), Some(status), "{arg} {flags:?}: {output:?}");
            }
        }
    }
}

#[test]
fn recursive_input_checks_fresh_bounds_before_forwarding_callback_results() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, BiFunction<U,V,V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Number x) { return "number"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(call(value(), (x,y) -> y)));
        System.out.println(pick(call(value(), (x,y) -> flag ? null : id(y))));
        System.out.println(pick(call(42, (x,y) -> y)));
    }
}"#;
    assert_eq!(
        compare_program("recursive-input-forwarded-result", source),
        b"object\nobject\nnumber\n"
    );
}

#[test]
fn recursive_input_checks_fresh_bounds_for_dependent_callback_calls() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Comparable<? super X>> X source() { return null; }
    static <A, B extends A> B low(A a) { return null; }
    static <T, U extends T, V extends U> V apply(T t, BiFunction<U,V,V> fn) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "sequence"; }
    static String choose(Object x) { return "object"; }
    static String choose(String x) { return "string"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(apply(source(), (x,y) -> low(x))));
        System.out.println(choose(apply(source(), (x,y) -> low(x))));
        System.out.println(pick(apply(source(), (x,y) -> flag ? low(y) : null)));
        System.out.println(choose(apply("abc", (x,y) -> low(y))));
    }
}"#;
    assert_eq!(
        compare_program("recursive-input-dependent-result", source),
        b"object\nobject\nobject\nstring\n"
    );
}

#[test]
fn recursive_callback_bounds_allow_a_forward_reference_to_the_input() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <U extends T, T, V extends U> V first(T t, BiFunction<U,V,V> f) { return null; }
    static <U extends T, V extends U, T> V last(T t, BiFunction<V,U,V> f) { return null; }
    static <T, V extends U, U extends T> V reversed(T t, BiFunction<U,V,V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        System.out.println(pick(first(value(), (x,y) -> y)));
        System.out.println(pick(last(value(), (x,y) -> x)));
        System.out.println(pick(reversed(value(), (x,y) -> y)));
    }
}"#;
    assert_eq!(
        compare_program("recursive-callback-forward-bound", source),
        b"object\nobject\nsequence\n"
    );
}

#[test]
fn recursive_results_stay_open_until_the_implicit_lambda_has_a_target() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <V,R extends V> R low(V v) { return null; }
    static <V extends Comparable<? super V>> V value() { return null; }
    static <T,R extends Comparable<R>> R call(T v, Function<? super T,R> f) {
        return f.apply(v);
    }
    static <T,R extends Number & Comparable<R>> R bounded(T v, Function<? super T,R> f) {
        return f.apply(v);
    }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    static String choose(Object x) { return "object"; }
    static String choose(Integer x) { return "integer"; }
    static String number(Object x) { return "object"; }
    static String number(Number x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(call(1, x -> low(x))));
        System.out.println(pick(call(value(), x -> value())));
        System.out.println(choose(call(value(), x -> low(x))));
        System.out.println(number(call(null, x -> value())));
        System.out.println(number(call(1, x -> value())));
        System.out.println(number(bounded(null, x -> value())));
        System.out.println(number(bounded("x", x -> low(x))));
        System.out.println(pick(call(value(), x -> low(x))));
    }
}"#;
    assert_eq!(
        compare_program("recursive-result-lambda", source),
        b"specific\nspecific\ninteger\nnumber\nnumber\nnumber\nnumber\nspecific\n",
    );
}

#[test]
fn a_null_argument_does_not_close_a_dependent_lambda_branch() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <V,R extends V> R low(V v) { return null; }
    static <T,R extends Comparable<R>> R call(T v, Function<T,R> f) {
        return f.apply(v);
    }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "specific"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(call(null, x -> flag ? low(x) : low(null))));
    }
}"#;
    assert_eq!(compare_program("null-dependent-branch", source), b"specific\n");
}

#[test]
fn an_object_input_leaves_the_dependent_callback_result_open() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <V,R extends V> R low(V v) { return null; }
    static <Y extends X,X> Y reversed(X x) { return null; }
    static <T,R extends Comparable<R>> R call(T v, Function<? super T,R> f) {
        return f.apply(v);
    }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    static <T,R extends Number & Comparable<R>> R numeric(T v, Function<? super T,R> f) {
        return f.apply(v);
    }
    static String choose(Object x) { return "object"; }
    static String choose(Number x) { return "number"; }
    static String branches(boolean useInput) {
        return choose(numeric(new Object(), x -> useInput ? low(x) : low(1)));
    }
    public static void main(String[] args) {
        System.out.println(pick(call(null, x -> low(x))));
        System.out.println(pick(call(new Object(), x -> low(x))));
        System.out.println(pick(call(null, x -> low(low(x)))));
        System.out.println(pick(call((Object) 1, x -> reversed(low(reversed(x))))));
        System.out.println(branches(true));
        System.out.println(choose(call(null, x -> low(x))));
        System.out.println(choose(call(new Object(), x -> low(x))));
    }
}"#;
    assert_eq!(
        compare_program("object-callback-result", source),
        b"specific\nspecific\nspecific\nspecific\nnumber\nnumber\nnumber\n"
    );
}

#[test]
fn implicit_callback_branches_can_contribute_separate_dependent_results() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <V,R extends V> R low(V v) { return null; }
    static <T,R extends Comparable<R>> R call(T v, Function<T,R> f) {
        return f.apply(v);
    }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    static String choose(boolean flag) {
        return pick(call(null, x -> { if (flag) return low(x); return low(x); }));
    }
    public static void main(String[] args) {
        System.out.println(choose(false));
        System.out.println(pick(call(null, x -> args.length == 0 ? low(x) : value())));
        System.out.println(pick(call(null, x -> args.length == 0 ? value() : low(x))));
        System.out.println(pick(call(null, x -> args.length == 0 ? low(x) : low(1))));
    }
}"#;
    assert_eq!(compare_program("dependent-callback-branches", source), b"specific\nspecific\nspecific\nspecific\n");
}

#[test]
fn recursive_callback_results_preserve_independent_concrete_inputs() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    static <V,R extends V> R low(V v) { return null; }
    static <T,R extends Comparable<? super R>> R call(T v, Function<T,? extends R> f) {
        return f.apply(v);
    }
    static String pick(Object x) { return "object"; }
    static String pick(CharSequence x) { return "specific"; }
    static <T,R extends Comparable<? super R>> R fixed(T v, Function<Object,R> f) {
        return f.apply(v);
    }
    static String choose(Object x) { return "object"; }
    static String choose(Number x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(call(null, x -> low(1))));
        System.out.println(pick(call(new Object(), x -> low(1))));
        System.out.println(choose(fixed(new Object(), x -> low("abc"))));
    }
}"#;
    assert_eq!(
        compare_program("concrete-callback-result", source),
        b"specific\nspecific\nnumber\n"
    );
}

#[test]
fn other_arguments_and_class_bounds_constrain_the_dependent_callback_result() {
    let wildcard = r#"import java.util.List;
import java.util.function.Function;
class Main {
    static <V,Y extends V> Y low(V v, List<? super Y> bound) { return null; }
    static <T,R extends Comparable<R>> R call(T t, Function<T,R> f) { return null; }
    static void pick(Object x) {}
    static void pick(String x) {}
    void test() { pick(call(null, x -> low(x, List.of(1)))); }
}"#;
    let dependent = r#"import java.util.function.Function;
class Main {
    static <V,Y extends V,Z extends Comparable<? super Y>> Y low(V v, Z bound) { return null; }
    static <T,R extends Comparable<? super R>> R call(T t, Function<T,? super R> f) { return null; }
    static void pick(Object x) {}
    static void pick(CharSequence x) {}
    void test() { pick(call(null, x -> low(x, 1))); }
}"#;
    let class_bound = r#"package demo;
import java.util.function.Function;
class Main {
    static <V,R extends V> R low(V v, R b) { return null; }
    static <T,R extends Enum<R>> R call(T v, Function<T,? super R> f) {
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(Runnable x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(call(new Object(), x -> args.length == 0 ? null : low(x, null))));
    }
}"#;
    let incompatible = r#"package demo;
import java.util.function.Function;
class Main {
    static <V,R extends V> R low(V v) { return null; }
    static <T,R extends Comparable<R>> R call(T v, Function<T,? extends R> f) {
        return f.apply(v);
    }
    static String pick(Object x) { return "object"; }
    static String pick(String x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(call("x", x -> low(1))));
    }
}"#;
    let shared = r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <V,R extends V> R low(V v) { return null; }
    static <T,R extends java.util.List<R>> R call(T v, Function<Object,R> f) {
        return null;
    }
    static String pick(Object x) { return "object"; }
    static String pick(Comparable<String> x) { return "specific"; }
    static String choose(boolean flag) {
        return pick(call(null, x -> flag ? low(x) : value()));
    }
}"#;
    let upper = r#"import java.util.List;
import java.util.function.Function;
class Main {
    static <V extends List<? super V>> V value(Class<? super V> c) { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,R extends Comparable<R>> R call(T t, Function<? super T,? extends R> f) { return null; }
    static void pick(Object x) {}
    static void pick(java.io.Serializable x) {}
    void test(boolean flag) { pick(call(null, x -> flag ? value(String.class) : low(1))); }
}"#;
    let workspace = Workspace::new("bounded-callback-result");
    let file = workspace.0.join("Main.java");
    for source in [wildcard, dependent, class_bound, incompatible, shared, upper] {
        std::fs::write(&file, source).unwrap();
        for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
            for mut compiler in [common::jdk("javac"), ravac()] {
                let output = compiler.args(flags).arg(&file).output().unwrap();
                assert_eq!(output.status.code(), Some(1), "{source} {flags:?}: {output:?}");
            }
        }
    }
}

#[test]
fn recursive_callback_results_preserve_generic_interface_overloads() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<? super X>> X value() { return null; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T, V extends U> V call(T t, BiFunction<U,V,V> f) { return null; }
    static <U extends T, T, V extends U> V forward(T t, BiFunction<U,V,V> f) { return null; }
    static String pick(Object x) { return "object"; }
    static <A extends Comparable<?>> String pick(A x) { return "generic"; }
    static String choose(Object x) { return "object"; }
    static <A extends Number & java.io.Serializable> String choose(A x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> low(x))));
        System.out.println(pick(forward(value(), (x,y) -> y)));
        System.out.println(pick(call(value(), (x,y) -> y)));
        System.out.println(choose(call(value(), (x,y) -> y)));
    }
}"#;
    assert_eq!(
        compare_program("recursive-callback-interface-bound", source),
        b"generic\ngeneric\ngeneric\nobject\n"
    );
}

#[test]
fn recursive_input_intersection_depends_on_the_outer_formal() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends java.util.List<X>> X value() { return null; }
    static <T, U extends T, V extends U> V call(T t, BiFunction<U,V,V> f) { return null; }
    static String pick(Object o) { return "object"; }
    static <A extends CharSequence> String pick(A x) { return "generic"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> y)));
    }
}"#;
    assert_eq!(compare_program("recursive-input-intersection", source), b"generic\n");

    let fixed = source
        .replace("static String pick(Object o) { return \"object\"; }", "")
        .replace("<A extends CharSequence> String pick(A x)", "<A> String pick(CharSequence x)");
    let workspace = Workspace::new("fixed-recursive-input-intersection");
    let file = workspace.0.join("Main.java");
    std::fs::write(&file, fixed).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn binary_callback_uses_the_invocation_target_with_a_bounded_factory() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T, U extends T, V extends U> V call(T t, BiFunction<U,V,V> f) {
        return f.apply(null, null);
    }
    static String pick(Object o) { return "object"; }
    static String pick(CharSequence s) { return "sequence " + s; }
    public static void main(String[] args) {
        boolean flag = args.length > 0;
        System.out.println(pick(call(value(), (x,y) -> flag ? null : id("s"))));
        java.io.Serializable item = call(value(), (x,y) -> id("text"));
        System.out.println(item);
    }
}"#;
    assert_eq!(
        compare_program("binary-callback-bounded-factory", source),
        b"sequence s\ntext\n"
    );
}

#[test]
fn reversed_callback_chain_distinguishes_class_and_interface_targets() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <V extends U, U extends T, T> V call(T t, BiFunction<U,V,V> f) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String choose(Object o) { return "object"; }
    static String choose(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> y)));
        System.out.println(choose(call(value(), (x,y) -> y)));
    }
}"#;
    assert_eq!(
        compare_program("reversed-callback-class-target", source),
        b"object\nsequence\n"
    );
}

#[test]
fn binary_callback_does_not_fix_the_common_input_to_the_factory_bound() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number> X value() { return null; }
    static <V extends U, T, U extends T> V call(T t, BiFunction<U,V,V> f) { return f.apply(null, null); }
    static String pick(Object o) { return "object"; }
    static String pick(String x) { return "string"; }
    static String choose(Object o) { return "object"; }
    static String choose(Object[] x) { return "array"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> y)));
        System.out.println(choose(call(value(), (x,y) -> y)));
    }
}"#;
    assert_eq!(
        compare_program("binary-callback-common-input", source),
        b"string\narray\n"
    );
}

#[test]
fn recursive_callback_checks_the_array_form_of_a_varargs_overload() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <X> X any() { return null; }
    static <T, V extends U, U extends T> V call(T t, BiFunction<U,V,V> f) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(String... a) { return "array"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> y)));
        System.out.println(pick(call(any(), (x,y) -> y)));
    }
}"#;
    assert_eq!(
        compare_program("recursive-callback-varargs", source),
        b"object\narray\n"
    );
}

#[test]
fn callback_returning_the_common_input_still_checks_the_invocation_result() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <T, U extends T, V extends U> V call(T t, BiFunction<U,V,T> f) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String choose(Object o) { return "object"; }
    static String choose(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> y)));
        System.out.println(choose(call(value(), (x,y) -> y)));
    }
}"#;
    assert_eq!(
        compare_program("callback-common-input-return", source),
        b"object\nobject\n"
    );
}

#[test]
fn common_callback_input_must_still_satisfy_its_declared_bound() {
    let source = r#"import java.util.List;
import java.util.function.BiFunction;
class Main {
    static <X extends CharSequence & Comparable<X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T extends Comparable<?>, U extends T, V extends U> V call(T t, BiFunction<U,V,T> f) {
        return null;
    }
    static void pick(Object o) {}
    static void pick(List<?> x) {}
    void test() { pick(call(value(), (x,y) -> id(1))); }
}"#;
    let workspace = Workspace::new("callback-common-input-bound");
    let file = workspace.0.join("Main.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn reversed_callback_chain_preserves_interface_targets_for_null_results() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <V extends U, U extends T, T> V call(T t, BiFunction<U,V,U> f) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String choose(Object o) { return "object"; }
    static String choose(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> null)));
        System.out.println(choose(call(value(), (x,y) -> null)));
    }
}"#;
    assert_eq!(
        compare_program("reversed-callback-null-result", source),
        b"object\nsequence\n"
    );
}

#[test]
fn recursive_callback_keeps_the_selected_interface_when_typing_inputs() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <V extends U, U extends T, T> V call(T t, BiFunction<T,U,T> f) { f.apply(t, null); return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Number x) { return "number"; }
    static String choose(Object o) { return "object"; }
    static String choose(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        System.out.println(pick(call(value(), (x,y) -> y)));
        System.out.println(choose(call(value(), (x,y) -> y)));
    }
}"#;
    assert_eq!(
        compare_program("recursive-callback-interface-input", source),
        b"object\nsequence\n"
    );
}

#[test]
fn forwarding_a_shared_callback_input_does_not_narrow_the_invocation_result() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <T, U extends T, V extends U> V call(T t, BiFunction<U,U,U> f) { f.apply(null, null); return null; }
    static String pick(Object o) { return "object"; }
    static String pick(String x) { return "string"; }
    static String choose(Object o) { return "object"; }
    static String choose(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        System.out.println(choose(call(value(), (x,y) -> y)));
        System.out.println(pick(call(value(), (x,y) -> x)));
    }
}"#;
    assert_eq!(
        compare_program("shared-callback-input", source),
        b"object\nobject\n"
    );
}

#[test]
fn reversed_callback_chain_checks_class_and_array_targets_before_selection() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <V extends U, U extends T, T> V call(T t, BiFunction<V,U,U> f) { f.apply(null, null); return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Object[] x) { return "array"; }
    static String choose(Object o) { return "object"; }
    static String choose(Number x) { return "number"; }
    public static void main(String[] args) {
        System.out.println(choose(call(value(), (x,y) -> y)));
        System.out.println(pick(call(value(), (x,y) -> x)));
    }
}"#;
    assert_eq!(
        compare_program("reversed-callback-class-array", source),
        b"object\nobject\n"
    );
}

#[test]
fn independent_callback_results_can_widen_the_common_input() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <V extends U, U extends T, T> V call(T t, BiFunction<T,U,T> f) { return null; }
    static <X> X id(X x) { return x; }
    static String choose(Object o) { return "object"; }
    static String choose(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        System.out.println(choose(call(value(), (x,y) -> new Object())));
        System.out.println(choose(call(value(), (x,y) -> id(1))));
    }
}"#;
    assert_eq!(
        compare_program("independent-callback-result", source),
        b"sequence\nsequence\n"
    );
}

#[test]
fn nested_callback_results_do_not_fix_the_common_input_to_the_factory_type() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X> & Runnable> X value() { return null; }
    static <V extends U, U extends T, T> V call(T t, BiFunction<T,T,T> f) { return null; }
    static String choose(Object o) { return "object"; }
    static String choose(CharSequence x) { return "sequence"; }
    public static void main(String[] args) {
        System.out.println(choose(call(value(), (x,y) -> call(value(), (a,b) -> b))));
    }
}"#;
    assert_eq!(
        compare_program("nested-callback-common-input", source),
        b"sequence\n"
    );
}

#[test]
fn forwarding_a_subtype_keeps_the_other_callback_parameter_wide() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <V extends U, U extends T, T> V call(T t, BiFunction<V,U,U> f) {
        f.apply(null, null);
        return null;
    }
    static String choose(Object o) { return "object"; }
    static String choose(CharSequence x) { return "sequence"; }
    static void show(Object o) { System.out.println("wide"); }
    static void show(Comparable<?> c) { System.out.println("comparable"); }
    public static void main(String[] args) {
        System.out.println(choose(call(value(), (x,y) -> { show(y); return x; })));
    }
}"#;
    assert_eq!(
        compare_program("forwarded-callback-parent", source),
        b"wide\nsequence\n"
    );
}

#[test]
fn forwarding_across_callback_returns_keeps_the_parent_parameter_wide() {
    let source = r#"package demo;
import java.util.function.BiFunction;
class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <V extends U, U extends T, T> V call(T t, BiFunction<V,U,U> f) {
        f.apply(null, null);
        return null;
    }
    static <T> T id(T x) { return x; }
    static String choose(Object o) { return "object"; }
    static String choose(java.io.Serializable x) { return "serializable"; }
    static boolean show(Object o) { System.out.println("wide"); return true; }
    static boolean show(Number c) { System.out.println("number"); return true; }
    public static void main(String[] args) {
        System.out.println(choose(call(value(), (x,y) -> { if (show(y)) return x; return null; })));
        System.out.println(choose(call(value(), (x,y) -> { show(y); return switch (1) { default -> id(x); }; })));
    }
}"#;
    assert_eq!(
        compare_program("callback-parent-return-paths", source),
        b"wide\nserializable\nwide\nserializable\n"
    );
}

#[test]
fn lifted_map_captures_its_receiver_before_inferring_the_lambda_input() {
    let source = r#"package demo;
import java.util.List;
import java.util.stream.Stream;
class Main {
    static <B> Stream<List<B>> wrap(Stream<? extends B> other) {
        return Stream.of(1).flatMap(a -> other.map(b -> List.of(b))).distinct();
    }
    public static void main(String[] args) {
        System.out.println(wrap(Stream.of("hello")).toList());
    }
}"#;
    assert_eq!(compare_program("lifted-map-capture", source), b"[[hello]]\n");
}

#[test]
fn lifted_map_does_not_widen_a_captured_result_to_object() {
    let source = r#"import java.util.stream.Stream;
class Bad {
    static <B> Stream<Object> wrap(Stream<? extends B> other) {
        return Stream.of(1).flatMap(a -> other.map(b -> b)).distinct();
    }
}"#;
    let errors = compare_diagnostics("lifted-map-invariant", &[("Bad.java", source)], &[]);
    assert!(errors.contains("compiler.misc.type.captureof"), "{errors}");
}

#[test]
fn a_lower_bounded_collection_does_not_narrow_an_empty_varargs_factory() {
    let source = r#"package demo;
import java.util.Collection;
import java.util.List;
class Main {
    static <T> void sink(Class<? super T> type, Collection<? super T> items) {}
    @SafeVarargs static <V> List<V> list(V... values) {
        System.out.println(values.getClass().getComponentType().getSimpleName());
        return null;
    }
    public static void main(String[] args) {
        sink(String.class, list(null, null));
        sink(String.class, list("x", null));
        sink(String.class, list());
    }
}"#;
    assert_eq!(compare_program("super-varargs-factory", source), b"Object\nString\nObject\n");
}

#[test]
fn overload_selection_captures_the_wildcard_result_of_a_nested_lookup() {
    let source = r#"package demo;
import java.lang.reflect.Type;
import java.util.Arrays;
import java.util.List;
class Main {
    static <V> V first(Iterable<V> xs) { return xs.iterator().next(); }
    static <T> String pick(Class<T> c) { return "class"; }
    static String pick(Type t) { return "type"; }
    interface A<X> {}
    interface Child<X> extends A<List<X>> {}
    static <T> String nested(A<List<T>> a) { return "nested"; }
    static String nested(Object o) { return "object"; }
    public static void main(String[] args) {
        Class<?>[] types = {String.class};
        List<Class<?>> list = Arrays.asList(types);
        System.out.println(pick(first(list)));
        System.out.println(pick(first(Arrays.asList(types))));
        List<Child<?>> children = java.util.Collections.singletonList(null);
        System.out.println(nested(first(children)));
    }
}"#;
    assert_eq!(compare_program("capture-lookup-overload", source), b"class\nclass\nnested\n");
}

#[test]
fn implicit_receiver_keeps_the_lexical_variable_in_a_recursive_lower_bound() {
    let source = r#"package demo;
import java.time.LocalDate;
import java.time.temporal.TemporalAccessor;
class Main<T extends TemporalAccessor & Comparable<? super T>> {
    final T reference;
    Main(T reference) { this.reference = reference; }
    T current() { return reference; }
    boolean after(T value) {
        int result = value.compareTo(current());
        return result > 0;
    }
    public static void main(String[] args) {
        var today = LocalDate.of(2025, 1, 1);
        System.out.println(new Main<>(today).after(today.plusDays(1)));
    }
}"#;
    assert_eq!(compare_program("lexical-compare-result", source), b"true\n");
}

#[test]
fn nested_calls_with_branches_are_typed_against_the_wildcard_of_the_target() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <T> T id(T t) { return t; }
    static <T> T first(T a, T b) { return a; }
    static class Out<O> { class In {} }
    static void m(boolean t, List<Integer> i, List<Out<String>.In> in) {
        List<? extends Number> a = id(id(t ? i : new ArrayList<>()));
        List<? extends Number> b = first(id(t ? i : new ArrayList<>()), null);
        List<? extends Out<?>.In> c = first(id(t ? in : new ArrayList<>()), null);
        System.out.println(a + " " + b + " " + c);
    }
    public static void main(String[] args) { m(true, List.of(1), List.of()); }
}"#;
    assert_eq!(compare_program("nested-branch-wildcard-target", source), b"[1] [1] []\n");
}

#[test]
fn ready_callbacks_resolve_a_boxed_result_before_a_primitive_target() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <T> T id(T t) { return t; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> T use(T t, Consumer<T> c) { c.accept(t); return t; }
    static <A> A result(Function<String, List<A>> f) { return f.apply("k").get(0); }
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return Collections.max(f.apply("k")); }
    static <A, B extends A> B pick(A a, Function<String, List<B>> f) { return f.apply("k").get(0); }
    static <A> A after(Function<String, List<A>> f, ToIntFunction<A> g) { return f.apply("k").get(g.applyAsInt(null)); }
    static long widened(long l) { return l; }
    static void m(boolean b, List<Integer> li) {
        long r = result(k -> li), m = max(k -> li), p = pick(1, k -> li), n = run(() -> result(k -> li));
        long u = use(result(k -> li), w -> System.out.print(w.intValue() + " ")), a = after(k -> li, x -> 1);
        long c = b ? id(1) : pick(1, k -> Arrays.asList(Integer.valueOf(3), 1));
        long l = result(b ? k -> li : k -> null);
        int i = result(k -> List.of('c'));
        double d = id(result(k -> li));
        System.out.println(r + m + p + n + u + a + c + l + i + d + widened(result(k -> li)));
    }
    public static void main(String[] args) { m(true, List.of(1, 5)); }
}"#;
    assert_eq!(compare_program("primitive-callback-target", source), b"1 117.0\n");
}

#[test]
fn a_callback_returning_null_leaves_the_bounds_of_a_nested_call_to_its_target() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <T> T id(T t) { return t; }
    static <T> T use(T t, Consumer<T> c) { return t; }
    static <A, B extends A> B pick(A a, Function<String, List<B>> f) { return null; }
    static int one(int i) { return i; }
    static void m() {
        int a = one(use(pick("s", k -> null), x -> {}));
    }
    public static void main(String[] args) {
        Integer b = id(pick("s", k -> null));
        try { m(); } catch (NullPointerException e) { System.out.println(b); }
    }
}"#;
    assert_eq!(compare_program("null-callback-target", source), b"null\n");
}

#[test]
fn a_dropped_variable_decides_the_cast_of_an_argument_but_not_its_type() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <T> T id(T t) { return t; }
    static <T> T any() { return null; }
    static <A, B> B conv(A a, Function<A, B> f) { return f.apply(a); }
    static <A, B> B wild(A a, Function<? super A, B> f) { return f.apply(a); }
    public static void main(String[] args) {
        System.out.println(id(conv(id(null), (String k) -> 2)));
        System.out.println(id(wild(any(), (String k) -> 3)));
        System.out.println(id(conv(new ArrayList<>(), (List<String> k) -> k.size())));
        System.out.println(id(conv(List.of(id("a")), (List<String> k) -> k.get(0))));
        System.out.println(id(conv(id(List.of("b").get(0)), String::trim)));
        String s = id(conv(any(), (String k) -> k));
        System.out.println(s);
    }
}"#;
    compare_class_files("dropped-variable-arguments", &[("demo/Main.java", source)], &["demo.Main"]);
    let diagnostics = compare_diagnostics(
        "dropped-variable-arguments-errors",
        &[("T.java", r#"import java.util.function.*;
class T {
    static <T> T id(T t) { return t; }
    static <A, B> B conv(A a, Function<A, B> f) { return null; }
    void m() { id(conv(1, (String k) -> 2)); }
}"#)],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err").count(), 1, "{diagnostics}");
}

#[test]
fn a_recursive_nested_result_rules_out_a_variable_fixed_by_the_target() {
    let declarations = r#"import java.util.*;
import java.util.function.*;
class T {
    static <A extends Comparable<A>> A c(Function<String, A> f) { return null; }
    static <A extends Comparable<A>> A c() { return null; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> List<T> wrap(Supplier<T> s) { s.get(); return List.of(); }
    static <T> List<T> box(T t) { return List.of(); }
    static void take(List<Number> l) { }
"#;
    let invalid = format!(r#"{declarations}
    List<List<String>> a = wrap(() -> c(k -> null));
    List<List<String>> b = run(() -> wrap(() -> c(k -> null)));
    List<Number> d = box(c());
    void m(boolean b) {{
        take(wrap(() -> c(k -> null)));
        List<Number> l = b ? wrap(() -> c(k -> null)) : null;
        take(b ? wrap(() -> c(k -> null)) : null);
    }}
}}"#);
    let diagnostics = compare_diagnostics("recursive-nested-result", &[("T.java", &invalid)], &[]);
    assert_eq!(diagnostics.matches("inferred.do.not.conform.to.eq.bounds").count(), 6, "{diagnostics}");
    let valid = format!(r#"package demo;
{declarations}
    static class Raw implements Comparable {{ public int compareTo(Object o) {{ return 0; }} }}
}}
class Main {{
    public static void main(String[] args) {{
        List<Integer> a = T.wrap(() -> T.c(k -> null));
        List<? extends List<String>> b = T.wrap(() -> T.c(k -> null));
        List<? extends Number> c = T.run(() -> T.wrap(() -> T.c(k -> null)));
        List<T.Raw> d = T.box(T.c(k -> null));
        List<String> e = T.run(() -> T.c(k -> null));
        System.out.println(a.size() + b.size() + c.size() + d.size() + " " + e);
    }}
}}"#);
    assert_eq!(compare_program("recursive-nested-target", &valid), b"0 null\n");
}

#[test]
fn nested_variables_take_the_instantiation_of_the_one_that_stands_for_them() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class K<A, B> { <X extends A> K(X x, B b) { } K(List<A> a, B b) { } }
    static class Box<A> { }
    static <A, X extends A> Box<A> one(X x) { return new Box<>(); }
    static <A, X extends A> Box<A> get(Supplier<X> x) { return new Box<>(); }
    static <A, X extends A> Box<A> wild(Supplier<? extends X> x) { return new Box<>(); }
    static <A, X extends A> Box<A> apply(Function<String, X> f, X x) { return new Box<>(); }
    @SafeVarargs static <A, X extends A> Box<A> all(X... xs) {
        System.out.println(xs.getClass().getSimpleName());
        return new Box<>();
    }
    static <T> Box<T> box(T t) { return new Box<>(); }
    static <A> Box<A> wrap(Box<? extends A> b) { return new Box<>(); }
    static <A> Box<A> supply(Supplier<? extends A> s) { return new Box<>(); }
    static <A, X extends A> Box<X> both(Box<A> a, X x) { return new Box<>(); }
    static <T> T id(T t) { return t; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    public static void main(String[] args) {
        K<? super String, Integer> constructor = run(() -> run(() -> new K<>(id(1), 1)));
        K<? super String, Integer> shallow = run(() -> new K<>(id(1), 1));
        Box<Number> twice = id(id(one(id(1))));
        Box<Number> once = id(one(id(1)));
        Box<Number> chain = id(box(id(id(1))));
        Box<Collection<String>> diamond = id(box(id(id(new ArrayList<>()))));
        Box<Number> callback = id(get(() -> id(1)));
        Box<Number> wildcard = id(wild(() -> id(1)));
        Box<Number> mixed = id(apply(s -> s.length(), id(2)));
        Box<Number> reference = id(apply(String::length, 2));
        Box<Number> array = id(id(all(1, 2)));
        Box<Number> fixed = all(1, 2);
        Box<Object> copied = id(wrap(supply(() -> List.of(1))));
        Box<Object> dependent = both(wrap(run(() -> box(List.of("a")))), new Object());
    }
}"#;
    compare_class_files("merged-inference-variables", &[("demo/Main.java", source)], &["demo.Main"]);
    let diagnostics = compare_diagnostics(
        "merged-inference-variables-errors",
        &[("T.java", r#"class T {
    static class Box<A> { }
    static <A, X extends A> Box<A> one(X x) { return null; }
    static <T> T id(T t) { return t; }
    void m() {
        Box<String> a = id(id(one(id(1))));
        Box<Number> b = id(id(one(id("a"))));
        Box<Integer> c = id(id(one(id(1.0))));
    }
}"#)],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err").count(), 3, "{diagnostics}");
}

#[test]
fn a_nested_call_with_a_recursive_bound_gets_fresh_variables_from_its_target() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static class Box<T> {}
    interface I {}
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return null; }
    static <A extends Comparable<? super A>> A of(Supplier<List<? extends A>> f) { return null; }
    static void m() {
        Box<Integer> a = max(k -> List.of());
        Box<Integer> b = max(k -> new ArrayList<>());
        I c = max(k -> List.of());
        Comparable<?> d = max(k -> List.of());
        Box<Integer> e = of(() -> List.of());
        System.out.println(a + " " + b + " " + c + " " + d + " " + e);
    }
    public static void main(String[] args) { m(); }
}"#;
    assert_eq!(compare_program("fresh-recursive-argument", source), b"null null null null null\n");
}

#[test]
fn a_diamond_gives_a_nested_recursive_bound_fresh_variables() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    interface Self<T> {}
    static class One<T> { One(T t) {} }
    static <X extends Self<X>> X self(Function<String, List<? extends X>> f) { return null; }
    static void m(boolean b) {
        Object o = new One<>(self(k -> List.of()));
        One<?> p = new One<>(self(k -> List.of()));
        new One<>(b ? self(k -> List.of()) : null);
        new One<>(self(k -> new ArrayList<>()));
        System.out.println(o != null && p != null);
    }
    public static void main(String[] args) { m(true); }
}"#;
    assert_eq!(compare_program("diamond-recursive-argument", source), b"true\n");
}

#[test]
fn a_null_arm_keeps_the_captures_of_the_other_arm() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <T> T first(T a, T b) { return a; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static class One<T> { T t; One(T t) { this.t = t; } }
    static void m(boolean b, int i, List<?> lw) {
        first(Arrays.asList(b ? lw : null), null);
        run(() -> Arrays.asList(b ? lw : null));
        new One<>(Arrays.asList(b ? null : lw));
        List<? extends List<?>> l = first(Arrays.asList(switch (i) { case 1 -> lw; default -> null; }), null);
        System.out.println(run(() -> Arrays.asList(b ? lw : null)).get(0).size() + l.get(0).size());
    }
    public static void main(String[] args) { m(true, 1, List.of(1, 2)); }
}"#;
    assert_eq!(compare_program("null-arm-capture", source), b"4\n");
}

#[test]
fn a_diamond_below_an_array_element_takes_its_wildcard() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static class Out<O> { class Dep<A extends O> { A a; } }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static void m(Out<?>[] r, Out<? extends Number>[] n) {
        Object a = run(() -> r[0].new Dep<>()).a;
        Number b = run(() -> n[0].new Dep<>()).a;
        System.out.println(a + " " + b);
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) { m(new Out<?>[] { new Out<String>() }, new Out[] { new Out<Integer>() }); }
}"#;
    assert_eq!(compare_program("array-element-diamond", source), b"null null\n");
}

#[test]
fn a_branch_argument_is_inferred_again_for_the_type_of_the_nested_call() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <T> T id(T t) { return t; }
    static <T> T first(T a, T b) { return a; }
    static void m(boolean b, List<? extends Number> ln, List<String> ls) {
        for (var x : List.of(first(b ? new ArrayList<>() : ln, ln))) System.out.print(x.size() + " ");
        System.out.print(id(first(b ? ls : ln, null)).get(0) + " ");
        System.out.println(id(first(b ? ln : ln, null)).get(0).intValue());
    }
    public static void main(String[] args) { m(false, List.of(1, 2), List.of()); }
}"#;
    assert_eq!(compare_program("nested-branch-capture", source), b"2 1 1\n");
}

#[test]
fn nested_calls_fit_a_captured_wildcard_above_object() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <A, B> Map<? super A, B> map(Function<String, A> f, Function<? super A, ? extends B> g) { return Map.of(); }
    static <A> List<? super A> list(Function<String, A> f, Function<A, Object> g) { return List.of(); }
    static <A> List<?> any(Function<String, A> f, Function<A, Object> g) { return List.of(); }
    static <A, B> List<? super A> keys(Supplier<? extends Map<A, B>> s) { return List.of(s.get().size()); }
    static <A> A lower(IntFunction<Collection<? super A>> f) { f.apply(1); return null; }
    static <B> B run(IntFunction<B> f) { return f.apply(1); }
    static void m(boolean b) {
        System.out.print(keys(() -> b ? map((String k) -> new Object(), h -> null) : null));
        List<?> l = run(q -> list((String k) -> new Object(), h -> null));
        System.out.print(l);
        List<?> x = lower(q -> any(k -> null, h -> h));
        System.out.println(x);
    }
    public static void main(String[] args) { m(true); }
}"#;
    assert_eq!(compare_program("super-object-capture", source), b"[0][]null\n");
}

#[test]
fn nested_calls_in_callbacks_are_inferred_with_the_outermost_call() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
class Main {
    static <A> A first(IntFunction<Collection<? super A>> f) { return (A) f.apply(0).iterator().next(); }
    static <A> List<A> same(IntFunction<? extends List<A>> f) { return f.apply(0); }
    static <A> List<A> copy(IntFunction<? extends List<? extends A>> f, A a) { return new ArrayList<>(f.apply(0)); }
    static <A> List<? super A> sink(Function<? super String, ? extends A> f, Function<A, Object> g, A a) {
        return new ArrayList<Object>(List.of(g.apply(f.apply("s")), a));
    }
    static <A> List<? extends A> source(Supplier<? extends A> f, Function<A, List> g) { return g.apply(f.get()); }
    static <A, B> List<? extends B> stage(Supplier<A> a, Function<? super A, ? extends B> f) { return List.of(f.apply(a.get())); }
    static <A, B> Map<? super A, B> both(Function<String, List<A>> f, Function<? super A, ? extends B> g) {
        return new HashMap<Object, B>(Map.of("k", g.apply(f.apply("c").get(0))));
    }
    static <A, B> List<A> keys(IntFunction<Map<A, ? extends B>> f) { return new ArrayList<>(f.apply(0).keySet()); }
    public static void main(String[] args) {
        List raw = List.of(1);
        System.out.println(same(k -> sink(x -> new Object[0].length, y -> y, "a")));
        System.out.println(copy(k -> source(() -> new Object(), y -> raw), ""));
        List<?> t = stage(() -> first(k -> Stream.of("b").collect(Collectors.collectingAndThen(Collectors.toList(), l -> l))), z -> z);
        System.out.println(t);
        List<? super String> keys = keys(k -> both((String x) -> { return List.of(1); }, y -> ""));
        System.out.println(keys);
    }
}"#;
    assert_eq!(compare_program("nested-callback-calls", source), b"[0, a]\n[1]\n[b]\n[k]\n");
}

#[test]
fn a_class_below_the_lower_bound_of_a_capture_widens_to_object() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> list(Function<String, A> f, Function<? super A, ? extends Collection<? extends A>> g) {
        return new ArrayList<Object>(g.apply(f.apply("")));
    }
    static void m(boolean b, int i, List<? super Integer> l, List<Object> lo) {
        List<?> x = list(k -> (b ? i : l.get(0)), m -> List.of("a").stream().<Object>map(s -> s).toList());
        System.out.print(x);
        System.out.print(list(k -> { if (b) return 1; return l.get(0); }, m -> lo));
        System.out.println(list(k -> b ? 1 : l.get(0), m -> l));
    }
    public static void main(String[] args) { m(true, 1, List.of(1), List.of(2)); }
}"#;
    assert_eq!(compare_program("capture-lower-bound-lub", source), b"[a][2][1]\n");
}

#[test]
fn fresh_variables_of_nested_calls_reach_the_other_bounds() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
class Main {
    static <A> List<A> wide(IntFunction<? extends List<? extends A>> f) { return new ArrayList<>(f.apply(0)); }
    static <A> A lower(IntFunction<Collection<? super A>> f) { return null; }
    static <A> List<? extends List<? extends A>> nest(Supplier<List<A>> f) { return List.of(); }
    static void m(List<String> l) {
        System.out.println(wide(c -> nest(() -> List.of(lower(k -> l.stream().collect(Collectors.toList()))))));
    }
    public static void main(String[] args) { m(List.of("a")); }
}"#;
    assert_eq!(compare_program("fresh-nested-bounds", source), b"[]\n");
}

#[test]
fn nested_calls_select_a_fixed_arity_method_over_an_array() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
class Main {
    static <A, B extends A> B pick(A a, Function<String, List<B>> f) { return f.apply("b").get(0); }
    static void m(String s) {
        var x = List.of(pick(Stream.of(s).collect(Collectors.toList()), k -> List.of(List.of(k))));
        System.out.println(x.size() + " " + x);
    }
    public static void main(String[] args) { m("a"); }
}"#;
    assert_eq!(compare_program("nested-fixed-arity", source), b"1 [[b]]\n");
}

#[test]
fn a_fresh_variable_of_a_nested_call_keeps_its_recursive_bound() {
    let source = r#"package demo;
import java.util.function.*;
class Main {
    record Box<A>(A a) {}
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <A, B> B conv(A a, Function<A, B> f) { return f.apply(a); }
    static <A extends Comparable<A>> Box<A> make() { return new Box<>(null); }
    static void m(boolean b) {
        var x = run(() -> b ? new Box<>("a") : conv("", k -> make()));
        System.out.print(x);
    }
    public static void main(String[] args) { m(true); m(false); }
}"#;
    assert_eq!(compare_program("nested-recursive-fresh", source), b"Box[a=a]Box[a=null]");
}

#[test]
fn a_raw_callback_result_erases_the_wildcard_of_the_outermost_call() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> outer(Supplier<? extends Iterable<? super A>> f) { return new ArrayList<>(List.of("a")); }
    static <A> List<? super A> inner(Function<? super String, ? extends List<? extends A>> f) { return List.of(); }
    static void m(boolean b, List raw) {
        List<Object> x = outer(() -> b ? inner((String k) -> raw) : null);
        List<String> y = outer(() -> raw);
        System.out.println(x + " " + y);
    }
    public static void main(String[] args) { m(true, List.of()); }
}"#;
    assert_eq!(compare_program("raw-callback-wildcard", source), b"[a] [a]\n");
}

#[test]
fn a_branch_with_a_recursive_result_widens_an_array_sibling() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <A extends Comparable<? super A>> A max(List<? extends A> l) { return l.get(0); }
    static <T> List<T> list(T t) { return Arrays.asList(t); }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static void m(boolean b) {
        var x = run(() -> list(b ? new Integer[] {1} : max(null)));
        x.set(0, "x");
        List<Object> y = run(() -> list(b ? new Integer[] {1} : max(null)));
        y.set(0, "y");
        System.out.print(x + " " + y);
    }
    public static void main(String[] args) { m(true); }
}"#;
    assert_eq!(compare_program("recursive-array-branch", source), b"[x] [y]");
}

#[test]
fn a_wildcard_above_a_capture_with_a_lower_bound_is_inferred_as_its_upper_bound() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> sink(Function<String, A> f) { return new ArrayList<Object>(Arrays.asList(f.apply(""))); }
    static <T> T id(T t) { return t; }
    static void m(List<? super Integer> l) {
        var x = id(sink(k -> l.get(0)));
        x.add(new Object().getClass());
        List<Object> y = id(id(sink(k -> l.get(0))));
        System.out.print(x + " " + y);
    }
    public static void main(String[] args) { m(List.of(1)); }
}"#;
    assert_eq!(compare_program("capture-above-capture", source), b"[1, class java.lang.Object] [1]");
}

#[test]
fn a_call_beside_a_conditional_argument_is_not_cast_to_its_own_type() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <T> T id(T t) { return t; }
    static <T> List<T> two(T a, T b) { return Arrays.asList(a, b); }
    static void m(boolean b, int i, String s, List<String> l, List<Integer> n) {
        var x = two(id(s), b ? l : n);
        List<Object> y = Arrays.asList(id(s), switch (i) { case 1 -> l; default -> n; });
        var z = two(b ? s : "", id(n));
        System.out.print(x + " " + y + " " + z);
    }
    public static void main(String[] args) { m(true, 1, "a", List.of("b"), List.of(1)); }
}"#;
    assert_eq!(compare_program("call-beside-conditional", source), b"[a, [b]] [a, [b]] [a, [1]]");
}

#[test]
fn nullary_lambdas_returning_a_call_with_a_callback_take_the_joint_target() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<A> { }
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return null; }
    @SafeVarargs static <T> List<T> all(Supplier<T>... s) {
        List<T> r = new ArrayList<>();
        for (var x : s) r.add(x.get());
        return r;
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> T or(Supplier<T> s, T t) { return t; }
    public static void main(String[] args) {
        Box<String> box = new Box<>();
        System.out.println(all(() -> max(k -> List.of()), () -> box).size());
        System.out.println(all(() -> max(k -> new ArrayList<>()), () -> 1));
        System.out.println(all(() -> max(k -> List.of("a")), () -> max(k -> List.of(1))));
        run(() -> max(k -> List.of()));
        or(() -> max(k -> List.of()), box);
    }
}"#;
    compare_class_files("nullary-lambda-joint-target", &[("demo/Main.java", source)], &["demo.Main"]);
    // An inner conversion failure stays an error.
    compare_diagnostics(
        "nullary-lambda-joint-target-errors",
        &[("T.java", r#"import java.util.*;
import java.util.function.*;
class T {
    static <A> List<A> list(Function<String, List<A>> f) { return null; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static List<Integer> li;
    List<String> a = run(() -> list(k -> li));
}"#)],
        &[],
    );
}

#[test]
fn a_supplier_result_with_a_recursive_bound_is_solved_with_its_siblings() {
    let source = r#"package demo;
import java.util.*;
import java.util.concurrent.Callable;
import java.util.function.*;
public class Main {
    static class Box<A> { }
    static <A extends Comparable<A>> Box<A> make() { return new Box<>(); }
    static <X extends Comparable<X>> X value() { return null; }
    static <A extends Comparable<? super A>> List<A> sorted(Function<String, List<A>> f) { return null; }
    @SafeVarargs static <T> List<T> all(Supplier<T>... s) {
        List<T> r = new ArrayList<>();
        for (var x : s) r.add(x.get());
        return r;
    }
    static <T> T id(T t) { return t; }
    static <T> T get(Supplier<T> s) { return s.get(); }
    static <T> T either(Callable<T> s) { return null; }
    static <T> T either(Supplier<List<T>> s) { return null; }
    static void take(Comparable<? extends Comparable<?>> c) { System.out.println(c); }
    static void nested() { Object x = either(() -> sorted(k -> null).get(0)); }
    public static void main(String[] args) {
        Box<String> box = new Box<>();
        System.out.println(id(all(() -> make(), () -> box)).size());
        System.out.println(id(all(() -> make(), () -> 1)).get(1));
        var x = id(all(() -> make(), () -> make()));
        System.out.println(x.size());
        take(get(() -> value()));
    }
}"#;
    compare_class_files("supplier-sibling-recursive", &[("demo/Main.java", source)], &["demo.Main"]);
    let workspace = Workspace::new("supplier-recursive-repeated");
    let file = workspace.0.join("Bad.java");
    // A second declared bound makes javac reject the instantiation against the target.
    for (bound, target) in [
        ("Comparable<X> & java.io.Serializable", "Comparable<?>"),
        ("Iterable<X> & Runnable", "Iterable<?>"),
    ] {
        let source = format!(r#"import java.util.function.Supplier;
class Bad {{
    static <X extends {bound}> X value() {{ return null; }}
    static <T> T get(Supplier<T> s) {{ return s.get(); }}
    static void take({target} c) {{}}
    void test() {{ take(get(() -> value())); }}
}}"#);
        std::fs::write(&file, source).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{bound}: {output:?}");
        }
    }
}

#[test]
fn an_unchecked_call_contributes_its_erased_array_result() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<A> { A a; Box(A a) { this.a = a; } }
    static List raw = new ArrayList();
    @SuppressWarnings("unchecked")
    static <A> A[] array(Function<String, List<A>> f) { return (A[]) f.apply("").toArray(new Number[0]); }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static void show(Object o) { System.out.println("object " + o); }
    static void show(Number[] o) { System.out.println("numbers " + o.length); }
    public static void main(String[] args) {
        boolean b = args.length == 0;
        show(run(() -> array(k -> b ? raw : Arrays.asList(1, 2.0))));
        var x = new Box<>(array(k -> { if (b) return raw; return Arrays.asList(1, 2.0); }));
        show(x.a);
        var y = run(() -> new Box<>(array(k -> raw))).a;
        show(y);
        Box<? super Number[]> z = new Box<>(array(k -> b ? new ArrayList() : Arrays.asList(1, 2)));
        show(z.a);
    }
}"#;
    compare_program("erased-array-result", source);
    compare_diagnostics(
        "erased-array-result-errors",
        &[("T.java", r#"import java.util.*;
import java.util.function.*;
class T {
    static <A> A[] array(Function<String, List<A>> f) { return null; }
    static <T> T run(Supplier<T> s) { return null; }
    void test(List raw, boolean b) {
        Comparable<?>[] x = run(() -> array(k -> b ? raw : Arrays.asList(1, 2.0)));
    }
}"#)],
        &[],
    );
}

#[test]
fn an_unchecked_variable_arity_callback_erases_the_result_before_the_target_joins() {
    let source = |second: &str| format!(r#"import java.util.*;
import java.util.function.*;
class T {{
    static class Box<A> {{ }}
    @SafeVarargs static <A> Box<A> all(Function<String, List<A>> f, Function<String, List<A>>... g) {{ return null; }}
    void test(List raw, List<Integer> li) {{
        Box<String> x = all(k -> li, k -> {second});
    }}
}}"#);
    compare_diagnostics("unchecked-varargs-callback", &[("T.java", &source("raw"))], &["-Xlint:unchecked"]);
    let workspace = Workspace::new("checked-varargs-callback");
    let file = workspace.0.join("T.java");
    std::fs::write(&file, source("li")).unwrap();
    assert_eq!(ravac().arg(&file).output().unwrap().status.code(), Some(1));
}

#[test]
fn a_variable_arity_callback_is_not_compared_with_the_array() {
    let source = |second: &str| format!(r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {{
    @SafeVarargs static <A> List<A> all(Function<String, List<A>> f, Function<String, List<A>>... g) {{ return g[0].apply("a"); }}
    static <T> T id(T t) {{ return t; }}
    public static void main(String[] args) {{
        List raw = List.of(1);
        List<String> ls = List.of("s");
        boolean b = args.length == 0;
        var x = all(k -> raw, {second});
        var y = all(k -> null, {second});
        System.out.println("" + x + y);
    }}
}}"#);
    for second in ["k -> b ? List.of() : ls", "k -> { if (b) return ls; return List.of(); }", "k -> id(ls)"] {
        compare_program("varargs-callback-after-raw", &source(second));
    }
    let workspace = Workspace::new("varargs-callback-mismatch");
    let file = workspace.0.join("Main.java");
    std::fs::write(&file, source("k -> b ? \"a\" : ls")).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        assert_eq!(compiler.arg(&file).output().unwrap().status.code(), Some(1));
    }
}

#[test]
fn an_array_branch_does_not_bound_the_sibling_call() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return null; }
    static <A extends Comparable<? super A>> A none() { return null; }
    @SuppressWarnings("unchecked") static <A> A[] array(Function<String, List<A>> f) { return (A[]) f.apply("a").toArray(); }
    static <T> void show(T t) { System.out.println(t == null ? "null" : t.getClass().getSimpleName()); }
    static <T extends java.io.Serializable> void serial(T t) { show(t); }
    public static void main(String[] args) {
        boolean b = args.length > 0;
        show(b ? none() : new String[0]);
        show(b ? max(k -> List.of(k)) : array(k -> List.of(k)));
        serial(b ? none() : new String[0]);
        System.out.println(Optional.ofNullable(b ? max(k -> List.of("s")) : array(k -> List.of(k))).get().getClass());
        System.out.println(Map.of(1, b ? array(k -> null) : none() == null ? 1 : 2));
    }
}"#;
    compare_program("array-branch-recursive-sibling", source);
    both_reject("array-branch-recursive-sibling-errors", r#"class Bad {
    static <A extends Comparable<? super A>> A none() { return null; }
    static <T extends Number> void number(T t) { }
    void test(boolean b) { number(b ? none() : new String[0]); }
}"#);
}

#[test]
fn a_nested_call_with_a_recursive_bound_is_inferred_against_a_class_target() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <A extends Comparable<A>> A same(A a) { return a; }
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return null; }
    static <E> E none() { return null; }
    static <F> F id(F f) { return f; }
    static <T> Optional<T> inner(Supplier<Optional<T>> s) { return s.get(); }
    public static void main(String[] args) {
        Optional<String> a = same(none());
        Number b = same(none());
        Optional<String> c = max(k -> List.of());
        Optional<String> d = max((String k) -> List.of());
        Optional<String> e = same(id(none()));
        Object f = inner(() -> max(k -> List.of()));
        System.out.println("" + a + b + c + d + e + f);
    }
}"#;
    compare_program("class-target-recursive-bound", source);
    for call in ["id(same(none()))", "id(same(id(none())))"] {
        both_reject("class-target-recursive-bound-errors", &format!(r#"class Bad {{
    static <A extends Comparable<A>> A same(A a) {{ return a; }}
    static <E> E none() {{ return null; }}
    static <F> F id(F f) {{ return f; }}
    java.util.Optional<String> x = {call};
}}"#));
    }
    both_reject("class-target-recursive-diamond-errors", r#"import java.util.*;
import java.util.function.*;
class Bad {
    static class Box<A> { Box(A a) { } }
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return null; }
    static Box<?> box;
    void test(boolean b) { Box<Box<?>> x = new Box<>(b ? max(k -> List.of()) : box); }
}"#);
}

#[test]
fn a_branch_beside_a_captured_argument_keeps_the_capture_of_its_bound() {
    let source = r#"package demo;
import java.util.*;
public class Main {
    static <B> B second(boolean b, B value) { return value; }
    static <B> B first(Object o, List<B> values) { return values.get(0); }
    public static void main(String[] args) {
        Optional<? extends List<?>> list = Optional.of(List.of("a"));
        Optional<? extends Comparable<?>> comparable = Optional.of(1);
        var x = second(!list.isPresent(), list.get());
        System.out.println(x.get(0));
        System.out.println(first(args.length == 0 ? 1 : "b", list.get()));
        var entry = Map.entry(args.length == 0 ? 1 : args, comparable.get());
        System.out.println(entry.getValue());
    }
}"#;
    compare_program("branch-beside-captured-argument", source);
    both_reject("branch-beside-captured-argument-errors", r#"import java.util.*;
class Bad {
    static <B> B first(boolean b, List<B> x, List<B> y) { return null; }
    void test(Optional<? extends List<?>> list) { first(!list.isPresent(), list.get(), list.get()); }
}"#);
}

#[test]
fn a_switch_result_without_a_common_bound_rules_out_the_wildcard_overload() {
    compare_program("switch-argument-wildcard-overload", r#"package demo;
public class Main {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static void pick(Object o) { System.out.println("object"); }
    static void pick(Comparable<?> c) { System.out.println("comparable"); }
    public static void main(String[] args) {
        int i = args.length;
        pick(switch (i) { case 1 -> 1; default -> value(); });
        pick(switch (i) { case 1 -> null; default -> value(); });
        pick(switch (i) { case 1 -> 1; default -> "a"; });
    }
}"#);
}

#[test]
fn a_switch_argument_reports_the_failed_inference_of_its_result() {
    let calls = r#"
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <T> T two(T a, T b) { return b; }
    static <T> T call(T a, Function<String, T> f) { return f.apply("a"); }
    static void pass(Comparable<?> c) { System.out.println(c); }
    static void any(Object c) { System.out.println(c); }"#;
    for result in ["two(value(), \"s\")", "call(value(), k -> k)", "call(value(), k -> null)"] {
        both_reject("switch-argument-inference", &format!(r#"import java.util.function.*;
class Bad {{{calls}
    void test(int i) {{ pass(switch (i) {{ case 1 -> 1; default -> {result}; }}); }}
}}"#));
    }
    compare_program("switch-argument-inference-valid", &format!(r#"package demo;
import java.util.function.*;
public class Main {{{calls}
    public static void main(String[] args) {{
        int i = args.length;
        pass(switch (i) {{ case 1 -> 1; default -> call(value(), k -> 2); }});
        any(switch (i) {{ case 1 -> 1; default -> two(value(), "s"); }});
        any(switch (i) {{ case 1 -> 1; default -> call(value(), k -> k); }});
    }}
}}"#));
}

#[test]
fn a_wildcard_result_is_captured_before_its_variable_is_known() {
    let calls = r#"
    static <A> List<? super A> lower(Function<? super String, ? extends A> f, Function<? super A, ? extends Collection<? extends A>> g) { return new ArrayList<>(); }
    static <A> List<? extends A> upper(Function<String, ? extends List<? extends A>> f) { return new ArrayList<>(); }"#;
    compare_program("captured-wildcard-result", &format!(r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {{{calls}
    static String take(List<String> l) {{ return "list"; }}
    static <A> String take(Collection<A> l) {{ return "collection"; }}
    public static void main(String[] args) {{
        List raw = List.of();
        System.out.println(take(lower(k -> k, k -> raw)) + take(upper(k -> raw)) + take(List.of()));
    }}
}}"#));
    both_reject("captured-wildcard-result-errors", &format!(r#"import java.util.*;
import java.util.function.*;
class Bad {{{calls}
    static void take(List<Integer> l) {{ }}
    void test(List raw) {{ take(lower(k -> k, k -> List.of(k))); }}
}}"#));
}

/// Both compilers reject the class `Bad`, possibly with different diagnostics.
fn both_reject(name: &str, source: &str) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        assert_eq!(compiler.arg(&file).output().unwrap().status.code(), Some(1));
    }
}

#[test]
fn a_lambda_result_is_inferred_with_a_variable_below_a_recursive_one() {
    let source = r#"package demo;
import java.util.function.*;
interface Self<X> {}
interface I {}
class Main {
    static <X extends Self<X>, Y extends X> X dep() { return null; }
    static <R> R run(Supplier<R> s) { return s.get(); }
    static <P, R> R apply(Function<P, R> s) { return s.apply(null); }
    public static void main(String[] args) {
        I x = run(() -> dep());
        Self<?> w = run(() -> { return dep(); });
        Object o = run(() -> dep());
        I y = apply(q -> dep());
        System.out.println(x + " " + w + " " + o + " " + y);
    }
}"#;
    assert_eq!(compare_program("recursive-lambda-result", source), b"null null null null\n");
    let errors = compare_diagnostics(
        "recursive-lambda-result-invalid",
        &[("T.java", r#"import java.util.function.*;
interface Self<X> {}
interface I {}
class T {
    static <X extends Self<X>, Y extends X> X dep() { return null; }
    static <R> R run(Supplier<R> s) { return s.get(); }
    void m() { I x = run(() -> run(() -> dep())); }
}"#)],
        &[],
    );
    assert!(!errors.is_empty());
}

#[test]
fn a_nested_captured_result_falls_back_to_its_bound() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> sup(A a) { return new ArrayList<>(List.of(a)); }
    static <A> Map<? super A, ? super A> map(A a) { return new HashMap<>(Map.of(a, a)); }
    static <P, R> R run(Function<P, R> f) { return f.apply(null); }
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        List<Object> a = run(q -> sup(new Object()));
        Map<Object, Object> b = run(q -> map(new Object()));
        Optional<List<Object>> c = Optional.of(new Object()).map(q -> sup(q));
        List<Object> d = id(id(sup(new Object())));
        System.out.println(a.size() + " " + b.size() + " " + c.get().size() + " " + d.size());
    }
}"#;
    assert_eq!(compare_program("captured-lambda-result", source), b"1 1 1 1\n");
    for target in ["List<String>", "List<Integer>"] {
        let workspace = Workspace::new("captured-lambda-result-invalid");
        std::fs::write(workspace.0.join("T.java"), format!(r#"import java.util.*;
import java.util.function.*;
class T {{
    static <A> List<? super A> sup(A a) {{ return null; }}
    static <R> R run(Supplier<R> f) {{ return null; }}
    void m() {{ {target} a = run(() -> sup("")); }}
}}"#)).unwrap();
        for mut compiler in [common::jdk("javac"), ravac()] {
            let output = compiler.current_dir(&workspace.0).arg("T.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{target}");
        }
    }
}

#[test]
fn an_array_constructor_reference_gives_its_input_type() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
class Main {
    static <X, Y> Function<X, Y> wrap(Function<? super X, ? extends Y> f) { return f::apply; }
    public static void main(String[] args) {
        var a = Stream.of(2).collect(Collectors.mapping(String[]::new, Collectors.toList()));
        Object b = Stream.of(1).collect(Collectors.groupingBy(int[]::new, Collectors.toList())).size();
        var c = wrap(int[][]::new).apply(3);
        List<int[]> d = Stream.of(4).collect(Collectors.mapping(args.length == 0 ? int[]::new : null, Collectors.toList()));
        System.out.println(a.get(0).length + " " + b + " " + c.length + " " + d.get(0).length);
    }
}"#;
    assert_eq!(compare_program("array-constructor-input", source), b"2 1 3 4\n");
    for body in [
        "Stream.of(1L).collect(Collectors.mapping(int[]::new, Collectors.toList()));",
        "wrap('c', int[]::new);",
        "wrap(\"\", int[]::new);",
    ] {
        both_reject("array-constructor-input-invalid", &format!(r#"import java.util.function.*;
import java.util.stream.*;
class T {{
    static <X, Y> Y wrap(X x, Function<X, Y> f) {{ return null; }}
    void m() {{ {body} }}
}}"#));
    }
}

#[test]
fn a_referenced_method_keeps_only_the_variables_of_its_result() {
    let source = r#"package demo;
import java.util.function.*;
interface Self<X> {}
interface I {}
class Main {
    static <X extends Self<X>, Y extends X> X dep() { return null; }
    static <X extends Self<X>, Y extends X> X from(Object o) { return null; }
    <X extends Self<X>, Y extends X> X own() { return null; }
    static <R> R run(Supplier<R> s) { return s.get(); }
    static <P, R> R apply(P p, Function<P, R> f) { return f.apply(p); }
    public static void main(String[] args) {
        I x = run(Main::dep);
        Self<?> w = run(Main::dep);
        I y = apply("", Main::from);
        I z = run(new Main()::own);
        I u = apply(new Main(), Main::own);
        I c = run(args.length == 0 ? Main::dep : null);
        System.out.println(x + " " + w + " " + y + " " + z + " " + u + " " + c);
    }
}"#;
    assert_eq!(compare_program("recursive-reference-result", source), b"null null null null null null\n");
    for body in ["int[] x = run(T::dep);", "String x = run(T::number);"] {
        both_reject("recursive-reference-result-invalid", &format!(r#"import java.util.function.*;
interface Self<X> {{}}
class T {{
    static <X extends Self<X>, Y extends X> X dep() {{ return null; }}
    static <X extends Number, Y extends X> X number() {{ return null; }}
    static <R> R run(Supplier<R> s) {{ return s.get(); }}
    void m() {{ {body} }}
}}"#));
    }
}

#[test]
fn a_generic_call_accepts_the_captured_result_of_a_reference() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> sup(A a) { return new ArrayList<>(List.of(a)); }
    static <P, R> R run(P p, Function<P, R> f) { return f.apply(p); }
    static <P> int size(P p, Function<P, List<String>> f) { return f.apply(p).size(); }
    static <T> T id(T t) { return t; }
    record Box<P, R>(P p, Function<P, R> f) {}
    public static void main(String[] args) {
        boolean b = args.length == 0;
        List<Object> a = run(new Object(), Main::sup);
        List<Object> c = id(run(new Object(), b ? Main::sup : null));
        List<Object> d = run(new Object(), switch (args.length) { case 0 -> Main::sup; default -> null; });
        Optional<List<Object>> e = Optional.of(new Object()).map(Main::sup);
        Box<Object, List<Object>> f = new Box<>(new Object(), Main::sup);
        int g = size(new Object(), Main::sup);
        System.out.println(a.size() + " " + c.size() + " " + d.size() + " " + e.get().size()
            + " " + f.f().apply("").size() + " " + g);
    }
}"#;
    assert_eq!(compare_program("captured-reference-result", source), b"1 1 1 1 1 1\n");
    for body in [
        "Function<Object, List<Object>> f = T::sup;",
        "fixed(T::sup);",
        "List<Object> a = T.<Object, List<Object>>run(new Object(), T::sup);",
        "List<String> a = run(1, T::sup).get(0);",
        "Set<Object> a = run(new Object(), T::sup);",
    ] {
        both_reject("captured-reference-result-invalid", &format!(r#"import java.util.*;
import java.util.function.*;
class T {{
    static <A> List<? super A> sup(A a) {{ return null; }}
    static <P, R> R run(P p, Function<P, R> f) {{ return null; }}
    static void fixed(Function<Object, List<Object>> f) {{}}
    void m() {{ {body} }}
}}"#));
    }
}

#[test]
fn an_implicit_lambda_is_inferred_in_the_graph_of_its_call() {
    let source = r#"package demo;
import java.io.Serializable;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
class Main {
    static class Box<T> { Box(T t) {} }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> T id(T t) { return t; }
    static <T> List<T> va(T... ts) { return new ArrayList<>(Arrays.asList(ts)); }
    static <A, B extends A> B pick(A a, Function<String, List<B>> f) { return null; }
    static <A, B extends List<A> & Serializable> B inter(Function<String, List<A>> f) { return null; }
    static <Q extends Integer> void variable() {
        Q x = pick(1, k -> null);
        System.out.println(x);
    }
    static void intersection() {
        List<Box<Object>> x = run(() -> va(id(inter(k -> null))));
        System.out.println(x);
    }
    static void returned(boolean b, List<? extends Number> ln, Box<String> bs) {
        Object x = Stream.of(run(() -> {
            if (b) return run(() -> { if (b) return ln.stream().toList(); return ln; });
            return pick(1, k -> List.of(bs));
        }), 1).toList();
        System.out.println(x);
    }
    public static void main(String[] args) {
        Main.<Integer>variable();
        intersection();
        returned(true, List.of(1), null);
    }
}"#;
    assert_eq!(compare_program("implicit-lambda-graph", source), b"null\n[null]\n[[1], 1]\n");
}

#[test]
fn an_implicit_lambda_in_the_graph_of_its_call_must_fit() {
    both_reject("implicit-lambda-graph-bad-1", r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A, B extends A> B pick(A a, Function<String, List<B>> f) { return null; }
    static <Q extends Integer> void m() { Q x = pick(1, k -> List.of("")); }
}"#);
}

#[test]
fn a_diamond_takes_the_erased_type_of_a_nested_call() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static class Box<T> { final T t; Box(T t) { this.t = t; } Box(Supplier<T> s) { t = s.get(); } }
    static class Num<N extends Number> { Num(N n) {} }
    static <A> A fixed(Supplier<Box<String>> s, A a) { return a; }
    static <A> A result(Function<String, List<A>> f) { return f.apply("r").get(0); }
    static void m(Box box, List<Integer> li) {
        Box<Integer> x = new Box<>(fixed(() -> box, result(k -> li)));
        Object y = new Box<>(fixed(() -> box, result(k -> List.of("s")))).t;
        System.out.println(x.t + " " + y);
    }
    public static void main(String[] args) { m(new Box("raw"), List.of(1)); }
}"#;
    assert_eq!(compare_program("diamond-erased-nested", source), b"1 s\n");
}

#[test]
fn a_diamond_checks_the_erased_type_of_a_nested_call_against_its_bound() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static class Box<T> { }
    static class Num<N extends Number> { Num(N n) {} }
    static <A> A fixed(Supplier<Box<String>> s, A a) { return a; }
    static <A> A result(Function<String, List<A>> f) { return null; }
    static void m(Box box, List<Integer> li) { Object x = EXPR; }
}"#;
    for (i, expr) in [
        "new Num<>(fixed(() -> box, result(k -> li)))",
        "new ArrayList<>(fixed(() -> box, result(k -> List.of(li))))",
    ].into_iter().enumerate() {
        both_reject(&format!("diamond-erased-bad-{i}"), &source.replace("EXPR", expr));
    }
}

#[test]
fn a_capture_above_another_capture_gets_its_upper_bound() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static class Cell<T> { final T t; Cell(T t) { this.t = t; } }
    static <A> List<? super A> sink(Function<String, A> f) { return new ArrayList<Object>(List.of(f.apply("s"))); }
    static <A> Map<? super A, ? extends A> both(Function<String, A> f) { return Map.of(); }
    static <T> T id(T t) { return t; }
    static <A> A run(Supplier<? extends A> s) { return s.get(); }
    static void m(List<? extends Number> ln, List<? super Integer> lsi) {
        System.out.println(run(() -> sink(j -> ln.get(0))).add(""));
        System.out.println(id(sink(j -> ln.get(0))).add(""));
        run(() -> { return sink(j -> lsi.get(0)); }).add("");
        List<Object> x = List.of(id(sink(k -> ln.get(0))));
        List<Object> y = List.of(id(sink(k -> lsi.get(0))));
        System.out.println(x + " " + y);
        System.out.println(new Cell<>(id(sink(k -> both(j -> ln.get(0))))).t);
        System.out.println(new Cell<>(id(sink(j -> ln.get(0)))).t.add(""));
    }
    public static void main(String[] args) { m(List.of(1), new ArrayList<>(List.of(2))); }
}"#;
    assert_eq!(compare_program("nested-capture-upper", source), b"true\ntrue\n[[1]] [[2]]\n[{}]\ntrue\n");
}

#[test]
fn a_capture_above_another_capture_stays_for_a_proper_target() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> sink(Function<String, A> f) { return null; }
    static <A> A run(Supplier<? extends A> s) { return s.get(); }
    static void plain(Supplier<List<Object>> s) {}
    static void m(List<? extends Number> ln) { EXPR }
}"#;
    for (i, expr) in [
        "plain(() -> sink(j -> ln.get(0)));",
        "Main.<List<Object>>run(() -> sink(j -> ln.get(0)));",
        r#"run(() -> sink(j -> 1)).add("");"#,
    ].into_iter().enumerate() {
        both_reject(&format!("nested-capture-proper-{i}"), &source.replace("EXPR", expr));
    }
}

#[test]
fn a_diamond_takes_a_nested_capture_above_object() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static class Box<T> { final T t; Box(T t) { this.t = t; } Box(Supplier<T> s) { t = s.get(); } }
    static <A> List<? super A> sink(Function<String, A> f) { return new ArrayList<>(); }
    public static void main(String[] args) {
        Object x = new Box<>(sink(k -> null)).t;
        var y = new Box<>(sink(k -> new Object()));
        System.out.println(x + " " + y.t.add(""));
    }
}"#;
    assert_eq!(compare_program("diamond-capture-object", source), b"[] true\n");
}

#[test]
fn a_diamond_keeps_a_nested_capture_of_object() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static class Box<T> { final T t; Box(T t) { this.t = t; } }
    static class All<T> { final T[] ts; @SafeVarargs All(T... ts) { this.ts = ts; } }
    static <A> List<? super A> of(A a) { return new ArrayList<>(List.of(a)); }
    public static void main(String[] args) {
        Object value = "v";
        var x = new Box<>(of(value));
        System.out.println(x.t.add("") + " " + new Box<>(new Box<>(of(value))).t.t);
        System.out.println(new All<>(of(value), of(value)).ts.length);
    }
}"#;
    assert_eq!(compare_program("diamond-keeps-object-capture", source), b"true [v]\n2\n");
    let bad = source.replace("var x = new Box<>(of(value));", "List<Object> l = new Box<>(of(value)).t; var x = new Box<>(of(value));");
    both_reject("diamond-object-capture", &bad);
}

#[test]
fn nested_diamonds_take_the_instantiation_of_the_variable_that_stands_for_theirs() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
public class Main {
    static class Box<T> { Box(T t) { } Box(Box<? extends T> b) { } }
    static <T> T id(T t) { return t; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    public static void main(String[] args) {
        List<Number> argument = id(new ArrayList<>(new HashSet<>(List.of(1))));
        List<List<Number>> element = List.of(new ArrayList<>(new HashSet<>(Set.of(1))));
        List<? super Integer> wildcard = id(new ArrayList<>(new LinkedList<>(new HashSet<>(List.of(1)))));
        List<Number> returned = run(() -> new ArrayList<>(new HashSet<>(List.of(1))));
        Map<String, List<Object>> value = Map.of("a", new ArrayList<>(new TreeSet<>(List.of("x"))));
        Map<String, Set<Object>> mapped = Stream.of("k")
            .collect(Collectors.toMap(k -> k, k -> new HashSet<>(new LinkedHashSet<>(List.of(k)))));
        Box<Number> own = id(new Box<>(new Box<>(new Box<>(1))));
        List<Number> anonymous = id(new ArrayList<>(new HashSet<>(List.of(1)) { }));
        System.out.println(argument + "" + element + wildcard + returned + value + mapped + anonymous);
    }
}"#;
    compare_class_files("merged-nested-diamonds", &[("demo/Main.java", source)], &["demo.Main"]);
    let diagnostics = compare_diagnostics(
        "merged-nested-diamonds-errors",
        &[("T.java", r#"import java.util.*;
class T {
    static <T> T id(T t) { return t; }
    void m() {
        List<String> a = id(new ArrayList<>(new HashSet<>(List.of(1))));
        List<List<Long>> b = List.of(new ArrayList<>(new HashSet<>(Set.of(1))));
    }
}"#)],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err").count(), 2, "{diagnostics}");
}

#[test]
fn equal_bounds_from_different_declarations_keep_nested_variables_apart() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<T> { }
    static class Two<T> extends Box<T> { Two(T a, T b) { } }
    static List<Integer> first, second;
    static Integer source() { return 1; }
    static List<Integer> list() { return first; }
    static <T> T id(T t) { return t; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> Box<T> two(T a, T b) { return new Two<>(a, b); }
    public static void main(String[] args) {
        Box<Number> same = id(new Two<>(run(() -> 2), source()));
        Box<Number> binary = id(new Two<>(run(() -> 2), Integer.valueOf(3)));
        Box<Number> both = id(two(run(() -> Integer.valueOf(2)), Integer.valueOf(3)));
        Box<Number> nested = id(two(1, run(() -> id(Integer.valueOf(3)))));
        Box<Collection<? extends Number>> field = id(two(run(() -> first), first));
        Box<Collection<? extends Number>> fields = id(two(run(() -> first), second));
        Box<Collection<? extends Number>> method = id(two(run(() -> list()), list()));
    }
}"#;
    compare_class_files("equal-bound-instances", &[("demo/Main.java", source)], &["demo.Main"]);
}

#[test]
fn a_generic_reference_result_is_captured_without_other_bounds() {
    let source = r#"package demo;
import java.util.*;
import java.util.stream.*;
class Main {
    static <A> List<? extends A> ext(A a) { return List.of(a); }
    public static void main(String[] args) {
        List<? extends List<? extends String>> a = Stream.of("x").map(Main::ext).toList();
        Stream<List<? extends String>> b = Stream.of("y").map(Main::ext);
        Optional<List<? extends String>> c = Optional.of("z").map(Main::ext);
        List<List<? extends String>> d = Stream.of("w").<List<? extends String>>map(Main::ext).toList();
        List<String> e = Stream.of("v").map(Main::ext).flatMap(List::stream).collect(Collectors.toList());
        System.out.println(a + " " + b.toList() + " " + c.get() + " " + d + " " + e);
    }
}"#;
    assert_eq!(compare_program("captured-reference-without-bounds", source), b"[[x]] [[y]] [z] [[w]] [v]\n");
    for body in [
        "List<List<? extends String>> a = Stream.of(\"\").map(T::ext).toList();",
        "List<Class<? extends String>> a = Stream.of(\"\").map(T::cls).toList();",
        "var a = Stream.of(\"\").map(T::ext).toList(); List<List<? extends String>> b = a;",
    ] {
        both_reject("captured-reference-without-bounds-invalid", &format!(r#"import java.util.*;
import java.util.stream.*;
class T {{
    static <A> List<? extends A> ext(A a) {{ return null; }}
    static <A> Class<? extends A> cls(A a) {{ return null; }}
    void m() {{ {body} }}
}}"#));
    }
}

#[test]
fn a_branching_argument_is_not_captured_against_a_wildcard_formal() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static <A extends Comparable<? super A>> A max(Collection<? extends A> c) { return Collections.max(c); }
    static <A> A first(List<? extends A> l) { return l.get(0); }
    static int select(boolean b, List<Integer> l, List<Integer> m) {
        switch (max(b ? l : m)) { case 1: return 10; case 3: return 30; }
        return switch (first(switch (l.size()) { case 1 -> m; default -> l; })) { case 2 -> 20; default -> 0; };
    }
    public static void main(String[] args) {
        System.out.println(select(true, List.of(1), List.of(2)) + select(false, List.of(1), List.of(3)) + select(false, List.of(4), List.of(2)));
    }
}"#;
    assert_eq!(compare_program("branching-argument-selector", source), b"60\n");
}

#[test]
fn a_chained_generic_call_makes_a_conditional_a_poly_expression() {
    let source = r#"package demo;
import java.util.*;
import java.util.stream.*;
class Main {
    static Long count(List<String> l) { return l == null ? 0L : l.stream().collect(Collectors.counting()); }
    static Integer last(boolean b, List<String> l) {
        return b ? l.stream().collect(Collectors.collectingAndThen(Collectors.toList(), v -> null)) : 1;
    }
    public static void main(String[] args) {
        System.out.println(count(null) + " " + count(List.of("a")) + " " + last(true, List.of()) + " " + last(false, null));
    }
}"#;
    assert_eq!(compare_program("chained-generic-conditional", source), b"0 1 null 1\n");
    both_reject("chained-generic-conditional-target", r#"import java.util.*;
import java.util.stream.*;
class T { long m(boolean b, List<String> l) { return b ? 1 : l.stream().collect(Collectors.collectingAndThen(Collectors.toList(), v -> 1)); } }"#);
}

#[test]
fn doubled_parentheses_hide_a_primitive_lambda_result() {
    common::compare_program(
        "doubled-parentheses",
        r#"package demo;
import java.util.function.*;
class Main { static <A> int q(Function<String, A> f) { return 1; } static int q(ToIntFunction<String> f) { return 2; }
 interface P { int p(int a); } interface Q { Integer p(int a); } static int r(P p) { return 1; } static int r(Q p) { return 2; }
 public static void main(String[] a) { int n = 1; Integer w = 2; boolean b = true;
 System.out.println(q((String x) -> { return (((n))); })); System.out.println(q((String x) -> (n) + ((1)))); System.out.println(q((String x) -> ((n + 1))));
 System.out.println(q((String x) -> b ? ((n)) : 1)); System.out.println(q((String x) -> b ? (n) : 1)); System.out.println(q((String x) -> (b ? n : 1))); System.out.println(q((String x) -> ((int) n)));
 System.out.println(q((String x) -> ((w)))); System.out.println(q((String x) -> (w))); System.out.println(q((String x) -> ((
   n))));
 System.out.println(r((int x) -> ((x)))); System.out.println(r((int x) -> (x)));
 } }"#,
    );
}
