mod common;

use common::{compare_class_files, compare_diagnostics, compare_program};

#[test]
fn functional_interface_annotations_are_checked_like_javac() {
    let source = r#"
class F {
    @FunctionalInterface static class A { }
    @FunctionalInterface @interface D { }
    @FunctionalInterface interface E { default void m() { } }
    @FunctionalInterface interface G { String toString(); }
    @FunctionalInterface interface H { void m(); void n(); }
    @FunctionalInterface sealed interface S permits T { void m(); }
    static final class T implements S { public void m() { } }
    interface Foo<X, N extends Number> { void m(X x); void m(N n); }
    @FunctionalInterface interface Baz extends Foo<Integer, Integer> { }
    @FunctionalInterface interface I { void m(); }
    void local() { @FunctionalInterface interface M { } }
}
"#;
    compare_diagnostics(
        "functional-interface-annotations",
        &[("F.java", source)],
        &[],
    );
}

#[test]
fn sealed_and_annotation_interfaces_are_not_lambda_targets() {
    let source = r#"
sealed interface Se<T> permits Im { void m(T t); }
final class Im implements Se<String> { public void m(String s) { } }
class D {
    static void takeS(Se<String> t) { }
    static void takeA(Override o) { }
    void f() { takeS(x -> { }); takeA(() -> { }); }
}
"#;
    compare_diagnostics("non-functional-targets", &[("D.java", source)], &[]);
}

#[test]
fn lambda_parameters_keep_only_type_annotations() {
    let output = compare_program(
        "lambda-parameter-annotations",
        r#"package demo;
import java.lang.annotation.*;
import java.lang.reflect.Method;
import java.util.Arrays;
public class Main {
    @Retention(RetentionPolicy.RUNTIME) @Target({ElementType.TYPE_USE, ElementType.PARAMETER}) @interface T {}
    @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.PARAMETER) @interface P {}
    interface F { void m(String s, int x); }
    public static void main(String[] args) {
        int captured = args.length;
        F f = (@T @P String s, @P int x) -> System.out.println(s + x + captured);
        f.m("a", 1);
        for (Method m : Main.class.getDeclaredMethods()) {
            if (m.getName().startsWith("lambda$")) {
                System.out.println(Arrays.deepToString(m.getParameterAnnotations()));
                System.out.println(Arrays.toString(m.getAnnotatedParameterTypes()[0].getAnnotations()));
            }
        }
    }
}"#,
    );
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "a10\n[[], [], []]\n[@demo.Main.T()]\n"
    );
}

#[test]
fn deprecated_annotations_are_reported_after_the_signature() {
    let source = r#"
@DA
class T<X extends DC> extends DC {
    @DA DC f1 = new DC();
    @DA <Y extends DC> DC m(@DA DC a, @DA int b, DC c) throws DE {
        @DA DC lv = new DC();
        class L extends DC { @DA DC g; }
        Runnable r = () -> { @DA DC x; };
        return null;
    }
    @DA T() throws DE { }
    @DA enum E { @DA A }
    @DA void old() { }
}
class Base { @Deprecated void old() { } }
@DA(DC.class) class M<X extends DC> extends Base implements Comparable<DC>, DI {
    public int compareTo(DC o) { return 0; }
    @DA void old() { }
}
@Deprecated interface DI { }
@Deprecated class DC { }
@Deprecated class DE extends Exception { }
@Deprecated @interface DA { Class<?> value() default Object.class; }
"#;
    compare_diagnostics(
        "deprecated-annotation-order",
        &[("T.java", source)],
        &["-Xlint:deprecation"],
    );
}

#[test]
fn deprecated_expression_annotations_follow_the_type_tree() {
    let source = r#"
import java.lang.annotation.*;
@Deprecated @Target(ElementType.TYPE_USE) @interface A { }
@interface Mark { int value(); }
class Outer { class Inner { } }
class T {
    @A String @A [] [] field = new @A String @A [0] @A [];
    @SuppressWarnings("deprecation") Object quiet = new @A Object();
    Object value(Object x) {
        Runnable r = () -> {
            @A Object a = null;
            @A boolean b = x instanceof @A String;
        };
        @SuppressWarnings("deprecation") Object hidden = (@A String) x;
        @Mark((@A int) 1) Object visible = new @A String();
        Object nested = (@A Outer.@A Inner) x;
        Object intersection = (java.util.@A List<@A String> & java.util.@A RandomAccess) x;
        return (@A String @A []) x;
    }
}
"#;
    for flags in [
        &["-Xlint:deprecation"][..],
        &["-Xlint:deprecation", "-Xmaxwarns", "3", "-Werror"],
    ] {
        compare_diagnostics(
            "deprecated-expression-annotations",
            &[("T.java", source)],
            flags,
        );
    }
}

