//! Annotations: values, retention, targets and repeatable containers.
use crate::common::{Workspace, compare_program, execute, jdk, success};
use std::{env, fs, process::Command};

#[test]
fn annotation_values_and_retention_survive_separate_compilation() {
    let workspace = Workspace::new("annotations");
    let lib = workspace.0.join("lib");
    fs::create_dir(&lib).unwrap();
    let mut declarations = vec![];
    for (name, retention, member) in [
        ("Mark", "RUNTIME", "String[] value(); Class<?> type();"),
        ("Hidden", "CLASS", ""),
        ("SourceOnly", "SOURCE", "String value();"),
    ] {
        let file = workspace.0.join(format!("{name}.java"));
        fs::write(&file, format!("package api; import java.lang.annotation.*; @Retention(RetentionPolicy.{retention}) public @interface {name} {{ {member} }}")).unwrap();
        declarations.push(file);
    }
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&lib)
            .args(&declarations),
    );
    let main = workspace.0.join("Annotated.java");
    fs::write(
        &main,
        r#"package app;
        import api.Mark; import api.Hidden; import api.SourceOnly;
        @Mark(value = {"a", "b"}, type = String.class) @Hidden @SourceOnly("only-in-source")
        public class Annotated { @Mark(value="single", type=String.class) public int field; }
    "#,
    )
    .unwrap();
    let out = workspace.0.join("out");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-cp")
            .arg(&lib)
            .arg("-d")
            .arg(&out)
            .arg(&main),
    );
    let cp = env::join_paths([&out, &lib]).unwrap();
    let client = workspace.0.join("Client.java");
    fs::write(&client, r#"import app.Annotated; import api.Mark;
        class Client { public static void main(String[] args) throws Exception {
            Mark mark = Annotated.class.getAnnotation(Mark.class);
            System.out.println(String.join("/", mark.value()) + ":" + mark.type().getName());
            System.out.println(Annotated.class.getField("field").getAnnotation(Mark.class).value()[0]);
        } }"#).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-cp"])
            .arg(&cp)
            .arg("-d")
            .arg(&out)
            .arg(&client),
    );
    assert_eq!(
        success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&cp)
                .arg("Client")
        )
        .stdout,
        b"a/b:java.lang.String\nsingle\n"
    );
    let bytes = fs::read(out.join("app/Annotated.class")).unwrap();
    let contents = String::from_utf8_lossy(&bytes);
    assert!(contents.contains("RuntimeInvisibleAnnotations") && contents.contains("Lapi/Hidden;"));
    assert!(!contents.contains("only-in-source"));
}

#[test]
fn annotation_arguments_are_checked_against_source_and_binary_declarations() {
    let w = Workspace::new("annotation-arguments");
    let tag = w.0.join("Tag.java");
    let client = w.0.join("Client.java");
    fs::write(
        &tag,
        r#"package api;
        public @interface Tag {
            Object TOKEN = new Object();
            int x();
            int y() default 1;
        }"#,
    )
    .unwrap();
    let library = w.0.join("lib");
    fs::create_dir(&library).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&library)
            .arg(&tag),
    );
    for binary in [false, true] {
        for (valid, declaration) in [
            (true, "@Tag(x=2) class Client {}"),
            (true, "@interface Nested { Tag[] value(); int equals(); }"),
            (false, "@Tag(x=2, x=3, z=4) class Client {}"),
            (false, "class Client { void f() { @Tag int unused; } }"),
            (false, "@Tag(x=1) final @Tag(x=2) class Client {}"),
            (
                false,
                "@interface Nested { Tag tag() default @Tag(y=1, y=2); } class Client {}",
            ),
            (false, "@Tag(1, 2) class Client {}"),
            (false, "@interface Nested { Object clone(); }"),
            (
                false,
                "@interface Nested { int f(Nested this, int x) throws java.lang.Exception; }",
            ),
        ] {
            fs::write(&client, format!("import api.Tag;\n{declaration}")).unwrap();
            let mut results = Vec::new();
            for (tool, mut compiler) in [
                ("jdk", jdk("javac")),
                ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
            ] {
                let out = w.0.join(tool);
                fs::create_dir_all(&out).unwrap();
                compiler
                    .args(["--release", "21", "-XDrawDiagnostics", "-d"])
                    .arg(out);
                if binary {
                    compiler.arg("-cp").arg(&library);
                } else {
                    compiler.arg(&tag);
                }
                let result = compiler.arg(&client).output().unwrap();
                results.push((
                    result.status.success(),
                    String::from_utf8(result.stderr).unwrap(),
                ));
            }
            assert_eq!(results[0].0, valid, "{declaration}");
            assert_eq!(results[0], results[1], "binary={binary}: {declaration}");
        }
    }
}

#[test]
fn repeated_annotations_with_default_targets_survive_on_type_parameters() {
    let output = compare_program(
        "repeatable-type-parameters",
        r#"package demo;
        import java.lang.annotation.*;
        @Retention(RetentionPolicy.RUNTIME) @Repeatable(Tags.class)
        @interface Tag { int value(); }
        @Retention(RetentionPolicy.RUNTIME) @interface Tags { Tag[] value(); }
        class Main<@Tag(1) @Tag(2) T> {
            static <@Tag(3) U> void test() {}
            public static void main(String[] args) throws Exception {
                Tag[] tags = Main.class.getTypeParameters()[0].getAnnotationsByType(Tag.class);
                System.out.println(tags[0].value() + tags[1].value());
                System.out.println(Main.class.getDeclaredMethod("test").getTypeParameters()[0].getAnnotation(Tag.class).value());
            }
        }"#,
    );
    assert_eq!(output, b"3\n3\n");
}

