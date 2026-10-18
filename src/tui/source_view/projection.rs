//! Source adapter for the shared literal-row projector. Reflow owns geometry;
//! the syntax cache remains a width-independent buffer resource.
use super::super::entry_view::Retired;
use super::*;
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    pub width: usize,
    pub theme: u64,
    pub wrapped: bool,
    pub options: super::super::line_layout::WrapOptions,
}

/// Shared immutable geometry belongs to one resource/mode interpretation.
/// The UI probes without waiting; only workers may wait for another preparation.
pub(super) struct ProjectionCache {
    entries: Mutex<VecDeque<(Key, Arc<Slot>)>>,
    changed: Condvar,
}
struct Slot {
    state: Mutex<SlotState>,
    changed: Condvar,
}
enum SlotState {
    Empty,
    Preparing,
    Ready(Arc<LiteralProjection>),
}
struct Preparation<'a> {
    cache: &'a ProjectionCache,
    slot: &'a Slot,
    completed: bool,
}
impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        if !self.completed {
            *self
                .slot
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = SlotState::Empty;
            self.slot.changed.notify_all();
            self.cache.notify_capacity();
        }
    }
}
impl ProjectionCache {
    fn notify_capacity(&self) {
        // Capacity waiters inspect slots while holding the index mutex. Notify
        // under that mutex so their release-and-wait cannot lose this change.
        let _index = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.changed.notify_all();
    }
    pub(super) fn new() -> Arc<Retired<Self>> {
        Arc::new(Retired::new(Self {
            entries: Mutex::new(VecDeque::with_capacity(3)),
            changed: Condvar::new(),
        }))
    }
    pub(super) fn get(&self, key: Key) -> Option<Arc<LiteralProjection>> {
        let slot = self
            .entries
            .try_lock()
            .ok()?
            .iter()
            .find(|(stored, _)| *stored == key)
            .map(|(_, value)| value.clone())?;
        let state = slot.state.try_lock().ok()?;
        match &*state {
            SlotState::Ready(ready) => Some(ready.clone()),
            _ => None,
        }
    }
    pub(super) fn prepare(
        &self,
        source: &crate::resource::ResourceBytes,
        raw: &crate::resource::ResourceBytes,
        key: Key,
        syntax: Option<&'static dyn crate::mode::CommentLinks>,
        permit: &WorkerPermit,
    ) -> Result<Arc<LiteralProjection>, String> {
        let slot = loop {
            permit.check()?;
            let mut entries = self
                .entries
                .lock()
                .map_err(|_| "Source projection cache poisoned")?;
            if let Some((_, slot)) = entries.iter().find(|(stored, _)| *stored == key) {
                let slot = slot.clone();
                let mut state = slot
                    .state
                    .lock()
                    .map_err(|_| "Source projection slot poisoned")?;
                match &*state {
                    SlotState::Ready(ready) => return Ok(ready.clone()),
                    SlotState::Empty => {
                        *state = SlotState::Preparing;
                        drop(state);
                        break slot;
                    }
                    SlotState::Preparing => {
                        drop(state);
                        drop(entries);
                        let state = slot
                            .state
                            .lock()
                            .map_err(|_| "Source projection slot poisoned")?;
                        // Check under the same mutex as publication to avoid a
                        // lost notification between observing and waiting.
                        if matches!(*state, SlotState::Preparing) {
                            drop(
                                slot.changed
                                    .wait_timeout(state, Duration::from_millis(5))
                                    .map_err(|_| "Source projection wait poisoned")?,
                            );
                        }
                        continue;
                    }
                }
            }
            let replace = entries.iter().position(|(_, slot)| {
                !matches!(
                    *slot.state.lock().unwrap_or_else(|error| error.into_inner()),
                    SlotState::Preparing
                )
            });
            if entries.len() < 3 || replace.is_some() {
                let evicted = if entries.len() == 3 {
                    entries.remove(replace.expect("available cache slot"))
                } else {
                    None
                };
                let slot = Arc::new(Slot {
                    state: Mutex::new(SlotState::Preparing),
                    changed: Condvar::new(),
                });
                entries.push_back((key, slot.clone()));
                drop(entries);
                drop(evicted);
                break slot;
            }
            // In-flight slots are never evicted. Both the cache and outstanding
            // preparations stay bounded, and cancelled jobs leave this wait.
            drop(
                self.changed
                    .wait_timeout(entries, Duration::from_millis(5))
                    .map_err(|_| "Source projection capacity wait poisoned")?,
            );
        };
        let mut ownership = Preparation {
            cache: self,
            slot: &slot,
            completed: false,
        };
        // No mutex is held while preparing rows. Only the identical key waits;
        // distinct widths run concurrently under their existing worker permits.
        let prepared = Arc::new(LiteralProjection::prepare(
            source,
            raw,
            key.width,
            key.wrapped,
            key.options,
            syntax,
            Some(permit),
        )?);
        permit.check()?;
        *slot
            .state
            .lock()
            .map_err(|_| "Source projection slot poisoned")? = SlotState::Ready(prepared.clone());
        ownership.completed = true;
        slot.changed.notify_all();
        self.notify_capacity();
        Ok(prepared)
    }
    pub(super) fn remember(&self, key: Key, ready: Arc<LiteralProjection>) {
        let Ok(mut entries) = self.entries.try_lock() else {
            return;
        };
        if entries.iter().any(|(stored, _)| *stored == key) {
            return;
        }
        let replace = entries.iter().position(|(_, slot)| {
            slot.state
                .try_lock()
                .ok()
                .is_some_and(|state| !matches!(*state, SlotState::Preparing))
        });
        if entries.len() == 3 && replace.is_none() {
            return;
        }
        let evicted = if entries.len() == 3 {
            entries.remove(replace.expect("available cache slot"))
        } else {
            None
        };
        entries.push_back((
            key,
            Arc::new(Slot {
                state: Mutex::new(SlotState::Ready(ready)),
                changed: Condvar::new(),
            }),
        ));
        drop(entries);
        drop(evicted);
    }
}

