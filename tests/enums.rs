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

#[test]
fn overloaded_enum_constructors_are_selected_by_applicability() {
    let output = compare_program(
        "enum-overloaded-constructors",
        r#"package demo;
enum Kind {
    A(1), B("s"), C(null, 2), D((Object) "o", 3);
    final String chosen;
    Kind(int x) { chosen = "int"; }
    Kind(String s) { chosen = "String"; }
    <T> Kind(T t, int y) { chosen = "generic " + t; }
}
public class Main {
    public static void main(String[] args) {
        for (Kind k : Kind.values()) System.out.println(k + " " + k.chosen);
    }
}"#,
    );
    assert_eq!(output, b"A int\nB String\nC generic null\nD generic o\n");
}

#[test]
fn static_imports_find_member_types_inherited_by_source_enums() {
    compare_diagnostics(
        "enum-inherited-member-import",
        &[
            (
                "p/Base.java",
                "package p;\npublic interface Base { interface Listener { void on(); } class Nested {} }\n",
            ),
            (
                "p/Holder.java",
                "package p;\npublic class Holder { public enum Violation implements Base { A } }\n",
            ),
            (
                "p/Use.java",
                "package p;\nimport static p.Holder.Violation.Listener;\nimport static p.Holder.Violation.*;\npublic class Use { static void m(Listener l, Nested n) { l.on(); } }\n",
            ),
        ],
        &[],
    );
}

#[test]
fn constant_bodies_switch_on_their_enum_through_a_map() {
    let source = r#"package demo;
enum Main {
    A {
        int pick(Main m) {
            Runnable r = () -> { switch (m) { case B: System.out.println("b"); break; default: } };
            r.run();
            return switch (m) { case B -> nested(m); default -> 1; };
        }
        int nested(Main m) {
            return new Object() { int f() { switch (m) { case B: return 7; default: return 8; } } }.f();
        }
    },
    B;
    int pick(Main m) { switch (m) { case A: return 3; default: return 4; } }
    public static void main(String[] args) {
        for (Main m : values()) System.out.println(A.pick(m) + B.pick(m));
    }
}"#;
    let classes = ["demo.Main", "demo.Main$1", "demo.Main$1$1", "demo.Main$2"];
    compare_instructions("constant-body-switch", source, &classes);
}
