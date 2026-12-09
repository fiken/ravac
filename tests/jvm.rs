use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("ravac-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn jdk(tool: &str) -> Command {
    let executable = env::var_os("JAVA_HOME")
        .map(|home| PathBuf::from(home).join("bin").join(tool))
        .unwrap_or_else(|| tool.into());
    Command::new(executable)
}

/// Release javac uses without version options: the version of the JDK.
fn default_release() -> u8 {
    let version = jdk("javac").arg("-version").output().unwrap().stdout;
    String::from_utf8_lossy(&version)
        .trim_start_matches("javac ")
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|major| major.parse().ok())
        .unwrap()
}

fn success(command: &mut Command) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|err| panic!("{command:?}: {err}"));
    assert!(
        output.status.success(),
        "{command:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn execute(classpath: &Path) -> Output {
    success(
        jdk("java")
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(classpath)
            .arg("demo.Main"),
    )
}

#[test]
fn compilation_policy_matches_javac_trace_and_published_classes() {
    let w = Workspace::new("compile-policy");
    fs::write(
        w.0.join("First.java"),
        "class First extends Base { class Inner {} } class Other {}",
    )
    .unwrap();
    fs::write(w.0.join("Rest.java"),
        "class Bad { int m(int n){switch(n){case 0:n++;case 1:return 1;default:return 2;}} } class Base {}").unwrap();
    for order in ["bytodo", "byfile", "simple"] {
        for (suffix, flags) in [
            ("trace", vec!["-XDverboseCompilePolicy"]),
            ("werror", vec!["-XDverboseCompilePolicy", "-Werror"]),
            ("plain", vec!["-Werror"]),
        ] {
            let run = |mut cmd: Command, tool| {
                let dir = w.0.join(format!("{order}-{suffix}-{tool}"));
                fs::create_dir(&dir).unwrap();
                let out = cmd
                    .current_dir(&w.0)
                    .args(["-XDrawDiagnostics", "-Xlint:fallthrough"])
                    .arg(format!("-XDcompilePolicy={order}"))
                    .args(&flags)
                    .arg("-d")
                    .arg(&dir)
                    .args(["First.java", "Rest.java"])
                    .output()
                    .unwrap();
                let mut files = fs::read_dir(dir)
                    .unwrap()
                    .map(|p| p.unwrap().file_name())
                    .collect::<Vec<_>>();
                files.sort();
                (
                    out.status.code(),
                    String::from_utf8(out.stderr).unwrap(),
                    files,
                )
            };
            assert_eq!(
                run(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
                run(jdk("javac"), "javac"),
                "{order} {suffix}"
            );
        }
    }
}

#[test]
fn large_source_batches_report_the_first_bad_file_in_argument_order() {
    let w = Workspace::new("source-order");
    let empty = w.0.join("Empty.java");
    let first = w.0.join("First.java");
    let last = w.0.join("Last.java");
    fs::write(&empty, "").unwrap();
    fs::write(&first, "/*").unwrap();
    fs::write(&last, "/*").unwrap();
    let mut paths = vec![&empty; 128];
    paths[31] = &first;
    paths[96] = &last;
    let result = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .current_dir(&w.0)
        .args(paths)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(
        String::from_utf8(result.stderr).unwrap(),
        format!("error: ravac: {}: unterminated comment\n", first.display())
    );
}

#[test]
fn failed_class_publication_cleans_up_staged_files() {
    let w = Workspace::new("publish-error");
    let source = w.0.join("Classes.java");
    let out = w.0.join("out");
    let blocker = out.join("C2.class");
    fs::create_dir_all(&blocker).unwrap();
    let code: String = (0..70).map(|i| format!("class C{i} {{}}\n")).collect();
    fs::write(&source, code).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .arg("-d")
        .arg(&out)
        .arg(&source)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains(&blocker.display().to_string())
    );
    assert!(out.join("C0.class").is_file() && out.join("C1.class").is_file());
    assert!(blocker.is_dir());
    assert_eq!(fs::read_dir(out).unwrap().count(), 3);
}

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
                &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, default_release() + 44]
            );
        }
        fs::remove_dir_all(&ours).unwrap();
    }
}

#[test]
fn failed_type_check_leaves_previous_output_intact() {
    let workspace = Workspace::new("invalid");
    let a = workspace.0.join("A.java");
    let b = workspace.0.join("B.java");
    let out = workspace.0.join("classes");
    fs::write(&a, "class A { static int get(B b) { return 42; } }").unwrap();
    fs::write(&b, "class B { int use() { return A.get(this); } }").unwrap();
    let mut build = Command::new(env!("CARGO_BIN_EXE_ravac"));
    build.arg("-d").arg(&out).arg(&a).arg(&b);
    success(&mut build);
    let old = fs::read(out.join("A.class")).unwrap();
    fs::write(&a, "class A { static int get(B b) { return 17; } }").unwrap();
    fs::write(&b, "class B { int use() { return A.get(0); } }").unwrap();
    let error = build.output().unwrap();
    assert!(!error.status.success());
    let message = String::from_utf8_lossy(&error.stderr);
    assert!(
        message.contains("B.java") && message.contains("expected LB;, found I"),
        "{message}"
    );
    assert_eq!(old, fs::read(out.join("A.class")).unwrap());
}

fn compare_program(name: &str, source: &str) -> Vec<u8> {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let ours = workspace.0.join("ours");
    let reference = workspace.0.join("reference");
    fs::create_dir(&reference).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .arg(&file),
    );
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&ours)
            .arg(&file),
    );
    let output = execute(&ours).stdout;
    assert_eq!(output, execute(&reference).stdout);
    output
}

#[test]
fn bounded_unboxing_and_reference_equality_match_javac() {
    compare_program(
        "bounded-unboxing",
        r#"package demo;
        import java.util.*;
        class Main {
            interface A {}
            interface B {}
            static class Both implements A, B {}
            static boolean same(A a, B b) { return a == b; }
            static long widen(long x) { return x; }
            static <T extends Integer, U extends T> long sum(List<U> values) {
                long total = 0;
                for (long x : values) total += x;
                return total + widen(values.get(0)) + (values.get(0) + 1);
            }
            static <T extends Boolean> boolean flag(T b) { return b ? b : false; }
            static <T extends Long> T next(T n) { return ++n; }
            static <T extends Integer> T previous(T[] a) { return a[0]--; }
            static int read(List<? extends Integer> values) { return values.get(0); }
            public static void main(String[] args) {
                Both both = new Both();
                System.out.println(same(both, both));
                System.out.println(same(both, new Both()));
                System.out.println(sum(Arrays.asList(2, 3)));
                System.out.println(flag(true));
                System.out.println(next(20L));
                Integer[] numbers = { 42 };
                System.out.println(previous(numbers));
                System.out.println(numbers[0]);
                System.out.println(read(Arrays.asList(7)));
                try { read(Arrays.asList((Integer) null)); }
                catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#,
    );
}

#[test]
fn conditional_stream_arguments_infer_from_siblings_and_evaluated_arms() {
    compare_program(
        "conditional-stream-arguments",
        r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            static int calls;
            static Stream<Long> numbers() { calls++; return Stream.of(3L); }
            static long inc(long x) { return x + 1; }
            static <T> Stream<T> copy(Stream<T> values) { return values; }
            static java.util.function.Function<String, Long> length(long extra) {
                return s -> s.length() + extra;
            }
            static List<Long> lengths(boolean a, boolean b) {
                return List.of("abc").stream().map(a ? (b ? length(1) : length(2)) : length(3)).toList();
            }
            static List<Long> run(boolean empty, boolean nested) {
                return Stream.concat(Stream.of(5L), empty ? Stream.empty() :
                    (nested ? numbers() : Stream.of(9L))).map(v -> inc(v)).toList();
            }
            public static void main(String[] args) {
                System.out.println(run(true, true));
                System.out.println(run(false, true));
                System.out.println(run(false, false));
                System.out.println(copy(calls == 1 ? numbers() : Stream.empty()).map(v -> inc(v)).toList());
                System.out.println(lengths(true, false));
                System.out.println(lengths(false, false));
                System.out.println(calls);
            }
        }"#,
    );
}

#[test]
fn identity_infers_nested_wildcard_bounds_in_flat_map() {
    compare_program(
        "flat-map-identity",
        r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        import static java.util.function.Function.identity;
        class Main {
            static <T> T unwrap(Optional<Optional<T>> value) {
                return value.flatMap(identity()).orElse(null);
            }
            static Set<String> names(List<String> a, List<String> b) {
                return Stream.of(a.stream(), b.stream()).flatMap(identity())
                    .collect(Collectors.toCollection(TreeSet::new));
            }
            public static void main(String[] args) {
                Optional<Optional<String>> nested = Optional.of(Optional.of("abc"));
                System.out.println(unwrap(nested).length());
                System.out.println(names(List.of("a", "c"), List.of("a", "b")));
            }
        }"#,
    );
}

#[test]
fn array_method_references_preserve_receiver_and_array_type() {
    let output = compare_program(
        "array-method-references",
        r#"package demo;
import java.util.*;
import java.util.function.*;
class Main {
    static int calls;
    static String[][] source = {{"a"}, {"b"}};
    static String[][] fetch() { calls++; return source; }
    static <T> T[] copy(T[] a) {
        UnaryOperator<T[]> f = T[]::clone;
        return f.apply(a);
    }
    static int count(List<String>[] a) {
        UnaryOperator<List<String>[]> f = List<String>[]::clone;
        return f.apply(a).length;
    }
    public static void main(String[] args) {
        Supplier<String[][]> bound = fetch()::clone;
        String[][] first = bound.get(), second = bound.get();
        System.out.println(calls + ":" + (first != second) + ":" + (first[0] == source[0]));
        System.out.println(copy(source).getClass() == source.getClass());
        System.out.println(count(nullList()));
        Function<int[], Class<? extends int[]>> arrayClass = int[]::getClass;
        ToIntFunction<int[]> hash = int[]::hashCode;
        int[] ints = {1};
        IntSupplier boundHash = ints::hashCode;
        System.out.println((arrayClass.apply(ints) == int[].class) + ":" + (hash.applyAsInt(ints) == boundHash.getAsInt()));
        try { int[] none = null; Runnable discarded = none::clone; throw new AssertionError(); }
        catch (NullPointerException ok) { System.out.println("bound null"); }
        Consumer<int[]> discard = int[]::clone;
        discard.accept(ints);
        try { discard.accept(null); throw new AssertionError(); }
        catch (NullPointerException ok) { System.out.println("unbound null"); }
    }
    @SafeVarargs static List<String>[] nullList(List<String>... entries) { return entries; }
}"#,
    );
    assert_eq!(
        output,
        b"1:true:true\ntrue\n0\ntrue:true\nbound null\nunbound null\n"
    );
}

#[test]
fn type_variable_references_use_all_bounds_and_respect_shadowing() {
    let output = compare_program(
        "type-variable-references",
        r#"package demo;
import java.util.function.*;
class Main {
    interface A { int a(); }
    interface B { String b(); }
    static class Pair implements A,B { public int a(){return 5;} public String b(){return "ok";} }
    static <T extends A & B> String both(T t) {
        Function<T,String> b = T::b;
        ToIntFunction<T> a = T::a;
        return b.apply(t) + a.applyAsInt(t);
    }
    static <T> String shadow() {
        String T = "shadow";
        Supplier<String> f = T::trim;
        class Local { String test(){Supplier<String> g = T::trim; return g.get();} }
        return f.get() + new Local().test();
    }
    public static void main(String[] args){System.out.println(both(new Pair()) + ":" + shadow());}
}"#,
    );
    assert_eq!(output, b"ok5:shadowshadow\n");
}

#[test]
fn constructor_references_infer_owner_arguments_from_sam_parameters() {
    compare_program(
        "constructor-reference-owner",
        r#"package demo;
        import java.util.*;
        record Row<T>(Map<T,String> cells) {}
        class Main {
            static <T> List<Row<T>> rows(List<Map<T,String>> maps) {
                return maps.stream().map(Row::new).toList();
            }
            public static void main(String[] args) {
                System.out.println(rows(List.of(Map.of(7, "seven"))).get(0).cells().get(7));
            }
        }"#,
    );
}

#[test]
fn lambda_inputs_use_later_fixed_and_varargs_arguments() {
    let source = r#"package demo;
        import java.util.function.*;
        class Main {
            static class Builder<X> {
                X value;
                Builder(X value) { this.value = value; }
                <D> void set(BiConsumer<X, D> setter, D... values) {
                    for (D next : values) setter.accept(value, next);
                }
            }
            int length;
            static <D> void fixed(Consumer<D> c, D value) { c.accept(value); }
            public static void main(String[] args) {
                Main m = new Main();
                Builder<Main> b = new Builder<>(m);
                b.set((x, word) -> x.length += word.length(), "a", "bc");
                b.set((x, word) -> x.length += word.length(), new String[]{"xyz"});
                b.set((x, array) -> x.length += array.length, new int[]{1, 2});
                fixed(s -> System.out.println(s.length()), "abcd");
                System.out.println(m.length);
            }
        }"#;
    assert_eq!(compare_program("later-lambda-input", source), b"4\n8\n");
}

#[test]
fn wildcard_receivers_preserve_generic_array_results() {
    compare_program(
        "wildcard-receiver-array",
        r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            enum Flag { ON, OFF }
            static class Box<T extends CharSequence> { T[] values; }
            static class Outer<T extends CharSequence> {
                class Inner<D extends T> { T[] outerValues; D[] innerValues; }
            }
            static void nestedLengths(Outer<?>.Inner<?> inner) {
                for (CharSequence value : inner.outerValues) System.out.println(value.length());
                for (CharSequence value : inner.innerValues) System.out.println(value.length());
            }
            static void printLengths(Box<?> box) {
                for (CharSequence value : box.values) System.out.println(value.length());
            }
            static void replace(Box<? super String> box) { box.values[0] = "xyz"; }
            interface Path<S extends CharSequence> { S read(); }
            static <S extends CharSequence> S get(Path<S> path) { return path.read(); }
            static void lengths(List<? extends Path<?>> paths) {
                paths.forEach(p -> { CharSequence s = get(p); System.out.println(s.length()); });
            }
            static Object[] all(Class<?> cls) {
                return Objects.requireNonNull(cls.getEnumConstants());
            }
            static boolean has(Class<? extends Enum<?>> cls, String key) {
                return Stream.of(Objects.requireNonNull(cls.getEnumConstants()))
                    .anyMatch(e -> e.name().equals(key));
            }
            static List<CharSequence> clean(List<? extends CharSequence> values) {
                return values.stream().flatMap(m -> Stream.ofNullable(m)).toList();
            }
            public static void main(String[] args) {
                System.out.println(Arrays.toString(all(Flag.class)));
                System.out.println(has(Flag.class, "OFF"));
                System.out.println(has(Flag.class, "OTHER"));
                List<?> any = List.of("abc");
                System.out.println(((String) any.get(0)).length());
                System.out.println(clean(List.of("abc")));
                Path<String> path = () -> "abcd";
                lengths(List.of(path));
                Box<String> box = new Box<>();
                box.values = new String[]{"a", "bb"};
                replace(box);
                printLengths(box);
                Outer<String> outer = new Outer<>();
                Outer<String>.Inner<String> inner = outer.new Inner<String>();
                inner.outerValues = box.values;
                inner.innerValues = new String[]{"nested"};
                nestedLengths(inner);
            }
        }"#,
    );
    let w = Workspace::new("distinct-receiver-captures");
    let file = w.0.join("Invalid.java");
    for source in [
        "import java.util.*; class Invalid { void copy(List<?> xs, List<?> ys) { xs.add(ys.get(0)); } }",
        "class Invalid<T> { T[] xs; void copy(Invalid<?> a, Invalid<?> b) { a.xs[0] = b.xs[0]; } }",
    ] {
        fs::write(&file, source).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{source}");
        }
    }
}

#[test]
fn forward_type_bounds_match_javac_across_classfiles() {
    let w = Workspace::new("forward-type-bounds");
    let api = w.0.join("Api.java");
    let main = w.0.join("Main.java");
    fs::write(
        &api,
        r#"package demo;
        class Api<A extends B, B extends CharSequence> {
            A field;
            Api(A text) { field = text; }
            interface Input<V> { V get(); }
            record Path<T>(T leaf) {}
            static <T extends Input<V>, V> V value(Path<T> path) { return path.leaf().get(); }
            static <X extends Y, Y extends Z, Z extends Number> int number(X x) {
                return x.intValue();
            }
        }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        class Main {
            public static void main(String[] args) throws Exception {
                Api<String,String> api = new Api<>("hello");
                System.out.println(api.field.length());
                System.out.println(Api.class.getDeclaredField("field").getType().getName());
                Api.Path<Api.Input<String>> path = new Api.Path<>(() -> "abc");
                System.out.println(Api.value(path).length());
                System.out.println(Api.number(5));
            }
        }"#,
    )
    .unwrap();
    for (i, (ours_api, ours_main)) in [(false, false), (true, true), (false, true), (true, false)]
        .into_iter()
        .enumerate()
    {
        let out = w.0.join(i.to_string());
        fs::create_dir(&out).unwrap();
        for (ours, file) in [(ours_api, &api), (ours_main, &main)] {
            let mut cmd = if ours {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            } else {
                jdk("javac")
            };
            success(cmd.arg("-cp").arg(&out).arg("-d").arg(&out).arg(file));
        }
        assert_eq!(execute(&out).stdout, b"5\njava.lang.CharSequence\n3\n5\n");
    }
    fs::write(&api, "class Api<A extends B,B extends A> {}").unwrap();
    for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !cmd.arg("-d")
                .arg(&w.0)
                .arg(&api)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn nested_call_uses_the_bound_of_its_target_parameter() {
    compare_program(
        "nested-call-bound",
        r#"package demo;
        import java.util.*;
        import java.util.function.Function;
        class Main {
            static class Token<T> {}
            static <T> T convert(Object value, Token<T> token) {
                System.out.println(token.getClass().getGenericSuperclass().getTypeName());
                return null;
            }
            static <R,V extends R> R wash(V value, Function<String,String> fn) { return value; }
            public static void main(String[] args) {
                Map<String, ?> map = wash(convert("a", new Token<>() {}), s -> s);
                System.out.println(map);
            }
        }"#,
    );
}

#[test]
fn nested_factories_infer_types_from_the_stream_element() {
    compare_program(
        "nested-factories",
        r#"package demo;
        import java.util.*;
        import static java.util.function.Function.identity;
        import static java.util.stream.Collectors.*;
        class Main {
            static Set<String> repeated(List<String> values) {
                return values.stream().collect(groupingBy(identity(), counting()))
                    .entrySet().stream().filter(e -> e.getValue() > 1)
                    .map(Map.Entry::getKey).collect(toSet());
            }
            public static void main(String[] args) {
                System.out.println(repeated(List.of("a", "b", "a")));
                var byLength = List.of("abc", "xyz").stream()
                    .collect(groupingBy(String::length, mapping(identity(), toList())));
                System.out.println(byLength.get(3).get(1).length());
            }
        }"#,
    );
}

#[test]
fn switch_yields_constrain_element_types_in_lambdas() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            enum Kind { A, B, EMPTY }
            record Task(Kind kind) {}
            static Kind key(Kind k) { return k; }
            public static void main(String[] args) {
                var tasks = Arrays.stream(Kind.values()).flatMap(k -> switch (key(k)) {
                    case A -> Stream.of(new Task(k));
                    case B -> { var next = new Task(k); yield Stream.of(next); }
                    case EMPTY -> Stream.empty();
                }).toList();
                System.out.println(tasks.get(0).kind());
                System.out.println(tasks.get(1).kind());
            }
        }"#;
    assert_eq!(compare_program("switch-lambda-yields", src), b"A\nB\n");
}

#[test]
fn standalone_switch_infers_and_converts_each_result() {
    compare_program(
        "standalone-switch",
        r#"package demo;
        class Main {
            static String kind(byte n) { return "byte"; }
            static String kind(int n) { return "int"; }
            static String kind(long n) { return "long"; }
            static void check(int i) {
                var small = switch (i) { case 0 -> (byte)1; default -> 2; };
                System.out.println(kind(small));
                var wide = switch (i) { case 0 -> Integer.valueOf(3); default -> 4L; };
                System.out.println(kind(wide));
                System.out.println(wide);
                var boxed = switch (i) { case 0 -> 5; default -> null; };
                System.out.println(boxed);
                var truth = switch (i) { case 0 -> Boolean.TRUE; default -> false; };
                System.out.println(truth);
                try {
                    throw switch (i) {
                        case 0 -> new IllegalArgumentException("first");
                        default -> new IllegalStateException("second");
                    };
                } catch (RuntimeException e) { System.out.println(e.getMessage()); }
            }
            public static void main(String[] args) { check(0); check(1); }
        }"#,
    );
}

#[test]
fn string_literals_use_jvm_modified_utf8() {
    let source = r#"package demo;
        class Main {
            static String echo(String value) { return value; }
            public static void main(String[] args) {
                String text = echo("Café 🌱\n\"ok\"");
                System.out.println(text);
            }
        }"#;
    assert_eq!(
        compare_program("strings", source),
        "Café 🌱\n\"ok\"\n".as_bytes()
    );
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
fn read_class_signatures_from_a_directory_and_a_jar() {
    let workspace = Workspace::new("classpath");
    let api = workspace.0.join("Api.java");
    fs::write(
        &api,
        r#"package lib;
        public interface Api {
            String TEXT = "Café 🌱";
            int score(int n);
            static Api instance() { return n -> 2*n; }
            static int count(String... values) { return values.length; }
            static int select(String s) { return s.length(); }
            static int select(int x) { return x + 1; }
        }"#,
    )
    .unwrap();
    let lib = workspace.0.join("lib");
    fs::create_dir(&lib).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&lib)
            .arg(&api),
    );
    let jar = workspace.0.join("lib.jar");
    success(jdk("jar").arg("cf").arg(&jar).arg("-C").arg(&lib).arg("."));
    let main = workspace.0.join("Main.java");
    fs::write(
        &main,
        r#"package demo; import lib.Api;
        class Main {
            public static void main(String[] args) {
                Api api = Api.instance();
                System.out.println(Api.TEXT);
                System.out.println(api.score(Api.select(3)));
                System.out.println(Api.select("abc"));
                System.out.println(Api.count());
                System.out.println(Api.count(args));
            }
        }"#,
    )
    .unwrap();
    let out = workspace.0.join("classes");
    for cp in [&lib, &jar] {
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-cp")
                .arg(cp)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        let runtime = env::join_paths([&out, cp]).unwrap();
        let result = success(
            jdk("java")
                .arg("-Xverify:all")
                .arg("-cp")
                .arg(runtime)
                .arg("demo.Main"),
        );
        assert_eq!(result.stdout, "Café 🌱\n8\n3\n0\n0\n".as_bytes());
    }
}

#[test]
fn classpath_shadowing_preserves_directory_and_archive_order() {
    let workspace = Workspace::new("classpath-order");
    let source = workspace.0.join("Choice.java");
    let extra = workspace.0.join("Extra.java");
    let client = workspace.0.join("Main.java");
    fs::write(
        &extra,
        "package lib; public class Extra { public static final String ID = \"!\"; }",
    )
    .unwrap();
    fs::write(&client, "package demo; import lib.*; class Main { public static void main(String[] args) { System.out.println(Choice.ID + Extra.ID); } }").unwrap();

    let mut paths = Vec::new();
    for id in ["directory", "first", "second"] {
        fs::write(
            &source,
            format!(
                "package lib; public class Choice {{ public static final String ID = \"{id}\"; }}"
            ),
        )
        .unwrap();
        let classes = workspace.0.join(id);
        let mut javac = jdk("javac");
        javac.arg("-d").arg(&classes).arg(&source);
        if id == "second" {
            javac.arg(&extra);
        }
        success(&mut javac);
        if id == "directory" {
            paths.push(classes);
        } else {
            let jar = classes.with_extension("jar");
            let mut pack = jdk("jar");
            pack.current_dir(&classes)
                .arg("cf")
                .arg(&jar)
                .arg("lib/Choice.class");
            if id == "second" {
                pack.arg("lib/Extra.class");
            }
            success(&mut pack);
            paths.push(jar);
        }
    }

    let out = workspace.0.join("out");
    for (order, expected) in [
        ([0, 1, 2], "directory"),
        ([1, 0, 2], "first"),
        ([2, 1, 0], "second"),
    ] {
        let cp = env::join_paths(order.map(|i| &paths[i])).unwrap();
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-cp")
                .arg(cp)
                .arg("-d")
                .arg(&out)
                .arg(&client),
        );
        assert_eq!(execute(&out).stdout, format!("{expected}!\n").as_bytes());
    }
}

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
fn generic_field_and_return_type_match_the_javac_client() {
    let workspace = Workspace::new("generics");
    let lib = workspace.0.join("lib");
    fs::create_dir(&lib).unwrap();
    let mut declarations = vec![];
    for (name, body) in [
        ("Box", "class Box<T> {}"),
        ("Child", "class Child<T> extends Box<T> {}"),
    ] {
        let path = workspace.0.join(format!("{name}.java"));
        fs::write(&path, format!("package api; public {body}")).unwrap();
        declarations.push(path);
    }
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&lib)
            .args(declarations),
    );
    let holder = workspace.0.join("Holder.java");
    fs::write(
        &holder,
        r#"package app;
        import api.Box; import api.Child;
        public class Holder {
            public Box<String> box;
            public Box<String> get() {
                if (box == null) { box = new Child<>(); }
                return box;
            }
        }"#,
    )
    .unwrap();
    let out = workspace.0.join("out");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-cp")
            .arg(&lib)
            .arg("-d")
            .arg(&out)
            .arg(holder),
    );
    let cp = env::join_paths([&lib, &out]).unwrap();
    let client = workspace.0.join("Client.java");
    fs::write(
        &client,
        r#"import app.Holder; import api.Box;
        class Client {
            public static void main(String[] args) throws Exception {
                Holder h = new Holder();
                Box<String> b = h.get();
                System.out.println(b == h.get());
                System.out.println(Holder.class.getField("box").getGenericType());
                System.out.println(Holder.class.getMethod("get").getGenericReturnType());
            }
        }"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-Xlint:unchecked", "-Werror", "-cp"])
            .arg(&cp)
            .arg("-d")
            .arg(&out)
            .arg(client),
    );
    assert_eq!(
        success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(cp)
                .arg("Client")
        )
        .stdout,
        b"true\napi.Box<java.lang.String>\napi.Box<java.lang.String>\n"
    );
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
fn enhanced_for_converts_array_and_iterable_elements() {
    let src = r#"package demo; import java.util.*;
        class Main {
            public static void main(String[] args) {
                Integer[] boxed = {1, 2};
                int[] ints = {3};
                for (long v : boxed) System.out.println(v);
                for (Integer v : ints) System.out.println(v.intValue());
                List<Integer> list = Arrays.asList(4, null);
                try {
                    for (long v : list) System.out.println(v);
                } catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#;
    assert_eq!(
        compare_program("foreach-unboxing", src),
        b"1\n2\n3\n4\nnull\n"
    );
}

#[test]
fn generic_array_overloads_preserve_fixed_arity_specificity() {
    let src = r#"package demo;
        import java.util.Set;
        import java.util.stream.Stream;
        class Main {
            static <T> String pick(T value) { return "scalar"; }
            static <T> String pick(T... values) { return "array"; }
            public static void main(String[] args) {
                String[] words = {"a", "b"};
                System.out.println(pick(words));
                System.out.println(pick(1));
                System.out.println(pick(new int[]{1}));
                System.out.println(Set.of(words).size());
                System.out.println(Stream.of(words).count());
            }
        }"#;
    assert_eq!(
        compare_program("generic-array-overloads", src),
        b"array\nscalar\nscalar\n2\n2\n"
    );
}

#[test]
fn conditional_values_promote_before_boxing_and_preserve_branch_order() {
    let src = r#"package demo;
        class Main {
            long n;
            Main(boolean b, Integer v) { this(b ? v : 0, later()); }
            Main(int v, int w) { n = v + w; }
            static int later() { System.out.println("later"); return 3; }
            static String select(byte n) { return "byte"; }
            static String select(int n) { return "int"; }
            static boolean yes() { return true; }
            public static void main(String[] args) {
                var s = yes() ? null : "test";
                System.out.println(s == null);
                Number n = yes() ? 4 : 9L;
                System.out.println(n.getClass().getSimpleName());
                var small = yes() ? 2 : (byte)7;
                System.out.println(select(small));
                Integer missing = null;
                try { Object val = yes() ? missing : 1; }
                catch (NullPointerException e) { System.out.println("null"); }
                try { new Main(true, null); }
                catch (NullPointerException e) { System.out.println("null"); }
                System.out.println(new Main(false, null).n);
                Integer seven = 7;
                System.out.println("value=" + (yes() ? seven : "none"));
            }
        }"#;
    assert_eq!(
        compare_program("conditional-promotion", src),
        b"true\nLong\nbyte\nnull\nnull\nlater\n3\nvalue=7\n"
    );
}

#[test]
fn method_references_pack_varargs_and_capture_the_receiver_once() {
    let src = r#"package demo;
        import java.util.function.*;
        class Main {
            interface Join { String join(String... items); }
            static class Words implements Join {
                int count;
                Words(String... items) { count = items.length; }
                public String join(String... items) { return count + ":" + items.length; }
            }
            static Join get() { System.out.println("get"); return new Words("x"); }
            static long total(long first, long... rest) {
                for (long n : rest) first += n;
                return first;
            }
            static String choose(String a) { return "fixed"; }
            static String choose(String... a) { return "array"; }
            public static void main(String[] args) {
                java.util.List<String[]> rows = java.util.List.<String[]>of(new String[]{"first", "second"});
                System.out.println(rows.stream().map(java.util.List::of).map(l -> l.get(1)).toList());
                LongBinaryOperator sum = Main::total;
                BiFunction<String, String, Words> factory = Words::new;
                Supplier<String> bound = get()::join;
                BiFunction<Join, String, String> unbound = Join::join;
                Function<String, String> fixed = Main::choose;
                Function<String[], String> array = Main::choose;
                System.out.println(sum.applyAsLong(5L, 7L));
                System.out.println(bound.get());
                System.out.println(unbound.apply(factory.apply("a", "b"), "x"));
                System.out.println(fixed.apply("x") + array.apply(new String[0]));
            }
        }"#;
    assert_eq!(
        compare_program("varargs-method-refs", src),
        b"[second]\nget\n12\n1:0\n2:1\nfixedarray\n"
    );
}

#[test]
fn exact_method_references_infer_chained_comparator_types() {
    let src = r#"package demo; import java.util.*;
        class Main {
            record Item(String name, int rank) {}
            public static void main(String[] args) {
                var list = new ArrayList<>(List.of(new Item("b",1), new Item("a",2), new Item("a",3)));
                list.sort(Comparator.comparing(Item::name).thenComparing(Item::rank).reversed());
                for (Item item : list) System.out.println(item.rank());
                list.sort(Comparator.comparing(Item::rank, Integer::compareTo).reversed());
                System.out.println(list.get(0).name());
            }
        }"#;
    assert_eq!(
        compare_program("chain-comparator-types", src),
        b"1\n3\n2\na\n"
    );
}

#[test]
fn instance_constants_keep_java_client_and_receiver_semantics() {
    let w = Workspace::new("instance-constants");
    let settings = w.0.join("Settings.java");
    let main = w.0.join("Main.java");
    fs::write(
        &settings,
        r#"package demo;
        public class Settings {
            public final String first = BASE;
            public static final String BASE = "item";
            public final String label = first + "7";
            public final int key = 7;
            public final long dynamic = flag() ? 9L : 10L;
            static boolean flag() { return true; }
        }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        class Main extends Settings {
            static Main missing() { System.out.println("receiver"); return null; }
            String find(int n) { switch(n) { case key: return label; default: return "missing"; } }
            public static void main(String[] args) {
                Main s = new Main();
                System.out.println(s.find(7));
                System.out.println(s.dynamic);
                try { System.out.println(missing().label); }
                catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#,
    )
    .unwrap();
    let ours = w.0.join("ours");
    let reference = w.0.join("reference");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&ours)
            .arg(&settings),
    );
    success(
        jdk("javac")
            .arg("-d")
            .arg(&reference)
            .arg(&settings)
            .arg(&main),
    );
    success(
        jdk("javac")
            .arg("-cp")
            .arg(&ours)
            .arg("-d")
            .arg(&ours)
            .arg(&main),
    );
    let expected = execute(&reference).stdout;
    assert_eq!(expected, b"item7\n9\nreceiver\nnull\n");
    assert_eq!(execute(&ours).stdout, expected);
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-cp")
            .arg(&ours)
            .arg("-d")
            .arg(&ours)
            .arg(&main),
    );
    assert_eq!(execute(&ours).stdout, expected);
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
fn enhanced_for_checks_empty_and_nonempty_arrays() {
    let s = r#"package demo; public class Main {
        public static void main(String[] args) {
            int count = 0;
            for (String arg: args) { count = count + 1; System.out.println(arg); }
            System.out.println(count);
            if (count == 2) throw new IllegalArgumentException("two");
        }
    }"#;
    let w = Workspace::new("foreach");
    let src = w.0.join("Main.java");
    fs::write(&src, s).unwrap();
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&w.0)
            .arg(src),
    );
    for args in [vec![], vec!["a"], vec!["a", "b"]] {
        let r = jdk("java")
            .args(["-Xverify:all", "-cp"])
            .arg(&w.0)
            .arg("demo.Main")
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(r.status.success(), args.len() != 2);
        if args.len() == 2 {
            assert!(String::from_utf8_lossy(&r.stderr).contains("IllegalArgumentException: two"));
        }
        let expected = [args.join("\n"), args.len().to_string()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        assert_eq!(r.stdout, expected.as_bytes());
    }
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
    assert!(String::from_utf8_lossy(&error.stderr).contains("must implement"));
}

#[test]
fn wildcard_imports_resolve_source_and_platform_types() {
    let w = Workspace::new("wildcard");
    let main = w.0.join("Main.java");
    let dep = w.0.join("Value.java");
    fs::write(
        &dep,
        "package lib; public class Value { public static int n() { return 7; } }",
    )
    .unwrap();
    fs::write(&main, "package demo; import java.io.*; import lib.*; public class Main { File f; Value v; public static void main(String[] args) { System.out.println(Value.n()); } }").unwrap();
    let out = w.0.join("classes");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ravac"));
    cmd.arg("-d").arg(&out).arg(&main).arg(&dep);
    success(&mut cmd);
    assert_eq!(execute(&out).stdout, b"7\n");
    fs::write(
        &main,
        "package demo; import java.util.*; import java.sql.*; public class Main { Date d; }",
    )
    .unwrap();
    let error = cmd.output().unwrap();
    assert!(!error.status.success());
    assert!(String::from_utf8_lossy(&error.stderr).contains("reference to Date is ambiguous"));
}

