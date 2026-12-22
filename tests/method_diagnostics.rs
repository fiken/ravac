mod common;

use common::{Workspace, compare_diagnostics, jdk, ravac};
use std::fs;

#[test]
fn rejected_generic_methods_show_the_receiver_type_arguments() {
    compare_diagnostics(
        "generic-method-receiver-formals",
        &[(
            "C.java",
            r#"import java.util.List;
            class C<X> {
                <Z> void call(X x, Z z) {}
                <Z> void check(C<List<Z>> receiver, Z value, List<Z> valid, List<String> invalid) {
                    receiver.call(valid, value);
                    receiver.call(invalid, value);
                }
            }
            class D extends C<String> {
                void check() { call(1, this); }
            }"#,
        )],
        &[],
    );
}

const CALLS: &str = r#"class Calls {
    void one(String s) {}
    void two(int i) {}
    void two(int i, int j) {}
    void three(int i) {}
    void three(String s) {}

    void m(boolean b, Integer x) {
        one(1);
        two("");
        three(1.0);
        new Calls().one(1L);
        one(b ? 1 : 2);
        one(b ? "" : x);
        one(b ? x
                : "");
        one(b ? 1 : null);
    }
}
"#;

const POSITIONS: &str = r#"class Positions {
    static class D { String f; }
    void n(int i) {}
    <T> void n(T a, T b) {}
    void m(Runnable r) {}
    void m2(int a, String b) {}
    void s(String s) {}
    Positions(String s) {}
    Positions(int i) { this("a", 1); }
    Positions() { this(1L); }
    void t(boolean b, int a, D d, boolean c) {
        n("a");
        m(() -> 1);
        m2(1, (2));
        s(b ? a + 1 : "x");
        s(b ? "x" : d.f.length());
        s(b ? (c ? "" : a) : "y");
    }
}
class Sub extends Positions {
    Sub(int x) { super(x == 1 ? "" : 2L); }
}
"#;

#[test]
fn compact_method_diagnostics_point_at_the_argument() {
    compare_diagnostics(
        "compact_calls",
        &[("Calls.java", CALLS), ("Positions.java", POSITIONS)],
        &["-Xdiags:compact"],
    );
}

#[test]
fn raw_method_diagnostics_are_verbose_by_default() {
    for flags in [&[][..], &["-Xdiags:verbose"]] {
        compare_diagnostics("verbose_calls", &[("Calls.java", CALLS)], flags);
    }
}

#[test]
fn compact_constructor_diagnostics_point_at_the_argument() {
    compare_diagnostics(
        "compact_constructors",
        &[(
            "New.java",
            "class New {\n    New(String s) {}\n    New(int a, int b) {}\n    Object o = new New(1);\n}\n",
        )],
        &["-Xdiags:compact"],
    );
}

