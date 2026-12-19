mod common;

use common::{Workspace, compare_diagnostics, compare_program, ravac, success};

#[test]
fn unchecked_invocations_include_plain_null_and_declared_bounds() {
    let source = r#"import java.util.List;
import java.util.function.Function;
class Test {
    static <X extends java.util.ArrayList<String>> X fixed() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X id(X x) { return x; }
    static <T, U extends T, V extends U> V call(T t, U u, Function<U,V> fn) { return null; }
    static <X,Y extends X> void use(List<Y> values, X x) {}
    static <T> void copy(List<T> list, List<T> other) {}
    static <T extends CharSequence> void pass(List<T> list, T value) {}
    static <T extends String> void caller(List raw, T value) {
        pass(raw, value);
        Runnable r = () -> pass(raw, value);
    }
    static Comparable test(List raw, List<?> unknown) {
        use(raw, null);
        copy(raw, unknown);
        return call(fixed(), null, x -> id(num()));
    }
}"#;
    let dir = Workspace::new("unchecked-plain-null");
    std::fs::write(dir.0.join("Test.java"), source).unwrap();
    let run = |mut compiler: std::process::Command| {
        let output = success(compiler.current_dir(&dir.0).args(["-Xlint:unchecked", "Test.java"]));
        String::from_utf8(output.stderr).unwrap()
    };
    let expected = run(common::jdk("javac"));
    assert!(expected.contains("<null>") && expected.contains("where Y,X"));
    assert_eq!(run(ravac()), expected);
}

#[test]
fn unchecked_intersection_casts_follow_the_last_bound() {
    let source = r#"class C {
        static class S {}
        interface G<T> {}
        interface H<T> {}
        interface I {}
        <X extends I & G<Byte>> Object from(X x) { return (G<Byte>)x; }
        <X extends I & G<Byte>> Object array(X[] x) { return (G<Byte>[])x; }
        Object first(Object x) { return (S & G<Byte> & I)x; }
        Object second(Object x) { return (H<Byte> & G<?>)x; }
    }"#;
    let flags = ["-Xlint:unchecked", "-Werror"];
    assert!(
        compare_diagnostics("intersection-cast-checked", &[("C.java", source)], &flags).is_empty()
    );
    let unchecked = source
        .replace("G<Byte> & I)x", "I & G<Byte>)x")
        .replace("extends I & G<Byte>", "extends G<Byte> & I")
        .replace("H<Byte> & G<?>", "G<?> & H<Byte>");
    let diagnostics = compare_diagnostics(
        "intersection-cast-unchecked",
        &[("C.java", &unchecked)],
        &flags,
    );
    assert_eq!(
        diagnostics
            .matches("compiler.misc.unchecked.cast.to.type")
            .count(),
        4
    );
}

#[test]
fn casts_still_check_each_intersection_bound_at_runtime() {
    let source = r#"package demo;
        public class Main {
            static class S {}
            interface G<T> {}
            interface I {}
            static class Both extends S implements G<Byte>, I {}
            static class Missing extends S implements I {}
            static void check(Object x) {
                try { Object result = (S & G<Byte> & I)x; System.out.println(result == x); }
                catch (ClassCastException ex) { System.out.println(false); }
            }
            public static void main(String[] args) { check(new Both()); check(new Missing()); }
        }"#;
    assert_eq!(
        compare_program("intersection-cast-checks", source),
        b"true\nfalse\n"
    );
}

#[test]
fn legacy_instanceof_reports_the_source_feature_before_castability() {
    let src = r#"import java.util.List;
class X {
    boolean f(String s, List<String> values) {
        return s instanceof List<Integer> || values instanceof List<Integer>;
    }
}
"#;
    compare_diagnostics(
        "legacy-instanceof-feature-order",
        &[("X.java", src)],
        &["--release", "15"],
    );
}

#[test]
fn writes_to_erased_instance_fields_warn_like_javac() {
    let source = r#"import java.util.List;
class Box<T> {
    T value;
    List<String> list;
    static List<String> shared;
    class Inner { T item; }
    class Nested extends Box<String> {
        T copy() {
            Box.this.value = null;
            return Box.this.value;
        }
    }
}
interface Marker {}
class RawField extends Box {
    class Typed extends Box<String> { void set() { RawField.super.value = "ok"; } }
    void inherited() {
        value = null;
        super.value = null;
    }
    <S extends Box & Marker> void test(S raw, Box<String> typed, Box.Inner inner, List<String> list) {
        Object x = raw.value;
        raw.value = x;
        raw.list = list;
        typed.value = "";
        raw.shared = list;
        inner.item = null;
    }
    @SuppressWarnings("unchecked") void quiet(Box raw) { raw.value = null; }
}"#;
    let diagnostics = compare_diagnostics(
        "unchecked-raw-fields",
        &[("RawField.java", source)],
        &["-Xlint:unchecked", "-Werror"],
    );
    assert!(diagnostics.contains("5 warnings"));
}

