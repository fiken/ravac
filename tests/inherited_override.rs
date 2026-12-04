mod common;

use common::{Workspace, compare_diagnostics, compare_program, ravac};
use std::fs;

#[test]
fn override_declared_in_a_generic_superclass_implements_for_subclasses() {
    let output = compare_program(
        "inherited-override",
        r#"package demo;
        class Main {
            interface Copier<J> {
                J copy(J value);
            }
            static abstract class Immutable<T> implements Copier<T> {
                @SuppressWarnings("unchecked")
                public T copy(Object value) { return (T) value; }
            }
            static class Text extends Immutable<String> {}
            static class Nested extends Text {}
            static class Plain {
                public String copy(String value) { return value + "!"; }
            }
            static class Adopted extends Plain implements Copier<String> {}
            public static void main(String[] args) {
                Copier<String> text = new Text();
                Copier<String> nested = new Nested();
                Copier<String> adopted = new Adopted();
                System.out.println(text.copy("a") + nested.copy("b") + adopted.copy("c"));
            }
        }"#,
    );
    assert_eq!(output, b"abc!\n");
}

#[test]
fn abstract_method_left_open_by_a_generic_superclass_is_still_required() {
    let workspace = Workspace::new("inherited-override-missing");
    let file = workspace.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        class Main {
            interface Copier<J> {
                J copy(J value);
            }
            static abstract class Immutable<T> implements Copier<T> {
                public T copy(T value, int times) { return value; }
            }
            static class Text extends Immutable<String> {}
        }"#,
    )
    .unwrap();
    let output = ravac()
        .arg("-d")
        .arg(workspace.0.join("out"))
        .arg(&file)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("must implement"), "{message}");
}

#[test]
fn missing_methods_are_printed_as_members_of_the_class() {
    let source = r#"
class C implements Comparable<String> { }
abstract class B<X> { abstract void m(X x, java.util.List<X> l); }
class D extends B<Integer> { }
class E extends B { }
interface Sup<X> { boolean m(X x); }
interface Sub<X> extends Sup<String> { boolean m(String s); }
class F implements Sub { public boolean m(String o) { return true; } }
class G<T> extends B<T> { }
abstract class N<X> { abstract <Y extends X> Y n(Y y, X[] x); }
abstract class Mid<T> extends N<java.util.List<T>> { }
class E1 extends Mid<String> { }
class E2 extends Mid { }
interface GI<X> { <Z> void q(Z z, X x); }
class E7 implements GI<String> { }
"#;
    compare_diagnostics("missing-member-methods", &[("C.java", source)], &[]);
}

#[test]
fn package_private_abstract_methods_need_an_implementation_in_their_package() {
    compare_diagnostics(
        "hidden-abstract",
        &[
            (
                "one/Parent.java",
                "package one;\n\npublic abstract class Parent {\n    abstract void method();\n}\n",
            ),
            (
                "one/Middle.java",
                "package one;\n\npublic abstract class Middle extends Parent {}\n",
            ),
            (
                "one/Done.java",
                "package one;\n\npublic class Done extends Parent {\n    void method() {}\n}\n",
            ),
            (
                "two/Child.java",
                "package two;\n\npublic class Child extends one.Middle {\n    void method() {}\n}\n",
            ),
            (
                "two/Kept.java",
                "package two;\n\npublic class Kept extends one.Done {\n    void method() {}\n}\n",
            ),
            (
                "one/Widened.java",
                "package one;\n\npublic abstract class Widened extends Parent {\n    protected abstract void method();\n}\n",
            ),
            (
                "one/Narrow.java",
                "package one;\n\npublic abstract class Narrow extends Parent {\n    abstract void method();\n}\n",
            ),
            (
                "two/Public.java",
                "package two;\n\nclass Public extends one.Widened {\n    public void method() {}\n}\n",
            ),
            (
                "two/Hidden.java",
                "package two;\n\nclass Hidden extends one.Narrow {\n    public void method() {}\n}\n",
            ),
        ],
        &[],
    );
}

#[test]
fn abstract_overloads_use_the_whole_return_group_and_declared_erasure() {
    let source = r#"import java.util.*;
interface J { List<Number> m(); }
interface K { Collection<Integer> m(); }
interface L { List m(); }
abstract class C implements J, K, L {
    List<String> f() { return m(); }
}
interface JL extends J, L {}
class Bound {
    <T extends JL & K> List<String> fromBounds(T t) { return t.m(); }
}
interface W { List<?> m(); }
abstract class Wild implements W, L {
    List<String> fromWildcard() { return m(); }
}
interface G<T> { void f(T t); void f(String s); }
class D { void g(G<String> g) { g.f(""); } }
"#;
    let text = compare_diagnostics(
        "abstract-return-group",
        &[("C.java", source)],
        &["-Xlint:unchecked"],
    );
    assert!(text.contains("compiler.warn.prob.found.req"));
    assert!(text.contains("compiler.err.ref.ambiguous"));
}

