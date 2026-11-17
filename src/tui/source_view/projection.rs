//! Source adapter for the shared literal-row projector. Reflow owns geometry;
//! the syntax cache remains a width-independent buffer resource.
use super::super::entry_view::Retired;
use super::super::preparation::retained::RetainedCache;
use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static METADATA_LINES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
pub(super) fn record_metadata_lines(lines: usize) {
    METADATA_LINES.with(|count| count.set(count.get() + lines));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    pub width: usize,
    pub theme: u64,
    pub wrapped: bool,
    pub options: super::super::line_layout::WrapOptions,
}

/// Shared immutable geometry belongs to one resource/mode interpretation,
/// retained by the shared width-keyed cache. Three keys cover a split's two
/// adjacent widths and the width before it.
pub(super) type ProjectionCache = RetainedCache<Key, LiteralProjection>;
impl RetainedCache<Key, LiteralProjection> {
    pub(super) fn new() -> Arc<Retired<Self>> {
        Self::with_capacity(3)
    }
    pub(super) fn prepare_projection(
        &self,
        source: &crate::resource::ResourceBytes,
        raw: &crate::resource::ResourceBytes,
        key: Key,
        syntax: Option<&'static dyn pere_core::mode::CommentLinks>,
        permit: &WorkerPermit,
    ) -> Result<Arc<LiteralProjection>, String> {
        self.prepare(key, permit, || {
            LiteralProjection::prepare(
                source,
                raw,
                key.width,
                key.wrapped,
                key.options,
                syntax,
                Some(permit),
            )
        })
    }
}

/// Ordinary reflow shares cached geometry; failed-request recovery also
/// prepares the window owner's dense bookkeeping off the UI thread.
pub(super) struct Reflow {
    pub projection: Arc<LiteralProjection>,
    pub window: Option<WindowAdoption>,
    // Last field: observe projection/count destruction after its other owners.
    #[cfg(test)]
    pub drop_probe: Option<DropProbe>,
}
#[cfg(test)]
pub(super) struct DropProbe(pub Box<dyn FnOnce() + Send>);
#[cfg(test)]
impl Drop for DropProbe {
    fn drop(&mut self) {
        (std::mem::replace(&mut self.0, Box::new(|| {})))();
    }
}
impl From<Arc<LiteralProjection>> for Retired<Reflow> {
    fn from(projection: Arc<LiteralProjection>) -> Self {
        Retired::new(Reflow {
            projection,
            window: None,
            #[cfg(test)]
            drop_probe: None,
        })
    }
}

pub(super) struct WindowAdoption {
    pub rows: Retired<WindowRows>,
    pub folds: u64,
    pub outline: u64,
    pub theme: u64,
    pub zoom: Option<(usize, usize)>,
}
pub(super) struct WindowRows {
    pub visible: VisibleLines,
    pub styled: Vec<bool>,
    pub versions: Vec<u64>,
}

/// Neutral source facts, shared by every width and mode-capability consumer.
/// Each physical line is scanned once while its immutable interpretation loads.
pub(super) fn link_candidates(source: &[u8], starts: &[usize]) -> Vec<bool> {
    starts
        .iter()
        .enumerate()
        .map(|(index, &start)| {
            let end = starts.get(index + 1).copied().unwrap_or(source.len());
            may_hold_link(&source[start..end])
        })
        .collect()
}

/// Window styling overlays immutable shared source geometry.
#[derive(Default)]
pub(super) struct ProjectionLines {
    base: Option<Arc<Retired<Vec<buffer::LiteralLine>>>>,
    /// Line index of the first base line; a partial projection starts later.
    first: usize,
    styled: IndexMap<buffer::LiteralLine>,
    /// Enabled only by the kept-row regression, outside allocation counting.
    #[cfg(test)]
    pub(super) lookup_counts: Option<Vec<std::cell::Cell<usize>>>,
}
impl ProjectionLines {
    pub(super) fn new(base: Arc<Retired<Vec<buffer::LiteralLine>>>, first: usize) -> Self {
        Self {
            base: Some(base),
            first,
            styled: IndexMap::default(),
            #[cfg(test)]
            lookup_counts: None,
        }
    }
    pub(super) fn get(&self, index: usize) -> Option<&buffer::LiteralLine> {
        #[cfg(test)]
        if let Some(count) = self
            .lookup_counts
            .as_ref()
            .and_then(|counts| counts.get(index))
        {
            count.set(count.get() + 1);
        }
        self.styled
            .get(&index)
            .or_else(|| self.base.as_ref()?.get(index.checked_sub(self.first)?))
    }
    #[cfg(test)]
    pub(super) fn first(&self) -> Option<&buffer::LiteralLine> {
        self.get(0)
    }
    pub(super) fn is_empty(&self) -> bool {
        self.base.as_ref().is_none_or(|base| base.is_empty())
    }
    #[cfg(test)]
    pub(super) fn styled_len(&self) -> usize {
        self.styled.len()
    }
    pub(super) fn set(&mut self, index: usize, line: buffer::LiteralLine) {
        self.styled.insert(index, line);
    }
    pub(super) fn retain_chunks(
        &mut self,
        chunks: &IndexMap<Arc<Vec<String>>>,
        styled: &mut [bool],
        versions: &mut [u64],
    ) {
        let removed: Vec<_> = self
            .styled
            .extract_if(|index, _| !chunks.contains_key(&(index / CHUNK)))
            .map(|(index, line)| {
                styled[index] = false;
                versions[index] = versions[index].wrapping_add(1);
                line
            })
            .collect();
        if !removed.is_empty() {
            drop(Retired::new(removed));
        }
    }
}
impl std::ops::Index<usize> for ProjectionLines {
    type Output = buffer::LiteralLine;
    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("source projection row")
    }
}
impl Drop for ProjectionLines {
    fn drop(&mut self) {
        if !self.styled.is_empty() {
            drop(Retired::new(std::mem::take(&mut self.styled)));
        }
    }
}

