//! Diagnostics and lint warnings compared with javac.
use crate::common::{Workspace, compare_program, execute, jdk, success};
use std::{env, fs, process::Command};

#[test]
fn constant_case_errors_match_javac() {
    let w = Workspace::new("constant-case-errors");
    let file = w.0.join("Bad.java");
    for (release, method) in [
        ("17", "void f(E e) { switch(e) { case E.A: break; } }"),
        (
            "21",
            "void f(Object o) { switch(o) { case E e -> {} case E.A -> {} default -> {} } }",
        ),
        (
            "21",
            "void f(String s) { switch(s) { case String v -> {} case \"x\" -> {} } }",
        ),
        (
            "21",
            "void f(int i) { final Integer k=3; switch(i) { case k: break; } }",
        ),
        (
            "21",
            "void f(int i) { final int k; k=3; switch(i) { case k: break; } }",
        ),
        (
            "21",
            "void f(String s) { var a=\"a\"; final String b=a+\"b\"; switch(s) { case b: break; } }",
        ),
        (
            "21",
            "void f(E e) { switch(e) { case A: break; case E.A: break; } }",
        ),
    ] {
        fs::write(&file, format!("class Bad {{ enum E {{ A,B }} {method} }}")).unwrap();
        let run = |mut cc: Command| {
            cc.args(["--release", release, "-XDrawDiagnostics"])
                .arg(&file)
                .output()
                .unwrap()
        };
        let reference = run(jdk("javac"));
        let ours = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert!(
            !reference.status.success() && !ours.status.success(),
            "{method}"
        );
        assert_eq!(
            String::from_utf8_lossy(&ours.stderr),
            String::from_utf8_lossy(&reference.stderr),
            "{method}"
        );
    }
}

#[test]
fn flow_diagnostics_distinguish_java_constants_from_known_runtime_values() {
    let w = Workspace::new("constant-flow-errors");
    let file = w.0.join("Bad.java");
    for method in [
        "int f() { if (true) return 1; }",
        "void f() { while(2 < 1) {} }",
        "void f() { for(;false;) ; }",
        "void f() { return; final int unused = 3; }",
        "int f() { int n; if (null == null) n=1; return n; }",
        "void f() { if(false) throw new java.io.IOException(); }",
    ] {
        fs::write(&file, format!("class Bad {{ {method} }}")).unwrap();
        let run = |mut cc: Command| cc.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        let reference = run(jdk("javac"));
        let ours = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert!(
            !reference.status.success() && !ours.status.success(),
            "{method}"
        );
        assert_eq!(
            String::from_utf8_lossy(&ours.stderr),
            String::from_utf8_lossy(&reference.stderr),
            "{method}"
        );
    }
}

#[test]
fn serial_lint_matches_javac_for_nested_classes_and_binary_parents() {
    let w = Workspace::new("serial-lint");
    fs::write(
        w.0.join("Parent.java"),
        "package lib; public class Parent { private Parent() {} protected Parent(int x) {} }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "21", "-d", ".", "Parent.java"]),
    );
    fs::write(
        w.0.join("Cases.java"),
        r#"import java.io.*;
class Cases extends lib.Parent implements Serializable {
    Cases() { super(1); }
    @SuppressWarnings("serial") Object quiet;
    Object[][] fields;
    void readObjectNoData(int first) throws IOException {}
    static class Nested implements Serializable {
        static final ObjectStreamField[] serialPersistentFields = null;
        static final float serialVersionUID = -1.5f;
    }
    @SuppressWarnings("serial") static class Quiet implements Serializable {
        static class Child implements Serializable {}
    }
}"#,
    )
    .unwrap();
    for options in [
        vec![],
        vec!["-Xlint:-serial"],
        vec!["-Xlint:serial,rawtypes"],
        vec!["-Xlint:serial", "-Werror"],
    ] {
        let run = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(["--release", "21", "-XDrawDiagnostics", "-cp", "."])
                .args(&options)
                .arg("Cases.java")
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stderr).unwrap())
        };
        let reference = run(jdk("javac"));
        if options.iter().any(|s| s.starts_with("-Xlint:serial")) {
            assert!(
                reference
                    .1
                    .contains("compiler.warn.serializable.missing.access.no.arg.ctor: lib.Parent")
            );
            assert!(reference.1.contains("compiler.warn.SPF.null.init"));
        } else {
            assert_eq!(reference, (Some(0), String::new()));
        }
        assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), reference);
    }
}

