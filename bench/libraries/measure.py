"""Time javac (cold and warm) and ravac on the compilations recorded by capture.py."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import time

from common import HERE, RESULTS, ROOT, WORK, java_home, load_record, manifest, record_path

RSS_UNIT = 1 if sys.platform == "darwin" else 1024


def run(cmd, cwd, env):
    start = time.perf_counter_ns()
    proc = subprocess.Popen(cmd, cwd=cwd, env=env, stdout=subprocess.DEVNULL,
                            stderr=subprocess.PIPE)
    stderr = proc.stderr.read()
    _, status, usage = os.wait4(proc.pid, 0)
    wall = (time.perf_counter_ns() - start) / 1e6
    if os.waitstatus_to_exitcode(status):
        raise RuntimeError(f"{cmd[0]} failed\n{stderr.decode(errors='replace')[-3000:]}")
    return {"wall_ms": wall, "cpu_ms": (usage.ru_utime + usage.ru_stime) * 1000,
            "rss_mib": usage.ru_maxrss * RSS_UNIT / 2**20}


def summary(samples):
    out = {"samples": samples}
    for key in samples[0]:
        out[key] = statistics.median(s[key] for s in samples)
    return out


def measure(record, ravac, runs, warmups, warm_runs, warm_warmups):
    cwd, argfile = record["cwd"], record["argfile"]
    out = WORK / "out"
    javac = str(java_home() / "bin/javac")
    variants = {
        "javac": ([javac], {}),
        "ravac": ([str(ravac)], {}),
        "ravac_serial": ([str(ravac)], {"RAVAC_JOBS": "1"}),
    }
    samples = {name: [] for name in variants}
    names = list(variants)
    for i in range(warmups + runs):
        for name in names[i % len(names):] + names[:i % len(names)]:
            cmd, extra = variants[name]
            shutil.rmtree(out, ignore_errors=True)
            result = run([*cmd, "-d", str(out), f"@{argfile}"], cwd, dict(os.environ, **extra))
            if i >= warmups:
                samples[name].append(result)
    shutil.rmtree(out, ignore_errors=True)
    warm = subprocess.run([str(java_home() / "bin/java"), str(HERE / "WarmJavac.java"), argfile,
                           str(out), str(warm_warmups), str(warm_runs)],
                          cwd=cwd, capture_output=True, text=True, check=True)
    shutil.rmtree(out, ignore_errors=True)
    results = {name: summary(s) for name, s in samples.items()}
    warm_samples = json.loads(warm.stdout)
    results["javac_warm"] = {"samples": warm_samples, "wall_ms": statistics.median(warm_samples)}
    return results


def table(rows):
    lines = ["| Library | Sources | javac (cold) | javac (warm JVM) | ravac | ravac (1 job) |",
             "|---|---:|---:|---:|---:|---:|"]
    for r in rows:
        res = r["results"]
        ms = {k: res[k]["wall_ms"] for k in res}
        lines.append(f"| {r['project']} {r['ref']} | {r['sources']:,} | {ms['javac']:,.0f} ms "
                     f"| {ms['javac_warm']:,.0f} ms | {ms['ravac']:,.0f} ms "
                     f"| {ms['ravac_serial']:,.0f} ms |")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("projects", nargs="*")
    parser.add_argument("--ravac", type=Path, default=ROOT / "target/release/ravac")
    parser.add_argument("--runs", type=int, default=10)
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--warm-runs", type=int, default=10)
    parser.add_argument("--warm-warmups", type=int, default=10)
    args = parser.parse_args()
    _, projects = manifest()
    ravac_version = subprocess.check_output([args.ravac, "-version"], text=True).strip()
    rows = []
    for name in args.projects or projects:
        for module in projects[name]["modules"]:
            record = load_record(name, module)
            load_before = os.getloadavg()[0]
            results = measure(record, args.ravac.resolve(), args.runs, args.warmups,
                              args.warm_runs, args.warm_warmups)
            row = {**{k: record[k] for k in ("project", "module", "ref", "commit", "sources",
                                             "javac")},
                   "ravac": ravac_version, "results": results,
                   "load": [load_before, os.getloadavg()[0]],
                   "machine": f"{platform.platform()} {platform.machine()} {os.cpu_count()} CPUs",
                   "date": datetime.now(timezone.utc).isoformat(timespec="seconds"),
                   "runs": args.runs, "warmups": args.warmups,
                   "warm_runs": args.warm_runs, "warm_warmups": args.warm_warmups}
            RESULTS.mkdir(exist_ok=True)
            suffix = "" if module == "." else "-" + record_path(name, module).parent.name
            (RESULTS / f"{name}{suffix}.json").write_text(json.dumps(row, indent=1) + "\n")
            rows.append(row)
            print(table([row]).splitlines()[-1], flush=True)
    print(table(rows))


if __name__ == "__main__":
    main()
