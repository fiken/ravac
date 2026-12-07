"""Run the commons-asic tests with all production classes compiled by ravac."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from compile import REVISION

ROOT = Path(__file__).resolve().parents[1]


def verify(repo, ravac):
    with tempfile.TemporaryDirectory(prefix="ravac-commons-") as directory:
        work = Path(directory) / "commons-asic"
        subprocess.run(["git", "clone", "--quiet", "--local", "--no-checkout", repo, work], check=True)
        subprocess.run(["git", "checkout", "--quiet", "--detach", REVISION], cwd=work, check=True)
        mvn = ["mvn", "-B", "-ntp"]
        subprocess.run([*mvn, "process-resources",
                        "org.apache.maven.plugins:maven-dependency-plugin:3.8.1:build-classpath",
                        "-DincludeScope=compile", "-Dmdep.outputFile=classpath.txt"], cwd=work, check=True)
        classes = work / "target/classes"
        if any(classes.rglob("*.class")):
            raise RuntimeError("Production output directory contains class files before compilation")
        main_root = work / "src/main/java"
        generated_root = work / "target/generated-sources/jaxb"
        sources = sorted(main_root.rglob("*.java"))
        generated = sorted(generated_root.rglob("*.java"))
        if not sources or not generated:
            raise RuntimeError("Missing handwritten or generated Java sources")
        dependencies = (work / "classpath.txt").read_text().strip()
        subprocess.run([ravac, "-cp", dependencies, "-d", classes, *sources, *generated], check=True)
        for root, files in [(main_root, sources), (generated_root, generated)]:
            for source in files:
                expected = classes / source.relative_to(root).with_suffix(".class")
                if not expected.is_file():
                    raise RuntimeError(f"Missing ravac output for {source}")
        print(f"ravac compiled {len(sources)} handwritten and {len(generated)} generated files", flush=True)
        subprocess.run([*mvn, "resources:testResources", "compiler:testCompile", "surefire:test",
                        "-DfailIfNoTests=true", "-DargLine=-Xverify:all"], cwd=work, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path)
    parser.add_argument("--ravac", type=Path, default=ROOT / "target/release/ravac")
    args = parser.parse_args()
    verify(args.repo.resolve(), args.ravac.resolve())