#[test]
fn checked_exception_diagnostics_match_javac() {
    let w = Workspace::new("catch-diagnostics");
    let declarations = r#"import java.io.*;
import java.sql.SQLException;
class Cases {
    static void read() throws EOFException {}
    static void db() throws SQLException {}
    interface SqlClose { void close() throws SQLException; }
    interface Both extends Closeable, SqlClose {}
    static void run(Both b) {}
    static class R implements Closeable {
        R() throws IOException {}
        public void close() throws IOException {}
    }
    static <E extends Exception> E make() throws E { return null; }
    void test(R existing) {
"#;
    for body in [
        "try { read(); } catch (EOFException e) {} catch (IOException e) {}",
        "try { read(); } catch (SQLException e) { db(); }",
        "try { } catch (IOException | EOFException e) {}",
        "try { try { read(); } finally { return; } } catch (IOException e) {}",
        "try (R first = existing; R second = existing) { db(); }",
        "try (existing) { }",
        "try (String wrong = \"x\") { wrong.length(); }",
        "int x = 1; try (R x = existing) { x.close(); }",
        "Both b = Cases::read;",
        "Both b = () -> read();",
        "run(existing::close);",
        "Runnable r = () -> new R();",
        "IOException e = make();",
    ] {
        fs::write(
            w.0.join("Cases.java"),
            format!("{declarations}{body}\n}}\n}}"),
        )
        .unwrap();
        let run = |mut compiler: Command| {
            let result = compiler
                .current_dir(&w.0)
                .args(["--release", "21", "-XDrawDiagnostics", "Cases.java"])
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        let reference = run(jdk("javac"));
        assert!(!reference.1.is_empty(), "{body}");
        assert_eq!(
            run(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            reference,
            "{body}"
        );
    }
}

#[test]
fn numeric_literal_errors_match_javac() {
    let w = Workspace::new("literal-diagnostics");
    fs::write(
        w.0.join("C.java"),
        r#"class C {
        double big = 0x1.ffff_ffff_ffff_f8p1023;
        float small = 0x1p-150f;
        int overflow = -2_147_483_649;
        double exponent = 0x1p+;
        int prefix = 0bL;
        double underscores = 0x_1_.0_p0_;
        double decimal = 1e9999;
        float tiny = 1e-9999f;
        double emptyHex = 0x.;
        int negativeLimit = -214748364８;
        double fraction = .\ud835\udfff;
        double both = 1_３_e_５;
        int binary = 0b_２;
        double hex = 0xＦ.Ａp３;
    }"#,
    )
    .unwrap();
    let diagnostics = |mut compiler: Command| {
        let result = compiler
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "C.java"])
            .output()
            .unwrap();
        assert!(!result.status.success());
        String::from_utf8(result.stderr).unwrap()
    };
    let expected = diagnostics(jdk("javac"));
    assert_eq!(
        diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
        expected
    );
    assert!(!w.0.join("C.class").exists());
}

#[test]
fn erased_method_clashes_match_javac_for_source_and_binary_interfaces() {
    let w = Workspace::new("erased-method-clashes");
    fs::write(
        w.0.join("Base.java"),
        r#"package p;
        import java.util.List;
        public interface Base<T> { void f(List<T> value); }"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Bad.java"),
        r#"import java.util.List;
        interface Other { void f(List<Integer> value); }
        interface Bad extends p.Base<String>, Other {}
        abstract class BadOverride implements p.Base<String> {
            public abstract void f(List<Integer> value);
        }"#,
    )
    .unwrap();
    let binary = w.0.join("lib");
    fs::create_dir(&binary).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "21", "-d", "lib", "Base.java"]),
    );
    for inputs in [
        vec!["Base.java", "Bad.java"],
        vec!["-cp", "lib", "Bad.java"],
    ] {
        let run = |mut compiler: Command| {
            let out = compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d", "."])
                .args(&inputs)
                .output()
                .unwrap();
            assert!(!out.status.success());
            String::from_utf8(out.stderr).unwrap()
        };
        let reference = run(jdk("javac"));
        assert_eq!(
            reference
                .matches("compiler.err.name.clash.same.erasure.no.override")
                .count(),
            2
        );
        assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), reference);
        assert!(!w.0.join("Bad.class").exists());
    }
    fs::write(
        w.0.join("Good.java"),
        r#"import java.util.List;
        public class Good implements p.Base<String> {
            public void f(List value) { System.out.println(value.size()); }
            public static void main(String[] args) {
                p.Base<String> b = new Good(); b.f(List.of("a","b"));
            }
        }"#,
    )
    .unwrap();
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(["-cp", "lib", "-d", "lib", "Good.java"]),
    );
    assert_eq!(
        success(
            jdk("java")
                .current_dir(&w.0)
                .args(["-Xverify:all", "-cp", "lib", "Good"])
        )
        .stdout,
        b"2\n"
    );
}

#[test]
fn inherited_return_conflicts_match_javac_for_source_and_binary_bounds() {
    let w = Workspace::new("inherited-returns");
    fs::write(
        w.0.join("Parent.java"),
        "public interface Parent<T> { T get(); }
         interface A { int f(); String g(); }
         abstract class Base implements A {}",
    )
    .unwrap();
    fs::write(
        w.0.join("Bad.java"),
        r#"interface Other<T> { T get(); }
interface Bad extends Parent<Integer>, Other<String> {}
class Bounds<T extends Parent<?> & Other<?>> {}
interface First { default int value() { return 1; } }
interface Second { int value(); }
abstract class Missing implements First, Second {}
interface B { String f(); int g(); }
interface Third { boolean f(); }
abstract class Both extends Base implements B, Third {}
interface Reverse extends B, A {}
interface X<T> { T f(T x); String g(); }
interface Y<T> { String f(T x); T g(); }
interface Mixed extends X<Number>, Y<Integer> {}"#,
    )
    .unwrap();
    fs::create_dir(w.0.join("lib")).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "21", "-d", "lib", "Parent.java"]),
    );
    for inputs in [
        vec!["Bad.java", "Parent.java"],
        vec!["-cp", "lib", "Bad.java"],
    ] {
        let run = |mut cc: Command| {
            let result = cc
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d", "."])
                .args(&inputs)
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            String::from_utf8(result.stderr).unwrap()
        };
        let expected = run(jdk("javac"));
        assert_eq!(
            expected.matches("compiler.err.types.incompatible").count(),
            6
        );
        assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), expected);
    }
}

