//! Classes, records, enums, nested classes, inheritance and bridges.
use crate::common::{Workspace, compare_program, execute, javac_major, jdk, success};
use std::{env, fs, path::Path, process::Command};

#[test]
fn javac_can_use_interfaces_implemented_by_a_ravac_enum() {
    let w = Workspace::new("enum-interfaces");
    let lib = w.0.join("Feature.java");
    fs::write(&lib, "package demo; interface Named<T> { T label(); } interface Flag {} public enum Feature implements Named<String>, Flag { ON; public String label() { return name(); } }").unwrap();
    let client = w.0.join("Main.java");
    fs::write(&client, "package demo; class Main { static String label(Named<String> n, Flag f) { return n.label(); } public static void main(String[] args) { System.out.println(label(Feature.ON, Feature.ON)); System.out.println(Feature.class.getGenericInterfaces()[0].getTypeName()); } }").unwrap();
    for (label, mut compiler) in [
        ("reference", jdk("javac")),
        ("ours", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(label);
        fs::create_dir(&out).unwrap();
        success(compiler.arg("-d").arg(&out).arg(&lib));
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&client),
        );
        assert_eq!(execute(&out).stdout, b"ON\ndemo.Named<java.lang.String>\n");
    }
}

#[test]
fn parameter_names_and_modifiers_match_javac_with_parameters() {
    let w = Workspace::new("method-parameters");
    let file = w.0.join("Main.java");
    fs::write(&file, r#"package demo;
        import java.lang.reflect.*;
        class Main {
            enum Mode { ON(1); Mode(int code) {} }
            class Inner { Inner(final String value) {} }
            static void f(final long amount, String description) {}
            static void show(Executable e) {
                for (Parameter p : e.getParameters()) {
                    System.out.println(p.getName() + "/" + p.isSynthetic() + "/" + p.isImplicit() + "/" + Modifier.isFinal(p.getModifiers()));
                }
            }
            public static void main(String[] args) throws Exception {
                show(Main.class.getDeclaredMethod("f", long.class, String.class));
                show(Inner.class.getDeclaredConstructors()[0]);
                show(Mode.class.getDeclaredConstructors()[0]);
                show(Mode.class.getDeclaredMethod("valueOf", String.class));
            }
        }"#).unwrap();
    let reference = w.0.join("reference");
    let ours = w.0.join("ours");
    fs::create_dir(&reference).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-parameters", "-d"])
            .arg(&reference)
            .arg(&file),
    );
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .args(["-parameters", "-d"])
            .arg(&ours)
            .arg(&file),
    );
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
}

#[test]
fn mutual_references_match_javac_on_the_jvm() {
    let workspace = Workspace::new("mutual");
    let ours = workspace.0.join("ravac");
    let reference = workspace.0.join("javac");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/mutual");
    let main = source.join("Main.java");
    let worker = source.join("Worker.java");

    fs::create_dir(&reference).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .arg(&main)
            .arg(&worker),
    );
    let expected = execute(&reference);
    assert_eq!(
        String::from_utf8(expected.stdout.clone())
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["18", "5"]
    );
    for sources in [[&main, &worker], [&worker, &main]] {
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-d")
                .arg(&ours)
                .args(sources),
        );
        let result = execute(&ours);
        assert_eq!(result.stdout, expected.stdout);
        for name in ["Main", "Worker"] {
            let bytes = fs::read(ours.join(format!("demo/{name}.class"))).unwrap();
            assert_eq!(
                &bytes[..8],
                &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, javac_major() + 44]
            );
        }
        fs::remove_dir_all(&ours).unwrap();
    }
}

#[test]
fn static_fields_initialize_in_declaration_order() {
    let source = r#"package demo;
        public class Main {
            static int count = 1;
            static final Main FIRST = make();
            static String value = FIRST.toString();
            static Main make() { count = count + 2; return new Main(); }
            @Override public String toString() { return "first"; }
            public static void main(String[] args) {
                System.out.println(value);
                Main.make().count = 9;
                System.out.println(Main.count);
            }
        }"#;
    assert_eq!(compare_program("statics", source), b"first\n9\n");
}

#[test]
fn instance_initializers_use_field_scope_and_declaration_order() {
    let source = r#"package demo;
        public class Main {
            int seed = 3;
            int value = seed + 1;
            boolean active = true;
            Main(int seed) { this.seed = seed; }
            public static void main(String[] args) {
                Main m = new Main(20);
                if (m.active) { System.out.println(m.value); }
                System.out.println(m.seed);
            }
        }"#;
    assert_eq!(compare_program("field-scope", source), b"4\n20\n");
}

#[test]
fn class_literals_and_array_casts_link_from_javac() {
    let workspace = Workspace::new("class-literals");
    let api = workspace.0.join("Api.java");
    fs::write(
        &api,
        r#"public class Api {
        public static Class strings() { return String.class; }
        public static Class bytes() { return byte[].class; }
        public static byte[] asBytes(Object value) { return (byte[])value; }
    }"#,
    )
    .unwrap();
    let out = workspace.0.join("classes");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&out)
            .arg(api),
    );
    let client = workspace.0.join("Client.java");
    fs::write(
        &client,
        r#"class Client {
        public static void main(String[] args) {
            System.out.println(Api.bytes() == byte[].class && Api.strings() == String.class);
            byte[] a = {1}; System.out.println(Api.asBytes(a) == a);
            try {Api.asBytes("bad");} catch (ClassCastException e) {System.out.println("cast");}
        }
    }"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-cp"])
            .arg(&out)
            .arg("-d")
            .arg(&out)
            .arg(client),
    );
    assert_eq!(
        success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&out)
                .arg("Client")
        )
        .stdout,
        b"true\ntrue\ncast\n"
    );
}

#[test]
fn enum_constant_bodies_dispatch_and_preserve_reflection() {
    let source = r#"package demo;
        import java.lang.reflect.Modifier;
        class Main {
            interface Value<T> { T value(); }
            enum Operation implements Value<String> {
                ADD(3) { public String value() { return name() + (number + 1); } },
                MUL(2, 4) { public String value() { return name() + number; } };
                final int number;
                Operation(int number) { this.number = number; }
                Operation(int x, int y) { this(x * y); }
            }
            enum Mode {
                NORMAL, SPECIAL { int code() { return super.code() + 7; } };
                int code() { return ordinal(); }
            }
            public static void main(String... args) {
                for (Operation op : Operation.values()) {
                    Value<String> value = op;
                    System.out.println(value.value());
                    System.out.println(op.getDeclaringClass() == Operation.class);
                    System.out.println(op.getClass().isAnonymousClass());
                    System.out.println(Modifier.isFinal(op.getClass().getModifiers()));
                }
                System.out.println(Modifier.isAbstract(Operation.class.getModifiers()));
                System.out.println(Operation.class.getPermittedSubclasses().length);
                System.out.println(Mode.NORMAL.code() + Mode.SPECIAL.code());
                System.out.println(Mode.NORMAL.getClass() == Mode.class);
            }
        }"#;
    assert_eq!(
        compare_program("enum-bodies", source),
        b"ADD4\ntrue\ntrue\ntrue\nMUL8\ntrue\ntrue\ntrue\ntrue\n2\n8\ntrue\n"
    );
    let w = Workspace::new("invalid-enum-bodies");
    let file = w.0.join("Bad.java");
    for source in [
        "enum Bad { A {}, B; abstract int f(); }",
        "enum Bad implements Runnable { A {} }",
        "enum Bad { A {}; } class Other extends Bad {}",
        "enum Bad { A {}; static Bad b = new Bad() {}; }",
    ] {
        fs::write(&file, source).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{source}");
        }
    }
}

#[test]
fn enum_constants_are_visible_to_reflection_and_switch() {
    let w = Workspace::new("enum");
    let source = w.0.join("Color.java");
    fs::write(
        &source,
        r#"public enum Color {
        RED("r"), BLUE("b");
        private final String label;
        Color(String label) { this.label = label; }
        public String label() { return label; }
    }"#,
    )
    .unwrap();
    let classes = w.0.join("classes");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&classes)
            .arg(&source),
    );
    let client = w.0.join("Client.java");
    fs::write(
        &client,
        r#"class Client {
        public static void main(String[] args) {
            Color.values()[0] = null;
            for (Color c : Color.class.getEnumConstants()) {
                System.out.println(c.name()+c.ordinal()+c.label());
                if (Color.valueOf(c.name()) != c) throw new AssertionError();
            }
            System.out.println(switch (Color.values()[0]) {case RED -> 1; case BLUE -> 2;});
        }
    }"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-cp"])
            .arg(&classes)
            .arg("-d")
            .arg(&classes)
            .arg(client),
    );
    assert_eq!(
        success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&classes)
                .arg("Client")
        )
        .stdout,
        b"RED0r\nBLUE1b\n1\n"
    );
}

#[test]
fn super_arguments_precede_instance_initializers() {
    let w = Workspace::new("super");
    let base = w.0.join("Base.java");
    let main = w.0.join("Main.java");
    fs::write(
        &base,
        "package demo; class Base { protected int seed; Base(int n) { seed = n; }
            Base(java.util.function.IntSupplier read) { this(read.getAsInt()); } }",
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo; public class Main extends Base {
        int value = seed + 1;
        static int twice(int n) { return n * 2; }
        Main(int n) { super(() -> twice(n)); }
        public static void main(String[] args) {
            Base b = new Main(6);
            System.out.println(((Main)b).value);
        }
    }"#,
    )
    .unwrap();
    for (mut compiler, dir) in [
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
        (jdk("javac"), "jdk"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(compiler.arg("-d").arg(&out).arg(&main).arg(&base));
        assert_eq!(execute(&out).stdout, b"13\n");
    }
    for body in [
        "super(seed);",
        "super(this.value);",
        "super(() -> this.value);",
        "super(() -> seed);",
        "super(1); super(2);",
    ] {
        fs::write(
            &main,
            format!("package demo; class Main extends Base {{ int value; Main() {{ {body} }} }}"),
        )
        .unwrap();
        let r = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(w.0.join("ours"))
            .arg(&main)
            .arg(&base)
            .output()
            .unwrap();
        assert!(!r.status.success(), "{body}");
    }
}

#[test]
fn interface_calls_dispatch_to_overrides_and_super_calls_to_base() {
    let w = Workspace::new("interfaces");
    let mut files = vec![];
    for (name, source) in [
        ("Top", "public interface Top { int get(); }"),
        ("Child", "public interface Child extends Top {}"),
        (
            "Base",
            "public abstract class Base { public int get() { return 4; } }",
        ),
        (
            "Main",
            r#"public class Main extends Base implements Child {
            public int get() { return super.get() * 2; }
            public static void main(String[] args) { Child c = new Main(); System.out.println(c.get()); }
        }"#,
        ),
    ] {
        let file = w.0.join(format!("{name}.java"));
        fs::write(&file, format!("package demo; {source}")).unwrap();
        files.push(file);
    }
    for (mut cmd, dir) in [
        (jdk("javac"), "jdk"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).args(&files));
        assert_eq!(execute(&out).stdout, b"8\n");
    }
    fs::write(
        files.last().unwrap(),
        "package demo; public class Main implements Child {}",
    )
    .unwrap();
    let error = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .arg("-d")
        .arg(w.0.join("ours"))
        .args(&files)
        .output()
        .unwrap();
    assert!(!error.status.success());
    assert!(
        String::from_utf8_lossy(&error.stderr)
            .contains("error: Main is not abstract and does not override abstract method get() in Top")
    );
}

