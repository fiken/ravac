mod common;

use common::{Workspace, compare_diagnostics, compare_instructions, compare_program, execute, jdk, ravac, success};
use std::{fs, process::Command};

#[test]
fn poly_branches_keep_inferred_functional_intersections() {
    let output = compare_program(
        "inferred-functional-intersections",
        r#"package demo;
import java.io.Serializable;
public class Main {
    interface F<T> { T apply(T s); }
    interface Marker {}
    static boolean marker(Object x) { return x instanceof Marker && x instanceof Serializable; }
    static <T extends F<String> & Marker & Serializable> String use(T f) {
        return marker(f) + f.apply("ab");
    }
    static <T extends Marker & F<String> & Serializable> String reverse(T f) {
        return marker(f) + f.apply("bc");
    }
    static void run(int key) {
        System.out.println(use(key == 0 ? s -> s + "L" : String::toUpperCase));
        System.out.println(reverse(switch (key) { case 0 -> String::toUpperCase; default -> s -> s + "R"; }));
    }
    public static void main(String[] a) { run(0); run(1); }
}"#,
    );
    assert_eq!(output, b"trueabL\ntrueBC\ntrueAB\ntruebcR\n");
}

#[test]
fn lambdas_in_super_arguments_capture_the_enclosing_instance() {
    let output = compare_program(
        "lambda-super-outer",
        r#"package demo;
        import java.util.function.*;
        public class Main {
            String name = "outer";
            class Base {
                Base(Supplier<String> s) { System.out.println(s.get()); }
            }
            class Direct extends Base {
                Direct() { super(() -> name); }
            }
            class Nested extends Base {
                Nested(int n) { super(() -> ((Supplier<String>) () -> name + n).get()); }
            }
            class Locals extends Base {
                Locals(int n, String s) { super(() -> s + name + n); }
            }
            public static void main(String[] args) {
                Main m = new Main();
                m.new Direct();
                m.new Nested(2);
                m.new Locals(3, "x");
            }
        }"#,
    );
    assert_eq!(output, b"outer\nouter2\nxouter3\n");
}

#[test]
fn constructor_lambdas_capture_each_lexical_receiver_in_first_use_order() {
    let output = compare_program(
        "lambda-super-receivers",
        r#"package demo;
        import java.util.function.IntSupplier;
        public class Main {
            int first = 5;
            class Middle {
                int second = 7;
                class Deep {
                    Deep(IntSupplier f) {System.out.println(f.getAsInt());}
                    Deep() { this(() -> read(() -> read(() -> second) + first)); }
                    static int read(IntSupplier f) {return f.getAsInt();}
                }
                class Inner {
                    Inner(IntSupplier cb) { System.out.println(cb.getAsInt()); }
                    Inner(int n) { this(() -> n + Middle.this.second + first + second); }
                    Inner(long n) { this(() -> first); }
                    Inner(short n) { this(() -> { int first = 1; return first; }); }
                }
            }
            public static void main(String[] args) {
                Main root = new Main();
                Middle middle = root.new Middle();
                middle.new Inner(3);
                middle.new Inner(0L);
                middle.new Inner((short) 1);
                middle.new Deep();
                java.util.Arrays.stream(Middle.Inner.class.getDeclaredMethods())
                    .sorted(java.util.Comparator.comparing(java.lang.reflect.Method::getName))
                    .forEach(m -> System.out.println(java.util.Arrays.toString(m.getParameterTypes())));
            }
        }"#,
    );
    assert_eq!(
        String::from_utf8(output).unwrap(),
        if common::javac_major() >= 24 {
            "22\n5\n1\n12\n[int, class demo.Main$Middle]\n[class demo.Main$Middle]\n[]\n"
        } else {
            "22\n5\n1\n12\n[int, class demo.Main$Middle, class demo.Main]\n[class demo.Main]\n[]\n"
        }
    );
}

#[test]
fn merged_abstract_methods_take_the_subsignature_and_specific_return() {
    let output = compare_program(
        "lambda-sam-merge",
        r#"package demo;
        import java.util.*;
        public class Main {
            interface RawResult { Iterable convert(List<String> input); }
            interface RawInput { Iterable<String> convert(List input); }
            interface Merged extends RawResult, RawInput {}
            interface P<T> extends java.util.function.Predicate<T> {
                boolean apply(T t);
                default boolean test(T t) { return apply(t); }
            }
            static Iterable<String> run(Merged fn, List l) { return fn.convert(l); }
            static <T> boolean check(P<? super T> p, T t) { return p.apply(t); }
            public static void main(String[] args) {
                Merged fn = (List list) -> new ArrayList<String>(list);
                java.util.function.Predicate<String> q = s -> s.isEmpty();
                System.out.println(fn.convert(List.of("a")) + " " + run(l -> List.of("b"), null)
                    + " " + check(q::test, ""));
            }
        }"#,
    );
    assert_eq!(output, b"[a] [b] true\n");
}

