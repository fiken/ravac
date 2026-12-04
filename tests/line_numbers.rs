//! Linjenummertabeller som javacs: `return` i `<clinit>` og konstruktører uten kildekropp,
//! blokklambdaer og lambdaer javac lager for metodereferanser.
mod common;

use common::compare_class_files;

#[test]
fn implicit_returns_get_the_line_of_the_last_initializer() {
    compare_class_files(
        "line-numbers",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.function.*;

public class Main {
    static int counter;
    int first = 1;

    static {
        counter = 3;
    }

    {
        first += counter;
    }

    static class Fields {
        static final Object LATE = new Object();
        int value =
            4;
    }

    static Runnable block() {
        return () -> {
            counter++;
        };
    }

    static IntFunction<int[]> arrays() {
        return int[]::new;
    }

    static UnaryOperator<int[]> copies() {
        return int[]::clone;
    }

    public static void main(String[] args) {
        block().run();
        int[] copy = copies().apply(arrays().apply(2));
        System.out.println(new Main().first + counter + new Fields().value + copy.length);
    }
}
"#,
        )],
        &["demo.Main", "demo.Main$Fields"],
    );
}

#[test]
fn calls_and_null_checks_mark_the_line_of_their_arguments() {
    compare_class_files(
        "line-numbers-calls",
        &[(
            "demo/Main.java",
            r#"package demo;
import java.util.function.*;

public class Main {
    static class Box<T> { T[] last; }

    static String join(String a,
                       String b) {
        return a + b;
    }

    public static void main(String[] args) {
        Box<String> box = new Box<>();
        box.last = new String[] {"x"};
        System.out.println(box.last.getClass().getSimpleName());
        String text = join("a",
                           "b")
            .trim()
            .concat(
                "c");
        Supplier<String> s =
            text
                ::trim;
        System.out.println(text + s.get());
    }
}
"#,
        )],
        &["demo.Main"],
    );
}
