//! Generic types and type inference.
use crate::common::{Workspace, compare_program, execute, jdk, success};
use std::{env, fs, process::Command};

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
fn explicit_lambda_parameter_types_bound_enclosing_inference_from_above() {
    compare_program(
        "explicit-lambda-supertype-parameters",
        r#"package demo;
        import java.util.*;
        import java.util.function.*;
        import java.util.stream.*;
        class Main {
            static <T> T id(T t) { return t; }
            static <T> Predicate<T> not(Predicate<? super T> p) { return x -> !p.test(x); }
            static <A, B, R> Function<A, R> curry(BiFunction<? super A, ? super B, ? extends R> f, B b) { return a -> f.apply(a, b); }
            static <T, R> List<R> mapAll(List<T> l, Function<? super T, ? extends R> f) { return l.stream().<R>map(f).collect(Collectors.toList()); }
            static <T, R> Function<T, R> fn(Function<? super T, ? extends R> f) { return f::apply; }
            static <T, R> Function<T, R> exact(Function<T, R> f) { return f; }
            static <T> Comparator<T> cmp(Comparator<? super T> c) { return c::compare; }
            static <T, R> R ap(Function<? super T, ? extends R> f, T t) { return f.apply(t); }
            static Stream<String> s() { return Stream.of("bb", "a", "ccc"); }
            static List<String> L = List.of("bb", "a", "ccc");
            static void p(Object o) { System.out.println(o instanceof Map<?, ?> m ? new TreeMap<>(m) : o); }
            interface Shape {} record Sq(int n) implements Shape {} record Ci(int n) implements Shape {}
            static Map<String, Integer> lengths() {
                return s().collect(Collectors.toMap(x -> x, (CharSequence x) -> x.length()));
            }
            static <X extends CharSequence> void bounded(Stream<X> t) {
                var m = t.collect(Collectors.toMap(x -> x, (CharSequence x) -> x.length()));
                Map<X, Integer> q = m;
                p(q.values().stream().sorted().collect(Collectors.toList()));
            }
            static void collectors() {
                p(lengths());
                var a = s().collect(Collectors.toMap(x -> x.toString(), (Object x) -> x));
                Map<String, Object> a1 = a; p(a1);
                var b = s().collect(Collectors.toMap(x -> x, (Object x) -> 1, Integer::sum));
                Map<String, Integer> b1 = b; p(b1);
                Stream<List<String>> t = Stream.of(L, List.of("z"));
                var c = t.collect(Collectors.toMap(x -> x.get(0), (List<? extends CharSequence> x) -> x.size()));
                Map<String, Integer> c1 = c; p(c1);
                var d = Stream.of(1, 2).collect(Collectors.toMap(x -> x, (Number x) -> x.intValue() + 1));
                Map<Integer, Integer> d1 = d; p(d1);
                var e = s().collect(id(id(Collectors.toMap(x -> x.trim(), (CharSequence x) -> x.length()))));
                Map<String, Integer> e1 = e; p(e1);
                Map<String, Integer> f = s().collect(Collectors.toMap(String::trim, (CharSequence x) -> x.length()));
                p(f);
                var g = s().collect(Collectors.toMap((Object x) -> x.hashCode(), x -> x.trim(), (x, y) -> x + y));
                Map<Integer, String> g1 = g; p(g1);
                var h = s().collect(Collectors.toMap((CharSequence x) -> x.length(), (Object x) -> x, (Object x, Object y) -> x, TreeMap::new));
                TreeMap<Integer, Object> h1 = h; p(h1);
                var i = switch (L.size()) {
                    case 3 -> s().collect(Collectors.toMap(x -> x, (CharSequence x) -> x.length()));
                    default -> new HashMap<String, Integer>();
                };
                p(i);
                Object j = (Map<String, Integer>) s().collect(Collectors.toMap(x -> x, (Object x) -> 1));
                p(j);
                var k = s().collect(Collectors.toMap(x -> x, (CharSequence x) -> { if (x.length() > 1) return x.length(); return 0L; }));
                p(k);
                var l = Stream.of(new Sq(1), new Ci(2)).collect(Collectors.toMap((Shape x) -> x.getClass().getSimpleName(), (Record x) -> x.toString()));
                p(l);
                var m = s().collect(Collectors.groupingBy((CharSequence x) -> x.length(), id(Collectors.toMap(x -> x, id(fn((Object x) -> x.hashCode()))))));
                Map<Integer, Map<String, Integer>> m1 = m; p(m1.get(1));
                var n = s().collect(Collectors.toMap(x -> x, (final CharSequence x) -> x.length(), (Integer x, Integer y) -> x + y));
                p(n);
                bounded(s());
                Stream<? extends String> w = s();
                p(w.collect(Collectors.toMap(x -> x.trim(), (CharSequence x) -> x.length())));
            }
            static void wildcardTargets() {
                p(s().filter(not((Object x) -> x.hashCode() == 97)).collect(Collectors.toList()));
                var f = s().filter(not((CharSequence x) -> x.length() == 1));
                p(f.map(x -> x.trim()).collect(Collectors.toList()));
                p(s().sorted(cmp((Object x, Object y) -> x.hashCode() - y.hashCode())).collect(Collectors.toList()));
                p(Collections.max(L, cmp((CharSequence x, CharSequence y) -> x.length() - y.length())));
                p(s().sorted(Comparator.comparing((CharSequence x) -> x.length())).collect(Collectors.toList()));
                p(s().map(curry((Object x, CharSequence y) -> x + ":" + y.length(), "xx")).collect(Collectors.toList()));
                Function<String, Object> g = id(curry((CharSequence x, Number y) -> x.length() + y.intValue(), 1));
                p(g.apply("a"));
                List<Integer> i = mapAll(L, exact((CharSequence x) -> x.length()));
                p(i);
                var r = mapAll(L, fn((Object x) -> x.toString() + "!"));
                List<String> r1 = r; p(r1);
                var v = ap(id(fn((CharSequence x) -> x.subSequence(0, 1))), "abc");
                CharSequence v1 = v; p(v1);
                p(ap(fn(fn((CharSequence x) -> x.length())), "abc"));
            }
            public static void main(String[] args) {
                collectors();
                wildcardTargets();
            }
        }"#,
    );
}
