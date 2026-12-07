# Ravac benchmarks

The reference workload is Digdir's Java 21 `commons-asic` module at commit `811da8c5` (tag `1.0.2`). It has 34 handwritten production sources, 98 JAXB-generated sources, 13 compile-time JARs and 48 tests. The handwritten code uses inheritance, generics, overloads, lambdas, method references and try-with-resources. The high proportion of generated code makes this representative of libraries built on XML schemas. [Source](https://github.com/felleslosninger/efm-asic/tree/811da8c5acea362ee457131fd8866332ba0e2d64)

## Running the benchmark

Use Python 3.9+, Git, JDK 21, Maven and Maven Daemon (`mvnd`). Set `JAVA_HOME` and put `mvn` and `mvnd` on `PATH`. An existing local clone containing the revision also works. [Maven and Maven Daemon](https://maven.apache.org/download.cgi)

```sh
git clone https://github.com/felleslosninger/efm-asic.git ../efm-asic
python3 bench/compile.py ../efm-asic --output results.json
```

The script checks out the pinned revision in a temporary clone. Maven fetches dependencies and runs the tests before timing begins. All timed builds run offline. Use `--warmups 1 --runs 1` for a quick check.

## What the timings include

Each round runs `javac` directly, `mvn compile` in a fresh JVM and `mvnd compile` in a JVM shared across rounds. Wall time includes process startup and ends when the command returns. Source edits and output verification take place outside the timed interval.

| Scenario | Work measured |
|---|---|
| `javac.clean` | Start a compiler process with `--release 21 -g -encoding UTF-8` and an empty output directory. All 132 Java sources and the compile classpath are ready at startup. |
| `clean` | Maven starts without `target/`, generates JAXB sources and compiles the module. |
| `noop` | Repeat the Maven command immediately after a successful build. Verify that Maven skips compilation. |
| `body` | Change the body of `MimeType.toString()`, rebuild and verify that the class file changes. |
| `signature` | Add a varargs parameter to `SignatureMethod.getMessageDigestAlgorithm()`. All four existing call sites remain valid source but need new bytecode. Check all four. |

Direct `javac` receives the full source list. Maven selects sources for rebuilds. Clean builds start with empty output and a warm filesystem cache. The default run discards three warmups and reports the median and nearest-rank p95 over 20 rounds. JSON includes individual times in milliseconds, compiled source counts and tool versions.

## Baseline, December 2, 2026

Apple M5 Max, macOS 27.2.1, Oracle JDK 21. Standalone Maven was 3.9.11. Maven Daemon 1.0.6 used its bundled Maven 3.9.16.

| Wall time in ms (median / p95) | Clean build | No changes | Method body | Signature |
|---|---:|---:|---:|---:|
| `javac` direct | 770 / 882 | – | – | – |
| `mvn compile` | 1,843 / 2,178 | 834 / 1,034 | 1,528 / 1,714 | 1,505 / 1,796 |
| `mvnd compile`, warm | 292 / 352 | 124 / 143 | 247 / 303 | 247 / 340 |

Both Maven variants recompiled all 132 files after either edit. Halving the median warm build time after a method edit would save about 123 ms on this machine. [Raw measurements](baseline.json)

## Full production build with ravac

Run `cargo build --release` and `python3 bench/verify_commons.py ../efm-asic` with JDK 21. Maven generates the JAXB sources in a temporary clone. Ravac compiles all handwritten and generated production sources in one process with only external dependencies on the classpath. Maven then compiles tests with javac and runs them with `-Xverify:all`.

## Multi-module application benchmark

The historical JDK 25 workload included modules for NullAway models, value types, a domain model and a service. Ravac compiled production sources against each module's external dependencies. Maven ran AutoService with `-proc:only` to generate the service registration. Control builds with and without the service confirmed that NullAway used the model for `StringUtils.trimToNull`. Javac compiled tests against ravac's output and Maven ran the ten tests with JVM verification.

Ravac compiled the entire domain model in one process using the two preceding modules, packaged from ravac output and installed in the temporary clone's Maven repository. The JVM loaded every generated model class with `-Xverify:all`. Javac compiled the test sources against those classes and Maven ran the original module test suite.

The service build compiled all 5,206 production sources against the ravac-built model. The JVM verified every class file. The service test run used javac and Surefire on an available local port.

A separate run compiled test sources with ravac, built web resources before service tests, ran the full Java test suite and packaged the application with Maven. The packaged ZIP contained the service JAR from the ravac build.

### Timing a prepared module

Use a Git checkout with the module's sources in `src/main/java`, and its compile classpath in `target/compile-cp.txt` (one path-separated line). Set `JAVA_HOME` to JDK 25 and build ravac with `cargo build --release`.

```sh
python3 bench/compile_module.py /path/to/checkout --module service --output timings.json
```

Each round starts a new compiler process with an empty output directory. The script rotates compiler order, discards warmups and records samples and medians. Timing excludes Maven, tests, resource generation and class file checks. Both compilers receive `-parameters`. Javac uses `--release 25 -proc:none -g:none`. In the historical comparison ravac emitted Java 21 class files with JDK 25 on the classpath. Use `--baseline /path/to/previous/ravac` to include an earlier compiler in the same round.

For a one-file build, first populate `target/classes`. For example, `--body-edit example/Report.java old-format new-format` changes a string literal in a temporary source copy. The original text must occur once. The script compiles the copy against the module's classes and checks that the replacement text appears in the bytecode.

Median over five rounds after one warmup, Apple M5 Max, macOS 27.2.1, OpenJDK 25.0.4, December 3, 2026.

| Compilation | Ravac before (`b034e50`) | Ravac after (`1257158`) | Javac |
|---|---:|---:|---:|
| All 5,206 files | 30.84 s | 6.60 s | 14.72 s |
| One edited file | 382 ms | 336 ms | 724 ms |

Profiling showed repeated filesystem lookups to distinguish directories from JARs. Checking once per classpath entry and reusing the class name during lookup reduced median full-module time by 79%. [Full-module samples](service-clean.json) and [one-file samples](service-body.json)

### Buffered archive reads and package index

The service module had 444 compile classpath entries plus 69 JDK modules. Ravac began reading several ZIP directory entries per read. After the first full classpath search it recorded which archives contained each Java package. Subsequent searches visited those archives and ordinary directories in their original order.

Five rounds on December 3, 2026, on the same machine and JDK, interleaved with fresh runs of the previous ravac.

| Compilation | Ravac before (`4a19d13`) | Ravac now (`28e5fc0`) | Javac | Reduction from previous ravac |
|---|---:|---:|---:|---:|
| All 5,206 files | 5.94 s | 4.95 s | 12.90 s | 17% |
| One edited file | 331 ms | 80 ms | 693 ms | 76% |

A separate `/usr/bin/time -l` run showed peak resident memory rising from 1,220 to 1,227 MiB for the module and from 121 to 127 MiB for one file. All 10,520 class files matched the previous ravac byte for byte. [Full-module samples](service-classpath-clean.json) and [one-file samples](service-classpath-body.json)

### Parallel processing for larger builds

At 64 or more sources, ravac can read and tokenize multiple files concurrently while preserving argument order for diagnostics. Classes in one file share import declarations. Source text is released before bytecode generation. With at least 64 class files ravac can write the next temporary file while renaming the previous one. Release builds use ThinLTO.

Median over five alternating rounds after one warmup on December 3, 2026, on the same machine and JDK.

| Compilation | Ravac before (`7fac75f`) | Ravac now (`3c78c91`) | Javac |
|---|---:|---:|---:|
| All 5,206 files | 5.60 s | 4.63 s | 15.29 s |
| One edited file | 85.1 ms | 86.5 ms | 765.8 ms |

Full-module time fell by 17.4%. A separate `/usr/bin/time -l` run measured peak memory falling from 1,226 to 1,137 MiB. All 10,520 class files matched the previous ravac byte for byte. [Full-module samples](service-parallel-clean.json) and [one-file samples](service-parallel-body.json)

### Allocator, hashing and a smaller syntax tree

Profiling on December 5, 2026 identified costs in `malloc`/`free`, SipHash, class file writes and page faults from a large syntax tree. Ravac adopted mimalloc, Fx hashing for internal tables and four writer threads. The constant pool looks up UTF8 text without allocating. Boxing `Lambda`, `InvocationArgs`, patterns and `LocalDecl` reduced `Expr` from 256 to 112 bytes and `Stmt` from 528 to 240. Service peak memory fell from 1,843 to 1,263 MiB.

Median over five alternating rounds after one warmup on the same machine and JDK 25 with other processes running.

| Module | Sources | Ravac before (`7742bad`) | Ravac now |
|---|---:|---:|---:|
| Model | 1,349 | 977 ms | 604 ms |
| Service | 5,206 | 7,430 ms | 4,369 ms |
| All four modules | 6,571 | 8,441 ms | 5,002 ms |

All 12,881 class files and diagnostics matched the previous ravac byte for byte. All 3,747 active OpenJDK 21 tests passed.

### Forking to compile bodies in parallel

Most time was on the main thread: 2.3 s for method bodies, 0.85 s for parsing and class hierarchy, and 0.4 s for writes. Using threads with `Class` and `Classes` would require changing their `Rc` and `RefCell` ownership. For builds of at least 100 sources this version forked up to 12 children just before body compilation. Each inherits a copy-on-write snapshot, takes file groups from a shared board and sends compiled classes to its writer thread. The parent recompiles files that produced diagnostics, warnings or other relevant state. On failure, the children delete their output. `RAVAC_JOBS=1` disables fork, `RAVAC_JOBS=N` forces N children and `RAVAC_JOBS_STATS=1` prints per-child timings and memory.

Other changes in the same revision included the following.

- Canonicalize source paths in parallel and prefetch imported class files from JARs in parallel before the hierarchy pass.
- Cache `Classes::member_type` lookups and reuse the name just resolved by `named_type` in `qualified_access`.
- Cache the method lookup hierarchy per class.
- Rerun the hierarchy pass only for readers of replaced headers, counting the direct pass as the first round. `RAVAC_CHECK_INCREMENTAL=1` also runs full rounds and checks results match.
- Canonicalize paths only on inode collisions. Cache import package roots across files.
- Exit with `_exit` without freeing the class table.
- Allocate on a separate mimalloc heap in children and avoid writes to inherited pages. Actual private memory fell from 70 to 21 MiB per child.

Median over six alternating rounds after one warmup, 18-core Apple M5 Max, JDK 25, December 5–6, 2026, with other processes running.

| Module | Sources | Time before (`351ebbb`) | Time now (`c1e57dd`) | Peak memory before | Peak memory now |
|---|---:|---:|---:|---:|---:|
| Model | 1,349 | 667 ms | 160 ms | 243 MiB | 115 MiB |
| Service | 5,206 | 4,673 ms | 740 ms | 1,269 MiB | 470 MiB |

Peak memory covers the parent. Background load caused timing variations of ±20 ms.

- **Deferred method bodies.** The parent skips method bodies and children parse their files' bodies just before compilation. Parsing also reuses the import table from the hierarchy pass. Serial parsing fell from about 340 to 165 ms and peak memory by about 200 MiB. Total CPU increased about 4%. Builds with errors restart without deferral. Set `RAVAC_DEFER=0` to disable it.
- **Other serial work.** Workers decode prefetched class files, the parent validates declaration annotations while children compile, and the process skips freeing deferred bodies on exit.
- **CPU during body compilation.** Cache subtype and supertype lookups, functional methods and lambda bridges per interface, and reduce constant pool and memoization key costs. Serial compilation (`RAVAC_JOBS=1`) uses about 15% fewer instructions.
- **Memory.** Token lists occupy dedicated `mmap` pages returned after parsing because mimalloc cannot reuse large freed blocks for small allocations. Lists have exact capacity, files share import names, a compact ZIP reader loads JAR directories, and `Field` shrank from 296 to 176 bytes.

All 12,881 class files and stderr matched serial ravac byte for byte. Cargo and all active OpenJDK 21 and 25 tests gave the same results, including with `RAVAC_JOBS=3` forced. macOS counts read-only inherited pages in each child's `phys_footprint` (about 300 MiB per child), inflating that figure. Eight simultaneous builds use 33–41% more CPU than a single build regardless of fork. Serial skeleton parsing still accounts for about 0.17 s on the service module. More than 12 children brought no gain. Private pages measured with `RAVAC_JOBS_STATS=1` totalled 246 MiB (16–24 MiB per child), about 715 MiB including the parent. Javac 25 took 14–16 s and 3,051 MiB on the same module.

The fork path was exercised only on macOS. Non-Unix platforms compile serially.

### Profile-guided optimization (PGO)

`bench/pgo.sh CHECKOUT [MODULE ...]` builds `target/pgo/release/ravac` using serial compilation of the supplied modules as training data. With no module arguments it trains on the checkout root. Each module needs `target/compile-cp.txt`. The script requires `llvm-profdata` (available in Xcode). With `--cfg ravac_pgo`, ravac writes the profile before `_exit`. The historical measurements trained on the model and service modules.

| Service | Standard | PGO |
|---|---:|---:|
| Time, 12 children | 806 ms | 760 ms |
| Time, `RAVAC_JOBS=1` | 2,928 ms | 2,592 ms |
| Instructions, `RAVAC_JOBS=1` | 49.9 billion | 43.9 billion |
| Binary | 8.7 MB | 10.2 MB |

Median over 16 alternating rounds on December 6, 2026. Class files were byte-identical. Adding Cargo tests to the training set gave the same time. Code absent from the training workload may run more slowly. The PGO binary from `35317c5` matched the standard build on the application (default, `RAVAC_JOBS=1` and `RAVAC_JOBS=3`), the Cargo tests and the OpenJDK 21 and 25 tests, including with `RAVAC_JOBS=3`. Run Cargo tests against it with `RUSTFLAGS="-Cprofile-use=target/pgo/ravac.profdata" cargo test --release --target-dir target/pgo`.

### File write costs

Disabling writes reduced the service build from 775–810 ms to 700 ms. The following experiments explored that cost.

- Writing the same 10,746 class files (78 MB) into existing directories took 46–50 µs per file with one writer (`open` 29, `write` 12, `close` 6), about 520 ms total. Four writers took 220 ms wall time. Twelve took 330 ms and 350 µs per file. Results were the same with `O_TRUNC` instead of `O_EXCL` and with `.noindex` directories.
- Ravac already makes three system calls per file and checks directories once per writer.
- Limiting all children to 2, 3, 4 or 6 concurrent writers using a shared counter took 838, 782, 777 and 774 ms respectively, versus 773–789 ms without a limit.
- Lower writer QoS was slower, taking 837 ms with utility and 968 ms with background.
- The write queue emptied 0–20 ms after each child finished compiling, so children spent little time waiting for writes.
- With writes enabled, the compilation thread in each child used about 10% more CPU and processes were interrupted about three times as often. Six and eight children had the same loss. `fseventsd` and `mds` used about two cores during writes.

The remaining cost was in kernel file creation and system services observing changes, regardless of which process performed the writes.

Other changes reduced body compilation costs. `parameters_for` borrows the parameter list, probes share locals until mutation, constant pool descriptor indices use a bitmap, and ASCII constants bypass CESU-8 checks. Serial service builds fell from 50.5 to 49.9 billion instructions. Wall time stayed within measurement noise.

### Serial work before fork

The parent took about 290 ms before starting children: 72–85 ms for hierarchy, 140–175 ms for parsing and 26–30 ms for checks. Parsing spent 49 ms in `named_type`, 20 ms on annotations, 20 ms in `type_header`, about 20 ms allocating and 17 ms in `memmove`. The hierarchy pass spent 38 ms on imports and 23 ms in `Classes::find`. No single function accounted for a substantial improvement on its own.

Parsing performs lookups through `Classes` (`RefCell`, `Rc`, lazy loading), the thread-local name table and `late` blocks. A threaded parser would need a redesign. Eight forked children parsing separate subsets finished in 72–79 ms versus 190 ms serially.

A prototype had children allocate results in `MAP_SHARED` memory visible to the parent at identical addresses, then used `minherit(VM_INHERIT_COPY)` before forking the body workers. Application output was byte-identical. Parsing fell from about 170 to 82–118 ms. Wall time fell from 768 to 748 ms (10 rounds) and from 811 to 747 ms (14 rounds), a 20–65 ms saving. Parent memory grew from 470 to 570 MiB. The prototype was discarded for the following reasons.

- Shared memory made the body phase more expensive. Fork time rose from 16 to 27–49 ms and checks from 26 to 39 ms. In a 300 MB C test the first fork took 17 ms versus 3 ms and writes cost twice as much.
- Parsing depends on earlier files. `complete_inherited_member_supertypes_across_declarations` failed because the child lacked other files' `index_local_parents` state. Three source-path tests failed because sources loaded implicitly in the child were lost.
- Child changes to pre-fork memory were invisible to the parent. This caused crashes with the hierarchy pass import table and allowed `Rc` counts to drift.
- `minherit` made this path macOS-specific.

A viable implementation needs the hierarchy pass to supply all cross-file inputs (local parents and members, implicit sources) so each file reads frozen state. Body workers need skeletons from every file, requiring results to reach the parent or each child to parse the files it needs.

Two constant pool experiments had no measurable benefit. A fast lookup before `Pool::member_ref` hit 29% of calls, moving the serial service build from 49.72 to 49.82 billion instructions. Doubling initial capacity in writable pools gave 49.74 billion.

### Lazy skeleton parsing in body workers

We measured an alternative in which the parent skips skeleton parsing before fork. Each child would parse its own files plus the files needed for class lookup. The measurements ruled it out without changing the implementation.

Instrumenting `Classes::source_class` in 12 service build workers showed that each looked up classes from 21–30% of the 5,206 files: 350–580 of its own (14–18 ms parse time) and 730–1,100 others (34–43 ms). Each child needed 26–33% of the total parse time. With six children each needed 37–43% of the files, and with two, 74–79%. Of these, 1,219 files were used by one child besides the owner, 770 by two and 67 by all.

A simulation reparsed and cached each skeleton in the child on its first class lookup. Medians over six alternating rounds follow.

| | Current | Simulated |
|---|---:|---:|
| Time per child | 362 ms | 574 ms |
| Of which tokenization and parsing | – | 53 + 108 ms |
| Combined private child memory | 233 MiB | 1,233 MiB |
| Serial parsing in parent | 174 ms | (would be eliminated) |

- Children slowed by 210 ms while the parent saved 174 ms. Inheriting tokens from the parent would bring the net difference close to zero.
- With 12 children, parsing cost twice as much per file as in the parent. The ratios were 1.2 with two children and 1.6 with six, pointing to concurrency as the cost.
- Skeletons (classes, `SourceChecks`, warnings and deferred bodies) occupied 209 MiB shared by all children. With lazy parsing each child would copy a quarter, increasing total memory from about 715 to at least 1,400 MiB.

A hybrid would have the parent parse files imported by at least two others (1,622 files, 47% of parse time) and children parse the rest. Estimated savings were 40–70 ms wall time for 100–200 MiB extra memory. That still required lazy child `source` tables and moving pre-fork checks into the children per file or into the parent after fork. The gain did not justify the work.

Parsing also writes shared state: `index_local_parents` fills `local_members` (also read after `bind`) and `local_parents` for local and anonymous classes. Finding a source on the source path adds it to `sources.pending`, which restarts compilation.

### Small and incremental builds

Typical builds compile a small module or a few changed files against compiled module classes. These workloads sampled N files evenly across the service module and put its compiled classes first on the classpath (445 entries).

For one file, 22 of 36 ms went to opening 444 JARs serially on the first lookup miss, 3.5 ms to `SourcePath::new` comparing each source root with every entry, and 2.4 ms to per-class strings in the JDK image. Process startup and exit accounted for 4 ms.

- Open JARs on eight threads even in small builds. A separate thread starts before path checks and JDK image loading. More threads took the same time and used more CPU and memory (18 threads: 30 ms, 85 ms CPU, 60 MiB).
- Look up source roots in a table. `Image::contents` allocates only on the first occurrence of a module/package pair.
- Read manifests only in archives containing entries under `META-INF/versions/`.
- Fork at 32 files instead of 100, using one child per eight files up to twelve.

Median over 30 alternating rounds (12 for the three largest workloads), December 6, 2026, on the same machine. CPU covers the parent and is unreliable for forked builds.

| Build | Time before (`c37be13`) | Time now | CPU before | CPU now | Peak memory before | Peak memory now |
|---|---:|---:|---:|---:|---:|---:|
| 1 file | 46.0 ms | 20.3 ms | 50 ms | 57 ms | 44 MiB | 53 MiB |
| 10 files | 61.1 ms | 35.0 ms | 65 ms | 70 ms | 47 MiB | 57 MiB |
| 25 files | 72.9 ms | 46.0 ms | 77 ms | 83 ms | 51 MiB | 59 MiB |
| 50 files | 99.7 ms | 55.1 ms | – | – | 60 MiB | 59 MiB |
| 75 files | 102.1 ms | 70.5 ms | – | – | 81 MiB | 66 MiB |
| 100 files | 67.6 ms | 59.5 ms | – | – | 71 MiB | 66 MiB |
| 300 files | 144.7 ms | 137.9 ms | – | – | 103 MiB | 102 MiB |
| 1,000 files | 279.6 ms | 276.0 ms | – | – | 162 MiB | 162 MiB |
| Value types (15 files) | 13.8 ms | 12.3 ms | 12 ms | 12 ms | 18 MiB | 18 MiB |
| NullAway models (1 file) | 9.4 ms | 7.7 ms | 8 ms | 8 ms | 16 MiB | 16 MiB |

Before the change, 50- and 75-file builds varied across rounds (67–100 and 93–102 ms). Small builds use more memory because every opener thread gets its own heap. Full service builds were comparable (758 versus 748 ms, 473 versus 462 MiB, 16 pairs).

Discarded experiments included the following.

- Reusing path-check `stat` results in `Entry::new` and `SourcePath::new` saved 2 ms CPU but no wall time. The opener threads were on the critical path.
- Serving small reads around the end record from one larger read took 19.9 versus 19.4 ms and added 10 MiB.
- Listing packages on the opener thread instead of a separate pass took 22.7 versus 23.0 ms.

The one-file build still calls `open` on 444 JARs (about 22 µs per file with eight openers) and reads their directories. An on-disk package index per JAR could eliminate most of that work at the cost of persistent compiler state.

### Serial builds

Serial builds (`RAVAC_JOBS=1` or platforms without fork) used to retain all syntax trees and code until the last class finished. They now use the same approach as forked children.

- Encode a file's classes when it completes without diagnostics (`EarlyOutputs` in `main.rs`). Files with diagnostics are encoded at the end.
- Starting at 32 files, serial builds defer method bodies, parse each file's bodies just before compilation and release them after encoding.

| Service, `RAVAC_JOBS=1` | Before (`c37be13`) | Per-file encoding | Deferred bodies |
|---|---:|---:|---:|
| Peak memory | 926 MiB | 780 MiB | 584 MiB |
| Time | 2.88 s | 2.87 s | 2.95 s |

Median over ten alternating rounds. Deferral cost 2–3% in time because bodies are tokenized twice. The model module fell from 165 to 132 MiB. Of the service module's 584 MiB, 460 were in use before compiling the first body and about 80 held class files for the final write.

### Memory before the first body and medium-sized builds

The parent in a forked service build used 460 MiB before the first body compiled. A sampled heap profile at `checks` showed about 358 MiB of live heap. At the time, the balance was attributed to off-heap token lists and allocator slack. The later measurements below correct that breakdown.

| Item | MiB |
|---|---:|
| Token lists (mmap, 24 bytes per token, off heap) | 156 |
| Classes loaded from JARs, including 33 in `Vec<Method>` | 55 |
| Source text | 36 |
| Synthetic record members (`records::lower`) | 32 |
| Source classes' `Vec<Method>` and `Vec<Field>` | 27 |
| `SourceChecks` and warnings | 24 |
| Type names as strings | 20 |
| JAR directories (names and entries) | 18–22 |
| `units` (one block, just over half used) | 17 |
| Hierarchy pass headers | 11 + contents |
| Unused vector capacity | 12 |
| Prefetch table | 6 |

Footprint by phase before the changes, in MiB: args 18, libraries 44, read 87, tokenize 243, prefetch 313, hierarchy 372, parse 447, checks 449.

- Generate synthetic record bodies (accessors, canonical constructor, `equals`, `hashCode`, `toString`) only when read (`Body::Record`). The parent never reads them.
- Box prefetched decoded classes instead of reserving a whole class per table entry.
- `Method` fell from 288 to 256 bytes. `final_params` is boxed only for methods with a `final` parameter, and `override_site` is a `u32`.
- Serial builds release `SourceChecks` before body compilation.

| Service | `552ef53` | Now |
|---|---:|---:|
| Time, forked | 780.5 ms | 779.5 ms |
| Peak memory, parent | 461.5 MiB | 433.0 MiB |
| Time, `RAVAC_JOBS=1` | 3.11 s | 3.03 s |
| Peak memory, `RAVAC_JOBS=1` | 584 MiB | 543 MiB |

Median over 16 alternating pairs (three rounds for `RAVAC_JOBS=1`), December 6, 2026. Timing differences were within noise.

Profiling 300 files showed imported classes loaded one at a time on first lookup: about 100 in the hierarchy pass, 220 during parsing and 780 in the children. The module's own classes reside in a directory and prefetch covered only JARs.

- Prefetch now reads and decodes imported classes from directories too, on up to six threads. Additional threads opening files in the same tree queue in the kernel (twelve threads doubled system time).
- Prefetch starts at 16 source files.

| Build | Time `552ef53` | Time now | Peak memory before | Peak memory now |
|---|---:|---:|---:|---:|
| 1 file | 19.0 ms | 19.4 ms | 53 MiB | 53 MiB |
| 10 files | 36.8 ms | 37.2 ms | 58 MiB | 57 MiB |
| 25 files | 46.5 ms | 43.3 ms | 59 MiB | 60 MiB |
| 35 files | 50.1 ms | 44.5 ms | 62 MiB | 62 MiB |
| 50 files | 57.4 ms | 51.7 ms | 61 MiB | 62 MiB |
| 75 files | 71.8 ms | 63.6 ms | 66 MiB | 67 MiB |
| 100 files | 61.8 ms | 51.0 ms | 66 MiB | 66 MiB |
| 300 files | 144.1 ms | 123.2 ms | 102 MiB | 103 MiB |
| 1,000 files | 283.6 ms | 233.1 ms | 161 MiB | 162 MiB |

Median over 16 alternating rounds. The speedup cost CPU: 247 versus 208 ms for 300 files and 513 versus 424 ms for 1,000. The remaining costs for 300 files included about 15 ms startup, 10 ms prefetch, 20 ms hierarchy, 17 ms parsing, 14 ms starting children and 30–49 ms in the children.

A failed forked build could leave empty package directories if a child created them before sending its final report. Children now record directories in a shared log (`Board::log`) at creation. The parent removes them after write failures and when cleaning up after children.

Discarded experiments included the following.

- Mapping sources instead of reading them onto the heap still counted the pages in RSS. macOS `madvise` did not release them and truncating a file during the build could cause `SIGBUS`.
- mimalloc options aimed at reducing the roughly 80 MiB of slack had no effect.
- Lazy binary class decoding moved memory from the parent to each child.
- Capping decoding at eight threads, using fewer than twelve children and starting children in a tree all gave differences within noise.

Compact `HeaderType` and compact JAR directories were still untested.

### Smaller structures in the parent

The earlier breakdown incorrectly counted token lists at `checks`. They occupy 106 MiB in mapped pages after tokenization and are released file by file while parsing. Before these changes, phase footprints (`phys_footprint`, MiB) were read 90, tokenize 245 (106 for tokens), prefetch 287, hierarchy 348, parse 419 and checks 421, with 381 MiB of live heap at `checks`. The tree grows faster than the token lists shrink, so memory peaks at the end of parsing and stays flat until children finish. Shorter tokens, earlier release or retokenizing in children would leave that peak intact. Children already tokenize only their own deferred bodies from source.

Reducing live data at the end of parsing lowered the peak.

- `Deferral` (signature type uses, 417,000 in the service module) shrank from 32 to 16 bytes.
- Boxing `Definition` and `LocalClass` reduced `Class` from 864 to 568 bytes, including loaded classes and hierarchy headers.
- `Method` fell from 256 to 208 bytes. `exceptions` and `parameter_annotations` use `Sparse` (one pointer when empty), `binary_signature` uses `Box<str>` and `override_site` uses `NonZeroU32`. `Field` fell from 176 to 168 bytes. Loaded classes have about as many methods as source classes.
- `DeferredBody` fell from 144 to 96 bytes by omitting the enclosing method's name and descriptor. Only classes read them and a deferred body cannot contain classes.
- Annotation sites in a class share the class name (`UseSite.scope`). `used_types` and `UseSite.name` share one name table (`syntax::shared_name`) across files and sites. Children make private copies to avoid writing inherited reference counts.
- `enter_issues` and several other per-file lists shrink to exact capacity after parsing. Almost every file used one slot but reserved four.
- Serial builds release hierarchy headers in `bind` and reuse their storage for bodies. The parent of a forked build retains them because subsequent allocations are small and release takes time.

| Service | `777971c` | Now |
|---|---:|---:|
| Footprint, parent | 421 MiB | 378 MiB |
| Peak memory (`ru_maxrss`), parent | 429 MiB | 386 MiB |
| Combined private child memory | 243 MiB | 242 MiB |
| Time, forked | 787 ms | 766 ms |
| Footprint, `RAVAC_JOBS=1` | 521 MiB | 481 MiB |
| Peak memory, `RAVAC_JOBS=1` | 538 MiB | 496 MiB |
| Time, `RAVAC_JOBS=1` | 2.94 s | 2.94 s |

Median over 24 alternating pairs (four for `RAVAC_JOBS=1`, five for footprint), December 6, 2026, with other processes running. Timing differences were within noise. A 16-pair run gave 787 versus 798 ms. Small builds were comparable: one file 19.8 versus 19.7 ms, 300 files 125 versus 124 ms, and 1,000 files 251 versus 248 ms and 163 versus 151 MiB. The model fell from 109 to 99 MiB. Live heap at `checks` was 347 MiB. Phase footprints in MiB were read 88, tokenize 245, prefetch 282, hierarchy 342, parse 375 and checks 374. The end of parsing was 33 MiB above its start. Only eliminating that gap would make token lists part of the peak.

Discarded alternatives included the following.

- Increasing initial `units` capacity to avoid doubling (19,468 slots for 10,520 classes) had no effect because the unused half was never touched.
- Leaving `parameter_annotations` empty for methods without parameter annotations would save about 2 MiB, but its length is used to count synthetic parameters.
- Shrinking `Type` from 48 to 40 bytes requires shrinking both `Parameterized` and `Variable`. About 500 sites match on the type.

Remaining live data at `checks` was spread across source text (39 MiB), loaded classes (about 50 MiB of methods, fields and type names), JAR directories (20 MiB), source methods and fields (19 MiB), `Deferral` and `UseSite` (6 MiB each), and items below 5 MiB.

### Private memory in forked children

A child shares parent pages until it writes to them. Private memory includes copied inherited pages (COW) and new child heap pages. Measurements used `RAVAC_JOBS_STATS=1` (`private_bytes`), a COW tracker (`mprotect` and a signal handler recording the first write per page) and counts of mimalloc regions at child exit. Figures below are per child in a twelve-child service build.

| | Before | Now |
|---|---:|---:|
| Child heap | 10.5 MiB | 6 MiB |
| Freed but touched pages | 3 MiB | 3 MiB |
| Copied inherited pages | 5 MiB | 1.6 MiB |
| Off heap (stack, data, mimalloc) | 1 MiB | 0.9 MiB |
| Sum | 19.5 MiB | 12.5 MiB |

Almost all copying came from writes whose effects the child did not need.

- `Rc` counts: cloning `Imports.file` per class touched 48 pages per child. Children skip reference count changes for `parallel::Inherited`.
- Late cells (`Late`, 66 pages): children now fill empty cells in `late::SIDE` and avoid clearing already empty cells. `RecordBody.statements` uses `late::Lazy` for the same reason.
- `body_type_events` used to replace two lists in `SourceWarnings` (46 pages). It now borrows them.
- `Classpath.loaded` (30 pages) and `missing_member_types` (31) grew in inherited tables. Children now add classes to `loaded_late`, and the other table uses `Layered`.
- Child exit destructors (16 pages) and `mem::take` on `deferred_bodies` touched inherited pages. The child now forgets `ChildOutputs` and the working list and leaves inherited lists in place.
- `borrow_mut` on lookup-only tables (`decoded`, `local_annotation_values`) writes the borrow count. A miss now avoids borrowing.

Lookup caches (`member_type`, supertypes, subtypes and methods) occupied 40% of the child heap, and classes the child loaded accounted for 35%. Caches now clear every eighth file (`TRIM_FILES`). Hits within eight files keep body compilation time steady. `BodySites` is released with the body. Serial builds clear the same caches.

`Method.annotations` and `Field.annotations` now use `Sparse`, reducing `Method` from 208 to 192 bytes and `Field` from 168 to 152.

| Service | `dbaabc1` | Now |
|---|---:|---:|
| Combined private child memory | 234 MiB | 152 MiB |
| Footprint, parent | 378 MiB | 375 MiB |
| Peak memory (`ru_maxrss`), parent | 386 MiB | 382 MiB |
| Time, forked | 745.5 ms | 746.0 ms |
| Footprint, `RAVAC_JOBS=1` | 481 MiB | 443 MiB |
| Peak memory, `RAVAC_JOBS=1` | 494 MiB | 457 MiB |
| Time, `RAVAC_JOBS=1` | 2.92 s | 2.94 s |

Median over 20 alternating pairs (16 for `RAVAC_JOBS=1`, 12 for child memory), December 6, 2026. Serial runs were about 0.6% slower in two successive series, likely due to cache clearing. Small builds were comparable (one file 22.6 versus 22.9 ms, 300 files 117 versus 115 ms, 1,000 files 236 versus 231 ms). Model peak memory was 99 versus 98 MiB.

Remaining per-child memory included classes loaded by the child (most of the heap), `Rc` counts touched by `Type::clone` on bounded type variables (0.6 MiB), appends to `warnings[file].events` (0.4 MiB) and pages already used and freed.

Other experiments left the implementation unchanged.

- The parent's “unknown” 40 MiB was source text read by worker threads (33 MiB). Live heap was 347 MiB against a 374 MiB footprint, about 6% slack. Calling `mi_collect(true)` after parallel phases saved 2 MiB at `checks` without reducing the 375 MiB peak.
- Loaded classes had 92,106 methods and 36,489 fields. Only 979 methods and 673 fields were synthetic non-bridges (skipped by javac's `enterMember`), about 0.5 MiB. Private members (5,587 methods, 16,277 fields) are needed for private-access errors.
- Loading all source class supertypes before fork (801 classes) saved 16 MiB in children but cost 8 MiB in the parent and 12–24 ms serial time.
- Ten children instead of twelve used 141 MiB and added 53 ms to body compilation. Eight used 130 MiB.
- Reducing `Type` from 48 to 40 bytes required changes to both `Parameterized` (182 sites) and `Variable` (139).

### Loading JAR directories on demand

A one-file build against the service module used 53 MiB and 55 ms CPU for 20 ms wall time. Most of the cost was in 444 JAR directories with 180,704 entries, 11.5 MB of names, 40 bytes per entry and a hash table, about 21 MiB built by eight threads with separate heaps. The build consulted only a handful of archives.

- Opening still scans the entire central directory and accepts or rejects the archive as before. It retains class packages (6,609 archive/package pairs), whether sources exist and whether the archive is multi-release. Directory reads use 64 KiB chunks.
- The first lookup builds names, entries and the hash table (`Archive::directory`, a `OnceLock`) by rereading the directory accepted at open time.
- Build the package index from package lists, avoiding a separate parallel name scan. The source path scans names only in archives containing source files.
- Six opener threads replaced eight. With most work in `open`, CPU time scaled with thread count: 36, 40, 45 and 53 ms for four, six, eight and twelve threads. Wall times were 18.4, 17.8, 16.9 and 17.0 ms respectively.
- All builds use this approach. In forked builds the parent's prefetch workers read the directories they need and each child loads the few remaining directories it consults.

Median over 20 alternating rounds (24 for 300 and 1,000 files), December 6, 2026, with other processes running.

| Build | Time before (`fc46af4`) | Time now | CPU before | CPU now | Peak memory before | Peak memory now |
|---|---:|---:|---:|---:|---:|---:|
| 1 file | 21.7 ms | 19.3 ms | 60 ms | 43 ms | 53.5 MiB | 26.1 MiB |
| 10 files | 37.3 ms | 36.1 ms | 74 ms | 60 ms | 56.6 MiB | 29.0 MiB |
| 25 files | 44.5 ms | 43.7 ms | 86 ms | 72 ms | 58.3 MiB | 34.1 MiB |
| 35 files | 51.0 ms | 45.9 ms | 92 ms | 77 ms | 60.5 MiB | 37.0 MiB |
| 50 files | 53.0 ms | 50.5 ms | 92 ms | 79 ms | 59.8 MiB | 38.2 MiB |
| 75 files | 68.6 ms | 64.4 ms | 124 ms | 111 ms | 65.1 MiB | 44.5 MiB |
| 100 files | 54.6 ms | 52.9 ms | 120 ms | 110 ms | 64.0 MiB | 45.3 MiB |
| 300 files | 137.5 ms | 123.8 ms | 261 ms | 245 ms | 97.6 MiB | 82.0 MiB |
| 1,000 files | 248.5 ms | 236.8 ms | 526 ms | 508 ms | 150.0 MiB | 138.6 MiB |

On a quieter machine a one-file build took 17.2 versus 18.2 ms and 39.7 versus 53.4 ms CPU (30 rounds). CPU and peak memory cover the parent. A full service build took 738 versus 747 ms and 376 versus 382 MiB in the parent (16 pairs, an earlier series gave 785 versus 789 ms). Private child memory was 155 versus 153 MiB over eight runs. The model took 97 versus 99 MiB. Four series gave 152 versus 150, 160 versus 157, 168 versus 166 and 158 versus 161 ms. Full-build timing differences were within noise.

A one-file build with the small NullAway model classpath used 16 MiB, so the larger classpath accounted for 10 of the 26 MiB.

Discarded experiments included the following.

- Reading the last 32 KiB of each archive at once to serve both the end record and directory reduced four reads to one for 76% of archives. Times were 17.3 versus 17.1 ms and 45.5 versus 45.8 ms CPU. Most time was in `open`.
- Skipping `stat` on JARs in `Entry::new` saved 1 ms CPU with no wall-time improvement.
- Retaining directories at open time for forked builds used 61 versus 37 MiB for 35 files and 150 versus 138 MiB for 1,000, without a speedup.

### Streaming writes in serial builds

Serial builds with deferred bodies (`RAVAC_JOBS=1` or no fork, from 32 files) previously encoded classes per file but retained the bytes until the last class finished. Now each clean source file sends its classes to a writer thread as it finishes (`Streaming` in `main.rs`, `output::Stream`). Like forked children, the writer creates new files in place and uses temporary files for existing targets, renaming them on success. Files with diagnostics are written at the end.

- On failure the draft removes everything it created, including directories, restoring the output directory.
- A Lower error needs a phase schedule to emit classes preceding the error. This restarts the build without deferral as for other discrepancies.
- `Draft::commit` renames temporary files using up to four threads. With all classes already present, this step took 390 ms versus 660 ms for the previous write and rename.
- On a write error, report the lowest error key and remove later new files, as in forked builds.

| Service, `RAVAC_JOBS=1` | `fc46af4` | Now |
|---|---:|---:|
| Time | 2,880 ms | 2,716 ms |
| Peak memory | 458 MiB | 385 MiB |
| Time, all classes present in output directory | 3.35 s | 3.15 s |

Median over 16 alternating pairs (three runs for rebuilding into existing output). The model took 328 versus 362 ms and 101 versus 109 MiB. The final write phase of about 300 ms disappeared. Body compilation alongside the writer was 2–3% slower.

Other experiments left the implementation unchanged.

- Clearing serial lookup caches every 32 or 64 files instead of eight took 2,717 and 2,724 versus 2,748 ms in an eight-round series, and 2,844 and 2,857 versus 2,852 ms in a twelve-round series. Instruction counts were 50.14 versus 50.22 billion (49.92 without clearing). Timing differences were below noise. Disabling clearing added 11 MiB to peak memory.
- A lightweight probe for `bad_signature_type` and `enter_inner` could avoid loading some whole classes. Each child loads 250–550 classes containing 4,000–10,000 methods. Only 20–30 classes (500–650 methods, roughly a tenth) are used exclusively by these two sites, at most 0.4 MiB per child. `Classes::find` also handles the source path, missing classes and invalid class files, so a probe would require wider changes.
- If a class file write fails in a forked build, some pre-existing files later in write order may be replaced before all children learn of the failure. This predates streaming. Serial writes preserve those files.

### Full service module results at `a166bc2`

Full build of 5,206 sources and 12,885 class files. Medians over 12 alternating rounds with load of 9–18 from other processes. CPU time includes user and system time for the parent and all children, measured via `proc_pid_rusage` for the process group. Peak memory combines parent `ru_maxrss` and private child pages.

| Variant | Wall time | CPU time | Peak memory |
|---|---:|---:|---:|
| Standard build, forked (12 children) | 777 ms | 6.65 s | 531 MiB (376 + 155) |
| PGO (`bench/pgo.sh`), forked | 744 ms | 6.41 s | 531 MiB (374 + 157) |
| Standard build, `RAVAC_JOBS=1` | 2,795 ms | 4.21 s | 382 MiB |
| PGO, `RAVAC_JOBS=1` | 2,435 ms | 3.86 s | 384 MiB |

Forked PGO was fastest. Serial compilation used the least CPU and memory. Forking cost about 2.4 s extra CPU, mostly system time for page faults and concurrent file creation. Javac 25 used 14–16 s and 3,051 MiB on the same module.

## OpenJDK javac tests

Run jtreg in `othervm` mode with JDK 21 and a release build of ravac. These commands fetch the official JDK 21 release with the libraries and group definitions jtreg needs. Set `JAVA_HOME` to JDK 21 and choose a fresh results directory for each run. [OpenJDK test sources](https://github.com/openjdk/jdk/tree/890adb6410dab4606a4f26a942aed02fb2f55387/test/langtools/tools/javac)

```sh
cargo build --release
git clone --filter=blob:none --depth=1 --single-branch --branch jdk-21+35 --sparse https://github.com/openjdk/jdk.git target/openjdk-21
git -C target/openjdk-21 sparse-checkout set test/langtools test/jtreg-ext test/lib \
  src/java.base/share/classes src/java.compiler/share/classes
curl -fL 'https://builds.shipilev.net/jtreg/jtreg-7.3.1+1.zip' -o target/jtreg-7.3.1.zip
unzip -q target/jtreg-7.3.1.zip -d target/jtreg-7.3.1
python3 bench/openjdk_jtreg.py target/openjdk-21 target/openjdk-javac-21-ga \
  --jtreg target/jtreg-7.3.1/jtreg/lib/jtreg.jar --jobs 8
```

The script creates a local JDK view with ravac as its external `bin/javac`. Jtreg interprets test directives, runs Java programs and compares expected diagnostics. The JDK's javac builds jtreg startup code. Tests that call the compiler API inside the JVM use the JDK implementation.

The adapter passes jtreg's source files, search paths and compiler flags to ravac. It forwards JVM flags for explicit annotation processing. The JDK's JSR 269 engine runs processing rounds, then ravac compiles original and generated sources for a full build. With `-XDrawDiagnostics`, ravac reports positions and javac keys for incompatible assignments, returns, conversions and cyclic annotation elements, among others. Jtreg treats unknown flags as errors even for `@compile/fail`. Without a reference file a negative test can pass for a different reason than with javac.

Results include `report/html/report.html`, `report/text/summary.txt`, one `.jtr` per test under `work/`, the adapter log `calls.jsonl` and `summary.json`. The `with_ravac_call` field counts tests with at least one recorded ravac invocation per outcome. Jtreg exits nonzero on discrepancies. Add `--run-ignored` to run tests marked `@ignore`.

With ravac `ef721c0`, all 3,747 active OpenJDK 21 tests and all 884 Cargo tests passed on JDK 21. Nine jtreg tests were marked `@ignore`. [OpenJDK 21 results](openjdk-21-javac.json)

The same ravac built 6,571 production sources and 1,823 test sources in the application with JDK 25. All 22,671 executed tests passed, 251 were skipped and the packaged application contained the verified service JAR.

All 3,931 active OpenJDK 25 GA javac tests passed on December 5, 2026, up from 3,893. Of these, 3,916 recorded at least one ravac invocation. The default run reported four `Test ignored` results. One additional variant of `T7142086` requires a debug JVM. The release JVM variant passed. Use `jdk-25-ga`, JDK 25 and jtreg 7.5.1 in the setup above. Include `make/langtools/src/classes/build/tools/symbolgenerator` in the sparse checkout. [OpenJDK 25 results](openjdk-25-javac.json)

In a separate run of the four ignored OpenJDK 25 tests, `Paths/AbsolutePathTest` and `referenceinfos/Lambda` passed with both compilers. `referenceinfos/NestedTypes` uses the JDK compiler API and 36 of 376 subtests failed with both. The reference for `warnings/suppress/TypeAnnotations` cites line 12 for an annotation on line 17. Both compilers reported line 17.

With `4e5bca9`, 3,735 of 3,756 OpenJDK 21 tests passed. `Neg12`, `T8016177g` and `MakeTypeTest` began passing. Every test that passed with `398602c` still passed. Twelve differed from reference output and nine were marked `@ignore`. All 843 Cargo tests passed. All 15,298 application class files matched the verified `6288fdf` build byte for byte.

With `6288fdf`, ravac compiled all 6,571 production sources and 1,823 test sources. Maven ran 22,671 tests successfully, skipped 251 and packaged the application. Web resources were built before service tests. The package contained the verified service JAR. Among the jtreg tests newly passing since `5fb6b69`, `TestJavaxToolsSnippets` passed after the checkout included OpenJDK sources. Earlier results are in the Git history of `bench/openjdk-21-javac.json`.

With `5fb6b69`, 3,483 of 3,756 OpenJDK 21 GA tests passed, 7 more than with `ec29059`. All previously passing tests passed again. 253 were marked `Failed` and 20 `Error`, including nine marked `@ignore`. Of 3,732 tests that invoked ravac, 3,468 passed. The seven new passes covered local classes, enum switches, functional interfaces and generic inference. All 563 Cargo tests passed. The service build compiled 5,206 sources and the JVM verified 10,746 class files, including enum switch helpers. At `40fe13e`, 21,282 service tests passed and 247 were skipped.

With `ec29059`, 3,476 of 3,756 OpenJDK 21 GA tests passed, 10 more than with `f2b28e3`. All previously passing tests passed again. 256 were marked `Failed` and 24 `Error`, including nine marked `@ignore`. Of 3,732 tests that invoked ravac, 3,461 passed. New passes covered annotated modules and array dimensions, generic cast access, inherited methods and diamond with wildcard targets. All 550 Cargo tests passed. The service build compiled 5,206 sources and the JVM verified 10,520 class files.

With `f2b28e3`, 3,466 of 3,756 OpenJDK 21 GA tests passed, 14 more than with `6a7dc67`. All previously passing tests passed again. 266 were marked `Failed` and 24 `Error`, including nine marked `@ignore`. Of 3,732 tests that invoked ravac, 3,451 passed. Ravac now writes module-info.class, follows the module path and handles enum constant changes in enhanced switches. All 537 Cargo tests passed. The service build compiled 5,206 sources and the JVM verified 10,520 class files.

With `6a7dc67`, 3,452 of 3,756 OpenJDK 21 GA tests passed, 2 more than with `99fa225`. All previously passing tests passed again. 279 were marked `Failed` and 25 `Error`, including nine marked `@ignore`. Of 3,733 tests that invoked ravac, 3,437 passed. Exceptions from anonymous initializers now propagate to the creator as in javac. All 518 Cargo tests passed. The service build compiled 5,206 sources and the JVM verified 10,520 class files.

With `99fa225`, 3,450 of 3,756 OpenJDK 21 GA tests passed, 31 more than with `84b9c8c`. All previously passing tests passed again. 281 were marked `Failed` and 25 `Error`, including nine marked `@ignore`. Of 3,733 tests that invoked ravac, 3,436 passed. New passes covered generic casts, method references, duplicate classes, multicatch and varargs. All 515 Cargo tests passed. The service build compiled 5,206 sources and the JVM verified 10,520 class files.

With `84b9c8c`, 3,419 of 3,756 OpenJDK 21 GA tests passed, 12 more than with `c7f33eb`. All previously passing tests passed again. 309 were marked `Failed` and 28 `Error`, including nine marked `@ignore`. Of 3,732 tests that invoked ravac, 3,404 passed. New passes included conversion through raw supertypes, functional intersection types, super calls and version selection in JARs. All 490 Cargo tests passed. The service build compiled 5,206 sources and the JVM verified 10,520 class files.

With `c7f33eb`, 3,407 of 3,756 OpenJDK 21 GA tests passed, 32 more than with `2922a34`. All previously passing tests passed again. 321 were marked `Failed` and 28 `Error`, including nine marked `@ignore`. Of 3,733 tests that invoked ravac, 3,393 passed. Fixes covered generic inference, field lookup, command-line arguments and private interface methods. All 10,520 service class files matched `1ef3a16` byte for byte and passed JVM verification.

With `2922a34`, 3,375 of 3,756 OpenJDK 21 GA tests passed. All previously passing tests passed again. 353 were marked `Failed` and 28 `Error`, including nine marked `@ignore`. At `1ef3a16`, 3,368 passed. The next five fixes added seven passes for numeric literals, supertypes, method references, private imports and synchronization on value-based classes. Of 3,733 tests that invoked ravac, 3,361 passed. All 465 Cargo tests passed. The service build compiled 5,206 sources and the JVM verified 10,520 class files.

With `c176f58`, 3,366 of 3,756 OpenJDK 21 GA tests passed, 24 more than last time. All previously passing tests passed again. 362 were marked `Failed` and 28 `Error`. Of 3,732 tests that invoked ravac, 3,351 passed. Nine tests marked `@ignore` were counted as `Error`. Ravac matched javac's `EnclosingMethod` and line tables, and diagnostics for references before the superclass constructor and qualified `new`.

With `ed85cfe`, 3,342 of 3,756 OpenJDK 21 GA tests passed, 32 more than last time. All previously passing tests passed again. 385 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,326 passed. Nine tests marked `@ignore` were counted as `Error`. Inference for unchecked calls, anonymous diamond and multicatch matched javac. Method references accepted annotated and explicit type arguments.

With `294f8d9`, 3,310 of 3,756 OpenJDK 21 GA tests passed, 13 more than last time. All previously passing tests passed again. 417 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,294 passed. Nine tests marked `@ignore` were counted as `Error`. Method references were lowered to lambdas where javac does so. `InnerClasses` ordering and diagnostics for switches and record patterns matched javac.

With `6a92904`, 3,297 of 3,756 OpenJDK 21 GA tests passed, 21 more than last time. All previously passing tests passed again. 430 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,282 passed. Nine tests marked `@ignore` were counted as `Error`. Method references used javac's two searches and matched its diagnostics.

With `7673ca0`, 3,276 of 3,756 OpenJDK 21 GA tests passed, 20 more than last time. All previously passing tests passed again. 451 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,261 passed. Nine tests marked `@ignore` were counted as `Error`. Checks for `@FunctionalInterface`, type access and enclosing instances matched javac. `yield` worked across cleanup in `try`.

With `4bc0269`, 3,256 of 3,756 OpenJDK 21 GA tests passed, 44 more than last time. All previously passing tests passed again. 471 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,240 passed. Nine tests marked `@ignore` were counted as `Error`. Lambdas supported serialization, intersection casts and explicit constructor type arguments worked, and diamond diagnostics matched javac.

With `9baf69d`, 3,212 of 3,756 OpenJDK 21 GA tests passed, 9 more than last time. All previously passing tests passed again. 515 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,197 passed. Nine tests marked `@ignore` were counted as `Error`. Method diagnostics used javac's compact form. `-Xlint` gained `lossy-conversions` and `auxiliaryclass`.

With `7726139`, 3,203 of 3,756 OpenJDK 21 GA tests passed, 35 more than last time. All previously passing tests passed again. 524 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,187 passed. Nine tests marked `@ignore` were counted as `Error`. Ravac reported invalid receivers, `var`, enum and keyword errors, lambdas without targets and type variables where javac requires a class.

With `5a9f205`, 3,168 of 3,756 OpenJDK 21 GA tests passed, 16 more than last time. All previously passing tests passed again. 559 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,152 passed. Nine tests marked `@ignore` were counted as `Error`. Syntax errors gained positions and parser recovery followed javac.

With `4a708b9`, 3,152 of 3,756 OpenJDK 21 GA tests passed, 13 more than last time. All previously passing tests passed again. 575 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,137 passed. Nine tests marked `@ignore` were counted as `Error`. Inner, local and anonymous classes matched javac's class file structure, and lambda and call inference followed javac's types.

With `93f80f6`, 3,139 of 3,756 OpenJDK 21 GA tests passed, 22 more than last time. All previously passing tests passed again. 588 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,123 passed. Nine tests marked `@ignore` were counted as `Error`. Diagnostics for invalid operands, ambiguous fields, receiver errors and package annotations matched javac.

With `f7aea7f`, 3,117 of 3,756 OpenJDK 21 GA tests passed, 106 more than last time. All previously passing tests passed again. 610 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 3,102 passed. Nine tests marked `@ignore` were counted as `Error`. Gains came from a JLS 18 inference solver, annotation value attribution, pattern and switch diagnostics, and bytecode matching javac's shape.

With `a073aeb`, 3,011 of 3,756 OpenJDK 21 GA tests passed, 83 more than last time. All previously passing tests passed again. 716 were marked `Failed` and 29 `Error`. Of 3,732 tests that invoked ravac, 2,996 passed. Nine tests marked `@ignore` were counted as `Error`.

With `9ae858b`, 2,928 of 3,756 OpenJDK 21 GA tests passed, 8 more than last time. All previously passing tests passed again. 710 were marked `Failed` and 118 `Error`. Of 3,732 tests that invoked ravac, 2,913 passed. Nine tests marked `@ignore` were counted as `Error`. Run separately, one passed and eight failed.

All 43 `TryWithResources` tests passed. Ravac reports where lookup fails when a name preceding a field access or method call is missing. Eight reference tests matched expected diagnostics, including out-of-scope resources, static imports and switch expressions. In 66 additional comparisons with javac 21 (defaults and `--release 17`), exit codes and raw diagnostics matched. An unknown name used as an addition operand can still trigger a cascading error.

Six paired full service builds after one warmup per version gave medians of 4.382 s before and 4.336 s after. Samples in ms before: 4391.2 / 4327.2 / 4310.9 / 4379.4 / 4560.4 / 4384.4. After: 4445.3 / 4295.4 / 4336.4 / 4510.9 / 4335.9 / 4308.5. All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `4ea03c6`, 2,920 of 3,756 OpenJDK 21 GA tests passed, 3 more than last time. 718 were marked `Failed` and 118 `Error`. All previously passing tests passed again. Of 3,732 tests that invoked ravac, 2,905 passed. Nine tests marked `@ignore` were counted as `Error`. Run separately, one passed and eight failed.

With `-Xlint:try`, ravac warns about unused resources, explicit calls to a resource's `close()` and resource types whose `close()` can throw `InterruptedException`. 41 of 43 `TryWithResources` tests passed. The remaining differences concerned name lookup diagnostics in `ResourceOutsideTry` and `TwrForVariable3`.

Six paired full service builds after one warmup per version gave medians of 4.458 s before and 4.524 s after. Samples in ms before: 4655.8 / 4638.5 / 4450.6 / 4465.1 / 4349.1 / 4348.0. After: 4644.8 / 4581.5 / 4548.8 / 4426.7 / 4292.8 / 4499.8. All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `1bdc2ce`, 2,917 of 3,756 OpenJDK 21 GA tests passed, 18 more than last time. All previously passing tests passed again. 718 were marked `Failed` and 121 `Error`. Of 3,732 tests that invoked ravac, 2,902 passed. Nine tests marked `@ignore` were counted as `Error`. Run separately, one passed and eight failed.

Ravac reports invalid resource lists and name clashes in resource declarations, local variables, `catch` and lambdas. For calls inheriting multiple abstract method declarations, ravac checks which exceptions all applicable declarations allow. This includes implicit `close()` calls. Seventeen resource syntax variants and 36 exception-bound checks matched javac 21 exit codes and diagnostics. Exception bounds were checked with both source and precompiled interfaces.

Six paired full service builds after one warmup per version gave medians of 4.303 s before and 4.348 s after. All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `5509b8e`, 2,899 of 3,756 OpenJDK 21 GA tests passed, 5 more than last time. All previously passing tests passed again. 736 were marked `Failed` and 121 `Error`. Of 3,731 tests that invoked ravac, 2,883 passed. Nine tests marked `@ignore` were counted as `Error`. Run separately, one passed and eight failed.

Ravac can unbox values from type parameters with wrapper class upper bounds in loops, arithmetic and calls. Reference equality follows the rules for legal casts. `BoxedForeach` and `T6240565` produced the same output as javac with full JVM verification.

Six paired full service builds after one warmup per version gave medians of 4.386 s before and 4.376 s after. All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `8e3ad20`, 2,894 of 3,756 OpenJDK 21 GA tests passed, 8 more than last time. All previously passing tests passed again. 741 were marked `Failed` and 121 `Error`. Of 3,732 tests that invoked ravac, 2,879 passed. Nine tests marked `@ignore` were counted as `Error`. Run separately, one passed and eight failed.

Ravac supports bound and unbound method references on arrays. `clone` retains the array type and a bound reference null-checks its receiver on creation. For `T::method`, ravac searches the type parameter's upper bounds. OpenJDK's `MethodReferenceArrayClone` and `IntersectionTypeReceiverTest` also passed full JVM verification.

Six paired full service builds after one warmup per version gave medians of 4.284 s before and 4.315 s after. All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `c788b03`, 2,886 of 3,756 OpenJDK 21 GA tests passed. 17 more passed, with all previous passes retained. 749 were marked `Failed` and 121 `Error`. Of 3,732 tests that invoked ravac, 2,871 passed. Nine tests marked `@ignore` were counted as `Error`. Run separately, one passed and eight failed.

Ravac distinguishes protected superclass constructor calls from ordinary object creation across package boundaries. Diagnostics for invalid overloaded calls and constructor references include inaccessible candidates. All 16 tests in `T8255968` passed. In 52 cases ravac and javac 21 matched exit codes and stderr for both source and precompiled classes.

Six paired full service builds after one warmup per version gave medians of 4.283 s before and 4.278 s after. All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `37689e0`, 2,869 of 3,756 OpenJDK 21 GA tests passed. 6 more passed, with all previous passes retained. 766 were marked `Failed` and 121 `Error`. Of 3,732 tests that invoked ravac, 2,854 passed. Nine tests marked `@ignore` were counted as `Error`. Run separately, one passed and eight failed.

Ravac accepts conditional expressions in `case` and `when` and a lone comma in empty array initializers, annotation arrays and enum lists. Two new integration tests ran class files with JVM verification and matched javac 21 output.

Six paired full service builds after one warmup per version gave medians of 4.367 s before and 4.378 s after. All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `abac616`, 2,863 of 3,756 OpenJDK 21 GA tests passed, 15 more than last time. All previously passing tests passed again. 772 were marked `Failed` and 121 `Error`. Of 3,732 tests that invoked ravac, 2,848 passed. Nine tests marked `@ignore` were counted as `Error`. Only `AbsolutePathTest` passed when run separately.

Ravac identifies the method or constructor rejecting the arguments and explains why. Independent call errors in one method can be reported together. Exit codes and stderr matched javac 21 in 70 small comparisons. Eight valid programs covering overloads, lambdas and anonymous class construction produced identical results with JVM verification. Ravac also produced byte-identical class files with and without `-XDrawDiagnostics`.

Four series totalling 24 full service builds per version gave combined medians of 4.640 s before and 4.827 s after (+4.0%). All 10,520 class files matched the previous version byte for byte and passed JVM verification. Two experimental method lookup caches used 52–85 MiB more memory than the previous version. Build times varied between series and both experiments were reverted.

With `6c05678`, 2,848 of 3,756 OpenJDK 21 GA tests passed, 45 more than last time. All previously passing tests passed again. 787 were marked `Failed` and 121 `Error`. Of 3,732 tests that invoked ravac, 2,833 passed. Nine tests marked `@ignore` were counted as `Error`. Only `AbsolutePathTest` passed when run separately.

Named local classes can now read enclosing method variables through lambdas, constructor references and anonymous subclasses. All seven `LambdaCapture` tests passed. `Closure6` printed `OK` with both compilers. `SynthName2` produced the same three errors for clashes between declared and synthetic fields.

Six paired full service builds after one warmup per version gave medians of 4.329 s before and 4.331 s after. All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `afb0654`, 2,803 of 3,756 OpenJDK 21 GA tests passed. 832 were marked `Failed` and 121 `Error`. All 2,786 previously passing tests passed again. Of 3,732 tests that invoked ravac, 2,788 passed. Nine tests marked `@ignore` were counted as `Error`. One passed when run separately.

Support for `-XDcompilePolicy` and `-XDverboseCompilePolicy` allowed 17 tests previously blocked on options to pass. With `simple`, ravac processes all top-level classes together. With `byfile` it processes one source file at a time, and with `bytodo` one top-level class. An explicit policy allows completed groups to write classes before a later group fails. Ordinary builds preserve existing class files on type errors.

Exit codes, stderr and the set of class files written matched javac 21 in 101 comparisons. A two-source example ran with `-Xverify:all` and printed `8` with all three policies and javac. One remaining discrepancy was `lambda/LambdaCapture02`, where a named local class reads an enclosing method variable.

Six paired full service builds after one warmup per version gave medians of 4.421 s before and 4.445 s after (+0.55%). All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `e97432d`, 2,786 of 3,756 OpenJDK 21 GA tests passed. 832 were marked `Failed` and 138 `Error`. Of 3,732 tests that invoked ravac, 2,771 passed. Nine tests marked `@ignore` were counted as `Error`. Only `AbsolutePathTest` passed when run separately.

Eight more tests passed. All 2,778 previously passing tests passed again. Both `Compatibility` tests now find the nested class `Test.Y`. `T6569404c` compiles and runs an inner class extending a type parameter's member class. Ravac also checks type arguments in generic bounds and supertypes. All exit codes matched javac 21 in 26 small comparisons. Diagnostics matched in 25. On a duplicate type parameter, ravac stops after the first error.

Six paired full service builds after one warmup per version gave medians of 4.494 s before and 4.586 s after (+2.0%). All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `d89e8e9`, 2,778 of 3,756 OpenJDK 21 GA tests passed. 840 were marked `Failed` and 138 `Error`. All 2,774 previously passing tests still passed. Of 3,732 tests invoking ravac, 2,763 passed. Nine tests marked `@ignore` were counted as `Error`. One passed when run separately.

The four new passes were `capture/T6594284`, `generics/typevars/6968793/T6968793`, `patterns/Reifiable` and `patterns/ReifiableOld`. Ravac now checks upper and lower wildcard bounds and points to the invalid argument. Exit codes and raw diagnostics matched javac 21 in 154 comparisons. In `generics/typevars/5060485/Compatibility`, ravac still bound `Y` to the outer type parameter where javac selects nested class `Test.Y`.

Six paired full service builds after one warmup per version gave medians of 4.386 s before and 4.429 s after (+1.0%). All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `c7e0074`, 2,774 of 3,756 OpenJDK 21 GA tests passed. 844 were marked `Failed` and 138 `Error`. All 2,763 previously passing tests still passed. Of 3,732 tests invoking ravac, 2,759 passed. Nine tests marked `@ignore` were counted as `Error`. One passed when run separately.

Eleven more tests passed, including `T8312163`, `patterns/Domination` and `patterns/NestedDeconstructionPattern`. Ravac checks whether an earlier arm covers a later record pattern and whether the arms jointly cover all component type combinations. Exit codes and raw diagnostics matched javac 21 in 56 comparisons. `patterns/Reifiable` still failed when a type argument violated a generic bound.

Six paired full service builds after one warmup per version gave medians of 4.311 s before and 4.365 s after (+1.3%). All 10,520 class files matched the previous version byte for byte and passed JVM verification.

With `d60375d`, 2,763 of 3,756 OpenJDK 21 GA tests passed. 855 were marked `Failed` and 138 `Error`. All 2,750 previously passing tests still passed. Of 3,732 tests invoking ravac, 2,748 passed. One of the nine ignored tests passed separately.

Thirteen more tests passed, including `patterns/Unnamed` and `unnamedclass/NestedEnum`. With `--enable-preview --release 21`, ravac marks class files from sources using unnamed classes or variables with version 65.65535. Ordinary sources get 65.0 in the same compilation. Ravac also checks preview class files on the classpath. Three previously failing lambda tests passed with the new parameter parsing. All exit codes matched javac 21 in 70 separate comparisons. Raw diagnostics also matched in 63. For `instanceof String _`, javac produced two preview warnings at the same position. For `case C(_)`, javac placed the warning at the following parenthesis.

`T8312163` showed that ravac accepted record patterns already covered by an earlier switch arm. `template/T8312814` still stopped at a string template. Building the service module on JDK 25 without an explicit source level treated unnamed variables as standard Java 22 syntax. All 10,520 class files matched the previous ravac byte for byte and passed JVM verification. Six paired full builds after one warmup each gave medians of 4.361 s before and 4.398 s after (+0.85%).

With `ca4774f`, 2,750 of 3,756 OpenJDK 21 GA tests passed. 854 were marked `Failed` and 152 `Error`. Of 3,732 tests that invoked ravac, 2,735 passed. All 2,724 previously passing tests still passed. One of nine ignored tests passed separately.

Twenty-six more tests passed, including `warnings/DivZero`, `warnings/FallThrough` and `warnings/Finally`. Ravac now supports `-Xlint` and `-Xlint:all` for the implemented warning categories. Three tests progressed from an unknown flag to compilation discrepancies. Two lacked warnings for overloads and synchronization on value-based classes. The third differed in diagnostic text for a deprecated generic constructor.

Six paired full service builds gave medians of 4.419 s before and 4.502 s after (+1.9%). Compiler order alternated after one warmup each. All 10,520 class files were byte-identical and passed JVM verification.

With `7e80a7a`, 2,724 of 3,756 OpenJDK 21 GA tests passed. 852 were marked `Failed` and 180 `Error`. Of 3,732 tests that invoked ravac, 2,709 passed. All 2,695 tests that passed with `736f319` still passed. The main run counted nine ignored tests as `Error`. Run separately, one passed and eight were marked `Failed`.

Twenty-nine more tests passed. Ravac reports uses and overrides of deprecated APIs from source and class files. All six `depOverrides` tests passed. Warning order still differed in `mandatoryWarnings/deprecated/Test` and `warnings/suppress/T6480588`. `T6394563` reached a later compilation that stopped on `-Xlint`.

Exit codes and raw diagnostics matched javac 21 in 288 comparisons, including `-Werror`, `@SuppressWarnings` and `@Deprecated(forRemoval=true)`. Javac 25 emitted 602 deprecation warnings on the service module. Ravac reported 601 at matching source positions. The missing warning concerned the enclosing class of a nested type. Of the messages, 587 were identical. Text differences included type annotations and constructor type parameters. For this comparison javac rebuilt the model module from the same revision. The local model JAR lacked an interface in a class's generic signature.

In an isolated service build, median time increased from 4,151.8 to 4,240.5 ms (2.1%). An initial series with partially overlapping load gave 4,375.7 and 4,342.2 ms. Each series alternated six clean builds per version after one warmup. All 10,520 classes from 5,206 sources matched the previous version byte for byte and passed JVM verification.

With `736f319`, 2,695 of 3,756 OpenJDK 21 GA tests passed. 857 were marked `Failed` and 204 `Error`. Of 3,732 tests that invoked ravac, 2,680 passed. The main run counted nine ignored tests as `Error`. Run separately, one passed, seven were marked `Failed` and one `Error`.

All twelve `generics/rare` tests passed. Five had failed with `8dc99f6`. All previously passing tests passed again. Ravac checks inner class type arguments against the enclosing instance's type, including inherited cases. Diagnostics still differed for an anonymous class with a qualified constructor call in `generics/diamond/neg/Neg05`.

Raw diagnostics and exit codes matched javac 21 in 341 comparisons. JVM verification and reflection gave identical types for 104 fields and matching results for all 35 valid constructor examples.

Median service build time (5,206 sources, JDK 25) was 4,275.6 ms before and 4,267.2 ms after. Six clean builds per version alternated after one warmup. All 10,520 classes were byte-identical and passed JVM verification.

With ravac `8dc99f6`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,690 passed, 862 were marked `Failed` and 204 `Error`. All 2,681 tests that passed with `fe39c4c` still passed. Of 3,732 tests that invoked ravac, 2,675 passed. The main run counted nine ignored tests as `Error`. Run separately, one passed, seven were marked `Failed` and one `Error`.

Nine more tests passed. Ravac rejects invalid field references in initializer blocks and nested lambdas and compiles valid local assignments such as `int j = (j = 4);`. `T6425594` produced both the expected warning and error. Ravac also compiled the `JavacParserTest` driver. The driver calls the parser through the JDK compiler API.

In 506 field reference comparisons and 36 warning flag comparisons, raw diagnostics and exit codes matched javac 21. All exit codes matched in 46 local declaration comparisons. Four messages differed when a lambda declared a local with the same name as its enclosing variable. All ten valid programs produced the same output with JVM verification.

In isolation, median service build time (5,206 sources, JDK 25) fell from 4,223 to 4,170 ms. An initial series with partially overlapping load went from 4,213 to 4,232 ms. Each series alternated six clean builds per version after one warmup. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With ravac `fe39c4c`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,681 passed, 870 were marked `Failed` and 205 `Error`. Of 3,732 tests that invoked ravac, 2,666 passed. The main run counted nine ignored tests as `Error`. Run separately, one passed, seven were marked `Failed` and one `Error`.

All 2,669 tests that passed with `22060b8` still passed. Twelve more passed after flow analysis fixes for locals used in lambdas, anonymous classes and `try` resources. Eleven received the expected diagnostics. Ravac also rejected one previously accepted program.

Raw diagnostics and exit codes matched javac 21 for 420 lambda and anonymous class variants. For 20 programs with six phase option combinations, all 120 exit codes and all 60 `-XDrawDiagnostics` comparisons matched. One known discrepancy involved `final Runnable r = () -> System.out.println(r);`. Javac reported an uninitialized local. Ravac searched for a field and could accept the program if the class declared one of the same name.

Median service build time (5,206 sources, JDK 25) rose from 4,405.5 to 4,503.7 ms (2.2%). Six clean builds per version alternated after one warmup. All 10,520 classes matched the previous version byte for byte and passed `-Xverify:all`.

With ravac `22060b8`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,669 passed, 882 were marked `Failed` and 205 `Error`. All 2,647 tests that passed with `d613de2` still passed. Of 3,732 tests that invoked ravac, 2,654 passed. Of nine ignored tests run separately, one passed, seven were marked `Failed` and one `Error`.

Twenty-two more tests passed. These included 14 of 15 `FailOver` tests and `ClassBlockExitsErrors`, which needs both type and flow errors for three initializer blocks. In `FailOver02`, ravac incorrectly reported an exception from implicit `close()` on a class lacking the implementation. Twenty tests previously blocked on the command line progressed and were marked `Failed`.

Nine programs with six phase selections matched javac 21 diagnostics in all 54 runs. Both compilers accepted type and flow analysis for a method with 20,000 assignments and rejected full compilation because the bytecode was too large. A broader check of 20 programs showed three differences when stopping after type checking. Ravac checked assignment to a `final` parameter and two modifications of locals used in lambdas earlier than javac.

Median service build time (5,206 sources, JDK 25) was 4,368 ms before and 4,316 ms after. Six clean builds per version alternated after one warmup. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With ravac `d613de2`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,647 passed, 865 were marked `Failed` and 244 `Error`. All 2,637 tests that passed with `766b715` still passed. Of 3,732 tests that invoked ravac, 2,632 passed. The main run counted nine ignored tests as `Error`. Run separately, one passed, seven were marked `Failed` and one `Error`.

Ten more tests passed. Ravac rejected seven previously accepted programs with invalid imports. Three tests with conflicting type names received the expected diagnostics. Imports were also checked in files without class declarations.

Exit codes matched javac 21 for 106 import examples. Diagnostics also matched in 103. The three differences involved a private nested type imported through a subclass. Javac reported private access and ravac reported an unknown type.

Median service build time (5,206 sources, JDK 25) rose from 4,315 to 4,376 ms (1.4%). Six clean builds per version alternated after one warmup. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With ravac `766b715`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,637 passed, 875 were marked `Failed` and 244 `Error`. All 2,630 tests that passed with `a091887` still passed. Of 3,731 tests that invoked ravac, 2,621 passed. Of nine ignored tests run separately, one passed, seven were marked `Failed` and one `Error`.

Seven new tests passed, including `T6342411`, which uses reflection to call a public method inherited from a package-private superclass. Ravac generates a synthetic bridge method on the public subclass. Bridges retain method, parameter and type annotations from the implementation. When overrides reorder generic bounds, ravac adapts both arguments and return value.

Across 97 generated hierarchies, reflection found the same methods in 193 classes as javac for both Java 8 and 21. `BridgeShouldHaveNoInteriorAnnotationsTest` still failed. Both methods had the expected return type annotation and only the original had annotations on the cast and local variable. The test also expected constant pool index 120 and start position 5 for the variable. Ravac used 13 and 6.

Median service build time (5,206 sources, JDK 25) went from 4,273 to 4,314 ms over six clean builds per version after one warmup, alternating order. The JVM verified all 10,520 class files. Contents changed in 170 class files.

With ravac `a091887`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,630 passed, 882 were marked `Failed` and 244 `Error`. All 2,625 tests that passed with `bfef301` still passed. Of 3,732 tests that invoked ravac, 2,615 passed. Of nine ignored tests run separately, one passed, seven were marked `Failed` and one `Error`.

Five new tests passed. Four covered `-Xlint:dep-ann`. In `processing/model/util/deprecation/TestDeprecation.java`, an annotation processor reads deprecated declarations. Across 315 comment variants and six compiler flag combinations, raw diagnostics and exit codes matched javac 21. Javac also produced the same five deprecation warnings when compiling against either compiler's classes.

Median service build time (5,206 sources, JDK 25) went from 4,254 to 4,259 ms over four clean builds per version after one warmup, alternating order. The JVM verified all 10,520 class files. Contents changed in 45 class files.

On December 4, 2026, jtreg ran 3,756 OpenJDK 21 GA tests with ravac `bfef301`. 2,625 passed, 883 were marked `Failed` and 248 `Error`. All 2,619 tests that passed with `531d289` still passed. All five `StringConcat/` tests passed, along with `parser/8134007/T8134007`. Of 3,732 tests that invoked ravac, 2,610 passed. Of nine ignored tests run separately, one passed, seven were marked `Failed` and one `Error`.

At `bfef301`, ravac used `StringConcatFactory.makeConcatWithConstants` for targets from Java 9. The call recipe can contain text and numeric constants. Objects with custom `toString()` are converted before evaluating the next operand. Long expressions are split to keep each call within the factory's 200 JVM slot limit. For target 8 ravac uses `StringBuilder`. Select the mode explicitly with `-XDstringConcat=inline`, `indy` or `indyWithConstants`.

For 427 generated expressions, ravac and javac 21 produced the same output, exception type and side-effect count. Each expression ran with two input sets in all three modes. Both compilers rejected the remaining 173 expressions. An initial driver putting all expressions in one loop reached ravac's 16-bit branch limit in inline mode. The comparison used batches of up to 65 expressions. OpenJDK's `T8134007` previously hit the JVM method size limit. All three string fields now matched javac in length and hash code for targets 8 and 21.

For a generated class with 3,500 string-concatenating methods, median time fell from 55.51 to 35.61 ms over seven alternating clean builds per version after one warmup. The class file shrank from 740,272 to 320,324 bytes. Median service build time (5,206 sources, JDK 25) went from 4,411 to 4,444 ms over four clean builds per version after one warmup. The JVM verified all 10,520 class files. Contents changed in 1,702 class files.

With ravac `531d289`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,619 passed, 884 were marked `Failed` and 253 `Error`. All 2,609 tests that passed with `a0fd0f4` still passed. Of 3,732 tests that invoked ravac, 2,604 passed. In 520 tests the output differed from the reference file. Command-line options blocked 244 tests. Of nine ignored tests run separately, one passed, seven were marked `Failed` and one `Error`.

At `531d289`, `-source` controls language rules and `-target` the class file version. Both defaulted to 21. Compiling with `-source 8` can use `List.of` from the installed JDK. `--release 8` rejects the same method. Ravac selects synthetic access methods, nest attributes and `ACC_STRICT` according to the target version.

Across 234 version option combinations, exit codes, diagnostics and class file versions matched javac 21. The JVM verified and ran all 109 valid variants calling a private method from an inner class. An annotation processor received the expected source version in 16 runs with `-proc:only` and `-proc:full` on JDK 21 and 25.

Ten tests moved from `Error` to `Passed`. Three moved from `Error` to `Failed`. `MinContextOpTest` lacked an expected inference error. `SyntheticClassTest` expects an extra class for private constructor access at target 10. In `NestedLambdasCastedTest`, all four type annotations appeared at the correct instruction position. The test also expects javac's synthetic method names and constant pool indices.

Median service build time (5,206 sources, JDK 25) went from 4,308 to 4,354 ms. Four clean builds per version alternated after one warmup. All 10,520 classes were byte-identical and passed JVM verification.

With ravac `a0fd0f4`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,609 passed, 881 were marked `Failed` and 266 `Error`. All 2,594 tests that passed with `ff47097` still passed. Of 3,732 tests that invoked ravac, 2,594 passed. In 519 tests the output differed from the reference file. Command-line options blocked 257 tests. Of nine ignored tests run separately, one passed, seven were marked `Failed` and one `Error`.

The 15 new passes included `ConstantTypes`, which compares strings with `==`, and `EnumSwitchQualified`, which runs an exhaustive `switch` over two enum types. Ravac now uses local `final` constants for string concatenation, integer narrowing and `case` labels. Lambdas and anonymous classes can use these constants without extra capture fields.

Across 187 selector type and `case` constant combinations, both compilers rejected the same 135 with matching errors. The 52 valid combinations produced identical JVM output with `-Xverify:all`. Another 60 programs with locals, lambdas and anonymous classes all matched exit codes, and 40 matched diagnostics.

Median service build time (5,206 sources, JDK 25) went from 4,170 to 4,183 ms. Four clean builds per version alternated after one warmup. Of 10,520 class files, 10,518 were byte-identical. The JVM verified all of them.

With ravac `ff47097`, jtreg ran 3,756 OpenJDK 21 GA tests. 2,594 passed, 896 were marked `Failed` and 266 `Error`. All 2,587 tests that passed with `2fa8538` still passed. Of the seven new passes, three check generated bytecode or class file attributes and four check diagnostics. Of 3,732 tests that invoked ravac, 2,579 passed. In 530 tests the output differed from the reference file. Of nine ignored tests run separately, one passed, seven were marked `Failed` and one `Error`.

At `ff47097`, ravac removes dead branches after type and flow checks. `ConstFoldTest` produces straight-line bytecode. `DeadCode` and `TypeCasts` preserve the expected type annotations after instruction removal. In 18 methods with locals, annotation counts and bytecode ranges matched javac for every method.

For a generated 240-method program, conditional branches fell from 5,043 to 1,938 and the class file from 281,374 to 167,515 bytes with `-g`. All 480 calls matched javac 21 results and side-effect counts under JVM verification. An unreachable branch with 9,000 increments now compiled to an executable 380-byte class file. A type error in the branch still caused rejection.

In 77 flow comparisons both compilers returned the same exit code. Diagnostics also matched in 70. The seven discrepancies involved calls to an unknown method. At `ff47097`, `lvti/ConstantTypes` failed because concatenating two local `final var` strings produced a different object reference from the string literal.

Median service build time went from 4,462 to 4,438 ms for 5,206 sources. Four clean builds per version alternated after one warmup on JDK 25. Of 10,520 class files, 10,510 were byte-identical. The JVM verified them all.

With `2fa8538`, 2,587 tests passed, 903 were marked `Failed` and 266 `Error`. All 2,582 tests that passed with `5dad31e` still passed.

The five new passes were `AddReferenceThis`, `NestTypeAnnotation`, `Synthetic/EnumTest`, `BigEnum` and `AnnotationToStringTest`. A separate javac client can now use `static final int CASE = (int) 3.5` as a `case` label. In 2,422 field constant comparisons, both type and value matched javac 21. OpenJDK's enum with 4,000 constants compiled and ran with JVM verification.

Median service build time (5,206 sources, JDK 25) went from 4,318 to 4,268 ms. Four clean builds per version alternated after one warmup. The JVM verified all 10,520 class files. For a class with 5,000 constant integer fields the median fell from 38.43 to 9.40 ms over seven clean builds per version. The class file shrank from 194,102 to 144,102 bytes.

With `5dad31e`, 2,582 tests passed, 908 were marked `Failed` and 266 `Error`. All 2,572 tests that passed with `0378903` still passed.

Ravac checks static declarations in inner classes for Java 8–15. Constant fields are permitted. In 216 declaration comparisons and 27 more with nested types and combined errors, exit codes and diagnostics matched javac 21. `InnerNamedConstant_2` produced the four expected errors on Java 15 and one on Java 21. `ExpressionSwitch` matched Java 9 diagnostics but stopped in the Java 21 section on local class access to a local variable and on type inference.

Median service build time was 4,336 ms before and 4,330 ms after. Four clean builds per version alternated after one warmup on JDK 25. Of 10,520 class files, 10,517 were byte-identical. The other three load floating-point constants from the constant pool. The JVM verified all class files.

With `0378903`, 2,572 tests passed, 918 were marked `Failed` and 266 `Error`. All 2,553 tests that passed with `8cab4e8` still passed.

Ravac can target Java 8–15. For targets before Java 11 it generates access methods for private members in nested classes. A program using those accesses and an interface lambda matched javac output on Java 8u492 with JVM verification. Both compilers matched exit codes in 24 comparisons of language rules and API access. Diagnostics matched in 22. Ravac missed a Java 9 warning about `var` and used a different error for `List.of` on Java 8.

Median service build time was 4,616 ms before and 4,417 ms after. Four clean builds per version alternated after one warmup on JDK 25. All 10,520 class files from 5,206 sources were byte-identical and passed JVM verification.

With `8cab4e8`, 2,553 tests passed, 893 were marked `Failed` and 310 `Error`. All 2,550 tests that passed with `39b7736` still passed.

At `8cab4e8`, ravac checks element type accessibility when a varargs call creates an array. `T6313164` produced all five expected errors, including two calls where `null` makes the type parameter take its declared upper bound. `T7175433` and `Neg18` also passed. `VarargsInferredPrivateType` matched Java 21 diagnostics and then stopped at `--release 8`. A JVM test also verifies forwarding an existing array and packing elements of a public subtype.

In 72 comparisons, diagnostics and exit codes matched javac 21. The 36 programs compiled against both library source and class files built by javac.

Median service build time was 4,273 ms before and 4,265 ms after. Four clean builds per version alternated after one warmup on JDK 25. All 10,520 class files from 5,206 sources were byte-identical and passed JVM verification.

With `39b7736`, 2,550 tests passed, 897 were marked `Failed` and 309 `Error`. All 2,542 tests that passed with `a60537c` still passed.

At `39b7736`, ravac warns when an array or `null` as the final argument of a varargs call can also be interpreted as a single element. `VarargsWarn` distinguishes such a call to `invokeWithArguments` from calls to signature-polymorphic methods. `ErroneousParameters` produced all five expected errors with source positions. Across 150 direct comparisons of calls, parameter declarations and warning flags, diagnostics and exit codes matched javac 21.

Service build time was 4,252 ms before and 4,321 ms after (+1.6%). Median of four alternating clean builds per version after one warmup on JDK 25. All 10,520 class files from 5,206 sources were byte-identical between versions and passed JVM verification.

With `a60537c`, 2,542 tests passed, 902 were marked `Failed` and 312 `Error`. All 2,532 tests that passed with `e7914e2` still passed.

At `a60537c`, ravac matched javac 21 diagnostics in 43 redundant cast comparisons. Cases covered annotated types, wildcards, nested casts and constant fields. In 22 `MethodHandle` and `VarHandle` examples, calls had identical JVM method signatures. A program with primitive, reference and `void` returns and conditional arguments produced identical output with JVM verification.

`TestCP` checks signatures in the generated class files. `MultiReleaseJarAwareSJFM` uses a method handle at runtime. At `a60537c`, `meth/VarargsWarn` lacked a warning for an ordinary `invokeWithArguments` call with `Integer[]`.

The service build took 4,138 ms with `e7914e2` and 4,181 ms with `a60537c`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 classes from 5,206 sources were byte-identical and the JVM verified them.

With `e7914e2`, 2,532 tests passed, 904 were marked `Failed` and 320 `Error`.

All 2,511 tests that passed with `e09d298` still passed. Twenty-one new tests passed, including `ExtendsScope`, `LambdaConv18` and `MaxDiagsRecompile`. Ravac reports missing types with source positions and limits output with `-Xmaxerrs`. In 102 direct comparisons of invalid programs, 93 matched javac 21 diagnostics. Differences included an unknown return type for an annotation element and error order for a field with both an unknown type and an unknown annotation.

In a separate run of the nine ignored tests, `AbsolutePathTest` passed with both compilers. Ravac recorded seven `Failed` and one `Error`. JDK 21 javac recorded eight `Failed`.

The 5,206-source service build took 4,339 ms with `e09d298` and 4,334 ms with `e7914e2`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With `e09d298`, 2,511 tests passed, 924 were marked `Failed` and 321 `Error`.

All 2,501 tests that passed with `3ba7468` still passed. Three previously rejected programs compiled and ran, including `UncommonParamNames`. Seven negative tests received the expected diagnostics for illegal characters, character literals and text blocks.

JVM reflection returned identical names for 2,735 Unicode fields compiled by ravac and javac 21. Clients built by either compiler could use a library built by the other. Of 87 character literals, strings and text blocks, 85 matched outcomes and 79 either succeeded or had identical diagnostics. Ravac still rejected unpaired UTF-16 surrogates in strings and text blocks. For a newline in an unterminated string, javac can report an extra syntax error.

Median clean service build time was 4,196 ms with `3ba7468` and 4,222 ms with `e09d298` over eight builds per version. An initial series of four gave 4,256 and 4,442 ms. Both used JDK 25, one warmup and alternating order. Separate profiling measured tokenization and declaration indexing at 10 ms in both versions. All 10,520 classes from 5,206 sources were byte-identical and passed JVM verification.

With `3ba7468`, 2,501 tests passed, 934 were marked `Failed` and 321 `Error`.

Four tests previously blocked by `-encoding` passed. `TextBlockLang` and `T6306137` compiled and ran. `TestFilerConstraints` completed annotation processing with ISO-8859-1. `Unmappable` received the expected diagnostic for an invalid ASCII byte. All 2,497 tests that passed with `cdaac02` still passed.

Outcomes and diagnostics matched javac 21 in 149 source encoding comparisons. Seventeen combinations of character sets, aliases and byte order produced identical JVM output. Both compilers compiled a Windows-1252 source from an annotation processor. When a file contains both invalid bytes and syntax errors, javac can report more errors than ravac.

The 5,206-source service build took 4,542 ms with `cdaac02` and 4,524 ms with `3ba7468`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With `cdaac02`, 2,497 tests passed, 934 were marked `Failed` and 325 `Error`.

All 2,487 tests that passed with `ea16871` still passed. Six invalid programs were rejected as expected and four tests received the correct diagnostics. Changes covered parentheses around an entire statement such as `(f());`, assignments in conditionals and lambdas with `void` return types. A call with a parenthesized receiver such as `(obj).f();` remains valid.

Outcomes and diagnostics matched javac 21 for 140 expressions in different statement positions and 96 combinations of assignments and conditionals. Nine programs with overloads and lambdas produced matching JVM results.

The 5,206-source service build took 4,146 ms with `ea16871` and 4,169 ms with `cdaac02`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With `ea16871`, 2,487 tests passed, 944 were marked `Failed` and 325 `Error`.

All 2,468 tests that passed with `cb66a1a` still passed. Seventeen tests previously blocked on `-Xlint:serial` passed. These included all 13 in `warnings/Serial`. `T6500343b` compiled and ran with conditional constant expressions as `case` values. `CastInCaseLabel` accepted a cast to `String` in a `case`.

Diagnostics matched javac 21 across 228 serialization declaration variants. For 160 additional static fields, `javap` showed matching constant values or identical absence of a value. A JVM test verified that a javac client could use ravac's constant after removing the library class. A `double serialVersionUID` initialized with `1.5 * 3.0` still triggered an extra missing-constant-value warning.

The 5,206-source service build took 4,212 ms with `cb66a1a` and 4,279 ms with `ea16871`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With `cb66a1a`, 2,468 tests passed, 946 were marked `Failed` and 342 `Error`.

All 2,451 tests that passed with `0e53fbe` still passed. Six invalid programs that previously compiled were rejected as expected. Ten tests received the correct diagnostics and a valid program with `finally` compiled. Coverage included multicatch, implicit resource closing and checked exceptions in lambdas.

In a separate comparison, 123 combinations of `throw`, `catch`, `finally` and `throws` matched javac 21 diagnostics. All 25 additional cases matched outcomes, with extra errors in two. Ravac reported a cascading error in an invalid `catch` block and an extra exception type for `throw e` after multicatch.

The 5,206-source service build took 4,162 ms with `0e53fbe` and 4,135 ms with `cb66a1a`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With `0e53fbe`, 2,451 tests passed, 963 were marked `Failed` and 342 `Error`.

All 2,424 tests that passed with `40eb137` still passed. Of the 27 new passes, 16 had previously compiled despite an expected rejection, ten had diagnostic differences and one had been incorrectly rejected. Changes covered override access, `static`, `final`, checked exceptions and warnings for generic return and exception types.

Diagnostics matched javac 21 across 128 access and modifier combinations and 192 `throws` combinations for direct and inherited implementations. A JVM test confirmed that an anonymous class can declare and throw an exception with a type parameter from the enclosing method.

The 5,206-source service build took 4,339 ms with `40eb137` and 4,340 ms with `0e53fbe`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With `40eb137`, 2,424 tests passed, 990 were marked `Failed` and 342 `Error`.

All 2,395 tests that passed with `95ac721` still passed. Ravac rejected 18 previously accepted invalid programs and produced expected diagnostics in eleven other tests. These included `InconsistentReturn` with both `int f()` and `void f()`, and `T7034495` with two interfaces each using a wildcard in a type bound.

Conflict diagnostics matched javac 21 for 841 return type pairs in direct overrides and the same 841 pairs inherited from two interfaces. Both compilers built all valid combinations, 195 and 169 respectively. The JVM also ran a regression test calling covariant and generic methods through interface references.

The 5,206-source service build took 4,172 ms with `95ac721` and 4,217 ms with `40eb137`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With `95ac721`, 2,395 tests passed, 1,019 were marked `Failed` and 342 `Error`.

All 2,366 tests that passed with `920c4c4` still passed. Of the 29 new passes, 19 were invalid programs previously accepted by ravac. The other ten received the expected diagnostics. All eight `T6985719` tests passed. A separate comparison of 529 signature pairs matched javac 21 outcomes and errors for overrides and inheritance from two interfaces. Ravac still accepted the interface in `OverrideChecks/InconsistentReturn`, inheriting both `int f()` and `void f()`.

The 5,206-source service build took 4,078 ms with `920c4c4` and 4,058 ms with `95ac721`. Median of four clean builds after one warmup, alternating versions on JDK 25. All 10,520 class files were byte-identical and passed `-Xverify:all`.

With `920c4c4`, 2,366 tests passed, 1,048 were marked `Failed` and 342 `Error`.

All 2,357 tests that passed with `9b04b39` still passed. `HexFloatLiterals`, `HexThree` and `UnderscoreLiterals` ran on the JVM. Six negative tests received expected diagnostics. Bit patterns for 3,072 generated floating-point literals matched javac 21. For invalid `0x.p2` in a field initializer, ravac still produced an extra missing-semicolon error.

`HexFloatLiterals` compiled in 23.9 ms with ravac and 357.8 ms with javac 21. Median of seven alternating clean builds per compiler after one warmup. An equivalent JDK 25 service benchmark with four clean builds took 4,084 ms with `9b04b39` and 4,172 ms with `920c4c4`. The JVM verified all 10,520 class files.

With `9b04b39`, 2,357 tests passed, 1,057 were marked `Failed` and 342 `Error`.

All 2,320 tests that passed with `6c331fe` still passed. Of the 37 new passes, 31 were rejected as expected and six ran on the JVM. In `lambda/MostSpecific`, 25 of 32 passed, up from one. The remaining seven involved generic inference and `--should-stop=ifError=ATTR`.

The 5,206-source service build took 4,347 ms with `6c331fe` and 4,219 ms with `9b04b39`. Median of four clean builds after one warmup, alternating versions on JDK 25. The JVM verified all 10,520 class files.

With `6c331fe`, 2,320 tests passed, 1,094 were marked `Failed` and 342 `Error`.

All 2,171 tests that passed with `756da40` still passed. Of the 149 new passes, 55 invoked a processor with Java sources and full compilation. In 93, processor invocations used `-proc:only` or class names as inputs. One used `-proc:none`. Another seven progressed beyond the command-line error before failing.

A regression test generates two Java sources over multiple processing rounds, one binary class and one resource. The JVM ran the program. Class files for the three Java sources matched a direct ravac build byte for byte. AutoService generated the same service registration for the NullAway models as in the Maven build.

Without processors the 5,206-source service build took 4,232 ms with `756da40` and 4,214 ms with `6c331fe`. Median of four clean builds after one warmup, alternating versions on JDK 25. The JVM verified all 10,520 class files.

With `756da40`, 2,171 tests passed, 1,087 were marked `Failed` and 498 `Error`.

Six more tests passed than with `fe4ddbb`. Five negative tests received expected diagnostics, including `BadConstructorModifiers` and `AnnotationTypeElementModifiers` with `--release 16`. Ravac also built `T6397044` with a native method. The test then used the JDK compiler API to read modifiers from its own source. All previously passing tests passed again.

The 5,206-source service build took 4,028 ms with `fe4ddbb` and 4,037 ms with `756da40`. Median of four clean builds after one warmup, alternating versions on JDK 25. The JVM verified all 10,520 class files.

With `fe4ddbb`, 2,165 tests passed, 1,091 were marked `Failed` and 500 `Error`.

All 2,125 tests that passed with `8c54f26` still passed. Forty more negative tests passed. Ravac rejected seven previously accepted programs and produced the expected diagnostics for the remaining 33. In `annotations/repeatingAnnotations`, 47 of 49 passed. The remaining two required `--release 8` and `-processor`.

A separate javac 21 comparison covered 512 annotation and container combinations. Both compilers produced identical diagnostics for the 359 invalid combinations. Both built all 153 valid combinations and the JVM verified all 460 class files from each build.

For the 5,206 service sources the median was 4,466 ms with `8c54f26` and 4,396 ms with `fe4ddbb`. Four clean builds per version alternated after one warmup on JDK 25. The JVM verified all 10,520 class files.

With `8c54f26`, 2,125 tests passed, 1,131 were marked `Failed` and 500 `Error`.

All 2,078 tests that passed with `0c32370` still passed. Forty-seven more negative tests passed. Ravac rejected `hashCode()` as an annotation element. The remaining 46 received expected diagnostics, including all 15 messages in `T6881115` for missing and duplicate values in nested annotations.

Median time for the 5,206 service sources was 4,166 ms before and 4,167 ms after. Four clean builds alternated after one warmup on JDK 25. The JVM verified all 10,520 class files.

With `0c32370`, 2,078 tests passed, 1,178 were marked `Failed` and 500 `Error`. All 2,055 tests that passed with `3ecc932` still passed.

The 23 new passes included type annotations on casts, receivers, resources and alternatives in `catch`. `TestNewCastArray` ran its class file check. `classfile/TypeCasts` still found an extra annotation because ravac generated bytecode for an `if (false)` branch. Two tests moved from `Failed` to `Error` on reaching the `-processor` and `-XDaccessInternalAPI` flags.

With `3ecc932`, 2,055 tests passed, 1,203 were marked `Failed` and 498 `Error`. All 2,033 tests that passed with `bb4a110` still passed.

Of 22 new passes, 14 covered variable assignment in boolean expressions, loops and `assert`. Eight used javac's historical `-O` flag. A separate comparison of 490 methods with boolean expressions matched javac 21 diagnostics.

`DeepStringConcat` contains 32,001 string literals. Compilation fell from 36.6 ms with `bb4a110` to 16.9 ms with `3ecc932` when the parser began folding them incrementally. Median of eleven clean builds after one warmup, alternating versions on JDK 21. The program's length check passed with `java -Xverify:all`.

With `bb4a110`, twelve more tests passed than with `e49a9d4`. Ten of thirteen `-Xlint:rawtypes` tests passed. Three still failed while processing functional interfaces or nested classes. Two other lambda tests, `T8023558a` and `T8023558c`, also passed.

With `e49a9d4`, nineteen more tests passed than with `981565d`, five valid programs and fourteen negative tests. The JVM ran `Test255` with all 255 dimensions in one `multianewarray` instruction. `ArrayDims1` through `ArrayDims5` gave the expected results. Ravac also supports dimensions after method parameter lists and rejects static member classes selected through a parameterized type. `lambda/MethodReference64` still differed in constructor reference diagnostics.

With `981565d`, 27 more tests passed than with `d54ecb5`. Three were valid programs previously rejected by ravac. The other 24 received expected diagnostics for uninitialized variables and illegal assignments. A JVM test verifies assignment of two `final` fields when a constructor returns through nested `finally` blocks. At this revision ravac rejected loops in `T4720379` and `T4720751` and accepted a read of an uninitialized field in an anonymous class in `T4725725`.

With `d54ecb5`, 39 more tests passed than with `a112628`, including all 19 in `lambdaShapes`. Ravac compiled methods with `strictfp`, conversions from `char` to `Character`, and `switch` with a `static final byte` label. TestNG ran 34 cases in `DefaultMethodsTest` and 2,586 in `FDTest`. The other 17 entries in the group had no active TestNG cases. Test code using `ToolProvider.getSystemJavaCompiler()` compiles its examples with the JDK's javac.

With `a112628`, 61 more tests passed than with `fb3207b`, including 28 class file tests and 14 enum tests. Ravac compiles enum constants with their own class bodies and converts integers to the annotation element type. All six `TestEnum` tests in `enum/forwardRef` received expected diagnostics. Ravac still accepted some static field references rejected by javac, including in an enum initializer lambda and a read of a `static final int` initialized by a call.

With `fb3207b`, 36 of 38 tests previously blocked in `ComboTestHelper` passed. `TestInvokeDynamic` also passed. `DiamondAndInnerClassTest` stopped at `-Xlint:all`. Ravac compiles the helper class and test programs. Tests compiling their own generated examples use the JDK compiler API.

At `075e386`, 66 more tests passed than at `62efb22` after fixes to field lookup, calls, method references and superclass constructor calls. Of these, 36 were documentation tests using the `DocCommentTester` helper.

### Compilation times at `62efb22`

All 1,763 tests that passed with `62e63cf` still passed. The three that previously timed out also passed. The table shows median compilation times over seven runs per test after one warmup on JDK 21, using a fresh process and empty output directory. For the two lambda tests, `javap` confirmed all 31 calls selected the same overloads as javac.

| OpenJDK test | ravac | javac |
| --- | ---: | ---: |
| `DeeplyChainedNonPolyExpressionTest` | 15 ms | 218 ms |
| `NestedLambdaNoGenerics` | 15 ms | 224 ms |
| `NestedLambdaGenerics` | 400 ms | 487 ms |

The same 5,206 service sources took 4,056 ms with `62e63cf` and 4,052 ms with `62efb22`. Median of four clean builds after one warmup, alternating versions on JDK 25. The JVM verified all 10,520 class files.
