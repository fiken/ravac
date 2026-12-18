"""Generate standalone Java programs and compare acceptance, overloads and execution."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import re
import subprocess
from tempfile import TemporaryDirectory


def calls(r):
    bound = r.choice(["", " extends Number", " extends CharSequence", " extends Comparable<X>",
                      " extends Comparable<? super X>", " extends Number & Comparable<X>",
                      " extends Iterable<? extends X>"])
    overload = r.choice(["Number", "CharSequence", "Comparable<?>", "String", "Iterable<?>"])
    expr = "value()"
    for _ in range(r.randrange(1, 5)):
        expr = r.choice(["id(@)", "get(() -> @)", "map(@, x -> x)", "first(@, null)",
                         'first(@, "s")', "first(@, 1)", "flag ? @ : null"]).replace("@", expr)
    body = r.choice(["var v = @; return pick(v);", "return pick(@);",
                     "Object v = @; return pick(v);", "String v = @; return pick(v);"])
    return f"""
    static <X{bound}> X value() {{ return null; }}
    static <T> T id(T t) {{ return t; }}
    static <T> T first(T a, T b) {{ return a; }}
    static <T> T get(Supplier<T> f) {{ return f.get(); }}
    static <T,U> U map(T t, Function<T,U> f) {{ return f.apply(t); }}
    static String pick(Object o) {{ return "Object"; }}
    static String pick({overload} o) {{ return "{overload}"; }}""", body.replace("@", expr)


def conditional(r):
    boxed = r.choice(["Byte", "Short", "Integer", "Long", "Float", "Double"])
    other = r.choice(["1", "1L", "1.5", "(byte) 2", "null", "Integer.valueOf(1)"])
    yes, no = r.choice([("x", other), ("(Object) x", other), ("id(x)", other)])
    lhs = r.choice(["Object", "Number", "var", boxed])
    expr = f"o instanceof {boxed} x ? {yes} : {no}"
    expr = r.choice([expr, f"id({expr})", f"flag ? ({expr}) : null"])
    return "    static <T> T id(T x) { return x; }", f"""
        Object o = flag ? (Object) {boxed}.valueOf("7") : "s";
        {lhs} v = {expr};
        return v == null ? "null" : v.getClass().getName() + ":" + v;"""


def assignment(r):
    declaration = r.choice(["int v;", "int v = 2;", "final int v;", "final int v = 2;"])
    first = r.choice(["", "v = 3;", "if (flag) v = 4;"])
    jump = r.choice(["", "break;", "if (flag) break;", 'return "x";'])
    second = r.choice(["", "v = 5;", "v++;"])
    result = r.choice(["v", "((IntSupplier) () -> v).getAsInt()"])
    if r.randrange(3) == 0:
        return "", f"""
        switch (flag ? 0 : 1) {{
            case 0: {declaration} {first} {jump}
            default: {second} return Integer.toString({result});
        }}
        """ + ('return "break";' if "break" in jump else "")
    return "", f"""
        {declaration}
        switch (flag ? 0 : 1) {{
            case 0: {first} {jump}
            default: {second}
        }}
        return Integer.toString({result});"""


def callback(r):
    param = r.choice(["Object", "String", "CharSequence"])
    arg = r.choice(["r", "(Case r)"])
    fallback = r.choice(["r::take", "(String x) -> {}", "x -> {}", "null"])
    body = r.choice(["r::take", "{ return r::take; }",
                     f"{{ if (flag) return {fallback}; return r::take; }}"])
    value = r.choice(['"s"', "1", "null"])
    extra, actual = r.choice([("", ""), (", T t", ", " + value),
                              (", Supplier<T> s", ", () -> " + value)])
    return f"""
    static String result = "start";
    void take({param} v) {{ result = "called"; }}
    static <T> void apply(Function<Case,Consumer<T>> f{extra}) {{
        Consumer<T> c = f.apply(new Case());
        if (c != null) c.accept(null);
    }}""", f'result = "start"; apply({arg} -> {body}{actual}); return result;'


def streams(r):
    source = r.choice(['Stream.of("a", "bb")', "Stream.of(1, 2)", "Stream.<String>empty()",
                       "Stream.empty()", 'Stream.of("s", 2)', "Stream.of(1L, 2.0)"])
    mapper = r.choice(["", ".map(Case::id)", ".map(Function.identity())", ".map(Object::toString)"])
    factory = r.choice(["ArrayList", "LinkedList", "HashSet", "LinkedHashSet"])
    collector = r.choice([f"Collectors.toCollection({factory}::new)", "Collectors.toList()",
                          "Collectors.toSet()", "Collectors.collectingAndThen(Collectors.toList(), List::copyOf)"])
    result = f"{source}{mapper}.collect({collector})"
    element = r.choice(["?", "? extends Number", "? super String", "String", "Integer", "Object"])
    target = r.choice(["Iterable", "Collection", "List", "Set", factory]) + f"<{element}>"
    expr = r.choice([result, f"id({result})", f"flag ? {result} : null"])
    return f"""
    static <T> T id(T t) {{ return t; }}
    static String pick(Object value) {{ return "Object"; }}
    static String pick({target} value) {{ return "{target}"; }}""", f"return pick({expr});"


# Keep the original rotation stable so that seeds and offsets remain reproducible.
GENERATORS = (calls, conditional, assignment, callback)
FAMILIES = {g.__name__: g for g in (*GENERATORS, streams)}


def generate(seed, index, family=None):
    generator = FAMILIES[family] if family else GENERATORS[index % len(GENERATORS)]
    methods, body = generator(random.Random(f"{seed}/{index}"))
    imports = "import java.util.*; import java.util.stream.*; " if generator is streams else ""
    return generator.__name__, f"""{imports}import java.util.function.*;
