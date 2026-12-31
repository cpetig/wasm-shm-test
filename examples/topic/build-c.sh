#!/bin/bash
# Builds the producer and the subscribers in C and C++, for wasm and with --native also natively
# (symmetric ABI), and connects all combinations of languages. Needs wasi-sdk (WASI_SDK_PATH), or
# clang with --native. Called by `make topic-c`. With --native this also runs them.
set -e
cd "$(dirname "$0")"
WIT_BINDGEN=../../wit-bindgen/target/debug/wit-bindgen
(cd ../../wit-bindgen && cargo build --quiet)
WARNINGS=(-Wall -Wextra -Werror -Wno-unused-parameter -Wno-unused-function)
RUST=../target/wasm32-wasip3/debug
# wait for all jobs, fail if one of them did
wait_all() {
    local job result=0
    for job in "$@"; do wait "$job" || result=1; done
    return $result
}

# generate <c|cpp> <consumer|sensor> <directory> <options>
generate() {
    local lang=$1 world=consumer dir=$3
    [ "$2" = consumer ] || world=producer-c
    shift 3
    rm -rf "$dir"
    mkdir -p "$dir"
    "$WIT_BINDGEN" "$lang" wit --world $world --shared-memory test:topic/sensor "$@" \
        --out-dir "$dir" >"$dir/generate.log" 2>&1 || { cat "$dir/generate.log" >&2; return 1; }
}

# wasm <c|cpp> <consumer|sensor>
wasm() {
    local lang=$1 part=$2 dir=../target/wasi-sdk/$1-$2 flags=() world=consumer
    local clang=${WASI_SDK_PATH:-/opt/wasi-sdk}/bin/wasm32-wasip3-clang
    generate "$lang" "$part" "$dir"
    [ "$lang" = c ] || { clang=$clang++; flags=(-std=c++23 -fno-exceptions); }
    [ "$part" = consumer ] || { world=producer_c; flags+=(-mexec-model=reactor); }
    "$clang" "${flags[@]}" -g "${WARNINGS[@]}" "-I$dir" "$lang/$part.$lang" \
        "$dir/$world.$lang" "$dir/${world}_component_type.o" -o "$dir/$part.wasm"
}

file() {
    case $1-$2 in
        rust-consumer) echo $RUST/topic-main.wasm ;;
        rust-sensor) echo $RUST/sensor.wasm ;;
        *) echo "../target/wasi-sdk/$1-$2/$2.wasm" ;;
    esac
}

# compose <consumer> <producer>, Rust on both sides is topic.wasm
compose() {
    local log both=../target/wasi-sdk/topic-$1-$2.wasm
    # the imports of main are still open: the producer, then the pub-sub component of both
    log=$(wasm-tools compose --skip-validation -o "$both" "$(file "$1" consumer)" \
        -d "$(file "$2" sensor)" 2>&1 && wasm-tools compose --skip-validation \
        -o "$RUST/topic-$1-$2.wasm" "$both" \
        -d ../../pub-sub/target/wasm32-wasip3/debug/pub-sub.wasm 2>&1) || { echo "$log" >&2; return 1; }
}

# cargo keeps the libraries in directories with a hash, use the ones built last
lib_dir() {
    local found
    found=$(find ../target/native/debug -name "$1" -printf '%T@ %h\n' | sort -rn | head -n 1 | cut -d' ' -f2-)
    [ -n "$found" ] || { echo "$1 not found, run \`make native\` before" >&2; return 1; }
    realpath "$found"
}

OUT=../target/native-c
SANITIZE=(-fsanitize=address,undefined -fno-sanitize-recover=undefined)
# native <c|cpp> <consumer|sensor> <directory> <options>
native() {
    local lang=$1 part=$2 dir=$3 compiler=("${NATIVE_CC:-clang}") extra=() link=() lib world=consumer
    local symmetric=../../wit-bindgen/crates/symmetric_executor
    local runtime=$symmetric/c-client
    shift 3
    generate "$lang" "$part" "$dir" --symmetric
    if [ "$lang" = cpp ]; then
        compiler=("${NATIVE_CXX:-clang++}" -std=c++23)
        runtime=$symmetric/cpp-client
    else
        extra=("$runtime/wit_async_support.c")
    fi
    for lib in pub_sub symmetric_stream symmetric_executor wasi_clocks_symmetric; do
        link+=("-L${LIBS[$lib]}" "-l$lib")
    done
    if [ "$part" = sensor ]; then
        world=producer_c
        # helper functions have the same names in consumer and producer
        link+=(-shared -fPIC -Wl,-Bsymbolic-functions -o "$dir/libsensor.so")
    else
        link=("-L${LIBS[sensor]}" -lsensor "${link[@]}" -o "$dir/consumer")
    fi
    "${compiler[@]}" -g "${WARNINGS[@]}" "$@" "-I$dir" "-I$runtime" "$lang/$part.$lang" \
        "$dir/$world.$lang" "$runtime/executor_import.$lang" "$runtime/module.$lang" "${extra[@]}" \
        "-Wl,-rpath-link=$LIB_PATH" "${link[@]}"
}

# run_native <consumer> <producer>: the library path selects the language of the producer
run_native() {
    local app=$OUT/$1-consumer/consumer producer=$OUT/$2-sensor log=$OUT/topic-$1-$2.log lines=3
    local ok="^ok: both"
    if [ "$1" = rust ]; then
        # the sanitizer would have to be loaded first
        app=../target/native/debug/topic-main producer=$OUT/$2-sensor-plain ok="^topic example passed" lines=4
    fi
    [ "$2" != rust ] || producer=${LIBS[sensor]}
    if LD_LIBRARY_PATH=$producer:$LIB_PATH timeout 60 "$app" >"$log" 2>&1 \
        && [ "$(grep -c '^left' "$log")" = $lines ] && grep -q "$ok" "$log"; then
        echo "ok      native topic-$1-$2"
    else
        echo "FAILED  native topic-$1-$2"
        grep -vE '^[0-9]+ Stream' "$log" | tail -n 30
        return 1
    fi
}

PAIRS=(rust-c rust-cpp c-rust c-c c-cpp cpp-rust cpp-c cpp-cpp)
jobs=()
if [ "$1" != --native ]; then
    for lang in c cpp; do
        for part in consumer sensor; do
            wasm $lang $part &
            jobs+=($!)
        done
    done
    wait_all "${jobs[@]}"
    for pair in "${PAIRS[@]}"; do compose "${pair%-*}" "${pair#*-}"; done
    exit
fi

declare -A LIBS
LIB_PATH=""
for lib in sensor pub_sub symmetric_stream symmetric_executor wasi_clocks_symmetric; do
    LIBS[$lib]=$(lib_dir lib$lib.so)
    # Rust's producer is selected by `run_native`
    [ $lib = sensor ] || LIB_PATH=$LIB_PATH:${LIBS[$lib]}
done
LIB_PATH=${LIB_PATH#:}
for lang in c cpp; do
    native $lang consumer $OUT/$lang-consumer "${SANITIZE[@]}" &
    jobs+=($!)
    native $lang sensor $OUT/$lang-sensor "${SANITIZE[@]}" &
    jobs+=($!)
    native $lang sensor $OUT/$lang-sensor-plain &
    jobs+=($!)
done
wait_all "${jobs[@]}"
jobs=()
for pair in "${PAIRS[@]}"; do
    run_native "${pair%-*}" "${pair#*-}" &
    jobs+=($!)
done
wait_all "${jobs[@]}"
