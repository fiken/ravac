//! Serialiserbare lambdaer og metodereferanser: `altMetafactory`, javacs metodenavn,
//! `$deserializeLambda$`, krysningskast og funksjonelle grensesnitt med brometoder.
mod common;

use common::compare_program;

/// Skriver ut sorterte metodenavn (javacs hash av eier, grensesnitt, variabel og fangster)
/// og kjører lambdaene etter en serialiseringsrunde.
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
    S field = () -> "felt";
    static S staticField = () -> "statisk";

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

    String name() { return "navn"; }

    void run(int a, String s, long l) throws Exception {
        class Local implements Serializable {
            String text() { return s + a; }
            F field = i -> "felt" + a + i;
            F method() { return i -> "metode" + s + i; }
        }
        System.out.println(((F) roundTrip(new Local().field)).apply(3));
        System.out.println(((F) roundTrip(new Local().method())).apply(4));
        Object anonymous = new Object() { F field = i -> "anonym" + i; }.field;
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
        Runnable plain = (Runnable & Serializable & Cloneable) () -> System.out.println("kjørt");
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

/// Krysningskast gir `checkcast` per komponent, og lambdaen får det siste funksjonelle.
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
        Object value = (Supplier<String> & Marker) () -> "verdi";
        System.out.println(value instanceof Marker);
        System.out.println(value instanceof Serializable);
        System.out.println(((Supplier<?>) value).get());
        Object text = "tekst";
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

/// Et grensesnitt som overstyrer en generisk metode med annen erasure har én abstrakt metode;
/// uten egen brometode i grensesnittet bygger `altMetafactory` broen.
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

/// Lambdaen er statisk når kroppen bare kaller statiske metoder eller oppretter klasser uten
/// ytre instans, som hos javac.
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
