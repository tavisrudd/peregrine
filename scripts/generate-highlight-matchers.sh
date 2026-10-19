#!/usr/bin/env bash
# Regenerate the checked-in tree-sitter highlight matchers (src/ts_highlight/*.rs)
# from their highlight queries and the linked grammars.
#
# Usage: scripts/generate-highlight-matchers.sh
#
# Run it after a grammar crate upgrade or a change to a query (for example
# src/ts_highlight/rust.scm), when `generated_matchers_are_fresh` fails. The
# generator is the ignored test `generate_highlight_matchers` in
# src/ts_highlight/generator.rs; it refuses a query outside the supported
# subset and names the patterns. Cargo runs through scripts/guarded-cargo.
set -euo pipefail

cd "$(dirname "$0")/.."
OV_WRITE_MATCHERS=1 scripts/guarded-cargo test -p org-view --bin org-view \
  ts_highlight::generator::generate_highlight_matchers -- --ignored --exact
git status --short -- src/ts_highlight