#[test]
fn override_access_and_exceptions_match_javac_for_binary_and_source_parents() {
    let w = Workspace::new("override-contracts");
    fs::write(
        w.0.join("Parent.java"),
        r#"package lib;
public interface Parent<E extends Exception> {
    default void run() throws E {}
    default java.util.List<String> values() { return null; }
}"#,
    )
    .unwrap();
    fs::write(w.0.join("Cases.java"), r#"import java.io.IOException;
import lib.Parent;
class Base { public void run() throws Exception {} }
class Inherited extends Base implements Parent<IOException> {}
class Hidden implements Parent<IOException> { protected void run() {} }
class Static implements Parent<IOException> { public static void run() {} }
class Narrow implements Parent<IOException> { public void run() throws java.io.FileNotFoundException {} }
class Unchecked<E extends Exception> implements Parent<E> {
    @SuppressWarnings("unchecked") public void run() throws Exception {}
}
class RawResult implements Parent<IOException> {
    public java.util.List values() { return null; }
}
@SuppressWarnings("unchecked") class Suppressed<E extends Exception> implements Parent<E> {
    public void run() throws Exception {}
}
"#).unwrap();
    fs::create_dir(w.0.join("lib")).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "21", "-d", "lib", "Parent.java"]),
    );
    for inputs in [
        vec!["Cases.java", "Parent.java"],
        vec!["-cp", "lib", "Cases.java"],
    ] {
        let run = |mut compiler: Command| {
            let result = compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-Xlint:unchecked", "-d", "."])
                .args(&inputs)
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            String::from_utf8(result.stderr).unwrap()
        };
        let reference = run(jdk("javac"));
        assert!(reference.ends_with("3 errors\n2 warnings\n"), "{reference}");
        assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), reference);
    }
}

#[test]
fn members_of_inaccessible_return_types_match_javac() {
    let w = Workspace::new("hidden-return");
    fs::create_dir(w.0.join("lib")).unwrap();
    fs::write(w.0.join("lib/Api.java"), "package lib; public class Api { public static Hidden get() { return null; } public int field; } class Hidden extends Api {}").unwrap();
    for (stmt, valid) in [
        ("Object obj = lib.Api.get();", true),
        ("lib.Api.get().toString();", false),
        ("int n = lib.Api.get().field;", false),
    ] {
        fs::write(
            w.0.join("Main.java"),
            format!("class Main {{ void test() {{ {stmt} }} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let output = compiler
                .current_dir(&w.0)
                .args(["-sourcepath", ".", "-d", "out", "Main.java"])
                .output()
                .unwrap();
            assert_eq!(
                valid,
                output.status.success(),
                "{compiler:?}, {stmt}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn recursive_bounds_and_conversion_diagnostics_match_javac() {
    let w = Workspace::new("recursive-subtype");
    let source = w.0.join("Bounds.java");
    let valid = r#"class Bounds {
    static class Box<E> {}
    static class Amount<T extends Amount<T>> {}
    static class Money extends Amount<Money> {}
    static Money narrow(Amount<?> value) { return (Money) value; }
    static <X extends Box<Box<? super X>>> Box<? extends Box<? super X>> good(X x) {
        Box<Box<? super X>> exact = x;
        return exact;
    }
}"#;
    fs::write(&source, valid).unwrap();
    let compile = |mut command: Command, dir: &str| {
        command
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "-d", dir, "Bounds.java"])
            .output()
            .unwrap()
    };
    let ravac = || Command::new(env!("CARGO_BIN_EXE_ravac"));
    assert!(compile(jdk("javac"), "jdk").status.success());
    assert!(compile(ravac(), "rust").status.success());

    fs::write(
        &source,
        valid.replace(
            "        return exact;",
            "        Box<? super X> impossible = x;\n        return exact;",
        ),
    )
    .unwrap();
    let compare = || {
        let reference = compile(jdk("javac"), "invalid-jdk");
        let actual = compile(ravac(), "invalid-rust");
        assert_eq!(reference.status.code(), Some(1));
        assert_eq!(actual.status.code(), Some(1));
        assert_eq!(
            String::from_utf8(actual.stderr).unwrap(),
            String::from_utf8(reference.stderr).unwrap()
        );
        assert!(!w.0.join("invalid-rust/Bounds.class").exists());
    };
    compare();
    fs::write(
        &source,
        r#"class Bounds {
    String badField = 42;
    Bounds() {}
    Bounds(int x) {}
    Object value() { return null; }
    byte bad(int i, java.util.List<?> values) {
        int a = values.get(0);
        String b = (i + 1);
        a = value();
        return i;
    }
}"#,
    )
    .unwrap();
    compare();
}

