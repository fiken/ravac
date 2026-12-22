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
    let w = Workspace::new("auxiliary-plain");
    std::fs::write(w.0.join("User.java"), USER).unwrap();
    std::fs::write(w.0.join("Other.java"), OTHER).unwrap();
    let plain = |mut compiler: std::process::Command| {
        let output = compiler
            .current_dir(&w.0)
            .args(["-Xlint:auxiliaryclass", "-d", "out", "User.java", "Other.java"])
            .output()
            .unwrap();
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(plain(ravac()), plain(jdk("javac")));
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

/// javac warns wherever a name resolves to a class of `jdk.unsupported`: imports during Enter,
/// before any class is attributed, a call's qualifier after its arguments, and inferred variable
/// types without a position before javac 23.
#[test]
fn proprietary_classes_are_reported_at_each_reference() {
    let workspace = Workspace::new("proprietary");
    let sources = [
        (
            "Q.java",
            r#"import sun.misc.Unsafe;
public class Q extends P<Unsafe> {
    Q() { super(null); }
    Unsafe q = Unsafe.getUnsafe();
}
"#,
        ),
        (
            "P.java",
            r#"import sun.misc.*;
import static sun.misc.Unsafe.getUnsafe;
import static sun.misc.Unsafe.*;
import java.util.*;
import java.util.function.*;
import com.sun.nio.file.ExtendedOpenOption;
import sun.misc.Signal;
import sun.misc.SignalHandler;
import sun.reflect.ReflectionFactory;

public class P<T extends Unsafe> implements SignalHandler {
    Unsafe field = Unsafe.getUnsafe();
    sun.misc.Unsafe qualified = sun.misc.Unsafe.getUnsafe();
    Map<Unsafe, List<? extends Unsafe[]>> generic = new HashMap<Unsafe, List<? extends Unsafe[]>>();
    static final Object OPTION = ExtendedOpenOption.DIRECT;
    static { Unsafe x = getUnsafe(); }
    P(Unsafe p) { }
    public void handle(Signal s) { }
    <U extends Unsafe> U method(U u, Unsafe... rest) { return u; }
    Object body(Object o) throws Exception {
        Unsafe a = Unsafe.getUnsafe();
        Unsafe b = (Unsafe) o;
        if (o instanceof Unsafe) { }
        Class<?> c = Unsafe.class;
        Class<?> d = sun.misc.Unsafe[].class;
        Supplier<Unsafe> s = Unsafe::getUnsafe;
        Supplier<Object> t = sun.misc.Unsafe::getUnsafe;
        Supplier<Object> l = () -> Unsafe.getUnsafe();
        SignalHandler inferred = g -> { };
        for (var each : generic.keySet()) { }
        Signal.handle(new Signal("INT"), this);
        var v = Unsafe.getUnsafe();
        v.pageSize();
        Object array = new Unsafe[0];
        this.<Unsafe>method(null);
        ReflectionFactory factory = ReflectionFactory.getReflectionFactory();
        switch (o) { case Unsafe u -> { } default -> { } }
        return new SignalHandler() { public void handle(Signal g) { Unsafe.getUnsafe(); } };
    }
    static class Nested { Unsafe f; static Unsafe g() { return Unsafe.getUnsafe(); } }
    enum E { A(Unsafe.getUnsafe()); E(Unsafe u) { } }
}
"#,
        ),
    ];
    for (path, source) in sources {
        std::fs::write(workspace.0.join(path), source).unwrap();
    }
    let run = |mut compiler: std::process::Command, flags: &[&str]| {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["-XDrawDiagnostics", "-d", "out"])
            .args(flags)
            .args(["Q.java", "P.java"])
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    for (flags, warnings) in [
        (&[][..], 56),
        (&["-nowarn"], 56),
        (&["-Xlint:all"], 56),
        (&["-Werror"], 56),
        (&["-Xmaxwarns", "3"], 3),
        (&["--release", "21"], 56),
        (&["-XDignore.symbol.file"], 0),
        (&["-XDignore.symbol.file=false"], 0),
    ] {
        let reference = run(jdk("javac"), flags);
        assert_eq!(
            reference.1.matches("compiler.warn.sun.proprietary").count(),
            warnings,
            "{flags:?}: {}",
            reference.1
        );
        assert_eq!(run(ravac(), flags), reference, "{flags:?}");
    }
}

/// javac resolves a file's imports after it enters all classes and before it completes the
/// file's first class. Import warnings count against `-Xmaxwarns`, and `--release` keeps them
/// with `-XDignore.symbol.file`.
#[test]
fn proprietary_import_warnings_follow_enter() {
    const UNSAFE: &str = "import sun.misc.Unsafe;\n";
    let a = (
        "A.java",
        "import sun.misc.Unsafe;\nclass A { Unsafe u = Unsafe.getUnsafe(); }\n",
    );
    let b = (
        "B.java",
        "import sun.misc.Signal;\nclass B { Signal s = new Signal(\"INT\"); }\n",
    );
    let many = (
        "T.java",
        "import sun.misc.Unsafe;\nimport com.sun.nio.file.ExtendedOpenOption;\nclass T { Unsafe u = Unsafe.getUnsafe(); Object o = ExtendedOpenOption.NOSHARE_READ; sun.misc.SignalHandler h; sun.reflect.ReflectionFactory f; }\n",
    );
    let missing_super = format!("{UNSAFE}class T extends Missing {{ }}\n");
    let missing_member = format!("{UNSAFE}class T {{ Missing m() {{ return null; }} }}\n");
    let duplicate = format!("{UNSAFE}class T {{ }}\nclass T {{ }}\n");
    let misplaced = format!("{UNSAFE}public class Other {{ }}\n");
    let later = "import sun.misc.Signal;\nclass V extends Absent { }\n";
    let cyclic = format!("{UNSAFE}class A extends B {{ }}\nclass B extends A {{ }}\n");
    let unresolved = "import sun.misc.Unsafe;\nimport sun.misc.Nope;\nimport sun.nope.Unsafe;\nimport static sun.misc.Unsafe.getUnsafe;\nimport static sun.misc.Nope.*;\nimport sun.misc.Signal;\nclass T { }\n";
    let preview = "import com.sun.source.tree.DeconstructionPatternTree;\nimport static com.sun.source.tree.DeconstructionPatternTree.*;\nclass T { DeconstructionPatternTree t; }\n";
    let cases: &[(&[(&str, &str)], &[&[&str]])] = &[
        (
            &[(
                "T.java",
                "import com.sun.source.tree.StringTemplateTree;\nclass T { }\n",
            )],
            &[&[], &["-Werror"]],
        ),
        (
            &[a, b],
            &[
                &["-XDcompilePolicy=byfile", "-Xmaxwarns", "1"],
                &["-Xlint:all", "-Werror", "-Xmaxwarns", "1"],
                &["-Xlint:all", "-Werror", "-Xmaxwarns", "2"],
                &["-Xlint:all", "-Werror"],
            ],
        ),
        (&[("T.java", &missing_super)], &[&[], &["-Werror"]]),
        (&[("T.java", &missing_member)], &[&[]]),
        (&[("T.java", &duplicate)], &[&[]]),
        (&[("T.java", &misplaced)], &[&[]]),
        (&[("T.java", &missing_super), ("V.java", later)], &[&[]]),
        (&[("T.java", &cyclic)], &[&[]]),
        (&[("T.java", unresolved)], &[&[]]),
        (
            &[
                a,
                (
                    "B.java",
                    "import sun.misc.Signal;\nclass B { Missing m; Signal s = new Signal(\"INT\"); }\n",
                ),
                (
                    "C.java",
                    "import sun.misc.SignalHandler;\nimport static sun.misc.Unsafe.nope;\nclass C { SignalHandler h = SignalHandler.SIG_DFL; }\n",
                ),
            ],
            &[&[]],
        ),
        (&[("T.java", preview)], &[&["--release", "20"]]),
        (
            &[(
                "T.java",
                "import sun.misc.Unsafe;\nclass T { int m() { } }\n",
            )],
            &[&[], &["-Werror"]],
        ),
        (
            &[many],
            &[
                &["--release", "17", "-XDignore.symbol.file=false"],
                &["--release", "11", "-XDignore.symbol.file"],
                &["--release", "21", "-XDignore.symbol.file"],
                &["-source", "17", "-XDignore.symbol.file"],
            ],
        ),
    ];
    for (index, (sources, flag_sets)) in cases.iter().enumerate() {
        let workspace = Workspace::new(&format!("proprietary_enter_{index}"));
        for (path, source) in *sources {
            std::fs::write(workspace.0.join(path), source).unwrap();
        }
        for flags in *flag_sets {
            let run = |mut compiler: std::process::Command| {
                let output = compiler
                    .current_dir(&workspace.0)
                    .args(["-XDrawDiagnostics", "-d", "out"])
                    .args(*flags)
                    .args(sources.iter().map(|(path, _)| path))
                    .output()
                    .unwrap();
                (
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                )
            };
            assert_eq!(run(ravac()), run(jdk("javac")), "case {index} {flags:?}");
        }
    }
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

/// Compares ordinary diagnostics, where javac prints a class by its simple name unless the message
/// has two classes of that name. Drops javac's type-variable explanations, which ravac does not
/// print for warnings.
fn compare_plain(name: &str, sources: &[(&str, &str)], flags: &[&str]) -> String {
    let w = Workspace::new(name);
    for (path, source) in sources {
        let file = w.0.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, source).unwrap();
    }
    let run = |mut compiler: std::process::Command| {
        let output = compiler
            .current_dir(&w.0)
            .args(["-d", "out"])
            .args(flags)
            .args(sources.iter().map(|(path, _)| path))
            .output()
            .unwrap();
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{text}");
        let mut explained = false;
        let mut lines = Vec::new();
        for line in text.lines() {
            explained = line.starts_with("  where ") || explained && line.starts_with("    ");
            if !explained {
                lines.push(line);
            }
        }
        lines.join("\n")
    };
    let reference = run(jdk("javac"));
    assert_eq!(run(ravac()), reference, "{name} {flags:?}");
    reference
}

#[test]
fn plain_deprecation_warnings_print_classes_like_javac() {
    let sources = [
        (
            "U.java",
            r#"@Deprecated public class U {
    @Deprecated public int uf;
    @Deprecated public void um(U u) {}
}"#,
        ),
        (
            "Use.java",
            r#"import p.Lib;
public class Use {
    void members(Lib l, q.Lib ql, U u) throws Throwable {
        int x = Lib.F;
        new Lib();
        new Lib(null, null);
        l.m();
        l.gen(null, null);
        l.ret(null);
        l.two(null, null);
        l.list(null, null, null);
        l.entry(null);
        l.self(null);
        l.takes(null, null, null);
        l.gone();
        Object e = Lib.E.A;
        ql.m(null);
        new q.Lib(l);
        u.um(null);
        x = u.uf;
        Thread.currentThread().stop();
        new java.util.Date(1, 2, 3);
        Runtime.getRuntime().runFinalization();
    }
    void nested(Lib l, Lib.Nested n, Lib.Inner i, Lib.Inner.Deep d, q.Lib.Date qd, Lib.I li) {
        new Lib.Built();
        n.nm();
        int x = Lib.Nested.NF;
        l.new Made(null);
        i.im();
        x = i.inf;
        d.dm();
        new q.Lib.Date(null);
        qd.dm(null);
        new V.N(null);
        li.im();
        Object o = new Lib.Gone();
    }
    Object types(Object o) {
        if (o instanceof java.security.AccessController) return (sun.misc.Unsafe) o;
        return null;
    }
}
class Over extends Lib {
    Over() { super(null, null); }
    public void m() {}
    public void gone() {}
}
class OverI implements Lib.I { public void im() {} }"#,
        ),
        (
            "V.java",
            r#"public class V {
    U field;
    public static class N { @Deprecated public N(U u) {} }
}"#,
        ),
        (
            "p/Lib.java",
            r#"package p;
import java.util.*;
public class Lib {
    @Deprecated public static int F;
    @Deprecated public Lib() {}
    @Deprecated public Lib(List<String> l, int[] a, String... s) {}
    @Deprecated public void m() {}
    @Deprecated public void gen(Map<String, ? extends List<Integer>> m, int[][] a, Object... o) {}
    @Deprecated public java.util.Date ret(java.sql.Date d) { return null; }
    @Deprecated public void two(java.util.Date a, java.sql.Date b) {}
    @Deprecated public void list(List a, java.awt.List b, List<java.awt.List> c) {}
    @Deprecated public void entry(Map.Entry<String, String> e) {}
    @Deprecated public void self(q.Lib other) {}
    @Deprecated public void takes(Inner i, Nested n, Inner.Deep d) {}
    @Deprecated(forRemoval = true) public void gone() {}
    @Deprecated public static class Nested {
        @Deprecated public static int NF;
        @Deprecated public void nm() {}
    }
    public static class Built { @Deprecated public Built() {} }
    public class Made { @Deprecated public Made(Map.Entry<String, Made> e) {} }
    @Deprecated public class Inner {
        @Deprecated public int inf;
        @Deprecated public void im() {}
        public class Deep {
            @Deprecated public Deep() {}
            @Deprecated public void dm() {}
        }
    }
    @Deprecated(forRemoval = true) public static class Gone {}
    @Deprecated public interface I { @Deprecated void im(); }
    public enum E { @Deprecated A, B }
}"#,
        ),
        (
            "q/Lib.java",
            r#"package q;
public class Lib {
    public Lib() {}
    @Deprecated public Lib(p.Lib l) {}
    @Deprecated public void m(p.Lib l) {}
    public static class Date {
        @Deprecated public Date(java.util.Date d) {}
        @Deprecated public void dm(java.util.Date d) {}
    }
}"#,
        ),
    ];
    let all = compare_plain(
        "plain_deprecation",
        &sources,
        &["--release", "21", "-Xlint:deprecation"],
    );
    for expected in [
        "[removal] stop() in Thread has",
        "[deprecation] Date(int,int,int) in Date has",
        "[deprecation] two(java.util.Date,java.sql.Date) in Lib has",
        "[deprecation] self(q.Lib) in p.Lib has",
        "[deprecation] Lib.Made(Entry<String,Lib.Made>) in Lib.Made has",
        "[deprecation] Nested in Lib has",
        "[deprecation] U in unnamed package has",
        "[removal] AccessController in java.security has",
        "warning: Unsafe is internal proprietary API",
    ] {
        assert!(all.contains(expected), "{expected}\n{all}");
    }
    let default = compare_plain("plain_removal", &sources, &["--release", "21"]);
    assert!(default.contains("[removal] gone() in Lib has"), "{default}");
    assert!(default.contains("Note: Some input files use or override a deprecated API."));
    assert!(!default.contains("[deprecation]"), "{default}");

    let generic = compare_plain(
        "plain_deprecation_generic",
        &[
            (
                "p/G.java",
                r#"package p;
import java.util.*;
public class G<T> {
    @Deprecated public G(T t) {}
    @Deprecated public <X> G(T t, X x) {}
    @Deprecated public void gm(T t) {}
    @Deprecated public <S extends Comparable<S>> S tv(S s, List<? super S> l, T t) { return s; }
    @Deprecated public static <A, B extends List<A>> void st(A a, B b) {}
    @Deprecated public static <D extends java.sql.Date> void bound(D d, java.util.Date other) {}
    @Deprecated public static <Date> void named(Date d, java.util.Date other) {}
}"#,
            ),
            (
                "q/Use.java",
                r#"package q;
import p.G;
class Use {
    void m(G<String> g) {
        new G<String>("");
        new G<>("");
        new G<>("", 1);
        new G<String>("", 1);
        g.gm("");
        g.tv("", null, null);
        G.st(null, null);
        G.bound(null, null);
        G.named(null, null);
    }
}"#,
            ),
        ],
        &["--release", "21", "-Xlint:deprecation"],
    );
    assert!(generic.contains("<D>bound(D,java.util.Date) in G has"), "{generic}");
}