#[test]
fn inexact_varargs_calls_and_warning_limits_match_javac() {
    let w = Workspace::new("inexact-varargs");
    fs::write(
        w.0.join("Main.java"),
        r#"class Base { Base(Object... xs) {} }
class Main extends Base {
    Main(String[] xs) { super(xs); }
    Main() { this(new String[1]); }
    static Object[] collect(int n, Object... xs) { return xs; }
    static <T> T[] generic(T... xs) { return xs; }
    static <N extends Number> N[] numbers(N... xs) { return xs; }
    static Object[] bounded() { return numbers(null); }
    static Integer[] narrowed() { return numbers(null); }
    public static void main(String[] xs) {
        System.out.println(collect(xs.length == 0 ? 1 : 0, (xs)) == xs);
        System.out.println(collect(0, new int[2]).length);
        System.out.println(collect(0, xs.length == 0 ? xs : null) == xs);
        System.out.println(generic(null) == null);
        new Main();
    }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Other.java"),
        "class Other { void m(java.util.List raw) { raw.add(1); Main.collect(0, null); } }",
    )
    .unwrap();
    for flags in [
        &[][..],
        &["-Werror"],
        &["-Werror", "-nowarn"],
        &["-nowarn", "-Xlint:unchecked", "-Xmaxwarns", "1"],
        &["-Xlint:unchecked", "-Xmaxwarns", "2"],
    ] {
        let mut reference = None;
        for (out, mut compiler) in [
            ("javac", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            fs::create_dir_all(w.0.join(out)).unwrap();
            let result = compiler
                .current_dir(&w.0)
                .args(["-d", out, "-XDrawDiagnostics"])
                .args(flags)
                .args(["Main.java", "Other.java"])
                .output()
                .unwrap();
            let diagnostics = (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            );
            if let Some(expected) = &reference {
                assert_eq!(&diagnostics, expected, "{flags:?}");
            } else {
                reference = Some(diagnostics);
            }
            if flags.is_empty() {
                assert!(result.status.success());
                let run = success(jdk("java").current_dir(&w.0).args([
                    "-Xverify:all",
                    "-cp",
                    out,
                    "Main",
                ]));
                assert_eq!(run.stdout, b"true\n1\ntrue\ntrue\n");
            }
        }
    }
}

#[test]
fn varargs_check_access_to_the_array_element_after_inference() {
    let w = Workspace::new("varargs-access");
    fs::write(
        w.0.join("Api.java"),
        r#"package lib;
public class Api<T> {
    private static class Hidden {}
    public static class Sub extends Hidden {}
    public Api(Hidden... xs) {}
    public static Sub sub() { return new Sub(); }
    public static Hidden[] array() { return new Hidden[3]; }
    public static int size(Hidden... xs) { return xs.length; }
    public static void mixed(long n, Hidden... xs) {}
    @SafeVarargs public static <U extends Hidden> U[] bounded(U... xs) { return xs; }
    @SafeVarargs public static int count(java.util.List<Hidden>... xs) { return xs.length; }
}"#,
    )
    .unwrap();
    fs::write(w.0.join("Good.java"), r#"import lib.Api;
class Good {
    public static void main(String[] args) {
        System.out.println(Api.size(Api.array()));
        System.out.println(Api.bounded(Api.sub(), Api.sub()).getClass().getComponentType() == Api.Sub.class);
        System.out.println(Api.count());
    }
}"#).unwrap();
    fs::write(
        w.0.join("Bad.java"),
        r#"import lib.Api;
class Bad {
    void f(boolean b) {
        Api.mixed(b ? 1 : 2, Api.sub());
        Api.bounded(null, null);
        new Api<String>();
        new Api < > () {};
    }
}"#,
    )
    .unwrap();
    fs::create_dir(w.0.join("lib-classes")).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "lib-classes", "Api.java"]),
    );
    for binary in [false, true] {
        let dependencies: &[&str] = if binary {
            &["-cp", "lib-classes"]
        } else {
            &["Api.java"]
        };
        let mut expected = None;
        for (out, mut compiler) in [
            ("jdk", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(format!("{out}-{binary}"));
            fs::create_dir(&out).unwrap();
            compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d"])
                .arg(&out)
                .args(dependencies);
            success(compiler.arg("Good.java"));
            let cp = env::join_paths([out, w.0.join("lib-classes")]).unwrap();
            let run = success(
                jdk("java")
                    .arg("-Xverify:all")
                    .arg("-cp")
                    .arg(cp)
                    .arg("Good"),
            );
            assert_eq!(run.stdout, b"3\ntrue\n0\n");
            let result = compiler.arg("Bad.java").output().unwrap();
            assert!(!result.status.success());
            let message = String::from_utf8(result.stderr).unwrap();
            assert_eq!(
                message
                    .matches("compiler.misc.inaccessible.varargs.type")
                    .count(),
                4
            );
            if let Some(reference) = &expected {
                assert_eq!(&message, reference);
            } else {
                expected = Some(message);
            }
        }
    }
}

#[test]
fn varargs_errors_and_warning_counts_match_javac() {
    let w = Workspace::new("varargs-errors");
    for (source, flags) in [
        (
            "class C { void m(int... x[], int y) {} void n(long a,) {} }",
            &[][..],
        ),
        ("record C(int... a, int b[]) {}", &[]),
        (
            "class C { C(Object... xs) {} C(String s, String... xs) {} C(Integer i, Integer... xs) {} void f() { new C(null, null); } }",
            &[],
        ),
        (
            r#"class C { void f(Object... args) {} void g() { f(null); f(null); int x = ""; int y = ""; } }"#,
            &["-Xmaxerrs", "1", "-Xmaxwarns", "1"],
        ),
    ] {
        fs::write(w.0.join("C.java"), source).unwrap();
        let diagnostics = |mut cmd: Command| {
            let result = cmd
                .current_dir(&w.0)
                .arg("-XDrawDiagnostics")
                .args(flags)
                .arg("C.java")
                .output()
                .unwrap();
            assert!(!result.status.success(), "{source}");
            String::from_utf8(result.stderr).unwrap()
        };
        assert_eq!(
            diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            diagnostics(jdk("javac")),
            "{source}"
        );
    }
}

#[test]
fn varargs_preserve_overload_order_and_array_arguments() {
    let source = r#"package demo; public class Main {
        static int counter;
        static int next() { counter = counter + 1; return counter; }
        static int sum(int... values) {
            int total = 0;
            for (int n : values) total = total * 10 + n;
            return total;
        }
        static int choose(String one) { return 1; }
        static int choose(String... strings) { return 2; }
        static int choose(Object... objects) { return 3; }
        static int count(Object... values) {
            int n = 0;
            for (Object value : values) n = n + 1;
            return n;
        }
        public static void main(String[] args) {
            System.out.println(sum(next(), next(), next()));
            System.out.println(sum());
            System.out.println(choose("one"));
            System.out.println(choose("one", "two"));
            System.out.println(choose());
            System.out.println(count(args));
        }
    }"#;
    assert_eq!(compare_program("varargs", source), b"123\n0\n1\n2\n2\n0\n");
}

#[test]
fn long_chains_of_string_literals_fold_without_recursion() {
    let literals = r#""ab"+"#.repeat(16_000);
    let source = format!(
        r#"package demo;
        class Main {{
            static final String text = {literals}"x";
            public static void main(String[] args) {{
                System.out.println(text.length());
                System.out.println(text.substring(31998));
            }}
        }}"#
    );
    assert_eq!(compare_program("deep-concat", &source), b"32001\nabx\n");
}

#[test]
fn string_addition_matches_javac_for_constants_and_runtime_operands() {
    let s = r#"package demo; public class Main {
        static int n;
        public String toString() { return "obj" + n; }
        static String bump() { n = n + 1; return "x"; }
        public static void main(String[] args) {
            String v = "";
            if (v + "" == "") System.out.println("interned");
            if ("num" + (2 * 4) == "num8") System.out.println("constant");
            System.out.println(new Main() + bump());
            System.out.println(true + v + 3 + null);
            boolean b = n == 1;
            System.out.println((b ? new Main() : "unused") + bump());
            System.out.println(bump() + (b ? "ok" : new Main()));
            System.out.println((b ? 7 : 1.5) + v);
        }
    }"#;
    assert_eq!(
        compare_program("concat", s),
        b"constant\nobj0x\ntrue3null\nobj1x\nxok\n7.0\n"
    );
}

#[test]
fn concat_modes_preserve_order_and_fit_factory_limits() {
    let w = Workspace::new("concat-modes");
    let terms = "+ n".repeat(205);
    let source = r#"package demo;
class Main {
    static String wide(long n) { return "x" WIDE; }
    static String reference(StringBuilder b) { return "" + b + b.append("b"); }
    public static void main(String[] args) {
        StringBuilder b = new StringBuilder("a");
        System.out.println(reference(b));
        Object x = b;
        x += "" + b.append("c");
        System.out.println(x);
        System.out.println(wide(3).length());
        String s = "s";
        System.out.println(("" + s) == s);
        System.out.println("\001" + s + (s.isEmpty() ? 3 : 4) + "\002" + (char[])null);
    }
}"#
    .replace("WIDE", &terms);
    fs::write(w.0.join("Main.java"), source).unwrap();
    for (release, mode, bootstrap) in [
        ("8", None, None),
        ("21", Some("inline"), None),
        ("21", Some("indy"), Some("makeConcat")),
        (
            "21",
            Some("indyWithConstants"),
            Some("makeConcatWithConstants"),
        ),
        ("21", None, Some("makeConcatWithConstants")),
    ] {
        for (name, mut cc) in [
            ("ours", Command::new(env!("CARGO_BIN_EXE_ravac"))),
            ("jdk", jdk("javac")),
        ] {
            let out = w.0.join(name);
            fs::create_dir_all(&out).unwrap();
            if let Some(mode) = mode {
                cc.arg(format!("-XDstringConcat={mode}"));
            }
            success(
                cc.current_dir(&w.0)
                    .args(["--release", release, "-Xlint:-options", "-d"])
                    .arg(&out)
                    .arg("Main.java"),
            );
            assert_eq!(
                execute(&out).stdout,
                b"aab\nababc\n206\nfalse\n\x01s4\x02null\n"
            );
            let dump = success(jdk("javap").arg("-v").arg(out.join("demo/Main.class")));
            let dump = String::from_utf8(dump.stdout).unwrap();
            if let Some(bootstrap) = bootstrap {
                assert!(
                    dump.contains(&format!("StringConcatFactory.{bootstrap}:")),
                    "{release} {mode:?}"
                );
            } else {
                assert!(!dump.contains("StringConcatFactory"), "{release} {mode:?}");
            }
        }
    }
}

#[test]
fn typed_handlers_match_javac_on_normal_throw_and_rethrow_paths() {
    let s = r#"package demo;
        import java.io.IOException;
        import java.io.FileNotFoundException;
        public class Main {
            static int mayThrow(int n) throws IOException {
                if (n == 0) throw new FileNotFoundException("file");
                if (n == 1) throw new IOException("io");
                return n;
            }
            static int run(int n) {
                try {
                    try {
                        return mayThrow(n);
                    } catch (FileNotFoundException e) {
                        System.out.println(e.getMessage());
                        throw e;
                    } catch (IOException e) {
                        System.out.println(e.getMessage());
                    }
                    return 7;
                } catch (IOException e) {
                    return 8;
                }
            }
            public static void main(String[] args) {
                System.out.println(run(0));
                System.out.println(run(1));
                System.out.println(run(2));
            }
        }"#;
    assert_eq!(compare_program("catch", s), b"file\n8\nio\n7\n2\n");
}

#[test]
fn blank_final_field_can_be_initialized_in_a_returning_catch() {
    let source = r#"package demo; public class Main {
        final int value;
        Main(String name) {
            try { Class.forName(name); }
            catch (ClassNotFoundException e) { value = 7; return; }
            value = 11;
        }
        public static void main(String[] args) {
            System.out.println(new Main("java.lang.String").value);
            System.out.println(new Main("demo.Missing").value);
        }
    }"#;
    assert_eq!(compare_program("blank-final-catch", source), b"11\n7\n");
}

#[test]
fn blank_final_lambda_writes_on_impossible_paths() {
    let source = r#"package demo; class Main {
        final int value;
        static final int counter;
        static {
            Runnable r = () -> { if (false) counter++; };
            r.run();
            counter = 7;
        }
        Main() {
            Runnable r = () -> { if (false) this.value = 99; };
            r.run();
            Runnable loops = () -> { if (true) do { return; } while (true); this.value++; };
            loops.run();
            value = 11;
        }
        public static void main(String[] args) {
            System.out.println(new Main().value + counter);
        }
    }"#;
    assert_eq!(compare_program("blank-final-lambda", source), b"18\n");
}

#[test]
fn blank_static_finals_are_assigned_on_every_path() {
    let s = r#"package demo; public class Main {
        static final int result;
        static int seed = seed();
        static int seed() { return 6; }
        static { int x = seed + 2; if (seed == 6) result = x; else result = 9; }
        static int snapshot = result;
        public static void main(String[] args) { System.out.println(snapshot); }
    }"#;
    assert_eq!(compare_program("static-block", s), b"8\n");
    let w = Workspace::new("invalid-static");
    let file = w.0.join("A.java");
    for body in [
        "",
        "if (cond()) f = 1;",
        "if (cond()) f = 1; f = 2;",
        "try { f = 1; } catch (RuntimeException e) { f = 2; }",
        "f = f;",
        "return;",
    ] {
        fs::write(&file, format!("class A {{ static final int f; static boolean cond() {{ return true; }} static {{ {body} }} }}")).unwrap();
        let status = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&w.0)
            .arg(&file)
            .output()
            .unwrap();
        assert!(!status.status.success(), "{body}");
    }
}

#[test]
fn javac_inlines_ravac_constants_without_initializing_the_owner() {
    let w = Workspace::new("constant-fields");
    let a = w.0.join("A.java");
    let b = w.0.join("B.java");
    let main = w.0.join("Client.java");
    fs::write(
        &a,
        r#"public class A {
        public static final int VALUE = B.BASE + 2;
        public static final boolean ON = true;
        public static final String LABEL = "item" + VALUE;
        public static final String DYNAMIC = build();
        static String build() { System.out.println("init"); return LABEL; }
    }"#,
    )
    .unwrap();
    fs::write(&b, "public class B { public static final int BASE = 5; }").unwrap();
    let out = w.0.join("classes");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&out)
            .arg(&a)
            .arg(&b),
    );
    fs::write(
        &main,
        r#"public class Client { public static void main(String[] args) {
        switch(7) { case A.VALUE: System.out.println(A.ON + ":" + A.LABEL); }
        System.out.println(A.DYNAMIC);
    } }"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .arg("-cp")
            .arg(&out)
            .arg("-d")
            .arg(&out)
            .arg(main),
    );
    assert_eq!(
        success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&out)
                .arg("Client")
        )
        .stdout,
        b"true:item7\ninit\nitem7\n"
    );
    fs::write(
        &a,
        "class A { static final int F = G; static final int G = 7; }",
    )
    .unwrap();
    let error = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .arg("-d")
        .arg(&out)
        .arg(a)
        .output()
        .unwrap();
    assert!(!error.status.success());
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
fn long_arithmetic_and_calls_preserve_two_slot_values() {
    let source = r#"package demo; public class Main {
        static final long OFFSET = 5000000000L + 1;
        long n;
        Main(long n) { this.n = n; }
        static long sum(int start, long... values) {
            long total = start;
            for (long n : values) total = total + n;
            return total;
        }
        static long f(long a, int b, long c) { return a * b - c; }
        public static void main(String[] args) {
            Main m = new Main(OFFSET);
            System.out.println(sum(2, 3, m.n, -4L));
            long x = f(5, 4, 9);
            System.out.println(2 + x + " items");
            if (x > args.length) System.out.println(x % 4);
            sum(0, 1);
        }
    }"#;
    assert_eq!(
        compare_program("long", source),
        b"5000000002\n13 items\n3\n"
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
fn folded_branches_preserve_effects_handlers_and_local_ranges() {
    let w = Workspace::new("folded-branches");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
        public class Main {
            static int calls;
            static boolean mark(boolean b) { calls++; return b; }
            static int straight() {
                if (null == "") return 100;
                return ((2 > 1) && (null == null)) ? 7 : 0;
            }
            static int test(boolean flag, Object o) {
                @A String never;
                if (false) never = "dead";
                @A String text;
                if (flag) text = "one"; else text = "two";
                int n = text.length();
                try {
                    if (false) throw new RuntimeException();
                } catch (@A RuntimeException unused) { return -1; }
                try {
                    if (mark(flag) && true) n += ((@A String)o).length();
                } catch (@A ClassCastException expected) { n += 10; }
                finally { n += 5; }
                return n;
            }
            public static void main(String[] args) {
                System.out.println(straight() + ":" + test(false,"") + ":" + test(true,"hi")
                    + ":" + test(true,new Object()) + ":" + calls);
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
        success(compiler.args(["-g", "-d"]).arg(&out).arg(&file));
        assert_eq!(execute(&out).stdout, b"7:8:10:18:3\n");
        let dump = String::from_utf8(
            success(
                jdk("javap")
                    .args(["-v", "-p", "-cp"])
                    .arg(&out)
                    .arg("demo.Main"),
            )
            .stdout,
        )
        .unwrap();
        let straight = dump
            .split("static int straight();")
            .nth(1)
            .unwrap()
            .split("static int test(")
            .next()
            .unwrap();
        assert!(
            !straight.contains(": if") && !straight.contains(": goto"),
            "{straight}"
        );
        let ranges: Vec<_> = dump
            .lines()
            .filter(|l| l.contains("LOCAL_VARIABLE,"))
            .collect();
        assert_eq!(ranges.len(), 1, "{dump}");
        assert!(ranges[0].contains("; start_pc="), "{ranges:?}");
        assert_eq!(
            dump.matches("EXCEPTION_PARAMETER, exception_index=0")
                .count(),
            1,
            "{dump}"
        );
        assert_eq!(dump.matches("CAST, offset=").count(), 1, "{dump}");
    }
}

#[test]
fn local_constants_in_switches_and_captured_scopes() {
    let output = compare_program(
        "local-constants",
        r#"package demo;
import java.util.function.Supplier;
class Main {
    static final int K = 77;
    static String build(boolean flag) {
        final var a = "q";
        final String b = a + "w";
        final short n = 3;
        final Byte boxed = n;
        final byte small = n;
        final char c = (byte) 65;
        final int shift = 1 << small;
        int answer = switch ("qw") { case b -> shift; default -> 0; };
        Supplier<String> f = () -> a + b;
        Runnable r = new Runnable() {
            public void run() {
                if (("q" + b) != "qqw") throw new AssertionError();
                switch (answer) { case shift: break; default: throw new AssertionError(); }
            }
        };
        r.run();
        int other;
        { final int K = 13; other = switch (13) { case K -> 1; default -> 2; }; }
        { int K = flag ? 4 : 0; other += K; }
        return (f.get() == "qqw") + ":" + (b == "qw") + ":" + answer + ":" + c + ":"
            + boxed + ":" + other + ":" + K + ":" + r.getClass().getDeclaredFields().length
            + ":" + f.getClass().getDeclaredFields().length;
    }
    public static void main(String[] args) { System.out.println(build(true)); }
}"#,
    );
    assert_eq!(output, b"true:true:8:A:3:5:77:1:0\n");
}

#[test]
fn conditional_case_labels_and_guards_match_javac() {
    let output = compare_program(
        "conditional-case-labels",
        r#"package demo;
class Main {
    static final int N = 1;
    static final String KEY = "key";
    static int number(String input) {
        final boolean on = true;
        return switch (input) {
            case N < 2 ? (String) "yes" : (String) KEY -> 1;
            case N < 0 ? N > N ? "never" : "unused" : on ? KEY : "no" -> 2;
            default -> 3;
        };
    }
    static int guarded(Object o, boolean flag) {
        switch (o) {
            case String s when flag ? s.isEmpty() : flag: return 4;
            default: return 5;
        }
    }
    public static void main(String[] args) {
        System.out.println(number("yes") + ":" + number("key") + ":" + number("no"));
        System.out.println(guarded("", true) + ":" + guarded("", false));
    }
}"#,
    );
    assert_eq!(output, b"1:2:3\n4:5\n");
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
fn guarded_pattern_and_qualified_enum_constants_cover_sealed_selector() {
    let output = compare_program(
        "qualified-enum-switch",
        r#"package demo;
class Main {
    sealed interface I permits Left, Right {}
    enum Left implements I { A, B }
    enum Right implements I { A }
    static int f(I i, boolean flag) {
        return switch (i) {
            case Left l when flag -> 1;
            case Left.A -> 2;
            case Left.B -> 3;
            case Right.A -> 4;
            case null -> 5;
        };
    }
    public static void main(String[] args) {
        System.out.println(f(Left.A,true) + ":" + f(Left.A,false) + ":" + f(Left.B,false)
            + ":" + f(Right.A,true) + ":" + f(null,true));
    }
}"#,
    );
    assert_eq!(output, b"1:2:3:4:5\n");
}

#[test]
fn constant_case_errors_match_javac() {
    let w = Workspace::new("constant-case-errors");
    let file = w.0.join("Bad.java");
    for (release, method) in [
        ("17", "void f(E e) { switch(e) { case E.A: break; } }"),
        (
            "21",
            "void f(Object o) { switch(o) { case E e -> {} case E.A -> {} default -> {} } }",
        ),
        (
            "21",
            "void f(String s) { switch(s) { case String v -> {} case \"x\" -> {} } }",
        ),
        (
            "21",
            "void f(int i) { final Integer k=3; switch(i) { case k: break; } }",
        ),
        (
            "21",
            "void f(int i) { final int k; k=3; switch(i) { case k: break; } }",
        ),
        (
            "21",
            "void f(String s) { var a=\"a\"; final String b=a+\"b\"; switch(s) { case b: break; } }",
        ),
        (
            "21",
            "void f(E e) { switch(e) { case A: break; case E.A: break; } }",
        ),
    ] {
        fs::write(&file, format!("class Bad {{ enum E {{ A,B }} {method} }}")).unwrap();
        let run = |mut cc: Command| {
            cc.args(["--release", release, "-XDrawDiagnostics"])
                .arg(&file)
                .output()
                .unwrap()
        };
        let reference = run(jdk("javac"));
        let ours = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert!(
            !reference.status.success() && !ours.status.success(),
            "{method}"
        );
        assert_eq!(
            String::from_utf8_lossy(&ours.stderr),
            String::from_utf8_lossy(&reference.stderr),
            "{method}"
        );
    }
}

#[test]
fn flow_diagnostics_distinguish_java_constants_from_known_runtime_values() {
    let w = Workspace::new("constant-flow-errors");
    let file = w.0.join("Bad.java");
    for method in [
        "int f() { if (true) return 1; }",
        "void f() { while(2 < 1) {} }",
        "void f() { for(;false;) ; }",
        "void f() { return; final int unused = 3; }",
        "int f() { int n; if (null == null) n=1; return n; }",
        "void f() { if(false) throw new java.io.IOException(); }",
    ] {
        fs::write(&file, format!("class Bad {{ {method} }}")).unwrap();
        let run = |mut cc: Command| cc.arg("-XDrawDiagnostics").arg(&file).output().unwrap();
        let reference = run(jdk("javac"));
        let ours = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert!(
            !reference.status.success() && !ours.status.success(),
            "{method}"
        );
        assert_eq!(
            String::from_utf8_lossy(&ours.stderr),
            String::from_utf8_lossy(&reference.stderr),
            "{method}"
        );
    }
}

#[test]
fn oversized_dead_arm_is_checked_before_compaction() {
    let w = Workspace::new("long-dead-branch");
    let file = w.0.join("Main.java");
    let head =
        "package demo; class Main { public static void main(String[] args) { int n=3; if(false) {";
    let body = "n++;".repeat(9000);
    let tail = "} System.out.println(n); } }";
    fs::write(&file, format!("{head}{body}{tail}")).unwrap();
    let mut compiler = Command::new(env!("CARGO_BIN_EXE_ravac"));
    compiler.arg("-d").arg(&w.0).arg(&file);
    success(&mut compiler);
    assert_eq!(execute(&w.0).stdout, b"3\n");
    fs::write(&file, format!("{head}{body} n = true; {tail}")).unwrap();
    assert!(!compiler.output().unwrap().status.success());
}

#[test]
fn boolean_conditions_short_circuit_left_to_right() {
    let src = r#"package demo; public class Main {
        static boolean mark(int n, boolean value) { System.out.println(n); return value; }
        public static void main(String[] args) {
            if (mark(1,false) && mark(2,true) || !mark(3,false)) System.out.println(4);
            if (!(mark(5,true) || mark(6,true)) && mark(7,true)) System.out.println(8);
            int i = 0;
            while (i < 2 && (i == 0 || mark(9,true))) i = i + 1;
            System.out.println(i);
        }
    }"#;
    assert_eq!(compare_program("short-circuit", src), b"1\n3\n4\n5\n9\n2\n");
}

#[test]
fn colon_cases_share_local_declarations_and_check_every_entry() {
    compare_program(
        "case-locals",
        r#"package demo;
        record Pair(long whole, double fraction) {}
        class Main {
            static int calls, word = 91;
            static String next() { calls++; return "abc"; }
            static int run(int key) {
                int result = 0;
                switch (key) {
                    case 0: var word = next();
                            long a = 3, b = 4;
                            result = word.length() + (int)(a + b);
                    case 1: word = "case"; a = 8; b = 9;
                            result += word.length() + (int)(a + b); break;
                    case 2: word = "end"; result = word.length();
                }
                return result + word;
            }
            static long matched(Object v) {
                switch (v) {
                    case String text: long shared = text.length(); return shared;
                    case Pair(long size, double frac): shared = size + (long)frac;
                                var copy = shared; return copy;
                    default: shared = 100; copy = 22; return shared + copy;
                }
            }
            static int choose(int n) {
                return switch (n) {
                    case 0: final int value; value = 9; yield value;
                    case 1: value = 13; yield value;
                    default: yield -1;
                };
            }
            public static void main(String[] args) {
                System.out.println(run(0)); System.out.println(run(1));
                System.out.println(run(2)); System.out.println(run(3)); System.out.println(calls);
                System.out.println(matched("str")); System.out.println(matched(new Pair(5, 1.5)));
                System.out.println(matched(new Object())); System.out.println(choose(0) + choose(1));
            }
        }"#,
    );
    let w = Workspace::new("bad-case-locals");
    let file = w.0.join("Bad.java");
    for cases in [
        "case 0: int v=1; case 1: return v;",
        "case 0: int v=1; break; case 1: int v=2; return v;",
        "case 0: final int v=1; break; case 1: v=2; return v;",
        "case 0: final int v; v=1; case 1: v=2; return v;",
        "case 0: { int v=1; } case 1: v=3; return v;",
    ] {
        fs::write(
            &file,
            format!("class Bad {{ int f(int k) {{ switch(k) {{ {cases} }} return 0; }} }}"),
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
                "{cases}"
            );
        }
    }
}

#[test]
fn enum_switch_preserves_fallthrough_break_and_null_behavior() {
    let w = Workspace::new("enum-switch");
    let colors = w.0.join("Color.java");
    let main = w.0.join("Main.java");
    fs::write(&colors, "package demo; enum Color { RED, BLUE, GREEN; }").unwrap();
    fs::write(
        &main,
        r#"package demo; public class Main {
        static int score(Color c) {
            int n = 0;
            switch(c) { case RED: n = 3; case BLUE: n = n + 1; break; default: return 7; }
            return n;
        }
        public static void main(String[] args) {
            for (Color c : Color.values()) System.out.println(score(c));
            try { score(null); } catch (RuntimeException e) { System.out.println("null"); }
        }
    }"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "jdk"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&main).arg(&colors));
        assert_eq!(execute(&out).stdout, b"4\n1\n7\nnull\n");
    }
}

#[test]
fn generic_binary_methods_preserve_element_types_across_inheritance() {
    let w = Workspace::new("iterable");
    let lib = w.0.join("lib");
    fs::create_dir(&lib).unwrap();
    let bag = w.0.join("Bag.java");
    fs::write(
        &bag,
        r#"package api; import java.util.*;
        public class Bag extends ArrayList<String> {
            public List<String> snapshot() { return this; }
        }"#,
    )
    .unwrap();
    success(jdk("javac").arg("-d").arg(&lib).arg(&bag));
    let file = w.0.join("Main.java");
    let src = r#"package demo; import api.Bag; public class Main {
        public static void main(String[] args) {
            Bag b = new Bag(); b.add("left"); b.add("right");
            String first = b.get(0); System.out.println(first);
            for (String x : b.snapshot()) System.out.println(x);
        }
    }"#;
    fs::write(&file, src).unwrap();
    let ours = w.0.join("ours");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ravac"));
    cmd.arg("-cp").arg(&lib).arg("-d").arg(&ours).arg(&file);
    success(&mut cmd);
    let cp = env::join_paths([&lib, &ours]).unwrap();
    assert_eq!(
        success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(cp)
                .arg("demo.Main")
        )
        .stdout,
        b"left\nleft\nright\n"
    );
    fs::write(&file, src.replace("b.add(\"left\")", "b.add(new Object())")).unwrap();
    assert!(!cmd.output().unwrap().status.success());
}

#[test]
fn boxed_calls_choose_java_overloads_and_convert_arguments_in_order() {
    let src = r#"package demo; public class Main {
        static void pick(long x) { System.out.println("long"); }
        static void pick(Integer x) { System.out.println("boxed"); }
        static String side() { System.out.println("late"); return ""; }
        static void use(int n, String s) {}
        public static void main(String[] args) {
            pick(8); Integer i = 8; pick(i); long n = i; System.out.println(n);
            Boolean b = true; if (b) System.out.println(String.format("%s", 23));
            try { i = null; use(i, side()); } catch (RuntimeException e) { System.out.println("null"); }
        }
    }"#;
    assert_eq!(
        compare_program("boxing", src),
        b"long\nboxed\n8\n23\nnull\n"
    );
}

#[test]
fn resources_close_in_reverse_order_and_preserve_suppressed_exceptions() {
    let w = Workspace::new("resources");
    let r = w.0.join("R.java");
    let m = w.0.join("Main.java");
    fs::write(&r, r#"package demo; import java.lang.AutoCloseable; import java.io.IOException;
        class R implements AutoCloseable {
            int n; boolean fail;
            R(int n, boolean fail) { this.n=n; this.fail=fail; }
            public void close() throws IOException { System.out.println(n); if(fail) throw new IOException("close"); }
        }"#).unwrap();
    fs::write(
        &m,
        r#"package demo; import java.io.IOException; public class Main {
        static long run(boolean fail) throws IOException {
            try (R a = new R(1, fail); R b = new R(2, fail); R empty = null) {
                if(fail) throw new IOException("body");
                return 3000000000L;
            }
        }
        public static void main(String[] args) throws IOException {
            System.out.println(run(false));
            try { run(true); } catch(IOException e) {
                System.out.println(e.getMessage());
                System.out.println(e.getSuppressed().length);
            }
        }
    }"#,
    )
    .unwrap();
    for (mut cmd, dir) in [
        (jdk("javac"), "jdk"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(cmd.arg("-d").arg(&out).arg(&m).arg(&r));
        assert_eq!(execute(&out).stdout, b"2\n1\n3000000000\n2\n1\nbody\n2\n");
    }
}

#[test]
fn assignments_and_conditional_values_preserve_branch_side_effects() {
    let src = r#"package demo; public class Main {
        static int n;
        static String label(Object o) {
            String value = o instanceof String ? ((String)o) : "empty";
            return o == null ? value : value + (n = n + 1);
        }
        public static void main(String[] args) {
            System.out.println(label(null));
            System.out.println(label("x"));
            while ((n = n + 1) < 3) System.out.println(n);
        }
    }"#;
    assert_eq!(
        compare_program("conditional-values", src),
        b"empty\nx1\n2\n"
    );
}

#[test]
fn continue_advances_the_inner_loop_and_blank_locals_require_assignment() {
    let src = r#"package demo; public class Main {
        public static void main(String[] args) {
            int i = 0; int total = 0; int x;
            while ((x = i++) < 4) {
                int j = 0;
                while (++j < 4) {
                    if (j == 2) continue;
                    total = total + x + j;
                }
            }
            System.out.println(total); System.out.println(x);
        }
    }"#;
    assert_eq!(compare_program("continue", src), b"28\n4\n");
    let w = Workspace::new("unassigned");
    let path = w.0.join("A.java");
    fs::write(
        &path,
        "class A { int f(boolean b) { int x; if (b) x=1; return x; } }",
    )
    .unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        let output = compiler.arg("-d").arg(&w.0).arg(&path).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(
            message.contains("variable x might not have been initialized"),
            "{message}"
        );
    }
}

#[test]
fn static_imports_and_multi_catch_handle_both_exception_types() {
    let src = r#"package demo;
        import java.io.IOException;
        import java.text.ParseException;
        import static java.lang.Math.abs;
        import static java.lang.Integer.MAX_VALUE;
        public class Main {
            static final int seed;
            static { try { seed=abs(-3); } catch(RuntimeException e) { throw e; } }
            static int read(boolean first) {
                try {
                    if(first) throw new IOException("io");
                    throw new ParseException("parse", 0);
                } catch (IOException | ParseException e) {
                    System.out.println(e.getMessage());
                    return seed;
                }
            }
            public static void main(String[] args) {
                System.out.println(read(true) + read(false));
                System.out.println(MAX_VALUE);
            }
        }"#;
    assert_eq!(
        compare_program("multi-catch", src),
        b"io\nparse\n6\n2147483647\n"
    );
}

#[test]
fn bound_references_capture_once_and_infer_the_stream_element() {
    let src = r#"package demo;
        import java.lang.NullPointerException;
        import java.util.function.IntFunction;
        import java.util.stream.IntStream;
        import java.util.stream.Stream;
        public class Main {
            static int calls;
            static Main make() { calls = calls + 1; return new Main(); }
            String label(int n) { return "item" + n; }
            static Stream<String> stream() {
                return IntStream.range(3, 4).mapToObj(make()::label);
            }
            public static void main(String[] args) {
                Stream<String> values = stream();
                System.out.println(calls);
                System.out.println(values.findFirst().get());
                IntFunction<String> f = make()::label;
                System.out.println(f.apply(7));
                System.out.println(calls);
                Main empty = null;
                try { IntFunction<String> g = empty::label; }
                catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#;
    assert_eq!(
        compare_program("bound-reference", src),
        b"1\nitem3\nitem7\n2\nnull\n"
    );
}

#[test]
fn lambdas_use_lexical_fields_and_capture_initialized_locals() {
    let src = r#"package demo;
        import java.util.function.IntBinaryOperator;
        import java.util.function.Predicate;
        public class Main {
            int base = 3;
            IntBinaryOperator sum(int offset) {
                return (x, y) -> { if (x > y) return base + offset; return x + y; };
            }
            public static void main(String[] args) {
                Predicate<String> p = value -> value.length() > 2;
                System.out.println(p.test("yes"));
                Main m = new Main();
                IntBinaryOperator f = m.sum(4);
                m.base = 8;
                System.out.println(f.applyAsInt(2,1));
                System.out.println(f.applyAsInt(1,2));
            }
        }"#;
    assert_eq!(compare_program("lambda-captures", src), b"true\n12\n3\n");
}

#[test]
fn infer_block_lambda_results_across_returns_and_handlers() {
    let src = r#"package demo;
        import java.io.IOException;
        import java.util.List;
        class Main {
            static String decode(String s) throws IOException {
                if (s.isEmpty()) throw new IOException();
                return s.trim();
            }
            public static void main(String[] args) {
                var words = List.of("x", "", " hi ").stream().map(s -> {
                    if (s.equals("x")) return "first";
                    try { return decode(s); }
                    catch (IOException e) { return "fallback"; }
                }).map(s -> s.length()).toList();
                System.out.println(words);
            }
        }"#;
    assert_eq!(compare_program("infer-block-returns", src), b"[5, 8, 2]\n");
}

#[test]
fn checked_lambda_infers_boxed_result_for_chained_call() {
    let source = r#"package demo;
        import java.io.IOException;
        import java.util.List;
        interface Reader<T> { T read(int n) throws IOException; }
        class Main {
            static long readValue(int n) throws IOException { return n + 2L; }
            static <T> List<T> query(int n, Reader<T> reader) {
                try { return List.of(reader.read(n)); }
                catch (IOException e) { throw new IllegalStateException(e); }
            }
            public static void main(String[] args) {
                long result = query(5, n -> readValue(n)).getFirst();
                System.out.println(result);
            }
        }"#;
    assert_eq!(compare_program("checked-lambda-result", source), b"7\n");
}

#[test]
fn statement_expressions_and_grouped_qualifiers_match_javac() {
    let w = Workspace::new("statement-expressions");
    let file = w.0.join("C.java");
    for body in [
        "(i = 2); ((m()));",
        "for ((i++); b; (m())) {}",
        "switch (i) { default -> i+2; }",
        "Runnable r = () -> { 42; };",
        "Runnable r = () -> (m());",
        "(name): ;",
        "i = b ? i = 1 : i = 2;",
        "((Integer)).toString(42); (java.lang).System.out.println(i);",
        "switch(i) { case (Integer).MAX_VALUE: break; }",
        "(C).m();",
    ] {
        fs::write(
            &file,
            format!(
                "class C {{ static int m() {{return 1;}} void f(int i, boolean b) {{\n{body}\n}} }}"
            ),
        )
        .unwrap();
        let compile = |mut c: Command| {
            let out = c
                .current_dir(&w.0)
                .args(["-g:none", "-XDrawDiagnostics", "C.java"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1), "{body}");
            String::from_utf8(out.stderr).unwrap()
        };
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            compile(jdk("javac")),
            "{body}"
        );
    }
    fs::write(
        &file,
        "class C { static final int value = (Integer).MAX_VALUE; }",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .current_dir(&w.0)
        .args(["-g:none", "C.java"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(!w.0.join("C.class").exists());
}

#[test]
fn grouped_values_keep_side_effects_and_lambda_overload_selection() {
    let src = r#"package demo;
        class Main {
            static int count;
            interface Action { void run(); }
            interface Value { int run(); }
            static int apply(Action f) { f.run(); return -1; }
            static int apply(Value f) { return f.run(); }
            static Main receiver() { count++; return new Main(); }
            int next() { return ++count; }
            public static void main(String[] args) {
                int i = 0;
                for ((i) = 0; i < 2; (i)++) { (receiver()).next(); }
                Main Integer = new Main();
                System.out.println((Integer).next());
                System.out.println(apply(() -> ((Integer).next())));
                System.out.println(true ? i = 7 : (i = 8));
                System.out.println(i);
            }
        }"#;
    assert_eq!(compare_program("grouped-values", src), b"5\n6\n7\n7\n");
}

#[test]
fn serial_lint_matches_javac_for_nested_classes_and_binary_parents() {
    let w = Workspace::new("serial-lint");
    fs::write(
        w.0.join("Parent.java"),
        "package lib; public class Parent { private Parent() {} protected Parent(int x) {} }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "21", "-d", ".", "Parent.java"]),
    );
    fs::write(
        w.0.join("Cases.java"),
        r#"import java.io.*;
class Cases extends lib.Parent implements Serializable {
    Cases() { super(1); }
    @SuppressWarnings("serial") Object quiet;
    Object[][] fields;
    void readObjectNoData(int first) throws IOException {}
    static class Nested implements Serializable {
        static final ObjectStreamField[] serialPersistentFields = null;
        static final float serialVersionUID = -1.5f;
    }
    @SuppressWarnings("serial") static class Quiet implements Serializable {
        static class Child implements Serializable {}
    }
}"#,
    )
    .unwrap();
    for options in [
        vec![],
        vec!["-Xlint:-serial"],
        vec!["-Xlint:serial,rawtypes"],
        vec!["-Xlint:serial", "-Werror"],
    ] {
        let run = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(["--release", "21", "-XDrawDiagnostics", "-cp", "."])
                .args(&options)
                .arg("Cases.java")
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stderr).unwrap())
        };
        let reference = run(jdk("javac"));
        if options.iter().any(|s| s.starts_with("-Xlint:serial")) {
            assert!(
                reference
                    .1
                    .contains("compiler.warn.serializable.missing.access.no.arg.ctor: lib.Parent")
            );
            assert!(reference.1.contains("compiler.warn.SPF.null.init"));
        } else {
            assert_eq!(reference, (Some(0), String::new()));
        }
        assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), reference);
    }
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
fn finally_controls_which_checked_exceptions_escape() {
    let src = r#"package demo;
        import java.io.*;
        class Main {
            static void fail() throws IOException { throw new IOException("io"); }
            static String value(boolean override) throws IOException {
                try { fail(); }
                catch (Exception e) { throw e; }
                finally { if (override) return "override"; }
                return "normal";
            }
            static String handled() {
                try { return value(false); } finally { return "handled"; }
            }
            public static void main(String[] args) throws IOException {
                System.out.println(value(true));
                try { value(false); } catch (IOException e) { System.out.println(e.getMessage()); }
                System.out.println(handled());
            }
        }"#;
    assert_eq!(
        compare_program("finally-throws", src),
        b"override\nio\nhandled\n"
    );
}

