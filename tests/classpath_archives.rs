mod common;

use common::{Workspace, jdk, ravac, success};
use std::{fs, io::Write};
use zip::{ZipWriter, write::SimpleFileOptions};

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
