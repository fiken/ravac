mod common;

use common::{Workspace, compare_diagnostics, jdk, ravac};

#[test]
fn synchronization_uses_the_monitor_declared_type() {
    let diagnostics = compare_diagnostics(
        "synchronization",
        &[(
            "Locks.java",
            r#"class Locks {
    <T extends Integer> void lock(Integer boxed, T variable, Integer[] array) {
        synchronized (boxed) {}
        synchronized (variable) {}
        synchronized (array) {}
        synchronized ((Object) boxed) {}
    }
    @SuppressWarnings("synchronization")
    void suppressed(Integer boxed) { synchronized (boxed) {} }
}"#,
        )],
        &[],
    );
    assert!(diagnostics.contains("1 warning"));
}

#[test]
fn identity_lint_follows_compiler_release_and_suppression_scope() {
    let locks = [(
        "Locks.java",
        r#"class Locks {
        void lock(Integer i) { synchronized (i) {} }
        @SuppressWarnings("identity") void identity(Integer i) { synchronized (i) {} }
        @SuppressWarnings("synchronization") void old(Integer i) { synchronized (i) {} }
    }"#,
    )];
    for flags in [
        &["-Xlint:identity"][..],
        &["-Xlint:none,synchronization"],
        &["-nowarn", "-Xlint:synchronization"],
    ] {
        compare_diagnostics("identity-release", &locks, flags);
    }
    if common::success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        compare_diagnostics(
            "identity-types",
            &[(
                "Identity.java",
                r#"import java.lang.ref.WeakReference;
        class Identity {
            @SuppressWarnings("identity") WeakReference<Integer> boxed = new WeakReference<>(1);
            WeakReference<Integer> field, another;
            void check(Integer i) {
                var inferred = new WeakReference<>(i);
                @SuppressWarnings("synchronization") WeakReference<Integer> local = new WeakReference<>(i);
            }
        }"#,
            )],
            &["--release", "25"],
        );
    }
}

#[test]
fn lossy_compound_assignments_are_reported() {
    compare_diagnostics(
        "lossy",
        &[(
            "Lossy.java",
            r#"class Lossy {
    void m(byte b, short s, char c, int i, long l, float f, double d, Integer boxed) {
        b += 1; b += 1000; b += i; s -= l; c *= f; i /= d; l %= f; f += d;
        i += l; i += 'a'; d += l; boxed += 2;
        b += 127; c += 65535; c += -1; s += 1L;
    }
    @SuppressWarnings("lossy-conversions")
    void n(int i, long l) { i += l; }
}
"#,
        )],
        &["-Xlint:lossy-conversions", "-Xmaxwarns", "100"],
    );
}

const USER: &str =
    "class User {\n    Helper h;\n    Other.Nested n;\n    java.util.List<Helper> list;\n}\n";
const OTHER: &str = "public class Other {\n    public static class Nested {}\n    Helper own;\n}\n\nclass Helper {\n    Helper self;\n}\n";

#[test]
fn auxiliary_classes_are_reported_outside_their_file() {
    for flags in [&["-Xlint:auxiliaryclass"][..], &[]] {
        compare_diagnostics(
            "auxiliary",
            &[("User.java", USER), ("Other.java", OTHER)],
            flags,
        );
    }
}