#[test]
fn repeatable_containers_from_classpath_match_javac() {
    let w = Workspace::new("repeatable-container-metadata");
    let tag = w.0.join("Tag.java");
    let container = w.0.join("Tags.java");
    let library = w.0.join("lib");
    fs::create_dir(&library).unwrap();
    let imports =
        "import java.lang.annotation.*; import static java.lang.annotation.ElementType.*;";
    for (valid, metadata, elements) in [
        (
            true,
            "@Inherited @Documented @Retention(RetentionPolicy.RUNTIME) @Target(TYPE)",
            "Tag[] value();",
        ),
        (
            false,
            "@Documented @Retention(RetentionPolicy.RUNTIME) @Target(TYPE)",
            "Tag[] value();",
        ),
        (
            false,
            "@Inherited @Retention(RetentionPolicy.RUNTIME) @Target(TYPE)",
            "Tag[] value();",
        ),
        (
            false,
            "@Inherited @Documented @Target(TYPE)",
            "Tag[] value();",
        ),
        (
            false,
            "@Inherited @Documented @Retention(RetentionPolicy.RUNTIME) @Target(FIELD)",
            "Tag[] value();",
        ),
        (false, "", "int[] value();"),
    ] {
        fs::write(&tag, "@interface Tag {}").unwrap();
        fs::write(
            &container,
            format!("{imports}\n{metadata} @interface Tags {{ {elements} }}"),
        )
        .unwrap();
        success(
            jdk("javac")
                .args(["--release", "21", "-d"])
                .arg(&library)
                .arg(&tag)
                .arg(&container),
        );
        fs::write(&tag, format!("{imports}\n@Documented @Inherited @Retention(RetentionPolicy.RUNTIME) @Target(TYPE_USE)\n@Repeatable(Tags.class) @interface Tag {{}}")).unwrap();
        let mut results = Vec::new();
        for (name, mut compiler) in [
            ("jdk", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(name);
            fs::create_dir_all(&out).unwrap();
            let result = compiler
                .args(["--release", "21", "-XDrawDiagnostics", "-cp"])
                .arg(&library)
                .arg("-d")
                .arg(out)
                .arg(&tag)
                .output()
                .unwrap();
            results.push((
                result.status.success(),
                String::from_utf8(result.stderr).unwrap(),
            ));
        }
        assert_eq!(results[0].0, valid);
        assert_eq!(results[0], results[1], "{metadata} {elements}");
    }
}

#[test]
fn repeatable_annotations_round_trip_across_source_and_classpath() {
    let w = Workspace::new("repeatable-annotations");
    let tags = w.0.join("Tag.java");
    fs::write(
        &tags,
        r#"package demo;
        import java.lang.annotation.*;
        @Target({ElementType.TYPE, ElementType.TYPE_USE}) @Retention(RetentionPolicy.RUNTIME)
        @Repeatable(Tags.class) @interface Tag { String value(); }
        @Target({ElementType.TYPE, ElementType.TYPE_USE}) @Retention(RetentionPolicy.RUNTIME)
        @interface Tags { Tag[] value(); }"#,
    )
    .unwrap();
    let main = w.0.join("Main.java");
    fs::write(&main, r#"package demo;
        import java.util.*;
        import java.lang.reflect.*;
        @Tag("first") @Tag("second") class Main {
            Map<@Tag("key") String, @Tag("a") @Tag("b") String> map;
            public static void main(String[] args) throws Exception {
                for (Tag t : Main.class.getAnnotationsByType(Tag.class)) System.out.println(t.value());
                AnnotatedParameterizedType map = (AnnotatedParameterizedType) Main.class.getDeclaredField("map").getAnnotatedType();
                for (AnnotatedType type : map.getAnnotatedActualTypeArguments()) {
                    for (Tag t : type.getAnnotationsByType(Tag.class)) System.out.println(t.value());
                }
            }
        }"#).unwrap();
    let expected = b"first\nsecond\nkey\na\nb\n";
    for (mode, label) in [(0, "javac"), (1, "source"), (2, "classpath")] {
        let out = w.0.join(label);
        if mode == 2 {
            success(jdk("javac").arg("-d").arg(&out).arg(&tags));
        }
        let mut compiler = if mode == 0 {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        if mode == 2 {
            compiler.arg("-cp").arg(&out);
        } else {
            compiler.arg(&tags);
        }
        success(compiler.arg("-d").arg(&out).arg(&main));
        assert_eq!(execute(&out).stdout, expected);
    }
}

#[test]
fn javac_client_reads_numeric_constants_and_runtime_annotations() {
    let w = Workspace::new("numeric-constants");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|l| l.trim().strip_prefix("java.home = "))
        .unwrap();
    fs::write(
        w.0.join("Numbers.java"),
        r#"
        import java.lang.annotation.*;
        @Retention(RetentionPolicy.RUNTIME)
        @interface Tag { float value(); double nan() default -Double.NaN; }
        @Tag(Float.MIN_VALUE)
        class Numbers {
            class Inner { static final int KEY = (int) 3.5; }
            static { System.out.println("initialized"); }
            static final double ZERO = -0.0;
            static final float HUGE = 9223372036854775807L + 0f;
            static final char LETTER = (char)(65.75 + 1);
            static final String TEXT = "" + LETTER + Float.MIN_VALUE + ":" + Double.MIN_VALUE;
            static final short NARROW = (short)Double.POSITIVE_INFINITY;
        }"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Client.java"),
        r#"
        class Client {
            public static void main(String[] args) {
                switch (3) { case Numbers.Inner.KEY: System.out.println(Numbers.TEXT); }
                System.out.println(1.0 / Numbers.ZERO);
                System.out.println(Numbers.HUGE == 0x1p63f);
                System.out.println(Numbers.NARROW);
                Tag t = Numbers.class.getAnnotation(Tag.class);
                System.out.println(Float.floatToIntBits(t.value()));
                System.out.println(Long.toHexString(Double.doubleToRawLongBits(t.nan())));
            }
        }"#,
    )
    .unwrap();
    for (name, mut cc) in [
        ("javac", jdk("javac")),
        ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        success(
            cc.current_dir(&w.0)
                .env("JAVA_HOME", home)
                .args(["--release", "15", "-d"])
                .arg(&out)
                .arg("Numbers.java"),
        );
        success(
            jdk("javac")
                .current_dir(&w.0)
                .args(["--release", "15", "-sourcepath"])
                .arg(&out)
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg("Client.java"),
        );
        let output = success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&out)
                .arg("Client"),
        );
        assert_eq!(
            output.stdout,
            b"B1.4E-45:4.9E-324\n-Infinity\ntrue\n-1\n1\n7ff8000000000000\n"
        );
    }
}

