//! Serializable lambdas and method references, including `altMetafactory`, javac method names,
//! `$deserializeLambda$`, intersection casts and functional interfaces with bridges.
mod common;

use common::compare_program;

/// Prints sorted method names (javac hashes the owner, interface, variable and captures) and runs
/// the lambdas after a serialization round trip.
#[test]
fn serializable_lambdas_round_trip_with_javac_names() {
    compare_program(
        "lambda-serialization",
        r#"package demo;
import java.io.*;
import java.util.*;
import java.util.function.*;

public class Main implements Serializable {
    interface F extends Serializable { String apply(int i); }
    interface S extends Supplier<String>, Serializable {}
    interface ArrayFactory extends IntFunction<int[]>, Serializable {}

    static Supplier<ArrayFactory> factories = (Supplier<ArrayFactory> & Serializable) () -> int[]::new;
    S field = () -> "field";
    static S staticField = () -> "static";

    static Object roundTrip(Object value) {
        try {
            var bytes = new ByteArrayOutputStream();
            try (var out = new ObjectOutputStream(bytes)) { out.writeObject(value); }
            try (var in = new ObjectInputStream(new ByteArrayInputStream(bytes.toByteArray()))) {
                return in.readObject();
            }
        } catch (IOException | ClassNotFoundException e) {
            throw new RuntimeException(e);
        }
    }

    String name() { return "name"; }

    void run(int a, String s, long l) throws Exception {
        class Local implements Serializable {
            String text() { return s + a; }
            F field = i -> "field" + a + i;
            F method() { return i -> "method" + s + i; }
        }
        System.out.println(((F) roundTrip(new Local().field)).apply(3));
        System.out.println(((F) roundTrip(new Local().method())).apply(4));
        Object anonymous = new Object() { F field = i -> "anonymous" + i; }.field;
        System.out.println(((F) roundTrip(anonymous)).apply(5));
        F f = i -> s + l + a + i;
        F local = i -> new Local().text() + i;
        S nested = () -> {
            Supplier<String> inner = (Supplier<String> & Serializable) () -> s + "!";
            return ((Supplier<String>) roundTrip(inner)).get();
        };
        Supplier<S> wrapped = () -> () -> "inner";
        System.out.println(((ArrayFactory) roundTrip(factories.get())).apply(3).length);
        System.out.println(((S) roundTrip(wrapped.get())).get());
        S reference = this::name;
        Function<String, Integer> length = (Function<String, Integer> & Serializable) String::length;
        Supplier<Object> object = (Supplier<Object> & Serializable) Object::new;
        IntFunction<int[]> array = (IntFunction<int[]> & Serializable) int[]::new;
        Runnable plain = (Runnable & Serializable & Cloneable) () -> System.out.println("ran");
        System.out.println(((F) roundTrip(f)).apply(1));
        System.out.println(((F) roundTrip(local)).apply(2));
        System.out.println(((S) roundTrip(nested)).get());
        System.out.println(((S) roundTrip(reference)).get());
        System.out.println(((Function<String, Integer>) roundTrip(length)).apply("abc"));
        System.out.println(((Supplier<Object>) roundTrip(object)).get().getClass());
        System.out.println(((IntFunction<int[]>) roundTrip(array)).apply(4).length);
        Object copy = roundTrip(plain);
        System.out.println(copy instanceof Cloneable);
        ((Runnable) copy).run();
        System.out.println(((S) roundTrip(field)).get() + ((S) roundTrip(staticField)).get());
    }

    public static void main(String[] args) throws Exception {
        new Main().run(7, "x", 3L);
        Arrays.stream(Main.class.getDeclaredMethods())
            .map(m -> m.getName() + " " + java.lang.reflect.Modifier.toString(m.getModifiers()))
            .sorted()
            .forEach(System.out::println);
    }
}
"#,
    );
}

/// An intersection cast emits a `checkcast` for each component. The last functional component
/// supplies the lambda target.
#[test]
fn intersection_casts_choose_functional_component() {
    let output = compare_program(
        "intersection-cast",
        r#"package demo;
import java.io.Serializable;
import java.util.function.Supplier;

public class Main {
    interface Marker {}
    public static void main(String[] args) {
        Object value = (Supplier<String> & Marker) () -> "value";
        System.out.println(value instanceof Marker);
        System.out.println(value instanceof Serializable);
        System.out.println(((Supplier<?>) value).get());
        Object text = "text";
        try {
            Object cast = (CharSequence & Serializable & Comparable<String>) text;
            System.out.println(cast);
            Object fail = (CharSequence & Runnable) text;
            System.out.println(fail);
        } catch (ClassCastException e) {
            System.out.println("ClassCastException");
        }
    }
}
"#,
    );
    assert!(
        String::from_utf8(output)
            .unwrap()
            .ends_with("ClassCastException\n")
    );
}