#[test]
fn lambdas_and_method_references_without_target_match_javac() {
    compare_diagnostics(
        "lambda-unexpected",
        &[(
            "Main.java",
            r#"class Main {
    interface SAM { int m(int a, int b); }
    void test(Object x) {}
    static boolean t() { return true; }
    void v() {}
    void run(boolean b, Main q) {
        test((int x) -> { } + (int x) -> { });
        boolean i = (int x) -> { } instanceof Object;
        (b ? "" : () -> { return null; }).toString();
        SAM s = (SAM) (true ? (a, c) -> a + c : (a, c) -> a - c);
        Object o = Main::t;
        int n = undefined + 1;
        Object c = q.missing + v();
        int d = (() -> {}) + v();
        (() -> {}).run();
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn generic_functional_overloads_compare_declared_signatures() {
    let diagnostics = compare_diagnostics(
        "functional-overload-declarations",
        &[(
            "Test.java",
            r#"class Test {
            enum Choice {
                VALUE((Integer i) -> i);
                <T> Choice(Unary<T> f) {}
                Choice(Fixed f) {}
            }
            interface Unary<T> { T apply(T x); }
            interface Fixed { Number apply(Integer x); }
            <T> void choose(Unary<T> f) {}
            void choose(Fixed f) {}
            interface Generic<T> { <X> T get(Integer i); }
            interface Wild { <X> Class<? super X> get(Integer i); }
            <T> void map(Generic<T> g) {}
            void map(Wild g) {}
            Class<Object> value(Object arg) { return Object.class; }
            void test() {
                choose((Integer i) -> i);
                map(this::value);
            }
        }"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("compiler.err.ref.ambiguous").count(), 3);
}

#[test]
fn generic_functional_overloads_share_constraints_across_arguments() {
    let output = compare_program(
        "functional-overload-constraints",
        r#"package demo;
        public class Main {
            interface General<T> { T apply(Integer x); }
            interface Narrow { Integer apply(Integer x); }
            static <T extends Number> String pick(General<T> f, T x) { return "generic"; }
            static String pick(Narrow f, Integer x) { return "fixed"; }
            interface View<T> { <X> T get(X input); }
            interface Both { <X extends Object & Runnable & AutoCloseable, Y extends X> java.util.Collection<? extends Runnable> get(X x); }
            interface Flipped { <X extends AutoCloseable & Runnable, Y extends X> java.util.List<Y> get(X x); }
            static int bounds(Both f) { return 0; }
            static int bounds(Flipped f) { return 1; }
            static java.util.List list(Object o) { return null; }
            static Integer id(Integer i) { return i; }
            static String str(Object o) { return "ok"; }
            static <T> T from(View<T> view) { return view.get(1); }
            public static void main(String[] args) {
                System.out.println(pick(Main::id, 1));
                System.out.println(pick((Integer i) -> i, (Number)1));
                System.out.println(from(Main::str).length());
                System.out.println(bounds(Main::list));
            }
        }"#,
    );
    assert_eq!(output, b"fixed\ngeneric\n2\n1\n");
}

#[test]
fn merged_callback_throws_keep_the_interface_declaration_scope() {
    let interfaces = r#"interface A { Integer m() throws Throwable; }
    interface B<Y extends Throwable> { Object m() throws Y; }
    interface E<T extends Throwable> extends A, B<T> {
        default E<T> keep(T t) { return () -> {throw t;}; }
    }"#;
    for (name, body) in [
        ("foreign", "E<T> a = () -> {throw t;};"),
        ("reference", "E<T> a = this::value;"),
        ("concrete", "E<Exception> a = () -> null;"),
    ] {
        let source = format!(
            "class C<T extends Throwable> {{ {interfaces} Integer value() throws T {{return null;}} void check(T t) {{ {body} }} }}"
        );
        compare_diagnostics(name, &[("C.java", &source)], &["-Xlint:unchecked"]);
    }
    for (name, a, b, throws) in [
        (
            "erased-throws",
            "<T extends Exception> void m() throws T;",
            "void m() throws Exception;",
            "throws Exception",
        ),
        (
            "erased-peer",
            "void m() throws Throwable;",
            "<T extends Exception> void m() throws T;",
            "throws Exception",
        ),
        (
            "adapted-throws",
            "<S extends Exception> void m() throws S;",
            "<T extends Exception> void m() throws T;",
            "",
        ),
    ] {
        let source = format!(
            "class C {{interface A {{ {a} }} interface B {{ {b} }} interface E extends A,B {{}} static void a() {throws} {{}} E ref=C::a; }}"
        );
        compare_diagnostics(name, &[("C.java", &source)], &["-Xlint:unchecked"]);
    }
}

#[test]
fn overload_applicability_defers_nested_implicit_lambdas() {
    compare_diagnostics(
        "nested-implicit-applicability",
        &[(
            "T.java",
            r#"class T {
    interface Inner { int get(int value); }
    interface A { Inner run(int value); }
    interface B { String run(int value); }
    static void choose(A a, int n) {}
    static void choose(B b, int n) {}
    static void pick(A a, int n) {}
    static void pick(B b, String s) {}
    void test() {
        choose((int a) -> { if (a > 0) return x -> a; else return x -> x; }, 1);
        choose((int a) -> a > 0 ? x -> a : x -> x, 1);
        choose((int a) -> (int x) -> x, 1);
        pick((int a) -> x -> x, 1);
    }
    T field;
    static class Receiver { int read(int i) { return i; } }
    int read(int i) { return i; }
    int read(String s) { return s.length(); }
    interface C { Inner run(Receiver r); }
    interface D { String run(Receiver r); }
    void bind(C c) {} void bind(D d) {}
    void shadow() { bind((Receiver field) -> field::read); }
    interface E { int run(String s); }
    interface F { int run(Integer i); }
    void use(E e) {} void use(F f) {}
    void block() { use(s -> { try { s.length(); return 1; } finally {} }); }
}"#,
        )],
        &[],
    );
}

#[test]
fn wildcard_ground_types_obey_the_functional_interfaces_bounds() {
    compare_diagnostics(
        "wildcard-ground-bounds",
        &[(
            "C.java",
            r#"import java.util.*;
class C {
    interface Pair<T extends CharSequence, L extends List<T>> { T get(T t, L l); }
    static String get(String s, ArrayList<String> l) { return l.get(0); }
    static void accept(Pair<? extends CharSequence, ? extends ArrayList<? extends CharSequence>> p) {}
    void test() {
        Pair<? extends CharSequence, ? extends ArrayList<? extends CharSequence>> p = (s, l) -> l.get(0);
        p = C::get;
        accept((s, l) -> l.get(0));
        accept((String s, ArrayList<String> l) -> l.get(0));
    }
}"#,
        )],
        &[],
    );

    let output = compare_program(
        "wildcard-ground-parameters",
        r#"package demo;
public class Main {
    interface Read<T extends CharSequence> { int size(T value); }
    static int run(Read<?> read) { return read.size(null); }
    public static void main(String[] args) {
        System.out.println(run(s -> s == null ? 9 : s.length()));
        Read<? super String> r = String::length;
        System.out.println(r.size("abc"));
    }
}"#,
    );
    assert_eq!(output, b"9\n3\n");
}

#[test]
fn instantiated_functional_descriptors_obey_recursive_bounds() {
    let diagnostics = compare_diagnostics(
        "instantiated-functional-bounds",
        &[(
            "C.java",
            r#"class C {
    interface Bound<T extends Comparable<T>> { void use(T t); }
    interface Loose<T> { void use(T t); }
    interface Marker<T extends Comparable<T>> {}
    static <T extends Comparable<T>> void bounded(Bound<T> f) {}
    static <T extends Comparable<T>> void loose(Loose<T> f) {}
    static class Raw implements Comparable { public int compareTo(Object v) { return 0; } }
    static class Good implements Comparable<Good> { public int compareTo(Good v) { return 0; } }
    @SuppressWarnings("unchecked") void test() {
        bounded((Raw r) -> {});
        bounded((Good g) -> {});
        loose((Raw r) -> {});
        Bound<Raw> b = r -> {};
        Bound<Raw> ref = this::raw;
        var marker = (Loose<Raw> & Marker<Raw>) this::raw;
        var sam = (Bound<Raw> & java.io.Serializable) (Raw r) -> {};
        var wildcard = (Loose<Raw> & Marker<?>) this::raw;
        Loose<Bound<Raw>> nested = this::acceptObject;
    }
    void raw(Raw r) {}
    void acceptObject(Object o) {}
}"#,
        )],
        &[],
    );
    assert_eq!(
        diagnostics
            .matches("no.suitable.functional.intf.inst")
            .count(),
        6
    );
}

#[test]
fn lambda_classes_check_inherited_object_implementations() {
    let errors = compare_diagnostics(
        "lambda-object-default",
        &[(
            "T.java",
            r#"class T {
    interface Base { default Object clone() { return null; } }
    interface F extends Base { void run(); }
    interface G { default void finalize() {} Object[] make(int n); }
    interface Valid extends Base { Object clone(); }
    interface Args { default Object clone(int n) { return null; } void run(); }
    static void take(F f) {}
    static void run() {}
    F f = () -> {};
    F r = T::run;
    G a = Object[]::new;
    Valid a2 = Object::new;
    Args b = () -> {};
    interface Narrow extends Base { default String clone() { return ""; } }
    interface Other extends Base {}
    interface Diamond extends Narrow, Other { void run(); }
    Diamond d = () -> {};
    F wrongArity = x -> {};
    Runnable intersection = (Runnable & Base) () -> {};
    Object cast = (Runnable & Valid) (Object) null;
    void use() { take(T::run); }
}"#,
        )],
        &[],
    );
    assert_eq!(
        errors
            .matches("compiler.err.override.weaker.access")
            .count(),
        9
    );
}

#[test]
fn lambda_object_conflicts_report_each_expression_in_plain_diagnostics() {
    let workspace = common::Workspace::new("lambda-object-default-plain");
    let file = workspace.0.join("T.java");
    std::fs::write(
        &file,
        "class T { interface F { default Object clone() { return null; } void m(); }\n F a = () -> {}; F b = this::missing; }",
    )
    .unwrap();
    let output = common::ravac().arg(&file).output().unwrap();
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert_eq!(
        errors
            .matches("clone() in Object cannot implement clone() in F")
            .count(),
        2
    );
    assert!(errors.contains("2 errors"));
}

#[test]
fn static_lambda_bodies_check_lexical_receivers_and_captures() {
    let errors = compare_diagnostics(
        "lambda-static-receivers",
        &[(
            "T.java",
            r#"class T {
    int n;
    static void use(T t) {}
    static void use(int i) {}
    static Runnable make(int local) {
        return () -> { use(this); use(T.this); n++; use(n); use(local); };
    }
    void capture(int x) {
        final int k = 1;
        class Local {
            static Runnable bad() { return () -> use(x + k); }
        }
    }
    static class Nested {
        Runnable bad() { return () -> use(T.this.n + n); }
    }
}"#,
        )],
        &[],
    );
    assert_eq!(
        errors
            .matches("compiler.err.non-static.cant.be.ref")
            .count(),
        8
    );
}

#[test]
fn void_targets_classify_lambda_bodies_and_return_expressions() {
    let source = r#"import java.util.function.Consumer;
class C {
    static void run(Runnable r) {}
    static void run(Runnable r, int n) {}
    static void accept(Consumer<Integer> r) {}
    static void m() {}
    void test(int x) {
        Runnable a = () -> true ? m() : m();
        Runnable b = () -> true ? 1 : 2;
        Runnable c = () -> true ? null : null;
        run(() -> (true ? "a" : "b"));
        run(() -> switch (x) { default -> 1; });
        accept((Integer x) -> true ? x : x);
        accept((String s) -> {});
        run(ignored -> { return 1; });
        accept(i -> { return i; });
        accept((Integer i) -> { return missing; });
        run(() -> { return (this::lambda); });
    }
    void grouped() { return (42); }
    void unknown() { return missing(); }
    void nested() { Runnable r = () -> { return (42); }; }
    void lambda() { return x -> x; }
    void ref() { return (C::m); }
    void array() { return int[]::new; }
    void pair(Runnable r, int i) {}
    void recover() { pair(() -> 1, missing); int n = ""; }
}"#;
    for mode in ["-Xdiags:compact", "-Xdiags:verbose"] {
        compare_diagnostics("void-expression-targets", &[("C.java", source)], &[mode]);
    }
}

#[test]
fn value_block_lambdas_report_missing_returns_in_context() {
    let source = r#"import java.util.function.*;
class C {
    static boolean b;
    static void take(Supplier<Integer> s) {}
    static void map(Function<String,String> f) {}
    void run() {
        Supplier<Integer> a = () -> { if (b) return; };
        Supplier<Integer> c = () -> { if (b) return 3; };
        take(() -> { while (b) {} });
        take(() -> { try { return "bad"; } catch (RuntimeException ex) {} });
        take(() -> { if (b) return "bad"; return; });
        map((String s) -> { if (b) return s.length(); });
        take(() -> { if (b) return; return 3; });
        take(() -> { try { return 3; } finally { if (b) return; } });
        take(() -> { for (;;) {} });
        map(s -> { return; });
        map(s -> { if (b) return s; });
        Supplier<Supplier<Integer>> nested = () -> () -> {};
        Supplier<Integer> choice = b ? () -> {} : () -> 3;
    }
}"#;
    compare_diagnostics("lambda-missing-return", &[("C.java", source)], &[]);
}

#[test]
fn deferred_block_shape_follows_flow_recovery_after_return() {
    let source = r#"class C {
        interface V { String f(String x); }
        interface W { void f(int x); }
        static void use(V f) {}
        static void use(W f) {}
        static void pair(V f, String s) {}
        static void pair(W f, String s) {}
        static void single(V f) {}
        void test(boolean b) {
            use(x -> { if (b) return ""; });
            use(x -> { return ""; {} });
            use(x -> { return ""; ; });
            use(x -> { if (b) return ""; return; });
            use(x -> { return ""; while (b) {} });
            use(x -> { return ""; System.out.println(); return ""; });
            single(x -> { return ""; System.out.println(); });
            pair(x -> { if (b) return ""; }, 42);
        }
    }"#;
    compare_diagnostics("deferred-block-recovery", &[("C.java", source)], &[]);
}

#[test]
fn unmergeable_descriptors_list_the_declared_signatures() {
    let source = r#"import java.util.*;
class C {
    interface A { <T extends Number> Set<T> f(T t) throws Exception; }
    interface B { <U extends Number> List<U> f(U u) throws java.io.IOException; }
    interface F extends A, B {}
    F field = (x) -> { throw new Error(); };
    interface I { int run(); }
    interface J { long run(); }
    interface Broken extends I, J {}
    Broken ref = System::nanoTime;
}"#;
    compare_diagnostics(
        "incompatible-lambda-descriptors",
        &[("C.java", source)],
        &[],
    );
}

#[test]
fn void_parameter_errors_preserve_lambda_attribution_order() {
    let source = r#"class T {
    Runnable r = (void x) -> {};
    java.util.function.Consumer<Object> c = (void x) -> x.toString();
    I i = (void x) -> {};
    interface I { void accept(void x); }
    static void spread(void... values) {}
    void compare(void x) { Object result = x == null; }
    void consume(I i) {}
    void test() { consume((Object x) -> 1); spread(); }
}"#;
    for flags in [&[][..], &["-Xmaxerrs", "1"], &["-XDshould-stop.at=FLOW"]] {
        compare_diagnostics("lambda-void-parameter", &[("T.java", source)], flags);
    }
    let units = [
        ("A.java", "class A { void m(void a, void b[];) {} }"),
        ("B.java", "class B { Runnable r = (void x) -> {}; }"),
    ];
    for flags in [&[][..], &["-Xmaxerrs", "1"], &["-XDshould-stop.at=FLOW"]] {
        compare_diagnostics("lambda-void-parameter-recovery", &units, flags);
    }
}

#[test]
fn explicit_varargs_lambdas_receive_the_descriptor_array() {
    let output = compare_program(
        "lambda-varargs",
        r#"package demo;
        import java.lang.annotation.*;
        import java.util.function.*;
        public class Main {
            @Target(ElementType.TYPE_USE) @interface A {}
            public static void main(String[] args) {
                ToIntFunction<String[]> f = (String @A ... values) -> values.length;
                Consumer<Void> c = (Void v) -> System.out.println(v);
                System.out.println(f.applyAsInt(new String[]{"a", "b"}));
                c.accept(null);
            }
        }"#,
    );
    assert_eq!(output, b"2\nnull\n");
}

#[test]
fn lambda_results_are_checked_before_explicit_parameter_mismatches() {
    let sources = [(
        "T.java",
        r#"import java.util.function.*;
class T {
    Runnable a = (int x) -> (int y) -> x + y;
    Runnable b = x -> () -> {};
    Runnable c = () -> missing::m;
    Supplier<Integer> s = (int x) -> (int y) -> y;
    Function<Integer,String> f = (String x) -> 7;
    int accept(Object o) { return 1; }
    Supplier<Integer> cast = () -> accept((Object) () -> {});
}"#,
    )];
    compare_diagnostics("nested-lambda-parameters", &sources, &[]);
    compare_diagnostics("nested-lambda-first-error", &sources, &["-Xmaxerrs", "1"]);
}

#[test]
fn nested_overloads_check_the_selected_lambda_target() {
    let source = r#"class T {
    interface Text { String map(int i); }
    interface Number { int map(int i); }
    String map(Text f) { return f.map(1); }
    int map(Number f) { return f.map(2); }
    String text(Text f) { return f.map(3); }
    void pair(Text f, String s) {}
    void pair(Object f, double n) {}
    void run() {
        this.map((int x) -> this.map(i -> ""));
        this.map((int x) -> this.map((int y) -> this.map((int z) -> this.map(i -> ""))));
        this.map(i -> this.map(j -> 1));
        this.text(i -> this.text(j -> false));
        this.text((int i) -> false);
        this.text((i, j) -> false);
        this.pair(i -> false, 0);
        this.pair(i -> false, true);
    }
}"#;
    for mode in ["-Xdiags:verbose", "-Xdiags:compact"] {
        compare_diagnostics("lambda-selected-overload", &[("T.java", source)], &[mode]);
    }
}

