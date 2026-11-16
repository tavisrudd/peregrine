//! The mode interfaces that need nothing above the leaves: the element
//! kinds a document's lines have, a bundled grammar's descriptor, and the
//! small capability traits whose answers are plain values. A mode fills
//! them with stateless implementations; the viewer asks them.

/// The kind of element at a line of a document, as far as `org-cycle`
/// (`TAB`) asks Emacs's `org-element-at-point`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Element {
    /// A heading line.
    Heading,
    /// The first line of a plain list item.
    Item,
    /// The `#+begin_` line of a closed block (`#+begin_src` to
    /// `#+end_src`); its other lines are text, as `org-cycle` folds a
    /// block only from its first line.
    Block,
    /// The opening line of a drawer (`:PROPERTIES:`, `:LOGBOOK:`).
    Drawer,
    /// Anything else: paragraphs, tables, keywords, the rest of an item
    /// or a drawer.
    Text,
}

/// A tree-sitter grammar the host bundles, as a mode capability apart from
/// the mode's outline. Its name is its stable identity: an extension mode
/// names a bundled grammar by it, and two grammars with one name are the
/// same grammar. The `Language` answers the grammar's own questions: node
/// kind and field names by id and back (`node_kind_for_id`,
/// `node_kind_is_named`, `field_id_for_name`), and the grammar's version
/// (`metadata`) when its generated parser records one.
pub struct Grammar {
    /// The grammar's name, as its generated parser records it when it does.
    pub name: &'static str,
    language: fn() -> tree_sitter::Language,
}

impl Grammar {
    pub const fn new(name: &'static str, language: fn() -> tree_sitter::Language) -> Self {
        Self { name, language }
    }

    pub fn language(&self) -> tree_sitter::Language {
        (self.language)()
    }
}

impl PartialEq for Grammar {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for Grammar {}

/// Presentation questions for a mode's outline entries.
pub trait OutlinePresentation: Sync {
    fn front_matter_label(&self) -> &'static str {
        "Front Matter"
    }
}
/// The text boundary after which source links may be interpreted. Absence of
/// this capability preserves literal text and supplies no source-link targets.
pub trait CommentLinks: Sync {
    fn comment_start(&self, _text: &str) -> Option<usize> {
        None
    }
}

/// A mode's literal-line layout; movement operates on the resulting rows.
pub trait RowProjection: Sync {
    /// Whether ordinary buffers may override the session's wrapping default.
    /// Fixed generated layouts keep their own projection policy.
    fn configurable_wrap(&self) -> bool {
        false
    }
}