#[derive(Default)]
pub(super) struct ProjectionLinks {
    base: Option<Arc<Retired<IndexMap<CommentLinks>>>>,
    extra: IndexMap<CommentLinks>,
}
impl ProjectionLinks {
    pub(super) fn new(base: Arc<Retired<IndexMap<CommentLinks>>>) -> Self {
        Self {
            base: Some(base),
            extra: IndexMap::default(),
        }
    }
    pub(super) fn get(&self, line: &usize) -> Option<&CommentLinks> {
        self.extra
            .get(line)
            .or_else(|| self.base.as_ref()?.get(line))
    }
    pub(super) fn contains_key(&self, line: &usize) -> bool {
        self.get(line).is_some()
    }
    pub(super) fn insert(&mut self, line: usize, links: CommentLinks) {
        self.extra.insert(line, links);
    }
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.base.as_ref().is_none_or(|base| base.is_empty()) && self.extra.is_empty()
    }
}
impl Drop for ProjectionLinks {
    fn drop(&mut self) {
        if !self.extra.is_empty() {
            drop(Retired::new(std::mem::take(&mut self.extra)));
        }
    }
}
impl std::ops::Index<&usize> for ProjectionLinks {
    type Output = CommentLinks;
    fn index(&self, line: &usize) -> &Self::Output {
        self.get(line).expect("source comment links")
    }
}

/// Source column hints of each projected line, from the first line index.
type ColumnHints = (Arc<Retired<Vec<Vec<usize>>>>, usize);
#[derive(Default)]
pub(super) struct ProjectionColumns(Option<ColumnHints>);
impl ProjectionColumns {
    pub(super) fn new(columns: Arc<Retired<Vec<Vec<usize>>>>, first: usize) -> Self {
        Self(Some((columns, first)))
    }
    pub(super) fn get(&self, line: usize) -> Option<&Vec<usize>> {
        let (columns, first) = self.0.as_ref()?;
        columns.get(line.checked_sub(*first)?)
    }
}

pub(super) struct LiteralProjection {
    /// Projected lines from line index `first`: every line, or for a partial
    /// projection only a window of them.
    pub lines: Arc<Retired<Vec<buffer::LiteralLine>>>,
    pub columns: Arc<Retired<Vec<Vec<usize>>>>,
    pub first: usize,
    /// Display rows of every line; one for each line outside a partial window.
    pub counts: Arc<Vec<usize>>,
    pub links: Arc<Retired<IndexMap<CommentLinks>>>,
    pub width: usize,
    pub wrapped: bool,
    pub options: crate::tui::line_layout::WrapOptions,
    /// The requested opening line index and whether its row count is exact.
    pub opening: Option<(usize, bool)>,
}

impl LiteralProjection {
    pub fn prepare(
        source: &crate::resource::ResourceBytes,
        raw_source: &crate::resource::ResourceBytes,
        width: usize,
        wrapped: bool,
        options: crate::tui::line_layout::WrapOptions,
        syntax: Option<&'static dyn pere_core::mode::CommentLinks>,
        permit: Option<&WorkerPermit>,
    ) -> Result<Self, String> {
        Self::prepare_lines(
            source, raw_source, width, wrapped, options, syntax, permit, None, None,
        )
    }

    /// Whether every line is projected, not only a window.
    pub fn complete(&self) -> bool {
        self.first == 0 && self.lines.len() == self.counts.len()
    }

    /// The projected line indices.
    pub fn window(&self) -> std::ops::Range<usize> {
        self.first..self.first + self.lines.len()
    }

