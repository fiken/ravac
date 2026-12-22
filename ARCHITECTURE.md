# Architecture

ravac is a single Rust crate that reads Java sources and writes class files. This is an introduction to how it is put together.

## Overview

```
sources → headers → parsing → Enter → body loop → report → class files
```

All steps share a class table with the classes from the sources, the classpath and the JDK.

ravac follows javac's phases and borrows many of its names, such as Enter, Attr and Flow. This makes it easier to match javac's behavior and the order of its error messages.

## From source to class file

`main.rs` reads the command line and the source files, then starts a compilation round. `session.rs` runs the steps of the round:

1. **Headers** (`session/headers.rs`). Finds the declared classes and resolves their supertypes, so that names can be looked up during parsing.
2. **Parsing** (`session/parse.rs`, `syntax/`). Builds a syntax tree of classes, methods, statements and expressions. The parser also resolves type names and turns enums, records and local classes into simpler constructs.
3. **Enter** (`session/enter.rs`). Puts the source classes in the class table and checks their declarations.
4. **Body loop** (`session/bodies.rs`, `compile/`). Compiles one class at a time. Type checking, flow analysis and bytecode generation happen in the same pass.
5. **Report** (`session/report.rs`, `session/write.rs`). Prints diagnostics in javac's order and writes the class files.

Sometimes a round has to start again with changed inputs, for example when class lookup finds more source files to compile. `restart.rs` lists the reasons.

## Main parts

| Path | Responsibility |
|---|---|
| `options.rs`, `arguments.rs` | Command line options |
| `syntax/` | Lexer, parser, syntax tree and the `Type` model |
| `classpath/` | Class table. Loads classes on demand from directories, JARs and the JDK |
| `types/` | Type relations such as subtyping, capture and least upper bound, like javac's `Types` |
| `compile/` | Type checking, overload resolution, flow analysis and code generation |
| `compile/infer/` | Type inference, following chapter 18 of the Java language specification |
| `classfile/` | Constant pool, stack map frames, attributes and class file encoding |
| `annotation/`, `module/`, `lint/` | Annotations, modules and `-Xlint` warnings |
| `diagnostics/`, `messages.rs` | Error messages in javac's format, with texts read from the JDK |
| `phases/` | javac's phase order for `--should-stop` and compile policies |
| `processing.rs` | Runs annotation processors in a JVM, then compiles the generated sources |
| `parallel.rs` | Parallel compilation |
| `output.rs` | Writes the class files to disk |

Classes from source and from class files share one representation, `syntax::Class`. The rest of the compiler rarely needs to know where a class came from.

## Why it is fast

**Parallel compilation.** On Unix, builds of 32 files or more can be split between forked child processes. Each child starts with a copy-on-write snapshot of the class table and compiles its own share of the files. The parent collects the results in serial order and recompiles files that produced diagnostics, so the output is the same as in a serial build. `RAVAC_JOBS` sets the number of children, and `RAVAC_JOBS=1` turns forking off.

**Deferred method bodies.** In larger builds, the parser skips most method bodies at first. Each body is parsed just before its file is compiled, usually in a child process. This leaves less work for the parent and uses less memory. If a deferred body turns out to need something from the whole build, such as reporting an error, the round restarts with all bodies parsed up front. Lints whose warnings follow the order classes load in (`Lint::keeps_load_order`) also restart, with no classes loaded, if there is anything to report in that order. `RAVAC_DEFER=0` turns deferral off.

**Lazy loading.** ravac reads classes from the classpath and the JDK only when they are needed.

## Rules the code depends on

- Match javac's behavior, also where it differs from the language specification. Class files must pass `java -Xverify:all`.
- Diagnostics come in the same order whether the build runs in parallel or not.
- When ravac forks, no other thread may run except the main thread, which waits for the compiler thread. Otherwise a child could inherit a locked lock.
- State that the parent reads after the body loop must be part of `Noise` (`session/bodies.rs`) or `ClassNoise` (`classpath.rs`). Otherwise changes made in a child are lost.

## Tests

The tests in `tests/` compile programs with both ravac and javac and compare the results. [bench/README.md](bench/README.md) covers the OpenJDK and ECJ test suites, the benchmarks and how to check a refactor.
