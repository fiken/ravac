"""Run OpenJDK's javac tests with ravac as jtreg's external compiler."""
import argparse
import base64
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import shlex
import shutil
import signal
import subprocess
import sys
import threading
import time

# Bump when the memo key or entry format changes.
MEMO_VERSION = "1"
# Java runs whose side effects exceed this are not memoized.
MEMO_LIMIT = 64 << 20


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
    mark_memo_ancestors(Path(log).parent / "memo-active")
    record(log, event="start", test=test, args=arguments)
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.monotonic()
    result = subprocess.run([ravac, *arguments], env={**os.environ, "JAVA_HOME": str(home)}, stderr=subprocess.PIPE)
    sys.stderr.buffer.write(result.stderr)
    diagnostic = result.stderr.decode(errors="replace")
    status = result.returncode
    own = diagnostic.removeprefix("error: ")
    if status == 1 and (own.startswith("ravac: unsupported option") or
                        own.startswith("ravac: usage:")):
        status = 2
    elif status not in (0, 1, 2, 3, 4):
        status = 4
    seconds = time.monotonic() - started
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = sum(getattr(after, f) - getattr(before, f) for f in ("ru_utime", "ru_stime"))
    record(log, event="finish", test=test, returncode=result.returncode,
           jtreg_code=status, diagnostic=diagnostic[:1200],
           seconds=round(seconds, 3), cpu=round(cpu, 3))
    return status


def mark_memo_ancestors(active):
    """Marks every enclosing memoized Java run, whose result now depends on ravac."""
    if not active.is_dir() or not any(active.iterdir()):
        return
    parents = dict(map(int, line.split()) for line in
                   subprocess.check_output(["ps", "-A", "-o", "pid=,ppid="], text=True).splitlines())
    pid = os.getpid()
    while pid > 1:
        if (active / str(pid)).exists():
            (active / f"{pid}.ravac").touch()
        pid = parents.get(pid, 1)


