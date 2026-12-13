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

## Profile-guided optimization (PGO)

`bench/pgo.sh CHECKOUT [MODULE ...]` builds `target/pgo/release/ravac` using serial compilation of the supplied modules as training data. With no module arguments it trains on the checkout root. Each module needs its sources in `src/main/java` and its compile classpath in `target/compile-cp.txt` (one path-separated line). The script requires `llvm-profdata` (available in Xcode). With `--cfg ravac_pgo`, ravac writes the profile before `_exit`. Code absent from the training workload may run more slowly. Run Cargo tests against the PGO build with `RUSTFLAGS="-Cprofile-use=target/pgo/ravac.profdata" cargo test --release --target-dir target/pgo`.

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

`bin/javac` and the memoizing `bin/java` are one native program, built from `bench/jtreg-shim` with Cargo on each run. It reads `shim.conf` in the results directory. A Python adapter cost about 70 ms per compiler call, more than ravac itself. With a warm memo at load 75–95 on 18 cores, JDK 25 took 37 s instead of 70 s with the Python adapter.

The adapter passes jtreg's source files, search paths and compiler flags to ravac. It forwards JVM flags for explicit annotation processing. The JDK's JSR 269 engine runs processing rounds, then ravac compiles original and generated sources for a full build. With `-XDrawDiagnostics`, ravac reports positions and javac keys for incompatible assignments, returns, conversions and cyclic annotation elements, among others. Jtreg treats unknown flags as errors even for `@compile/fail`. Without a reference file a negative test can pass for a different reason than with javac.

Results include `report/html/report.html`, `report/text/summary.txt`, one `.jtr` per test under `work/`, the adapter log `calls.jsonl` and `summary.json`. The `with_ravac_call` field counts tests with at least one recorded ravac invocation per outcome. Jtreg exits nonzero on discrepancies; with a passed list the script's exit code follows that list instead (see "Running all verification"). Add `--run-ignored` to run tests marked `@ignore`.

By default the script memoizes test JVMs in `~/.cache/ravac/jtreg-memo`. The suite, the JDK and jtreg are fixed, so a `java` run's result depends only on what ravac wrote. A run whose arguments, environment, scratch directory and test classes match a stored run that passed is replayed. Its stdout, stderr, exit code and file changes are replayed too. Library class directories are shared by concurrent tests and fill up in varying order, so only files present in both runs must match. Ravac writes library classes (such as `toolbox`) to a test's own class directory when the shared one is not built yet. These are not part of the key; the copy a test loads, its own or the shared one, must match the stored run. Runs that start ravac themselves are not stored. The compilation of jtreg's `@requires` property classes with the JDK's javac is replayed too. After a ravac change, only tests whose class files changed start a JVM. `summary.json` reports hits and misses under `memo`. Use `--no-memo` for result runs, or delete the directory to reset the memo.

Test JVMs that set no `-XX` options of their own run with `-XX:TieredStopAtLevel=1` and a CDS archive of javac's classes. Most tests run javac or a short program, so C1 alone and fewer class loads suit them better than C2. The archive is built once per JDK in `~/.cache/ravac/cds`. JDK 25 logs an error to stdout when module options don't match the archive and then runs without it, so the script turns off `cds` and `aot` logs. Without the memo at load 45–75 on 18 cores, JDK 21 took 99–161 s instead of 207 s, and its `main` sections took 890 s instead of 2,251 s. JDK 25 took 184 s instead of 297 s. With a warm memo, JDK 21 took 32 s and JDK 25 23 s. Results and the `i -= 2` mutant's 8 lost tests were the same. `--java-flags ""` turns this off; `--java-flags=...` sets other flags.

`calls.jsonl` records wall and CPU seconds per compiler call. To compare compile times with javac, run the suite a second time with a script that execs the JDK's `javac` as `--ravac` (and `--no-memo`), then list the `@compile` tests with the worst ratios:

```sh
python3 bench/jtreg_compile_times.py target/openjdk-21 RAVAC_RESULTS JAVAC_RESULTS --top 10
```

On JDK 21 (December 9, 2026, load 30–50), no `@compile` test compiled slower with ravac than with javac; the worst ratio was 1.0 (`VacuousEnum`, annotation processing). Over all 2,479 tests ravac took 122 s and javac 1,266 s. Before that, the ten worst were annotation processing and plugin calls (5–11×), because each call compiled the extension host in its own JVM. Its classes are now cached in `~/.cache/ravac/processor-host` per JDK and host source. `T8046685` (48 nested generic calls) took 6 s before nested calls propagated minimal inference contexts like javac. Against a warm in-process javac (JDK 21, best of 15, load 20–25), `T8046685` took 0.011 s with ravac (javac 0.011 s, ravac before 0.160 s), and `NestedLambdaGenerics` 0.150 s (javac 0.170 s, ravac before 0.596 s). Ravac now reuses a nested call's lifted variables and bounds, and skips checking a nested call on its own when the enclosing inference already covered it, like javac's deferred-attribution cache.

