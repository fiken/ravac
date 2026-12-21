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
fn var_projects_captured_variables_to_their_bounds() {
    let src = r#"import java.util.*;
        import java.util.function.*;
        class Main {
            static class N<T extends Integer> implements Iterable<T> {
                T v;
                List<T> l() { return null; }
                T[] a() { return null; }
                List<List<T[]>> la() { return null; }
                List<? extends T> le() { return null; }
                List<? super T> ls() { return null; }
                N<T> self() { return this; }
                N<? extends T> some() { return this; }
                List<N<T>> ns() { return null; }
                Function<? super T, ? extends List<T>> f() { return null; }
                class In { T t; List<? super In> up() { return null; } }
                In in() { return null; }
                public Iterator<T> iterator() { return null; }
            }
            static class C<T extends Comparable<T>> {
                List<T> l() { return null; }
                List<C<? extends T>> ls() { return null; }
            }
            static class W<T extends List<? extends T>> { List<T> l() { return null; } T t; }
            static class P<A extends List<B>, B extends Map<A, ? super B>> { Map<A, B> m() { return null; } }
            static class D<A, B extends A, E extends B, F extends E> { List<F> l() { return null; } }
            static class L<T extends Number> { List<T> l() { return null; } L<? super T> up() { return null; } }
            static class K<T extends List<? extends Number>> { List<T> l() { return null; } }
            static class I<T extends Runnable & Supplier<?>> { List<T> l() { return null; } }
            static void m(N<?> n, N<? super Integer> s, N<? extends Comparable<Integer>> e, N<?>[] a,
                          C<?> c, C<? extends CharSequence> cs, W<?> w, P<?, ?> p,
                          D<? extends Number, ?, ?, ?> d, L<? super Integer> l, K<? extends Collection<Integer>> k,
                          I<? extends Supplier<?>> i) {
                Void bad;
                var v1 = n.v; bad = v1;
                var v2 = n.l(); bad = v2;
                var v3 = n.a(); bad = v3;
                var v4 = n.la(); bad = v4;
                var v5 = n.le(); bad = v5;
                var v6 = n.ls(); bad = v6;
                var v7 = n.self(); bad = v7;
                var v8 = n.some(); bad = v8;
                var v9 = n.ns(); bad = v9;
                var v10 = n.f(); bad = v10;
                var v11 = n.in(); bad = v11;
                var v12 = v11.t; bad = v12;
                var v13 = n.in().up(); bad = v13;
                var v14 = s.l(); bad = v14;
                var v15 = e.l(); bad = v15;
                var v16 = e; bad = v16;
                var v17 = a[0]; bad = v17;
                var v18 = c.l(); bad = v18;
                var v19 = c.ls(); bad = v19;
                var v20 = cs.l(); bad = v20;
                var v21 = w.l(); bad = v21;
                var v22 = w.t; bad = v22;
                var v23 = p.m(); bad = v23;
                var v24 = d.l(); bad = v24;
                var v25 = l.l(); bad = v25;
                var v26 = l.up(); bad = v26;
                var v27 = k.l(); bad = v27;
                var v28 = i.l(); bad = v28;
                var v29 = v27; v27 = v29;
                for (var x : n) bad = x;
                for (var x : s) bad = x;
                for (var x : e) bad = x;
                for (var x : n.ns()) bad = x;
                for (var x : n.a()) bad = x;
                for (var x : p.m().entrySet()) bad = x;
            }
        }
    "#;
    compare_diagnostics("var-captured-bounds", &[("Main.java", src)], &[]);
}

