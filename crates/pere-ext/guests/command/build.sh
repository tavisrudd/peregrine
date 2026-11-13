#!/usr/bin/env bash
# Build explicitly before host tests; never build a guest under a test lock.
set -euo pipefail
manifest=crates/pere-ext/guests/command/Cargo.toml
output_root=${CARGO_TARGET_DIR:-$(realpath target)/command-fixture}
wasm_root=$(nix build --no-link --print-out-paths nixpkgs#wasm-tools)
export PATH=$HOME/.cargo/bin:$PATH
scripts/guarded-cargo build --locked --manifest-path "$manifest" --target wasm32-unknown-unknown --release --target-dir "$output_root"
"$wasm_root/bin/wasm-tools" component new "$output_root/wasm32-unknown-unknown/release/pere_command_guest.wasm" -o "$output_root/command.component.wasm"
