mod common;

use common::{Workspace, compare_diagnostics, compare_program, jdk, ravac, success};

#[test]
fn enum_constants_keep_type_use_annotations_on_the_declaration() {
    let source = r#"package demo;
import java.lang.annotation.*;
@Target({ElementType.FIELD, ElementType.TYPE_USE})
@Retention(RetentionPolicy.RUNTIME)
@interface Both {}
@Target(ElementType.TYPE_USE)
@Retention(RetentionPolicy.RUNTIME)
@interface Use {}
enum E {
    @Both @Use A, @Both @Use B {};
    @Both @Use static E other;
}
class Main {
    public static void main(String[] args) throws Exception {
        for (String name : new String[]{"A", "B", "other"}) {
            var f = E.class.getDeclaredField(name);
            var type = f.getAnnotatedType();
            System.out.println(f.isAnnotationPresent(Both.class) + " " + type.isAnnotationPresent(Both.class)
                + " " + f.isAnnotationPresent(Use.class) + " " + type.isAnnotationPresent(Use.class));
        }
    }
}"#;
    assert_eq!(
        compare_program("enum-constant-annotations", source),
        b"true false true false\ntrue false true false\ntrue true false true\n",
    );
}

#[test]
fn local_types_include_the_enclosing_instance_in_annotation_paths() {
    let source = r#"package demo;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE)
@Retention(RetentionPolicy.RUNTIME)
@interface A {}
class Main {
    void run() throws Exception {
        class Local {
            class Member { @A Member field; }
            @A Local field;
            @A Local method(@A Local other) { return other; }
        }
        class Other { @A Local field; }
        var t = Local.class;
        var m = t.getDeclaredMethod("method", t);
        System.out.println(t.getDeclaredField("field").getAnnotatedType().isAnnotationPresent(A.class));
        System.out.println(Other.class.getDeclaredField("field").getAnnotatedType().isAnnotationPresent(A.class));
        System.out.println(Local.Member.class.getDeclaredField("field").getAnnotatedType().isAnnotationPresent(A.class));
        System.out.println(m.getAnnotatedReturnType().isAnnotationPresent(A.class));
        System.out.println(m.getAnnotatedParameterTypes()[0].isAnnotationPresent(A.class));
    }
    public static void main(String[] args) throws Exception { new Main().run(); }
}"#;
    assert_eq!(compare_program("local-self-annotations", source), b"true\ntrue\ntrue\ntrue\ntrue\n");
}

const ANONYMOUS: &str = r#"package demo;
import java.lang.annotation.*;
import java.lang.reflect.AnnotatedType;
import java.util.Arrays;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface B {}
class Box<T> {}
interface Shape {}
public class Main {
    static Object boxed() { return new @A Box<@B String>() {}; }
    static Object shaped() { return new @A Shape() {}; }
    class Inner {}
    Object inner() { return new @A Inner(); }
    Object anonymousInner() { return new @A Inner() {}; }
    static void print(AnnotatedType type) {
        System.out.println(Arrays.toString(type.getAnnotations()));
        if (type instanceof java.lang.reflect.AnnotatedParameterizedType p) {
            System.out.println(Arrays.toString(p.getAnnotatedActualTypeArguments()[0].getAnnotations()));
        }
    }
    public static void main(String[] args) {
        print(boxed().getClass().getAnnotatedSuperclass());
        print(shaped().getClass().getAnnotatedInterfaces()[0]);
    }
}"#;

#[test]
fn annotated_anonymous_supertypes_match_javac() {
    let output = compare_program("anonymous-type-annotations", ANONYMOUS);
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "[@demo.A()]\n[@demo.B()]\n[@demo.A()]\n"
    );
}

const NESTED: &str = r#"package demo;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface B {}
interface Shape {}
enum Kind { X { Object m() { return new @A Shape() {}; } }; Object m() { return null; } }
public class Main {
    class Inner<T> {
        static Object fromStatic() { return new @A Shape() {}; }
        Object nested() { return new Object() { Object x() { return new @A Shape() {}; } }; }
    }
    class Plain {}
    static class Nested<T> {}
    class I1 { class I2 { static Object s() { return new @A Shape() {}; } } }
    static Object fromStatic() { return new @A Shape() {}; }
    Object fromInstance() { return new @A Shape() {}; }
    Object fromLambda() { Runnable r = () -> { Object o = new @A Shape() {}; }; return r; }
    static Object fromLocal() { class L { Object x() { return new @A Shape() {}; } } return new L(); }
    Object arguments() { return new Inner<@B String>() {}; }
    Object leading() { return new @A Inner<@B String>(); }
    Object array() { return new @A Plain[3]; }
    Object staticArguments() { return new Nested<@B String>() {}; }
    Object qualified() { return new @A Main.Plain(); }
    Object member() { return new Main.@A Plain(); }
}"#;