#[test]
fn instance_calls_from_static_context_use_the_selected_overload() {
    compare_diagnostics(
        "static_overload",
        &[(
            "Calls.java",
            r#"class Calls {
    void m(int... n) {}
    static void m(String s) {}
    void m(int a, int b) {}
    void take(String... s) {}
    String value() { return ""; }
    static <T> T id(T value) { return value; }
    static void test() {
        m("ok");
        m(1);
        Calls.m(1, 2);
        take(unknown);
        take(missing());
        take(id(missing()));
        Calls.take(unknown);
        take(value(), (String)unknown, value());
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn constructor_lambda_uses_captured_enclosing_instance() {
    common::compare_program(
        "static_context_enclosing_lambda",
        r#"package demo;
import java.util.function.IntSupplier;
public class Main {
    int value(int... args) { return 23; }
    class Base { Base(IntSupplier s) { System.out.println(s.getAsInt()); } }
    class Child extends Base { Child() { super(() -> value()); } }
    public static void main(String[] args) { new Main().new Child(); }
}"#,
    );
}

#[test]
fn anonymous_initializers_throw_into_the_creating_context() {
    compare_diagnostics(
        "anonymous-initializer-exceptions",
        &[(
            "C.java",
            r#"import java.io.*;
class C {
    void k() {
        new Object() { { if (true) throw new IOException(); } };
    }
    void l() {
        try {
            new Object() { { if (true) throw new IOException(); } };
        } catch (FileNotFoundException e) {}
    }
    void m() {
        try {
            new Object() { int x = 1; };
        } catch (IOException e) {}
    }
    void n() throws IOException {
        new Object() { { if (true) throw new IOException(); } };
    }
    static class A { A() throws IOException {} }
    static void f() throws IOException {}
    void o() {
        new A() { { f(); } };
    }
    void p() {
        try {
            new Object() { { f(); f(); } };
        } catch (FileNotFoundException e) {}
    }
    void q() throws IOException {
        new Object() { { new Object() { { f(); } }; } };
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn diagnostic_type_names_disambiguate_each_error_separately() {
    let sources = [
        (
            "p/A.java",
            "package p; public class A { public static class Item {} }",
        ),
        (
            "q/A.java",
            "package q; public class A { public static class Item {} }",
        ),
        (
            "Use.java",
            r#"class Use {
    void one(p.A.Item p) {}
    void list(java.util.List<p.A.Item> p) {}
    void test(q.A.Item q, java.util.List<q.A.Item> qs) {
        one(q);
        one(1);
        list(qs);
        missing(q, new p.A.Item());
        p.A.Item[] items = new q.A.Item[0];
        java.util.List<String> names = 1;
    }
}"#,
        ),
    ];
    for options in [
        "simpleNames",
        "-simpleNames",
        "simpleNames,-simpleNames",
        "-simpleNames,simpleNames",
    ] {
        compare_diagnostics(
            "diagnostic_names",
            &sources,
            &[&format!("--diags=formatterOptions={options}")],
        );
    }
}

#[test]
fn diagnostic_names_follow_the_displayed_candidates_and_bounds() {
    let source = r#"package p;
import java.util.List;
class C {
    class Foo { class Inner {} }
    class Bar { class Inner {} }
    void nested(Foo.Inner item) {}
    void nestedCaller(Bar.Inner item) { nested(item); }
    void select(java.util.Date first) {}
    void select(java.sql.Date other, int extra) {}
    void ambiguous(java.util.Date value) {}
    void ambiguous(java.time.LocalDate value) {}
    <T> T pick(T first, T other) { return first; }
    <T> void take(List<T> first, List<T> second) {}
    void run(java.sql.Date a, java.util.Date b, List<? extends C> any) {
        select("");
        ambiguous(null);
        Integer result = pick(a, b);
        take(any, any);
    }
}"#;
    for mode in ["-Xdiags:verbose", "-Xdiags:compact"] {
        compare_diagnostics(
            "diagnostic_candidates",
            &[("C.java", source)],
            &[mode, "--diags=formatterOptions=simpleNames"],
        );
    }
}

#[test]
fn binary_methods_can_differ_only_in_return_type() {
    let library = common::Workspace::new("binary-method-results");
    let source = library.0.join("Methods.java");
    std::fs::write(
        &source,
        r#"package lib;
public class Methods {
    public Number number() { return 1; }
    public String string() { return ""; }
    private Object hidden(int x) { return null; }
    public String number(int x) { return ""; }
    public interface Defaults {
        default Object object() { return null; }
        default String string() { return ""; }
    }
    public interface Parent<T> { T read(); }
    public static class Child implements Parent<String> { public String read() { return ""; } }
}"#,
    )
    .unwrap();
    common::success(common::jdk("javac").arg("-d").arg(&library.0).arg(source));
    let rename = |file: &str, from: &[u8], to: &[u8]| {
        let path = library.0.join(file);
        let mut bytes = std::fs::read(&path).unwrap();
        let offset = bytes.windows(from.len()).position(|s| s == from).unwrap();
        bytes[offset..offset + from.len()].copy_from_slice(to);
        std::fs::write(path, bytes).unwrap();
    };
    rename("lib/Methods.class", b"string", b"number");
    rename("lib/Methods.class", b"hidden", b"number");
    rename("lib/Methods$Defaults.class", b"string", b"object");

    let flags = ["-cp", library.0.to_str().unwrap()];
    let diagnostics = compare_diagnostics(
        "binary-method-call",
        &[(
            "Use.java",
            r#"import lib.Methods;
import java.util.function.Supplier;
class Use extends Methods {
    interface Marker {}
    <T extends Methods & Marker> void bound(T t) {
        t.number();
        Runnable r = t::number;
    }
    void test(Methods m) {
        m.number();
        number();
        Supplier<Number> ref = m::number;
    }
}"#,
        )],
        &flags,
    );
    assert_eq!(diagnostics.matches("ref.ambiguous").count(), 5);
    let diagnostics = compare_diagnostics(
        "binary-method-default-conflict",
        &[(
            "Use.java",
            "import lib.Methods; class Use { interface Marker {} <T extends Methods.Defaults & Marker> void test(T value) {} }",
        )],
        &flags,
    );
    assert!(diagnostics.contains("incompatible.unrelated.defaults"));
    let diagnostics = compare_diagnostics(
        "binary-method-bridge",
        &[(
            "Use.java",
            r#"import lib.Methods;
class Use {
    String test(Methods m, Methods.Child child) {
        String value = child.read();
        return m.number(1) + value;
    }
}"#,
        )],
        &flags,
    );
    assert!(diagnostics.is_empty());
}

#[test]
fn captures_keep_their_identity_across_invocation_diagnostics() {
    let source = r#"import java.util.List;
class Box<T> {
    void put(List<T> x, List<T> y) {}
    void any(Object x, List<T> y) {}
    <U> void same(List<U> x, List<U> y) {}
    <U> void same(List<U> x) {}
    void test(Box<?> box, List<?> x, List<?> y) {
        x.addAll(y);
        box.put(x, y);
        box.any(x, y);
        x.set(0, y.get(0));
        same(x, x);
    }
}"#;
    for flags in [
        &[][..],
        &["-Xdiags:compact"],
        &["--diags=formatterOptions=where"],
    ] {
        compare_diagnostics(
            "invocation-capture-identity",
            &[("Box.java", source)],
            flags,
        );
    }
}

#[test]
fn rich_diagnostics_scope_type_variables_and_captures_per_error() {
    let source = r#"import java.util.List;
class Scope<T extends String> {
    void classBound(T t) {}
    <T extends Number> void inside(T t) { classBound(t); }
    <U> void same(List<U> a, List<U> b) {}
    void captures(List<? super Number> values) { same(values, values); }
    <U> U choose(U a, U b) { return a; }
    static class A {} static class B {}
    void bounds() { A a = choose(new A(), new B()); }
}
class Owner<X> {
    static class Box<X> { void put(X x, int i) {} }
    <X> void bad(Box<X> b, X x) { b.put(x, x); }
    <M extends X> Owner(M m) {}
    void constructor(String s) { new Owner<X>(s); }
}
"#;
    for options in [
        "where",
        "disambiguateTvars",
        "where,disambiguateTvars,simpleNames",
        "where,-where,disambiguateTvars,-disambiguateTvars",
    ] {
        compare_diagnostics(
            "rich-invocation-diagnostics",
            &[("Scope.java", source)],
            &[&format!("--diags=formatterOptions={options}")],
        );
    }
}

#[test]
fn protected_methods_follow_the_qualifying_type() {
    let base = (
        "p/Base.java",
        "package p; public class Base { protected String pick(String s) { return s; }
            public Object pick(Object s) { return s; }
            protected void only() {} protected static void stat() {}
            protected void many(String... args) {} }",
    );
    let result = compare_diagnostics(
        "protected-call-qualifier",
        &[
            base,
            (
                "q/Sub.java",
                r#"package q;
class Sub extends p.Base {
    interface Tag {}
    <T extends Sub & Tag> String allowed(T t) { t.only(); return t.pick(""); }
    <T extends p.Base & Tag> Object overload(T t) { return t.pick(""); }
    String inherited() { return super.pick(""); }
    class Inner { void run(Sub s) { s.only(); p.Base.stat(); } }
    <T extends p.Base & Tag> void invalid(T t) { t.only(); }
    String wrongOverload(p.Base b) { return b.pick(""); }
    Runnable hiddenVarargs(p.Base b) { return b::many; }
    <T extends p.Base & Tag> void wrongArity() { java.util.function.Consumer<p.Base> r = T::only; }
}"#,
            ),
        ],
        &[],
    );
    assert!(result.contains("compiler.err.report.access"));
    assert!(result.contains("inconvertible.types"));
}

#[test]
fn explicit_type_arguments_explain_each_rejected_overload() {
    compare_diagnostics(
        "explicit-method-arguments",
        &[(
            "C.java",
            r#"import java.util.function.*;
class C<X extends Number> {
    static <T> void m() {}
    static <T> void m(T t) {}
    static <T extends Number> void g(T t) {}
    static void g(Integer i) {}
    static <A extends Number & Comparable<A>> void h() {}
    <T extends X> void instance(T t) {}
    void test() {
        C.<String,String>m();
        C.<String>g("");
        C.<String>g(true ? "a" : "b");
        C.<Object>h();
        Consumer<Integer> bad = C::<String,String>m;
        BiConsumer<C,Integer> ok = C::<String,String>instance;
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn explicit_method_arguments_explain_plain_diagnostics() {
    let workspace = common::Workspace::new("plain-explicit-method-arguments");
    let file = workspace.0.join("C.java");
    std::fs::write(&file, "import java.util.function.Function; class C { Object f = Function.<String,String>identity(); }").unwrap();
    let result = common::ravac().arg(&file).output().unwrap();
    assert!(!result.status.success());
    let message = String::from_utf8(result.stderr).unwrap();
    assert!(
        message.contains(
            "method identity in interface Function<T,R> cannot be applied to given types;"
        ),
        "{message}"
    );
    assert!(
        message.contains("wrong number of type arguments; required 1"),
        "{message}"
    );
}

#[test]
fn block_returns_are_checked_against_the_selected_lambda_target() {
    let source = r#"class Calls {
    interface Text { String get(int n); }
    interface Value { Object get(int n); }
    interface Small { byte get(int n); }
    static void choose(Text t) {}
    static void choose(Value v) {}
    static void only(Text t) {}
    static void small(Small s, String text) {}
    static <T> T make() { return null; }
    void check(boolean condition) {
        choose(n -> { return (Object) null; });
        only(n -> { if (condition) return make(); return n; });
        only(n -> { return condition ? "" : n; });
        small((int n) -> { return 1; }, 2);
    }
}"#;
    let diagnostics = compare_diagnostics("selected-block-return", &[("Calls.java", source)], &[]);
    assert!(diagnostics.contains("5 errors"));
}

#[test]
fn rejected_invocations_report_deferred_arguments_after_overload_resolution() {
    let source = r#"class Hidden {
    private static Object value() { return null; }
    private static void empty() {}
}
class Calls {
    static void pair(String a, String b) {}
    static void accept(Object a, Object b) {}
    static <T> String convert(java.util.List<T> list) { return ""; }
    static void one(String a) {}
    void test() {
        pair(Hidden.value(), Hidden.value());
        pair(Hidden.value(), Hidden.<String>value());
        pair(Hidden.<String>value(), Hidden.value());
        pair(1, Hidden.empty());
        pair(convert(1), 2);
        pair(1, convert(2));
        pair(Calls.<String>convert(1), Hidden.<String>empty());
        pair((Object)convert(1), "");
        accept(Hidden.value(), Hidden.value());
        one((Hidden.<String>value()));
        one((Object)Hidden.value());
    }
}"#;
    for flags in [&[][..], &["-Xdiags:compact"]] {
        compare_diagnostics(
            "deferred-inapplicable-call",
            &[("Calls.java", source)],
            flags,
        );
    }
}

#[test]
fn nested_inference_reports_the_failing_call_and_independent_lambda_errors() {
    let source = r#"import java.util.List;
import java.util.function.*;
class Test {
    <A> void take(List<A> x, Supplier<String> s) {}
    void fixed(List<String> x) {}
    <B,C> C get(C x, Function<B,C> f) {return x;}
    void run() {
        take(get("x", t -> { class L { void bad() { missing(); } } return "x"; }), () -> unknown);
        fixed(get("x", t -> "x"));
    }
}"#;
    for options in [vec![], vec!["-Xdiags:compact"]] {
        compare_diagnostics("nested-applicability", &[("Test.java", source)], &options);
    }
}

#[test]
fn compact_nested_inference_errors_point_at_the_enclosing_call() {
    let source = r#"import java.util.*;
import java.util.function.*;
class Test {
    void fixed(List<String> x) {}
    static <T> List<T> one(T t) { return null; }
    static <T extends Number> List<T> num() { return null; }
    <B,C> C get(C x, Function<B,C> f) {return x;}
    void run() {
        fixed(one(1));
        fixed(num());
        fixed(get("x", t -> "x"));
        fixed(get(1, t -> 1));
    }
}"#;
    compare_diagnostics(
        "compact-nested-inference",
        &[("Test.java", source)],
        &["-Xdiags:compact"],
    );
}

#[test]
fn branching_call_reports_errors_in_its_arguments() {
    compare_diagnostics(
        "branching-call-arguments",
        &[(
            "C.java",
            r#"class C {
                int get() { return 1; }
                void f(Object... args) {}
                void check(boolean b) {
                    f(missing(), b ? get() : null);
                    f(missing(), b ? get()++ : null);
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn grouped_and_conditional_functional_arguments_report_the_call() {
    let source = r#"import java.util.function.IntSupplier;
class C {
    static int number() { return 1; }
    static void count(int n) {}
    static void take(IntSupplier supplier) {}
    static void both(int n, Object value) {}
    static void overloaded(IntSupplier a, Object b) {}
    static void overloaded(Object a, IntSupplier b) {}
    static void object(Object value) {}
    void test(boolean b, Object value) {
        object((C::number) ? value : value);
        count(((C::number)));
        count(b ? () -> 1 : 2);
        count(b ? 1 : b ? C::number : 2);
        count(switch ((C::number)) { default -> 0; });
        take(b ? C::number : () -> 2);
        count(switch (1) { case 0 -> C::typo; default -> missing; });
        count(switch (1) { case 0 -> C::number; default -> missing; });
        count(switch (1) { case 0 -> 0; default -> C::number; });
        object(b ? C::number : (b ? missing : C::number));
        both(b ? C::number : missingA, b ? C::number : missingB);
        overloaded(b ? C::number : missingA, b ? C::number : missingB);
    }
}"#;
    for flags in [&[][..], &["-Xdiags:compact"]] {
        compare_diagnostics(
            "conditional-functional-arguments",
            &[("C.java", source)],
            flags,
        );
    }
}

#[test]
fn blank_final_writes_inside_constructor_lambdas() {
    compare_diagnostics(
        "lambda-blank-final",
        &[(
            "C.java",
            r#"class C {
            final int field;
            C() {
                Runnable first = () -> this.field++;
                Runnable second = () -> { Runnable nested = () -> field = 2; };
                Runnable abrupt = () -> { if (true) return; this.field = 5; };
                Runnable loop = () -> { if (false) for (int i = 0; i < 2; i++) field++; };
                field = 1;
                Runnable third = () -> field += 3;
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn inapplicable_reference_arity_keeps_the_declared_sam_inputs() {
    let source = r#"class C {
    interface One<X> { void call(X x); }
    interface Two<X> { void call(X x, String s); }
    static <T> T pick(One<T> f) { return null; }
    static <T> T pick(Two<T> f) { return null; }
    static <T> T target(T f) { return null; }
    void two(C other, String name) {}
    static <N extends Number> void generic(N first, String second, boolean third) {}
    void test() {
        C rejected = pick(C::two);
        C explicit = C.<C>pick(C::two);
        Runnable inferred = target(C::<Integer>generic);
    }
}"#;
    compare_diagnostics("reference-arity-before-target", &[("C.java", source)], &[]);
}

#[test]
fn invalid_conditional_arms_allow_later_lambda_flow_checks() {
    let source = r#"import java.util.List;
        class Broken {
            interface F { Object get(); }
            void run(boolean flag, Object input) {
                long n = flag ? (List<String>) input : () -> 1;
                n = 0;
                Runnable action = () -> System.out.println(n);
                F nested = () -> flag ? () -> 1 : () -> 2;
            }
        }"#;
    for flags in [
        vec![],
        vec!["-XDshould-stop.at=FLOW"],
        vec!["-XDshould-stop.at=FLOW", "-Xlint:unchecked"],
    ] {
        compare_diagnostics(
            "conditional-lambda-recovery",
            &[("Broken.java", source)],
            &flags,
        );
    }
}

#[test]
fn a_missing_constructor_type_preserves_lambda_and_argument_errors() {
    let source = r#"class Test {
    interface F { int apply(int x); }
    static void take(Object value) {}
    void run() {
        Object bad = x -> { new Missing(x); return 1; };
        take(x -> { new Missing(x); return 1; });
        F valid = x -> new Missing<>(x);
        int cast = (int) new Missing();
        new Missing(unknown());
        int later = "wrong";
    }
}"#;
    let errors = compare_diagnostics("missing-constructor-type", &[("Test.java", source)], &[]);
    assert!(errors.contains("compiler.misc.not.a.functional.intf: java.lang.Object"));
}

#[test]
fn rejected_invocations_display_poly_arguments_without_a_target() {
    let source = r#"import java.util.*;
class Test {
    static <X> void take(String key, List<String> values) {}
    static void many(int n) {}
    static void many(int n, int m, int k) {}
    static <E> List<E> list() { return null; }
    static class Outer<X> { class Inner<Y> {} }
    static void member(String s, Outer<String>.Inner<Integer> i) {}
    void test() {
        take(1, new ArrayList<>());
        take(1, new ArrayList<>() {});
        take(1, list());
        take(1, new ArrayList<>(List.of("value")));
        many(x -> x,
		(java.util.List::size));
        many(
            (true ? String::new : String::new),
		String[]::new);
        Outer<String> outer = new Outer<>();
        member(1, outer.new Inner<>());
    }
}"#;
    let errors = compare_diagnostics("standalone-argument-display", &[("Test.java", source)], &[]);
    assert!(errors.contains("java.util.ArrayList<java.lang.Object>"));
}

#[test]
fn resource_close_lookup_reports_missing_implementations_during_flow() {
    let source = r#"class Resource implements AutoCloseable {
    static class Wrong implements AutoCloseable { public long close() { return 0; } }
    static class Over implements AutoCloseable { public void close(int x) {} }
    static class Parent { public void close(Integer... xs) throws java.io.IOException {} }
    static class Both extends Parent implements AutoCloseable { public void close(String... xs) {} }
    void run(Resource r, Wrong w, Over o, Both b) {
        r.close();
        try (Resource first = r; Resource second = r) {}
        try (w) {}
        try (o) {}
        try (b) {}
    }
}"#;
    for flags in [&[][..], &["--should-stop=at=FLOW"][..]] {
        compare_diagnostics(
            "missing-resource-close",
            &[("Resource.java", source)],
            flags,
        );
    }
}

#[test]
fn record_accessors_and_canonical_constructors_are_checked_like_javac() {
    let cases = [
        "record A(int a) { int a() { return a; } }",
        "record B(int b) { public long b() { return b; } }",
        "record C(int c) { public int c() throws Exception { return c; } }",
        "record D(int d) { public <T> int d() { return d; } }",
        "record E(int e) { public static int e() { return 0; } }",
        "public record F(int f) { F { } }",
        "record G(int g) { private G(int g) { this.g = g; } }",
        "record H(int h) { H(int h) { this(); } H() { this(0); } }",
        "record I(int i) { I { super(); } }",
        "record J(int j) { <T> J(int j) { this.j = j; } }",
        "record K<T>(int k, K<T> next) { K(int k, K next) { this.k = k; this.next = null; } }",
        "record L(int... l) { L(int[] l) { this.l = l; } }",
        "record M(int m) { M(int n) { this.m = n; } }",
        "record N(int n) { N(int n) throws Exception { this.n = n; } }",
        "record O(Integer o) { O { this.o = 0; return; } }",
        "class P { protected record Q(int q) { Q { } } private record R(int r) { public R { } } }",
    ];
    for (i, case) in cases.iter().enumerate() {
        compare_diagnostics(&format!("record-members-{i}"), &[("X.java", case)], &[]);
    }
    compare_diagnostics(
        "record-compact-throws",
        &[("X.java", "record R() { public R throws Exception { } }")],
        &[],
    );
}

#[test]
fn recursive_constructor_invocations_are_reported_at_the_closing_call() {
    compare_diagnostics(
        "recursive-constructors",
        &[(
            "X.java",
            r#"class X {
    X(String s) { this(1, 2); }
    X(int a, int b) { this("x"); }
    X(long l) { this(l); }
    X() { this(""); }
}
record R() { R(int i) { this(i); } }
"#,
        )],
        &[],
    );
}

#[test]
fn recursive_constructor_invocations_keep_all_plain_positions() {
    let w = Workspace::new("plain-recursive-constructors");
    fs::write(w.0.join("X.java"), r#"class X {
    X() { super(); }
    X(int i) { this("s"); }
    X(boolean b) { this(b); }
    X(String s) { this(1); }
    void f() { missing(); }
}"#).unwrap();
    let check = |mut compiler: std::process::Command| {
        let result = compiler.current_dir(&w.0).arg("X.java").output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        String::from_utf8(result.stderr).unwrap()
    };
    assert_eq!(check(ravac()), check(jdk("javac")));
}

#[test]
fn enum_methods_clash_with_the_generated_values_and_value_of() {
    compare_diagnostics(
        "enum-generated-methods",
        &[(
            "X.java",
            r#"public enum X {
    A;
    void values() {}
    void values() {}
    private int valueOf(String s) { return 0; }
    void foo() { int i = valueOf(""); }
}
"#,
        )],
        &[],
    );
}

#[test]
fn for_each_requires_an_array_or_iterable() {
    compare_diagnostics(
        "for-each-not-applicable",
        &[(
            "F.java",
            r#"import java.util.*;
class F {
    static void foo() {}
    void m(Object obj, int i, Map<String,String> map) {
        for (var v : foo()) { }
        for (Object x : obj) { }
        for (int x : i) { }
        for (String s : map) { s.length(); }
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn generic_methods_and_other_arities_follow_javacs_overriding() {
    compare_diagnostics(
        "override-generic-and-arity",
        &[(
            "X.java",
            r#"interface I { <T> void foo(T... p); }
abstract class A implements I { public void foo(Object[] p) {} }
public class X extends A {
  void m(A a, BB b, CC c, M2<Integer> m) {
    a.foo("hello", "world");
    b.test(new N());
    c.test(new N());
    m.id(Integer.valueOf(111));
  }
}
class AA<T> { void test(T t) {} }
class BB extends AA<N> { <U> void test(N n) {} }
class CC extends AA<N> { @Override void test(N n) {} }
class N {}
class C2<T extends Number> { public void id(T t) {} }
class M2<TT> extends C2<Integer> { public <ZZ> void id(Integer i) {} }"#,
        )],
        &[],
    );
}

#[test]
fn initializers_for_non_array_types_are_reported_during_attribution() {
    compare_diagnostics(
        "illegal-array-initializer",
        &[(
            "X.java",
            r#"import java.util.List;
public class X {
	int i = {};
	List<String> l = { "a" };
	int[] a = { 1, { 2 } };
	void foo() {
		X x = { 10, zork() };
		String s = { { 1, { zork2() } }, bar() };
	}
	enum E { A; E() { super(); } }
}"#,
        )],
        &[],
    );
}

#[test]
fn enum_constructors_cannot_call_super() {
    compare_diagnostics(
        "enum-constructor-super",
        &[(
            "X.java",
            r#"public enum X {
	;
	X() {
		super();
	}
	X(int i) { this(); }
	void f() { enum L { A; L() { super(); } } }
}"#,
        )],
        &[],
    );
}

#[test]
fn void_conditions_and_assertion_details_are_reported() {
    compare_diagnostics(
        "void-conditions",
        &[(
            "Y.java",
            r#"public class Y {
	void v() {}
	void m(boolean f) {
		assert v();
		assert f : v();
		if (v()) {}
		while (v()) {}
		for (; v(); ) {}
		boolean b = f && v();
		int i = v() ? 1 : 2;
	}
}"#,
        )],
        &[],
    );
}

#[test]
fn explicit_constructor_calls_report_exceptions_at_the_parenthesis() {
    compare_diagnostics(
        "explicit-constructor-throws",
        &[(
            "Z.java",
            r#"import java.util.*;
            public class Z {
                Z() throws Exception {}
                <T extends Throwable> Z(T t) throws T {}
                <U extends List<?>, T extends Throwable> Z(List<U> lu, T t) throws T {}
                Z(int i) { this(); }
                Z(long i) { this(new Exception()); }
                <U extends List<?>, T extends Throwable> Z(List<U> lu, T t, int i) {
                    this((List) lu, t);
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn raw_allocations_list_erased_inaccessible_constructors() {
    compare_diagnostics(
        "raw-inaccessible-constructors",
        &[
            (
                "p/A.java",
                r#"package p;
                public class A<P> {
                    protected A(P p) {}
                    public A(P p, int i) {}
                }"#,
            ),
            (
                "X.java",
                r#"import p.A;
                public class X {
                    void m() {
                        A a = new A((A) null);
                        A b = new A((A) null, 1);
                        A c = new A("s");
                    }
                }"#,
            ),
        ],
        &[],
    );
}

#[test]
fn blank_final_writes_on_dead_and_abrupt_paths() {
    let errors = compare_diagnostics(
        "blank-final-abrupt-flow",
        &[(
            "Flow.java",
            r#"class Flow {
    void dead() {
        final int i;
        try { if (false) { i = 0; throw new Exception(); } } catch (Exception e) { i = 1; }
    }
    void normal() {
        final int i;
        try { if (false) i = 0; } catch (Exception e) { i = 1; }
    }
    void loop() {
        final int i;
        while (true) { if (true) break; else i = 0; }
        i = 1;
    }
    void cleanup(boolean repeat) {
        final int i;
        do { try { break; } finally { i = 0; } } while (repeat);
    }
    void update() {
        for (final int i; (i = 1) > 0; i = i + 1) break;
    }
}"#,
        )],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.").count(), 4);
}

#[test]
fn abrupt_cleanup_writes_reach_only_the_enclosing_loop_test() {
    let errors = compare_diagnostics(
        "blank-final-abrupt-cleanup",
        &[(
            "Cleanup.java",
            r#"class Cleanup {
    void label(boolean c) {
        final int i;
        do { l: { try { break l; } finally { i = 0; } } return; } while (c);
    }
    void switched(boolean c) {
        final int i;
        do {
            switch (1) { default: try { break; } finally { i = 0; } }
            throw new RuntimeException();
        } while (c);
    }
    void abruptFinally(boolean c) {
        final int i;
        do { try { break; } finally { i = 0; if (c) return; else throw new RuntimeException(); } } while (c);
    }
    void whileLoop(boolean c) {
        final int i;
        while (c) { try { break; } finally { i = 0; } }
    }
    void forLoop(boolean c) {
        final int i;
        for (;c;) { try { break; } finally { i = 0; } }
    }
}"#,
        )],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.").count(), 2);
}

#[test]
fn repeated_loops_carry_writes_to_exits_updates_and_inner_loops() {
    let errors = compare_diagnostics(
        "blank-final-repeated-loops",
        &[(
            "Repeat.java",
            r#"class Repeat {
    void exit(boolean c) {
        final int i;
        while (c) { if (true) break; else i = 0; }
        i = 1;
    }
    void labeled(boolean c, boolean d) {
        final int i;
        outer: while (c) { while (d) { if (true) break outer; else i = 0; } }
        i = 1;
    }
    void earlier(boolean c, boolean x) {
        final int i;
        outer: { if (x) break outer; while (c) { if (true) return; else i = 0; } }
        i = 1;
    }
    void body() {
        for (final int i; ; i += 1) { i = 0; break; }
    }
    void increment() {
        for (final int i; (i = 1) > 0; i++) break;
    }
    void initialized() {
        final int i;
        for (i = 0; ; i++) { break; }
    }
    void inner(boolean c) {
        final int i;
        while (c) { for (;;) { i = 0; break; } }
    }
    void cleanup(boolean c) {
        final int i;
        while (c) { do { try { break; } finally { i = 0; } } while (false); }
    }
    void scoped(boolean c, boolean x) {
        do { int t; t = 1; if (x) break; } while (c);
        int t;
        t = 2;
        Runnable r = () -> System.out.println(t);
    }
}"#,
        )],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.var.might.already.be.assigned").count(), 4);
    assert_eq!(errors.matches("compiler.err.var.might.be.assigned.in.loop").count(), 2);
    assert_eq!(errors.matches("compiler.err.").count(), 6);
}

#[test]
fn anonymous_subclass_of_a_lambda_local_class_before_the_constructor_call() {
    let errors = compare_diagnostics(
        "anonymous-local-before-ctor",
        &[(
            "Early.java",
            r#"import java.util.function.Supplier;
class Early {
    Early(Object r) {}
    Early(String s) { this((Runnable) () -> { class L {} Supplier<L> z = () -> new L() {}; }); }
    Early(int s) { this((Runnable) () -> { class L { L(int i) {} } Object z = new L(1) {}; Object y = new L(2); }); }
    Early(long s) { this((Runnable) () -> { class L { L(Object o) {} } Object z = new L(null) { int f = nope; }; Object y = new L(nope2) {}; }); }
    void m() { Runnable r = () -> { class L {} Object z = new L() {}; }; }
}"#,
        )],
        &[],
    );
    let expected = if common::javac_major() <= 22 { 5 } else { 0 };
    assert_eq!(errors.matches("compiler.err.cant.ref.before.ctor.called").count(), expected);
}

#[test]
fn qualified_generic_type_in_a_case_label() {
    let errors = compare_diagnostics(
        "qualified-generic-case-label",
        &[(
            "Labels.java",
            r#"class Labels {
    static class Outer<T> { class Inner {} static class S {} }
    void rule(Object o) {
        switch (o) { case Outer<String>.Inner x when x != null -> {} case Outer.S s -> {} default -> {} }
    }
    void group(Object o) {
        switch (o) { case Outer<String>.Inner x: foo(); break; default: }
    }
    void modifiers(Object o) {
        switch (o) { case final Outer<String>.Inner x -> {} default -> {} }
    }
    void argument(Object o) {
        switch (o) { case java.util.List<Outer<String>.Inner> l -> foo(); default -> {} }
    }
    void foo() {}
}"#,
        )],
        &[],
    );
    assert_eq!(errors.contains("compiler.err.illegal.start.of.type"), common::javac_major() <= 21);
}

#[test]
fn abrupt_for_bodies_still_run_the_updates() {
    let errors = compare_diagnostics(
        "blank-final-abrupt-for",
        &[(
            "Abrupt.java",
            r#"class Abrupt {
    int fld;
    void dead(boolean c) { final int i; for (; c; i = 2) { if (false) { i = 0; } break; } }
    void shadow() { for (;; fld = 1) { final int fld; fld = 0; break; } }
    void both(boolean c) { for (final int i; c ? (i = 1) > 0 : (i = 2) > 0; i = 3) break; }
    void arm(boolean c) { final int i; for (; c; i = 3) { if (false) i = 0; else i = 1; break; } }
    void cleanup(boolean c) {
        final int i;
        a: { try { while (c) { if (c) break a; if (true) continue; else i = 0; } } finally { foo(1); } }
        i = 1;
    }
    int yielded(boolean c, int k) {
        final int i;
        int r = switch (k) { default -> { while (c) { if (c) yield 1; if (true) continue; else i = 0; } yield 2; } };
        i = 1;
        return r;
    }
    void after(boolean c) { final int i; for (; c; i = 2) { break; } i = 3; }
    void returned(boolean c) { final int i; for (; c; i = 2) { return; } i = 3; }
    void init(boolean c) { final int i; while (c) { for (i = 0; c; ) { break; } } }
    void iterable(boolean c) { final int i; while (c) { for (int x : new int[] { i = 0 }) { } } }
    void foo(int x) {}
}"#,
        )],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.var.might.already.be.assigned").count(), 5);
    assert_eq!(errors.matches("compiler.err.var.might.be.assigned.in.loop").count(), 3);
}

#[test]
fn abrupt_for_updates_resolve_all_blank_final_writes() {
    let errors = compare_diagnostics(
        "abrupt-for-updates",
        &[("T.java", r#"class T {
            int i;
            void m(int n) {}
            void shadow() { for (;;i++) { final int i; i=1; break; } }
            void argument() { final int a; for (;;m(a=0)) { a=10; break; } }
            void pair() { final int a,b; for (;;a=0,b=1) { a=10; b=11; break; } }
            void increment() { final int a; for (;;a++) { a=1; break; } }
        }"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.var.might.be.assigned.in.loop").count(), 4);
}

#[test]
fn constructor_arguments_keep_poly_conditionals_of_type_variables() {
    let diagnostics = compare_diagnostics(
        "constructor-poly-conditional",
        &[(
            "X.java",
            r#"class X {
    static class Box<T> { T t; }
    static class R { R(long a) {} }
    static class Q { Q(double a) {} Q(long a) {} }
    static class S { S(long a) {} S(String a) {} }
    static <T extends Integer> Object single(boolean c, Character k, T t) { return new R(c ? k : c ? t : null); }
    static Object overloaded(boolean c, Character k, Box<? extends Integer> b) { return new Q(c ? k : c ? b.t : null); }
    static Object unrelated(boolean c, Long l, Box<? extends Long> b) { return new S(c ? l : c ? b.t : null); }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("cant.apply.symbol").count(), 3);
}

#[test]
fn conditionals_below_switch_arguments_are_not_unboxed() {
    let source = |body: &str| {
        format!(
            "class X {{
    static class R {{ R(long a) {{}} }}
    static Object m(boolean c, int i, java.util.List<? extends Integer> w, Character k) {{ return new R({body}); }}
}}
"
        )
    };
    let arm = "switch (i) { case 0 -> null; default -> c ? w.get(0) : k; }";
    let workspace = Workspace::new("switch-argument-conditional");
    fs::write(workspace.0.join("X.java"), source(arm)).unwrap();
    for mut compiler in [jdk("javac"), ravac()] {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["-XDrawDiagnostics", "-d", "out", "X.java"])
            .output()
            .unwrap();
        let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        assert!(text.contains("X.java:3:98: compiler.err.cant.apply.symbol: kindname.constructor, R"), "{text}");
    }
    let standalone = source(&format!("c ? null : {}", arm.replace("null", "k")));
    assert_eq!(compare_diagnostics("switch-argument-standalone", &[("X.java", &standalone)], &[]), "");
}

#[test]
fn missing_variables_show_enclosing_instance_type_arguments() {
    compare_diagnostics(
        "missing-variable-generic-owner",
        &[("Outer.java", r#"package p;
class Outer<T> {
    class Inner<U> {
        class Leaf { void f() { Unknown.call(this); missing(); } }
        static class Nested<V> { void f() { Unknown.call(this); } }
        void g() {
            class Local<W> { void f() { Unknown.call(this); } }
        }
    }
}"#)],
        &[],
    );
}

#[test]
fn eager_argument_diagnostics_precede_a_missing_receiver() {
    compare_diagnostics(
        "eager-arguments-before-missing-receiver",
        &[("T.java", r#"class T {
    void test() {
        new Missing().call(new Arg());
        this.unknown.call("name", new p.Value<String>());
        new Missing().call(new Arg<>(), new Another<>());
        new Missing().call(Unknown[]::new);
    }
}"#)],
        &[],
    );
}

#[test]
fn failed_receiver_diagnostics_follow_argument_attribution() {
    compare_diagnostics(
        "failed-receiver-chain",
        &[("T.java", r#"class T {
    void test() {
        this.e.m.get(size);
        this.x.f.call(a(), b, () -> c, d);
        this.x.f.call(new A<>(), new B());
        this.x.f.call(outer.f(inner), other);
        null.call((a), b);
    }
}"#)],
        &[],
    );
}

#[test]
fn failed_receiver_diagnostics_keep_their_order_with_warnings() {
    compare_diagnostics(
        "failed-receiver-with-warnings",
        &[("T.java", r#"class T {
    static <X> X id(X x) { return x; }
    void test(Object o) {
        this.e.m.get(size);
        this.missing.call((java.util.List<String>)o);
        this.missing.call(id((java.util.List<String>)o));
    }
}"#)],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn plain_missing_receiver_keeps_the_argument_diagnostics() {
    let workspace = Workspace::new("plain-missing-receiver");
    fs::write(workspace.0.join("T.java"), r#"class T {
    void test() {
        x.call(a);
        this.e.m.get(size);
        this.x.call(first(), second);
        missing.field.call(index);
        while (size >= 0) {
            this.e.m.get(size);
        }
        do {
            this.y.z.get(other);
        } while (super.unknown);
        int a = this.missing + 1;
        int b = this.other + 1;
    }
}"#).unwrap();
    let check = |mut compiler: std::process::Command| {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "T.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(check(ravac()), check(jdk("javac")));
}

#[test]
fn a_chain_on_a_missing_parameter_type_does_not_make_the_outer_call_ambiguous() {
    compare_diagnostics(
        "missing-parameter-receiver",
        &[("Test.java", r#"import some.nonexistent.Foo;
class Test {
    void test(Foo f) {
        System.out.print(f.get(null).toUpperCase());
    }
}
"#)],
        &[],
    );
}

#[test]
fn missing_argument_types_do_not_hide_later_errors() {
    compare_diagnostics(
        "missing-argument-recovery",
        &[("Test.java", r#"class Test {
    static void f(String value) {}
    static void f(char[] value) {}
    void call(Missing value, String known) {
        f(value);
        f(value[0]);
        f(known[0]);
        f(unknown);
        f(absent());
    }
}"#)],
        &[],
    );
}

#[test]
fn missing_functional_targets_preserve_lambda_body_diagnostics() {
    let source = r#"class Test {
    void f(p.Unknown x) {}
    void g(Missing<String> x) {}
    void overloaded(p.Unknown x) {}
    void overloaded(Runnable... x) {}
    void call() {
        f(() -> 42);
        g(() -> 42);
        f(x -> x);
        f(x -> { absent(); });
        f(Integer::valueOf);
        f(() -> absent());
        overloaded(() -> { class Local {} new Local(); });
    }
}
"#;
    compare_diagnostics("missing-functional-target", &[("Test.java", source)], &[]);
    let w = Workspace::new("plain-missing-functional-target");
    fs::write(w.0.join("Test.java"), source).unwrap();
    for flags in [&[][..], &["-Xdiags:verbose"]] {
        let check = |mut compiler: std::process::Command| {
            let output = compiler
                .current_dir(&w.0)
                .args(flags)
                .arg("Test.java")
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(check(ravac()), check(jdk("javac")));
    }
}

#[test]
fn strict_overload_resolution_checks_unboxing_in_pattern_scopes() {
    let source = r#"class Test {
    static void pick(Number n) {}
    static void pick(double d) {}
    static void test(Object o) {
        pick(o instanceof Integer x ? x : 3.3);
        pick(!(o instanceof Integer x) ? 3.3 : x);
        pick(o instanceof Integer x ? x.intValue() : 3.3);
        pick(o instanceof Integer x ? x : Integer.valueOf(1));
    }
}"#;
    let errors = compare_diagnostics("pattern-arm-unboxing", &[("Test.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.ref.ambiguous").count(), 2, "{errors}");
}

#[test]
fn nested_numeric_conditionals_unbox_before_overload_selection() {
    common::compare_program(
        "nested-pattern-numeric-overload",
        r#"package demo;
class Main {
    static String pick(Object o) { return "Object"; }
    static String pick(int i) { return "int"; }
    static void test(Object o) {
        System.out.println(pick(o instanceof Integer x ? (x > 1 ? x : 3) : 1));
        System.out.println(pick(switch (o) {
            case Integer x -> x > 1 ? x : 3;
            default -> 1;
        }));
    }
    public static void main(String[] args) {
        test(2);
        test("s");
    }
}"#,
    );
}

#[test]
fn misplaced_operands_are_reported_at_their_position() {
    for source in [
        (
            "L1.java",
            r#"class L1 { void m(int k, int[] a, String s) { if (1) {} while ("a") {} do {} while (1);
    for (; 1;) {} } }"#,
        ),
        (
            "L3.java",
            r#"class L3 { void m(int k, int[] a, String s) { int q = a["1"]; a["2"] = 1; a[s]++;
    a[1L] += 2; int[] z = new int["x"]; z = new int[s]; z = new int[2L][1.0][]; } }"#,
        ),
        (
            "L5.java",
            r#"class L5 { void m(int k, int[] a, String s) { int q = a.foo; a.foo = 1; a.foo++; a.foo();
    a.length(); a.length = 3; int u = a.length.x; int[] v = null; } }"#,
        ),
        (
            "N2.java",
            r#"class N2 { void m(int[] a, Integer i, Long l, Object o, char c, byte b) {
    int q = a[i] + a[c] + a[b]; q = a[l]; q = a[o]; q = a[this]; q = a[null]; q = a[v()];
    q = a[true]; q = a[(1.0)]; q = a[a]; q = a[new int[1]]; q = a[nope]; q = a[nope()];
    q = a[1 == 2]; q = a[o instanceof String]; q = a[() -> 1]; q = a[N2::new];
    q = a[q == 1 ? 1 : 2]; q = a[q == 1 ? 1 : "x"]; if (this) {} if (null) {}
    if (new int[1]) {} if (nope) {} if (nope()) {} if ((1)) {} if (o) {}
    if (() -> true) {} if (q = 1) {} if (q + 1) {} while (v()) {} } void v() {}
    static void s() { if (this) {} } }"#,
        ),
        (
            "N3.java",
            r#"class N3 { int[][] g; void m(int[] a, Object o, int k) { a["x"]++; ++a["x"]; a["x"] += 1;
    a[k][0] = 1; g[k]["x"] = 1; g["y"]["x"]++; k[0]["x"] = 1; "s"[0] = 1; int z = "s"[0];
    int y = null[0]; int[][] u = {{1}, {"x"}, 3}; int[] w = {1L}; new int[1]["x"] = 2;
    o[0] = 1; int c = o[1]; long d = a[0][0]; } }"#,
        ),
        (
            "M1.java",
            r#"class M1 { int k = 1; int a = k ? 1 : 2; int b = 1 ? 1 : 2; int c = switch (k) {
    case 1 -> "x"; default -> 1; }; int d = switch (k) { case "x" -> 1; default -> 1; };
    int e = switch (k) { default -> { yield "y"; } }; int f = switch (k) { case 1 -> {
    return 1; } default -> 1; }; boolean g = switch (k) { default -> 1; };
    int[] h = {1, "x"}; int[] i = {{1}}; int j = {1}; int[] l = new int[]{"x"};
    int[][] n = {1}; }"#,
        ),
        (
            "O4.java",
            r#"class O4 { void m(boolean b) { synchronized (null) {} synchronized (b ? null : null) {}
    synchronized (nope) {} synchronized (nope()) {} synchronized (new Nope()) {}
    synchronized ((Object) null) {} } int f(int k) { return switch (v()) { default -> 1;
    }; } void v() {} }"#,
        ),
    ] {
        compare_diagnostics("misplaced-operands", &[source], &[]);
    }
}

#[test]
fn returns_and_initializers_are_reported_at_their_position() {
    for source in [
        (
            "L6.java",
            r#"class L6 { int a() { return; } int b() { return "x"; } void c() { return 1; }
    boolean d() { return 1; } Integer e() { return 1L; } long f() { return 1.0; }
    char g(int i) { return i; } String h() { return 1; } int i() { return null; } L6() {
    return 2; } { return; } static { return; } static { return 1; } { return 3; } }"#,
        ),
        (
            "I1.java",
            r#"class I1 { static { throw new RuntimeException(); } static { while (true); }
    static int x = 1; { throw new RuntimeException(); } int y = 2; { while (true); }
    static { int q; } }"#,
        ),
        (
            "I2.java",
            r#"class I2 { static { if (true) throw new RuntimeException(); } static { return; }
    static int z = "a"; { return; } I2() { int q = "b"; } int w = "c"; }"#,
        ),
        (
            "I3.java",
            r#"class I3 { static { return; } static { while (true); } static int x = 1; }"#,
        ),
    ] {
        compare_diagnostics("misplaced-returns", &[source], &[]);
    }
}

#[test]
fn inaccessible_super_members_are_reported() {
    for source in [
        (
            "M2.java",
            r#"class M2 { static abstract class P { abstract void q(); void r() {} private void s() {}
    private int t; private static void u() {} static void v() {} private void w(int i) {}
    } static class C extends P { void q() { super.q(); super.s(); super.t = 1;
    int z = super.t; super.u(); super.v(); super.w(1); super.nope(); int y = super.nope;
    super.r(1); } } }"#,
        ),
        (
            "M3.java",
            r#"class M3P { private void s() {} private int t; private static void u() {}
    private void w(int i) {} private void w(String i) {} } class M3 extends M3P {
    void q() { super.s(); super.t = 1; int z = super.t; super.u(); super.w(1);
    super.w(null); s(); this.s(); Runnable r = super::s; Runnable r2 = () -> super.s(); }
    int f = super.g(); int g = super.t; M3() { super.s(); } static void z() { super.s(); } }"#,
        ),
    ] {
        compare_diagnostics("private-super-member", &[source], &[]);
    }
}

#[test]
fn bodies_of_abstract_methods_and_writes_to_this_are_rejected() {
    for source in [
        (
            "R1b.java",
            r#"abstract class R1b { abstract void a() { } abstract int b(int p) throws Exception {
    return 1; } native void d() {} }
interface R1i { void a() {} default void c() {} }
enum R1e { A { void m() {} }; abstract void m() {} }"#,
        ),
        (
            "R2b.java",
            r#"class R2b { void m() { this = null; R2b.this = this; Runnable r = () -> { this = null; };
    } Object f = (this = null) == null; }"#,
        ),
    ] {
        compare_diagnostics("abstract-bodies", &[source], &[]);
    }
}

#[test]
fn blank_finals_cannot_be_assigned_in_compact_constructors() {
    for source in [
        (
            "R5.java",
            r#"record R5(int x) { R5 { final int y; y = 2; final int z = 1; z = 2; int w; w = 1;
    Runnable r = () -> { final int k; k = 1; }; new Object() { void q() { final int u;
    u = 1; } }; x = 3; } R5(String s) { this(1); final int y; y = 2; } static {
    final int a; a = 1; } }"#,
        ),
        (
            "R6.java",
            r#"record R6(int x) { R6 { final int y; if (x > 1) y = 2; else y = 3; for (final int k; ;
    ) { k = 1; break; } } }"#,
        ),
    ] {
        compare_diagnostics("compact-constructor-finals", &[source], &[]);
    }
}

#[test]
fn class_bodies_are_checked_after_a_failed_superclass_constructor() {
    for source in [
        (
            "S1.java",
            r#"class S1 { static void t() { class A { static void m() { class L extends A {
    Object f = new A(); Object g() { return new A(); } A h; } new A(); class K {
    Object f = new A(); { new A(); } K() { new A(); } K(int i) { this(); new A(); } }
    Object o = new Object() { Object z = new A(); }; } } } }"#,
        ),
        (
            "S3.java",
            r#"class S3 { class A { static void m() { class L extends A { Object f = new A(); } } }
    static void t() { class B {} class C { static B b = new B(); static void m() {
    new B(); } class D { Object x = new B(); } static class E { Object x = new B(); } } } }"#,
        ),
    ] {
        compare_diagnostics("failed-super-call", &[source], &[]);
    }
}

#[test]
fn type_arguments_of_calls_and_references_are_checked_against_bounds() {
    for source in [
        (
            "R4.java",
            r#"import java.util.*; import java.util.function.*; class R4 {
    static class G<T extends Number> { <U> G(U u) {} G() {} static <A, B> void s(A a) {}
    class N<Q extends CharSequence> {} } static <A, B> void s(A a) {} <T> void i() {}
    void m(R4 o) { R4.<G<String>, G<Object>>s(null); o.<G<Integer>>i();
    o.<List<G<String>>>i(); Object x = new <G<String>>G<Integer>(null);
    Supplier<?> a = G<String>::new; Supplier<List<?>> b = ArrayList<G<String>>::new;
    BiConsumer<?, ?> c = (G<String> g, List<G<Object>>[] h) -> {};
    Consumer<G<?>> d = (G<?> g) -> {}; Consumer<?> e = (G<String>.N<String> g) -> {};
    Function<?, ?> f = R4::<G<String>>st; i(); this.<Integer>i(); }
    static <T> Object st(Object o) { return o; }
    Object fld = (Consumer<Object>) z -> R4.<G<String>, String>s(null); {
    Object p = List.of(R4.<G<String>>st(1), R4.<G<Integer>>st(1)); } }"#,
        ),
        (
            "N106.java",
            r#"import java.util.function.*;
class N106 { static class G<T extends Number> { } <T extends G<?>> void id(T t) {}
    void m() { this.<G<String>>id(null); Supplier<?> s = G<String>::new;
    Consumer<?> c = (G<String> g) -> {}; int x = "a"; } }"#,
        ),
    ] {
        compare_diagnostics("bounds-of-uses", &[source], &[]);
    }
}