#[test]
fn constructor_delegation_runs_initializers_once() {
    let source = r#"package demo; public class Main {
        static int n;
        static int next() { n = n + 1; return n; }
        int seq = next();
        final long size;
        Main() { this(6000000000L); }
        Main(final long size) { this.size = size; }
        public static void main(String args[]) {
            Main m = new Main();
            System.out.println(m.size + m.seq + args.length);
            System.out.println(n);
        }
    }"#;
    assert_eq!(compare_program("delegate", source), b"6000000001\n1\n");
    let w = Workspace::new("bad-delegate");
    let file = w.0.join("A.java");
    for members in [
        "A() { this(1); } A(int n) { this(); }",
        "A(final long n) { n = 7; }",
    ] {
        fs::write(&file, format!("class A {{ {members} }}")).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&w.0)
            .arg(&file)
            .output()
            .unwrap();
        assert!(!result.status.success());
    }
}

#[test]
fn empty_initializers_with_a_comma_match_javac() {
    let output = compare_program(
        "empty-initializers",
        r#"package demo;
import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME)
@interface Tags { int[] value() default {,}; }
@Tags({,})
class Main {
    enum Empty { ,; }
    public static void main(String[] args) {
        int[][] rows = {{,}, {1,}};
        System.out.println(rows[0].length + ":" + rows[1][0] + ":" + new int[]{,}.length);
        System.out.println(Empty.values().length + ":" + Main.class.getAnnotation(Tags.class).value().length);
    }
}"#,
    );
    assert_eq!(output, b"0:1:0\n0:0\n");
}

#[test]
fn conditional_serial_version_is_a_binary_constant() {
    let w = Workspace::new("serial-constant");
    fs::write(
        w.0.join("V.java"),
        r#"package demo;
        public class V implements java.io.Serializable {
            public static final long serialVersionUID = true ? (long)(byte)255 : 2;
        }"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
        class Main {
            public static void main(String[] args) {
                System.out.println(V.serialVersionUID);
            }
        }"#,
    )
    .unwrap();
    for (mut compiler, dir) in [
        (jdk("javac"), "reference"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(
            compiler
                .current_dir(&w.0)
                .args(["-Xlint:serial", "-Werror", "-d", dir, "V.java"]),
        );
        success(
            jdk("javac")
                .current_dir(&w.0)
                .args(["-cp", dir, "-d", dir, "Main.java"]),
        );
        fs::remove_file(out.join("demo/V.class")).unwrap();
        assert_eq!(execute(&out).stdout, b"-1\n");
    }
}

#[test]
fn serialization_hooks_run_on_the_jvm_with_serial_lint_enabled() {
    let w = Workspace::new("serial-hooks");
    fs::write(w.0.join("Main.java"), r#"package demo;
import java.io.*;
class Main implements Serializable {
    private static final long serialVersionUID = 7L;
    private transient int value;
    Main(int value) { this.value = value; }
    private void writeObject(ObjectOutputStream stream) throws IOException { stream.writeInt(value + 1); }
    private void readObject(ObjectInputStream stream) throws IOException { value = stream.readInt() + 1; }
    public static void main(String[] args) throws Exception {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (ObjectOutputStream out = new ObjectOutputStream(bytes)) { out.writeObject(new Main(40)); }
        try (ObjectInputStream in = new ObjectInputStream(new ByteArrayInputStream(bytes.toByteArray()))) {
            System.out.println(((Main)in.readObject()).value);
        }
    }
}"#).unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "reference"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.current_dir(&w.0).args([
            "--release",
            "21",
            "-Xlint:serial",
            "-Werror",
            "-d",
            dir,
            "Main.java",
        ]));
        assert_eq!(execute(&out).stdout, b"42\n");
    }
}

#[test]
fn covariant_returns_and_overridden_defaults_dispatch_on_jvm() {
    let source = r#"package demo;
        interface A { CharSequence get(); }
        interface B { java.io.Serializable get(); }
        interface C { String get(); }
        interface Both extends A, B, C {}
        interface One { default int count() { return 1; } }
        interface Two { default int count() { return 2; } }
        interface Copy { <T> T copy(T value); }
        interface Ordered { <X extends Comparable<X>> Comparable<X> order(X x); }
        class Base { public int count() { return 42; } }
        class Main extends Base implements Both, One, Two, Copy, Ordered {
            public <Y> Y copy(Y y) { return y; }
            public <V extends Comparable<V>> V order(V v) { return v; }
            public String get() { return "ok"; }
            public static void main(String[] args) {
                Main m = new Main();
                A a = m; B b = m; Two t = m;
                System.out.println(a.get());
                System.out.println(b.get());
                System.out.println(t.count());
                Copy copy = m; Ordered ordered = m;
                System.out.println(copy.copy("copy"));
                System.out.println(ordered.order("ordered"));
            }
        }"#;
    assert_eq!(
        compare_program("covariant-return-dispatch", source),
        b"ok\nok\n42\ncopy\nordered\n"
    );
}

#[test]
fn renamed_type_parameters_and_package_boundaries_preserve_valid_overrides() {
    let w = Workspace::new("override-visibility");
    fs::write(
        w.0.join("Base.java"),
        r#"package a;
        import java.util.List;
        public class Base {
            int hidden(List<String> values) { return 1; }
            public <T extends Number> int count(List<? extends Object> xs, T n) { return 0; }
        }"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Middle.java"),
        "package b; public class Middle extends a.Base {}",
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"package a;
        import java.util.List;
        public class Main extends b.Middle {
            int hidden(List<Integer> values) { return values.size(); }
            @Override public <U extends Number> int count(List<?> xs, U n) { return n.intValue(); }
            public static void main(String[] args) {
                Main m = new Main();
                Base b = m;
                System.out.println(m.hidden(List.of(7, 9)) + b.count(List.of(), 40));
            }
        }"#,
    )
    .unwrap();
    for (mut compiler, dest) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        fs::create_dir(w.0.join(dest)).unwrap();
        success(compiler.current_dir(&w.0).args([
            "-d",
            dest,
            "Base.java",
            "Middle.java",
            "Main.java",
        ]));
        assert_eq!(
            success(
                jdk("java")
                    .current_dir(&w.0)
                    .args(["-Xverify:all", "-cp", dest, "a.Main"])
            )
            .stdout,
            b"42\n"
        );
    }
}

#[test]
fn implicit_source_declarations_reject_duplicate_generic_methods() {
    let w = Workspace::new("implicit-duplicate");
    fs::write(w.0.join("A.java"), "class A { B field; }").unwrap();
    fs::write(
        w.0.join("B.java"),
        "class B { <T> void f(T t) {} <U> void f(U u) {} }",
    )
    .unwrap();
    let run = |mut compiler: Command| {
        let out = compiler
            .current_dir(&w.0)
            .args([
                "-XDrawDiagnostics",
                "-implicit:none",
                "-sourcepath",
                ".",
                "A.java",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8(out.stderr).unwrap()
    };
    let expected = run(jdk("javac"));
    assert!(expected.contains("compiler.err.already.defined"));
    assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), expected);
    assert!(!w.0.join("A.class").exists());
}

#[test]
fn public_subclasses_expose_inherited_methods_and_bridge_metadata() {
    let w = Workspace::new("visibility-bridge");
    fs::write(w.0.join("Hidden.java"), r#"package lib;
import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME) @interface Detail { long[] value(); }
@Retention(RetentionPolicy.RUNTIME) @Target({ElementType.TYPE_USE, ElementType.METHOD, ElementType.PARAMETER})
@interface Mark { String value(); Detail detail() default @Detail({}); }
class Hidden<T> {
    private static final String TAG = "base";
    @Mark(value=TAG, detail=@Detail({3L,5L}))
    public T take(@Mark("arg") final T value, double scale) throws Exception { return value; }
    public int num(int x){ return x + 1; }
    public final int fixed(){ return 0; }
    protected int prot(){ return 0; }
    public static int stat(){ return 0; }
}
class Specialized extends Hidden<String> {
    public String take(String value, double scale) { return value + scale; }
}"#).unwrap();
    fs::write(
        w.0.join("Open.java"),
        r#"package lib;
public class Open extends Hidden<String> {
    public static class Child extends Open {}
    public static class SpecializedChild extends Specialized {}
    public static class Leaf extends SpecializedChild {}
}"#,
    )
    .unwrap();
    fs::write(w.0.join("Check.java"), r#"import java.lang.reflect.*;
import java.util.*;
import lib.Open;
class Check {
    public static void main(String[] args) throws Exception {
        for (Class<?> c : new Class<?>[]{Open.class, Open.Child.class, Open.SpecializedChild.class, Open.Leaf.class}) {
            List<String> methods = new ArrayList<>();
            for (Method m : c.getDeclaredMethods()) {
                methods.add(m + " " + m.isBridge() + " " + Arrays.toString(m.getParameters())
                    + " " + Arrays.toString(m.getAnnotations()) + " " + m.getAnnotatedReturnType()
                    + " " + Arrays.deepToString(m.getParameterAnnotations()));
            }
            Collections.sort(methods);
            System.out.println(methods);
        }
        System.out.println(Open.class.getMethod("take", Object.class, double.class).invoke(new Open(), "ok", 2.0));
        System.out.println(Open.SpecializedChild.class.getMethod("take", String.class, double.class)
            .invoke(new Open.SpecializedChild(), "ok", 2.0));
    }
}"#).unwrap();
    for (mode, parent_options) in [
        ("source", None),
        ("binary", Some(vec!["-parameters"])),
        ("unnamed", Some(vec![])),
    ] {
        let mut reference = Vec::new();
        for (mut compiler, dir) in [
            (jdk("javac"), "javac"),
            (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
        ] {
            let out = w.0.join(format!("{mode}-{dir}"));
            fs::create_dir(&out).unwrap();
            if let Some(options) = &parent_options {
                success(
                    jdk("javac")
                        .current_dir(&w.0)
                        .args(options)
                        .arg("-d")
                        .arg(&out)
                        .arg("Hidden.java"),
                );
            } else {
                compiler.arg("Hidden.java");
            }
            success(
                compiler
                    .current_dir(&w.0)
                    .arg("-parameters")
                    .arg("-cp")
                    .arg(&out)
                    .arg("-d")
                    .arg(&out)
                    .arg("Open.java"),
            );
            success(
                jdk("javac")
                    .current_dir(&w.0)
                    .arg("-cp")
                    .arg(&out)
                    .arg("-d")
                    .arg(&out)
                    .arg("Check.java"),
            );
            let actual = success(
                jdk("java")
                    .arg("-Xverify:all")
                    .arg("-cp")
                    .arg(&out)
                    .arg("Check"),
            )
            .stdout;
            if dir == "javac" {
                assert!(actual.ends_with(b"ok\nok2.0\n"));
                reference = actual;
            } else {
                assert_eq!(
                    String::from_utf8_lossy(&actual),
                    String::from_utf8_lossy(&reference),
                    "{mode}"
                );
            }
        }
    }
}

#[test]
fn bridges_cast_the_result_when_method_bounds_change_erasure() {
    let src = r#"package demo;
        import java.io.Serializable;
        class Main {
            static class Parent {
                public <T extends Appendable & Serializable> T id(T value) { throw new Error(); }
            }
            static class Child extends Parent {
                @Override public <U extends Serializable & Appendable> U id(U value) { return value; }
            }
            public static void main(String[] args) {
                Parent parent = new Child();
                StringBuilder value = new StringBuilder();
                System.out.println(parent.id(value) == value);
            }
        }"#;
    assert_eq!(compare_program("bridge-result-bound", src), b"true\n");
}

#[test]
fn bridges_dispatch_through_generic_and_parent_descriptors() {
    let w = Workspace::new("bridges");
    let a = w.0.join("Parent.java");
    let b = w.0.join("Child.java");
    let m = w.0.join("Main.java");
    fs::write(
        &a,
        "package demo; public class Parent { public Parent self() { return null; } }",
    )
    .unwrap();
    fs::write(
        &b,
        r#"package demo; public class Child extends Parent implements Comparable<Child> {
        @Override public Child self() { return this; }
        @Override public int compareTo(Child other) { return 7; }
    }"#,
    )
    .unwrap();
    fs::write(
        &m,
        r#"package demo; public class Main {
        public static void main(String[] args) throws Exception {
            Child child = new Child();
            Parent p=child;
            Comparable<Child> c=child;
            System.out.println(p.self()==child);
            System.out.println(c.compareTo(child));
            System.out.println(Child.class.getDeclaredMethod("compareTo", Object.class).isBridge());
        }
    }"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&a).arg(&b));
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&m),
        );
        assert_eq!(execute(&out).stdout, b"true\n7\ntrue\n");
    }
}