/// Type annotations of the given kinds across all class files, excluding bytecode positions.
fn instruction_annotations(dir: &std::path::Path, kinds: &[&str]) -> Vec<String> {
    let mut classes: Vec<_> = std::fs::read_dir(dir.join("demo"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    classes.sort();
    let mut lines = vec![];
    for class in classes {
        let name = format!("demo.{}", class.trim_end_matches(".class"));
        let listing = success(jdk("javap").args(["-v", "-p", "-cp"]).arg(dir).arg(&name));
        for line in String::from_utf8(listing.stdout).unwrap().lines() {
            if let Some((_, rest)) = line.split_once("(): ")
                && kinds.iter().any(|kind| rest.starts_with(kind))
            {
                let parts: Vec<_> = rest
                    .split(", ")
                    .filter(|part| !part.starts_with("offset="))
                    .collect();
                lines.push(format!("{name} {}", parts.join(", ")));
            }
        }
    }
    lines
}

/// Compiles `source` with javac and ravac and returns each compiler's annotations of the requested
/// `kinds`.
fn compiled_annotations(name: &str, source: &str, kinds: &[&str]) -> [Vec<String>; 2] {
    let workspace = Workspace::new(name);
    let dir = &workspace.0;
    let path = dir.join("Main.java");
    std::fs::write(&path, source).unwrap();
    [("javac", jdk("javac")), ("ravac", ravac())].map(|(name, mut compiler)| {
        let out = dir.join(name);
        success(compiler.arg("-d").arg(&out).arg(&path));
        instruction_annotations(&out, kinds)
    })
}

#[test]
fn type_parameter_indices_are_not_limited_by_the_annotation_encoding() {
    let mut params: Vec<_> = (0..260).map(|i| format!("T{i}")).collect();
    params[256] = "@A T256".into();
    params[259] = "T259 extends @A CharSequence".into();
    let params = params.join(", ");
    let mut args = vec!["String"; 260];
    args[2] = "@A String";
    args[258] = "@A String";
    let args = args.join(", ");
    let source = format!(r#"package demo;
import java.lang.annotation.*;
@Target({{ElementType.TYPE_PARAMETER, ElementType.TYPE_USE}}) @interface A {{}}
public class Main<{params}> {{
    static <{params}> T259 last(T259 value) {{ return value; }}
    Main<{args}> field;
    static String value() {{ return Main.<{args}>last("ok"); }}
}}"#);
    let kinds = ["CLASS_TYPE_PARAMETER", "METHOD_TYPE_PARAMETER", "FIELD", "METHOD_INVOCATION_TYPE_ARGUMENT"];
    let [expected, actual] = compiled_annotations("wide-parameter-indices", &source, &kinds);
    assert_eq!(actual, expected);
    assert_eq!(expected.len(), 8);
}

// Compare offsets as well as type indices, inspecting only Main even when
// the bounds introduce hundreds of other class files.
fn check_main_annotations(name: &str, source: &str, count: usize) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    std::fs::write(&file, source).unwrap();
    let annotations = |name: &str, mut compiler: std::process::Command| {
        let out = workspace.0.join(name);
        success(compiler.arg("-d").arg(&out).arg(&file));
        let listing = success(jdk("javap").args(["-v", "-cp"]).arg(out).arg("Main"));
        String::from_utf8(listing.stdout).unwrap().lines()
            .filter_map(|line| line.split_once("(): ").map(|(_, rest)| rest.to_owned()))
            .collect::<Vec<_>>()
    };
    let expected = annotations("javac", jdk("javac"));
    assert_eq!(annotations("ravac", ravac()), expected);
    assert_eq!(expected.len(), count);
}

#[test]
fn intersection_bounds_can_exceed_a_byte() {
    let interfaces: String = (0..258).map(|i| format!("interface I{i} {{}}\n")).collect();
    let mut bounds: Vec<_> = (0..258).map(|i| format!("I{i}")).collect();
    bounds[257] = "@A I257".into();
    let bounds = bounds.join(" & ");
    let source = format!(r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {{}}
{interfaces}
class Main<T extends {bounds}> {{
    static Object cast(Object value) {{ return ({bounds}) value; }}
}}"#);
    check_main_annotations("wide-bound-indices", &source, 2);
}

#[test]
fn intersection_annotations_share_the_outer_cast_offset() {
    let source = r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
interface I {}
interface J {}
interface K extends I {}
class Main {
    static Object ordinary(Object x) { return (@A I & @A J) x; }
    static J converted(Object x) { return (@A I & @A J) x; }
    static Object redundant(Object x) { return (@A I & @A K) x; }
    static Object lambda() { return (@A Runnable & @A I) () -> {}; }
    static Object reference() { return (@A Runnable & @A I) Main::run; }
    static void run() {}
}"#;
    check_main_annotations("intersection-cast-offset", source, 10);
}

#[test]
fn pattern_annotations_end_at_the_short_circuit_branch() {
    let [javac, ravac] = compiled_annotations(
        "pattern-annotation-scope",
        r#"package demo;
            import java.lang.annotation.*;
            @Target(ElementType.TYPE_USE) @interface A {}
            class Main {
                boolean test(Object o) {
                    return o instanceof @A String s && s.isEmpty();
                }
                boolean nested(Object o, boolean flag) {
                    return o instanceof @A String s && s.isEmpty() || flag;
                }
                static Object field;
                boolean matched = field instanceof @A String s && s.isEmpty();
                record Box(String value) {}
                boolean boxed = field instanceof Box(@A String s) && s.isEmpty();
                void records() {
                    boolean first = field instanceof Box(@A String s) && s.isEmpty();
                    boolean second = field instanceof Box(@A String s) && s.isEmpty();
                }
                void blank() {
                    @A String s;
                    boolean b = field instanceof String && (s = (String) field) == s && s.isEmpty();
                }
                void locals() {
                    boolean first = field instanceof @A String s && s.isEmpty();
                    boolean second = field instanceof @A String s && s.isEmpty();
                }
            }"#,
        &["LOCAL_VARIABLE"],
    );
    assert_eq!(javac.len(), 9);
    assert_eq!(javac, ravac);
}

#[test]
fn annotated_allocation_follows_assertion_status_initialization() {
    let workspace = Workspace::new("assertion-type-annotation");
    let file = workspace.0.join("Main.java");
    std::fs::write(
        &file,
        r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class Main {
    static { new @A Object() {}; }
    void check(boolean flag) { assert flag; }
}"#,
    )
    .unwrap();
    let listing = |mut compiler: std::process::Command, dir: &str| {
        let out = workspace.0.join(dir);
        success(compiler.arg("-d").arg(&out).arg(&file));
        common::javap(&out, "Main")
    };
    for dump in [listing(jdk("javac"), "javac"), listing(ravac(), "ravac")] {
        assert!(dump.contains("16: new // class Main$1"), "{dump}");
        assert!(dump.contains("NEW, offset=16"), "{dump}");
    }
}

#[test]
fn type_annotations_on_allocations_match_javac() {
    let [javac, ravac] = compiled_annotations(
        "allocation-type-annotations",
        NESTED,
        &["NEW", "CLASS_EXTENDS"],
    );
    assert!(javac.len() > 15, "{javac:?}");
    assert_eq!(javac, ravac);
}

#[test]
fn constructor_result_annotations_follow_enclosing_instances() {
    let [javac, ravac] = compiled_annotations(
        "constructor-result-annotations",
        r#"package demo;
            import java.lang.annotation.*;
            @Target({ElementType.CONSTRUCTOR, ElementType.TYPE_USE})
            @Retention(RetentionPolicy.RUNTIME) @interface A {}
            class Base { Base(Object arg) {} }
            class Main extends Base {
                @A Main() {
                    super(new Object() { class BeforeSuper { @A BeforeSuper() {} } });
                }
                class Outer$Member {
                    @A Outer$Member() {}
                    class Inner { @A Inner() {} }
                    static class Nested { @A Nested() {} }
                }
                void method() { class Local { @A Local() {} } }
                static void staticMethod() {
                    class Local { @A Local() {} class Inner { @A Inner() {} } }
                }
                Runnable lambda = () -> { class Local { @A Local() {} } };
                interface I { Object field = new Object() { class Member { @A Member() {} } }; }
                enum E {
                    FIRST(new Object(){ class Member { @A Member() {} } }),
                    SECOND((Runnable) () -> { class Local { @A Local() {} } });
                    E(Object arg) {}
                }
            }"#,
        &["METHOD_RETURN"],
    );
    assert_eq!(javac.len(), 12);
    assert_eq!(javac, ravac);
}

const REFERENCES: &str = r#"package demo;
import java.lang.annotation.*;
import java.util.function.*;
@Target(ElementType.TYPE_USE) @interface A {}
@Target(ElementType.TYPE_USE) @interface B {}
public class Main {
    final String name;
    <T> Main(T t) { name = "main " + t; }
    Main() { this("plain"); }
    class Inner<T> { final Object value; <U> Inner(U u) { value = u; } }
    static <T> Object f(Object o) { return "f " + o; }
    static <T extends Number> Object g(T t) { return "g " + t; }
    static Function<Object, Object> id(Function<Object, Object> f) { return f; }
    Function<Object, Object> a() { return @A Main::<@B Integer>f; }
    Function<String, Object> b() { return Main::<@A String>new; }
    Function<Integer, Object> c() { return @A Inner<@B String>::<@A Integer>new; }
    Supplier<Object> d() { return @A Main::new; }
    Function<Integer, Object> e() { return Main::<@A Integer>g; }
    BiFunction<java.util.List<String>, Integer, String> item() {
        return java.util.List<@A String>::get;
    }
    Object h() { return new <@A String> Main("h"); }
    Object i() { return id(id(@A Main::<@B Integer>f)); }
    public String toString() { return name; }
    public static void main(String[] args) {
        Main m = new Main();
        System.out.println(m.a().apply(1));
        System.out.println(m.b().apply("2"));
        System.out.println(((Inner<?>) m.c().apply(3)).value);
        System.out.println(m.d().get());
        System.out.println(m.e().apply(4));
        System.out.println(m.h());
        System.out.println(((Function<Object, Object>) m.i()).apply(5));
    }
}"#;

#[test]
fn method_references_with_type_annotations_and_type_arguments_match_javac() {
    let output = compare_program("annotated-method-references", REFERENCES);
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "f 1\nmain 2\n3\nmain plain\ng 4\nmain h\nf 5\n"
    );
    let [javac, ravac] = compiled_annotations(
        "annotated-method-reference-attributes",
        REFERENCES,
        &[
            "METHOD_REFERENCE",
            "CONSTRUCTOR_REFERENCE",
            "CONSTRUCTOR_INVOCATION",
        ],
    );
    assert!(javac.len() >= 10, "{javac:?}");
    assert_eq!(javac, ravac);
}

#[test]
fn array_constructor_references_record_qualifier_and_type_argument_annotations() {
    let source = r#"package demo;
        import java.lang.annotation.*;
        import java.util.List;
        import java.util.function.IntFunction;
        @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
        @Target(ElementType.TYPE_USE) @interface B {}
        public class Main {
            static class Outer<T> { class Inner<U> {} }
            public static void main(String[] args) {
                IntFunction<int[][]> ints = (int @A [] @B []::new);
                IntFunction<String[]> strings = @A String[]::<List<@B String>>new;
                IntFunction<List<?>[]> lists = List<?>[]::<Integer>new;
                IntFunction<Outer<?>.Inner<?>[]> nested = Outer<?>.Inner<?> @A []::new;
                System.out.println(ints.apply(2).length + strings.apply(3).length
                    + lists.apply(4).length + nested.apply(1).length);
            }
        }"#;
    assert_eq!(
        compare_program("array-reference-annotations", source),
        b"10\n"
    );
    let [javac, ravac] = compiled_annotations(
        "array-reference-annotation-attributes",
        source,
        &["CONSTRUCTOR_REFERENCE"],
    );
    assert_eq!(javac.len(), 5);
    assert_eq!(javac, ravac);
}

#[test]
fn array_constructor_reference_type_arguments_require_reference_types() {
    for (name, argument) in [("primitive", "int"), ("void", "void")] {
        let source = format!(
            "class T {{ java.util.function.IntFunction<?> f = String[]::<{argument}>new; }}"
        );
        compare_diagnostics(
            &format!("array-reference-{name}"),
            &[("T.java", &source)],
            &[],
        );
    }
}

#[test]
fn annotated_class_literals_are_rejected_like_javac() {
    compare_diagnostics(
        "annotated-class-literals",
        &[(
            "Literals.java",
            r#"import java.lang.annotation.*;
            @Target(ElementType.TYPE_USE) @interface A {}
            @interface B { int value(); }
            class Literals {
                Object a = @A int.class;
                Object b = String @A [] @B(0) [].class;
                Object c = @A java.util.List.class;
                Object d = int[].class;
            }"#,
        )],
        &[],
    );
}

#[test]
fn malformed_annotated_method_references_are_rejected_like_javac() {
    compare_diagnostics(
        "malformed-annotated-references",
        &[(
            "R.java",
            r#"import java.lang.annotation.*;
            @Target(ElementType.TYPE_USE) @interface A {}
            class R {
                void f(Object o) { }
                void m(int x) {
                    int y = @A x;
                    f(@A 1);
                    f(@A this);
                }
            }"#,
        )],
        &[],
    );
    compare_diagnostics(
        "raw-constructor-reference-type-arguments",
        &[(
            "S.java",
            r#"import java.lang.annotation.*;
            import java.util.*;
            import java.util.function.*;
            @Target(ElementType.TYPE_USE) @interface A {}
            class S {
                static class Box<T> { <U> Box(U u) { } }
                void m() {
                    Supplier<List<String>> s = ArrayList::<String>new;
                    Function<String, Box<Integer>> b = @A Box::<String>new;
                    Function<String, Box<Integer>> c = Box<Integer>::<String>new;
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn annotated_qualifiers_at_statement_start_are_validated() {
    compare_diagnostics(
        "annotated_qualifiers",
        &[(
            "M.java",
            r#"import java.lang.annotation.*;
class M {
    @interface A {}
    @Target(ElementType.TYPE_USE) @interface TA {}
    static class N { static int f; static void g() {} }
    static public void main(String... args) {
        java.util.@A Arrays.stream(args);
        java.util.@TA Arrays.asList().size();
        M.@TA N.g();
        M.@A N.g();
        java.util.@TA List<String> l = null;
        java.util.@TA List m = null;
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn array_dimension_annotations_match_javac() {
    compare_diagnostics(
        "incomplete-annotated-array",
        &[(
            "X.java",
            r#"@interface A {}
class X {
    String @A [] @A missing;
    int x @A;
    int f(int @A i) { return i; }
    void locals() {
        int @A plain;
        final int @A modified;
        int x @A;
    }
}"#,
        )],
        &[],
    );
    compare_diagnostics(
        "annotated-array-index",
        &[(
            "X.java",
            r#"@interface A {}
class X {
    int[] a;
    int field = a @A [1];
    int read(X other) { return other.a @A [0]; }
    void write() { a @A [1] = 2; }
}"#,
        )],
        &[],
    );
    let output = compare_program(
        "annotated-array-suffix",
        r#"package demo; public class Main {
    int[][] data = {{7}};
    int[] get() { return data[0]; }
    int sum() {
        int ignored = (data) @Missing(ret=() -> new Object(){}) [0][0];
        int target = (data) @java.lang.annotation.Target({java.lang.annotation.ElementType.TYPE, java.lang.annotation.ElementType.TYPE}) [0][0];
        return ignored + target + (data) @Missing [0][0] + get() @Missing [0]
            + data[0] @Missing [0] + (this).data @Missing [0][0];
    }
    public static void main(String[] args) { System.out.println(new Main().sum()); }
}"#,
    );
    assert_eq!(output, b"42\n");
}

#[test]
fn code_annotation_constants_report_the_classfile_limit() {
    let values = |start| {
        (start..start + 33_000)
            .map(|i: u32| i.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let source = format!(
        "import java.lang.annotation.*;
         @Target(ElementType.TYPE_USE) @interface A {{ int[] value(); }}
         class Huge {{
             String f(Object x) {{ return (@A({{{}}}) String)x; }}
             String g(Object x) {{ return (@A({{{}}}) String)x; }}
         }}",
        values(0),
        values(33_000)
    );
    compare_diagnostics("code-annotation-pool-limit", &[("Huge.java", &source)], &[]);
}

#[test]
fn qualified_type_annotations_use_only_enclosing_instances() {
    compare_diagnostics(
        "qualified-type-annotation",
        &[(
            "Q.java",
            r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface U {}
@Target({ElementType.TYPE_USE, ElementType.FIELD, ElementType.PARAMETER}) @interface M {}
class Q {
    static class Node<T> { class Leaf { class Deep$X {} } }
    @U Node<String>.Leaf.Deep$X dollar;
    @U Q. @U Node<String> problem;
    Q. @U Node<String>. @U Leaf valid;
    @M java.lang.String field;
    void m(@M Q this, java. @U lang.String invalid) {}
    Object missing() { return new @U java.lang.Object(); }
    Object list = new java.util.ArrayList<@U Q.Node<String>>();
}
record R(@U Q.Node<String> component) {}
"#,
        )],
        &[],
    );
}

#[test]
fn repeated_array_annotations_follow_the_array_type_tree() {
    compare_diagnostics(
        "repeated-array-type-order",
        &[(
            "Arrays.java",
            r#"import java.lang.annotation.*;
import java.util.List;
@Target(ElementType.TYPE_USE) @interface A {}
class Arrays {
    List<@A @A String> field @A @A [], sibling @A @A [];
    List<@A String> method(String @A @A [] p) @A @A [] { return null; }
}"#,
        )],
        &[],
    );
}

#[test]
fn repeated_annotations_in_bodies_preserve_attribution_and_unchecked_warnings() {
    let sources = [(
        "Uses.java",
        r#"import java.lang.annotation.*;
import java.util.List;
@Target(ElementType.TYPE_USE) @interface A {}
class Uses {
    Object field = new @A @A String();
    void f(Object o) {
        @A @A String local;
        Object array = (List<@A @A String> @A @A []) o;
        String bad = 1;
    }
}"#,
    )];
    for options in [&[][..], &["-Xlint:unchecked"], &["-Xmaxerrs", "3"]] {
        compare_diagnostics("repeated-body-annotations", &sources, options);
    }
}

#[test]
fn invalid_container_targets_do_not_stop_method_attribution() {
    compare_diagnostics(
        "invalid-container-target",
        &[(
            "Test.java",
            r#"import java.lang.annotation.*;
@Target({ElementType.TYPE_USE, ElementType.TYPE_PARAMETER}) @Repeatable(As.class) @interface A {}
@Target(ElementType.TYPE_PARAMETER) @interface As { A[] value(); }
@Target(ElementType.TYPE_USE) @Repeatable(Bs.class) @interface B {}
@Target(ElementType.TYPE_USE) @interface Bs { B[] value(); }
class Test<@A @A T> {
    void f(Object o) {
        Object s = (@A @A String) o;
        s = new @B @B @Bs Object();
        String bad = 1;
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn invalid_scoping_annotations_identify_the_qualified_type() {
    compare_diagnostics(
        "type-annotation-qualified-scoping",
        &[(
            "Host.java",
            r#"
import java.lang.annotation.*;
import java.util.*;
@Target(ElementType.TYPE_USE) @interface A {}
@Target({ElementType.FIELD, ElementType.TYPE_USE}) @interface Both {}
@Target(ElementType.FIELD) @interface Decl {}
class Host<T> {
    static class Owner<X> { class Inner<Y> {} }
    @Both @Decl @A java.util.Map.Entry<String, T>[] entries;
    Map<String, @A @Decl Host.Owner<String>.Inner<T>> inner;
    java.@A lang.@A missing.X unknown;
    @A Map.Entry<String, Integer>.Missing unresolved;
}"#,
        )],
        &[],
    );
}

#[test]
fn annotated_scoping_diagnostics_explain_method_type_variables() {
    compare_diagnostics(
        "type-annotation-scoping-variable",
        &[(
            "Example.java",
            r#"
import java.lang.annotation.*;
class Example {
    @Target(ElementType.TYPE_USE) @interface A {}
    static class Outer { static class Inner<T> {} }
    <T> @A Outer.Inner<T> value() { return null; }
}"#,
        )],
        &["--diags=formatterOptions=where"],
    );
}

#[test]
fn messages_print_type_annotations_of_locals_and_parameters() {
    let annotation = r#"package p;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) public @interface NN { int v() default 0; }
"#;
    let source = r#"import java.util.List;
import p.NN;
public class X {
    void m(List<@NN ? extends X> a, List<@NN(v=3) X> b, @NN String s, java.util.@NN Map<String, @NN Integer> mm) {
        a.add(a.get(0));
        int i = b;
        int j = s;
        int k = mm;
        List<@NN ? super @NN X> c = null;
        int q = c;
        @NN String[] d = null;
        int r = d[0];
    }
}
"#;
    compare_diagnostics(
        "type-annotations-in-messages",
        &[("p/NN.java", annotation), ("X.java", source)],
        &[],
    );
}

#[test]
fn messages_print_type_annotations_of_source_fields_and_unresolved_annotations() {
    let annotation = r#"package p;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) public @interface NN { int v() default 0; }
"#;
    let source = r#"import java.util.*;
import p.NN;
public class X {
    static List<@NN String> f;
    static @NN String g;
    List<@NN ? extends X> w;
    Map<@NN(v=2) String, List<@Missing Integer>> m;
    void m(List<@Missing String> u, @Missing Set<String> s) {
        int a = f;
        int b = g;
        int c = w;
        int d = m;
        int e = u;
        int h = s;
        int i = X.f;
    }
}
"#;
    compare_diagnostics(
        "type-annotations-of-fields",
        &[("p/NN.java", annotation), ("X.java", source)],
        &[],
    );
}

#[test]
fn messages_print_type_annotations_of_arrays_and_source_methods() {
    let annotation = r#"package p;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) public @interface NN { int v() default 0; }
"#;
    let library = r#"package p;
import java.util.*;
public class Lib<T> {
    public static String @NN [] arr;
    public static @NN String [] @NN(v=1) [] arr2;
    public Lib(@NN String s, List<@NN Integer> l) {}
    public static Map<@NN String, @NN(v=2) List<@NN Integer>> m() { return null; }
    public static void take(List<@NN String> a, String @NN [] b) {}
    public static void plain(@NN String s, int @NN [] a) {}
    public static int @NN [] iret() { return null; }
    public List<@NN T> list() { return null; }
    public static void vararg(String @NN ... xs) {}
}
"#;
    let source = r#"import java.util.*;
import p.*;
public class X {
    String @NN [] a2;
    @NN String @NN(v=1) [] a3;
    void m(String @NN [] s, int @NN [][] t, List<String @NN []> u, Lib<String> l) {
        int a = Lib.arr;
        int b = Lib.arr2;
        int c = Lib.m();
        int d = a2;
        int e = a3;
        int f = s;
        int g = t;
        int h = u;
        Lib.take(1, 2);
        Lib.plain(1, 2);
        int i = Lib.iret();
        int j = l.list();
        Lib.vararg(1);
        new Lib<String>(1, 2);
        String @NN [] loc = null;
        int k = loc;
        int n = a3[0];
    }
}
"#;
    compare_diagnostics(
        "type-annotations-of-arrays-and-methods",
        &[("p/NN.java", annotation), ("p/Lib.java", library), ("X.java", source)],
        &[],
    );
}

#[test]
fn method_invocation_type_arguments_follow_erased_reads() {
    let source = r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface B {}
class Main {
    static <X> X id(X x) { return x; }
    <X> X inst(X x) { return x; }
    static Main receiver() { return null; }

    Object raw() { return Main.<@A String>id("s"); }
    String cast() { return receiver().<@A String>inst("s"); }
    String nested() { return Main.<@A String>id(Main.<@A String>id("s")); }
    Object mixed() { return Main.<@A @B Main>id(receiver()).<@A String>inst("s"); }
}"#;
    check_main_annotations("invocation-type-arguments", source, 7);
}

#[test]
fn copied_finally_uses_the_last_instruction_and_catch_sites() {
    let source = r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class Main {
    static void sink(Object x) {}
    static void method(boolean early) {
        try {
            if (early) return;
            sink(new @A Object());
        } finally {
            try { sink(new @A Object()); }
            catch (@A RuntimeException ex) {}
        }
    }
}"#;
    check_main_annotations("finally-annotation-sites", source, 3);
}

#[test]
fn finally_locals_combine_ranges_and_retain_declaration_order() {
    let source = r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class Main {
    static void sink(Object x) {}
    { @A String s = ""; sink(s); sink(new @A Object()); }
    Main() { @A String s = ""; sink(s); sink(new @A Object()); }

    static void method() {
        try {
            sink(new @A Object());
        } catch (@A RuntimeException e) {
            sink(e);
        } finally {
            @A String s = "", t = "";
            @A String @A [] array = null;
            sink(s); sink(t); sink(array);
        }
    }
}"#;
    check_main_annotations("finally-local-ranges", source, 10);
}

#[test]
fn catch_targets_match_the_compressed_exception_table() {
    let source = r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class Main {
    static void work() {}
    static void split(boolean early) {
        try {
            if (early) return;
            work();
        } catch (@A RuntimeException | @A Error ex) {
            work();
        } finally {
            work();
        }
    }
    static void compressed(boolean early) {
        try {
            try { if (early) return; work(); }
            finally { work(); }
            work();
        } catch (@A RuntimeException ex) { work(); }
    }
    static void nested() {
        try {
            try { work(); } catch (RuntimeException inner) { work(); }
        } catch (@A RuntimeException outer) { work(); }
    }
}"#;
    check_main_annotations("catch-table-annotations", source, 4);
}

#[test]
fn annotated_catch_does_not_leave_an_empty_handler_after_return() {
    let source = r#"package demo;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
public class Main {
    static int calls;
    static void work() { calls++; }
    static void call(boolean early) {
        try {
            work();
            if (early) return;
        } catch (@A RuntimeException ex) { work(); }
        finally { work(); }
    }
    public static void main(String[] args) {
        call(true);
        call(false);
        System.out.println(calls);
    }
}"#;
    assert_eq!(compare_program("annotated-catch-empty-range", source), b"4\n");
}

#[test]
fn annotated_catch_with_no_protected_instructions_has_no_target() {
    // javac 21 and 25 assert in fillExceptionParameterPositions on this source.
    let ws = Workspace::new("empty-annotated-handler");
    let file = ws.0.join("Main.java");
    let source = r#"package demo;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
public class Main {
    public static void main(String[] args) {
        try { return; }
        catch (@A Error ex) { throw ex; }
        finally { System.out.println("done"); }
    }
}"#;
    std::fs::write(&file, source).unwrap();
    success(ravac().arg("-d").arg(&ws.0).arg(&file));
    assert_eq!(common::execute(&ws.0).stdout, b"done\n");
}

#[test]
fn modifier_type_annotations_follow_implicit_enclosing_instances() {
    let source = r#"package demo;
import java.lang.annotation.*;
import java.lang.reflect.*;
@Target({ElementType.TYPE_USE, ElementType.FIELD})
@Retention(RetentionPolicy.RUNTIME) @interface A {}
class Main {
    class Inner { class Next {} static class Nested {} }
    class Scope extends Inner {
        @A Next leaf;
        @A Inner[][] array;
        @A Main.Inner outer;
        @A Inner.Next middle;
        @A Nested nested;
        @A Inner get(@A Inner arg) { return arg; }
    }
    static void print(AnnotatedType t) {
        while (t != null) {
            System.out.print(t.isAnnotationPresent(A.class) ? '1' : '0');
            t = t instanceof AnnotatedArrayType a
                ? a.getAnnotatedGenericComponentType() : t.getAnnotatedOwnerType();
        }
        System.out.println();
    }
    public static void main(String[] args) throws Exception {
        for (String name : new String[]{"leaf", "array", "outer", "middle", "nested"}) {
            Field f = Scope.class.getDeclaredField(name);
            if (!f.isAnnotationPresent(A.class)) throw new AssertionError(name);
            print(f.getAnnotatedType());
        }
        Method m = Scope.class.getDeclaredMethod("get", Inner.class);
        print(m.getAnnotatedReturnType());
        print(m.getAnnotatedParameterTypes()[0]);
    }
}"#;
    assert_eq!(
        compare_program("implicit-inner-type-annotations", source),
        b"100\n0010\n01\n010\n100\n10\n10\n"
    );
}