#[test]
fn local_classes_in_constructor_arguments_need_an_enclosing_instance() {
    for source in [
        (
            "P1.java",
            r#"class P1 { P1(Object o) {} P1(java.util.function.Supplier<Object> s, int i) {}
    static class B extends P1 { B(int i) { super(() -> { class L {} return new L();
    }, 1); } B() { this(switch (1) { default -> { record R() {} yield new R(); } }); }
    B(Object o) { super(switch (1) { default -> { enum E { A } interface I {}
    yield new I() {}; } }); } B(String s) { super(switch (1) { default -> { class L {
    class N {} } yield new L().new N(); } }); } B(long s) { super(() -> { class L {
    Object n() { return new L(); } } class M extends L {} return new M() {}; }, 1); }
    B(char c) { this(new Object() { Object q() { class L {} return new L(); } }); }
    B(byte c) { this(new Object() { Object q = new Object() { Object z() { class L {}
    return new L(); } }; }); } B(short c) { super(switch (c) { default -> { class L {}
    java.util.function.Supplier<Object> s = L::new; yield s; } }); } } }"#,
        ),
        (
            "P2.java",
            r#"class P2 { P2(Object o) {} P2(int i) { this(switch (i) { default -> { class L {
    L(int q) {} int z() { return i; } } yield new L(2).z(); } }, 1); }
    P2(Object o, int k) {} }"#,
        ),
    ] {
        compare_diagnostics("local-class-in-arguments", &[source], &[]);
    }
}

