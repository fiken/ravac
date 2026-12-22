mod common;

use common::{compare_diagnostics, compare_program};

#[test]
fn element_values_are_attributed_like_javac() {
    let output = compare_diagnostics(
        "annotation-values",
        &[(
            "Values.java",
            r#"import java.lang.annotation.*;
            enum Color { RED, GREEN }
            @interface Num { int value(); }
            @interface Small { byte value(); }
            @interface Text { String value(); }
            @interface Paint { Color value(); }
            @interface Kind { Class<?> value(); }
            @interface Nums { int[] value(); }
            @interface Holder { Num value(); }
            @Num(Values.TEXT)
            @Text(Color.RED)
            @Paint(Values.NUMBER)
            @Holder(Values.NUMBER)
            @Small(300)
            class Values {
                static final int NUMBER = 1;
                static final String TEXT = "";
                static int counter;
                static final Color LATER = Color.GREEN;
                static final Class<?> TYPE = Object.class;
                @Num(counter) int a;
                @Paint(LATER) int b;
                @Kind(TYPE) int c;
                @Nums(new int[] {1}) int d;
                @Num({1, 2}) int e;
                @Num(@Num(1)) int f;
                @Paint(Color.BLUE) int g;
                @Text(missing) int h;
                @Text("a".trim()) int i;
                @Num(hashCode = 1) int j;
                @Retention(RetentionPolicy.RUNTIME) int k;
            }"#,
        )],
        &[],
    );
    assert!(
        output.contains("compiler.err.attribute.value.must.be.constant"),
        "{output}"
    );
}

#[test]
fn constant_element_values_from_sources_and_imports_compile() {
    let output = compare_program(
        "annotation-constants",
        r#"package demo;
        import static java.lang.Integer.MAX_VALUE;
        import java.lang.annotation.*;
        import java.util.Arrays;
        @Retention(RetentionPolicy.RUNTIME)
        @interface Info {
            byte small();
            long big() default MAX_VALUE + 1L;
            String text() default Main.PREFIX + "-" + (char) ('a' + Main.OFFSET);
            Class<?>[] types() default {int.class, String[].class};
            Thread.State state() default Thread.State.NEW;
        }
        class Main {
            static final String PREFIX = "p";
            static final int OFFSET = Inner.STEP * 2;
            static class Inner { static final int STEP = 1; }
            @Info(small = OFFSET + 1, state = Thread.State.BLOCKED)
            public static void main(String[] args) throws Exception {
                Info info = Main.class.getMethod("main", String[].class).getAnnotation(Info.class);
                System.out.println(info.small() + " " + info.big() + " " + info.text() + " "
                    + Arrays.toString(info.types()) + " " + info.state());
            }
        }"#,
    );
    assert_eq!(
        output,
        b"3 2147483648 p-c [int, class [Ljava.lang.String;] BLOCKED\n"
    );
}

#[test]
fn element_values_see_record_members_and_local_names() {
    let output = compare_diagnostics(
        "annotation-value-scopes",
        &[(
            "Scopes.java",
            r#"@interface Num { int value(); }
            @interface Small { byte value(); }
            @interface Kind { Class<? extends Number> value(); }
            record R(@Num(C) int b) { static final int C = 1; }
            class Scopes {
                static final int X = 300;
                static { final int s = 1; @Num(s) int t = 0; }
                void m() {
                    final int X = 1;
                    @Small(X) int v = 0;
                }
                Scopes self;
                @Kind(String.class) int a;
                @Num(null) int b;
                @Num(this.X) int c;
                @Num(self.X) int d;
                @Num(new int[] {1}[0]) int e;
                @Small(X) int f;
            }"#,
        )],
        &[],
    );
    assert!(output.contains("compiler.misc.type.null"), "{output}");
}

#[test]
fn malformed_annotation_declarations_are_reported_like_javac() {
    compare_diagnostics(
        "annotation-declarations",
        &[(
            "Shapes.java",
            r#"interface Base {}
            @interface Generic<T> { int a(); }
            @interface Extending extends Base {}
            @interface WithBody { default int m() { return 0; } }
            interface Plain { int value() default 1; int body() { return 0; } }
            class Holder { int value() default 1; void m() { int x = "s"; } }
            @interface Both<T> extends java.lang.annotation.Annotation {}
            class Outer { @interface Inner<T> {} }"#,
        )],
        &[],
    );
}

