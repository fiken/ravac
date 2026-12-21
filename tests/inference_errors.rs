mod common;

use common::{compare_diagnostics, compare_program};

#[test]
fn generic_competitor_keeps_the_ambiguity_and_the_failed_target() {
    let source = r#"class Overloads {
    interface Op<A,B> { B apply(A arg); }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static Object pick(java.util.List<?> x) { return "list"; }
    static <X extends String> Object pick(X x) { return x; }
    static Object test() { return pick(id(call(any(), any(), x -> null))); }
}"#;
    let errors = compare_diagnostics("object-parent-ambiguous", &[("Overloads.java", source)], &[]);
    assert!(errors.contains("compiler.err.ref.ambiguous") && errors.contains("compiler.err.cant.apply.symbol"), "{errors}");
    let mut lines = source.lines().collect::<Vec<_>>();
    lines.swap(5, 6);
    let reversed = lines.join("\n");
    let errors = compare_diagnostics("object-parent-reversed", &[("Overloads.java", &reversed)], &[]);
    assert!(errors.contains("compiler.err.ref.ambiguous") && errors.contains("compiler.err.prob.found.req"), "{errors}");
    let selected = source.replace("java.util.List<?>", "CharSequence");
    let errors = compare_diagnostics("object-parent-specific", &[("Overloads.java", &selected)], &[]);
    assert!(!errors.contains("compiler.err.ref.ambiguous") && errors.contains("java.lang.String,java.lang.Object"), "{errors}");
}

#[test]
fn identity_resolves_the_unconstrained_parent_before_the_outer_target() {
    let source = r#"class Visible {
    interface Op<A,B> { B apply(A arg); }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static String pick(Object x) { return "o"; }
    static String pick(Runnable x) { return "r"; }
    static void test() {
        String s = pick(id(call(any(), any(), x -> x)));
        Runnable r = id(call(any(), null, x -> null));
        Object o = id(call(any(), any(), x -> x));
    }
}"#;
    let errors = compare_diagnostics("parent-object-target", &[("Visible.java", source)], &[]);
    assert!(errors.contains("kindname.method, pick, java.lang.Runnable, java.lang.Object"), "{errors}");
    assert!(errors.contains("Visible.java:10:24: compiler.err.prob.found.req"), "{errors}");

    let null_input = source.replace("call(any(),", "call(null,");
    let errors = compare_diagnostics("parent-null-input", &[("Visible.java", &null_input)], &[]);
    assert!(errors.contains("kindname.method, pick, java.lang.Runnable, java.lang.Object"), "{errors}");
    assert!(errors.contains("Visible.java:10:24: compiler.err.prob.found.req"), "{errors}");

    let varargs = source.replace("pick(Object x)", "pick(java.io.Serializable x)")
        .replace("pick(Runnable x)", "pick(Object... x)");
    let errors = compare_diagnostics("parent-array-target", &[("Visible.java", &varargs)], &[]);
    assert!(errors.contains("kindname.method, pick, java.lang.Object[], java.lang.Object"), "{errors}");
}

#[test]
fn generic_argument_keeps_the_fresh_parent_and_child_in_the_diagnostic() {
    let source = r#"class Main {
    interface Op<A,B> { B apply(A arg); }
    static <X extends Comparable<X>> X value() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static <X,Y> Y pick(X x) { return null; }
    static String pick(int[] a) { return "array"; }
    static String test() {
        return pick(call(value(), any(), x -> x));
    }
}"#;
    let errors = compare_diagnostics("fresh-parent-argument", &[("Main.java", source)], &[]);
    assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
    for (label, branch) in [
        ("fresh-parent-conditional", "flag ? call(value(), any(), x -> x) : null"),
        ("fresh-parent-switch", "switch (flag ? 1 : 0) { case 0 -> any(); default -> call(value(), any(), x -> x); }"),
    ] {
        let input = source.replace("test()", "test(boolean flag)").replace("call(value(), any(), x -> x)", branch);
        let errors = compare_diagnostics(label, &[("Main.java", &input)], &[]);
        assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
        let missing = input.replace("flag ?", "missing ?");
        let errors = compare_diagnostics(&format!("{label}-missing"), &[("Main.java", &missing)], &[]);
        assert!(errors.contains("kindname.variable, missing"), "{errors}");
        assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
    }
    let invalid = source.replace("test()", "test(boolean flag)")
        .replace("pick(call(value(), any(), x -> x))",
            "pick(flag ? (missing ? call(value(), any(), x -> x) : null) : null)");
    let errors = compare_diagnostics("fresh-parent-nested-condition", &[("Main.java", &invalid)], &[]);
    assert!(errors.contains("kindname.variable, missing"), "{errors}");
    let sibling = invalid.replace("missing ?", "flag ?").replace(" : null) :", " : missing) :");
    let errors = compare_diagnostics("fresh-parent-missing-sibling", &[("Main.java", &sibling)], &[]);
    assert!(errors.contains("kindname.variable, missing"), "{errors}");
    assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
    let invalid = invalid.replace("missing ?", "1 ?");
    let errors = compare_diagnostics("fresh-parent-condition-type", &[("Main.java", &invalid)], &[]);
    assert!(errors.contains("inconvertible.types: int, boolean"), "{errors}");
    let nested = source
        .replace("static <X,Y> Y pick(X x) { return null; }",
            "static <X> X id(X x) { return x; } static String pick(Object x) { return null; }")
        .replace("pick(call(value(), any(), x -> x))", "pick(id(call(value(), any(), x -> x)))");
    let errors = compare_diagnostics("fresh-parent-nested", &[("Main.java", &nested)], &[]);
    assert!(errors.contains("kindname.method, pick, java.lang.Object, <any>"), "{errors}");
    let interface = nested.replace("pick(int[] a)", "pick(Runnable a)");
    let errors = compare_diagnostics("fresh-parent-interface", &[("Main.java", &interface)], &[]);
    assert!(errors.contains("kindname.method, pick, java.lang.Runnable, <any>"), "{errors}");
    let single = interface.replace("static String pick(Object x) { return null; }", "");
    let errors = compare_diagnostics("fresh-parent-single", &[("Main.java", &single)], &[]);
    assert!(errors.contains("kindname.method, pick, java.lang.Runnable, <any>"), "{errors}");
    let valid = source.replace("call(T t, T u,", "call(T t, U u,");
    assert!(compare_diagnostics("fresh-parent-sibling", &[("Main.java", &valid)], &[]).is_empty());
}

#[test]
fn an_alternate_target_can_supply_the_recursive_type_argument() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    interface Parent extends Comparable<Child> {}
    abstract static class Child implements Parent {}
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X rec() { return null; }
    static <T,U extends T,V extends U> V call(T a, U b, Function<Integer,V> f) { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Comparable<String> s) { return "typed"; }
    static String raw(Object o) { return "object"; }
    static String raw(Comparable s) { return "raw"; }
    static String inherited(Object o) { return "object"; }
    static String inherited(Parent p) { return "inherited"; }
    public static void main(String[] args) {
        System.out.println(pick(call(any(), null, x -> rec())));
        System.out.println(raw(call(any(), null, x -> rec())));
        System.out.println(inherited(call(any(), null, x -> rec())));
    }
}"#;
    let output = compare_program("recursive-target-argument", source);
    assert_eq!(output, b"typed\nraw\ninherited\n");
}

#[test]
fn forwarded_callback_bounds_preserve_the_failing_invocation() {
    let parent = r#"import java.util.function.Function;
class Parent {
    static <X extends java.util.ArrayList<X>> X deep() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Function<V,U> f) { return null; }
    static <X,Y extends X> X fwd(X x) { return x; }
    static <X> X any() { return null; }
    static String pick(Object o) { return "object"; }
    static String pick(Runnable o) { return "specific"; }
    static String test(boolean flag) { return pick(call(deep(), any(), x -> flag ? fwd(num()) : null)); }
}"#;
    let errors = compare_diagnostics("forwarded-parent-conflict", &[("Parent.java", parent)], &[]);
    assert!(errors.contains("incompatible.arg.types.in.lambda"), "{errors}");

    let inner = r#"import java.util.function.Function;
class Outer {
    static <X extends Comparable<X>> X rec() { return null; }
    static <T,U extends T,V extends U> V rev(T t, U u, Function<V,U> f) { return null; }
    static <X extends Number,Y extends X> X wr(Y y) { return null; }
    static <X extends java.util.HashMap<X,X>> X hm() { return null; }
    static String pick(Object o) { return "object"; }
    static String test() { return pick(rev(rec(), null, x -> wr(hm()))); }
    static String other() { return pick(rev(rec(), null, x -> wr(rec()))); }
}"#;
    let errors = compare_diagnostics("inner-forwarding-conflict", &[("Outer.java", inner)], &[]);
    assert!(errors.contains("kindname.method, wr,"), "{errors}");
}

#[test]
fn recursive_callback_result_must_fit_the_alternate_target() {
    let source = r#"import java.util.*;
import java.util.function.Function;
class Acceptance {
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <X extends ArrayList<String>> X fixed() { return null; }
    static <Z extends X,X> X simple(X x) { return x; }
    static <T,U extends T,V extends U> V separate(T t, U u, Function<Integer,V> f) { return null; }
    static String pick(Object value) { return "object"; }
    static String pick(List<?> value) { return "specific"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(flag ? separate(fixed(), null, x -> { return simple(sup()); }) : null));
    }
}"#;
    let errors = compare_diagnostics("callback-alternate-target", &[("Acceptance.java", source)], &[]);
    assert!(errors.contains("kindname.method, pick, java.util.List<?>"), "{errors}");
}