#[test]
fn inherited_resource_methods_intersect_checked_exceptions() {
    let source = r#"package demo;
        import java.io.*;
        import java.sql.SQLException;
        class Main {
            interface Close<E extends Exception> extends AutoCloseable {
                void close() throws E;
            }
            interface Sql extends AutoCloseable { void close() throws SQLException; }
            interface Both extends Close<IOException>, Sql {}
            interface Reversed extends Sql, Close<IOException> {}
            static class Resource implements Both, Reversed {
                public void close() { System.out.println("closed"); }
            }
            static void run(Both a, Reversed b) {
                try (a; b) { System.out.println("body"); }
                Runnable close = a::close;
                close.run();
            }
            public static void main(String[] args) { run(new Resource(), new Resource()); }
        }"#;
    assert_eq!(
        compare_program("inherited-resource", source),
        b"body\nclosed\nclosed\nclosed\n"
    );
}

#[test]
fn checked_exception_diagnostics_match_javac() {
    let w = Workspace::new("catch-diagnostics");
    let declarations = r#"import java.io.*;
import java.sql.SQLException;
class Cases {
    static void read() throws EOFException {}
    static void db() throws SQLException {}
    interface SqlClose { void close() throws SQLException; }
    interface Both extends Closeable, SqlClose {}
    static void run(Both b) {}
    static class R implements Closeable {
        R() throws IOException {}
        public void close() throws IOException {}
    }
    static <E extends Exception> E make() throws E { return null; }
    void test(R existing) {
"#;
    for body in [
        "try { read(); } catch (EOFException e) {} catch (IOException e) {}",
        "try { read(); } catch (SQLException e) { db(); }",
        "try { } catch (IOException | EOFException e) {}",
        "try { try { read(); } finally { return; } } catch (IOException e) {}",
        "try (R first = existing; R second = existing) { db(); }",
        "try (existing) { }",
        "try (String wrong = \"x\") { wrong.length(); }",
        "int x = 1; try (R x = existing) { x.close(); }",
        "Both b = Cases::read;",
        "Both b = () -> read();",
        "run(existing::close);",
        "Runnable r = () -> new R();",
        "IOException e = make();",
    ] {
        fs::write(
            w.0.join("Cases.java"),
            format!("{declarations}{body}\n}}\n}}"),
        )
        .unwrap();
        let run = |mut compiler: Command| {
            let result = compiler
                .current_dir(&w.0)
                .args(["--release", "21", "-XDrawDiagnostics", "Cases.java"])
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        let reference = run(jdk("javac"));
        assert!(!reference.1.is_empty(), "{body}");
        assert_eq!(
            run(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            reference,
            "{body}"
        );
    }
}

#[test]
fn checked_exceptions_follow_the_callback_body_and_receiver_type() {
    let src = r#"package demo;
        import java.io.IOException;
        interface Task<T,E extends Exception> { T run() throws E; }
        interface Effect<E extends Exception> { void run() throws E; }
        class Main {
            static <E extends Exception,T> T read(Task<T,E> task) throws E { return task.run(); }
            static <E extends Exception> void perform(Effect<E> task) throws E { task.run(); }
            static <E extends Exception> void both(Effect<E> first, Effect<E> second) throws E {
                first.run(); second.run();
            }
            static <E extends Exception> void raise(E e) throws E { throw e; }
            static String checked() throws IOException { throw new IOException("io"); }
            static String ok() { return read(() -> "ok"); }
            static String empty() {
                return java.util.Optional.<String>empty().orElseThrow(() -> {
                    throw new IllegalStateException("empty");
                });
            }
            static String handled() {
                return read(() -> { try { return checked(); } catch(IOException e) { return e.getMessage(); } });
            }
            static String propagated() throws IOException { return read(Main::checked); }
            public static void main(String[] args) {
                System.out.println(ok());
                try { empty(); throw new AssertionError(); } catch (IllegalStateException e) {
                    if (!e.getMessage().equals("empty")) throw e;
                }
                System.out.println(handled());
                read(() -> { return null; });
                var text = read(() -> "value");
                System.out.println(text.length());
                perform(() -> System.out.println("effect"));
                try { both(() -> {}, () -> raise(new IOException("two"))); }
                catch(IOException e) { System.out.println(e.getMessage()); }
                try { propagated(); } catch (IOException e) { System.out.println(e.getMessage()); }
                try { perform(() -> { throw new IOException("block"); }); }
                catch(IOException e) { System.out.println(e.getMessage()); }
            }
        }"#;
    assert_eq!(
        compare_program("inferred-callback-throws", src),
        b"ok\nio\n5\neffect\ntwo\nio\nblock\n"
    );
    let w = Workspace::new("invalid-callback-throws");
    let file = w.0.join("Main.java");
    for body in [
        "read(Main::checked);",
        "perform(() -> { throw new IOException(); });",
        "both(() -> {}, Main::checked);",
        "Task<String,RuntimeException> f = Main::checked;",
        "Effect<RuntimeException> e = () -> { throw new IOException(); };",
    ] {
        fs::write(&file, src.replace("System.out.println(ok());", body)).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !cmd.arg("-d")
                    .arg(&w.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{body}"
            );
        }
    }
}

#[test]
fn infer_stream_types_across_callbacks_and_specialize_thrown_exceptions() {
    let src = r#"package demo;
        import java.util.function.IntFunction;
        import java.util.stream.IntStream;
        public class Main {
            static String pick(int size, IntFunction<Object> f) {
                return IntStream.range(0, size).mapToObj(f::apply)
                    .filter(item -> item instanceof String).map(String.class::cast)
                    .filter(item -> item.length() > 2).findFirst()
                    .orElseThrow(() -> new IllegalArgumentException("empty"));
            }
            public static void main(String[] args) {
                System.out.println(pick(1, i -> "found"));
                try { pick(0, i -> "unused"); }
                catch (IllegalArgumentException e) { System.out.println(e.getMessage()); }
            }
        }"#;
    assert_eq!(compare_program("stream-inference", src), b"found\nempty\n");
}

#[test]
fn character_and_numeric_casts_match_javac() {
    let src = r#"package demo; public class Main {
        public static void main(String[] args) {
            char c = 'ø';
            System.out.println("value=" + c);
            long n = 65_537L;
            System.out.println((int)(char)n);
            System.out.println((short)(n + 32_767));
            System.out.println(Math.abs((long)-12));
        }
    }"#;
    assert_eq!(
        compare_program("numeric-casts", src),
        "value=ø\n1\n-32768\n12\n".as_bytes()
    );
}

#[test]
fn casts_between_generic_hierarchies_check_shared_type_arguments() {
    let src = r#"package demo;
        import java.util.*;
        interface Store<T> {}
        interface Index { String key(); }
        class TextStore implements Store<String>, Index { public String key() { return "id"; } }
        class GenericStore<T> implements Store<T> {}
        class Main {
            static Index index(Store<?> value) { return (Index)value; }
            static <S extends CharSequence> TextStore text(Store<S> value) { return (TextStore)value; }
            static <T extends Comparable<T>> List<String> strings(List<T> values) { return (List<String>)values; }
            static GenericStore raw(Store<Integer> value) { return (GenericStore)value; }
            public static void main(String[] args) {
                System.out.println(index(new TextStore()).key());
                System.out.println(text(new TextStore()).key());
                System.out.println(strings(List.of("ok")).get(0));
                System.out.println(raw(new GenericStore<Integer>()) != null);
                try { index(new GenericStore<Integer>()); }
                catch (ClassCastException e) { System.out.println("wrong class"); }
            }
        }"#;
    assert_eq!(
        compare_program("generic-casts", src),
        b"id\nid\nok\ntrue\nwrong class\n"
    );
    let w = Workspace::new("incompatible-generic-casts");
    let file = w.0.join("Bad.java");
    for (from, to) in [
        ("Store<Integer>", "TextStore"),
        ("Store<String>", "Store<Integer>"),
        ("Left", "Right"),
        ("Store<? super Integer>", "Store<String>"),
        ("Store<? extends Number>", "Store<String>"),
        ("Closed<?>", "Index"),
        ("Store<List<T>>", "Store<List<String>>"),
    ] {
        fs::write(&file, format!("import java.util.*; interface Store<T> {{}} interface Index {{}}
            class TextStore implements Store<String> {{}} interface Left extends Store<String> {{}}
            interface Right extends Store<Integer> {{}} sealed interface Closed<T> permits Only {{}}
            final class Only implements Closed<Integer> {{}} class Bad {{ <T> Object f({from} x) {{ return ({to})x; }} }}")).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !cmd.arg("-d")
                    .arg(&w.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{cmd:?} accepted {from} to {to}"
            );
        }
    }
}

#[test]
fn primitive_casts_unbox_references_and_check_widening() {
    let src = r#"package demo; class Main {
        static <T extends Integer> long widen(T value) { return (long) value; }
        public static void main(String[] args) {
            Integer i = 42;
            Number n = 11L;
            Object c = 'x';
            System.out.println((double) i);
            System.out.println(widen(i));
            System.out.println((long) n);
            System.out.println((char) c);
            try { System.out.println((int) n); }
            catch (ClassCastException e) { System.out.println("cast"); }
            c = null;
            try { System.out.println((byte) c); }
            catch (NullPointerException e) { System.out.println("null"); }
        }
    }"#;
    assert_eq!(
        compare_program("unbox-casts", src),
        b"42.0\n42\n11\nx\ncast\nnull\n"
    );

    let workspace = Workspace::new("invalid-unbox-casts");
    let file = workspace.0.join("Bad.java");
    for (from, to) in [("Integer", "byte"), ("Number", "char"), ("Boolean", "int")] {
        let src = format!("class Bad {{ {to} cast({from} v) {{ return ({to}) v; }} }}");
        fs::write(&file, &src).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler
                .arg("-d")
                .arg(&workspace.0)
                .arg(&file)
                .output()
                .unwrap();
            assert!(!result.status.success(), "{compiler:?} accepted {src}");
        }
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
fn hex_literals_round_once_to_their_declared_precision() {
    let source = r#"package demo;
        class Main {
            static int bits(float f) { return Float.floatToRawIntBits(f); }
            static long bits(double d) { return Double.doubleToRawLongBits(d); }
            public static void main(String[] args) {
                System.out.println(bits(0x1.000001p0f));
                System.out.println(bits(0x1.00000100000000000000001p0f));
                System.out.println(bits(0x1.00000000000008p0));
                System.out.println(bits(0x1.00000000000008000000001p0));
                System.out.println(bits(0x.8000_0000_0000_0000_0001p-149f));
                System.out.println(bits(0x1.fffffep-127f));
                System.out.println(bits(-0x0p9999999999999999999999));
                System.out.println(-9_223_372_036_854_775_808L);
            }
        }"#;
    assert_eq!(
        compare_program("hex-rounding", source),
        b"1065353216\n1065353217\n4607182418800017408\n4607182418800017409\n1\n8388608\n-9223372036854775808\n-9223372036854775808\n"
    );
}

#[test]
fn numeric_literal_errors_match_javac() {
    let w = Workspace::new("literal-diagnostics");
    fs::write(
        w.0.join("C.java"),
        r#"class C {
        double big = 0x1.ffff_ffff_ffff_f8p1023;
        float small = 0x1p-150f;
        int overflow = -2_147_483_649;
        double exponent = 0x1p+;
        int prefix = 0bL;
        double underscores = 0x_1_.0_p0_;
        double decimal = 1e9999;
        float tiny = 1e-9999f;
        double emptyHex = 0x.;
        int negativeLimit = -214748364８;
        double fraction = .\ud835\udfff;
        double both = 1_３_e_５;
        int binary = 0b_２;
        double hex = 0xＦ.Ａp３;
    }"#,
    )
    .unwrap();
    let diagnostics = |mut compiler: Command| {
        let result = compiler
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "C.java"])
            .output()
            .unwrap();
        assert!(!result.status.success());
        String::from_utf8(result.stderr).unwrap()
    };
    let expected = diagnostics(jdk("javac"));
    assert_eq!(
        diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
        expected
    );
    assert!(!w.0.join("C.class").exists());
}

#[test]
fn floating_point_promotions_and_nan_branches_match_javac() {
    let src = r#"package demo; public class Main {
        static double mixed(int n, float f) { return .5 + n * f + 1e-1D; }
        static boolean test(double a, double b) { return a < b || a >= b; }
        public static void main(String[] args) {
            System.out.println(mixed(3, 2.5F));
            double nan = 0.0 / 0.0;
            System.out.println(test(nan, 0));
            System.out.println(nan != nan);
            float f = (float)42.5;
            System.out.println((int)f++);
            System.out.println(f);
        }
    }"#;
    assert_eq!(
        compare_program("float-promotion", src),
        b"8.1\nfalse\ntrue\n42\n43.5\n"
    );
}

#[test]
fn erased_method_clashes_match_javac_for_source_and_binary_interfaces() {
    let w = Workspace::new("erased-method-clashes");
    fs::write(
        w.0.join("Base.java"),
        r#"package p;
        import java.util.List;
        public interface Base<T> { void f(List<T> value); }"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Bad.java"),
        r#"import java.util.List;
        interface Other { void f(List<Integer> value); }
        interface Bad extends p.Base<String>, Other {}
        abstract class BadOverride implements p.Base<String> {
            public abstract void f(List<Integer> value);
        }"#,
    )
    .unwrap();
    let binary = w.0.join("lib");
    fs::create_dir(&binary).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "21", "-d", "lib", "Base.java"]),
    );
    for inputs in [
        vec!["Base.java", "Bad.java"],
        vec!["-cp", "lib", "Bad.java"],
    ] {
        let run = |mut compiler: Command| {
            let out = compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d", "."])
                .args(&inputs)
                .output()
                .unwrap();
            assert!(!out.status.success());
            String::from_utf8(out.stderr).unwrap()
        };
        let reference = run(jdk("javac"));
        assert_eq!(
            reference
                .matches("compiler.err.name.clash.same.erasure.no.override")
                .count(),
            2
        );
        assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), reference);
        assert!(!w.0.join("Bad.class").exists());
    }
    fs::write(
        w.0.join("Good.java"),
        r#"import java.util.List;
        public class Good implements p.Base<String> {
            public void f(List value) { System.out.println(value.size()); }
            public static void main(String[] args) {
                p.Base<String> b = new Good(); b.f(List.of("a","b"));
            }
        }"#,
    )
    .unwrap();
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(["-cp", "lib", "-d", "lib", "Good.java"]),
    );
    assert_eq!(
        success(
            jdk("java")
                .current_dir(&w.0)
                .args(["-Xverify:all", "-cp", "lib", "Good"])
        )
        .stdout,
        b"2\n"
    );
}

#[test]
fn inherited_return_conflicts_match_javac_for_source_and_binary_bounds() {
    let w = Workspace::new("inherited-returns");
    fs::write(
        w.0.join("Parent.java"),
        "public interface Parent<T> { T get(); }
         interface A { int f(); String g(); }
         abstract class Base implements A {}",
    )
    .unwrap();
    fs::write(
        w.0.join("Bad.java"),
        r#"interface Other<T> { T get(); }
interface Bad extends Parent<Integer>, Other<String> {}
class Bounds<T extends Parent<?> & Other<?>> {}
interface First { default int value() { return 1; } }
interface Second { int value(); }
abstract class Missing implements First, Second {}
interface B { String f(); int g(); }
interface Third { boolean f(); }
abstract class Both extends Base implements B, Third {}
interface Reverse extends B, A {}
interface X<T> { T f(T x); String g(); }
interface Y<T> { String f(T x); T g(); }
interface Mixed extends X<Number>, Y<Integer> {}"#,
    )
    .unwrap();
    fs::create_dir(w.0.join("lib")).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "21", "-d", "lib", "Parent.java"]),
    );
    for inputs in [
        vec!["Bad.java", "Parent.java"],
        vec!["-cp", "lib", "Bad.java"],
    ] {
        let run = |mut cc: Command| {
            let result = cc
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d", "."])
                .args(&inputs)
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            String::from_utf8(result.stderr).unwrap()
        };
        let expected = run(jdk("javac"));
        assert_eq!(
            expected.matches("compiler.err.types.incompatible").count(),
            6
        );
        assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), expected);
    }
}

#[test]
fn override_access_and_exceptions_match_javac_for_binary_and_source_parents() {
    let w = Workspace::new("override-contracts");
    fs::write(
        w.0.join("Parent.java"),
        r#"package lib;
public interface Parent<E extends Exception> {
    default void run() throws E {}
    default java.util.List<String> values() { return null; }
}"#,
    )
    .unwrap();
    fs::write(w.0.join("Cases.java"), r#"import java.io.IOException;
import lib.Parent;
class Base { public void run() throws Exception {} }
class Inherited extends Base implements Parent<IOException> {}
class Hidden implements Parent<IOException> { protected void run() {} }
class Static implements Parent<IOException> { public static void run() {} }
class Narrow implements Parent<IOException> { public void run() throws java.io.FileNotFoundException {} }
class Unchecked<E extends Exception> implements Parent<E> {
    @SuppressWarnings("unchecked") public void run() throws Exception {}
}
class RawResult implements Parent<IOException> {
    public java.util.List values() { return null; }
}
@SuppressWarnings("unchecked") class Suppressed<E extends Exception> implements Parent<E> {
    public void run() throws Exception {}
}
"#).unwrap();
    fs::create_dir(w.0.join("lib")).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "21", "-d", "lib", "Parent.java"]),
    );
    for inputs in [
        vec!["Cases.java", "Parent.java"],
        vec!["-cp", "lib", "Cases.java"],
    ] {
        let run = |mut compiler: Command| {
            let result = compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-Xlint:unchecked", "-d", "."])
                .args(&inputs)
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            String::from_utf8(result.stderr).unwrap()
        };
        let reference = run(jdk("javac"));
        assert!(reference.ends_with("3 errors\n2 warnings\n"), "{reference}");
        assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), reference);
    }
}

#[test]
fn anonymous_override_keeps_the_enclosing_methods_exception_type() {
    let source = r#"package demo;
        class Main {
            interface Task<E extends Exception> { void run() throws E; }
            static <X extends Exception> Task<X> fail(X exception) {
                return new Task<X>() {
                    public void run() throws X { throw exception; }
                };
            }
            public static void main(String[] args) {
                Task<java.io.IOException> task = fail(new java.io.IOException("checked"));
                try { task.run(); }
                catch (java.io.IOException expected) { System.out.println(expected.getMessage()); }
            }
        }"#;
    assert_eq!(
        compare_program("anonymous-generic-throws", source),
        b"checked\n"
    );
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
fn static_and_unbound_references_work_with_unicode_names_and_arrays() {
    let src = r#"package demo;
        import java.util.Arrays; import java.util.Objects; import java.util.List;
        public class Main {
            static String longest(String a, String b) { return a.length() > b.length() ? a : b; }
            public static void main(String[] args) {
                String[] cafés = new String[] { null, "tea", "caf\u00e9!", };
                List<String> words = Arrays.asList(cafés);
                System.out.println(words.stream().filter(Objects::nonNull).reduce("", Main::longest));
                System.out.println(words.stream().filter(Objects::nonNull).map(String::trim).count());
            }
        }"#;
    assert_eq!(
        compare_program("unicode-references", src),
        "café!\n2\n".as_bytes()
    );
}

#[test]
fn blank_locals_keep_effective_finality_across_branches_and_loop_iterations() {
    let src = r#"package demo;
        import java.util.function.IntSupplier;
        class Main {
            static int run(int limit) {
                int sum = 0;
                for (int i = 0; i < limit; i++) {
                    int value;
                    if (i == 0) { value = 7; } else { value = i; }
                    IntSupplier f = () -> value;
                    sum += f.getAsInt();
                    final int twice;
                    if (i == 0) { twice = 3; } else { twice = 5; }
                    IntSupplier g = new IntSupplier() { public int getAsInt() { return twice; } };
                    sum += g.getAsInt();
                }
                int outer;
                while (true) { outer = sum; break; }
                IntSupplier read = () -> outer;
                return read.getAsInt();
            }
            static int branch(boolean b) {
                int n;
                if (b) { n = 2; IntSupplier f = () -> n; return f.getAsInt(); }
                else { n = 4; }
                return n;
            }
            public static void main(String[] args) {
                System.out.println(run(3));
                System.out.println(branch(true) + branch(false));
            }
        }"#;
    assert_eq!(compare_program("loop-capture", src), b"23\n6\n");
    let w = Workspace::new("reassigned-loop-capture");
    let file = w.0.join("Bad.java");
    for body in [
        "int n; if (b) n = 1; n = 2; IntSupplier f = () -> n;",
        "int n; do { n = 1; IntSupplier f = () -> n; } while (b);",
        "int n; do { n = 1; } while (b); IntSupplier f = () -> n;",
        "int n; try { n = 1; } catch (RuntimeException e) { n = 2; } IntSupplier f = () -> n;",
    ] {
        fs::write(&file, format!("import java.util.function.IntSupplier; class Bad {{ void use(boolean b) {{ {body} }} }}")).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!out.status.success(), "{compiler:?}: {body}");
        }
    }
}

#[test]
fn pattern_condition_evaluates_subject_once_and_scopes_the_binding() {
    let src = r#"package demo; public class Main {
        static int n; String name; long size;
        Main(Object obj) {
            this.name=next(obj) instanceof String s ? s : "none";
            this.size=obj instanceof String s ? s.length() : 12345678901L;
        }
        static Object next(Object o) { n=n+1; return o; }
        public static void main(String[] args) {
            Main m=new Main("value"); Main empty=new Main(null);
            System.out.println(m.name + m.size); System.out.println(empty.name + empty.size);
            if (next(m.name) instanceof String s) System.out.println(s);
            System.out.println(n);
        }
    }"#;
    assert_eq!(
        compare_program("pattern-condition", src),
        b"value5\nnone12345678901\nvalue\n3\n"
    );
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
fn generic_record_members_are_specialized_in_the_same_compilation() {
    let src = r#"package demo;
        import java.util.List;
        record Token<T>(Class<T> type, List<T> values, T value) {}
        class Main {
            static int length(String s) { return s.length(); }
            public static void main(String[] args) {
                Token<String> t = new Token<>(String.class, List.of("ab"), "xyz");
                System.out.println(t.type().getName());
                System.out.println(length(t.value()) + t.values().get(0).length());
            }
        }"#;
    assert_eq!(
        compare_program("generic-source-record", src),
        b"java.lang.String\n5\n"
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
fn resolves_member_types_from_imports_and_direct_supertypes() {
    let w = Workspace::new("member-types");
    let lib = w.0.join("Library.java");
    let app = w.0.join("Main.java");
    fs::write(
        &lib,
        r#"package api; public interface Library {
        class Entry { public static String get() { return "ok"; } }
    }"#,
    )
    .unwrap();
    fs::write(
        &app,
        r#"package demo;
        import api.Library;
        import static api.Library.Entry.get;
        import static api.Library.Entry;
        class Factory {
            static Entry create() { return new Entry(); }
            static String read() { return Entry.get(); }
        }
        class Main implements Library {
            static Library.Entry make() { return new Entry(); }
            public static void main(String[] args) {
                System.out.println(make().getClass().getName());
                System.out.println(Library.Entry.get() + get());
                System.out.println(Factory.create().getClass().getName() + Factory.read());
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
        success(jdk("javac").arg("-d").arg(&out).arg(&lib));
        success(cmd.arg("-cp").arg(&out).arg("-d").arg(&out).arg(&app));
        assert_eq!(
            execute(&out).stdout,
            b"api.Library$Entry\nokok\napi.Library$Entryok\n"
        );
    }
}

#[test]
fn text_blocks_match_javac_after_indentation_and_escape_processing() {
    let source = r####"package demo; class Main {
        static final String SQL = """
                SELECT "field",\s
                  2 FROM \
                table_name
                WHERE x = 'ø'
              """;
        public static void main(String[] args) {
            System.out.println(SQL);
            System.out.println("""
                \"""embedded\"""
                \101\377\477""");
        }
    }"####
        .replace('\n', "\r\n");
    compare_program("text-block", &source);
}

#[test]
fn bit_masks_and_radix_literals_match_javac() {
    let src = r#"package demo; class Main {
        static final int MASK = 0xffFF_ffff ^ 017;
        static int calls;
        static boolean next() { calls = calls + 1; return true; }
        public static void main(String[] args) {
            int v = 0b1010;
            System.out.println((~v & 0xFF | v ^ 044) + MASK);
            System.out.println(0xffFF_FFFF_FFFF_ffffL & (v + 1));
            System.out.println(false & next() | true ^ next());
            System.out.println(calls);
        }
    }"#;
    compare_program("bit-masks", src);
}

#[test]
fn loop_exits_run_enclosing_cleanup_in_order() {
    compare_program(
        "cleanup-loop-exits",
        r#"package demo;
        class Main {
            static String log = "";
            record Resource(String name, boolean fail) implements AutoCloseable {
                public void close() { log += name; if (fail) throw new IllegalStateException(); }
            }
            static int run(int mode) {
                outer: for (int i = 0; i < 3; i++) {
                    synchronized (Main.class) {
                        try (var a = new Resource("a", false); var b = new Resource("b", mode == 3)) {
                            for (int j = 0; j < 2; j++) {
                                try {
                                    log += i;
                                    if (i == 0) continue outer;
                                    if (mode == 0) break;
                                    if (mode == 1) break outer;
                                    return 7;
                                } finally { log += "f"; }
                            }
                            log += "n";
                        } catch (IllegalStateException e) { log += "x"; }
                    }
                }
                return 9;
            }
            static int override() {
                while (true) { try { break; } finally { return 11; } }
            }
            public static void main(String[] args) {
                for (int mode = 0; mode < 4; mode++) {
                    log = "";
                    System.out.println(run(mode));
                    System.out.println(log);
                }
                System.out.println(override());
            }
        }"#,
    );
}

#[test]
fn finally_runs_after_normal_return_catch_and_rethrow_paths() {
    let source = r#"package demo; class Main {
        static int sequence;
        static long run(int mode) {
            try {
                try {
                    if (mode == 1) return 12345678901L;
                    if (mode >= 2) throw new IllegalStateException("inner");
                    sequence = sequence + 1;
                } catch (IllegalStateException ex) {
                    if (mode == 2) throw ex;
                    return 3;
                } finally {
                    sequence = sequence * 10 + 4;
                    if (mode == 4) return 44;
                }
            } finally {
                sequence = sequence * 10 + 5;
            }
            return 0;
        }
        public static void main(String[] args) {
            int i = 0;
            while (i < 5) {
                sequence = 0;
                try { System.out.println(run(i)); }
                catch (RuntimeException ex) { System.out.println(ex.getMessage()); }
                System.out.println(sequence);
                i++;
            }
        }
    }"#;
    assert_eq!(
        compare_program("finally", source),
        b"0\n145\n12345678901\n45\ninner\n45\n3\n45\n44\n45\n"
    );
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
fn indexed_updates_for_loops_and_synchronized_methods_match_javac() {
    let src = r#"package demo;
        public class Main {
            long seq = 2;
            synchronized long next() { return seq++; }
            public static void main(String[] args) throws Exception {
                Main m = new Main();
                System.out.println(m.next() + m.next());
                byte[] a = new byte[3];
                int count = 0, sum = 0;
                for (int i = 0; i < a.length; ++i) {
                    a[i] = (byte)(126 + i);
                    if (i == 1) continue;
                    sum += a[i]++;
                    count++;
                }
                System.out.println(sum + ":" + count + ":" + a[2]);
                long[] b = { 7L };
                System.out.println(++b[0]);
                System.out.println(java.lang.reflect.Modifier.isSynchronized(Main.class.getDeclaredMethod("next").getModifiers()));
            }
        }"#;
    assert_eq!(
        compare_program("indexed-updates", src),
        b"5\n-2:2:-127\n8\ntrue\n"
    );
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
fn boxed_integral_switches_unbox_once_and_route_null_to_its_label() {
    let source = r#"package demo;
        class Main {
            static int calls;
            static Integer next(Integer n) { calls++; return n; }
            static int nullable(Integer n) {
                return switch (next(n)) {
                    case 8, 12 -> 3;
                    case null -> 4;
                    default -> -1;
                };
            }
            static int mixed(Integer n) {
                return switch (n) {
                    case 9 -> 2;
                    case Integer k when k > 5 -> k;
                    case null, default -> 0;
                };
            }
            static int bytes(Byte b) { return switch (b) { case -128, 127 -> 1; default -> 0; }; }
            static int shorts(Short s) { return switch (s) { case 32767 -> 6; default -> 0; }; }
            static int chars(Character c) { return switch (c) { case 'x', 65535 -> 7; default -> 0; }; }
            public static void main(String[] args) {
                System.out.println(nullable(12) + nullable(null) + nullable(256));
                System.out.println(calls);
                System.out.println(mixed(9) + mixed(8) + mixed(null));
                System.out.println(bytes((byte)-128) + shorts((short)32767) + chars('x'));
                try { bytes(null); } catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#;
    assert_eq!(
        compare_program("boxed-integral-switch", source),
        b"6\n3\n10\n14\nnull\n"
    );
    let workspace = Workspace::new("boxed-switch-range");
    let file = workspace.0.join("Bad.java");
    for (ty, label) in [
        ("Byte", "128"),
        ("Short", "32768"),
        ("Character", "-1"),
        ("Integer", "'a'"),
    ] {
        fs::write(&file, format!("class Bad {{ int f({ty} n) {{ return switch(n) {{ case {label} -> 1; default -> 0; }}; }} }}")).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !compiler
                    .arg("-d")
                    .arg(&workspace.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{ty} {label}"
            );
        }
    }
}

#[test]
fn switch_expressions_match_javac_on_the_verified_jvm() {
    let source = r#"package demo;
    import java.time.DayOfWeek;
    class Main {
        static int calls;
        static String next(String s) { calls++; return s; }
        static int text(String s) {
            return switch (next(s)) {
                case "Aa", "BB" -> 7;
                case null -> 8;
                default -> { int n = s.length(); if (n > 3) yield n; yield -1; }
            };
        }
        static long day(DayOfWeek day) {
            return switch (day) {
                case SATURDAY, SUNDAY -> 5000000000L;
                case MONDAY -> throw new IllegalArgumentException("Monday");
                case TUESDAY, WEDNESDAY, THURSDAY, FRIDAY -> 1;
            };
        }
        static String object(Object o) {
            return switch(o) {
                case String s -> s.trim();
                case Integer n -> n.toString();
                case null, default -> "other";
            };
        }
        static int number(int i) {
            return switch(i) {
                case -3: case 4: yield 10;
                default: yield switch(i + 1) { case 2 -> 42; default -> 0; };
            };
        }
        public static void main(String[] args) {
            System.out.println(text("Aa") + text("BB") + text(null) + text("longer") + text("a"));
            System.out.println(calls);
            System.out.println(day(DayOfWeek.SATURDAY));
            try { day(null); } catch (NullPointerException e) { System.out.println("null"); }
            try { day(DayOfWeek.MONDAY); } catch (IllegalArgumentException e) { System.out.println(e.getMessage()); }
            System.out.println(object(" hi ") + object(8) + object(null));
            System.out.println(number(1) + number(-3));
        }
    }"#;
    assert_eq!(
        compare_program("switch-expr", source),
        b"27\n5\n5000000000\nnull\nMonday\nhi8other\n52\n"
    );
}

#[test]
fn inferred_loop_variables_and_nested_breaks_match_javac() {
    let source = r#"package demo;
        import java.util.List;
        class Main {
            static long twice(long n) { return n + n; }
            public static void main(String[] args) {
                var items = List.of("abc", "first", "last");
                var sum = 0;
                for (var item : items) {
                    switch (item) {
                        case "abc": if (sum == 0) break; return;
                        default: sum += item.length();
                    }
                    if (sum > 0) break;
                }
                int[] numbers = { 3, 4 };
                for (var n : numbers) sum += n;
                var boxed = Long.valueOf(sum);
                System.out.println(twice(boxed == null ? 0 : boxed));
            }
        }"#;
    assert_eq!(compare_program("inferred-loop-break", source), b"24\n");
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
            assert!(String::from_utf8_lossy(&err.stderr).contains("requires 'value'"));
        }
    }
    assert_eq!(outputs[0], outputs[1]);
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
fn synchronized_blocks_release_monitors_on_each_exit() {
    let output = compare_program(
        "monitors",
        r#"package demo;
        public class Main {
            static int calls;
            static Object lock(Object lock) { calls++; return lock; }
            static boolean use(Object a, Object b, int action) {
                synchronized (lock(a)) {
                    synchronized (lock(b)) {
                        if (action == 1) return Thread.holdsLock(a) && Thread.holdsLock(b);
                        try {
                            if (action == 2) throw new IllegalStateException();
                        } catch (IllegalStateException | Error e) { throw e; }
                    }
                    System.out.println(Thread.holdsLock(b));
                }
                return Thread.holdsLock(a);
            }
            public static void main(String[] args) {
                Object a = new Object();
                Object b = new Object();
                System.out.println(use(a,b,0));
                System.out.println(use(a,b,1));
                try { use(a,b,2); } catch (IllegalStateException e) { System.out.println(Thread.holdsLock(a)); }
                try { use(a,null,1); } catch (NullPointerException e) { System.out.println(Thread.holdsLock(a)); }
                System.out.println(calls);
            }
        }"#,
    );
    assert_eq!(output, b"false\nfalse\ntrue\nfalse\nfalse\n8\n");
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
fn guarded_patterns_and_unboxed_method_references_match_javac() {
    let source = r#"package demo;
        import java.util.Comparator;
        public class Main {
            private static boolean enabled = true;
            static class Flags { static boolean ready() { return enabled; } }
            Long id;
            Main(long id) { this.id = id; }
            Long getId() { return id; }
            static final Comparator<? super Main> order = Comparator.comparingLong(Main::getId);
            boolean same(Object arg) {
                if (!(arg instanceof Main other)) return false;
                return Flags.ready() && order.compare(this, other) == 0;
            }
            public static void main(String[] args) {
                Main a = new Main(2L);
                System.out.println(a.same("x"));
                System.out.println(a.same(new Main(2L)));
                System.out.println(order.compare(a, new Main(9L)));
            }
        }"#;
    assert_eq!(
        compare_program("guarded-pattern", source),
        b"false\ntrue\n-1\n"
    );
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
fn final_locals_follow_assignment_and_scope_rules() {
    let source = r#"package demo; class Main {
        static int choose(boolean b) {
            final int n;
            if (b) n = 1; else n = 2;
            final var numbers = new int[]{n,3};
            int sum = 0;
            for (final int i : numbers) { final int value; value = i; sum += value; }
            { final int value = 4; sum += value; }
            { int value = 5; value++; sum += value; }
            return sum;
        }
        public static void main(String[] a) { System.out.println(choose(false)); }
    }"#;
    assert_eq!(compare_program("final-locals", source), b"15\n");
    let w = Workspace::new("invalid-final-local");
    let file = w.0.join("Bad.java");
    for body in [
        "final var x = 1; x++;",
        "final int x; if (b) x = 1; x = 2;",
        "final int x; try { x = 1; } catch (RuntimeException e) { x = 2; }",
        "for (final int x : new int[]{3}) { x += 1; }",
    ] {
        fs::write(
            &file,
            format!("class Bad {{ void f(boolean b) {{ {body} }} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let r = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!r.status.success(), "{body}");
        }
    }
}

#[test]
fn chained_collector_and_overloaded_lambda_match_javac() {
    let source = r#"package demo;
        import java.util.LinkedList;
        import java.util.List;
        import java.util.Set;
        import java.util.concurrent.Callable;
        import java.util.concurrent.ConcurrentHashMap;
        import java.util.stream.Collectors;
        class Main {
            static <R> R run(Callable<R> work) throws Exception { return work.call(); }
            static void run(Runnable work) { work.run(); }
            public static void main(String[] args) throws Exception {
                List<String> words = List.of("first", "last");
                String last = words.stream().collect(Collectors.toCollection(LinkedList::new))
                    .descendingIterator().next();
                String value = run(() -> { String text = last.trim(); return text; });
                run(() -> { System.out.println(value); });
                Set<String> seen = ConcurrentHashMap.newKeySet();
                System.out.println(seen.add(value));
                System.out.println(seen.add(last));
            }
        }"#;
    assert_eq!(
        compare_program("collector-lambda", source),
        b"last\ntrue\nfalse\n"
    );
}

#[test]
fn overloaded_constructors_supply_target_types_for_nested_calls() {
    let src = r#"package demo;
        import java.util.HashMap;
        import java.util.Map;
        import java.util.function.BinaryOperator;
        import java.util.function.Function;
        import java.util.stream.Collectors;
        import java.util.stream.Stream;
        class Main {
            final Map<String, String> values;
            Main(Map<String, String> values) { this.values = values; }
            Main(String... words) {
                this(Stream.of(words).collect(Collectors.toMap(String::trim, Function.identity())));
            }
            public static void main(String[] args) {
                Map<String, BinaryOperator<String>> ops = new HashMap<>(Map.of("add", (a, b) -> a + b));
                System.out.println(ops.get("add").apply("x", new Main(" y ").values.get("y")));
            }
        }"#;
    assert_eq!(compare_program("nested-overload-target", src), b"x y \n");
}

#[test]
fn generic_returns_combine_argument_and_target_bounds() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.Function;
        import java.util.stream.Collectors;
        class Main {
            static <A, B> List<B> map(Iterable<A> items, Function<? super A, ? extends B> f) {
                List<B> out = new ArrayList<>();
                for (A item : items) out.add(f.apply(item));
                return out;
            }
            static List<Number> mapped(List<Integer> ints) { return map(ints, i -> i); }
            static List<Number> collected(List<Integer> ints) {
                return ints.stream().collect(Collectors.toUnmodifiableList());
            }
            static int count(Collection<? extends Object> items) { return items.size(); }
            static int countUnknown(Collection<?> items) { return count(items); }
            public static void main(String[] args) {
                List<Integer> ints = List.of(3, 5);
                System.out.println(mapped(ints));
                System.out.println(collected(ints));
                System.out.println(countUnknown(ints));
            }
        }"#;
    assert_eq!(
        compare_program("generic-target-bounds", src),
        b"[3, 5]\n[3, 5]\n2\n"
    );
}

#[test]
fn nested_calls_use_known_bounds_and_preserve_standalone_argument_types() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.Function;
        import static java.util.stream.Collectors.joining;
        class Main {
            static <A,B> List<B> map(Iterable<A> items, Function<? super A,? extends B> fn) {
                List<B> out = new ArrayList<>();
                for (A item : items) out.add(fn.apply(item));
                return out;
            }
            static void print(List<Integer> lengths) { System.out.println(lengths); }
            static void lengths(Collection<String> words) {
                print(map(Objects.requireNonNullElse(words, List.of()), String::length));
            }
            public static void main(String[] args) {
                lengths(List.of("abc", "de"));
                lengths(null);
                System.out.println(List.of("a", "b").stream().collect(joining(" / ")).trim());
            }
        }"#;
    assert_eq!(
        compare_program("nested-argument-bounds", src),
        b"[3, 2]\n[]\na / b\n"
    );
}

#[test]
fn nested_collector_preserves_concrete_map_and_element_types() {
    let src = r#"package demo;
        import java.util.*;
        import static java.util.stream.Collectors.*;
        class Main {
            record Info(String name, int count) {}
            static List<Info> summarize(List<String> items) {
                return items.stream().collect(groupingBy(String::trim, LinkedHashMap::new, toList()))
                    .entrySet().stream().map(e -> new Info(e.getKey(), e.getValue().size())).toList();
            }
            public static void main(String[] args) {
                for (Info info : summarize(List.of(" two", "one", "two "))) {
                    System.out.println(info.name() + "=" + info.count());
                }
            }
        }"#;
    assert_eq!(
        compare_program("grouping-map-factory", src),
        b"two=2\none=1\n"
    );
}

#[test]
fn nested_collectors_and_comparators_infer_callback_types() {
    let src = r#"package demo;
        import java.util.Map;
        import java.util.Comparator;
        import java.util.stream.Collectors;
        class Main {
            static int keys;
            static int length(String key) { keys++; return key.length(); }
            static Map<String, Integer> sizes(Map<String, String> input) {
                return input.entrySet().stream().collect(
                    Collectors.toMap(Map.Entry::getKey, e -> e.getValue().length()));
            }
            public static void main(String[] args) {
                Map<String, String> input = Map.of("first", "abc", "b", "pq");
                Map<String, Integer> result = sizes(input);
                System.out.println(result.get("first").intValue());
                System.out.println(result.get("b").intValue());
                System.out.println(input.keySet().stream().max(Comparator.comparing(s -> length(s))).get());
                System.out.println(input.keySet().stream().max(Comparator.comparing(Main::length)).get());
                System.out.println(keys);
            }
        }"#;
    assert_eq!(
        compare_program("nested-collector", src),
        b"3\n2\nfirst\nfirst\n4\n"
    );
}

#[test]
fn boxed_operands_preserve_identity_and_unbox_before_the_next_operand() {
    let source = r#"package demo;
        class Main {
            static int calls;
            static long next() { calls++; return 7L; }
            public static void main(String[] args) {
                Long a = new Long(400);
                Long b = new Long(400);
                boolean yes = true;
                System.out.println(a == b);
                System.out.println(a == (yes ? 400L : 3L));
                System.out.println((a >= b) && (b > next()));
                System.out.println(a + b);
                System.out.println(7L - b);
                System.out.println(-b);
                Boolean flag = Boolean.FALSE;
                System.out.println(flag == false);
                Long missing = null;
                System.out.println(missing + "!");
                try { long n = missing + next(); } catch (NullPointerException ignored) {}
                try { boolean ok = missing == next(); } catch (NullPointerException ignored) {}
                System.out.println(calls);
            }
        }"#;
    assert_eq!(
        compare_program("boxed-operands", source),
        b"false\ntrue\ntrue\n800\n-393\n-400\ntrue\nnull!\n1\n"
    );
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
fn generic_arrays_keep_components_in_signatures_and_expressions() {
    let src = r#"package demo;
        import java.util.List;
        class Main<T extends Number> {
            public T[][] rows;
            public List<String>[] names;
            static <E> E first(E... values) {
                for (E value : values) return value;
                return null;
            }
            static int length(List<String>[] lists) { return lists[0].get(0).length(); }
            public static void main(String[] args) throws Exception {
                String[] names = { "abc" };
                System.out.println(first(names).length());
                System.out.println(first("abc", "x").length());
                System.out.println(Main.class.getField("rows").getGenericType().getTypeName());
                System.out.println(Main.class.getField("rows").getType().getName());
                System.out.println(Main.class.getField("names").getGenericType().getTypeName());
            }
        }"#;
    assert_eq!(
        compare_program("generic-arrays", src),
        b"3\n3\nT[][]\n[[Ljava.lang.Number;\njava.util.List<java.lang.String>[]\n"
    );
}

#[test]
fn constructor_references_create_fresh_instances_with_the_selected_overload() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Main {
            final String value;
            Main(Object s) { value = "object"; }
            Main(String s) { value = s; }
            public static void main(String[] args) {
                Supplier<List<String>> factory = ArrayList::new;
                List<String> a = factory.get();
                a.add("abc");
                System.out.println(factory.get().size());
                Function<String, Main> make = Main::new;
                System.out.println(make.apply("string").value);
                System.out.println(a.stream().map(Main::new).findFirst().get().value);
                List<String> b = Objects.requireNonNullElseGet(null, ArrayList::new);
                System.out.println(b.size());
            }
        }"#;
    assert_eq!(
        compare_program("constructor-references", src),
        b"0\nstring\nabc\n0\n"
    );
}

#[test]
fn unnamed_bindings_and_grouped_switch_patterns_match_javac() {
    let w = Workspace::new("unnamed-bindings");
    let source = w.0.join("Main.java");
    fs::write(
        &source,
        r#"package demo;
        import java.util.function.*;
        class Main {
            sealed interface Shape permits Pair, Other {}
            record Pair(String text) implements Shape {}
            record Other() implements Shape {}
            static int calls;
            static boolean ready() { return ++calls > 1; }
            static String classify(Object value) {
                return switch (value) {
                    case String _, CharSequence _ when ready() -> "text";
                    case Pair(_), Other _ -> "shape";
                    case null -> "null";
                    default -> "other";
                };
            }
            static int exhaustive(Shape s) {
                return switch (s) { case Pair(_), Other _ -> 1; };
            }
            public static void main(String[] args) {
                System.out.println(classify("first"));
                System.out.println(classify(new StringBuilder("second")));
                System.out.println(classify(new Other()));
                System.out.println(classify(new Pair(null)));
                System.out.println(classify(null));
                System.out.println(calls + exhaustive(new Other()));
                BinaryOperator<String> pick = (_, _) -> "unused";
                Function<String, String> once = _ -> pick.apply("a", "b");
                int _ = args.length, _ = args.length;
                try (var _ = new Closer(); Closer _ = new Closer()) { }
                try { throw new IllegalArgumentException(); }
                catch (IllegalArgumentException _) { System.out.println(once.apply("c")); }
            }
            static class Closer implements AutoCloseable {
                public void close() { System.out.println("close"); }
            }
        }"#,
    )
    .unwrap();
    let version = success(jdk("javac").arg("-version"));
    let jdk21 = String::from_utf8_lossy(&version.stdout).starts_with("javac 21");
    for reference in [true, false] {
        let out = w.0.join(if reference { "javac" } else { "ravac" });
        fs::create_dir(&out).unwrap();
        let compile = |input: &Path| {
            let mut compiler = if reference {
                jdk("javac")
            } else {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            };
            if jdk21 {
                compiler.args(["--enable-preview", "--release", "21"]);
            }
            compiler.arg("-d").arg(&out).arg(input);
            compiler
        };
        success(&mut compile(&source));
        if !reference {
            assert_eq!(
                &fs::read(out.join("demo/Main.class")).unwrap()[4..8],
                if jdk21 {
                    [255, 255, 0, 65]
                } else {
                    [0, 0, 0, default_release() + 44]
                }
            );
        }
        let result = success(
            jdk("java")
                .args(["--enable-preview", "-Xverify:all", "-cp"])
                .arg(&out)
                .arg("demo.Main"),
        );
        assert_eq!(
            result.stdout,
            b"other\ntext\nshape\nshape\nnull\n3\nclose\nclose\nunused\n"
        );
        let invalid = w.0.join("Bad.java");
        for labels in [
            "String _, Integer n",
            "Pair(var n), String _",
            "String _, 5",
            "CharSequence _, String _ when flag",
            "String _ when flag, Integer _",
            "String _, Object _",
        ] {
            fs::write(
                &invalid,
                format!(
                    "class Bad {{ record Pair(int n) {{}} int f(Object v, boolean flag) {{
                return switch(v) {{ case {labels} -> 1; default -> 0; }}; }} }}"
                ),
            )
            .unwrap();
            assert_eq!(
                compile(&invalid).output().unwrap().status.success(),
                jdk21 && labels == "CharSequence _, String _ when flag",
                "{labels}"
            );
        }
    }
}

