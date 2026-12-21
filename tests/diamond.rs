mod common;

use common::{compare_class_files, compare_diagnostics, compare_program};

#[test]
fn nested_diamonds_keep_the_innermost_type_for_overload_resolution() {
    let output = compare_program(
        "diamond-nested-lower-bounds",
        r#"package demo;
        public class Main {
            record Node<T>(T value) {}
            static String pick(Object x) { return "object"; }
            static String pick(Integer x) { return "integer"; }
            public static void main(String[] args) {
                var n = new Node<>(new Node<>(new Node<>(new Node<>(new Node<>(
                        new Node<>(new Node<>(new Node<>(new Node<>(42)))))))));
                System.out.println(pick(n.value.value.value.value.value.value.value.value.value));
            }
        }"#,
    );
    assert_eq!(output, b"integer\n");
}

#[test]
fn anonymous_diamond_with_unbounded_wildcard_target_infers_the_bound() {
    let output = compare_program(
        "diamond-anonymous-wildcard",
        r#"package demo;
        import java.util.*;
        public class Main {
            static class Box<E> { E get() { return null; } }
            static class Num<N extends Number> { N n; }
            static class Pair<A, L extends List<A>> { }
            interface Op<A> { <B> A apply(java.util.function.IntFunction<B> f); }
            static <A> Op<A> lift(java.util.function.IntFunction<Op<A>> f) { return f.apply(7); }
            static <A> Op<A> op() {
                return lift((int arg) -> new Op<>() {
                    public <B> A apply(java.util.function.IntFunction<B> f) { return null; }
                });
            }
            public static void main(String[] args) {
                Box<?> b = new Box<>() { };
                Num<?> n = new Num<>() { };
                Pair<String, ?> p = new Pair<>() { };
                List<?> l = new ArrayList<>() { };
                System.out.println(b.getClass().getGenericSuperclass() + " "
                    + n.getClass().getGenericSuperclass() + " " + l.isEmpty() + " "
                    + p.getClass().getGenericSuperclass() + " " + (op() != null));
            }
        }"#,
    );
    assert_eq!(
        output,
        b"demo.Main$Box<java.lang.Object> demo.Main$Num<java.lang.Number> true \
          demo.Main$Pair<java.lang.String, java.util.List<java.lang.String>> true\n"
    );
}