#[test]
fn subclasses_dispatch_inherited_bridges_for_abstract_superclass_methods() {
    let w = Workspace::new("inherited-class-bridge");
    let hierarchy = w.0.join("Base.java");
    let main = w.0.join("Main.java");
    let missing = w.0.join("Missing.java");
    fs::write(
        &hierarchy,
        r#"package demo;
        abstract class Base<T> {
            protected abstract String format(T value);
            abstract Object label();
        }
        class Middle extends Base<Integer> {
            protected String format(Integer value) { return "v" + value; }
            String label() { return "middle"; }
        }
        abstract class Again extends Middle { protected abstract String format(Integer value); }
    "#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        class Main extends Middle {
            public static void main(String[] args) {
                Base<Integer> b = new Main();
                System.out.println(b.format(3));
                System.out.println(b.label());
                System.out.println(Main.class.getDeclaredMethods().length);
            }
        }
    "#,
    )
    .unwrap();
    fs::write(&missing, "package demo; class Missing extends Again {}").unwrap();
    for (dir, javac, binary) in [
        ("javac", true, false),
        ("source", false, false),
        ("binary", false, true),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        let compiler = || {
            if javac {
                jdk("javac")
            } else {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            }
        };
        let mut build = compiler();
        let mut reject = compiler();
        if binary {
            success(jdk("javac").arg("-d").arg(&out).arg(&hierarchy));
            build.arg("-cp").arg(&out);
            reject.arg("-cp").arg(&out);
        } else {
            build.arg(&hierarchy);
            reject.arg(&hierarchy);
        }
        success(build.arg("-d").arg(&out).arg(&main));
        assert_eq!(execute(&out).stdout, b"v3\nmiddle\n1\n");
        let result = reject.arg("-d").arg(&out).arg(&missing).output().unwrap();
        assert!(!result.status.success(), "{dir}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("format"),
            "{dir}"
        );
    }
}

#[test]
fn self_bounded_class_keeps_generic_calls_and_inherited_bridges() {
    let w = Workspace::new("self-bound");
    let base = w.0.join("Base.java");
    let child = w.0.join("Child.java");
    let m = w.0.join("Main.java");
    fs::write(
        &base,
        r#"package demo; public abstract class Base<T extends Base<T>> implements Comparable<T> {
        int n; Base(int n) { this.n=n; }
        abstract T make(int n);
        public T add(T t) { return make(n + t.n); }
        @Override public int compareTo(T t) { return n-t.n; }
    }"#,
    )
    .unwrap();
    fs::write(
        &child,
        r#"package demo; public class Child extends Base<Child> {
        Child(int n) { super(n); }
        @Override Child make(int n) { return new Child(n); }
    }"#,
    )
    .unwrap();
    fs::write(
        &m,
        r#"package demo; public class Main { public static void main(String[] args) {
        Child a=new Child(3); Child b=a.add(new Child(4));
        Comparable<Child> c=b; System.out.println(c.compareTo(a));
    }}"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&base).arg(&child));
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&m),
        );
        assert_eq!(execute(&out).stdout, b"4\n");
    }
}

#[test]
fn anonymous_thread_locals_dispatch_and_report_enclosing_class() {
    let source = r#"package demo;
        class Main {
            static ThreadLocal<String> first = new ThreadLocal<String>() {
                protected String initialValue() { return "first"; }
            };
            static ThreadLocal<String> second = new ThreadLocal<String>() {
                protected String initialValue() { return "second"; }
            };
            public static void main(String[] args) {
                System.out.println(first.get());
                System.out.println(second.get());
                System.out.println(first.getClass().isAnonymousClass());
                System.out.println(first.getClass().getEnclosingClass().getName());
                System.out.println(second.getClass().getNestHost().getName());
            }
        }"#;
    assert_eq!(
        compare_program("anonymous-fields", source),
        b"first\nsecond\ntrue\ndemo.Main\ndemo.Main\n"
    );
}

#[test]
fn explicit_record_accessors_support_override() {
    compare_program(
        "record-accessor-override",
        r#"package demo;
        record Entry<T>(T item, int count) {
            @Override public T item() { return item; }
            @Override public int count() { return count + 1; }
        }
        class Main {
            public static void main(String[] args) {
                Entry<String> e = new Entry<>("ok", 6);
                System.out.println(e.item());
                System.out.println(e.count());
            }
        }"#,
    );
    let w = Workspace::new("invalid-record-accessors");
    let file = w.0.join("Entry.java");
    for decl in [
        "public int count(int n) { return n; }",
        "public long count() { return 1L; }",
        "public static int count() { return 1; }",
        "int count() { return 1; }",
        "public <T> int count() { return 1; }",
        "public int count() throws Exception { return 1; }",
    ] {
        fs::write(
            &file,
            format!("record Entry(int count) {{ @Override {decl} }}"),
        )
        .unwrap();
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
                "{decl}"
            );
        }
    }
}

#[test]
fn record_components_constructors_and_object_methods_match_javac() {
    let w = Workspace::new("records");
    let record = w.0.join("Entry.java");
    let empty = w.0.join("Empty.java");
    let main = w.0.join("Main.java");
    fs::write(&record, r#"package demo;
        public record Entry<T>(T item, long count) {
            public Entry { count = count + 1; }
            public Entry(T item, long count, boolean twice) { this(item, twice ? count * 2 : count); }
        }"#).unwrap();
    fs::write(&empty, "package demo; public record Empty() {}").unwrap();
    fs::write(&main, r#"package demo;
        public class Main {
            public static void main(String[] args) throws Exception {
                Entry<String> e = new Entry<>("abc", 3, true);
                System.out.println(e);
                System.out.println(e.count());
                System.out.println(e.equals(new Entry<>("abc", 6)));
                System.out.println(e.equals(null));
                System.out.println(e.hashCode());
                System.out.println(Entry.class.isRecord());
                System.out.println(Entry.class.getRecordComponents()[0].getGenericType());
                System.out.println(Entry.class.getConstructor(Object.class, long.class).getParameters()[1].getName());
                System.out.println(new Empty());
            }
        }"#).unwrap();
    let mut outputs = vec![];
    for (mut cmd, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&record).arg(&empty));
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        outputs.push(execute(&out).stdout);
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn member_types_resolve_before_declaration_across_source_files() {
    let w = Workspace::new("nested-members");
    let outer = w.0.join("Outer.java");
    let main = w.0.join("Main.java");
    fs::write(
        &outer,
        r#"package api; public class Outer {
        public static Container.Key key() { return new Container.Key("ok"); }
        private static String value() { return "nested"; }
        public static class Container {
            public record Key(String label) {
                public String extra() { return Outer.value(); }
            }
        }
    }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo; import api.Outer; import api.Outer.Container.Key;
        class Main { public static void main(String[] args) {
            Key k = Outer.key();
            System.out.println(k.label() + k.extra());
            System.out.println(k.getClass().getCanonicalName());
            System.out.println(k.getClass().getNestHost().getName());
            System.out.println(k.getClass().getDeclaringClass().getName());
        } }"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&main).arg(&outer));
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
            b"oknested\napi.Outer.Container.Key\napi.Outer\napi.Outer$Container\n"
        );
    }
}

#[test]
fn java_client_uses_default_method_and_generic_throws() {
    let w = Workspace::new("default-throws");
    let api = w.0.join("Task.java");
    let client = w.0.join("Main.java");
    fs::write(
        &api,
        r#"package demo; public interface Task<E extends Exception> {
        String MESSAGE = "done";
        void run() throws E;
        private static String message() { return MESSAGE; }
        default String execute() throws E { run(); return message(); }
    }"#,
    )
    .unwrap();
    fs::write(
        &client,
        r#"package demo; import java.io.IOException;
        public class Main {
            static String test(Task<IOException> task) throws IOException { return task.execute(); }
            public static void main(String[] args) throws Exception {
                System.out.println(test(() -> {}));
                try { test(() -> { throw new IOException("failed"); }); }
                catch (IOException e) { System.out.println(e.getMessage()); }
                System.out.println(Task.class.getMethod("execute").getGenericExceptionTypes()[0]);
            }
        }"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&api));
        success(
            jdk("javac")
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&client),
        );
        assert_eq!(execute(&out).stdout, b"done\nfailed\nE\n");
    }
}

#[test]
fn transient_and_volatile_fields_match_javac() {
    let out = compare_program(
        "field-modifiers",
        r#"package demo;
        import java.lang.reflect.Modifier;
        public class Main {
            private final transient Object session = new Object();
            static volatile long count;
            public static void main(String[] args) throws Exception {
                count = 7L;
                System.out.println(count);
                System.out.println(Modifier.toString(Main.class.getDeclaredField("count").getModifiers()));
                System.out.println(Modifier.toString(Main.class.getDeclaredField("session").getModifiers()));
            }
        }"#,
    );
    assert_eq!(out, b"7\nstatic volatile\nprivate final transient\n");
    let w = Workspace::new("invalid-field-modifiers");
    let file = w.0.join("Bad.java");
    for source in [
        "class Bad { final volatile int n = 1; }",
        "class Bad { volatile void f() {} }",
        "class Bad { transient Bad() {} }",
        "class Bad { transient static class Nested {} }",
        "interface Bad { transient int n = 1; }",
    ] {
        fs::write(&file, source).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .args(["-d"])
            .arg(&w.0)
            .arg(&file)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{source}");
    }
}

