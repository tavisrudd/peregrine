//! Tree-sitter highlight matchers generated from highlight queries.
//!
//! A matcher finds the captures a language's highlight query makes of a
//! syntax tree without compiling the query at run time: its `visit` is
//! generated from the query (see the test-only `generator`) and dispatches on
//! node kind IDs through the grammar-agnostic [`runtime`]. A mode that
//! colours with one supplies a [`TreeSitterColour`] through
//! `Highlight::tree_sitter`; nothing here knows a language.

use std::ops::Range;

use tree_sitter::Node;

#[cfg(test)]
pub(crate) mod generator;
#[rustfmt::skip]
pub(crate) mod go;
// Written by the generator; `generated_matchers_are_fresh` checks each module.
#[rustfmt::skip]
pub(crate) mod python;
#[rustfmt::skip]
pub(crate) mod rust;
mod runtime;

pub(crate) use runtime::{Emit, Walk};

/// A generated matcher's entry: calls `emit` for every capture any pattern
/// makes of the visited node.
pub(crate) type Visit = for<'t> fn(&mut Walk<'t>, &mut Emit<'_, 't>);

/// What a mode colours its text with through tree-sitter: the grammar and
/// the matcher generated from its highlight query.
pub(crate) struct TreeSitterColour {
    pub(crate) grammar: &'static pere_core::mode::Grammar,
    pub(crate) visit: Visit,
    /// Capture names by capture index, numbered as `Query` numbers them.
    pub(crate) capture_names: &'static [&'static str],
}

impl TreeSitterColour {
    /// Every capture of the nodes under `root` that intersect `range` (byte
    /// offsets into `text`, the text `root` was parsed from), as (node,
    /// pattern index, capture index), parents before children.
    pub(crate) fn captures<'t>(
        &self,
        root: Node<'t>,
        text: &'t [u8],
        range: Range<usize>,
        emit: &mut Emit<'_, 't>,
    ) {
        runtime::run(root, text, range, self.visit, emit);
    }
}