#[test]
fn duplicate_package_infos_are_reported_like_javac() {
    let annotated = "@Deprecated\npackage a.bc;\n";
    let plain = "package a.bc;\n";
    let both = "@Deprecated @SuppressWarnings(\"x\")\npackage a.bc;\n";
    compare_diagnostics(
        "duplicate-package-info",
        &[
            ("p1/package-info.java", annotated),
            ("p2/package-info.java", both),
        ],
        &[],
    );
    compare_diagnostics(
        "single-annotated-package-info",
        &[
            ("p1/package-info.java", plain),
            ("p2/package-info.java", annotated),
        ],
        &[],
    );
}

#[test]
fn raw_functional_interfaces_need_one_erased_method() {
    let source = r#"
import java.util.function.*;
class R {
    interface Sup<X> { boolean m(X x); }
    interface Sub<X> extends Sup<String> { boolean m(String s); }
    @FunctionalInterface
    interface Thrower<T> extends BiConsumer<T, Consumer<Throwable>> {
        default void accept(T elem, Consumer<Throwable> handler) { }
        void acceptThrows(T elem) throws Throwable;
    }
    static boolean check(Object o) { return true; }
    void raw() {
        Sub s1 = c -> true;
        Sub s2 = R::check;
        Thrower t = e -> { };
    }
    void generic() {
        Sub<Integer> s1 = c -> true;
        Thrower<String> t = e -> { };
    }
}
"#;
    compare_diagnostics("raw-functional-interfaces", &[("R.java", source)], &[]);
}

#[test]
fn raw_functional_arguments_are_checked_after_overload_resolution() {
    let source = r#"
import java.util.function.Consumer;
class C {
    interface Base<T> { void accept(T value); }
    interface Action<T> extends Base<String> {
        default void accept(String value) {}
        void run(T value);
    }
    static class Box<T> { Box(Action<T> action) {} }
    static void both(Action first, Action second) {}
    static <T> void generic(T value, Action action) {}
    static void take(Action action) {}
    static void take(Consumer<Object> action) {}
    static void print(Object value) {}
    void calls() {
        new Box(x -> print(x));
        new Box(C::print);
        new Box<String>(C::print);
        take(x -> print(x));
        take(C::print);
        both(C::missing, C::print);
        both(C::print, C::missing);
        generic(1, C::print);
    }
}"#;
    for format in ["-Xdiags:compact", "-Xdiags:verbose"] {
        compare_diagnostics(
            "raw-functional-arguments",
            &[("C.java", source)],
            &[format, "-Xlint:unchecked"],
        );
    }
}

#[test]
fn deprecated_constructors_are_reported_for_diamonds_and_anonymous_classes() {
    compare_diagnostics(
        "deprecated_constructors",
        &[(
            "D.java",
            r#"class D {
    G<Object> a = new G<>();
    G<Object> b = new G<>(1, "x");
    G<Object> c = new G<Object>();
    O.In<String> d = new O.In<>();
    O.In<String> e = new O.In<>() {};
    G<String> f = new <Integer>G<String>(1, "y");
    Object g = new F() {};
    Object h = new F(1) {};
}
class G<T> {
    @Deprecated G() {}
    @Deprecated <U> G(U u, T t) {}
}
class O { static class In<Y> { @Deprecated In() {} } }
class F { @Deprecated F() {} @Deprecated F(int x) {} Object own = new F() {}; }
"#,
        )],
        &["-Xlint:deprecation"],
    );
}

#[test]
fn mixed_retention_annotations_follow_classfile_attribute_order() {
    compare_class_files(
        "mixed-retention-annotation-order",
        &[(
            "Main.java",
            r#"package demo;
import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME) @interface Visible {}
@interface Invisible {}
@Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE) @interface VisibleType {}
@Target(ElementType.TYPE_USE) @interface InvisibleType {}
class Marked {
    @Invisible @Visible @InvisibleType @VisibleType String method(
            @Invisible @Visible @InvisibleType @VisibleType String first, @Visible int second) {
        return (@InvisibleType @VisibleType String) first;
    }
}
public class Main { public static void main(String[] args) {} }
"#,
        )],
        &["demo.Marked"],
    );
}

