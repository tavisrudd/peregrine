//! Source interpretation facts and buffer-local folds and marks.
//! Window demand and thread-affine worker channels remain with SourceView.
use super::*;

pub(in crate::tui) struct SourceInterpretation {
    pub(in crate::tui) resource: Arc<crate::resource::ResourceData>,
    /// The buffer's major mode.
    pub(in crate::tui) major_mode: &'static MajorMode,
    pub(super) path: PathBuf,
    pub(super) path_label: String,
    pub(super) modified_label: Option<String>,
    pub(in crate::tui) total: usize,
    pub(super) source: Arc<crate::resource::ResourceBytes>,
    pub(super) line_starts: Arc<Vec<usize>>,
    pub(super) link_lines: HashSet<usize>,
    pub(super) marks: Vec<SourceMark>,
    pub(super) outline: Vec<Symbol>,
    pub(super) outline_parents: Vec<usize>,
    pub(super) outline_at_line: Vec<usize>,
    pub(super) folded: HashSet<usize>,
    pub(super) fold_markers: HashSet<usize>,
    pub(super) outline_generation: u64,
}
