#!/bin/bash
# Builds the subscribers in C and C++, for wasm and with --native also natively (symmetric ABI), and
# connects them to the producer in Rust. Needs wasi-sdk (WASI_SDK_PATH), or clang with --native.
# Called by `make topic-c`. With --native this also runs them.
set -e
cd "$(dirname "$0")"
WIT_BINDGEN=../../wit-bindgen/target/debug/wit-bindgen
(cd ../../wit-bindgen && cargo build --quiet)
WARNINGS=(-Wall -Wextra -Werror -Wno-unused-parameter -Wno-unused-function)

# generate <c|cpp> <directory> <options>
generate() {
    local lang=$1 dir=$2
    shift 2
    rm -rf "$dir"
    mkdir -p "$dir"
    "$WIT_BINDGEN" "$lang" wit --world consumer --shared-memory test:topic/sensor "$@" \
        --out-dir "$dir" >"$dir/generate.log" 2>&1 || { cat "$dir/generate.log" >&2; return 1; }
}

wasm() {
    local lang=$1 dir=../target/wasi-sdk/$1-consumer rust=../target/wasm32-wasip3/debug flags=()
    local clang=${WASI_SDK_PATH:-/opt/wasi-sdk}/bin/wasm32-wasip3-clang
    generate "$lang" "$dir"
    [ "$lang" = c ] || { clang=$clang++; flags=(-std=c++23 -fno-exceptions); }
    "$clang" "${flags[@]}" -g "${WARNINGS[@]}" "-I$dir" "$lang/consumer.$lang" \
        "$dir/consumer.$lang" "$dir/consumer_component_type.o" -o "$dir/consumer.wasm"
    # the imports of main are still open: the producer, then the pub-sub component of both
    local log
    log=$(wasm-tools compose --skip-validation -o "$dir/with-sensor.wasm" "$dir/consumer.wasm" \
        -d $rust/sensor.wasm 2>&1 && wasm-tools compose --skip-validation \
        -o "$rust/topic-$lang.wasm" "$dir/with-sensor.wasm" \
        -d ../../pub-sub/target/wasm32-wasip3/debug/pub-sub.wasm 2>&1) || { echo "$log" >&2; return 1; }
}

# cargo keeps the libraries in directories with a hash, use the ones built last
lib_dir() {
    local found
    found=$(find ../target/native/debug -name "$1" -printf '%T@ %h\n' | sort -rn | head -n 1 | cut -d' ' -f2-)
    [ -n "$found" ] || { echo "$1 not found, run \`make native\` before" >&2; return 1; }
    realpath "$found"
}

native() {
    local lang=$1 dir=../target/native-c/$1-consumer compiler=("${NATIVE_CC:-clang}") extra=()
    local symmetric=../../wit-bindgen/crates/symmetric_executor runtime path="" link=() lib
    runtime=$symmetric/c-client
    generate "$lang" "$dir" --symmetric
    if [ "$lang" = cpp ]; then
        compiler=("${NATIVE_CXX:-clang++}" -std=c++23)
        runtime=$symmetric/cpp-client
    else
        extra=("$runtime/wit_async_support.c")
    fi
    for lib in sensor pub_sub symmetric_stream symmetric_executor; do
        lib_path=$(lib_dir lib$lib.so)
        link+=("-L$lib_path" "-l$lib")
        path=$path:$lib_path
    done
    lib_path=$(lib_dir libwasi_clocks_symmetric.so)
    path=$path:$lib_path
    "${compiler[@]}" -g -fsanitize=address,undefined -fno-sanitize-recover=undefined "${WARNINGS[@]}" \
        "-I$dir" "-I$runtime" "$lang/consumer.$lang" "$dir/consumer.$lang" \
        "$runtime/executor_import.$lang" "$runtime/module.$lang" "${extra[@]}" "${link[@]}" \
        "-Wl,-rpath-link=$path" -o "$dir/consumer"
    if LD_LIBRARY_PATH=$path timeout 60 "$dir/consumer" >"$dir/log" 2>&1 \
        && [ "$(grep -c '^left' "$dir/log")" = 3 ] && grep -q '^ok: both' "$dir/log"; then
        echo "ok      native topic-$lang"
    else
        echo "FAILED  native topic-$lang"
        grep -vE '^[0-9]+ Stream' "$dir/log" | tail -n 30
        return 1
    fi
}

target=wasm
[ "$1" != --native ] || target=native
$target c &
job=$!
$target cpp
wait $job