/// An interface overriding a generic method with a different erasure has one abstract method. When
/// the interface lacks its own bridge, `altMetafactory` generates it.
#[test]
fn functional_interface_overriding_generic_method() {
    compare_program(
        "generic-sam-override",
        r#"package demo;
public class Main {
    interface A<X> { void m(X x); }
    interface B extends A<String> { void m(String s); }
    interface C<X> { X get(); }
    interface D extends C<String> { String get(); }
    interface X<T> { void m(T t); }
    interface Y { void m(String s); }
    interface Z extends X<String>, Y {}
    interface Z2 extends Y, X<String> {}
    static String name() { return "ref"; }
    @SuppressWarnings("unchecked")
    public static void main(String[] args) {
        B b = s -> System.out.println("b " + s);
        b.m("x");
        ((A) b).m("y");
        D d = () -> "d";
        C<String> c = d;
        System.out.println(c.get() + d.get());
        D r = Main::name;
        System.out.println(r.get());
        Z z = s -> System.out.println("z " + s);
        ((X<String>) z).m("x");
        ((Y) z).m("y");
        Z2 z2 = s -> System.out.println("z2 " + s);
        ((X<String>) z2).m("x");
        ((Y) z2).m("y");
    }
}
"#,
    );
}

/// Like javac, emit a static lambda when its body only calls static methods or creates classes
/// without an enclosing instance.
#[test]
fn lambda_receiver_follows_javac() {
    compare_program(
        "lambda-receiver",
        r#"package demo;
import java.util.*;
import java.util.function.*;

public class Main {
    class Inner {}
    static class Nested {}
    static String id(String s) { return s; }
    String own(String s) { return s; }

    void run(String s) {
        List<Supplier<Object>> all = List.of(
            () -> new ArrayList<>(),
            () -> new Nested(),
            () -> new Inner(),
            () -> new Object() {},
            () -> id(s),
            () -> own(s),
            () -> new int[1]);
        all.forEach(x -> System.out.println(x.get().getClass().isArray()));
    }

    public static void main(String[] args) {
        new Main().run("x");
        Arrays.stream(Main.class.getDeclaredMethods())
            .map(m -> m.getName() + " " + java.lang.reflect.Modifier.toString(m.getModifiers()))
            .sorted()
            .forEach(System.out::println);
    }
}
"#,
    );
}

#[test]
fn inferred_intersection_combines_abstract_and_default_methods() {
    let output = compare_program(
        "inferred-intersection",
        r#"package demo;
import java.io.Serializable;
import java.util.function.Consumer;
public class Main {
    interface Base { void other(); }
    interface A extends Base { void run(String s); }
    interface B extends Base { default void other() { System.out.println("default"); } }
    static <T extends Object & A & B> void both(T action) {
        ((A)action).run("joint");
        ((B)action).other();
    }
    static <T extends Object & Serializable & Consumer<String>> void marked(T action) {
        ((Consumer<String>)action).accept("marker");
        System.out.println(action instanceof Serializable);
    }
    interface Marker {}
    static <T extends Marker & Runnable> int select(T x) { return 1; }
    static int select(Runnable x) { return 2; }
    public static void main(String[] args) {
        System.out.println(select(System::gc));
        System.out.println(select(() -> {}));
        both(System.out::println);
        both((String s) -> System.out.println(s));
        marked(System.out::println);
    }
}
"#,
    );
    assert_eq!(
        output,
        b"1\n1\njoint\ndefault\njoint\ndefault\nmarker\ntrue\n"
    );
}

#[test]
fn intersection_targets_reject_incompatible_descriptors() {
    let workspace = common::Workspace::new("incompatible-intersection-descriptors");
    let source = workspace.0.join("Test.java");
    for body in [
        "interface M {} interface A { <X> void f(X x); } <T extends Object & M & A> void f(T x) {} void g() { f(x -> {}); }",
        "interface M {} <T extends Object & M & Runnable> T f() { return System::gc; }",
        "interface A { void run() throws Exception; } interface B { void run(); }
         <T extends Object & B & A> void f(T t) {} void g() { f(() -> { throw new Exception(); }); }",
        "interface A<T> { void f(T t); } interface B<T> { void f(T t); }
         <T extends Object & A<String> & B<String>> void f(T t) {} void g() { f((String s) -> {}); }",
        "interface M {} sealed interface S permits C { void f(); } final class C implements S { public void f() {} }
         Object x = (M & S) () -> {};",
    ] {
        std::fs::write(&source, format!("class Test {{ {body} }}")).unwrap();
        for mut compiler in [common::jdk("javac"), common::ravac()] {
            let output = compiler.args(["--release", "21"]).arg(&source).output().unwrap();
            assert_eq!(output.status.code(), Some(1), "{body}");
        }
    }
}

