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


def module_case(r):
    """Only name a few inputs so compilation discovers sources across modules."""
    names = list("abcdef"[:r.randint(2, 6)])
    sources = {}
    inputs = []
    for i, name in enumerate(names):
        deps = names[max(0, i - r.randint(1, 3)):i]
        requires = " ".join(f"requires m.{dep};" for dep in deps)
        root = f"src/m.{name}"
        info = f"{root}/module-info.java"
        sources[info] = f"module m.{name} {{ {requires} exports {name}; }}\n"
        api = f"{root}/{name}/Api.java"
        value = f"{root}/{name}/Value.java"
        terms = [str(i + 1)]
        for dep in deps:
            method = r.choice(["get()", "supplier().getAsInt()", "V", f"id({i})"])
            terms.append(f"{dep}.Api.{method}")
        sources[value] = f"""package {name};
class Value {{
    static int get() {{ return {' + '.join(terms)}; }}
}}
"""
        sources[api] = f"""package {name};
public class Api {{
    public static final int V = {i + 1};
    public static int get() {{ return Value.get(); }}
    public static java.util.function.IntSupplier supplier() {{ return Api::get; }}
    public static <T> T id(T v) {{ return v; }}
    public static void main(String[] args) {{ System.out.println(get()); }}
}}
"""
        if name == names[-1]:
            inputs.append(api)
        else:
            inputs.extend(r.choice([[], [info], [value], [api, value]]))
    last = names[-1]
    return sources, inputs, f"m.{last}/{last}.Api"


def class_hashes(directory):
    return {str(p.relative_to(directory)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in directory.rglob("*.class")}


def jdk_command(jdk, name):
    # Keep JVM performance data warnings out of tool and program output.
    prefix = "" if name == "java" else "-J"
    return [jdk / "bin" / name, prefix + "-XX:-UsePerfData"]


def check(args, index):
    if args.family == "modules":
        family = "modules"
        sources, inputs, main_class = module_case(random.Random(f"{args.seed}/{index}"))
    else:
        family, source = generate(args.seed, index, args.family)
        sources, inputs, main_class = {"Case.java": source}, ["Case.java"], "Case"
    env = dict(os.environ, JAVA_HOME=str(args.jdk), RAVAC_JOBS="1")
    logs = {"inputs": inputs}
    if family == "modules":
        env["RAVAC_DEFER"] = "0"

    def write_sources(directory):
        for path, text in sources.items():
            file = directory / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(text)

    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        write_sources(root)

        def run(label, command, **options):
            p = subprocess.run(command, cwd=root, env={**env, **options}, timeout=args.timeout,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               text=True, errors="replace")
            logs[label] = dict(rc=p.returncode, stdout=p.stdout, stderr=p.stderr)
            return p

        def test():
            compilers = {"javac": jdk_command(args.jdk, "javac"), "ravac": [args.ravac]}
            codes = []
            for name, command in compilers.items():
                (root / name).mkdir()
                path = ["--module-source-path", "src"] if family == "modules" else ["-classpath", name]
                p = run(name, [*command, "-proc:none", *path, "-d", name, *inputs])
                if p.returncode not in (0, 1):
                    return name + "-error"
                codes.append(p.returncode)
            if codes[0] != codes[1]:
                return "false-accept" if codes[0] else "false-reject"
            if codes[0]:
                return "invalid-module-case" if family == "modules" else "rejected"
            if family == "modules":
                (root / "parallel").mkdir()
                p = run("parallel", [args.ravac, "-proc:none", "--module-source-path", "src",
                                     "-d", "parallel", *reversed(inputs)], RAVAC_JOBS="4", RAVAC_DEFER="1")
                if p.returncode:
                    return "parallel-error"
                hashes = {name: class_hashes(root / name) for name in (*compilers, "parallel")}
                logs["classes"] = hashes
                if hashes["ravac"] != hashes["parallel"]:
                    return "unstable"
                if hashes["javac"].keys() != hashes["ravac"].keys():
                    return "class-set"
            results = []
            descriptors = []
            for name in compilers:
                path = ["--module-path", name, "-m"] if family == "modules" else ["-cp", name]
                p = run(name + "-run", [*jdk_command(args.jdk, "java"), "-Xverify:all", *path, main_class])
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
            write_sources(dest)
            (dest / "results.json").write_text(json.dumps(logs, indent=2))
            print(dest, flush=True)
        return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jdk", type=Path, required=True)
    parser.add_argument("--ravac", type=Path, default=Path("target/release/ravac"))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--family", choices=(*FAMILIES, "modules"), help="generate only this family of programs")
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
