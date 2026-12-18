mod common;

use common::*;

#[test]
fn rejected_overloads_follow_interface_lookup_phases() {
    use common::{Workspace, jdk, success};

    let hierarchy = r#"interface A { default void f(Character x) {} }
interface Clock { default void wait(String s) {} }
interface Timer extends Clock { default void wait(Byte b) {} }
interface X { void f(CharSequence x); }
interface Z { default void f(Byte x) {} }
class Base implements A { void f(Integer x) {} }
abstract class Mid extends Base implements X { void f(Short x) {} }"#;
    let client = (
        "P.java",
        "abstract class P extends Mid implements Z { void f(Double x) {} void test(Timer t) throws InterruptedException {f(); t.wait(new Object());} static <T extends Z & A> void intersection(T receiver){ receiver.f(); } }",
    );
    let source = compare_diagnostics(
        "default-overload-source",
        &[("Mid.java", hierarchy), client],
        &[],
    );
    assert!(source.contains("compiler.err.cant.apply.symbols"));
    let work = Workspace::new("default-overload-library");
    let mid = work.0.join("Mid.java");
    std::fs::write(&mid, hierarchy).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&work.0)
            .arg(mid),
    );
    assert_eq!(
        source,
        compare_diagnostics(
            "default-overload-binary",
            &[client],
            &["-cp", work.0.to_str().unwrap()]
        )
    );
}

#[test]
fn illegal_interface_super_and_static_calls_report_like_javac() {
    for body in [
        "interface Top { default void run(Object x) {} }
         interface Mid extends Top { default void run(Object x) {} }
         interface Side extends Top {}
         static class C implements Mid, Side {
             void f() { Side.super.run(this); Side.super.run(missing()); }
         }",
        "interface Top { default void run() {} }
         interface Mid extends Top { default void run() {} }
         static class C implements Top, Mid { void f() { Top.super.run(); } }",
        "interface Top { default void run() {} }
         interface Mid extends Top { default void run() {} }
         interface Side extends Top {}
         static abstract class A implements Mid {}
         static class C extends A implements Side { Runnable r() { return Side.super::run; } }",
        "interface I { boolean equals(Object o); }
         interface C extends I {
             default boolean eq(Object x) { return I.super.equals(x); }
             default java.util.function.Predicate<Object> ref() { return I.super::equals; }
         }",
        "interface I {}
         interface C extends I { default Object f() throws Exception { return I.super.clone(); } }",
        "interface I { static String s() {return null;} default String m(int i) {return null;} }
         interface J extends I { static void f() {
             String s = I.super.s(); int n = 1 + I.super.m(1).length();
             I.super.m(unknown); I.super.m(missing()); Object r = I.super::s;
         } }
         abstract static class C implements J { void f() { I.super.m(0); } }",
        "interface I { static String s() { return null; } default String d() { return null; } }
         static class P { P(Object o) {} }
         static class C extends P implements I {
             C() { super(I.super.s()); }
             C(int n) { super((java.util.function.Supplier<String>) I.super::s); }
             C(long n) { super((Object) I.super::d); }
         }",
        "interface I { static void s() {} }
         void f(I i) { I.s(); i.s(); }",
        "interface I { boolean equals(Object o); }
         abstract static class A implements I { public abstract boolean equals(Object x); }
         abstract static class B extends A {
             boolean eq(Object x) { return super.equals(x); }
             boolean bad() { return super.equals(missing()); }
             boolean badVariable() { return super.equals(unknown); }
             java.util.function.Predicate<Object> ref() { return super::equals; }
         }",
    ] {
        compare_diagnostics(
            "default-super",
            &[("Bad.java", &format!("class Bad {{ {body} }}"))],
            &[],
        );
    }
}

#[test]
fn default_method_beats_inherited_abstract_method_like_javac() {
    compare_program(
        "default-vs-abstract",
        r#"package demo;
        public class Main {
            interface A { default String m() { return "a"; } }
            static abstract class B { abstract public Object m(); }
            static abstract class C extends B implements A {
                int test() { return m().length(); }
            }
            public static void main(String[] args) {
                System.out.println(new C() { public String m() { return "abcd"; } }.test());
            }
        }
    "#,
    );
}

#[test]
fn conflicting_and_repeated_method_modifiers_match_javac() {
    for source in [
        "interface I { private private void m() {} }",
        "interface I { void m(); private abstract void m(); }",
        "interface I { abstract static void f() {} }",
        "interface I { private abstract void f(); private abstract void g() { missing(); } }",
        "interface I { private protected void f() {} private native final void g() {} }",
        "interface I { abstract default private void f() {} private public void g() {} }",
        "class C { private abstract void f(); private abstract void g() { missing(); } }",
        "interface I { private void f(); private abstract void g(); void m(); private void m() {} }",
    ] {
        compare_diagnostics("interface-method-modifiers", &[("Test.java", source)], &[]);
    }
}

