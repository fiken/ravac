"""Compares per-test compile times of two openjdk_jtreg.py runs, e.g. ravac and javac as external compiler.

Only tests with an @compile directive are listed. Times are the sums over the test's compiler invocations."""
import argparse
from collections import defaultdict
import gzip
import json
from pathlib import Path
import re


def times(run):
    total = defaultdict(lambda: [0.0, 0.0, 0])
    path = run / "calls.jsonl"
    stream = path.open() if path.is_file() else gzip.open(run / "calls.jsonl.gz", "rt")
    with stream:
        for line in stream:
            entry = json.loads(line)
            if entry.get("event") == "finish" and entry.get("test") and "seconds" in entry:
                t = total[entry["test"]]
                t[0] += entry["seconds"]
                t[1] += entry["cpu"]
                t[2] += 1
    return total


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("ravac", type=Path, help="results directory of the ravac run")
    parser.add_argument("javac", type=Path, help="results directory of the javac run")
    parser.add_argument("--top", type=int, default=10)
    parser.add_argument("--by", choices=["seconds", "cpu"], default="seconds")
    args = parser.parse_args()
    ours, theirs = times(args.ravac), times(args.javac)
    root = args.checkout / "test/langtools"
    index = 0 if args.by == "seconds" else 1
    rows = []
    for test in ours.keys() & theirs.keys():
        source = root / re.sub(r"#.*", "", test)
        if not source.is_file() or "@compile" not in source.read_text(errors="replace"):
            continue
        rows.append((ours[test][index] / max(theirs[test][index], 1e-3), test, ours[test], theirs[test]))
    rows.sort(reverse=True)
    print(f"{len(rows)} @compile tests; ratio of {args.by}")
    print(f"{'ratio':>7} {'ravac s':>8} {'cpu':>7} {'javac s':>8} {'cpu':>7} {'calls':>5}  test")
    for ratio, test, (rs, rc, n), (js, jc, _) in rows[:args.top]:
        print(f"{ratio:7.2f} {rs:8.2f} {rc:7.2f} {js:8.2f} {jc:7.2f} {n:5}  {test}")
    print(f"total ravac {sum(r[2][index] for r in rows):.1f} s, javac {sum(r[3][index] for r in rows):.1f} s")


if __name__ == "__main__":
    main()