#[test]
fn a_yield_in_a_do_condition_revives_an_abrupt_loop() {
    common::compare_program(
        "do-condition-yield",
        r#"package demo; class Main { static int W = 1;
 static int m(int x) { do return x; while (switch (W) { default -> false; }); return 3; }
 static int b(int x) { L: do { if (x > 1) break L; return x; } while (switch (W) { default -> false; }); return 3; }
 static int c(int x) { final int k; do { return x; } while (switch (W) { default -> { yield false; } } && x > 3); k = 3; Runnable r = () -> System.out.println(k); r.run(); return k; }
 static int e(int x) { try { do { return x; } while (x > switch (W) { default -> { yield 2; } }); x++; } finally { x++; } return x; }
 public static void main(String[] a) { System.out.println(m(4) + b(4) + b(1) + c(1) + e(3)); } }"#,
    );
}

#[test]
fn statements_after_a_reported_unreachable_one_recover() {
    common::compare_diagnostics(
        "unreachable-recovery",
        &[(
            "V.java",
            r#"class V { static int f(int i) { return i; } static boolean c(int x) { return false; } static void u(int x) {}
 static void m() { do { switch (f(2)) { case 0: { int v3; } default: { throw new RuntimeException(); } } final int v4; u(4); } while (c(7)); u(3); }
 static void m2() { { return; u(1); } u(3); }
 static int m5() { do { return 1; u(1); } while (c(7)); }
 static int m6() { do { return 1; u(1); } while (true); }
 static int m10() { try { return 1; u(1); } finally { u(2); } u(3); }
 static void m11() { switch (f(1)) { case 1: return; u(1); default: return; } u(3); }
 static void m12() { synchronized ("") { return; u(1); } u(3); }
 static void m14() { try { return; u(1); } finally { while (true) { } } u(3); } }"#,
        )],
        &[],
    );
}

