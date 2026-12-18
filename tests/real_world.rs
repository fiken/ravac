mod common;

use common::compare_program;

// Reduced from fiken-scenari-os, LangfuseBasicAuthRequestFilterTest.
#[test]
fn stream_of_wildcard_classes_accepts_a_class_literal_in_varargs() {
    compare_program(
        "mapped-wildcard-classes",
        r#"package demo;
import java.util.stream.Stream;

class Main {
    interface Provider { Class<?> value(); }
    interface Check<E> { void contains(E... values); }
    static <T> Check<T> check(Stream<? extends T> stream) { return values -> {}; }

    public static void main(String[] args) {
        Stream<Provider> providers = Stream.empty();
        check(providers.map(Provider::value)).contains(String.class);
    }
}"#,
    );
}

// Reduced from AssertJ's Throwables.addLineNumberToErrorMessages and Join.
#[test]
fn generic_method_reference_maps_captured_stream_elements() {
    compare_program(
        "map-captured-stream-elements",
        r#"package demo;
import java.util.List;
import java.util.stream.*;

class Main {
    static <T> T identity(T value) { return value; }

    static <T> List<T> copy(Stream<? extends T> input) {
        return input.map(Main::identity).collect(Collectors.toList());
    }

    public static void main(String[] args) {
        System.out.println(copy(Stream.of(1)));
    }
}"#,
    );
}

// Reduced from Google Truth's TruthAssertThatTest.
#[test]
fn method_reference_preserves_wildcard_inside_stream_element() {
    compare_program(
        "map-wildcard-return-type",
        r#"package demo;
import java.util.List;
import java.util.stream.Stream;

class Main {
    static Class<?> type(String value) { return value.getClass(); }

    public static void main(String[] args) {
        List<Class<?>> types = Stream.of("a").map(Main::type).toList();
        System.out.println(types);
    }
}"#,
    );
}

// Reduced from fastutil's Object2IntSortedMaps.Singleton.object2IntEntrySet.
#[test]
fn diamond_keeps_key_type_with_nested_comparator_call() {
    compare_program(
        "diamond-nested-comparator",
        r#"package demo;
import java.util.Comparator;
import java.util.Set;

class Main {
    record Box<K>(K key) {}
    static <T> Comparator<? super Box<T>> order(Comparator<? super T> c) { return null; }
    static <T> Set<T> one(T item, Comparator<? super T> c) { return Set.of(item); }

    static <K> void test(K key, Comparator<? super K> c) {
        Set<Box<K>> result = one(new Box<>(key), order(c));
        System.out.println(result);
    }

    public static void main(String[] args) {
        test("a", String::compareTo);
    }
}"#,
    );
}

// Reduced from Vavr's AbstractMapTest.shouldUnzipNil.
#[test]
fn repeated_lambda_parameter_keeps_the_same_recursive_type() {
    compare_program(
        "unzip-recursive-type",
        r#"package demo;
import java.util.function.Function;

class Main<K> {
    record Pair<A, B>(A a, B b) {}
    static <A, B> Pair<A, B> pair(A a, B b) { return new Pair<>(a, b); }
    static <T extends Comparable<T>> Main<T> empty() { return new Main<>(); }
    <A, B> Pair<A, B> unzip(Function<Pair<K, Object>, Pair<? extends A, ? extends B>> f) { return null; }

    public static void main(String[] args) {
        empty().unzip(x -> pair(x, x));
    }
}"#,
    );
}

fn check_surrogate_pair(name: &str, pair: &str) {
    compare_program(
        name,
        &format!(
            r#"package demo;
class Main {{
    public static void main(String[] args) {{
        System.out.println("{pair}".codePointAt(0));
    }}
}}"#
        ),
    );
}

// Apache Commons Lang, StringUtilsTest.testEscapeSurrogatePairs.
#[test]
fn escaped_surrogate_pair_for_supplementary_private_use_character() {
    check_surrogate_pair("supplementary-private-use", r"\uDBFF\uDFFD");
}

