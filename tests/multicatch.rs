mod common;

use common::compare_diagnostics;

#[test]
fn invalid_catch_alternatives_leave_the_remaining_types_available() {
    compare_diagnostics(
        "invalid-catch-alternatives",
        &[(
            "C.java",
            r#"class C {
            void test() {
                try { } catch (String text) { text.length(); text.unknown(); }
                        catch (Integer number) { number.intValue(); number.unknown(); }
                try { } catch (Integer | RuntimeException e) { e.getMessage(); e.unknown(); }
                try { } catch (String | Integer e) { e.toString(); Object field = e.value; }
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn missing_union_members_are_attributed_with_the_method_body() {
    let sources = &[
        (
            "C.java",
            r#"class C {
            void f() {
                int a = "bad";
                try {} catch (Missing | RuntimeException | Exception ex) { ex.unknown(); }
                try {} catch (RuntimeException | Exception | Missing ex) { ex.getMessage(); }
                try {} catch (Missing | Other ex) { int b = "bad"; ex.unknown(); }
                int x; int y = x;
            }
        }"#,
        ),
        ("D.java", "class D { int g() { return \"bad\"; } }"),
    ];
    for flags in [
        &[][..],
        &["--should-stop=at=PROCESS"],
        &["--should-stop=ifError=FLOW"],
        &["-XDcompilePolicy=byfile"],
        &["-XDcompilePolicy=simple"],
        &["-Xmaxerrs", "2"],
    ] {
        compare_diagnostics("missing-union-members", sources, flags);
    }
}

#[test]
fn anonymous_initializers_extend_the_constructor_throws_clause() {
    let output = common::compare_program(
        "anonymous-initializer-throws",
        r#"package demo;
        import java.io.*;
        import java.util.Arrays;
        public class Main {
            static boolean fail;
            static class Base { Base() throws IOException, ArithmeticException {} }
            static class Two {
                <A extends Exception, B extends Exception> Two(A a, B b) throws A, B {}
            }
            static int read() throws EOFException { return 1; }
            static Object make() throws Exception {
                return new Base() {
                    int value = read();
                    {
                        if (fail) throw new ReflectiveOperationException();
                        if (fail) throw new IllegalArgumentException();
                    }
                };
            }
            static void show(Object obj) {
                System.out.println(Arrays.toString(obj.getClass().getDeclaredConstructors()[0].getExceptionTypes()));
            }
            public static void main(String[] args) throws Exception {
                show(make());
                show(new Two(new EOFException(), new ClassNotFoundException()) {});
                fail = true;
                try {
                    new Object() {{ new Object() {{ if (fail) throw new EOFException(); }}; }};
                } catch (EOFException ex) { System.out.println("caught"); }
            }
        }"#,
    );
    assert_eq!(
        output,
        if common::javac_major() >= 24 {
            &b"[class java.lang.ReflectiveOperationException, class java.io.IOException]\n[class java.lang.Exception, class java.lang.Exception]\ncaught\n"[..]
        } else {
            b"[class java.io.IOException, class java.lang.ReflectiveOperationException]\n[class java.lang.Exception, class java.lang.Exception]\ncaught\n"
        }
    );
}

#[test]
fn anonymous_initializer_exceptions_are_checked_in_the_enclosing_context() {
    compare_diagnostics(
        "unchecked-initializers",
        &[(
            "C.java",
            r#"import java.io.*;
        class C {
            static boolean fail;
            static int read() throws IOException { return 1; }
            void bad() { new Object() { int value = read(); }; }
            void badNested() { new Object() {{ new Object() {{ if (fail) throw new EOFException(); }}; }}; }
            void early() { try { new Object() {{ read(); }}; } finally { return; } }
            void order() {
                read();
                new Object() {{ if (fail) throw new ClassNotFoundException(); }
                    void missing() { read(); }
                };
            }
            static <E extends Exception> void call(E e) throws E {}
            <E extends Exception> void genericScope(E e) throws E {
                new Object() {{read();}};
                new Object() {{call(e);}};
            }
            static class Base<E extends Exception> { Base() throws E {} }
            void generic() throws IOException {
                new Base<IOException>() {{ if (fail) throw new ClassNotFoundException(); }};
            }
            void genericCaught() throws IOException {
                try { new Base<IOException>() {{ if (fail) throw new ClassNotFoundException(); }}; }
                catch (ClassNotFoundException e) {}
            }
            interface Factory<E extends Throwable> { Object get() throws E; }
            <T extends Exception> Factory<T> factory(T t) {
                return () -> new Object() {{ read(); if (fail) throw t; }};
            }
            static <E extends Throwable> void run(Factory<E> f) throws E {}
            void lambda() throws IOException { run(() -> new Object() {{read();}}); }
            void caught() {
                new Object() {{ try { read(); } catch (IOException ex) {} }};
            }
            void local() throws Exception {
                class Inner { int value = read(); Inner() {} Inner(int x) throws IOException {} }
                new Inner();
            }
        }"#,
        )],
        &[],
    );
    compare_diagnostics(
        "mixed-initializer-flow",
        &[(
            "C.java",
            r#"import java.io.*;
        class C {
            static void read() throws IOException {}
            void mixed() { new Object() { int noReturn() {} static { read(); } { read(); } }; }
        }"#,
        )],
        &[],
    );
}

#[test]
fn catch_types_must_be_classes() {
    compare_diagnostics(
        "catch-types-must-be-classes",
        &[(
            "D.java",
            r#"class D extends Exception {
    void m() {
        try { } catch (int e) { }
        try { } catch (int[] e) { }
        try { } catch (String[] e) { }
        try { } catch (RuntimeException | int e) { }
    }
}"#,
        )],
        &[],
    );
    compare_diagnostics(
        "catch-generic-throwable",
        &[(
            "X.java",
            r#"public class X<T> extends RuntimeException {
    void m() {
        try { } catch (X<String> e) { } catch (X<X<String>> e) { }
    }
}"#,
        )],
        &[],
    );
}
