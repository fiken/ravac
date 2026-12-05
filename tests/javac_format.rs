//! Vanlig utdata i javacs format, slik byggeverktøy som Maven tolker det.
mod common;

use common::{Workspace, jdk, ravac};

#[test]
fn version_starts_like_javac() {
    let output = ravac().arg("-version").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let version = text.strip_prefix("javac ").expect(&text);
    assert!(version.starts_with(|c: char| c.is_ascii_digit()), "{text}");
    assert!(
        text.trim_end()
            .ends_with(&format!("(ravac {})", env!("CARGO_PKG_VERSION")))
    );
}

#[test]
fn plain_diagnostics_match_javac() {
    let w = Workspace::new("javac-format");
    for source in [
        r#"class A { int x = "s"; }
class B { void m() { int x; x++; } }
class C { void m() { long l = 2; int i = l; } }
class D { void m() { foo(); } }
"#,
        "class A { int n = null; }\n",
        "class A { void m() { Thread.sleep(1); } }\n",
        "class A { final int f; A() { f = 1; f = 2; } }\n",
        "class A { void m() { final int g; for (;;) { g = 1; } } }\n",
        "class A implements AutoCloseable { public void close() throws Exception {} void m() { try (A a = new A()) {} } }\n",
    ] {
        std::fs::write(w.0.join("A.java"), source).unwrap();
        let stderr = |mut command: std::process::Command| {
            let output = command
                .current_dir(&w.0)
                .args(["--release", "21", "-d", "out", "A.java"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            String::from_utf8(output.stderr).unwrap()
        };
        assert_eq!(stderr(ravac()), stderr(jdk("javac")), "{source}");
    }
}

#[test]
fn unpositioned_errors_start_with_error() {
    let w = Workspace::new("javac-format-unpositioned");
    std::fs::write(w.0.join("A.java"), "/*").unwrap();
    let output = ravac().current_dir(&w.0).arg("A.java").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "error: ravac: A.java: unterminated comment\n"
    );
}
