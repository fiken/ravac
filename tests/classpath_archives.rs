mod common;

use common::{Workspace, jdk, ravac, success};
use std::{fs, io::Write};
use zip::{ZipWriter, write::SimpleFileOptions};

#[test]
fn wildcard_and_manifest_entries_precede_later_class_path_entries() {
    let w = Workspace::new("classpath-expansion");
    for (dir, value) in [("first", 42), ("fallback", 99)] {
        fs::write(
            w.0.join("Lib.java"),
            format!("package p; public class Lib {{ public static final int X = {value}; }}"),
        )
        .unwrap();
        success(jdk("javac").current_dir(&w.0).args(["-d", dir, "Lib.java"]));
    }
    fs::create_dir(w.0.join("lib")).unwrap();
    let jar = |path: &str, name: &str, data: &[u8]| {
        let mut zip = ZipWriter::new(fs::File::create(w.0.join(path)).unwrap());
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
        zip.finish().unwrap();
    };
    jar(
        "lib/first jar.jar",
        "p/Lib.class",
        &fs::read(w.0.join("first/p/Lib.class")).unwrap(),
    );
    jar(
        "app.jar",
        "META-INF/MANIFEST.MF",
        b"Manifest-Version: 1.0\r\nClass-Path: lib/link.jar\r\n\r\n",
    );
    jar(
        "lib/link.jar",
        "META-INF/MANIFEST.MF",
        b"Manifest-Version: 1.0\r\nclass-path: ../app.jar first%20\r\n jar.jar\r\n\r\n",
    );
    fs::write(
        w.0.join("Main.java"),
        "class Main { public static void main(String[] args) { System.out.println(p.Lib.X); } }",
    )
    .unwrap();
    for paths in [
        ["lib/*", "fallback"],
        ["app.jar", "fallback"],
        ["fallback", "app.jar"],
    ] {
        let cp = std::env::join_paths(paths).unwrap();
        let compile =
            |mut compiler: std::process::Command, out: &str| {
                success(compiler.current_dir(&w.0).arg("-cp").arg(&cp).args([
                    "-d",
                    out,
                    "Main.java",
                ]));
                success(
                    jdk("java")
                        .current_dir(&w.0)
                        .args(["-Xverify:all", "-cp", out, "Main"]),
                )
                .stdout
            };
        assert_eq!(
            compile(ravac(), "ours"),
            compile(jdk("javac"), "reference"),
            "{cp:?}"
        );
    }
}

