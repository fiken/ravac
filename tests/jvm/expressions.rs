//! Literals, strings, operators, casts and arrays.
use crate::common::{Workspace, compare_program, execute, jdk, success};
use std::{fs, process::Command};

#[test]
fn bounded_unboxing_and_reference_equality_match_javac() {
    compare_program(
        "bounded-unboxing",
        r#"package demo;
        import java.util.*;
        class Main {
            interface A {}
            interface B {}
            static class Both implements A, B {}
            static boolean same(A a, B b) { return a == b; }
            static long widen(long x) { return x; }
            static <T extends Integer, U extends T> long sum(List<U> values) {
                long total = 0;
                for (long x : values) total += x;
                return total + widen(values.get(0)) + (values.get(0) + 1);
            }
            static <T extends Boolean> boolean flag(T b) { return b ? b : false; }
            static <T extends Long> T next(T n) { return ++n; }
            static <T extends Integer> T previous(T[] a) { return a[0]--; }
            static int read(List<? extends Integer> values) { return values.get(0); }
            public static void main(String[] args) {
                Both both = new Both();
                System.out.println(same(both, both));
                System.out.println(same(both, new Both()));
                System.out.println(sum(Arrays.asList(2, 3)));
                System.out.println(flag(true));
                System.out.println(next(20L));
                Integer[] numbers = { 42 };
                System.out.println(previous(numbers));
                System.out.println(numbers[0]);
                System.out.println(read(Arrays.asList(7)));
                try { read(Arrays.asList((Integer) null)); }
                catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#,
    );
}

#[test]
fn string_literals_use_jvm_modified_utf8() {
    let source = r#"package demo;
        class Main {
            static String echo(String value) { return value; }
            public static void main(String[] args) {
                String text = echo("Café 🌱\n\"ok\"");
                System.out.println(text);
            }
        }"#;
    assert_eq!(
        compare_program("strings", source),
        "Café 🌱\n\"ok\"\n".as_bytes()
    );
}

#[test]
fn instance_constants_keep_java_client_and_receiver_semantics() {
    let w = Workspace::new("instance-constants");
    let settings = w.0.join("Settings.java");
    let main = w.0.join("Main.java");
    fs::write(
        &settings,
        r#"package demo;
        public class Settings {
            public final String first = BASE;
            public static final String BASE = "item";
            public final String label = first + "7";
            public final int key = 7;
            public final long dynamic = flag() ? 9L : 10L;
            static boolean flag() { return true; }
        }"#,
    )
    .unwrap();
    fs::write(
        &main,
        r#"package demo;
        class Main extends Settings {
            static Main missing() { System.out.println("receiver"); return null; }
            String find(int n) { switch(n) { case key: return label; default: return "missing"; } }
            public static void main(String[] args) {
                Main s = new Main();
                System.out.println(s.find(7));
                System.out.println(s.dynamic);
                try { System.out.println(missing().label); }
                catch (NullPointerException e) { System.out.println("null"); }
            }
        }"#,
    )
    .unwrap();
    let ours = w.0.join("ours");
    let reference = w.0.join("reference");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&ours)
            .arg(&settings),
    );
    success(
        jdk("javac")
            .arg("-d")
            .arg(&reference)
            .arg(&settings)
            .arg(&main),
    );
    success(
        jdk("javac")
            .arg("-cp")
            .arg(&ours)
            .arg("-d")
            .arg(&ours)
            .arg(&main),
    );
    let expected = execute(&reference).stdout;
    assert_eq!(expected, b"item7\n9\nreceiver\nnull\n");
    assert_eq!(execute(&ours).stdout, expected);
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-cp")
            .arg(&ours)
            .arg("-d")
            .arg(&ours)
            .arg(&main),
    );
    assert_eq!(execute(&ours).stdout, expected);
}

