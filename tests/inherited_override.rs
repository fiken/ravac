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
