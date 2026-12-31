# wasm (component model, canonical ABI) is the default build,
# `make native` builds the optional symmetric ABI variant

RUNTIME := runtime/target/debug/runtime
# what the host does at detach: --detach=strict (default), keep or alternate, see DESIGN.md
DETACH :=
# --read-limit=N: how many blocks each component can attach for reading at the same time
LIMIT :=
# --lease=protect removes writable mappings of published data, whatever DETACH says
LEASE :=
EX := examples/target/wasm32-wasip3/debug
EXR := examples/target/wasm32-wasip3/release
NATIVE := --no-default-features -F symmetric

.PHONY: all runtime minimal pub-sub complex partition checked boundary pool limit typed typed-c topic topic-c run-minimal run-pub-sub run-complex run-partition run-checked run-boundary run-pool run-limit run-typed run-typed-c run-topic run-topic-c bench native run-native test test-wasm test-native test-typed-native clean

all: runtime minimal pub-sub complex partition checked boundary pool limit typed topic

runtime:
	cd runtime && cargo build

minimal:
	cd examples && cargo build --target wasm32-wasip3 -p main -p implementation
	wasm-tools compose -o $(EX)/minimal.wasm $(EX)/main.wasm -d $(EX)/implementation.wasm

pub-sub:
	pub-sub/build-wasm.sh

complex: pub-sub
	examples/complex/build-wasm.sh

# the unused pub-sub import of wasm-shm is dropped by the linker, no composition needed
partition:
	cd examples && cargo build --target wasm32-wasip3 -p partition

# a faulty producer can't publish invalid data, the host checks it
checked:
	cd examples && cargo build --target wasm32-wasip3 -p checked

# a faulty producer tries to change published data
boundary:
	cd examples && cargo build --target wasm32-wasip3 -p boundary

# a publisher recycling its buffers, composed with the pub-sub component
# (validation is skipped: it exports async wasi:cli/run)
pool: pub-sub
	cd examples && cargo build --target wasm32-wasip3 -p pool
	wasm-tools compose --skip-validation -o $(EX)/pool-composed.wasm $(EX)/pool.wasm -d pub-sub/target/wasm32-wasip3/debug/pub-sub.wasm

# a slow subscriber which isn't allowed to use up the pool
limit: pub-sub
	cd examples && cargo build --target wasm32-wasip3 -p limit
	wasm-tools compose --skip-validation -o $(EX)/limit-composed.wasm $(EX)/limit.wasm -d pub-sub/target/wasm32-wasip3/debug/pub-sub.wasm

# lists and records in shared memory, using the shared_memory option of wit-bindgen
# (validation is skipped: main exports async wasi:cli/run)
typed:
	cd examples && cargo build --target wasm32-wasip3 -p typed-main -p typed-filter
	# wasm-tools compose doesn't connect functions which aren't part of an interface
	wac plug -o $(EX)/typed.wasm $(EX)/typed-main.wasm --plug $(EX)/filter.wasm

# the same in C and C++, in all combinations with Rust: needs wasi-sdk (WASI_SDK_PATH)
typed-c: typed
	examples/typed/build-c.sh

# publish and subscribe with types defined in WIT: main, the producer and the pub-sub component
topic: pub-sub
	cd examples && cargo build --target wasm32-wasip3 -p topic-main -p topic-sensor
	wasm-tools compose --skip-validation -o $(EX)/topic-main-sensor.wasm $(EX)/topic-main.wasm -d $(EX)/sensor.wasm
	wasm-tools compose --skip-validation -o $(EX)/topic.wasm $(EX)/topic-main-sensor.wasm -d pub-sub/target/wasm32-wasip3/debug/pub-sub.wasm

# producer and subscribers in C and C++: needs wasi-sdk (WASI_SDK_PATH)
topic-c: topic
	examples/topic/build-c.sh

run-minimal: runtime minimal
	$(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) $(EX)/minimal.wasm

