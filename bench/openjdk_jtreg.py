"""Run OpenJDK's javac tests with ravac as jtreg's external compiler."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys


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


def build_shim():
    """Builds the native `bin/javac` and memoizing `bin/java` in bench/jtreg-shim."""
    repo = Path(__file__).resolve().parents[1]
    target = repo / "target/jtreg-shim"
    subprocess.run(["cargo", "build", "--quiet", "--release", "--manifest-path",
                    repo / "bench/jtreg-shim/Cargo.toml", "--target-dir", target], check=True)
    return target / "release/jtreg-shim"


def run(args):
    home = Path(os.environ["JAVA_HOME"]).resolve()
    suite = args.checkout.resolve() / "test/langtools/tools/javac"
    work = args.output.resolve()
    work.mkdir(parents=True, exist_ok=False)
    jdk = work / "jdk"
    (jdk / "bin").mkdir(parents=True)
    for path in home.iterdir():
        if path.name != "bin":
            (jdk / path.name).symlink_to(path)
    for path in (home / "bin").iterdir():
        if path.name != "javac" and (path.name != "java" or not args.memo):
            (jdk / "bin" / path.name).symlink_to(path)
    (work / "calls.jsonl").touch()
    jtreg_hash = hashlib.sha256(args.jtreg.read_bytes()).hexdigest()
    store = args.memo.expanduser().resolve() if args.memo else ""
    (work / "shim.conf").write_text(
        f"home={home}\nravac={args.ravac.resolve()}\nstore={store}\njtreg_hash={jtreg_hash}\n")
    shim = build_shim()
    for tool in ["javac", "java"] if args.memo else ["javac"]:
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
    results = work / "report/text/summary.txt"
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
    return code


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--jtreg", type=Path, required=True, help="jtreg.jar")
    parser.add_argument("--ravac", type=Path, default=Path(__file__).resolve().parents[1] / "target/release/ravac")
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--run-ignored", action="store_true", help="also run tests marked @ignore")
    parser.add_argument("--tests", nargs="+", help="paths under tools/javac")
    parser.add_argument("--memo", type=Path, default=Path("~/.cache/ravac/jtreg-memo"),
                        help="store of test JVM results, replayed when their inputs are unchanged")
    parser.add_argument("--no-memo", dest="memo", action="store_const", const=None,
                        help="run every test JVM")
    sys.exit(run(parser.parse_args()))