#[test]
fn object_methods_implement_redeclared_interface_methods() {
    compare_class_files(
        "object-super-methods",
        &[(
            "demo/Main.java",
            r#"package demo;
interface Eq { boolean equals(Object o); default boolean equals(String s) { return true; } }
abstract class Base implements Eq {}
class Child extends Base {
    boolean same(Object o) { return super.equals(o); }
    boolean same(String s) { return super.equals(s); }
}
public class Main {
    public static void main(String[] args) {
        Child c = new Child();
        System.out.println(c.same(c));
        System.out.println(c.same(new Object()));
        System.out.println(c.same("x"));
    }
}"#,
        )],
        &["demo.Child"],
    );
}

#[test]
fn interface_super_calls_inherited_object_methods() {
    compare_program(
        "interface-super-object",
        r#"package demo;
import java.util.function.Predicate;
interface Parent {}
interface Eq { boolean equals(Object o); }
interface Child extends Parent, Eq {
    default Runnable action() {
        return () -> System.out.println(Parent.super.getClass() == Child.this.getClass());
    }
    default Predicate<Object> identity() { return Parent.super::equals; }
}
public class Main implements Child {
    public boolean equals(Object o) { return false; }
    public static void main(String[] args) {
        Main m = new Main();
        m.action().run();
        System.out.println(m.identity().test(m));
    }
}"#,
    );
}

#[test]
fn super_calls_pick_the_interface_method_that_overrides_the_others() {
    compare_diagnostics(
        "interface-override-super-calls",
        &[(
            "P.java",
            r#"interface I { void m(); }
interface J extends I { default void m() { System.out.print("J "); } }
interface K extends J { void m(); }
interface L extends K { default void m() { System.out.print("L "); } }
abstract class G implements I, J, K, L {}
abstract class G2 implements J, K {}
abstract class G3 implements K, J {}
abstract class G4 extends G2 implements L {}
class Q implements I, J { public void m() { J.super.m(); } }
public class P extends G {
	public void m() { super.m(); Runnable r = super::m; r.run(); }
	public static void main(String... args) { new P().m(); new Q().m(); }
}
class P2 extends G2 { public void m() { super.m(); } }
class P3 extends G3 { public void m() { super.m(); } }
class P4 extends G4 { public void m() { super.m(); } }
interface HasValue { void setReadOnly(boolean readOnly); }
interface HasValueAndElement extends HasValue { default void setReadOnly(boolean readOnly) {} }
abstract class AbstractField implements HasValueAndElement {}
abstract class CustomField extends AbstractField implements HasValue {}
class TestField extends CustomField { public void setReadOnly(boolean readOnly) { super.setReadOnly(readOnly); } }"#,
        )],
        &[],
    );
    let source = r#"package demo;
interface I { void m(); }
interface J extends I { default void m() { System.out.print("J "); } }
interface K extends J { void m(); }
interface L extends K { default void m() { System.out.print("L "); } }
abstract class G implements I, J, K, L {}
abstract class G2 implements J, K {}
abstract class G3 implements K, J {}
abstract class G4 extends G2 implements L {}
class Q implements I, J { public void m() { J.super.m(); } }
class P extends G {
	public void m() { super.m(); Runnable r = super::m; r.run(); }
	public static void main(String... args) { new P().m(); new Q().m(); }
}
class P4 extends G4 { public void m() { super.m(); } }
interface HasValue { void setReadOnly(boolean readOnly); }
interface HasValueAndElement extends HasValue { default void setReadOnly(boolean readOnly) {} }
abstract class AbstractField implements HasValueAndElement {}
abstract class CustomField extends AbstractField implements HasValue {}
class TestField extends CustomField { public void setReadOnly(boolean readOnly) { super.setReadOnly(readOnly); } }
public class Main { public static void main(String[] args) { P.main(); } }"#;
    assert_eq!(compare_program("interface-override-super-run", source), b"L L J ");
}