#[test]
fn projected_var_locals_keep_members_and_signatures() {
    let source = r#"import java.util.*;
        import java.util.function.*;
        class Main {
            static class N<T extends Integer> implements AutoCloseable {
                T v;
                N(T v) { this.v = v; }
                List<T> l() { return List.of(v); }
                Supplier<T> s() { return () -> v; }
                N<T> self() { return this; }
                public void close() { System.out.println("close"); }
            }
            static class C<T extends Comparable<T>> {
                T v;
                C(T v) { this.v = v; }
                List<C<T>> l() { return List.of(this); }
                C<T> c() { return this; }
            }
            record R<T extends Number>(T t, List<T> l) {}
            static <T> T id(T t) { return t; }
            static void test(N<?> n, C<? extends CharSequence> c, R<? extends Integer> r) {
                var l = n.l();
                var f = l.get(0);
                var s = id(n.s());
                var g = s.get();
                var self = n.self();
                var cl = c.l();
                var cc = c.c();
                var rl = r.l();
                System.out.println(l.get(0).intValue() + f.intValue() + g.intValue() + self.v.intValue());
                System.out.println(cl.get(0).v.length() + cc.v.length() + rl.get(0).intValue());
                for (var e : n.l()) System.out.println(e.intValue());
                for (var e : c.l()) System.out.println(e.v.length());
                try (var q = n.self()) { System.out.println(q.v.intValue()); }
                Optional.of(n).map((var x) -> x.l().get(0).intValue()).ifPresent(System.out::println);
                var o = new Object() { int get() { return l.get(0).intValue(); } };
                System.out.println(o.get());
            }
            public static void main(String[] args) {
                test(new N<>(3), new C<>("ab"), new R<>(4, List.of(5)));
            }
        }"#;
    let workspace = Workspace::new("var-projected-locals");
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let mut results = vec![];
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
        let test = dump.split_once("void test(").unwrap().1;
        let test = test.split_once("void main(").unwrap().0;
        let lines: Vec<_> = test
            .lines()
            // javac splits the range of the resource `q`.
            .filter(|l| l.contains("checkcast") || l.ends_with(">;") && !l.contains(" q "))
            .map(str::to_owned)
            .collect();
        assert!(lines.iter().any(|l| l.ends_with("l Ljava/util/List<+Ljava/lang/Integer;>;")));
        let output = success(jdk("java").current_dir(&workspace.0).args([
            "-Xverify:all",
            "-cp",
            out,
            "Main",
        ]));
        results.push((lines, output.stdout));
    }
    assert_eq!(results[1], results[0]);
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

#[test]
fn var_array_creations_take_no_target_for_their_elements() {
    let out = compare_program(
        "var-array-creation",
        r#"package demo;
        import java.util.function.*;
        public class Main {
            static int take(Runnable r) { r.run(); return 1; }
            static void show(int[][] v) { System.out.println("int[][] " + v[0][0]); }
            static void show(Object[] v) { System.out.println(v.getClass().getSimpleName() + " " + v.length); }
            static void show(Object v) { System.out.println("Object " + v); }
            public static void main(String[] args) throws Exception {
                var a = new int[][] {{1}};
                var b = new String[][] {{"a"}, {}};
                var c = new Object[] {new int[][] {{2}}, new String[][][] {{{"q"}}, {}}};
                var d = new Runnable[][] {{() -> System.out.println("lambda")}, {Main::hello}};
                var e = new Supplier[] {String::new, () -> "s"};
                var f = args.length > 0 ? null : new int[][] {{3}, {4}};
                var g = switch (args.length) {
                    case 1 -> new int[0][];
                    default -> { int[] q = new int[] {5}; yield new int[][] {q}; }
                };
                var h = new int[take(() -> System.out.println("dimension"))][];
                var i = new Runnable[] {() -> System.out.println("indexed")}[0];
                show(a); show(b); show(c); show(d); show(e); show(f); show(g); show(h.length);
                show((int[][]) c[0]);
                d[0][0].run(); d[1][0].run(); i.run();
                for (var row : new int[][] {{6}, {7}}) System.out.println(row[0]);
                for (var j = new int[][] {{8}}; j != null; j = null) show(j);
                try (var r = (AutoCloseable) () -> System.out.println("closed")) { show(a); }
            }
            static void hello() { System.out.println("hello"); }
        }"#,
    );
    assert!(out.starts_with(b"dimension\nint[][] 1\nString[][] 2\nObject[] 2\n"));
}