#[test]
fn anonymous_methods_capture_lexical_values_and_the_live_receiver() {
    let source = r#"package demo;
        import java.util.function.LongSupplier;
        public class Main {
            private long total;
            private void add(long amount) { total = total + amount; }
            public interface Check { void check(); }
            static class Base {
                long initial;
                Base() { initial = value(); }
                long value() { return 0; }
            }
            Base make(Object arg, long start) {
                if (arg instanceof Check check) {
                    return new Base() {
                        long field = start;
                        long value() {
                            check.check();
                            add(start);
                            return Main.this.total;
                        }
                    };
                }
                throw new IllegalArgumentException();
            }
            static LongSupplier supplier(String value, long number) {
                return new LongSupplier() {
                    public long getAsLong() { return value.length() + number; }
                };
            }
            public static void main(String[] args) {
                Main m = new Main();
                Check check = new Check() { public void check() {} };
                Base b = m.make(check, 6L);
                System.out.println(b.initial);
                m.total = 10L;
                System.out.println(b.value());
                System.out.println(b.getClass().getEnclosingMethod().getName());
                System.out.println(supplier("abc", 4294967296L).getAsLong());
            }
        }"#;
    assert_eq!(
        compare_program("anonymous-captures", source),
        b"6\n16\nmake\n4294967299\n"
    );
}

#[test]
fn anonymous_classes_only_capture_used_effectively_final_locals() {
    let w = Workspace::new("capture-scope");
    let source = w.0.join("Main.java");
    for (statements, valid) in [
        (
            "int value = 0; value++; return new F() { public int get() { return value; } };",
            false,
        ),
        (
            "int value = 0; F x = new F() { public int get() { return value; } }; value++; return x;",
            false,
        ),
        (
            "int value; return new F() { public int get() { return value; } };",
            false,
        ),
        (
            "int value = 3; return new F() { public int get() { value = 1; return value; } };",
            false,
        ),
        (
            "int value = 0; value++; return new F() { public int get() { int value = 5; return value; } };",
            true,
        ),
    ] {
        fs::write(
            &source,
            format!(
                "class Main {{ interface F {{ int get(); }} static F make() {{ {statements} }} }}"
            ),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let output = compiler.arg("-d").arg(&w.0).arg(&source).output().unwrap();
            assert_eq!(
                valid,
                output.status.success(),
                "{statements}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn qualified_and_primitive_class_literals_match_javac() {
    let src = r#"package demo;
        import java.lang.annotation.*;
        class Main {
            @Retention(RetentionPolicy.RUNTIME) @interface Token { Class<?>[] value(); }
            @Token({ int.class, void.class, java.util.Map.Entry[][].class })
            static int field;
            public static void main(String[] args) throws Exception {
                Class<Integer> n = int.class;
                Class<Void> v = void.class;
                System.out.println(n.getName() + " " + v.getName());
                System.out.println(java.time.Instant.class.getName());
                System.out.println(java.util.Map.Entry[][].class.getName());
                Token annotation = Main.class.getDeclaredField("field").getAnnotation(Token.class);
                for (Class<?> type : annotation.value()) {
                    System.out.println(type.getName());
                }
            }
        }"#;
    assert_eq!(compare_program("class-tokens", src), b"int void\njava.time.Instant\n[[Ljava.util.Map$Entry;\nint\nvoid\n[[Ljava.util.Map$Entry;\n");
}

#[test]
fn member_types_and_parameters_follow_lexical_scope() {
    let src = r#"package demo;
        class Base { static class T {} }
        class Outer<T> extends Base {
            T parameter;
            class Inner extends Base { T inherited; }
        }
        class Main<T> {
            static class T { static class Member {} }
            T field;
            <T> T id(T value) { return value; }
            static <X extends T> X.Member member() { return null; }
            public static void main(String[] args) throws Exception {
                System.out.println(Main.class.getDeclaredField("field").getType().getName());
                System.out.println(Main.class.getDeclaredMethod("id", Object.class).getGenericReturnType());
                System.out.println(Main.class.getDeclaredMethod("member").getReturnType().getName());
                System.out.println(Outer.class.getDeclaredField("parameter").getGenericType());
                System.out.println(Outer.Inner.class.getDeclaredField("inherited").getType().getName());
            }
        }"#;
    assert_eq!(
        compare_program("lexical-member-types", src),
        b"demo.Main$T\nT\ndemo.Main$T$Member\nT\ndemo.Base$T\n"
    );
}

#[test]
fn inherited_generic_bridges_dispatch_array_factories() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.IntFunction;
        import java.util.function.Function;
        class Main {
            interface Strings { String[] convert(List<String> input); }
            interface Convert<C,E> { E[] convert(C input); }
            static class Parent<C extends Collection<E>, E> {
                final IntFunction<E[]> factory;
                Parent(IntFunction<E[]> factory) { this.factory = factory; }
                public E[] convert(C input) { return input.toArray(factory); }
            }
            static class Child extends Parent<List<String>, String> implements Convert<List<String>, String>, Strings {
                Child() { super(String[]::new); }
            }
            public static void main(String[] args) {
                Convert<List<String>, String> c = new Child();
                Strings strings = new Child();
                System.out.println(c.convert(List.of("one"))[0]);
                System.out.println(strings.convert(List.of("two"))[0]);
                Function<Integer, int[][]> matrix = int[][]::new;
                System.out.println(matrix.apply(3).length);
            }
        }"#;
    assert_eq!(
        compare_program("inherited-array-factory", src),
        b"one\ntwo\n3\n"
    );
}

#[test]
fn anonymous_constructors_forward_overloads_varargs_and_captures() {
    let src = r#"package demo;
        import java.io.IOException;
        class Main {
            static int step(int n) { System.out.println(n); return n; }
            static class Parent<T> {
                long total;
                Parent(T value, long n, int... rest) throws IOException {
                    total = n + rest[0] + rest[1];
                    System.out.println(value);
                    System.out.println(label());
                }
                Parent(Object unused, int n) { total = -1; }
                String label() { return "parent"; }
            }
            static Parent<String> make(boolean b, String label) throws IOException {
                return new Parent<>("start", b ? step(1) : step(2), step(3), step(4)) {
                    String saved = label;
                    String label() { return label; }
                };
            }
            public static void main(String[] args) throws Exception {
                System.out.println(make(true, "captured").total);
                System.out.println(make(false, "second").total);
            }
        }"#;
    assert_eq!(
        compare_program("anonymous-constructor-arguments", src),
        b"1\n3\n4\nstart\ncaptured\n8\n2\n3\n4\nstart\nsecond\n9\n"
    );
}

#[test]
fn local_classes_have_block_scope_and_enclosing_method_metadata() {
    let src = r#"package demo;
        import java.util.function.IntFunction;
        class Main {
            static class Item { static int number() { return 9; } }
            static void run() {
                {
                    final class Item {
                        private int n;
                        Item(int n) { this.n = n; }
                        static int number() { return 3; }
                    }
                    IntFunction<Item> make = Item::new;
                    System.out.println(make.apply(Item.number()).n);
                    System.out.println(Item.class.getSimpleName());
                    System.out.println(Item.class.getEnclosingMethod().getName());
                    System.out.println(Item.class.isLocalClass());
                }
                { class Item { static int number() { return 7; } } System.out.println(Item.number()); }
                System.out.println(Item.number());
            }
            public static void main(String[] args) { run(); }
        }"#;
    assert_eq!(
        compare_program("block-local-classes", src),
        b"3\nItem\nrun\ntrue\n7\n9\n"
    );
}

#[test]
fn local_records_have_static_scope_and_record_metadata() {
    let src = r#"package demo;
        import java.lang.reflect.Modifier;
        class Main {
            void run() {
                {
                    record Item<T>(T value, int count) {
                        Item { count = count + 1; }
                    }
                    Item<String> item = new Item<>("ok", 4);
                    System.out.println(item);
                    System.out.println(item.value());
                    System.out.println(Item.class.isRecord());
                    System.out.println(Modifier.isStatic(Item.class.getModifiers()));
                    System.out.println(Item.class.getEnclosingMethod().getName());
                }
                { record Item(int x) {} System.out.println(new Item(7).x()); }
            }
            public static void main(String[] args) { new Main().run(); }
        }"#;
    assert_eq!(
        compare_program("local-records", src),
        b"Item[value=ok, count=5]\nok\ntrue\ntrue\nrun\n7\n"
    );
}

#[test]
fn contextual_keywords_can_name_variables_and_methods() {
    let src = r#"package demo;
        import java.util.function.IntUnaryOperator;
        record Result(int var) {}
        class Main {
            static Result record(int sealed, int permits) {
                IntUnaryOperator plus = record -> record + permits;
                var var = plus.applyAsInt(sealed);
                var = var + 1;
                return new Result(var);
            }
            public static void main(String[] args) {
                Result record = Main.record(3, 4);
                System.out.println(record.var());
            }
        }"#;
    assert_eq!(compare_program("contextual-names", src), b"8\n");
}

#[test]
fn anonymous_supertype_retains_lexical_type_variables() {
    let src = r#"package demo;
        class Main {
            interface Factory<A> { Class<A> type(); }
            static <B> Factory<B> factory(Class<B> type) {
                return new Factory<B>() { public Class<B> type() { return type; } };
            }
            public static void main(String[] args) {
                System.out.println(factory(String.class).type().getName());
            }
        }"#;
    assert_eq!(
        compare_program("anonymous-generic-supertype", src),
        b"java.lang.String\n"
    );
}

#[test]
fn top_level_types_keep_separate_nests_and_call_interface_defaults() {
    let src = r#"package demo;
        interface Parent<T> { default T value(T item) { return item; } }
        interface Child extends Parent<String> {}
        class Helper<T> {
            private static int number = 7;
            static class Inner { static int get() { return number; } }
        }
        public class Main implements Child {
            static class Inner { static int get() { return Helper.Inner.get(); } }
            public String value(String s) { return demo.Child.super.value(s) + Inner.get(); }
            public static void main(String[] args) {
                System.out.println(new Main().value("number"));
                System.out.println(Helper.Inner.class.getNestHost().getName());
                System.out.println(Inner.class.getNestHost().getName());
            }
        }
        record Tail(int value) {}
        "#;
    assert_eq!(
        compare_program("top-level-default", src),
        b"number7\ndemo.Helper\ndemo.Main\n"
    );
    let w = Workspace::new("invalid-top-level");
    let file = w.0.join("Bad.java");
    for src in [
        "class Helper {} public class Wrong {}",
        "interface I { default int f() {return 1;} } interface J extends I {} class Bad implements J { int g(){return I.super.f();} }",
        "interface I { int f(); } class Bad implements I { public int f(){return I.super.f();} }",
        "interface I { default int f(){return 1;} } interface J extends I {} interface K extends I { default int f(){return 2;} } class Bad implements J,K { public int f(){return J.super.f();} }",
    ] {
        fs::write(&file, src).unwrap();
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
                "{src}"
            );
        }
    }
}

#[test]
fn constructor_branches_preserve_initialization_and_unboxing_order() {
    let src = r#"package demo;
        class Main {
            static class Part {
                static { System.out.println("part"); }
                int value;
                Part(int value) { this.value = value; }
            }
            static class Pair {
                static { System.out.println("pair"); }
                long sum;
                Pair(int a, int b) { sum = a + b; }
            }
            static int second() { System.out.println("second"); return 3; }
            static long build(long n, Integer boxed) {
                return new Pair(new Part(n > 0 ? boxed : 1).value, second()).sum;
            }
            public static void main(String[] args) {
                try { build(1L, null); }
                catch (NullPointerException e) { System.out.println("null"); }
                long value = build(0L, null);
                System.out.println(value);
            }
        }"#;
    assert_eq!(
        compare_program("constructor-branches", src),
        b"pair\npart\nnull\nsecond\n4\n"
    );
}

