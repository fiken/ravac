mod common;

use common::{Workspace, jdk, ravac, success};
use std::fs;

#[test]
fn jdk21_templates_match_processor_types_evaluation_and_preview() {
    if !success(jdk("javac").arg("-version"))
        .stdout
        .starts_with(b"javac 21")
    {
        return;
    }
    let w = Workspace::new("string-templates");
    let file = w.0.join("Main.java");
    let source = r#"import java.util.List;
class Main {
    static int sequence;
    static StringTemplate.Processor<String,RuntimeException> processor() {
        ++sequence;
        return t -> t.fragments().toString() + "/" + t.values().toString();
    }
    static String run(List<? extends StringTemplate.Processor<String,RuntimeException>> list) {
        return list.get(0)."a\{++sequence}b\{sequence > 0 ? "ok" : "bad"}z\{}";
    }
    static int large(StringTemplate.Processor<Integer,RuntimeException> p) {
        return p."WIDE";
    }
    public static void main(String[] args) {
        System.out.println(run(List.of(processor())));
        System.out.println(processor()."""
            count: \{STR."nested=\{sequence}"}
            """);
        StringTemplate.Processor<String,RuntimeException> missing = null;
        try { missing."\{++sequence}"; } catch (NullPointerException expected) {}
        System.out.println(sequence);
        var b = new StringBuilder("A");
        System.out.println(STR."\{b}\{b.append("B")}");
        System.out.println(StringTemplate.STR."\{b}\{b.append("C")}");
        System.out.println((STR)."\{b}\{b.append("D")}");
        System.out.println(large(t -> t.fragments().size() + t.values().size()));
    }
}"#;
    fs::write(
        &file,
        source.replace("WIDE", &r"\{++sequence > 0 ? 1L : 2L}".repeat(101)),
    )
    .unwrap();
    let mut outputs = vec![];
    for (tool, mut compiler) in [("javac", jdk("javac")), ("ravac", ravac())] {
        let out = w.0.join(tool);
        success(
            compiler
                .args(["--release", "21", "--enable-preview", "-d"])
                .arg(&out)
                .arg(&file),
        );
        let class = fs::read(out.join("Main.class")).unwrap();
        assert_eq!(&class[4..8], &[255, 255, 0, 65]);
        outputs.push(
            success(
                jdk("java")
                    .args(["--enable-preview", "-Xverify:all", "-cp"])
                    .arg(&out)
                    .arg("Main"),
            )
            .stdout,
        );
    }
    assert_eq!(outputs[0], outputs[1]);
    fs::write(
        &file,
        r#"class Main { String f() { return STR."value"; } }"#,
    )
    .unwrap();
    let disabled = ravac()
        .args(["--release", "21", "-XDrawDiagnostics"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(!disabled.status.success());
    assert!(
        String::from_utf8_lossy(&disabled.stderr)
            .contains("compiler.misc.feature.string.templates")
    );
    fs::write(&file, r#"class Main { String f(StringTemplate.Processor p) throws Throwable { return (String)p."value"; } }"#).unwrap();
    assert!(
        !ravac()
            .args(["--release", "21", "--enable-preview"])
            .arg(&file)
            .output()
            .unwrap()
            .status
            .success()
    );
}