#[test]
fn intersection_receivers_serialize_object_methods_as_virtual_handles() {
    let output = compare_program(
        "intersection-object-methods",
        r#"package demo;
import java.io.*;
import java.util.*;
import java.util.function.*;
public class Main {
    interface S<T> extends Supplier<T>, Serializable {}
    interface P extends Predicate<Object>, Serializable {}
    static <T> T copy(T fn) throws Exception {
        var bytes = new ByteArrayOutputStream();
        try (var out = new ObjectOutputStream(bytes)) { out.writeObject(fn); }
        try (var in = new ObjectInputStream(new ByteArrayInputStream(bytes.toByteArray()))) {
            return (T) in.readObject();
        }
    }
    static <T extends CharSequence & Comparable<T>> void text(T value) throws Exception {
        S<String> display = value::toString;
        System.out.println(copy(display).get());
    }
    static <T extends List<String> & Serializable> void list(T items) throws Exception {
        S<Integer> hash = items::hashCode;
        P eq = items::equals;
        System.out.println(copy(hash).get() == items.hashCode());
        System.out.println(copy(eq).test(items));
    }
    public static void main(String[] args) throws Exception {
        text("hello");
        list(new ArrayList<>(List.of("a")));
    }
}"#,
    );
    assert_eq!(output, b"hello\ntrue\ntrue\n");
}

fn compare_serialized(name: &str, program: &str, expected: &[u8]) {
    compare_serialized_with_args(name, program, expected, &[]);
}

fn compare_serialized_with_args(name: &str, program: &str, expected: &[u8], args: &[&str]) {
    use common::{Workspace, jdk, ravac, success};
    use std::fs;

    let w = Workspace::new(name);
    let source = w.0.join("Main.java");
    fs::write(&source, program).unwrap();
    for (name, mut compiler) in [("reference", jdk("javac")), ("ours", ravac())] {
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        success(compiler.args(args).arg("-d").arg(out).arg(&source));
    }
    let run = |name: &str| {
        let mut cmd = jdk("java");
        cmd.current_dir(&w.0).args(["-Xverify:all", "-cp", name, "demo.Main"]);
        cmd
    };
    for (writer, reader) in [("reference", "ours"), ("ours", "reference")] {
        success(run(writer).arg("write"));
        assert_eq!(success(&mut run(reader)).stdout, expected);
    }
}

#[test]
fn synthetic_accessor_numbers_preserve_default_serial_version_ids() {
    let program = r#"package demo;
import java.io.*;
import java.util.function.Supplier;
class Outside {
    static String access$099() { return "outside"; }
}
class Main implements Serializable {
    private int count = 42;
    private String text = "ok";
    Object show() {
        return new Object() {
            final int n = count;
            public String toString() { return text + n; }
        };
    }
    static class Value implements Serializable {
        private String name = "ab";
        private int start = 1;
        private long id = 7;
        private String label() { return "L"; }
    }
    static String nested(Value v) {
        Supplier<String> first = () -> ((Supplier<String>) () -> v.name.substring(v.start))
            .get().concat(v.label());
        Supplier<String> second = v::label;
        return first.get().concat(new Object() {
            final long n = v.id;
            public String toString() { return second.get() + n; }
        }.toString());
    }
    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (ObjectOutputStream out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(new Main());
                out.writeObject(new Value());
            }
        } else {
            try (ObjectInputStream in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((Main) in.readObject()).show());
                System.out.println(nested((Value) in.readObject()));
                System.out.println("access$000");
                System.out.println(Outside.access$099());
            }
        }
    }
}"#;
    for release in ["8", "10", "11"] {
        compare_serialized_with_args(
            &format!("access-order-{release}"),
            program,
            b"ok42\nbLL7\naccess$000\noutside\n",
            &["--release", release],
        );
    }
}

