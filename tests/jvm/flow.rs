//! Control flow, definite assignment and conditional evaluation.
use crate::common::{Workspace, compare_diagnostics, compare_instructions, compare_program, execute, jdk, success};
use std::{fs, process::Command};

#[test]
fn enhanced_for_converts_array_and_iterable_elements() {
    let src = r#"package demo; import java.util.*;
        class Main {
            public static void main(String[] args) {
                Integer[] boxed = {1, 2};
                int[] ints = {3};
                for (long v : boxed) System.out.println(v);
                for (Integer v : ints) System.out.println(v.intValue());
                List<Integer> list = Arrays.asList(4, null);
                try {
                    for (long v : list) System.out.println(v);
                } catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#;
    assert_eq!(
        compare_program("foreach-unboxing", src),
        b"1\n2\n3\n4\nnull\n"
    );
}

#[test]
fn enhanced_for_casts_unchecked_elements_before_entering_the_body() {
    let src = r#"package demo;
import java.util.*;
class Main {
    static int size(List<? extends ArrayList> values) {
        for (ArrayList<String> row : values) return row.size();
        return -1;
    }
    static void visit(List<? extends List> values) {
        for (List<String> row : values) System.out.println("entered");
    }
    public static void main(String[] args) {
        System.out.println(size(List.of(new ArrayList<>(List.of("a", "b")))));
        try {
            visit((List) List.of(1));
        } catch (ClassCastException expected) {
            System.out.println("cast");
        }
    }
}"#;
    assert_eq!(compare_program("foreach-unchecked-element", src), b"2\ncast\n");
}

#[test]
fn conditional_values_promote_before_boxing_and_preserve_branch_order() {
    let src = r#"package demo;
        class Main {
            long n;
            Main(boolean b, Integer v) { this(b ? v : 0, later()); }
            Main(int v, int w) { n = v + w; }
            static int later() { System.out.println("later"); return 3; }
            static String select(byte n) { return "byte"; }
            static String select(int n) { return "int"; }
            static boolean yes() { return true; }
            public static void main(String[] args) {
                var s = yes() ? null : "test";
                System.out.println(s == null);
                Number n = yes() ? 4 : 9L;
                System.out.println(n.getClass().getSimpleName());
                var small = yes() ? 2 : (byte)7;
                System.out.println(select(small));
                Integer missing = null;
                try { Object val = yes() ? missing : 1; }
                catch (NullPointerException e) { System.out.println("null"); }
                try { new Main(true, null); }
                catch (NullPointerException e) { System.out.println("null"); }
                System.out.println(new Main(false, null).n);
                Integer seven = 7;
                System.out.println("value=" + (yes() ? seven : "none"));
            }
        }"#;
    assert_eq!(
        compare_program("conditional-promotion", src),
        b"true\nLong\nbyte\nnull\nnull\nlater\n3\nvalue=7\n"
    );
}

#[test]
fn enhanced_for_checks_empty_and_nonempty_arrays() {
    let s = r#"package demo; public class Main {
        public static void main(String[] args) {
            int count = 0;
            for (String arg: args) { count = count + 1; System.out.println(arg); }
            System.out.println(count);
            if (count == 2) throw new IllegalArgumentException("two");
        }
    }"#;
    let w = Workspace::new("foreach");
    let src = w.0.join("Main.java");
    fs::write(&src, s).unwrap();
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&w.0)
            .arg(src),
    );
    for args in [vec![], vec!["a"], vec!["a", "b"]] {
        let r = jdk("java")
            .args(["-Xverify:all", "-cp"])
            .arg(&w.0)
            .arg("demo.Main")
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(r.status.success(), args.len() != 2);
        if args.len() == 2 {
            assert!(String::from_utf8_lossy(&r.stderr).contains("IllegalArgumentException: two"));
        }
        let expected = [args.join("\n"), args.len().to_string()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        assert_eq!(r.stdout, expected.as_bytes());
    }
}

#[test]
fn blank_final_field_can_be_initialized_in_a_returning_catch() {
    let source = r#"package demo; public class Main {
        final int value;
        Main(String name) {
            try { Class.forName(name); }
            catch (ClassNotFoundException e) { value = 7; return; }
            value = 11;
        }
        public static void main(String[] args) {
            System.out.println(new Main("java.lang.String").value);
            System.out.println(new Main("demo.Missing").value);
        }
    }"#;
    assert_eq!(compare_program("blank-final-catch", source), b"11\n7\n");
}

#[test]
fn blank_static_finals_are_assigned_on_every_path() {
    let s = r#"package demo; public class Main {
        static final int result;
        static int seed = seed();
        static int seed() { return 6; }
        static { int x = seed + 2; if (seed == 6) result = x; else result = 9; }
        static int snapshot = result;
        public static void main(String[] args) { System.out.println(snapshot); }
    }"#;
    assert_eq!(compare_program("static-block", s), b"8\n");
    let w = Workspace::new("invalid-static");
    let file = w.0.join("A.java");
    for body in [
        "",
        "if (cond()) f = 1;",
        "if (cond()) f = 1; f = 2;",
        "try { f = 1; } catch (RuntimeException e) { f = 2; }",
        "f = f;",
        "return;",
    ] {
        fs::write(&file, format!("class A {{ static final int f; static boolean cond() {{ return true; }} static {{ {body} }} }}")).unwrap();
        let status = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&w.0)
            .arg(&file)
            .output()
            .unwrap();
        assert!(!status.status.success(), "{body}");
    }
}

