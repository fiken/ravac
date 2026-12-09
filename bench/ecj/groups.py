"""Group failing ECJ cases by a rough cause signature."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[2]


def message(line):
    line = re.sub(r"^\S+\.java:\d+:(\d+:)? ", "", line)
    m = re.match(r"(- )?(compiler\.\w+\.[\w.]+)", line)
    if m:
        return m.group(2)
    line = re.sub(r"'[^']*'", "'_'", line)
    line = re.sub(r"\b[A-Z]\w*(\.\w+)*", "N", line)
    line = re.sub(r"\b\d+\b", "0", line)
    return line[:90]


def first_diff(a, b):
    head = re.compile(r"^\S+\.java:\d+(:\d+)?: |^error|^warning|^Note|^- compiler|^\d+ (error|warning)")
    al = [l for l in a.splitlines() if head.match(l)]
    bl = [l for l in b.splitlines() if head.match(l)]
    for x, y in zip(al, bl):
        if x != y:
            mx, my = message(x), message(y)
            if mx == my:
                px, py = x.split(" ")[0], y.split(" ")[0]
                return f"{mx} (position)" if px != py else f"{mx} (arguments)"
            return f"{mx}  <>  {my}"
    if len(al) != len(bl):
        extra = al[len(bl):] or bl[len(al):]
        who = "javac+" if len(al) > len(bl) else "ravac+"
        return f"{who} {message(extra[0])}"
    return "same headlines, details differ"


def signature(status, j, r):
    if status == "crash":
        err = r["err"].strip().splitlines()
        line = next((l for l in err if "ravac:" in l or "panicked" in l), err[0] if err else "")
        line = re.sub(r"^error: ravac: \S+: ", "", line)
        return "crash: " + message(line)
    if status in ("false-reject",):
        e = next((l for l in r["err"].splitlines() if ": error: " in l), r["err"][:80])
        return "false-reject: " + message(e)
    if status in ("false-accept",):
        e = next((l for l in j["err"].splitlines() if ": error: " in l), j["err"][:80])
        return "false-accept: " + message(e)
    if status in ("diagnostics", "warnings"):
        return status + ": " + first_diff(j["err"], r["err"])
    return status


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("output", type=Path)
    p.add_argument("--work", type=Path, default=ROOT / "work/ecj-cache")
    p.add_argument("--status", nargs="*")
    p.add_argument("--agree", action="store_true", help="only cases where javac agrees with ECJ")
    p.add_argument("--top", type=int, default=60)
    p.add_argument("--examples", type=int, default=3)
    a = p.parse_args()
    results = json.loads((a.output / "results.json").read_text())
    groups = defaultdict(list)
    seen = set()
    for i, e in sorted(results.items()):
        if e["status"] == "ok" or e["key"] in seen:
            continue
        if a.status and e["status"] not in a.status:
            continue
        if a.agree and not e["ecj_agrees"]:
            continue
        seen.add(e["key"])
        base = a.work / e["key"]
        j = json.loads((base / "javac.json").read_text())
        r = json.loads((base / "ravac.json").read_text())
        groups[signature(e["status"], j, r)].append(i)
    for sig, ids in sorted(groups.items(), key=lambda kv: -len(kv[1]))[:a.top]:
        print(f"{len(ids):5} {sig}")
        print("        " + " ".join(ids[:a.examples]))
    print(f"{sum(map(len, groups.values()))} unique failing cases in {len(groups)} groups")


if __name__ == "__main__":
    main()