#[test]
fn private_instance_handles_deserialize_across_the_target_15_boundary() {
    let program = r#"package demo;
import java.io.*;
import java.util.function.Supplier;
class Main implements Serializable {
    private static final long serialVersionUID = 1L;
    interface S extends Supplier<String>, Serializable {}
    private String read() { return "ok"; }
    S expression() { return () -> read(); }
    S reference() { return this::read; }
    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            Main instance = new Main();
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(instance.reference());
                out.writeObject(instance.expression());
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((S) in.readObject()).get());
                System.out.println(((S) in.readObject()).get());
            }
        }
    }
}"#;
    for release in ["11", "14", "15"] {
        compare_serialized_with_args(
            &format!("private-handle-{release}"), program, b"ok\nok\n", &["--release", release],
        );
    }
}

#[test]
fn inherited_method_references_deserialize_across_compilers() {
    compare_serialized(
        "serialized-interface-owner",
        r#"package demo;
import java.io.*;
import java.util.function.*;

class Main {
    interface A { String read(); }
    interface B { String read(); }
    interface C extends A, B {}
    interface F extends Function<C, String>, Serializable {}
    interface S extends Supplier<String>, Serializable {}
    static class Value implements C, Serializable {
        private static final long serialVersionUID = 1L;
        public String read() { return "ok"; }
    }

    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            C value = new Value();
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject((F) C::read);
                out.writeObject((S) value::read);
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((F) in.readObject()).apply(new Value()));
                System.out.println(((S) in.readObject()).get());
            }
        }
    }
}"#,
        b"ok\nok\n",
    );
}

#[test]
fn nested_mapper_lambdas_deserialize_across_compilers() {
    compare_serialized(
        "serialized-nested-mapper",
        r#"package demo;
import java.io.*;
import java.util.function.*;

class Main<T> {
    interface F<A, B> extends Function<A, B>, Serializable {}
    static F<?, ?> fn;
    static Main<String> start() { return new Main<>(); }
    <V> Main<V> then(Main<V> next) { return next; }
    <R> Main<R> map(F<? super T, ? extends R> f) { fn = f; return new Main<>(); }
    static <V> Main<V> defer(Supplier<? extends Main<? extends V>> factory) {
        return (Main<V>) factory.get();
    }
    static Main<CharSequence> run() {
        return start().then(defer(() -> {
            var source = start();
            return source.map(x -> x);
        }));
    }
    static Main<Object> list() {
        return start().then(defer(() -> start().map(x -> java.util.List.of(x))));
    }
    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            run();
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(fn);
                list();
                out.writeObject(fn);
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((F<String, CharSequence>) in.readObject()).apply("hello"));
                System.out.println(((F<String, Object>) in.readObject()).apply("world"));
            }
        }
    }
}"#,
        b"hello\n[world]\n",
    );
}

#[test]
fn supplier_narrows_a_bounded_diamond_before_serialization() {
    compare_serialized(
        "serialized-supplier-diamond",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

class Main<T extends String> implements Serializable {
    interface Source<V> extends Supplier<V>, Serializable {}
    interface Listener<V> {}
    static class Channel<V extends CharSequence> implements Listener<V> {
        Channel(int id) {}
    }

    T value;
    T read() { return value; }
    static <V> void complete(Listener<V> listener, Source<V> source) {
        try (var out = new ObjectOutputStream(new FileOutputStream("test.bin"))) {
            out.writeObject(source);
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }
    void run() {
        complete(new Channel<>(42), () -> read());
    }
    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            var main = new Main<String>();
            main.value = "hello";
            main.run();
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("test.bin"))) {
                System.out.println(((Source<?>) in.readObject()).get());
            }
        }
    }
}"#,
        b"hello\n",
    );
}

#[test]
fn unqualified_static_overloads_do_not_capture_an_unrelated_receiver() {
    compare_serialized(
        "serialized-overload-arity",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

class Base {
    static int sum(int a, int b) { return a + b; }
}

class Main extends Base {
    interface Task extends Supplier<Integer>, Serializable {}
    int sum(int value) { return value; }

    Task create(int n) {
        return () -> sum(n, 2);
    }

    static class Peer implements Serializable {
        int base = 3;
        int sum(int x, int... rest) { return base + x + rest.length; }
        static int sum(int a, int b) { return a + b; }
        Task create() {
            return () -> sum(4, 5) + sum(1, 2, 3);
        }
    }

    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(new Main().create(5));
                out.writeObject(new Peer().create());
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((Task) in.readObject()).get());
                System.out.println(((Task) in.readObject()).get());
            }
        }
    }
}"#,
        b"7\n15\n",
    );
}