#[test]
fn inherited_member_types_keep_the_declaring_binary_name() {
    let w = Workspace::new("inherited-member-types");
    let base = w.0.join("Base.java");
    let middle = w.0.join("Middle.java");
    let main = w.0.join("Main.java");
    fs::write(
        &base,
        r#"package api;
        public class Base { protected static class Entry {
            public static class Key { public static int value() { return 42; } }
        }
        public interface Handler {
            class Result { public static Result make() { return new Result(); } }
            Result read();
        } }"#,
    )
    .unwrap();
    fs::write(&middle, "package api; public class Middle extends Base {}").unwrap();
    fs::write(
        &main,
        r#"package demo; import api.Middle;
        interface Root { class Marker {} }
        interface Left extends Root {} interface Right extends Root {}
        class Main extends Middle implements Left, Right {
            static class Result {}
            static api.Base.Handler anonymous() {
                return new api.Base.Handler() {
                    @Override public Result read() { return Result.make(); }
                };
            }
            static api.Base.Handler local() {
                class Local implements api.Base.Handler {
                    public Result read() { return new Result(); }
                }
                return new Local();
            }
            static Entry.Key key() { return new Entry.Key(); }
            public static void main(String[] args) {
                System.out.println(Middle.Entry.Key.value());
                System.out.println(key().getClass().getName());
                System.out.println(Marker.class.getName());
                System.out.println(anonymous().read().getClass().getName());
                System.out.println(local().read().getClass().getName());
            }
        }"#,
    )
    .unwrap();
    for (dir, binary, javac) in [
        ("ref", false, true),
        ("sources", false, false),
        ("binary", true, false),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        let mut cmd = if javac {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        cmd.arg("-d").arg(&out).arg(&main);
        if binary {
            success(jdk("javac").arg("-d").arg(&out).arg(&middle).arg(&base));
            cmd.arg("-cp").arg(&out);
        } else {
            cmd.arg(&middle).arg(&base);
        }
        success(&mut cmd);
        assert_eq!(
            execute(&out).stdout,
            b"42\napi.Base$Entry$Key\ndemo.Root$Marker\napi.Base$Handler$Result\napi.Base$Handler$Result\n"
        );
    }
}

#[test]
fn distinct_inherited_member_types_are_ambiguous() {
    let w = Workspace::new("ambiguous-member-type");
    let file = w.0.join("Child.java");
    fs::write(
        &file,
        r#"interface Left { class Entry {} }
        interface Right { class Entry {} }
        class Parent implements Left {}
        class Child extends Parent implements Right { Entry entry; }"#,
    )
    .unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("Entry"));
    }
}

#[test]
fn inherited_object_methods_and_specialized_defaults_implement_interfaces() {
    let w = Workspace::new("default-bridge");
    let item = w.0.join("Item.java");
    let main = w.0.join("Main.java");
    fs::write(
        &item,
        r#"package demo; interface Named { Object name(); }
        interface Item extends Comparable<Item>, Named {
        default String name() { return "item"; }
        boolean equals(Object other);
        default int compareTo(Item other) { return equals(other) ? 7 : 8; }
    }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo; class Main implements Item {
        public static void main(String[] args) {
            Main m = new Main();
            Comparable<Item> c = m;
            System.out.println(c.compareTo(m));
            System.out.println(c.compareTo(new Main()));
            System.out.println(((Named) m).name());
        }
    }"#,
    )
    .unwrap();
    let missing = w.0.join("Missing.java");
    fs::write(
        &missing,
        r#"package demo;
        interface Required extends Item { int compareTo(Item other); }
        class Missing implements Required {}"#,
    )
    .unwrap();
    for (dir, javac, binary) in [
        ("reference", true, false),
        ("source", false, false),
        ("binary", false, true),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        let compiler = || {
            if javac {
                jdk("javac")
            } else {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            }
        };
        let mut cmd = compiler();
        if binary {
            success(jdk("javac").arg("-d").arg(&out).arg(&item));
            cmd.arg("-cp").arg(&out);
        } else {
            cmd.arg(&item);
        }
        success(cmd.arg("-d").arg(&out).arg(&main));
        assert_eq!(execute(&out).stdout, b"7\n8\nitem\n");
        let rejected = compiler()
            .arg("-cp")
            .arg(&out)
            .arg("-d")
            .arg(&out)
            .arg(&missing)
            .output()
            .unwrap();
        assert!(!rejected.status.success(), "{dir}");
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("compareTo"));
    }
}

#[test]
fn flexible_constructor_bodies_keep_locals_and_uninitialized_this() {
    let w = Workspace::new("constructor-prologue");
    let file = w.0.join("Main.java");
    let source = r#"package demo;
        class Parent {
            Parent(int ignored) { report(); }
            void report() {}
        }
        class Child extends Parent {
            final long early;
            int value;
            int derived = earlyValue() > 0 ? 8 : 9;
            long earlyValue() { return early; }
            void report() { System.out.println(early); }
            Child(String text) {
                int n;
                try { n = Integer.parseInt(text); }
                catch (NumberFormatException e) { throw new IllegalArgumentException("invalid"); }
                if (n < 0) throw new IllegalArgumentException("negative");
                this.early = n == 0 ? 10L : n;
                super(n);
                value = n + derived;
            }
            Child(int n) {
                String text = String.valueOf(n);
                this(text);
                value += text.length();
            }
        }
        enum Number { ONE; final int n;
            Number() { int one = 1; this(one); }
            Number(int n) { this.n = n; }
        }
        class Main {
            public static void main(String[] args) {
                System.out.println(new Child(23).value);
                System.out.println(new Child("0").value);
                try { new Child("x"); } catch (IllegalArgumentException e) { System.out.println(e.getMessage()); }
                System.out.println(Number.ONE.n);
            }
        }"#;
    fs::write(&file, source).unwrap();
    let ours = w.0.join("ours");
    let version = success(jdk("javac").arg("-version"));
    let major: u32 = std::str::from_utf8(&version.stdout)
        .unwrap()
        .trim_start_matches("javac ")
        .split(['.', '-', ' ', '\n'])
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let mut compiler = Command::new(env!("CARGO_BIN_EXE_ravac"));
    compiler.arg("-d").arg(&ours).arg(&file);
    if major >= 25 {
        success(&mut compiler);
        let output = execute(&ours).stdout;
        assert_eq!(output, b"23\n33\n10\n8\ninvalid\n1\n");
        let reference = w.0.join("reference");
        fs::create_dir(&reference).unwrap();
        success(
            jdk("javac")
                .args(["--release", "25", "-d"])
                .arg(&reference)
                .arg(&file),
        );
        assert_eq!(output, execute(&reference).stdout);
    } else {
        assert!(!compiler.output().unwrap().status.success());
    }
    for body in [
        "int n; Main() { int a = n; super(); }",
        "int n = 1; Main() { n = 2; super(); }",
        "int n; Main() { this.n++; super(); }",
        "Main() { if (System.nanoTime() == 0) return; super(); }",
        "Main() { super(); super(); }",
        "final int n; Main() { n=1; this(2); } Main(int v) { n=v; }",
        "Main() { int n = 1; this(); }",
    ] {
        fs::write(&file, format!("class Main {{ {body} }}")).unwrap();
        let mut compilers = vec![Command::new(env!("CARGO_BIN_EXE_ravac"))];
        if major >= 25 {
            compilers.push(jdk("javac"));
        }
        for mut compiler in compilers {
            let out = compiler.arg("-d").arg(&ours).arg(&file).output().unwrap();
            assert!(!out.status.success(), "{body}");
        }
    }
}

#[test]
fn instance_initializer_blocks_preserve_order_and_constructor_delegation() {
    let source = r#"package demo;
        import java.util.*;
        class Main {
            static int log(int n) { System.out.println(n); return n; }
            final int a = log(1);
            { int n = log(2); total = n + a; }
            final int total;
            int b = log(3);
            { log(total + b); }
            Main() { this(7); log(8); }
            Main(int n) { log(n); }
            static List<String> names(String name) {
                return new ArrayList<>() {{ add(name); add("b"); }};
            }
            public static void main(String[] args) {
                new Main();
                System.out.println(names("a"));
            }
        }"#;
    assert_eq!(
        compare_program("instance-block-order", source),
        b"1\n2\n3\n6\n7\n8\n[a, b]\n"
    );
}

