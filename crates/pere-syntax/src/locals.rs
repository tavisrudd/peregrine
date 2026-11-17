//! What a mode tells the `xref-locals` resolver about its language: a locals
//! query in the tree-sitter convention (the capture names are listed in the
//! resolver, `src/xref/locals.rs` in the application) and which nodes bind
//! names. The grammar itself is the mode's outline grammar.

use std::sync::OnceLock;
use tree_sitter::{Language, Node, Query};

/// `(parent kind, field)` positions; the field `*` covers every child.
pub type Positions = &'static [(&'static str, &'static str)];

/// `LocalsGrammar` is the capability key of a mode's locals query
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for LocalsGrammar {
    type Value = Self;
}

/// What a mode tells the locals resolver about its language. The grammar
/// itself is the mode's outline grammar.
pub struct LocalsGrammar {
    /// The locals query, in the capture convention the resolver documents.
    query: &'static str,
    /// Node kinds that are a bound name inside a definition pattern, and
    /// that a reference resolved by scope has, such as `identifier`.
    binding_kinds: &'static [&'static str],
    /// Positions inside a definition pattern that bind nothing: a struct
    /// pattern's type, a default value, a match guard, an attribute's
    /// object.
    pattern_skips: Positions,
    /// Positions where a name is not resolved by scope: a field or
    /// attribute name, a path segment, a keyword argument's name.
    unscoped: Positions,
    compiled: OnceLock<Option<Query>>,
}

fn covers(positions: Positions, parent: Node<'_>, field: Option<&str>) -> bool {
    positions.iter().any(|(kind, excluded)| {
        *kind == parent.kind() && (*excluded == "*" || Some(*excluded) == field)
    })
}

impl LocalsGrammar {
    pub const fn new(
        query: &'static str,
        binding_kinds: &'static [&'static str],
        pattern_skips: Positions,
        unscoped: Positions,
    ) -> Self {
        Self {
            query,
            binding_kinds,
            pattern_skips,
            unscoped,
            compiled: OnceLock::new(),
        }
    }

    /// The locals query's source.
    pub fn query(&self) -> &'static str {
        self.query
    }

    /// The query compiled for `language`, built once per process; `None`
    /// when it does not compile, which a test rules out for every mode.
    pub fn compiled(&self, language: &Language) -> Option<&Query> {
        self.compiled
            .get_or_init(|| Query::new(language, self.query).ok())
            .as_ref()
    }

    pub fn binds(&self, node: Node<'_>) -> bool {
        self.binding_kinds.contains(&node.kind())
    }

    /// Whether `node` sits where a name means a binding or a reference
    /// resolved by scope, rather than a field, a type or a path segment.
    pub fn scoped_name(&self, node: Node<'_>) -> bool {
        if !self.binds(node) {
            return false;
        }
        let Some(parent) = node.parent() else {
            return true;
        };
        let mut cursor = parent.walk();
        let mut field = None;
        if cursor.goto_first_child() {
            loop {
                if cursor.node().id() == node.id() {
                    field = cursor.field_name();
                    break;
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        !covers(self.unscoped, parent, field)
    }

    /// Whether the child at `field` of `parent` sits inside a definition
    /// pattern where it binds nothing.
    pub fn skips_pattern(&self, parent: Node<'_>, field: Option<&str>) -> bool {
        covers(self.pattern_skips, parent, field)
    }
}