#[test]
fn lambda_captures_follow_the_selected_overload_at_equal_arity() {
    compare_serialized(
        "serialized-overload-receiver",
        r#"package demo;
import java.io.*;
import java.util.function.*;

class Base {
    static String source(String text) { return text; }
    String source(Supplier<String> text) { return text.get(); }
}

class Main extends Base {
    interface Task extends Supplier<String>, Serializable {}
    Task create() {
        return () -> ((Supplier<String>) () -> source("static")).get();
    }

    static class Peer extends Base implements Serializable {
        String value = "instance";
        @Override String source(Supplier<String> text) { return value + text.get(); }
        Task create() {
            return () -> source(() -> "!");
        }
    }

    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(new Main().create());
                out.writeObject(new Peer().create());
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((Task) in.readObject()).get());
                System.out.println(((Task) in.readObject()).get());
            }
        }
    }
}"#,
        b"static\ninstance!\n",
    );
}

#[test]
fn constructing_a_local_record_does_not_capture_this() {
    compare_serialized(
        "serialized-local-record",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

class Main {
    interface Task extends Supplier<Object>, Serializable {}

    Task create(int value) {
        record Id(int number) {}
        return () -> new Id(value);
    }

    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(new Main().create(42));
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((Task) in.readObject()).get());
            }
        }
    }
}"#,
        b"Id[number=42]\n",
    );
}

#[test]
fn local_constructor_references_include_captures_in_serialized_names() {
    compare_serialized(
        "serialized-local-constructor",
        r#"package demo;
import java.io.*;
import java.util.List;
import java.util.function.Function;

class Main {
    interface Factory extends Function<Integer, Object>, Serializable {}
    static Factory create(int start, List<String> words, int mode) {
        class Value {
            final String text;
            Value(int step) { text = words.get(0) + (start + step); }
            public String toString() { return text; }
        }
        class Holder {
            Factory factory() { return Value::new; }
            Factory word() { return i -> words.get(i); }
        }
        if (mode == 2) return new Holder().word();
        if (mode == 1) return new Holder().factory();
        return Value::new;
    }

    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(create(3, List.of("direct"), 0));
                out.writeObject(create(7, List.of("nested"), 1));
                out.writeObject(create(0, List.of("word"), 2));
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((Factory) in.readObject()).apply(1));
                System.out.println(((Factory) in.readObject()).apply(2));
                System.out.println(((Factory) in.readObject()).apply(0));
            }
        }
    }
}"#,
        b"direct4\nnested9\nword\n",
    );
}

#[test]
fn lambdas_constructing_sibling_classes_in_static_methods_do_not_capture_this() {
    compare_serialized(
        "serialized-local-sibling",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

public class Main {
    interface Task extends Supplier<Object>, Serializable {}

    static Task create(String word) {
        class Value {
            public String toString() { return word; }
        }
        class Holder {
            Task make() { return () -> new Value(); }
        }
        return new Holder().make();
    }

    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(create("ok"));
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((Task) in.readObject()).get());
            }
        }
    }
}"#,
        b"ok\n",
    );
}

#[test]
fn nested_lambdas_in_local_classes_preserve_the_capture_field_names() {
    compare_serialized(
        "serialized-nested-local-capture",
        r#"package demo;
import java.io.*;
import java.util.List;
import java.util.function.Supplier;

public class Main {
    interface Task extends Supplier<String>, Serializable {}

    static Task create(List<String> words, int index) {
        class Holder {
            Task task() {
                Supplier<Task> factory = () -> () -> words.get(index);
                return factory.get();
            }
        }
        return new Holder().task();
    }

    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(create(List.of("zero", "one"), 1));
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((Task) in.readObject()).get());
            }
        }
    }
}"#,
        b"one\n",
    );
}

