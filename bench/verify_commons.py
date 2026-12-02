"""Kjør commons-asic-testene med et voksende utvalg ravac-kompilerte klasser."""
import argparse
from pathlib import Path
import shutil
import subprocess
import tempfile

from compile import REVISION

ROOT = Path(__file__).resolve().parents[1]
SOURCES = ["no/difi/asic/" + name for name in (
    "MimeType", "InputStreamWrapper", "AsicReaderFactory", "AsicVerifierFactory",
)]


def verify(repo, ravac):
    with tempfile.TemporaryDirectory(prefix="ravac-commons-") as directory:
        work = Path(directory) / "commons-asic"
        subprocess.run(["git", "clone", "--quiet", "--local", "--no-checkout", repo, work], check=True)
        subprocess.run(["git", "checkout", "--quiet", "--detach", REVISION], cwd=work, check=True)
        subprocess.run(["mvn", "-B", "-ntp", "test-compile"], cwd=work, check=True)
        native = Path(directory) / "ravac-classes"
        sources = [work / "src/main/java" / (name + ".java") for name in SOURCES]
        subprocess.run([ravac, "-cp", work / "target/classes", "-d", native, *sources], check=True)
        for name in SOURCES:
            assert (native / (name + ".class")).is_file(), name
        shutil.copytree(native, work / "target/classes", dirs_exist_ok=True)
        print(f"{len(SOURCES)} produksjonsfiler kompilert med ravac", flush=True)
        subprocess.run(["mvn", "-B", "-ntp", "-DargLine=-Xverify:all", "surefire:test"], cwd=work, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path)
    parser.add_argument("--ravac", type=Path, default=ROOT / "target/release/ravac")
    args = parser.parse_args()
    verify(args.repo.resolve(), args.ravac.resolve())
