//! Source interpretation facts and buffer-local folds and marks.
//! One service owns thread-affine syntax/checkpoints and outline readiness;
//! windows retain their independent demand and width-dependent projections.
use super::*;

#[derive(Clone)]
pub(in crate::tui) struct SourceInterpretation {
    pub(in crate::tui) diagnostics: crate::mode::runtime::Diagnostics,
    pub(in crate::tui) runtime: crate::mode::runtime::Runtime,
    /// Buffer-local wrapping override, shared by every window interpretation.
    pub(in crate::tui) line_wrap: crate::tui::line_wrap::Settings,
    pub(super) service: Arc<super::service::SourceService>,
    pub(super) projections:
        Arc<super::super::entry_view::Retired<super::projection::ProjectionCache>>,
    pub(in crate::tui) resource: Arc<crate::resource::ResourceData>,
    /// The buffer's major mode.
    pub(in crate::tui) major_mode: &'static MajorMode,
    pub(super) comment_link_syntax: Option<&'static dyn crate::mode::CommentLinks>,
    pub(super) path: PathBuf,
    pub(super) path_label: String,
    pub(super) modified_label: Option<String>,
    pub(in crate::tui) total: usize,
    pub(super) source: Arc<crate::resource::ResourceBytes>,
    /// Per-source-line identity proof for the common unchanged literal case.
    /// Zero is unknown, one is copied, and two is transformed.
    pub(super) search_identity: Arc<Vec<std::sync::atomic::AtomicU8>>,
    pub(super) line_starts: Arc<Vec<usize>>,
    pub(super) marks: super::super::mark_ring::MarkRing<SourceMark>,
    pub(super) outline: Arc<Vec<Symbol>>,
    pub(super) outline_parents: Arc<Vec<usize>>,
    pub(super) outline_at_line: Arc<Vec<usize>>,
    pub(super) visibility: Arc<super::visibility::SourceVisibility>,
}

impl SourceInterpretation {
    /// Whether source line `line` (1-based) can hold a comment link.
    pub(super) fn may_hold_link(&self, line: usize) -> bool {
        let Some(&start) = self.line_starts.get(line.saturating_sub(1)) else {
            return false;
        };
        let end = self
            .line_starts
            .get(line)
            .copied()
            .unwrap_or(self.source.len());
        super::may_hold_link(&self.source[start..end])
    }

    /// Resource/mode equality alone does not identify a retained interpretation.
    pub(in crate::tui) fn shares_authorities(&self, other: &Self) -> bool {
        std::ptr::eq(self.major_mode, other.major_mode)
            && Arc::ptr_eq(&self.resource, &other.resource)
            && Arc::ptr_eq(&self.service, &other.service)
            && Arc::ptr_eq(&self.projections, &other.projections)
            && Arc::ptr_eq(&self.visibility, &other.visibility)
            && self.marks.shares_storage(&other.marks)
            && self.line_wrap.shares_storage(&other.line_wrap)
    }
}

impl crate::tui::buffer::ModeRuntimeOwner for SourceInterpretation {
    fn mode_runtime(&self) -> &crate::mode::runtime::Runtime {
        &self.runtime
    }
}
