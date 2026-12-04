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