#[test]
fn generic_bounds_match_javac_across_declarations_and_type_tests() {
    let w = Workspace::new("generic-bound-diagnostics");
    let source = w.0.join("Bounds.java");
    let mut expected = None;
    for reference in [true, false] {
        let out = w.0.join(if reference { "javac" } else { "ravac" });
        fs::create_dir(&out).unwrap();
        let compile = || {
            let mut command = if reference {
                jdk("javac")
            } else {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            };
            command
                .current_dir(&w.0)
                .args(["--release", "21", "-XDrawDiagnostics", "-d"])
                .arg(&out)
                .arg("Bounds.java");
            command
        };
        fs::write(
            &source,
            r#"class Bounds<R extends Runnable> {
            static class Box<T extends Number> {}
            static class Pair<X extends Number, Y extends X> {}
            class BadHeader<X extends Box<String>> {}
            class BadParent extends Box<String> {}
            Box<? extends String> upper;
            Box<? extends R> incompatibleClassBounds;
            Pair<? extends Integer, ? super Number> incompatibleCapture;
            Box<String> result(Box<? super String> lower) {
                Box<Box<String>> nested = null;
                return null;
            }
            boolean test(Object o) { return o instanceof Box<java.lang.String> b; }
        }"#,
        )
        .unwrap();
        let result = compile().output().unwrap();
        assert!(!result.status.success());
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        let errors = String::from_utf8(result.stderr).unwrap();
        if reference {
            assert_eq!(errors.matches("compiler.err.not.within.bounds").count(), 10);
            expected = Some(errors);
        } else {
            assert_eq!(Some(errors), expected);
        }

        fs::write(
            &source,
            r#"class Bounds<A extends Number, B extends Comparable<B>> {
            static class Box<T extends Number> {}
            static class Pair<X extends Number, Y extends X> {}
            interface Left<X> {}
            interface Right<X> {}
            class Mutual<P extends Left<Q> & Right<P>, Q extends Right<P> & Left<Q>> {}
            class Derived<P extends Left<Q> & Right<P>, Q extends Right<P> & Left<Q>>
                    extends Mutual<P, Q> {}
            Pair<A, ? super Integer> dependentLowerBound;
            Pair<? super Integer, ? extends Number> compatibleCapture;
            static class Dep<X, Y extends X> {}
            Dep<B, ? super String> recursiveLowerBound;
            static <T extends Number> boolean test(Box<T> value) {
                Object o = value;
                return o instanceof Box<?> && value instanceof Box<T>;
            }
            public static void main(String[] args) {
                Box<? super Integer> box = new Box<Number>();
                System.out.println(test(box));
            }
        }"#,
        )
        .unwrap();
        success(&mut compile());
        assert_eq!(
            success(
                jdk("java")
                    .args(["-Xverify:all", "-cp"])
                    .arg(&out)
                    .arg("Bounds")
            )
            .stdout,
            b"true\n"
        );
    }
}

#[test]
fn nested_record_switch_preserves_component_combinations() {
    let w = Workspace::new("nested-record-coverage");
    let source = w.0.join("Main.java");
    let template = r#"package demo;
class Main {
    sealed interface I permits A, B {}
    record A() implements I {}
    record B() implements I {}
    record Pair(I x, I y) {}
    record Box(Pair p) {}
    static int score(Box box) {
        return switch (box) {
            case Box(Pair(A a, A b)) -> 1;
            case Box(Pair(A a, B b)) -> 2;
            case Box(Pair(B a, A b)) -> 3;
            case Box(Pair(B a, B b)) -> 4;
        };
    }
    public static void main(String[] args) {
        I[] values = {new A(), new B()};
        for (I x : values) for (I y : values)
            System.out.println(score(new Box(new Pair(x, y))));
        try { score(new Box(new Pair(null, new A()))); }
        catch (MatchException expected) { System.out.println("unmatched"); }
    }
}"#;
    let mut expected_errors = Vec::new();
    for reference in [true, false] {
        let out = w.0.join(if reference { "javac" } else { "ravac" });
        fs::create_dir(&out).unwrap();
        let compile = || {
            let mut cmd = if reference {
                jdk("javac")
            } else {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            };
            cmd.current_dir(&w.0)
                .args(["--release", "21", "-XDrawDiagnostics", "-d"])
                .arg(&out)
                .arg("Main.java");
            cmd
        };
        fs::write(&source, template).unwrap();
        success(&mut compile());
        assert_eq!(execute(&out).stdout, b"1\n2\n3\n4\nunmatched\n");
        for (index, replacement) in [
            "",
            "case Box(Pair(A x, B y)) -> 4;",
            "case Box(Pair(B x, B y)) when false -> 4;",
        ]
        .iter()
        .enumerate()
        {
            fs::write(
                &source,
                template.replace("case Box(Pair(B a, B b)) -> 4;", replacement),
            )
            .unwrap();
            let result = compile().output().unwrap();
            assert!(!result.status.success());
            if reference {
                expected_errors.push(result.stderr);
            } else {
                assert_eq!(
                    String::from_utf8_lossy(&result.stderr),
                    String::from_utf8_lossy(&expected_errors[index])
                );
            }
        }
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
fn recursive_and_dependent_type_bounds_preserve_java_types() {
    let src = r#"package demo;
        class Main {
            enum Key { ONE, TWO }
            static <E extends Enum<E>> String firstName(E... values) {
                for (E e : values) return e.name();
                return "";
            }
            static <T extends CharSequence, U extends T> T same(U input) { return input; }
            public static void main(String[] args) throws Exception {
                System.out.println(firstName(Key.TWO, Key.ONE));
                String s = same("value");
                System.out.println(s);
                System.out.println(Main.class.getDeclaredMethod("same", CharSequence.class)
                    .getTypeParameters()[1].getBounds()[0].getTypeName());
            }
        }"#;
    assert_eq!(
        compare_program("recursive-and-dependent-bounds", src),
        b"TWO\nvalue\nT\n"
    );
}

#[test]
fn intersection_bounds_preserve_interface_methods_and_inferred_results() {
    let src = r#"package demo;
        import java.util.List;
        import java.util.Objects;
        import java.util.stream.Stream;
        class Main {
            static class Base {
                int base() { return 3; }
                int pick(Object ignored) { return 10; }
            }
            interface Extra {
                int extra();
                default int pick(String ignored) { return 20; }
            }
            static class One extends Base implements Extra { public int extra() { return 5; } }
            static class Two extends Base implements Extra { public int extra() { return 8; } }
            static class Box<T extends Base & Extra> {
                int read(T v) { return v.base() + v.extra(); }
                int map(List<T> v) { return v.stream().map(Extra::extra).findFirst().orElseThrow(); }
                int pick(T v) {
                    java.util.function.BiFunction<T, String, Integer> f = Base::pick;
                    return f.apply(v, "") + v.pick("");
                }
            }
            static Extra choose(One one, Two two) {
                return Stream.of(one, two).filter(Objects::nonNull).findFirst().orElseThrow(IllegalStateException::new);
            }
            public static void main(String[] args) throws Exception {
                Box<One> box = new Box<>();
                System.out.println(box.read(new One()));
                System.out.println(box.map(List.of(new One())));
                System.out.println(box.pick(new One()));
                System.out.println(choose(null, new Two()).extra());
                System.out.println("value=" + Objects.requireNonNullElse(nullInteger(), "open"));
                System.out.println(Box.class.getTypeParameters()[0].getBounds().length);
            }
            static Integer nullInteger() { return null; }
        }"#;
    assert_eq!(
        compare_program("intersection-bounds", src),
        b"8\n5\n30\n8\nvalue=open\n2\n"
    );
}

#[test]
fn bounded_wildcards_use_the_declared_upper_bound() {
    let src = r#"package demo;
        import java.util.EnumSet;
        import java.util.List;
        class Main {
            enum Color { RED, BLUE }
            static class Box<T extends Number> {}
            static List<Box<?>> nested(List<Box<? extends Number>> boxes) { return boxes; }
            static List<Box<? extends Number>> back(List<Box<?>> boxes) { return boxes; }
            static List<String> names(EnumSet<?> values) {
                return values.stream().map(v -> v.name()).toList();
            }
            public static void main(String[] args) {
                System.out.println(names(EnumSet.of(Color.BLUE)));
                System.out.println(nested(back(List.of(new Box<Integer>()))).size());
            }
        }"#;
    assert_eq!(
        compare_program("declared-wildcard-bound", src),
        b"[BLUE]\n1\n"
    );
    let w = Workspace::new("narrower-wildcard-bound");
    let file = w.0.join("Bad.java");
    fs::write(
        &file,
        "import java.util.List; class Bad<T extends Number> {
        List<Bad<?>> f(List<Bad<? extends Integer>> items) { return items; }
    }",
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
                .success()
        );
    }
}

#[test]
fn wildcard_streams_and_overloaded_calls_with_branches_match_javac() {
    let src = r#"package demo;
        import java.util.List;
        class Main {
            static class Parent { String label() { return "abc"; } }
            static class Child extends Parent implements Runnable { public void run() { System.out.println("ran"); } }
            static int calls;
            static String next() { calls++; return "!"; }
            static void show(List<? extends Parent> items) {
                for (Parent p : items) ((Runnable)p).run();
                StringBuilder b = new StringBuilder();
                items.stream().map(Parent::label).map(s -> s.substring(1))
                    .forEach(s -> b.append(s).append(s.length() > 1 ? next() : "no"));
                System.out.println(b.toString() + calls);
            }
            public static void main(String[] args) { List<Child> children = List.of(new Child()); show(children); }
        }"#;
    assert_eq!(
        compare_program("wildcard-overloaded-branch", src),
        b"ran\nbc!1\n"
    );
}

#[test]
fn generic_callback_inputs_follow_prior_arguments() {
    let src = r#"package demo;
        import java.util.List;
        import java.util.function.BiFunction;
        class Main {
            static <A, B, R> R zip(List<A> a, List<B> b, BiFunction<? super A, ? super B, R> f) {
                return f.apply(a.get(0), b.get(0));
            }
            static void print(long value) { System.out.println(value); }
            static void print(List<Long> values) { System.out.println(values.get(0).longValue()); }
            public static void main(String[] args) {
                List<Integer> a = List.of(6);
                List<Integer> b = List.of(7);
                System.out.println(zip(a, b, (x,y) -> x * y).intValue());
                print(List.of(12L));
            }
        }"#;
    assert_eq!(compare_program("generic-prefix", src), b"42\n12\n");
}

#[test]
fn rethrow_preserves_uncaught_checked_types() {
    let src = r#"package demo;
        import java.io.IOException;
        import java.sql.SQLException;
        class Main {
            static void fail(int i) throws IOException, SQLException {
                if (i == 0) throw new IOException();
                if (i == 1) throw new SQLException();
                throw new IllegalArgumentException();
            }
            static void test(int i) throws IOException {
                try {
                    try { fail(i); } catch (SQLException e) { System.out.println("sql"); }
                } catch (Exception e) { throw e; }
            }
            public static void main(String[] args) {
                for (int i = 0; i < 3; i++) {
                    try { test(i); }
                    catch (IOException e) { System.out.println("io"); }
                    catch (RuntimeException e) { System.out.println("runtime"); }
                }
            }
        }"#;
    assert_eq!(
        compare_program("precise-rethrow", src),
        b"io\nsql\nruntime\n"
    );

    let workspace = Workspace::new("reassigned-rethrow");
    let file = workspace.0.join("Bad.java");
    fs::write(&file, "class Bad { static void f(boolean flag) { try { throw new RuntimeException(); } catch (Exception e) { if (flag) throw e; e = new Exception(); } } }").unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !compiler
                .arg("-d")
                .arg(&workspace.0)
                .arg(&file)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn inherited_constants_and_branching_varargs_match_javac() {
    let src = r#"package demo;
        class Main {
            interface Base { String KEY = "key"; }
            interface Left extends Base {}
            interface Right extends Base {}
            static class Both implements Left, Right {}
            static void log(String s, Object a, Object b) { System.out.println(s + a + b); }
            static void log(String s, Object... values) { System.out.println(s + values.length); }
            public static void main(String[] args) {
                log(Both.KEY, "A", args.length == 0 ? "B" : "C");
                log(Right.KEY, "A", "B", args.length == 0 ? "C" : "D");
            }
        }"#;
    assert_eq!(compare_program("inherited-varargs", src), b"keyAB\nkey3\n");
}

#[test]
fn stream_flat_map_infers_nested_results_and_typed_parameters() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            int first = 4, second = first + 2;
            String label;
            public static void main(String[] args) {
                Main m = new Main();
                m.label = m.second + (m.first < m.second ? "x" : "y");
                List<String> texts = List.of("bbbb", "a");
                List<Integer> sizes = texts.stream()
                    .flatMap(s -> List.of(s.length()).stream()).toList();
                System.out.println(m.label);
                System.out.println(sizes.get(1).intValue());
                System.out.println(texts.stream().min(Comparator.comparing((String s) -> s.length())).get());
            }
        }"#;
    assert_eq!(compare_program("flat-map-typed", src), b"6x\n1\na\n");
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
fn array_constructor_references_adapt_raw_generic_components() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Main {
            static <T> List<T>[] array(List<List<T>> rows) { return rows.toArray(List[]::new); }
            public static void main(String[] args) {
                List<List<String>> rows = List.of(List.of("word"));
                List<String>[] words = array(rows);
                System.out.println(words[0].get(0).length());
                IntFunction<List<String>[]> create = ArrayList[]::new;
                System.out.println(create.apply(3).getClass().getComponentType().getSimpleName());
            }
        }"#;
    assert_eq!(
        compare_program("raw-array-reference", src),
        b"4\nArrayList\n"
    );
    let w = Workspace::new("invalid-raw-array-reference");
    let file = w.0.join("Main.java");
    for array in ["Set[]::new", "Object[]::new"] {
        fs::write(&file, src.replace("ArrayList[]::new", array)).unwrap();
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
                "{array}"
            );
        }
    }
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
fn casts_target_lambdas_and_unbox_boolean_results() {
    let src = r#"package demo;
        import java.util.function.*;
        class Parent { Object flag() { return Boolean.TRUE; } }
        class Main extends Parent {
            boolean test() { return (boolean) (Boolean) super.flag(); }
            static <T> T same(T x) { return x; }
            public static void main(String[] args) {
                System.out.println(same((BiFunction<Integer, Integer, Integer>)
                    (x, y) -> x + y).apply(3, 4));
                System.out.println(same((IntSupplier) () -> 8).getAsInt());
                System.out.println(same((IntUnaryOperator) x -> x + 1).applyAsInt(8));
                Object value = Boolean.FALSE;
                System.out.println((boolean) value);
                System.out.println(new Main().test());
                try { value = "x"; System.out.println((boolean) value); }
                catch (ClassCastException e) { System.out.println("cast"); }
                try { value = null; System.out.println((boolean) value); }
                catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#;
    assert_eq!(
        compare_program("cast-operands", src),
        b"7\n8\n9\nfalse\ntrue\ncast\nnull\n"
    );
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
fn other_arguments_disambiguate_overloaded_method_references() {
    let src = r#"package demo;
        import java.util.function.Function;
        import java.util.function.Supplier;
        class Main {
            static String build(Function<String, String> f, String value) { return f.apply(value); }
            static int build(Function<Integer, Integer> f, Supplier<Integer> value) {
                return f.apply(value.get());
            }
            static String render(String s) { return s.trim(); }
            static Integer render(Integer i) { return i + 3; }
            static Supplier<Integer> number() { System.out.println("number"); return () -> 5; }
            public static void main(String[] args) {
                System.out.println(build(Main::render, number()));
                System.out.println(build(Main::render, " text "));
            }
        }"#;
    assert_eq!(
        compare_program("overload-functional-siblings", src),
        b"number\n8\ntext\n"
    );
}

#[test]
fn diamond_captures_generic_arguments_in_anonymous_and_named_classes() {
    let src = r#"package demo;
        import java.util.*;
        class Main {
            static abstract class Reader<T> { abstract T read(); }
            static <T> T get(Class<T> token, Reader<? extends T> reader) { return reader.read(); }
            static <T> Reader<T> capture(T value) {
                return new Reader<>() { T read() { return value; } };
            }
            static <A,B> List<B> map(Iterable<A> rows, java.util.function.Function<? super A,? extends B> fn) {
                var result = new ArrayList<B>();
                for (A row : rows) result.add(fn.apply(row));
                return result;
            }
            static List<String> rows() { return List.of("hello"); }
            static List<Long> scores() {
                return map(rows(), new java.util.function.Function<>() {
                    public Long apply(String s) { return (long)s.length(); }
                });
            }
            public static void main(String[] args) {
                System.out.println(get(String.class, new Reader<>() { String read() { return "ok"; } }));
                System.out.println(capture("xyz").read().length());
                System.out.println(new ArrayList<>(List.of("four")).get(0).length());
                System.out.println(scores());
            }
        }"#;
    assert_eq!(compare_program("diamond-capture", src), b"ok\n3\n4\n[5]\n");
}

#[test]
fn conditional_array_index_evaluates_receiver_once_before_index() {
    let src = r#"package demo;
        class Main {
            static int[] values = {11, 22};
            static int[] array() { System.out.println("array"); return values; }
            static boolean select(int n) { System.out.println(n); return n < 0; }
            public static void main(String[] args) {
                int first = array()[select(-1) ? 1 : 0];
                array()[select(0) ? 1 : 0] = first + 5;
                System.out.println(values[0]);
            }
        }"#;
    assert_eq!(
        compare_program("conditional-index", src),
        b"array\n-1\narray\n0\n27\n"
    );
}

#[test]
fn common_generic_supertypes_preserve_shared_bounds_through_nested_calls() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            interface Item { String name(); }
            record A(String name) implements Item {}
            record B(String name) implements Item {}
            record C(String name) implements Item {}
            static <T> T choose(T first, T second) { return second; }
            static List<String> collect(List<A> as, List<B> bs) {
                return Stream.of(as.stream(), bs.stream()).flatMap(s -> s).map(Item::name).toList();
            }
            static void consume(List<? super Number> a, List<? super Integer> b) {
                List<List<? super Number>> x = List.of(a);
                List<List<? super Integer>> y = List.of(b);
                choose(x, y).get(0).add(7);
            }
            public static void main(String[] args) {
                var as = List.of(new A("a"));
                var bs = List.of(new B("b"));
                System.out.println(collect(as, bs));
                var more = Stream.concat(Stream.concat(as.stream(), bs.stream()), Stream.of(new C("c")));
                System.out.println(more.map(Item::name).toList());
                var nested = choose(List.of(as), List.of(bs));
                System.out.println(nested.get(0).get(0).name());
                System.out.println(choose(1L, 2).longValue());
                List<Number> dest = new ArrayList<>();
                consume(new ArrayList<Object>(), dest);
                System.out.println(dest);
            }
        }"#;
    assert_eq!(
        compare_program("nested-common-types", src),
        b"[a, b]\n[a, b, c]\nb\n2\n[7]\n"
    );
    let w = Workspace::new("nested-common-type-write");
    let file = w.0.join("Main.java");
    for (valid, invalid) in [
        (
            "System.out.println(nested.get(0).get(0).name());",
            r#"nested.get(0).add(new A("x"));"#,
        ),
        (
            "System.out.println(nested.get(0).get(0).name());",
            "nested.get(0).get(0).missing();",
        ),
        ("choose(x, y).get(0).add(7);", "choose(a, b).add(7);"),
    ] {
        fs::write(&file, src.replace(valid, invalid)).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !cmd.arg("-d")
                    .arg(&w.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{cmd:?}"
            );
        }
    }
}

#[test]
fn covariant_arguments_contribute_lower_bounds_across_the_whole_call() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            interface Item { String name(); }
            record A(String name) implements Item {}
            record B(String name) implements Item {}
            static <T> T pick(Iterable<? extends T> first, Iterable<? extends T>... more) {
                return more[more.length - 1].iterator().next();
            }
            static <T> void copy(List<T> into, List<? extends T> from) { into.addAll(from); }
            static <T> Stream<T> blank() { return Stream.empty(); }
            static List<String> names(List<A> as, List<B> bs) {
                return Stream.concat(as.stream(), bs.stream()).map(Item::name).toList();
            }
            public static void main(String[] args) {
                A a = new A("a"); B b = new B("b");
                System.out.println(names(List.of(a), List.of(b)));
                System.out.println(Stream.concat(Stream.of(b), Stream.of(a)).map(Item::name).toList());
                System.out.println(Stream.concat(blank(), Stream.of(b)).map(B::name).toList());
                System.out.println(Stream.concat(Stream.of(a), Stream.empty()).map(A::name).toList());
                System.out.println(Stream.concat(Stream.of("a"), Stream.of("b", "c").map(String::trim)).toList());
                System.out.println(pick(List.of(a), List.of(b), List.of(a)).name());
                List<Item> items = new ArrayList<>();
                copy(items, List.of(b));
                System.out.println(items.get(0).name());
            }
        }"#;
    assert_eq!(
        compare_program("covariant-arguments", src),
        b"[a, b]\n[b, a]\n[b]\n[a]\n[a, b, c]\na\nb\n"
    );
    let w = Workspace::new("invariant-destination");
    let file = w.0.join("Main.java");
    fs::write(&file, src.replace("List<Item> items", "List<A> items")).unwrap();
    for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !cmd.arg("-d")
                .arg(&w.0)
                .arg(&file)
                .output()
                .unwrap()
                .status
                .success(),
            "{cmd:?}"
        );
    }
}

#[test]
fn standalone_generic_calls_resolve_unused_parameters_from_upper_bounds() {
    let src = r#"package demo;
        import java.util.*;
        class Main {
            static <T> List<T> items(String name) { return new ArrayList<>(); }
            static <U extends Number, T extends U> List<T> numbers() { return new ArrayList<>(); }
            public static void main(String[] args) {
                var mixed = items("x");
                mixed.add(42);
                mixed.add("ok");
                System.out.println(mixed);
                System.out.println(numbers().add(3.0));
                List<String> typed = items("x");
                typed.add("typed");
                System.out.println(typed.get(0).length());
            }
        }"#;
    assert_eq!(
        compare_program("standalone-upper-bound", src),
        b"[42, ok]\ntrue\n5\n"
    );
    let workspace = Workspace::new("standalone-upper-bound-negative");
    let file = workspace.0.join("Main.java");
    for invalid in [r#"numbers().add("x");"#, r#"String s = items("x").get(0);"#] {
        fs::write(&file, src.replace("mixed.add(42);", invalid)).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !cmd.arg("-d")
                    .arg(&workspace.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{invalid}"
            );
        }
    }
}

#[test]
fn functional_varargs_infer_element_types_and_prefer_fixed_arity() {
    let src = r#"package demo;
        import java.util.function.*;
        class Main {
            static <T> int count(T item, Predicate<? super T>... tests) {
                int count = 0;
                for (Predicate<? super T> test : tests) if (test.test(item)) count++;
                return count;
            }
            static <T> T first(Supplier<T>... suppliers) { return suppliers[0].get(); }
            static String pick(Runnable r) { return "fixed"; }
            static String pick(Supplier<String>... ss) { return "varargs"; }
            static String text() { return "ok"; }
            public static void main(String[] args) {
                System.out.println(count("test", String::isEmpty, s -> s.length() > 3));
                System.out.println(pick(() -> text()));
                System.out.println(pick(Main::text, Main::text));
                System.out.println(first(() -> "abc", Main::text).length());
                System.out.println(first(() -> Integer.valueOf(2), () -> Long.valueOf(3)).longValue());
                Supplier<CharSequence> chars = () -> "abc";
                System.out.println(first(chars, () -> "x").length() + first(() -> "y", chars).length());
            }
        }"#;
    assert_eq!(
        compare_program("functional-varargs", src),
        b"1\nfixed\nvarargs\n3\n2\n4\n"
    );
}

#[test]
fn varargs_factories_infer_from_elements_and_forwarded_arrays() {
    let src = r#"package demo;
        import java.util.*;
        class Main {
            record Cell<T>(T value) {}
            static <T> Cell<T> cell(T value) { return new Cell<>(value); }
            static <T> T first(Cell<T>... cells) { return first(Set.of(), cells); }
            static <T> T first(Set<T> seen, Cell<T>... cells) { return cells[0].value(); }
            static String row(Cell<Object>... cells) {
                return cells.length + "/" + cells[0].value();
            }
            static Cell<Object>[] same(Cell<Object>... cells) { return cells; }
            public static void main(String[] args) {
                System.out.println(first(cell("text")).length());
                System.out.println(row(cell("one")));
                System.out.println(row(cell("two"), cell(3)));
                System.out.println(row(same(cell("array"), cell(4))));
            }
        }"#;
    assert_eq!(
        compare_program("varargs-forward-array", src),
        b"4\n1/one\n2/two\n2/array\n"
    );
}

#[test]
fn generic_calls_infer_types_before_storing_conditional_arguments() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.*;
        import java.util.stream.*;
        class Main {
            static int order;
            static String mark(int n) { order = order * 10 + n; return "x"; }
            static <T,R> R apply(T value, Function<T,R> f) { return f.apply(value); }
            static String apply(int n, IntFunction<String> f) { return f.apply(n); }
            static Map<String,?> map(boolean b) {
                return Map.of(mark(1), b ? mark(2) : mark(9), "other", mark(3));
            }
            public static void main(String[] args) {
                System.out.println(map(true).get("other") + "/" + order);
                System.out.println(apply(order == 123 ? " text " : "no", String::trim));
                Set<String> values = Stream.of("first").flatMap(s -> Stream.ofNullable(s != null ? s : null))
                    .collect(Collectors.toSet());
                System.out.println(values);
            }
        }"#;
    assert_eq!(
        compare_program("conditional-inference", src),
        b"x/123\ntext\n[first]\n"
    );
}

#[test]
fn wildcard_factory_targets_preserve_the_other_type_arguments() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            static <T> List<T> query(Map<String,?> filters, Class<T> type) {
                return List.of(type.cast("text"));
            }
            static <K,V extends N,N extends Number> Map<K,V> bounded() { return Map.of(); }
            static String inspect(Map<String,?> values) { return "map"; }
            static String inspect(Object value) { return "object"; }
            public static void main(String[] args) {
                System.out.println(query(Map.of(), String.class).stream().map(s -> s.trim()).collect(Collectors.toSet()));
                System.out.println(inspect(bounded()));
            }
        }"#;
    assert_eq!(
        compare_program("wildcard-factory-target", src),
        b"[text]\nmap\n"
    );
}