class Memo:
    """Replays a test JVM's result when every input it can see under jtreg's work tree is unchanged.

    The suite, the JDK and jtreg are fixed, so a Java run's outcome depends on the classes ravac wrote.
    The scratch and test class directories must match exactly. Library class directories are shared
    by concurrent tests and fill up in varying order, so only files present in both runs must match:
    a test builds the library classes it needs before it runs. Runs that start ravac are never stored."""

    def __init__(self, home, out, store, jtreg_hash):
        self.home, self.out, self.store = home, out, Path(store)
        self.work = out / "work"
        self.jtreg_hash = jtreg_hash

    def normalize(self, data):
        data = data.replace(os.fsencode(self.out), b"<OUT>")
        data = re.sub(rb"<OUT>/work/(scratch|classes)/\d+", rb"<OUT>/work/\1/N", data)
        return re.sub(rb"(\.d/\w+)\.\d+\.jta", rb"\1.N.jta", data)

    def under_work(self, path):
        return Path(path) == self.work or self.work in Path(path).parents

    def tree(self, root):
        files = [""] if os.path.isfile(root) else sorted(
            str(Path(d, f).relative_to(root)) for d, _, names in os.walk(root) for f in names)
        return {rel: hashlib.sha256(self.normalize(Path(root, rel).read_bytes())).hexdigest() for rel in files}

    def prepare(self, argv, env, cwd, private):
        """Returns the key of everything but the shared directories, and their current contents."""
        shared = set()
        for text in [*argv, *env.values()]:
            for part in re.split(r"[=:]", text):
                if part.startswith("/") and self.under_work(part) and os.path.exists(part):
                    shared.add(part)
        shared -= set(private)
        release = (self.home / "release").read_bytes()
        fields = [MEMO_VERSION, str(self.home), release.decode(errors="replace"), self.jtreg_hash,
                  argv, sorted(env.items()), cwd, [self.tree(r) if r and os.path.exists(r) else None for r in private]]
        key = hashlib.sha256(self.normalize(json.dumps(fields).encode())).hexdigest()
        self.shared = {self.normalize(os.fsencode(r)).decode(): self.tree(r) for r in sorted(shared)}
        return key

    def matches(self, entry):
        for root, files in entry["shared"].items():
            current = self.shared.get(root)
            if current is None or any(current.get(rel, digest) != digest for rel, digest in files.items()):
                return False
        return True

    def lookup(self, key):
        variants = self.store / "entries" / key[:2] / key
        if variants.is_dir():
            for variant in sorted(variants.iterdir()):
                if not variant.name.startswith(".") and self.matches(entry := json.loads(variant.read_bytes())):
                    return entry
        return None

    @staticmethod
    def snapshot(roots):
        return {(i, str(Path(d, f).relative_to(root))): os.stat(Path(d, f))
                for i, root in enumerate(roots) if root and os.path.isdir(root)
                for d, _, names in os.walk(root) for f in names}

    def replay(self, entry, roots):
        for i, rel in entry["deleted"]:
            Path(roots[i], rel).unlink(missing_ok=True)
        for i, rel, blob, mode in entry["effects"]:
            target = Path(roots[i], rel)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(self.store / "blobs" / blob, target)
            target.chmod(mode)
        sys.stdout.buffer.write(base64.b64decode(entry["stdout"]))
        sys.stderr.buffer.write(base64.b64decode(entry["stderr"]))
        return entry["code"]

    def save(self, key, code, out, err, roots, before):
        after = self.snapshot(roots)
        changed = [k for k, st in after.items()
                   if k not in before or (before[k].st_size, before[k].st_mtime_ns) != (st.st_size, st.st_mtime_ns)]
        if sum(after[k].st_size for k in changed) > MEMO_LIMIT:
            return False
        blobs = self.store / "blobs"
        blobs.mkdir(parents=True, exist_ok=True)
        effects = []
        for i, rel in changed:
            data = Path(roots[i], rel).read_bytes()
            blob = hashlib.sha256(data).hexdigest()
            if not (blobs / blob).exists():
                atomic_write(blobs / blob, data)
            effects.append([i, rel, blob, after[i, rel].st_mode & 0o777])
        entry = {"code": code, "stdout": base64.b64encode(out).decode(), "stderr": base64.b64encode(err).decode(),
                 "effects": effects, "deleted": [list(k) for k in before if k not in after], "shared": self.shared}
        data = json.dumps(entry, sort_keys=True).encode()
        atomic_write(self.store / "entries" / key[:2] / key / hashlib.sha256(data).hexdigest(), data)
        return True


def atomic_write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.{os.getpid()}")
    temporary.write_bytes(data)
    temporary.replace(path)


def tee(source, sink, chunks):
    while data := source.read1(65536):
        chunks.append(data)
        sink.write(data)
        sink.flush()


def java(home, out, store, jtreg_hash, arguments):
    """Runs the test JDK's java, or replays a stored result of the same run."""
    home, out = Path(home), Path(out)
    real = home / "bin/java"
    cwd = os.getcwd()
    memo = Memo(home, out, store, jtreg_hash)
    if not store or not memo.under_work(cwd) or "/scratch/" not in cwd:
        os.execv(real, [real, *arguments])
    env = dict(os.environ)
    classes = next((a.split("=", 1)[1] for a in arguments if a.startswith("-Dtest.classes=")),
                   env.get("TESTCLASSES"))
    roots = [cwd, classes if classes and memo.under_work(classes) else None]
    key = memo.prepare(arguments, env, cwd, roots)
    test = next((a.split("=", 1)[1] for a in arguments if a.startswith("-Dtest.name=")), env.get("TESTFILE"))
    log = out / "memo.jsonl"
    if entry := memo.lookup(key):
        code = memo.replay(entry, roots)
        record(log, event="hit", test=test, key=key)
        return code
    active = out / "memo-active"
    active.mkdir(exist_ok=True)
    marker = active / str(os.getpid())
    marker.touch()
    before = memo.snapshot(roots)
    child = subprocess.Popen([real, *arguments], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, lambda number, _: child.send_signal(number))
    out_chunks, err_chunks = [], []
    readers = [threading.Thread(target=tee, args=(child.stdout, sys.stdout.buffer, out_chunks)),
               threading.Thread(target=tee, args=(child.stderr, sys.stderr.buffer, err_chunks))]
    for reader in readers:
        reader.start()
    code = child.wait()
    for reader in readers:
        reader.join()
    used_ravac = Path(f"{marker}.ravac").exists()
    marker.unlink()
    Path(f"{marker}.ravac").unlink(missing_ok=True)
    stored = (code in (0, 95) and not used_ravac and
              memo.save(key, code, b"".join(out_chunks), b"".join(err_chunks), roots, before))
    record(log, event="miss", test=test or arguments[-3:], key=key, stored=stored, ravac=used_ravac, code=code)
    return code if code >= 0 else 128 - code


