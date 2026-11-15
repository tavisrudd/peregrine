#!/usr/bin/env bash
# darwin-check.sh — compile-check the pere binary for Apple Silicon macOS from
# a Linux host.
#
# Usage: scripts/darwin-check.sh [check|clippy|codegen]...   (default: all)
#
# Covers: `cargo check`, `cargo clippy -- -D warnings` and full code
# generation (which assembles the inline assembly) of the `pere` binary for
# aarch64-apple-darwin, including the Apple-only code (the WFE/WFET wait in
# crates/pere-runtime/src/wake/darwin.rs). Does not cover: linking (there is
# no Apple linker or SDK here), running anything, or the test targets, which use Linux-only helpers
# and do not build for Darwin.
#
# The C dependencies' build scripts (tree-sitter grammars, oniguruma, mimalloc)
# need a C compiler for the target: zig cc stands in for Apple's, through
# scripts/darwin-cc, which drops the Apple driver flags zig rejects, and zig ar
# through scripts/darwin-ar. zig comes
# from nixpkgs when it is not already on PATH. Cargo runs through
# scripts/guarded-cargo (the host-wide build lock).

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if ! command -v zig >/dev/null; then
  exec nix shell nixpkgs#zig --command "$0" "$@"
fi
rustup target list --installed | grep -qx aarch64-apple-darwin ||
  { echo "darwin-check: rustup target aarch64-apple-darwin is not installed" >&2; exit 2; }

export CC_aarch64_apple_darwin="$root/scripts/darwin-cc"
export CXX_aarch64_apple_darwin="$root/scripts/darwin-cc"
export AR_aarch64_apple_darwin="$root/scripts/darwin-ar"

cd "$root"
steps=("$@")
[[ ${#steps[@]} -gt 0 ]] || steps=(check clippy codegen)
for step in "${steps[@]}"; do
  case "$step" in
    check) scripts/guarded-cargo check --target aarch64-apple-darwin --bin pere ;;
    clippy) scripts/guarded-cargo clippy --target aarch64-apple-darwin --bin pere -- -D warnings ;;
    # Full code generation, so the inline assembly is assembled; `true`
    # stands in for the Apple linker and no executable is written.
    codegen) scripts/guarded-cargo rustc --target aarch64-apple-darwin --bin pere -- -C linker=true ;;
    *) echo "darwin-check: unknown step $step (check, clippy or codegen)" >&2; exit 2 ;;
  esac
done
