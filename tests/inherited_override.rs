mod common;

use common::{Workspace, compare_class_files, compare_diagnostics, compare_program, ravac};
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
fn specialization_implements_abstract_overloads_and_bridges_the_erased_call() {
    let source = r#"package demo;
abstract class Base<T> {
    public abstract CharSequence f(T value);
    public String f(String value) { return value; }
}
class Direct extends Base<String> {}
class Grandchild extends Direct {}
abstract class Reverse<T> {
    protected String f(T value) { return "reverse"; }
    protected abstract String f(String value);
}
class Reversed extends Reverse<String> {}
public class Main {
    static <T> CharSequence call(Base<T> base, T value) { return base.f(value); }
    static <T> String call(Reverse<T> base) { return base.f(""); }
    public static void main(String[] args) {
        System.out.println(call(new Grandchild(), "direct") + call(new Reversed()));
    }
}"#;
    compare_class_files(
        "specialized-abstract-overloads",
        &[("demo/Main.java", source)],
        &["demo.Direct", "demo.Grandchild", "demo.Reversed"],
    );
}

#[test]
fn package_gap_prevents_a_bridge_for_a_package_private_abstract_method() {
    compare_class_files(
        "specialized-abstract-package-gap",
        &[
            (
                "p/Base.java",
                "package p; public abstract class Base<T> { public String f(String s) { return s; } abstract String f(T x); }",
            ),
            (
                "q/Mid.java",
                "package q; public abstract class Mid<T> extends p.Base<T> {}",
            ),
            (
                "p/Child.java",
                "package p; public class Child extends q.Mid<String> {}",
            ),
            (
                "demo/Main.java",
                "package demo; public class Main { public static void main(String[] args) { new p.Child(); } }",
            ),
        ],
        &["p.Child"],
    );
}

#[test]
fn specialized_abstract_overloads_respect_shadowing_and_modifiers() {
    compare_diagnostics(
        "specialized-abstract-invalid",
        &[(
            "C.java",
            r#"abstract class A<T> { public abstract void f(T t); public void f(String s) {} }
abstract class M<T> extends A<T> { public abstract void f(T t); }
class Child extends M<String> {}
abstract class B<T> { public abstract void f(T t); protected void f(String s) {} }
class Weak extends B<String> {}
abstract class C<T> { public abstract void f(T t); public static void f(String s) {} }
class Static extends C<String> {}
abstract class D<T> { public abstract void f(T t); public void f(String s) throws Exception {} }
class Throws extends D<String> {}
abstract class Multi<A extends CharSequence, B extends java.io.Serializable> {
    String m(A a) { return ""; }
    String m(String s) { return s; }
    abstract String m(B b);
}
class Conflict extends Multi<String,String> {}"#,
        )],
        &[],
    );
}

