import json
import os
from pathlib import Path
import shlex
import subprocess
import tomllib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
WORK = ROOT / "work/libraries"
RESULTS = HERE / "results"

# Options dropped before benchmarking: javac plug-ins (Error Prone, NullAway), their hidden
# options, JVM options for the javac launcher, and annotation processing (replaced by -proc:none
# with the generated sources added).
DROP_PREFIXES = ("-Xplugin:", "-Xep", "-XD", "--should-stop", "-J", "-Werror", "-proc:")
DROP_WITH_VALUE = {"-processorpath", "--processor-path", "-processor", "-s", "-d",
                   "--processor-module-path"}


def manifest():
    data = tomllib.loads((HERE / "projects.toml").read_text())
    return data["defaults"], data["projects"]


def java_home():
    home = os.environ.get("JAVA_HOME")
    if not home:
        raise SystemExit("Set JAVA_HOME")
    return Path(home)


def expand(args, cwd):
    out = []
    for arg in args:
        if arg.startswith("@"):
            path = Path(cwd, arg[1:])
            out.extend(expand(shlex.split(path.read_text()), cwd))
        else:
            out.append(arg)
    return out


def split(args):
    options, sources, generated, i = [], [], None, 0
    while i < len(args):
        arg = args[i]
        if arg in DROP_WITH_VALUE:
            if arg == "-s":
                generated = args[i + 1]
            i += 2
            continue
        if arg.endswith(".java") and not arg.startswith("-"):
            sources.append(arg)
        elif not arg.startswith(DROP_PREFIXES):
            options.append(arg)
        i += 1
    return options, sources, generated


def module_dir(project, module):
    return WORK / project / "src" / module


def record_path(project, module):
    return WORK / project / ("root" if module == "." else module.replace("/", "_")) / "record.json"


def load_record(project, module):
    return json.loads(record_path(project, module).read_text())


def argfile(record):
    return Path(record["argfile"])


def classpath(record):
    opts = record["options"]
    for flag in ("-classpath", "-cp", "--class-path", "--module-path", "-p"):
        if flag in opts:
            return opts[opts.index(flag) + 1]
    return ""


def git_head(path):
    return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=path, text=True).strip()
