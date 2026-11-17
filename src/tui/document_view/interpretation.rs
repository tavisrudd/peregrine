//! Mode-prepared document state, distinct from the window's rendering and point.
use crate::document::OutlineDocument;
use crate::tui::Mark;
use pere_core::mode::MajorMode;
use std::{path::PathBuf, sync::Arc};

#[derive(Clone)]
pub(in crate::tui) struct DocumentInterpretation {
    pub(super) runtime: crate::mode::runtime::Runtime,
    pub(super) document: OutlineDocument,
    pub(super) resource: Arc<crate::resource::ResourceData>,
    /// The buffer's major mode, which prepared `source`.
    pub(super) major_mode: &'static MajorMode,
    pub(super) path: PathBuf,
    pub(super) path_label: String,
    pub(super) modified_label: Option<String>,
    pub(super) title: Option<String>,
    /// Whether the file asks for `core/survey-mode` when it opens.
    pub(super) survey_on_open: bool,
    /// The buffer-local minor modes the buffer offers and starts with.
    pub(super) buffer_modes: crate::tui::keymap::BufferModeDefaults,
    pub(super) shared: Arc<super::shared::SharedDocumentState>,
    pub(super) marks: super::super::mark_ring::MarkRing<Mark>,
    /// Immutable renders retained for this interpretation's windows.
    pub(in crate::tui) renders: Arc<crate::tui::entry_view::Retired<super::RenderCache>>,
}

impl DocumentInterpretation {
    /// The buffer-local ring; its own operations synchronize shared mark contents.
    pub(in crate::tui) fn marks(&self) -> &super::super::mark_ring::MarkRing<Mark> {
        &self.marks
    }

    /// Attach a window or stage to the same ring storage, not a mark snapshot.
    pub(in crate::tui) fn share_marks_from(&mut self, other: &Self) {
        self.marks = other.marks.clone();
    }

    /// Move a ring handle to a replacement view and leave a fresh empty ring.
    pub(in crate::tui) fn transfer_marks_from(&mut self, other: &mut Self) {
        self.marks = std::mem::take(&mut other.marks);
    }

    /// Install independently mapped marks on a fresh buffer authority.
    pub(in crate::tui) fn install_fresh_marks(&mut self, marks: Vec<Mark>) {
        self.marks = marks.into();
    }

    /// The canonical fold, drawer and fill-column state shared by this buffer.
    pub(in crate::tui) fn shared_state(&self) -> &super::shared::SharedDocumentState {
        &self.shared
    }

    /// Carry the exact shared state handle into another window projection.
    pub(super) fn share_state_from(&mut self, other: &Self) {
        self.shared = other.shared.clone();
    }

    /// Carry the retained renders into another window of the same preparation.
    pub(super) fn share_renders_from(&mut self, other: &Self) {
        if self.document.shares_prepared(&other.document) {
            self.renders = other.renders.clone();
        }
    }

    /// Whether two projections retain the same canonical fold authority.
    pub(in crate::tui) fn shares_state_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    pub(in crate::tui) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(in crate::tui) fn path_label(&self) -> &str {
        &self.path_label
    }

    pub(in crate::tui) fn modified_label(&self) -> Option<&str> {
        self.modified_label.as_deref()
    }

    pub(in crate::tui) fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub(in crate::tui) fn buffer_mode_defaults(&self) -> &crate::tui::keymap::BufferModeDefaults {
        &self.buffer_modes
    }

    pub(in crate::tui) fn survey_on_open(&self) -> bool {
        self.survey_on_open
    }

    pub(in crate::tui) fn set_title(&mut self, title: Option<String>) {
        self.title = title;
    }

    pub(in crate::tui) fn set_path_label(&mut self, label: String) {
        self.path_label = label;
    }

    #[cfg(test)]
    pub(in crate::tui) fn set_modified_label_for_test(&mut self, label: Option<String>) {
        self.modified_label = label;
    }

    /// The mode descriptor that prepared this buffer.
    pub(in crate::tui) fn major_mode(&self) -> &'static MajorMode {
        self.major_mode
    }

    /// Borrow the installed mode runtime without changing its shared owner.
    pub(in crate::tui) fn runtime(&self) -> &crate::mode::runtime::Runtime {
        &self.runtime
    }

    /// Carry the same shared runtime handle into an adopted window stage.
    pub(super) fn carry_runtime_from(&mut self, previous: &Self) {
        self.runtime = previous.runtime.clone();
    }

    #[cfg(test)]
    pub(in crate::tui) fn replace_runtime_for_test(
        &mut self,
        runtime: crate::mode::runtime::Runtime,
    ) {
        self.runtime = runtime;
    }

    /// The exact prepared document shared by this buffer's window projections.
    pub(in crate::tui) fn prepared_document(&self) -> &OutlineDocument {
        &self.document
    }

    /// The accepted resource handle, borrowed without changing its identity.
    pub(in crate::tui) fn resource(&self) -> &Arc<crate::resource::ResourceData> {
        &self.resource
    }

    #[cfg(test)]
    pub(in crate::tui) fn replace_prepared_document_for_test(&mut self, document: OutlineDocument) {
        self.document = document;
    }

    /// Same immutable snapshot and the actual shared buffer authorities.
    pub(in crate::tui) fn shares_authorities(&self, other: &Self) -> bool {
        std::ptr::eq(self.major_mode, other.major_mode)
            && Arc::ptr_eq(&self.resource, &other.resource)
            && self.document.shares_prepared(&other.document)
            && self.shares_state_with(other)
            && self.marks.shares_storage(&other.marks)
    }
}

impl crate::tui::buffer::ModeRuntimeOwner for DocumentInterpretation {
    fn mode_runtime(&self) -> &crate::mode::runtime::Runtime {
        self.runtime()
    }
}