#[test]
fn blank_final_fields_are_assignable_in_loops_that_exit_after_the_write() {
    let source = r#"package demo; import java.util.*;
        public class Main {
            static final Object S;
            static { int n = 5; while (true) { if (n-- == 3) { S = "static" + n; break; } } }
            final Object g;
            { while (true) { if (hashCode() != -1) { g = "init"; break; } } }
            final Object f;
            Main(int n) { while (n-- > 0) { if (n == 3) { f = "while" + n; return; } } f = "after"; }
            Main(long n) { do { if (n == 3) { f = "do"; return; } } while (n-- > 0); f = "after"; }
            Main(List<Object> list) {
                for (Object o : list) { if (o == null) { f = "null"; return; } }
                f = list;
            }
            Main(Object[] values) {
                for (Object o : values) { if (o == null) { f = "null"; throw new IllegalStateException(); } }
                f = values.length;
            }
            Main(String s) {
                outer:
                for (;;) {
                    for (int i = 0; i < s.length(); i++) {
                        if (s.charAt(i) == 'x') { f = i; break outer; }
                    }
                    f = -1;
                    break;
                }
            }
            Main(char c) {
                while (c-- > 'a') {
                    switch (c) { case 'c': f = "switch"; return; default: }
                    try { if (c == 'b') throw new RuntimeException(); }
                    catch (RuntimeException e) { f = "catch"; return; }
                }
                f = "none";
            }
            Main(boolean c) {
                if (false) { while (c) { try { if (c) { f = 1; return; } } finally { c = false; } } }
                if (false) { while (c) { try { if (c) { f = 2; return; } } finally { } } }
                f = "dead";
            }
            public static void main(String[] args) {
                System.out.println(S);
                System.out.println(new Main(5).f + " " + new Main(2).f + " " + new Main(2).g);
                System.out.println(new Main(5L).f + " " + new Main(1L).f);
                System.out.println(new Main(Arrays.asList(1, null)).f + " " + new Main(List.of(1)).f);
                try { new Main(new Object[] { null }); } catch (IllegalStateException e) { System.out.println("thrown"); }
                System.out.println(new Main(new Object[2 - 2]).f);
                System.out.println(new Main("abxd").f + " " + new Main("abc").f);
                System.out.println(new Main('e').f + " " + new Main('c').f + " " + new Main('a').f);
                System.out.println(new Main(true).f);
            }
        }"#;
    assert_eq!(
        compare_program("blank-final-loop-exit", source),
        b"static2\nwhile3 after init\ndo after\nnull [1]\nthrown\n0\n2 -1\nswitch catch none\ndead\n"
    );
}

#[test]
fn blank_final_field_writes_that_reach_a_loop_back_edge_are_rejected() {
    let source = r#"import java.util.*;
class Bad {
    static class Repeats { final Object f; Repeats(int n) { while (n-- > 0) { f = n; } f = 0; } }
    static class Continues { final Object f; Continues(int n) { for (int i = 0; i < n; i++) { if (i == 3) { f = i; continue; } } f = 0; } }
    static class Condition { final Object f; Condition(Object o) { while ((f = o) == null) { } } }
    static class DoLoop { final Object f; DoLoop(int n) { do { f = n; } while (n-- > 0); } }
    static class Elements { final Object f; Elements(List<Object> list) { for (Object o : list) { this.f = o; } } }
    static class Switched { final Object f; Switched(int n) { while (n-- > 0) { switch (n) { case 1: f = n; break; default: } } f = 0; } }
    static class Nested { final Object f; Nested(int n) { while (n-- > 0) { while (n > 5) { f = n; break; } } f = 0; } }
    static class Labeled { final Object f; Labeled(int n) { outer: while (n-- > 0) { for (;;) { f = n; continue outer; } } f = 0; } }
    static class Finalized { final Object f; Finalized(int n) { while (n-- > 0) { try { f = n; return; } finally { n++; } } f = 0; } }
    static class Guarded { final Object f; Guarded(int n) { while (n-- > 0) { if (n == 3) { try { f = n; return; } finally { } } } f = 0; } }
    static class Caught { final Object f; Caught(int n) { for (;;) { try { f = n; return; } catch (RuntimeException e) { n++; } } } }
    static class Broken { final Object f; Broken(int n) { for (int i = 0; i < n; i++) { if (i == 3) { f = i; break; } } f = 0; } }
    static class Before { final Object f; Before(int n) { f = 0; while (n-- > 0) { if (n == 3) { f = n; return; } } } }
    static class Deferred { final Object f; Deferred(int n) { while (n-- > 0) { Runnable r = () -> { f = 1; }; return; } f = 0; } }
    static class Static { static final Object f; static { int n = 5; while (n-- > 0) { if (n == 3) { f = n; break; } } } }
    static class Initializer { final Object f; { for (int i = 0; i < 3; i++) f = i; } Initializer() { } }
    static class Updated { final Object f; Updated(int n) { for (;; f = 1) { f = n; break; } } }
    static class Tested { final Object f; Tested(Object o) { do { f = 1; break; } while ((f = o) == null); } }
    static class Exited { final Object f; Exited(int n) { for (;; f = 1) { break; } f = 2; } }
    static class Emptied { final Object f; Emptied(int n) { while (n-- > 0) { try { if (n == 3) { f = n; return; } } finally { } } f = 0; } }
    static class Within { final Object f; Within(int[] a) { for (int i = 0; i < 2; i++) { try { for (int q : a) { f = q; return; } } finally { } } f = 0; } }
    static class Outside { final Object f; Outside(int[] a) { try { for (int q : a) { if (q == 3) { f = q; return; } } } finally { } f = 0; } }
}
"#;
    let output = compare_diagnostics("blank-final-loop-repeat", &[("Bad.java", source)], &[]);
    let count = |key: &str| output.matches(key).count();
    assert_eq!(count("compiler.err.var.might.be.assigned.in.loop"), 13, "{output}");
    assert_eq!(count("compiler.err.var.might.already.be.assigned"), 8, "{output}");
    assert_eq!(count("compiler.err.var.might.not.have.been.initialized"), 4, "{output}");
}

