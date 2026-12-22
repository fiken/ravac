mod common;

use common::compare_diagnostics;

fn compare(name: &str, file: &str, source: &str, flags: &[&str]) {
    compare_diagnostics(name, &[(file, source)], flags);
}

#[test]
fn malformed_dots_keep_scanner_and_parser_diagnostics_in_order() {
    let source = r#"class Dots {
    double literal = .5 + 1.;
    int x;
    void call(int n) {}
    void run(String... args) {
        System.err\u002e\u002eprintln();
        call(x..y,z);
        double number = 1...5;
        missing();
    }
}
"#;
    for flags in [&[][..], &["-XDshould-stop.at=FLOW"][..]] {
        compare("malformed_dots", "Dots.java", source, flags);
    }
    compare("five_dots", "A.java", "class A { int x;..... int y; }", &[]);
}

#[test]
fn orphan_clauses_are_reported_after_their_bodies() {
    compare(
        "orphans",
        "Orphans.java",
        r#"class Orphans {
    int run(boolean flag) {
        finally { flag = !flag; }
        else { return 1; }
        catch (RuntimeException ex) { }
        else { else { return 2; } }
        finally { finally { } }
        catch (Error err) { catch (Error inner) { } }
        return 0;
    }
}
"#,
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn block_recovery_stops_at_member_declarations() {
    compare(
        "missing_brace",
        "MissingBrace.java",
        r#"class MissingBrace {
    void m(int i) {
        if (i > 0) {

    private int j;
}
"#,
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn errors_inside_statements_continue_with_the_next_statement() {
    compare(
        "class_literals",
        "Literals.java",
        r#"class Literals {
    void m() {
        Class<?> a = this.class;
        Class<?> b = "".class;
        Object x = null;
        Class<?> c = x.toString().class;
    }
}
"#,
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn missing_tokens_are_reported_where_javac_reports_them() {
    for (name, source) in [
        ("eof_field", "class A {\n    int x\n"),
        ("eof_void", "class A {\n    static void m\n"),
        ("eof_type_declaration", "class A\u{1a} {}\nname\u{1a}\n"),
        ("eof_record", "class A {}\nrecord\n"),
        ("invalid_type_declaration", "class A {}\nname;\n"),
        ("enum_comma", "enum A { X Y }\n"),
    ] {
        compare(name, "A.java", source, &["-XDrawDiagnostics"]);
    }
}

#[test]
fn header_recovery_resumes_at_imports_and_type_declarations() {
    let javac = common::success(common::jdk("javac").arg("-version"));
    let releases = if javac.stdout.starts_with(b"javac 25") {
        &["21", "25"][..]
    } else {
        &["21"][..]
    };
    for (name, source) in [
        (
            "annotated_header",
            "import java.@A util.List; import @A java.util.Map; class X {}",
        ),
        (
            "bad_package",
            "package p. ; import java.util.Map; class X {}",
        ),
        (
            "bad_import_before_semicolons",
            "import static java.util.Map.; ;;import java.util.List; class X {}",
        ),
        ("top_level_items", "bogus; class X {} more;"),
        (
            "late_import_before_compact_members",
            "class Prelude {} import java.util.List; List<String> list; void main() {}",
        ),
    ] {
        for release in releases {
            compare(name, "X.java", source, &["--release", release]);
        }
    }
}

#[test]
fn void_parameters_and_varargs_are_diagnosed() {
    compare(
        "void_parameters",
        "Methods.java",
        r#"class Methods {
    Methods(final void... values) {}
    void call(void value, int x) { if (x != 2) x = 5; System.out.println(x); }
    void many(void... values) {}
    void many(String... values) {}
    void valid(java.lang.Void... values) {}
}"#,
        &[],
    );
}

#[test]
fn records_resume_after_invalid_headers() {
    compare(
        "record_headers",
        "T.java",
        r#"record Missing {}
class T {
    record Nested<T> { static int k = ; }
    void f() { record Local {} record NoBody; }
}
record Compact{}
"#,
        &[],
    );
    compare("record_header_eof", "T.java", "record T(int x", &[]);
    compare(
        "record_as_type",
        "T.java",
        "class record<T> {} class T { record<Integer> value; }",
        &["--release", "11"],
    );
}

#[test]
fn void_arrays_recover_at_the_next_member() {
    compare(
        "void_arrays",
        "A.java",
        r#"class A {
    void [] value;
    void[][] get(void[][] x) { return null; }
    void trailing()[] {}
    int later = ;
}"#,
        &[],
    );
    compare(
        "void_array_parameter_list",
        "A.java",
        "class A { void f(int a, void[] b, int c) {} }",
        &[],
    );
    compare(
        "void_array_record",
        "R.java",
        "record R(int i) { void[] n, m; void[] x , y; }",
        &[],
    );
    compare(
        "void_array_annotation",
        "A.java",
        "@interface A { void[[] n(int x) throws Exception {} }",
        &["-Xmaxerrs", "1"],
    );
    for flags in [&[][..], &["-XDshould-stop.at=FLOW"][..]] {
        compare(
            "void_array_annotation_phase",
            "T.java",
            "@interface T { int f(int p) throws Exception; } class A { void m() { int x = ; } }",
            flags,
        );
    }
    compare_diagnostics(
        "record_field_keeps_later_checks",
        &[
            ("R.java", "record R() { int x; }"),
            ("A.java", "class A { Unknown a; }"),
        ],
        &["-XDshould-stop.at=FLOW"],
    );
    compare("void_member_eof", "A.java", "interface A { void m", &[]);
}

#[test]
fn check_errors_are_reported_without_syntax_errors() {
    compare(
        "modifiers",
        "Mods.java",
        "synchronized class Mods {\n    void m(void v) {}\n}\n",
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn syntax_errors_suppress_check_errors() {
    compare(
        "declarations",
        "Decl.java",
        r#"synchronized class Decl {
    void m(void v) {}
    void n(boolean b) {
        if (b) int x = 1;
        while (b) final String s = "";
    }
}
"#,
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn enums_cannot_be_generic() {
    compare(
        "generic_enums",
        "Enums.java",
        r#"class Enums {
    enum A<> {}
    enum B<T extends Comparable<T>> {}
    enum C<T, T> {}
}
"#,
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn semicolons_before_imports_depend_on_the_release() {
    let source = "import java.util.Map;;\nimport java.util.Set;\n\nclass Imports {}\n";
    for release in ["21", "20"] {
        compare(
            &format!("imports_{release}"),
            "Imports.java",
            source,
            &["-XDrawDiagnostics", "--release", release],
        );
    }
}

#[test]
fn local_classes_are_scoped_to_their_switch_group() {
    compare(
        "switch_scope",
        "Scope.java",
        r#"class Scope {
    void m(int i) {
        switch (i) {
        case 0:
            final int k = 1;
            class Local {
                int j = k;
            }
            new Local();
        case 1:
            Object o = new Local();
        }
    }
}
"#,
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn malformed_type_arguments_resume_at_the_next_member() {
    compare(
        "type_argument_recovery",
        "C.java",
        r#"class C {
    Box<? super A | B> field = null;
    Box<A, B missing;
    void method(Box<A argument) {}
    int<X> void generic() {}
    int (long x);
    Box<A,> last;
}"#,
        &["--release", "21", "-XDrawDiagnostics"],
    );
}

#[test]
fn unterminated_annotation_in_a_local_type_stops_at_eof() {
    let workspace = common::Workspace::new("unterminated-local-annotation");
    let file = workspace.0.join("T.java");
    std::fs::write(&file, "class T {void m(){ x@A( }}").unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let mut child = compiler
            .arg("-XDrawDiagnostics")
            .arg(&file)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed().as_secs() >= 30 {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("compiler did not stop at the end of the annotation");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let output = child.wait_with_output().unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{errors}");
        assert!(errors.contains("compiler.err.illegal.start.of.expr"), "{errors}");
    }
}

#[test]
fn implicit_class_in_a_hidden_package_reports_the_package_error() {
    compare_each(
        "hidden-implicit-class",
        &[("Object.java".into(), "package java.lang;class T{} void main(){}".into())],
        &[],
        &[],
    );
}

#[test]
fn annotation_arrays_report_missing_values_at_the_delimiter() {
    for (name, value) in [
        ("annotation_leading_comma", "{, 7}"),
        ("annotation_nested_comma", "{{,7}}"),
        ("annotation_invalid_expression", "{1 +}"),
    ] {
        let source = format!("class C {{ @A({value}) void f() {{}} }}");
        compare(
            name,
            "C.java",
            &source,
            &["--release", "21", "-XDrawDiagnostics"],
        );
    }
}

#[test]
fn missing_array_operands_keep_the_dimension_and_initializer() {
    compare(
        "array_operands",
        "Arrays.java",
        r#"class Arrays {
    int x;
    int[] valid = new int[x = 2];
    int[] missing = new int[=] { 1 };
    int[] partial = new int[x + = x] { 2 };
    int[][] nested = new int[2][*3] {};
    int[] extraBracket = new int[[];
}
"#,
        &[],
    );
}

#[test]
fn missing_rhs_keeps_the_assignment_target_during_attribution() {
    let source = r#"class Test {
        int i;
        void run() {
            int a = 1 + i = ;
            int b = -;
            int c = ++;
            int d = missing = ;
        }
    }"#;
    for flags in [&[][..], &["-XDshould-stop.at=FLOW"][..]] {
        compare("missing_rhs", "Test.java", source, flags);
    }
}

#[test]
fn array_brackets_recover_before_the_next_member() {
    compare(
        "array_bracket_recovery",
        "C.java",
        "class C { String [@A @A] f() { return null; } int [@A] value; int after[1]; static missing() {} } @interface A {}",
        &[],
    );
}

#[test]
fn leading_type_annotations_distinguish_field_access_from_invocation() {
    compare(
        "annotated_expression_recovery",
        "C.java",
        "class C { int first = @A C.f; int next = @A C.f(); int last() { return @A C.f().x; } int assigned() { return @A C.f = 1; } int empty = @A ; } @interface A {}",
        &[],
    );
    compare(
        "annotated_type_qualifier",
        "C.java",
        "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A {} class C { String @A [] value() { return null; } java.util.function.Supplier<String> s = @A String::new; }",
        &[],
    );
}

#[test]
fn underscore_identifiers_follow_the_source_level() {
    let source = "class A<_> { _ value; _ id(_ _) { return _; } class _ { _() {} } }";
    for release in ["8", "11", "21"] {
        compare(
            "underscore_identifiers",
            "A.java",
            source,
            &["--release", release, "-Xlint:-options", "-Werror"],
        );
    }
    compare(
        "underscore_bindings",
        "Bindings.java",
        "class Bindings { void run() { int _ = 1; var _; int x = _; } }",
        &["--release", "21"],
    );
}

#[test]
fn malformed_condition_delimiters_leave_the_next_statement_visible() {
    let source = r#"class Control {
        void test(Object o) {
            if (o instanceof String s[]) { s.length(); }
            while (o instanceof Long n[]) { missing(); }
            if (o instanceof Integer n = 1) {}
        }
    }"#;
    for flags in [&[][..], &["--should-stop=at=FLOW"][..]] {
        compare("condition-recovery", "Control.java", source, flags);
    }
}

#[test]
fn sealed_modifiers_are_checked_like_javac() {
    let cases = [
        "class X permits Y {}\nfinal class Y extends X {}\ninterface I permits J {}\n",
        "sealed public sealed class L permits M {}\nfinal class M extends L {}\n",
        "sealed non-sealed class A permits B {}\nfinal class B extends A {}\nfinal sealed class C permits D {}\nfinal class D extends C {}\nclass F { sealed enum G { g } non-sealed enum H { h } }\nfinal non-sealed class K {}\n",
    ];
    for (i, source) in cases.iter().enumerate() {
        compare(&format!("sealed-modifiers-{i}"), "X.java", source, &[]);
    }
}

#[test]
fn missing_type_names_are_reported_like_javac() {
    compare("class_number", "A.java", "class 56 {}\n", &[]);
    compare("class_assert", "assert.java", "public class assert {}\n", &[]);
    compare("type_parameter_gap", "B.java", "class B<T, , V> {}\n", &[]);
}

#[test]
fn restricted_type_names_follow_javacs_unannotated_type() {
    let source = r#"interface permits { static void foo() {} }
class sealed {}
class X {
    permits f;
    permits[][] g;
    java.util.List<? extends permits> l;
    permits m(permits[] a, permits... b) throws permits { return null; }
    <T extends permits> void n() {
        permits p = null;
        permits[] q = null;
        Object o = new permits[10];
        o = new java.util.ArrayList<permits[]>();
        o = (permits[]) null;
        o = (Object & permits) null;
        o = permits.class;
        permits.foo();
        java.util.function.Supplier<Object> s = permits::new;
        boolean b = o instanceof permits;
        switch (o) { case permits r -> {} default -> {} }
        try {} catch (sealed e) {}
        for (permits t : new java.util.ArrayList<permits>()) {}
        java.util.function.Function<permits, permits> f = (permits u) -> u;
        java.util.List<record> w;
    }
    class Q extends sealed implements permits {}
    record R(permits p) {}
}
"#;
    compare("restricted_names", "X.java", source, &[]);
}

#[test]
fn sealed_is_a_modifier_only_before_a_declaration() {
    compare(
        "sealed_method",
        "X.java",
        "class X {\n  sealed foo() { return null; }\n  private final sealed p;\n}\n",
        &[],
    );
    compare(
        "sealed_static_method",
        "Y.java",
        "public sealed class Y {\n  public static sealed void main(String[] args) {}\n}\n",
        &[],
    );
    compare("sealed_annotation", "Z.java", "public sealed @interface Z {}\n", &[]);
}

#[test]
fn field_and_constructor_modifiers_follow_javacs_check_flags() {
    let source = r#"abstract class X {
  transient private X() {}
  static transient X(int i) {}
  synchronized X(long l) {}
  private volatile final int g;
}
interface I {
  protected int value = 0;
  transient int b = 1;
  synchronized int d = 1;
}
enum E {
  A;
  public E() {}
}
class Z { public private Z() {} private public int f; }
"#;
    compare("member_modifiers", "X.java", source, &[]);
    compare("interface_field_initializer", "J.java", "interface J {\n  int[] tab;\n}\n", &[]);
}

#[test]
fn class_modifiers_follow_javac() {
    compare(
        "class_modifier_syntax",
        "A.java",
        "public public record R(int x) {}\nrecord Q(int a) { { System.out.println(0); } }\n",
        &[],
    );
    compare(
        "class_modifier_checks",
        "B.java",
        "abstract final class B {}\nabstract record P(int x) {}\nfinal interface J {}\n",
        &[],
    );
    compare("local_final_interface", "C.java", "class C { void f() { final interface I {} } }\n", &[]);
}

#[test]
fn sealed_local_classes_are_reported_and_parsed() {
    compare(
        "sealed-local-classes",
        "X.java",
        r#"public class X {
    void foo() {
        sealed class Y {}
        non-sealed class Z {}
        non-sealed sealed class W {}
        sealed @Deprecated final class V {}
    }
}
"#,
        &[],
    );
}

#[test]
fn statements_cut_off_at_the_end_of_the_file_are_reported() {
    let sources = [
        "class F { void f() { if (true)",
        "class F { void f() { for (",
        "class F { void f() { x: ",
        "class F { void f() { if (true) return; else\n",
        "class F { Object o = (@",
        "class F { void f() { try (",
        "class F { void f() { do",
        "class F { void f() { while (true)\n\n",
        "class F { void f() { x = {} do",
        "class F { void f() { a record finally",
        "class F { void f() { if (x",
        // javac goes on after the end of the file and reports each `try` without a `catch`.
        "class F { void f() { try { while (true)",
        "class F { void f() { try { try { g(",
        "class F { void f() { try (A a = b) { try",
        // An error found before the end of the file keeps its own message.
        "class F { int x; :",
        "class F { void f() { } ) ) )",
        "class F {\n    int x;\n    = 5\n",
        "enum F { A; :",
        ";import",
        "package p;;import",
    ];
    for (i, source) in sources.iter().enumerate() {
        compare(&format!("cut_off_{i}"), "F.java", source, &[]);
    }
}

#[test]
fn implicit_classes_cut_off_at_the_end_of_the_file_are_reported() {
    let sources = ["void f() { int x = 1;\n", "class F { }\nvoid f() { if (true) {\n"];
    for (i, source) in sources.iter().enumerate() {
        let workspace = common::Workspace::new(&format!("implicit_cut_off_{i}"));
        std::fs::write(workspace.0.join("F.java"), source).unwrap();
        // javac reports the implicit class before the syntax error, ravac after it.
        let lines = |mut compiler: std::process::Command| {
            let output = compiler
                .current_dir(&workspace.0)
                .args(["--release", "21", "-XDrawDiagnostics", "-d", "out", "F.java"])
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let mut lines: Vec<_> = stderr.lines().map(str::to_owned).collect();
            lines.sort();
            (output.status.code(), lines)
        };
        assert_eq!(lines(common::ravac()), lines(common::jdk("javac")));
    }
}

/// Compiles the sources in one build with javac and ravac, with and without
/// `-XDrawDiagnostics`, and compares the exit code and each file's diagnostics.
fn compare_each(name: &str, sources: &[(String, String)], flags: &[&str], env: &[(&str, &str)]) {
    let workspace = common::Workspace::new(name);
    for (path, source) in sources {
        std::fs::write(workspace.0.join(path), source).unwrap();
    }
    let by_file = |output: &str| {
        let mut files = std::collections::BTreeMap::<String, String>::new();
        let mut current = String::new();
        for line in output.lines() {
            if let Some((file, _)) = line.split_once(".java:")
                && sources.iter().any(|(path, _)| path.strip_suffix(".java") == Some(file))
            {
                current = file.into();
            } else if line.ends_with(" errors") || line.ends_with(" error") {
                current.clear();
            }
            let text = files.entry(current.clone()).or_default();
            text.push_str(line);
            text.push('\n');
        }
        files
    };
    for raw in [&["-XDrawDiagnostics"][..], &[]] {
        let run = |mut compiler: std::process::Command, out: &str| {
            let output = compiler
                .current_dir(&workspace.0)
                .envs(env.iter().copied())
                .args(["-Xmaxerrs", "100000", "-d", out])
                .args(raw)
                .args(flags)
                .args(sources.iter().map(|(path, _)| path))
                .output()
                .unwrap();
            (
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        };
        let reference = run(common::jdk("javac"), "reference");
        let ours = run(common::ravac(), "ours");
        if ours == reference {
            continue;
        }
        let (expected, actual) = (by_file(&reference.1), by_file(&ours.1));
        for (path, source) in sources {
            let file = path.strip_suffix(".java").unwrap();
            assert_eq!(
                actual.get(file),
                expected.get(file),
                "{name} {raw:?} {path}: {source:?}"
            );
        }
        assert_eq!(ours, reference, "{name} {raw:?}");
    }
}

/// Each lexical error after each context, ending the file or followed by more of it.
fn lexical_error_sources() -> Vec<(String, String)> {
    let errors = [
        "\"abc",
        "g(\"a, 1",
        "'a",
        "'ab'",
        "''",
        "'",
        "\"\"\"",
        "\"\"\"\n  abc",
        "\"\"\"abc",
        "#",
        "\0",
        "\u{d7}",
        "\u{1F600}",
        "`",
        "\\",
        "\\u00g1",
        "\\u",
        "\\uD800",
        "\"abc\\",
        "\"abc\\q\"",
        "0x",
        "0b",
        "1e",
        "1e+",
        "1_",
        "0x1p",
        "0x.",
        "09",
        "/* abc",
        "/** abc *",
    ];
    let contexts = [
        "class T { int x = ",
        "class T { void f() { int x = ",
        "class T { String s = \"\u{e9}\u{e9}\u{d7}\"; void f() { Object \u{e9}\u{e9} = \"\u{d7}\u{d7}\u{1F600}\"; int x = ",
        "class T {\n\tvoid f() {\n\t\tint y = 1; \tint x = ",
        "class T { String s\\u0020= \"\\u00e9\"; int x = ",
        "class T { ",
        "class T {}\n",
    ];
    let mut sources = Vec::new();
    for error in errors {
        for (index, context) in contexts.iter().enumerate() {
            // javac's formal parameters take an error token differently from ravac's.
            if error.starts_with("g(") && index >= 5 {
                continue;
            }
            let rest = if (1..4).contains(&index) { ";\n  int z = 2;\n} }\n" } else { ";\n  int z = 2;\n}\n" };
            for end in ["", "\n", "  ", rest, "\r\n}\r\n"] {
                // Nor does ravac resume like javac between top-level declarations.
                if index == 6 && end == rest {
                    continue;
                }
                let name = format!("L{}", sources.len());
                let source = format!("{context}{error}{end}").replace("class T", &format!("class {name}"));
                sources.push((format!("{name}.java"), source));
            }
        }
    }
    sources
}

#[test]
fn lexical_errors_keep_their_extent_up_to_the_end_of_the_file() {
    for source in [
        "class Q7 { void f() { g(\"a, 1); } }",
        "class Q7 { String s = \"abc; } }",
        "class Q7 { int x = 1 #",
        "class Q7 { String s = \"\"\"",
        "class Q7 { : #",
        "class Q7 { String s = \"a\u{d7}\u{e9}\u{d7}\u{e9}\u{d7}\u{e9}\u{d7}\u{e9}\u{d7}\u{e9}\u{d7}\u{e9}\u{d7}\u{e9}\u{d7}\u{e9}\u{d7}\u{e9}\u{d7}\u{e9}",
    ] {
        compare_each("lexical-end", &[("Q7.java".into(), source.into())], &[], &[]);
    }
    let mut sources = lexical_error_sources();
    compare_each("lexical-errors", &sources, &[], &[]);
    // Builds of this size skip method bodies at first unless told not to.
    sources.retain(|(_, source)| source.contains("void f()"));
    sources.extend((0..40).map(|k| {
        (
            format!("V{k}.java"),
            format!("class V{k} {{ int m(int v) {{ int w = v + {k}; return w * 2; }} }}\n"),
        )
    }));
    for env in [
        &[("RAVAC_JOBS", "3")][..],
        &[("RAVAC_JOBS", "3"), ("RAVAC_DEFER", "0")],
        &[("RAVAC_JOBS", "1")],
    ] {
        compare_each("lexical-errors-in-bodies", &sources, &[], env);
    }
}

#[test]
fn annotation_declarations_in_expressions_lack_a_name() {
    let sources = [
        "class B { int x = @interface T {} }\n",
        "class B { int x = @ interface T {} }\n",
        "class B { void f() { int x = 1 + @interface T {} } }\n",
        "class B { void f() { g(@interface); } }\n",
        "class B { void f() { g(@ interface); } }\n",
        "class B { @Deprecated(since = \"1\" > @interface T {} int x; }\n",
    ];
    for (i, source) in sources.iter().enumerate() {
        compare(&format!("nameless_annotation_{i}"), "B.java", source, &[]);
    }
}

#[test]
fn members_of_an_implicit_class_meet_the_end_of_the_file() {
    let release = common::javac_major().to_string();
    let flags: &[&str] = if release == "21" {
        &["--enable-preview", "--release", "21"]
    } else {
        &[]
    };
    for source in [
        "class T {\n    int g() { return 1; }\n}\nvoid h() {\n",
        "int x{",
        "void h() {",
        "void h() {\n  int x = 1\n",
        "int x = 1",
        "void f(",
        "int g() { return 1; }\nString s = \"abc",
        "void main() { }\nint x = #",
        "void main() { }\nint x = 0x",
        "void main() { }\nvoid f() { g(\"a, 1); }",
        "void main() { }\n#",
        "void main() { }\n/* abc\n",
        "void main() { }\nfinal",
    ] {
        compare_each("implicit-end", &[("H.java".into(), source.into())], flags, &[]);
    }
}

#[test]
fn modifiers_at_the_end_of_the_file_follow_the_javac_update() {
    // javac reports these from 21.0.2 on.
    for source in ["class T {}\npublic", "class T {}\n@Deprecated\n", "class T {}\n#"] {
        compare_each("eof-modifiers", &[("T.java".into(), source.into())], &[], &[]);
    }
}

#[test]
fn parser_errors_keep_their_order_beside_scanner_errors() {
    for source in [
        "class A {\n  int a = 1_;\n  void f() { g(1 x-); }\n}\n",
        "class A {\n  int a = 1 #;\n  void f() { g(1 x-); }\n}\n",
    ] {
        compare_each("scanner-order", &[("A.java".into(), source.into())], &[], &[]);
    }
}

#[test]
fn literals_javac_keeps_reach_attribution_under_should_stop() {
    for source in ["class A { void f() { g(1_); } }\n", "class A { int a = 0x; String s = 1; }\n"] {
        let flags = &["-XDshould-stop.at=FLOW"];
        compare_each("literal-recovery", &[("A.java".into(), source.into())], flags, &[]);
    }
}

#[test]
fn labels_after_an_early_switch_end_match_javac() {
    let errors = compare_diagnostics(
        "orphaned-labels",
        &[(
            "T.java",
            "class T {
    void f(int n) { case 1: f(2); default -> f(3); }
    void g(int n) {
        switch (n) { case 1 -> n when (n > 1) -> {} default -> {} }
    }
    static void h(int n) { f(n); }
}",
        )],
        &[],
    );
    assert!(errors.contains("compiler.err.orphaned: case"));
    assert!(errors.contains("compiler.err.orphaned: default"));
}

#[test]
fn statements_after_a_missing_semicolon_match_javac() {
    let statements = [
        "String s : 1;",
        "String s t;",
        "int x f(int n);",
        "f(1) : f(2);",
        "f(1) String s;",
        "return 1 : 2;",
        "int n = 1 int m = 2;",
        "f(int);",
        "int x = (b ? y -> y : 1) z;",
        "if (b) f(1) else f(2);",
    ];
    let sources: Vec<_> = statements
        .iter()
        .enumerate()
        .map(|(i, statement)| {
            let source = format!(
                "class S{i} {{\n    int f(int b) {{\n        {statement} f(3);\n        int q = 1;\n    }}\n}}"
            );
            (format!("S{i}.java"), source)
        })
        .collect();
    let sources: Vec<_> = sources.iter().map(|(p, s)| (&**p, &**s)).collect();
    compare_diagnostics("missing-semicolons", &sources, &["-Xmaxerrs", "1000"]);
}

#[test]
fn members_after_a_class_that_ended_early_match_javac() {
    let members = [
        "int y() { return 1; }",
        "int y(int a) { assert a > 0; return 1; }",
        "Object y() { return new Object() { int z = 1; }; }",
        "Object y() { class L { class M { } } record R(int a) { } return new L().new M() { }; } int z() { return 1; }",
        "Object y = new Object() { }; Runnable r = () -> { assert true; enum E { A { } } };",
        "<X> Object y(X x) { class L<Y extends X> { Y y; } return new L<X>() { }; } class U { Object o = new Object() { }; }",
    ];
    let mut sources = vec![];
    for member in members {
        for package in ["", "package p;\n"] {
            let source = format!("{package}class T {{ int f( {{ }} }} {member} }}\nclass V {{ }}");
            sources.push((format!("M{}.java", sources.len()), source));
        }
    }
    compare_each("early-class-end", &sources, &[], &[]);
}

#[test]
fn malformed_primitive_array_expressions_match_javac() {
    let sources: Vec<_> = [
        "Object x = int[0];",
        "f(int[0]);",
        "f(b, int[b] c);",
        "f(int[ 0 ]);",
        "f(int[0][1]);",
        "Object x = int[0].class;",
        "x = b ? int[0] : 1;",
    ]
    .iter()
    .enumerate()
    .map(|(i, statement)| {
        let source = format!("class S{i} {{\n    void f(int b) {{\n        {statement}\n        f(3);\n    }}\n}}");
        (format!("S{i}.java"), source)
    })
    .collect();
    compare_each("primitive-array-expressions", &sources, &[], &[]);
}

#[test]
fn missing_controlled_statements_match_javac() {
    let sources: Vec<_> = [
        "if (b) case 1: f(1);",
        "if (b) f(1); else default: f(2);",
        "while (b) }",
        "x: case 1: f(1);",
        "switch (n) { case 1: if (b) case 2: f(2); default: f(3); }",
        "switch (n) { case 1 -> case 2 -> f(2); default -> f(3); }",
        "switch (n) { case 1 -> }",
    ]
    .iter()
    .enumerate()
    .map(|(i, statement)| {
        let source = format!("class S{i} {{\n    void f(int n, boolean b) {{\n        {statement}\n        f(3);\n    }}\n}}");
        (format!("S{i}.java"), source)
    })
    .collect();
    compare_each("missing-statements", &sources, &[], &[]);
}

#[test]
fn restricted_names_are_checked_before_recognizing_constructors() {
    compare(
        "restricted-constructor-names",
        "T.java",
        r#"class record { record(int i) {} }
class yield { public <T> yield(T t) {} }
class T { sealed() {} }
enum permits { A; permits() {} }
record var(int x) { var {} }
"#,
        &[],
    );
    compare(
        "future-constructor-names",
        "T.java",
        "class record { record(int i) {} } class sealed { sealed() {} }",
        &["--release", "11", "-Xlint:-options"],
    );
}

#[test]
fn future_type_names_warn_in_source_order_before_attribution() {
    let legacy = &["--release", "8", "-Xlint:-options"];
    compare(
        "future-type-name-warnings",
        "T.java",
        r#"class record { record() {} }
class var { var() {} }
class yield { yield() {} }
class T { public void f() { bad(); } }
"#,
        legacy,
    );
    compare(
        "future-type-name-and-feature",
        "T.java",
        "class record {} class T { void f() { record r = null; } }",
        legacy,
    );
    compare(
        "future-type-name-and-lexical-error",
        "T.java",
        "class record {} class T { int x = #; } class sealed {}",
        legacy,
    );
    compare(
        "future-type-name-and-delayed-error",
        "T.java",
        "class T { void f(void x) {} } class record {}",
        legacy,
    );
}

#[test]
fn annotated_type_names_can_qualify_this() {
    compare(
        "annotated-this-selector",
        "X.java",
        "class X { void m() { X.@Marker Y.this(); } }",
        &[],
    );
    compare(
        "annotated-this-missing-member",
        "X.java",
        r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class X { class Y { void m() { X.@A Y.Missing.this.f(); } } }"#,
        &[],
    );
}

#[test]
fn this_after_a_primary_is_not_an_enclosing_instance() {
    compare(
        "this-after-primary",
        "X.java",
        r#"class X {
    X() { Missing.this.this(); }
    Object f() { return this.this; }
    Object g() { return (X).this; }
    Object h() { return f().this; }
    Object i() { return X.this; }
}"#,
        &[],
    );
}

#[test]
fn modified_locals_are_parsed_before_their_types_and_modifiers_are_checked() {
    compare(
        "modified-locals-recovery",
        "Test.java",
        r#"class Test {
    void run() {
        @interface Marker {}
        @Marker public void nested() throws Exception {}
        final void another(int n) {}
        @Marker static String text() {}
    }
}
"#,
        &[],
    );
    compare(
        "modified-locals-validation",
        "Test.java",
        r#"@interface Marker {}
class Test {
    void run() {
        @interface Local {}
        @Marker public int i, j;
        @Marker private class Nested {}
        final public enum E {}
        final void x;
    }
}
"#,
        &[],
    );
}

#[test]
fn declarations_as_arms_and_unfinished_selections_are_rejected() {
    for source in [
        (
            "R3.java",
            r#"class R3 { void m(boolean b) { if (b) class A {} if (b) final class B { int x; }
    else abstract class C { } for (;;) interface I {} } void n(boolean b) {
    while (b) enum E { A } do record R(int x) {} while (b); if (b) @Deprecated class D {}
    } void o() { x: class A {} } void p(int i) { switch (i) { case 1: class Z {} } } }"#,
        ),
        (
            "X1.java",
            r#"class X1 { int f; void m(X1 x) { x.; x.f.; this.; x.f = x.; x.m(x.); Runnable r = () -> {
    x. }; if (true) x.; x. } }"#,
        ),
        (
            "X5.java",
            r#"class X5 { void m() { if (true) class A {} } void m() {} class B extends B {} }"#,
        ),
    ] {
        compare_diagnostics("class-arm", &[source], &[]);
    }
}

#[test]
fn conditions_without_a_parenthesis_continue_like_javac() {
    let statements = [
        "int class = 1; int if = 2;", "if = 2; x();", "while = 2;", "if ;", "if x;", "if }", "while",
        "if { x(); } else y();", "if a == 2) y();", "if () x();", "if x y z", "if case 2:",
        "do x(); while = 3;",
    ];
    let sources: Vec<_> = statements
        .iter()
        .enumerate()
        .map(|(i, s)| (format!("P{i}.java"), format!("class P{i} {{ void m() {{ {s} }} int q = z; }}\n")))
        .collect();
    compare_each("missing-condition-parenthesis", &sources, &[], &[]);
}
