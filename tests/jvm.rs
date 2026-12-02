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

fn compare_program(name: &str, source: &str) -> Vec<u8> {
    let workspace = Workspace::new(name);
    let file = workspace.0.join("Main.java");
    fs::write(&file, source).unwrap();
    let ours = workspace.0.join("ours");
    let reference = workspace.0.join("reference");
    fs::create_dir(&reference).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&reference)
            .arg(&file),
    );
    success(
        Command::new(env!("CARGO_BIN_EXE_ravac"))
            .arg("-d")
            .arg(&ours)
            .arg(&file),
    );
    let output = execute(&ours).stdout;
    assert_eq!(output, execute(&reference).stdout);
    output
}

#[test]
fn string_literals_use_jvm_modified_utf8() {
    let source = r#"package demo;
        class Main {
            static String echo(String value) { return value; }
            public static void main(String[] args) {
                String text = echo("Blå 🌱\n\"ok\"");
                System.out.println(text);
            }
        }"#;
    assert_eq!(
        compare_program("strings", source),
        "Blå 🌱\n\"ok\"\n".as_bytes()
    );
}

#[test]
fn static_fields_initialize_in_declaration_order() {
    let source = r#"package demo;
        public class Main {
            static int count = 1;
            static final Main FIRST = make();
            static String value = FIRST.toString();
            static Main make() { count = count + 2; return new Main(); }
            @Override public String toString() { return "first"; }
            public static void main(String[] args) {
                System.out.println(value);
                Main.make().count = 9;
                System.out.println(Main.count);
            }
        }"#;
    assert_eq!(compare_program("statics", source), b"first\n9\n");
}

#[test]
fn read_class_signatures_from_a_directory_and_a_jar() {
    let workspace = Workspace::new("classpath");
    let api = workspace.0.join("Api.java");
    fs::write(
        &api,
        r#"package lib;
        public interface Api {
            String TEXT = "Blå 🌱";
            int score(int n);
            static Api instance() { return n -> 2*n; }
            static int count(String... values) { return values.length; }
            static int select(String s) { return s.length(); }
            static int select(int x) { return x + 1; }
        }"#,
    )
    .unwrap();
    let lib = workspace.0.join("lib");
    fs::create_dir(&lib).unwrap();
    success(
        jdk("javac")
            .args(["--release", "21", "-d"])
            .arg(&lib)
            .arg(&api),
    );
    let jar = workspace.0.join("lib.jar");
    success(jdk("jar").arg("cf").arg(&jar).arg("-C").arg(&lib).arg("."));
    let main = workspace.0.join("Main.java");
    fs::write(
        &main,
        r#"package demo; import lib.Api;
        class Main {
            public static void main(String[] args) {
                Api api = Api.instance();
                System.out.println(Api.TEXT);
                System.out.println(api.score(Api.select(3)));
                System.out.println(Api.select("abc"));
                System.out.println(Api.count());
                System.out.println(Api.count(args));
            }
        }"#,
    )
    .unwrap();
    let out = workspace.0.join("classes");
    for cp in [&lib, &jar] {
        success(
            Command::new(env!("CARGO_BIN_EXE_ravac"))
                .arg("-cp")
                .arg(cp)
                .arg("-d")
                .arg(&out)
                .arg(&main),
        );
        let runtime = env::join_paths([&out, cp]).unwrap();
        let result = success(
            jdk("java")
                .arg("-Xverify:all")
                .arg("-cp")
                .arg(runtime)
                .arg("demo.Main"),
        );
        assert_eq!(result.stdout, "Blå 🌱\n8\n3\n0\n0\n".as_bytes());
    }
}