#[test]
fn long_chains_of_string_literals_fold_without_recursion() {
    let literals = r#""ab"+"#.repeat(16_000);
    let source = format!(
        r#"package demo;
        class Main {{
            static final String text = {literals}"x";
            public static void main(String[] args) {{
                System.out.println(text.length());
                System.out.println(text.substring(31998));
            }}
        }}"#
    );
    assert_eq!(compare_program("deep-concat", &source), b"32001\nabx\n");
}

#[test]
fn string_addition_matches_javac_for_constants_and_runtime_operands() {
    let s = r#"package demo; public class Main {
        static int n;
        public String toString() { return "obj" + n; }
        static String bump() { n = n + 1; return "x"; }
        public static void main(String[] args) {
            String v = "";
            if (v + "" == "") System.out.println("interned");
            if ("num" + (2 * 4) == "num8") System.out.println("constant");
            System.out.println(new Main() + bump());
            System.out.println(true + v + 3 + null);
            boolean b = n == 1;
            System.out.println((b ? new Main() : "unused") + bump());
            System.out.println(bump() + (b ? "ok" : new Main()));
            System.out.println((b ? 7 : 1.5) + v);
        }
    }"#;
    assert_eq!(
        compare_program("concat", s),
        b"constant\nobj0x\ntrue3null\nobj1x\nxok\n7.0\n"
    );
}

#[test]
fn compound_concat_keeps_intermediate_results_as_strings() {
    // The first argument and literal fill the recipe. Only the final
    // invokedynamic can return the compound assignment's declared type.
    let source = r#"package demo;
class Main {
    public static void main(String[] args) {
        Object a = "a";
        CharSequence b = "b";
        a += "FILL" + args.length;
        b += "FILL" + args.length;
        System.out.println(a.toString().length() + ":" + b.length());
    }
}"#.replace("FILL", &"x".repeat(32766));
    assert_eq!(compare_program("compound-concat-split", &source), b"32768:32768\n");
}

#[test]
fn concat_modes_preserve_order_and_fit_factory_limits() {
    let w = Workspace::new("concat-modes");
    let terms = "+ n".repeat(205);
    let source = r#"package demo;
class Main {
    static String wide(long n) { return "x" WIDE; }
    static String reference(StringBuilder b) { return "" + b + b.append("b"); }
    public static void main(String[] args) {
        StringBuilder b = new StringBuilder("a");
        System.out.println(reference(b));
        Object x = b;
        x += "" + b.append("c");
        System.out.println(x);
        System.out.println(wide(3).length());
        String s = "s";
        System.out.println(("" + s) == s);
        System.out.println("\001" + s + (s.isEmpty() ? 3 : 4) + "\002" + (char[])null);
    }
}"#
    .replace("WIDE", &terms);
    fs::write(w.0.join("Main.java"), source).unwrap();
    for (release, mode, bootstrap) in [
        ("8", None, None),
        ("21", Some("inline"), None),
        ("21", Some("indy"), Some("makeConcat")),
        (
            "21",
            Some("indyWithConstants"),
            Some("makeConcatWithConstants"),
        ),
        ("21", None, Some("makeConcatWithConstants")),
    ] {
        for (name, mut cc) in [
            ("ours", Command::new(env!("CARGO_BIN_EXE_ravac"))),
            ("jdk", jdk("javac")),
        ] {
            let out = w.0.join(name);
            fs::create_dir_all(&out).unwrap();
            if let Some(mode) = mode {
                cc.arg(format!("-XDstringConcat={mode}"));
            }
            success(
                cc.current_dir(&w.0)
                    .args(["--release", release, "-Xlint:-options", "-d"])
                    .arg(&out)
                    .arg("Main.java"),
            );
            assert_eq!(
                execute(&out).stdout,
                b"aab\nababc\n206\nfalse\n\x01s4\x02null\n"
            );
            let dump = success(jdk("javap").arg("-v").arg(out.join("demo/Main.class")));
            let dump = String::from_utf8(dump.stdout).unwrap();
            if let Some(bootstrap) = bootstrap {
                assert!(
                    dump.contains(&format!("StringConcatFactory.{bootstrap}:")),
                    "{release} {mode:?}"
                );
            } else {
                assert!(!dump.contains("StringConcatFactory"), "{release} {mode:?}");
            }
        }
    }
}

