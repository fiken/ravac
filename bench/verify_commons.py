"""Kjør commons-asic-testene med et voksende utvalg ravac-kompilerte klasser."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from compile import REVISION

ROOT = Path(__file__).resolve().parents[1]
SOURCES = ["no/difi/asic/" + name for name in (
    "AbstractAsicManifest",
    "AbstractAsicReader",
    "AbstractAsicWriter",
    "AsicInputStream",
    "AsicOutputStream",
    "AsicReader",
    "AsicReaderFactory",
    "AsicReaderImpl",
    "AsicUtils",
    "AsicVerifier",
    "AsicVerifierFactory",
    "AsicWriter",
    "AsicWriterFactory",
    "BCHelper",
    "CadesAsicManifest",
    "CadesAsicWriter",
    "DomUtils",
    "InputStreamWrapper",
    "KeyStoreType",
    "ManifestVerifier",
    "MessageDigestAlgorithm",
    "MimeType",
    "OasisManifest",
    "SignatureHelper",
    "SignatureMethod",
    "SignatureVerifier",
    "XadesArtifacts",
    "XadesAsicManifest",
    "XadesAsicWriter",
    "extras/CmsEncryptedAsicAbstract",
    "extras/CmsEncryptedAsicReader",
    "extras/CmsEncryptedAsicWriter",
    "zipbomb/MaxSizeProtectedOutputStream",
)]


def verify(repo, ravac):
    with tempfile.TemporaryDirectory(prefix="ravac-commons-") as directory:
        work = Path(directory) / "commons-asic"
        subprocess.run(["git", "clone", "--quiet", "--local", "--no-checkout", repo, work], check=True)
        subprocess.run(["git", "checkout", "--quiet", "--detach", REVISION], cwd=work, check=True)
        subprocess.run(["mvn", "-B", "-ntp", "test-compile",
                        "org.apache.maven.plugins:maven-dependency-plugin:3.8.1:build-classpath",
                        "-DincludeScope=compile", "-Dmdep.outputFile=classpath.txt"], cwd=work, check=True)
        native = Path(directory) / "ravac-classes"
        classes = work / "target/classes"
        generated_root = work / "target/generated-sources/jaxb"
        generated = sorted(generated_root.rglob("*.java"))
        if not generated:
            raise RuntimeError("JAXB genererte ingen kildefiler")
        sources = [work / "src/main/java" / (name + ".java") for name in SOURCES]
        expected = [Path(name + ".class") for name in SOURCES]
        expected += [p.relative_to(generated_root).with_suffix(".class") for p in generated]
        for path in expected:
            reference = classes / path
            reference.unlink()
            for nested in reference.parent.glob(reference.stem + "$*.class"):
                nested.unlink()
        dependencies = (work / "classpath.txt").read_text().strip()
        subprocess.run([ravac, "-cp", dependencies, "-d", native, *generated], check=True)
        classpath = os.pathsep.join([str(native), str(classes), dependencies])
        subprocess.run([ravac, "-cp", classpath, "-d", native, *sources], check=True)
        for path in expected:
            if not (native / path).is_file():
                raise RuntimeError(f"Mangler ravac-utdata for {path}")
        shutil.copytree(native, classes, dirs_exist_ok=True)
        print(f"{len(SOURCES)} håndskrevne og {len(generated)} genererte filer kompilert med ravac", flush=True)
        subprocess.run(["mvn", "-B", "-ntp", "-DargLine=-Xverify:all", "surefire:test"], cwd=work, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path)
    parser.add_argument("--ravac", type=Path, default=ROOT / "target/release/ravac")
    args = parser.parse_args()
    verify(args.repo.resolve(), args.ravac.resolve())
