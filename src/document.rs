//! Outline documents for the shared outline and terminal renderer.
//!
//! A document-capable mode projects its text for the shared outline renderer.
//! Built-in Markdown keeps source lines; arbitrary provider transformations
//! supply explicit immutable source origins. The TUI owns navigation and search. Modes without the
//! capability show their raw text in the source view, with a tree-sitter
//! outline and bat highlighting.

pub(crate) mod actions;
mod capabilities;
pub(crate) mod generated;
pub(crate) mod origins;
pub(crate) mod structure;

use crate::document::generated::GeneratedContent;
use crate::mode::{Document, SourceFace};
pub(crate) use capabilities::OrgCapabilities;

use crate::org_scan::StartupVisibility;
use crate::render::StableHashMap;
use crate::worker::WorkerPermit;
use pere_core::mode::MajorMode;
use pulldown_cmark::{CodeBlockKind, Event, MetadataBlockKind, Options, Parser, Tag, TagEnd};
use std::{
    borrow::Cow,
    ops::{Deref, Range},
    path::{Path, PathBuf},
    sync::Arc,
};

/// Why a span of projected text is literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiteralKind {
    /// A Markdown code span, one piece per line it covers: with its
    /// backtick fences in prose and table cells, its text alone in a
    /// heading or normalized link label. `open` and `close` are the byte
    /// lengths of the fences at the piece's two ends (zero where the piece
    /// has none), each with the
    /// space that pads the text when both ends have one; they show as
    /// emphasis markers do, hidden with `hide-emphasis-markers`.
    Code { open: u16, close: u16 },
    /// A character a Markdown backslash escaped. The backslash is gone
    /// from the text, unless the projection was made with
    /// `Escapes::Typed`, where the span covers the backslash and its
    /// character.
    Escaped,
    /// Free text: it shows as typed, except that a bare URL in it is still
    /// a link. A generated buffer's text (`OrgText` in `org_node`) and, in
    /// Markdown, each character Org would read as markup (`/`, `+`, `=`,
    /// `~`, `_`, `*`) that Markdown leaves as text, and the delimiters of
    /// emphasis that Org cannot express.
    Text,
    /// An unframed preformatted row: preserve spaces and use the allocated
    /// width rather than paragraph fill. The span stays within one line.
    Line,
    /// A `|` inside a Markdown link destination in a table row. It is no
    /// cell boundary, and the link around it stays a link: it hides no
    /// object and shows nothing of its own.
    Protected,
    /// A Markdown HTML comment (`<!-- ... -->`), one piece per line it
    /// covers: shown as typed in the comment face, as Org shows a `#`
    /// comment line. A line that holds only a comment is a row of its own.
    Comment,
}

/// How a projection treats Markdown backslash escapes (`\*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Escapes {
    /// The backslash is dropped and the character shows as typed: the
    /// viewer and coloured output.
    #[default]
    Dropped,
    /// The backslash stays in the text, inside the literal span: plain
    /// output prints the escape as typed.
    Typed,
}

/// A byte range of projected text that shows as typed: the renderer reads
/// no Org syntax in it and drops any object it cuts through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LiteralSpan {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) kind: LiteralKind,
}

/// The literal spans of a projection, sorted, disjoint and each within one
/// line. Offsets are into the whole projection; `base` is where this text
/// starts in it, so a section shares its document's spans. A projection
/// without literal spans holds none and allocates nothing.
#[derive(Clone, Default)]
pub(crate) struct Literals {
    spans: Option<Arc<[LiteralSpan]>>,
    base: usize,
}

impl Literals {
    /// `spans`, sorted, disjoint and each within one line.
    pub(crate) fn new(spans: Vec<LiteralSpan>) -> Self {
        Self {
            spans: (!spans.is_empty()).then(|| spans.into()),
            base: 0,
        }
    }

    /// The spans of the text's `range`, as a section of it.
    pub(crate) fn section(&self, range: Range<usize>) -> Self {
        Self {
            spans: self.spans.clone(),
            base: self.base + range.start,
        }
    }

    /// The spans wholly inside the text's `range`, by offsets in that range.
    pub(crate) fn view(&self, range: Range<usize>) -> LiteralView<'_> {
        let Some(spans) = self.spans.as_deref() else {
            return LiteralView::NONE;
        };
        let start = self.base + range.start;
        let end = self.base + range.end;
        let first = spans.partition_point(|span| span.start < start);
        let last = first + spans[first..].partition_point(|span| span.end <= end);
        LiteralView {
            spans: &spans[first..last],
            base: start,
        }
    }
}

/// The literal spans of the text one renderer call reads.
#[derive(Clone, Copy)]
pub(crate) struct LiteralView<'a> {
    spans: &'a [LiteralSpan],
    base: usize,
}

impl<'a> LiteralView<'a> {
    pub(crate) const NONE: Self = Self {
        spans: &[],
        base: 0,
    };

    pub(crate) fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.spans.len()
    }

    /// Whether any literal span meets the viewed text's `start..end`. A
    /// protected pipe is no literal text and never counts.
    pub(crate) fn overlaps(&self, start: usize, end: usize) -> bool {
        let index = self
            .spans
            .partition_point(|span| span.end <= start + self.base);
        self.spans[index..]
            .iter()
            .take_while(|span| span.start < end + self.base)
            .any(|span| span.kind != LiteralKind::Protected)
    }

    /// The spans wholly inside the viewed text's `range`, sorted, by
    /// offsets in the viewed text.
    pub(crate) fn within(
        &self,
        range: Range<usize>,
    ) -> impl Iterator<Item = LiteralSpan> + 'a + use<'a> {
        let (start, end) = (self.base + range.start, self.base + range.end);
        let first = self.spans.partition_point(|span| span.start < start);
        let last = first + self.spans[first..].partition_point(|span| span.end <= end);
        let base = self.base;
        self.spans[first..last].iter().map(move |span| LiteralSpan {
            start: span.start - base,
            end: span.end - base,
            kind: span.kind,
        })
    }

    /// Only the spans meeting a fragment, clipped to its original byte domain.
    pub(crate) fn intersecting(
        &self,
        range: Range<usize>,
    ) -> impl Iterator<Item = LiteralSpan> + 'a + use<'a> {
        let (start, end) = (self.base + range.start, self.base + range.end);
        let first = self.spans.partition_point(|span| span.end <= start);
        let last = if start >= end {
            first
        } else {
            first + self.spans[first..].partition_point(|span| span.start < end)
        };
        let base = self.base;
        self.spans[first..last].iter().map(move |span| LiteralSpan {
            start: span.start.max(start) - base,
            end: span.end.min(end) - base,
            kind: span.kind,
        })
    }

    /// Each span, sorted, by offsets in the viewed text.
    pub(crate) fn iter(&self) -> impl Iterator<Item = LiteralSpan> + 'a + use<'a> {
        let base = self.base;
        self.spans.iter().map(move |span| LiteralSpan {
            start: span.start - base,
            end: span.end - base,
            kind: span.kind,
        })
    }
}

/// A mode's projection of its text: the Org text the outline renderer
/// reads, and the spans of it that are literal.
#[derive(Clone)]
pub(crate) struct Projection<'a> {
    pub(crate) text: Cow<'a, str>,
    pub(crate) literals: Literals,
    pub(crate) origins: Option<origins::Origins>,
    pub(crate) appearance: Vec<SourceFace>,
    pub(crate) actions: actions::PreparedActions,
}

impl<'a> Projection<'a> {
    /// Text that is its own projection, with no literal spans.
    pub(crate) fn plain(text: Cow<'a, str>) -> Self {
        Self {
            text,
            literals: Literals::default(),
            origins: None,
            appearance: Vec::new(),
            actions: Default::default(),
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
            appearance: Vec::new(),
            actions: Default::default(),
        }
    }
}

pub(crate) fn validate_appearance(text: &str, spans: &[SourceFace]) -> Result<(), String> {
    let mut previous = 0;
    for span in spans {
        if span.start < previous
            || span.start >= span.end
            || span.end > text.len()
            || !text.is_char_boundary(span.start)
            || !text.is_char_boundary(span.end)
        {
            return Err("Appearance annotations must be ordered, disjoint UTF-8 ranges".into());
        }
        previous = span.end;
    }
    Ok(())
}

/// Immutable coordinates in mode-prepared text, shared by its window views.
pub(crate) struct DocumentFacts {
    pub(crate) source_line_offsets: Vec<usize>,
    pub(crate) source_blocks: Vec<(usize, usize)>,
}
impl DocumentFacts {
    pub(crate) fn new(text: &str) -> Arc<Self> {
        Arc::new(Self {
            source_line_offsets: source_line_offsets(text),
            source_blocks: crate::org_scan::block_ranges(text),
        })
    }
}

pub(crate) fn source_line_offsets(source: &str) -> Vec<usize> {
    let mut offsets = vec![0];
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' && index + 1 < source.len() {
            offsets.push(index + 1);
        }
    }
    offsets
}

/// Validated immutable annotations share the canonical prepared text's life.
#[derive(Default)]
struct PreparedAnnotations {
    appearance: Vec<SourceFace>,
    actions: actions::PreparedActions,
}

/// Text that has passed its major mode's projection and is safe for the
/// shared outline renderer, with the mode that prepared it and its literal
/// spans. A raw Markdown string cannot be passed to `App`.
struct PreparedDocument {
    conversion: std::sync::OnceLock<Arc<crate::render::conversion::Facts>>,
    structure: std::sync::OnceLock<Arc<structure::SourceFacts>>,
    startup_visibility: std::sync::OnceLock<StartupVisibility>,
    /// The canonical text's TODO keywords, which every section reads.
    todo: std::sync::OnceLock<Arc<crate::render::TodoKeywords>>,
    diagnostics: crate::mode::runtime::Diagnostics,
    appearance: Vec<SourceFace>,
    actions: actions::PreparedActions,
    origins: origins::Origins,
    facts: Arc<std::sync::OnceLock<Arc<DocumentFacts>>>,
    text: crate::resource::SharedText,
    literals: Literals,
    /// Where the file's own text ends; generated text follows it.
    body_len: usize,
    /// The file's own `fill-column` local, for a mode that fills.
    fill_column: Option<usize>,
    generated: Option<generated::Region>,
}

impl PreparedDocument {
    /// The prepared text before any generated region.
    fn body(&self) -> &str {
        &self.text[..self.body_len]
    }
}

/// Loading owns a mode runtime until the buffer interpretation adopts it.
pub(crate) struct Prepared {
    pub(crate) document: OutlineDocument,
    pub(crate) runtime: crate::mode::runtime::Runtime,
}

