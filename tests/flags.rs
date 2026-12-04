mod common;

use std::{fs, process::Command};

use common::{Workspace, jdk, success};

#[test]
fn analyzers_patch_module_and_xprint_match_javac() {
    let w = Workspace::new("javac-flags");
    fs::write(
        w.0.join("Find.java"),
        r#"import java.util.*;
class Find {
    interface Sam { void run(); }
    static class Box<T extends Number> { Box() {} Box(T value) {} }
    List<String> names = new ArrayList<String>();
    Sam field = new Sam() { public void run() {} };
    void locals(List<String> input) {
        int count = 33;
        long wide = 1;
        Box<?> any = new Box<Number>();
        Box<?> other = new Box<Integer>();
        Box<Number> anonymous = new Box<Number>(1) {};
        for (String name : input) { }
        Runnable shadow = new Runnable() { public void run() { Object shadow; } };
        Sam generic = new Sam() { public void run() { new Object() { }; } };
        take(new Sam() { public void run() { locals(null); } });
        GenericSam typed = new GenericSam() { public <T> void run() { } };
        Inherited member = new Inherited() { public Inner get() { return new Inner() { }; } };
    }
    interface Inherited { class Inner { } Inner get(); }
    interface GenericSam { <T> void run(); }
    void take(Sam sam) { }
}
"#,
    )
    .unwrap();
    fs::create_dir_all(w.0.join("patch/java/lang")).unwrap();
    fs::write(
        w.0.join("patch/java/lang/Peek.java"),
        "package java.lang;\npublic class Peek {\n    public static Object unsafe() { return jdk.internal.misc.Unsafe.getUnsafe(); }\n}\n",
    )
    .unwrap();
    fs::write(
        w.0.join("Printed.java"),
        "public class Printed<T> {\n    protected int count;\n    public <U extends T> U pick(U value) { return value; }\n}\n",
    )
    .unwrap();
    let mut outputs = vec![];
    for (name, tool) in [("jdk", None), ("ravac", Some(env!("CARGO_BIN_EXE_ravac")))] {
        let compiler = || {
            let mut command = tool.map_or_else(|| jdk("javac"), Command::new);
            command.current_dir(&w.0);
            command
        };
        let out = w.0.join(name);
        fs::create_dir(&out).unwrap();
        let found = success(
            compiler()
                .args(["-XDrawDiagnostics", "-XDfind=all", "-Xdiags:compact", "-d"])
                .arg(&out)
                .arg("Find.java"),
        );
        let found = String::from_utf8(found.stderr).unwrap();
        assert_eq!(
            found
                .matches("compiler.warn.diamond.redundant.args")
                .count(),
            3,
            "{found}"
        );
        assert_eq!(
            found
                .matches("compiler.warn.potential.lambda.found")
                .count(),
            3,
            "{found}"
        );
        assert_eq!(
            found.matches("compiler.warn.local.redundant.type").count(),
            2,
            "{found}"
        );
        success(
            compiler()
                .args(["--patch-module", "java.base=patch", "-d"])
                .arg(&out)
                .arg("patch/java/lang/Peek.java"),
        );
        assert!(out.join("java/lang/Peek.class").is_file());
        let hidden = compiler()
            .arg("-d")
            .arg(&out)
            .arg("patch/java/lang/Peek.java")
            .output()
            .unwrap();
        assert!(!hidden.status.success());
        let printed = success(
            compiler()
                .args(["-Xprint", "-d"])
                .arg(&out)
                .arg("Printed.java"),
        );
        assert!(!out.join("Printed.class").exists());
        outputs.push((found, printed.stdout));
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn package_info_and_dumped_modifiers_match_javac() {
    let w = Workspace::new("pkginfo-dumpmodifiers");
    fs::create_dir_all(w.0.join("p")).unwrap();
    fs::write(w.0.join("p/package-info.java"), "package p;\n").unwrap();
    fs::write(
        w.0.join("p/A.java"),
        r#"package p;
public abstract class A {
    protected static final int X = 1;
    private transient volatile Object o;
    public synchronized native void n();
    protected abstract void s();
    interface I { void m(); }
    static enum E { ONE }
    class Inner { private Inner() { } }
}
"#,
    )
    .unwrap();
    let mut outputs = vec![];
    for (name, tool) in [("jdk", None), ("ravac", Some(env!("CARGO_BIN_EXE_ravac")))] {
        let out = w.0.join(name);
        let mut command = tool.map_or_else(|| jdk("javac"), Command::new);
        let output = success(
            command
                .current_dir(&w.0)
                .args([
                    "--release",
                    "21",
                    "-Xpkginfo:always",
                    "--debug=dumpmodifiers=cfim",
                    "-d",
                ])
                .arg(&out)
                .args(["p/package-info.java", "p/A.java"]),
        );
        let package_info = common::javap(&out, "p.package-info");
        outputs.push((String::from_utf8(output.stderr).unwrap(), package_info));
    }
    assert!(outputs[0].0.contains("CLASSFILE"), "{}", outputs[0].0);
    assert_eq!(outputs[1], outputs[0]);
}
