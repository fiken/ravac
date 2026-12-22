//! Compare module-info.java compilation and module path lookup against javac.
mod common;

use common::{Workspace, jdk, ravac, success};
use std::fs;
use std::path::Path;
use std::process::Command;

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Removes constant pool indices from javap output because pool order is unspecified.
fn without_pool_indices(text: &str) -> String {
    let mut result = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '#' && chars.peek().is_some_and(char::is_ascii_digit) {
            while chars
                .peek()
                .is_some_and(|c| c.is_ascii_hexdigit() || *c == ',')
            {
                chars.next();
            }
        } else {
            result.push(c);
        }
    }
    result
}

/// Module descriptor in `out` as shown by javap, and the class files written.
fn described(out: &Path) -> String {
    let mut files: Vec<_> = walk(out);
    files.sort();
    let mut text = files.join("\n");
    let descriptor = out.join("module-info.class");
    if descriptor.is_file() {
        let javap = success(jdk("javap").arg("-v").arg(&descriptor));
        let listing = String::from_utf8(javap.stdout).unwrap();
        let keep = |line: &&str| line.starts_with("module ") || line.contains("major version");
        text.extend(listing.lines().filter(keep).map(|l| format!("\n{l}")));
        let attributes = listing.find("\nSourceFile:").or(listing.find("\nModule:"));
        // Column widths in javap output depend on index widths.
        for line in without_pool_indices(&listing[attributes.unwrap()..]).lines() {
            text.push('\n');
            text.push_str(&line.split_whitespace().collect::<Vec<_>>().join(" "));
        }
    }
    text
}

fn walk(directory: &Path) -> Vec<String> {
    let mut files = vec![];
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            files.extend(walk(&path).into_iter().map(|f| format!("{name}/{f}")));
        } else {
            files.push(name);
        }
    }
    files
}

/// Compiles with javac and ravac in `w` and compares status, diagnostics and output.
fn compare(w: &Workspace, name: &str, arguments: &[&str]) -> (bool, String) {
    let mut results = vec![];
    for tool in ["javac", "ravac"] {
        let out = w.0.join(format!("{name}-{tool}"));
        let mut command = if tool == "javac" {
            jdk("javac")
        } else {
            ravac()
        };
        let compiled = command
            .current_dir(&w.0)
            .args(["-XDrawDiagnostics", "-d"])
            .arg(&out)
            .args(arguments)
            .output()
            .unwrap();
        let mut text = String::from_utf8(compiled.stderr).unwrap();
        text.push_str(&described(&out));
        results.push((compiled.status.success(), text));
    }
    assert_eq!(results[0], results[1], "{name} {arguments:?}");
    results.remove(0)
}

fn accepted(w: &Workspace, name: &str, arguments: &[&str]) {
    let (ok, output) = compare(w, name, arguments);
    assert!(ok, "{name}: {output}");
}

fn rejected(w: &Workspace, name: &str, arguments: &[&str]) -> String {
    let (ok, output) = compare(w, name, arguments);
    assert!(!ok, "{name}: {output}");
    output
}

/// Ravac still reports invisible packages as plain text. Both compilers must reject them.
fn invisible(w: &Workspace, arguments: &[&str], reason: &str) {
    let run = |mut command: Command| {
        command
            .current_dir(&w.0)
            .args(["-d", "invisible"])
            .args(arguments)
            .output()
            .unwrap()
    };
    let reference = run(jdk("javac"));
    let ours = run(ravac());
    assert!(!reference.status.success(), "{arguments:?}");
    assert!(!ours.status.success(), "{arguments:?}");
    let message = String::from_utf8_lossy(&ours.stderr);
    assert!(message.contains(reason), "{arguments:?}: {message}");
    assert!(
        String::from_utf8_lossy(&reference.stderr).contains(reason),
        "{arguments:?}"
    );
}

/// Builds module path `mp` with javac using explicit module `lib.mod` and two automatic modules.
fn module_path(w: &Workspace) {
    let root = &w.0;
    write(
        root,
        "lib/module-info.java",
        "module lib.mod { exports lib.api; exports lib.friend to my.mod; requires transitive java.logging; requires java.xml; }",
    );
    write(
        root,
        "lib/lib/api/Api.java",
        "package lib.api; public class Api { public static int f() { return 1; } }",
    );
    write(
        root,
        "lib/lib/internal/Hidden.java",
        "package lib.internal; public class Hidden {}",
    );
    write(
        root,
        "lib/lib/friend/Friend.java",
        "package lib.friend; public class Friend {}",
    );
    write(
        root,
        "auto/auto/pkg/Auto.java",
        "package auto.pkg; public class Auto {}",
    );
    write(
        root,
        "other/other/pkg/Other.java",
        "package other.pkg; public class Other {}",
    );
    write(
        root,
        "other.mf",
        "Automatic-Module-Name: named.by.manifest\n",
    );
    let javac = |out: &str, sources: &[&str]| {
        success(
            jdk("javac")
                .current_dir(root)
                .args(["-d", out])
                .args(sources),
        );
    };
    javac(
        "lib-out",
        &[
            "lib/module-info.java",
            "lib/lib/api/Api.java",
            "lib/lib/internal/Hidden.java",
            "lib/lib/friend/Friend.java",
        ],
    );
    javac("auto-out", &["auto/auto/pkg/Auto.java"]);
    javac("other-out", &["other/other/pkg/Other.java"]);
    fs::create_dir(root.join("mp")).unwrap();
    let jar = |arguments: &[&str]| {
        success(jdk("jar").current_dir(root).arg("--create").args(arguments));
    };
    jar(&["--file", "mp/lib-mod.jar", "-C", "lib-out", "."]);
    jar(&["--file", "mp/auto-lib-1.2.3.jar", "-C", "auto-out", "."]);
    jar(&[
        "--file",
        "mp/whatever_9.jar",
        "--manifest",
        "other.mf",
        "-C",
        "other-out",
        ".",
    ]);
}

#[test]
fn module_descriptor_matches_javac_and_runs() {
    let w = Workspace::new("module-descriptor");
    module_path(&w);
    write(
        &w.0,
        "src/module-info.java",
        "import java.sql.Driver;
import java.util.spi.*;
/** Documented. */
open module my.mod {
    requires transitive java.sql;
    requires static java.compiler;
    requires static transitive java.xml;
    requires lib.mod;
    exports app;
    exports app.spi to lib.mod, java.sql;
    uses Driver;
    uses ToolProvider;
    uses app.spi.Service;
    uses app.Main.Nested;
    provides app.spi.Service with app.Main, app.Main.Nested;
    provides Runnable with app.Main.Task;
}",
    );
    write(
        &w.0,
        "src/app/spi/Service.java",
        "package app.spi; public interface Service { String name(); }",
    );
    write(
        &w.0,
        "src/app/Main.java",
        "package app;
import app.spi.Service;
import java.util.ServiceLoader;
public class Main implements Service {
    public String name() { return \"main\" + lib.api.Api.f(); }
    public static class Nested {
        public static Service provider() { return () -> \"nested\"; }
    }
    public static class Task implements Runnable {
        public void run() {}
    }
    public static void main(String[] args) {
        for (Service service : ServiceLoader.load(Service.class)) {
            System.out.println(service.name());
        }
        System.out.println(Main.class.getModule().getDescriptor().toNameAndVersion());
        java.util.logging.Logger.getGlobal();
    }
}",
    );
    let sources = [
        "src/module-info.java",
        "src/app/spi/Service.java",
        "src/app/Main.java",
    ];
    let mut arguments = vec!["-p", "mp", "--module-version", "3.4-beta"];
    arguments.extend(sources);
    accepted(&w, "full", &arguments);
    let run = |tool: &str| {
        let path = format!("full-{tool}{}mp", if cfg!(windows) { ";" } else { ":" });
        let output = success(jdk("java").current_dir(&w.0).args([
            "-Xverify:all",
            "-p",
            &path,
            "-m",
            "my.mod/app.Main",
        ]));
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(run("ravac"), "main1\nnested\nmy.mod@3.4-beta\n");
    assert_eq!(run("ravac"), run("javac"));

    // Disable debug information and target an older release.
    let mut arguments = vec!["-p", "mp", "-g:none", "--release", "17"];
    arguments.extend(sources);
    accepted(&w, "release", &arguments);
    // Compile only the module declaration against existing classes in the output directory.
    for tool in ["javac", "ravac"] {
        let out = w.0.join(format!("alone-{tool}"));
        fs::create_dir_all(out.join("app/spi")).unwrap();
        for class in [
            "app/Main.class",
            "app/Main$Nested.class",
            "app/Main$Task.class",
            "app/spi/Service.class",
        ] {
            fs::copy(w.0.join("full-javac").join(class), out.join(class)).unwrap();
        }
    }
    accepted(&w, "alone", &["-p", "mp", "src/module-info.java"]);
}

#[test]
fn module_directive_errors_match_javac() {
    let w = Workspace::new("module-errors");
    write(
        &w.0,
        "a/b/C.java",
        "package a.b; public class C implements Runnable { public void run() {} }",
    );
    write(
        &w.0,
        "a/c/Abs.java",
        "package a.c; public abstract class Abs implements Runnable {}",
    );
    write(
        &w.0,
        "a/d/NoCtor.java",
        "package a.d; public class NoCtor implements Runnable {
    public NoCtor(int x) {}
    public void run() {}
    class Inner implements Runnable { public void run() {} }
}",
    );
    write(
        &w.0,
        "a/d/Hidden.java",
        "package a.d; class Hidden implements Runnable { public void run() {} }",
    );
    write(&w.0, "a/d/E.java", "package a.d; public enum E { A }");
    let classes = [
        "a/b/C.java",
        "a/c/Abs.java",
        "a/d/NoCtor.java",
        "a/d/Hidden.java",
        "a/d/E.java",
    ];
    let check = |name: &str, declaration: &str, options: &[&str]| {
        let file = format!("{name}/module-info.java");
        write(&w.0, &file, declaration);
        let mut arguments = options.to_vec();
        arguments.push(&file);
        arguments.extend(classes);
        rejected(&w, name, &arguments)
    };
    let graph = check(
        "graph",
        "module my.mod {
    requires foo;
    requires java.sql;
    requires java.sql;
    requires transitive static java.logging;
    requires my.mod;
    uses a.b.Nope;
}",
        &[],
    );
    assert!(graph.contains("compiler.err.module.not.found: foo"));
    assert!(graph.contains("compiler.err.duplicate.requires: java.sql"));
    assert!(graph.contains("compiler.err.cyclic.requires: my.mod"));
    let packages = check(
        "packages",
        "open module my.mod {
    opens a.b;
    exports a.b to foo, java.sql, java.sql;
    exports a.c;
    exports a.c;
}",
        &[],
    );
    assert!(packages.contains("compiler.err.no.opens.unless.strong"));
    assert!(packages.contains("compiler.err.conflicting.exports.to.module: java.sql"));
    assert!(packages.contains("compiler.err.conflicting.exports: a.c"));
    let services = check(
        "services",
        "module my.mod {
    requires java.sql;
    exports a.zzz;
    exports a.b to nomod;
    provides Runnable with a.c.Abs, a.d.NoCtor, a.d.NoCtor.Inner, a.d.Hidden, java.lang.Thread, a.b.C, a.b.C;
    provides java.sql.Driver with a.b.C;
    provides Runnable with a.b.C;
    uses a.d.E;
    uses nope.Nope;
    uses a.b.Nope;
    uses Nope;
    uses a.b.C;
    uses a.b.C;
    opens a.b to java.sql;
    opens a.yyy;
}",
        &[],
    );
    for expected in [
        "compiler.warn.module.not.found: nomod",
        "compiler.err.package.empty.or.not.found: a.zzz",
        "compiler.err.service.implementation.is.abstract: a.c.Abs",
        "compiler.err.service.implementation.doesnt.have.a.no.args.constructor: a.d.NoCtor",
        "compiler.err.not.def.public: a.d.Hidden, a.d",
        "compiler.err.duplicate.provides: java.lang.Runnable, a.b.C",
        "compiler.err.service.implementation.must.be.subtype.of.service.interface",
        "compiler.err.repeated.provides.for.service: java.lang.Runnable",
        "compiler.err.service.definition.is.enum: a.d.E",
        "compiler.err.duplicate.uses: a.b.C",
        "compiler.err.service.implementation.not.in.right.module: java.base",
        "compiler.warn.package.empty.or.not.found: a.yyy",
    ] {
        assert!(services.contains(expected), "{expected}\n{services}");
    }
    check(
        "unused-service-wrong-provider",
        "module my.mod { provides a.b.C with a.d.NoCtor, a.d.NoCtor, a.d.Hidden; }",
        &[],
    );
    check("syntax", "module my.mod { requires java.sql }", &[]);
    check(
        "illegal-import",
        "import Unqualified; module my.mod { uses Unqualified; }",
        &[],
    );
    check(
        "non-readable-service",
        "module my.mod { uses java.sql.Driver; }",
        &[],
    );
    check(
        "unexported-service",
        "module my.mod { uses jdk.internal.misc.Unsafe; }",
        &[],
    );
    check(
        "base-static",
        "module my.mod { requires static java.base; }",
        &[],
    );
    check(
        "base-transitive",
        "module my.mod { requires transitive java.base; }",
        &["--release", "21"],
    );
    check(
        "error-limit",
        "module my.mod { requires x; requires y; }",
        &["-Xmaxerrs", "1"],
    );
    check(
        "eof",
        "module my.mod {
",
        &[],
    );
    check("unexpected-token", "module my.mod { ; }", &[]);
    check("extra-package", "package p; module my.mod {}", &[]);
    check("bad-directive", "module my.mod { foobar p; }", &[]);
    check("trailing", "module my.mod { } class X {}", &[]);
    let old = check("old", "module my.mod { }", &["--release", "8"]);
    assert!(old.contains("compiler.misc.feature.modules"));

    write(&w.0, "one/module-info.java", "module my.mod { }");
    write(&w.0, "two/module-info.java", "module my.mod { }");
    let duplicate = rejected(
        &w,
        "duplicate",
        &["one/module-info.java", "two/module-info.java"],
    );
    assert!(duplicate.contains("compiler.err.duplicate.module: my.mod"));
}

#[test]
fn extra_module_declarations_precede_graph_errors_of_the_first_module() {
    let w = Workspace::new("extra-module-declarations");
    write(&w.0, "a/module-info.java", "module app { requires lib; }");
    write(&w.0, "b/module-info.java", "  module lib { requires other; }");
    write(&w.0, "c/module-info.java", "@Deprecated open module lib {}");
    write(&w.0, "d/module-info.java", "module other {}");
    let files = ["a/module-info.java", "b/module-info.java", "c/module-info.java", "d/module-info.java"];
    let text = rejected(&w, "extra", &files);
    assert_eq!(text.matches("compiler.err.too.many.modules").count(), 2);
    assert!(text.contains("compiler.err.duplicate.module: lib"));
    assert!(text.contains("compiler.err.module.not.found: lib"));
    assert!(!text.contains("compiler.err.module.not.found: other"));
    rejected(&w, "limited", &[&["-Xmaxerrs", "2"][..], &files].concat());
    rejected(&w, "reordered", &[files[3], files[1], files[0]]);
}

