mod common;

use common::*;
use std::{fs, path::Path, process::Command};

#[test]
fn conditional_arms_keep_the_stack_below_nested_switches() {
    compare_program(
        "conditional-switch-stack",
        r#"package demo;
        public class Main {
            static int seen;
            static int sum(int x, int y) { return x + y; }
            static int value(int k) {
                return sum(100, k > 0
                    ? sum(20, k == 1
                        ? switch (k) { default -> { try { yield 1; } finally { seen++; } } }
                        : 2)
                    : switch (k) { default -> { try { yield 3; } finally { seen += 10; } } });
            }
            public static void main(String[] args) {
                for (int k = 0; k < 3; k++) System.out.println(value(k) + ":" + seen);
            }
        }"#,
    );
}

#[test]
fn primitive_switch_constants_patterns_and_preview_match_jdk25() {
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 25")
    {
        return;
    }
    let work = Workspace::new("primitive-switch");
    let source = r#"class Main {
    static int calls;
    static long next() { calls++; return 16777217L; }
    static int floating(double d) {
        return switch (d) { case Double.NaN -> 0; case -0.0 -> 1; case 0.0 -> 2; default -> 3; };
    }
    static int integral() {
        return switch (next()) { case float f -> -2; case long n -> (int)n; };
    }
    static int boxed(Boolean b) {
        return switch (b) { case null -> -1; case false -> 0; case true -> 1; };
    }
    static int widened(Integer n) { return switch (n) { case double d -> (int)d; }; }
    public static void main(String[] args) {
        System.out.println(floating(Double.NaN) + ":" + floating(-0.0) + ":" + floating(0.0));
        System.out.println(integral() + ":" + calls + ":" + widened(42));
        System.out.println(boxed(null) + ":" + boxed(false) + ":" + boxed(true));
    }
}"#;
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    let options = ["--enable-preview", "--release", "25"];
    for (mut compiler, out) in [(jdk("javac"), "javac"), (ravac(), "ravac")] {
        success(
            compiler
                .current_dir(&work.0)
                .args(options)
                .args(["-d", out, "Main.java"]),
        );
        let class = std::fs::read(work.0.join(out).join("Main.class")).unwrap();
        assert_eq!(&class[4..8], &[255, 255, 0, 69]);
        assert_eq!(
            success(jdk("java").current_dir(&work.0).args([
                "--enable-preview",
                "-Xverify:all",
                "-cp",
                out,
                "Main"
            ]))
            .stdout,
            b"0:1:2\n16777217:1:42\n-1:0:1\n"
        );
    }
    let sources = [(
        "Check.java",
        "class Check { int f(Integer n) { return switch(n) { case double v -> 1; }; } }",
    )];
    compare_diagnostics(
        "switch-preview-warnings",
        &sources,
        &[
            "--enable-preview",
            "--release",
            "25",
            "-Xlint:preview",
            "-Werror",
        ],
    );
    compare_diagnostics("switch-preview-disabled", &sources, &["--release", "21"]);
}

#[test]
fn jumps_out_of_switch_expressions_report_like_javac() {
    compare_diagnostics(
        "switch-jumps",
        &[(
            "Bad.java",
            r#"class Bad {
            String t(int i, int j) {
                loop: while (true) {
                    outer: switch (i) {
                        case 0:
                            return switch (j) {
                                case 1: break outer;
                                case 2: return "x";
                                case 3: continue;
                                case 4: continue loop;
                                case 5: continue missing;
                                default: yield "d";
                            };
                        case 1:
                            yield "1" + undefined;
                    }
                }
            }
            void header(int x) {
                head: while (switch (x) { default -> { continue head; } }) {}
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn break_from_switch_expression_to_enclosing_switch_statement_runs_like_javac() {
    let src = r#"package demo;
        class Main {
            static String pick(int i, int j) {
                switch (i) {
                    case 0:
                        return switch (j) {
                            case 1:
                                break;
                            default:
                                yield "d";
                        };
                }
                return "after";
            }
            public static void main(String[] args) {
                System.out.println(pick(0, 1) + pick(0, 2) + pick(1, 1));
            }
        }"#;
    assert_eq!(compare_program("switch-break", src), b"afterdafter\n");
}

#[test]
fn enum_finalize_is_rejected_like_javac() {
    for source in [
        "enum E { A { protected void finalize() {} }, B }",
        "enum E { A, B; private void finalize() {} }",
        "enum E { A; <T> void finalize() {} }",
    ] {
        compare_diagnostics("enum-finalize", &[("E.java", source)], &[]);
    }
}

#[test]
fn yields_through_try_finally_and_monitors_run_like_javac() {
    compare_program(
        "switch-yield-cleanup",
        r#"package demo;
        import java.util.*;
        public class Main {
            static int n = 0;
            static class R implements AutoCloseable {
                public void close() { System.out.println("close"); }
            }
            static boolean cond(int k, List<String> log) {
                int v;
                if (switch (k) {
                    case 0 -> { try { log.add("t0"); yield k == 0; } finally { log.add("f0"); } }
                    case 1 -> { synchronized (log) { yield log.size() > 100; } }
                    case 2 -> { try (R r = new R()) { yield true; } }
                    case 3 -> {
                        try { if (k == 3) throw new RuntimeException(); yield false; }
                        catch (RuntimeException e) { yield !log.isEmpty(); }
                    }
                    default -> {
                        for (int i = 0; ; i++) { try { if (i == 2) yield i > 1; } finally { log.add("l" + i); } }
                    }
                } && (v = 1) == 1) {
                    return v == 1;
                }
                return false;
            }
            static long val(int k) {
                return switch (k) {
                    case 0 -> { try { yield 1; } finally { n++; } }
                    case 1 -> { try { yield 2L; } finally { n += 2; } }
                    default -> { try { try { yield 'c'; } finally { n += 100; } } finally { n += 1000; } }
                };
            }
            static boolean abrupt() {
                int v;
                return switch (0) {
                    case 0:
                        try { if (n > 0) throw new IllegalStateException(); yield false; }
                        catch (IllegalStateException e) { yield false; }
                        finally { v = 0; yield true; }
                    default: yield false;
                } && v == 0;
            }
            record A(String str) {}
            static String bound(Object o) {
                return switch (o) {
                    case Integer i -> { try { yield "int" + i; } finally { n++; } }
                    case A(var str) -> { try { yield str + str.length(); } finally { n++; } }
                    default -> "other";
                };
            }
            static void narrowed(int k) {
                var c = switch (k) { case 0 -> { try { yield 'a'; } finally { n++; } } default -> 66; };
                short s = switch (k) { case 0 -> { try { yield 1; } finally { n++; } } default -> (short) 2; };
                System.out.println(c + " " + s);
            }
            public static void main(String[] args) {
                System.out.println(bound(3) + bound(new A("q")) + bound("x"));
                narrowed(0);
                narrowed(1);
                List<String> log = new ArrayList<>();
                for (int k = 0; k < 6; k++) System.out.println(k + " " + cond(k, log) + " " + log);
                for (int k = 0; k < 3; k++) System.out.println(val(k) + " " + n);
                Object o = switch (n) { case 0: try { yield "s"; } finally { n++; } default: yield List.of(1); };
                System.out.println(o + " " + abrupt());
            }
        }
    "#,
    );
}

#[test]
fn switch_expressions_with_try_stash_the_operands_of_enclosing_expressions() {
    compare_program(
        "switch-try-stash",
        r#"package demo;
        import java.util.*;
        public class Main {
            enum E { X, Y, Z }
            static final StringBuilder log = new StringBuilder();
            static int sf;
            int f = 3;
            int[] arr = {1, 2, 3, 4};
            String fs = "q";
            static int thr(int k) { if (k % 4 == 1) throw new IllegalStateException("t" + k); return k + 10; }
            static final class Res implements AutoCloseable {
                Res() { log.append('o'); }
                public void close() { log.append('c'); }
            }
            static class Box {
                final String v;
                Box(int a, int b) { v = a + "," + b; }
            }
            static String g(int a, int b) { return a + "," + b; }
            static String gs(Object a, String b) { return a + "," + b; }
            static String gz(int a, boolean b) { return a + "," + b; }
            static Object o(int k) { return k % 3 == 1 ? "p" + k : (Object) k; }
            String run(int id, int k) {
                int x = 7;
                switch (id) {
                    case 0: return g(k, k < 9 ? switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; } : 7);
                    case 1: return g(k, k >= 9 ? 7 : switch ("s" + k % 3) { case "s1" -> { try { yield thr(k); } finally { log.append('f'); } } default -> 6; });
                    case 2: return g(k, k > 9 ? 7 : k < 8 ? switch (E.values()[k % 3]) { case Y -> { try (Res r = new Res()) { yield thr(k); } } case Z -> 20; case X -> 6; } : 8);
                    case 3: return g(k, switch (k / 6) { case 1 -> 7; default -> switch (o(k)) { case String s -> { try { yield thr(k) + s.length(); } catch (IllegalStateException e) { log.append('r'); throw new IllegalArgumentException("re" + k); } } default -> 6; }; });
                    case 4: return g(k, switch (k / 6) { case 1: yield 7; default: yield switch (k % 3) { case 1: try { try { yield thr(k); } finally { log.append('i'); } } catch (RuntimeException e) { yield 5; } finally { log.append('o'); } default: yield 6; }; });
                    case 5: x += k < 9 ? switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; } : 7; return "" + x;
                    case 6: sf += k < 9 ? switch (k % 3) { case 1 -> { try { yield thr(k); } finally { log.append('f'); } } default -> 6; } : 7; return "" + sf;
                    case 7: f -= k >= 9 ? 7 : switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; }; return "" + f;
                    case 8: arr[k & 3] <<= k < 9 ? switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; } : 7; return Arrays.toString(arr);
                    case 9: return "a" + k + (k < 9 ? switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; } : 7);
                    case 10: fs += k < 9 ? switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; } : 7; return fs;
                    case 11: return new Box(k, k < 9 ? switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; } : 7).v;
                    case 12: return gs(k, k < 9 ? switch (k % 3) { case 1 -> { try { yield "v" + thr(k); } catch (IllegalStateException e) { yield "c"; } } default -> "d"; } : "n");
                    case 13: return gz(k, k >= 0 && (k < 9 ? switch (k % 3) { case 1 -> { try { yield thr(k) > 12; } catch (IllegalStateException e) { yield false; } } default -> true; } : k == 0));
                    case 14: return g(k, switch (k % 2) { case 0 -> 9; default -> { int t = switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; }; yield t + 1; } });
                    case 15: return g(k, switch (switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; }) { case 5 -> 1; case 6 -> 2; default -> 3; });
                    case 16: return g(k, switch (k % 2) { case 0 -> 9; default -> { if (switch (k % 3) { case 1 -> { try { yield thr(k) > 12; } catch (IllegalStateException e) { yield true; } } default -> false; }) yield 1; yield 2; } });
                    case 17: return g(k, switch (k / 6) { case 1 -> 7; default -> 1 + switch (k % 3) { case 1 -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } } default -> 6; }; });
                    case 18: return gz(k, !switch (o(k)) { case String s -> { try { yield thr(k) > s.length() + 10; } catch (IllegalStateException e) { yield false; } } default -> true; });
                    case 19: return gz(k, k >= 0 && switch ("s" + k % 3) { case "s1" -> { try { yield thr(k) > 12; } finally { log.append('f'); } } default -> true; });
                    case 20: return "" + new int[k + 1][switch (o(k)) { case String s -> { try (Res r = new Res()) { yield thr(k) + s.length(); } } default -> 6; } & 3].length;
                    default: return gz(k, !switch (k % 3) { case 1 -> { yield switch (k / 6) { case 0 -> { try { yield thr(k) > 12; } catch (IllegalStateException e) { yield false; } } default -> k > 6; }; } default -> true; });
                }
            }
            public static void main(String[] args) {
                for (int id = 0; id < 22; id++) {
                    for (int k = 0; k < 13; k++) {
                        log.setLength(0);
                        sf = 4;
                        String r;
                        try { r = new Main().run(id, k); } catch (RuntimeException e) { r = "!" + e; }
                        System.out.println(id + " " + k + " " + r + " " + log);
                    }
                }
            }
        }
    "#,
    );
}