#[test]
fn generic_calls_target_diamond_arguments_using_source_and_binary_signatures() {
    let w = Workspace::new("diamond-invocation-target");
    let api = w.0.join("Api.java");
    let main = w.0.join("Main.java");
    fs::write(
        &api,
        r#"package demo; import java.util.*;
        class Api {
            static <T> T invoke(Map<String,String> headers, Map<Integer,T> values, T value) {
                values.put(1, value); return values.get(1);
            }
            static <T> T first(Map<Integer,T> values, List<? extends T> source) {
                values.put(1, source.get(0)); return values.get(1);
            }
            static String pick(Object x) { return "object"; }
            static String pick(List<String> x) { return "list"; }
            static String pick(Set<Integer> x) { return "set"; }
            static void run(Runnable r) { r.run(); }
        }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo; import java.util.*;
        class Main {
            record Show<T extends Number>(Class<T> type) implements Runnable {
                public void run() { System.out.println(type.getSimpleName()); }
            }
            record Box<T extends Comparable<T>>(int number) {}
            public static void main(String[] args) {
                System.out.println(Api.invoke(new HashMap<>(), new TreeMap<>(), 4).intValue());
                System.out.println(Api.pick(new ArrayList<>()));
                System.out.println(Api.pick(new HashSet<>()));
                System.out.println(Api.first(new HashMap<>(), new ArrayList<>(List.of("letters"))).length());
                Collection<Long> values = List.of(5L);
                System.out.println(List.copyOf(new HashSet<>(values)).get(0).longValue());
                Class<? extends Number> type = Double.class;
                Api.run(new Show<>(type));
                Map<?,?> copy = new TreeMap<>(Map.of("x","copied"));
                Box<?> box = new Box<>(3);
                System.out.println(copy.get("x") + "/" + box.number());
            }
        }"#,
    )
    .unwrap();
    for (dir, javac, binary) in [
        ("ref", true, false),
        ("source", false, false),
        ("binary", false, true),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        let mut compiler = if javac {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        if binary {
            success(jdk("javac").arg("-d").arg(&out).arg(&api));
            compiler.arg("-cp").arg(&out);
        } else {
            compiler.arg(&api);
        }
        success(compiler.arg("-d").arg(&out).arg(&main));
        assert_eq!(
            execute(&out).stdout,
            b"4\nlist\nset\n7\n5\nDouble\ncopied/3\n"
        );
    }
}

#[test]
fn nested_generic_results_use_the_selected_invocation_parameter() {
    let src = r#"package demo;
        import java.util.*;
        class Main {
            record Source(Object value) {
                <T> T get(String key) { return (T)value; }
            }
            static String wrap(String value) { return value.trim(); }
            static int length(String[] values) { return values.length; }
            static String pick(String value) { return "string"; }
            static String pick(Object value) { return "object"; }
            interface First {}
            interface Reader { <T> T read(); }
            static class Input implements First, Reader { public <T> T read() { return null; } }
            static <S extends First & Reader> String read(S s) { return pick(s.read()); }
            static <T> T id(T value) { return value; }
            static long plus(long n) { return n + 2; }
            static boolean check(boolean b) { return b; }
            static List<String> names(List<Source> inputs) {
                return inputs.stream().map(s -> { String text = wrap(s.get("name")); return text; }).toList();
            }
            public static void main(String[] args) {
                System.out.println(names(List.of(new Source(" abc "))));
                System.out.println(pick(new Source("x").get("key")));
                System.out.println(pick(id(null)));
                System.out.println(read(new Input()));
                System.out.println(plus(new Source(6L).get("n")));
                System.out.println(check(new Source(true).get("b")));
                System.out.println(length(new Source(new String[]{"a","b"}).get("array")));
                try { wrap(new Source(123).get("name")); }
                catch (ClassCastException e) { System.out.println("wrong type"); }
            }
        }"#;
    assert_eq!(
        compare_program("nested-parameter-target", src),
        b"[abc]\nstring\nstring\nstring\n8\ntrue\n2\nwrong type\n"
    );
    let w = Workspace::new("ambiguous-nested-return");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        src.replace("static String pick(Object", "static String pick(Integer"),
    )
    .unwrap();
    for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !cmd.arg("-d")
                .arg(&w.0)
                .arg(&file)
                .output()
                .unwrap()
                .status
                .success(),
            "{cmd:?}"
        );
    }
}

#[test]
fn nested_varargs_infer_array_elements_before_typing_lambda() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.Function;
        class Main {
            enum Account { FIRST, SECOND }
            static <A,B> B first(Iterable<A> items, Function<? super A,? extends B> f) {
                return f.apply(items.iterator().next());
            }
            public static void main(String[] args) {
                String name = first(Arrays.asList(Account.values()), account -> account.name());
                System.out.println(name);
            }
        }"#;
    assert_eq!(compare_program("generic-array-lambda", src), b"FIRST\n");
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
fn overload_inference_observes_final_field_initialization_at_the_call_site() {
    let src = r#"package demo;
        class Main {
            final String text;
            static final String label;
            static { label = "label"; print(label.isEmpty() ? 0 : 1); }
            Main(String input) {
                text = input;
                print(text.isEmpty() ? "empty" : text);
                int n;
                print((n = 4) > 0 ? n : -1);
                System.out.println(n);
            }
            static void print(String s) { System.out.println(s); }
            static void print(int n) { System.out.println(n); }
            public static void main(String[] args) { new Main("ready"); }
        }"#;
    assert_eq!(
        compare_program("initialized-overload-field", src),
        b"1\nready\n4\n4\n"
    );
    let w = Workspace::new("uninitialized-overload-field");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        src.replace("text = input;", "")
            .replace("int n;", "text = input; int n;"),
    )
    .unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("text"));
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
fn inaccessible_overloads_are_excluded_from_calls_constructors_and_references() {
    let w = Workspace::new("accessible-overloads");
    let api = w.0.join("Api.java");
    let main = w.0.join("Main.java");
    fs::write(
        &api,
        r#"package lib;
        public class Api {
            public final String value;
            public Api(Object x) { value = "public"; }
            protected Api(int x) { value = "anonymous"; }
            private Api(String x) { value = "private"; }
            String pick(String x) { return "package"; }
            protected String pick(CharSequence x) { return "protected"; }
            public String pick(Object x) { return "public"; }
            public static String local() { return new Api("").value; }
        }
    "#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        import lib.Api;
        import java.util.function.*;
        class Main extends Api {
            Main() { super("x"); }
            class Nested {
                Function<String,String> reader() { return Main.this::pick; }
            }
            public static void main(String[] args) {
                Api api = new Api("x");
                Function<String,Api> create = Api::new;
                System.out.println(api.value + "/" + create.apply("").value + "/" + Api.local());
                System.out.println(Caller.anonymous().value);
                System.out.println(new Main().new Nested().reader().apply(""));
                System.out.println(Caller.call(api));
            }
        }
        class Caller {
            static Api anonymous() { return new Api(1) {}; }
            static String call(Api a) {
                BiFunction<Api,String,String> pick = Api::pick;
                Function<String,String> bound = a::pick;
                StringBuilder b = new StringBuilder("a");
                b.append(new StringBuilder("b"));
                BiConsumer<StringBuilder,StringBuilder> append = StringBuilder::append;
                append.accept(b, new StringBuilder("c"));
                return a.pick("") + "/" + pick.apply(a,"") + "/" + bound.apply("") + "/" + b;
            }
        }
    "#,
    )
    .unwrap();
    for (mut compiler, dir) in [
        (jdk("javac"), "ref"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(compiler.arg("-d").arg(&out).arg(&api).arg(&main));
        assert_eq!(
            execute(&out).stdout,
            b"public/public/private\nanonymous\nprotected\npublic/public/public/abc\n"
        );
    }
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
fn inherited_fields_and_implicit_calls_use_receiver_type_arguments() {
    let w = Workspace::new("generic-member-receiver");
    let base = w.0.join("Base.java");
    let main = w.0.join("Main.java");
    fs::write(
        &base,
        r#"package demo;
        interface Store<T> { default T pass(T item) { return item; } }
        public class Base<E> implements Store<E> {
            protected E value;
            protected E[] items;
            protected java.util.List<E> list;
        }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        class Middle<U> extends Base<U> {
            U echo(U item) { return this.pass(item); }
        }
        class Main extends Middle<String> {
            int run(Base<String> other) {
                items = new String[]{"ab"};
                other.list = java.util.List.of("abc");
                String stored = (other.value = pass(items[0]));
                return stored.length() + echo(value).length() + other.list.get(0).length();
            }
            public static void main(String[] args) {
                Main m = new Main();
                System.out.println(m.run(m));
            }
        }"#,
    )
    .unwrap();
    for (dir, binary, reference) in [
        ("javac", false, true),
        ("source", false, false),
        ("classpath", true, false),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        let mut compiler = if reference {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        compiler.arg("-d").arg(&out).arg(&main);
        if binary {
            success(jdk("javac").arg("-d").arg(&out).arg(&base));
            compiler.arg("-cp").arg(&out);
        } else {
            compiler.arg(&base);
        }
        success(&mut compiler);
        assert_eq!(execute(&out).stdout, b"7\n");
        let bad = w.0.join("Bad.java");
        fs::write(
            &bad,
            "package demo; class Bad extends Base<String> { void set(Object x) { value = x; } }",
        )
        .unwrap();
        let mut check = if reference {
            jdk("javac")
        } else {
            Command::new(env!("CARGO_BIN_EXE_ravac"))
        };
        assert!(
            !check
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&bad)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn mixed_static_and_instance_overloads_evaluate_the_qualifier_once() {
    let output = compare_program(
        "mixed-static",
        r#"package demo;
        class Main {
            static int order;
            static int choose(int n) { return n + 1; }
            int choose(String s) { return s.length(); }
            static Main receiver() { order = order * 10 + 2; return null; }
            static int argument() { order = order * 10 + 3; return order; }
            int instanceCall() { return choose("abc"); }
            public static void main(String[] args) {
                System.out.println(receiver().choose(order == 2 ? argument() : 0));
                System.out.println(order);
                System.out.println(new Main().instanceCall());
                System.out.println(choose(4));
            }
        }"#,
    );
    assert_eq!(output, b"24\n23\n3\n5\n");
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
fn compound_updates_preserve_addresses_values_and_shift_widths() {
    let output = compare_program(
        "compound-targets",
        r#"package demo;
        class Main {
            static Main instance = new Main();
            static int calls;
            static int[] numbers = {7};
            String label;
            long count = 4L;
            static Main get() { calls++; return instance; }
            static int index() { calls++; return 0; }
            static int replace() { numbers = new int[]{99}; return 5; }
            static int touch() { calls += 10; return 1; }
            public static void main(String[] args) {
                int[] before = numbers;
                int n = (numbers[index()] *= calls == 1 ? replace() : 0);
                System.out.println(n + ":" + before[0] + ":" + numbers[0]);
                System.out.println(get().count += calls == 2 ? (instance.count = 20L) : 0L);
                get().label += calls == 3 ? 4 : 0;
                System.out.println(instance.label);
                short mask = 1;
                mask <<= 15L;
                mask |= 2;
                System.out.println(mask >> 1);
                long wide = -1L;
                wide >>>= 33;
                System.out.println(wide);
                System.out.println(2 + 3 << 2);
                Boolean flag = true;
                flag ^= false;
                System.out.println(flag.booleanValue());
                try { numbers[4] += touch(); } catch (ArrayIndexOutOfBoundsException ok) {}
                System.out.println(calls);
            }
        }"#,
    );
    assert_eq!(
        output,
        b"35:35:99\n24\nnull4\n-16383\n2147483647\n20\ntrue\n3\n"
    );
}

#[test]
fn source_types_can_shadow_implicit_java_lang_imports() {
    let output = compare_program(
        "shadow-lang",
        r#"package demo;
        class Main {
            static class Object { int value() { return 7; } }
            static class String extends Object {}
            static class System {
                static final Printer out = new Printer();
            }
            static class Printer {
                int println(Object value) { return value.value(); }
            }
            public static void main(java.lang.String[] args) {
                java.lang.System.out.println(System.out.println(new String()));
                java.lang.System.out.println(new String().getClass().getName());
            }
        }"#,
    );
    assert_eq!(output, b"7\ndemo.Main$String\n");
}

#[test]
fn generic_varargs_infer_from_all_elements_and_concrete_supertypes() {
    let src = r#"package demo;
        interface Entry<T> { T value(); }
        class Text implements Entry<String> { public String value() { return "ok"; } }
        class Parent {}
        class Left extends Parent {}
        class Right extends Parent {}
        enum Choice { A, B }
        class Main {
            static <T> T read(Entry<T> e) { return e.value(); }
            static <E extends Enum<E>> int count(Enum<E> first, E... others) {
                return others.length + first.ordinal();
            }
            static <T> T[] array(T... values) { return values; }
            static String component(Object array) { return array.getClass().getComponentType().getName(); }
            public static void main(String[] args) {
                System.out.println(read(new Text()).length());
                System.out.println(count(Choice.B, Choice.A, Choice.B));
                var mixed = array(new Left(), null, new Right());
                System.out.println(component(mixed));
                System.out.println(component(array(new Right(), new Left())));
                System.out.println(component(array(1, 2)));
                Integer i = 1;
                Long l = 2L;
                Object[] wide = array(i, l);
                System.out.println(component(wide));
                Comparable<?>[] fixed = array(new Comparable<?>[] {i, l});
                System.out.println(component(fixed));
                try {
                    Comparable<?>[] narrow = array(i, l);
                    System.out.println(component(narrow));
                } catch (ClassCastException expected) {
                    System.out.println("ClassCastException");
                }
            }
        }"#;
    assert_eq!(
        compare_program("varargs-common-type", src),
        b"2\n3\ndemo.Parent\ndemo.Parent\njava.lang.Integer\njava.lang.Number\njava.lang.Comparable\nClassCastException\n"
    );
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
fn record_varargs_match_javac() {
    let source = r#"package demo;
        import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface Mark {}
        record Batch(int @Mark ... values) { Batch() { this(1, 2); } }
        record Compact(String... values) { Compact { } }
        record Explicit(int... values) { Explicit(int... values) { this.values = values; } }
        class Main {
            public static void main(String[] args) throws Exception {
                System.out.println(new Batch().values()[1]);
                System.out.println(new Compact().values().length);
                System.out.println(new Explicit(new int[]{6}).values()[0]);
                System.out.println(Batch.class.getDeclaredConstructor(int[].class).isVarArgs());
                System.out.println(Compact.class.getDeclaredConstructor(String[].class).isVarArgs());
                System.out.println(Explicit.class.getDeclaredConstructor(int[].class).isVarArgs());
                System.out.println(Batch.class.getRecordComponents()[0].getAnnotatedType()
                    .isAnnotationPresent(Mark.class));
                System.out.println(Batch.class.getDeclaredConstructor(int[].class)
                    .getAnnotatedParameterTypes()[0].isAnnotationPresent(Mark.class));
            }
        }"#;
    assert_eq!(
        compare_program("record-varargs", source),
        b"2\n0\n6\ntrue\ntrue\ntrue\ntrue\ntrue\n"
    );

    let workspace = Workspace::new("invalid-record-varargs");
    let file = workspace.0.join("Invalid.java");
    for declaration in [
        "record Invalid(int... a, int b) {}",
        "record Invalid(int... a) { Invalid(int[] a) { this.a = a; } }",
        "record Invalid(int[] a) { Invalid(int... a) { this.a = a; } }",
    ] {
        fs::write(&file, declaration).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = cmd.arg("-d").arg(&workspace.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{declaration}");
        }
    }
}

#[test]
fn raw_constructors_use_erased_parameter_types() {
    let source = r#"package demo;
        import java.util.*;
        class Main {
            static class Box<T extends Number> {
                String kind;
                Box(List<T> xs) { kind = "list" + xs.size(); }
                <U extends CharSequence> Box(Set<U> xs) { kind = "set" + xs.size(); }
            }
            static class Child extends Box {
                Child(List<?> values) { super(values); }
            }
            static class Outer<X> {
                class Part<T> {
                    int size;
                    Part(List<T> values) { size = values.size(); }
                }
                Part<String> part(List<?> values) { return new Part(values); }
            }
            public static void main(String[] args) {
                List<?> values = List.of("x", "y");
                System.out.println(new Box(values).kind);
                System.out.println(new Child(values).kind);
                System.out.println(new Box(Set.of(1)) {}.kind);
                System.out.println(new Box<>(List.of(3)).kind);
                System.out.println(new Outer<Integer>().part(values).size);
            }
        }"#;
    assert_eq!(
        compare_program("raw-constructors", source),
        b"list2\nlist2\nset1\nlist1\n2\n"
    );
    let w = Workspace::new("parameterized-constructor");
    let file = w.0.join("Bad.java");
    for source in [
        "import java.util.*; class Bad<T> { Bad(List<T> xs) {} static Object fail(List<?> xs) { return new Bad<String>(xs); } }",
        "class Bad<T> { class Inner<U> {} Object f(Bad<String> b) { return b.new Inner(); } }",
    ] {
        fs::write(&file, source).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{source}");
        }
    }
}

#[test]
fn raw_instance_methods_use_erased_signatures() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Main {
            static class Index<T> {
                List<T> values;
                Index(List<T> values) { this.values = values; }
                List<T> search() { return values; }
                <V extends Number> V id(V n) { return n; }
                static <V> V keep(V v) { return v; }
            }
            static class Raw extends Index {
                Raw() { super(List.of("raw")); }
            }
            public static void main(String[] args) {
                Raw raw = new Raw();
                List<String> strings = raw.search();
                System.out.println(strings.get(0));
                Supplier<List> read = raw::search;
                System.out.println(read.get().size());
                Number n = raw.<String,String>id(3);
                System.out.println(n.intValue());
                System.out.println(Index.keep("static").length());
                System.out.println(new Index<>(List.of("typed")).search().get(0).length());
            }
        }"#;
    assert_eq!(
        compare_program("raw-instance-method", src),
        b"raw\n1\n3\n6\n5\n"
    );
    let w = Workspace::new("erased-method-result");
    let file = w.0.join("Bad.java");
    fs::write(&file, "class Bad<T> { <V extends Number> V id(V v) { return v; } static Integer fail(Bad b) { return b.id(1); } }").unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !compiler
                .arg("-d")
                .arg(&w.0)
                .arg(&file)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn raw_supertypes_allow_unchecked_conversions() {
    let source = r#"package demo;
        import java.util.*;
        interface Source { List<String> items(); }
        class Parent { public List items() { return List.of("inherited"); } }
        class Inherited extends Parent implements Source {}
        class Direct implements Source { public List items() { return List.of("direct"); } }
        class Names<T> extends ArrayList<String> {}
        class Main {
            static int size(List<Integer> values) { return values.size(); }
            static <T> T first(List<T> values) { return values.get(0); }
            static <T> T read(String key, Class<T> type) { return type.cast(new ArrayList()); }
            static String read(String key, int id) { return key; }
            public static void main(String[] args) {
                Source a = new Inherited(), b = new Direct();
                System.out.println(a.items().get(0) + b.items().get(0));
                Names raw = new Names();
                List<Integer> numbers = raw;
                System.out.println(size(raw) + numbers.size());
                List data = List.of("typed");
                System.out.println(Main.<String>first(data));
                List[] arrays = new List[]{data};
                List<String>[] typed = arrays;
                System.out.println(typed[0].get(0));
                List<String> result = read("", ArrayList.class);
                result.add("item");
                System.out.println(result.get(0));
                System.out.println(size(read("", List.class)));
            }
        }"#;
    assert_eq!(
        compare_program("unchecked-raw", source),
        b"inheriteddirect\n0\ntyped\ntyped\nitem\n0\n"
    );

    let workspace = Workspace::new("invalid-raw");
    let file = workspace.0.join("Invalid.java");
    for body in [
        "List<Integer> bad(List<String> x) { return x; }",
        "List<Integer> bad(Object x) { return x; }",
        "List<List<Integer>> bad(List<List> x) { return x; }",
        "static <T> T read(Class<T> c) { return null; } List<String> bad(Class<List<Integer>> c) { return read(c); }",
        "static <T> T first(List<T> x) { return x.get(0); } String bad(List x) { return first(x); }",
    ] {
        fs::write(
            &file,
            format!("import java.util.*; class Invalid {{ {body} }}"),
        )
        .unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = cmd.arg("-d").arg(&workspace.0).arg(&file).output().unwrap();
            assert!(!out.status.success(), "{body}");
        }
    }
}

#[test]
fn primitive_targets_infer_boxed_results_after_argument_constraints() {
    let source = r#"package demo;
        class Main {
            static <T> T id(T item) { return item; }
            static <T> T missing(Object... args) { throw new IllegalArgumentException("missing"); }
            static long fromTarget() { return missing("id", 42); }
            static double fromArgument() { return id(7); }
            static boolean nullResult() { return id(null); }
            static long fromBranch(boolean flag) { return id(flag ? 3 : 4); }
            static <T> T pick(boolean use, java.util.function.Supplier<T> source) { return source.get(); }
            static int fromLambda(boolean flag) { return pick(flag ? true : false, () -> 12); }
            public static void main(String[] args) {
                System.out.println(fromArgument());
                System.out.println(fromBranch(false));
                System.out.println(fromLambda(true));
                try { fromTarget(); } catch (IllegalArgumentException e) { System.out.println(e.getMessage()); }
                try { nullResult(); } catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#;
    assert_eq!(
        compare_program("primitive-generic-target", source),
        b"7.0\n4\n12\nmissing\nnull\n"
    );
}

#[test]
fn short_circuit_patterns_follow_the_evaluated_branch() {
    let source = r#"package demo;
        class Main {
            static int calls;
            static Object next(Object x) { calls++; return x; }
            static boolean matches(Object x, boolean skip) {
                return skip || (next(x) instanceof String s && s.length() > 1 && s.startsWith("a"));
            }
            static int guarded(Object x) {
                if (!(next(x) instanceof String s) || s.isEmpty()) return 0;
                return s.length();
            }
            static int last(Object x) {
                return !(x instanceof String s) || s.isEmpty() ? -1 : s.length();
            }
            static int loop(Object x) {
                int n = 0;
                while (x instanceof String s && !s.isEmpty()) {
                    n++; x = s.substring(1);
                }
                return n;
            }
            public static void main(String[] args) {
                System.out.println(matches(null, true));
                System.out.println(matches("ab", false));
                System.out.println(matches(7, false));
                System.out.println(guarded("abc") + guarded(null));
                System.out.println(last("12") + last(null));
                System.out.println(loop("four"));
                System.out.println(calls);
            }
        }"#;
    assert_eq!(
        compare_program("short-circuit-patterns", source),
        b"true\ntrue\nfalse\n3\n1\n4\n4\n"
    );

    let workspace = Workspace::new("pattern-scope-error");
    let file = workspace.0.join("Invalid.java");
    for stmt in [
        "return x instanceof String s || s.isEmpty();",
        "return x instanceof String s || x instanceof String s;",
        "return !(x instanceof String s) && !(x instanceof String s);",
        "boolean b = x instanceof String s; return s.isEmpty();",
        "while (x instanceof String s) { x = null; } return s.isEmpty();",
    ] {
        fs::write(
            &file,
            format!("class Invalid {{ boolean f(Object x) {{ {stmt} }} }}"),
        )
        .unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = cmd.arg("-d").arg(&workspace.0).arg(&file).output().unwrap();
            assert!(!out.status.success(), "{stmt}");
        }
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
fn inferred_resources_keep_the_concrete_type_and_close_order() {
    let source = r#"package demo;
        class Main {
            static class Resource implements AutoCloseable {
                int number;
                Resource(int n) { number = n; }
                Resource next() { return new Resource(number + 1); }
                public void close() { System.out.println(number); }
            }
            static int use() {
                try (final var a = new Resource(3); var b = a.next()) { return a.number + b.number; }
            }
            public static void main(String[] args) { System.out.println(use()); }
        }"#;
    assert_eq!(compare_program("var-resource", source), b"4\n3\n7\n");
}

#[test]
fn local_array_declarators_and_unary_promotion_match_javac() {
    let source = r#"package demo;
        import java.lang.annotation.*;
        class Main {
            @Target(ElementType.TYPE_USE) @interface Mark {}
            static class Inner { int value() { return 7; } }
            static String select(int x) { return "int"; }
            static String select(byte x) { return "byte"; }
            public static void main(String[] args) {
                Main.@Mark Inner inner = new Inner();
                int a[] = {1, 2}, b = inner.value(), c @Mark [][] = {a};
                int[] d[] = c, e = a;
                for (int row[] : d) System.out.println(row[0] + e[1] + b);
                byte small = 3;
                Byte boxed = small;
                System.out.println(select(+boxed));
                System.out.println("v" + +small);
                System.out.println(1.0 / +(-0.0));
            }
        }"#;
    assert_eq!(
        compare_program("local-arrays-and-plus", source),
        b"10\nint\nv3\n-Infinity\n"
    );
}

#[test]
fn labeled_jumps_target_the_named_loop_or_block() {
    let source = r#"package demo;
        class Main {
            public static void main(String[] args) {
                StringBuilder ids = new StringBuilder();
                outer: for (char c : "abc".toCharArray()) {
                    for (char skip : "bx".toCharArray()) {
                        if (c == skip) continue outer;
                    }
                    ids.append(c);
                }
                int i = 0;
                done: {
                    again: do {
                        for (int j = 0; j < 4; j++) {
                            if (++i < 3) continue again;
                            break done;
                        }
                    } while (i < 5);
                    ids.append("wrong");
                }
                System.out.println(ids.toString() + i);
            }
        }"#;
    assert_eq!(compare_program("labeled-jumps", source), b"ac3\n");
    let w = Workspace::new("invalid-label");
    let file = w.0.join("Main.java");
    for stmt in [
        "block: { while (true) continue block; }",
        "repeat: { repeat: while (true) break; }",
        "while (true) break missing;",
    ] {
        fs::write(&file, format!("class Main {{ void run() {{ {stmt} }} }}")).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !cmd.arg("-d")
                    .arg(&w.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{stmt}"
            );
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
fn assertions_follow_jvm_flags_and_evaluate_details_only_on_failure() {
    let w = Workspace::new("assert-status");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
        class Main {
            static int count;
            static class Nested {
                static void check(Object o) {
                    assert ++count > 0 : ++count;
                    assert !(o instanceof String) : ((String) o).length();
                    assert false : new IllegalArgumentException("detail");
                }
            }
            static void test(Object o) {
                try { Nested.check(o); }
                catch (AssertionError err) {
                    System.out.println(err.getMessage());
                    System.out.println(err.getCause() != null);
                }
            }
            public static void main(String[] args) {
                test("abc");
                Main.class.getClassLoader().setDefaultAssertionStatus(false);
                test(null);
                System.out.println(count);
            }
        }"#,
    )
    .unwrap();
    for (compiler, dir) in [
        (jdk("javac"), "javac"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        let mut compiler = compiler;
        success(compiler.arg("-d").arg(&out).arg(&file));
        for (flag, expected) in [
            ("-da", "0\n"),
            ("-ea:demo.Main$Nested", "0\n"),
            (
                "-ea:demo.Main",
                "3\nfalse\njava.lang.IllegalArgumentException: detail\ntrue\n2\n",
            ),
            (
                "-ea",
                "3\nfalse\njava.lang.IllegalArgumentException: detail\ntrue\n2\n",
            ),
        ] {
            let result = success(
                jdk("java")
                    .args([flag, "-Xverify:all", "-cp"])
                    .arg(&out)
                    .arg("demo.Main"),
            );
            assert_eq!(result.stdout, expected.as_bytes(), "{dir} {flag}");
        }
    }
}

#[test]
fn parameterized_method_references_retain_receiver_type_arguments() {
    let source = r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Main {
            static Object read(List<? extends Map.Entry<?, ?>> entries) {
                return entries.stream().<Object>map(Map.Entry::getValue).toList().get(0);
            }
            static Number number(Map.Entry<?, ? extends Number> entry) {
                Supplier<Number> get = entry::getValue;
                return get.get();
            }
            public static void main(String[] args) {
                Comparator<List<String>> bySize = Comparator.comparing(List<String>::size).reversed();
                System.out.println(bySize.compare(List.of("a"), List.of("a", "b")));
                Function<Map.Entry<String, Integer>, Integer> get = Map.Entry<String, Integer>::getValue;
                System.out.println(get.apply(Map.entry("a", 8)));
                Supplier<List<String>> make = ArrayList<String>::new;
                System.out.println(make.get().size());
                System.out.println(read(List.of(Map.entry("x", "mapped"))));
                System.out.println(number(Map.entry("x", 23)));
            }
        }"#;
    assert_eq!(
        compare_program("parameterized-references", source),
        b"1\n8\n0\nmapped\n23\n"
    );
}

#[test]
fn record_switch_arms_keep_bindings_and_evaluate_guards_in_order() {
    let source = r#"package demo;
        import java.util.List;
        sealed interface Result permits Pair, Empty {}
        record Pair(String key, int count) implements Result {
            public int count() { System.out.println("read"); return count; }
        }
        record Empty() implements Result {}
        class Main {
            static int run(Result r) {
                return switch (r) {
                    case Pair(String k, int n) when n > 0 && k != null -> k.length() + n;
                    case Pair(String k, int n) -> n;
                    case Empty() -> 0;
                };
            }
            static int size(Object value) {
                return switch (value) {
                    case List<?> xs when xs.size() > 1 -> xs.size();
                    case Object x when x instanceof String s -> s.length();
                    default -> 0;
                };
            }
            public static void main(String[] args) {
                System.out.println(run(new Pair("ab", 3)));
                System.out.println(run(new Pair(null, -2)));
                System.out.println(run(new Empty()));
                System.out.println(size(List.of(1, 2)));
                System.out.println(size("abc"));
            }
        }"#;
    assert_eq!(
        compare_program("record-switch-guards", source),
        b"read\n5\nread\nread\n-2\n0\n2\n3\n"
    );
}

#[test]
fn existing_resources_are_evaluated_once_and_must_be_effectively_final() {
    let source = r#"package demo;
        class Main {
            record R(String name) implements AutoCloseable {
                public void close() { System.out.println(name); }
            }
            final R field = new R("field");
            Main once() { System.out.println("once"); return this; }
            void run(R param) {
                R empty = null;
                R local;
                local = new R("local");
                try (local; once().field; empty; param; var last = new R("last")) {
                    System.out.println(local.name());
                }
                System.out.println(param.name());
            }
            public static void main(String[] args) { new Main().run(new R("param")); }
        }"#;
    assert_eq!(
        compare_program("existing-resource", source),
        b"once\nlocal\nlast\nparam\nfield\nlocal\nparam\n"
    );
    let w = Workspace::new("invalid-resource");
    let file = w.0.join("Main.java");
    for body in [
        "try (r) {} r = null;",
        "r = null; try (r) {}",
        "try (field) {}",
        "try (this.field) {}",
        "try ((r)) {}",
        "try (new Main()) {}",
    ] {
        fs::write(&file, format!("class Main implements AutoCloseable {{ Main field; public void close() {{}} void f(Main r) {{ {body} }} }}")).unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = cmd.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!out.status.success(), "{body}");
        }
    }
}

#[test]
fn do_while_conditions_run_after_the_body_and_continue() {
    let source = r#"package demo;
        class Main {
            static int tests;
            static boolean again(int i) { tests++; return i < 4; }
            static int count() {
                int i=0, sum;
                do {
                    i++;
                    sum = i * 2;
                    if (i == 1) continue;
                    if (i == 3) break;
                } while (again(i));
                return sum;
            }
            static int once() { int v; do v=7; while(false); return v; }
            static int spin() { int i=0; do { if (++i == 4) return i; } while(true); }
            static int matched(Object o) {
                do { o = o.toString(); } while (!(o instanceof String s));
                return s.length();
            }
            public static void main(String[] args) {
                System.out.println(count()); System.out.println(tests);
                System.out.println(once()); System.out.println(spin()); System.out.println(matched("okay"));
            }
        }"#;
    assert_eq!(compare_program("do-while", source), b"6\n2\n7\n4\n4\n");
}

#[test]
fn sealed_hierarchies_support_separate_compilation_and_exhaustive_switches() {
    let w = Workspace::new("sealed-hierarchies");
    let root = w.0.join("Root.java");
    let leaf = w.0.join("Leaf.java");
    let main = w.0.join("Main.java");
    fs::write(
        &root,
        r#"package demo;
        public sealed interface Root permits Root.Group, Leaf {
            sealed interface Group extends Root {}
            record Item(int n) implements Group {}
            non-sealed class Other implements Group {}
        }"#,
    )
    .unwrap();
    fs::write(
        &leaf,
        "package demo; public final class Leaf implements Root {}",
    )
    .unwrap();
    fs::write(&main, r#"package demo;
        enum Mode { ONE, TWO }
        class Main {
            static int value(Root root) {
                return switch(root) {
                    case Root.Other o -> 1;
                    case Root.Item i -> i.n();
                    case Leaf leaf -> 3;
                };
            }
            static int choose(Mode mode) {
                switch(mode) {
                    case null -> { return 0; }
                    case ONE -> { return 1; }
                    case TWO -> { return 2; }
                }
            }
            public static void main(String[] args) {
                System.out.println(Root.class.isSealed());
                System.out.println(Root.class.getPermittedSubclasses().length);
                System.out.println(Root.Group.class.getPermittedSubclasses().length);
                System.out.println(Root.Other.class.isSealed());
                System.out.println(value(new Root.Other()) + value(new Root.Item(6)) + value(new Leaf()));
                System.out.println(choose(null));
                try { System.out.println(choose(Mode.valueOf("THREE"))); }
                catch (MatchException e) { System.out.println("new constant"); }
            }
        }"#).unwrap();
    let newer = w.0.join("Mode.java");
    fs::write(&newer, "package demo; enum Mode { ONE, TWO, THREE }").unwrap();
    for (mut library, mut client, dir) in [
        (
            Command::new(env!("CARGO_BIN_EXE_ravac")),
            jdk("javac"),
            "our-library",
        ),
        (
            jdk("javac"),
            Command::new(env!("CARGO_BIN_EXE_ravac")),
            "our-client",
        ),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(library.arg("-d").arg(&out).arg(&leaf).arg(&root));
        success(
            client
                .arg("-classpath")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        success(jdk("javac").arg("-d").arg(&out).arg(&newer));
        assert_eq!(
            execute(&out).stdout,
            b"true\n2\n2\nfalse\n10\n0\nnew constant\n"
        );
    }
    for source in [
        "sealed class A {}",
        "non-sealed class A {}",
        "class A permits B {} final class B extends A {}",
        "sealed class A permits B {} final class B {}",
        "sealed class A permits B {} class B extends A {}",
        "sealed class A permits B {} final class B extends A {} final class C extends A {}",
        "enum E { A,B } class T { void f(E e) { switch(e) { case null -> {} case A -> {} } } }",
        "enum E { A,B } class T { int f(E e) { switch(e) { case A -> { return 1; } case B -> { return 2; } } } }",
    ] {
        fs::write(&root, source).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler.arg("-d").arg(&w.0).arg(&root).output().unwrap();
            assert!(!result.status.success(), "{source}");
        }
    }
}

#[test]
fn static_imports_combine_overloads_and_resolve_fields_and_types() {
    let w = Workspace::new("static-overloads");
    let left = w.0.join("Left.java");
    let right = w.0.join("Right.java");
    let main = w.0.join("Main.java");
    fs::write(
        &left,
        r#"package api;
        class Hidden { public static int count = 4; public static int base() { return 3; } }
        public class Left extends Hidden {
            public static int pick(int x) { return x + 2; }
            public static int same = 1;
            public static class Entry { public static int value() { return 8; } }
        }"#,
    )
    .unwrap();
    fs::write(
        &right,
        r#"package api;
        public class Right extends Hidden {
            public static int pick(String s) { return s.length(); }
            public static int same = 2;
        }"#,
    )
    .unwrap();
    let imports = r#"package demo;
        import static api.Left.*;
        import static api.Right.*;
        import static api.Left.pick;
        import static api.Right.pick;
        import static api.Right.same;
        import static java.lang.annotation.ElementType.*;
        import java.lang.annotation.Target;
    "#;
    fs::write(
        &main,
        format!(
            r#"{imports}
        @Target({{TYPE, METHOD}}) @interface Mark {{}}
        interface Foreign {{ static int pick(double x) {{ return 99; }} }}
        @Mark class Main implements Foreign {{
            boolean ownType() {{ return getClass() == Main.class; }}
            public static void main(String[] args) {{
                System.out.println(pick(10) + pick("five") + same + Entry.value());
                count++;
                System.out.println(count + base());
                System.out.println(new Main().ownType());
            }}
        }}"#
        ),
    )
    .unwrap();
    for (mut compiler, dir) in [
        (jdk("javac"), "reference"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ours"),
    ] {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(jdk("javac").arg("-d").arg(&out).arg(&left).arg(&right));
        success(compiler.arg("-cp").arg(&out).arg("-d").arg(&out).arg(&main));
        assert_eq!(execute(&out).stdout, b"26\n8\ntrue\n");
    }
    for (imports, expression) in [
        ("import static api.Hidden.*;", "count"),
        (
            "import static api.Left.*; import static api.Right.*;",
            "same",
        ),
        (
            "import static api.Left.pick; import static api.Right.*;",
            "pick(\"x\")",
        ),
    ] {
        fs::write(
            &main,
            format!("package demo; {imports} class Main {{ int f() {{return {expression};}} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let out = w.0.join("ours");
            let result = compiler
                .arg("-cp")
                .arg(&out)
                .arg("-d")
                .arg(&out)
                .arg(&main)
                .output()
                .unwrap();
            assert!(!result.status.success(), "{expression}");
        }
    }
}

#[test]
fn record_patterns_match_javac_for_source_and_binary_records() {
    let w = Workspace::new("record-patterns");
    let pair = w.0.join("Pair.java");
    let main = w.0.join("Main.java");
    fs::write(
        &pair,
        r#"package demo;
        public record Pair<T>(T left, Object right) {
            public static int reads;
            public T left() { reads = reads * 10 + 1; return left; }
            public Object right() {
                reads = reads * 10 + 2;
                if ("throw".equals(right)) throw new IllegalStateException("accessor");
                return right;
            }
        }"#,
    )
    .unwrap();
    fs::write(&main, r#"package demo;
        class Main {
            record Value(long n, String label) {}
            static int evaluations;
            static Object once(Object o) { evaluations++; return o; }
            static long read(Object o) {
                if (!(once(o) instanceof Pair(Value(final long n, String label), String text))) return -1;
                return n + text.length() + (label == null ? 10 : 0);
            }
            static int generic(Pair<String> pair) {
                return pair instanceof Pair(var s, Object other) && s != null ? s.length() : 0;
            }
            static void show(Object o) {
                Pair.reads = 0;
                System.out.println(read(o));
                System.out.println(Pair.reads);
            }
            public static void main(String[] args) {
                show(new Pair<>(new Value(4, null), "abc")); show(null);
                show(new Pair<>(null, "throw")); show(new Pair<>(new Value(0, ""), null));
                System.out.println(generic(new Pair<>("abcd", null)));
                try { read(new Pair<>(new Value(1, ""), "throw")); }
                catch (MatchException ex) { System.out.println(ex.getMessage()); System.out.println(ex.getCause().getMessage()); }
                System.out.println(evaluations);
            }
        }"#).unwrap();
    let reference = w.0.join("javac");
    fs::create_dir(&reference).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .args([&pair, &main]),
    );
    let output = execute(&reference).stdout;
    assert_eq!(output, b"17\n12\n-1\n0\n-1\n1\n-1\n12\n4\njava.lang.IllegalStateException: accessor\naccessor\n5\n");
    for binary in [false, true] {
        let out = w.0.join(if binary { "binary" } else { "source" });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ravac"));
        cmd.arg("-d").arg(&out);
        if binary {
            fs::create_dir(&out).unwrap();
            success(
                jdk("javac")
                    .args(["--release", "21", "-d"])
                    .arg(&out)
                    .arg(&pair),
            );
            cmd.arg("-cp").arg(&out);
        } else {
            cmd.arg(&pair);
        }
        success(cmd.arg(&main));
        assert_eq!(execute(&out).stdout, output);
    }
}

#[test]
fn branching_arguments_preserve_the_collectors_wildcard_capture() {
    let src = r#"package demo; import java.util.*; import java.util.stream.*;
        class Main {
            static int calls;
            static String prefix(boolean flag) { calls++; return flag ? "[" : "("; }
            static String join(List<String> xs, boolean flag) {
                return String.format("%s", xs.stream().collect(Collectors.joining(",", flag ? prefix(true) : prefix(false), "]")));
            }
            public static void main(String[] args) {
                System.out.println(join(List.of("a","b"), true));
                System.out.println(join(List.of("c"), false));
                System.out.println(calls);
            }
        }"#;
    assert_eq!(
        compare_program("branching-collector-capture", src),
        b"[a,b]\n(c]\n2\n"
    );
}

#[test]
fn collection_factory_uses_element_bound_from_target_collection() {
    let source = r#"package demo;
        import java.util.*;
        import static java.util.stream.Collectors.toCollection;
        class Main {
            record Report(List<CharSequence> names) {
                Report(Set<Integer> values, String prefix) {
                    this(values.stream().sorted().map(i -> prefix + i)
                        .collect(toCollection(ArrayList::new)));
                }
            }
            public static void main(String[] args) {
                List<CharSequence> result = new Report(Set.of(2, 1), "r").names();
                result.add(new StringBuilder("extra"));
                System.out.println(result);
            }
        }"#;
    assert_eq!(
        compare_program("collector-supertype", source),
        b"[r1, r2, extra]\n"
    );
}

#[test]
fn wildcard_result_bounds_accept_captures_from_call_arguments() {
    let source = r#"package demo;
        import java.util.*;
        import java.util.function.Predicate;
        class Main {
            static <A> List<A> filter(Iterable<A> items, Predicate<A> predicate) {
                List<A> result = new ArrayList<>();
                for (A item : items) if (predicate.test(item)) result.add(item);
                return result;
            }
            static List<? extends Number> positive(List<? extends Number> items) {
                return filter(items, item -> item.intValue() > 0);
            }
            static List<? super String> present(List<? super String> items) {
                return filter(items, item -> item != null);
            }
            public static void main(String[] args) {
                System.out.println(positive(List.of(-1, 4)));
                System.out.println(present(List.of("x")));
            }
        }"#;
    assert_eq!(compare_program("wildcard-filter", source), b"[4]\n[x]\n");
}

#[test]
fn explicit_lambda_parameters_bind_inherited_wildcard_targets() {
    let source = r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Main {
            interface Child<V> extends UnaryOperator<V> {}
            record Item(String name) {}
            static void sort(List<? extends Item> items) {
                items.sort(Comparator.comparing((Item item) -> item.name()));
            }
            public static void main(String[] args) {
                var items = new ArrayList<>(List.of(new Item("b"), new Item("a")));
                sort(items);
                System.out.println(items.get(0).name());
                Child<? super String> change = (CharSequence s) -> s.toString().trim();
                System.out.println(change.apply(" z "));
            }
        }"#;
    assert_eq!(
        compare_program("explicit-wildcard-lambda", source),
        b"a\nz\n"
    );

    let workspace = Workspace::new("invalid-explicit-lambda");
    let file = workspace.0.join("Bad.java");
    for field in [
        "Function<String,String> f = (Object s) -> s.toString();",
        "Function<? super String,String> f = (Integer i) -> i.toString();",
        "BinaryOperator<? super String> f = (Object a, String b) -> a;",
    ] {
        fs::write(
            &file,
            format!("import java.util.function.*; class Bad {{ {field} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            assert!(
                !compiler
                    .arg("-d")
                    .arg(&workspace.0)
                    .arg(&file)
                    .output()
                    .unwrap()
                    .status
                    .success(),
                "{compiler:?} accepted {field}"
            );
        }
    }
}

#[test]
fn wildcard_captures_satisfy_recursive_and_dependent_bounds() {
    let source = r#"package demo;
        class Main {
            enum Left { FIRST }
            enum Right { SECOND }
            record Pair<A extends Enum<A>, B extends Enum<B>>(A a, B b) {}
            static <X extends Enum<X>, Y extends Enum<Y>> String names(Pair<X,Y> p) {
                return p.a().name() + ":" + p.b().name();
            }
            record Numbers<A extends Number, B extends A>(A left, B right) {}
            static <X extends Number,Y extends X> int sum(Numbers<X,Y> n) {
                return n.left().intValue() + n.right().intValue();
            }
            public static void main(String[] args) {
                Pair<?,?> p = new Pair<>(Left.FIRST, Right.SECOND);
                Numbers<?,?> n = new Numbers<Number,Integer>(8L, 3);
                System.out.println(names(p));
                System.out.println(sum(n));
            }
        }"#;
    assert_eq!(
        compare_program("recursive-capture", source),
        b"FIRST:SECOND\n11\n"
    );
    let w = Workspace::new("distinct-enum-captures");
    let file = w.0.join("Bad.java");
    fs::write(&file, "class Bad { record Pair<A extends Enum<A>,B extends Enum<B>>(A a, B b) {} static <E extends Enum<E>> void same(Pair<E,E> p) {} static void bad(Pair<?,?> p) { same(p); } }").unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !compiler
                .arg("-d")
                .arg(&w.0)
                .arg(&file)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn generic_invocations_capture_each_wildcard_argument() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.function.Function;
        class Main {
            static <T> Class<T> type(Class<T> c) { return c; }
            static <T> String parent(Class<T> c) {
                Class<? super T> p = c.getSuperclass();
                return p == null ? c.getSimpleName() : parent(p);
            }
            static <T> T first(List<T> values) { return values.get(0); }
            static <T> void put(List<T> values, T value) { values.add(value); }
            static <A,B> B apply(Iterable<A> xs, Function<? super A, ? extends B> f) {
                return f.apply(xs.iterator().next());
            }
            static String name(Number n) { return n.toString(); }
            static <E extends Number> String describe(Class<E> c) { return c.getSimpleName(); }
            static String describeNumber(Class<?> c) { return describe(c.asSubclass(Number.class)); }
            static String run(Collection<? extends Number> xs) { return apply(xs, Main::name); }
            public static void main(String[] args) {
                List<? extends Number> xs = List.of(7);
                List<? super Integer> sink = new ArrayList<Number>();
                put(sink, 8);
                var value = first(xs);
                System.out.println(value.intValue());
                System.out.println(first(sink));
                System.out.println(type(xs.getClass()).isInterface());
                System.out.println(describeNumber(Integer.class));
                System.out.println(parent(Integer.class));
                System.out.println(run(xs));
            }
        }"#;
    assert_eq!(
        compare_program("generic-captures", src),
        b"7\n8\nfalse\nInteger\nObject\n7\n"
    );
    let w = Workspace::new("incompatible-captures");
    let file = w.0.join("Bad.java");
    for body in [
        "both(a, b);",
        "both(a, a);",
        "var v = identity(a); both(v, v);",
        "put(a, new Object());",
    ] {
        fs::write(
            &file,
            format!(
                "import java.util.*; class Bad {{
            static <T> List<T> identity(List<T> a) {{ return a; }}
            static <T> void both(List<T> a, List<T> b) {{}}
            static <T> void put(List<T> a, T b) {{}}
            static void bad(List<?> a, List<?> b) {{ {body} }}
        }}"
            ),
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
                "{compiler:?} accepted {body}"
            );
        }
    }
}

#[test]
fn generic_enum_constructors_infer_nested_calls_from_preceding_arguments() {
    let src = r#"package demo;
        import java.util.Map;
        import java.util.function.ToIntFunction;
        class Main {
            static <T> int nameLength(Class<T> type) { return type.getSimpleName().length(); }
            enum Size {
                TEXT(String.class, Map.of("name", Main::nameLength)),
                NUMBER(Integer.class, Map.of("name", c -> c.getSimpleName().length() + 1)),
                EMPTY(Object.class);
                final int size;
                <T> Size(Class<T> type, Map<String, ToIntFunction<Class<T>>> functions) {
                    var f = functions.get("name");
                    size = f == null ? 0 : f.applyAsInt(type);
                }
                Size(Class<?> c) { this(c, Map.of()); }
            }
            public static void main(String[] args) throws Exception {
                for (Size s : Size.values()) System.out.println(s.size);
                var c = Size.class.getDeclaredConstructor(String.class, int.class, Class.class, Map.class);
                System.out.println(c.getParameterCount());
                System.out.println(c.getGenericParameterTypes().length);
            }
        }"#;
    assert_eq!(
        compare_program("generic-enum-ctor", src),
        b"6\n8\n0\n4\n2\n"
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
fn array_clone_copies_the_array_and_preserves_its_type() {
    let source = r#"package demo; class Main {
        static int calls = 0;
        static long[] data() { calls++; return new long[]{2, 5}; }
        public static void main(String[] args) {
            long[] a = data().clone();
            System.out.println(a[1] + calls);
            String[][] grid = {{"x"}};
            String[][] copy = grid.clone();
            copy[0][0] = "y";
            System.out.println(grid[0][0]);
            System.out.println(grid.equals(copy));
            Class<? extends String[][]> type = copy.getClass();
            System.out.println(type.getName());
            Object[] objects = new String[]{"entry"};
            System.out.println(objects.clone().getClass().getName());
            try { a = null; a.clone(); }
            catch (NullPointerException e) { System.out.println("null"); }
        }
    }"#;
    assert_eq!(
        compare_program("array-clone", source),
        b"6\ny\nfalse\n[[Ljava.lang.String;\n[Ljava.lang.String;\nnull\n"
    );
}

#[test]
fn overloads_prefer_a_value_lambda_when_its_inputs_match() {
    let src = r#"package demo;
        import java.util.function.*;
        class Main {
            static String use(Runnable f) { f.run(); return "void"; }
            static <T> String use(Supplier<T> f) { return "value:" + f.get(); }
            static String take(Consumer<String> f, int i) { return "consume"; }
            static String take(Function<String,String> f, int i) { return f.apply(" text "); }
            static void mixed(Runnable f, String s) {}
            static void mixed(Supplier<String> f, Object o) {}
            interface TextSource extends Supplier<String> {}
            static String source(TextSource s) { return "specific"; }
            static String source(Supplier<String> s) { return "general"; }
            static void act() { }
            static <T> T only(Supplier<T> f) { return f.get(); }
            static String text() { return "ok"; }
            public static void main(String[] args) {
                System.out.println(use(() -> text()));
                System.out.println(use(() -> { text(); }));
                System.out.println(use(() -> act()));
                System.out.println(use(Main::act));
                System.out.println(use(() -> (Void)null));
                System.out.println(take((String s) -> s.trim(), 1));
                System.out.println(source(() -> text()));
            }
        }"#;
    assert_eq!(
        compare_program("lambda-overload", src),
        b"value:ok\nvoid\nvoid\nvoid\nvalue:null\ntext\nspecific\n"
    );
    let w = Workspace::new("ambiguous-lambda-overload");
    let file = w.0.join("Main.java");
    for stmt in [
        "take(s -> s.trim(), 1);",
        r#"mixed(() -> text(), "s");"#,
        "only(() -> act());",
        "only(Main::act);",
    ] {
        fs::write(
            &file,
            src.replace("System.out.println(use(() -> text()));", stmt),
        )
        .unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = cmd.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{cmd:?} accepted {stmt}");
        }
    }
}

#[test]
fn functional_overloads_distinguish_exact_references_and_primitive_results() {
    let source = r#"package demo;
        class Main {
            interface Primitive { int get(); }
            interface Boxed { Integer get(); }
            static String use(Primitive p) { return "int"; }
            static String use(Boxed p) { return "Integer"; }
            static int count() { return 1; }
            static Integer box() { return 2; }
            public static void main(String[] args) {
                System.out.println(use(Main::count));
                System.out.println(use(Main::box));
                System.out.println(use(() -> 1));
                System.out.println(use(() -> { return box(); }));
            }
        }"#;
    assert_eq!(
        compare_program("functional-specificity", source),
        b"int\nInteger\nint\nInteger\n"
    );
    let w = Workspace::new("ambiguous-overloads");
    let source = r#"class C {
        interface P { int get(); }
        interface B { Integer get(); }
        static void use(P p) {}
        static void use(B b) {}
        static int count() { return 0; }
        static int count(int n) { return n; }
        static void f(Object o) {}
        static void f(String s) {}
        static void f(Integer i) {}
        void test() {
            C.use (C::count);
            f (null);
        }
    }"#;
    fs::write(w.0.join("C.java"), source).unwrap();
    let run = |mut compiler: Command| {
        let out = compiler
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "C.java"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8(out.stderr).unwrap()
    };
    let expected = run(jdk("javac"));
    assert_eq!(expected.matches("compiler.err.ref.ambiguous").count(), 2);
    assert_eq!(run(Command::new(env!("CARGO_BIN_EXE_ravac"))), expected);
    assert!(!w.0.join("C.class").exists());
}

#[test]
fn increment_boxed_numbers_preserves_postfix_identity() {
    let src = r#"package demo; class Main {
        static Long field = 300L;
        static int calls;
        static int index() { calls++; return 0; }
        public static void main(String[] args) {
            Integer i = 1000;
            Integer original = i;
            Integer old = i++;
            System.out.println(original == old);
            System.out.println(i.intValue());
            System.out.println((++field).longValue());
            Byte[] bytes = {127};
            System.out.println((++bytes[index()]).intValue());
            System.out.println(calls);
            Double n = null;
            try { n--; } catch (NullPointerException e) { System.out.println(n == null); }
        }
    }"#;
    assert_eq!(
        compare_program("boxed-inc", src),
        b"true\n1001\n301\n-128\n1\ntrue\n"
    );
}

#[test]
fn array_stores_preserve_order_across_branches() {
    let src = r#"package demo; class Main {
        static String order = "";
        static long[] array(boolean missing) { order += "a"; return missing ? null : new long[1]; }
        static int index() { order += "i"; return 0; }
        static long value() { order += "v"; return 19L; }
        static long write(boolean yes, boolean missing) {
            return array(missing)[index()] = yes ? value() : 11L;
        }
        public static void main(String[] args) {
            System.out.println(write(true, false));
            try { write(true, true); } catch (NullPointerException e) { System.out.println(order); }
            double[][] m = {{args.length == 0 ? 3.5 : 4}, {switch (args.length) { default -> 5.5; }}};
            System.out.println(m[0][0] + m[1][0]);
        }
    }"#;
    assert_eq!(
        compare_program("array-store-branches", src),
        b"19\naivaiv\n9.0\n"
    );
}

#[test]
fn constant_true_loops_only_fall_through_on_break() {
    let source = r#"package demo; class Main {
        static final boolean ALWAYS = true;
        static int scan(int n) { while (true) { if (--n == 0) return 7; } }
        static int skip(int i) { for (; ALWAYS; i++) { if (i < 3) continue; return i; } }
        static int stop(boolean b) {
            final int x;
            while (ALWAYS) { if (b) { x = 4; break; } return 8; }
            return x;
        }
        public static void main(String[] args) {
            System.out.println(scan(2) + skip(1) + stop(true) + stop(false));
        }
    }"#;
    assert_eq!(compare_program("constant-true-loop", source), b"22\n");
    let w = Workspace::new("missing-loop-return");
    let file = w.0.join("Bad.java");
    for body in [
        "while (true) { if (b) break; }",
        "final int x; while (b) { x = 1; continue; } return 0;",
        "final int x; for (; b; x = 2) { } return 0;",
        "final int x; do { x = 1; } while (b); return x;",
    ] {
        fs::write(
            &file,
            format!("class Bad {{ int run(boolean b) {{ {body} }} }}"),
        )
        .unwrap();
        for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = cmd.arg("-d").arg(&w.0).arg(&file).output().unwrap();
            assert!(!result.status.success(), "{cmd:?} accepted {body}");
        }
    }
}

#[test]
fn flat_map_infers_elements_across_lambda_return_paths() {
    let src = r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        class Main {
            static List<String> names(List<String> values) {
                return values.stream().flatMap(s -> {
                    if (s.isEmpty()) return Stream.empty();
                    return Stream.ofNullable(s.trim());
                }).filter(s -> !s.isEmpty()).toList();
            }
            static List<Number> numbers(List<String> values) {
                return values.stream().<Number>flatMap(s -> {
                    if (s.isEmpty()) return Stream.of(3L);
                    return Stream.of(4);
                }).toList();
            }
            static List<Long> entries(List<String> values) {
                return values.stream().flatMap(s -> s.isEmpty() ? Stream.empty() : Stream.of(Map.entry(s, 7L)))
                    .map(e -> e.getValue()).toList();
            }
            static Map<String,Long> collect(List<String> values) {
                return values.stream().flatMap(s -> {
                    String key = s.trim();
                    return key.isEmpty() ? Stream.empty() : Stream.of(Map.entry(key, 7L));
                }).collect(Collectors.toMap(Map.Entry::getKey, Map.Entry::getValue));
            }
            public static void main(String[] args) {
                var values = List.of("", " test ");
                System.out.println(names(values).get(0));
                System.out.println(numbers(values).get(0).longValue());
                System.out.println(entries(values));
                System.out.println(collect(values).get("test"));
                System.out.println(values.stream().map(v -> Optional.empty()).toList().get(0).isEmpty());
                System.out.println(values.stream().map(v -> v.isEmpty() ? 1 : 2L).toList().get(0).getClass().getName());

            }
        }"#;
    assert_eq!(
        compare_program("flat-map-returns", src),
        b"test\n3\n[7]\n7\ntrue\njava.lang.Long\n"
    );
}

#[test]
fn diamond_uses_function_results_before_chained_calls() {
    let src = r#"package demo;
        import java.util.function.*;
        class Main {
            record Lazy<T>(Supplier<T> source) { Lazy<T> self() { return this; } }
            record Convert<R,A>(Function<A,R> fn, Supplier<A> source) {
                R run() { return fn.apply(source.get()); }
            }
            static class Combined<T> {
                Supplier<T> selected;
                Combined(boolean left, Supplier<T> a, Supplier<T> b) { selected = left ? a : b; }
                T value() { return selected.get(); }
            }
            static String name() { return "value"; }
            public static void main(String[] args) {
                System.out.println(new Lazy<>(() -> " text ").self().source().get().trim());
                System.out.println(new Convert<>(s -> s.length(), Main::name).run().intValue());
                System.out.println(new Combined<>(false, () -> 4, () -> 9L).value().longValue());
            }
        }"#;
    assert_eq!(
        compare_program("diamond-functional-arguments", src),
        b"text\n5\n9\n"
    );
}

#[test]
fn diamond_infers_concrete_arguments_under_wildcard_targets() {
    let source = r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        interface Code { int value(); }
        record Entry(int value) implements Code {}
        record Codes<T extends Code>(List<Codes<T>> children, List<T> values) {}
        record Bound<T extends Number>(Class<T> type) {}
        class Main {
            static Bound<?> bound(Class<?> raw) { return new Bound<>(raw.asSubclass(Number.class)); }
            static Codes<? extends Code> first() {
                return new Codes<>(List.of(), Stream.of(1,2).map(i -> new Entry(i)).toList());
            }
            static Codes<? extends Code> second() {
                var actual = new Codes<>(List.of(), Stream.of(1,2).map(i -> new Entry(i)).toList());
                return actual;
            }
            public static void main(String[] args) {
                System.out.println(first().values().get(0).value() + second().values().get(1).value());
                System.out.println(bound(Integer.class).type().getName());
            }
        }"#;
    assert_eq!(
        compare_program("wildcard-diamond", source),
        b"3\njava.lang.Integer\n"
    );
    let w = Workspace::new("invalid-wildcard-diamond");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        source.replace(
            "return new Codes<>(List.of(), Stream.of(1,2).map(i -> new Entry(i)).toList());",
            "return new Codes<>(List.of(), List.of(1));",
        ),
    )
    .unwrap();
    for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        assert!(
            !cmd.arg("-d")
                .arg(&w.0)
                .arg(&file)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn standalone_conditionals_keep_common_supertypes() {
    let src = r#"package demo; import java.io.Serializable;
        class Main {
            interface Named { String name(); }
            static class Left implements Named { public String name() { return "left"; } }
            static class Right implements Named { public String name() { return "right"; } }
            static String describe(Named value) { return value.name(); }
            static String describe(Object value) { return "object"; }
            static String array(Serializable value) { return "array"; }
            static String array(Object value) { return "object"; }
            public static void main(String[] args) {
                boolean b = args.length == 0;
                var named = b ? new Left() : new Right();
                System.out.println(describe(named));
                System.out.println(describe(b ? new Right() : new Left()));
                var values = b ? new long[]{1L} : new int[]{2};
                System.out.println(array(values));
            }
        }"#;
    assert_eq!(
        compare_program("conditional-common-super", src),
        b"left\nright\narray\n"
    );
}

#[test]
fn target_inference_checks_sibling_arguments_and_defaults_null_inputs() {
    let src = r#"package demo;
        import java.time.ZonedDateTime;
        class Main {
            interface Expr<T> {}
            interface Path<T> extends Expr<T> {}
            static <T> Path<T> path(String key) { return null; }
            static <T> Expr<T> coalesce(Expr<? extends T> a, Expr<? extends T> b) { return a == null ? null : path("a"); }
            static <T> Expr<T> coalesce(Expr<? extends T> a, T b) { throw new AssertionError(); }
            static <T extends Comparable<? super T>> boolean compare(Expr<? extends T> a, T b) { return true; }
            static <T extends Comparable<? super T>> boolean compare(Expr<? extends T> a, Expr<? extends T> b) { return false; }
            static boolean later(ZonedDateTime t) {
                return compare(coalesce(path("a"), path("b")), t.plusDays(1));
            }
            record Response<T>(Class<T> type) {}
            static <T,R> Response<T> send(R body, Class<T> type, Object... options) { return new Response<>(type); }
            static Response<String> response() { return send(null, String.class, "option"); }
            public static void main(String[] args) {
                System.out.println(later(ZonedDateTime.parse("2020-01-01T00:00:00Z")));
                System.out.println(response().type().getName());
            }
        }"#;
    assert_eq!(
        compare_program("target-inference-siblings", src),
        b"true\njava.lang.String\n"
    );
}

#[test]
fn wildcard_targets_allow_different_values_for_repeated_type_parameters() {
    let src = r#"package demo; import java.util.*;
        class Main {
            static <K,V> Map<K,V> pair(K a, V x, K b, V y) { return Map.of(a, x, b, y); }
            static Map<String,?> data() { return pair("ok", true, "msg", "text"); }
            static Map<String,Number> numbers() { return pair("one", 1, "two", 2L); }
            static int count(Map<String,?> data) { return data.size(); }
            static int heterogeneous(Long n, Set<Long> ids, boolean flag, Set<String> names) {
                return count(Map.of("n", Objects.requireNonNull(n), "ids", ids, "flag", flag, "names", names))
                    + count(pair("a", ids, "b", Objects.requireNonNull(n)));
            }
            public static void main(String[] args) {
                System.out.println(data().get("ok").toString());
                System.out.println(numbers().get("two").longValue());
                System.out.println(heterogeneous(5L, Set.of(7L), true, Set.of("x")));
            }
        }"#;
    assert_eq!(compare_program("map-value-inference", src), b"true\n2\n6\n");
    let w = Workspace::new("invalid-map-value");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        src.replace("Map<String,?> data()", "Map<String,String> data()"),
    )
    .unwrap();
    for mut cmd in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        let result = cmd.arg("-d").arg(&w.0).arg(&file).output().unwrap();
        assert!(
            !result.status.success(),
            "{cmd:?} accepted non-string value"
        );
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
fn unnamed_module_reads_resolved_modules_and_exported_packages() {
    let w = Workspace::new("system-modules");
    let source = w.0.join("Test.java");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .unwrap();
    let compare = |options: &[&str], accepted: bool| {
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler
                .current_dir(&w.0)
                .args(["--system", home])
                .args(options)
                .arg("Test.java")
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                accepted,
                "{compiler:?}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    };
    fs::write(
        &source,
        "import com.sun.tools.javac.util.Context; class Test { Context context; }",
    )
    .unwrap();
    compare(&[], false);
    compare(&["--add-modules=jdk.compiler"], false);
    compare(
        &[
            "--add-exports",
            "jdk.compiler/com.sun.tools.javac.util=java.compiler",
        ],
        false,
    );
    compare(
        &[
            "--add-modules",
            "java.compiler,jdk.compiler",
            "--add-exports=jdk.compiler/com.sun.tools.javac.util=ALL-UNNAMED",
        ],
        true,
    );
    fs::write(
        &source,
        "class Test { jdk.incubator.vector.IntVector vector; }",
    )
    .unwrap();
    compare(&[], false);
    compare(&["--add-modules", "jdk.incubator.vector"], true);
    compare(&["--add-modules", "ravac.missing.module"], false);
}

#[test]
fn source_path_compiles_reachable_units_from_directories_and_jars() {
    let w = Workspace::new("source-path");
    let src = w.0.join("src/p");
    let dependency = w.0.join("lib/q");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dependency).unwrap();
    fs::write(w.0.join("Main.java"), "import p.*; class Main { public static void main(String[] args) { System.out.println(A.value()); } }").unwrap();
    fs::write(src.join("A.java"), "package p; public class A { public static int value() { return q.B.value(); } } class Secondary {}").unwrap();
    fs::write(src.join("Unrelated.java"), "broken {").unwrap();
    fs::write(
        dependency.join("B.java"),
        "package q; public class B { p.A cycle; public static int value() { return 42; } }",
    )
    .unwrap();
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "source.jar", "-C", "lib", "q"]),
    );
    let roots = env::join_paths(["src", "source.jar"]).unwrap();
    for (compiler, out) in [
        (jdk("javac"), "jdk"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "rust"),
    ] {
        for implicit in [true, false] {
            let dest = format!("{out}-{implicit}");
            let mut cmd = Command::new(compiler.get_program());
            success(
                cmd.current_dir(&w.0)
                    .args([
                        "-d",
                        &dest,
                        if implicit {
                            "-implicit:class"
                        } else {
                            "-implicit:none"
                        },
                        "--source-path",
                    ])
                    .arg(&roots)
                    .arg("Main.java"),
            );
            for file in ["p/A.class", "p/Secondary.class", "q/B.class"] {
                assert_eq!(
                    w.0.join(&dest).join(file).exists(),
                    implicit,
                    "{dest}/{file}"
                );
            }
            assert!(w.0.join(&dest).join("Main.class").exists());
            if implicit {
                let run = success(jdk("java").current_dir(&w.0).args([
                    "-Xverify:all",
                    "-cp",
                    &dest,
                    "Main",
                ]));
                assert_eq!(run.stdout, b"42\n");
            }
        }
    }
}

#[test]
fn source_path_reports_files_missing_the_requested_type() {
    let w = Workspace::new("bad-source");
    fs::create_dir_all(w.0.join("src/p")).unwrap();
    fs::write(w.0.join("src/p/A.java"), "package q; class A {}").unwrap();
    fs::create_dir_all(w.0.join("src/java/lang")).unwrap();
    fs::write(
        w.0.join("src/java/lang/Bork.java"),
        "package java.lang; class Other {}",
    )
    .unwrap();
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "source.jar", "-C", "src", "p"]),
    );
    for (path, source, flags) in [
        (
            "src",
            "package p; class Use { void f() { A a; } p.A.Inner first; p.Missing other; }",
            &[][..],
        ),
        ("src", "import p.*; class Use { A first; A again; }", &[]),
        (
            "source.jar",
            "class Use { int f() { return p.A.Inner.VALUE + p.A.VALUE; } }",
            &[],
        ),
        (
            "src",
            "import java.lang.*; class Use { Bork x; }",
            &["--release", "8", "-Xlint:-options"],
        ),
    ] {
        fs::write(w.0.join("Use.java"), source).unwrap();
        let diagnose = |mut compiler: Command| {
            let result = compiler
                .current_dir(&w.0)
                .args(flags)
                .args(["--source-path", path, "-XDrawDiagnostics", "Use.java"])
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            result.stderr
        };
        assert_eq!(
            diagnose(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            diagnose(jdk("javac")),
            "{path}"
        );
    }
}

