#!/bin/bash
# Builds the C and C++ versions of the typed example and composes all combinations of languages.
# Called by `make typed-c`, needs wasi-sdk (WASI_SDK_PATH).
set -e
cd "$(dirname "$0")"
SDK=${WASI_SDK_PATH:-/opt/wasi-sdk}
# wasm32-wasip3 of wasi-sdk 35 uses cooperative threads, which Wasmtime 46 doesn't support yet
CLANG=$SDK/bin/wasm32-wasip2-clang
if [ ! -x "$CLANG" ]; then
    echo "$CLANG not found, please set WASI_SDK_PATH" >&2
    exit 1
fi
RUST=../target/wasm32-wasip3/debug
OUT=../target/wasi-sdk
WIT_BINDGEN=../../wit-bindgen/target/debug/wit-bindgen
(cd ../../wit-bindgen && cargo build --quiet)

# build <c|cpp> <app|filter>
build() {
    local lang=$1 world=$2 dir=$OUT/$1-$2 compiler=$CLANG flags=()
    rm -rf "$dir"
    mkdir -p "$dir"
    if [ "$lang" = cpp ]; then
        compiler=$CLANG++
        flags+=(-std=c++23 -fno-exceptions)
        # the class for the exported resource, the generator doesn't overwrite it
        [ "$world" = app ] || cp cpp/exports-*.h "$dir"
    fi
    [ "$world" = app ] || flags+=(-mexec-model=reactor)
    "$WIT_BINDGEN" "$lang" wit --world "$world" --shared-memory test:typed/analysis \
        --out-dir "$dir" >"$dir/generate.log" 2>&1 || { cat "$dir/generate.log" >&2; return 1; }
    "$compiler" "${flags[@]}" -g -Wall -Wextra -Werror -Wno-unused-parameter "-I$dir" \
        "$lang/$world.$lang" "$dir/$world.$lang" "$dir/${world}_component_type.o" \
        -o "$dir/$world.wasm"
}

jobs=()
for lang in c cpp; do
    for world in app filter; do
        build $lang $world &
        jobs+=($!)
    done
done
for job in "${jobs[@]}"; do wait "$job"; done

# the composition with Rust on both sides is typed.wasm
file() {
    case $1-$2 in
        rust-app) echo $RUST/typed-main.wasm ;;
        rust-filter) echo $RUST/filter.wasm ;;
        *) echo "$OUT/$1-$2/$2.wasm" ;;
    esac
}
for pair in rust-c rust-cpp c-rust c-c c-cpp cpp-rust cpp-c cpp-cpp; do
    log=$(wasm-tools compose --skip-validation -o $RUST/typed-$pair.wasm \
        "$(file ${pair%-*} app)" -d "$(file ${pair#*-} filter)" 2>&1) || { echo "$log" >&2; exit 1; }
done
