mod common;

use common::*;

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