#[test]
fn inheritance_checks_follow_qualifiers_and_binary_parents() {
    let hiding = r#"package demo; class A { public class demo {} }
class B extends demo.A { private class demo {} }
class Main extends demo.B { public static void main(String[] args) { System.out.println(1); } }"#;
    assert_eq!(compare_program("package-qualifier", hiding), b"1\n");
    let w = Workspace::new("inheritance");
    let source = w.0.join("Hierarchy.java");
    fs::write(
        &source,
        r#"
class Base<T> {}
class Node extends Base<Node> {}
interface Common {}
interface Left extends Common {}
interface Right extends Common {}
class Diamond implements Left, Right {}
class Parent {}
class Child extends Parent {}
"#,
    )
    .unwrap();
    let compile = |mut compiler: Command, args: &[&str]| {
        compiler
            .current_dir(&w.0)
            .args(args)
            .arg("Hierarchy.java")
            .output()
            .unwrap()
    };
    let ravac = || Command::new(env!("CARGO_BIN_EXE_ravac"));
    for (compiler, dest) in [(ravac(), "ours"), (jdk("javac"), "jdk")] {
        let out = compile(compiler, &["-d", dest]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for invalid in [
        "class Parent extends Child {}",
        "class Host { static class A { interface I {} } static class B extends A implements C.I {} static class C extends A implements B.I {} }",
        "class Host { static final class F<T> {} } class Bad extends Host.F<Integer> implements Host.F<String> {}",
        "class Host { void m() { class Local extends Local {} } }",
    ] {
        fs::write(&source, invalid).unwrap();
        for cp in ["jdk", "ours"] {
            let args = ["-XDrawDiagnostics", "-cp", cp, "-d", "rejected"];
            let expected = compile(jdk("javac"), &args);
            let actual = compile(ravac(), &args);
            assert_eq!(expected.status.code(), Some(1));
            assert_eq!(actual.status.code(), Some(1));
            assert_eq!(
                String::from_utf8(actual.stderr).unwrap(),
                String::from_utf8(expected.stderr).unwrap(),
                "{invalid}"
            );
            assert!(!w.0.join("rejected/Parent.class").exists());
        }
    }
}

#[test]
fn formal_bounds_and_generic_throwables_match_javac() {
    let w = Workspace::new("formal-bounds");
    let source = w.0.join("Test.java");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .unwrap();
    let cases = [
        (
            true,
            "interface I<T>{} interface L extends I<java.util.List<?>[]>{} interface R extends I<java.util.List<? extends Object>[]>{} interface Test extends L,R{}",
        ),
        (
            true,
            "class B<T extends Number>{} interface I<T>{} interface L extends I<B<? super Number>>{} interface R extends I<B<Number>>{} interface Test extends L,R{}",
        ),
        (
            false,
            "class B<T extends Number>{} interface I<T>{} interface L extends I<B<? super Integer>>{} interface R extends I<B<Integer>>{} interface Test extends L,R{}",
        ),
        (
            true,
            "interface I<T>{} interface J<T> extends I<String>{} class Test { <M> void f(){class L implements I<String>,J<M>{}} }",
        ),
        (
            true,
            "class Test<T> { interface I<T>{} class Base implements I<T> {} class Sub extends Base implements I<T> {} }",
        ),
        (
            false,
            "class Test<T> { interface I<T>{} class Base implements I<T> {} class Sub extends Base implements I<String> {} }",
        ),
        (
            true,
            "interface I<T>{} interface L extends I<java.util.List<?>>{} interface R extends I<java.util.List<? extends Object>>{} interface Test extends L,R{}",
        ),
        (
            false,
            "interface I<T>{} interface L extends I<String>{} interface R extends I<Integer>{} abstract class Test implements L,R{}",
        ),
        (false, "class Test<T extends String & Comparable<Test>> {}"),
        (
            true,
            "class Test<T extends Comparable<T>> { static class Ok extends Exception {} }",
        ),
        (
            true,
            "class Test<X> { <A extends B, B extends Comparable<A>> void m() {} static void m(int i) { class Ok extends Exception {} } }",
        ),
        (
            true,
            "class Test<X> { class Member {} <T extends Test<X>.Member> void m() {} }",
        ),
        (
            false,
            "class Test<A extends B, B extends C, C extends B, D extends D> {}",
        ),
        (
            false,
            "class Test<X> { <A extends X & Runnable, B extends Runnable & java.lang.Number> void m() {} }",
        ),
        (
            false,
            "interface I<T> {} class Test<A extends I<A> & I<A>> implements I<A>, I<A> {}",
        ),
        (
            false,
            "class Test<T> { void m() { class Local extends Exception {} } }",
        ),
        (
            false,
            "class Test<T> { Object instance = new Exception() {}; static Object shared = new Exception() {}; }",
        ),
    ];
    for (valid, text) in cases {
        fs::write(&source, text).unwrap();
        let compile = |mut compiler: Command, dest: &str| {
            compiler
                .current_dir(&w.0)
                .args([
                    "--system",
                    home,
                    "-XDrawDiagnostics",
                    "-d",
                    dest,
                    "Test.java",
                ])
                .output()
                .unwrap()
        };
        let expected = compile(jdk("javac"), "reference");
        let actual = compile(
            Command::new(env!("CARGO_BIN_EXE_ravac")),
            if valid { "ours" } else { "rejected" },
        );
        assert_eq!(expected.status.success(), valid, "{text}");
        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{text}: {}",
            String::from_utf8_lossy(&actual.stderr)
        );
        assert_eq!(
            String::from_utf8(actual.stderr).unwrap(),
            String::from_utf8(expected.stderr).unwrap(),
            "{text}"
        );
        assert!(!w.0.join("rejected/Test.class").exists());
    }
}

#[test]
fn initializer_references_match_javac() {
    let w = Workspace::new("initializer-references");
    for code in [
        "class Q { Runnable r=()->{Runnable inner=()->r.run();}; static {int x=y;} static int y; }",
        "class Q { static int x=Q.x; static final int a=Q.b,b=42; int n=this.n; }",
        "class Q { static int f=y++; static final int y=1; }",
        "enum Q {A(Q.B), B(null); Q(Q q){} }",
        "class Q { Runnable r; void f(){ final Runnable r=()->System.out.println(r); } }",
    ] {
        fs::write(w.0.join("Q.java"), code).unwrap();
        for flags in [
            &[][..],
            &["-XDuseBeforeDeclarationWarning"],
            &["--should-stop=ifNoError=ATTR"],
        ] {
            let compile = |mut cmd: Command| {
                let output = cmd
                    .current_dir(&w.0)
                    .arg("-XDrawDiagnostics")
                    .args(flags)
                    .arg("Q.java")
                    .output()
                    .unwrap();
                (
                    output.status.code(),
                    String::from_utf8(output.stderr).unwrap(),
                )
            };
            assert_eq!(
                compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
                compile(jdk("javac")),
                "{code}, {flags:?}"
            );
        }
    }

    let program = r#"package demo;
        class Main {
            static int f(boolean b) {
                int x = (b ? (x=4) : (x=7)) + x++;
                return x;
            }
            public static void main(String[] args) {
                System.out.println(f(true) + f(false));
            }
        }"#;
    assert_eq!(compare_program("local-initializer", program), b"22\n");
}

#[test]
fn captured_locals_match_javac_across_nested_scopes_and_phases() {
    let w = Workspace::new("capture-phases");
    for body in [
        "int n; if(b)n=7; else n=9; Runnable r=()->use(n); r.run();",
        "int n; Runnable r=()->use(n+n);",
        "int n=0; Runnable r=()->{use(n);n++;};",
        "int n=0; Runnable r=()->{Runnable q=new Runnable(){public void run(){use(n);}};}; n++;",
        "int n=0; Runnable r=new Runnable(){public void run(){Runnable q=()->use(n);}}; n++;",
        "int n; Runnable r=new Runnable(){public void run(){n=2;use(n);}};",
        "final int n=val(); Runnable r=()->{n++;};",
        "java.io.InputStream s=null; try(s){} s=null;",
    ] {
        fs::write(w.0.join("Probe.java"), format!("class Probe {{ static int val(){{return 1;}} static void use(int n){{System.out.println(n);}} static void test(boolean b)throws Exception{{{body}}} public static void main(String[] a)throws Exception{{test(true);}} }}")).unwrap();
        for analyze_only in [false, true] {
            let run = |label, mut compiler: Command| {
                let dest = w.0.join(label);
                let cmd = compiler
                    .current_dir(&w.0)
                    .args(["-XDrawDiagnostics", "-d"])
                    .arg(&dest);
                if analyze_only {
                    cmd.arg("--should-stop=ifNoError=ATTR");
                }
                let r = cmd.arg("Probe.java").output().unwrap();
                let stdout = (r.status.success() && !analyze_only).then(|| {
                    success(
                        jdk("java")
                            .arg("-Xverify:all")
                            .arg("-cp")
                            .arg(&dest)
                            .arg("Probe"),
                    )
                    .stdout
                });
                (
                    r.status.code(),
                    String::from_utf8(r.stderr).unwrap(),
                    stdout,
                )
            };
            assert_eq!(
                run("rust", Command::new(env!("CARGO_BIN_EXE_ravac"))),
                run("jdk", jdk("javac")),
                "{body}, analyze_only={analyze_only}"
            );
        }
    }
}

#[test]
fn unchecked_diagnostics_and_werror_match_javac() {
    let w = Workspace::new("unchecked-lint");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|s| s.trim().strip_prefix("java.home = "))
        .unwrap();
    fs::write(
        w.0.join("Example.java"),
        r#"import java.util.List;
class Example {
    static <T> void collect(T... items) {}
    void work(List raw, Object value) {
        List<String> assigned = raw;
        raw.add(value);
        @SuppressWarnings({"unchecked"}) List<String> ignored = (List<String>) value;
        List<String> cast = (List<String>) value;
        collect(cast, assigned);
        collect();
    }
    @SuppressWarnings("unchecked")
    void quiet(List raw) { raw.add("ok"); }
}"#,
    )
    .unwrap();
    for (flags, expected_success) in [
        (vec!["-Werror"], true),
        (vec!["-Xlint:unchecked"], true),
        (vec!["-Xlint:-unchecked", "-Werror"], true),
        (vec!["-Xlint:unchecked", "-Werror"], false),
        (
            vec!["-Xlint:unchecked", "-Xlint:-unchecked", "-Werror"],
            false,
        ),
    ] {
        let mut expected = None;
        for (name, mut compiler) in [
            ("jdk", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(name);
            fs::create_dir_all(&out).unwrap();
            let class = out.join("Example.class");
            fs::write(&class, b"previous").unwrap();
            let result = compiler
                .current_dir(&w.0)
                .env("JAVA_HOME", home)
                .args(["-XDrawDiagnostics", "-d", name])
                .args(&flags)
                .arg("Example.java")
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                expected_success,
                "{flags:?} {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(fs::read(class).unwrap() != b"previous", expected_success);
            if let Some(reference) = expected.as_deref() {
                assert_eq!(
                    String::from_utf8_lossy(&result.stderr),
                    reference,
                    "{flags:?}"
                );
            } else {
                expected = Some(String::from_utf8(result.stderr).unwrap());
            }
        }
    }
}

#[test]
fn deprecated_api_uses_match_javac_from_source_and_bytecode() {
    let w = Workspace::new("deprecated-uses");
    fs::write(
        w.0.join("Api.java"),
        r#"package demo;
public class Api {
    @Deprecated public static <T> T identity(T value) { return value; }
    static final boolean REMOVE = true;
    @Deprecated(forRemoval=REMOVE) public static int old = 42;
    @Deprecated public void run() {}
    public int internal() { return old; }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
class Main extends Api {
    public void run() {}
    @SuppressWarnings({"removal","deprecation"})
    static int quiet() { return Api.identity(Api.old); }
    public static void main(String[] args) {
        java.util.function.Function<String,String> f = Api::identity;
        System.out.println(f.apply("ok"));
        System.out.println(Api.old);
    }
}"#,
    )
    .unwrap();
    let lib = w.0.join("lib");
    fs::create_dir(&lib).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .arg("-d")
            .arg(&lib)
            .arg("Api.java"),
    );
    for binary in [false, true] {
        for flags in [
            &[][..],
            &["-Xlint:deprecation"],
            &["-deprecation", "-Werror"],
            &["-nowarn"],
            &["-Xlint:-removal", "-Xmaxwarns", "1"],
        ] {
            let mut reference = None;
            for (dir, mut cc) in [
                ("jdk", jdk("javac")),
                ("rust", Command::new(env!("CARGO_BIN_EXE_ravac"))),
            ] {
                let out = w.0.join(format!("{dir}-{binary}"));
                fs::create_dir_all(&out).unwrap();
                cc.current_dir(&w.0)
                    .args(["-XDrawDiagnostics", "-sourcepath", ""])
                    .args(flags)
                    .arg("-d")
                    .arg(&out);
                if binary {
                    cc.arg("-cp").arg(&lib);
                } else {
                    cc.arg("Api.java");
                }
                let result = cc.arg("Main.java").output().unwrap();
                assert_eq!(
                    result.status.success(),
                    !flags.contains(&"-Werror"),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                if flags.is_empty() {
                    let cp = env::join_paths([&out, &lib]).unwrap();
                    assert_eq!(
                        success(
                            jdk("java")
                                .args(["-Xverify:all", "-cp"])
                                .arg(cp)
                                .arg("demo.Main")
                        )
                        .stdout,
                        b"ok\n42\n"
                    );
                }
                let diagnostics = String::from_utf8(result.stderr).unwrap();
                if let Some(expected) = &reference {
                    assert_eq!(&diagnostics, expected, "binary={binary} {flags:?}");
                } else {
                    reference = Some(diagnostics);
                }
            }
        }
    }
}

#[test]
fn deprecated_doc_tags_match_javac_in_diagnostics_and_classfiles() {
    let w = Workspace::new("deprecated-doc");
    fs::write(
        w.0.join("Api.java"),
        r#"class Api {
    /** @deprecated */ int old, other;
    /*** * @deprecated**/ /** later comment */ void call() {}
    /** inline @deprecated */ int active;
    @SuppressWarnings("dep-ann") /** ignored after modifier */ int current;
    /** @deprecated */ @SuppressWarnings("dep-ann") int quiet;
    /** @deprecated */ @Deprecated int annotated;
    enum Choice { /** @deprecated */ OLD, NEW }
    record Entry(@Deprecated int value) {}
}"#,
    )
    .unwrap();
    let mut reference = Vec::new();
    for (mut compiler, dir) in [
        (jdk("javac"), "reference"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        fs::create_dir(w.0.join(dir)).unwrap();
        let result = success(compiler.current_dir(&w.0).args([
            "--release",
            "21",
            "-XDrawDiagnostics",
            "-d",
            dir,
            "Api.java",
        ]));
        if dir == "reference" {
            reference = result.stderr;
            assert_eq!(
                String::from_utf8_lossy(&reference)
                    .matches("compiler.warn.missing.deprecated.annotation")
                    .count(),
                4
            );
        } else {
            assert_eq!(result.stderr, reference);
        }
        for (class, expected) in [("Api", 5), ("Api$Choice", 1), ("Api$Entry", 2)] {
            let result = success(jdk("javap").current_dir(&w.0).args([
                "-p",
                "-v",
                "-classpath",
                dir,
                class,
            ]));
            assert_eq!(
                String::from_utf8_lossy(&result.stdout)
                    .matches("Deprecated: true")
                    .count(),
                expected
            );
        }
    }
}

#[test]
fn lint_keys_are_accepted_like_javac() {
    let w = Workspace::new("lint-keys");
    fs::write(w.0.join("Example.java"), "class Example {}").unwrap();
    let help = success(jdk("javac").arg("--help-lint"));
    let mut keys: Vec<String> = String::from_utf8_lossy(&help.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("    ")?.split_whitespace().next())
        .filter(|key| key.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
        .map(str::to_owned)
        .collect();
    keys.extend(["incubating", "output-file-clash", "no-such-key"].map(str::to_owned));
    for key in keys {
        for flag in [format!("-Xlint:{key}"), format!("-Xlint:-{key}")] {
            let run = |mut compiler: Command| {
                compiler
                    .current_dir(&w.0)
                    .args(["-d", "out", &flag, "Example.java"])
                    .output()
                    .unwrap()
                    .status
                    .success()
            };
            assert_eq!(
                run(Command::new(env!("CARGO_BIN_EXE_ravac"))),
                run(jdk("javac")),
                "{flag}"
            );
        }
    }
}

#[test]
fn strictfp_diagnostics_match_javac() {
    let w = Workspace::new("strictfp-lint");
    let valid = r#"strictfp interface Example {
    default strictfp void visible() {}
    public @SuppressWarnings({"strictfp"}) default strictfp void quiet() {}
    @SuppressWarnings("strictfp") strictfp class Nested { strictfp void quiet() {} }
}"#;
    let invalid = "abstract strictfp class Example { abstract strictfp void f(); strictfp int a; strictfp Example(){} }";
    for (source, flags, ok) in [
        (valid, &[][..], true),
        (valid, &["-Werror"], false),
        (valid, &["-Werror", "-Xlint:-strictfp"], true),
        (
            valid,
            &["-Xlint:strictfp", "-Xlint:-strictfp", "-Werror"],
            false,
        ),
        (invalid, &[], false),
        (invalid, &["-Xmaxerrs", "1"], false),
        (
            "strictfp class Example { void f() { bad(); } private abstract int g(); }",
            &[],
            false,
        ),
        ("strictfp class Example { void f(void x) {} }", &[], false),
        (
            "strictfp class Example { void f() { abstract class L { abstract strictfp void g(); } } }",
            &[],
            false,
        ),
    ] {
        fs::write(w.0.join("Example.java"), source).unwrap();
        let run = |mut compiler: Command| {
            compiler
                .current_dir(&w.0)
                .arg("-XDrawDiagnostics")
                .args(flags)
                .arg("Example.java")
                .output()
                .unwrap()
        };
        let reference = run(jdk("javac"));
        let actual = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert_eq!(reference.status.success(), ok);
        assert_eq!(actual.status.success(), ok);
        assert_eq!(
            String::from_utf8_lossy(&actual.stderr),
            String::from_utf8_lossy(&reference.stderr)
        );
    }
}

#[test]
fn assignment_errors_match_javac_at_each_source_position() {
    let w = Workspace::new("assignment-diagnostics");
    for code in [
        "class C { static final int a, b; final int c, d; }",
        "class C { final int x; C(boolean b) { try { if (b) return; } finally {} } }",
        "class C { final int x; C(boolean b) { try { if (b) { x=1; return; } } finally { x=2; } } }",
        "class C { void f(boolean b) { final int i; while (b) { if (b) i=1; else i=2; } } }",
        "class C { void f() { int i; System.out.println(i); int j=i; final int k; int l=k; k=1; } }",
        "class C { void f(final int i) { i++; } }",
        "class C { void f(boolean p) { final int x; while(p) { if(false)x=1; else x=2; } } }",
        "class C { void f(boolean p) { final int x; while(p) { if(false) { while(p) x=1; } } } }",
        "class C { boolean f(boolean p) { boolean x; return (p && (x=p)) == (p || (x=p)) && x; } }",
        "class C { int f(boolean p, Boolean b) { int x; if(p ? b : p && (x=1)>0) return x; return 0; } }",
        "class C { void f(boolean p) { final int x; assert (x=1)>0; x=2; } }",
    ] {
        fs::write(w.0.join("C.java"), code).unwrap();
        let run = |mut compiler: Command| {
            let out = compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "C.java"])
                .output()
                .unwrap();
            assert!(!out.status.success(), "{code}");
            String::from_utf8(out.stderr).unwrap()
        };
        let reference = run(jdk("javac"));
        let actual = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert_eq!(actual, reference, "{code}");
        assert!(!w.0.join("C.class").exists());
    }
}