#[test]
fn javac_inlines_ravac_constants_without_initializing_the_owner() {
    let w = Workspace::new("constant-fields");
    let a = w.0.join("A.java");
    let b = w.0.join("B.java");
    let main = w.0.join("Client.java");
    fs::write(
        &a,
        r#"public class A {
        public static final int VALUE = B.BASE + 2;
        public static final boolean ON = true;
        public static final String LABEL = "item" + VALUE;
        public static final String DYNAMIC = build();
        static String build() { System.out.println("init"); return LABEL; }
    }"#,
    )
    .unwrap();
    fs::write(&b, "public class B { public static final int BASE = 5; }").unwrap();
    let out = w.0.join("classes");
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&out)
            .arg(&a)
            .arg(&b),
    );
    fs::write(
        &main,
        r#"public class Client { public static void main(String[] args) {
        switch(7) { case A.VALUE: System.out.println(A.ON + ":" + A.LABEL); }
        System.out.println(A.DYNAMIC);
    } }"#,
    )
    .unwrap();
    success(
        jdk("javac")
            .arg("-cp")
            .arg(&out)
            .arg("-d")
            .arg(&out)
            .arg(main),
    );
    assert_eq!(
        success(
            jdk("java")
                .args(["-Xverify:all", "-cp"])
                .arg(&out)
                .arg("Client")
        )
        .stdout,
        b"true:item7\ninit\nitem7\n"
    );
    fs::write(
        &a,
        "class A { static final int F = G; static final int G = 7; }",
    )
    .unwrap();
    let error = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .arg("-d")
        .arg(&out)
        .arg(a)
        .output()
        .unwrap();
    assert!(!error.status.success());
}

#[test]
fn long_arithmetic_and_calls_preserve_two_slot_values() {
    let source = r#"package demo; public class Main {
        static final long OFFSET = 5000000000L + 1;
        long n;
        Main(long n) { this.n = n; }
        static long sum(int start, long... values) {
            long total = start;
            for (long n : values) total = total + n;
            return total;
        }
        static long f(long a, int b, long c) { return a * b - c; }
        public static void main(String[] args) {
            Main m = new Main(OFFSET);
            System.out.println(sum(2, 3, m.n, -4L));
            long x = f(5, 4, 9);
            System.out.println(2 + x + " items");
            if (x > args.length) System.out.println(x % 4);
            sum(0, 1);
        }
    }"#;
    assert_eq!(
        compare_program("long", source),
        b"5000000002\n13 items\n3\n"
    );
}

