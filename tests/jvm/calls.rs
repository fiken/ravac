//! Overload resolution, varargs and imports.
use crate::common::{Workspace, compare_program, execute, jdk, success};
use std::{env, fs, process::Command};

#[test]
fn generic_array_overloads_preserve_fixed_arity_specificity() {
    let src = r#"package demo;
        import java.util.Set;
        import java.util.stream.Stream;
        class Main {
            static <T> String pick(T value) { return "scalar"; }
            static <T> String pick(T... values) { return "array"; }
            public static void main(String[] args) {
                String[] words = {"a", "b"};
                System.out.println(pick(words));
                System.out.println(pick(1));
                System.out.println(pick(new int[]{1}));
                System.out.println(Set.of(words).size());
                System.out.println(Stream.of(words).count());
            }
        }"#;
    assert_eq!(
        compare_program("generic-array-overloads", src),
        b"array\nscalar\nscalar\n2\n2\n"
    );
}

#[test]
fn wildcard_imports_resolve_source_and_platform_types() {
    let w = Workspace::new("wildcard");
    let main = w.0.join("Main.java");
    let dep = w.0.join("Value.java");
    fs::write(
        &dep,
        "package lib; public class Value { public static int n() { return 7; } }",
    )
    .unwrap();
    fs::write(&main, "package demo; import java.io.*; import lib.*; public class Main { File f; Value v; public static void main(String[] args) { System.out.println(Value.n()); } }").unwrap();
    let out = w.0.join("classes");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ravac"));
    cmd.arg("-d").arg(&out).arg(&main).arg(&dep);
    success(&mut cmd);
    assert_eq!(execute(&out).stdout, b"7\n");
    fs::write(
        &main,
        "package demo; import java.util.*; import java.sql.*; public class Main { Date d; }",
    )
    .unwrap();
    let error = cmd.output().unwrap();
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("reference to Date is ambiguous"));
}