#[test]
fn deprecated_required_modules_honor_lint_and_werror() {
    let w = Workspace::new("deprecated-modules");
    write(&w.0, "module-info.java", "module app { requires java.xml.ws.annotation; }");
    let (ok, raw) = compare(&w, "legacy", &[
        "--release", "9", "-Xlint:-options", "-Werror", "module-info.java",
    ]);
    assert!(!ok);
    assert!(raw.contains("compiler.warn.has.been.deprecated.for.removal.module"));
    for (name, annotation) in [("old", "@Deprecated"), ("gone", "@Deprecated(forRemoval=true)")] {
        let file = format!("{name}/module-info.java");
        write(&w.0, &file, &format!("{annotation} module {name} {{}}"));
        success(jdk("javac").current_dir(&w.0).args(["-d", &format!("mp/{name}"), &file]));
    }
    let check = |name: &str, annotation: &str, flags: &[&str]| {
        write(&w.0, "module-info.java", &format!(
            "{annotation} module app {{ requires gone; requires old; }}"
        ));
        let mut args = vec!["-p", "mp"];
        args.extend_from_slice(flags);
        args.push("module-info.java");
        compare(&w, name, &args)
    };
    assert!(check("default", "", &[]).0);
    assert!(!check("strict", "", &["-Werror"]).0);
    assert!(check("limited", "", &["-Xlint:deprecation", "-Xmaxwarns", "1"]).0);
    assert!(check("quiet", "", &["-Xlint:-removal", "-Werror"]).0);
    assert!(check("suppressed", r#"@SuppressWarnings("removal")"#, &["-Werror"]).0);
    check("deprecated", "@Deprecated", &["-Xlint:deprecation"]);
}

#[test]
fn deprecated_sibling_modules_share_notes_and_error_counts_with_sources() {
    let w = Workspace::new("deprecated-siblings");
    write(&w.0, "src/old/module-info.java", "@Deprecated module old {}");
    write(&w.0, "src/gone/module-info.java", "@Deprecated(forRemoval=Integer.MAX_VALUE > 0) module gone {}");
    let check = |label: &str, dependency: &str, field: &str| {
        write(&w.0, "src/app/module-info.java", &format!("module app {{ requires {dependency}; }}"));
        write(&w.0, "src/app/p/Test.java", &format!("package p; public class Test {{ {field} }}"));
        compare(&w, label, &["--module-source-path", "src", "-m", "app", "-Werror"])
    };
    let (ok, raw) = check("plural", "old", "Object x = new java.util.Date(1,2,3);");
    assert!(ok && raw.contains("compiler.note.deprecated.plural"));
    let (ok, raw) = check("missing", "gone", "Missing x;");
    assert!(!ok && !raw.contains("compiler.err.warnings.and.werror"));
    assert!(!check("strict", "gone", "int x;").0);
    write(&w.0, "src/app/p/Test.java",
        "package p; public class Test { Object x = new java.util.Date(1,2,3); }");
    let (ok, raw) = compare(&w, "limited", &[
        "--module-source-path", "src", "-m", "app", "-Xlint:all", "-Xmaxwarns", "1",
    ]);
    assert!(ok && raw.contains("compiler.note.deprecated.filename: Test.java"));
}

#[test]
fn module_warnings_follow_lint_options() {
    let w = Workspace::new("module-warnings");
    module_path(&w);
    write(
        &w.0,
        "module-info.java",
        "module my.mod { requires transitive auto.lib; opens zz; exports p to nomod; }",
    );
    write(&w.0, "p/U.java", "package p; public class U {}");
    let sources = ["module-info.java", "p/U.java"];
    let check = |name: &str, options: &[&str]| {
        let mut arguments = vec!["-p", "mp"];
        arguments.extend(options);
        arguments.extend(sources);
        compare(&w, name, &arguments)
    };
    let (ok, output) = check("default", &[]);
    assert!(ok);
    assert!(output.contains("compiler.warn.requires.transitive.automatic"));
    assert!(output.contains("3 warnings"));
    assert!(!check("werror", &["-Werror"]).0);
    assert!(!check("nowarn", &["-nowarn"]).1.contains("compiler.warn"));
    let (_, output) = check("disabled", &["-Xlint:-opens,-module"]);
    assert!(output.contains("1 warning"), "{output}");
    check("all", &["-Xlint:all"]);
    check("none", &["-Xlint:none"]);
    write(
        &w.0,
        "p/U.java",
        "package p; import java.util.function.*;
         public interface U { void f(IntConsumer op); void f(Consumer<Integer> op); }",
    );
    check("combined-werror", &["-Xlint:overloads", "-Werror"]);
    for policy in ["simple", "byfile", "bytodo"] {
        check(
            policy,
            &[
                &format!("-XDcompilePolicy={policy}"),
                "-Xlint:overloads",
                "-Werror",
            ],
        );
    }
}

#[test]
fn module_readability_matches_javac() {
    let w = Workspace::new("module-readability");
    module_path(&w);
    let user = |body: &str| {
        write(
            &w.0,
            "p/U.java",
            &format!("package p; public class U {{ {body} }}"),
        )
    };
    let module = |declaration: &str| write(&w.0, "module-info.java", declaration);
    let sources = ["module-info.java", "p/U.java"];
    let with = |options: &[&'static str]| {
        let mut arguments = options.to_vec();
        arguments.extend(sources);
        arguments
    };

    // Dependencies, transitive dependencies, qualified exports and automatic modules.
    module("module my.mod { requires lib.mod; requires auto.lib; }");
    user(
        "int a = lib.api.Api.f(); java.util.logging.Logger l; lib.friend.Friend f;
        auto.pkg.Auto x; other.pkg.Other o;",
    );
    accepted(&w, "reads", &with(&["-p", "mp"]));
    accepted(&w, "single-jar", &with(&["--module-path=mp"]));

    user("javax.xml.XMLConstants c;");
    invisible(&w, &with(&["-p", "mp"]), "does not read it");
    user("lib.internal.Hidden h;");
    invisible(&w, &with(&["-p", "mp"]), "does not export it");
    module("module other.mod { requires lib.mod; }");
    user("lib.friend.Friend f;");
    invisible(
        &w,
        &with(&["-p", "mp"]),
        "does not export it to module other.mod",
    );
    user("lib.friend.Friend f; lib.internal.Hidden h;");
    accepted(
        &w,
        "add-exports",
        &with(&[
            "-p",
            "mp",
            "--add-exports",
            "lib.mod/lib.friend=other.mod",
            "--add-exports=lib.mod/lib.internal=other.mod",
        ]),
    );

    // Reading another module in the graph requires a requires directive or --add-reads.
    module("module my.mod { requires lib.mod; }");
    user("auto.pkg.Auto a;");
    let added = ["-p", "mp", "--add-modules", "auto.lib"];
    invisible(&w, &with(&added), "does not read it");
    let mut reads = added.to_vec();
    reads.extend(["--add-reads", "my.mod=auto.lib"]);
    accepted(&w, "add-reads", &with(&reads));

    // The classpath forms the unnamed module, which a named module cannot read by default.
    fs::create_dir(w.0.join("cp")).unwrap();
    fs::copy(w.0.join("mp/auto-lib-1.2.3.jar"), w.0.join("cp/plain.jar")).unwrap();
    let on_class_path = with(&["-p", "mp/lib-mod.jar", "-cp", "cp/plain.jar"]);
    let run = |mut command: Command| {
        let output = command
            .current_dir(&w.0)
            .args(["-d", "unnamed"])
            .args(&on_class_path)
            .output()
            .unwrap();
        output.status.success()
    };
    assert!(!run(jdk("javac")));
    assert!(!run(ravac()));
    accepted(
        &w,
        "read-unnamed",
        &with(&[
            "-p",
            "mp/lib-mod.jar",
            "-cp",
            "cp/plain.jar",
            "--add-reads",
            "my.mod=ALL-UNNAMED",
        ]),
    );
}

#[test]
fn unnamed_module_reads_resolved_modules_on_the_module_path() {
    let w = Workspace::new("module-unnamed");
    module_path(&w);
    write(
        &w.0,
        "p/W.java",
        "package p; public class W { other.pkg.Other o; auto.pkg.Auto a; }",
    );
    accepted(
        &w,
        "automatic",
        &["-p", "mp", "--add-modules", "auto.lib", "p/W.java"],
    );
    accepted(
        &w,
        "all",
        &["-p", "mp", "--add-modules=ALL-MODULE-PATH", "p/W.java"],
    );
    write(
        &w.0,
        "p/W.java",
        "package p; public class W { int a = lib.api.Api.f(); java.util.logging.Logger l; }",
    );
    accepted(
        &w,
        "explicit",
        &["-p", "mp", "--add-modules", "lib.mod", "p/W.java"],
    );
    invisible(&w, &["-p", "mp", "p/W.java"], "lib.api");
}

/// Automatic modules take their name from the manifest as `java.util.jar.Manifest` reads it, or
/// from the file name. javac reports a JAR without a usable name and stops after module resolution.
#[test]
fn automatic_module_names_come_from_the_manifest_or_the_file_name() {
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};
    let w = Workspace::new("module-automatic-names");
    let source = "package auto.pkg; public class Auto {}";
    write(&w.0, "auto/auto/pkg/Auto.java", source);
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["-d", "auto-out", "auto/auto/pkg/Auto.java"]),
    );
    let class = fs::read(w.0.join("auto-out/auto/pkg/Auto.class")).unwrap();
    let jar = |path: &str, manifest: Option<&str>| {
        let file = w.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut zip = ZipWriter::new(fs::File::create(file).unwrap());
        if let Some(manifest) = manifest {
            zip.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(manifest.as_bytes()).unwrap();
        }
        zip.start_file("auto/pkg/Auto.class", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&class).unwrap();
        zip.finish().unwrap();
    };
    write(
        &w.0,
        "app/p/Use.java",
        "package p; class Use { auto.pkg.Auto a; }",
    );
    // As `jar` writes it: lines of at most 72 bytes, continued after a space.
    let long = "org.example.a.module.name.that.the.jar.tool.wraps.over.three.lines.of.the.manifest.because.every.line.holds.at.most.seventy.two.bytes";
    let wrapped = format!(
        "Manifest-Version: 1.0\r\nAutomatic-Module-Name: {}\r\n {}\r\n {}\r\n\r\n",
        &long[..49],
        &long[49..120],
        &long[120..]
    );
    let named = "Automatic-Module-Name: man.auto\n";
    let section = format!("Manifest-Version: 1.0\n\nName: auto/pkg/Auto.class\n{named}");
    let blank_first = format!("\n{named}");
    let bad_section = format!("{named}\nName: a\nb\n");
    let long_line = format!("X: {}\n{named}", "y".repeat(510));
    let cases: &[(&str, Option<&str>, &str, bool)] = &[
        ("lib.jar", Some("automatic-module-name: man.auto\r\n"), "man.auto", true),
        ("lib.jar", Some("AUTOMATIC-MODULE-NAME: man.\r\n auto\r\n\r\n"), "man.auto", true),
        ("lib.jar", Some("Automatic-Module-Name: m\n an\n .auto\n"), "man.auto", true),
        ("lib.jar", Some("Automatic-Module-Name: \r man.\r auto\r\r"), "man.auto", true),
        ("lib.jar", Some(&wrapped), long, true),
        ("lib.jar", Some("Automatic-Module-Name: open.module._a.$b\n"), "open.module._a.$b", true),
        // Only the main section names the module, and an unterminated line is not read.
        ("lib.jar", Some(&section), "lib", true),
        ("lib.jar", Some("Automatic-Module-Name: man.auto"), "lib", true),
        ("lib.jar", Some("Automatic-Module-Name: man.\n auto"), "lib", true),
        // The value is not trimmed and must be a module name.
        ("lib.jar", Some("Automatic-Module-Name: man.auto \n"), "man.auto", false),
        ("lib.jar", Some("Automatic-Module-Name: man.\n  auto\n"), "man.auto", false),
        ("lib.jar", Some("Automatic-Module-Name: man-auto\n"), "lib", false),
        ("lib.jar", Some("Automatic-Module-Name: man.int\n"), "lib", false),
        ("lib.jar", Some("Automatic-Module-Name: \n"), "lib", false),
        // A manifest that `Manifest` rejects makes the JAR unreadable.
        ("lib.jar", Some("Automatic-Module-Name:man.auto\n"), "man.auto", false),
        ("lib.jar", Some(&blank_first), "man.auto", false),
        ("lib.jar", Some(&bad_section), "man.auto", false),
        ("lib.jar", Some(&long_line), "man.auto", false),
        // The file name without its version, with other characters than letters and digits as dots.
        ("foo-bar-1.2.3.jar", None, "foo.bar", true),
        ("foo_bar-1.0-SNAPSHOT.jar", Some("Manifest-Version: 1.0\n"), "foo.bar", true),
        ("foo..bar.jar", None, "foo.bar", true),
        ("foo-1.2.3-jre.jar", None, "foo", true),
        ("foo-2-3.jar", None, "foo", false),
        ("bl\u{e5}-b\u{e6}r+x_y.jar", None, "bl.b.r.x.y", true),
        ("-1.jar", None, "java.base", false),
        ("_.jar", None, "java.base", false),
    ];
    for (index, (file, manifest, requires, accepts)) in cases.iter().enumerate() {
        let path = format!("mp{index}/{file}");
        jar(&path, *manifest);
        let declaration = format!("module app {{ requires {requires}; }}");
        write(&w.0, "app/module-info.java", &declaration);
        let arguments = ["-p", &path, "app/module-info.java", "app/p/Use.java"];
        let (ok, output) = compare(&w, &format!("case{index}"), &arguments);
        assert_eq!(ok, *accepts, "{file} {manifest:?}: {output}");
    }
    // The errors do not depend on the modules that the compilation requires.
    jar("several/good.jar", Some(named));
    jar("several/bad.jar", Some("Automatic-Module-Name: 1\n"));
    let output = rejected(&w, "unnamed", &["-p", "several", "app/p/Use.java"]);
    assert!(output.contains("compiler.err.locn.cant.get.module.name.for.jar: several/bad.jar"));
    // Other files are not allowed on the module path itself.
    jar("several/upper.JAR", None);
    let output = rejected(&w, "file", &["-p", "several/upper.JAR", "app/p/Use.java"]);
    assert!(output.contains("compiler.err.illegal.argument.for.option: --module-path"));
    let arguments = ["-p", "several/upper.JAR", "--release", "8", "app/p/Use.java"];
    let output = rejected(&w, "file-release", &arguments);
    assert!(output.starts_with("- compiler.err.illegal.argument.for.option: --module-path"));
    // The other errors of the modules follow, after any syntax error.
    let arguments = ["-p", "several", "--add-modules", "nope", "app/p/Use.java"];
    let output = rejected(&w, "missing-root", &arguments);
    assert!(output.ends_with("- compiler.err.module.not.found: nope\n2 errors\n"), "{output}");
    write(&w.0, "Broken.java", "class Broken { int x = ; Missing y; }");
    let output = rejected(&w, "syntax", &["-p", "several", "Broken.java"]);
    assert!(output.starts_with("Broken.java:1:24: compiler.err.illegal.start.of.expr"), "{output}");
    assert!(output.ends_with("several/bad.jar\n2 errors\n"), "{output}");
}

#[test]
fn module_or_class_path_provides_a_package_as_in_javac() {
    let w = Workspace::new("module-split-packages");
    for (file, text) in [
        ("sun/awt/AppContext.java", "package sun.awt; public class AppContext { public static int mine; }"),
        ("sun/awt/Stub.java", "package sun.awt; public class Stub {}"),
        ("javax/xml/parsers/Foo.java", "package javax.xml.parsers; public class Foo {}"),
        (
            "javax/xml/parsers/DocumentBuilder.java",
            "package javax.xml.parsers; public class DocumentBuilder { public static int mine; }",
        ),
    ] {
        write(&w.0, &format!("stubs/{file}"), text);
    }
    success(jdk("javac").current_dir(&w.0).args([
        "--release",
        "8",
        "-d",
        "lib",
        "stubs/sun/awt/AppContext.java",
        "stubs/sun/awt/Stub.java",
        "stubs/javax/xml/parsers/Foo.java",
        "stubs/javax/xml/parsers/DocumentBuilder.java",
    ]));
    success(jdk("jar").current_dir(&w.0).args(["cf", "lib.jar", "-C", "lib", "."]));

    // The class path provides a package that no module exports, and hides the module's classes.
    write(
        &w.0,
        "Concealed.java",
        "import sun.awt.Stub; import sun.awt.*;
        class Concealed { Object o = sun.awt.AppContext.class; Stub s; AppContext a;
            int m() { return sun.awt.AppContext.mine; } }",
    );
    write(
        &w.0,
        "Hidden.java",
        "import sun.awt.SunToolkit;
        class Hidden { Object o = sun.awt.SunToolkit.class; sun.awt.AWTAccessor a; }",
    );
    // A module that exports the package provides it alone.
    write(
        &w.0,
        "Exported.java",
        "import javax.xml.parsers.Foo; import javax.xml.parsers.*;
        class Exported { Foo f; javax.xml.parsers.Foo g; DocumentBuilder b;
            Object o = javax.xml.parsers.Foo.class; }",
    );
    write(
        &w.0,
        "Shadowed.java",
        "class Shadowed { int m() { return javax.xml.parsers.DocumentBuilder.mine; } }",
    );
    for cp in ["lib.jar", "lib"] {
        accepted(&w, "concealed", &["-cp", cp, "Concealed.java"]);
        rejected(&w, "hidden", &["-cp", cp, "Hidden.java"]);
        let exported = rejected(&w, "exported", &["-cp", cp, "Exported.java"]);
        assert!(exported.contains("Foo, , , (compiler.misc.location: kindname.package"));
        rejected(&w, "shadowed", &["-cp", cp, "Shadowed.java"]);
        for release in ["11", "17"] {
            let release = ["--release", release, "-cp", cp];
            accepted(&w, "concealed", &[&release[..], &["Concealed.java"]].concat());
            rejected(&w, "exported", &[&release[..], &["Exported.java"]].concat());
            rejected(&w, "shadowed", &[&release[..], &["Shadowed.java"]].concat());
        }
        let exports = "java.desktop/sun.awt=ALL-UNNAMED";
        let added = ["--add-exports", exports, "-cp", cp];
        rejected(&w, "added", &[&added[..], &["Concealed.java"]].concat());
        accepted(&w, "added", &[&added[..], &["Hidden.java"]].concat());
    }
    // Before modules, the platform and the class path share each package.
    let legacy = ["-source", "8", "-target", "8", "-Xlint:-options", "-cp", "lib"];
    accepted(&w, "legacy", &[&legacy[..], &["Exported.java"]].concat());
    rejected(&w, "legacy", &[&legacy[..], &["Shadowed.java"]].concat());

    // Without the class path, each use of a class in the hidden package is an error.
    let invisible = rejected(&w, "invisible", &["Hidden.java"]);
    assert_eq!(invisible.matches("compiler.err.package.not.visible").count(), 3);
    write(
        &w.0,
        "Body.java",
        "class Body { int m() { return sun.awt.AppContext.mine; }
            Object n() { return sun.awt.AppContext.getAppContext(); } }",
    );
    rejected(&w, "body", &["Body.java"]);
    write(
        &w.0,
        "Uses.java",
        "import static sun.awt.AppContext.getAppContext;
        import static sun.awt.AppContext.*;
        import sun.awt.Missing;
        class Uses extends sun.awt.AppContext implements sun.awt.Missing {
            java.util.List<sun.awt.AppContext> list;
            Object m(Object o) {
                if (o instanceof sun.awt.AppContext) return (sun.awt.AppContext) o;
                Object p = sun.awt.AppContext.getAppContext();
                Runnable r = sun.awt.AppContext::getAppContext;
                return new sun.awt.AppContext[] { new sun.awt.AppContext() };
            }
        }",
    );
    rejected(&w, "uses", &["Uses.java"]);
    rejected(&w, "uses", &["-cp", "lib", "Uses.java"]);
    write(
        &w.0,
        "Nested.java",
        "class Nested { sun.awt.SunHints.Key a; sun.awt.SunHints.Nope b;
            Object o = sun.awt.SunHints.Value.class; }",
    );
    rejected(&w, "nested", &["Nested.java"]);

    // Targets 9 and 10 leave the `java.*` modules outside `java.se` to the class path.
    for (file, text) in [
        ("ee/javax/annotation/Nonnull.java", "package javax.annotation; public @interface Nonnull {}"),
        ("info/jdk/internal/misc/package-info.java", "package jdk.internal.misc;"),
    ] {
        write(&w.0, &format!("stubs/{file}"), text);
        let out = file.split('/').next().unwrap();
        let file = format!("stubs/{file}");
        let stub = ["--release", "8", "-Xpkginfo:always", "-d", out, &file];
        success(jdk("javac").current_dir(&w.0).args(stub));
    }
    write(
        &w.0,
        "Legacy.java",
        "import javax.annotation.Nonnull; class Legacy { @Nonnull String a = \"\"; }",
    );
    for release in ["9", "10", "11"] {
        accepted(&w, "legacy", &["--release", release, "-cp", "ee", "Legacy.java"]);
    }
    // A package-info alone makes the package the class path's, but gives `import p.*` no classes.
    success(jdk("jar").current_dir(&w.0).args(["cf", "info.jar", "-C", "info", "."]));
    write(&w.0, "Info.java", "import jdk.internal.misc.*; class Info { Unsafe a; }");
    write(&w.0, "Named.java", "class Named { jdk.internal.misc.Unsafe a; }");
    for cp in ["info", "info.jar"] {
        let info = rejected(&w, "info", &["-cp", cp, "Info.java"]);
        assert!(info.contains("compiler.err.package.not.visible"));
        let named = rejected(&w, "named", &["-cp", cp, "Named.java"]);
        assert!(named.contains("compiler.err.cant.resolve.location"));
    }
}

#[test]
fn runtime_module_options_are_imported_at_the_inherit_option() {
    let w = Workspace::new("module-inherit");
    module_path(&w);
    write(
        &w.0,
        "T.java",
        "class T { lib.api.Api lib; com.sun.tools.javac.main.Main tool; }",
    );
    let options = [
        "-J-p",
        "-Jmp",
        "-J--add-modules=ALL-DEFAULT,lib.mod",
        "-J--add-exports=jdk.compiler/com.sun.tools.javac.main=ALL-UNNAMED",
    ];
    let mut inherited = vec!["--module-path", "empty", "--inherit-runtime-environment"];
    inherited.extend(options);
    inherited.push("T.java");
    accepted(&w, "inherit", &inherited);
    let mut direct = options.to_vec();
    direct.push("T.java");
    assert!(
        !ravac()
            .current_dir(&w.0)
            .args(direct)
            .output()
            .unwrap()
            .status
            .success()
    );
    write(&w.0, "T.java", "class T {}");
    accepted(
        &w,
        "default",
        &[
            "-J--add-modules=ALL-DEFAULT",
            "--inherit-runtime-environment",
            "T.java",
        ],
    );
    accepted(
        &w,
        "launcher-order",
        &[
            "-d",
            "-J--add-modules=ALL-DEFAULT",
            "out",
            "--inherit-runtime-environment",
            "T.java",
        ],
    );
    for bad in ["--add-modules=", "--add-modules=,,", "-J--add-modules="] {
        rejected(
            &w,
            "empty-root",
            &[bad, "--inherit-runtime-environment", "T.java"],
        );
    }
    let diagnostic = rejected(
        &w,
        "direct-default",
        &["--add-modules=ALL-DEFAULT", "T.java"],
    );
    assert!(diagnostic.contains("compiler.err.bad.name.for.option"));
}

