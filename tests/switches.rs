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