impl Deref for Prepared {
    type Target = OutlineDocument;
    fn deref(&self) -> &Self::Target {
        &self.document
    }
}
#[derive(Clone)]
pub(crate) struct OutlineDocument {
    prepared: Arc<PreparedDocument>,
    resource: Arc<crate::resource::ResourceData>,
    facts: Arc<std::sync::OnceLock<Arc<DocumentFacts>>>,
    text: crate::resource::SharedText,
    mode: &'static MajorMode,
    literals: Literals,
}

/// The `fill-column` file-local variable of `bytes` (the `-*-` line or the
/// `Local Variables:` block): a whole number in the fill-column range, as
/// Emacs's `safe-local-variable` accepts; anything else is ignored with the
/// message it returns.
fn file_fill_column(bytes: &[u8]) -> (Option<usize>, Option<String>) {
    let Some(value) = pere_core::mode::file_locals::variable(bytes, "fill-column") else {
        return (None, None);
    };
    let range = crate::render::FILL_COLUMN_RANGE;
    match value.parse::<usize>() {
        Ok(column) if range.contains(&column) => (Some(column), None),
        _ => (
            None,
            Some(format!(
                "fill-column: {value} ignored: not a whole number from {} to {}",
                range.start(),
                range.end()
            )),
        ),
    }
}

