# wasm (component model, canonical ABI) is the default build,
# `make native` builds the optional symmetric ABI variant

RUNTIME := runtime/target/debug/runtime
# what the host does at detach: --detach=strict (default), keep or alternate, see DESIGN.md
DETACH :=
# --lease=protect removes writable mappings of published data, whatever DETACH says
LEASE :=
EX := examples/target/wasm32-wasip3/debug
EXR := examples/target/wasm32-wasip3/release
NATIVE := --no-default-features -F symmetric

.PHONY: all runtime minimal pub-sub complex partition boundary pool typed run-minimal run-pub-sub run-complex run-partition run-boundary run-pool run-typed bench native run-native clean

all: runtime minimal pub-sub complex partition boundary pool typed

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

# a faulty producer tries to change published data
boundary:
	cd examples && cargo build --target wasm32-wasip3 -p boundary

# a publisher recycling its buffers, composed with the pub-sub component
# (validation is skipped: it exports async wasi:cli/run)
pool: pub-sub
	cd examples && cargo build --target wasm32-wasip3 -p pool
	wasm-tools compose --skip-validation -o $(EX)/pool-composed.wasm $(EX)/pool.wasm -d pub-sub/target/wasm32-wasip3/debug/pub-sub.wasm

# lists and records in shared memory, using the shared_memory option of wit-bindgen
# (validation is skipped: main exports async wasi:cli/run)
typed:
	cd examples && cargo build --target wasm32-wasip3 -p typed-main -p typed-filter
	wasm-tools compose --skip-validation -o $(EX)/typed.wasm $(EX)/typed-main.wasm -d $(EX)/filter.wasm

run-minimal: runtime minimal
	$(RUNTIME) $(DETACH) $(LEASE) $(EX)/minimal.wasm

run-pub-sub: runtime pub-sub
	$(RUNTIME) $(DETACH) $(LEASE) pub-sub/target/wasm32-wasip3/debug/combined.wasm

run-complex: runtime complex
	$(RUNTIME) $(DETACH) $(LEASE) $(EX)/complex.wasm

run-partition: runtime partition
	$(RUNTIME) $(DETACH) $(LEASE) $(EX)/partition.wasm

run-boundary: runtime boundary
	$(RUNTIME) --detach=strict $(EX)/boundary.wasm
	$(RUNTIME) --detach=keep --lease=protect $(EX)/boundary.wasm
	$(RUNTIME) --detach=alternate --lease=protect $(EX)/boundary.wasm

run-pool: runtime pool
	$(RUNTIME) $(DETACH) $(LEASE) $(EX)/pool-composed.wasm

run-typed: runtime typed
	$(RUNTIME) $(DETACH) $(LEASE) $(EX)/typed.wasm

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
	cd examples && cargo build --target-dir target/native -p starter -p partition -p pool $(NATIVE)

run-native:
	cd pub-sub && cargo run --target-dir target/native -p subscriber $(NATIVE)
	cd examples && cargo run --target-dir target/native -p starter $(NATIVE)
	cd examples && cargo run --target-dir target/native -p partition $(NATIVE)
	cd examples && cargo run --target-dir target/native -p pool $(NATIVE)

clean:
	cd runtime && cargo clean
	cd pub-sub && cargo clean
	cd examples && cargo clean
