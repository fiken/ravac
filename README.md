# Ravac

## What?

ravac is a fast compiler for the Java programming language, written in Rust.

## Is it fast?

Yes. Expect 5–20× faster compilation than javac.

For instance, spring-core (738 source files) takes about 2 seconds to compile with a cold javac and 0.6 seconds with a warm one. ravac uses about 110 ms. See the [benchmarks](bench/README.md#results).

## Does it work?

ravac tries to match javac, also where javac differs from the Java language specification. It passes all active tests in the OpenJDK javac test suite (JDK 21 and 25) and is checked against javac on about 13,000 test cases from the Eclipse compiler (ECJ). It can still fail on your code. Verify its output before you rely on it in production builds.

javac plug-ins and tools that reach into javac internals (Lombok, Error Prone and the like) do not work. Standard annotation processors do: ravac runs them in a JVM.

Other gotchas:

- Without `-XDrawDiagnostics`, ravac stops type-checking a method body at its first error, so it can report fewer errors than javac.
- Class files are not byte-identical to javac's. Constant pool order and some instruction sequences differ.
- `-h` is accepted, but native header files are not generated.
- Java 25 is the newest supported version.
- Windows is untested. If ravac works there, it compiles serially.

ravac is written with AI coding agents. Correctness is checked by testing against javac, not by line-by-line human review.

## Installation

```sh
brew install fiken/tap/ravac
```

Or with Cargo:

```sh
cargo install --git https://github.com/fiken/ravac
```

ravac needs a JDK for the class library. It reads it from `JAVA_HOME`, or from `--system`. JDK 21 and 25 are tested.

## Get started

### Command line

ravac takes javac's options. `ravac --help` lists them.

```sh
ravac -d out -cp lib/a.jar:lib/b.jar --release 21 @sources.txt
```

### Maven

```sh
mvn compile -Dmaven.compiler.fork=true -Dmaven.compiler.executable="$(which ravac)"
```

Or in the POM:

```xml
<properties>
  <maven.compiler.fork>true</maven.compiler.fork>
  <maven.compiler.executable>/path/to/ravac</maven.compiler.executable>
</properties>
```

### Gradle

Gradle only accepts a compiler that sits in a JDK home. Make one from links, with ravac as `bin/javac`:

```sh
mkdir -p ~/.ravac-jdk/bin
ln -s "$JAVA_HOME"/bin/* ~/.ravac-jdk/bin/
ln -s "$JAVA_HOME"/{conf,lib,release} ~/.ravac-jdk/
ln -sf "$(which ravac)" ~/.ravac-jdk/bin/javac
```

Then in `build.gradle`:

```groovy
tasks.withType(JavaCompile).configureEach {
    options.fork = true
    options.forkOptions.executable = "${System.getProperty('user.home')}/.ravac-jdk/bin/javac"
}
```

## Building

You need a Rust toolchain with edition 2024 support.

```sh
cargo build --release
target/release/ravac -d out examples/mutual/Main.java examples/mutual/Worker.java
java -cp out demo.Main
```

[ARCHITECTURE.md](ARCHITECTURE.md) describes how the compiler works.

## Testing

```sh
cargo test
```

The tests need JDK 21 or newer on `PATH` or in `JAVA_HOME`. They compile programs with both ravac and javac and compare the results. [bench/README.md](bench/README.md) explains how to run the OpenJDK and ECJ test suites and the benchmarks.

## Contributing

Bug reports and feature requests are welcome as [GitHub issues](https://github.com/fiken/ravac/issues). We do not accept pull requests at this time. See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Copyright © 2026 Fiken AS.

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Java and OpenJDK are trademarks or registered trademarks of Oracle and/or its affiliates. Other names may be trademarks of their respective owners. ravac is an independent project. It is not affiliated with, sponsored by or endorsed by Oracle, and it has not been tested with the Java SE Technology Compatibility Kit (TCK).
