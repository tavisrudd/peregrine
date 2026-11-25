//! Bounded byte authority for the successfully presented body cells.
use super::{buffer_store::BufferId, canvas::Rect, window::WindowRef};
use crate::position::{Affinity, SnapshotPosition};
use crate::provenance;

use crate::{document::prepared_text::PreparedRevision, resource::ResourceBytes};
use std::{
    num::{NonZeroU16, NonZeroUsize},
    ops::Range,
    sync::Arc,
};

#[derive(Clone)]
pub(super) enum Snapshot {
    Prepared(PreparedRevision),
    Literal {
        display: Arc<ResourceBytes>,
        raw: Arc<crate::resource::ResourceData>,
    },
}
impl Snapshot {
    pub(super) fn position_byte(&self, position: &SnapshotPosition) -> Option<usize> {
        match (self, position) {
            (Self::Prepared(revision), SnapshotPosition::Prepared(point))
                if revision == point.revision() =>
            {
                Some(point.byte())
            }
            (Self::Literal { raw, .. }, SnapshotPosition::Literal(point))
                if point.belongs_to(raw) =>
            {
                Some(point.byte())
            }
            _ => None,
        }
    }
    pub(super) fn text(&self, range: Range<usize>) -> Option<&str> {
        match self {
            Self::Prepared(revision) => revision.text(range),
            Self::Literal { raw, .. } => raw.text().ok()?.get(range),
        }
    }
    pub(super) fn copied_range(
        &self,
        range: Range<usize>,
    ) -> Option<(&Arc<crate::resource::ResourceData>, Range<usize>)> {
        match self {
            Self::Prepared(revision) => revision.copied_range(range),
            Self::Literal { raw, .. } => {
                (range.start < range.end && range.end <= raw.bytes.len()).then_some((raw, range))
            }
        }
    }
}
impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Prepared(a), Self::Prepared(b)) => a == b,
            (
                Self::Literal {
                    display: a,
                    raw: ar,
                },
                Self::Literal {
                    display: b,
                    raw: br,
                },
            ) => Arc::ptr_eq(a, b) && Arc::ptr_eq(ar, br),
            _ => false,
        }
    }
}
impl Eq for Snapshot {}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Witness {
    pub window: WindowRef,
    pub buffer: BufferId,
    pub snapshot: Snapshot,
    pub body: Rect,
    pub top: usize,
    pub layout: u64,
    pub folds: u64,
    pub scope: Option<usize>,
}
/// A frame captures this once from the selected window, never from a row.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct RegionPaint {
    pub witness: Witness,
    pub bytes: Range<usize>,
}
/// Pixel identity also serves provisional previews, without granting source
/// authority until a real buffer owner is present.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PaintWitness {
    pub window: WindowRef,
    pub buffer: Option<BufferId>,
    pub snapshot: Snapshot,
    pub body: Rect,
    pub top: usize,
    pub layout: u64,
    pub folds: u64,
    pub scope: Option<usize>,
}
impl PaintWitness {
    pub fn proven(&self) -> Option<Witness> {
        Some(Witness {
            window: self.window,
            buffer: self.buffer?,
            snapshot: self.snapshot.clone(),
            body: self.body,
            top: self.top,
            layout: self.layout,
            folds: self.folds,
            scope: self.scope,
        })
    }
}
#[derive(Clone)]
pub(super) struct SearchPaint(pub Arc<super::search_ui::SourceHighlights>);
impl PartialEq for SearchPaint {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for SearchPaint {}
#[derive(Clone, Copy)]
pub(super) enum ViewportTop {
    Exact,
    Ignore,
}
/// Everything that decided one window's body cells apart from point, as a
/// value. A frame keeps the body cells it last presented only when this and
/// the frame's own inputs equal that frame's record; any difference repaints
/// the whole body.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct BodyPaint {
    /// Window, buffer snapshot, body rectangle, top, projection, folds and
    /// narrowing scope.
    pub witness: PaintWitness,
    pub decoration: Option<super::current_line::CurrentLineFrame>,
    pub search: Option<SearchPaint>,
    /// The link under the pointer, as (window row, first column, end column).
    pub hover: Option<(usize, usize, usize)>,
    /// View-owned revisions of the rest of what its rows show: installed
    /// background styling and display settings outside the witness.
    pub revisions: [u64; 6],
}