#[test]
fn abstract_methods_choose_the_applicable_signature_for_calls_and_references() {
    let output = compare_program(
        "abstract-signature-dispatch",
        r#"package demo;
import java.util.*;
import java.util.function.*;
interface A { <U> String m(); }
interface B { <U> String m(); }
class C implements A, B { public <U> String m() { return "ok"; } }
interface ArrayA { Collection<Integer> n(String[] values); }
interface VarB { List<Number> n(String... values); }
interface RawC { List n(String[] values); }
interface Combined extends VarB, ArrayA, RawC {}
abstract class Parent<T> { abstract int count(T t); int count(String s) { return 2; } }
public class Main {
    static <T extends A & B> Supplier<String> f(T t) { return t::m; }
    static int calls(Combined c, Parent<String> p) {
        Function<String,List<Number>> varargs = c::n;
        Function<String,Integer> specific = p::count;
        return c.n("one").size() + varargs.apply("two").size() + specific.apply("") + p.count("");
    }
    public static void main(String[] args) {
        Combined c = new Combined() { public List n(String[] a) { return List.of(a.length); } };
        Parent p = new Parent<Object>() { int count(Object t) { return 1; } };
        System.out.println(f(new C()).get() + calls(c,p));
    }
}"#,
    );
    assert_eq!(output, b"ok6\n");
}

#[test]
fn incompatible_varargs_returns_do_not_fall_back_to_wider_parameters() {
    let source = r#"import java.util.*;
interface A { Collection<Integer> m(String... args); }
interface R { List m(String[] args); }
interface AR extends A, R {}
interface B { List<Number> m(String... args); }
interface W { String m(Object... args); }
class Fallback { <D extends AR & B & W> Object f(D d) { return d.m(""); } }
"#;
    let text = compare_diagnostics(
        "abstract-varargs-ambiguity",
        &[("Fallback.java", source)],
        &[],
    );
    assert!(text.contains("compiler.err.ref.ambiguous"));
}

#[test]
fn super_calls_prefer_object_methods_over_abstract_interface_methods() {
    compare_diagnostics(
        "super-object-methods",
        &[(
            "S.java",
            r#"import java.util.*;

abstract class S extends AbstractCollection<String> {
    public boolean eq(Object x) {
        return super.equals(x) && super.hashCode() == 0;
    }
    public String text() {
        return super.toString();
    }
}

interface J {
    boolean equals(Object o);
}

abstract class T implements J {
    boolean eq(Object o) {
        return super.equals(o);
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn inherited_raw_and_parameterized_methods_remain_overload_candidates() {
    let output = compare_program(
        "inherited-raw-parameters",
        r#"package demo;
import java.util.*;
import java.util.function.Function;
interface Typed { Number f(List<Number> n); }
interface Raw { Integer f(List n); }
interface Forward extends Typed, Raw {}
interface Reverse extends Raw, Typed {}
interface Override extends Typed { Integer f(List n); }
interface Inherited extends Override {}
abstract class Parent implements Typed { public abstract Integer f(List n); }
abstract class Child extends Parent {}
public class Main {
    static Integer fromClass(Child c, List<Number> n) { return c.f(n); }
    static String mark(Number n) { return "n"; }
    static String mark(Integer i) { return "i"; }
    public static void main(String[] args) {
        Forward a = l -> l.size();
        Reverse b = l -> l.size();
        Inherited inherited = l -> l.size();
        Override direct = inherited;
        List<Number> numbers = List.of(0);
        List<String> strings = List.of("");
        Function<List<String>, Integer> ref = a::f;
        System.out.println(mark(a.f(numbers)) + mark(a.f(strings))
            + mark(b.f(numbers)) + mark(b.f(strings)) + ref.apply(strings)
            + mark(inherited.f(numbers)) + mark(direct.f(numbers)));
    }
}"#,
    );
    assert_eq!(output, b"nini1ni\n");
}

#[test]
fn specificity_excludes_unchecked_conversion_to_wildcard_parameters() {
    let source = r#"import java.util.*;
import java.util.function.Function;
interface Typed { Number f(List<?> l); }
interface Raw { Integer f(List l); }
interface C extends Raw, Typed {}
class Test {
    Integer call(C c, List<String> l) { return c.f(l); }
    Function<List<String>,Integer> ref(C c) { return c::f; }
}"#;
    let diagnostics = compare_diagnostics("specific-wildcard", &[("Test.java", source)], &[]);
    assert!(diagnostics.contains("2 errors"));
}

#[test]
fn generic_parameter_signatures_survive_separate_compilation() {
    let w = Workspace::new("inherited-raw-library");
    let library = "import java.util.*; interface Raw { Integer f(List l); }
        interface Generic { <T> Number f(List<T> l); }
        interface Both extends Raw, Generic {}
        interface Bounded { <T extends Number> Number f(List<T> l); }
        interface BothBound extends Raw, Bounded {}
        interface Numeric { Integer scalar(Number n); }
        interface GenericNumeric { <T extends Number> Number scalar(T t); }
        interface Numbers extends Numeric, GenericNumeric {}";
    fs::write(w.0.join("Library.java"), library).unwrap();
    common::success(common::jdk("javac").current_dir(&w.0).args([
        "--release",
        "21",
        "-d",
        "classes",
        "Library.java",
    ]));
    let source = (
        "Test.java",
        "import java.util.*; import java.util.function.*; class Test {
            Integer f(Both b, List<String> l) { return b.f(l); }
            Function<List<String>, Integer> ref(BothBound b) { return b::f; }
            Integer scalar(Numbers x, Integer i) { return x.scalar(i); }
         }",
    );
    let from_source = compare_diagnostics(
        "inherited-raw-source",
        &[("Library.java", library), source],
        &[],
    );
    let classes = w.0.join("classes");
    let from_class = compare_diagnostics(
        "inherited-raw-class",
        &[source],
        &["-cp", classes.to_str().unwrap()],
    );
    assert!(from_source.contains("1 error"), "{from_source}");
    assert_eq!(from_source, from_class);
}
