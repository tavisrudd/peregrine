//! Mode-prepared document state, distinct from the window's rendering and point.
use crate::document::OutlineDocument;
use crate::mode::MajorMode;
use crate::tui::Mark;
use std::{path::PathBuf, sync::Arc};

pub(in crate::tui) struct DocumentInterpretation {
    pub(super) runtime: crate::mode::runtime::Runtime,
    pub(super) document: OutlineDocument,
    pub(super) resource: Arc<crate::resource::ResourceData>,
    /// The buffer's major mode, which prepared `source`.
    pub(super) major_mode: &'static MajorMode,
    pub(in crate::tui) path: PathBuf,
    pub(in crate::tui) path_label: String,
    pub(in crate::tui) modified_label: Option<String>,
    pub(in crate::tui) title: Option<String>,
    /// Whether the file asks for `core/survey-mode` when it opens.
    pub(in crate::tui) survey_on_open: bool,
    pub(in crate::tui) shared: Arc<super::shared::SharedDocumentState>,
    pub(in crate::tui) marks: super::super::mark_ring::MarkRing<Mark>,
}

impl DocumentInterpretation {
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
            && Arc::ptr_eq(&self.shared, &other.shared)
            && self.marks.shares_storage(&other.marks)
    }
}

impl crate::tui::buffer::ModeRuntimeOwner for DocumentInterpretation {
    fn mode_runtime(&self) -> &crate::mode::runtime::Runtime {
        self.runtime()
    }
}
