//! Source interpretation facts and buffer-local folds and marks.
//! One service owns thread-affine syntax/checkpoints and outline readiness;
//! windows retain their independent demand and width-dependent projections.
use super::*;
use crate::document::diagnostics::Diagnostics;
use crate::document::mode::runtime;
use crate::retirement::Retired;

#[derive(Clone)]
pub(in crate::tui) struct SourceInterpretation {
    pub(in crate::tui) diagnostics: Diagnostics,
    pub(in crate::tui) runtime: runtime::Runtime,
    /// Buffer-local wrapping override, shared by every window interpretation.
    pub(in crate::tui) line_wrap: crate::tui::line_wrap::Settings,
    pub(super) service: Arc<super::service::SourceService>,
    pub(super) projections: Arc<Retired<super::projection::ProjectionCache>>,
    /// The loaded resource. Set once in `SourceView::open_in_mode` and never
    /// reassigned: a reload capture reuses the old view's outline arrays as
    /// belonging to this resource (C649). Readers outside `source_view` use
    /// [`Self::resource`].
    pub(super) resource: Arc<crate::resource::ResourceData>,
    /// The buffer's major mode. Set once and never reassigned, for the same
    /// reason as `resource`; readers outside `source_view` use [`Self::major_mode`].
    pub(super) major_mode: &'static MajorMode,
    pub(super) comment_link_syntax: Option<&'static dyn pere_core::mode::CommentLinks>,
    pub(super) path: PathBuf,
    pub(super) path_label: String,
    pub(super) modified_label: Option<String>,
    pub(in crate::tui) total: usize,
    pub(super) source: Arc<crate::resource::ResourceBytes>,
    /// Per-source-line identity proof for the common unchanged literal case.
    /// Zero is unknown, one is copied, and two is transformed.
    pub(super) search_identity: Arc<Vec<std::sync::atomic::AtomicU8>>,
    pub(super) line_starts: Arc<Vec<usize>>,
    /// Neutral candidate bits, prepared once when comment-link syntax exists.
    pub(super) link_candidates: Arc<Vec<bool>>,
    pub(super) marks: super::super::mark_ring::MarkRing<Mark>,
    pub(super) outline: Arc<Vec<Symbol>>,
    pub(super) outline_parents: Arc<Vec<usize>>,
    pub(super) outline_at_line: Arc<Vec<usize>>,
    pub(super) visibility: Arc<SharedFoldState<SourceFoldKey>>,
}

impl SourceInterpretation {
    /// The loaded resource this interpretation was built from.
    pub(in crate::tui) fn resource(&self) -> &Arc<crate::resource::ResourceData> {
        &self.resource
    }

    /// The buffer's major mode.
    pub(in crate::tui) fn major_mode(&self) -> &'static MajorMode {
        self.major_mode
    }

    /// Whether source line `line` (1-based) can hold a comment link.
    pub(super) fn may_hold_link(&self, line: usize) -> bool {
        line.checked_sub(1)
            .and_then(|index| self.link_candidates.get(index))
            .copied()
            .unwrap_or(false)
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
    fn mode_runtime(&self) -> &runtime::Runtime {
        &self.runtime
    }
}
