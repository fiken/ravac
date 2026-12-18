"""Compile Eclipse JDT's compiler regression tests with javac and ravac and compare the results."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from functools import cache
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import shutil
import subprocess
import sys
import threading

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
ECJ_REPO = "https://github.com/eclipse-jdt/eclipse.jdt.core.git"
ECJ_REVISION = "e8855d8c162f95628a1ac2d46fd124364cfbbd04"
REGRESSION = "org.eclipse.jdt.core.tests.compiler/src/org/eclipse/jdt/core/tests/compiler/regression"
JDKS = {
    21: Path(os.environ.get("ECJ_JDK21", "/Library/Java/JavaVirtualMachines/jdk-21.jdk/Contents/Home")),
    25: Path(os.environ.get("ECJ_JDK25", "/Library/Java/JavaVirtualMachines/openjdk-25.jdk/Contents/Home")),
}
# Both the javac server's numeric replies and program output use stdout.
# Avoid hsperfdata lock warnings there without filtering either stream.
JAVA_OPTS = ["-Duser.language=en", "-Duser.country=US", "-Dfile.encoding=UTF-8", "-XX:-UsePerfData"]
# Cases left out of runs. Both javac and ravac overflow the stack on undecidable subtyping (disabled in ECJ too).
# MethodVerifyTest.test140: javac's Check.firstIncompatibility iterates a HashMap keyed on
# identity hash codes, so the reported interface pair varies between runs.
# InterfaceMethodsTest._testBridge04: the order of the name clash pair follows identity hash codes
# too (javac 21 --release 21 flips with -XX:hashCode=2).
# NullReferenceTest.testBug313870c: prints depending on the parity of System.currentTimeMillis().
DISABLED = {"GenericTypeTest._test1397", "MethodVerifyTest.test140", "InterfaceMethodsTest._testBridge04",
            "NullReferenceTest.testBug313870c"}


def fetch(args):
    dest = args.checkout
    if not dest.exists():
        subprocess.run(["git", "clone", "--filter=blob:none", "--no-checkout", ECJ_REPO, dest], check=True)
        subprocess.run(["git", "-C", dest, "sparse-checkout", "set", REGRESSION], check=True)
    subprocess.run(["git", "-C", dest, "fetch", "--depth=1", "origin", ECJ_REVISION], check=True)
    subprocess.run(["git", "-C", dest, "checkout", "-q", ECJ_REVISION], check=True)
    subprocess.run([JDKS[25] / "bin/java", "--add-exports", "jdk.compiler/com.sun.tools.javac.tree=ALL-UNNAMED",
                    HERE / "Extract.java", dest / REGRESSION, args.cases], check=True)


def minimum_level(suite):
    if "FIRST_SUPPORTED" in suite or "getFirstSupported" in suite:
        return 8
    m = re.search(r"F_(\d+)(?:_(\d+))?", suite)
    if not m:
        return 8
    return int(m.group(2)) if m.group(1) == "1" else int(m.group(1))


# javac 21 loops when a null record component selects the last nested
# case and a later component fails. Compare the corrected translation
# on JDK 25 while still targeting class files for Java 21.
NULL_RECORD_CASES = {"RecordPatternTest.testRecPatExhaust010", "RecordPatternTest.testRecPatExhaust015"}

RAW = []


def plan(case):
    """Release, JDK, flags and main class for a case."""
    level = minimum_level(case["suite"])
    preview = level > 25 or (level > 21 and any("EnablePreviews" in o or "enable-preview" in o for o in case["options"]))
    jdk = 21 if level <= 21 else 25
    flags = ["--release", str(jdk)] + (["--enable-preview"] if preview else []) + RAW
    if case.get("id") in NULL_RECORD_CASES:
        jdk = 25
    names = case["files"][0::2]
    first = names[0]
    main = first[:-5].replace("/", ".") if first.endswith(".java") else None
    vm = ["-ea"] if any('"-ea"' in h or '"-enableassertions"' in h for h in case["hints"]) else []
    if preview:
        vm.append("--enable-preview")
    return jdk, flags, main, vm


def expects_run(case):
    return "Conform" in (case["kind"] or "") and case.get("expected") is not None


@cache
def jdk_identity(home):
    """The compiler, disassembler and test VM can change within a JDK release."""
    identity = [str(home.resolve())]
    for file in (home / "release", home / "lib/modules", home / "lib/ct.sym"):
        if file.is_file():
            with file.open("rb") as stream:
                digest = hashlib.sha256()
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(chunk)
                identity.append((file.name, digest.hexdigest()))
    return identity


def compilation_flags(flags, out):
    # Never let a stray class in the caller's directory or CLASSPATH
    # satisfy a dependency of a standalone case.
    return [*flags, "-classpath", out, "-d", out]


def key(case):
    jdk, flags, _, vm = plan(case)
    flags = compilation_flags(flags, "<output>")
    blob = json.dumps([jdk, jdk_identity(JDKS[jdk]), JAVA_OPTS, flags, vm, case["files"],
                       expects_run(case), "-constants"], ensure_ascii=True)
    return hashlib.sha1(blob.encode()).hexdigest()[:16]


def ecj_accepts(case):
    kind = case["kind"] or ""
    if kind.startswith(("runConformTest", "runWarningTest", "runLeakTest", "runConformModuleTest")):
        return True
    if kind.startswith(("runNegative",)):
        expected = case.get("expected")
        if expected is None:
            return None
        return "ERROR in" not in expected
    return None


class Javac:
    """A pool of in-process javac servers per JDK."""

    def __init__(self, jobs, output):
        self.output = output
        self.pools = {}
        self.jobs = jobs
        self.lock = threading.Lock()

    def start(self, jdk):
        server = subprocess.Popen(
            [(JDKS[jdk] / "bin/java").absolute(), *JAVA_OPTS, "-XX:+UseSerialGC", "-Xss16m", "-Xmx2g",
             "--add-exports", "jdk.compiler/com.sun.tools.javac=ALL-UNNAMED", HERE / "JavacServer.java"],
            # javac writes crash arguments in the server working directory.
            cwd=self.output, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8")
        return server

    def compile(self, jdk, errfile, arguments, timeout=120, tool=None):
        with self.lock:
            pool = self.pools.setdefault(jdk, queue.Queue())
            count = getattr(self, f"count{jdk}", 0)
            if pool.empty() and count < self.jobs:
                setattr(self, f"count{jdk}", count + 1)
                pool.put(self.start(jdk))
        server = pool.get()
        result = {}

        def ask():
            server.stdin.write("\t".join(map(str, [*([tool] if tool else []), errfile, *arguments])) + "\n")
            server.stdin.flush()
            result["rc"] = int(server.stdout.readline().strip() or 98)

        thread = threading.Thread(target=ask, daemon=True)
        thread.start()
        thread.join(timeout)
        if thread.is_alive() or "rc" not in result:
            server.kill()
            pool.put(self.start(jdk))
            return "timeout"
        pool.put(server)
        return result["rc"]

    def close(self):
        for pool in self.pools.values():
            while not pool.empty():
                server = pool.get()
                server.stdin.close()
                server.wait()


def classes(out):
    if not out.is_dir():
        return {}
    return {str(p.relative_to(out)): hashlib.sha1(p.read_bytes()).hexdigest()
            for p in sorted(out.rglob("*.class"))}


POOL_INDEX = re.compile(r"#\d+(?:,\s*\d+)?\s*")


def disassemble(javac, jdk, out, target):
    files = sorted(out.rglob("*.class"))
    if not files:
        return ""
    if javac.compile(jdk, target, ["-c", "-p", "-constants", *files], tool="javap") != 0:
        return None
    return normalize(target.read_text(), out)


def run_java(jdk, out, main, vm, timeout=20):
    try:
        r = subprocess.run([JDKS[jdk] / "bin/java", *JAVA_OPTS, "-Xshare:auto",
                            *vm, "-cp", out, main],
                           capture_output=True, timeout=timeout, cwd=out, stdin=subprocess.DEVNULL)
        return {"rc": r.returncode, "out": r.stdout.decode(errors="replace")[:20000],
                "err": r.stderr.decode(errors="replace")[:20000]}
    except subprocess.TimeoutExpired:
        return {"rc": "timeout", "out": "", "err": ""}


def normalize(text, base):
    return text.replace(str(base) + "/", "")


def javac_side(case, base, javac):
    """Compiles with javac once per case content; cached in base/javac.json."""
    record = base / "javac.json"
    if record.is_file():
        return json.loads(record.read_text())
    jdk, flags, main, vm = plan(case)
    src = base / "src"
    if src.exists():
        shutil.rmtree(src)
    sources = []
    for name, text in zip(case["files"][0::2], case["files"][1::2]):
        path = src / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        if name.endswith(".java"):
            sources.append(path)
    out = base / "javac-out"
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    rc = javac.compile(jdk, base / "javac.err", [*compilation_flags(flags, out), *sources]) if sources else "nosources"
    err = (base / "javac.err").read_text() if (base / "javac.err").is_file() else ""
    result = {"rc": rc, "err": normalize(err, src), "classes": classes(out)}
    accepted = ecj_accepts(case)
    if rc == 0 and main and accepted and expects_run(case):
        result["run"] = run_java(jdk, out, main, vm)
    record.write_text(json.dumps(result))
    return result


def ravac_side(case, base, ravac, timeout=60):
    jdk, flags, main, vm = plan(case)
    src = base / "src"
    sources = [src / n for n in case["files"][0::2] if n.endswith(".java")]
    out = base / "ravac-out"
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    try:
        r = subprocess.run([ravac, *compilation_flags(flags, out), *sources], capture_output=True, timeout=timeout,
                           env={**os.environ, "JAVA_HOME": str(JDKS[jdk])})
        rc = r.returncode
        err = r.stderr.decode(errors="replace")
    except subprocess.TimeoutExpired:
        rc, err = "timeout", ""
    return {"rc": rc, "err": normalize(err, src), "classes": classes(out)}


def javac_matches_ecj(case, j):
    accepted = ecj_accepts(case)
    if accepted is None or j["rc"] not in (0, 1):
        return None
    if (j["rc"] == 0) != accepted:
        return False
    if "run" in j:
        expected = case["expected"].strip()
        actual = (j["run"]["out"] + j["run"]["err"]).strip()
        if expected != actual and expected != j["run"]["out"].strip():
            return False
    return True


INTERNAL = re.compile(r"panicked at|internal error|RUST_BACKTRACE|ravac: (?!usage)|thread '.*' has overflowed")


def judge(case, base, j, r, javac):
    jdk, flags, main, vm = plan(case)
    if r["rc"] == "timeout":
        return "timeout"
    if r["rc"] not in (0, 1) or INTERNAL.search(r["err"]):
        return "crash"
    if j["rc"] not in (0, 1):
        return "javac-" + str(j["rc"])
    if j["rc"] == 0 and r["rc"] != 0:
        return "false-reject"
    if j["rc"] != 0 and r["rc"] == 0:
        return "false-accept"
    if j["err"] != r["err"]:
        return "diagnostics" if j["rc"] else "warnings"
    if j["rc"] != 0:
        return "ok"
    if set(j["classes"]) != set(r["classes"]):
        return "class-set"
    cached = base / "javac.javap"
    jc = cached.read_text() if cached.is_file() else None
    if jc is None:
        jc = disassemble(javac, jdk, base / "javac-out", base / "javap.tmp")
        if jc is None:
            return "javac-javap"
        cached.write_text(jc)
    rc = disassemble(javac, jdk, base / "ravac-out", base / "ravac.javap")
    if rc is None:
        return "ravac-javap"
    (base / "ravac.javap").write_text(rc)
    same = POOL_INDEX.sub("# ", jc) == POOL_INDEX.sub("# ", rc)
    if main and (expects_run(case) or not same) and (main.replace(".", "/") + ".class") in j["classes"]:
        cached = base / "javac-run.json"
        if "run" in j:
            jr = j["run"]
        elif cached.is_file():
            jr = json.loads(cached.read_text())
        else:
            jr = run_java(jdk, base / "javac-out", main, vm)
            cached.write_text(json.dumps(jr))
        rr = run_java(jdk, base / "ravac-out", main, vm)
        if "timeout" in (jr["rc"], rr["rc"]):
            return "timeout"
        if jr != rr:
            (base / "run.json").write_text(json.dumps({"javac": jr, "ravac": rr}, indent=1))
            return "run"
    return "ok" if same else "code"


def lost_tests(before, results, selected):
    """Missing entries count as regressions, except outside the requested filter."""
    lost = []
    for name in before:
        if selected(name):
            status = results[name]["status"] if name in results else "not run"
            if status != "ok":
                lost.append((name, status))
    return sorted(lost)


def run(args):
    if not args.plain:
        RAW.append("-XDrawDiagnostics")
    cases = [json.loads(line) for line in args.cases.read_text().splitlines()]
    cases = [c for c in cases if "error" not in c and c["files"] and c["id"] not in DISABLED]
    selected = re.compile(args.filter or "").search
    cases = [c for c in cases if selected(c["id"])]
    work = args.work.resolve()
    work.mkdir(parents=True, exist_ok=True)
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    javac = Javac(args.javac_jobs, out)
    ravac = args.ravac.resolve()
    groups = {}
    for c in cases:
        groups.setdefault(key(c), []).append(c)
    results = {}
    lock = threading.Lock()
    done = [0]

    def one(item):
        k, group = item
        case = group[0]
        base = work / k
        base.mkdir(exist_ok=True)
        j = javac_side(case, base, javac)
        r = ravac_side(case, base, ravac)
        status = judge(case, base, j, r, javac)
        (base / "ravac.json").write_text(json.dumps(r))
        agree = javac_matches_ecj(case, j)
        entry = {"key": k, "status": status, "javac_rc": j["rc"], "ravac_rc": r["rc"], "ecj_agrees": agree}
        with lock:
            for c in group:
                results[c["id"]] = entry
            done[0] += 1
            if done[0] % 500 == 0:
                print(f"{done[0]}/{len(groups)}", file=sys.stderr, flush=True)

    try:
        with ThreadPoolExecutor(args.jobs) as pool:
            list(pool.map(one, groups.items()))
    finally:
        javac.close()
    statuses = Counter(e["status"] for e in results.values())
    agreeing = Counter(e["status"] for e in results.values() if e["ecj_agrees"])
    summary = {
        "ecj_revision": ECJ_REVISION,
        "ravac_sha256": hashlib.sha256(ravac.read_bytes()).hexdigest(),
        "mode": "plain" if args.plain else "raw",
        "cases": len(results), "unique": len(groups),
        "statuses": dict(statuses.most_common()),
        "javac_agrees_with_ecj": Counter(str(e["ecj_agrees"]) for e in results.values()),
        "statuses_where_javac_agrees": dict(agreeing.most_common()),
    }
    (out / "results.json").write_text(json.dumps(results, indent=0, sort_keys=True) + "\n")
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    (out / "passed.txt").write_text("".join(i + "\n" for i in sorted(results) if results[i]["status"] == "ok"))
    print(json.dumps(summary, indent=2))
    if args.baseline and args.baseline.is_file():
        before = set(args.baseline.read_text().split())
        lost = lost_tests(before, results, selected)
        print(f"lost against {args.baseline}: {len(lost)}")
        for name, status in lost:
            print("  LOST", name, status)
        return 1 if lost else 0
    return 0


def show(args):
    if not args.plain:
        RAW.append("-XDrawDiagnostics")
    cases = {json.loads(l)["id"]: json.loads(l) for l in args.cases.read_text().splitlines()}
    results = json.loads((args.output / "results.json").read_text())
    for pattern in args.ids:
        for i in sorted(results):
            if not re.fullmatch(pattern, i):
                continue
            e = results[i]
            base = args.work / e["key"]
            j = json.loads((base / "javac.json").read_text())
            r = json.loads((base / "ravac.json").read_text())
            print(f"=== {i} {e['status']} javac={j['rc']} ravac={r['rc']} ecj_agrees={e['ecj_agrees']} {plan(cases[i])[1]}")
            print(f"--- {base / 'src'}")
            if not args.brief:
                for name, text in zip(cases[i]["files"][0::2], cases[i]["files"][1::2]):
                    print(f"// {name}\n{text}")
            print("--- javac\n" + j["err"] + "--- ravac\n" + r["err"])
            if (base / "run.json").is_file():
                print((base / "run.json").read_text())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("fetch", help="clone ECJ at the pinned revision and extract the cases")
    p.add_argument("--checkout", type=Path, default=ROOT / "work/ecj-src")
    p.add_argument("--cases", type=Path, default=ROOT / "work/ecj-cases.jsonl")
    p.set_defaults(func=fetch)
    p = sub.add_parser("run", help="compile every case with javac and ravac")
    p.add_argument("--cases", type=Path, default=ROOT / "work/ecj-cases.jsonl")
    p.add_argument("--work", type=Path, default=ROOT / "work/ecj-cache")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--ravac", type=Path, default=ROOT / "target/release/ravac")
    p.add_argument("--baseline", type=Path, default=HERE / "passed.txt", help="passed list that must not shrink")
    p.add_argument("--filter", help="regex on case ids")
    p.add_argument("--plain", action="store_true", help="compare javac's plain diagnostics instead of -XDrawDiagnostics")
    p.add_argument("--jobs", type=int, default=12)
    p.add_argument("--javac-jobs", type=int, default=8)
    p.set_defaults(func=run)
    p = sub.add_parser("show", help="print sources and diagnostics of cases")
    p.add_argument("ids", nargs="+", help="regexes on case ids")
    p.add_argument("--cases", type=Path, default=ROOT / "work/ecj-cases.jsonl")
    p.add_argument("--work", type=Path, default=ROOT / "work/ecj-cache")
    p.add_argument("--output", type=Path, required=True)
    p.add_argument("--brief", action="store_true")
    p.add_argument("--plain", action="store_true")
    p.set_defaults(func=show)
    args = parser.parse_args()
    sys.exit(args.func(args) or 0)
