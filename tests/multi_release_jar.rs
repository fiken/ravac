mod common;

use common::{Workspace, jdk, ravac, success};
use std::{fs, io::Write};
use zip::{ZipWriter, write::SimpleFileOptions};

#[test]
fn multi_release_jar_resolves_versioned_classes_and_sources() {
    let w = Workspace::new("multi-release-jar");
    for (version, field) in [(8, "base"), (9, "nine"), (17, "seventeen")] {
        fs::write(
            w.0.join("Info.java"),
            format!("package p; public class Info {{ public static int {field}; }}"),
        )
        .unwrap();
        success(jdk("javac").current_dir(&w.0).args([
            "--release",
            "8",
            "-d",
            &version.to_string(),
            "Info.java",
        ]));
    }
    for (archive_name, manifest, enabled) in [
        (
            "versioned.jar",
            "Manifest-Version: 1.0\r\nmUlTi-ReLeAsE: tR\r\n uE\r\n\r\n",
            true,
        ),
        (
            "unterminated.jar",
            "Manifest-Version: 1.0\nMulti-Release: true",
            false,
        ),
        (
            "ordinary.jar",
            "Manifest-Version: 1.0\n\nName: p/Info.class\nMulti-Release: true\n\n",
            false,
        ),
        // An unterminated continuation line drops the attribute it continues.
        ("continued.jar", "Multi-Release: true\n x", false),
    ] {
        let mut zip = ZipWriter::new(fs::File::create(w.0.join(archive_name)).unwrap());
        let options = SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
        zip.write_all(manifest.as_bytes()).unwrap();
        for version in [8, 17, 9] {
            let prefix = if version == 8 {
                String::new()
            } else {
                format!("META-INF/versions/{version}/")
            };
            zip.start_file(format!("{prefix}p/Info.class"), options)
                .unwrap();
            zip.write_all(&fs::read(w.0.join(format!("{version}/p/Info.class"))).unwrap())
                .unwrap();
        }
        zip.start_file("META-INF/versions/9/extra/Only.java", options)
            .unwrap();
        zip.write_all(b"package extra; public class Only {}")
            .unwrap();
        zip.finish().unwrap();
        let releases: &[(&str, &str)] = if enabled {
            &[("8", "base"), ("11", "nine"), ("17", "seventeen")]
        } else {
            &[("17", "base")]
        };
        for &(release, field) in releases {
            let extra = if enabled && release != "8" {
                "extra.Only only;"
            } else {
                ""
            };
            fs::write(
                w.0.join("Use.java"),
                format!("class Use {{ int n = p.Info.{field}; {extra} }}"),
            )
            .unwrap();
            for (tool, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
                let dest = format!("{tool}-{archive_name}-{release}");
                success(compiler.current_dir(&w.0).args([
                    "--release",
                    release,
                    "-cp",
                    archive_name,
                    "-d",
                    &dest,
                    "Use.java",
                ]));
                assert_eq!(
                    w.0.join(dest).join("extra/Only.class").exists(),
                    !extra.is_empty()
                );
            }
        }
    }
}