#[test]
fn plain_lint_warnings_print_classes_like_javac() {
    let old = common::javac_major() < 22;
    let cases: &[(&str, &[&str], bool, &[(&str, &str)])] = &[
        (
            "static",
            &["-Xlint:static"],
            true,
            &[
                (
                    "p/S.java",
                    r#"package p;
public class S {
    public static int sf;
    public static void sm() {}
    public static class N { public static int nf; public static void nm() {} }
    public class In { public static final int IF = 1; }
}"#,
                ),
                (
                    "p/T.java",
                    r#"package p;
class T {
    void m(S s, S.N n, S.In in) {
        int a = s.sf;
        s.sm();
        a = n.nf;
        n.nm();
        a = in.IF;
    }
}"#,
                ),
            ],
        ),
        (
            "try",
            &["-Xlint:try"],
            true,
            &[
                (
                    "p/T.java",
                    r#"package p;
class T {
    static class R implements AutoCloseable { public void close() throws InterruptedException {} }
    class In implements AutoCloseable { public void close() throws InterruptedException {} }
    void m() throws Exception {
        try (R r = new R()) { r.hashCode(); }
        try (In in = new In()) { in.hashCode(); }
    }
}"#,
                ),
            ],
        ),
        (
            "cast",
            &["-Xlint:cast"],
            true,
            &[
                (
                    "p/T.java",
                    r#"package p;
import java.util.*;
class T {
    class In {}
    void m(String s, Map.Entry<String, String> e, In in, Map<java.util.Date, java.sql.Date> dates) {
        Object o = (String) s;
        o = (Map.Entry<String, String>) e;
        o = (In) in;
        o = (Map<java.util.Date, java.sql.Date>) dates;
    }
}"#,
                ),
            ],
        ),
        (
            "rawtypes",
            &["-Xlint:rawtypes"],
            true,
            &[
                (
                    "p/A.java",
                    r#"package p;
import java.util.*;
public class A {
    public class Inner<X> { public class Deep<Y> {} }
    static class Outer<T> { class Member {} }
    void m(List l, Map.Entry e, Inner i, Inner.Deep d, Outer.Member m) {}
}"#,
                ),
            ],
        ),
        (
            "unchecked",
            &["-Xlint:unchecked"],
            true,
            &[
                (
                    "p/A.java",
                    r#"package p;
import java.util.*;
public class A {
    public static class Date {}
    public class Inner<X> {}
    static class G<T> {
        static class Date {}
        G(List<String> l) {}
        void raw(java.util.Date d, Date d2) {}
    }
    static void heap(Map.Entry<String, java.util.Date>... l) {}
    static void same(List<java.sql.Date> l, Map.Entry<String, java.util.Date> e) {}
    static void plain(List<String> l) {}
    @SuppressWarnings("rawtypes")
    void m(Map rm, List rl, Inner ri, Map.Entry re, G g) {
        Map<java.util.Date, java.sql.Date> m = rm;
        Map<java.util.Date, Date> m2 = rm;
        List<Map.Entry<String, Date>> l = rl;
        Inner<String> is = ri;
        m = (Map<java.util.Date, java.sql.Date>) (Object) rm;
        same(rl, re);
        plain(rl);
        new G<String>(rl);
        g.raw(null, null);
        heap(re, re);
    }
}"#,
                ),
                (
                    "p/Ovr.java",
                    r#"package p;
import java.util.*;
class Ovr {
    static class Base { List<String> m() { return null; } Map.Entry<String, String> e() { return null; } }
    @SuppressWarnings("rawtypes")
    static class Derived extends Base { List m() { return null; } Map.Entry e() { return null; } }
    interface Source<T extends java.io.IOException> { void read() throws T; }
    static abstract class Reader<T extends java.io.IOException> implements Source<T> {
        public void read() throws java.io.IOException {}
    }
}"#,
                ),
            ],
        ),
        (
            "overrides",
            &["-Xlint:overrides"],
            true,
            &[
                (
                    "p/Eq.java",
                    r#"package p;
public class Eq {
    static class Nested { public boolean equals(Object o) { return true; } }
    class Inner { public boolean equals(Object o) { return true; } }
    void m() {
        class Local { public boolean equals(Object o) { return true; } }
        Object o = new Object() { public boolean equals(Object o) { return true; } };
    }
}"#,
                ),
            ],
        ),
        (
            "overloads",
            &["-Xlint:overloads"],
            true,
            &[
                (
                    "p/Ov.java",
                    r#"package p;
import java.util.*;
public class Ov {
    static class Date {}
    interface F1 { void a(Date s); }
    interface F2 { void b(java.util.Date s); }
    void ov(F1 f, Map.Entry<String, Date> e) {}
    void ov(F2 f, Map.Entry<String, Date> e) {}
    class In { void in(F1 f, java.util.Date d) {} void in(F2 f, java.util.Date d) {} }
}"#,
                ),
            ],
        ),
        (
            "serial",
            &["-Xlint:serial"],
            true,
            &[
                (
                    "p/Ser.java",
                    r#"package p;
import java.io.*;
import java.util.*;
public class Ser implements Serializable {
    static class NoArg { private NoArg() {} NoArg(int i) {} }
    static class Sub extends NoArg implements Serializable {
        private static final long serialVersionUID = 1;
        Sub() { super(1); }
    }
    static class Date {}
    static class ObjectInputStream {}
    static class N implements Serializable {
        static final long serialVersionUID = 1;
        Date[] dates;
        Map.Entry<String, String>[] entries;
        private int writeObject(ObjectOutputStream o) { return 0; }
        private void readObject(ObjectInputStream i) {}
        private Map.Entry<String, String> readResolve() throws java.util.concurrent.TimeoutException { return null; }
        private Date writeReplace() throws Exception { return null; }
    }
    class In implements Serializable { long serialVersionUID = 2; }
    void local() { class Loc implements Serializable { static final int serialVersionUID = 2; } }
}"#,
                ),
            ],
        ),
        (
            "varargs",
            &["-Xlint:varargs"],
            true,
            &[
                (
                    "p/V.java",
                    r#"package p;
import java.io.*;
import java.util.*;
public class V {
    static class Date {}
    static void objects(Object... o) {}
    static void dates(Date... o) {}
    @SafeVarargs static void strings(String... s) {}
    @SafeVarargs static void entries(Map.Entry<?, ?>... s) {}
    @SafeVarargs static void nested(Date... s) {}
    void m(boolean b) {
        objects(null);
        dates(null);
        try {
            if (b) throw new FileNotFoundException(); else throw new EOFException();
        } catch (FileNotFoundException | EOFException e) {
        } catch (IOException e) {
        }
    }
}"#,
                ),
            ],
        ),
        (
            "auxiliary",
            &["-Xlint:auxiliaryclass"],
            old,
            &[
                (
                    "p/A.java",
                    r#"package p;
public class A {}
class Aux { static class Nested {} }"#,
                ),
                (
                    "q/B.java",
                    r#"package q;
class Aux {}"#,
                ),
                (
                    "p/C.java",
                    r#"package p;
class C { Aux a; Aux.Nested n; }"#,
                ),
            ],
        ),
        (
            "access",
            &["-Xlint:serial", "-XDwarnOnAccessToMembers"],
            old,
            &[
                (
                    "SA.java",
                    r#"import java.io.Serializable;
import java.util.*;
public class SA implements Serializable {
    private static final long serialVersionUID = 1;
    static class P {
        static int pf;
        P(Map.Entry<String, String> s) {}
        static void sm(Map.Entry<String, String> e, java.util.Date d, java.sql.Date s) {}
        class Q {
            Q(Map.Entry<String, String> s) {}
            void qm(List<String> l, Map.Entry<String, String> e) {}
        }
    }
    public void m() {
        P.sm(null, null, null);
        P p = new P(null);
        int x = P.pf;
        P.Q q = p.new Q(null);
        q.qm(null, null);
    }
}"#,
                ),
            ],
        ),
        (
            "restricted",
            &["-Xlint:restricted"],
            !old,
            &[
                (
                    "R.java",
                    r#"import java.lang.foreign.*;
public class R {
    void m(ModuleLayer.Controller c, Module mod, Linker l, SymbolLookup s) throws Throwable {
        System.load("x");
        Runtime.getRuntime().load("z");
        c.enableNativeAccess(mod);
        l.downcallHandle(null, null);
        SymbolLookup.libraryLookup("a", null);
        MemorySegment ms = null; ms.reinterpret(10);
        AddressLayout al = null; al.withTargetLayout(null);
    }
}"#,
                ),
            ],
        ),
    ];
    for (name, flags, enabled, sources) in cases {
        if *enabled {
            let diagnostics = compare_plain(&format!("plain_{name}"), sources, flags);
            assert!(diagnostics.contains("warning: "), "{name}\n{diagnostics}");
        }
    }
}

