"""Check ravac's output for recorded compilations: byte comparison with javac, JVM verification,
and the library's own tests run against ravac-compiled production classes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import socket
import subprocess
import sys
import xml.etree.ElementTree as ET

from common import RESULTS, ROOT, WORK, argfile, java_home, load_record, manifest, module_dir, record_path


def javac_key(jdk, record):
    """capture.py writes the quoted options followed by the source paths."""
    text = argfile(record).read_text()
    args = shlex.split(text)
    sources = args[len(record["options"]):]
    if len(sources) != record["sources"] or args[:len(record["options"])] != record["options"]:
        return None  # Hand-edited argument file. Rebuild instead of guessing its inputs.
    contents = [hashlib.sha256(Path(record["cwd"], name).read_bytes()).hexdigest() for name in sources]
    return digest(jdk, record, text, contents)


def compile_with(compiler, record, out, key=None, *, force=False):
    """Compiles into out; with a key, reuses out when an earlier compilation had the same key."""
    stamp = out / ".key"
    if not force and key and stamp.is_file() and stamp.read_text() == key:
        return
    shutil.rmtree(out, ignore_errors=True)
    result = subprocess.run([compiler, "-d", str(out), f"@{record['argfile']}"], cwd=record["cwd"],
                            capture_output=True, text=True)
    if result.returncode:
        raise SystemExit(f"{compiler} failed\n{result.stderr[-3000:]}")
    if key:
        stamp.write_text(key)


def digest(*parts):
    return hashlib.sha256(json.dumps(parts, sort_keys=True).encode()).hexdigest()


def tree_digest(root):
    h = hashlib.sha256()
    for path in sorted(p for p in root.rglob("*") if p.is_file() and p.name != ".key"):
        h.update(str(path.relative_to(root)).encode() + b"\0" + hashlib.sha256(path.read_bytes()).digest())
    return h.hexdigest()


def classes(root):
    return {str(p.relative_to(root)): p.read_bytes() for p in root.rglob("*.class")}


def compare(ravac_out, javac_out):
    r, j = classes(ravac_out), classes(javac_out)
    same = sum(r[k] == j[k] for k in r.keys() & j.keys())
    return {"javac_classes": len(j), "identical": same,
            "different": len(r.keys() & j.keys()) - same,
            "only_javac": sorted(j.keys() - r.keys()), "only_ravac": sorted(r.keys() - j.keys())}


def dependencies(record):
    opts, paths = record["options"], []
    for flag in ("-classpath", "-cp", "--class-path", "--module-path", "-p"):
        if flag in opts:
            paths += [e for e in opts[opts.index(flag) + 1].split(os.pathsep) if e]
    return paths


def jvm_verify(record, out):
    cp = os.pathsep.join([str(out), *dependencies(record)])
    result = subprocess.run([str(java_home() / "bin/java"), "-Xverify:all", "-cp", cp, str(ROOT / "bench/VerifyClasses.java"), str(out)],
                            capture_output=True, text=True)
    return {"ok": result.returncode == 0, "output": (result.stdout + result.stderr).strip()[-2000:]}


def loopback_hosts(name):
    """A hosts file for `jdk.net.hosts.file` that maps this machine's name to the loopback address,
    for test servers that advertise InetAddress.getLocalHost() where connections to it are blocked."""
    path = WORK / name / "loopback-hosts"
    path.write_text(f"127.0.0.1 {socket.gethostname()} localhost\n::1 localhost\n")
    return str(path)


def maven_tests(name, project, defaults):
    args = [a.replace("{loopback_hosts}", loopback_hosts(name)) if "{loopback_hosts}" in a else a
            for a in project.get("maven_test_args", [])]
    cmd = ["mvn", "-B", "-ntp", *defaults["maven_skips"], *args, "-Dmaven.main.skip=true", "test"]
    if project["test_modules"] != ["."]:
        cmd += ["-pl", ",".join(project["test_modules"])]
    # Surefire's reports, since projects may turn off its log summary.
    reports = [WORK / name / "src" / m / "target/surefire-reports" for m in project["test_modules"]]
    for report in reports:
        shutil.rmtree(report, ignore_errors=True)
    return cmd, lambda: report_totals(reports)


def gradle_tests(name, project):
    reports = [module_dir(name, m) / "build/test-results/test" for m in project["test_modules"]]
    for report in reports:
        shutil.rmtree(report, ignore_errors=True)
    # `-x compileJava` would also drop the task's outputs from Kotlin's friendPaths; disable it instead.
    init = WORK / name / "skip-compile.gradle"
    modules = ", ".join(f"'{m}'" for m in project["modules"])
    excludes = ", ".join(f"'{t}'" for t in project.get("gradle_test_excludes", []))
    init.write_text(f"""def ravacModules = [{modules}]