#[test]
fn inner_constructor_lambdas_capture_the_enclosing_parameter_in_javac_order() {
    compare_program(
        "lambda-constructor-outer",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

public class Main implements Serializable {
    interface S extends Supplier<String>, Serializable {}
    final String text;
    Main(String value) { text = value; }

    class Peer { String read() { return text; } }
    class Inner {
        String mine = "mine";
        S field = () -> text;
        S simple, nested, mixed, reference;
        Inner(String n) {
            simple = () -> text;
            nested = () -> n + ((S) (() -> Main.this.text)).get();
            mixed = () -> this.mine + n + text;
            reference = () -> ((Supplier<Peer>) Peer::new).get().read();
        }
    }

    static void check(S fn) throws Exception {
        var method = fn.getClass().getDeclaredMethod("writeReplace");
        method.setAccessible(true);
        var lambda = (java.lang.invoke.SerializedLambda) method.invoke(fn);
        System.out.println(lambda.getImplMethodName() + lambda.getImplMethodSignature());
        System.out.println(fn.get());
        var bytes = new ByteArrayOutputStream();
        try (var out = new ObjectOutputStream(bytes)) {
            out.writeObject(fn);
        } catch (NotSerializableException e) {
            System.out.println(e.getMessage());
            return;
        }
        try (var in = new ObjectInputStream(new ByteArrayInputStream(bytes.toByteArray()))) {
            System.out.println(((S) in.readObject()).get());
        }
    }

    public static void main(String[] args) throws Exception {
        Inner inner = new Main("outer").new Inner("n");
        check(inner.simple);
        check(inner.nested);
        check(inner.mixed);
        check(inner.reference);
        check(inner.field);
    }
}
"#,
    );
}

#[test]
fn shadowed_instance_fields_do_not_prevent_lambda_serialization() {
    compare_program(
        "lambda-shadowed-field",
        r#"package demo;
import java.io.*;
import java.util.List;
import java.util.function.Supplier;

public class Main {
    String text = "field";
    interface S extends Supplier<String>, Serializable {}

    void run(String value) throws IOException {
        S[] tests = {
            () -> { String text = value; return text; },
            () -> List.of(value).stream().map(text -> text).findFirst().get(),
            () -> { for (String text : List.of(value)) return text; return ""; },
            () -> { if (value.isEmpty()) { String text = "local"; return text; } return text; }
        };
        for (S fn : tests) {
            System.out.println(fn.get());
            try (var out = new ObjectOutputStream(new ByteArrayOutputStream())) {
                out.writeObject(fn);
                System.out.println("ok");
            } catch (NotSerializableException e) {
                System.out.println(e.getMessage());
            }
        }
    }

    public static void main(String[] args) throws IOException {
        new Main().run("value");
    }
}
"#,
    );
}

#[test]
fn constant_field_captures_follow_lowered_control_flow() {
    compare_program(
        "lambda-constant-receiver",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

class Parent { final String inherited = "base"; }
public class Main extends Parent {
    interface S extends Supplier<String>, Serializable {}
    final String text = "here";
    static final boolean NEVER = false;
    final boolean always = true;

    class Inner { S fromOuter() { return () -> text; } }

    void run(String arg) throws IOException {
        S[] tests = {
            () -> text,
            () -> inherited + arg,
            new Inner().fromOuter(),
            () -> false ? text : arg,
            () -> { final boolean flag = false; return flag ? text : arg; },
            () -> { if (Main.NEVER) return inherited; return arg; },
            () -> { assert always : text; return arg; },
            () -> { assert ("x" != null) && always : text; return arg; },
            () -> Boolean.toString((always ? true : arg.isEmpty()) || always),
            () -> { assert !always; return arg; },
            () -> Boolean.toString(always && arg.isEmpty()),
            () -> Boolean.toString(!always || arg.isEmpty()),
            () -> { if (text == "other") return text; return arg; },
            () -> { boolean flag = false; return flag ? text : arg; }
        };
        for (S fn : tests) {
            System.out.println(fn.get());
            try (var out = new ObjectOutputStream(new ByteArrayOutputStream())) {
                out.writeObject(fn);
                System.out.println("ok");
            } catch (NotSerializableException e) {
                System.out.println(e.getMessage());
            }
        }
    }

    public static void main(String[] args) throws IOException {
        new Main().run("arg");
    }
}
"#,
    );
}

#[test]
fn locals_read_only_in_discarded_branches_do_not_prevent_serialization() {
    compare_program(
        "lambda-discarded-captures",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

public class Main {
    interface S extends Supplier<String>, Serializable {}

    static void run(Object unused, String value, boolean choose) throws Exception {
        S[] tests = {
            () -> false ? unused.toString() : value,
            () -> { if (false) return unused.toString(); return value; },
            () -> { assert true : unused; return value; },
            () -> Boolean.toString(true || unused == null),
            () -> true ? value : ((S) (() -> unused.toString())).get(),
            () -> choose ? value : unused.toString()
        };
        for (S fn : tests) {
            var bytes = new ByteArrayOutputStream();
            try (var out = new ObjectOutputStream(bytes)) {
                out.writeObject(fn);
            } catch (NotSerializableException e) {
                System.out.println(e.getMessage());
                continue;
            }
            try (var in = new ObjectInputStream(new ByteArrayInputStream(bytes.toByteArray()))) {
                System.out.println(((S) in.readObject()).get());
            }
        }
    }

    public static void main(String[] args) throws Exception {
        run(new Object(), "kept", true);
    }
}
"#,
    );
}

