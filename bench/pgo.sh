#!/bin/sh
# Build target/pgo/release/ravac with profile-guided optimization.
# Each training module needs src/main/java and target/compile-cp.txt.
set -eu
if [ "$#" -lt 1 ]; then
    echo "Usage: $0 CHECKOUT [MODULE ...]" >&2
    exit 2
fi
root=$(cd "$(dirname "$0")/.." && pwd)
checkout=$(cd "$1" && pwd)
shift
[ $# -gt 0 ] || set -- .
work="$root/target/pgo"
profdata=$(xcrun -f llvm-profdata 2>/dev/null || command -v llvm-profdata)
rm -rf "$work/raw"
cd "$root"
RUSTFLAGS="-Cprofile-generate=$work/raw --cfg ravac_pgo" \
    cargo build --release --target-dir "$work/gen"
for module; do
    out=$(mktemp -d)
    (
        cd "$checkout/$module/src/main/java"
        find . -name '*.java' | sort > "$out/sources"
        RAVAC_JOBS=1 "$work/gen/release/ravac" -parameters \
            -cp "$(cat ../../../target/compile-cp.txt)" -d "$out/classes" "@$out/sources" \
            2> /dev/null
    )
    rm -rf "$out"
done
"$profdata" merge -o "$work/ravac.profdata" "$work/raw"
RUSTFLAGS="-Cprofile-use=$work/ravac.profdata" cargo build --release --target-dir "$work"
echo "$work/release/ravac"