def testExcludes = [{excludes}]
allprojects {{
    tasks.matching {{ it.name == 'compileJava' }}.configureEach {{
        if (project.path in ravacModules) {{ enabled = false }}
    }}
    tasks.withType(Test).configureEach {{
        testExcludes.each {{ pattern -> filter.excludeTestsMatching(pattern) }}
    }}
}}
""")
    cmd = ["./gradlew", "--no-daemon", "--continue", "--init-script", str(init),
           *project.get("gradle_args", []), *(f"{m}:test" for m in project["test_modules"])]
    return cmd, lambda: report_totals(reports)


def report_totals(reports):
    totals = [0, 0, 0, 0]
    for report in reports:
        for path in report.glob("TEST-*.xml"):
            suite = ET.parse(path).getroot()
            values = [int(suite.get(k, 0)) for k in ("tests", "failures", "errors", "skipped")]
            totals = [t + v for t, v in zip(totals, values)]
    return totals


def run_tests(name, project, defaults, records, outs):
    src = WORK / name / "src"
    for record, out in zip(records, outs):
        target = Path(record["classes"])
        for old in target.rglob("*.class"):
            old.unlink()
        shutil.copytree(out, target, dirs_exist_ok=True)
    log = WORK / name / "tests.log"
    # Build plugins from the same reactor resolve only from the local repository when the main
    # compilation is skipped.
    if install := project.get("maven_test_install"):
        with log.open("w") as f:
            cmd = ["mvn", "-B", "-ntp", *defaults["maven_skips"], "-DskipTests", "install",
                   "-pl", ",".join(install)]
            if subprocess.run(cmd, cwd=src, stdout=f, stderr=subprocess.STDOUT).returncode:
                return {"build_ok": False, "log": str(log.relative_to(ROOT)),
                        "run": 0, "failures": 0, "errors": 0, "skipped": 0}
    if project.get("build") == "gradle":
        cmd, totals = gradle_tests(name, project)
    else:
        cmd, totals = maven_tests(name, project, defaults)
    with log.open("w") as f:
        code = subprocess.run(cmd, cwd=src, stdout=f, stderr=subprocess.STDOUT).returncode
    return {"build_ok": code == 0, "log": str(log.relative_to(ROOT)),
            **dict(zip(["run", "failures", "errors", "skipped"], totals()))}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("projects", nargs="*")
    parser.add_argument("--ravac", type=Path, default=ROOT / "target/release/ravac")
    parser.add_argument("--skip-tests", action="store_true")
    parser.add_argument("--full", action="store_true",
                        help="recompile with javac and repeat JVM verification and library tests")
    args = parser.parse_args()
    defaults, projects = manifest()
    javac = str(java_home() / "bin/javac")
    jdk = [str(java_home()), (java_home() / "release").read_text()]
    failed = []
    for name in args.projects or [n for n, p in projects.items() if not p.get("pending")]:
        project = projects[name]
        report, records, outs = {"project": name, "ref": project["ref"], "modules": {}}, [], []
        for module in project["modules"]:
            record = load_record(name, module)
            base = record_path(name, module).parent
            ravac_out, javac_out = base / "ravac-classes", base / "javac-classes"
            compile_with(str(args.ravac.resolve()), record, ravac_out)
            compile_with(javac, record, javac_out, javac_key(jdk, record), force=args.full)
            report["modules"][module] = {"compare": compare(ravac_out, javac_out)}
            records.append(record)
            outs.append(ravac_out)
        # JVM verification and the library's tests only depend on ravac's class files.
        fingerprint = digest(jdk, project, defaults, [tree_digest(out) for out in outs],
                             [Path(r["classes"]).as_posix() for r in records])
        cache_path = WORK / name / "verified.json"
        runs = json.loads(cache_path.read_text()) if cache_path.is_file() else {}
        reuse = not args.full and fingerprint in runs
        cache = runs.pop(fingerprint) if reuse else {"jvm_verify": {}}
        for module, record, out in zip(project["modules"], records, outs):
            if module not in cache["jvm_verify"]:
                cache["jvm_verify"][module] = jvm_verify(record, out)
            report["modules"][module]["jvm_verify"] = cache["jvm_verify"][module]
        if not args.skip_tests:
            if "tests" not in cache:
                cache["tests"] = run_tests(name, project, defaults, records, outs)
            report["tests"] = cache["tests"]
        runs = {**dict(list(runs.items())[-9:]), fingerprint: cache}
        cache_path.write_text(json.dumps(runs, indent=1) + "\n")
        RESULTS.mkdir(exist_ok=True)
        (RESULTS / f"{name}-verify.json").write_text(json.dumps(report, indent=1) + "\n")
        for module, m in report["modules"].items():
            c = m["compare"]
            print(f"{name}/{module}: {c['identical']}/{c['javac_classes']} identical, "
                  f"{c['different']} different, {len(c['only_javac'])} missing, "
                  f"{len(c['only_ravac'])} extra; JVM verify {'ok' if m['jvm_verify']['ok'] else 'FAILED'}")
            if not m["jvm_verify"]["ok"]:
                failed.append(f"{name}/{module}")
        if "tests" in report:
            t = report["tests"]
            print(f"{name}: tests run {t['run']}, failures {t['failures']}, errors {t['errors']}, "
                  f"skipped {t['skipped']}, build {'ok' if t['build_ok'] else 'FAILED'}"
                  + (" (same class files as an earlier verified run)" if reuse else ""))
            if not t["build_ok"] or t["failures"] or t["errors"]:
                failed.append(name)
    if failed:
        sys.exit(f"FAILED: {', '.join(failed)}")


if __name__ == "__main__":
    main()