#[test]
fn folded_branches_preserve_effects_handlers_and_local_ranges() {
    let w = Workspace::new("folded-branches");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
        public class Main {
            static int calls;
            static boolean mark(boolean b) { calls++; return b; }
            static int straight() {
                if (null == "") return 100;
                return ((2 > 1) && (null == null)) ? 7 : 0;
            }
            static int test(boolean flag, Object o) {
                @A String never;
                if (false) never = "dead";
                @A String text;
                if (flag) text = "one"; else text = "two";
                int n = text.length();
                try {
                    if (false) throw new RuntimeException();
                } catch (@A RuntimeException unused) { return -1; }
                try {
                    if (mark(flag) && true) n += ((@A String)o).length();
                } catch (@A ClassCastException expected) { n += 10; }
                finally { n += 5; }
                return n;
            }
            public static void main(String[] args) {
                System.out.println(straight() + ":" + test(false,"") + ":" + test(true,"hi")
                    + ":" + test(true,new Object()) + ":" + calls);
            }
        }"#,
    )
    .unwrap();
    for reference in [true, false] {
        let out = w.0.join(if reference { "javac" } else { "ravac" });
        fs::create_dir(&out).unwrap();
        let mut compiler = if reference {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        success(compiler.args(["-g", "-d"]).arg(&out).arg(&file));
        assert_eq!(execute(&out).stdout, b"7:8:10:18:3\n");
        let dump = String::from_utf8(
            success(
                jdk("javap")
                    .args(["-v", "-p", "-cp"])
                    .arg(&out)
                    .arg("demo.Main"),
            )
            .stdout,
        )
        .unwrap();
        let straight = dump
            .split("static int straight();")
            .nth(1)
            .unwrap()
            .split("static int test(")
            .next()
            .unwrap();
        assert!(
            !straight.contains(": if") && !straight.contains(": goto"),
            "{straight}"
        );
        let ranges: Vec<_> = dump
            .lines()
            .filter(|l| l.contains("LOCAL_VARIABLE,"))
            .collect();
        assert_eq!(ranges.len(), 1, "{dump}");
        assert!(ranges[0].contains("; start_pc="), "{ranges:?}");
        assert_eq!(
            dump.matches("EXCEPTION_PARAMETER, exception_index=0")
                .count(),
            1,
            "{dump}"
        );
        assert_eq!(dump.matches("CAST, offset=").count(), 1, "{dump}");
    }
}

#[test]
fn oversized_dead_arm_is_checked_before_compaction() {
    let w = Workspace::new("long-dead-branch");
    let file = w.0.join("Main.java");
    let head =
        "package demo; class Main { public static void main(String[] args) { int n=3; if(false) {";
    let body = "n++;".repeat(9000);
    let tail = "} System.out.println(n); } }";
    fs::write(&file, format!("{head}{body}{tail}")).unwrap();
    let mut compiler = Command::new(env!("CARGO_BIN_EXE_ravac"));
    compiler.arg("-d").arg(&w.0).arg(&file);
    success(&mut compiler);
    assert_eq!(execute(&w.0).stdout, b"3\n");
    fs::write(&file, format!("{head}{body} n = true; {tail}")).unwrap();
    assert!(!compiler.output().unwrap().status.success());
}

#[test]
fn boolean_conditions_short_circuit_left_to_right() {
    let src = r#"package demo; public class Main {
        static boolean mark(int n, boolean value) { System.out.println(n); return value; }
        public static void main(String[] args) {
            if (mark(1,false) && mark(2,true) || !mark(3,false)) System.out.println(4);
            if (!(mark(5,true) || mark(6,true)) && mark(7,true)) System.out.println(8);
            int i = 0;
            while (i < 2 && (i == 0 || mark(9,true))) i = i + 1;
            System.out.println(i);
        }
    }"#;
    assert_eq!(compare_program("short-circuit", src), b"1\n3\n4\n5\n9\n2\n");
}

#[test]
fn assignments_and_conditional_values_preserve_branch_side_effects() {
    let src = r#"package demo; public class Main {
        static int n;
        static String label(Object o) {
            String value = o instanceof String ? ((String)o) : "empty";
            return o == null ? value : value + (n = n + 1);
        }
        public static void main(String[] args) {
            System.out.println(label(null));
            System.out.println(label("x"));
            while ((n = n + 1) < 3) System.out.println(n);
        }
    }"#;
    assert_eq!(
        compare_program("conditional-values", src),
        b"empty\nx1\n2\n"
    );
}

