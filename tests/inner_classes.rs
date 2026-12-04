//! Indre, lokale og anonyme klasser skal få samme klassefilform som med javac: ytre instans,
//! fangede variabler, konstruktørparametre, MethodParameters og feltrekkefølge.
mod common;

use common::{Workspace, execute, jdk, ravac, success};
use std::{fs, path::Path};

/// `javap -v -p -c` uten konstantpool, filhode og poolindekser. InnerClasses (sist) er utelatt:
/// javac lister også nøstede klasser som bare refereres, i poolrekkefølge.
fn javap(classes: &Path, class: &str) -> String {
    let output = success(
        jdk("javap")
            .args(["-v", "-p", "-c", "-cp"])
            .arg(classes)
            .arg(class),
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines = vec![];
    let mut pool = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if ["Classfile ", "Last modified", "SHA-256", "Compiled from"]
            .iter()
            .any(|p| trimmed.starts_with(p))
        {
            continue;
        }
        if line == "Constant pool:" {
            pool = true;
            continue;
        }
        if pool && line != "{" {
            continue;
        }
        if line == "InnerClasses:" {
            break;
        }
        pool = false;
        let words: Vec<_> = line
            .split_whitespace()
            .filter(|word| !word.starts_with('#'))
            .collect();
        lines.push(words.join(" "));
    }
    lines.join("\n")
}

/// Kompilerer `demo.Main` med begge, krever lik kjøring og lik klassefil for `classes`.
fn compare_classes(name: &str, source: &str, classes: &[&str], flags: &[&str]) {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let (ours, reference) = (workspace.0.join("ours"), workspace.0.join("reference"));
    success(
        jdk("javac")
            .args(["--release", "21"])
            .args(flags)
            .arg("-d")
            .arg(&reference)
            .arg(&file),
    );
    success(ravac().args(flags).arg("-d").arg(&ours).arg(&file));
    assert_eq!(execute(&ours).stdout, execute(&reference).stdout);
    for class in classes {
        let class = format!("demo.Main${class}");
        assert_eq!(javap(&ours, &class), javap(&reference, &class), "{class}");
    }
}

const CAPTURES: &str = r#"
package demo;

class Base {
    final String text;
    Base(String s, final int k, Object... rest) { text = s + k + rest.length; }
    String show() { return text; }
}

public class Main {
    int field = 7;

    class Unused { int twice(int x) { return 2 * x; } }
    class Used { int read() { return field; } }
    private class Hidden { }
    class Outer { class Deep { int get() { return field; } } }

    String run(final int a, String b, long c) {
        class Loc { int g() { return a + (int) c; } }
        class Sub extends Loc { int h() { return g() + b.length(); } }
        Base o1 = new Base(b, a) { String show() { return super.show() + c + a; } };
        Object o2 = new Loc() { public String toString() { return b + g(); } };
        Object o3 = new Object() { public String toString() { return "" + field + a; } };
        Runnable r = new Runnable() { public void run() { } };
        r.run();
        return o1.show() + o2 + o3 + new Sub().h() + new Unused().twice(a) + new Used().read()
            + new Hidden() .getClass().getSimpleName() + new Outer().new Deep().get();
    }

    static String quiet(int z) {
        Object o = new Object() { public String toString() { return "z" + z; } };
        return o.toString();
    }

    public static void main(String[] args) {
        System.out.println(new Main().run(3, "bee", 40L) + quiet(5));
    }
}
"#;

const CAPTURED_CLASSES: &[&str] = &[
    "1",
    "2",
    "3",
    "4",
    "5",
    "1Loc",
    "1Sub",
    "Unused",
    "Used",
    "Hidden",
    "Outer",
    "Outer$Deep",
];

#[test]
fn captures_and_enclosing_instances_follow_javac() {
    compare_classes(
        "inner-captures",
        CAPTURES,
        CAPTURED_CLASSES,
        &["-g", "-parameters"],
    );
}

#[test]
fn synthetic_and_mandated_parameters_are_flagged_without_names() {
    compare_classes("inner-flags", CAPTURES, CAPTURED_CLASSES, &[]);
}

#[test]
fn constructors_capture_their_own_enclosing_instance_and_initialize_fields_first() {
    compare_classes(
        "inner-constructors",
        r#"
package demo;

public class Main {
    int seen;

    class C {
        int count = 1;
        final Runnable later;
        C() {
            Runnable r = new Runnable() { public void run() { seen++; } };
            class L { void g() { count++; } }
            new L().g();
            later = r;
        }
    }

    enum Kind { A, B { int weight() { return 2; } }; Kind() { } int weight() { return 1; } }

    public static void main(String[] args) {
        Main main = new Main();
        C c = main.new C();
        c.later.run();
        System.out.println(main.seen + " " + c.count + " " + Kind.B.weight() + Kind.valueOf("A"));
    }
}
"#,
        &["C", "C$1", "C$1L", "Kind", "Kind$1"],
        &["-g", "-parameters"],
    );
}

#[test]
fn anonymous_classes_in_super_arguments_reach_the_constructors_enclosing_instance() {
    compare_classes(
        "inner-super-arguments",
        r#"
package demo;

public class Main {
    String tag = "outer";
    Main() {}
    Main(Object o) { System.out.println("arg " + o.getClass().getName()); }
    void foo() {
        class One extends Main { One() { System.out.println("One " + tag); } }
        class Two extends Main {
            Two() {
                super(new One() {
                    { new One(); }
                });
            }
        }
        new Two();
    }
    public static void main(String[] args) { new Main().foo(); }
}
"#,
        &["1One", "1Two", "1Two$1"],
        &["-g", "-parameters"],
    );
}

#[test]
fn anonymous_subclasses_of_capturing_local_classes_load_captures_through_fields() {
    compare_classes(
        "inner-inherited-captures",
        r#"
package demo;

public class Main {
    Object nested(int a) {
        class L { int g() { return a; } public String toString() { return "L" + g(); } }
        class L2 { Object h() { return new L() { }; } }
        return new L2().h();
    }
    Object inAnonymous(int a) {
        class L { int g() { return a; } public String toString() { return "L" + g(); } }
        return new Object() { public String toString() { return new L() { }.toString(); } };
    }
    public static void main(String[] args) {
        Main m = new Main();
        System.out.println(m.nested(1) + " " + m.inAnonymous(2));
    }
}
"#,
        &["1L2", "1L2$1", "1", "1$1", "2L"],
        &["-g", "-parameters"],
    );
}