#[test]
fn invalid_diamonds_match_javac() {
    compare_diagnostics(
        "diamond-invalid",
        &[(
            "Main.java",
            r#"class Main {
    static class Foo<E extends B<E>> {}
    static class B<V> {}
    static class F<E extends Number & Runnable> {}
    interface Both<E extends Number & Runnable> {}
    void m() {
        String s = new String<>("x");
        Foo<?> f = new Foo<>() {};
        F<?> g = new F<>() {};
        Object o = new Foo<>() {};
        Object both = new Both<>() {};
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn diamond_target_bounds_follow_the_instantiated_supertype() {
    compare_diagnostics(
        "diamond-projected-bounds",
        &[(
            "D.java",
            r#"class D {
    interface Out<A> {}
    interface Num<N extends Number> extends Out<N> {}
    static class Box<X extends Number> implements Out<X> { Box() {} Box(X x) {} }
    static class Pair<A extends Number, B> implements Out<java.util.Map<B, A>> {}
    Out<String> a = new Num<>() {};
    Out<String> b = new Box<>();
    Out<String> c = new Box<>(1) {};
    Out<java.util.Map<Integer, String>> d = new Pair<>() {};
    void use(Out<String> value) {}
    void test() { use(new Box<>()); }
}"#,
        )],
        &[],
    );
    compare_program(
        "diamond-projected-arguments",
        r#"package demo;
        public class Main {
            interface Out<A> {}
            interface Num<N extends Number> extends Out<N> {}
            static class Pair<A extends Number, B> implements Out<java.util.Map<B, A>> {}
            public static void main(String[] args) {
                Out<? super Integer> x = new Num<>() {};
                Out<java.util.Map<String, Long>> y = new Pair<>() {};
                System.out.println(x.getClass().getGenericInterfaces()[0]);
                System.out.println(y.getClass().getGenericSuperclass());
            }
        }"#,
    );
}

#[test]
fn member_diamond_uses_the_enclosing_instantiation() {
    compare_diagnostics(
        "diamond-enclosing-target",
        &[(
            "D.java",
            r#"class D<T> {
    class Box<U> { Box(U u) {} <V> Box(U u, V v) {} }
    void test(D raw, D<?> any, D<Integer> numbers) {
        D<?>.Box<String> a = new D.Box<>("");
        D<?>.Box<String> b = raw.new Box<>("");
        D<?>.Box<?> c = raw.new Box<>("", 1) {};
        D<String>.Box<Integer> d = numbers.new Box<>(1);
        D<String>.Box<Integer> e = any.new Box<>(1);
    }
}"#,
        )],
        &[],
    );
    compare_program(
        "diamond-inherited-enclosing",
        r#"package demo;
        public class Main<A> {
            class Box<B> { Box(A a, B b) {} }
            static class Strings extends Main<String> {}
            static <X, Y> Y value(Main<X>.Box<Y> box, Y y) { return y; }
            public static void main(String[] args) {
                Strings s = new Strings();
                Main<? extends CharSequence>.Box<Integer> b = s.new Box<>("", 1);
                System.out.println(value(s.new Box<>("", 1), 2));
                System.out.println(b != null);
            }
        }"#,
    );
}

#[test]
fn diamond_errors_inside_constructor_arguments_match_javac() {
    compare_diagnostics(
        "diamond-erroneous-constructor-argument",
        &[(
            "Main.java",
            r#"class Main<T> {
    class Inner {}
    static class Box<V> { <U> Box(U arg) {} }
    Main(int i) {}
    Main(boolean b) {}
    Main() { this(new Object<>()); }
    Main(long x) { this(new Box<>(x)); }
    Main(short x) { this(new Box<>(x) {}); }
    void test(Main<String> other) {
        other.new Inner<>(missing);
        new Object<>(() -> {});
        new Object<>(this::toString);
        new Object<>(true ? () -> {} : () -> {});
        new Object<>() { void extra() {} };
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn diamond_constructor_argument_bounds_match_javac() {
    compare_diagnostics(
        "diamond-constructor-bounds",
        &[(
            "Main.java",
            r#"class Box<T extends Number> {
    Box(T t) {}
    private Box(int a, int b) {}
}
class Pair<T extends Number> { Pair(T a, T b) {} }
class Var<T extends Number> { Var(T... items) {} }
class Main {
    void test() {
        Box<String> b = new Box<>("");
        Box<?> a = new Box<>("") {};
        new Pair<>("", true).toString();
        new Var<>("");
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn diamond_recovers_from_speculative_bound_failures() {
    let output = compare_program(
        "diamond-speculative-bound",
        r#"package demo;
        import java.util.*;
        import java.util.function.Function;
        public class Main {
            record Box<T extends Comparable<T>>(String value) {}
            record Entry<T>(Class<T> key, Function<String, Collection<T>> lookup) {}
            static Entry<?> entry(String s) {
                return new Entry<>(String.class, x -> {
                    String value = s;
                    return value == null ? new ArrayList<>() : List.of(value);
                });
            }
            public static void main(String[] args) {
                Box<?> box = new Box<>("ok");
                System.out.println(box.value() + entry("value").lookup().apply("").size());
            }
        }"#,
    );
    assert_eq!(output, b"ok1\n");
}

#[test]
fn anonymous_diamond_with_wildcard_target_infers_from_arguments() {
    let output = compare_program(
        "diamond-anonymous-arguments",
        r#"package demo;
        public class Main<X> {
            X x;
            Main(X x) { this.x = x; }
            <Z> Main(X x, Z z) { this.x = x; }
            public static void main(String[] args) {
                Main<?> a = new Main<>(1) { };
                Main<? extends Number> b = new Main<>(2L, "") { };
                Main<? super Integer> c = new Main<>(3) { };
                for (Main<?> m : java.util.List.of(a, b, c)) {
                    System.out.println(m.getClass().getGenericSuperclass() + " " + m.x);
                }
            }
        }"#,
    );
    assert_eq!(
        output,
        b"demo.Main<java.lang.Integer> 1\ndemo.Main<java.lang.Long> 2\ndemo.Main<java.lang.Integer> 3\n"
    );
}

#[test]
fn anonymous_diamond_argument_has_its_inferred_superclass_type() {
    compare_diagnostics(
        "diamond-anonymous-argument-type",
        &[(
            "demo/Main.java",
            r#"package demo;
            import java.util.*;
            abstract class Main<T> {
                abstract void m();
                void test() {
                    Collections.singletonList(new Main<>() { void m() { } }).get(0).m();
                    Collections.singletonList(new Main<>() { void m() { } private void n() { } }).get(0).n();
                    String s = Collections.singletonList(new Main<>() { void m() { } }).get(0);
                }
            }"#,
        )],
        &[],
    );
}

#[test]
fn anonymous_diamond_requires_accessible_type_arguments() {
    let api = r#"package p;
        public class Api<E> {
            private static class Secret {}
            public Api() {} public Api(E value) {}
            public static Secret secret() { return null; }
            public static void accept(Api<Secret[]> a) {}
            public static void nested(Api<java.util.List<? extends Hidden>> a) {}
            public static void inner(Api<Hidden.Member> a) {}
            public static void accessible(Api<Hidden.Nested> a) {}
            void sameNest() { accept(new Api<>() {}); }
        }
        class Hidden { public class Member {} public static class Nested {} }
    "#;
    let valid = r#"import p.Api; class Test { void run() {
        Api.accept(new Api<>());
        Api.nested(new Api<>());
        Api.accessible(new Api<>() {});
    } }"#;
    assert!(
        compare_diagnostics(
            "diamond-access-ok",
            &[("p/Api.java", api), ("Test.java", valid)],
            &[]
        )
        .is_empty()
    );
    let invalid = r#"import p.Api; class Test {
        Object field = new Api<>(Api.secret()) {};
        Object[] fields = {new Api<>(Api.secret()) {}, new Api<>(Api.secret()) {}};
        Object method() { return new Api<>(Api.secret()) {}; }
        void run() {
            Api.accept(  new Api<>() {});
            Api.nested( new Api<>() {});
            Api.inner(new Api<>() {});
            Object value = new Api<>(Api.secret()) {};
            value = new Api<>(Api.secret()) {};
            java.util.function.Supplier<Object> lambda = () -> new Api<>(Api.secret()) {};
        }
    }"#;
    let errors = compare_diagnostics(
        "diamond-access-errors",
        &[("p/Api.java", api), ("Test.java", invalid)],
        &[],
    );
    assert!(errors.contains("9 errors"));
}

#[test]
fn diamond_on_inner_classes_infers_inside_the_enclosing_type() {
    compare_program(
        "diamond-inner-wildcard",
        r#"package demo;
        public class Main<T> {
            class Box<V> {
                V value;
                Box(V value) { this.value = value; }
                <Z> Box(V value, Z z) { this.value = value; }
            }
            class Choice<V> {
                int which;
                Choice(V value) { which = 1; }
                Choice(String value) { which = 2; }
            }
            void test(Main<String> other) {
                Choice<?> first = new Choice<>("one");
                Main<String>.Choice<Number> second = other.new Choice<>("two");
                System.out.println(first.which + " " + second.which);
                Box<? extends Number> a = new Box<>(1);
                Box<?> b = new Main<T>.Box<>(2, "");
                Main<String>.Box<? super Integer> c = other.new Box<>(3);
                Box<? extends Number> d = new Box<>(4) {};
                Box<?> e = new Main<T>.Box<>(5, "") {};
                Main<String>.Box<? super Integer> f = other.new Box<>(6) {};
                System.out.println(a.value + " " + b.value + " " + c.value);
                System.out.println(d.getClass().getGenericSuperclass());
                System.out.println(e.getClass().getGenericSuperclass());
                System.out.println(f.getClass().getGenericSuperclass());
            }
            public static void main(String[] args) {
                new Main<Long>().test(new Main<String>());
            }
        }"#,
    );
}

#[test]
fn wildcard_capture_checks_the_declared_bound_of_an_inner_class() {
    let errors = compare_diagnostics(
        "diamond-inner-capture-bound",
        &[(
            "Outer.java",
            r#"class Outer<T> {
    class Inner<E extends T> { Inner(E value) {} }
    static void test(Outer<Number> o) {
        Outer<Number>.Inner<? extends Number> a = o.new Inner<>(1);
        Outer<Number>.Inner<? extends Number> b = null;
        Outer<Number>.Inner<?> c = o.new Inner<>(1);
        Outer<Number>.Inner<? super Integer> d = o.new Inner<>(1);
    }
}"#,
        )],
        &[],
    );
    assert!(errors.contains("2 errors"));
}

#[test]
fn anonymous_diamond_uses_the_final_invocation_target() {
    let output = compare_program(
        "diamond-anonymous-invocation-target",
        r#"package demo;
import java.util.List;
import java.util.function.Supplier;
public class Main {
    static class Box<T> {
        T value;
        protected Box() {}
        Box(T value) { this.value = value; }
        T get() { return value; }
    }
    static <U> Supplier<U> value(Box<U> x) {
        System.out.println(x.getClass().getGenericSuperclass());
        return () -> null;
    }
    static <U> U get(Supplier<U> f) { return f.get(); }
    static <T> List<T> list(Box<T> box) {
        System.out.println(box.getClass().getGenericSuperclass());
        return List.of();
    }
    static String pick(String s) { return "String"; }
    static String pick(Object o) { return "Object"; }
    public static void main(String[] args) {
        get(value(new Box<>() {}));
        List<String> strings = get(value(new Box<>() {}));
        List<Long> longs = get(() -> list(new Box<>() {}));
        System.out.println(pick(args.length == 0 ? new Box<>("x") {
            private String mine() { return "s"; }
        }.mine() : "z"));
        System.out.println(pick(args.length == 0 ? new Box<>("x") {}.get() : "z"));
    }
}"#,
    );
    assert!(output.ends_with(b"String\nString\n"));
}

#[test]
fn anonymous_interface_diamond_uses_its_lambda_result_context() {
    let output = compare_program(
        "diamond-interface-lambda",
        r#"package demo;
import java.util.function.Function;
import java.util.function.Supplier;
public class Main {
    interface Value<E> { E get(); }
    interface Numeric<E extends Number> {}
    static Object raw(Function f) { return f.apply(null); }
    static String type(Object value) {
        return value.getClass().getGenericInterfaces()[0].getTypeName();
    }
    public static void main(String[] args) {
        Object erased = raw(x -> { if (x == null) return new Value<>() {
            public String get() { return "raw"; }
        }; return null; });
        Supplier<Supplier<Value<String>>> nested = () -> () -> new Value<>() {
            public String get() { return "nested"; }
        };
        Numeric bounded = new Numeric<>() {};
        Numeric<? extends Integer> typed = new Numeric<>() {};
        System.out.println(type(erased) + " " + type(nested.get().get()));
        System.out.println(type(bounded) + " " + type(typed));
    }
}"#,
    );
    assert_eq!(
        output,
        b"demo.Main$Value<java.lang.Object> demo.Main$Value<java.lang.String>\n\
          demo.Main$Numeric<java.lang.Number> demo.Main$Numeric<java.lang.Integer>\n"
    );
}

#[test]
fn qualified_anonymous_superclass_must_be_denotable() {
    compare_diagnostics(
        "anonymous-enclosing-denotable",
        &[(
            "Main.java",
            r#"class Main<A,B> {
    class Inner<T> { class Leaf<X> {} }
    <T extends Runnable & Cloneable> Main<T,T> make(){return null;}
    static class Box<V> { Box(V v) {} }
    static class Source<V> { java.util.List<V> list; V value(){ return null; } }
    void f(Main<?,?> q, Main<?,?>.Inner<?> n, boolean b, Source<?> source) {
        new Box<>(source.value()) {};
        new Box<>(source.list) {};
        (q).new Inner<String>() {};
        n.new Leaf<>() {};
        make().new Inner<>() {};
        (b ? q : null).new Inner<>() { int value() { return missing; } };
        class Local { Object get() { return q.new Inner<String>() {}; } }
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn qualified_anonymous_classes_keep_denotable_signatures() {
    compare_program(
        "anonymous-enclosing-signatures",
        r#"package demo;
import java.util.List;
public class Main<T> {
    class Inner<V> { Inner() {} Inner(V v) {} }
    static void show(Object o) { System.out.println(o.getClass().getGenericSuperclass().getTypeName()); }
    static <U extends Main<?>> void run(U v, Main<?>[] a, Main<List<?>> nested, boolean b) {
        show(v.new Inner<String>() {});
        show(a[0].new Inner<>() {});
        show((b ? a[0] : v).new Inner<String>() {});
        show((switch(a.length){ default -> a[0]; }).new Inner<Long>() {});
        show(nested.new Inner<>() {});
        show(nested.new Inner<String>());
    }
    public static void main(String[] args) {
        run(new Main<>(), new Main<?>[]{new Main<>()}, new Main<>(), true);
    }
}"#,
    );
}

#[test]
fn diamond_selects_the_constructor_before_using_the_target() {
    compare_program(
        "diamond-constructor-selection",
        r#"package demo;
        public class Main<U> {
            class Box<T> {
                Box(T value) { System.out.print("T"); }
                Box(String value) { System.out.print("S"); }
            }
            static class Spread<T> {
                Spread(T... values) { System.out.print("T"); }
                Spread(String... values) { System.out.print("S"); }
            }
            static class Functions<T> {
                Functions(java.util.function.Function<String,Integer> f) { System.out.print("boxed"); }
                Functions(java.util.function.ToIntFunction<String> f) { System.out.print("int"); }
            }
            void run(Main<U> other) {
                new Functions<>((String s) -> s.length());
                Spread<Integer> spread = new Spread<>() {};
                java.util.TreeSet<String> sorted = new java.util.TreeSet<>((l, r) -> l.compareTo(r));
                sorted.add("a");
                System.out.println(spread.getClass().getGenericSuperclass());
                Box<? super Integer> a = new Box<>(null);
                Box<String> b = other.new Box<>(null);
                Box<? super Integer> c = new Box<>(null) {};
                Box<Number> d = other.new Box<>(null) {};
                System.out.println(c.getClass().getGenericSuperclass());
                System.out.println(d.getClass().getGenericSuperclass());
            }
            public static void main(String[] args) {
                Main<Long> m = new Main<>(); m.run(m);
            }
        }"#,
    );
}

#[test]
fn diamond_target_cannot_disambiguate_constructors() {
    compare_diagnostics(
        "diamond-constructor-ambiguity",
        &[(
            "Main.java",
            r#"class Main<T> {
            Main(T a, String b) {} Main(Integer a, Object b) {}
            static Main<Integer> test() { return new Main<>(null, null); }
            class Box<V> { Box(V v) {} Box(String s) {} }
            Box<String> testSuper(Main<T> m) { return m.new Box<>(null) {}; }
        }"#,
        )],
        &[],
    );
}

#[test]
fn diamond_overloads_from_a_binary_enclosing_class() {
    use common::{Workspace, javap, jdk, ravac, success};
    use std::fs;
    let workspace = Workspace::new("diamond-binary-constructors");
    let root = &workspace.0;
    fs::write(
        root.join("Outer.java"),
        r#"package api;
        public class Outer<T> {
            public class Box<V> {
                public Box(V v) { System.out.print("V"); }
                protected Box(String s) { System.out.print("S"); }
            }
        }"#,
    )
    .unwrap();
    fs::write(
        root.join("Main.java"),
        r#"package demo;
        import api.Outer;
        public class Main {
            public static void main(String[] args) {
                Outer<String> o = new Outer<>();
                Outer<String>.Box<? super Integer> a = o.new Box<>(null);
                Outer<String>.Box<? super Integer> b = o.new Box<>(null) {};
                System.out.print(b.getClass().getGenericSuperclass());
            }
        }"#,
    )
    .unwrap();
    let compile = |mut compiler: std::process::Command, out: &str| {
        success(
            jdk("javac")
                .current_dir(root)
                .args(["--release", "21", "-d", out, "Outer.java"]),
        );
        success(compiler.current_dir(root).args([
            "--release",
            "21",
            "-cp",
            out,
            "-d",
            out,
            "Main.java",
        ]));
        let classes = root.join(out);
        let signature: Vec<String> = javap(&classes, "demo.Main$1")
            .lines()
            .filter(|line| line.starts_with("Signature:") || line.starts_with("descriptor:"))
            .map(str::to_owned)
            .collect();
        (common::execute(&classes).stdout, signature)
    };
    assert_eq!(compile(ravac(), "ours"), compile(jdk("javac"), "reference"));
}

#[test]
fn anonymous_diamond_inherits_the_enclosing_callbacks_constraints() {
    let output = compare_program(
        "diamond-callback-constraints",
        r#"package demo;
import java.io.Serializable;
import java.util.function.Supplier;
public class Main<T> {
    class Box<V> implements Serializable { Box(V... values) {} }
    static <Z extends Serializable> Z from(Supplier<Z> body) { return body.get(); }
    static void show(Object value) { System.out.println(value.getClass().getGenericSuperclass()); }
    public static void main(String[] args) {
        Main<String> outer = new Main<>();
        Main<String>.Box<? super Long> lower = from(() -> outer.new Box<>() {});
        Main<String>.Box<? extends Number> upper = from(() -> {
            var local = outer;
            if (args.length == 0) return local.new Box<>() {};
            return local.new Box<>(1L) {};
        });
        show(lower);
        show(upper);
    }
}"#,
    );
    assert_eq!(output, b"demo.Main<java.lang.String>$Box<java.lang.Long>\ndemo.Main<java.lang.String>$Box<java.lang.Number>\n");
}

#[test]
fn callback_checks_anonymous_constructors_with_enclosing_bounds() {
    let workspace = common::Workspace::new("diamond-callback-constructor-bound");
    let file = workspace.0.join("Outer.java");
    std::fs::write(
        &file,
        r#"import java.util.function.Supplier;
class Outer<T> {
    class Box<V> { <Z extends V> Box(Z... args) {} }
    static <Z> Z from(Supplier<Z> body) { return body.get(); }
    void test(Outer<String> outer) {
        Outer<String>.Box<? extends Number> box = from(() -> outer.new Box<>() {});
    }
}"#,
    )
    .unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .args(["--release", "21"])
            .arg(&file)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
    }
}

#[test]
fn unchecked_anonymous_constructors_retarget_functional_arguments() {
    let src = r#"import java.util.*;
class D {
    interface I<V> { Integer apply(V v); }
    interface J<V> { int apply(V v); }
    static class Box<A> {
        <V> Box(I<V> f, List<A> a) {}
        <V extends Number> Box(J<Integer> f, List<V> a) {}
    }
    static class Outer<T> {
        class Inner<A> { <V> Inner(J<List<Integer>> j, List<V> a) {} }
    }
    static class Varargs<A> {
        <V> Varargs(List<V> list, J<? super Integer>... operations) {}
    }
    interface Op extends J<Integer> {}
    static class Bounded<A extends J<Integer>> {
        <V> Bounded(A a, A b, List<V> list) {}
    }
    static int onlyInteger(Integer n) { return 1; }
    void test(Outer<String> outer, int n) {
        Box<Integer> a = new Box<>(D::onlyInteger, new ArrayList()) {};
        Object c = outer.new Inner<>(x -> 1, new ArrayList()) {};
        Object b = new Bounded<>((Op)D::onlyInteger, x -> 1, new ArrayList()) {};
        Object d = new Box<>(switch(n) { default -> D::onlyInteger; }, new ArrayList()) {};
        Object v = new Varargs<>(new ArrayList(), D::onlyInteger) {};
    }
}"#;
    for flags in [vec![], vec!["-Xlint:unchecked"]] {
        compare_diagnostics("anonymous-unchecked-callback", &[("D.java", src)], &flags);
    }
}

#[test]
fn unchecked_anonymous_constructors_erase_the_generic_superclass() {
    let out = compare_program(
        "anonymous-unchecked-parent",
        r#"package demo;
import java.util.*;
public class Main<T> {
    interface J<T> { int apply(T x); }
    static class Box<A> { <V> Box(J<Integer> f, List<V> xs) { System.out.print(f.apply(2)); } }
    class Inner<A> { <V> Inner(J<Integer> f, List<V> xs) { System.out.print(f.apply(3)); } }
    static int integer(Integer n) { return n; }
    static int object(Object o) { return 4; }
    public static void main(String[] args) {
        Main<String> o = new Main<>();
        Object[] all = {
            new Box<>(Main::object, new ArrayList()) {},
            o.new Inner<>(Main::object, new ArrayList()) {},
            new Box<Integer>(Main::integer, new ArrayList()) {},
            new Box<>(Main::integer, new ArrayList<String>()),
            new Box<>(Main::integer, new ArrayList())
        };
        for (Object b : all) System.out.println(b.getClass().getGenericSuperclass().getTypeName());
    }
}"#,
    );
    assert!(out.starts_with(b"44222demo.Main$Box\n"));
}

#[test]
fn diamond_arguments_share_constraints_with_the_enclosing_call() {
    let output = compare_program(
        "diamond-enclosing-call",
        r#"package demo;
import java.util.*;
public class Main {
    static class Box<A> { A value; Box(A value) { this.value = value; } }
    static class Outer<A> { class Inner<B> { Inner(B value) {} } }
    static <T> String pair(T a, Box<T> box) { return a + ":" + box.value; }
    static <X extends CharSequence> int count(String label, List<X>... values) {
        return values.length;
    }
    static int select(Outer<String>.Inner<Number> value, int n) { return 1; }
    static <T> int select(Outer<String>.Inner<T> value, T... rest) { return 2; }
    static String mixed() { return pair(1, new Box<>("s")); }
    public static void main(String[] args) {
        Outer<String> outer = new Outer<>();
        System.out.println(mixed());
        System.out.println(count("lists", new ArrayList<>()));
        System.out.println(count("lists", new ArrayList<>(), new ArrayList<>()));
        System.out.println(select(outer.new Inner<>(1), 1));
        System.out.println(select(outer.new Inner<>("s"), "t"));
    }
}"#,
    );
    assert_eq!(output, b"1:s\n1\n2\n1\n2\n");
}

#[test]
fn sibling_poly_arguments_preserve_captured_constructor_bounds() {
    let workspace = common::Workspace::new("diamond-captured-siblings");
    let file = workspace.0.join("Test.java");
    std::fs::write(
        &file,
        r#"import java.util.*;
class Test {
    static class Box<T> { Box() {} Box(T x) {} }
    static class Sink<T> extends Box<T> { Sink(List<? super T> list) { super(null); } }
    static <T> Sink<T> sink(List<? super T> list) { return new Sink<>(list); }
    static class Num<X extends Number & Comparable<X>> extends Box<X> { Num() { super(null); } }
    static <T> void take(Box<? extends T> a, Box<T> b) {}
    static <T> void spread(Box<T> first, Box<T>... rest) {}
    void test(List<? super Integer> pool) {
        take(new Sink<>(pool), new Box<>("s"));
        take(sink(pool), new Box<>("s"));
        spread(new Num<>(), new Box<>());
    }
}"#,
    )
    .unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        let output = compiler
            .args(["--release", "21", "-XDrawDiagnostics"])
            .arg(&file)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("3 errors")
        );
    }
}

#[test]
fn standalone_diamond_projects_fresh_recursive_variables() {
    let out = compare_program(
        "diamond-fresh-recursive",
        r#"package demo;
        public class Main {
            static class Box<N extends Number & Comparable<N>> {
                String selected;
                Box(Object... values) { selected = "Object"; }
                @SafeVarargs Box(N... values) { selected = values.getClass().getComponentType().getName(); }
                N get() { return null; }
                void put(N n) {}
            }
            static class Independent<N extends Number & Comparable<N>> {
                @SafeVarargs <X extends Comparable<X>> Independent(X... values) {}
            }
            static <N extends Number & Comparable<N>> void run(N n) {
                var first = new Box<>();
                var second = new Box<>();
                first.put(null);
                Number read = second.get();
                Box<N> target = new Box<>();
                target.put(n);
                Independent<Integer> anon = new Independent<>() {};
                System.out.println(first.selected + " " + read + " " + anon.getClass().getGenericSuperclass());
            }
            public static void main(String[] args) { run(42); }
        }"#,
    );
    assert_eq!(
        out,
        b"java.lang.Number null demo.Main$Independent<java.lang.Integer>\n"
    );
    compare_diagnostics(
        "diamond-fresh-recursive-errors",
        &[(
            "Main.java",
            r#"class Main<A> {
    interface Mark<A> {}
    static class Cell<N extends Number & Comparable<N>> { N get(){return null;} void put(N n) {} }
    class Box<N extends Number & Comparable<N> & Mark<A>> {}
    void run(Main<String> outer) {
        var a = new Cell<>();
        a.put(1);
        new Cell<>().put(new Cell<>().get());
        Object invalid = outer.new Box<>() {};
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn mutually_recursive_diamond_bounds_use_their_declarations() {
    compare_diagnostics(
        "diamond-cross-bound-target",
        &[(
            "C.java",
            r#"class C {
    static class Pair<A extends Number & Comparable<B>,B extends Number & Comparable<A>> {}
    abstract static class Left extends Number implements Comparable<Right> {}
    abstract static class Right extends Number implements Comparable<Left> {}
    static class Chain<N extends Number & Comparable<N>> { <K extends N,U extends K> Chain() {} }
    static class Reverse<N extends Number & Comparable<N>> { <U extends K,K extends N> Reverse() {} }
    <X extends Number & Comparable<Y>,Y extends Number & Comparable<X>> Pair<X,Y> copy() {
        return new Pair<>();
    }
    @SuppressWarnings("unchecked")
    <X extends Number & Comparable<Y>,Y extends Number & Comparable<X>> Pair<Y,X> swap(Pair<X,Y> p) {
        return (Pair<Y,X>) p;
    }
    void test() {
        new Reverse<>();
        new Chain<>();
        Object bad = (Pair<?,? extends Right>) new Pair<>();
    }
}"#,
        )],
        &[],
    );
}

#[test]
fn recursive_member_diamond_uses_constructor_bounds_from_its_declaration() {
    use common::{Workspace, execute, jdk, ravac, success};
    let w = Workspace::new("diamond-shadowed-constructor-bound");
    std::fs::write(
        w.0.join("Host.java"),
        r#"package demo;
        public class Host<T> {
            interface F<A> { String apply(A value); }
            class M<T> {
                class Value<X extends Comparable<X>> {
                    String chosen;
                    <U extends M<?>> Value(U u) { chosen = "member"; }
                    Value(Object u) { chosen = "object"; }
                }
                class Callback<X extends Comparable<X>> {
                    String chosen;
                    <U extends M<?> & Comparable<U>> Callback(F<U> f) { chosen = f.apply(null); }
                }
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        w.0.join("Main.java"),
        r#"package demo;
        public class Main {
            static String pick(Host<String>.M<?> x) { return "member"; }
            static String pick(Object x) { return "object"; }
            public static void main(String[] args) {
                Host<String> h = new Host<>();
                Host<String>.M<Integer> m = h.new M<>();
                var first = m.new Value<>(m);
                Host<String>.M<Integer>.Callback<String> second = m.new Callback<>(q -> pick(q));
                var third = m.new Callback<String>(q -> pick(q));
                System.out.println(first.chosen + "/" + second.chosen + "/" + third.chosen);
            }
        }"#,
    )
    .unwrap();
    for (mode, expected) in [("source", "member"), ("binary", "object")] {
        for (mut compiler, label) in [(jdk("javac"), "javac"), (ravac(), "ravac")] {
            let out = w.0.join(format!("{mode}-{label}"));
            compiler
                .current_dir(&w.0)
                .args(["--release", "21", "-d"])
                .arg(&out);
            if mode == "binary" {
                success(
                    jdk("javac")
                        .current_dir(&w.0)
                        .args(["--release", "21", "-d"])
                        .arg(&out)
                        .arg("Host.java"),
                );
                compiler.arg("-cp").arg(&out);
            } else {
                compiler.arg("Host.java");
            }
            success(compiler.arg("Main.java"));
            assert_eq!(
                execute(&out).stdout,
                format!("{expected}/{expected}/{expected}\n").as_bytes(),
                "{mode} {label}"
            );
        }
    }
}

#[test]
fn diamond_argument_errors_retain_the_inference_variables() {
    let source = r#"import java.util.List;
        class C<Y> {
            class Box<X> { <Z> Box(List<X> xs, List<Y> ys, Z z) {} }
            static class Many<X> { Many(String s) {} Many(Integer i, X x) {} }
            static class Var<X> { @SafeVarargs Var(Integer i, List<X>... xs) {} }
            void use(List<Integer> ints) {
                new Box<>(1, ints, this);
                new Box<>(ints, ints, this);
                new Many<>(true, 1);
                new Var<>(1, 3);
                new Var<>("", ints);
            }
        }"#;
    for mode in ["compact", "verbose"] {
        compare_diagnostics(
            &format!("diamond-argument-errors-{mode}"),
            &[("C.java", source)],
            &[&format!("-Xdiags:{mode}")],
        );
    }
}

#[test]
fn compact_diamond_mismatches_preserve_expression_and_capture_details() {
    compare_diagnostics(
        "diamond-compact-details",
        &[(
            "C.java",
            r#"import java.util.List;
            class C<T> {
                C(List<T> a, List<String> b) {}
                void test(boolean flag, List<?> wild) {
                    new C<>(null, flag ? 2 : null);
                    new C<>(null, wild);
                }
            }"#,
        )],
        &[
            "-Xdiags:compact",
            "--diags=formatterOptions=where,simpleNames,disambiguateTvars",
        ],
    );
}

#[test]
fn diamond_overloads_check_explicit_lambdas_only_for_potential_compatibility() {
    let out = compare_program(
        "diamond-explicit-lambda-overload",
        r#"package demo;
        interface I { void bar(String t); }
        public class Main<T> {
            Main(String x) { System.out.println("String"); }
            Main(T x) { System.out.println("T"); }
            Main(T x, String... strings) { System.out.println("varargs"); }
            static void one(Main<I> c) {}
            public static void main(String[] args) {
                one(new Main<>((String s) -> { }));
            }
        }"#,
    );
    assert_eq!(out, b"T\n");
}

#[test]
fn failed_diamonds_are_erroneous_qualifiers() {
    let diagnostics = compare_diagnostics(
        "diamond-erroneous-qualifier",
        &[(
            "X.java",
            r#"public class X<T> {
                X(T t) {}
                X() {}
                class Y<K> { <A> Y(T t, K k) {} }
                void m() {
                    X<Integer>.Y<String> a = new X<>(1, 1).new Y<>();
                    X<Integer>.Y<String> b = new X<>(1).new <String> Y<>(1, "");
                    System.out.println(T.class);
                    System.out.println(T[].class);
                }
            }"#,
        )],
        &["-XDrawDiagnostics"],
    );
    assert!(!diagnostics.contains("inner.raw.param"));
    assert!(diagnostics.contains("X<java.lang.Integer>.Y<K>"));
    assert!(!diagnostics.contains("ref.ambiguous"));
}

#[test]
fn diamonds_with_stuck_lambdas_fail_in_the_check_phase() {
    compare_diagnostics(
        "diamond-stuck-lambda-check-phase",
        &[(
            "X.java",
            r#"import java.util.AbstractMap.SimpleEntry;
            public class X {
                static void a(String s) { Object o = new SimpleEntry<>(s, q -> 1); }
                static void b(String s) { m(new SimpleEntry<>(s, q -> 1)); }
                static <T> void m(T t) {}
                static void d(String s) { n(new SimpleEntry<>(s, q -> 1)); }
                static void n(Object t) {}
                static void e(String s) { SimpleEntry<String, Object> o = new SimpleEntry<>(s, q -> 1); }
            }"#,
        )],
        &[],
    );
}

#[test]
fn nested_diamond_cycles_resolve_before_their_dependents_in_overloads() {
    compare_diagnostics(
        "nested-diamond-overload-cycle",
        &[(
            "A.java",
            r#"interface PS<KI, VI> { }
interface FPS<KI, VI> { }
class CK<A, B> { }
class SJ<KL, KR> implements PS<CK<KR, KL>, KL> { SJ(KR g) { } }
class Params<KI, VI> {
    Params(PS<KI, VI> p) { }
    Params(FPS<KI, VI> p) { }
}
class Node<K, V> { Node(Params<K, V> p) { } }
class A<K, KO> {
    static <X, Y> Params<X, Y> id(Params<X, Y> p) { return null; }
    void m(KO g) {
        Params<CK<KO, K>, K> p = id(new Params<>(new SJ<>(g)));
        Node<CK<KO, K>, K> n = new Node<>(new Params<>(new SJ<>(g)));
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn sibling_diamonds_take_their_targets_from_the_joint_inference() {
    compare_diagnostics(
        "sibling-diamond-open-parameters",
        &[(
            "A.java",
            r#"import java.util.concurrent.Executor;
import java.util.function.Function;
interface Procedure<T> { void value(T t); }
interface ProcedureFactory<T> { T create(); }
interface Combiner<T> { void combine(T t); }
abstract class APC<BT> implements Combiner<BT> { }
class M<V> { }
class A {
    static <T, BT extends Procedure<? super T>> void forEach(Iterable<T> it, BT p, int a, int b, Executor e) { }
    static <T, BT extends Procedure<? super T>> void forEach(Iterable<T> it, ProcedureFactory<BT> f, Combiner<BT> c, int a, Executor e) { }
    static <T, V> M<V> sum(Iterable<T> it, Function<? super T, ? extends V> g) {
        M<V> r = new M<>();
        forEach(it, new SP<>(g), new SC<>(r), 1, null);
        return r;
    }
    static final class SP<T, V> implements Procedure<T>, ProcedureFactory<SP<T, V>> {
        SP(Function<? super T, ? extends V> g) { }
        public void value(T t) { }
        public SP<T, V> create() { return null; }
    }
    static final class SC<T, V> extends APC<SP<T, V>> {
        SC(M<V> r) { }
        public void combine(SP<T, V> t) { }
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn diamond_lambda_arguments_returning_captures_type_against_the_wildcards() {
    common::compare_class_files(
        "diamond-lambda-capture-result",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.*;
import java.util.function.*;
interface RM<R, E> { E map(R r); }
interface Fields<R> { RM<R, ?> mapper(int i); <U> RM<R, U> mapper(int i, Class<? extends U> c); }
class D<R, E> implements RM<R, E> {
    final Function<Fields<R>, RM<R, E>> init;
    D(Function<Fields<R>, RM<R, E>> init) { this.init = init; }
    public E map(R r) { return null; }
}
interface Mappers<R> {
    default RM<R, ?> mapper(int i) { return new D<>(t -> t.mapper(i)); }
}
interface PS<A, B, C, X> {}
interface Change<T> {}
interface AggSupplier<K, V, T> extends PS<K, V, K, Change<T>> {}
class Params<A, B, C, X> { Params(PS<A, B, C, X> p, String n) {} }
class Node<K, V> { Node(String n, Params<?, ?, ?, ?> p) {} }
class Nodes {
    static <K> Node<K, ?> node(AggSupplier<K, ?, ?> a) { return new Node<>("x", new Params<>(a, "x")); }
}
public class Main implements Mappers<String> {
    static class Box<T, X> { final Function<T, List<X>> f; Box(Function<T, List<X>> f) { this.f = f; } }
    static List<?> list(String s) { return List.of(s, s); }
    static Box<String, ?> implicit() { return new Box<>(t -> list(t)); }
    public static void main(String[] args) {
        System.out.println(implicit().f.apply("a"));
        System.out.println(Objects.nonNull(((D<String, ?>) new Main().mapper(1)).init));
        System.out.println(Objects.nonNull(Nodes.node(null)));
    }
}
"#,
        )],
        &["demo/Main", "demo/Main$Box", "demo/Mappers", "demo/D", "demo/Nodes"],
    );
}

#[test]
fn constructor_with_independent_recursive_bound_preserves_lambda_input() {
    let result = compare_program(
        "diamond-recursive-constructor",
        r#"package demo;
import java.util.*;
class Main {
    record Item<T>(T value) {}
    static class Order<T extends CharSequence> {
        final Comparator<Item<T>> cmp;
        <U extends Comparable<U>> Order(Comparator<Item<T>> cmp) { this.cmp = cmp; }
    }
    public static void main(String[] args) {
        List<Order<String>> orders = List.of(
            new Order<>(Comparator.comparing((Item<String> i) -> i.value().length())),
            new Order<String>(Comparator.comparing(i -> i.value().length())));
        for (Order<String> order : orders)
            System.out.println(order.cmp.compare(new Item<>("a"), new Item<>("bb")));
    }
}"#,
    );
    assert_eq!(result, b"-1\n-1\n");
}

const RETURNED_DIAMOND_TYPES: &str = r#"
    record Box<A, B>(List<A> data, B extra) {
        <T> Box(List<T> l, Function<T, A> f) { this(l.stream().map(f).toList(), (B) null); }
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
"#;

#[test]
fn returned_diamonds_take_type_arguments_from_the_enclosing_call_target() {
    let source = r#"package demo;
import java.util.*;
import java.util.concurrent.Callable;
import java.util.function.*;
public class Main {
    TYPES
    interface Action<E extends Exception> { void run() throws E; }
    static class Spread<A, B> {
        final List<A> values = new ArrayList<>();
        Spread(Function<String, A> f, String... s) { for (String x : s) values.add(f.apply(x)); }
    }
    static <E extends Exception> void call(Action<E> r) throws E { r.run(); }
    static <R> R call(Callable<R> r) {
        try { return r.call(); } catch (Exception e) { throw new RuntimeException(e); }
    }
    static Box<Integer, Void> expression(List<String> in) {
        return run(() -> new Box<>(in, k -> k.length()));
    }
    static Box<Integer, Void> block(List<String> in) {
        return run(() -> { return new Box<>(in, k -> k.length()); });
    }
    static Box<Integer, Void> scopes(List<String> in) {
        return run(() -> {
            if (in.size() > 1) { String n = "xyz"; return new Box<>(in, k -> k.length() + n.length()); }
            int n = 2;
            return new Box<>(in, k -> k.length() * n);
        });
    }
    static Box<Integer, Void> local(List<String> in) {
        Box<Integer, Void> b = run(() -> { return new Box<>(in, k -> k.length()); });
        return b;
    }
    // Selects the function constructor, which rejects null when run.
    static Box<Integer, Void> nullArgument() {
        return run(() -> { return new Box<>(List.of(1), null); });
    }
    static Box<Integer, Void> overloaded(List<String> in) {
        return call(() -> { List<String> all = in; return new Box<>(all, k -> k.length()); });
    }
    static Box<Integer, Void> parameter(List<String> in) {
        return Optional.of(in).<Box<Integer, Void>>map(x -> new Box<>(x, k -> k.length())).get();
    }
    static Box<Box<Integer, Void>, Void> nested(List<String> in) {
        return new Box<>(in, k -> new Box<>(List.of(k), q -> q.length()));
    }
    static Box<Box<Integer, Void>, Void> nestedInCall(List<String> in) {
        return run(() -> new Box<>(in, k -> new Box<>(List.of(k), q -> q.length())));
    }
    static Spread<Integer, Void> spread() {
        return run(() -> new Spread<>(k -> k.length(), "a", "bc"));
    }
    static TreeMap<String, Integer> sorted() {
        TreeMap<String, Integer> map = run(() -> new TreeMap<>((a, b) -> b.compareTo(a)));
        map.put("a", 1);
        map.put("b", 2);
        return map;
    }
    public static void main(String[] args) {
        List<String> in = List.of("ab", "cde");
        System.out.println(expression(in) + " " + block(in) + " " + local(in));
        System.out.println(scopes(in) + " " + scopes(List.of("abcd")));
        System.out.println(overloaded(in) + " " + parameter(in));
        System.out.println(nested(in) + " " + nestedInCall(in));
        System.out.println(spread().values + " " + sorted());
    }
}
"#
    .replace("TYPES", RETURNED_DIAMOND_TYPES);
    compare_program("diamond-returned-target", &source);
}

#[test]
fn unchecked_returned_diamonds_leave_the_enclosing_call_checked() {
    compare_program(
        "diamond-returned-unchecked",
        r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
public class Main {
    static class Num<A extends Number, B> {
        final A a;
        Num(List<String> l, Function<String, A> f) { a = f.apply(l.get(0)); }
    }
    static class Cmp<A extends Comparable<A>> {
        final A a;
        Cmp(Function<String, A> f) { a = f.apply(""); }
        void show() { System.out.println(a); }
    }
    static <T> List<T> wrap(Supplier<T> s) { return List.of(s.get()); }
    public static void main(String[] args) {
        List raw = List.of("abc");
        var implicit = wrap(() -> new Num<>(raw, k -> 7));
        Num a = implicit.get(0);
        var explicit = wrap(() -> new Num<>(raw, (String k) -> 8));
        Num b = explicit.get(0);
        var nested = wrap(() -> new ArrayList<>(List.copyOf(raw)));
        List c = nested.get(0);
        System.out.println(a.a + " " + b.a + " " + c);
        // The callback's raw result makes the diamond unchecked.
        Comparable value = "x";
        var callback = wrap(() -> new Cmp<>(k -> value));
        callback.get(0).show();
        Stream.of("y").map(x -> new Cmp<>(k -> value)).forEach(v -> v.show());
    }
}"#,
    );
}

#[test]
fn returned_diamonds_must_fit_the_enclosing_call_target() {
    let source = |body: &str| {
        format!(
            "import java.util.*;\nimport java.util.function.*;\nclass Main {{{RETURNED_DIAMOND_TYPES}\
             static Box<Integer, Void> m(List<String> in) {{ return {body}; }}\n}}\n"
        )
    };
    let workspace = common::Workspace::new("diamond-returned-mismatch");
    let file = workspace.0.join("Main.java");
    for body in [
        "run(() -> { return new Box<>(in, k -> k.trim()); })",
        "run(() -> new Box<>(in, k -> k.trim()))",
        "run(() -> { return new Box<>(List.of(1), \"x\"); })",
        "run(() -> new Box<>(List.of(\"x\"), (Void) null))",
    ] {
        std::fs::write(&file, source(body)).unwrap();
        // The messages name different inference variables. Compare the error and its position.
        let errors = [common::jdk("javac"), common::ravac()].map(|mut compiler| {
            let output = compiler
                .args(["-XDrawDiagnostics", "-d"])
                .arg(workspace.0.join("out"))
                .arg(&file)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{body}");
            let text = String::from_utf8(output.stderr).unwrap();
            text.lines()
                .filter_map(|l| l.split_once(": compiler.err.prob.found.req: "))
                .map(|(position, _)| position.to_string())
                .collect::<Vec<_>>()
        });
        assert_eq!(errors[0].len(), 1, "{body}");
        assert_eq!(errors[1], errors[0], "{body}");
    }
    // The callback's parameter has its inferred type.
    compare_diagnostics(
        "diamond-returned-callback-error",
        &[(
            "Main.java",
            &source("run(() -> { return new Box<>(in, k -> k.missing()); })"),
        )],
        &[],
    );
}

#[test]
fn nested_returned_diamonds_with_overloaded_constructors_compile_quickly() {
    let mut expression = "1".to_string();
    // Only the target can determine the first type argument of Q.
    let mut targeted = "1".to_string();
    let mut target = "Integer".to_string();
    for _ in 0..40 {
        expression = format!("new P<>(() -> {expression})");
        targeted = format!("new Q<>(k -> k.length(), {targeted})");
        target = format!("Q<Function<String, Integer>, {target}>");
    }
    let workspace = common::Workspace::new("diamond-returned-nested");
    let file = workspace.0.join("Main.java");
    std::fs::write(
        &file,
        format!(
            "import java.util.function.*;\nclass Main {{\n\
             static class P<A> {{ P(Supplier<A> s) {{}} P(A a) {{}} }}\n\
             static <T> T run(Supplier<T> s) {{ return s.get(); }}\n\
             static class Q<A, B> {{ Q(A a, B b) {{}} Q(A a, java.util.ArrayList<B> b) {{}} }}\n\
             static Object m() {{ return run(() -> {expression}); }}\n\
             static {target} n() {{ return {targeted}; }}\n}}\n"
        ),
    )
    .unwrap();
    // Inferring each level twice would take 2^40 steps.
    let output = common::ravac()
        .arg("-d")
        .arg(workspace.0.join("out"))
        .arg(&file)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn returned_anonymous_diamonds_take_type_arguments_from_the_enclosing_call_target() {
    compare_program(
        "diamond-returned-anonymous",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class One<A, B> {
        final A a;
        One(Function<String, A> f) { a = f.apply("abc"); }
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static <T, R> R map(T t, Function<T, R> f) { return f.apply(t); }
    static One<Integer, Void> implicit() { return run(() -> new One<>(k -> k.length()) { }); }
    static One<Integer, Void> explicit() { return run(() -> new One<>((String k) -> k.length()) { }); }
    static One<Integer, Void> reference() { return run(() -> new One<>(String::length) { }); }
    static One<Integer, Void> block() {
        return run(() -> { int n = 2; return new One<>(k -> { return k.length() * n; }) { }; });
    }
    static One<Integer, Void> parameter() { return map("z", z -> new One<>(k -> k.length() + z.length()) { }); }
    static TreeMap<String, Integer> sorted() { return run(() -> new TreeMap<>((x, y) -> y.compareTo(x)) { }); }
    public static void main(String[] args) {
        for (var one : List.of(implicit(), explicit(), reference(), block(), parameter()))
            System.out.println(one.a + " " + one.getClass().getGenericSuperclass());
        TreeMap<String, Integer> map = sorted();
        map.put("a", 1);
        map.put("b", 2);
        System.out.println(map + " " + map.getClass().getGenericSuperclass());
    }
}"#,
    );
}

#[test]
fn returned_diamonds_lift_conditional_and_switch_arguments() {
    compare_program(
        "diamond-returned-branches",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <T> T run(Supplier<T> s) { return s.get(); }
    static ArrayList<Integer> diamonds(boolean b) {
        return run(() -> new ArrayList<>(b ? new ArrayList<>() : new LinkedList<>(List.of(1))));
    }
    static ArrayList<Integer> calls(boolean b) { return run(() -> new ArrayList<>(b ? List.of() : List.of(1))); }
    static TreeMap<String, Integer> callbacks(int n) {
        return run(() -> new TreeMap<>(switch (n) {
            case 0 -> (x, y) -> x.compareTo(y);
            default -> { int z = -1; yield (x, y) -> z * x.compareTo(y); }
        }));
    }
    public static void main(String[] args) {
        System.out.println(diamonds(true) + " " + diamonds(false) + " " + calls(true) + " " + calls(false));
        for (int n = 0; n < 2; n++) {
            TreeMap<String, Integer> map = callbacks(n);
            map.put("a", 1);
            map.put("b", 2);
            System.out.println(map);
        }
    }
}"#,
    );
}

#[test]
fn returned_diamonds_select_constructors_by_applicability_alone() {
    compare_program(
        "diamond-returned-selection",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Pair<A, B> {
        A a;
        B b;
        Pair(Function<String, A> f, Object... rest) { }
        Pair(A a, B b) { this.a = a; this.b = b; }
    }
    static class Many<A> {
        A[] all;
        @SafeVarargs Many(A... all) { this.all = all; }
        Many(List<A> list) { }
    }
    static class Link<A> {
        A a;
        Link(A a, Function<? super A, ? extends A> next) { this.a = next.apply(a); }
        <S extends A> Link(S s, Supplier<S> q) { a = s; }
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static Pair<Function<String, Integer>, String> pair() { return run(() -> new Pair<>(k -> k.length(), "b")); }
    static Many<Function<String, Integer>> many() { return run(() -> new Many<>(k -> k.length(), k -> 2)); }
    static Many<Supplier<Integer>> single() { return run(() -> new Many<>(() -> 3)); }
    static Link<Number> link() { return run(() -> new Link<>(1, x -> 2.5)); }
    public static void main(String[] args) {
        System.out.println(pair().a.apply("abc") + pair().b);
        System.out.println(many().all[0].apply("abcd") + " " + many().all[1].apply(""));
        System.out.println(single().all[0].get() + " " + link().a);
    }
}"#,
    );
}

#[test]
fn unchecked_returned_diamonds_leave_no_variables_in_the_enclosing_call() {
    compare_program(
        "diamond-returned-unchecked-bound",
        r#"package demo;
import java.util.*;
import java.util.stream.*;
public class Main {
    static class Sorted<A extends Comparable<? super A>> {
        final List<A> list;
        Sorted(Collection<? extends A> values) { list = new ArrayList<>(values); Collections.sort(list); }
    }
    static Map<String, Sorted<String>> collect(List<String> in, List raw) {
        return in.stream().collect(Collectors.toMap(x -> x, x -> new Sorted<>(raw)));
    }
    public static void main(String[] args) {
        System.out.println(collect(List.of("k"), List.of("b", "a")).get("k").list);
    }
}"#,
    );
}

#[test]
fn diamond_constructor_phases_do_not_depend_on_the_target() {
    compare_program(
        "diamond-constructor-phases",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Pick<A> {
        Pick(A a, long n) { System.out.println("long"); }
        Pick(A a, Object o) { System.out.println("Object"); }
        Pick(A a, int... rest) { System.out.println("int..."); }
    }
    static class Nested<A, B> {
        Nested(A a, B... rest) { System.out.println("B..."); }
        Nested(List<A> a, B b) { System.out.println("List"); }
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static Nested<Function<String, Integer>, Nested<Function<String, Integer>, Integer>> nested() {
        return new Nested<>(k -> k.length(), new Nested<>(j -> j.length(), 1) { });
    }
    public static void main(String[] args) {
        Pick<Function<String, Integer>> direct = new Pick<>(k -> k.length(), 1);
        Pick<Function<String, Integer>> returned = run(() -> new Pick<>(k -> k.length(), 1));
        Pick<Function<String, Integer>> text = run(() -> new Pick<>(k -> k.length(), "x"));
        nested();
    }
}"#,
    );
}

#[test]
fn unchecked_returned_anonymous_diamonds_keep_their_class_type() {
    compare_program(
        "diamond-returned-anonymous-unchecked",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Mapped<A> { Mapped(List<A> list, Function<A, A> f) { } }
    static <T> T run(Supplier<T> s) { return s.get(); }
    public static void main(String[] args) {
        List raw = List.of("a");
        System.out.println(run(() -> new Mapped<>(raw, k -> k) { public int q = 4; }).q);
    }
}"#,
    );
}

#[test]
fn recursive_diamond_bounds_allow_nested_empty_list() {
    let output = compare_program(
        "diamond-recursive-empty-list",
        r#"package demo;
        import java.util.*;
        public class Main<P extends Comparable<P>, S extends List<P>> {
            private final List<? extends S> items;
            Main(List<? extends S> items) { this.items = items; }
            int count() { return items.size(); }
            public static void main(String[] args) {
                System.out.println(new Main<>(Collections.emptyList()).count());
            }
        }"#,
    );
    assert_eq!(output, b"0\n");
}

#[test]
fn fresh_diamond_variables_preserve_argument_bounds() {
    use common::{Workspace, jdk, ravac};
    let work = Workspace::new("diamond-recursive-list-conflict");
    for declaration in [
        r#"class A<P extends Comparable<P>, S extends Comparable<S>> {
            A(List<S> items) {}
            static Object make() { return new A<>(Collections.emptyList()); }
        }"#,
        r#"class A<P extends Comparable<P>, S extends P> {
            A(List<? extends S> items) {}
            static Object make() { return new A<>(Collections.emptyList()); }
        }"#,
        r#"class A<P extends Number & Comparable<P>, S extends Comparable<S>> {
            A(P value, List<? super P> items) {}
            static <V extends Comparable<? super V>> V one() { return null; }
            static A<?, ?> make() { return new A<>(one(), (List<Object>) null); }
        }"#,
    ] {
        let source = format!("import java.util.*;\n{declaration}");
        std::fs::write(work.0.join("A.java"), &source).unwrap();
        for mut compiler in [jdk("javac"), ravac()] {
            let output = compiler.current_dir(&work.0).arg("A.java").output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{source}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains("make"), "{error}");
        }
    }
}

#[test]
fn unchecked_single_argument_anonymous_diamonds_keep_their_class_type() {
    compare_program(
        "diamond-returned-anonymous-raw",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static <T> T run(Supplier<T> s) { return s.get(); }
    static List<String> list(List raw) { return run(() -> new ArrayList<>(raw) { }); }
    public static void main(String[] args) {
        List raw = List.of("a");
        System.out.println(run(() -> new ArrayList<>(raw) { public int q = 4; }).q);
        System.out.println(Optional.of(1).map(z -> new ArrayList<>(raw) { int q = z; }).get().q);
        System.out.println(list(raw));
    }
}"#,
    );
}

#[test]
fn unchecked_callbacks_erase_the_nested_call_only() {
    compare_program(
        "call-returned-unchecked-callback",
        r#"package demo;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
public class Main {
    static class Box<A> { void show() { System.out.println("show"); } }
    static <A extends Comparable<A>> Box<A> bounded(Function<String, A> f) { return new Box<>(); }
    static <A> Box<A> list(Function<String, List<A>> f) { return new Box<>(); }
    static <T> List<T> wrap(Supplier<T> s) { return List.of(s.get()); }
    static Box<String> checked(List raw) { return wrap(() -> list(k -> raw)).get(0); }
    public static void main(String[] args) {
        Comparable raw = "a";
        List rawList = List.of(raw);
        wrap(() -> bounded(k -> raw)).get(0).show();
        wrap(() -> list(k -> rawList)).get(0).show();
        Stream.of("x").map(x -> bounded(k -> raw)).forEach(v -> v.show());
        checked(rawList).show();
    }
}"#,
    );
}

#[test]
fn qualified_diamonds_capture_the_outer_type() {
    compare_program(
        "diamond-qualified-capture",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Out<O> {
        O o;
        Out(O o) { this.o = o; }
        class In<A> {
            A a;
            O outer = o;
            In(Function<O, A> f) { a = f.apply(o); }
            In(A a, int n) { this.a = a; }
        }
        class Sub<A extends O> { A a; }
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static Out<? extends Number>.In<Integer> returned(Out<? extends Number> w) {
        return run(() -> w.new In<>(o -> o.intValue()));
    }
    public static void main(String[] args) {
        Out<? extends Number> w = new Out<>(2.5);
        System.out.println(returned(w).a + " " + run(() -> w.new In<>(List.of(1), 0)).a.get(0));
        Number same = run(() -> w.new In<>(o -> o)).a;
        Number outer = run(() -> w.new In<>("x", 1)).outer;
        Number bound = w.new Sub<>().a;
        System.out.println(same + " " + outer + " " + bound);
    }
}"#,
    );
    compare_diagnostics(
        "diamond-qualified-capture-errors",
        &[("T.java", r#"import java.util.*;
class T {
    static class Out<O> { O o; List<O> os; class In<A> { In(A a, O o) { } In(List<O> l, A a) { } } }
    void m(Out<? extends Number> w) {
        w.new In<>(1, w.o);
        w.new In<>(w.os, 1);
    }
}"#)],
        &[],
    );
}

#[test]
fn anonymous_diamond_arguments_take_their_target_from_the_call() {
    compare_program(
        "diamond-argument-anonymous",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Pick<A> {
        A a;
        Pick(A a, long n) { this.a = a; }
        Pick(A a, Object o) { this.a = a; System.out.println("Object"); }
    }
    static class Many<A> { A[] all; @SafeVarargs Many(A... all) { this.all = all; } }
    static <T> T id(T t) { return t; }
    static Pick<Function<String, Integer>> argument() { return id(new Pick<>(k -> k.length(), 1) { }); }
    static Many<Pick<Function<String, Integer>>> variable() {
        return new Many<>(new Pick<>(k -> k.length(), 1) { }, new Pick<>(String::length, "x") { });
    }
    @SafeVarargs static void fixed(Pick<Function<String, Integer>>... all) {
        System.out.println(all[0].a.apply("abcd"));
    }
    public static void main(String[] args) {
        System.out.println(argument().a.apply("a") + " " + variable().all[1].a.apply("ab"));
        fixed(new Pick<>(k -> k.length(), 1) { });
    }
}"#,
    );
}

#[test]
fn applicable_diamond_constructors_end_the_phases_without_a_target() {
    compare_program(
        "diamond-phases-untargeted",
        r#"package demo;
import java.util.function.*;
public class Main {
    static class Pair<A, B> {
        Pair(A a, B b) { System.out.println("fixed"); }
        Pair(Function<String, A> f, Object... rest) { System.out.println("variable"); }
    }
    static class Strict<A> {
        Strict(A a, boolean b) { System.out.println("boolean"); }
        Strict(Function<String, A> f, Boolean b) { System.out.println("Boolean"); }
    }
    static class Bounded<A> {
        <X extends A> Bounded(X x, int n) { System.out.println("int"); }
        <X> Bounded(A a, X x) { System.out.println("X"); }
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static Pair<Function<String, Integer>, Pair<Function<String, Integer>, Integer>> nested() {
        return new Pair<>((String k) -> k.length(), new Pair<>((String j) -> j.length(), 1));
    }
    public static void main(String[] args) {
        nested();
        Strict<Function<String, Integer>> direct = new Strict<>(k -> 1, true);
        Strict<Function<String, Integer>> returned = run(() -> new Strict<>(k -> 1, true));
        Bounded<Function<String, Integer>> anonymous = run(() -> new Bounded<>(k -> k.length(), "a") { });
    }
}"#,
    );
}

#[test]
fn recursive_diamond_callbacks_accept_wildcard_targets() {
    compare_program(
        "diamond-recursive-wildcard-target",
        r#"package demo;
import java.util.function.*;
public class Main {
    static class Sorted<A extends Comparable<A>> {
        Function<A, A> f;
        Sorted(Function<A, A> f) { this.f = f; }
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
    static Sorted<?> block(boolean b) {
        return run(() -> { if (b) return new Sorted<>(k -> k); return new Sorted<>(k -> { k.compareTo(k); return k; }); });
    }
    static Sorted<?> mixed(boolean b, Sorted<String> s) { return run(() -> b ? new Sorted<>(k -> k) : s); }
    public static void main(String[] args) {
        Sorted<? extends Number> direct = new Sorted<>(k -> k);
        System.out.println((block(true) != null) + " " + (mixed(false, new Sorted<>(k -> k)).f != null) + " " + (direct.f != null));
    }
}"#,
    );
}

#[test]
fn conditional_qualified_diamonds_keep_their_type_arguments() {
    compare_program(
        "diamond-qualified-conditional",
        r#"package demo;
import java.util.List;
import java.util.function.*;
public class Main {
    static class Out<O> {
        O o;
        Out(O o) { this.o = o; }
        class In<A> { A a; O outer = o; In(A a) { this.a = a; } In(Function<O, A> f, int i) { a = f.apply(o); } }
        class Cmp<A extends Comparable<? super O>> { A a; Cmp(A a) { this.a = a; } }
        class Plain { O p = o; }
    }
    static int conditional(Out<?> r, boolean b) { return (b ? r.new In<>("s") : r.new In<>("tt")).a.length(); }
    static int choose(Out<?> r, Out<?> q, int n) {
        var v = switch (n) { case 1 -> r.new In<>("s"); default -> q.new In<>("tt"); };
        return v.a.length();
    }
    static int size(List<Out<String>.Plain> x, List<Out<Integer>.Plain> y, boolean b) { return (b ? x : y).size(); }
    static String show(Object o) { return "" + o; }
    public static void main(String[] args) {
        Out<String> s = new Out<>("out");
        Out<Integer> i = new Out<>(1);
        System.out.println(conditional(s, true) + " " + choose(s, i, 2));
        System.out.println(size(List.of(), List.of(i.new Plain()), false));
        System.out.println(show((args.length > 0 ? s.new Plain() : i.new Plain()).p));
        Out<?>[] all = { s, i };
        System.out.println(all[0].new Cmp<>(1).a + " " + (args.length == 0 ? all[0] : all[1]).new Cmp<>(2).a);
        Out<? super Number>[] lower = new Out[] { new Out<Number>(3) };
        System.out.println(lower[0].new In<>(o -> 1, 0).a);
    }
}"#,
    );
}

#[test]
fn qualified_diamond_arguments_keep_the_qualifiers_capture() {
    compare_program(
        "diamond-qualified-argument-capture",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Out<O> {
        O o;
        Out(O o) { this.o = o; }
        class Dep<A extends O> { @SuppressWarnings("unchecked") A a = (A) o; }
        class In<A> { A a; In(Function<O, A> f, int i) { a = f.apply(o); } In(List<A> l) { } }
    }
    static class Sub<X> extends Out<List<X>> { Sub(List<X> l) { super(l); } }
    static <O, A extends O> A get(Out<O>.Dep<A> d) { return d.a; }
    static <T> T id(T t) { return t; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    @SafeVarargs static <T> List<T> all(T... t) { return List.of(t); }
    static <V extends Out<?>> int variable(V v) { return id(v.new Dep<>()).a.hashCode(); }
    public static void main(String[] args) {
        Out<? super Integer> lower = new Out<Number>(2.5);
        System.out.println(get(lower.new Dep<>()).hashCode());
        Sub<? extends Number> sub = new Sub<>(List.of(1));
        System.out.println(run(() -> sub.new In<>(x -> x.size(), 1)).a.intValue() + " " + run(() -> sub.new Dep<>()).a.size());
        Out<?>[] array = { lower };
        System.out.println(id(array[0].new Dep<>()).a.hashCode() + " " + variable(new Out<>(3)));
        List raw = List.of();
        System.out.println(all(sub.new In<>(raw), sub.new In<>(raw)).get(0).a);
        System.out.println((args.length == 0 ? sub.new Dep<>() : sub.new Dep<>()).a.size());
    }
}"#,
    );
    compare_diagnostics(
        "diamond-qualified-unchecked-type",
        &[("T.java", r#"import java.util.*;
class T {
    static class Out<O> { class In<A> { In(List<? extends O> l, A... as) { } } }
    void m(Out<Number> r, List raw) { r.new In<>(raw, 1).missing(); }
}"#)],
        &["-XDrawDiagnostics"],
    );
}

#[test]
fn unchecked_callbacks_of_call_arguments_use_the_target() {
    compare_program(
        "call-argument-unchecked-callback",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<A> { A a; Box(A a) { this.a = a; } }
    static <A extends Comparable<A>> Box<A> bounded(Function<String, A> f) { return new Box<>(f.apply("k")); }
    static Optional<Box<String>> optional(Comparable raw) { return Optional.of(bounded(k -> raw)); }
    static <T> T run(Supplier<T> s) { return s.get(); }
    public static void main(String[] args) {
        Comparable raw = "s";
        List<Box<String>> list = List.of(bounded(k -> raw));
        List<Box<String>> array = Arrays.asList(bounded(k -> raw), bounded(k -> "t"));
        Box<String> returned = run(() -> bounded(k -> raw));
        System.out.println(list.get(0).a + array.get(1).a + optional(raw).get().a + returned.a);
    }
}"#,
    );
}

#[test]
fn anonymous_diamonds_have_no_target_from_competing_varargs() {
    compare_diagnostics(
        "diamond-anonymous-varargs-overloads",
        &[("T.java", r#"class T {
    static class K<A> { K(A a) { } }
    static void v(K<String>... k) { }
    static void v(int i, K<Integer>... k) { }
    static void m() { v(1, new K<>("t") { }); }
}"#)],
        &[],
    );
}

#[test]
fn unchecked_anonymous_diamonds_erase_a_captured_enclosing_type() {
    compare_class_files(
        "diamond-anonymous-unchecked-enclosing",
        &[("demo/Main.java", r#"package demo;
import java.util.List;
public class Main {
    static class Out<O> {
        class In<A> { A a; In(List<A> l) { a = l.get(0); } A get(A a, O o) { return a; } }
    }
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        Out<? extends Number> w = new Out<Integer>();
        List raw = List.of("x");
        var v = w.new In<>(raw) { @Override Object get(Object a, Object o) { return a; } };
        System.out.println(v.a + " " + v.get(1, 2) + " " + v.getClass().getGenericSuperclass());
        System.out.println(id(w.new In<>(raw) { }).a);
    }
}"#)],
        &["demo.Main", "demo.Main$1", "demo.Main$2"],
    );
    compare_diagnostics(
        "diamond-anonymous-captured-enclosing",
        &[("T.java", r#"import java.util.List;
class T {
    static class Out<O> { class In<A> { In(List<A> l) { } A get(A a, O o) { return a; } } }
    void checked(Out<? extends Number> w, List<String> l) { w.new In<>(l) { }; }
    void override(Out<? extends Number> w, List raw) {
        w.new In<>(raw) { @Override Object get(Object a, Number o) { return a; } };
    }
}"#)],
        &[],
    );
}

#[test]
fn unchecked_callbacks_erase_the_anonymous_superclass() {
    compare_program(
        "diamond-anonymous-unchecked-callback",
        r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Out<O> {
        class In<A> { A a; In(Supplier<List<A>> s) { a = s.get().get(0); } O get(O o) { return o; } }
    }
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        List raw = List.of("x");
        Out<? extends Number> w = new Out<Integer>();
        var v = w.new In<>(() -> raw) { @Override Object get(Object o) { return o + "y"; } };
        System.out.println(v.a + " " + v.get(1) + " " + v.getClass().getGenericSuperclass());
        System.out.println(id(w.new In<>(() -> raw) { }).a);
    }
}"#,
    );
    compare_diagnostics(
        "diamond-anonymous-unchecked-callback-errors",
        &[("T.java", r#"import java.util.*;
import java.util.function.*;
class T {
    static class G<A> { G(Function<String, List<A>> f) { } }
    static class H<A> { H(Supplier<List<A>> s) { } A get(A a) { return a; } }
    void m(List raw, List<String> l) {
        new G<>(x -> raw) { };
        H<String> h = new H<>(() -> l) { @Override Integer get(Integer a) { return a; } };
    }
}"#)],
        &[],
    );
}

#[test]
fn anonymous_classes_cannot_have_captured_variable_qualifiers() {
    compare_diagnostics(
        "anonymous-captured-variable-qualifier",
        &[("T.java", r#"import java.util.List;
class T {
    static class Out<O> { class In<A> { In(List<A> l) { } } class Plain { } }
    void m(List<? extends Out<String>> l, List raw) {
        l.get(0).new In<>(raw) { };
        (l.get(0)).new Plain() { };
        l.forEach(o -> o.new Plain() { });
        l.get(0).new Plain();
        var o = l.get(0);
        o.new In<>(raw) { };
    }
}"#)],
        &[],
    );
}

#[test]
fn targets_with_another_enclosing_type_do_not_make_diamonds_unchecked() {
    compare_diagnostics(
        "diamond-enclosing-target-mismatch",
        &[("T.java", r#"import java.util.List;
class T {
    static class Out<O> { class In<A> { In(A a) { } } }
    void m(Out<Integer> o, List raw) {
        Out<String>.In<List<String>> named = o.new In<>(raw);
        Out<String>.In<List<String>> anonymous = o.new In<>(raw) { };
    }
}"#)],
        &[],
    );
}

#[test]
fn unchecked_anonymous_diamonds_keep_the_callback_types_of_the_first_inference() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class G<A> { A a; G(Supplier<List<A>> s) { a = s.get().get(0); } }
    static class F<A> { A a; F(Function<A, List<A>> f) { a = f.apply(null).get(0); } }
    static class V<A> { A a; @SafeVarargs V(int i, Supplier<List<A>>... s) { a = s[i].get().get(0); } }
    static class B<A> { A a; B(G<A> g, Supplier<List<A>> s) { a = g.a; } }
    static class L<A> { A a; L(List<A> l, Supplier<A> s) { a = s.get(); } }
    static class Out<O> { class In<A> { A a; In(Supplier<List<A>> s) { a = s.get().get(0); } } }
    static List raw() { return List.of("r"); }
    static List of(Object o) { return List.of("o"); }
    static void show(Object o) { System.out.println(o.getClass().getGenericSuperclass()); }
    static <T> T id(T t) { return t; }
    static void targets(List raw) {
        G<String> lambda = new G<>(() -> raw) { };
        G<String> reference = new G<>(Main::raw) { };
        show(lambda);
        show(reference);
        show(id(new G<>(Main::raw) { }));
    }
    public static void main(String[] args) {
        List raw = List.of("x");
        Out<? extends Number> out = new Out<Integer>();
        show(new G<>(() -> raw) { });
        show(new G<>(() -> { return raw; }) { });
        show(new G<>(Main::raw) { });
        show(new G<>(args.length > 0 ? Main::raw : () -> raw) { });
        show(new F<>(x -> raw) { });
        show(new F<>((Object x) -> { return raw; }) { });
        show(new F<>(Main::of) { });
        show(new V<>(1, () -> raw, Main::raw) { });
        show(new B<>(new G<>(() -> raw), () -> raw) { });
        show(new B<>(new G<>(() -> raw) { }, Main::raw) { });
        show(new L<>(raw, () -> "y") { });
        show(out.new In<>(() -> raw) { });
        targets(raw);
    }
}"#;
    let classes: Vec<_> = std::iter::once("demo.Main".to_owned())
        .chain((1..=16).map(|i| format!("demo.Main${i}")))
        .collect();
    compare_class_files(
        "diamond-anonymous-callback-descriptors",
        &[("demo/Main.java", source)],
        &classes.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

#[test]
fn unchecked_callbacks_ignore_the_diamond_target() {
    compare_diagnostics(
        "diamond-unchecked-callback-target",
        &[("T.java", r#"import java.util.*;
import java.util.function.*;
class T {
    static class G<A> { G(Supplier<List<A>> s) { } }
    static class H<A> { H(Supplier<A> s) { } }
    static class K<A extends List<String>> { K(Supplier<A> s) { } }
    static List raw() { return null; }
    static void u(Object o) { }
    void m(List raw) {
        G<String> lambda = new G<>(() -> raw);
        G<String> reference = new G<>(T::raw);
        H<List<String>> result = new H<>(T::raw);
        K<ArrayList<String>> bound = new K<>(T::raw);
        u(new G<>(() -> raw) { });
        u(new G<>(T::raw) { });
    }
}"#)],
        &["-Xlint:unchecked"],
    );
    compare_diagnostics(
        "diamond-unchecked-callback-target-errors",
        &[("T.java", r#"import java.util.*;
import java.util.function.*;
class T {
    static class G<A> { G(Supplier<List<A>> s, Function<A, A> f) { } }
    void m(List raw, List<Integer> l) {
        G<String> unchecked = new G<>(() -> raw, x -> x.trim());
        G<String> checked = new G<>(() -> l, x -> x);
    }
}"#)],
        &[],
    );
}

#[test]
fn returned_anonymous_diamonds_with_class_dependent_constructor_bounds_have_their_supertype() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class K<A, B> {
        A a;
        <X extends A> K(X x, B b) { a = x; }
        K(Function<String, A> f, B b) { a = f.apply("ab"); }
        <X extends B> K(List<X> l, A a) { this.a = a; }
    }
    static class J<A, B> {
        A a;
        J(A a, Integer i) { this.a = a; }
        <X extends A> J(X x, B b) { a = x; }
    }
    static <T> T id(T t) { return t; }
    static <T> T run(Supplier<T> s) { return s.get(); }
    public static void main(String[] args) {
        K<?, ?> nested = run(() -> run(() -> new K<>(k -> k.length(), null) { }));
        System.out.println(nested.a);
        System.out.println(run(() -> new K<>(List.of(), "z") { }).a.hashCode());
        System.out.println(run(() -> new J<>(List.of("a"), 1) { }).a.hashCode());
        System.out.println(id(new J<>("y", 1) { }).a.hashCode());
        K<Object, Integer> branch = run(() -> args.length > 0 ? null : new K<>(s -> s, 1) { });
        System.out.println(branch.getClass().getGenericSuperclass());
        Arrays.stream(Main.class.getDeclaredMethods()).filter(m -> m.getName().startsWith("lambda$main"))
            .map(m -> m.getName() + " " + m.getReturnType()).sorted().forEach(System.out::println);
    }
}"#;
    let output = compare_program("diamond-anonymous-dependent-bounds", source);
    let output = String::from_utf8(output).unwrap();
    assert!(!output.contains("Main$1"), "{output}");
}

#[test]
fn anonymous_super_calls_check_the_declared_constructor_variables() {
    for (name, statement, key) in [
        ("argument", "new K<>(1, new Object()) { };", "compiler.misc.anonymous.class"),
        ("bound", "K<String, Integer> k = new K<>(List.of(), \"\") { };", "compiler.misc.explicit.param.do.not.conform.to.bounds"),
        ("explicit", "new K<String, Integer>(List.of(1), \"\") { };", "compiler.misc."),
        ("returned", "K<Object, Integer> k = run(() -> new K<>(1, new Object()) { });", "compiler.misc.anonymous.class"),
        ("passed", "var k = id(new K<>(List.of(1), \"\") { });", "compiler.misc."),
    ] {
        let source = format!(r#"import java.util.*;
import java.util.function.*;
class T {{
    static class K<A, B> {{
        <X extends B> K(X x, A a) {{ }}
        <X extends B> K(List<X> l, String a) {{ }}
    }}
    static <T> T id(T t) {{ return t; }}
    static <T> T run(Supplier<T> s) {{ return s.get(); }}
    void m() {{
        {statement}
    }}
}}"#);
        let diagnostics = compare_diagnostics(&format!("diamond-anonymous-super-{name}"), &[("T.java", &source)], &[]);
        assert!(diagnostics.contains(key), "{name}: {diagnostics}");
    }
}

#[test]
fn a_nested_call_with_a_recursive_bound_is_inferred_against_a_wildcard_target() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<A> { A a; Box(A a) { this.a = a; } }
    static <A extends Comparable<A>> List<A> make() { return new ArrayList<>(); }
    static <A extends Comparable<? super A>> A max(Function<String, List<? extends A>> f) { return null; }
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        Box<?> a = new Box<>(make());
        Box<?> b = new Box<>(args.length == 0 ? make() : null);
        Box<?> c = new Box<>(id(Optional.of(make())));
        Box<? super String> d = new Box<>(make());
        Box<? extends Box<?>> e = new Box<>(new Box<>(make()));
        Supplier<Box<?>> f = () -> new Box<>(max(k -> List.of()));
        System.out.println(a.a + " " + b.a + " " + c.a + " " + d.a + " " + e.a.a + " " + f.get().a);
    }
}"#;
    compare_class_files("diamond-recursive-wildcard", &[("demo/Main.java", source)], &["demo.Main"]);
    // Both compilers reject the target, with different diagnostics.
    let workspace = common::Workspace::new("diamond-recursive-wildcard-errors");
    let file = workspace.0.join("Bad.java");
    std::fs::write(&file, r#"import java.util.List;
class Bad {
    static class Box<A> { Box(A a) { } }
    static <A extends Comparable<A>> List<A> make() { return null; }
    Box<? extends Runnable> bad = new Box<>(make());
}"#).unwrap();
    for mut compiler in [common::jdk("javac"), common::ravac()] {
        assert_eq!(compiler.arg(&file).output().unwrap().status.code(), Some(1));
    }
}

#[test]
fn a_branch_with_a_recursive_bound_needs_no_diamond_target() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<A> { A a; Box() { } Box(A a) { this.a = a; } }
    static <A extends Comparable<A>> Box<A> make() { return new Box<>(); }
    static <A extends Comparable<? super A>> List<A> sorted(Function<String, List<A>> f) { return f.apply(""); }
    public static void main(String[] args) {
        boolean b = args.length == 0;
        var x = new Box<>(b ? 1 : make());
        System.out.println(x.a);
        var y = new Box<>(switch (args.length) { case 0 -> sorted(k -> b ? List.of(2) : null); default -> make(); });
        System.out.println(y.a);
        System.out.println(new Box<>(b ? make() : make()).a.a);
    }
}"#;
    compare_program("diamond-recursive-branch", source);
    compare_diagnostics(
        "diamond-recursive-branch-errors",
        &[("T.java", r#"class T {
    static class Box<A extends Comparable<A>> { Box(A a) { } }
    static <A extends Comparable<A>> Box<A> make() { return null; }
    Object bad = new Box<>(make());
}"#)],
        &[],
    );
}

#[test]
fn a_stuck_callback_of_a_nested_call_leaves_the_diamond_checked() {
    let source = r#"package demo;
import java.util.*;
import java.util.function.*;
public class Main {
    static class Box<A> { A a; Box(A a) { this.a = a; } }
    static class Fed<A> { A a; Fed(Function<List<A>, List<A>> f) { } }
    static <A> Box<A> stuck(BiFunction<String, List<A>, List<A>> f) { return new Box<>(null); }
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        List raw = new ArrayList();
        var x = new Box<>(stuck((k, l) -> raw));
        System.out.println(x.a.a);
        var y = new Box<>(id(new Fed<>(l -> raw)));
        System.out.println(y.a.a);
        Box<Box<String>> z = new Box<>(stuck((k, l) -> raw));
        System.out.println(z.a.a);
    }
}"#;
    compare_program("diamond-nested-stuck-callback", source);
    compare_diagnostics(
        "diamond-nested-stuck-callback-lint",
        &[("demo/Main.java", source)],
        &["-Xlint:unchecked"],
    );
}

#[test]
fn callbacks_not_pertinent_to_applicability_leave_constructors_ambiguous() {
    compare_diagnostics(
        "diamond-stuck-callback-ambiguous",
        &[("T.java", r#"import java.util.function.*;
class T {
    static class K<A, B> { K(A a, B b) { } K(Function<String, A> a, B b) { } K(A a, Integer i) { } }
    static <T> T run(Supplier<T> s) { return null; }
    K<?, ?> a = new K<>((String k) -> k.length(), null);
    K<?, ?> b = run(() -> new K<>(String::length, null));
    static class L<A, B> { L(A a) { } L(Function<A, A> f, B b) { } L(A a, Integer i) { } }
    Object c = new L<>(Object::toString, new L<>(k -> "s", 1));
}"#)],
        &[],
    );
    let source = r#"package demo;
import java.util.function.*;
public class Main {
    static class K<A, B> {
        String s;
        K(A a, Integer i) { s = "plain " + a; }
        K(Function<String, A> f, B b) { s = "function " + f.apply("abc") + " " + b; }
    }
    static <T> T run(Supplier<T> s) { return s.get(); }
    public static void main(String[] args) {
        Function<String, Integer> length = String::length;
        System.out.println(new K<>(length, "b").s);
        System.out.println(new K<>("x", 1).s);
        K<Integer, Long> k = new K<>(s -> s.length(), 2L);
        System.out.println(k.s);
        System.out.println(run(() -> new K<>((String s) -> s.isEmpty(), 'c')).s);
    }
}"#;
    compare_program("diamond-stuck-callback-selected", source);
}

#[test]
fn anonymous_constructors_resolve_their_super_call_again() {
    compare_diagnostics(
        "anonymous-super-ambiguous",
        &[(
            "Main.java",
            r#"class Main {
    static class K<A, B> { K(K<? extends A, ? extends B> k, B b) {} K(A a, Integer... b) {} }
    static class R { R(Object o, Object p) {} R(String a, String... s) {} }
    void m(K rawk, Object o, K<String, Integer> ks, String s) {
        Object a = new K<>(rawk) {};
        Object b = new K<K, Object>(rawk) {};
        Object c = new K<>(rawk);
        Object d = new K<>(o) {};
        Object e = new K<>(ks) {};
        Object f = new K<>(rawk, 1) {};
        Object g = new R(s) {};
        Object h = new R(s, "a", "b") {};
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn anonymous_super_calls_keep_the_type_parameters_of_a_generic_constructor() {
    compare_diagnostics(
        "anonymous-super-generic-constructor",
        &[(
            "Main.java",
            r#"import java.util.*;
class Main {
    static class M { <U extends Number> M(U u, List<U> l) {} M(Integer i, Collection<?> l) {} }
    static class N { <U extends Number> N(U u, List<U> l) {} N(String i, Collection<?> l) {} }
    static class G<T> { <U extends T> G(U u, List<U> l) {} G(String t, Collection<?> l) {} }
    static class K<A, B> { K(K<? extends A, ? extends B> k, B b) {} K(A a, Integer... b) {} }
    static <X, Y extends K<X, ?>> X vy(Y... k) { return null; }
    void m(List raw, K rawk) {
        Object a = new M(1, List.of(2)) {};
        Object b = new M(1, List.of(2));
        Object c = new M(1, raw) {};
        Object d = new N(1, List.of(2)) {};
        Object e = new N(1, raw) {};
        Object f = new G<Integer>(1, List.of(2)) {};
        Object g = new G<>(1, List.of(2)) {};
        Object h = new K<>(rawk, 1) {};
        vy(new K<>(rawk) {}).hashCode();
    }
}
"#,
        )],
        &[],
    );
}

#[test]
fn sibling_diamonds_of_inner_classes_take_the_target_of_the_enclosing_call() {
    let output = compare_program(
        "diamond-sibling-inner-classes",
        r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        public class Main<Z> {
            static class Out<T> { class In<E> { E e; In(E e) { this.e = e; } In() {} } }
            class Own<E> { E e; Own(E e) { this.e = e; } Own() {} }
            static <X> X pick(X a, X b) { return b; }
            void run(Out<String> o, Main<String> g, boolean c) {
                List<Out<String>.In<String>> a = List.of(o.new In<>("a"), o.new In<>());
                List<Out<String>.In<String>> b = Arrays.asList(o.new In<>(), o.new In<>());
                Stream<Out<String>.In<String>> s = Stream.of(o.new In<>(), o.new In<>("b"));
                Out<String>.In<String> d = c ? o.new In<>() : o.new In<>("d");
                Out<String>.In<String> e = pick(o.new In<>(), o.new In<>("e"));
                List<Main<String>.Own<String>> f = List.of(g.new Own<>("f"), g.new Own<>());
                List<Own<String>> h = List.of(new Own<>("h"), new Own<>());
                List<Out<String>.In<String>> i = List.of(o.new In<>("i"), o.new In<>() { });
                System.out.println(a.get(0).e + b.size() + s.count() + d.e + e.e + f.get(0).e
                    + h.get(0).e + i.get(0).e);
            }
            public static void main(String[] args) {
                new Main<String>().run(new Out<>(), new Main<>(), false);
            }
        }"#,
    );
    assert_eq!(output, b"a22defhi\n");
    compare_diagnostics(
        "diamond-sibling-inner-classes-invalid",
        &[(
            "A.java",
            r#"import java.util.*;
class A {
    static class Out<T> { class In<E> { In(E e) {} In() {} } }
    void m(Out<String> o) {
        List<Out<String>.In<Integer>> a = List.of(o.new In<>("a"), o.new In<>());
        var b = List.of(o.new In<>("b"), o.new In<>());
        List<Out<String>.In<String>> c = b;
        for (Out<String>.In<String> d : List.of(o.new In<>(), o.new In<>("d"))) { }
    }
}
"#,
        )],
        &[],
    );
}