class Case {{
{methods}
    static String test(boolean flag) {{
        {body.strip()}
    }}
    public static void main(String[] args) {{
        System.out.println(test(true));
        System.out.println(test(false));
    }}
}}
"""


def jdk_command(jdk, name):
    # Keep JVM performance data warnings out of tool and program output.
    prefix = "" if name == "java" else "-J"
    return [jdk / "bin" / name, prefix + "-XX:-UsePerfData"]


def check(args, index):
    family, source = generate(args.seed, index, args.family)
    env = dict(os.environ, JAVA_HOME=str(args.jdk), RAVAC_JOBS="1")
    logs = {}
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "Case.java").write_text(source)

        def run(label, command):
            p = subprocess.run(command, cwd=root, env=env, timeout=args.timeout,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               text=True, errors="replace")
            logs[label] = dict(rc=p.returncode, stdout=p.stdout, stderr=p.stderr)
            return p

        def test():
            compilers = {"javac": jdk_command(args.jdk, "javac"), "ravac": [args.ravac]}
            codes = []
            for name, command in compilers.items():
                (root / name).mkdir()
                p = run(name, [*command, "-proc:none", "-classpath", name, "-d", name, "Case.java"])
                if p.returncode not in (0, 1):
                    return name + "-error"
                codes.append(p.returncode)
            if codes[0] != codes[1]:
                return "false-accept" if codes[0] else "false-reject"
            if codes[0]:
                return "rejected"
            results = []
            descriptors = []
            for name in compilers:
                p = run(name + "-run", [*jdk_command(args.jdk, "java"), "-Xverify:all", "-cp", name, "Case"])
                if p.returncode:
                    return name + "-runtime-error"
                results.append(p.stdout)
                if family in ("calls", "streams"):
                    p = run(name + "-bytecode", [*jdk_command(args.jdk, "javap"), "-c", "-p",
                                                "-classpath", name, "Case"])
                    matches = re.findall(r"// Method (?:Case\.)?pick:(\S+)", p.stdout)
                    if p.returncode or len(matches) != 1:
                        return name + "-bytecode-error"
                    descriptors.append(matches[0])
            if len(set(descriptors)) > 1:
                return "overload"
            return "ran" if results[0] == results[1] else "output"

        try:
            status = test()
        except subprocess.TimeoutExpired as e:
            status = "timeout"
            logs["timeout"] = str(e)
        if status not in ("ran", "rejected"):
            dest = args.output / f"{index}-{family}-{status}"
            dest.mkdir(parents=True, exist_ok=True)
            (dest / "Case.java").write_text(source)
            (dest / "results.json").write_text(json.dumps(logs, indent=2))
            print(dest, flush=True)
        return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jdk", type=Path, required=True)
    parser.add_argument("--ravac", type=Path, default=Path("target/release/ravac"))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--family", choices=FAMILIES, help="generate only this family of programs")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--offset", type=int, default=0)
    parser.add_argument("--cases", type=int, default=100)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--timeout", type=int, default=30)
    args = parser.parse_args()
    args.jdk = args.jdk.resolve()
    args.ravac = args.ravac.resolve()
    if min(args.cases, args.jobs, args.timeout) < 1 or args.offset < 0:
        parser.error("expected positive counts and a nonnegative offset")
    args.output.mkdir(parents=True, exist_ok=False)
    indices = range(args.offset, args.offset + args.cases)
    with ThreadPoolExecutor(args.jobs) as pool:
        counts = Counter(pool.map(lambda i: check(args, i), indices))
    summary = dict(options=vars(args), counts=counts, python=platform.python_version(),
                   jdk=subprocess.check_output([*jdk_command(args.jdk, "javac"), "-version"], text=True).strip(),
                   ravac_sha256=hashlib.sha256(args.ravac.read_bytes()).hexdigest())
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2, default=str))
    print(dict(counts))
    return int(counts["ran"] + counts["rejected"] != args.cases)


if __name__ == "__main__":
    raise SystemExit(main())
