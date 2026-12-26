mod common;

use common::{Workspace, javac_major, jdk, ravac, success};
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
        "error: error reading trailing.jar; zip END header not found\n1 error\n"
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
        assert!(reference.contains(&file), "{jar}: {reference}");
        assert!(reference.contains("unable to access file: "), "{jar}: {reference}");
        assert_eq!(compile(ravac()), reference, "{jar}");
    }
}

/// Which class path archives javac reports, in which words, how often and with which exit code.
#[test]
fn broken_class_path_archives_are_reported_like_javac() {
    let w = Workspace::new("classpath-reported");
    fs::write(w.0.join("Main.java"), "class Main {}").unwrap();
    fs::create_dir(w.0.join("m")).unwrap();
    fs::write(w.0.join("m/module-info.java"), "module m {}").unwrap();
    let resource = stored("res/x.txt", b"hello");
    let field = |tag: u16, data: &[u8]| {
        let mut extra = tag.to_le_bytes().to_vec();
        extra.extend((data.len() as u16).to_le_bytes());
        extra.extend(data);
        extra
    };
    let zip64 = |blocks: &[&[u8]]| {
        hand_written(&[Member {
            size: u32::MAX,
            extra: blocks.iter().flat_map(|data| field(1, data)).collect(),
            ..resource.clone()
        }])
    };
    // Sets a length in the central header of the entry at `index`.
    let lengthened = |index: usize, at: usize, length: u16| {
        let mut bytes = hand_written(&[resource.clone(), stored("res/y.txt", b"")]);
        let headers = bytes.windows(4).enumerate();
        let header = headers.filter(|(_, w)| **w == *b"PK\x01\x02").nth(index);
        let at = header.unwrap().0 + at;
        bytes[at..at + 2].copy_from_slice(&length.to_le_bytes());
        bytes
    };
    let five = 5u64.to_le_bytes();
    let mut end_comment = hand_written(&[resource.clone()]);
    let comment = end_comment.len() - 2;
    end_comment[comment] = 30;
    end_comment.extend(b"a comment");
    let mut trailing = hand_written(&[resource.clone()]);
    trailing.push(0);
    let mut manifest = b"Manifest-Version: 1.0\r\n".to_vec();
    (0..1100).for_each(|i| manifest.extend(format!("X-{i:04}: {:50}\r\n", "v").bytes()));
    let manifest = Member {
        size: 66000,
        ..stored("META-INF/MANIFEST.MF", &manifest)
    };
    let encrypted = Member {
        flags: 1,
        ..resource.clone()
    };
    for (jar, bytes) in [
        ("zip64-twice.jar", zip64(&[&five, &five])),
        ("zip64-empty.jar", zip64(&[&five, &[]])),
        ("comment-length.jar", lengthened(1, 32, 4000)),
        ("extra-length.jar", lengthened(0, 30, 4000)),
        ("end-comment.jar", end_comment),
        ("manifest-size.jar", hand_written(&[manifest])),
        ("encrypted.jar", hand_written(&[encrypted])),
        ("unreadable.jar", hand_written(&[resource.clone()])),
        ("trailing.jar", trailing),
        ("empty.jar", vec![]),
        // An extra field that ends one byte after the extra data.
        (
            "overrun.jar",
            hand_written(&[Member {
                extra: field(0x1234, b"abc")[..6].to_vec(),
                ..resource.clone()
            }]),
        ),
    ] {
        fs::write(w.0.join(jar), bytes).unwrap();
    }
    let none = std::os::unix::fs::PermissionsExt::from_mode(0);
    fs::set_permissions(w.0.join("unreadable.jar"), none).unwrap();
    let compile = |mut compiler: std::process::Command, args: &[&str], class_path: Option<&str>| {
        compiler.current_dir(&w.0).env_remove("CLASSPATH");
        if let Some(class_path) = class_path {
            compiler.env("CLASSPATH", class_path);
        }
        let out = compiler.args(["-d", "out"]).args(args).output().unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    let limited = "missing.jar:encrypted.jar:absent.jar:empty.jar";
    let cases: [(&[&str], Option<&str>, Option<i32>, usize); 16] = [
        (&["-cp", "zip64-twice.jar", "Main.java"], None, Some(0), 0),
        (&["-cp", "zip64-empty.jar", "Main.java"], None, Some(2), 1),
        (&["-cp", "comment-length.jar", "Main.java"], None, Some(2), 1),
        (&["-cp", "extra-length.jar", "Main.java"], None, Some(2), 1),
        (&["-cp", "end-comment.jar", "Main.java"], None, Some(2), 1),
        (&["-cp", "manifest-size.jar", "Main.java"], None, Some(2), 1),
        (&["-cp", "unreadable.jar", "Main.java"], None, Some(2), 1),
        // A repeated archive is read once.
        (&["-cp", "encrypted.jar:./encrypted.jar", "Main.java"], None, Some(2), 1),
        // An archive only zipfs rejects is not reported next to one `ZipFile` rejects.
        (&["-cp", "trailing.jar:encrypted.jar", "Main.java"], None, Some(2), 1),
        // A named module cannot see the class path.
        (&["-cp", "encrypted.jar", "m/module-info.java"], None, Some(2), 1),
        (&["-Xlint:path", "-Xmaxwarns", "1", "-cp", limited, "Main.java"], None, Some(2), 3),
        (&["-Xlint:path", "-Xmaxerrs", "1", "-cp", limited, "Main.java"], None, Some(2), 3),
        (&["-XDrawDiagnostics", "-cp", limited, "Main.java"], None, Some(2), 2),
        (&["-cp", "empty.jar:encrypted.jar"], None, Some(2), 3),
        // A class path from the environment is read when compilation starts.
        (&["Main.java"], Some("encrypted.jar:empty.jar"), Some(1), 3),
        (&[], Some("encrypted.jar"), Some(2), 1),
    ];
    for (args, class_path, code, lines) in cases {
        let ours = compile(ravac(), args, class_path);
        assert_eq!(ours, compile(jdk("javac"), args, class_path), "{args:?}");
        assert_eq!((ours.0, ours.1.lines().count()), (code, lines), "{args:?}");
    }
    // JDK 21 GA fails later on this archive. Its updates report it like this.
    let args = ["-cp", "overrun.jar", "Main.java"];
    let ours = compile(ravac(), &args, None);
    let message = "Invalid CEN header (invalid extra data field size for tag: 0x1234 at 0)";
    assert_eq!(ours.1, format!("error: error reading overrun.jar; {message}\n"));
    assert_ne!(compile(jdk("javac"), &args, None).0, Some(0));
}

/// `Class-Path` comes from the main section of the manifest `JarFile` finds, and javac stops on
/// a manifest `java.util.jar.Manifest` rejects.
#[test]
fn class_path_manifests_are_read_as_javac_reads_them() {
    let w = Workspace::new("classpath-manifests");
    fs::write(w.0.join("Lib.java"), "package p; public class Lib {}").unwrap();
    success(jdk("javac").current_dir(&w.0).args(["-d", "lib", "Lib.java"]));
    fs::write(w.0.join("Main.java"), "class Main { p.Lib lib; }").unwrap();
    let jar = |path: &str, name: &str, data: &[u8]| {
        let mut zip = ZipWriter::new(fs::File::create(w.0.join(path)).unwrap());
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
        zip.finish().unwrap();
    };
    let class = fs::read(w.0.join("lib/p/Lib.class")).unwrap();
    jar("dep.jar", "p/Lib.class", &class);
    let manifest = "META-INF/MANIFEST.MF";
    let wrapped = "Class-Path: a.jar b.jar c.jar d.jar e.jar f.jar g.jar h.jar i.jar j.jar k\n .jar l.jar m.jar n.jar o.jar p.jar q.jar r.jar s.jar t.jar u.jar v.jar w.\n jar de\n p.jar\n";
    let long = format!("Class-Path: {}dep.jar\n", "a.jar ".repeat(100));
    let cases = [
        ("upper", manifest, "CLASS-PATH: dep.jar\r\n".to_owned(), 0),
        ("wrapped-lf", manifest, wrapped.to_owned(), 0),
        ("wrapped-crlf", manifest, wrapped.replace('\n', "\r\n"), 0),
        ("wrapped-cr", manifest, wrapped.replace('\n', "\r"), 0),
        ("entry-name", "Meta-Inf/Manifest.mf", "Class-Path: dep.jar\n".to_owned(), 0),
        ("section", manifest, "X: 1\n\nName: p\nClass-Path: dep.jar\n".to_owned(), 1),
        ("unterminated", manifest, "Class-Path: dep.jar".to_owned(), 1),
        ("unterminated-continuation", manifest, "Class-Path: dep.jar\n x".to_owned(), 1),
        ("no-space", manifest, "Class-Path:dep.jar\n".to_owned(), 2),
        ("long-line", manifest, long, 2),
        ("blank-first", manifest, "\nClass-Path: dep.jar\n".to_owned(), 2),
        ("bad-section", manifest, "Class-Path: dep.jar\n\nName: p\n q\n: r\n".to_owned(), 2),
    ];
    let compare_with = |name: &str, class_path: Option<&str>, arguments: &[&str], expected| {
        let run = |mut compiler: std::process::Command, out: &str| {
            match class_path {
                Some(class_path) => compiler.env("CLASSPATH", class_path),
                None => compiler.env_remove("CLASSPATH"),
            };
            let output = compiler
                .current_dir(&w.0)
                .args(["-d", &format!("{name}-{out}")])
                .args(arguments)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            (output.status.code(), stderr)
        };
        let reference = run(jdk("javac"), "reference");
        assert_eq!(run(ravac(), "ours"), reference, "{name}");
        assert_eq!(reference.0, Some(expected), "{name}: {}", reference.1);
        reference.1
    };
    let compare = |name: &str, cp: &str, expected: i32| {
        compare_with(name, None, &["-cp", cp, "Main.java"], expected);
    };
    for (name, entry, text, expected) in &cases {
        let path = format!("{name}.jar");
        jar(&path, entry, text.as_bytes());
        compare(name, &path, *expected);
    }
    // `Manifest` takes the LF after a CR that ends both its 512-byte line and its 8192-byte
    // buffer, and leaves it as a blank line elsewhere.
    let filler = |lines: usize| (0..lines).map(|i| format!("P{i:03}: pp\r\n")).collect::<String>();
    let full_line = format!("X: {}\r\nClass-Path: dep.jar\r\n", "y".repeat(508));
    jar("buffer-end.jar", manifest, (filler(768) + &full_line).as_bytes());
    compare("buffer-end", "buffer-end.jar", 0);
    jar("buffer-middle.jar", manifest, (filler(767) + &full_line).as_bytes());
    compare("buffer-middle", "buffer-middle.jar", 2);
    // Every rejected manifest is reported once, in class path order, also behind `Class-Path`.
    jar("link.jar", manifest, b"Class-Path: no-space.jar dep.jar\n");
    let cp = "blank-first.jar:link.jar:upper.jar:no-space.jar:blank-first.jar:./no-space.jar";
    compare("several", cp, 2);
    // The errors precede those of later options and what javac reports once it has read them all.
    fs::write(w.0.join("text.txt"), "").unwrap();
    let ordered = [
        (&["-cp", "none.jar:no-space.jar:dep.jar:gone.jar", "-Xlint:path", "Main.java"][..], 1),
        (&["-cp", "no-space.jar", "--release", "8", "Main.java"], 0),
        (&["-cp", "no-space.jar", "-p", "text.txt", "Main.java"], 0),
        (&["-p", "text.txt", "-cp", "no-space.jar", "Main.java"], 1),
        (&["-cp", "no-space.jar", "-proc:full", "Main.java"], 0),
        (&["-cp", "no-space.jar"], 0),
        (&["-cp", "no-space.jar", "module-info.java"], 0),
    ];
    fs::write(w.0.join("module-info.java"), "module m {}").unwrap();
    for (index, (arguments, line)) in ordered.iter().enumerate() {
        let output = compare_with(&format!("ordered{index}"), None, arguments, 2);
        let error = output.lines().nth(*line).unwrap_or_default();
        assert!(error.starts_with("error: error reading no-space.jar;"), "{output}");
    }
    // The class path of `CLASSPATH` is read when it is first needed. Its errors are counted.
    let output = compare_with("environment", Some("no-space.jar:long-line.jar"), &["Main.java"], 1);
    assert!(output.ends_with("2 errors\n"), "{output}");
    compare_with("environment-unused", Some("no-space.jar"), &["-cp", "dep.jar", "Main.java"], 0);
}

/// Before JDK 23 javac runs processors it finds on the class path, but not if the class path has an
/// unreadable archive.
#[test]
fn a_broken_archive_precedes_discovered_processors() {
    let w = Workspace::new("classpath-broken-processor");
    fs::write(
        w.0.join("P.java"),
        r#"import java.util.*; import javax.annotation.processing.*; import javax.lang.model.element.*;
@SupportedAnnotationTypes("*") public class P extends AbstractProcessor {
    public boolean process(Set<? extends TypeElement> types, RoundEnvironment round) {
        if (!round.processingOver()) System.err.println("processor ran");
        return false;
    }
}"#,
    )
    .unwrap();
    fs::write(w.0.join("Main.java"), "class Main {}").unwrap();
    success(jdk("javac").current_dir(&w.0).args(["--release", "17", "-proc:none", "-d", "classes", "P.java"]));
    let processor = [
        stored("META-INF/services/javax.annotation.processing.Processor", b"P\n"),
        stored("P.class", &fs::read(w.0.join("classes/P.class")).unwrap()),
    ];
    fs::write(w.0.join("processor.jar"), hand_written(&processor)).unwrap();
    fs::write(w.0.join("broken.jar"), "not an archive").unwrap();
    for (variable, paths) in [
        (false, "processor.jar:broken.jar"),
        (false, "broken.jar:processor.jar"),
        (true, "processor.jar:broken.jar"),
        (true, "broken.jar:processor.jar"),
    ] {
        let compile = |mut compiler: std::process::Command| {
            compiler.current_dir(&w.0);
            match variable {
                true => compiler.env("CLASSPATH", paths),
                false => compiler.args(["-cp", paths]),
            };
            // The option drops javac's note about the discovered processors.
            let out = compiler
                .args(["-Xlint:-options", "-d", "out", "Main.java"])
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stderr).unwrap())
        };
        let ours = compile(ravac());
        assert_eq!(ours, compile(jdk("javac")), "{variable} {paths}");
        assert!(ours.1.starts_with("error: error reading broken.jar; "), "{}", ours.1);
    }
}