/// Opaque canonical preparation identity. Its owner stays alive while positions
/// or maps refer to it; sections share it even when their local facts differ.
#[derive(Clone)]
pub(crate) struct PreparedRevision(Arc<PreparedDocument>);
impl PreparedRevision {
    /// Prepared text in `range`, including generated text.
    pub(crate) fn text(&self, range: std::ops::Range<usize>) -> Option<&str> {
        self.0.text.get(range)
    }
    /// The generated region of this preparation.
    pub(crate) fn generated(&self) -> Option<&generated::Region> {
        self.0.generated.as_ref()
    }
    pub(crate) fn copied_range(
        &self,
        range: std::ops::Range<usize>,
    ) -> Option<(&Arc<crate::resource::ResourceData>, std::ops::Range<usize>)> {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Affinity {
    Before,
    After,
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
    pub(crate) fn origin(&self) -> Option<origins::Origin> {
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
            (self.byte == prepared.body_len)
                .then(|| prepared.origins.end_position(self.byte))
                .flatten()
        })
    }
    /// Like [`Self::origin`], but only where bytes were copied unchanged, so
    /// the physical byte is proof and not a generated text's anchor.
    pub(crate) fn copied_origin(&self) -> Option<origins::Origin> {
        let origin = self.origin()?;
        self.revision
            .0
            .origins
            .is_copied(self.byte, self.affinity == Affinity::After)
            .then_some(origin)
    }
}
impl OutlineDocument {
    pub(crate) fn revision(&self) -> PreparedRevision {
        PreparedRevision(self.prepared.clone())
    }
    pub(crate) fn position(&self, byte: usize, affinity: Affinity) -> Option<PreparedPosition> {
        let text = &self.prepared.text;
        (byte <= text.len() && text.is_char_boundary(byte)).then(|| PreparedPosition {
            revision: self.revision(),
            byte,
            affinity,
        })
    }
    pub(crate) fn resolve_position(&self, position: &PreparedPosition) -> Option<origins::Origin> {
        (self.revision() == position.revision).then(|| position.origin())?
    }
    /// Sections and whole views of one canonical preparation share this identity.
    pub(crate) fn shares_prepared(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.prepared, &other.prepared)
    }

    /// Test preparation under an empty session catalog.
    #[cfg(test)]
    pub(crate) fn from_source(mode: &'static MajorMode, source: &str, path: &Path) -> Self {
        Self::from_source_with(mode, source, path, Escapes::Dropped)
    }

    /// [`Self::from_source`] with `escapes` deciding what a Markdown
    /// backslash escape leaves in the text.
    #[cfg(test)]
    pub(crate) fn from_source_with(
        mode: &'static MajorMode,
        source: &str,
        path: &Path,
        escapes: Escapes,
    ) -> Self {
        let resource =
            crate::resource::ResourceData::from_file(source.as_bytes().to_vec(), None, path);
        Self::from_resource_with(
            mode,
            resource,
            path,
            escapes,
            &crate::test_fixtures::catalog(),
        )
        .expect("source is valid UTF-8")
    }

    /// `catalog` is the session catalog the new runtime keeps for its
    /// providers' own mode selection.
    pub(crate) fn prepare_resource(
        mode: &'static MajorMode,
        resource: Arc<crate::resource::ResourceData>,
        path: &Path,
        escapes: Escapes,
        catalog: &Arc<pere_core::mode::Catalog>,
    ) -> Result<Prepared, String> {
        Self::prepare_resource_with_structure(mode, resource, path, escapes, true, catalog)
    }

    /// Interactive and tree consumers need canonical structure before
    /// publication; ordinary printed output leaves that cold work deferred.
    pub(crate) fn prepare_resource_with_structure(
        mode: &'static MajorMode,
        resource: Arc<crate::resource::ResourceData>,
        path: &Path,
        escapes: Escapes,
        structure: bool,
        catalog: &Arc<pere_core::mode::Catalog>,
    ) -> Result<Prepared, String> {
        let runtime = mode.create_runtime(path, catalog);
        let document = Self::from_runtime_with_structure(
            mode,
            resource,
            path,
            runtime.clone(),
            escapes,
            structure,
        )?;
        Ok(Prepared { document, runtime })
    }

    #[cfg(test)]
    pub(crate) fn from_resource(
        mode: &'static MajorMode,
        resource: Arc<crate::resource::ResourceData>,
        path: &Path,
    ) -> Result<Self, String> {
        Self::from_resource_with(
            mode,
            resource,
            path,
            Escapes::Dropped,
            &crate::test_fixtures::catalog(),
        )
    }

    pub(crate) fn from_resource_with(
        mode: &'static MajorMode,
        resource: Arc<crate::resource::ResourceData>,
        path: &Path,
        escapes: Escapes,
        catalog: &Arc<pere_core::mode::Catalog>,
    ) -> Result<Self, String> {
        let runtime = mode.create_runtime(path, catalog);
        Self::from_runtime(mode, resource, path, runtime, escapes)
    }

    pub(crate) fn from_runtime(
        mode: &'static MajorMode,
        resource: Arc<crate::resource::ResourceData>,
        path: &Path,
        runtime: crate::mode::runtime::Runtime,
        escapes: Escapes,
    ) -> Result<Self, String> {
        Self::from_runtime_with_structure(mode, resource, path, runtime, escapes, true)
    }

    fn from_runtime_with_structure(
        mode: &'static MajorMode,
        resource: Arc<crate::resource::ResourceData>,
        path: &Path,
        runtime: crate::mode::runtime::Runtime,
        escapes: Escapes,
        structure: bool,
    ) -> Result<Self, String> {
        let projection_stage = crate::event_trace::startup_stage("document projection");
        let preparation = runtime.prepare(
            resource.text().map_err(|error| error.to_string())?,
            &resource,
            escapes,
        )?;
        drop(projection_stage);
        let crate::mode::runtime::PreparedProjection {
            projection,
            diagnostics,
        } = preparation;
        Self::validate_projection_origin_requirement(&runtime, &projection, &resource)?;
        let Projection {
            text,
            literals,
            origins,
            appearance,
            actions,
        } = projection;
        let validation_stage = crate::event_trace::startup_stage("document projection validation");
        let sanitized = pere_text::sanitize_text(Cow::Borrowed(text.as_ref()));
        if (origins.is_some() || !appearance.is_empty() || !actions.spans.is_empty())
            && sanitized != text
        {
            return Err("Source mappings require sanitized prepared text".into());
        }
        // A clean owned projection can transfer its allocation directly.
        let sanitized = match sanitized {
            Cow::Borrowed(_) => text,
            Cow::Owned(value) => Cow::Owned(value),
        };
        let text = crate::resource::SharedText::prepared(sanitized, resource.clone());
        let origins = match origins {
            Some(origins) => origins,
            None => origins::Origins::identity(&text, path, resource.clone()),
        };
        origins.validate(&text)?;
        validate_appearance(&text, &appearance)?;
        actions.validate(&text)?;
        drop(validation_stage);
        let document = Self::build(
            mode,
            resource,
            text,
            literals,
            origins,
            diagnostics,
            PreparedAnnotations {
                appearance,
                actions,
            },
        );
        document.finish_preparation(structure)
    }

    /// Structure, when asked for or when the mode can generate text from
    /// it, then the generated region. Org output always read the structure
    /// for its metadata rows; printed preparation builds it as that lazy
    /// read did ([`Self::structure`]), so printed Org pays no extra work.
    fn finish_preparation(self, structure: bool) -> Result<Self, String> {
        let document = if structure {
            self.prepare_structure()?
        } else if self.mode.org_source() {
            self.structure();
            self
        } else {
            return Ok(self);
        };
        document.attach_generated()
    }

    /// Append the generated region ([`generated::Region`]) after the
    /// file's text, with each copy's origin, when the document shows
    /// generated rows. The text becomes owned; views keep showing the
    /// file's text only.
    fn attach_generated(mut self) -> Result<Self, String> {
        let Some((region, tail)) = generated::Region::build(&self) else {
            return Ok(self);
        };
        let body_len = self.prepared.body_len;
        let mut text = String::with_capacity(body_len + tail.len());
        text.push_str(self.prepared.body());
        text.push_str(&tail);
        let runs = region
            .copies
            .iter()
            .filter_map(|copy| {
                self.prepared
                    .origins
                    .copied_run(copy.body.clone(), copy.prepared.start)
            })
            .collect();
        let origins = self.prepared.origins.with_generated(&text, runs)?;
        let text = crate::resource::SharedText::from(text);
        // Preparation still owns its only reference; nothing has read it.
        let Some(prepared) = Arc::get_mut(&mut self.prepared) else {
            debug_assert!(false, "preparation shared before its region");
            return Ok(self);
        };
        prepared.text = text.clone();
        prepared.origins = origins;
        prepared.generated = Some(region);
        prepared.facts = Arc::new(std::sync::OnceLock::new());
        self.facts = prepared.facts.clone();
        self.text = text.section(0..body_len);
        Ok(self)
    }

    fn prepare_structure(self) -> Result<Self, String> {
        let _stage = crate::event_trace::startup_stage("document structure");
        let permit = crate::worker::WorkerPermit::current();
        let facts = structure::SourceFacts::build_with_context(
            self.prepared.body(),
            self.prepared.literals.view(0..self.prepared.body_len),
            &self.prepared.origins,
            self.link_directory(),
            permit.as_ref(),
        )?;
        let _ = self.prepared.structure.set(Arc::new(facts));
        Ok(self)
    }

    /// Full canonical source structure, shared by every section and window.
    /// Prepared loading populates this before publication. The fallback is for
    /// direct already-prepared constructors, which retain their existing cold path.
    /// Width-independent conversion leases belong to the canonical preparation.
    /// Printed/headless rendering never requests this window cache.
    pub(crate) fn conversion_facts(&self) -> Arc<crate::render::conversion::Facts> {
        self.prepared
            .conversion
            .get_or_init(|| Arc::new(crate::render::conversion::Facts::default()))
            .clone()
    }
    pub(crate) fn card_metadata(&self) -> Option<structure::CardMetadata<'_>> {
        self.mode.document()?.card_metadata(self)
    }

    /// Attach immutable authored context; only workers materialize file paths.
    pub(crate) fn link_target(
        &self,
        offset: Option<usize>,
        target: &str,
    ) -> Result<crate::file_link::LinkTarget, String> {
        let relative =
            crate::file_link::parsed_file_target(target).is_some_and(|(_, filename, _)| {
                !Path::new(filename).is_absolute() && !filename.starts_with("~/")
            });
        let base = if relative {
            match (offset, self.mode.document()) {
                (Some(offset), Some(mode)) => mode
                    .link_base(self, offset)
                    .map_err(|error| error.to_string())?,
                _ => None,
            }
        } else {
            None
        };
        Ok(crate::file_link::LinkTarget::new(target, base))
    }

    /// Already prepared facts only: input never falls back to a source scan.
    fn prepared_link_base(&self, offset: usize) -> structure::LinkBase {
        self.prepared
            .structure
            .get()
            .ok_or_else(|| Arc::<str>::from("Link context is not prepared"))?
            .link_base(self.body_byte(offset))
    }

    fn link_directory(&self) -> &Path {
        let resource = self.resource();
        resource.origin.as_ref().map_or_else(
            || {
                resource.navigation.as_ref().map_or_else(
                    || {
                        resource
                            .backing_path
                            .as_deref()
                            .and_then(Path::parent)
                            .unwrap_or(Path::new("."))
                    },
                    |navigation| navigation.directory.as_path(),
                )
            },
            |origin| origin.cwd.as_path(),
        )
    }

    /// Interactive fold queries only read already-published facts. They must
    /// never turn the cold structural fallback into UI-thread preparation.
    pub(crate) fn fold_facts(&self) -> &crate::org_scan::FoldFacts {
        &self
            .prepared
            .structure
            .get()
            .expect("fold facts prepared before publication")
            .folds
    }

    /// Published structure, without starting or waiting for preparation.
    pub(crate) fn published_structure(&self) -> Option<&structure::SourceFacts> {
        self.prepared.structure.get().map(Arc::as_ref)
    }

    /// Whole-document startup policy, shared by all sections and windows.
    pub(crate) fn startup_visibility(&self) -> &StartupVisibility {
        self.prepared
            .startup_visibility
            .get_or_init(|| self.mode.startup_visibility(self.prepared.body()))
    }

    pub(crate) fn structure(&self) -> &structure::SourceFacts {
        self.prepared.structure.get_or_init(|| {
            Arc::new(
                structure::SourceFacts::build_with_context(
                    self.prepared.body(),
                    self.prepared.literals.view(0..self.prepared.body_len),
                    &self.prepared.origins,
                    self.link_directory(),
                    None,
                )
                .expect("uncancelled structural preparation"),
            )
        })
    }

    /// The TODO keywords of the whole canonical text, shared by every
    /// section and window, so declarations outside a section apply inside
    /// it. They come from the structural scan when it ran; otherwise one
    /// scan of the canonical text finds them, once per preparation.
    pub(crate) fn todo_keywords(&self) -> &crate::render::TodoKeywords {
        self.prepared
            .todo
            .get_or_init(|| match self.prepared.structure.get() {
                Some(structure) => Arc::clone(&structure.todo),
                None => {
                    Arc::new(crate::render::TodoKeywords::scan(self.prepared.body()).into_owned())
                }
            })
    }

    pub(crate) fn canonical_len(&self) -> usize {
        self.prepared.body_len
    }

    /// The generated region after the file's text, when the document has
    /// one ([`generated::Region`]).
    pub(crate) fn generated(&self) -> Option<&generated::Region> {
        self.prepared.generated.as_ref()
    }

    /// The copy in the generated region of the raw text at `position`,
    /// when a generated row repeats it.
    pub(crate) fn generated_twin(&self, position: &PreparedPosition) -> Option<PreparedPosition> {
        let byte = self.generated()?.twin(position.byte())?;
        self.position(byte, position.affinity)
    }

    /// The raw byte a generated `byte` copies; any other byte as it is.
    pub(crate) fn body_byte(&self, byte: usize) -> usize {
        self.generated()
            .filter(|region| region.contains(byte))
            .and_then(|region| region.body_byte(byte))
            .unwrap_or(byte)
    }

    /// One-based line and column of prepared `byte`; a generated byte
    /// answers with the raw text it copies. `check` runs every 1024
    /// characters of the column count.
    pub(crate) fn line_column(
        &self,
        byte: usize,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Option<(usize, usize)>, String> {
        let byte = self.body_byte(byte);
        let facts = self.facts();
        let line = facts
            .source_line_offsets
            .partition_point(|start| *start <= byte)
            .max(1);
        let start = facts
            .source_line_offsets
            .get(line - 1)
            .copied()
            .unwrap_or(0);
        let Some(text) = self.get(start..byte) else {
            return Ok(None);
        };
        let mut column = 1;
        for (index, _) in text.chars().enumerate() {
            if index % 1024 == 0 {
                check()?;
            }
            column += 1;
        }
        Ok(Some((line, column)))
    }

    /// The whole prepared text before any generated region, as a command
    /// body reads it.
    pub(crate) fn body_text(&self) -> &str {
        self.prepared.body()
    }

    /// The whole prepared text, generated region included.
    pub(crate) fn prepared_text(&self) -> &str {
        &self.prepared.text
    }

    pub(crate) fn canonical_range(&self) -> Range<usize> {
        let base = pere_text::checked_substr_range(
            &self.prepared.text,
            &self.text,
            "text borrows from prepared text",
        )
        .start;
        base..base + self.text.len()
    }

    pub(crate) fn resource(&self) -> &Arc<crate::resource::ResourceData> {
        &self.resource
    }

    pub(crate) fn facts(&self) -> Arc<DocumentFacts> {
        Arc::clone(self.facts.get_or_init(|| DocumentFacts::new(self)))
    }

    pub(crate) fn text_view(&self) -> crate::resource::SharedText {
        self.text.clone()
    }

    /// Text that is already `mode`'s projection, such as a generated
    /// buffer's, with its literal spans.
    pub(crate) fn from_projection(
        mode: &'static MajorMode,
        projection: Projection<'_>,
    ) -> Result<Self, String> {
        Self::from_projection_with_navigation(mode, projection, None)
    }

    pub(crate) fn from_generated(
        mode: &'static MajorMode,
        content: GeneratedContent,
    ) -> Result<Self, String> {
        Self::from_projection_with_navigation(mode, content.projection, content.navigation)
    }

    fn from_projection_with_navigation(
        mode: &'static MajorMode,
        projection: Projection<'_>,
        navigation: Option<Arc<crate::resource::NavigationContext>>,
    ) -> Result<Self, String> {
        let Projection {
            text,
            literals,
            origins,
            appearance,
            actions,
        } = projection;
        let mut resource = crate::resource::ResourceData::new(text.into_owned().into_bytes(), None);
        Arc::get_mut(&mut resource)
            .expect("new generated resource")
            .navigation = navigation;
        let raw = resource.text().expect("projection is UTF-8");
        if (origins.is_some() || !appearance.is_empty() || !actions.spans.is_empty())
            && pere_text::sanitize_text(Cow::Borrowed(raw)) != raw
        {
            return Err("Source mappings require sanitized prepared text".into());
        }
        let text = crate::resource::SharedText::prepared(
            pere_text::sanitize_text(Cow::Borrowed(resource.text().expect("projection is UTF-8"))),
            resource.clone(),
        );
        let origins = origins.unwrap_or_default();
        origins.validate(&text)?;
        validate_appearance(&text, &appearance)?;
        actions.validate(&text)?;
        Self::build(
            mode,
            resource,
            text,
            literals,
            origins,
            Default::default(),
            PreparedAnnotations {
                appearance,
                actions,
            },
        )
        .finish_preparation(true)
    }

    /// Provider transformations need origins; built-in mode projections retain
    /// their existing identity/line mapping contract. Check before sanitization,
    /// since an identity provider may still contain raw terminal controls.
    fn validate_projection_origin_requirement(
        runtime: &crate::mode::runtime::Runtime,
        projection: &Projection<'_>,
        resource: &crate::resource::ResourceData,
    ) -> Result<(), String> {
        if projection.origins.is_none()
            && runtime.has_provider()
            && projection.text.as_ref() != resource.text().unwrap_or("")
        {
            return Err("Transformed mode content requires explicit source origins".into());
        }
        Ok(())
    }

    pub(crate) fn from_content(
        mode: &'static MajorMode,
        content: &crate::mode::runtime::Content,
        path: &Path,
        runtime: &crate::mode::runtime::Runtime,
    ) -> Result<Self, String> {
        Self::validate_projection_origin_requirement(
            runtime,
            &content.projection,
            &content.resource,
        )?;
        let text = pere_text::sanitize_text(content.projection.text.clone());
        if text != content.projection.text {
            return Err("prepared update contains terminal controls".into());
        }
        let text = crate::resource::SharedText::prepared(text, content.resource.clone());
        let origins = match &content.projection.origins {
            Some(origins) => origins.clone(),
            None => origins::Origins::identity(&text, path, content.resource.clone()),
        };
        origins.validate(&text)?;
        validate_appearance(&text, &content.projection.appearance)?;
        content.projection.actions.validate(&text)?;
        Self::build(
            mode,
            content.resource.clone(),
            text,
            content.projection.literals.clone(),
            origins,
            content.diagnostics.clone(),
            PreparedAnnotations {
                appearance: content.projection.appearance.clone(),
                actions: content.projection.actions.clone(),
            },
        )
        .finish_preparation(true)
    }

    pub(crate) fn diagnostics(&self) -> &[String] {
        &self.prepared.diagnostics
    }

    /// The fill column the file's text sets for itself, if any.
    pub(crate) fn file_fill_column(&self) -> Option<usize> {
        self.prepared.fill_column
    }

    /// The fill column of a buffer showing this document without an
    /// override of its own: the file's, else the default.
    pub(crate) fn fill_column(&self) -> usize {
        self.prepared
            .fill_column
            .unwrap_or_else(crate::render::ParagraphLayout::default_fill_column)
    }
    /// Section and peer clones report the canonical preparation only once.
    pub(crate) fn claim_diagnostics(&self) -> Option<&[String]> {
        self.prepared.diagnostics.claim()
    }

    /// Whether this document is a proved unchanged view of the whole host.
    pub(crate) fn copies_whole_resource(
        &self,
        resource: &Arc<crate::resource::ResourceData>,
    ) -> bool {
        self.origins().copies_whole(resource, self.len())
    }

    pub(crate) fn origins(&self) -> &origins::Origins {
        &self.prepared.origins
    }

    #[cfg(test)]
    pub(crate) fn from_prepared(
        mode: &'static MajorMode,
        resource: Arc<crate::resource::ResourceData>,
        text: crate::resource::SharedText,
        literals: Literals,
    ) -> Self {
        let origins = origins::Origins::default();
        Self::build(
            mode,
            resource,
            text,
            literals,
            origins,
            Default::default(),
            PreparedAnnotations::default(),
        )
    }
    fn build(
        mode: &'static MajorMode,
        resource: Arc<crate::resource::ResourceData>,
        text: crate::resource::SharedText,
        literals: Literals,
        origins: origins::Origins,
        diagnostics: crate::mode::runtime::Diagnostics,
        annotations: PreparedAnnotations,
    ) -> Self {
        let PreparedAnnotations {
            appearance,
            actions,
        } = annotations;
        let facts = Arc::new(std::sync::OnceLock::new());
        let (fill_column, problem) = if mode.document().is_some() {
            file_fill_column(&resource.bytes)
        } else {
            (None, None)
        };
        let diagnostics = match problem {
            Some(problem) => diagnostics.with(problem),
            None => diagnostics,
        };
        let prepared = Arc::new(PreparedDocument {
            conversion: std::sync::OnceLock::new(),
            structure: std::sync::OnceLock::new(),
            startup_visibility: std::sync::OnceLock::new(),
            todo: std::sync::OnceLock::new(),
            diagnostics,
            appearance,
            actions,
            origins,
            facts: facts.clone(),
            body_len: text.len(),
            fill_column,
            generated: None,
            text: text.clone(),
            literals: literals.clone(),
        });
        Self {
            prepared,
            resource,
            facts,
            text,
            mode,
            literals,
        }
    }

    /// Canonical prepared text stays independent of a window section.
    pub(crate) fn whole(&self) -> Self {
        Self {
            prepared: self.prepared.clone(),
            resource: self.resource.clone(),
            facts: self.prepared.facts.clone(),
            text: self.prepared.text.section(0..self.prepared.body_len),
            literals: self.prepared.literals.clone(),
            mode: self.mode,
        }
    }

    /// Org `text`, for tests.
    #[cfg(test)]
    pub(crate) fn org(text: &str) -> Self {
        let path = Path::new("test.org");
        Self::from_source(crate::mode::mode_for(path), text, path)
    }

    /// The major mode that prepared the text.
    pub(crate) fn mode(&self) -> &'static MajorMode {
        self.mode
    }

    /// Canonical byte annotations shared by every section of this preparation.
    pub(crate) fn appearance(&self) -> &[SourceFace] {
        &self.prepared.appearance
    }

    pub(crate) fn actions(&self) -> &actions::PreparedActions {
        &self.prepared.actions
    }

    /// The spans of the text that show as typed.
    pub(crate) fn literals(&self) -> &Literals {
        &self.literals
    }

    pub(crate) fn section(&self, range: Range<usize>) -> OutlineDocument {
        OutlineDocument {
            prepared: Arc::clone(&self.prepared),
            resource: Arc::clone(&self.resource),
            facts: Arc::new(std::sync::OnceLock::new()),
            literals: self.literals.section(range.clone()),
            text: self.text.section(range),
            mode: self.mode,
        }
    }
}

