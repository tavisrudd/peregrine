//! Mode-prepared document state, distinct from the window's rendering and point.
use super::*;

pub(in crate::tui) struct DocumentInterpretation {
    pub(in crate::tui) resource: Arc<crate::resource::ResourceData>,
    pub(in crate::tui) source: crate::resource::SharedText,
    /// The spans of `source` its projection marked literal.
    pub(in crate::tui) literals: crate::document::Literals,
    pub(in crate::tui) source_byte_base: usize,
    pub(in crate::tui) facts: Arc<crate::document::DocumentFacts>,
    /// The buffer's major mode, which prepared `source`.
    pub(in crate::tui) major_mode: &'static MajorMode,
    pub(in crate::tui) path: PathBuf,
    pub(in crate::tui) path_label: String,
    pub(in crate::tui) modified_label: Option<String>,
    pub(in crate::tui) title: Option<String>,
    pub(in crate::tui) folded: Folds,
    pub(in crate::tui) outline: Vec<OutlineItem>,
    pub(in crate::tui) marks: Vec<Mark>,
    pub(in crate::tui) source_line_base: usize,
    pub(in crate::tui) total_source_lines: usize,
    pub(in crate::tui) show_drawers: bool,
    pub(in crate::tui) outline_generation: u64,
}

impl std::ops::Deref for DocumentInterpretation {
    type Target = crate::document::DocumentFacts;
    fn deref(&self) -> &Self::Target {
        &self.facts
    }
}
