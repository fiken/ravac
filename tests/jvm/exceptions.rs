//! Exceptions, `finally`, resources and monitors.
use crate::common::{Workspace, compare_program, execute, jdk, success};
use std::{fs, process::Command};

#[test]
fn typed_handlers_match_javac_on_normal_throw_and_rethrow_paths() {
    let s = r#"package demo;
        import java.io.IOException;
        import java.io.FileNotFoundException;
        public class Main {
            static int mayThrow(int n) throws IOException {
                if (n == 0) throw new FileNotFoundException("file");
                if (n == 1) throw new IOException("io");
                return n;
            }
            static int run(int n) {
                try {
                    try {
                        return mayThrow(n);
                    } catch (FileNotFoundException e) {
                        System.out.println(e.getMessage());
                        throw e;
                    } catch (IOException e) {
                        System.out.println(e.getMessage());
                    }
                    return 7;
                } catch (IOException e) {
                    return 8;
                }
            }
            public static void main(String[] args) {
                System.out.println(run(0));
                System.out.println(run(1));
                System.out.println(run(2));
            }
        }"#;
    assert_eq!(compare_program("catch", s), b"file\n8\nio\n7\n2\n");
}

#[test]
fn resources_close_in_reverse_order_and_preserve_suppressed_exceptions() {
    let w = Workspace::new("resources");
    let r = w.0.join("R.java");
    let m = w.0.join("Main.java");
    fs::write(&r, r#"package demo; import java.lang.AutoCloseable; import java.io.IOException;
        class R implements AutoCloseable {
            int n; boolean fail;
            R(int n, boolean fail) { this.n=n; this.fail=fail; }
            public void close() throws IOException { System.out.println(n); if(fail) throw new IOException("close"); }
        }"#).unwrap();
    fs::write(
        &m,
        r#"package demo; import java.io.IOException; public class Main {
        static long run(boolean fail) throws IOException {
            try (R a = new R(1, fail); R b = new R(2, fail); R empty = null) {
                if(fail) throw new IOException("body");
                return 3000000000L;
            }
        }
        public static void main(String[] args) throws IOException {
            System.out.println(run(false));
            try { run(true); } catch(IOException e) {
                System.out.println(e.getMessage());
                System.out.println(e.getSuppressed().length);
            }
        }
    }"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "jdk"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&m).arg(&r));
        assert_eq!(execute(&out).stdout, b"2\n1\n3000000000\n2\n1\nbody\n2\n");
    }
}

#[test]
fn static_imports_and_multi_catch_handle_both_exception_types() {
    let src = r#"package demo;
        import java.io.IOException;
        import java.text.ParseException;
        import static java.lang.Math.abs;
        import static java.lang.Integer.MAX_VALUE;
        public class Main {
            static final int seed;
            static { try { seed=abs(-3); } catch(RuntimeException e) { throw e; } }
            static int read(boolean first) {
                try {
                    if(first) throw new IOException("io");
                    throw new ParseException("parse", 0);
                } catch (IOException | ParseException e) {
                    System.out.println(e.getMessage());
                    return seed;
                }
            }
            public static void main(String[] args) {
                System.out.println(read(true) + read(false));
                System.out.println(MAX_VALUE);
            }
        }"#;
    assert_eq!(
        compare_program("multi-catch", src),
        b"io\nparse\n6\n2147483647\n"
    );
}

#[test]
fn finally_controls_which_checked_exceptions_escape() {
    let src = r#"package demo;
        import java.io.*;
        class Main {
            static void fail() throws IOException { throw new IOException("io"); }
            static String value(boolean override) throws IOException {
                try { fail(); }
                catch (Exception e) { throw e; }
                finally { if (override) return "override"; }
                return "normal";
            }
            static String handled() {
                try { return value(false); } finally { return "handled"; }
            }
            public static void main(String[] args) throws IOException {
                System.out.println(value(true));
                try { value(false); } catch (IOException e) { System.out.println(e.getMessage()); }
                System.out.println(handled());
            }
        }"#;
    assert_eq!(
        compare_program("finally-throws", src),
        b"override\nio\nhandled\n"
    );
}