#[test]
fn updates_and_conditions_after_an_abrupt_loop_body_are_attributed() {
    common::compare_program(
        "unreached-loop-parts",
        r#"package demo; class Main { static boolean f(java.util.function.BooleanSupplier s) { return s.getAsBoolean(); }
 static void a() { do { return; } while (f(() -> true)); }
 static void b() { for (;; f(() -> false)) { break; } }
 static void c() { int i = 0; for (;; i++) { System.out.println("c"); break; } }
 static void d() { do { break; } while (new Object() { boolean g() { return true; } }.g()); }
 static void e() { for (;; new Object() { void g() { } }.g()) { break; } }
 static void h(String s) { do { break; } while (s.equals("abc" + s)); for (;; s.equals("def")) { break; } }
 public static void main(String[] a) { a(); b(); c(); d(); e(); h(""); } }"#,
    );
    common::compare_diagnostics(
        "unreached-loop-errors",
        &[(
            "V.java",
            r#"class V { static void a() { for (;; g()) { break; } }
 static void b() { for (;; "".foo()) { break; } }
 static void c() { do { break; } while (x); } }"#,
        )],
        &[],
    );
    common::compare_diagnostics(
        "unreached-loop-flow-errors",
        &[(
            "V.java",
            r#"class V { static void t() throws Exception { } static boolean u() throws Exception { return true; }
 static void a() { for (;; t()) { break; } }
 static void c() { do { break; } while (u()); }
 static void d() { int y; do { break; } while (y > 0); }
 static void h() { int y = 0; y++; for (;; ((Runnable) () -> System.out.println(y)).run()) { break; } } }"#,
        )],
        &[],
    );
}

