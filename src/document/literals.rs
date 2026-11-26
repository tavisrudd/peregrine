//! Literal annotations in prepared text coordinates.

use std::{ops::Range, sync::Arc};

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
    /// Relocate canonical annotations once when preparation inserts a prefix.
    pub(super) fn shift(
        &mut self,
        prefix: usize,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        if let Some(spans) = &mut self.spans {
            for span in Arc::make_mut(spans) {
                check()?;
                span.start += prefix;
                span.end += prefix;
            }
        }
        Ok(())
    }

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