#[test]
fn statement_expressions_and_grouped_qualifiers_match_javac() {
    let w = Workspace::new("statement-expressions");
    let file = w.0.join("C.java");
    for body in [
        "(i = 2); ((m()));",
        "for ((i++); b; (m())) {}",
        "switch (i) { default -> i+2; }",
        "Runnable r = () -> { 42; };",
        "Runnable r = () -> (m());",
        "(name): ;",
        "i = b ? i = 1 : i = 2;",
        "((Integer)).toString(42); (java.lang).System.out.println(i);",
        "switch(i) { case (Integer).MAX_VALUE: break; }",
        "(C).m();",
    ] {
        fs::write(
            &file,
            format!(
                "class C {{ static int m() {{return 1;}} void f(int i, boolean b) {{\n{body}\n}} }}"
            ),
        )
        .unwrap();
        let compile = |mut c: Command| {
            let out = c
                .current_dir(&w.0)
                .args(["-g:none", "-XDrawDiagnostics", "C.java"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1), "{body}");
            String::from_utf8(out.stderr).unwrap()
        };
        assert_eq!(
            compile(Command::new(env!("CARGO_BIN_EXE_ravac"))),
            compile(jdk("javac")),
            "{body}"
        );
    }
    fs::write(
        &file,
        "class C { static final int value = (Integer).MAX_VALUE; }",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ravac"))
        .current_dir(&w.0)
        .args(["-g:none", "C.java"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(!w.0.join("C.class").exists());
}

#[test]
fn character_and_numeric_casts_match_javac() {
    let src = r#"package demo; public class Main {
        public static void main(String[] args) {
            char c = 'ø';
            System.out.println("value=" + c);
            long n = 65_537L;
            System.out.println((int)(char)n);
            System.out.println((short)(n + 32_767));
            System.out.println(Math.abs((long)-12));
        }
    }"#;
    assert_eq!(
        compare_program("numeric-casts", src),
        "value=ø\n1\n-32768\n12\n".as_bytes()
    );
}

#[test]
fn primitive_casts_unbox_references_and_check_widening() {
    let src = r#"package demo; class Main {
        static <T extends Integer> long widen(T value) { return (long) value; }
        public static void main(String[] args) {
            Integer i = 42;
            Number n = 11L;
            Object c = 'x';
            System.out.println((double) i);
            System.out.println(widen(i));
            System.out.println((long) n);
            System.out.println((char) c);
            try { System.out.println((int) n); }
            catch (ClassCastException e) { System.out.println("cast"); }
            c = null;
            try { System.out.println((byte) c); }
            catch (NullPointerException e) { System.out.println("null"); }
        }
    }"#;
    assert_eq!(
        compare_program("unbox-casts", src),
        b"42.0\n42\n11\nx\ncast\nnull\n"
    );

    let workspace = Workspace::new("invalid-unbox-casts");
    let file = workspace.0.join("Bad.java");
    for (from, to) in [("Integer", "byte"), ("Number", "char"), ("Boolean", "int")] {
        let src = format!("class Bad {{ {to} cast({from} v) {{ return ({to}) v; }} }}");
        fs::write(&file, &src).unwrap();
        for mut compiler in [jdk("javac"), Command::new(env!("CARGO_BIN_EXE_ravac"))] {
            let result = compiler
                .arg("-d")
                .arg(&workspace.0)
                .arg(&file)
                .output()
                .unwrap();
            assert!(!result.status.success(), "{compiler:?} accepted {src}");
        }
    }
}

#[test]
fn hex_literals_round_once_to_their_declared_precision() {
    let source = r#"package demo;
        class Main {
            static int bits(float f) { return Float.floatToRawIntBits(f); }
            static long bits(double d) { return Double.doubleToRawLongBits(d); }
            public static void main(String[] args) {
                System.out.println(bits(0x1.000001p0f));
                System.out.println(bits(0x1.00000100000000000000001p0f));
                System.out.println(bits(0x1.00000000000008p0));
                System.out.println(bits(0x1.00000000000008000000001p0));
                System.out.println(bits(0x.8000_0000_0000_0000_0001p-149f));
                System.out.println(bits(0x1.fffffep-127f));
                System.out.println(bits(-0x0p9999999999999999999999));
                System.out.println(-9_223_372_036_854_775_808L);
            }
        }"#;
    assert_eq!(
        compare_program("hex-rounding", source),
        b"1065353216\n1065353217\n4607182418800017408\n4607182418800017409\n1\n8388608\n-9223372036854775808\n-9223372036854775808\n"
    );
}

#[test]
fn grouped_numeric_conditional_rounds_before_widening() {
    let source = r#"package demo;
class Main {
    static long value(double d) { return (long) d; }
    static <T> T id(T t) { return t; }
    public static void main(String[] args) {
        boolean flag = args.length == 0;
        long l = 999999999999L;
        int n = 16777217;
        float f = 3.5f;
        double a = (flag ? l : f);
        double b = flag ? l : f;
        System.out.println((long) a + " " + (long) b);
        System.out.println(value((flag ? n : f)) + " " + value(flag ? n : f));
        System.out.println(value((flag ? n : id(f))));
    }
}"#;
    assert_eq!(
        compare_program("grouped-conditional-rounding", source),
        b"999999995904 999999999999\n16777216 16777217\n16777217\n"
    );
}

#[test]
fn conditional_rounding_follows_the_scope_of_pattern_bindings() {
    let source = r#"package demo;
import java.util.function.DoubleSupplier;
class Main {
    static double value(double d) { return d; }
    public static void main(String[] args) {
        Object o = 1;
        int n = 16777217;
        float f = 3.5f;
        double a = o instanceof Integer x ? n : f;
        double b = args.length == 0 ? value(o instanceof Integer x ? n : f) : 0;
        DoubleSupplier s = () -> o instanceof Integer x ? n : f;
        System.out.println((long) a + " " + (long) b + " " + (long) s.getAsDouble());
    }
}"#;
    assert_eq!(
        compare_program("binding-conditional-rounding", source),
        b"16777216 16777217 16777216\n"
    );
}

#[test]
fn floating_point_promotions_and_nan_branches_match_javac() {
    let src = r#"package demo; public class Main {
        static double mixed(int n, float f) { return .5 + n * f + 1e-1D; }
        static boolean test(double a, double b) { return a < b || a >= b; }
        public static void main(String[] args) {
            System.out.println(mixed(3, 2.5F));
            double nan = 0.0 / 0.0;
            System.out.println(test(nan, 0));
            System.out.println(nan != nan);
            float f = (float)42.5;
            System.out.println((int)f++);
            System.out.println(f);
        }
    }"#;
    assert_eq!(
        compare_program("float-promotion", src),
        b"8.1\nfalse\ntrue\n42\n43.5\n"
    );
}

