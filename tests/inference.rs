mod common;

use common::{compare_diagnostics, compare_program};

#[test]
fn generic_calls_infer_from_nested_calls_lambdas_and_diamonds() {
    let output = compare_program(
        "inference-nested",
        r#"package demo;
        import java.util.*;
        import java.util.function.*;
        import java.util.stream.*;
        class Main {
            static <T, R> List<R> map(List<T> in, Function<? super T, ? extends R> f) {
                List<R> out = new ArrayList<>();
                for (T t : in) out.add(f.apply(t));
                return out;
            }
            static <T> T first(List<? extends T> list) { return list.get(0); }
            static <T extends Comparable<? super T>> T max(Collection<? extends T> c) {
                return Collections.max(c);
            }
            public static void main(String[] args) {
                List<Integer> lengths = map(Arrays.asList("a", "bb", "ccc"), String::length);
                Map<Integer, List<String>> byLength = Stream.of("x", "yy", "zz")
                    .collect(Collectors.groupingBy(String::length, TreeMap::new, Collectors.toList()));
                String joined = first(map(map(lengths, i -> i * 2), i -> "n" + i));
                System.out.println(lengths + " " + byLength + " " + joined + " " + max(lengths));
            }
        }"#,
    );
    assert_eq!(output, b"[1, 2, 3] {1=[x], 2=[yy, zz]} n2 3\n");
}

#[test]
fn conditional_with_generic_call_arm_is_a_reference_conditional() {
    compare_program(
        "inference-conditional",
        r#"package demo;
        class Main {
            static String f(Object o) { return "O"; }
            static String f(int i) { return "I"; }
            static <X extends Integer> X id() { return null; }
            static Integer boxed() { return 1; }
            public static void main(String[] args) {
                boolean c = args.length == 0;
                Object standalone = c ? Main.<Integer>id() : 0;
                System.out.println(f(c ? 0 : boxed()) + f(c ? "x" : 1) + standalone);
            }
        }"#,
    );
    compare_diagnostics(
        "inference-conditional-ambiguous",
        &[(
            "T.java",
            r#"class T {
            String f(Object o) { return null; }
            Integer f(int i) { return null; }
            <X extends Integer> X id() { return null; }
            void m(boolean c) {
                f(c ? id() : 0);
                f(c ? 0 : id());
            }
        }"#,
        )],
        &[],
    );
}

#[test]
fn diamond_analysis_reinfers_each_statement() {
    let found = compare_diagnostics(
        "inference-diamond-analysis",
        &[(
            "A.java",
            r#"public class A {
            void test(Sub1 c1, Sub2 c2, Base b) {
                t(new C<Base>(c1).set(c2));
                t(new C<Base>(b).set(c2));
            }
            static class Base {}
            static class Sub1 extends Base {}
            static class Sub2 extends Base {}
            class C<T extends Base> {
                C(T t) {}
                C<T> set(T t) { return this; }
            }
            void t(C<? extends Base> l) {}
        }"#,
        )],
        &["-XDfind=diamond"],
    );
    assert_eq!(
        found
            .matches("compiler.warn.diamond.redundant.args")
            .count(),
        1
    );
}

#[test]
fn nested_collectors_conditionals_and_varargs_infer_like_javac() {
    let output = compare_program(
        "inference-collectors",
        r#"package demo;
        import java.util.*;
        import java.util.stream.*;
        import static java.util.Comparator.comparing;
        import static java.util.stream.Collectors.*;
        class Main {
            record R(String s) {}
            static Stream<R> wrap(String s) { return Stream.of(new R(s), new R(s + s)); }
            @SafeVarargs
            static <T> Stream<T> concat(Stream<? extends T>... streams) {
                return Stream.of(streams).flatMap(s -> s);
            }
            public static void main(String[] args) {
                List<String> words = List.of("a", "bb", "cc");
                var copied = words.stream().map(R::new).collect(toCollection(ArrayList::new));
                List<R> list = copied;
                Map<Integer, Set<String>> sets =
                    new TreeMap<>(words.stream().collect(groupingBy(String::length, toCollection(TreeSet::new))));
                Map<Integer, List<R>> flat = words.stream()
                    .collect(groupingBy(String::length, TreeMap::new, flatMapping(w -> wrap(w), toList())))
                    .entrySet()
                    .stream()
                    .collect(toMap(Map.Entry::getKey, Map.Entry::getValue, (x, y) -> x, TreeMap::new));
                List<String> extra = args.length > 5 ? null : List.of("ddd");
                List<String> longest = new ArrayList<>(
                    concat(words.stream(), extra == null ? Stream.empty() : extra.stream())
                        .sorted(comparing(String::length).reversed())
                        .toList());
                System.out.println(list + " " + sets + " " + flat + " " + longest);
            }
        }"#,
    );
    assert!(output.starts_with(b"[R[s=a], R[s=bb], R[s=cc]] {1=[a], 2=[bb, cc]}"));
}