#[test]
fn writes_in_an_abrupt_try_survive_its_finalizer() {
    common::compare_diagnostics(
        "abrupt-try-writes",
        &[(
            "V.java",
            r#"class V { static void u() { } static boolean c() { return true; }
 static int a(int i, int b) { int c = 0; final int x; try { if (false) { try { x = i; } finally { c++; } } return b; } finally { x = 4; } }
 static void d(int i) { final int x; if (i > 0) { try { x = 1; return; } finally { u(); } } x = 2; }
 static void e(int i) { final int x; switch (i) { case 1: try { x = 1; return; } finally { u(); } case 2: x = 2; } }
 static int f(int i) { final int x; return switch (i) { case 1 -> { try { x = 1; yield 1; } finally { u(); } } default -> { x = 2; yield 2; } }; }
 static void g(int i) { final int x; L: { if (i > 0) break L; try { x = 1; return; } finally { } } x = 2; }
 static void h(int[] a) { final int x; for (int i : a) { try { x = 1; return; } finally { u(); } } x = 2; }
 static void k() { final int x; while (c()) { try { x = 1; return; } finally { u(); } } }
 static void l() { final int x; do { if (c()) break; return; } while ((x = 1) > 0); x = 2; }
 static void m(int i) { int x; if (i > 0) { try { x = 1; return; } finally { u(); } } x = 2; Runnable r = () -> System.out.println(x); } }"#,
        )],
        &[],
    );
    common::compare_program(
        "abrupt-try-writes-valid",
        r#"package demo; class Main { static void u() { } static final boolean K = true;
 static int a(int i) { final int x; if (i > 0) { try { x = 1; return x; } finally { u(); } } else { x = 2; } return x; }
 static int b(int i) { final int x; while (i > 5) { try { return 1; } finally { u(); } } x = 2; return x; }
 static int c(int i) { final int x; if (!K) { try { } catch (RuntimeException e) { x = 1; } finally { x = 9; } } return 3; }
 static int d(int i) { final int x; try { if (i > 0) { try { return 4; } finally { u(); } } x = 5; } finally { u(); } return x; }
 public static void main(String[] a) { System.out.println(a(1) + a(0) + b(0) + b(9) + c(1) + d(0) + d(1)); } }"#,
    );
}