#[test]
fn text_blocks_match_javac_after_indentation_and_escape_processing() {
    let source = r####"package demo; class Main {
        static final String SQL = """
                SELECT "field",\s
                  2 FROM \
                table_name
                WHERE x = 'ø'
              """;
        public static void main(String[] args) {
            System.out.println(SQL);
            System.out.println("""
                \"""embedded\"""
                \101\377\477""");
        }
    }"####
        .replace('\n', "\r\n");
    compare_program("text-block", &source);
}

#[test]
fn bit_masks_and_radix_literals_match_javac() {
    let src = r#"package demo; class Main {
        static final int MASK = 0xffFF_ffff ^ 017;
        static int calls;
        static boolean next() { calls = calls + 1; return true; }
        public static void main(String[] args) {
            int v = 0b1010;
            System.out.println((~v & 0xFF | v ^ 044) + MASK);
            System.out.println(0xffFF_FFFF_FFFF_ffffL & (v + 1));
            System.out.println(false & next() | true ^ next());
            System.out.println(calls);
        }
    }"#;
    compare_program("bit-masks", src);
}

#[test]
fn indexed_updates_for_loops_and_synchronized_methods_match_javac() {
    let src = r#"package demo;
        public class Main {
            long seq = 2;
            synchronized long next() { return seq++; }
            public static void main(String[] args) throws Exception {
                Main m = new Main();
                System.out.println(m.next() + m.next());
                byte[] a = new byte[3];
                int count = 0, sum = 0;
                for (int i = 0; i < a.length; ++i) {
                    a[i] = (byte)(126 + i);
                    if (i == 1) continue;
                    sum += a[i]++;
                    count++;
                }
                System.out.println(sum + ":" + count + ":" + a[2]);
                long[] b = { 7L };
                System.out.println(++b[0]);
                System.out.println(java.lang.reflect.Modifier.isSynchronized(Main.class.getDeclaredMethod("next").getModifiers()));
            }
        }"#;
    assert_eq!(
        compare_program("indexed-updates", src),
        b"5\n-2:2:-127\n8\ntrue\n"
    );
}

