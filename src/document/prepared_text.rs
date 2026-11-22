//! Canonical generic prepared text and its mode-produced facts.
use crate::document::actions::PreparedActions;
use crate::document::diagnostics::Diagnostics;
use crate::document::generated_records::Region;
use crate::document::index::DocumentFacts;
use crate::document::literals::{LiteralSpan, LiteralView, Literals};
use crate::document::origins::{Mapping, Origins};
use crate::faces::FaceId;
use crate::folds::StartupVisibility;
use crate::resource::SharedText;
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};
use std::ops::{Deref, Range};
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

/// Immutable appearance in prepared-text UTF-8 byte coordinates.
/// Styling is independent of source correspondence and navigation authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceFace {
    pub start: usize,
    pub end: usize,
    pub face: FaceId,
    pub background: Option<FaceId>,
}

/// A mode's projection of its text: the Org text the outline renderer
/// reads, and the spans of it that are literal.
#[derive(Clone)]
pub(crate) struct Projection<'a> {
    pub(crate) text: Cow<'a, str>,
    pub(crate) literals: Literals,
    pub(crate) origins: Option<Origins>,
    pub(crate) source_spans: Vec<(Range<usize>, Mapping)>,
    pub(crate) appearance: Vec<SourceFace>,
    pub(crate) actions: PreparedActions,
    /// Mode-produced anchor names and their one-based source lines.
    pub(crate) anchors: HashMap<Box<str>, usize, BuildHasherDefault<DefaultHasher>>,
}

impl<'a> Projection<'a> {
    /// Text that is its own projection, with no literal spans.
    pub(crate) fn plain(text: Cow<'a, str>) -> Self {
        Self {
            text,
            literals: Literals::default(),
            origins: None,
            source_spans: Vec::new(),
            appearance: Vec::new(),
            actions: Default::default(),
            anchors: Default::default(),
        }
    }

    /// The literal spans of the whole text.
    pub(crate) fn literal_view(&self) -> LiteralView<'_> {
        self.literals.view(0..self.text.len())
    }
}

impl Deref for Projection<'_> {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.text
    }
}

impl Projection<'static> {
    /// Owned `text` with its literal `spans`, as a generated buffer's text is
    /// made: already its mode's projection.
    pub(crate) fn generated(text: String, spans: Vec<LiteralSpan>) -> Self {
        Self {
            text: Cow::Owned(text),
            literals: Literals::new(spans),
            origins: None,
            source_spans: Vec::new(),
            appearance: Vec::new(),
            actions: Default::default(),
            anchors: Default::default(),
        }
    }
}
