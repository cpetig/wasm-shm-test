#!/bin/sh
# regenerate the checked in bindings (needs a built wit-bindgen CLI from the submodule),
# unused types: `returned` is only used by the shared_memory option of wit-bindgen,
# the bindgen! macro works equally well, these files just ease debugging
BINDGEN=../../../wit-bindgen/target/debug/wit-bindgen
(cd src; $BINDGEN rust ../../../wit -w client --generate-unused-types --format && mv client.rs client_wasm.rs)
(cd src; $BINDGEN rust ../../../wit -w client --generate-unused-types --symmetric --link-name pub_sub --format && mv client.rs client_symmetric.rs)