#[test]
fn module_descriptors_are_found_as_javac_finds_them() {
    let w = Workspace::new("module-locations");
    module_path(&w);
    write(&w.0, "src/module-info.java", "module my.mod { exports q; }");
    write(&w.0, "src/q/Q.java", "package q; public class Q {}");
    write(&w.0, "src/p/P.java", "package p; public class P { q.Q q; }");
    write(
        &w.0,
        "src/p/R.java",
        "package p; public class R { java.sql.Connection c; }",
    );
    // Compile the module declaration from the explicit source path as well.
    accepted(&w, "implicit", &["--source-path", "src", "src/p/P.java"]);
    assert!(w.0.join("implicit-ravac/module-info.class").is_file());
    invisible(
        &w,
        &["--source-path", "src", "src/p/R.java"],
        "does not read it",
    );
    // Later compilations use the module descriptor already compiled into the output directory.
    let compiled = w.0.join("implicit-javac/module-info.class");
    fs::create_dir(w.0.join("invisible")).unwrap();
    fs::copy(&compiled, w.0.join("invisible/module-info.class")).unwrap();
    invisible(&w, &["src/p/R.java"], "does not read it");
    // Without a source path, only sources on the command line are visible.
    rejected(
        &w,
        "no-source-path",
        &["src/module-info.java", "src/p/P.java"],
    );

    for tool in ["javac", "ravac"] {
        let out = w.0.join(format!("old-{tool}"));
        fs::create_dir_all(&out).unwrap();
        fs::copy(&compiled, out.join("module-info.class")).unwrap();
    }
    accepted(
        &w,
        "old",
        &["--release", "8", "--source-path", "src", "src/p/R.java"],
    );
    write(&w.0, "ordinary/module-info.java", "class Ordinary {}");
    accepted(&w, "ordinary", &["ordinary/module-info.java"]);
    accepted(
        &w,
        "twice",
        &[
            "src/module-info.java",
            "src/module-info.java",
            "src/q/Q.java",
        ],
    );

    write(
        &w.0,
        "service/module-info.java",
        "module my.mod { provides p.Outer.Service with p.Provider.Impl; }",
    );
    write(
        &w.0,
        "service/p/Outer.java",
        "package p; public class Outer { public interface Service {} }",
    );
    write(
        &w.0,
        "service/p/Provider.java",
        "package p; public class Provider { public static class Impl implements Outer.Service {} }",
    );
    accepted(
        &w,
        "nested-service",
        &["--source-path", "service", "service/module-info.java"],
    );

    // A multi-release JAR's module descriptor is under META-INF/versions.
    let root = &w.0;
    success(jdk("javac").current_dir(root).args([
        "--release",
        "9",
        "-d",
        "v9",
        "lib/module-info.java",
        "lib/lib/api/Api.java",
        "lib/lib/internal/Hidden.java",
        "lib/lib/friend/Friend.java",
    ]));
    fs::create_dir_all(root.join("base")).unwrap();
    fs::rename(root.join("v9/lib"), root.join("base/lib")).unwrap();
    fs::create_dir(root.join("mr")).unwrap();
    success(jdk("jar").current_dir(root).args([
        "--create",
        "--file",
        "mr/lib.jar",
        "-C",
        "base",
        ".",
        "--release",
        "9",
        "-C",
        "v9",
        ".",
    ]));
    write(
        root,
        "use/module-info.java",
        "module my.mod { requires lib.mod; }",
    );
    write(
        root,
        "use/p/U.java",
        "package p; public class U { int a = lib.api.Api.f(); }",
    );
    let sources = ["use/module-info.java", "use/p/U.java"];
    let with = |options: &[&'static str]| {
        let mut arguments = options.to_vec();
        arguments.extend(sources);
        arguments
    };
    accepted(&w, "multi-release", &with(&["-p", "mr"]));
    accepted(&w, "older", &with(&["--release", "11", "-p", "mr"]));

    // An exploded module in a directory of modules must be in a directory named after the module.
    let copy = |target: &str| {
        for file in walk(&root.join("lib-out")) {
            let to = root.join(target).join(&file);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(root.join("lib-out").join(&file), to).unwrap();
        }
    };
    copy("exploded/lib.mod");
    copy("misnamed/libmod");
    accepted(&w, "exploded", &with(&["-p", "exploded"]));
    accepted(&w, "exploded-module", &with(&["-p", "misnamed/libmod"]));
    let missing = rejected(&w, "misnamed", &with(&["-p", "misnamed"]));
    assert!(missing.contains("compiler.err.module.not.found: lib.mod"));
}

#[test]
fn annotated_modules_match_javac() {
    let w = Workspace::new("module-annotations");
    write(
        &w.0,
        "ordinary/module-info.java",
        "@Deprecated class Legacy {} @interface Marker {}",
    );
    accepted(&w, "ordinary", &["ordinary/module-info.java"]);
    write(
        &w.0,
        "p/R.java",
        r#"package p;
import java.lang.annotation.*;
@Target(ElementType.MODULE) @Retention(RetentionPolicy.RUNTIME)
public @interface R { Class<?> type(); int[] value(); }"#,
    );
    write(&w.0, "p/C.java", "package p; public @interface C {}");
    write(
        &w.0,
        "p/S.java",
        "package p; import java.lang.annotation.*; @Retention(RetentionPolicy.SOURCE) public @interface S {}",
    );
    write(
        &w.0,
        "p/Main.java",
        r#"package p;
public class Main {
    public static void main(String[] args) {
        R r = Main.class.getModule().getAnnotation(R.class);
        if (r.type() != java.util.Map.Entry.class || !java.util.Arrays.equals(r.value(), new int[]{2,3})) throw new AssertionError();
    }
}"#,
    );
    write(
        &w.0,
        "p/Constants.java",
        "package p; public interface Constants { int BASE=4+5; String CATEGORY=\"mod\"+\"ule\"; }",
    );
    let descriptor = "import p.R; import p.*; import static p.Constants.BASE;
@R(type=java.util.Map.Entry.class, value={BASE - 7, 3}) @C @S open module annotated {}";
    write(&w.0, "module-info.java", descriptor);
    let sources = [
        "module-info.java",
        "p/R.java",
        "p/C.java",
        "p/S.java",
        "p/Main.java",
        "p/Constants.java",
    ];
    accepted(&w, "all", &sources);
    for tool in ["javac", "ravac"] {
        success(
            jdk("java")
                .arg("-Xverify:all")
                .arg("-p")
                .arg(w.0.join(format!("all-{tool}")))
                .args(["-m", "annotated/p.Main"]),
        );
        let out = w.0.join(format!("binary-{tool}"));
        fs::create_dir_all(out.join("p")).unwrap();
        for name in ["R", "C", "S", "Constants"] {
            let dest = format!("p/{name}.class");
            fs::copy(w.0.join("all-javac").join(&dest), out.join(dest)).unwrap();
        }
    }
    accepted(&w, "binary", &["module-info.java"]);
    write(
        &w.0,
        "invalid/module-info.java",
        "import static p.Constants.CATEGORY; @SuppressWarnings({CATEGORY, \"opens\"}) module m { exports p to absent; opens absent; }",
    );
    accepted(
        &w,
        "warnings",
        &["-Werror", "invalid/module-info.java", "p/Constants.java"],
    );
    write(&w.0, "invalid/module-info.java", "@Absent module m {}");
    rejected(&w, "unresolved", &["invalid/module-info.java"]);
    write(
        &w.0,
        "invalid/module-info.java",
        "import static p.Constants.NX; module m {}",
    );
    rejected(
        &w,
        "bad-static",
        &["invalid/module-info.java", "p/Constants.java"],
    );
    write(
        &w.0,
        "invalid/module-info.java",
        "@java.lang.Override module m {}",
    );
    rejected(&w, "bad-target", &["invalid/module-info.java"]);
    write(
        &w.0,
        "invalid/module-info.java",
        "@p.R(type=String.class) module m {}",
    );
    rejected(
        &w,
        "missing-value",
        &["invalid/module-info.java", "p/R.java"],
    );
}

#[test]
fn module_source_layout() {
    let w = Workspace::new("module-source-layout");
    write(&w.0, "Empty.java", "/* comment */");
    write(&w.0, "Outside.java", "\npackage stray; class Outside {}");
    write(
        &w.0,
        "src/alpha/java/module-info.java",
        "module alpha { exports api; }",
    );
    write(
        &w.0,
        "src/alpha/java/api/Letter.java",
        "package api; public class Letter { public static int value() { return 42; } }",
    );
    write(&w.0, "src/alpha/java/Unnamed.java", "class Unnamed {}");
    write(
        &w.0,
        "src/beta/java/module-info.java",
        "module beta { requires alpha; }",
    );
    write(
        &w.0,
        "src/beta/java/app/Main.java",
        "package app; public class Main { public static void main(String[] args) { System.out.println(api.Letter.value()); } }",
    );
    let layout = "--module-source-path=src/*/java";
    accepted(&w, "empty", &[layout, "Empty.java"]);
    rejected(&w, "outside", &[layout, "Outside.java"]);
    rejected(&w, "unnamed", &[layout, "src/alpha/java/Unnamed.java"]);
    accepted(
        &w,
        "incremental",
        &[layout, "Empty.java", "src/alpha/java/api/Letter.java"],
    );
    accepted(
        &w,
        "no-implicit",
        &[layout, "-implicit:none", "src/alpha/java/api/Letter.java"],
    );
    let lib = w.0.join("binary-library");
    fs::create_dir(&lib).unwrap();
    fs::rename(w.0.join("incremental-ravac/alpha"), lib.join("alpha")).unwrap();
    let lib = lib.to_str().unwrap();
    for tool in ["javac", "ravac"] {
        let out = w.0.join(format!("unrelated-output-{tool}"));
        fs::create_dir_all(&out).unwrap();
        success(jdk("jar").current_dir(&out).args([
            "--create",
            "--file",
            "alpha.jar",
            "-C",
            lib,
            "alpha",
        ]));
    }
    rejected(
        &w,
        "empty-werror",
        &[
            layout,
            "-Xlint:path",
            "-cp",
            "missing",
            "-Werror",
            "Empty.java",
        ],
    );
    rejected(
        &w,
        "unrelated-output",
        &[
            "--module-source-path",
            "beta=src/beta/java",
            "src/beta/java/module-info.java",
        ],
    );
    accepted(
        &w,
        "client",
        &[
            "--module-source-path",
            "beta=src/beta/java",
            "--module-path",
            lib,
            "src/beta/java/app/Main.java",
        ],
    );
    for tool in ["javac", "ravac"] {
        let out = std::env::join_paths([
            w.0.join(format!("client-{tool}")),
            Path::new(lib).to_owned(),
        ])
        .unwrap();
        let run = success(
            jdk("java")
                .arg("--module-path")
                .arg(out)
                .args(["-m", "beta/app.Main"]),
        );
        assert_eq!(run.stdout, b"42\n");
    }
    accepted(
        &w,
        "explicit",
        &[
            "--module-source-path",
            "alpha=src/alpha/java",
            "src/alpha/java/module-info.java",
            "src/alpha/java/api/Letter.java",
        ],
    );
    write(
        &w.0,
        "src/alpha/java/module-info.java",
        "\n// comment\nmodule other.name {}",
    );
    rejected(&w, "mismatch", &[layout, "src/alpha/java/module-info.java"]);
    rejected(
        &w,
        "implicit-mismatch",
        &[layout, "src/alpha/java/api/Letter.java"],
    );
    write(&w.0, "src/alpha/java/module-info.java", "// empty\n");
    rejected(
        &w,
        "empty-descriptor",
        &[layout, "src/alpha/java/module-info.java"],
    );
    rejected(
        &w,
        "implicit-empty-descriptor",
        &[layout, "src/alpha/java/api/Letter.java"],
    );
    let invalid = ravac()
        .current_dir(&w.0)
        .args([
            "-XDrawDiagnostics",
            "-d",
            "out",
            "--module-source-path",
            "absent=missing",
            "Empty.java",
        ])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("cannot set path for module absent"));
}

#[test]
fn exported_package_shadows_a_type_in_a_concealed_package() {
    let w = Workspace::new("package-type-exports");
    write(&w.0, "libs/hidden/module-info.java", "module hidden {}");
    write(&w.0, "libs/hidden/p/q.java", "package p; public class q {}");
    write(
        &w.0,
        "libs/visible/module-info.java",
        "module visible { exports p.q; }",
    );
    write(
        &w.0,
        "libs/visible/p/q/B.java",
        "package p.q; public class B {}",
    );
    success(jdk("javac").current_dir(&w.0).args([
        "--module-source-path",
        "libs",
        "-d",
        "mods",
        "-m",
        "hidden,visible",
    ]));
    write(
        &w.0,
        "src/module-info.java",
        "module client { requires hidden; requires visible; }",
    );
    write(
        &w.0,
        "src/test/T.java",
        "package test; import p.q.B; class T { B first; p.q.B second; }",
    );
    accepted(
        &w,
        "client",
        &["-p", "mods", "src/module-info.java", "src/test/T.java"],
    );
}

#[test]
fn malformed_output_descriptor_reports_the_first_classfile_error() {
    let w = Workspace::new("bad-output-module");
    write(&w.0, "src/module-info.java", "module sample {}");
    write(&w.0, "p/X.java", "package p; class X {}");
    success(jdk("javac").current_dir(&w.0).args([
        "--release",
        "9",
        "-g:none",
        "-d",
        "out",
        "src/module-info.java",
    ]));
    let path = w.0.join("out/module-info.class");
    let descriptor = fs::read(&path).unwrap();
    let header = descriptor
        .windows(14)
        .position(|s| s[..2] == [0x80, 0] && s[4..] == [0, 0, 0, 0, 0, 0, 0, 0, 0, 1])
        .unwrap();
    let module_name = header + 20;
    for (field, value, key) in [
        (header + 4, 1u16, "module.name.mismatch"),
        (module_name, 0, "bad.const.pool.index"),
        (header + 14, 0, "bad.const.pool.index"),
        (6, 52, "anachronistic.module.info"),
    ] {
        let mut bytes = descriptor.clone();
        bytes[header + 4..header + 6].copy_from_slice(&1u16.to_be_bytes());
        bytes[field..field + 2].copy_from_slice(&value.to_be_bytes());
        fs::write(&path, bytes).unwrap();
        for options in [&["-XDrawDiagnostics"][..], &[]] {
            let run = |mut cmd: Command| {
                cmd.current_dir(&w.0)
                    .args(options)
                    .args(["-d", "out", "p/X.java"])
                    .output()
                    .unwrap()
            };
            let expected = run(jdk("javac"));
            let actual = run(ravac());
            assert_eq!(actual.status.code(), Some(1));
            assert_eq!(actual.status.code(), expected.status.code());
            assert_eq!(
                String::from_utf8_lossy(&actual.stderr),
                String::from_utf8_lossy(&expected.stderr)
            );
            if !options.is_empty() {
                assert!(String::from_utf8_lossy(&actual.stderr).contains(key));
            }
            assert!(!w.0.join("out/p/X.class").exists());
        }
    }
}

// Logback tests patch the classic module, whose interfaces extend interfaces in core.
#[test]
fn patched_module_resolves_inherited_interfaces_from_required_module() {
    let workspace = Workspace::new("patch-required-interface");
    let root = &workspace.0;
    write(root, "core/module-info.java", "module core { exports p to client; }");
    write(root, "core/p/A.java", "package p; public interface A {}");
    write(root, "core/hidden/I.java", "package hidden; public interface I {}");
    write(
        root,
        "client/module-info.java",
        "module client { requires core; }",
    );
    write(
        root,
        "client/q/B.java",
        "package q; public interface B extends p.A {}",
    );
    write(root, "patch/q/C.java", "package q; class C implements B { p.A a; }");
    success(jdk("javac").current_dir(root).args([
        "--module-source-path",
        ".",
        "-d",
        "mods",
        "-m",
        "core,client",
    ]));
    write(root, "cp/dep/Helper.java", "package dep; public class Helper {}");
    write(root, "patch/q/D.java", "package q; class D { dep.Helper h; }");
    write(root, "patch/q/F.java", "package q; class F { hidden.I i; }");
    fs::create_dir(root.join("other")).unwrap();
    write(root, "overlay/q/B.java", "package q; public interface B { int N = 1; }");
    success(jdk("javac").current_dir(root).args(["-d", "overlay", "overlay/q/B.java"]));
    write(root, "patch/q/E.java", "package q; class E { int n = B.N; }");
    let mut replacement = std::ffi::OsString::from("client=");
    replacement.push(std::env::join_paths(["overlay", "patch"]).unwrap());
    let modules = std::env::join_paths(["mods/client", "mods/core"]).unwrap();
    let mut patch = std::ffi::OsString::from("client=");
    patch.push(std::env::join_paths(["mods/client", "patch"]).unwrap());
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(compiler
            .current_dir(root)
            .arg("--module-path")
            .arg(&modules)
            .arg("--patch-module")
            .arg(&replacement)
            .args(["-d", out, "patch/q/E.java"]));
    }
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        compiler
            .current_dir(root)
            .arg("--module-path")
            .arg(&modules)
            .arg("--patch-module")
            .arg(&patch)
            .args(["-cp", "cp", "-d", out]);
        success(compiler.arg("patch/q/C.java"));
        compiler.arg("patch/q/D.java");
        assert!(!compiler.output().unwrap().status.success());
        success(compiler.args(["--add-reads", "client=ALL-UNNAMED"]));
        compiler.args(["--patch-module", "core=other", "patch/q/F.java"]);
        assert!(!compiler.output().unwrap().status.success());
    }
}

// AssertJ compiles its Java 9 descriptor against already compiled Java 8 classes.
#[test]
fn descriptor_sees_packages_and_services_in_its_binary_patch() {
    let w = Workspace::new("patch-descriptor");
    let root = &w.0;
    write(root, "p/Task.java", "package p; public interface Task {}");
    write(root, "q/Impl.java", "package q; public class Impl implements p.Task {}");
    write(root, "module-info.java",
          "module client { exports p; opens q; provides p.Task with q.Impl; }");
    success(jdk("javac").current_dir(root).args([
        "--release", "8", "-d", "classes", "p/Task.java", "q/Impl.java",
    ]));
    success(jdk("jar").current_dir(root).args(["cf", "patch.jar", "-C", "classes", "."]));
    for (name, patch) in [("directory", "client=classes"), ("archive", "client=patch.jar")] {
        accepted(&w, name, &["--release", "9", "--patch-module", patch, "module-info.java"]);
    }
    write(root, "module-info.java", "module client { exports p; }");
    rejected(&w, "foreign-patch", &["--patch-module", "java.base=classes", "module-info.java"]);
}

#[test]
fn openjdk_interim_module_owns_its_source_packages() {
    let w = Workspace::new("jdk-interim-packages");
    write(&w.0, "module-info.java", "module java.compiler.interim { uses javax.lang.model.element.Element; }");
    write(&w.0, "Element.java", "package javax.lang.model.element; public interface Element {}");
    write(&w.0, "Processor.java", "package javax.annotation.processing; import javax.lang.model.element.*; public interface Processor { Element get(); }");
    accepted(&w, "interim", &["module-info.java", "Processor.java", "Element.java"]);
}

#[test]
fn openjdk_unresolved_export_targets_follow_options_lint() {
    let w = Workspace::new("jdk-export-lint");
    write(&w.0, "Test.java", "class Test {}");
    let export = "java.base/jdk.internal.misc=missing.module";
    accepted(&w, "suppressed", &["-Xlint:all", "-Werror", "--add-exports", export, "-Xlint:-options", "Test.java"]);
    rejected(&w, "enabled", &["-Xlint:options", "-Werror", "--add-exports", export, "Test.java"]);
}

