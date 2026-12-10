# ravac

ravac is a compiler for the Java programming language, written in Rust. It takes javac's command-line options, reads JDK class libraries and JARs, and writes JVM class files. The goal is the same class files and diagnostics as javac.

ravac is very fast. It is a native binary with no JVM startup or warmup, and on Unix it compiles method bodies in parallel worker processes.

> **Status: experimental.** ravac compiles large real-world code bases and passes the OpenJDK javac test suite (see [Testing](#testing)), but it is young. Verify its output before you rely on it in production builds.

ravac is written with AI coding agents (OpenAI Codex and Claude Code). Correctness is checked by testing against javac, not by line-by-line human review.

## Building

You need a Rust toolchain with edition 2024 support. At runtime ravac needs a JDK for the class library; it is tested with JDK 21 and 25.

```sh
cargo build --release
target/release/ravac -d out examples/mutual/Main.java examples/mutual/Worker.java
java -Xverify:all -cp out demo.Main
```

The example prints `18` and `5`.

ravac is tested on macOS and Linux. Windows is untested, and there ravac compiles serially.

## Usage

ravac is used like javac:

```sh
ravac -d out -cp lib/a.jar:lib/b.jar --release 21 @sources.txt
```

ravac reads the JDK's class library from `JAVA_HOME`, or from `--system`. By default it targets the Java version of that JDK, up to Java 25. `--release 8` through `--release 25` select the class file version and JDK API, reading older APIs from the JDK's `lib/ct.sym`.

Supported options include:

- **Paths:** `-cp`/`--class-path`, `--source-path`, `-d`, `-s`, `-implicit:none`, `@argfiles`
- **Modules:** `--module-source-path`, `-p`/`--module-path`, `--module-version`, `--add-modules`, `--add-exports`. ravac compiles one named module per invocation.
- **Code generation:** `--release`, `-g`, `-g:none`, `-g:{lines,vars,source}`, `-parameters`
- **Source encoding:** `-encoding` (default UTF-8). UTF-8, UTF-16, UTF-16BE, UTF-16LE, US-ASCII, ISO-8859-1 and Windows-1252 are supported.
- **Warnings:** `-Xlint` with categories such as `cast`, `deprecation`, `dep-ann`, `unchecked`, `rawtypes`, `overrides`, `lossy-conversions` and `auxiliaryclass`, plus `@SuppressWarnings`, `-Werror`, `-nowarn`, `-Xmaxerrs` and `-Xmaxwarns`
- **Diagnostics:** javac's `file:line: error: message` format, `-Xdiags:verbose` and `-XDrawDiagnostics`

`ravac --help` lists all options.

Set `RAVAC_JOBS` to control parallelism: unset or `0` selects automatically, `1` compiles serially, and `N` uses `N` worker processes.

## Maven

The Maven Compiler Plugin can run ravac as an external compiler. No extra plugin is needed:

```sh
mvn compile -Dmaven.compiler.fork=true -Dmaven.compiler.executable=/path/to/ravac
```

You can also set `<fork>` and `<executable>` in the POM. The plugin checks the compiler version first. For that reason `ravac -version` prints `javac <JDK version> (ravac <version>)`: build tools parse the javac version string. ravac is not javac and is not made by Oracle.

## Annotation processors

`-processor`, `--processor-path`, `-proc:full`, `-proc:only` and `-Akey=value` work as in javac. When annotation processing is requested, ravac starts a JVM, and the processors run with the JDK's own JSR 269 implementation. ravac then compiles the original and generated sources. Builds without annotation processing do not start a JVM.

## Limitations

- ravac is a command-line compiler only. It does not provide the `javax.tools` compiler API, and javac plug-ins (`-Xplugin`) are not supported.
- Without `-XDrawDiagnostics`, ravac stops type-checking a method body at its first error, so it can report fewer errors than javac.
- Class files are not byte-identical to javac's. Constant pool order and some instruction sequences differ.
- Java 25 is the newest supported version.

## Testing

```sh
cargo test
```

The tests need JDK 21 or newer on `PATH` or in `JAVA_HOME`. The integration tests compile programs with both ravac and javac, run both with `java -Xverify:all` and compare the results.

ravac also runs the OpenJDK javac test suite (`test/langtools/tools/javac`) through jtreg, with ravac in place of javac. All active tests pass:

| JDK | Tests passed | Ignored by jtreg |
|---|---:|---:|
| 21 GA | 3,747 | 9 |
| 25 GA | 3,931 | 4 |

[bench/README.md](bench/README.md) explains how to run the suite and the benchmarks. [ARCHITECTURE.md](ARCHITECTURE.md) describes how the compiler works.

## Contributing

Bug reports and feature requests are welcome as [GitHub issues](https://github.com/fiken/ravac/issues). We do not accept pull requests at this time. See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Copyright © 2026 Fiken AS.

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Java and OpenJDK are trademarks or registered trademarks of Oracle and/or its affiliates. Other names may be trademarks of their respective owners. ravac is an independent project. It is not affiliated with, sponsored by or endorsed by Oracle, and it has not been tested with the Java SE Technology Compatibility Kit (TCK).