#[test]
fn reads_only_in_folded_lambda_operands_are_checked_like_others() {
    common::compare_diagnostics(
        "folded-lambda-operands",
        &[(
            "T.java",
            r#"import java.util.function.BooleanSupplier;
class T {
    static void m() { int y; BooleanSupplier s = () -> null == null || y > 0; }
    static void n() { int w; BooleanSupplier s = () -> null == null || (w = 1) > 0; }
}"#,
        )],
        &[],
    );
}

#[test]
fn initializers_in_a_compact_constructor_cannot_assign_finals() {
    common::compare_diagnostics(
        "compact-constructor-initializers",
        &[(
            "K4.java",
            r#"class K4 {
    record A(int x) { A { final int k; class L { final int f; { f = 1; } final int g; int h = (g = 2); static final int s; static { s = 1; } class M { final int m; { this.m = 1; } M() { } }
        L() { final int u; u = 1; } } new L(); k = 1; } }
    record B(int x) { B { new Object() { final int f; { f = 1; final int v; v = 1; Runnable r = () -> { final int z; z = 1; }; } void q() { final int v; v = 1; new Object() { final int w; { w = 1; } }; } }; } }
    record C(int x) { C(int x) { this.x = x; new Object() { final int f; { f = 1; } }; } final static int q; static { q = 1; } void m() { new Object() { final int f; { f = 1; } }; } }
    record D(int x) { static Object o = new Object() { final int f; { f = 1; } }; D { } }
    record E(int x) { E { record I(int y) { static final int t; static { t = 1; } I { final int f; f = 1; } I(int a, int b) { this(a); final int f; f = 1; } } } }
    record F(int x) { F { Runnable r = () -> new Object() { final int f; { f = 1; } }; } }
}"#,
        )],
        &[],
    );
}

