//! Mode-prepared document state, distinct from the window's rendering and point.
use super::*;

pub(in crate::tui) struct DocumentInterpretation {
    pub(in crate::tui) document: OutlineDocument,
    pub(in crate::tui) resource: Arc<crate::resource::ResourceData>,
    /// The buffer's major mode, which prepared `source`.
    pub(in crate::tui) major_mode: &'static MajorMode,
    pub(in crate::tui) path: PathBuf,
    pub(in crate::tui) path_label: String,
    pub(in crate::tui) modified_label: Option<String>,
    pub(in crate::tui) title: Option<String>,
    pub(in crate::tui) shared: Arc<super::shared::SharedDocumentState>,
    pub(in crate::tui) marks: Vec<Mark>,
}
