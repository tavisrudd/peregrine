//! Canonical generic prepared text and its mode-produced facts.
use crate::document::actions::PreparedActions;
use crate::document::diagnostics::Diagnostics;
use crate::document::generated_records::Region;
use crate::document::index::DocumentFacts;
use crate::document::literals::{LiteralSpan, LiteralView, Literals};
use crate::document::origins::{Mapping, Origins};
use crate::faces::FaceId;
use crate::folds::StartupVisibility;
use crate::position::{Affinity, Origin};
use crate::resource::{ResourceData, SharedText};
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
    pub(super) body: Range<usize>,
    pub(super) fill_column: Option<usize>,
    pub(super) generated: Option<Region>,
}

impl PreparedText {
    pub(super) fn body(&self) -> &str {
        &self.text[self.body.clone()]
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

/// Opaque canonical preparation identity. Its owner stays alive while positions
/// or maps refer to it; sections share it even when their local facts differ.
#[derive(Clone)]
pub(crate) struct PreparedRevision(Arc<PreparedText>);
impl PreparedRevision {
    pub(super) fn new(text: Arc<PreparedText>) -> Self {
        Self(text)
    }
    pub(crate) fn origins(&self) -> &Origins {
        &self.0.origins
    }
    pub(crate) fn body_range(&self) -> Range<usize> {
        self.0.body.clone()
    }
    pub(crate) fn position(&self, byte: usize, affinity: Affinity) -> Option<PreparedPosition> {
        let text = &self.0.text;
        (byte <= text.len() && text.is_char_boundary(byte)).then(|| PreparedPosition {
            revision: self.clone(),
            byte,
            affinity,
        })
    }

    /// Prepared text in `range`, including generated text.
    pub(crate) fn text(&self, range: std::ops::Range<usize>) -> Option<&str> {
        self.0.text.get(range)
    }
    /// The generated region of this preparation.
    pub(crate) fn generated(&self) -> Option<&Region> {
        self.0.generated.as_ref()
    }
    pub(crate) fn copied_range(
        &self,
        range: std::ops::Range<usize>,
    ) -> Option<(&Arc<ResourceData>, std::ops::Range<usize>)> {
        self.0.origins.copied_range(range)
    }
}
impl PartialEq for PreparedRevision {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for PreparedRevision {}
impl std::fmt::Debug for PreparedRevision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreparedRevision")
    }
}
/// A position in canonical prepared text, preserving an included occurrence.
/// Physical source coordinates are resolved independently through Origins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreparedPosition {
    revision: PreparedRevision,
    byte: usize,
    affinity: Affinity,
}
impl PreparedPosition {
    #[cfg(test)]
    pub(crate) fn with_byte_for_test(mut self, byte: usize) -> Self {
        self.byte = byte;
        self
    }

    pub(crate) fn affinity(&self) -> Affinity {
        self.affinity
    }
    pub(crate) fn revision(&self) -> &PreparedRevision {
        &self.revision
    }
    pub(crate) fn byte(&self) -> usize {
        self.byte
    }
    /// The physical source position this snapshot byte came from. The
    /// position retains its preparation, so no live document is needed.
    pub(crate) fn origin(&self) -> Option<Origin> {
        let prepared = &self.revision.0;
        if self.byte > prepared.text.len() || !prepared.text.is_char_boundary(self.byte) {
            return None;
        }
        let origin = if self.affinity == Affinity::After {
            prepared
                .origins
                .before_boundary(self.byte)
                .or_else(|| prepared.origins.resolve(self.byte))
        } else {
            prepared.origins.resolve(self.byte)
        };
        origin.or_else(|| {
            (self.byte == prepared.body.end)
                .then(|| prepared.origins.end_position(self.byte))
                .flatten()
        })
    }
    /// Like [`Self::origin`], but only where bytes have exact byte-aligned
    /// source correspondence, not a generated text's anchor.
    pub(crate) fn copied_origin(&self) -> Option<Origin> {
        let origin = self.origin()?;
        self.revision
            .0
            .origins
            .is_copied(self.byte, self.affinity == Affinity::After)
            .then_some(origin)
    }
}