#[test]
fn inherited_resource_methods_intersect_checked_exceptions() {
    let source = r#"package demo;
        import java.io.*;
        import java.sql.SQLException;
        class Main {
            interface Close<E extends Exception> extends AutoCloseable {
                void close() throws E;
            }
            interface Sql extends AutoCloseable { void close() throws SQLException; }
            interface Both extends Close<IOException>, Sql {}
            interface Reversed extends Sql, Close<IOException> {}
            static class Resource implements Both, Reversed {
                public void close() { System.out.println("closed"); }
            }
            static void run(Both a, Reversed b) {
                try (a; b) { System.out.println("body"); }
                Runnable close = a::close;
                close.run();
            }
            public static void main(String[] args) { run(new Resource(), new Resource()); }
        }"#;
    assert_eq!(
        compare_program("inherited-resource", source),
        b"body\nclosed\nclosed\nclosed\n"
    );
}

#[test]
fn checked_exceptions_follow_the_callback_body_and_receiver_type() {
    let src = r#"package demo;
        import java.io.IOException;
        interface Task<T,E extends Exception> { T run() throws E; }
        interface Effect<E extends Exception> { void run() throws E; }
        class Main {
            static <E extends Exception,T> T read(Task<T,E> task) throws E { return task.run(); }
            static <E extends Exception> void perform(Effect<E> task) throws E { task.run(); }
            static <E extends Exception> void both(Effect<E> first, Effect<E> second) throws E {
                first.run(); second.run();
            }
            static <E extends Exception> void raise(E e) throws E { throw e; }
            static String checked() throws IOException { throw new IOException("io"); }
            static String ok() { return read(() -> "ok"); }
            static String empty() {
                return java.util.Optional.<String>empty().orElseThrow(() -> {
                    throw new IllegalStateException("empty");
                });
            }
            static String handled() {
                return read(() -> { try { return checked(); } catch(IOException e) { return e.getMessage(); } });
            }
            static String propagated() throws IOException { return read(Main::checked); }
            public static void main(String[] args) {
                System.out.println(ok());
                try { empty(); throw new AssertionError(); } catch (IllegalStateException e) {
                    if (!e.getMessage().equals("empty")) throw e;
                }
                System.out.println(handled());
                read(() -> { return null; });
                var text = read(() -> "value");
                System.out.println(text.length());
                perform(() -> System.out.println("effect"));
                try { both(() -> {}, () -> raise(new IOException("two"))); }
                catch(IOException e) { System.out.println(e.getMessage()); }
                try { propagated(); } catch (IOException e) { System.out.println(e.getMessage()); }
                try { perform(() -> { throw new IOException("block"); }); }
                catch(IOException e) { System.out.println(e.getMessage()); }
            }
        }"#;
    assert_eq!(
        compare_program("inferred-callback-throws", src),
        b"ok\nio\n5\neffect\ntwo\nio\nblock\n"
    );
    let w = Workspace::new("invalid-callback-throws");
    let file = w.0.join("Main.java");
    for body in [
        "read(Main::checked);",
        "perform(() -> { throw new IOException(); });",
        "both(() -> {}, Main::checked);",
        "Task<String,RuntimeException> f = Main::checked;",
        "Effect<RuntimeException> e = () -> { throw new IOException(); };",
    ] {
        fs::write(&file, src.replace("System.out.println(ok());", body)).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !cmd.arg("-d")
                    .arg(&w.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{body}"
            );
        }
    }
}

#[test]
fn infer_stream_types_across_callbacks_and_specialize_thrown_exceptions() {
    let src = r#"package demo;
        import java.util.function.IntFunction;
        import java.util.stream.IntStream;
        public class Main {
            static String pick(int size, IntFunction<Object> f) {
                return IntStream.range(0, size).mapToObj(f::apply)
                    .filter(item -> item instanceof String).map(String.class::cast)
                    .filter(item -> item.length() > 2).findFirst()
                    .orElseThrow(() -> new IllegalArgumentException("empty"));
            }
            public static void main(String[] args) {
                System.out.println(pick(1, i -> "found"));
                try { pick(0, i -> "unused"); }
                catch (IllegalArgumentException e) { System.out.println(e.getMessage()); }
            }
        }"#;
    assert_eq!(compare_program("stream-inference", src), b"found\nempty\n");
}