run-pub-sub: runtime pub-sub
	$(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) pub-sub/target/wasm32-wasip3/debug/combined.wasm

run-complex: runtime complex
	$(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) $(EX)/complex.wasm

run-partition: runtime partition
	$(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) $(EX)/partition.wasm

run-checked: runtime checked
	$(RUNTIME) --detach=strict $(EX)/checked.wasm
	$(RUNTIME) --detach=keep --lease=protect $(EX)/checked.wasm

run-boundary: runtime boundary
	$(RUNTIME) --detach=strict $(EX)/boundary.wasm
	$(RUNTIME) --detach=keep --lease=protect $(EX)/boundary.wasm
	$(RUNTIME) --detach=alternate --lease=protect $(EX)/boundary.wasm

run-pool: runtime pool
	$(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) $(EX)/pool-composed.wasm

run-limit: runtime limit
	$(RUNTIME) $(DETACH) $(LEASE) --read-limit=2 --withdraw-leases $(EX)/limit-composed.wasm

run-typed: runtime typed
	$(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) $(EX)/typed.wasm

run-topic: runtime topic
	$(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) $(EX)/topic.wasm

# <subscriber>-<producer>
run-topic-c: runtime topic-c
	for pair in cpp-c c-cpp; do $(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) $(EX)/topic-$$pair.wasm || exit 1; done

# <caller>-<callee>
run-typed-c: runtime typed-c
	for pair in cpp-c c-cpp; do $(RUNTIME) $(DETACH) $(LEASE) $(LIMIT) $(EX)/typed-$$pair.wasm || exit 1; done

# compares attaching, reading and the copying ABI for both ways to detach (optimized build)
bench:
	cd runtime && cargo build --release
	cd examples && cargo build --release --target wasm32-wasip3 -p bench-main -p bench-callee
	wasm-tools compose --skip-validation -o $(EXR)/bench.wasm $(EXR)/bench-main.wasm -d $(EXR)/callee.wasm
	runtime/target/release/runtime --detach=strict $(EXR)/bench.wasm
	runtime/target/release/runtime --detach=keep $(EXR)/bench.wasm
	runtime/target/release/runtime --detach=keep --lease=protect $(EXR)/bench.wasm

# native build option: shared libraries using the symmetric ABI, no wasm runtime involved
native:
	cd pub-sub && cargo build --target-dir target/native --workspace $(NATIVE)
	cd examples && cargo build --target-dir target/native -p starter -p partition -p checked -p pool -p typed-filter -p typed-main -p topic-sensor -p topic-main $(NATIVE)

run-native:
	cd pub-sub && cargo run --target-dir target/native -p subscriber $(NATIVE)
	cd examples && cargo run --target-dir target/native -p starter $(NATIVE)
	cd examples && cargo run --target-dir target/native -p partition $(NATIVE)
	cd examples && cargo run --target-dir target/native -p checked $(NATIVE)
	cd examples && cargo run --target-dir target/native -p pool $(NATIVE)
	cd examples && cargo run --target-dir target/native -p typed-main $(NATIVE)
	cd examples && cargo run --target-dir target/native -p topic-main $(NATIVE)

# Rust, C++ and C in all combinations, without and with sanitizers (needs clang)
test-typed-native: native
	examples/typed/test-native.sh
	examples/typed/test-native.sh --sanitize
	examples/topic/build-c.sh --native

# all examples in all modes of the host (needs wasi-sdk), natively (needs clang), and gcview (needs Node 22+)
test: test-wasm test-native

test-wasm: all typed-c topic-c
	cd examples && cargo build --target wasm32-wasip3 -p boundary --features trap --target-dir target/trap
	./test.sh

test-native: native
	$(MAKE) run-native
	$(MAKE) test-typed-native

clean:
	cd runtime && cargo clean
	cd pub-sub && cargo clean
	cd examples && cargo clean