#[test]
fn rawtypes_diagnostics_and_erased_method_references_match_javac() {
    let w = Workspace::new("rawtypes");
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
import java.util.*;
public class Main {
    interface Append<T> { void add(List<T> list, T value); }
    @SuppressWarnings("rawtypes") List quiet;
    Class<List> token;
    Class<Class<List>> nested;
    public static void main(String[] args) {
        Append<String> typed = List::add;
        Append raw = List::add;
        List<String> values = new ArrayList<>();
        typed.add(values, "first");
        raw.add(values, "second");
        System.out.println(values);
    }
}"#,
    )
    .unwrap();
    for fail in [false, true] {
        let mut outputs = Vec::new();
        for (id, mut compiler) in [
            ("reference", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(format!("{id}-{fail}"));
            fs::create_dir(&out).unwrap();
            compiler.args(["--release", "21", "-XDrawDiagnostics", "-Xlint:rawtypes"]);
            if fail {
                compiler.arg("-Werror");
            }
            let result = compiler
                .current_dir(&w.0)
                .arg("-d")
                .arg(&out)
                .arg("Main.java")
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                !fail,
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(out.join("demo/Main.class").exists(), !fail);
            if !fail {
                assert_eq!(execute(&out).stdout, b"[first, second]\n");
            }
            outputs.push(String::from_utf8(result.stderr).unwrap());
        }
        assert_eq!(outputs[0], outputs[1]);
    }
}

