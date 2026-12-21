//! Inner, local and anonymous classes should match javac's class file structure for enclosing
//! instances, captures, constructor parameters, MethodParameters and field order.
mod common;

use common::{Workspace, execute, javap, jdk, ravac, success};
use std::fs;

#[test]
fn method_reference_owners_precede_the_metafactory_lookup() {
    common::compare_class_files(
        "method-reference-inner-classes",
        &[(
            "Main.java",
            r#"package demo;
            class Ext {
                static class First { static void f() {} }
                static class Second { static void f() {} }
            }
            class Refs {
                static Runnable first() { return Ext.First::f; }
                static Runnable second() { return Ext.Second::f; }
                static Runnable again() { return Ext.First::f; }
            }
            public class Main {
                public static void main(String[] args) {
                    Refs.first().run(); Refs.second().run(); Refs.again().run();
                }
            }"#,
        )],
        &["demo.Refs"],
    );
}

#[test]
fn complete_inherited_member_supertypes_across_declarations() {
    let derived = r#"class Derived<T> extends Base<T> {
        class W extends A { class X extends B { class Y extends C { class Z extends D {} } } }
    }"#;
    for imports in [
        "",
        "import demo.Base.A; import demo.Base.A.B; import demo.Base.A.B.C; import demo.Base.A.B.C.D;",
    ] {
        let derived = format!("package demo; {imports} {derived}");
        common::compare_class_files(
            "deep-inherited-member-supertypes",
            &[
                (
                    "Main.java",
                    r#"package demo;
                    public class Main {
                        interface Sink<T> { void accept(T value); }
                        static <T> Sink<T> sink(Sink<T> value) { return value; }
                        static String value(Derived<String>.W.X.Y.Z z) { return z.value; }
                        public static void main(String[] args) {
                            var s = sink(Derived<String>.W.X.Y.Z.End::print);
                            s.accept(7L);
                        }
                    }"#,
                ),
                (
                    "Cycle.java",
                    "package demo; class O<T> { class M {} } class Cycle extends O<Cycle.M> {}",
                ),
                ("Derived.java", &derived),
                (
                    "Base.java",
                    r#"package demo;
                    class Base<T> {
                        class A { class B { class C { class D {
                            T value;
                            class End { static void print(long n) { System.out.println(n); } }
                        }}}}
                    }"#,
                ),
            ],
            &["demo.Derived$W$X$Y$Z"],
        );
    }
}

#[test]
fn recursive_member_owners_in_binary_clients() {
    let ws = Workspace::new("recursive-member-owners");
    fs::write(
        ws.0.join("Api.java"),
        r#"
        interface Sink<T> {}
        class Front implements Sink<Right.M> {}
        class O<T> { class M {} }
        class Left extends O<Right.M> {}
        class Right extends O<Left.M> {}
        @interface Meta { Class<?> value(); }
        class Uses { @Meta(Later.class) Object field; }
        record Marker(Then value) {}
        class Later extends O<Then.M> {}
        class Then extends O<Later.M> {}
    "#,
    )
    .unwrap();
    fs::write(
        ws.0.join("Client.java"),
        r#"
        class Client {
            Sink<O<O<O.M>.M>.M> front(Front value) { return value; }
            O<O.M> left(Left value) { return value; }
            O<O<O.M>.M> right(Right value) { return value; }
            O<O.M> later(Later value) { return value; }
            O<O<O.M>.M> then(Then value) { return value; }
        }
    "#,
    )
    .unwrap();
    for (mut compiler, out) in [(ravac(), "ours"), (jdk("javac"), "reference")] {
        success(
            compiler
                .current_dir(&ws.0)
                .args(["--release", "21", "-d", out, "Api.java"]),
        );
        success(jdk("javac").current_dir(&ws.0).args([
            "--release",
            "21",
            "-classpath",
            out,
            "-sourcepath",
            out,
            "-d",
            out,
            "Client.java",
        ]));
    }
    for class in ["Front", "Left", "Right"] {
        assert_eq!(
            javap(&ws.0.join("ours"), class),
            javap(&ws.0.join("reference"), class)
        );
    }
}

/// Compiles `demo.Main` with both compilers and compares execution and class file output for
/// `classes`.
fn compare_classes(name: &str, source: &str, classes: &[&str], flags: &[&str]) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
    for (mut compiler, out) in [(jdk("javac"), &reference), (ravac(), &ours)] {
        success(
            compiler
                .args(["--release", "21"])
                .args(flags)
                .arg("-d")
                .arg(out)
                .arg(&file),
        );
    }
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    for class in classes {
        let class = format!("demo.Main${class}");
        assert_eq!(javap(&ours, &class), javap(&reference, &class), "{class}");
    }
}

#[test]
fn member_type_modifiers_follow_the_enclosing_declaration() {
    common::compare_diagnostics(
        "interface-member-type-modifiers",
        &[(
            "X.java",
            r#"interface X {
            protected class A {} private interface B {} protected enum C { ONE }
            private record D() {} private @interface E {}
            public private protected class F {}
            native private class G {} abstract private record H() {}
            private final interface I {} default protected class J {}
        }
        interface Clash { public private void bad(); private class Clash {} }
        class Outer {
            protected private class A {}
            private interface B { protected class C {} }
            protected record R() {}
            void f() { interface Local { private class A {} private @interface B {} } }
        }"#,
        )],
        &[],
    );
    compare_classes(
        "valid-interface-member-types",
        r#"package demo;
        public class Main {
            interface I {
                class C {} public static interface N {}
                enum E { ONE } @interface A {} record R() {}
            }
            static class Ordinary { private class C {} protected interface N {} }
            public static void main(String[] args) {
                System.out.println(I.C.class.getModifiers() + ":" + I.N.class.getModifiers()
                    + ":" + I.E.class.getModifiers() + ":" + I.A.class.getModifiers()
                    + ":" + I.R.class.getModifiers() + ":" + Ordinary.C.class.getModifiers()
                    + ":" + Ordinary.N.class.getModifiers());
            }
        }"#,
        &[],
        &[],
    );
}

const CAPTURES: &str = r#"
package demo;

class Base {
    final String text;
    Base(String s, final int k, Object... rest) { text = s + k + rest.length; }
    String show() { return text; }
}

public class Main {
    int field = 7;

    class Unused { int twice(int x) { return 2 * x; } }
    class Used { int read() { return field; } }
    private class Hidden { }
    class Outer { class Deep { int get() { return field; } } }

    String run(final int a, String b, long c) {
        class Loc { int g() { return a + (int) c; } }
        class Sub extends Loc { int h() { return g() + b.length(); } }
        Base o1 = new Base(b, a) { String show() { return super.show() + c + a; } };
        Object o2 = new Loc() { public String toString() { return b + g(); } };
        Object o3 = new Object() { public String toString() { return "" + field + a; } };
        Runnable r = new Runnable() { public void run() { } };
        r.run();
        return o1.show() + o2 + o3 + new Sub().h() + new Unused().twice(a) + new Used().read()
            + new Hidden() .getClass().getSimpleName() + new Outer().new Deep().get();
    }

    static String quiet(int z) {
        Object o = new Object() { public String toString() { return "z" + z; } };
        return o.toString();
    }

    public static void main(String[] args) {
        System.out.println(new Main().run(3, "bee", 40L) + quiet(5));
    }
}
"#;

const CAPTURED_CLASSES: &[&str] = &[
    "1",
    "2",
    "3",
    "4",
    "5",
    "1Loc",
    "1Sub",
    "Unused",
    "Used",
    "Hidden",
    "Outer",
    "Outer$Deep",
];

#[test]
fn captures_and_enclosing_instances_follow_javac() {
    compare_classes(
        "inner-captures",
        CAPTURES,
        CAPTURED_CLASSES,
        &["-g", "-parameters"],
    );
}

#[test]
fn synthetic_and_mandated_parameters_are_flagged_without_names() {
    compare_classes("inner-flags", CAPTURES, CAPTURED_CLASSES, &[]);
}

#[test]
fn constructors_capture_their_own_enclosing_instance_and_initialize_fields_first() {
    compare_classes(
        "inner-constructors",
        r#"
package demo;

public class Main {
    int seen;

    class C {
        int count = 1;
        final Runnable later;
        C() {
            Runnable r = new Runnable() { public void run() { seen++; } };
            class L { void g() { count++; } }
            new L().g();
            later = r;
        }
    }

    enum Kind { A, B { int weight() { return 2; } }; Kind() { } int weight() { return 1; } }

    public static void main(String[] args) {
        Main main = new Main();
        C c = main.new C();
        c.later.run();
        System.out.println(main.seen + " " + c.count + " " + Kind.B.weight() + Kind.valueOf("A"));
    }
}
"#,
        &["C", "C$1", "C$1L", "Kind", "Kind$1"],
        &["-g", "-parameters"],
    );
}

#[test]
fn anonymous_classes_in_super_arguments_reach_the_constructors_enclosing_instance() {
    compare_classes(
        "inner-super-arguments",
        r#"
package demo;

public class Main {
    String tag = "outer";
    Main() {}
    Main(Object o) { System.out.println("arg " + o.getClass().getName()); }
    void foo() {
        class One extends Main { One() { System.out.println("One " + tag); } }
        class Two extends Main {
            Two() {
                super(new One() {
                    { new One(); }
                });
            }
        }
        new Two();
    }
    public static void main(String[] args) { new Main().foo(); }
}
"#,
        &["1One", "1Two", "1Two$1"],
        &["-g", "-parameters"],
    );
}

#[test]
fn anonymous_constructor_arguments_capture_original_locals() {
    let source = r#"package demo;
        public class Main {
            void run(int val$x) {
                class Local {
                    Local() { this(new Runnable() { public void run() { System.out.println(val$x); } }); }
                    Local(Runnable task) { task.run(); }
                }
                new Local();
            }
            public static void main(String[] args) { new Main().run(42); }
        }"#;
    for flags in [&[][..], &["-parameters"]] {
        compare_classes("nested-capture-parameter", source, &["1Local$1"], flags);
    }
    let collision = source.replace("public void run()", "int val$val$x; public void run()");
    common::compare_diagnostics(
        "nested-capture-collision",
        &[("Main.java", &collision)],
        &[],
    );
    let invalid = collision.replace("new Local();", "new Local(); int i = \"invalid\";");
    common::compare_diagnostics(
        "nested-capture-earlier-phase",
        &[("Main.java", &invalid)],
        &[],
    );
    let later = format!("{collision} class Later {{ int i = \"invalid\"; }}");
    common::compare_diagnostics("nested-capture-later-class", &[("Main.java", &later)], &[]);
}

#[test]
fn anonymous_subclasses_of_capturing_local_classes_load_captures_through_fields() {
    compare_classes(
        "inner-inherited-captures",
        r#"
package demo;

public class Main {
    Object nested(int a) {
        class L { int g() { return a; } public String toString() { return "L" + g(); } }
        class L2 { Object h() { return new L() { }; } }
        return new L2().h();
    }
    Object inAnonymous(int a) {
        class L { int g() { return a; } public String toString() { return "L" + g(); } }
        return new Object() { public String toString() { return new L() { }.toString(); } };
    }
    public static void main(String[] args) {
        Main m = new Main();
        System.out.println(m.nested(1) + " " + m.inAnonymous(2));
    }
}
"#,
        &["1L2", "1L2$1", "1", "1$1", "2L"],
        &["-g", "-parameters"],
    );
}

#[test]
fn member_classes_of_anonymous_classes_read_captured_variables() {
    common::compare_class_files(
        "member-capture",
        &[(
            "Main.java",
            r#"package demo;
import java.util.function.Supplier;
public class Main {
    static <Z> String constructor(Z z) {
        return new Object() {
            String r = "";
            class M { M(Object t) { r += z; } }
            String go() { new M(5); return r; }
        }.go();
    }
    static <Z> String kinds(Z z, int n, long w) {
        return new Object() {
            class M { String field = "f" + z; { field += n; }
                class Deep { Supplier<String> s = () -> z + field + w; }
                String go() {
                    Object inner = new Object() { public String toString() { return "i" + n + z; } };
                    return new Deep().s.get() + inner;
                }
            }
            String go() { return new M().go(); }
        }.go();
    }
    static <Z> String shadowed(Z z) {
        class Local { String read() { return "l" + z; } }
        return new Object() {
            String go(Object z) {
                var o = new Object() {
                    class M extends Local { String all() { return read() + z; } }
                    String go() { return new M().all(); }
                };
                return o.go();
            }
        }.go("inner");
    }
    static <Z> String lambda(Z z) {
        class Local { String read() { return "l" + z; } }
        class User {
            String go() {
                Supplier<String> s = () -> { Object z = "own"; return new Local().read() + z; };
                return s.get();
            }
        }
        return new User().go();
    }
    public static void main(String[] args) {
        System.out.println(constructor("z") + kinds("z", 3, 4L) + shadowed("z") + lambda("z"));
    }
}
"#,
        )],
        &[
            "demo.Main$1",
            "demo.Main$1$M",
            "demo.Main$2",
            "demo.Main$2$M",
            "demo.Main$2$M$1",
            "demo.Main$2$M$Deep",
            "demo.Main$3",
            "demo.Main$3$1",
        ],
    );
}

#[test]
fn member_classes_of_anonymous_classes_check_captured_variables() {
    let source = |variable: &str, member: &str| {
        format!(
            "package demo; class Main {{ String run(int p) {{ {variable}
                return new Object() {{
                    class M {{ String go() {{ {member} }} }}
                    String go() {{ return new M().go(); }}
                }}.go();
            }} }}"
        )
    };
    for (name, variable, member, error) in [
        ("reassigned", "p++;", "return \"\" + p;", "cant.ref.non.effectively.final.var"),
        ("written", "", "p = 2; return null;", "cant.ref.non.effectively.final.var"),
        ("constant", "final int f = 1;", "f = 2; return null;", "cant.assign.val.to.var"),
        ("unassigned", "int u;", "return \"\" + u;", "var.might.not.have.been.initialized"),
        ("type", "", "int i = \"\"; return \"\" + p;", "prob.found.req"),
    ] {
        let errors = common::compare_diagnostics(
            &format!("member-capture-{name}"),
            &[("Main.java", &source(variable, member))],
            &[],
        );
        assert!(errors.contains(error), "{errors}");
    }
    common::compare_diagnostics(
        "sealed-after-anonymous",
        &[(
            "Main.java",
            "package demo; class Main { Object o() { return new S() {}; } sealed static class S {} }",
        )],
        &[],
    );
}