#[test]
fn boxed_operands_preserve_identity_and_unbox_before_the_next_operand() {
    let source = r#"package demo;
        class Main {
            static int calls;
            static long next() { calls++; return 7L; }
            public static void main(String[] args) {
                Long a = new Long(400);
                Long b = new Long(400);
                boolean yes = true;
                System.out.println(a == b);
                System.out.println(a == (yes ? 400L : 3L));
                System.out.println((a >= b) && (b > next()));
                System.out.println(a + b);
                System.out.println(7L - b);
                System.out.println(-b);
                Boolean flag = Boolean.FALSE;
                System.out.println(flag == false);
                Long missing = null;
                System.out.println(missing + "!");
                try { long n = missing + next(); } catch (NullPointerException ignored) {}
                try { boolean ok = missing == next(); } catch (NullPointerException ignored) {}
                System.out.println(calls);
            }
        }"#;
    assert_eq!(
        compare_program("boxed-operands", source),
        b"false\ntrue\ntrue\n800\n-393\n-400\ntrue\nnull!\n1\n"
    );
}

#[test]
fn compound_updates_preserve_addresses_values_and_shift_widths() {
    let output = compare_program(
        "compound-targets",
        r#"package demo;
        class Main {
            static Main instance = new Main();
            static int calls;
            static int[] numbers = {7};
            String label;
            long count = 4L;
            static Main get() { calls++; return instance; }
            static int index() { calls++; return 0; }
            static int replace() { numbers = new int[]{99}; return 5; }
            static int touch() { calls += 10; return 1; }
            public static void main(String[] args) {
                int[] before = numbers;
                int n = (numbers[index()] *= calls == 1 ? replace() : 0);
                System.out.println(n + ":" + before[0] + ":" + numbers[0]);
                System.out.println(get().count += calls == 2 ? (instance.count = 20L) : 0L);
                get().label += calls == 3 ? 4 : 0;
                System.out.println(instance.label);
                short mask = 1;
                mask <<= 15L;
                mask |= 2;
                System.out.println(mask >> 1);
                long wide = -1L;
                wide >>>= 33;
                System.out.println(wide);
                System.out.println(2 + 3 << 2);
                Boolean flag = true;
                flag ^= false;
                System.out.println(flag.booleanValue());
                try { numbers[4] += touch(); } catch (ArrayIndexOutOfBoundsException ok) {}
                System.out.println(calls);
            }
        }"#,
    );
    assert_eq!(
        output,
        b"35:35:99\n24\nnull4\n-16383\n2147483647\n20\ntrue\n3\n"
    );
}

#[test]
fn local_array_declarators_and_unary_promotion_match_javac() {
    let source = r#"package demo;
        import java.lang.annotation.*;
        class Main {
            @Target(ElementType.TYPE_USE) @interface Mark {}
            static class Inner { int value() { return 7; } }
            static String select(int x) { return "int"; }
            static String select(byte x) { return "byte"; }
            public static void main(String[] args) {
                Main.@Mark Inner inner = new Inner();
                int a[] = {1, 2}, b = inner.value(), c @Mark [][] = {a};
                int[] d[] = c, e = a;
                for (int row[] : d) System.out.println(row[0] + e[1] + b);
                byte small = 3;
                Byte boxed = small;
                System.out.println(select(+boxed));
                System.out.println("v" + +small);
                System.out.println(1.0 / +(-0.0));
            }
        }"#;
    assert_eq!(
        compare_program("local-arrays-and-plus", source),
        b"10\nint\nv3\n-Infinity\n"
    );
}

