"""Run `cargo test` with the JDK's javac, java and javap replayed when their inputs are unchanged.

The tools are memoized per test workspace by bench/jtreg-shim (src/tools.rs) behind a JDK view
in target/test-jdk. Ravac always runs, and so does every tool run whose inputs, such as ravac's
class files, changed. Arguments go to `cargo test`; use --no-memo for a plain run."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

REPO = Path(__file__).resolve().parents[1]
STORE = Path("~/.cache/ravac/test-memo").expanduser()


def jdk_view(home):
    target = REPO / "target/jtreg-shim"
    subprocess.run(["cargo", "build", "--quiet", "--release", "--manifest-path",
                    REPO / "bench/jtreg-shim/Cargo.toml", "--target-dir", target], check=True)
    base = REPO / "target/test-jdk" / hashlib.sha256(str(home).encode()).hexdigest()[:12]
    shutil.rmtree(base, ignore_errors=True)
    (base / "jdk/bin").mkdir(parents=True)
    for path in home.iterdir():
        if path.name != "bin":
            (base / "jdk" / path.name).symlink_to(path)
    for path in (home / "bin").iterdir():
        if path.name in ("javac", "java", "javap"):
            shutil.copy2(target / "release/jtreg-shim", base / "jdk/bin" / path.name)
        else:
            (base / "jdk/bin" / path.name).symlink_to(path)
    (base / "shim.conf").write_text(f"mode=tools\nhome={home}\nstore={STORE}\n")
    return base


def main():
    args = sys.argv[1:]
    if "--no-memo" in args:
        args.remove("--no-memo")
        return subprocess.run(["cargo", "test", *args], cwd=REPO).returncode
    home = Path(os.environ["JAVA_HOME"]).resolve()
    base = jdk_view(home)
    code = subprocess.run(["cargo", "test", *args], cwd=REPO,
                          env={**os.environ, "JAVA_HOME": str(base / "jdk")}).returncode
    log = base / "tools.jsonl"
    if log.is_file():
        events = [json.loads(line)["event"] for line in log.read_text().splitlines()]
        print(f"JDK tool runs: {events.count('hit')} replayed, {events.count('miss')} run, "
              f"{events.count('skip')} not memoizable", file=sys.stderr)
    return code


if __name__ == "__main__":
    sys.exit(main())