#[test]
fn auxiliary_classes_from_class_files_are_reported() {
    let workspace = Workspace::new("auxiliary_classfile");
    std::fs::write(workspace.0.join("Other.java"), OTHER).unwrap();
    std::fs::write(workspace.0.join("User.java"), USER).unwrap();
    let status = jdk("javac")
        .current_dir(&workspace.0)
        .args(["-d", "lib", "Other.java"])
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::remove_file(workspace.0.join("Other.java")).unwrap();
    let run = |mut compiler: std::process::Command, out: &str| {
        let output = compiler
            .current_dir(&workspace.0)
            .args([
                "-XDrawDiagnostics",
                "-Xlint:auxiliaryclass",
                "-cp",
                "lib",
                "-d",
                out,
            ])
            .arg("User.java")
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    assert_eq!(run(ravac(), "ours"), run(jdk("javac"), "reference"));
}

#[test]
fn interfaces_do_not_inherit_protected_object_methods() {
    compare_diagnostics(
        "interface_object",
        &[(
            "Iface.java",
            "interface Iface {\n    static void m(Iface i) throws Throwable {\n        i.finalize();\n        Object o = i.clone();\n        i.hashCode();\n    }\n}\n",
        )],
        &[],
    );
}

#[test]
fn static_members_selected_through_expressions_are_reported() {
    let source = r#"class S extends P {
    static int sf; static void sm() {}
    void m(S s, I i) {
        this.sf = 1; this.sm(); super.pm(); int a = super.pf; ((S) null).sm(); s.sm(); S.this.sm();
        int b = s.sf++; s.sf += 2; int c = i.K; Object o = s.sf; int d = this.pc; S.sm(); int e = P.pc;
        var obj = new Object() { static void foo() {} static int k; };
        obj.foo(); int j = obj.k;
    }
    class In { void x() { S.this.sm(); } }
    @SuppressWarnings("static") void q(S s) { s.sm(); }
}
class P { static int pf; static void pm() {} static final int pc = 3; }
interface I { int K = 1; }
"#;
    for flags in [
        &["-Xlint:static"][..],
        &["-Xlint:all", "-Werror"],
        &["-Xlint:all,-static"],
        &[],
    ] {
        compare_diagnostics("static_lint", &[("S.java", source)], flags);
    }
}

#[test]
fn safe_varargs_is_checked_like_javac() {
    compare_diagnostics(
        "safe_varargs",
        &[(
            "S.java",
            r#"import java.util.*;
import java.util.function.Supplier;
class S {
    Object f; Object[] fa;
    S(Object o) {}
    @SafeVarargs S(int x, List<String>... ls) { this((Object) ls); }
    @SafeVarargs void virt(List<String>... ls) {}
    @SafeVarargs static void nonVar(List<String> ls) {}
    @SafeVarargs static void reif(String... ss) {}
    @SafeVarargs void virtNon(int x) {}
    @SafeVarargs final void wild(List<?>... ls) { Object o = ls; }
    @SafeVarargs final Object uses(List<String>... ls) {
        Object o = ls; Object[] a = ls; List<String>[] same = ls; f = ls; this.fa = ls;
        Object[][] nested = {ls}; Object cast = (Object) ls; Object arr = (List<String>[]) ls;
        take(ls); same(ls); objs(ls, ls); new S(ls);
        Object c = true ? ls : null; Object d = ls == null ? null : ls;
        Supplier<Object> s = () -> ls; Supplier<Object> t = () -> { return ls; };
        String str = ls.length > 0 ? "" : null; Object first = ls[0];
        return ls;
    }
    @SafeVarargs private void priv(List<String>... ls) { Object o = ls; }
    @SafeVarargs static <T> void gen(T... ts) { T[] same = ts; }
    @SuppressWarnings("varargs") @SafeVarargs static void quiet(List<String>... ls) { Object o = ls; }
    static <T> void open(T... ts) {}
    static void take(Object o) {}
    @SafeVarargs static void same(List<String>... ls) {}
    static void objs(Object... os) {}
    void calls() { virt(List.of()); same(List.of()); }
}
interface I { @SafeVarargs default void d(List<String>... ls) {} @SafeVarargs static void s(List<String>... ls) {} }
"#,
        )],
        &["-Xlint:varargs,unchecked"],
    );
}

#[test]
fn overloads_account_for_arity_and_type_parameters() {
    let source = r#"import java.util.function.*;
interface I {}
interface J {}
interface Overloads {
    <X extends I & J> void reordered(IntConsumer f, X x);
    <Y extends J & I> void reordered(Consumer<Integer> f, Y y);
    <X extends Object & I & J> void explicit(IntConsumer f, X[] x);
    <Y extends J & I> void explicit(Consumer<Integer> f, Y[] y);
    <T, U extends Number> void bounds(IntConsumer f, T x);
    <T, U extends CharSequence> void bounds(Consumer<String> f, T x);
    <T> void unequal(IntConsumer f, T x);
    <T, U> void unequal(Consumer<String> f, T x);
    <T> void equal(IntConsumer f, T x);
    <U> void equal(Consumer<String> f, U x);
    void args(IntConsumer... f);
    void args(Consumer<String> f, Consumer<String> g);
    void zero(Runnable f);
    void zero(Supplier<String> f);
    void arity(IntConsumer f);
    void arity(BiConsumer<String, String> f);
    String KEY = "overloads";
    @SuppressWarnings(KEY) void suppressed(IntConsumer f);
    void suppressed(Consumer<String> f);
}"#;
    let sources = [("Overloads.java", source)];
    let warnings = compare_diagnostics("overloads", &sources, &["-Xlint:overloads", "-Werror"]);
    assert!(warnings.contains("4 warnings"));
    compare_diagnostics(
        "overloads_off",
        &sources,
        &["-Xlint:all,-overloads", "-Werror"],
    );
}