#[test]
fn continue_advances_the_inner_loop_and_blank_locals_require_assignment() {
    let src = r#"package demo; public class Main {
        public static void main(String[] args) {
            int i = 0; int total = 0; int x;
            while ((x = i++) < 4) {
                int j = 0;
                while (++j < 4) {
                    if (j == 2) continue;
                    total = total + x + j;
                }
            }
            System.out.println(total); System.out.println(x);
        }
    }"#;
    assert_eq!(compare_program("continue", src), b"28\n4\n");
    let w = Workspace::new("unassigned");
    let path = w.0.join("A.java");
    fs::write(
        &path,
        "class A { int f(boolean b) { int x; if (b) x=1; return x; } }",
    )
    .unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        let output = compiler.arg("-d").arg(&w.0).arg(&path).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(
            message.contains("variable x might not have been initialized"),
            "{message}"
        );
    }
}

#[test]
fn blank_locals_keep_effective_finality_across_branches_and_loop_iterations() {
    let src = r#"package demo;
        import java.util.function.IntSupplier;
        class Main {
            static int run(int limit) {
                int sum = 0;
                for (int i = 0; i < limit; i++) {
                    int value;
                    if (i == 0) { value = 7; } else { value = i; }
                    IntSupplier f = () -> value;
                    sum += f.getAsInt();
                    final int twice;
                    if (i == 0) { twice = 3; } else { twice = 5; }
                    IntSupplier g = new IntSupplier() { public int getAsInt() { return twice; } };
                    sum += g.getAsInt();
                }
                int outer;
                while (true) { outer = sum; break; }
                IntSupplier read = () -> outer;
                return read.getAsInt();
            }
            static int branch(boolean b) {
                int n;
                if (b) { n = 2; IntSupplier f = () -> n; return f.getAsInt(); }
                else { n = 4; }
                return n;
            }
            public static void main(String[] args) {
                System.out.println(run(3));
                System.out.println(branch(true) + branch(false));
            }
        }"#;
    assert_eq!(compare_program("loop-capture", src), b"23\n6\n");
    let w = Workspace::new("reassigned-loop-capture");
    let file = w.0.join("Bad.java");
    for body in [
        "int n; if (b) n = 1; n = 2; IntSupplier f = () -> n;",
        "int n; do { n = 1; IntSupplier f = () -> n; } while (b);",
        "int n; do { n = 1; } while (b); IntSupplier f = () -> n;",
        "int n; try { n = 1; } catch (RuntimeException e) { n = 2; } IntSupplier f = () -> n;",
    ] {
        fs::write(&file, format!("import java.util.function.IntSupplier; class Bad {{ void use(boolean b) {{ {body} }} }}")).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!out.status.success(), "{compiler:?}: {body}");
        }
    }
}

#[test]
fn writes_in_dead_code_keep_locals_effectively_final() {
    let src = r#"package demo;
        import java.io.StringReader;
        import java.util.List;
        import java.util.function.Supplier;
        class Main {
            static final boolean DEBUG = false, ON = true;
            static void use(Object o) { System.out.print(o + " "); }
            static void run(Runnable r) { r.run(); }
            static Supplier<String> branches(String a, int p, Object o) throws Exception {
                String t;
                if (DEBUG) t = "d" + a; else t = a;
                int n = 1;
                if (DEBUG) n = 2;
                if (DEBUG) { n++; if (DEBUG) n += 3; }
                if (DEBUG) { if (p > 0) n = 4; else n = 5; }
                boolean b = DEBUG && (n = 6) > 0 || ON || (n = 7) > 0;
                int v = ON ? 0 : (n = 8);
                assert ON : "" + (n = 9);
                if (DEBUG) p = 10;
                int late;
                late = 11;
                if (!ON) late = 12;
                final int fin;
                fin = 13;
                if (DEBUG) fin = 14;
                StringReader r = new StringReader("x");
                if (DEBUG) r = null;
                try (r) { use((char) r.read()); }
                if (o instanceof String s) {
                    if (DEBUG) s = "";
                    run(() -> use(s));
                }
                try { throw new IllegalStateException("e"); } catch (RuntimeException e) {
                    if (DEBUG) e = null;
                    run(() -> use(e.getMessage()));
                }
                switch (o) {
                    case String s when s.length() == n -> use("guard");
                    default -> use(late + fin);
                }
                class Local { int sum() { return n + p + v; } }
                Object anonymous = new Object() { public String toString() { return t + b + new Local().sum(); } };
                return () -> t + n + p + anonymous;
            }
            static void regions(int[] xs, List<String> names, int p) {
                int n = 1;
                for (int x : xs) { if (DEBUG) n = x; }
                for (String name : names) { if (ON) continue; n = 2; }
                for (int i = 0; i < 2; i++) { if (DEBUG) n = i; }
                int k = 0;
                while (k < 2) { if (DEBUG) n--; k++; }
                do { if (DEBUG) n = 3; } while (k++ < 3);
                try { if (DEBUG) n = 4; } finally { if (DEBUG) n = 5; }
                switch (p) { case 1: if (DEBUG) n = 6; break; default: }
                int blank;
                for (int i = 0; i < 2; i++) { if (DEBUG) { blank = i; run(() -> use(blank)); } }
                blank = 7;
                int caught;
                try { if (DEBUG) caught = 8; throw new IllegalStateException(); } catch (RuntimeException e) { caught = 9; }
                Runnable read = () -> use(n + blank + caught);
                read.run();
                if (ON) return;
                n = 10;
            }
            public static void main(String[] args) throws Exception {
                System.out.println(branches("a", 1, "s").get());
                System.out.println(branches("b", 2, 3).get());
                regions(new int[] {4, 5}, List.of("x"), 1);
                System.out.println();
            }
        }"#;
    assert_eq!(
        compare_program("dead-code-writes", src),
        b"x s e guard a11atrue2\nx e 24 b12btrue3\n17 \n"
    );
    let bad = r#"class Bad {
            static final boolean DEBUG = false, ON = true;
            static void use(Object o) { }
            static void run(Runnable r) { }
            void deadBeforeLive() { int t; if (DEBUG) t = 1; t = 2; run(() -> use(t)); }
            void twiceInOneRegion() { int t = 1; if (DEBUG) { t = 2; t++; } run(() -> use(t)); }
            void loopInDeadCode(boolean c) { int t = 1; if (DEBUG) { while (c) { t = 2; } } run(() -> use(t)); }
            void liveWriteRepeats() { int t; while (true) { if (DEBUG) t = 1; else { t = 2; break; } } run(() -> use(t)); }
            void afterForEach(int[] xs) { int t; for (int x : xs) { if (DEBUG) t = 1; } t = 2; run(() -> use(t)); }
            void afterBreak(boolean c) { int t; while (c) { if (c) break; if (DEBUG) t = 1; } t = 2; run(() -> use(t)); }
            void afterLabeledBreak(boolean c) { int t; L: { while (c) { if (c) break L; if (DEBUG) t = 1; } } t = 2; run(() -> use(t)); }
            void afterContinue(int[] xs) { int t; a: for (int x : xs) { while (x > 0) { if (x > 1) continue a; if (DEBUG) t = 1; } } t = 2; run(() -> use(t)); }
            void rightSide() { int t; t = ON ? 2 : (t = 3); run(() -> use(t)); }
            void ownInitializer() { int t = DEBUG ? (t = 3) : 2; run(() -> use(t)); }
            void rightSideInDeadCode() { int t = 1; if (DEBUG) { t = DEBUG ? (t = 3) : 2; } run(() -> use(t)); }
            void compoundInDeadCode() { int t = 1; if (DEBUG) { t += DEBUG ? (t = 3) : 2; } run(() -> use(t)); }
            void declaredInDeadCode() { if (DEBUG) { int t = 1; t = 2; run(() -> use(t)); } }
            void caughtInDeadCode() { if (DEBUG) { try { use(0); } catch (RuntimeException e) { e = null; run(() -> use(e)); } } }
            void writtenByLambda() { int t = 1; run(() -> { if (DEBUG) t = 2; }); }
            void onlyDeadWrite() { int t; if (DEBUG) t = 1; run(() -> use(t)); }
            void finalDeadBeforeLive() { final int t; if (DEBUG) t = 1; t = 2; }
            void finalAfterForEach(int[] xs) { final int t; for (int x : xs) { if (DEBUG) t = 1; } t = 2; }
            void unreachableLoop() { int t = 1; while (DEBUG) { t = 2; } run(() -> use(t)); }
            void unreachableWrite(boolean c) { int t = 1; Runnable r = () -> use(t); if (c) { return; t = 2; } }
        }"#;
    let errors = compare_diagnostics("dead-code-writes-rejected", &[("Bad.java", bad)], &[]);
    assert_eq!(errors.lines().count(), 21, "{errors}");
}

