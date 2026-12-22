mod common;

use common::{Workspace, compare_diagnostics, ravac};

#[test]
fn members_are_entered_before_nested_classes() {
    compare_diagnostics(
        "enter-order-nested",
        &[(
            "M.java",
            r#"class M extends Q0 {
                class B extends Q1 implements Q2 { A1 x;
                    class C { A2 x; }
                    A3 y; <T extends Q3> void f() {} }
                class D { A4 x; }
                A5 y;
                @interface I { Q4 v(); }
            }
            class N { A6 z; class E { A7 q; } }"#,
        )],
        &[],
    );
}

#[test]
fn type_annotations_are_resolved_after_declaration_annotations() {
    compare_diagnostics(
        "enter-order-type-annotations",
        &[(
            "S.java",
            r#"import java.util.List;
            @U class S<@U1 T extends @U2 Object> extends @U0 Object {
                @V List<@U3 String> f;
                <@U5 X extends @U6 Object> List<@U4 String> m(List<@U7 String> p) { return null; }
                class In<@U8 Z extends @U9 Object> { List<@V1 String> g; }
            }"#,
        )],
        &[],
    );
}

#[test]
fn annotation_names_are_resolved_with_their_values() {
    compare_diagnostics(
        "enter-order-annotation-values",
        &[(
            "E.java",
            r#"class E {
                @Undefined private int f1;
                @String private int f2;
                @Annot(@Undefined) private int f3;
                @Primitive(@Undefined) private int f5;
                @interface Annot { Undefined value(); }
                @interface Primitive { int value(); }
            }"#,
        )],
        &[],
    );
}

#[test]
fn body_type_annotations_are_validated_after_their_class() {
    compare_diagnostics(
        "enter-order-validation",
        &[(
            "D.java",
            r#"import java.lang.annotation.*;
            class D {
                Object e1 = new @DA int[5];
                Object e2 = new @DA Object() { };
                @DA int[] f;
                class B<@DA X> { <@DA Y> void f() { Object o = new @DA String[1]; } }
                void m() { new @DA Object(); }
            }
            @interface DA { }
            @Target(ElementType.METHOD) @interface MA { }"#,
        )],
        &[],
    );
}

#[test]
fn annotations_are_validated_despite_missing_types() {
    compare_diagnostics(
        "enter-order-missing-validation",
        &[(
            "B.java",
            r#"class B {
                @interface X { }
                @Target(ElementType.METHOD) @interface Y { }
                void m(@X B this) {}
                void n(Missing x) {}
                @Missing @Missing int f;
                @Y int g;
            }"#,
        )],
        &[],
    );
}

#[test]
fn packages_cannot_share_a_name_with_a_class() {
    compare_diagnostics(
        "package-clash",
        &[
            (
                "java/lang/String/E.java",
                "package java.lang.String;\n\nclass E {}\n",
            ),
            (
                "java/lang/Object/x/F.java",
                "package java.lang.Object.x;\n\nclass F {\n    int x = \"s\";\n}\n",
            ),
            ("ok/G.java", "package ok;\n\nclass G {}\n"),
        ],
        &[],
    );
}

#[test]
fn import_errors_allow_attribution_but_stop_flow() {
    let sources = &[(
        "P.java",
        r#"package p;
        import static p.H.m;
        class H { private static void m() {} }
        class P { int f() { int x; m(); return x; }
            void g() throws Exception { try (AutoCloseable a = () -> {}) {} } }"#,
    )];
    for flags in [
        &["-Xlint:try"][..],
        &["--should-stop=at=PROCESS"],
        &["--should-stop=at=FLOW"],
    ] {
        compare_diagnostics("enter-order-import", sources, flags);
    }
}