impl Deref for OutlineDocument {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.text
    }
}

/// `org-mode`'s document: Org text is its own projection.
pub(crate) struct OrgDocument;

/// `markdown-mode`'s document: Markdown projected into Org.
pub(crate) struct MarkdownDocument;

impl Document for OrgDocument {
    fn org_source(&self) -> bool {
        true
    }

    fn card_metadata<'a>(
        &self,
        document: &'a OutlineDocument,
    ) -> Option<structure::CardMetadata<'a>> {
        document.structure().card_metadata()
    }

    fn link_base(&self, document: &OutlineDocument, offset: usize) -> structure::LinkBase {
        document.prepared_link_base(offset)
    }

    fn block_ranges(&self, text: &str) -> Vec<(usize, usize)> {
        crate::org_scan::block_ranges(text)
    }

    fn startup_visibility(&self, text: &str) -> StartupVisibility {
        crate::org_scan::startup_visibility(text)
    }

    fn title_with_line(&self, source: &str) -> Option<(usize, String)> {
        let title = crate::render::document_title(source)?;
        let line = crate::org_scan::structure(source)
            .filter(|line| line.kind == crate::org_scan::LineKind::Text)
            .find_map(|line| {
                let (keyword, value) = line.text.trim_start().split_once(':')?;
                (keyword.eq_ignore_ascii_case("#+title") && !value.trim().is_empty())
                    .then_some(line.number)
            })?;
        Some((line, title))
    }
}

impl Document for MarkdownDocument {
    fn prepare_with<'a>(
        &self,
        source: &'a str,
        path: Option<&Path>,
        escapes: Escapes,
    ) -> Projection<'a> {
        let (text, literals) = markdown_projection(source, path, escapes);
        Projection {
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(text),
            literals: Literals::new(literals),
            origins: None,
        }
    }

    fn markdown_dialect(&self) -> bool {
        true
    }

    fn block_ranges(&self, text: &str) -> Vec<(usize, usize)> {
        markdown_fence_ranges(text)
    }

    fn anchor_line(&self, raw: &str, anchor: &str) -> Option<usize> {
        markdown_anchor_line(raw, anchor)
    }

    fn close_block(&self, opener: &str, fragment: &mut String) {
        if opener.starts_with("```") || opener.starts_with("~~~") {
            let marker = opener.as_bytes()[0];
            let length = opener.bytes().take_while(|byte| *byte == marker).count();
            fragment.push_str(&opener[..length]);
            fragment.push('\n');
        } else {
            OrgDocument.close_block(opener, fragment);
        }
    }
}

#[cfg(test)]
fn markdown_outline_source(source: &str) -> String {
    markdown_projection(source, None, Escapes::Dropped).0
}

/// Markdown extensions the projection understands. `markdown_anchor_line`
/// uses the same set, so both see the same headings.
fn markdown_options() -> Options {
    Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TABLES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
}

/// Prefix that stops Org from reading a projected prose line as Org syntax.
/// Org's own escape for markup is a zero-width space; the renderer drops it.
pub(crate) const MARKDOWN_PROSE_ESCAPE: char = '\u{200B}';

/// Quote a literal line for an Org block the way Org does: a line starting
/// with `*` or `#+`, after optional commas and indentation, gets one more
/// comma. The renderer removes it again.
fn comma_escape(line: &mut String) {
    let indent = line.len() - line.trim_start().len();
    let rest = line[indent..].trim_start_matches(',');
    if rest.starts_with('*') || rest.starts_with("#+") {
        line.insert(indent, ',');
    }
}

/// Protect a Markdown prose line that Org would read as a keyword, fixed-width
/// line, drawer marker or table row, all of which are plain text in Markdown
/// (a Markdown table is never prose), or one that starts with an escaped
/// character (`\*`, `\-`, `1\.`), which must not start a heading or item.
/// Returns where the escape went, if the line needed one.
fn escape_org_prose(line: &mut String, escaped_first: bool) -> Option<usize> {
    let indent = line.len() - line.trim_start().len();
    let rest = line[indent..].trim_end();
    let drawer = rest.len() > 1
        && rest.starts_with(':')
        && rest.ends_with(':')
        && !rest.contains(char::is_whitespace);
    (escaped_first
        || rest.starts_with("#+")
        || rest.starts_with('|')
        || rest == ":"
        || rest.starts_with(": ")
        || drawer)
        .then(|| {
            line.insert(indent, MARKDOWN_PROSE_ESCAPE);
            indent
        })
}

/// Protect a literal line that could not be wrapped in an Org block.
fn escape_literal_line(line: &mut String) {
    let rest = line.trim_start();
    if rest.starts_with(['*', '-', '+', '|', ':', '#']) {
        let indent = line.len() - rest.len();
        line.insert(indent, MARKDOWN_PROSE_ESCAPE);
    }
}

/// Rewrite a GitHub table row so it starts and ends with a pipe, as Org needs.
fn org_table_row(line: &str, literal_end: bool) -> String {
    let trimmed = line.trim();
    let mut row = String::with_capacity(trimmed.len() + 4);
    if !trimmed.starts_with('|') {
        row.push_str("| ");
    }
    row.push_str(trimmed);
    if !trimmed.ends_with('|') || literal_end || trimmed == "|" {
        row.push_str(" |");
    }
    row
}

/// Rewrite a GitHub delimiter row such as `| --- | :-: |` as an Org rule.
fn org_table_rule(line: &str) -> String {
    let trimmed = line.trim();
    let inner = trimmed.trim_prefix('|');
    let inner = inner.trim_suffix('|');
    let cells: Vec<_> = inner
        .split('|')
        .map(|cell| "-".repeat(cell.trim().len().max(3)))
        .collect();
    format!("|{}|", cells.join("+"))
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Whether `line` closes a fence opened with `marker` repeated `len` times.
fn closes_fence(line: &str, marker: char, len: usize) -> bool {
    let trimmed = line.trim_start();
    let run = trimmed.chars().take_while(|ch| *ch == marker).count();
    run >= len && trimmed[run * marker.len_utf8()..].trim().is_empty()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Prose,
    Heading,
    /// Inside a projected block or otherwise literal; not rewritten.
    Literal,
    Table,
}

/// A change the projection makes to one span of a Markdown line: new text
/// (`None` keeps the source text), and whether the result is literal.
struct Edit<'a> {
    /// The line the edit is on; an edit never spans lines.
    line: usize,
    start: usize,
    end: usize,
    text: Option<Cow<'a, str>>,
    literal: Option<LiteralKind>,
    /// A range of `text` whose `|` characters are not table cell
    /// boundaries: each becomes a one-byte `LiteralKind::Protected` span.
    protect_pipes: Option<Range<usize>>,
    /// Literal spans inside replacement text, in that text's byte domain.
    literals: Vec<(usize, usize, LiteralKind)>,
}