// OkHttp, HttpUrlTest.hostnameMappingLastDisallowedCodePoint.
#[test]
fn escaped_surrogate_pair_for_last_unicode_code_point() {
    check_surrogate_pair("last-unicode-code-point", r"\uDBFF\uDFFF");
}

// Reduced from CaffeineCacheFromContext.newCaffeineCache.
#[test]
fn conditional_argument_preserves_consumer_type() {
    compare_program(
        "conditional-consumer",
        r#"package demo;
import java.util.function.Consumer;

class Main implements Consumer<String> {
    public void accept(String s) {}
    static <K> void use(Consumer<? super K> c) {}

    public static void main(String[] args) {
        Consumer<String> c = new Main();
        use(args.length > 0 ? c : new Main());
    }
}"#,
    );
}

// N65 and its invocation-context variant.
#[test]
fn conditional_pattern_binding_keeps_its_boxed_value() {
    compare_program(
        "conditional-boxed-binding",
        r#"package demo;
class Main {
    static void print(Object o) { System.out.println(o); }
    public static void main(String[] args) {
        Object o = 102;
        double d = 1;
        Object r = o instanceof Integer b ? b : d;
        print(r);
        print(o instanceof Integer b ? b : d);
        print(!(o instanceof Integer b) ? d : b);
        print(o instanceof Integer b ? Math.abs(b) : d);
        print(o instanceof Integer b ? b.intValue() : d);
        print(String.valueOf(o instanceof Integer b ? b + 0.0f : 1L));
    }
}"#,
    );
}

// Apache Commons Lang, FailableTest.testAcceptIntConsumer.
#[test]
fn exact_reference_inputs_are_checked_before_inferring_throws() {
    compare_program(
        "exact-reference-before-throws",
        r#"package demo;
class Main {
    interface I<E extends Throwable> { void run(int i) throws E; }
    interface L<E extends Throwable> { void run(long i) throws E; }
    static <E extends Throwable> void accept(I<E> c, int i) { System.out.println("int"); }
    static <E extends Throwable> void accept(L<E> c, long i) { System.out.println("long"); }
    void testInt(int i) throws Throwable {}

    public static void main(String[] args) {
        Main m = new Main();
        accept(m::testInt, 1);
    }
}"#,
    );
}