#[test]
fn loop_exits_run_enclosing_cleanup_in_order() {
    compare_program(
        "cleanup-loop-exits",
        r#"package demo;
        class Main {
            static String log = "";
            record Resource(String name, boolean fail) implements AutoCloseable {
                public void close() { log += name; if (fail) throw new IllegalStateException(); }
            }
            static int run(int mode) {
                outer: for (int i = 0; i < 3; i++) {
                    synchronized (Main.class) {
                        try (var a = new Resource("a", false); var b = new Resource("b", mode == 3)) {
                            for (int j = 0; j < 2; j++) {
                                try {
                                    log += i;
                                    if (i == 0) continue outer;
                                    if (mode == 0) break;
                                    if (mode == 1) break outer;
                                    return 7;
                                } finally { log += "f"; }
                            }
                            log += "n";
                        } catch (IllegalStateException e) { log += "x"; }
                    }
                }
                return 9;
            }
            static int override() {
                while (true) { try { break; } finally { return 11; } }
            }
            public static void main(String[] args) {
                for (int mode = 0; mode < 4; mode++) {
                    log = "";
                    System.out.println(run(mode));
                    System.out.println(log);
                }
                System.out.println(override());
            }
        }"#,
    );
}

#[test]
fn inferred_loop_variables_and_nested_breaks_match_javac() {
    let source = r#"package demo;
        import java.util.List;
        class Main {
            static long twice(long n) { return n + n; }
            public static void main(String[] args) {
                var items = List.of("abc", "first", "last");
                var sum = 0;
                for (var item : items) {
                    switch (item) {
                        case "abc": if (sum == 0) break; return;
                        default: sum += item.length();
                    }
                    if (sum > 0) break;
                }
                int[] numbers = { 3, 4 };
                for (var n : numbers) sum += n;
                var boxed = Long.valueOf(sum);
                System.out.println(twice(boxed == null ? 0 : boxed));
            }
        }"#;
    assert_eq!(compare_program("inferred-loop-break", source), b"24\n");
}

