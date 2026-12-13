# Architecture

Ravac is a single Rust crate that reads Java sources and writes class files. These notes describe its compilation pipeline, known limitations and planned structure.

## Compilation pipeline

1. **Options and setup** (`main.rs`, `versions.rs`, `phases.rs`). `run` parses the command line and builds `classpath::Libraries` for the JDK and classpath.
2. **Reading and tokenization** (`encoding.rs`, `syntax/unicode.rs`, `syntax.rs`). Ravac decodes and tokenizes sources in parallel from 64 files. Each token is an `(offset, &str)` pair. A file's token list occupies dedicated `mmap` pages (`syntax/words.rs`) returned to the system after parsing. mimalloc cannot reuse freed medium-sized blocks for the syntax tree's small allocations.
3. **Parsing** (`syntax.rs`, `syntax/`). `Parser` builds `Class`, `Method`, `Stmt` and `Expr` nodes. It resolves type names using `Lookup` and `Imports` and lowers enums, records and local classes into synthetic members and statements. Syntax errors include source positions and javac diagnostic keys. Inside blocks, parsing resumes after errors as in `JavacParser` (`skip`, `doRecover`).
4. **Class table** (`classpath.rs`, `classpath/`). `Classes` collects source classes and lazily loads class files from directories, JARs, `jmods` and `ct.sym`. Opening a JAR retains only its class packages. Its first lookup loads names and entries (`classpath/archive.rs`). Source and loaded classes share the `syntax::Class` representation.
5. **Class compilation** (`compile.rs`, `compile/`). `compile::compile` processes one class at a time. Builds of 32 files or more can fork children that compile separate subsets from a copy-on-write snapshot (`parallel.rs`). The parent recompiles files with diagnostics. `Context` checks types, analyzes flow and writes bytecode to `classfile::Code` in one pass. Lambdas and overload resolution use speculative compilation (`compile/probes.rs`). Generic inference uses a JLS 18 solver in `compile/infer.rs`, falling back to the older implementation in `compile/generics.rs` when needed.
6. **Encoding and writing** (`classfile.rs`, `classfile/`, `output.rs`). Ravac encodes the constant pool, stack map frames and attributes, then commits the output files together.

### Deferred method bodies

When a build is likely to fork, the parser skips eligible method and constructor bodies (`Source::defer_bodies`) to reduce work in the parent before fork. Serial builds of 32 files or more (`parallel::defers`) also defer bodies, keeping only one file's bodies in memory at a time. `Parser::deferrable_body` checks tokens and excludes bodies containing classes, annotations, `assert`, `_` or `&`, bodies in local and anonymous classes, and enum constructors. It saves parser state in a `DeferredBody` and leaves an empty `syntax::Body` on the method.

Immediately before a file compiles, `Reparse::fill_bodies` (`main.rs`) fills the bodies. `Source::for_bodies` tokenizes only the bodies and `Source::parse_bodies` parses them using the saved state. This happens in the child, or in the parent for files it compiles itself. When a file finishes without diagnostics in serial mode, ravac encodes its classes, sends them to a writer thread and releases the bodies (`EarlyOutputs`, `Streaming`). A failed build removes the new files. A Lower error requiring a phase schedule restarts the build.

If a body produces anything beyond statements and positions for call and type arguments (errors, warnings unrelated to type uses, or new classes), the child marks the file dirty. In the parent this triggers a restart without deferral. Ravac also restarts if compilation stops before the bodies, for example on declaration errors, if an expected fork does not occur, or if it reads an unfilled body (the `UnfilledBody` panic). `compile_sources` returns `Outcome::Restart(Reason)` for these, and `run` (`main.rs`) starts the next round. Between `restart::defer` and `restart::settle` any return restarts the round, and diagnostics are held (`console::hold`) so restarting produces no duplicate output.

With deferred bodies the parent validates declaration annotations (`annotation::attribute` and `annotation::check`) after fork while children compile. If validation reports anything or changes `Classes::noise`, ravac restarts without deferral and validates the annotations before fork.

### Limits of deferral

- Body errors or warnings cause a second parse, repeating the parent's parsing work.
- `-XDrawDiagnostics`, non-default lint categories, annotation processing, modules, source levels below 14 and several other options disable deferral (see `splittable` and `defer` in `main.rs`). The parent then parses everything.
- Code that reads `Method::body` before the body loop triggers a restart or a lost child. Recovery costs time and preserves the result.
- Set `RAVAC_DEFER=0` to disable deferral.

### Supporting modules

- `diagnostics.rs` formats javac-compatible messages. `lint.rs` and `lint/` handle `-Xlint` categories.
- `processing.rs` starts a JVM for annotation processors and then compiles generated sources.
- `phases/schedule.rs` reproduces javac's phase order for `--should-stop` and compilation policies.
- The parser, class table and code generator share `annotation.rs`, `constant.rs` and `signature.rs`.

## Invariants

- Match javac's class files byte for byte where possible and always pass `java -Xverify:all`.
- Behavior-preserving refactors should produce byte-identical class files to the previous ravac on a large real-world build.
- Diagnostics follow source argument order even when reads run in parallel.

## Known limitations

- Type checking, flow analysis and code generation share a pass. Type checking an expression also generates code.
- Names and types use owned strings (`Type::Object(String)`) without interning.
- `Class` and `Classes` use `Rc` and `RefCell`. Parsing and hierarchy construction run on one thread. Body compilation uses fork. At fork no other thread may be alive except the main thread waiting for the compiler thread (checked in debug builds), since a child could inherit a lock the thread holds. Any state the parent reads after the body loop must count as noise (`Noise` in `main.rs`, `Classes::noise`) or changes in children are lost. `Classes::noise` names every field, so a new field must be classified.
- Errors use `Result<T, String>` with a separate channel for positioned diagnostics (`BodyDiagnostic`).
- Several functions are particularly long, including `Parser::members`, `compile_sources`, `Parser::expression` and `Context::statement`.

## Planned structure

Each step reduces the work needed for the next.

1. Split the lexer, tree, types and parser into modules. Move flags and the driver out of `main.rs`.
2. Use one diagnostic type with a key, position and arguments.
3. Intern symbols and types. Give source and loaded classes separate types behind a common lookup interface.
4. Separate parsing, name resolution and lowering.
5. Run type checking, flow analysis and code generation as separate passes over a typed tree.
6. Make the class table thread-safe and compile method bodies in parallel.

## Tests and measurements

- Integration tests in `tests/` compare results with javac on the JVM. Group new tests by topic in separate files using `tests/common/mod.rs`.
- `bench/openjdk_jtreg.py` runs OpenJDK's javac tests. The passing tests appear in `bench/openjdk-21-passed.txt` so `git diff` shows regressions. Update this list only on `main`.
- `bench/README.md` describes performance measurements. Use `cargo build --profile profiling` for a release build with symbols.
- `tools/` contains version-controlled helper scripts. Keep downloads and runs in the Git-ignored `work/` directory.