#[test]
fn specialized_unchecked_implementation_warns_at_the_subclass() {
    compare_diagnostics(
        "specialized-abstract-unchecked",
        &[(
            "C.java",
            "import java.util.*; abstract class C<T> { abstract List<String> f(T x); List f(String s) { return null; } } class D extends C<String> {}",
        )],
        &["-Xlint:unchecked", "-Werror"],
    );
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
    assert!(
        message.contains(
            "error: Text is not abstract and does not override abstract method copy(String) in Copier"
        ),
        "{message}"
    );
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
            Integer bounded(BothBound b, List<String> l) { return b.f(l); }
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

#[test]
fn private_interface_calls_and_implementations_match_source_and_binary_declarations() {
    let parent = r#"package p;
public interface Parent<T> {
    private T result() { return null; }
    private static void hidden() {}
    private void accept(String s) {}
    private void accept(int i) {}
    void first();
    default void last() {}
}"#;
    let client = r#"import p.Parent;
interface Child extends Parent<String> {}
class T implements Child {
    int value = ((Parent<String>) this).result();
    interface Nested {
        default void fail() { super.missing(); }
    }
    private void first() {}
    private void last() {}
    void test(Parent<String> p, Child child) {
        p.accept(null);
        p.hidden();
        child.accept(1);
    }
}"#;
    let lib = Workspace::new("private-interface-library");
    let file = lib.0.join("Parent.java");
    fs::write(&file, parent).unwrap();
    common::success(common::jdk("javac").arg("-d").arg(&lib.0).arg(&file));
    compare_diagnostics(
        "private-interface-source",
        &[("p/Parent.java", parent), ("T.java", client)],
        &[],
    );
    compare_diagnostics(
        "private-interface-binary",
        &[("T.java", client)],
        &["-cp", lib.0.to_str().unwrap()],
    );
}

#[test]
fn unchecked_inherited_implementation_uses_the_receivers_return_type() {
    compare_diagnostics(
        "raw-inherited-return",
        &[(
            "C.java",
            r#"import java.util.List;
interface Base { List<? extends Number> f(); }
interface Contract extends Base { List<? extends Number> f(); }
class Parent<T> implements Contract { public List<Integer> f() { return null; } }
class Raw extends Parent {}
class Typed extends Parent<String> {}
@SuppressWarnings("unchecked") class Quiet extends Raw {}
class Fixed extends Raw { public List<Integer> f() { return null; } }
"#,
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn invalid_enum_subclass_still_checks_inherited_methods() {
    compare_diagnostics(
        "raw-enum-subclass",
        &[(
            "C.java",
            "class C extends Enum {}\n@SuppressWarnings(\"unchecked\") class Quiet extends Enum {}",
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn inherited_generic_clashes_remain_ambiguous_at_the_call() {
    let interfaces =
        "interface A<X> { <T extends X> T get(); }\ninterface B { <U extends Number> U get(); }";
    for (name, declaration) in [
        (
            "intersection",
            "class C<T extends A<String> & B> { void test(T t) { t.get(); } }",
        ),
        (
            "abstract",
            "abstract class C implements A<String>, B { void test() { get(); } }",
        ),
    ] {
        compare_diagnostics(
            name,
            &[("C.java", &format!("{interfaces}\n{declaration}"))],
            &[],
        );
    }
    compare_diagnostics(
        "matching-inherited-formals",
        &[(
            "C.java",
            &format!(
                "{interfaces}\nclass C<T extends A<Number> & B> {{ Number test(T t) {{ return t.get(); }} }}"
            ),
        )],
        &[],
    );
}

#[test]
fn common_subsignature_resolves_an_intersection_call() {
    compare_class_files(
        "common-intersection-subsignature",
        &[(
            "demo/Main.java",
            r#"package demo;
interface A { <T> T get(); }
interface B { <U extends Number> U get(); }
interface Resolved extends A, B { Number get(); }
class C<X extends A & B & Resolved> {
    Number test(X x) { return x.get(); }
}
class Impl implements Resolved {
    public Number get() { return 7; }
}
public class Main {
    public static void main(String[] args) { System.out.println(new C<Impl>().test(new Impl())); }
}
"#,
        )],
        &["demo.C"],
    );
}

#[test]
fn override_equivalent_calls_compare_returns_with_the_erasure_without_a_target() {
    compare_class_files(
        "common-subsignature-without-target",
        &[(
            "demo/Main.java",
            r#"package demo;
interface A { <T> T get(); }
interface B { <U extends Number> U get(); }
interface Resolved extends A, B { Number get(); }
class C<X extends A & B & Resolved> {
    int test(X x) { x.get(); return x.get().intValue(); }
}
class Impl implements Resolved {
    public Number get() { return 7; }
}
public class Main {
    public static void main(String[] args) { System.out.println(new C<Impl>().test(new Impl())); }
}
"#,
        )],
        &["demo.C"],
    );
}

#[test]
fn conflicting_inherited_members_preserve_the_declaration_and_subclass_scopes() {
    compare_diagnostics(
        "inherited-member-clashes",
        &[(
            "A.java",
            r#"class A<X,T> {
    Object f(X x) { return null; }
    String f(T x) { return null; }
}
class B<T> extends A<T,T> {}
class Outer<X> {
    class Parent { void f(X x) {} }
    class Child<T> extends Parent { void f(String x) {} }
}
class Nested extends Outer<String>.Child<Integer> { Nested(Outer<String> o) { o.super(); } }
abstract class Parent<T> { abstract void f(T v); }
abstract class Middle<U extends CharSequence> extends Parent<String> { abstract void f(U x); }
abstract class Child extends Middle<String> {}
"#,
        )],
        &[],
    );
}

#[test]
fn erasure_clashes_recover_overload_choices_and_method_bodies() {
    compare_diagnostics(
        "clashing-overload-resolution",
        &[(
            "C.java",
            r#"class C<X,Y,Z> {
    Object m(X x) { return null; }
    String m(Y x) { return null; }
    Integer m(Z x) { return null; }
}
class Use {
    void test(C<String,String,String> all, C<Float,String,String> pair) {
        String a = all.m("");
        String b = pair.m("");
        Integer c = pair.m("");
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn overrides_substitute_class_arguments_in_method_bounds() {
    let library = r#"package demo;
class Parent<A> {
    <Q extends A> String gate(Q value) { return "parent"; }
}
class Child extends Parent<CharSequence> {
    @Override <S extends CharSequence> String gate(S value) { return "child"; }
    String gate(Integer value) { return "integer"; }
    String parent() { return super.<String>gate(""); }
}"#;
    let main = r#"package demo;
class Main {
    public static void main(String[] args) {
        Child child = new Child();
        Parent<CharSequence> parent = child;
        System.out.println(child.<String>gate(""));
        System.out.println(parent.gate(""));
        System.out.println(child.parent());
        System.out.println(child.gate(17));
    }
}"#;
    let workspace = Workspace::new("generic-bound-overrides");
    fs::write(workspace.0.join("Library.java"), library).unwrap();
    fs::write(workspace.0.join("Main.java"), main).unwrap();
    for (name, binary) in [("source", false), ("binary", true)] {
        let out = workspace.0.join(name);
        fs::create_dir(&out).unwrap();
        if binary {
            common::success(common::jdk("javac").current_dir(&workspace.0).args([
                "--release",
                "21",
                "-d",
                name,
                "Library.java",
            ]));
        }
        let mut compile = ravac();
        compile
            .current_dir(&workspace.0)
            .args(["-cp", name, "-d", name, "Main.java"]);
        if !binary {
            compile.arg("Library.java");
        }
        common::success(&mut compile);
        assert_eq!(
            common::execute(&out).stdout,
            b"child\nchild\nparent\ninteger\n"
        );
    }
}

#[test]
fn forbidden_override_preserves_the_declared_return_type_during_attribution() {
    compare_diagnostics(
        "final-override-body",
        &[(
            "Child.java",
            r#"class Grandparent { Number value() { return null; } }
class Parent extends Grandparent { final Integer value() { return null; } }
class Child extends Parent {
    void before() { value().unknown(); }
    @Override String value() { return null; }
    void after() { value().unknown(); }
}
class Private extends Parent {
    @Override private Integer value() { return null; }
}"#,
        )],
        &[],
    );
}

#[test]
fn incompatible_throws_preserves_body_attribution() {
    compare_diagnostics(
        "override-throws-body",
        &[(
            "Parent.java",
            r#"interface Parent<T> { T value(); }
class Child implements Parent<Number> {
    @Override public Integer value() throws Exception { return "bad"; }
    Parent<String> nested = new Parent<>() {
        @Override public String value() throws Exception { return 42; }
    };
}
class Base { public final Long value() { return null; } }
class Multiple extends Base implements Parent<Number> {
    @Override public Integer value() throws Exception { return "bad"; }
}"#,
        )],
        &[],
    );
}

#[test]
fn covariant_overrides_below_abstract_declarations_implement_interfaces() {
    compare_class_files(
        "covariant-override-below-abstract",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
abstract class Unmodifiable<E> implements Iterator<E> {
    public final void remove() { throw new UnsupportedOperationException(); }
}
interface SortedIterable<T> extends Iterable<T> { Iterator<T> iterator(); }
interface SortedBag<E> extends Collection<E>, SortedIterable<E> { Iterator<E> iterator(); }
abstract class Immutable<E> extends AbstractCollection<E> {
    public abstract Unmodifiable<E> iterator();
}
abstract class Bag<E> extends Immutable<E> {
    public final Unmodifiable<E> iterator() {
        return new Unmodifiable<E>() {
            public boolean hasNext() { return false; }
            public E next() { throw new NoSuchElementException(); }
        };
    }
    public int size() { return 0; }
}
abstract class SortedImmutableBag<E> extends Bag<E> implements SortedBag<E> {}
final class Descending<E> extends SortedImmutableBag<E> {}
public class Main {
    public static void main(String[] args) {
        SortedBag<String> bag = new Descending<>();
        SortedIterable<String> it = bag;
        System.out.println(bag.iterator().hasNext() + " " + it.iterator().getClass().getName());
    }
}"#,
        )],
        &["demo.Descending", "demo.SortedImmutableBag", "demo.Bag"],
    );
}

#[test]
fn sealed_hierarchies_are_checked_like_javacs_attr() {
    let cases: &[&[(&str, &str)]] = &[
        &[(
            "X.java",
            "public class X { void m() { new Y() {}; class L extends Y {} } }\nsealed class Y {}\nfinal class Z extends Y {}\n",
        )],
        &[(
            "X.java",
            "public class X {}\nnon-sealed class Y extends X {}\n",
        )],
        &[(
            "X.java",
            "public class X {\n  sealed interface Foo permits A {}\n  class A implements Foo {}\n  final class B implements Foo {}\n  sealed interface Bar permits C {}\n  interface C extends Bar {}\n}\n",
        )],
        &[(
            "p1/X.java",
            "package p1;\nsealed class X {\n\tsealed class Y extends X {}\n\tfinal class Z {}\n}\n",
        )],
        &[
            (
                "p1/X.java",
                "package p1;\npublic sealed class X permits Y, p2.Y {}\nfinal class Y extends X {}\n",
            ),
            (
                "p2/Y.java",
                "package p2;\npublic final class Y extends p1.X {}\n",
            ),
        ],
        &[
            (
                "p1/X.java",
                "package p1;\npublic sealed class X permits Y {}\nfinal class Y extends X {}\n",
            ),
            (
                "p2/Y.java",
                "package p2;\npublic final class Y extends p1.X {}\n",
            ),
        ],
        &[
            ("module-info.java", "module m {}\n"),
            (
                "p1/X.java",
                "package p1;\npublic sealed class X permits p2.Y {}\n",
            ),
            (
                "p2/Y.java",
                "package p2;\npublic final class Y extends p1.X {}\n",
            ),
        ],
        &[(
            "p1/A.java",
            "package p1;\npublic sealed class A permits B, A, Z, D, B {}\nfinal class B extends A {}\nclass Z {}\nclass D extends A {}\nsealed class H extends I permits I {}\nclass I {}\nsealed interface W permits Q {}\ninterface Q extends W {}\n",
        )],
        &[(
            "p1/X.java",
            "package p1;\nsealed class A {}\npublic class X { void foo() { class Y extends A {} } }\n",
        )],
    ];
    for (i, sources) in cases.iter().enumerate() {
        compare_diagnostics(&format!("sealed-attr-{i}"), sources, &[]);
    }
}

#[test]
fn wildcards_bounded_by_the_formal_bound_override_unbounded_ones() {
    compare_diagnostics(
        "wildcard-formal-bound-override",
        &[(
            "Z.java",
            r#"import java.util.List;
interface I<R> {}
class X2<T extends I> { void method(X2<?> that) {} void n(List<? extends X2<?>> l) {} }
class Y2<T extends I> extends X2<T> {
	@Override void method(X2<? extends I> that) {}
	void n(List<? extends X2<? extends I>> l) {}
}
class P<T extends Number> { void m(P<?> p) {} void k(P<? extends Number> p) {} }
class Q extends P<Integer> { void m(P<? extends Number> p) {} void k(P<?> p) {} }
class R<T extends Comparable<T>> { void m(R<?> r) {} }
class S2<T extends Comparable<T>> extends R<T> { void m(R<? extends Comparable<?>> r) {} }
class U<T extends Comparable<T>> { void m(U<?> r) {} void n(U<? extends Comparable<String>> r) {} }
class V<T extends Comparable<T>> extends U<T> { void n(U<?> r) {} }
class W<T extends Number> { void m(W<? extends Integer> w) {} }
class W2 extends W<Integer> { void m(W<?> w) {} }"#,
        )],
        &[],
    );
}

#[test]
fn generic_constructors_do_not_clash_with_superclass_constructors() {
    let output = compare_program(
        "generic-constructor-no-clash",
        r#"package demo;
        class Main {
            static abstract class Base<T> {
                final Class<?> type;
                protected Base(Class<?> type) { this.type = type; }
            }
            static abstract class Typed<T> extends Base<T> {
                protected Typed(Class<T> type) { super(type); }
                protected Typed(Typed<?> other) { super(other.type); }
            }
            static class Text extends Typed<String> {
                Text() { super(String.class); }
            }
            public static void main(String[] args) {
                System.out.println(new Text().type.getSimpleName());
            }
        }"#,
    );
    assert_eq!(output, b"String\n");
}

#[test]
fn static_methods_clash_with_instance_methods_of_the_same_erasure() {
    let source = r#"class A {
    void b(Y<Integer> y) {}
    static void d(Y<Integer> y) {}
}
class B extends A {
    static void b(Y<String> y) {}
    static void d(Y<String> y) {}
}
class Y<T> {}
"#;
    let diagnostics = compare_diagnostics("static-hide-clash", &[("A.java", source)], &[]);
    assert_eq!(diagnostics.matches("name.clash.same.erasure.no.hide").count(), 2);
}

#[test]
fn members_come_from_the_first_supertype_in_declaration_order() {
    let diagnostics = compare_diagnostics(
        "raw-interface-first",
        &[(
            "X.java",
            r#"import java.util.*;
            public abstract class X<T0> implements Collection, I<T0> {
                void foo() { this.add(new Object()); String s = iterator().next(); }
            }
            interface I<T1> extends Collection<String> {}
            abstract class Y implements I<String>, Collection {
                void foo() { this.add(new Object()); String s = iterator().next(); }
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
    assert_eq!(diagnostics.matches("compiler.err").count(), 4);
}

#[test]
fn record_components_cannot_be_named_like_object_methods() {
    let diagnostics = compare_diagnostics(
        "record-object-method-components",
        &[("X.java", "record X(int clone, int wait, int hashCode, String name) {}")],
        &["-XDrawDiagnostics"],
    );
    assert_eq!(
        diagnostics
            .matches("compiler.err.illegal.record.component.name")
            .count(),
        3
    );
}

#[test]
fn inherited_implementation_problems_follow_javac_member_order() {
    let diagnostics = compare_diagnostics(
        "implementation-member-order",
        &[(
            "A.java",
            "interface I { int finalize(); float hashCode(); }\n\
             interface J extends I {}\n\
             abstract class A implements J {}\n",
        )],
        &["-XDrawDiagnostics"],
    );
    assert!(diagnostics.contains("compiler.misc.cant.implement: hashCode()"));
}

#[test]
fn nearer_superclasses_are_checked_before_methods_behind_another_package() {
    let diagnostics = compare_diagnostics(
        "override-hidden-package-order",
        &[
            ("p1/A.java", "package p1;\npublic class A {\n\tvoid foo() {}\n}\n"),
            (
                "p1/B.java",
                "package p1;\npublic class B extends p2.C {\n\t@Override public int foo() { return 0; }\n}\n",
            ),
            (
                "p2/C.java",
                "package p2;\npublic class C extends p1.A {\n\tpublic static int foo() { return 1; }\n}\n",
            ),
        ],
        &["-XDrawDiagnostics"],
    );
    assert!(diagnostics.contains("compiler.err.override.meth"));
    assert!(diagnostics.contains("compiler.err.method.does.not.override.superclass"));
}

#[test]
fn anonymous_class_implementation_problems_precede_its_bodies() {
    compare_diagnostics(
        "anonymous-implementation-order",
        &[(
            "X.java",
            r#"class X {
    interface I { void foo(); void blah(); int doo(); }
    I i = new I() {
        public void foo() { super.foo(); }
        private int doo() { return 0; }
    };
}"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn implicit_record_accessors_warn_about_unchecked_overrides() {
    let source = r#"public class X {
    interface Foo {}
    interface A { <T extends Foo> Class<T> clazz(); }
    record AA<T extends Foo>(Class<T> clazz) implements A {}
}"#;
    let diagnostics = compare_diagnostics(
        "record-accessor-unchecked-override",
        &[("X.java", source)],
        &["-XDrawDiagnostics", "-Xlint:unchecked"],
    );
    assert!(diagnostics.contains("compiler.warn.override.unchecked.ret"));
    compare_diagnostics(
        "record-accessor-unchecked-note",
        &[("X.java", source)],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn abstract_and_default_methods_are_checked_in_closure_order() {
    compare_diagnostics(
        "override-closure-order",
        &[(
            "X.java",
            r#"interface Interface { void foo() throws CloneNotSupportedException, InterruptedException; }
            abstract class A1 { public abstract void foo() throws ClassNotFoundException, CloneNotSupportedException; }
            abstract class A2 extends A1 implements Interface {}
            class All extends A2 {
                @Override public void foo() throws ClassNotFoundException, CloneNotSupportedException, InterruptedException {}
            }
            interface I1 { default String value1() { return null; } }
            interface I2 { String value1(); }
            interface Z1 { default String value1() { return null; } }
            abstract class C2 implements I1 {}
            abstract class D3 extends C2 implements I2 { public Object value1() { return this; } }
            abstract class E2 implements Z1 {}
            abstract class E3 extends E2 implements I2 { public Object value1() { return this; } }
            "#,
        )],
        &[],
    );
}

#[test]
fn inherited_class_method_overrides_a_narrower_default_after_erasure() {
    let source = r#"package demo;
        class Main {
            interface Node {}
            interface Primitive<T extends Primitive<T>> extends Node {
                default T child() { throw new IndexOutOfBoundsException(); }
            }
            static class Base<T extends Node> {
                public T child() { return null; }
            }
            abstract static class Branch<T extends Primitive<T>>
                    extends Base<T> implements Primitive<T> {}
            static class Leaf extends Branch<Leaf> {}
            public static void main(String[] args) {
                Primitive<Leaf> node = new Leaf();
                System.out.println(node.child());
            }
        }"#;
    compare_class_files(
        "default-class-bridge-bytecode",
        &[("demo/Main.java", source)],
        &["demo.Main$Branch", "demo.Main$Leaf"],
    );
}

#[test]
fn erased_parameter_match_alone_does_not_satisfy_override() {
    compare_diagnostics(
        "override-erasure-clash",
        &[(
            "A.java",
            r#"import java.util.List;
class A {
    void f(List<String> value) {}
    <T extends Number> void g() {}
}
class B extends A {
    @Override void f(List<Integer> value) {}
    @Override <T extends CharSequence> void g() {}
}
class C extends A {
    @Override void f(List value) {}
    @Override <S extends Number> void g() {}
}"#,
        )],
        &[],
    );
}

#[test]
fn super_wildcard_at_the_formal_upper_bound_matches_the_exact_override() {
    let source = r#"package demo;
import java.util.List;
class Main {
    interface Source<T> { void subscribe(List<? super T> values); }
    static class Box<T extends Number> {}
    interface Handler { void accept(Box<Number> box); }
    static class Impl implements Handler {
        @Override public void accept(Box<? super Number> box) {
            System.out.println("bounded");
        }
    }
    public static void main(String[] args) {
        Source<Object> source = new Source<Object>() {
            @Override public void subscribe(List<Object> values) {
                System.out.println(values.get(0));
            }
        };
        source.subscribe(List.of("object"));
        Handler handler = new Impl();
        handler.accept(new Box<>());
    }
}"#;
    assert_eq!(compare_program("super-bound-override", source), b"object\nbounded\n");

    let bad = r#"import java.util.List;
interface Source { void subscribe(List<? super String> values); }
class Bad implements Source {
    public void subscribe(List<String> values) {}
}"#;
    let errors = compare_diagnostics("super-bound-clash", &[("Bad.java", bad)], &[]);
    assert!(errors.contains("compiler.err.name.clash"), "{errors}");
}

#[test]
fn dependent_formal_bound_is_not_an_exact_wildcard_override() {
    let source = r#"import java.util.List;
class Box<U,T extends List<U>> {}
interface Source { void accept(Box<?,List<?>> value); }
class Bad implements Source {
    public void accept(Box<?,? super List<?>> value) {}
}"#;
    let errors = compare_diagnostics("dependent-super-clash", &[("Bad.java", source)], &[]);
    assert!(errors.contains("compiler.err.name.clash"), "{errors}");
}

#[test]
fn raw_supertypes_erase_every_interface_above_them() {
    for (body, valid) in [
        ("class Q implements X, G {}", true),
        ("class Q implements G, X {}", true),
        ("class P implements G {} class Q extends P implements X {}", true),
        ("class Q implements G<String>, X<Integer> {}", true),
        ("class Q implements G, X<Integer> {}", false),
        ("class Q implements G, N {}", false),
        ("class Q implements G<String>, X {}", false),
    ] {
        let source = format!(
            "interface X<A> {{}} interface N extends X<Integer> {{}} interface G<A> extends N {{}} {body}"
        );
        let raw = compare_diagnostics("raw-supertypes", &[("Q.java", &source)], &[]);
        assert_eq!(raw.is_empty(), valid, "{body}: {raw}");
    }
}
