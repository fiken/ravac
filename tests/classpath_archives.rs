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
            let compile = |mut compiler: std::process::Command| {
                let out = compiler
                    .current_dir(&w.0)
                    .env("RAVAC_JOBS", jobs)
                    .args(["-cp", cp, "-d", "broken", "Main.java"])
                    .output()
                    .unwrap();
                (out.status.code(), String::from_utf8(out.stderr).unwrap())
            };
            let ours = compile(ravac());
            assert_eq!(ours, compile(jdk("javac")), "{cp}");
            assert!(ours.1.starts_with("error: error reading "), "{cp}");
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

/// A zip entry whose headers say what the test wants, true or not.
#[derive(Clone, Default)]
struct Member {
    name: Vec<u8>,
    data: Vec<u8>,
    method: u16,
    flags: u16,
    crc: u32,
    size: u32,
    /// Extra field in the central directory.
    extra: Vec<u8>,
}

fn stored(name: &str, data: &[u8]) -> Member {
    let mut crc = flate2::Crc::new();
    crc.update(data);
    Member {
        name: name.into(),
        data: data.to_vec(),
        crc: crc.sum(),
        size: data.len() as u32,
        ..Member::default()
    }
}

/// A zip file without zip64 records, so the entry count in its end record wraps at 65536.
fn hand_written(members: &[Member]) -> Vec<u8> {
    fn put<const N: usize>(out: &mut Vec<u8>, values: impl IntoIterator<Item = [u8; N]>) {
        values.into_iter().for_each(|value| out.extend(value));
    }
    let (mut out, mut directory) = (vec![], vec![]);
    for member in members {
        let offset = out.len() as u32;
        let sizes = [member.crc, member.data.len() as u32, member.size].map(u32::to_le_bytes);
        let name = member.name.len() as u16;
        out.extend(b"PK\x03\x04");
        let fixed = [20, member.flags, member.method, 0, 0x21];
        put(&mut out, fixed.map(u16::to_le_bytes));
        put(&mut out, sizes);
        put(&mut out, [name, 0].map(u16::to_le_bytes));
        out.extend(&member.name);
        out.extend(&member.data);
        directory.extend(b"PK\x01\x02\x14\x00");
        put(&mut directory, fixed.map(u16::to_le_bytes));
        put(&mut directory, sizes);
        // Name, extra field and comment lengths, disk number, internal and external attributes.
        let lengths = [name, member.extra.len() as u16, 0, 0, 0, 0, 0];
        put(&mut directory, lengths.map(u16::to_le_bytes));
        directory.extend(offset.to_le_bytes());
        directory.extend(&member.name);
        directory.extend(&member.extra);
    }
    let count = members.len() as u16;
    let (size, offset) = (directory.len() as u32, out.len() as u32);
    out.extend(directory);
    out.extend(b"PK\x05\x06");
    put(&mut out, [0, 0, count, count].map(u16::to_le_bytes));
    put(&mut out, [size, offset].map(u32::to_le_bytes));
    out.extend([0, 0]);
    out
}