def outcomes(results, log):
    counts = Counter()
    reasons = Counter()
    invoked = Counter()
    passed = []
    with log.open() as calls:
        native_tests = {call["test"] for line in calls if (call := json.loads(line))["event"] == "start"}
    for line in results.read_text().splitlines():
        name, outcome = line.split(None, 1)
        state, _, reason = outcome.partition(".")
        reason = reason.strip()
        if reason.startswith("Program `") and " timed out (timeout set to " in reason:
            reason = "Program timed out"
        counts[state] += 1
        if state == "Passed":
            passed.append(name)
        if name in native_tests:
            invoked[state] += 1
        reasons[reason.split(":")[0]] += 1
    return counts, reasons, invoked, sorted(passed)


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
        if path.name != "javac" and (path.name != "java" or not args.memo):
            (jdk / "bin" / path.name).symlink_to(path)
    (work / "calls.jsonl").touch()
    wrapper = jdk / "bin/javac"
    adapter = work / "openjdk_jtreg.py"
    shutil.copyfile(__file__, adapter)
    launch = [sys.executable, adapter, "compiler", home, args.ravac.resolve(),
              work / "calls.jsonl"]
    wrapper.write_text("#!/bin/sh\nexec " + shlex.join(map(str, launch)) + ' "$@"\n')
    wrapper.chmod(0o755)
    jtreg_hash = hashlib.sha256(args.jtreg.read_bytes()).hexdigest()
    if args.memo:
        runner = [sys.executable, adapter, "java", home, work, args.memo.expanduser().resolve(), jtreg_hash]
        (jdk / "bin/java").write_text("#!/bin/sh\nexec " + shlex.join(map(str, runner)) + ' "$@"\n')
        (jdk / "bin/java").chmod(0o755)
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
        counts, reasons, invoked, passed = outcomes(results, work / "calls.jsonl")
        summary = {
            "openjdk_revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=suite, text=True).strip(),
            "ravac_sha256": hashlib.sha256(args.ravac.read_bytes()).hexdigest(),
            "jtreg_sha256": jtreg_hash,
            "tests": sum(counts.values()), "outcomes": counts, "reasons": reasons,
            "with_ravac_call": invoked, "run_ignored": args.run_ignored,
        }
        memo_log = work / "memo.jsonl"
        if memo_log.is_file():
            calls = [json.loads(line) for line in memo_log.read_text().splitlines()]
            summary["memo"] = {"hits": sum(c["event"] == "hit" for c in calls),
                               "misses": sum(c["event"] == "miss" for c in calls),
                               "stored": sum(c.get("stored", False) for c in calls)}
        (work / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
        (work / "passed.txt").write_text("".join(name + "\n" for name in passed))
    return code


if __name__ == "__main__":
    if sys.argv[1:2] == ["compiler"]:
        sys.exit(compiler(*sys.argv[2:5], sys.argv[5:]))
    if sys.argv[1:2] == ["java"]:
        sys.exit(java(*sys.argv[2:6], sys.argv[6:]))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--jtreg", type=Path, required=True, help="jtreg.jar")
    parser.add_argument("--ravac", type=Path, default=Path(__file__).resolve().parents[1] / "target/release/ravac")
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--run-ignored", action="store_true", help="also run tests marked @ignore")
    parser.add_argument("--tests", nargs="+", help="paths under tools/javac")
    parser.add_argument("--memo", type=Path, default=Path("~/.cache/ravac/jtreg-memo"),
                        help="store of test JVM results, replayed when their inputs are unchanged")
    parser.add_argument("--no-memo", dest="memo", action="store_const", const=None,
                        help="run every test JVM")
    sys.exit(run(parser.parse_args()))
