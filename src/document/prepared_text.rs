//! Canonical generic prepared text and its mode-produced facts.
use crate::document::actions::PreparedActions;
use crate::document::diagnostics::Diagnostics;
use crate::document::generated_records::Region;
use crate::document::index::DocumentFacts;
use crate::document::literals::Literals;
use crate::document::origins::Origins;
use crate::folds::StartupVisibility;
use crate::mode::SourceFace;
use crate::resource::SharedText;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};
use std::sync::{Arc, OnceLock};

pub(super) struct PreparedText {
    pub(super) anchors: HashMap<Box<str>, usize, BuildHasherDefault<DefaultHasher>>,
    pub(super) startup_visibility: OnceLock<StartupVisibility>,
    pub(super) diagnostics: Diagnostics,
    pub(super) appearance: Vec<SourceFace>,
    pub(super) actions: PreparedActions,
    pub(super) origins: Origins,
    pub(super) facts: Arc<OnceLock<Arc<DocumentFacts>>>,
    pub(super) text: SharedText,
    pub(super) literals: Literals,
    pub(super) body_len: usize,
    pub(super) fill_column: Option<usize>,
    pub(super) generated: Option<Region>,
}

impl PreparedText {
    pub(super) fn body(&self) -> &str {
        &self.text[..self.body_len]
    }
}