#[test]
fn source_encoding_applies_to_explicit_directory_and_archived_sources() {
    let w = Workspace::new("source-encoding");
    fs::create_dir(w.0.join("src")).unwrap();
    fs::create_dir(w.0.join("lib")).unwrap();
    fs::write(w.0.join("Main.java"), b"class Main { public static void main(String[] args) { System.out.println(\"\x80\" + A.value() + B.value()); } }").unwrap();
    fs::write(
        w.0.join("src/A.java"),
        b"class A { static String value() { return \"\x9c\"; } }",
    )
    .unwrap();
    fs::write(
        w.0.join("lib/B.java"),
        b"class B { static String value() { return \"\xe9\"; } }",
    )
    .unwrap();
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "src.jar", "-C", "lib", "B.java"]),
    );
    let roots = env::join_paths(["src", "src.jar"]).unwrap();
    for (mut cc, out) in [
        (jdk("javac"), "javac"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        success(
            cc.current_dir(&w.0)
                .args(["-d", out, "-encoding", "Cp1252", "--source-path"])
                .arg(&roots)
                .arg("Main.java"),
        );
        assert_eq!(
            success(jdk("java").current_dir(&w.0).args([
                "-Dfile.encoding=UTF-8",
                "-Xverify:all",
                "-cp",
                out,
                "Main"
            ]))
            .stdout,
            "€œé\n".as_bytes()
        );
    }
}

#[test]
fn malformed_source_encodings_match_javac() {
    let w = Workspace::new("malformed-encoding");
    let encode = |s: &str| {
        s.encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>()
    };
    let mut utf16 = encode("class C {\r\n//🦀\t");
    utf16.extend_from_slice(&[0xd8, 0x00, 0x00, 0x61]);
    utf16.extend(encode("\n}"));
    for (name, data) in [
        ("unicodeBIG", utf16),
        ("utf8", b"class C {\n//a\xed\xa0\x80\xff\n}".to_vec()),
        ("ascii", b"class C {\r//\t\xff\x80\r}".to_vec()),
        ("cp5348", b"class C {\n//\x81\n}".to_vec()),
    ] {
        fs::write(w.0.join("C.java"), data).unwrap();
        let compare = |mut cc: Command| {
            let result = cc
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-encoding", name, "C.java"])
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(1));
            assert!(!w.0.join("C.class").exists());
            result.stderr
        };
        assert_eq!(
            compare(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            compare(jdk("javac"))
        );
    }
}

#[test]
fn implicit_source_selection_respects_classpath_order_and_timestamps() {
    use std::time::{Duration, UNIX_EPOCH};
    let w = Workspace::new("source-preference");
    fs::create_dir(w.0.join("bin")).unwrap();
    let helper = w.0.join("Helper.java");
    fs::write(
        &helper,
        "class Helper { static int oldMethod() { return 1; } }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "bin", "Helper.java"]),
    );
    fs::write(
        &helper,
        "class Helper { static int newMethod() { return 2; } }",
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        "class Main { int i = Helper.newMethod(); }",
    )
    .unwrap();
    fs::File::open(&helper)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    let paths = env::join_paths(["bin", "."]).unwrap();
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        for (flag, expected) in [("-Xprefer:newer", false), ("-Xprefer:source", true)] {
            let result = Command::new(compiler.get_program())
                .current_dir(&w.0)
                .args(["-cp"])
                .arg(&paths)
                .args([flag, "-d", "out", "Main.java"])
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                expected,
                "{compiler:?}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let result = compiler
            .current_dir(&w.0)
            .args(["-cp"])
            .arg(&paths)
            .args(["--source-path", "", "-d", "out", "Main.java"])
            .output()
            .unwrap();
        assert!(!result.status.success());
    }
}

#[test]
fn classpath_lookup_distinguishes_type_and_package_case() {
    let w = Workspace::new("package-case");
    fs::write(
        w.0.join("Tools.java"),
        "package tools; public class Tools { public static int n() { return 42; } }",
    )
    .unwrap();
    fs::write(
        w.0.join("Client.java"),
        "package tools; class Client { int i = tools.Tools.n(); }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "bin", "Tools.java"]),
    );
    for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
        success(
            compiler
                .current_dir(&w.0)
                .args(["-cp", "bin", "-d", "out", "Client.java"]),
        );
    }
}

#[test]
fn members_of_inaccessible_return_types_match_javac() {
    let w = Workspace::new("hidden-return");
    fs::create_dir(w.0.join("lib")).unwrap();
    fs::write(w.0.join("lib/Api.java"), "package lib; public class Api { public static Hidden get() { return null; } public int field; } class Hidden extends Api {}").unwrap();
    for (stmt, valid) in [
        ("Object obj = lib.Api.get();", true),
        ("lib.Api.get().toString();", false),
        ("int n = lib.Api.get().field;", false),
    ] {
        fs::write(
            w.0.join("Main.java"),
            format!("class Main {{ void test() {{ {stmt} }} }}"),
        )
        .unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let output = compiler
                .current_dir(&w.0)
                .args(["-sourcepath", ".", "-d", "out", "Main.java"])
                .output()
                .unwrap();
            assert_eq!(
                valid,
                output.status.success(),
                "{compiler:?}, {stmt}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn recursive_bounds_and_conversion_diagnostics_match_javac() {
    let w = Workspace::new("recursive-subtype");
    let source = w.0.join("Bounds.java");
    let valid = r#"class Bounds {
    static class Box<E> {}
    static class Amount<T extends Amount<T>> {}
    static class Money extends Amount<Money> {}
    static Money narrow(Amount<?> value) { return (Money) value; }
    static <X extends Box<Box<? super X>>> Box<? extends Box<? super X>> good(X x) {
        Box<Box<? super X>> exact = x;
        return exact;
    }
}"#;
    fs::write(&source, valid).unwrap();
    let compile = |mut command: Command, dir: &str| {
        command
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "-d", dir, "Bounds.java"])
            .output()
            .unwrap()
    };
    let ravac = || Command::new(env!("CARGO_BIN_EXE_ravac"));
    assert!(compile(jdk("javac"), "jdk").status.success());
    assert!(compile(ravac(), "rust").status.success());

    fs::write(
        &source,
        valid.replace(
            "        return exact;",
            "        Box<? super X> impossible = x;\n        return exact;",
        ),
    )
    .unwrap();
    let compare = || {
        let reference = compile(jdk("javac"), "invalid-jdk");
        let actual = compile(ravac(), "invalid-rust");
        assert_eq!(reference.status.code(), Some(1));
        assert_eq!(actual.status.code(), Some(1));
        assert_eq!(
            String::from_utf8(actual.stderr).unwrap(),
            String::from_utf8(reference.stderr).unwrap()
        );
        assert!(!w.0.join("invalid-rust/Bounds.class").exists());
    };
    compare();
    fs::write(
        &source,
        r#"class Bounds {
    String badField = 42;
    Bounds() {}
    Bounds(int x) {}
    Object value() { return null; }
    byte bad(int i, java.util.List<?> values) {
        int a = values.get(0);
        String b = (i + 1);
        a = value();
        return i;
    }
}"#,
    )
    .unwrap();
    compare();
}

