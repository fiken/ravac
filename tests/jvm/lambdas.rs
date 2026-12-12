//! Lambdas and method references.
use crate::common::{Workspace, compare_program, jdk};
use std::{fs, process::Command};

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
fn pruned_lambdas_leave_no_deduplication_candidates() {
    let w = Workspace::new("pruned-lambda");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo; class Main {
        public static void main(String[] args) {
            if (false) { Runnable r = () -> System.out.print(1); }
            Runnable s = () -> System.out.print(1);
            s.run();
            if (false) { Runnable r = () -> {}; }
            java.util.function.Consumer<String> c = x -> {};
            Runnable t = () -> {};
            t.run();
        }
    }"#,
    )
    .unwrap();
    for mut cmd in [jdk("javac"), crate::common::ravac()] {
        crate::common::success(cmd.args(["-g:none", "-d"]).arg(&w.0).arg(&file));
        assert_eq!(crate::common::execute(&w.0).stdout, b"1");
    }
}

#[test]
fn lambda_renumbering_preserves_literals_and_unrelated_members() {
    compare_program(
        "lambda-names",
        r#"package demo;
        class Helper {
            static void lambda$new$0() { System.out.print("ok"); }
        }
        class Main {
            static Runnable a = () -> {};
            Runnable b = () -> {};
            public static void main(String[] args) {
                System.out.print("lambda$new$0");
                Helper.lambda$new$0();
                Runnable r = Helper::lambda$new$0;
                r.run();
                a.run();
                new Main().b.run();
            }
        }"#,
    );
}

#[test]
fn deep_functional_interface_inherits_its_method() {
    let mut source = String::from("package demo; interface I0 { int value(); }\n");
    for i in 1..70 {
        source.push_str(&format!("interface I{i} extends I{} {{}}\n", i - 1));
    }
    source.push_str(
        "class Main { public static void main(String[] args) {
        I69 f = () -> 1;
        System.out.print(f.value());
    }}",
    );
    assert_eq!(compare_program("deep-functional", &source), b"1");
}
