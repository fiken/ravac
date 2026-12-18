"""Run the whole verification in order: release build, Cargo tests, OpenJDK's javac tests on JDK 21
and 25, the ECJ cases and the library builds. Prints one line per step and exits nonzero if any failed."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE / "ecj"))
from ecj import JDKS  # noqa: E402

JTREG = {21: "jtreg-7.3.1", 25: "jtreg-7.5.1"}
LOST = r"lost against .*: (\d+)"


def replay_options(args):
    return ["--no-memo"] if args.no_memo else []


def jtreg(jdk):
    def command(args, out):
        archive = ["--archive-jtreg-work"] if args.archive_jtreg_work else []
        return [sys.executable, HERE / "openjdk_jtreg.py", args.assets / f"openjdk-{jdk}", out / f"jtreg{jdk}",
                "--jtreg", args.assets / JTREG[jdk] / "jtreg/lib/jtreg.jar", "--jobs", str(args.jobs),
                *replay_options(args), *archive]
    return command


# name → (JDK for JAVA_HOME, command, patterns whose last match goes into the summary)
STEPS = {
    "build": (None, lambda args, out: ["cargo", "build", "--release"], []),
    "cargo": (21, lambda args, out: [sys.executable, HERE / "cargo_test.py", *replay_options(args)], []),
    "jtreg21": (21, jtreg(21), [r"Test results: .*", LOST]),
    "jtreg25": (25, jtreg(25), [r"Test results: .*", LOST]),
    "ecj": (None, lambda args, out: [sys.executable, HERE / "ecj/ecj.py", "run", "--output", out / "ecj",
                                        *(["--work", out / "ecj-work"] if args.no_memo else [])],
            [r'"cases": \d+', r'"ok": \d+', LOST]),
    "libraries": (25, lambda args, out: [sys.executable, HERE / "libraries/verify.py",
                                              *(["--full"] if args.no_memo else [])], []),
}


def cargo_totals(log):
    passed = failed = 0
    for m in re.finditer(r"^test result: \w+\. (\d+) passed; (\d+) failed", log, re.M):
        passed, failed = passed + int(m.group(1)), failed + int(m.group(2))
    return f"{passed} passed, {failed} failed"


def library_totals(log):
    modules = re.findall(r"JVM verify (\w+)", log)
    tests = [tuple(map(int, m)) for m in re.findall(r"tests run (\d+), failures (\d+), errors (\d+)", log)]
    return (f"{modules.count('ok')}/{len(modules)} modules JVM verified, {sum(t[0] for t in tests)} tests, "
            f"{sum(t[1] + t[2] for t in tests)} failed")


def detail(name, log):
    if name == "cargo":
        return cargo_totals(log)
    if name == "libraries":
        return library_totals(log)
    found = [m[-1].group(0) for p in STEPS[name][2] if (m := list(re.finditer(p, log)))]
    return re.sub(r"lost against .*: ", "lost: ", "; ".join(found)).replace('"', "")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--only", nargs="+", choices=list(STEPS), metavar="STEP",
                        help=f"run only these steps ({', '.join(STEPS)})")
    parser.add_argument("--skip", nargs="+", choices=list(STEPS), metavar="STEP", default=[])
    parser.add_argument("--assets", type=Path, default=ROOT / "target",
                        help="directory with openjdk-21, openjdk-25, jtreg-7.3.1 and jtreg-7.5.1")
    parser.add_argument("--output", type=Path, default=ROOT / "work/verify-all" / time.strftime("%Y%m%d-%H%M%S"),
                        help="fresh directory for logs and results")
    parser.add_argument("--no-memo", action="store_true",
                        help="rerun Cargo's JDK tools, jtreg JVMs, ECJ comparisons and library tests")
    parser.add_argument("--archive-jtreg-work", action="store_true",
                        help="compress each new jtreg work directory after reporting results")
    parser.add_argument("--jobs", type=int, default=8, help="concurrent jtreg tests")
    args = parser.parse_args()
    args.assets = args.assets.resolve()
    out = args.output.resolve()
    out.mkdir(parents=True)
    selected = [s for s in STEPS if s in (args.only or STEPS) and s not in args.skip]
    summary = []
    for name in STEPS:
        if name not in selected:
            summary.append((name, "skipped", "", ""))
            continue
        jdk, command, _ = STEPS[name]
        env = {**os.environ, **({"JAVA_HOME": str(JDKS[jdk])} if jdk else {})}
        log = out / f"{name}.log"
        print(f"→ {name} ({log})", flush=True)
        started = time.monotonic()
        with log.open("w") as f:
            code = subprocess.run(list(map(str, command(args, out))), cwd=ROOT, env=env,
                                  stdout=f, stderr=subprocess.STDOUT).returncode
        text = log.read_text(errors="replace")
        status = "ok" if code == 0 else f"FAILED ({code})"
        summary.append((name, status, f"{time.monotonic() - started:.0f} s", detail(name, text)))
        if code:
            print("\n".join("    " + line for line in text.splitlines()[-15:]), flush=True)
    print()
    for name, status, seconds, info in summary:
        print(f"{name:10} {status:12} {seconds:>6}  {info}")
    failed = [name for name, status, _, _ in summary if status.startswith("FAILED")]
    print(f"\n{'FAILED: ' + ', '.join(failed) if failed else 'all steps ok'}; logs in {out}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