#[test]
fn inheritance_checks_follow_qualifiers_and_binary_parents() {
    let hiding = r#"package demo; class A { public class demo {} }
class B extends demo.A { private class demo {} }
class Main extends demo.B { public static void main(String[] args) { System.out.println(1); } }"#;
    assert_eq!(compare_program("package-qualifier", hiding), b"1\n");
    let w = Workspace::new("inheritance");
    let source = w.0.join("Hierarchy.java");
    fs::write(
        &source,
        r#"
class Base<T> {}
class Node extends Base<Node> {}
interface Common {}
interface Left extends Common {}
interface Right extends Common {}
class Diamond implements Left, Right {}
class Parent {}
class Child extends Parent {}
"#,
    )
    .unwrap();
    let compile = |mut compiler: Command, args: &[&str]| {
        compiler
            .current_dir(&w.0)
            .args(args)
            .arg("Hierarchy.java")
            .output()
            .unwrap()
    };
    let ravac = || Command::new(env!("CARGO_BIN_EXE_ravac"));
    for (compiler, dest) in [(ravac(), "ours"), (jdk("javac"), "jdk")] {
        let out = compile(compiler, &["-d", dest]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for invalid in [
        "class Parent extends Child {}",
        "class Host { static class A { interface I {} } static class B extends A implements C.I {} static class C extends A implements B.I {} }",
        "class Host { static final class F<T> {} } class Bad extends Host.F<Integer> implements Host.F<String> {}",
        "class Host { void m() { class Local extends Local {} } }",
    ] {
        fs::write(&source, invalid).unwrap();
        for cp in ["jdk", "ours"] {
            let args = ["-XDrawDiagnostics", "-cp", cp, "-d", "rejected"];
            let expected = compile(jdk("javac"), &args);
            let actual = compile(ravac(), &args);
            assert_eq!(expected.status.code(), Some(1));
            assert_eq!(actual.status.code(), Some(1));
            assert_eq!(
                String::from_utf8(actual.stderr).unwrap(),
                String::from_utf8(expected.stderr).unwrap(),
                "{invalid}"
            );
            assert!(!w.0.join("rejected/Parent.class").exists());
        }
    }
}

#[test]
fn formal_bounds_and_generic_throwables_match_javac() {
    let w = Workspace::new("formal-bounds");
    let source = w.0.join("Test.java");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .unwrap();
    let cases = [
        (
            true,
            "interface I<T>{} interface L extends I<java.util.List<?>[]>{} interface R extends I<java.util.List<? extends Object>[]>{} interface Test extends L,R{}",
        ),
        (
            true,
            "class B<T extends Number>{} interface I<T>{} interface L extends I<B<? super Number>>{} interface R extends I<B<Number>>{} interface Test extends L,R{}",
        ),
        (
            false,
            "class B<T extends Number>{} interface I<T>{} interface L extends I<B<? super Integer>>{} interface R extends I<B<Integer>>{} interface Test extends L,R{}",
        ),
        (
            true,
            "interface I<T>{} interface J<T> extends I<String>{} class Test { <M> void f(){class L implements I<String>,J<M>{}} }",
        ),
        (
            true,
            "class Test<T> { interface I<T>{} class Base implements I<T> {} class Sub extends Base implements I<T> {} }",
        ),
        (
            false,
            "class Test<T> { interface I<T>{} class Base implements I<T> {} class Sub extends Base implements I<String> {} }",
        ),
        (
            true,
            "interface I<T>{} interface L extends I<java.util.List<?>>{} interface R extends I<java.util.List<? extends Object>>{} interface Test extends L,R{}",
        ),
        (
            false,
            "interface I<T>{} interface L extends I<String>{} interface R extends I<Integer>{} abstract class Test implements L,R{}",
        ),
        (false, "class Test<T extends String & Comparable<Test>> {}"),
        (
            true,
            "class Test<T extends Comparable<T>> { static class Ok extends Exception {} }",
        ),
        (
            true,
            "class Test<X> { <A extends B, B extends Comparable<A>> void m() {} static void m(int i) { class Ok extends Exception {} } }",
        ),
        (
            true,
            "class Test<X> { class Member {} <T extends Test<X>.Member> void m() {} }",
        ),
        (
            false,
            "class Test<A extends B, B extends C, C extends B, D extends D> {}",
        ),
        (
            false,
            "class Test<X> { <A extends X & Runnable, B extends Runnable & java.lang.Number> void m() {} }",
        ),
        (
            false,
            "interface I<T> {} class Test<A extends I<A> & I<A>> implements I<A>, I<A> {}",
        ),
        (
            false,
            "class Test<T> { void m() { class Local extends Exception {} } }",
        ),
        (
            false,
            "class Test<T> { Object instance = new Exception() {}; static Object shared = new Exception() {}; }",
        ),
    ];
    for (valid, text) in cases {
        fs::write(&source, text).unwrap();
        let compile = |mut compiler: Command, dest: &str| {
            compiler
                .current_dir(&w.0)
                .args([
                    "--system",
                    home,
                    "-XDrawDiagnostics",
                    "-d",
                    dest,
                    "Test.java",
                ])
                .output()
                .unwrap()
        };
        let expected = compile(jdk("javac"), "reference");
        let actual = compile(
            Command::new(env!("CARGO_BIN_EXE_ravac")),
            if valid { "ours" } else { "rejected" },
        );
        assert_eq!(expected.status.success(), valid, "{text}");
        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{text}: {}",
            String::from_utf8_lossy(&actual.stderr)
        );
        assert_eq!(
            String::from_utf8(actual.stderr).unwrap(),
            String::from_utf8(expected.stderr).unwrap(),
            "{text}"
        );
        assert!(!w.0.join("rejected/Test.class").exists());
    }
}

#[test]
fn initializer_references_match_javac() {
    let w = Workspace::new("initializer-references");
    for code in [
        "class Q { Runnable r=()->{Runnable inner=()->r.run();}; static {int x=y;} static int y; }",
        "class Q { static int x=Q.x; static final int a=Q.b,b=42; int n=this.n; }",
        "class Q { static int f=y++; static final int y=1; }",
        "enum Q {A(Q.B), B(null); Q(Q q){} }",
        "class Q { Runnable r; void f(){ final Runnable r=()->System.out.println(r); } }",
    ] {
        fs::write(w.0.join("Q.java"), code).unwrap();
        for flags in [
            &[][..],
            &["-XDuseBeforeDeclarationWarning"],
            &["--should-stop=ifNoError=ATTR"],
        ] {
            let compile = |mut cmd: Command| {
                let output = cmd
                    .current_dir(&w.0)
                    .arg("-XDrawDiagnostics")
                    .args(flags)
                    .arg("Q.java")
                    .output()
                    .unwrap();
                (
                    output.status.code(),
                    String::from_utf8(output.stderr).unwrap(),
                )
            };
            assert_eq!(
                compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
                compile(jdk("javac")),
                "{code}, {flags:?}"
            );
        }
    }

    let program = r#"package demo;
        class Main {
            static int f(boolean b) {
                int x = (b ? (x=4) : (x=7)) + x++;
                return x;
            }
            public static void main(String[] args) {
                System.out.println(f(true) + f(false));
            }
        }"#;
    assert_eq!(compare_program("local-initializer", program), b"22\n");
}

#[test]
fn captured_locals_match_javac_across_nested_scopes_and_phases() {
    let w = Workspace::new("capture-phases");
    for body in [
        "int n; if(b)n=7; else n=9; Runnable r=()->use(n); r.run();",
        "int n; Runnable r=()->use(n+n);",
        "int n=0; Runnable r=()->{use(n);n++;};",
        "int n=0; Runnable r=()->{Runnable q=new Runnable(){public void run(){use(n);}};}; n++;",
        "int n=0; Runnable r=new Runnable(){public void run(){Runnable q=()->use(n);}}; n++;",
        "int n; Runnable r=new Runnable(){public void run(){n=2;use(n);}};",
        "final int n=val(); Runnable r=()->{n++;};",
        "java.io.InputStream s=null; try(s){} s=null;",
    ] {
        fs::write(w.0.join("Probe.java"), format!("class Probe {{ static int val(){{return 1;}} static void use(int n){{System.out.println(n);}} static void test(boolean b)throws Exception{{{body}}} public static void main(String[] a)throws Exception{{test(true);}} }}")).unwrap();
        for analyze_only in [false, true] {
            let run = |label, mut compiler: Command| {
                let dest = w.0.join(label);
                let cmd = compiler
                    .current_dir(&w.0)
                    .args(["-XDrawDiagnostics", "-d"])
                    .arg(&dest);
                if analyze_only {
                    cmd.arg("--should-stop=ifNoError=ATTR");
                }
                let r = cmd.arg("Probe.java").output().unwrap();
                let stdout = (r.status.success() && !analyze_only).then(|| {
                    success(
                        jdk("java")
                            .arg("-Xverify:all")
                            .arg("-cp")
                            .arg(&dest)
                            .arg("Probe"),
                    )
                    .stdout
                });
                (
                    r.status.code(),
                    String::from_utf8(r.stderr).unwrap(),
                    stdout,
                )
            };
            assert_eq!(
                run("rust", Command::new(env!("CARGO_BIN_EXE_ravac"))),
                run("jdk", jdk("javac")),
                "{body}, analyze_only={analyze_only}"
            );
        }
    }
}

#[test]
fn stop_policies_match_javac_diagnostics_and_output() {
    let w = Workspace::new("stop-policy");
    let valid =
        "class Unit { static Runnable f() { return new Runnable() { public void run() {} }; } }";
    let flow = "class Unit { int f() {} void g() { int n; System.out.println(n); } }";
    let mixed = "class Unit { int f() {} int n = \"bad\"; }";
    for (i, (text, options)) in [
        (valid, vec!["--should-stop=at=FLOW", "-XDdev"]),
        (valid, vec!["--should-stop", "ifNoError=FLOW"]),
        (valid, vec!["-XDshould-stop.ifNoError=ATTR"]),
        (flow, vec!["-XDshould-stop.ifError=ATTR"]),
        (flow, vec!["--should-stop=ifNoError=ATTR"]),
        (
            mixed,
            vec!["-XDshould-stop.at=FLOW", "--should-stop=ifError=ATTR"],
        ),
        (mixed, vec!["--should-stop=ifNoError=ATTR;ifError=FLOW"]),
        (
            "class Unit { Missing f; int t() {} }",
            vec!["--should-stop=at=FLOW"],
        ),
        ("class Unit { { break; } }", vec!["--should-stop=at=FLOW"]),
        (
            "class Unit { void f() throws Exception {} void g() { f(); } }",
            vec!["--should-stop=ifNoError=ATTR"],
        ),
    ]
    .into_iter()
    .chain((default_release() >= 25).then_some((
        "class Unit {} class Bad { void f(){return; System.out.println();} }",
        vec!["--release", "21", "--should-stop=ifError=WARN"],
    )))
    .enumerate()
    {
        fs::write(w.0.join("Unit.java"), text).unwrap();
        let run = |mut compiler: Command, label| {
            let dest = w.0.join(format!("{label}-{i}"));
            let result = compiler
                .current_dir(&w.0)
                .args(&options)
                .args(["-XDrawDiagnostics", "-d"])
                .arg(&dest)
                .arg("Unit.java")
                .output()
                .unwrap();
            let files = ["Unit.class", "Unit$1.class"].map(|f| dest.join(f).is_file());
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
                files,
            )
        };
        let expected = run(jdk("javac"), "jdk");
        assert_eq!(
            run(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
            expected,
            "{text} {options:?}"
        );
    }
}

#[test]
fn unused_imports_match_javac_with_source_and_binary_dependencies() {
    let w = Workspace::new("unused-imports");
    fs::write(w.0.join("Root.java"), "package lib; public class Root { public static class Nested {} public static int field; static int local; }").unwrap();
    fs::write(
        w.0.join("Child.java"),
        "package child; public class Child extends lib.Root {}",
    )
    .unwrap();
    fs::write(
        w.0.join("Real$Name.java"),
        "package lib; public class Real$Name {}",
    )
    .unwrap();
    let dependencies = ["Root.java", "Child.java", "Real$Name.java"];
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "bin"])
            .args(dependencies),
    );
    for (release, valid, text) in [
        ("21", true, "import static child.Child.field;"),
        ("21", true, "import static child.Child.Nested;"),
        ("21", false, "package lib; import static child.Child.local;"),
        ("21", false, "import static child.Child.missing;"),
        ("21", false, "import child.Child.Nested;"),
        ("21", false, "import lib.Root.field.*;"),
        ("21", false, "import lib.Root$Nested;"),
        ("21", true, "import lib.Real$Name;"),
        (
            "21",
            false,
            "package client; import lib.Root; class Root {}",
        ),
        ("8", true, "import javax.*; import javax.swing.*;"),
        ("21", false, "import javax.*; import javax.swing.*;"),
    ] {
        fs::write(w.0.join("Unit.java"), text).unwrap();
        for from_source in [true, false] {
            let compile = |mut compiler: Command, dest| {
                compiler.current_dir(&w.0).args([
                    "--release",
                    release,
                    "-Xlint:-options",
                    "-XDrawDiagnostics",
                    "-d",
                    dest,
                ]);
                if from_source {
                    compiler.args(dependencies);
                } else {
                    compiler.args(["-cp", "bin"]);
                }
                compiler.arg("Unit.java").output().unwrap()
            };
            let reference = compile(jdk("javac"), "jdk");
            let actual = compile(Command::new(env!("CARGO_BIN_EXE_ravac")), "rust");
            assert_eq!(reference.status.success(), valid, "{text}");
            assert_eq!(actual.status.code(), reference.status.code(), "{text}");
            assert_eq!(
                String::from_utf8_lossy(&actual.stderr),
                String::from_utf8_lossy(&reference.stderr),
                "{text}"
            );
        }
    }
}

#[test]
fn wildcard_imports_from_types_in_jars_respect_scope() {
    let w = Workspace::new("member-imports");
    let lib = w.0.join("Lib.java");
    let child = w.0.join("Child.java");
    let jar = w.0.join("lib.jar");
    let classes = w.0.join("classes");
    fs::write(&lib, "package lib; public class Lib { public interface I<T>{} public interface Mid<U> extends I<java.util.List<U>>{} public class Inner{} private static class Hidden{} public static int field; }").unwrap();
    fs::write(&child, "package lib; public class Child extends Lib {}").unwrap();
    success(jdk("javac").arg("-d").arg(&classes).arg(&lib).arg(&child));
    success(
        jdk("jar")
            .arg("cf")
            .arg(&jar)
            .arg("-C")
            .arg(&classes)
            .arg("."),
    );
    let source = w.0.join("Main.java");
    for (valid, text) in [
        (
            true,
            "import lib.Lib.*; import lib.Lib.*; class Main implements Mid<String>, I<java.util.List<String>> { Inner nested; }",
        ),
        (
            true,
            "import static lib.Child.*; class Main implements Mid<String> {}",
        ),
        (false, "import lib.Lib.*; class Main { Hidden h; }"),
        (false, "import lib.Lib.*; class Main { int x = field; }"),
        (false, "import lib.Child.*; class Main { Inner n; }"),
        (false, "import lib.Child.Mid.*; class Main {}"),
        (false, "import lib.Lib.Hidden.*; class Main {}"),
    ] {
        fs::write(&source, text).unwrap();
        for (mut compiler, dest) in [
            (jdk("javac"), "jdk"),
            (Command::new(env!("CARGO_BIN_EXE_ravac")), "rust"),
        ] {
            let result = compiler
                .current_dir(&w.0)
                .arg("-cp")
                .arg(&jar)
                .args(["-d", dest])
                .arg(&source)
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                valid,
                "{compiler:?}, {text}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}

#[test]
fn source_target_and_platform_are_independent() {
    let w = Workspace::new("source-target");
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
strictfp class Main {
    private static String value() { return java.util.List.of("ok").get(0); }
    static class Nested { static String read() { return value(); } }
    public static void main(String[] args) { System.out.println(Nested.read()); }
}"#,
    )
    .unwrap();
    for (args, target) in [
        (vec!["-source", "1.8", "-target", "8"], 8),
        (vec!["--source=8", "--target=11"], 11),
        (vec!["--source", "16"], default_release()),
    ] {
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .current_dir(&w.0)
                .args(args)
                .args(["-Xlint:-options", "-d", ".", "Main.java"]),
        );
        for name in ["Main", "Main$Nested"] {
            let class = w.0.join("demo").join(format!("{name}.class"));
            assert_eq!(&fs::read(&class).unwrap()[6..8], &[0, target + 44]);
            let dump =
                String::from_utf8(success(jdk("javap").arg("-v").arg(class)).stdout).unwrap();
            assert_eq!(dump.contains("ACC_STRICT"), target < 17);
            assert_eq!(
                dump.contains("NestHost:") || dump.contains("NestMembers:"),
                target >= 11
            );
        }
        assert_eq!(execute(&w.0).stdout, b"ok\n");
    }
    fs::write(w.0.join("Pair.java"), "record Pair(int x) {}").unwrap();
    for (args, valid) in [
        (vec!["--source=15", "--target=21"], false),
        (vec!["--source=16", "--target=21"], true),
        (vec!["--source=17", "--target=16"], false),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(&args)
            .args(["-Xlint:-options", "Pair.java"])
            .output()
            .unwrap();
        assert_eq!(run.status.success(), valid, "{args:?}");
    }
}

#[test]
fn version_option_diagnostics_and_exit_codes() {
    let w = Workspace::new("version-options");
    fs::write(w.0.join("A.java"), "class A {}").unwrap();
    let conflict = format!(
        "- compiler.warn.target.default.source.conflict: 1.8, {}\n",
        default_release()
    );
    let (boot_detail, system_detail) = if default_release() >= 24 {
        (
            ", (compiler.misc.source.no.bootclasspath: 8)",
            ", (compiler.misc.source.no.system.modules.path.with.target: 16, 16)",
        )
    } else {
        ("", "")
    };
    let boot = format!(
        "- compiler.warn.source.no.bootclasspath: 8{boot_detail}\n- compiler.err.warnings.and.werror\n1 error\n1 warning\nonly showing the first 1 warnings, of 3 total; use -Xmaxwarns if you would like to see more\n"
    );
    let system =
        format!("- compiler.warn.source.no.system.modules.path: 16{system_detail}\n1 warning\n");
    for (args, status, message) in [
        ("--source=1.8 -Werror -Xmaxwarns 1", 1, boot.as_str()),
        ("-source 16 --target=16", 0, system.as_str()),
        ("-source 1.8 -target 8 -Werror -Xlint:-options", 0, ""),
        ("--target=1.8", 2, conflict.as_str()),
        (
            "-source 1.8 -target 1.7",
            2,
            "- compiler.warn.source.target.conflict: 1.8, 8\n",
        ),
        (
            "--source=7 --target=7 -nowarn",
            2,
            "- compiler.err.option.removed.source: 7, 8\n- compiler.err.option.removed.target: 7, 8\n",
        ),
        (
            "--release=11 -target 11",
            2,
            "error: option --target cannot be used together with --release\n",
        ),
        ("--source=1.11", 2, "error: invalid source release: 1.11\n"),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(args.split_whitespace())
            .args(["-XDrawDiagnostics", "A.java"])
            .output()
            .unwrap();
        assert_eq!(run.status.code(), Some(status), "{args}");
        assert_eq!(String::from_utf8_lossy(&run.stderr), message, "{args}");
    }
}

#[test]
fn release_selects_platform_methods_and_classfile_version() {
    let w = Workspace::new("release-symbols");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|line| line.trim().strip_prefix("java.home = "))
        .unwrap();
    let source = w.0.join("Main.java");
    let compile = |release: &str| {
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .env("JAVA_HOME", home)
            .current_dir(&w.0)
            .arg(format!("--release={release}"))
            .arg(&source)
            .output()
            .unwrap()
    };
    fs::write(
        &source,
        "class Main { public static void main(String[] a) { System.out.println(42); } }",
    )
    .unwrap();
    for release in 8u8..=21 {
        let result = compile(&release.to_string());
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            &fs::read(w.0.join("Main.class")).unwrap()[6..8],
            &[0, 44 + release]
        );
        assert_eq!(
            success(
                jdk("java")
                    .arg("-Xverify:all")
                    .arg("-cp")
                    .arg(&w.0)
                    .arg("Main")
            )
            .stdout,
            b"42\n"
        );
    }
    fs::write(
        &source,
        "class Main { Object f() { return java.util.List.of(); } }",
    )
    .unwrap();
    assert!(!compile("8").status.success());
    assert!(compile("9").status.success());
    fs::write(
        &source,
        "class Main { Object f() { return java.util.HexFormat.of(); } }",
    )
    .unwrap();
    assert!(!compile("16").status.success());
    assert!(compile("17").status.success());
    fs::write(
        &source,
        "class Main { int f(String s) { return s.indexOf(65, 0, 2); } }",
    )
    .unwrap();
    for (release, expected) in [("17", false), ("20", false), ("21", true)] {
        assert_eq!(compile(release).status.success(), expected);
        assert_eq!(
            jdk("javac")
                .current_dir(&w.0)
                .args(["--release", release])
                .arg(&source)
                .output()
                .unwrap()
                .status
                .success(),
            expected
        );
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
fn debug_options_control_stack_traces_and_variable_tables() {
    let w = Workspace::new("debug-tables");
    let source = r#"class Debug<T> implements Comparable<Debug<T>> {
    static final long CONSTANT = 42;
    public int compareTo(Debug<T> other) { return 0; }
    T pick(T input, long count) {
        T chosen = input;
        if (count > 1) {
            int local = 2;
            System.out.println(local);
        }
        return chosen;
    }
    static class Helper {
        void fail() {
            // end comment\u000a throw new IllegalStateException();
        }
    }
    public static void main(String[] args) {
        new Helper().fail();
    }
}"#;
    fs::write(w.0.join("Other.java"), source.replace('\n', "\r\n")).unwrap();
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|s| s.trim().strip_prefix("java.home = "))
        .unwrap();
    for (flags, file, lines, vars) in [
        (vec![], true, true, false),
        (vec!["-g"], true, true, true),
        (vec!["-g", "-g:none"], false, false, false),
        (vec!["-g:source,vars"], true, false, true),
        (vec!["-g:lines"], false, true, false),
    ] {
        let mut traces = Vec::new();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            success(
                compiler
                    .current_dir(&w.0)
                    .env("JAVA_HOME", home)
                    .args(&flags)
                    .arg("Other.java"),
            );
            let result = success(jdk("javap").current_dir(&w.0).args(["-v", "Debug.class"]));
            let dump = String::from_utf8(result.stdout).unwrap();
            assert_eq!(dump.contains("SourceFile: \"Other.java\""), file);
            assert_eq!(dump.contains("LineNumberTable:"), lines);
            assert_eq!(dump.contains("LocalVariableTable:"), vars);
            assert_eq!(dump.contains("LocalVariableTypeTable:"), vars);
            assert!(!dump.contains("static {};"));
            if vars {
                let entries: Vec<Vec<_>> = dump
                    .lines()
                    .map(|s| s.split_whitespace().collect())
                    .collect();
                for fields in [
                    ["5", "local", "I"],
                    ["4", "chosen", "TT;"],
                    ["2", "count", "J"],
                ] {
                    assert!(
                        entries.iter().any(|e| e.len() == 5 && e[2..] == fields),
                        "{fields:?}"
                    );
                }
            }
            let run = jdk("java")
                .current_dir(&w.0)
                .args(["-Xverify:all", "Debug"])
                .output()
                .unwrap();
            let trace = String::from_utf8(run.stderr).unwrap();
            assert!(trace.contains("java.lang.IllegalStateException"));
            if file && lines {
                assert!(trace.contains("Debug$Helper.fail(Other.java:14)"));
            }
            traces.push(trace);
        }
        assert_eq!(traces[0], traces[1]);
    }
}

#[test]
fn unchecked_diagnostics_and_werror_match_javac() {
    let w = Workspace::new("unchecked-lint");
    let settings = success(jdk("java").args(["-XshowSettings:properties", "-version"]));
    let settings = String::from_utf8(settings.stderr).unwrap();
    let home = settings
        .lines()
        .find_map(|s| s.trim().strip_prefix("java.home = "))
        .unwrap();
    fs::write(
        w.0.join("Example.java"),
        r#"import java.util.List;
class Example {
    static <T> void collect(T... items) {}
    void work(List raw, Object value) {
        List<String> assigned = raw;
        raw.add(value);
        @SuppressWarnings({"unchecked"}) List<String> ignored = (List<String>) value;
        List<String> cast = (List<String>) value;
        collect(cast, assigned);
        collect();
    }
    @SuppressWarnings("unchecked")
    void quiet(List raw) { raw.add("ok"); }
}"#,
    )
    .unwrap();
    for (flags, expected_success) in [
        (vec!["-Werror"], true),
        (vec!["-Xlint:unchecked"], true),
        (vec!["-Xlint:-unchecked", "-Werror"], true),
        (vec!["-Xlint:unchecked", "-Werror"], false),
        (
            vec!["-Xlint:unchecked", "-Xlint:-unchecked", "-Werror"],
            false,
        ),
    ] {
        let mut expected = None;
        for (name, mut compiler) in [
            ("jdk", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(name);
            fs::create_dir_all(&out).unwrap();
            let class = out.join("Example.class");
            fs::write(&class, b"previous").unwrap();
            let result = compiler
                .current_dir(&w.0)
                .env("JAVA_HOME", home)
                .args(["-XDrawDiagnostics", "-d", name])
                .args(&flags)
                .arg("Example.java")
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                expected_success,
                "{flags:?} {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(fs::read(class).unwrap() != b"previous", expected_success);
            if let Some(reference) = expected.as_deref() {
                assert_eq!(
                    String::from_utf8_lossy(&result.stderr),
                    reference,
                    "{flags:?}"
                );
            } else {
                expected = Some(String::from_utf8(result.stderr).unwrap());
            }
        }
    }
}

#[test]
fn nested_lambda_overloads_preserve_bounds_and_run_each_body_once() {
    let src = r#"package demo;
        import java.util.function.Supplier;
        class Main {
            static int calls;
            static <T extends Number> T choose(Number n, Supplier<T> f) {
                calls += 10;
                return f.get();
            }
            static <T> T choose(Object key, Supplier<T> f) {
                calls++;
                return f.get();
            }
            public static void main(String[] args) {
                String text = "ok";
                String s = choose(null, () -> choose(null, () -> text));
                Integer i = choose(null, () -> choose(null, () -> Integer.valueOf(7)));
                System.out.println(s);
                System.out.println(i);
                System.out.println(calls);
            }
        }"#;
    assert_eq!(compare_program("nested-lambda-bounds", src), b"ok\n7\n22\n");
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
fn deprecated_api_uses_match_javac_from_source_and_bytecode() {
    let w = Workspace::new("deprecated-uses");
    fs::write(
        w.0.join("Api.java"),
        r#"package demo;
public class Api {
    @Deprecated public static <T> T identity(T value) { return value; }
    static final boolean REMOVE = true;
    @Deprecated(forRemoval=REMOVE) public static int old = 42;
    @Deprecated public void run() {}
    public int internal() { return old; }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
class Main extends Api {
    public void run() {}
    @SuppressWarnings({"removal","deprecation"})
    static int quiet() { return Api.identity(Api.old); }
    public static void main(String[] args) {
        java.util.function.Function<String,String> f = Api::identity;
        System.out.println(f.apply("ok"));
        System.out.println(Api.old);
    }
}"#,
    )
    .unwrap();
    let lib = w.0.join("lib");
    fs::create_dir(&lib).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .arg("-d")
            .arg(&lib)
            .arg("Api.java"),
    );
    for binary in [false, true] {
        for flags in [
            &[][..],
            &["-Xlint:deprecation"],
            &["-deprecation", "-Werror"],
            &["-nowarn"],
            &["-Xlint:-removal", "-Xmaxwarns", "1"],
        ] {
            let mut reference = None;
            for (dir, mut cc) in [
                ("jdk", jdk("javac")),
                ("rust", Command::new(env!("CARGO_BIN_EXE_ravac"))),
            ] {
                let out = w.0.join(format!("{dir}-{binary}"));
                fs::create_dir_all(&out).unwrap();
                cc.current_dir(&w.0)
                    .args(["-XDrawDiagnostics", "-sourcepath", ""])
                    .args(flags)
                    .arg("-d")
                    .arg(&out);
                if binary {
                    cc.arg("-cp").arg(&lib);
                } else {
                    cc.arg("Api.java");
                }
                let result = cc.arg("Main.java").output().unwrap();
                assert_eq!(
                    result.status.success(),
                    !flags.contains(&"-Werror"),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                if flags.is_empty() {
                    let cp = env::join_paths([&out, &lib]).unwrap();
                    assert_eq!(
                        success(
                            jdk("java")
                                .args(["-Xverify:all", "-cp"])
                                .arg(cp)
                                .arg("demo.Main")
                        )
                        .stdout,
                        b"ok\n42\n"
                    );
                }
                let diagnostics = String::from_utf8(result.stderr).unwrap();
                if let Some(expected) = &reference {
                    assert_eq!(&diagnostics, expected, "binary={binary} {flags:?}");
                } else {
                    reference = Some(diagnostics);
                }
            }
        }
    }
}

#[test]
fn deprecated_doc_tags_match_javac_in_diagnostics_and_classfiles() {
    let w = Workspace::new("deprecated-doc");
    fs::write(
        w.0.join("Api.java"),
        r#"class Api {
    /** @deprecated */ int old, other;
    /*** * @deprecated**/ /** later comment */ void call() {}
    /** inline @deprecated */ int active;
    @SuppressWarnings("dep-ann") /** ignored after modifier */ int current;
    /** @deprecated */ @SuppressWarnings("dep-ann") int quiet;
    /** @deprecated */ @Deprecated int annotated;
    enum Choice { /** @deprecated */ OLD, NEW }
    record Entry(@Deprecated int value) {}
}"#,
    )
    .unwrap();
    let mut reference = Vec::new();
    for (mut compiler, dir) in [
        (jdk("javac"), "reference"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        fs::create_dir(w.0.join(dir)).unwrap();
        let result = success(compiler.current_dir(&w.0).args([
            "--release",
            "21",
            "-XDrawDiagnostics",
            "-d",
            dir,
            "Api.java",
        ]));
        if dir == "reference" {
            reference = result.stderr;
            assert_eq!(
                String::from_utf8_lossy(&reference)
                    .matches("compiler.warn.missing.deprecated.annotation")
                    .count(),
                4
            );
        } else {
            assert_eq!(result.stderr, reference);
        }
        for (class, expected) in [("Api", 5), ("Api$Choice", 1), ("Api$Entry", 2)] {
            let result = success(jdk("javap").current_dir(&w.0).args([
                "-p",
                "-v",
                "-classpath",
                dir,
                class,
            ]));
            assert_eq!(
                String::from_utf8_lossy(&result.stdout)
                    .matches("Deprecated: true")
                    .count(),
                expected
            );
        }
    }
}

#[test]
fn lint_keys_are_accepted_like_javac() {
    let w = Workspace::new("lint-keys");
    fs::write(w.0.join("Example.java"), "class Example {}").unwrap();
    let help = success(jdk("javac").arg("--help-lint"));
    let mut keys: Vec<String> = String::from_utf8_lossy(&help.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("    ")?.split_whitespace().next())
        .filter(|key| key.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
        .map(str::to_owned)
        .collect();
    keys.extend(["incubating", "output-file-clash", "no-such-key"].map(str::to_owned));
    for key in keys {
        for flag in [format!("-Xlint:{key}"), format!("-Xlint:-{key}")] {
            let run = |mut compiler: Command| {
                compiler
                    .current_dir(&w.0)
                    .args(["-d", "out", &flag, "Example.java"])
                    .output()
                    .unwrap()
                    .status
                    .success()
            };
            assert_eq!(
                run(Command::new(env!("CARGO_BIN_EXE_ravac"))),
                run(jdk("javac")),
                "{flag}"
            );
        }
    }
}

#[test]
fn strictfp_diagnostics_match_javac() {
    let w = Workspace::new("strictfp-lint");
    let valid = r#"strictfp interface Example {
    default strictfp void visible() {}
    public @SuppressWarnings({"strictfp"}) default strictfp void quiet() {}
    @SuppressWarnings("strictfp") strictfp class Nested { strictfp void quiet() {} }
}"#;
    let invalid = "abstract strictfp class Example { abstract strictfp void f(); strictfp int a; strictfp Example(){} }";
    for (source, flags, ok) in [
        (valid, &[][..], true),
        (valid, &["-Werror"], false),
        (valid, &["-Werror", "-Xlint:-strictfp"], true),
        (
            valid,
            &["-Xlint:strictfp", "-Xlint:-strictfp", "-Werror"],
            false,
        ),
        (invalid, &[], false),
        (invalid, &["-Xmaxerrs", "1"], false),
        (
            "strictfp class Example { void f() { bad(); } private abstract int g(); }",
            &[],
            false,
        ),
        ("strictfp class Example { void f(void x) {} }", &[], false),
        (
            "strictfp class Example { void f() { abstract class L { abstract strictfp void g(); } } }",
            &[],
            false,
        ),
    ] {
        fs::write(w.0.join("Example.java"), source).unwrap();
        let run = |mut compiler: Command| {
            compiler
                .current_dir(&w.0)
                .arg("-XDrawDiagnostics")
                .args(flags)
                .arg("Example.java")
                .output()
                .unwrap()
        };
        let reference = run(jdk("javac"));
        let actual = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert_eq!(reference.status.success(), ok);
        assert_eq!(actual.status.success(), ok);
        assert_eq!(
            String::from_utf8_lossy(&actual.stderr),
            String::from_utf8_lossy(&reference.stderr)
        );
    }
}

#[test]
fn strict_methods_box_primitives_and_switch_on_narrow_constants() {
    compare_program(
        "strict-methods",
        r#"package demo;
        import java.lang.reflect.Modifier;
        strictfp class Main {
            static class Tags { static final byte FIRST = -2; static final short LAST = FIRST + 200; }
            static strictfp Object value(short tag, char ch) {
                switch (tag) {
                    case Tags.FIRST: return (Character) ch;
                    case Tags.LAST: return (Number) 200L;
                    default: return null;
                }
            }
            public static void main(String[] args) throws Exception {
                System.out.println(value(Tags.FIRST, 'x'));
                System.out.println(value(Tags.LAST, 'y'));
                System.out.println(Modifier.isStrict(Main.class.getDeclaredMethod("value", short.class, char.class).getModifiers()));
            }
        }"#,
    );
}

#[test]
fn constructor_returns_apply_enclosing_finally_blocks() {
    let output = compare_program(
        "constructor-finally-assignments",
        r#"package demo;
        class Main {
            final int x, y;
            Main(boolean early) {
                try {
                    try {
                        synchronized (this) {
                            if (early) return;
                        }
                    } finally {
                        x = 4;
                    }
                } finally {
                    y = 2;
                }
            }
            public static void main(String[] args) {
                int value;
                if (true) value = new Main(true).x;
                int result = true ? (value = value + new Main(false).y) : 0;
                System.out.println(result);
                System.out.println(value);
            }
        }"#,
    );
    assert_eq!(output, b"6\n6\n");
}

#[test]
fn assignment_errors_match_javac_at_each_source_position() {
    let w = Workspace::new("assignment-diagnostics");
    for code in [
        "class C { static final int a, b; final int c, d; }",
        "class C { final int x; C(boolean b) { try { if (b) return; } finally {} } }",
        "class C { final int x; C(boolean b) { try { if (b) { x=1; return; } } finally { x=2; } } }",
        "class C { void f(boolean b) { final int i; while (b) { if (b) i=1; else i=2; } } }",
        "class C { void f() { int i; System.out.println(i); int j=i; final int k; int l=k; k=1; } }",
        "class C { void f(final int i) { i++; } }",
        "class C { void f(boolean p) { final int x; while(p) { if(false)x=1; else x=2; } } }",
        "class C { void f(boolean p) { final int x; while(p) { if(false) { while(p) x=1; } } } }",
        "class C { boolean f(boolean p) { boolean x; return (p && (x=p)) == (p || (x=p)) && x; } }",
        "class C { int f(boolean p, Boolean b) { int x; if(p ? b : p && (x=1)>0) return x; return 0; } }",
        "class C { void f(boolean p) { final int x; assert (x=1)>0; x=2; } }",
    ] {
        fs::write(w.0.join("C.java"), code).unwrap();
        let run = |mut compiler: Command| {
            let out = compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "C.java"])
                .output()
                .unwrap();
            assert!(!out.status.success(), "{code}");
            String::from_utf8(out.stderr).unwrap()
        };
        let reference = run(jdk("javac"));
        let actual = run(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert_eq!(actual, reference, "{code}");
        assert!(!w.0.join("C.class").exists());
    }
}

#[test]
fn multidimensional_arrays_evaluate_lengths_before_allocation() {
    let output = compare_program(
        "multi-array-lengths",
        r#"package demo;
        class Main {
            static int calls;
            static int size(int n) { calls = calls * 10 + 1; return n; }
            static int fail() { throw new IllegalStateException(); }
            static String[][][] rows(boolean b) {
                return new String[size(2)][b ? size(3) : fail()][];
            }
            static int oldBrackets()[][] { return new int[1][2]; }
            public static void main(String[] args) {
                String[][][] values = rows(true);
                System.out.println(values.length + ":" + values[0].length + ":" + values[1][2]);
                System.out.println(calls);
                try { int[][] bad = new int[size(-1)][fail()]; }
                catch (IllegalStateException e) { System.out.println("right dimension evaluated"); }
                try { int[][] bad = new int[0][size(-1)]; }
                catch (NegativeArraySizeException e) { System.out.println("negative dimension"); }
                System.out.println(oldBrackets()[0].length);
            }
        }"#,
    );
    assert_eq!(
        output,
        b"2:3:null\n11\nright dimension evaluated\nnegative dimension\n2\n"
    );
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
fn rawtypes_diagnostics_and_erased_method_references_match_javac() {
    let w = Workspace::new("rawtypes");
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
import java.util.*;
public class Main {
    interface Append<T> { void add(List<T> list, T value); }
    @SuppressWarnings("rawtypes") List quiet;
    Class<List> token;
    Class<Class<List>> nested;
    public static void main(String[] args) {
        Append<String> typed = List::add;
        Append raw = List::add;
        List<String> values = new ArrayList<>();
        typed.add(values, "first");
        raw.add(values, "second");
        System.out.println(values);
    }
}"#,
    )
    .unwrap();
    for fail in [false, true] {
        let mut outputs = Vec::new();
        for (id, mut compiler) in [
            ("reference", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(format!("{id}-{fail}"));
            fs::create_dir(&out).unwrap();
            compiler.args(["--release", "21", "-XDrawDiagnostics", "-Xlint:rawtypes"]);
            if fail {
                compiler.arg("-Werror");
            }
            let result = compiler
                .current_dir(&w.0)
                .arg("-d")
                .arg(&out)
                .arg("Main.java")
                .output()
                .unwrap();
            assert_eq!(
                result.status.success(),
                !fail,
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(out.join("demo/Main.class").exists(), !fail);
            if !fail {
                assert_eq!(execute(&out).stdout, b"[first, second]\n");
            }
            outputs.push(String::from_utf8(result.stderr).unwrap());
        }
        assert_eq!(outputs[0], outputs[1]);
    }
}

#[test]
fn boolean_branches_preserve_assignment_and_short_circuit_effects() {
    let output = compare_program(
        "boolean-flow",
        r#"package demo;
        class Main {
            static int calls;
            static boolean flag(boolean p) { calls++; return p; }
            static int run(boolean p) {
                int x;
                if (flag(p) ? flag(p) && (x=3)>0 : false) return x;
                while (flag(p) || (x=4)<0) {}
                return x;
            }
            static int loop(boolean p) {
                final int x;
                final int skipped;
                for (int n=0; n<2; n++) if (true == false) skipped=0;
                if (!(1L < 2 && "a" != "b")) return skipped;
                while (p) { x=5; return x; }
                x=6;
                return x;
            }
            static int assertion(boolean p) {
                final int x;
                assert p : (x=9);
                x=7;
                return x;
            }
            public static void main(String[] args) {
                System.out.println(run(true) + run(false));
                System.out.println(calls);
                System.out.println(loop(true) + loop(false) + assertion(true));
            }
        }"#,
    );
    assert_eq!(output, b"7\n4\n18\n");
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
fn annotation_processors_generate_sources_resources_and_binary_dependencies() {
    let w = Workspace::new("processing-rounds");
    fs::write(
        w.0.join("Value.java"),
        "package dep; public class Value { public static int answer() { return 42; } }",
    )
    .unwrap();
    fs::write(w.0.join("Gen.java"), r#"
import com.sun.source.tree.ReturnTree;
import com.sun.source.util.*;
import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.*;
import javax.tools.StandardLocation;
@SupportedAnnotationTypes("*")
@SupportedOptions({"label", "fail"})
public class Gen extends AbstractProcessor {
    private int rounds;
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        Filer filer = processingEnv.getFiler();
        try {
            if (round.processingOver()) {
                var trees = Trees.instance(processingEnv);
                JavacTask.instance(processingEnv).addTaskListener(new TaskListener() {
                    public void finished(TaskEvent e) {
                        if (e.getKind() != TaskEvent.Kind.ANALYZE ||
                            !e.getTypeElement().getQualifiedName().contentEquals("p.First")) return;
                        new TreePathScanner<Void,Void>() {
                            public Void visitReturn(ReturnTree tree, Void p) {
                                System.out.println(trees.getTypeMirror(new TreePath(getCurrentPath(), tree.getExpression())));
                                return null;
                            }
                        }.scan(trees.getPath(e.getTypeElement()), null);
                        if (processingEnv.getOptions().containsKey("fail")) {
                            processingEnv.getMessager().printMessage(javax.tools.Diagnostic.Kind.ERROR, "listener failed");
                            return;
                        }
                        try (var out = filer.createSourceFile("p.Late").openWriter()) {
                            out.write("package p; class Late { Missing value; }");
                        } catch (java.io.IOException ex) { throw new AssertionError(ex); }
                    }
                });
                try (var out = filer.createResource(StandardLocation.CLASS_OUTPUT, "", "result.txt").openWriter()) {
                    out.write(processingEnv.getOptions().get("label") + ":" + rounds);
                }
            } else if (++rounds == 1) {
                try (var in = getClass().getResourceAsStream("/dep/Value.class");
                     var out = filer.createClassFile("dep.Value").openOutputStream()) {
                    in.transferTo(out);
                }
                try (var out = filer.createSourceFile("p.First").openWriter()) {
                    out.write("package p; public class First { public static int f() { return Next.f(); } }");
                }
            } else if (rounds == 2) {
                try (var out = filer.createSourceFile("p.Next").openWriter()) {
                    out.write("package p; public class Next { public static int f() { return dep.Value.answer(); } }");
                }
            }
        } catch (Exception e) { throw new AssertionError(e); }
        return true;
    }
}
"#).unwrap();
    fs::write(w.0.join("Main.java"), "package p; public class Main { public static void main(String[] a) { System.out.println(First.f()); } }").unwrap();
    success(jdk("javac").current_dir(&w.0).args([
        "--release",
        "17",
        "-proc:none",
        "-d",
        "processors",
        "Gen.java",
        "Value.java",
    ]));
    let services = w.0.join("processors/META-INF/services");
    fs::create_dir_all(&services).unwrap();
    fs::write(
        services.join("javax.annotation.processing.Processor"),
        "Gen\n",
    )
    .unwrap();
    for (dest, mode, mut compiler) in [
        (
            "only",
            "-proc:only",
            Command::new(env!("CARGO_BIN_EXE_ravac")),
        ),
        (
            "full",
            "-proc:full",
            Command::new(env!("CARGO_BIN_EXE_ravac")),
        ),
        ("reference", "-proc:full", jdk("javac")),
    ] {
        let generated = w.0.join(dest).join("generated");
        fs::create_dir_all(&generated).unwrap();
        fs::write(generated.join("Old.java"), "invalid stale source").unwrap();
        let output = success(
            compiler
                .current_dir(&w.0)
                .env("JDK_JAVAC_OPTIONS", "--release 17")
                .args([
                    mode,
                    "--processor-path",
                    "processors",
                    "-Alabel=ran",
                    "-d",
                    dest,
                    "-s",
                ])
                .arg(&generated)
                .arg("Main.java"),
        );
        assert_eq!(
            output.stdout,
            if mode == "-proc:full" {
                &b"int\n"[..]
            } else {
                &[]
            }
        );
        let out = w.0.join(dest);
        assert_eq!(fs::read_to_string(out.join("result.txt")).unwrap(), "ran:3");
        assert!(out.join("dep/Value.class").exists());
        assert!(generated.join("p/Next.java").exists());
        assert_eq!(generated.join("p/Late.java").exists(), mode == "-proc:full");
        assert!(!out.join("p/Late.class").exists());
        for class in ["Main", "First", "Next"] {
            assert_eq!(
                out.join(format!("p/{class}.class")).exists(),
                mode == "-proc:full"
            );
        }
        if mode == "-proc:full" {
            assert_eq!(
                success(
                    jdk("java")
                        .args(["-Xverify:all", "-cp"])
                        .arg(out)
                        .arg("p.Main")
                )
                .stdout,
                b"42\n"
            );
        }
    }
    fs::write(w.0.join("Good.java"), "class Good {}").unwrap();
    for (dest, mut compiler) in [
        ("listener-error", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ("reference-error", jdk("javac")),
    ] {
        let output = compiler
            .current_dir(&w.0)
            .args([
                "-proc:full",
                "-XDrawDiagnostics",
                "--processor-path",
                "processors",
                "-Alabel=ran",
                "-Afail",
                "-d",
                dest,
                "Good.java",
                "Main.java",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            output.stderr,
            b"- compiler.err.proc.messager: listener failed\n1 error\n"
        );
        assert!(w.0.join(dest).join("Good.class").exists());
        assert!(!w.0.join(dest).join("p/First.class").exists());
    }
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args([
                "-proc:none",
                "-processor",
                "Missing",
                "--release",
                "17",
                "-d",
                "direct",
                "-cp",
                "full",
                "Main.java",
                "full/generated/p/First.java",
                "full/generated/p/Next.java",
            ]),
    );
    for class in ["Main", "First", "Next"] {
        let path = format!("p/{class}.class");
        assert_eq!(
            fs::read(w.0.join("direct").join(&path)).unwrap(),
            fs::read(w.0.join("full").join(path)).unwrap()
        );
    }
}

#[test]
fn annotation_processing_preserves_deprecation_across_rounds() {
    let w = Workspace::new("processing-deprecation");
    fs::write(
        w.0.join("Generate.java"),
        r#"
import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.TypeElement;
@SupportedAnnotationTypes("*")
@SupportedOptions("deprecated")
public class Generate extends AbstractProcessor {
    boolean generated;
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        if (!generated) {
            generated = true;
            try (var out = processingEnv.getFiler().createSourceFile("Base").openWriter()) {
                if (processingEnv.getOptions().containsKey("deprecated")) out.write("@Deprecated ");
                out.write("class Base {}");
            } catch (java.io.IOException e) { throw new RuntimeException(e); }
        }
        return false;
    }
}
"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-proc:none", "-d", "proc", "Generate.java"]),
    );
    fs::write(
        w.0.join("Use.java"),
        r#"/*🦀*/ class Use extends \u0042ase {
        java.util.Map<Base,Base> value;
        @SuppressWarnings("deprecation") Base ignored;
        void body() { Base local; }
    }
    record Pair(Base value) { Pair(Base value) { this.value = value; } }"#,
    )
    .unwrap();
    for folder in ["javac", "ravac"] {
        fs::create_dir(w.0.join(folder)).unwrap();
        fs::write(w.0.join(folder).join("keep"), b"untouched").unwrap();
    }
    for deprecated in [true, false, false] {
        let compile = |mut cmd: Command, dir: &str| {
            cmd.current_dir(&w.0).args([
                "--release",
                "21",
                "-processorpath",
                "proc",
                "-processor",
                "Generate",
                "-d",
                dir,
                "-cp",
                dir,
                "-XDrawDiagnostics",
                "-Xlint:deprecation",
            ]);
            if deprecated {
                cmd.arg("-Adeprecated");
            }
            let result = cmd.arg("Use.java").output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stderr).unwrap()
        };
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
            compile(jdk("javac"), "javac")
        );
        assert_eq!(fs::read(w.0.join("ravac/keep")).unwrap(), b"untouched");
        assert_eq!(
            fs::read(w.0.join("ravac/Base.java")).unwrap(),
            fs::read(w.0.join("javac/Base.java")).unwrap()
        );
    }
}

