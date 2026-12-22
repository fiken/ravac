//! Classes that class files refer to and that are missing on the class path.

mod common;

use common::{Workspace, jdk, ravac, success};
use std::{fs, process::Command};

const LIBRARY: &[(&str, &str)] = &[
    ("gone/C.java", "package gone; public class C { public void c() {} }"),
    ("gone/I.java", "package gone; public interface I {}"),
    ("gone/G.java", "package gone; public class G<T> {}"),
    ("gone/X.java", "package gone; public class X extends Exception {}"),
    (
        "gone/A.java",
        "package gone; import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) public @interface A {}",
    ),
    (
        "lib/Conv.java",
        "package lib; import gone.*;
public class Conv { public Conv(C c) {} public Conv(C c, String s) {} public void own() {} }",
    ),
    (
        "lib/M.java",
        "package lib; import gone.*; import java.util.*;
public class M {
    public static void one(C c) {}
    public static void generic(G<String> g) {}
    public static void bounded(List<? extends C> l) {}
    public static void over(C c) {}
    public static void over(String s) {}
    public static void various(String s, C... c) {}
    public static <T extends C> void variable(T t) {}
    public static int number(C c) { return 0; }
    public static String text(C c) { return null; }
    public static C result() { return null; }
    public static List<C> results() { return null; }
    public static void thrower() throws X {}
}",
    ),
    ("lib/SubC.java", "package lib; public class SubC extends gone.C { public void own() {} }"),
    ("lib/SubI.java", "package lib; public class SubI implements gone.I { public void own() {} }"),
    ("lib/Exc.java", "package lib; public class Exc extends gone.X {}"),
    ("lib/ListC.java", "package lib; public class ListC extends java.util.ArrayList<gone.C> {}"),
    ("lib/Bound.java", "package lib; public class Bound<T extends gone.C> {}"),
    ("lib/Fun.java", "package lib; public interface Fun { void go(gone.C c); }"),
    ("lib/Rec.java", "package lib; public record Rec(gone.C c, int i) {}"),
    (
        "lib/Abs.java",
        "package lib; public abstract class Abs { public gone.C get() { return null; } }",
    ),
    (
        "lib/Old.java",
        "package lib; import gone.A;
public interface Old {
    @Deprecated(forRemoval = true) void old(@A String s);
    @Deprecated void older(@A String s);
    @A String current(@A String s);
}",
    ),
];