#[test]
fn inherited_default_overloads_can_coincide_after_substitution() {
    let errors = compare_diagnostics(
        "inherited-default-overloads",
        &[("X.java", r#"interface One<T, N extends Number> {
    void m(N n);
    default void m(T t) {}
}
interface Two<T, N extends Number> {
    default void m(N n) {}
    default void m(T t) {}
}
interface X extends One<Integer, Integer> {}
abstract class Y implements Two<Integer, Integer> {}
interface Distinct extends One<Integer, Double> {}
class Resolved implements Two<Integer, Integer> { public void m(Integer x) {} }"#)],
        &[],
    );
    assert!(errors.contains("compiler.misc.incompatible.abstract.default"));
    assert!(errors.contains("compiler.misc.incompatible.unrelated.defaults"));
}

#[test]
fn subclasses_inherit_unresolved_default_conflicts() {
    compare_diagnostics(
        "inherited-default-conflict",
        &[("X.java", r#"interface A { default void run() {} }
interface B { void run(); }
abstract class Parent implements A, B {}
abstract class X extends Parent {}
abstract class Resolved extends Parent { public void run() {} }"#)],
        &[],
    );
}

#[test]
fn inherited_unchecked_implementation_warns_in_subclasses() {
    let work = Workspace::new("inherited-unchecked");
    let parent = work.0.join("Parent.java");
    std::fs::write(&parent, r#"import java.util.List;
interface A { List<String> f(); }
interface B extends A {}
class Parent implements B { public List f() { return null; } }"#).unwrap();
    success(jdk("javac").arg("-d").arg(&work.0).arg(parent));
    let errors = compare_diagnostics(
        "inherited-unchecked-child",
        &[("Child.java", "class Child extends Parent {}\nclass GrandChild extends Child {}")],
        &["-Xlint:unchecked", "-Werror", "-cp", work.0.to_str().unwrap()],
    );
    assert!(errors.contains("compiler.err.warnings.and.werror"));
}

#[test]
fn a_specialized_default_does_not_implement_a_wider_parameter_at_its_declaration() {
    let source = r#"package demo;
interface I<T> { T convert(T value); }
interface Base<X extends CharSequence> extends I<CharSequence> {
    default X convert(X value) { return value; }
}
class Child implements Base<CharSequence> {
    public CharSequence convert(CharSequence value) { return "child"; }
}
class Main {
    public static void main(String[] args) {
        I<CharSequence> i = new Child();
        System.out.println(i.convert("test"));
        for (var m : Base.class.getDeclaredMethods()) {
            if (m.isBridge()) throw new AssertionError(m);
        }
    }
}"#;
    assert_eq!(compare_program("specialized-default", source), b"child\n");
    let missing = source.replace(
        "public CharSequence convert(CharSequence value) { return \"child\"; }",
        "",
    );
    let errors = compare_diagnostics("specialized-default-missing", &[("Main.java", &missing)], &[]);
    assert!(errors.contains("compiler.err.does.not.override.abstract"));
}

/// javac takes the two types from a map ordered by identity hash codes.
fn sort_incompatible_types(diagnostics: &str) -> String {
    const ERROR: &str = "compiler.err.types.incompatible: ";
    let line = |line: &str| {
        let (head, rest) = line.split_once(ERROR)?;
        let (types, detail) = rest.split_once(", (")?;
        let mut types: Vec<_> = types.split(", ").collect();
        types.sort_unstable();
        Some(format!("{head}{ERROR}{}, ({detail}", types.join(", ")))
    };
    diagnostics.lines().map(|l| line(l).unwrap_or_else(|| l.into()) + "\n").collect()
}

#[test]
fn specialization_can_expose_incompatible_returns_in_a_single_parent() {
    let source = r#"interface I<T> { Number get(T v); }
interface Base<X extends Number> extends I<Number> {
    default String get(X x) { return null; }
}
abstract class Child implements Base<Number> {}"#;
    let errors = compare_diagnostics_by("specialized-returns", &[("Child.java", source)], &[], sort_incompatible_types);
    assert!(errors.contains("compiler.misc.incompatible.diff.ret"));
}

#[test]
fn inherited_overloads_do_not_erase_conflicting_returns() {
    let generic = r#"interface I<T> { String get(T v); }
interface B<X extends Number> extends I<X> {
    default <Z> Z get(Number v) { return null; }
}
abstract class D implements B<Number> {}"#;
    let concrete = r#"import java.util.List;
interface I<T> { List<T> get(T[] v); }
abstract class B<X extends Number> implements I<Number> {
    public List<X> get(X[] v) { return null; }
}
abstract class C<Y extends Number> extends B<Y> {}"#;
    for (name, source) in [("generic", generic), ("concrete", concrete)] {
        let errors = compare_diagnostics_by(
            &format!("inherited-overload-{name}"),
            &[("Test.java", source)],
            &[],
            sort_incompatible_types,
        );
        assert!(errors.contains("compiler.misc.incompatible.diff.ret"));
    }
}