#[test]
fn nested_explicit_lambdas_run_the_matching_overload() {
    let output = compare_program(
        "lambda-selected-overload-run",
        r#"package demo;
public class Main {
    interface Text { String map(int i); }
    interface Number { int map(int i); }
    static String map(Text f) { return f.map(1); }
    static int map(Number f) { return f.map(2); }
    public static void main(String[] args) {
        System.out.println(map((int x) -> map((int y) -> x + y)));
        System.out.println(map((int x) -> map((int y) -> "" + x + y)));
    }
}"#,
    );
    assert_eq!(output, b"4\n11\n");
}

#[test]
fn functional_targets_check_access_to_the_descriptor() {
    compare_diagnostics(
        "functional-access",
        &[
            (
                "p/Host.java",
                r#"package p;
import java.util.function.*;
public class Host {
    private interface Hidden { void run(); }
    private static class Problem extends Exception {}
    public interface Throwing { void run() throws Problem; }
    public static void action(Hidden f) {}
    public static void input(Consumer<Hidden> f) {}
    public interface ArrayFactory { Object[] make(int length) throws Problem; }
    public static void array(ArrayFactory f) {}
    public static void checked(Throwing f) {}
    static void valid() { action(() -> {}); input(x -> {}); }
}"#,
            ),
            (
                "Use.java",
                r#"import p.Host;
class Use {
    static void run() {}
    static void take(Object x) {}
    void test() {
        Host.action(() -> {});
        Host.action(Use::run);
        Host.action(Use::new);
        Host.input(x -> {});
        Host.input(Use::take);
        Host.array(String[]::new);
        Host.checked(() -> {});
        Host.checked(Use::run);
    }
}"#,
            ),
        ],
        &[],
    );
}