#[test]
fn unicode_identifier_errors_use_original_offsets() {
    let w = Workspace::new("unicode-identifier-diagnostics");
    fs::write(
        w.0.join("C.java"),
        r#"class C {
        int \ud801\ud801ab\u200dcd;
        int ab\ud834\udd00;
        int \ud834\udd7b;
    }"#,
    )
    .unwrap();
    let diagnostics = |mut cmd: Command| {
        let out = cmd
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "C.java"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(!w.0.join("C.class").exists());
        out.stderr
    };
    assert_eq!(
        diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
        diagnostics(jdk("javac"))
    );
}

#[test]
fn escaped_literals_report_lexical_errors_once() {
    let w = Workspace::new("literal-recovery");
    fs::create_dir(w.0.join("src")).unwrap();
    fs::write(w.0.join("src/Dep.java"), "class Dep {}").unwrap();
    fs::write(
        w.0.join("C.java"),
        r#"class C {
        Dep d;
        char quote = '\u0027';
        char bad = '\q';
        String multi = """
            \!
            """;
    }"#,
    )
    .unwrap();
    let diagnostics = |mut compiler: Command| {
        let output = compiler
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "--source-path", "src", "C.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(!w.0.join("C.class").exists());
        output.stderr
    };
    assert_eq!(
        diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
        diagnostics(jdk("javac"))
    );
}

