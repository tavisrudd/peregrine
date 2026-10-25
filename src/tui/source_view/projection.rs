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
        syntax: Option<&'static dyn crate::mode::CommentLinks>,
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
    pub(super) fn set(&mut self, index: usize, line: buffer::LiteralLine) {
        self.styled.insert(index, line);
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
}

impl LiteralProjection {
    pub fn prepare(
        source: &crate::resource::ResourceBytes,
        raw_source: &crate::resource::ResourceBytes,
        width: usize,
        wrapped: bool,
        options: crate::tui::line_layout::WrapOptions,
        syntax: Option<&'static dyn crate::mode::CommentLinks>,
        permit: Option<&WorkerPermit>,
    ) -> Result<Self, String> {
        Self::prepare_lines(
            source, raw_source, width, wrapped, options, syntax, permit, None,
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
        syntax: Option<&'static dyn crate::mode::CommentLinks>,
        starts: &[usize],
        lines: std::ops::Range<usize>,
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
        syntax: Option<&'static dyn crate::mode::CommentLinks>,
        permit: Option<&WorkerPermit>,
        window: Option<(std::ops::Range<usize>, &[usize])>,
    ) -> Result<Self, String> {
        let mut lines = Vec::new();
        let mut line_columns = Vec::new();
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
        let text = source.text().unwrap_or("");
        let raw_text = raw_source.text().unwrap_or("");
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
        let counts = match &window {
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
        Ok(Self {
            lines: Arc::new(Retired::new(lines)),
            columns: Arc::new(Retired::new(line_columns)),
            first,
            counts: Arc::new(counts),
            links: Arc::new(Retired::new(links_by_line)),
            width,
            wrapped,
            options,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_projection_cache_shares_one_preparation_per_geometry() {
        let resource =
            crate::resource::ResourceData::new(b"first line\nsecond line\n".to_vec(), None);
        let cache = ProjectionCache::new();
        let key = Key {
            width: 40,
            theme: 0,
            wrapped: true,
            options: super::super::super::line_layout::WrapOptions::default(),
        };
        let prepare = |key| {
            cache
                .prepare_projection(
                    &resource.bytes,
                    &resource.bytes,
                    key,
                    None,
                    &WorkerPermit::for_test(),
                )
                .unwrap()
        };
        let first = prepare(key);
        assert!(Arc::ptr_eq(&first, &prepare(key)));
        assert!(Arc::ptr_eq(&first, &cache.get(&key).unwrap()));
        assert_eq!(first.counts.as_ref(), &[1, 1]);
        for width in [41, 42, 43] {
            prepare(Key { width, ..key });
        }
        assert!(cache.get(&key).is_none(), "three keys are retained");
    }

    #[test]
    fn shared_geometry_does_not_share_window_styling() {
        let resource = crate::resource::ResourceData::new(b"original\n".to_vec(), None);
        let prepared = LiteralProjection::prepare(
            &resource.bytes,
            &resource.bytes,
            40,
            true,
            super::super::super::line_layout::WrapOptions::default(),
            None,
            None,
        )
        .unwrap();
        let mut first = ProjectionLines::new(prepared.lines.clone(), 0);
        let second = ProjectionLines::new(prepared.lines.clone(), 0);
        first.set(0, buffer::LiteralLine::project("styled replacement", 40));
        assert_eq!(ov_text::strip_ansi(&second[0].rows[0].text), "original");
        assert_eq!(
            ov_text::strip_ansi(&first[0].rows[0].text),
            "styled replacement"
        );
        assert_eq!(
            ov_text::strip_ansi(&prepared.lines[0].rows[0].text),
            "original"
        );
    }
}

#[cfg(test)]
mod attribution {
    use super::*;
    /// Attribution only: includes real glyph, producer-proof and row allocation
    /// work, but excludes loading, syntax, scheduling and terminal presentation.
    #[test]
    #[ignore = "manual cold source projection attribution"]
    fn source_projection_profile() {
        let path = std::env::var_os("OV_PROJECTION_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tui.rs"));
        let bytes = std::fs::read(path).expect("read projection fixture");
        let text = std::str::from_utf8(&bytes).expect("UTF-8 projection fixture");
        let offsets: Vec<_> = text
            .split_inclusive('\n')
            .scan(0usize, |offset, line| {
                let start = *offset;
                *offset += line.len();
                Some(start..*offset)
            })
            .collect();
        assert!(offsets.len() > 128, "fixture needs more than two viewports");
        let end = offsets.len();
        for (name, range) in [
            ("head64", 0..offsets[63].end),
            ("tail64", offsets[end - 64].start..bytes.len()),
            ("half", 0..offsets[end / 2 - 1].end),
            ("full", 0..bytes.len()),
        ] {
            let resource = crate::resource::ResourceData::new(bytes[range].to_vec(), None);
            let permit = WorkerPermit::for_test();
            for (width, wrapped) in [(100, true), (49, true), (50, true), (128, false)] {
                for round in 0..3 {
                    let cpu = crate::alloc_count::thread_cpu_time();
                    let start = Instant::now();
                    let (projection, allocations) = crate::alloc_count::count_allocations(|| {
                        LiteralProjection::prepare(
                            &resource.bytes,
                            &resource.bytes,
                            width,
                            wrapped,
                            super::super::super::line_layout::WrapOptions::default(),
                            crate::mode::mode_for(Path::new("fixture.rs")).comment_links(),
                            Some(&permit),
                        )
                        .unwrap()
                    });
                    let elapsed = start.elapsed();
                    let cpu = crate::alloc_count::thread_cpu_time() - cpu;
                    let rows: usize = projection.counts.iter().sum();
                    println!(
                        "projection case={name} bytes={} lines={} width={width} wrapped={wrapped} round={round} rows={rows} allocations={allocations} wall_us={} cpu_us={}",
                        resource.bytes.len(), projection.lines.len(), elapsed.as_micros(), cpu.as_micros()
                    );
                    std::hint::black_box(&projection);
                    drop(projection);
                }
            }
        }
    }
}