impl BodyPaint {
    fn same_base(&self, other: &Self, top: ViewportTop) -> bool {
        let same_witness = match top {
            ViewportTop::Exact => self.witness == other.witness,
            ViewportTop::Ignore => {
                let mut witness = self.witness.clone();
                witness.top = other.witness.top;
                witness == other.witness
            }
        };
        same_witness
            && self.search == other.search
            && self.hover == other.hover
            && self.revisions == other.revisions
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PaintRole {
    Divider,
    Header,
    Modeline,
    Echo,
    Tree,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TextOptions {
    pub prompt: bool,
    pub cursor: usize,
    pub suppressed_attrs: u16,
    pub gap: usize,
    pub styled: bool,
    pub position_phase: Option<usize>,
    pub mtime_phase: Option<usize>,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct TextPaint {
    pub texts: [String; 6],
    pub present: [bool; 6],
    pub options: TextOptions,
    pub faces: [Option<crate::faces::FaceId>; 2],
}
#[derive(Clone, Default)]
pub(super) struct PaintOwner(Arc<()>);
impl PartialEq for PaintOwner {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for PaintOwner {}
#[derive(Clone, PartialEq, Eq)]
pub(super) enum ChromePaint {
    Revision(u64),
    FrameDivider { revision: u64, hot: bool },
    Producer { owner: PaintOwner, revision: u64 },
    Pane(BodyPaint),
    Text(TextPaint),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PaintScope {
    Frame(super::window::FrameId),
    Window(WindowRef),
}
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Paint {
    Body(BodyPaint),
    Chrome {
        owner: PaintScope,
        role: PaintRole,
        rect: Rect,
        identity: ChromePaint,
    },
}

/// One producer region, accepted transactionally with its cells.
#[derive(Clone)]
pub(super) struct PaintRecord {
    pub paint: Paint,
    pub layout: super::window::FrameLayout,
    /// Face generation the rows were painted in.
    pub theme: u64,
    /// Canvas colour and cluster identity generation of the painted cells.
    pub generation: u64,
    /// Point's frame row, painted again by the next frame that keeps the body.
    pub point_row: Option<usize>,
    pub chrome_hot: bool,
    pub region: Option<Range<usize>>,
}
impl PaintRecord {
    pub fn body(&self) -> Option<&BodyPaint> {
        match &self.paint {
            Paint::Body(body) => Some(body),
            Paint::Chrome { .. } => None,
        }
    }
    pub fn rect(&self) -> Rect {
        match self.paint {
            Paint::Body(_) => self.layout.rects.body,
            Paint::Chrome { rect, .. } => rect,
        }
    }
    /// Whether `other` paints the same body cells, wherever point is.
    pub(super) fn same_cells(&self, other: &Self) -> bool {
        self.same_cells_with_top(other, ViewportTop::Exact)
    }

    fn same_cells_with_top(&self, other: &Self, top: ViewportTop) -> bool {
        (match (&self.paint, &other.paint) {
            (Paint::Body(left), Paint::Body(right)) => left.same_base(right, top),
            _ => self.paint == other.paint,
        }) && (if matches!(
            self.paint,
            Paint::Chrome {
                role: PaintRole::Echo,
                ..
            } | Paint::Chrome {
                identity: ChromePaint::FrameDivider { .. },
                ..
            }
        ) {
            true
        } else if matches!(
            self.paint,
            Paint::Chrome {
                role: PaintRole::Modeline,
                ..
            }
        ) {
            // The minibuffer owns input without changing this window's band.
            self.layout.active == other.layout.active && self.chrome_hot == other.chrome_hot
        } else if matches!(self.paint, Paint::Chrome { .. }) {
            self.layout.active == other.layout.active
                && self.layout.input_active == other.layout.input_active
                && self.layout.tree == other.layout.tree
                && self.chrome_hot == other.chrome_hot
        } else {
            self.layout == other.layout
        }) && self.theme == other.theme
            && self.generation == other.generation
            && self.region == other.region
    }
}

/// Corresponding frame rows in two viewports of one unchanged projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BodyOverlap {
    pub accepted: usize,
    pub current: usize,
    pub len: usize,
}

impl BodyOverlap {
    pub fn map_row(self, row: usize) -> Option<usize> {
        let offset = row.checked_sub(self.accepted)?;
        (offset < self.len)
            .then(|| self.current.checked_add(offset))
            .flatten()
    }

    pub fn source_row(self, row: usize) -> Option<usize> {
        Self {
            accepted: self.current,
            current: self.accepted,
            len: self.len,
        }
        .map_row(row)
    }

    /// Prove correspondence without granting authority to either row range.
    /// The caller must still check coverage and accepted surface ownership.
    pub fn between(accepted: &PaintRecord, current: &PaintRecord) -> Option<Self> {
        let old = accepted.body()?;
        let new = current.body()?;
        if !accepted.same_cells_with_top(current, ViewportTop::Ignore)
            || old.hover.is_some()
            || new.hover.is_some()
        {
            return None;
        }
        let body = new.witness.body;
        let start = old.witness.top.max(new.witness.top);
        let end = old
            .witness
            .top
            .checked_add(body.height)?
            .min(new.witness.top.checked_add(body.height)?);
        if start >= end || old.witness.top == new.witness.top {
            return None;
        }
        let old_start = body.y.checked_add(start - old.witness.top)?;
        let new_start = body.y.checked_add(start - new.witness.top)?;
        let len = end - start;
        old_start.checked_add(len)?;
        new_start.checked_add(len)?;
        Some(Self {
            accepted: old_start,
            current: new_start,
            len,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    pub byte: usize,
    pub affinity: Affinity,
}

/// Production pointer input carries presented authority, including its absence.
/// Direct adapter fixtures predate presentation and retain a test-only path.
#[derive(Clone)]
pub(super) enum PointInput {
    Presented(Option<super::motion::VisualPoint>),
    #[cfg(test)]
    UnpresentedFixture,
}
impl PointInput {
    pub fn direct_adapter() -> Self {
        #[cfg(test)]
        return Self::UnpresentedFixture;
        #[cfg(not(test))]
        Self::Presented(None)
    }
    pub fn validated_hit(&self, current: impl FnOnce(BufferId) -> Witness) -> Option<Hit> {
        let Self::Presented(Some(point)) = self else {
            return None;
        };
        let witness = current(point.witness.buffer);
        (point.witness == witness
            && point.target.column >= witness.body.x
            && point.target.column < witness.body.x.saturating_add(witness.body.width)
            && point.target.row >= witness.body.y
            && point.target.row < witness.body.y.saturating_add(witness.body.height))
        .then_some(point.target.hit)
    }
    pub fn fixture(&self) -> bool {
        #[cfg(test)]
        return matches!(self, Self::UnpresentedFixture);
        #[cfg(not(test))]
        false
    }
}
/// One pending cell proof with its owner, as tests compare them.
#[cfg(test)]
#[derive(PartialEq)]
pub(super) struct Proof {
    owner: Option<Witness>,
    motion: Hit,
    mouse: Option<Hit>,
    word: bool,
}

/// Offsets remain full-width in the row; cells carry only a row-local index.
#[derive(Clone, Copy)]
struct Cell {
    boundary: NonZeroU16,
    flags: u8,
}
const _: () = assert!(std::mem::size_of::<Option<Cell>>() == 4);
const AFTER: u8 = 1;
const WORD: u8 = 2;
const BOUNDARY: u8 = 16;
const BOTH_AFFINITIES: u8 = 32;
#[cfg(test)]
const MOUSE: u8 = 4;
#[cfg(test)]
const MOUSE_AFTER: u8 = 8;

struct RowOwner {
    handle: usize,
    columns: Range<usize>,
    witness: Witness,
}
#[derive(Default)]
struct Row {
    epoch: u64,
    frame_row: usize,
    cells: Vec<Option<Cell>>,
    boundaries: Vec<usize>,
    owners: Vec<RowOwner>,
    #[cfg(test)]
    mouse_bytes: Vec<usize>,
    #[cfg(test)]
    mutations: usize,
}
struct DecodedCell<'a> {
    owner: &'a Witness,
    motion_hit: Hit,
    word: bool,
    flags: u8,
    #[cfg(test)]
    mouse_hit: Option<Hit>,
}
impl Row {
    fn begin(&mut self, width: usize) {
        let width = width.min(usize::from(u16::MAX));
        #[cfg(test)]
        {
            self.mutations += 1;
        }
        self.cells.clear();
        self.cells.resize(width, None);
        self.boundaries.resize(width, 0);
        self.owners.clear();
        if self.owners.capacity() == 0 {
            self.owners.reserve_exact(1);
        }
        #[cfg(test)]
        self.mouse_bytes.resize(width, 0);
    }
    fn claim(&mut self, columns: Range<usize>, handle: usize, witness: &Witness) {
        if let Some(last) = self.owners.last_mut()
            && last.handle == handle
        {
            let overlaps = columns.start <= last.columns.end && columns.end >= last.columns.start;
            let empty_gap = columns.start > last.columns.end
                && self.cells[last.columns.end..columns.start]
                    .iter()
                    .all(Option::is_none);
            if overlaps || empty_gap {
                last.columns.start = last.columns.start.min(columns.start);
                last.columns.end = last.columns.end.max(columns.end);
                return;
            }
        }
        self.owners.push(RowOwner {
            handle,
            columns,
            witness: witness.clone(),
        });
    }
    fn cell(&self, column: usize) -> Option<DecodedCell<'_>> {
        let cell = (*self.cells.get(column)?)?;
        let at = usize::from(cell.boundary.get()) - 1;
        let owner = self
            .owners
            .iter()
            .rev()
            .find(|owner| owner.columns.contains(&column))?;
        if owner.handle == usize::MAX {
            return None;
        }
        let owner = &owner.witness;
        Some(DecodedCell {
            owner,
            motion_hit: Hit {
                byte: *self.boundaries.get(at)?,
                affinity: if cell.flags & AFTER != 0 {
                    Affinity::After
                } else {
                    Affinity::Before
                },
            },
            word: cell.flags & WORD != 0,
            flags: cell.flags,
            #[cfg(test)]
            mouse_hit: (cell.flags & MOUSE != 0).then(|| Hit {
                byte: self.mouse_bytes[at],
                affinity: if cell.flags & MOUSE_AFTER != 0 {
                    Affinity::After
                } else {
                    Affinity::Before
                },
            }),
        })
    }
    fn put(&mut self, column: usize, hit: Hit, word: bool, #[cfg(test)] mouse: Option<Hit>) {
        let Some(boundary) = column
            .checked_add(1)
            .and_then(|index| u16::try_from(index).ok())
            .and_then(NonZeroU16::new)
            .filter(|_| column < self.cells.len())
        else {
            return;
        };
        let flags = (u8::from(hit.affinity == Affinity::After) * AFTER) | (u8::from(word) * WORD);
        #[cfg(test)]
        let flags = flags
            | (u8::from(mouse.is_some()) * MOUSE)
            | (u8::from(mouse.is_some_and(|hit| hit.affinity == Affinity::After)) * MOUSE_AFTER);
        self.boundaries[column] = hit.byte;
        #[cfg(test)]
        if let Some(mouse) = mouse {
            self.mouse_bytes[column] = mouse.byte;
        }
        self.cells[column] = Some(Cell { boundary, flags });
        #[cfg(test)]
        {
            self.mutations += 1;
        }
    }
    #[cfg(test)]
    fn keep_owners(&mut self, witnesses: &[Witness]) {
        for owner in &mut self.owners {
            if !witnesses.contains(&owner.witness) {
                owner.handle = usize::MAX;
            }
        }
    }
    fn copy_owner(
        &mut self,
        from: &Row,
        old: &Witness,
        witness: &Witness,
        handle: usize,
        width: usize,
    ) {
        let width = width.min(from.cells.len()).min(self.cells.len());
        for (index, owner) in from.owners.iter().enumerate() {
            if owner.handle == usize::MAX || owner.witness != *old {
                continue;
            }
            let later = &from.owners[index + 1..];
            let mut start = owner.columns.start.min(width);
            let end = owner.columns.end.min(width);
            while start < end {
                // Later claims mask earlier spans, even when their witness
                // is not being kept. Resolve overlaps once per span segment.
                if let Some(blocked) = later
                    .iter()
                    .filter(|other| other.columns.contains(&start))
                    .map(|other| other.columns.end)
                    .max()
                {
                    start = blocked.min(end);
                    continue;
                }
                let stop = later
                    .iter()
                    .filter(|other| other.columns.start > start)
                    .map(|other| other.columns.start)
                    .min()
                    .unwrap_or(end)
                    .min(end);
                self.copy_proven_span(from, start..stop, handle, witness);
                start = stop;
            }
        }
    }
    fn copy_proven_span(
        &mut self,
        from: &Row,
        columns: Range<usize>,
        handle: usize,
        witness: &Witness,
    ) {
        let mut start = columns.start;
        while start < columns.end {
            // Erasures can leave holes inside an ownership span. Preserve
            // the painted neighbor there; only contiguous proved slices copy.
            let Some(offset) = from.cells[start..columns.end]
                .iter()
                .position(Option::is_some)
            else {
                break;
            };
            start += offset;
            let end = from.cells[start..columns.end]
                .iter()
                .position(Option::is_none)
                .map_or(columns.end, |offset| start + offset);
            let range = start..end;
            self.claim(range.clone(), handle, witness);
            self.cells[range.clone()].copy_from_slice(&from.cells[range.clone()]);
            self.boundaries[range.clone()].copy_from_slice(&from.boundaries[range.clone()]);
            #[cfg(test)]
            {
                self.mouse_bytes[range.clone()].copy_from_slice(&from.mouse_bytes[range]);
                self.mutations += end - start;
            }
            start = end;
        }
    }
    fn discard(&mut self) {
        self.cells.clear();
        self.boundaries.clear();
        self.owners.clear();
        #[cfg(test)]
        self.mouse_bytes.clear();
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CellTarget {
    pub hit: Hit,
    pub column: usize,
    pub row: usize,
}
/// Snapshot equality remains an admission check; the index only locates
/// the currently visible owner of a region, independent of other windows.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ProofRegion {
    window: WindowRef,
    buffer: BufferId,
    body: Rect,
}
impl From<&Witness> for ProofRegion {
    fn from(witness: &Witness) -> Self {
        Self {
            window: witness.window,
            buffer: witness.buffer,
            body: witness.body,
        }
    }
}
/// A kept producer region admits old proofs without visiting its rows.
#[derive(Clone)]
struct KeptProof {
    rect: Rect,
    witness: Witness,
    painted: [Option<usize>; 3],
    since: u64,
    handle: usize,
}
impl KeptProof {
    fn admits(&self, row: usize, column: usize, cell: &DecodedCell<'_>, epoch: u64) -> bool {
        self.valid_row(row, epoch) && cell.owner == &self.witness && self.contains_column(column)
    }
    fn contains_column(&self, column: usize) -> bool {
        column >= self.rect.x && column < self.rect.x.saturating_add(self.rect.width)
    }
    fn valid_row(&self, row: usize, epoch: u64) -> bool {
        epoch >= self.since && self.row(row)
    }
    fn row(&self, row: usize) -> bool {
        row >= self.rect.y
            && row < self.rect.y.saturating_add(self.rect.height)
            && !self.painted.contains(&Some(row))
    }
}
#[derive(Default)]
struct Image {
    epoch: u64,
    kept: Vec<KeptProof>,
    kept_index: rustc_hash::FxHashMap<ProofRegion, usize>,
    width: usize,
    rows: Vec<Row>,
    owners: Vec<Witness>,
    cursor: Option<(usize, usize)>,
    cursor_hit: Option<Hit>,
    paint: Vec<PaintRecord>,
}
impl Image {
    fn lease(&self, witness: &Witness) -> Option<&KeptProof> {
        self.kept_index
            .get(&ProofRegion::from(witness))
            .and_then(|index| self.kept.get(*index))
            .filter(|kept| kept.witness == *witness)
    }
    fn valid_row(&self, row: usize, epoch: u64, lease: Option<&KeptProof>) -> bool {
        epoch == self.epoch || lease.is_some_and(|kept| kept.valid_row(row, epoch))
    }
    fn cell(&self, row: usize, column: usize) -> Option<DecodedCell<'_>> {
        let source = self.rows.get(row)?;
        let cell = source.cell(column)?;
        let lease = if source.epoch == self.epoch {
            None
        } else {
            self.lease(cell.owner)
        };
        (self.valid_row(row, source.epoch, lease)
            && lease.is_none_or(|kept| kept.contains_column(column)))
        .then_some(cell)
    }
}
/// Transactional scratch contains only painted row drafts, not a second
/// viewport image. The pool retains capacity so full repaints also allocate
/// nothing once warm; successful publication empties its proof records.
#[derive(Default)]
struct Draft {
    width: usize,
    height: usize,
    rows: Vec<Row>,
    slots: Vec<Option<NonZeroUsize>>,
    kept: Vec<KeptProof>,
    kept_index: rustc_hash::FxHashMap<ProofRegion, usize>,
    used: usize,
    owners: Vec<Witness>,
    cursor: Option<(usize, usize)>,
    cursor_hit: Option<Hit>,
    paint: Vec<PaintRecord>,
    active: bool,
}
impl Draft {
    fn begin(&mut self, width: usize, height: usize) {
        let width = width.min(usize::from(u16::MAX));
        for row in &mut self.rows[..self.used] {
            row.discard();
        }
        self.width = width;
        self.height = height;
        self.slots.resize(height, None);
        self.slots.fill(None);
        self.kept.clear();
        self.kept_index.clear();
        self.used = 0;
        self.owners.clear();
        self.cursor = None;
        self.cursor_hit = None;
        self.paint.clear();
        self.active = true;
    }
    fn stage_row<'a>(
        rows: &'a mut Vec<Row>,
        slots: &mut [Option<NonZeroUsize>],
        used: &mut usize,
        width: usize,
        row: usize,
    ) -> Option<&'a mut Row> {
        let slot = slots.get_mut(row)?;
        let at = if let Some(slot) = slot {
            slot.get() - 1
        } else {
            let at = *used;
            if at == rows.len() {
                rows.push(Row::default());
            }
            rows[at].begin(width);
            rows[at].frame_row = row;
            *slot = NonZeroUsize::new(at + 1);
            *used += 1;
            at
        };
        rows.get_mut(at)
    }
    fn row(&self, row: usize) -> Option<&Row> {
        self.rows.get(self.slots.get(row)?.as_ref()?.get() - 1)
    }
    fn erase(&mut self, row: usize, columns: Range<usize>) {
        let columns = columns.start.min(self.width)..columns.end.min(self.width);
        if columns.is_empty() {
            return;
        }
        if let Some(row) = Self::stage_row(
            &mut self.rows,
            &mut self.slots,
            &mut self.used,
            self.width,
            row,
        ) && let Some(cells) = row.cells.get_mut(columns)
        {
            cells.fill(None);
        }
    }
}
#[derive(Default)]
pub(super) struct PresentedCells {
    pending: Draft,
    accepted: Image,
    // Image correspondence does not grant source-cell or pointer authority.
    accepted_image: Option<(Witness, u64)>,
    pub buffer: Option<BufferId>,
    known: bool,
    pub scratch: Vec<provenance::Run>,
    // Recycle exact chrome keys with the transactional record lists.
    text_pool: Vec<[String; 6]>,
}
impl PresentedCells {
    /// Borrow only the selected owner's last accepted projection for diagnostics.
    pub(super) fn diagnostic_owner(&self, witness: &Witness) -> Option<&Witness> {
        self.accepted
            .owners
            .iter()
            .find(|owner| owner.window == witness.window)
    }

    pub fn begin(&mut self, width: usize, height: usize) {
        self.recycle_pending_text();
        self.pending.begin(width, height);
        let required = self.accepted.owners.len();
        if self.pending.kept_index.capacity() < required {
            self.pending.kept_index.reserve(required);
        }
        if self.pending.kept.capacity() < required {
            self.pending.kept.reserve(required);
        }
        self.buffer = None;
    }
    fn prepare_row(&mut self, row: usize) {
        if self.pending.slots.get(row).is_none_or(Option::is_some)
            || !self.pending.kept.iter().any(|kept| kept.row(row))
        {
            return;
        }
        let Some(from) = self.accepted.rows.get(row) else {
            return;
        };
        if let Some(to) = Draft::stage_row(
            &mut self.pending.rows,
            &mut self.pending.slots,
            &mut self.pending.used,
            self.pending.width,
            row,
        ) {
            for kept in &self.pending.kept {
                if kept.row(row) && from.epoch >= kept.since {
                    to.copy_owner(
                        from,
                        &kept.witness,
                        &kept.witness,
                        kept.handle,
                        self.pending.width,
                    );
                }
            }
        }
    }
    pub fn erase(&mut self, row: usize, columns: Range<usize>) {
        if !columns.is_empty() {
            self.prepare_row(row);
        }
        self.pending.erase(row, columns);
    }
    pub fn owner(&mut self, witness: &Witness) -> usize {
        if let Some(index) = self.pending.owners.iter().position(|old| old == witness) {
            return index;
        }
        let index = self.pending.owners.len();
        self.pending.owners.push(witness.clone());
        index
    }
    pub fn glyph(
        &mut self,
        owner: usize,
        row: usize,
        columns: Range<usize>,
        before: usize,
        _after: usize,
        word: bool,
    ) {
        self.prepare_row(row);
        let Some(witness) = self.pending.owners.get(owner) else {
            return;
        };
        let Some(row) = Draft::stage_row(
            &mut self.pending.rows,
            &mut self.pending.slots,
            &mut self.pending.used,
            self.pending.width,
            row,
        ) else {
            return;
        };
        let clipped = columns.start.min(self.pending.width)..columns.end.min(self.pending.width);
        if clipped.is_empty() {
            return;
        }
        row.claim(clipped.clone(), owner, witness);
        #[cfg(test)]
        let width = columns.end.saturating_sub(columns.start);
        for column in clipped {
            #[cfg(test)]
            let trailing = width > 1 && column - columns.start >= width.div_ceil(2);
            row.put(
                column,
                Hit {
                    byte: before,
                    affinity: Affinity::Before,
                },
                word,
                #[cfg(test)]
                Some(Hit {
                    byte: if trailing { _after } else { before },
                    affinity: if trailing {
                        Affinity::After
                    } else {
                        Affinity::Before
                    },
                }),
            );
        }
    }
    /// A producer-proved empty line or end-of-row boundary; no mouse authority.
    pub fn boundary(&mut self, owner: usize, row: usize, column: usize, hit: Hit) {
        self.boundary_with_affinities(owner, row, column, hit, false);
    }

    /// A copied end boundary may also prove the opposite affinity at that byte.
    pub fn boundary_with_affinities(
        &mut self,
        owner: usize,
        row: usize,
        column: usize,
        hit: Hit,
        both_affinities: bool,
    ) {
        self.prepare_row(row);
        let Some(witness) = self.pending.owners.get(owner) else {
            return;
        };
        let Some(row) = Draft::stage_row(
            &mut self.pending.rows,
            &mut self.pending.slots,
            &mut self.pending.used,
            self.pending.width,
            row,
        ) else {
            return;
        };
        if row.cells.get(column).is_none_or(|slot| slot.is_some()) {
            return;
        }
        row.claim(column..column + 1, owner, witness);
        row.put(
            column,
            hit,
            false,
            #[cfg(test)]
            None,
        );
        if let Some(Some(cell)) = row.cells.get_mut(column) {
            cell.flags |= BOUNDARY | (u8::from(both_affinities) * BOTH_AFFINITIES);
        }
    }

    /// Record the body paint of the frame being drawn; it is accepted only
    /// with a successful presentation.
    pub fn record_paint(&mut self, record: PaintRecord) -> usize {
        let index = self.pending.paint.len();
        self.pending.paint.push(record);
        index
    }
    pub fn discard_paint(&mut self, index: usize) {
        self.pending.paint.remove(index);
    }
    pub fn pending_paint_at(&self, index: usize) -> Option<&PaintRecord> {
        self.pending.paint.get(index)
    }
    pub fn accepted_paints(&self) -> &[PaintRecord] {
        if self.known {
            &self.accepted.paint
        } else {
            &[]
        }
    }
    fn recycle_pending_text(&mut self) {
        for record in self.pending.paint.drain(..) {
            if let Paint::Chrome {
                identity: ChromePaint::Text(text),
                ..
            } = record.paint
            {
                self.text_pool.push(text.texts);
            }
        }
    }
    pub fn text_paint(
        &mut self,
        values: [Option<&str>; 6],
        options: TextOptions,
        faces: [Option<crate::faces::FaceId>; 2],
    ) -> TextPaint {
        let mut texts = self.text_pool.pop().unwrap_or_default();
        for (text, value) in texts.iter_mut().zip(values) {
            text.clear();
            if let Some(value) = value {
                text.push_str(value);
            }
        }
        TextPaint {
            texts,
            present: values.map(|value| value.is_some()),
            options,
            faces,
        }
    }
    /// Describe the pending cells by the paint their painter ended with.
    pub fn update_paint(&mut self, index: usize, paint: BodyPaint) {
        if let Some(record) = self.pending.paint.get_mut(index) {
            record.paint = Paint::Body(paint);
        }
    }
    /// Every pending or accepted cell's proof with its owner, for comparing
    /// two compositions of one frame.
    #[cfg(test)]
    pub fn proofs(&self, accepted: bool) -> Vec<Option<Proof>> {
        let view = if accepted {
            self.keyboard()
        } else {
            self.staged_keyboard()
        };
        (0..view.len())
            .map(|index| {
                view.cell(index / view.width(), index % view.width())
                    .map(|cell| Proof {
                        owner: Some(cell.owner.clone()),
                        motion: cell.motion_hit,
                        mouse: cell.mouse_hit,
                        word: cell.word,
                    })
            })
            .collect()
    }

    /// The accepted record, when it paints the same body cells as `record`
    /// and the accepted cells still prove its window.
    pub fn reusable(&self, record: &PaintRecord, top: ViewportTop) -> Option<&PaintRecord> {
        if !self.known || self.accepted.width != self.pending.width {
            return None;
        }
        // Stable frames visit the same bounded producer list in order.
        // Geometry, unsupported producers and reordered windows can change
        // that order; the fallback retains the same exact matching rule.
        let matches = |accepted: &&PaintRecord| match top {
            ViewportTop::Exact => accepted.same_cells(record),
            ViewportTop::Ignore => accepted.same_cells_with_top(record, top),
        };
        self.accepted
            .paint
            .get(self.pending.paint.len())
            .filter(matches)
            .or_else(|| self.accepted.paint.iter().find(matches))
            .filter(|accepted| {
                accepted.body().is_none_or(|paint| {
                    paint.witness.proven().is_none_or(|witness| {
                        self.accepted.owners.iter().any(|owner| owner == &witness)
                    })
                })
            })
    }

    /// Admit a whole kept body once. Only already painted physical rows
    /// need proof merging; untouched rows stay in the accepted image.
    pub fn keep_region(
        &mut self,
        witness: &Witness,
        painted: [Option<usize>; 3],
        shifted: Option<(&Witness, BodyOverlap)>,
    ) {
        if let Some((old, overlap)) = shifted {
            let handle = self.owner(witness);
            let lease = self.accepted.lease(old).cloned();
            for offset in 0..overlap.len {
                let source = overlap.accepted + offset;
                let destination = overlap.current + offset;
                if painted.contains(&Some(destination)) {
                    continue;
                }
                self.prepare_row(destination);
                let Some(from) = self.accepted.rows.get(source) else {
                    continue;
                };
                if !self.accepted.valid_row(source, from.epoch, lease.as_ref()) {
                    continue;
                }
                if let Some(to) = Draft::stage_row(
                    &mut self.pending.rows,
                    &mut self.pending.slots,
                    &mut self.pending.used,
                    self.pending.width,
                    destination,
                ) {
                    to.copy_owner(from, old, witness, handle, self.pending.width);
                }
            }
            return;
        }
        self.keep_rect(witness, witness.body, painted);
    }
    fn keep_rect(&mut self, witness: &Witness, rect: Rect, painted: [Option<usize>; 3]) {
        if self.accepted.width != self.pending.width {
            return;
        }
        let handle = self.owner(witness);
        let since = self
            .accepted
            .lease(witness)
            .map_or(self.accepted.epoch, |kept| kept.since);
        let kept = KeptProof {
            rect,
            witness: witness.clone(),
            painted,
            since,
            handle,
        };
        for to in &mut self.pending.rows[..self.pending.used] {
            let row = to.frame_row;
            if kept.row(row)
                && let Some(from) = self
                    .accepted
                    .rows
                    .get(row)
                    .filter(|from| from.epoch >= since)
            {
                to.copy_owner(from, witness, witness, handle, self.pending.width);
            }
        }
        self.pending
            .kept_index
            .insert(ProofRegion::from(witness), self.pending.kept.len());
        self.pending.kept.push(kept);
    }
    #[cfg(test)]
    pub fn keep_row(&mut self, witness: &Witness, row: usize) {
        self.keep_rect(
            witness,
            Rect {
                y: row,
                height: 1,
                ..witness.body
            },
            [None; 3],
        );
    }

    /// The accepted image's cursor and its point.
    #[cfg(test)]
    pub fn accepted_cursor_point(&self) -> (Option<(usize, usize)>, Option<Hit>) {
        (self.accepted.cursor, self.accepted.cursor_hit)
    }
    pub fn record_cursor(&mut self, cursor: Option<(usize, usize)>, hit: Option<Hit>) {
        self.pending.cursor = cursor;
        self.pending.cursor_hit = hit;
    }
    pub fn keyboard(&self) -> KeyboardCells<'_> {
        KeyboardCells {
            image: &self.accepted,
            draft: None,
            known: self.known,
        }
    }
    /// Producer proof for keyboard continuation only. Pointer APIs never read
    /// this image; successful terminal publication alone accepts it.
    pub fn staged_keyboard(&self) -> KeyboardCells<'_> {
        KeyboardCells {
            image: &self.accepted,
            draft: self.pending.active.then_some(&self.pending),
            known: true,
        }
    }
    pub fn accepted_cursor(&self, witness: &Witness, hit: Hit) -> Option<(usize, usize)> {
        self.keyboard().accepted_cursor(witness, hit)
    }
    #[cfg(test)]
    pub fn edge_cell(&self, witness: &Witness, forward: bool) -> Option<CellTarget> {
        self.keyboard().edge_cell(witness, forward)
    }
    #[cfg(test)]
    pub fn row_edge(&self, witness: &Witness, row: usize, end: bool) -> Option<CellTarget> {
        self.keyboard().row_edge(witness, row, end)
    }
    pub fn nearest_row_cell(
        &self,
        witness: &Witness,
        row: usize,
        backward: bool,
    ) -> Option<CellTarget> {
        self.keyboard().nearest_row_cell(witness, row, backward)
    }
    #[cfg(test)]
    pub fn nearest_cell(&self, witness: &Witness, row: usize, goal: usize) -> Option<CellTarget> {
        self.keyboard().nearest_cell(witness, row, goal)
    }
    #[cfg(test)]
    pub fn next_cell(
        &self,
        witness: &Witness,
        current: (usize, usize),
        forward: bool,
    ) -> Option<CellTarget> {
        self.keyboard().next_cell(witness, current, forward)
    }
    #[cfg(test)]
    pub fn cell_for_hit(&self, witness: &Witness, hit: Hit) -> Option<CellTarget> {
        self.keyboard().cell_for_hit(witness, hit)
    }
    /// Exact point authority for a clicked, successfully presented cell.
    #[cfg(test)]
    pub fn cell_at(&self, witness: &Witness, row: usize, column: usize) -> Option<CellTarget> {
        self.keyboard().motion_cell(witness, row, column)
    }
    /// Padding outside a row's proved text shares its displayed edge with
    /// C-a/C-e. The target is the real text cell, never synthetic chrome.
    pub fn pointer_cell(&self, witness: &Witness, row: usize, column: usize) -> Option<CellTarget> {
        self.keyboard().pointer_cell(witness, row, column)
    }
    /// On-demand reconstruction only: the caller separately proves that this
    /// projection is identical to the last successful terminal presentation.
    /// This grants no authority to an unpresented or failed terminal frame.
    pub fn projected_pointer_cell(
        &self,
        witness: &Witness,
        row: usize,
        column: usize,
    ) -> Option<CellTarget> {
        self.staged_keyboard().pointer_cell(witness, row, column)
    }
    pub fn completed(&mut self) {
        self.accepted
            .rows
            .resize_with(self.pending.height, Row::default);
        self.accepted.epoch += 1;
        for index in 0..self.pending.used {
            let draft = &mut self.pending.rows[index];
            draft.epoch = self.accepted.epoch;
            let spare = &mut self.accepted.rows[draft.frame_row];
            // Warm the transactional spare while this producer is already
            // painting. A later first motion must not allocate merely because
            // static frames skipped the painter that used to warm this pool.
            if spare.cells.capacity() < draft.cells.len() {
                spare.begin(self.pending.width);
            }
            if spare.owners.capacity() < draft.owners.len() {
                spare.owners.reserve(draft.owners.len());
            }
            std::mem::swap(spare, draft);
        }
        std::mem::swap(&mut self.accepted.kept, &mut self.pending.kept);
        std::mem::swap(&mut self.accepted.kept_index, &mut self.pending.kept_index);
        self.accepted.width = self.pending.width;
        std::mem::swap(&mut self.accepted.owners, &mut self.pending.owners);
        self.accepted.cursor = self.pending.cursor;
        self.accepted.cursor_hit = self.pending.cursor_hit;
        std::mem::swap(&mut self.accepted.paint, &mut self.pending.paint);
        self.recycle_pending_text();
        for row in &mut self.pending.rows[..self.pending.used] {
            row.discard();
        }
        self.pending.used = 0;
        self.pending.owners.clear();
        self.pending.active = false;
        self.known = true;
    }

    /// Record the selected interpretation and redraw generation after a flush.
    pub(super) fn accept_image(&mut self, witness: Option<Witness>, generation: Option<u64>) {
        self.accepted_image = witness.zip(generation);
    }
    pub(super) fn image_current(&self, witness: &Witness, generation: Option<u64>) -> bool {
        self.known
            && self
                .accepted_image
                .as_ref()
                .is_some_and(|(accepted, accepted_generation)| {
                    accepted == witness && generation == Some(*accepted_generation)
                })
    }
    pub fn failed(&mut self) {
        self.known = false;
        self.accepted_image = None;
    }
    pub fn current(&self, witness: &Witness) -> bool {
        self.known && self.accepted.owners.iter().any(|owner| owner == witness)
    }
    #[cfg(test)]
    pub fn hit(&self, witness: &Witness, row: usize, column: usize) -> Option<Hit> {
        if !self.known || column >= self.accepted.width {
            return None;
        }
        let cell = self.accepted.cell(row, column)?;
        (cell.owner == witness).then_some(cell.mouse_hit).flatten()
    }
}

/// Bounded, producer-proved keyboard geometry. It deliberately has no pointer
/// or presentation-commit operations; its lifetime cannot outlive composition.
pub(super) struct KeyboardCells<'a> {
    image: &'a Image,
    draft: Option<&'a Draft>,
    known: bool,
}
impl KeyboardCells<'_> {
    fn width(&self) -> usize {
        self.draft.map_or(self.image.width, |draft| draft.width)
    }
    fn len(&self) -> usize {
        self.width().saturating_mul(
            self.draft
                .map_or(self.image.rows.len(), |draft| draft.height),
        )
    }
    fn cell(&self, row: usize, column: usize) -> Option<DecodedCell<'_>> {
        if let Some(draft) = self.draft {
            if let Some(row) = draft.row(row) {
                return row.cell(column);
            }
            let source = self.image.rows.get(row)?;
            let cell = self.image.cell(row, column)?;
            return draft
                .kept_index
                .get(&ProofRegion::from(cell.owner))
                .and_then(|index| draft.kept.get(*index))
                .is_some_and(|kept| kept.admits(row, column, &cell, source.epoch))
                .then_some(cell);
        }
        self.image.cell(row, column)
    }
    pub fn accepted_cursor(&self, witness: &Witness, hit: Hit) -> Option<(usize, usize)> {
        if self
            .draft
            .map_or(self.image.cursor_hit, |draft| draft.cursor_hit)
            != Some(hit)
        {
            return None;
        }
        let cursor = self.draft.map_or(self.image.cursor, |draft| draft.cursor)?;
        self.motion_cell(witness, cursor.1, cursor.0)
            .map(|_| cursor)
    }
    fn motion_cell(&self, witness: &Witness, row: usize, column: usize) -> Option<CellTarget> {
        if !self.known {
            return None;
        }
        self.image_cell(witness, row, column)
    }
    fn image_cell(&self, witness: &Witness, row: usize, column: usize) -> Option<CellTarget> {
        if column < witness.body.x
            || column >= witness.body.x.saturating_add(witness.body.width)
            || row < witness.body.y
            || row >= witness.body.y.saturating_add(witness.body.height)
        {
            return None;
        }
        let cell = self.cell(row, column)?;
        (cell.owner == witness).then_some(CellTarget {
            hit: cell.motion_hit,
            column,
            row,
        })
    }

    fn pointer_cell(&self, witness: &Witness, row: usize, column: usize) -> Option<CellTarget> {
        if column < witness.body.x || column >= witness.body.x.saturating_add(witness.body.width) {
            return None;
        }
        self.motion_cell(witness, row, column)
            .or_else(|| {
                self.row_edge(witness, row, false)
                    .filter(|start| column < start.column)
            })
            .or_else(|| {
                self.row_edge(witness, row, true)
                    .filter(|end| column > end.column)
            })
    }
    /// The first or last proved point in the presented body.
    pub fn edge_cell(&self, witness: &Witness, forward: bool) -> Option<CellTarget> {
        if !self.current(witness) || self.width() == 0 {
            return None;
        }
        let target = |index| self.motion_cell(witness, index / self.width(), index % self.width());
        if forward {
            (0..self.len()).find_map(target)
        } else {
            (0..self.len()).rev().find_map(target)
        }
    }
    /// The first or last proved point on one presented visual row.
    pub fn row_edge(&self, witness: &Witness, row: usize, end: bool) -> Option<CellTarget> {
        if !self.current(witness)
            || self.width() == 0
            || row < witness.body.y
            || row >= witness.body.y.saturating_add(witness.body.height)
        {
            return None;
        }
        let mut columns = witness.body.x
            ..witness
                .body
                .x
                .saturating_add(witness.body.width)
                .min(self.width());
        if end {
            columns
                .rev()
                .find_map(|column| self.motion_cell(witness, row, column))
        } else {
            columns.find_map(|column| self.motion_cell(witness, row, column))
        }
    }
    /// The nearest proved cell to a screen row that has none of its own: the
    /// first cell at or after it, or, when `backward`, the last cell at or
    /// before it, falling back to the first after it. Leftmost on a row.
    pub fn nearest_row_cell(
        &self,
        witness: &Witness,
        row: usize,
        backward: bool,
    ) -> Option<CellTarget> {
        if !self.current(witness) {
            return None;
        }
        let rows = self.len().checked_div(self.width())?;
        let first_on = |row: usize| {
            (witness.body.x..witness.body.x.saturating_add(witness.body.width))
                .find_map(|column| self.motion_cell(witness, row, column))
        };
        let before = backward
            .then(|| {
                (0..=row.min(rows.saturating_sub(1)))
                    .rev()
                    .find_map(first_on)
            })
            .flatten();
        before.or_else(|| (row..rows).find_map(first_on))
    }
    /// The nearest proved cell to a preferred terminal column on a row.
    pub fn nearest_cell(&self, witness: &Witness, row: usize, goal: usize) -> Option<CellTarget> {
        if !self.current(witness) {
            return None;
        }
        (witness.body.x
            ..witness
                .body
                .x
                .saturating_add(witness.body.width)
                .min(self.width()))
            .filter_map(|column| self.motion_cell(witness, row, column))
            .min_by_key(|target| target.column.abs_diff(goal))
    }
    /// Classification belongs to the painted glyph, never its concealed source.
    pub fn cell_word(&self, witness: &Witness, current: (usize, usize)) -> Option<bool> {
        self.motion_cell(witness, current.1, current.0)?;
        self.cell(current.1, current.0).map(|cell| cell.word)
    }

    /// Whether this proved cell is an explicit row boundary, not a glyph.
    pub fn is_boundary(&self, row: usize, column: usize) -> bool {
        self.cell(row, column)
            .is_some_and(|cell| cell.flags & BOUNDARY != 0)
    }

    /// Moves in painted row order, skipping cells without producer authority.
    /// The image is bounded to the successfully presented viewport.
    pub fn next_cell(
        &self,
        witness: &Witness,
        current: (usize, usize),
        forward: bool,
    ) -> Option<CellTarget> {
        if !self.current(witness) || self.width() == 0 {
            return None;
        }
        let at = current
            .1
            .checked_mul(self.width())?
            .checked_add(current.0)?;
        if forward {
            (at.checked_add(1)?..self.len()).find_map(|index| {
                self.motion_cell(witness, index / self.width(), index % self.width())
            })
        } else {
            (0..at.min(self.len())).rev().find_map(|index| {
                self.motion_cell(witness, index / self.width(), index % self.width())
            })
        }
    }
    /// Finds the first proved visual cell for a source point after a jump.
    pub fn cell_for_hit(&self, witness: &Witness, hit: Hit) -> Option<CellTarget> {
        if !self.current(witness) || self.width() == 0 {
            return None;
        }
        let mut boundary = None;
        for index in 0..self.len() {
            let row = index / self.width();
            let column = index % self.width();
            if let Some(target) = self.motion_cell(witness, row, column) {
                if target.hit == hit {
                    return Some(target);
                }
                if boundary.is_none()
                    && target.hit.byte == hit.byte
                    && self
                        .cell(row, column)
                        .is_some_and(|cell| cell.flags & BOTH_AFFINITIES != 0)
                {
                    boundary = Some(target);
                }
            }
        }
        boundary
    }
    pub fn current(&self, witness: &Witness) -> bool {
        self.known
            && self
                .draft
                .map_or(&self.image.owners, |draft| &draft.owners)
                .iter()
                .any(|owner| owner == witness)
    }
}

/// The entire cluster must lie in one proved run. Replacements expose only
/// the source syntax endpoints; pure inserted decoration has no run.
pub(super) fn correspondence_run(
    runs: &[provenance::Run],
    range: Range<usize>,
) -> Option<&provenance::Run> {
    let at = runs.partition_point(|run| run.rendered.end <= range.start);
    runs.get(at).filter(|run| {
        run.kind.has_source()
            && run.kind != provenance::Kind::Hidden
            && run.rendered.start <= range.start
            && range.end <= run.rendered.end
    })
}

impl super::Navigation {
    pub(super) fn position_witness(&self, layout: super::window::FrameLayout) -> Option<Witness> {
        let buffer = self.displayed_identity.as_ref()?.runtime()?.buffer;
        self.selected_view().position_witness(buffer, layout)
    }
}

#[cfg(test)]
mod tests;