#[test]
fn generic_member_types_match_javac_from_source_and_classpath() {
    let w = Workspace::new("generic-member-types");
    let outer = w.0.join("Outer.java");
    let main = w.0.join("Main.java");
    let library = w.0.join("lib");
    fs::create_dir(&library).unwrap();
    fs::write(
        &outer,
        "package demo;
        public class Outer<T> {
            public class Inner<U> { public int value() { return 42; } }
        }",
    )
    .unwrap();
    success(jdk("javac").arg("-d").arg(&library).arg(&outer));
    let program = "static class Fixed extends Outer<String> {}
        public static void main(String[] args) {
            Fixed f = new Fixed();
            Object x = f.new Inner();
            Outer<?>.Inner<?> i = (Outer<?>.Inner<?>)x;
            System.out.println(i.value());
            class Local extends Outer<String> { Inner<?> inner() { return new Inner<>(); } }
            System.out.println(new Local().inner().value());
        }";
    let cases = [
        ("Outer.Inner<String> bad;", false),
        ("Outer<String>.Inner bad;", false),
        ("static class Nested { Inner<?> bad; }", false),
        (
            "Object make(Outer raw) { return raw.new Inner<String>(); }",
            false,
        ),
        (
            "Object make(Outer<String> outer) { return outer.new Inner(); }",
            false,
        ),
        (program, true),
    ];
    for binary in [false, true] {
        for (i, (body, valid)) in cases.into_iter().enumerate() {
            fs::write(
                &main,
                format!("package demo; class Main<T> extends Outer<T> {{ {body} }}"),
            )
            .unwrap();
            let mut diagnostics = Vec::new();
            for (id, mut compiler) in [
                ("javac", jdk("javac")),
                ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
            ] {
                let out = w.0.join(format!("{binary}-{i}-{id}"));
                fs::create_dir(&out).unwrap();
                compiler
                    .args(["-XDrawDiagnostics", "-sourcepath", ""])
                    .arg("-d")
                    .arg(&out);
                if binary {
                    compiler.arg("-cp").arg(&library);
                } else {
                    compiler.arg(&outer);
                }
                let result = compiler.arg(&main).output().unwrap();
                assert_eq!(
                    result.status.success(),
                    valid,
                    "{body}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                diagnostics.push(result.stderr);
                if valid {
                    let cp = env::join_paths([&out, &library]).unwrap();
                    let output = success(
                        jdk("java")
                            .args(["-Xverify:all", "-cp"])
                            .arg(cp)
                            .arg("demo.Main"),
                    );
                    assert_eq!(output.stdout, b"42\n42\n");
                }
            }
            assert_eq!(
                String::from_utf8_lossy(&diagnostics[0]),
                String::from_utf8_lossy(&diagnostics[1]),
                "{body}"
            );
        }
    }
}

#[test]
fn inner_members_keep_the_enclosing_instance_across_compilers() {
    let w = Workspace::new("inner-members");
    let base = w.0.join("Base.java");
    let host = w.0.join("Host.java");
    let main = w.0.join("Main.java");
    fs::write(
        &base,
        "package lib; public class Base { protected long count; protected static int total;
         protected int adjust(int x) { return x + 2; } }",
    )
    .unwrap();
    fs::write(
        &host,
        r#"package demo;
        import java.util.function.IntFunction;
        public class Host extends lib.Base {
            int value;
            Host(int v) { value = v; }
            public class Inner {
                int offset;
                Inner() { this(value); }
                public Inner(int n) { offset = n; }
                public int result() { return adjust(Host.this.value) + offset; }
                long update(Host other, boolean big) {
                    lib.Base.total = 3;
                    count = big ? 5L : 1L;
                    long old = other.count++;
                    other.count += big ? lib.Base.total++ : 2;
                    return old + other.count + count + lib.Base.total;
                }
                class Leaf { int get() { return result() + Host.this.value; } }
                int nested() { return new Leaf().get(); }
            }
            class Child extends Inner { Child() { super(value); } }
            IntFunction<Inner> factory() { return Inner::new; }
            Inner make() { return new Inner(); }
            int child() { return new Child().result(); }
        }"#,
    )
    .unwrap();
    fs::write(&main, r#"package demo;
        class Main {
            static String trace = "";
            static Host choose(Host h) { trace += "Q"; return h; }
            static int arg() { trace += "A"; return 4; }
            public static void main(String[] args) throws Exception {
                Host a = new Host(3), b = new Host(10);
                Host.Inner one = a.make(), two = choose(b).new Inner(arg());
                a.value = 7;
                System.out.println(one.nested());
                System.out.println(two.result());
                System.out.println(a.factory().apply(5).result());
                System.out.println(a.child());
                System.out.println(one.update(b, true));
                try { choose(null).new Inner(arg()); } catch (NullPointerException expected) {}
                System.out.println(trace);
                System.out.println(Host.Inner.class.getDeclaredConstructor(Host.class, int.class).getParameterCount());
            }
        }"#).unwrap();
    for (i, (host_rust, main_rust)) in [(false, false), (true, true), (false, true), (true, false)]
        .into_iter()
        .enumerate()
    {
        let out = w.0.join(format!("out{i}"));
        fs::create_dir(&out).unwrap();
        let compiler = |rust| {
            if rust {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            } else {
                jdk("javac")
            }
        };
        success(compiler(host_rust).arg("-d").arg(&out).args([&base, &host]));
        success(
            compiler(main_rust)
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        assert_eq!(execute(&out).stdout, b"19\n16\n14\n16\n13\nQAQ\n2\n");
    }
    fs::write(
        &host,
        "package demo; class Host extends lib.Base {
        class Inner { long read(lib.Base receiver) { return receiver.count; } }
    }",
    )
    .unwrap();
    for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !cmd.arg("-d")
                .arg(&w.0)
                .args([&base, &host])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn inner_classes_keep_owner_arguments_across_compilers() {
    let w = Workspace::new("generic-owner");
    let tree = w.0.join("Tree.java");
    let main = w.0.join("Main.java");
    fs::write(
        &tree,
        r#"package demo;
        public class Tree<T> {
            public class Builder {
                public T value;
                public Builder put(T t) { value = t; return this; }
                public Builder put(java.util.Collection<T> xs) { return put(xs.iterator().next()); }
                public T get() { return value; }
            }
            public class Pair<U extends T> {
                private U next;
                public Pair(U u) { next = u; }
                public U get() { return next; }
            }
            public Builder start() { return new Builder(); }
        }"#,
    )
    .unwrap();
    let source = r#"package demo;
        class Branch<V> extends Tree<V> {}
        class Text extends Branch<CharSequence> {
            Builder inherited() { return start(); }
        }
        class Main {
            public static void main(String[] args) {
                Text text = new Text();
                Text.Builder b = text.inherited().put("first");
                Branch<CharSequence>.Builder inherited = b;
                System.out.println(inherited.get().length());
                System.out.println(b.value.length());
                System.out.println(b.put(java.util.List.<CharSequence>of("second")).get().length());
                Tree<CharSequence>.Pair<String> p = text.new Pair<String>("pair");
                System.out.println(p.get().length());
                var inferred = text.new Pair<>("value");
                System.out.println(inferred.get().length());
            }
        }"#;
    fs::write(&main, source).unwrap();
    let compiler = |ravac| {
        if ravac {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        } else {
            jdk("javac")
        }
    };
    for (lib, client) in [(false, false), (false, true), (true, false), (true, true)] {
        let out = w.0.join(format!("classes-{lib}-{client}"));
        fs::create_dir(&out).unwrap();
        success(compiler(lib).arg("-d").arg(&out).arg(&tree));
        success(
            compiler(client)
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        assert_eq!(execute(&out).stdout, b"5\n5\n6\n4\n5\n");
    }
    let cp = w.0.join("classes-true-true");
    for bad in [
        "b.put(1);",
        "Tree<String>.Builder wrong = b;",
        "text.new Pair<Integer>(1);",
    ] {
        fs::write(
            &main,
            source.replace("System.out.println(b.value.length());", bad),
        )
        .unwrap();
        for ravac in [false, true] {
            let result = compiler(ravac)
                .arg("-cp")
                .arg(&cp)
                .arg("-d")
                .arg(&cp)
                .arg(&main)
                .output()
                .unwrap();
            assert!(!result.status.success(), "accepted {bad}");
        }
    }
}

#[test]
fn private_nest_access_works_before_and_after_java_11() {
    let w = Workspace::new("release-nest");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"interface Source {
    default int number() { return 4; }
    default java.util.function.IntSupplier supplier() { return () -> number(); }
}
class Main implements Source {
    private int v = 10;
    private int read(long n) { return (int)n + v; }
    private static int base() { return 3; }
    static class A {
        private final int n;
        private A(int x) { n = x; }
        private A(int x, Void m) { this(x); }
        int call(Main m) { m.v++; return m.read(4) + base() + new B(2).value(); }
        private int value() {return n;}
    }
    static class B extends A {
        private B(int i) {super(i);}
        private int value() {return 7;}
    }
    class Inner {
        private Inner(long i) {v += i;}
        int get(){return v;}
    }
    public static void main(String[] args) {
        Main m=new Main();
        System.out.println(m.supplier().getAsInt());
        A a=new A(11);
        java.util.function.IntFunction<A> ctor = A::new;
        java.util.function.ToIntFunction<A> method = A::value;
        System.out.println(a.call(m));
        System.out.println(method.applyAsInt(ctor.apply(23)));
        System.out.println(m.new Inner(5).get());
        System.out.println(((A)new A(8){}).value());
    }
}"#,
    )
    .unwrap();
    for release in ["8", "10", "11"] {
        for (name, mut compiler) in [
            ("javac", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(format!("{name}-{release}"));
            fs::create_dir(&out).unwrap();
            success(
                compiler
                    .current_dir(&w.0)
                    .env("JAVA_HOME", home)
                    .args(["--release", release, "-Xlint:-options", "-d"])
                    .arg(&out)
                    .arg("Main.java"),
            );
            let result = success(
                jdk("java")
                    .args(["-Xverify:all", "-cp"])
                    .arg(&out)
                    .arg("Main"),
            );
            assert_eq!(result.stdout, b"4\n25\n23\n16\n8\n");
            let dump = success(
                jdk("javap")
                    .current_dir(&out)
                    .args(["-v", "Main", "Main$A", "Source"]),
            );
            let dump = String::from_utf8(dump.stdout).unwrap();
            if release != "11" {
                assert!(dump.contains("REF_invokeSpecial Source.lambda$"));
            }
            assert!(dump.contains("InnerClasses:"));
            for attribute in ["NestHost:", "NestMembers:"] {
                assert_eq!(dump.contains(attribute), release == "11");
            }
        }
    }
}

#[test]
fn legacy_inner_classes_use_constants_from_binary_dependencies() {
    let w = Workspace::new("inner-constants");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|l| l.trim().strip_prefix("java.home = "))
        .unwrap();
    fs::write(
        w.0.join("Values.java"),
        r#"class Values {
        static { System.out.println("initialized"); }
        static final double D = -0.0;
        static final float F = 1.5f;
        static final double runtime = Math.random();
    }"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "15", "Values.java"]),
    );
    for (member, valid) in [
        (
            "static final double D = Values.D; static final float F = Values.F;",
            true,
        ),
        (
            "static final double D = Values.runtime; static final float F = 1.5f;",
            false,
        ),
    ] {
        fs::write(
            w.0.join("Main.java"),
            format!(
                r#"class Main {{
            class Inner {{ {member} }}
            public static void main(String[] args) {{
                System.out.println(1.0 / Inner.D);
                System.out.println(Inner.F);
            }}
        }}"#
            ),
        )
        .unwrap();
        let mut reference = None;
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler
                .current_dir(&w.0)
                .env("JAVA_HOME", home)
                .args([
                    "--release",
                    "15",
                    "-XDrawDiagnostics",
                    "-cp",
                    ".",
                    "Main.java",
                ])
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                valid,
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            if valid {
                assert_eq!(
                    success(jdk("java").current_dir(&w.0).args([
                        "-Xverify:all",
                        "-cp",
                        ".",
                        "Main"
                    ]))
                    .stdout,
                    b"-Infinity\n1.5\n"
                );
            }
            if let Some(expected) = reference.replace(result.stderr.clone()) {
                assert_eq!(result.stderr, expected);
            }
        }
    }
}

#[test]
fn qualified_super_fields_calls_and_references_use_the_lexical_receiver() {
    let source = r#"package demo;
        import java.util.function.*;
        interface Label { default String name() { return "label"; } }
        class Parent<T> {
            T value;
            <R> R empty(int i) { return null; }
            T get() { return value; }
            String words(String... values) { return "parent:" + String.join("/", values); }
        }
        class Main extends Parent<String> implements Label {
            String value = "hidden";
            public String name() { return "override"; }
            String words(String... values) { return "override"; }
            IntFunction<String> emptyRef() { return super::empty; }
            Supplier<String> label() { return Label.super::name; }
            class Inner extends Parent<Integer> {
                void run(boolean flag) {
                    Main.super.value = "outer";
                    super.value = 42;
                    BiFunction<String, String, String> words = Main.super::words;
                    System.out.println(words.apply(Main.super.value, Main.this.value));
                    System.out.println(Main.super.words(flag ? "yes" : "no"));
                    System.out.println(super.value);
                }
            }
            static class Numeric extends Parent<Short> {
                LongSupplier widened() { return super::get; }
            }
            public static void main(String[] args) {
                Main m = new Main();
                m.new Inner().run(true);
                System.out.println(m.label().get());
                System.out.println(m.emptyRef().apply(1) == null);
                Numeric n = new Numeric();
                n.value = (short) 9;
                System.out.println(n.widened().getAsLong());
            }
        }"#;
    assert_eq!(
        compare_program("qualified-super", source),
        b"parent:outer/hidden\nparent:yes\n42\nlabel\ntrue\n9\n"
    );
}

