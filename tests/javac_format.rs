//! Ordinary javac-format output as parsed by build tools such as Maven.
mod common;

use common::{Workspace, jdk, ravac};

#[test]
fn version_starts_like_javac() {
    let output = ravac().arg("-version").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let version = text.strip_prefix("javac ").expect(&text);
    assert!(version.starts_with(|c: char| c.is_ascii_digit()), "{text}");
    assert!(
        text.trim_end()
            .ends_with(&format!("(ravac {})", env!("CARGO_PKG_VERSION")))
    );
}

#[test]
fn plain_diagnostics_match_javac() {
    let w = Workspace::new("javac-format");
    for source in [
        r#"class A { int x = "s"; }
class B { void m() { int x; x++; } }
class C { void m() { long l = 2; int i = l; } }
class D { void m() { foo(); } }
"#,
        "class A { int n = null; }\n",
        "class A { void m() { Thread.sleep(1); } }\n",
        "class A { final int f; A() { f = 1; f = 2; } }\n",
        "class A { void m() { final int g; for (;;) { g = 1; } } }\n",
        "class A implements AutoCloseable { public void close() throws Exception {} void m() { try (A a = new A()) {} } }\n",
        "class A { void m() { var a = {1}; var f = () -> {};\nvar n = null; var x = new int[][] {{x}}; try (var r = A::m) {} } }\n",
        r#"class C {
    int pick(String x) { return 1; }
    int pick(Integer x) { return 2; }
    int calc(Object o) {
        return Math.abs(o instanceof Integer x ? x + pick(null) : 0);
    }
}
"#,
        r#"import java.util.*;
class A<T> {
    void ok(String s) {} void list(List<String> l) {} <N extends Number> void gen(N n, String s) {}
    void loop(List<? extends Number> l, T t) { for (int i : l.get(0)) {} for (Object o : t) {} }
    void m(boolean b, List<?> w, int i) {
        ok(b ? "" : 1); ok(b ? (b ? 1 : 2) : ""); list(b ? w : null); list(b ? null : w);
        gen(b ? "a"+/* c */"b" : w.get(0), new HashMap<String,String>(), 1);
        gen(b ? new HashMap<String,String>() : null, "");
    }
}
"#,
        // javac shows no source line for a position on an empty line.
        "class A { void m() { if (true) return; else\n",
        "class A {\n\n  int x = y +;\n\n void f() { int z = \n\n",
    ] {
        std::fs::write(w.0.join("A.java"), source).unwrap();
        let stderr = |mut command: std::process::Command| {
            let output = command
                .current_dir(&w.0)
                .args(["--release", "21", "-d", "out", "A.java"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(stderr(ravac()), stderr(jdk("javac")), "{source}");
    }
}

#[test]
fn overloads_failing_after_uninferred_variables_match_javac() {
    let w = Workspace::new("javac-format-uninferred");
    let source = r#"public final class X {
    static interface Predicate<T> { boolean test(T object); }
    public static <T> Predicate<T> in(Predicate<? extends T> arg) { return null; }
    public static <T> Predicate<T> and(Predicate<? super T>... arg) { return null; }
    public static <T> Predicate<T> and(Predicate<? super T> arg0, Predicate<? super T> arg1) { return null; }
    static class FilteredCollection<E> {
        Predicate<? super E> predicate;
        public void error(Predicate<?> arg) { and(predicate, in(arg)); }
    }
}
"#;
    std::fs::write(w.0.join("X.java"), source).unwrap();
    let stderr = |mut command: std::process::Command| {
        let output = command
            .current_dir(&w.0)
            .args(["--release", "21", "-d", "out", "X.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    let ours = stderr(ravac());
    assert_eq!(ours, stderr(jdk("javac")));
    assert!(ours.contains("T#3 extends CAP#1"), "{ours}");
}

#[test]
fn unpositioned_errors_start_with_error() {
    let w = Workspace::new("javac-format-unpositioned");
    std::fs::write(w.0.join("A.java"), "class A { default void f() {} }").unwrap();
    let output = ravac().current_dir(&w.0).arg("A.java").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "error: ravac: A.java: line 1: invalid default modifier\n"
    );
}

/// Compiles `source` without -XDrawDiagnostics. javac must reject it with the same text.
fn plain_errors_like_javac(workspace: &str, file: &str, source: &str) -> String {
    let w = Workspace::new(workspace);
    std::fs::write(w.0.join(file), source).unwrap();
    let stderr = |mut command: std::process::Command| {
        let output = command.current_dir(&w.0).args(["-d", "out", file]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    let ours = stderr(ravac());
    assert_eq!(ours, stderr(jdk("javac")));
    ours
}

#[test]
fn plain_errors_found_while_collecting_diagnostics_print_javac_text() {
    let ours = plain_errors_like_javac(
        "javac-format-collected-arity",
        "A.java",
        r#"class A {
    static class K<X, Y> { K(X x, Y y) {} }
    void f() { K<String, Integer> k = new K<>("s"); }
}
"#,
    );
    assert_eq!(
        ours,
        r#"A.java:3: error: cannot infer type arguments for K<>
    void f() { K<String, Integer> k = new K<>("s"); }
                                      ^
  reason: cannot infer type-variable(s) X,Y
    (actual and formal argument lists differ in length)
  where X,Y are type-variables:
    X extends Object declared in class K
    Y extends Object declared in class K
1 error
"#
    );
    let ours = plain_errors_like_javac(
        "javac-format-collected-functional",
        "B.java",
        r#"class B {
    static void m(String s, int i) {}
    static void m(String s) {}
    void f() { m(k -> k, 1); }
}
"#,
    );
    assert_eq!(
        ours,
        r#"B.java:4: error: incompatible types: String is not a functional interface
    void f() { m(k -> k, 1); }
               ^
Note: Some messages have been simplified; recompile with -Xdiags:verbose to get full output
1 error
"#
    );
    let w = Workspace::new("javac-format-collected-valid");
    std::fs::write(
        w.0.join("C.java"),
        r#"class C {
    static class K<X, Y> { K(X x, Y y) {} }
    static void m(String s, int i) {}
    static void m(java.util.function.UnaryOperator<String> f, int i) {}
    void f() { K<String, Integer> k = new K<>("s", 1); m(s -> s, 1); }
}
"#,
    )
    .unwrap();
    let output = ravac().current_dir(&w.0).args(["-d", "out", "C.java"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn plain_errors_found_while_collecting_diagnostics_show_lambda_arguments() {
    let ours = plain_errors_like_javac(
        "javac-format-collected-lambda",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static class Box<T> {}
    static <T extends List<?>> Box<T> bl(Supplier<T> f) { return null; }
    static <T> T id(T t) { return t; }
    void m() { new Box<>() { Object z = id(bl(() -> 1)); }; }
}
"#,
    );
    assert_eq!(
        ours,
        r#"A.java:7: error: method bl in class A cannot be applied to given types;
    void m() { new Box<>() { Object z = id(bl(() -> 1)); }; }
                                           ^
  required: Supplier<T>
  found:    ()->1
  reason: inference variable T has incompatible bounds
    upper bounds: List<?>
    lower bounds: Integer
  where T is a type-variable:
    T extends List<?> declared in method <T>bl(Supplier<T>)
1 error
"#
    );
    let ours = plain_errors_like_javac(
        "javac-format-collected-reference",
        "B.java",
        r#"import java.util.*;
import java.util.function.*;
class B {
    static class Box<T> {}
    static <T extends List<?>> Box<T> bl(Function<String, T> f) { return null; }
    static <T> T id(T t) { return t; }
    void m() { new Box<>() { Object z = id(bl(String::length)); Object y = id(bl((String s) -> s.length())); }; }
}
"#,
    );
    assert!(ours.contains("  found:    String::length\n"), "{ours}");
    assert!(ours.contains("  found:    (String s)[...]gth()\n"), "{ours}");
}

#[test]
fn plain_bound_errors_explain_the_type_variable() {
    let ours = plain_errors_like_javac(
        "javac-format-collected-bounds",
        "A.java",
        r#"class A {
    class Out<O> { class Dep<T extends O> {} }
    void m(Out<Number> r) { Out<Number>.Dep<Object> v = null; }
}
"#,
    );
    assert_eq!(
        ours,
        r#"A.java:3: error: type argument Object is not within bounds of type-variable T
    void m(Out<Number> r) { Out<Number>.Dep<Object> v = null; }
                                            ^
  where T,O are type-variables:
    T extends O declared in class A.Out.Dep
    O extends Object declared in class A.Out
1 error
"#
    );
}

/// Like `plain_errors_like_javac`, and the raw diagnostics must match too.
fn errors_like_javac(workspace: &str, file: &str, source: &str) -> String {
    common::compare_diagnostics(&format!("{workspace}-raw"), &[(file, source)], &[]);
    plain_errors_like_javac(workspace, file, source)
}

/// Compiles `source`, which javac accepts.
fn accepted(workspace: &str, file: &str, source: &str) {
    let w = Workspace::new(workspace);
    std::fs::write(w.0.join(file), source).unwrap();
    let output = ravac().current_dir(&w.0).args(["-d", "out", file]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn a_lambda_without_an_applicable_constructor_beside_an_erroneous_argument_is_only_recovered() {
    let ours = errors_like_javac(
        "javac-format-erroneous-beside-lambda",
        "A.java",
        r#"class A {
    static class K<A, B> { K(String s, B b) {} K(A a) {} }
    void m() {
        Object v = new K<>(k -> nope, new K<>() { });
        Object w = new K<>(k -> { int x = "s"; return 1; }, new K<>());
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    accepted(
        "javac-format-erroneous-beside-lambda-valid",
        "A.java",
        r#"import java.util.function.*;
class A {
    static class K<A, B> { K(String s, B b) {} K(A a) {} }
    void m() {
        Object v = new K<>("s", new K<>(1) { });
        Object w = new K<Function<String, Integer>, Integer>(k -> k.length());
    }
}
"#,
    );
}

#[test]
fn a_diamond_with_a_raw_qualifier_validates_no_inferred_arguments() {
    let ours = errors_like_javac(
        "javac-format-raw-qualifier-diamond",
        "A.java",
        r#"class A {
    static class Out<O> {
        class Dep<D extends O> { Dep() {} Dep(D d) {} Dep(D d, O o) {} }
        class Mul<M extends java.util.List<? extends O>> { Mul(M m) {} }
    }
    static void ov(Object o) {}
    static void ov(Out<?>.Dep<?> o) {}
    static void ov(Out<?>.Mul<?> o) {}
    void m(Out r) {
        Out<? extends Number>.Dep<? extends Number> v = r.new Dep<>("s");
        Out<? extends Number>.Dep<? extends Number> w = r.new Dep<>(1);
        Out<? extends Number>.Dep<? extends Number> x = r.new Dep<>(1, 2, 3);
        ov(r.new Dep<>(1));
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    // javac's plain text adds where clauses to the reasons, which ravac leaves out.
    common::compare_diagnostics(
        "javac-format-raw-qualifier-diamond-targets",
        &[(
            "A.java",
            r#"class A {
    static class Out<O> { class Dep<D extends O> { Dep() {} Dep(D d) {} Dep(D d, O o) {} } }
    void m(Out r) {
        Out<String>.Dep<String> x = r.new Dep<>();
        Out<String>.Dep<String> y = r.new Dep<>(null);
        java.util.function.Supplier<String> z = r.new Dep<>();
        String s = r.new Dep<>(1, 2);
        Object t = r.new Dep<>("t");
    }
}
"#,
        )],
        &[],
    );
    accepted(
        "javac-format-raw-qualifier-diamond-valid",
        "A.java",
        r#"class A {
    static class Out<O> { class Dep<D extends O> { Dep(D d) {} } }
    void m(Out<Number> q) {
        Out<Number>.Dep<Integer> v = q.new Dep<>(1);
        Object w = q.new Dep<>(2.0);
    }
}
"#,
    );
}

#[test]
fn an_unchecked_diamond_after_a_raw_qualifier_fits_any_target() {
    let w = Workspace::new("javac-format-raw-qualifier-unchecked-diamond");
    std::fs::write(
        w.0.join("A.java"),
        r#"import java.util.List;
class A {
    static class Out<O> { List<O> os; class In<P> { In(List<? extends O> l, P p) {} } }
    void m(Out r) {
        String v = r.new In<>(r.os, "p");
        Out<String>.In<String> w = r.new In<>(r.os, "p");
    }
}
"#,
    )
    .unwrap();
    let output = ravac().current_dir(&w.0).args(["-XDrawDiagnostics", "-d", "out", "A.java"]).output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    // javac also notes the unchecked call, which ravac leaves out.
    assert!(
        errors.starts_with(
            "A.java:5:22: compiler.err.improperly.formed.type.inner.raw.param\n\
             A.java:6:38: compiler.err.improperly.formed.type.inner.raw.param\n"
        ) && errors.ends_with("2 errors\n"),
        "{errors}"
    );
}

#[test]
fn a_raw_qualified_diamond_with_a_mismatched_argument_reports_it_in_plain_text() {
    let ours = errors_like_javac(
        "javac-format-raw-qualifier-diamond-mismatch",
        "A.java",
        r#"import java.util.List;
class A {
    static class Out<O> { class One<P> { P p; One(List<P> l) {} } }
    void m(Out r) {
        r.new One<>(Object::toString).p.hashCode();
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
}

#[test]
fn a_nested_lambda_redeclaring_a_parameter_reports_only_the_duplicate() {
    let ours = errors_like_javac(
        "javac-format-nested-duplicate-lambda",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static <X, T> T app(X x, Function<X, T> f) { return null; }
    void m() {
        Object v = app(1, z -> Optional.of(1).map(z -> 1));
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    accepted(
        "javac-format-nested-duplicate-lambda-valid",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
import java.util.stream.*;
class A {
    static <X, T> T app(X x, Function<X, T> f) { return null; }
    static <T> T two(Function<T, T> a, Function<T, T> b) { return null; }
    void m() {
        Object v = app(1, z -> Optional.of(1).map(y -> z + y));
        Integer w = two(x -> x, x -> x + 1);
        List<Integer> l = Stream.of(1).map(x -> x + 1).filter(x -> x > 0).collect(Collectors.toList());
    }
}
"#,
    );
}

/// Compiles `source` in both formats, which must give `raw` and `plain`.
fn errors_as(workspace: &str, file: &str, source: &str, raw: &str, plain: &str) {
    let w = Workspace::new(workspace);
    std::fs::write(w.0.join(file), source).unwrap();
    for (flag, expected) in [(Some("-XDrawDiagnostics"), raw), (None, plain)] {
        let mut command = ravac();
        command.current_dir(&w.0).args(flag).args(["-d", "out", file]);
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    }
}

// JDK 25 output; javac 21 loses the position of these errors.
#[test]
fn an_implicit_lambda_parameter_reports_the_bounds_of_its_inferred_type() {
    let error = |line: u32, column: usize, text: &str| {
        format!(
            "A.java:{line}: error: type argument CAP#1 is not within bounds of type-variable D\n{text}\n{}^\n  where D,O are type-variables:\n    D extends O declared in class Out.Dep\n    O extends Object declared in class Out\n  where CAP#1 is a fresh type-variable:\n    CAP#1 extends Object super: Integer from capture of ? super Integer\n",
            " ".repeat(column - 1),
        )
    };
    let plain = error(8, 32, "        use(r.new Dep<>(null), w -> w.d.hashCode());")
        + &error(9, 44, "        Optional.of(r.new Dep<>(null)).map(x -> x.d).ifPresent(y -> {});")
        + "2 errors\n";
    errors_as(
        "javac-format-implicit-parameter-bounds",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static class Out<O> { class Dep<D extends O> { D d; Dep(D d) {} } }
    static <X> void use(X x, Consumer<X> c) {}
    void m(Out<? super Integer> r) {
        var v = r.new Dep<>(null);
        use(r.new Dep<>(null), w -> w.d.hashCode());
        Optional.of(r.new Dep<>(null)).map(x -> x.d).ifPresent(y -> {});
    }
}
"#,
        "A.java:8:32: compiler.err.not.within.bounds: compiler.misc.type.captureof: 1, ? super java.lang.Integer, D\n\
A.java:9:44: compiler.err.not.within.bounds: compiler.misc.type.captureof: 1, ? super java.lang.Integer, D\n2 errors\n",
        &plain,
    );
    accepted(
        "javac-format-implicit-parameter-bounds-valid",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static class Out<O> { class Dep<D extends O> { D d; Dep(D d) {} } }
    static <X> void use(X x, Consumer<X> c) {}
    void m(Out<Number> q, Out<? extends Number> e) {
        use(q.new Dep<>(1), w -> w.d.hashCode());
        Optional.of(q.new Dep<>(2.0)).map(x -> x.d).ifPresent(y -> {});
        Optional.of(e).map(o -> o.hashCode());
    }
}
"#,
    );
}

#[test]
fn a_lambda_beyond_every_constructor_arity_beside_an_erroneous_argument_is_only_recovered() {
    let ours = errors_like_javac(
        "javac-format-erroneous-beside-extra-lambda",
        "A.java",
        r#"import java.util.function.*;
class A {
    static class K<A, B> { K(Supplier<A> a, B b) {} K(Function<A, B> f, A a) {} }
    void m() {
        Object v = new K<>(new Object(), new K<>() { }, k -> 1);
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    accepted(
        "javac-format-erroneous-beside-extra-lambda-valid",
        "A.java",
        r#"import java.util.function.*;
class A {
    static class K<A, B> { K(Supplier<A> a, B b) {} K(Function<A, B> f, A a) {} }
    void m() {
        K<Integer, Integer> v = new K<>(() -> 1, 2);
        K<String, Integer> w = new K<>(s -> s.length(), "s");
    }
}
"#,
    );
}

#[test]
fn a_diamond_after_a_raw_qualifier_needs_no_target() {
    let ours = errors_like_javac(
        "javac-format-raw-qualifier-diamond-untargeted",
        "A.java",
        r#"class A {
    static class Out<O> { class Dep<D extends O> { D d; Dep() {} } class Mul<M extends java.util.List<? extends O>> { Mul() {} } }
    static class Sub<X> extends Out<java.util.List<X>> {}
    static <X> X id(X x) { return x; }
    void m(Out r, Sub s) {
        var v = id(r.new Mul<>());
        String.valueOf(r.new Dep<>());
        Object w = r.new Dep<>().d;
        String.valueOf(s.new Mul<>());
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    accepted(
        "javac-format-raw-qualifier-diamond-untargeted-valid",
        "A.java",
        r#"class A {
    static class Out<O> { class Dep<D extends O> { D d; Dep() {} } }
    static <X> X id(X x) { return x; }
    void m(Out<Number> r) {
        var v = id(r.new Dep<>());
        String.valueOf(r.new Dep<>());
        Number w = r.new Dep<>().d;
    }
}
"#,
    );
}

#[test]
fn a_diamond_prefers_the_constructor_without_an_erasure_clash() {
    common::compare_diagnostics(
        "javac-format-diamond-clashing-constructors",
        &[(
            "A.java",
            r#"import java.util.*;
class K<A, B> { K(Object o, B b) {} K(A a, B b) {} }
class L<A, B> { L(A a, B b) {} L(Object o, B b) {} }
class M<A, B> { M(Object o, String s) {} M(String s, Object o) {} }
class C {
    void m() {
        Object a = new K<>(List.of(1), null);
        K<String, Integer> b = new K<>("s", 1);
        List<K<String, Integer>> c = List.of(new K<>("s", new K<>(List.of(1), null)));
        Object e = new L<>(List.of(1), null);
        Object f = new L<>(new L<>(1, 2), 3);
        Object g = new M<>(null, null);
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn a_diamond_with_several_candidates_needs_no_argument_types() {
    let source = r#"import java.util.*;
import java.util.function.*;
class A {
    static class K<A, B> { <X extends B> K(List<X> a, A b) {} K(Function<A, A> f, B a) {} K(A a, Integer i) {} }
    void m() {
        Object a = new K<>(k -> { return k; }, k -> k, new K<>(k -> "s", 1) { });
        Object b = new K<>(k -> { return k; }, k -> k, 1);
    }
}
"#;
    common::compare_diagnostics("javac-format-diamond-candidates-raw", &[("A.java", source)], &[]);
    // javac's plain text adds where clauses to the ambiguity, which ravac leaves out.
    let w = Workspace::new("javac-format-diamond-candidates");
    std::fs::write(w.0.join("A.java"), source).unwrap();
    let output = ravac().current_dir(&w.0).args(["-d", "out", "A.java"]).output().unwrap();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("cannot infer type arguments for K<>") && !text.contains("ravac"), "{text}");
    accepted(
        "javac-format-diamond-candidates-valid",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static class K<A, B> { <X extends B> K(List<X> a, A b) {} K(Function<A, A> f, B a) {} K(A a, Integer i) {} }
    void m() {
        K<String, String> a = new K<>((String s) -> s.trim(), "t");
        K<String, Number> b = new K<>(List.of(1), "s");
        K<String, Integer> c = new K<>("s", 2);
    }
}
"#,
    );
}

#[test]
fn collected_plain_errors_split_arguments_with_non_ascii_names() {
    let ours = errors_like_javac(
        "javac-format-collected-non-ascii",
        "Pø.java",
        r#"import java.util.*;
class Pø {
    static class Bøk {}
    void m() { Object o = Collections.max(new Bøk()); }
}
"#,
    );
    assert!(!ours.contains("ravac") && ours.contains("T#2"), "{ours}");
    accepted(
        "javac-format-collected-non-ascii-valid",
        "Pø.java",
        r#"import java.util.*;
class Pø {
    void m(List<String> bøk) { String o = Collections.max(bøk); }
}
"#,
    );
}

#[test]
fn collected_plain_errors_print_lambdas_as_javac() {
    let ours = errors_like_javac(
        "javac-format-collected-lambda-text",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static void take(Runnable r, int x) {}
    static void take(Supplier<String> r, long x) {}
    void m() {
        Object o = Collections.max(5, (a, b) -> "ø".length());
        Object p = Collections.max(5, (a, b) -> 'é');
        take(() -> "ü", "s");
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
}

#[test]
fn collected_plain_errors_note_no_simplified_candidates() {
    let ours = errors_like_javac(
        "javac-format-collected-candidates",
        "A.java",
        r#"import java.util.*;
class A {
    void m() { Comparator<String> c = Comparator.comparing(String::length).thenComparing(Integer::compare); }
}
"#,
    );
    assert!(!ours.contains("simplified"), "{ours}");
    accepted(
        "javac-format-collected-candidates-valid",
        "A.java",
        r#"import java.util.*;
class A {
    void m() { Comparator<String> c = Comparator.comparing(String::length).thenComparing(String::compareTo); }
}
"#,
    );
}

#[test]
fn a_lambda_beside_an_argument_typed_by_its_syntax_is_inapplicable() {
    let ours = errors_like_javac(
        "javac-format-typed-beside-lambda",
        "A.java",
        r#"import java.util.function.*;
class A {
    static class K<A, B> { K(String s, B b) {} K(A a) {} }
    static void two(String s, Integer i) {} static void two(Function<String, String> f) {}
    void m() {
        Object r = new K<>(k -> 1, (Integer) nope);
        Object s = new K<>(k -> 1, new int[nope]);
        two(k -> k, (Runnable) () -> nope());
        two(k -> k, nope);
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    accepted(
        "javac-format-typed-beside-lambda-valid",
        "A.java",
        r#"import java.util.function.*;
class A {
    static class K<A, B> { K(String s, B b) {} K(A a) {} }
    static void two(String s, Integer i) {} static void two(Function<String, String> f) {}
    void m(Object o) {
        Object r = new K<>("s", (Integer) o);
        Object s = new K<Function<String, Integer>, int[]>(k -> 1);
        two(k -> k + "x");
        two("s", (Integer) o);
    }
}
"#,
    );
}

#[test]
fn a_lambda_result_call_completes_its_ready_callbacks_before_joining() {
    let ours = errors_like_javac(
        "javac-format-ready-callback-result",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> T app(String s, Function<String, T> f) { return null; }
    void m() {
        List<String> r = Arrays.asList(run(() -> app("", x -> "a")));
    }
    void n() {
        List<String> s = List.of(run(() -> app("", x -> "a")));
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    accepted(
        "javac-format-ready-callback-result-valid",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> T app(String s, Function<String, T> f) { return f.apply(s); }
    void m(List<String> ls) {
        List<String> r = Arrays.asList(run(() -> app("", x -> "a")), "b");
        List<Object> s = Arrays.asList((Object) run(() -> app("", x -> "a")));
        String t = run(() -> app("", x -> "a"));
        List<Integer> u = ls.stream().map(v -> run(() -> app(v, w -> w.length()))).toList();
    }
}
"#,
    );
}

#[test]
fn a_callback_bounds_failure_follows_the_errors_in_its_arguments() {
    let ours = errors_like_javac(
        "javac-format-callback-bounds-after-arguments",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> T app(String s, Function<String, T> f) { return null; }
    void m() {
        int x = 0; List<String> r = Arrays.asList(run(() -> app("", x -> "a")));
    }
    void n() {
        List<CharSequence> v = Arrays.asList(run(() -> app("", v -> "a")));
    }
    void o(List<String> ls) {
        ls.stream().map(s -> run(() -> app(s, s -> s)));
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    accepted(
        "javac-format-callback-bounds-after-arguments-valid",
        "A.java",
        r#"import java.util.*;
import java.util.function.*;
class A {
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T> T app(String s, Function<String, T> f) { return f.apply(s); }
    void m(List<String> ls) {
        int y = 0; List<String> r = Arrays.asList(run(() -> app("", x -> "a")), "b");
        ls.stream().map(s -> run(() -> app(s, v -> v))).forEach(System.out::println);
    }
}
"#,
    );
}

#[test]
fn collected_plain_errors_split_arguments_after_lambda_text() {
    let ours = errors_like_javac(
        "javac-format-collected-lambda-brackets",
        "A.java",
        r#"import java.util.function.*;
class A {
    void take(BiFunction<String, String, Integer> f, int x) {}
    void take(BinaryOperator<String> f, long x) {}
    void put(Supplier<String> f, int x) {}
    void put(Function<String, String> f, long x) {}
    void m() {
        take((a, b) -> Integer.valueOf(a.length()), "s");
        take((String a, String b) -> a.length(), "s");
        put(() -> "(", "s");
        put(() -> "{(}", "s");
    }
}
"#,
    );
    assert!(!ours.contains("compiler."), "{ours}");
    accepted(
        "javac-format-collected-lambda-brackets-valid",
        "A.java",
        r#"import java.util.function.*;
class A {
    void take(BiFunction<String, String, Integer> f, int x) {}
    void take(BinaryOperator<String> f, long x) {}
    void m() { take((String a, String b) -> a.length(), 1); put(() -> "(", 1); }
    void put(Supplier<String> f, int x) {}
}
"#,
    );
}

#[test]
fn collected_plain_errors_number_type_variables_only_when_the_message_repeats_them() {
    let ours = errors_like_javac(
        "javac-format-collected-unique-type-variable",
        "Q3.java",
        r#"class Q3<T> {
    <T> T conv(T t) { return null; }
    void m(T t) { String s = this.<Integer>conv(t); }
}
"#,
    );
    assert!(!ours.contains("T#"), "{ours}");
    accepted(
        "javac-format-collected-unique-type-variable-valid",
        "Q3.java",
        r#"class Q3<T> {
    <T> T conv(T t) { return null; }
    void m(T t) { Integer s = this.<Integer>conv(1); }
}
"#,
    );
}

#[test]
fn plain_errors_name_the_outer_type_variables_of_a_member_type_by_their_class() {
    errors_like_javac(
        "javac-format-member-type-variables",
        "K.java",
        r#"class K<E> {
    class In<E> { <E> E get(E e, In<E> i) { return e; } }
    void m(In<String> in, E e) {
        in.get(e);
    }
}
"#,
    );
    accepted(
        "javac-format-member-type-variables-valid",
        "K.java",
        r#"class K<E> {
    class In<E> { <E> E get(E e, In<E> i) { return e; } }
    void m(In<String> in, E e) {
        String s = in.get("s", in);
    }
}
"#,
    );
}

#[test]
fn collected_plain_errors_number_the_inference_variable_of_a_bound_error() {
    errors_like_javac(
        "javac-format-collected-bound-variable",
        "P.java",
        r#"class P<T> {
    <T> void gen(T t, P<T> p) {}
    void m(P<String> p) { gen(1, p); }
}
"#,
    );
    accepted(
        "javac-format-collected-bound-variable-valid",
        "P.java",
        r#"class P<T> {
    <T> void gen(T t, P<T> p) {}
    void m(P<String> p) { gen("s", p); }
}
"#,
    );
}

#[test]
fn collected_plain_errors_name_argument_bounds_by_the_caller_type_variables() {
    errors_like_javac(
        "javac-format-collected-caller-bounds",
        "K.java",
        r#"class K<E> {
    class In<E> { <E> E get(E e, In<E> i) { return e; } }
    void m(In<String> in, E e) {
        in.get(e, in);
    }
}
class P<T> {
    <T> void gen(T t, P<T> p) {}
    void m() { gen(1, this); }
}
"#,
    );
    accepted(
        "javac-format-collected-caller-bounds-valid",
        "K.java",
        r#"class K<E> {
    class In<E> { <E> E get(E e, In<E> i) { return e; } }
    void m(In<E> in, E e) {
        in.get(e, in);
    }
}
class P<T> {
    <T> void gen(T t, P<T> p) {}
    void m(T t) { gen(t, this); }
}
"#,
    );
}

#[test]
fn collected_plain_errors_print_lambda_literals_as_javac_pretty() {
    let ours = errors_like_javac(
        "javac-format-collected-lambda-literals",
        "L.java",
        r#"import java.util.function.*;
class L {
    void take(Supplier<Object> f, int x) {}
    void take(Function<String, String> f, long x) {}
    void m() {
        take(() -> """
            """, "s");
        take(() -> "\101", "s");
        take(() -> /* c */ "x" // d
            , "s");
        take(() -> "a"+"b", "s");
        take(() -> "x" + 1 + "y" + "z", "s");
        take(() -> 1/*x*/+/*y*/2, "s");
        take(() -> '"', "s");
        take(() -> '\'', "s");
        take(() -> "😀æ", "s");
        take(() -> """
            a\tb
              c""", "s");
        take(() -> .5f, "s");
        take(x -> { /* k */ return x; }, "s");
        take(x -> (String)x, "s");
    }
}
"#,
    );
    assert!(!ours.contains("ravac"), "{ours}");
    accepted(
        "javac-format-collected-lambda-literals-valid",
        "L.java",
        r#"import java.util.function.*;
class L {
    void take(Supplier<Object> f, int x) {}
    void m() { take(() -> """
            a""" + "\101" /* c */, 1); }
}
"#,
    );
}

#[test]
fn plain_errors_continue_after_the_first_of_a_class() {
    for source in [
        r#"class A {
    static class P { private void s() {} }
    static class C extends P { void q() { super.s(); int i = "a"; if (1) {} } }
    int a() { return; }
    abstract void b() {}
}"#,
        "import java.util.*;\nclass A { void m(List<?> l, List<? extends Number> n) { Number a = l.get(0); String s = n.get(0); } }\n",
        "class A { static class SAM { void m(); } interface F { void a(); void b(); } F f = () -> {}; Object o = new F(); }\n",
    ] {
        plain_errors_like_javac("javac-format-continue", "A.java", source);
    }
}

#[test]
fn plain_errors_have_the_order_and_where_clauses_of_the_raw_ones() {
    plain_errors_like_javac("javac-format-from-raw", "O1.java", r#"class O1 {
    void a() throws Exception { try (AutoCloseable c = null) {} }
    void b() { throw new Exception(); }
    int q() {}
    void c() { int u; u++; }
    static class N { int r() {} void d() { int v; v++; } void e() { new Object() { void f() { throw new Exception(); } }; throw new Exception(); } }
}"#);
    plain_errors_like_javac("javac-format-from-raw", "S1.java", r#"class S1 {
    static void m() { new Object() {{ if (true) throw new ClassNotFoundException(); } void f() { throw new java.io.IOException(); } }; throw new java.io.IOException(); }
}"#);
    plain_errors_like_javac("javac-format-from-raw", "I1.java", r#"import java.util.*;
import java.util.function.*;
class I1<T> {
    static class Date {}
    static <T> void f(List<T> l, T t) {}
    interface G { <Z> void m(); }
    void m(List<? extends T> l, java.util.Date d) {
        String s = l.get(0);
        Date e = d;
        G g = () -> {};
        f(new ArrayList<Integer>(), "s", 1);
        Consumer<String> c = I1::zork;
    }
}"#);
    plain_errors_like_javac("javac-format-from-raw", "V4.java", r#"class V4 { void m() { int u; u++; } int g() { } void n() throws Exception { } void k() { n(); } int z() { } }"#);
    plain_errors_like_javac("javac-format-from-raw", "V8.java", r#"class V8 {
  void m(int i) throws Exception { try (AutoCloseable c = null) { } }
  void n(int i) { switch (i) { case 1: i++; case 2: i++; } throw new Exception(); }
  int q() { }
}"#);
    plain_errors_like_javac("javac-format-from-raw", "H2.java", r#"import nope.Missing;
class H2 {
    static final Tc[] C = null;
    boolean b;
    void take(int i) {}
    void m(Missing res, String s) {
        take("x" + res.info());
        take(b ? res : 1);
        test(java.util.List.of(C));
    }
    void test(java.util.List<String> l) {}
    static class S extends Missing { void m() { super.foo(); super.run(); } }
}"#);
}

#[test]
fn class_names_in_failed_builds_have_no_marks() {
    for (file, source) in [
        ("Marked.java", "import sun.misc.Unsafe; class Marked { Unsafe u; int f() { return \"\"; } }"),
        ("Quoted.java", "class Quoted { String s = \"\u{1}\u{2}\u{1}\"; int f() { return \"\u{1}x\"; } }"),
        ("Inner.java", r#"class Inner {
    static class In { In(int... x) {} class Mem { Mem(int i) {} } }
    record R(int a) { R(String s) { System.out.println(); } }
}"#),
    ] {
        let errors = plain_errors_like_javac("javac-format-marks", file, source);
        assert!(file == "Quoted.java" || !errors.contains(['\u{1}', '\u{2}', '\u{3}']), "{errors:?}");
    }
}

/// Compares raw and plain output of several files, given in order.
fn files_like_javac(workspace: &str, sources: &[(&str, &str)], options: &[&str]) {
    let w = Workspace::new(workspace);
    for (file, source) in sources {
        std::fs::write(w.0.join(file), source).unwrap();
    }
    let files = || sources.iter().map(|(file, _)| file);
    for raw in [&[][..], &["-XDrawDiagnostics"]] {
        let run = |mut command: std::process::Command| {
            let output = command.current_dir(&w.0).args(["-d", "out"]).args(options).args(raw)
                .args(files()).output().unwrap();
            (output.status.code(), String::from_utf8(output.stderr).unwrap())
        };
        let expected = run(jdk("javac"));
        for jobs in ["1", "3"] {
            let mut command = ravac();
            command.env("RAVAC_JOBS", jobs);
            assert_eq!(run(command), expected, "{options:?} {raw:?} {jobs}");
        }
    }
}

#[test]
fn annotation_member_errors_follow_those_of_earlier_classes() {
    let c = ("C.java", r#"class C { int f() { return ""; } }"#);
    let b = ("B.java", "@interface B { void z(); }");
    let u = ("U.java", "class U { void z() { Thread.currentThread().stop(); } }");
    let d = ("D.java", "class D { int f() { return true; } } @interface E { Object o(); int i() default 1; }");
    for sources in [&[c, b, u][..], &[b, c, u], &[c, d, b, u], &[u, d, c]] {
        files_like_javac("javac-format-annotation-members", sources, &[]);
    }
}

#[test]
fn notes_name_the_file_of_the_warning() {
    let sources = [
        ("A.java", "class A extends B { void a(java.util.List l) { l.add(1); } int x() { return 1; } }"),
        ("B.java", "class B { void b(java.util.List l, int i) { l.add(1); l.add(2); switch (i) { case 1: i++; case 2: i++; } } }"),
    ];
    let failing = [("A.java", "class A extends B { void a() { int u; u++; } }"), sources[1]];
    for warnings in ["1", "2", "3", "100"] {
        for sources in [&sources, &failing] {
            for lint in ["-Xlint:unchecked,fallthrough", "-Xlint:rawtypes,unchecked", "-Xlint:rawtypes"] {
                files_like_javac("javac-format-note-files", sources, &[lint, "-Xmaxwarns", warnings]);
            }
        }
    }
}

#[test]
fn captured_variables_that_change_match_javac() {
    for source in [
        "class K { void f() { int i = 0; i++; Runnable r = () -> System.out.println(i); } }",
        "class K { void f() { int i = 0; Runnable r = () -> System.out.println(i + i); i++; int j = 0; j++;\n\
         new Object() { int g() { return j; } }; int u; u++; } int m() {} }",
        "class K { void f(java.util.List<Integer> l) { int s = 0; l.forEach(x -> s += x);\n\
         l.stream().map(x -> l.stream().map(y -> { int q = s; return q + x; }).toList()).toList(); } }",
        "class K { void f() { int u; Runnable r = () -> System.out.println(u); u = 1; u = 2; } }",
        "class K { void f(int i) { i = 2; class L { int g() { return i; } } for (int k = 0; k < 3; k++)\n\
         new Thread(() -> { Runnable r = () -> System.out.println(k + i); }).start(); } }",
    ] {
        files_like_javac("javac-format-captures", &[("K.java", source), ("W.java", "class W { sun.misc.Unsafe u; }")], &[]);
    }
}