#[test]
fn plain_warnings_tell_symbols_of_one_name_apart() {
    let listeners = compare_plain(
        "plain_listeners",
        &[
            (
                "T.java",
                r#"class Foo { interface Listener { @Deprecated void on(); } }
class Bar { interface Listener { @Deprecated void on(); } }
class Adapter { public void on() {} }"#,
            ),
            (
                "C.java",
                r#"class C extends Adapter implements Foo.Listener, Bar.Listener { }"#,
            ),
        ],
        &["-Xlint:deprecation"],
    );
    assert!(listeners.contains("\n2 warnings"), "{listeners}");

    let interfaces = [
        (
            "p/I.java",
            r#"package p;
public interface I { @Deprecated void on(); java.util.List<String> g(); void v(String... s); }"#,
        ),
        (
            "q/I.java",
            r#"package q;
public interface I { @Deprecated void on(); java.util.List<String> g(); void v(String... s); }"#,
        ),
        (
            "Base.java",
            r#"public class Base {
    public void on() {}
    @SuppressWarnings("rawtypes") public java.util.List g() { return null; }
    public void v(String[] s) {}
}"#,
        ),
        (
            "C.java",
            r#"class C extends Base implements p.I, q.I {}"#,
        ),
        (
            "S.java",
            r#"class S {
    @SuppressWarnings("rawtypes")
    Object anonymous() {
        return new p.I() {
            public void on() {}
            public java.util.List g() { return null; }
            public void v(String[] s) {}
        };
    }
}"#,
        ),
    ];
    let mut flags = vec!["-Xlint:deprecation", "-Xlint:unchecked"];
    if common::javac_major() < 22 {
        flags.push("-Xlint:overrides");
    }
    for flag in flags {
        let diagnostics = compare_plain("plain_interfaces", &interfaces, &[flag]);
        assert!(diagnostics.contains("\n3 warnings"), "{flag}\n{diagnostics}");
        assert!(diagnostics.contains(" in <anonymous S$1>") || flag.ends_with("deprecation"));
    }

    let inner = compare_plain(
        "plain_inner_symbols",
        &[
            (
                "p/A.java",
                r#"package p;
public class A {
    public class Inner {
        @Deprecated public Inner(q.B.Inner x) {}
        @Deprecated public void m(q.B.Inner o, Inner i) {}
        @Deprecated public void n(q.A x) {}
        @Deprecated public int field;
    }
    public static class Nested { public class Deep { @Deprecated public void z(q.A.Nested s) {} } }
    @Deprecated public void t(Inner a, q.B.Inner b) {}
    @Deprecated public void u(q.B b, q.B.Inner i) {}
}"#,
            ),
            (
                "q/A.java",
                r#"package q;
public class A { public static class Nested {} }"#,
            ),
            (
                "q/B.java",
                r#"package q;
public class B { public class Inner {} }"#,
            ),
            (
                "r/Use.java",
                r#"package r;
class Use {
    void f(p.A a, p.A.Inner i, p.A.Nested.Deep d) {
        a.new Inner(null);
        i.m(null, null);
        i.n(null);
        i.field = 1;
        d.z(null);
        a.t(null, null);
        a.u(null, null);
    }
}"#,
            ),
        ],
        &["-Xlint:deprecation"],
    );
    for expected in [
        "p.A.Inner(B.Inner) in p.A.Inner has",
        "m(B.Inner,A.Inner) in p.A.Inner has",
        "n(A) in A.Inner has",
        "z(Nested) in Nested.Deep has",
    ] {
        assert!(inner.contains(expected), "{expected}\n{inner}");
    }
}