#[test]
fn var_initializers_needing_a_target_match_javac() {
    let src = r#"import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE) @interface TA { String[] value(); }
        @interface DA { int[] value() default {}; String s() default ""; }
        class Main {
            static int take(Runnable r) { return 0; }
            static void hello() {}
            void m(int k, boolean c, Object o) throws Exception {
                var a = {{1}, {2}};
                var b = (() -> {});
                var d = c ? new int[] {1} : () -> 1;
                var e = c ? () -> 1 : String::length;
                var f = "a" + (() -> 1);
                var g = new int[][] {{g}};
                var h = switch (k) { default -> { int[] q = {1}; yield q; } };
                var i = switch (k) { default -> { for (Runnable r = () -> {}; c; ) { } yield 1; } };
                var j = switch (k) { default -> { while (c) { Runnable r = () -> {}; } yield 1; } };
                var l = switch (k) { default -> { do { Runnable r = () -> {}; } while (c); yield 1; } };
                var n = switch (k) { default -> { try { } catch (RuntimeException x) { Runnable r = () -> {}; } yield 1; } };
                var p = switch (k) { default -> { try { } finally { Runnable r = () -> {}; } yield 1; } };
                var q = switch (k) { default -> { synchronized (this) { Runnable r = () -> {}; } yield 1; } };
                var s = switch (k) { default -> { for (int v : new int[0]) { Runnable r = () -> {}; } yield 1; } };
                var t = switch (k) { default -> { try (AutoCloseable r = () -> {}) { } yield 1; } };
                var u = switch (k) { default -> { class L { class M { Runnable r = () -> {}; } } yield 1; } };
                var v = switch (k) { default -> { @SuppressWarnings({"unused"}) int y = 1; yield y; } };
                var w = o instanceof @TA({"q"}) String;
                var w2 = o instanceof @TA({"q"}) String s2 ? s2 : "";
                var u2 = switch (k) { default -> { class L { @SuppressWarnings({"x"}) void f() { } } yield 1; } };
                var u3 = switch (k) { default -> { class L { static Runnable r = () -> {}; } yield 1; } };
                var m1 = switch (k) { default -> { class L { void f() { Runnable r = () -> {}; } int[] q = {1}; } yield 1; } };
                var m2 = switch (k) { default -> { class L { static Runnable r = () -> {}; int[] q = {1}; } yield 1; } };
                var m3 = switch (k) { default -> { class L { { Runnable r = () -> {}; } int[] q = {1}; } yield 1; } };
                var m4 = switch (k) { default -> { class L { class M { int[] q = {1}; } Runnable r = () -> {}; } yield 1; } };
                var m5 = switch (k) { default -> { class L { Runnable r = () -> {}; void f() { int[] q = {1}; } Runnable s = Main::hello; } yield 1; } };
                var m6 = switch (k) { default -> { try { } catch (@DA({1}) RuntimeException x) { } yield 1; } };
                for (var x = {1}; ; ) { break; }
                try (var y = () -> {}) { }
                try (var z = null) { }
                try (var h = () -> {}) { h = null; }
                try (var h = null) { h = null; }
                var ok1 = new Runnable[] { () -> {} };
                var ok2 = switch (k) { default -> { take(() -> {}); yield new int[][] {{1}}; } };
                var ok3 = (Object) switch (k) { default -> { Runnable r = () -> {}; yield r; } };
                var ok4 = new Object() { Runnable r = () -> {}; int[] q = {1}; };
                var ok5 = switch (k) { default -> { @SuppressWarnings("unused") int y = 1; yield y; } };
            }
        }
    "#;
    let out = compare_diagnostics("lvti-targets", &[("Main.java", src)], &[]);
    assert_eq!(out.matches("cant.infer.local.var.type").count(), 32);
    assert_eq!(out.matches("local.array.missing.target").count(), 11);
    // Only a `{...}` element value is an array initializer without a target.
    let src = r#"import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE) @interface TA { String[] value(); }
        @interface DA { int[] value() default {}; }
        class Main {
            void a(Object o) { var x = o instanceof @TA(new String[] {"q"}) String; }
            void b(int k) { var x = switch (k) { default -> { @DA(new int[] {1}) int y = 1; yield y; } }; }
            void c(int k) { var x = switch (k) { default -> { @DA(new Object()) int y = 1; yield y; } }; }
        }
    "#;
    let out = compare_diagnostics("lvti-annotation-new", &[("Main.java", src)], &[]);
    assert!(!out.contains("cant.infer.local.var.type"));
}

#[test]
fn values_derived_from_uninferable_var_locals_are_erroneous() {
    let src = r#"class Main {
            void m(boolean c, int k) throws Exception {
                var x = () -> {};
                var z = x;
                var a = z + 1; a.baz();
                var b = x + "s"; b.baz();
                var d = -x; d.baz();
                var e = !x; e.baz();
                var f = x == null; f.baz();
                var g = c ? x : 1; g.baz();
                var h = (x + 1) * 2 - k; h.baz();
                var i = 1 + (x != null ? 1 : 2); i.baz();
                var j = x instanceof Runnable; j.baz();
                var l = c ? 1L : x + 1; l.baz();
                var n = 1 + (c ? 1 : x); n.baz();
                var p = c ? 2 : c ? x : 3; p.baz();
                var r = c ? x + 1 : 2; r.baz();
                throw x;
            }
        }
    "#;
    let out = compare_diagnostics("lvti-derived", &[("Main.java", src)], &[]);
    assert_eq!(out.matches("compiler.err.").count(), 6);
}