#[test]
fn unchecked_raw_conversion_does_not_apply_inside_wildcard_bounds() {
    compare_diagnostics(
        "raw-wildcard-bounds",
        &[(
            "Test.java",
            r#"import java.util.*;
class Test {
    static <T> void sort(T[] values, Comparator<? super T> comparator) {}
    static void read(List<? extends List<?>> values) {}
    static void write(List<? super List[]> values) {}
    void check(List raw, List[] array, Comparator<List<?>> cmp,
               List<List> lists, List<List<?>[]> arrays) {
        List<?> direct = raw;
        List<?>[] directArray = array;
        sort(array, cmp);
        read(lists);
        write(arrays);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn raw_target_subclasses_keep_the_inferred_result_of_unchecked_calls() {
    let source = r#"package demo;
public class Main {
    static class Base<T> {}
    static class Child<T> extends Base<T> {}
    static class Raw extends Child {}
    @SuppressWarnings("unchecked")
    static <T extends Base<String>> T get() { return (T) new Raw(); }
    static <T extends Base<?>> T any() { return null; }
    public static void main(String[] args) {
        Child first = get();
        Raw second = get();
        Child silent = any();
        System.out.print(first.getClass() == second.getClass());
    }
}"#;
    let warnings = compare_diagnostics(
        "raw-target-upper-bound-warnings",
        &[("Main.java", source)],
        &["-Xlint:unchecked"],
    );
    assert!(warnings.contains("2 warnings"));
    assert_eq!(compare_program("raw-target-upper-bound", source), b"true");
}

#[test]
fn raw_type_arguments_can_satisfy_dependent_method_bounds() {
    let source = r#"import java.util.*;
class Capture<T> {
    static <U,S extends U> Capture<U> forClass(Class<S> c) { return null; }
    static <U,S extends U> U value(Class<S> c) { return null; }
    static <U,S extends U> Capture<U> both(Class<S> c, Class<U> target) { return null; }
    void read(Class<List<String>> typed) {
        Capture<List<String>> list = forClass(List.class);
        Capture<List<String>> explicit = Capture.<List<String>,List>forClass(List.class);
        Capture<List<? extends Number>> sub = forClass(ArrayList.class);
        Capture<List<String>[]> array = forClass(List[].class);
        Capture<List<?>> any = forClass(List.class);
        Capture<List<String>> args = both(List.class, typed);
        List<String> bare = value(List.class);
        Capture<List<String>> checked = forClass(typed);
    }
}"#;
    let diagnostics = compare_diagnostics(
        "raw-dependent-method-bounds",
        &[("Capture.java", source)],
        &["-Xlint:unchecked"],
    );
    assert!(diagnostics.contains("compiler.warn.unchecked.meth.invocation.applied"));
}

#[test]
fn callback_throws_preserves_the_callers_type_variable() {
    compare_diagnostics(
        "callback-throws-variable",
        &[(
            "T.java",
            r#"class T {
        interface Effect<E extends Exception> { void run() throws E; }
        static <P extends Exception> void invoke(Effect<P> effect) throws P { effect.run(); }
        static <X extends Exception> void wrap(Effect<X> work) throws X {
            invoke(() -> work.run());
            invoke(work::run);
        }
    }"#,
        )],
        &[],
    );
}

#[test]
fn unchecked_calls_erase_the_instantiated_return_type() {
    let output = compare_program(
        "unchecked-return",
        r#"package demo;
        import java.util.*;
        public class Main {
            static <T> T first(Class<T> c, Collection<? super T> all) { return c.cast(all.iterator().next()); }
            static Collection<Integer> raw(Class<String> c) { return new ArrayList<>(List.of(4)); }
            static <Z> Collection<Z> generic(Class<Z> c) { return new ArrayList<>(); }
            static int length(String s) { return s.length(); }
            interface Typed<T> { List<T> items(); }
            interface Raw { ArrayList items(); }
            interface Both<T> extends Typed<T>, Raw { }
            interface Cmp<T> { }
            static class Rec implements Cmp { }
            static <T extends Object & Cmp<T>> int search(List<T> list, T key) { return list.size(); }
            @SuppressWarnings("unchecked")
            public static void main(String[] args) {
                List items = new ArrayList(List.of("abc"));
                System.out.println(length(first(String.class, items)));
                Collection<String> a = raw((Class) null);
                Collection<String> b = generic((Class) null);
                System.out.println(a.size() + " " + b.size());
                Both<Integer> both = () -> new ArrayList(List.of(1, 2));
                ArrayList list = both.items();
                System.out.println(list + " " + search(new ArrayList(), new Rec()));
            }
        }"#,
    );
    assert_eq!(output, b"3\n1 0\n[1, 2] 0\n");
}

#[test]
fn unchecked_invocations_report_after_their_arguments_and_before_result_conversions() {
    compare_diagnostics(
        "unchecked-invocation-order",
        &[(
            "Calls.java",
            r#"import java.util.List;
class Calls {
    static <T> List<T> m(List<T> x) { return x; }
    static <T> List<T> pair(List<T> x, List<T> y) { return x; }
    List<String> test(List raw, boolean flag) {
        List<String> a = pair(m(raw), m(raw));
        List<String> b = (List<String>) Legacy.m(raw);
        return flag ? m(raw) : pair(raw, raw);
    }
}
class Legacy { @Deprecated static <T> List<T> m(List<T> x) { return x; } }"#,
        )],
        &["-Xlint:unchecked,deprecation", "-Werror"],
    );
}

#[test]
fn unchecked_warnings_follow_each_calls_argument_types() {
    compare_diagnostics(
        "unchecked-erroneous-calls",
        &[(
            "Calls.java",
            r#"import java.util.List;
class Calls<X> {
    Calls(List<X> values, Object arg) {}
    @SafeVarargs Calls(X... values) {}
    void accept(List<X> values, Object arg) {}
    static <T> void take(List<T> values, Object arg) {}
    static void test(Calls raw, List values) {
        raw.accept(values, missing);
        new Calls<>(values, missing);
        new Calls(values, missing) {};
        take(values, missing);
        take(values, (Object) missing);
        new Calls(values, null);
        new Calls(new String[0]) {};
    }
}"#,
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn captured_and_variable_types_convert_like_javac() {
    let output = compare_program(
        "unchecked-captures",
        r#"package demo;
        import java.util.*;
        public class Main<T> {
            static class Foo { public String toString() { return "foo"; } }
            static class Bar extends Foo { }
            interface FooList<E extends Foo> extends List<E> { }
            static class Impl extends ArrayList<Foo> implements FooList<Foo> { }
            static class Queue<Q> { }
            final Queue<? super T> queue = new Queue<>();
            static <Z> int size(Main<Z>[] results) {
                Main<Z>[] copy = results.getClass().cast(results);
                return copy.length;
            }
            static String pick(boolean left, List<? extends double[]> l) {
                return Arrays.toString(left ? l.get(0) : l.get(1));
            }
            public static void main(String[] args) {
                Impl impl = new Impl();
                impl.add(new Foo());
                Queue<Object> q = new Main<Object>().queue;
                System.out.println(impl.get(0) + " " + (q != null) + " " + size(new Main[2]));
                System.out.println(pick(false, List.of(new double[] {1}, new double[] {2})));
            }
        }"#,
    );
    assert_eq!(output, b"foo true 2\n[2.0]\n");
}

#[test]
fn multi_catch_parameter_has_the_least_upper_bound() {
    let output = compare_program(
        "unchecked-multicatch",
        r#"package demo;
        import java.util.function.*;
        public class Main {
            interface Picture { String draw(); }
            static class A extends Exception implements Picture { public String draw() { return "A"; } }
            static class B extends Exception implements Picture { public String draw() { return "B"; } }
            static <T> String apply(Function<T, String> f, T value) { return f.apply(value); }
            static void fail(boolean a) throws A, B { if (a) throw new A(); throw new B(); }
            public static void main(String[] args) {
                for (boolean a : new boolean[] {true, false}) {
                    try {
                        fail(a);
                    } catch (A | B ex) {
                        Picture p = ex;
                        System.out.println(apply(Picture::draw, ex) + p.draw() + ex.getMessage());
                    }
                }
            }
        }"#,
    );
    assert_eq!(output, b"AAnull\nBBnull\n");
}

#[test]
fn unchecked_calls_infer_without_the_target_and_keep_thrown_types() {
    compare_diagnostics(
        "unchecked-target",
        &[(
            "demo/Main.java",
            r#"package demo;
            import java.io.*;
            import java.util.*;
            class Main {
                interface Action<T, E extends Exception> { void accept(T t) throws E; }
                static <T> T pick(List<T> l) { return null; }
                static <T extends Number> T bounded(List<String> l) { return null; }
                static List<String> open(List<? extends Object> l) { return null; }
                static void take(String s) { }
                static void test(List raw, Action<List<String>, IOException> action) throws IOException {
                    String s = pick(raw);
                    Integer i = bounded(raw);
                    take(pick(raw));
                }
            }"#,
        )],
        &[],
    );
    compare_diagnostics(
        "unchecked-thrown",
        &[(
            "demo/Main.java",
            r#"package demo;
            import java.io.*;
            import java.util.*;
            class Main {
                interface Action<T, E extends Exception> { void accept(T t) throws E; }
                static List<String> open(List<? extends Object> l) { return null; }
                static void valid(List raw, Action<List<String>, IOException> action) throws IOException {
                    action.accept(raw);
                    String o = open(raw).get(0);
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn unchecked_method_invocations_warn_like_javac() {
    let source = r#"package demo;
        import java.util.*;
        class Main {
            interface Sink<T> { void put(List<T> items); }
            static void strings(List<String> l) { }
            static <T> T pick(List<T> l, T t) { return t; }
            static <T> void add(T t, List<? super T> l) { }
            @SafeVarargs static <T> void spread(List<T>... args) { }
            static void open(List<? extends Object> l) { }
            void test(List raw, Sink<String> sink) {
                strings(raw);
                String s = pick(raw, "x");
                add("a", raw);
                open(raw);
                Main.<String>spread(raw, raw);
                sink.put(raw);
                new ArrayList<String>(raw);
            }
        }"#;
    compare_diagnostics("unchecked-calls", &[("demo/Main.java", source)], &[]);
    compare_diagnostics(
        "unchecked-calls-lint",
        &[("demo/Main.java", source)],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn raw_supertypes_remain_erased_across_non_generic_classes() {
    let diagnostics = compare_diagnostics(
        "transitively-erased-supertypes",
        &[(
            "Test.java",
            r#"class Test {
            interface Parent<P> {}
            static class Base implements Parent<Integer> {}
            interface Other extends Parent<Double> {}
            static class Source<T> extends Base {}
            interface Target<T> extends Other {}
            static class Raw extends Source {}
            static class Fixed extends Source<Byte> {}
            Target<?> raw(Source s) { return (Target<?>)s; }
            Other inherited(Raw s) { return (Other)s; }
            Source<?> reverse(Target t) { return (Source<?>)t; }
            Other invalid(Fixed s) { return (Other)s; }
        }"#,
        )],
        &[],
    );
    assert!(diagnostics.contains("compiler.misc.inconvertible.types: Test.Fixed, Test.Other"));
}

#[test]
fn raw_method_warning_precedes_incompatible_result() {
    let sources = [(
        "Test.java",
        "import java.util.List; class Test { String take(List raw) { return raw.set(0, 1); } }",
    )];
    for policy in [None, Some("-XDcompilePolicy=bytodo")] {
        let mut flags = vec!["-Xlint:unchecked"];
        flags.extend(policy);
        compare_diagnostics("raw-method-result", &sources, &flags);
    }
}

#[test]
fn raw_constructor_warning_precedes_assignment_conversion() {
    let sources = [(
        "Test.java",
        "import java.util.*; class Test { List<Integer> f() { List<Integer> x = new ArrayList(); return x; } }",
    )];
    for policy in ["simple", "bytodo"] {
        common::compare_diagnostics(
            "raw-constructor-order",
            &sources,
            &[
                &format!("-XDcompilePolicy={policy}"),
                "-Xlint:rawtypes,unchecked",
                "-Werror",
            ],
        );
    }
    common::compare_diagnostics(
        "raw-constructor-order",
        &sources,
        &["-Xlint:rawtypes,unchecked", "-Werror"],
    );
}

#[test]
fn erased_throws_and_diamond_match_javac() {
    let api = r#"import java.util.List;
        public class Api<C extends Exception> {
            public <E extends Exception> Api() throws C, E {}
            public Api(int tag) {}
            public C error() { return null; }
            public <E extends Exception> Api(List<E> errors) throws E {}
            public static <E extends Exception> List<E> call(List<E> errors) throws E { return errors; }
            public interface Callback<E extends Exception> { void run(List<String> list) throws E; }
        }"#;
    let client = r#"import java.io.*;
        import java.util.List;
        @SuppressWarnings("unchecked") class Client {
            void valid(List raw, List<IOException> typed, Api.Callback<IOException> cb) throws IOException {
                Api<RuntimeException> a = new Api<>();
                new Api<RuntimeException>();
                Api.<RuntimeException>call(raw);
                Api.call(raw);
                new <RuntimeException>Api<Exception>(raw);
                IOException io = Api.<IOException>call(typed).get(0);
                try { cb.run(raw); } catch (IOException ok) {}
                try { Api.<IOException>call(raw); } catch (IOException ok) {}
            }
            <X extends Exception> void precise(List<X> typed) throws X { Api.<X>call(typed); }
            <X extends Exception> void local(X x) throws X {
                class K { class I { void go() throws X { throw x; } } void h() throws X { new I().go(); } }
                new K().h();
            }
            void diamond() { new Api<>(); }
            void otherConstructor() { throw new Api<>(1).error(); }
            void explicit(List raw) { Api.<IOException>call(raw); }
            void callback(List raw, Api.Callback<IOException> cb) { cb.run(raw); }
            <X extends Exception> void erased(List raw) throws X { Api.<X>call(raw); }
            <X extends Exception> Api.Callback<X> lambda(List raw) { return l -> Api.<X>call(raw); }
            void wrongCatch(List raw) throws IOException {
                try { Api.<IOException>call(raw); } catch (EOFException ok) {} catch (ReflectiveOperationException bad) {}
            }
        }"#;
    let library = common::Workspace::new("unchecked-api");
    let source = library.0.join("Api.java");
    std::fs::write(&source, api).unwrap();
    common::success(
        common::jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&library.0)
            .arg(&source),
    );
    std::fs::remove_file(source).unwrap();
    let source_diagnostics = compare_diagnostics(
        "unchecked-api-source",
        &[("Api.java", api), ("Client.java", client)],
        &["-Xlint:unchecked"],
    );
    let binary_diagnostics = compare_diagnostics(
        "unchecked-api-binary",
        &[("Client.java", client)],
        &[
            "-Xlint:unchecked",
            "-classpath",
            library.0.to_str().unwrap(),
        ],
    );
    assert!(source_diagnostics.contains("7 errors"));
    assert!(binary_diagnostics.contains("5 errors"));
}

#[test]
fn functional_results_report_unchecked_conversions_in_context() {
    let source = r#"import java.util.*;
        import java.util.function.*;
        class Test {
            List raw() { return null; }
            List<String> typed() { return null; }
            static void use(Supplier<List<String>> f) {}
            static void nested(Supplier<Supplier<List<String>>> f) {}
            static <T> List<T> pick(Supplier<List<String>> f, T t) { return null; }
            void test(boolean b, int i, List raw) {
                use(this::raw);
                use(() -> raw);
                use(() -> { List<String> local = raw; return local; });
                use(() -> { if (b) return raw; return typed(); });
                use(() -> switch (i) { case 0 -> raw(); default -> typed(); });
                use(b ? this::raw : this::typed);
                nested(() -> this::raw);
                Supplier<List<String>> assigned = () -> b ? raw : raw();
                Function<List, Iterator<String>> unbound = List::iterator;
                IntFunction<List<String>[]> array = List[]::new;
                Supplier<List<? extends Object>> unbounded = () -> raw;
                use((Supplier<List<String>>) this::raw);
                List<String> erased = pick(this::raw, "");
            }
            @SuppressWarnings("unchecked") void quiet() { use(this::raw); }
        }"#;
    compare_diagnostics(
        "unchecked-functional-results",
        &[("Test.java", source)],
        &["-Xlint:unchecked", "-Werror"],
    );
    compare_diagnostics(
        "unchecked-functional-result-erasure",
        &[(
            "Test.java",
            r#"import java.util.*;
            import java.util.function.*;
            class Test {
                static <T> List<T> make(Supplier<List<String>> f, T t) { return null; }
                String read(List raw) { return make(() -> raw, "").get(0); }
            }"#,
        )],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn local_type_tests_check_the_enclosing_type_arguments() {
    compare_diagnostics(
        "instanceof-local-context",
        &[(
            "Host.java",
            r#"class Host<T> {
    static class Base<U> {}
    class MemberBase<U> {}
    <T> boolean shadowed(Base<T> source) {
        class Local<T> extends Base<T> {}
        return source instanceof Local<?>;
    }
    void test(Object o, Base<?> unknown, MemberBase<?> other) {
        class Local extends Base<T> { class Member<U> {} }
        class Fixed extends MemberBase<String> {}
        boolean bad = o instanceof Local;
        bad = unknown instanceof Local l;
        bad = o instanceof Local.Member<?>;
        bad = o instanceof Local[];
        bad = other instanceof Fixed;
        bad = getClass() instanceof Class<Host<T>>;
    }
}"#,
        )],
        &[],
    );
    let output = compare_program(
        "instanceof-local-supertype",
        r#"package demo;
public class Main<T> {
    static class Base<U> {}
    void run() {
        class Local extends Base<T> {}
        class Child extends Local {}
        class Generic<X> extends Base<X> {}
        Child child = new Child();
        Base<T> base = child;
        Local local = child;
        System.out.println(local instanceof Child);
        System.out.println(child instanceof Local);
        System.out.println(base instanceof Local l);
        base = new Generic<T>();
        System.out.println(base instanceof Generic<?>);
        System.out.println(base instanceof Generic<T> g);
    }
    Base<java.util.List<T>> field = new Base<>();
    <T> boolean shadowed() {
        class Local<T> extends Base<T> {}
        return field instanceof Local<?>;
    }
    public static void main(String[] args) {
        Main<String> instance = new Main<>();
        instance.run();
        System.out.println(instance.shadowed());
    }
}"#,
    );
    assert_eq!(output, b"true\ntrue\ntrue\ntrue\ntrue\nfalse\n");
}

#[test]
fn casts_to_lower_bounded_wildcards_relax_variable_bounds() {
    compare_diagnostics(
        "cast-lower-bounded-wildcard",
        &[(
            "C.java",
            r#"import java.util.*;
class C<E> {
    interface Entry<K, V, S extends Entry<K, V, S>> {}
    interface Ref<K, V, S extends Entry<K, V, S>> {}
    static final class Dummy implements Entry<Object, Object, Dummy> {}
    static final Ref<Object, Object, Dummy> UNSET = null;
    static <C extends Comparable> List<C> natural() { return null; }
    static <K, V, S extends Entry<K, V, S>> Ref<K, V, S> unset() {
        return (Ref<K, V, S>) UNSET;
    }
    Comparator<? super E> c(List<Comparable> l, Comparator<Comparable> k) {
        Object o = (List<? super E>) l;
        Object p = (List<? super E>) natural();
        return (Comparator<? super E>) k;
    }
    static <X extends Number> void g(List<String> s, List<Number> n, List<Object> o) {
        Object a = (List<? super X>) n;
        Object b = (List<? super X>) s;
        Object c = (List<? extends X>) o;
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn intersection_casts_require_class_bounds() {
    let diagnostics = compare_diagnostics(
        "array_intersection_bounds",
        &[(
            "I.java",
            r#"interface IJK { void foo(); }
public class I {
  void m() {
    int[] b = (int[] & IJK) null;
    Object c = (IJK & int[]) null;
    Object d = (int[] & java.io.Serializable & int[][]) null;
    Object e = (IJK & java.io.Serializable & int[][]) () -> { int y = "s"; };
    int x = "s";
  }
}
"#,
        )],
        &[],
    );
    assert_eq!(
        diagnostics.matches("compiler.err.type.found.req").count(),
        4
    );
}

#[test]
fn inner_members_of_raw_types_are_raw() {
    compare_diagnostics(
        "raw-inner-member",
        &[(
            "O.java",
            r#"import java.util.List;
public class O<T> {
	class In { T get(List<T> l) { return l.get(0); } In self() { return this; } }
	T use(In i, List<T> l) { return i.get(l); }
	T use2(List<T> l) { In i = new In(); return i.self().get(l); }
	static String s(O<String>.In i, List<String> l) { return i.get(l); }
	static void raw(O o, List<Integer> l) { O.In i = o.new In(); Object x = i.get(l); }
	class Deep { class In2 { T t; } T t(In2 i) { return i.t; } }
}"#,
        )],
        &["-Xlint:unchecked"],
    );
    compare_diagnostics(
        "raw-inner-member-receiver",
        &[(
            "App.java",
            r#"import java.util.List;
public class App {
    public interface Command<T> { void execute(T o); }
    public static class Event<T> {
        public class Monitor {
            public Object addListener(final Command<T> l) { return null; }
        }
    }
    public static class Context<T> {
        public Event<String>.Monitor monitor() { return new Event<String>().new Monitor(); }
    }
    static void raw(Context context) {
        context.monitor().addListener(new Command<String>() { public void execute(String o) {} });
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn compound_concatenation_casts_to_type_variables() {
    let source = r#"package demo;
        public class Main<T> {
            T t;
            void append() { t += "!"; }
            void wrong(Integer i) { i += "x"; }
            public static void main(String[] args) {
                Main<String> m = new Main<>();
                m.t = "a";
                m.t += "b";
                System.out.println(m.t);
            }
        }"#;
    let diagnostics = compare_diagnostics(
        "compound-concat-cast",
        &[("Main.java", source)],
        &["-Xlint:unchecked"],
    );
    assert!(diagnostics.contains("compiler.misc.unchecked.cast.to.type"));
    let valid = source.replace(r#"void wrong(Integer i) { i += "x"; }"#, "");
    assert_eq!(compare_program("compound-concat-cast-run", &valid), b"ab\n");
}

#[test]
fn wildcard_array_elements_are_captured_as_arguments() {
    let output = compare_program(
        "index-argument-capture",
        r#"package demo;
        public class Main {
            static <T> Class<T> wrap(Class<T> type) { return type; }
            public static void main(String[] args) {
                Class<?>[] types = { String.class };
                System.out.println(wrap(types[0]).getSimpleName());
            }
        }"#,
    );
    assert_eq!(output, b"String\n");
}

#[test]
fn nested_super_wildcards_equal_to_their_bounds_are_the_same_argument() {
    compare_diagnostics(
        "nested-super-wildcard-sameness",
        &[(
            "A.java",
            r#"import java.util.*;
interface Agg<K, V, R> { R apply(K k, V v); }
class A<K> {
    void m(Map<String, Agg<? super K, ? super Object, String>> map, Set<Map.Entry<String, Agg<K, ? super String, String>>> other) {
        for (Map.Entry<String, Agg<? super K, Object, String>> e : map.entrySet()) { }
        for (Map.Entry<String, Agg<K, Object, String>> e : other) { }
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn downcasts_from_wildcard_types_project_onto_the_subclass_like_javac() {
    compare_diagnostics(
        "wildcard-downcast-projection",
        &[(
            "D.java",
            r#"import java.util.*;
import java.util.function.Supplier;
interface Proc<KI, VI, KO, VO> { }
interface PS<KI, VI, KO, VO> extends Supplier<Proc<KI, VI, KO, VO>> { }
class Change<T> { }
interface KT<KI, VI, KO, VO> extends PS<KI, Change<VI>, KO, Change<VO>> { }
class Filter<K, V> implements KT<K, V, K, V> { public Proc<K, Change<V>, K, Change<V>> get() { return null; } }
class Src<K, V> implements PS<K, V, K, Change<V>> { public Proc<K, V, K, Change<V>> get() { return null; } }
class Agg<K, V, A> implements KT<K, V, Proc<K, V, K, V>, A> { public Proc<K, Change<V>, Proc<K, V, K, V>, Change<A>> get() { return null; } }
interface KVI<K, V> extends Iterator<Map.Entry<K, V>> { }
interface ISS<T> extends SortedSet<T>, Comparable<ISS<T>> { }
abstract class E<T> implements ISS<T> {
    public <S> ISS<S> sel(Class<S> c) { return (ISS<S>) this; }
}
class D<K, V> {
    private class It implements KVI<K, V> {
        public boolean hasNext() { return false; }
        public Map.Entry<K, V> next() { return null; }
    }
    void ok(PS<K, V, ?, ?> p) {
        Filter<K, V> f = (Filter<K, V>) p;
        Src<K, V> s = (Src<K, V>) p;
        KT<K, ?, K, ?> a = (KT<K, ?, K, ?>) new Agg<K, K, V>();
        KVI<K, Change<V>> i = (KVI<K, Change<V>>) new It();
    }
    void bad(PS<Integer, V, ?, ?> p, PS<K, String, ?, ?> q, PS<K, V, ? extends Number, ?> r, List<? extends Number> l, Collection<? super Integer> c) {
        Object a = (Filter<String, V>) p;
        Object b = (Filter<K, V>) q;
        Object b2 = (Src<K, Integer>) q;
        Object d = (Src<K, V>) r;
        Object d2 = (Src<String, V>) r;
        Object e = (ArrayList<String>) l;
        Object f = (ArrayList<Integer>) l;
        Object g = (ArrayList<String>) c;
        Object h = (ArrayList<Number>) c;
    }
}
"#,
        )],
        &["-Xlint:-unchecked"],
    );
}

#[test]
fn compound_concatenation_assigns_to_captured_variables() {
    let output = compare_program(
        "compound-concat-captured",
        r#"package demo;
        public class Main {
            static class Box<T> { T t; Box(T t) { this.t = t; } Box<T> self() { return this; } }
            static Object any(Box<?> b) { b.self().t += "x"; return b.t += "y"; }
            static Object bounded(Box<? extends CharSequence> b, boolean c) { return c ? (b.t += "x") : null; }
            static String lower(Box<? super Integer> b) { return switch (b.t += "x") { case String s -> s; default -> "?"; }; }
            public static void main(String[] args) {
                System.out.println(any(new Box<>(1)) + " " + bounded(new Box<>("a"), true) + " " + lower(new Box<>(2)));
            }
        }"#,
    );
    assert_eq!(output, b"1xy ax 2x\n");
}

#[test]
fn recursive_bounds_accept_lower_bounded_wildcards() {
    let library = r#"package lib;
        public class C<T extends Comparable<? super T>> {
            public class In<U extends Comparable<? super U>> {}
            public static <T extends Comparable<? super T>> void take(C<? super T> c) {}
        }"#;
    let valid = r#"import java.util.List;
        import lib.C;
        class Main extends P<C<? super Integer>> implements F<C<? super Integer>[], Integer> {
            C<? super Integer> field;
            C<Integer>.In<? super String> inner;
            P<P<C<? super Integer>>[]> nested;
            Both<? super Integer> both;
            Pair<? super Integer, ? super Integer> pair;
            Mutual<? super A, ? super B> mutual;
            Rec<Single> rec;
            public Integer apply(C<? super Integer>[] c) { return 0; }
            <T extends C<? super Integer>> void variable(T t) {}
            static <U, V extends F<? super U, List<Object>>> void bound(V v) {}
            static <T> T id(T t) { return t; }
            static Object locals(C<?>[] o, C<? super Integer> parameter) {
                C<? super Integer> local = new C<Integer>();
                P<C<? super Integer>> made = new P<C<? super Integer>>();
                Main.<C<? super Integer>>id(local);
                C.take(parameter);
                F<C<? super Integer>, C<?>> lambda = (C<? super Integer> c) -> c;
                return (C<? super Integer>[]) o;
            }
            public static void main(String[] args) {
                System.out.println(locals(new C<?>[2], null));
            }
        }
        class P<T> {}
        interface F<T, R> { R apply(T t); }
        class Both<T extends Number & Comparable<? super T>> {}
        class Pair<T extends Comparable<? super T>, U extends T> {}
        class Mutual<T extends F<? super T, ? super U>, U extends F<? super T, ? super U>> {}
        class Rec<T extends Rec<? extends T>> {}
        class Single extends Rec<Single> {}
        abstract class A implements F<A, B> {}
        abstract class B implements F<A, B> {}"#;
    let invalid = r#"import java.util.List;
        import lib.C;
        class Main {
            C<? super Runnable> field;
            C<? super Number[]> array;
            C<? extends Object[]> upper;
            Both<? super String> both;
            Pair<? super Integer, ? super Number> pair;
            Pair<? extends String, ? super Cloneable> captured;
            <T> void parameters(C<? super T> a, C<? super List<T>> b) {}
            <T, O extends T> void unrelated(Sub<? extends T, ? super O> a) {}
        }
        class Both<T extends Number & Comparable<? super T>> {}
        class Pair<T extends Comparable<? super T>, U extends T> {}
        class Sub<T extends U, U> {}"#;
    let binary = common::Workspace::new("recursive-bounds-library");
    let file = binary.0.join("C.java");
    std::fs::write(&file, library).unwrap();
    common::success(
        common::jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&binary.0)
            .arg(&file),
    );
    std::fs::remove_file(file).unwrap();
    let classpath = ["-Xlint:unchecked", "-classpath", binary.0.to_str().unwrap()];
    for (name, source, errors) in [("valid", valid, 0), ("invalid", invalid, 8)] {
        let sources = [("lib/C.java", library), ("Main.java", source)];
        for (kind, sources, flags) in [
            ("source", &sources[..], &classpath[..1]),
            ("binary", &sources[1..], &classpath[..]),
        ] {
            let diagnostics =
                compare_diagnostics(&format!("recursive-bounds-{name}-{kind}"), sources, flags);
            let reported = diagnostics.matches("compiler.err.not.within.bounds").count();
            assert_eq!(reported, errors);
            assert_eq!(diagnostics.matches("compiler.err").count(), errors);
        }
    }
    common::compare_class_files(
        "recursive-bounds-classes",
        &[
            ("lib/C.java", library),
            ("demo/Main.java", &format!("package demo; {valid}")),
        ],
        &["demo/Main"],
    );
}

#[test]
fn casts_compare_wildcards_like_javac() {
    let source = r#"class Test {
        interface K<T> {}
        interface L<T> extends K<T> {}
        static class KC<T> implements K<T> {}
        static class Z<T> {}
        static class CC {}
        static class R<T extends K<?>> {}
        static class S<T extends String> {}
        static class G<T extends CC> {}
        interface W<T extends CC> {}
        Object unrelated(L<? super CC[]> x) { return (KC<Runnable>) x; }
        Object interfaces(KC<? super Cloneable> x) { return (L<? extends Z<CC>>) x; }
        <M, N extends M> Object variable(Z<N> x) { return (Z<? super CC>) x; }
        <M, N extends M> Object array(Z<? extends M> x) { return (Z<CC[]>) x; }
        Object erroneousArrays(W<? extends Integer[]> x) { return (W<? extends int[]>) x; }
        Object lower(S<? super String> x) { return (S<? super Integer>) x; }
        <M extends Runnable> Object bounded(Z<? extends M> x) { return (Z<CC[]>) x; }
        Object component(Z<? extends int[]> x) { return (Z<? extends String[]>) x; }
        <M> boolean same(G<M[]> x, G<M> y) { return x == y; }
    }"#;
    let diagnostics =
        compare_diagnostics("wildcard-casts", &[("Test.java", source)], &["-Xlint:unchecked"]);
    assert!(diagnostics.contains("compiler.misc.unchecked.cast.to.type"));
    assert!(diagnostics.contains("compiler.misc.inconvertible.types"));
}

#[test]
fn casts_between_sealed_hierarchies_follow_the_reference_compiler() {
    let source = r#"sealed interface SI permits S1, S2 {}
        final class S1 implements SI {}
        non-sealed class S2 implements SI {}
        sealed class SC permits D {}
        non-sealed class D extends SC {}
        class A {}
        interface I {}
        enum E { P }
        class Z<T> {}
        class ZA<T extends A & I> {}
        class ZS<T extends SI> {}
        class Test {
            <M extends SI> void bounds(ZA<? extends M> a, ZS<? extends A> b, ZS<? extends I> c) {}
            Object a(SI s) { return (A) s; }
            Object b(SI s) { return (I) s; }
            Object c(E s) { return (SI) s; }
            Object d(SC s) { return (I) s; }
            Object e(SC s) { return (SI) s; }
            Object f(Z<? extends SI> s) { return (Z<? extends A>) s; }
            boolean g(SI s, A a, E e, SC c) { return s == a || s == e || c == s; }
        }"#;
    let diagnostics =
        compare_diagnostics("sealed-casts", &[("Test.java", source)], &["-Xlint:unchecked"]);
    assert!(diagnostics.contains("compiler.misc.inconvertible.types: E, SI"));
}

#[test]
fn inner_and_local_classes_compare_enclosing_variables() {
    let source = r#"interface K<X> {}
        class KA implements K<String> {}
        enum EN { P }
        class T<A extends B, B extends Comparable<B>> {
            class In<V extends B> {}
            class J<V extends Comparable<? super V>, W> {}
            class Member extends J<A, KA> {}
            class Generic<Y extends A> extends J<A, KA> {}
            void inner(In<? super A> a, In<? extends A> b, In<String> c, In<? extends K<A>> d) {}
            <N> void local(J<?, ? extends B> p, J<? super EN, ? extends B> q, J<? super EN, ?> r) {
                class L0 extends J<A, KA> {}
                class L1<Y extends A> extends J<A, KA> {}
                class L2<Y extends N> {}
                L2<? super N> l;
                L2<A> m;
                Object o = (L0) p;
                o = (L1<?>) p;
                o = (Member) p;
                o = (Generic<?>) p;
                o = (L0) q;
                o = (L1<?>) q;
                o = (Member) q;
                o = (Generic<?>) q;
                o = (L0) r;
                o = (L1<?>) r;
                o = (Member) r;
            }
            <A> void shadowed(Object o) {
                class L3<Y extends A, Z extends B> {}
                o = (L3<? extends A, ? super B>) o;
                o = (L3<B, A>) o;
            }
        }"#;
    let diagnostics =
        compare_diagnostics("enclosing-variables", &[("T.java", source)], &["-Xlint:unchecked"]);
    assert!(diagnostics.contains("compiler.err.not.within.bounds"));
    assert!(diagnostics.contains("compiler.misc.inconvertible.types"));
    assert!(diagnostics.contains("compiler.misc.unchecked.cast.to.type"));
}

#[test]
fn cyclic_variables_have_erroneous_bounds() {
    let source = r#"class H<T extends U, U extends T, V extends T> {
            class J0<X extends U> {}
            class J1<X extends V> {}
            static class J2<X extends Y, Y> {}
            void m(J0<? extends U> a, J0<U> b, J0<T> c, J0<String> d, J1<? super V> e, J1<U> f) {}
            <N extends U> void n(J2<? extends Long, ? extends N> a, J2<? extends N, Long> b) {}
            class J3 extends J0<U> {}
            Object o(J3 p) { return (J0<? super Integer>) p; }
            Object p(J3 p) { return (J0<Integer>) p; }
            static class Self<X extends X> {}
            static class Outer<X> { class In<Y extends X> {} }
            <M> void q(Outer<? super Self<M>>.In<? super Self<? super M>> a) {}
        }"#;
    let diagnostics = compare_diagnostics("cyclic-variables", &[("H.java", source)], &[]);
    assert_eq!(diagnostics.matches("compiler.err.cyclic.inheritance").count(), 2);
}

#[test]
fn downcasts_and_case_labels_project_the_captured_source_like_javac() {
    compare_diagnostics(
        "captured-downcast-projection",
        &[("F.java", r#"import java.util.*;
class F {
    interface P<A, B> {}
    static class Same<T> implements P<T, T> {}
    static class Half<T> implements P<T, String> {}
    static class RawP<T> implements P {}
    static final class Fix implements P<String, Integer> {}
    sealed interface S<T> permits SA, SB {}
    record SA<T>(T t) implements S<T> {}
    record SB(String s) implements S<String> {}
    void casts(P<Integer, String> a, P<String, String> b, P<? super Integer, ? extends CharSequence> d,
               P<? extends Number, ? super Integer> e) {
        Object o;
        o = (Same<?>) a; o = (Same<Integer>) a; o = (Same<?>) b; o = (Half<?>) a; o = (RawP<?>) a;
        o = (Same<?>) d; o = (Same<?>) e; o = (Fix) d; o = (Fix) e;
    }
    boolean tests(P<Integer, String> a, P<? extends Number, ? super Integer> e, Comparable<? super Integer> k,
                  S<? super Integer> s) {
        return a instanceof Same<?> || a instanceof RawP<?> || e instanceof Fix || k instanceof String
            || k instanceof Integer || s instanceof SB || s instanceof SA<?>;
    }
    int labels(S<? super Integer> s, S<? extends Number> n) {
        switch (s) { case SB b -> {} case SA<?> x -> {} }
        return switch (n) { case SA<? extends Number> x -> 1; case SB b -> 2; };
    }
}
"#)],
        &["-Xlint:-unchecked"],
    );
}

#[test]
fn casts_below_raw_supertypes_warn_only_for_unreifiable_targets() {
    compare_diagnostics(
        "raw-supertype-casts",
        &[("M.java", r#"class M {
    interface P<A, B> {}
    static class RawP<T> implements P {}
    static class RawQ<T, U extends P> extends RawP {}
    interface I<A> {}
    static class G<T> {}
    static class RG<T> extends G implements I<T> {}
    static final class FR<T> implements P {}
    record R<T>(T t) implements P {}
    boolean a(P<Integer, String> a) { return a instanceof RawP<?>; }
    boolean b(P<Integer, String> a) { return a instanceof RawP; }
    boolean c(P<Integer, String> a) { return a instanceof RawP<?> x; }
    boolean d(P<?, ? extends Number> a) { return a instanceof RawQ<?, ?> x; }
    boolean e(G<String> a) { return a instanceof RG<?> x; }
    boolean f(P<Integer, String> a) { return a instanceof FR<?>; }
    boolean g(P<Integer, String> a) { return a instanceof R<?>(var x); }
    int h(P<Integer, String> a) { return switch (a) { case R<?> r -> 1; case RawP<?> r -> 2; default -> 3; }; }
    Object i(P<Integer, String> a) { return (RawP<?>) a; }
    Object j(P<Integer, String> a) { return (RawP<String>) a; }
    P<Integer, String> k(RawP<?> a) { return (P<Integer, String>) a; }
    boolean l(P<Integer, String>[] a) { return a instanceof RawP<?>[]; }
    <T extends P<Integer, String>> boolean m(T a) { return a instanceof RawP<?>; }
}
"#)],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn tests_of_raw_supertypes_are_unsafe_where_casts_do_not_warn() {
    compare_diagnostics(
        "raw-supertype-tests",
        &[("S.java", r#"class S {
    interface P<A, B> {}
    interface I {}
    interface J<A> {}
    static class RawP<T> implements P {}
    static class RawQ<T> implements P, J<T> {}
    <T extends P<?, ?>> boolean a(T p) { return p instanceof RawP<? super String>; }
    <T extends P<?, ?>> Object b(T p) { return (RawP<? super String>) p; }
    <T extends P<?, ?>> Object b2(T p) { return (RawP<String>) p; }
    <T extends P<?, ?>> boolean a2(T p) { return p instanceof RawP<String> x; }
    boolean a3(P<?, ?> p) { return p instanceof RawP<String> x; }
    Object b3(P<?, ?> p) { return (RawP<String>) p; }
    <T extends I & P<?, ?>> boolean g(T p) { return p instanceof RawP<String>; }
    <T extends I & P<?, ?>> Object h(T p) { return (RawP<String>) p; }
    <T extends P<?, ?> & I> boolean i(T p) { return p instanceof RawP<String>; }
    <T extends P<?, ?> & I> Object j(T p) { return (RawP<String>) p; }
    <T extends J<String> & P<?, ?>> boolean k(T p) { return p instanceof RawQ<String>; }
    <T extends J<String> & P<?, ?>> Object l(T p) { return (RawQ<String>) p; }
    <T extends P<?, ?>> Object q(T[] p) { return (RawP<String>[]) p; }
    <T extends P<?, ?>> boolean r(T[] p) { return p instanceof RawP<String>[]; }
}
"#)],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn deeply_nested_wildcards_are_related_like_javac() {
    compare_diagnostics(
        "deep-wildcards",
        &[("Main.java", r#"import java.util.*;
record Bx<T>(T t) {}
class Main {
    void pattern(Bx<? extends Bx<? extends Bx<? extends Bx<? extends Bx<? extends Bx<? extends Bx<? extends Bx<? extends Number>>>>>>>> b) {
        if (b instanceof Bx(Bx(Bx(Bx(Bx(Bx(Bx(Bx(var x))))))))) { Number y = x; }
    }
    Object narrow(List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends Number>>>>>>>> l) {
        return (List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends Integer>>>>>>>>) l;
    }
    Object apart(List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends Number>>>>>>>> l) {
        return (List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends List<? extends String>>>>>>>>) l;
    }
}
"#)],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn casts_visit_shared_interfaces_once() {
    use std::fmt::Write;
    let mut source = "class Main { Object a(java.util.List<String> l) { return (D40<String>) l; } }\n\
                      interface D0<T> {} interface E0<T> {}\n"
        .to_owned();
    for i in 1..=40 {
        let parents = format!("extends D{0}<T>, E{0}<T> {{}}", i - 1);
        writeln!(source, "interface D{i}<T> {parents} interface E{i}<T> {parents}").unwrap();
    }
    // javac takes exponential time here.
    let work = Workspace::new("diamond-interfaces");
    let file = work.0.join("Main.java");
    std::fs::write(&file, source).unwrap();
    success(ravac().arg("-d").arg(&work.0).arg(&file));
}

#[test]
fn types_implied_by_member_classes_are_not_checked_against_their_bounds() {
    compare_diagnostics(
        "implied-enclosing-bounds",
        &[("Host.java", r#"class Q implements Comparable<Q> { public int compareTo(Q q) { return 0; } }
class QF extends Q {}
class Host<A extends QF & Comparable<A>> {
    class In<I> {}
    In<A> implied;
    Host<A>.In<A> written;
    Object a(Object o) { String s = 1; return (In<A>) o; }
    Object b(Object o) { int i = ""; In<String> x = new In<String>(); return (Host<A>) o; }
    class Sub extends In<A> { Object c(Object o) { return (Sub) o; } }
}
"#)],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn unchecked_lifted_bounds_warn_on_the_enclosing_invocation() {
    let source = r#"import java.util.ArrayList;
import java.util.function.Function;

class Test {
    static <X extends ArrayList<String>> X fixed() { return null; }
    static <X extends Number & Comparable<X>> X num() { return null; }
    static <X> X id(X x) { return x; }
    static <T, U extends T, V extends U> V call(T t, U u, Function<U,V> fn) { return null; }

    static Comparable direct() { return call(fixed(), null, x -> id(num())); }
    static Comparable nested() { return id(call(fixed(), null, x -> id(num()))); }
    static Integer checked() { return call(fixed(), null, x -> id(num())); }
}"#;
    let diagnostics = compare_diagnostics(
        "unchecked-lifted",
        &[("Test.java", source)],
        &["-Xlint:unchecked", "-Werror"],
    );
    assert!(diagnostics.contains("2 warnings"));
    assert!(diagnostics.contains("compiler.err.warnings.and.werror"));
}

#[test]
fn deferred_callback_can_make_a_recursive_input_unchecked() {
    let source = r#"import java.util.function.Function;
class RawBound {
    interface H<S> {}
    static class Raw implements H {}
    static class Typed implements H<Typed> {}
    static <X extends H<? super X>> X value() { return null; }
    static <X> X id(X x) { return x; }
    static <T,U extends T,V extends U> V apply(T t, Function<Raw,V> f) { return null; }
    static <T,U extends T,V extends U> V checked(T t, Function<Typed,V> f) { return null; }
    static void pick(Object o) {}
    static void pick(String[] a) {}
    void use() {
        Object a = apply(value(), x -> id(x));
        pick(apply(value(), x -> id(x)));
        H<?> wildcard = apply(value(), x -> id(x));
        pick(checked(value(), x -> id(x)));
    }
}
"#;
    let diagnostics = compare_diagnostics(
        "recursive-input-unchecked",
        &[("RawBound.java", source)],
        &["-Xlint:unchecked", "-Werror"],
    );
    assert!(diagnostics.contains("2 warnings"), "{diagnostics}");
    assert!(diagnostics.contains("compiler.err.warnings.and.werror"));
}

fn callback_source(statements: &str) -> String {
    format!(r#"import java.util.*;
import java.util.function.*;
class Test {{
    static class Box<A> {{ void show() {{}} }}
    static class Dia<A> {{ Dia(BiFunction<String, List<A>, List<A>> f) {{}} void show() {{}} }}
    static class Opt<A> {{ Opt(A a) {{}} }}
    static class Pair<A> {{ Pair(Function<String, List<A>> f, A a) {{}} }}
    interface Th<T, E extends Exception> {{ T go() throws E; }}
    static <T, E extends Exception> T thr(Th<T, E> t) throws E {{ return t.go(); }}
    static <T> T run(Supplier<T> s) {{ return s.get(); }}
    static <T> List<T> wrap(Supplier<T> s) {{ return null; }}
    static <T> T id(T t) {{ return t; }}
    static <A extends Comparable<A>> Box<A> bound(Function<String, A> f) {{ return null; }}
    static <A extends Comparable<A>> Box<A> make() {{ return null; }}
    static <A> Box<A> list(Function<String, List<A>> f) {{ return null; }}
    static <A> Box<A>[] array(Function<String, List<A>> f) {{ return null; }}
    static <A> A result(Function<String, List<A>> f) {{ return null; }}
    static <A> Box<A> stuck(BiFunction<String, List<A>, List<A>> f) {{ return null; }}
    static <A> List<A> fixed(Supplier<Box<String>> s, A a) {{ return null; }}
    static <T> Box<T> inner(Supplier<Box<T>> s) {{ return null; }}
    static <T> List<T> two(T t, T u) {{ return null; }}
    @SafeVarargs static <T> List<T> suppliers(Supplier<T>... s) {{ return null; }}
    static <A, B> B conv(A a, Function<A, B> f) {{ return f.apply(a); }}
    static <A extends Comparable<? super A>> List<A> sorted(Function<String, List<A>> f) {{ return null; }}
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) {{ return null; }}
    static <A> A pick(Supplier<Box<String>> s, A a) {{ return a; }}
    static <A> List<A> ints(IntSupplier s, IntFunction<? extends List<A>> f) {{ return null; }}
    static <A> List<? super A> contra(Function<String, A> f, Function<A, Collection<? extends A>> g) {{ return null; }}
    static <A> A ambiguous(Supplier<A> s) {{ return null; }}
    static <A> A ambiguous(A... a) {{ return null; }}
    static <T> T unbox(Box<T> b) {{ return null; }}
    static <A> Box<A> after(List<A> l, Function<String, List<A>> f) {{ return null; }}
    static <A, B extends A> B upper(A a, Function<String, List<B>> f) {{ return null; }}
    static <T> T chosen(java.util.concurrent.Callable<T> s) {{ return null; }}
    static <T> T chosen(Supplier<List<T>> s) {{ return null; }}
    static void over(String s) {{}}
    static void over(StringBuilder s) {{}}
    static void over(long s) {{}}
    static void test(boolean b, List raw, List<String> ls, List<Integer> li, StringBuilder bs, Comparable comparable, Box box) throws Exception {{
{statements}
    }}
}}
"#)
}

fn compare_callbacks(name: &str, statements: &str) -> String {
    compare_diagnostics(name, &[("Test.java", &callback_source(statements))], &["-Xlint:unchecked"])
}

// The argument types in javac's message depend on its speculative attribution.
fn assert_rejected(name: &str, source: &str, key: &str) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Test.java");
    std::fs::write(&file, source).unwrap();
    for mut compiler in [common::jdk("javac"), ravac()] {
        let output = compiler.arg("-XDrawDiagnostics").arg("-d").arg(workspace.0.join("out")).arg(&file).output().unwrap();
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && diagnostics.contains(key), "{diagnostics}");
    }
}

fn compare_callback_classes(name: &str, source: &str) {
    let source = source
        .replace("class Test {", "public class Main {\n    public static void main(String[] args) {}");
    common::compare_class_files(name, &[("Main.java", &format!("package demo; {source}"))], &["demo.Main"]);
}

#[test]
fn raw_callback_result_erases_the_invocation() {
    let diagnostics = compare_callbacks("raw-callback", "
        Box<String> a = bound(k -> comparable);
        Box<String> c = bound((String k) -> comparable);
        Box<Integer> d = list(k -> b ? raw : List.of(\"s\"));
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn raw_callback_result_erases_only_its_own_invocation() {
    let diagnostics = compare_callbacks("raw-nested-callback", "
        Box<String> a = run(() -> bound(k -> comparable));
        wrap(() -> id(bound(k -> comparable))).get(0).show();
        List.of(list(k -> raw)).get(0).show();
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn raw_callback_result_erases_a_returned_variable() {
    let diagnostics = compare_callbacks("raw-callback-variable", "
        Object a = run(() -> b ? array((String k) -> raw) : result(k -> raw));
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn raw_result_for_a_fixed_functional_interface_erases_the_invocation() {
    let diagnostics = compare_callbacks("raw-fixed-callback", "
        List<String> a = fixed(() -> box, 1);
        List<String> c = run(() -> fixed(() -> box, 1));
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
    let diagnostics = compare_callbacks("checked-fixed-callback", "
        List<String> a = fixed(() -> new Box<String>(), 1);
    ");
    assert!(diagnostics.contains("compiler.err.prob.found.req"), "{diagnostics}");
}

#[test]
fn raw_result_of_a_stuck_callback_keeps_a_propagated_type() {
    let diagnostics = compare_callbacks("raw-stuck-callback", "
        var a = List.of(stuck((k, l) -> raw));
        a.get(0).show();
        List<Box<Object>> c = a;
        Box<String> d = stuck((k, l) -> raw);
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn raw_lower_bound_gives_way_to_a_dependent_upper_bound() {
    let diagnostics = compare_callbacks("raw-dependent-bound", "
        List<? extends Box<?>> a = run(() -> List.of(list(k -> raw)));
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn raw_callback_branch_does_not_hide_an_invalid_one() {
    for (name, statement) in [
        ("raw-callback-branch", "bound(k -> b ? comparable : \"s\");"),
        ("raw-callback-recursive", "Box<String> a = inner(() -> bound(k -> comparable));"),
        ("recursive-supplier-result", "Box<String> a = inner(() -> make());"),
    ] {
        let diagnostics = compare_callbacks(name, statement);
        assert!(diagnostics.contains("compiler.err"), "{diagnostics}");
    }
}

#[test]
fn conditional_callback_result_does_not_fit_a_generic_array() {
    for (name, statement) in [
        ("conditional-callback-array", "Arrays.asList(conv(1, k -> b ? \"x\" : \"y\"));"),
        ("conditional-callback-format", "String s = String.format(\"%s\", conv(1, k -> b ? \"x\" : \"y\"));"),
        ("conditional-callback-block", "List<String> s = List.of(conv(1, k -> { return b ? \"x\" : \"y\"; }));"),
    ] {
        let diagnostics = compare_callbacks(name, statement);
        assert!(diagnostics.contains("compiler.err"), "{diagnostics}");
    }
}

#[test]
fn raw_callback_result_leaves_a_recursive_variable_fresh() {
    let source = callback_source("
        var a = run(() -> sorted(k -> raw));
        Object c = run(() -> max(k -> raw));
        var d = suppliers(() -> max(k -> raw), () -> \"s\");
        id(max(k -> raw)).compareTo(null);
    ");
    compare_callback_classes("raw-callback-recursive-variable", &source);
}

#[test]
fn erased_callback_result_does_not_select_variable_arity() {
    for (name, statement) in [
        ("erased-callback-factory", "List.of(result(k -> { if (b) return ls; return raw; }));"),
        ("erased-callback-factory-target", "List<String> x = List.of(result(k -> { if (b) return ls; return raw; }));"),
    ] {
        assert_rejected(name, &callback_source(statement),
            "compiler.err.prob.found.req: (compiler.misc.infer.no.conforming.assignment.exists: E,");
    }
}

#[test]
fn erased_callback_result_does_not_hide_its_recursive_bound() {
    for (name, statement) in [
        ("erased-callback-bound", "id(id(max(k -> b ? raw : ls)));"),
        ("erased-callback-supplier", "id(run(() -> max(k -> b ? raw : ls)));"),
    ] {
        assert_rejected(name, &callback_source(statement), "compiler.misc.incompatible.upper.bounds");
    }
}

#[test]
fn unchecked_call_is_erased_before_its_callbacks_during_selection() {
    for (name, statement) in [
        ("erased-overload-argument", "over(pick(() -> box, conv(1, k -> k)));"),
        ("erased-nested-overload-argument", "over(id(pick(() -> box, conv(1, k -> k))));"),
    ] {
        assert_rejected(name, &callback_source(statement), "compiler.err.cant.apply.symbols");
    }
    let source = callback_source("over(pick(() -> box, 1)); over(pick(() -> box, \"s\"));");
    compare_callback_classes("erased-overload-selected", &source);
}

#[test]
fn dependent_lower_bounds_resolve_the_leaf_first() {
    let source = callback_source("
        var a = two(suppliers(() -> bs, () -> ls), suppliers(() -> 1, () -> run(() -> max(k -> raw))));
        var c = two(List.of(new Object()), suppliers(() -> 1, () -> id(\"s\")));
    ");
    compare_callback_classes("nested-lower-bounds", &source);
}

#[test]
fn nested_callbacks_are_checked_for_raw_results_once() {
    let mut expression = "1".to_string();
    for i in 0..40 {
        expression = format!("f(v{i} -> new ArrayList<>(Arrays.asList({expression}, null)))");
    }
    let workspace = Workspace::new("raw-callback-nested");
    let file = workspace.0.join("Test.java");
    std::fs::write(&file, format!(
        "import java.util.*;\nimport java.util.function.*;\nclass Test {{\n\
         static <A> List<A> f(Function<String, List<A>> f) {{ return f.apply(\"\"); }}\n\
         static void test() {{ var x = {expression}; }}\n}}\n"
    )).unwrap();
    // Reducing each callback twice would take 2^40 steps.
    success(ravac().arg("-d").arg(workspace.0.join("out")).arg(&file));
}

#[test]
fn failed_fresh_variable_lists_its_equality_bounds() {
    for (name, statement) in [
        ("fresh-equality-argument", "List<String> a = order(empty());"),
        ("fresh-equality-nested", "List<String> a = order(same(empty()));"),
        ("fresh-equality-recursive", "List<String> a = same(recursive());"),
    ] {
        let source = format!("import java.util.List;
class Test {{
    static <E extends Comparable<E>> List<E> order(List<E> l) {{ return l; }}
    static <T> List<T> empty() {{ return null; }}
    static <U> List<U> same(List<U> l) {{ return l; }}
    static <A extends Comparable<A>> List<A> recursive() {{ return null; }}
    static void test() {{ {statement} }}
}}
");
        let diagnostics = compare_diagnostics(name, &[("Test.java", &source)], &[]);
        assert!(diagnostics.contains("inferred.do.not.conform.to.eq.bounds"), "{diagnostics}");
    }
}

#[test]
fn explicit_lambda_results_are_known_before_the_target() {
    let diagnostics = compare_callbacks("early-lambda-results", "
        List<String> a = thr(() -> b ? raw : li);
        List<String> c = thr(() -> b ? li : raw);
        List<String> d = thr(() -> { if (b) return raw; return li; });
        List<String> e = thr(() -> b ? raw : Arrays.asList(1));
        long f = thr(() -> b ? 1 : 2);
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
    let diagnostics = compare_callbacks("early-lambda-mismatch", "List<String> a = thr(() -> b ? li : ls);");
    assert!(diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn stuck_callback_of_a_propagated_diamond_is_checked_with_the_enclosing_call() {
    let diagnostics = compare_callbacks("propagated-diamond", "
        wrap(() -> new Dia<>((k, l) -> raw)).get(0).show();
        wrap(() -> b ? new Dia<>((k, l) -> raw) : new Dia<>((k, l) -> raw)).get(0).show();
        wrap(() -> b ? list(k -> raw) : stuck((k, l) -> raw)).get(0);
        List.of(new Dia<>((k, l) -> raw)).get(0).show();
        ints(() -> 1, i -> contra(k -> raw, l -> l));
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn raw_callback_result_does_not_select_fixed_arity() {
    for (name, statement) in [
        ("raw-callback-format", "String.format(\"%s\", result(k -> b ? raw : ls));"),
        ("raw-callback-hash", "Objects.hash(result(k -> b ? raw : ls));"),
        ("raw-callback-nested-format", "String.format(\"%s\", id(result(k -> raw)));"),
    ] {
        let source = callback_source(statement);
        assert_rejected(name, &source, "compiler.misc.no.conforming.assignment.exists");
    }
    let diagnostics = compare_callbacks("raw-callback-variable-arity", "
        Objects.hash(result(k -> raw), 1);
        String.format(\"%s\", (Object) result(k -> raw));
        String.format(\"%s\", list(k -> raw));
        Objects.hash(id(id(upper(1, k -> raw))));
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn erased_callback_result_is_reported_at_the_call_around_its_receiver() {
    for (name, statement, key) in [
        ("erased-result-supplier", "id(run(() -> id(max(k -> raw))));", "Test.java:40:14: compiler.err.cant.apply.symbol: kindname.method, run,"),
        ("erased-result-diamond", "new Pair<>(k -> raw, id(max(k -> raw)));", "Test.java:40:11: compiler.err.cant.apply.diamond.1: (compiler.misc.diamond: Test.Pair)"),
        ("erased-result-chain", "id(id(id(max(k -> raw))));", "Test.java:40:14: compiler.err.cant.apply.symbol: kindname.method, id,"),
    ] {
        assert_rejected(name, &callback_source(&format!("          {statement}")), key);
    }
    let diagnostics = compare_callbacks("erased-result-one-level", "
        id(max(k -> raw));
        run(() -> max(k -> raw));
        new Pair<>(k -> raw, max(k -> raw));
        new Pair<>(k -> raw, id(bound(k -> comparable)));
        new java.util.ArrayList<>(id(sorted(k -> raw)));
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn stuck_diamond_callback_is_checked_against_the_inferred_type() {
    for (name, statement) in [
        ("stuck-diamond-branch", "new Dia<>((k, l) -> b ? raw : ls);"),
        ("stuck-diamond-result", "var a = new Dia<>((k, l) -> ls);"),
        ("stuck-diamond-target", "Object o = new Dia<>((k, l) -> b ? raw : ls);"),
        ("ready-diamond-callback", "new Pair<>(k -> b ? raw : ls, 1);"),
    ] {
        let diagnostics = compare_callbacks(name, statement);
        assert!(diagnostics.contains("compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1"), "{diagnostics}");
    }
}

#[test]
fn raw_callback_result_does_not_hide_an_ambiguous_call() {
    assert_rejected("raw-callback-ambiguous", &callback_source("ambiguous(result(k -> raw));"), "compiler.err.ref.ambiguous: ambiguous");
}

#[test]
fn raw_callback_result_does_not_change_the_selected_method() {
    for (name, statement) in [
        ("selected-expression", "chosen(() -> result(k -> b ? raw : ls));"),
        ("selected-block", "chosen(() -> { return result(k -> b ? raw : ls); });"),
    ] {
        assert_rejected(name, &callback_source(statement), "java.util.List<");
    }
}

#[test]
fn stuck_raw_callback_does_not_excuse_a_diamond_target() {
    assert_rejected(
        "stuck-raw-diamond-target",
        &callback_source("Opt<Number> x = new Opt<>(inner(() -> stuck((k, l) -> raw)));"),
        "compiler.misc.cant.apply.diamond.1: (compiler.misc.diamond: Test.Opt)",
    );
}

#[test]
fn raw_callback_result_drops_the_target_for_the_arguments_before_it() {
    let diagnostics = compare_callbacks("raw-callback-earlier-argument", "
        unbox(after(new java.util.ArrayList<>(), k -> b ? List.of(1) : raw));
    ");
    assert!(diagnostics.contains("java.util.ArrayList<java.lang.Integer>"), "{diagnostics}");
}

fn nested_callback_source(statements: &str) -> String {
    format!(r#"import java.util.*;
import java.util.function.*;
class Test {{
    static <A> List<A> wide(IntFunction<? extends List<? extends A>> f) {{ return null; }}
    static <A> List<A> widest(Supplier<? extends Collection<? extends A>> f) {{ return null; }}
    static <A> List<A> before(IntFunction<? extends List<? extends A>> f, A a) {{ return null; }}
    static <A> A lower(IntFunction<Collection<? super A>> f) {{ return null; }}
    static <T> T run(Supplier<T> s) {{ return null; }}
    static <A> List<? super A> contra(Function<String, ? extends A> f, Function<? super A, ? extends Collection<? extends A>> g) {{ return null; }}
    static <A> List<? extends A> co(Function<String, ? extends A> f, Function<? super A, ? extends Collection<? extends A>> g) {{ return null; }}
    static <A> Map<? extends A, ? super A> map(Function<String, ? extends A> f, Function<? super A, ? extends Collection<? extends A>> g) {{ return null; }}
    static <A, B> List<A> keys(IntFunction<? extends Map<? extends A, ? super B>> f) {{ return null; }}
    static <A> List<A> ready(Function<String, List<? extends A>> f, Function<A, Object> g) {{ return null; }}
    static <A> List<? extends A> stuck(Supplier<A> f, Function<A, Collection<? extends A>> g) {{ return null; }}
    static void test(boolean b, List raw, List<String> ls, List<Integer> li) {{
{statements}
    }}
}}
"#)
}

#[test]
fn nested_callback_call_fits_the_captures_of_its_own_result() {
    let diagnostics = compare_diagnostics("own-capture", &[("Test.java", &nested_callback_source(r#"
        wide(k -> contra(l -> "", m -> ls));
        wide(k -> co(l -> "", m -> ls));
        wide(k -> { return b ? contra(l -> "", m -> ls) : null; });
        widest(() -> contra(l -> "", m -> ls));
        widest(() -> co(l -> "", m -> null));
        keys(k -> map(l -> "", m -> ls));
        List<? extends Object> x = wide(k -> co(l -> "", m -> ls));
    "#))], &["-Xlint:unchecked"]);
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn nested_raw_callback_call_fits_the_captures_of_its_own_result() {
    let diagnostics = compare_diagnostics("own-capture-raw", &[("Test.java", &nested_callback_source("
        wide(k -> contra(l -> raw, m -> m));
        wide(k -> co(l -> raw, m -> m));
        widest(() -> contra(l -> raw, m -> m));
        var x = wide(k -> contra(l -> raw, m -> m));
    "))], &["-Xlint:unchecked"]);
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn nested_callback_call_is_still_checked_against_its_own_bounds() {
    for (name, statement) in [
        ("own-capture-contra", r#"wide(k -> contra(l -> "", m -> li));"#),
        ("own-capture-co", r#"wide(k -> co(l -> "", m -> li));"#),
        ("own-capture-value", r#"wide(k -> contra(l -> "", m -> m));"#),
        ("own-capture-supertype", r#"widest(() -> co(l -> "", m -> li));"#),
        ("own-capture-target", r#"List<String> x = wide(k -> contra(l -> "", m -> ls));"#),
        ("own-capture-explicit", r#"Test.<Integer>wide(k -> co(l -> "", m -> ls));"#),
    ] {
        assert_rejected(name, &nested_callback_source(statement), "compiler.err.");
    }
}

#[test]
fn nested_callback_call_keeps_the_captures_it_already_fits() {
    let diagnostics = compare_diagnostics("own-capture-kept", &[("Test.java", "import java.util.*;
import java.util.function.*;
class Test {
    static <A> List<A> wide(IntFunction<? extends List<A>> f) { return null; }
    static <A> A lower(IntFunction<Collection<? super A>> f) { return null; }
    static <A, B> List<? extends B> stage(Supplier<A> a, Function<? super A, ? extends B> f) { return null; }
    static <A, B> B apply(Supplier<A> a, Function<A, B> f) { return null; }
    static <A> Supplier<List<A>> copy(List<A> a) { return null; }
    static void test(List<String> ls) {
        wide(k -> stage(() -> lower(l -> apply(copy(ls), m -> m)), z -> z));
    }
}
")], &["-Xlint:unchecked"]);
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn raw_callback_result_leaves_the_later_callbacks_without_a_target() {
    let source = nested_callback_source(r#"
        before(k -> ready(l -> raw, m -> ""), 1);
        before(k -> ready(l -> raw, m -> m), "");
    "#);
    compare_callback_classes("raw-callback-later-callback", &source);
    assert_rejected("typed-callback-later-callback",
        &nested_callback_source("before(k -> ready(l -> ls, m -> m.intValue()), 1);"), "compiler.err.");
}

#[test]
fn lub_uses_every_bound_of_a_captured_intersection() {
    let diagnostics = compare_diagnostics("captured-intersection", &[("Test.java", &nested_callback_source(r#"
        List<?> x = lower(k -> run(() -> stuck(() -> b ? "" : 1, m -> null)));
    "#))], &["-Xlint:unchecked"]);
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn array_parameter_rejects_a_result_passed_on_by_two_calls() {
    let diagnostics = compare_callbacks("passed-on-array", "
        java.util.Arrays.asList(id(run(() -> upper(\"s\", k -> b ? raw : ls))));
        List.of(id(id(upper(\"s\", k -> raw))));
        List.of(run(() -> run(() -> upper(\"s\", k -> ls))));
        String.valueOf(id(id(upper(1, k -> raw))));
    ");
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
    assert_rejected("passed-on-fixed-arity", &callback_source("Objects.hash(id(upper(1, k -> b ? ls : raw)));"),
        "compiler.misc.no.conforming.assignment.exists");
}

#[test]
fn ambiguous_argument_reports_no_further_errors() {
    let source = |statement: &str| format!("import java.util.*; import java.util.concurrent.*; import java.util.function.*;
class Test {{
    static <A> A outer(Supplier<A> s) {{ return null; }}
    static <A> A outer(Callable<List<A>> s) {{ return null; }}
    static <A> List<A> lists(Function<String, List<A>> f) {{ return null; }}
    static <A extends Comparable<A>> Set<A> lists(UnaryOperator<A> f) {{ return null; }}
    static long lists(ToLongFunction<String> f) {{ return 1; }}
    static <A> A any(Supplier<A> s) {{ return null; }}
    static <A> A any(A a) {{ return a; }}
    static <A> A any(A... a) {{ return null; }}
    static <A> A ints(IntFunction<A> f) {{ return null; }}
    static int ints(IntUnaryOperator f) {{ return 1; }}
    static double ints(IntToDoubleFunction f) {{ return 1; }}
    static void test() {{ {statement} }}
}}
");
    for (name, statement) in [
        ("ambiguous-lambda-result", "outer(() -> lists(k -> k));"),
        ("ambiguous-argument", "any(ints(k -> k));"),
    ] {
        let diagnostics = compare_diagnostics(name, &[("Test.java", &source(statement))], &[]);
        assert_eq!(diagnostics.matches("compiler.err").count(), 1, "{diagnostics}");
    }
}

fn branch_source(statements: &str) -> String {
    format!(r#"import java.util.*;
import java.util.function.*;
class Test {{
    static class Box<A> {{
        Box() {{}}
        Box(Box<A> b, A a) {{}}
        A get() {{ return null; }}
        Box<A> put(Box<A> b, A a) {{ return b; }}
    }}
    static <T> T id(T t) {{ return t; }}
    static <T> T run(Supplier<T> s) {{ return s.get(); }}
    static <T> T open(Box<T> b) {{ return null; }}
    static <T> Box<T> add(Box<T> b, T t) {{ return b; }}
    static <A> Box<A> list(List<A> l, Function<String, List<A>> f) {{ return null; }}
    static <A> Box<A> result(Function<String, A> f) {{ return null; }}
    static Box<String> strings(Box<String> b, int i) {{ return b; }}
    static <A, C extends Collection<A>> Box<C> supply(Supplier<C> s, Function<C, A> f) {{ return null; }}
    @SafeVarargs static <A, C extends Collection<A>> Box<C> all(Supplier<C> s, Function<C, A>... f) {{ return null; }}
    static <A, C extends Collection<A>> Box<C> direct(C c, Function<C, A> f) {{ return null; }}
    static <A, C extends Collection<A>> A element(Supplier<C> s, Function<C, A> f) {{ return null; }}
    static <A, C extends Collection<A>> Box<C> first(Function<C, A> f, Supplier<C> s) {{ return null; }}
    static <A, C extends Collection<A>> Box<C> apply(Function<String, C> s, Function<C, A> f) {{ return null; }}
    static void test(boolean b, int n, List raw, List<String> ls, List<Integer> li, Comparable comparable, Box box, Box<String> bs) {{
{statements}
    }}
}}
"#)
}

fn compare_branches(name: &str, statements: &str) -> String {
    compare_diagnostics(name, &[("Test.java", &branch_source(statements))], &["-Xlint:unchecked"])
}

/// Compares the classes without stack map frames.
fn compare_branch_code(name: &str, source: &str) {
    let workspace = Workspace::new(name);
    std::fs::write(workspace.0.join("Test.java"), source).unwrap();
    let [reference, ours] = [(common::jdk("javac"), "reference"), (ravac(), "ours")].map(|(mut compiler, out)| {
        success(compiler.current_dir(&workspace.0).args(["-nowarn", "--release", "21", "-d", out, "Test.java"]));
        let code = common::javap(&workspace.0.join(out), "Test");
        let frames = ["StackMapTable:", "frame_type =", "offset_delta =", "locals = [", "stack = ["];
        code.lines().filter(|line| !frames.iter().any(|f| line.starts_with(f))).collect::<Vec<_>>().join("\n")
    });
    assert_eq!(ours, reference);
}

#[test]
fn raw_argument_beside_a_branch_erases_the_invocation() {
    let statements = r#"
        add(box, b ? "a" : "b").get().hashCode();
        add(list(b ? raw : List.of("a"), k -> (List) raw), comparable).get().hashCode();
        strings(box, b ? 1 : 2).get().hashCode();
        bs.put(box, switch (n) { case 1 -> "a"; default -> "b"; }).get().hashCode();
        open(list(b ? raw : ls, null)).hashCode();
    "#;
    compare_branch_code("raw-argument-beside-branch", &branch_source(statements));
    let diagnostics = compare_branches("raw-argument-beside-branch-warnings", statements);
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
    let diagnostics = compare_branches("raw-argument-beside-branch-error",
        "add(box, b ? \"a\" : \"b\").get().length();");
    assert!(diagnostics.contains("compiler.err.cant.resolve"), "{diagnostics}");
}

#[test]
fn raw_branch_keeps_the_type_arguments_of_the_others() {
    let source = branch_source(r#"
        supply(() -> b ? raw : List.of("a"), k -> k.toString());
        Box<?> v = run(() -> supply(() -> b ? raw : List.of("a"), k -> k.toString()));
        supply(() -> { if (b) return raw; return ls; }, k -> null);
        supply(() -> b ? new ArrayList() : new LinkedList<String>(), k -> k.toString());
        direct(switch (n) { case 1 -> raw; default -> ls; }, k -> k.toString());
        all(() -> b ? raw : ls, k -> k.toString());
        apply(k -> b ? raw : ls, k -> k.toString());
        String s = element(() -> b ? raw : ls, k -> k.toString());
        first(k -> k.toString(), () -> b ? raw : ls);
        supply(() -> raw, k -> k.toString());
    "#);
    compare_branch_code("raw-branch-type-arguments", &source);
    for (name, statement) in [
        ("raw-branch-result", "supply(() -> b ? raw : List.of(\"a\"), k -> 1);"),
        ("raw-branch-later-result", "first(k -> 1, () -> b ? ls : raw);"),
        ("raw-branch-varargs-result", "all(() -> b ? raw : ls, k -> 1);"),
    ] {
        assert_rejected(name, &branch_source(statement), "compiler.err.prob.found.req");
    }
}

#[test]
fn erased_invocation_keeps_the_bounds_its_arguments_break() {
    for (name, statement) in [
        ("erased-argument", "add(list(ls, k -> raw), 1);"),
        ("erased-argument-fixed", "strings(list(li, k -> raw), 1);"),
        ("erased-argument-diamond", "new Box<>(list(ls, k -> raw), 1);"),
        ("erased-reference", "supply(() -> b ? li : raw, Object::toString);"),
        ("erased-switch", "supply(() -> switch (n) { case 1 -> ls; case 2 -> li; default -> raw; }, k -> null);"),
        ("erased-switch-argument", "direct(switch (n) { case 1 -> ls; case 2 -> li; default -> raw; }, k -> null);"),
    ] {
        assert_rejected(name, &branch_source(statement), "compiler.err.cant.apply");
    }
    let diagnostics = compare_branches("erased-argument-fits", r#"
        add(list(ls, k -> raw), "a");
        strings(list(ls, k -> raw), 1);
        add(list(null, k -> raw), 1);
    "#);
    assert!(!diagnostics.contains("compiler.err"), "{diagnostics}");
}

#[test]
fn erased_invocation_ignores_its_target() {
    let source = branch_source(r#"
        Box<String> a = apply(k -> raw, k -> null);
        Box<String> c = apply(k -> b ? raw : li, k -> null);
        open(new Box<>(b ? box : result(k -> "a"), 1)).hashCode();
    "#);
    compare_branch_code("erased-invocation-target", &source);
    assert_rejected("typed-invocation-target", &branch_source("Box<String> a = apply(k -> li, k -> null);"),
        "compiler.err.prob.found.req");
}

#[test]
fn a_raw_branch_beside_a_wildcard_erases_the_result_of_the_call() {
    for call in [
        "Box<? extends Number> x = same(b ? wild : raw);",
        "Box<Integer> x = same(b ? raw : wild);",
        "Box<?> x = same(b ? wild : raw);",
        "Box<Integer> x = same(switch (i) { case 1 -> wild; default -> raw; });",
        "Box<Integer> x = all(b ? wild : raw);",
        "Box<Integer> x = same(b ? wild : null);",
    ] {
        let errors = compare_diagnostics("raw-wildcard-branch", &[("Main.java", &format!(r#"class Main {{
    static class Box<T> {{ }}
    static <Q> Box<Q> same(Box<Q> x) {{ return x; }}
    @SafeVarargs static <Q> Box<Q> all(Box<Q>... x) {{ return null; }}
    void test(boolean b, int i, Box<?> wild, Box raw) {{
        {call}
    }}
}}"#))], &["-Xlint:unchecked"]);
        assert_eq!(errors.contains("compiler.err"), call.contains("null"), "{errors}");
        assert_eq!(errors.contains("unchecked.meth.invocation"), call.contains("raw"), "{errors}");
    }
}