#[test]
fn plain_warnings_follow_the_formatter_options() {
    let source = [(
        "A.java",
        r#"class A {
    sun.misc.Unsafe u;
    void f() { new java.util.Date(1, 2, 3); Object o = (String) ""; System.load("x"); }
    void g(java.util.function.IntConsumer c) {}
    void g(java.util.function.Consumer<String> c) {}
}"#,
    )];
    let simple = "Date(int,int,int) in Date";
    for (option, date) in [
        ("--diags=formatterOptions=-simpleNames", "java.util.Date(int,int,int) in java.util.Date"),
        ("-XDdiags.formatterOptions=-simpleNames", "java.util.Date(int,int,int) in java.util.Date"),
        ("--diags=formatterOptions=simpleNames", simple),
        ("--diags=formatterOptions=-where", simple),
        ("--diags=formatterOptions=where,-disambiguateTvars", simple),
        ("--diags=formatterOptions=source,unknown", simple),
        ("--diags=formatterOptions=", simple),
        ("-XDdiags.formatterOptions=-where", simple),
        ("-XDdiags.formatterOptions=source", simple),
        ("-XDdiags.formatterOptions=unknown;-simpleNames", simple),
        ("-XDdiags.formatterOptions=", simple),
    ] {
        let flags = ["-Xlint:all", option];
        let diagnostics = compare_plain("plain_formatter_options", &source, &flags);
        assert!(diagnostics.contains(&format!("] {date} has")), "{option}\n{diagnostics}");
    }
}