Three checks on JDK 21 confirmed the memo:
- With a warm memo, 96% of JVM runs were replayed, with the same results.
- An older binary that loses `TargetType02` lost the same test as its run without the memo.
- A mutant that compiles `i--` as `i -= 2` failed the same 8 tests with and without the memo.

All 3,747 active OpenJDK 21 tests and all 884 Cargo tests passed on JDK 21. Nine jtreg tests were marked `@ignore`. [OpenJDK 21 results](openjdk-21-javac.json)

All 3,931 active OpenJDK 25 GA javac tests passed on December 5, 2026. Of these, 3,916 recorded at least one ravac invocation. The default run reported four `Test ignored` results. One additional variant of `T7142086` requires a debug JVM. The release JVM variant passed. Use `jdk-25-ga`, JDK 25 and jtreg 7.5.1 in the setup above. Include `make/langtools/src/classes/build/tools/symbolgenerator` in the sparse checkout. [OpenJDK 25 results](openjdk-25-javac.json)

In a separate run of the four ignored OpenJDK 25 tests, `Paths/AbsolutePathTest` and `referenceinfos/Lambda` passed with both compilers. `referenceinfos/NestedTypes` uses the JDK compiler API and 36 of 376 subtests failed with both. The reference for `warnings/suppress/TypeAnnotations` cites line 12 for an annotation on line 17. Both compilers reported line 17.

## Cargo tests with memoized JDK tools