#[test]
fn generic_methods_preserve_annotation_targets_for_java_clients() {
    let w = Workspace::new("generic-annotation-targets");
    let ann = w.0.join("Mark.java");
    let library = w.0.join("Library.java");
    let main = w.0.join("Main.java");
    fs::write(
        &ann,
        r#"package demo; import java.lang.annotation.*;
        @Retention(RetentionPolicy.RUNTIME) @Target({ElementType.TYPE_USE,ElementType.PARAMETER})
        public @interface Mark {}"#,
    )
    .unwrap();
    fs::write(
        &library,
        r#"package demo; public class Library {
        public static <T> java.util.function.Supplier<T> supply(T value) { return () -> value; }
        public static <T> @Mark T first(@Mark T value, @Mark Object... rest) { return value; }
    }"#,
    )
    .unwrap();
    fs::write(&main, r#"package demo; import java.lang.reflect.*;
        public class Main { public static void main(String[] args) throws Exception {
            String value = Library.supply(Library.first("abc", 5)).get();
            Method m = Library.class.getDeclaredMethod("first", Object.class, Object[].class);
            System.out.println(value + m.getTypeParameters()[0].getName());
            System.out.println(m.getAnnotatedReturnType().isAnnotationPresent(Mark.class));
            System.out.println(m.getParameters()[0].isAnnotationPresent(Mark.class));
            System.out.println(m.getAnnotatedParameterTypes()[0].isAnnotationPresent(Mark.class));
            AnnotatedArrayType a = (AnnotatedArrayType) m.getAnnotatedParameterTypes()[1];
            System.out.println(a.isAnnotationPresent(Mark.class));
            System.out.println(a.getAnnotatedGenericComponentType().isAnnotationPresent(Mark.class));
        }}
    "#).unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(jdk("javac").arg("-d").arg(&out).arg(&ann));
        success(cmd.arg("-cp").arg(&out).arg("-d").arg(&out).arg(&library));
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        assert_eq!(
            execute(&out).stdout,
            b"abcT\ntrue\ntrue\ntrue\nfalse\ntrue\n"
        );
    }
}

#[test]
fn annotated_record_components_propagate_to_their_applicable_targets() {
    let w = Workspace::new("component-annotations");
    let tags = w.0.join("Tags.java");
    let rec = w.0.join("Row.java");
    let main = w.0.join("Main.java");
    fs::write(&tags, r#"package demo; import java.lang.annotation.*;
        class Tags {
            @Target({ElementType.FIELD, ElementType.METHOD, ElementType.PARAMETER, ElementType.RECORD_COMPONENT, ElementType.TYPE_USE})
            @Retention(RetentionPolicy.RUNTIME) @interface All {}
            @Target(ElementType.FIELD) @Retention(RetentionPolicy.RUNTIME) @interface FieldOnly {}
        }"#).unwrap();
    fs::write(
        &rec,
        r#"package demo; public record Row(@Tags.All @Tags.FieldOnly String key, @Tags.All int n) {
        public Row { n = n + 1; }
        public int n() { return n; }
    }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        class Main { public static void main(String[] args) throws Exception {
            var component = Row.class.getRecordComponents()[0];
            var field = Row.class.getDeclaredField("key");
            var argument = Row.class.getConstructor(String.class,int.class).getParameters()[0];
            System.out.println(component.isAnnotationPresent(Tags.All.class));
            System.out.println(component.getAnnotatedType().isAnnotationPresent(Tags.All.class));
            System.out.println(field.isAnnotationPresent(Tags.FieldOnly.class));
            System.out.println(argument.isAnnotationPresent(Tags.All.class));
            System.out.println(argument.isAnnotationPresent(Tags.FieldOnly.class));
            System.out.println(component.getAccessor().isAnnotationPresent(Tags.All.class));
            System.out.println(Row.class.getMethod("n").isAnnotationPresent(Tags.All.class));
        }}"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(jdk("javac").arg("-d").arg(&out).arg(&tags));
        success(cmd.arg("-cp").arg(&out).arg("-d").arg(&out).arg(&rec));
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        assert_eq!(
            execute(&out).stdout,
            b"true\ntrue\ntrue\ntrue\nfalse\ntrue\nfalse\n"
        );
    }
}

