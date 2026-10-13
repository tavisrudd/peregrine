//! The published Lean 4 grammar, exposed without a second tree-sitter runtime.

use tree_sitter_language::LanguageFn;

extern "C" {
    fn tree_sitter_lean() -> *const ();
}

/// The pinned grammar's static language function.
pub const LANGUAGE: LanguageFn = unsafe { LanguageFn::from_raw(tree_sitter_lean) };

/// The node schema of the pinned generated grammar.
pub const NODE_TYPES: &str = include_str!("node-types.json");
