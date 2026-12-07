"""Clone a pinned library, build it with javac and record each benchmarked module's compilation."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess

from common import HERE, WORK, git_head, java_home, manifest, module_dir, record_path, split

SPECIAL = re.compile(r"[\s\"'\\#]")


def quote(arg):
    if not arg or SPECIAL.search(arg):
        return '"' + arg.replace("\\", "\\\\").replace('"', '\\"') + '"'
    return arg


def checkout(name, project):
    src = WORK / name / "src"
    if src.exists():
        tag = subprocess.run(["git", "describe", "--tags", "--exact-match"], cwd=src,
                             capture_output=True, text=True).stdout.strip()
        if tag != project["ref"]:
            raise SystemExit(f"{src} is at {tag or git_head(src)}, expected {project['ref']}")
        return src
    src.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["git", "clone", "--quiet", "--depth", "1", "--branch", project["ref"],
                    project["repo"], src], check=True)
    return src


def build(name, project, defaults, src):
    captures = WORK / name / "captures"
    shutil.rmtree(captures, ignore_errors=True)
    env = dict(os.environ, CAPTURE_DIR=str(captures),
               CAPTURE_REAL_JAVAC=str(java_home() / "bin/javac"))
    wrapper = str(HERE / "javac_capture.py")
    cmd = ["mvn", "-B", "-ntp", *defaults["maven_skips"], "-DskipTests",
           "-Dmaven.compiler.fork=true", f"-Dmaven.compiler.executable={wrapper}",
           *(a.replace("{wrapper}", wrapper) for a in project.get("maven_args", []))]
    if project["test_modules"] != ["."]:
        cmd += ["-pl", ",".join(project["test_modules"]), "-am"]
    log = WORK / name / "capture.log"
    with log.open("w") as out:
        if subprocess.run([*cmd, "clean", "compile"], cwd=src, env=env, stdout=out,
                          stderr=subprocess.STDOUT).returncode:
            raise SystemExit(f"Maven build failed, see {log}")
    calls = [json.loads(p.read_text()) for p in sorted(captures.glob("*.json"))]
    if not calls:
        raise SystemExit(f"Maven did not fork javac, see {log}. Set maven_args for this project.")
    return calls


def record(name, project, module, src, calls):
    classes = (module_dir(name, module) / "target/classes").resolve()
    candidates = []
    for call in calls:
        args = call["args"]
        if "-d" in args and Path(call["cwd"], args[args.index("-d") + 1]).resolve() == classes:
            candidates.append(call)
    if not candidates:
        raise SystemExit(f"No javac call wrote to {classes}")
    call = max(candidates, key=lambda c: sum(a.endswith(".java") for a in c["args"]))
    cwd = call["cwd"]
    options, sources, generated = split(call["args"])
    sources = [str(Path(cwd, s).resolve()) for s in sources]
    if generated and Path(cwd, generated).is_dir():
        known = set(sources)
        sources += [str(p) for p in sorted(Path(cwd, generated).resolve().rglob("*.java"))
                    if str(p) not in known]
    for flag in ("-classpath", "-cp", "--class-path", "--module-path", "-p"):
        if flag in options:
            i = options.index(flag) + 1
            options[i] = os.pathsep.join(e for e in options[i].split(os.pathsep)
                                         if e and Path(e).resolve() != classes)
    options.append("-proc:none")
    path = record_path(name, module)
    path.parent.mkdir(parents=True, exist_ok=True)
    args = path.parent / "args.txt"
    args.write_text("\n".join(quote(a) for a in [*options, *sources]) + "\n")
    version = subprocess.check_output([java_home() / "bin/javac", "-version"], text=True).strip()
    data = {"project": name, "module": module, "ref": project["ref"], "commit": git_head(src),
            "cwd": cwd, "classes": str(classes), "argfile": str(args), "options": options,
            "sources": len(sources), "javac_calls": len(candidates), "javac": version}
    path.write_text(json.dumps(data, indent=2) + "\n")
    print(f"{name}/{module}: {len(sources)} sources, {len(options)} options -> {args}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("projects", nargs="*")
    args = parser.parse_args()
    defaults, projects = manifest()
    for name in args.projects or projects:
        project = projects[name]
        src = checkout(name, project)
        calls = build(name, project, defaults, src)
        for module in project["modules"]:
            record(name, project, module, src, calls)


if __name__ == "__main__":
    main()