#[test]
fn raw_sam_erases_method_type_variables_only_at_the_declaring_interface() {
    let output = compare_program(
        "erased-generic-sam",
        r#"package demo;
class Main {
    interface Box<T> { <X extends T> X get(X value); }
    interface Raw extends Box {}
    interface Named { <X> X get(X value); }
    static <X> X id(X value) { return value; }
    public static void main(String[] args) {
        Raw lambda = x -> x;
        Named generic = Main::id;
        Box<String> typed = Main::id;
        System.out.println(lambda.get(7) + ":" + generic.get("ok") + ":" + typed.get("typed"));
    }
}"#,
    );
    assert_eq!(output, b"7:ok:typed\n");
}

#[test]
fn inherited_generic_lambda_diagnostics_preserve_descriptor_variables() {
    let errors = compare_diagnostics(
        "inherited-generic-lambda",
        &[(
            "Test.java",
            r#"class Test {
    interface A { <T> T run(T x); }
    interface B { <U> U run(U x); }
    interface C extends A, B {}
    interface Raw<T> extends A {}
    interface Box<E> { <X extends E> E get(X x); }
    static void take(C c) {}
    @SafeVarargs static <T> void spread(Box<T>... boxes) {}
    C value = x -> x;
    Raw raw = x -> x;
    C branch(boolean flag) { return flag ? x -> x : null; }
    void test() { take(x -> x); spread(x -> x); }
}"#,
        )],
        &[],
    );
    assert!(errors.contains("(U)U, kindname.interface, Test.C"));
}