#[test]
fn qualified_super_constructor_checks_the_receiver_before_evaluating_arguments() {
    let source = r#"package demo;
        class Outer {
            int value;
            class Base {
                Base(int n) { value += n; }
            }
        }
        class Main extends Outer.Base {
            static String order = "";
            static Outer receiver(Outer o) { order += "r"; return o; }
            static int argument() { order += "a"; return 7; }
            Main(Outer o, boolean add) { receiver(o).super(add ? argument() : 0); }
            public static void main(String[] args) {
                Outer o = new Outer();
                new Main(o, true);
                try { new Main(null, true); } catch (NullPointerException expected) { }
                System.out.println(o.value);
                System.out.println(order);
            }
        }"#;
    assert_eq!(
        compare_program("super-constructor-order", source),
        b"7\nrar\n"
    );
}

#[test]
fn strictfp_and_native_method_flags_match_javac_across_releases() {
    let w = Workspace::new("strictfp-release");
    fs::write(
        w.0.join("Main.java"),
        r#"
import java.lang.reflect.*;
import java.util.function.IntFunction;
strictfp abstract class Host {
    native int n();
    abstract void a();
    static class Nested { void method() {} }
    static Runnable task() { return () -> {}; }
}
class Main {
    static strictfp IntFunction<int[]> arrays() { return int[]::new; }
    static strictfp Object anon() { return new Object() { void method() {} }; }
    static void plain() {}
    static void show(Class<?> t) {
        int strict = 0;
        for (Method m : t.getDeclaredMethods()) {
            if (Modifier.isStrict(m.getModifiers())) strict++;
        }
        System.out.println(strict);
        System.out.println(Modifier.isStrict(t.getDeclaredConstructors()[0].getModifiers()));
    }
    public static void main(String[] args) throws Exception {
        Host.task().run();
        System.out.println(arrays().apply(3).length);
        System.out.println(Modifier.isNative(Host.class.getDeclaredMethod("n").getModifiers()));
        show(Host.class);
        show(Host.Nested.class);
        show(anon().getClass());
        show(Main.class);
    }
}"#,
    )
    .unwrap();
    for release in ["16", "17"] {
        let mut outputs = Vec::new();
        for (dir, mut compiler) in [
            ("javac", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(format!("{dir}-{release}"));
            fs::create_dir(&out).unwrap();
            success(
                compiler
                    .current_dir(&w.0)
                    .args(["--release", release, "-d"])
                    .arg(&out)
                    .arg("Main.java"),
            );
            outputs.push(
                success(
                    jdk("java")
                        .args(["-Xverify:all", "-cp"])
                        .arg(out)
                        .arg("Main"),
                )
                .stdout,
            );
        }
        assert_eq!(outputs[0], outputs[1], "release {release}");
    }
}

#[test]
fn invalid_receiver_parameters_are_rejected_by_both_compilers() {
    let w = Workspace::new("bad-receivers");
    let file = w.0.join("R.java");
    for member in [
        "void f(R<String> this) {}",
        "<T> void f(R<T> this) {}",
        "void f(final R<T> this) {}",
        "static void f(R<?> this) {}",
        "void f(int n, R<T> this) {}",
        "R(R<T> this) {}",
        "void f(R<T> this, R<T> this) {}",
    ] {
        fs::write(&file, format!("class R<T> {{ {member} }}")).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{member}");
            assert!(!w.0.join("R.class").exists());
        }
    }
}

#[test]
fn type_headers_use_the_enclosing_scope_and_record_components_use_the_record_scope() {
    let w = Workspace::new("type-header-scope");
    fs::write(w.0.join("C.java"), "record C<T>(Nested ok, Missing<T> x) { interface Nested {} }\nclass D<T extends Nested> { interface Nested {} }").unwrap();
    let diagnostics = |mut cmd: Command| {
        let out = cmd
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "C.java"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        String::from_utf8(out.stderr).unwrap()
    };
    assert_eq!(
        diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
        diagnostics(jdk("javac"))
    );
}

#[test]
fn named_local_class_captures_follow_the_declaration() {
    let output = compare_program(
        "named-local-captures",
        r#"package demo;
        import java.util.function.IntFunction;
        import java.util.function.Supplier;
        class Main {
            int base = 1;
            long run(long x, double y) {
                class Local {
                    final long value;
                    private Local(int n) { this((long)n); }
                    Local(long n) { value = x + (long)y + n + base; }
                }
                class Factory {
                    long make(long x) {
                        Supplier<IntFunction<Local>> s = () -> Local::new;
                        return s.get().apply(3).value;
                    }
                }
                return new Factory().make(100);
            }
            static long nested(long value) {
                class Outer {
                    long read() { return new Inner().read(); }
                    class Inner { long read() { return value; } }
                }
                return new Outer().read();
            }
            public static void main(String[] args) {
                System.out.println(new Main().run(4, 2.5));
                System.out.println(nested(7));
            }
        }"#,
    );
    assert_eq!(output, b"10\n7\n");
}

#[test]
fn pruned_assertions_preserve_default_serial_version_uids() {
    let w = Workspace::new("pruned-assertions");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        import java.io.*;
        class Main {
            static class Data implements Serializable {
                static final boolean ON = true;
                int value = 42;
                int read() {
                    assert ON : value;
                    if (!ON) { assert value < 0; }
                    return value;
                }
            }
            static class Extra implements Serializable {
                static int k = switch (Integer.parseInt("1")) { case 1 -> 7; default -> 0; };
                void check() { assert true || k < 0; }
            }
            static class Mixed {
                boolean tick() { System.out.println("tick"); return true; }
                void check(boolean ok) {
                    assert true;
                    assert (tick() ? null : null) == null || ok;
                    assert ok : "live";
                }
            }
            public static void main(String[] args) throws Exception {
                if (args.length == 0) {
                    try (var out = new ObjectOutputStream(System.out)) {
                        out.writeObject(new Data());
                        out.writeObject(new Extra());
                    }
                } else {
                    try (var in = new ObjectInputStream(new FileInputStream(args[0]))) {
                        System.out.println(((Data) in.readObject()).read());
                        ((Extra) in.readObject()).check();
                        System.out.println(Extra.k);
                    }
                    try { new Mixed().check(false); }
                    catch (AssertionError e) { System.out.println(e.getMessage()); }
                }
            }
        }"#,
    )
    .unwrap();
    let reference = w.0.join("reference");
    let ours = w.0.join("ours");
    for (out, mut compiler) in [
        (&reference, jdk("javac")),
        (&ours, Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        fs::create_dir(out).unwrap();
        success(compiler.arg("-d").arg(out).arg(&file));
    }
    let stream = w.0.join("objects.ser");
    for (writer, reader) in [(&reference, &ours), (&ours, &reference)] {
        fs::write(&stream, execute(writer).stdout).unwrap();
        let result = success(
            jdk("java")
                .args(["-Xverify:all", "-ea", "-cp"])
                .arg(reader)
                .arg("demo.Main")
                .arg(&stream),
        );
        assert_eq!(result.stdout, b"42\n7\ntick\nlive\n");
    }
}

#[test]
fn nested_abstract_subclass_preserves_the_serialized_bridge_signature() {
    let src = r#"package demo;
        import java.io.*;
        interface Source<T> { Object value(T key); }
        abstract class Base implements Source<String>, Serializable {
            public abstract String value(String key);
            static abstract class Child extends Base {}
        }
        abstract class Late {
            public abstract String value(String key);
            static abstract class Child extends Late implements Source<String> {}
        }
        abstract class Specialized<T> implements Source<T> {
            public abstract String value(String key);
            static abstract class Child extends Specialized<String> {}
        }
        class Leaf extends Base.Child {
            public String value(String key) { return key; }
        }
        class Main {
            public static void main(String[] args) throws Exception {
                Class<?> c = Base.Child.class;
                System.out.println(ObjectStreamClass.lookup(c).getSerialVersionUID());
                System.out.println(c.getDeclaredMethod("value", Object.class).isBridge());
                System.out.println(Late.Child.class.getDeclaredMethods().length);
                System.out.println(Specialized.Child.class.getDeclaredMethods().length);
                Source<String> source = new Leaf();
                System.out.println(source.value("ok"));
            }
        }
    "#;
    assert!(compare_program("nested-abstract-bridge", src).ends_with(b"true\n0\n0\nok\n"));
}

#[test]
fn nested_class_bridges_the_parent_override_of_a_covariant_default() {
    let src = r#"package demo;
        interface Root { Object value(); }
        interface Source extends Root { default String value() { return "default"; } }
        class Base implements Source {
            public String value() { return "base"; }
            static class Child extends Base {}
        }
        class Main {
            public static void main(String[] args) throws Exception {
                System.out.println(Base.Child.class.getDeclaredMethod("value").isBridge());
                Root source = new Base.Child();
                System.out.println(source.value());
            }
        }
    "#;
    assert_eq!(compare_program("nested-default-bridge", src), b"true\nbase\n");
}