#[test]
fn overloads_respect_package_private_inheritance() {
    compare_diagnostics(
        "overloads_packages",
        &[
            (
                "p/A.java",
                "package p; public class A { void f(java.util.function.Consumer<Integer> x) {} }",
            ),
            ("q/B.java", "package q; public class B extends p.A {}"),
            (
                "p/C.java",
                "package p; public class C extends q.B { void f(java.util.function.IntConsumer x) {} }",
            ),
        ],
        &["-Xlint:overloads", "-Werror"],
    );
}

#[test]
fn overloads_warn_once_for_hidden_static_methods_and_locate_anonymous_owners() {
    let source = r#"import java.util.function.*;
class Base {
    static void f(IntConsumer x) {}
    static void f(Consumer<Integer> x) {}
}
class Child extends Base {
    static void f(Consumer<Integer> x) {}
    Object x = new Object() {
        void g(IntConsumer y) {}
        void g(Consumer<Integer> y) {}
    };
}"#;
    let diagnostics = compare_diagnostics(
        "overloads_hidden",
        &[("Child.java", source)],
        &["-Xlint:overloads", "-Werror"],
    );
    assert!(diagnostics.contains("2 warnings"));
}

#[test]
fn serializable_access_distinguishes_members_and_lambda_targets() {
    let src = [(
        "T.java",
        r#"
import java.io.Serializable;
class Other { static void touch() {} }
class T {
    interface Task extends Serializable { Object run() throws Throwable; }
    static class Holder implements Serializable {
        private static final long serialVersionUID = 1L;
        Runnable a() {
            class Local { void call() { Other.touch(); } }
            Runnable r = new Runnable() {
                class Nested { void call() { Other.touch(); } }
                public void run() { Other.touch(); }
            };
            return () -> Other.touch();
        }
        Task b() { return () -> { Other.touch(); return super.clone(); }; }
    }
    @SuppressWarnings("serial")
    Task quiet() { return this::clone; }
    Task warned() { return this::clone; }
}"#,
    )];
    compare_diagnostics("serial-access-lint", &src, &["-Xlint:serial"]);
    compare_diagnostics(
        "serial-access-option",
        &src,
        &["-XDwarnOnAccessToMembers", "-Werror"],
    );
}

#[test]
fn raw_member_types_follow_validation_order_and_keep_type_annotations() {
    let source = r#"
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A { String value() default ""; }
@Target(ElementType.TYPE_USE) @interface B {
    byte b(); char c(); double d(); float f(); long l(); Class<?>[] cl();
    ElementType kind(); int[] values(); A nested();
}
class Test<T> {
    static final int N = 3;
    class Inner<I> { class Bare {} }
    static class G<X> {}
    @Deprecated @A("type") G @A [] field = new @A G @A [0];
    @B(b=0xff-256, c='x', d=1, f=Float.POSITIVE_INFINITY, l=2, cl={String[].class, void.class},
       kind=ElementType.FIELD, values=N, nested=@A(value="x" + "y")) G literals;
    @A("out") G method(@A("in") G input, Inner<G>.Bare other) { return input; }
    <S extends Inner<String>> void use(S owner) { owner.new Bare(); }
    void create(Inner raw, Inner<String> typed) {
        raw.new Bare();
        raw.new @A("new") Bare() {};
        typed.new Bare();
        class Local<L> {}
        Local local = new Local();
        @SuppressWarnings("rawtypes") G quiet;
    }
}
"#;
    for flags in [
        &["-Xlint:rawtypes", "-Werror"][..],
        &["-Xlint:rawtypes"],
        &["-Xlint:-rawtypes"],
    ] {
        compare_diagnostics("raw-member-validation", &[("Test.java", source)], flags);
    }
}