#[test]
fn source_annotation_defaults_match_javac_through_reflection() {
    let w = Workspace::new("source-annotation-defaults");
    let tag = w.0.join("Tag.java");
    let annotated = w.0.join("Annotated.java");
    let client = w.0.join("Client.java");
    fs::write(
        &tag,
        r#"package api;
        import java.lang.annotation.*;
        import static java.lang.annotation.ElementType.FIELD;
        import static java.lang.annotation.RetentionPolicy.RUNTIME;
        @Retention(RUNTIME) @Target(FIELD)
        public @interface Tag {
            enum Mode { FIRST, SECOND }
            @Retention(RetentionPolicy.SOURCE) @interface Meta { String value(); }
            String value();
            int max() default Integer.MAX_VALUE;
            long[] limits() default {1024 * 1024 * 1024, -4L, Integer.MAX_VALUE};
            String label() default "value " + (2 + 3);
            Mode mode() default Mode.SECOND;
            Meta meta() default @Meta("nested");
            Class<? extends Number>[] types() default { Integer.class };
        }"#,
    )
    .unwrap();
    fs::write(
        &annotated,
        r#"package api;
        public class Annotated {
            private static final String LABEL = "field";
            @Tag(LABEL) public int value;
        }"#,
    )
    .unwrap();
    fs::write(
        &client,
        r#"import api.*;
        class Client { public static void main(String[] args) throws Exception {
            Tag t = Annotated.class.getField("value").getAnnotation(Tag.class);
            System.out.println(t.value() + " " + t.mode() + " " + t.meta().value() + " " + t.max());
            if (!java.util.Arrays.equals(t.limits(), new long[]{1073741824L, -4L, 2147483647L}) ||
                !t.label().equals("value 5")) throw new AssertionError();
            System.out.println(t.types()[0].getName());
            System.out.println(Tag.class.getMethod("types").getGenericReturnType().getTypeName());
        } }"#,
    )
    .unwrap();
    let mut outputs = vec![];
    for javac in [true, false] {
        let out = w.0.join(if javac { "javac" } else { "ravac" });
        fs::create_dir(&out).unwrap();
        let mut compiler = if javac {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        success(compiler.arg("-d").arg(&out).arg(&annotated).arg(&tag));
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&client),
        );
        outputs.push(
            success(
                jdk("java")
                    .args(["-Xverify:all", "-cp"])
                    .arg(&out)
                    .arg("Client"),
            )
            .stdout,
        );
        if !javac {
            fs::write(
                &annotated,
                "package api; class Annotated { @Tag int value; }",
            )
            .unwrap();
            let err = Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&annotated)
                .output()
                .unwrap();
            assert!(!err.status.success());
            assert!(String::from_utf8_lossy(&err.stderr).contains("missing a default value for the element 'value'"));
        }
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn annotations_on_nested_types_match_javac_reflection() {
    let w = Workspace::new("nested-type-annotations");
    let external = w.0.join("Outer.java");
    fs::write(&external, "class Outer { class Inner {} }").unwrap();
    let tag = w.0.join("Tag.java");
    let model = w.0.join("Model.java");
    let probe = w.0.join("Probe.java");
    fs::write(
        &tag,
        r#"import java.lang.annotation.*;
        @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE)
        public @interface Tag { int value(); }"#,
    )
    .unwrap();
    fs::write(
        &model,
        r#"import java.util.*;
        abstract class Model<@Tag(1) T extends @Tag(2) Runnable>
            extends @Tag(3) Object implements Comparable<@Tag(4) String> {
            byte @Tag(5) [] @Tag(6) [] bytes;
            java.util.Map.@Tag(17) Entry<String, Integer> entry;
            java.util.Map.@Tag(17) Entry<String, Integer> entries @Tag(18) [];
            Outer.@Tag(19) Inner child;
            java.lang.@Tag(20) String text;
            List<@Tag(7) ? extends @Tag(8) String @Tag(9) []> field;
            abstract <@Tag(10) U extends @Tag(11) Object>
                List<@Tag(12) U> get(List<@Tag(13) String> a, String @Tag(14) [] b @Tag(15) [])
                throws @Tag(16) Exception;
        }"#,
    )
    .unwrap();
    fs::write(
        &probe,
        r#"import java.lang.reflect.*;
        class Probe {
            static void print(AnnotatedType t) {
                Tag tag = t.getAnnotation(Tag.class);
                if (tag != null) System.out.print(tag.value() + " ");
                if (t instanceof AnnotatedParameterizedType p)
                    for (var a : p.getAnnotatedActualTypeArguments()) print(a);
                if (t instanceof AnnotatedArrayType a) print(a.getAnnotatedGenericComponentType());
                if (t instanceof AnnotatedWildcardType w)
                    for (var a : w.getAnnotatedUpperBounds()) print(a);
            }
            public static void main(String[] args) throws Exception {
                var c = Model.class;
                var t = c.getTypeParameters()[0];
                System.out.print(t.getAnnotation(Tag.class).value() + " ");
                print(t.getAnnotatedBounds()[0]);
                print(c.getAnnotatedSuperclass());
                print(c.getAnnotatedInterfaces()[0]);
                print(c.getDeclaredField("bytes").getAnnotatedType());
                print(c.getDeclaredField("field").getAnnotatedType());
                var m = c.getDeclaredMethod("get", java.util.List.class, String[][].class);
                var u = m.getTypeParameters()[0];
                System.out.print(u.getAnnotation(Tag.class).value() + " ");
                print(u.getAnnotatedBounds()[0]);
                print(m.getAnnotatedReturnType());
                for (var a : m.getAnnotatedParameterTypes()) print(a);
                print(m.getAnnotatedExceptionTypes()[0]);
                for (String field : new String[]{"entry", "entries", "child", "text"})
                    print(c.getDeclaredField(field).getAnnotatedType());
            }
        }"#,
    )
    .unwrap();
    for (name, mut compiler) in [
        ("javac", jdk("javac")),
        ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        success(jdk("javac").arg("-d").arg(&out).arg(&external));
        success(
            compiler
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&model)
                .arg(&tag),
        );
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&probe),
        );
        let result = success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&out)
                .arg("Probe"),
        );
        assert_eq!(
            result.stdout, b"1 2 3 4 5 6 7 9 8 10 11 12 13 15 14 16 17 18 17 19 20 ",
            "{name}"
        );
    }
}