#[test]
fn inexact_varargs_calls_and_warning_limits_match_javac() {
    let w = Workspace::new("inexact-varargs");
    fs::write(
        w.0.join("Main.java"),
        r#"class Base { Base(Object... xs) {} }
class Main extends Base {
    Main(String[] xs) { super(xs); }
    Main() { this(new String[1]); }
    static Object[] collect(int n, Object... xs) { return xs; }
    static <T> T[] generic(T... xs) { return xs; }
    static <N extends Number> N[] numbers(N... xs) { return xs; }
    static Object[] bounded() { return numbers(null); }
    static Integer[] narrowed() { return numbers(null); }
    public static void main(String[] xs) {
        System.out.println(collect(xs.length == 0 ? 1 : 0, (xs)) == xs);
        System.out.println(collect(0, new int[2]).length);
        System.out.println(collect(0, xs.length == 0 ? xs : null) == xs);
        System.out.println(generic(null) == null);
        new Main();
    }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Other.java"),
        "class Other { void m(java.util.List raw) { raw.add(1); Main.collect(0, null); } }",
    )
    .unwrap();
    for flags in [
        &[][..],
        &["-Werror"],
        &["-Werror", "-nowarn"],
        &["-nowarn", "-Xlint:unchecked", "-Xmaxwarns", "1"],
        &["-Xlint:unchecked", "-Xmaxwarns", "2"],
    ] {
        let mut reference = None;
        for (out, mut compiler) in [
            ("javac", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            fs::create_dir_all(w.0.join(out)).unwrap();
            let result = compiler
                .current_dir(&w.0)
                .args(["-d", out, "-XDrawDiagnostics"])
                .args(flags)
                .args(["Main.java", "Other.java"])
                .output()
                .unwrap();
            let diagnostics = (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            );
            if let Some(expected) = &reference {
                assert_eq!(&diagnostics, expected, "{flags:?}");
            } else {
                reference = Some(diagnostics);
            }
            if flags.is_empty() {
                assert!(result.status.success());
                let run = success(jdk("java").current_dir(&w.0).args([
                    "-Xverify:all",
                    "-cp",
                    out,
                    "Main",
                ]));
                assert_eq!(run.stdout, b"true\n1\ntrue\ntrue\n");
            }
        }
    }
}

#[test]
fn varargs_check_access_to_the_array_element_after_inference() {
    let w = Workspace::new("varargs-access");
    fs::write(
        w.0.join("Api.java"),
        r#"package lib;
public class Api<T> {
    private static class Hidden {}
    public static class Sub extends Hidden {}
    public Api(Hidden... xs) {}
    public static Sub sub() { return new Sub(); }
    public static Hidden[] array() { return new Hidden[3]; }
    public static int size(Hidden... xs) { return xs.length; }
    public static void mixed(long n, Hidden... xs) {}
    @SafeVarargs public static <U extends Hidden> U[] bounded(U... xs) { return xs; }
    @SafeVarargs public static int count(java.util.List<Hidden>... xs) { return xs.length; }
}"#,
    )
    .unwrap();
    fs::write(w.0.join("Good.java"), r#"import lib.Api;
class Good {
    public static void main(String[] args) {
        System.out.println(Api.size(Api.array()));
        System.out.println(Api.bounded(Api.sub(), Api.sub()).getClass().getComponentType() == Api.Sub.class);
        System.out.println(Api.count());
    }
}"#).unwrap();
    fs::write(
        w.0.join("Bad.java"),
        r#"import lib.Api;
class Bad {
    void f(boolean b) {
        Api.mixed(b ? 1 : 2, Api.sub());
        Api.bounded(null, null);
        new Api<String>();
        new Api < > () {};
    }
}"#,
    )
    .unwrap();
    fs::create_dir(w.0.join("lib-classes")).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "lib-classes", "Api.java"]),
    );
    for binary in [false, true] {
        let dependencies: &[&str] = if binary {
            &["-cp", "lib-classes"]
        } else {
            &["Api.java"]
        };
        let mut expected = None;
        for (out, mut compiler) in [
            ("jdk", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(format!("{out}-{binary}"));
            fs::create_dir(&out).unwrap();
            compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d"])
                .arg(&out)
                .args(dependencies);
            success(compiler.arg("Good.java"));
            let cp = env::join_paths([out, w.0.join("lib-classes")]).unwrap();
            let run = success(
                jdk("java")
                    .arg("-Xverify:all")
                    .arg("-cp")
                    .arg(cp)
                    .arg("Good"),
            );
            assert_eq!(run.stdout, b"3\ntrue\n0\n");
            let result = compiler.arg("Bad.java").output().unwrap();
            assert!(!result.status.success());
            let message = String::from_utf8(result.stderr).unwrap();
            assert_eq!(
                message
                    .matches("compiler.misc.inaccessible.varargs.type")
                    .count(),
                4
            );
            if let Some(reference) = &expected {
                assert_eq!(&message, reference);
            } else {
                expected = Some(message);
            }
        }
    }
}

#[test]
fn varargs_errors_and_warning_counts_match_javac() {
    let w = Workspace::new("varargs-errors");
    for (source, flags) in [
        (
            "class C { void m(int... x[], int y) {} void n(long a,) {} }",
            &[][..],
        ),
        ("record C(int... a, int b[]) {}", &[]),
        (
            "class C { C(Object... xs) {} C(String s, String... xs) {} C(Integer i, Integer... xs) {} void f() { new C(null, null); } }",
            &[],
        ),
        (
            r#"class C { void f(Object... args) {} void g() { f(null); f(null); int x = ""; int y = ""; } }"#,
            &["-Xmaxerrs", "1", "-Xmaxwarns", "1"],
        ),
    ] {
        fs::write(w.0.join("C.java"), source).unwrap();
        let diagnostics = |mut cmd: Command| {
            let result = cmd
                .current_dir(&w.0)
                .arg("-XDrawDiagnostics")
                .args(flags)
                .arg("C.java")
                .output()
                .unwrap();
            assert!(!result.status.success(), "{source}");
            String::from_utf8(result.stderr).unwrap()
        };
        assert_eq!(
            diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            diagnostics(jdk("javac")),
            "{source}"
        );
    }
}

#[test]
fn varargs_preserve_overload_order_and_array_arguments() {
    let source = r#"package demo; public class Main {
        static int counter;
        static int next() { counter = counter + 1; return counter; }
        static int sum(int... values) {
            int total = 0;
            for (int n : values) total = total * 10 + n;
            return total;
        }
        static int choose(String one) { return 1; }
        static int choose(String... strings) { return 2; }
        static int choose(Object... objects) { return 3; }
        static int count(Object... values) {
            int n = 0;
            for (Object value : values) n = n + 1;
            return n;
        }
        public static void main(String[] args) {
            System.out.println(sum(next(), next(), next()));
            System.out.println(sum());
            System.out.println(choose("one"));
            System.out.println(choose("one", "two"));
            System.out.println(choose());
            System.out.println(count(args));
        }
    }"#;
    assert_eq!(compare_program("varargs", source), b"123\n0\n1\n2\n2\n0\n");
}