    /// Project only `lines` of a source with `starts.len()` lines, where
    /// `starts` holds each line's byte offset, shared by both texts. Other
    /// lines count one row each until a complete projection replaces this.
    #[allow(clippy::too_many_arguments)] // `prepare`'s inputs plus the window
    pub fn prepare_window(
        source: &crate::resource::ResourceBytes,
        raw_source: &crate::resource::ResourceBytes,
        width: usize,
        wrapped: bool,
        options: crate::tui::line_layout::WrapOptions,
        syntax: Option<&'static dyn pere_core::mode::CommentLinks>,
        starts: &[usize],
        lines: std::ops::Range<usize>,
        opening: Option<usize>,
    ) -> Self {
        let lines = lines.start.min(starts.len())..lines.end.min(starts.len());
        Self::prepare_lines(
            source,
            raw_source,
            width,
            wrapped,
            options,
            syntax,
            None,
            Some((lines, starts)),
            opening,
        )
        .expect("synchronous projection cannot be cancelled")
    }

    #[allow(clippy::too_many_arguments)] // `prepare`'s inputs plus the window
    fn prepare_lines(
        source: &crate::resource::ResourceBytes,
        raw_source: &crate::resource::ResourceBytes,
        width: usize,
        wrapped: bool,
        options: crate::tui::line_layout::WrapOptions,
        syntax: Option<&'static dyn pere_core::mode::CommentLinks>,
        permit: Option<&WorkerPermit>,
        window: Option<(std::ops::Range<usize>, &[usize])>,
        opening: Option<usize>,
    ) -> Result<Self, String> {
        let text = source.text().unwrap_or("");
        let raw_text = raw_source.text().unwrap_or("");
        // Reserve the line arrays once: a window knows its length, and a
        // whole-file projection counts newlines (a memchr scan, far cheaper
        // than projecting) instead of doubling its way up.
        let line_count = match &window {
            Some((range, _)) => range.len(),
            None => {
                let bytes = text.as_bytes();
                memchr::memchr_iter(b'\n', bytes).count()
                    + usize::from(bytes.last().is_some_and(|last| *last != b'\n'))
            }
        };
        let mut lines = Vec::with_capacity(line_count);
        let mut line_columns = Vec::with_capacity(line_count);
        let mut links_by_line = IndexMap::default();
        let mut projector = buffer::LiteralProjector::new(width, options, wrapped);
        let (first, take, offset) = match &window {
            Some((range, starts)) => (
                range.start,
                range.len(),
                starts.get(range.start).copied().unwrap_or(0),
            ),
            None => (0, usize::MAX, 0),
        };
        let mut raw_lines = raw_text.get(offset..).unwrap_or("").split_inclusive('\n');
        let window_lines = text.get(offset..).unwrap_or("").lines().take(take);
        for (index, raw) in (first..).zip(window_lines) {
            if let Some(permit) = permit {
                permit.check()?;
            }
            let physical = raw_lines.next().unwrap_or("");
            let (projected, links) =
                CommentLinks::project_line(&mut projector, raw, physical, syntax, || {
                    permit.map_or(Ok(()), WorkerPermit::check)
                })?;
            let mut columns = Vec::with_capacity(projected.rows.len());
            let mut part = 0;
            let mut column = 0;
            for (source, glyph) in source_glyphs(raw, &links.hidden) {
                let next = advance_glyph(column, glyph);
                while part < projected.rows.len() && projected.rows[part].columns.start < next {
                    columns.push(source);
                    part += 1;
                }
                column = next;
            }
            columns.resize(projected.rows.len(), raw.chars().count() + 1);
            line_columns.push(columns);
            lines.push(projected);
            if !links.is_empty() {
                links_by_line.insert(index + 1, links);
            }
        }
        let mut counts: Vec<usize> = match &window {
            Some((_, starts)) => {
                #[cfg(test)]
                record_metadata_lines(starts.len());
                let mut counts = vec![1; starts.len()];
                for (count, line) in counts[first..].iter_mut().zip(&lines) {
                    *count = line.rows.len();
                }
                counts
            }
            None => lines.iter().map(|line| line.rows.len()).collect(),
        };
        let opening = opening.and_then(|index| {
            let (range, starts) = window.as_ref()?;
            let start = *starts.get(index)?;
            let end = starts.get(index + 1).copied().unwrap_or(text.len());
            if range.contains(&index) {
                return Some((index, true));
            }
            // Match the bounded viewport preparation's whole-line limit.
            if end.saturating_sub(start) > PARTIAL_PROJECTION_BYTES / 2 {
                return Some((index, false));
            }
            let display = text.get(start..end)?.lines().next().unwrap_or("");
            let physical = raw_text.get(start..end)?;
            let (line, _) =
                CommentLinks::project_line(&mut projector, display, physical, syntax, || Ok(()))
                    .expect("bounded opening projection cannot be cancelled");
            counts[index] = line.rows.len();
            Some((index, true))
        });
        Ok(Self {
            lines: Arc::new(Retired::new(lines)),
            columns: Arc::new(Retired::new(line_columns)),
            first,
            counts: Arc::new(counts),
            links: Arc::new(Retired::new(links_by_line)),
            width,
            wrapped,
            options,
            opening,
        })
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod attribution;