#[test]
fn array_clone_copies_the_array_and_preserves_its_type() {
    let source = r#"package demo; class Main {
        static int calls = 0;
        static long[] data() { calls++; return new long[]{2, 5}; }
        public static void main(String[] args) {
            long[] a = data().clone();
            System.out.println(a[1] + calls);
            String[][] grid = {{"x"}};
            String[][] copy = grid.clone();
            copy[0][0] = "y";
            System.out.println(grid[0][0]);
            System.out.println(grid.equals(copy));
            Class<? extends String[][]> type = copy.getClass();
            System.out.println(type.getName());
            Object[] objects = new String[]{"entry"};
            System.out.println(objects.clone().getClass().getName());
            try { a = null; a.clone(); }
            catch (NullPointerException e) { System.out.println("null"); }
        }
    }"#;
    assert_eq!(
        compare_program("array-clone", source),
        b"6\ny\nfalse\n[[Ljava.lang.String;\n[Ljava.lang.String;\nnull\n"
    );
}

#[test]
fn increment_boxed_numbers_preserves_postfix_identity() {
    let src = r#"package demo; class Main {
        static Long field = 300L;
        static int calls;
        static int index() { calls++; return 0; }
        public static void main(String[] args) {
            Integer i = 1000;
            Integer original = i;
            Integer old = i++;
            System.out.println(original == old);
            System.out.println(i.intValue());
            System.out.println((++field).longValue());
            Byte[] bytes = {127};
            System.out.println((++bytes[index()]).intValue());
            System.out.println(calls);
            Double n = null;
            try { n--; } catch (NullPointerException e) { System.out.println(n == null); }
        }
    }"#;
    assert_eq!(
        compare_program("boxed-inc", src),
        b"true\n1001\n301\n-128\n1\ntrue\n"
    );
}

#[test]
fn multidimensional_arrays_evaluate_lengths_before_allocation() {
    let output = compare_program(
        "multi-array-lengths",
        r#"package demo;
        class Main {
            static int calls;
            static int size(int n) { calls = calls * 10 + 1; return n; }
            static int fail() { throw new IllegalStateException(); }
            static String[][][] rows(boolean b) {
                return new String[size(2)][b ? size(3) : fail()][];
            }
            static int oldBrackets()[][] { return new int[1][2]; }
            public static void main(String[] args) {
                String[][][] values = rows(true);
                System.out.println(values.length + ":" + values[0].length + ":" + values[1][2]);
                System.out.println(calls);
                try { int[][] bad = new int[size(-1)][fail()]; }
                catch (IllegalStateException e) { System.out.println("right dimension evaluated"); }
                try { int[][] bad = new int[0][size(-1)]; }
                catch (NegativeArraySizeException e) { System.out.println("negative dimension"); }
                System.out.println(oldBrackets()[0].length);
            }
        }"#,
    );
    assert_eq!(
        output,
        b"2:3:null\n11\nright dimension evaluated\nnegative dimension\n2\n"
    );
}

#[test]
fn unpaired_surrogates_in_string_literals_match_javac() {
    let output = compare_program(
        "unpaired-surrogate-strings",
        r#"package demo;
        public class Main {
            static final String C = "a\ud800b";
            static final String PAIR = "\ud83d" + "\ude00";
            @interface Tag { String value(); }
            @Tag("\udbff!") static class Tagged {}
            static String block() {
                return """
                    x\udc00y""";
            }
            static String units(String s) {
                StringBuilder b = new StringBuilder();
                for (char c : s.toCharArray()) b.append(Integer.toHexString(c)).append(' ');
                return s.length() + " " + s.hashCode() + " " + b;
            }
            public static void main(String[] args) {
                String[] values = {C, PAIR, "\uDBFF", "　\ud800﻿￹", block(),
                    "€\udfff", Tagged.class.getAnnotation(Tag.class) == null ? "" : "x"};
                for (String s : values) System.out.println(units(s));
                switch (C) {
                    case "a\ud800b" -> System.out.println("switch");
                    default -> System.out.println("default");
                }
                System.out.println(PAIR == "😀");
                System.out.println(("\ud83d" + "\ude00") != "😀");
                System.out.println(("a" + (char)0xd800) == "a\ud800");
                System.out.println(PAIR.codePointAt(0) == 0x1F600);
            }
        }"#,
    );
    assert_eq!(
        String::from_utf8(output).unwrap().lines().last(),
        Some("true")
    );
}