#[test]
fn anonymous_override_keeps_the_enclosing_methods_exception_type() {
    let source = r#"package demo;
        class Main {
            interface Task<E extends Exception> { void run() throws E; }
            static <X extends Exception> Task<X> fail(X exception) {
                return new Task<X>() {
                    public void run() throws X { throw exception; }
                };
            }
            public static void main(String[] args) {
                Task<java.io.IOException> task = fail(new java.io.IOException("checked"));
                try { task.run(); }
                catch (java.io.IOException expected) { System.out.println(expected.getMessage()); }
            }
        }"#;
    assert_eq!(
        compare_program("anonymous-generic-throws", source),
        b"checked\n"
    );
}

#[test]
fn finally_keeps_constant_locals_out_of_stack_maps() {
    let source = r#"package demo;
        class Main {
            static void run(int n) {
                try {
                    final long limit = 3;
                    if (n < limit) return;
                    System.out.println(limit);
                } finally {
                    int limit = n + 1;
                    if (limit > 0) System.out.println(limit);
                }
            }
            public static void main(String[] args) {
                run(0);
                run(3);
            }
        }"#;
    assert_eq!(compare_program("finally-constant", source), b"1\n3\n4\n");
}

#[test]
fn finally_runs_after_normal_return_catch_and_rethrow_paths() {
    let source = r#"package demo; class Main {
        static int sequence;
        static long run(int mode) {
            try {
                try {
                    if (mode == 1) return 12345678901L;
                    if (mode >= 2) throw new IllegalStateException("inner");
                    sequence = sequence + 1;
                } catch (IllegalStateException ex) {
                    if (mode == 2) throw ex;
                    return 3;
                } finally {
                    sequence = sequence * 10 + 4;
                    if (mode == 4) return 44;
                }
            } finally {
                sequence = sequence * 10 + 5;
            }
            return 0;
        }
        public static void main(String[] args) {
            int i = 0;
            while (i < 5) {
                sequence = 0;
                try { System.out.println(run(i)); }
                catch (RuntimeException ex) { System.out.println(ex.getMessage()); }
                System.out.println(sequence);
                i++;
            }
        }
    }"#;
    assert_eq!(
        compare_program("finally", source),
        b"0\n145\n12345678901\n45\ninner\n45\n3\n45\n44\n45\n"
    );
}

#[test]
fn synchronized_blocks_release_monitors_on_each_exit() {
    let output = compare_program(
        "monitors",
        r#"package demo;
        public class Main {
            static int calls;
            static Object lock(Object lock) { calls++; return lock; }
            static boolean use(Object a, Object b, int action) {
                synchronized (lock(a)) {
                    synchronized (lock(b)) {
                        if (action == 1) return Thread.holdsLock(a) && Thread.holdsLock(b);
                        try {
                            if (action == 2) throw new IllegalStateException();
                        } catch (IllegalStateException | Error e) { throw e; }
                    }
                    System.out.println(Thread.holdsLock(b));
                }
                return Thread.holdsLock(a);
            }
            public static void main(String[] args) {
                Object a = new Object();
                Object b = new Object();
                System.out.println(use(a,b,0));
                System.out.println(use(a,b,1));
                try { use(a,b,2); } catch (IllegalStateException e) { System.out.println(Thread.holdsLock(a)); }
                try { use(a,null,1); } catch (NullPointerException e) { System.out.println(Thread.holdsLock(a)); }
                System.out.println(calls);
            }
        }"#,
    );
    assert_eq!(output, b"false\nfalse\ntrue\nfalse\nfalse\n8\n");
}