#[test]
fn unresolved_types_match_javac_with_error_limit() {
    let w = Workspace::new("missing-types");
    fs::write(w.0.join("C.java"), "class C<T> {\n java.util.Absent map;\n Object field = new Missing();\n Ret m(Arg a) throws Problem { return null; }\n nowhere.near.Type x;\n}").unwrap();
    fs::write(w.0.join("D.java"), "class D extends Unknown {}").unwrap();
    for limit in ["1", "3", "0", "-1", "invalid"] {
        let output = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-Xmaxerrs", limit, "C.java", "D.java"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1));
            assert!(!w.0.join("C.class").exists());
            out.stderr
        };
        assert_eq!(
            String::from_utf8(output(Command::new(env!("CARGO_BIN_EXE_ravac")))).unwrap(),
            String::from_utf8(output(jdk("javac"))).unwrap(),
            "{limit}"
        );
    }
}

#[test]
fn cast_and_override_warnings_match_javac() {
    let w = Workspace::new("lint-cast-overrides");
    fs::write(
        w.0.join("C.java"),
        r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
interface I<T> { void call(T[] a); }
class Parent { public int hashCode() { return 1; } }
class C extends Parent implements I<String> {
    public boolean equals(Object o) { return o == this; }
    public void call(String... a) {}
    static final String KEY = "cast";
    @SuppressWarnings(KEY) static final String S = (String) "a";
    static final int N = (int) ((int) 1 + 2);
    java.util.List<?> same(java.util.List<?> a) { return (java.util.List<?>)a; }
    void m(String s) { String a = (String)s, b = (@A String)s; }
    class Local { public boolean equals(Object o) { return false; } }
}
"#,
    )
    .unwrap();
    for flags in [
        "-Xlint:cast",
        "-Xlint:overrides",
        "-Xlint:cast,overrides",
        "-Xlint:-cast,-overrides",
    ] {
        let output = |mut cmd: Command| {
            let result = cmd
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", flags, "-Werror", "C.java"])
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        assert_eq!(
            output(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            output(jdk("javac")),
            "{flags}"
        );
    }
}

#[test]
fn lint_groups_order_and_suppress_flow_diagnostics_like_javac() {
    let w = Workspace::new("lint-flow");
    fs::write(
        w.0.join("Main.java"),
        r#"class Main {
    static final int ZERO = 0;
    static int f(int n) {
        if (n == 0);
        if (n == 0); else {}
        if (n == 0) {}
        switch (n) {
            case 0:
            case 1: n++;
            case 2: break;
        }
        try { return n; } finally { return 4; }
    }
    static int q(int n) { return n / (ZERO + 0); }
    static void r(long n) { n %= 0; }
    static double d(double n) { return n / 0; }
    @SuppressWarnings({"empty", "divzero"}) static int quiet(int n) {
        if (n == 0);
        return n / 0;
    }
    public static void main(String[] args) { System.out.println(f(1)); }
}
"#,
    )
    .unwrap();
    for flags in [
        &["-Xlint"][..],
        &["-Xlint:all,-divzero"],
        &["-Xlint:-divzero,divzero"],
        &["-Xlint:divzero,-divzero"],
        &["-nowarn", "-Xlint"],
        &["-Xlint", "-Werror"],
        &["-Xlint:fallthrough,finally", "-Werror"],
    ] {
        let compile = |mut cmd: Command| {
            let result = cmd
                .current_dir(&w.0)
                .args(flags)
                .args(["-XDrawDiagnostics", "Main.java"])
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            compile(jdk("javac")),
            "{flags:?}"
        );
    }
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(["-Xlint", "Main.java"]),
    );
    assert_eq!(
        success(
            jdk("java")
                .current_dir(&w.0)
                .args(["-Xverify:all", "-cp", ".", "Main"])
        )
        .stdout,
        b"4\n"
    );
}