#[test]
fn mutually_bounded_type_variables_compile_quickly() {
    const N: usize = 7;
    let list = |f: &dyn Fn(usize) -> String| (0..N).map(f).collect::<Vec<_>>().join(", ");
    let all = list(&|i| format!("T{i}"));
    let parameters = list(&|i| format!("T{i} extends N{i}<{all}>"));
    let interfaces: String = (0..N)
        .map(|i| {
            let next = (i + 1) % N;
            format!("interface N{i}<{parameters}> {{ T{i} me(); T{next} next(); List<T{next}> all(); }}\n")
        })
        .collect();
    let wild = list(&|_| "?".into());
    let components = list(&|i| format!("T{i} c{i}"));
    let bindings = list(&|i| format!("var b{i}"));
    let source = format!(
        "import java.util.*;
        class Main {{
            {interfaces}
            record G<{parameters}>({components}) {{}}
            static Object call(N0<{wild}> n) {{ return n.me(); }}
            static Object var(N0<{wild}> n) {{ var x = n.me(); return x.next(); }}
            static void loop(N0<{wild}> n) {{ for (N1<{wild}> t : n.all()) t.next(); }}
            static Object typed(G<{wild}> g) {{ return g instanceof G<{wild}>({bindings}) ? b0 : g; }}
            static Object raw(Object o) {{ return o instanceof G({bindings}) ? b0 : o; }}
        }}"
    );
    let workspace = Workspace::new("mutually-bounded");
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let mut compiler = ravac()
        .current_dir(&workspace.0)
        .args(["-d", "ours", "Main.java"])
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = compiler.try_wait().unwrap() {
            break status;
        }
        if start.elapsed().as_secs() >= 120 {
            compiler.kill().unwrap();
            compiler.wait().unwrap();
            panic!("the capture of {N} mutually bounded type variables takes too long");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(status.success());
}

#[test]
fn members_of_projected_intersections_see_captured_supertypes() {
    compare_program(
        "var-intersection-members",
        r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Main {
            interface Named { default String name() { return "n"; } }
            static class Node<T extends Node<T>> {
                T self = (T) this;
                T next() { return (T) this; }
                List<T> list() { return List.of(next()); }
                int id() { return 2; }
            }
            static class Mid<T extends Node<T>> extends Node<T> { }
            static class Leaf extends Mid<Leaf> implements Named { }
            static class Tree<T extends Node<? extends T>> {
                T v;
                Tree(T v) { this.v = v; }
                List<T> nodes() { return List.of(v); }
            }
            static class Sub<T extends Mid<? extends T>> {
                T v;
                Sub(T v) { this.v = v; }
            }
            static void tree(Tree<? extends Named> t) {
                for (var x : t.nodes()) System.out.println(x.next().id() + x.name());
                var x = t.v;
                System.out.println(x.next().id() + x.self.id() + x.self.next().self.id());
                System.out.println(x.list().get(0).next().id());
                var l = t.nodes();
                System.out.println(l.get(0).next().id());
                IntSupplier s = x.next()::id;
                System.out.println(s.getAsInt());
            }
            static void sub(Sub<? extends Named> t) {
                var x = t.v;
                System.out.println(x.next().id() + x.self.id() + x.name());
            }
            public static void main(String[] args) {
                tree(new Tree<>(new Leaf()));
                sub(new Sub<>(new Leaf()));
            }
        }"#,
    );
    compare_diagnostics(
        "var-intersection-errors",
        &[(
            "Main.java",
            r#"class Main {
                interface Named { }
                static class Node<T extends Node<T>> { T next() { return null; } }
                static class Tree<T extends Node<? extends T>> { T v; }
                static class Both<T extends Comparable<?> & Named> { T v; }
                static void m(Tree<? extends Named> t, Both<?> b) {
                    var x = t.v;
                    x.missing();
                    x.missing = 1;
                    Void v = x.next();
                    var y = b.v;
                    y.missing();
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn captured_interface_bounds_are_cast_like_javac() {
    let source = r#"import java.util.*;
        import java.util.function.*;
        class Main {
            interface Sh { int K = 7; default int sh() { return 1; } }
            interface Nm { default int nm() { return 2; } }
            static class S implements Comparable<S>, Sh, Nm { public int compareTo(S o) { return 0; } }
            static class N<T extends Comparable<T> & Sh> {
                T v;
                N(T v) { this.v = v; }
                T g() { return v; }
                List<T> l() { return List.of(v); }
            }
            static class M<T extends Sh & Nm> {
                T v;
                M(T v) { this.v = v; }
                T g() { return v; }
                List<T> l() { return List.of(v); }
            }
            static void p(Object o) { System.out.println(o); }
            static void cmp(Comparable<?> c) { p("C"); }
            static void sh(Sh s) { p("Sh"); }
            static void two(Object o, Sh s) { p(o == s); }
            static void many(Sh... s) { p(s.length); }
            static <X> X id(X x) { return x; }
            static Sh asSh(N<?> n) { return n.v; }
            static Comparable<?> asComparable(N<?> n) { return n.l().get(0); }
            static void assign(N<?> n) {
                Comparable<?> c = n.v; Sh s = n.v; Object o = n.v;
                c = n.g(); s = n.g(); o = n.g();
                c = n.l().get(0); s = n.l().get(0); o = n.l().get(0);
                Sh[] a = { n.v, n.g() };
                a[0] = n.v;
                p(c == s && o == a[0]);
            }
            static void pass(N<?> n) {
                cmp(n.v); sh(n.v); two(n.v, n.v); many(n.v, n.g());
                cmp(n.g()); sh(n.g()); two(n.g(), n.l().get(0));
                p(id(n.v).sh());
                p(id(n.v).compareTo(null));
            }
            static void select(N<?> n) {
                p(n.v.sh() + n.g().sh() + n.l().get(0).sh() + n.v.K);
                p(n.v.compareTo(null) + n.g().compareTo(null) + n.l().get(0).compareTo(null));
                p(n.v.hashCode() == n.g().hashCode());
                IntSupplier s = n.v::sh;
                IntSupplier h = n.g()::hashCode;
                p(s.getAsInt() + "" + (h.getAsInt() == n.v.hashCode()));
                p((Sh) n.v == n.g() && (Comparable<?>) n.v == n.g() && n.v instanceof S);
            }
            static void arms(N<?> n, N<? extends Nm> m, boolean b) {
                Sh s = b ? n.v : n.g();
                Comparable<?> c = b ? n.v : n.l().get(0);
                p(s == c);
                var x = b ? m.v : m.g();
                p(x.sh() + x.nm() + x.compareTo(null));
                for (var y : m.l()) p(y.nm());
            }
            public static void main(String[] args) {
                var n = new N<S>(new S());
                assign(n); pass(n); select(n); arms(n, n, true); arms(n, n, false);
                p(asSh(n) == asComparable(n));
            }
        }"#;
    compare_code("captured-interface-casts", source, &[]);
}

#[test]
fn lub_of_captures_matches_javac() {
    let source = r#"import java.util.*;
        import java.util.stream.*;
        class Main {
            interface Sh { default int sh() { return 1; } }
            interface Nm { default int nm() { return 2; } }
            static class S implements Sh, Nm { }
            static class M<T extends Sh & Nm> {
                T v;
                M(T v) { this.v = v; }
                T g() { return v; }
                List<T> l() { return List.of(v); }
            }
            static class C<T extends List<? extends CharSequence>> {
                T v;
                C(T v) { this.v = v; }
                T g() { return v; }
                List<T> l() { return List.of(v); }
            }
            static <X> X two(X a, X b) { return a; }
            @SafeVarargs static <X> List<X> all(X... x) { return List.of(x); }
            static void arms(M<? extends Nm> m, boolean b) {
                System.out.println((b ? m.v : m.l().get(0)).sh());
                var x = b ? m.v : m.g();
                System.out.println(x.nm());
            }
            static void infer(M<?> m, M<?> n) {
                System.out.println(two(m.v, n.v).nm());
                System.out.println(all(m.v, n.g(), m.v).get(0).sh());
                System.out.println(Stream.of(m.v, m.v).collect(Collectors.toList()).get(0).nm());
            }
            static void tables(C<? extends Collection<String>> n, boolean c) {
                var a = c ? n.v : n.g();
                var b = c ? n.l() : new ArrayList<>(n.l());
                var d = switch (n.l().size()) { case 0 -> n.v; default -> n.g(); };
                System.out.println(a.size() + b.size() + d.size());
            }
            public static void main(String[] args) {
                var m = new M<>(new S());
                arms(m, true); arms(m, false); infer(m, m);
                tables(new C<>(new ArrayList<>(List.of("a"))), true);
            }
        }"#;
    compare_code("capture-lub", source, &["a", "b", "d"]);
}

#[test]
fn values_after_a_join_are_cast_like_javac() {
    let source = r#"import java.util.*;
        import java.util.function.*;
        class Main {
            static abstract class R implements Comparable<R>, java.io.Serializable, Runnable { }
            static void p(Object o) { System.out.println(o); }
            static String cast(boolean c, List<String> l) {
                return (String) (c ? Integer.valueOf(1) : l.size() > 1 ? l.get(0) : l.get(1));
            }
            static Supplier<String> reference(boolean c, List<Integer> l) {
                return (c ? "x" : l.size() > 1 ? l.get(0) : l.get(1))::toString;
            }
            static Object bound(boolean c, List<? extends R> l) {
                return (Runnable) (c ? "x" : l.size() > 1 ? l.get(0) : l.get(1));
            }
            static String yielded(int k, List<String> l) {
                return (String) switch (k) { case 0 -> Integer.valueOf(1); default -> l.get(0); };
            }
            static CharSequence nested(int k, boolean c, List<String> l) {
                return (CharSequence) (c ? switch (k) {
                    case 0 -> Integer.valueOf(1);
                    case 1 -> { try { yield l.get(0); } finally { p("finally"); } }
                    default -> l.get(1);
                } : l.get(0));
            }
            static String concatenation(boolean c, List<? extends R> l, List<String> s) {
                return "a" + (c ? 1 : s.size() > 1 ? s.get(0) : l.get(0)) + (c ? "x" : s.get(0));
            }
            static int select(boolean c, List<? extends R> l, List<String> s) {
                return switch (c ? 1 : s.size() > 5 ? l.get(0) : s.get(0)) {
                    case String t -> 1;
                    case Object o -> 2;
                };
            }
            static void run(Supplier<Object> s) {
                try { p(s.get()); } catch (ClassCastException e) { p("cast"); }
            }
            public static void main(String[] args) {
                var l = List.of("a", "b");
                for (boolean c : new boolean[] { true, false }) {
                    run(() -> cast(c, l));
                    run(() -> reference(c, List.of(3, 4)).get());
                    run(() -> bound(c, List.of(new R() {
                        public int compareTo(R o) { return 0; }
                        public void run() { }
                        public String toString() { return "r"; }
                    }, new R() {
                        public int compareTo(R o) { return 0; }
                        public void run() { }
                    })));
                    run(() -> concatenation(c, List.of(), l));
                    run(() -> select(c, List.of(), l));
                    for (int i = 0; i < 3; i++) {
                        int k = i;
                        run(() -> yielded(k, l));
                        run(() -> nested(k, c, l));
                    }
                }
            }
        }"#;
    compare_code("join-casts", source, &[]);
}

#[test]
fn switch_takes_the_arm_type_that_all_others_fit() {
    let source = r#"import java.util.*;
        class Main {
            interface X { default int x() { return 1; } }
            interface Y { default int y() { return 2; } }
            static class S implements Y, X { }
            static class B<T extends Object & X & Y> {
                T v;
                B(T v) { this.v = v; }
                T get() { return v; }
            }
            static class I<T extends X & Y> {
                T v;
                I(T v) { this.v = v; }
                T get() { return v; }
            }
            static <Z> Z id(Z z) { return z; }
            static int object(B<?> b, int n) {
                return switch (switch (n) { case 1 -> b.get(); default -> id(b.v); }) {
                    case X x -> 1;
                    case Object o -> 2;
                };
            }
            static int interfaces(I<?> b, int n) {
                return switch (switch (n) { case 1 -> b.get(); default -> id(b.v); }) {
                    case Y y -> 3;
                    case Object o -> 4;
                };
            }
            static void raw(List<String> l, List r, int n) {
                var a = switch (n) { case 1 -> l; default -> r; };
                var b = switch (n) { case 1 -> r; default -> l; };
                var c = n == 1 ? l : r;
                var d = n == 1 ? r : l;
                System.out.println(a.size() + b.size() + c.size() + d.size());
            }
            static void conditional(B<?> b, I<?> i, int n) {
                System.out.println((n == 1 ? id(b.get()) : id(i.v)) == null);
                System.out.println((n == 1 ? id(i.v) : id(b.get())) == null);
            }
            public static void main(String[] args) {
                for (int n = 0; n < 2; n++) {
                    System.out.println(object(new B<>(new S()), n));
                    System.out.println(interfaces(new I<>(new S()), n));
                    raw(List.of("a"), List.of(), n);
                    conditional(new B<>(new S()), new I<>(new S()), n);
                }
            }
        }"#;
    let workspace = Workspace::new("switch-arm-type");
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let mut results = vec![];
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(
            compiler
                .current_dir(&workspace.0)
                .args(["-nowarn", "-g", "-d", out, "Main.java"]),
        );
        let mut java = jdk("java");
        let run = success(java.current_dir(&workspace.0).args(["-cp", out, "Main"]));
        let code = javap(&workspace.0.join(out), "Main");
        let locals = code.lines().filter(|l| l.contains('<') && l.contains(" Ljava/util/List<"));
        let locals: Vec<_> = locals.filter_map(|l| l.rsplit(' ').next().map(str::to_owned)).collect();
        let conditional = code.split("void conditional(").nth(1).unwrap();
        let conditional = conditional.split("\n\n").next().unwrap().lines();
        let casts = conditional.filter_map(|l| l.split_once("checkcast"));
        let casts: Vec<_> = casts.map(|(_, class)| class.to_owned()).collect();
        results.push((run.stdout, locals, casts));
    }
    assert_eq!(results[1], results[0]);
}

#[test]
fn captured_cycles_are_assignable_to_their_projection() {
    let source = r#"import java.util.*;
        class Main {
            interface P<A, B> { default A a() { return null; } }
            static class Five<T0 extends P<T1, T2>, T1 extends P<T2, T3>, T2 extends P<T3, T4>,
                              T3 extends P<T4, T0>, T4 extends P<T0, T1>> {
                T0 v; List<T0> l = new ArrayList<>();
            }
            interface Table<R, C> { }
            interface Row<T, C> { }
            interface Col<T, R> { }
            static class Db<T extends Table<R, C>, R extends Row<T, C>, C extends Col<T, R>> { T v; }
            interface Ent<K, D> { default K key() { return null; } }
            interface Key<E, D> { default E e() { return null; } }
            interface Dao<E, K> { }
            static class Reg<E extends Ent<K, D>, K extends Key<E, D>, D extends Dao<E, K>> {
                E v; List<E> l = new ArrayList<>();
            }
            static class Chain<A extends B, B extends C, C extends D, D extends E, E extends F,
                               F extends G, G extends H, H extends I, I extends J, J extends K,
                               K extends L, L extends M, M extends N, N extends Ent<A, N>> {
                A v; List<A> l = new ArrayList<>();
            }
            static void five(Five<?, ?, ?, ?, ?> c) {
                for (var z : c.l) System.out.println(z.a().a().a());
                var y = c.v;
                y = c.v;
                var a = c.v == null ? null : c.v.a().a().a();
                a = c.v == null ? a : c.v.a().a().a();
            }
            static void tables(Db<?, ?, ?> c) {
                for (var z : Collections.singletonList(c.v)) System.out.println(z);
                for (var z : Arrays.asList(c.v)) System.out.println(z);
            }
            static void entities(Reg<?, ?, ?> c) {
                var z = Optional.ofNullable(c.v).orElse(null);
                z = c.v;
                for (var y : c.l.stream().map(x -> x).toList()) System.out.println(y.key().e());
                for (var y : c.l) { var k = y.key(); k = y.key(); var e = k.e(); e = k.e(); }
            }
            static void chain(Chain<?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?> c) {
                for (var z : c.l) z.key();
                var y = c.v;
                y = c.v;
                y = c.v == null ? y : c.v.key();
            }
            public static void main(String[] args) {
                five(new Five<>()); tables(new Db<>()); entities(new Reg<>()); chain(new Chain<>());
            }
        }"#;
    compare_code("captured-cycles", source, &["z", "a", "e", "k"]);
}

#[test]
fn captured_interface_reads_keep_their_type_in_frames() {
    let source = r#"import java.util.*;
        class Main {
            static class Cell<T extends CharSequence & Comparable<T>> {
                T v; T[] a;
                Cell(T v, T[] a) { this.v = v; this.a = a; }
                T[] array() { return a; }
                @SuppressWarnings("unchecked") T[] make() { return (T[]) new String[0]; }
            }
            static void arrays(Cell<?> c) {
                for (var s : c.a) System.out.println(s.length());
                for (var s : c.array()) System.out.println(s);
                for (Object s : c.make()) System.out.println(s);
                Object[] o = c.a;
                System.out.println(c.a[0].length() + o.length);
            }
            static void selector(Cell<? super String> c) {
                switch (c.v) { case Object o -> System.out.println(o); }
                switch (c.v) {
                    case String s when s.isEmpty() -> System.out.println("empty");
                    case CharSequence s -> System.out.println(s.length());
                }
            }
            static int number(Cell<?> c) {
                return switch (c.a[0]) { case Comparable<?> s when c.a.length > 1 -> 1; case Object s -> 2; };
            }
            public static void main(String[] args) {
                var c = new Cell<>("x", new String[] { "y", "zz" });
                arrays(c); selector(c);
                System.out.println(number(c));
            }
        }"#;
    compare_code("captured-read-frames", source, &[]);
    let workspace = Workspace::new("captured-read-frames-locals");
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let mut frames = vec![];
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(
            compiler
                .current_dir(&workspace.0)
                .args(["-nowarn", "-d", out, "Main.java"]),
        );
        let mut output = jdk("javap");
        let output = output.current_dir(&workspace.0).args(["-v", "-p", "-cp", out, "Main"]);
        let text = String::from_utf8(success(output).stdout).unwrap();
        let locals = text.lines().filter_map(|l| l.trim().strip_prefix("locals = ["));
        let classes = locals.flat_map(|l| l.trim_end_matches(']').split(", "));
        let classes = classes.map(|class| class.trim().to_owned());
        frames.push(classes.filter(|c| !c.contains("Main")).collect::<std::collections::BTreeSet<_>>());
    }
    assert_eq!(frames[1], frames[0]);
}

#[test]
fn var_components_with_a_variable_bound_are_not_dominated() {
    // javac 21 crashes on type variables in exhaustive record patterns.
    if javac_major() < 25 {
        return;
    }
    let source = r#"package demo; class Main {
            interface M { }
            static class A { }
            static class B extends A implements M { }
            record G<T extends M>(T a) { }
            static <X extends A> int cases(G<? extends X> g) {
                return switch (g) {
                    case G<? extends X>(A x) when x == null -> 0;
                    case G<? extends X>(A x) -> 1;
                    case G<? extends X>(var x) -> 2;
                };
            }
            record R<T extends M>(T[] a) { }
            static <X extends A> int arrays(R<? extends X> r) {
                return switch (r) { case R<? extends X>(A[] x) -> 3; case R<? extends X>(var x) -> 4; };
            }
            public static void main(String[] args) {
                System.out.println(cases(new G<>(new B())) + " " + cases(new G<>(null)));
                System.out.println(arrays(new R<>(new B[0])));
            }
        }"#;
    compare_program("var-component-dominance", source);
}

#[test]
fn yielded_captures_are_cast_like_javac() {
    let source = r#"import java.util.*;
        class Main {
            interface X { }
            interface Y { }
            static class S implements X, Y { public String toString() { return "s"; } }
            static class I<T extends X & Y> {
                T v;
                I(T v) { this.v = v; }
                T get() { return v; }
            }
            static <Z> Z id(Z z) { return z; }
            static Object capture(I<?> i, int n) {
                return (Y) (switch (n) { case 0: yield i.v; case 1: n++; default: yield i.get(); });
            }
            static void inferred(I<?> i, int n) {
                var l = List.of(switch (n) { case 0: yield id(i.v); case 1: n++; default: yield i.get(); });
                System.out.println(l.get(0));
            }
            static class N<T extends U, U> {
                T v;
                N(T v) { this.v = v; }
                T get() { return v; }
            }
            static void bounded(N<? extends Comparable<Integer>, ? extends Number> b, int n) {
                var v = switch (n) { case 0 -> b.v; default -> b.get(); };
                System.out.println(v.intValue());
            }
            static Object boxed(int n) {
                return (Comparable<?>) switch (n) { case 0: yield 1.5; case 1: n++; default: yield id("a"); };
            }
            public static void main(String[] args) {
                for (int n = 0; n < 3; n++) {
                    System.out.println(capture(new I<>(new S()), n));
                    inferred(new I<>(new S()), n);
                    bounded(new N<Integer, Number>(n), n);
                    System.out.println(boxed(n));
                }
            }
        }"#;
    compare_code("yielded-captures", source, &["l"]);
}

/// Compiles `Main` with `-g` like javac and compares its output, casts, arrays, interface calls
/// and the signatures of the locals in `signatures`.
fn compare_code(name: &str, source: &str, signatures: &[&str]) {
    let workspace = Workspace::new(name);
    std::fs::write(workspace.0.join("Main.java"), source).unwrap();
    let mut results = vec![];
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        let flags = ["-nowarn", "--release", "21", "-g", "-d", out, "Main.java"];
        success(compiler.current_dir(&workspace.0).args(flags));
        let lines: Vec<_> = javap(&workspace.0.join(out), "Main")
            .lines()
            .filter(|l| {
                let local = l.split(' ').nth(3).filter(|_| l.ends_with(';'));
                ["checkcast", "anewarray", "invokeinterface", "invokedynamic"]
                    .iter()
                    .any(|op| l.contains(op))
                    || l.ends_with(")") && !l.contains("//")
                    || l.contains('<') && local.is_some_and(|n| signatures.contains(&n))
            })
            .map(|l| l.split_once(": ").map_or(l, |(_, code)| code))
            .map(|l| match l.ends_with(';') && l.contains('<') {
                true => l.splitn(4, ' ').last().unwrap().to_owned(),
                false => l.to_owned(),
            })
            .collect();
        let args = ["-Xverify:all", "-cp", out, "Main"];
        let output = success(jdk("java").current_dir(&workspace.0).args(args));
        results.push((lines, output.stdout));
    }
    assert_eq!(results[1], results[0]);
}

#[test]
fn foreach_var_types_are_checked_against_their_bounds() {
    let src = r#"import java.util.*;
        class Main {
            static class Out<O> { class Dep<A extends O> { O outer; Dep() { } Dep(List<A> l) { } } }
            static void m(Out<? extends Number> w, Out<Integer> wi, Out<? super Integer> ws, Out<?> wu) {
                for (var q : List.of(w.new Dep<>(List.of()))) q.outer.intValue();
                for (var q : List.of(wi.new Dep<>(List.of()))) q.outer.intValue();
                for (var q : List.of(ws.new Dep<>())) { }
                for (var q : List.of(wu.new Dep<>())) { }
                for (Object q : List.of(w.new Dep<>())) { }
                var l = List.of(w.new Dep<>(List.of()));
                var d = l.get(0);
            }
        }
    "#;
    compare_diagnostics("foreach-var-bounds", &[("Main.java", src)], &[]);
}