#[test]
fn raw_warning_limit_preserves_member_of_generic_owner_across_files() {
    compare_diagnostics(
        "raw-member-limit",
        &[
            ("Use.java", "class Use { Plain p; Outer.Inner i; Outer o; }"),
            ("Outer.java", "class Plain {} class Outer<T> { class Inner {} }"),
        ],
        &["-Xlint:rawtypes", "-Xmaxwarns", "1", "-Werror"],
    );
}

#[test]
fn unresolved_calls_keep_argument_warnings_and_summary_notes() {
    for flags in [&[][..], &["-Xlint:unchecked,deprecation"]] {
        compare_diagnostics(
            "unresolved-bad-argument",
            &[("Bad.java", r#"import java.util.List;
class Bad {
    List raw;
    void test() {
        absent((List<String>) raw);
    }
}"#)],
            flags,
        );
        compare_diagnostics(
            "unresolved-old-argument",
            &[("Old.java", r#"class Old {
    <T extends Missing> T create(Class<T> type) throws Exception {
        T instance = (Missing) type.newInstance();
        return instance;
    }
}"#)],
            flags,
        );
    }
}

#[test]
fn flow_warnings_follow_javacs_flow_analysis() {
    for source in [
        (
            "V6.java",
            r#"class V6 {
    int a() { }
    void m(int i) { switch (i) { case 1: i++; case 2: i++; } }
}"#,
        ),
        (
            "W1.java",
            r#"class W1 { void m(int i) { int x = "a"; switch (i) { case 1: i++; case 2: i++; } try { }
    finally { return; } } }
class W1b { void m(int i) { switch (i) { case 1: i++; case 2: i++; } } }"#,
        ),
        (
            "W2.java",
            r#"class W2 { void m(int i) { switch (i) { case 1: i++; case 2: i++; } } }
class W2b { void m(int i) { int x = "a"; switch (i) { case 1: i++; case 2: i++; } } }"#,
        ),
        (
            "W3.java",
            r#"class W3 { int k; void m(int i) { switch (i) { case 1: i++; case 2: i++; }
    while (true) {} } void n(int i) { while (true) {} int j; } void q(int i) { int u;
    u++; switch (i) { case 1: i++; case 2: i++; } } }"#,
        ),
        (
            "W4.java",
            r#"class W4 { void m(int i) throws Exception { try (AutoCloseable c = null) { } int k; k++;
    switch (i) { case 1: i++; case 2: i++; } throw new Exception(); } int p() { }
    void z(int i) { switch (i) { case 1: i++; case 2: i++; }
    try (java.io.StringReader r = null) { } } }"#,
        ),
        (
            "W5.java",
            r#"import java.util.*; class W5 { List<String> a = new ArrayList(); void m() {
    List<String> l = new ArrayList(); List<String>[] k = new List[1];
    k = new ArrayList[2]; List<String> z = (List) l; f(new List[3]); f((List[]) null); }
    void f(List<String>[] x) {} List<String>[] g() { return new List[1]; } }"#,
        ),
    ] {
        compare_diagnostics("flow-warning-order", &[source], &["-Xlint:all,-options"]);
        let w = Workspace::new("plain-flow-warning-order");
        std::fs::write(w.0.join(source.0), source.1).unwrap();
        let plain = |mut command: std::process::Command| {
            let output = command
                .current_dir(&w.0)
                .args(["-Xlint:fallthrough,finally,try", "-d", "out", source.0])
                .output()
                .unwrap();
            (output.status.code(), String::from_utf8(output.stderr).unwrap())
        };
        assert_eq!(plain(ravac()), plain(jdk("javac")));
    }
}