/// Window styling overlays immutable shared source geometry.
#[derive(Default)]
pub(super) struct ProjectionLines {
    base: Option<Arc<Retired<Vec<buffer::LiteralLine>>>>,
    /// Line index of the first base line; a partial projection starts later.
    first: usize,
    styled: HashMap<usize, buffer::LiteralLine>,
}
impl ProjectionLines {
    pub(super) fn new(base: Arc<Retired<Vec<buffer::LiteralLine>>>, first: usize) -> Self {
        Self {
            base: Some(base),
            first,
            styled: HashMap::new(),
        }
    }
    pub(super) fn get(&self, index: usize) -> Option<&buffer::LiteralLine> {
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
    base: Option<Arc<Retired<HashMap<usize, CommentLinks>>>>,
    extra: HashMap<usize, CommentLinks>,
}
impl ProjectionLinks {
    pub(super) fn new(base: Arc<Retired<HashMap<usize, CommentLinks>>>) -> Self {
        Self {
            base: Some(base),
            extra: HashMap::new(),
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
    pub links: Arc<Retired<HashMap<usize, CommentLinks>>>,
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
        let mut links_by_line = HashMap::new();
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
    fn projection_cache_is_bounded_and_hit_lookup_never_waits_or_allocates() {
        let resource =
            crate::resource::ResourceData::new(b"first line\nsecond line\n".to_vec(), None);
        let cache = ProjectionCache::new();
        let key = Key {
            width: 40,
            theme: 0,
            wrapped: true,
            options: super::super::super::line_layout::WrapOptions::default(),
        };
        let first = cache
            .prepare(
                &resource.bytes,
                &resource.bytes,
                key,
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        let same = cache
            .prepare(
                &resource.bytes,
                &resource.bytes,
                key,
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(Arc::ptr_eq(&first, &cache.get(key).unwrap()));
            }
            let _held = cache.entries.lock().unwrap();
            for _ in 0..1024 {
                assert!(cache.get(key).is_none());
            }
        });
        assert_eq!(allocations, 0);
        for width in [41, 42, 43] {
            cache
                .prepare(
                    &resource.bytes,
                    &resource.bytes,
                    Key { width, ..key },
                    None,
                    &WorkerPermit::for_test(),
                )
                .unwrap();
        }
        assert!(cache.get(key).is_none());
        assert_eq!(cache.entries.lock().unwrap().len(), 3);
        assert_eq!(first.counts.as_ref(), &[1, 1]);
    }

    #[test]
    fn unrelated_keys_prepare_independently_and_failed_owner_releases_its_slot() {
        let resource = crate::resource::ResourceData::new(b"value = 1\n".to_vec(), None);
        let cache = ProjectionCache::new();
        let key = Key {
            width: 40,
            theme: 0,
            wrapped: true,
            options: super::super::super::line_layout::WrapOptions::default(),
        };
        cache
            .prepare(
                &resource.bytes,
                &resource.bytes,
                key,
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        let slot = cache.entries.lock().unwrap()[0].1.clone();
        *slot.state.lock().unwrap() = SlotState::Preparing;
        let failed_owner = Preparation {
            cache: &cache,
            slot: &slot,
            completed: false,
        };
        // Simulate one pending key while another width finishes. Neither the
        // cache-index mutex nor the pending slot mutex is held by its producer.
        let other = Key { width: 54, ..key };
        cache
            .prepare(
                &resource.bytes,
                &resource.bytes,
                other,
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        assert!(cache.get(key).is_none());
        assert!(cache.get(other).is_some());
        drop(failed_owner);
        cache
            .prepare(
                &resource.bytes,
                &resource.bytes,
                key,
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        assert!(
            cache.get(key).is_some(),
            "failure does not leave a permanent pending slot"
        );
    }

    #[test]
    fn full_inflight_cache_stays_bounded_and_worker_wait_obeys_deadline() {
        let resource = crate::resource::ResourceData::new(b"value = 1\n".to_vec(), None);
        let cache = ProjectionCache::new();
        let key = Key {
            width: 40,
            theme: 0,
            wrapped: true,
            options: super::super::super::line_layout::WrapOptions::default(),
        };
        for width in [40, 41, 42] {
            cache
                .prepare(
                    &resource.bytes,
                    &resource.bytes,
                    Key { width, ..key },
                    None,
                    &WorkerPermit::for_test(),
                )
                .unwrap();
        }
        for (_, slot) in cache.entries.lock().unwrap().iter() {
            *slot.state.lock().unwrap() = SlotState::Preparing;
        }
        let job_cache = cache.clone();
        let job = WorkerJob::spawn_with_deadline(
            "Projection capacity deadline",
            Duration::from_millis(30),
            move |permit| {
                job_cache
                    .prepare(
                        &resource.bytes,
                        &resource.bytes,
                        Key { width: 54, ..key },
                        None,
                        permit,
                    )
                    .map(|_| ())
            },
        );
        let until = Instant::now() + Duration::from_secs(5);
        let result = loop {
            if let Some(result) = job.poll() {
                break result;
            }
            assert!(
                Instant::now() < until,
                "capacity wait failed to release at its deadline"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(result.unwrap_err(), "timed out");
        assert_eq!(cache.entries.lock().unwrap().len(), 3);
        assert!(cache.get(Key { width: 54, ..key }).is_none());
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