/// Changes a path in a workspace and changes it back, also when the test fails.
struct Damaged {
    path: std::path::PathBuf,
    /// Permissions to restore, or `None` for a path replaced by a symbolic link.
    mode: Option<fs::Permissions>,
}

impl Damaged {
    fn mode(path: std::path::PathBuf, mode: u32) -> Self {
        let before = fs::metadata(&path).unwrap().permissions();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        fs::set_permissions(&path, mode).unwrap();
        Self { path, mode: Some(before) }
    }

    fn link(path: std::path::PathBuf, target: &str) -> Self {
        if path.exists() {
            fs::rename(&path, path.with_extension("saved")).unwrap();
        }
        std::os::unix::fs::symlink(target, &path).unwrap();
        Self { path, mode: None }
    }
}

impl Drop for Damaged {
    fn drop(&mut self) {
        match self.mode.take() {
            Some(mode) => drop(fs::set_permissions(&self.path, mode)),
            None => {
                let _ = fs::remove_file(&self.path);
                let _ = fs::rename(self.path.with_extension("saved"), &self.path);
            }
        }
    }
}

/// A directory that cannot be listed holds nothing. A file that cannot be read is an error only
/// when a class needs it.
#[test]
fn unreadable_files_and_directories_are_treated_like_in_javac() {
    let w = Workspace::new("classpath-permissions");
    for (file, text) in [
        ("src/p/A.java", "package p; public class A {}"),
        ("src/p/q/B.java", "package p.q; public class B {}"),
        ("module/module-info.java", "module lib { exports p; }"),
        ("Plain.java", "class Plain { java.util.List<String> a; }"),
        ("Star.java", "import p.*; class Star {}"),
        ("Use.java", "class Use { p.A a; }"),
        ("Nested.java", "class Nested { p.q.B b; }"),
        ("named/module-info.java", "module named {}"),
        ("needs/module-info.java", "module needs { requires lib; }"),
    ] {
        let file = w.0.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    let sources = ["src/p/A.java", "src/p/q/B.java"];
    for out in ["cls", "good"] {
        success(jdk("javac").current_dir(&w.0).args(["-d", out]).args(sources));
    }
    let module = ["-d", "mods/lib", "module/module-info.java"];
    success(jdk("javac").current_dir(&w.0).args(module).args(sources));
    fs::create_dir_all(w.0.join("target/p")).unwrap();
    fs::write(w.0.join("target/module-info.class"), "").unwrap();
    fs::write(w.0.join("target/Plain.class"), "").unwrap();
    fs::create_dir(w.0.join("archives")).unwrap();
    fs::write(w.0.join("archives/lib.jar"), hand_written(&[stored("x.txt", b"")])).unwrap();
    {
        let _hidden = Damaged::mode(w.0.join("Plain.java"), 0);
        if fs::read(w.0.join("Plain.java")).is_ok() {
            eprintln!("skipped: permissions do not apply to this user");
            return;
        }
    }

    let compile = |mut compiler: std::process::Command, args: &[&str]| {
        compiler.current_dir(&w.0).env_remove("CLASSPATH");
        let out = compiler.args(["-d", "out"]).args(args).output().unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    // `bench/cargo_test.py` replays javac when the files and arguments are the same. It sees
    // neither permissions nor links, so the arguments name the change.
    let javac = |change: &str| {
        let mut javac = jdk("javac");
        javac.arg(format!("-J-Dravac.change={change}"));
        javac
    };
    let check = |change: &str, args: &[&str], code: i32| {
        let ours = compile(ravac(), args);
        assert_eq!(ours, compile(javac(change), args), "{change}: {args:?}");
        assert_eq!(ours.0, Some(code), "{change}: {args:?}: {}", ours.1);
    };
    // The exit codes are for programs that need `p` and `p.q`.
    let changes = [
        ("", 0, "", [1, 1]),
        ("", 0o111, "", [0, 0]),
        ("", 0o444, "", [1, 1]),
        ("/p", 0, "", [1, 1]),
        ("/p", 0o111, "", [1, 0]),
        ("/p", 0, "nowhere", [1, 1]),
        ("/p", 0, "p", [1, 1]),
        ("/p/q", 0, "", [0, 1]),
        ("/p/A", 0, "", [1, 0]),
        ("/p/A", 0, "nowhere", [1, 0]),
        ("/p/A", 0, "itself", [1, 0]),
        ("/p/A", 0, "q", [1, 0]),
    ];
    for (option, root, kind) in [("-cp", "cls", "class"), ("-sourcepath", "src", "java")] {
        for (path, mode, target, [code, nested]) in changes {
            let file = path.ends_with('A');
            let name = match file {
                true => format!("{root}{path}.{kind}"),
                false => format!("{root}{path}"),
            };
            let target = match target {
                "itself" => format!("A.{kind}"),
                _ => target.to_owned(),
            };
            let _damaged = match target.is_empty() {
                true => Damaged::mode(w.0.join(&name), mode),
                false => Damaged::link(w.0.join(&name), &target),
            };
            let change = format!("{name},{mode:o},{target}");
            let paths = [option, root, "-implicit:none", "-Xlint:path"];
            for (programs, code) in [
                (&["Plain.java"][..], 0),
                (&["Star.java", "Use.java"], code),
                (&["Nested.java"], nested),
            ] {
                let args = [&paths, programs].concat();
                if kind == "java" && file && code == 1 && target != "q" {
                    // javac crashes after the error.
                    let ours = compile(ravac(), &args);
                    let reference = compile(javac(&change), &args);
                    assert_eq!(ours.0, Some(1), "{change}");
                    assert!(ours.1.ends_with("\n1 error\n"), "{change}: {}", ours.1);
                    assert!(reference.1.starts_with(&ours.1), "{reference:?}\n{ours:?}");
                } else {
                    check(&change, &args, code);
                }
            }
            // Another root provides the class. The first file found counts, readable or not.
            let both = format!("{root}:good");
            if kind == "class" {
                let found = file && target != "q";
                check(&change, &["-cp", &both, "Use.java"], found.into());
            }
        }
    }
    // The readable one of a class file and a source file is the newer one.
    for damaged in ["cls/p/A.class", "src/p/A.java"] {
        let _damaged = Damaged::link(w.0.join(damaged), "nowhere");
        let paths = ["-cp", "cls", "-sourcepath", "src", "-implicit:none"];
        check(damaged, &[&paths[..], &["Use.java"]].concat(), 0);
    }
    // The module path.
    for (path, mode, direct, parent) in [
        ("mods/lib", 0, 1, 0),
        ("mods/lib", 0o111, 1, 0),
        ("mods/lib", 0o444, 1, 0),
        ("mods/lib/module-info.class", 0, 1, 0),
        ("mods/lib/p", 0, 0, 0),
        ("mods", 0, 0, 1),
        ("mods", 0o111, 0, 1),
    ] {
        let _damaged = Damaged::mode(w.0.join(path), mode);
        let change = format!("{path},{mode:o}");
        check(&change, &["-p", "mods/lib", "Plain.java"], direct);
        check(&change, &["-p", "mods", "named/module-info.java"], parent);
    }
    // A module that cannot be read is an error when it is resolved, also when another root has it.
    let class = |name: &str| fs::read(w.0.join("mods/lib").join(name)).unwrap();
    let [info, a] = ["module-info.class", "p/A.class"].map(|name| (name, class(name)));
    let jar = hand_written(&[stored(info.0, &info.1), stored(a.0, &a.1)]);
    fs::create_dir(w.0.join("jars")).unwrap();
    fs::write(w.0.join("jars/lib.jar"), jar).unwrap();
    let damaged = Damaged::mode(w.0.join("mods/lib/module-info.class"), 0);
    for (path, needed) in [("mods", 1), ("mods:jars", 1), ("jars:mods", 0)] {
        for (args, code) in [
            (&["needs/module-info.java"][..], needed),
            (&["--add-modules", "lib", "Plain.java"], needed),
            (&["--add-modules", "ALL-MODULE-PATH", "Plain.java"], needed),
            (&["named/module-info.java"], 0),
            (&["Plain.java"], 0),
        ] {
            let raw = if path == "mods" { "-nowarn" } else { "-XDrawDiagnostics" };
            let args = [&[raw, "-p", path], args].concat();
            let [ours, reference] = [ravac(), javac("module-info,0")].map(|compiler| {
                // javac would take an earlier output for the module it compiles.
                let _ = fs::remove_dir_all(w.0.join("out"));
                let (code, text) = compile(compiler, &args);
                // It then misses the module at `module`, not at its name.
                (code, text.split("module-info.java:").next().unwrap().to_owned())
            });
            assert_eq!(ours, reference, "{args:?}");
            assert_eq!(ours.0, Some(code), "{args:?}: {}", ours.1);
        }
    }
    drop(damaged);
    check("", &["-p", "archives", "Plain.java"], 0);
    let damaged = Damaged::mode(w.0.join("archives/lib.jar"), 0);
    check("lib.jar,0", &["-p", "archives", "Plain.java"], 1);
    drop(damaged);
    // The output directory.
    let write = |compiler: std::process::Command| compile(compiler, &["-d", "target", "Plain.java"]);
    for (path, mode, code) in [
        ("target", 0, 1),
        ("target", 0o333, 0),
        ("target", 0o555, 0),
        ("target/Plain.class", 0o444, 1),
        ("target/p", 0, 0),
    ] {
        let descriptor = w.0.join("target/module-info.class");
        let _ = fs::remove_file(&descriptor);
        let _damaged = Damaged::mode(w.0.join(path), mode);
        let change = format!("{path},{mode:o}");
        assert_eq!(write(javac(&change)).0, Some(code), "{change}");
        assert_eq!(write(ravac()).0, Some(code), "{change}");
    }
    fs::write(w.0.join("target/module-info.class"), "").unwrap();
    let damaged = Damaged::mode(w.0.join("target/module-info.class"), 0);
    let reference = write(javac("module-info,0"));
    assert_eq!((write(ravac()), reference.0), (reference, Some(1)));
    drop(damaged);
    let _damaged = Damaged::link(w.0.join("target/module-info.class"), "module-info.class");
    assert_eq!((write(ravac()).0, write(javac("module-info,loop")).0), (Some(0), Some(0)));
}

/// A class that cannot be loaded is an error where javac asks for the supertypes of a class that
/// extends it.
#[test]
fn classes_with_unusable_ancestors_are_rejected_where_javac_loads_them() {
    let w = Workspace::new("classpath-ancestors");
    let library = [
        ("A", "public class A { public static void s() {} public void m() {} public interface I {} }"),
        ("B", "public class B extends A { public void run() {} }"),
        ("C", "public class C extends B {}"),
        ("I", "public interface I {}"),
        ("K", "public interface K extends I { void k(); }"),
        ("D", "public class D implements K { public void k() {} }"),
        ("R", "public record R(A a, int i) {}"),
        ("O", "public class O { public static class N extends A {} }"),
        ("Res", "public class Res extends A implements AutoCloseable { public void close() {} }"),
        ("J", "public interface J {}"),
        ("S", "public sealed interface S extends J permits S1, S2 {}"),
        ("S1", "public final class S1 implements S {}"),
        ("S2", "public final class S2 implements S {}"),
        ("U", "public class U { public static void sup(java.util.function.Supplier<B> s) {} }"),
    ];
    fs::create_dir_all(w.0.join("src/p")).unwrap();
    for (name, text) in library {
        fs::write(w.0.join(format!("src/p/{name}.java")), format!("package p; {text}")).unwrap();
    }
    let sources = library.map(|(name, _)| format!("src/p/{name}.java"));
    success(jdk("javac").current_dir(&w.0).args(["-d", "cls"]).args(sources));
    let unreadable = {
        let _hidden = Damaged::mode(w.0.join("src/p/A.java"), 0);
        fs::read(w.0.join("src/p/A.java")).is_err()
    };
    let bodies = |text: &str| format!("class T {{ void f(Object o) {{ {text} }} }}");
    // The unusable class, the program and whether javac rejects it.
    let programs = [
        ("A", "class T extends p.B {}".into(), true),
        ("A", "class T extends p.C {}".into(), true),
        ("B", "class T extends p.C {}".into(), true),
        ("A", "class T extends p.O.N {}".into(), true),
        ("A", "class T<X extends p.B> {}".into(), true),
        ("A", "class T { p.A.I i; }".into(), true),
        ("A", "import p.A.I; class T {}".into(), true),
        ("A", "import static p.B.s; class T {}".into(), true),
        ("I", "class T implements p.K { public void k() {} }".into(), true),
        ("I", "interface T extends p.K {}".into(), true),
        ("I", "class T extends p.D {}".into(), true),
        ("K", "class T extends p.D {}".into(), true),
        ("I", "class T { p.K k = () -> {}; }".into(), true),
        ("A", bodies("if (o instanceof p.R(var a, var i)) {}"), true),
        ("A", bodies("int n = switch (o) { case p.R(var a, int i) -> i; default -> 0; };"), true),
        ("A", bodies("new p.B().run();"), true),
        ("A", bodies("new p.B() {};"), true),
        ("A", bodies("class L extends p.B {}"), true),
        ("A", bodies("Runnable r = new p.B()::run;"), true),
        ("A", bodies("try (var r = new p.Res()) {}"), true),
        ("B", bodies("p.U.sup(() -> null);"), true),
        (
            "J",
            "class T { int f(p.S s) { return switch (s) { case p.S1 a -> 1; case p.S2 b -> 2; }; } }"
                .into(),
            javac_major() >= 25,
        ),
        ("A", "class T { AutoCloseable c = new p.Res(); }".into(), true),
        ("A", "class T { p.B b; p.C c; p.O.N n; p.R r; }".into(), false),
        ("I", "class T { p.K k; p.D d; }".into(), false),
        ("A", bodies("p.B b = null; b = (p.B) o; o = b;"), false),
        ("A", bodies("p.C c = new p.C(); p.B b = c;"), false),
        ("I", bodies("if (o instanceof p.K k) k.hashCode();"), true),
        ("I", "class T { p.K f(T t) { return (p.K) t; } }".into(), true),
        ("J", "class T { p.S f(T t) { return (p.S) t; } }".into(), true),
        ("I", bodies("o = new p.D();"), false),
    ];
    // javac may report the variables of a pattern with an unusable type as well.
    let compile = |mut compiler: std::process::Command| {
        compiler.current_dir(&w.0).args(["-XDrawDiagnostics", "-d", "out", "-cp", "cls"]);
        let out = compiler.arg("T.java").output().unwrap();
        let text = String::from_utf8(out.stderr).unwrap();
        let mut error = text.lines().next().unwrap_or_default().to_owned();
        // javac reports the target type of a lambda at the method that has the parameter.
        if fs::read_to_string(w.0.join("T.java")).unwrap().contains("sup(") {
            error = error.split(" compiler.").last().unwrap().to_owned();
        }
        (out.status.code(), error)
    };
    for (damaged, text, rejected) in programs {
        fs::write(w.0.join("T.java"), &text).unwrap();
        let path = w.0.join(format!("cls/p/{damaged}.class"));
        let class = fs::read(&path).unwrap();
        let mut newer = class.clone();
        newer[7] = 99;
        fs::write(&path, newer).unwrap();
        let ours = compile(ravac());
        let reference = compile(jdk("javac"));
        fs::write(&path, class).unwrap();
        assert_eq!(ours, reference, "version of {damaged}: {text}");
        assert_eq!(ours.0, Some(rejected.into()), "version of {damaged}: {text}");
        if unreadable {
            let _damaged = Damaged::mode(path, 0);
            let (code, error) = compile(ravac());
            assert_eq!(code, ours.0, "{damaged}: {text}");
            let site = |error: &str| error.split("compiler.misc.wrong").next().unwrap().to_owned();
            let error = error.replace("compiler.misc.unable.to", "compiler.misc.wrong");
            assert_eq!(site(&error), site(&ours.1), "{damaged}: {text}");
        }
    }
}

/// javac reports each class it cannot load once and knows no supertypes of it.
#[test]
fn unusable_classes_are_reported_once_like_javac() {
    let w = Workspace::new("classpath-unusable");
    let library = [
        ("A", "public class A {}"),
        ("B", "public class B extends A { public void run() {} }"),
        ("C", "public class C extends B {}"),
        ("I", "public interface I { default void i() {} }"),
        ("K", "public interface K extends I {}"),
        ("D", "public class D implements K { public void d() {} }"),
        ("E0", "public interface E0 {}"),
        ("E", "public enum E implements E0 { X, Y }"),
        ("G", "public class G {}"),
        (
            "U",
            "public class U { public static B b; public static D d; public static E e() { return E.X; } \
             @SafeVarargs public static <T> T any(T... t) { return t[0]; } }",
        ),
    ];
    fs::create_dir_all(w.0.join("src/p")).unwrap();
    for (name, text) in library {
        fs::write(w.0.join(format!("src/p/{name}.java")), format!("package p; {text}")).unwrap();
    }
    let sources = library.map(|(name, _)| format!("src/p/{name}.java"));
    success(jdk("javac").current_dir(&w.0).args(["-d", "cls"]).args(sources));
    let all = library.map(|(name, _)| name);
    let uses = "class T2 { void f(p.E e) { e.name(); } void g(p.E e) { e.name(); } }";
    let yields = "class T2 { int f(p.E e) { return switch (e) { case X -> 1; case Y -> 2; }; } \
                  int g(p.E e) { return switch (e) { case X -> 1; case Y -> 2; }; } }";
    let programs: [(&[&str], &[&str]); 17] = [
        (&all, &["class T1 extends p.B {}"]),
        (&all, &["class T1 extends p.C { T1(int i) { super(); } }"]),
        (&all, &["class T1 implements p.K {}"]),
        (&all, &["enum T1 implements p.K { X }"]),
        (&all, &["record T1() implements p.K {}"]),
        (&all, &["sealed interface T1 extends p.K {} final class T2 implements T1 {}"]),
        (&["A", "B"], &["class T1 extends p.B {}"]),
        (&["A", "B"], &["class T1 extends p.C {}", "class T2 extends p.B {}"]),
        (&["A", "B"], &["class T1 { Object o = p.U.any(p.U.b, \"s\"); }"]),
        (&["A", "B"], &["class T1 { void f(Object o) { var b = o == null ? p.U.b : p.U.d; } }"]),
        (&["I", "D"], &["class T1 extends p.D {}"]),
        (&["A", "E"], &["class T1 extends p.B {}", uses]),
        (&["A"], &["class T1 { void f() { p.U.b.run(); } }", "class T2<X extends p.C> {}"]),
        (&["E"], &["class T1 { void f() { switch (p.U.e()) { case X: } } }"]),
        (&["E0"], &["class T1 { int i = \"s\"; }", yields]),
        (&["E0"], &[yields]),
        (&["A", "G"], &["class T0 {}", "import p.G; class T1 extends p.B {}"]),
    ];
    for (unusable, texts) in programs {
        let classes: Vec<_> = unusable
            .iter()
            .map(|name| {
                let path = w.0.join(format!("cls/p/{name}.class"));
                let class = fs::read(&path).unwrap();
                let mut newer = class.clone();
                newer[7] = 99;
                fs::write(&path, newer).unwrap();
                (path, class)
            })
            .collect();
        let files: Vec<_> = (0..texts.len()).map(|i| format!("F{i}.java")).collect();
        for (file, text) in files.iter().zip(texts) {
            fs::write(w.0.join(file), text).unwrap();
        }
        for options in [&["-d", "out"][..], &["-d", "out", "-XDrawDiagnostics"]] {
            let compile = |mut compiler: std::process::Command| {
                compiler.current_dir(&w.0).args(options).args(["-cp", "cls"]);
                let out = compiler.args(&files).output().unwrap();
                (out.status.code(), String::from_utf8(out.stderr).unwrap())
            };
            let reference = compile(jdk("javac"));
            assert_eq!(reference.0, Some(1), "{unusable:?}: {texts:?}");
            assert_eq!(compile(ravac()), reference, "{unusable:?}: {texts:?}");
        }
        for (path, class) in classes {
            fs::write(path, class).unwrap();
        }
    }
}

/// A directory that cannot be listed is unknown, not empty, so the class in the next root may be the
/// wrong one.
#[test]
fn a_directory_that_cannot_be_listed_does_not_hide_classes() {
    let w = Workspace::new("classpath-listing");
    for out in ["first", "second"] {
        fs::create_dir_all(w.0.join(out).join("p")).unwrap();
        fs::write(w.0.join("A.java"), "package p; public class A {}").unwrap();
        success(jdk("javac").current_dir(&w.0).args(["-d", out, "A.java"]));
    }
    fs::write(w.0.join("Use.java"), "class Use { p.A a; }").unwrap();
    // The root is a valid path, but the path of its package is too long.
    let length = libc::PATH_MAX as usize - 2;
    let mut root = "./".repeat((length - "first".len()) / 2) + "first";
    if root.len() < length {
        root.insert(1, '/');
    }
    let class_path = format!("{root}:second");
    let out = ravac().current_dir(&w.0).args(["-cp", &class_path, "Use.java"]).output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && error.contains("File name too long"), "{out:?}");
    assert!(!w.0.join("Use.class").exists());
}

/// Every archive holds a descriptor. Like the JVM, ravac raises the soft limit.
#[test]
fn more_archives_than_the_soft_limit_on_open_files() {
    let w = Workspace::new("classpath-descriptors");
    fs::write(w.0.join("Use.java"), "class Use {}").unwrap();
    let archives: Vec<_> = (0..80).map(|i| format!("{i}.jar")).collect();
    for archive in &archives {
        fs::write(w.0.join(archive), hand_written(&[stored("x.txt", b"")])).unwrap();
    }
    let mut shell = std::process::Command::new("sh");
    shell.current_dir(&w.0).args(["-c", "ulimit -S -n 64 && exec \"$@\"", "sh"]);
    shell.arg(env!("CARGO_BIN_EXE_ravac")).args(["-cp", &archives.join(":"), "Use.java"]);
    success(&mut shell);
}

/// javac reads the search paths of the options in their order, also after a bad option value, then
/// validates the options and only then runs processors and compiles.
#[test]
fn search_paths_precede_validation_and_class_names() {
    let w = Workspace::new("classpath-option-order");
    let source = r#"import java.util.*; import javax.annotation.processing.*; import javax.lang.model.*; import javax.lang.model.element.*;
@SupportedAnnotationTypes("*") public class P extends AbstractProcessor {
    public SourceVersion getSupportedSourceVersion() { return SourceVersion.latest(); }
    public boolean process(Set<? extends TypeElement> types, RoundEnvironment round) {
        if (!round.processingOver()) System.err.println("processor ran");
        return false;
    }
}"#;
    fs::write(w.0.join("P.java"), source).unwrap();
    fs::write(w.0.join("Main.java"), "class Main {}").unwrap();
    success(jdk("javac").current_dir(&w.0).args(["--release", "17", "-proc:none", "-d", "classes", "P.java"]));
    let processor = [
        stored("META-INF/services/javax.annotation.processing.Processor", b"P\n"),
        stored("P.class", &fs::read(w.0.join("classes/P.class")).unwrap()),
    ];
    fs::write(w.0.join("processor.jar"), hand_written(&processor)).unwrap();
    let link = stored("META-INF/MANIFEST.MF", b"Class-Path: broken.jar gone2.jar\n");
    fs::write(w.0.join("link.jar"), hand_written(&[link])).unwrap();
    fs::write(w.0.join("broken.jar"), "not an archive").unwrap();
    // zipfs rejects this one, but only when a source is entered.
    fs::write(w.0.join("dots.jar"), hand_written(&[stored("a/../b", b"")])).unwrap();
    // Its name gives no module name.
    fs::write(w.0.join("1.jar"), hand_written(&[stored("b", b"")])).unwrap();
    fs::write(w.0.join("text.txt"), "").unwrap();
    fs::write(w.0.join("Syntax.java"), "class Syntax { int i }").unwrap();
    let run = |mut compiler: std::process::Command, line: &str| {
        let mut words: Vec<_> = line.split(' ').collect();
        compiler.env_remove("CLASSPATH").current_dir(&w.0);
        if let Some(class_path) = words[0].strip_prefix("CLASSPATH=") {
            compiler.env("CLASSPATH", class_path);
            words.remove(0);
        }
        let out = compiler.args(words).output().unwrap();
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    };
    for (code, lines) in [
        (
            2,
            &[
                // A bad option value or source file.
                "-cp broken.jar Main.java -d",
                "-cp broken.jar Main.java Missing.java",
                "-cp broken.jar -d",
                "-cp processor.jar:broken.jar Main.java -d",
                "-cp processor.jar Main.java -d",
                "-cp broken.jar Nope Main.java -d",
                "-cp gone.jar -Xlint:path -Werror Main.java -d",
                "-p text.txt Main.java -d",
                "-p text.txt -cp broken.jar Main.java -source x",
                "-Xlint:path -cp gone.jar:link.jar -p text.txt Main.java -d",
                "-Xlint:path -p gone -sourcepath none -cp gone.jar:broken.jar -source 8 Main.java -d",
                "-nowarn -Xmaxerrs 1 -XDrawDiagnostics -Xlint:path -cp gone.jar:broken.jar -p text.txt Main.java -d",
                // Nothing to compile.
                "-Xlint:path -Werror -cp gone.jar:broken.jar -p text.txt",
                "-Xlint:path -p gone -sourcepath none -cp gone.jar",
                "-cp broken.jar -version",
                "-cp broken.jar -version Missing.java",
                "-Xmaxerrs 1 -cp broken.jar",
                // The class path option below has no value.
                "CLASSPATH=broken.jar Main.java -cp",
                "CLASSPATH=gone.jar -Xlint:path --release 17 -source 8 Main.java -cp",
                // Class names.
                "-cp broken.jar Nope Main.java",
                "-cp processor.jar:broken.jar Nope Main.java",
                "-Xlint:path -Werror -p text.txt -cp gone.jar Nope Main.java",
                // Options that javac validates and an encoding that it needs later.
                "-Xlint:path -sourcepath none -cp gone.jar --add-modules 1bad Main.java",
                "-cp broken.jar --add-modules 1bad Main.java",
                "-Xlint:path -p gone -cp broken.jar -source 8 -d text.txt Main.java",
                "-Xmaxerrs 1 -cp broken.jar --add-modules 1bad Main.java",
                "-cp broken.jar -encoding bogus Main.java",
            ][..],
        ),
        (
            1,
            &[
                "-Xlint:path -Werror -source 8 -cp gone.jar Nope Main.java",
                "-Xlint:path,-options -p gone -cp processor.jar:gone.jar Nope Main.java",
                "-Xlint:path -Werror -cp gone.jar -p 1.jar --add-modules nope Nope Main.java",
                "-Xlint:path -Werror -cp gone.jar -p 1.jar Main.java",
                "-Xlint:path -Werror -cp dots.jar:gone.jar Nope Main.java",
                "-cp dots.jar Nope",
                "-cp dots.jar Nope Syntax.java",
                "-cp dots.jar -p 1.jar Syntax.java",
                "-Xlint:path -Werror -cp gone.jar -encoding bogus Nope Main.java",
                "-encoding bogus Nope",
                "-encoding bogus Nope Main.java",
                "CLASSPATH=broken.jar -p 1.jar --add-modules nope Nope Main.java",
                "CLASSPATH=broken.jar Nope Main.java",
                "CLASSPATH=gone.jar:broken.jar -Xlint:path -p gone Nope Main.java",
            ],
        ),
        (
            0,
            &[
                "-Xlint:path -p gone -sourcepath none -cp gone.jar -source 8 Main.java",
                "-p 1.jar --add-modules nope -source 8 Main.java",
                "-Xlint:path -Xmaxwarns 2 -source 8 -cp gone.jar Main.java",
                "CLASSPATH=gone.jar -Xlint:path -p gone -source 8 Main.java",
                "-Xlint:path,-options -cp processor.jar:gone.jar Main.java",
                "-Xlint:path -cp gone.jar -version",
                "-Xlint:path -cp gone.jar -version Missing.java",
            ],
        ),
    ] {
        for line in lines {
            let expected = run(jdk("javac"), line);
            assert_eq!(expected.0, Some(code), "{line}: {}", expected.1);
            assert_eq!(run(ravac(), line), expected, "{line}");
        }
    }
}

/// Builds of 16 files or more look up imports in class directories ahead of time.
#[cfg(unix)]
#[test]
fn imports_from_class_directories_match_javac() {
    let w = Workspace::new("class-directories");
    let library = |root: &str, sources: &[(&str, &str)]| {
        let dir = w.0.join(format!("{root}-src"));
        let mut javac = jdk("javac");
        javac.current_dir(&w.0).args(["-d", root]);
        for (path, text) in sources {
            let file = dir.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, text).unwrap();
            javac.arg(&file);
        }
        success(&mut javac);
    };
    library("one", &[
        ("p/Shared.java", "package p; public class Shared { public static int one; public static class In { public class Deep {} } }"),
        ("p/q/Low.java", "package p.q; public class Low { public static final int LOW = 1; }"),
        ("linked/Real.java", "package linked; public class Real {}"),
    ]);
    library("two", &[
        ("p/Shared.java", "package p; public class Shared { public static int two; }"),
        ("p/Second.java", "package p; public class Second {}"),
        ("p/Hidden.java", "package p; public class Hidden {}"),
    ]);
    // `linked` is a symbolic link, and a directory named like a class file hides nothing.
    fs::rename(w.0.join("one/linked"), w.0.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink("../elsewhere", w.0.join("one/linked")).unwrap();
    fs::create_dir(w.0.join("one/p/Hidden.class")).unwrap();
    let mut files = vec![];
    for i in 0..40 {
        files.push(format!("C{i}.java"));
        let body = match i % 4 {
            0 => "import p.Shared; import p.Shared.In; import p.Shared.In.Deep; class C# { In in; Deep deep; int one = Shared.one; }",
            1 => "import p.*; import static p.q.Low.LOW; class C# { Second second; Hidden hidden; int low = LOW; }",
            2 => "import linked.Real; import p.q.Low; class C# extends Real { Low low; p.Hidden hidden; }",
            _ => "import p.Second; import java.util.*; class C# { List<Second> all = new ArrayList<>(); Map.Entry<Second, C0> e; }",
        };
        fs::write(w.0.join(&files[i]), body.replace('#', &i.to_string())).unwrap();
    }
    let compare = |case: &str| {
        let run = |mut compiler: std::process::Command, out: &str| {
            let out = w.0.join(format!("{case}-{out}"));
            let output = compiler
                .current_dir(&w.0)
                .args(["-Xlint:all", "-cp", "one:two:missing", "-d"])
                .arg(&out)
                .args(&files)
                .output()
                .unwrap();
            let classes = fs::read_dir(&out).into_iter().flatten().count();
            (output.status.code(), String::from_utf8(output.stderr).unwrap(), classes)
        };
        let ours = run(ravac(), "ravac");
        assert_eq!(ours, run(jdk("javac"), "javac"), "{case}");
        ours.0
    };
    assert_eq!(compare("clean"), Some(0));
    fs::write(w.0.join("C5.java"), "import p.Missing; import p.q.Shared; import p.shared; class C5 {}").unwrap();
    assert_eq!(compare("missing"), Some(1));
}