#[test]
fn final_locals_follow_assignment_and_scope_rules() {
    let source = r#"package demo; class Main {
        static int choose(boolean b) {
            final int n;
            if (b) n = 1; else n = 2;
            final var numbers = new int[]{n,3};
            int sum = 0;
            for (final int i : numbers) { final int value; value = i; sum += value; }
            { final int value = 4; sum += value; }
            { int value = 5; value++; sum += value; }
            return sum;
        }
        public static void main(String[] a) { System.out.println(choose(false)); }
    }"#;
    assert_eq!(compare_program("final-locals", source), b"15\n");
    let w = Workspace::new("invalid-final-local");
    let file = w.0.join("Bad.java");
    for body in [
        "final var x = 1; x++;",
        "final int x; if (b) x = 1; x = 2;",
        "final int x; try { x = 1; } catch (RuntimeException e) { x = 2; }",
        "for (final int x : new int[]{3}) { x += 1; }",
    ] {
        fs::write(
            &file,
            format!("class Bad {{ void f(boolean b) {{ {body} }} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let r = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!r.status.success(), "{body}");
        }
    }
}

#[test]
fn conditional_array_index_evaluates_receiver_once_before_index() {
    let src = r#"package demo;
        class Main {
            static int[] values = {11, 22};
            static int[] array() { System.out.println("array"); return values; }
            static boolean select(int n) { System.out.println(n); return n < 0; }
            public static void main(String[] args) {
                int first = array()[select(-1) ? 1 : 0];
                array()[select(0) ? 1 : 0] = first + 5;
                System.out.println(values[0]);
            }
        }"#;
    assert_eq!(
        compare_program("conditional-index", src),
        b"array\n-1\narray\n0\n27\n"
    );
}

#[test]
fn labeled_jumps_target_the_named_loop_or_block() {
    let source = r#"package demo;
        class Main {
            public static void main(String[] args) {
                StringBuilder ids = new StringBuilder();
                outer: for (char c : "abc".toCharArray()) {
                    for (char skip : "bx".toCharArray()) {
                        if (c == skip) continue outer;
                    }
                    ids.append(c);
                }
                int i = 0;
                done: {
                    again: do {
                        for (int j = 0; j < 4; j++) {
                            if (++i < 3) continue again;
                            break done;
                        }
                    } while (i < 5);
                    ids.append("wrong");
                }
                System.out.println(ids.toString() + i);
            }
        }"#;
    assert_eq!(compare_program("labeled-jumps", source), b"ac3\n");
    let w = Workspace::new("invalid-label");
    let file = w.0.join("Main.java");
    for stmt in [
        "block: { while (true) continue block; }",
        "repeat: { repeat: while (true) break; }",
        "while (true) break missing;",
    ] {
        fs::write(&file, format!("class Main {{ void run() {{ {stmt} }} }}")).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !cmd.arg("-d")
                    .arg(&w.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{stmt}"
            );
        }
    }
}

#[test]
fn assertions_follow_jvm_flags_and_evaluate_details_only_on_failure() {
    let w = Workspace::new("assert-status");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        class Main {
            static int count;
            static class Nested {
                static void check(Object o) {
                    assert ++count > 0 : ++count;
                    assert !(o instanceof String) : ((String) o).length();
                    assert false : new IllegalArgumentException("detail");
                }
            }
            static void test(Object o) {
                try { Nested.check(o); }
                catch (AssertionError err) {
                    System.out.println(err.getMessage());
                    System.out.println(err.getCause() != null);
                }
            }
            public static void main(String[] args) {
                test("abc");
                Main.class.getClassLoader().setDefaultAssertionStatus(false);
                test(null);
                System.out.println(count);
            }
        }"#,
    )
    .unwrap();
    for (compiler, dir) in [
        (jdk("javac"), "javac"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        let mut compiler = compiler;
        success(compiler.arg("-d").arg(&out).arg(&file));
        for (flag, expected) in [
            ("-da", "0\n"),
            ("-ea:demo.Main$Nested", "0\n"),
            (
                "-ea:demo.Main",
                "3\nfalse\njava.lang.IllegalArgumentException: detail\ntrue\n2\n",
            ),
            (
                "-ea",
                "3\nfalse\njava.lang.IllegalArgumentException: detail\ntrue\n2\n",
            ),
        ] {
            let result = success(
                jdk("java")
                    .args([flag, "-Xverify:all", "-cp"])
                    .arg(&out)
                    .arg("demo.Main"),
            );
            assert_eq!(result.stdout, expected.as_bytes(), "{dir} {flag}");
        }
    }
}

#[test]
fn do_while_conditions_run_after_the_body_and_continue() {
    let source = r#"package demo;
        class Main {
            static int tests;
            static boolean again(int i) { tests++; return i < 4; }
            static int count() {
                int i=0, sum;
                do {
                    i++;
                    sum = i * 2;
                    if (i == 1) continue;
                    if (i == 3) break;
                } while (again(i));
                return sum;
            }
            static int once() { int v; do v=7; while(false); return v; }
            static int spin() { int i=0; do { if (++i == 4) return i; } while(true); }
            static int matched(Object o) {
                do { o = o.toString(); } while (!(o instanceof String s));
                return s.length();
            }
            public static void main(String[] args) {
                System.out.println(count()); System.out.println(tests);
                System.out.println(once()); System.out.println(spin()); System.out.println(matched("okay"));
            }
        }"#;
    assert_eq!(compare_program("do-while", source), b"6\n2\n7\n4\n4\n");
}

#[test]
fn array_stores_preserve_order_across_branches() {
    let src = r#"package demo; class Main {
        static String order = "";
        static long[] array(boolean missing) { order += "a"; return missing ? null : new long[1]; }
        static int index() { order += "i"; return 0; }
        static long value() { order += "v"; return 19L; }
        static long write(boolean yes, boolean missing) {
            return array(missing)[index()] = yes ? value() : 11L;
        }
        public static void main(String[] args) {
            System.out.println(write(true, false));
            try { write(true, true); } catch (NullPointerException e) { System.out.println(order); }
            double[][] m = {{args.length == 0 ? 3.5 : 4}, {switch (args.length) { default -> 5.5; }}};
            System.out.println(m[0][0] + m[1][0]);
        }
    }"#;
    assert_eq!(
        compare_program("array-store-branches", src),
        b"19\naivaiv\n9.0\n"
    );
}

