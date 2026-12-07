#!/usr/bin/env python3
"""Stand-in javac for Maven's forked compiler: records each call, then runs the real javac."""
import json
import os
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import expand  # noqa: E402

real = os.environ["CAPTURE_REAL_JAVAC"]
args = sys.argv[1:]
if any(a.startswith("@") or a.endswith(".java") for a in args):
    out = Path(os.environ["CAPTURE_DIR"])
    out.mkdir(parents=True, exist_ok=True)
    data = {"cwd": os.getcwd(), "args": expand(args, os.getcwd())}
    (out / f"{time.time_ns()}-{os.getpid()}.json").write_text(json.dumps(data, indent=1))
os.execv(real, [real, *args])