#[test]
fn local_type_annotations_follow_scope_and_type_paths() {
    let w = Workspace::new("local-type-annotations");
    let source = w.0.join("Main.java");
    fs::write(
        &source,
        r#"package demo;
        import java.lang.annotation.*;
        import java.util.List;
        class Main {
            @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE)
            @interface Visible { String value(); }
            @Target(ElementType.TYPE_USE) @interface Invisible {}
            @Target(ElementType.LOCAL_VARIABLE) @interface Declaration {}
            public static void main(String[] args) {
                @Declaration final @Visible("entry") String[] words = args;
                List<@Invisible String> items = List.of("abc");
                for (@Visible("loop") String s : items) {
                    @Visible("inner") String x = s;
                    System.out.println(x + words.length);
                }
            }
        }"#,
    )
    .unwrap();
    for reference in [true, false] {
        let out = w.0.join(if reference { "javac" } else { "ravac" });
        fs::create_dir(&out).unwrap();
        let mut compiler = if reference {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        success(compiler.arg("-d").arg(&out).arg(&source));
        assert_eq!(execute(&out).stdout, b"abc0\n");
        let metadata = success(
            jdk("javap")
                .args(["-v", "-p", "-cp"])
                .arg(&out)
                .arg("demo.Main"),
        );
        let text = String::from_utf8(metadata.stdout).unwrap();
        let ranges: Vec<_> = text
            .lines()
            .filter(|line| line.contains("LOCAL_VARIABLE, {start_pc="))
            .collect();
        assert_eq!(ranges.len(), 4, "{text}");
        assert!(ranges.iter().any(|line| line.contains("location=[ARRAY]")));
        assert!(
            ranges
                .iter()
                .any(|line| line.contains("location=[TYPE_ARGUMENT(0)]"))
        );
        assert!(
            text.contains("RuntimeInvisibleTypeAnnotations:")
                && text.contains("RuntimeVisibleTypeAnnotations:")
        );
    }
}

#[test]
fn explicit_method_types_preserve_bounds_and_code_annotations() {
    let w = Workspace::new("explicit-method-types");
    let src = w.0.join("Main.java");
    fs::write(
        &src,
        r#"package demo;
        import java.lang.annotation.*;
        import java.util.*;
        import java.util.function.Function;
        class Main {
            @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Tag {}
            static <N extends Number, R> R convert(N n, Function<N, R> f) { return f.apply(n); }
            static <T> T identity(T t) { return t; }
            public static void main(String[] args) {
                List<String> values = Main.<List<@Tag String>>identity(
                    List.of(Main.<@Tag Integer, String>convert(7, v -> v.toString())));
                System.out.println(values.get(0));
            }
        }"#,
    )
    .unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        success(compiler.arg("-d").arg(&w.0).arg(&src));
        assert_eq!(execute(&w.0).stdout, b"7\n");
        let dump = success(
            jdk("javap")
                .args(["-v", "-classpath"])
                .arg(&w.0)
                .arg("demo.Main"),
        );
        let dump = String::from_utf8(dump.stdout).unwrap();
        assert_eq!(dump.matches("METHOD_INVOCATION_TYPE_ARGUMENT").count(), 2);
        assert!(dump.contains("location=[TYPE_ARGUMENT(0)]"));
    }
    for call in [
        "Bad.<String>id(1)",
        "Bad.<Integer, Long>id(1)",
        "Bad.<Integer>id(1L)",
    ] {
        let file = w.0.join("Bad.java");
        fs::write(&file, format!("class Bad {{ static <T extends Number> T id(T t) {{ return t; }} Object f() {{ return {call}; }} }}")).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !compiler
                    .arg("-d")
                    .arg(&w.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{call}"
            );
        }
    }
}

#[test]
fn wildcard_array_creation_preserves_component_type_and_new_annotations() {
    let w = Workspace::new("annotated-array-new");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        import java.lang.annotation.*;
        class Main {
            @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Tag {}
            static int count(int x, Object[] values) { return x + values.length; }
            public static void main(String[] args) {
                Class<?>[] types = new Class<?>[]{String.class};
                System.out.println(types[0].getName());
                System.out.println(count(3, new @Tag String[]{ "x", "y" }));
                System.out.println(count(7, new Class<?> @Tag [2]));
            }
        }"#,
    )
    .unwrap();
    for (dir, mut compiler) in [
        ("reference", jdk("javac")),
        ("ours", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(compiler.arg("-d").arg(&out).arg(&file));
        assert_eq!(execute(&out).stdout, b"java.lang.String\n5\n9\n");
        let dump = success(
            jdk("javap")
                .args(["-v", "-classpath"])
                .arg(&out)
                .arg("demo.Main"),
        );
        let dump = String::from_utf8(dump.stdout).unwrap();
        let offsets: Vec<_> = dump
            .lines()
            .filter_map(|line| line.split_once("NEW, offset=").map(|(_, v)| v))
            .collect();
        assert_eq!(offsets.len(), 2, "{dump}");
        assert!(offsets[0].ends_with("location=[ARRAY]"), "{dump}");
        for offset in offsets {
            let pc = offset.split(',').next().unwrap();
            assert!(dump.contains(&format!("{pc}: iconst_2")), "{dump}");
        }
    }
    let bad = w.0.join("Bad.java");
    for expr in [
        "new java.util.List<String>[2]",
        "new T[1]",
        "new java.util.List<>[2]",
    ] {
        fs::write(
            &bad,
            format!("class Bad<T> {{ Object a() {{ return {expr}; }} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !compiler
                    .arg("-d")
                    .arg(&w.0)
                    .arg(&bad)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{expr}"
            );
        }
    }
}