#[test]
fn unicode_identifiers_link_across_compilers() {
    let w = Workspace::new("unicode-identifier-linkage");
    fs::write(
        w.0.join("Library.java"),
        r#"
        pub\u0000lic class Libr\u200dary {
            // An isolated surrogate in a comment: \udfff
            public static final String S = "\ud800😀\u0000\udfff\udbff\udfff";
            public static final int OK = 42;
            public static int €x = 3;
            public static int Ⅹá = 5;
            public static int aa\ud834\udd7b = 7;
            public static char surro\ufeffgate() { return '\ud801'; }
            public static String text() { return "a\u200db"; }
        }
    "#,
    )
    .unwrap();
    fs::write(
        w.0.join("Main.java"),
        r#"
        class Main {
            public static void main(String[] args) {
                System.out.println(Library.€\u0000x + Library.Ⅹá + Library.aa\ud834\udd7b);
                System.out.println((int)Library.surrogate());
                System.out.println(Library.text().length());
                System.out.println(Library.OK);
                for (char c : Library.S.toCharArray()) System.out.println((int)c);
            }
        }
    "#,
    )
    .unwrap();
    for native_library in [true, false] {
        let compiler = |native| {
            if native {
                Command::new(env!("CARGO_BIN_EXE_ravac"))
            } else {
                jdk("javac")
            }
        };
        let out = if native_library {
            "native-lib"
        } else {
            "jdk-lib"
        };
        success(compiler(native_library).current_dir(&w.0).args([
            "-encoding",
            "UTF-8",
            "-d",
            out,
            "Library.java",
        ]));
        success(compiler(!native_library).current_dir(&w.0).args([
            "-encoding",
            "UTF-8",
            "-cp",
            out,
            "-d",
            out,
            "Main.java",
        ]));
        assert_eq!(
            success(
                jdk("java")
                    .current_dir(&w.0)
                    .args(["-Xverify:all", "-cp", out, "Main"])
            )
            .stdout,
            b"15\n55297\n3\n42\n55296\n55357\n56832\n0\n57343\n56319\n57343\n"
        );
    }
}

#[test]
fn nested_string_addition_preserves_numeric_boundaries() {
    compare_program(
        "nested-string-add",
        r#"package demo; class Main {
            public static void main(String[] args) {
                int x = 1, y = 2;
                Integer a = null;
                System.out.println(x + (y + "x"));
                System.out.println(x + y + (x + y + "x"));
                System.out.println(1 + (a + "!"));
                System.out.println(1 + ((Object)null + "yes"));
            }
        }"#,
    );
}

#[test]
fn forward_constant_dependencies_resume_without_revisiting_cycles() {
    compare_program(
        "forward-constant-dependencies",
        r#"package demo;
        class Main {
            static final int SUM = Main.B + Main.C;
            static final int A = Main.B + 1;
            static final int C = Main.D + 2;
            static final int B = Main.D + 1;
            static final int D = 2;
            static final int X = Main.Y + 1, Y = Main.X + 1;
            public static void main(String[] args) {
                switch (7) { case SUM: System.out.print(A + ":" + X + ":" + Y); }
            }
        }"#,
    );
}

#[test]
fn runtime_string_chain_preserves_constant_prefix_across_factory_calls() {
    let terms = "+ i++".repeat(420);
    let source = format!(r#"package demo; class Main {{
        public static void main(String[] args) {{
            int i = 0;
            String text = 1 + 2 + "x" {terms};
            System.out.print(text + ":" + i);
        }}
    }}"#);
    compare_program("runtime-string-chain", &source);
}