#[test]
fn a_type_variable_cannot_be_implemented_by_a_functional_expression() {
    let source = r#"class Main {
    interface F { String get(); }
    static final class C implements F { public String get() { return "C"; } }
    static String text() { return ""; }
    static <T> T id(T value) { return value; }
    static <X extends F> X make(X seed) { return Main.<X>id(() -> "other"); }
    static <X extends F> X direct() { return Main::text; }
    static <X extends F> X nested(boolean b, X x) { return id(b ? Main::text : x); }
    static void capture(java.util.List<? extends F> values) { values.add(Main::text); }
    static <X extends F> F valid(X seed) { return true ? seed : Main::text; }
    public static void main(String[] args) { C result = make(new C()); }
}"#;
    let errors = compare_diagnostics(
        "type-variable-functional-target",
        &[("Main.java", source)],
        &[],
    );
    assert!(errors.contains("compiler.misc.not.a.functional.intf: X"));
}

#[test]
fn primitive_casts_give_functional_operands_a_target() {
    compare_diagnostics(
        "primitive-functional-casts",
        &[(
            "Test.java",
            r#"class Test {
    boolean choose(boolean flag) { return flag ? false : (boolean) (() -> false); }
    long number() { return (long) (Integer::valueOf); }
    double array() { return (double) (String[]::new); }
    int unknown() { return (int) (missing::apply); }
    double badArray() { return (double) (java.util.List<String>[]::new); }
    long badReceiver() { return (long) (1L::new); }
    Object standalone = true ? (int) Test::number : 1;
    Object poly = true ? new Object() : (double) (() -> 1);
    Object typedSwitch = switch (1) { default -> (int) Test::number; };
}"#,
        )],
        &["-Xlint:cast"],
    );
}