#[test]
fn new_and_lambda_annotations_keep_type_argument_paths() {
    let w = Workspace::new("new-lambda-annotations");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        import java.lang.annotation.*;
        import java.util.*;
        import java.util.function.Function;
        class Main {
            @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Tag {}
            static Function<Map<String, String>, String> reader(String key) {
                return (Map<String, @Tag String> row) -> row.get(key);
            }
            public static void main(String[] args) {
                Map<String, String> row = new @Tag HashMap<String, @Tag String>();
                row.put("a", "ok");
                System.out.println(reader("a").apply(row));
            }
        }"#,
    )
    .unwrap();
    for (dir, mut compiler) in [
        ("javac", jdk("javac")),
        ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(compiler.arg("-d").arg(&out).arg(&file));
        assert_eq!(execute(&out).stdout, b"ok\n");
        let dump = success(
            jdk("javap")
                .args(["-p", "-v", "-cp"])
                .arg(&out)
                .arg("demo.Main"),
        );
        let dump = String::from_utf8(dump.stdout).unwrap();
        assert_eq!(dump.matches("NEW, offset=0").count(), 2, "{dump}");
        assert!(
            dump.contains("NEW, offset=0, location=[TYPE_ARGUMENT(1)]"),
            "{dump}"
        );
        assert!(
            dump.contains("METHOD_FORMAL_PARAMETER, param_index=0, location=[TYPE_ARGUMENT(1)]"),
            "{dump}"
        );
    }
}

#[test]
fn integral_annotation_constants_use_the_element_type() {
    let source = r#"package demo;
        import java.lang.annotation.*;
        @Retention(RetentionPolicy.RUNTIME)
        @interface Sizes {
            byte[] bytes() default {-128, 127};
            short small() default 32767;
            char letter() default 65;
            float fraction() default 16777217;
            double wide() default 4294967297L;
        }
        @Sizes(small = Main.VALUE, letter = 'Z')
        class Main {
            static final int VALUE = 256;
            public static void main(String[] args) {
                Sizes s = Main.class.getAnnotation(Sizes.class);
                System.out.println(s.bytes()[0] + s.bytes()[1]);
                System.out.println(s.small());
                System.out.println(s.letter());
                System.out.println((long) s.fraction());
                System.out.println((long) s.wide());
            }
        }"#;
    assert_eq!(
        compare_program("annotation-integral-types", source),
        b"-1\n256\nZ\n16777216\n4294967297\n"
    );
    let w = Workspace::new("invalid-annotation-integral");
    let file = w.0.join("Bad.java");
    for element in [
        "byte b() default 128",
        "char c() default -1",
        "short s() default 3L",
        "boolean b() default 1",
    ] {
        fs::write(&file, format!("@interface Bad {{ {element}; }}")).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{element}");
        }
    }
}

#[test]
fn annotation_expressions_resolve_source_and_binary_constants() {
    let w = Workspace::new("annotation-expressions");
    let library = w.0.join("Paths.java");
    let main = w.0.join("Main.java");
    fs::write(
        &library,
        r#"package lib;
        public class Paths {
            public static final String ROOT = "/api";
            protected final String prefix = ROOT + "/v1";
            public static class Codes { public static final int BASE = 6; }
        }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        import static lib.Paths.ROOT;
        import java.lang.annotation.*;
        @Retention(RetentionPolicy.RUNTIME) @interface Route {
            String[] value();
            long version() default 2L * lib.Paths.Codes.BASE;
        }
        @Route({ROOT + Main.SUFFIX, "v" + (lib.Paths.Codes.BASE + 1)})
        class Main extends lib.Paths {
            private final String endpoint = prefix + "/users";
            @Route({prefix, endpoint + "/list"}) void list() {}
            @Route(endpoint) static class Header { final String endpoint = "inner"; }
            class Inner { @Route(endpoint) void list() {} }
            static final String SUFFIX = "/account";
            @Route(SUFFIX + "/" + lib.Paths.Codes.BASE) static class Nested {}
            public static void main(String[] args) throws Exception {
                Route route = Main.class.getAnnotation(Route.class);
                System.out.println(java.util.Arrays.toString(route.value()));
                System.out.println(route.version());
                System.out.println(java.util.Arrays.toString(Main.class.getDeclaredMethod("list")
                    .getAnnotation(Route.class).value()));
                System.out.println(Header.class.getAnnotation(Route.class).value()[0]);
                System.out.println(Inner.class.getDeclaredMethod("list").getAnnotation(Route.class).value()[0]);
                System.out.println(Nested.class.getAnnotation(Route.class).value()[0]);
            }
        }"#,
    )
    .unwrap();
    for (name, binary, reference) in [
        ("javac", false, true),
        ("source", false, false),
        ("binary", true, false),
    ] {
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        let mut compiler = if reference {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        compiler.arg("-d").arg(&out);
        if binary {
            success(jdk("javac").arg("-d").arg(&out).arg(&library));
            compiler.arg("-cp").arg(&out);
        } else {
            compiler.arg(&library);
        }
        success(compiler.arg(&main));
        assert_eq!(
            execute(&out).stdout,
            b"[/api/account, v7]\n12\n[/api/v1, /api/v1/users/list]\n/api/v1/users\n/api/v1/users\n/account/6\n"
        );
    }
    for member in [
        "@Route(prefix) static void test() {}",
        "@Route(Main.prefix) void test() {}",
        "static class Inner { @Route(prefix + \"/\") void test() {} }",
        "final String value = String.valueOf(1); @Route(value) void test() {}",
    ] {
        fs::write(&main, format!(
            "@interface Route {{ String value(); }} class Main {{ final String prefix = \"api\"; {member} }}"
        )).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !compiler
                    .arg("-d")
                    .arg(&w.0)
                    .arg(&main)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{member}"
            );
        }
    }
}