#[test]
fn boxed_calls_choose_java_overloads_and_convert_arguments_in_order() {
    let src = r#"package demo; public class Main {
        static void pick(long x) { System.out.println("long"); }
        static void pick(Integer x) { System.out.println("boxed"); }
        static String side() { System.out.println("late"); return ""; }
        static void use(int n, String s) {}
        public static void main(String[] args) {
            pick(8); Integer i = 8; pick(i); long n = i; System.out.println(n);
            Boolean b = true; if (b) System.out.println(String.format("%s", 23));
            try { i = null; use(i, side()); } catch (RuntimeException e) { System.out.println("null"); }
        }
    }"#;
    assert_eq!(
        compare_program("boxing", src),
        b"long\nboxed\n8\n23\nnull\n"
    );
}

#[test]
fn resolves_member_types_from_imports_and_direct_supertypes() {
    let w = Workspace::new("member-types");
    let lib = w.0.join("Library.java");
    let app = w.0.join("Main.java");
    fs::write(
        &lib,
        r#"package api; public interface Library {
        class Entry { public static String get() { return "ok"; } }
    }"#,
    )
    .unwrap();
    fs::write(
        &app,
        r#"package demo;
        import api.Library;
        import static api.Library.Entry.get;
        import static api.Library.Entry;
        class Factory {
            static Entry create() { return new Entry(); }
            static String read() { return Entry.get(); }
        }
        class Main implements Library {
            static Library.Entry make() { return new Entry(); }
            public static void main(String[] args) {
                System.out.println(make().getClass().getName());
                System.out.println(Library.Entry.get() + get());
                System.out.println(Factory.create().getClass().getName() + Factory.read());
            }
        }"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(jdk("javac").arg("-d").arg(&out).arg(&lib));
        success(cmd.arg("-cp").arg(&out).arg("-d").arg(&out).arg(&app));
        assert_eq!(
            execute(&out).stdout,
            b"api.Library$Entry\nokok\napi.Library$Entryok\n"
        );
    }
}

#[test]
fn inherited_constants_and_branching_varargs_match_javac() {
    let src = r#"package demo;
        class Main {
            interface Base { String KEY = "key"; }
            interface Left extends Base {}
            interface Right extends Base {}
            static class Both implements Left, Right {}
            static void log(String s, Object a, Object b) { System.out.println(s + a + b); }
            static void log(String s, Object... values) { System.out.println(s + values.length); }
            public static void main(String[] args) {
                log(Both.KEY, "A", args.length == 0 ? "B" : "C");
                log(Right.KEY, "A", "B", args.length == 0 ? "C" : "D");
            }
        }"#;
    assert_eq!(compare_program("inherited-varargs", src), b"keyAB\nkey3\n");
}

#[test]
fn inaccessible_overloads_are_excluded_from_calls_constructors_and_references() {
    let w = Workspace::new("accessible-overloads");
    let api = w.0.join("Api.java");
    let main = w.0.join("Main.java");
    fs::write(
        &api,
        r#"package lib;
        public class Api {
            public final String value;
            public Api(Object x) { value = "public"; }
            protected Api(int x) { value = "anonymous"; }
            private Api(String x) { value = "private"; }
            String pick(String x) { return "package"; }
            protected String pick(CharSequence x) { return "protected"; }
            public String pick(Object x) { return "public"; }
            public static String local() { return new Api("").value; }
        }
    "#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        import lib.Api;
        import java.util.function.*;
        class Main extends Api {
            Main() { super("x"); }
            class Nested {
                Function<String,String> reader() { return Main.this::pick; }
            }
            public static void main(String[] args) {
                Api api = new Api("x");
                Function<String,Api> create = Api::new;
                System.out.println(api.value + "/" + create.apply("").value + "/" + Api.local());
                System.out.println(Caller.anonymous().value);
                System.out.println(new Main().new Nested().reader().apply(""));
                System.out.println(Caller.call(api));
            }
        }
        class Caller {
            static Api anonymous() { return new Api(1) {}; }
            static String call(Api a) {
                BiFunction<Api,String,String> pick = Api::pick;
                Function<String,String> bound = a::pick;
                StringBuilder b = new StringBuilder("a");
                b.append(new StringBuilder("b"));
                BiConsumer<StringBuilder,StringBuilder> append = StringBuilder::append;
                append.accept(b, new StringBuilder("c"));
                return a.pick("") + "/" + pick.apply(a,"") + "/" + bound.apply("") + "/" + b;
            }
        }
    "#,
    )
    .unwrap();
    for (mut compiler, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(compiler.arg("-d").arg(&out).arg(&api).arg(&main));
        assert_eq!(
            execute(&out).stdout,
            b"public/public/private\nanonymous\nprotected\npublic/public/public/abc\n"
        );
    }
}