#[test]
fn package_annotations_outside_package_info_are_rejected() {
    compare_diagnostics(
        "package-annotations",
        &[(
            "p/X.java",
            "@Deprecated\npackage p;\nclass X { int x = \"s\"; }",
        )],
        &[],
    );
}

#[test]
fn class_literals_of_implicitly_generic_members_are_erased() {
    let output = compare_program(
        "erased-class-literal",
        r#"package demo;
        import java.lang.annotation.*;
        public class Main {
            @Retention(RetentionPolicy.RUNTIME) @interface A { Class<?> value(); }
            static class Generic<T> {
                @A(Inner.class) static class Nested {}
                class Inner {}
                Class<?> literal() { return Inner.class; }
            }
            public static void main(String[] args) {
                System.out.println(Generic.Nested.class.getAnnotation(A.class).value().getName());
                System.out.println(new Generic<String>().literal().getName());
            }
        }"#,
    );
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "demo.Main$Generic$Inner\ndemo.Main$Generic$Inner\n"
    );
}

#[test]
fn local_annotation_values_use_the_variable_scope() {
    compare_diagnostics(
        "local-annotation-operands",
        &[(
            "Main.java",
            r#"@interface Text { String value(); }
            @interface Count { int value(); }
            @interface Kind { Class<?> value(); }
            @interface Choice { E value(); }
            @interface Nested { Text value(); }
            enum E { A }
            class Main {
                static final int field = 1;
                void m() {
                    @Count(field) int a=1, field=2;
                    @Text(first) var first = "";
                    @Kind(kind) var kind = Object.class;
                    @Choice(choice) var choice = E.A;
                    @Nested(@Text(n)) var n = "";
                    @Text(c + "!") final var c = "";
                    @Count(c) int wrong = 0;
                    @Count(wrong) int mutable = 0;
                    @Text(c) int ok = 0;
                    @Text(noInit) var noInit;
                    @Text(badInit) var badInit = missing;
                }
            }"#,
        )],
        &[],
    );
    compare_diagnostics(
        "local-annotation-field-access",
        &[(
            "Fields.java",
            r#"@interface Count { int value(); }
            class Hidden { private static final int secret = 1; }
            class Fields { void m() { final int n = 1; @Count(n + Hidden.secret) var x=2; } }"#,
        )],
        &[],
    );
}

#[test]
fn a_field_hides_a_type_in_an_annotation_value() {
    for source in [
        (
            "T1.java",
            r#"@interface AN { int value(); } class T1 { static class X { static final int C = 1; }
    static class Y { int C; static final int D = 1; } static Y X; @AN(X.C) void m() {}
    @AN(X.D) void n() {} @AN(T1.X.C) void o() {} static class Z extends X0 {
    @AN(Q.C) int p; } static class X0 { static Y Q; } static class Q {
    static final int C = 1; } }"#,
        ),
        (
            "T3.java",
            r#"@interface AN { int value(); } class T3 { static class X { static final int C = 1; }
    static final Y X = null; static class Y { } @AN(X.C) void m() {} }
    @AN(X3.C) class X3 { static X3 X3; static final int C = 1; @AN(X3.C) int z; }"#,
        ),
        (
            "T10.java",
            r#"import java.util.function.*;
@interface AN { int value(); } class T10 { static class X { static final int C = 1; }
    static class Y { int C; } static Y X; @AN(X.C) void m() {} }"#,
        ),
    ] {
        compare_diagnostics("annotation-field-over-type", &[source], &[]);
    }
}

#[test]
fn a_local_variable_hides_the_type_in_an_annotation_value() {
    common::compare_diagnostics(
        "annotation-value-hidden-type",
        &[(
            "T.java",
            r#"@interface A { int value(); }
class T {
    static class X { static final int C = 1; }
    static class Y { static final int C = 1; }
    void a() { Y X = null; @A(X.C) int z; }
    void b() { String X = null; @A(X.C) int z; }
    void c() { @A(X.C) int z; Y X = null; }
    void d() { { Y X = null; } @A(X.C) int z; }
    void e() { String X = null; @A(T.X.C + 1) int z; }
    void f() { Y X = null; { @A(1 + X.C) int z; } }
}"#,
        )],
        &[],
    );
}