#[test]
fn annotation_cycles_across_sources_match_javac() {
    let w = Workspace::new("annotation-cycles");
    fs::write(
        w.0.join("A.java"),
        "package demo;\r\n@interface A {\r\n\t/*😀*/ B\\u005b] other();\r\n}",
    )
    .unwrap();
    fs::write(
        w.0.join("B.java"),
        "package demo; @interface B { A value(); }",
    )
    .unwrap();
    let compile = |mut cmd: Command| {
        cmd.current_dir(&w.0)
            .args(["-XDrawDiagnostics", "-d", ".", "A.java", "B.java"])
            .output()
            .unwrap()
    };
    let reference = compile(jdk("javac"));
    let ravac = || Command::new(env!("CARGO_BIN_EXE_ravac"));
    let actual = compile(ravac());
    assert!(!reference.status.success());
    assert_eq!(actual.status.code(), reference.status.code());
    assert_eq!(
        String::from_utf8(actual.stderr).unwrap(),
        String::from_utf8(reference.stderr).unwrap()
    );
    assert!(!w.0.join("demo/A.class").exists());
    fs::write(
        w.0.join("B.java"),
        "package demo; @interface B { C one(); C[] many(); } @interface C { String value(); }",
    )
    .unwrap();
    assert!(compile(ravac()).status.success());
    assert!(w.0.join("demo/C.class").is_file());
}

#[test]
fn multidimensional_array_annotations_and_errors_match_javac() {
    let w = Workspace::new("multi-array-annotations");
    let source = r#"import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Leaf {}
        @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Row {}
        class A { Object make() { return new @Leaf String[1] @Row [2][]; } }"#;
    fs::write(w.0.join("A.java"), source).unwrap();
    let mut reference = None;
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        success(compiler.current_dir(&w.0).arg("A.java"));
        let out = success(jdk("javap").current_dir(&w.0).args(["-v", "A.class"]));
        let dump = String::from_utf8(out.stdout).unwrap();
        assert!(
            dump.lines()
                .any(|l| l.contains("multianewarray") && l.contains(",  2"))
        );
        let marks: Vec<_> = dump
            .lines()
            .filter_map(|l| l.split_once("NEW, offset=").map(|(_, s)| s.to_owned()))
            .collect();
        assert_eq!(marks.len(), 2);
        if let Some(expected) = reference.as_ref() {
            assert_eq!(&marks, expected);
        } else {
            reference = Some(marks);
        }
    }
    for code in [
        "class Bad<T> { T[][] x = new T[][]{{}}; }".into(),
        "class Bad { long x; int[][] a = new int[1][x]; }".into(),
        "class Bad { int[] a = new int[1]{}; }".into(),
        format!(
            "class Bad {{ Object f() {{ return new int[1]{}; }} }}",
            "[]".repeat(255)
        ),
        format!(
            "abstract class Bad {{ abstract int[] f(){}; }}",
            "[]".repeat(255)
        ),
    ] {
        fs::write(w.0.join("Bad.java"), &code).unwrap();
        let run = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "Bad.java"])
                .output()
                .unwrap();
            assert!(!out.status.success());
            String::from_utf8(out.stderr).unwrap()
        };
        assert_eq!(
            run(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            run(jdk("javac")),
            "{code}"
        );
    }
}

