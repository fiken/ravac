"""Find javac message templates copied verbatim into ravac's sources.

Reads the generated resource bundles (compiler, javac, launcher) from each JDK's lib/src.zip, splits
every template at its {N} placeholders and searches the string literals under src/ for fragments of
at least --min characters and three words. Exits nonzero on any hit."""
import argparse
import os
from pathlib import Path
import re
import sys
import zipfile

ROOT = Path(__file__).resolve().parent.parent
JDKS = [os.environ.get("JDK21", "/Library/Java/JavaVirtualMachines/jdk-21.jdk/Contents/Home"),
        os.environ.get("JDK25", "/Library/Java/JavaVirtualMachines/openjdk-25.jdk/Contents/Home")]
BUNDLES = ["jdk.compiler/com/sun/tools/javac/resources/compiler.java",
           "jdk.compiler/com/sun/tools/javac/resources/javac.java",
           "jdk.compiler/com/sun/tools/javac/resources/launcher.java",
           "java.base/sun/launcher/resources/launcher.java"]
ENTRY = re.compile(r'\{ "([^"]+)", "((?:[^"\\]|\\.)*)" \}')
JAVA_ESCAPES = {"n": "\n", "t": "\t", '"': '"', "\\": "\\", "'": "'", "r": "\r", "f": "\f", "b": "\b"}


def unescape_java(s):
    s = re.sub(r"\\u([0-9a-fA-F]{4})", lambda m: chr(int(m.group(1), 16)), s)
    return re.sub(r"\\(.)", lambda m: JAVA_ESCAPES.get(m.group(1), m.group(1)), s)


def templates(jdk):
    with zipfile.ZipFile(Path(jdk) / "lib/src.zip") as z:
        for name in BUNDLES:
            for key, value in ENTRY.findall(z.read(name).decode()):
                yield key, unescape_java(value)


def fragments(template):
    # MessageFormat: '' is a quote, {N} and {N,choice,...} are arguments.
    text = template.replace("''", "'")
    for part in re.split(r"\{\d+(?:,[^{}]*(?:\{[^{}]*\}[^{}]*)*)?\}|\n", text):
        part = part.strip()
        if part:
            yield part


RUST_STRING = re.compile(r'r(#*)"(.*?)"\1|"((?:[^"\\]|\\.)*)"', re.S)
RUST_ESCAPES = {"n": "\n", "t": "\t", '"': '"', "\\": "\\", "'": "'", "r": "\r", "0": "\0"}


def unescape_rust(s):
    s = re.sub(r"\\\n\s*", "", s)
    s = re.sub(r"\\u\{([0-9a-fA-F]+)\}", lambda m: chr(int(m.group(1), 16)), s)
    return re.sub(r"\\(.)", lambda m: RUST_ESCAPES.get(m.group(1), m.group(1)), s)


def literals(path):
    text = path.read_text()
    text = re.sub(r"^\s*//.*$", "", text, flags=re.M)
    for m in RUST_STRING.finditer(text):
        raw = m.group(2) if m.group(2) is not None else unescape_rust(m.group(3))
        # Format strings: {{ is a brace, {name} an argument; treat arguments as breaks.
        yield text.count("\n", 0, m.start()) + 1, re.sub(r"\{[^{}]*\}", "\x00", raw).replace("{{", "{")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--min", type=int, default=15, help="shortest fragment that counts (default 15)")
    parser.add_argument("--src", type=Path, default=ROOT / "src")
    args = parser.parse_args()
    wanted = {}
    for jdk in JDKS:
        for key, template in templates(jdk):
            for fragment in fragments(template):
                # One or two words, such as an option or a kind name, are vocabulary, not prose.
                if len(fragment) >= args.min and len(fragment.split()) >= 3:
                    wanted.setdefault(fragment, key)
    files = sorted(p for p in args.src.rglob("*") if p.suffix in (".rs", ".java"))
    hits = {}
    for path in files:
        for line, literal in literals(path):
            for fragment, key in wanted.items():
                if fragment in literal:
                    hits.setdefault(key, []).append((path.relative_to(ROOT), line, fragment))
    for key in sorted(hits):
        for path, line, fragment in hits[key]:
            print(f"{path}:{line}: {key}: {fragment!r}")
    print(f"{len(hits)} templates, {sum(map(len, hits.values()))} hits (fragments >= {args.min} chars)",
          file=sys.stderr)
    return 1 if hits else 0


if __name__ == "__main__":
    sys.exit(main())