/// Headings and link labels share normalized text and literal classification.
fn append_projected_label(
    out: &mut String,
    spans: &mut Vec<(usize, usize, LiteralKind)>,
    text: &str,
    literal: Option<LiteralKind>,
    style: Escapes,
) {
    let at = out.len();
    if literal == Some(LiteralKind::Escaped) && style == Escapes::Typed {
        out.push('\\');
    }
    out.push_str(text);
    if let Some(kind) = literal {
        let end = if kind == LiteralKind::Escaped && style == Escapes::Dropped {
            at + 1
        } else {
            out.len()
        };
        spans.push((at, end, kind));
    }
}

/// A Markdown emphasis element between its start and end events. Its
/// delimiters become the Org markers the renderer styles (`*em*` as
/// `/em/`, `**strong**` as `*strong*`, `~~strike~~` as `+strike+`) when
/// Org's emphasis rules accept them there, and stay as typed otherwise.
struct Emphasis {
    /// The element, delimiters included, in source bytes.
    range: Range<usize>,
    /// The byte length of each delimiter.
    len: usize,
    /// The Org marker that replaces the delimiter.
    marker: &'static str,
    /// Whether Org accepts the opening delimiter where it is.
    open_ok: bool,
}

/// Whether an Org emphasis marker may open at source byte `at`: after the
/// start of the text, white space or one of `-({"\\`, or at the start of
/// the enclosing emphasis' content.
fn org_emphasis_may_open(source: &str, at: usize, parent: Option<&Emphasis>) -> bool {
    parent.is_some_and(|parent| parent.open_ok && at == parent.range.start + parent.len)
        || at == 0
        || matches!(
            source.as_bytes()[at - 1],
            b'\t' | b' ' | b'-' | b'(' | b'{' | b'\\' | b'"' | b'\r' | b'\n'
        )
}

/// Whether an Org emphasis marker may close ending at source byte `end`:
/// before the end of the text, white space or one of `-.,;:!?')}[`, or at
/// the end of the enclosing emphasis' content.
fn org_emphasis_may_close(source: &str, end: usize, parent: Option<&Emphasis>) -> bool {
    parent.is_some_and(|parent| parent.open_ok && end == parent.range.end - parent.len)
        || source.as_bytes().get(end).is_none_or(|byte| {
            matches!(
                byte,
                b' ' | b'\t'
                    | b'\r'
                    | b'\n'
                    | b'-'
                    | b'.'
                    | b','
                    | b';'
                    | b':'
                    | b'!'
                    | b'?'
                    | b'\''
                    | b')'
                    | b'}'
                    | b'['
            )
        })
}

/// The column where the text of the list item whose marker starts at
/// source byte `at` begins: after the marker and the spaces that follow
/// it (one when five or more follow, or none).
fn item_content_column(source: &str, at: usize) -> usize {
    let line_start = source[..at]
        .rfind('\n')
        .map_or_default(|newline| newline + 1);
    let rest = &source[at..];
    let marker = if rest.starts_with(['-', '+', '*']) {
        1
    } else {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits + 1
    };
    let spaces = rest[marker.min(rest.len())..]
        .bytes()
        .take_while(|byte| *byte == b' ')
        .count();
    let spaces = if spaces == 0 || spaces > 4 { 1 } else { spaces };
    at - line_start + marker + spaces
}

/// Whether Org reads `byte` as an emphasis marker.
fn is_org_marker(byte: u8) -> bool {
    matches!(byte, b'*' | b'/' | b'+' | b'=' | b'~' | b'_')
}

/// Whether the text at `at` follows an escaping backslash: one preceded by
/// an even run of backslashes. The parser starts a text event there.
fn after_escape(source: &str, at: usize) -> bool {
    source.as_bytes()[..at]
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count()
        % 2
        == 1
        && source
            .as_bytes()
            .get(at)
            .is_some_and(u8::is_ascii_punctuation)
}

/// The Org projection of Markdown `source`, with its literal spans: code
/// spans and backslash-escaped characters, which show as typed.
#[cfg(test)]
fn markdown_outline_source_with_path(
    source: &str,
    path: Option<&Path>,
) -> (String, Vec<LiteralSpan>) {
    markdown_projection(source, path, Escapes::Dropped)
}