#[test]
fn hidden_source_has_its_own_members_without_replacing_system_class() {
    let w = Workspace::new("hidden-system-class");
    write(&w.0, "Object.java", r#"package java.lang;
public class Object {
    public Class<?> getClass() { return null; }
    void f() {
        Exception a = getClass();
        Exception b = this.getClass();
        super.hashCode();
    }
}"#);
    let errors = rejected(&w, "root", &["Object.java"]);
    assert_eq!(errors.matches("compiler.err.prob.found.req").count(), 2);
    assert!(errors.contains("compiler.err.cant.resolve.location: kindname.variable, super"));

    write(&w.0, "dup/Object.java", "package java.lang; public class Object {}");
    let errors = rejected(&w, "duplicate", &["Object.java", "dup/Object.java"]);
    assert!(errors.contains("compiler.err.duplicate.class: java.lang.Object"));

    write(&w.0, "String.java", "package java.lang; public class String { public int x; int y = this.x; }");
    write(&w.0, "User.java", "class User { int n = \"abc\".length(); int m = \"abc\".x; }");
    let errors = rejected(&w, "member", &["String.java", "User.java"]);
    assert!(errors.contains("compiler.err.cant.resolve.location: kindname.variable, x"));
}

#[test]
fn hidden_class_constructor_and_enum_constants_use_their_own_declaration() {
    let w = Workspace::new("hidden-enum-ctor");
    write(&w.0, "Object.java", r#"package java.lang;
public class Object {
    public Object() { super(); }
}"#);
    let errors = rejected(&w, "super", &["Object.java"]);
    assert_eq!(errors.matches("compiler.err.").count(), 1);

    write(&w.0, "Object.java", r#"package java.lang;
public class Object {
    public Object() { this(); }
}"#);
    let errors = rejected(&w, "this", &["Object.java"]);
    assert!(errors.contains("compiler.err.recursive.ctor.invocation"));

    write(&w.0, "ElementType.java", r#"package java.lang.annotation;
public enum ElementType {
    CUSTOM;
    ElementType method() { return CUSTOM; }
}"#);
    let errors = rejected(&w, "enum", &["ElementType.java"]);
    assert!(errors.contains("compiler.misc.inconvertible.types"));
}

/// A non-default --system image must not keep a file open per source module.
#[cfg(unix)]
#[test]
fn alternate_system_releases_image_between_modules() {
    let Some(home) = std::env::var_os("JAVA_HOME") else { return };
    if !Path::new(&home).join("lib/modules").is_file() {
        return;
    }
    let w = Workspace::new("system-image-limit");
    std::os::unix::fs::symlink(fs::canonicalize(home).unwrap(), w.0.join("system")).unwrap();
    let mut shell = Command::new("sh");
    shell.current_dir(&w.0).args(["-c", "ulimit -n 32 && exec \"$@\"", "sh"]);
    shell.arg(env!("CARGO_BIN_EXE_ravac"))
        .args(["--system", "system", "--module-source-path", "src", "-d", "out", "-Xlint:none"]);
    for i in 0..36 {
        let file = format!("src/mod{i}/module-info.java");
        write(&w.0, &file, &format!("module mod{i} {{}}"));
        shell.arg(file);
    }
    success(&mut shell);
    assert_eq!(fs::read_dir(w.0.join("out")).unwrap().count(), 36);
}

#[test]
fn openjdk_system_none_can_compile_java_base_from_source() {
    let w = Workspace::new("jdk-system-none");
    write(&w.0, "module-info.java", "module java.base { exports java.lang; }");
    write(&w.0, "Foo.java", "package java.lang; public class Foo {}");
    rejected(&w, "no-object", &["--system", "none", "module-info.java", "Foo.java"]);
    write(&w.0, "Foo.java", "package java.lang; class Foo extends Bar {} class Bar {}");
    rejected(&w, "no-root", &["--system", "none", "module-info.java", "Foo.java"]);
    write(&w.0, "java/lang/Object.java", "package java.lang; public class Object { public final native int tag(); }");
    write(&w.0, "Foo.java", "package java.lang; class Foo { Object o; }");
    accepted(&w, "base", &["--system", "none", "module-info.java", "java/lang/Object.java", "Foo.java"]);
    let object = w.0.join("base-ravac/java/lang/Object.class");
    let info = success(jdk("javap").arg("-v").arg(object));
    assert!(String::from_utf8(info.stdout).unwrap().contains("super_class: #0"));
    write(&w.0, "Foo.java", "package java.lang; class Foo { String s; }");
    rejected(&w, "no-string", &["--system", "none", "module-info.java", "java/lang/Object.java", "Foo.java"]);
    rejected(&w, "no-base", &["--system", "none", "java/lang/Object.java"]);
    let w = Workspace::new("jdk-no-system");
    write(&w.0, "Test.java", "class Test {}");
    assert!(rejected(&w, "missing", &["--system=none", "Test.java"]).contains("compiler.err.no.java.lang"));
}

#[test]
fn openjdk_export_target_on_module_source_path() {
    let w = Workspace::new("jdk-source-target");
    write(&w.0, "src/m/module-info.java", "module m { exports p to n; }");
    write(&w.0, "src/m/p/P.java", "package p; public class P {}");
    let args = ["-Xlint:all", "-Werror", "--module-source-path", "src",
                "src/m/module-info.java", "src/m/p/P.java"];
    rejected(&w, "missing", &args);
    write(&w.0, "src/n/module-info.java", "module n {}");
    accepted(&w, "present", &args);
}

#[test]
fn openjdk_wildcard_import_from_source_type_in_hidden_package() {
    let w = Workspace::new("jdk-interim-import-type");
    write(&w.0, "module-info.java", "module jdk.compiler.interim {}");
    write(&w.0, "DiagnosticFormatter.java", r#"package com.sun.tools.javac.api;
        import com.sun.tools.javac.api.DiagnosticFormatter.*;
        public interface DiagnosticFormatter { interface Member {} }
    "#);
    accepted(&w, "interim", &["module-info.java", "DiagnosticFormatter.java"]);
}

#[test]
fn openjdk_suppression_on_multi_catch_parameter() {
    let w = Workspace::new("jdk-removal-catch");
    write(&w.0, "Test.java", r#"class Test {
        @Deprecated(forRemoval=true) static class Old extends RuntimeException {}
    }
    class Use {
        void read() {
            try {} catch (@SuppressWarnings("removal") Test.Old | IllegalStateException e) {}
        }
    }"#);
    accepted(&w, "catch", &["-Xlint:removal", "-Werror", "Test.java"]);
}

#[test]
fn openjdk_module_need_not_appear_in_every_source_root() {
    let w = Workspace::new("jdk-sparse-source-path");
    write(&w.0, "src/m/module-info.java", "module m { exports api; }");
    write(&w.0, "src/m/api/Api.java", "package api; public interface Api {}");
    fs::create_dir(w.0.join("generated")).unwrap();
    let missing = std::env::join_paths(["src", "missing"]).unwrap();
    rejected(&w, "missing", &["-Xlint:path", "-Werror", "--module-source-path",
        missing.to_str().unwrap(), "src/m/module-info.java", "src/m/api/Api.java"]);
    let path = std::env::join_paths(["src", "generated"]).unwrap();
    accepted(&w, "sparse", &["-Xlint:all", "-Werror", "--module-source-path",
        path.to_str().unwrap(), "src/m/module-info.java", "src/m/api/Api.java"]);
}

#[test]
fn module_selection_reports_errors_in_argument_order_for_large_batches() {
    let w = Workspace::new("module-selection-order");
    write(&w.0, "src/m/module-info.java", "module m {}");
    let mut files = Vec::new();
    for i in (0..96).rev() {
        let path = format!("src/m/p/C{i}.java");
        let package = if matches!(i, 4 | 53 | 91) { "" } else { "package p; " };
        write(&w.0, &path, &format!("{package}class C{i} {{}}"));
        files.push(path);
    }
    let mut args = vec!["--module-source-path", "src"];
    args.extend(files.iter().map(String::as_str));
    rejected(&w, "order", &args);
}

#[test]
fn openjdk_reads_java_base_from_shared_module_output() {
    let w = Workspace::new("jdk-base-output");
    write(&w.0, "src/java.base/module-info.java", "module java.base { exports java.lang; }");
    write(&w.0, "src/java.base/java/lang/Object.java", "package java.lang; public class Object {}");
    write(&w.0, "src/m/module-info.java", "module m {}");
    write(&w.0, "src/m/p/C.java", "package p; class C { Object value; }");
    let mut args = vec!["--system", "none", "--module-source-path", "src", "-implicit:none",
        "src/java.base/module-info.java", "src/java.base/java/lang/Object.java"];
    accepted(&w, "modules", &args);
    for output in ["modules-javac", "modules-ravac"] {
        write(&w.0.join(output), "stale/module-info.class", "broken");
    }
    args.truncate(5);
    args.extend(["src/m/module-info.java", "src/m/p/C.java"]);
    accepted(&w, "modules", &args);
}

#[test]
fn openjdk_native_headers_include_constants_overloads_and_member_classes() {
    let w = Workspace::new("jdk-native-headers");
    write(&w.0, "src/m/module-info.java", "module m {}");
    write(&w.0, "src/m/p/Api.java", r#"package p;
        import java.lang.annotation.Native;
        class Base { static final int SIZE = 23; }
        public class Api extends Base {
            public static final char X = 'x';
            public static final double D = 1.2e-9;
            public static final boolean F = true;
            static class Child { native void run(); }
            void local() { class Local { class Nested { native void f(); } } }
            public native String a_b(Class<?> x, RuntimeException e, byte[][] data);
            public static native int[] a_b(int n, String[] s, java.util.Map.Entry<?,?> e);
        }
        class Marker { @Native static final long N = 17; }
    "#);
    for (name, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
        success(compiler.current_dir(&w.0).args(["--module-source-path", "src",
            "-Werror", "-Xlint:all", "-h", name, "-d", &format!("classes-{name}"),
            "src/m/module-info.java", "src/m/p/Api.java"]));
    }
    let expected = w.0.join("javac");
    let actual = w.0.join("ravac");
    let mut files = walk(&expected);
    let mut generated = walk(&actual);
    files.sort();
    generated.sort();
    assert_eq!(files, generated);
    assert_eq!(files.len(), 3);
    for file in files {
        assert_eq!(fs::read_to_string(expected.join(&file)).unwrap(),
            fs::read_to_string(actual.join(&file)).unwrap(), "{file}");
    }
}

#[test]
fn openjdk_limit_modules_keeps_dependencies_and_explicit_additions() {
    let w = Workspace::new("jdk-limit-modules");
    write(&w.0, "Test.java", "class Test { java.sql.Date d; java.util.logging.Logger l; }");
    rejected(&w, "limited", &["--limit-modules", "java.base", "Test.java"]);
    rejected(&w, "unknown", &["--limit-modules=missing.module", "Test.java"]);
    accepted(&w, "requires", &["--limit-modules=java.sql", "Test.java"]);
    accepted(&w, "legacy", &["--release", "9", "--limit-modules", "java.sql", "Test.java"]);
    rejected(&w, "all-system", &["--limit-modules", "java.base", "--add-modules", "ALL-SYSTEM", "Test.java"]);
    rejected(&w, "hidden-dependency", &["--limit-modules", "java.base", "--add-modules", "java.sql", "Test.java"]);
    write(&w.0, "Test.java", "class Test { java.sql.Date d; }");
    accepted(&w, "added", &["--limit-modules", "java.base", "--add-modules", "java.sql", "Test.java"]);
}

#[test]
fn static_signature_polymorphic_calls_keep_argument_and_result_descriptors() {
    let w = Workspace::new("openjdk-static-link");
    let source = "src/java/lang/invoke/Link.java";
    write(&w.0, source, r#"package java.lang.invoke;
        import static java.lang.invoke.MethodHandle.linkToStatic;
        class Link {
            interface Target { long f(long x, Object y) throws Throwable; }
            static Target reference() { return MethodHandle::linkToStatic; }
            static Object imported(Object o) throws Throwable {
                return linkToStatic(o);
            }
            static int call(Object o, int n, MemberName target) throws Throwable {
                return (int) MethodHandle.linkToStatic(o, n > 0 ? 1 : 2, target);
            }
            static void run(Object o, int n, MemberName target) throws Throwable {
                MethodHandle.linkToStatic(o, (int) switch(n) { case 0 -> 3; default -> n; }, target);
            }
        }"#);
    for (mut compiler, dir) in [(jdk("javac"), "jdk"), (ravac(), "ours")] {
        success(compiler.current_dir(&w.0).args(["--patch-module", "java.base=src", "-d", dir, source]));
        let class = w.0.join(dir).join("java/lang/invoke/Link.class");
        let output = success(jdk("javap").arg("-v").arg(class));
        let code = String::from_utf8(output.stdout).unwrap();
        assert!(code.contains("REF_invokeStatic java/lang/invoke/MethodHandle.linkToStatic:(JLjava/lang/Object;)J"), "{code}");
        assert!(code.contains("MethodHandle.linkToStatic:([Ljava/lang/Object;)Ljava/lang/Object;"), "{code}");
        for ret in ["I", "V"] {
            let descriptor = format!("MethodHandle.linkToStatic:(Ljava/lang/Object;ILjava/lang/invoke/MemberName;){ret}");
            assert!(code.lines().any(|line| line.contains("invokestatic") && line.contains(&descriptor)), "{code}");
        }
    }
}

#[test]
fn signature_polymorphic_linkers_are_inaccessible_outside_java_lang_invoke() {
    let w = Workspace::new("openjdk-link-access");
    write(&w.0, "T.java", r#"import java.lang.invoke.MethodHandle;
        class T {
            static long call() throws Throwable { return (long) MethodHandle.linkToStatic(2, 3L); }
        }"#);
    for mut compiler in [jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).arg("T.java").output().unwrap();
        assert!(!output.status.success());
    }
}

#[test]
fn upgrade_module_path_replaces_system_modules_and_supplies_java_base() {
    let w = Workspace::new("openjdk-upgrade-module-path");
    write(&w.0, "src/module-info.java", "module java.sql { exports replacement; }");
    write(&w.0, "src/replacement/Api.java", "package replacement; public class Api {}");
    success(jdk("javac").current_dir(&w.0).args([
        "-d", "up/java.sql", "src/module-info.java", "src/replacement/Api.java",
    ]));
    write(&w.0, "Test.java", "class Test { replacement.Api a; }");
    accepted(&w, "replacement", &["--upgrade-module-path=up", "Test.java"]);
    rejected(&w, "release", &["--release", "17", "--upgrade-module-path", "up", "Test.java"]);
    write(&w.0, "Test.java", "class Test { java.sql.Date d; }");
    rejected(&w, "old", &["--upgrade-module-path", "up", "Test.java"]);
    if let Some(home) = std::env::var_os("JAVA_HOME") {
        let base = Path::new(&home).join("jmods/java.base.jmod");
        if base.exists() {
            write(&w.0, "Test.java", "class Test { String s; }");
            accepted(&w, "base", &[
                "--system", "none", "--upgrade-module-path", base.to_str().unwrap(), "Test.java",
            ]);
        }
    }
}

#[test]
fn compiled_source_module_precedes_upgrade_path() {
    let w = Workspace::new("openjdk-source-before-upgrade");
    write(&w.0, "other/module-info.java", "module example {}");
    write(&w.0, "src/example/module-info.java", "module example { exports api; }");
    write(&w.0, "src/example/api/A.java", "package api; public class A {}");
    write(&w.0, "src/m/module-info.java", "module m { requires example; }");
    write(&w.0, "src/m/p/P.java", "package p; class P { api.A a; }");
    success(jdk("javac").current_dir(&w.0).args(["-d", "up/example", "other/module-info.java"]));
    for (mut compiler, dir) in [(jdk("javac"), "ref"), (ravac(), "out")] {
        success(jdk("javac").current_dir(&w.0).args([
            "--module-source-path", "src", "-d", dir, "src/example/module-info.java", "src/example/api/A.java",
        ]));
        success(compiler.current_dir(&w.0).args([
            "--upgrade-module-path", "up", "--module-source-path", "src", "-d", dir,
            "src/m/module-info.java", "src/m/p/P.java",
        ]));
    }
}

#[test]
fn upgraded_java_base_does_not_inherit_missing_builtins() {
    let w = Workspace::new("upgraded-java-base");
    write(&w.0, "src/module-info.java", "module java.base { exports java.lang; }");
    write(&w.0, "src/java/lang/Object.java", "package java.lang; public class Object {}");
    success(jdk("javac").current_dir(&w.0).args([
        "--system", "none", "-d", "up/java.base", "src/module-info.java", "src/java/lang/Object.java",
    ]));
    write(&w.0, "Test.java", "class Test { Object o; }");
    accepted(&w, "object", &["--upgrade-module-path", "up", "Test.java"]);
    write(&w.0, "Test.java", "class Test { String s; }");
    rejected(&w, "string", &["--upgrade-module-path", "up", "Test.java"]);
}

#[test]
fn named_module_roots_and_limited_dependencies_match_javac() {
    let w = Workspace::new("module-limited-roots");
    write(&w.0, "module-info.java", "module app { exports p to java.sql; }");
    write(&w.0, "p/T.java", "package p; public class T { public T() {} }");
    accepted(&w, "target", &[
        "--limit-modules", "java.base", "--add-modules", "app", "-Xlint:module", "-Werror",
        "module-info.java", "p/T.java",
    ]);
    rejected(&w, "all", &[
        "--add-modules", "ALL-MODULE-PATH", "module-info.java", "p/T.java",
    ]);
    accepted(&w, "own-export", &[
        "--add-exports", "app/p=app", "-Werror", "module-info.java", "p/T.java",
    ]);
    write(&w.0, "module-info.java", "module app { requires missing; }");
    rejected(&w, "own-limit", &["--limit-modules", "app", "module-info.java"]);
    for (label, directives) in [
        ("two", "requires java.sql; requires java.logging;"),
        ("duplicate", "requires java.sql; requires java.sql;"),
        ("absent", "requires java.sql; requires missing;"),
    ] {
        write(&w.0, "module-info.java", &format!("    module app {{ {directives} }}"));
        rejected(&w, label, &["--limit-modules", "java.base", "module-info.java"]);
    }
}

#[test]
fn source_module_does_not_read_its_own_upgrade() {
    let w = Workspace::new("source-over-upgrade");
    write(&w.0, "lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "lib/api/A.java", "package api; public class A {}");
    success(jdk("javac").current_dir(&w.0).args([
        "-d", "up/lib", "lib/module-info.java", "lib/api/A.java",
    ]));
    write(&w.0, "module-info.java", "module lib {}");
    write(&w.0, "p/T.java", "package p; class T { api.A field; }");
    rejected(&w, "own", &[
        "--upgrade-module-path", "up", "--add-reads", "lib=lib", "--add-modules", "lib",
        "module-info.java", "p/T.java",
    ]);
}

#[test]
fn limited_patch_reads_its_own_binary_classes() {
    let w = Workspace::new("limited-module-patch");
    write(&w.0, "src/p/T.java", "package p; public class T { java.sql.Date date; }");
    accepted(&w, "patch", &[
        "--limit-modules", "java.base", "--patch-module", "java.sql=src", "src/p/T.java",
    ]);
    accepted(&w, "added", &[
        "--limit-modules", "java.base", "--add-modules", "java.sql",
        "--patch-module", "java.sql=src", "src/p/T.java",
    ]);
}

#[test]
fn source_java_base_replaces_platform_and_upgrade_classes() {
    let w = Workspace::new("source-java-base");
    write(&w.0, "module-info.java", "module java.base { exports java.lang; }");
    write(&w.0, "java/lang/Object.java", "package java.lang; public class Object {}");
    write(&w.0, "java/lang/String.java", "package java.lang; public class String {}");
    success(jdk("javac").current_dir(&w.0).args([
        "--system", "none", "-d", "up/java.base", "module-info.java",
        "java/lang/Object.java", "java/lang/String.java",
    ]));
    for (i, ty) in ["String", "Integer", "java.util.List<?>"].iter().enumerate() {
        write(&w.0, "p/T.java", &format!("package p; class T {{ {ty} field; }}"));
        rejected(&w, &format!("upgrade-{i}"), &[
            "--upgrade-module-path", "up", "module-info.java", "java/lang/Object.java", "p/T.java",
        ]);
        rejected(&w, &format!("platform-{i}"), &[
            "module-info.java", "java/lang/Object.java", "p/T.java",
        ]);
    }
}

#[test]
fn incremental_java_base_reads_object_from_output() {
    let w = Workspace::new("incremental-java-base");
    write(&w.0, "module-info.java", "module java.base { exports java.lang; }");
    write(&w.0, "java/lang/Object.java", "package java.lang; public class Object {}");
    write(&w.0, "p/T.java", "package p; public class T { Object value; }");
    for (label, options) in [
        ("current", &[][..]),
        ("none", &["--system", "none"]),
        ("historical", &["--release", "17"]),
    ] {
        for tool in ["javac", "ravac"] {
            success(jdk("javac").current_dir(&w.0).args(options)
                .args(["-d", &format!("{label}-{tool}"), "module-info.java", "java/lang/Object.java"]));
        }
        let mut args = options.to_vec();
        args.push("p/T.java");
        accepted(&w, label, &args);
    }
}

#[test]
fn native_headers_use_the_source_encoding() {
    let w = Workspace::new("jni-encoding");
    let source = r"class Api { native void f(\u00c5 a, \u20ac b); } class \u00c5 {} class \u20ac {}";
    for encoding in ["UTF-8", "US-ASCII", "ISO-8859-1", "windows-1252", "UTF-16"] {
        let bytes = if encoding == "UTF-16" {
            source.encode_utf16().flat_map(u16::to_be_bytes).collect()
        } else {
            source.as_bytes().to_vec()
        };
        fs::write(w.0.join("Api.java"), bytes).unwrap();
        let mut results = Vec::new();
        for (tool, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
            let dir = format!("{tool}-{encoding}");
            success(compiler.current_dir(&w.0)
                .args(["-encoding", encoding, "-h", &dir, "-d", &dir, "Api.java"]));
            results.push(fs::read(w.0.join(dir).join("Api.h")).unwrap());
        }
        assert_eq!(results[0], results[1], "{encoding}");
    }
}

#[test]
fn native_header_directory_is_checked_even_without_native_methods() {
    let w = Workspace::new("jni-bad-output");
    write(&w.0, "T.java", "class T {}");
    write(&w.0, "headers", "keep");
    rejected(&w, "plain", &["-h", "headers", "T.java"]);
    assert_eq!(fs::read(w.0.join("headers")).unwrap(), b"keep");
}

#[test]
fn output_directories_are_checked_in_javac_order() {
    let w = Workspace::new("output-directory-order");
    write(&w.0, "T.java", "class T {}");
    for f in ["bad-d", "bad-s", "bad-h"] {
        write(&w.0, f, "keep");
    }
    rejected(&w, "all", &["-h", "bad-h", "-s", "bad-s", "-d", "bad-d", "T.java"]);
    rejected(&w, "two", &["-h", "bad-h", "-s", "bad-s", "T.java"]);
    rejected(&w, "disabled", &["-s", "bad-s", "-proc:none", "T.java"]);
    accepted(&w, "last", &["-s", "bad-s", "-s", "other", "T.java"]);
}

#[test]
fn native_headers_are_published_in_class_generation_order() {
    let w = Workspace::new("jni-generation-order");
    let good = "class Good { native void ok(); }";
    let bad = "class Bad { native void bad(); int run() { return \"oops\"; } }";
    let collision = "class Top { static class A { static class B { native void n(); } } static class A_B { native void f(); } }";
    for (case, source, opts) in [
        ("partial", format!("{good} {bad}"), &[][..]),
        ("reverse", format!("{bad} {good}"), &[][..]),
        ("collision", collision.into(), &[][..]),
        ("collision-then-error", format!("{collision} {bad}"), &[][..]),
        ("scheduled", collision.into(), &["-XDcompilePolicy=simple"]),
        ("flow", good.into(), &["-XDcompilePolicy=bytodo", "-XDshould-stop.ifNoError=FLOW"]),
        ("print", good.into(), &["-XD-printsource"]),
    ] {
        write(&w.0, "Test.java", &source);
        for raw in [false, true] {
            let mut results = Vec::new();
            for (tool, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
                let out = w.0.join(format!("{case}-{raw}-{tool}"));
                let headers = out.join("headers");
                if raw {
                    compiler.arg("-XDrawDiagnostics");
                }
                let result = compiler.current_dir(&w.0)
                    .args(opts).arg("-d").arg(&out).arg("-h").arg(&headers)
                    .arg("Test.java").output().unwrap();
                let mut files = walk(&out);
                files.sort();
                let bytes: Vec<_> = files.iter().filter(|f| f.ends_with(".h"))
                    .map(|f| fs::read(out.join(f)).unwrap()).collect();
                results.push((result.status.code(), String::from_utf8(result.stderr).unwrap(), files, bytes));
            }
            assert_eq!(results[0], results[1], "{case} raw={raw}");
        }
    }
}

#[test]
fn full_native_headers_cover_the_top_level_declaration() {
    let w = Workspace::new("full-native-headers");
    write(&w.0, "Test.java", r#"
        class Top {
            class Sibling {}
            static class Inside { class Deep { native void f(); } }
        }
        class Other { void test() { class Local { native void g(); } } }
        class Constants { @java.lang.annotation.Native static final int I = 42; class Child {} }
    "#);
    for (i, opt) in ["-XDjavah:full", "-XDjavah:full=false", "-XDjavah=full"].iter().enumerate() {
        let mut results = Vec::new();
        for (tool, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
            let out = w.0.join(format!("{i}-{tool}"));
            let headers = out.join("headers");
            let result = compiler.current_dir(&w.0).arg(opt)
                .arg("-d").arg(&out).arg("-h").arg(&headers)
                .arg("Test.java").output().unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
            let mut files = walk(&headers);
            files.sort();
            let bytes: Vec<_> = files.iter().map(|f| fs::read(headers.join(f)).unwrap()).collect();
            results.push((files, bytes));
        }
        assert_eq!(results[0], results[1], "{opt}");
    }
}

#[test]
fn eager_native_headers_replay_errors_in_generation_order() {
    let w = Workspace::new("eager-native-headers");
    let mut files = Vec::new();
    for i in 0..40 {
        let path = format!("T{i}.java");
        write(&w.0, &path, &format!("class T{i} {{ native int f(); }}"));
        files.push(path);
    }
    for (name, body) in [
        ("valid", "native int ok();"),
        ("error", "int bad() { return \"x\"; }"),
        ("warning", "int divide() { return 1 / 0; }"),
    ] {
        write(&w.0, "T20.java", &format!("class T20 {{ {body} }}"));
        let mut results = Vec::new();
        for (tool, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
            let dir = w.0.join(format!("{name}-{tool}"));
            let output = compiler.current_dir(&w.0).env("RAVAC_JOBS", "1")
                .args(["-Xlint:rawtypes,divzero", "-Werror", "-d"]).arg(&dir)
                .arg("-h").arg(dir.join("headers")).args(&files).output().unwrap();
            let mut generated = walk(&dir);
            generated.sort();
            results.push((output.status.code(), String::from_utf8(output.stderr).unwrap(), generated));
        }
        assert_eq!(results[0], results[1], "{name}");
    }
}

#[test]
fn compile_explicit_modules_in_dependency_order() {
    let w = Workspace::new("explicit-source-modules");
    write(&w.0, "src/app/module-info.java", "module app { requires middle; }");
    write(&w.0, "src/app/p/Main.java",
        "package p; public class Main { api.A a = middle.B.build(); }");
    write(&w.0, "src/middle/module-info.java",
        "module middle { requires transitive lib; exports middle; }");
    write(&w.0, "src/middle/middle/B.java",
        "package middle; public class B { public static api.A build() { return new api.A(); } }");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A {}");
    accepted(&w, "client-first", &[
        "--module-source-path", "src", "-implicit:none",
        "src/app/module-info.java", "src/app/p/Main.java",
        "src/middle/module-info.java", "src/lib/module-info.java",
        "src/lib/api/A.java", "src/middle/middle/B.java",
    ]);
    accepted(&w, "implicit-descriptors", &[
        "--module-source-path", "src", "src/app/p/Main.java", "src/lib/api/A.java",
        "src/middle/middle/B.java",
    ]);
    write(&w.0, "src/lib/module-info.java", "module lib { requires middle; exports api; }");
    rejected(&w, "cycle", &[
        "--module-source-path", "src", "src/app/module-info.java",
        "src/middle/module-info.java", "src/lib/module-info.java",
    ]);
}

#[test]
fn source_modules_share_roots_and_respect_read_edges() {
    let w = Workspace::new("source-module-options");
    write(&w.0, "src/app/module-info.java", "module app {}");
    write(&w.0, "src/app/p/T.java", "package p; public class T { api.A a; }");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A {}");
    let sources = ["--module-source-path", "src", "-Werror",
        "src/app/module-info.java", "src/app/p/T.java",
        "src/lib/module-info.java", "src/lib/api/A.java"];
    let mut args = sources.to_vec();
    args.extend(["--add-reads", "app=lib", "--add-reads", "lib=app"]);
    accepted(&w, "reads", &args);
    write(&w.0, "src/app/module-info.java", "module app { requires lib; }");
    for flag in ["--limit-modules", "--add-modules"] {
        let mut args = sources.to_vec();
        args.extend([flag, "app"]);
        accepted(&w, flag, &args);
    }
    write(&w.0, "src/lib/module-info.java", "module lib {}");
    let mut args = sources.to_vec();
    args.extend(["--add-exports", "lib/api=app"]);
    accepted(&w, "exports", &args);
}

#[test]
fn explicit_source_base_replaces_host_classes_for_other_modules() {
    let w = Workspace::new("source-module-base");
    write(&w.0, "src/app/module-info.java", "module app {}");
    write(&w.0, "src/app/p/T.java", "package p; public class T { Object x; }");
    write(&w.0, "src/java.base/module-info.java", "module java.base { exports java.lang; }");
    write(&w.0, "src/java.base/java/lang/Object.java", "package java.lang; public class Object {}");
    let sources = ["--module-source-path", "src", "src/app/module-info.java", "src/app/p/T.java",
        "src/java.base/module-info.java", "src/java.base/java/lang/Object.java"];
    let mut args = sources.to_vec();
    args.extend(["--system", "none"]);
    accepted(&w, "standalone", &args);
    write(&w.0, "src/app/p/T.java", "package p; public class T { String x; }");
    rejected(&w, "no-host-string", &sources);
}

#[test]
fn source_modules_reject_split_packages_before_writing_outputs() {
    let w = Workspace::new("source-module-split");
    write(&w.0, "src/a/module-info.java", "module a { requires b; requires c; }");
    for (name, class) in [("b", "B"), ("c", "C")] {
        write(&w.0, &format!("src/{name}/module-info.java"), &format!("module {name} {{ exports dup; }}"));
        write(&w.0, &format!("src/{name}/dup/{class}.java"), &format!("package dup; public class {class} {{}}"));
    }
    rejected(&w, "split", &["--module-source-path", "src", "src/a/module-info.java",
        "src/b/module-info.java", "src/b/dup/B.java", "src/c/module-info.java", "src/c/dup/C.java"]);
}

#[test]
fn mutually_readable_modules_can_reference_each_other() {
    let w = Workspace::new("source-module-mutual");
    write(&w.0, "src/app/module-info.java", "module app { exports p; }");
    write(&w.0, "src/app/p/T.java", "package p; public class T { api.A a; }");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A { p.T t; }");
    accepted(&w, "mutual", &["--module-source-path", "src", "--add-reads", "app=lib",
        "--add-reads", "lib=app", "src/app/module-info.java", "src/app/p/T.java",
        "src/lib/module-info.java", "src/lib/api/A.java"]);
}

#[test]
fn only_the_readable_exporter_supplies_a_class_to_the_reader() {
    let w = Workspace::new("source-module-other");
    write(&w.0, "src/app/module-info.java", "module app { requires lib; }");
    write(&w.0, "src/app/p/T.java", "package p; public class T { api.A a; }");
    write(&w.0, "src/lib/module-info.java", "module lib {}");
    write(&w.0, "src/lib/api/A.java", "package api; public class A { public static int x; }");
    let mut args = vec!["--module-source-path", "src", "src/app/module-info.java",
        "src/app/p/T.java", "src/lib/module-info.java", "src/lib/api/A.java"];
    rejected(&w, "hidden", &args);
    write(&w.0, "src/app/p/T.java", "package p; public class T { int i = api.A.x; }");
    write(&w.0, "src/other/module-info.java", "module other { exports api; }");
    write(&w.0, "src/other/api/A.java", "package api; public class A { public static String x; }");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    args.splice(4..4, ["src/other/module-info.java", "src/other/api/A.java"]);
    accepted(&w, "two", &args);
}

#[test]
fn a_module_body_error_leaves_descriptors_and_earlier_classes() {
    let w = Workspace::new("partial-source-modules");
    write(&w.0, "src/app/module-info.java", "module app { requires lib; }");
    write(&w.0, "src/app/p/Good.java", "package p; class Good { native void f(); }");
    write(&w.0, "src/app/p/Bad.java", "package p; class Bad { int i = api.A.x; }");
    write(&w.0, "src/lib/module-info.java", "module lib {}");
    write(&w.0, "src/lib/api/A.java", "package api; public class A { public static int x; }");
    let mut sources = ["src/app/module-info.java", "src/app/p/Good.java", "src/app/p/Bad.java",
        "src/lib/module-info.java", "src/lib/api/A.java"];
    for order in ["app-first", "lib-first"] {
        let mut args = vec!["--module-source-path", "src"];
        args.extend(sources);
        rejected(&w, order, &args);
        sources.rotate_right(2);
    }
    write(&w.0, "src/app/p/Bad.java", "package p; class Bad { int i = \"x\"; }");
    rejected(&w, "simple", &["--module-source-path", "src", "-XDcompilePolicy=simple",
        "src/app/module-info.java", "src/app/p/Good.java", "src/app/p/Bad.java", "src/lib/module-info.java"]);
    rejected(&w, "implicit", &["--module-source-path", "src", "-implicit:none",
        "src/app/p/Good.java", "src/app/p/Bad.java", "src/lib/module-info.java"]);
    accepted(&w, "flow", &["--module-source-path", "src", "-XDshould-stop.ifNoError=FLOW",
        "src/app/module-info.java", "src/app/p/Good.java", "src/lib/module-info.java"]);
}

#[test]
fn native_header_collision_spans_module_directories() {
    let w = Workspace::new("module-header-collision");
    for name in ["a", "b"] {
        write(&w.0, &format!("src/{name}/module-info.java"), &format!("module {name} {{}}"));
        write(&w.0, &format!("src/{name}/p/X.java"),
            &format!("package p; class X {{ native void {name}(); }}"));
    }
    write(&w.0, "src/b/p/X.java", r#"package p;
        class X {
            native void b();
            int f(Thread.State s) { return switch (s) { case NEW -> 1; default -> 2; }; }
        }
        class More { int f(Thread.State s) { return switch (s) { case NEW -> 1; default -> 2; }; } }
    "#);
    // The client occurs first on the command line but is compiled last.
    write(&w.0, "src/a/module-info.java", "module a { requires b; }");
    let mut results = Vec::new();
    for (tool, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
        let out = w.0.join(tool);
        let result = compiler.current_dir(&w.0)
            .args(["--module-source-path", "src", "-XDrawDiagnostics", "-d"]).arg(&out)
            .arg("-h").arg(out.join("headers"))
            .args(["src/a/module-info.java", "src/a/p/X.java", "src/b/module-info.java", "src/b/p/X.java"])
            .output().unwrap();
        let mut files = walk(&out);
        files.sort();
        results.push((result.status.code(), String::from_utf8(result.stderr).unwrap(), files));
    }
    assert_eq!(results[0], results[1]);
}

#[test]
fn an_earlier_native_header_collision_survives_a_later_type_error() {
    let w = Workspace::new("module-header-and-type-error");
    write(&w.0, "src/a/module-info.java", "module a {}");
    write(&w.0, "src/a/p/A_B.java", "package p; class A_B { native void first(); }");
    write(&w.0, "src/a/p/A.java", "package p; class A { static class B { native void second(); } }");
    write(&w.0, "src/a/p/Bad.java", "package p; class Bad { int x = \"s\"; }");
    write(&w.0, "src/b/module-info.java", "module b {}");
    write(&w.0, "src/b/q/Tail.java", "package q; class Tail {}");
    rejected(&w, "mixed", &["--module-source-path", "src", "-h", "headers",
        "src/a/module-info.java", "src/a/p/A_B.java", "src/a/p/A.java", "src/a/p/Bad.java",
        "src/b/module-info.java", "src/b/q/Tail.java"]);
}

#[test]
fn module_option_selects_sources_and_checks_missing_modules() {
    let w = Workspace::new("module-names");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A {}");
    write(&w.0, "src/lib/api/B.java", "package api; public class B {}");
    write(&w.0, "src/app/module-info.java", "module app { requires lib; }");
    write(&w.0, "src/app/p/T.java", "package p; public class T { api.A a; }");
    accepted(&w, "one", &["-m", "lib", "--module-source-path", "src"]);
    accepted(&w, "both", &["--module-source-path", "src", "--module=app,lib"]);
    accepted(&w, "specific", &["--module", "lib", "--module-source-path", "lib=src/lib"]);
    rejected(&w, "absent", &["-m", "lib,absent", "--module-source-path", "src"]);
    rejected(&w, "missing-path", &["-m", "lib"]);
}

#[test]
fn incremental_module_selection_preserves_current_classes() {
    use std::time::{Duration, SystemTime};
    let w = Workspace::new("incremental-module-names");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A {}");
    write(&w.0, "src/lib/api/B.java", "package api; public class B {}");
    let timestamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_640_000_000);
    let set_time = |path: &str, time| {
        fs::File::open(w.0.join(path)).unwrap().set_modified(time).unwrap();
    };
    for path in walk(&w.0.join("src")) {
        set_time(&format!("src/{path}"), timestamp);
    }
    for tool in ["javac", "ravac"] {
        let compile = |args: &[&str]| {
            let mut compiler = if tool == "javac" { jdk("javac") } else { ravac() };
            success(compiler.current_dir(&w.0).args(["-d", tool, "--module-source-path", "src",
                "-m", "lib"]).args(args));
        };
        compile(&[]);
        for path in walk(&w.0.join(tool)) {
            set_time(&format!("{tool}/{path}"), timestamp);
        }
        let modified = |name: &str| fs::metadata(w.0.join(tool).join(name)).unwrap().modified().unwrap();
        compile(&[]);
        assert_eq!(modified("lib/api/A.class"), timestamp);
        compile(&["src/lib/api/A.java"]);
        assert!(modified("lib/api/A.class") > timestamp);
        assert_eq!(modified("lib/api/B.class"), timestamp);
        assert_eq!(modified("lib/module-info.class"), timestamp);
    }
}

#[test]
fn system_none_uses_java_base_on_the_regular_module_path() {
    let w = Workspace::new("base-without-system");
    write(&w.0, "src/module-info.java", "module java.base { exports java.lang; }");
    write(&w.0, "src/java/lang/Object.java", "package java.lang; public class Object {}");
    success(jdk("javac").current_dir(&w.0).args([
        "--system", "none", "-d", "mods/java.base", "src/module-info.java", "src/java/lang/Object.java",
    ]));
    write(&w.0, "Test.java", "class Test {}");
    accepted(&w, "regular", &["--system", "none", "-p", "mods", "Test.java"]);
}

#[test]
fn system_none_enters_subpackages_and_package_descriptors_before_object_lookup() {
    let w = Workspace::new("source-java-lang");
    write(&w.0, "module-info.java", "module java.base {}");
    write(&w.0, "package-info.java", "/* abc */ package java.lang.example;");
    write(&w.0, "T.java", "package java.lang.example; class T {}");
    accepted(&w, "pkg", &["--system", "none", "module-info.java", "package-info.java"]);
    write(&w.0, "e/package-info.java", "/* empty */");
    rejected(&w, "pkg-class", &[
        "--system", "none", "-Xpkginfo:always", "module-info.java", "e/package-info.java", "package-info.java",
    ]);
    rejected(&w, "child", &["--system", "none", "module-info.java", "T.java"]);
    let args = ["--system", "none", "-Xpkginfo:always", "module-info.java", "package-info.java"];
    write(&w.0, "package-info.java", "package java.lang; import foo.Bar;");
    rejected(&w, "pkg-import", &args);
    write(&w.0, "package-info.java", "@Missing package java.lang;");
    rejected(&w, "pkg-annotation", &args);
    write(&w.0, "module-info.java", "module java.base { exports java.lang; }");
    write(&w.0, "package-info.java", "package java.lang;");
    rejected(&w, "pkg-export", &args);
}

#[test]
fn public_members_on_an_unreadable_receiver_are_inaccessible() {
    let w = Workspace::new("unreadable-receiver");
    write(&w.0, "src/aux/module-info.java", "module aux { exports hidden; }");
    write(&w.0, "src/aux/hidden/B.java", "package hidden; public class B { public int k; public int get() { return k; } }");
    write(&w.0, "src/lib/module-info.java", "module lib { requires aux; exports api; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A { public hidden.B b; }");
    success(jdk("javac").current_dir(&w.0).args([
        "--module-source-path", "src", "-d", "mods", "-m", "lib",
    ]));
    write(&w.0, "module-info.java", "module app { requires lib; }");
    let args = ["--module-path", "mods", "module-info.java", "p/C.java"];
    write(&w.0, "p/C.java", "package p; class C { Object f(api.A a) { return a.b; } }");
    accepted(&w, "object", &args);
    write(&w.0, "p/C.java", "package p; class C { int f(api.A a) { return a.b.k + a.b.get(); } }");
    rejected(&w, "members", &args);
    write(&w.0, "module-info.java", "module app { requires lib; requires aux; }");
    accepted(&w, "readable", &args);
}

#[test]
fn single_module_output_respects_source_path_and_generation_phase() {
    let w = Workspace::new("single-module-generation");
    write(&w.0, "module-info.java", "module app {}");
    write(&w.0, "p/Good.java", "package p; public class Good {}");
    write(&w.0, "p/Bad.java", "package p; class Bad { int f() { return missing; } }");
    rejected(&w, "explicit", &["p/Good.java", "p/Bad.java", "module-info.java"]);
    rejected(&w, "implicit", &["-sourcepath", ".", "-implicit:none", "p/Good.java", "p/Bad.java"]);
    rejected(&w, "simple", &["-XDcompilePolicy=simple", "module-info.java", "p/Bad.java"]);
    write(&w.0, "p/Bad.java", "package p; class Bad { Missing value; }");
    rejected(&w, "early", &["module-info.java", "p/Good.java", "p/Bad.java"]);
}

#[test]
fn implicit_source_modules_enter_only_requested_classes_in_their_own_module() {
    let w = Workspace::new("implicit-module-deps");
    write(&w.0, "src/app/module-info.java", "module app { requires lib; }");
    write(&w.0, "src/app/p/Main.java",
        "package p; public class Main { public static void main(String[] args) { System.out.print(new api.A().value()); } }");
    write(&w.0, "src/lib/module-info.java", "module lib { requires transitive aux; exports api; }");
    write(&w.0, "src/lib/api/A.java",
        "package api; public class A { private hidden.H h; public aux.B value() { return new aux.B(); } }");
    write(&w.0, "src/lib/hidden/H.java", "package hidden; public class H {}");
    write(&w.0, "src/lib/api/Unused.java", "package api; class Unused { Missing error; }");
    write(&w.0, "src/aux/module-info.java", "module aux { exports aux; }");
    write(&w.0, "src/aux/aux/B.java",
        "package aux; public class B { public String toString() { return \"ok\"; } }");
    let args = ["--module-source-path", "src", "-m", "app"];
    accepted(&w, "transitive", &args);
    let stdout = success(jdk("java").current_dir(&w.0)
        .args(["-p", "transitive-ravac", "-m", "app/p.Main"]));
    assert_eq!(stdout.stdout, b"ok");
    let none = ["--module-source-path", "src", "-m", "app", "-implicit:none"];
    accepted(&w, "signatures", &none);
    write(&w.0, "src/app/p/Main.java", "package p; public class Main { api.A a; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A { void f() { Missing m; } }");
    accepted(&w, "ignored-body", &none);
    rejected(&w, "late-error", &args);
    write(&w.0, "src/lib/api/A.java", "package api; public class A { Missing m; }");
    rejected(&w, "early-error", &none);
}

#[test]
fn implicit_module_bodies_and_headers_follow_the_requesting_class() {
    let w = Workspace::new("implicit-native");
    write(&w.0, "src/app/module-info.java", "module app { requires lib; }");
    write(&w.0, "src/app/p/Main.java", "package p; public class Main { api.A a; public native int main(); }");
    write(&w.0, "src/lib/module-info.java", "module lib { requires aux; exports api; }");
    write(&w.0, "src/lib/api/A.java",
        "package api; public class A { public Object f() { return new aux.B(); } public native int a(); }");
    write(&w.0, "src/aux/module-info.java", "module aux { exports aux; }");
    write(&w.0, "src/aux/aux/B.java", "package aux; public class B { public native int b(); }");
    let args = ["--module-source-path", "src", "-m", "app", "-h", "headers"];
    accepted(&w, "headers", &args);
    write(&w.0, "src/aux/aux/B.java", "package aux; public class B { Missing x; }");
    rejected(&w, "late-signature-error", &args);
    let implicit = ["--module-source-path", "src", "-m", "app", "-implicit:none", "-Xlint:rawtypes", "-Werror"];
    write(&w.0, "src/lib/api/A.java",
        "package api; public class A { public java.util.List raw; void f() { new aux.B(); } }");
    accepted(&w, "body-only", &implicit);
    write(&w.0, "src/lib/api/A.java", "package api; public class A { void f() { int ; } }");
    rejected(&w, "syntax", &implicit);
}

#[test]
fn implicit_modules_respect_added_reads_and_current_descriptors() {
    let w = Workspace::new("implicit-reads");
    write(&w.0, "src/app/module-info.java", "module app {}");
    write(&w.0, "src/app/p/T.java", "package p; public class T { api.A a; }");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A {}");
    accepted(&w, "edge", &[
        "--module-source-path", "src", "--add-modules", "lib", "--add-reads", "app=lib", "-m", "app",
    ]);
    write(&w.0, "src/app/module-info.java", "module app { requires lib; }");
    let args = ["--module-source-path", "src", "src/app/p/T.java"];
    accepted(&w, "incremental", &args);
    write(&w.0, "src/app/module-info.java", "module app { bad; }");
    fs::File::open(w.0.join("src/app/module-info.java")).unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    accepted(&w, "incremental", &args);
}

#[test]
fn current_descriptors_order_explicit_sources_before_their_readers() {
    let w = Workspace::new("module-current-deps");
    write(&w.0, "src/app/module-info.java", "module app { requires lib; }");
    write(&w.0, "src/app/p/T.java", "package p; public class T { api.A a; }");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/lib/api/A.java", "package api; public class A { public int old(){return 1;} }");
    accepted(&w, "mixed", &["--module-source-path", "src", "-m", "app,lib"]);
    write(&w.0, "src/lib/api/A.java", "package api; public class A { public int fresh(){return 2;} }");
    let args = ["--module-source-path", "src", "src/app/p/T.java", "src/lib/api/A.java"];
    write(&w.0, "src/app/p/T.java", "package p; public class T { int f(api.A a){return a.fresh();} }");
    accepted(&w, "mixed", &args);
    write(&w.0, "src/app/p/T.java", "package p; public class T { int f(api.A a){return a.old();} }");
    rejected(&w, "mixed", &args);
}

#[test]
fn reopening_a_source_module_keeps_only_its_final_diagnostics_and_headers() {
    let w = Workspace::new("module-cyclic-reads");
    write(&w.0, "src/app/module-info.java", "module app { requires lib; requires other; }");
    write(&w.0, "src/app/p/T.java", "package p; public class T { api.A a; pkg.C c; }");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/other/module-info.java", "module other { exports pkg; }");
    write(&w.0, "src/lib/api/A.java",
        "package api; public class A { public native int a(); void f(){new pkg.D();} }");
    write(&w.0, "src/lib/api/B.java", "package api; public class B { public native int b(); }");
    write(&w.0, "src/other/pkg/C.java",
        "package pkg; public class C { java.util.List raw; public native int c(); void g(){new api.B();} }");
    write(&w.0, "src/other/pkg/D.java", "package pkg; public class D { public native int d(); }");
    accepted(&w, "cycle", &[
        "--module-source-path", "src", "-m", "app", "-h", "headers", "-Xlint:rawtypes",
        "--add-reads", "lib=other", "--add-reads", "other=lib",
    ]);
}

#[test]
fn a_pending_dependency_can_be_needed_by_another_implicit_signature() {
    let w = Workspace::new("shared-dependency");
    write(&w.0, "src/app/module-info.java", "module app { requires aux; requires lib; }");
    write(&w.0, "src/app/p/T.java", "package p; public class T { aux.B b; api.A a; }");
    write(&w.0, "src/lib/module-info.java", "module lib { requires aux; exports api; }");
    write(&w.0, "src/lib/api/A.java",
        "package api; public class A { aux.D d; void f() { class L { class Nested {} } } }");
    write(&w.0, "src/aux/module-info.java", "module aux { exports aux; }");
    write(&w.0, "src/aux/aux/B.java", "package aux; public class B {}");
    write(&w.0, "src/aux/aux/D.java", "package aux; public class D { private hidden.X x; }");
    write(&w.0, "src/aux/hidden/X.java", "package hidden; public class X {}");
    accepted(&w, "shared", &["--module-source-path", "src", "-m", "app"]);
    write(&w.0, "src/lib/api/A.java",
        "package api; public class A { final Object x = new aux.D(); }");
    write(&w.0, "src/aux/aux/D.java", "package aux; public class D { Missing x; }");
    accepted(&w, "initializer", &["--module-source-path", "src", "-m", "app", "-implicit:none"]);
}

#[test]
fn inaccessible_overloads_explain_the_missing_export() {
    let w = Workspace::new("inaccessible-overload-module");
    write(&w.0, "src/lib/module-info.java", "module lib { exports api; }");
    write(&w.0, "src/lib/api/Api.java", "package api; public class Api { public hidden.H h; }");
    write(&w.0, "src/lib/hidden/H.java", r#"package hidden;
        public class H {
            public int get() { return 0; }
            public int get(int n) { return n; }
        }"#);
    success(jdk("javac").current_dir(&w.0).args([
        "--module-source-path", "src", "-d", "mods", "-m", "lib",
    ]));
    let args = ["-p", "mods", "--add-modules", "lib", "T.java"];
    for (name, expr) in [
        ("value", "a.h"),
        ("call", "a.h.get()"),
        ("reference", "(java.util.function.IntSupplier) a.h::get"),
    ] {
        write(&w.0, "T.java", &format!("class T {{ Object f(api.Api a) {{ return {expr}; }} }}"));
        if name == "value" {
            accepted(&w, name, &args);
        } else {
            let output = rejected(&w, name, &args);
            assert!(output.contains("compiler.misc.not.def.access.not.exported.from.unnamed"));
        }
    }
}
#[test]

fn class_path_members_resolve_their_result_in_the_unnamed_module() {
    let w = Workspace::new("class-path-hidden-result");
    let export = "java.base/jdk.internal.misc=ALL-UNNAMED";
    write(&w.0, "Api.java", r#"public class Api {
        public jdk.internal.misc.Unsafe field;
        public jdk.internal.misc.Unsafe get() { return field; }
        public jdk.internal.misc.Unsafe[] array;
        public java.util.List<jdk.internal.misc.Unsafe> list;
        public int good;
    }"#);
    success(jdk("javac").current_dir(&w.0).args([
        "--add-exports", export, "-d", "lib", "Api.java",
    ]));
    for (name, expr) in [
        ("field", "a.field"),
        ("member", "a.field.pageSize()"),
        ("method", "a.get()"),
        ("array", "a.array.length"),
        ("reference", "(java.util.function.Supplier<Object>) a::get"),
        ("list-get", "a.list.get(0)"),
    ] {
        write(&w.0, "T.java", &format!("class T {{ Object f(Api a) {{ return {expr}; }} }}"));
        let output = rejected(&w, name, &["-cp", "lib", "T.java"]);
        assert!(output.contains("compiler.misc.class.file.not.found: jdk.internal.misc.Unsafe"));
    }
    accepted(&w, "exported", &["-cp", "lib", "--add-exports", export, "T.java"]);
    write(&w.0, "T.java", "class T { Object f(Api a) { return a.field.pageSize(); } }");
    accepted(&w, "legacy", &["-cp", "lib", "-source", "8", "-target", "8", "-Xlint:-options", "T.java"]);
    write(&w.0, "T.java", "class T { Object f(Api a) { return a.list; } }");
    accepted(&w, "unused", &["-cp", "lib", "T.java"]);
}

#[test]
fn class_path_exports_are_resolved_for_the_declaring_module() {
    let w = Workspace::new("class-path-member-export");
    write(&w.0, "src/base/module-info.java", "module base { exports api; }");
    write(&w.0, "src/base/hidden/H.java", "package hidden; public class H {}");
    write(&w.0, "src/base/api/Api.java", r#"package api;
        public class Api { public hidden.H h; public java.util.List<hidden.H> list; }"#);
    success(jdk("javac").current_dir(&w.0).args([
        "--module-source-path", "src", "-d", "mods", "-m", "base",
    ]));
    write(&w.0, "cp/Lib.java", r#"package cp;
        public class Lib {
            public hidden.H h;
            public static <T> T id(T value) { return value; }
            public static <T> java.util.List<T> list(T value) { return java.util.List.of(value); }
            public Box<String> box;
            public Box<hidden.H> hiddenBox;
            public static class Box<A> extends Base<A> {}
            public static class Base<A> {
                public <B> java.util.Map<A, B> pair(B value) { return null; }
                public <B> Pair<A, B> mix(B value) { return null; }
            }
            public static class Pair<K, V> extends Entries<V, K> {}
            public static class Entries<V, K> {
                public K key;
                public V value;
                public V getValue() { return value; }
            }
        }"#);
    success(jdk("javac").current_dir(&w.0).args(["-cp", "mods/base", "-d", "lib", "cp/Lib.java"]));
    write(&w.0, "client/module-info.java", "module client { requires base; }");
    write(&w.0, "client/p/T.java", "package p; class T { Object f(cp.Lib x) { return x.h; } }");
    let args = |export| [
        "-p", "mods", "-cp", "lib", "--add-reads", "client=ALL-UNNAMED",
        "--add-exports", export, "client/module-info.java", "client/p/T.java",
    ];
    accepted(&w, "unnamed", &args("base/hidden=ALL-UNNAMED"));
    rejected(&w, "client-only", &args("base/hidden=client"));

    // The actual type argument is from the named module even though the
    // generic method that passes it through is on the class path.
    write(&w.0, "T.java", r#"class T {
        Object f(api.Api a) { return cp.Lib.id(a.h); }
        Object g(api.Api a) { return cp.Lib.list(a.h).get(0); }
        Object h(api.Api a) { return cp.Lib.id(a.list).get(0); }
        Object i(api.Api a, cp.Lib lib) { var x = lib.box.pair(a.h); return x; }
        Object j(api.Api a, cp.Lib lib) { return lib.hiddenBox.mix(a.h).value; }
        Object k(api.Api a, cp.Lib lib) { return lib.hiddenBox.mix(a.h).getValue(); }
    }"#);
    let args = ["-p", "mods", "--add-modules", "base", "-cp", "lib", "T.java"];
    accepted(&w, "generic", &args);
    // Both arguments have the binary name hidden.H, but only the key
    // came from the class path. The inherited field swaps their order.
    write(&w.0, "T.java", r#"class T {
        Object f(api.Api a, cp.Lib lib) { return lib.hiddenBox.mix(a.h).key; }
    }"#);
    rejected(&w, "mixed", &args);
}

#[test]
fn class_path_type_arguments_are_resolved_when_the_expression_needs_them() {
    let w = Workspace::new("class-path-missing-argument");
    write(&w.0, "Missing.java", "public class Missing {}");
    write(&w.0, "Api.java", r#"import java.util.*;
        public class Api {
            public List<Missing> values;
            public List<List<Missing>[]> arrays;
            public List<? extends Missing> wildcard;
            public Box<Missing> box;
            public static class Box<A> {
                public A item;
                public A[] array;
                public List<A> items;
                public Box<A> next;
                public <B> Map.Entry<A, B> pair(B value) { return null; }
            }
        }"#);
    success(jdk("javac").current_dir(&w.0).args(["-d", "dep", "Missing.java"]));
    success(jdk("javac").current_dir(&w.0).args(["-cp", "dep", "-d", "lib", "Api.java"]));
    for (name, body) in [
        ("var", "var v = a.values; return v;"),
        ("wildcard", "var v = a.wildcard; return null;"),
        ("array", "return a.arrays == null;"),
        ("mixed", "return a.box.pair(1).getKey();"),
        ("field", "return a.box.item;"),
        ("field-chain", "return a.box.next.items.get(0);"),
        ("reference", "return (Runnable) a.values::clear;"),
        ("field-reference", "return (Runnable) (a.box.item)::toString;"),
        ("chained", "var v = a.values.iterator(); return v;"),
        ("argument", "return java.util.List.copyOf(a.values);"),
        ("left", "return b ? a.values : null;"),
        ("right", "return b ? null : a.values;"),
        ("comparison", "return a.values == null;"),
        ("concat-left", "return a.values + \"\";"),
        ("concat-right", "return \"\" + a.values;"),
    ] {
        write(&w.0, "T.java", &format!("class T {{ Object f(Api a, boolean b) {{ {body} }} }}"));
        let output = rejected(&w, name, &["-cp", "lib", "T.java"]);
        assert!(output.contains("compiler.misc.class.file.not.found: Missing"));
    }
    write(&w.0, "T.java", r#"class T {
        Object get(Api a) { return a.values; }
        Object field(Api a) { return a.box.items; }
        Object array(Api a) { return a.box.array; }
        Runnable reference(Api a) { return a.wildcard::clear; }
        boolean check(Api a) { return a.wildcard == null; }
        Object value(Api a) { return a.box.pair(1).getValue(); }
        long size(Api a) { return a.values.stream().count(); }
    }"#);
    accepted(&w, "unused", &["-cp", "lib", "T.java"]);
}

#[test]
fn current_module_descriptor_preserves_classes_before_a_body_error() {
    let w = Workspace::new("current-module-partial-output");
    write(&w.0, "src/app/module-info.java", "module app {}");
    write(&w.0, "src/app/p/Good.java", "package p; class Good {}");
    write(&w.0, "src/app/p/Bad.java", "package p; class Bad { void f(){ broken(); } }");
    write(&w.0, "src/lib/module-info.java", "module lib {}");
    write(&w.0, "src/lib/q/First.java", "package q; class First {}");
    for (name, earlier) in [("solo", &[][..]), ("batch", &["src/lib/q/First.java"][..])] {
        accepted(&w, name, &["--module-source-path", "src", "src/app/module-info.java"]);
        let mut args = vec!["--module-source-path", "src"];
        args.extend(earlier);
        args.extend(["src/app/p/Good.java", "src/app/p/Bad.java"]);
        rejected(&w, name, &args);
        assert!(w.0.join(format!("{name}-ravac/app/p/Good.class")).is_file());
    }
}

#[test]
fn missing_local_type_preserves_earlier_classes_and_native_headers() {
    let w = Workspace::new("module-missing-local");
    write(&w.0, "src/aux/module-info.java", "module aux {}");
    write(&w.0, "src/aux/p/D.java",
        "package p; class D { native int d(); Object f(){class L{} return new L();} }");
    write(&w.0, "src/aux/p/B.java", "package p; class B { void bad(){ Missing x; } }");
    for (tool, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
        let out = w.0.join(tool);
        let result = compiler.current_dir(&w.0)
            .args(["--module-source-path", "src", "-XDrawDiagnostics", "-d"]).arg(&out)
            .arg("-h").arg(out.join("headers"))
            .args(["src/aux/p/D.java", "src/aux/p/B.java"]).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        let mut files = walk(&out);
        files.sort();
        assert_eq!(files, ["aux/module-info.class", "aux/p/D$1L.class", "aux/p/D.class", "headers/aux/p_D.h"]);
    }
}

#[test]
fn extra_module_declarations_suppress_warning_keys() {
    let w = Workspace::new("extra-module-warning-keys");
    write(&w.0, "a/module-info.java", "module app { exports p to unknown; }");
    write(&w.0, "b/module-info.java", "module lib {}");
    rejected(
        &w,
        "suppressed",
        &[
            "-proc:none",
            "-XDexpectKeys=compiler.warn.module.not.found",
            "a/module-info.java",
            "b/module-info.java",
        ],
    );
}

#[test]
fn implicit_module_name_warnings_share_the_readers_warning_budget() {
    let w = Workspace::new("implicit-module-warnings");
    write(&w.0, "src/old1/module-info.java", "@Deprecated module old1 {}");
    write(&w.0, "src/app2/module-info.java", "module app2 { requires old1; }");
    let check = |label: &str, flags: &[&str]| {
        let args = [&["--module-source-path", "src", "-m", "app2"][..], flags].concat();
        compare(&w, label, &args)
    };
    let (ok, raw) = check("strict", &["-Werror"]);
    assert!(!ok);
    assert!(raw.contains("2 warnings"));
    let (ok, raw) = check("limited", &["-Xmaxwarns", "1", "-Xlint:deprecation"]);
    assert!(ok && raw.contains("poor.choice.for.module.name: old1"));
    let (_, raw) = check("no-implicit", &["-implicit:none"]);
    assert!(!raw.contains("poor.choice.for.module.name: old1"));

    write(&w.0, "src/old1/module-info.java", r#"@SuppressWarnings("module") module old1 {}"#);
    let (ok, raw) = check("suppressed", &[]);
    assert!(ok && !raw.contains("poor.choice.for.module.name: old1"));

    write(&w.0, "src/old1/module-info.java", "@Deprecated module old1 {}");
    write(&w.0, "src/lib3/module-info.java", "module lib3 { requires old1; }");
    write(&w.0, "src/app2/module-info.java", "module app2 { requires lib3; }");
    let (ok, raw) = check("chain", &["-Xlint:deprecation", "-Xmaxwarns", "1"]);
    assert!(ok && raw.contains("compiler.note.deprecated.filename"));
}

// Elasticsearch supplies replacements for preview classes of java.base in a patch JAR.
#[test]
fn binary_patch_precedes_platform_classes_and_release_signatures() {
    let w = Workspace::new("patch-platform");
    write(
        &w.0,
        "src/java/util/Random.java",
        "package java.util; public class Random { public static final String PATCH = \"yes\"; }",
    );
    success(jdk("javac").current_dir(&w.0).args([
        "--patch-module", "java.base=src", "-d", "classes", "src/java/util/Random.java",
    ]));
    success(jdk("jar").current_dir(&w.0).args(["cf", "patch.jar", "-C", "classes", "."]));
    write(&w.0, "client/module-info.java", "module client {}");
    write(
        &w.0,
        "client/demo/Use.java",
        "package demo; class Use { String value = java.util.Random.PATCH; }",
    );
    accepted(&w, "runtime", &["--patch-module", "java.base=classes", "client/demo/Use.java"]);
    accepted(&w, "signatures", &[
        "--release", "17", "--patch-module", "java.base=patch.jar",
        "client/module-info.java", "client/demo/Use.java",
    ]);
    // A named module puts -d on the search path, but not ahead of the first patch.
    write(&w.0, "src/java/util/Random.java", "package java.util; public class Random {}");
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(jdk("javac").current_dir(&w.0).args([
            "--patch-module", "java.base=src", "-d", out, "src/java/util/Random.java",
        ]));
        let mut patches = std::ffi::OsString::from("java.base=");
        patches.push(std::env::join_paths(["patch.jar", out]).unwrap());
        success(compiler.current_dir(&w.0)
            .args(["-d", out, "--patch-module"])
            .arg(patches)
            .args(["client/module-info.java", "client/demo/Use.java"]));
    }
}

#[test]
fn patching_a_platform_class_does_not_export_its_package() {
    let w = Workspace::new("patch-hidden");
    write(
        &w.0,
        "src/jdk/internal/misc/Unsafe.java",
        "package jdk.internal.misc; public class Unsafe { public static final int PATCH = 1; }",
    );
    success(jdk("javac").current_dir(&w.0).args([
        "--patch-module", "java.base=src", "-d", "classes", "src/jdk/internal/misc/Unsafe.java",
    ]));
    write(&w.0, "Use.java", "class Use { int i = jdk.internal.misc.Unsafe.PATCH; }");
    rejected(&w, "hidden", &["--patch-module", "java.base=classes", "Use.java"]);
    accepted(&w, "exported", &[
        "--patch-module", "java.base=classes",
        "--add-exports", "java.base/jdk.internal.misc=ALL-UNNAMED", "Use.java",
    ]);
}

// Jackson's tests supply their own descriptor and patch it with the main sources.
// Maven also puts the compiled production module on the module path.
#[test]
fn source_module_shadows_its_binary_when_loading_implicit_patch_sources() {
    let w = Workspace::new("source-shadows-module");
    write(&w.0, "src/module-info.java", "module client { exports p; }");
    write(&w.0, "src/p/A.java", "package p; public class A { public B b; }");
    write(&w.0, "src/p/B.java", "package p; public class B {}");
    success(jdk("javac").current_dir(&w.0).args([
        "-d", "compiled", "src/module-info.java", "src/p/A.java", "src/p/B.java",
    ]));
    write(&w.0, "tests/module-info.java", "module client { opens p; }");
    write(&w.0, "tests/q/T.java", "package q; class T { p.A a; }");
    accepted(&w, "implicit", &[
        "-p", "compiled", "--patch-module", "client=src", "-sourcepath", "tests",
        "tests/module-info.java", "tests/q/T.java",
    ]);
}

#[test]
fn patch_source_precedes_newer_class_in_original_module() {
    let w = Workspace::new("source-patch-priority");
    write(&w.0, "src/module-info.java", "module client { exports p; }");
    write(&w.0, "src/p/A.java", "package p; public class A { public static final int N = 1; }");
    write(&w.0, "patch/p/A.java", "package p; public class A { public static final int N = 2; }");
    write(&w.0, "patch/q/T.java", "package q; class T { static final int N = p.A.N; }");
    success(jdk("javac").current_dir(&w.0).args([
        "-d", "compiled", "src/module-info.java", "src/p/A.java",
    ]));
    for (mut compiler, out) in [(jdk("javac"), "reference"), (ravac(), "ours")] {
        success(compiler.current_dir(&w.0).args([
            "-p", "compiled", "--patch-module", "client=patch", "-d", out, "patch/q/T.java",
        ]));
        let result = success(jdk("javap").current_dir(&w.0).args(["-constants", "-classpath", out, "q.T"]));
        let listing = String::from_utf8(result.stdout).unwrap();
        assert!(listing.contains("N = 2;"), "{listing}");
    }
    write(&w.0, "patch/java/util/Random.java", "package java.util; public class Random { public static final int N = 2; }");
    // A patch for client cannot replace a class from a package exported by java.base.
    write(&w.0, "patch/q/V.java", "package q; class V { int n = new java.util.Random().nextInt(); }");
    accepted(&w, "foreign", &[
        "-p", "compiled", "--patch-module", "client=patch", "patch/q/V.java",
    ]);
    write(&w.0, "patch/q/U.java", "package q; class U { int n = java.util.Random.N; }");
    accepted(&w, "system", &["--patch-module", "java.base=patch", "patch/q/U.java"]);
    accepted(&w, "signatures", &["--release", "17", "--patch-module", "java.base=patch", "patch/q/U.java"]);
}

#[test]
fn reading_the_unnamed_module_reaches_only_resolved_modules() {
    let w = Workspace::new("unnamed-transitive-reads");
    write(&w.0, "src/client/module-info.java", "module client { requires support; }");
    write(&w.0, "src/support/module-info.java", "module support { requires static java.xml; }");
    success(jdk("javac").current_dir(&w.0).args([
        "--module-source-path", "src", "-d", "mods", "-m", "client,support",
    ]));
    write(&w.0, "patch/p/C.java", "package p; import javax.xml.XMLConstants; class C {}");
    let mut args = vec!["-p", "mods", "--patch-module", "client=patch", "patch/p/C.java"];
    invisible(&w, &args, "package javax.xml is not visible");
    args.extend(["--add-reads", "client=ALL-UNNAMED"]);
    accepted(&w, "resolved", &args);
    write(&w.0, "patch/p/C.java", "package p; import java.sql.Driver; class C {}");
    invisible(&w, &args, "package java.sql is not visible");
    args.extend(["--add-modules", "java.sql"]);
    accepted(&w, "extra-root", &args);
}

#[test]
fn a_binary_patch_rejects_split_packages_from_additional_reads() {
    let w = Workspace::new("patch-read-clash");
    write(&w.0, "src/client/module-info.java", "module client { requires support; }");
    write(&w.0, "src/support/module-info.java", "module support { requires base; }");
    for name in ["base", "extra"] {
        write(&w.0, &format!("src/{name}/module-info.java"),
            &format!("module {name} {{ exports visible; }}"));
        write(&w.0, &format!("src/{name}/visible/Bean.java"), "package visible; public class Bean {}");
    }
    write(&w.0, "src/hidden/module-info.java", "module hidden {}");
    write(&w.0, "src/hidden/visible/Bean.java", "package visible; public class Bean {}");
    success(jdk("javac").current_dir(&w.0).args([
        "--module-source-path", "src", "-d", "mods", "-m", "client,support,base,extra,hidden",
    ]));
    write(&w.0, "patch/p/C.java", "package p; public class C { visible.Bean b; }");
    for reads in ["client=ALL-UNNAMED", "client=base,extra"] {
        invisible(&w, &[
            "-p", "mods", "--patch-module", "client=patch", "--add-modules", "extra",
            "--add-reads", reads, "patch/p/C.java",
        ], "module client reads package visible from both");
    }
    for (target, reader) in [
        ("client", "module client"),
        ("ALL-UNNAMED", "the unnamed module"),
    ] {
        invisible(&w, &[
            "-p", "mods", "--patch-module", "client=patch", "--add-modules", "hidden",
            "--add-reads", "client=ALL-UNNAMED", "--add-exports",
            &format!("hidden/visible={target}"), "patch/p/C.java",
        ], &format!("{reader} reads package visible from both"));
    }
}

#[test]
fn implicit_sources_in_module_bodies_preserve_lookup_and_completion_order() {
    let w = Workspace::new("module-body-discovery");
    write(&w.0, "src/module-info.java", "module m { exports p; }");
    write(&w.0, "src/p/First.java", "package p; class First { int x = A.FIELD; }");
    write(&w.0, "src/p/B.java", "package p; class B { static int x() { return 1; } }");
    write(&w.0, "src/q/Shadow.java", r#"package q;
public class Shadow {
    public static final Shadow B = new Shadow();
    public int x() { return 4; }
}"#);
    let mut sources = vec!["src/module-info.java".to_owned()];
    for i in 0..6 {
        let path = format!("src/p/P{i}.java");
        write(&w.0, &path, &format!("package p; class P{i} {{}}"));
        sources.push(path);
    }
    sources.extend(["src/q/Shadow.java", "src/p/First.java", "src/p/Second.java"].map(String::from));
    for auxiliary in [false, true] {
        let shadow = if auxiliary { "class Shadow {}" } else { "" };
        write(&w.0, "src/p/A.java", &format!(
            "package p; class A {{ static int FIELD = C.x(); }} {shadow}"
        ));
        let second = if auxiliary {
            // The new p.Shadow hides q.Shadow, so B becomes a class instead of a field.
            "package p; import q.*; class Second { int f() {
                return new Shadow() { int get() { return B.x(); } }.get();
            }}"
        } else {
            // Both files need A. Only First grows the pending source queue.
            "package p; class Second {
                Second go(int i) { return this; }
                Second test() { return new Second().go(A.FIELD).go(B.x()); }
            }"
        };
        write(&w.0, "src/p/Second.java", second);
        for duplicate in [false, true] {
            let extra = if duplicate { "class B { static int x() { return 3; } }" } else { "" };
            write(&w.0, "src/p/C.java", &format!(
                "package p; class C {{ static int x() {{ return 2; }} }} {extra}"
            ));
            for (name, mut compiler) in [("jdk", jdk("javac")), ("rust", ravac())] {
                let out = format!("{name}-{auxiliary}-{duplicate}");
                let result = compiler.current_dir(&w.0)
                    .env("RAVAC_JOBS", "1").env("RAVAC_JOBS_STATS", "1")
                    .args(["--source-path", "src", "-d", &out]).args(&sources)
                    .output().unwrap();
                let log = String::from_utf8_lossy(&result.stderr);
                assert_eq!(result.status.code(), Some(i32::from(duplicate)), "{out}: {log}");
                if duplicate {
                    assert!(log.contains("duplicate class: p.B"), "{out}: {log}");
                } else {
                    for file in ["First", "Second", "A", "B", "C", "P0"] {
                        assert!(w.0.join(format!("{out}/p/{file}.class")).is_file(), "{out}: {log}");
                    }
                    if !auxiliary && name == "rust" {
                        assert!(log.contains("checking implicit source dependencies"), "{log}");
                    }
                }
            }
        }
    }
}

#[test]
fn module_header_restarts_still_complete_implicit_method_bodies() {
    let w = Workspace::new("module-header-restarts");
    write(&w.0, "src/module-info.java", "module m { exports p; }");
    write(&w.0, "src/p/Main.java", r#"package p;
public class Main extends A {
    public static void main(String[] args) { System.out.println(new Main().go()); }
}"#);
    write(&w.0, "src/p/A.java", "package p; class A extends B { int go() { return Body.n(); } }");
    write(&w.0, "src/p/B.java", "package p; class B extends C {}");
    write(&w.0, "src/p/C.java", "package p; class C extends D {}");
    write(&w.0, "src/p/D.java", "package p; class D {}");
    write(&w.0, "src/p/Body.java", "package p; class Body { static int n() { return 42; } }");
    for (out, mut compiler) in [("jdk", jdk("javac")), ("rust", ravac())] {
        let result = success(compiler.current_dir(&w.0)
            .env("RAVAC_JOBS_STATS", "1")
            .args(["--source-path", "src", "-d", out, "src/module-info.java", "src/p/Main.java"]));
        if out == "rust" {
            let log = String::from_utf8_lossy(&result.stderr);
            assert!(log.contains("parsing new implicit sources"), "{log}");
        }
        let run = success(jdk("java").current_dir(&w.0).args(["-cp", out, "p.Main"]));
        assert_eq!(run.stdout, b"42\n");
    }
}

#[test]
fn clients_read_patch_sources_without_emitting_the_other_modules_classes() {
    let w = Workspace::new("implicit-patch-source");
    write(&w.0, "src/module-info.java", "module m { exports p; }");
    write(&w.0, "src/p/A.java", "package p; public class A { public static final int X = 1; }");
    success(jdk("javac").current_dir(&w.0).args([
        "-d", "mods/m", "src/module-info.java", "src/p/A.java",
    ]));
    write(&w.0, "patch/p/A.java", "package p; public class A { public static final int X = 2; }");
    write(&w.0, "other/p/A.java", "package p; public class A { public static final int X = 3; }");
    write(&w.0, "Main.java", "class Main { public static void main(String[] args) { System.out.print(p.A.X); } }");
    fs::create_dir_all(w.0.join("bin/p")).unwrap();
    fs::copy(w.0.join("mods/m/p/A.class"), w.0.join("bin/p/A.class")).unwrap();
    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    for name in ["bin/p/A.class", "patch/p/A.java"] {
        fs::OpenOptions::new().write(true).open(w.0.join(name)).unwrap()
            .set_modified(stamp).unwrap();
    }
    for (roots, flag, expected) in [
        (vec!["patch"], "-Xprefer:newer", b"2"),
        (vec!["patch", "bin"], "-Xprefer:newer", b"2"),
        (vec!["bin", "patch"], "-Xprefer:newer", b"1"),
        (vec!["bin"], "-Xprefer:source", b"1"),
    ] {
        let patch = format!("m={}", std::env::join_paths(roots).unwrap().to_str().unwrap());
        for mut compiler in [jdk("javac"), ravac()] {
            success(compiler.current_dir(&w.0).args([
                "-p", "mods", "--add-modules", "m", "--patch-module", &patch,
                "-sourcepath", "other", flag, "-d", "out", "Main.java",
            ]));
            assert!(!w.0.join("out/p/A.class").exists());
            let run = success(jdk("java").current_dir(&w.0).args(["-cp", "out", "Main"]));
            assert_eq!(run.stdout, expected, "{compiler:?}");
        }
    }
}

#[test]
fn implicit_patch_bodies_are_checked_with_their_own_module_reads() {
    let w = Workspace::new("implicit-patch-reads");
    write(&w.0, "src/module-info.java", "module m { exports p; }");
    write(&w.0, "src/p/Marker.java", "package p; public class Marker {}");
    write(&w.0, "src/internal/B.java", "package internal; public class B {}");
    success(jdk("javac").current_dir(&w.0).args([
        "-d", "mods/m", "src/module-info.java", "src/p/Marker.java", "src/internal/B.java",
    ]));
    write(&w.0, "client/q/C.java", "package q; public class C { public static final int X = 4; }");
    write(&w.0, "Main.java", "class Main { int x = p.A.X; }");
    for (members, valid) in [
        ("internal.B b; public static final int X = 2;", true),
        ("public static final int X = q.C.X;", false),
        ("public static final int X = 2; void broken() { missing(); }", false),
    ] {
        write(&w.0, "patch/p/A.java", &format!("package p; public class A {{ {members} }}"));
        for mut compiler in [jdk("javac"), ravac()] {
            let result = compiler.current_dir(&w.0).args([
                "-p", "mods", "--add-modules", "m", "--patch-module", "m=patch",
                "-sourcepath", "client", "-implicit:none", "-d", "out", "Main.java",
            ]).output().unwrap();
            assert_eq!(result.status.success(), valid, "{compiler:?}: {members}: {}",
                String::from_utf8_lossy(&result.stderr));
        }
    }
}

#[cfg(unix)]
#[test]
fn patch_compilations_keep_diagnostics_from_previous_sources() {
    let w = Workspace::new("patch-diagnostics");
    write(&w.0, "src/module-info.java", "module m { exports p; }");
    write(&w.0, "src/p/Marker.java", "package p; public class Marker {}");
    success(jdk("javac").current_dir(&w.0).args([
        "-d", "mods/m", "src/module-info.java", "src/p/Marker.java",
    ]));
    for name in ["A", "B"] {
        write(&w.0, &format!("patch/p/{name}.java"),
            &format!("package p; public class {name} {{ java.util.List raw; }}"));
    }
    write(&w.0, "Main.java", "class Main { p.A a; p.B b; }");
    for (mut compiler, log) in [(jdk("javac"), "javac.log"), (ravac(), "ravac.log")] {
        success(compiler.current_dir(&w.0).args([
            "-p", "mods", "--add-modules", "m", "--patch-module", "m=patch",
            "-Xlint:rawtypes", "-Xstdout", log, "-d", "out", "Main.java",
        ]));
        let text = fs::read_to_string(w.0.join(log)).unwrap();
        assert!(text.contains("A.java") && text.contains("B.java"), "{compiler:?}: {text}");
    }
}

#[test]
fn named_module_prefers_existing_output_for_implicit_dependencies() {
    use std::time::{Duration, SystemTime};

    for compiler in [|| jdk("javac"), ravac] {
        let w = Workspace::new("module-output-precedence");
        let root = &w.0;
        let value = "src/m/p/Value.java";
        write(root, "src/m/module-info.java", "module m { exports p; }");
        write(root, value, "package p; public class Value { public static final int X = 1; }");
        write(root, "src/m/p/Main.java", r#"package p;
            public class Main {
                public static void main(String[] args) { System.out.print(Value.X); }
            }"#);
        let options = ["--module-source-path", "src", "-d", "out"];
        success(jdk("javac").current_dir(root).args(options).args(["-m", "m"]));
        write(root, value, "package p; public class Value { public static final int X = 2; }");
        let stamp = |file: &str, seconds| {
            fs::OpenOptions::new().write(true).open(root.join(file)).unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
        };
        stamp("out/m/p/Value.class", 1_600_000_000);
        stamp(value, 1_600_000_060);
        let run = || success(jdk("java").current_dir(root).args(["-p", "out", "-m", "m/p.Main"])).stdout;
        success(compiler().current_dir(root).args(options).args(["-Xprefer:source", "src/m/p/Main.java"]));
        assert_eq!(run(), b"1");

        // Without -d, a binary in the working directory is not module output,
        // even when it is newer than the source.
        fs::create_dir(root.join("p")).unwrap();
        fs::copy(root.join("out/m/p/Value.class"), root.join("p/Value.class")).unwrap();
        stamp("p/Value.class", 1_600_000_120);
        success(compiler().current_dir(root).args(["-sourcepath", "src/m", "src/m/p/Main.java"]));
        let output = success(jdk("java").current_dir(root).args(["-cp", "src/m", "p.Main"]));
        assert_eq!(output.stdout, b"2");

        // -m selects the newer sources explicitly, including Value.
        stamp("out/m/p/Main.class", 1_600_000_000);
        stamp("src/m/p/Main.java", 1_600_000_060);
        success(compiler().current_dir(root).args(options).args(["-m", "m"]));
        assert_eq!(run(), b"2");
    }
}

#[test]
fn working_directory_descriptor_does_not_hide_class_path_without_output_option() {
    let w = Workspace::new("module-working-directory");
    write(&w.0, "src/module-info.java", "module m { exports p; }");
    write(&w.0, "src/p/A.java", "package p; public class A {}");
    write(&w.0, "client/Main.java", "class Main { p.A field; }");
    success(jdk("javac").current_dir(&w.0).args(["-d", ".", "src/module-info.java", "src/p/A.java"]));
    for mut compiler in [jdk("javac"), ravac()] {
        success(compiler.current_dir(&w.0).args(["-cp", ".", "client/Main.java"]));
    }
}

#[test]
fn a_module_under_compilation_searches_patch_sources_and_binaries_before_ordinary_sources() {
    let w = Workspace::new("patch-source-module");
    let root = &w.0;
    write(root, "src/m/module-info.java", "module m { exports p; }");
    write(root, "src/m/p/Main.java",
        "package p; public class Main { public static void main(String[] a) { System.out.print(A.X); } }");
    for (dir, value) in [("src/m", 1), ("patch", 2), ("binary", 3)] {
        write(root, &format!("{dir}/p/A.java"),
            &format!("package p; public class A {{ public static final int X = {value}; }}"));
    }
    success(jdk("javac").current_dir(root).args(["-d", "bin", "binary/p/A.java"]));
    for compiler in [|| jdk("javac"), ravac] {
        for (options, patch, dest, expected) in [
            (vec!["--module-source-path", "src"], "m=patch", "multi", b"2"),
            (vec!["-sourcepath", "src/m"], "m=bin", "single/m", b"3"),
            (vec!["src/m/module-info.java"], "m=patch", "direct/m", b"2"),
        ] {
            let mut command = compiler();
            let out = if dest == "multi" { "multi/m" } else { dest };
            success(command.current_dir(root).args(options).args([
                "--patch-module", patch, "-Xprefer:source", "-d", dest, "src/m/p/Main.java",
            ]));
            let result = success(jdk("java").current_dir(root).args(["-cp", out, "p.Main"]));
            assert_eq!(result.stdout, expected, "{command:?}");
            fs::remove_dir_all(root.join(dest)).unwrap();
        }
    }
}

#[test]
fn patch_source_competes_with_existing_module_output_by_timestamp() {
    for compiler in [|| jdk("javac"), ravac] {
        let w = Workspace::new("module-output-patch");
        let root = &w.0;
        write(root, "src/module-info.java", "module m { exports p; }");
        write(root, "src/p/Main.java",
            "package p; public class Main { public static void main(String[] a) { System.out.print(A.X); } }");
        write(root, "src/p/A.java", "package p; public class A { public static final int X = 1; }");
        write(root, "patch/p/A.java", "package p; public class A { public static final int X = 2; }");
        success(jdk("javac").current_dir(root).args(["-d", "out", "src/module-info.java", "src/p/A.java"]));
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        fs::OpenOptions::new().write(true).open(root.join("patch/p/A.java")).unwrap()
            .set_modified(old).unwrap();
        for (flag, expected) in [("-Xprefer:newer", b"1"), ("-Xprefer:source", b"2")] {
            success(compiler().current_dir(root).args([
                "-sourcepath", "src", "--patch-module", "m=patch", flag, "-d", "out", "src/p/Main.java",
            ]));
            let result = success(jdk("java").current_dir(root).args(["-cp", "out", "p.Main"]));
            assert_eq!(result.stdout, expected);
        }
    }
}

#[test]
fn a_patch_jar_source_is_not_in_a_module_source_directory() {
    let w = Workspace::new("patch-source-archive");
    write(&w.0, "src/m/module-info.java", "module m { exports p; }");
    write(&w.0, "src/m/p/Main.java", "package p; public class Main { A field; }");
    write(&w.0, "patch/p/A.java", "package p; public class A {}");
    success(jdk("jar").current_dir(&w.0).args(["cf", "patch.jar", "-C", "patch", "."]));
    for mut compiler in [jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).args([
            "-XDrawDiagnostics", "--module-source-path", "src", "--patch-module", "m=patch.jar",
            "-d", "out", "src/m/p/Main.java",
        ]).output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("A.java:1:1: compiler.err.not.in.module.on.module.source.path"), "{stderr}");
    }
}

#[test]
fn explicit_patch_inputs_belong_to_their_module_on_the_module_source_path() {
    let w = Workspace::new("explicit-module-patch");
    write(&w.0, "src/m/module-info.java", "module m { exports p; }");
    write(&w.0, "src/n/module-info.java", "module n {}");
    write(&w.0, "src/m/p/Main.java",
        "package p; public class Main { public static void main(String[] a) { System.out.print(A.X); } }");
    write(&w.0, "src/m/p/A.java", "package p; public class A { public static final int X = 1; }");
    write(&w.0, "patch/p/A.java", "package p; public class A { public static final int X = 2; }");
    accepted(&w, "explicit-patch", &[
        "--module-source-path", "src", "--patch-module", "m=patch", "src/m/p/Main.java", "patch/p/A.java",
    ]);
    let run = success(jdk("java").current_dir(&w.0)
        .args(["-p", "explicit-patch-ravac", "-m", "m/p.Main"]));
    assert_eq!(run.stdout, b"2");
    rejected(&w, "conflicting-patch", &[
        "--module-source-path", "src", "--patch-module", "n=src/m/p", "src/m/p/A.java",
    ]);
}

#[test]
fn explicit_patch_inputs_use_the_nearest_matching_root() {
    let w = Workspace::new("nested-patch-roots");
    write(&w.0, "src/m/module-info.java", "module m {}");
    write(&w.0, "src/n/module-info.java", "module n {}");
    write(&w.0, "patch/p/A.java", "package p; public class A {}");
    for (name, first, last) in [
        ("inner-first", "n=patch/p", "m=patch"),
        ("inner-last", "m=patch", "n=patch/p"),
        ("same", "m=patch", "n=patch"),
    ] {
        accepted(&w, name, &[
            "--module-source-path", "src", "--patch-module", first, "--patch-module", last, "patch/p/A.java",
        ]);
        assert!(w.0.join(format!("{name}-ravac/n/p/A.class")).is_file());
    }
    for mut compiler in [jdk("javac"), ravac()] {
        let output = compiler.current_dir(&w.0).args([
            "-XDrawDiagnostics", "--module-source-path", "src", "--patch-module", "n=src/m",
            "-d", "out", "src/m/module-info.java",
        ]).output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("compiler.err.file.patched.and.msp: n, m"), "{stderr}");
    }
}

#[test]
fn single_module_sources_must_be_in_an_input_or_generated_source_location() {
    let w = Workspace::new("module-source-location");
    write(&w.0, "src/module-info.java", "module m {}");
    write(&w.0, "other/q/B.java", "package q; public class B {}");
    rejected(&w, "outside", &["-sourcepath", "src", "other/q/B.java"]);
    accepted(&w, "inside", &["-sourcepath", "src", "--patch-module", "m=other", "other/q/B.java"]);
    accepted(&w, "generated", &["-sourcepath", "src", "-s", "other", "other/q/B.java"]);
    rejected(&w, "unrelated", &[
        "-sourcepath", "src", "--patch-module", "n=other", "other/q/B.java",
    ]);
}

#[cfg(unix)]
#[test]
fn linked_module_sources_are_located_by_their_target() {
    let w = Workspace::new("module-source-links");
    write(&w.0, "src/module-info.java", "module m {}");
    write(&w.0, "src/p/A.java", "package p; public class A {}");
    write(&w.0, "other/q/B.java", "package q; public class B {}");
    std::fs::create_dir_all(w.0.join("src/q")).unwrap();
    std::os::unix::fs::symlink(w.0.join("other/q/B.java"), w.0.join("src/q/B.java")).unwrap();
    std::os::unix::fs::symlink(w.0.join("src/p"), w.0.join("other/p")).unwrap();
    rejected(&w, "file", &["-sourcepath", "src", "src/p/A.java", "src/q/B.java"]);
    accepted(&w, "directory", &["-sourcepath", "src", "other/p/A.java"]);
}

#[test]
fn compiling_a_patch_requires_its_target_module() {
    let w = Workspace::new("patch-missing-module");
    write(&w.0, "patch/p/A.java", "package p; public class A {}");
    rejected(&w, "missing", &["--patch-module", "missing=patch", "patch/p/A.java"]);
}

#[test]
fn patched_siblings_supply_the_class_selected_in_their_own_build() {
    let w = Workspace::new("sibling-patch");
    let root = &w.0;
    write(root, "src/m/module-info.java", "module m { exports p; }");
    write(root, "src/n/module-info.java", "module n { requires m; }");
    write(root, "src/n/q/Main.java",
        "package q; public class Main { public static void main(String[] args) { System.out.print(p.A.X); } }");
    for (dir, value) in [("src/m", 1), ("patch", 2), ("binary", 3)] {
        write(root, &format!("{dir}/p/A.java"),
            &format!("package p; public class A {{ public static final int X = {value}; }}"));
    }
    success(jdk("javac").current_dir(root).args(["-d", "bin", "binary/p/A.java"]));
    for compiler in [|| jdk("javac"), ravac] {
        for (name, patch, explicit, expected) in [
            ("implicit", "m=patch", false, b"2"),
            ("explicit", "m=bin", true, b"1"),
        ] {
            let mut command = compiler();
            command.current_dir(root).args([
                "-d", name, "--module-source-path", "src", "--patch-module", patch, "src/n/q/Main.java",
            ]);
            if explicit {
                command.arg("src/m/p/A.java");
            }
            success(&mut command);
            let run = success(jdk("java").current_dir(root).args(["-p", name, "-m", "n/q.Main"]));
            assert_eq!(run.stdout, expected, "{command:?}");
            assert!(root.join(name).join("m/p/A.class").is_file());
            fs::remove_dir_all(root.join(name)).unwrap();
        }
    }
}

#[test]
fn a_later_client_can_request_another_type_from_an_already_compiled_module() {
    let w = Workspace::new("reopen-explicit-module");
    let root = &w.0;
    write(root, "src/m/module-info.java", "module m { exports p; }");
    write(root, "src/n/module-info.java", "module n { requires m; }");
    write(root, "src/m/p/First.java",
        "package p; public class First { public static int value() { return 2; } }");
    write(root, "src/m/p/Later.java",
        "package p; public class Later { public static final int X = 40; }");
    write(root, "src/n/q/Main.java",
        "package q; public class Main { public static void main(String[] a) { System.out.print(p.First.value() + p.Later.X); } }");
    for compiler in [|| jdk("javac"), ravac] {
        for (mode, emit) in [("-implicit:none", false), ("-implicit:class", true)] {
            let mut command = compiler();
            success(command.current_dir(root).env("RAVAC_JOBS", "4").env("RAVAC_DEFER", "1").args([
                "--module-source-path", "src", "-d", "out", mode,
                "src/m/module-info.java", "src/m/p/First.java", "src/n/module-info.java", "src/n/q/Main.java",
            ]));
            assert_eq!(root.join("out/m/p/Later.class").is_file(), emit);
            let run = success(jdk("java").current_dir(root).args(["-Xverify:all", "-p", "out", "-m", "n/q.Main"]));
            assert_eq!(run.stdout, b"42", "{command:?}");
            fs::remove_dir_all(root.join("out")).unwrap();
        }
    }
}

/// Writes module n, which uses module m, with three classes each. `body` goes in p/C1 and q/C1.
fn two_modules(root: &Path, body: [&str; 2]) -> Vec<String> {
    let mut files = vec![];
    for (module, package, requires, body) in
        [("m", "p", "", body[0]), ("n", "q", "requires m;", body[1])]
    {
        let file = format!("src/{module}/module-info.java");
        write(root, &file, &format!("module {module} {{ exports {package}; {requires} }}"));
        files.push(file);
        for i in 0..3 {
            let file = format!("src/{module}/{package}/C{i}.java");
            let body = if i == 1 { body } else { "" };
            write(root, &file, &format!("package {package}; public class C{i} {{ public native void f(); p.C{i} used; {body} }}"));
            files.push(file);
        }
    }
    files
}

#[test]
fn native_headers_of_several_modules_share_the_warning_count() {
    let w = Workspace::new("module-batch-counts");
    let stop = "void g() { Thread.currentThread().stop(); }";
    let files = two_modules(&w.0, [stop, stop]);
    for (compiler, jobs) in [(jdk("javac"), "1"), (ravac(), "1"), (ravac(), "3")] {
        let mut command = compiler;
        let out = success(command.current_dir(&w.0).env("RAVAC_JOBS", jobs)
            .args(["-h", "headers", "-d", "out", "--module-source-path", "src"]).args(&files));
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(stderr.matches("[removal]").count(), 2, "{command:?}\n{stderr}");
        assert!(stderr.ends_with("\n2 warnings\n"), "{command:?}\n{stderr}");
        assert!(w.0.join("headers/n/q_C1.h").is_file() || w.0.join("headers/q_C1.h").is_file());
        fs::remove_dir_all(w.0.join("headers")).unwrap();
        fs::remove_dir_all(w.0.join("out")).unwrap();
    }
}

#[test]
fn body_errors_with_several_modules_are_printed_once() {
    let w = Workspace::new("module-batch-errors");
    let files = two_modules(&w.0, ["int g() { return \"\"; }", ""]);
    for options in [&[][..], &["-Xlint:rawtypes"], &["-Xlint:classfile"], &["-Xlint:all"]] {
        for (mut command, jobs) in [(jdk("javac"), "1"), (ravac(), "1"), (ravac(), "3")] {
            let out = command.current_dir(&w.0).env("RAVAC_JOBS", jobs).args(options)
                .args(["-d", "out", "--module-source-path", "src"]).args(&files).output().unwrap();
            let stderr = String::from_utf8(out.stderr).unwrap();
            assert_eq!(out.status.code(), Some(1), "{command:?}\n{stderr}");
            assert_eq!(stderr.matches("incompatible types").count(), 1, "{command:?}\n{stderr}");
            assert!(stderr.contains("\n1 error\n"), "{command:?}\n{stderr}");
        }
    }
}

/// javac reports the diagnostics of all modules in one order, with one total and one -Werror.
#[test]
fn several_modules_share_totals_limits_and_notes() {
    let w = Workspace::new("module-batch-totals");
    let stop = "void s() { Thread.currentThread().stop(); }";
    let fall = "void c(int i) { switch (i) { case 1: i++; case 2: i++; } }";
    let two = "void s(int i) { Thread.currentThread().stop(); switch (i) { case 1: i++; case 2: i++; } }";
    let cases: [[&str; 2]; 5] = [
        [stop, two],
        [two, "int r() { return \"\"; }"],
        [fall, "void u() { int x; x++; }"],
        ["int r() { return \"\"; }", "Missing z;"],
        ["void u() { int x; x++; }", "int r( { }"],
    ];
    let options: [&[&str]; 9] = [
        &[],
        &["-Xlint:all"],
        &["-Xlint:all", "-Werror"],
        &["-Xlint:all", "-Werror", "-h", "headers"],
        &["-Xlint:all", "-h", "headers"],
        &["-Xlint:fallthrough", "-Xmaxerrs", "1"],
        &["-Xlint:all", "-Xmaxwarns", "2"],
        &["-Xlint:none"],
        &["-Werror", "-Xmaxwarns", "1"],
    ];
    for (case, bodies) in cases.into_iter().enumerate() {
        let root = w.0.join(case.to_string());
        let files = two_modules(&root, bodies);
        for options in options {
            let mut expected = None;
            for (mut command, jobs) in [(jdk("javac"), "1"), (ravac(), "1"), (ravac(), "3")] {
                let out = command.current_dir(&root).env("RAVAC_JOBS", jobs).args(options)
                    .args(["-d", "out", "--module-source-path", "src"]).args(&files).output().unwrap();
                let mut written = walk(&root.join("out"));
                written.sort();
                let _ = fs::remove_dir_all(root.join("out"));
                let result = (out.status.code(), String::from_utf8(out.stderr).unwrap(), written);
                match &expected {
                    None => expected = Some(result),
                    Some(expected) => assert_eq!(*expected, result, "{command:?}"),
                }
            }
        }
    }
}

/// The fatal error must get past the output both the module batch and the deferring round hold.
#[test]
fn deep_nesting_in_a_module_batch_is_reported() {
    let w = Workspace::new("module-batch-nesting");
    let body = format!("int g() {{ return {}1{}; }}", "(".repeat(200_000), ")".repeat(200_000));
    let files = two_modules(&w.0, [&body, ""]);
    let out = ravac().current_dir(&w.0).env("RAVAC_JOBS", "3")
        .args(["-d", "out", "--module-source-path", "src"]).args(&files).output().unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("nested too deeply"), "{stderr}");
}
