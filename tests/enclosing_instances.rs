//! Match javac diagnostics for `this`, `C.this`, `C.super` and `q.new` in constructor prologues,
//! with non-enclosing classes and when a user field clashes with `this$0`.
mod common;

use common::{Workspace, compare_diagnostics, compare_program, execute, javac_major, jdk, ravac, success};

#[test]
fn local_classes_in_constructor_arguments_capture_the_initialized_outer() {
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        return;
    }
    let workspace = Workspace::new("early-local-outer");
    let file = workspace.0.join("Main.java");
    std::fs::write(
        &file,
        r#"package demo;
        public class Main {
            int value = 20;
            class Child {
                Child(Runnable body) { body.run(); }
                Child(int n) {
                    this(() -> {
                        class Local { int read() { return value + n; } }
                        new Runnable() { public void run() {
                            System.out.println(new Local().read() + Main.this.value);
                        } }.run();
                    });
                }
            }
            void local(int captured) {
                final String label = "value=";
                class I {
                    I() {
                        class L { String get() { return label + captured; } }
                        System.out.println(new L().get());
                        super();
                    }
                }
                new I();
            }
            public static void main(String[] args) {
                Main m = new Main();
                m.new Child(2);
                m.local(3);
            }
        }"#,
    )
    .unwrap();
    for (mut compiler, name) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        let out = workspace.0.join(name);
        success(compiler.arg("-d").arg(&out).arg(&file));
        assert_eq!(execute(&out).stdout, b"42\nvalue=3\n");
    }
    compare_diagnostics(
        "early-anonymous-enclosing-instance",
        &[(
            "Host.java",
            r#"class Host {
            class Member {}
            class Inner extends Host {
                Inner() { this(new Object() { Object make() { return new Member(); } }); }
                Inner(Object value) {}
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn early_field_writes_follow_the_constructor_and_source_level() {
    let source = [(
        "Child.java",
        r#"class Parent { int inherited; }
class Child extends Parent {
    int value;
    int initialized = 1;
    Child() { this(Child.this.value = 3); }
    Child(String s) { this(this.inherited = 4); }
    Child(long l) { this(this.initialized = 3); }
    Child(int n) {}
}"#,
    )];
    compare_diagnostics("early-field-source", &source, &[]);
    if common::success(common::jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        compare_diagnostics("early-field-final", &source, &["--release", "25"]);
    }
}

#[test]
fn misplaced_constructor_calls_are_attributed_before_the_placement_check() {
    let level = success(jdk("javac").arg("-version"));
    let flags = if level.stdout.starts_with(b"javac 25") {
        &["--release", "25"][..]
    } else {
        &[]
    };
    compare_diagnostics(
        "misplaced-constructor",
        &[(
            "Bad.java",
            r#"class Bad {
    void f() { super(missing); }
    Runnable lambda() { return () -> this(); }
    Bad() { if (true) return; if (2>1) return; super(); super(7,8); }
    Bad(int n) { if (n>0) return; super(); this(); }
    record R(int n) { R(float f) {} R(short s) { super(); } R(long l) { { this((int) l); } } }
}"#,
        )],
        flags,
    );
}

#[test]
fn constructor_prologues_cannot_reference_the_object() {
    compare_diagnostics(
        "prologue",
        &[(
            "Prologue.java",
            r#"import java.util.function.Supplier;

class Prologue {
    interface Named {
        default String name() {
            return "";
        }
    }

    class Inner extends AssertionError implements Named {
        Inner() {
            super(Inner.super.toString());
        }
        Inner(int i) {
            this(Inner.this.toString());
        }
        Inner(boolean b) {
            super(AssertionError.this.toString());
        }
        Inner(char c) {
            this(Named.super.name());
        }
        Inner(long l) {
            super(Named.this.name());
        }
        Inner(double d) {
            this(Inner.this::toString);
        }
        Inner(float f) {
            super(this.toString());
        }
        Inner(Object o) {
            super(new Member());
        }
        Inner(String s) {
            super(s);
        }
        Inner(Supplier<String> s) {
            super(s);
        }
    }

    class Member {}

    class Base {
        Base(Object o) {}
    }

    class Sub extends Base {
        Sub() {
            super(new Sub(1));
        }
        Sub(int i) {
            super(null);
        }
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn qualifiers_must_be_enclosing_classes_or_instances() {
    compare_diagnostics(
        "qualifiers",
        &[(
            "Qualifiers.java",
            r#"class Qualifiers {
    interface T {
        int f = 0;
        default int m() {
            return 0;
        }
    }
    interface T1 extends T {}

    static class Nested {}
    class Y {}

    class X implements T1 {
        int i = T1.super.f;
        int j = T1.super.m();
        Y[] ys;
        Object a = null.new Y();
        Object b = ys.new Y();
        Object c = new Qualifiers().new Nested();
        Object d = "s".new Y();
        Object e = new Qualifiers().new Missing();
        Object f = i.new Y();
        Object g = ((Runnable) null).new Y();
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn fields_cannot_reuse_a_superclass_enclosing_instance_field() {
    for (name, order) in [("synthetic-ab", [0, 1]), ("synthetic-ba", [1, 0])] {
        let files = [
            (
                "p/Outer.java",
                r#"package p;

class Outer {
    class Super {
        Object outer = Outer.this;
    }
}
"#,
            ),
            (
                "p/Sub.java",
                r#"package p;

class Sub extends Outer.Super {
    Sub(Outer o) {
        o.super();
    }
    Outer this$0 = null;
    String this$1 = null;
}
"#,
            ),
        ];
        compare_diagnostics(name, &[files[order[0]], files[order[1]]], &[]);
    }
}

#[test]
fn anonymous_initializers_read_the_creators_unassigned_fields() {
    compare_diagnostics(
        "anonymous-fields",
        &[(
            "Fields.java",
            r#"class Fields {
    final int x;
    final int y;
    final Object early = new Object() {
        int a = x;
        int b() {
            return y;
        }
    };

    {
        x = 1;
    }

    Fields() {
        y = 2;
        Object late = new Object() {
            int c = x + y;
        };
    }
}

class Repeated {
    final int x;
    final int y;
    Object a = new Object() { int f = x; int g = x + y; };
    Object b = new Object() { int f = x; int g = y; };
    int z = x;
    Repeated() { x = 1; y = 2; }
}

class Statics {
    static {
        Object a = new Object() { Object b = C; };
    }
    static final Object C = new Object() {};
}
"#,
        )],
        &[],
    );
}

#[test]
fn qualified_anonymous_classes_use_the_receivers_member_type() {
    let output = common::compare_program(
        "qualified-anonymous-members",
        r#"package demo;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Mark {}
public class Main {
    static int evaluations;
    static Main receiver(Main q) { evaluations++; return q; }
    Main(int value) { this.value = value; }
    int value;
    static class N { int get() { return -1; } }
    class I {
        I(int n) {}
        class N { int get() { return Main.this.value; } }
    }
    I make(Main q, int captured) {
        return receiver(q).new @Mark I(++evaluations) {
            int sum() { return new N().get() + Main.this.value + captured; }
            public String toString() { return Integer.toString(sum()); }
        };
    }
    static class B { class I { int n() { return 2; } } }
    static class C { class I { int n() { return 3; } } }
    interface F { int f(B q); }
    interface G { int f(C q); }
    static int choose(F f, String s) { return f.f(new B()); }
    static int choose(G g, Integer i) { return g.f(new C()); }
    public static void main(String[] args) {
        Main lexical = new Main(10);
        try { lexical.make(null, 0); } catch (NullPointerException expected) {}
        I valid = lexical.make(new Main(20), 4);
        System.out.println(valid + ":" + evaluations + ":" +
                valid.getClass().getAnnotatedSuperclass().isAnnotationPresent(Mark.class));
        System.out.println(choose(q -> q.new I() {}.n(), Integer.valueOf(1)));
    }
}"#,
    );
    assert_eq!(output, b"34:3:true\n3\n");
}

#[test]
fn qualified_anonymous_superclasses_must_be_accessible_and_extensible() {
    for (name, source) in [
        (
            "private",
            "class A { private class I { public I() {} } } class B { Object f(A a) { return a.new I() {}; } }",
        ),
        (
            "final",
            "class A { final class I {} Object f(A a) { return a.new I() {}; } }",
        ),
    ] {
        compare_diagnostics(
            &format!("qualified-anonymous-{name}"),
            &[("Test.java", source)],
            &[],
        );
    }
}

#[test]
fn qualified_anonymous_diamond_preserves_the_owner_and_arguments() {
    let output = common::compare_program(
        "qualified-anonymous-diamond",
        r#"package demo;
public class Main<T> {
    interface A<X> {}
    interface B<X> {}
    class Inner<U> implements A<U> {
        Inner(U... values) {}
    }
    static void accept(A<String> a) { System.out.println("A"); }
    static void accept(B<Integer> b) { System.out.println("B"); }
    static class Box<X> {}
    static <X> void accept(Box<X> box, X item) {
        System.out.println(item.getClass().getGenericSuperclass());
    }
    public static void main(String[] args) {
        Main<String> q = new Main<>();
        var ints = q.new Inner<>(1, 2, 3) {};
        System.out.println(ints.getClass().getGenericSuperclass());
        accept(new Box<Main<String>.Inner<String>>(), q.new Inner<>() {});
        accept(q.new Inner<>() {});
    }
}"#,
    );
    assert_eq!(
        output,
        b"demo.Main<java.lang.String>$Inner<java.lang.Integer>\ndemo.Main<java.lang.String>$Inner<java.lang.String>\nA\n"
    );
}

#[test]
fn qualified_new_checks_the_qualifiers_enclosing_classes() {
    let api = r#"package p;
        public class B {
            private static class A {
                public class M {}
                public static class Nested { public class N<T> {} }
            }
            public static class Visible extends A {}
            public static A get() { return null; }
            public static A.Nested nested() { return null; }
            public static Hidden hidden() { return null; }
            public static Hidden.Box<String> box() { return null; }
        }
        class Hidden {
            public class M {}
            public static class Box<T> { public class N {} }
        }"#;
    let source = r#"import p.B;
        class Use { void run() {
            new B.Visible().new M();
            B.get().new M();
            B.nested().new N<>();
            B.get().new Missing();
            B.hidden().new M();
            B.box().new N();
        }}"#;
    assert!(
        compare_diagnostics(
            "qualified-new-enclosing-access",
            &[("p/B.java", api), ("Use.java", source)],
            &[]
        )
        .contains("5 errors")
    );
}

#[test]
fn qualified_new_checks_the_captured_qualifiers_type_arguments() {
    let api = r#"package p;
        public class Box<T extends Hidden> {
            public class Inner<U> { public class Member {} }
            public class Plain {}
            @java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE) public @interface A {}
            public static class Open extends Hidden {}
            public static <X extends Hidden & Marker> Box<X> intersection() { return null; }
            public static Box<Hidden> exact() { return null; }
            public static Box<? extends Hidden> upper() { return null; }
            public static Box<? super Hidden> lower() { return null; }
            public static Box<Open>.Inner<java.util.List<? extends Hidden[]>> nested() { return null; }
            public static Box<Hidden>.Inner<String> enclosing() { return null; }
            void samePackage() { exact().new Inner<>(); }
        }
        class Hidden {}
        interface Marker {}
    "#;
    let good = r#"import p.Box;
        class Use {
            <T extends Box.Open> void run(Box<?> wildcard, Box<T> variable) {
                wildcard.new Inner<>();
                variable.new Inner<String>();
                Box.upper().new Inner<>();
                new Box<Box.Open>().new Plain();
            }
        }"#;
    assert!(
        compare_diagnostics(
            "qualifier-type-visible",
            &[("p/Box.java", api), ("Use.java", good)],
            &[]
        )
        .is_empty()
    );
    let bad = r#"import p.Box;
        class Use { void run() {
            new Box<>().new Inner<>();
            new Box<>().new Inner<String>();
            new Box<>().new Plain();
            Box.exact().new Inner<>() {};
            Box.lower().new Inner<String>();
            Box.nested().new Member();
            Box.enclosing().new Member();
            Box.exact().new Missing();
            Box.exact().new @Box.A Plain();
            Box.exact().new Inner<>(absent());
            Box.intersection().new Inner<String>(1, 2);
        }}"#;
    assert!(
        compare_diagnostics(
            "qualifier-type-invisible",
            &[("p/Box.java", api), ("Use.java", bad)],
            &[]
        )
        .contains("12 errors")
    );
}

#[test]
fn constructor_arguments_reject_uninitialized_lexical_receivers() {
    compare_diagnostics(
        "early-inherited-method",
        &[(
            "Early.java",
            r#"class Base { int f() { return 1; } }
class Early extends Base {
    Early(Object o) {}
    Early() { this(new Object() { int k = f(); }); }
}"#,
        )],
        &[],
    );
    compare_diagnostics(
        "early-lexical-receivers",
        &[(
            "Outer.java",
            r#"
import java.util.function.Supplier;
class Outer {
    int early;
    interface Face { default String name() { return ""; } }
    class Child implements Face {
        Child(Object value) {}
        Child(Supplier<String> supplier) {}
        Child() { this(Face.super::name); }
        Child(int i) { this(super::toString); }
        Child(long l) { this(new Object() { int get() { return field; } }); }
        Child(char c) { this(new Object() { int get() { return lookup(); } }); }
        int field;
        int lookup() { return field; }
    }
    static class Nested {
        class Deeper {
            Deeper() { this(Outer.super::toString); }
            Deeper(Supplier<String> supplier) {}
            String bad() { return Outer.super.toString(); }
        }
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn implicit_super_checks_the_enclosing_instance_at_its_compiler_phase() {
    let source = "class O { class B { B(int i) {} } static class S extends B { S(){super(0);} } }";
    for flags in [
        vec![],
        vec!["-XDshould-stop.ifNoError=FLOW"],
        vec!["-XDcompilePolicy=byfile"],
    ] {
        compare_diagnostics("static-super-owner", &[("O.java", source)], &flags);
    }
    compare_diagnostics(
        "missing-super-argument",
        &[("O.java", &source.replace("super(0)", "super()"))],
        &[],
    );
    compare_diagnostics(
        "super-across-static",
        &[(
            "O.java",
            "class O { class B {} static class T { class S extends B { S(){super();} } } }",
        )],
        &[],
    );
}

#[test]
fn outer_super_method_reference_captures_the_initialized_receiver() {
    let workspace = common::Workspace::new("early-outer-super-reference");
    let file = workspace.0.join("Main.java");
    std::fs::write(
        &file,
        r#"package demo;
import java.util.function.Supplier;
class Parent { String label() { return "parent"; } }
public class Main extends Parent {
    String label() { return "child"; }
    class Inner {
        final Supplier<String> supplier;
        Inner() { this(Main.super::label); }
        Inner(Supplier<String> supplier) { this.supplier = supplier; }
    }
    public static void main(String[] args) {
        System.out.println(new Main().new Inner().supplier.get());
    }
}"#,
    )
    .unwrap();
    common::success(common::ravac().arg("-d").arg(&workspace.0).arg(file));
    assert_eq!(common::execute(&workspace.0).stdout, b"parent\n");
}

#[test]
fn anonymous_construction_checks_qualifiers_and_arguments_independently() {
    compare_diagnostics(
        "anonymous-constructor-arguments",
        &[(
            "Example.java",
            r#"import java.lang.annotation.*;
class Example<T> {
    @Target(ElementType.TYPE_USE) @interface A {}
    interface I<X> {}
    static class C { C(String s) {} }
    Example<T> owner;
    Object a = new <String @A [][]> I<String>((1), missing()) {};
    Object b = owner.new <@A String> I<Integer>() {};
    Object c = owner.new C("ok") {};
    Object d = owner.new C("ok", missing()) {};
    Object e = new <String> I<>() {};
    void f(int x) {}
    void g() { f(1, missing()); }
}"#,
        )],
        &[],
    );
}

#[test]
fn anonymous_superclasses_are_attributed_at_their_first_subclass() {
    let sources = [
        (
            "Host.java",
            r#"class Host {
    String before = 1;
    Parent nested = new Parent() { String inner = 2; };
    Parent again = new Parent() { String second = 3; };
    String after = 4;
}"#,
        ),
        (
            "Parent.java",
            "class Parent extends Base { String parent = 5; }",
        ),
        ("Base.java", "class Base { String base = 6; }"),
    ];
    for options in [&[][..], &["-Xmaxerrs", "3"], &["-XDcompilePolicy=byfile"]] {
        compare_diagnostics("anonymous-superclass-attribution", &sources, options);
    }
}

#[test]
fn superclass_attribution_errors_stop_the_subclass_hosts_flow() {
    let sources = [(
        "Host.java",
        r#"class Host {
    Parent nested = new Parent() {};
    int missing(boolean b) { if (b) return 1; }
}
class Parent { String bad = 1; }"#,
    )];
    for options in [&[][..], &["-XDshould-stop.ifError=FLOW"]] {
        compare_diagnostics("anonymous-superclass-flow", &sources, options);
    }
}

#[test]
fn attributed_superclass_lint_interleaves_with_errors() {
    let source = r#"class Host { Parent nested = new Parent() {}; }
class Parent {
    java.util.List before;
    String bad = 1;
    java.util.Map after;
}"#;
    for options in [
        &["-Xlint:rawtypes"][..],
        &["-Xlint:rawtypes", "-XDcompilePolicy=byfile"],
    ] {
        compare_diagnostics(
            "anonymous-superclass-lint",
            &[("Host.java", source)],
            options,
        );
    }
}

#[test]
fn inner_classes_cannot_be_created_from_static_contexts() {
    compare_diagnostics(
        "inner-creation-static-context",
        &[(
            "S.java",
            r#"public class S {
  class A { void foo() {} }
  static A f = new A();
  static { A a = new A(); a.foo(); }
  static void m() { new A(); }
  public class Singleton {
    private static Singleton p = new Singleton();
    static Singleton q() { return new Singleton(); }
  }
}"#,
        )],
        &[],
    );
}

#[test]
fn static_classes_within_a_local_class_can_create_it() {
    let output = compare_program(
        "local-class-from-static-class",
        "package demo; import java.util.function.Supplier; class Main {
            interface Value { default int v() { return 1; } }
            public static void main(String[] args) {
                class A implements Value {
                    static class B extends A { public int v() { return 2; } }
                    static class C {
                        A a() { return new A(); }
                        A b() { return new A() { public int v() { return 3; } }; }
                        Supplier<A> c() { return A::new; }
                        class D extends A { }
                    }
                    record R(int r) { A a() { return new A(); } }
                    enum E { X; A a() { return new A(); } }
                    interface I { A FIELD = new A(); default A a() { return new A(); } }
                }
                class I implements A.I { }
                var c = new A.C();
                Value object = new Value() {
                    static class F implements Value { class G extends F { } F f() { return new F(); } }
                    public int v() { return new F().f().v() + new F().new G().v(); }
                };
                for (Value value : new Value[] { new A.B(), c.a(), c.b(), c.c().get(), c.new D(),
                        new A.R(0).a(), A.E.X.a(), A.I.FIELD, new I().a(), object })
                    System.out.print(value.v());
            }
        }",
    );
    assert_eq!(output, b"2131111112");
}

#[test]
fn static_members_within_a_local_class_cannot_create_it() {
    let errors = compare_diagnostics(
        "local-class-from-static-member",
        &[(
            "T.java",
            "class T { static void m() {
    class A {
        static A field = new A();
        static A method() { return new A() { }; }
        static { class L extends A { } Object o = (java.util.function.Supplier<A>) A::new; }
        static class B { static A a() { return new A(); } A b() { return new A(); } }
        enum E { X { A a() { return new A(); } }; A a = new A(); }
        record R(A a) { R() { this(new A()); } }
        interface I {
            A implied = new A(), other = new A() { A a = new A(); };
            static A written = new A(), second = new A() { };
            java.util.function.Supplier<A> lambda = () -> new A();
            public static final java.util.function.Supplier<A> reference = A::new;
            static Object object = new Object() { A a = new A(); };
            static Object body = (java.util.function.Supplier<A>) () -> { class L extends A { } return new A(); };
        }
    }
} }",
        )],
        &[],
    );
    let expected = if javac_major() >= 24 { 12 } else { 0 };
    let count = errors.matches("compiler.err.local.cant.be.inst.static").count();
    assert_eq!(count, expected, "{errors}");
}