`python3 bench/cargo_test.py [cargo test arguments]` runs `cargo test` with `JAVA_HOME` set to a view of the JDK in `target/test-jdk`. Its `javac`, `java` and `javap` are `bench/jtreg-shim` in tool mode. A tool run inside a test's `ravac-<name>-<pid>` directory is replayed from `~/.cache/ravac/test-memo` when its arguments, environment and every file in that directory and in other paths it names are unchanged. Output, exit code and file changes are replayed. Ravac always runs, and so does every tool run that reads ravac's changed output. Runs that name a possible output outside the directory, and Java runs with `--patch-module` or `-m` (ravac's annotation processing host), are not memoized. `--no-memo` runs plain `cargo test`.

With JDK 21 at load about 30 on 18 cores, a warm run took 41 s (220 s CPU) instead of 171 s (1,610 s CPU). About 170 of 3,950 tool runs read inputs that differ on each run and 225 are not memoizable. A mutant that compiles `i--` as `i -= 2` failed the same two tests with and without the memo.

## Open source libraries

`bench/libraries/` times ravac against javac on pinned releases of open source libraries listed in `projects.toml`. Use Python 3.11+, Git, Maven and a JDK in `JAVA_HOME` (JDK 25 for Spring), and build ravac with `cargo build --release`.

```sh
cd bench/libraries
python3 capture.py jackson-databind   # clone, build with javac and record the compilation
python3 verify.py jackson-databind    # byte comparison, JVM verification, library tests
python3 measure.py jackson-databind   # timings
```

`capture.py` builds each library with Maven or Gradle, using `javac_capture.py` as the forked compiler, and records the exact javac arguments of each benchmarked module in `work/libraries/`. For Gradle, the init script `capture.gradle` forks every `JavaCompile` task and turns Error Prone off. The wrapper sits in a copy of the JDK home that is made of links, so Gradle toolchains accept it. Before timing, the javac plug-ins (such as Error Prone and NullAway) and their options are removed, since they only check code and do not change the class files. So are `-Werror`, `-Xdoclint` and `-h`, and classpath entries that do not exist. Sources generated by annotation processors during the capture build are added to the source list, and both compilers run with `-proc:none`. Both compilers get the same argument file.

`measure.py` alternates three variants in fresh processes with an empty output directory: javac, ravac, and ravac with `RAVAC_JOBS=1`. It also times javac in one long-lived JVM after warmups (`WarmJavac.java`), which is how a Gradle daemon or `mvnd` runs it. Results, including all samples, CPU time and peak memory, go to `results/<library>.json`.

`verify.py` compiles with both compilers and compares the class files, loads all of ravac's classes with `-Xverify:all`, and runs the library's own tests against ravac's production classes. Maven runs with `-Dmaven.main.skip=true`, and Gradle with `-x <module>:compileJava`. Tests are compiled by javac. JVM verification and the library's tests depend only on ravac's class files, so they are skipped when the class files, the JDK and the project settings match one of the last ten verified runs, recorded in `work/libraries/<project>/verified.json`. On commons-lang this takes a run from 9 minutes to 1 second. A mutant that compiles `i--` as `i -= 2` changed the class files, so the tests ran and failed. Javac's output is reused while the recorded compilation and the JDK are unchanged. Use `--full` to run everything.

Projects marked `pending = true` in `projects.toml` do not compile with ravac yet. `verify.py` and `verify_all.py` skip them unless they are named, as in `python3 verify.py jooq`. `maven_goals` overrides `clean compile` for Maven projects whose build needs a later phase, such as a code generator plugin built in the same reactor.

### Results

These results were measured on December 11, 2026, on an Apple M5 Max (18 cores), with ravac at 3664af5c, JDK 25.0.4 and ECJ 3.42.0. Every compiler got the recorded argument file and an empty output directory. Cold times are the median of three runs after one warmup, each in a fresh process. "javac, warm" is `WarmJavac.java`: the median of five runs after five warmups in one JVM. ECJ got the same arguments without `-Xlint` options and with `-nowarn`.

| Library | Sources | ravac | javac, cold | javac, warm | ECJ, cold | Warm javac / ravac |
|---|---:|---:|---:|---:|---:|---:|
| commons-lang 3.22.0 | 264 | 52 ms | 1,305 ms | 331 ms | 934 ms | 6× |
| jackson-databind 3.3.0 | 578 | 88 ms | 1,949 ms | 616 ms | 1,465 ms | 7× |
| guava 33.8.0 | 610 | 166 ms | 2,651 ms | 1,138 ms | 1,592 ms¹ | 7× |
| lucene-core 10.6.1 | 1,224 | 216 ms | 2,866 ms | 1,382 ms | 2,069 ms | 6× |
| spring-core 7.1.0 | 738 | 111 ms | 2,010 ms | 614 ms | 1,718 ms | 6× |
| spring-beans 7.1.0 | 338 | 66 ms | 1,346 ms | 364 ms | 1,209 ms | 5× |
| spring-context 7.1.0 | 625 | 100 ms | 1,695 ms | 507 ms | 1,444 ms | 5× |
| spring-web 7.1.0 | 794 | 150 ms | 2,273 ms | 758 ms | 1,909 ms | 5× |
| netty-common 4.2.21 | 209 | 56 ms | 1,202 ms | 276 ms | 870 ms | 5× |
| netty-buffer 4.2.21 | 92 | 71 ms | 980 ms | 204 ms | 707 ms | 3× |
| netty-codec-base 4.2.21 | 66 | 26 ms | 634 ms | 95 ms | 566 ms | 4× |
| netty-transport 4.2.21 | 196 | 56 ms | 1,068 ms | 236 ms | 787 ms | 4× |
| netty-codec-http 4.2.21 | 253 | 68 ms | 1,146 ms | 265 ms | 841 ms | 4× |
| netty-handler 4.2.21 | 168 | 55 ms | 1,136 ms | 246 ms | 853 ms | 5× |
| jetty-util 12.1.16 | 187 | 45 ms | 1,275 ms | 292 ms | –² | 6× |
| jetty-io 12.1.16 | 77 | 35 ms | 919 ms | 164 ms | –² | 5× |
| jetty-http 12.1.16 | 88 | 37 ms | 1,027 ms | 188 ms | –² | 5× |
| jetty-server 12.1.16 | 121 | 51 ms | 1,176 ms | 278 ms | –² | 5× |
| eclipse-collections-api 13.0.0 | 1,592 | 108 ms | 1,976 ms | 942 ms | 1,052 ms | 9× |
| eclipse-collections 13.0.0 | 2,134 | 451 ms | 8,676 ms | 6,845 ms | 5,252 ms | 15× |
| jOOQ 3.21.10 | 2,136 | 574 ms | 23,824 ms | 22,798 ms | 5,495 ms¹ | 40× |
| kafka-clients 4.2.0 | 1,692 | 273 ms | 3,469 ms | 1,998 ms | 2,976 ms | 7× |
| kafka-streams 4.2.0 | 692 | 117 ms | 2,165 ms | 872 ms | 1,717 ms¹ | 7× |
| Total | 14,874 | 2,975 ms | 66,769 ms | 41,409 ms | | 14× |

¹ ECJ reported errors but compiled the rest of the sources: 10 for guava, 2 unresolved modules in jOOQ's `module-info.java` and 4 type errors in kafka-streams.
² ECJ did not resolve slf4j on the module path and reported hundreds of errors, so its time is not comparable.

## Eclipse compiler tests (ECJ)

`bench/ecj/` compiles the source sets of Eclipse JDT's compiler regression tests (`org.eclipse.jdt.core.tests.compiler/.../regression/*Test.java`) with javac and ravac. Javac is the reference, not ECJ's expected output. Use Python 3.10+, JDK 21 GA and JDK 25 (paths in `ECJ_JDK21`/`ECJ_JDK25`).

```sh
cargo build --release
python3 bench/ecj/ecj.py fetch                          # pinned ECJ revision → work/ecj-cases.jsonl
python3 bench/ecj/ecj.py run --output work/ecj-results/rN
python3 bench/ecj/groups.py work/ecj-results/rN         # failures grouped by cause
python3 bench/ecj/ecj.py show --output work/ecj-results/rN 'GenericTypeTest.test0010'
```

`Extract.java` parses the test classes with javac's tree API and evaluates each `String[]` of file name/content pairs, whether passed to `runConformTest`/`runNegativeTest` or assigned to `Runner.testFiles`. Test classes with a minimal compliance up to 21 compile with JDK 21 and `--release 21`, newer ones with JDK 25 and `--release 25` (`--enable-preview` for preview tests). Cases with identical sources and flags run once. Javac runs in long-lived JVMs (`JavacServer.java`); its results are cached in `work/ecj-cache`.

A case passes when javac and ravac agree on acceptance and print the same diagnostics (`-XDrawDiagnostics`; `--plain` compares the normal format). For accepted cases they must write the same class files and `javap -c -p -constants` without constant pool indices must match (`code`). Programs with expected conform output or different disassembly run with both compilers' classes. Different output is `run`. Class files are not compared byte for byte, because the constant pool order differs. `ecj_agrees` records whether javac's verdict and output match ECJ's expectation. `run` fails if a case in `passed.txt` no longer passes.

## Checking a behavior-preserving refactor

A refactor must not change what ravac does. `bench/same_output.py` runs the binary from before the change and the new one with identical command lines and compares exit code, stdout, stderr and every written file byte for byte. It needs no javac. Keep a copy of the old binary before you edit:

```sh
cargo build --release && cp target/release/ravac work/ravac-old   # before the change
cargo build --release                                             # after the change
python3 bench/same_output.py --old work/ravac-old                 # --new defaults to target/release/ravac
```

The cases are the ECJ source sets in `work/ecj-cases.jsonl` (`ecj.py fetch`), each compiled with `-XDrawDiagnostics` and with plain diagnostics, and the library modules recorded by `capture.py`, each compiled as a forked build and with `RAVAC_JOBS=1`. `RAVAC_*` variables in the environment are not passed on. `--ecj` and `--libraries [NAME ...]` select a part, `--filter REGEX` selects ECJ cases by id and `--diagnostics raw` halves the ECJ run. The script lists the first differences with a command that reruns the case, keeps both outputs under `work/same-output/`, writes all differences to `work/same-output/report.json` and exits nonzero if any case differs. A library that compiles with neither binary also counts as a failure.

Passing the same binary as `--old` and `--new` checks determinism. When a case differs between two different binaries, the old one runs once more. A case where it differs from itself is listed as `UNSTABLE` and does not fail the run, since it compares nothing.

On December 10, 2026 (b4b33a9, load about 30 on 18 cores) a full run took 173 s: 12,639 ECJ cases in 67 s with `-XDrawDiagnostics` and 81 s without, and 16 library compilations in 25 s. The same binary gave the same output in two ECJ rounds and five library rounds, except for two ECJ cases with plain diagnostics (`GenericsRegressionTest.test443596` and `VarargsTest._test443596`). There ravac reports an internal `no applicable overload` error that prints the address in `CapturedType.site`. A mutant that compiles `i--` as `i -= 2` differed in 15 ECJ cases in each mode and in all 16 library compilations.

## Running all verification

`python3 bench/verify_all.py` runs the release build, `cargo_test.py`, `openjdk_jtreg.py` on JDK 21 and 25, `ecj.py run` and `libraries/verify.py` in order. It prints one line per step and exits nonzero if any step failed. Logs and results go to a fresh directory under `work/verify-all/`. `--only STEP ...` and `--skip STEP ...` select steps (`build`, `cargo`, `jtreg21`, `jtreg25`, `ecj`, `libraries`). The JDKs come from `ECJ_JDK21` and `ECJ_JDK25`. The OpenJDK checkouts and jtreg are expected in `target/` as set up above; `--assets DIR` points to another directory with `openjdk-21`, `openjdk-25`, `jtreg-7.3.1` and `jtreg-7.5.1`.

Both jtreg runs and the ECJ run fail when a test in their passed list (`openjdk-21-passed.txt`, `openjdk-25-passed.txt`, `ecj/passed.txt`) no longer passes; `--baseline` names another list. `openjdk_jtreg.py` picks the list for the JDK in `JAVA_HOME` and lists each lost test with its outcome. Its exit code then follows the baseline alone, because jtreg itself exits nonzero for `@ignore` tests. A jtreg test that was not run counts as lost unless `--tests` leaves it out. `openjdk_jtreg.py CHECKOUT RESULTS --recheck` checks an existing results directory again without running jtreg. `libraries/verify.py` exits nonzero when JVM verification or a library's tests fail.
