#!/bin/sh
# Build target/pgo/release/ravac with profile-guided optimization.
# Without arguments, train on the open-source libraries in pgo-corpus.txt. Otherwise, each
# training module needs src/main/java and target/compile-cp.txt.
# --dist only writes target/pgo/ravac.profdata, for the build that dist runs next.
set -eu
usage() {
    echo "Usage: $0 [--dist] [CHECKOUT [MODULE ...]]" >&2
    exit 2
}
dist=
case "${1-}" in
    --dist) dist=1; shift ;;
    -*) usage ;;
esac
root=$(cd "$(dirname "$0")/.." && pwd)
work="$root/target/pgo"
# The version in rustup's llvm-tools component matches the compiler.
profdata=$(ls "$(rustc --print sysroot)"/lib/rustlib/*/bin/llvm-profdata 2>/dev/null ||
    xcrun -f llvm-profdata 2>/dev/null || command -v llvm-profdata) || {
    echo "$0: llvm-profdata not found, run: rustup component add llvm-tools" >&2
    exit 1
}
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

# compile SOURCE_DIR CLASSPATH [FLAG ...]
compile() (
    cd "$1"
    classpath=$2
    shift 2
    find . -name '*.java' ! -name module-info.java ! -path './META-INF/*' | sort > "$out/sources"
    if ! RAVAC_JOBS=1 "$trained" "$@" -cp "$classpath" -d "$out/classes" "@$out/sources" \
        2> "$out/log"; then
        tail -n 20 "$out/log" >&2
        echo "$0: training failed in $PWD" >&2
        exit 1
    fi
    rm -rf "$out/classes"
)

corpus() {
    jars="$work/corpus"
    mkdir -p "$jars"
    while read -r sum path; do
        jar="$jars/${path##*/}"
        [ -f "$jar" ] || curl --proto '=https' --retry 3 -sSfL -o "$jar" \
            "https://repo1.maven.org/maven2/$path"
        echo "$sum  $jar" | shasum -a 256 -c - > /dev/null || {
            rm -f "$jar"
            echo "$0: wrong checksum: $path" >&2
            exit 1
        }
    done < "$root/bench/pgo-corpus.txt"
    classpath=$(find "$jars" -name '*.jar' ! -name '*-sources.jar' | sort | paste -sd: -)
    for jar in "$jars"/*-sources.jar; do
        sources="$out/$(basename "$jar" -sources.jar)"
        mkdir "$sources"
        unzip -qo "$jar" -d "$sources"
        compile "$sources" "$classpath" --release 17 -proc:none
    done
}

cd "$root"
rm -rf "$work/raw"
flags="-Cprofile-generate=$work/raw --cfg ravac_pgo"
if [ -n "$dist" ]; then
    # Symbol names, which the profile refers to, depend on the profile and --target.
    host=$(rustc -vV | sed -n 's/^host: //p')
    RUSTFLAGS="$flags" cargo build --profile dist --target "$host" --target-dir "$work/gen"
    trained="$work/gen/$host/dist/ravac"
else
    RUSTFLAGS="$flags" cargo build --release --target-dir "$work/gen"
    trained="$work/gen/release/ravac"
fi
if [ $# -eq 0 ]; then
    corpus
else
    checkout=$(cd "$1" && pwd)
    shift
    [ $# -gt 0 ] || set -- .
    for module; do
        compile "$checkout/$module/src/main/java" \
            "$(cat "$checkout/$module/target/compile-cp.txt")" -parameters
    done
fi
"$profdata" merge -o "$work/ravac.profdata" "$work/raw"
[ -z "$dist" ] || exit 0
RUSTFLAGS="-Cprofile-use=$work/ravac.profdata" cargo build --release --target-dir "$work"
echo "$work/release/ravac"
