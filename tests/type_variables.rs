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
