"""Run OpenJDK's javac tests with ravac as jtreg's external compiler."""
import argparse
from collections import Counter
import gzip
import hashlib
import json
import os
from pathlib import Path
import posixpath
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile

CDS_SAMPLE = """import java.util.*; import java.util.function.*;
public class Sample<T extends Comparable<T>> {
  record R(int a, String b) {} sealed interface S permits A {} final class A implements S {} enum E { X, Y }
  @Deprecated List<? extends T> xs = new ArrayList<>();
  <U> U map(Function<? super T, U> f, T t) { return f.apply(t); }
  void m() { Runnable r = () -> {}; switch (E.X) { case X -> {} case Y -> {} } Object o = 1;
    if (o instanceof Integer i) {} String s = "a" + 1; for (var x : xs) {} try {} catch (RuntimeException e) {} }
}
"""


def outcomes(results, log):
    counts = Counter()
    reasons = Counter()
    invoked = Counter()
    passed = []
    with log.open() as calls:
        native_tests = {call["test"] for line in calls if (call := json.loads(line))["event"] == "start"}
    for line in results.read_text().splitlines():
        name, outcome = line.split(None, 1)
        state, _, reason = outcome.partition(".")
        reason = reason.strip()
        if reason.startswith("Program `") and " timed out (timeout set to " in reason:
            reason = "Program timed out"
        counts[state] += 1
        if state == "Passed":
            passed.append(name)
        if name in native_tests:
            invoked[state] += 1
        reasons[reason.split(":")[0]] += 1
    return counts, reasons, invoked, sorted(passed)


def jdk_major(home):
    return int(re.search(r'^JAVA_VERSION="(\d+)', (home / "release").read_text(), re.M).group(1))


def lost_tests(baseline, results, tests):
    """Baseline tests under the selected paths that did not pass, with their outcome."""
    outcome = dict(line.split(None, 1) for line in results.read_text().splitlines())
    selected = [posixpath.normpath(posixpath.join("tools/javac", str(t))) for t in tests or ["."]]
    lost = []
    for name in baseline.read_text().split():
        if not any(name == s or name.startswith((s + "/", s + "#")) for s in selected):
            continue
        state = outcome.get(name, "Not run")
        if not state.startswith("Passed"):
            lost.append((name, state))
    return lost


def check_baseline(args, home, results, code=0):
    """Exit code: 1 if a baseline test was lost, else 0. Without a baseline, jtreg's own code, which
    is nonzero on full runs because `@ignore` tests count as errors."""
    baseline = args.baseline or Path(__file__).resolve().parent / f"openjdk-{jdk_major(home)}-passed.txt"
    if not baseline.is_file():
        print(f"no baseline at {baseline}")
        return code
    lost = lost_tests(baseline, results, args.tests)
    print(f"lost against {baseline}: {len(lost)}")
    for name, state in lost:
        print("  LOST", name, state)
    return 1 if lost else 0


def build_shim():
    """Builds the native `bin/javac` and memoizing `bin/java` in bench/jtreg-shim."""
    repo = Path(__file__).resolve().parents[1]
    target = repo / "target/jtreg-shim"
    subprocess.run(["cargo", "build", "--quiet", "--release", "--manifest-path",
                    repo / "bench/jtreg-shim/Cargo.toml", "--target-dir", target], check=True)
    return target / "release/jtreg-shim"


def cds_archive(home):
    """Builds a class data sharing archive of javac's classes, cached per JDK."""
    key = hashlib.sha256(str(home).encode() + (home / "release").read_bytes()).hexdigest()[:12]
    archive = Path("~/.cache/ravac/cds").expanduser() / key / "javac.jsa"
    if archive.is_file():
        return archive
    archive.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as temp:
        temp = Path(temp)
        (temp / "Sample.java").write_text(CDS_SAMPLE)
        java = home / "bin/java"
        quiet = {"stdout": subprocess.DEVNULL, "stderr": subprocess.DEVNULL}
        subprocess.run([java, f"-XX:DumpLoadedClassList={temp / 'classes.lst'}", "-m",
                        "jdk.compiler/com.sun.tools.javac.Main", "-d", temp / "out", temp / "Sample.java"],
                       check=True, **quiet)
        subprocess.run([java, "-Xshare:dump", f"-XX:SharedClassListFile={temp / 'classes.lst'}",
                        f"-XX:SharedArchiveFile={temp / 'javac.jsa'}"], check=True, **quiet)
        os.replace(temp / "javac.jsa", archive)
    return archive


def default_java_flags(home):
    """C1 only and javac's classes from a CDS archive. JDK 25 logs an error to stdout when module options
    don't match the archive, then runs without it, so those logs are off."""
    logs = ["-Xlog:cds=off"]
    if subprocess.run([home / "bin/java", "-Xlog:aot=off", "-version"], capture_output=True).returncode == 0:
        logs.append("-Xlog:aot=off")
    return " ".join(["-XX:TieredStopAtLevel=1", f"-XX:SharedArchiveFile={cds_archive(home)}", *logs])