#[test]
fn inherited_fields_and_implicit_calls_use_receiver_type_arguments() {
    let w = Workspace::new("generic-member-receiver");
    let base = w.0.join("Base.java");
    let main = w.0.join("Main.java");
    fs::write(
        &base,
        r#"package demo;
        interface Store<T> { default T pass(T item) { return item; } }
        public class Base<E> implements Store<E> {
            protected E value;
            protected E[] items;
            protected java.util.List<E> list;
        }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        class Middle<U> extends Base<U> {
            U echo(U item) { return this.pass(item); }
        }
        class Main extends Middle<String> {
            int run(Base<String> other) {
                items = new String[]{"ab"};
                other.list = java.util.List.of("abc");
                String stored = (other.value = pass(items[0]));
                return stored.length() + echo(value).length() + other.list.get(0).length();
            }
            public static void main(String[] args) {
                Main m = new Main();
                System.out.println(m.run(m));
            }
        }"#,
    )
    .unwrap();
    for (dir, binary, reference) in [
        ("javac", false, true),
        ("source", false, false),
        ("classpath", true, false),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        let mut compiler = if reference {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        compiler.arg("-d").arg(&out).arg(&main);
        if binary {
            success(jdk("javac").arg("-d").arg(&out).arg(&base));
            compiler.arg("-cp").arg(&out);
        } else {
            compiler.arg(&base);
        }
        success(&mut compiler);
        assert_eq!(execute(&out).stdout, b"7\n");
        let bad = w.0.join("Bad.java");
        fs::write(
            &bad,
            "package demo; class Bad extends Base<String> { void set(Object x) { value = x; } }",
        )
        .unwrap();
        let mut check = if reference {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        assert!(
            !check
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&bad)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn mixed_static_and_instance_overloads_evaluate_the_qualifier_once() {
    let output = compare_program(
        "mixed-static",
        r#"package demo;
        class Main {
            static int order;
            static int choose(int n) { return n + 1; }
            int choose(String s) { return s.length(); }
            static Main receiver() { order = order * 10 + 2; return null; }
            static int argument() { order = order * 10 + 3; return order; }
            int instanceCall() { return choose("abc"); }
            public static void main(String[] args) {
                System.out.println(receiver().choose(order == 2 ? argument() : 0));
                System.out.println(order);
                System.out.println(new Main().instanceCall());
                System.out.println(choose(4));
            }
        }"#,
    );
    assert_eq!(output, b"24\n23\n3\n5\n");
}

#[test]
fn source_types_can_shadow_implicit_java_lang_imports() {
    let output = compare_program(
        "shadow-lang",
        r#"package demo;
        class Main {
            static class Object { int value() { return 7; } }
            static class String extends Object {}
            static class System {
                static final Printer out = new Printer();
            }
            static class Printer {
                int println(Object value) { return value.value(); }
            }
            public static void main(java.lang.String[] args) {
                java.lang.System.out.println(System.out.println(new String()));
                java.lang.System.out.println(new String().getClass().getName());
            }
        }"#,
    );
    assert_eq!(output, b"7\ndemo.Main$String\n");
}

#[test]
fn record_varargs_match_javac() {
    let source = r#"package demo;
        import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Mark {}
        record Batch(int @Mark ... values) { Batch() { this(1, 2); } }
        record Compact(String... values) { Compact { } }
        record Explicit(int... values) { Explicit(int... values) { this.values = values; } }
        class Main {
            public static void main(String[] args) throws Exception {
                System.out.println(new Batch().values()[1]);
                System.out.println(new Compact().values().length);
                System.out.println(new Explicit(new int[]{6}).values()[0]);
                System.out.println(Batch.class.getDeclaredConstructor(int[].class).isVarArgs());
                System.out.println(Compact.class.getDeclaredConstructor(String[].class).isVarArgs());
                System.out.println(Explicit.class.getDeclaredConstructor(int[].class).isVarArgs());
                System.out.println(Batch.class.getRecordComponents()[0].getAnnotatedType()
                    .isAnnotationPresent(Mark.class));
                System.out.println(Batch.class.getDeclaredConstructor(int[].class)
                    .getAnnotatedParameterTypes()[0].isAnnotationPresent(Mark.class));
            }
        }"#;
    assert_eq!(
        compare_program("record-varargs", source),
        b"2\n0\n6\ntrue\ntrue\ntrue\ntrue\ntrue\n"
    );

    let workspace = Workspace::new("invalid-record-varargs");
    let file = workspace.0.join("Invalid.java");
    for declaration in [
        "record Invalid(int... a, int b) {}",
        "record Invalid(int... a) { Invalid(int[] a) { this.a = a; } }",
        "record Invalid(int[] a) { Invalid(int... a) { this.a = a; } }",
    ] {
        fs::write(&file, declaration).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = cmd.arg("-d").arg(&workspace.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{declaration}");
        }
    }
}

#[test]
fn static_imports_combine_overloads_and_resolve_fields_and_types() {
    let w = Workspace::new("static-overloads");
    let left = w.0.join("Left.java");
    let right = w.0.join("Right.java");
    let main = w.0.join("Main.java");
    fs::write(
        &left,
        r#"package api;
        class Hidden { public static int count = 4; public static int base() { return 3; } }
        public class Left extends Hidden {
            public static int pick(int x) { return x + 2; }
            public static int same = 1;
            public static class Entry { public static int value() { return 8; } }
        }"#,
    )
    .unwrap();
    fs::write(
        &right,
        r#"package api;
        public class Right extends Hidden {
            public static int pick(String s) { return s.length(); }
            public static int same = 2;
        }"#,
    )
    .unwrap();
    let imports = r#"package demo;
        import static api.Left.*;
        import static api.Right.*;
        import static api.Left.pick;
        import static api.Right.pick;
        import static api.Right.same;
        import static java.lang.annotation.ElementType.*;
        import java.lang.annotation.Target;
    "#;
    fs::write(
        &main,
        format!(
            r#"{imports}
        @Target({{TYPE, METHOD}}) @interface Mark {{}}
        interface Foreign {{ static int pick(double x) {{ return 99; }} }}
        @Mark class Main implements Foreign {{
            boolean ownType() {{ return getClass() == Main.class; }}
            public static void main(String[] args) {{
                System.out.println(pick(10) + pick("five") + same + Entry.value());
                count++;
                System.out.println(count + base());
                System.out.println(new Main().ownType());
            }}
        }}"#
        ),
    )
    .unwrap();
    for (mut compiler, dir) in [
        (jdk("javac"), "reference"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(jdk("javac").arg("-d").arg(&out).arg(&left).arg(&right));
        success(compiler.arg("-cp").arg(&out).arg("-d").arg(&out).arg(&main));
        assert_eq!(execute(&out).stdout, b"26\n8\ntrue\n");
    }
    for (imports, expression) in [
        ("import static api.Hidden.*;", "count"),
        (
            "import static api.Left.*; import static api.Right.*;",
            "same",
        ),
        (
            "import static api.Left.pick; import static api.Right.*;",
            "pick(\"x\")",
        ),
    ] {
        fs::write(
            &main,
            format!("package demo; {imports} class Main {{ int f() {{return {expression};}} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = w.0.join("ours");
            let result = compiler
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main)
                .output()
                .unwrap();
            assert!(!result.status.success(), "{expression}");
        }
    }
}

#[test]
fn unused_imports_match_javac_with_source_and_binary_dependencies() {
    let w = Workspace::new("unused-imports");
    fs::write(w.0.join("Root.java"), "package lib; public class Root { public static class Nested {} public static int field; static int local; }").unwrap();
    fs::write(
        w.0.join("Child.java"),
        "package child; public class Child extends lib.Root {}",
    )
    .unwrap();
    fs::write(
        w.0.join("Real$Name.java"),
        "package lib; public class Real$Name {}",
    )
    .unwrap();
    let dependencies = ["Root.java", "Child.java", "Real$Name.java"];
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "bin"])
            .args(dependencies),
    );
    for (release, valid, text) in [
        ("21", true, "import static child.Child.field;"),
        ("21", true, "import static child.Child.Nested;"),
        ("21", false, "package lib; import static child.Child.local;"),
        ("21", false, "import static child.Child.missing;"),
        ("21", false, "import child.Child.Nested;"),
        ("21", false, "import lib.Root.field.*;"),
        ("21", false, "import lib.Root$Nested;"),
        ("21", true, "import lib.Real$Name;"),
        (
            "21",
            false,
            "package client; import lib.Root; class Root {}",
        ),
        ("8", true, "import javax.*; import javax.swing.*;"),
        ("21", false, "import javax.*; import javax.swing.*;"),
    ] {
        fs::write(w.0.join("Unit.java"), text).unwrap();
        for from_source in [true, false] {
            let compile = |mut compiler: Command, dest| {
                compiler.current_dir(&w.0).args([
                    "--release",
                    release,
                    "-Xlint:-options",
                    "-XDrawDiagnostics",
                    "-d",
                    dest,
                ]);
                if from_source {
                    compiler.args(dependencies);
                } else {
                    compiler.args(["-cp", "bin"]);
                }
                compiler.arg("Unit.java").output().unwrap()
            };
            let reference = compile(jdk("javac"), "jdk");
            let actual = compile(Command::new(env!("CARGO_BIN_EXE_ravac")), "rust");
            assert_eq!(reference.status.success(), valid, "{text}");
            assert_eq!(actual.status.code(), reference.status.code(), "{text}");
            assert_eq!(
                String::from_utf8_lossy(&actual.stderr),
                String::from_utf8_lossy(&reference.stderr),
                "{text}"
            );
        }
    }
}

#[test]
fn wildcard_imports_from_types_in_jars_respect_scope() {
    let w = Workspace::new("member-imports");
    let lib = w.0.join("Lib.java");
    let child = w.0.join("Child.java");
    let jar = w.0.join("lib.jar");
    let classes = w.0.join("classes");
    fs::write(&lib, "package lib; public class Lib { public interface I<T>{} public interface Mid<U> extends I<java.util.List<U>>{} public class Inner{} private static class Hidden{} public static int field; }").unwrap();
    fs::write(&child, "package lib; public class Child extends Lib {}").unwrap();
    success(jdk("javac").arg("-d").arg(&classes).arg(&lib).arg(&child));
    success(
        jdk("jar")
            .arg("cf")
            .arg(&jar)
            .arg("-C")
            .arg(&classes)
            .arg("."),
    );
    let source = w.0.join("Main.java");
    for (valid, text) in [
        (
            true,
            "import lib.Lib.*; import lib.Lib.*; class Main implements Mid<String>, I<java.util.List<String>> { Inner nested; }",
        ),
        (
            true,
            "import static lib.Child.*; class Main implements Mid<String> {}",
        ),
        (false, "import lib.Lib.*; class Main { Hidden h; }"),
        (false, "import lib.Lib.*; class Main { int x = field; }"),
        (false, "import lib.Child.*; class Main { Inner n; }"),
        (false, "import lib.Child.Mid.*; class Main {}"),
        (false, "import lib.Lib.Hidden.*; class Main {}"),
    ] {
        fs::write(&source, text).unwrap();
        for (mut compiler, dest) in [
            (jdk("javac"), "jdk"),
            (Command::new(env!("CARGO_BIN_EXE_ravac")), "rust"),
        ] {
            let result = compiler
                .current_dir(&w.0)
                .arg("-cp")
                .arg(&jar)
                .args(["-d", dest])
                .arg(&source)
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                valid,
                "{compiler:?}, {text}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}

#[test]
fn signature_polymorphic_calls_target_reference_branches_as_object() {
    let source = r#"package demo;
        import java.lang.invoke.MethodHandles;
        class Main {
            public static void main(String[] args) throws Throwable {
                var object = MethodHandles.identity(Object.class);
                Object a = object.invokeExact(args.length == 0 ? "yes" : "no");
                Object b = object.invokeExact(switch (args.length) {
                    case 0 -> "zero";
                    default -> "many";
                });
                var string = MethodHandles.identity(String.class);
                String c = (String) string.invokeExact((String) (args.length == 0 ? "cast" : null));
                System.out.println(a + " " + b + " " + c);
            }
        }"#;
    assert_eq!(
        compare_program("polymorphic-branches", source),
        b"yes zero cast\n"
    );
}

#[test]
fn signature_polymorphic_calls_use_call_site_descriptors() {
    let w = Workspace::new("polymorphic-invocation");
    fs::write(
        w.0.join("Main.java"),
        r#"import java.lang.invoke.*;
class Main {
    static long value;
    static long combine(long a, int b) { return a + b; }
    static void store(long x) { value = x; }
    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodHandle add = lookup.findStatic(Main.class, "combine",
            MethodType.methodType(long.class, long.class, int.class));
        MethodHandle save = lookup.findStatic(Main.class, "store",
            MethodType.methodType(void.class, long.class));
        long r = (long) add.invokeExact(40L, args.length == 0 ? 2 : 3);
        save.invokeExact(r);
        System.out.println(value);
        VarHandle field = lookup.findStaticVarHandle(Main.class, "value", long.class);
        System.out.println((boolean) field.compareAndSet(42L, 7L));
        field.compareAndSet(7L, 9L);
        System.out.println((long) field.get());
        MethodHandle identity = MethodHandles.identity(String.class);
        System.out.println((String) identity.invokeExact("done"));
        System.out.println((Object) identity.invoke((String)null));
    }
}
"#,
    )
    .unwrap();
    for (out, mut compiler) in [
        ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ("javac", jdk("javac")),
    ] {
        fs::create_dir(w.0.join(out)).unwrap();
        success(compiler.current_dir(&w.0).args([
            "-Xlint:cast",
            "-Werror",
            "-d",
            out,
            "Main.java",
        ]));
        let result =
            success(
                jdk("java")
                    .current_dir(&w.0)
                    .args(["-Xverify:all", "-cp", out, "Main"]),
            );
        assert_eq!(result.stdout, b"42\ntrue\n9\ndone\nnull\n");
    }
}

#[test]
fn protected_constructor_calls_and_references_respect_package_access() {
    let w = Workspace::new("protected-constructors");
    fs::write(
        w.0.join("Base.java"),
        r#"package lib;
public class Base {
    public final int choice;
    protected Base() { choice = 1; }
    public Base(Object arg) { choice = 2; }
    protected Base(String arg) { choice = 3; }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
import java.util.function.Function;
import lib.Base;
class Main extends Base {
    Main() { super("arg"); }
    public static void main(String[] args) {
        Function<String,Base> make = Base::new;
        System.out.println(new Main().choice + ":" + new Base("arg").choice
            + ":" + make.apply("arg").choice + ":" + new Base() {}.choice);
    }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Bad.java"),
        r#"package demo;
import java.util.function.Supplier;
import lib.Base;
class Bad extends Base {
    void take(Supplier<Base> f) {}
    void test() {
        Base x = new Base();
        Supplier<Base> y = Base::new;
        take(Base::new);
    }
}"#,
    )
    .unwrap();
    let lib = w.0.join("lib-classes");
    fs::create_dir(&lib).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .arg("-d")
            .arg(&lib)
            .arg("Base.java"),
    );
    for binary in [false, true] {
        let mut diagnostics = Vec::new();
        for (label, mut compiler) in [
            ("javac", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(format!("{label}-{binary}"));
            fs::create_dir(&out).unwrap();
            compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d"])
                .arg(&out);
            if binary {
                compiler.arg("-classpath").arg(&lib);
            } else {
                compiler.arg("Base.java");
            }
            compiler.arg("Main.java");
            success(&mut compiler);
            let cp = env::join_paths([&out, &lib]).unwrap();
            let run = success(
                jdk("java")
                    .args(["-Xverify:all", "-cp"])
                    .arg(cp)
                    .arg("demo.Main"),
            );
            assert_eq!(run.stdout, b"3:2:2:1\n");
            let bad = compiler.arg("Bad.java").output().unwrap();
            assert_eq!(bad.status.code(), Some(1));
            assert!(!out.join("demo/Bad.class").exists());
            diagnostics.push(String::from_utf8(bad.stderr).unwrap());
        }
        assert!(diagnostics[0].ends_with("3 errors\n"));
        assert_eq!(diagnostics[0], diagnostics[1]);
    }
}

#[test]
fn signature_polymorphic_single_argument_can_match_fixed_array_parameter() {
    let source = r#"package demo;
        import java.lang.invoke.MethodHandles;
        class Main {
            static <T> T id(T x) { return x; }
            public static void main(String[] args) throws Throwable {
                var array = MethodHandles.identity(Object[].class);
                Object[] a = (Object[]) array.invokeExact(switch (args.length) { default -> null; });
                Object[] b = (Object[]) array.invokeExact(id(null));
                Object[] c = (Object[]) array.invokeExact(args.length == 0 ? new String[2] : null);
                var strings = MethodHandles.identity(String[].class);
                String[] d = (String[]) strings.invokeExact(java.util.Arrays.copyOf(args, 3));
                Object[] e = (Object[]) array.invokeExact(args.length == 0 ? args : d);
                System.out.println(a + " " + b + " " + c.length + " " + d.length + " " + e.length);
            }
        }"#;
    assert_eq!(compare_program("polymorphic-array", source), b"null null 2 3 0\n");
}

#[test]
fn signature_polymorphic_descriptors_require_strict_branch_conversions() {
    crate::common::compare_diagnostics(
        "polymorphic-strict-branches",
        &[(
            "Main.java",
            r#"import java.lang.invoke.*;
            class Main {
                Object f(MethodHandle mh, VarHandle vh, int n, boolean b) throws Throwable {
                    mh.invokeExact(switch(n) { default -> 1; });
                    mh.invokeExact(switch(n) { default -> b ? 1 : 2; }, 1);
                    vh.get(b ? 1 : "s");
                    vh.get(switch(n) { default -> { int x = 2; yield x; } });
                    mh.invokeExact(b ? 1 : null);
                    Object o = "abc";
                    mh.invokeExact(switch(o) { case String x -> b ? x.length() : null; default -> null; });
                    mh.invokeExact(o instanceof String x ? b ? x.length() : null : null);
                    return mh.invokeExact(b ? 1 : 2);
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn nested_reference_calls_in_pattern_conditionals() {
    let mut source = String::from(r#"package demo;
        import java.lang.invoke.MethodHandles;
        class Main {
            static Object identity(Object x) { return x; }
            public static void main(String[] args) throws Throwable {
                var mh = MethodHandles.identity(Object.class);
                Object o = "ok";
                Object result = "#);
    for i in 0..30 {
        let method = if i % 2 == 0 { "identity" } else { "mh.invokeExact" };
        source.push_str(&format!("{method}(o instanceof String x{i} ? "));
    }
    source.push_str("x29");
    source.push_str(&" : null)".repeat(30));
    source.push_str("; System.out.println(result); } }");
    // javac itself takes exponential time on the deeply nested form.
    let w = Workspace::new("pattern-deep-calls");
    fs::write(w.0.join("Main.java"), source).unwrap();
    success(crate::common::ravac().current_dir(&w.0).args(["-d", "out", "Main.java"]));
    assert_eq!(execute(&w.0.join("out")).stdout, b"ok\n");
}

#[test]
fn nested_primitive_overloads_and_pattern_conditionals() {
    let mut number = String::from("-42");
    let mut list = String::from("java.util.List.of(x0)");
    let mut array = String::from("x0");
    for i in 0..24 {
        number = format!("Math.abs(yes ? {number} : 0)");
        list = format!("copy(o instanceof String x{i} ? {list} : null)");
        array = format!("(o instanceof String x{i} ? new Object[]{{{array}}} : null)");
    }
    let source = format!(r#"package demo;
        class Main {{
            static java.util.List<?> copy(java.util.List<?> x) {{ return x; }}
            public static void main(String[] args) {{
                Object o = "ok";
                boolean yes = true;
                System.out.println({number});
                System.out.println({list});
                Object a = {array};
                while (a instanceof Object[] items) a = items[0];
                System.out.println(a);
            }}
        }}"#);
    let w = Workspace::new("deep-conditional-arguments");
    fs::write(w.0.join("Main.java"), source).unwrap();
    success(crate::common::ravac().current_dir(&w.0).args(["-d", "out", "Main.java"]));
    assert_eq!(execute(&w.0.join("out")).stdout, b"42\n[ok]\nok\n");
}

#[test]
fn numeric_conditionals_use_the_declared_method_result() {
    let src = r#"package demo;
        class Main {
            static Integer boxed() { return 42; }
            static <T> T id(T x) { return x; }
            static String pick(int n) { return "int"; }
            static String pick(long n) { return "long"; }
            public static void main(String[] args) {
                boolean yes = args.length == 0;
                Object a = yes ? boxed() : 1.0;
                Object b = yes ? id(42) : 1.0;
                Object c = yes ? java.util.List.of(42).get(0) : 1.0;
                System.out.println(a + " " + b + " " + c);
                System.out.println(pick(yes ? boxed() : 0));
                System.out.println(pick(yes ? boxed() : 0L));
            }
        }"#;
    compare_program("conditional-declared-method-result", src);
}

#[test]
fn nested_overloads_use_the_enclosing_pattern_bindings() {
    let mut argument = String::from("1");
    for i in 0..24 {
        argument = format!("o instanceof Integer x{i} ? Math.abs(x{i} + ({argument})) : 0");
    }
    let source = format!(r#"package demo;
        class Main {{
            public static void main(String[] args) {{
                Object o = 2;
                Object result = {argument};
                System.out.println(result);
            }}
        }}"#);
    let w = Workspace::new("deep-pattern-overloads");
    fs::write(w.0.join("Main.java"), source).unwrap();
    success(crate::common::ravac().current_dir(&w.0).args(["-d", "out", "Main.java"]));
    assert_eq!(execute(&w.0.join("out")).stdout, b"49\n");
}

#[test]
fn deferred_switch_preserves_numeric_conditional_type_during_overload_resolution() {
    compare_program(
        "deferred-switch-numeric-conditional",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static String pick(Object x) { return "Object"; }
    static String pick(Number x) { return "Number " + x; }
    static <T> T id(T x) { return x; }
    static <T> T from(Supplier<T> s) { return s.get(); }
    static String test(boolean flag) {
        return pick(id(switch (flag ? 1 : 0) {
            case 1 -> flag ? 'A' : 2L;
            default -> from(() -> 1);
        }));
    }
    public static void main(String[] args) {
        System.out.println(test(true));
        System.out.println(test(false));
    }
}"#,
    );
}
