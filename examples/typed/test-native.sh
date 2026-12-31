#!/bin/bash
# Builds the C and C++ versions of the typed example natively (symmetric ABI, no wasm involved) and
# runs all combinations of languages. Called by `make test-native`, needs clang.
#
# With --sanitize the C and C++ parts check for invalid accesses, undefined behavior and leaks
# (including the blocks, which are allocated by libpub_sub.so). Rust can't be the caller then, as the
# sanitizer has to be loaded first.
#
# The callee is always a library named libfilter.so, so the library path selects its language.
set -e
cd "$(dirname "$0")"
OUT=../target/native-c
CALLERS=(rust c cpp)
FLAGS=(-g -fPIC)
if [ "$1" = --sanitize ]; then
    OUT=../target/native-c-sanitize
    CALLERS=(c cpp)
    FLAGS+=(-fsanitize=address,undefined -fno-sanitize-recover=undefined)
fi
DEBUG=../target/native/debug
SYMMETRIC=../../wit-bindgen/crates/symmetric_executor
WIT_BINDGEN=../../wit-bindgen/target/debug/wit-bindgen
CC=${NATIVE_CC:-clang}
CXX=${NATIVE_CXX:-clang++}
WARNINGS=(-Wall -Wextra -Werror -Wno-unused-parameter -Wno-unused-function)
(cd ../../wit-bindgen && cargo build --quiet)

# cargo keeps the libraries in directories with a hash, use the ones built last
lib_dir() {
    local found
    found=$(find $DEBUG -name "$1" -printf '%T@ %h\n' | sort -rn | head -n 1 | cut -d' ' -f2-)
    [ -n "$found" ] || { echo "$1 not found, run \`make native\` before" >&2; return 1; }
    realpath "$found"
}
PUB_SUB=$(lib_dir libpub_sub.so)
EXECUTOR=$(lib_dir libsymmetric_executor.so)
STREAM=$(lib_dir libsymmetric_stream.so)
FILTER=$(lib_dir libfilter.so)

# build <c|cpp> <app|filter>
build() {
    local lang=$1 world=$2 dir=$OUT/$1-$2 compiler=("$CC") runtime=$SYMMETRIC/c-client extra=() link=()
    rm -rf "$dir"
    mkdir -p "$dir"
    if [ "$lang" = cpp ]; then
        compiler=("$CXX" -std=c++23)
        runtime=$SYMMETRIC/cpp-client
        # the class for the exported resource, the generator doesn't overwrite it
        [ "$world" = app ] || cp cpp/exports-*.h "$dir"
    else
        extra=("$runtime/wit_async_support.c")
    fi
    "$WIT_BINDGEN" "$lang" wit --world "$world" --shared-memory 'test:typed/analysis,$root' --symmetric \
        --out-dir "$dir" >"$dir/generate.log" 2>&1 || { cat "$dir/generate.log" >&2; return 1; }
    if [ "$world" = filter ]; then
        # helper functions have the same names in caller and callee
        link=(-shared -Wl,-Bsymbolic-functions -o "$dir/libfilter.so")
    else
        link=("-L$FILTER" -lfilter -o "$dir/app")
    fi
    "${compiler[@]}" "${FLAGS[@]}" "${WARNINGS[@]}" "-I$dir" "-I$runtime" \
        "$lang/$world.$lang" "$dir/$world.$lang" \
        "$runtime/executor_import.$lang" "$runtime/module.$lang" "${extra[@]}" \
        "-L$PUB_SUB" -lpub_sub "-L$STREAM" -lsymmetric_stream "-L$EXECUTOR" -lsymmetric_executor \
        "${link[@]}"
}

jobs=()
for lang in c cpp; do
    for world in app filter; do
        build $lang $world &
        jobs+=($!)
    done
done
for job in "${jobs[@]}"; do wait "$job"; done

app() { [ "$1" = rust ] && echo $DEBUG/typed-main || echo "$OUT/$1-app/app"; }
filter() { [ "$1" = rust ] && echo "$FILTER" || echo "$OUT/$1-filter"; }
run() {
    LD_LIBRARY_PATH=$(filter "$2"):$PUB_SUB:$STREAM:$EXECUTOR timeout 60 "$(app "$1")"
}
# the stream library reports each operation on stdout by default
without_trace() { grep -vE '^[0-9]+ Stream' "$1"; }
# Rust on both sides
run rust rust >"$OUT/rust.log"
without_trace "$OUT/rust.log" >"$OUT/expected.log"
result=0
for caller in "${CALLERS[@]}"; do
    for callee in rust c cpp; do
        name="native typed-$caller-$callee $1"
        log=$OUT/$caller-$callee.log
        status=0
        run $caller $callee >"$log" 2>"$log.err" || status=$?
        if [ $status = 0 ] && cmp -s "$OUT/expected.log" <(without_trace "$log"); then
            echo "ok      $name"
        else
            echo "FAILED  $name (exit code $status)"
            tail -n 8 "$log" "$log.err"
            result=1
        fi
    done
done
exit $result