def archive_work(output):
    """Pack only the jtreg work tree created by this invocation."""
    directory = output / "work"
    archive = output / "work.tar.gz"
    with tarfile.open(archive, "x:gz", compresslevel=1) as tar:
        tar.add(directory, arcname="work")
    # Check the compressed stream and its checksum before removing any files.
    with gzip.open(archive) as stream:
        while stream.read(1024 * 1024):
            pass
    shutil.rmtree(directory)


def run(args):
    home = Path(os.environ["JAVA_HOME"]).resolve()
    suite = args.checkout.resolve() / "test/langtools/tools/javac"
    work = args.output.resolve()
    results = work / "report/text/summary.txt"
    if args.recheck:
        return check_baseline(args, home, results)
    work.mkdir(parents=True, exist_ok=False)
    jdk = work / "jdk"
    if args.java_flags is None:
        args.java_flags = default_java_flags(home)
    (jdk / "bin").mkdir(parents=True)
    for path in home.iterdir():
        if path.name != "bin":
            (jdk / path.name).symlink_to(path)
    for path in (home / "bin").iterdir():
        if path.name != "javac" and (path.name != "java" or not (args.memo or args.java_flags)):
            (jdk / "bin" / path.name).symlink_to(path)
    (work / "calls.jsonl").touch()
    jtreg_hash = hashlib.sha256(args.jtreg.read_bytes()).hexdigest()
    store = args.memo.expanduser().resolve() if args.memo else ""
    (work / "shim.conf").write_text(
        f"home={home}\nravac={args.ravac.resolve()}\nstore={store}\njtreg_hash={jtreg_hash}\n"
        f"java_flags={args.java_flags}\n")
    shim = build_shim()
    for tool in ["javac", "java"] if args.memo or args.java_flags else ["javac"]:
        shutil.copy2(shim, jdk / "bin" / tool)
    ignore = ["-ignore:run"] if args.run_ignored else []
    command = [home / "bin/java", "-jar", args.jtreg.resolve(), "-othervm",
               f"-jdk:{jdk}", f"-w:{work / 'work'}", f"-r:{work / 'report'}",
               f"-conc:{args.jobs}", *ignore, *(suite / t for t in args.tests or ["."])]
    jtreg = subprocess.Popen(command, cwd=work, start_new_session=True)
    try:
        code = jtreg.wait()
    finally:
        # jtreg can kill the javac adapter while its native compiler is still running.
        try:
            os.killpg(jtreg.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        jtreg.wait()
    if results.is_file():
        counts, reasons, invoked, passed = outcomes(results, work / "calls.jsonl")
        summary = {
            "openjdk_revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=suite, text=True).strip(),
            "ravac_sha256": hashlib.sha256(args.ravac.read_bytes()).hexdigest(),
            "jtreg_sha256": jtreg_hash,
            "tests": sum(counts.values()), "outcomes": counts, "reasons": reasons,
            "with_ravac_call": invoked, "run_ignored": args.run_ignored,
        }
        memo_log = work / "memo.jsonl"
        if memo_log.is_file():
            calls = [json.loads(line) for line in memo_log.read_text().splitlines()]
            summary["memo"] = {"hits": sum(c["event"] == "hit" for c in calls),
                               "misses": sum(c["event"] == "miss" for c in calls),
                               "stored": sum(c.get("stored", False) for c in calls)}
        (work / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
        (work / "passed.txt").write_text("".join(name + "\n" for name in passed))
        code = check_baseline(args, home, results, code)
        if args.archive_jtreg_work:
            archive_work(work)
    return code


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--jtreg", type=Path, help="jtreg.jar")
    parser.add_argument("--ravac", type=Path, default=Path(__file__).resolve().parents[1] / "target/release/ravac")
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--archive-jtreg-work", action="store_true",
                        help="replace this run's work directory with work.tar.gz after reporting results")
    parser.add_argument("--run-ignored", action="store_true", help="also run tests marked @ignore")
    parser.add_argument("--tests", nargs="+", help="paths under tools/javac")
    parser.add_argument("--memo", type=Path, default=Path("~/.cache/ravac/jtreg-memo"),
                        help="store of test JVM results, replayed when their inputs are unchanged")
    parser.add_argument("--no-memo", dest="memo", action="store_const", const=None,
                        help="run every test JVM")
    parser.add_argument("--java-flags", help="JVM flags for test JVMs that set no -XX options; default: C1 "
                        "only and a cached CDS archive of javac, which halves a cold run; \"\" for none")
    parser.add_argument("--baseline", type=Path, help="passed list that must not shrink; default: "
                        "bench/openjdk-N-passed.txt for the JDK in JAVA_HOME")
    parser.add_argument("--recheck", action="store_true",
                        help="check an existing results directory against the baseline without running jtreg")
    args = parser.parse_args()
    if not args.jtreg and not args.recheck:
        parser.error("--jtreg is required")
    sys.exit(run(args))