#[test]
fn shadowed_constants_do_not_prune_live_lambda_captures() {
    compare_program(
        "lambda-shadowed-constant",
        r#"package demo;
import java.util.function.Supplier;

public class Main {
    static final String flag = "a";
    static class T { static final boolean enabled = true; }
    static class Settings { boolean enabled; }

    static Supplier<String> nested(String value) {
        return () -> {
            final boolean flag = true;
            return new Object() {
                boolean flag = false;
                String read() { return flag ? "field" : value; }
            }.read();
        };
    }

    static Supplier<String> pattern(Object a, String value) {
        return () -> {
            if (!(a instanceof String flag)) return "none";
            return flag == "a" ? "field" : value;
        };
    }

    static Supplier<String> qualifier(Settings settings, String value) {
        return () -> {
            Settings T = settings;
            return T.enabled ? "field" : value;
        };
    }

    public static void main(String[] args) {
        System.out.println(nested("correct").get());
        System.out.println(pattern("b", "correct").get());
        System.out.println(qualifier(new Settings(), "correct").get());
    }
}
"#,
    );
}

#[test]
fn serialized_capture_order_follows_first_surviving_read() {
    compare_program(
        "lambda-capture-order-after-lowering",
        r#"package demo;
import java.io.Serializable;
import java.lang.invoke.SerializedLambda;
import java.util.function.Supplier;

public class Main {
    interface S extends Supplier<String>, Serializable {}

    static S make(String first, String second) {
        return () -> {
            if (false) return first;
            return second + first;
        };
    }

    public static void main(String[] args) throws Exception {
        S fn = make("first", "second");
        var method = fn.getClass().getDeclaredMethod("writeReplace");
        method.setAccessible(true);
        var lambda = (SerializedLambda) method.invoke(fn);
        System.out.println(lambda.getCapturedArg(0));
        System.out.println(lambda.getCapturedArg(1));
        System.out.println(fn.get());
    }
}
"#,
    );
}

#[test]
fn fields_read_only_in_discarded_branches_do_not_capture_this() {
    compare_program(
        "lambda-discarded-receiver",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

public class Main {
    interface S extends Supplier<String>, Serializable {}
    String text = "field";
    final String constant = "outer";

    class Inner {
        S fn;
        Inner() { this(() -> constant); }
        Inner(S fn) { this.fn = fn; }
    }

    void run(String value) throws IOException {
        S[] tests = {
            () -> false ? text : value,
            () -> { if (false) System.out.println(text); return value; },
            () -> Boolean.toString(true || text.isEmpty()),
            () -> true ? value : ((S) (() -> text)).get(),
            new Inner().fn
        };
        for (S fn : tests) {
            System.out.println(fn.get());
            try (var out = new ObjectOutputStream(new ByteArrayOutputStream())) {
                out.writeObject(fn);
                System.out.println("ok");
            } catch (NotSerializableException e) {
                System.out.println(e.getMessage());
            }
        }
    }

    public static void main(String[] args) throws IOException {
        new Main().run("local");
    }
}
"#,
    );
}

#[test]
fn discarded_calls_capture_the_receiver_only_before_lowering() {
    compare_program(
        "lambda-discarded-calls",
        r#"package demo;
import java.io.*;
import java.util.function.Supplier;

public class Main {
    interface S extends Supplier<Integer>, Serializable {}
    static final boolean disabled = false;
    int read() { return 9; }
    int get(String value) { return value.length(); }
    static int get(int value) { return value; }

    void run() throws Exception {
        S[] tasks = {
            () -> disabled ? read() : 0,
            () -> { if (false) return read(); return 1; },
            () -> (true || read() == 0) ? 2 : 3,
            () -> true ? get(4) : get("unused"),
            () -> ((S) () -> false ? read() : 5).get(),
            () -> { boolean disabled = true; return disabled ? read() : 6; },
            () -> (false ? read() : 0) + read()
        };
        for (S task : tasks) {
            System.out.println(task.get());
            try (var out = new ObjectOutputStream(new ByteArrayOutputStream())) {
                out.writeObject(task);
                System.out.println("ok");
            } catch (NotSerializableException e) {
                System.out.println(e.getMessage());
            }
        }
    }

    public static void main(String[] args) throws Exception {
        new Main().run();
    }
}
"#,
    );
}

