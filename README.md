# ravac

Ravac is a Java compiler written in Rust. It resolves types and member signatures across source files. By default it emits JVM bytecode for the version of the JDK in `JAVA_HOME`, up to Java 25. A source file can contain multiple top-level types. Compile sources together or use `-cp` for compiled classes in directories and JARs. Ravac finds source dependencies on `--source-path`, or on the classpath when no source path is specified. With `-implicit:none`, it writes class files only for explicitly listed sources. Select the JDK for system module lookup with `JAVA_HOME` or `--system`. When compiling on the classpath, use `--add-modules` to include additional system modules and `--add-exports module/package=ALL-UNNAMED` to access an internal package.

```sh
cargo build --release
target/release/ravac -d out examples/mutual/Main.java examples/mutual/Worker.java
java -Xverify:all -cp out demo.Main
```

The example prints `18` and `5` on separate lines. `Main` creates a `Worker` and calls `compute` with two different values. One branch calls back into `Main.twice`.

With `JAVA_HOME` set, `--release 8` through `--release 25` select the class file version and JDK API, up to the installed JDK version. For earlier releases, ravac reads API signatures from the JDK's `lib/ct.sym`. It reads the JDK's own classes from `lib/modules`, falling back to `jmods` when the runtime image is absent. From `--release 25`, inner class constructors null-check their enclosing instance, as in javac 25.

Ravac compiles one named module per invocation. With `--module-source-path src -d out`, it reads the module descriptor from `src/<module>/module-info.java` and writes class files to `out/<module>`. Specify the module root as `module=path` or use `*` for the module directory in the path. Use `-p` or `--module-path` for module dependencies and `--module-version` to set the version in `module-info.class`.

Source encoding defaults to UTF-8. `-encoding name` also applies to sources on the source path and in JARs. Supported encodings include UTF-8, UTF-16, UTF-16BE, UTF-16LE, US-ASCII, ISO-8859-1 and Windows-1252.

Java identifiers follow the JDK 21 character tables. For example, `€price` is a valid field name, and `a\u200db` and `ab` name the same variable. A `char` literal can contain an unpaired UTF-16 surrogate. An unpaired surrogate in a string literal or text block produces a compilation error.

Ravac includes source file names and line numbers by default. Use `-g` to include local variables and generic signatures, `-g:vars,lines,source` to select debug information or `-g:none` to omit it.

`-Xlint:cast` warns about redundant casts. `-Xlint:overrides` warns when a class overrides `equals` without declaring or inheriting a matching `hashCode`, and when an override switches between array and varargs parameters. `-Xlint:lossy-conversions` warns about compound assignments that may lose precision. `-Xlint:auxiliaryclass` warns about auxiliary classes used outside their source file.

Like javac, ravac reports an inapplicable method call at the incompatible argument when possible. Use `-Xdiags:verbose` for the full explanation. Full explanations are the default with `-XDrawDiagnostics`.

From source level 9, ravac warns when a declaration has a Javadoc `@deprecated` tag without the `@Deprecated` annotation. Use `-Xlint:dep-ann` to enable the warning on Java 8 or `@SuppressWarnings("dep-ann")` to suppress it locally.

`-Xlint:unchecked` reports source positions for unchecked conversions, raw type calls and generic varargs, among other warnings. `@SuppressWarnings("unchecked")` suppresses them in the declaration. `-Werror` turns warnings into compilation errors. `-nowarn` and `-Xlint:none` suppress optional warnings. `-Xmaxerrs N` and `-Xmaxwarns N` limit the number of errors and warnings displayed (default 100 each, 0 for unlimited).

Use `-parameters` when frameworks read parameter names via reflection.

## Maven

The Maven Compiler Plugin can run ravac as an external compiler.

```sh
mvn compile -Dmaven.compiler.fork=true -Dmaven.compiler.executable=/path/to/ravac
```

You can also set `<fork>` and `<executable>` in the POM. The plugin queries `-version` first. Ravac responds with `javac <JDK-version> (ravac <version>)`. Errors and warnings use javac's format, `file:line: error: message`, followed by the source line and a caret so Maven can display the location. Errors without a source position start with `error: ravac:`. Use `-XDrawDiagnostics` or `--diags=layout=…` to select other formats.

Without `-XDrawDiagnostics`, ravac stops compiling a class at the first type error in a method body, so javac may report more errors.

## Annotation processors

`-processor name` selects processors. With `--processor-path directory-or-jar` or `-proc:full`, ravac can also discover them via `META-INF/services/javax.annotation.processing.Processor`. The processor path defaults to the classpath. Pass processor options with `-Akey=value` and select the output directory for generated Java sources with `-s directory`.

When annotation processing is requested, ravac starts a JVM from `JAVA_HOME` or `PATH`. Processors run with the JDK's JSR 269 implementation and language model. Ravac then compiles the original and generated Java sources. `-proc:only` stops after the processing rounds. Ordinary builds run in Rust.

`-Xplugin:name` looks up javac plugins through the JDK's `ServiceLoader`. Running a discovered plugin requires a `JavacTask`, which ravac does not yet provide.

## Verification

Run `cargo test` with JDK 21 or newer on `PATH`, or set `JAVA_HOME`. Integration tests compare standard output against `javac --release 21`, run both programs with `java -Xverify:all` and exercise both source file orders.

Ravac built all 132 production sources in commons-asic and all 6,571 in a multi-module application at the verified revisions. Javac compiled their tests against ravac's output. Maven ran the tests and packaged the application with its web resources. [Build commands and compilation times](bench/README.md)

The [architecture notes](ARCHITECTURE.md) describe the compiler's implementation.
