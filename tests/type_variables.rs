mod common;

use common::compare_diagnostics;

#[test]
fn type_variables_where_javac_requires_a_class() {
    compare_diagnostics(
        "type-variable-class-required",
        &[(
            "Main.java",
            r#"class Main<T extends Exception> {
    abstract class Sub<E extends Sub<E>> extends E {}
    abstract class Impl<E extends Runnable> implements E {}
    Class<?> c = T.class;
    Class<?> a = T[].class;
    T make() { return new T(); }
    T diamond() { return new T<>(); }
    Object array() { return new T[2]; }
    void run() {
        try { throw new RuntimeException(); } catch (T e) {}
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn class_type_variables_in_static_contexts_match_javac() {
    compare_diagnostics(
        "type-variable-static",
        &[(
            "Main.java",
            r#"class Main<T, U extends Number> {
    static T field = null;
    U.T member;
    <V extends Number> void m() { V.T local; }
    static class Nested implements Comparable<T> {
        public int compareTo(Object o) { return 0; }
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn supertypes_must_be_classes_or_interfaces() {
    compare_diagnostics(
        "supertype-kind",
        &[(
            "Main.java",
            r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class Main<T> extends Object @A [] [] implements T, int, java.util.List<T>[] {
    Main(int n) { super(n); }
}
interface I extends Runnable[], long[] {}
@interface Bad extends int[], Runnable {}
"#,
        )],
        &[],
    );
    compare_diagnostics(
        "unresolved-array-supertype",
        &[("Main.java", "class Main extends Missing[][] {}")],
        &[],
    );
}

#[test]
fn declaration_annotations_see_their_type_parameters() {
    let diagnostics = compare_diagnostics(
        "annotation-type-parameter",
        &[(
            "G.java",
            r#"@interface A { Class<?> value(); } class T {}
@A(T.class) class G<T> {}
@A(T[][].class) interface I<T> {}
@A(T.class) record R<T>(T value) {}
class C {
    @A(T.class) static class N<T> {}
    @A(T[].class) static <T> void m() {}
    @A(T.class) <T> C(T t) {}
    @A(String.class) <String> void n() {}
    void local() { @A(T.class) class L<T> {} @A(T.class) class Next {} }
}
"#,
        )],
        &[],
    );
    assert_eq!(
        diagnostics
            .matches("compiler.err.type.var.cant.be.deref")
            .count(),
        8
    );
    for (name, declaration) in [
        ("syntax", "@A(T.class,) class G<T> {}"),
        (
            "conditional",
            "class G<T> { @A(true ? T.class : T.class) int f; }",
        ),
        ("call", "class G<T> { @A(f(T.class)) int f; }"),
        (
            "bounds",
            "@A(T.class) class G<@Unknown T extends X> extends Y {}",
        ),
    ] {
        let source = format!("@interface A {{ Class<?> value(); }} {declaration}");
        compare_diagnostics(
            &format!("annotation-literal-{name}"),
            &[("G.java", &source)],
            &[],
        );
    }
    compare_diagnostics(
        "annotation-type-parameter-scope",
        &[(
            "G.java",
            r#"
@interface A { Class<?> value(); } class T {} class Base { static class N {} }
@A(T.N.class) class Bound<T extends Base> {}
@A(T.class) class G<U> {
    @A(T[].class) public <V> void m() {}
    <T> void other() {}
    @A(T.class) static void next() {}
}
"#,
        )],
        &[],
    );
}

#[test]
fn wildcard_bounds_are_captured_for_member_access_on_type_variables() {
    let program = r#"package demo;
import java.util.function.Supplier;
public class Main {
    static class Foo { String value() { return "foo"; } }
    static class Bar extends Foo { String value() { return "bar"; } }
    static class Box<T extends Foo> {
        T field;
        T get() { return field; }
    }
    static class SubBox<T extends Foo> extends Box<T> { }
    static <U extends SubBox<? super Bar>, V extends U> String use(V box) {
        box.field = new Bar();
        Foo f = box.get();
        Supplier<Foo> s = box::get;
        return box.field.value() + f.value() + s.get().value();
    }
    public static void main(String[] args) { System.out.println(use(new SubBox<Foo>())); }
}
"#;
    assert_eq!(
        common::compare_program("bounded-receiver-capture", program),
        b"barbarbar\n"
    );
    compare_diagnostics(
        "bounded-receiver-errors",
        &[(
            "Neg.java",
            r#"class Foo {} class Bar extends Foo {} class Box<T extends Foo> { T value; T get() { return value; } void set(T t) {} }
class Neg {
  <T extends Box<? super Bar>> void f(T t) {
    Bar b = t.get();
    Bar c = t.value;
    t.set(new Foo());
    t.value = new Foo();
    t.missing();
  }
}
"#,
        )],
        &[],
    );
}

#[test]
fn cast_bounds_of_captured_arguments_match_javac() {
    let diagnostics = compare_diagnostics(
        "capture-cast-bounds",
        &[(
            "C.java",
            r#"class C {
    static class D<T> {}
    static class B<T> {
        D<? extends B<T>> upper() { return null; }
        D<? super B<T>> lower() { return null; }
        D<B<T>> exact() { return null; }
    }
    static class Pair<A, B> {}
    static class Dup<T> extends Pair<T,T> {}
    static class Holder<T extends Number> { Dup<T> d; }
    boolean shared(Holder<?> h, Pair<String,Number> p) { return h.d == p; }
    interface I<T> {}
    static class L<T> implements I<T> {}
    interface R<T> extends I<T> {}
    static class H<T> { L<B<T>> get() { return null; } }
    <X extends H<?>> boolean side(X x, R<B<?>> r) { return x.get() == r; }
    <X extends B<?>> void unbounded(X x, D<B<Integer>> a, D<B<?>> b) {
        boolean valid = x.upper() == a && a != x.upper() && b == x.exact();
        boolean invalid = a == x.exact();
    }
    <X extends B<? extends Number>> void upper(X x, D<B<Integer>> a, D<B<? extends Number>> b) {
        boolean valid = a == x.upper();
        boolean invalid = x.lower() == b;
    }
    <X extends B<? super Number>> void lower(X x, D<B<String>> a, D<B<? super Number>> b) {
        boolean valid = x.upper() == a && x.lower() == b;
        boolean invalid = x.exact() == b;
    }
}"#,
        )],
        &[],
    );
    assert_eq!(
        diagnostics
            .matches("compiler.err.incomparable.types")
            .count(),
        5
    );
}

#[test]
fn reordered_interface_bounds_in_method_signatures() {
    compare_diagnostics(
        "reordered-method-bounds",
        &[(
            "Test.java",
            r#"interface I {}
interface J {}
interface K {}
class Test {
    <T extends I & J> Test(T x) {}
    <U extends J & I> Test(U x) {}
    <T extends I & J> void indirect(T[][] x) {}
    <U extends J & I> void indirect(U[][] x) {}
    <T extends I & J, V extends T> void chain(V x) {}
    <A extends J & I, B extends A> void chain(B x) {}
    <T extends I & J> void differing(T x) {}
    <U extends K & I> void differing(U x) {}
    <T extends I & J> void order(T x, int y) {}
    <U extends J & I> void order(int x, U y) {}
    <T extends Object & I & J> void implicitObject(T x) {}
    <U extends J & I> void implicitObject(U x) {}
    <T extends Object & I> void singleInterface(T x) {}
    <U extends I> void singleInterface(U x) {}
    <T extends J & K> void triple(T x) {}
    <U extends I & J> void triple(U x) {}
    <V extends J & I> void triple(V x) {}
}
enum E {
    ;
    <X extends I & J> E(X x) {}
    <Y extends J & I> E(Y y) {}
}"#,
        )],
        &[],
    );
}