/// Runs `demo.Main` and compares `javap` for `classes`, apart from frames, `max_stack` and lines.
fn compare_instructions(name: &str, source: &str, classes: &[&str]) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let compile = |mut compiler: Command, out: &str| {
        let out = workspace.0.join(out);
        success(compiler.args(["--release", "21", "-d"]).arg(&out).arg(&file));
        out
    };
    let reference = compile(jdk("javac"), "reference");
    let ours = compile(ravac(), "ours");
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    let instructions = |out: &Path, class: &str| {
        let skipped = [
            "stack", "StackMapTable", "frame_type", "offset_delta", "locals", "line", "LineNumberTable",
        ];
        let text = javap(out, class);
        let lines = text.lines().filter(|l| !skipped.iter().any(|p| l.starts_with(p)));
        lines.collect::<Vec<_>>().join("\n")
    };
    for class in classes {
        assert_eq!(instructions(&ours, class), instructions(&reference, class), "{class}");
    }
}

#[test]
fn switch_expressions_with_try_stash_the_allocated_varargs_array() {
    compare_instructions(
        "switch-try-varargs",
        r#"package demo;
        public class Main {
            interface Tagged { default String tag(int n, Object... values) { return n + show(values); } }
            record Num(int intValue) implements Tagged {}
            static int f;
            static void done() { f++; }
            static Main main() { f += 100; return null; }
            static String show(Object... values) { return java.util.Arrays.toString(values); }
            static String fixed(String a, int b, long... rest) { return a + b + java.util.Arrays.toString(rest); }
            static String two(Object a, int b) { return a + "," + b; }
            static String a(int n) { return show(1, switch (n) { case 0 -> { try { yield "a"; } finally { done(); } } default -> "b"; }); }
            static String b(int n) { return show(switch (n) { case 0 -> { try { yield 1; } finally { done(); } } default -> 2; }, "x", 2L); }
            static String c(int n) { return fixed("q", n, 1, switch (n) { case 0 -> { try { yield 3L; } finally { done(); } } default -> 4L; }); }
            static String d(int n) { return fixed(switch (n) { case 0 -> { try { yield "s"; } finally { done(); } } default -> "t"; }, n); }
            static String e(int n) { return main().two("r", switch (n) { case 0 -> { try { yield 1; } finally { done(); } } default -> 2; }); }
            static String g(int n) { return show(n > 1 ? "c" : switch (n) { case 0 -> { try { yield "a"; } finally { done(); } } default -> "b"; }, n); }
            static String h(int n) {
                return two(n > 0
                    ? switch (n) { case 1 -> { try { yield "a"; } finally { done(); } } default -> "b"; }
                    : switch (n) { case 0 -> { try { yield "c"; } finally { done(); } } default -> "d"; }, n);
            }
            static <Q extends Record & Tagged> String i(int n, Q q) {
                return q.tag(1, switch (n) { case 0 -> { try { yield "a"; } finally { done(); } } default -> "b"; });
            }
            public static void main(String[] args) {
                for (int n = 0; n < 3; n++)
                    System.out.println(a(n) + b(n) + c(n) + d(n) + e(n) + g(n) + h(n) + i(n, new Num(n)) + f);
            }
        }
    "#,
        &["demo.Main"],
    );
}

#[test]
fn switch_expressions_with_try_stash_uninitialized_operands() {
    compare_instructions(
        "switch-try-uninitialized",
        r#"package demo;
        public class Main {
            static int f;
            static void done() { f++; }
            static class Pair {
                final String text;
                Pair(Object a, int b) { text = a + "," + b; }
                Pair(Object... all) { text = java.util.Arrays.toString(all); }
            }
            class Inner extends Pair {
                Inner(int n) { super("i", switch (n) { case 0 -> { try { yield 1; } finally { done(); } } default -> 2; }); }
            }
            static class Chained extends Pair {
                Chained(int n) { this(n, switch (n) { case 0 -> { try { yield "a"; } finally { done(); } } default -> "b"; }, "c"); }
                Chained(int n, String... rest) { super(n, rest.length); }
            }
            static Pair a(int n) { return new Pair("", switch (n) { case 0 -> { try { yield 1; } finally { done(); } } default -> 2; }); }
            static Pair b(int n) { return new Pair(n, "", switch (n) { case 0 -> { try { yield 1; } finally { done(); } } default -> 2; }); }
            static Pair c(int n) { return new Pair(new Pair("x", switch (n) { case 0 -> { try { yield 1; } finally { done(); } } default -> 2; }).text, n); }
            static Pair d(int n, Main m) { return m.new Inner(switch (n) { case 0 -> { try { yield 0; } finally { done(); } } default -> 2; }); }
            static Pair e(int n) { return new Pair("", n > 0 ? switch (n) { case 1 -> { try { yield 1; } finally { done(); } } default -> 2; } : 5); }
            static void g(int n) { assert n < 2 : "n" + switch (n) { case 2 -> { try { yield 1; } finally { done(); } } default -> 2; }; }
            public static void main(String[] args) {
                for (int n = 0; n < 3; n++) {
                    g(n);
                    System.out.println(a(n).text + b(n).text + c(n).text + d(n, new Main()).text + e(n).text + new Chained(n).text + f);
                }
            }
        }
    "#,
        &["demo.Main", "demo.Main$Inner", "demo.Main$Chained"],
    );
}

#[test]
fn switch_arguments_fit_a_captured_varargs_component() {
    let source = r#"package demo;
public class Main {
    static int f;
    static class Sink<X> { @SafeVarargs final int add(X... values) { return values.length; } }
    static int plain(int n, Sink<? super String> sink) { return sink.add(switch (n) { case 0 -> "c"; default -> "d"; }); }
    static int stashed(int n, Sink<? super String> sink) {
        return sink.add("", switch (n) { case 0 -> { try { yield "a"; } finally { f++; } } default -> "b"; });
    }
    public static void main(String[] args) {
        for (int n = 0; n < 2; n++) System.out.println(plain(n, new Sink<>()) + stashed(n, new Sink<>()) + f);
    }
}"#;
    compare_instructions("switch-captured-varargs", source, &["demo.Main"]);
    let invalid = source.replace("yield \"a\"", "yield (Object) \"a\"");
    let errors = compare_diagnostics("switch-captured-varargs-mismatch", &[("Main.java", &invalid)], &[]);
    assert!(errors.contains("compiler.err.cant.apply.symbol"), "{errors}");
}

#[test]
fn failed_try_in_a_yielding_lambda_leaves_no_finalizer() {
    let switch = "switch (n) { case 0 -> { try { yield VALUE; } finally { f++; } } default -> o; }";
    for value in ["missing", "n", "o"] {
        let source = format!(
            "import java.util.function.*;
            class Main {{
                static class Out<T> {{ class P {{}} }}
                static int f;
                static <T> T run(Function<String, T> f) {{ return null; }}
                static Object test(boolean t, int n, Out<String>.P o) {{
                    return run(x -> {{ Out<?>.P q = t ? {} : o; return q; }});
                }}
            }}",
            switch.replace("VALUE", value)
        );
        let name = format!("switch-failed-try-{value}");
        let errors = compare_diagnostics(&name, &[("Main.java", &source)], &[]);
        assert_eq!(errors.is_empty(), value == "o", "{errors}");
    }
}

#[test]
fn switch_expressions_with_try_stash_before_the_enum_map() {
    compare_program(
        "switch-try-enum-map",
        r#"package demo;
        public class Main {
            static int thr(int k) { if (k == 1) throw new IllegalStateException("t" + k); return k + 10; }
            static String g(int a, int b) { return a + "," + b; }
            static String f(int k) {
                return g(k, switch (Thread.State.values()[k % 3]) {
                    case BLOCKED -> { try { yield thr(k); } catch (IllegalStateException e) { yield 5; } }
                    default -> 6;
                });
            }
            static String c(int k) {
                return g(k, switch (Thread.State.values()[k % 3]) {
                    case BLOCKED -> { try { yield thr(k) > 12; } catch (IllegalStateException e) { yield true; } }
                    default -> false;
                } ? 1 : 2);
            }
            public static void main(String[] args) {
                for (int k = 0; k < 6; k++) System.out.println(f(k) + " " + c(k));
            }
        }
    "#,
    );
}