#[test]
fn plain_import_errors_stop_flow() {
    let workspace = Workspace::new("plain-import-flow");
    std::fs::write(
        workspace.0.join("P.java"),
        "package p; import static p.P.missing; class P { int f() { int x; return x; } }",
    )
    .unwrap();
    let stderr = |mut compiler: std::process::Command| {
        let output = compiler.current_dir(&workspace.0).args(["-d", "out", "P.java"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    let message = stderr(ravac());
    assert_eq!(message, stderr(common::jdk("javac")));
    assert!(message.ends_with("1 error\n"), "{message}");
}

#[test]
fn access_error_in_later_body_preserves_earlier_flow_warning() {
    compare_diagnostics(
        "enter-order-body-flow",
        &[
            (
                "A.java",
                "class A { void f() throws Exception { try(AutoCloseable a = () -> {}) {} } }",
            ),
            (
                "q/H.java",
                "package q; public class H { private static class N {} }",
            ),
            ("B.java", "class B { void g() { q.H.N n; } }"),
        ],
        &["-Xlint:try"],
    );
}

#[test]
fn public_top_level_types_use_the_source_filename() {
    compare_diagnostics(
        "public-top-level-filenames",
        &[
            (
                "p/Types.java",
                "package p; public class Types { public enum Nested {} } class Helper {}",
            ),
            (
                "p/Extra.java",
                "package p; public @ /*comment*/ interface Marker {} public enum Choice {}",
            ),
            (
                "q/Other.java",
                "package q; public record Pair(int x) {} public interface Task {} public class Wrong {}",
            ),
        ],
        &[],
    );
}

#[test]
fn filename_errors_precede_inheritance_and_body_diagnostics() {
    for (name, source) in [
        ("cycle", "public class Other extends Other {}"),
        ("parent", "public class Other extends Missing {}"),
        (
            "annotation",
            "@Unknown public class Other { int v = \"\"; }",
        ),
        (
            "throws",
            "public class Other { void f() throws Missing { bad(); } }",
        ),
    ] {
        compare_diagnostics(&format!("filename-{name}"), &[("File.java", source)], &[]);
    }
}

#[test]
fn member_supertypes_complete_their_qualifier() {
    let base = "package p; class A implements B { public interface I {} }";
    for (import, ty) in [
        ("", "A.I"),
        ("import p.A.I;", "I"),
        ("import p.A.*;", "I"),
        ("import static p.A.I;", "I"),
    ] {
        let source = format!("package p; {import} interface B extends {ty} {{}}");
        let sources = [("p/B.java", source.as_str()), ("p/A.java", base)];
        assert!(
            compare_diagnostics("member-supertype-cycle", &sources, &[])
                .contains("compiler.err.cyclic.inheritance")
        );
        let valid = [
            sources[0],
            ("p/A.java", "package p; class A { public interface I {} }"),
        ];
        assert!(compare_diagnostics("member-supertype-ok", &valid, &[]).is_empty());
    }
}

#[test]
fn private_supertype_access_is_reported_in_cycle_completion_order() {
    let owner = "class Other { private interface I {} private static class Inner { private interface I {} } }";
    for header in [
        "implements X.P, Other.I",
        "implements Other.I, X.P",
        "extends X implements Other.I",
        "extends X.A implements Other.Inner.I",
    ] {
        let source = format!(
            "class X {header} {{ private interface P {{}} static class A {{}} }} {owner}"
        );
        let errors = compare_diagnostics(
            "private-supertype-cycle",
            &[("X.java", &source)],
            &[],
        );
        assert!(errors.contains("compiler.err.report.access"));
        assert!(errors.contains("compiler.err.cyclic.inheritance"));
    }
}

#[test]
fn cyclic_qualifiers_suppress_private_access_cascades() {
    let owner = "class Q extends Q { static class Y { private interface I {} } }";
    let user = "class X extends X implements Q.Y.I {}";
    for source in [
        format!("{user} {owner}"),
        format!("{owner} {user}"),
        format!("class R extends Q {{}} {user} class Q extends R {{ static class Y {{ private interface I {{}} }} }}"),
        "class X extends Y implements Y.I {} class Y extends X { private interface I {} }".into(),
        "class X extends Q implements X.P, Q.Y.I { interface P {} }
         class Q { static class Y { private interface I {} } }".into(),
    ] {
        let errors = compare_diagnostics(
            "cyclic-supertype-access",
            &[("X.java", &source)],
            &[],
        );
        assert!(errors.contains("compiler.err.cyclic.inheritance"));
        assert!(!errors.contains("compiler.err.report.access"));
    }
}

#[test]
fn intersecting_member_supertype_cycles_report_one_error() {
    let text = compare_diagnostics(
        "member-supertype-intersecting-cycles",
        &[(
            "A.java",
            "interface A extends B.I, C.I {} interface B extends A { interface I {} } interface C extends A { interface I {} }",
        )],
        &[],
    );
    assert!(text.contains("compiler.err.cyclic.inheritance: B"));
}

#[test]
fn qualified_supertypes_see_only_completed_bases() {
    for (left, right) in [
        (
            "interface A extends B.M { interface K {} }",
            "interface B extends A.K, A.N { interface M { interface N {} } }",
        ),
        (
            "class A extends B.M { interface K {} }",
            "class B implements A.K, A.N { static class M { interface N {} } }",
        ),
        (
            "class A extends Base implements B.M { interface K {} }",
            "class B implements A.K, A.N { interface M {} }",
        ),
        (
            "class A extends B.M { interface K {} }",
            "class B implements A.K, A.N.Sub { static class M { interface N { interface Sub {} } } }",
        ),
    ] {
        let source = format!("class Base {{ interface N {{}} }} {left} {right}");
        compare_diagnostics("partial-header-member", &[("T.java", &source)], &[]);
    }
}

#[test]
fn distinct_cycles_finish_in_qualified_lookup_order() {
    let mut source = String::from("class T { static class Root implements C1.B1, C2.B2 {}");
    for i in [1, 2] {
        source.push_str(&format!(
            "static class A{i} {{ interface B{i} {{ interface D{i} {{}} }} }}
             static class C{i} extends A{i} implements Z{i}.Y{i}, Z{i}.D{i} {{}}
             static class X{i} {{ interface Y{i} {{ interface W{i} {{}} }} }}
             static class Z{i} extends X{i} implements C{i}.B{i}, C{i}.W{i} {{}}"
        ));
    }
    source.push('}');
    compare_diagnostics("disjoint-header-cycles", &[("T.java", &source)], &[]);
}

#[test]
fn duplicate_classes_do_not_enter_members() {
    compare_diagnostics(
        "duplicate-class-members",
        &[
            ("X.java", "class X {}"),
            (
                "Y.java",
                r#"@Deprecated class X {
                class Inner {} Missing field;
                void f() {} void f() {}
            }
            class Y { X.Inner field; }"#,
            ),
        ],
        &[],
    );
    compare_diagnostics(
        "duplicate-class-before-qualified-new",
        &[(
            "X.java",
            "class A { class I {} } class D {} class D {} class X { Object f(A a) { return a.new I() {}; } }",
        )],
        &[],
    );
}

#[test]
fn nested_name_clashes_follow_lexical_scope() {
    compare_diagnostics(
        "nested-name-clashes",
        &[(
            "X.java",
            r#"package p;
            @interface X { interface T { class T {} } }
            class Z {
                static { class L { class L {} } }
                void m(int a, String... b) { class L { class L {} } unknown(); }
                class A$B {} class A { class B {} }
            }"#,
        )],
        &[],
    );
}

#[test]
fn rich_names_identify_declarations_in_their_package() {
    compare_diagnostics(
        "nested-class-rich-name",
        &[("A.java", "package sample; class A { static class A {} }")],
        &["--diags=formatterOptions=simpleNames"],
    );
}

#[test]
fn local_type_conflicts_follow_block_scope() {
    compare_diagnostics(
        "duplicate-local-types",
        &[(
            "X.java",
            r#"class X {
            void f(int n) {
                class Local { int a; }
                { @Deprecated final class Local { Missing x; int b; } }
                Runnable r = () -> { interface Local {} };
                new Local().b = 1;
            }
            void same() { class L {} @Deprecated final class L { Missing v; int x; } new L().x = 1; L.Absent v; }
            Object o = new Object() { { interface T {} class T {} } };
            Runnable r = () -> { class R {} class R {} };
            { Runnable block = () -> { class R {} class R {} }; }
            int n = switch (0) { default -> { class S {} class S {} yield 0; } };
        }"#,
        )],
        &[],
    );
    compare_diagnostics(
        "local-class-missing-supertype",
        &[(
            "X.java",
            "class X { void f() { class L extends Missing { void t() {} } L x = null; x.t(); } }",
        )],
        &[],
    );
}

#[test]
fn missing_local_type_preserves_independent_attribution_errors() {
    compare_diagnostics(
        "missing-local-type",
        &[(
            "C.java",
            r#"class C {
    static class NumberBox<T extends Number> { NumberBox(T x) {} }
    void use(String s) {}
    void use(String s, int n) {}
    void test(boolean cond) {
        Missing<?> a = new NumberBox<>("");
        Missing b = b;
        b.call(badArg);
        b[0]++;
        b = use("");
        int r = use(b);
        int s = use(b, cond ? 1 : 2);
        int t = b[0] + 1;
        int u = use(b, cond ? 1 : "");
        int v = use("" + b, cond ? 1 : 2);
        Object ref = b[0]::call;
        new Object() { void run() { b.call(); b++; } };
        try (b) {}
        int later = missingInt;
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn failed_local_arguments_preserve_independent_errors_and_flow() {
    let source = r#"class C {
    void use(String s, int n) {}
    String text() { return ""; }
    void test(boolean b) {
        Missing u;
        int a = use(u, b ? 1.0 : 2);
        int c = use(u, b ? 1 : text());
        int d = use(u, b ? null : 1);
        int e = use((u == 0), b ? 1 : 2);
        Object ref = u[0]::call;
        pair(u, Unknown::no);
        pair(u, Hidden.empty());
        pair(other, u);
    }
    void pair(String a, String b) {}
}
class Hidden { private static void empty() {} }"#;
    let workspace = Workspace::new("failed-local-plain");
    std::fs::write(workspace.0.join("C.java"), source).unwrap();
    for (flags, count) in [(&[][..], 5), (&["-XDshould-stop.at=FLOW"][..], 6)] {
        compare_diagnostics("failed-local-flow", &[("C.java", source)], flags);
        let output = ravac()
            .current_dir(&workspace.0)
            .args(flags)
            .arg("C.java")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let plain = String::from_utf8(output.stderr).unwrap();
        assert!(plain.contains("symbol:   class Missing"), "{plain}");
        assert!(plain.contains("symbol:   variable other"), "{plain}");
        assert!(plain.ends_with(&format!("{count} errors\n")), "{plain}");
        assert!(plain.contains("symbol:   variable Unknown"), "{plain}");
        assert!(plain.contains("'void' type not allowed here"), "{plain}");
        assert!(
            plain.contains("empty() has private access in Hidden"),
            "{plain}"
        );
        if count == 6 {
            assert!(
                plain.contains("C.java:6: error: variable u might not have been initialized"),
                "{plain}"
            );
        }
    }
}

#[test]
fn duplicate_variables_follow_declaration_and_initializer_scopes() {
    compare_diagnostics(
        "duplicate-variable-scopes",
        &[(
            "C.java",
            r#"package p;
class C {
    int x, x;
    C(int x, long x) {}
    void f(String x) { int x = missing; }
    static { int i; int i = missing; }
    void g() { { int n; } { int n; } }
    { int i; int i = missing; }
    class N { int x, x; N(int n, String n) { int n; } }
    class D { int x; static final int x=2; static int y=x; }
}
enum E { X, X; }
interface I { int x = 0, x = 1; }
@interface A { int x = 0, x = 1; }
record R(int a) { static long x; static Object x; }
"#,
        )],
        &[],
    );
}

#[test]
fn imports_are_checked_after_the_first_class() {
    compare_diagnostics(
        "enter-order-import-check",
        &[(
            "B.java",
            r#"import missing.pkg.*;
            class A { Q1 a; }
            public class B extends Q2 { Q3 b; class J extends Q4 {} }"#,
        )],
        &[],
    );
}

#[test]
fn local_static_types_report_flow_errors_with_their_top_level_class() {
    compare_diagnostics(
        "enter-order-local-static-flow",
        &[(
            "W.java",
            r#"public class W {
                static Object f() throws Exception { return null; }
                class In { void g() { int x; x++; } }
                void m() {
                    interface R { static void g() { f(); } }
                    record S(int a) { static Object o = f(); }
                    enum E { A; E() throws Exception {} }
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn static_field_annotations_reject_forward_references() {
    compare_diagnostics(
        "enter-order-annotation-forward-ref",
        &[(
            "X.java",
            r#"@interface Annot { int foo(); }
            public class X {
                @Annot(foo = www) static final int zzz = 0;
                static final int www = 0;
                @Annot(foo = vvv) final int uuu = 0;
                final int vvv = 0;
                @Annot(foo = sss) void m() {}
                static final int sss = 1;
            }"#,
        )],
        &[],
    );
}

#[test]
fn supertypes_reject_wildcard_arguments() {
    compare_diagnostics(
        "enter-order-wildcard-supertype",
        &[(
            "V.java",
            r#"import java.util.*;
            public class V<T> extends Vector<? super V<int[]>> implements Comparable<?>, List<? extends String> {}
            class W extends java.util.ArrayList<?> { class I<T> {} class J extends W.I<?> {} }
            enum E implements Comparator<?> { A }"#,
        )],
        &[],
    );
}

#[test]
fn unknown_annotations_in_bodies_allow_attribution() {
    compare_diagnostics(
        "enter-order-body-annotations",
        &[(
            "Q.java",
            r#"public class Q {
                void m() {
                    @Z String s = null;
                    int x = "a";
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn header_annotations_follow_direct_bases_before_type_arguments_and_import_checks() {
    compare_diagnostics(
        "header-annotation-queue",
        &[("X.java", r#"import missing.pkg.*;
@A class X extends P<Q> {}
@B class P<T> {}
@C class Q {}"#)],
        &[],
    );
    compare_diagnostics(
        "header-annotation-before-bound",
        &[("X.java", "@A class X<T extends P> {} @B class P {}")],
        &[],
    );
    compare_diagnostics(
        "header-type-annotation-before-parent",
        &[("X.java", "class X extends @A P<M> {} @B class P<T> {}")],
        &[],
    );
    compare_diagnostics(
        "header-annotation-across-files",
        &[
            ("X.java", "import pkg.A; @A class X extends P<String> {}"),
            ("P.java", "import pkg.B; @B class P<T> {}"),
        ],
        &[],
    );
}

#[test]
fn removal_warning_keeps_import_errors_in_completion_order() {
    compare_diagnostics(
        "header-annotation-before-import",
        &[("X.java", "import missing.pkg.*; @A class X { Number field = new Long(13); }")],
        &[],
    );
}

#[test]
fn completing_a_base_does_not_force_the_earlier_bounds() {
    compare_diagnostics(
        "header-annotation-before-other-file-bound",
        &[
            ("X.java", "@A class X<T extends P> extends Object {}"),
            ("P.java", "@B class P {}"),
        ],
        &["-Xmaxerrs", "1"],
    );
    compare_diagnostics(
        "header-annotation-before-earlier-type-argument",
        &[("X.java", "@A class X extends R<Q> implements I {} @B class Q {} class R<T> {} interface I {}")],
        &[],
    );
}

#[test]
fn class_completion_visits_the_named_supertype_in_another_file() {
    compare_diagnostics(
        "class-completion-later-interface",
        &[
            ("X.java", "import missing.A; @A class X implements I { M x; }"),
            ("P.java", "import wrong.B; @B class P implements I { N p; } @C interface I {}"),
        ],
        &[],
    );
    compare_diagnostics(
        "class-completion-base-arguments-before-bounds",
        &[
            ("X.java", "@A class X<T extends P> extends R<Q> implements I{}"),
            ("P.java", "@C class Q {} @B class P {} class R<T> {} @D interface I {}"),
        ],
        &[],
    );
}

#[test]
fn static_import_checks_do_not_wait_for_an_unrelated_file() {
    compare_diagnostics(
        "static-import-before-unrelated-file",
        &[
            ("X.java", "import static java.lang.Math.MISSING; class X {}"),
            ("P.java", "class P { Missing bad; }"),
        ],
        &["-Xmaxerrs", "1"],
    );
}

#[test]
fn missing_types_and_referenced_classes_share_header_phase_order() {
    for (name, header) in [
        ("base-arguments", "class X extends R<Q,M> implements I {}"),
        ("second-base-arguments", "class X extends R<String,Integer> implements J<Q,M> {}"),
        ("type-bounds", "class X<T extends Q & M> extends Object {}"),
        ("record-components", "record X(Q q, M m) implements I {}"),
    ] {
        let source = format!("{header} class R<A,B> {{}} @C class Q {{}} interface I {{}} interface J<A,B> {{}}");
        compare_diagnostics(name, &[("X.java", &source)], &[]);
    }
}

#[test]
fn member_signatures_complete_parameters_before_results() {
    compare_diagnostics(
        "member-parameter-before-return",
        &[("X.java", r#"abstract class X {
    abstract A m(B b, C c);
    class A { @EA String a; }
    class B { @EB String b; }
    class C { @EC String c; }
}"#)],
        &[],
    );
    compare_diagnostics(
        "member-parameter-triggers-header",
        &[("X.java", r#"abstract class X {
    abstract Missing m(B b);
    @EB class B {}
}"#)],
        &[],
    );
    compare_diagnostics(
        "member-formal-before-parameter-before-result",
        &[("X.java", r#"abstract class X {
    abstract <T extends C> A method(B b, Missing m);
    @EA class A {}
    @EB class B {}
    @EC class C {}
}"#)],
        &[],
    );
}

#[test]
fn package_info_imports_wait_for_class_headers() {
    compare_diagnostics(
        "package-info-imports-after-classes",
        &[
            ("p/A.java", "package p; class A {}"),
            ("p/package-info.java", "@Missing package p; import absent.PackageAnnotation;"),
            ("p/B.java", "package p; import absent.Base; class B extends Base {}"),
        ],
        &[],
    );
}

#[test]
fn nested_signature_reference_completes_enclosing_headers_first() {
    compare_diagnostics(
        "qualified-inner-header-order",
        &[
            ("A.java", "@BadA class A { X.N.D d; MissingA a; }"),
            ("X.java", r#"@BadX class X {
    MissingX x;
    @BadN class N extends MissingBase {
        MissingN n;
        @BadD class D { MissingD d; }
    }
}"#),
        ],
        &[],
    );
}

#[test]
fn nested_signature_supertypes_finish_before_enclosing_members() {
    compare_diagnostics(
        "qualified-inner-supertype-members",
        &[
            ("A.java", "class A { X.N n; BadA a; X.N.D d; }"),
            ("X.java", "class X { BadX x; static class N extends Y { BadN n; static class D { BadD d; } } }"),
            ("Y.java", "class Y extends BadBase { BadY y; }"),
        ],
        &[],
    );
}

#[test]
fn nested_supertypes_join_the_pending_members_queue() {
    compare_diagnostics(
        "qualified-supertype-queue",
        &[
            ("A.java", "class A extends X.N { BadA a; }"),
            ("X.java", "class X extends Y { BadX x; static class N extends BadSuper { BadN n; } }"),
            ("Y.java", "class Y extends BadBase { BadY y; }"),
        ],
        &[],
    );
}

#[test]
fn imported_nested_types_complete_in_lookup_order() {
    for (name, import) in [
        ("static-member", "static p.X.N"),
        ("single-type", "p.X.N"),
        ("static-missing", "static p.X.N.Missing"),
        ("static-wildcard", "static p.X.N.*"),
    ] {
        let a = format!("package p; import {import}; class A extends N {{ BadA a; }}");
        compare_diagnostics(
            name,
            &[
                ("A.java", &a),
                ("X.java", "package p; class X { BadX x; static class N extends BadSuper { BadN n; } }"),
            ],
            &[],
        );
    }
}

#[test]
fn missing_supertype_completes_wildcard_imports_in_reverse_order() {
    compare_diagnostics(
        "missing-supertype-import-order",
        &[
            ("A.java", "package p; import p.X.*; import p.Y.*; class A extends Missing { BadA a; Y y; }"),
            ("X.java", "package p; class X { BadX x; }"),
            ("Y.java", "package p; class Y { BadY y; }"),
        ],
        &[],
    );
}

#[test]
fn nested_import_uses_the_declared_member_name() {
    compare_diagnostics(
        "imported-dollar-member",
        &[
            ("A.java", "package p; import p.X.N$D; class A extends N$D { BadA a; }"),
            ("X.java", "package p; class X { BadX x; static class N$D { BadN n; } }"),
        ],
        &[],
    );
}

#[test]
fn plain_locations_distinguish_static_and_inner_types() {
    let workspace = Workspace::new("plain-nested-missing-type");
    std::fs::write(workspace.0.join("T.java"), r#"package p;
class T {
    interface Nested { <U extends Missing> U get(); }
    class Inner { Missing value; }
    static class A { static class N {} }
    static class B { static class N {} }
    static class W<X,Y> {}
    W<A.N,B.N>.Missing m;
    W<java.util.Date,java.sql.Date>.Absent n;
}"#).unwrap();
    let check = |mut compiler: std::process::Command| {
        let output = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "T.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        String::from_utf8(output.stderr).unwrap()
    };
    assert_eq!(check(ravac()), check(common::jdk("javac")));
}

#[test]
fn repeated_member_types_of_local_classes_are_reported_by_name() {
    let errors = common::compare_diagnostics(
        "repeated-local-member-types",
        &[("T.java", r#"class T {
    void m() { class G { class B {} interface B {} enum C {} record C() {} } }
    Object o = new Object() { class B {} class B {} };
    Runnable r = () -> { class G { static class B { int x; } static class B { void f() {} } B b; } };
    void n() { class G { class B {} class C { class D {} } class E { class D {} } } }
}"#)],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.already.defined").count(), 4, "{errors}");
}

#[test]
fn flow_errors_of_nested_classes_come_in_visit_order() {
    compare_diagnostics("nested-flow-order", &[("O1.java", r#"class O1 {
    void a() throws Exception { try (AutoCloseable c = null) {} }
    void b() { throw new Exception(); }
    int q() {}
    void c() { int u; u++; }
    static class N { int r() {} void d() { int v; v++; } void e() { new Object() { void f() { throw new Exception(); } }; throw new Exception(); } }
}"#)], &[]);
}

#[test]
fn a_flow_warning_with_werror_stops_later_flow() {
    for (name, source) in [
        ("V7.java", r#"class V7 {
  void m(int i) { int u; u++; }
  void n(int i) { switch (i) { case 1: i++; case 2: i++; } }
}"#),
        ("V8.java", r#"class V8 {
  void m(int i) throws Exception { try (AutoCloseable c = null) { } }
  void n(int i) { switch (i) { case 1: i++; case 2: i++; } throw new Exception(); }
  int q() { }
}"#),
    ] {
        compare_diagnostics("werror-stops-flow", &[(name, source)], &["-Xlint:all", "-Werror"]);
    }
}

#[test]
fn superclass_errors_of_attribution_come_with_their_class() {
    for source in [
        r#"class G2<A> extends Exception { int q() { return ""; } class E extends Exception { } void m() { class L<T> extends RuntimeException {} int i = ""; } G2(String s) {} String x = 1; }
class G3 { G2<int> b; java.util.List<int> d; Zork z; }"#,
        r#"enum G3 { A; static class S<T> extends G3 {} class Q<T> extends Exception { int i = ""; } }
sealed interface J permits J2 {} class J2<T> extends Throwable { void m() { new G3() {}; class L extends G3 {} class M<Q> extends Q {} } }
class J3 extends J2<String> { } class J4<T> extends J2<T> { static class U extends J2<int> {} abstract void m(); }"#,
        r#"class T<A extends Number> { T<String> a; T<?> b; T<? extends String> c; T<int> d; class E extends Exception {} }"#,
        "class T<A extends Number, B extends Number> { T<int, String> a; T<String, int> b; T<int, int>[] c; }",
    ] {
        compare_diagnostics("attributed-superclass", &[("T.java", source)], &[]);
    }
}

#[test]
fn attribution_goes_on_after_rejected_code() {
    for source in [
        r#"abstract class T { abstract int a() { int i = "x"; return zork; }
  native void n() { String s = 1; Runnable r = () -> { int z = ""; }; } static native int s(int a) { int a = 1; return this.hashCode(); } }"#,
        r#"class T { int f = ""; T() { this(""); int z = ""; } T(int i) { this(); } { String s = 1; } }"#,
        r#"class T { void m() { this += 1; this++; --this; this += "x"; this += zork; this = null; } }"#,
        "class T { void m() { super += 1; } }",
        r#"class T { void n() { class L { } class S { static void f() { new L() { int y = ""; }; new L(); } } } }"#,
        "class T { void m(boolean b) { boolean z = (b ? 1 : 2) || (switch (1) { default -> 5; }); if (switch (1) { default -> 5; }) ; } }",
    ] {
        compare_diagnostics("rejected-code", &[("T.java", source)], &[]);
    }
}

#[test]
fn an_initializer_after_an_endless_one_is_unreachable() {
    for source in [
        "class T { static { while (true); } { throw new RuntimeException(); } }",
        "class T { static { while (true); } int i = 1; { while (true); } int j = 2; T() { } }",
        "class T { static { while (true); } static int k; int j; void m() { } }",
        "class T { static { while (true); } static class N { } static int z; int h = 3; }",
    ] {
        compare_diagnostics("unreachable-initializer", &[("T.java", source)], &[]);
    }
}

#[test]
fn initializers_report_their_end_after_the_classes_in_them() {
    for source in [
        r#"class T { { new Object() { { throw new RuntimeException(); } void z() { return; int k; } }; throw new RuntimeException(); }
  { Runnable r = () -> { return; int k; }; throw new RuntimeException(); }
  class I { { new Object() { { throw new RuntimeException(); } }; throw new RuntimeException(); } } }"#,
        r#"class T { static { new Object() { { throw new RuntimeException(); } }; throw new RuntimeException(); } static int q = 1;
  { Runnable r = () -> { return; int k; }; throw new RuntimeException(); } { new Object() { { throw new RuntimeException(); } }; } }"#,
        r#"class T { { class L { class I { } void z() { new I(); } } new L(); throw new RuntimeException(); } class M { class N { } } }"#,
        r#"class T { static void t() throws Exception { } static { t(); new Object() { { t(); } void z() { t(); } }; }
  { t(); new Object() { { t(); } void z() { t(); } }; Runnable r = () -> t(); } void m() { t(); new Object() { void z() { t(); } }; t(); } }"#,
    ] {
        compare_diagnostics("initializer-ends", &[("T.java", source)], &[]);
    }
}

#[test]
fn a_field_unset_at_a_return_is_reported_at_the_end_of_the_constructor() {
    let run = "Runnable r = new Runnable() { public void run() { int k; k++; if (k > 0) return; } };";
    for body in [
        format!("if (i > 0) return; {run} throw new RuntimeException();"),
        format!("if (i > 0) return; int p; p++; {run} if (i > 1) return;"),
        format!("if (i > 0) return; Runnable l = () -> {{ int q; q++; return; }}; {run} for (;;) {{ }}"),
        format!("if (i > 0) return; class L {{ final int w; L(int i) {{ if (i > 0) return; {run} throw new Error(); }} }}"),
    ] {
        for source in [
            format!("class T {{ final int id, z; T(int i) {{ {body} }} void m() {{ {run} }} }}"),
            format!("class T {{ class N {{ final int id; N(int i) {{ {body} }} }} T() {{ }} T(int i) {{ {body} }} final int f; }}"),
            format!("record T(int id) {{ T(int id) {{ int i = id; {body} }} }}"),
            format!("record T(int id) {{ T {{ int i = id; {body} }} }}"),
        ] {
            compare_diagnostics("unset-at-return", &[("T.java", &source)], &[]);
        }
    }
}

#[test]
fn code_after_an_endless_do_while_is_unreachable() {
    for body in [
        "do { return; u(); } while (true); u();",
        "do { return; u(); } while (K); u(); u();",
        "do { return; u(); } while (n > 0); u();",
        "do { if (n > 0) break; return; } while (true); u();",
        "do { do { return; u(); } while (true); u(); } while (true); u();",
        "do { return; } while (switch (n) { default -> { yield true; } }); u();",
    ] {
        let source = format!(
            "class T {{ static int n; static final boolean K = true; static void u() {{ }} void m() {{ {body} }} }}"
        );
        compare_diagnostics("endless-do-while", &[("T.java", &source)], &[]);
    }
}

#[test]
fn an_initializer_with_unreachable_code_completes() {
    for body in [
        "throw new Error(); u();",
        "do { throw new Error(); u(); } while (true); u();",
        "do { throw new Error(); u(); } while (true);",
        "while (true) { throw new Error(); u(); }",
        "if (n > 0) { throw new Error(); u(); } else throw new Error();",
        "Runnable r = () -> { return; u(); }; throw new Error();",
    ] {
        let source = format!(
            "class T {{ static int n; static void u() {{ }} static {{ {body} }} static {{ u(); }} {{ {body} }} int q = n; }}"
        );
        compare_diagnostics("unreachable-in-initializer", &[("T.java", &source)], &[]);
    }
}

#[test]
fn a_class_that_extends_and_implements_an_enum_is_reported_at_its_name() {
    for source in [
        "class T { void m() { enum Y { A() } class X extends Y implements Y { } } }",
        "enum Y { } class T { void m() { class X extends Y implements Runnable, Y { } } { class X extends Y implements Y { } int i = \"\"; } }",
        "class T { enum Y { } class X extends Y implements Y { } Object o = new Y() { }; Runnable r = () -> { class X extends Y implements Y { } }; }",
    ] {
        compare_diagnostics("extends-enum", &[("T.java", source)], &[]);
    }
}

#[test]
fn a_guard_reads_the_value_before_it_assigns() {
    for value in [
        "i = i + 1", "i = i + j", "i += i", "i++", "j = i = j", "i = (j = i)", "a[i = i + 1] = i", "i = i > 0 ? i : j",
        "i = ((java.util.function.IntSupplier) () -> i).getAsInt()",
    ] {
        for guard in [
            "1 == switch (l) { default -> { yield (E); } }",
            "(E) == 1 && (i = i + 1) > j",
            "switch (o) { case Integer q when (E) > 1 -> true; default -> false; }",
        ] {
            let source = format!(
                "class T {{ static void m(Object o, int i) {{ int j = 1; int[] a = {{ 1 }}; switch (o) {{ case Long l when {} -> {{ }} default -> {{ }} }} }} }}",
                guard.replace('E', value)
            );
            compare_diagnostics("guard-assignment", &[("T.java", &source)], &[]);
        }
    }
}

#[test]
fn flow_errors_come_when_javac_leaves_the_lambda_or_member() {
    let inner = "new Object() { void z() { t(); } };";
    let first = "Runnable r = () -> t(); ";
    for body in [
        format!("void m() {{ {first}{inner} }}"),
        format!("void m() {{ t(); {first}{inner} t(); }}"),
        format!("void m() {{ Runnable r = () -> {{ t(); Runnable q = () -> t(); {inner} }}; {inner} }}"),
        format!("void m() {{ try {{ }} finally {{ {first}{inner} t(); }} }}"),
        format!("T() {{ {first}{inner} t(); }}"),
        format!("{{ {first}{inner} t(); }}"),
        format!("{{ {first}{inner} }} T() {{ {first} t(); }} T(int i) {{ this(); {first} }}"),
        format!("static {{ {first}{inner} t(); }}"),
        format!("{first} Object o = {inner}"),
        "Object o = of(t(), new Object() { void z() { t(); } }); static Object p = of(t(), new Object() { { t(); } }, t());".into(),
        "Runnable r = () -> { try { } finally { t(); for (;;) of(new Object() { { t(); } }); } };".into(),
        "int i; static { while (true); } static class N { } { while (true); } class M { } int j = 1;".into(),
        "void m() { class L extends Th { void z() { t(); } static { t(); } { t(); } } }".into(),
        "class L extends Th { L() { Runnable r = () -> t(); t(); } void z() { t(); } }".into(),
        "class L extends Th { Runnable r = () -> t(); } class M extends Th { { Runnable r = () -> t(); } }".into(),
        "void m() { class L extends Th { L() { t(); } L(int i) { super(); t(); } int j; { t(); Runnable r = () -> t(); } } }".into(),
        "void m() { class L extends Th { L() { t(); } void z() { t(); } } class M extends Th { M() { this(1); t(); } M(int i) { } Object o = of(t()); } }".into(),
        "static class S { S(Object o) { } } class L extends S { L() { super(of(t(), new Object() { void z() { t(); } })); t(); } { t(); } { t(); } }".into(),
        "void m() { try (AC a = new AC()) { Runnable r = () -> { try (AC b = new AC()) { } }; new Object() { void z() { t(); } }; } }".into(),
    ] {
        let source = format!(
            "class T {{ static int t() throws Exception {{ return 1; }} static Object of(Object... o) {{ return o; }} {body} }}\nclass AC implements AutoCloseable {{ public void close() throws Exception {{ }} }}\nclass Th {{ Th() throws Exception {{ }} }}"
        );
        compare_diagnostics("flow-lambda-end", &[("T.java", &source)], &[]);
    }
}

#[test]
fn constructors_run_the_initializers_after_super() {
    let unset = "int k; k++;";
    for initializer in [
        "{ new Object() { final int h; }; }".to_string(),
        "Object o = new Object() { final int h; };".into(),
        format!("Runnable r = new Runnable() {{ public void run() {{ {unset} }} }};"),
        format!("{{ {unset} }} int i = new Object() {{ int z() {{ {unset} return k; }} }}.z();"),
        format!("{{ {unset} class L {{ void z() {{ {unset} }} }} }} class M {{ {{ {unset} }} }}"),
    ] {
        for members in [
            "",
            "T() { }",
            "T() { super(); int j; j++; }",
            "T() { this(1); int j; j++; } void m() { int j; j++; } T(int i) { int j; j++; } T(long l) { int j; j++; }",
        ] {
            for source in [
                format!("class T {{ final int f; {initializer} {members} }}"),
                format!("class T {{ final int f; {members} {initializer} }}"),
            ] {
                compare_diagnostics("initializers-in-constructor", &[("T.java", &source)], &[]);
            }
        }
    }
    let assigned = "class T { { f = 1; new Object() { final int h; }; } final int f = 2; final int g; T() { } }";
    compare_diagnostics("initializers-in-constructor", &[("T.java", assigned)], &[]);
}

#[test]
fn guard_assignments_are_ordered_within_their_own_value() {
    let switch = |guard: &str| format!("switch (o) {{ case Long l when {guard} > 1 -> {{ }} default -> {{ }} }}");
    for value in ["q++", "(q = q + 1)", "(q = j)", "(s = q)", "(s += q)", "(s = of(() -> q))"] {
        let (a, b) = (switch(value), switch("q++"));
        let mut sources = vec![format!("{a} {b} j++;"), format!("Runnable r = () -> {{ {b} }}; {a} j++;")];
        if value.contains("q + ") {
            sources.push(format!("class L {{ L() {{ {a} }} {{ {b} }} }}"));
            sources.push(format!("class L {{ {{ {a} }} L() {{ {b} }} }}"));
        }
        for source in sources {
            let source = format!(
                "class T {{ static int s; static int of(java.util.function.IntSupplier i) {{ return 1; }} void m(Object o, int q) {{ int j = 1; {source} }} }}"
            );
            compare_diagnostics("guard-order", &[("T.java", &source)], &[]);
        }
    }
    let source = format!("class T {{ void m(Object o, int q) {{ class L {{ L() {{ {0} }} {{ {0} }} }} }} }}", switch("q++"));
    compare_diagnostics("guard-order", &[("T.java", &source)], &[]);
}
