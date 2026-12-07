"""Benchmark Java compilation at a pinned revision of Digdir's commons-asic."""

import argparse
from collections import defaultdict
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time


REVISION = "811da8c5acea362ee457131fd8866332ba0e2d64"
PACKAGE = Path("no/difi/asic")
CALLERS = ["CadesAsicWriter", "XadesAsicWriter", "AsicReaderFactory", "AsicVerifierFactory"]


def run(args, cwd):
    start = time.perf_counter_ns()
    result = subprocess.run(args, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    elapsed_ms = (time.perf_counter_ns() - start) / 1_000_000
    if result.returncode:
        raise RuntimeError(f"{args[0]} failed ({result.returncode})\n{result.stdout[-8000:]}")
    return elapsed_ms, result.stdout


def edit(path, before, after):
    original = path.read_text()
    if original.count(before) != 1:
        raise ValueError(f"Unexpected source code in {path.name}")
    path.write_text(original.replace(before, after))
    return original


def maven_round(repo, command, source_count, daemon_ids):
    shutil.rmtree(repo / "target")
    times = {}

    def build(scenario):
        elapsed, log = run([*command, "-B", "-ntp", "-o", "compile"], repo)
        match = re.search(r"Compiling (\d+) source files?", log)
        compiled = int(match[1]) if match else 0
        if scenario == "noop":
            valid = compiled == 0 and "Nothing to compile" in log
        elif scenario == "clean":
            valid = compiled == source_count
        else:
            valid = 0 < compiled <= source_count
        if not valid:
            raise RuntimeError(f"Unexpected compilation for {scenario}\n{log[-3500:]}")
        if command[0] == "mvnd":
            daemon = re.search(r"Processing build on daemon (\w+)", log)
            if not daemon:
                raise RuntimeError("Missing daemon ID in build log")
            daemon_ids.add(daemon[1])
            if len(daemon_ids) > 1:
                raise RuntimeError("Maven switched daemons during the benchmark")
        times[scenario] = elapsed, compiled

    build("clean")
    build("noop")
    source = repo / "src/main/java" / PACKAGE
    classes = repo / "target/classes" / PACKAGE
    mime_class = classes / "MimeType.class"
    before = mime_class.read_bytes()
    mime = source / "MimeType.java"
    original_mime = edit(mime, "return mimeType;", "return java.util.Objects.toString(mimeType, null);")
    build("body")
    if mime_class.read_bytes() == before:
        raise RuntimeError("Changed method body produced stale bytecode")

    callers = [classes / f"{name}.class" for name in CALLERS]
    previous = [path.read_bytes() for path in callers]
    signature = source / "SignatureMethod.java"
    original_signature = edit(signature, "getMessageDigestAlgorithm()", "getMessageDigestAlgorithm(Object... unused)")
    build("signature")
    for path, old in zip(callers, previous):
        if path.read_bytes() == old:
            raise RuntimeError(f"Stale bytecode in {path.name} after signature change")
    signature.write_text(original_signature)
    mime.write_text(original_mime)
    return times


def benchmark(repo, temp, args, javac, mvnd):
    _, setup = run(["mvn", "-B", "-ntp", "test",
                    "org.apache.maven.plugins:maven-dependency-plugin:3.8.1:build-classpath",
                    "-DincludeScope=compile", "-Dmdep.outputFile=classpath.txt"], repo)
    main = sorted((repo / "src/main/java").rglob("*.java"))
    generated = sorted((repo / "target/generated-sources").rglob("*.java"))
    sources = [p.relative_to(repo) for p in main + generated]
    classpath = (repo / "classpath.txt").read_text().strip()
    direct = temp / "javac-classes"
    samples = defaultdict(list)
    compiled_counts = defaultdict(set)
    daemon_ids = set()
    versions = {}
    for name, cmd in [("mvn", ["mvn"]), ("mvnd", mvnd)]:
        _, version = run([*cmd, "-v"], repo)
        versions[name] = [line for line in version.splitlines()
                          if line.startswith(("Apache Maven", "Java version:"))]
    for i in range(args.warmups + args.runs):
        direct.mkdir()
        elapsed, _ = run([javac, "--release", "21", "-encoding", "UTF-8", "-g",
                          "-cp", classpath, "-d", direct, *sources], repo)
        if not (direct / PACKAGE / "SignatureMethod.class").is_file():
            raise RuntimeError("javac did not produce the expected class file")
        shutil.rmtree(direct)
        times = {"javac.clean": (elapsed, len(sources))}
        for name, cmd in [("mvn", ["mvn"]), ("mvnd", mvnd)]:
            for scenario, measurement in maven_round(repo, cmd, len(sources), daemon_ids).items():
                times[f"{name}.{scenario}"] = measurement
        if i >= args.warmups:
            for name, (ms, compiled) in times.items():
                samples[name].append(round(ms, 3))
                compiled_counts[name].add(compiled)
        print(f"Round {i + 1}/{args.warmups + args.runs}", file=sys.stderr, flush=True)

    results = {}
    for name, values in samples.items():
        median = round(statistics.median(values), 3)
        p95 = sorted(values)[math.ceil(0.95 * len(values)) - 1]
        results[name] = dict(median_ms=median, p95_ms=p95, samples_ms=values,
                             compiled_source_counts=sorted(compiled_counts[name]))
        print(f"{name:16} median {median:8.1f} ms   p95 {p95:8.1f} ms")
    return {
        "revision": REVISION, "utc": datetime.now(timezone.utc).isoformat(),
        "platform": platform.platform(), "arch": platform.machine(), "cpu_count": os.cpu_count(),
        "javac": run([javac, "-version"], repo)[1].strip(), "release": 21, "builders": versions,
        "main_sources": len(main), "generated_sources": len(generated),
        "test_sources": len(list((repo / "src/test/java").rglob("*.java"))),
        "test_result": re.findall(r"Tests run: \d+, Failures: \d+, Errors: \d+, Skipped: \d+", setup)[-1],
        "compile_jars": [Path(jar).name for jar in classpath.split(os.pathsep)],
        "runs": args.runs, "warmups": args.warmups, "results": results,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path, help="local Git clone of felleslosninger/efm-asic")
    parser.add_argument("--runs", type=int, default=20)
    parser.add_argument("--warmups", type=int, default=3)
    parser.add_argument("--output", type=Path, help="save measurements as JSON")
    args = parser.parse_args()
    if args.runs < 1 or args.warmups < 1:
        parser.error("--runs and --warmups must be positive")
    if not os.environ.get("JAVA_HOME"):
        parser.error("set JAVA_HOME to the desired JDK (21 or newer)")
    javac = Path(os.environ["JAVA_HOME"]) / "bin/javac"
    for tool in [javac, "git", "mvn", "mvnd"]:
        if not shutil.which(tool):
            parser.error(f"cannot find {tool}")
    with tempfile.TemporaryDirectory(prefix="ravac-bench-") as directory:
        temp = Path(directory)
        repo = temp / "commons-asic"
        run(["git", "clone", "--local", "--no-checkout", args.repo.resolve(), repo], temp)
        run(["git", "checkout", "--detach", REVISION], repo)
        mvnd = ["mvnd", f"-Dmvnd.daemonStorage={temp / 'daemon'}"]
        try:
            report = benchmark(repo, temp, args, javac, mvnd)
        finally:
            if (temp / "daemon/registry.bin").exists():
                run([*mvnd, "--stop"], repo)
    if args.output:
        args.output.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
