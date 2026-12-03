"""Kjør OpenJDKs javac-tester med ravac som jtregs eksterne kompilator."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import sys


def record(log, **entry):
    with open(log, "ab", buffering=0) as output:
        output.write((json.dumps(entry, ensure_ascii=True) + "\n").encode())


def compiler(home, ravac, log, arguments):
    original = arguments
    arguments = []
    for arg in original:
        if arg.startswith("@") and Path(arg[1:]).is_file():
            arguments.extend(Path(arg[1:]).read_text().splitlines())
        else:
            arguments.append(arg)
    props = dict(a[len("-J-D"):].split("=", 1) for a in arguments if a.startswith("-J-Dtest.") and "=" in a)
    test = props.get("test.name")
    infrastructure = Path(log).parent / "work/extraPropDefns"
    if test is None and "-d" in arguments:
        dest = Path(arguments[arguments.index("-d") + 1]).resolve()
        if dest.parent == infrastructure:
            return subprocess.run([Path(home) / "bin/javac", *original]).returncode
    processing = any(a in ("-processor", "-processorpath", "--processor-path", "-proc:only", "-proc:full")
                     or a.startswith("--processor-path=") for a in arguments)
    translated = []
    args = iter(arguments)
    for arg in args:
        if arg.startswith("-J") and not processing:
            continue
        if arg in ("--class-path", "-classpath", "-cp"):
            paths = next(args, "").split(os.pathsep)
            existing = [p for p in paths if p and Path(p).exists()]
            if existing:
                translated.extend(["-cp", os.pathsep.join(existing)])
            continue
        translated.append(arg)

    record(log, event="start", test=test, args=translated)
    result = subprocess.run([ravac, *translated], env={**os.environ, "JAVA_HOME": str(home)}, stderr=subprocess.PIPE)
    sys.stderr.buffer.write(result.stderr)
    diagnostic = result.stderr.decode(errors="replace")
    status = result.returncode
    if status == 1 and (diagnostic.startswith("ravac: unsupported option") or
                        diagnostic.startswith("ravac: usage:")):
        status = 2
    elif status not in (0, 1, 2, 3, 4):
        status = 4
    record(log, event="finish", test=test, returncode=result.returncode,
           jtreg_code=status, diagnostic=diagnostic[:1200])
    return status


def outcomes(results, log):
    counts = Counter()
    reasons = Counter()
    invoked = Counter()
    with log.open() as calls:
        native_tests = {call["test"] for line in calls if (call := json.loads(line))["event"] == "start"}
    for line in results.read_text().splitlines():
        name, outcome = line.split(None, 1)
        state, _, reason = outcome.partition(".")
        reason = reason.strip()
        if reason.startswith("Program `") and " timed out (timeout set to " in reason:
            reason = "Program timed out"
        counts[state] += 1
        if name in native_tests:
            invoked[state] += 1
        reasons[reason.split(":")[0]] += 1
    return counts, reasons, invoked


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
        if path.name != "javac":
            (jdk / "bin" / path.name).symlink_to(path)
    (work / "calls.jsonl").touch()
    wrapper = jdk / "bin/javac"
    adapter = work / "openjdk_jtreg.py"
    shutil.copyfile(__file__, adapter)
    launch = [sys.executable, adapter, "compiler", home, args.ravac.resolve(),
              work / "calls.jsonl"]
    wrapper.write_text("#!/bin/sh\nexec " + shlex.join(map(str, launch)) + ' "$@"\n')
    wrapper.chmod(0o755)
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
        counts, reasons, invoked = outcomes(results, work / "calls.jsonl")
        summary = {
            "openjdk_revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=suite, text=True).strip(),
            "ravac_sha256": hashlib.sha256(args.ravac.read_bytes()).hexdigest(),
            "jtreg_sha256": hashlib.sha256(args.jtreg.read_bytes()).hexdigest(),
            "tests": sum(counts.values()), "outcomes": counts, "reasons": reasons,
            "with_ravac_call": invoked, "run_ignored": args.run_ignored,
        }
        (work / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    return code


if __name__ == "__main__":
    if sys.argv[1:2] == ["compiler"]:
        sys.exit(compiler(*sys.argv[2:5], sys.argv[5:]))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--jtreg", type=Path, required=True, help="jtreg.jar")
    parser.add_argument("--ravac", type=Path, default=Path(__file__).resolve().parents[1] / "target/release/ravac")
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--run-ignored", action="store_true", help="kjør også tester merket @ignore")
    parser.add_argument("--tests", nargs="+", help="stier under tools/javac")
    sys.exit(run(parser.parse_args()))
