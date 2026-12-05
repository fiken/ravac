mod common;
use common::{Workspace, jdk, ravac, success};
use std::{fs, path::Path, process::Command};

#[test]
fn platform_versions_processors_locations_and_close_follow_the_provider() {
    let work = Workspace::new("platform-provider");
    let w = &work.0;
    let services = w.join("spi/META-INF/services");
    fs::create_dir_all(&services).unwrap();
    fs::write(
        services.join("com.sun.tools.javac.platform.PlatformProvider"),
        "Custom",
    )
    .unwrap();
    fs::write(w.join("Custom.java"), r#"
import java.nio.file.*;
import java.util.*;
import javax.annotation.processing.*;
import javax.lang.model.SourceVersion;
import javax.lang.model.element.*;
import javax.tools.*;
import com.sun.source.util.Plugin;
import com.sun.tools.javac.platform.*;

public class Custom implements PlatformProvider {
    public Iterable<String> getSupportedPlatformNames() { return List.of("custom"); }
    public PlatformDescription getPlatform(String name, String arg) throws PlatformNotSupported {
        if (arg.equals("bad")) throw new PlatformNotSupported();
        String[] spec = arg.split(":");
        return new PlatformDescription() {
            StandardJavaFileManager fm = ToolProvider.getSystemJavaCompiler().getStandardFileManager(null, null, null);
            public JavaFileManager getFileManager() {
                try { fm.setLocationFromPaths(StandardLocation.CLASS_PATH, List.of(Path.of("lib"))); }
                catch (Exception e) { throw new RuntimeException(e); }
                return fm;
            }
            public String getSourceVersion() { return spec[0]; }
            public String getTargetVersion() { return spec[0]; }
            public List<String> getAdditionalOptions() { return List.of("-Xlint:-options"); }
            public List<PluginInfo<Plugin>> getPlugins() { return List.of(); }
            public List<PluginInfo<Processor>> getAnnotationProcessors() {
                return List.of(new PluginInfo<Processor>() {
                    public String getName() { return "gen"; }
                    public Map<String,String> getOptions() { return Map.of("arg", spec[1]); }
                    public Processor getPlugin() { return new Generate(); }
                });
            }
            public void close() throws java.io.IOException { fm.close(); System.out.println("closed"); }
        };
    }
    @SupportedAnnotationTypes("*") @SupportedOptions("arg")
    public static class Generate extends AbstractProcessor {
        public SourceVersion getSupportedSourceVersion() { return SourceVersion.latestSupported(); }
        public boolean process(Set<? extends TypeElement> types, RoundEnvironment round) {
            if (round.processingOver()) {
                try (var out = processingEnv.getFiler().createResource(StandardLocation.CLASS_OUTPUT, "", "value").openWriter()) {
                    out.write(processingEnv.getOptions().get("arg"));
                } catch (Exception e) { throw new RuntimeException(e); }
            }
            return false;
        }
    }
}"#).unwrap();
    let exports = "--add-exports=jdk.compiler/com.sun.tools.javac.platform=ALL-UNNAMED";
    success(
        jdk("javac")
            .current_dir(w)
            .args([exports, "-d", "spi", "Custom.java"]),
    );
    fs::write(
        w.join("Value.java"),
        "public class Value { public static final int N = 42; }",
    )
    .unwrap();
    success(
        jdk("javac")
            .current_dir(w)
            .args(["-d", "lib", "Value.java"]),
    );
    fs::write(w.join("Use.java"), "public class Use { int n = Value.N; }").unwrap();
    let compile = |mut cmd: Command, release: &str, mode: &str, dest: &Path| {
        fs::create_dir_all(dest).unwrap();
        cmd.current_dir(w)
            .arg("-J--class-path=spi")
            .arg(format!("-J{exports}"))
            .args(["--release", release, "-classpath", "missing", mode, "-d"])
            .arg(dest)
            .arg("Use.java")
            .output()
            .unwrap()
    };
    for (n, release, mode) in [
        (0, "custom:11:alpha", "-proc:full"),
        (1, "custom:8:beta", "-proc:none"),
        (2, "custom:11:gamma", "-proc:only"),
        (3, "custom:bad", "-proc:none"),
    ] {
        let reference = w.join(format!("javac{n}"));
        let actual = w.join(format!("ravac{n}"));
        let expected = compile(jdk("javac"), release, mode, &reference);
        let found = compile(ravac(), release, mode, &actual);
        assert_eq!(
            found.status.code(),
            expected.status.code(),
            "{}",
            String::from_utf8_lossy(&found.stderr)
        );
        assert_eq!(found.stdout, expected.stdout);
        assert_eq!(found.stderr, expected.stderr);
        assert_eq!(expected.status.success(), n != 3);
        assert_eq!(
            fs::read(actual.join("value")).ok(),
            fs::read(reference.join("value")).ok()
        );
        let class = |dir: &Path| {
            fs::read(dir.join("Use.class"))
                .ok()
                .map(|bytes| u16::from_be_bytes([bytes[6], bytes[7]]))
        };
        assert_eq!(class(&actual), class(&reference));
        assert_eq!(
            class(&actual),
            match n {
                0 => Some(55),
                1 => Some(52),
                _ => None,
            }
        );
    }
}
