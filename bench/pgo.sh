#!/bin/sh
# Bygger target/pgo/release/ravac med profilstyrt optimalisering (PGO).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
checkout=$(cd "$1" && pwd)
shift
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