#[test]
fn unknown_binary_annotation_targets_are_checked_at_declarations() {
    use common::{Workspace, jdk, success};
    use std::fs;

    let workspace = Workspace::new("unknown-binary-annotation-target");
    let source = workspace.0.join("A.java");
    fs::write(
        &source,
        "import java.lang.annotation.*; @Target({ElementType.TYPE_USE, ElementType.PACKAGE}) @interface A {}",
    ).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&workspace.0)
            .arg(&source),
    );
    fs::remove_file(source).unwrap();
    let class = workspace.0.join("A.class");
    let mut bytes = fs::read(&class).unwrap();
    let offset = bytes.windows(7).position(|s| s == b"PACKAGE").unwrap();
    bytes[offset..offset + 7].copy_from_slice(b"UNKNOWN");
    fs::write(class, bytes).unwrap();

    let cp = workspace.0.to_str().unwrap();
    compare_diagnostics(
        "unknown-target-on-declaration",
        &[(
            "C.java",
            "class C<@A T> { @A int i; void m() { @A int j; } }",
        )],
        &["-cp", cp, "-nowarn"],
    );
    compare_diagnostics(
        "unknown-target-on-lambda",
        &[(
            "C.java",
            "class C { java.util.function.Consumer<String> c = (@A var s) -> {}; }",
        )],
        &["-cp", cp, "-nowarn"],
    );
    compare_diagnostics(
        "unknown-target-on-type",
        &[("C.java", "class C { java.util.List<@A String> list; }")],
        &["-cp", cp, "-nowarn"],
    );
    compare_diagnostics(
        "unknown-target-binary-warning",
        &[("C.java", "class C { A value; }")],
        &["-cp", cp, "-Werror"],
    );
    compare_diagnostics(
        "unknown-target-missing",
        &[(
            "C.java",
            "class C { @A @interface D {} class N { DoesNotExist f; } }",
        )],
        &["-cp", cp, "-Xmaxerrs", "1"],
    );
    for (name, source) in [
        ("unknown-target-bound", "class C<T extends A> {}"),
        ("unknown-target-member", "class C { @A int value; }"),
        (
            "unknown-target-completion",
            "class C { @A @interface D {} record R(int value) {} }",
        ),
    ] {
        compare_diagnostics(name, &[("C.java", source)], &["-cp", cp]);
    }
}

#[test]
fn binary_annotation_targets_resolve_against_the_selected_release() {
    use common::{Workspace, jdk, ravac, success};
    use std::fs;

    let work = Workspace::new("unknown-target-older-release");
    let source = work.0.join("A.java");
    fs::write(&source, "import java.lang.annotation.*; @Target({ElementType.TYPE, ElementType.RECORD_COMPONENT}) @interface A {}").unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&work.0)
            .arg(&source),
    );
    fs::remove_file(source).unwrap();
    fs::write(work.0.join("C.java"), "class C { A a; }").unwrap();
    for flags in [
        &["-Werror"][..],
        &[
            "-Werror",
            "-nowarn",
            "-XDexpectKeys=compiler.warn.unknown.enum.constant",
        ],
    ] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler
                .current_dir(&work.0)
                .args(["--release", "8", "-Xlint:-options", "-XDrawDiagnostics"])
                .args(flags)
                .arg("C.java")
                .output()
                .unwrap();
            (
                output.status.code(),
                String::from_utf8(output.stderr).unwrap(),
            )
        };
        assert_eq!(run(ravac()), run(jdk("javac")));
    }
}

#[test]
fn obsolete_binary_annotation_elements_warn_at_the_annotated_class() {
    use common::{Workspace, jdk, ravac, success};
    use std::fs;

    let work = Workspace::new("binary-annotation-members");
    fs::write(
        work.0.join("Outer.java"),
        r#"import java.lang.annotation.*;
class Outer {
    @Target(ElementType.RECORD_COMPONENT) @interface A { int old(); }
    @Target(ElementType.PARAMETER) @Retention(RetentionPolicy.RUNTIME) @interface V { int id(); }
    @Target(ElementType.PARAMETER) @interface I { int id(); }
}
record Data(@Outer.A(old=1) int number) {
    void method(@Outer.V(id=1) @Outer.I(id=2) int first, @Outer.I(id=3) int second) {}
}"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&work.0)
            .args(["--release", "21", "Outer.java"]),
    );
    fs::remove_file(work.0.join("Outer.java")).unwrap();
    fs::write(work.0.join("Use.java"), "class Use { Data data; }").unwrap();
    for annotation in ["Outer$A", "Outer$V", "Outer$I"] {
        fs::remove_file(work.0.join(format!("{annotation}.class"))).unwrap();
    }

    let check = |release, flags: &[&str]| {
        let run = |mut compiler: std::process::Command| {
            let out = compiler
                .current_dir(&work.0)
                .args(["--release", release])
                .args(flags)
                .arg("Use.java")
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stderr).unwrap())
        };
        assert_eq!(run(ravac()), run(jdk("javac")), "{flags:?}");
    };
    check("21", &["-Werror", "-Xlint:-classfile"]);
    check("21", &["-Werror", "-Xlint:classfile", "-XDrawDiagnostics"]);
    check("21", &["-Xlint:classfile"]);
    check("15", &["-Werror", "-Xlint:classfile", "-XDrawDiagnostics"]);
    fs::copy(work.0.join("Data.class"), work.0.join("Outer$A.class")).unwrap();
    check("21", &["-Werror", "-Xlint:classfile", "-XDrawDiagnostics"]);
}

#[test]
fn missing_method_annotations_follow_javacs_annotate_queue() {
    let diagnostics = compare_diagnostics(
        "method_annotation_queue",
        &[(
            "X.java",
            r#"class X {
  @A void m(@B String s, Zork z) {}
  @C Zork2 f;
  @D <@E T> @F String g(@G int x) throws @H Exception { return null; }
  @I X(@J int a) {}
  @K <@L T> X(@M T t, @N int b) {}
  @O abstract static class Y { @P abstract void q(@Q int i); }
}
"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err.cant.resolve").count(), 19);
}