#[test]
fn lambdas_in_local_classes_can_declare_names_of_captured_variables() {
    let output = common::compare_program(
        "lambda-shadows-capture",
        r#"package demo;
import java.util.function.Function;
import java.util.function.Supplier;
public class Main {
    static String run(Object z) {
        class Local { String read() { return "l" + z; } }
        class User {
            String go() {
                Supplier<String> s = () -> {
                    String q = "" + z;
                    { Object z = "own"; q += new Local().read() + z; }
                    Function<Object, String> f = z -> "p" + z;
                    return q + f.apply(1) + z + new Local().read();
                };
                return s.get();
            }
        }
        return new User().go();
    }
    public static void main(String[] args) { System.out.println(run("z")); }
}
"#,
    );
    assert_eq!(output, b"zlzownp1zlz\n");
    common::compare_diagnostics(
        "lambda-duplicates-capture",
        &[(
            "Main.java",
            r#"package demo;
class Main {
    void run(Object z) {
        Runnable r = () -> { System.out.println(z); Object z = 1; };
        class User {
            Runnable r = () -> { System.out.println(z); int z = 1; int z = 2; };
        }
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn lambdas_in_class_bodies_read_constant_locals_without_capturing_them() {
    common::compare_class_files(
        "lambda-constant-capture",
        &[(
            "Main.java",
            r#"package demo;
import java.util.function.Supplier;
public class Main {
    static class B { String q() { return "B"; } }
    static String run(Object z) {
        final int i = 4; final byte b = 5; final long l = 6L; final String s = "s";
        class Local { String read() { return i + s + z; } }
        return new B() {
            Supplier<String> field = () -> "" + i + b;
            String q() {
                Supplier<String> nested = () -> {
                    Supplier<String> inner = () -> l + s + z;
                    return inner.get() + i;
                };
                return field.get() + nested.get();
            }
        }.q() + new B() {
            String q() {
                Supplier<String> created = () -> new Local().read() + b;
                return created.get();
            }
        }.q();
    }
    public static void main(String[] args) { System.out.println(run("z")); }
}
"#,
        )],
        &["demo.Main$1", "demo.Main$1Local"],
    );
}

#[test]
fn static_contexts_in_class_bodies_cannot_read_enclosing_locals() {
    for (name, body) in [
        ("member", "static class M { class N { Object h = z; } }"),
        ("method", "class M { static Object g() { return new Object() { Object h = z; }; } }"),
        ("local", "class M { static Object g() { class K { Object h = z; } return new K(); } }"),
        ("field", "static Object f = new Object() { Object h = z; };"),
        ("initializer", "static { new Object() { Object h = z; }; }"),
        ("lambda", "class M { static Runnable r = () -> System.out.println(z); }"),
        ("local-class", "class M { static Object g() { return new L(); } }"),
    ] {
        let source = format!(
            "package demo; class Main {{ Object run(Object z) {{ class L {{ Object q() {{ return z; }} }}
                return new Object() {{ {body} }};
            }} }}"
        );
        let errors = common::compare_diagnostics(
            &format!("static-context-{name}"),
            &[("Main.java", &source)],
            &[],
        );
        assert!(errors.contains("1 error"), "{errors}");
    }
}

#[test]
fn lambdas_capture_the_variable_a_created_class_reads() {
    let output = common::compare_program(
        "lambda-own-local",
        r#"package demo;
import java.util.function.Supplier;
public class Main {
    static class B { String q() { return "B"; } }
    static String run(Object w) {
        class Local { String read() { return "" + w; } }
        return new B() {
            String q() {
                int w = 5;
                Supplier<String> anonymous = () -> new Local() { }.read();
                return anonymous.get() + w;
            }
        }.q();
    }
    static class Text { String text; Text(String text) { this.text = text; } }
    static <T> T get(Supplier<T> value) { return value.get(); }
    static String nested(Object w) {
        class Local { String read() { return "" + w; } }
        class Sub extends Text {
            Sub(Object w) { super(Main.<Supplier<String>>get(() -> () -> new Local().read()).get() + w); }
        }
        return new Sub("own").text;
    }
    static String after(String w) {
        class Local { String read() { return w; } }
        class User {
            String go() {
                Supplier<String> s = () -> {
                    String own;
                    { long w = 1; w++; own = "" + w; }
                    return own + w + new Local().read();
                };
                return s.get();
            }
        }
        return new User().go();
    }
    public static void main(String[] args) { System.out.println(run("w") + nested("n") + after("a")); }
}
"#,
    );
    assert_eq!(output, b"w5nown2aa\n");
}

#[test]
fn fields_hide_a_parameter_that_a_created_class_captures() {
    let output = common::compare_program(
        "field-hides-captured-parameter",
        r#"package demo;
public class Main {
    static int run(int d) {
        class L { int h() { return d; } }
        return new Object() { int d = 77; int g() { return new L().h(); } }.g();
    }
    static int recursive(int d) {
        class L {
            int n;
            L(int n) { this.n = n; }
            int h() { return n == 0 ? d : new Object() { int d = 77; int g() { return new L(n - 1).h(); } }.g(); }
        }
        return new L(3).h();
    }
    public static void main(String[] args) { System.out.println(run(2) + " " + recursive(3)); }
}
"#,
    );
    assert_eq!(output, b"2 3\n");
}

#[test]
fn local_records_cannot_create_inner_classes_of_the_enclosing_body() {
    let mut cases = vec![];
    for (host, start, end) in [
        ("anonymous", "new B() {", "}.q()"),
        ("local", "class L {", "} new L().q()"),
    ] {
        for (kind, class) in [
            ("record", "record R() { Object h() { return new Q(); } }"),
            ("enum", "enum R { X; Object h() { return new Q(); } }"),
            ("interface", "interface R { default Object h() { return new Q(); } }"),
            ("subclass", "record R() { Object h() { class T extends Q { } return new T(); } }"),
            ("lambda", "record R() { Supplier<Q> h() { return () -> new Q(); } }"),
            ("nested", "record R() { Object h() { return new B() { Object q() { return new Q(); } }; } }"),
            ("member", "record R() { static class M { Object h() { return new Q(); } } }"),
        ] {
            cases.push((
                format!("{host}-{kind}"),
                format!(
                    "package demo; import java.util.function.Supplier;
                    class Main {{ static class B {{ Object q() {{ return null; }} }}
                        static void m(int p) {{ {start} int f = 9; Object q() {{
                            class Q {{ public String toString() {{ return \"Q\" + p + f; }} }}
                            {class}
                            return null;
                        }} {end}; }} }}"
                ),
            ));
        }
    }
    let current = common::javac_major() >= 24;
    for (name, source) in &cases {
        // javac 25 crashes after reporting these, or reports another kind of static context.
        let differs = ["subclass", "nested", "member"];
        if current && differs.iter().any(|kind| name.ends_with(kind)) {
            let workspace = Workspace::new(name);
            let file = workspace.0.join("Main.java");
            fs::write(&file, source).unwrap();
            let output = ravac().arg("-d").arg(&workspace.0).arg(&file).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{name}");
            continue;
        }
        let errors = common::compare_diagnostics(name, &[("Main.java", source)], &[]);
        let key = if current { "no.encl.instance.of.type.in.scope" } else { "non-static.cant.be.ref" };
        assert!(errors.contains(key), "{errors}");
        // `Lower` does not run after other errors.
        let source = format!("{source} class Other {{ int i = \"\"; }}");
        let name = format!("{name}-other-error");
        common::compare_diagnostics(&name, &[("Main.java", &source)], &[]);
    }
    common::compare_diagnostics(
        "static-member-extends-outer-in-anonymous-class",
        &[(
            "Main.java",
            "class Main { int i = \"\"; static void m(int p) {
                new Object() { class A { int q = p; static class B extends A { } } };
            } }",
        )],
        &[],
    );
    let errors = common::compare_diagnostics(
        "lambda-in-local-record",
        &[(
            "Main.java",
            "class Main { void m(String s) { class Q { Object h() {
                record R() { void h() { Runnable r = () -> { Object z = \"\" + s; }; } }
                return \"\" + s;
            } } } }",
        )],
        &[],
    );
    assert!(errors.contains("non-static.cant.be.ref"), "{errors}");
    let errors = common::compare_diagnostics(
        "local-record-error-order",
        &[(
            "Main.java",
            "class Main { void m() { new Object() { void h() {
                int b = \"\";
                record R(int q) { int h() { return \"\"; } class M { int z = \"\"; } }
                int d = \"\";
                class L { int y = \"\"; static class N { int z = \"\"; } }
                int f = \"\";
            } }; } }",
        )],
        &[],
    );
    assert!(errors.contains("7 errors"), "{errors}");
    let output = common::compare_program(
        "local-record-in-anonymous-class",
        r#"package demo;
public class Main {
    static class B { Object q() { return "B"; } }
    static Object m(int p) {
        return new B() {
            int f = 9;
            Object q() {
                record S(int s) { }
                class Q { Object g() { return new R(new S(p + f)).h(); } record R(S s) { Object h() { return s; } } }
                record T() { static Object t = new Object() { public String toString() { return "t" + new S(3); } }; }
                return new Q().g() + "" + T.t;
            }
        }.q();
    }
    public static void main(String[] args) { System.out.println(m(1)); }
}
"#,
    );
    assert_eq!(output, b"S[s=10]tS[s=3]\n");
}

#[test]
fn unassigned_variables_in_member_classes_are_reported_like_assign_analyzer() {
    let errors = common::compare_diagnostics(
        "unassigned-in-member-classes",
        &[(
            "Main.java",
            "class Main { static void p(Object o) { } void m() {
                int a; new Object() { int z = a; void f() { p(a); } class I { int y = a; } };
                int b; new Object() { void f() { p(b); } class I { int y = b; } int z = b; };
                int c; class L { class I { void h() { p(c); } } int z = c; class J { int q = c; } }
                int d; new Object() { class I { class J { int z = d; } int y = d; } void f() { p(d); } };
                int e; new Object() { Object o = new Object() { int y = e; }; int z = e; };
            } }",
        )],
        &[],
    );
    let count = if common::javac_major() >= 24 { "14 errors" } else { "6 errors" };
    assert!(errors.contains(count), "{errors}");
}

#[test]
fn initializers_create_anonymous_subclasses_of_capturing_local_classes() {
    let output = common::compare_program(
        "local-superclass-in-initializer",
        "package demo; class Main {
                static void m(int a) {
                    class L { void h(Object o) {
                        new Object() { {
                            abstract class K extends L { }
                            if (o instanceof String) new K() { }.h(3);
                            System.out.print(o);
                        } };
                        System.out.print(a);
                    } }
                    new L().h(\"x\");
                }
                public static void main(String[] args) { m(5); }
            }",
    );
    assert_eq!(output, b"35x5");
    let output = common::compare_program(
        "local-class-in-initializer",
        "package demo; class Main {
                static void m(int a) {
                    new Object() { {
                        int b = a + 1;
                        class K { void f() { System.out.print(a + b); } }
                        new Object() { { new K().f(); } void g() { new K().f(); } }.g();
                        new K() { void g() { f(); } }.g();
                    } };
                }
                public static void main(String[] args) { m(5); }
            }",
    );
    assert_eq!(output, b"111111");
}

#[test]
fn initializers_do_not_see_the_parameters_of_the_constructor() {
    let output = common::compare_program(
        "initializer-local-named-like-parameter",
        r#"package demo;
import java.util.function.IntUnaryOperator;
public class Main {
    static class Constant { { final int c = 105; } Constant(int c) { System.out.print(c + " "); } }
    static class Blank { { final int c; c = 1; int d; } Blank(int c, int d) { c += d; System.out.print(c + " "); } }
    static class Captured {
        { int c = 0; c++; }
        Captured(long c) {
            class A { void f() { class B { void g() { System.out.print(c + " "); } } new B().g(); } }
            Runnable r = () -> new A().f();
            r.run();
        }
    }
    static class Final {
        { int c = 1; c = 2; Runnable r = () -> { int d = 4; d++; System.out.print(d + " "); }; r.run(); }
        IntUnaryOperator f = c -> { c++; return c; };
        Final(final int c, final int d) { System.out.print(f.applyAsInt(c) + d + " "); }
    }
    static class Value {
        int x = switch (hashCode()) { case 0: yield 1; default: final int c = 7; yield c - c; };
        int y = switch (hashCode()) { case 0: yield 1; default: int c; yield 2; };
        Value(int c) { c++; System.out.print(c + " "); }
    }
    static class Reassigned { { int c = 1; Runnable r = () -> System.out.print(c + " "); r.run(); } Reassigned(int c) { c++; } }
    public static void main(String[] args) {
        new Constant(1); new Blank(2, 1); new Captured(4); new Final(5, 1); new Value(7); new Reassigned(0);
    }
}
"#,
    );
    assert_eq!(output, b"1 3 4 5 7 8 1 ");
    let errors = common::compare_diagnostics(
        "initializer-local-errors",
        &[(
            "Main.java",
            "class Main {
                { int c = 1; Runnable r = () -> System.out.println(c); c++; }
                { final int d = 1; d = 2; }
                Main(int c, int d) { d++; Runnable r = () -> System.out.println(c); }
                Main(final int d) { d = 3; }
            }",
        )],
        &[],
    );
    assert!(errors.contains("compiler.err"), "{errors}");
}

#[test]
fn members_in_local_records_keep_captures_when_another_class_has_errors() {
    for (name, kind) in [
        ("record", "record R()"),
        ("enum", "enum R"),
        ("interface", "interface R"),
    ] {
        let start = if name == "enum" { "A;" } else { "" };
        let modifier = if name == "interface" { "default" } else { "" };
        let source = format!(
            "package demo; class Main {{ void run() {{ {kind} {{ {start}
                {modifier} Object go(String y) {{ return new Object() {{ class M {{ Object o = y; }} }}; }}
            }} }} }}"
        );
        let errors = common::compare_diagnostics(
            &format!("static-local-member-{name}"),
            &[("Main.java", &source), ("Bad.java", "class Bad { int i = \"\"; }")],
            &[],
        );
        assert!(errors.contains("1 error"), "{errors}");
    }
    common::compare_diagnostics(
        "member-of-erroneous-anonymous",
        &[(
            "Main.java",
            "package demo; class Main { Object run(String y) {
                return new Object(1) { class M { Object o = y; int i = y; } };
            } }",
        )],
        &[],
    );
}

#[test]
fn classes_do_not_capture_for_a_superclass_declared_later() {
    common::compare_class_files(
        "later-superclass-capture",
        &[(
            "Main.java",
            r#"package demo;
import java.util.function.Supplier;
public class Main {
    static class B { String q() { return "B"; } }
    static String run(Object x) {
        return new B() {
            class First extends B {
                String q() {
                    class Local extends Later { }
                    return new Later() { }.q() + new Local().q() + new Member().q();
                }
                class Member extends Later { }
            }
            class Later extends B { String q() { return "" + x; } }
            class Last extends Later { }
            String q() { return new First().q() + new Last().q(); }
        }.q();
    }
    static String referenced(Object x) {
        return new B() {
            class First extends B {
                Supplier<B> later = Later::new;
                class Member extends Later { }
            }
            class Later extends B { String q() { return "" + x; } }
            String q() { return new First().later.get().q(); }
        }.q();
    }
    public static void main(String[] args) { System.out.println(run("x") + referenced("y")); }
}
"#,
        )],
        &[
            "demo.Main$1$First$1",
            "demo.Main$1$First$1Local",
            "demo.Main$1$First$Member",
            "demo.Main$1$Last",
            "demo.Main$2$First$Member",
        ],
    );
}