#[test]
fn constant_true_loops_only_fall_through_on_break() {
    let source = r#"package demo; class Main {
        static final boolean ALWAYS = true;
        static int scan(int n) { while (true) { if (--n == 0) return 7; } }
        static int skip(int i) { for (; ALWAYS; i++) { if (i < 3) continue; return i; } }
        static int stop(boolean b) {
            final int x;
            while (ALWAYS) { if (b) { x = 4; break; } return 8; }
            return x;
        }
        public static void main(String[] args) {
            System.out.println(scan(2) + skip(1) + stop(true) + stop(false));
        }
    }"#;
    assert_eq!(compare_program("constant-true-loop", source), b"22\n");
    let w = Workspace::new("missing-loop-return");
    let file = w.0.join("Bad.java");
    for body in [
        "while (true) { if (b) break; }",
        "final int x; while (b) { x = 1; continue; } return 0;",
        "final int x; for (; b; x = 2) { } return 0;",
        "final int x; do { x = 1; } while (b); return x;",
    ] {
        fs::write(
            &file,
            format!("class Bad {{ int run(boolean b) {{ {body} }} }}"),
        )
        .unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = cmd.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{cmd:?} accepted {body}");
        }
    }
}

#[test]
fn boolean_branches_preserve_assignment_and_short_circuit_effects() {
    let output = compare_program(
        "boolean-flow",
        r#"package demo;
        class Main {
            static int calls;
            static boolean flag(boolean p) { calls++; return p; }
            static int run(boolean p) {
                int x;
                if (flag(p) ? flag(p) && (x=3)>0 : false) return x;
                while (flag(p) || (x=4)<0) {}
                return x;
            }
            static int loop(boolean p) {
                final int x;
                final int skipped;
                for (int n=0; n<2; n++) if (true == false) skipped=0;
                if (!(1L < 2 && "a" != "b")) return skipped;
                while (p) { x=5; return x; }
                x=6;
                return x;
            }
            static int assertion(boolean p) {
                final int x;
                assert p : (x=9);
                x=7;
                return x;
            }
            public static void main(String[] args) {
                System.out.println(run(true) + run(false));
                System.out.println(calls);
                System.out.println(loop(true) + loop(false) + assertion(true));
            }
        }"#,
    );
    assert_eq!(output, b"7\n4\n18\n");
}

#[test]
fn finalizers_ignore_assignments_in_dead_code_that_leaves_the_try() {
    let output = compare_program(
        "dead-exit-assignments",
        r#"package demo;
        class Main {
            static boolean yields(int i, boolean b) {
                final int x;
                return switch (i) {
                    default -> {
                        try {
                            yield false ? switch (i) { default -> { yield b && (x = i) > 0; } } : b;
                        } finally { x = 4; System.out.println(x); }
                    }
                };
            }
            static void breaks(int i) {
                final int x;
                done: { try { if (false) { x = i; break done; } } finally { x = 5; } System.out.println(x); }
            }
            public static void main(String[] args) { System.out.println(yields(1, true)); breaks(2); }
        }"#,
    );
    assert_eq!(output, b"4\ntrue\n5\n");
    let live = "class T { void f(int i, boolean b) { final int x; done: { try { if (b) { x = i; break done; } } finally { b = false; } return; } x = 5; } }";
    let raw = compare_diagnostics("live-exit-assignment", &[("T.java", live)], &[]);
    assert!(raw.contains("var.might.already.be.assigned"), "{raw}");
}

#[test]
fn a_try_with_only_dropped_code_before_its_exit_keeps_the_handler() {
    let source = r#"package demo;
class Main {
    static int c;
    static void f(boolean b) {
        done: { try { if (false) c = 1; break done; } finally { c = 4; } }
        done: { try { int y; break done; } catch (Error e) { c = 2; } }
        try { int y; if (false) c = 1; } catch (Error e) { c = 3; }
    }
    public static void main(String[] args) { f(true); System.out.println(c); }
}"#;
    compare_instructions("dropped-try-code", source, &["demo.Main"]);
}

#[test]
fn conditionals_as_conditions_unbox_and_jump_like_javac() {
    let source = r#"package demo;
class Main {
    static int c;
    static Boolean F = true;
    static <A> A id(A a) { return a; }
    static void operands(boolean b) {
        if (!(b ? F : F)) c++;
        if ((b ? id(b) : id(!b)) && b) c++;
        if (!(b ? id(b) : null)) c++;
        if (!(b ? (c > 1 ? id(b) : c > 2) : id(b))) c++;
        if (!switch (c) { case 1 -> id(b); default -> F; }) c++;
        if (!switch (c) { case 1 -> b ? id(b) : F; default -> { yield b ? id(!b) : b; } }) c++;
        if (b ? F : F) c++;
        if (b ? id(b) : id(!b)) c++;
    }
    static <B extends Boolean> void variable(B x, B y) { if (!(c > 1 ? x : y)) c++; }
    static int jumps(boolean b) {
        int x;
        do c++; while (b ? c < 9 : c < 5);
        do { c++; if (c > 90) return 0; } while (!(b ? c > 20 && (x = c) > 0 : false));
        assert b ? c > 1 : c > 2;
        do c++; while (b ? false : false);
        if (!(b ? c > 1 : c > 2) || b) c += 3;
        return x + c;
    }
    public static void main(String[] args) {
        operands(true); operands(false == args.length > 0);
        variable(true, false);
        System.out.println(c + " " + jumps(true) + " " + jumps(false));
    }
}"#;
    compare_instructions("conditional-conditions", source, &["demo.Main"]);
}

