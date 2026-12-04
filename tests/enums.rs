mod common;

use common::*;

#[test]
fn abstract_methods_without_constant_bodies_match_javac() {
    compare_diagnostics(
        "enum-abstract",
        &[
            ("Empty.java", "enum Empty { ; abstract void m(); }\n"),
            ("Plain.java", "enum Plain { A, B; abstract void m(); }\n"),
            (
                "Bodies.java",
                "enum Bodies { A { void m() {} }, B { }; abstract void m(); }\n",
            ),
            (
                "Constant.java",
                "enum Constant {\n    X,\n    Y {\n        abstract void test();\n    };\n}\n",
            ),
            ("Holder.java", "class Holder { abstract void m(); }\n"),
        ],
        &[],
    );
}

#[test]
fn keywords_as_identifiers_match_javac() {
    compare_diagnostics(
        "keyword-names",
        &[(
            "Main.java",
            "class Main {\n    int enum = 0;\n    int assert;\n}\n",
        )],
        &[],
    );
}

#[test]
fn abstract_enum_with_constant_bodies_runs_like_javac() {
    compare_program(
        "enum-bodies",
        r#"package demo;
        public class Main {
            enum Op {
                PLUS { int apply(int a, int b) { return a + b; } },
                TIMES { int apply(int a, int b) { return a * b; } };
                abstract int apply(int a, int b);
            }
            public static void main(String[] args) {
                for (Op op : Op.values()) System.out.println(op + " " + op.apply(3, 4));
            }
        }
    "#,
    );
}

#[test]
fn enum_constants_and_members_follow_javacs_separator_rules() {
    compare_diagnostics(
        "enum-member-order",
        &[
            (
                "Before.java",
                "enum Before { Before(String arg) {} A(\"x\"); }",
            ),
            ("After.java", "enum After { A; int n; B, C; }"),
            ("Field.java", "enum Field { private String name; }"),
            ("Duplicate.java", "enum Duplicate { A; A, A; }"),
            ("Argument.java", "enum Argument { A(,B) }"),
            ("Broken.java", "enum Broken { A ) { } }"),
            (
                "Valid.java",
                "enum Valid { Valid, A {}; Valid() {} Valid field; }",
            ),
        ],
        &[],
    );
}
