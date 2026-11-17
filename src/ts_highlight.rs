//! The checked-in tree-sitter highlight matchers, generated from the
//! languages' highlight queries by the test-only `generator`. Each is the
//! `visit` of a `pere_syntax::ts_highlight::TreeSitterColour`.

#[cfg(test)]
pub(crate) mod generator;
#[rustfmt::skip]
pub(crate) mod go;
// Written by the generator; `generated_matchers_are_fresh` checks each module.
#[rustfmt::skip]
pub(crate) mod python;
#[rustfmt::skip]
pub(crate) mod rust;

// The generated modules name the shared runtime as `super::runtime`.
use pere_syntax::ts_highlight::runtime;
