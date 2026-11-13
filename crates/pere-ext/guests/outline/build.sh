#!/usr/bin/env bash
# Run from the repository root, before the viewer's explicit guest test gate.
# Build output follows CARGO_TARGET_DIR, or the worktree cache target symlink.
set -euo pipefail
manifest=crates/pere-ext/guests/outline/Cargo.toml
output_root=${CARGO_TARGET_DIR:-$(realpath target)/outline-fixture}
clang_root=$(nix build --no-link --print-out-paths nixpkgs#llvmPackages.clang-unwrapped)
llvm_root=$(nix build --no-link --print-out-paths nixpkgs#llvmPackages.bintools-unwrapped)
wasm_root=$(nix build --no-link --print-out-paths nixpkgs#wasm-tools)
export PATH=$HOME/.cargo/bin:$PATH
language=$(scripts/guarded-cargo metadata --locked --manifest-path "$manifest" --format-version 1 --filter-platform wasm32-unknown-unknown |
  python3 -c 'import json,sys,pathlib; m=json.load(sys.stdin); print(next(str(pathlib.Path(p["manifest_path"]).parent) for p in m["packages"] if p["name"]=="tree-sitter-language"))')
export CC_wasm32_unknown_unknown="$clang_root/bin/clang"
export AR_wasm32_unknown_unknown="$llvm_root/bin/llvm-ar"
export CFLAGS_wasm32_unknown_unknown="-O3 -I$language/wasm/include"
export PATH=$HOME/.cargo/bin:$PATH
scripts/guarded-cargo build --locked --manifest-path "$manifest" --target wasm32-unknown-unknown --release --target-dir "$output_root"
"$wasm_root/bin/wasm-tools" component new "$output_root/wasm32-unknown-unknown/release/pere_outline_guest.wasm" -o "$output_root/outline.component.wasm"