#[test]
fn unbounded_siblings_preserve_fresh_callback_assignment_constraints() {
    let source = r#"import java.util.function.Function;
class Assignment {
    static <X extends Comparable<X>> X val() { return null; }
    static <X> X any() { return null; }
    static <X> X arr(X... xs) { return null; }
    static <T,U extends T,V extends U> V call(T a, T b, Function<V,U> fn) { return null; }
    static <T,U extends T,V extends U> V other(T a, U b, Function<? super V,? extends U> fn) { return null; }
    void test() {
        String a = call(val(), null, x -> any());
        Comparable<?> b = call(val(), any(), x -> arr());
        String c = other(val(), any(), x -> x);
        Object d = call(val(), null, x -> arr());
        String e = call(any(), null, x -> any());
    }
}"#;
    let errors = compare_diagnostics("fresh-callback-assignment", &[("Assignment.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: V, java.lang.String,T,java.lang.Object,U"));
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: V, java.lang.Comparable<?>,T,java.lang.Object,U"));
    assert!(errors.contains("3 errors"), "{errors}");
}

#[test]
fn lifted_return_types_keep_the_applicable_interface_overload() {
    let source = r#"package demo;
public class Main {
    interface F<X> {}
    static <X extends F<Y>, Y extends X> Y value() { return null; }
    static <T, U extends T> U m(T x) { return null; }
    static <A> A id(A x) { return x; }
    static <A> A first(A x, A y) { return x; }
    static <T> String pick(T x) { return "generic"; }
    static String pick(CharSequence x) { return "specific"; }
    public static void main(String[] args) {
        System.out.println(pick(id(first(m(value()), null))));
    }
}"#;
    assert_eq!(compare_program("pending-uppers-interface", source), b"specific\n");
}

#[test]
fn lifted_interface_targets_preserve_cross_recursive_constraints() {
    let source = r#"import java.util.function.Function;
class Cross {
    interface F<X> {}
    interface C extends Comparable<Integer> {}
    static <X extends F<Y>, Y extends X> Y child() { return null; }
    static <X extends F<Y>, Y extends X> X parent() { return null; }
    static <X extends Comparable<X>> X self() { return null; }
    static <T, U extends T> U m(T x) { return null; }
    static <T, U extends T> U mf(T x, Function<T,U> f) { return null; }
    static <A> A id(A x) { return x; }
    static void check(C c) {}
    static void text(CharSequence s) {}
    void test() {
        check(id(mf(child(), x -> self())));
        text(id(id(m(parent()))));
    }
}"#;
    let w = common::Workspace::new("cross-recursive-interface");
    std::fs::write(w.0.join("Cross.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Cross.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("Cross.java:14:") && errors.contains("Cross.java:15:"), "{errors}");
        assert!(errors.contains("2 errors"), "{errors}");
    }
}

#[test]
fn inherited_upper_bounds_do_not_create_a_second_forwarded_target() {
    let source = r#"import java.util.function.Function;
class Bounds {
    static <X extends Enum<X>> X value() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U,W extends V> V call(T x, U y, Function<V,U> f) { return null; }
    static void pick(Runnable[] a) {}
    static void pick(java.io.Serializable x) {}
    void test(boolean flag) { pick(flag ? call(value(), null, x -> low(null)) : null); }
}"#;
    let w = common::Workspace::new("inherited-upper-target");
    std::fs::write(w.0.join("Bounds.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Bounds.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("Bounds.java:8:") && errors.contains("1 error"), "{errors}");
    }
}

#[test]
fn nested_targets_with_two_pending_upper_bounds_have_no_glb() {
    let source = r#"class Mini {
    static <X extends Comparable<X>> X value() { return null; }
    static <A> A id1(A x) { return x; }
    static <B> B id2(B x) { return x; }
    static <C> C id3(C x) { return x; }
    static <T,U extends T> U m(T a) { return null; }
    Object good() { return id2(id1(m(value()))); }
    Object bad() { return id3(id2(id1(m(value())))); }
}"#;
    let w = common::Workspace::new("nested-pending-uppers");
    std::fs::write(w.0.join("Mini.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Mini.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("Mini.java:8:") && errors.contains("compiler.misc.incompatible.upper.bounds: U,"), "{errors}");
        assert!(errors.contains("1 error"), "{errors}");
    }
}

#[test]
fn forwarding_lower_bounds_follow_incorporation_order() {
    let source = r#"import java.util.function.Function;
class ClassInput {
    static <X extends Number> X value() { return null; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static void pick(Integer x) {}
    static void pick(Object o) {}
    static <Z extends X,C extends Z,A extends Z,B extends Y,W extends Y,X,Y extends X> X branch(X x) { return x; }
    static <Y extends X,A extends W,W extends Z,X,Z extends Y,B extends A> X chain(X x) { return x; }
    void test() {
        pick(apply(value(), x -> branch("str")));
        pick(apply(value(), x -> chain("str")));
    }
}"#;
    let errors = compare_diagnostics("forward-order", &[("Order.java", source)], &[]);
    assert!(errors.contains("compiler.misc.lower.bounds: java.lang.String,Z,Y,B,W,C,A,X"));
    assert!(errors.contains("compiler.misc.lower.bounds: java.lang.String,Y,W,Z,B,A,X"));
}

#[test]
fn recursive_lambda_result_constrains_parent_in_direct_and_branch_arguments() {
    let source = r#"import java.util.function.Function;
class Parent {
    static <X extends Enum<X>> X val() { return null; }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U> V call(T t, T u, Function<V,U> fn) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Integer x) { return "specific"; }
    static void consume(String x) {}
    static void test(boolean flag) {
        consume(pick(call(val(), any(), x -> val())));
        consume(pick(call(val(), null, x -> val())));
        consume(pick(flag ? call(val(), any(), x -> val()) : null));
        consume(pick(flag ? call(val(), null, x -> val()) : null));
        consume(pick(switch (flag ? 1 : 0) {
            case 1 -> call(val(), any(), x -> val());
            default -> null;
        }));
    }
}"#;
    let errors = compare_diagnostics("branch-parent", &[("Parent.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X, U,java.lang.Enum<X>"));
    assert!(errors.contains("10 errors"));
    let w = common::Workspace::new("branch-parent-plain");
    std::fs::write(w.0.join("Parent.java"), source).unwrap();
    for mode in ["-Xdiags:compact", "-Xdiags:verbose"] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&w.0).args([mode, "Parent.java"]).output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    }
}

#[test]
fn forwarded_recursive_result_reports_the_inferred_upper_bounds() {
    let source = r#"import java.util.function.Function;
import java.util.List;
class Test {
    static <T,U extends T,V extends U> V call(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X extends java.util.ArrayList<X>,Y extends X> X broken() { return null; }
    static <X,Y extends X,Z extends Y,W> X forward(X x) { return x; }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    void invalid() { pick(call(fixed(), null, x -> forward(list()))); }
    void valid() { pick(call(fixed(), null, x -> forward(num()))); }
    Integer direct() { return call(fixed(), null, x -> forward(list())); }
    Integer priorError() { return call(fixed(), null, x -> forward(broken())); }
}
"#;
    let errors = compare_diagnostics("recursive-forward", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inferred.do.not.conform.to.upper.bounds: Y, Z,java.lang.Integer,java.lang.Object"));
    assert!(errors.contains("4 errors"));
    let workspace = common::Workspace::new("recursive-forward-plain");
    std::fs::write(workspace.0.join("Test.java"), source).unwrap();
    let run = |mut compiler: std::process::Command, option: &str| {
        let output = compiler.current_dir(&workspace.0).args([option, "Test.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    for option in ["-Xdiags:compact", "-Xdiags:verbose"] {
        assert_eq!(run(common::ravac(), option), run(common::jdk("javac"), option));
    }
}

#[test]
fn nullary_calls_check_recursive_bounds_before_invocation_targets() {
    let source = r#"class Pending {
    static class A<X> {}
    static <X extends A<X>, Y extends X> X factory() { return null; }
    static <Y extends X, X extends A<X>> X reversed() { return null; }
    static <X extends Comparable<X>, Y extends X> X byInterface() { return null; }
    static <X extends Number & Comparable<X>, Y extends X> Y bounded() { return null; }
    static Object bad() { return factory(); }
    static Object good1() { return reversed(); }
    static Object good2() { return byInterface(); }
    static Object good3() { return bounded(); }
}
"#;
    let errors = compare_diagnostics("nullary-recursive", &[("Pending.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: Y, Pending.A<X>,X"));
    let workspace = common::Workspace::new("nullary-recursive-plain");
    std::fs::write(workspace.0.join("Pending.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Pending.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn nullary_calls_check_each_recursive_dependency_group() {
    let source = r#"class Distinct {
    static class C<X,Y> {}
    static <Z extends C<Y,Y>, X extends C<X,Y>, Y extends X> Object ordered() { return null; }
    static Object good() { return ordered(); }
    static class A<W> {}
    static <X extends Comparable<X>, Y extends X, W extends A<W>, Z extends W>
        W factory() { return null; }
    static void bad() { factory(); }
}
"#;
    let errors = compare_diagnostics("nullary-distinct", &[("Distinct.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: Z, Distinct.A<W>,W"));
}

#[test]
fn nullary_references_skip_unsolvable_recursive_declarations() {
    let output = compare_program("nullary-reference-overload", r#"package demo;
import java.util.function.Function;
import java.util.function.Supplier;
class Main {
    static class A<X> {}
    static class C extends A<C> {}
    static <X extends A<X>, Y extends X> X f() { return null; }
    static Object f(Object... args) { return "static"; }
    <X extends A<X>, Y extends X> X g() { return null; }
    Object g(Object... args) { return "instance"; }
    public static void main(String[] args) {
        Supplier<Object> a = Main::f;
        Supplier<Object> b = new Main()::g;
        Function<Main, Object> c = Main::g;
        Supplier<C> d = Main::<C, C>f;
        Supplier<C> e = new Main()::<C, C>g;
        Function<Main, C> h = Main::<C, C>g;
        System.out.println(a.get() + ":" + b.get() + ":" + c.apply(new Main()));
        System.out.println(d.get() + ":" + e.get() + ":" + h.apply(new Main()));
    }
}
"#);
    assert_eq!(output, b"static:instance:instance\nnull:null:null\n");
}

#[test]
fn nullary_references_report_the_unsolvable_declaration() {
    let source = r#"class Ref {
    static class A<X> {}
    static <X extends A<X>, Y extends X> X f() { return null; }
    static java.util.function.Supplier<Object> s = Ref::f;
}
"#;
    let errors = compare_diagnostics("nullary-reference", &[("Ref.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: Y, Ref.A<X>,X"));
    let workspace = common::Workspace::new("nullary-reference-plain");
    std::fs::write(workspace.0.join("Ref.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Ref.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn nested_recursive_callback_results_conflict_with_fresh_class_bounds() {
    let source = r#"import java.util.function.Function;
class Linked {
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return f.apply(u); }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends java.util.ArrayList<X>> X arr() { return null; }
    static <X extends Number,Y extends X> Y nums() { return null; }
    static <X extends Number> X bounded(X x) { return x; }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <X> X id(X x) { return x; }
    static void pick(Object x) {}
    static void pick(Runnable x) {}
    void a() { pick(link(num(), null, x -> thru(nums()))); }
    void b() { pick(link(num(), null, x -> bounded(num()))); }
    void c() { pick(link(num(), null, x -> bounded(nums()))); }
    void d() { pick(link(num(), null, x -> id(id(nums())))); }
    void e() { pick(link(arr(), null, x -> bounded(null))); }
    void valid() { pick(link(num(), null, x -> id(val()))); }
}
"#;
    let errors = compare_diagnostics("linked-recursive", &[("Linked.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: Y, V,X"));
    assert!(errors.contains("compiler.misc.incompatible.arg.types.in.lambda"));
    assert!(errors.contains("10 errors"), "{errors}");
    let workspace = common::Workspace::new("linked-recursive-plain");
    std::fs::write(workspace.0.join("Linked.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Linked.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn recursive_supplier_result_uses_nearest_concrete_sibling() {
    let source = r#"import java.util.List;
import java.util.function.Supplier;
class Inward {
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static <T> T first(T x, T y) { return x; }
    static <T> T abcde𐐀(T x, T y) { return x; }
    static <X extends List<X>> X list() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    Object bad() { return feed(1, () -> first(1, list())); }
    Object swapped() { return feed("s", () -> first(list(), 1)); }
    Object unicode() { return feed(1, () -> abcde𐐀(1, list())); }
    Object valid() { return feed("s", () -> first(1, num())); }
}
"#;
    let errors = compare_diagnostics("supplier-nearest", &[("Inward.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X, U,T"));
    assert!(errors.contains("3 errors"), "{errors}");
    let workspace = common::Workspace::new("supplier-nearest-plain");
    std::fs::write(workspace.0.join("Inward.java"), source).unwrap();
    for options in [&[][..], &["-Xdiags:verbose"]] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&workspace.0).args(options).arg("Inward.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    }
}

#[test]
fn recursive_supplier_bounds_must_match_the_standalone_input() {
    let source = r#"import java.util.List;
import java.util.function.Supplier;
class Bounds {
    static <T,U extends T> U feed(T x, Supplier<U> f) { return f.get(); }
    static <T,U extends T,V extends U> V join(T x, U y, Supplier<V> f) { return f.get(); }
    static <T> T id(T t) { return t; }
    static <X extends List<X>> X list() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static void pick(Object x) {}
    static void pick(Integer x) {}
    void bad() { pick(feed(1, () -> id(list()))); }
    Object alsoBad() { return join("s", null, () -> id(list())); }
    Object direct() { return feed(1, () -> list()); }
    Object valid() { return feed(1, () -> id(num())); }
    void other() { pick(feed(1, () -> id(val()))); }
    @SuppressWarnings("unchecked")
    Object unchecked() { return feed((List) null, () -> list()); }
    @SuppressWarnings("unchecked")
    Object intersection() { return feed((Comparable) null, () -> id(num())); }
    static <T,U extends T> U below(T t, U u) { return u; }
    Object dependent(Object o) { return feed(o, () -> below("s", val())); }
    static <T,U extends T,V extends U> V lowest(T t, V v) { return v; }
    Object indirect(Number n) { return feed(n, () -> lowest(1, val())); }
    Object branch(boolean f) { return feed(1, () -> f ? "s" : val()); }
}
"#;
    let errors = compare_diagnostics("supplier-recursive", &[("Bounds.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X, U,T"));
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X, V,U,T"));
    assert!(errors.contains("3 errors"), "{errors}");
    let workspace = common::Workspace::new("supplier-recursive-plain");
    std::fs::write(workspace.0.join("Bounds.java"), source).unwrap();
    for options in [&[][..], &["-Xdiags:verbose"]] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&workspace.0).args(options).arg("Bounds.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    }
}

#[test]
fn concrete_supplier_siblings_are_checked_before_lifted_bounds() {
    let source = r#"import java.util.function.Supplier;
class Adopt {
    static <T,U extends T,V extends U> V join(T t, U u, Supplier<V> f) { return null; }
    static <T,U extends T,V extends U> V tied(T t, V v, Supplier<V> f) { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X,Z extends Y> X thru(X x) { return x; }
    static <X extends Number> X bounded(X x) { return x; }
    static void pick(Object o) {}
    static void pick(Integer x) {}
    void bad() { pick(join(1, 1, () -> thru(list()))); }
    Object other() { return tied(list(), 1, () -> bounded(null)); }
    Object valid() { return tied("s", 1, () -> id(num())); }
    void alsoValid() { pick(join("s", 1, () -> thru(num()))); }
}
"#;
    let errors = compare_diagnostics("supplier-sibling", &[("Adopt.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: int, U"));
    assert!(errors.contains("compiler.misc.inconvertible.types: int, V"));
    assert!(errors.contains("2 errors"), "{errors}");
    let workspace = common::Workspace::new("supplier-sibling-plain");
    std::fs::write(workspace.0.join("Adopt.java"), source).unwrap();
    for options in [&[][..], &["-Xdiags:verbose"]] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&workspace.0).args(options).arg("Adopt.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    }
}

#[test]
fn supplier_results_must_fit_the_fresh_bound_after_rollback() {
    let source = r#"import java.util.function.Supplier;
class Fresh {
    static <X extends CharSequence & Comparable<X>> X value() { return null; }
    static <T,U extends T> U feed(T first, Supplier<U> supplier) { return null; }
    static <U extends T,T> U rev(T first, Supplier<? extends U> supplier) { return null; }
    static <X,Y extends X> X forward(X x) { return x; }
    static <X extends Number> X number() { return null; }
    static <X> X first(X x, X y) { return x; }
    static <X extends Comparable<X>> X other() { return null; }
    static <X> X id(X value) { return value; }
    static void pick(Object value) {}
    static void pick(Integer value) {}
    void direct() { pick(feed(value(), () -> 1)); }
    Object lifted() { return feed(value(), () -> id(1)); }
    Object nullable(boolean b) { return rev(value(), () -> b ? 1 : null); }
    void forwarded() { pick(feed(value(), () -> forward(1))); }
    Object upper() { return feed(value(), () -> number()); }
    Object works() { return feed(value(), () -> forward("s")); }
    Object sibling() { return feed(first(1, 1), () -> first(other(), id(2L))); }
    Object local() { return feed(id(1), () -> first(other(), 2L)); }
    Object valid() { return rev(value(), () -> id("s")); }
}
"#;
    let errors = compare_diagnostics("fresh-supplier-bounds", &[("Fresh.java", source)], &[]);
    assert!(errors.contains("5 errors"), "{errors}");
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds:").count(), 2);
    assert!(errors.contains("compiler.misc.inferred.do.not.conform.to.lower.bounds: U"));
    let workspace = common::Workspace::new("fresh-supplier-plain");
    std::fs::write(workspace.0.join("Fresh.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Fresh.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn selected_argument_keeps_the_result_of_a_call_returned_by_a_lambda() {
    let source = r#"import java.util.function.*;
class Relay {
    static <X extends Number> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static <T> T get(Supplier<T> f) { return f.get(); }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static void pick(Object x) {}
    static void pick(Iterable<?> x) {}
    void valid() { pick(get(() -> first(map(null, x -> java.util.List.of()), null))); }
    void test() { pick(get(() -> first(first(map(value(), x -> x), null), null))); }
}
"#;
    let errors = compare_diagnostics("returned-callback-bounds", &[("Relay.java", source)], &[]);
    assert!(errors.contains("compiler.misc.upper.bounds: java.lang.Iterable<?>,T,T,java.lang.Object"));
    let workspace = common::Workspace::new("returned-callback-plain");
    std::fs::write(workspace.0.join("Relay.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Relay.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn fresh_callback_result_is_checked_against_the_selected_final_target() {
    let source = r#"import java.util.function.Function;
class Scoped {
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T> U map(T t, U u, Function<? super U,? extends U> f) { return null; }
    static void sink(Object x) {}
    static void sink(String x) {}
    static void accept(Object x) {}
    static void accept(Integer x) {}
    void valid(boolean flag) { accept(map(low("s"), null, x -> flag ? x : id(1))); }
    void pattern(Object o) {
        accept(map(low("s"), null, x -> o instanceof Integer i ? id(i) : x));
        accept(map(low("s"), null, x -> switch (o.hashCode()) {
            case 0 -> { Integer i = 1; yield id(i); }
            default -> x;
        }));
    }
    void test(boolean flag) { sink(map(low(1), null, x -> flag ? x : id(1))); }
}
"#;
    let workspace = common::Workspace::new("fresh-callback-plain");
    std::fs::write(workspace.0.join("Scoped.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Scoped.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn a_failed_lambda_result_does_not_reopen_overload_selection() {
    let errors = compare_diagnostics(
        "failed-selected-callback",
        &[("Regression.java", r#"import java.util.function.Function;
class Regression {
    static <X,Y extends X> Y low(X x) { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T> U map(T t, Function<T,U> f) { return null; }
    static void pick(Object x) {}
    static void pick(String x) {}
    static <T,U extends T,V extends U> V other(T t, V v, Function<V,U> f) { return null; }
    void valid(boolean flag) { pick(other(low(1), null, x -> flag ? x : id(1))); }
    void test() {
        pick(map(low(1), x -> id(x)));
        pick(map(low(1), x -> x));
    }
}
"#)],
        &[],
    );
    assert!(errors.contains("2 errors"), "{errors}");
}

#[test]
fn fresh_dependent_parameter_reports_the_argument_or_the_call() {
    let source = r#"class Pending {
    static <X extends Number> X n() { return null; }
    static <I extends java.io.IOException> I io() { return null; }
    static <E extends Throwable, F extends E> F m(E x, F y) throws F { return y; }
    static <A, B extends A> B select(A x, B y, B z) { return z; }
    @SafeVarargs static <A, B extends A> B many(A x, B... ys) { return ys[0]; }
    Object a = select(n(), null, "s");
    Object b = many(n(), null, "s");
    static Object test() { return m(io(), new RuntimeException()); }
}
"#;
    let workspace = common::Workspace::new("fresh-dependent-parameter-plain");
    std::fs::write(workspace.0.join("Pending.java"), source).unwrap();
    for flags in [vec![], vec!["-Xdiags:verbose"]] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&workspace.0).args(&flags)
                .arg("Pending.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    }
}

#[test]
fn incompatible_siblings_cannot_supply_a_fresh_dependent_parameter() {
    let errors = compare_diagnostics(
        "incompatible-dependent-parameter",
        &[("Siblings.java", r#"class Siblings {
    static <X extends java.io.IOException> X io() { return null; }
    static <X extends Number> X num() { return null; }
    static <T> T id(T x) { return x; }
    static <E extends Throwable, F extends E> F checked(E x, F y) throws F { return y; }
    static <A, B extends A> B select(A a, B b) { return b; }
    static <B extends A, A> B reverse(A a, B b) { return b; }
    static Object test() { return checked(io(), new RuntimeException()); }
    Object a = select(num(), "s");
    Object b = reverse(num(), "s");
    Object c = id(select(num(), "s"));
}
"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.misc.inconvertible.types").count(), 4);
}

#[test]
fn dependent_parameters_with_a_common_bound_remain_applicable() {
    let output = compare_program(
        "compatible-dependent-parameter",
        r#"package demo;
public class Main {
    static <X extends Number> X num() { return null; }
    static <A, B extends A> B select(A a, B b) { return b; }
    public static void main(String[] args) {
        Integer n = select(num(), 42);
        String s = select((Number) null, "s");
        System.out.println(n + s);
    }
}
"#,
    );
    assert_eq!(output, b"42s\n");
}

#[test]
fn nested_generic_throws_use_the_enclosing_inference() {
    let source = r#"package demo;
public class Main {
    static <X extends Exception> X checked() { return null; }
    static <T> T id(T t) { return t; }
    static <E extends Exception, F extends Exception> F both(E a, F b) throws E, F { return b; }
    static <E extends Exception, F extends Exception> E second(E a, F b) throws F { return a; }
    public static void main(String[] args) {
        Object x = id(both(checked(), null));
        Object y = id(second(null, checked()));
        System.out.println(x);
        System.out.println(y);
    }
}
"#;
    assert_eq!(compare_program("nested-independent-throws", source), b"null\nnull\n");
}

#[test]
fn nested_generic_throws_keep_standalone_and_distinct_bounds() {
    let source = r#"class Norm {
    static <X extends Exception> X checked() { return null; }
    static <X extends Error> X error() { return null; }
    static <T> T id(T t) { return t; }
    static Object fixed(Object o) { return o; }
    static <E extends Exception, F extends Exception> F both(E a, F b) throws E, F { return b; }
    static <E extends Throwable, F extends Throwable> F first(E a, F b) throws E { return b; }
    static Object direct() { return both(checked(), null); }
    static Object nested() { return id(both(checked(), null)); }
    static Object standalone() { return fixed(both(checked(), null)); }
    static Object distinct() { return id(first(error(), null)); }
    static <E extends Exception> Object simple(E e) throws E { return null; }
    static Object proper() { return id(simple(checked())); }
}
"#;
    let errors = compare_diagnostics("standalone-throws", &[("Norm.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.unreported.exception").count(), 4);
}

#[test]
fn nested_dependent_exception_bound_cannot_be_defaulted_independently() {
    let dir = common::Workspace::new("nested-dependent-throws");
    std::fs::write(dir.0.join("Linked.java"), r#"class Linked {
    static <T> T id(T x) { return x; }
    static <X extends Exception> X checked() { return null; }
    static <E extends Exception, F extends Exception, Q extends F>
            F both(E x, F y) throws E, Q { return y; }
    static Object test() { return id(both(checked(), null)); }
}"#).unwrap();
    std::fs::write(dir.0.join("Narrow.java"), r#"class Narrow {
    static <T> T id(T x) { return x; }
    static <X extends Throwable> X checked() { return null; }
    static <E extends Exception, F extends Throwable>
            E both(E x, F y) throws E, F { return x; }
    static Object test() throws Exception { return id(both(checked(), checked())); }
}"#).unwrap();
    for file in ["Linked.java", "Narrow.java"] {
        for raw in [false, true] {
            for mut compiler in [common::jdk("javac"), common::ravac()] {
                if raw {
                    compiler.arg("-XDrawDiagnostics");
                }
                let output = compiler.current_dir(&dir.0).arg(file).output().unwrap();
                assert_eq!(output.status.code(), Some(1), "{file}: {output:?}");
            }
        }
    }
}

#[test]
fn nested_invocation_arguments_keep_their_type_variables_in_bound_errors() {
    let source = r#"class T {
    interface A {} interface B {}
    interface Box<X> {} interface Both<X> extends Box<X>, A, B {}
    static <X extends Number> Box<X> values(X x) { return null; }
    static <X extends Number> Both<X> both(X x) { return null; }
    static <V extends A & B> V join(V a, V b) { return a; }
    void check() {
        A good = join(both(1), both(2));
        join(both(null), values(null));
        join(values(1), both(2));
        join(T.<Double>values(null), both(2));
    }
}
"#;
    compare_diagnostics(
        "nested-arguments-in-bound-errors",
        &[("T.java", source)],
        &[],
    );
}

#[test]
fn parameterized_bounds_retain_known_types_after_an_unresolved_argument() {
    let source = r#"import java.util.List;
class T<A extends Number & List<List<Missing>>> {
    static <X extends Number & List<List<Missing>>> void accept(X x) {}
    static <Y extends List<Missing[]>> void arrays(Y y) {}
    T<String> declaration;
    void check(List<String> flat, List<List<String>> nested, List<String[]> arr, A value) {
        accept(flat);
        accept(nested);
        T.<List<List<String>>>accept(nested);
        arrays(arr);
        T.<List<String[]>>arrays(arr);
        value.intValue();
        value.size();
    }
}
"#;
    compare_diagnostics("parameterized-missing-bound", &[("T.java", source)], &[]);
}

#[test]
fn resolved_return_variables_report_instantiated_upper_bounds() {
    let source = r#"import java.util.List;
class T {
    static <X extends Number & Comparable<X>, Y extends X> Y pick(X x, Y y) { return y; }
    static <X> X head(List<X> l) { return l.get(0); }
    static <V> void same(List<V> a, List<V> b) {}
    static void text(List<String> x) {}
    void check(List<List<?>> values) {
        int ok = pick(1, 2);
        byte narrow = pick(1, 2);
        text(head(values));
        same(head(values), head(values));
    }
}
"#;
    compare_diagnostics("eager-return-variable-bounds", &[("T.java", source)], &[]);
}

#[test]
fn missing_intersection_bounds_recover_per_type_parameter() {
    let source = r#"class Pair<A extends Number & Missing, B extends Runnable> {}
class T {
    static <X extends Number & Missing> X id(X x) { return x; }
    static <A extends Number & Missing, B extends A> A up(B b) { return b; }
    static <X extends CharSequence> void pick(X a, X b) {}
    static <X extends Number & Missing> void pick(X a, X b) {}
    Pair<String, Runnable> ok;
    Pair<Integer, String> wrongSecond;
    void check() {
        String s = id("");
        s = T.<String>id("");
        Integer bad = id("");
        T.<String>id(1);
        pick("a", "b");
    }
}
"#;
    compare_diagnostics("missing-intersection-bound", &[("T.java", source)], &[]);
}

#[test]
fn nested_wildcard_results_keep_their_capture_bounds() {
    let source = r#"import java.util.function.Function;
interface T {
    interface Pair<A,B> {}
    <I> Function<? super I,? extends I> both();
    <A,B> Pair<A,B> with(A x, Function<? super A,? extends B> f);
    <A,B> Pair<A,B> hold(Pair<A,B> p);
    default void test(String s) {
        Pair<String,String> bad = with(s,both());
        Pair<String,CharSequence> wide = hold(with(s,both()));
        Pair<String,Object> ok = with(s,both());
        Pair<String,String> fixed = with(s,this.<String>both());
        Function<? super String,? extends String> direct = both();
    }
}"#;
    compare_diagnostics("nested-wildcard-return-bounds", &[("T.java", source)], &[]);
}

#[test]
fn captured_arguments_preserve_dependent_method_bounds() {
    let source = r#"class T {
    static class C<A,B> { A value; }
    static <I> C<? super I,I> left(C<I,I> c) { return c; }
    static <I> C<I,? super I> right(I i) { return new C<I,I>(); }
    static <X,Y extends X> void pick(C<X,Y> c,X x,Y y) { c.value=x; }
    void test(C<Integer,Integer> c) {
        pick(left(c),new Object(),2);
        pick(right(2),new Object(),2);
    }
}"#;
    let workspace = common::Workspace::new("dependent-captured-arguments");
    std::fs::write(workspace.0.join("T.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "-XDrawDiagnostics", "T.java"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            diagnostic.matches("compiler.err.cant.apply.symbol").count(),
            2,
            "{diagnostic}"
        );
    }
}

#[test]
fn nested_wildcard_arguments_use_the_instantiated_capture() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    record Pair<A,B>(B value) {}
    record Entry(int n) {}
    static java.util.List<Integer> keys(java.util.List<Entry> rows) {
        return rows.stream().collect(java.util.stream.Collectors.collectingAndThen(
            java.util.stream.Collectors.groupingBy(e -> e.n),
            byKey -> byKey.entrySet().stream().map(e -> e.getKey()).toList()));
    }
    static <I> Function<?,I> any() { return (Object x) -> null; }
    static <I> Function<? extends I,I> bounded() { return x -> x; }
    static <A,B> Pair<A,B> with(A x,Function<? super A,? extends B> f) { return new Pair<>(f.apply(x)); }
    static <A,B> Pair<A,B> hold(Pair<A,B> p) { return p; }
    public static void main(String[] args) {
        Pair<String,String> a = with("x",any());
        Pair<String,CharSequence> b = hold(with("y",bounded()));
        System.out.println(a.value() + "/" + b.value() + "/" + keys(java.util.List.of(new Entry(3))));
    }
}"#;
    assert_eq!(
        compare_program("nested-wildcard-return", source),
        b"null/y/[3]\n"
    );
}

#[test]
fn conditional_wildcard_arguments_preserve_branch_results() {
    let source = r#"package demo;
import java.util.function.Function;
class Main {
    record Pair<A,B>(B value) {}
    static String trace = "";
    static <I> Function<?,I> any() { trace += "A"; return v -> null; }
    static <I> Function<I,I> exact() { trace += "E"; return v -> v; }
    static <A,B> Pair<A,B> with(A x, Function<? super A,? extends B> f) {
        return new Pair<>(f.apply(x));
    }
    static Pair<String,String> run(boolean select, int n) {
        return with("x", select ? switch(n) {
            case 0 -> { trace += "0"; yield any(); }
            default -> exact();
        } : any());
    }
    record Box<T>(T value) {}
    static String name = "outer";
    static <I> Box<? extends I> read(I value) { return new Box<>(value); }
    static <T> T pick(Box<T> box, T witness) { return box.value(); }
    static Integer scoped(int n) {
        return pick(switch(n) {
            case 0 -> { Integer name = 4; yield read(name); }
            default -> read(3);
        }, 3);
    }
    public static void main(String[] args) {
        System.out.println(run(true,0).value() + "/" + run(true,1).value() + "/"
                + run(false,0).value() + "/" + trace + "/" + scoped(0) + scoped(1));
    }
}"#;
    assert_eq!(
        compare_program("conditional-wildcard-return", source),
        b"null/x/null/0AEA/43\n"
    );
}

#[test]
fn simultaneous_lower_bounds_reject_a_cyclic_branch_capture() {
    let source = r#"import java.util.function.Function;
interface C {
    interface Pair<A,B> {}
    <I> Function<I,? super I> lower();
    <I> Function<I,I> id();
    <A,B> Pair<A,B> with(A seed, Function<? super A,? extends B> f);
    <X,Y,U,V> Pair<X,U> pair(X x, U u, Function<? super X,? extends Y> f, Function<? super U,? extends V> g);
    default void independent(Double d, boolean b) {
        pair(1, d, b ? lower() : id(), b ? this.<Number>lower() : id());
    }
    default Pair<String,Object> conditional(String s, boolean b) {
        return with(s, b ? lower() : id());
    }
    default void statement(String s, int n) {
        with(s, switch (n) { case 0 -> id(); default -> lower(); });
    }
    default Pair<String,Object> fixed(String s, boolean b) {
        return this.<String,Object>with(s, b ? lower() : id());
    }
}"#;
    for flags in [vec![], vec!["-Xdiags:verbose"]] {
        let errors = compare_diagnostics("cyclic-branch-capture", &[("C.java", source)], &flags);
        assert!(errors.contains("3 errors"), "{errors}");
    }
}

#[test]
fn branch_capture_diagnostics_number_distinct_wildcards() {
    let source = r#"import java.util.function.Function;
interface T {
    interface Pair<A,B> {}
    <T> Function<? super T,? extends T> any();
    <T> Function<? super T,? extends T> anchored(T x);
    <A,B> Pair<A,B> with(A x, Function<? super A,? extends B> f);
    default Pair<String,String> test(String x, int n) {
        return with(x, switch(n) {
            case 0 -> { if (n > 0) yield any(); yield anchored(x); }
            default -> anchored(x);
        });
    }
}"#;
    let errors = compare_diagnostics(
        "conditional-capture-diagnostics",
        &[("T.java", source)],
        &[],
    );
    assert!(
        errors.contains("type.captureof: 2, ? extends T"),
        "{errors}"
    );
}

#[test]
fn conditional_captures_use_the_binding_visible_at_each_result() {
    let source = r#"class T {
    static class Box<A> { A value; }
    static class Text extends Box<String> {}
    static Box<Object> cell;
    static <A> Box<? extends A> read(Box<A> b) { return b; }
    static <T> void put(Box<T> box, T value) { box.value = value; }
    static void test(int n, Object value) {
        put(switch (n) {
            case 0 -> { Box<String> cell = new Text(); yield read(cell); }
            default -> read(cell);
        }, new Object());
        put(value instanceof Text cell ? read(cell) : read(cell), new Object());
    }
}"#;
    let workspace = common::Workspace::new("conditional-capture-shadowing");
    std::fs::write(workspace.0.join("T.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "-XDrawDiagnostics", "T.java"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            diagnostic.matches("compiler.err.").count(),
            2,
            "{diagnostic}"
        );
    }
}

#[test]
fn diamond_siblings_keep_their_inference_variables_across_branches() {
    let source = r#"package demo;
class Main {
    static class Box<T> { T value; Box() {} Box(T value) { this.value = value; } }
    static class Numeric<N extends Number & Comparable<N>> extends Box<N> {
        Numeric() {}
        <K extends N> Numeric(K k) { super(k); }
    }
    static <I> Box<? extends I> read(Box<I> b) { return b; }
    static <I> Box<? extends I> box(I value) { return new Box<>(value); }
    static <T> T hit(Box<T> a, Box<T> b) { return b.value; }
    static <T> T pick(Box<? extends T> a, Box<T> b) { return b.value; }
    static Integer bounded(boolean flag, Box<Integer> n) {
        return hit(new Numeric<>(), flag ? read(n) : box(9));
    }
    static Integer constructed(boolean flag, Box<Integer> n) {
        return hit(new Numeric<>(n.value), flag ? read(n) : box(9));
    }
    public static void main(String[] args) {
        Box<Integer> n = new Box<>(7);
        System.out.println(bounded(true,n) + "/" + bounded(false,n) + "/" +
            pick(new Box<Integer>(), args.length == 0 ? read(n) : read(n)) + "/" + constructed(false,n));
    }
}"#;
    assert_eq!(
        compare_program("conditional-diamond-siblings", source),
        b"7/9/7/9\n"
    );
}

#[test]
fn unconstrained_diamond_cannot_unify_distinct_branch_captures() {
    let source = r#"class T {
    static class Box<V> { V value; }
    static <I> Box<? extends I> read(Box<I> b) { return b; }
    static <T> void put(Box<? extends T> a, Box<T> b) { b.value = a.value; }
    void test(Box<String> s, boolean flag, int n) {
        put(new Box<>(), flag ? read(s) : read(s));
        put(new Box<>(), switch (n) { case 0 -> read(s); default -> read(s); });
    }
}"#;
    let workspace = common::Workspace::new("distinct-diamond-sibling-captures");
    std::fs::write(workspace.0.join("T.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "-XDrawDiagnostics", "T.java"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            errors.matches("compiler.err.cant.apply.symbol").count(),
            2,
            "{errors}"
        );
    }
}

#[test]
fn static_library_calls_enforce_inferred_type_parameter_bounds() {
    let source = r#"import static java.util.EnumSet.noneOf;
class T {
    enum Day { MONDAY }
    void test() {
        noneOf(Day.class);
        Enum.valueOf(Day.class, "MONDAY");
        noneOf(String.class);
        Enum.valueOf(String.class, "MONDAY");
    }
}"#;
    let errors = compare_diagnostics("binary-static-method-bounds", &[("T.java", source)], &[]);
    assert!(errors.contains("2 errors"));
}

#[test]
fn nested_generic_arguments_are_checked_after_target_inference() {
    let source = r#"import java.util.function.Function;
interface C {
    interface Box<V> { String key(); }
    interface Pair<A,B> {}
    <I> Function<I,I> id();
    <A,B> Pair<A,B> with(A item, Function<? super A,? extends B> fn);
    <A,B> Pair<A,B> pair(Function<? super A,?> key, Function<? super A,? extends B> fn);
    <A,B> Pair<A,B> many(Function<? super A,?> key, Function<? super A,? extends B>... fns);
    <A,B> Pair<A,B> take(Pair<A,B> p);
    void fixed(Pair<Box,Box<?>> p);
    <Q> void both(Pair<Box,Box<?>> a, Pair<Box,Box<?>> b);
    default void check(Box raw) {
        Pair<Box,Box> ok = take(pair(Box::key, id()));
        Pair<Box<?>,Box<?>> parameterized = take(pair(Box::key, id()));
        Pair<Box,Box<?>> direct = with(raw, id());
        Pair<Box,Box<?>> nested = take(take(pair(Box::key, id())));
        Pair<Box,Box<?>> varargs = take(many(Box::key, id(), id()));
        fixed(with(raw, id()));
        fixed(pair(Box::key, id()));
        both(with(raw, id()), missing);
        both(with(raw, id()), pair(x -> x.unknown(), id()));
    }
}"#;
    for flags in [
        &[][..],
        &["-Xdiags:compact"],
        &["--diags=formatterOptions=disambiguateTvars,where"],
    ] {
        compare_diagnostics(
            "nested-inference-argument-conversions",
            &[("C.java", source)],
            flags,
        );
    }
}

#[test]
fn nested_generic_arguments_with_captured_results_are_checked_after_target_inference() {
    let source = r#"import java.util.Map;
import java.util.function.Function;
import java.util.stream.Collector;
import java.util.stream.Stream;
abstract class C {
    abstract static class Index<A, B> implements Map<A, B> {}
    abstract static class Row<P> { abstract String key(); }
    abstract <E, A, B> Collector<E, ?, Index<A, B>> indexBy(Function<? super E, ? extends A> keys, Function<? super E, ? extends B> values);
    abstract <Z> Function<Z, Z> same();
    Index<String, Row> plain(Stream<Row> rows) { return rows.collect(indexBy(Row::key, same())); }
    Index<String, Row<?>> wildcard(Stream<Row<?>> rows) { return rows.collect(indexBy(Row::key, same())); }
    Index<String, Row<?>> mismatch(Stream<Row> rows) { return rows.collect(indexBy(Row::key, same())); }
}"#;
    for flags in [
        &[][..],
        &["-Xdiags:compact"],
        &["--diags=formatterOptions=disambiguateTvars,where"],
    ] {
        compare_diagnostics(
            "nested-captured-result-conversions",
            &[("C.java", source)],
            flags,
        );
    }
}

#[test]
fn later_lambda_body_errors_keep_the_inferred_inputs() {
    compare_diagnostics(
        "lambda-sequence-body-error",
        &[(
            "T.java",
            r#"import java.util.*;
import java.util.function.*;
class T {
    <R, I, O> R m(List<I> list, Function<I, O> f, Function<O, R> g) { return null; }
    <X extends Number> X num(Function<String, X> f) { return null; }
    interface S<X extends String> { X m(Integer x); }
    <Z extends String> void str(S<Z> s) {}
    void test(List<Integer> list) {
        m(list, n -> n.intValue(), n -> n.noSuchMember());
        m(list, s -> s.intValue(), s -> { missing(); return s; });
        num(s -> { missing(); return s; });
        str(i -> { toString(); return i; });
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn nested_generic_arguments_report_their_invocation_constraints() {
    let source = r#"import java.util.Optional;
import java.util.stream.Stream;
class T {
    interface In { String read(); }
    interface Out { String read(); }
    static <X extends In> In make(X x) { return x; }
    static void take(Out x) {}
    static class Box { Box(boolean x) {} }
    String value() { return ""; }
    void test(In in, Stream<String> values, Optional<String> item) {
        take(make(this::value));
        take(make(in));
        take(this.<In>make(in));
        take(true ? make(in) : in);
        values.map(v -> { return new Box(item.map(v::equals)); });
    }
}"#;
    compare_diagnostics("nested-argument-target", &[("T.java", source)], &[]);
}

#[test]
fn nested_invocations_keep_the_variables_that_constrain_the_result() {
    let source = r#"import java.util.List;
class T {
    static <U extends T,T> T read(List<? super U> list) { return null; }
    static <T> T id(T value) { return value; }
    static <T> T next(T value) { return value; }
    void test(List<Integer> list) {
        Integer ok = next(id(read(list)));
        Number wide = id(read(list));
        String wrong = next(id(read(list)));
        Object[] array = id(read(list));
    }
}"#;
    for flags in [
        &[][..],
        &["--diags=formatterOptions=disambiguateTvars,where"],
    ] {
        compare_diagnostics(
            "inference-nested-result-bounds",
            &[("T.java", source)],
            flags,
        );
    }
}

#[test]
fn inferred_upper_bounds_precede_declared_bounds_in_source_order() {
    compare_diagnostics(
        "inference-upper-bound-order",
        &[(
            "T.java",
            r#"import java.util.List;
class T {
    interface Left {}
    interface Right {}
    static <V extends Number & Right & Left> List<V> values() { return null; }
    static <V extends Object & Left & Right> void accept(V value) {}
    void test() {
        List<? extends String> upper = values();
        List<? super String> lower = values();
        accept("wrong");
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn exact_reference_inputs_constrain_neighboring_arguments() {
    compare_diagnostics(
        "inference-reference-inputs",
        &[(
            "T.java",
            r#"class T {
            interface Name<X> { String name(X value); }
            static class Foo { String name() { return "foo"; } int size() { return 0; } }
            @SafeVarargs static <X> void use(Name<X> f, X... values) { }
            static <X> void first(X value, Name<X> f) { }
            void test() {
                use(Foo::name, new Foo());
                use(Foo::name, 1);
                first(1, Foo::name);
                use(Foo::size, 1);
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn conditional_and_switch_reference_inputs_participate_in_applicability() {
    compare_diagnostics(
        "inference-reference-branches",
        &[(
            "C.java",
            r#"class C {
    interface F<T> { void accept(T x); }
    static <T> void first(F<T> f, T x) {}
    static <T> void last(T x, F<T> f) {}
    static <T> void just(F<T> f) {}
    static void wide(long l) {}
    static void overloaded(int i) {}
    static void overloaded(String s) {}
    void check(boolean b, int k) {
        first(b ? C::wide : C::wide, 1);
        last(1, b ? C::wide : C::wide);
        first(switch (k) { default -> C::wide; }, 1);
        first(b ? C::wide : switch (k) { default -> C::wide; }, 1);
        last(1, switch (k) { default -> { yield C::wide; } });
        just(b ? (Integer n) -> {} : C::wide);
        first(b ? C::wide : (Integer n) -> {}, 1);
        first(b ? C::wide : x -> {}, 1);
        last(1, b ? (b ? C::wide : C::wide) : C::overloaded);
        last(1L, switch (k) { default -> C::wide; });
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn reference_branches_ground_the_inferred_lower_bound() {
    let output = compare_program(
        "inference-reference-branch-lower",
        r#"package demo;
class Main {
    interface Sink<T> { void take(T value); }
    static <T> Sink<? super T> keep(Sink<? super T> sink) { return sink; }
    static void number(long value) { System.out.println(value); }
    static Sink<? super Long> pure(boolean b) {
        return keep(b ? Main::number : Main::number);
    }
    static Sink<? super Long> mixed(int k, Sink<Number> sink) {
        return keep(switch (k) { case 0 -> Main::number; default -> sink; });
    }
    public static void main(String[] args) {
        pure(true).take(1L);
        Sink<Number> sink = n -> number(-n.longValue());
        mixed(0, sink).take(2L);
        mixed(1, sink).take(3L);
    }
}"#,
    );
    assert_eq!(output, b"1\n2\n-3\n");
}

#[test]
fn reference_branches_keep_incompatible_lower_bounds() {
    compare_diagnostics(
        "inference-reference-branch-conflict",
        &[(
            "T.java",
            r#"class T {
    interface Sink<X> { void take(X value); }
    static <X> Sink<? super X> keep(Sink<? super X> sink) { return sink; }
    static void number(long value) {}
    static void anyNumber(Number value) {}
    static <X> Sink<? super X> pick(Sink<? super X> sink, Object x) { return sink; }
    static <X> Sink<? extends X> pick(Sink<? extends X> sink, String x) { return sink; }
    static Sink<? super Long> ambiguous(boolean b, Sink<Number> sink) {
        return pick(b ? T::anyNumber : sink, "");
    }
    static Sink<? super Integer> pure(boolean b) {
        return keep(b ? T::number : null);
    }
    static Sink<? super Integer> mixed(int k, Sink<Number> sink) {
        return keep(switch (k) { case 0 -> T::number; default -> sink; });
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn exact_primitive_reference_inputs_constrain_inferred_types() {
    compare_diagnostics(
        "inference-reference-boxing",
        &[(
            "T.java",
            r#"class T {
            interface F<X> { void call(X value); }
            interface Pair<X> { void call(Integer fixed, X value); }
            static void take(long value) {}
            static void takeInt(int value) {}
            static void pair(long fixed, String value) {}
            static <X> X result(F<X> ref) { return null; }
            @SafeVarargs static <X,Y> void array(Class<X> type, Pair<Y> ref, X... values) {}
            static <X> void first(F<X> ref, X value) {}
            static <X> void last(X value, F<X> ref) {}
            void test() {
                F<Integer> fixed = T::take;
                T.<Integer>last(1, T::take);
                array(String.class, T::pair, new String[0]);
                Long wrongTarget = result(T::takeInt);
                first(T::take, 1L);
                last(1L, T::take);
                first(T::take, 1);
                last(1, T::take);
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn raw_type_method_references_wait_for_inferred_inputs() {
    let output = compare_program(
        "inference-raw-reference-input",
        r#"package demo;
class Main<X> {
    interface Sink<T> { void take(T x); }
    interface Both<A,T> { void take(A a, T x); }
    static <T> void call(Sink<T> sink, T x) { sink.take(x); }
    static <A,T> void call(Both<A,T> both, A a, T x) { both.take(a, x); }
    static void wide(long x) { System.out.println(x); }
    void bound(long x) { wide(-x); }
    public static void main(String[] args) {
        Main<Integer> instance = new Main<>();
        call(Main::wide, 1);
        call(Main::bound, instance, 2);
        call(Main<Integer>::bound, instance, 3L);
        call(instance::bound, 4L);
    }
}"#,
    );
    assert_eq!(output, b"1\n-2\n-3\n-4\n");
}

#[test]
fn raw_references_do_not_infer_inputs_without_other_constraints() {
    compare_diagnostics(
        "inference-unconstrained-raw-reference",
        &[(
            "T.java",
            r#"class T<X> {
    interface Sink<V> { void take(V x); }
    T(long x) {}
    static void wide(long x) {}
    void bound(long x) {}
    static <V> void infer(Sink<V> sink) {}
    static <V extends Integer> void bounded(Sink<V> sink) {}
    void test(T raw) {
        infer(T::wide);
        infer(T::new);
        infer(raw::bound);
        bounded(T::wide);
        bounded(T::new);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn member_references_inherit_the_rawness_of_the_enclosing_type() {
    let output = compare_program(
        "inference-raw-member-reference",
        r#"package demo;
class Outer<T> {
    class Inner { static void take(long x) { System.out.println(x); } }
    class Middle { class Deep { static void take(long x) { System.out.println(-x); } } }
}
class Main extends Outer<String> {
    interface Sink<T> { void take(T x); }
    static <T> void run(Sink<T> sink, T x) { sink.take(x); }
    public static void main(String[] args) {
        run(Outer.Inner::take, 1);
        run(Outer.Middle.Deep::take, 2);
        run(Inner::take, 3L);
    }
}"#,
    );
    assert_eq!(output, b"1\n-2\n3\n");
    compare_diagnostics(
        "inference-parameterized-member-reference",
        &[(
            "T.java",
            r#"class T<X> {
    class Inner { static void take(long x) {} }
    class Middle { class Deep { static void take(long x) {} } }
    class Implicit extends Middle {
        void use() { infer(Deep::take); run(Deep::take, 1); }
    }
    static class Fixed extends T<String>.Middle { Fixed(T<String> outer) { outer.super(); } }
    static class Derived<Y> extends T<Y> { class Via extends Middle {} }
    static class StaticMember { static void take(long x) {} }
    interface Sink<A> { void take(A a); }
    static <A> void run(Sink<A> sink, A a) {}
    static <A> void infer(Sink<A> sink) {}
    void test() {
        run(T.Inner::take, 1);
        run(Inner::take, 1);
        run(T.StaticMember::take, 1);
        infer(Fixed.Deep::take);
        run(Fixed.Deep::take, 1);
        infer(T<String>.Implicit.Deep::take);
        run(T<String>.Implicit.Deep::take, 1);
        infer(Derived<String>.Via.Deep::take);
        run(Derived<String>.Via.Deep::take, 1);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn dependent_result_bounds_preserve_array_subtyping() {
    compare_diagnostics(
        "inference-array-targets",
        &[(
            "T.java",
            r#"import java.util.List;
class T {
    static <R extends B, B> R get(List<B> values) { return null; }
    @SafeVarargs static <R extends B, B> R many(List<B>... lists) { return null; }
    static <R extends B, B> R lower(B value) { return null; }
    static <R extends B, B, X> R pair(List<X> other, List<B> values) { return null; }
    void test(List<Integer[]> arrays, List<Runnable> run, List<? super String[]> upper, Runnable task) {
        Number[] a = get(arrays);
        Cloneable b = get(arrays);
        CharSequence[] c = get(upper);
        String[] d = lower(task);
        Runnable e = get(arrays);
        Number[][] f = get(arrays);
        Object[] g = many(run, run);
        Object[] h = pair(arrays, run);
        Object[] i = task != null ? get(run) : null;
        Object[][] j = {get(run)};
    }
    void scalar(List<Integer> values) {
        Number[] k = get(values);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn lambda_results_constrain_inference_after_overload_resolution() {
    compare_diagnostics(
        "inference-errors-lambda-results",
        &[(
            "T.java",
            r#"class T {
    interface F<V> { V apply(Integer value); }
    interface G<V> { V apply(Integer value); }
    static <V extends CharSequence> void one(F<V> f, V value) {}
    static <V extends Number> void two(F<V> f, int value) {}
    static <V> F<V> adapt(F<V> f, V value) { return f; }
    static <V extends Number> V choose(F<V> f) { return null; }
    static <V extends CharSequence> V choose(G<V> f) { return null; }
    void test() {
        one(i -> { if (i == 0) return i; return ""; }, "ok");
        one((Integer i) -> i, "ok");
        two(i -> "text", null);
        choose(i -> { return choose(j -> j); });
        F<Integer> valid = adapt(i -> i, 0);
        F<Integer> wrong = adapt(i -> "", 0);
        F<? extends Number> wildcard = adapt((Integer i) -> "", null);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn ordinary_diamond_return_shares_the_callers_inference_variables() {
    compare_diagnostics(
        "inference-errors-lambda-diamond",
        &[(
            "T.java",
            r#"class T {
    static class Box<X> {}
    static class Numeric<X extends Number> extends Box<X> {}
    interface Make<P, R> { Box<R> make(P value); }
    static <P, R> Box<R> create(Make<P, R> f, P p) { return f.make(p); }
    Box<Integer> valid = create(s -> new Numeric<>(), "");
    Box<?> wildcard = create(s -> { return new Numeric<>(); }, "");
    Box<String> invalid = create(s -> new Numeric<>(), "");
}"#,
        )],
        &[],
    );
}

#[test]
fn target_type_that_conflicts_with_inferred_bounds_is_reported_at_the_call() {
    compare_diagnostics(
        "inference-errors-target",
        &[(
            "T.java",
            r#"import java.util.*;
class T {
    static <T> T f(T a, T b) { return a; }
    static <Z extends Number> Z g(Z z) { return z; }
    static <Z> List<Z> h(Z z) { return null; }
    static <Z> Z k(List<Z> z) { return null; }
    void m(int[] a, float[] b, Integer i, List<Integer> li) {
        Object[] o = f(a, b);
        String s = g(i);
        List<String> l = h(i);
        String t = f(i, i);
        String u = h(i);
        Set<Integer> v = h(i);
        String w = k(li);
        List<? extends String> x = h(i);
        Object z = i != null ? (String) null : f(a, b);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn inapplicable_generic_methods_report_conflicting_bounds() {
    compare_diagnostics(
        "inference-errors-applicability",
        &[(
            "T.java",
            r#"import java.util.*;
class T<S> {
    static <Z> Z e(Z a, List<Z> b) { return a; }
    static <V> void m1(Iterable<? super V> a, Iterable<? super V> b) { }
    static void m1(Object o) { }
    static <V> void m2(Iterable<? super V> a, Iterable<? super V> b, Iterable<? super V> c) { }
    @SafeVarargs
    static <V> void m3(Iterable<? super V>... vs) { }
    <U extends S> void m4(U u) { }
    void m(Iterable<String> is, Iterable<Integer> ii, Iterable<Double> id, List<Integer> li) {
        e("a", li);
        m1(is, ii);
        m2(is, ii, id);
        m3(is, ii, id);
        m4(1);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn generic_functional_parameters_are_compared_by_their_inferred_instantiation() {
    compare_program(
        "inference-errors-most-specific",
        r#"package demo;

public class Main {
    interface Shaper { String shape(Number n); }
    interface AnyShaper<S> { Object shape(S s); }
    interface GenShaper { <B extends Number> String shape(Number n); }
    interface AnyGenShaper<S> { <A extends S> Object shape(S s); }

    static String describe(Object o) { return "x"; }

    static String plain(Shaper s) { return "specific"; }
    static <S> String plain(AnyShaper<S> s) { return "generic"; }
    static String withVars(GenShaper s) { return "specific"; }
    static <S> String withVars(AnyGenShaper<S> s) { return "generic"; }

    public static void main(String[] args) {
        System.out.println(withVars(Main::describe) + " " + plain(Main::describe));
    }
}"#,
    );
}

#[test]
fn functional_descriptor_type_parameters_do_not_instantiate_method_ones() {
    compare_diagnostics(
        "inference-errors-most-specific-scope",
        &[(
            "T.java",
            r#"class T {
    interface ClassFn<S> { <A> Object call(Class<S> c); }
    interface ClassGen { <B> String call(Class<B> c); }
    interface BoundFn<S> { <A extends S> Object call(Integer i); }
    interface SelfBound { <B extends Class<B>> String call(Integer i); }
    interface Fn<S> { Object call(S s); }
    interface NumFn { String call(Number n); }
    static String show(Object o) { return "s"; }
    static Object byClass(ClassGen f) { return null; }
    static <S> S byClass(ClassFn<S> f) { return null; }
    static Object byBound(SelfBound f) { return null; }
    static <S> S byBound(BoundFn<S> f) { return null; }
    static String bounded(NumFn f) { return null; }
    static <S extends CharSequence> String bounded(Fn<S> f) { return null; }
    static String paired(NumFn f, String s) { return null; }
    static <S> String paired(Fn<S> f, S s) { return null; }
    void run() {
        paired(T::show, "s");
        byClass(T::show);
        bounded(T::show);
        byBound(T::show);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn nested_wildcards_do_not_instantiate_dependent_method_parameters() {
    compare_diagnostics(
        "inference-nested-wildcard-bounds",
        &[(
            "T.java",
            r#"import java.util.*;
class T {
    static <E, U extends Iterable<E>> void exact(List<U> x) {}
    static <E, U extends List<E>> void lower(List<? extends U> x, E e) {}
    static <E extends Number, U extends List<E>> void number(List<U> x) {}
    static <E, U extends List<E>> void direct(U x) {}
    static <K,V,M extends Map<K,V>> Map<K,V> make(Class<M> m) { return null; }
    void test(List<List<?>> a, List<List<? extends Number>> b, List<List<? super Long>> c,
              List<? extends List<?>> d, Class<? extends Map<?,?>> type, List<List<String>> ok) {
        exact(a); exact(b); exact(c); exact(d); exact(ok);
        lower(a, ""); number(a); number(b); direct(a.get(0));
        Map<?,?> m = make(type);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn incompatible_varargs_targets_keep_the_applicable_invocation_phase() {
    compare_diagnostics(
        "varargs-inference-phase",
        &[(
            "Fixed.java",
            r#"class Fixed {
    static <T> T[] a(T... args) { return args; }
    Object[][] fixed() { return a(new String[0]); }
    String[] expanded() { return a(1, 2L); }
}"#,
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn erroneous_void_lambda_uses_inferred_inputs() {
    compare_diagnostics(
        "void-lambda-inferred-inputs",
        &[(
            "Main.java",
            r#"import java.util.function.Consumer;
            class Main {
                <T> T apply(Consumer<T> c) { return null; }
                <T extends Number> T bounded(Consumer<T> c) { return null; }
                <T> T with(T value, Consumer<T> c) { return null; }
                void test() {
                    var a = apply(x -> { x.missing(); });
                    var b = bounded(x -> { x.missing(); });
                    var c = with("", x -> { x.missing(); });
                    String d = apply(x -> { x.missing(); });
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn nested_lambdas_stay_deferred_across_call_arguments() {
    compare_diagnostics(
        "nested-lambda-applicability",
        &[(
            "Test.java",
            r#"
class Test {
    interface F<T> { T run(T x); }
    static class B {}
    static class C {}
    <T> T apply(F<T> f) { return null; }
    <T> T id(T t) { return t; }
    void pick(Object a, B b) {}
    void pick(C a, Object b) {}
    void spread(B b, Object... rest) {}
    void spread(Object b, B... rest) {}
    void test(boolean on) {
        pick(on ? id(apply(x -> new B())) : null, apply(x -> new B()));
        spread(apply(x -> new B()), id(null));
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn nested_varargs_and_return_constraints_use_the_selected_overload() {
    compare_diagnostics(
        "nested-lambda-varargs-result",
        &[(
            "Test.java",
            r#"
class Test {
    interface F<T> { T run(T value); }
    interface Predicate<T> { boolean test(T value); }
    static <I,T extends I> I first(T... values) { return null; }
    static <T> T apply(F<T> f) { return null; }
    static <T> T id(T value) { return value; }
    void pick(Class<String> type) {}
    void pick(Predicate<String> predicate) {}
    void name(String value) {}
    void name(Object value) {}
    void test() {
        pick(first(s -> true, s -> false));
        name(id(apply(s -> { return new Object(); })));
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn nested_invocations_preserve_fixed_arity_ambiguity() {
    let source = r#"class Test {
    static <T> T id(T value) { return value; }
    @SafeVarargs static <T> void use(T... xs) {}
    static void use(String s) {}
    void test() {
        use(id(id(null)));
        use(id(id(id(null))));
        use(id(true ? null : null));
        use(id(switch (0) { default -> null; }));
        use(id(switch (0) { default -> (String) null; }));
        use(id(id("s")));
        use(id(id(new String[2])));
    }
}"#;
    compare_diagnostics(
        "nested-fixed-arity-ambiguity",
        &[("Test.java", source)],
        &[],
    );
}

#[test]
fn implicit_lambda_inputs_resolve_their_dependent_bounds() {
    compare_diagnostics(
        "implicit-lambda-dependent-input-errors",
        &[(
            "Test.java",
            r#"import java.util.*;
import java.util.function.*;
class Test {
    static <T extends R,R> List<R> map(List<T> xs, Function<T,R> f) { return null; }
    @SafeVarargs static <T extends R,R> List<R> spread(List<T> xs, Function<T,R>... fs) { return null; }
    @SafeVarargs static <T extends R,R> List<R> first(Function<T,R> f, List<T>... xs) { return null; }
    static <T extends R,R> void pick(List<T> xs, Function<T,R> f) {}
    static <T extends R,R> void pick(List<T> xs, ToIntFunction<T> f) {}
    void test(List<String> strings, List<String>[] arrays) {
        map(strings, s -> s.length());
        List<Number> wrong = map(strings, s -> s.length());
        wrong = spread(strings, s -> s.length());
        wrong = first(s -> s.length(), strings, strings);
        wrong = first(s -> s.length(), arrays);
        pick(strings, s -> s.length());
    }
}"#,
        )],
        &[],
    );
    let output = compare_program(
        "implicit-lambda-dependent-inputs",
        r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static <T extends R,R> List<R> map(List<T> xs, Function<T,R> f) {
        return Collections.singletonList(f.apply(xs.get(0)));
    }
    public static void main(String[] args) {
        List<String> strings = List.of("abc");
        List<Object> contextual = map(strings, s -> s.length());
        System.out.println(contextual.get(0));
        System.out.println(map(strings, (String s) -> s.length()));
        System.out.println(map(strings, s -> s.toUpperCase()));
    }
}"#,
    );
    assert_eq!(output, b"3\n[3]\n[ABC]\n");
}

#[test]
fn lambda_results_use_instantiated_inputs_across_callbacks() {
    let source = r#"import java.util.function.*;
class Test {
    static <T> T fold(T seed, UnaryOperator<T> step, UnaryOperator<T> combine) { return seed; }
    static <P,R> R map(P p, R r, Function<R,R> step, Function<P,R> map) { return r; }
    static <T> T id(T value) { return value; }
    static void take(Object o) {}
    static void take(double d) {}
    void test() {
        Object valid = map("a", 0.0, x -> 2.0, s -> 1);
        Number wrong = fold(0.0, x -> x, y -> 0);
        take(fold(0.0, x -> x, y -> 0));
        take(id(fold(0.0, x -> x, y -> 0)));
        take(fold(0.0, x -> x, y -> 2.0));
    }
}"#;
    for flags in [&[][..], &["-Xdiags:compact"]] {
        compare_diagnostics(
            "lambda-instantiated-inputs",
            &[("Test.java", source)],
            flags,
        );
    }
}

#[test]
fn compact_nested_inference_preserves_unrelated_callback_errors() {
    compare_diagnostics(
        "compact-nested-callback-errors",
        &[(
            "Test.java",
            r#"import java.util.function.*;
class Test {
    static <P,R> R map(P p, Class<R> r, Function<P,R> f, Function<P,R> g) { return null; }
    static void take(Object o) {}
    void test() { take(map("a", Double.class, s -> missing(), s -> 1)); }
}"#,
        )],
        &["-Xdiags:compact"],
    );
}

#[test]
fn deferred_arguments_show_their_own_wildcard_captures() {
    let source = r#"class Box<T> {
    Box<T> field;
    Box<T> get() { return this; }
    <U> Box<T> generic() { return this; }
    void put(Box<T> other) {}
    void both(Box<T> one, Box<T> two) {}
    void first(Object one, Box<T> two) {}
    void split(Object one, Box<T> two) {}
    void split(Box<T> one, Object two) {}
    static void test(Box<? extends String> box) {
        box.put(box.get());
        box.put(box.field);
        box.put((box.field));
        box.put(box.<Integer>generic());
        box.both(box.get(), box.get());
        box.first(box.get(), box.get());
        box.split(box.get(), box.get());
    }
}"#;
    for flags in [
        vec!["-Xdiags:verbose"],
        vec![
            "-Xdiags:verbose",
            "--diags=formatterOptions=disambiguateTvars,where",
        ],
    ] {
        compare_diagnostics(
            "deferred-argument-captures",
            &[("Box.java", source)],
            &flags,
        );
    }
}

#[test]
fn nested_lambda_returns_keep_the_invocation_inference_context() {
    let sources = [(
        "Test.java",
        r#"
import java.util.function.Function;
import java.util.function.Supplier;
class Test {
    interface Pair<T> { T first(); T last(); }
    <T> Pair<T> map(Function<String, Pair<T>> f) { return null; }
    <T> Pair<T> value(Function<String, T> f) { return null; }
    Supplier<Pair<Integer>> block() { return () -> map(x -> { return () -> 1; }); }
    Pair<Integer> explicit() { return map((String x) -> () -> 1); }
    Pair<Integer> scalar() { return value(x -> { return () -> 1; }); }
    Pair<Supplier<Integer>> ok() { return value(x -> { return () -> 1; }); }
}
"#,
    )];
    for flags in [&[][..], &["--diags=formatterOptions=where"]] {
        compare_diagnostics("nested-lambda-return-inference", &sources, flags);
    }
}

#[test]
fn nested_callback_bound_errors_use_the_enclosing_parameter() {
    compare_diagnostics(
        "nested-callback-outer-bounds",
        &[(
            "T.java",
            r#"import java.util.List;
import java.util.function.Function;
import java.util.function.Supplier;
class T {
    <A> void list(List<A> values) {}
    void fixed(List<?> values) {}
    <B, C> C map(C input, Function<B, C> project) { return input; }
    <D> D get(Supplier<D> supplier) { return supplier.get(); }
    void test() {
        list(map("a", x -> get(() -> "ok")));
        fixed(map("a", x -> get(new Missing() {})));
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn poly_conditional_arguments_are_ambiguous_between_primitive_and_reference() {
    let source = r#"class T {
    static String size(int x) { return "int"; }
    static String size(Object x) { return "object"; }
    static <X> X id(X x) { return x; }
    void check(boolean b) {
        size(b ? id(1) : 2);
    }
}
"#;
    compare_diagnostics(
        "inference-jls-ambiguous-poly-conditional",
        &[("T.java", source)],
        &[],
    );
}

#[test]
fn ambiguous_implicit_lambdas_go_on_with_the_first_reported_method() {
    let source = r#"class T {
    interface S1 { Integer foo(String a); }
    interface S4<A, V> { V get(A a); }
    interface S5<A> { A get(Double d); }
    void method(S1 s) {}
    void method(S4<Double, String> s) {}
    void method(S5<Integer> s) {}
    void check() {
        method(n -> "a");
        method(n -> 0);
    }
}
"#;
    compare_diagnostics(
        "inference-jls-ambiguous-recovery",
        &[("T.java", source)],
        &[],
    );
}

#[test]
fn lambda_body_errors_keep_return_constraints() {
    compare_diagnostics(
        "lambda-body-error-returns",
        &[(
            "T.java",
            r#"import java.util.function.Function;
class T {
    static <X> X id(Function<String, X> f) { return null; }
    static <X extends Number> X num(Function<String, X> f) { return null; }
    void m() {
        Integer a = id(s -> { missing(); return "a"; });
        String b = num(s -> { missing2(); class L { void k() { missing3(); } } return s; });
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn primitive_formals_report_the_nested_call_upper_bound() {
    compare_diagnostics(
        "primitive-formal-nested-bound",
        &[(
            "Test.java",
            r#"import java.util.function.*;
class Test {
    void take(int x, Supplier<String> s) {}
    <B,C> C get(C x, Function<B,C> f) {return x;}
    void run() {
        take(get("x", t -> { class L { void bad() { missing(); } } return "x"; }), () -> unknown);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn conditional_capture_conflicts_reject_the_enclosing_call() {
    compare_diagnostics(
        "conditional-capture-conflict",
        &[(
            "T.java",
            r#"class T {
    static class Box<A> { A value; }
    static class Text extends Box<String> {}
    static Box<Object> cell;
    static <A> Box<? extends A> read(Box<A> b) { return b; }
    static <T> void put(Box<T> box, T value) { box.value = value; }
    static void test(int n, Object value, Text t) {
        put(n > 0 ? read(t) : read(cell), new Object());
        put(switch (n) {
            case 0 -> { Box<String> cell = new Text(); yield read(cell); }
            default -> read(cell);
        }, new Object());
        put(value instanceof Text cell ? read(cell) : read(cell), new Object());
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn nested_calls_without_potentially_applicable_candidates_report_themselves() {
    compare_diagnostics(
        "nested-not-potentially-applicable",
        &[(
            "Test.java",
            r#"import java.util.*;
import java.util.stream.*;
class Test {
    interface Step<V> { V next(V v); }
    static <V> Step<V> wrap(Step<V> step) { return step; }
    void group(Map<Long, String> labels) {
        Object grouped = new TreeMap<>(labels.entrySet().stream().collect(
            Collectors.toMap((id, label) -> label, (id, label) -> List.of(id), (x, y) -> { x.addAll(y); return x; })));
    }
    void primitive() {
        Step<Object> step = wrap(long::new);
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn raw_types_need_unchecked_conversion_only_at_the_top_level() {
    let source = r#"import java.util.*;
class T {
    class Y<Z> {}
    static <A, B> void func(Class<? extends Y<A>> c, List<? extends Map<A, B>> m) {}
    static <V> List<V> one(V v) { return null; }
    static <V> List<V> all(V[] v) { return null; }
    void check(Class<Y> raw, List<HashMap> maps, Y y, Y[] ys) {
        func(raw, null);
        func(null, maps);
        List<? extends Y<String>> top = one(y);
        Collection<? extends Y<String>> assigned = all(ys);
        new ArrayList<Y<String>>().addAll(Arrays.asList(ys));
        new ArrayList<Y<String>>().addAll(one(y));
    }
}
"#;
    let diagnostics =
        compare_diagnostics("raw-unchecked-top-level", &[("T.java", source)], &[]);
    assert_eq!(diagnostics.matches("compiler.err").count(), 4);
}

#[test]
fn inexact_method_references_leave_bound_errors_to_other_arguments() {
    let diagnostics = compare_diagnostics(
        "inexact-reference-bounds",
        &[(
            "S.java",
            r#"class S {
                static class Base {}
                interface F2<A extends Base> { void apply(A a); }
                interface F1 { void apply(Object a); }
                static <A extends Base> void c2(A a, F2<A> op) { }
                static <A extends Base> void c4(A a, F1 op) { }
                static void target(Base b) {}
                static void target(Base b, int x) {}
                void run() { c2("s", S::target); c4("s", S::target); }
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
    assert_eq!(diagnostics.matches("compiler.misc.incompatible.bounds").count(), 2);
}

#[test]
fn captured_arguments_bound_by_their_upper_bound_in_errors() {
    let diagnostics = compare_diagnostics(
        "captured-argument-upper-bound",
        &[(
            "Test.java",
            r#"public class Test {
                void bogus(Attribute<?> attribute) {
                    addAttribute(attribute, attribute.getDefault());
                }
                private <T> void addAttribute(Attribute<T> attribute, T defaultValue) {}
                static class Attribute<T> { T getDefault() { return null; } }
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
    assert!(diagnostics.contains("(compiler.misc.lower.bounds: java.lang.Object)"));
}

#[test]
fn non_boolean_conditions_are_reported_at_their_value() {
    let diagnostics = compare_diagnostics(
        "non-boolean-conditions",
        &[(
            "X.java",
            r#"import java.util.*;
            public class X {
                int x;
                void t(Iterator<String> i, String s, X c) {
                    for (; i.next(); ) {}
                    while (i.next()) {}
                    if (s) {}
                    for (; c.x; ) {}
                    do {} while (c.x + 1);
                }
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
    assert_eq!(diagnostics.matches("compiler.err.prob.found.req").count(), 5);
}

#[test]
fn conditionals_with_implicit_lambdas_fail_at_the_call_parenthesis() {
    compare_diagnostics(
        "conditional-check-phase",
        &[(
            "X.java",
            r#"interface Op<T> { T operate(T x, T y); }
            class SC implements Op<String> { public String operate(String x, String y) { return x + y; } }
            public class X {
                void m(boolean b) {
                    foo(b ? (a, c) -> a + c : new SC());
                    foo(b ? (Integer a, Integer c) -> a + c : new SC());
                    foo(b ? X::op : new SC());
                }
                static Integer op(Integer a, Integer b) { return a; }
                static void foo(Op<Integer> x) { }
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn explicit_constructor_calls_report_lambda_check_failures_at_the_parenthesis() {
    compare_diagnostics(
        "explicit-constructor-lambda-parens",
        &[(
            "X.java",
            r#"interface I { String foo(X x); }
            public class X {
                X(I i) {}
                X() {
                    this((x) -> { return 10; });
                }
            }
            class Z extends X {
                Z() {
                    super (x -> 10);
                }
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn conditionals_not_pertinent_to_applicability_check_potential_compatibility() {
    compare_diagnostics(
        "conditional-potential-compatibility",
        &[(
            "W.java",
            r#"interface I { String foo(W x); }
            public class W {
                int foo(I... i) { return 10; }
                int bar(I i) { return 10; }
                {
                    foo(true ? x -> 1 : x -> 0);
                    bar(true ? (x, y) -> "" : x -> "");
                    bar(true ? (String x) -> "" : x -> "");
                    bar(true ? x -> "" : (x, y) -> "");
                    bar(true ? W::m : x -> "");
                }
                static String m(W a, W b) { return ""; }
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn arguments_are_rechecked_against_uninferred_variables() {
    let overloads = r#"class T {
    interface Predicate<A> {}
    static <A> Predicate<A> in(Predicate<? extends A> arg) { return null; }
    static <A> Predicate<A> and(Predicate<? super A>... arg) { return null; }
    static <A> Predicate<A> and(Predicate<? super A> a, Predicate<? super A> b) { return null; }
    static <A> Predicate<A> both(Predicate<? super A> a, Predicate<? super A> b) { return null; }
    <E> void check(Predicate<? super E> lower, Predicate<?> any) {
        and(lower, in(any));
        both(lower, in(any));
        and(lower, lower);
        both(in(lower), lower);
    }
}
"#;
    for flags in [&[][..], &["-Xdiags:compact"]] {
        compare_diagnostics("uninferred-recheck", &[("T.java", overloads)], flags);
    }
}

#[test]
fn captures_with_an_erroneous_glb_suppress_follow_up_errors() {
    // `? extends B` against the bound `A` captures with javac's error type as upper bound.
    let source = r#"import java.util.List;
class T<X extends A> {
    X x;
    X get() { return x; }
    List<X> all() { return null; }
    static <Y> Y id(Y y) { return y; }
    static void takesInt(int i) {}
    static void takesB(B b) {}
    void check(T<? extends B> t, T<? extends Runnable> ok) {
        t.get().a();
        t.get().missing();
        t.x.a();
        String s = t.get();
        Object o = (String) t.get();
        var v = t.get();
        v.anything();
        id(t.get()).other();
        for (B b : t.all()) { b.b(); }
        takesInt(t.get());
        takesB(t.get());
        int sum = t.get() + 1;
        long wide = t.get();
        String text = "" + t.get();
        Object first = t.get()[0];
        t.get().x.y.z();
        boolean flag = t.get();
        if (t.get()) {}
        boolean not = !t.get();
        ok.get().run();
        ok.get().nothing();
    }
}
class A { void a() {} }
class B { void b() {} }
"#;
    compare_diagnostics("erroneous-glb-capture", &[("T.java", source)], &[]);
}

#[test]
fn exact_reference_reports_the_nested_conflict_before_argument_conversion() {
    compare_diagnostics(
        "exact-reference-inapplicable-before-conversion",
        &[("T.java", r#"import java.util.function.Function;
class T {
    static <X extends Number> X number() { return null; }
    static <U> U first(U a, U b) { return a; }
    static <A> Object apply(A a, Function<A, Object> f) { return null; }
    static int length(java.io.Serializable s) { return 1; }
    void test() { var invalid = apply(first(number(), "s"), T::length); }
}"#)],
        &[],
    );
}

#[test]
fn exact_reference_preserves_recursive_upper_bound_failure_during_input_resolution() {
    compare_diagnostics(
        "exact-reference-lifted-upper-bound",
        &[("T.java", r#"import java.util.function.Function;
class T {
    static <X extends Comparable<? super X>> X get() { return null; }
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends Number> X number() { return null; }
    static <U> U first(U a, U b) { return a; }
    static <U> U id(U value) { return value; }
    static <A,R> R apply(A a, Function<? super A, ? extends R> f) { return null; }
    static <A> A pass(A a, Function<A, String> f) { return a; }
    static <A> A same(A a, Function<A, A> f) { return a; }
    void test() {
        var valid = same(id(get()), Object::toString);
        var invalid = same(id(list()), Object::toString);
        var result = apply(id(get()), Object::toString);
        var mixed = apply(first(number(), "s"), Object::toString);
        Object other = pass(id(get()), Object::toString);
    }
}"#)],
        &[],
    );
}

#[test]
fn wildcard_captures_in_recursive_bounds_and_exact_method_references() {
    let errors = compare_diagnostics(
        "inference-wildcard-captures",
        &[(
            "Box.java",
            r#"import java.util.*;
import java.util.function.*;
class Box<T> implements Comparable<Box<T>> {
    public int compareTo(Box<T> other) { return 0; }
    List<Number> get() { return null; }
    void set(List<? extends Number> values) {}
    static <U> void bind(Function<Box<?>, List<U>> get, BiConsumer<Box<?>, List<? extends U>> set) {}
    static void test(List<Box<?>> wild, List<Box<String>> exact) {
        Collections.sort(exact);
        Collections.sort(wild);
        bind(Box<?>::get, Box<?>::set);
    }
}"#,
        )],
        &[],
    );
    assert!(errors.contains("compiler.misc.type.captureof"));
    assert!(errors.contains("compiler.misc.invalid.mref"));
}

#[test]
fn intersection_inherits_distinct_captures_for_the_implementation_and_interface() {
    let errors = compare_diagnostics(
        "intersection-wildcard-implementation",
        &[(
            "Bound.java",
            r#"interface Marker {}
interface Source<T extends Number> { T get(); }
class Base<T extends Number> implements Source<T> {
    public T get() { return null; }
}
class Valid<E extends Base<Integer> & Marker> {}
class Bound<E extends Base<?> & Marker> {}"#,
        )],
        &[],
    );
    assert_eq!(
        errors
            .matches("compiler.err.override.incompatible.ret")
            .count(),
        1
    );
}

#[test]
fn lambdas_target_interfaces_with_recursively_bounded_parameters() {
    let errors = compare_diagnostics(
        "inference-recursive-functional-bound",
        &[(
            "T.java",
            r#"import java.util.function.*;
class T {
    interface G<A, B extends Comparable<B>> { B get(A a); }
    static <T, U extends Comparable<U>> U g(G<String, U> g) { return null; }
    static <T extends Comparable<T>, U extends T> void k(Function<String, U> f, G<Integer, T> g) {}
    void m() {
        String a = g(s -> s);
        Integer b = g(String::length);
        k(s -> s, i -> "x");
    }
}"#,
        )],
        &[],
    );
    assert!(errors.is_empty(), "{errors}");
}

#[test]
fn explicit_lambda_parameter_types_join_nested_applicability_inference() {
    let lib = r#"import java.util.*; import java.util.function.*; import java.util.stream.*;
class T {
    static <T> Predicate<T> not(Predicate<? super T> p) { return x -> !p.test(x); }
    static <A, B, R> Function<A, R> curry(BiFunction<? super A, ? super B, ? extends R> f, B b) { return a -> f.apply(a, b); }
    static <T, R> Function<T, R> fn(Function<? super T, ? extends R> f) { return f::apply; }
    static <T, R extends Number> Function<T, R> fnn(Function<? super T, ? extends R> f) { return f::apply; }
    static <T> Consumer<T> con(Consumer<? super T> c) { return c::accept; }
    static Stream<String> s() { return Stream.of("bb", "a", "ccc"); }
    static List<String> L = List.of("bb", "a", "ccc");
"#;
    for (name, body) in [
        ("filter", "void t() { s().filter(not((Integer x) -> x == 1)); }"),
        ("result", "void t() { Map<String,String> m = s().collect(Collectors.toMap(x -> x, (CharSequence x) -> x.length())); }"),
        ("arity", "void t() { var m = s().collect(Collectors.toMap(x -> x, (CharSequence x, Object y) -> x.length())); }"),
        ("comparing", "void t() { new ArrayList<>(L).sort(Comparator.comparing((Integer x) -> x)); }"),
        ("consumer", "void t() { L.forEach(con((Integer x) -> {})); }"),
        ("assignment", "void t() { Predicate<String> q = not((Integer x) -> true); }"),
        ("map", "void t() { s().map(fn((Integer x) -> x)); Optional.of(\"a\").map(fn((Integer x) -> x)); }"),
        ("return", "static Predicate<String> r() { return not((Integer x) -> true); }"),
        ("value", "void t() { Map<String,Integer> m = s().collect(Collectors.toMap(x -> x, (CharSequence x) -> x)); }"),
        ("curry", "void t() { s().map(curry((Integer x, CharSequence y) -> x, \"xx\")); }"),
        ("bound", "void t() { Function<String,Integer> f = fnn((CharSequence x) -> 1.0); }"),
        ("body", "void t() { s().filter(not((CharSequence x) -> x.foo())); var f = fnn((CharSequence x) -> x.foo()); }"),
        ("body-target", "void t() { Predicate<String> q = not((CharSequence x) -> x.foo()); not((CharSequence x) -> x.foo()); }"),
        ("body-result", "void t() { s().filter(not((CharSequence x) -> 1)); var q = not((CharSequence x) -> 1); }"),
        ("body-block", "void t() { var g = fn((CharSequence x) -> { return x.foo(); }); s().filter(not((String x) -> x.foo())); }"),
    ] {
        let errors = compare_diagnostics(
            &format!("explicit-lambda-nested-{name}"),
            &[("T.java", &format!("{lib}    {body}\n}}\n"))],
            &[],
        );
        assert!(errors.contains("compiler.err"), "{name}: {errors}");
    }
}

#[test]
fn explicit_lambda_body_errors_in_nested_calls_stay_positioned() {
    let workspace = common::Workspace::new("explicit-lambda-nested-body-position");
    for (index, body) in ["y.foo", "y.foo()", "zzz", "y.charAt(\"x\")"].iter().enumerate() {
        let file = workspace.0.join(format!("T{index}.java"));
        std::fs::write(
            &file,
            format!(
                r#"import java.util.function.*; import java.util.stream.*;
class T{index} {{
    static <T, R> Function<T, R> fn(Function<? super T, ? extends R> f) {{ return f::apply; }}
    static Stream<String> s() {{ return Stream.of("bb"); }}
    void t() {{ s().map(fn((String y) -> {body})).toList(); }}
}}
"#
            ),
        )
        .unwrap();
        let result = common::ravac()
            .current_dir(&workspace.0)
            .args(["--release", "21", "-XDrawDiagnostics", "-d", "out"])
            .arg(format!("T{index}.java"))
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(1), "{errors}");
        let mut lines = errors.lines();
        let first = lines.next().unwrap();
        let (line, column) = first
            .strip_prefix(&format!("T{index}.java:5:"))
            .and_then(|rest| rest.split_once(": compiler.err."))
            .map(|(column, _)| (5, column.parse::<u32>()))
            .unwrap_or_else(|| panic!("{errors}"));
        assert!(line == 5 && column.is_ok(), "{errors}");
        assert_eq!(lines.last(), Some("1 error"), "{errors}");
    }
}

#[test]
fn uninferred_variables_are_checked_against_their_bounds() {
    let workspace = common::Workspace::new("uninferred-variable-bounds");
    for (name, statement) in [
        ("A", "var x = Collections.max(Arrays.asList(any(), any()));"),
        ("B", "var x = c2s(() -> c1s(() -> null));"),
        ("C", "var x = by(Function.identity()); Comparator<String> c = x;"),
        ("D", "new ArrayList<String>().sort(Comparator.comparing(x -> c1s(() -> null)));"),
    ] {
        let source = format!(
            r#"import java.util.*;
import java.util.function.*;
class {name} {{
    static <T> T any() {{ return null; }}
    static <T extends Comparable<? super T>> T c2s(Supplier<? extends T> s) {{ return null; }}
    static <T extends Comparable<T>> T c1s(Supplier<? extends T> s) {{ return null; }}
    static <T, U extends Comparable<? super U>> Comparator<T> by(Function<? super T, ? extends U> f) {{ return null; }}
    static void m() {{ {statement} }}
}}"#
        );
        let file = format!("{name}.java");
        std::fs::write(workspace.0.join(&file), source).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler
                .current_dir(&workspace.0)
                .args(["--release", "21", "-XDrawDiagnostics", &file])
                .output()
                .unwrap();
            assert!(!output.status.success(), "{statement}");
        }
    }
}

#[test]
fn nested_calls_that_reject_the_enclosing_target_are_typed_without_it() {
    let lib = r#"import java.util.*; import java.util.function.*; import java.util.stream.*;
class T {
    static <T> T id(T t) { return t; }
    static Stream<String> s() { return Stream.of("bb", "a", "ccc"); }
"#;
    for (name, body) in [
        ("super", "Collector<? super String, ?, Map<Object, List<Integer>>> v = Collectors.groupingBy(id(String::valueOf), Collectors.mapping((Integer x) -> x + 1, Collectors.toList()));"),
        ("exact", "Collector<String, ?, Map<Object, List<Integer>>> v = Collectors.groupingBy(id(x -> x), Collectors.mapping((Integer x) -> x + 1, Collectors.toList()));"),
    ] {
        let errors = compare_diagnostics(
            &format!("nested-call-target-{name}"),
            &[("T.java", &format!("{lib}    void t() {{ {body} }}\n}}\n"))],
            &[],
        );
        assert!(errors.contains("compiler.err"), "{name}: {errors}");
    }

    let workspace = common::Workspace::new("nested-call-target-collectors");
    let compile = |index: usize, key: &str, downstream: &str| {
        let file = format!("T{index}.java");
        let source = format!(
            "{}    void t() {{ var v = s().collect(Collectors.groupingBy({key}, {downstream})); }}\n}}\n",
            lib.replace("class T ", &format!("class T{index} "))
        );
        std::fs::write(workspace.0.join(&file), source).unwrap();
        let result = common::ravac()
            .current_dir(&workspace.0)
            .args(["-nowarn", "-d", "out", &file])
            .output()
            .unwrap();
        (result.status.code(), String::from_utf8_lossy(&result.stderr).into_owned())
    };
    let keys = ["id(String::valueOf)", "id(x -> x)", "id(id(Object::toString))"];
    let downstreams = |ty: &str| {
        [
            format!("Collectors.mapping(({ty} x) -> x.hashCode(), Collectors.toList())"),
            format!("id(Collectors.mapping(({ty} x) -> x.hashCode(), Collectors.toList()))"),
            format!("Collectors.flatMapping(({ty} x) -> Stream.of(x), Collectors.toList())"),
            format!("Collectors.filtering(({ty} x) -> x != null, Collectors.toList())"),
            format!("Collectors.reducing(0, ({ty} x) -> 1, Integer::sum)"),
            format!("Collectors.toMap(({ty} x) -> x.hashCode(), y -> y, (a, b) -> a)"),
            format!("Collectors.teeing(Collectors.mapping(({ty} x) -> 1, Collectors.toList()), Collectors.counting(), (a, b) -> a)"),
        ]
    };
    let mut index = 0;
    for key in keys {
        for (ty, code) in [("Integer", 1), ("String", 0), ("CharSequence", 0)] {
            for downstream in downstreams(ty) {
                index += 1;
                let (status, errors) = compile(index, key, &downstream);
                assert_eq!(status, Some(code), "{key}, {downstream}: {errors}");
            }
        }
    }
}

#[test]
fn branch_arms_that_reject_the_enclosing_target_are_errors() {
    for (name, body) in [
        ("lambda", "Stream.of(\"a\").collect(Collectors.mapping(B ? x -> x : id(x -> 1), Collectors.toList()))"),
        ("to-map", "Stream.of(\"a\").collect(Collectors.toMap(B ? x -> x : id(x -> 1), (Object x) -> 1))"),
        ("switch", "Stream.of(\"a\").collect(Collectors.mapping(switch (K) { case 1 -> x -> x; default -> id(x -> 1); }, Collectors.toList()))"),
        ("call", "Stream.of(\"a\").collect(grp(Function.identity(), B ? Collectors.flatMapping((String x) -> Stream.of(x), Collectors.mapping(pick(String::valueOf, (CharSequence x) -> 1), Collectors.toList())) : Collectors.toList()))"),
        ("switch-call", "Stream.of(\"a\").collect(grp(Function.identity(), switch (K) { case 1 -> Collectors.flatMapping((String x) -> Stream.of(x), Collectors.mapping(pick(String::valueOf, (CharSequence x) -> 1), Collectors.toList())); default -> Collectors.toList(); }))"),
        ("sibling", "Stream.of(\"a\").collect(Collectors.groupingBy(B ? x -> x : id(x -> 1), Collectors.flatMapping((String x) -> Stream.of(x), Collectors.mapping(pick(String::valueOf, (CharSequence x) -> 1), Collectors.toList()))))"),
    ] {
        let source = format!(
            r#"import java.util.*; import java.util.function.*; import java.util.stream.*;
class T {{
    static boolean B; static int K;
    static <T> T id(T t) {{ return t; }}
    static <T> T pick(T a, T b) {{ return a; }}
    static <T, K, R> Collector<T, ?, Map<K, R>> grp(Function<? super T, ? extends K> f, Collector<? super T, ?, R> c) {{ return null; }}
    Object v = {body};
}}
"#
        );
        let errors = compare_diagnostics(&format!("branch-arm-target-{name}"), &[("T.java", &source)], &[]);
        assert!(errors.contains("compiler.err.prob.found.req"), "{name}: {errors}");
    }
}

#[test]
fn nested_calls_report_lambdas_against_the_enclosing_instantiation() {
    for (index, (statement, error)) in [
        ("int n = o.map(id(x -> x.length())).orElse(3);", "(compiler.misc.inconvertible.types: java.lang.Object, int)"),
        ("List<Integer> l = s().map(id(id(x -> x.length()))).toList();", "java.util.List<java.lang.Object>"),
        ("o.map(id(x -> x.missing()));", "(compiler.misc.location.1: kindname.variable, x, java.lang.String)"),
        ("o.map(Objects.requireNonNull((Integer x) -> 1));", "java.util.function.Function<java.lang.Integer,java.lang.Object>"),
        ("Comparator<String> c = Comparator.comparing(id(x -> x.length()));", "(compiler.misc.inconvertible.types: int, U)"),
        ("Comparator<String> c = Comparator.comparing(id(x -> new Object()));", "(compiler.misc.inconvertible.types: java.lang.Object, U)"),
        ("List.of(o.map(pair(x -> \"s\", F)));", "(compiler.misc.inconvertible.types: java.lang.String, java.lang.Integer)"),
        ("List.of(o.map(id((Integer x) -> 1)), 1);", "java.util.function.Function<java.lang.Integer,java.lang.Object>"),
        ("var v = s().collect(Collectors.mapping(x -> x, Collectors.collectingAndThen(Collectors.toList(), l -> l.size()))); v = \"s\";", "java.lang.Integer"),
        ("Map<String, String> v = s().collect(Collectors.mapping(x -> x, Collectors.collectingAndThen(Collectors.toList(), l -> l.size())));", "(compiler.misc.incompatible.bounds: RR"),
        ("all(\"abc\", id(x -> x.length()));", "(compiler.misc.not.a.functional.intf: Array)"),
        ("Comparator<String> c = Objects.requireNonNull(first(id((a, b) -> 1)));", "(compiler.misc.not.a.functional.intf: Array)"),
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            r#"import java.util.*; import java.util.function.*; import java.util.stream.*;
class T {{
    static Function<String, Integer> F;
    static <T> T id(T t) {{ return t; }}
    static <T> T pair(T a, T b) {{ return a; }}
    @SafeVarargs static <T> T first(T... t) {{ return t[0]; }}
    @SafeVarargs static <A, R> List<R> all(A a, Function<? super A, ? extends R>... f) {{ return null; }}
    static Stream<String> s() {{ return null; }}
    void m(Optional<String> o) {{ {statement} }}
}}
"#
        );
        let errors = compare_diagnostics(
            &format!("nested-lambda-instantiation-{index}"),
            &[("T.java", &source)],
            &["-XDrawDiagnostics"],
        );
        assert!(errors.contains(error), "{statement}: {errors}");
    }
}

#[test]
fn nested_calls_leave_misfit_lambdas_to_an_erroneous_sibling_or_bounds_conflict() {
    for (index, (statement, error)) in [
        ("Arrays.asList(o.foo(), app(\"abc\", id(x -> x.length())));", "compiler.err.cant.resolve.location.args"),
        ("Collections.addAll(new ArrayList<>(), o.foo(), app(\"abc\", id(x -> x.length())));", "compiler.err.cant.resolve.location.args"),
        ("Stream.of(o.get().foo(), lazy(id(() -> 1)));", "compiler.err.cant.resolve.location.args"),
        ("Arrays.asList(\"a\" - 1, app(\"abc\", id(x -> x.length())));", "compiler.err.operator.cant.be.applied.1"),
        ("List.of(o.map(id(() -> 1)), id(() -> 1));", "T.java:8:41: compiler.err.prob.found.req"),
        ("Objects.requireNonNullElse(o.map(id(() -> 1)), app(\"abc\", x -> x.foo()));", "(compiler.misc.incompatible.arg.types.in.lambda)"),
        ("Stream.of(() -> 1, o.flatMap(id(x -> 1)));", "(compiler.misc.not.a.functional.intf: java.util.Optional)"),
        ("F.compose(id(() -> 1));", "(compiler.misc.incompatible.arg.types.in.lambda)"),
        ("F.compose(() -> 1);", "(compiler.misc.incompatible.arg.types.in.lambda)"),
        ("o.flatMap(id(() -> 1));", "(compiler.misc.incompatible.arg.types.in.lambda)"),
        ("Stream.of(\"a\").flatMap(Objects.requireNonNull(() -> 1));", "(compiler.misc.incompatible.arg.types.in.lambda)"),
        ("Function<String, String> f = id(() -> 1);", "(compiler.misc.incompatible.ret.type.in.lambda"),
        ("List<Integer> v = List.of(\"a\", lazy(id(() -> 1)));", "(compiler.misc.incompatible.bounds: E"),
        ("List<Integer> v = List.of(\"a\", lazy(lazy(() -> id(() -> 1))));", "(compiler.misc.incompatible.bounds: E"),
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!(
            r#"import java.util.*; import java.util.function.*; import java.util.stream.*;
class T {{
    static Function<String, Integer> F;
    static <T> T id(T t) {{ return t; }}
    static <T> T lazy(Supplier<T> t) {{ return t.get(); }}
    static <A, R> R app(A a, Function<? super A, ? extends R> f) {{ return f.apply(a); }}

    void m(Optional<String> o) {{ {statement} }}
}}
"#
        );
        let errors = compare_diagnostics(
            &format!("nested-misfit-lambda-{index}"),
            &[("T.java", &source)],
            &["-XDrawDiagnostics"],
        );
        assert!(errors.contains(error), "{statement}: {errors}");
    }
}

#[test]
fn erroneous_conditional_arms_keep_functional_overloads_ambiguous() {
    let diagnostics = compare_diagnostics(
        "erroneous-conditional-arm-ambiguity",
        &[(
            "X.java",
            r#"class X {
    static <T> void f(java.util.function.Supplier<T> s) {}
    static void f(Runnable r) {}
    static void sum(boolean c, Object o) { f(c ? ((short) 3 + o) : null); }
    static void missing(boolean c) { f(c ? null : undefined); }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("ref.ambiguous").count(), 2);
}

#[test]
fn erroneous_operators_have_no_follow_up_errors() {
    let diagnostics = compare_diagnostics(
        "erroneous-operator-operands",
        &[(
            "X.java",
            r#"class X {
    static <T> T id(T t) { return t; }
    static <T> void f(java.util.function.Supplier<T> s) {}
    static void f(Runnable r) {}
    static <T extends Float, Y extends Byte> void m(boolean c, Object o, Float x, T t, Y y, Character h) {
        boolean a = (o + x) == 1.5f;
        boolean b = (o + x) == (c ? 1.5f : t);
        boolean d = 1.5f == (o + x);
        boolean e = id(y & "p") == h;
        boolean g = o == (!c ? (t ^ t) : y);
        boolean i = o == (c ? t : (t ^ t));
        f((short) 3 + o);
    }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("operator.cant.be.applied.1").count(), 7);
    assert_eq!(diagnostics.lines().count(), 8);
}

#[test]
fn standalone_conditionals_with_a_recovered_boolean_arm_ignore_their_target() {
    let diagnostics = compare_diagnostics(
        "conditional-recovered-arm",
        &[(
            "X.java",
            r#"class X {
    static void m(boolean c, String s, Integer n) {
        int a = c ? (s instanceof Integer) : null;
        String b = c ? null : (s == n);
        char d = c ? true : (s instanceof Integer);
        Boolean e = c ? (s == n) : null;
        long f = c ? null : (c ? (s == n) : null);
    }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("incompatible.type.in.conditional").count(), 0);
}

#[test]
fn conditionals_reading_bindings_of_their_condition_keep_their_target() {
    let diagnostics = compare_diagnostics(
        "conditional-recovered-binding",
        &[(
            "X.java",
            r#"class X {
    static void m(String s, Integer n, Object o) {
        int a = (o instanceof Integer i && missing) ? i : 1L;
        Runnable b = (s instanceof Integer i) ? i : null;
        boolean d = (o instanceof Integer i) ? i : (s == n);
        Integer e = (o instanceof Integer i) ? (i == s) : true;
        char f = !(o instanceof Integer i) ? null : (i == s);
    }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("incompatible.type.in.conditional").count(), 5);
}

#[test]
fn conditionals_with_an_erroneous_arm_have_the_type_of_the_first() {
    let diagnostics = compare_diagnostics(
        "conditional-erroneous-arm",
        &[(
            "X.java",
            r#"class X {
    static <T extends Double, F extends Float, S extends String> void m(boolean c, int[] a, T t, F f, S s, Float x, Object o, long l, Long w) {
        a[c ? t : (f | x)] = 1;
        int p = a[c ? (f | x) : t];
        int u = c ? t : (f | x);
        boolean v = l == (c ? (l + o) : w);
        boolean y = l == (c ? (l + o) : f);
        boolean z = (c ? f : (l + o)) == l;
        boolean q = (c ? o : (l + o)) == l;
        boolean r = l == (c ? (l + o) : o);
        boolean k = l == (c ? s : (l + o));
        String g = "" + (c ? (l + o) : t) + (c ? t : missing);
        (c ? s : missing).foo();
        (c ? missing : s).foo();
        boolean e = (c ? (s | x) : w) instanceof CharSequence h && h.length() > 0;
        boolean j = (c ? w : (s | x)) instanceof CharSequence;
    }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("incomparable.types").count(), 0);
    assert_eq!(diagnostics.matches("operator.cant.be.applied.1: ==").count(), 2);
}

// Reduced from ECJ GenericsRegressionTest.testGH4235.
#[test]
fn recursive_return_bound_error_does_not_blame_the_constructor_reference() {
    let source = r#"import java.util.function.Function;
class Test {
    static class Base<A extends Base<A, T>, T> {}
    static class Sub<A extends Sub<A>> extends Base<A, String> {}
    static class End extends Sub<End> { End(String s) {} }
    interface Box<T, A> {}
    static <T, A extends Base<A, T>> Box<T, A> make(Function<T, A> f) { return null; }
    Box<String, ? extends Sub<?>> test() {
        return make(End::new);
    }
}
"#;
    let diagnostics = compare_diagnostics("recursive-reference-bound", &[("Test.java", source)], &[]);
    assert!(diagnostics.contains("compiler.misc.incompatible.upper.bounds"));
}

#[test]
fn undetermined_nested_calls_take_the_upper_bound_of_the_enclosing_parameter() {
    compare_diagnostics(
        "undetermined-nested-call-types",
        &[(
            "T.java",
            r#"import java.util.*;
class T {
    static <T extends Number> T num() { return null; }
    static <T extends Comparable<? super T>> T col(String s) { return null; }
    static <T> List<T> lst(T t) { return null; }
    static void two(String s) {}
    static void two(StringBuffer s) {}
    void m() {
        Optional.of(num()).get().intValue();
        Number n = lst(num()).get(0);
        Comparable<?> c = Optional.of(col("a")).get();
        two(Optional.of(col("a")).get());
        two(col("a"));
        var v = lst(col("a")).get(0);
        v.compareTo(null);
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn ambiguous_calls_with_undetermined_arguments_do_not_fail_the_enclosing_call() {
    compare_diagnostics(
        "undetermined-ambiguous-nested-calls",
        &[(
            "T.java",
            r#"import java.util.*;
import java.util.stream.*;
class T {
    static <V> V attr(String k) { return null; }
    static int f(String s) { return 0; }
    static <E> List<E> f(List<E> s) { return null; }
    static <T> void g(T t) {}
    void m() {
        g(f(attr("s")));
        Optional.of(f(attr("s"))).get();
        Stream.of(f(attr("s"))).toList();
        List.of("a").stream().collect(Collectors.groupingBy(
            e -> e.lengthx(), Collectors.mapping(e -> e, Collectors.toList())));
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn recursive_bounds_below_two_undetermined_variables_have_no_solution() {
    compare_diagnostics(
        "recursive-bound-below-two-variables",
        &[(
            "T.java",
            r#"import java.util.*;
import java.util.function.*;
class T {
    static <C extends Comparable<? super C>> C col(String s) { return null; }
    static <X> X id(X x) { return x; }
    static <O> O either(O a, O b) { return a; }
    static <O> O either(O a, O b, O... c) { return a; }
    static <G> void g(G g) {}
    static <S> S call(Supplier<S> s) { return s.get(); }
    static <A, R> R let(A a, Function<? super A, ? extends R> f) { return f.apply(a); }
    void m() {
        g(id(col("id")));
        g(either(col("a"), col("b")));
        call(() -> id(col("id")));
        let(1, x -> id(col("id")));
        Objects.requireNonNullElse(id(col("id")), null);
    }
}
"#,
        )],
        &[],
    );
}

/// javac drops a variable equivalent to another one from the enclosing inference, but takes
/// no variable of a class file for equivalent to one of a source file.
#[test]
fn equivalent_variables_of_nested_calls_are_left_out_of_bound_errors() {
    compare_diagnostics(
        "equivalent-nested-variables",
        &[(
            "T.java",
            r#"import java.util.*;
import java.util.function.*;
class T {
    static <T> T keep(T t, int i) { return t; }
    static <T> T id(T t) { return t; }
    static <W> void fn(Function<? super Integer, ? extends W> f) {}
    void m(Function<String, Integer> f) {
        fn(keep(id(f), 1));
        fn(keep(id(id(f)), 1));
        fn(keep(Objects.requireNonNull(f), 1));
        fn(Objects.requireNonNull(Objects.requireNonNull(f)));
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn sibling_result_does_not_erase_an_incompatible_recursive_upper_bound() {
    compare_diagnostics(
        "supplier-sibling-upper-bound",
        &[("T.java", r#"import java.util.List;
import java.util.function.Supplier;
class T {
    static <X extends List<X>> X value() { return null; }
    static <A> A get(Supplier<A> f) { return f.get(); }
    static <B> B first(B a, B b) { return a; }
    static void check(String s) {}
    void test() { check(first(get(() -> value()), "s")); }
}"#)],
        &[],
    );
}

#[test]
fn enclosing_sibling_does_not_hide_recursive_callback_applicability() {
    compare_diagnostics(
        "recursive-callback-inner-applicability",
        &[("T.java", r#"import java.util.function.Supplier;
class T {
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T get(Supplier<T> f) { return f.get(); }
    static <T> T id(T arg) { return arg; }
    static <T> T first(T a, T b) { return a; }
    Object f() { return first(id(get(() -> value())), "s"); }
    Object g() { return first(first(get(() -> value()), null), "s"); }
}"#)],
        &[],
    );
}

#[test]
fn recursive_callback_failure_reports_the_bound_on_the_enclosing_call() {
    let source = r#"import java.util.function.Function;
class T {
    static <X extends Comparable<X>> X value(String s) { return null; }
    static <X extends Comparable<X>> X input() { return null; }
    static <T> T id(T t) { return t; }
    static <T, R> R map(T t, Function<? super T, ? extends R> f) { return f.apply(t); }
    static Object simple() { return id(map("s", x -> value("text"))); }
    static Object recursive() { return id(map(input(), x -> value(null))); }
}"#;
    compare_diagnostics("recursive-callback-upper-bound", &[("T.java", source)], &[]);
    let workspace = common::Workspace::new("recursive-callback-upper-bound-plain");
    std::fs::write(workspace.0.join("T.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "T.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn wildcard_intersection_arguments_match_direct_assignments() {
    let source = r#"class T {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <X extends Number & Comparable<? super X>> X lower() { return null; }
    static <A, X extends Runnable & Comparable<A>> X dependent(A a) { return null; }
    Comparable<?> okDependent(Number n) { return dependent(n); }
    static void use(Comparable<?> x) {}
    Comparable<?> bad() { return value(); }
    void badArgument() { use(value()); }
    Comparable<? super Number> ok() { return lower(); }
    static <X extends Runnable & Comparable<? super X>> X task() { return null; }
    static <T> T first(T a, T b) { return a; }
    static void pick(Comparable<?> v) {}
    static void pick(Object v) {}
    void test() {
        pick(first(value(), "s"));
        pick(first(value(), 1));
        pick(first(task(), "s"));
    }
}"#;
    compare_diagnostics("intersection-wildcard-target", &[("T.java", source)], &[]);
    let w = common::Workspace::new("intersection-wildcard-plain");
    std::fs::write(w.0.join("T.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&w.0).arg("T.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn failed_callable_inference_does_not_fall_back_to_runnable() {
    let source = r#"import java.util.concurrent.Callable;
import java.util.function.Function;
class T {
    static <A extends String> A value() { return null; }
    static <T,R> R map(T t, Function<? super T,? extends R> f) { return null; }
    static void submit(Runnable r) {}
    static <T extends Number> void submit(Callable<T> c) {}
    void test() { submit(() -> map(value(), v -> v)); }
}"#;
    let w = common::Workspace::new("callable-inference-failure");
    std::fs::write(w.0.join("T.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&w.0).arg("T.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    let mut raw = common::ravac();
    raw.arg("-XDrawDiagnostics");
    run(raw);
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn a_deferred_lambda_result_does_not_reopen_varargs_selection() {
    compare_diagnostics(
        "fixed-varargs-lambda-result",
        &[("T.java", r#"import java.util.*;
import java.util.function.Function;
class T {
    static <A> A val() { return null; }
    static <A extends Comparable<A>> A recursive() { return null; }
    static <T, R> R map(T t, Function<? super T, ? extends R> f) { return f.apply(t); }
    @SafeVarargs static <T> void all(T... args) {}
    @SafeVarargs static <T> T more(String[] s, T... args) { return null; }
    static Object test(boolean flag) {
        all(map(val(), x -> x));
        Arrays.asList(map(1, x -> x));
        List.of(map("s", x -> x));
        all(flag ? map(recursive(), x -> x) : null);
        return more(map(val(), x -> x.missing()), map(1, x -> x));
    }
}"#)],
        &[],
    );
}

#[test]
fn lifted_throws_defaults_resolve_with_nested_upper_bounds() {
    compare_diagnostics(
        "nested-throws-upper-bounds",
        &[("T.java", r#"class T {
    static <A extends Error> A error() { return null; }
    static <A extends Exception> A ex() { return null; }
    static <A extends RuntimeException> A runtime() { return null; }
    static <E extends Throwable> E take(E x) throws E { return x; }
    static void unchecked() { take(runtime()); }
    static void declared() throws Throwable { take(error()); }
    static void missing() {
        take(error());
        take(ex());
    }
}"#)],
        &[],
    );
}

#[test]
fn repeated_throws_bounds_do_not_make_the_intermediate_call_incompatible() {
    let diagnostics = compare_diagnostics(
        "repeated-throws-bound",
        &[("T.java", r#"class T {
    static <A extends Exception> A ex() { return null; }
    static <M extends Exception> M mid(M x) { return x; }
    static <I> I id(I x) { return x; }
    static <B extends Throwable> B value() { return null; }
    static <E extends Throwable> E take(E x) throws E { return x; }
    static Object same() throws Throwable { return take(mid(mid(ex()))); }
    static Object single() throws Throwable { return take(id(value())); }
}"#)],
        &[],
    );
    assert!(diagnostics.is_empty());
}

#[test]
fn incompatible_fresh_bounds_in_nested_throws_calls() {
    use common::{Workspace, jdk, ravac};
    let dir = Workspace::new("nested-throws-fresh");
    std::fs::write(dir.0.join("T.java"), r#"class T {
    static <I> I id(I x) { return x; }
    static <B extends Throwable> B value() { return null; }
    static <E extends Throwable> E take(E x) throws E { return x; }
    static Object bad() throws Throwable { return take(id(id(value()))); }
}"#).unwrap();
    for mut compiler in [jdk("javac"), ravac()] {
        let result = compiler.current_dir(&dir.0)
            .args(["-XDrawDiagnostics", "T.java"]).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        let errors = String::from_utf8_lossy(&result.stderr);
        assert!(errors.contains("compiler.misc.incompatible.upper.bounds: B,"), "{errors}");
    }
}

#[test]
fn dependent_throws_bounds_reject_incompatible_lifted_results() {
    use common::{Workspace, jdk, ravac};
    let dir = Workspace::new("dependent-throws");
    std::fs::write(dir.0.join("Problems.java"), r#"class Problems {
    static <X extends Error> X error() { return null; }
    static <Y extends RuntimeException> Y value() { return null; }
    static <E extends Throwable, F extends E> F take(F x) throws E { return null; }
    static <E extends Throwable, F extends E> F both(E x, F y) throws E, F { return null; }
    static Object one() throws Throwable { return take(value()); }
    static Object two() throws Throwable { return both(null, error()); }
}"#).unwrap();
    for mut compiler in [jdk("javac"), ravac()] {
        let result = compiler.current_dir(&dir.0)
            .args(["-XDrawDiagnostics", "Problems.java"]).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        let errors = String::from_utf8_lossy(&result.stderr);
        for name in ["X", "Y"] {
            assert!(errors.contains(&format!("compiler.misc.incompatible.upper.bounds: {name},")), "{errors}");
        }
    }
}

#[test]
fn dependent_throws_bounds_keep_external_targets_and_repeated_bounds() {
    let errors = compare_diagnostics(
        "dependent-throws-target",
        &[("V.java", r#"class V {
    static <A> A x() { return null; }
    static <X extends Throwable & java.io.Serializable> X serial() { return null; }
    static <E extends Throwable, F extends E> F thrown(F x) throws F { return x; }
    static java.io.IOException redundant() throws Throwable { return thrown(serial()); }
    static <Y extends Exception> Y y() { return null; }
    static <I> I id(I x) { return x; }
    static <E extends Throwable, U extends E> U take(U x) throws E { return null; }
    static <E extends Exception, F extends E> Object two(E x, F y) throws F, E { return null; }
    static java.io.IOException target() throws Throwable { return take(id(x())); }
    static Object same() throws Throwable { return two(id(id(x())), y()); }
}"#)],
        &[],
    );
    assert!(errors.is_empty());
}

#[test]
fn dependent_throws_trial_does_not_hide_an_unreported_exception() {
    let errors = compare_diagnostics(
        "dependent-throws-unreported",
        &[("N.java", r#"class N {
    static <X extends Error> X error() { return null; }
    static <E extends Throwable, F extends E> F take(E x) throws E, F { return null; }
    static Object missing() { return take(error()); }
}"#)],
        &[],
    );
    assert!(errors.contains("unreported.exception.need.to.catch.or.throw: java.lang.Throwable"));
}

#[test]
fn defaulted_exception_does_not_fix_the_parent_before_its_other_lower_bounds() {
    let errors = compare_diagnostics(
        "throws-lower-bounds",
        &[("Lower.java", r#"class Lower {
    static <X extends java.io.IOException> X io() { return null; }
    static <Y extends RuntimeException> Y run() { return null; }
    static <X extends Exception> X exception() { return null; }
    static <Q extends RuntimeException> Q unchecked(Q x) { return x; }
    static <I> I id(I x) { return x; }
    static <E extends Throwable, F extends E> F m(E x, F y) throws F { return y; }
    static Object test() { return m(id(io()), run()); }
    static Object nested() { return m(id(io()), unchecked(exception())); }
}"#)],
        &[],
    );
    assert!(errors.is_empty());
}

#[test]
fn explicit_exception_argument_is_not_a_defaulted_inference_variable() {
    let dir = common::Workspace::new("explicit-throws-lower-bound");
    std::fs::write(dir.0.join("Concrete.java"), r#"class Concrete {
    static <X extends java.io.IOException> X io() { return null; }
    static <I> I id(I x) { return x; }
    static <E extends Throwable, F extends E> F m(E x, F y) throws F { return y; }
    static Object test() { return m(id(io()), new RuntimeException()); }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let result = compiler.current_dir(&dir.0)
            .args(["-XDrawDiagnostics", "Concrete.java"]).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        let errors = String::from_utf8_lossy(&result.stderr);
        assert!(errors.contains("compiler.err.cant.apply.symbol: kindname.method, m,"), "{errors}");
    }
}

#[test]
fn distinct_exception_arguments_still_require_a_common_bound() {
    use common::{Workspace, jdk, ravac};
    let dir = Workspace::new("two-throws-lower-bounds");
    std::fs::write(dir.0.join("Guard.java"), r#"class Guard {
    static <X> X value() { return null; }
    static <T> T id(T t) { return t; }
    static <Q extends java.io.IOException> Q io() throws Q { return null; }
    static <E extends Exception, F extends E> F take(F x, E y) throws F { return x; }
    static RuntimeException test() throws Throwable { return id(take(id(id(value())), io())); }
}"#).unwrap();
    std::fs::write(dir.0.join("Sibling.java"), r#"class Sibling {
    static <X extends java.io.IOException> X io() { return null; }
    static <T> T id(T x) { return x; }
    static <Y> Y y() { return null; }
    static <E extends Exception, F extends E> F m(E x, F y) throws F { return null; }
    static RuntimeException test() throws Exception { return id(m(id(io()), id(y()))); }
}"#).unwrap();
    std::fs::write(dir.0.join("Unchecked.java"), r#"class Unchecked {
    static <X> X x() { return null; }
    static <Y extends AssertionError> Y y() { return null; }
    static <Q extends RuntimeException> Q q(Q x) { return x; }
    static <P> P p(P x, P y) { return x; }
    static <E extends Throwable, F extends E> Object m(E x, F y) throws F { return null; }
    static Object test() { return p(m(q(x()), y()), x()); }
}"#).unwrap();
    for file in ["Guard.java", "Sibling.java", "Unchecked.java"] {
        for mut compiler in [jdk("javac"), ravac()] {
            let result = compiler.current_dir(&dir.0)
                .args(["-XDrawDiagnostics", file]).output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{file}");
            let errors = String::from_utf8_lossy(&result.stderr);
            assert!(errors.contains("compiler.misc.incompatible.upper.bounds:"), "{errors}");
        }
    }
}

#[test]
fn nested_lambda_failure_keeps_the_most_specific_overload() {
    let errors = compare_diagnostics(
        "selected-nested-lambda",
        &[("T.java", r#"import java.util.function.Function;
class T {
    static <X> X value() { return null; }
    static <T> T id(T t) { return t; }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static void pick(Object x) {}
    static void pick(String x) {}
    void run() {
        pick(id(map("s", x -> x)));
        pick(id(map(value(), x -> x)));
    }
}"#)],
        &[],
    );
    assert!(errors.contains("compiler.misc.incompatible.bounds: U,"));
}

#[test]
fn conditional_nested_callback_failure_does_not_reopen_overload_selection() {
    let errors = compare_diagnostics(
        "conditional-selected-nested-lambda",
        &[("T.java", r#"import java.util.function.Function;
class T {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static String pick(Object x) { return "Object"; }
    static String pick(String x) { return "String"; }
    String run(boolean flag) {
        pick(first(map(1, x -> x), null));
        return pick(first(flag ? map(value(), x -> x) : null, null));
    }
}"#)],
        &[],
    );
    assert!(errors.contains("compiler.misc.incompatible.bounds: U,"));
}

#[test]
fn nested_lambda_numeric_overloads_keep_the_inferred_result_diagnostic() {
    compare_diagnostics(
        "selected-nested-lambda-primitive",
        &[("T.java", r#"import java.util.function.Function;
class T {
    static <T> T id(T t) { return t; }
    static <R> R map(Function<String,R> f) { return f.apply("4"); }
    static void pick(int x) {}
    static void pick(double x) {}
    void run() {
        pick(id(map(s -> Double.valueOf(s))));
        pick(id(map(Double::valueOf)));
    }
}"#)],
        &[],
    );
}

#[test]
fn nested_callback_checks_bounds_even_when_the_standalone_input_fits() {
    let errors = compare_diagnostics(
        "selected-callback-bounded-input",
        &[("T.java", r#"import java.util.function.*;
class T {
    static <X extends CharSequence> X value() { return null; }
    static <T> T id(T t) { return t; }
    static <T> T get(Supplier<T> f) { return f.get(); }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static void pick(Object o) {}
    static void pick(CharSequence o) {}
    static void take(CharSequence o) {}
    void run(boolean flag) {
        pick(map(value(), x -> "ok"));
        take(map(value(), x -> x));
        pick(map(get(() -> flag ? id(value()) : null), x -> x));
    }
}"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.misc.incompatible.bounds: U,").count(), 2);
}

#[test]
fn eager_return_constraints_fix_nested_lambda_results() {
    let errors = compare_diagnostics(
        "eager-nested-lambda-results",
        &[("Test.java", r#"import java.util.function.Function;
class Test {
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends CharSequence> X text() { return null; }
    static <T> T id(T t) { return t; }
    static <T> T first(T a, T b) { return a; }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static void pick(Object o) {}
    static void pick(CharSequence s) {}
    void run() {
        Object ok = first(first(map(value(), x -> x), 1), 2);
        var free = first(first(map("s", x -> x), 1), "s");
        Object mixed = first(first(map("s", x -> x), 1), "s");
        Object bad = first(first(map(value(), x -> x), 1), "s");
        Object local = first(first(map(value(), x -> { var y = x; return y; }), 1), id("s"));
        pick(first(first(map(map(text(), x -> x), y -> y), "s"), 1));
    }
}"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.misc.incompatible.ret.type.in.lambda").count(), 4);
}

#[test]
fn eager_nested_block_lambda_is_rejected_in_both_diagnostic_modes() {
    let source = r#"import java.util.function.Function;
class Test {
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    Object test() {
        return first(first(map(value(), x -> { var y = x; return y; }), 1), "s");
    }
}"#;
    let errors = compare_diagnostics("eager-nested-block", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.ret.type.in.lambda"));
    let workspace = common::Workspace::new("eager-nested-block-plain");
    std::fs::write(workspace.0.join("Test.java"), source).unwrap();
    let output = common::ravac().current_dir(&workspace.0).arg("Test.java").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn exact_reference_returns_preserve_lifted_bounds_on_fresh_inputs() {
    let errors = compare_diagnostics(
        "exact-reference-fresh-input-bounds",
        &[("T.java", r#"import java.util.List;
import java.util.function.Function;
class T {
    static <X extends CharSequence> X text() { return null; }
    static <X extends Comparable<? super X>> X other() { return null; }
    static <A,B> A use(A a, B b, Function<A,A> f) { return a; }
    String independent() { return use(first(other(), ""), other(), String::trim); }
    static <X extends List<X>> X list() { return null; }
    static <T> T id(T a) { return a; }
    static <T> T first(T a, T b) { return a; }
    static <A> A same(A a, Function<A,A> f) { return a; }
    static String[] array(Object a) { return null; }
    static Integer number(java.io.Serializable a) { return 1; }
    void test() {
        var good = same(first(text(), ""), T::array);
        var upper = same(id(text()), T::array);
        var lower = same(first(list(), ""), T::number);
    }
}"#)],
        &[],
    );
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X"));
    assert!(errors.contains("compiler.misc.inferred.do.not.conform.to.lower.bounds: T"));
}

#[test]
fn earlier_lifted_upper_conflict_precedes_a_siblings_fresh_lower_bound() {
    let errors = compare_diagnostics(
        "exact-reference-sibling-conflict-order",
        &[("T.java", r#"import java.util.List;
import java.util.function.Function;
class T {
    static <X extends List<X>> X get() { return null; }
    static <T> T id(T x) { return x; }
    static <T> T first(T x, T y) { return x; }
    static <A> A use(A a, A b, Function<A,A> f) { return a; }
    void test() {
        var result = use(id(get()), first(1, get()), Object::toString);
    }
}"#)],
        &[],
    );
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X"));
}

#[test]
fn nested_lambda_bounds_survive_conditionals_inside_and_outside_the_callback() {
    for (label, bound, target, expression) in [
        (
            "inner", "Comparable<X>", "Iterable",
            r#"get(() -> map(flag ? first(value(), "s") : null, x -> x))"#,
        ),
        (
            "outer", "CharSequence", "Comparable",
            "flag ? get(() -> map(value(), x -> x)) : null",
        ),
        (
            "both", "CharSequence", "Comparable",
            "flag ? get(() -> map(flag ? id(value()) : value(), x -> x)) : null",
        ),
    ] {
        let source = format!(r#"import java.util.function.*;
class T {{
    static <X extends {bound}> X value() {{ return null; }}
    static <T> T id(T t) {{ return t; }}
    static <T> T first(T a, T b) {{ return a; }}
    static <T> T get(Supplier<T> f) {{ return f.get(); }}
    static <T,U> U map(T t, Function<T,U> f) {{ return f.apply(t); }}
    static void pick(Object o) {{}}
    static void pick({target}<?> o) {{}}
    void test(boolean flag) {{ pick({expression}); }}
}}"#);
        let name = format!("nested-lambda-conditional-{label}");
        let errors = compare_diagnostics(&name, &[("T.java", &source)], &[]);
        assert!(errors.contains("compiler.misc.incompatible.bounds"));
        let workspace = common::Workspace::new(&name);
        std::fs::write(workspace.0.join("T.java"), &source).unwrap();
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&workspace.0).arg("T.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
        if label == "outer" {
            let unresolved = source.replace(expression, "flag ? missing : get(() -> map(value(), x -> x))");
            std::fs::write(workspace.0.join("T.java"), unresolved).unwrap();
            assert!(run(common::ravac()).contains("missing"));
        }
    }
}

#[test]
fn exact_references_report_shadowed_variables_in_lifted_bounds() {
    let source = r#"import java.util.List;
import java.util.function.Function;
class Test {
    static <X extends CharSequence> X text() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <T> T id(T a) { return a; }
    static <T> T first(T a, T b) { return a; }
    static <X> X same(X a, Function<X,X> f) { return a; }
    String[] array(Object a) { return null; }
    static class Co implements java.io.Serializable {
        Co(java.io.Serializable a) {}
    }
    void test() {
        var upper = same(id(text()), this::array);
        var lower = same(first(list(), ""), Co::new);
    }
}
"#;
    compare_diagnostics("exact-reference-shadowed", &[("Test.java", source)], &[]);
    let workspace = common::Workspace::new("exact-reference-shadowed-plain");
    std::fs::write(workspace.0.join("Test.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Test.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn recursive_call_arguments_keep_both_unresolved_upper_bounds() {
    let name = "recursive-argument-bound-chain";
    let source = r#"class T {
    static <X extends Comparable<X>> X value() { return null; }
    static <U,S extends U> U map(S s) { return null; }
    static <U,S extends U> U join(S s, U u) { return u; }
    static <R> R id(R r) { return r; }
    void test() {
        map(value());
        id(map(value()));
        join(value(), 1);
    }
}"#;
    let errors = compare_diagnostics(name, &[("T.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X, S,U,"));
    let workspace = common::Workspace::new(name);
    std::fs::write(workspace.0.join("T.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("T.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    let callback = r#"import java.util.function.Function;
class T {
    static <X extends Comparable<X>> X value() { return null; }
    static <U,S extends U> U map(S t, Function<S,U> f) { return null; }
    static void pick(Object o) {}
    static void pick(Comparable<?> o) {}
    void test() { pick(map(value(), x -> null)); }
}"#;
    compare_diagnostics("recursive-argument-bound-callback", &[("T.java", callback)], &[]);
}

#[test]
fn recursive_sibling_bounds_reject_direct_and_lifted_lower_bounds() {
    let source = r#"class Bounds {
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V pick(T t, U u) { return null; }
    @SafeVarargs static <A,B extends A> B many(A a, B... b) { return b[0]; }
    void test() {
        pick(text(), "ok");
        pick(text(), id("ok"));
        pick(text(), 1);
        pick(text(), id(1));
        many(text(), null, id(1));
    }
}"#;
    let errors = compare_diagnostics("recursive-sibling-lower", &[("Bounds.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: int, U"));
    assert!(errors.contains("compiler.misc.inferred.do.not.conform.to.lower.bounds: U, java.lang.Integer,V,X"));
    let workspace = common::Workspace::new("recursive-sibling-lower-plain");
    std::fs::write(workspace.0.join("Bounds.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Bounds.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn callback_does_not_hide_a_conflict_between_sibling_arguments() {
    let errors = compare_diagnostics(
        "recursive-sibling-callback",
        &[("Bounds.java", r#"import java.util.function.Function;
class Bounds {
    static <X extends java.util.List<X>> X list() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V pick(T t, U u, Function<U,U> f) { return null; }
    Object value = pick(list(), id(1), x -> x);
}"#)],
        &[],
    );
    assert!(errors.contains("compiler.misc.inferred.do.not.conform.to.lower.bounds"));
}

#[test]
fn dependent_array_lower_bound_must_satisfy_its_siblings_upper_bound() {
    let errors = compare_diagnostics(
        "dependent-array-sibling",
        &[("Arrays.java", r#"class Arrays {
    static <X> X id(X x) { return x; }
    static <T,U extends T> U pick(T x, U y) { return y; }
    static <X extends CharSequence> X text() { return null; }
    static <X extends Cloneable> X cloneable() { return null; }
    Object a = pick(cloneable(), new Object[0]);
    Object b = pick(text(), new Object[0]);
    Object c = pick(text(), new int[0]);
    Object d = pick(id(text()), new Object[0]);
}"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.misc.inconvertible.types").count(), 3);
}

#[test]
fn lifted_supplier_bounds_apply_to_the_result_and_its_subtype() {
    let source = r#"import java.util.function.Supplier;
class S {
    static <X extends Enum<X>> X en() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X> X any() { return null; }
    static <X,Y extends X> X forward(X x) { return x; }
    static <X,Y extends X,Z extends Y> X through(X x) { return x; }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return null; }
    static <T,U extends T,V extends U> V tied(T t, V v, Supplier<V> f) { return null; }
    static void pick(Object x) {}
    static void pick(String x) {}
    void test() {
        pick(feed(val(), () -> forward(any())));
        pick(tied(en(), null, () -> through(null)));
    }
}"#;
    let errors = compare_diagnostics("supplier-result-subtype", &[("S.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 2);
    let workspace = common::Workspace::new("supplier-result-subtype-plain");
    std::fs::write(workspace.0.join("S.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("S.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn recursive_supplier_result_must_fit_the_input_bounds() {
    let dir = common::Workspace::new("recursive-supplier-conflict");
    std::fs::write(dir.0.join("Bad.java"), r#"import java.util.function.Supplier;
class Bad {
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    static void pick(Object x) {}
    static void pick(CharSequence x) {}
    void test() { pick(id(feed(list(), () -> text()))); }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let result = compiler.current_dir(&dir.0)
            .args(["-XDrawDiagnostics", "Bad.java"]).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        let errors = String::from_utf8_lossy(&result.stderr);
        assert!(errors.contains("compiler.err.cant.apply.symbol: kindname.method, feed,"), "{errors}");
        assert!(errors.contains("compiler.misc.incompatible.upper.bounds"), "{errors}");
    }
}

#[test]
fn a_nested_identity_call_preserves_the_supplier_input_constraint() {
    let dir = common::Workspace::new("nested-supplier-input");
    std::fs::write(dir.0.join("Nested.java"), r#"import java.util.function.Supplier;
class Nested {
    static <X extends java.util.List<X>> X list() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T> U feed(T t, Supplier<U> f) { return f.get(); }
    Integer test() { return feed(num(), () -> low(id(list()))); }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let result = compiler.current_dir(&dir.0).arg("Nested.java").output().unwrap();
        assert_eq!(result.status.code(), Some(1));
    }
}

#[test]
fn recursive_input_conflicts_with_a_fresh_supplier_below_two_dependent_bounds() {
    let source = r#"import java.util.function.Supplier;
class Chain {
    static <X extends Comparable<X>> X recursive() { return null; }
    static <X extends Comparable<X>> X one(X x) { return x; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T,V extends U> V join(T t, U u, Supplier<V> f) { return null; }
    static <T,U extends T,V extends U> V chain(T t, Supplier<V> f) { return null; }
    static void pick(String x) {}
    static void pick(Object x) {}
    void test() {
        pick(join(recursive(), null, () -> id(id(any()))));
        chain(recursive(), () -> low(any()));
        pick(join(recursive(), null, () -> null));
        pick(join(one("s"), null, () -> low(null)));
        pick(chain(recursive(), () -> id("s")));
    }
}"#;
    let errors = compare_diagnostics("deep-supplier-conflict", &[("Chain.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 2);
    let workspace = common::Workspace::new("deep-supplier-conflict-plain");
    std::fs::write(workspace.0.join("Chain.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Chain.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn a_recursive_supplier_input_can_constrain_a_separate_result() {
    let source = r#"import java.util.function.Supplier;
class Second {
    static <X extends Comparable<X>> X rec() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X,Y> Y consume(X x) { return null; }
    static <T,U extends T,V extends U> V chain(T t, Supplier<V> f) { return null; }
    void test() {
        chain(1, () -> low(rec()));
        chain(1, () -> consume(rec()));
    }
}"#;
    let errors = compare_diagnostics("recursive-supplier-input", &[("Second.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 1);
    let workspace = common::Workspace::new("recursive-supplier-input-plain");
    std::fs::write(workspace.0.join("Second.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Second.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn lifted_argument_conflicts_are_reported_on_the_target_variable() {
    let errors = compare_diagnostics(
        "lifted-target-lower-order",
        &[("Test.java", r#"class Test {
    static class Field<B> {}
    static <X> Field<X> field(X x) { return null; }
    static <Y> Field<Y>[] fields(Y[] y) { return null; }
    static <A> Field<A> pick(Field<A> f, A a) { return null; }
    static <A> Field<A> rev(A a, Field<A> f) { return null; }
    static <P> Field<P> first(P p) { return pick(field(p), "s"); }
    static <P> Field<P> last(P p) { return rev("s", field(p)); }
    static <P> Field<P> array(P p, P[] ps) { return pick(field(p), fields(ps)); }
}"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.misc.incompatible.bounds: A,").count(), 3);
    assert_eq!(errors.matches("compiler.misc.lower.bounds: P,java.lang.String").count(), 2);
}

#[test]
fn plain_lifted_bounds_distinguish_variables_and_qualified_names() {
    let source = r#"class Test<T> {
    static class Field<A> {}
    static <T> Field<T> field(T x) { return null; }
    static <T> Field<T> pick(Field<T> f, T x) { return null; }
    static <X> X id(X x) { return x; }
    static <T> Field<T> same(T t) { return pick(field(t), "s"); }
    Field<T> outer(T t) { return pick(field(t), "s"); }
    static Field<java.sql.Date> dates(java.sql.Date p) { return pick(field(p), new java.util.Date()); }
    static <P> Field<? extends Integer> wild(P p) { return pick(field(p), id(p)); }
}"#;
    let errors = compare_diagnostics("lifted-bounds", &[("Test.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.bounds: T,").count(), 4);
    let workspace = common::Workspace::new("lifted-bounds-plain");
    std::fs::write(workspace.0.join("Test.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Test.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn dependent_array_arguments_restore_their_dimensions_in_bound_errors() {
    let source = r#"class Arrays {
    static <X extends Number> X number() { return null; }
    static <T,U extends T> U one(T t, U[] u) { return null; }
    static <T,U extends T> U two(T t, U[][] u) { return null; }
    static <T,U extends T> U mixed(T t, U u, U[] us) { return null; }
    Object first() { return one(number(), new String[0]); }
    Object second() { return two(number(), new String[0][]); }
    Object third() { return mixed(number(), null, new String[0]); }
}"#;
    let errors = compare_diagnostics("dependent-components", &[("Arrays.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.inconvertible.types: java.lang.String[], U[]").count(), 2);
    assert!(errors.contains("compiler.misc.inconvertible.types: java.lang.String[][], U[][]"));
}

#[test]
fn a_fresh_array_projection_must_not_drop_the_target_of_the_sibling() {
    let workspace = common::Workspace::new("fresh-array-projection-conflict");
    let file = workspace.0.join("Conflict.java");
    std::fs::write(&file, r#"class Conflict {
    static <A> A take(Class<A> c) { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <T,U extends T> U pick(T t, U[] u) { return null; }
    String test(Class<?> any) { return pick(take(any), low(new Number[0])); }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn array_targets_retry_the_dependent_input_unless_an_equality_fixes_it() {
    let source = r#"class Bounds {
    static <X extends Cloneable> X get() { return null; }
    static <T,U extends T,V extends U> V pick(T t, U u) { return null; }
    static <T,U extends T,V extends U> V element(T t, U[] u) { return null; }
    static <T,U extends T,V extends U> V fixed(T t, U u, Class<U> type) { return null; }
    static <T,U extends T,V extends U,W extends V,X extends W> X deep(T t, U u) { return null; }
    static <T,U extends T,V extends U,W extends V> W middle(T t, U u, Class<V> type) { return null; }
    Integer[] third() { return deep(null, new String[0]); }
    Object[] pinned() { return middle(null, new String[0], Object.class); }
    Object[] first() { return pick(get(), new int[0]); }
    Integer[] second() { return element(null, new String[0][]); }
    String[][] valid() { return fixed(null, new String[0], Object.class); }
}"#;
    let errors = compare_diagnostics("array-chain-target", &[("Bounds.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.prob.found.req").count(), 3);
    assert!(errors.contains("compiler.misc.inconvertible.types: int[], U"));
    assert!(errors.contains("compiler.misc.inconvertible.types: java.lang.String[], U"));
    assert!(errors.contains("compiler.misc.inconvertible.types: java.lang.String[][], U[]"));
    let workspace = common::Workspace::new("array-chain-plain");
    std::fs::write(workspace.0.join("Bounds.java"), source).unwrap();
    for options in [vec![], vec!["-Xdiags:verbose"]] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&workspace.0).args(&options).arg("Bounds.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    }
}

#[test]
fn multiple_lower_bounds_use_the_common_type_for_an_array_target() {
    let source = r#"class Multiple {
    static <T,U extends T,V extends U> V pick(T t, U a, U b) { return null; }
    int[] rejected() { return pick("s", new Number[0], new Integer[0]); }
    String[] accepted() { return pick(null, new String[0][], new Integer[0]); }
}"#;
    let errors = compare_diagnostics("array-common-target", &[("Multiple.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.prob.found.req").count(), 1);
    assert!(errors.contains("compiler.misc.inconvertible.types: java.lang.Number[], U"));
}

#[test]
fn recursive_argument_through_a_dependent_result_retries_the_outer_call() {
    let workspace = common::Workspace::new("indirect-recursive-bound");
    let file = workspace.0.join("Indirect.java");
    std::fs::write(&file, r#"class Indirect {
    static <X extends Comparable<X>> X rec() { return null; }
    static <X,Y extends X> Y low(X x) { return null; }
    static <X,Y extends X,Z extends Y> Z deep(X x) { return null; }
    static <X,Y extends X> X upper(X x) { return x; }
    static <X,Y extends X> Y two(X x, X y) { return null; }
    static <T,U extends T> U pick(T t, U[] u) { return null; }
    Integer bad() { return pick(low(rec()), new Integer[0]); }
    Integer deeper() { return pick(deep(rec()), new Integer[0]); }
    Integer good() { return pick(upper(rec()), new Integer[0]); }
    Integer alsoGood() { return pick(two(rec(), 1), new Integer[0]); }
    static <X,Y extends X> Y eq(X x, Class<X> c) { return null; }
    static <X extends Comparable<? super X>> X sup() { return null; }
    Integer pinned() { return pick(eq(sup(), Integer.class), new Integer[0]); }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(errors.matches("compiler.err.").count(), 2, "{errors}");
        for line in [8, 9] {
            assert!(errors.contains(&format!("Indirect.java:{line}:")), "{errors}");
        }
        assert_eq!(errors.matches("compiler.misc.inconvertible.types: java.lang.Integer[], U[]").count(), 2);
    }
}

#[test]
fn target_equality_rechecks_standalone_arguments_with_raw_lower_bounds() {
    let source = r#"import java.util.*;
class Check {
    static <T> List<T> choose(Class<? extends T> type) { return null; }
    static <T,U> List<T> copy(List<? extends T> list, U u) { return null; }
    List<List> valid() { return choose(List.class); }
    List<List<?>> literal() { return choose(List.class); }
    List<Collection<String>> variable(List<ArrayList> values) { return copy(values, 1); }
}
"#;
    let errors = compare_diagnostics("raw-lower", &[("Check.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.prob.found.req").count(), 2);
    let workspace = common::Workspace::new("raw-lower-plain");
    std::fs::write(workspace.0.join("Check.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Check.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn a_fresh_supplier_failure_points_to_the_returned_value_before_boxing() {
    let source = r#"import java.util.function.Supplier;
class Scope {
    static <X extends CharSequence & Comparable<X>> X value() { return null; }
    static <T,U extends T> U feed(T x, Supplier<U> s) { return null; }
    static String k = "outer";
    Object local() { return feed(value(), () -> { int k = 1; return k; }); }
    Object pattern(Object o) { return feed(value(), () -> o instanceof Integer k ? k : null); }
    Object block(boolean f) { return feed(value(), () -> { if (f) return 1; return 2; }); }
    Object numeric(boolean f) { return feed(value(), () -> { return f ? 1 : 2L; }); }
    Object mixed(boolean f) { return feed(value(), () -> f ? 1 : "s"); }
    Object arm(int i) { return feed(value(), () -> switch (i) { case 1 -> null; default -> 1; }); }
}
"#;
    let errors = compare_diagnostics("fresh-supplier-site", &[("Scope.java", source)], &[]);
    assert!(errors.contains("6 errors"), "{errors}");
    let workspace = common::Workspace::new("fresh-supplier-site-plain");
    std::fs::write(workspace.0.join("Scope.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Scope.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn reversed_callback_bounds_conflict_in_conditional_switch_and_block_results() {
    let errors = compare_diagnostics(
        "reversed-callback-result-bounds",
        &[("Reject.java", r#"import java.util.function.Function;
class Reject {
    @SafeVarargs static <X extends Number & Comparable<X>> X var(X... xs) { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <V extends U,U extends T,T> V rev(T t, U u, Function<U,V> f) { return f.apply(u); }
    static void pick(Object o) {}
    static void pick(Runnable r) {}
    void run(boolean flag) {
        pick(rev(var(), null, x -> flag ? num() : null));
        pick(rev(var(), null, x -> { return num(); }));
        pick(rev(var(), null, x -> switch (1) { case 0 -> null; default -> num(); }));
    }
}
"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 3);
}

#[test]
fn incompatible_callback_bounds_in_a_conditional_or_switch_argument() {
    let source = r#"import java.util.function.Function;
class Reject {
    static <X extends Enum<X>> X first() { return null; }
    static <X extends Enum<X>> X second(String s) { return null; }
    static <T,U extends T,V extends U> V map(T t, Function<U,V> f) { return null; }
    static void pick(Object o) {}
    static void pick(java.util.List<?> l) {}
    void run(boolean flag) {
        pick(flag ? map(first(), x -> flag ? second(null) : null) : null);
        pick(switch (flag ? 1 : 0) { case 1 -> map(first(), x -> second(null)); default -> null; });
    }
}
"#;
    let errors = compare_diagnostics("callback-branch", &[("Reject.java", source)], &[]);
    assert!(errors.contains("4 errors"), "{errors}");
    let workspace = common::Workspace::new("callback-branch-plain");
    std::fs::write(workspace.0.join("Reject.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Reject.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn a_failed_conditional_without_a_standalone_type_has_an_argument_position() {
    let workspace = common::Workspace::new("failed-conditional-position");
    std::fs::write(workspace.0.join("Reject.java"), r#"import java.util.function.Function;
class Reject {
    static <X extends Enum<X>> X en() { return null; }
    static <T,U extends T,V extends U> V link(T t, U u, Function<U,V> f) { return null; }
    static <X extends Number> X f(Object x) { return null; }
    static void pick(Object o) {}
    void run(boolean flag) { pick(flag ? link(en(), null, x -> f(1)) : null); }
}
"#).unwrap();
    let diagnostic = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0)
            .args(["-XDrawDiagnostics", "Reject.java"]).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{errors}");
        errors.lines().find(|line| line.contains("kindname.method, pick,"))
            .unwrap_or_else(|| panic!("{errors}")).to_owned()
    };
    assert_eq!(diagnostic(common::ravac()), diagnostic(common::jdk("javac")));
}

#[test]
fn wildcard_upper_bounds_are_checked_after_applicability() {
    let source = r#"class Reject {
    interface Box<T> {}
    interface I<T> {}
    interface J<T> extends I<T> {}
    interface K<T> extends I<java.util.List<T>> {}
    static <T extends I<Integer>> void exact(Box<? super T> x) {}
    static <T extends I<? super String>> void lower(Box<? super T> x) {}
    static <T extends K<? super String>> void nested(Box<? super T> x) {}
    void test(Box<J<?>> j, Box<I<? super Integer>> i, Box<K<? super Number>> k,
              Box<? extends J<?>> unknown, Box<? extends J<String>> concrete) {
        exact(j);
        lower(i);
        nested(k);
        exact(unknown);
        exact(concrete);
    }
}
"#;
    let errors = compare_diagnostics("wildcard-upper", &[("Reject.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds").count(), 4);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 1);
    let workspace = common::Workspace::new("wildcard-upper-plain");
    std::fs::write(workspace.0.join("Reject.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Reject.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn a_declared_subinterface_can_leave_a_wildcard_intersection_in_the_formal() {
    let source = r#"class Reject<U> {
    interface Box<X> {}
    interface I<X> {}
    interface J<X> extends I<X> {}
    static <T extends J<Integer>> void pick(Box<? super T> a) {}
    <T extends J<? super U>> void lower(Box<? super T> a) {}
    void run(Box<I<? super String>> a, Box<I<? extends String>> b) {
        pick(a);
        lower(b);
    }
}
"#;
    let errors = compare_diagnostics("wildcard-intersection-formal", &[("Reject.java", source)], &[]);
    assert!(errors.contains("java.lang.Object&Reject.J<java.lang.Integer>&Reject.I<? super java.lang.String>"));
    let workspace = common::Workspace::new("wildcard-intersection-plain");
    std::fs::write(workspace.0.join("Reject.java"), source).unwrap();
    for mode in ["-Xdiags:compact", "-Xdiags:verbose"] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&workspace.0).args([mode, "Reject.java"]).output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    }
}

#[test]
fn captured_parent_conflicts_report_incompatible_upper_bounds() {
    let source = r#"class Reject {
    interface Box<X> {}
    interface I<X> {}
    interface J<X> extends I<java.util.List<X>> {}
    static <T extends J<Integer>> void pick(Box<? super T> a) {}
    void run(Box<? extends I<Integer>> a) { pick(a); }
}
"#;
    let errors = compare_diagnostics("capture-parent-conflict", &[("Reject.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: T"));
}

#[test]
fn identity_on_callback_parameter_or_factory_preserves_the_overload() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    interface Self<X> {}
    static <X extends Self<? extends X>> X key() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends Comparable<? super X>> X up() { return null; }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U,W,Z> V many(T t,U u,Function<V,U> f) { f.apply(null); return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Double x) { return "specific"; }
    static String choose(Object x) { return "object"; }
    static String choose(Enum<?> x) { return "specific"; }
    public static void main(String[] args) {
        for (boolean flag : new boolean[] {true, false}) {
            System.out.println(pick(many(key(), any(), x -> { return id(x); })));
            System.out.println(pick(flag ? many(key(), any(), x -> flag ? id(x) : null) : null));
            System.out.println(pick(many(key(), any(), x -> id(null))));
            System.out.println(choose(flag ? null : many(up(), any(), x -> flag ? id(x) : val())));
            System.out.println(pick(flag ? many(key(), any(), x -> flag ? id(up()) : null) : null));
        }
    }
}"#;
    assert_eq!(compare_program("callback-identity-parameter", source), b"object\n".repeat(10));
}

#[test]
fn standalone_arguments_preserve_callback_bounds_in_generic_wrappers() {
    let source = r#"package demo;
import java.util.function.Function;
public class Main {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<? super X>> X sup() { return null; }
    static <X> X any() { return null; }
    static <X> X first(X x, X y) { return x; }
    static <X> X take(X a, X b, X c) { return b; }
    static <X,Y> Y second(X x, Y y) { return y; }
    static <T,U extends T,V extends U,W> V call(T t, U u, Function<V,U> f) { return null; }
    static String pick(Object x) { return "object"; }
    static String pick(Double x) { return "specific"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        System.out.println(pick(first(call(num(), any(), x -> flag ? sup() : null), null)));
        System.out.println(pick(first(call(num(), any(), x -> flag ? sup() : null), 1.0)));
        System.out.println(pick(take(null, call(num(), any(), x -> flag ? sup() : null), (Double)null)));
        System.out.println(pick(first(null, call(num(), any(), x -> flag ? sup() : null))));
        System.out.println(pick(second(call(num(), any(), x -> flag ? sup() : null), null)));
    }
}"#;
    assert_eq!(compare_program("identity-standalone-arguments", source), b"object\nobject\nobject\nobject\nspecific\n");
}

#[test]
fn recursive_input_keeps_the_callback_parameter_and_result_fresh() {
    let source = r#"import java.util.function.Function;
class Test {
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends Number> X bounded(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t,U u,Function<V,U> f) { return null; }
    static <V extends U,U extends T,T> V rev(T t,U u,Function<V,U> f) { return null; }
    static void pick(Object o) {}
    Object good() { return bounded(value()); }
    void bad(boolean flag) {
        pick(call(num(), null, x -> bounded(x)));
        pick(flag ? call(num(), null, x -> bounded(value())) : null);
        pick(rev(num(), null, x -> bounded(value())));
    }
}
"#;
    let errors = compare_diagnostics("bounded-callback-input", &[("Test.java", source)], &[]);
    assert!(errors.contains("5 errors"), "{errors}");
    compare_plain_callback_error("bounded-callback-plain", source);
}

#[test]
fn recursive_input_and_forwarded_result_conflict_before_the_branch_overload_is_chosen() {
    let source = r#"import java.util.function.Function;
class Test {
    static <X extends Comparable<X>> X val() { return null; }
    static <X> X any() { return null; }
    static <X,Y extends X> X extra(X x) { return x; }
    static <X,Y extends X,Z extends Y> Z call(X t, Y u, Function<Integer,Z> f) { return null; }
    static void pick(Object o) {}
    static void pick(String x) {}
    void test(boolean flag) {
        pick(flag ? call(val(), null, x -> extra(any())) : null);
    }
}
"#;
    let errors = compare_diagnostics("proper-input-branch", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: X, Z"));
    let identity = source.replace("<X,Y extends X> X extra", "<X> X extra");
    let errors = compare_diagnostics("proper-input-identity", &[("Test.java", &identity)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds"));
    let direct = source.replace("flag ? call", "call").replace(" : null);", ");");
    let errors = compare_diagnostics("proper-input-direct", &[("Test.java", &direct)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: X, Z"));
    for source in [source, identity.as_str(), direct.as_str()] {
        compare_plain_callback_error("proper-input-branch-plain", source);
    }
}

fn compare_plain_callback_error(name: &str, source: &str) {
    let workspace = common::Workspace::new(name);
    std::fs::write(workspace.0.join("Test.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).arg("Test.java").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn a_concrete_assignment_target_can_satisfy_both_recursive_bounds() {
    compare_program("proper-input-target", r#"package demo;
import java.util.function.Function;
class Main {
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V call(T t, U u, Function<Object,V> f) { return null; }
    static String test(boolean flag) {
        return flag ? call(text(), null, x -> id(text())) : null;
    }
    public static void main(String[] args) {
        System.out.println(test(true));
    }
}
"#);
}

#[test]
fn a_null_sibling_leaves_the_forwarded_result_unconstrained() {
    let errors = compare_diagnostics("proper-input-null-sibling", &[("Test.java", r#"import java.util.function.Function;
class Test {
    static <X extends Comparable<X>> X val() { return null; }
    static <X> X any() { return null; }
    static <X> X first(X a, X b) { return a; }
    static <T,U extends T,V extends U> V call(T t, Function<Integer,V> f) { return null; }
    static void pick(Object o) {}
    static void pick(String x) {}
    void test(boolean flag) {
        pick(flag ? call(val(), x -> first(any(), null)) : null);
        pick(call(val(), x -> first(null, any())));
    }
}
"#)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds"));
}

#[test]
fn a_forwarded_subtype_can_fail_before_the_overload_target_is_known() {
    let source = r#"import java.util.function.Function;
class Test {
    static <X extends Comparable<X>> X val() { return null; }
    static <U,V extends U> V low(U x) { return null; }
    static <T,U extends T,V extends U> V call(T t, Function<Integer,V> f) { return null; }
    static void pick(Object o) {}
    static void pick(String x) {}
    void test(boolean flag) {
        pick(flag ? call(val(), x -> low(1)) : null);
        pick(call(val(), x -> low(null)));
    }
}
"#;
    let errors = compare_diagnostics("proper-input-subtype", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: V, V,U,T,java.lang.Object,U"));
    compare_plain_callback_error("proper-input-subtype-plain", source);
}

#[test]
fn recursive_inputs_must_fit_the_erased_parameter_before_an_overload_is_selected() {
    let source = r#"package demo;
import java.util.List;
class Main {
    static <X extends Comparable<X>> X value() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <R> R first(R a, R b) { return a; }
    static <T extends U,U extends Number> String map(U y, T x) { return "chosen"; }
    static Object map(Object a, Object b) { return "fallback"; }
    static Object run() { return first(map(value(), list()), 1); }
    public static void main(String[] args) { System.out.println(run()); }
}
"#;
    let output = compare_program("recursive-input-descriptor", source);
    assert_eq!(output, b"fallback\n");
    let only = source.replace("    static Object map(Object a, Object b) { return \"fallback\"; }\n", "");
    let errors = compare_diagnostics("recursive-input-no-overload", &[("Main.java", &only)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds"));
}

#[test]
fn branch_checks_the_callback_before_discarding_the_object_overload() {
    let source = r#"import java.util.function.Function;
class Branches {
    static <X extends Number & Comparable<X>> X number() { return null; }
    static <X extends Number> X n(Integer i) { return null; }
    static <X, Y extends X> X forward(X x) { return x; }
    static <T, U extends T, V extends U> V link(T t, U u, Function<U, V> f) { return null; }
    static void pick(Object x) {}
    static void pick(Runnable x) {}
    void test(boolean flag) {
        pick(flag ? link(number(), null, x -> n(1)) : null);
        pick(flag ? link(number(), null, x -> {
            if (flag) return null;
            return forward(n(1));
        }) : null);
        pick(missing ? link(number(), null, x -> n(1)) : null);
        pick(flag ? link(number(), null, x -> { missing(); return n(1); }) : null);
        pick(1 ? link(number(), null, x -> n(1)) : null);
        final boolean fixed = true;
        pick((fixed = flag) ? link(number(), null, x -> n(1)) : null);
    }
}
"#;
    let errors = compare_diagnostics("branch-linked-result", &[("Branches.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 6);
    assert!(errors.contains("compiler.err.cant.assign.val.to.var"));
    assert_eq!(errors.matches("compiler.err.cant.resolve.location").count(), 2);
}

#[test]
fn check_nullary_lambda_results_against_recursive_input_bounds() {
    let source = r#"import java.util.function.Function;
class Bad {
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X val() { return null; }
    static <X extends CharSequence & Comparable<X>> X text() { return null; }
    static <X extends Number, Y extends X> Y nums() { return null; }
    static <T, U extends T, V extends U> V call(T t, Function<Integer, V> f) { return null; }
    static void pick(Object o) {}
    static void pick(Integer i) {}
    void test(boolean flag) {
        pick(call(val(), x -> val()));
        pick(call(val(), x -> any()));
        pick(call(val(), x -> text()));
        pick(flag ? call(val(), x -> nums()) : null);
        pick(call(val(), x -> null));
    }
}"#;
    let errors = compare_diagnostics("nullary-lambda-result", &[("Bad.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.prob.found.req").count(), 4);
    assert_eq!(errors.matches("compiler.err.cant.apply.symbol").count(), 4);
}

#[test]
fn an_independent_return_variable_still_has_to_fit_the_callback_result() {
    let source = r#"import java.util.function.Function;
class Bad {
    static <X extends Comparable<X>> X value() { return null; }
    static <X, Y> Y consume(X x) { return null; }
    static <X, Y extends X> Y low(X x) { return null; }
    static <T, U extends T, V extends U> V call(T t, Function<Integer, V> f) { return null; }
    static void pick(Object o) {}
    static void pick(String s) {}
    void test(boolean flag) {
        pick(call(value(), x -> consume(x)));
        pick(call(value(), x -> consume(new Object())));
        pick(flag ? call(value(), x -> consume("s")) : null);
        pick(call(value(), x -> low(x)));
    }
}"#;
    let errors = compare_diagnostics("independent-callback-return", &[("Bad.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.prob.found.req").count(), 4);
}

#[test]
fn null_argument_can_leave_the_callback_wrapper_with_incompatible_upper_bounds() {
    let source = r#"import java.util.function.Function;
class NullWrap {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <X extends Number> X narrow(X x) { return x; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static void pick(Object o) {}
    static void pick(String[] a) {}
    void bounded() { pick(apply(value(), x -> narrow(null))); }
    void bad() { pick(apply(value(), x -> id(null))); }
}
"#;
    let errors = compare_diagnostics("null-wrap", &[("NullWrap.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X, V,U,T,java.lang.Object"));
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: X, V,java.lang.Object,U,T,java.lang.Number"));
    assert!(errors.contains("4 errors"), "{errors}");
}

#[test]
fn fixed_callback_checks_the_unboxed_operand_against_recursive_input_bounds() {
    let source = r#"import java.util.List;
import java.util.function.Function;
class Proof {
    interface H<S> {}
    static class Raw implements H {}
    static <X extends H<? super X>> X hs() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static <T,U extends T,V extends U> V raw(T t, Function<Raw,V> fn) { return null; }
    static void pick(Object o) {}
    static void pick(String[] a) {}
    void bad(boolean b) {
        pick(apply(list(), x -> id(new Object())));
        pick(b ? apply(list(), x -> id(1)) : null);
        pick(apply(list(), x -> id(x)));
        pick(apply(list(), x -> id(1L)));
    }
    @SuppressWarnings("unchecked")
    void accepted() { pick(raw(hs(), x -> id(x))); }
}
"#;
    let errors = compare_diagnostics("callback-fixed-argument", &[("Proof.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: int, X"));
    assert!(errors.contains("8 errors"), "{errors}");
    let w = common::Workspace::new("callback-fixed-argument-plain");
    std::fs::write(w.0.join("Proof.java"), source).unwrap();
    for options in [&[][..], &["-Xdiags:verbose"]] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&w.0).args(options).arg("Proof.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            output.stderr
        };
        assert_eq!(run(common::ravac()), run(common::jdk("javac")));
    }
}

#[test]
fn a_forwarded_argument_cannot_share_two_unrelated_class_bounds() {
    let source = r#"import java.util.function.Function;
class ClassInput {
    static <X extends Number> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static void pick(Object o) {}
    void bad() { pick(apply(value(), x -> id("s"))); }
    void good() { pick(apply(value(), x -> id(1))); }
}
"#;
    let errors = compare_diagnostics("class-input", &[("ClassInput.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: java.lang.String, X"));
    assert!(errors.contains("2 errors"), "{errors}");
}

#[test]
fn disjoint_class_bounds_report_both_the_wrapper_and_the_competing_overload() {
    let source = r#"import java.util.function.Function;
class Specific {
    static <X extends Number> X value() { return null; }
    static <T> T id(T x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<String,V> fn) { return null; }
    static void pick(Object o) {}
    static void pick(Integer i) {}
    static void other(Object o) {}
    static void other(String s) {}
    void test(boolean flag) {
        pick(apply(value(), x -> id(x)));
        other(flag ? apply(value(), x -> id(x)) : null);
    }
}
"#;
    let errors = compare_diagnostics("class-input-overload", &[("Specific.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.bounds: V"));
    assert!(errors.contains("4 errors"), "{errors}");
    let w = common::Workspace::new("class-input-overload-verbose");
    std::fs::write(w.0.join("Specific.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&w.0).args(["-Xdiags:verbose", "Specific.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        output.stderr
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn forwarding_a_fresh_subtype_keeps_the_nested_parent_in_the_lambda_error() {
    let source = r#"import java.util.function.Function;
class Chain {
    static <X extends Comparable<? super X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <X,Y extends X> Y low(X t) { return null; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static void pick(Object o) {}
    static void pick(String[] a) {}
    void bad() { pick(apply(value(), x -> id(low(x)))); }
}
"#;
    let errors = compare_diagnostics("forwarded-subtype-parent", &[("Chain.java", source)], &[]);
    assert!(errors.contains("compiler.misc.infer.no.conforming.assignment.exists: T,U,V,X,X,X,Y"));
    assert!(errors.contains("2 errors"), "{errors}");
}

#[test]
fn forwarding_method_checks_its_declared_result_after_dependent_variables() {
    let source = r#"import java.util.function.Function;
class Forwarded {
    static <X extends java.util.List<X>> X value() { return null; }
    static <Z extends X,X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static void pick(Object o) {}
    static void pick(String[] a) {}
    void bad() { pick(apply(value(), x -> id((Number)null))); }
    void inferred() { pick(apply(value(), x -> id(new Object()))); }
}
"#;
    let diagnostics = compare_diagnostics("forwarded-result-order", &[("Forwarded.java", source)], &[]);
    assert!(diagnostics.contains("compiler.misc.infer.no.conforming.assignment.exists: Z,X"));
    assert!(diagnostics.contains("compiler.misc.inconvertible.types: java.lang.Number, X"));
    assert!(diagnostics.contains("4 errors"), "{diagnostics}");
}

#[test]
fn direct_callback_result_must_satisfy_recursive_factory_bound() {
    let source = r#"import java.util.function.Function;
class DirectOperand {
    static <X extends java.util.List<X>> X value() { return null; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static void pick(Object o) {}
    static void pick(String[] a) {}
    void bad() { pick(apply(value(), x -> x)); }
    void constant() { pick(apply(value(), x -> 1)); }
}
"#;
    let errors = compare_diagnostics("direct-operand", &[("DirectOperand.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: java.lang.Integer, V"));
    assert!(errors.contains("compiler.misc.inconvertible.types: int, V"));
    assert!(errors.contains("4 errors"), "{errors}");
}

#[test]
fn direct_and_forwarded_results_cannot_combine_unrelated_class_bounds() {
    let source = r#"import java.util.function.Function;
class FixedOperand {
    static <X extends java.util.ArrayList<String>> X value() { return null; }
    static <X extends String & java.io.Serializable> X text() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<Integer,V> fn) { return null; }
    static void pick(Object o) {}
    static void pick(String a) {}
    void bad() { pick(apply(value(), x -> x)); }
    void constant() { pick(apply(value(), x -> 1)); }
    void forwarded() { pick(apply(text(), x -> id(1))); }
}
"#;
    let errors = compare_diagnostics("fixed-operand", &[("FixedOperand.java", source)], &[]);
    assert!(errors.contains("compiler.misc.lower.bounds: java.lang.Integer)"));
    assert!(errors.contains("6 errors"), "{errors}");
}

#[test]
fn null_lambda_result_leaves_recursive_upper_bounds_unresolved() {
    let source = r#"import java.util.function.Function;
class Bounds {
    static <V> V id(V x) { return x; }
    static class A { interface H<X> {} }
    static class B { interface H<X> {} }
    static <X extends Comparable<X>> X value() { return null; }
    static <T,U extends T,V extends U> V call(T t, Function<B.H<?>,V> fn) { return null; }
    static <T,U extends T,V extends U> V other(T t, U u, Function<Integer,V> fn) { return null; }
    void test() {
        A.H<?> collision = call(value(), x -> null);
        A.H<?> simple = other(value(), null, x -> { return null; });
        A.H<?> forwarded = other(value(), null, x -> id(null));
        Object unresolved = call(value(), x -> id(null));
        Object valid = call(value(), x -> null);
    }
}"#;
    let errors = compare_diagnostics("null-callback", &[("Bounds.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: V, Bounds.A.H<?>,T,java.lang.Object,U"));
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: V, V,U,T,java.lang.Object"));
    assert!(errors.contains("4 errors"), "{errors}");
    let w = common::Workspace::new("null-callback-plain");
    std::fs::write(w.0.join("Bounds.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&w.0).args(["-Xdiags:verbose", "Bounds.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn direct_callback_result_checks_both_the_factory_and_the_assignment() {
    let source = r#"import java.util.List;
import java.util.function.Function;
class Assignment {
    interface H<S> {}
    static class Raw implements H {}
    static <X extends Comparable<String>> X text() { return null; }
    static <X extends List<X>> X list() { return null; }
    static <T,U extends T,V extends U> V raw(T t, Function<Raw,V> fn) { return null; }
    void test() {
        H value = raw(list(), x -> x);
        H<?> wildcard = raw(list(), x -> (Raw)null);
        Object block = raw(text(), x -> { missing(x); return 1; });
        String incompatible = raw(list(), x -> x);
    }
}"#;
    let errors = compare_diagnostics("direct-assignment", &[("Assignment.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: Assignment.Raw, V"));
    assert!(errors.contains("compiler.misc.upper.bounds: java.lang.String,T,java.lang.Object,U"));
    assert!(errors.contains("compiler.err.cant.resolve.location.args: kindname.method, missing"));
    assert!(errors.contains("5 errors"), "{errors}");

    let plain = source.replace("missing(x);", r#"int n="string";"#);
    let w = common::Workspace::new("direct-assignment-plain");
    std::fs::write(w.0.join("Assignment.java"), plain).unwrap();
    let output = common::ravac().current_dir(&w.0).arg("Assignment.java").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).unwrap();
    let body = text.find("String cannot be converted to int").unwrap();
    assert!(text[body..].contains("cannot infer type-variable(s)"), "{text}");
    assert!(text.contains("5 errors"), "{text}");
}

#[test]
fn generic_fallback_checks_the_upper_bounds_from_other_branches() {
    let source = r#"class Test {
    interface Op<A,B> { B apply(A x); }
    static <X> X any() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static <X,Y> Y use(X x) { return null; }
    static String use(Runnable x) { return "fixed"; }
    static String text(boolean flag) {
        return use(flag ? call(any(), any(), x -> x) : "s");
    }
    static String capture(boolean flag) {
        return use(switch (flag ? 0 : 1) {
            case 0 -> (Comparable<?>) null;
            default -> call(any(), null, x -> null);
        });
    }
    static String mixed(boolean flag) {
        return use(flag ? call(null, any(), x -> x) : flag ? 1 : "s");
    }
}"#;
    let errors = compare_diagnostics("branch-upper-bounds", &[("Test.java", source)], &[]);
    assert_eq!(errors.matches("inferred.do.not.conform.to.upper.bounds").count(), 3, "{errors}");
    compare_plain_callback_error("branch-upper-bounds-plain", source);
    let valid = source.replace("use(Runnable x)", "use(String x)")
        .replace("(Comparable<?>) null", "\"a\"")
        .replace("flag ? 1 :", "flag ? \"b\" :");
    assert!(compare_diagnostics("branch-fixed-target", &[("Test.java", &valid)], &[]).is_empty());
}

#[test]
fn recursive_factory_in_the_other_arm_keeps_the_parent_conflict() {
    let source = r#"class Test {
    interface Op<A,B> { B apply(A x); }
    static <X> X any() { return null; }
    static <X extends Comparable<X>> X value() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static <X,Y> Y use(X x) { return null; }
    static String use(Runnable x) { return "fixed"; }
    static String test(boolean flag) {
        return use(flag ? call(value(), any(), x -> x) : value());
    }
}"#;
    let errors = compare_diagnostics("recursive-factory-sibling", &[("Test.java", source)], &[]);
    assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
    compare_plain_callback_error("recursive-factory-sibling-plain", source);
}

#[test]
fn widening_a_mixed_branch_keeps_lambda_errors() {
    let source = r#"class Test {
    interface Op<A,B> { B apply(A x); }
    static <T,U extends T,V extends U,W,Z> V call(T t, U u, Op<V,U> f) { return null; }
    static <X extends Comparable<X> & Runnable> X job() { return null; }
    static <X> X any() { return null; }
    static <X extends java.util.ArrayList<X>> X deep() { return null; }
    static <X,Y> Y use(X x) { return null; }
    static String use(CharSequence x) { return "fixed"; }
    static String test(boolean flag) {
        return use(flag ? call(job(), any(), x -> missing) : flag ? "s" : deep());
    }
}"#;
    let errors = compare_diagnostics("mixed-branch-lambda", &[("Test.java", source)], &[]);
    assert!(errors.contains("cant.resolve.location: kindname.variable, missing"), "{errors}");
    compare_plain_callback_error("mixed-branch-lambda-plain", source);

    let field = source.replace("static String test", "String test").replace("-> missing", "-> this.missing");
    let workspace = common::Workspace::new("mixed-branch-missing-field");
    std::fs::write(workspace.0.join("Test.java"), field).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0)
            .args(["-XDexpectKeys=compiler.err.cant.resolve", "Test.java"]).output().unwrap();
        (output.status.code(), String::from_utf8(output.stderr).unwrap())
    };
    assert_eq!(run(common::ravac()), run(common::jdk("javac")));
}

#[test]
fn recursive_sibling_keeps_an_unbounded_parent_fresh_only_on_the_generic_fallback() {
    let source = r#"class Test {
    interface Self<S> {}
    interface Op<A,B> { B apply(A x); }
    static <X> X any() { return null; }
    static <X extends Self<X>> X self() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static <X,Y> Y use(X x) { return null; }
    static String use(String[] x) { return "fixed"; }
    static String test(boolean flag) {
        return use(flag ? call(any(), any(), x -> null) : self());
    }
}"#;
    let errors = compare_diagnostics("unbounded-recursive-sibling", &[("Test.java", source)], &[]);
    assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
    compare_plain_callback_error("unbounded-recursive-sibling-plain", source);
    let valid = source.replace("String[] x", "Runnable x");
    assert!(compare_diagnostics("recursive-fixed-target", &[("Test.java", &valid)], &[]).is_empty());
}

#[test]
fn a_standalone_sibling_must_satisfy_the_recursive_factory_bound() {
    let source = r#"class Test {
    interface Op<A,B> { B apply(A x); }
    static <X extends java.util.ArrayList<X>> X deep() { return null; }
    static <X extends Comparable<X>> X comparable() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static <X,Y> Y use(X x) { return null; }
    static String use(Runnable x) { return "fixed"; }
    static String test(boolean flag) {
        return use(flag ? call(null, null, x -> null) : flag ? "s" : deep());
    }
    static String other(boolean flag) {
        return use(flag ? call(null, null, x -> null) : flag ? "s" : comparable());
    }
}"#;
    let errors = compare_diagnostics("mixed-recursive-siblings", &[("Test.java", source)], &[]);
    assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
    assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: java.lang.Object, java.lang.String"), "{errors}");
    compare_plain_callback_error("mixed-recursive-siblings-plain", source);
}

#[test]
fn a_recursive_second_input_also_keeps_the_parent_pair_fresh() {
    let source = r#"class Test {
    interface Self<S> {}
    interface Op<A,B> { B apply(A x); }
    static <X> X any() { return null; }
    static <X extends Self<X>> X self() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static <X,Y> Y use(X x) { return null; }
    static String use(Runnable x) { return "fixed"; }
    static String test(boolean flag) {
        return use(flag ? call(any(), self(), x -> null) : self());
    }
    static String other(boolean flag) {
        return use(flag ? call(null, self(), x -> null) : self());
    }
}"#;
    let errors = compare_diagnostics("second-recursive-input", &[("Test.java", source)], &[]);
    assert_eq!(errors.matches("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object").count(), 2, "{errors}");
    compare_plain_callback_error("second-recursive-input-plain", source);
}

#[test]
fn a_generic_identity_keeps_the_recursive_second_input_conflict() {
    let source = r#"class Test {
    interface Self<S> {}
    interface Op<A,B> { B apply(A x); }
    static <X> X any() { return null; }
    static <X> X id(X x) { return x; }
    static <X extends Self<X>> X self() { return null; }
    static <X extends Comparable<X>,Y extends X> X value() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static Object test(boolean flag) {
        return id(flag ? call(any(), self(), x -> value()) : null);
    }
}"#;
    let errors = compare_diagnostics("second-input-identity", &[("Test.java", source)], &[]);
    assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
    compare_plain_callback_error("second-input-identity-plain", source);
}

#[test]
fn a_dependent_factory_variable_keeps_the_recursive_parent_conflict() {
    let source = r#"class Test {
    interface Op<A,B> { B apply(A x); }
    static <X extends Comparable<? super X>,Y extends X> X value() { return null; }
    static <T,U extends T,V extends U,W> V call(T t, T u, Op<V,U> f) { return null; }
    static <X,Y> Y use(X x) { return null; }
    static String use(String[] x) { return "fixed"; }
    static String test() {
        return use(call(null, value(), x -> null));
    }
}"#;
    let errors = compare_diagnostics("dependent-factory-variable", &[("Test.java", source)], &[]);
    assert!(errors.contains("inferred.do.not.conform.to.upper.bounds: U, V,java.lang.Object"), "{errors}");
    compare_plain_callback_error("dependent-factory-variable-plain", source);
}

#[test]
fn a_lifted_result_inherits_its_parents_recursive_upper_bounds() {
    let source = r#"class Test {
    static <X extends Number & Comparable<X>,Y extends X> Y child(X x) { return null; }
    interface Self<A> {}
    static class Parent implements Self<Parent> {}
    static class Child extends Parent {}
    static <X extends Self<X>,Y extends X> Y recursive(X x) { return null; }
    static <X extends Comparable<X>,Y extends X> X direct() { return null; }
    static <T,U extends T> U choose(T t, U u) { return u; }
    void test() {
        choose(new Child(), recursive(null));
        choose(null, direct());
        choose(null, child(null));
        choose(1, child(null));
        choose(null, child(1));
    }
}"#;
    let errors = compare_diagnostics("recursive-child-bounds", &[("Test.java", source)], &[]);
    assert!(errors.contains("incompatible.upper.bounds: Y, U,T,java.lang.Object,X,java.lang.Number,java.lang.Comparable<X>"), "{errors}");
}

#[test]
fn recursive_inputs_check_the_outer_lower_bound_with_its_type_arguments() {
    let source = r#"class Test {
    interface Self<A> {}
    static class Wrong implements Self<String> {}
    static class Good implements Self<Good> {}
    static class Child extends Good {}
    static <X extends Self<X>, Y extends X> Y child(X x) { return null; }
    static <X extends Self<X>> X direct(X x) { return null; }
    static <T,U extends T> U pick(T a, U b) { return b; }
    void test() {
        pick(new Wrong(), child(null));
        pick(new Wrong(), direct(null));
        pick(new Good(), direct(null));
        pick(new Child(), child(null));
    }
}"#;
    let errors = compare_diagnostics("recursive-outer-lower", &[("Test.java", source)], &[]);
    assert!(errors.contains("incompatible.upper.bounds: Y, U,T,java.lang.Object,X,Test.Self<X>"), "{errors}");
    assert!(errors.contains("incompatible.upper.bounds: X, U,T,java.lang.Object,Test.Self<X>"), "{errors}");
}

#[test]
fn intermediate_recursive_calls_must_fit_the_outer_input() {
    let source = r#"class Test {
    interface Self<A> {}
    static class Parent implements Self<Parent> {}
    static class Left extends Parent {}
    static class Right extends Parent {}
    static <X extends Self<X>,Y extends X> Y child(X x) { return null; }
    static <X extends Comparable<X>> X value(X x) { return null; }
    static <T,U extends T> U pick(T t, U u) { return u; }
    void test() {
        pick(new Left(), pick(new Right(), child(null)));
        pick(1L, pick("s", value(null)));
        pick(new Parent(), pick(new Right(), child(null)));
        pick((Object)null, pick("s", value(null)));
    }
}"#;
    let errors = compare_diagnostics("recursive-intermediate-call", &[("Test.java", source)], &[]);
    assert!(errors.contains("incompatible.upper.bounds: Y, U,T,Test.Self<X>,X,java.lang.Object,T,U"), "{errors}");
    assert!(errors.contains("incompatible.upper.bounds: X, U,T,java.lang.Comparable<X>,java.lang.Object,T,U"), "{errors}");
}

#[test]
fn fixed_outer_types_leave_a_recursive_conflict_at_the_inner_call() {
    let source = r#"class Test {
    static <X extends Comparable<X>, Y extends X> Y child(X x) { return null; }
    static <X extends Comparable<X>, Y extends X> X parent(X x) { return null; }
    static <T,U extends T> U pick(T t, U u) { return u; }
    static <T,U extends T> U lock(java.util.List<T> l, T a, U b) { return b; }
    static <T,U extends T> U feed(T t, java.util.function.Supplier<U> f) { return f.get(); }
    void test(java.util.List<Object> objects) {
        lock(objects, 1L, pick(null, pick(1, child(null))));
        feed(null, () -> pick(1, pick(new Object(), parent(null))));
    }
}"#;
    let errors = compare_diagnostics("recursive-fixed-outer", &[("Test.java", source)], &[]);
    assert!(errors.contains("Test.java:9:34: compiler.err.cant.apply.symbol"), "{errors}");
    assert!(errors.contains("1 error"), "{errors}");
}

#[test]
fn saved_branches_keep_wildcard_intersection_failures() {
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static void pick(Object x) {}
    static void pick(Comparable<?> x) {}
    void test(boolean flag) {
        pick(first(flag ? value() : null, null));
        pick(first(null, switch (flag ? 1 : 0) { case 0 -> null; default -> value(); }));
    }
}"#;
    let errors = compare_diagnostics("saved-wildcard-branches", &[("Test.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds: X").count(), 2, "{errors}");
    compare_plain_callback_error("saved-wildcard-branches-plain", source);
}

#[test]
fn wildcard_intersections_follow_the_selected_varargs_arity() {
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <T> T series(T... ts) { return null; }
    static void pick(Comparable<?> t) {}
    static void pick(Object t) {}
    void test(boolean flag) {
        pick(series(value()));
        pick(series(new Integer[0]));
        pick(series(value(), "s"));
    }
}"#;
    let errors = compare_diagnostics("wildcard-varargs-arity", &[("Test.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds: X").count(), 2, "{errors}");
    compare_plain_callback_error("wildcard-varargs-arity-plain", source);
}

#[test]
fn lambda_results_constrain_wildcard_intersections_before_rejection() {
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <T> T fixed(T a, java.util.function.Function<String,T> f) { return a; }
    @SafeVarargs static <T> T tail(T a, java.util.function.Function<String,T>... fs) { return a; }
    static void pick(Comparable<?> t) {}
    static void pick(Object t) {}
    void test() {
        pick(fixed(value(), s -> 1));
        pick(tail(value(), s -> 1, s -> 1));
        pick(tail(value(), s -> null));
    }
}"#;
    let errors = compare_diagnostics("wildcard-varargs-lambda", &[("Test.java", source)], &[]);
    assert!(errors.contains("Test.java:10:13: compiler.err.cant.apply.symbol"), "{errors}");
    assert!(errors.contains("1 error"), "{errors}");
    compare_plain_callback_error("wildcard-varargs-lambda-plain", source);
}

#[test]
fn a_supplier_result_must_fit_the_selected_overload_in_each_branch() {
    let source = r#"import java.util.function.*;
class Test {
    static <X extends Comparable<X>> X value() { return null; }
    static <T> T first(T a, T b) { return a; }
    static <T> T get(Supplier<T> f) { return f.get(); }
    static <T,U> U map(T t, Function<T,U> f) { return f.apply(t); }
    static String pick(Object o) { return "Object"; }
    static String pick(Number o) { return "Number"; }
    static String test(boolean flag) {
        return pick(flag ? get(() -> first(map(value(), x -> x), 1)) : null);
    }
    static String second(int i) {
        return pick(switch (i) { case 0 -> get(() -> first(map(value(), x -> x), 1)); default -> null; });
    }
    static String direct() {
        return pick(get(() -> first(map(value(), x -> x), 1)));
    }
}
"#;
    compare_diagnostics("selected-supplier", &[("Test.java", source)], &[]);
    compare_plain_callback_error("selected-supplier-plain", source);
}

#[test]
fn a_null_lambda_result_leaves_the_recursive_varargs_input_open() {
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <T> T fixed(T a, java.util.function.Function<String,T> f) { return a; }
    @SafeVarargs static <T> T tail(T a, java.util.function.Function<String,T>... fs) { return a; }
    static void pick(Comparable<?> t) {}
    static void pick(Object t) {}
    void test() {
        pick(fixed(value(), s -> 1));
        pick(tail(value(), s -> 1));
        pick(tail(value(), s -> 1, s -> 1));
        pick(tail(value(), s -> null));
    }
}
"#;
    compare_diagnostics("varargs-lambda-null", &[("Test.java", source)], &[]);
    compare_plain_callback_error("varargs-lambda-null-plain", source);
}

#[test]
fn failed_wildcard_selection_reports_each_nested_invocation_once() {
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <T> T series(T... ts) { return null; }
    static void pick(Comparable<?> t) {}
    static void pick(Object t) {}
    void test(boolean flag) {
        pick(series(flag ? value() : null, null));
        pick(series(flag ? value() : null, flag ? value() : null));
        pick(series(switch (flag ? 1 : 0) { case 0 -> value(); default -> null; }, null));
    }
}
"#;
    compare_diagnostics("nested-wildcard-branches", &[("Test.java", source)], &[]);
    compare_plain_callback_error("nested-wildcard-branches-plain", source);
}

#[test]
fn recursive_lambda_results_keep_the_enclosing_calls_bounds() {
    let source = r#"class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <A> A[] array(java.util.function.Function<String,A> f, A... xs) { return xs; }
    @SafeVarargs static <T> void take(T[]... xs) {}
    static <T> void pair(T[] a, T[] b) {}
    @SafeVarargs static <T> T pick(T[]... xs) { return null; }
    Integer targeted() { return pick(array(s -> value()), null); }
    void test() {
        take(array(s -> value()), null);
        pair(array(s -> value()), null);
        Object o = pick(array(s -> value()), null);
        var v = pick(array(s -> value()), null);
        take(array(s -> 1), null);
        take(array(s -> Test.<Integer>value()), null);
    }
}
"#;
    compare_diagnostics("recursive-array-result", &[("Test.java", source)], &[]);
    compare_plain_callback_error("recursive-array-result-plain", source);
}

#[test]
fn a_supplier_in_one_arm_preserves_the_other_arms_invocation_diagnostic() {
    let source = r#"import java.util.List;
import java.util.function.Supplier;
class Test {
    static <X extends CharSequence & Comparable<X>> X word() { return null; }
    @SafeVarargs static <A> A[] array(Supplier<A> f, A... xs) { return xs; }
    static <T> T[] pair(Supplier<T> s, T[] x, List<T> y) { return x; }
    static void check(Number[] xs) {}
    void test(boolean flag, List<Number> list) {
        check(flag ? array(() -> list.get(0)) : pair(() -> null, flag ? array(() -> word()) : null, list));
    }
}
"#;
    for (case, first) in [("null", "null"), ("get", "list.get(0)")] {
        let test = source.replace("pair(() -> null", &format!("pair(() -> {first}"));
        compare_diagnostics(&format!("supplier-arm-bounds-{case}"), &[("Test.java", &test)], &[]);
        compare_plain_callback_error(&format!("supplier-arm-bounds-plain-{case}"), &test);
    }
}

#[test]
fn array_conflict_keeps_independent_branch_errors_in_attribution_order() {
    let source = r#"import java.util.List;
import java.util.function.Supplier;
class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <A> A[] array(Supplier<A> f, A... xs) { return xs; }
    static <T> T[] lock(T[] x, List<T> list) { return x; }
    static <T> T[] pair(Supplier<T> f, T[] x, List<T> list) { return x; }
    void test(boolean flag, List<Number> list) {
        pair(() -> { missing(); return null; }, flag ? array(() -> value()) : null, list);
        pair(() -> missing(), flag ? array(() -> value()) : null, list);
        lock(missing ? array(() -> value()) : null, list);
        lock(1 ? array(() -> value()) : null, list);
        lock(flag ? array(() -> { missing(); return value(); }) : null, list);
    }
}
"#;
    compare_plain_callback_error("array-conflict-independent-errors", source);
}

#[test]
fn sibling_results_do_not_rescue_a_recursive_array_conflict() {
    let source = r#"import java.util.List;
import java.util.function.*;
class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <X extends Comparable<X>> X req(X x) { return x; }
    @SafeVarargs static <A> A[] array(Supplier<A> f, A... xs) { return xs; }
    static <T> T[] lock(Function<String,T> f, T[] x, List<T> list) { return x; }
    static <T> T[] get(Supplier<T> f, T[] x, List<T> list) { return x; }
    static <T> T[] pair(T t, T[] x, List<T> list) { return x; }
    void test(boolean flag, List<Number> list) {
        pair(1, flag ? array(() -> req(null)) : null, list);
        get(() -> value(), flag ? array(() -> value()) : null, list);
        lock(s -> s.length(), flag ? array(() -> value()) : null, list);
        get(() -> 1, flag ? array(() -> req(null)) : null, list);
    }
}
"#;
    compare_diagnostics("array-sibling-lambda", &[("Test.java", source)], &[]);
    compare_plain_callback_error("array-sibling-lambda-plain", source);
    // An unresolved sibling must not be obscured by the recovered list mismatch.
    let missing = source.replace("pair(1, flag ? array(() -> req(null))", "pair(missing, flag ? array(() -> value())");
    compare_plain_callback_error("array-sibling-unresolved", &missing);
}

#[test]
fn recursive_array_results_inherit_the_wildcard_upper_bound() {
    let source = r#"import java.util.List;
import java.util.function.Supplier;
class Test {
    static <X extends Comparable<X>> X req(X x) { return x; }
    @SafeVarargs static <A> A[] array(Supplier<A> f, A... xs) { return xs; }
    static <T> T[] hold(T[] x, List<? super T> list) { return x; }
    void test(boolean flag, List<Number> numbers, List<Runnable> tasks) {
        hold(flag ? array(() -> req(null)) : null, numbers);
        hold(flag ? array(() -> req(null)) : null, tasks);
        hold(flag ? array(() -> req(1)) : null, numbers);
    }
}
"#;
    compare_diagnostics("recursive-array-super", &[("Test.java", source)], &[]);
    compare_plain_callback_error("recursive-array-super-plain", source);
    let short = source.replace("flag", "b").replace("array(", "s(");
    compare_plain_callback_error("recursive-array-super-short", &short);
    let independent = source
        .replace("flag ? array(() -> req(null)) : null, numbers", "missing ? array(() -> req(null)) : null, numbers")
        .replace("flag ? array(() -> req(null)) : null, tasks", "1 ? array(() -> req(null)) : null, tasks")
        .replace("req(1)", "{ missing(); return req(null); }");
    compare_plain_callback_error("recursive-array-super-independent", &independent);
}

#[test]
fn object_list_does_not_mask_recursive_bounds_on_array_callbacks() {
    let source = r#"import java.util.List;
import java.util.function.Supplier;
class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <X extends Comparable<X>> X req(X x) { return x; }
    @SafeVarargs static <A> A[] array(Supplier<A> f, A... xs) { return xs; }
    @SafeVarargs static <A> A[] map(java.util.function.Function<String,A> f, A... xs) { return xs; }
    static <I> I id(I x) { return x; }
    static <I> List<I> box(I x) { return null; }
    static <J> J inner(J x) { return x; }
    static <T> T[] hold(T t, T[] x, List<T> list) { return x; }
    void test(boolean flag, List<Object> objects) {
        hold(1, flag ? array(() -> value()) : null, objects);
        hold(1, flag ? array(() -> req(null)) : null, objects);
        hold(1, flag ? map(s -> value()) : null, objects);
        hold(1, flag ? map(s -> req(null)) : null, objects);
        hold(1, flag ? map(s -> req(1)) : null, objects);
        hold(id(1), flag ? array(() -> value()) : null, objects);
        hold(id(1), flag ? array(() -> req(null)) : null, objects);
        hold(id(id(1)), flag ? array(() -> value()) : null, objects);
        hold(id(id(id(1))), flag ? array(() -> req(null)) : null, objects);
        hold(id(inner(1)), flag ? map(s -> req(null)) : null, objects);
        hold(id(inner(1)), flag ? map(s -> value()) : null, objects);
        hold(req(1), flag ? array(() -> req(null)) : null, objects);
        hold(req(1), flag ? map(s -> req(null)) : null, objects);
        hold(req(1), flag ? map(s -> value()) : null, objects);
        hold(id(value()), flag ? array(() -> 1) : null, objects);
        hold(id(value()), flag ? array(() -> value()) : null, objects);
        hold(id(1), flag ? map(s -> value()) : null, objects);
        hold(id(1), flag ? map(s -> req(null)) : null, objects);
        hold(id(1), flag ? map(s -> req(1)) : null, objects);
        hold(1, missing ? map(s -> value()) : null, objects);
        hold(1, flag ? map(s -> { missing(); return value(); }) : null, objects);
    }
}
"#;
    compare_diagnostics("object-list-array-callback", &[("Test.java", source)], &[]);
    compare_plain_callback_error("object-list-array-callback-plain", source);
    // A method returning List<I> does not forward I as the array element.
    let boxed = source.replace("hold(id(1), flag ? map", "hold(box(1), flag ? map");
    compare_diagnostics("object-list-boxed-sibling", &[("Test.java", &boxed)], &[]);
}

#[test]
fn invariant_array_target_conflicts_with_recursive_sibling() {
    let source = r#"import java.util.List;
import java.util.function.Supplier;
class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    static <I> I id(I x) { return x; }
    static <A> A[] make(Supplier<A> f) { return null; }
    static <A> A[] map(java.util.function.Function<String,A> f) { return null; }
    static <T> T[] hold(T t, T[] x, List<T> list) { return x; }
    static class Numbers<U> extends java.util.ArrayList<Number> {}
    static class Integers<U> extends java.util.ArrayList<Integer> {}
    double s;
    void test(boolean flag, List<Number> numbers, List<Integer> integers,
              Numbers<Integer> fixedNumbers, Integers<Number> fixedIntegers, List<Object> objects) {
        hold(value(), flag ? make(() -> 1) : null, numbers);
        hold(id(value()), flag ? make(() -> 1) : null, numbers);
        hold(id(value()), flag ? make(() -> 1) : null, integers);
        hold(id(value()), flag ? make(() -> 1) : null, fixedNumbers);
        hold(id(value()), flag ? make(() -> 1) : null, fixedIntegers);
        hold(value(), flag ? make(() -> 1) : null, objects);
        hold(value(), flag ? make(() -> "value") : null, objects);
        hold(value(), flag ? make(() -> null) : null, objects);
        hold(value(), flag ? map(s -> 1) : null, objects);
        hold(value(), flag ? map(s -> s) : null, objects);
        hold(value(), flag ? map(s -> null) : null, objects);
    }
}
"#;
    compare_diagnostics("recursive-sibling-array-target", &[("Test.java", source)], &[]);
    compare_plain_callback_error("recursive-sibling-array-target-plain", source);
}

#[test]
fn wildcard_siblings_preserve_callback_and_arity_errors() {
    let source = r#"import java.util.function.UnaryOperator;
class Test {
    static <X extends Number & Comparable<X>> X num() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static <A> String op(A a, UnaryOperator<? extends A> b) { return a.getClass().getName(); }
    @SafeVarargs static <A> void f(A a, A b, A c, java.util.List<? extends A> z, A... rest) {}
    void tooFew() { f(dep(1), new Runnable[0]); }
    static String test() { return op(dep(num()), p -> new Runnable[0]); }
}"#;
    let workspace = common::Workspace::new("wildcard-callback-input");
    std::fs::write(workspace.0.join("Test.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Test.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(errors.contains("compiler.misc.infer.arg.length.mismatch"), "{errors}");
        assert!(errors.contains("compiler.misc.incompatible.ret.type.in.lambda"), "{errors}");
    }
}

#[test]
fn concrete_inner_argument_still_constrains_a_covariant_array_factory() {
    let source = r#"class Invalid {
    static <X> X id(X x) { return x; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static class Box<T> {}
    static <T> Box<T> put(T a, T b) { return null; }
    Box<? extends Runnable[]> bad = put(dep(id(new Number[0])), new Runnable[0]);
}"#;
    let workspace = common::Workspace::new("constrained-covariant-factory");
    std::fs::write(workspace.0.join("Invalid.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Invalid.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(errors.contains("compiler.err.prob.found.req"), "{errors}");
    }
}

#[test]
fn parameterized_array_leaf_keeps_the_nested_supplier_constraints() {
    let source = r#"import java.util.function.Supplier;
class Invalid {
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A> A[] array(A... values) { return values; }
    @SafeVarargs static <A> A[] make(Supplier<A> supplier, A... values) { return values; }
    static class Box<A,B> {}
    static <T,U extends T> Box<U,T> child(U value, T other) { return null; }
    void test() {
        Box<Comparable<?>[][],?> box = child(make(() -> array(number())), null);
    }
}"#;
    let nested = source
        .replace("Comparable<?>", "java.util.List<java.util.List<Integer>>")
        .replace("array(number())", "array(java.util.List.of(number()))");
    for case in [source, nested.as_str()] {
        let workspace = common::Workspace::new("parameterized-array-supplier");
        std::fs::write(workspace.0.join("Invalid.java"), case).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Invalid.java"]).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("compiler.err."), "{output:?}");
        }
    }
}

#[test]
fn a_bounded_supplier_preserves_its_own_array_rank() {
    let source = r#"import java.util.Optional;
import java.util.function.Supplier;
class Invalid {
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A> A[] array(A... values) { return values; }
    @SafeVarargs static <A extends Number> A[][] make(Supplier<A[]> supplier, A[]... values) {
        return values;
    }
    void test() {
        Optional<Object[][]> box = Optional.of(make(() -> array(number())));
    }
}"#;
    let workspace = common::Workspace::new("bounded-supplier-array-rank");
    std::fs::write(workspace.0.join("Invalid.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Invalid.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn recursive_bounds_still_constrain_the_array_sibling() {
    let source = r#"class Invalid {
    static class Box<T> {}
    static <A> Box<A> pair(A a, A b) { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    @SafeVarargs static <A extends Comparable<? super A>> A[] items(A first, A... rest) { return rest; }
    static <X extends Runnable & Comparable<X>> X task() { return null; }
    static <X extends Number & Comparable<X>> X number() { return null; }
    void test() {
        Box<? extends Runnable[]> box = pair(dep(number()), items(task()));
    }
}"#;
    let intersection = source
        .replace("A extends Comparable", "A extends Number & Comparable")
        .replace("extends Runnable[]", "extends Number[]")
        .replace("items(task())", "items(number())");
    for case in [source, intersection.as_str()] {
        let workspace = common::Workspace::new("recursive-interface-sibling");
        std::fs::write(workspace.0.join("Invalid.java"), case).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Invalid.java"]).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}

#[test]
fn discarded_calls_check_operator_results_against_fresh_array_inputs() {
    let source = r#"import java.util.function.UnaryOperator;
class Invalid {
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    static <A> void op(A a, UnaryOperator<? extends A> step) {}
    void test() { op(dep(number()), p -> new Runnable[0]); }
}"#;
    for variance in ["? extends A", "? super A", "A"] {
        let case = source.replace("? extends A", variance);
        let workspace = common::Workspace::new("discarded-array-operator");
        std::fs::write(workspace.0.join("Invalid.java"), case).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Invalid.java"]).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(errors.contains("compiler.misc.incompatible.ret.type.in.lambda"), "{errors}");
        }
    }
}

#[test]
fn a_dependent_varargs_result_cannot_reify_a_primitive_array() {
    let source = r#"class Invalid {
    static <X extends Integer> X integer() { return null; }
    @SafeVarargs static <K,V extends K> V[] dep(K key, V... values) { return values; }
    void test() { int[] values = dep(integer()); }
}"#;
    let workspace = common::Workspace::new("primitive-varargs-component");
    std::fs::write(workspace.0.join("Invalid.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Invalid.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[test]
fn inherited_component_bounds_do_not_hide_recursive_array_argument_failures() {
    let source = r#"import java.util.Arrays;
class Test {
    static <X extends Comparable<X>> X value() { return null; }
    @SafeVarargs static <A extends Number> A[] numbers(A a, A... xs) { return xs; }
    static <U> U[] id(U[] array) { return array; }
    Number[] direct = numbers(value());
    Number[] nested = id(numbers(value()));
    Number[] copied = Arrays.asList(numbers(value())).toArray(numbers(value()));
}"#;
    let w = common::Workspace::new("recursive-array-argument");
    std::fs::write(w.0.join("Test.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Test.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("Test.java:7:") && errors.contains("Test.java:8:"), "{errors}");
        assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds").count(), 2, "{errors}");
        assert!(errors.contains("2 errors"), "{errors}");
    }
}

#[test]
fn wildcard_formal_checks_the_lifted_recursive_intersection() {
    let source = r#"class Bounds {
    interface F<T> {}
    interface Sub<T> extends F<T> {}
    interface G<T> {}
    static <X extends Number & F<X>> X value() { return null; }
    static <X extends F<X> & Sub<X>> X sub() { return null; }
    static <X extends Number & F<Y> & G<X>, Y> X other() { return null; }
    static <A extends F<?>> A scalar(A a) { return a; }
    @SafeVarargs static <A extends F<?>> A[] array(A a, A... rest) { return rest; }
    static <X extends Number & Comparable<X>> X number() { return null; }
    @SafeVarargs static <A extends Comparable<?>> A[] numbers(A a, A... rest) { return rest; }
    F<?> first = scalar(value());
    Object second = array(value());
    F<?>[] third = array(value(), null, null);
    Object validSub = scalar(sub());
    Object validOther = scalar(other());
    Integer[] validTarget = numbers(number());
    Comparable<?>[] validSibling = numbers(number(), 1);
}"#;
    let errors = compare_diagnostics("wildcard-lifted-bound", &[("Bounds.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds").count(), 3);
}

#[test]
fn nested_varargs_cannot_add_an_array_dimension_for_an_interface_bound() {
    let source = r#"class Rank {
    static <X extends CharSequence> X text() { return null; }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }
    static Object[][] test() { return array(array(text())); }
}"#;
    let w = common::Workspace::new("nested-array-rank");
    std::fs::write(w.0.join("Rank.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let out = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Rank.java"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        let errors = String::from_utf8(out.stderr).unwrap();
        assert!(errors.contains("Rank.java:4:44: compiler.err.prob.found.req"), "{errors}");
    }
}

#[test]
fn inherited_interface_constraints_apply_to_array_siblings() {
    let source = r#"import java.util.Date;
class Test {
    static <X extends Date> X value() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] choose(T[] a, T[] b, T[] c) { return a; }
    Object result() {
        return choose(array(value()), new Integer[0], new String[0]);
    }
}"#;
    let errors = compare_diagnostics("array-sibling-supertype", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds"), "{errors}");
    compare_plain_callback_error("array-sibling-supertype-plain", source);

    let allowed = r#"package demo;
class Main {
    static <X extends Number> X value() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] choose(T[] a, T[] b, T[] c) { return a; }
    public static void main(String[] args) {
        Object result = choose(array(value()), new Integer[0], new String[0]);
        System.out.println(result.getClass().getName());
    }
}"#;
    assert_eq!(compare_program("array-sibling-compatible", allowed), b"[Ljava.io.Serializable;\n");
}

#[test]
fn array_factory_uses_sibling_component_after_applicability() {
    let source = r#"import java.util.Date;
class Test {
    static <X extends Date> X value() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] choose(T[] a, T[] b, T[] c) { return a; }
    Object result() {
        return choose(array(value()), new Integer[0], new Number[0]);
    }
}"#;
    let errors = compare_diagnostics("array-sibling-class", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds"), "{errors}");
    compare_plain_callback_error("array-sibling-class-plain", source);

    let allowed = r#"package demo;
import java.io.File;
import java.nio.file.Path;
import java.util.Date;
class Main {
    static <X extends Date> X date() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] choose(T[] a, T[] b, T[] c) { return a; }
    public static void main(String[] args) {
        Object first = choose(array(date()), new File[0], new String[0]);
        Object second = choose(array(date()), new Path[0], new File[0]);
        Object third = choose(array(date()), new Date[0], new java.sql.Date[0]);
        ((Object[]) first)[0] = "text";
        ((Object[]) second)[0] = 1;
        ((Object[]) third)[0] = new Date();
        for (Object row : new Object[] {first, second, third}) {
            System.out.println(row.getClass().getName());
        }
    }
}"#;
    assert_eq!(compare_program("array-sibling-target", allowed),
        b"[Ljava.io.Serializable;\n[Ljava.lang.Comparable;\n[Ljava.util.Date;\n");
}

#[test]
fn array_factory_uses_both_branch_bounds_in_either_order() {
    let source = r#"import java.util.Date;
class Test {
    static <X extends Date> X date() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] choose(T[] a, T[] b) { return a; }
    public static void main(String[] args) {
        Object first = choose(array(date()), args.length == 0 ? new Integer[0] : new String[0]);
        System.out.println(first.getClass().getName());
    }
}"#;
    let errors = compare_diagnostics("array-branch-conflict", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds"), "{errors}");

    let allowed = r#"package demo;
import java.util.Date;
import java.io.File;
class Main {
    static <X extends Date> X date() { return null; }
    @SafeVarargs static <T> T[] array(T... values) { return values; }
    static <T> T[] choose(T[] a, T[] b) { return a; }
    static <T> T[] last(T[] a, T[] b) { return b; }
    public static void main(String[] args) {
        Object first = choose(array(date()), args.length == 0 ? new File[0] : new String[0]);
        Object second = last(args.length == 0 ? new File[0] : new String[0], array(date()));
        Object third = choose(array(date()), switch (args.length) {
            case 0 -> new File[0];
            default -> new String[0];
        });
        for (Object result : new Object[] {first, second, third}) {
            ((Object[]) result)[0] = "text";
            System.out.println(result.getClass().getName());
        }
    }
}"#;
    assert_eq!(compare_program("array-branch-target", allowed),
        b"[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n[Ljava.io.Serializable;\n");
}

#[test]
fn callback_parent_still_constrains_incompatible_results() {
    let source = r#"import java.util.function.Function;
class Test {
    static <T, U extends T, V extends U> V apply(T t, U u, Function<? super V, ? extends U> fn) {
        return null;
    }
    CharSequence bad = apply(1, null, x -> "text");
}"#;
    let errors = compare_diagnostics("callback-parent-conflict", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types: java.lang.String, java.lang.Integer"), "{errors}");
}

#[test]
fn implicit_lambda_parameter_checks_inferred_intersection_bounds() {
    let source = r#"import java.util.List;
import java.util.function.Function;
class Test {
    static <T, U extends T, V extends U> V apply(T t, Function<V, U> fn) { return null; }
    static <Y extends Number> CharSequence test(Y y) { return apply(y, x -> x); }
}"#;
    let list = source.replace("apply(y,", "apply(List.of(\"text\"),");
    for (name, program, key) in [
        ("variable", source, "compiler.err.type.var.may.not.be.followed.by.other.bounds"),
        ("defaults", list.as_str(), "compiler.misc.incompatible.abstract.default"),
    ] {
        let w = common::Workspace::new(&format!("lambda-intersection-{name}"));
        std::fs::write(w.0.join("Test.java"), program).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "Test.java"]).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains(key), "{output:?}");
            assert!(!w.0.join("Test.class").exists());
        }
    }
}

#[test]
fn deferred_callback_preserves_conflicting_parameterized_upper_bounds() {
    let source = r#"import java.util.function.*;
class Test {
    static <T, U extends T, V extends U> V bridge(T t, U u, Function<? super V, ? extends U> fn) {
        return null;
    }
    static Supplier<? extends Number> valid(Supplier<Integer> y) {
        return bridge(y, null, x -> x);
    }
    static Supplier<Number> invalid(Supplier<Integer> y) {
        return bridge(y, null, x -> x);
    }
}"#;
    let errors = compare_diagnostics("callback-parameterized-bounds", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.incompatible.upper.bounds: V, java.util.function.Supplier<java.lang.Number>"), "{errors}");
}

#[test]
fn inherited_wildcard_target_checks_the_declaration_order_of_dependent_bounds() {
    let source = r#"import java.util.*;
import java.util.function.Function;
class Both {
    static <T extends Collection<?>, V extends T> V simple(T t) { return null; }
    static <T extends Collection<?>, U extends T, V extends U> V chain(T t) { return null; }
    static <T, U extends T, V extends U> V apply(T t, Function<V, U> f) { return null; }
    static <T extends Collection<?>, V extends U, U extends T> V reordered(T t) { return null; }
    static List<? super Number> ordered(ArrayList<Integer> y) { return reordered(y); }
    static Collection<? super Number> valid(List<Integer> y) { return simple(y); }
    static Collection<? super Number> invalid(List<Integer> y) { return chain(y); }
    static List<? super Number> callback(ArrayList<Integer> y) { return apply(y, x -> x); }
}"#;
    let errors = compare_diagnostics("inherited-wildcard-target", &[("Both.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.upper.bounds: V").count(), 2, "{errors}");
}

#[test]
fn a_standalone_lambda_parameter_does_not_forward_the_return_capture() {
    let source = r#"import java.util.List;
import java.util.function.BiFunction;
class Invalid {
    record Box<T>(T value) {}
    static <E> Box<E> bind(List<E> l, E e) { return new Box<>(e); }
    static <E> void each(List<E> l, BiFunction<List<E>, E, Box<E>> f) {}
    static void test(List<? extends Number> l) {
        each(l, (ls, e) -> bind(ls, e));
    }
}"#;
    let errors = compare_diagnostics("standalone-return-capture", &[("Invalid.java", source)], &[]);
    assert!(errors.contains("compiler.err.cant.apply.symbol"), "{errors}");
}

#[test]
fn incompatible_branch_equalities_cannot_recover_a_varargs_overload() {
    let source = r#"class Check {
    record Box<T>(T value) {}
    static <A,T> Box<T> ov(Box<A> a, T... rest) { return null; }
    static Box<String> ov(String a, String... rest) { return null; }
    static Object implicit(boolean flag, Box<Integer> n, Box<String> s) {
        return ov(flag ? n : s);
    }
    static Object explicit(boolean flag, Box<Integer> n, Box<String> s) {
        return ov(flag ? n : s, new Integer[]{1});
    }
    static Object cases(int i, Box<Integer> n, Box<String> s) {
        return ov(switch (i) { case 0 -> n; default -> s; });
    }
}"#;
    let errors = compare_diagnostics("varargs-branch-equality", &[("Check.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.cant.apply.symbols").count(), 3);
    assert!(errors.contains("compiler.misc.incompatible.eq.bounds"));
}

#[test]
fn varargs_branch_conflicts_use_the_pattern_binding_instead_of_a_field() {
    let source = r#"class Pattern {
    record Box<T>(T x) {}
    record Rec(Box<String> val) {}
    static Box<Integer> val = new Box<>(1);
    static <A,T> int ov(Box<A> a, T... rest) { return 1; }
    static int ov(String a, String... rest) { return 2; }
    static int test(Object o, Box<Integer> n) {
        return ov(o instanceof Rec(var val) ? val : n)
            + ov(switch (o) { case Rec(var val) -> val; default -> n; });
    }
}"#;
    let errors = compare_diagnostics("shadowed-varargs-branch", &[("Pattern.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.cant.apply.symbols").count(), 2);
    let valid = source.replace("Rec(Box<String>", "Rec(Box<Integer>")
        .replace("static Box<Integer> val = new Box<>(1)", "static Box<String> val = null");
    let notes = compare_diagnostics("valid-varargs-branch", &[("Pattern.java", &valid)], &[]);
    assert!(!notes.contains("compiler.err."), "{notes}");
}

#[test]
fn mapper_with_a_sibling_argument_must_still_check_the_shared_result() {
    let source = r#"import java.util.List;
import java.util.function.Function;
class Mapper<A> {
    static <T> T id(T t) { return t; }
    static <X extends List<X>> X list() { return null; }
    static void pick(Object a) {}
    static void pick(CharSequence a) {}
    <R> List<R> map(R a, Function<A, R> f) { return null; }
    static void test(boolean flag) {
        CharSequence a = "x";
        Mapper<CharSequence> b = new Mapper<>();
        pick(flag ? b.map(id(a), x -> flag ? list() : x).get(0) : null);
    }
}"#;
    let workspace = common::Workspace::new("mapper-shared-result");
    std::fs::write(workspace.0.join("Mapper.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["-XDrawDiagnostics", "Mapper.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert!(diagnostic.contains("CharSequence"), "{diagnostic}");
    }
}

#[test]
fn recursive_bound_on_the_mapper_still_constrains_its_lambda() {
    let source = r#"import java.util.List;
import java.util.function.Function;
class Mapper<A> {
    static <X extends List<X>> X list() { return null; }
    static void pick(Object a) {}
    static void pick(String a) {}
    <R extends Comparable<? super R>> List<R> map(Function<A, R> f) { return null; }
    static void test(boolean flag) {
        Mapper<String> b = new Mapper<>();
        pick(flag ? b.map(x -> flag ? list() : x).get(0) : null);
    }
}"#;
    let workspace = common::Workspace::new("mapper-bounded-result");
    std::fs::write(workspace.0.join("Mapper.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["-XDrawDiagnostics", "Mapper.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert!(diagnostic.contains("compiler.err.prob.found.req"), "{diagnostic}");
    }
}

#[test]
fn array_bounds_are_resolved_before_the_target_only_if_their_join_is_parameterized() {
    let source = r#"import java.util.*;
class Main {
    static <T> T first(T a, T b) { return a; }
    static void m(Integer[] i, Float[] f, List<Integer>[] a, List<String>[] b, ArrayList<Integer>[] c, LinkedList<String>[] d) {
        String s = first(i, f);
        String t = first(a, b);
        String u = first(c, d);
        Comparable<Integer>[] v = first(i, f);
    }
}"#;
    let errors = compare_diagnostics("array-bounds-target", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.incompatible.bounds").count(), 3, "{errors}");
    assert_eq!(errors.matches("compiler.misc.inferred.do.not.conform.to.upper.bounds").count(), 1, "{errors}");
}

#[test]
fn primitive_targets_reject_boxed_results_that_do_not_widen() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A> A result(Function<String, List<A>> f) { return null; }
    static <A, B> B chain(Function<String, List<A>> f, Function<A, B> g) { return null; }
    static void m(List<Integer> li, List<Long> ll, List<String> ls, Optional<Integer> oi) {
        int a = result(k -> ll);
        char b = result(k -> li);
        long c = result(k -> ls);
        // The second callback waits for A, so B has no boxed bound yet.
        long d = chain(k -> li, x -> x);
        int e = oi.orElseGet(() -> 1L);
    }
}"#;
    let errors = compare_diagnostics("primitive-callback-errors", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err").count(), 5, "{errors}");
}

#[test]
fn an_ambiguous_callback_result_gives_no_bounds_error() {
    let source = r#"import java.util.*;
import java.util.function.*;
class T {
    static <T> List<T> ov(Function<String, List<T>> s) { return null; }
    static <T> List<T> ov(ToIntFunction<String> s) { return null; }
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return null; }
    static <A, B extends A> B pick(A a, Function<String, List<B>> f) { return null; }
    static <T> T id(T t) { return t; }
    void m(List<Integer> li, boolean b) {
        Number p = pick(max(v -> ov(w -> Arrays.asList(1, 2))), v -> li);
        Number q = max(v -> id(ov(w -> li)));
        Number r = max(v -> b ? ov(w -> li) : null);
    }
}"#;
    let errors = compare_diagnostics("ambiguous-callback-result", &[("T.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.ref.ambiguous").count(), 3, "{errors}");
    assert_eq!(errors.matches("compiler.err").count(), 3, "{errors}");
}

#[test]
fn targets_that_fresh_variables_do_not_reach_are_rejected() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static class Box<T> {}
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return null; }
    static <Z> List<? extends Z> wild(String s) { return null; }
    static void m() {
        Box<Integer> a = max(Main::wild);
    }
}"#;
    let errors = compare_diagnostics("fresh-recursive-argument-errors", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err").count(), 1, "{errors}");
}

#[test]
fn diamonds_reject_a_nested_recursive_bound_below_another_generic_call() {
    let workspace = common::Workspace::new("diamond-recursive-argument-errors");
    std::fs::write(workspace.0.join("Main.java"), r#"import java.util.*;
import java.util.function.*;
class Main {
    interface Self<T> {}
    static final class Fin {}
    static class One<T> { One(T t) {} }
    static <X extends Self<X>> X self(Function<String, List<? extends X>> f) { return null; }
    static <T> T id(T t) { return t; }
    static void m() {
        new One<>(id(self(k -> List.of())));
        One<Fin> a = new One<>(id(self(k -> List.of())));
        One<?> b = new One<>(id(self(k -> new ArrayList<>())));
    }
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["-XDrawDiagnostics", "Main.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let errors = String::from_utf8(output.stderr).unwrap();
        let reason = "compiler.misc.incompatible.upper.bounds";
        assert_eq!(errors.matches("compiler.err.cant.apply.diamond.1").count(), 3, "{errors}");
        assert_eq!(errors.matches(reason).count(), 3, "{errors}");
    }
}

#[test]
fn nested_calls_in_callbacks_keep_the_bounds_of_their_results() {
    // ravac reports the first two, which javac calls inconvertible, with their bounds.
    const REQUIRED: &str = "compiler.err.prob.found.req: (compiler.misc.";
    for (name, statement, expected) in [
        // The raw callback result erases the nested call.
        ("erased", "List<String> s = elements(k -> set(x -> raw, y -> null));", "13:34: "),
        ("erased-map", "List<? extends String> s = keys(k -> map((String x) -> raw, y -> 1));", "13:40: "),
        // The target joins before the nested callback gives B its bound.
        ("primitive", "double d = result((String x) -> each(li, y -> 1));", "13:26: compiler.err.prob.found.req: \
(compiler.misc.incompatible.bounds: B, (compiler.misc.upper.bounds: java.lang.Double,A,java.lang.Object), \
(compiler.misc.lower.bounds: java.lang.Integer))"),
        // A captured argument does not fit the fixed one.
        ("captured", "List<String> s = copy(k -> source(() -> new Object(), y -> raw), \"\");", "13:30: compiler.err.prob.found.req: \
(compiler.misc.incompatible.bounds: A, (compiler.misc.eq.bounds: java.lang.String), \
(compiler.misc.lower.bounds: java.lang.Object,java.lang.String))"),
    ] {
        let source = format!(
            r#"import java.util.*;
import java.util.function.*;
class Main {{
    static <A> Set<? extends A> set(Function<? super String, ? extends List<? extends A>> f, Function<A, Collection> g) {{ return null; }}
    static <A, B> Map<? extends A, B> map(Function<? super String, ? extends List<? extends A>> f, Function<? super A, ? extends B> g) {{ return null; }}
    static <A> A elements(IntFunction<? extends Set<? extends A>> f) {{ return null; }}
    static <A> A keys(IntFunction<Map<? extends A, ?>> f) {{ return null; }}
    static <A> A result(Function<String, A> f) {{ return null; }}
    static <A, B> B each(List<A> l, Function<A, B> f) {{ return null; }}
    static <A> List<? extends A> source(Supplier<? extends A> f, Function<A, List> g) {{ return null; }}
    static <A> List<A> copy(IntFunction<? extends List<? extends A>> f, A a) {{ return null; }}
    static void m(List raw, List<Integer> li) {{
        {statement}
    }}
}}"#
        );
        let workspace = common::Workspace::new(&format!("nested-callback-{name}"));
        std::fs::write(workspace.0.join("Main.java"), source).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Main.java"]).output().unwrap();
            let errors = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1), "{name}");
            let error = errors.lines().find_map(|l| l.strip_prefix("Main.java:")?.strip_prefix(expected));
            assert!(error.is_some_and(|rest| if expected.len() > 8 { rest.is_empty() } else { rest.starts_with(REQUIRED) }), "{errors}");
        }
    }
}

#[test]
fn null_arms_do_not_change_what_a_capture_fits() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <T> T first(T a, T b) { return a; }
    static <T> T id(T t) { return t; }
    static void set(Set<String> s) {}
    static void m(boolean b, List<?> lw, List<?> other) {
        List<List<String>> x = Arrays.asList(b ? lw : null);
        set(id(b ? lw : null));
        lw.add(first(b ? other.get(0) : null, null));
    }
}"#;
    let errors = compare_diagnostics("null-arm-capture-errors", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err").count(), 3, "{errors}");
}

#[test]
fn the_wildcard_of_an_array_element_bounds_a_diamond() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static class Out<O> { class Dep<A extends O> { A a; } }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static void m(Out<?>[] r) {
        run(() -> r[0].new Dep<>()).foo();
    }
}"#;
    let errors = compare_diagnostics("array-element-diamond-errors", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err").count(), 1, "{errors}");
}

#[test]
fn branch_captures_do_not_fit_an_object_list() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <T> T id(T t) { return t; }
    static <T> T first(T a, T b) { return a; }
    static void m(boolean b, List<? extends Number> ln) {
        List<Object> x = id(first(null, b ? new ArrayList<>() : ln));
        id(first(b ? new ArrayList<>() : ln, null)).foo();
    }
}"#;
    let errors = compare_diagnostics("nested-branch-capture-errors", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err").count(), 2, "{errors}");
}

#[test]
fn wildcards_above_object_do_not_fit_other_arguments() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A, B> Map<? super A, B> map(Function<String, A> f, Function<? super A, ? extends B> g) { return null; }
    static <B> B run(IntFunction<B> f) { return null; }
    static void m() {
        Map<String, Object> a = map((String k) -> new Object(), h -> null);
    }
}"#;
    let errors = compare_diagnostics("super-object-capture-errors", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err").count(), 1, "{errors}");
}

#[test]
fn nested_calls_are_applicable_apart_from_the_enclosing_call() {
    compare_diagnostics(
        "nested-applicability",
        &[("Bad.java", r#"import java.util.function.*;
class Bad {
    static <A> A id(A a) { return a; }
    static <X extends Comparable<? super X>> X least(Object x) { return null; }
    static <T, U extends T> U both(T t, Supplier<? extends U> f, Consumer<? super U> g) { return f.get(); }
    static String text(String o) { return o; }
    String direct() { return text(both(null, () -> least(1), (Object x) -> {})); }
    String nested() { return text(id(both(null, () -> least(1), (Object x) -> {}))); }
    String valid() { return text(id(both(null, () -> least(1), (String x) -> {}))); }
}"#)],
        &[],
    );
}

#[test]
fn a_capture_alone_stays_the_instantiation() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> list(Function<String, A> f, Function<? super A, ? extends Collection<? extends A>> g) { return null; }
    static void m(List<? super Integer> l, List<Object> lo) {
        list(k -> l.get(0), m -> lo);
    }
}"#;
    let errors = compare_diagnostics("capture-lower-bound-alone", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err").count(), 1, "{errors}");
}

#[test]
fn a_wildcard_over_an_inference_variable_does_not_fit_a_type_argument() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> one(A a) { return null; }
    static <A> List<? super A> get(Supplier<A> a) { return null; }
    static void m(List<? super Object> l, Object o) {
        List<Object> a = l;
        List<Object> b = one(o);
        List<Object> c = get(() -> o);
        List<? super Object> d = one(o);
    }
}"#;
    let errors = compare_diagnostics("wildcard-result-argument", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.misc.infer.no.conforming.instance.exists").count(), 2, "{errors}");
}

#[test]
fn nested_calls_with_a_known_target_are_captured_again() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A, B> Map<? super A, B> map(Function<String, List<A>> f, Function<A, B> g) { return null; }
    static <A> A after(Supplier<A> s, Function<A, ? extends A> f) { return null; }
    static <A> A with(Supplier<A> s, Function<String, ? extends A> f) { return null; }
    static void m(Map<Object, Object> m) {
        var a = with(() -> m, k -> map(j -> List.of("a"), y -> null));
        var b = after(() -> m, k -> map(j -> List.of("a"), y -> null));
    }
}"#;
    let workspace = common::Workspace::new("nested-known-target");
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Main.java"]).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        // Only the variables that the messages name differ.
        let expected = "Main.java:9:22: compiler.err.prob.found.req: (compiler.misc.infer.no.conforming.assignment.exists: A,";
        let target = ", java.util.Map<java.lang.Object,java.lang.Object>)))\n1 error\n";
        assert!(errors.starts_with(expected) && errors.ends_with(target), "{errors}");
        assert!(errors.contains("(compiler.misc.incompatible.ret.type.in.lambda: (compiler.misc.inconvertible.types: java.util.Map<"), "{errors}");
    }
}

#[test]
fn an_unchecked_callback_erases_the_array_of_a_nested_call() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A> A[] array(Supplier<List<A>> f) { return null; }
    static <T> List<T> wrap(Supplier<T> s) { return null; }
    static <T> T id(T t) { return t; }
    static List raw() { return null; }
    static void m(List<String> l) {
        List<String[]> a = id(wrap(() -> array(() -> l)));
        List<Object[]> b = id(wrap(() -> array(() -> raw())));
        List<String[]> c = id(wrap(() -> array(() -> raw())));
        List<List<String>> d = List.of(array(Main::raw));
    }
}"#;
    let errors = compare_diagnostics("unchecked-nested-array", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.").count(), 2, "{errors}");
}

#[test]
fn nested_callbacks_are_checked_without_a_target() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <T> T id(T t) { return t; }
    static <A> List<? super A> both(Supplier<A> f, Function<A, A> g) { return null; }
    static <A> A below(List<? super A> l) { return null; }
    static <A> A returned(Supplier<List<? super A>> s) { return null; }
    static void m() {
        var a = below(both(() -> 1, k -> 2));
        id(returned(() -> both(() -> 1, k -> 2)));
        var b = below(both(() -> 1, k -> ""));
        var c = id(below(both(() -> 1, k -> "")));
        var d = returned(() -> both(() -> 1, k -> ""));
        id(id(returned(() -> both(() -> 1, k -> ""))));
    }
}"#;
    let workspace = common::Workspace::new("nested-callback-untargeted");
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler.current_dir(&workspace.0).args(["-XDrawDiagnostics", "Main.java"]).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        let lines: Vec<_> = errors.lines().filter_map(|l| l.strip_prefix("Main.java:")?.split(':').next()).collect();
        assert_eq!(lines, ["11", "12", "13", "14"], "{errors}");
    }
}

#[test]
fn a_capture_above_object_does_not_fit_a_parameter_of_object() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Main {
    static <A> List<? super A> of(A a) { return null; }
    static <A> List<? super A> erased(Supplier<? extends Iterable<? super A>> f) { return null; }
    static void plain(List<Object> l) {}
    static void wild(List<? super Object> l) {}
    static void m(List raw, Object v, Optional<List<Object>> o) {
        wild(of(v));
        plain(erased(() -> raw));
        o.orElseGet(() -> erased(() -> raw));
        plain(of(v));
        o.orElse(of(v));
    }
}"#;
    let errors = compare_diagnostics("capture-above-object", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.").count(), 2, "{errors}");
}

#[test]
fn ambiguous_nested_calls_are_not_solved_with_the_outermost_call() {
    let source = r#"import java.util.*;
import java.util.concurrent.*;
import java.util.function.*;
import java.util.stream.*;
class Main {
    static <A, B> B conv(A a, Function<A, B> f) { return f.apply(a); }
    static <R> R read(Function<String, R> f) { return null; }
    static int read(ToIntFunction<String> f) { return 0; }
    Object a(ExecutorService es, List<String> l) {
        return l.stream().collect(Collectors.mapping(p -> es.submit(ArrayList::new), Collectors.toList()));
    }
    Object b(ExecutorService es) { return conv(es.submit(ArrayList::new), x -> List.of(x)); }
    Object c() { return conv(read(x -> x.length()), x -> List.of(x)); }
    Object d() { return conv(read((String x) -> x.length()), x -> List.of(x)); }
}"#;
    let errors = compare_diagnostics("ambiguous-nested-call", &[("Main.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.ref.ambiguous").count(), 3, "{errors}");
}

/// Each level solved every call in its body again, so this depth took minutes.
#[test]
fn errors_in_nested_lambdas_are_solved_once_per_scope() {
    for (name, inner, result) in [("member", "s.missing()", "z.hashCode()"), ("list", "missing()", "List.of(q)")] {
        let call = (0..9).fold(inner.to_owned(), |call, i| {
            let result = result.replace('z', &format!("z{i}")).replace("(q)", &format!("(q{i})"));
            format!("run(() -> {{ var q{i} = {call}; return conv(q{i}, z{i} -> {result}); }})")
        });
        let source = format!(
            r#"import java.util.*;
import java.util.function.*;
class Main {{
    static <T> T run(Supplier<T> s) {{ return s.get(); }}
    static <A, B> B conv(A a, Function<A, B> f) {{ return f.apply(a); }}
    static void m(String s) {{ Object x = {call}; }}
}}"#
        );
        let errors = compare_diagnostics(&format!("deep-lambda-{name}"), &[("Main.java", &source)], &[]);
        assert!(errors.contains("compiler.err.cant.resolve.location.args"), "{errors}");
    }
}

#[test]
fn an_outermost_diamond_reports_the_variables_of_its_arguments() {
    let diagnostics = compare_diagnostics(
        "outermost-diamond-bounds",
        &[("T.java", r#"import java.util.*;
class T {
    static class Many<T> { @SafeVarargs Many(T... ts) { } }
    static <T> T id(T t) { return t; }
    static <T> T run(java.util.function.Supplier<T> s) { return s.get(); }
    void m() {
        List<String> a = new ArrayList<>(List.of(1));
        Map<String, Integer> b = new HashMap<>(Map.of("a", "b"));
        List<String> c = new ArrayList<>(new HashSet<>(List.of(1)));
        List<String> d = id(new ArrayList<>(List.of(1)));
        Many<Map<List<Object>, Object>> e = new Many<>(new HashMap<>(Map.of(Set.of(1), 2)));
        String f = new ArrayList<>(run(() -> id(List.of(1))));
        String g = new ArrayList<>(new HashSet<>(new HashSet<>(List.of(1))));
    }
}"#)],
        &[],
    );
    for (position, class, variable, equal, lower) in [
        ("7:39", "java.util.ArrayList", "E", "java.lang.String", "E,java.lang.Integer"),
        ("8:45", "java.util.HashMap", "V", "java.lang.Integer", "V,java.lang.String"),
        ("9:39", "java.util.ArrayList", "E", "java.lang.String", "E,java.lang.Integer"),
        ("11:53", "T.Many", "K", "java.util.List<java.lang.Object>", "K,java.util.Set<E>"),
    ] {
        let error = format!(
            "T.java:{position}: compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1: \
             (compiler.misc.diamond: {class}), (compiler.misc.incompatible.bounds: {variable}, \
             (compiler.misc.eq.bounds: {equal}), (compiler.misc.lower.bounds: {lower})))\n"
        );
        assert!(diagnostics.contains(&error), "{error}{diagnostics}");
    }
}

/// javac solves a failing capture again at its bound, and the bound fills its place in the message.
/// It stops at the first capture that fails at its bound too.
#[test]
fn a_capture_failing_at_its_bound_shows_the_bound() {
    let source = r#"import java.util.*;
public class X {
    void m(List<Integer> l) { Set<List<Number>> s = Collections.singleton(ext(l)); }
    static <T> List<? extends T> ext(List<T> l) { return l; }
}"#;
    let errors = compare_diagnostics("capture-bound-message", &[("X.java", source)], &[]);
    assert_eq!(
        errors,
        "X.java:3:74: compiler.err.prob.found.req: (compiler.misc.incompatible.bounds: T, (compiler.misc.eq.bounds: java.util.List<java.lang.Number>), (compiler.misc.lower.bounds: java.util.List<java.lang.Integer>))\n1 error\n"
    );
    let source = r#"import java.util.*;
class X {
    static <T> List<? extends T> ext(List<T> l) { return l; }
    static <T> List<? extends T> exv(T t) { return null; }
    static <T> List<? super T> sup(List<T> l) { return null; }
    static <T> List<? super T> suv(T t) { return null; }
    static <T> Optional<? extends T> oe(T t) { return null; }
    static <T> List<T> two(T a, T b) { return null; }
    static <T> T pick(T a, T b) { return a; }
    static <T> T id(T t) { return t; }
    static void a(List<List<? extends Number>> x) {}
    List<Object> c(List<Integer> l) { return id(ext(l)); }
    Optional<? extends List<Integer>> d(List<Integer> l, Object o) { return oe(pick(ext(l), exv(o))); }
    void e(String s) {
        a(two(exv(s), suv(s)));
    }
}"#;
    let errors = compare_diagnostics("capture-bound-order", &[("X.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.").count(), 3, "{errors}");
}

/// javac gives a captured result no bounds from a parameter without inference variables, and
/// checks the argument against it only when the enclosing call has been inferred.
#[test]
fn a_captured_argument_takes_no_bounds_from_a_fixed_parameter() {
    let members = r#"
    static <T> Optional<? extends T> oe(T t) { return null; }
    static <T> Optional<? extends T> none() { return null; }
    static <T> List<? extends T> num(T t) { return null; }
    static <T> List<? super T> of(T t) { return null; }
    static <Q> Q take(Optional<? extends List<Number>> x, Q q) { return q; }
    static <Q> void any(Optional<? extends Number> x, Q q) {}
    static <Q> void wide(Optional<? extends List<? extends Number>> x, Q q) {}
    static <Q> void sink(List<? super Number> x, Q q) {}
    static <Q> void low(List<? super Integer> x, Q q) {}
    static void plain(Optional<? extends List<Number>> x) {}
"#;
    let invalid = format!(
        r#"import java.util.*;
import java.util.function.*;
class X {{{members}
    void m(Integer i, Number n) {{
        take(oe(new ArrayList<>()), i);
        take(oe(List.of(i)), i);
        take(oe(num(n)), i);
        any(none(), i);
        Number r = take(oe(List.of(i)), i);
        sink(of(i), i);
    }}
}}"#
    );
    let errors = compare_diagnostics("capture-fixed-parameter", &[("X.java", &invalid)], &[]);
    assert_eq!(errors.matches("compiler.misc.infer.no.conforming.assignment.exists").count(), 6, "{errors}");
    let valid = format!(
        r#"import java.util.*;
import java.util.function.*;
class X {{{members}
    void m(Integer i, Number n, List<Number> l, List<? super Integer> u) {{
        take(oe(l), i);
        take(Optional.of(new ArrayList<>()), i);
        any(oe(i), i);
        wide(oe(num(n)), i);
        low(of(i), i);
        low(u, i);
        plain(oe(num(n)));
        plain(oe(new ArrayList<>()));
    }}
}}"#
    );
    assert_eq!(compare_diagnostics("capture-fixed-parameter-valid", &[("X.java", &valid)], &[]), "");
}

#[test]
fn a_failed_diamond_keeps_the_duplicates_in_an_implicit_lambda_of_its_argument() {
    compare_diagnostics(
        "diamond-lambda-duplicates",
        &[("T.java", r#"import java.util.*;
class T {
    static class Num<N extends Number> { Num(Collection<? extends N> c) { } }
    static <T extends Number> void num(Collection<? extends T> c) { }
    void a() { Object v = new Num<>(List.of("a").stream().filter(v -> true).toList()); }
    void b() { Object v = new Num<>(List.of("a").stream().filter(s -> { int v = 1; return true; }).toList()); }
    void c(Object o) { Object v = new Num<>(List.of("a").stream().filter(s -> o instanceof String v).toList()); }
    void d() { Object v = new Num<>(List.of("a").stream().filter(v -> { return x; }).toList()); }
    void e() { String v = ""; num(List.of("a").stream().filter(v -> true).toList()); }
    void f() { Object v = new Num<>(List.of(1).stream().filter(v -> true).toList()); }
}"#)],
        &[],
    );
}

#[test]
fn a_target_with_the_wrong_number_of_type_arguments_rejects_no_call() {
    compare_diagnostics(
        "erroneous-call-target",
        &[("T.java", r#"import java.util.*;
class T {
    static int n;
    Map.Entry<Integer> a() { return Arrays.asList(n); }
    Map.Entry<Integer> b() { return Set.of(1); }
    Map.Entry<Integer, String, Long> c() { return Collections.emptyList(); }
    void d() { Map.Entry<Integer> x = Arrays.asList(n); }
    List<String> e() { return Arrays.asList(n); }
}"#)],
        &[],
    );
}

#[test]
fn a_failed_argument_leaves_the_wildcard_result_of_its_call_unchecked_before_javac_25() {
    compare_diagnostics(
        "failed-argument-wildcard-result",
        &[("T.java", r#"import java.util.*;
class T {
    static <T> List<? super T> suv(T t) { return null; }
    static <T extends Comparable<T>> List<? extends T> cmp(List<? extends T> t) { return null; }
    static <T> List<?> any(T t) { return null; }
    List<List<? extends Number>> a(List<Number> ln) { return suv(cmp(ln)); }
    List<Object> b(List<?> lw) { return suv(any(cmp(lw))); }
    List<Object> d(Object o) { return suv(o); }
}"#)],
        &[],
    );
}

#[test]
fn fresh_variables_of_inner_class_lubs_stay_below_their_lower_bounds() {
    let errors = compare_diagnostics(
        "fresh-inner-lub",
        &[("T.java", r#"import java.util.*;
import java.util.function.*;
class T {
    static class Out<O> { class In<A> { } class Plain { } }
    static <T> T id(T t) { return t; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    @SafeVarargs static <T> T first(T... t) { return t[0]; }
    static <T> T pick(T a, T b) { return a; }
    void m(Out<Integer>.In<String> x, Out<String>.In<String> y, Out<Integer>.Plain p, Out<String>.Plain q,
            Map.Entry<String, Out<Object>.In<String>> e, Map.Entry<String, Out<String>.In<String>> f) {
        boolean a = first(id(y), x) == y;
        Object b = first(x, run(() -> y));
        first(e, run(() -> f)).toString();
        pick(id(q), p).toString();
        Object ok1 = first(x, y);
        Object ok2 = pick(p, q);
        Object ok3 = first(id(x), id(y));
    }
}"#)],
        &[],
    );
    assert!(errors.contains("5 errors"), "{errors}");
}

/// javac shows the uninstantiated result of a nested call with a stuck callback.
fn without_arguments(output: &str) -> String {
    output
        .lines()
        .map(|line| match (line.find("Box<T>, "), line.find(", kindname.class")) {
            (Some(start), Some(end)) => format!("{}{}", &line[..start + 8], &line[end..]),
            _ => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn fresh_recursive_results_conflict_with_their_equality_bounds() {
    let errors = common::compare_diagnostics_by(
        "fresh-recursive-eq",
        &[("Fresh.java", r#"import java.util.function.*;
class Fresh {
    static class Box<A> { }
    static <A extends Comparable<A>> Box<A> mk() { return null; }
    static <A extends Comparable<A>> Box<A> sup(Supplier<A> s) { return null; }
    static <A extends Comparable<A>> Box<A> fun(Function<String, A> f) { return null; }
    static <T> T un(Box<T> b) { return null; }
    void m() {
        un(mk()).hashCode();
        un(sup(String::new)).hashCode();
        un(fun(k -> k)).hashCode();
        un(sup(() -> "s")).hashCode();
        un(fun((String k) -> k)).hashCode();
    }
}"#)],
        &[],
        without_arguments,
    );
    assert!(errors.contains("3 errors"), "{errors}");
}
