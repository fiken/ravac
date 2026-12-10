mod common;

use common::*;

#[test]
fn uninferable_var_locals_match_javac() {
    let src = r#"import java.util.function.*;
        class Main {
            int m(int t) { return t; }
            void use(String s) {}
            void t(boolean c) {
                var a;
                var b = null;
                var f = () -> {};
                var r = String::length;
                var k = { 1, 2 };
                var v = use("x");
                var x = c ? x : x;
                var d = d = 1;
                a.length(); b.foo(); f.run(); r.apply("s"); k.length(); v.x(); x.y(); d.z();
                int i = m(a); use(b);
                Function<Integer, Integer> a2 = a -> a;
                var y = (Function<Integer, Integer>) (Integer y) -> y;
                var g = new Object() { int g = 42; int h() { return g; } };
                var b2 = a;
                var b3 = c ? a.foo() : null;
                var s = s.toString();
                Runnable run = () -> a.length();
            }
        }
    "#;
    compare_diagnostics("lvti-errors", &[("Main.java", src)], &[]);
}

#[test]
fn restricted_type_names_match_javac() {
    let src = r#"import java.util.*;
        class Main<var, yield> {
            class record {}
            interface permits {}
            var f;
            List<? extends var> l;
            var[] m(Object o) {
                var a = 1, b = 2;
                var c[] = null;
                var[] d = null;
                for (var i = 0, j = 1; ;) {}
                Object q = (var) o;
                if (o instanceof var v) {}
                try { } catch (var e) { }
                return null;
            }
        }
    "#;
    compare_diagnostics("restricted-types", &[("Main.java", src)], &[]);
}

#[test]
fn var_type_before_java_10_warns_at_local_names() {
    let src = r#"class Main<var extends AutoCloseable> {
            var field;
            void m(var r) throws Exception {
                final var x = r;
                var y[] = null;
                try (var z = r) {}
            }
        }
    "#;
    compare_diagnostics("var-before-10", &[("Main.java", src)], &["--release", "9"]);
}

#[test]
fn restricted_class_qualifiers_from_older_releases() {
    let binaries = Workspace::new("restricted-qualifier-binaries");
    std::fs::write(
        binaries.0.join("var.java"),
        "package p; public class var { public static int v; public static class yield { public static int v; } }",
    ).unwrap();
    std::fs::write(
        binaries.0.join("Ok.java"),
        "package other.var; public class Ok { public static int v; }",
    )
    .unwrap();
    let classes = binaries.0.join("classes");
    std::fs::create_dir(&classes).unwrap();
    success(jdk("javac").current_dir(&binaries.0).args([
        "--release",
        "8",
        "-d",
        "classes",
        "var.java",
        "Ok.java",
    ]));
    let source = r#"import p.*;
        class Main {
            int m() {
                int a = var.v;
                int b = p.var.yield.v;
                int c = other.var.Ok.v;
                Object var = "";
                return var.hashCode() + a + b + c;
            }
        }"#;
    for release in ["8", "10", "21"] {
        compare_diagnostics(
            "restricted-qualifiers",
            &[("Main.java", source)],
            &[
                "--release",
                release,
                "-Xlint:-options",
                "-cp",
                classes.to_str().unwrap(),
            ],
        );
    }
    compare_diagnostics(
        "restricted-local-recovery",
        &[(
            "Local.java",
            "import p.*; class Local { void m() { var<String> s = \"\"; s.missing(); int x = p.var.v; } }",
        )],
        &["-cp", classes.to_str().unwrap()],
    );
}

#[test]
fn mixed_lambda_parameters_match_javac() {
    let src = r#"import java.util.function.*;
        class Main {
            ToIntBiFunction<String, String> fine = (var a, var b) -> a.length() * b.length();
            LongBinaryOperator implicitThenVar = (lo, var hi) -> hi - lo;
            BinaryOperator<String[]> withDims = (var left[], var right) -> right;
            LongBinaryOperator explicitThenVar = (long lo, var hi) -> lo ^ hi;
            LongBinaryOperator varThenImplicit = (var lo, hi) -> lo * hi;
            LongBinaryOperator explicitThenImplicit = (long lo, hi) -> lo | hi;
        }
    "#;
    compare_diagnostics("lambda-var", &[("Main.java", src)], &[]);
}

#[test]
fn var_locals_run_like_javac() {
    compare_program(
        "lvti-run",
        r#"package demo;
        import java.util.function.*;
        public class Main {
            public static void main(String[] args) {
                var supplier = new Supplier<>() {
                    public Object get() { return "anonymous"; }
                };
                var list = new java.util.ArrayList<String>();
                list.add("a");
                for (var s : list) System.out.println(s);
                BinaryOperator<Integer> add = (var x, var y) -> x + y;
                System.out.println(supplier.get() + " " + add.apply(2, 3));
            }
        }
    "#,
    );
}