#[test]
fn rejected_lambdas_recover_body_errors_with_partial_parameter_types() {
    compare_diagnostics(
        "lambda-partial-descriptor",
        &[(
            "Rejected.java",
            r#"class Rejected {
            interface F { int apply(String value); }
            void use(F f) {}
            void pair(F first, F second) {}
            void test(int local) {
                pair((a, b) -> a.first(), (a, b) -> a.second());
                undefined(local -> local);
                use((a, b) -> { a.missing(() -> { Object x = lost; }); b.missing(); return 1; });
                use((int a, String b) -> { return b.absent(); });
                use((a, b) -> { b.missing(() -> unknown()); return "ignored"; });
                undefined(v -> { v.missing(); throw new Exception(); });
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn lambdas_bridge_default_methods_their_descriptor_overrides() {
    let out = compare_program(
        "lambda-default-bridges",
        r#"package demo;
        public class Main {
            interface Foo<T> {
                default String bar(String s) { return "default " + s; }
                String bar(T t);
            }
            @SuppressWarnings({"rawtypes", "unchecked"})
            public static void main(String[] args) {
                Foo<String> strings = t -> "lambda " + t;
                Foo<Integer> numbers = t -> "lambda " + t;
                System.out.println(((Foo) strings).bar("s") + ", " + ((Foo) numbers).bar("s"));
            }
        }"#,
    );
    assert_eq!(out, b"lambda s, default s\n");
}

#[test]
fn parenthesized_erroneous_operands_skip_operator_errors() {
    compare_diagnostics(
        "parenthesized-erroneous-operands",
        &[(
            "X.java",
            r#"interface I { void doit(); }
class X {
    Object zoo() { return 10 + (() -> {}); }
    Object yoo() { return 10 * (() -> {}); }
    Object woo() { return 10 + (X::zoo); }
    Object hoo() { return 10 + (undefined()); }
}"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn nested_lambda_return_mismatches_wrap_per_lambda() {
    compare_diagnostics(
        "nested-lambda-returns",
        &[(
            "Y.java",
            r#"interface I { J doit(int x); }
interface J { K doit(); }
interface K { I doit(); }
interface V { void run(); }
interface W { V get(); }
class Y {
    I foo() { return x -> { return () -> () -> "Hello"; }; }
    I bar() { return x -> () -> () -> "Hello"; }
    J qux() { return () -> () -> "Hello"; }
    W vod() { return () -> () -> "Hello"; }
}"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn invalid_functional_intersections_and_arrays_match_javac() {
    compare_diagnostics(
        "functional-intersection-problems",
        &[(
            "X.java",
            r#"import java.io.Serializable;
interface C { int calc(int a, int b); }
interface S { int test(); int test3(int a, int b); }
interface I { Integer foo(X x); }
public class X {
    void f() {
        Object a = (C & S) (x, y) -> x + y;
        Object b = (Serializable & Cloneable) () -> {};
        Object e = (Runnable & C) () -> {};
        Object f = (C & S) X::m;
        g((x) -> { return 10; });
    }
    static int m(int a, int b) { return 0; }
    static int g(I[]... i) { return 10; }
}"#,
        )],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn explicit_lambda_returns_are_checked_before_arity() {
    compare_diagnostics(
        "lambda-return-before-arity",
        &[(
            "X.java",
            r#"interface I { void foo(); }
            interface K { String foo(String s); }
            interface L { String foo(String s, int i); }
            public class X {
                static void k(K k) {}
                static void m(K k) {}
                static void m(L l) {}
                static void o(I i) {}
                static void o(K k) {}
                static <U> void g(java.util.function.BiFunction<String, String, U> f) {}
                void t() {
                    k(() -> 10);
                    m((String s) -> 10);
                    k((int i, int j) -> 10);
                    k(() -> "");
                    o(() -> 10);
                    g(() -> 10);
                    g(() -> System.out.println());
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn returned_functional_expressions_with_non_functional_targets_fail_the_call() {
    compare_diagnostics(
        "lambda-returned-functional-target",
        &[(
            "X.java",
            r#"interface K { int foo(String x, int y); }
            interface S { String foo(String x); }
            public class X {
                static void goo(K i) {}
                static void soo(S s) {}
                void t() {
                    goo((first, second) -> { return (xyz, pqr) -> first.length(); });
                    goo((first, second) -> (xyz, pqr) -> 1);
                    goo((first, second) -> { return "x"; });
                    soo(first -> { return () -> 1; });
                    goo((first, second) -> { return X::t; });
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn arguments_matching_free_variables_defer_to_later_lambda_failures() {
    compare_diagnostics(
        "lambda-failure-after-free-argument",
        &[(
            "Test.java",
            r#"import java.util.*;
            import java.util.function.Consumer;
            public class Test {
                void t(List<Number> numList) {
                    each(numList, Integer.class, (Integer i) -> (System.out.println(i)));
                    each2(Integer.class, (Integer i) -> (System.out.println(i)));
                    each3((Integer i) -> (System.out.println(i)));
                }
                private <T> void each(List<?> list, Class<T> type, Consumer<T> action) {}
                private <T> void each2(Class<T> type, Consumer<T> action) {}
                private <T> void each3(Consumer<T> action) {}
            }"#,
        )],
        &[],
    );
}

#[test]
fn explicit_lambda_unbounded_wildcards_match_object_bounds() {
    let output = compare_program(
        "lambda-unbounded-wildcard-ground",
        r#"package demo;
class Main {
    static class X<R> {}
    interface I<T> { String m(X<? extends T> x); }
    public static void main(String[] args) {
        I<?> i = (X<?> x) -> "ok";
        System.out.println(i.m(null));
    }
}"#,
    );
    assert_eq!(output, b"ok\n");
}

#[test]
fn explicit_lambdas_report_wildcard_target_inference_like_javac() {
    compare_diagnostics(
        "explicit-lambda-wildcard-target",
        &[(
            "X.java",
            r#"import java.util.*;
            class A {}
            class B {}
            class C {}
            class Y extends C {}
            interface I<R, S, T> { T m(R r, S s); }
            public class X extends A {
                Object m(I<? extends A, ? extends B, ? extends C> i) {
                    return m((X x1, X x2) -> { return new Y(); });
                }
                void foo(List<Process> list) {
                    list.removeIf((int x) -> "");
                }
                void bar() {
                    Comparator<? extends String> c = true ? (Integer i, Integer j) -> { return 0; } : (Long i, Long j) -> { return 1; };
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn explicit_lambdas_infer_every_functional_interface_argument() {
    compare_diagnostics(
        "explicit-lambda-same-type-inference",
        &[(
            "X.java",
            r#"import java.util.List;
            public class X {
                void f() {
                    J<?, Y> j5 = (C<?, Z> y) -> "";
                    J<?, Y> j6 = (C<String, Z> y) -> "";
                    J<?, Z> j7 = (C<?, Y> y) -> "";
                    K<? extends List<?>> k = (D<? extends List<?>> d) -> "";
                }
            }
            class C<T, U> {}
            class D<T extends List<T>> {}
            class Z {}
            class Y extends Z {}
            interface J<R, S extends Z> { String m(C<? extends R, S> ya); }
            interface K<R extends List<R>> { String m(D<? extends R> d); }"#,
        )],
        &[],
    );
}

#[test]
fn implicit_lambdas_with_non_statement_void_bodies_are_reported_twice() {
    compare_diagnostics(
        "implicit-void-lambda-recovery",
        &[(
            "T.java",
            r#"public class T {
              interface L { void doIt(Object o); }
              static void v() {}
              static int i() { return 1; }
              void accept(L l) {}
              static <X> void gen(X x, L l) {}
              void t(boolean b) {
                accept((l) -> (v()));
                accept((l) -> (i()));
                accept((Object l) -> (v()));
                accept(l -> b ? v() : v());
                accept(l -> b ? i() : i());
                accept(l -> 1);
                gen(1, (l) -> (v()));
                L x = (l) -> (v());
              }
            }"#,
        )],
        &[],
    );
}

#[test]
fn explicit_lambda_bodies_are_typed_with_their_own_parameters_for_specificity() {
    let output = compare_program(
        "explicit-lambda-specificity-parameters",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <T> String a(Function<T, Integer> f, T t) { return "F" + f.apply(t); }
    static <T> String a(ToIntFunction<T> f, T t) { return "TI" + f.applyAsInt(t); }
    static <T> String b(Function<? super T, Integer> f, T t) { return "F" + f.apply(t); }
    static <T> String b(ToIntFunction<? super T> f, T t) { return "TI" + f.applyAsInt(t); }
    static String c(Function<? super String, Integer> f) { return "F"; }
    static String c(ToIntFunction<? super String> f) { return "TI"; }
    static <T> String d(Predicate<? super T> p, List<T> l) { return "P"; }
    static <T> String d(Function<? super T, Boolean> p, List<T> l) { return "F"; }
    public static void main(String[] args) {
        System.out.println(a((String x) -> x.length(), "abc") + a((String x) -> Integer.valueOf(7), "abc"));
        System.out.println(b((CharSequence x) -> x.length(), "abc") + b((Object x) -> Integer.valueOf(7), "abc"));
        System.out.println(c((String x) -> x.length()) + c((Object x) -> Integer.valueOf(7)) + c((CharSequence x) -> x.length()));
        System.out.println(d((CharSequence x) -> x.length() > 1, List.of("a")));
    }
}"#,
    );
    assert_eq!(output, b"TI3F7\nTI3F7\nTIFTI\nP\n");
}

#[test]
fn parenthesized_heads_are_classified_like_javacs_analyze_parens() {
    for body in [
        "Function<Object, Object> f = (final x) -> x;",
        "BiFunction<Object, Object, Object> f = (final x, final y) -> y;",
        "Function<Object, Object> f = (x, final y) -> x;",
        "Function<Object, Object> f = (final @A x) -> x;",
        "Function<Object, Object> f = (@Deprecated x) -> x;",
        "Function<Object, Object> f = (x...) -> x;",
        // javac names a missing implicit parameter erroneous without reporting it.
        "BiFunction<Object, Object, Object> f = (, y) -> y;",
        "Function<Object, Object> f = (, y) -> y;",
        "Object f = (x, , y) -> 1;",
        "Object f = (int x, int) -> 1;",
        "Object f = (int x y) -> 1;",
        "Object f = (x,) -> x;",
        "Object f = (x[]) -> x;",
        "Object f = (this) -> 1;",
        "Object f = (a, b);",
        "Object f = (final x);",
        "Object f = (x, y) + 1;",
        "Object f = (@A Object) +1;",
        "Object f = (@A Object) o;",
        "Object f = (List<String> & Runnable) + 1;",
        // javac reports only the name missing after a dangling `.` in a cast type.
        "Object f = (o.) 1;",
        "Object f = (java.lang.) o;",
        "Object f = (o . . String) this;",
        "Object f = (List<String>. & Runnable) x -> x;",
        // A pattern since javac 21.0.3.
        "switch (x) { case (final y) -> {} default -> {} }",
        "switch (o) { case T(final var a) -> {} default -> {} }",
    ] {
        compare_diagnostics(
            "lambda-analyze-parens",
            &[(
                "T.java",
                &format!(
                    "import java.util.*; import java.util.function.*; class T {{ @interface A {{}} void t(Object o, int x) {{ {body} }} }}"
                ),
            )],
            &[],
        );
    }
}

/// Compiles with and without debug information and compares what the programs print.
fn compare_lambda_names(name: &str, source: &str) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    for flag in ["-g", "-g:none"] {
        let run = |mut compiler: Command, output: &str| {
            let classes = workspace.0.join(format!("{output}{}", flag.replace(':', "-")));
            fs::create_dir(&classes).unwrap();
            success(compiler.args([flag, "-d"]).arg(&classes).arg(&file));
            String::from_utf8(execute(&classes).stdout).unwrap()
        };
        assert_eq!(
            run(ravac(), "ours"),
            run(jdk("javac"), "reference"),
            "{flag}"
        );
    }
}

#[test]
fn lambdas_in_finally_blocks_exist_once_with_javac_names() {
    compare_lambda_names(
        "finally-lambdas",
        r#"package demo;
import java.io.Serializable;
import java.util.Arrays;
import java.util.function.*;
class Main {
    static final boolean OFF = false;
    static void name(String text) {
        System.out.println(text + " " + new Throwable().getStackTrace()[1].getMethodName());
    }
    static void run(Runnable r) { r.run(); }
    static <T> T get(Supplier<T> s) { return s.get(); }
    static int count(Object... values) { return values.length; }
    static void prunedReturn(int x) {
        try { if (OFF) return; run(() -> name("body")); }
        finally { run(() -> name("finally" + x)); }
    }
    static void returned(int x) {
        try { if (x == 1) return; run(() -> name("body")); if (x == 2) return; }
        catch (IllegalStateException e) { run(() -> name("catch")); }
        finally { run(() -> { run(() -> name("inner" + x)); name("outer"); }); }
    }
    static void jumps(int x) {
        for (int i = 0; i < 3; i++) {
            try { if (OFF) break; if (i == x) continue; run(() -> name("loop")); }
            finally { if (i == 2) break; run(() -> name("jump" + x)); if (x == 0) continue; }
        }
    }
    static void nested(int x) {
        try {
            try { if (OFF) return; if (x == 1) return; run(() -> name("a")); }
            finally { run(() -> name("b")); }
        } finally {
            try { if (OFF) return; run(() -> name("c")); }
            finally { run(() -> name("d" + x)); }
        }
    }
    static void inLambda(int x) {
        run(() -> {
            try { if (OFF) return; run(() -> name("e")); }
            finally { run(() -> name("f" + x)); }
        });
    }
    static void classes(int x) {
        try { if (OFF) return; run(() -> name("g")); }
        finally {
            new Object() { void m() { run(() -> name("anonymous" + x)); } }.m();
            class Local { int value = x; void m() { run(() -> name("local" + value)); } }
            new Local().m();
            Supplier<Local> create = Local::new;
            System.out.println(create.get().value);
            Function<Object, Object> counted = Main::count;
            System.out.println(counted.apply(x));
            IntFunction<int[]> array = int[]::new;
            System.out.println(array.apply(x).length);
        }
    }
    static int switches(int x) {
        return 1 + switch (x) {
            case 1 -> {
                try { if (OFF) yield 5; if (x == 1) yield 2; run(() -> name("h")); yield 3; }
                finally {
                    int y = switch (x) {
                        case 1 -> { run(() -> name("i")); yield get(() -> x * 7); }
                        default -> 0;
                    };
                    run(() -> name("j" + y));
                }
            }
            default -> { try { yield 4; } finally { run(() -> name("k")); } }
        };
    }
    static void serializable(int x) {
        try { if (x == 1) return; run((Runnable & Serializable) () -> name("l")); }
        finally { run((Runnable & Serializable) () -> name("m")); }
    }
    public static void main(String[] args) {
        for (int x = 0; x < 3; x++) {
            prunedReturn(x); returned(x); jumps(x); nested(x); inLambda(x); classes(x);
            System.out.println(switches(x));
            serializable(x);
        }
        var names = Arrays.stream(Main.class.getDeclaredMethods()).map(m -> m.getName());
        System.out.println(Arrays.toString(names.sorted().toArray()));
    }
}"#,
    );
}

#[test]
fn lambdas_are_numbered_in_source_order() {
    compare_lambda_names(
        "lambda-source-order",
        r#"package demo;
import java.util.function.*;
class Main {
    static void name(String text) {
        System.out.println(text + " " + new Throwable().getStackTrace()[1].getMethodName());
    }
    static void run(Runnable r) { r.run(); }
    static <T> T get(Supplier<T> s) { return s.get(); }
    Object count(Object... values) {
        name("count" + values.length);
        System.out.println(new Throwable().getStackTrace()[1].getMethodName());
        return values.length;
    }
    final Runnable before = () -> name("before");
    Main(int x) { before.run(); run(() -> name("first")); after.run(); }
    final Runnable after = () -> name("after");
    { run(() -> name("initializer")); }
    Main() { this(1); run(() -> name("second")); }
    public static void main(String[] args) {
        new Main();
        Function<Object, Object> bound = get(() -> { name("receiver"); return new Main(2); })::count;
        bound.apply(1);
        run(() -> name("last"));
        for (int i = 0; i < 2; i++, run(() -> name("update"))) run(() -> name("body"));
    }
}"#,
    );
}

#[test]
fn lambda_constant_fields_cannot_cross_a_static_boundary() {
    let errors = compare_diagnostics(
        "lambda-constant-static-boundary",
        &[(
            "T.java",
            r#"class T {
    final String text = "x";
    String field = "y";
    static class Nested {
        java.util.function.Supplier<String> constant() { return () -> text; }
        java.util.function.Supplier<String> discarded() { return () -> false ? field : ""; }
    }
}"#,
        )],
        &[],
    );
    assert_eq!(errors.matches("compiler.err.non-static.cant.be.ref").count(), 2);
}

#[test]
fn discarded_calls_still_require_an_accessible_enclosing_instance() {
    let diagnostics = compare_diagnostics(
        "discarded-lambda-static-context",
        &[(
            "Bad.java",
            r#"import java.util.function.Supplier;
class Bad {
    String text() { return "f"; }
    static class Nested {
        Supplier<String> get() { return () -> false ? text() : "ok"; }
    }
    static void run() {
        class Local {
            Supplier<String> get() { return () -> { if (false) return text(); return "ok"; }; }
        }
    }
}"#,
        )],
        &[],
    );
    assert_eq!(diagnostics.matches("non-static.cant.be.ref").count(), 2);
}

#[test]
fn block_lambda_results_are_typed_in_scope_to_pick_a_primitive_overload() {
    let calls = [
        "(String x) -> { int k = 1; return k; }",
        "(String x) -> { int k = 1; return c ? k : 2; }",
        "(String x) -> { Integer k = 1; return k; }",
        "(String x) -> { if (o instanceof String s) return s.length(); return 0; }",
        "(String x) -> { for (var y : new int[] {5}) return y; return c ? 1 : 2; }",
        "(String x) -> { try { return x.length(); } catch (RuntimeException e) { return e.hashCode(); } }",
        "(String x) -> { return x.length(); }",
        // A deferred type in parentheses isn't primitive.
        "(String x) -> { return (x.length()); }",
        "(String x) -> { return (c ? 1 : 2); }",
        "(String x) -> (c ? 1 : 2)",
        "(String x) -> (1 + 2)",
    ];
    let calls: String = calls.iter().map(|call| format!("q({call});\n")).collect();
    let output = compare_program(
        "block-result-overloads",
        &format!(
            r#"package demo;
import java.util.function.*;
class Main {{
    static <T> void q(Function<String, T> f) {{ System.out.print("F" + f.apply("ab")); }}
    static void q(ToIntFunction<String> f) {{ System.out.print("I" + f.applyAsInt("ab")); }}
    static void run(boolean c, Object o) {{ {calls} }}
    public static void main(String[] args) {{ run(true, "abc"); }}
}}"#
        ),
    );
    assert_eq!(output, b"I1I1F1I3I5I2I2F2F1F1I3");
}

#[test]
fn a_nested_call_with_a_proper_result_casts_to_its_own_instantiation() {
    let source = r#"package demo;
import java.util.function.*;
class Main {
    static <A> A id(A a) { return a; }
    static <A> int plain(A a) { return 1; }
    static <A extends Comparable<A>> String bounded(A a, A b) { return "" + a.compareTo(b); }
    static <A> A get(Supplier<A> s) { return s.get(); }
    public static void main(String[] args) {
        System.out.println(id(plain(id(1))) + id(bounded(id("s"), id("t"))) + get(() -> bounded(id(2), 1)));
    }
}"#;
    compare_instructions("proper-nested-result", source, &["demo.Main"]);
}

#[test]
fn labeled_returns_do_not_pick_a_lambda_overload() {
    let source = r#"package demo;
import java.util.function.*;
class Main {
    static int c = 1;
    static <T> String q(Function<String, T> f) { return "F" + f.apply("abc"); }
    static String q(ToIntFunction<String> f) { return "I" + f.applyAsInt("abc"); }
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        System.out.println(q((String x) -> { L: { if (c > 0) break L; return 2; } return (x.length()); }));
        System.out.println(q((String x) -> { L: { if (c > 0) break L; return id(2); } return 1; }));
        System.out.println(q((String x) -> { L: { if (c > 0) return 2; } return id(1); }));
    }
}"#;
    assert_eq!(compare_program("labeled-lambda-returns", source), b"F3\nI1\nF2\n");
}

#[test]
fn lambdas_with_classes_do_not_capture_variables_from_folded_operands() {
    // The class that javac 21 writes does not verify.
    if common::javac_major() < 24 {
        return;
    }
    common::compare_program(
        "folded-captures-with-classes",
        r#"package demo;
import java.util.function.BooleanSupplier;
public class Main {
    static boolean sup(BooleanSupplier s) { return s.getAsBoolean(); }
    static void run(boolean a, boolean b) {
        int y;
        BooleanSupplier p = () -> (true ? b : y > 1) || sup(new BooleanSupplier() { public boolean getAsBoolean() { return a; } });
        BooleanSupplier q = () -> { class L { boolean z = b; } if (false) System.out.println(y); return new L().z; };
        BooleanSupplier r = () -> null == null || sup(new BooleanSupplier() { public boolean getAsBoolean() { return a; } });
        boolean s = a && (null != null && sup(() -> b));
        System.out.println(sup(p) + " " + sup(q) + " " + sup(r) + " " + s);
    }
    public static void main(String[] args) { run(true, false); run(false, true); run(false, false); }
}"#,
    );
}

#[test]
fn created_local_classes_capture_after_their_arguments() {
    let source = r#"package demo;
class Order {
static void u(Object... o){}
static void a1(int p,int z){ int q=p+1; class L{int f=q+p;} Runnable r=()->new L(){}; }
static void a2(int p,int z){ int q=p+1; class L{int f=q+p;} Runnable r=()->new L(){int g=z;}; }
static void a6(int p,int z){ int q=p+1; class L{int f=q+p; L(int a){}} Runnable r=()->new L(z); }
static void b1(int p,int z){ int q=p+1; Runnable r=()->new Object(){int g=q+p+z;}; }
}
class Main { public static void main(String[] a) { } }"#;
    common::compare_instructions("creation-capture-order", source, &["demo.Order"]);
}

#[test]
fn class_declared_in_a_lambda_inherits_captures() {
    // javac crashes before Lower ran ahead of LambdaToMethod.
    if common::javac_major() < 24 {
        return;
    }
    let source = r#"package demo;
import java.util.function.IntSupplier;
class Main {
    static int get(IntSupplier s) { return s.getAsInt(); }
    public static void main(String[] args) {
        int p = args.length + 3;
        class L { int f = p; }
        System.out.println(get(() -> { class N extends L { } return new N().f; }));
        System.out.println(get(() -> {
            class N extends L { }
            class M extends N { }
            return new M() { int q = 2; }.f;
        }));
    }
}
"#;
    common::compare_program("lambda-class-inherits-captures", source);
}
