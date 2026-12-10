"""Check that two ravac binaries behave the same: exit code, stdout, stderr and every written file.

For behavior-preserving refactors. Both binaries compile the ECJ cases extracted by
bench/ecj/ecj.py and the library modules recorded by bench/libraries/capture.py, with identical
command lines. No javac is involved. Passing the same binary twice checks determinism."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path[:0] = [str(HERE / "ecj"), str(HERE / "libraries")]
import common  # noqa: E402
import ecj  # noqa: E402

# Libraries exercise the forked build (32 files or more), the serial one and eager bodies.
LIBRARY_VARIANTS = {"default": {}, "jobs1": {"RAVAC_JOBS": "1"}, "nodefer": {"RAVAC_DEFER": "0"}}


def snapshot(out):
    return {str(p.relative_to(out)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(out.rglob("*")) if p.is_file()}


def environment(extra):
    env = {k: v for k, v in os.environ.items() if not k.startswith("RAVAC_")}
    return {**env, **extra}


def execute(binary, case, label):
    """Runs one binary on a case with `out` as output directory, then moves it to `label`."""
    base = case["base"]
    out = base / "out"
    for path in (out, base / label):
        shutil.rmtree(path, ignore_errors=True)
    out.mkdir(parents=True)
    try:
        r = subprocess.run([binary, *case["args"]], cwd=case["cwd"], capture_output=True,
                           timeout=case["timeout"], env=environment(case["env"]),
                           stdin=subprocess.DEVNULL)
        result = {"rc": r.returncode, "stdout": r.stdout, "stderr": r.stderr}
    except subprocess.TimeoutExpired:
        result = {"rc": "timeout", "stdout": b"", "stderr": b""}
    result["files"] = snapshot(out)
    out.rename(base / label)
    return result


def first_difference(a, b):
    a, b = a.decode(errors="replace").splitlines(), b.decode(errors="replace").splitlines()
    for i, (x, y) in enumerate(zip(a, b), 1):
        if x != y:
            return f"line {i}: {x[:160]!r} → {y[:160]!r}"
    return f"line {min(len(a), len(b)) + 1}: {len(a)} → {len(b)} lines"


def differences(old, new):
    found = []
    if old["rc"] != new["rc"]:
        found.append(f"exit code: {old['rc']} → {new['rc']}")
    for stream in ("stdout", "stderr"):
        if old[stream] != new[stream]:
            found.append(f"{stream}: {first_difference(old[stream], new[stream])}")
    o, n = old["files"], new["files"]
    changed = sorted(k for k in o.keys() & n.keys() if o[k] != n[k])
    for text, names in (("differ", changed), ("only old", sorted(o.keys() - n.keys())),
                        ("only new", sorted(n.keys() - o.keys()))):
        if names:
            more = f", … ({len(names)} in all)" if len(names) > 5 else ""
            found.append(f"files {text}: {', '.join(names[:5])}{more}")
    return found


def command(binary, case):
    env = " ".join(f"{k}={shlex.quote(v)}" for k, v in case["env"].items())
    return f"cd {shlex.quote(str(case['cwd']))} && {env} {shlex.join([str(binary), *case['args']])}"


def compare(case, old, new):
    base = case["base"]
    o, n = execute(old, case, "old"), execute(new, case, "new")
    found = differences(o, n)
    if found:
        for label, r in (("old", o), ("new", n)):
            (base / f"{label}.stderr").write_bytes(r["stderr"])
        # A case where the old binary differs from itself says nothing about the change.
        unstable = old != new and bool(differences(o, execute(old, case, "old-again")))
        return {"case": case["id"], "differences": found, "unstable": unstable, "kept": str(base),
                "rerun": command(new, case), "rc": o["rc"]}
    shutil.rmtree(base)
    return {"case": case["id"], "differences": [], "rc": o["rc"]}


def ecj_cases(args, work, raw):
    if not args.cases.is_file():
        raise SystemExit(f"{args.cases} is missing; run `python3 bench/ecj/ecj.py fetch`")
    cases = [json.loads(line) for line in args.cases.read_text().splitlines()]
    cases = [c for c in cases if "error" not in c and c["files"] and c["id"] not in ecj.DISABLED]
    if args.filter:
        cases = [c for c in cases if re.search(args.filter, c["id"])]
    groups = {}
    for c in cases:
        groups.setdefault(ecj.key(c), []).append(c)
    for k, group in groups.items():
        case = group[0]
        jdk, flags, _, _ = ecj.plan(case)
        names = case["files"][0::2]
        sources = [f"src/{n}" for n in names if n.endswith(".java")]
        if not sources:
            continue
        base = work / k
        shutil.rmtree(base, ignore_errors=True)
        for name, text in zip(names, case["files"][1::2]):
            path = base / "src" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        also = f" (+{len(group) - 1} with the same sources)" if len(group) > 1 else ""
        yield {"id": case["id"] + also, "base": base, "cwd": base, "timeout": args.timeout,
               "env": {"JAVA_HOME": str(ecj.JDKS[jdk])},
               "args": [*flags, *(["-XDrawDiagnostics"] if raw else []), "-d", "out", *sources]}


def library_cases(names, work, java_home):
    for name in names:
        for module in common.manifest()[1][name]["modules"]:
            record = common.load_record(name, module)
            stem = common.record_path(name, module).parent.name
            for variant, env in LIBRARY_VARIANTS.items():
                base = work / name / stem / variant
                yield {"id": f"{name}/{module} {variant}", "base": base, "cwd": record["cwd"],
                       "timeout": 1800, "env": {"JAVA_HOME": java_home, **env},
                       "args": ["-d", str(base / "out"), f"@{record['argfile']}"]}


def run_suite(name, cases, args, jobs, must_compile=False):
    started = time.monotonic()
    cases = list(cases)
    done = [0]

    def one(case):
        result = compare(case, args.old, args.new)
        done[0] += 1
        if done[0] % 2000 == 0:
            print(f"{name}: {done[0]}/{len(cases)}", file=sys.stderr, flush=True)
        return result

    with ThreadPoolExecutor(jobs) as pool:
        results = list(pool.map(one, cases))
    different = [r for r in results if r["differences"] and not r["unstable"]]
    unstable = [r for r in results if r["differences"] and r["unstable"]]
    # A library that compiles with neither binary compares nothing.
    broken = [r for r in results if must_compile and not r["differences"] and r["rc"] != 0]
    codes = ", ".join(f"{code}: {count}" for code, count in Counter(str(r["rc"]) for r in results).most_common())
    print(f"{name}: {len(results)} cases, {len(results) - len(different) - len(unstable)} same, "
          f"{len(different)} different, {len(unstable)} unstable "
          f"(old exit codes {codes or 'none'}; {time.monotonic() - started:.0f} s)", flush=True)
    for r in broken:
        print(f"  BROKEN {r['case']}: both binaries exit with {r['rc']}")
    return {"suite": name, "cases": len(results), "different": different, "unstable": unstable, "broken": broken}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--old", type=Path, required=True, help="ravac built before the change")
    parser.add_argument("--new", type=Path, default=ROOT / "target/release/ravac")
    parser.add_argument("--ecj", action="store_true", help="only the ECJ cases (and --libraries, if given)")
    parser.add_argument("--libraries", nargs="*", metavar="NAME",
                        help="only these libraries; without names, every captured library")
    parser.add_argument("--filter", help="regex on ECJ case ids")
    parser.add_argument("--diagnostics", choices=["raw", "plain", "both"], default="both",
                        help="ECJ runs with -XDrawDiagnostics, without, or both (default)")
    parser.add_argument("--cases", type=Path, default=ROOT / "work/ecj-cases.jsonl")
    parser.add_argument("--work", type=Path, default=ROOT / "work/same-output")
    parser.add_argument("--jobs", type=int, default=12)
    parser.add_argument("--timeout", type=int, default=120, help="seconds per ECJ compilation")
    parser.add_argument("--show", type=int, default=10, help="differences to list")
    args = parser.parse_args()
    args.old, args.new = args.old.resolve(), args.new.resolve()
    for binary in (args.old, args.new):
        if not binary.is_file():
            raise SystemExit(f"{binary} is missing")
    work = args.work.resolve()
    everything = not args.ecj and args.libraries is None
    started = time.monotonic()
    suites = []
    if args.old == args.new:
        print("old and new are the same binary: checking determinism")
    if args.ecj or everything:
        for mode in ("raw", "plain"):
            if args.diagnostics in (mode, "both"):
                suites.append(run_suite(f"ecj {mode}", ecj_cases(args, work / f"ecj-{mode}", mode == "raw"),
                                        args, args.jobs))
    if args.libraries is not None or everything:
        projects = common.manifest()[1]
        names = args.libraries or list(projects)
        captured = [n for n in names if n in projects
                    and all(common.record_path(n, m).is_file() for m in projects[n]["modules"])]
        if missing := [n for n in names if n not in captured]:
            if args.libraries:
                raise SystemExit(f"not captured (bench/libraries/capture.py): {', '.join(missing)}")
            print(f"libraries: skipping {', '.join(missing)} (not captured)")
        java_home = os.environ.get("JAVA_HOME") or str(ecj.JDKS[25])
        suites.append(run_suite("libraries", library_cases(captured, work / "libraries", java_home),
                                args, 1, must_compile=True))
    different = [d for s in suites for d in s["different"]]
    unstable = [d for s in suites for d in s["unstable"]]
    broken = [b for s in suites for b in s["broken"]]
    total = sum(s["cases"] for s in suites)
    for label, found in (("DIFF", different), ("UNSTABLE", unstable)):
        for d in found[:args.show]:
            print(f"{label} {d['case']}")
            for line in d["differences"]:
                print(f"  {line}")
            print(f"  kept: {d['kept']}/{{old,new,old.stderr,new.stderr}}\n  rerun: {d['rerun']}")
        if len(found) > args.show:
            print(f"… {len(found) - args.show} more")
    work.mkdir(parents=True, exist_ok=True)
    report = {"old": str(args.old), "new": str(args.new), "cases": total, "different": different,
              "unstable": unstable, "broken": broken}
    (work / "report.json").write_text(json.dumps(report, indent=1) + "\n")
    print(f"total: {total} cases, {total - len(different) - len(unstable)} same, {len(different)} different, "
          f"{len(unstable)} unstable ({time.monotonic() - started:.0f} s); {work / 'report.json'}")
    if unstable:
        print("unstable: the old binary's output changed on a second run, so these cases compare nothing")
    if total == 0:
        raise SystemExit("no cases")
    return 1 if different or broken else 0


if __name__ == "__main__":
    sys.exit(main())