/// javac's zip readers walk the central directory by its size, ignore extra fields they do not
/// use and the CRC-32, and reject an archive for one unreadable entry.
#[test]
fn hand_written_archives_are_accepted_and_rejected_like_javac() {
    let w = Workspace::new("classpath-hand-written");
    fs::write(
        w.0.join("Choice.java"),
        "package lib; public class Choice { public static final String ID = \"odd\"; }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(&w.0)
            .args(["--release", "17", "-d", "classes", "Choice.java"]),
    );
    fs::write(
        w.0.join("Main.java"),
        "import lib.*; class Main { public static void main(String[] a) { System.out.println(Choice.ID); } }",
    )
    .unwrap();
    let choice = stored(
        "lib/Choice.class",
        &fs::read(w.0.join("classes/lib/Choice.class")).unwrap(),
    );
    let field = |tag: u16, data: &[u8]| {
        let mut extra = tag.to_le_bytes().to_vec();
        extra.extend((data.len() as u16).to_le_bytes());
        extra.extend(data);
        extra
    };
    let resource = stored("res/x.txt", b"hello");
    // An unrelated entry before the class.
    let beside = |other: Member| vec![other, choice.clone()];
    let with = |tag: u16, data: &[u8]| {
        beside(Member {
            extra: field(tag, data),
            ..resource.clone()
        })
    };
    let named = |name: &[u8], member: &Member| Member {
        name: name.into(),
        ..member.clone()
    };
    let mut many: Vec<_> = (0..70000)
        .map(|i| stored(&format!("res/n{i}.txt"), b""))
        .collect();
    many.push(choice.clone());
    let accepted = [
        ("many.jar", many),
        // Info-ZIP Unicode path with a stale name CRC-32.
        ("unicode-path.jar", with(0x7075, b"\x01\x01\0\0\0res/y.txt")),
        ("ntfs.jar", with(0x000a, b"abcd")),
        ("timestamp-1.jar", with(0x5455, b"\x03")),
        ("timestamp-9.jar", with(0x5455, b"\x01\x01\0\0\0\x02\0\0\0")),
        ("aes.jar", with(0x9901, b"\x02\0AE\x03\x08\0")),
        ("unknown.jar", with(0x1234, b"abcd")),
        (
            "crc.jar",
            beside(Member {
                crc: 1,
                ..resource.clone()
            }),
        ),
        (
            "class-crc.jar",
            vec![Member {
                crc: 1,
                ..choice.clone()
            }],
        ),
        (
            "class-size.jar",
            vec![Member {
                size: 3,
                ..choice.clone()
            }],
        ),
        ("slash.jar", vec![named(b"/lib/Choice.class", &choice)]),
        ("slashes.jar", vec![named(b"lib//Choice.class", &choice)]),
    ];
    for (jar, members) in &accepted {
        fs::write(w.0.join(jar), hand_written(members)).unwrap();
        let compile = |mut compiler: std::process::Command, out: &str| {
            let out = format!("{out}-{jar}");
            let args = ["-cp", jar, "-d", &out, "Main.java"];
            success(compiler.current_dir(&w.0).args(args));
            let run = success(jdk("java").current_dir(&w.0).args(["-cp", &out, "Main"]));
            String::from_utf8(run.stdout).unwrap()
        };
        assert_eq!(compile(jdk("javac"), "reference"), "odd\n", "{jar}");
        assert_eq!(compile(ravac(), "ours"), "odd\n", "{jar}");
    }

    let mut signature = hand_written(&beside(resource.clone()));
    let at = signature
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .unwrap();
    signature[at] = b'Q';
    let mut trailing = hand_written(&[choice.clone()]);
    trailing.push(0);
    let encrypted = Member {
        flags: 1,
        ..resource.clone()
    };
    let bzip2 = Member {
        method: 12,
        ..resource.clone()
    };
    let rejected = [
        ("encrypted.jar", hand_written(&beside(encrypted))),
        ("method.jar", hand_written(&beside(bzip2))),
        // A name that is not UTF-8.
        (
            "name.jar",
            hand_written(&beside(named(b"res/caf\xe9.txt", &resource))),
        ),
        ("signature.jar", signature),
    ];
    for (jar, bytes) in &rejected {
        fs::write(w.0.join(jar), bytes).unwrap();
        let cp = format!("many.jar:{jar}");
        for flags in [&[][..], &["-XDrawDiagnostics"][..]] {
            let compile = |mut compiler: std::process::Command| {
                let out = compiler
                    .current_dir(&w.0)
                    .args(flags)
                    .args(["-cp", &cp, "-d", "rejected", "Main.java"])
                    .output()
                    .unwrap();
                (out.status.code(), String::from_utf8(out.stderr).unwrap())
            };
            let ours = compile(ravac());
            assert_eq!(ours, compile(jdk("javac")), "{jar}");
            assert_eq!(ours.0, Some(2), "{jar}");
            assert!(ours.1.contains(jar), "{jar}: {}", ours.1);
        }
    }
    // zipfs requires the end record to end the file. javac then fails without naming a class.
    fs::write(w.0.join("trailing.jar"), trailing).unwrap();
    let out = ravac()
        .current_dir(&w.0)
        .args(["-cp", "trailing.jar", "-d", "rejected", "Main.java"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "error: error reading trailing.jar; zip END header not found\n"
    );
    assert!(
        !jdk("javac")
            .current_dir(&w.0)
            .args(["-cp", "trailing.jar", "-d", "rejected", "Main.java"])
            .output()
            .unwrap()
            .status
            .success()
    );

    // The entry being read: javac reports the class file and the exception.
    let mut deflater = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
    deflater.write_all(&choice.data).unwrap();
    let stream = deflater.finish().unwrap();
    let deflated = |data: &[u8]| Member {
        method: 8,
        data: data.to_vec(),
        ..choice.clone()
    };
    let unreadable = [
        ("truncated.jar", deflated(&stream[..stream.len() / 2])),
        ("corrupt.jar", deflated(&[0xff; 40])),
    ];
    for (jar, member) in unreadable {
        fs::write(w.0.join(jar), hand_written(&[member])).unwrap();
        let compile = |mut compiler: std::process::Command| {
            let out = compiler
                .current_dir(&w.0)
                .args(["-cp", jar, "-d", "unreadable", "Main.java"])
                .output()
                .unwrap();
            assert!(!out.status.success(), "{jar}");
            String::from_utf8(out.stderr).unwrap()
        };
        let reference = compile(jdk("javac"));
        let file = format!("{jar}(/lib/Choice.class)");
        let cause = reference
            .lines()
            .find_map(|line| line.trim().strip_prefix("unable to access file: "))
            .unwrap_or_else(|| panic!("{jar}: {reference}"));
        assert!(reference.contains(&file), "{jar}: {reference}");
        let ours = compile(ravac());
        assert!(
            ours.contains(&format!("{file}: unable to access file: {cause}")),
            "{jar}: {ours}"
        );
    }
}
