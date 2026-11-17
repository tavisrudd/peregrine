//! How the source view highlights a mode's text: the [`Highlight`]
//! capability and its stock values.

use crate::ts_highlight::TreeSitterColour;
use std::ops::Range;

/// `dyn Highlight` is the capability key of how the source view highlights a mode's text
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Highlight {
    type Value = Self;
}

/// How the source view's highlight worker treats a mode's text. bat picks
/// the syntax from the path unless the mode names one.
pub trait Highlight: Sync {
    /// Immutable source-line facts prepared on the syntax worker. Returning
    /// None abandons a partial plan when `cancelled()` returns true.
    fn embedded_regions(
        &self,
        _source: &[u8],
        _cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<Vec<EmbeddedRegion>> {
        Some(Vec::new())
    }

    /// Whether a file of at most 512 KiB gets the whole-file syntax pass.
    fn full_pass(&self) -> bool {
        false
    }

    /// Whether highlighted chunks also carry typed syntax rows.
    fn typed_rows(&self) -> bool {
        false
    }

    /// The bat syntax to use instead of the one bat picks from the path.
    fn syntax(&self) -> Option<&'static str> {
        None
    }

    /// A conservative grammar used only when filename and first-line detection
    /// find nothing. Specialized configuration mappings keep precedence.
    fn fallback_syntax(&self) -> Option<&'static str> {
        None
    }

    /// The grammar and generated highlight matcher that colour rows far
    /// below the exact parse from a window parse, instead of the syntax's
    /// approximate rows. None keeps the syntax's own approximate rows.
    fn tree_sitter(&self) -> Option<&'static TreeSitterColour> {
        None
    }
}

#[derive(Clone)]
pub struct EmbeddedRegion {
    pub lines: Range<usize>,
    pub indent: usize,
    pub syntax: Option<&'static str>,
}

/// The highlight of a mode that names nothing: bat picks the syntax.
pub struct DefaultHighlight;

impl Highlight for DefaultHighlight {}

/// A bat syntax named by the mode.
pub struct SyntaxHighlight(pub &'static str);

impl Highlight for SyntaxHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some(self.0)
    }
}

/// A bat syntax with the tree-sitter matcher that colours rows far below
/// the exact parse.
pub struct TreeHighlight {
    pub syntax: &'static str,
    pub full_pass: bool,
    pub typed_rows: bool,
    pub colour: &'static TreeSitterColour,
}

impl Highlight for TreeHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some(self.syntax)
    }
    fn full_pass(&self) -> bool {
        self.full_pass
    }
    fn typed_rows(&self) -> bool {
        self.typed_rows
    }
    fn tree_sitter(&self) -> Option<&'static TreeSitterColour> {
        Some(self.colour)
    }
}