#[test]
fn switch_expressions_with_try_in_a_dropped_arm_leave_no_code() {
    compare_class_files(
        "switch-try-dropped-arm",
        &[(
            "demo/Main.java",
            r#"package demo;
        public class Main {
            static final boolean T = true;
            static int g(int a, int b) { return a * 100 + b; }
            static int a(int k) { return true ? 7 : switch (k) { case 1 -> { try { yield 1; } catch (RuntimeException e) { yield 5; } } default -> 6; }; }
            static int b(int k) { return T ? 7 : switch (k) { case 1 -> { try { yield 1; } catch (RuntimeException e) { yield 5; } } default -> 6; }; }
            static int c(int k) { return g(k, true ? 7 : switch (k) { case 1 -> { try { yield 1; } catch (RuntimeException e) { yield 5; } } default -> 6; }); }
            static int d(int k) { return false ? switch (k) { case 1 -> { try { yield 1; } finally { k++; } } default -> 6; } : 7; }
            static int h(int k) { return g(k, !T ? switch (k) { case 1 -> { try { yield 1; } finally { k++; } } default -> 6; } : 7); }
            public static void main(String[] args) {
                System.out.println(a(1) + " " + b(1) + " " + c(1) + " " + d(1) + " " + h(1));
            }
        }
    "#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn deeply_nested_switch_expressions_with_try_compile_in_linear_time() {
    let inner = "switch (k) { case 1 -> { try { yield 1; } catch (RuntimeException e) { yield 5; } } default -> 6; }";
    let nest = |wrap: &dyn Fn(String, usize) -> String| {
        (0..30).fold(inner.to_owned(), |expr, depth| wrap(expr, depth))
    };
    let selector = nest(&|e, _| format!("switch ({e}) {{ case 1 -> 2; default -> 3; }}"));
    let arm = nest(&|e, i| format!("switch (k) {{ case 1 -> 2; default -> k > {i} ? {e} : {i}; }}"));
    let argument = nest(&|e, _| format!("switch (k) {{ case 1 -> 2; default -> g(k, {e}); }}"));
    compare_program(
        "switch-try-nesting",
        &format!(
            "package demo;
        public class Main {{
            static int g(int a, int b) {{ return a + b; }}
            static int selector(int k) {{ return {selector}; }}
            static int arm(int k) {{ return {arm}; }}
            static int argument(int k) {{ return {argument}; }}
            public static void main(String[] args) {{
                for (int k = 0; k < 3; k++) System.out.println(selector(k) + \" \" + arm(k) + \" \" + argument(k));
            }}
        }}"
        ),
    );
}

#[test]
fn yield_type_errors_and_case_kinds_report_like_javac() {
    compare_diagnostics(
        "switch-yield-types",
        &[(
            "Types.java",
            r#"class Types {
            void m(String param, int s) {
                String str = switch (param) {
                    case "" -> {
                        yield 0;
                    } default ->"default";
                };
                String s2 = switch (s) { case 1 -> 5; default -> "x"; };
                int i2 = switch (s) { case 1: yield "a"; default: yield 3; };
                int i3 = switch (s) { case 1 -> 2; default: yield 3; };
                switch (s) { case 1: undefined(); break; case 2 -> {} default -> {} }
                var u = switch (s) { case 0 -> { try { yield undefined(); } finally {} } default -> 1; };
            }
        }"#,
        )],
        &[],
    );
    for source in [
        "class R { void m(int i, int j) { switch (i) { case 0 -> if (j < 0) j = 1; case 1 -> int k; case 2 -> while (j-- > 0) {} default -> ; } } }",
        "class C { void m(int i) { switch (i) { case 1; } int x = 0; } void n(int i) { switch (i) { default ; } } }",
        "class P { int m(int i) { switch (i) { case (a, b) -> {} } return 0; } }",
    ] {
        compare_diagnostics("switch-case-syntax", &[("S.java", source)], &[]);
    }
}

#[test]
fn erroneous_selectors_and_iterables_report_like_javac() {
    const FLOW: &[&str] = &["-XDshould-stop.at=FLOW"];
    for body in [
        "switch (undefined) { case A: break; case B: break; }",
        "switch (undefined) { case 1: break; case \"x\": break; default: }",
        "switch (undefined()) { case Thread.State.NEW -> {} }",
        "int x = switch (undefined) { case A -> 1; default -> 2; };",
        "for (var v : undefined) { v.foo(); }",
        "for (String s : undefined()) { s.length(); s.bar(); }",
        "for (int i : missing.items) { long l = i; }",
        "switch (undefined) { case null: break; default: break; }",
        "switch (undefined) { case null: break; case A: break; }",
        "int x = switch (undefined) { case 1 -> 1; case 2 -> 2; };",
    ] {
        compare_diagnostics(
            "erroneous-selectors",
            &[(
                "Bad.java",
                &format!("class Bad {{ void t() {{ {body} }} }}"),
            )],
            FLOW,
        );
    }
}

#[test]
fn switch_case_label_errors_report_like_javac() {
    const FLOW: &[&str] = &["-XDshould-stop.at=FLOW"];
    for body in [
        "switch (o) { case int i -> {} default -> {} }",
        "switch (i) { case String s -> {} default -> {} }",
        "switch (n) { case int j -> {} default -> {} }",
        "switch (o) { case Undefined u -> {} }",
        "switch (o) { case default, String s: break; }",
        "switch (o) { case CharSequence c: break; case String s: break; default: break; }",
        "switch (o) { case String s: case Integer j: break; case CharSequence c: break; default: break; }",
        "switch (o) { default: break; case String s: break; }",
        "switch (i) { case Integer o when o != null, 1: break; default: break; }",
        "switch (i) { case 1, Integer o when o != null, default: break; }",
        "switch (i) { case Integer o when o != null, 1, default: break; }",
        "boolean b = switch (o) { case Long a[] -> true; default -> false; };",
        "switch (u) { case String s -> {} }",
    ] {
        compare_diagnostics(
            "switch-case-label-errors",
            &[(
                "Bad.java",
                &format!(
                    "class Bad {{ void t(Object o, Integer i, int n, Undefined u) {{ {body} }} }}"
                ),
            )],
            FLOW,
        );
    }
}

#[test]
fn switch_block_locals_in_case_labels_report_like_javac() {
    compare_diagnostics(
        "switch-block-locals",
        &[(
            "L.java",
            r#"class L {
                void m(int i) {
                    switch (i) {
                        case 0: final int A = 1; int b = 2; break;
                        case A: break;
                        case b: break;
                    }
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn erroneous_yield_and_type_arguments_continue_like_javac() {
    const FLOW: &[&str] = &["-XDshould-stop.at=FLOW"];
    for source in [
        "class Y { int m(int i) { return switch (i) { default -> { yield; } }; } }",
        "class Y { void m(Object o) { record R<T>(T t) {} if (o instanceof R<> r) {} } }",
    ] {
        compare_diagnostics("erroneous-yield", &[("Y.java", source)], FLOW);
    }
}

#[test]
fn yield_statements_start_where_the_javac_version_starts_them() {
    let class = |body: &str| {
        format!(
            "import java.util.*; import java.util.function.*; class Y {{ void t(Object o, int x) {{ {body} }} }}"
        )
    };
    let mut bodies = vec![
        // A yield statement since javac 23.
        "Object r = switch (x) { case 1 -> { yield (Map<String, Integer>) o; } default -> null; };",
        "Object r = switch (x) { case 1 -> { yield (x < 1, x > 2); } default -> null; };",
        "Object r = switch (x) { case 1 -> { yield (o, o); } default -> null; };",
        "int[]::new;",
        // Yield statements since javac 21.0.3.
        "IntFunction<int[]> f = switch (x) { case 1: yield int[]::new; default: yield null; };",
        "Object r = switch (x) { case 1: yield int.class; case 2: yield boolean[].class; default: yield void.class; };",
    ];
    if javac_major() >= 24 {
        bodies.push("Object r = switch (x) { case 1 -> { yield _; } default -> null; };");
    }
    for body in bodies {
        compare_diagnostics("yield-lookahead", &[("Y.java", &class(body))], &[]);
    }
}

#[test]
fn switch_recovery_and_erroneous_selectors_match_javac() {
    const FLOW: &[&str] = &["-XDshould-stop.at=FLOW"];
    for body in [
        "switch (e) { case X: int Y = 1; break; case Y: break; case Z: break; }",
        "switch (n) { case 0: final Integer A = 1; break; case A: break; }",
        "switch (n) { case 0: final long A = 1; break; case A: break; }",
        "switch (n) { case 0: final var A = 1; final char C = 'c'; break; case A: break; case C: break; }",
        "int r = switch (o) { case int x -> 1; case String s -> 2; };",
        "switch (u) { case 1 -> {} }",
        "int r = switch (u) { case \"a\" -> 1; };",
        "switch (u) { case null -> {} }",
        "switch (u) { case FOO -> {} case BAR -> {} }",
        "switch (u) { case String s -> {} case CharSequence c -> {} }",
        "switch (u) { case String s -> {} default -> {} }",
        "switch (o) { case String s: case Integer j, Long l: break; default: break; }",
        "switch (n) { case Integer j -> {} default -> {} }",
        "switch (o) { case String _, Object _ when o.hashCode() > 0 && o instanceof String s: System.out.println(s); break; default: break; }",
    ] {
        compare_diagnostics(
            "switch-recovery",
            &[(
                "T.java",
                &format!(
                    "class T {{ enum E {{ X, Y, Z }} void t(E e, int n, Object o, Undefined u) {{ {body} }} }}"
                ),
            )],
            FLOW,
        );
    }
    for body in [
        "switch (n) { case 1 2: break; default: break; }",
        "switch (n) { case 1 outer: for (;;) { break outer; } }",
        "switch (n) { case 1 int k = n > 0 ? 1 : 2; String s = k; }",
        "if (switch (n) { default -> { yield; } }) {}",
        "boolean b = n > 0 && switch (n) { case 1 -> true; default -> { yield; } }; String s = n;",
    ] {
        compare_diagnostics(
            "switch-parse-recovery",
            &[(
                "T.java",
                &format!("class T {{ void t(int n) {{ {body} }} }}"),
            )],
            FLOW,
        );
    }
    compare_diagnostics(
        "body-issue-order",
        &[(
            "A.java",
            "class A { int x = y; int y = 1; }\nclass B { void m() { Missing1 a; Missing2 b; } }",
        )],
        FLOW,
    );
}

#[test]
fn erroneous_switch_results_match_overload_targets_like_javac() {
    compare_diagnostics(
        "switch-erroneous-overload",
        &[(
            "T.java",
            r#"class T {
                void pick(int x) {}
                void pick(Object x) {}
                void run(int n) {
                    pick(switch (n) { default: yield; });
                    pick(switch (n) { case 1: yield null; default: yield; });
                    pick(switch (n) { default: yield null; });
                }
            }"#,
        )],
        &["-XDshould-stop.at=FLOW"],
    );
}

#[test]
fn switch_arguments_use_the_inferred_parameter_type() {
    let output = compare_program(
        "switch-argument-target",
        r#"package demo;
        import java.util.function.ToIntFunction;
        class Main {
            static <T> int apply(ToIntFunction<T> fn, T value) {
                return fn.applyAsInt(value);
            }
            static int length(int i) {
                return apply(switch (i) {
                    case 0 -> String::length;
                    default -> {
                        int extra = 2;
                        yield s -> s.length() + extra;
                    }
                }, "abc");
            }
            static String pick(Runnable r) { r.run(); return "runnable"; }
            static String pick(Object o) { return "object"; }
            static void accept(Object o) {}
            static String ownResult(int i) {
                java.util.List raw = java.util.List.of(1);
                java.util.List<String> strings = raw;
                try {
                    accept(switch (i) { default -> strings.get(0); });
                    return "missing cast";
                } catch (ClassCastException e) {
                    return "checked";
                }
            }
            static int count(Runnable... actions) { return actions.length; }
            static Object boxed(int i) {
                return java.util.Objects.requireNonNull(switch (i) {
                    case 0 -> 3;
                    default -> "text";
                });
            }
            public static void main(String[] args) {
                System.out.println(length(0) + length(1));
                System.out.println(pick(switch (args.length) { default -> () -> {}; }));
                System.out.println(count(switch (args.length) { default -> () -> {}; }));
                System.out.println(ownResult(0));
                System.out.println(boxed(0));
                System.out.println(boxed(1));
            }
        }"#,
    );
    assert_eq!(output, b"8\nrunnable\n1\nchecked\n3\ntext\n");
}

#[test]
fn switch_diamond_uses_the_other_arguments_type_constraint() {
    let src = r#"package demo;
        import java.util.*;
        class Main {
            static <T> T first(List<T> items, Class<T> type, T fallback) {
                return items.isEmpty() ? fallback : items.get(0);
            }
            static char pick(int i) {
                return first(switch (i) {
                    case 0 -> new ArrayList<>();
                    default -> {
                        var word = "yes";
                        yield List.of(word);
                    }
                }, CharSequence.class, "no").charAt(0);
            }
            public static void main(String[] args) { System.out.println("" + pick(0) + pick(1)); }
        }"#;
    assert_eq!(compare_program("switch-diamond-target", src), b"ny\n");
    compare_diagnostics(
        "switch-diamond-result",
        &[(
            "demo/Main.java",
            &src.replace(".charAt(0)", ".substring(0)"),
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn switch_arguments_reject_assignment_only_conversions() {
    compare_diagnostics(
        "switch-argument-narrowing",
        &[(
            "Bad.java",
            r#"class Bad {
            static void take(byte x) {}
            void test(int i) {
                byte ok = switch (i) { default -> 1; };
                take(switch (i) { default -> 1; });
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn switches_survive_separately_recompiled_enums() {
    let workspace = Workspace::new("switch-enum-evolution");
    let root = &workspace.0;
    std::fs::write(root.join("Gone.java"), "package demo; enum Gone { A }").unwrap();
    std::fs::write(
        root.join("E.java"),
        "package demo; enum E { A { public int value() { return 1; } }, B, C }",
    )
    .unwrap();
    std::fs::write(root.join("Other.java"), "package demo; enum Other { A }").unwrap();
    std::fs::write(
        root.join("Main.java"),
        r#"package demo;
        class Main {
            static int exact(E e) {
                return switch (e) { case null -> -1; case B -> 2; case A -> 1; case C -> 3; };
            }
            static int mixed(Object e) {
                return switch (e) {
                    case null -> -1;
                    case Gone.A -> 10;
                    case E.B -> 2;
                    case E c when c.name().equals("C") -> 3;
                    case Other.A -> 11;
                    case E.A -> 1;
                    default -> 0;
                };
            }
            public static void main(String[] args) {
                for (E e : E.values()) {
                    try { System.out.println(exact(e)); }
                    catch (MatchException ex) { System.out.println("new"); }
                    System.out.println(mixed(e));
                }
                System.out.println(mixed(Other.A) + ":" + exact(null) + ":" + mixed(null));
            }
        }"#,
    )
    .unwrap();
    for (mut compiler, dir) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(compiler.current_dir(root).args([
            "--release",
            "21",
            "-d",
            dir,
            "E.java",
            "Gone.java",
            "Other.java",
            "Main.java",
        ]));
    }
    let reference = root.join("reference");
    let ours = root.join("ours");
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    std::fs::write(
        root.join("E.java"),
        r#"package demo; enum E {
        C, D, A { public String toString() { return "different"; } }
    }"#,
    )
    .unwrap();
    for out in [&reference, &ours] {
        std::fs::remove_file(out.join("demo/Gone.class")).unwrap();
        success(
            jdk("javac")
                .current_dir(root)
                .arg("-d")
                .arg(out)
                .arg("E.java"),
        );
    }
    let result = execute(&reference).stdout;
    assert_eq!(execute(&ours).stdout, result);
    assert_eq!(result, b"3\n3\nnew\n0\n1\n1\n11:-1:-1\n");
}

#[test]
fn ordinary_enum_switch_links_constants_after_separate_compilation() {
    let w = Workspace::new("ordinary-enum-switch");
    let root = &w.0;
    let initial = "package demo; enum E { A, B, C, D, E; static { System.out.print(\"E\"); } }";
    let evolved = "package demo; enum E { D, C, F, A { public String toString() { return \"a\"; } }; static { System.out.print(\"E\"); } }";
    std::fs::write(root.join("E.java"), initial).unwrap();
    std::fs::write(
        root.join("Main.java"),
        r#"package demo;
class Main {
    static E select(boolean value) { System.out.print("S"); return value ? E.A : null; }
    static int first(boolean value) {
        switch (select(value)) { case A: return 1; default: return 0; }
    }
    static class Nested {
        enum Z { X; static { System.out.print("Z"); } }
        static int nested(Z z) { switch (z) { case X: return 1; default: return 0; } }
    }
    static int fromOther(Nested.Z z) { switch (z) { case X: return 1; default: return 0; } }
    static int lookup(E e) {
        switch(e) {
            case B: case A: return 1;
            case C: return 3;
            case D: return 4;
            case E: return 5;
            default: return 0;
        }
    }
    public static void main(String[] args) {
        try { first(false); } catch (NullPointerException e) { System.out.println("N"); }
        for (E e: E.values()) System.out.print(lookup(e));
    }
}"#,
    )
    .unwrap();
    for level in ["8", "21"] {
        std::fs::write(root.join("E.java"), initial).unwrap();
        let dirs = ["javac", "ravac"].map(|tool| root.join(format!("{tool}-{level}")));
        for (mut tool, output) in [jdk("javac"), ravac()].into_iter().zip(&dirs) {
            success(
                tool.current_dir(root)
                    .args(["--release", level, "-d"])
                    .arg(output)
                    .args(["E.java", "Main.java"]),
            );
            assert!(output.join("demo/Main$1.class").is_file());
            let listing = success(
                jdk("javap")
                    .args(["-c", "-p", "-classpath"])
                    .arg(output)
                    .arg("demo.Main"),
            );
            assert!(
                String::from_utf8(listing.stdout)
                    .unwrap()
                    .contains("tableswitch")
            );
        }
        assert_eq!(execute(&dirs[0]).stdout, execute(&dirs[1]).stdout);
        std::fs::write(root.join("E.java"), evolved).unwrap();
        for output in &dirs {
            success(
                jdk("javac")
                    .current_dir(root)
                    .args(["--release", level, "-d"])
                    .arg(output)
                    .arg("E.java"),
            );
        }
        let reference = execute(&dirs[0]).stdout;
        assert_eq!(reference, b"ESN\n4301");
        assert_eq!(execute(&dirs[1]).stdout, reference);
    }
}

#[test]
fn enum_map_uses_live_switches_in_lowering_order() {
    let w = Workspace::new("enum-map-initialization");
    let src = r#"package demo;
        enum A { ONE; static { System.out.print("A"); } }
        enum B { ONE; static { System.out.print("B"); } }
        enum Unused { ONE }
        class Main {
            static B select() { System.out.print("S"); return null; }
            static long f() {
                if (false) { switch ((Unused)null) { case ONE: return 3L; } }
                return switch (switch (select()) { case ONE -> A.ONE; default -> null; }) {
                    case ONE -> 1L; default -> 2L;
                };
            }
            public static void main(String[] args) {
                try { System.out.println(f()); } catch (NullPointerException e) { System.out.println("N"); }
            }
        }"#;
    std::fs::write(w.0.join("Main.java"), src).unwrap();
    for (mut compiler, dir) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(
            compiler
                .current_dir(&w.0)
                .args(["--release", "21", "-d", dir, "Main.java"]),
        );
        let out = w.0.join(dir);
        std::fs::remove_file(out.join("demo/Unused.class")).unwrap();
        assert_eq!(execute(&out).stdout, b"ABSN\n");
    }
}

#[test]
fn yield_names_follow_the_source_release() {
    let methods = "class T { int yield(int i){return i;} void f(){yield(1); yield(1,2);} }";
    let types = "class T<yield> { yield id(yield x){return x;} }";
    for src in [methods, types] {
        for release in ["13", "14", "21"] {
            compare_diagnostics("yield-names", &[("T.java", src)], &["--release", release]);
        }
    }
    let switches = "class T { int f(int x){return switch(x){default: yield(x);};} }";
    compare_diagnostics(
        "yield-switch-source",
        &[("T.java", switches)],
        &["--release", "13"],
    );
    let warnings = "class T {class yield{} yield f(yield p){return new yield();}}";
    for flags in [
        vec!["--release", "13", "-Werror"],
        vec!["--release", "13", "-Werror", "-XDshould-stop.ifError=ATTR"],
    ] {
        compare_diagnostics("yield-werror", &[("T.java", warnings)], &flags);
    }
}

#[test]
fn yield_names_and_switches_run_like_javac() {
    let src = r#"package demo;
        class Main {
            static int[] yield = {2};
            static int yield(int n) { return n + 30; }
            static int f(int n) {
                return switch(n) {
                    case 0 -> { yield[0]++; yield yield[0]; }
                    case 1 -> { yield ++yield[0]; }
                    default -> { yield (yield[0]); }
                };
            }
            public static void main(String[] args) {
                int yield = f(0) * 100 + f(1) * 10 + f(2);
                yield: for (;;) { yield++; break yield; }
                java.util.function.IntUnaryOperator fn = Main::yield;
                System.out.println(fn.applyAsInt(yield));
            }
        }"#;
    assert_eq!(compare_program("yield-names-switches", src), b"375\n");
}

#[test]
fn yield_named_binary_classes_follow_the_consumers_release() {
    let missing = [(
        "T.java",
        "class T { static int yield; java.util.function.Supplier<?> f=yield::new; }",
    )];
    for flags in [
        vec!["--release", "13", "-Werror"],
        vec!["--release", "13", "-Werror", "-XDshould-stop.ifError=ATTR"],
    ] {
        compare_diagnostics("yield-constructor-missing", &missing, &flags);
    }
    for src in [
        "class T { static int yield; java.util.function.Supplier<?> f=yield::new; }",
        "class T { static int yield; static class yield {} java.util.function.Supplier<?> f=yield::new; }",
    ] {
        for release in ["13", "21"] {
            compare_diagnostics(
                "yield-constructor-shadow",
                &[("T.java", src)],
                &["--release", release],
            );
        }
    }
    compare_diagnostics(
        "yield-package-constructor",
        &[(
            "T.java",
            "package p.yield; class Hidden<T> { private <X> Hidden(X x) {} } class T { java.util.function.Function<String,Hidden<String>> f=p.yield.Hidden::new; }",
        )],
        &["--release", "21"],
    );
    let lib = Workspace::new("yield-classpath");
    let file = lib.0.join("Lib.java");
    std::fs::write(&file, "package p; public class Lib { public static class yield { public static int v; public static class N {} } }").unwrap();
    success(
        jdk("javac")
            .args(["--release", "13", "-nowarn", "-d"])
            .arg(&lib.0)
            .arg(&file),
    );
    for src in [
        "import p.Lib.yield.N; class T { N n; }",
        "import static p.Lib.yield.v; class T { int i=v; }",
        "class T { int i=p.Lib.yield.v; }",
        "class T { java.util.function.Supplier<?> s=p.Lib.yield::<Integer>new; }",
        "class T { java.util.function.Supplier<?> s=p.Lib.yield.N::new; }",
    ] {
        for release in ["13", "21"] {
            compare_diagnostics(
                "yield-binary-use",
                &[("T.java", src)],
                &["--release", release, "-cp", lib.0.to_str().unwrap()],
            );
        }
    }
}

#[test]
fn void_arms_report_in_their_expression_context() {
    let src = r#"class T {
        static void v() {}
        static void print(Integer i) {}
        static void print(String s) {}
        static void take(Object o) {}
        void f(boolean b, int n) {
            print(b ? 1 : v());
            print(switch(n) { case 0 -> (v()); default -> 1; });
            take(b ? v() : v());
            (b ? "a" : (v())).toString();
            (switch(n) { case 0 -> (v()); default -> 1; }).toString();
            Integer i = b ? "s" : v();
            if (b ? v() : false) {}
            if (switch(n) { case 0 -> v(); default -> true; }) {}
            var x = switch(n) { case 0 -> { try { yield v(); } finally { v(); } } default -> v(); };
        }
    }"#;
    compare_diagnostics("void-arms", &[("T.java", src)], &[]);
}

#[test]
fn exhaustiveness_uses_bounds_and_skips_impossible_permitted_subtypes() {
    compare_diagnostics(
        "switch-exhaustive-bounds",
        &[(
            "X.java",
            r#"public class X {
    sealed interface I1 permits A, AB, BA {}
    sealed interface I2 permits B, AB, BA {}
    final static class A implements I1 {}
    final static class B implements I2 {}
    final static class AB implements I1, I2 {}
    final static class BA implements I1, I2 {}
    interface Marker {}
    sealed interface J permits C, D {}
    static final class C implements Marker, J {}
    static final class D implements Marker, J {}
    sealed interface K<T> permits E, F {}
    static final class E<T> implements K<String> {}
    static final class F<Y> implements K<Y> {}
    static <T extends Object & I1 & I2> int both(T t) {
        return switch (t) { case AB x -> 1; case BA x -> 2; };
    }
    static <T extends Marker & J> int second(T t) {
        return switch (t) { case C c -> 0; case D d -> 1; };
    }
    static int generic(K<Integer> k) {
        return switch (k) { case F<Integer> f -> 42; };
    }
    static <T extends Object & I1> int missing(T t) {
        return switch (t) { case AB x -> 1; case BA x -> 2; };
    }
    static int missingGeneric(K<String> k) {
        return switch (k) { case F<String> f -> 42; };
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn switch_arms_report_inaccessible_types_of_erased_values() {
    let api = r#"package p;
import java.util.*;
public class Api {
    static class Hidden {}
    public static class Box<X> { public X v; public X get() { return v; } }
    public static List<Hidden> list = List.of(new Hidden());
    public static Box<Hidden> box = new Box<>();
}
"#;
    let user = r#"package q;
import java.util.function.*;
class Use {
    static Object plain() { Object o = p.Api.list.get(0); return o; }
    static Object assigned(int k) { Object o = switch (k) { case 0 -> p.Api.list.get(0); default -> null; }; return o; }
    static Object field(int k) { Object o = switch (k) { case 0 -> p.Api.box.v; default -> null; }; return o; }
    static Object returned(int k) { return switch (k) { case 0 -> { yield p.Api.box.get(); } default -> null; }; }
    static Object argument(int k) { return java.util.Objects.requireNonNull(switch (k) { case 0 -> p.Api.box.v; default -> null; }); }
    static Object standalone(int k) { var o = switch (k) { case 0 -> p.Api.box.v; default -> p.Api.list.get(0); }; return o; }
    static String operand(int k) { return "" + switch (k) { case 0 -> p.Api.box.v; default -> p.Api.list.get(0); }; }
    static Object lambda(int k) { Supplier<Object> s = () -> switch (k) { case 0 -> p.Api.box.v; default -> null; }; return s.get(); }
    static Object conditional(int k) { Object o = switch (k) { case 0 -> k > 0 ? p.Api.box.v : null; default -> null; }; return o; }
    static Object whole(int k) { return switch (k) { case 0 -> p.Api.box; default -> null; }; }
}
"#;
    let errors = compare_diagnostics(
        "switch-arm-inaccessible-type",
        &[("p/Api.java", api), ("q/Use.java", user)],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.not.def.public.cant.access").count(), 9);
}

#[test]
fn many_case_locals_and_guarded_patterns_run_like_javac() {
    let mut locals = String::new();
    let mut guards = String::new();
    for i in 0..400 {
        locals.push_str(&format!("case {i}: "));
        if i % 7 == 3 {
            locals.push_str(&format!("a{} = s * 2; total += a{}; ", i - 2, i - 2));
        }
        locals.push_str(&format!(
            "int a{i} = s + {i}; if (a{i} > 500) return total + a{i};\n"
        ));
        guards.push_str(&format!("case Integer c when c == {i} -> {i} + c;\n"));
    }
    let src = format!(
        r#"package demo;
        class Main {{
            static int locals(int s) {{
                int total = 0;
                switch (s) {{
                    {locals}
                }}
                return -1;
            }}
            static int guards(Object o) {{
                return switch (o) {{
                    {guards}
                    default -> -1;
                }};
            }}
            public static void main(String[] args) {{
                long sum = 0;
                for (int i = -1; i <= 400; i++) {{
                    sum = sum * 31 + locals(i) + guards(i);
                }}
                System.out.println(locals(0) + " " + locals(399) + " " + guards(7) + " " + sum);
            }}
        }}"#
    );
    compare_program("many-case-locals", &src);
}

#[test]
fn case_constants_without_a_slot_shift_no_later_locals() {
    let src = r#"package demo;
        class Main {
            record R(int a) {}
            static long plain(int a, boolean z) {
                long h = 0;
                switch (a) {
                    case 0:
                        final double c = 1.5;
                        final int k = 2;
                        long w = (long) c;
                        h += w + k;
                        break;
                    case 1:
                        String s = "a";
                        h += s.length();
                        break;
                    default:
                        int f;
                        if (z) f = 1; else f = 2;
                        h += f;
                }
                return h;
            }
            static long pattern(Object o, boolean z) {
                long h = 0;
                switch (o) {
                    case Integer i:
                        final long c = 4;
                        final String s = "x";
                        int w = (int) c + s.length();
                        h += w + i;
                        break;
                    case R(int a) when z:
                        h += a;
                        break;
                    case Long n:
                        String t;
                        if (z) t = "abc"; else t = "d";
                        h += t.length() + (int) (long) n;
                        break;
                    default:
                        double f;
                        if (z) f = 1; else f = 2;
                        h += f;
                }
                return h;
            }
            public static void main(String[] args) {
                for (boolean z : new boolean[] { true, false })
                    System.out.print(plain(0, z) + " " + plain(1, z) + " " + plain(2, z) + " " + pattern(3, z) + " "
                        + pattern(new R(6), z) + " " + pattern(5L, z) + " " + pattern("", z) + " ");
            }
        }"#;
    compare_program("slotless-case-constants", src);
}

#[test]
fn block_locals_after_a_switch_in_a_nested_buffer_compile() {
    let src = r#"package demo;
        public class Main {
            static int nested(int x) {
                int h = x;
                h += (x > 3 ? switch (h + x) {
                    default:
                    case 1, 2, 3: { int q; if (x > 5) q = 1; else q = 2; h += q; }
                    case 4, 5: yield h;
                } : 8);
                return h;
            }
            public static void main(String[] args) {
                for (int i = 0; i < 9; i++) System.out.print(nested(i) + " ");
            }
        }"#;
    compare_program("switch-nested-buffer-padding", src);
}

#[test]
fn dropped_break_keeps_the_frame_of_branches_resolved_before_it() {
    let work = Workspace::new("switch-dropped-break-frame");
    let source = r#"package demo;
        class Main {
            static long m(int a, boolean c) {
                long h = a;
                switch (a) {
                    default:
                        int k = 0;
                        synchronized (Main.class) { if (c) h++; }
                        break;
                }
                h ^= a;
                return h;
            }
            public static void main(String[] args) { System.out.println(m(1, true) + " " + m(2, false)); }
        }"#;
    std::fs::write(work.0.join("Main.java"), source).unwrap();
    success(
        ravac()
            .current_dir(&work.0)
            .args(["--release", "21", "-d", "ours", "Main.java"]),
    );
    let ours = work.0.join("ours");
    assert_eq!(execute(&ours).stdout, b"3 0\n");
    // javac resolved the branch out of the monitor before the `break`: `k` stays in its frame.
    // The append adds k and the monitor. The handler keeps both locals,
    // then the chop at bytecode offset 47 removes only the monitor.
    let frames = javap(&ours, "demo.Main");
    assert!(frames.contains(
        "frame_type = 255 /* full_frame */\n\
         offset_delta = 16\n\
         locals = [ int, int, long ]\n\
         stack = []\n\
         frame_type = 253 /* append */\n\
         offset_delta = 16\n\
         locals = [ int, class java/lang/Object ]\n\
         frame_type = 69 /* same_locals_1_stack_item */\n\
         stack = [ class java/lang/Throwable ]\n\
         frame_type = 250 /* chop */\n\
         offset_delta = 7"
    ), "{frames}");
}

#[test]
fn errors_in_switch_expressions_with_try_keep_the_operands_below() {
    let switch = "switch (x) { case 1 -> { try { EXIT yield 2; } finally { x++; } } default -> 3; }";
    let contexts = [
        "acc += @;",
        "acc = acc * @;",
        "text = \"a\" + acc + @;",
        "array[1] = @;",
        "array[1] += @;",
        "this.field = @;",
        "this.field += @;",
        "acc = sum(acc, @);",
        "array = new int[] {1, @};",
        "if (acc < @) acc++;",
        "acc = 1 + (acc > 0 ? @ : 4);",
    ];
    let workspace = Workspace::new("switch-try-errors");
    for (exit, key) in [
        ("if (x > 5) return 1;", "return.outside.switch.expression"),
        ("if (x > 5) break;", "break.outside.switch.expression"),
        ("if (x > 5) continue;", "continue.outside.switch.expression"),
        ("if (x > 5) break out;", "break.outside.switch.expression"),
        ("missing();", "cant.resolve.location.args"),
    ] {
        let mut methods = String::new();
        for (i, context) in contexts.iter().enumerate() {
            let statement = context.replace('@', &switch.replace("EXIT", exit));
            // Without raw diagnostics, the first error ends the method.
            let source = format!(
                "class C{i} {{ int field; int sum(int a, int b) {{ return a + b; }}
                int m(int x, int acc, int[] array, String text) {{
                    out: while (x < 9) {{ {statement} }}
                    return acc;
                }} }}\n"
            );
            let file = workspace.0.join(format!("C{i}.java"));
            fs::write(&file, &source).unwrap();
            let output = ravac().arg("-d").arg(&workspace.0).arg(&file).output();
            let output = output.unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{statement}: {error}");
            methods.push_str(&source);
        }
        let errors = compare_diagnostics("switch-try-exits", &[("Main.java", &methods)], &[]);
        assert_eq!(errors.matches(key).count(), contexts.len(), "{errors}");
    }
}

#[test]
fn annotated_pattern_before_an_elided_jump_matches_javac() {
    compare_program(
        "annotated-case-pattern",
        r#"package demo;
        import java.lang.annotation.*;
        class Main {
            @Target(ElementType.TYPE_USE) @interface A {}
            static String test(Object o) {
                return switch (o) { case @A String s -> "hit"; default -> "none"; };
            }
            public static void main(String[] args) {
                System.out.println(test("") + test(1));
            }
        }"#,
    );
}

#[test]
fn switch_conditions_whose_yields_are_constant_compile() {
    compare_program(
        "constant-yield-conditions",
        r#"package demo;
        class Main {
            static int negated(int i) {
                int r = !(switch (i) { case 1: yield true; default: yield true; }) ? 1 : 2;
                if (!switch (i) { default -> true; }) r += 10;
                if (!switch (i) { default -> false; } && i > 0) r += 100;
                int x;
                if (!switch (i) { default -> { yield true; } }) System.out.println(x); else x = 3;
                return r + x;
            }
            static int crossed(int i) {
                int r = 0;
                if (switch (i) { default -> { try { yield true; } finally { r++; } } }) r += 10;
                if (switch (i) { default -> { synchronized ("a") { yield true; } } }) r += 100;
                if (!(switch (i) { default -> { try { yield false; } finally { r++; } } })) r += 1000;
                while (switch (i) { default -> { try { yield false; } finally { r++; } } }) r += 10000;
                if (switch (i) { case 1 -> { try { yield false; } finally { r++; } } default -> { try { yield true; } finally { r++; } } }) r += 20000;
                int x;
                if (switch (i) { default -> { try { yield true; } finally { r++; } } }) x = 3;
                return r + x;
            }
            public static void main(String[] args) {
                for (int i = 0; i < 3; i++)
                    System.out.println(negated(i) + " " + crossed(i));
            }
        }"#,
    );
}

#[test]
fn exhaustiveness_counts_permitted_subtypes_with_recursive_bounds() {
    compare_diagnostics(
        "switch-exhaustive-recursive-bounds",
        &[("Z.java", r#"import java.util.List;
public class Z {
    sealed interface I<T> permits A, C, E {}
    record A<T>(T t) implements I<T> {}
    record C<T extends Comparable<T>>(T t) implements I<T> {}
    record E<X extends Enum<X>>(X e) implements I<X> {}
    static String missing(I<? extends Enum<?>> i) {
        return switch (i) { case A<?> a -> "A"; case C<?> c -> "C"; };
    }
    static String covered(I<? extends Enum<?>> i) {
        return switch (i) { case A<?> a -> "A"; case C<?> c -> "C"; case E<?> e -> "E"; };
    }
    static int bound(I<? extends CharSequence> i) {
        return switch (i) { case A<? extends CharSequence>(var a) -> 1; case C<? extends CharSequence>(var c) -> 2; case E<?> e -> 3; };
    }
}
"#)],
        &[],
    );
}

#[test]
fn exhaustiveness_fits_generic_permitted_subtypes_to_the_selector() {
    compare_diagnostics(
        "switch-exhaustive-generic-sealed",
        &[(
            "X.java",
            r#"import java.util.List;
public class X {
    static boolean flag;
    sealed interface J<T> permits JA, JN, JS, JE {}
    record JA<T>(T t) implements J<T> {}
    record JN<T extends Number>(T t) implements J<T> {}
    static final class JS implements J<String> {}
    record JE<T, U>(T t, U u) implements J<T> {}
    sealed interface K<T, U> permits KA, KS, KD, KP {}
    record KA<T, U>(T t, U u) implements K<T, U> {}
    record KS<T, U>(T t, U u) implements K<U, T> {}
    record KD<T>(T t) implements K<T, T> {}
    record KP<T>(T t) implements K<T, String> {}
    sealed interface L<T> permits LA, LM {}
    record LA<T>(T t) implements L<T> {}
    sealed interface LM<T> extends L<T> permits L1, L2 {}
    record L1<T>(T t) implements LM<T> {}
    record L2<T extends Number>(T t) implements LM<T> {}
    sealed static abstract class P<T> permits PA, PN {}
    static final class PA<T> extends P<T> {}
    static final class PN<T extends Number> extends P<T> {}
    sealed interface Q<T> permits QA, QR, QW {}
    record QA<T>(T t) implements Q<T> {}
    record QR<T>(T t) implements Q {}
    record QW<T extends Number>(T t) implements Q<List<T>> {}
    record R<T>(J<T> j, int n) {}
    sealed interface V<T> permits VA, VR, VN {}
    record VA<T>(T t) implements V<T> {}
    record VR<T>(T t) implements V<T>, Runnable { public void run() {} }
    record VN<T extends Number>(T t) implements V<T>, Runnable { public void run() {} }

    static int fixed(J<Integer> j) {
        return switch (j) { case JA<Integer> a -> 1; case JN<Integer> n -> 2; case JE<Integer, ?> e -> 3; };
    }
    static int bound(J<String> j) {
        return switch (j) { case JA<String> a -> 1; case JS s -> 2; case JE<String, ?> e -> 3; };
    }
    static int boundMissing(J<String> j) {
        return switch (j) { case JA<String> a -> 1; case JE<String, ?> e -> 3; };
    }
    static int guarded(J<String> j) {
        return switch (j) { case JA<String> a -> 1; case JS s when flag -> 2; case JE<String, ?> e -> 3; };
    }
    static <X extends Number> int variable(J<X> j) {
        return switch (j) { case JA<X> a -> 1; case JN<X> n -> 2; case JE<X, ?> e -> 3; };
    }
    static <X> int unbounded(J<X> j) {
        return switch (j) { case JA<X> a -> 1; case JE<X, ?> e -> 3; };
    }
    static <X extends CharSequence> int other(J<X> j) {
        return switch (j) { case JA<X> a -> 1; case JS s -> 2; case JE<X, ?> e -> 3; };
    }
    static int wildcard(J<?> j) {
        return switch (j) { case JA<?> a -> 1; case JN<?> n -> 2; case JE<?, ?> e -> 3; };
    }
    static int upper(J<? extends Number> j) {
        return switch (j) { case JA<? extends Number> a -> 1; case JN<?> n -> 2; case JE<? extends Number, ?> e -> 3; };
    }
    static int lower(J<? super Integer> j) {
        return switch (j) { case JA<? super Integer> a -> 1; case JN<?> n -> 2; case JE<? super Integer, ?> e -> 3; };
    }
    static int raw(J j) {
        int r = 0;
        switch (j) { case JA a -> r = 1; case JN n -> r = 2; case JE e -> r = 3; }
        return r;
    }
    static <Z extends V<String> & Runnable> int intersection(Z v) {
        return switch (v) { case VR r -> 1; };
    }
    static <Z extends V<Integer> & Runnable> int intersectionMissing(Z v) {
        return switch (v) { case VR r -> 1; };
    }
    static int swapped(K<Integer, String> k) {
        return switch (k) { case KA<Integer, String> a -> 1; case KS<String, Integer> s -> 2; case KP<Integer> p -> 3; };
    }
    static int same(K<String, String> k) {
        return switch (k) { case KA<String, String> a -> 1; case KS<String, String> s -> 2; case KP<String> p -> 3; };
    }
    static int partial(K<Integer, Integer> k) {
        switch (k) { case KA<Integer, Integer> a -> { return 1; } case KS<Integer, Integer> s -> { return 2; } case KD<Integer> d -> { return 3; } }
    }
    static <X> int repeated(K<X, X> k) {
        return switch (k) { case KA<X, X> a -> 1; case KS<X, X> s -> 2; case KD<X> d -> 3; };
    }
    static int nested(L<String> l) {
        return switch (l) { case LA<String> a -> 1; case L1<String> b -> 2; };
    }
    static int nestedMissing(L<Integer> l) {
        return switch (l) { case LA<Integer> a -> 1; case L1<Integer> b -> 2; };
    }
    static int abstractClass(P<String> p) {
        return switch (p) { case PA<String> a -> 1; };
    }
    static int abstractClassMissing(P<Integer> p) {
        int r = 0;
        switch (p) { case PA<Integer> a -> r = 1; }
        return r;
    }
    static int rawSupertype(Q<String> q) {
        return switch (q) { case QA<String> a -> 1; };
    }
    static int wrapped(Q<List<Integer>> q) {
        return switch (q) { case QA<List<Integer>> a -> 1; };
    }
    static int component(R<String> r) {
        return switch (r) { case R(JA<String> a, int n) -> 1; case R(JS s, int n) -> 2; case R(JE<String, ?> e, int n) -> 3; };
    }
    static int componentMissing(R<String> r) {
        return switch (r) { case R(JA<String> a, int n) -> 1; case R(JE<String, ?> e, int n) -> 3; };
    }
    static int componentOther(R<Integer> r) {
        return switch (r) { case R(JA(var t), var n) -> 1; case R(JN(var t), var n) -> 2; case R(JE(var t, var u), var n) -> 3; };
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn exhaustiveness_infers_the_enclosing_types_of_permitted_inner_classes() {
    let diagnostics = compare_diagnostics(
        "switch-exhaustive-inner-sealed",
        &[(
            "X.java",
            r#"class X<T> {
    static abstract sealed class J<T1, T2> permits X.S, A {}
    static final class A extends J<Integer, String> {}
    final class S<U> extends J<T, U> {}
    static int missing(J<Integer, String> j) { return switch (j) { case A a -> 42; }; }
    static int covered(J<Integer, String> j) { return switch (j) { case A a -> 42; case X.S s -> 1; }; }
    static abstract sealed class K<T1> permits N.I, N.M.D, N.Q, N.P, B {}
    static final class B extends K<String> {}
    static class N<V extends Number> {
        final class I extends K<V> {}
        class M<W> { final class D extends K<W> {} }
        static final class P extends K<Integer> {}
        sealed class Q<Z> extends K<V> {}
        final class R<Z> extends Q<Z> {}
    }
    static int bounded(K<String> k) { return switch (k) { case B b -> 1; case N.M.D d -> 2; }; }
    static int nested(K<String> k) { return switch (k) { case B b -> 1; }; }
    static int number(K<Integer> k) { return switch (k) { case N.I i -> 1; case N.M.D d -> 2; case N.P p -> 3; }; }
    static int wildcard(K<? extends Number> k) { return switch (k) { case N.I i -> 1; case N.M.D d -> 2; case N.Q q -> 3; case N.P p -> 4; }; }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("not.exhaustive").count(), 3);
}

#[test]
fn exhaustiveness_casts_permitted_subtypes_from_the_captured_selector() {
    let diagnostics = compare_diagnostics(
        "switch-exhaustive-captured-selector",
        &[(
            "X.java",
            r#"class X {
    static abstract sealed class J<T1, T2> permits S, T {}
    static final class S<U> extends J<U, U> {}
    static final class T<U> extends J<U, U> {}
    static int wildcard(J<String, ?> j) { return switch (j) { case T t -> 1; }; }
    static int same(J<String, String> j) { return switch (j) { case T t -> 1; }; }
    static <I extends J<? extends String, ? super Integer>> int bound(I j) { return switch (j) { case T t -> 1; }; }
    interface Plugin {}
    sealed interface Node permits Expr, Plug {}
    sealed interface Expr extends Node permits Literal, Leaf, Un {}
    sealed interface Un extends Expr permits Leaf {}
    static final class Leaf implements Un, Expr {}
    static final class Literal implements Expr {}
    non-sealed interface Plug extends Node, Plugin {}
    static <P extends Node & Plugin> int empty(P p) { return switch (p) { case Plug q -> 1; }; }
}
"#,
        )],
        &[],
    );
    let repeated_pairs_overlap = common::javac_major() >= 24;
    assert_eq!(
        diagnostics.matches("not.exhaustive").count(),
        1 + usize::from(repeated_pairs_overlap)
    );
}

#[test]
fn exhaustiveness_keeps_inner_classes_with_dependent_and_multiple_bounds() {
    let diagnostics = compare_diagnostics(
        "switch-inner-bounds",
        &[(
            "X.java",
            r#"class X<T> {
    static abstract sealed class J<A,B> permits X.S, Z {}
    static final class Z<A,B> extends J<A,B> {}
    final class S<U extends T> extends J<T,U> {}
    static int missing(J<String,String> j) { return switch (j) { case Z z -> 1; }; }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("not.exhaustive").count(), 1);

    let diagnostics = compare_diagnostics(
        "switch-inner-multiple-lowers",
        &[(
            "Y.java",
            r#"class Y<T> {
    static abstract sealed class J<A,B> permits Y.S, Z {}
    static final class Z<A,B> extends J<A,B> {}
    final class S extends J<T,T> {}
    static <K extends J<? super Integer,? super String>> int missing(K j) {
        return switch (j) { case Z z -> 1; };
    }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("not.exhaustive").count(), 1);
}

#[test]
fn fallthrough_initializer_stops_at_intervening_break() {
    let result = compare_program("switch-break-before-capture", r#"package demo;
        import java.util.function.IntSupplier;
        class Main {
            static IntSupplier test(int n) {
                switch (n) {
                    case 0: int x = 2;
                    case 1: break;
                    default: x = 1; return () -> x;
                }
                return () -> 4;
            }
            public static void main(String[] args) {
                System.out.println(test(0).getAsInt() + test(2).getAsInt());
            }
        }"#);
    assert_eq!(result, b"5\n");
}

#[test]
fn case_lambda_cannot_read_a_bypassed_constant_initializer() {
    compare_diagnostics("switch-unassigned-constant-capture", &[("T.java", r#"
        import java.util.function.IntSupplier;
        class T {
            static IntSupplier test(int n) {
                switch (n) {
                    case 0: final int x = 2; return () -> x;
                    default: return () -> x;
                }
            }
        }"#)], &[]);
}

#[test]
fn failed_pattern_switch_arguments_discard_their_local_ranges_on_retry() {
    let work = Workspace::new("switch-retry-ranges");
    let source = r#"import java.util.function.Function;
class Test {
    static <X extends Number & Comparable<X>> X value() { return null; }
    @SafeVarargs static <T> T tail(T a, Function<String,T>... fs) { return a; }
    static String pick(Object o) { return "Object"; }
    static String pick(Comparable<?> o) { return "Comparable"; }
    static String test(Object o) {
        return pick(switch (o) {
            case Integer i -> 1;
            case String s -> 2;
            default -> tail(value(), s -> "s");
        });
    }
}
"#;
    fs::write(work.0.join("Test.java"), source).unwrap();
    for flags in [&[][..], &["-XDrawDiagnostics", "-g"][..]] {
        for mut compiler in [jdk("javac"), ravac()] {
            let output = compiler.current_dir(&work.0).args(flags).arg("Test.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{}", String::from_utf8_lossy(&output.stderr));
        }
    }
}

#[test]
fn default_only_primitive_switch_matches_host_javac() {
    // Some 21 updates reject selectors that javac 21 GA accepted.
    compare_diagnostics(
        "primitive-selector",
        &[(
            "T.java",
            r#"class T {
                int m(boolean x) { return switch (x) { default -> 1; }; }
                void n(double x) { switch (x) { default: break; } }
            }"#,
        )],
        &[],
    );
}

#[test]
fn legacy_switch_checks_selector_even_without_case_labels() {
    let errors = compare_diagnostics(
        "legacy-selector",
        &[(
            "T.java",
            r#"class T {
                int m(Long x) { return switch (x) { default -> 1; }; }
                void n(Object x) { switch (x) {} }
            }"#,
        )],
        &["--release", "17"],
    );
    assert!(errors.contains("compiler.misc.feature.pattern.switch"));
    let valid = compare_diagnostics(
        "legacy-selector-unboxing",
        &[(
            "T.java",
            "class T { <I extends Integer> void m(I x) { switch (x) {} } }",
        )],
        &["--release", "17"],
    );
    assert!(valid.is_empty());
}

#[test]
fn pattern_label_error_precedes_selector_check_in_the_same_file() {
    compare_diagnostics(
        "legacy-selector-recovery",
        &[(
            "T.java",
            r#"class T {
                void a(Long v) { switch (v) { default: break; } }
                void b(Object v) { switch (v) { case String s: break; default: break; } }
            }"#,
        )],
        &["--release", "17", "-XDshould-stop.at=FLOW"],
    );
}

#[test]
fn enum_map_keys_follow_the_order_of_lower() {
    let source = r#"package demo;
import java.lang.annotation.*;
import java.nio.file.*;
import java.util.concurrent.*;
class Main {
 int f = switch(TimeUnit.DAYS){ case HOURS -> 1; default -> 2; };
 static { switch(TimeUnit.DAYS){ case MINUTES: } }
 int a(TimeUnit u, StandardOpenOption o){ switch(u){ case DAYS: switch(o){ case READ: switch(u){ case SECONDS: } } break; case HOURS: switch(o){ case WRITE: } } return 0; }
 int b(TimeUnit u){ Runnable r=()->{ switch(u){ case NANOSECONDS: Runnable q=()->{ switch(u){case MICROSECONDS:}}; } }; Runnable s=()->{ switch(u){case MILLISECONDS:} }; return 0; }
 static class N { int c(RetentionPolicy p, TimeUnit u){ Runnable s=()->{ switch(u){case MILLISECONDS: switch(p){case CLASS:}} }; switch(p){ case SOURCE: } return switch(p){ case RUNTIME->switch(u){case DAYS->1; default->2;}; default->1; }; } }
 Object d(TimeUnit u, RetentionPolicy p){ Object o=new Object(){ int z=switch(p){ case CLASS->3; default->4;}; }; switch(p){ case SOURCE: } return o; }
 static class M { enum E { A(1){ int q(TimeUnit u){ switch(u){case DAYS: return 1; default: return 2;} } }, B(switch(TimeUnit.DAYS){ case HOURS->3; default->4; }); E(int i){} int q(TimeUnit u){ switch(u){case MINUTES: return 1; default: return 2;} } }
 int q(TimeUnit u){ if (false) switch(u){case SECONDS: return 1; } switch(u){case NANOSECONDS: return 1; default: return 2;} } M(TimeUnit u){ switch(u){case MICROSECONDS:} } { switch(TimeUnit.DAYS){case MILLISECONDS:} } int g=switch(TimeUnit.DAYS){case SECONDS->1; default->2;}; static int h=switch(TimeUnit.DAYS){case HOURS->1; default->2;}; }
 public static void main(String[] args) {
  Main m = new Main();
  for (TimeUnit u : TimeUnit.values()) System.out.println(m.a(u, StandardOpenOption.READ) + " " + m.f + new M(u).q(u) + M.E.A.q(u) + M.E.B.q(u) + new N().c(RetentionPolicy.RUNTIME, u));
 }
}"#;
    let classes = ["demo.Main", "demo.Main$1", "demo.Main$2", "demo.Main$N", "demo.Main$M", "demo.Main$M$E", "demo.Main$M$E$1"];
    common::compare_instructions("enum-map-key-order", source, &classes);
}

#[test]
fn selectors_with_bindings_or_branches_use_javacs_slots() {
    let source = r#"package demo;
class I11 { static int W,i; static Object O;
static int s1(){ return switch(O instanceof String t ? W : 1){ case 2 -> { int x=W; yield x; } default->{ int y=3; yield y; } }; }
static int s2(){ return switch((O instanceof String t && t.length()>W) ? "a" : "b"){ case "a" -> { int x=W; yield x; } default->{ int y=3; yield y; } }; }
static int s3(){ return i+switch(O instanceof String t ? W : 1){ case 2 -> { int x=W; yield x; } default->{ int y=3; yield y; } }; }
static int s4(){ switch(O instanceof String t ? W : 1){ case 2: int x=W; return x; default: int y=3; return y; } }
static int s5(){ switch(O instanceof String t ? "a" : "b"){ case "a": int x=W; return x; default: int y=3; return y; } }
static int s6(){ return switch(W){ case 2 -> { int x=O instanceof String t ? W : 1; yield x; } default->{ int y=O instanceof String t?t.length():2; int z=y; yield z; } }; }
static int s7(){ return switch(O instanceof String t ? O : "b"){ case Integer q when q>1 -> { int x=W; yield x; } default->{ int y=3; yield y; } }; }
static int s8(){ return (O instanceof String t ? W : 1)+switch(W){ case 2 -> { int x=W; yield x; } default->{ int y=3; yield y; } }; }
static int s9(){ return switch(O instanceof String t ? Thread.State.NEW : Thread.State.BLOCKED){ case NEW -> { int x=W; yield x; } default->{ int y=3; yield y; } }; }
}
class I12 { static int W,i; static boolean c; static Object O; static Thread.State E;static void u(){}
static int e1(){ switch(c?Thread.State.NEW:E){ case NEW: return 1; default: return 2; } }
static int e2(){ return W+switch(c?Thread.State.NEW:E){ case NEW -> 1; default -> 2; }; }
static int e3(){ return W+switch(switch(i){case 1->E; default->{ try { u(); yield E; } catch(RuntimeException x){ yield Thread.State.NEW; } }}){ case NEW -> 1; default -> 2; }; }
static int e4(){ return W+switch(switch(i){case 1->E; default->{ Thread.State q=E; yield q; }}){ case NEW -> 1; default -> { try { u(); yield 2; } finally { u(); } } }; }
static boolean e5(){ if (switch(c?E:Thread.State.NEW){ case NEW->c; default->{ int k=1; yield k>W; } }) return true; return false; }
static int f1(){ return switch(switch(i){case 1->"a"; default->{ String q="b"; yield q; }}){ case "a" -> 1; default -> {int y=W; yield y;} }; }
static int f2(){ return switch(O instanceof String s && s.length()>1 ? s : "z"){ case "a" -> 1; case String q when q.length()>2 -> 4; default -> {int y=W; yield y;} }; }
static int f3(Object o){ switch(o instanceof String s ? s : "z"){ case "a": int z=1; return z; case "b": u(); default : {int y=W; return y;} } }
static int f4(Object o){ switch(o instanceof Integer s ? s : W){ case 1: int z=1; return z; case 2: u(); default : {int y=W; return y;} } }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("selector-slots", source, &["demo.I11", "demo.I12"]);
}

#[test]
fn yielded_conditionals_get_javacs_intersection_cast() {
    let source = r#"package demo;
import java.util.function.*;
class I18 { static int i; static final String S="w"; static String s; static Object o; static <T> T id(T t){return t;} static <A> A sup(Supplier<A> s){return s.get();}
static void g1(boolean t){ var x=id(switch(i){ case 1->t?t:S; default->S; }); }
static void g2(boolean t){ var x=id(switch(i){ case 1->t?t:s; default->S; }); }
static void g3(boolean t){ var x=id(t?t:S); }
static void g4(boolean t){ var x=id(t?(t?t:S):S); }
static void g5(boolean t){ var x=id(t?(t?t:S):1); }
static void g6(boolean t){ var x=sup(()->t?t:S); }
static void g7(boolean t){ var x=sup(()->{ return t?t:S; }); }
static void g8(boolean t){ var x=sup(()->t?(t?1:S):S); }
static void g9(boolean t){ var x=id(switch(i){ case 1->t?S:t; default->S; }); }
static void h1(boolean t){ var x=id(switch(i){ case 1->t?t:1; default->S; }); }
static void h2(boolean t){ var x=id(switch(i){ case 1->{ yield t?t:S; } default->S; }); }
static void h3(boolean t){ var x=id(switch(i){ case 1->switch(i){case 2->t;default->S;}; default->S; }); }
static void h4(boolean t){ var x=switch(i){ case 1->t?t:S; default->S; }; }
static void h5(boolean t){ Object x=switch(i){ case 1->t?t:S; default->S; }; }
static void h6(boolean t){ java.io.Serializable x=switch(i){ case 1->t?t:S; default->S; }; }
static void h7(boolean t){ Comparable<?> x=id(switch(i){ case 1->t?t:S; default->S; }); }
static void h8(boolean t){ var x=id(switch(i){ case 1->t?t:(s==null?S:1); default->S; }); }
static void h9(boolean t,Integer w){ var x=id(switch(i){ case 1->t?w:null; default->id("a"); }); }
static void j1(boolean t,Integer w){ var x=id(switch(i){ case 1->t?w:1L; default->2.0; }); }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("yielded-intersection-cast", source, &["demo.I18"]);
}

#[test]
fn enum_maps_number_switches_that_only_gen_drops() {
    let source = r#"package demo; import java.util.concurrent.TimeUnit;
class K4 { static final boolean F=false; static int c; 
static void m1(TimeUnit u){ if (F) { switch(u){ case NANOSECONDS: c++; } new Object(){}; } switch(u){ case HOURS: c++; } }
}
class K5 { static final boolean F=false; static int c; 
static void m1(TimeUnit u){ if (F) { switch(u){ case NANOSECONDS: c+=new Object(){int g(){return 1;}}.g(); } } switch(u){ case HOURS: c++; } }
}
class K6 { static final boolean F=false; static int c; 
static void m1(TimeUnit u){ if (F) { switch(u){ case NANOSECONDS: new Object(){}; } } switch(u){ case HOURS: c++; } }
}
class Main { public static void main(String[] a) { } }"#;
    let classes = ["K4", "K4$2", "K5", "K5$2", "K6", "K6$2"].map(|c| format!("demo.{c}"));
    common::compare_instructions("dropped-enum-switches", source, &classes.each_ref().map(|c| &**c));
}

#[test]
fn enum_maps_follow_the_order_in_which_lower_reaches_lambdas_and_their_classes() {
    let source = r#"package demo;
class T { static int i; static E e = E.K; static G g = G.K; static void run(Runnable r) { r.run(); }
static void a() { run(() -> { class L { void z() { switch (e) { case L: i++; default: } } } new L().z(); });
    run(() -> { new Object() { void z() { run(() -> { switch (e) { case O: i++; default: } }); switch (g) { case M: i++; default: } } }.z(); }); }
interface If { static void d() { switch (e) { case N: i++; default: } } }
static void b() { try { int k; } catch (RuntimeException x) { run(() -> { switch (g) { case O: i++; default: } }); switch (g) { case L: i++; default: } } } }
class U { static int i; static void m(E e) { try { int k; } catch (RuntimeException x) { switch (e) { case O: i++; default: } } } }
enum E { K, L, M, N, O } enum G { K, L, M, N, O }
class Main { public static void main(String[] a) { } }"#;
    let classes = ["T", "T$1L", "T$1", "T$2", "T$If", "U", "U$1"].map(|c| format!("demo.{c}"));
    common::compare_instructions("lambda-enum-switches", source, &classes.each_ref().map(|c| &**c));
}

#[test]
fn conditions_keep_the_goto_after_the_temporaries_of_a_switch() {
    let source = r#"package demo; import java.util.concurrent.TimeUnit;
class T { static boolean a, b; static final boolean F = false, K = true; static TimeUnit t;
static void m1(int[] x) { for (int v : x) { if (switch ("") { default -> F && a; }) { } } }
static void m2(Object o, int[] x) { for (int v : x) { if (switch (o) { case null, default -> F && a; }) { } } }
static void m3(int[] x) { for (int v : x) { if (switch (v) { default -> F && a; }) { } } }
static void m4(int x) { do { x--; } while ((F && b) || (F ? (switch (t) { case DAYS -> a; default -> b; }) : a)); }
static void m5(int x) { do { x--; } while (switch (t) { case HOURS -> a; default -> b; }); }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("switch-condition-temporaries", source, &["demo.T", "demo.T$1"]);
}

#[test]
fn classes_in_dead_branches_map_no_enum_constants() {
    let source = r#"package demo;
class T { static final boolean K = true; static int i; static E e;
static void a() { if (false) { new Object() { void z() { switch (e) { case A: i++; case B: i++; } } }.z(); } switch (e) { case B: i++; } }
static void b() { if (!K) { class L { void z() { switch (e) { case C: i++; } } } new L().z(); } switch (e) { case D: i++; } } }
class U { static E e; static int i; static void a() { if (false) { new Object() { void z() { switch (e) { case A: i++; } } }.z(); } } }
enum E { A, B, C, D }
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("dead-class-enum-map", source, &["demo.T"]);
}

#[test]
fn dropped_enum_switches_name_no_map_class() {
    let source = r#"package demo;
class T { static int i; static E e;
static class A { static void a() { if (false) { new Object() { }.hashCode(); switch (e) { case A: i++; } } } }
static class B { static void a() { switch (e) { case B: i++; } } } }
enum E { A, B }
class Main { public static void main(String[] a) { } }"#;
    common::compare_class_files(
        "dropped-enum-map-class",
        &[("Main.java", source)],
        &["demo.T$A"],
    );
}

#[test]
fn enum_map_class_is_listed_where_the_code_names_it() {
    let source = r#"package demo;
class T { static E e; static int i; static class A { } static class B { }
static class C { static void a() { new A(); switch (e) { case B: i++; } new B(); } } }
enum E { A, B }
class Main { public static void main(String[] a) { } }"#;
    let workspace = Workspace::new("enum-map-inner-order");
    fs::write(workspace.0.join("Main.java"), source).unwrap();
    let listed = |mut compiler: std::process::Command, out: &str| {
        success(compiler.current_dir(&workspace.0).args(["-d", out, "Main.java"]));
        let text = common::javap(&workspace.0.join(out), "demo.T$C");
        let entries = text.split("InnerClasses:").nth(1).unwrap().lines();
        entries.map(|l| l.split("//").last().unwrap().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(listed(ravac(), "ours"), listed(jdk("javac"), "reference"));
}

#[test]
fn dropped_enum_switches_without_constants_still_map_the_enum() {
    let source = r#"package demo;
class T { static boolean a; static E e;
static void m() { if (true) throw new RuntimeException("x"); while (switch (e) { default -> !a; }); } }
class U { static E e = E.B; static G g = G.C; static int i;
static void m() { try { int k; } catch (IllegalStateException x) { switch (e) { } } switch (e) { case B: switch (g) { case A: i++; } } } }
enum E { A, B } enum G { A, B, C }
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("dropped-enum-default", source, &["demo.T", "demo.T$1", "demo.U", "demo.U$1"]);
}

#[test]
fn arms_that_only_gen_drops_keep_their_enum_constants() {
    let source = r#"package demo; import java.util.concurrent.TimeUnit;
class T { static final boolean K = true, F = false; static boolean b; static TimeUnit t; static long l; static int i;
static void a() { l = (!(K || b)) ? switch (t) { case DAYS -> 1; default -> l; } : 2 * l; }
static void b() { l = F ? switch (t) { case SECONDS -> 1; default -> l; } : 2 * l; }
static void c() { switch (t) { case HOURS: i++; } } }
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("gen-dropped-arm", source, &["demo.T", "demo.T$1"]);
}

#[test]
fn falling_past_a_constant_local_emits_no_goto() {
    let source = r#"package demo;
class H1 { static boolean c() { return true; } static void f() {} static String str; static final boolean T = true, D = false;
 static void a(int k) { switch (k) { case 7: final int l = 3; case 1: f(); break; default: break; } }
 static void b(int k) { switch (str) { case "BB": case "Aa": final int l = 3; case "a": default: final int m = 3; f(); break; } }
 static void d(int k) { switch (k) { case 7: int l; case 1: f(); break; default: break; } }
 static void e(int k) { switch (k) { case 7: final int l = 3; default: f(); } }
 static void g(int k) { if (c()) { final int l = 3; } f(); }
 static void h(int k) { if (c()) { final int l = 3; } else f(); f(); }
 static void i(int k) { switch (k) { case 7: { final int l = 3; } case 1: f(); } }
}
class Main { public static void main(String[] x) { H1.a(7); H1.str = "a"; H1.b(0); H1.e(7); H1.i(7); } }"#;
    common::compare_instructions("constant-case-local", source, &["demo.H1"]);
}

#[test]
fn unreachable_jumps_report_errors_without_raw_diagnostics() {
    let workspace = Workspace::new("switch-unreachable-jumps");
    for (body, error) in [
        (
            "switch (o) { case Integer x: while (true) { return; if (k > 2) break; } default: f(3); }",
            "unreachable statement",
        ),
        (
            "while (true) { break; try { f(1); } finally { break; A: B: for (;;) { continue A; } } }",
            "not a loop label",
        ),
    ] {
        let source = format!("class Main {{ static void f(int i) {{}} static void m(Object o, int k) {{ {body} }} }}");
        fs::write(workspace.0.join("Main.java"), source).unwrap();
        let output = ravac().current_dir(&workspace.0).args(["-d", "ours", "Main.java"]).output().unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(errors.contains(error), "{errors}");
    }
}
