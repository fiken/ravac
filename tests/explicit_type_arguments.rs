mod common;

use common::{compare_diagnostics, compare_program};

#[test]
fn explicit_constructor_type_arguments_compile_like_javac() {
    let output = compare_program(
        "explicit-constructor-types",
        r#"package demo;
        public class Main<X> {
            final String label;
            <A> Main(A a) { label = "main:" + a; }
            <A extends Number> Main(A a, int scale) { <A>this(a); }
            class Inner<Y> {
                <B> Inner(B b) { System.out.println(label + "/" + b); }
            }
            static class Sub extends Main<String> {
                <C> Sub(C c) { <C>super(c); }
            }
            enum E {
                A;
                final String s;
                <V> E(V v, int i) { s = v + ":" + i; }
                E() { <String>this("e", 0); }
            }
            static class Outside extends Main<String>.Inner<Integer> {
                Outside(Main<String> m) { m.<String>super("q"); }
            }
            public static void main(String[] args) {
                Main<String> m = new <Integer>Main<String>(1);
                System.out.println(m.label + " " + new <Long>Main<String>(2L, 3).label);
                System.out.println(new <String>Sub("s").label);
                m.new <Double>Inner<Float>(1.5);
                new Outside(m);
                Object anon = new <String>Main<Object>("a") {};
                System.out.println(((Main<?>) anon).label + " " + E.A.s);
            }
        }"#,
    );
    assert_eq!(
        output,
        b"main:1 main:2\nmain:s\nmain:1/1.5\nmain:1/q\nmain:a e:0\n"
    );
}

#[test]
fn explicit_constructor_type_argument_errors_match_javac() {
    compare_diagnostics(
        "explicit-constructor-type-errors",
        &[(
            "Main.java",
            r#"class Main<X> {
    <A> Main(A a) {}
    Main(int i) { <Integer>this(""); }
    void m() {
        new <Integer>Main<String>("");
        Main<String> d = new <String>Main<>("");
    }
}
class S extends Main<String> {
    <C> S() { <Integer>super(""); }
}
class Outer { class U { <B> U(B b) {} } }
class Q extends Outer.U {
    Q(Outer o) { o.<Integer>super(""); }
    Q(Outer o, int i) { o.super(1, 2); }
}
"#,
        )],
        &[],
    );
}

#[test]
fn array_creation_with_type_arguments_is_a_syntax_error() {
    compare_diagnostics(
        "explicit-array-type-arguments",
        &[(
            "Main.java",
            "class Main {\n    Object[] a = new <String, Missing.Type<Int>>Object[5];\n}\n",
        )],
        &[],
    );
}

#[test]
fn array_creation_reports_syntax_before_checking_the_element_type() {
    compare_diagnostics(
        "array-diamond-syntax",
        &[(
            "C.java",
            r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class C<T> {
    class Member<U> {}
    Object a = new C<String>.Member<>[][] {{}};
    Object b = new <Missing> C<> @A [1];
    Object c = new C<>[new C<>[1].length];
    Object d = new C<>[1]{};
    Object e = new C<>[];
    Object f = new C<>[][1];
    Object g = new C<>.Member<>[1];
    Object h = new C<String>.Missing<>[1];
    Object i = new <Missing> C<?> @A [1];
}"#,
        )],
        &[],
    );
}

#[test]
fn primitive_arrays_do_not_take_constructor_type_arguments() {
    compare_diagnostics(
        "primitive-array-constructor-type-arguments",
        &[(
            "C.java",
            r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class C {
    Object field = new <String> int[1];
    Object array = new <String> @A byte[]{};
    Object result() { return new <Missing> long[2]; }
    void use(Object x) {}
    void commas() { use(1 2 3); }
    void test() {
        use(new <String> double[2]);
        Object b = new <String> boolean[]{true};
        Object[] a = { new <String> float[1] };
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn construction_requires_exact_arguments_on_the_instantiated_class() {
    compare_diagnostics(
        "constructor-exact-arguments",
        &[(
            "C.java",
            r#"import java.util.List;
import java.util.function.Supplier;
class C<X> {
    class I<Y> {}
    interface J<Y> {}
    C() {}
    C(int x) {}
    C(Runnable r) {}
    void test() {
        new C<?>();
        new C<? super String>(missing);
        new C<?>(() -> {});
        new C<?>(this::test);
        new C<String>.I<? extends Number>();
        new C<?>() {};
        new J<?>() {};
        Supplier<?> bad = C<?>::new;
        Supplier<String> incompatible = C<String>::new;
        Object noTarget = C<?>::new;
        Object[] valid = new C<?>[1];
        new C<List<?>>();
        new C<?>.I<String>();
        Supplier<?> ok = C<List<?>>::new;
    }
}"#,
        )],
        &[],
    );
}
