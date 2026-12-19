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
fn invalid_parent_keeps_independent_constructor_errors() {
    compare_diagnostics(
        "invalid-parent-constructor",
        &[(
            "Q.java",
            r#"class Q<T> extends T {
    Q() { super(1); int n = "x"; }
    Q(int n) { super(unknown); }
    Q(long n) { super(missing()); }
}
class I<T> implements T { I() { super(1); } }
@interface A extends int[], Runnable {}
@interface B extends Runnable, int[] {}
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
fn interface_fields_have_static_type_scope() {
    compare_diagnostics(
        "interface-field-type-scope",
        &[(
            "I.java",
            r#"interface I<T> {
    java.util.List<? extends T[]> list = null;
    T[] array = null;
    T get();
    default T first(T x) { return x; }
    <T> T id(T x);
}
"#,
        )],
        &[],
    );
    compare_diagnostics(
        "interface-field-initializer-type-scope",
        &[(
            "I.java",
            "interface I<String> { Object value = (String) null; Class<?> c = String.class; }",
        )],
        &[],
    );
    compare_diagnostics(
        "interface-field-value-receivers",
        &[(
            "I.java",
            r#"import java.util.function.*;
interface I<T> {
    String T = "";
    IntSupplier method = T::length;
    int length = T.length();
    Function<String, IntSupplier> lambda = T -> T::length;
}"#,
        )],
        &[],
    );
    compare_diagnostics(
        "interface-field-type-receivers",
        &[(
            "I.java",
            r#"interface I<String> {
    java.util.function.Function<Object, java.lang.String> f = String::valueOf;
    Object x = String.valueOf(1);
}"#,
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
fn missing_members_use_the_captured_upper_bound() {
    let sources = &[(
        "Main.java",
        r#"import java.util.List;
class Main<T extends List<?>, U extends T, V extends Number & Runnable> {
    interface Box<X> { X get(); }
    <X> X read(Box<? super X> x) { return null; }
    void test(Box<? extends T> list, Box<U> chain, Box<? super String> string,
              Box<V> both, Box<? extends int[]> array, U named, Box<?> a, Box<?> b) {
        read(string).absent(0);
        list.get().<String>absent(a.get(), b.get());
        int i = chain.get().absent;
        both.get().absent();
        int j = both.get().absent;
        named.absent();
        array.get().absent();
        int k = array.get().absent;
        int[] copy = array.get().clone();
    }
}"#,
    )];
    for flags in [&[][..], &["--diags=formatterOptions=simpleNames"][..]] {
        compare_diagnostics("capture-member-site", sources, flags);
    }
}

#[test]
fn array_members_are_accessible_through_capture_bounds() {
    let program = r#"package demo;
public class Main {
    record Box<T>(T value) {}
    static int copies(Box<? extends String[]> strings, Box<? extends int[]> ints) {
        String[] s = (String[]) strings.value().clone();
        int[] i = (int[]) ints.value().clone();
        return s.length + i[0] + strings.value().length + ints.value().length;
    }
    public static void main(String[] args) {
        System.out.println(copies(new Box<>(new String[]{"a","b"}), new Box<>(new int[]{4})));
    }
}"#;
    assert_eq!(
        common::compare_program("capture-array-members", program),
        b"9\n"
    );
    compare_diagnostics(
        "capture-hidden-array",
        &[
            (
                "api/Factory.java",
                r#"package api;
class Hidden {}
public class Factory {
    public interface Box<T> { T get(); }
    public static Box<? extends Hidden[]> box() { return null; }
}"#,
            ),
            (
                "Client.java",
                r#"class Client {
    void use() {
        Object o = api.Factory.box().get().clone();
        int h = api.Factory.box().get().hashCode();
        int n = api.Factory.box().get().length;
    }
}"#,
            ),
        ],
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
fn casts_through_recursive_wildcard_bounds() {
    let program = r#"package demo;
class Main {
    interface Value<T extends Comparable<? extends T>> { T get(); }
    static <T extends Comparable<? super T>> Integer lower(T value) { return (Integer) value; }
    static <T extends Comparable<? extends T> & java.io.Serializable> Integer upper(T value) {
        return (Integer) value;
    }
    static Integer captured(Value<?> source) { return (Integer) source.get(); }
    public static void main(String[] args) {
        Value<Integer> three = () -> 3;
        System.out.println(lower(1) + upper(2) + captured(three));
    }
}"#;
    assert_eq!(common::compare_program("recursive-casts", program), b"6\n");

    let diagnostics = compare_diagnostics(
        "disjoint-recursive-casts",
        &[(
            "Bad.java",
            r#"import java.util.List;
class Bad {
    static class Base<X> {}
    static class Child<X> extends Base<List<X>> {}
    <T extends Comparable<String>> Integer fixed(T t) { return (Integer) t; }
    <T> Child<?> nested(Base<List<? extends T>> b) { return (Child<?>) b; }
}
interface I<X> {}
class A implements I<Integer> {}
class B implements I<A> {}
class C implements I<B> {}
class Shadow<T extends I<String>, U extends I<T>> {
    <T extends U> C cast(I<? extends T> value) { return (C) value; }
}"#,
        )],
        &[],
    );
    assert_eq!(
        diagnostics.matches("compiler.err.prob.found.req").count(),
        3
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

#[test]
fn dependent_wildcards_expose_methods_from_all_intersection_bounds() {
    let program = r#"package demo;
public class Main {
    interface Parent<R> { R left(); }
    interface Left<R> extends Parent<R> {}
    interface Right { int right(); }
    static class Base { int n = 3; }
    static class Half extends Base implements Parent<String> { public String left() { return "H"; } }
    static class Both extends Base implements Left<String>, Right {
        public String left() { return "L"; }
        public int right() { return 7; }
    }
    static class Pair<W extends Base & Left<String>, T extends W> {
        W w;
        T t;
        Pair(W w, T t) { this.w = w; this.t = t; }
    }
    static String read(Pair<? extends Base, ? extends Right> pair) {
        String s = pair.t.left();
        return s + pair.t.right() + pair.w.left() + pair.t.n;
    }
    static java.util.function.Supplier<String> reference(Pair<? extends Base, ? extends Right> pair) {
        return pair.t::left;
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Pair<Both,Both> pair = new Pair<>(new Both(), new Both());
        System.out.println(read(pair) + reference(pair).get());
        ((Pair)pair).t = new Half();
        System.out.println(reference(pair).get());
        ((Pair)pair).t = new Base();
        try { reference(pair); } catch (ClassCastException expected) { System.out.println("cast"); }
    }
}"#;
    assert_eq!(
        common::compare_program("dependent-capture-intersection", program),
        b"L7L3L\nH\ncast\n"
    );
    let invalid = program.replace("pair.t.left();", "pair.t.left(1);");
    compare_diagnostics("dependent-capture-arity", &[("Main.java", &invalid)], &[]);
    compare_diagnostics(
        "intersection-inherited-methods",
        &[(
            "Outer.java",
            r#"class Outer {
            interface I { private void helper() {} static void utility() {} }
            static class Base { private void hidden() {} static void visible() {} }
            <T extends Base & I> void f(T t) { t.helper(); t.utility(); t.hidden(); t.visible(); }
        }"#,
        )],
        &[],
    );
    compare_diagnostics(
        "intersection-inaccessible-declaring-type",
        &[
            (
                "p/Visible.java",
                "package p; interface Hidden { default String get() { return null; } } public interface Visible extends Hidden {}",
            ),
            (
                "Use.java",
                r#"class Use {
                interface Other {}
                static class Base {}
                static class Box<A extends Base & p.Visible,B extends A> { B b; }
                String call(Box<?,? extends Other> box) { return box.b.get(); }
                java.util.function.Supplier<String> ref(Box<?,? extends Other> box) { return box.b::get; }
            }"#,
            ),
        ],
        &[],
    );
}

#[test]
fn duplicate_type_parameters_keep_the_first_binding() {
    compare_diagnostics(
        "duplicate-type-parameters",
        &[(
            "C.java",
            r#"package pkg;
interface C<T,T> {
    interface Inner<U,U> {}
    static <A,A> void f(A x) { class Local<B,B> {} }
}
class D<X extends Number,X extends Runnable> {
    D<Integer,Runnable> field;
    X value;
    Integer n() { return field.value; }
    <R extends Number,R extends Runnable> R first(R x) { return x; }
    Integer m() { return this.<Integer,Runnable>first(1); }
    <B,B> D() {}
    Number n(X x) { return x; }
    Runnable r(X x) { return x; }
}
"#,
        )],
        &[],
    );
}

#[test]
fn scoped_type_variable_fields_use_inherited_members() {
    let program = r#"package demo;
public class Main {
    interface Values { int n = 19; Integer other = 5; }
    static class Base { private static final int n = 37; }
    static class Both extends Base implements Values {}
    static <T extends Base & Values> String read(T x) {
        switch (x.other + 14) {
            case T.n: return T.n + ":" + x.n;
            default: return "missing";
        }
    }
    public static void main(String[] args) { System.out.println(read(new Both())); }
}"#;
    assert_eq!(
        common::compare_program("bound-field-constants", program),
        b"19:19\n"
    );
    compare_diagnostics(
        "private-bound-members",
        &[(
            "A.java",
            r#"class A<T extends A<T>> {
        private static final int n = 7;
        private static void f(String s) {}
        static void f(Object o) {}
        T value;
        String text() { return "" + T.n; }
        int select(int i) { switch(i) { case T.n: return 1; default: return 0; } }
        void methods(String T) { T.missing(); value.f(""); }
        void method() { T.f(""); }
    }"#,
        )],
        &[],
    );
}

#[test]
fn array_bounds_are_attributed_after_resolving_their_elements() {
    let source = r#"import java.lang.annotation.*;
import java.util.List;
@Target(ElementType.TYPE_USE) @interface A {}
class Bounds<T> {
    class Cycle<X extends Y[], Y extends X[]> {}
    class Arrays<X extends T @A [][], Y extends Runnable & int[][]> {}
    <X extends List<@A String[]> @A []> void bad() { int i = ""; }
    <X extends List<String[]>, Y extends X> X good(Y value) { return value; }
}"#;
    compare_diagnostics("array_bounds", &[("Bounds.java", source)], &[]);
    compare_diagnostics(
        "repeated_bounds",
        &[(
            "Conflicts.java",
            "interface G<X> {} class Conflicts<T extends G<String> & G<Integer>, X extends int[]> {}",
        )],
        &[],
    );
    compare_diagnostics(
        "array_bound_recovery",
        &[(
            "Mixed.java",
            "import java.util.List; class Mixed<T extends List<?,?>[], U extends int[]> { Missing x; }",
        )],
        &["-XDshould-stop.at=FLOW"],
    );
}

#[test]
fn erroneous_type_arguments_preserve_independent_errors() {
    compare_diagnostics(
        "type-argument-arity",
        &[(
            "Family.java",
            r#"class Family<T> {
    class Inner<U> {}
    static class Pair<A,B> { void take(A a) {} }
    static class Broken<T> extends Pair<T> {}
    static class Leaf<T> extends Broken<T> { void read() { take(unknown); } }
    Family<?,?>.Inner<String,Integer> bad;
    void f(Family<String> outer) {
        Object z = outer.new Inner<String,Integer>();
        java.util.List<java.util.Map<String>> items = null;
        items.unknown();
    }
}
"#,
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn type_variables_cannot_take_type_arguments() {
    compare_diagnostics(
        "parameterized-type-variable",
        &[(
            "Main.java",
            r#"class Main<T> {
    T<String> field;
    java.util.List<T<Integer>> nested;
    void f(Object x) {
        T<T<String>> local = null;
        ((T<String>) x).unknown();
    }
    Object make() { return new T<Missing>(missingValue); }
    java.util.function.Supplier<T> factory() { return T<String>::new; }
}
"#,
        )],
        &[],
    );
}

#[test]
fn class_comparison_with_variable_bounded_wildcard_relaxes_the_bound() {
    let diagnostics = compare_diagnostics(
        "capture-variable-bound-comparison",
        &[(
            "C.java",
            r#"import javax.xml.transform.Source;
import javax.xml.transform.dom.DOMSource;
class C<T extends Source> {
    boolean dom(Class<? extends T> c) { return DOMSource.class == c; }
    boolean string(Class<? extends T> c) { return String.class == c; }
}"#,
        )],
        &[],
    );
    assert_eq!(
        diagnostics
            .matches("compiler.err.incomparable.types")
            .count(),
        1
    );
}

#[test]
fn inherited_interface_conflicts_are_checked_for_every_class_in_attribution_order() {
    let source = r#"public class X extends SX<String> implements IX<Object> {}
class SX<T> extends TX<Thread> implements IX<T> {}
class TX<U> implements IX<U> {}
interface IX<V> {}
class Child extends Parent<Object> {}
abstract class Parent<T> extends Grandparent<T> implements IParent {}
interface IParent<T> extends IGrandparent<T> {}
abstract class Grandparent<T> implements IGrandparent<T> {}
interface IGrandparent<T> {}
"#;
    let diagnostics = compare_diagnostics("class-bound-conflicts", &[("X.java", source)], &[]);
    assert_eq!(diagnostics.matches("cant.inherit.diff.arg").count(), 4);
}

#[test]
fn intersection_casts_check_inherited_interface_arguments() {
    let diagnostics = compare_diagnostics(
        "intersection-cast-inherit",
        &[(
            "X.java",
            r#"public class X<T> implements MyComparable<T> {
                void m() {
                    int r = ((Comparable<Integer> & MyComparable) new X()).compareTo(1);
                }
                public int compareTo(T o) { return 0; }
            }
            interface MyComparable<T> extends Comparable<T> {}"#,
        )],
        &["-XDrawDiagnostics"],
    );
    assert!(diagnostics.contains("compiler.err.cant.inherit.diff.arg"));
}

#[test]
fn intersection_casts_are_checked_like_javac_check_intersection() {
    compare_diagnostics(
        "intersection-cast-bounds",
        &[(
            "X.java",
            r#"interface I { void doit(); default void doitalso() {} }
            interface J { void doit(); default void doitalso() {} }
            public class X {
                Object p = (int & I & J) () -> {};
                Object q = (I & X) () -> {};
                Object r = (I & J) () -> {};
                Object s = (I & java.lang.Object) () -> {};
                Object t = (I & J) null;
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn calls_on_type_variable_class_literals_are_erroneous_arguments() {
    compare_diagnostics(
        "type-variable-literal-call-argument",
        &[(
            "T.java",
            r#"class T<X> {
    void t() { System.out.println(X.class.getSimpleName()); }
}"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn intersection_bounds_inherit_object_members() {
    compare_diagnostics(
        "intersection-bound-object-clone",
        &[(
            "BaseType.java",
            r#"public interface BaseType {
    BaseType clone() throws CloneNotSupportedException;
}
interface SubType<T extends BaseType & java.io.Closeable> extends BaseType {}"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn private_members_through_captured_receivers_are_inaccessible_sites() {
    compare_diagnostics(
        "captured-private-access",
        &[(
            "CompilerBug.java",
            r#"public class CompilerBug {
                private void privateMethod() {}
                void packagePrivateMethod() {}
                private int privateInt = 0;
                protected int protectedInt = 0;
                <T extends CompilerBug> void test(T t) throws Exception {
                    getClass().newInstance().privateMethod();
                    getClass().newInstance().packagePrivateMethod();
                    getClass().newInstance().privateInt = 10;
                    getClass().newInstance().protectedInt = 10;
                    t.privateMethod();
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn private_members_through_uncaptured_field_qualifiers_report_access() {
    compare_diagnostics(
        "uncaptured-field-private-access",
        &[(
            "T6711619a.java",
            r#"class T6711619a {
                static class A { private A a; }
                static class B extends A { private B b; }
                static interface I { void i(); }
                static interface I1 { void i1(); }
                static class C<W extends B & I1, T extends W> { T t; W w; }
                static void test(C<? extends A, ? extends I> arg) {
                    A ta; B tb;
                    ta = arg.t.a;
                    tb = arg.w.b;
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn unbounded_wildcards_reach_supertypes_without_their_bound() {
    let diagnostics = compare_diagnostics(
        "unbounded-wildcard-supertypes",
        &[(
            "X.java",
            r#"class X {
    interface Own<T> extends Comparable<T> {}
    interface Num<T extends Number> extends Own<T> {}
    Object same(Object o) { return (Enum<?> & Comparable<?>) o; }
    Object below(Object o) { return (Num<?> & Comparable<?>) o; }
    Object bound(Object o) { return (Enum<?> & Comparable<? extends Enum<?>>) o; }
    <T extends Enum<?> & Comparable<?>> void variable() {}
    Object wrong(Object o) { return (Num<?> & Own<? super Integer>) o; }
}"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("cant.inherit.diff.arg").count(), 1);
}

#[test]
fn inherited_wildcards_are_compared_and_printed_as_written() {
    let diagnostics = compare_diagnostics(
        "inherited-wildcards-as-written",
        &[(
            "X.java",
            r#"import java.util.*;
class X {
    interface L<T> extends Comparable<List<T>> {}
    interface N<T extends Number> extends Comparable<T> {}
    interface P<A, B> {}
    interface Q<A> extends P<A, String> {}
    interface R<A extends Number, B> extends P<A, B> {}
    static class C<T extends Integer> implements N<T> { public int compareTo(T t) { return 0; } }
    Object nested(Object o) { return (Comparable<?> & L<?>) o; }
    Object explicit(Object o) { return (P<? extends Object, Integer> & Q<?>) o; }
    Object third(Object o) { return (Enum<?> & Comparable<? extends Enum<?>> & L<?>) o; }
    Object superclass(Object o) { return (C<?> & Comparable<Integer>) o; }
    Object bound(Object o) { return (C<?> & Comparable<? extends Number>) o; }
    Object mixed(Object o) { return (R<?, ?> & P<? extends Number, ?>) o; }
    <T extends L<?> & Comparable<?>> void variable() {}
}"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("cant.inherit.diff.arg").count(), 5);
}

#[test]
fn wildcards_in_the_bounds_of_type_arguments_have_checked_formals() {
    let diagnostics = compare_diagnostics(
        "checked-bounds-of-type-arguments",
        &[(
            "X.java",
            r#"class X {
    interface SelfBound<S extends SelfBound<S, T>, T> {}
    static class Test<V extends SelfBound<? extends Y, ?>, Y> {}
    static class Bug<A extends SelfBound<?, A>> { Object o = new Test<A, SelfBound<?, A>>(); }
    static <A extends SelfBound<?, A>> void method(A arg) {
        Object o = new Test<A, SelfBound<?, A>>();
        SelfBound<? extends SelfBound<?, A>, ?> v = arg;
    }
    static class Super<A extends SelfBound<?, A>> extends Test<A, SelfBound<?, A>> {}
    static <B extends A, A extends SelfBound<?, A>> Test<B, SelfBound<?, A>> through(B b) { return null; }
    interface Second<S, T extends Second<S, T>> {}
    static class Te<V extends Second<V, ? extends Y>, Y> {}
    static <A extends Second<A, ?>> void second(A p) { Te<A, Second<A, ?>> v = null; }
    interface Both<S extends Both<S, T>, T extends S> {}
    static <A extends Both<A, ?>> void both(A p) { Both<A, ? extends A> v = p; }
    static <A extends SelfBound<?, A>> void wrong(A p) { Test<A, String> v = null; }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err").count(), 1);
}

#[test]
fn unresolved_members_of_type_variables_do_not_gain_object_errors() {
    for (name, source) in [
        ("missing", "class X<T> { T.Missing<String> member; }"),
        ("base", "class X<T> extends T.Missing<String> { X(Outer o) { o.super(); } }"),
        ("inner", "class X<T extends Outer> extends T.Inner<String> {}"),
        ("argument", "class X<T extends Outer> implements Base<T.Inner<String>> {}"),
    ] {
        let source = format!("class Outer {{ class Inner<T> {{}} }}\nclass Base<T> {{}}\n{source}");
        compare_diagnostics(
            &format!("variable-member-{name}"),
            &[("X.java", &source)],
            &[],
        );
    }
}

#[test]
fn missing_type_arguments_in_an_invalid_superclass_allow_body_diagnostics() {
    let errors = compare_diagnostics(
        "invalid-base-with-missing-argument",
        &[("X.java", r#"class Base<T> {}
class X extends Base<String, Missing> {
    void f() { super.toString(); }
}"#)],
        &[],
    );
    assert!(errors.contains("kindname.variable, super"));
}

#[test]
fn bad_arity_inside_a_type_argument_preserves_inherited_members() {
    compare_diagnostics(
        "invalid-nested-base-argument",
        &[("X.java", r#"class Outer { static class Plain {} }
class Base<T> { int n; void f() {} }
class X extends Base<Outer.Plain<Missing>> {
    @Override public void f() { super.f(); }
    int x = n;
}"#)],
        &[],
    );
}

#[test]
fn invalid_qualified_base_does_not_check_object_constructors() {
    compare_diagnostics(
        "invalid-qualified-super",
        &[("E.java", "class E<T> extends T.A<Missing> { E() { super(1); } }")],
        &[],
    );
}

#[test]
fn missing_base_with_badly_formed_argument_skips_constructor_lookup() {
    compare_diagnostics(
        "missing-base-nested-arity",
        &[("X.java", "class X extends Unknown<String<Missing>> { X(){ super(1); } }")],
        &[],
    );
}

#[test]
fn malformed_inner_types_report_the_failed_selection_once() {
    for (case, source) in [
        ("raw", "class X<T> { class Inner {} class Y extends X.Inner<Missing<T>> {} }"),
        ("qualifier", "class X { class Inner {} interface Y extends X<String>.Inner<Integer> {} }"),
        ("kind", "class X { class Inner<T> {} interface Y extends X.Inner<Missing> {} }"),
    ] {
        compare_diagnostics(
            &format!("invalid-inner-{case}"),
            &[("X.java", source)],
            &[],
        );
    }
}

#[test]
fn missing_members_in_supertypes_require_the_unfinished_class_hierarchy() {
    for (name, source) in [
        ("nested", "class X implements X.Missing1<X.Missing2<X.Missing3>> {}"),
        ("multiple", "class X implements X.First, X.Second {}"),
        ("dollar", "class X$Y implements X$Y.Missing {}"),
        ("local", "class Outer { void f() { class X implements X.Missing {} } }"),
        ("unrelated", "class X extends X.Missing<Other> {}"),
    ] {
        let errors = compare_diagnostics(
            &format!("incomplete-hierarchy-{name}"),
            &[("X.java", source)],
            &[],
        );
        assert_eq!(errors.matches("compiler.err.cyclic.inheritance").count(), 1);
    }
}

#[test]
fn headers_of_static_classes_in_a_local_class_see_its_type_parameters() {
    common::compare_class_files("static-header-in-local-class", &[("demo/Main.java", r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<T> { T value; }
    public static void main(String[] args) {
        class Local<A extends Number> {
            static class Second extends First { }
            static class First extends Box<A> { Object get() { return value; } }
            static class Bounded<C extends List<A>> { C value; }
            interface Nested extends Supplier<A> { }
            class Inner<D> { static class Third extends Box<D> { } }
            record Unit() implements Comparable<Unit>, Predicate<Box<A>> { public int compareTo(Unit u) { return 0; } public boolean test(Box box) { return true; } }
        }
        new Local<Integer>();
        new Object() { class Inner<D> { static class Third extends Box<D> { } } };
    }
}"#)], &["demo/Main", "demo/Main$1Local", "demo/Main$1Local$Inner$Third", "demo/Main$1$Inner$Third", "demo/Main$1Local$First", "demo/Main$1Local$Bounded", "demo/Main$1Local$Nested"]);
    for member in [
        "static class Nested { A value; }",
        "static class Nested { static class Deep extends ArrayList<A> { } }",
        "class Nested { static class Deep extends ArrayList<A> { } }",
        "record Nested(A value) { }",
        "static void nested(A value) { }",
    ] {
        let source = format!("import java.util.*; class Main {{ void test() {{ class Local<A> {{ {member} }} }} }}");
        let errors = compare_diagnostics("static-local-type-variable", &[("Main.java", &source)], &[]);
        assert!(errors.contains("non-static.cant.be.ref"), "{errors}");
    }
}