#[test]
fn openjdk_enum_constants_implement_generic_interface_methods() {
    common::compare_program("jdk-enum-generic", r#"package demo;
        interface Adjuster { <R extends Number> R adjust(R value); }
        enum Field implements Adjuster {
            DAY { public <R extends Number> R adjust(R value) { return value; } },
            MONTH { public <R extends Number> R adjust(R value) { return value; } }
        }
        public class Main {
            public static void main(String[] args) {
                for (Field f : Field.values()) System.out.println(f.adjust(42));
            }
        }"#);
}

#[test]
fn openjdk_recursive_layout_bound_supplies_covariant_return() {
    compare_program("recursive-layout", r#"package demo;
        interface Layout { Layout named(); }
        abstract class Base<L extends Base<L> & Layout> {
            public L named() { return null; }
        }
        class Main extends Base<Main> implements Layout {
            public static void main(String[] args) {
                Layout value = new Main();
                System.out.println(value.named());
            }
        }"#);
}

#[test]
fn openjdk_collector_lifts_generic_return_inside_if() {
    compare_program("collector-if", r#"package demo;
        import java.util.*;
        import java.util.function.*;
        class Col<T,A,R> {
            Col(Supplier<A> f, BiConsumer<A,T> g, BinaryOperator<A> h, Function<A,R> j) {}
            static <T> List<T> copy(Object[] a) { return null; }
            static <T> Col<T,?,List<T>> make() {
                return new Col<>(ArrayList::new, List::add, (a,b) -> { a.addAll(b); return a; },
                    list -> {
                        if (list.getClass() == ArrayList.class) { return copy(list.toArray()); }
                        else throw new IllegalArgumentException();
                    });
            }
        }
        class Main {
            public static void main(String[] args) { System.out.println(Col.make() != null); }
        }"#);
}

#[test]
fn openjdk_collector_keeps_lambda_scope_in_if() {
    compare_program("collector-scope", r#"package demo;
        import java.util.function.Supplier;
        class Main {
            static Object z;
            static <X> X id(X x) { return x; }
            static class Box<T> {
                T value;
                Box(Supplier<T> f) { value = f.get(); }
            }
            public static void main(String[] args) {
                Object arg = "test";
                var a = new Box<>(() -> {
                    if (arg instanceof String z) return id(z);
                    else throw new Error();
                });
                var b = new Box<>(() -> {
                    if (true) { String z = "local"; return id(z); }
                    else throw new Error();
                });
                System.out.println(a.value.length() + b.value.length());
            }
        }"#);
}

#[test]
fn openjdk_switch_overload_uses_pattern_bindings() {
    compare_program("switch-overload-pattern", r#"package demo;
        class Main {
            interface Entry {}
            record IntEntry(int value) implements Entry {}
            record TextEntry(String value) implements Entry {}
            static int of(Entry entry) { return 1; }
            static int of(String text) { return 2; }
            static IntEntry number(int i) { return new IntEntry(i); }
            static TextEntry text(String s) { return new TextEntry(s); }
            static int convert(Object value) {
                return of(switch (value) {
                    case Integer i -> number(i);
                    case String s -> text(s);
                    default -> throw new IllegalArgumentException();
                });
            }
            public static void main(String[] args) {
                System.out.println(convert(2) + convert("text"));
            }
        }"#);
}

#[test]
fn openjdk_switch_capture_skips_initializer_on_direct_case_entry() {
    compare_program("switch-case-write", r#"package demo;
        class Main {
            static Runnable test(int n) {
                switch (n) {
                    case 0:
                        int x = 2;
                        return new Runnable() { public void run() { System.out.println(x); } };
                    default:
                        x = 1;
                        return () -> System.out.println(x);
                }
            }
            public static void main(String[] args) {
                test(0).run();
                test(1).run();
            }
        }"#);
}

#[test]
fn openjdk_recursive_enum_descriptor_overload() {
    compare_program("enum-descriptor", r#"package demo;
        import java.util.Optional;
        class Base<T> {
            static <X> Base<X> of(Integer n, Object... args) { return null; }
        }
        abstract class Kind<E extends Kind<E>> {
            static class Desc<E extends Kind<E>> extends Base<E> {
                static <E extends Kind<E>> Desc<E> of(String c, String name) {
                    return new Desc<>();
                }
            }
            String name = "name";
            Optional<Desc<E>> describe(Optional<String> value) {
                return value.map(c -> Desc.of(c, name));
            }
        }
        class Main extends Kind<Main> {
            public static void main(String[] args) {
                System.out.println(new Main().describe(Optional.of("a")).isPresent());
            }
        }"#);
}

#[test]
fn openjdk_vector_unbound_reference_captures_species() {
    compare_program("unbound-vector-conversion", r#"package demo;
        class Vec<E> {
            interface Species<F> {}
            interface Op<O,I,S> { O apply(I v, S s); }
            static <O,I,S> O convert(I v, S s, Op<O,I,S> op) { return op.apply(v,s); }
            <F> Vec<F> cast(Species<F> s) { return new Vec<>(); }
            static Vec<?> run(Vec<?> v, Species<?> s) {
                return convert(v, s, Vec::cast);
            }
        }
        class Main {
            public static void main(String[] args) {
                System.out.println(Vec.run(new Vec<>(), new Vec.Species<String>() {}) != null);
            }
        }"#);
}

#[test]
fn openjdk_task_pipeline_preserves_wildcard_array_elements() {
    compare_program("wildcard-task-futures", r#"package demo;
        import java.util.concurrent.CompletableFuture;
        import java.util.stream.*;
        class Main {
            public static void main(String[] args) {
                var futures = new CompletableFuture<?>[] { CompletableFuture.completedFuture("ok") };
                var deps = Stream.of(0).map(i -> { return futures[i]; })
                    .toArray(CompletableFuture<?>[]::new);
                var roots = IntStream.of(0).mapToObj(i -> futures[i])
                    .toArray(CompletableFuture[]::new);
                System.out.println(deps[0].join() + " " + roots[0].join());
            }
        }"#);
}

#[test]
fn conditional_call_classification_precedes_pattern_scope() {
    compare_program(
        "conditional-pattern-overload",
        r#"package demo;
class Main {
    static String text;
    static Object pick(String x) { return x; }
    static Integer pick(Integer x) { return x; }
    static Integer other(Integer x) { return x; }
    static Object other(String x) { return x; }
    static Integer box(Integer x) { return x; }
    public static void main(String[] args) {
        Object o = 12;
        Object a = o instanceof Integer p ? pick(p) : 2.5;
        Object b = o instanceof Integer p ? other(p) : 2.5;
        Object c = !(o instanceof Integer text) ? 2.5 : other(text);
        Object d = o instanceof Integer text ? box(text) : 2.5;
        Object e = o instanceof Integer p ? box(p) : 2.5;
        System.out.println(a + " " + b + " " + c + " " + d + " " + e);
    }
}"#,
    );
}

#[test]
fn pattern_overloads_recover_only_the_unresolved_arguments() {
    compare_program(
        "conditional-pattern-arguments",
        r#"package demo;
class Main {
    static Object pick(String s, boolean b) { return s; }
    static Integer pick(Integer i, boolean b) { return i; }
    static Object other(String s, String t) { return s; }
    static Integer other(Integer i, boolean b) { return i; }
    static Object many(String... s) { return null; }
    static Integer many(Integer... i) { return i[0]; }
    static Object apply(String s) { return s; }
    static Integer apply(java.util.function.Supplier<Integer> s) { return s.get(); }
    public static void main(String[] args) {
        Object o = 12;
        boolean flag = true;
        Object a = o instanceof Integer p ? pick(p + 1, flag) : 2.5;
        Object b = o instanceof Integer p ? other(p + 1, !flag) : 2.5;
        Object c = o instanceof Integer p ? many((int)p) : 2.5;
        Object d = o instanceof Integer p ? pick(p == null ? 0 : p, flag) : 2.5;
        o = true;
        Object e = o instanceof Boolean p ? apply(p ? () -> 1 : null) : 2.5;
        System.out.println(a + " " + b + " " + c + " " + d + " " + e);
    }
}"#,
    );
}

// Reduced from Hibernate ORM's ConcreteSqmSelectQueryPlan.selections.
#[test]
fn diamond_preserves_a_subtype_capture_in_a_nested_call() {
    assert_eq!(
        compare_program(
            "hibernate-selection-capture",
            r#"package demo;
import java.util.*;
class Main {
    interface Node<T> {}
    static class Root<T> implements Node<T> {}
    static class Selection<T> {
        final Node<T> node;
        Selection(Node<T> node, String alias) { this.node = node; }
    }
    static List<Selection<?>> selections(List<Root<?>> roots) {
        return Collections.singletonList(new Selection<>(roots.get(0), null));
    }
    @SuppressWarnings({"rawtypes", "unchecked"})
    public static void main(String[] args) {
        Root<String> root = new Root<>();
        System.out.println(selections(List.of(root)).get(0).node == root);
        Node<Integer> other = new Node<>() {};
        List raw = List.of(other);
        System.out.println(selections(raw).get(0) instanceof Selection);
    }
}"#,
        ),
        b"true\ntrue\n"
    );
}

#[test]
fn pattern_conditional_distinguishes_receiver_and_method_type_variables() {
    assert_eq!(
        compare_program(
            "pattern-receiver-result",
            r#"package demo;
class Main {
    record Row<T>(T value) {
        <U> T given(U unused) { return value; }
        <U> U identity(U input) { return input; }
    }
    public static void main(String[] args) {
        Object o = 102;
        double d = 1;
        Object a = o instanceof Integer b ? new Row<Integer>(b).value() : d;
        Object c = o instanceof Integer b ? new Row<Integer>(b).given(b) : d;
        Object e = o instanceof Integer b ? new Row<Integer>(b).identity(b) : d;
        Object f = o instanceof Integer b ? b : d;
        System.out.println(a + " " + c + " " + e + " " + f);
    }
}"#,
        ),
        b"102.0 102.0 102 102\n"
    );
}

#[test]
fn overload_probes_keep_recursive_bounds_in_standalone_mapper_results() {
    assert_eq!(
        compare_program(
            "recursive-mapper-receiver",
            r#"package demo;
import java.util.*;
class Main {
    static <X extends Comparable<? super X>> X empty() { return null; }
    static String pick(Object x) { return "Object"; }
    static String pick(CharSequence x) { return "CharSequence"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        CharSequence s = "a";
        System.out.println(pick(flag ? Optional.of(s).map(x -> flag ? empty() : x).orElse(null) : null));
        System.out.println(pick(switch (args.length) {
            case 0 -> List.of(s).stream().map(x -> flag ? x : empty()).toList().get(0);
            default -> null;
        }));
        System.out.println(pick(flag ? Optional.of(s).map(x -> x).orElse(null) : null));
    }
}"#,
        ),
        b"Object\nObject\nCharSequence\n"
    );
}

#[test]
fn mapper_result_and_dependent_call_share_distinct_list_captures() {
    assert_eq!(
        compare_program(
            "mapper-capture-fork",
            r#"package demo;
import java.util.*;
class Main {
    static <X,Y extends X> Y low(X x) { return null; }
    static <X,Y extends X> Y pair(X x, X y) { return null; }
    static String pick(Object x) { return "Object"; }
    static String pick(Collection<?> x) { return "Collection"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        List<?> a = List.of(1);
        Optional<List<?>> b = Optional.of(a);
        var mapped = b.map(x -> flag ? low(x) : x);
        System.out.println(pick(mapped.orElse(null)));
        System.out.println(pick(b.map(x -> flag ? low(x) : x).orElse(null)));
        System.out.println(pick(Optional.of(a).map(x -> flag ? low(x) : x).orElse(null)));
        System.out.println(pick(b.map(x -> flag ? pair(x, x) : x).orElse(null)));
        Optional<? extends List<?>> outer = b;
        System.out.println(pick(outer.map(x -> flag ? low(x) : x).orElse(null)));
        System.out.println(pick(outer.map(x -> flag ? pair(x, x) : x).orElse(null)));
    }
}"#,
        ),
        b"Object\nObject\nCollection\nCollection\nObject\nCollection\n"
    );
}

#[test]
fn mapper_results_reopen_incompatible_lower_bounds_on_dependent_calls() {
    assert_eq!(
        compare_program(
            "mapper-dependent-bounds",
            r#"package demo;
import java.util.*;
class Main {
    static <X,Y extends X> Y low(X x) { return null; }
    static <Y extends X,X> Y pair(X a, X b) { return null; }
    static String pick(Object x) { return "Object"; }
    static String pick(String x) { return "String"; }
    static String pick(List<?> x) { return "List"; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        Optional<String> text = Optional.of("a");
        Integer k = 1;
        var mapped = text.map(x -> flag ? low(k) : x);
        System.out.println(pick(mapped.orElse(null)));
        System.out.println(pick(text.map(x -> flag ? x : low(k)).orElse(null)));
        System.out.println(pick(text.map(x -> flag ? low(x) : x).orElse(null)));
        Optional<? extends String> outer = text;
        Collection<?> other = List.of(1);
        System.out.println(pick(outer.map(x -> flag ? x : low(other)).orElse(null)));
        Optional<List<Integer>> lists = Optional.of(List.of(1));
        Set<String> set = Set.of("a");
        List<Integer> result = lists.map(x -> flag ? low(set) : x).orElse(null);
        System.out.println(pick(lists.map(x -> flag ? low(set) : x).orElse(null)));
        HashSet<Integer> numbers = new HashSet<>();
        System.out.println(pick(Optional.<List<String>>of(List.of("x"))
            .map(x -> flag ? low(numbers) : flag ? x : new ArrayList<String>()).orElse(null)));
        LinkedList<? extends Number> k2 = new LinkedList<>();
        Optional<? extends LinkedList<?>> q = Optional.<LinkedList<?>>of(new LinkedList<>());
        System.out.println(pick(q.map(x -> flag ? pair(k2, k2) : x).orElse(null)));
    }
}"#,
        ),
        b"Object\nObject\nString\nString\nList\nList\nObject\n"
    );
}

#[test]
fn mapper_seed_and_lambda_result_can_have_different_erasures() {
    assert_eq!(
        compare_program(
            "mapper-seed-and-interface",
            r#"package demo;
import java.util.*;
import java.util.function.Function;
class Main {
    static <X, Y extends X> Y low(X x) { return null; }
    static String pick(List<?> x) { return "List"; }
    static String pick(Object x) { return "Object"; }
    static String group(SequencedCollection<?> x) { return "Sequenced"; }
    static String group(Collection<?> x) { return "Collection"; }
    static String group(Object x) { return "Object"; }
    static <R> List<R> map(R seed, Function<List<String>, R> f) {
        return Collections.singletonList(f.apply(List.of("x")));
    }
    public static void main(String[] args) {
        boolean flag = args.length > 0;
        HashSet<Integer> set = new HashSet<>();
        List<Integer> list = List.of(1);
        System.out.println(pick(map(new ArrayList<String>(), x -> flag ? low(set) : x).get(0)));
        System.out.println(pick(map(new ArrayList<String>(), x -> flag ? low(list) : x).get(0)));
        Deque<Integer> queue = new ArrayDeque<>();
        HashSet<String> text = new HashSet<>();
        System.out.println(group(map(queue, x -> flag ? low(text) : list).get(0)));
        Queue<Integer> other = queue;
        System.out.println(group(map(other, x -> flag ? low(text) : list).get(0)));
    }
}"#,
        ),
        b"List\nObject\nSequenced\nObject\n"
    );
}

#[test]
fn mapper_intersections_check_shared_generic_supertypes() {
    assert_eq!(
        compare_program(
            "mapper-intersection-conflict",
            r#"package demo;
import java.util.*;
import java.util.function.Function;
class Main {
    static <X, Y extends X> Y low(X x) { return null; }
    static <R> List<R> map(R seed, Function<String, R> f) {
        return Collections.singletonList(f.apply(""));
    }
    static String pick(SequencedCollection<?> x) { return "sequenced"; }
    static String pick(Object x) { return "object"; }
    interface P<T> {}
    interface Q<T> {}
    interface A<T> extends P<T>, Q<T> {}
    interface B<T> extends P<T>, Q<T> {}
    static String tag(P<?> x) { return "P"; }
    static String tag(Object x) { return "object"; }
    public static void main(String[] args) {
        boolean flag = args.length > 0;
        LinkedHashSet<String> set = new LinkedHashSet<>();
        LinkedList<String> alt = new LinkedList<>();
        List<Integer> other = List.of(1);
        System.out.println(pick(map(set, x -> flag ? low(other) : alt).get(0)));
        A<String> a = null;
        B<String> b = null;
        P<Integer> p = null;
        Optional<String> value = Optional.empty();
        System.out.println(tag(map(a, x -> flag ? low(p) : b).get(0)));
        System.out.println(tag(map(a, x -> flag ? low(value) : b).get(0)));
    }
}"#,
        ),
        b"object\nobject\nP\n"
    );
}