#[test]
fn negated_short_circuits_follow_javac_capture_rules() {
    compare_program(
        "negated-short-circuit-capture",
        r#"package demo;
import java.io.Serializable;
import java.lang.invoke.SerializedLambda;
import java.util.function.Supplier;

public class Main {
    interface S extends Supplier<Integer>, Serializable {}
    int field = 3;
    int read() { return field; }

    void run(boolean flag, Integer local) throws Exception {
        S[] tasks = {
            () -> !(false && flag) ? 1 : read(),
            () -> (!(false && flag)) ? 1 : read(),
            () -> { if (!(true || flag)) return field; return 2; },
            () -> !(true || flag) && field > 0 ? 3 : 4,
            () -> !!(false ? flag : true) ? 5 : local,
            () -> !(flag && false) ? local : read()
        };
        for (S task : tasks) {
            var method = task.getClass().getDeclaredMethod("writeReplace");
            method.setAccessible(true);
            var lambda = (SerializedLambda) method.invoke(task);
            System.out.println(task.get() + "/" + lambda.getCapturedArgCount());
        }
    }

    public static void main(String[] args) throws Exception {
        new Main().run(true, 7);
        new Main().run(false, 8);
    }
}
"#,
    );
}

#[test]
fn deeply_nested_negations_in_lambda_capture_analysis() {
    let mut expr = String::from("!(true || flag)");
    for i in 0..32 {
        let op = if i % 2 == 0 { "&&" } else { "||" };
        expr = format!("!((true ? {expr} : flag) {op} flag)");
    }
    let source = r#"package demo;
import java.util.function.Supplier;
public class Main {
    int read() { return 9; }
    Supplier<Integer> create(boolean flag) {
        return () -> EXPR ? 1 : read();
    }
    public static void main(String[] args) {
        System.out.println(new Main().create(true).get());
    }
}"#.replace("EXPR", &expr);
    assert_eq!(compare_program("lambda-deep-negations", &source), b"9\n");
}

#[test]
fn serialized_constructors_capture_variables_read_through_the_enclosing_instance() {
    compare_serialized(
        "serialized-constructor-enclosing-capture",
        r#"package demo;
import java.io.*;
import java.util.function.*;

public class Main {
    interface F extends Function<Integer,Object>, Serializable {}
    static F create(String text, int kind) {
        class Holder implements Serializable {
            private static final long serialVersionUID = 1L;
            F get(int offset, int kind) {
                class Value {
                    final String result;
                    Value(int n) { result = text + (offset + n); }
                    public String toString() { return result; }
                }
                if (kind == 0) return Value::new;
                return n -> new Value(n);
            }
            F shadow() {
                final String text = "constant";
                class Item {
                    final String result;
                    Item(int n) { result = text + n; }
                    public String toString() { return result; }
                }
                return Item::new;
            }
        }
        return kind == 2 ? new Holder().shadow() : new Holder().get(5, kind);
    }
    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(create("ref", 0));
                out.writeObject(create("fn", 1));
                out.writeObject(create("outer", 2));
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((F) in.readObject()).apply(3));
                System.out.println(((F) in.readObject()).apply(4));
                System.out.println(((F) in.readObject()).apply(5));
            }
        }
    }
}
"#,
        b"ref8\nfn9\nconstant5\n",
    );
}

#[test]
fn deserialization_preserves_the_anonymous_class_selected_by_an_argument() {
    compare_serialized(
        "serialized-anonymous-diamond-argument",
        r#"package demo;
import java.io.*;
public class Main {
    static class Task<T> implements Serializable {
        private static final long serialVersionUID = 1L;
        String run() { return ""; }
    }
    static Task<?> first(Task<?> a, Task<?> b) { return a; }
    static Task<?> create() {
        return first(new Task<>() {
            private static final long serialVersionUID = 1L;
            String run() { return "first"; }
        }, new Task<Integer>() {
            private static final long serialVersionUID = 1L;
            String run() { return "second"; }
        });
    }
    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            try (var out = new ObjectOutputStream(new FileOutputStream("data.bin"))) {
                out.writeObject(create());
            }
        } else {
            try (var in = new ObjectInputStream(new FileInputStream("data.bin"))) {
                System.out.println(((Task<?>) in.readObject()).run());
            }
        }
    }
}
"#,
        b"first\n",
    );
}
