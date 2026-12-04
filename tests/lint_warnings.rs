mod common;

use common::{Workspace, compare_diagnostics, jdk, ravac};

#[test]
fn synchronization_uses_the_monitor_declared_type() {
    let diagnostics = compare_diagnostics(
        "synchronization",
        &[(
            "Locks.java",
            r#"class Locks {
    <T extends Integer> void lock(Integer boxed, T variable, Integer[] array) {
        synchronized (boxed) {}
        synchronized (variable) {}
        synchronized (array) {}
        synchronized ((Object) boxed) {}
    }
    @SuppressWarnings("synchronization")
    void suppressed(Integer boxed) { synchronized (boxed) {} }
}"#,
        )],
        &[],
    );
    assert!(diagnostics.contains("1 warning"));
}

#[test]
fn lossy_compound_assignments_are_reported() {
    compare_diagnostics(
        "lossy",
        &[(
            "Lossy.java",
            r#"class Lossy {
    void m(byte b, short s, char c, int i, long l, float f, double d, Integer boxed) {
        b += 1; b += 1000; b += i; s -= l; c *= f; i /= d; l %= f; f += d;
        i += l; i += 'a'; d += l; boxed += 2;
        b += 127; c += 65535; c += -1; s += 1L;
    }
    @SuppressWarnings("lossy-conversions")
    void n(int i, long l) { i += l; }
}
"#,
        )],
        &["-Xlint:lossy-conversions", "-Xmaxwarns", "100"],
    );
}

const USER: &str =
    "class User {\n    Helper h;\n    Other.Nested n;\n    java.util.List<Helper> list;\n}\n";
const OTHER: &str = "public class Other {\n    public static class Nested {}\n    Helper own;\n}\n\nclass Helper {\n    Helper self;\n}\n";

#[test]
fn auxiliary_classes_are_reported_outside_their_file() {
    for flags in [&["-Xlint:auxiliaryclass"][..], &[]] {
        compare_diagnostics(
            "auxiliary",
            &[("User.java", USER), ("Other.java", OTHER)],
            flags,
        );
    }
}

#[test]
fn auxiliary_classes_from_class_files_are_reported() {
    let workspace = Workspace::new("auxiliary_classfile");
    std::fs::write(workspace.0.join("Other.java"), OTHER).unwrap();
    std::fs::write(workspace.0.join("User.java"), USER).unwrap();
    let status = jdk("javac")
        .current_dir(&workspace.0)
        .args(["-d", "lib", "Other.java"])
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::remove_file(workspace.0.join("Other.java")).unwrap();
    let run = |mut compiler: std::process::Command, out: &str| {
        let output = compiler
            .current_dir(&workspace.0)
            .args([
                "-XDrawDiagnostics",
                "-Xlint:auxiliaryclass",
                "-cp",
                "lib",
                "-d",
                out,
            ])
            .arg("User.java")
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    assert_eq!(run(ravac(), "ours"), run(jdk("javac"), "reference"));
}

#[test]
fn interfaces_do_not_inherit_protected_object_methods() {
    compare_diagnostics(
        "interface_object",
        &[(
            "Iface.java",
            "interface Iface {\n    static void m(Iface i) throws Throwable {\n        i.finalize();\n        Object o = i.clone();\n        i.hashCode();\n    }\n}\n",
        )],
        &[],
    );
}

#[test]
fn static_members_selected_through_expressions_are_reported() {
    let source = r#"class S extends P {
    static int sf; static void sm() {}
    void m(S s, I i) {
        this.sf = 1; this.sm(); super.pm(); int a = super.pf; ((S) null).sm(); s.sm(); S.this.sm();
        int b = s.sf++; s.sf += 2; int c = i.K; Object o = s.sf; int d = this.pc; S.sm(); int e = P.pc;
        var obj = new Object() { static void foo() {} static int k; };
        obj.foo(); int j = obj.k;
    }
    class In { void x() { S.this.sm(); } }
    @SuppressWarnings("static") void q(S s) { s.sm(); }
}
class P { static int pf; static void pm() {} static final int pc = 3; }
interface I { int K = 1; }
"#;
    for flags in [
        &["-Xlint:static"][..],
        &["-Xlint:all", "-Werror"],
        &["-Xlint:all,-static"],
        &[],
    ] {
        compare_diagnostics("static_lint", &[("S.java", source)], flags);
    }
}

#[test]
fn safe_varargs_is_checked_like_javac() {
    compare_diagnostics(
        "safe_varargs",
        &[(
            "S.java",
            r#"import java.util.*;
import java.util.function.Supplier;
class S {
    Object f; Object[] fa;
    S(Object o) {}
    @SafeVarargs S(int x, List<String>... ls) { this((Object) ls); }
    @SafeVarargs void virt(List<String>... ls) {}
    @SafeVarargs static void nonVar(List<String> ls) {}
    @SafeVarargs static void reif(String... ss) {}
    @SafeVarargs void virtNon(int x) {}
    @SafeVarargs final void wild(List<?>... ls) { Object o = ls; }
    @SafeVarargs final Object uses(List<String>... ls) {
        Object o = ls; Object[] a = ls; List<String>[] same = ls; f = ls; this.fa = ls;
        Object[][] nested = {ls}; Object cast = (Object) ls; Object arr = (List<String>[]) ls;
        take(ls); same(ls); objs(ls, ls); new S(ls);
        Object c = true ? ls : null; Object d = ls == null ? null : ls;
        Supplier<Object> s = () -> ls; Supplier<Object> t = () -> { return ls; };
        String str = ls.length > 0 ? "" : null; Object first = ls[0];
        return ls;
    }
    @SafeVarargs private void priv(List<String>... ls) { Object o = ls; }
    @SafeVarargs static <T> void gen(T... ts) { T[] same = ts; }
    @SuppressWarnings("varargs") @SafeVarargs static void quiet(List<String>... ls) { Object o = ls; }
    static <T> void open(T... ts) {}
    static void take(Object o) {}
    @SafeVarargs static void same(List<String>... ls) {}
    static void objs(Object... os) {}
    void calls() { virt(List.of()); same(List.of()); }
}
interface I { @SafeVarargs default void d(List<String>... ls) {} @SafeVarargs static void s(List<String>... ls) {} }
"#,
        )],
        &["-Xlint:varargs,unchecked"],
    );
}
