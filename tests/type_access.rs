mod common;

use common::compare_diagnostics;

const LIBRARY: &str = r#"package p;

public class Lib {
    public Hidden hidden = new Hidden();
    public Hidden[] many = {};
    class Inner {}
    static class Nested {
        public static class Deep {}
    }
    protected static class Prot {
        private static class Priv {
            public static class Leaf {}
        }
    }
}

class Hidden {
    public int field;
    public void call() {}
}
"#;

#[test]
fn qualified_type_names_check_each_member() {
    compare_diagnostics(
        "qualified_types",
        &[
            ("p/Lib.java", LIBRARY),
            (
                "Use.java",
                r#"import p.Lib;

class Use extends Lib {
    Lib.Inner inner;
    Lib.Nested.Deep deep;
    Lib.Prot prot;
    Lib.Prot.Priv.Leaf leaf;
    p.Lib.Nested[] array;

    void m() throws Outer.Secret.Failure {
        Object o = (Lib.Nested) null;
        Object n = new Prot.Priv.Leaf();
    }
}

class Outer {
    private static class Secret {
        static class Failure extends Exception {}
    }
    Secret.Failure ok;
}

class Other {
    void m(Outer.Secret s) {}
    class C extends Outer.Secret {}
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn members_of_inaccessible_types_are_reported() {
    compare_diagnostics(
        "inaccessible_sites",
        &[
            ("p/Lib.java", LIBRARY),
            (
                "Use.java",
                r#"class Use {
    void m(p.Lib lib) {
        lib.hidden.field = 1;
        int n = lib.many.length;
        lib.hidden.call();
    }
}

class Super {
    Inner i;
    private class Inner {
        int f;
        void open() {}
        private void closed() {}
    }
}

class Sub extends Super {
    void m() {
        i.open();
        i.closed();
        int x = i.f;
    }
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn inner_superclasses_need_an_enclosing_instance() {
    compare_diagnostics(
        "enclosing_instance",
        &[(
            "Outer.java",
            r#"class Outer {
    class Inner {}
    class Sub extends Inner {}
}

class Implicit extends Outer.Inner {}

class Explicit extends Outer.Inner {
    Explicit() {
        super();
    }
}

class Qualified extends Outer.Inner {
    Qualified(Outer o) {
        o.super();
    }
}

class Bodies extends Outer.Inner {
    Bodies() {}
    Bodies(int i) {
        int j = i;
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn inherited_member_types_report_access() {
    compare_diagnostics(
        "inherited_types",
        &[(
            "Base.java",
            r#"class Base {
    private class Hidden {}
    class Visible {}
}

class Derived extends Base {
    class A extends Hidden {}
    class B extends Visible {}
}
"#,
        )],
        &[],
    );
}

const GENERIC: &str = r#"package p;

public class G<T> {
    protected class Pr {
        public Pr() {}
    }
    class Pk {}
    protected @interface Ann {
        int x();
    }
    public static class PubBase {
        public void pm() {}
    }
    static class Pkg extends PubBase {
        public void own(int x) {}
    }
    public static Pkg get() {
        return null;
    }
}
"#;

#[test]
fn members_after_type_arguments_check_access() {
    compare_diagnostics(
        "generic_members",
        &[
            ("p/G.java", GENERIC),
            (
                "q/U.java",
                r#"package q;

import p.G;

public class U {
    G<String>.Pk pk;
    class V extends G<String>.Pr {
        V(G<String> g) {
            g.super();
        }
    }
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn inaccessible_annotation_types_are_not_validated() {
    compare_diagnostics(
        "inaccessible_uses",
        &[
            ("p/G.java", GENERIC),
            (
                "q/W.java",
                r#"package q;

import p.G;

class W {
    @G.Ann(y = 1) void a() {}
    @G.Ann(x = "s") int b;
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn calls_through_inaccessible_types_check_arguments_first() {
    compare_diagnostics(
        "inaccessible_calls",
        &[
            ("p/G.java", GENERIC),
            (
                "q/Calls.java",
                r#"package q;

import p.G;

class Calls {
    void m() {
        G.get().pm(1);
        G.get().own("s");
        G.get().own(1);
    }
}
"#,
            ),
        ],
        &[],
    );
}

const GENERIC_LIBRARY: &str = r#"package p;
public class Api {
    private static class Hidden extends Visible {}
    public static class Visible {}
    public static class Box<T> { public T value; public T get() { return value; } }
    public Hidden hidden = new Hidden();
    public Box<Hidden> box = new Box<>();
    public Api() { box.value = hidden; }
    public void consume(Hidden value) {}
    public void pair(Hidden value, int i) {}
    public Hidden identity() { return box.get(); }
}"#;

#[test]
fn implicit_casts_check_access_to_the_erased_target() {
    let sources = [
        ("p/Api.java", GENERIC_LIBRARY),
        (
            "Use.java",
            r#"import p.Api;
class Use {
    void read(Api api, boolean flag) {
        api.hidden = api.box.get();
        api.hidden = api.box.value;
        var inferred = api.box.get();
        api.consume(api.box.value);
        api.hidden = flag ? api.box.get() : null;
        api.hidden = (api.box.value = api.box.value);
        api.pair(api.box.get(), flag ? 1 : 0);
        synchronized (api.box.value) {}
    }
}"#,
        ),
    ];
    for (name, flags) in [
        ("erased_access", &[][..]),
        ("erased_access_scheduled", &["-XDcompilePolicy=byfile"][..]),
    ] {
        let diagnostics = compare_diagnostics(name, &sources, flags);
        assert_eq!(diagnostics.matches("compiler.err.report.access").count(), 8);
    }
    let diagnostics = compare_diagnostics(
        "erased_access_flow",
        &sources,
        &["-XDshould-stop.ifNoError=FLOW"],
    );
    assert!(diagnostics.is_empty());
}

#[test]
fn module_warning_stops_implicit_cast_diagnostics() {
    let sources = [
        ("module-info.java", "module check { exports p to absent; }"),
        ("p/Api.java", GENERIC_LIBRARY),
        (
            "q/Client.java",
            "package q; class Client { void f(p.Api a) { a.hidden = a.box.get(); } }",
        ),
    ];
    let diagnostics = compare_diagnostics("erased_access_module_warning", &sources, &["-Werror"]);
    assert!(diagnostics.contains("compiler.err.warnings.and.werror"));
}

#[test]
fn generic_reads_can_flow_to_accessible_supertypes() {
    common::compare_class_files(
        "erased_read_values",
        &[
            ("p/Api.java", GENERIC_LIBRARY),
            (
                "demo/Main.java",
                r#"package demo;
import p.Api;
public class Main {
    static Object pass(Object v) { return v; }
    static Api.Visible explicit(Api a) { return (Api.Visible) a.box.value; }
    static Api.Visible assign(Api a) { return (a.box.value = a.box.value); }
    public static void main(String[] args) {
        Api api = new Api();
        Api.Visible visible = api.box.value;
        api.box.value = api.box.get();
        Object value = pass(api.box.get());
        api.box.get();
        System.out.println(visible == value && value == api.identity() && visible == explicit(api) && visible == assign(api));
    }
}"#,
            ),
        ],
        &[],
    );
}

#[test]
fn invalid_binary_member_flags_are_reported_at_use() {
    use common::{Workspace, jdk, success};
    use std::fs;

    let library = Workspace::new("binary-member-flags");
    let source = library.0.join("Bad.java");
    fs::write(&source, "package p; public class Bad { public static volatile int value; public static synchronized native int read(); public static Bad make() { return null; } }").unwrap();
    let factory = library.0.join("Factory.java");
    fs::write(&factory, "package p; public class Factory { public static Bad field; public static Bad make() { return null; } public static Object other() { return null; } }").unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-g:none", "-d"])
            .arg(&library.0)
            .arg(&source)
            .arg(&factory),
    );
    let class = library.0.join("p/Bad.class");
    let valid = fs::read(&class).unwrap();
    let flags = &["-cp", library.0.to_str().unwrap()];
    for (before, after) in [(0x0049u16, 0x0059u16), (0x0129, 0x012d)] {
        let mut bytes = valid.clone();
        let offsets: Vec<_> = bytes
            .windows(2)
            .enumerate()
            .filter_map(|(i, b)| (b == before.to_be_bytes()).then_some(i))
            .collect();
        let [offset] = offsets.as_slice() else {
            panic!("expected one member with flags {before:x}")
        };
        bytes[*offset..*offset + 2].copy_from_slice(&after.to_be_bytes());
        fs::write(&class, bytes).unwrap();
        for code in [
            "class T { p.Bad first; p.Bad second; }",
            "import p.Bad; class T {}",
            "class T { int first = p.Bad.value; int second = p.Bad.value; }",
            "class T { java.util.function.Supplier<?> f = p.Bad::new; }",
            "class T { Object result = p.Factory.make(); }",
            "class T { Object result = p.Factory.field; }",
            "class T { java.util.function.Supplier<?> f = p.Factory::make; }",
        ] {
            let errors = compare_diagnostics("bad-binary-members", &[("T.java", code)], flags);
            assert!(
                errors.contains("compiler.misc.illegal.flag.combo"),
                "{errors}"
            );
        }
        let ok = compare_diagnostics(
            "unused-bad-binary",
            &[("T.java", "class T { Object result = p.Factory.other(); }")],
            flags,
        );
        assert!(ok.is_empty());
    }
}

#[test]
fn qualified_names_prefer_visible_types_over_packages() {
    use common::{Workspace, jdk, success};
    use std::fs;

    let library = Workspace::new("package-type-collision");
    let classpath = library.0.join("classes");
    for (file, source) in [
        ("q.java", "package p; class q { public static class C {} }"),
        (
            "B.java",
            "package p.q; public class B { public static int field; }",
        ),
    ] {
        let file = library.0.join(file);
        fs::write(&file, source).unwrap();
        success(jdk("javac").arg("-d").arg(&classpath).arg(file));
    }
    for source in [
        "package client; import p.q.B; import p.q.*; class T { B a; p.q.B b; int x = p.q.B.field; }",
        "package p; import p.q.C; class T { C a; p.q.C b; }",
        "package p; import p.q.B; class T { B a; p.q.B b; }",
        "class A {} class A$B { static int v; } class T { int x = A.B.v; }",
        "class p {} class T { int x = p.q.B.field; }",
        "@interface N { int value(); } class p {} @N(p.q.B.field) class T {}",
    ] {
        compare_diagnostics(
            "package-type-use",
            &[("T.java", source)],
            &["-cp", classpath.to_str().unwrap()],
        );
    }
}

#[test]
fn member_types_require_type_qualifiers() {
    compare_diagnostics(
        "member-type-qualifier",
        &[(
            "C.java",
            r#"
interface A { class Amb { static int x; } }
interface B { class Amb { static int x; } }
class Base { private static class Hidden { static int x; } }
class C implements A, B {
    static class N { static int x; static void m() {} }
    static C get() { return null; }
    void f(C c, Base b) {
        c.N.x = 1;
        get().N.m();
        Object v = c.N;
        int a = c.Amb.x;
        int h = b.Hidden.x;
        int x = c.unknown;
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn class_literals_are_static_final_assignment_targets() {
    compare_diagnostics(
        "class-literal-targets",
        &[(
            "C.java",
            r#"
class C {
    void f() {
        C.class = null;
        int[][].class = null;
        C[].class = null;
        int.class = "bad";
        C.class += "";
        ++C.class;
        (int[].class)--;
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn missing_binary_supertypes_are_completed_at_their_first_use() {
    use common::{Workspace, jdk, success};
    use std::fs;

    let library = Workspace::new("missing-binary-supertype");
    let source = library.0.join("Dep.java");
    fs::write(&source, "package p; public class Dep implements Intermediate { public int ok() { return 0; } } interface Intermediate extends Outer.Missing {} class Outer { interface Missing {} }").unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&library.0)
            .arg(&source),
    );
    fs::remove_file(library.0.join("p/Outer$Missing.class")).unwrap();
    let flags = &["-cp", library.0.to_str().unwrap()];
    for code in [
        "class T { p.Dep d = new p.Dep(); }",
        "class T extends S {} class S extends p.Dep {}",
        "class T { void use(p.Dep d) { d.unknown(); d.ok(); d.another(); } }",
    ] {
        compare_diagnostics("incomplete-binary-hierarchy", &[("T.java", code)], flags);
    }
}

#[test]
fn unobservable_on_demand_imports_report_the_package_selection() {
    compare_diagnostics(
        "unobservable-imports",
        &[
            ("p/Lib.java", LIBRARY),
            (
                "Client.java",
                "import absent.*;
import absent.deep /* selection */ . leaf.*;
import p.Hidden.*;
class Client {}",
            ),
        ],
        &[],
    );
}

#[test]
fn on_demand_type_conflicts_follow_import_order_and_scope() {
    let sources = [
        (
            "a/X.java",
            "package a; public class X { public static void f() {} }",
        ),
        (
            "b/Types.java",
            "package b; public class Types { public static class X { public static void f() {} } }",
        ),
        (
            "Test.java",
            r#"import static b.Types.*;
import a.*;
import static b.Types.*;
class Test {
    X<?> field;
    void m() {
        X.f();
        java.util.function.Supplier<Object> ref = X::new;
        int count = X.count++;
    }
    void shadow(a.X X) { X.f(); }
}
"#,
        ),
        (
            "Single.java",
            "import a.X; import static b.Types.*; class Single { X x; void m() { X.f(); } }",
        ),
    ];
    compare_diagnostics("on-demand-type-conflicts", &sources, &[]);
}

#[test]
fn static_imports_filter_and_order_inherited_types_at_the_use_site() {
    use common::{Workspace, jdk, success};
    use std::fs;

    let owner = r#"package defs;
public class H {
    public interface A { class X { public static int value; } }
    public interface B { class X { public static int value; } }
    public interface C extends A { class X { public static int value; } }
    public static class R implements C, B, A {}
    public static class Parent { public class X {} }
    public static class OnlyStatic extends Parent implements A {}
    public static class Instance { public Integer X; }
    public interface F { Integer X = 1; }
    public interface G { Integer X = 2; }
    public static class Both extends Instance implements A, B, F {}
}"#;
    let source = r#"import static defs.H.R.*;
class Use {
    X field;
    java.util.function.Supplier<X> invalid = X::new;
    void run() { X.value++; }
}"#;
    let filtered = "import static defs.H.OnlyStatic.*; class Filtered { X x; int n = X.value; }";
    let library = Workspace::new("inherited-static-type-library");
    let file = library.0.join("H.java");
    fs::write(&file, owner).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&library.0)
            .arg(file),
    );
    common::compare_class_files(
        "inherited-static-field-runtime",
        &[
            ("defs/H.java", owner),
            (
                "demo/Main.java",
                "package demo; import static defs.H.Both.X; public class Main { public static void main(String[] args) { System.out.println(X); } }",
            ),
        ],
        &["demo.Main"],
    );
    for (name, import) in [("on-demand", "*"), ("single", "X")] {
        let source = source.replace(".*;", &format!(".{import};"));
        let filtered = filtered.replace(".*;", &format!(".{import};"));
        let shadowed = format!(
            "import static defs.H.R.{import}; class Shadowed {{ static class X {{}} X x; }}"
        );
        let value = format!("import static defs.H.Both.{import}; class Value {{ int n = X; }}");
        let conflict = format!(
            "import static defs.H.Both.{import}; import static defs.H.G.{import}; class Conflict {{ int n = X; }}"
        );
        let examples = [
            ("Use.java", source.as_str()),
            ("Filtered.java", filtered.as_str()),
            ("Shadowed.java", shadowed.as_str()),
            ("Value.java", value.as_str()),
            ("Conflict.java", conflict.as_str()),
        ];
        let mut sources = vec![("defs/H.java", owner)];
        sources.extend(examples);
        let source_errors = compare_diagnostics(&format!("inherited-{name}-source"), &sources, &[]);
        assert!(source_errors.ends_with("4 errors\n"));
        assert_eq!(
            compare_diagnostics(
                &format!("inherited-{name}-binary"),
                &examples,
                &["-cp", library.0.to_str().unwrap()]
            ),
            source_errors
        );
    }
}

#[test]
fn imported_static_methods_keep_their_import_owner() {
    let api = r#"package defs;
public class Api {
    static class Hidden { public static int value() { return 1; } }
    public static class A extends Hidden {}
    public static class B extends Hidden {}
    public static class C extends A { public static int value() { return 2; } }
    public interface I { static int value() { return 3; } }
}"#;
    common::compare_class_files(
        "static-method-import-owners",
        &[
            ("defs/Api.java", api),
            (
                "demo/Main.java",
                "package demo; import static defs.Api.A.*; import static defs.Api.B.*; public class Main {public static void main(String[] a){System.out.println(value() + Named.v() + Hidden.v());}}",
            ),
            (
                "demo/Named.java",
                "package demo; import static defs.Api.A.value; import static defs.Api.B.value; class Named {static int v(){return value();}}",
            ),
            (
                "demo/Hidden.java",
                "package demo; import static defs.Api.A.*; import static defs.Api.C.*; class Hidden {static int v(){return value();}}",
            ),
        ],
        &["demo.Main", "demo.Named", "demo.Hidden"],
    );
    compare_diagnostics(
        "static-import-method-ambiguity",
        &[
            ("defs/Api.java", api),
            (
                "Call.java",
                "import static defs.Api.A.*; import static defs.Api.I.*; import static defs.Api.A.*; class Call {int x=value();}",
            ),
        ],
        &[],
    );
}

#[test]
fn single_type_import_conflicts_follow_javac_phases() {
    let sources = [
        (
            "p/A.java",
            "package p; public class A { public static class X {} }",
        ),
        ("q/X.java", "package q; public class X {}"),
        (
            "X.java",
            r#"import static p.A.X;
import static p.A.absent;
import q.X;
class X {}"#,
        ),
        (
            "Use.java",
            r#"import q.X;
import static p.A.X;
class Use { X x; Class<?> c = X.class; }"#,
        ),
    ];
    for unit in [sources[2], sources[3]] {
        compare_diagnostics(
            "single-type-import-conflicts",
            &[sources[0], sources[1], unit],
            &[],
        );
    }
}

#[test]
fn protected_members_follow_attribution_order() {
    compare_diagnostics(
        "protected_member_order",
        &[
            (
                "p/Base.java",
                "package p; public class Base { protected static class N {} protected int field; protected int method() { return 0; } }",
            ),
            (
                "Use.java",
                r#"import p.Base;
class Use {
    Object first = (Base.N) null;
    class Nested { void m() { Base.N n = null; } }
    int m(Base b) { return b.field + b.method(); }
    { Object last = (Base.N) null; }
}
"#,
            ),
        ],
        &[],
    );
}

#[test]
fn a_same_signature_method_in_another_package_can_leave_an_abstract_requirement() {
    use common::{Workspace, jdk, success};
    use std::fs;

    let api = [
        (
            "p/A.java",
            "package p; public abstract class A { abstract String f(); }",
        ),
        (
            "q/B.java",
            "package q; public abstract class B extends p.A { public String f(){return \"B\";} }",
        ),
        (
            "p/Generic.java",
            "package p; public abstract class Generic<T>{ abstract T convert(T x); }",
        ),
        (
            "p/Exposed.java",
            "package p; public abstract class Exposed extends Generic<String> { @Override protected abstract String convert(String x); }",
        ),
        (
            "q/Body.java",
            "package q; public abstract class Body extends p.Exposed { @Override public String convert(String x) { return x; } }",
        ),
        (
            "p/Late.java",
            "package p; public abstract class Late<S extends CharSequence> extends Generic<S> { public abstract String convert(String s); }",
        ),
        (
            "q/LateBody.java",
            "package q; public abstract class LateBody<S extends CharSequence> extends p.Late<S> { public String convert(String x){return x;} }",
        ),
    ];
    let clients = [
        (
            "z/BadLate.java",
            "package z; public class BadLate extends q.LateBody<String> {}",
        ),
        (
            "z/Leaf.java",
            "package z; public class Leaf extends q.Body {}",
        ),
        ("q/Wrong.java", "package q; public class Wrong extends B {}"),
        (
            "z/Wrong.java",
            "package z; public class Wrong extends q.B {}",
        ),
        (
            "p/Right.java",
            "package p; public class Right extends q.B {}",
        ),
    ];
    let source = compare_diagnostics(
        "abstract-package-contract-source",
        &[api.as_slice(), clients.as_slice()].concat(),
        &[],
    );
    assert!(source.ends_with("3 errors\n"));
    let lib = Workspace::new("abstract-package-contract");
    let mut compiler = jdk("javac");
    compiler
        .current_dir(&lib.0)
        .args(["--release", "21", "-d", "."]);
    for (name, text) in api {
        let file = lib.0.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
        compiler.arg(name);
    }
    success(&mut compiler);
    assert_eq!(
        source,
        compare_diagnostics(
            "abstract-package-contract-binary",
            &clients,
            &["-cp", lib.0.to_str().unwrap()]
        )
    );
}

#[test]
fn specializing_an_inherited_implementation_emits_both_bridges() {
    let source = r#"package demo;
        abstract class A<T> { abstract Number f(T x); }
        abstract class B<S extends CharSequence> extends A<S> { public abstract Integer f(S x); }
        abstract class M<S extends CharSequence> extends B<S> { public Integer f(String x) { return 4; } }
        public class Main extends M<String> {
            public static void main(String[] args) throws Exception {
                for (Class<?> type : new Class<?>[]{CharSequence.class, Object.class})
                    System.out.println(Main.class.getDeclaredMethod("f", type).isBridge());
            }
        }"#;
    assert_eq!(
        common::compare_program("specialized-package-bridges", source),
        b"true\ntrue\n"
    );
}

#[test]
fn package_private_methods_stop_at_the_first_foreign_superclass() {
    let hierarchy = [
        (
            "p/Root.java",
            "package p; public abstract class Root<T> { abstract T apply(T x); T gen(T x){return x;} public static String dispatch(Root<String> r){return r.gen(\"base\");} String get(String s){return s;} public String get(Object o){return \"public\";} static int pick(String s){return 1;} public static int pick(Object o){return 2;} static int lost(){return 0;} int local(){return 0;} }",
        ),
        (
            "q/Middle.java",
            "package q; public abstract class Middle extends p.Root<String> {}",
        ),
        (
            "p/Leaf.java",
            "package p; public class Leaf extends q.Middle { @Override String apply(String x){return x;} @Override String gen(String x){return \"leaf\";} }",
        ),
    ];
    let mut good = hierarchy.to_vec();
    good.extend([
        ("p/Use.java", "package p; import static p.Leaf.*; public class Use { public static String run(){Leaf l=new Leaf(); java.util.function.Function<String,String> f=l::get; return Root.dispatch(l)+f.apply(\"ref\")+l.get(\"call\")+pick(\"import\")+Leaf.pick(\"select\");}}"),
        ("demo/Main.java", "package demo; public class Main {public static void main(String[] x){System.out.println(p.Use.run());}}"),
    ]);
    common::compare_class_files("package-method-path", &good, &["p.Leaf"]);
    let mut bad = hierarchy.to_vec();
    bad.push(("p/Bad.java", "package p; import static p.Leaf.*; class Bad extends Leaf {int x=lost()+Leaf.lost()+this.local();}"));
    assert!(compare_diagnostics("missing-package-methods", &bad, &[]).ends_with("3 errors\n"));
}

#[test]
fn private_fields_of_other_top_level_classes_report_access() {
    let diagnostics = compare_diagnostics(
        "private_top_level_fields",
        &[(
            "X.java",
            r#"public class X {
    private void foo() {
        new A().a2.a.test = 8;
        int i = new A().a2.test;
        new A().test++;
        new A().test += 1;
    }
    class In { int k(A a) { return a.test; } }
}
class A { private int test; A a2; A a = new A(); }
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err.report.access").count(), 5);
}

#[test]
fn generated_synthetic_fields_are_not_visible() {
    let diagnostics = compare_diagnostics(
        "generated_synthetic_fields",
        &[(
            "X.java",
            r#"public class X {
    void m(int x) { assert x > 0; boolean b = $assertionsDisabled; }
    enum E { A; static Object m() { return $VALUES; } }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err.cant.resolve").count(), 2);
}

#[test]
fn qualified_names_prefer_fields_to_member_types() {
    compare_diagnostics(
        "field-before-member-type",
        &[(
            "B.java",
            r#"class A {
    public final class B { public final String length = "very long"; }
    public static int [] B = new int[5];
    static class C { static int v; }
    static String C = "s";
}
public class B {
    public static void main(String[] args) {
        System.out.println(A.B.length);
        System.out.println(A.C.length());
        System.out.println(A.C.v);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn a_source_package_hides_an_unexported_module_package() {
    let errors = compare_diagnostics(
        "source-package-hides-module-package",
        &[
            (
                "jdk/internal/misc/Mine.java",
                "package jdk.internal.misc;\npublic class Mine { Unsafe u; }",
            ),
            (
                "q/Use.java",
                r#"package q;
import jdk.internal.misc.Unsafe;
class Use { jdk.internal.misc.Mine m; Unsafe u; jdk.internal.misc.VM vm; }"#,
            ),
        ],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.cant.resolve").count(), 4);
}

#[test]
fn inaccessible_intersection_method_owner_points_to_the_receiver_call() {
    compare_diagnostics(
        "intersection-owner-position",
        &[
            ("p/Visible.java", r#"package p;
interface Hidden { void run(); }
public interface Visible extends Hidden {}"#),
            ("X.java", r#"class X<T extends Number & p.Visible> {
    T get() { return null; }
    void f(X<T> a) {
        a.get().run();
        (a.get()).run();
        ((T) a.get()).run();
        get().run();
    }
}"#),
        ],
        &[],
    );
}

#[test]
fn missing_types_require_a_visible_package_not_just_a_platform_subpackage() {
    let errors = compare_diagnostics(
        "missing-platform-parent",
        &[("A.java", r#"import javax.annotation.*;
class A {
    @javax.annotation.Resource Object resource;
    java.Missing other;
}"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.doesnt.exist: javax.annotation").count(), 2);
}

#[test]
fn missing_types_in_unreadable_platform_packages() {
    let source = ("T.java", "package p; class T { java.sql.Missing x; java.sql.Date d; }");
    let hidden = compare_diagnostics(
        "missing-platform-unreadable",
        &[("module-info.java", "module app {}"), source],
        &[],
    );
    assert!(hidden.contains("compiler.err.doesnt.exist: java.sql"));
    assert!(hidden.contains("compiler.err.package.not.visible: java.sql"));
    for release in ["9", "10"] {
        let flags = ["--release", release, "-Xlint:-options"];
        let legacy = compare_diagnostics(
            "missing-platform-legacy",
            &[("T.java", "class T { javax.annotation.Missing x; java.sql.Missing y; }")],
            &flags,
        );
        assert!(legacy.contains("compiler.err.doesnt.exist: javax.annotation"));
        assert!(legacy.contains("compiler.misc.location: kindname.package, java.sql"));
        let limited = compare_diagnostics(
            "missing-platform-limited",
            &[source],
            &[&flags[..], &["--limit-modules", "java.base"]].concat(),
        );
        assert!(limited.contains("compiler.err.doesnt.exist: java.sql"));
        assert!(limited.contains("compiler.err.package.not.visible: java.sql"));
    }
}

#[test]
fn legacy_wildcard_imports_enter_parent_packages_in_file_order() {
    let legacy = &["--release", "8", "-Xlint:-options"];
    let first = ("First.java", "import org.w3c.dom.*; class First {}");
    let second = ("Second.java", "class Second { org.Missing field; }");
    let before = compare_diagnostics("legacy-package-before", &[first, second], legacy);
    let after = compare_diagnostics("legacy-package-after", &[second, first], legacy);
    assert!(before.contains("compiler.err.cant.resolve.location"));
    assert!(after.contains("compiler.err.doesnt.exist: org"));
    let classless = ("Imports.java", "import org.w3c.dom.*;");
    let deferred = compare_diagnostics("legacy-package-deferred", &[classless, second], legacy);
    assert_eq!(deferred, after);
}