/// [`markdown_outline_source_with_path`], where `style` says whether an
/// escaping backslash stays in the text.
fn markdown_projection(
    source: &str,
    path: Option<&Path>,
    style: Escapes,
) -> (String, Vec<LiteralSpan>) {
    let parser_stage = crate::event_trace::startup_stage("markdown parse and projection");
    let raw_lines: Vec<_> = source.split_inclusive('\n').collect();
    let mut lines: Vec<String> = raw_lines
        .iter()
        .map(|raw| raw.trim_end_matches(['\r', '\n']).to_owned())
        .collect();
    let mut starts = Vec::with_capacity(raw_lines.len());
    let mut offset = 0;
    for raw in &raw_lines {
        starts.push(offset);
        offset += raw.len();
    }
    let line_at = |offset: usize| {
        starts
            .partition_point(|start| *start <= offset)
            .saturating_sub(1)
    };

    // Line, level, title, explicit id, its literal spans and inline links.
    type HeadingLink = (usize, usize, String);
    type Heading = (
        usize,
        usize,
        String,
        Option<String>,
        Vec<(usize, usize, LiteralKind)>,
        Vec<HeadingLink>,
    );
    let mut heading: Option<Heading> = None;
    type Link = (
        usize,
        usize,
        String,
        String,
        Vec<(usize, usize, LiteralKind)>,
        Option<usize>,
    );
    let mut link: Option<Link> = None;
    let mut links = Vec::new();
    let mut code_spans = Vec::new();
    let mut escapes: Vec<Edit> = Vec::new();
    // Org markup characters left as text, and emphasis delimiters.
    let mut markup: Vec<Edit> = Vec::new();
    let mut emphasis: Vec<Option<Emphasis>> = Vec::new();
    let mut code_block: Option<(usize, Option<String>)> = None;
    let mut item_depth = 0_usize;
    // The content column of each open list item, and the paragraph lines
    // after a paragraph's first with the column they must start at.
    let mut item_columns: Vec<usize> = Vec::new();
    let mut lazy_lines: Vec<(usize, usize)> = Vec::new();
    let mut quote_depth = 0_usize;
    let mut kinds = vec![LineKind::Prose; lines.len()];
    let mut append_end = false;
    let mut headings = Vec::new();
    // The lines of HTML comment blocks, and whether inline HTML is inside
    // a comment that an earlier piece opened.
    let mut comment_lines = Vec::new();
    let mut inline_comment = false;
    let parser = Parser::new_ext(source, markdown_options()).into_offset_iter();
    for (event, range) in parser {
        match event {
            Event::Start(Tag::HtmlBlock)
                if source[range.clone()].trim_start().starts_with("<!--") =>
            {
                let start = line_at(range.start);
                let end = line_at(range.end.saturating_sub(1));
                let end = end.min(lines.len().saturating_sub(1));
                for kind in kinds.iter_mut().take(end + 1).skip(start) {
                    *kind = LineKind::Literal;
                }
                comment_lines.extend(start..=end);
            }
            Event::InlineHtml(ref html)
                if heading.is_none()
                    && link.is_none()
                    && (inline_comment || html.starts_with("<!--")) =>
            {
                inline_comment = !html.contains("-->");
                let mut from = range.start;
                for piece in source[range.clone()].split_inclusive('\n') {
                    let end = from + piece.trim_end_matches(['\r', '\n']).len();
                    if from < end {
                        markup.push(Edit {
                            line: line_at(from),
                            start: from,
                            end,
                            text: None,
                            literal: Some(LiteralKind::Comment),
                            protect_pipes: None,
                            literals: Vec::new(),
                        });
                    }
                    from += piece.len();
                }
            }
            Event::Start(Tag::Item) => {
                item_depth += 1;
                item_columns.push(item_content_column(source, range.start));
            }
            // A lazy continuation line may start left of its item's
            // content; Org would end the item there, so it is indented to
            // the content column.
            Event::Start(Tag::Paragraph) if quote_depth == 0 && !item_columns.is_empty() => {
                let column = item_columns[item_columns.len() - 1];
                let first = line_at(range.start) + 1;
                let last = line_at(range.end.saturating_sub(1));
                lazy_lines.extend((first..=last).map(|line| (line, column)));
            }
            Event::Start(Tag::BlockQuote(_)) => quote_depth += 1,
            Event::End(TagEnd::BlockQuote(_)) => quote_depth = quote_depth.saturating_sub(1),
            Event::End(TagEnd::Item) => {
                item_depth = item_depth.saturating_sub(1);
                item_columns.pop();
            }
            Event::Start(Tag::Heading { level, id, .. }) => {
                heading = Some((
                    line_at(range.start),
                    level as usize,
                    String::new(),
                    id.map(|id| id.into_string()),
                    Vec::new(),
                    Vec::new(),
                ));
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                link = Some((
                    range.start,
                    range.end,
                    dest_url.into_string(),
                    String::new(),
                    Vec::new(),
                    heading.as_ref().map(|heading| heading.2.len()),
                ));
            }
            Event::Code(text) if heading.is_none() && link.is_none() => {
                code_spans.push((range.start, range.end, text));
            }
            Event::Text(ref text) | Event::Code(ref text)
                if heading.is_some() || link.is_some() =>
            {
                let literal = if matches!(event, Event::Code(_)) {
                    Some(LiteralKind::Code { open: 0, close: 0 })
                } else {
                    after_escape(source, range.start).then_some(LiteralKind::Escaped)
                };
                if let Some(heading) = &mut heading {
                    append_projected_label(&mut heading.2, &mut heading.4, text, literal, style);
                }
                if let Some(link) = &mut link {
                    append_projected_label(&mut link.3, &mut link.4, text, literal, style);
                }
            }
            // An escaped character shows without its backslash and is
            // literal: `\*` is no emphasis marker, `\[` no math, `\\` one
            // backslash.
            Event::Text(_) if code_block.is_none() && after_escape(source, range.start) => {
                let at = range.start;
                escapes.push(Edit {
                    line: line_at(at),
                    start: at - 1,
                    end: at + 1,
                    text: (style == Escapes::Dropped).then(|| Cow::Borrowed(&source[at..at + 1])),
                    literal: Some(LiteralKind::Escaped),
                    protect_pipes: None,
                    literals: Vec::new(),
                });
            }
            // Emphasis becomes the Org markers the renderer styles, where
            // Org accepts them; its delimiters are literal otherwise.
            // Headings and link labels are rebuilt from their text alone.
            Event::Start(tag @ (Tag::Emphasis | Tag::Strong | Tag::Strikethrough)) => {
                let (marker, len) = match tag {
                    Tag::Emphasis => ("/", 1),
                    Tag::Strong => ("*", 2),
                    _ => (
                        "+",
                        source[range.start..]
                            .bytes()
                            .take_while(|byte| *byte == b'~')
                            .count()
                            .min(2),
                    ),
                };
                let open =
                    (heading.is_none() && link.is_none() && code_block.is_none()).then(|| {
                        let parent = emphasis.iter().rev().find_map(Option::as_ref);
                        Emphasis {
                            open_ok: org_emphasis_may_open(source, range.start, parent),
                            range,
                            len,
                            marker,
                        }
                    });
                emphasis.push(open);
            }
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => {
                if let Some(Some(element)) = emphasis.pop() {
                    let parent = emphasis.iter().rev().find_map(Option::as_ref);
                    let (start, end) = (element.range.start, element.range.end);
                    let translate = style == Escapes::Dropped
                        && element.open_ok
                        && line_at(start) == line_at(end - 1)
                        && org_emphasis_may_close(source, end, parent);
                    for (from, to) in [(start, start + element.len), (end - element.len, end)] {
                        markup.push(Edit {
                            line: line_at(from),
                            start: from,
                            end: to,
                            text: translate.then_some(Cow::Borrowed(element.marker)),
                            literal: (!translate).then_some(LiteralKind::Text),
                            protect_pipes: None,
                            literals: Vec::new(),
                        });
                    }
                }
            }
            // Org reads `/usr/local/` as italics and `+x+` as strike-through,
            // which Markdown does not: show every such character as typed.
            Event::Text(_) if code_block.is_none() && heading.is_none() && link.is_none() => {
                let mut line = line_at(range.start);
                for (index, byte) in source.as_bytes()[range.clone()].iter().enumerate() {
                    let at = range.start + index;
                    if *byte == b'\n' {
                        line = line_at(at + 1);
                    } else if is_org_marker(*byte) {
                        markup.push(Edit {
                            line,
                            start: at,
                            end: at + 1,
                            text: None,
                            literal: Some(LiteralKind::Text),
                            protect_pipes: None,
                            literals: Vec::new(),
                        });
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak if heading.is_some() => {
                heading.as_mut().unwrap().2.push(' ');
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((start, level, title, id, mut literals, mut title_links)) =
                    heading.take()
                {
                    let end = line_at(range.end.saturating_sub(1));
                    let lead = title.len() - title.trim_start().len();
                    let title = title.trim();
                    literals.retain_mut(|span| {
                        span.0 = span.0.saturating_sub(lead);
                        span.1 = span.1.saturating_sub(lead);
                        span.0 < span.1 && span.1 <= title.len()
                    });
                    title_links.retain_mut(|(from, to, _)| {
                        *from = from.saturating_sub(lead);
                        *to = to.saturating_sub(lead);
                        *from < *to && *to <= title.len()
                    });
                    headings.push((
                        start,
                        end,
                        level,
                        title.to_owned(),
                        id,
                        literals,
                        title_links,
                    ));
                }
            }
            Event::End(TagEnd::Link) => {
                if let Some((start, end, destination, label, literals, title_start)) = link.take() {
                    if let Some(title_start) = title_start {
                        if !source[start..end].contains('\n')
                            && let Some(heading) = heading.as_mut()
                        {
                            let title_end = heading.2.len();
                            if title_start < title_end {
                                heading.5.push((title_start, title_end, destination));
                            }
                        }
                    } else {
                        links.push((start, end, destination, label, literals));
                    }
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let language = match kind {
                    CodeBlockKind::Fenced(language) => Some(
                        language
                            .split_whitespace()
                            .next()
                            .unwrap_or("text")
                            .to_owned(),
                    ),
                    CodeBlockKind::Indented => None,
                };
                code_block = Some((line_at(range.start), language));
            }
            Event::End(TagEnd::CodeBlock) => {
                let Some((start, language)) = code_block.take() else {
                    continue;
                };
                let mut end = line_at(range.end.saturating_sub(1));
                let (open, close, content) = match &language {
                    Some(language) => {
                        let opener = lines[start].trim_start();
                        let marker = opener.chars().next().unwrap_or('`');
                        let len = opener.chars().take_while(|ch| *ch == marker).count();
                        let closed = end > start && closes_fence(&lines[end], marker, len);
                        while !closed && end > start && is_blank(&lines[end]) {
                            end -= 1;
                        }
                        let close = if closed {
                            Some(end)
                        } else if lines.get(end + 1).is_some_and(|line| is_blank(line)) {
                            Some(end + 1)
                        } else if end + 1 == lines.len() && !append_end {
                            append_end = true;
                            Some(end + 1)
                        } else {
                            None
                        };
                        let content_end = if close == Some(end) { end } else { end + 1 };
                        (
                            close.map(|_| (start, format!("#+begin_src {language}"))),
                            close,
                            start + 1..content_end,
                        )
                    }
                    None => {
                        while end > start && is_blank(&lines[end]) {
                            end -= 1;
                        }
                        let wrap = item_depth == 0
                            && start > 0
                            && is_blank(&lines[start - 1])
                            && kinds[start - 1] == LineKind::Prose
                            && lines.get(end + 1).is_some_and(|line| is_blank(line));
                        (
                            wrap.then(|| (start - 1, "#+begin_example".to_owned())),
                            wrap.then_some(end + 1),
                            start..end + 1,
                        )
                    }
                };
                for line in content.clone() {
                    kinds[line] = LineKind::Literal;
                }
                if let (Some((open_line, begin)), Some(close)) = (open, close) {
                    // The marker keeps the fence's indentation, so a block in
                    // a list item stays inside the item.
                    let indent = lines[open_line].len() - lines[open_line].trim_start().len();
                    let indent = lines[open_line][..indent].to_owned();
                    lines[open_line] = format!("{indent}{begin}");
                    kinds[open_line] = LineKind::Literal;
                    let end_marker = if language.is_some() {
                        "#+end_src"
                    } else {
                        "#+end_example"
                    };
                    if close < lines.len() {
                        let indent = lines[close].len() - lines[close].trim_start().len();
                        let indent = lines[close][..indent].to_owned();
                        lines[close] = format!("{indent}{end_marker}");
                        kinds[close] = LineKind::Literal;
                    }
                    for line in content {
                        if language.is_none() {
                            let indent = lines[line]
                                .bytes()
                                .take(4)
                                .take_while(|b| *b == b' ')
                                .count();
                            lines[line].drain(..indent);
                        }
                        comma_escape(&mut lines[line]);
                    }
                } else {
                    kinds[start] = LineKind::Literal;
                    for line in content {
                        escape_literal_line(&mut lines[line]);
                    }
                }
            }
            Event::Start(Tag::MetadataBlock(kind)) => {
                let start = line_at(range.start);
                let end = line_at(range.end.saturating_sub(1));
                let end = if closes_fence(&lines[end], '-', 3)
                    || closes_fence(&lines[end], '+', 3)
                    || lines[end].trim() == "..."
                {
                    end
                } else {
                    end + 1
                };
                let language = match kind {
                    MetadataBlockKind::YamlStyle => "yaml",
                    MetadataBlockKind::PlusesStyle => "toml",
                };
                lines[start] = format!("#+begin_src {language}");
                for line in start..end.min(lines.len()) {
                    kinds[line] = LineKind::Literal;
                    if line > start {
                        comma_escape(&mut lines[line]);
                    }
                }
                if end < lines.len() {
                    lines[end] = "#+end_src".to_owned();
                    kinds[end] = LineKind::Literal;
                }
            }
            // A table in a block quote keeps its `>` markers and shows as
            // quote text; Org has no quoted tables.
            Event::Start(Tag::Table(_)) if quote_depth == 0 => {
                let start = line_at(range.start);
                let end = line_at(range.end.saturating_sub(1));
                for kind in kinds.iter_mut().take(end + 1).skip(start) {
                    *kind = LineKind::Table;
                }
                if start < end {
                    // The delimiter row becomes an Org rule line.
                    kinds[start + 1] = LineKind::Literal;
                    lines[start + 1] = org_table_rule(&lines[start + 1]);
                }
            }
            _ => {}
        }
    }
    drop(parser_stage);
    let mut heading_targets = StableHashMap::default();
    let mut slugs = StableHashMap::default();
    let mut title_counts: StableHashMap<&str, usize> = StableHashMap::default();
    for (_, _, _, title, _, _, _) in &headings {
        *title_counts.entry(title).or_insert(0) += 1;
    }
    for (start, _, _, title, id, _, _) in &headings {
        // A title search finds the first copy of a repeated title, so a
        // repeated heading is linked by its own line.
        let target = if title_counts[title.as_str()] > 1 {
            format!("line:{}", start + 1)
        } else {
            format!("*{title}")
        };
        heading_targets.insert(unique_slug(&mut slugs, title), target.clone());
        if let Some(id) = id {
            heading_targets.insert(id.to_owned(), target);
        }
    }
    let code_stage = crate::event_trace::startup_stage("markdown code-span resolution");
    let mut resolved = StableHashMap::default();
    let permit = WorkerPermit::current();
    let commit_root = path.and_then(|path| {
        permit.as_ref().map_or_else(
            || project_root(path),
            |permit| project_root_with_permit(path, permit).ok().flatten(),
        )
    });
    let mut edits: Vec<Edit> =
        Vec::with_capacity(links.len() + code_spans.len() + escapes.len() + markup.len());
    edits.append(&mut markup);
    for (start, end, label) in code_spans {
        let line_index = line_at(start);
        let one_line = !source[start..end].contains('\n');
        let target = path
            .filter(|_| {
                one_line
                    && line_index < lines.len()
                    && kinds[line_index] != LineKind::Literal
                    && !label.contains(char::is_whitespace)
            })
            .and_then(|path| {
                resolved
                    .entry(String::from(&*label))
                    .or_insert_with(|| {
                        markdown_code_file_target(path, commit_root.as_deref(), &label).or_else(
                            || {
                                commit_root
                                    .as_ref()
                                    .filter(|_| looks_like_commit(&label))
                                    .map(|root| {
                                        pere_core::rules::Pattern::commit_path(root, &label)
                                    })
                            },
                        )
                    })
                    .clone()
            });
        if let Some(target) = target {
            links.push((
                start,
                end,
                format!("file:{}", target.display()),
                label.into_string(),
                Vec::new(),
            ));
            continue;
        }
        // Any other code span is literal, one piece per line it covers;
        // the first piece holds the opening fence, the last the closing.
        let (open, close) = code_span_fences(&source[start..end]);
        let last_line = if one_line {
            line_index
        } else {
            line_at(end - 1)
        };
        let mut from = start;
        for line in line_index..=last_line.min(lines.len() - 1) {
            let line_end = starts[line] + raw_lines[line].trim_end_matches(['\r', '\n']).len();
            let to = end.min(line_end);
            if from < to {
                let open_here = if from == start {
                    open.min(to - from)
                } else {
                    0
                };
                let close_here = if to == end {
                    close.min(to - from - open_here)
                } else {
                    0
                };
                edits.push(Edit {
                    line,
                    start: from,
                    end: to,
                    // GFM removes a pipe's escaping backslash even inside
                    // a code span in a table. Keep all other code text and
                    // the fences as typed; the byte lengths of the fences
                    // stay unchanged when only interior escapes are removed.
                    text: (style == Escapes::Dropped
                        && kinds[line] == LineKind::Table
                        && source[from..to].contains("\\|"))
                    .then(|| Cow::Owned(source[from..to].replace("\\|", "|"))),
                    literal: Some(LiteralKind::Code {
                        open: u16::try_from(open_here).unwrap_or(u16::MAX),
                        close: u16::try_from(close_here).unwrap_or(u16::MAX),
                    }),
                    protect_pipes: None,
                    literals: Vec::new(),
                });
            }
            from = starts.get(line + 1).copied().unwrap_or(end).max(from);
            // Skip the continuation line's indentation.
            if let Some(next) = raw_lines.get(line + 1) {
                from += next.len() - next.trim_start_matches([' ', '\t']).len();
            }
        }
    }
    drop(code_stage);
    // A link over several lines stays as it is.
    let links = links
        .into_iter()
        .filter(|(start, end, _, _, _)| !source[*start..*end].contains('\n'));
    edits.extend(links.map(|(start, end, destination, label, literals)| {
        // A target of only dots names no file worth opening: keep the label as text.
        let mut protect_pipes = None;
        let mut label_start = 0;
        let (text, target) = markdown_org_link(&destination, label, &heading_targets);
        if let Some(target) = target {
            // In a table the target's pipes stay inside the link: they are
            // part of the destination, not cell boundaries.
            if kinds.get(line_at(start)) == Some(&LineKind::Table) && target.contains('|') {
                protect_pipes = Some(2..2 + target.len());
            }
            label_start = target.len() + 4;
        }
        Edit {
            line: line_at(start),
            start,
            end,
            text: Some(Cow::Owned(text)),
            literal: None,
            protect_pipes,
            literals: literals
                .into_iter()
                .map(|(from, to, kind)| (label_start + from, label_start + to, kind))
                .collect(),
        }
    }));
    if !edits.is_sorted_by_key(|edit| edit.start) {
        edits.sort_unstable_by_key(|edit| edit.start);
    }
    if !escapes.is_empty() {
        for escape in escapes {
            let inside = edits
                .partition_point(|edit| edit.start <= escape.start)
                .checked_sub(1)
                .is_some_and(|index| escape.start < edits[index].end);
            if !inside {
                edits.push(escape);
            }
        }
        edits.sort_unstable_by_key(|edit| edit.start);
    }
    // Apply the edits line by line, front to back, and record where each
    // literal lands: (line, from, to, kind) in the rewritten line.
    let mut line_literals: Vec<(usize, usize, usize, LiteralKind)> =
        Vec::with_capacity(edits.len());
    let mut edits = edits.into_iter().peekable();
    // A line is copied only once an edit changes its text; until then a
    // literal span keeps its source offsets. One buffer serves every copied
    // line: it swaps with the line, whose allocation becomes the next buffer.
    let mut rewritten = String::new();
    while let Some(first) = edits.next() {
        let line_index = first.line;
        let line_start = starts[line_index];
        let mut changed = false;
        let mut cursor = 0;
        let mut edit = Some(first);
        while let Some(Edit {
            line: _,
            start,
            end,
            text,
            literal,
            protect_pipes,
            literals,
        }) = edit
        {
            let from = start - line_start;
            let to = end - line_start;
            let skip = line_index >= lines.len()
                || kinds[line_index] == LineKind::Literal
                || from < cursor
                || to > lines[line_index].len();
            if !skip {
                let line = &lines[line_index];
                if text.is_some() && !changed {
                    changed = true;
                    rewritten.clear();
                    rewritten.reserve(line.len() + 16);
                    rewritten.push_str(&line[..cursor]);
                }
                let (at, end_at) = if changed {
                    rewritten.push_str(&line[cursor..from]);
                    let at = rewritten.len();
                    rewritten.push_str(text.as_deref().unwrap_or(&line[from..to]));
                    (at, rewritten.len())
                } else {
                    (from, to)
                };
                if let Some(kind) = literal {
                    line_literals.push((line_index, at, end_at, kind));
                }
                if let Some(range) = protect_pipes {
                    let target = &rewritten[at + range.start..at + range.end];
                    line_literals.extend(target.match_indices('|').map(|(pipe, _)| {
                        let pipe = at + range.start + pipe;
                        (line_index, pipe, pipe + 1, LiteralKind::Protected)
                    }));
                }
                line_literals.extend(
                    literals
                        .into_iter()
                        .map(|(from, to, kind)| (line_index, at + from, at + to, kind)),
                );
                cursor = to;
            }
            edit = edits.next_if(|next| next.line == line_index);
        }
        if changed {
            rewritten.push_str(&lines[line_index][cursor..]);
            std::mem::swap(&mut lines[line_index], &mut rewritten);
        }
    }
    // A comment block's lines show as typed in the comment face; one that
    // Org would read as syntax gets the prose escape first.
    for &line in &comment_lines {
        escape_literal_line(&mut lines[line]);
        let text = &lines[line];
        let start = text.len()
            - text
                .trim_start_matches([' ', '\t', MARKDOWN_PROSE_ESCAPE])
                .len();
        let end = text.trim_end().len();
        if start < end {
            line_literals.push((line, start, end, LiteralKind::Comment));
        }
    }
    if !comment_lines.is_empty() {
        line_literals.sort_unstable_by_key(|span| (span.0, span.1));
    }
    let mut heading_literals = Vec::new();
    for (start, end, level, title, _, literals, title_links) in headings {
        if start >= lines.len() {
            continue;
        }
        let (title, literals) =
            project_markdown_heading_links(&title, literals, title_links, &heading_targets);
        kinds[start] = LineKind::Heading;
        lines[start] = format!("{} {title}", "*".repeat(level));
        heading_literals.extend(
            literals
                .into_iter()
                .map(|(from, to, kind)| (start, level + 1 + from, level + 1 + to, kind)),
        );
        for line in start + 1..=end.min(lines.len().saturating_sub(1)) {
            lines[line].clear();
            kinds[line] = LineKind::Heading;
        }
    }
    // A heading line is rebuilt from its title: only its title's spans hold.
    if line_literals
        .iter()
        .any(|span| kinds[span.0] == LineKind::Heading)
    {
        line_literals.retain(|span| kinds[span.0] != LineKind::Heading);
    }
    if !heading_literals.is_empty() {
        line_literals.append(&mut heading_literals);
        line_literals.sort_unstable_by_key(|span| (span.0, span.1));
    }
    // Shift the spans of line `index` at or after byte `at` by `delta`.
    fn shift(spans: &mut [(usize, usize, usize, LiteralKind)], at: usize, delta: isize) {
        for span in spans.iter_mut().filter(|span| span.1 >= at) {
            span.1 = span.1.saturating_add_signed(delta);
            span.2 = span.2.saturating_add_signed(delta);
        }
    }
    let mut first_literal = 0;
    let mut lazy = lazy_lines.into_iter().peekable();
    for (index, (line, kind)) in lines.iter_mut().zip(&kinds).enumerate() {
        while lazy.next_if(|(lazy_line, _)| *lazy_line < index).is_some() {}
        let lazy_column = lazy
            .next_if(|(lazy_line, _)| *lazy_line == index)
            .map(|(_, column)| column);
        while line_literals
            .get(first_literal)
            .is_some_and(|span| span.0 < index)
        {
            first_literal += 1;
        }
        let count = line_literals[first_literal..]
            .iter()
            .take_while(|span| span.0 == index)
            .count();
        let spans = &mut line_literals[first_literal..first_literal + count];
        match kind {
            LineKind::Prose => {
                let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
                if let Some(column) = lazy_column.filter(|column| lead < *column) {
                    line.replace_range(..lead, &" ".repeat(column));
                    shift(spans, 0, column as isize - lead as isize);
                }
                let indent = line.bytes().take_while(|byte| *byte == b' ').count();
                let digits = line[indent..]
                    .bytes()
                    .take_while(u8::is_ascii_digit)
                    .count();
                // With the backslash kept the line starts with it, which
                // Org reads as no marker.
                let escaped_first = style == Escapes::Dropped
                    && spans.iter().any(|span| {
                        span.3 == LiteralKind::Escaped
                            && (span.1 == indent || span.1 == indent + digits)
                    });
                if !escaped_first && line[indent..].starts_with("* ") {
                    line.replace_range(indent..indent + 1, "-");
                }
                if let Some(at) = escape_org_prose(line, escaped_first) {
                    shift(spans, at, MARKDOWN_PROSE_ESCAPE.len_utf8() as isize);
                }
            }
            LineKind::Table => {
                let trimmed = line.trim();
                let end = line.trim_end().len();
                let literal_end = spans.iter().any(|span| span.1 < end && span.2 >= end);
                if !(trimmed.len() > 1
                    && trimmed.starts_with('|')
                    && trimmed.ends_with('|')
                    && !literal_end)
                {
                    let lead = line.len() - line.trim_start().len();
                    let pipe = if trimmed.starts_with('|') { 0 } else { 2 };
                    *line = org_table_row(line, literal_end);
                    shift(spans, 0, pipe - lead as isize);
                }
            }
            LineKind::Heading | LineKind::Literal => {}
        }
    }

    let mut prepared = String::with_capacity(source.len());
    let mut literals = Vec::with_capacity(line_literals.len());
    let mut spans = line_literals.into_iter().peekable();
    for (index, (raw, line)) in raw_lines.into_iter().zip(lines).enumerate() {
        let base = prepared.len();
        while let Some((_, from, to, kind)) = spans.next_if(|span| span.0 == index) {
            literals.push(LiteralSpan {
                start: base + from,
                end: base + to,
                kind,
            });
        }
        prepared.push_str(&line);
        if raw.ends_with('\n') {
            prepared.push('\n');
        }
    }
    if append_end {
        if !prepared.ends_with('\n') {
            prepared.push('\n');
        }
        prepared.push_str("#+end_src\n");
    }
    (prepared, literals)
}

/// The byte lengths of a Markdown code span's opening and closing fences:
/// its run of backticks and, when the text inside begins and ends with a
/// space and is not only spaces, that one padding space (CommonMark strips
/// it), so what is between the fences is the text the span shows.
fn code_span_fences(span: &str) -> (usize, usize) {
    let run = span.bytes().take_while(|byte| *byte == b'`').count();
    if span.len() < 2 * run {
        return (run.min(span.len()), 0);
    }
    let inner = &span[run..span.len() - run];
    let padded = inner.len() >= 2
        && inner.starts_with([' ', '\n'])
        && inner.ends_with([' ', '\n'])
        && !inner
            .bytes()
            .all(|byte| matches!(byte, b' ' | b'\n' | b'\r'));
    let pad = |space: bool| usize::from(padded && space);
    (
        run + pad(inner.starts_with(' ')),
        run + pad(inner.ends_with(' ')),
    )
}

/// A backticked word that reads as an abbreviated commit hash: 7 to 40
/// lowercase hex characters with at least one digit and one letter, so dates
/// such as `20260928` and words such as `deadbeef` or `facade` stay text.
/// Whether the commit exists is only checked when the link is followed, so
/// loading a file never runs Git.
fn looks_like_commit(label: &str) -> bool {
    (7..=40).contains(&label.len())
        && label
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && label.bytes().any(|byte| byte.is_ascii_digit())
        && label.bytes().any(|byte| byte.is_ascii_alphabetic())
}

pub(crate) fn project_root(path: &Path) -> Option<PathBuf> {
    project_root_with(path, || Ok(())).ok().flatten()
}

pub(crate) fn project_root_with_permit(
    path: &Path,
    permit: &crate::worker::WorkerPermit,
) -> Result<Option<PathBuf>, String> {
    project_root_with(path, || permit.check())
}

fn project_root_with(
    path: &Path,
    mut check: impl FnMut() -> Result<(), String>,
) -> Result<Option<PathBuf>, String> {
    let Some(mut ancestor) = path.parent() else {
        return Ok(None);
    };
    loop {
        check()?;
        if ancestor.join(".git").exists() {
            return Ok(Some(ancestor.to_owned()));
        }
        let Some(parent) = ancestor.parent() else {
            return Ok(None);
        };
        ancestor = parent;
    }
}

/// `.`, `..`, `...` and longer runs of dots, with optional surrounding
/// whitespace and trailing `/`: text that never makes a useful file link.
fn is_dot_path(text: &str) -> bool {
    let dots = text.trim().trim_end_matches('/');
    !dots.is_empty() && dots.bytes().all(|byte| byte == b'.')
}

fn markdown_code_file_target(
    current: &Path,
    root: Option<&Path>,
    label: &str,
) -> Option<std::path::PathBuf> {
    let clean = label.trim_matches('`');
    if clean.is_empty()
        || is_dot_path(clean)
        || clean.contains("::")
        || clean.contains('[')
        || clean.contains(']')
    {
        return None;
    }
    let candidate = if let Some(rest) = clean.strip_prefix("~/") {
        crate::paths::home_dir()?.join(rest)
    } else if Path::new(clean).is_absolute() {
        std::path::PathBuf::from(clean)
    } else {
        let parent = current.parent().unwrap_or(Path::new("."));
        let beside = parent.join(clean);
        if beside.is_file() {
            beside
        } else {
            root?.join(clean)
        }
    };
    candidate.is_file().then_some(candidate)
}

/// GitHub's heading anchor: lowercase letters and digits, `-` and `_` kept,
/// each space a `-`, other punctuation dropped.
fn markdown_slug(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    for ch in title.trim().chars() {
        if ch.is_alphanumeric() {
            slug.extend(ch.to_lowercase());
        } else if ch == '-' || ch == '_' {
            slug.push(ch);
        } else if ch == ' ' {
            slug.push('-');
        }
    }
    slug
}

/// GitHub numbers repeated anchors `intro`, `intro-1`, `intro-2`, the way
/// github-slugger does. `seen` holds every anchor handed out so far.
fn unique_slug(seen: &mut StableHashMap<String, usize>, title: &str) -> String {
    let original = markdown_slug(title);
    let mut result = original.clone();
    while seen.contains_key(&result) {
        let count = seen.entry(original.clone()).or_insert(0);
        *count += 1;
        result = format!("{original}-{count}");
    }
    seen.insert(result.clone(), 0);
    result
}

/// The Org link target of a Markdown destination. `headings` maps each
/// heading anchor to its target: a title search, or the heading's own line
/// when the title repeats.
fn markdown_link_target(destination: &str, headings: &StableHashMap<String, String>) -> String {
    if let Some(anchor) = destination.strip_prefix('#') {
        return headings
            .get(anchor)
            .cloned()
            .unwrap_or_else(|| format!("#{anchor}"));
    }
    if markdown_has_absolute_uri_scheme(destination) {
        return destination.to_owned();
    }
    if let Some((path, anchor)) = destination.split_once('#')
        && !path.is_empty()
        && !anchor.is_empty()
    {
        return format!("file:{path}::#{anchor}");
    }
    format!("file:{destination}")
}

/// Rebuilds heading titles with the same Org-link syntax used for body links.
fn project_markdown_heading_links(
    title: &str,
    literals: Vec<(usize, usize, LiteralKind)>,
    mut links: Vec<(usize, usize, String)>,
    headings: &StableHashMap<String, String>,
) -> (String, Vec<(usize, usize, LiteralKind)>) {
    if links.is_empty() {
        return (title.to_owned(), literals);
    }
    links.sort_unstable_by_key(|link| link.0);

    // Source and projected title offsets differ after each inserted Org link.
    // These tuples keep the source range, output start, label start and output
    // range needed to preserve literal spans from Markdown code or escapes.
    let mut maps = Vec::with_capacity(links.len());
    let mut projected = String::with_capacity(title.len());
    let mut source_cursor = 0;
    for (start, end, destination) in links {
        if start < source_cursor || start >= end || end > title.len() {
            continue;
        }
        let Some(label) = title.get(start..end) else {
            continue;
        };
        projected.push_str(&title[source_cursor..start]);
        let output_start = projected.len();
        let (replacement, target) =
            markdown_org_link(destination.as_str(), label.to_owned(), headings);
        let label_prefix = target.as_ref().map_or_default(|target| target.len() + 4);
        let replacement_len = replacement.len();
        projected.push_str(&replacement);
        maps.push((start, end, output_start, label_prefix, replacement_len));
        source_cursor = end;
    }
    projected.push_str(&title[source_cursor..]);

    let literals = literals
        .into_iter()
        .map(|(start, end, kind)| {
            (
                map_heading_link_offset(start, &maps, true),
                map_heading_link_offset(end, &maps, false),
                kind,
            )
        })
        .filter(|(start, end, _)| start < end && *end <= projected.len())
        .collect();
    (projected, literals)
}

fn markdown_org_link(
    destination: &str,
    label: String,
    headings: &StableHashMap<String, String>,
) -> (String, Option<String>) {
    if is_dot_path(destination) {
        (label, None)
    } else {
        let target = markdown_link_target(destination, headings);
        (format!("[[{target}][{label}]]"), Some(target))
    }
}

fn map_heading_link_offset(
    offset: usize,
    links: &[(usize, usize, usize, usize, usize)],
    is_start: bool,
) -> usize {
    let mut source_cursor = 0;
    let mut output_cursor = 0;
    for (start, end, output_start, label_prefix, replacement_len) in links {
        if offset < *start {
            return output_cursor + (offset - source_cursor);
        }
        output_cursor += start - source_cursor;
        if offset == *start && !is_start {
            return output_cursor;
        }
        if offset < *end {
            return output_start + label_prefix + (offset - start);
        }
        if offset == *end {
            if is_start {
                source_cursor = *end;
                output_cursor = output_start + replacement_len;
                continue;
            }
            return output_start + label_prefix + (end - start);
        }
        source_cursor = *end;
        output_cursor = output_start + replacement_len;
    }
    output_cursor + (offset - source_cursor)
}

/// CommonMark absolute URIs have a 2–32 byte ASCII scheme before the colon.
fn markdown_has_absolute_uri_scheme(destination: &str) -> bool {
    let Some(colon) = destination.find(':') else {
        return false;
    };
    let scheme = &destination.as_bytes()[..colon];
    (2..=32).contains(&scheme.len())
        && scheme[0].is_ascii_alphabetic()
        && scheme[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-'))
}

fn markdown_anchor_line(source: &str, anchor: &str) -> Option<usize> {
    let wanted = anchor.trim_prefix('#');
    let mut title = String::new();
    let mut start_line = None;
    let mut explicit_id = None;
    let mut slugs = StableHashMap::default();
    // Count newlines incrementally: headings arrive in source order.
    let mut counted = 0;
    let mut line = 1;
    for (event, range) in Parser::new_ext(source, markdown_options()).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { id, .. }) => {
                line += source.as_bytes()[counted..range.start]
                    .iter()
                    .filter(|byte| **byte == b'\n')
                    .count();
                counted = range.start;
                start_line = Some(line);
                title.clear();
                explicit_id = id.map(|id| id.into_string());
            }
            Event::Text(text) | Event::Code(text) if start_line.is_some() => title.push_str(&text),
            Event::End(TagEnd::Heading(_)) => {
                let slug = unique_slug(&mut slugs, &title);
                if (slug == wanted || explicit_id.as_deref() == Some(wanted))
                    && start_line.is_some()
                {
                    return start_line;
                }
                start_line = None;
            }
            _ => {}
        }
    }
    None
}

/// Byte ranges of Markdown fenced code blocks. A fence closes only on a line
/// of the same character, at least as long as the opener; an unclosed fence
/// runs to the end of the file.
fn markdown_fence_ranges(source: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut open: Option<(usize, u8, usize)> = None;
    let mut offset = 0;
    for raw in source.split_inclusive('\n') {
        let trimmed = raw.trim_start_matches(' ').trim_end();
        let fence = trimmed
            .as_bytes()
            .first()
            .copied()
            .filter(|byte| *byte == b'`' || *byte == b'~');
        let run =
            fence.map_or_default(|byte| trimmed.bytes().take_while(|next| *next == byte).count());
        match (open, fence) {
            (Some((start, marker, length)), Some(byte))
                if byte == marker && run >= length && trimmed.len() == run =>
            {
                ranges.push((start, offset + raw.len()));
                open = None;
            }
            (None, Some(byte)) if run >= 3 => open = Some((offset, byte, run)),
            _ => {}
        }
        offset += raw.len();
    }
    if let Some((start, _, _)) = open {
        ranges.push((start, source.len()));
    }
    ranges
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod preparation_diagnostic_tests;

#[cfg(test)]
mod foreground_tests;