#[test]
fn deep_interfaces_share_ancestors_and_keep_bridge_dispatch() {
    let mut source = String::from(
        "package demo; interface I0<T> { Object value(T key); default int depth() { return 1; } }\n",
    );
    for i in 1..=24 {
        source.push_str(&format!("interface I{i}<T> extends I{}<T> {{}}\n", i - 1));
    }
    source.push_str(r#"
        interface Right extends I12<String> { CharSequence value(String key); }
        public class Main implements I24<String>, Right {
            public String value(String key) { return key + depth(); }
            public static void main(String[] args) {
                I0<String> root = new Main();
                Right other = new Main();
                System.out.print(root.value("left"));
                System.out.println(other.value("right"));
            }
        }
    "#);
    assert_eq!(compare_program("deep-interface-bridges", &source), b"left1right1\n");
}

#[test]
fn a_second_interface_reuses_the_same_superclass_bridge() {
    let src = r#"package demo;
        import java.io.*;
        interface Left<T> { CharSequence value(T key); }
        interface Right<T> { CharSequence value(T key); }
        class Base implements Left<String>, Serializable {
            public String value(String key) { return "base:" + key; }
        }
        class Child extends Base implements Right<String> {}
        class Main {
            public static void main(String[] args) {
                System.out.println(ObjectStreamClass.lookup(Child.class).getSerialVersionUID());
                System.out.println(Child.class.getDeclaredMethods().length);
                Right<String> source = new Child();
                System.out.println(source.value("ok"));
            }
        }
    "#;
    assert!(compare_program("shared-interface-bridge", src).ends_with(b"\n0\nbase:ok\n"));
}

#[test]
fn a_nested_subclass_bridges_a_concrete_grandparent_method() {
    let src = r#"package demo;
        import java.io.*;
        class Grand {
            public Object value() { return "grand"; }
        }
        class Base extends Grand implements Serializable {
            public String value() { return "base"; }
            static class Child extends Base {}
        }
        class Main {
            public static void main(String[] args) throws Exception {
                System.out.println(ObjectStreamClass.lookup(Base.Child.class).getSerialVersionUID());
                System.out.println(Base.Child.class.getDeclaredMethod("value").isBridge());
                Grand source = new Base.Child();
                System.out.println(source.value());
            }
        }
    "#;
    assert!(compare_program("grandparent-bridge", src).ends_with(b"true\nbase\n"));
}

#[test]
fn inherited_static_names_in_nested_classes_survive_library_updates() {
    check_nested_static_names("lib", "public");
    check_nested_static_names("demo", "protected");
}

fn check_nested_static_names(package: &str, access: &str) {
    let w = Workspace::new("nested-static-owner");
    let lib = w.0.join("Api.java");
    let client = w.0.join("Main.java");
    fs::write(&client, r#"package demo;
class Main extends lib.Api.Child {
    static class Inner {
        static String read() {
            return name() + value++ + ":" + Main.name() + Main.value;
        }
    }
    public static void main(String[] args) { System.out.println(Inner.read()); }
}"#.replace("lib.Api", &format!("{package}.Api"))).unwrap();
    for (label, mut compiler) in [
        ("reference", jdk("javac")),
        ("ours", Command::new(env!("CARGO_BIN_EXE_ravac"))),
    ] {
        let out = w.0.join(label);
        fs::create_dir(&out).unwrap();
        for version in [1, 2] {
            let members = if version == 1 { "" } else {
                r#"public static int value = 9; public static String name() { return "child"; }"#
            };
            fs::write(&lib, format!(r#"package {package};
public class Api {{
    public static class Base {{
        {access} static int value = 1;
        {access} static String name() {{ return "base"; }}
    }}
    public static class Child extends Base {{ {members} }}
}}"#)).unwrap();
            success(jdk("javac").arg("-d").arg(&out).arg(&lib));
            if version == 1 {
                success(compiler.arg("-cp").arg(&out).arg("-d").arg(&out).arg(&client));
                assert_eq!(execute(&out).stdout, b"base1:base2\n");
            }
        }
        assert_eq!(execute(&out).stdout, b"base1:child9\n");
    }
}

#[test]
fn reuse_the_intermediate_superclass_bridge_for_an_inherited_method() {
    let src = r#"package demo;
import java.io.*;
interface I { CharSequence value(); }
interface J { CharSequence value(); }
class Base implements Serializable { public String value(){return "ok";} }
abstract class Mid extends Base implements I {}
class Child extends Mid implements J {}
class Main {
 public static void main(String[]args) {
   System.out.println(ObjectStreamClass.lookup(Child.class).getSerialVersionUID());
   System.out.println(Child.class.getDeclaredMethods().length);
   System.out.println(((J)new Child()).value());
 }
}"#;
    assert!(compare_program("intermediate-superclass-bridge", src).ends_with(b"\n0\nok\n"));
}

#[test]
fn a_binary_intermediate_class_may_predate_the_inherited_implementation() {
    let w = Workspace::new("binary-intermediate-bridge");
    let old = w.0.join("Mid.java");
    let source = w.0.join("Main.java");
    fs::write(&old, r#"package demo;
interface Left { CharSequence value(); }
class Base {}
abstract class Mid extends Base implements Left {}
"#).unwrap();
    for (parent, contract) in [("Mid", ""), ("Next", ""), ("Next", "implements Left")] {
        fs::write(&source, format!(r#"package demo;
class Base {contract} {{ public String value() {{ return "ok"; }} }}
interface Right {{ CharSequence value(); }}
abstract class Next extends Mid {{}}
class Main extends {parent} implements Right {{
    public static void main(String[] args) {{
        System.out.println(((Right) new Main()).value());
        if (Left.class.isAssignableFrom(Base.class)) {{
            System.out.println(Main.class.getDeclaredMethods().length);
        }}
    }}
}}
"#)).unwrap();
        for (name, mut compiler) in [("reference", jdk("javac")), ("ours", crate::common::ravac())] {
            let out = w.0.join(format!("{name}-{parent}-{}", contract.len()));
            fs::create_dir(&out).unwrap();
            success(jdk("javac").arg("-d").arg(&out).arg(&old));
            success(compiler.arg("-cp").arg(&out).arg("-d").arg(&out).arg(&source));
            let expected = if contract.is_empty() { "ok\n" } else { "ok\n1\n" };
            assert_eq!(execute(&out).stdout, expected.as_bytes());
        }
    }
}

#[test]
fn a_nested_subclass_bridges_the_enclosing_override_of_object_clone() {
    let src = r#"package demo;
import java.io.*;
class Base implements Serializable {
    public Base clone() { return new Base(); }
    static class Child extends Base {}
}
class Main {
    public static void main(String[] args) throws Exception {
        System.out.println(ObjectStreamClass.lookup(Base.Child.class).getSerialVersionUID());
        var method = Base.Child.class.getDeclaredMethod("clone");
        System.out.println(method.isBridge());
        System.out.println(method.getExceptionTypes()[0].getSimpleName());
        System.out.println(method.invoke(new Base.Child()).getClass().getSimpleName());
    }
}"#;
    assert!(
        compare_program("nested-clone-bridge", src)
            .ends_with(b"\ntrue\nCloneNotSupportedException\nBase\n")
    );
}

#[test]
fn a_nested_subclass_bridges_an_interface_introduced_by_its_parent() {
    let src = r#"package demo;
import java.io.*;
interface I { CharSequence value(); }
class Base implements Serializable { public String value(){return "ok";} }
abstract class Mid extends Base implements I {
    static class Child extends Mid {}
}
class Main {
    public static void main(String[] args) {
        System.out.println(ObjectStreamClass.lookup(Mid.Child.class).getSerialVersionUID());
        System.out.println(Mid.Child.class.getDeclaredMethods().length);
        System.out.println(((I)new Mid.Child()).value());
    }
}"#;
    assert!(compare_program("nested-inherited-interface-bridge", src).ends_with(b"\n1\nok\n"));
}

#[test]
fn nested_bridges_follow_untranslated_enclosing_superclasses() {
    let src = r#"package demo;
import java.io.*;
interface I { CharSequence value(); }
class Base implements Serializable { public String value() { return "ok"; } }
class Mid extends Base implements I {
    static class Next extends Mid {
        static class Child extends Next {}
    }
    static class Sibling extends Next {}
}
class OverrideBase implements I, Serializable {
    public String value() { return "direct"; }
    static class Next extends OverrideBase {
        static class Child extends Next {}
    }
    static class Sibling extends Next {}
}
class Main {
    static void check(I i) {
        Class<?> c = i.getClass();
        System.out.println(ObjectStreamClass.lookup(c).getSerialVersionUID());
        System.out.println(c.getDeclaredMethods().length + ":" + i.value());
    }
    public static void main(String[] args) {
        check(new Mid.Next.Child());
        check(new Mid.Sibling());
        check(new OverrideBase.Next.Child());
        check(new OverrideBase.Sibling());
    }
}"#;
    let output = compare_program("pending-enclosing-bridges", src);
    let text = String::from_utf8(output).unwrap();
    assert_eq!(
        text.lines().skip(1).step_by(2).collect::<Vec<_>>(),
        ["1:ok", "0:ok", "1:direct", "0:direct"]
    );
}

#[test]
fn nested_override_bridges_follow_the_nearest_covariant_implementation() {
    let src = r#"package demo;
import java.io.*;
class Base implements Serializable {
    public Object get() { return "base"; }
}
class Mid extends Base {
    public CharSequence get() { return "mid"; }
    public Mid clone() { return new Mid(); }
    static class Next extends Mid {
        public String get() { return "next"; }
        static class Child extends Next {}
    }
}
class Main {
    public static void main(String[] args) throws Exception {
        Base b = new Mid.Next.Child();
        System.out.println(ObjectStreamClass.lookup(b.getClass()).getSerialVersionUID());
        for (var method : b.getClass().getDeclaredMethods()) {
            if (!method.isBridge()) throw new AssertionError(method);
            if (method.getName().equals("clone")) {
                System.out.println(method.invoke(b).getClass().getSimpleName());
            } else if (!"next".equals(method.invoke(b))) throw new AssertionError(method);
        }
        System.out.println(b.getClass().getDeclaredMethods().length + ":" + b.get());
    }
}"#;
    assert!(compare_program("nested-covariant-bridges", src).ends_with(b"\nMid\n3:next\n"));
}

#[test]
fn anonymous_class_names_follow_argument_and_receiver_attribution_order() {
    let src = r#"package demo;
class Main {
    static class Box<T> {
        Box() {}
        Box(T value) { print(value); }
    }
    static void print(Object value) { System.out.println(value.getClass().getName()); }
    Main add(Object value) { print(value); return this; }
    public static void main(String[] args) {
        print(new Main() {}.add(new Box<>() {}).add(new Box<String>() {}));
        print(new Box<Object>(new Box<>() {}) {});
        print(new Box<>(new Box<>() {}) {});
    }
}"#;
    compare_program("anonymous-argument-order", src);
}

#[test]
fn anonymous_class_names_follow_attribution_order_in_every_argument_shape() {
    let shapes = [
        "two(() -> new Main() {}, new Main() {});",
        "two(() -> { if (on) { return new Main() {}; } return null; }, new Main() {});",
        "two(switch (args.length) { case 0 -> { yield new Main() {}; } default -> null; }, new Main() {});",
        "two(on ? new Main() {} : null, new Main() {});",
        "two((new Main() {}), new Main() {});",
        "print(new Object[] { new Main() {} }.equals(new Main() {}));",
        "print(new Object[] { () -> new Main() {}, null }.equals(new Main() {}));",
        "new Main() {}.self.two(null, new Main() {});",
        "new Main(new Main(null) {}) {}.two(null, null);",
        "if (on) { two(null, new Main() {}); } two(new Main() {}, null);",
        "Object a = new Main() {}, b = id(new Main() {}); two(a, b);",
        "class Local { Object a = id(new Main() {}); void run() { two(a, new Main() {}); } } new Local().run();",
        "for (Object o = id(new Main() {}); o != null; o = null) { two(o, new Main() {}); }",
    ];
    for (i, shape) in shapes.iter().enumerate() {
        let src = format!(
            r#"package demo;
import java.util.function.Supplier;
class Main {{
    static boolean on = true;
    Main self = this;
    Main() {{}}
    Main(Object o) {{ print(o); }}
    static Object id(Object o) {{ return o; }}
    static void print(Object o) {{ System.out.println(o == null ? "" : o.getClass().getName()); }}
    static void two(Supplier<?> a, Object b) {{ print(a == null ? null : a.get()); print(b); }}
    static void two(Object a, Object b) {{ print(a); print(b); }}
    public static void main(String[] args) {{
        {shape}
    }}
}}"#
        );
        // An array holding a lambda needs a functional element type.
        let src = src.replace("new Object[] { () ->", "new Supplier[] { () ->");
        compare_program(&format!("anonymous-argument-shape-{i}"), &src);
    }
}

#[test]
fn an_outer_creation_can_precede_the_first_anonymous_body() {
    let src = r#"package demo;
class Main {
    static class Box<T> {
        Box() {}
        Box(Object value) { System.out.println(value.getClass().getName()); }
    }
    public static void main(String[] args) {
        System.out.println(new Box<Object>(new Box<>() {}) {}.getClass().getName());
    }
}"#;
    compare_program("anonymous-first-body", src);
}

#[test]
fn enum_constants_and_qualified_creations_enter_before_deferred_arguments() {
    let src = r#"package demo;
class Main {
    static class Box<T> {}
    class Inner { Inner(Object value) { print(value); } }
    enum Choice {
        A(new Box<>() {}) {}, B(new Box<String>() {}) {};
        Choice(Object value) { print(value); print(this); }
    }
    static void print(Object value) { System.out.println(value.getClass().getName()); }
    public static void main(String[] args) {
        print(Choice.A);
        print(new Main() {}.new Inner(new Box<>() {}) {});
    }
}"#;
    compare_program("anonymous-enum-arguments", src);
}