#[test]
fn nested_wildcard_projections_match_javac() {
    let workspace = Workspace::new("var-projections");
    let source = r#"class Main {
        static class Box<T> { }
        <T> Box<? super T> box(T value) { return null; }
        <T> Box<? super T> empty() { return null; }
        <T> Box<? super T> widen(Box<T> box) { return null; }
        <T> Box<? super Box<? extends T>> upper(Box<? super T> b) { return null; }
        <T> Box<? super Box<? super T>> lower(Box<? super T> b) { return null; }
        void test() {
            var a = upper(box(10));
            var b = lower(box(10));
            Box<? super Box<? extends Integer>> x = a;
            Box<? super Box<Object>> y = b;
            var c = widen(empty());
        }
    }"#;
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let mut tables = vec![];
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(compiler.current_dir(&workspace.0).args([
            "--release",
            "21",
            "-g",
            "-d",
            out,
            "Main.java",
        ]));
        let dump = javap(&workspace.0.join(out), "Main");
        let locals: Vec<_> = dump
            .split_once("void test();")
            .unwrap()
            .1
            .lines()
            .filter(|l| l.contains(" LMain$Box<"))
            .map(str::to_owned)
            .collect();
        assert_eq!(locals.len(), 5);
        tables.push(locals);
    }
    assert_eq!(tables[0], tables[1]);
}

#[test]
fn unconstrained_capture_keeps_its_identity() {
    let source = r#"class Main {
        static class Box<T> { }
        <T> Box<? super T> source() { return null; }
        <U> Box<U[]> array(Box<? super U> source) { return null; }
        void test() {
            var value = array(source());
            Box<Object[]> invalid = value;
        }
    }"#;
    let errors = compare_diagnostics("var-unconstrained-capture", &[("Main.java", source)], &[]);
    assert!(errors.contains("compiler.misc.inconvertible.types"));
}

#[test]
fn standalone_binary_calls_project_recursive_local_types() {
    let workspace = Workspace::new("var-binary-recursive-bounds");
    let library = r#"import java.util.*;
public class Api<S extends Enum<S>, U extends Enum<U>> {
    public Map<S, Integer> signals() { return Map.of(); }
    public static <S extends Enum<S>, U extends Enum<U>> Api<S, U> make() { return null; }
    public static <T extends Comparable<U>, U extends Comparable<T>> Map<T,U> mutual() { return null; }
    public static <T extends Comparable<T> & Runnable> Map<T,T> intersection() { return null; }
}"#;
    let source = r#"class Main {
    void test() {
        var info = Api.make();
        var signals = info.signals();
        var names = signals.keySet().stream().map(Enum::name).toList();
        var mutual = Api.mutual();
        var intersection = Api.intersection();
    }
}"#;
    std::fs::write(workspace.0.join("Api.java"), library).unwrap();
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    success(
        jdk("javac")
            .current_dir(&workspace.0)
            .args(["-d", "lib", "Api.java"]),
    );
    let mut tables = Vec::new();
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(compiler.current_dir(&workspace.0).args([
            "-g",
            "-cp",
            "lib",
            "-d",
            out,
            "Main.java",
        ]));
        let dump = javap(&workspace.0.join(out), "Main");
        let locals = dump
            .lines()
            .filter_map(|line| {
                let fields = line.split_whitespace().collect::<Vec<_>>();
                (fields.len() == 5
                    && matches!(
                        fields[3],
                        "info" | "signals" | "names" | "mutual" | "intersection"
                    ))
                .then(|| (fields[3].to_owned(), fields[4].to_owned()))
            })
            .collect::<Vec<_>>();
        assert!(
            locals
                .iter()
                .any(|(name, ty)| name == "info" && ty.contains("Ljava/lang/Enum<*>;"))
        );
        tables.push(locals);
    }
    assert_eq!(tables[0], tables[1]);
}

#[test]
fn var_of_capture_with_class_and_interface_bounds_erases_to_the_class() {
    let out = compare_program(
        "var-capture-glb-order",
        r#"package demo;
        public class Main {
            interface I { void act(); }
            static class C extends Main { public String toString() { return "C"; } }
            static class Z<T extends I> { T t; }
            static class Y<T extends Main> { T t; T get() { return t; } }
            static class W extends Y<C> implements I { { t = new C(); } public void act() {} }
            public static void main(String[] args) {
                Z<W> w = new Z<>();
                w.t = new W();
                Z<? extends Y<? extends C>> z = w;
                var v = z.t;
                C c = v.t;
                v.act();
                System.out.println("" + c + v.get());
            }
        }"#,
    );
    assert_eq!(out, b"CC\n");
}