/// Archive lookups must give the same results without retaining the directory at open time,
/// including when forked children read it themselves (`RAVAC_JOBS`).
#[test]
fn archives_on_the_class_path_resolve_in_order_and_report_broken_files() {
    let w = Workspace::new("classpath-archives");
    for id in ["first", "second"] {
        fs::write(
            w.0.join("Choice.java"),
            format!(
                "package lib; public class Choice {{ public static final String ID = \"{id}\"; }}"
            ),
        )
        .unwrap();
        success(
            jdk("javac")
                .current_dir(&w.0)
                .args(["--release", "17", "-d", id, "Choice.java"]),
        );
    }
    fs::write(
        w.0.join("Extra.java"),
        "package only; public class Extra { public static final String ID = \"!\"; }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "17", "-d", "second", "Extra.java"]),
    );
    let class = |dir: &str, name: &str| fs::read(w.0.join(dir).join(name)).unwrap();
    let write = |name: &str, prefix: &[u8], members: &[(&str, Vec<u8>)]| {
        let mut zip = ZipWriter::new(std::io::Cursor::new(prefix.to_vec()));
        for (member, bytes) in members {
            zip.start_file(*member, SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        fs::write(w.0.join(name), zip.finish().unwrap().into_inner()).unwrap();
    };
    let choice = "lib/Choice.class";
    let extra = ("only/Extra.class", class("second", "only/Extra.class"));
    write("first.jar", b"", &[(choice, class("first", choice))]);
    write(
        "second.jar",
        b"",
        &[(choice, class("second", choice)), extra.clone()],
    );
    write(
        "prefixed.jar",
        b"#!/bin/sh\nexit 0\n",
        &[(choice, class("second", choice)), extra.clone()],
    );
    write(
        "sources.jar",
        b"",
        &[(
            "src/FromSource.java",
            b"package src; public class FromSource { public static final String ID = \"source\"; }"
                .to_vec(),
        )],
    );
    fs::write(w.0.join("empty.jar"), b"").unwrap();
    fs::write(w.0.join("garbage.jar"), b"not an archive\n".repeat(200)).unwrap();
    fs::write(
        w.0.join("Main.java"),
        "import lib.*; import only.*; class Main { public static void main(String[] a) { System.out.println(Choice.ID + Extra.ID); } }",
    )
    .unwrap();
    fs::write(
        w.0.join("Source.java"),
        "class Source { public static void main(String[] a) { System.out.println(src.FromSource.ID + lib.Choice.ID); } }",
    )
    .unwrap();
    for jobs in ["0", "3"] {
        for (cp, main, expected) in [
            ("first.jar:second.jar", "Main", "first!"),
            ("second.jar:first.jar", "Main", "second!"),
            ("first:second.jar", "Main", "first!"),
            ("second.jar:first", "Main", "second!"),
            ("prefixed.jar:first.jar", "Main", "second!"),
            ("first.jar:prefixed.jar", "Main", "first!"),
            ("first.jar:sources.jar", "Source", "sourcefirst"),
        ] {
            let out = format!("out-{jobs}-{}", cp.replace(':', "-"));
            success(
                ravac()
                    .current_dir(&w.0)
                    .env("RAVAC_JOBS", jobs)
                    .args(["-cp", cp, "-d", &out])
                    .arg(format!("{main}.java")),
            );
            let run = jdk("java")
                .current_dir(&w.0)
                .args(["-cp", &format!("{out}:{cp}"), main])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&run.stdout),
                format!("{expected}\n")
            );
        }
        for cp in [
            "empty.jar:first.jar:second.jar",
            "first.jar:garbage.jar:second.jar",
            "first.jar:second.jar:empty.jar",
        ] {
            let out = ravac()
                .current_dir(&w.0)
                .env("RAVAC_JOBS", jobs)
                .args(["-cp", cp, "-d", "broken", "Main.java"])
                .output()
                .unwrap();
            assert!(!out.status.success(), "{cp}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("invalid Zip archive: Could not find EOCD"),
                "{cp}: {stderr}"
            );
            assert!(!w.0.join("broken/Main.class").exists(), "{cp}");
        }
    }
}

#[test]
fn class_versions_follow_the_compiler_not_release() {
    let w = Workspace::new("class-versions");
    fs::write(w.0.join("Lib.java"), "public class Lib { public static int hi(){return 1;} }").unwrap();
    fs::write(w.0.join("T.java"), "class T { int f(){ return Lib.hi(); } }").unwrap();
    success(jdk("javac").current_dir(&w.0).args(["-d", "dep", "Lib.java"]));
    let lib = w.0.join("dep/Lib.class");
    let mut bytes = fs::read(&lib).unwrap();
    let max = u16::from(common::javac_major()) + 44;
    for (major, minor, options) in [
        (max, 0u16, &[][..]),
        (max + 1, 0, &[]),
        (max + 1, 0, &["-Werror"]),
        (max + 1, 0, &["-nowarn"]),
        (max + 1, u16::MAX, &[]),
        (max + 2, 0, &[]),
        (44, 0, &[]),
    ] {
        bytes[4..6].copy_from_slice(&minor.to_be_bytes());
        bytes[6..8].copy_from_slice(&major.to_be_bytes());
        fs::write(&lib, &bytes).unwrap();
        let run = |mut cmd: std::process::Command| {
            cmd.current_dir(&w.0)
                .args(["--release", "17", "-XDrawDiagnostics", "-cp", "dep", "T.java"])
                .args(options)
                .output()
                .unwrap()
        };
        let reference = run(jdk("javac"));
        let ours = run(ravac());
        assert_eq!(ours.status.code(), reference.status.code(), "{major}.{minor} {options:?}");
        assert_eq!(
            String::from_utf8_lossy(&ours.stderr),
            String::from_utf8_lossy(&reference.stderr),
            "{major}.{minor} {options:?}",
        );
    }
}
