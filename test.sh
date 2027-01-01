#!/bin/bash
# Runs all wasm examples in every mode of the host, called by `make test-wasm` which builds them.
# Checks that the mode doesn't change the output, and that the faults which a mode doesn't
# cover are really detected without it.
cd "$(dirname "$0")" || exit 1
RUNTIME=runtime/target/debug/runtime
EX=examples/target/wasm32-wasip3/debug
OUT=$(mktemp -d) || exit 1
trap 'rm -r "$OUT"' EXIT
STRICT="--detach=strict"
KEEP="--detach=keep"
ALTERNATE="--detach=alternate"
PROTECT="--lease=protect"

# run <name> <wasm file> <options>: leaves the exit code in $OUT/<name>.exit
run() {
    timeout 100 "$RUNTIME" $3 "$2" >"$OUT/$1.out" 2>"$OUT/$1.err"
    echo $? >"$OUT/$1.exit"
}

# passes <name> <wasm file> <options>...: exit code 0, and the same lines for all options.
# The order can differ between components, and some print to stderr.
passes() {
    local name=$1 file=$2 n=0 options
    shift 2
    # at the same time, because some examples mostly wait for a timer
    for options in "$@"; do
        run "$name.$n" "$file" "$options" &
        n=$((n + 1))
    done
    wait
    n=0
    for options in "$@"; do
        cat "$OUT/$name.$n.out" "$OUT/$name.$n.err" | sort >"$OUT/$name.$n.sorted"
        if [ "$(cat "$OUT/$name.$n.exit")" != 0 ]; then
            echo "FAILED  $name $options"
            head -n 8 "$OUT/$name.$n.err"
        elif [ ! -s "$OUT/$name.$n.sorted" ]; then
            echo "FAILED  $name $options: no output"
        elif ! cmp -s "$OUT/$name.0.sorted" "$OUT/$name.$n.sorted"; then
            echo "FAILED  $name $options: the output differs from $1"
        else
            echo "ok      $name $options"
        fi
        n=$((n + 1))
    done
}

# fails <name> <wasm file> <options> <expected message>
fails() {
    run "$1" "$2" "$3"
    if [ "$(cat "$OUT/$1.exit")" = 1 ] && grep -qF -- "$4" "$OUT/$1.err"; then
        echo "ok      $1 $3 (fails as expected)"
    else
        echo "FAILED  $1 $3: exit code $(cat "$OUT/$1.exit"), expected the error: $4"
        head -n 8 "$OUT/$1.err"
    fi
}

ALL=("$STRICT" "$KEEP" "$ALTERNATE" "$KEEP $PROTECT" "$ALTERNATE $PROTECT" "--read-limit=4")
SAFE=("$STRICT" "$STRICT $PROTECT" "$KEEP $PROTECT" "$ALTERNATE $PROTECT")
WITHDRAW="--read-limit=4 --withdraw-leases"
UNCHECKED="--check=off"
TRUST="--handover=trust"
LIMIT="--read-limit=2 --withdraw-leases"
CHANGED="published data has changed"
USED_UP="message 3: the subscriber used up the pool"
{
    passes minimal $EX/minimal.wasm "${ALL[@]}" "$WITHDRAW" &
    passes pub-sub pub-sub/target/wasm32-wasip3/debug/combined.wasm "${ALL[@]}" "$WITHDRAW" &
    passes complex $EX/complex.wasm "${ALL[@]}" "$WITHDRAW" &
    # without `--check` the readers check the contents, as they do for unchecked data
    passes typed $EX/typed.wasm "${ALL[@]}" "$WITHDRAW" "$UNCHECKED" "$TRUST" &
    passes topic $EX/topic.wasm "${ALL[@]}" "$UNCHECKED" &
    passes message $EX/message.wasm "${ALL[@]}" &
    # these two check that the owner waits for all leases
    passes partition $EX/partition.wasm "${ALL[@]}" &
    passes pool $EX/pool-composed.wasm "${ALL[@]}" &
    fails pool-withdraw $EX/pool-composed.wasm "--withdraw-leases" "allocated a buffer which is still in use" &
    # a producer of invalid data
    passes checked $EX/checked.wasm "${SAFE[@]}" &
    fails checked-keep $EX/checked.wasm "$KEEP" "unreachable" &
    # a producer which writes to published data
    passes boundary $EX/boundary.wasm "${SAFE[@]}" &
    fails boundary-keep $EX/boundary.wasm "$KEEP" "$CHANGED" &
    fails boundary-alternate $EX/boundary.wasm "$ALTERNATE" "$CHANGED" &
    fails boundary-trap-strict examples/target/trap/wasm32-wasip3/debug/boundary.wasm "$STRICT" "memory fault" &
    fails boundary-trap-keep examples/target/trap/wasm32-wasip3/debug/boundary.wasm "$KEEP $PROTECT" "memory fault" &
    # a block moves to a different component: the new owner doesn't see previous contents, and
    # the former one can't change it
    passes handover $EX/handover.wasm "${SAFE[@]}" &
    fails handover-trust $EX/handover.wasm "$TRUST" "the callee sees previous contents" &
    fails handover-keep $EX/handover.wasm "$KEEP" "the former owner has changed the contents" &
    fails handover-alternate $EX/handover.wasm "$ALTERNATE" "the former owner has changed the contents" &
    # a subscriber which keeps everything
    passes limit $EX/limit-composed.wasm "$STRICT $LIMIT" "$KEEP $LIMIT" "$ALTERNATE $LIMIT" "$KEEP $PROTECT $LIMIT" &
    fails limit-no-limit $EX/limit-composed.wasm "--withdraw-leases" "$USED_UP" &
    fails limit-no-withdraw $EX/limit-composed.wasm "--read-limit=2" "$USED_UP" &
    if node gcview/test.mjs >"$OUT/gcview.out" 2>&1; then
        echo "ok      gcview"
    else
        echo "FAILED  gcview"
        tail -n 8 "$OUT/gcview.out"
    fi &
    wait
    # C and C++, <caller>-<callee>: the same output as in Rust
    for pair in rust-c rust-cpp c-rust c-c c-cpp cpp-rust cpp-c cpp-cpp; do
        passes typed-$pair $EX/typed-$pair.wasm "${ALL[@]}" "$WITHDRAW" "$UNCHECKED" &
        # <subscriber>-<producer>
        passes topic-$pair $EX/topic-$pair.wasm "${ALL[@]}" "$UNCHECKED" &
    done
    wait
    for pair in rust-c rust-cpp c-rust c-c c-cpp cpp-rust cpp-c cpp-cpp; do
        if cmp -s "$OUT/typed.0.sorted" "$OUT/typed-$pair.0.sorted"; then
            echo "ok      typed-$pair same as Rust"
        else
            echo "FAILED  typed-$pair: the output differs from Rust"
        fi
    done
} >"$OUT/result"
grep '^ok' "$OUT/result" | sort
grep -v '^ok' "$OUT/result"
passed=$(grep -c '^ok' "$OUT/result")
failed=$(grep -c '^FAILED' "$OUT/result")
echo "$passed passed, $failed failed"
# also notice a check which didn't report anything
[ "$failed" = 0 ] && [ "$passed" = 211 ]