#[test]
fn effective_finality_follows_the_variable_in_lambdas() {
    let source = |body: &str| {
        format!(
            r#"package demo;
import java.util.function.Supplier;
public class Main {{
    static String run(String w) {{
        class User {{
            String go() {{
                Supplier<String> s = () -> {{ {body} }};
                return s.get();
            }}
        }}
        return new User().go();
    }}
    public static void main(String[] args) {{ System.out.println(run("w")); }}
}}
"#
        )
    };
    for (name, body, expected) in [
        ("block", "String r = w; { int w = 0; w++; r += w; } return r + w;", "w1w\n"),
        ("loop", "String r = \"\"; for (int w = 0; w < 3; w++) r += w; return r + w;", "012w\n"),
        (
            "nested",
            "{ int w = 0; w++; } Supplier<String> t = () -> w; return t.get();",
            "w\n",
        ),
    ] {
        let output = common::compare_program(&format!("own-variable-{name}"), &source(body));
        assert_eq!(String::from_utf8(output).unwrap(), expected);
    }
    let workspace = Workspace::new("own-variable-names");
    let file = workspace.0.join("Main.java");
    fs::write(&file, source("String r = w; { int w = 0; w++; r += w; } return r + w;")).unwrap();
    let variables = |mut compiler: std::process::Command, out: &str| {
        let out = workspace.0.join(out);
        success(compiler.args(["-g", "-d"]).arg(&out).arg(&file));
        let output = success(
            jdk("javap")
                .args(["-p", "-l", "-cp"])
                .arg(&out)
                .arg("demo.Main$1User"),
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let reference = variables(jdk("javac"), "reference");
    assert_eq!(variables(ravac(), "ours"), reference);
    for (name, body) in [
        ("own", "String r = w; { int w = 0; w++; Supplier<Object> t = () -> w; } return r + w;"),
        ("outer", "{ int w = 0; w++; } w = \"\"; return w;"),
        ("nested", "Supplier<String> t = () -> { w = \"\"; return w; }; return t.get();"),
    ] {
        let errors = common::compare_diagnostics(
            &format!("own-variable-error-{name}"),
            &[("Main.java", &source(body))],
            &[],
        );
        assert!(errors.contains("cant.ref.non.effectively.final.var"), "{errors}");
    }
}

#[test]
fn pattern_bindings_in_class_bodies_hide_the_enclosing_locals_they_shadow() {
    let workspace = Workspace::new("inner-binding-shadows-capture");
    let file = workspace.0.join("Main.java");
    fs::write(
        &file,
        r#"
package demo;

import java.util.function.Supplier;

public class Main {
    record R(Object v) {}
    static String anonymous(Object o) {
        String k; int j = 0; j++;
        Object a = new Object() { public String toString() { return o instanceof String k ? k : "n"; } };
        Object b = new Object() { public String toString() { return o instanceof R(String k) ? k : "r"; } };
        Object c = new Object() {
            public String toString() { if (!(o instanceof Integer j)) return "i"; return "" + j; }
        };
        return a + " " + b + " " + c;
    }
    static String scopes(Object o, int n) {
        String k = "outer";
        class After {
            String branch(Object q) { if (!(q instanceof String k)) return "n"; return k; }
            String loop(Object q) { while (!(q instanceof String k)) q = "w"; return k; }
            String counted(Object q) { for (int i = 0; !(q instanceof String k); i++) q = "f" + i; return k; }
            String repeated(Object q) {
                do { if (q instanceof R) q = "d"; else q = "" + q; } while (!(q instanceof String k));
                return k;
            }
            String labeled(Object q) { l: while (!(q instanceof String k)) { q = "l"; continue l; } return k; }
            String cases(Object q) {
                switch (q) {
                    case String k when k.isEmpty(): return "e";
                    case CharSequence s when s instanceof String k: return k;
                    default: return "d";
                }
            }
            String group(Object q) {
                switch (n) { case 1: String k = "one"; return k; default: k = "two"; return k; }
            }
        }
        class Ended {
            String branch(Object q) { if (q instanceof String k) return k + "!"; return k; }
        }
        class Left {
            String loop(Object q) { while (!(q instanceof String k)) { if (q != null) break; } return k; }
            String labeled(Object q) { l: if (!(q instanceof String k)) break l; return k; }
        }
        After a = new After();
        return a.branch(o) + a.loop(o) + a.counted(o) + a.repeated(o) + a.labeled(o) + a.cases(o)
            + a.group(o) + new Ended().branch(o) + new Left().loop(o) + new Left().labeled(o);
    }
    static String lambdas(Object o) {
        int k = 7;
        class Bound { Supplier<String> m(Object q) { return () -> q instanceof String k ? k : "n"; } }
        class Both {
            int g() { return k; }
            Supplier<String> m(Object q) { return () -> { if (!(q instanceof String k)) return "n"; return k; }; }
            Supplier<String> own(Object q) { return () -> { String k = "own"; return k + q; }; }
        }
        Supplier<Supplier<String>> s = new Supplier<>() {
            public Supplier<String> get() { return () -> o instanceof String k ? k : "n"; }
        };
        Both both = new Both();
        return new Bound().m(o).get() + both.m(o).get() + both.own(o).get() + both.g() + s.get().get();
    }
    static String shadowed(Object o) {
        String k;
        Supplier<String> s = () -> {
            class Inner { String m(Object q) { return q instanceof String k ? k : "n"; } }
            return new Inner().m(o);
        };
        Supplier<String> t = () -> new Object() { String m(String k) { return k; } }.m("p");
        return s.get() + t.get();
    }
    public static void main(String[] args) {
        for (Object o : new Object[] { "s", 1, new R("r") }) {
            System.out.println(anonymous(o) + " " + scopes(o, 1) + " " + lambdas(o) + shadowed(o));
        }
    }
}
"#,
    )
    .unwrap();
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
    for (mut compiler, out) in [(jdk("javac"), &reference), (ravac(), &ours)] {
        success(compiler.args(["--release", "21", "-d"]).arg(out).arg(&file));
    }
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    // Captured variables are the `val$` fields and constructor parameters.
    let members = |classes: &std::path::Path, class: &str| {
        let class = format!("demo.Main{class}");
        success(jdk("javap").args(["-s", "-p", "-cp"]).arg(classes).arg(class)).stdout
    };
    for class in [
        "", "$1", "$2", "$3", "$4", "$5", "$1After", "$1Ended", "$1Left", "$1Bound", "$1Both",
        "$1Inner",
    ] {
        assert_eq!(
            String::from_utf8(members(&ours, class)).unwrap(),
            String::from_utf8(members(&reference, class)).unwrap(),
            "{class}"
        );
    }
    common::compare_diagnostics(
        "inner-binding-clashes",
        &[(
            "Main.java",
            r#"import java.util.function.Supplier;
class Main {
    static void f(Object o) {
        String k = "a"; k += "b";
        Supplier<String> s = () -> o instanceof String k ? k : "n";
        class L {
            String m(Object q, String k) { return q instanceof String k ? k : "n"; }
            Supplier<String> n(Object q) { int k = 1; return () -> q instanceof String k ? k : "n"; }
            String ended(Object q) { if (q instanceof String k) return k; return k; }
            String left(Object q) { while (!(q instanceof String k)) { break; } return k; }
        }
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn qualified_this_preserves_the_declarations_of_shadowed_variables() {
    let source = r#"class Outer<T extends Comparable<T>, U extends T> {
    T top; U lower;
    class Inner<T extends Comparable<T>> {
        void copy(T local) {
            var owner = Outer.this;
            owner.top = owner.lower;
            Comparable<? super U> upper = Outer.this.lower;
            T wrong = Outer.this.top;
            Outer.this.top = local;
        }
    }
}"#;
    let diagnostics = common::compare_diagnostics(
        "qualified-this-type-variables",
        &[("Outer.java", source)],
        &["-Xlint:unchecked", "-Werror"],
    );
    assert!(diagnostics.contains("2 errors"));
}

#[test]
fn implicit_member_owners_preserve_shadowed_type_parameters() {
    let output = common::compare_program(
        "shadowed-member-owner",
        r#"package demo;
class Base<X extends CharSequence> {
    X text;
    class Item<Y> { X outer() { return text; } }
}
public class Main<T extends CharSequence> extends Base<T> {
    class Nested<T extends Number> {
        Item<T> item = Main.this.new Item<T>();
        <U> Item<U> map(U value) { return Main.this.new Item<>(); }
        <U> Item<U> copy(Item<U> supplied) { return supplied; }
        <U> Item<U> supply(java.util.function.Supplier<U> f) { return map(f.get()); }
        String read() {
            return select(item.outer()) + select(map(1).outer())
                + select(this.<T>copy(item).outer()) + select(supply(() -> 1).outer());
        }
    }
    static String select(CharSequence value) { return value.toString(); }
    static String select(Number value) { return "number"; }
    public static void main(String[] args) {
        Main<String> outer = new Main<>();
        outer.text = "ok";
        System.out.println(outer.new Nested<Integer>().read());
    }
}"#,
    );
    assert_eq!(output, b"okokokok\n");
    let diagnostics = common::compare_diagnostics(
        "wrong-shadowed-member-owner",
        &[(
            "Outer.java",
            r#"class Outer<T> {
    class Nested<T> {
        Outer<T>.Nested<T> wrong() { return new Nested<T>(); }
        Nested<T> foreign(Outer<T> supplied) { return supplied.new Nested<T>(); }
        <U> Nested<U> map(U u) { return new Nested<U>(); }
    }
    void reject(Outer<String>.Nested<Integer> nested) {
        Outer<Integer>.Nested<Long> wrong = nested.map(2L);
    }
}
class Bound<T extends Comparable<T>> {
    class Nested<T extends Comparable<T>> {
        Bound<T>.Nested<T> wrong() { return new Nested<>(); }
    }
}"#,
        )],
        &[],
    );
    assert!(diagnostics.contains("4 errors"));
}

#[test]
fn method_bounds_preserve_the_enclosing_type_inside_and_outside_the_declaration() {
    let output = common::compare_program(
        "shadowed-method-bound-body",
        r#"package demo;
class Base<X extends CharSequence> {
    X text;
    class Item<Y> { X outer() { return text; } }
}
public class Main<T extends CharSequence> extends Base<T> {
    class M<T extends Number> extends Item<T> {
        <U extends M<?>, V extends U> String read(V member) { return pick(member.outer()); }
        <U extends Item<T>> U member(U u) { return u; }
        class Box<X> { <U extends M<?>> Box(U u) {} }
    }
    static String pick(CharSequence s) { return s.toString(); }
    static String pick(Number n) { return "number"; }
    public static void main(String[] args) {
        Main<String> owner = new Main<>();
        owner.text = "ok";
        Main<String>.M<Integer> receiver = owner.new M<>();
        Main<String>.M<Long> arg = owner.new M<>();
        receiver.new Box<>(arg);
        System.out.println(receiver.read(arg));
        System.out.println(receiver.member(owner.new Item<Integer>()).outer());
    }
}"#,
    );
    assert_eq!(output, b"ok\nok\n");
    common::compare_diagnostics(
        "shadowed-method-bound-returns",
        &[(
            "P.java",
            r#"class P<T> {
    T value;
    class Base { T get() { return value; } }
    class M<T> extends Base {
        <U extends M<?>> T wrong(U arg) { return arg.get(); }
    }
    Integer test(P<String>.M<Integer> arg) { return arg.wrong(arg); }
}"#,
        )],
        &[],
    );
}

#[test]
fn method_bounds_follow_the_owners_in_the_source_or_the_classfile_signature() {
    let lib = r#"public class Host<T> {
    public class M<T> {
        public <U extends M<?>> U implicit(U value) { return value; }
        public <U extends Host<T>.M<?>> U explicit(U value) { return value; }
    }
}"#;
    let client = r#"class Use {
    void test(Host<String>.M<Integer> recv, Host<String>.M<Long> outer, Host<Integer>.M<Long> inner) {
        recv.implicit(outer);
        recv.implicit(inner);
        recv.explicit(outer);
        recv.explicit(inner);
    }
}"#;
    let source = common::compare_diagnostics(
        "shadowed-method-bound-source",
        &[("Host.java", lib), ("Use.java", client)],
        &[],
    );
    let workspace = Workspace::new("shadowed-method-bound-lib");
    fs::write(workspace.0.join("Host.java"), lib).unwrap();
    success(
        jdk("javac")
            .current_dir(&workspace.0)
            .args(["--release", "21", "Host.java"]),
    );
    let binary = common::compare_diagnostics(
        "shadowed-method-bound-classfile",
        &[("Use.java", client)],
        &["-cp", workspace.0.to_str().unwrap()],
    );
    assert!(source.contains("Use.java:4:") && source.contains("Use.java:5:"));
    assert!(binary.contains("Use.java:3:") && binary.contains("Use.java:5:"));
    common::compare_diagnostics(
        "shadowed-method-bound-override",
        &[
            ("Host.java", lib),
            (
                "Sub.java",
                r#"class Sub extends Host<String>.M<Integer> {
    Sub(Host<String> owner) { owner.super(); }
    @Override public <U extends Host<String>.M<?>> U implicit(U value) { return value; }
    public <U extends Host<String>.M<?>> U explicit(U value) { return value; }
}"#,
            ),
        ],
        &[],
    );
}

#[test]
fn qualified_this_accepts_a_dotted_type_name() {
    compare_classes(
        "inner-dotted-this",
        r#"package demo;
        public class Main {
            String name = "outer";
            class Mid {
                String name = "mid";
                class Deep {
                    String names() { return demo.Main.Mid.this.name + Main.Mid.this.name + Main.this.name; }
                }
            }
            public static void main(String[] args) { System.out.println(new Main().new Mid().new Deep().names()); }
        }"#,
        &["Mid$Deep"],
        &[],
    );
}

#[test]
fn enclosing_methods_of_classes_in_initializer_lambdas_match_javac() {
    compare_classes(
        "inner-initializer-lambdas",
        r#"
package demo;

public class Main {
    static Runnable s = () -> { class SL { } new SL(); new Object() { }; };
    Runnable f = () -> { class FL { } new FL(); };
    { Runnable r = () -> { class BL { } new BL(); }; r.run(); }
    static { Runnable r = () -> new Object() { }; r.run(); }
    { class Direct { } new Direct(); }
    Main(int x) { }
    Main(String s) { }
    void m() { Runnable r = () -> { class ML { } }; }
    void p(int x) { class C { { Runnable r = () -> { class W { } new W(); }; } int g() { return x; } } }
    class Inner { Runnable g = () -> { class IL { } }; }
    enum En { A; Runnable h = () -> { class EnL { } }; En() { } }
    interface I { Runnable k = () -> new Object() { }; }

    public static void main(String[] args) {
        s.run();
        new Main("x").f.run();
        System.out.println(I.k != null);
    }
}
"#,
        &[
            "1",
            "2",
            "1SL",
            "1FL",
            "1BL",
            "1Direct",
            "1ML",
            "1C$1W",
            "Inner$1IL",
            "En$1EnL",
            "I$1",
        ],
        &[],
    );
}

#[test]
fn enclosing_methods_have_the_constructors_binary_descriptor() {
    common::compare_class_files(
        "enclosing-constructors",
        &[(
            "Main.java",
            r#"package demo;
public class Main {
    static void show(Object o) {
        Class<?> c = o.getClass();
        System.out.println(c + " " + c.getEnclosingConstructor() + " " + c.getEnclosingMethod());
    }
    enum E {
        A(1), B("s", 2);
        E(int i) {
            class L { }
            show(new L());
            show(new Object() { });
            Runnable r = () -> new Object() { };
            r.run();
        }
        E(String s, int i) { show(new Object() { }); }
    }
    enum Arguments {
        A((java.util.concurrent.Callable<?>) () -> new Object() { }),
        B(switch (E.A) { default -> { class L { } yield new L(); } });
        Arguments(Object o) { }
    }
    class Inner {
        Inner() { show(new Object() { }); }
        Inner(Main m) { class L { } show(new L()); }
    }
    record R(int i, String s) {
        R { show(new Object() { }); }
        R(int i) { this(i, ""); show(new Object() { }); }
    }
    static void local(Object z) {
        class K {
            K(int i) {
                class L { }
                show(new L());
                Runnable r = () -> new Object() { };
                r.run();
                System.out.println(z);
            }
        }
        new K(1);
    }
    Object field = switch (1) { default -> { class F { } yield new F(); } };
    public static void main(String[] args) {
        E.A.name();
        Arguments.A.name();
        Main main = new Main();
        main.new Inner();
        main.new Inner(main);
        new R(1);
        local("z");
        show(main.field);
    }
}
"#,
        )],
        &[
            "demo.Main$E$1L",
            "demo.Main$E$1",
            "demo.Main$E$2",
            "demo.Main$E$3",
            "demo.Main$Arguments$1",
            "demo.Main$Arguments$1L",
            "demo.Main$Inner$1",
            "demo.Main$Inner$1L",
            "demo.Main$R$1",
            "demo.Main$R$2",
            "demo.Main$1K$1L",
            "demo.Main$1K$1",
            "demo.Main$1F",
        ],
    );
    let errors = common::compare_diagnostics(
        "duplicate-local-class-in-enum-constant",
        &[(
            "Main.java",
            "enum Main { A(switch (1) { default -> { class L {} class L {} yield 1; } }); Main(int i) {} }",
        )],
        &[],
    );
    assert!(errors.contains("kindname.variable, A"), "{errors}");
}

#[test]
fn outer_instance_fields_count_the_enclosing_types() {
    compare_classes(
        "inner-outer-this",
        r#"
package demo;

public class Main {
    int v = 1;
    class A {
        class B { int get() { return v; } }
    }
    int m() {
        return new Object() {
            class C { int get() { return v + 1; } }
            int run() { return new C().get(); }
        }.run();
    }

    public static void main(String[] args) {
        Main main = new Main();
        System.out.println(main.new A().new B().get() + main.m());
    }
}
"#,
        &["A$B", "1", "1$C"],
        &[],
    );
}

#[test]
fn local_class_members_can_have_type_arguments_in_a_generic_scope() {
    let output = common::compare_program(
        "local-member-type-arguments",
        r#"package demo;
public class Main<T> {
    T value;
    Main(T value) { this.value = value; }
    void run() {
        class Local {
            class Box<X> {
                X x;
                Box(X x) { this.x = x; }
                T outer() { return value; }
            }
        }
        Local owner = new Local();
        Local.Box<Integer> a = owner.new Box<>(42);
        Local.Box<String> b = owner.new Box<String>("inner");
        System.out.println(a.x + ":" + b.x + ":" + a.outer());
    }
    public static void main(String[] args) { new Main<>("outer").run(); }
}"#,
    );
    assert_eq!(output, b"42:inner:outer\n");
}

#[test]
fn subclasses_of_local_types_keep_their_enclosing_type_arguments() {
    let w = Workspace::new("local-supertype-signatures");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        public class Main<T> {
            void test() {
                class Local {}
                class Generic<U> {}
                class Named extends Local implements java.io.Serializable {}
                class Raw extends Generic {}
                new Local() {};
                new Generic() {};
            }
            static <U> void other() {
                class StaticLocal {}
                class Named extends StaticLocal {}
            }
            public static void main(String[] args) { new Main<String>().test(); other(); }
        }"#,
    )
    .unwrap();
    let signatures = |mut compiler: std::process::Command, out: &str| {
        let out = w.0.join(out);
        success(
            compiler
                .args(["--release", "21", "-d"])
                .arg(&out)
                .arg(&file),
        );
        execute(&out);
        ["1", "2", "1Named", "2Named", "1Raw"].map(|suffix| {
            javap(&out, &format!("demo.Main${suffix}"))
                .lines()
                .find_map(|line| line.strip_prefix("Signature: // ").map(str::to_owned))
        })
    };
    let expected = signatures(jdk("javac"), "reference");
    assert_eq!(
        expected[2].as_deref(),
        Some("Ldemo/Main$1Local;Ljava/io/Serializable;")
    );
    assert_eq!(signatures(ravac(), "ours"), expected);
}

#[test]
fn local_class_bounds_name_enclosing_type_variables() {
    let w = Workspace::new("local-bounds-enclosing-variables");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main<C extends Number> {
    C c;
    static <T extends Comparable<T>> T max(List<T> xs) {
        class Best<U extends T> {
            U v;
            void see(U u) { if (v == null || u.compareTo(v) > 0) v = u; }
        }
        Best<T> b = new Best<>();
        for (T x : xs) b.see(x);
        Best<T> e = new Best<T>();
        e.see(b.v);
        Best<? extends T> w = e;
        T first = w.v;
        Best<?> any = b;
        Comparable<T> c = any.v;
        return first.compareTo(b.v) == 0 && c != null ? first : null;
    }
    String inClass() {
        class L<U extends C, V extends List<? extends U>> {
            U u; V v;
            L(U u, V v) { this.u = u; this.v = v; }
            int sum() { int s = u.intValue(); for (U x : v) s += x.intValue(); return s; }
        }
        L<C, List<C>> l = new L<>(c, List.of(c));
        L<C, List<C>> k = new L<C, List<C>>(c, List.of(c, c)) {};
        Function<C, L<C, List<C>>> f = x -> new L<>(x, List.of());
        return l.sum() + ":" + k.sum() + ":" + f.apply(c).sum();
    }
    static <T extends Number> String nested(T t) {
        class A<S extends T> {
            S s;
            String m() {
                class B<U extends S, V extends T> { U u; V v; }
                B<S, T> b = new B<>();
                b.u = s; b.v = t;
                return "" + b.u.intValue() + b.v.intValue();
            }
            class M<W extends S> { W w; }
        }
        A<T> a = new A<>();
        a.s = t;
        A<T>.M<T> m = a.new M<>();
        m.w = t;
        Supplier<A<T>> make = A<T>::new;
        return a.m() + m.w + (make.get().s == null);
    }
    public static void main(String[] args) {
        System.out.println(max(List.of(3, 9, 4)));
        Main<Integer> m = new Main<>();
        m.c = 5;
        System.out.println(m.inClass());
        System.out.println(nested(7));
    }
}"#,
    )
    .unwrap();
    let compiled = |mut compiler: std::process::Command, out: &str| {
        let out = w.0.join(out);
        success(
            compiler
                .args(["--release", "21", "-d"])
                .arg(&out)
                .arg(&file),
        );
        let signatures = ["1Best", "1L", "1A", "1A$1B", "1A$M"].map(|suffix| {
            javap(&out, &format!("demo.Main${suffix}"))
                .lines()
                .filter(|line| line.starts_with("Signature: "))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
        (execute(&out).stdout, signatures)
    };
    let expected = compiled(jdk("javac"), "reference");
    assert_eq!(expected.0, b"9\n10:15:5\n777true\n");
    assert!(expected.1[0].contains(&"Signature: // <U:TT;>Ljava/lang/Object;".to_owned()));
    assert_eq!(compiled(ravac(), "ours"), expected);
}

/// The enclosing variables are those in scope at the declaration: a member of a local class takes
/// its owner's arguments, and a constructor's variables are found despite captures and an enum's
/// name and ordinal.
#[test]
fn local_class_bounds_bind_the_variables_in_scope() {
    let output = common::compare_program(
        "local-bounds-variables-in-scope",
        r#"package demo;
import java.util.*;
public class Main {
    static <T extends Comparable<? super T>> T nested(List<T> l) {
        class Box<S> {
            class Cell<W extends S> {
                W w; T best;
                void see(T x) { if (best == null || x.compareTo(best) > 0) best = x; }
            }
        }
        Box<Object>.Cell<String> c = new Box<Object>().new Cell<>();
        for (T x : l) c.see(x);
        return c.best;
    }
    static <T extends Comparable<? super T>> T max(List<? extends T> ts) {
        class Best<U extends T> { U v; void see(U u) { if (v == null || u.compareTo(v) > 0) v = u; } }
        Best<T> b = new Best<>();
        for (T x : ts) b.see(x);
        return b.v;
    }
    static <T extends Number> String captured(T t, int k) {
        int cap = k + 1;
        class A {
            String s;
            <Q extends T> A(Q q) {
                class L<U extends Q> { U u; L(U u) { this.u = u; } <R extends Q> R id(R r) { return r; } }
                L<Q> l = new L<>(q);
                s = "" + l.u.intValue() + l.id(q).intValue() + cap;
            }
        }
        return new A(t).s;
    }
    enum E {
        A(1), B("two");
        final String s;
        <X extends Comparable<X>> E(X x) {
            class L<U extends X> { U u; L(U u) { this.u = u; } <R extends X> int cmp(R r) { return r.compareTo(x); } }
            L<X> w = new L<>(x);
            s = "" + w.u.compareTo(x) + w.cmp(x);
        }
    }
    public static void main(String[] args) {
        System.out.println(nested(List.of(3, 9, 4)) + " " + max(List.of(3, 9, 4)) + " " + captured(3, 4) + " " + E.A.s + E.B.s);
    }
}"#,
    );
    assert_eq!(output, b"9 9 335 0000\n");
}

/// The variables of the enclosing types are not those of the wildcard's type: `Box<String>.Cell<?>`
/// has no argument within `S`.
#[test]
fn local_class_wildcards_are_not_within_the_owners_variables() {
    common::compare_diagnostics(
        "local-bounds-owner-variables",
        &[(
            "Main.java",
            r#"import java.util.*;
public class Main {
    static <T, N extends Number> void m() {
        class Box<S> {
            class Cell<W extends S> { W w; }
            class Other<W extends T> { W w; }
            void f(List<Cell<?>> l, List<Box<String>.Cell<?>> k, List<Other<?>> o) {
                List<? extends Cell<? extends S>> a = l;
                List<? extends Box<String>.Cell<? extends S>> b = k;
                Box<String>.Cell<? extends S>[] c = (Box<String>.Cell<?>[]) null;
                List<? extends Other<? extends T>> d = o;
            }
        }
        class Num<S extends N> {
            class Cell<W extends S> { W w; }
            void f(List<Cell<?>> l) {
                List<? extends Cell<? extends N>> a = l;
                List<? extends Cell<? extends Number>> b = l;
                List<? extends Cell<? extends S>> d = l;
            }
        }
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn local_class_bounds_on_enclosing_type_variables_are_checked() {
    common::compare_diagnostics(
        "local-bounds-enclosing-variables-errors",
        &[(
            "Main.java",
            r#"public class Main<C> {
    static <T extends Number> void f(T t) {
        class G<U extends T> { U u; }
        G<T> a = new G<String>();
        G<Object> b = null;
        G<Integer> c = new G<>();
        String s = new G<T>().u;
        G<?> w = new G<T>();
        String r = w.u;
        record P<U extends T>(U u) {}
    }
    void g() {
        class L<U extends C> { U u; }
        L<String> l = new L<>();
        interface I<U extends C> {}
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn dollar_is_part_of_a_declared_simple_name() {
    compare_classes(
        "named-inner-dollar",
        r#"package demo;
public class Main {
    static class A$B { static class B {} }
    static class A { static class A$B {} }
    public static void main(String[] args) {
        System.out.println(A$B.B.class.getName());
        System.out.println(A.A$B.class.getName());
    }
}"#,
        &["A$B$B", "A$A$B"],
        &[],
    );
}

#[test]
fn package_lookup_uses_declared_names_of_nested_classes() {
    let library = r#"package p;
public class Outer {
    public static class Base { public static class Inherited {} }
    public static class Inner extends Base {
        public static class Nested {}
        static class Hidden {}
    }
    private static class Priv {}
    public static class A$B {}
    Object anonymous() { return new Object() {}; }
    Object local() { class Local {} return new Local(); }
}"#;
    let w = Workspace::new("flat-name-library");
    std::fs::write(w.0.join("Outer.java"), library).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", ".", "Outer.java"]),
    );
    common::compare_diagnostics(
        "binary-local-diamond-name",
        &[(
            "p/Use.java",
            "package p; class Use { Object local() { return new Outer$1Local<>(); } }",
        )],
        &["-classpath", w.0.to_str().unwrap()],
    );
    for field in [
        "p.Outer.Inner",
        "p.Outer$Inner",
        "p.Outer$Inner.Nested",
        "p.Outer$Inner.Missing",
        "p.Outer$Inner.Hidden",
        "p.Outer$Inner.Inherited",
        "p.Outer$Priv",
        "p.Outer$1",
        "p.Outer$1Local",
        "p.Outer.A$B",
        "p.Top$Level",
    ] {
        let src = format!("package p; class Use {{ {field} field; }} class Top$Level {{}}");
        common::compare_diagnostics(
            "flat-name-source",
            &[("Outer.java", library), ("Use.java", &src)],
            &[],
        );
        common::compare_diagnostics(
            "flat-name-binary",
            &[("Use.java", &src)],
            &["-cp", w.0.to_str().unwrap()],
        );
    }
    for field in ["Outer$Inner", "Outer$Inner.Nested"] {
        let src = format!("package p; class Use {{ {field} field; }}");
        common::compare_diagnostics(
            "flat-name-simple-source",
            &[("Outer.java", library), ("Use.java", &src)],
            &[],
        );
        common::compare_diagnostics(
            "flat-name-simple-binary",
            &[("Use.java", &src)],
            &["-cp", w.0.to_str().unwrap()],
        );
    }
}

#[test]
fn missing_supertype_keeps_independent_call_diagnostics() {
    common::compare_diagnostics(
        "missing-supertype-call",
        &[(
            "T.java",
            "package p; class T { static class A {} void accept(A a) {} class B extends p.T$A { B(){super(1);} } void f(){accept(new B());} }",
        )],
        &[],
    );
}

#[test]
fn anonymous_constructors_throw_what_their_initializers_throw() {
    compare_classes(
        "anonymous-initializer-throws",
        r#"
package demo;

import java.io.*;

public class Main {
    static class Base {
        Base() throws InterruptedException, CloneNotSupportedException, IOException {}
    }
    static int read() throws FileNotFoundException { return 1; }
    static Object make(boolean fail) throws Exception {
        return new Base() {
            { if (fail) throw new IOException("init"); }
            int x = read();
        };
    }
    public static void main(String[] args) throws Exception {
        boolean empty = args.length < 1;
        try {
            new Object() { { if (empty) throw new IOException("caught"); } };
        } catch (IOException e) {
            System.out.println(e.getMessage());
        }
        System.out.println(make(false).getClass().getName());
        Object plain = new Base() {};
        Object generic = new Generic(IOException.class) { { read(); } };
        Object bound = new Bound<RuntimeException>() { { read(); } };
        Object nested = new Object() { { new Object() { { read(); } }; } };
        Object unchecked = new Unchecked() {};
    }
    static class Generic {
        <E extends Exception> Generic(Class<E> type) throws E {}
    }
    static class Bound<E extends Exception> {
        Bound() throws E {}
    }
    static class Unchecked {
        Unchecked() throws IllegalStateException, IOException, Error {}
    }
}
"#,
        &["1", "2", "3", "4", "5", "6", "6$1", "7"],
        // Newer javac can reuse a preceding class's line for a synthetic return.
        if common::javac_major() >= 24 {
            &["-g:source"]
        } else {
            &[]
        },
    );
}

#[test]
fn anonymous_classes_implement_local_interfaces() {
    compare_classes(
        "anonymous-local-interface",
        r#"package demo;
import java.lang.annotation.*;
interface I { default String m() { return "top"; } }
public class Main {
    @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
    interface J { default String m() { return "member"; } }
    String x = "x";
    static String kinds(int k) {
        String before = new I() {}.m() + new J() {}.m();
        interface I { String a(); default String d() { return "d" + a(); } static String s() { return "s"; } }
        interface J extends I, Comparable<J> { default int compareTo(J o) { return 7; } }
        abstract class L implements I { final String s; L(String s, int n) { this.s = s + n + k; } }
        record R(int v) implements I { public String a() { return "R" + v; } }
        enum E implements I { ONE { public String a() { return "one"; } }, TWO; public String a() { return name(); } }
        I i = new @A I() { public String a() { return "a" + k; } };
        J j = new J() { public String a() { return "j" + k; } };
        L l = new L("l", 4) { public String a() { return s; } };
        String local = i.d() + I.s() + j.d() + j.compareTo(j) + l.d() + new R(1).d() + E.ONE.d() + E.TWO.d();
        Class<?> c = i.getClass();
        return before + local + c.getSuperclass().getSimpleName() + c.getInterfaces()[0].getName() + c.getEnclosingMethod().getName();
    }
    <T> String generic(T t) {
        interface G<X> { X get(); default String show() { return "<" + get() + ">"; } }
        G<String> explicit = new G<String>() { public String get() { return "s" + t + x; } };
        G<T> diamond = new G<>() { public T get() { return t; } };
        var extra = new G<Integer>() { public Integer get() { return 7; } int more = 9; };
        String shown = explicit.show() + diamond.show() + extra.show() + extra.more;
        return shown + explicit.getClass().getGenericInterfaces()[0] + diamond.getClass().getGenericInterfaces()[0];
    }
    static String self() {
        interface I {
            String m();
            default I twice() { return new I() { public String m() { return I.this.m() + I.this.m(); } }; }
            static I of(String s) { return new I() { public String m() { return s; } }; }
        }
        return I.of("x").twice().twice().m();
    }
    public static void main(String[] args) {
        System.out.println(kinds(4) + new Main().generic(5) + self());
    }
}"#,
        &[
            "1", "2", "3", "4", "5", "6", "7", "8", "1E$1", "1E", "1G", "1I", "1J", "1L", "2I",
            "2I$1", "2I$2",
        ],
        &[],
    );
    compare_classes(
        "anonymous-local-interface-contexts",
        r#"package demo;
import java.util.function.*;
public class Main {
    static String sField; String iField; String cField; String x = "x";
    static { interface I { default String m() { return "static"; } } sField = new I() {}.m(); }
    { interface I { default String m() { return "instance"; } } iField = new I() {}.m(); }
    Main() {}
    Main(int k) {
        interface I { String m(); }
        cField = new I() { public String m() { return "ctor" + k + iField; } }.m();
        cField += switch (k) {
            case 1 -> { interface W { default String m() { return "arm"; } } yield new W() {}.m(); }
            default -> { interface W { String m(); } yield new W() { public String m() { return "default" + k; } }.m(); }
        };
    }
    Main(Runnable r) { r.run(); }
    Main(String s) { this(() -> { interface I { default String m() { return "this"; } } System.out.println(new I() {}.m() + s); }); }
    IntFunction<String> lambdaField = k -> {
        interface I { String m(); }
        return new I() { public String m() { return "field" + k + x; } }.m();
    };
    String nested(int k) {
        interface I { String m(); }
        Supplier<String> lambda = () -> new I() { public String m() { return "lambda" + k + x; } }.m();
        class Local { String f() { return new I() { public String m() { return "local" + k + x; } }.m(); } }
        Object anonymous = new Object() {
            public String toString() {
                I outer = new I() {
                    public String m() { return "outer" + new I() { public String m() { return "inner"; } }.m(); }
                };
                return outer.m() + k;
            }
        };
        return lambda.get() + new Local().f() + anonymous;
    }
    public static void main(String[] args) {
        System.out.println(sField + new Main().iField + new Main(1).cField + new Main(2).cField);
        new Main("s");
        System.out.println(new Main().lambdaField.apply(3) + new Main().nested(6));
    }
}"#,
        &[
            "1", "2", "3", "4", "5", "6", "7", "8", "9", "9$1", "9$1$1", "1I", "6I", "1W", "2W",
            "1Local", "1Local$1",
        ],
        &[],
    );
}

#[test]
fn local_types_precede_class_files_with_their_binary_name() {
    let class = r#"class I { String m() { return "class"; } }"#;
    let interface = r#"interface I { default String m() { return "interface"; } }"#;
    for (name, stale, current) in [
        ("class-to-interface", class, interface),
        ("interface-to-class", interface, class),
    ] {
        let w = Workspace::new(&format!("stale-local-{name}"));
        let file = w.0.join("Main.java");
        let source = |local: &str| {
            format!(
                r#"package demo;
public class Main {{
    static String f() {{ {local} return new I() {{}}.m(); }}
    public static void main(String[] args) {{ System.out.println(f()); }}
}}"#
            )
        };
        let old = w.0.join("stale");
        fs::write(&file, source(stale)).unwrap();
        success(jdk("javac").args(["--release", "21", "-d"]).arg(&old).arg(&file));
        fs::write(&file, source(current)).unwrap();
        let (ours, reference) = (w.0.join("ours"), w.0.join("reference"));
        for (mut compiler, out) in [(jdk("javac"), &reference), (ravac(), &ours)] {
            success(
                compiler
                    .args(["--release", "21", "-cp"])
                    .arg(&old)
                    .arg("-d")
                    .arg(out)
                    .arg(&file),
            );
        }
        assert_eq!(execute(&ours).stdout, execute(&reference).stdout, "{name}");
        for class in ["demo.Main$1", "demo.Main$1I"] {
            assert_eq!(javap(&ours, class), javap(&reference, class), "{name} {class}");
        }
    }
}

#[test]
fn anonymous_classes_of_local_interfaces_keep_javac_diagnostics() {
    for (name, body) in [
        ("arguments", "interface I {} Object o = new I(1) {};"),
        ("constructor-type-arguments", "interface I {} Object o = new <String>I() {};"),
        ("no-body", "interface I {} Object o = new I();"),
        ("qualified", "interface I {} Object o = new Main().new I() {};"),
        ("diamond", "interface I {} Object o = new I<>() {};"),
        ("sealed", "sealed interface I {} Object o = new I() {};"),
        (
            "sealed-permits",
            "sealed interface I permits A {} final class A implements I {} Object o = new I() {};",
        ),
        ("permits", "class C permits D, E {} non-sealed interface I permits C {}"),
        ("record-permits", "record R() permits D {}"),
        ("abstract-method", "interface I { void m(); } Object o = new I() {};"),
        ("weaker-access", "interface I { void m(); } Object o = new I() { void m() {} };"),
        (
            "type-arguments",
            "interface I<T> { T m(); } I<String> o = new I<Integer>() { public Integer m() { return 1; } };",
        ),
        ("capture", "int k = 1; interface I { default int m() { return k; } } Object o = new I() {};"),
        ("out-of-scope", "{ interface I {} } Object o = new I() {};"),
        ("before-declaration", "Object o = new I() {}; interface I {}"),
        ("duplicate", "interface I {} class I {} Object o = new I() {};"),
        ("duplicate-class", "class I {} interface I {} Object o = new I() {};"),
        (
            "enum-and-record",
            "enum E { A } record R() {} Object o = new E() {}; Object p = new R() {};",
        ),
        (
            "supertype-kinds",
            "interface I {} class C {} class D extends I {} class E implements C {} interface J extends C {}",
        ),
        (
            "switch-group",
            "switch (1) { case 1: interface X {} Object o = new X() {}; default: Object p = new X() {}; }",
        ),
    ] {
        common::compare_diagnostics(
            &format!("anonymous-local-interface-{name}"),
            &[("Main.java", &format!("class Main {{ static void f() {{ {body} }} }}"))],
            &[],
        );
    }
}

#[test]
fn local_type_names_shadow_across_class_bodies() {
    compare_classes(
        "local-type-shadowing",
        r#"package demo;
public class Main {
    static String names() {
        class Local {}
        class Holder {
            Class<?> outer() { return Local.class; }
            Class<?> inner() {
                class Local {}
                return new Local().getClass();
            }
        }
        return new Holder().outer().getName() + "/" + new Holder().inner().getName();
    }
    public static void main(String[] args) { System.out.println(names()); }
}"#,
        &["1Local", "1Holder$1Local"],
        &[],
    );
}

#[test]
fn private_constructors_use_anonymous_access_tags_before_nestmates() {
    let w = Workspace::new("private-constructor-tag");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
import java.util.function.Supplier;
public class Main {
    static class P {
        int n;
        private P() { this(1L); }
        private P(long n) { this.n = (int)n; }
    }
    static class Child extends P { Child() { super(2L); } }
    static P direct() { return new P(3L); }
    public static void main(String[] args) {
        Supplier<P> factory = P::new;
        System.out.println(factory.get().n + new Child().n + direct().n);
        System.out.println(Mode.A.getClass().getName() + new Shared().f(Thread.State.NEW));
        System.out.println(new Reused().p.getClass().getConstructors().length);
    }
}
enum Mode { A {}; private Mode() {} }
class Shared {
    private Shared(int i) {}
    Shared() { this(0); }
    static class Child extends Shared { Child() { super(1); } }
    int f(Thread.State state) {
        new Child();
        switch (state) { case NEW: return 1; default: return 0; }
    }
}
class Reused {
    private Reused(int i) {}
    Reused() {}
    Object tag = new Object() {};
    static class Child extends Reused { Child() { super(0); } }
    Object p = tag;
}
class Unused {
    static class P { private P() {} }
    void f() { if (false) new P(); }
}"#,
    )
    .unwrap();
    for release in ["8", "10", "11", "21"] {
        let mut observations = vec![];
        for (compiler, mut command) in [("javac", jdk("javac")), ("ravac", ravac())] {
            let dest = w.0.join(format!("{compiler}-{release}"));
            success(
                command
                    .args(["--release", release, "-d"])
                    .arg(&dest)
                    .arg(&file),
            );
            let marker = "demo.Main$1";
            let listing = dest
                .join("demo/Main$1.class")
                .is_file()
                .then(|| javap(&dest, marker));
            let constructors = success(
                jdk("javap")
                    .args(["-s", "-p", "-cp"])
                    .arg(&dest)
                    .arg("demo.Main$P"),
            );
            let mut names: Vec<_> = fs::read_dir(dest.join("demo"))
                .unwrap()
                .map(|f| f.unwrap().file_name())
                .collect();
            names.sort();
            observations.push((execute(&dest).stdout, listing, constructors.stdout, names));
        }
        assert_eq!(observations[0], observations[1], "release {release}");
    }
}

#[test]
fn only_retained_enclosing_fields_have_constant_pool_references() {
    let workspace = Workspace::new("outer-field-constant-pool");
    let file = workspace.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        class Main {
            int n = 42;
            class Empty { Empty() { this(0); } Empty(int x) {} }
            class UsesOuter {
                java.util.function.IntSupplier supplier() { return this::read; }
                int read() { return n; }
            }
            public static void main(String[] args) {
                Main m = new Main();
                m.new Empty();
                System.out.println(m.new UsesOuter().supplier().getAsInt());
            }
        }"#,
    )
    .unwrap();
    for release in ["17", "21"] {
        for (mut compiler, dir) in [(jdk("javac"), "javac"), (ravac(), "ravac")] {
            let out = workspace.0.join(format!("{dir}-{release}"));
            success(
                compiler
                    .args(["--release", release, "-g", "-d"])
                    .arg(&out)
                    .arg(&file),
            );
            assert_eq!(execute(&out).stdout, b"42\n");
            for (class, retained) in [("Empty", release == "17"), ("UsesOuter", true)] {
                let listing = success(
                    jdk("javap")
                        .args(["-v", "-cp"])
                        .arg(&out)
                        .arg(format!("demo.Main${class}")),
                );
                let listing = String::from_utf8(listing.stdout).unwrap();
                let outer = listing
                    .lines()
                    .find(|line| line.contains("= Fieldref") && line.contains(".this$0:"));
                assert_eq!(outer.is_some(), retained, "{dir} {release} {class}");
                if class == "UsesOuter" {
                    assert!(outer.unwrap().trim_start().starts_with("#1 = Fieldref"));
                }
            }
        }
    }
}

#[test]
fn super_access_to_private_outer_members_uses_accessors_before_nestmates() {
    let w = Workspace::new("super-private-accessors");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
public class Main {
    private String name = "outer";
    private int count;
    private String hello() { return "hi"; }
    private static final class Inner extends Main {
        String viaSuper() {
            super.count += 2;
            super.count++;
            super.name = super.name + count();
            return super.name + super.hello();
        }
        int count() { return super.count; }
    }
    public static void main(String[] args) { System.out.println(new Inner().viaSuper()); }
}"#,
    )
    .unwrap();
    for release in ["8", "21"] {
        let dest = w.0.join(release);
        success(
            ravac()
                .args(["--release", release, "-d"])
                .arg(&dest)
                .arg(&file),
        );
        assert_eq!(execute(&dest).stdout, b"outer3hi\n", "release {release}");
    }
}

/// Repoints every InnerClasses class index at a new copy of its class and name constants.
fn duplicate_inner_class_constants(bytes: &[u8]) -> Vec<u8> {
    let u2 = |at: usize| usize::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]));
    let u4 = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let count = u2(8);
    let mut constants = vec![0..0; count];
    let (mut at, mut index) = (10, 1);
    while index < count {
        let tag = bytes[at];
        let size = match tag {
            1 => 3 + u2(at + 1),
            3 | 4 | 9..=12 | 17 | 18 => 5,
            5 | 6 => 9,
            7 | 8 | 16 | 19 | 20 => 3,
            15 => 4,
            _ => panic!("constant pool tag {tag}"),
        };
        constants[index] = at..at + size;
        index += if matches!(tag, 5 | 6) { 2 } else { 1 };
        at += size;
    }
    let pool_end = at;
    at += 6;
    at += 2 + 2 * u2(at);
    for _ in 0..2 {
        let members = u2(at);
        at += 2;
        for _ in 0..members {
            let attributes = u2(at + 6);
            at += 8;
            for _ in 0..attributes {
                at += 6 + u4(at + 2);
            }
        }
    }
    let mut out = bytes.to_vec();
    let mut added = vec![];
    let mut next = count as u16;
    let attributes = u2(at);
    at += 2;
    for _ in 0..attributes {
        let name = &constants[u2(at)];
        if bytes[name.start + 3..name.end] == *b"InnerClasses" {
            for entry in 0..u2(at + 6) {
                for field in [0, 2] {
                    let slot = at + 8 + 8 * entry + field;
                    let class = u2(slot);
                    if class == 0 {
                        continue;
                    }
                    let utf = constants[u2(constants[class].start + 1)].clone();
                    added.extend_from_slice(&bytes[utf]);
                    added.push(7);
                    added.extend_from_slice(&next.to_be_bytes());
                    out[slot..slot + 2].copy_from_slice(&(next + 1).to_be_bytes());
                    next += 2;
                }
            }
        }
        at += 6 + u4(at + 2);
    }
    assert!(!added.is_empty());
    out[8..10].copy_from_slice(&next.to_be_bytes());
    out.splice(pool_end..pool_end, added);
    out
}

#[test]
fn inner_classes_entries_name_their_classes_through_duplicate_constants() {
    let w = Workspace::new("duplicate-inner-class-constants");
    let lib = w.0.join("lib");
    let outer = w.0.join("Outer.java");
    fs::write(
        &outer,
        r#"package p;
public class Outer {
    public static class Inner { public static int X = 5; public int y = 6; }
    public class Dyn { public int z = 7; public Dyn(int a) {} }
    private static class Hidden { public static int H = 1; }
    public Inner make() { return new Inner(); }
}"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&lib)
            .arg(&outer),
    );
    let structure = javap(&lib, "p.Outer");
    for class in fs::read_dir(lib.join("p")).unwrap() {
        let class = class.unwrap().path();
        let bytes = fs::read(&class).unwrap();
        fs::write(class, duplicate_inner_class_constants(&bytes)).unwrap();
    }
    assert_eq!(javap(&lib, "p.Outer"), structure);

    let main = w.0.join("Main.java");
    fs::write(
        &main,
        r#"package demo;
import p.Outer;
public class Main {
    public static void main(String[] args) {
        Outer.Inner inner = new Outer().make();
        System.out.println(Outer.Inner.X + inner.y + new Outer().new Dyn(1).z);
    }
}"#,
    )
    .unwrap();
    let run = |mut compiler: std::process::Command, out: &str| {
        let out = w.0.join(out);
        success(
            compiler
                .args(["--release", "21", "-cp"])
                .arg(&lib)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        let classpath = std::env::join_paths([&out, &lib]).unwrap();
        execute(classpath.as_ref()).stdout
    };
    assert_eq!(run(ravac(), "ours"), run(jdk("javac"), "reference"));

    let errors = common::compare_diagnostics(
        "private-member-through-duplicate-constants",
        &[("B.java", "class B { int h = p.Outer.Hidden.H; }")],
        &["-cp", lib.to_str().unwrap()],
    );
    assert!(errors.contains("compiler.err.report.access"), "{errors}");
}

#[test]
fn large_nests_keep_member_order_with_local_classes() {
    let members: String = (0..9)
        .map(|i| format!("static class N{i} {{ class Child {{}} }}\n"))
        .collect();
    let source = format!(
        r#"package demo;
        public class Main {{
            {members}
            static Object make() {{
                if (false) {{ class Hidden {{ class Inner {{}} }} }}
                class Local {{ class Inner {{}} }}
                return new Local();
            }}
            public static void main(String[] args) {{
                System.out.println(make().getClass().getName());
                System.out.println(java.util.Arrays.toString(Main.class.getNestMembers()));
            }}
        }}"#
    );
    common::compare_class_files(
        "large-nest-members",
        &[("Main.java", &source)],
        &["demo.Main", "demo.Main$N2"],
    );
}

#[test]
fn unmergeable_inner_types_are_rejected() {
    common::compare_diagnostics(
        "unmergeable-enclosing-types",
        &[("Main.java", &common::enclosing_types(r#"
    static void m(boolean b, Out<Integer>.Plain x, Out<String>.Plain y, Out<Integer>.Plain[] xs, Out<?>.Plain[] ws) {
        String s = (b ? x : y).p;
        Integer i = last(x, y).p;
        Out<String>.Plain j = last(y, x);
        var first = last(ws, xs)[0];
        var second = last(xs, ws)[0];
    }"#))],
        &[],
    );
}

#[test]
fn unchecked_lambda_results_drop_the_enclosing_type() {
    let body = |target: &str| common::enclosing_types(&format!(r#"
    @SuppressWarnings("unchecked")
    static void m(boolean b, Out.In raw, Out<Integer[]>.In<Integer> x) {{
        {target} v = run(() -> {{ if (b) return raw; return x; }});
        System.out.println(v.a);
    }}
    public static void main(String[] args) {{
        m(true, new Out<>("s").new In<>(2), null);
    }}"#));
    common::compare_program("unchecked-enclosing-type", &body("Out<String>.In<Integer>"));
    let source = body("Out<String>.Plain").replace("v.a", "v.p");
    common::compare_diagnostics("unchecked-enclosing-type-other-class", &[("Main.java", &source)], &[]);
}

#[test]
fn creations_from_a_type_variable_share_their_enclosing_type() {
    common::compare_program(
        "variable-enclosing-type",
        &common::enclosing_types(r#"
    static <V extends Out<? extends Number>> void m(V v) {
        var list = List.of(v.new In<>(1), v.new In<>(2));
        int sum = list.get(0).a + list.get(1).a;
        System.out.println(sum);
    }
    public static void main(String[] args) { m(new Out<>(1)); }"#),
    );
    let workspace = Workspace::new("variable-enclosing-type-implicit-lambda");
    let file = workspace.0.join("Main.java");
    fs::write(&file, common::enclosing_types(r#"
    static <V extends Out<? extends Number>> void m(V v) {
        List.of(v.new In<>(1)).forEach(x -> x.hashCode());
    }"#)).unwrap();
    for mut compiler in [jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains("compiler.err.improperly.formed.type.inner.raw.param"), "{errors}");
    }
}

#[test]
fn rejected_inner_diamonds_have_no_member_errors() {
    common::compare_diagnostics(
        "rejected-inner-diamond-argument",
        &[("Main.java", &common::enclosing_types(r#"
    static class Bound<O> { class Dep<A extends O> { A a; Dep(A a) { } } }
    static void m(Bound<Integer> b) {
        List.of(b.new Dep<>("")).get(0).a.missing();
        List.of(b.new Dep<>(""), b.new Dep<>("")).get(0).a.missing();
    }"#))],
        &[],
    );
}

const BOUNDED_INNER: &str = r#"
    static class Bound<O> {
        O o;
        Bound(O o) { this.o = o; }
        class Dep<A extends O> { A a; Dep() { } Dep(A a) { this.a = a; } }
        class Cmp<A extends Comparable<? super O>> { A a; Cmp(A a) { this.a = a; } }
        class Lst<A> { A a; Lst(List<? extends O> l, A a) { this.a = a; } }
        class Rec<A extends Bound<O>.Rec<A>> { A r; }
        class One<A> { A a; One(A a) { this.a = a; } class Deep<B> { B b; Deep(B b) { this.b = b; } } }
    }
"#;

/// Checks that both compilers report `error`, whose position or companions may differ.
fn reject(name: &str, source: &str, error: &str) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    for mut compiler in [jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert!(errors.contains(&format!("compiler.err.{error}")), "{source}\n{errors}");
    }
}

fn bounded_inner(members: &str) -> String {
    common::enclosing_types(&format!("{BOUNDED_INNER}{members}"))
}

#[test]
fn diamonds_take_bounds_from_uncaptured_enclosing_wildcards() {
    common::compare_program(
        "uncaptured-enclosing-diamond",
        &bounded_inner(r#"
    static void m(boolean b, int n, Bound<? extends Number> w, Bound<?> q, Bound<?>[] qs, Bound<? extends Number>[] ws) {
        System.out.println((b ? w : w).new Lst<>(List.of(1), 2).a.intValue());
        System.out.println((switch (n) { case 0 -> w; default -> w; }).new Lst<>(List.of(1), 3).a);
        System.out.println(ws[0].new Lst<>(List.of(1), 4).a + id(ws[0].new Lst<>(List.of(1), 5)).a);
        System.out.println(id((b ? q : q).new Cmp<>("a")).a + qs[0].new Cmp<>("b").a + id(qs[0].new Cmp<>("c")).a);
        System.out.println(id((switch (n) { case 0 -> q; default -> q; }).new Cmp<>("d")).a);
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Bound<Integer> i = new Bound<>(1);
        m(true, 0, i, i, new Bound[] { i }, new Bound[] { i });
    }"#),
    );
    common::compare_diagnostics(
        "uncaptured-enclosing-diamond-mismatch",
        &[("Main.java", &bounded_inner(r#"
    static void m(boolean b, Bound<? extends Number> w, Bound<? extends Number>[] ws) {
        (b ? w : w).new Lst<>(new ArrayList<String>(), 1);
        ws[0].new Dep<>(1);
        id(ws[0].new Lst<>(List.of(1), 1)).a.length();
    }"#))],
        &[],
    );
}

#[test]
fn null_branches_do_not_hide_wildcard_diamond_arguments() {
    common::compare_program(
        "null-branch-diamond-argument",
        &bounded_inner(r#"
    static void m(boolean b, int n, Bound<List<?>> r) {
        var v = r.new Dep<>(b ? r.o : null);
        var w = r.new Dep<>(switch (n) { case 0 -> r.o; default -> null; });
        System.out.println(v.a.size() + w.a.size());
    }
    public static void main(String[] args) { m(true, 0, new Bound<>(List.of(1))); }"#),
    );
}

#[test]
fn captured_inner_arguments_keep_the_declared_bound() {
    common::compare_diagnostics(
        "captured-inner-argument-bound",
        &[("Main.java", &bounded_inner(r#"
    static void m(boolean b, Bound<List<String>>.Dep<?> d, Bound<Integer>.Rec<?> x, Bound<Integer>.Rec<?> y) {
        d.a.size();
        List<?> list = d.a;
        var a = d.a;
        int i = a;
        String s = last(x, y).r;
    }"#))],
        &[],
    );
}

#[test]
fn creations_from_a_type_variable_keep_the_variable() {
    common::compare_program(
        "variable-qualifier",
        &bounded_inner(r#"
    static <V extends Bound<? extends Number>> void m(V v, List<V> vs) {
        System.out.println(id(v.new One<>(1)).a + run(() -> v.new One<>(2)).a);
        System.out.println(vs.get(0).new One<>("s") { }.a);
    }
    public static void main(String[] args) {
        Bound<Integer> i = new Bound<>(1);
        m(i, List.of(i));
    }"#),
    );
    common::compare_diagnostics(
        "variable-qualifier-mismatch",
        &[("Main.java", &bounded_inner(r#"
    static <V extends Bound<Integer>> void m(V v) {
        v.new Dep<>("");
    }"#))],
        &[],
    );
    for statement in [
        "v.new One<>(1).new Deep<>(2);",
        "for (var one : List.of(v.new One<>(1))) { }",
    ] {
        let member = format!("static <V extends Bound<Integer>> void m(V v) {{ {statement} }}");
        reject("variable-qualifier-tree", &bounded_inner(&member), "improperly.formed.type.inner.raw.param");
    }
}

#[test]
fn inferred_anonymous_diamonds_need_a_denotable_enclosing_type() {
    common::compare_program(
        "anonymous-diamond-enclosing-wildcard",
        &bounded_inner(r#"
    static void m(Bound<?>[] qs) {
        System.out.println(qs[0].new One<>(1) { }.a);
        System.out.println(id(qs[0].new One<Integer>(2) { }).a);
        Supplier<Object> s = () -> qs[0].new One<>(3) { };
        System.out.println(Main.<Object>id(qs[0].new One<>(4) { }) != s.get());
    }
    public static void main(String[] args) { m(new Bound<?>[] { new Bound<>(1) }); }"#),
    );
    for creation in [
        "id(qs[0].new One<>(1) { })",
        "run(() -> qs[0].new One<>(1) { })",
        "new ArrayList<>(List.of(qs[0].new One<>(1) { }))",
    ] {
        let member = format!("static void m(Bound<?>[] qs) {{ {creation}; }}");
        reject("inferred-anonymous-diamond", &bounded_inner(&member), "enclosing.class.type.non.denotable");
    }
}

#[test]
fn conditionals_join_the_captured_types_of_their_arms() {
    common::compare_diagnostics(
        "conditional-captured-arms",
        &[("Main.java", &bounded_inner(r#"
    static class Num<A extends Number> { A a; }
    static void m(boolean b, Num<?> n, Bound<?>.Dep<?> d, Bound<Integer>.Rec<?> x, Bound<Integer>.Rec<?> y, Bound<? extends Number> w) {
        var first = b ? n : n;
        int i = first;
        var second = b ? d : d;
        i = second;
        var third = b ? x : y;
        i = third;
        var dep = w.new Dep<>(null);
        var fourth = b ? dep : dep;
        i = fourth.a;
    }"#))],
        &[],
    );
}

#[test]
fn lambdas_return_calls_with_arrays_of_different_inner_types() {
    common::compare_program(
        "lambda-inner-array-call",
        &common::enclosing_types(r#"
    static void m(Out<Integer>.Plain[] x, Out<String>.Plain[] y) {
        Object first = Optional.of(1).map(i -> last(x, y)).get();
        Object second = run(() -> { return last(x, y); });
        System.out.println(first == second);
    }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) { m(null, new Out.Plain[0]); }"#),
    );
}

#[test]
fn callback_bounds_decide_the_enclosing_type_in_argument_order() {
    common::compare_diagnostics(
        "callback-enclosing-type-order",
        &[("Main.java", &common::enclosing_types(r#"
    static <T> T supplied(Supplier<T> s, T t) { return t; }
    static void m(Out<Integer>.Plain[] x, Out<?>.Plain[] w) {
        Object o = supplied(() -> x, w)[0];
        Object p = supplied(() -> w, x)[0];
    }"#))],
        &[],
    );
}

#[test]
fn variables_keep_the_type_variable_that_encloses_their_class() {
    common::compare_program(
        "variable-enclosing-type-locals",
        &common::enclosing_types(r#"
    static <V extends Out<?>> void m(V v) {
        for (Out<?>.Plain p : List.of(v.new Plain(), v.new Plain())) System.out.println(p.p);
        var x = v.new In<>(1);
        var y = v.new In<>(2);
        System.out.println(List.of(x, y).get(0).a.intValue());
    }
    public static void main(String[] args) { m(new Out<>(1)); }"#),
    );
    common::compare_diagnostics(
        "variable-enclosing-type-same-name",
        &[("Main.java", &common::enclosing_types(r#"
    static class Box<V extends Out<?>> {
        V v;
        <V extends Out<?>> void m(V w) {
            Object a = List.of(v.new In<>(1), w.new In<>(2)).get(0).a;
        }
    }
    static <V extends Out<?>> void m(V v) {
        for (String s : List.of(v.new Plain().p)) { }
    }"#))],
        &[],
    );
}

#[test]
fn nested_branches_with_different_enclosing_types_do_not_take_exponential_time() {
    let nested = (0..16).fold("t ? p : q".to_owned(), |inner, i| {
        format!("id(last(t ? p : q, mapped(t ? p : q, x{i} -> {inner})))")
    });
    let workspace = common::Workspace::new("enclosing-type-nested-branches");
    std::fs::write(workspace.0.join("Main.java"), common::enclosing_types(&format!(r#"
    static <A, B> B mapped(A a, Function<A, B> f) {{ return f.apply(a); }}
    static Object m(boolean t, Out<String>.Plain p, Out<Integer>.Plain q) {{
        return {nested};
    }}"#))).unwrap();
    // javac rejects the call, so only the time matters here.
    let mut child = common::ravac()
        .current_dir(&workspace.0)
        .args(["-d", "out", "Main.java"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed().as_secs() >= 60 {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("nested branches took too long");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

const OVERLOADED_INNER: &str = r#"
    static class X<A> {
        class J {
            String s;
            J(A a) { s = "A"; }
            J(A a, List<A> l) { s = "A, List"; }
            J(Object a, Object l) { s = "Object, Object"; }
        }
    }
"#;

#[test]
fn inner_classes_of_raw_and_variable_qualifiers_are_raw() {
    common::compare_class_files(
        "raw-inner-constructors",
        &[("Main.java", &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static <V extends X<String>> void variable(V v) {{
        System.out.println(v.new J("").s + v.new J(1).s + v.new J("", List.of("")).s + v.new J("", 1).s);
        System.out.println(v.new J("") {{ }}.s);
    }}
    static void raw(X v) {{ System.out.println(v.new J("").s + v.new J("", List.of("")).s + v.new J(1) {{ }}.s); }}
    static class Sub extends X.J {{ Sub(X<String> x) {{ x.super(1); }} }}
    public static void main(String[] args) {{
        variable(new X<String>());
        raw(new X<String>());
        System.out.println(new Sub(new X<>()).s);
    }}"#)))],
        &["demo.Main"],
    );
    common::compare_diagnostics(
        "parameterized-inner-constructors",
        &[("Main.java", &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static void m(X<String> v) {{ v.new J(1); v.new J(1) {{ }}; }}
    static class Sub extends X<String>.J {{ Sub(X<String> x) {{ x.super(1); }} }}"#)))],
        &[],
    );
    common::compare_diagnostics(
        "implicit-inner-constructors",
        &[("X.java", "class X<A> { class J { J(A a) { } } void m(X<A> x, X r) { new J(\"\"); this.new J(\"\"); x.new J(\"\"); r.new J(\"\"); } }")],
        &[],
    );
}

#[test]
fn constructor_parameters_are_captured_with_the_qualifier() {
    common::compare_program(
        "captured-constructor-parameters",
        &common::enclosing_types(r#"
    static class X<A> {
        class J { String s; J(A a) { s = "" + a; } }
        class K<B> { String s; K(A a, B b) { s = "" + a + b; } }
        class M { String s; @SafeVarargs M(A... a) { s = "" + a; } }
    }
    static <T> void m(boolean t, X<?> v, X<? extends T> w) {
        System.out.println(v.new J(null).s + w.new J(null).s + v.new J(t ? null : null).s);
        System.out.println(v.new K<String>(null, "b").s + v.new K<>(null, "b").s + v.new M(null).s);
        System.out.println((switch (1) { default -> v; }).new J(null).s + (t ? v : null).new J(null).s);
    }
    public static void main(String[] args) { m(true, new X<String>(), new X<String>()); }"#),
    );
    for qualifier in ["(b ? v : v)", "vs[0]"] {
        reject(
            "uncaptured-constructor-parameter",
            &common::enclosing_types(&format!(r#"
    static class X<A> {{ class J {{ J(A a) {{ }} }} }}
    static void m(boolean b, X<?> v, X<?>[] vs) {{ {qualifier}.new J(null); }}"#)),
            "cant.apply.symbol",
        );
    }
    common::compare_diagnostics(
        "captured-constructor-parameter-mismatch",
        &[("Main.java", &common::enclosing_types(r#"
    static class X<A> { class J { J(A a) { } } }
    static class Y<A> { class J { J(List<? super A> a) { } } }
    static void m(boolean b, X<?> v, X<? extends Number> w, Y<? extends Number> y) {
        v.new J("");
        w.new J(1);
        (b ? y : y).new J("");
    }"#))],
        &[],
    );
}

#[test]
fn anonymous_classes_of_a_variable_qualifier_have_no_signature() {
    common::compare_class_files(
        "variable-anonymous-signature",
        &[("Main.java", r#"package demo;
public class Main {
    static <V extends X> Object f(V v) { return v.new J() { }; }
    public static void main(String[] args) { System.out.println(f(new X<String>()).getClass().getGenericSuperclass()); }
}
class X<A> { class J { } }
"#)],
        &["demo.Main", "demo.Main$1"],
    );
}

#[test]
fn captured_types_precede_classes_in_lambda_bodies() {
    common::compare_class_files(
        "lambda-inner-class-order",
        &[("Main.java", r#"package demo;
public class Main {
    static class X { class J { } X x; }
    static class Y extends X { }
    static void captured(Y v) { Runnable r = () -> { v.x.new J() { }; }; }
    public static void main(String[] args) { captured(null); }
}
"#), ("Variable.java", r#"package demo;
class Variable {
    static class X<A> { class J { } }
    static <V extends X<String>> void f(V v) { Runnable r = () -> { v.new J() { }; }; }
}
"#), ("Parameter.java", r#"package demo;
class Parameter {
    interface C { void c(X v); }
    static class X { class J { } }
    static void f() { C c = v -> { v.new J() { }; }; }
}
"#), ("Plain.java", r#"package demo;
class Plain {
    static class X { class J { } X x; }
    static void f(X v) { v.x.new J() { }; }
}
"#)],
        &["demo.Main", "demo.Variable", "demo.Parameter", "demo.Plain"],
    );
}

#[test]
fn inner_classes_inherited_from_a_raw_type_are_raw() {
    common::compare_class_files(
        "inherited-raw-inner",
        &[("Main.java", &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static class M extends X {{ }}
    static class S extends M {{
        J a = new J(1);
        J b = new J(1) {{ }};
        J c = new J("", List.of(1));
        class In {{ J d = new J(1); }}
    }}
    public static void main(String[] args) {{
        S s = new S();
        System.out.println(s.a.s + s.b.s + s.c.s + s.new In().d.s);
    }}"#)))],
        &["demo.Main", "demo.Main$S"],
    );
    common::compare_diagnostics(
        "inherited-raw-inner-warnings",
        &[("Main.java", &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static class S extends X {{ Object a = new J(1), b = new J(1) {{ }}; }}"#)))],
        &["-Xlint:unchecked"],
    );
    common::compare_diagnostics(
        "inherited-parameterized-inner",
        &[("Main.java", &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static class S extends X<String> {{ Object a = new J(1), b = new J(1) {{ }}; class In {{ Object c = new J(1); }} }}"#)))],
        &[],
    );
    reject(
        "inherited-raw-inner-arity",
        &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static class S extends X {{ Object a = new J(); }}"#)),
        "cant.apply.symbols",
    );
}

#[test]
fn members_of_raw_inner_classes_are_erased_for_overriding() {
    const GETTER: &str = "static class X<A> { class J { A get() { return null; } } }";
    common::compare_class_files(
        "raw-inner-override",
        &[("Main.java", &common::enclosing_types(&format!(r#"{GETTER}
    static class S extends X {{
        J a = new J() {{ Object get() {{ return 1; }} }};
        class M extends J {{ Object get() {{ return 2; }} }}
    }}
    static X.J create(X x) {{ return x.new J() {{ Object get() {{ return 3; }} }}; }}
    public static void main(String[] args) {{
        S s = new S();
        System.out.println(s.a.get() + " " + s.new M().get() + " " + create(new X()).get());
    }}"#)))],
        &["demo.Main$S$1", "demo.Main$S$M", "demo.Main$1"],
    );
    common::compare_diagnostics(
        "parameterized-inner-override",
        &[("Main.java", &common::enclosing_types(&format!(r#"{GETTER}
    static class S extends X<String> {{ class M extends J {{ Object get() {{ return 1; }} }} }}
    static Object f(X<String> x) {{ return x.new J() {{ Object get() {{ return 1; }} }}; }}"#)))],
        &[],
    );
}

#[test]
fn inner_classes_created_by_raw_name_are_raw() {
    common::compare_class_files(
        "raw-inner-name",
        &[("Main.java", &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static class S extends X<String> {{
        X.J a = new X.J(1), b = new X.J(1) {{ }}, c = new X.J("", List.of(1)), d = new J("", List.of());
    }}
    public static void main(String[] args) {{
        S s = new S();
        System.out.println(s.a.s + s.b.s + s.c.s + s.d.s);
    }}"#)))],
        &["demo.Main", "demo.Main$S"],
    );
    common::compare_diagnostics(
        "raw-inner-name-warnings",
        &[("Main.java", &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static class S extends X<String> {{ Object a = new X.J(1), b = new X.J(1) {{ }}; }}"#)))],
        &["-Xlint:unchecked"],
    );
    reject(
        "parameterized-inner-name",
        &common::enclosing_types(&format!(r#"{OVERLOADED_INNER}
    static class S extends X<String> {{ Object a = new X<String>.J(1); }}"#)),
        "cant.apply.symbols",
    );
}

#[test]
fn member_classes_in_bodies_see_inherited_member_types() {
    common::compare_class_files(
        "body-member-class-types",
        &[("Main.java", r#"package demo;
import java.util.*;
public class Main {
    static class X<A> { class J { A a; J(A a) { this.a = a; } } static class N { } }
    static class Other { class J { } }
    enum E {
        A {
            class K extends X<String> { J j = new J("a"); N n; String s = j.a; }
            Object get() { return new K().s; }
        },
        B {
            class K extends N { J j = new J("b"); }
            class N extends X<String> { }
            Object get() { return new K().j.a; }
        };
        abstract Object get();
    }
    class In extends Other {
        Object get() {
            class L<B> {
                class K extends X<List<B>> { J j = new J(List.of()); int n = j.a.size(); }
                J other = new J();
            }
            return new L<String>().new K().n + new L<String>().other.getClass().getName();
        }
    }
    static Object anonymous() {
        return new Object() {
            class K extends X<String> { class M { J j = new J("c"); } }
            Object get = new K().new M().j.a;
        }.get;
    }
    public static void main(String[] args) {
        System.out.println(E.A.get() + " " + E.B.get() + " " + new Main().new In().get() + anonymous());
    }
}
"#)],
        &["demo.Main$E$1$K", "demo.Main$In$1L$K", "demo.Main$1$K$M"],
    );
    for (name, member, error) in [
        ("ambiguous", "class K implements Y, Z { J j; }", "ref.ambiguous"),
        ("private", "class K extends P { J j; }", "report.access"),
        ("unrelated", "class K extends Y2 { J j; }", "cant.resolve"),
    ] {
        let source = format!("class Main {{ interface Y {{ class J {{ }} }} interface Z {{ class J {{ }} }} static class P {{ private class J {{ }} }} static class Y2 {{ }} void m() {{ class L {{ {member} }} }} }}");
        let workspace = Workspace::new(&format!("body-member-class-{name}"));
        let file = workspace.0.join("Main.java");
        fs::write(&file, &source).unwrap();
        let output = jdk("javac").arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        assert!(String::from_utf8(output.stderr).unwrap().contains(error), "{source}");
        assert!(!ravac().arg(&file).output().unwrap().status.success(), "{source}");
    }
}

const NESTED_INNER: &str = r#"
    static class X<O> { class P { } }
    static <T> List<T> one(T t) { return new ArrayList<>(Arrays.asList(t)); }
    @SafeVarargs static <T> List<T> list(T... t) { return new ArrayList<>(Arrays.asList(t)); }
"#;

#[test]
fn raw_inner_classes_convert_in_nested_calls() {
    common::compare_program(
        "nested-raw-inner",
        &common::enclosing_types(&format!(r#"{NESTED_INNER}
    static <V extends X<String>> void variable(V v, X<?>.P p, X<String>.P s, boolean t) {{
        List<? extends X<?>.P> a = id(one(t ? v.new P() : p));
        X<? extends Number>.P b = last(t ? s : v.new P(), p);
    }}
    static void raw(X.P raw, X<?>.P p, X<String>.P s) {{
        List<? extends X<?>.P> a = id(one(raw)), b = id(one(last(raw, s))), c = id(id(Arrays.asList(raw)));
        System.out.println(a.size() + b.size() + c.size());
    }}
    public static void main(String[] args) {{
        X<String> x = new X<>();
        raw(x.new P(), x.new P(), x.new P());
        variable(x, x.new P(), x.new P(), true);
    }}"#)),
    );
    for line in [
        "List<X<?>.P> a = one(p);",
        "List<? extends X<Integer>.P> a = id(one(s));",
    ] {
        common::compare_diagnostics(
            "nested-raw-inner-errors",
            &[("Main.java", &common::enclosing_types(&format!(
                "{NESTED_INNER} static <V extends X<String>> void m(V v, X<String>.P s, X<?>.P p) {{ {line} }}"
            )))],
            &[],
        );
    }
}

#[test]
fn nested_results_give_the_newest_bounds() {
    let source = |line: &str| common::enclosing_types(&format!(r#"{NESTED_INNER}
    static void m(boolean t, X<Integer>.P i, X<?>.P p, List<X<Integer>.P> li, List<X<?>.P> lp, List<? extends X<?>.P> lw) {{
        {line}
    }}
    public static void main(String[] args) {{
        m(true, null, null, List.of(), List.of(), List.of());
    }}"#));
    common::compare_program(
        "nested-result-bounds",
        &source(r#"
        List<Object> a = Arrays.asList(one(i), lp).subList(0, 2), b = Arrays.asList(lp, one(i)).subList(0, 2);
        List<Object> c = Arrays.asList(one(p), t ? lp : lw).subList(0, 2), d = Arrays.asList(t ? one(i) : one(i), lp).subList(0, 2);
        System.out.println(a + "" + b + c + d);"#),
    );
    for line in [
        "List<Object> a = Arrays.asList(li, lp).subList(0, 2);",
        "int a = Arrays.asList(lp, one(i)).subList(0, 2);",
        "int a = Arrays.asList(one(p), lp).subList(0, 2);",
    ] {
        common::compare_diagnostics("nested-result-bound-errors", &[("Main.java", &source(line))], &[]);
    }
}

#[test]
fn inner_class_bounds_of_captured_arguments_are_captured() {
    common::compare_class_files(
        "captured-inner-bound",
        &[("Main.java", &common::enclosing_types(&format!(r#"{NESTED_INNER}
    static void m(List<? extends X<?>.P> l, List<? extends X<String>.P> s, X<String>.P p, boolean t) {{
        Object a = list(l.get(0), l.get(0)), b = list(p, l.get(0)), c = list(s.get(0), s.get(0));
        Object d = id(list(t ? p : l.get(0), p));
        System.out.println(a + "" + b + c + d);
    }}
    public static void main(String[] args) {{
        m(list(null, null), list(null, null), null, true);
    }}"#)))],
        &["demo.Main"],
    );
}

#[test]
fn ambiguous_inherited_member_types_do_not_hide_later_errors() {
    let source = r#"import java.util.*;
class T {
    static class Sup { static class A { } }
    static class Gen<X> { class A { } }
    interface If { class A { } }
    static class X extends Sup implements If {
        A field; X.A selected; List<A> list;
        A method(A a) { try { } catch (A e) { } return new A(); }
        @A int annotated;
        Object o = A.class;
        int i = "";
    }
    static class Y extends Gen<String> implements If { A a; Object o = new A(); class A2 extends A { } }
    void m() {
        class L extends Gen<String> implements If { String s = A.class.getName(); }
        Object o = new Sup() { class M extends Gen<String> implements If { Object a = new A(); } };
        int i = "";
    }
}
class A { }"#;
    let errors = common::compare_diagnostics("ambiguous-member-types", &[("T.java", source)], &[]);
    assert_eq!(errors.matches("compiler.err.ref.ambiguous").count(), 14, "{errors}");
    assert_eq!(errors.matches("compiler.err").count(), 16, "{errors}");
}

#[test]
fn static_members_name_member_types_of_their_generic_owner_only_in_the_header() {
    common::compare_class_files(
        "static-member-header",
        &[("Main.java", r#"package demo;
public class Main<W> {
    class C { }
    class D<Q> { }
    static class S<Q extends C> { }
    static class U<Q extends D<String>> { }
    static void m() { class G<V> { class C { } static class S<Q extends C> { } } class L<Q extends C> { } }
    public static void main(String[] args) { m(); }
}
"#)],
        &["demo.Main$S", "demo.Main$U", "demo.Main$1G$S", "demo.Main$1L"],
    );
    let headers = r#"class T<W> {
    class C { }
    interface I extends C { }
    static class S implements C { }
    void local() { class G<V> { class C<Q> { } interface I extends C { } enum E implements C { X } } }
}"#;
    let errors = common::compare_diagnostics("static-member-header-errors", &[("T.java", headers)], &[]);
    assert_eq!(errors.matches("compiler.err.intf.expected.here").count(), 4, "{errors}");
    let bodies = r#"class T<W> {
    class C<Q> { }
    static class S { C c; }
    record R(C c) { }
    static void m(C c) { }
    static C<String, String> f;
    void local() {
        class G<V> { class C { } static void m(C c) { } }
        Object o = new Object() { class G<V> { class C { } static void m(C c) { } } };
        int i = "";
    }
}"#;
    let errors = common::compare_diagnostics("static-member-body-errors", &[("T.java", bodies)], &[]);
    assert_eq!(errors.matches("compiler.err.non-static.cant.be.ref").count(), 6, "{errors}");
    assert_eq!(errors.matches("compiler.err").count(), 7, "{errors}");
}

#[test]
fn generic_member_classes_of_local_classes_can_be_raw() {
    common::compare_class_files(
        "raw-local-member-class",
        &[("Main.java", r#"package demo;
public class Main {
    static class X<A> { class J { } }
    static String names() {
        class L<B> {
            class K extends G { J j = new J(); G g; }
            class G<C> extends X<C> { }
            class M extends G<String> { J j = new J(); }
        }
        return new L<String>().new K().j.getClass().getName() + new L<String>().new M().j;
    }
    public static void main(String[] args) { System.out.println(names().startsWith("demo.Main$X$J")); }
}
"#)],
        &["demo.Main$1L$K", "demo.Main$1L$M"],
    );
}

#[test]
fn inner_class_entries_follow_the_constructor_of_an_anonymous_class() {
    common::compare_class_files(
        "anonymous-inner-class-order",
        &[("Main.java", r#"package demo;
import java.util.function.*;
public class Main {
    static class X { class J { Object get() { return "J"; } } }
    static class S extends X {
        Object overriding = new J() { String get() { return "S"; } };
        Object creating = new X() { Object get() { return new Other[1]; } };
        Object capturing(Other other) { return new X() { Object get() { return new X[] { null }.length + "" + other; } }; }
    }
    static class R extends X { Supplier<J> reference = J::new; }
    static class Other { }
    public static void main(String[] args) {
        S s = new S();
        System.out.println(((X.J) s.overriding).get() + "" + new R().reference.get().get() + s.capturing(null).getClass());
    }
}
"#)],
        &["demo.Main$S$1", "demo.Main$S$2", "demo.Main$S$3", "demo.Main$R"],
    );
}

const PLAIN_INNER: &str = "static class X<A> { class J { } class K<B> { } }";

#[test]
fn inner_classes_of_different_type_variables_do_not_convert() {
    common::compare_diagnostics(
        "different-variable-qualifiers",
        &[("Main.java", &common::enclosing_types(&format!(r#"{PLAIN_INNER}
    static <V extends X<String>, W extends X<Integer>> void m(V v, W w) {{ var q = v.new J(); q = v.new J(); q = w.new J(); }}"#)))],
        &[],
    );
    reject(
        "raw-variable-qualifier",
        &common::enclosing_types(&format!(r#"{PLAIN_INNER}
    static <V extends X> void m(X<?> x, V v) {{ X<?>.K<String> q = v.new K<String>(); }}"#)),
        "prob.found.req",
    );
    common::compare_diagnostics(
        "raw-variable-qualifier-unbounded",
        &[("Main.java", &common::enclosing_types(&format!(r#"{PLAIN_INNER}
    static <V extends X> void m(X<?> x, V v) {{ X<?>.J q = v.new J(); var r = x.new J(); r = v.new J(); }}
    static void n(X<String> x, X r) {{ var q = last(x.new K<String>(), r.new K<String>()); X<String>.K<String> s = q; }}"#)))],
        &["-Xlint:unchecked"],
    );
    common::compare_diagnostics(
        "joined-variable-qualifiers",
        &[("Main.java", &common::enclosing_types(&format!(r#"{PLAIN_INNER}
    static <V extends X<String>, W extends X<Integer>> void m(boolean b, V v, W w) {{
        var q = b ? v.new J() : w.new J();
        X<String>.J s = q;
    }}"#)))],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn creations_with_an_uncaptured_qualifier_take_other_arms() {
    common::compare_diagnostics(
        "uncaptured-creation-arms",
        &[("Main.java", &common::enclosing_types(&format!(r#"{PLAIN_INNER}
    static void m(boolean b, int n, X<String> x, X<?>[] xs) {{
        var q = b ? x.new J() : xs[0].new J();
        X<String>.J s = q;
        var r = switch (n) {{ case 0 -> x.new J(); default -> xs[0].new J(); }};
        X<String>.J t = r;
    }}"#)))],
        &[],
    );
}

#[test]
fn lower_bounds_of_uncaptured_qualifiers_accept_every_argument() {
    common::compare_class_files(
        "uncaptured-lower-bounds",
        &[("Main.java", &common::enclosing_types(r#"
    static class X<A> {
        class J { J(Consumer<? super A> c) { } J(List<? super A> l, int i) { } }
        class K<B> { K(Comparator<? super A> c) { } }
    }
    static void m(boolean b, X<?> v, X<? extends CharSequence> w, List<? extends Number> l) {
        (b ? w : w).new J(x -> x.length());
        (b ? w : w).new J(l, 1);
        (b ? v : v).new K<>(Comparator.naturalOrder());
        System.out.println("ok");
    }
    public static void main(String[] args) { m(true, new X<String>(), new X<String>(), List.of()); }"#))],
        &["demo.Main"],
    );
}

#[test]
fn anonymous_constructors_pass_their_parameters_on_captured() {
    common::compare_diagnostics(
        "anonymous-passed-parameters",
        &[("Main.java", &common::enclosing_types(r#"
    static class X<A> {
        class J { J(List<? super A> l) { } }
        class P { P(int i, A[] a) { } }
        class E { E(List<? extends A> l, List<List<? super A>> m) { } }
        class O { O(List<? super A> l) { } O(Object o) { } }
        class V { V(A... a) { } }
    }
    static void m(boolean b, X<?>[] xs, X<? extends Number> v, List<Object> l) {
        xs[0].new J(l) { };
        xs[0].new P(1, null) { };
        (b ? v : v).new V() { };
        (b ? v : v).new E(null, null) { };
        xs[0].new O(l) { };
        v.new J(l) { };
        v.new P(1, null) { };
        v.new V() { };
    }"#))],
        &[],
    );
}

#[test]
fn a_variable_equal_to_that_of_a_nested_call_does_not_take_the_upper_bound() {
    let errors = common::compare_diagnostics(
        "enclosing-type-equal-variables",
        &[("Main.java", &common::enclosing_types(r#"
    static <T, E extends T> T or(T a, List<E> r) { return a; }
    static Out<?>.Plain m(boolean t, Out<?>.Plain w) { return or(t ? w : w, new ArrayList<>()); }"#))],
        &[],
    );
    assert!(errors.contains("inferred.do.not.conform.to.eq.bounds"), "{errors}");
}

#[test]
fn branches_keep_the_captured_qualifier_of_a_creation() {
    let source = r#"package demo;
import java.util.*;
class Main {
    static class Out<O> { class Plain {} class In<A> { In(A a) {} } }
    static <T> List<T> one(T t) { return Collections.singletonList(t); }
    static <T> T last(List<? extends T> l, T t) { return l.get(0); }
    static void m(boolean t, Out<?> o) {
        Object a = last(one(t ? o.new Plain() : null), null);
        Object b = last(one(t ? o.new In<>(1) : null), null);
        System.out.println(a.getClass().getSimpleName() + " " + b.getClass().getSimpleName());
    }
    public static void main(String[] args) { m(true, new Out<String>()); }
}"#;
    assert_eq!(common::compare_program("branch-creation-qualifier", source), b"Plain In\n");
}

#[test]
fn headers_of_static_members_bound_by_inner_classes_of_a_generic_class() {
    let source = r#"package demo;
class Main<W> {
    class C { W w; }
    static class S<Q extends C> { Q q; Q get() { return q; } <R extends Q> R set(R r) { q = r; return r; } }
    record P<Q extends C>(Q q) {}
    interface I<Q extends C> { Q q(); default Q r() { return q(); } }
    W through(W w) {
        S<C> s = new S<>();
        s.set(new C()).w = w;
        return new P<>(s.get()).q().w;
    }
    public static void main(String[] args) { System.out.println(new Main<String>().through("w")); }
}"#;
    assert_eq!(common::compare_program("static-header-inner-bound", source), b"w\n");
    common::compare_class_files(
        "static-header-inner-bound-files",
        &[("demo/Main.java", source)],
        &["demo.Main$S", "demo.Main$I"],
    );
    let errors = common::compare_diagnostics(
        "static-header-inner-bound-use",
        &[("G.java", "class G<W> { class C { W w; } static class S<Q extends C> { Q q; void m() { W w = q.w; } } }")],
        &[],
    );
    assert!(errors.contains("non-static.cant.be.ref"), "{errors}");
}

#[test]
fn headers_of_static_classes_deeper_than_the_generic_owner_cannot_name_its_inner_classes() {
    common::compare_diagnostics(
        "static-header-deep-inner",
        &[("T.java", r#"import java.util.*;
import java.util.function.*;
class T {
  static class C4<X extends Number> {
    class C5<T6> {
      static class C7 extends C5<Integer> { }
      static class C9 extends C5 { }
      static class C10 { C5<String> f; }
      interface I1 { C5<String> m(); }
      interface I2 extends Supplier<C5<String>> { }
      record R(int a) implements Supplier<C5<String>> { public C5<String> get() { return null; } }
      enum E implements Supplier<C5<String>> { A; public C5<String> get() { return null; } }
      class In extends C5<String> { }
    }
    static class C8 extends C5<String> { }
    interface I3 extends Supplier<C5<String>> { }
    class D { static class C11 extends C5<String> { } }
  }
  void m() {
    class L<Y> { class M { } static class S extends M { } }
  }
}"#)],
        &[],
    );
}

#[test]
fn an_implied_qualifier_of_an_inherited_member_class_is_not_checked_against_its_bounds() {
    common::compare_diagnostics(
        "implied-qualifier-bounds",
        &[("T.java", r#"import java.util.*;
import java.util.function.*;
class T {
    Object m() {
        class L<T7 extends List<? extends String>> {
            class C8 { }
            class A extends L<String> { void m() { var v = new C8(); } }
            class B extends L<String> { void m() { C8 v = null; Object o = (C8) null; } }
            class C extends L<String> { void m() { for (C8 c : new ArrayList<C8>()) { } Supplier<C8> s = C8::new; } }
        }
        return null;
    }
    static class D<T7 extends List<? extends String>> {
        class C8 { }
        class E extends D<String> { void m() { Map<C8, List<C8[]>> m = new HashMap<>(); D<Integer>.C8 bad = null; } }
    }
    D<String>.C8 f;
    void g() { Supplier<D<String>.C8> s = null; }
}"#)],
        &[],
    );
}

#[test]
fn uncaptured_qualifiers_leave_wildcards_in_diamonds() {
    common::compare_diagnostics(
        "uncaptured-qualifier-diamond-wildcards",
        &[("T.java", r#"import java.util.*;
class T {
    static class Out<O> { class Dep<A extends O> { Dep() { } Dep(List<A> l) { } } }
    void m(boolean b, int n, Out<? extends Number> w, Out<? extends Number>[] arr, Out<?>[] any) {
        (b ? w : w).new Dep<>();
        Object o = arr[0].new Dep<>();
        Object p = new Object[] { (switch (n) { default -> w; }).new Dep<>() };
        arr[0].new Dep<>(List.of());
        any[0].new Dep<>(new ArrayList<>());
        java.util.function.Supplier<Object> s = () -> arr[0].new Dep<>();
    }
}"#)],
        &[],
    );
    common::compare_program(
        "uncaptured-qualifier-diamond-inferred",
        r#"package demo;
import java.util.*;
public class Main {
    static class Out<O> { class Dep<A extends O> { A a; Dep() { } Dep(List<A> l) { a = l.isEmpty() ? null : l.get(0); } } }
    static class Fix extends Out<String> { }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        Out<? extends Number> w = new Out<Integer>();
        Out<? extends Number>[] arr = new Out[] { w };
        Fix[] fixes = { new Fix() };
        List raw = List.of(1);
        System.out.println(w.new Dep<>().a);
        System.out.println(List.of(arr[0].new Dep<>()).size());
        System.out.println(fixes[0].new Dep<>(List.of("s")).a);
        System.out.println(arr[0].new Dep<>(raw).a);
        var d = w.new Dep<>(List.of());
        Number a = d.a;
        System.out.println(a);
    }
}"#,
    );
}

#[test]
fn nested_result_variables_fail_with_the_newest_enclosing_type() {
    common::compare_diagnostics(
        "nested-result-enclosing-type",
        &[("Main.java", &common::enclosing_types(r#"
    static <T> T third(T a, T b, T c) { return c; }
    static <T> T pick(T a, T b) { return a; }
    static void m(boolean b, Out<String>.In<String> x, Out<Integer>.In<String> w, Out<Integer>.Plain[] pa, Out<?>.Plain[] pb, Out<String>.Plain[] pc) {
        last(id(x), id(w));
        Object o = last(id(x), w);
        third(id(pa), pb, pa);
        last(run(() -> pa), pb);
        last(id(pb), pa);
        last(pa, run(() -> pb));
        third(id(pa), pa, pb);
        third(pa, id(pb), id(pa));
        last(pick(pa, pb), pb);
        last(id(pa), pick(pb, pb));
        List.of(run(() -> pa), run(() -> pc), id(pb), b ? id(pa) : pa);
    }"#))],
        &[],
    );
}

#[test]
fn member_classes_bounded_by_an_enclosing_variable_implement_generic_supertypes() {
    common::compare_program(
        "member-bounded-by-enclosing-variable",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main<O> {
    class Dep<D extends O> implements Supplier<D> { D d; public D get() { return d; } }
    abstract static class AB<X> { abstract X w(); }
    class Ext<D extends O> extends AB<D> { D d; D w() { return d; } }
    class It<D extends O> implements Iterator<D>, Comparable<It<D>> {
        public boolean hasNext() { return false; }
        public D next() { return null; }
        public int compareTo(It<D> o) { return 0; }
    }
    class Two<P extends O> { class Fn<D extends P> implements Function<D, P> { public P apply(D d) { return d; } } }
    public static void main(String[] args) {
        Main<String> m = new Main<>();
        Main<String>.Dep<String> d = m.new Dep<>();
        d.d = "dep";
        Supplier<String> s = d;
        Main<String>.Ext<String> e = m.new Ext<>();
        e.d = "ext";
        AB<String> ab = e;
        Function<String, CharSequence> f = new Main<CharSequence>().new Two<CharSequence>().new Fn<String>();
        System.out.println(s.get() + " " + ab.w() + " " + f.apply("fn") + " " + m.new It<String>().hasNext());
    }
}"#,
    );
    common::compare_diagnostics(
        "member-bounded-by-enclosing-variable-invalid",
        &[(
            "Main.java",
            r#"import java.util.function.*;
class Main<O> {
    class Wrong<D extends O> implements Supplier<D> { public O get() { return null; } }
    class Missing<D extends O> implements Supplier<D> { }
    class Swapped<D extends O> implements Function<D, O> { public D apply(O o) { return null; } }
    void m() { Main<String>.Wrong<Integer> w = null; }
}"#,
        )],
        &[],
    );
}