/// Compiles each program against `LIBRARY` without the package `gone`, and compares exit codes
/// and diagnostics, raw and formatted if `raw`.
fn compare(name: &str, programs: &[&str], raw: bool) {
    let w = Workspace::new(name);
    for (path, source) in LIBRARY {
        let file = w.0.join("src").join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let sources = LIBRARY.iter().map(|(path, _)| format!("src/{path}"));
    success(jdk("javac").current_dir(&w.0).args(["-nowarn", "-d", "cls"]).args(sources));
    fs::remove_dir_all(w.0.join("cls/gone")).unwrap();
    for program in programs {
        fs::write(w.0.join("T.java"), format!("import lib.*; import java.util.*;\n{program}")).unwrap();
        let run = |mut compiler: Command, mode: &[&str]| {
            let compiler = compiler.current_dir(&w.0).args(mode);
            let output = compiler.args(["-d", "out", "-cp", "cls", "T.java"]).output().unwrap();
            // javac's code generator fails with an internal error once the diagnostic is out.
            let text = String::from_utf8(output.stderr).unwrap();
            let lines = text.lines().filter(|l| !l.starts_with("printing javac parameters"));
            (output.status.code(), lines.map(|l| format!("{l}\n")).collect::<String>())
        };
        for mode in [&["-XDrawDiagnostics"][..], &[]].into_iter().skip(usize::from(!raw)) {
            assert_eq!(run(ravac(), mode), run(jdk("javac"), mode), "{mode:?} {program}");
        }
    }
}

fn compare_statements(name: &str, statements: &[&str]) {
    let programs: Vec<_> = (statements.iter())
        .map(|s| format!("class T {{ void t(Object o) {{ {s} }} }}"))
        .collect();
    compare(name, &programs.iter().map(String::as_str).collect::<Vec<_>>(), true);
}

#[test]
fn constructor_parameters() {
    compare_statements(
        "missing-constructor",
        &[
            "new Conv(null);",
            "Conv c = new Conv(null);",
            "new Conv(new Object());",
            "new Conv(null, \"\");",
            "new Conv(1, \"\");",
            "new Conv();",
        ],
    );
    compare(
        "missing-super-constructor",
        &[
            "class T extends Conv { T() { super(null); } }",
            "class T extends Conv { T() { super(\"\"); } }",
            "class T { Object c = new Conv(null); }",
        ],
        true,
    );
}

#[test]
fn method_parameters() {
    compare_statements(
        "missing-parameter",
        &[
            "M.one(null);",
            "M.one(\"\");",
            "M.one(\"\"); M.one(\"\");",
            "M.one();",
            "M.one(true ? null : \"\");",
            "M.generic(null);",
            "M.bounded(null);",
            "M.bounded(new ArrayList<>());",
            "M.bounded(new ArrayList<String>());",
            "M.over(null);",
            "M.over(\"\");",
            "M.various(\"\");",
            "M.various(\"\", 1);",
            "M.various(1);",
            "M.variable(null);",
            "int i = M.number(null);",
            "int i = 1 + M.number(null);",
            "String s = M.text(null);",
            "Runnable r = () -> M.one(null);",
            "java.util.function.Consumer<String> c = M::one;",
            "Fun f = x -> {};",
        ],
    );
}

#[test]
fn supertypes() {
    compare_statements(
        "missing-supertype",
        &[
            "new SubC();",
            "new SubC().own();",
            "new SubC().c();",
            "Runnable r = new SubC();",
            "Runnable r = new SubI();",
            "new SubC() {};",
            "Object l = List.of(new SubC());",
            "String s = \"\" + new SubC();",
            "Object x = o == null ? new SubC() : \"\";",
            "System.out.println(new SubC());",
            "System.out.println(new SubI());",
            "Object x = new ListC().get(0);",
            "Bound<?> b = null;",
            // javac asks for none of the missing supertypes.
            "SubC s = new SubC(); o = s; s = (SubC) o; s.own();",
            "Objects.requireNonNull(new SubC());",
            "List<SubC> l = new ArrayList<>(); l.add(new SubC()); l.get(0).own();",
            "Map<String, SubI> m = new HashMap<>(); m.put(null, new SubI());",
            "Object[] a = { new SubC(), \"\" };",
        ],
    );
    compare(
        "missing-inherited-supertype",
        &[
            "class T extends SubC {}",
            "class T extends ListC {}",
            "class T<X extends SubC> {}",
            "class T { void m() throws Exc {} }",
        ],
        true,
    );
}

#[test]
fn results_and_exceptions() {
    compare_statements(
        "missing-result",
        &[
            "M.result();",
            "Object x = M.result();",
            "M.result().c();",
            "var x = M.result();",
            "Object x = M.results();",
            "Object x = M.results().get(0);",
            "for (Object x : M.results()) {}",
            "M.thrower();",
            "try { M.thrower(); } catch (Exception e) {}",
            "boolean b = o instanceof Rec(var c, var i);",
        ],
    );
    compare(
        "missing-overridden-result",
        &["class T extends Abs { public String get() { return null; } }"],
        true,
    );
}

/// javac prints the annotations of parameter types since JDK 22, which needs their classes. It
/// swallows the failure in raw diagnostics.
#[test]
fn annotations_of_printed_types() {
    compare(
        "missing-annotation",
        &[
            "abstract class T implements Old { public void old(String s) {} }",
            "abstract class T implements Old { public void old(String s) { int i = \"\"; } }",
            "abstract class T implements Old { @SuppressWarnings(\"removal\") public void old(String s) {} }",
            "abstract class T implements Old { public void older(String s) {} }",
            "class T { void t(Old o) { o.old(\"\"); } }",
            "class T { void t(Old o) { o.current(\"\"); o.older(\"\"); } }",
        ],
        false,
    );
}

#[test]
fn erroneous_arguments_and_parents_give_no_further_errors() {
    common::compare_diagnostics("erroneous-values", &[("H2.java", r#"import nope.Missing;
class H2 {
    static final Tc[] C = null;
    boolean b;
    void take(int i) {}
    void m(Missing res, String s) {
        take("x" + res.info());
        take(b ? res : 1);
        test(java.util.List.of(C));
    }
    void test(java.util.List<String> l) {}
    static class S extends Missing { void m() { super.foo(); super.run(); } }
}"#)], &[]);
}

#[test]
fn imports_from_hidden_packages_are_reported_like_javac() {
    for (name, source) in [
        ("K1.java", r#"import com.sun.tools.javac.util.Log;
import com.sun.tools.javac.util.JCDiagnostic.Error;
class K1 {}"#),
        ("W.java", r#"import static com.sun.tools.javac.util.Context.foo;
import com.sun.tools.javac.util.JCDiagnostic.Factory;
import static com.sun.tools.javac.code.Type.ClassType.foo;
import com.sun.tools.javac.code.Symbol.ClassSymbol;
import static com.sun.tools.javac.tree.JCTree.JCFieldAccess.*;
import com.sun.tools.javac.tree.JCTree.JCIf;
import static com.sun.tools.javac.tree.JCTree.*;
class W { }"#),
        ("T.java", r#"import com.sun.tools.javac.util.*;
import com.sun.tools.javac.util.JCDiagnostic.Factory;
class T {}"#),
    ] {
        common::compare_diagnostics("hidden-imports", &[(name, source)], &[]);
    }
}