#[test]
fn rethrow_preserves_uncaught_checked_types() {
    let src = r#"package demo;
        import java.io.IOException;
        import java.sql.SQLException;
        class Main {
            static void fail(int i) throws IOException, SQLException {
                if (i == 0) throw new IOException();
                if (i == 1) throw new SQLException();
                throw new IllegalArgumentException();
            }
            static void test(int i) throws IOException {
                try {
                    try { fail(i); } catch (SQLException e) { System.out.println("sql"); }
                } catch (Exception e) { throw e; }
            }
            public static void main(String[] args) {
                for (int i = 0; i < 3; i++) {
                    try { test(i); }
                    catch (IOException e) { System.out.println("io"); }
                    catch (RuntimeException e) { System.out.println("runtime"); }
                }
            }
        }"#;
    assert_eq!(
        compare_program("precise-rethrow", src),
        b"io\nsql\nruntime\n"
    );

    let workspace = Workspace::new("reassigned-rethrow");
    let file = workspace.0.join("Bad.java");
    fs::write(&file, "class Bad { static void f(boolean flag) { try { throw new RuntimeException(); } catch (Exception e) { if (flag) throw e; e = new Exception(); } } }").unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !compiler
                .arg("-d")
                .arg(&workspace.0)
                .arg(&file)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn inferred_resources_keep_the_concrete_type_and_close_order() {
    let source = r#"package demo;
        class Main {
            static class Resource implements AutoCloseable {
                int number;
                Resource(int n) { number = n; }
                Resource next() { return new Resource(number + 1); }
                public void close() { System.out.println(number); }
            }
            static int use() {
                try (final var a = new Resource(3); var b = a.next()) { return a.number + b.number; }
            }
            public static void main(String[] args) { System.out.println(use()); }
        }"#;
    assert_eq!(compare_program("var-resource", source), b"4\n3\n7\n");
}

#[test]
fn existing_resources_are_evaluated_once_and_must_be_effectively_final() {
    let source = r#"package demo;
        class Main {
            record R(String name) implements AutoCloseable {
                public void close() { System.out.println(name); }
            }
            final R field = new R("field");
            Main once() { System.out.println("once"); return this; }
            void run(R param) {
                R empty = null;
                R local;
                local = new R("local");
                try (local; once().field; empty; param; var last = new R("last")) {
                    System.out.println(local.name());
                }
                System.out.println(param.name());
            }
            public static void main(String[] args) { new Main().run(new R("param")); }
        }"#;
    assert_eq!(
        compare_program("existing-resource", source),
        b"once\nlocal\nlast\nparam\nfield\nlocal\nparam\n"
    );
    let w = Workspace::new("invalid-resource");
    let file = w.0.join("Main.java");
    for body in [
        "try (r) {} r = null;",
        "r = null; try (r) {}",
        "try (field) {}",
        "try (this.field) {}",
        "try ((r)) {}",
        "try (new Main()) {}",
    ] {
        fs::write(&file, format!("class Main implements AutoCloseable {{ Main field; public void close() {{}} void f(Main r) {{ {body} }} }}")).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = cmd.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!out.status.success(), "{body}");
        }
    }
}

#[test]
fn constructor_returns_apply_enclosing_finally_blocks() {
    let output = compare_program(
        "constructor-finally-assignments",
        r#"package demo;
        class Main {
            final int x, y;
            Main(boolean early) {
                try {
                    try {
                        synchronized (this) {
                            if (early) return;
                        }
                    } finally {
                        x = 4;
                    }
                } finally {
                    y = 2;
                }
            }
            public static void main(String[] args) {
                int value;
                if (true) value = new Main(true).x;
                int result = true ? (value = value + new Main(false).y) : 0;
                System.out.println(result);
                System.out.println(value);
            }
        }"#,
    );
    assert_eq!(output, b"6\n6\n");
}

#[test]
fn this_can_be_a_try_resource() {
    let source = r#"package demo;
        public class Main implements AutoCloseable {
            class In implements AutoCloseable {
                public void close() { System.out.println("in"); }
                void f() throws Exception { try (Main.this; this) { System.out.println("body"); } }
            }
            public void close() { System.out.println("outer"); }
            void g() { try (this) { System.out.println("g"); } }
            public static void main(String[] args) throws Exception {
                Main m = new Main();
                m.g();
                m.new In().f();
            }
        }"#;
    assert_eq!(
        compare_program("this-resource", source),
        b"g\nouter\nbody\nin\nouter\n"
    );
}
