#!/usr/bin/env python3
"""Stand-in javac for forked Maven and Gradle compilers: records each call, then runs the real
javac with the same arguments, except -Werror (Gradle's in-process javac skips missing classpath
entries, a forked one warns about them) and bare JVM options, which get a -J prefix (Gradle passes
forkOptions.jvmArgs to a custom executable as is)."""
import json
import os
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import expand, quote  # noqa: E402

JVM = ("-XX:", "-Xmx", "-Xms", "-Xss")

real = os.environ["CAPTURE_REAL_JAVAC"]
args = sys.argv[1:]
if any(a.startswith("@") or a.endswith(".java") for a in args):
    args = ["-J" + a if a.startswith(JVM) else a
            for a in expand(args, os.getcwd()) if a != "-Werror"]
    out = Path(os.environ["CAPTURE_DIR"])
    out.mkdir(parents=True, exist_ok=True)
    stem = out / f"{time.time_ns()}-{os.getpid()}"
    stem.with_suffix(".json").write_text(json.dumps({"cwd": os.getcwd(), "args": args}, indent=1))
    argfile = stem.with_suffix(".args")
    argfile.write_text("\n".join(quote(a) for a in args if not a.startswith("-J")) + "\n")
    args = [a for a in args if a.startswith("-J")] + [f"@{argfile}"]
os.execv(real, [real, *args])