#[test]
fn plain_unchecked_warnings_explain_type_variables() {
    for (lint, source) in [
        ("-Xlint:rawtypes", r#"import java.util.*;
class R<T extends Comparable<T>> {
    class In<U> {}
    R r; List l; Map.Entry e; R.In i;
    <T> void f(R x) { class T<T> {} T t; }
}"#),
        ("-Xlint:unchecked", r#"import java.util.*;
class R<T> {
    <Q> Q m(R<Q> r) { return null; }
    <T extends Number> void own(T t) {}
    <Z extends List<T>> R(Z z, T... t) {}
    static class In<X> { <Z extends List<X>> In(Z z, X x) {} }
    static void s(R r, List l, Map m) {
        r.m(r); r.own(1); l.add(1); m.put(1, 2); l.toArray(l.toArray());
        new R(null, 2); new In(null, 1);
    }
}"#),
        ("-Xlint:unchecked,cast,overrides,deprecation,overloads", r#"import java.util.*;
import java.util.function.*;
class R<T> {
    List<T> lt;
    <Q> void casts(Object o, T... t) { T x = (T) o; List<Q> l = (List<Q>) o; T y = (T) x; lt = (List) l; }
    static <W> List<W> va(W... w) { return null; }
    void calls(T t, List<T> u) { va(t); va(u, u); va((Object) u); R.class.newInstance(); }
    <Z extends T> void captures(List<? extends T> l, Object o) { List<? super T> s = (List<? super T>) o; List<T> z = (List<T>) l; }
    void arity(List<T>... v) {}
}
class M<T> extends R<T> { void arity(List<T>[] v) {} void calls(T t, List u) {} }
abstract class N<T> implements Iterable<T> {
    public Iterator iterator() { return null; }
    void over(Function<T,T> f) {} void over(Predicate<T> f) {}
}
interface I { List<String> a(); <S> List<S> c(Class<S> s); }
class G<M> implements I { public List<String> a() { return null; } public <S> List<S> c(Class<S> s) { return null; } }
class H extends G {}"#),
    ] {
        let w = Workspace::new("plain-rawtypes");
        std::fs::write(w.0.join("R.java"), source).unwrap();
        let run = |mut compiler: std::process::Command| {
            let out = compiler.current_dir(&w.0).args([lint, "R.java"]).output().unwrap();
            String::from_utf8(out.stderr).unwrap()
        };
        assert_eq!(run(jdk("javac")), run(ravac()));
    }
}

#[test]
fn classes_without_a_constructor_are_reported_in_exported_packages() {
    let shown = compare_plain("missing-ctor", &[
        ("module-info.java", "module m { exports p; exports r to java.xml; }"),
        ("p/A.java", r#"package p;
public class A {
    public static class Nested {}
    protected class Inner {}
    static class Hidden { public static class Deep {} }
    public static class Explicit { public Explicit() {} }
    @SuppressWarnings("missing-explicit-ctor") public static class Quiet {}
    public interface I { class InInterface {} }
    public enum E { X }
    public record R() {}
    Object o = new Object() {};
}
class B {}"#),
        ("q/C.java", "package q; public class C {}"),
        ("r/D.java", "package r; public class D {}"),
    ], &["-Xlint:missing-explicit-ctor"]);
    assert_eq!(shown.matches("[missing-explicit-ctor]").count(), 4, "{shown}");
}

#[test]
fn unchecked_warnings_follow_the_expression_that_causes_them() {
    compare_diagnostics("unchecked-order", &[("R.java", r#"import java.util.*;
class R {
    List<String>[] a = new List[]{ new ArrayList() };
    void m(List r) {
        List<String>[] b = new List[]{ r }, c = new List[3];
        foo(new List[]{ r });
        r.add(new ArrayList(r));
        for (List<String> z : new List[]{ r }) {}
    }
    void foo(List<String>[] l) {}
    List<String>[] ret(List r) { return new List[]{ r }; }
}"#)], &["-Xlint:all"]);
}

#[test]
fn overriding_a_deprecated_method_is_reported_once_per_inheriting_class() {
    let source = ("F.java", r#"
interface F<T> {
    @Deprecated(forRemoval=true) F<T> cos();
    @Deprecated(forRemoval=true) default F<T> sin() { return null; }
    @Deprecated void old();
}
abstract class AF<T> implements F<T> {
    @Override @Deprecated public final F<T> cos() { return null; }
    public F<T> sin() { return null; }
    public void old() {}
}
interface Q<T> extends F<T> {}
class A1 extends AF<String> implements Q<String> {}
class A2 extends AF<String> implements F<String> {}
abstract class A3<T> extends AF<T> implements F<T> {}
interface N { @Deprecated(forRemoval=true) void cos(); @Deprecated void old(); }
class NX { public void cos() {} public void old() {} }
class NY extends NX implements N {}
class NZ extends NX implements N { public void old() {} }
"#);
    for flags in [&[][..], &["-Xlint:all"]] {
        compare_diagnostics("deprecated-override", &[source], flags);
    }
}

#[test]
fn deprecated_constants_in_annotations_are_reported_once_known() {
    let e = ("p/E.java", "package p; public enum E { @Deprecated(forRemoval=true) OLD, @Deprecated DEP, NEW }");
    let s = ("p/S.java", "package p; public @interface S { E[] value() default {}; }");
    let a = ("A.java", r#"import static p.E.OLD; import p.*;
class A { @S(OLD) void m() {} @S({E.NEW, E.DEP}) int f; }
class B { @S(OLD) void m() {} @S(E.DEP) int f; }
@S(OLD) class C { @S(OLD) void m() {} }"#);
    let g = ("G.java", "import p.*; class G { @S(E.OLD) void m() {} class I { @S(E.OLD) int g; } }");
    for sources in [[a, e, s], [e, s, a], [g, e, s], [e, g, s]] {
        compare_diagnostics("deprecated-annotation-constant", &sources, &["-Xlint:all"]);
    }
}

#[test]
fn override_warnings_precede_those_of_the_declaration() {
    compare_diagnostics("override-order", &[("C.java", r#"import java.util.*;
interface C0 { List<String> m(); @Deprecated List<String> n(); }
class C1 implements C0 { public List m() { return null; } @Override public List n() { return null; } }
class C2 { List<String> m(Date d) { d.getYear(); return new ArrayList(); } }
class C3 extends C2 { List m(Date d) { return null; } }
class G<M> implements C0 { public List<String> m() { return null; } public List<String> n() { return null; } }
class H extends G {}"#)], &["-Xlint:all"]);
}

#[test]
fn switch_expressions_do_not_warn_about_falling_through() {
    compare_diagnostics("switch-expression-fallthrough", &[("S.java", r#"class S {
    int f(int i) {
        return switch (i) {
            case 1: if (i > 2) yield 3;
            default: i++; switch (i) { case 2: i++; case 3: } yield 1;
        };
    }
}"#)], &["-Xlint:fallthrough"]);
}

#[test]
fn deprecated_constants_in_labels_and_concatenations_are_reported() {
    compare_diagnostics("deprecated-constant-use", &[("CC.java", r#"class CD { static final @Deprecated String K = "k"; static final @Deprecated int I = 1; }
class CC { void f(String s, int i) { String t = CD.K + "a"; if (CD.I == 1) {} int q = CD.I + 2;
  switch (s) { case CD.K: case CD.K + "u": }
  switch (i) { case CD.I: case CD.I + 1: }
  int r = switch (s) { case CD.K -> 1; default -> 2; };
} }"#)], &["-Xlint:deprecation"]);
}

#[test]
fn unsafe_varargs_uses_against_type_variables_are_reported() {
    compare_diagnostics("unsafe-varargs-variables", &[("VA.java", r#"import java.util.*;
class VA<E> {
    void inst(E... e) {}
    static <A> void st(A... a) {}
    static <Q> void arr(Q[] a) {}
    static <Q> void one(Q a) {}
    @SafeVarargs final void a(E... v) {
        Arrays.asList(v); st(v); inst(v); one(v); arr(v); Objects.requireNonNull(v);
        Arrays.asList(1, v); List.of(v); a(v);
    }
    @SafeVarargs static <T extends List<String>> T[] b(T... v) { b(v); return v; }
}
class VB<E> extends VA<List<E>> { @SafeVarargs final void q(List<E>... v) { inst(v); a(v); } }"#)], &["-Xlint:varargs"]);
}
