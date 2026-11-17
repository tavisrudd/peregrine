//! The checked-in tree-sitter highlight matchers, generated from the
//! languages' highlight queries by the application's test-only generator
//! (`scripts/generate-highlight-matchers.sh`). Each is the `visit` of a
//! `pere_syntax::ts_highlight::TreeSitterColour` in [`crate::modes`].

#[rustfmt::skip]
pub mod go;
// Written by the generator; `generated_matchers_are_fresh` checks each module.
#[rustfmt::skip]
pub mod python;
#[rustfmt::skip]
pub mod rust;

// The generated modules name the shared runtime as `super::runtime`.
use pere_syntax::ts_highlight::runtime;