#[test]
fn annotated_casts_receivers_and_handlers_match_javac_on_the_jvm() {
    let w = Workspace::new("cast-annotations");
    let file = w.0.join("Main.java");
    fs::write(&file, r#"package demo;
import java.lang.annotation.*;
import java.io.*;
import java.util.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
@Target(ElementType.TYPE_USE) @interface B {}
@Target(ElementType.PARAMETER) @interface Param {}
class Host {
    class E extends Exception {}
    void fail() throws @A Host.@A E {}
}
class Main<T> {
    class Inner {
        Inner(@A Main<T> Main.this) {}
        void test(Main<T>.@B Inner this) {}
    }
    static int size(int bias, List<?> list) { return list.size() + bias; }
    int cast(@A Main<@B T> this, Object o) {
        return size(2, (@A List<@B ?>)o);
    }
    static boolean array(Object o) { return o instanceof @A String @B []; }
    static int number(double d) { return (@A int)d; }
    static int read() throws IOException {
        try (@A ByteArrayInputStream in = new ByteArrayInputStream(new byte[2])) {
            return in.read();
        } catch (@Param @A IllegalArgumentException | java.lang.@B IllegalStateException e) {
            return -1;
        }
    }
    public static void main(String[] args) throws Exception {
        System.out.println(new Main<String>().cast(List.of("a")));
        System.out.println(array(args));
        System.out.println(number(4.9) + read());
        System.out.println(Main.class.getDeclaredMethod("cast",Object.class).getAnnotatedReceiverType().isAnnotationPresent(A.class));
    }
}"#).unwrap();
    for (name, mut compiler) in [
        ("javac", jdk("javac")),
        ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        success(
            compiler
                .args(["--release", "21", "-g", "-d"])
                .arg(&out)
                .arg(&file),
        );
        assert_eq!(execute(&out).stdout, b"3\ntrue\n4\ntrue\n");
        let dump = |class| {
            String::from_utf8(
                success(
                    jdk("javap")
                        .args(["-p", "-v", "-classpath"])
                        .arg(&out)
                        .arg(class),
                )
                .stdout,
            )
            .unwrap()
        };
        let main = dump("demo.Main");
        for target in [
            "METHOD_RECEIVER, location=[TYPE_ARGUMENT(0)]",
            "RESOURCE_VARIABLE, {start_pc=",
        ] {
            assert!(main.contains(target), "{name}: {target}");
        }
        let read = main
            .split("\n\n")
            .find(|s| s.contains("int read()"))
            .unwrap();
        let handlers: Vec<_> = read
            .lines()
            .filter_map(|l| l.split_once("Class java/lang/"))
            .map(|(_, exception)| exception.trim())
            .collect();
        let mut caught = Vec::new();
        let mut lines = read.lines();
        while let Some(line) = lines.next() {
            if let Some((_, index)) = line.split_once("EXCEPTION_PARAMETER, exception_index=") {
                caught.push((
                    lines.next().unwrap().trim(),
                    handlers[index.parse::<usize>().unwrap()],
                ));
            }
        }
        caught.sort_unstable();
        assert_eq!(
            caught,
            [
                ("demo.A", "IllegalArgumentException"),
                ("demo.B", "IllegalStateException")
            ]
        );
        for (method, op, target, suffix) in [
            (
                "int cast(",
                "checkcast",
                "CAST",
                ", type_index=0, location=[TYPE_ARGUMENT(0)]",
            ),
            (
                "boolean array(",
                "instanceof",
                "INSTANCEOF",
                ", location=[ARRAY]",
            ),
            ("int number(", "ireturn", "CAST", ", type_index=0"),
        ] {
            let section = main
                .split("\n\n")
                .find(|section| section.contains(method))
                .unwrap();
            assert!(
                section
                    .lines()
                    .filter_map(|s| s.trim().split_once(": "))
                    .any(|(offset, line)| {
                        offset.parse::<usize>().is_ok()
                            && line.trim_start().starts_with(op)
                            && section.contains(&format!("{target}, offset={offset}{suffix}"))
                    }),
                "{name}: {target} on {op}"
            );
        }
        let inner = dump("demo.Main$Inner");
        assert_eq!(inner.matches("METHOD_RECEIVER").count(), 2);
        assert!(inner.contains("METHOD_RECEIVER, location=[INNER_TYPE]"));
        let host = dump("demo.Host");
        assert_eq!(host.matches("THROWS, type_index=0").count(), 2);
        assert!(host.contains("THROWS, type_index=0, location=[INNER_TYPE]"));
        assert!(host.contains("THROWS, type_index=0\n"));
    }
}

#[test]
fn catch_annotations_in_overloaded_call_arguments_keep_their_handler_indices() {
    let w = Workspace::new("catch-argument");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
@Target(ElementType.TYPE_USE) @interface B {}
class Main {
    static int id(int x) { return x; }
    static long id(long x) { return x; }
    static int f(String text) {
        int x;
        try { x = Integer.parseInt(text); }
        catch (NumberFormatException e) { return -2; }
        return id(1 + switch (x) {
            default -> {
                try {
                    if (x < 0) throw new IllegalArgumentException();
                    yield 12 / x;
                } catch (@A ArithmeticException | java.lang.@B IllegalArgumentException e) {
                    yield -1;
                }
            }
        });
    }
    public static void main(String[] args) {
        System.out.println(f("x") + "," + f("-1") + "," + f("0") + "," + f("3"));
    }
}
"#,
    )
    .unwrap();
    for (name, mut compiler) in [
        ("javac", jdk("javac")),
        ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        success(compiler.args(["-g", "-d"]).arg(&out).arg(&file));
        assert_eq!(execute(&out).stdout, b"-2,0,0,5\n");
        let dump = String::from_utf8(
            success(
                jdk("javap")
                    .args(["-v", "-classpath"])
                    .arg(&out)
                    .arg("demo.Main"),
            )
            .stdout,
        )
        .unwrap();
        let mut lines = dump.lines();
        let mut caught = Vec::new();
        while let Some(line) = lines.next() {
            if let Some((_, index)) = line.split_once("EXCEPTION_PARAMETER, exception_index=") {
                caught.push((index, lines.next().unwrap().trim()));
            }
        }
        caught.sort_unstable();
        assert_eq!(caught, [("1", "demo.A"), ("2", "demo.B")]);
    }
}

#[test]
fn local_annotation_ranges_follow_switch_padding_and_constructor_edits() {
    let w = Workspace::new("local-range-relocation");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Visible {}
@Target(ElementType.TYPE_USE) @interface Hidden {}
class Main {
    static int add(int a, int b) { return a + b; }
    static long add(long a, long b) { return a + b; }
    static int calc(int n) {
        return add(3, switch (n) {
            case 1 -> { @Hidden String word = "abc"; yield word.length(); }
            case 2 -> 20;
            default -> 30;
        });
    }
    class Inner {
        Inner(boolean b) {
            @Visible String msg;
            if (b) msg = "foo"; else msg = "bar";
            System.out.println(msg);
        }
    }
    public static void main(String[] args) {
        new Main().new Inner(calc(1) == 6);
    }
}
"#,
    )
    .unwrap();
    for (name, mut compiler) in [
        ("javac", jdk("javac")),
        ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        success(compiler.args(["-g", "-d"]).arg(&out).arg(&file));
        assert_eq!(execute(&out).stdout, b"foo\n");
        for (class, local, count) in [("demo.Main", "word", 1), ("demo.Main$Inner", "msg", 2)] {
            let dump = String::from_utf8(
                success(jdk("javap").args(["-v", "-cp"]).arg(&out).arg(class)).stdout,
            )
            .unwrap();
            let ranges: Vec<_> = dump
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split_whitespace();
                    let (start, length, slot) = (fields.next()?, fields.next()?, fields.next()?);
                    (fields.next()? == local && fields.next()? == "Ljava/lang/String;")
                        .then(|| format!("start_pc={start}, length={length}, index={slot}"))
                })
                .collect();
            assert_eq!(ranges.len(), count, "{dump}");
            let expected = format!("LOCAL_VARIABLE, {{{}}}", ranges.join("; "));
            assert!(dump.contains(&expected), "{dump}");
        }
    }
}
