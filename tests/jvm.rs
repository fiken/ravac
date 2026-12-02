use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("ravac-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn jdk(tool: &str) -> Command {
    let executable = env::var_os("JAVA_HOME")
        .map(|home| PathBuf::from(home).join("bin").join(tool))
        .unwrap_or_else(|| tool.into());
    Command::new(executable)
}

fn success(command: &mut Command) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|err| panic!("{command:?}: {err}"));
    assert!(
        output.status.success(),
        "{command:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn execute(classpath: &Path) -> Output {
    success(
        jdk("java")
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(classpath)
            .arg("demo.Main"),
    )
}

#[test]
fn mutual_references_match_javac_on_the_jvm() {
    let workspace = Workspace::new("mutual");
    let ours = workspace.0.join("ravac");
    let reference = workspace.0.join("javac");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/mutual");
    let main = source.join("Main.java");
    let worker = source.join("Worker.java");

    fs::create_dir(&reference).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .arg(&main)
            .arg(&worker),
    );
    let expected = execute(&reference);
    assert_eq!(
        String::from_utf8(expected.stdout.clone())
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["18", "5"]
    );
    for sources in [[&main, &worker], [&worker, &main]] {
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-d")
                .arg(&ours)
                .args(sources),
        );
        let result = execute(&ours);
        assert_eq!(result.stdout, expected.stdout);
        for name in ["Main", "Worker"] {
            let bytes = fs::read(ours.join(format!("demo/{name}.class"))).unwrap();
            assert_eq!(&bytes[..8], &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 65]);
        }
        fs::remove_dir_all(&ours).unwrap();
    }
}

#[test]
fn failed_type_check_leaves_previous_output_intact() {
    let workspace = Workspace::new("invalid");
    let a = workspace.0.join("A.java");
    let b = workspace.0.join("B.java");
    let out = workspace.0.join("classes");
    fs::write(&a, "class A { static int get(B b) { return 42; } }").unwrap();
    fs::write(&b, "class B { int use() { return A.get(this); } }").unwrap();
    let mut build = Command::new(env!("CARGO_BIN_EXE_ravac"));
    build.arg("-d").arg(&out).arg(&a).arg(&b);
    success(&mut build);
    let old = fs::read(out.join("A.class")).unwrap();
    fs::write(&a, "class A { static int get(B b) { return 17; } }").unwrap();
    fs::write(&b, "class B { int use() { return A.get(0); } }").unwrap();
    let error = build.output().unwrap();
    assert!(!error.status.success());
    let message = String::from_utf8_lossy(&error.stderr);
    assert!(
        message.contains("B.java") && message.contains("expected LB;, found I"),
        "{message}"
    );
    assert_eq!(old, fs::read(out.join("A.class")).unwrap());
}