#[test]
fn processors_observe_compiler_source_and_preview_options() {
    let w = Workspace::new("processor-source-version");
    fs::write(
        w.0.join("Levels.java"),
        r#"import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.TypeElement;
@SupportedAnnotationTypes("*")
public class Levels extends AbstractProcessor {
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        if (!round.processingOver())
            System.out.println(processingEnv.getSourceVersion() + " " + processingEnv.isPreviewEnabled());
        return true;
    }
}"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-proc:none", "Levels.java"]),
    );
    let compile = |mut compiler: Command, flags: &[&str]| {
        success(
            compiler
                .current_dir(&w.0)
                .args(["-processor", "Levels", "-proc:only", "-XDrawDiagnostics"])
                .args(flags)
                .arg("Levels.java"),
        )
    };
    let default = compile(jdk("javac"), &[]);
    let latest = std::str::from_utf8(&default.stdout)
        .unwrap()
        .trim()
        .strip_prefix("RELEASE_")
        .unwrap()
        .strip_suffix(" false")
        .unwrap();
    let mut cases = vec![vec!["--source=17", "--target=21"], vec!["--release", "17"]];
    if latest.parse::<u8>().unwrap() <= 25 {
        cases.extend([
            vec![],
            vec!["--target", latest],
            vec!["-source", latest, "--enable-preview"],
        ]);
    }
    for flags in cases {
        let expected = compile(jdk("javac"), &flags);
        let actual = compile(Command::new(env!("CARGO_BIN_EXE_ravac")), &flags);
        assert_eq!(actual.stdout, expected.stdout, "{flags:?}");
        assert_eq!(actual.stderr, expected.stderr, "{flags:?}");
    }
}

#[test]
fn processor_failures_stop_compilation_and_preserve_exit_codes() {
    let w = Workspace::new("processor-errors");
    fs::write(
        w.0.join("Check.java"),
        r#"
import java.util.Set;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.*;
@SupportedAnnotationTypes("*")
@SupportedOptions("crash")
public class Check extends AbstractProcessor {
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        if (!round.processingOver()) {
            if (processingEnv.getSourceVersion() != SourceVersion.RELEASE_21)
                throw new AssertionError(processingEnv.getSourceVersion());
            if (processingEnv.getOptions().containsKey("crash"))
                throw new IllegalStateException("processor crashed");
            processingEnv.getMessager().printError("processor rejected source");
        }
        return true;
    }
}
"#,
    )
    .unwrap();
    fs::write(w.0.join("App.java"), "class App {}").unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-proc:none", "-d", "processors", "Check.java"]),
    );
    for (options, code, diagnostic) in [
        (&[][..], 1, "processor rejected source"),
        (&["-Acrash"][..], 3, "processor crashed"),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args([
                "--release",
                "21",
                "-processor",
                "Check",
                "--processor-path=processors",
                "-d",
                "out",
            ])
            .args(options)
            .arg("App.java")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(code), "{stderr}");
        assert!(stderr.contains(diagnostic), "{stderr}");
        assert!(!w.0.join("out/App.class").exists());
    }
    fs::write(w.0.join("App.java"), "class App { int f(){ Missing x; } }").unwrap();
    for flags in [
        vec![],
        vec!["-proc:only", "-XDshould-stop.ifError=ATTR"],
        vec!["-XDshould-stop.ifError=ATTR"],
        vec!["-XDshould-stop.ifError=FLOW", "-Xmaxerrs", "1"],
        vec!["-XDshould-stop.ifError=GENERATE"],
    ] {
        if flags.contains(&"-XDshould-stop.ifError=GENERATE") {
            fs::write(w.0.join("App.java"), "class App {}").unwrap();
        }
        let compile = |mut cmd: Command| {
            cmd.current_dir(&w.0)
                .args([
                    "--release",
                    "21",
                    "-processor",
                    "Check",
                    "--processor-path=processors",
                    "-XDrawDiagnostics",
                    "-d",
                    "out",
                ])
                .args(&flags)
                .arg("App.java")
                .output()
                .unwrap()
        };
        let expected = compile(jdk("javac"));
        let actual = compile(Command::new(env!("CARGO_BIN_EXE_ravac")));
        assert_eq!(actual.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&actual.stderr),
            String::from_utf8_lossy(&expected.stderr),
            "{flags:?}"
        );
        assert!(!w.0.join("out/App.class").exists());
    }
    fs::write(w.0.join("App.java"), "class App {}").unwrap();
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(["-proc:full", "-Werror", "-d", "out", "App.java"]),
    );
    assert!(w.0.join("out/App.class").exists());
}

#[test]
fn unpaired_surrogates_in_string_literals_match_javac() {
    let output = compare_program(
        "unpaired-surrogate-strings",
        r#"package demo;
        public class Main {
            static final String C = "a\ud800b";
            static final String PAIR = "\ud83d" + "\ude00";
            @interface Tag { String value(); }
            @Tag("\udbff!") static class Tagged {}
            static String block() {
                return """
                    x\udc00y""";
            }
            static String units(String s) {
                StringBuilder b = new StringBuilder();
                for (char c : s.toCharArray()) b.append(Integer.toHexString(c)).append(' ');
                return s.length() + " " + s.hashCode() + " " + b;
            }
            public static void main(String[] args) {
                String[] values = {C, PAIR, "\uDBFF", "　\ud800﻿￹", block(),
                    "€\udfff", Tagged.class.getAnnotation(Tag.class) == null ? "" : "x"};
                for (String s : values) System.out.println(units(s));
                switch (C) {
                    case "a\ud800b" -> System.out.println("switch");
                    default -> System.out.println("default");
                }
                System.out.println(PAIR.codePointAt(0) == 0x1F600);
            }
        }"#,
    );
    assert_eq!(
        String::from_utf8(output).unwrap().lines().last(),
        Some("true")
    );
}

#[test]
fn unicode_identifiers_link_across_compilers() {
    let w = Workspace::new("unicode-identifier-linkage");
    fs::write(
        w.0.join("Library.java"),
        r#"
        pub\u0000lic class Libr\u200dary {
            // An isolated surrogate in a comment: \udfff
            public static int €x = 3;
            public static int Ⅹá = 5;
            public static int aa\ud834\udd7b = 7;
            public static char surro\ufeffgate() { return '\ud801'; }
            public static String text() { return "a\u200db"; }
        }
    "#,
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"
        class Main {
            public static void main(String[] args) {
                System.out.println(Library.€\u0000x + Library.Ⅹá + Library.aa\ud834\udd7b);
                System.out.println((int)Library.surrogate());
                System.out.println(Library.text().length());
            }
        }
    "#,
    )
    .unwrap();
    for native_library in [true, false] {
        let compiler = |native| {
            if native {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            } else {
                jdk("javac")
            }
        };
        let out = if native_library {
            "native-lib"
        } else {
            "jdk-lib"
        };
        success(compiler(native_library).current_dir(&w.0).args([
            "-encoding",
            "UTF-8",
            "-d",
            out,
            "Library.java",
        ]));
        success(compiler(!native_library).current_dir(&w.0).args([
            "-encoding",
            "UTF-8",
            "-cp",
            out,
            "-d",
            out,
            "Main.java",
        ]));
        assert_eq!(
            success(
                jdk("java")
                    .current_dir(&w.0)
                    .args(["-Xverify:all", "-cp", out, "Main"])
            )
            .stdout,
            b"15\n55297\n3\n"
        );
    }
}

#[test]
fn unicode_identifier_errors_use_original_offsets() {
    let w = Workspace::new("unicode-identifier-diagnostics");
    fs::write(
        w.0.join("C.java"),
        r#"class C {
        int \ud801\ud801ab\u200dcd;
        int ab\ud834\udd00;
        int \ud834\udd7b;
    }"#,
    )
    .unwrap();
    let diagnostics = |mut cmd: Command| {
        let out = cmd
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "C.java"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(!w.0.join("C.class").exists());
        out.stderr
    };
    assert_eq!(
        diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
        diagnostics(jdk("javac"))
    );
}

#[test]
fn escaped_literals_report_lexical_errors_once() {
    let w = Workspace::new("literal-recovery");
    fs::create_dir(w.0.join("src")).unwrap();
    fs::write(w.0.join("src/Dep.java"), "class Dep {}").unwrap();
    fs::write(
        w.0.join("C.java"),
        r#"class C {
        Dep d;
        char quote = '\u0027';
        char bad = '\q';
        String multi = """
            \!
            """;
    }"#,
    )
    .unwrap();
    let diagnostics = |mut compiler: Command| {
        let output = compiler
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "--source-path", "src", "C.java"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(!w.0.join("C.class").exists());
        output.stderr
    };
    assert_eq!(
        diagnostics(Command::new(env!("CARGO_BIN_EXE_ravac"))),
        diagnostics(jdk("javac"))
    );
}

#[test]
fn unresolved_types_match_javac_with_error_limit() {
    let w = Workspace::new("missing-types");
    fs::write(w.0.join("C.java"), "class C<T> {\n java.util.Absent map;\n Object field = new Missing();\n Ret m(Arg a) throws Problem { return null; }\n nowhere.near.Type x;\n}").unwrap();
    fs::write(w.0.join("D.java"), "class D extends Unknown {}").unwrap();
    for limit in ["1", "3", "0", "-1", "invalid"] {
        let output = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-Xmaxerrs", limit, "C.java", "D.java"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1));
            assert!(!w.0.join("C.class").exists());
            out.stderr
        };
        assert_eq!(
            String::from_utf8(output(Command::new(env!("CARGO_BIN_EXE_ravac")))).unwrap(),
            String::from_utf8(output(jdk("javac"))).unwrap(),
            "{limit}"
        );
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
fn signature_polymorphic_calls_use_call_site_descriptors() {
    let w = Workspace::new("polymorphic-invocation");
    fs::write(
        w.0.join("Main.java"),
        r#"import java.lang.invoke.*;
class Main {
    static long value;
    static long combine(long a, int b) { return a + b; }
    static void store(long x) { value = x; }
    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodHandle add = lookup.findStatic(Main.class, "combine",
            MethodType.methodType(long.class, long.class, int.class));
        MethodHandle save = lookup.findStatic(Main.class, "store",
            MethodType.methodType(void.class, long.class));
        long r = (long) add.invokeExact(40L, args.length == 0 ? 2 : 3);
        save.invokeExact(r);
        System.out.println(value);
        VarHandle field = lookup.findStaticVarHandle(Main.class, "value", long.class);
        System.out.println((boolean) field.compareAndSet(42L, 7L));
        field.compareAndSet(7L, 9L);
        System.out.println((long) field.get());
        MethodHandle identity = MethodHandles.identity(String.class);
        System.out.println((String) identity.invokeExact("done"));
        System.out.println((Object) identity.invoke((String)null));
    }
}
"#,
    )
    .unwrap();
    for (out, mut compiler) in [
        ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ("javac", jdk("javac")),
    ] {
        fs::create_dir(w.0.join(out)).unwrap();
        success(compiler.current_dir(&w.0).args([
            "-Xlint:cast",
            "-Werror",
            "-d",
            out,
            "Main.java",
        ]));
        let result =
            success(
                jdk("java")
                    .current_dir(&w.0)
                    .args(["-Xverify:all", "-cp", out, "Main"]),
            );
        assert_eq!(result.stdout, b"42\ntrue\n9\ndone\nnull\n");
    }
}

#[test]
fn cast_and_override_warnings_match_javac() {
    let w = Workspace::new("lint-cast-overrides");
    fs::write(
        w.0.join("C.java"),
        r#"import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
interface I<T> { void call(T[] a); }
class Parent { public int hashCode() { return 1; } }
class C extends Parent implements I<String> {
    public boolean equals(Object o) { return o == this; }
    public void call(String... a) {}
    static final String KEY = "cast";
    @SuppressWarnings(KEY) static final String S = (String) "a";
    static final int N = (int) ((int) 1 + 2);
    java.util.List<?> same(java.util.List<?> a) { return (java.util.List<?>)a; }
    void m(String s) { String a = (String)s, b = (@A String)s; }
    class Local { public boolean equals(Object o) { return false; } }
}
"#,
    )
    .unwrap();
    for flags in [
        "-Xlint:cast",
        "-Xlint:overrides",
        "-Xlint:cast,overrides",
        "-Xlint:-cast,-overrides",
    ] {
        let output = |mut cmd: Command| {
            let result = cmd
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", flags, "-Werror", "C.java"])
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        assert_eq!(
            output(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            output(jdk("javac")),
            "{flags}"
        );
    }
}

#[test]
fn lint_groups_order_and_suppress_flow_diagnostics_like_javac() {
    let w = Workspace::new("lint-flow");
    fs::write(
        w.0.join("Main.java"),
        r#"class Main {
    static final int ZERO = 0;
    static int f(int n) {
        if (n == 0);
        if (n == 0); else {}
        if (n == 0) {}
        switch (n) {
            case 0:
            case 1: n++;
            case 2: break;
        }
        try { return n; } finally { return 4; }
    }
    static int q(int n) { return n / (ZERO + 0); }
    static void r(long n) { n %= 0; }
    static double d(double n) { return n / 0; }
    @SuppressWarnings({"empty", "divzero"}) static int quiet(int n) {
        if (n == 0);
        return n / 0;
    }
    public static void main(String[] args) { System.out.println(f(1)); }
}
"#,
    )
    .unwrap();
    for flags in [
        &["-Xlint"][..],
        &["-Xlint:all,-divzero"],
        &["-Xlint:-divzero,divzero"],
        &["-Xlint:divzero,-divzero"],
        &["-nowarn", "-Xlint"],
        &["-Xlint", "-Werror"],
        &["-Xlint:fallthrough,finally", "-Werror"],
    ] {
        let compile = |mut cmd: Command| {
            let result = cmd
                .current_dir(&w.0)
                .args(flags)
                .args(["-XDrawDiagnostics", "Main.java"])
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            compile(jdk("javac")),
            "{flags:?}"
        );
    }
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .current_dir(&w.0)
            .args(["-Xlint", "Main.java"]),
    );
    assert_eq!(
        success(
            jdk("java")
                .current_dir(&w.0)
                .args(["-Xverify:all", "-cp", ".", "Main"])
        )
        .stdout,
        b"4\n"
    );
}

#[test]
fn unresolved_qualifiers_match_javac() {
    let w = Workspace::new("missing-qualifiers");
    fs::write(
        w.0.join("Bad.java"),
        r#"interface Bad<T> {
    default void test(Bad<String> other) {
        missing.call().again();
        missing.call(arg, otherMissing.call());
        try (java.lang.Object) {} try (java.lang) {} try (absent.pkg.Item.field) {}
        try (other.resource) {} try (Bad.resource) {}
        this.noValue.toString();
        int n = missing.field;
        if (noCondition) {}
    }
}
"#,
    )
    .unwrap();
    for max in ["1", "5", "100"] {
        let compile = |mut c: Command| {
            let r = c
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-Xmaxerrs", max, "Bad.java"])
                .output()
                .unwrap();
            (r.status.code(), String::from_utf8(r.stderr).unwrap())
        };
        let expected = compile(jdk("javac"));
        assert_eq!(expected.0, Some(1));
        assert_eq!(compile(Command::new(env!("CARGO_BIN_EXE_ravac"))), expected);
    }
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
class Main implements AutoCloseable {
    static final Main instance = new Main();
    public void close() { System.out.println("closed"); }
    public static void main(String[] args) {
        Main java = instance;
        try (java) { System.out.println(java.hash()); }
        try (demo.Main.instance) { System.out.println(Main.instance.hash()); }
    }
    int hash() { return 7; }
}
"#,
    )
    .unwrap();
    let build = |mut c: Command, dir: &str| {
        let out = w.0.join(dir);
        fs::create_dir(&out).unwrap();
        success(c.current_dir(&w.0).args(["-d", dir, "Main.java"]));
        execute(&out).stdout
    };
    let expected = build(jdk("javac"), "javac");
    assert_eq!(expected, b"7\nclosed\n7\nclosed\n");
    assert_eq!(
        build(Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
        expected
    );
}

#[test]
fn resource_lint_matches_javac() {
    let w = Workspace::new("lint-try");
    fs::write(
        w.0.join("Cases.java"),
        r#"interface Generic<E extends Exception> extends AutoCloseable { void close() throws E; }
interface Broad extends Generic<Exception> {}
interface Narrow extends Generic<java.io.IOException> {}
class Cases implements AutoCloseable {
    public void close() {}
    void close(int n) {}
    void test(Broad broad, Narrow narrow) throws Exception {
        try (broad) { broad.close(); }
        try (Broad a = broad; Narrow b = narrow; Cases c = this; Cases d = this) {
            try (@SuppressWarnings("try") Cases unused = this) {}
            Runnable r = () -> c.close();
            class Local { void use() { d.close(1); } }
            Runnable s = d::close;
        }
    }
    @SuppressWarnings("try") void quiet() {
        try (Cases a = this; Cases b = this) { a.close(); }
    }
}
"#,
    )
    .unwrap();
    for flags in [
        &["-Xlint:try"][..],
        &["-Xlint:try", "-Werror"],
        &["-Xlint:all,-try"],
    ] {
        let compile = |mut cmd: Command| {
            let result = cmd
                .current_dir(&w.0)
                .args(flags)
                .args(["--release", "21", "-XDrawDiagnostics", "Cases.java"])
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            compile(jdk("javac")),
            "{flags:?}"
        );
    }
}

#[test]
fn lint_path_keeps_usable_archives_and_reports_search_paths_in_option_order() {
    let w = Workspace::new("lint-path");
    fs::write(w.0.join("D.java"), "package lib; public class D {}").unwrap();
    fs::create_dir(w.0.join("libout")).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "libout", "D.java"]),
    );
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "valid.data", "-C", "libout", "."]),
    );
    fs::write(w.0.join("C.java"), "class C { lib.D field; }").unwrap();
    fs::write(w.0.join("loose.file"), "text").unwrap();
    let cp = env::join_paths(["absent", "absent", "valid.data", "loose.file"]).unwrap();
    let cp = cp.to_str().unwrap();
    for options in [
        vec!["-Xlint:path", "-cp", cp, "--source-path", "absent"],
        vec!["-Xlint:path", "--source-path", "absent", "-cp", cp],
        vec!["-Xlint:path", "-cp", cp, "-Werror"],
        vec!["-Xlint:all,-path", "-Werror", "-cp", cp],
    ] {
        let compile = |mut cmd: Command| {
            let out = cmd
                .current_dir(&w.0)
                .args(&options)
                .args(["-XDrawDiagnostics", "C.java"])
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stderr).unwrap())
        };
        let reference = compile(jdk("javac"));
        assert_eq!(
            reference.0,
            Some(i32::from(
                options.contains(&"-Werror") && options.contains(&"-Xlint:path")
            ))
        );
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            reference,
            "{options:?}"
        );
    }
}

#[test]
fn preview_classes_match_javac_and_require_the_preview_vm() {
    let w = Workspace::new("preview-classes");
    fs::write(
        w.0.join("Main.java"),
        r#"import java.util.function.IntUnaryOperator;
enum Value { FIRST }
int seed = 40;
void main(String[] args) {
    IntUnaryOperator op = (var _) -> seed + 2;
    System.out.println(Value.FIRST + ":" + op.applyAsInt(0));
}
"#,
    )
    .unwrap();
    fs::write(w.0.join("Plain.java"), "class Plain {}").unwrap();
    let jdk21 = success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 21");
    // The source uses the preview features of Java 21, which only javac 21 accepts.
    if !jdk21 {
        return;
    }
    for (out, mut compiler) in [
        ("ours", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ("reference", jdk("javac")),
    ] {
        let dest = w.0.join(out);
        fs::create_dir(&dest).unwrap();
        let compiled = success(compiler.current_dir(&w.0).args([
            "--release",
            "21",
            "--enable-preview",
            "-XDrawDiagnostics",
            "-g:none",
            "-d",
            out,
            "Main.java",
            "Plain.java",
        ]));
        assert_eq!(compiled.stderr,b"- compiler.note.preview.filename: Main.java, DEFAULT\n- compiler.note.preview.recompile\n");
        for (file, minor) in [
            ("Main.class", 65535u16),
            ("Main$Value.class", 65535),
            ("Plain.class", 0),
        ] {
            let bytes = fs::read(dest.join(file)).unwrap();
            assert_eq!(u16::from_be_bytes([bytes[4], bytes[5]]), minor);
            assert_eq!(u16::from_be_bytes([bytes[6], bytes[7]]), 65);
        }
        assert!(
            !jdk("java")
                .current_dir(&dest)
                .args(["-cp", ".", "Main"])
                .output()
                .unwrap()
                .status
                .success()
        );
        if jdk21 {
            assert_eq!(
                success(jdk("java").current_dir(&dest).args([
                    "--enable-preview",
                    "-Xverify:all",
                    "-cp",
                    ".",
                    "Main"
                ]))
                .stdout,
                b"FIRST:42\n"
            );
        }
    }
}

#[test]
fn preview_options_diagnostics_and_classpath_match_javac_21() {
    let w = Workspace::new("preview-diagnostics");
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 21")
    {
        return;
    }
    fs::write(w.0.join("P.java"), "void main() {} int x;").unwrap();
    fs::write(w.0.join("Q.java"), "private void main() {}").unwrap();
    fs::write(w.0.join("Ctor.java"), "void main() {} Ctor() {}").unwrap();
    fs::write(
        w.0.join("Hidden.java"),
        "void main() { System.out.println(Hidden.class); }",
    )
    .unwrap();
    fs::write(w.0.join("Use.java"), "class Use { pkg.Dep value; }").unwrap();
    fs::write(
        w.0.join("Dep.java"),
        "package pkg; public class Dep { void run(){ int _=1; } }",
    )
    .unwrap();
    fs::create_dir(w.0.join("lib")).unwrap();
    success(jdk("javac").current_dir(&w.0).args([
        "--enable-preview",
        "--release",
        "21",
        "-d",
        "lib",
        "Dep.java",
    ]));
    success(
        jdk("jar")
            .current_dir(&w.0)
            .args(["cf", "dep.jar", "-C", "lib", "."]),
    );
    for opts in [
        &["P.java"][..],
        &["--enable-preview", "--release", "21", "Ctor.java"],
        &["--enable-preview", "--release", "21", "Hidden.java"],
        &["--enable-preview", "P.java"],
        &["--enable-preview", "-target", "21", "P.java"],
        &["--enable-preview", "--release", "17", "P.java"],
        &["--enable-preview", "-source", "21", "-Werror", "P.java"],
        &[
            "--enable-preview",
            "-source",
            "21",
            "-Xlint:preview",
            "Q.java",
        ],
        &[
            "--enable-preview",
            "-source",
            "21",
            "-Xlint:preview",
            "-Werror",
            "Q.java",
        ],
        &[
            "--enable-preview",
            "-source",
            "21",
            "-Xlint:preview",
            "-Xmaxwarns",
            "1",
            "P.java",
            "Q.java",
        ],
        &["-cp", "lib", "-sourcepath", "", "Use.java"],
        &["-cp", "dep.jar", "-sourcepath", "", "Use.java"],
        &[
            "--enable-preview",
            "--release",
            "21",
            "-cp",
            "lib",
            "Use.java",
        ],
        &[
            "--enable-preview",
            "--release",
            "21",
            "-Xlint:preview",
            "-Werror",
            "-cp",
            "dep.jar",
            "Use.java",
        ],
    ] {
        let check = |mut compiler: Command| {
            let result = compiler
                .current_dir(&w.0)
                .arg("-XDrawDiagnostics")
                .args(opts)
                .output()
                .unwrap();
            (
                result.status.code(),
                String::from_utf8(result.stderr).unwrap(),
            )
        };
        assert_eq!(
            check(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            check(jdk("javac")),
            "{opts:?}"
        );
    }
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
fn invalid_invocations_report_each_call_and_publish_no_classes() {
    let workspace = Workspace::new("invalid-invocations");
    let source = workspace.0.join("Calls.java");
    fs::write(
        &source,
        r#"import java.util.function.Supplier;
class Calls {
    Calls(String s) {}
    void accept(Supplier<String> s) {}
    void count(int i) {}
    void count(double d, int j) {}
    int value(String s) { return 1; }
    void test(Calls receiver) {
        count();
        receiver.count(true);
        new Calls(1) {};
        accept((x) -> "");
        accept(this::testVoid);
        value(true ? 1 : 2);
        receiver.missing(2L);
        Hidden<String> h = new Hidden<>("arg");
        java.util.function.Function<String, Hidden<String>> f = Hidden::new;
        testVoid();
    }
    void testVoid() {}
}
class Hidden<T> { private <X> Hidden(X x) {} }"#,
    )
    .unwrap();
    let mut results = Vec::new();
    for (mut compiler, name) in [
        (jdk("javac"), "javac"),
        (Command::new(env!("CARGO_BIN_EXE_ravac")), "ravac"),
    ] {
        let out = workspace.0.join(name);
        fs::create_dir(&out).unwrap();
        let run = compiler
            .current_dir(&workspace.0)
            .args(["--release", "21", "-XDrawDiagnostics", "-d"])
            .arg(&out)
            .arg(&source)
            .output()
            .unwrap();
        assert_eq!(run.status.code(), Some(1));
        assert!(fs::read_dir(out).unwrap().next().is_none());
        results.push(String::from_utf8(run.stderr).unwrap());
    }
    assert!(results[0].ends_with("9 errors\n"));
    assert_eq!(results[0], results[1]);
}

#[test]
fn protected_constructor_calls_and_references_respect_package_access() {
    let w = Workspace::new("protected-constructors");
    fs::write(
        w.0.join("Base.java"),
        r#"package lib;
public class Base {
    public final int choice;
    protected Base() { choice = 1; }
    public Base(Object arg) { choice = 2; }
    protected Base(String arg) { choice = 3; }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"package demo;
import java.util.function.Function;
import lib.Base;
class Main extends Base {
    Main() { super("arg"); }
    public static void main(String[] args) {
        Function<String,Base> make = Base::new;
        System.out.println(new Main().choice + ":" + new Base("arg").choice
            + ":" + make.apply("arg").choice + ":" + new Base() {}.choice);
    }
}"#,
    )
    .unwrap();
    fs::write(
        w.0.join("Bad.java"),
        r#"package demo;
import java.util.function.Supplier;
import lib.Base;
class Bad extends Base {
    void take(Supplier<Base> f) {}
    void test() {
        Base x = new Base();
        Supplier<Base> y = Base::new;
        take(Base::new);
    }
}"#,
    )
    .unwrap();
    let lib = w.0.join("lib-classes");
    fs::create_dir(&lib).unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .arg("-d")
            .arg(&lib)
            .arg("Base.java"),
    );
    for binary in [false, true] {
        let mut diagnostics = Vec::new();
        for (label, mut compiler) in [
            ("javac", jdk("javac")),
            ("ravac", Command::new(env!("CARGO_BIN_EXE_ravac"))),
        ] {
            let out = w.0.join(format!("{label}-{binary}"));
            fs::create_dir(&out).unwrap();
            compiler
                .current_dir(&w.0)
                .args(["-XDrawDiagnostics", "-d"])
                .arg(&out);
            if binary {
                compiler.arg("-classpath").arg(&lib);
            } else {
                compiler.arg("Base.java");
            }
            compiler.arg("Main.java");
            success(&mut compiler);
            let cp = env::join_paths([&out, &lib]).unwrap();
            let run = success(
                jdk("java")
                    .args(["-Xverify:all", "-cp"])
                    .arg(cp)
                    .arg("demo.Main"),
            );
            assert_eq!(run.stdout, b"3:2:2:1\n");
            let bad = compiler.arg("Bad.java").output().unwrap();
            assert_eq!(bad.status.code(), Some(1));
            assert!(!out.join("demo/Bad.class").exists());
            diagnostics.push(String::from_utf8(bad.stderr).unwrap());
        }
        assert!(diagnostics[0].ends_with("3 errors\n"));
        assert_eq!(diagnostics[0], diagnostics[1]);
    }
}

#[test]
fn this_can_be_a_try_resource() {
    let source = r#"package demo;
        public class Main implements AutoCloseable {
            class In implements AutoCloseable {
                public void close() { System.out.println("in"); }
                void f() throws Exception { try (Main.this; this) { System.out.println("body"); } }
            }
            public void close() { System.out.println("outer"); }
            void g() { try (this) { System.out.println("g"); } }
            public static void main(String[] args) throws Exception {
                Main m = new Main();
                m.g();
                m.new In().f();
            }
        }"#;
    assert_eq!(
        compare_program("this-resource", source),
        b"g\nouter\nbody\nin\nouter\n"
    );
}