#[test]
fn a_call_with_a_missing_result_type_is_never_ambiguous() {
    compare_diagnostics("missing-result-argument", &[("F.java", r#"class F {
    static Zork one(int i) { return null; } Zork inst() { return null; }
    static List<String> list() { return null; } static <T> T id(T t) { return t; }
    void g(String s) {} void g(char[] s) {}
    void f() {
        System.out.println(one(1)); g(inst()); g(F.one(1)); System.out.println(list());
        g(id(null)); g(null);
    }
}"#)], &[]);
}

#[test]
fn a_record_superclass_does_not_hide_other_errors() {
    for source in [
        ("A.java", r#"class G<X> extends Exception {} class M extends Record { int f() { return ""; } }
class B { int f() { return ""; } }"#),
        ("B.java", r#"class M extends Record {} class E1 extends Enum<E1> {} enum Q {} class E2 extends Q {}
class R implements Runnable {} class B { int f() { return ""; } void g() { int x; x++; } }"#),
        ("C.java", r#"class M extends Record { M() {} } class N extends M { @Override void q() {} }
class P extends Record { void x() { new Record() {}; } class I extends Record {} }"#),
        ("D.java", r#"class M extends Record { int f() { return ""; } } class S { Missing m; }"#),
        ("U.java", r#"class M extends Record { <T> void f(java.util.List<T> a) { f((java.util.List) null); } }
record N() { <T> void f(java.util.List<T> a) { f((java.util.List) null); } }"#),
        ("E.java", r#"class A { Missing m; Nope n() { return null; } } class B extends Record { }
class C { Missing k = zork(); } class D extends Record { Nope q; void f() { Nope n; } }"#),
        ("F.java", r#"class A extends Gone { } class B extends Record { } class C extends B implements Lost { }
class F extends Fin { Nope q; } final class Fin { }"#),
    ] {
        compare_diagnostics("record-superclass", &[source], &["-Xlint:unchecked"]);
    }
}

#[test]
fn varargs_of_a_hidden_or_missing_class_are_applicable() {
    compare_diagnostics("missing-varargs", &[("M.java", r#"class M {
    static void f(int i, Zork... s) {} <T> void h(T t, Zork[]... s) {} M(Zork... z) {}
    void g(Zork s) { f(1); f(1, s, s); h("", null, null); new M(s, s); f(""); } }"#)], &[]);
    compare_diagnostics("hidden-varargs", &[("V.java", r#"import com.sun.tools.javac.code.Symbol;
class V { void f(int i, Symbol... s) {} void g(Symbol s) { f(1); f(1, s, s); } }"#)], &[]);
}
