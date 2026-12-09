#!/usr/bin/env python3
"""Classify `code` failures by the first javap difference: method order or the differing instruction."""
import argparse, collections, json, re
from pathlib import Path

POOL = re.compile(r"#\d+(?:,\s*\d+)?\s*")


def blocks(text):
    classes, current, method = [], None, None
    for line in text.splitlines():
        line = POOL.sub("# ", line.rstrip())
        if line.startswith(("Compiled from", "Classfile")):
            continue
        if not line.startswith(" ") and line.strip():
            if line.strip() == "}":
                continue
            current = [line, []]
            classes.append(current)
            method = None
        elif line.startswith("  ") and not line.startswith("   ") and current:
            method = [line.strip(), []]
            current[1].append(method)
        elif method and line.strip():
            method[1].append(line.strip())
    return classes


def classify(javac, ravac):
    a, b = blocks(javac), blocks(ravac)
    if [c[0] for c in a] != [c[0] for c in b]:
        return "class-header"
    for (head, ma), (_, mb) in zip(a, b):
        if [m[0] for m in ma] != [m[0] for m in mb]:
            if sorted(m[0] for m in ma) == sorted(m[0] for m in mb):
                return "member-order"
            return "member-set"
        for (name, ia), (_, ib) in zip(ma, mb):
            if ia == ib:
                continue
            for x, y in zip(ia, ib):
                if x != y:
                    op = lambda s: re.sub(r"^\d+:\s*", "", s).split()[0] if s else ""
                    return f"insn {op(x)} vs {op(y)}"
            return "length"
    return "same?"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("results")
    p.add_argument("--cache", default="work/ecj-cache")
    p.add_argument("--examples", type=int, default=3)
    p.add_argument("--top", type=int, default=40)
    p.add_argument("--agree", action="store_true")
    args = p.parse_args()
    results = json.loads(Path(args.results).read_text())
    groups = collections.defaultdict(list)
    for cid, r in results.items():
        if r["status"] != "code" or (args.agree and not r.get("ecj_agrees")):
            continue
        d = Path(args.cache) / r["key"]
        groups[classify((d / "javac.javap").read_text(), (d / "ravac.javap").read_text())].append(cid)
    for key, ids in sorted(groups.items(), key=lambda kv: -len(kv[1]))[: args.top]:
        print(f"{len(ids):5} {key}: {' '.join(ids[: args.examples])}")


if __name__ == "__main__":
    main()
