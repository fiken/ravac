//! Match javac method reference lookup, diagnostics and class files.
mod common;

use common::{
    Workspace, compare_class_files, compare_diagnostics, compare_program, execute, javap, jdk,
    ravac, success,
};
use std::fs;

#[test]
fn reference_searches_pick_static_and_instance_methods() {
    let output = compare_program(
        "mref-searches",
        r#"package demo;
        import java.util.function.*;
        public class Main {
            String name;
            Main(String name) { this.name = name; }
            static String m5(Main m, String s) { return "static5 " + s; }
            static String m5(String s) { return "static5'"; }
            String m7(String s) { return name + " m7 " + s; }
            static String m7(Object o) { return "static7"; }
            String self() { return name; }
            static int twice(int i) { return 2 * i; }
            public static void main(String[] args) {
                BiFunction<Main, String, String> a = Main::m5;
                BiFunction<Main, String, String> b = Main::m7;
                Function<Main, String> c = Main::self;
                IntUnaryOperator d = Main::twice;
                Supplier<String> e = new Main("bound")::self;
                Main m = new Main("x");
                System.out.println(a.apply(m, "a"));
                System.out.println(b.apply(m, "b"));
                System.out.println(c.apply(m) + " " + d.applyAsInt(21) + " " + e.get());
            }
        }"#,
    );
    assert_eq!(output, b"static5 a\nx m7 b\nx 42 bound\n");
}

#[test]
fn generic_references_infer_from_parameters_and_return_target() {
    let output = compare_program(
        "mref-target-inference",
        r#"package demo;
        import java.io.IOException;
        import java.util.function.*;
        public class Main {
            static class Parent<T> {}
            static class Box<T extends Number> extends Parent<T> { Box(T n) {} }
            static <T extends Number> Box<T> box(T n) { return new Box<>(n); }
            static class Dependent<T extends Number> {
                final String selected;
                <V extends T> Dependent(V v) { selected = "number"; }
                Dependent(Object v) { selected = "object"; }
            }
            static class Scoped<T extends Number> { <T extends CharSequence> Scoped(T t) {} }
            static class Many<T> {
                @SafeVarargs Many(T... ts) { System.out.println(ts.getClass().getComponentType()); }
            }
            interface Factory<T> { T make() throws IOException; }
            static class Failing<E extends Exception> { Failing() throws E {} }
            public static void main(String[] args) throws IOException {
                Function<Integer, Box<?>> a = Box::new;
                Function<Integer, Parent<Integer>> b = Main::box;
                Function<String, Scoped<Integer>> c = Scoped::new;
                BiFunction<String, Integer, Many<Object>> d = Many::new;
                Factory<Failing<IOException>> e = Failing::new;
                Function<Integer, Dependent<Number>> f = Dependent::new;
                Function<String, Dependent<Integer>> g = Dependent::new;
                System.out.println(f.apply(1).selected + "/" + g.apply("x").selected);
                System.out.println(a.apply(1).getClass() == b.apply(2).getClass());
                System.out.println(c.apply("x") != null && d.apply("y", 3) != null && e.make() != null);
            }
        }"#,
    );
    assert_eq!(
        output,
        b"number/object\ntrue\nclass java.lang.Object\ntrue\n"
    );
}