#[test]
fn constructor_escape_tracks_selected_methods_and_prunes_call_chains() {
    let source = r#"public class Owner {
        Owner field = project(this);
        public Owner() { this(1); }
        public Owner(int n) { forward(this); }
        public Owner(long n) { forward(new Object()); }
        public Owner(char n) { Runnable r = this::hook; System.out.println((r)); }
        @SuppressWarnings("this-escape") public Owner(boolean b) { hook(); }
        private static Owner project(Owner value) { return value; }
        private static void forward(Object safe) {}
        private static void forward(Owner value) { value.hook(); }
        public void hook() {}
    }"#;
    for flag in ["-Xlint:this-escape", "-Xlint:-this-escape"] {
        let diagnostics = compare_diagnostics(
            "constructor_escape",
            &[("Owner.java", source)],
            &[flag, "-Werror"],
        );
        assert_eq!(
            diagnostics.contains("compiler.warn.possible.this.escape.location"),
            flag == "-Xlint:this-escape"
        );
    }
}

#[test]
fn constructor_escape_follows_outer_instances_and_delegated_initializers() {
    let source = r#"import java.util.*;
    public class Owner {
        private int field = hook();
        public Owner() { this(0); }
        @SuppressWarnings("this-escape") private Owner(int x) {}
        public Owner(long x) {
            Runnable r = new Runnable() { public void run() { Owner.this.hook(); } };
            r.run();
        }
        public Owner(float x) { for (Object v : new Items()) v.hashCode(); }
        public Owner(String x) {
            java.util.function.Consumer<String> r = new java.util.function.Consumer<>() {
                public void accept(String s) { Owner.this.hook(); }
            };
            r.accept(x);
        }
        public Owner(boolean b) {
            Runnable r = b ? new Visible() : new Hidden();
            r.run();
        }
        public Owner(char c) { Object[] a = new Object[]{new Hidden()}; a[0].hashCode(); }
        public Owner(byte b) { recurse(this); }
        private void recurse(Owner value) { visit(value); visit(value); }
        private void visit(Owner value) { recurse(value); value.hook(); }
        public class Visible implements Runnable { public void run() {} }
        private class Hidden implements Runnable { public void run() {} }
        private class Items implements Iterable<Object> {
            public Iterator<Object> iterator() { Owner.this.hook(); return null; }
        }
        int hook() { return 1; }
        public static class Delegates {
            int value = value();
            public Delegates() { this(1); }
            @SuppressWarnings("this-escape") private Delegates(int x) { }
            int value() { return 1; }
        }
    }"#;
    for lint in ["-Xlint:this-escape", "-Xlint:-this-escape"] {
        compare_diagnostics("escape-inner-iteration", &[("Owner.java", source)], &[lint]);
    }
}

#[test]
fn constructor_escape_follows_the_compilers_warning_phase() {
    let source = "public class Owner { public Owner() { hook(); } void hook() {} }";
    for stop in ["FLOW", "TRANSTYPES"] {
        for policy in [&[][..], &["-XDverboseCompilePolicy"][..]] {
            let limit = format!("--should-stop=ifNoError={stop}");
            let mut flags = vec!["-Xlint:this-escape", &limit];
            flags.extend(policy);
            compare_diagnostics("escape-phase", &[("Owner.java", source)], &flags);
        }
    }
}

#[test]
fn nested_classes_attribute_their_superclasses_before_member_warnings() {
    let sources = [
        (
            "Child.java",
            r#"class Child {
    void before() { new Old(); }
    Parent nested = new Parent() { void hook() {} };
    void after() { new Old(); }
}"#,
        ),
        (
            "Parent.java",
            r#"class Parent extends Base {
    void inherited() {}
    @Deprecated void hook() {}
}
class Base { @Deprecated void inherited() {} }
@Deprecated class Old {}"#,
        ),
    ];
    for options in [
        &["-Xlint:deprecation"][..],
        &["-Xlint:deprecation", "-Xmaxwarns", "2"],
        &["-Xlint:deprecation", "-XDcompilePolicy=byfile"],
    ] {
        compare_diagnostics("nested_superclass_warnings", &sources, options);
    }
}