#[test]
fn a_settled_condition_leaves_only_one_arm_of_a_condition() {
    let source = r#"package demo;
class Main {
    static int c;
    static void f(boolean b) {
        if (!((b || true) ? c > 3 : c > 4)) c += 3;
        if (!((b && false) ? c > 3 : c > 4)) c += 5;
        if (!(switch (c) { case 1 -> true; default -> true; } ? c > 9 : c > 20)) c += 7;
        if (!((b ? true : true) ? c > 30 : c > 4)) c += 9;
        if (!((true ? true : c < 3) ? c > 40 || c < 9 : b)) c += 11;
        if (true ? null != null : b) c += 13;
    }
    public static void main(String[] args) { f(true); f(false); System.out.println(c); }
}"#;
    compare_instructions("settled-conditions", source, &["demo.Main"]);
}

#[test]
fn a_resource_with_only_dropped_code_in_its_body_has_no_handler() {
    let source = r#"package demo;
class Main {
    static int c;
    static void f(AutoCloseable r) throws Exception {
        try (AutoCloseable a = r) { if (false) c = 1; }
        try (AutoCloseable a = r) { int y; }
        try (AutoCloseable a = r) { assert true; }
        done: { try (AutoCloseable a = r) { if (false) c = 1; break done; } }
        c += 50;
    }
    static int g(AutoCloseable r) throws Exception { try (AutoCloseable a = r) { int y; return c; } }
    public static void main(String[] args) throws Exception {
        f(null); f(() -> c++); System.out.println(c + " " + g(() -> c++) + " " + c);
    }
}"#;
    compare_instructions("dropped-resource-body", source, &["demo.Main"]);
}

#[test]
fn a_finally_after_a_body_with_only_dropped_code_fixes_its_end() {
    let source = r#"package demo;
class Main {
    static int c;
    static void f(boolean b) {
        while (c < 9) { c++; try { int y; } finally { if (b) continue; } }
        while (c < 20) { c++; try { if (false) c = 1; } finally { if (c > 15) break; } }
        while (c < 30) { c++; try { } finally { if (b) continue; } }
    }
    public static void main(String[] args) { f(true); f(false); System.out.println(c); }
}"#;
    compare_instructions("dropped-finally-body", source, &["demo.Main"]);
}

#[test]
fn a_dropped_operand_is_still_checked() {
    let error = |name: &str, operand: &str, after: &str| {
        let source = format!(
            "class Main {{ static boolean th() throws Exception {{ return true; }}
    static void f(boolean b) {{ int y; final int w; int z = 4; boolean q = {operand} && b; {after} }} }}"
        );
        compare_diagnostics(name, &[("Main.java", &source)], &["-XDrawDiagnostics"])
    };
    for (operand, after, key) in [
        ("(true ? true : nope)", "", "cant.resolve"),
        ("(null == null || nope)", "", "cant.resolve"),
        ("(true ? true : 5)", "", "operator.cant.be.applied.1"),
        ("(null == null ? true : y > 0)", "", "var.might.not.have.been.initialized"),
        ("(null == null ? true : th())", "", "unreported.exception"),
        ("(null == null ? true : (w = 1) > 0)", "w = 2;", "var.might.already.be.assigned"),
        (
            "(null == null ? true : (z = 1) > 0)",
            "Runnable r = () -> System.out.println(z);",
            "cant.ref.non.effectively.final.var",
        ),
    ] {
        let output = error("dropped-operand-errors", operand, after);
        assert!(output.contains(key), "{operand}: {output}");
    }
}

#[test]
fn a_dropped_operand_may_declare_classes_and_lambdas() {
    let source = r#"package demo;
import java.util.function.BooleanSupplier;
class Main {
    static final String K = "k";
    static int c;
    static boolean get(BooleanSupplier s) { return s.getAsBoolean(); }
    static void f(boolean b) {
        boolean q = (true ? true : new Object() { boolean f() { return b; } }.f()) && b;
        q |= (true ? K == "k" : get(() -> b)) && null == null;
        q ^= (null == null ? false : get(() -> !b)) || b;
        c++;
        System.out.println(q + " " + c);
    }
    public static void main(String[] args) { f(true); f(false); }
}"#;
    assert_eq!(compare_program("dropped-operand-classes", source), b"false 1\ntrue 2\n");
    compare_instructions("dropped-operand-code", source, &["demo.Main"]);
}

#[test]
fn a_conditional_keeps_an_arm_that_declares_a_class_like_lower() {
    let source = r#"package demo;
class Main {
    static int c;
    static void f(boolean b) {
        if (true ? null == null : new Object() { boolean f() { return b; } }.f()) c++; else c--;
        if (null == null ? b : new Object() { boolean f() { return b; } }.f()) c++; else c--;
        if ((true || b) ? b : new Object() { boolean f() { return b; } }.f()) c++;
        if (!((true || b) ? b : new Object() { boolean f() { return b; } }.f())) c++;
    }
    public static void main(String[] args) { f(true); System.out.println(c); }
}"#;
    compare_instructions("conditional-class-arm", source, &["demo.Main"]);
}