#[test]
fn generic_references_report_incompatible_return_bounds() {
    compare_diagnostics(
        "mref-target-bounds",
        &[(
            "Main.java",
            r#"import java.util.function.Supplier;
            class Main {
                static class Parent<T> {}
                static class Box<T extends Number> extends Parent<T> {}
                static <T extends Number> Box<T> box() { return new Box<>(); }
                static void accept(Supplier<Parent<String>> f) {}
                void test() {
                    accept(Box::new);
                    accept(Main::box);
                    Supplier<Parent<String>> a = Box::new;
                    Supplier<Parent<String>> b = Main::box;
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn raw_method_reference_warnings_point_to_the_receiver_expression() {
    let source = r#"import java.util.function.Consumer;
class Raw<T> {
    void take(T t) {}
    static Raw field;
    static Raw give() { return null; }
    void run(Raw r) {
        Consumer<String> a = new Raw()::take;
        Consumer<String> b = (r)::take;
        Consumer<String> c = Raw.field::take;
        Consumer<String> d = give()::take;
        Consumer<String> e = new Raw<String>()::take;
        Consumer<String> f = ((Raw)r)::take;
    }
}"#;
    compare_diagnostics("raw-reference-warning", &[("Raw.java", source)], &["-Xlint:all"]);
}

#[test]
fn raw_constructor_references_check_parameter_bounds() {
    compare_diagnostics(
        "mref-constructor-parameters",
        &[(
            "Main.java",
            r#"import java.util.function.Function;
            class Main {
                static class Box<T extends Number> { Box(T t) {} }
                static void box(Function<String, Box<?>> f) {}
                static void integerBox(Function<Object, Box<Integer>> f) {}
                void test() {
                    box(Box::new);
                    integerBox(Box::new);
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn static_references_reject_type_arguments_on_the_qualifier() {
    compare_diagnostics(
        "mref-parameterized-static",
        &[(
            "Ref.java",
            r#"import java.util.function.*;
import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class Ref<T> {
    static String read() { return ""; }
    static <U> U id(U x) { return x; }
    T value() { return null; }
    class Inner<U> { static void run() {} }
    class Leaf { static void run() {} }
    static void use(Function<String, String> f) {}
    static void over(Supplier<String> f) {}
    static void over(Function<String, String> f) {}
    void test() {
        Function<String, String> raw = Ref::<String>id;
        Function<Ref<String>, String> unbound = Ref<String>::value;
        Supplier<Ref<String>> ctor = Ref<String>::new;
        Runnable nested = Ref<String>.Leaf::run;
        Function<String, String> bad = Ref<?>::id;
        use(Ref<String>::<String>id);
        Runnable inner = Ref<String>.Inner<Integer>::run;
        Supplier<String> annotated = @A Ref<String>::read;
        over(Ref<@A String>::read);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn invalid_method_references_report_javac_reasons() {
    compare_diagnostics(
        "mref-invalid",
        &[(
            "demo/Main.java",
            r#"package demo;
            import java.util.function.*;
            class Main {
                interface I { void m(int i); }
                interface J { void m(Main rec, String s); }
                void m1(String s) { }
                void inst(int i) { }
                static void st(int i) { }
                <X extends Number> void gen(X x) { }
                static void g(Integer i, Number n) { }
                static void g(Number n, Integer i) { }
                void m3(Main rec, String s) { }
                static void m3(String s) { }
                static void m5(Main rec, String s) { }
                void m5(String s, int i) { }
                void test() {
                    I a = this::unknown;
                    I b = this::m1;
                    I c = Main::inst;
                    I d = this::st;
                    Consumer<String> e = this::gen;
                    BiConsumer<Integer, Integer> f = Main::g;
                    J h = Main::m3;
                    BiConsumer<Main, Object> k = Main::m5;
                    Runnable r = new Object() { }::nothing;
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn private_method_references_through_type_variables_follow_the_compiler_version() {
    compare_diagnostics(
        "mref-private-bound",
        &[(
            "Ref.java",
            r#"import java.util.function.*;
class Ref {
    private String value() { return ""; }
    private static String read() { return ""; }
    static void use(Supplier<String> f) {}
    static void use(Function<Ref, String> f) {}
    <T extends Ref> void test(T t, Supplier<? extends Ref> captured) {
        Function<T, String> unbound = T::value;
        Supplier<String> bound = t::value;
        Supplier<String> capture = captured.get()::value;
        Supplier<String> type = T::read;
        Function<T, String> concrete = Ref::value;
        Supplier<String> cast = ((Ref)t)::value;
        use(t::value);
        Supplier<String> staticThroughValue = t::read;
        Supplier<String> unboundWithoutReceiver = T::value;
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn method_references_in_arguments_follow_javac() {
    compare_diagnostics(
        "mref-arguments",
        &[(
            "demo/Main.java",
            r#"package demo;
            class Main {
                interface Sink { void put(String text); }
                interface BoundSink { void put(Main target, String text); }
                interface IntSam { void m(int i); }
                interface LongSam { void m(long l); }
                void both(String text) { }
                void both(Main target, String text) { }
                void mixed(String text) { }
                static void mixed(Main target, String text) { }
                static <X extends Number> void gen(X x) { }
                static void toSink(Sink s) { }
                static void toBound(BoundSink s) { }
                static void either(Sink s) { }
                static void either(BoundSink s) { }
                static void over(IntSam s) { }
                static void over(LongSam s) { }
                static void one(IntSam s) { }
                void test() {
                    toSink(Main::both);
                    toBound(Main::mixed);
                    either(Main::mixed);
                    toSink(Main::gen);
                    over(this::unknown);
                    one(this::unknown);
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn constructor_references_reject_abstract_types_and_enums() {
    compare_diagnostics(
        "mref-instantiation",
        &[(
            "demo/Main.java",
            r#"package demo;
            import java.util.function.*;
            class Main {
                static abstract class A { }
                interface I { }
                enum E { X }
                void test() {
                    Supplier<A> a = A::new;
                    Supplier<I> i = I::new;
                    Supplier<E> e = E::new;
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn primitive_method_reference_diagnostics() {
    compare_diagnostics(
        "mref-primitive",
        &[(
            "Main.java",
            r#"import java.util.function.*;
            class Main {
                static <T> T infer(Supplier<T> s) { return s.get(); }
                Object a = int::new;
                Object b = infer(byte::new);
                Function<String, Integer> c = short::<String>hashCode;
                IntFunction<int[]> d = int[]::new;
            }"#,
        )],
        &[],
    );
}

#[test]
fn inaccessible_method_references_report_access() {
    compare_diagnostics(
        "mref-access",
        &[
            (
                "p1/C.java",
                r#"package p1; public class C {
                    void m() {}
                    private static void p() {}
                    public static class Base { public void inherited() {} }
                    private static class Hidden extends Base {
                        public static void stat() {}
                        public <T extends Number> void generic(T t) {}
                        public void over(int i) {}
                        public void over(String s) {}
                    }
                    public static class Visible extends Hidden {}
                    public static Visible visible;
                    public static Hidden value;
                    public static Hidden[][] values;
                }"#,
            ),
            (
                "demo/Main.java",
                r#"package demo;
                class Main {
                    static void take(java.util.function.IntConsumer f) {}
                    void test(p1.C c) {
                        Runnable r = c::m;
                        Runnable valid = p1.C.visible::inherited;
                        Runnable inherited = p1.C.value::inherited;
                        java.util.function.Consumer<Integer> generic = p1.C.value::generic;
                        Runnable stat = p1.C.value::stat;
                        java.util.function.Supplier<Object> clone = p1.C.values::clone;
                        take(p1.C.value::over);
                    }
                }"#,
            ),
        ],
        &[],
    );
}

#[test]
fn array_and_inner_class_constructor_references_report_javac_errors() {
    compare_diagnostics(
        "mref-constructors",
        &[(
            "demo/Main.java",
            r#"package demo;
            import java.util.function.*;
            class Main {
                class Inner { Inner(String s) { } }
                interface None<X> { X make(); }
                interface Two<X> { X make(int a, int b); }
                interface Text<X> { X make(String s); }
                static void take(None<int[]> f) { }
                static void test() {
                    None<int[]> a = int[]::new;
                    Two<int[]> b = int[]::new;
                    Text<int[]> c = int[]::new;
                    IntFunction<Integer> d = int[]::new;
                    take(int[]::new);
                    Function<String, Inner> e = Inner::new;
                    Consumer<String> f = Inner::new;
                    java.util.List.of("x").forEach(Inner::new);
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn inner_constructor_references_before_super_use_an_initialized_receiver() {
    compare_diagnostics(
        "mref-before-super",
        &[(
            "Main.java",
            r#"import java.util.function.Supplier;
            class Base { Base(Supplier<?> s) {} Base(java.util.function.IntFunction<?> f) {} }
            class Main extends Base {
                class Own {}
                Main() { super(Own::new); }
                Main(int n) { this(Own::new); }
                Main(long n) { super((java.util.function.IntFunction<?>) Own::new); }
                Main(Supplier<?> s) { super(s); }
            }"#,
        )],
        &[],
    );
    let output = compare_program(
        "mref-before-super-enclosing",
        r#"package demo;
        import java.util.function.IntFunction;
        public class Main {
            class Inner { final int n; Inner(int n) { this.n = n; } }
            static class Base {
                final Inner value;
                Base(IntFunction<Inner> f) { value = f.apply(7); }
            }
            class Child extends Base { Child() { super(Inner::new); } }
            public static void main(String[] args) throws Exception {
                System.out.println(new Main().new Child().value.n);
                try {
                    Child.class.getDeclaredConstructor(Main.class).newInstance((Main)null);
                } catch (java.lang.reflect.InvocationTargetException e) {
                    System.out.println(e.getCause().getClass().getSimpleName());
                }
            }
        }"#,
    );
    assert_eq!(
        output,
        if common::javac_major() >= 24 {
            &b"7\n"[..]
        } else {
            b"7\nNullPointerException\n"
        }
    );
}

#[test]
fn inexact_method_references_do_not_pick_overloads() {
    compare_diagnostics(
        "mref-inexact-overloads",
        &[(
            "demo/Main.java",
            r#"package demo;
            class Main {
                interface S1 { void m(String s); }
                interface S2 { void m(Integer i); }
                interface S3 { void m(Object o); }
                static <X extends Number> void m(X x) { }
                static void k(Integer i) { }
                static void k(String s) { }
                static void g(S1 s) { }
                static void g(S2 s) { }
                static void g(S3 s) { }
                static void h(S1 s) { }
                static void h(S2 s) { }
                interface Action<T> { void run(T t); }
                interface Function<T> { Number run(T t); }
                static <T extends Number> void use(Action<T> a) { }
                static <T extends Number> void use(Function<T> f) { }
                static <T> void apply(Function<T> f, int n) { }
                static <T> void apply(Action<T> a, int n) { }
                static <T> void pick(Action<T> a, int n) { }
                static <T> void pick(Function<T> f, String n) { }
                static class Box<T> { T get() { return null; } }
                interface Narrow { Integer get(Box<Integer> b); }
                interface Wide { Object get(Box<Integer> b); }
                static void read(Narrow f) { }
                static void read(Wide f) { }
                void put(Object o) { }
                void put(String s) { }
                void collect(Integer... values) { }
                void test() {
                    g(Main::m);
                    h(Main::k);
                    use(Main::k);
                    use(this::collect);
                    this.<Integer>use(this::collect);
                    apply(this::put, 1);
                    pick(this::put, 1);
                    read(Box::get);
                    read(Box<Integer>::get);
                }
            }"#,
        )],
        &[],
    );
}

const BASE: &str = r#"package pkg;
public class Base {
    protected String greet(String s) { return "hello " + s; }
    protected static String shout(String s) { return s.toUpperCase(); }
}
"#;

const HIDDEN: &str = r#"package pkg;
class Hidden {
    public static String m() { return "hidden"; }
}
"#;

const VISIBLE: &str = r#"package pkg;
public class Visible extends Hidden {}
"#;

#[test]
fn converted_method_references_match_javacs_lambdas() {
    compare_class_files(
        "mref-converted",
        &[
            ("pkg/Base.java", BASE),
            ("pkg/Hidden.java", HIDDEN),
            ("pkg/Visible.java", VISIBLE),
            (
                "demo/Main.java",
                r#"package demo;
import java.util.function.*;

public class Main extends pkg.Base {
    static class Parent { String name(int i) { return "parent" + i; } }
    static class Child extends Parent {
        String name(int i) { return "child"; }
        IntFunction<String> parent() { return super::name; }
    }
    class Inner {
        final int value;
        Inner(int value) { this.value = value; }
    }

    String run(int extra) {
        Function<String, String> greet = this::greet;
        UnaryOperator<String> shout = Main::shout;
        Supplier<String> hidden = pkg.Visible::m;
        IntFunction<Inner> inner = Inner::new;
        class Local {
            final int sum;
            Local(int x) { sum = x + extra; }
        }
        IntFunction<Local> local = Local::new;
        String text = greet.apply("you") + shout.apply("x") + hidden.get();
        return text + inner.apply(4).value + local.apply(5).sum + new Child().parent().apply(6);
    }

    public static void main(String[] args) {
        System.out.println(new Main().run(1));
    }
}
"#,
            ),
        ],
        &["demo.Main", "demo.Main$Child", "demo.Main$1Local"],
    );
}

#[test]
fn signature_polymorphic_references_use_the_function_descriptor() {
    compare_class_files(
        "mref-polymorphic",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.lang.invoke.*;
import java.util.*;

public class Main {
    interface Replace { Object apply(String s, char a, char b) throws Throwable; }
    interface Add { void apply(List<String> l, int i, Object v) throws Throwable; }
    interface Get { int get(int[] array, int i) throws Throwable; }

    public static void main(String[] args) throws Throwable {
        MethodType replaceType = MethodType.methodType(String.class, char.class, char.class);
        MethodHandle replace = MethodHandles.lookup().findVirtual(String.class, "replace", replaceType);
        MethodType addType = MethodType.methodType(void.class, int.class, Object.class);
        MethodHandle add = MethodHandles.lookup().findVirtual(List.class, "add", addType);
        VarHandle element = MethodHandles.arrayElementVarHandle(int[].class);
        Replace r = replace::invoke;
        Add a = add::invokeExact;
        Get g = element::get;
        List<String> list = new ArrayList<>();
        a.apply(list, 0, "x");
        System.out.println(r.apply("puppy", 'p', 't'));
        System.out.println(((Replace) replace::invoke).apply("aa", 'a', 'b'));
        System.out.println(list);
        System.out.println(g.get(new int[] {7, 8}, 1));
    }
}
"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn generic_varargs_adapters_use_the_instantiated_array_type() {
    compare_class_files(
        "mref-generic-varargs",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.function.*;

public class Main {
    static class Box<T> { T[] last; @SafeVarargs final void add(T... xs) { last = xs; } }
    static class Gen<T> { T[] xs; @SafeVarargs Gen(T... xs) { this.xs = xs; } }
    @SafeVarargs static <T> T[] array(T... xs) { return xs; }

    public static void main(String[] args) {
        Box<String> box = new Box<>();
        Consumer<String> add = box::add;
        add.accept("x");
        Function<String, Gen<String>> gen = Gen::new;
        Function<String, String[]> array = Main::array;
        String[] made = array.apply("z");
        System.out.println(box.last.getClass().getSimpleName() + gen.apply("y").xs.length + made[0]);
    }
}
"#,
        )],
        &["demo.Main"],
    );
}

#[test]
fn private_members_of_other_classes_become_lambdas_before_release_15() {
    let w = Workspace::new("mref-release-14");
    let file = w.0.join("Main.java");
    fs::write(
        &file,
        r#"package demo;
import java.util.function.*;

public class Main {
    private String name() { return "main"; }
    private static String shout(String s) { return s.toUpperCase(); }
    static class Nested {
        private int value() { return 4; }
        String run(Main main) {
            Supplier<String> own = main::name;
            UnaryOperator<String> other = Main::shout;
            return own.get() + other.apply("x");
        }
    }

    public static void main(String[] args) {
        IntSupplier nested = new Nested()::value;
        System.out.println(new Nested().run(new Main()) + nested.getAsInt());
    }
}
"#,
    )
    .unwrap();
    let compile = |mut compiler: std::process::Command, out: &str| {
        success(
            compiler
                .args(["--release", "14", "-d"])
                .arg(w.0.join(out))
                .arg(&file),
        );
        w.0.join(out)
    };
    let reference = compile(jdk("javac"), "reference");
    let ours = compile(ravac(), "ours");
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    for class in ["demo.Main", "demo.Main$Nested"] {
        assert_eq!(javap(&ours, class), javap(&reference, class), "{class}");
    }
}

#[test]
fn yield_is_a_member_name_in_calls_and_method_references() {
    let output = compare_program(
        "mref-yield",
        r#"package demo;
        import java.util.function.Supplier;
        public class Main {
            static int x, yield = 42;
            String yield() { return "method"; }
            static String pick(Runnable r) { r.run(); return "void"; }
            static String pick(Supplier<?> s) { return s.get().toString(); }
            public static void main(String[] args) {
                Main m = new Main();
                System.out.println(Main.yield);
                System.out.println(pick(Thread::yield));
                System.out.println(pick(m::yield));
                System.out.println(pick(() -> m.yield()));
                System.out.println(pick(() -> { m.yield(); }));
                System.out.println(pick(() -> { return m.yield(); }));
            }
        }"#,
    );
    assert_eq!(output, b"42\nvoid\nmethod\nmethod\nvoid\nmethod\n");
    compare_diagnostics(
        "mref-void-yield-value",
        &[(
            "T.java",
            "class T { java.util.function.Supplier<Void> s = Thread::yield; }",
        )],
        &[],
    );
}

#[test]
fn parenthesized_type_references_keep_their_target_type() {
    let output = compare_program(
        "mref-parenthesized-type",
        r#"package demo;
        import java.util.*;
        import java.util.function.*;
        public class Main {
            public static void main(String[] args) {
                IntFunction<String[]> strings = (String[]::new);
                IntFunction<int[][]> numbers = ((int[][]::new));
                IntFunction<List<?>[]> lists = (List<?>[]::new);
                ToIntFunction<List<String>> size = (List<String>::size);
                System.out.println(strings.apply(2).length + numbers.apply(3).length
                    + lists.apply(4).length + size.applyAsInt(List.of("x")));
            }
        }"#,
    );
    assert_eq!(output, b"10\n");
    compare_diagnostics(
        "mref-parenthesized-eof",
        &[("T.java", "class T { Object f = (int[]::new")],
        &[],
    );
}

#[test]
fn casts_apply_to_primitive_class_literals_and_array_constructor_references() {
    let output = compare_program(
        "cast-primitive-primary",
        r#"package demo;
        import java.util.function.*;
        public class Main {
            static String name(Object o) { return o.toString(); }
            public static void main(String[] args) {
                Object a = (Object) int.class;
                Object b = (Object) boolean[].class;
                Object c = (Object) void.class;
                Object d = (java.util.function.IntFunction) int[]::new;
                IntFunction<long[][]> e = (IntFunction<long[][]>) long[][]::new;
                Object f = (IntFunction<?> & java.io.Serializable) char[]::new;
                System.out.println(a + " " + b + " " + c + " " + name((Object) double.class));
                System.out.println(((IntFunction<?>) d).apply(3).getClass().getSimpleName()
                    + e.apply(2).length + (f instanceof java.io.Serializable));
            }
        }"#,
    );
    assert_eq!(
        output,
        b"int class [Z void double\nint[]2true\n"
    );
}

#[test]
fn constructor_references_require_a_type_and_reifiable_arrays() {
    compare_diagnostics(
        "mref-constructor-qualifiers",
        &[(
            "Main.java",
            r#"import java.util.*;
        import java.util.function.*;
        class Main<T> {
            static void take(Object o) {}
            static void f(Supplier<?> s) {}
            static void f(IntFunction<?> s) {}
            void test(int[] a) {
                IntFunction<?> valid = List<?>[][]::new;
                IntFunction<?> unbounded = List<? extends Object>[]::new;
                f(1L::new);
                f(List<String>[][]::new);
                take(T[]::new);
                Supplier<?> indexed = a[0]::new;
                Object literal = String.class::new;
                Object call = a.clone()::new;
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn erroneous_reference_receivers_are_reported_before_overload_selection() {
    compare_diagnostics(
        "mref-receiver-recovery",
        &[(
            "Ref.java",
            r#"import java.util.function.Consumer;
class Ref {
    static void use(Runnable action) {}
    static void use(Consumer<String> action) {}
    Runnable field = Missing::run;
    void test(boolean condition) {
        Runnable a = java.util.Unknown::run;
        Runnable b = 3L::run;
        Consumer<String> c = null::<String>run;
        use((condition ? left : right)::run);
        use(absent::run);
        use(this.unknown::run);
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn conditional_reference_errors_follow_the_enclosing_result() {
    let source = r#"import java.util.function.*;
class C {
    int number(int value) { return value; }
    String text() { return ""; }
    int ok() { return 1; }
    void check(boolean b, int i) {
        IntSupplier a = b ? this::number : this::ok;
        IntSupplier c = b ? (b ? this::text : this::ok) : this::number;
        IntSupplier d = b ? this::missing : this::number;
        IntSupplier e = b ? switch (i) { default -> this::number; } : this::text;
        IntSupplier f = switch (i) { default -> b ? this::number : this::text; };
        Supplier<IntSupplier> g = () -> b ? this::number : this::text;
        IntSupplier h = b ? (IntSupplier)this::text : this::ok;
        IntSupplier array = b ? String[]::new : this::ok;
        Object cast = switch (i) { default -> (IntSupplier)this::text; };
        Supplier<IntSupplier> nested = b ? () -> this::number : () -> this::ok;
    }
}"#;
    compare_diagnostics("conditional-reference-results", &[("C.java", source)], &[]);
}

#[test]
fn wildcard_targets_allow_the_bound_of_a_thrown_type_variable() {
    let output = compare_program(
        "mref-wildcard-throws",
        r#"package demo;
        public class Main {
            interface Consumer<T, E extends Throwable> { void accept(T t) throws E; }
            interface Runner<E extends Throwable> { void run() throws E; }
            interface Checked<E extends Exception> { void run() throws E; }
            static void fail() throws java.io.IOException { throw new java.io.IOException("io"); }
            static void use(Runner<? extends Throwable> r, Consumer<Throwable, ? extends Throwable> h)
                    throws Throwable {
                try { r.run(); } catch (Throwable t) { h.accept(t); }
            }
            public static void main(String[] args) throws Throwable {
                Runner<? extends Throwable> action = Main::fail;
                Consumer<Throwable, ? extends Throwable> handler = t -> System.out.println(t.getMessage());
                use(action::run, handler != null ? handler::accept : null);
                Runner<?> any = () -> { throw new Exception("lambda"); };
                use(any, handler::accept);
                Checked<? super java.io.IOException> io = Main::fail;
                use(io::run, handler::accept);
            }
        }"#,
    );
    assert_eq!(output, b"io\nlambda\nio\n");
}

#[test]
fn wildcard_targets_still_reject_checked_exceptions_outside_the_bound() {
    compare_diagnostics(
        "mref-wildcard-throws-error",
        &[(
            "Main.java",
            r#"class Main {
                interface Checked<E extends Exception> { void run() throws E; }
                static void fail() throws java.io.IOException {}
                void test() {
                    Checked<? extends RuntimeException> a = Main::fail;
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn constructor_and_explicit_generic_references_infer_from_the_collector() {
    let output = compare_program(
        "mref-self-bounded-constructor-explicit-generic",
        r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
public class Main {
    enum Color { RED, GREEN }
    static final class Acc<E extends Enum<E>> {
        EnumSet<E> set;
        void add(E e) { if (set == null) set = EnumSet.of(e); else set.add(e); }
        Acc<E> combine(Acc<E> o) { if (o.set != null) o.set.forEach(this::add); return this; }
        Set<E> toSet() { return set == null ? Set.of() : set; }
    }
    static <E extends Enum<E>> Collector<E, Acc<E>, Set<E>> toEnumSet() {
        return Collector.of(Acc::new, Acc::add, Acc::combine, Acc::toSet);
    }
    static final class Pairs<K, V> {
        final List<String> items = new ArrayList<>();
        static <K, V> Builder<K, V> builder() { return new Builder<>(); }
        static final class Builder<K, V> {
            final Pairs<K, V> pairs = new Pairs<>();
            Builder<K, V> put(K k, V v) { pairs.items.add(k + "=" + v); return this; }
            Builder<K, V> combine(Builder<K, V> o) { pairs.items.addAll(o.pairs.items); return this; }
            Pairs<K, V> build() { return pairs; }
        }
    }
    static <T, K, V> Collector<T, ?, Pairs<K, V>> toPairs(
            Function<? super T, ? extends K> k, Function<? super T, ? extends V> v) {
        return Collector.of(
            Pairs::<K, V>builder,
            (b, t) -> b.put(k.apply(t), v.apply(t)),
            Pairs.Builder::combine,
            Pairs.Builder::build);
    }
    public static void main(String[] args) {
        Supplier<Acc<Color>> s = Acc::new;
        Acc<Color> acc = s.get();
        acc.add(Color.GREEN);
        System.out.println(acc.toSet());
        System.out.println(Stream.of(Color.GREEN, Color.RED).collect(toEnumSet()));
        Pairs<String, Integer> p = Stream.of("a", "bb").collect(toPairs(x -> x, String::length));
        System.out.println(p.items);
    }
}"#,
    );
    assert_eq!(output, b"[GREEN]\n[RED, GREEN]\n[a=1, bb=2]\n");
}

#[test]
fn reference_parameters_are_captured_for_lookup_and_inference() {
    let output = compare_program(
        "mref-captured-parameters",
        r#"package demo;
import java.lang.reflect.Constructor;
import java.util.*;
import java.util.function.*;
public class Main {
    interface Resolver { <T> T resolve(Class<T> type); }
    interface Registrar {}
    static class A implements Registrar {}
    static <T> T instantiate(Class<T> c) {
        try { return c.getDeclaredConstructor().newInstance(); } catch (Exception e) { throw new RuntimeException(e); }
    }
    static <T> T instantiate(Class<?> c, Class<T> to) { return null; }
    static <T> T instantiate(Constructor<T> c, Object... args) { return null; }
    public static void main(String[] args) {
        Resolver r = new Resolver() { public <T> T resolve(Class<T> t) { return null; } };
        Function<Class<?>, Object> f = r::resolve;
        Object[] resolved = Arrays.stream(new Class<?>[] { String.class, Integer.class }).map(r::resolve).toArray();
        Map<Class<? extends Registrar>, Registrar> registrars = new LinkedHashMap<>();
        Set.<Class<? extends Registrar>>of(A.class).forEach(c -> registrars.computeIfAbsent(c, Main::instantiate));
        Function<Class<? extends Registrar>, Registrar> g = Main::instantiate;
        System.out.println(f.apply(String.class) + " " + resolved.length + " " + registrars.size() + " " + g.apply(A.class).getClass().getSimpleName());
    }
}"#,
    );
    assert_eq!(output, b"null 2 1 A\n");
}

#[test]
fn loaded_generic_references_do_not_bound_inputs_by_erased_parameters() {
    let output = compare_program(
        "mref-loaded-generic-inputs",
        r#"package demo;
import java.util.*;
import java.util.AbstractMap.SimpleImmutableEntry;
import java.util.Map.Entry;
import java.util.stream.*;
public class Main {
    static Set<Entry<String, List<String>>> copy(Set<Entry<String, List<String>>> entries) {
        return entries.stream().map(SimpleImmutableEntry::new)
            .collect(Collectors.collectingAndThen(Collectors.toCollection(LinkedHashSet::new), Collections::unmodifiableSet));
    }
    public static void main(String[] args) {
        Set<CharSequence> names = Stream.of("a", "b")
            .collect(Collectors.collectingAndThen(Collectors.toCollection(LinkedHashSet::new), Collections::unmodifiableSet));
        System.out.println(names + " " + copy(Set.of(Map.entry("k", List.of("v")))));
    }
}"#,
    );
    assert_eq!(output, b"[a, b] [k=[v]]\n");
}

#[test]
fn generic_variable_arity_references_bind_the_element_type() {
    let output = compare_program(
        "mref-generic-varargs-flatmap",
        r#"package demo;
import java.util.*;
import java.util.stream.*;
public class Main {
    public static void main(String[] args) {
        List<String> out = new ArrayList<>();
        Stream.of(new String[] {"a", "bb"}, new String[] {"ccc"})
            .flatMap(Stream::of)
            .filter(s -> s.length() > 1)
            .forEach(out::add);
        System.out.println(out);
    }
}"#,
    );
    assert_eq!(output, b"[bb, ccc]\n");
}

#[test]
fn uninstantiable_constructor_references_are_erroneous_arguments() {
    compare_diagnostics(
        "uninstantiable-constructor-reference-arguments",
        &[(
            "X.java",
            r#"import java.util.*;
import java.util.function.Supplier;
public class X {
    public static <T, Y extends Collection<T>> Y foo(Supplier<Y> y) { return null; }
    public static void main(String[] args) {
        Set<String> w = foo(Set::new);
        Object o = foo(Set::new);
    }
}"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn inaccessible_protected_method_references_are_not_exact() {
    compare_diagnostics(
        "reference-inaccessible-protected-inexact",
        &[
            (
                "lib/Sup.java",
                r#"package lib;
public abstract class Sup {
    protected void m(String s) throws Exception {}
}"#,
            ),
            (
                "impl/X.java",
                r#"package impl;
public class X extends lib.Sup {
    interface TC<T> { void accept(T t) throws Exception; }
    interface TC2<A, B> { void accept(A a, B b) throws Exception; }
    static <T> TC<T> wrap(TC<T> c) { return c; }
    static <A, B> TC2<A, B> wrap2(TC2<A, B> c) { return c; }
    void run(Other y) {
        wrap(y::m).hashCode();
        wrap2(lib.Sup::m).hashCode();
    }
}
class Other extends lib.Sup {}"#,
            ),
        ],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn raw_first_parameters_are_unbound_receivers_of_parameterized_types() {
    let output = compare_program(
        "reference-raw-unbound-receiver",
        r#"package demo;
import java.util.List;
class Main {
    interface J { int f(List l); }
    public static void main(String[] args) {
        J j = List<String>::size;
        System.out.println(j.f(List.of(1, 2)));
    }
}"#,
    );
    assert_eq!(output, b"2\n");
}

#[test]
fn narrowing_reference_returns_are_inconvertible_types() {
    compare_diagnostics(
        "mref-narrowing-return",
        &[(
            "X.java",
            r#"interface I { int foo(); }
            interface J { Integer foo(); }
            public class X {
                public long foo() { return 0; }
                static void goo(I i) {}
                static void goo(J j) {}
                static void hoo(I i) {}
                void test() {
                    goo(new X()::foo);
                    hoo(new X()::foo);
                    I i = new X()::foo;
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn failed_partially_inferred_arguments_fail_the_enclosing_call() {
    compare_diagnostics(
        "partial-argument-failure",
        &[(
            "TypeInferenceError.java",
            r#"import java.util.*;
            import java.util.function.*;
            import java.util.stream.*;
            public class TypeInferenceError {
                void test() {
                    Optional<Stream<Object>> s = Optional.empty();
                    map(s, Stream::count);
                    assertThat(map(s, Stream::count));
                }
                private <T> OptionalInt map(Optional<T> o, ToIntFunction<T> mapper) {
                    return OptionalInt.empty();
                }
                private void assertThat(OptionalInt o) {}
            }"#,
        )],
        &[],
    );
}

#[test]
fn varargs_constructor_references_infer_class_arguments() {
    let output = compare_program(
        "reference-varargs-diamond",
        r#"package demo;
import java.util.*;
class Main {
    static class S<T> {
        final List<T> items;
        @SafeVarargs
        S(T... items) { this.items = Arrays.asList(items); }
    }
    public static void main(String[] args) {
        List<S<String>> out = new ArrayList<>();
        List.of("a", "b").stream().map(S::new).forEach(out::add);
        for (S<String> s : out) System.out.println(s.items);
    }
}"#,
    );
    assert_eq!(output, b"[a]\n[b]\n");
}

#[test]
fn parameterized_abstract_constructor_references_report_at_type_arguments() {
    compare_diagnostics(
        "abstract-constructor-reference-type-arguments",
        &[(
            "X.java",
            r#"import java.util.*;
            interface I { List<String> doit(); }
            class X {
               I i4 = List<String>::new;
               I i5 = List::new;
               I i6 = java.util.List<String>::new;
               I i7 = AbstractList<String>::new;
            }"#,
        )],
        &[],
    );
}

#[test]
fn failed_partially_inferred_arguments_of_generic_calls_report_at_the_enclosing_call() {
    compare_diagnostics(
        "partially-inferred-generic-enclosing",
        &[(
            "X.java",
            r#"import java.util.AbstractMap.SimpleEntry;
            public class X {
                static <K, V> SimpleEntry<K, V> e(K k, V v) { return null; }
                static void b(String s) { m(e(s, q -> 1)); }
                static <T> void m(T t) {}
                static void d(String s) { n(e(s, q -> 1)); }
                static void n(Object t) {}
            }"#,
        )],
        &[],
    );
}

#[test]
fn failed_returned_calls_fail_generic_enclosing_calls() {
    compare_diagnostics(
        "returned-partially-inferred-calls",
        &[(
            "X.java",
            r#"import java.util.AbstractMap.SimpleEntry;
            import java.util.function.Function;
            import java.util.stream.Stream;
            public class X {
                static <K, V> SimpleEntry<K,V> e(K k, V v) { return null; }
                static void c(Stream<String> st) { st.map(p -> e(p, q -> 1)); }
                static <R> void g(Function<String, R> fn) {}
                static void h() { g(p -> e(p, q -> 1)); }
                static void i() { g((String p) -> e(p, q -> 1)); }
                static void j() { Function<String, Object> fn = p -> e(p, q -> 1); }
                static void k() { g(p -> { return e(p, q -> 1); }); }
                static void m(Stream<String> st) { st.map(p -> new SimpleEntry<>(p, q -> 1)); }
            }"#,
        )],
        &[],
    );
}

#[test]
fn lifted_returned_diamond_failures_follow_lambda_body_errors() {
    compare_diagnostics(
        "returned-diamond-after-body-errors",
        &[(
            "X.java",
            r#"import java.nio.file.Path;
            import java.time.Instant;
            import java.util.AbstractMap.SimpleEntry;
            import java.util.HashMap;
            import java.util.stream.Stream;
            public class X {
                static void w(Stream<Path> s, HashMap<Path, SimpleEntry<byte[], Instant>> files, HashMap<Path, Path> map) {
                    s.map(p -> new SimpleEntry<>(map.get(p), p -> files.get(p)));
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn failed_returned_calls_make_non_generic_enclosing_calls_inapplicable() {
    compare_diagnostics(
        "returned-partially-inferred-calls-non-generic",
        &[(
            "Y.java",
            r#"import java.util.AbstractMap.SimpleEntry;
import java.util.function.Function;
public class Y {
    static <K, V> SimpleEntry<K,V> e(K k, V v) { return null; }
    void f(Function<String, Object> fn) {}
    void f2(Function<String, Object> fn, int x) {}
    void h(Y y) { y.f(p -> e(p, q -> 1)); this.f(p -> { return e(p, q -> 1); }); }
    void i() { f2(p -> new SimpleEntry<>(p, q -> 1), 1); }
    void j() { f(p -> e(p, 1)); f(p -> e(p, (Function<String, String>) q -> q)); }
}
"#,
        )],
        &[],
    );
}

#[test]
fn unbound_generic_method_infers_owner_from_receiver_and_result_from_target() {
    let output = compare_program(
        "mref-unbound-generic-owner",
        r#"package demo;
        import java.util.function.BiFunction;
        public class Main<E> {
            interface Species<S> {}
            <T> Main<T> cast(Species<E> s) { return new Main<>(); }
            static <A,B,C> C apply(A a, B b, BiFunction<A,B,C> f) { return f.apply(a, b); }
            public static void main(String[] args) {
                Main<String> receiver = new Main<>();
                Species<String> s = new Species<>() {};
                BiFunction<Main<String>, Species<String>, Main<Integer>> f = Main::cast;
                Main<String> x = apply(receiver, s, Main::cast);
                Main<? extends Number> y = apply(receiver, s, Main::cast);
                System.out.println(f.apply(receiver, s) != null && x != null && y != null);
            }
        }"#,
    );
    assert_eq!(output, b"true\n");
}

#[test]
fn unbound_generic_method_preserves_explicit_wildcard_qualifier() {
    compare_diagnostics(
        "mref-unbound-explicit-wildcard",
        &[(
            "Main.java",
            r#"import java.util.function.BiFunction;
            class Main<E> {
                <U> E get(U value) { return null; }
                BiFunction<Main<String>, Object, String> f = Main<?>::get;
            }"#,
        )],
        &[],
    );
}

#[test]
fn explicit_unbound_qualifier_controls_method_lookup() {
    compare_diagnostics(
        "mref-wildcard-parameter",
        &[(
            "Main.java",
            r#"import java.util.function.BiConsumer;
            class Main<E> {
                void put(E v) {}
                static BiConsumer<Main<String>, String> f = Main<?>::put;
            }"#,
        )],
        &[],
    );
    let output = compare_program(
        "mref-raw-parameter",
        r#"package demo;
        import java.util.function.BiFunction;
        class Main<E> {
            <U extends E> U echo(U u) { return u; }
            static <A,B,C> C apply(A a, B b, BiFunction<A,B,C> f) { return f.apply(a, b); }
            static String test(Main a, String b) { return apply(a, b, Main<String>::echo); }
            public static void main(String[] args) {
                System.out.println(test(new Main<>(), "value"));
            }
        }"#,
    );
    assert_eq!(output, b"value\n");
}

#[test]
fn unbound_overload_compares_the_lower_bound_of_the_captured_parameter() {
    let output = compare_program(
        "mref-capture-specificity",
        r#"package demo;
        import java.util.function.BiFunction;
        class Main<E> {
            Integer pick(E x) { return 42; }
            String pick(CharSequence x) { return "other"; }
            static class Child extends Main<Object> {}
            public static void main(String[] args) {
                BiFunction<Child, String, Integer> f = Main<? super String>::pick;
                BiFunction<Main<? super String>, String, Integer> g = Main::pick;
                System.out.println(f.apply(new Child(), "a") + g.apply(new Child(), "b"));
            }
        }"#,
    );
    assert_eq!(output, b"84\n");
}

#[test]
fn expanded_varargs_keep_captured_elements_during_specificity() {
    compare_diagnostics(
        "mref-capture-varargs",
        &[(
            "Main.java",
            r#"class Main<E> {
                Integer pick(E... xs) { return 1; }
                String pick(CharSequence... xs) { return ""; }
                static Object test(Main<?> o) { return o.pick(null, null); }
            }"#,
        )],
        &[],
    );
}

#[test]
fn unbound_signature_polymorphic_references_report_descriptor_arity() {
    compare_diagnostics(
        "mref-polymorphic-arity",
        &[(
            "Main.java",
            r#"import java.lang.invoke.*;
            class Main {
                interface Get { Object call(MethodHandle m) throws Throwable; }
                interface Set { void call(VarHandle h, long x); }
                Get g = MethodHandle::invokeExact;
                Set s = VarHandle::set;
                void accept(Get g) {}
                void test() { accept(MethodHandle::invoke); }
            }"#,
        )],
        &[],
    );
}

#[test]
fn raw_unbound_reference_reports_erased_parameters_but_captured_mismatch() {
    let errors = compare_diagnostics(
        "raw-unbound-reference",
        &[("Test.java", r#"import java.util.function.BiFunction;
class Test<T> {
    interface A<X> { Object m(A<? super X> other); }
    BiFunction<A<? super T>, A<? super T>, Object> raw = A::m;
    BiFunction<A<Integer>, A<String>, Object> typed = A<Integer>::m;
}
"#)],
        &[],
    );
    assert!(errors.contains("kindname.method, m, Test.A, Test.A<? super T>"));
    assert!(errors.contains("kindname.method, m, Test.A<? super java.lang.Integer>"));
    assert!(errors.contains("compiler.misc.type.captureof"));
}

#[test]
fn linked_reference_equalities_name_the_declared_lower_bound() {
    compare_diagnostics(
        "mref-linked-equalities",
        &[("Main.java", r#"import java.util.List;
import java.util.function.*;
class Main {
    static <S extends U, U> List<S> f(List<S> a, List<U> b) { return a; }
    <U, S extends U> List<S> g(List<U> a, List<S> b) { return b; }
    static <S extends U, U extends Number> void bounded(List<S> a, List<U> b) {}
    <T> void test(List<String> s, List<Integer> i, List<Number> n) {
        BinaryOperator<List<? super T>> captures = Main::f;
        BiFunction<List<Integer>, List<String>, Object> bound = this::g;
        BiFunction<List<Integer>, List<Number>, Object> valid = Main::f;
        f(s, i);
        bounded(s, n);
    }
}"#)],
        &[],
    );
}

#[test]
fn plain_method_reference_errors_show_descriptor_and_capture_origins() {
    let source = r#"import java.util.function.*;
interface Join<T> {
    default Join<T> next(Join<? super T> other) { return this; }
    static <U> Join<U> pair(Join<U> a, Join<? super U> b) { return a; }
    static <S extends U, U> Join<S> link(Join<S> a, Join<U> b) { return a; }
    static <S> void fixed(Join<S> a, Join<String> b) {}
    static <S> void both(Join<S> a, Join<S> b) {}
    static <U extends Number> void lower(Join<? super U> a) {}
}
class Plain {
    <T extends P, P> void test() {
        BinaryOperator<Consumer<? super T>> a = Consumer::andThen;
        BinaryOperator<Join<? super T>> b = Join::next;
        BinaryOperator<Join<? super T>> c = Join::pair;
        BinaryOperator<Join<? super T>> d = Join::link;
        BinaryOperator<Join<T>> ok = Join::link;
        BiConsumer<Join<Integer>, Join<String>> raw = Join::next;
        BiConsumer<Join<Integer>, Join<String>> typed = Join<Integer>::next;
        BiConsumer<Join<Integer>, Join<?>> fixed = Join::fixed;
        BiConsumer<Join<Integer>, String> wrong = Join::both;
        Consumer<Join<? extends T>> bounds = Join::lower;
    }
}"#;
    compare_plain_reference_errors("mref-descriptor-captures", source);
}

#[test]
fn implicit_lambda_reference_failure_is_reported_at_the_generic_call() {
    let source = r#"import java.util.function.*;
class Holder<T> {
    <U> void apply(Function<T, Consumer<U>> fn) {}
}
class Box<U> {
    void set(String value) {}
    void accept(U value) {}
}
class Item {
    <U> void capture(Function<Box<?>, Consumer<U>> fn) {}
    <U extends Comparable<U>> void bound(Function<Box<U>, Consumer<Integer>> fn) {}
    <U extends Comparable<U>> void fresh(Function<Box<String>, Consumer<U>> fn) {}
    <U> void assign(Function<Box<U>, Consumer<U>> fn) {}
    void set(String value) {}
    static void label(String value) {}
    void all(Object value) {}
    void test() {
        new Holder<Item>().apply(item -> item::set);
        new Holder<Item>().apply(item -> { return item::set; });
        new Holder<Item>().apply(item -> Item::label);
        new Holder<Item>().apply(item -> item::all);
        new Holder<Item>().apply((Item item) -> item::set);
        assign(item -> item::set);
        capture(item -> item::accept);
        fresh(item -> item::set);
        bound(item -> item::accept);
    }
}"#;
    compare_diagnostics("mref-lambda-inference", &[("Plain.java", source)], &[]);
    compare_plain_reference_errors("mref-lambda-inference", source);
}

const RAW_INNER: &str = r#"import java.util.*;
import java.util.function.*;
class Main {
    static class X<A> {
        class J { A a; J(A a) { this.a = a; } J(A a, List<A> l) { } A get() { return a; } }
        class K<B> { <T> K(A a, T t) { } }
    }
    static class Typed extends X<String> { }
"#;

#[test]
fn constructor_references_to_raw_inner_classes_are_raw() {
    let source = format!(r#"package demo;
{}
    static class S extends X {{
        Function<Object, J> inherited = J::new;
        Function<Integer, X.J> raw = X.J::new;
        BiFunction<Integer, List<Integer>, J> list = J::new;
        IntFunction<J[]> array = J[]::new;
        BiFunction<Integer, Integer, K> generic = K::new;
    }}
    static class P extends X<String> {{
        Function<String, J> inherited = J::new;
        Function<Integer, X.J> raw = X.J::new;
        Function<J, String> get = J::get;
    }}
    public static void main(String[] args) {{
        S s = new S();
        P p = new P();
        System.out.println(s.inherited.apply(1).get() + " " + s.raw.apply(2).get() + s.array.apply(3).length
            + p.raw.apply(4).get() + p.get.apply(p.inherited.apply("5")) + s.list.apply(1, null).a
            + s.generic.apply(1, 2).getClass());
    }}
}}"#, RAW_INNER.replace("class Main", "public class Main"));
    compare_program("mref-raw-inner", &source);
    for member in [
        "static class S extends X { Function<Object, J> f = J::new; BiFunction<Integer, Integer, K> g = K::new; }",
        "static class S extends X { Function<Object, J> f = J::<Integer>new; }",
        "static class S extends X<String> { Function<Integer, J> f = J::new; }",
        "static class S extends X { Function<Integer, Typed.J> f = Typed.J::new; }",
    ] {
        let source = format!("{RAW_INNER}{member}\n}}");
        compare_diagnostics("mref-raw-inner-diagnostics", &[("Main.java", &source)], &["-Xlint:unchecked"]);
    }
}

fn compare_plain_reference_errors(name: &str, source: &str) {
    let workspace = Workspace::new(name);
    fs::write(workspace.0.join("Plain.java"), source).unwrap();
    for flags in [&[][..], &["-Xdiags:verbose"]] {
        let run = |mut compiler: std::process::Command| {
            let output = compiler.current_dir(&workspace.0).args(flags)
                .arg("Plain.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(run(ravac()), run(jdk("javac")));
    }
}