#[test]
fn dangling_doc_comments_use_the_declaration_scope_and_compiler_version() {
    let source = r#"/** first */ /** second */ /** primary */
class Docs {
    /// group
    /// continued

    /** primary */ int i;
    void method(/** misplaced */ int x) {
        /** ignored */ x++;
        /** ignored by next declaration */
    }
    /** extra */ /** primary */ @SuppressWarnings("dangling-doc-comments") int hidden;
    enum Kind { A /** looked ahead */, B; }
    void local() {
        /** primary */ final /** ignored */ int x /** reported */ = 0;
        try (java.io.StringReader /** resource */ r = new java.io.StringReader("")) {}
    }
    class /** overwritten */ Nested { @SuppressWarnings("dangling-doc-comments") int /** hidden */ x; }
}"#;
    for options in [
        &["-Xlint:dangling-doc-comments", "-Werror"][..],
        &[
            "-Xlint:dangling-doc-comments",
            "--disable-line-doc-comments",
        ],
        &["-Xlint:all", "-Xlint:-dangling-doc-comments"],
        &["-Xlint:none", "-Xlint:dangling-doc-comments"],
    ] {
        compare_diagnostics("dangling-doc-comments", &[("Docs.java", source)], options);
    }
    let compact =
        "void /** ignored */ main(){} /** ignored */ /** primary */ class /** reported */ N {}";
    for release in ["21", "25"] {
        compare_diagnostics(
            "compact-doc-comments",
            &[("Compact.java", compact)],
            &[
                "-Xlint:dangling-doc-comments",
                "--release",
                release,
                "-Werror",
            ],
        );
    }
}

#[test]
fn restricted_warnings_follow_the_selected_declaration() {
    let w = Workspace::new("restricted");
    let supported = jdk("javac")
        .args(["-Xlint:restricted", "-version"])
        .output()
        .unwrap()
        .status
        .success();
    if !supported {
        assert!(
            !ravac()
                .args(["-Xlint:restricted", "-version"])
                .output()
                .unwrap()
                .status
                .success()
        );
        return;
    }
    let exports = ["--add-exports", "java.base/jdk.internal.javac=ALL-UNNAMED"];
    std::fs::write(
        w.0.join("Api.java"),
        r#"
import jdk.internal.javac.Restricted;
class Api {
    @Restricted int f(int x) { return x; }
    int f(String x) { return 1; }
}
class Inherits extends Api {}
class Overrides extends Api { int f(int x) { return x; } }
"#,
    )
    .unwrap();
    std::fs::write(
        w.0.join("Uses.java"),
        r#"
import java.util.function.IntUnaryOperator;
class Uses {
    void check(Inherits a, Overrides b) {
        a.f(a.f(1)); a.f(""); b.f(1);
        IntUnaryOperator inherited = a::f, overridden = b::f;
    }
    @SuppressWarnings("restricted") void quiet(Api a) { a.f(1); }
}
"#,
    )
    .unwrap();
    let run = |mut cmd: std::process::Command, args: &[&str]| {
        let r = cmd
            .current_dir(&w.0)
            .args([
                "-XDrawDiagnostics",
                "-Xlint:restricted",
                "-Werror",
                "-d",
                "out",
            ])
            .args(args)
            .arg("Uses.java")
            .output()
            .unwrap();
        (r.status.code(), String::from_utf8(r.stderr).unwrap())
    };
    let sources = [exports[0], exports[1], "Api.java"];
    common::success(
        jdk("javac")
            .current_dir(&w.0)
            .args(exports)
            .args(["-d", "lib", "Api.java"]),
    );
    for (args, warned) in [
        (&sources[..], true),
        (&[exports[0], exports[1], "-cp", "lib"], true),
        (&["--release", "21", "-cp", "lib"], false),
        (&["-cp", "lib"], false),
    ] {
        let reference = run(jdk("javac"), args);
        assert_eq!(
            reference.1.contains("3 warnings"),
            warned,
            "{}",
            reference.1
        );
        assert_eq!(run(ravac(), args), reference);
    }

    let diagnostics = compare_diagnostics(
        "restricted_ctsym",
        &[(
            "Historical.java",
            r#"
import java.lang.foreign.MemorySegment;
import java.util.function.LongFunction;
class Historical {
    LongFunction<MemorySegment> reference = MemorySegment.NULL::reinterpret;
    @SuppressWarnings("restricted") void quiet() { MemorySegment.NULL.reinterpret(1); }
}"#,
        )],
        &["--release", "22", "-Xlint:restricted"],
    );
    assert!(diagnostics.contains(
        "compiler.warn.restricted.method: java.lang.foreign.MemorySegment, reinterpret(long)"
    ));
}