#[test]
fn unresolved_qualifiers_match_javac() {
    let w = Workspace::new("missing-qualifiers");
    fs::write(
        w.0.join("Bad.java"),
        r#"interface Bad<T> {
    default void test(Bad<String> other) {
        missing.call().again();
        missing.call(arg, otherMissing.call());
        try (java.lang.Object) {} try (java.lang) {} try (absent.pkg.Item.field) {}
        try (other.resource) {} try (Bad.resource) {}
        this.noValue.toString();
        int n = missing.field;
        if (noCondition) {}
    }
}
"#,
    )
    .unwrap();
    for max in ["1", "5", "100"] {
        let compile = |mut c: Command| {
            let r = c
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-Xmaxerrs", max, "Bad.java"])
                .output()
                .unwrap();
            (r.status.code(), String::from_utf8(r.stderr).unwrap())
        };
        let expected = compile(jdk("javac"));
        assert_eq!(expected.0, Some(1));
        assert_eq!(compile(Command::new(env!("CARGO_BIN_EXE_ravac"))), expected);
    }
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
class Main implements AutoCloseable {
    static final Main instance = new Main();
    public void close() { System.out.println("closed"); }
    public static void main(String[] args) {
        Main java = instance;
        try (java) { System.out.println(java.hash()); }
        try (demo.Main.instance) { System.out.println(Main.instance.hash()); }
    }
    int hash() { return 7; }
}
"#,
    )
    .unwrap();
    let build = |mut c: Command, dir: &str| {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(c.current_dir(&w.0).args(["-d", dir, "Main.java"]));
        execute(&out).stdout
    };
    let expected = build(jdk("javac"), "javac");
    assert_eq!(expected, b"7\nclosed\n7\nclosed\n");
    assert_eq!(
        build(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
        expected
    );
}

#[test]
fn resource_lint_matches_javac() {
    let w = Workspace::new("lint-try");
    fs::write(
        w.0.join("Cases.java"),
        r#"interface Generic<E extends Exception> extends AutoCloseable { void close() throws E; }
interface Broad extends Generic<Exception> {}
interface Narrow extends Generic<java.io.IOException> {}
class Cases implements AutoCloseable {
    public void close() {}
    void close(int n) {}
    void test(Broad broad, Narrow narrow) throws Exception {
        try (broad) { broad.close(); }
        try (Broad a = broad; Narrow b = narrow; Cases c = this; Cases d = this) {
            try (@SuppressWarnings("try") Cases unused = this) {}
            Runnable r = () -> c.close();
            class Local { void use() { d.close(1); } }
            Runnable s = d::close;
        }
    }
    @SuppressWarnings("try") void quiet() {
        try (Cases a = this; Cases b = this) { a.close(); }
    }
}
"#,
    )
    .unwrap();
    for flags in [
        &["-Xlint:try"][..],
        &["-Xlint:try", "-Werror"],
        &["-Xlint:all,-try"],
    ] {
        let compile = |mut cmd: Command| {
            let result = cmd
                .current_dir(&w.0)
                .args(flags)
                .args(["--release", "21", "-XDrawDiagnostics", "Cases.java"])
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            compile(jdk("javac")),
            "{flags:?}"
        );
    }
}

#[test]
fn literal_features_match_source_and_compiler_versions() {
    let w = Workspace::new("literal-features");
    for (release, member) in [
        ("8", r#"String s = "a\s";"#),
        ("8", r#"String s = "\\s";"#),
        ("8", r#"char s = '\s';"#),
        ("15", r#"String s = "a\s";"#),
        ("21", "char c = '😀';"),
    ] {
        fs::write(w.0.join("T.java"), format!("class T {{ {member} }}")).unwrap();
        let run = |mut cmd: Command| {
            let result = cmd.current_dir(&w.0)
                .args(["--release", release, "-XDrawDiagnostics", "-Xlint:-options", "T.java"])
                .output().unwrap();
            (result.status.code(), String::from_utf8(result.stderr).unwrap())
        };
        assert_eq!(run(crate::common::ravac()), run(jdk("javac")), "{member}");
    }
}
