//! Bounded byte authority for the successfully presented body cells.
use super::{buffer_store::BufferId, canvas::Rect, window::WindowRef};
use crate::{
    document::{Affinity, PreparedRevision},
    resource::ResourceBytes,
};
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
    pub faces: [Option<super::faces::FaceId>; 2],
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
        if let Some(last) = self.owners.last_mut() {
            if last.handle == handle {
                let overlaps =
                    columns.start <= last.columns.end && columns.end >= last.columns.start;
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
        ) {
            if let Some(cells) = row.cells.get_mut(columns) {
                cells.fill(None);
            }
        }
    }
}
#[derive(Default)]
pub(super) struct PresentedCells {
    pending: Draft,
    accepted: Image,
    pub buffer: Option<BufferId>,
    known: bool,
    pub scratch: Vec<crate::render::provenance::Run>,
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
        faces: [Option<super::faces::FaceId>; 2],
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
            if kept.row(row) {
                if let Some(from) = self
                    .accepted
                    .rows
                    .get(row)
                    .filter(|from| from.epoch >= since)
                {
                    to.copy_owner(from, witness, witness, handle, self.pending.width);
                }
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

    pub fn failed(&mut self) {
        self.known = false;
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
        (0..self.len()).find_map(|index| {
            self.motion_cell(witness, index / self.width(), index % self.width())
                .filter(|target| target.hit == hit)
        })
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
    runs: &[crate::render::provenance::Run],
    range: Range<usize>,
) -> Option<&crate::render::provenance::Run> {
    let at = runs.partition_point(|run| run.rendered.end <= range.start);
    runs.get(at).filter(|run| {
        run.kind.has_source()
            && run.kind != crate::render::provenance::Kind::Hidden
            && run.rendered.start <= range.start
            && range.end <= run.rendered.end
    })
}

impl super::Navigation {
    pub(super) fn position_witness(&self, layout: super::window::FrameLayout) -> Option<Witness> {
        let buffer = self.displayed_identity.as_ref()?.runtime()?.buffer;
        Some(self.source_view.as_ref().map_or_else(
            || self.app.position_witness(buffer, layout),
            |view| view.position_witness(buffer, layout),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{canvas::Canvas, presenter::ScreenPresenter, App, Navigation};
    use std::{
        io::{self, Write},
        path::Path,
    };

    fn navigation(text: &str) -> Navigation {
        let path = Path::new("cell-map.org");
        Navigation::new(App::new(text, path, 54, 30), None, false, path.to_owned())
    }
    fn buffer(nav: &Navigation) -> BufferId {
        nav.displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer
    }
    fn draw(nav: &mut Navigation, canvas: &mut Canvas) -> Witness {
        canvas.begin_frame(54, 30);
        let id = buffer(nav);
        canvas.positions.buffer = Some(id);
        let layout = nav.app.frame_layout();
        nav.app.draw_in(canvas, layout).unwrap();
        nav.app.position_witness(id, layout)
    }
    struct Failing;
    #[test]
    fn body_overlap_requires_the_same_projection_and_maps_both_directions() {
        let nav = navigation("* H\nbody\n");
        let layout = nav.app.frame_layout();
        let paint = BodyPaint {
            witness: nav.app.paint_witness(None, layout),
            decoration: None,
            search: None,
            hover: None,
            revisions: [0; 6],
        };
        let mut old = PaintRecord {
            paint: Paint::Body(paint),
            layout,
            theme: 0,
            generation: 0,
            point_row: None,
            chrome_hot: false,
        };
        let mut new = old.clone();
        let Paint::Body(ref mut body) = new.paint else {
            unreachable!()
        };
        body.witness.top += 1;
        assert!(!old.same_cells(&new));
        assert!(old.same_cells_with_top(&new, ViewportTop::Ignore));
        let y = layout.rects.body.y;
        let h = layout.rects.body.height;
        let overlap = BodyOverlap::between(&old, &new).unwrap();
        assert_eq!(overlap.accepted, y + 1);
        assert_eq!(overlap.current, y);
        assert_eq!(overlap.len, h - 1);
        assert_eq!(overlap.map_row(y), None);
        assert_eq!(overlap.map_row(y + 1), Some(y));
        assert_eq!(overlap.map_row(y + h), None);
        let reverse = BodyOverlap::between(&new, &old).unwrap();
        assert_eq!(reverse.accepted, overlap.current);
        assert_eq!(reverse.current, overlap.accepted);
        assert!(BodyOverlap::between(&old, &old).is_none());
        let mut changed = new.clone();
        changed.theme += 1;
        assert!(BodyOverlap::between(&old, &changed).is_none());
        let mut changed = new.clone();
        let Paint::Body(ref mut body) = changed.paint else {
            unreachable!()
        };
        body.hover = Some((0, 0, 1));
        assert!(BodyOverlap::between(&old, &changed).is_none());
        let mut hovered_old = old.clone();
        let Paint::Body(ref mut body) = hovered_old.paint else {
            unreachable!()
        };
        body.hover = Some((0, 0, 1));
        assert!(hovered_old.same_cells_with_top(&changed, ViewportTop::Ignore));
        assert!(BodyOverlap::between(&hovered_old, &changed).is_none());
        let mut changed = new.clone();
        let Paint::Body(ref mut body) = changed.paint else {
            unreachable!()
        };
        body.witness.top += h;
        assert!(BodyOverlap::between(&old, &changed).is_none());
        let Paint::Body(ref mut body) = old.paint else {
            unreachable!()
        };
        body.witness.layout += 1;
        assert!(BodyOverlap::between(&old, &new).is_none());
    }
    #[test]
    fn ordered_paint_reuse_still_handles_reordering_changed_keys_and_failed_output() {
        let nav = navigation("* H\nbody\n");
        let layout = nav.app.frame_layout();
        let records: Vec<_> = (0..4)
            .map(|index| PaintRecord {
                paint: Paint::Chrome {
                    owner: PaintScope::Frame(layout.frame),
                    role: PaintRole::Header,
                    rect: Rect {
                        x: index * 10,
                        y: 0,
                        width: 10,
                        height: 1,
                    },
                    identity: ChromePaint::Revision(index as u64),
                },
                layout,
                theme: 0,
                generation: 0,
                point_row: None,
                chrome_hot: false,
            })
            .collect();
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        for record in &records {
            cells.record_paint(record.clone());
        }
        cells.completed();
        cells.begin(54, 30);
        for index in [0, 3, 1, 2] {
            let record = &records[index];
            assert!(cells.reusable(record, ViewportTop::Exact).is_some());
            cells.record_paint(record.clone());
        }
        let mut changed = records[0].clone();
        changed.theme += 1;
        assert!(cells.reusable(&changed, ViewportTop::Exact).is_none());
        changed = records[0].clone();
        changed.paint = Paint::Chrome {
            owner: PaintScope::Frame(layout.frame),
            role: PaintRole::Header,
            rect: records[0].rect(),
            identity: ChromePaint::Revision(99),
        };
        assert!(cells.reusable(&changed, ViewportTop::Exact).is_none());
        cells.failed();
        assert!(cells.reusable(&records[0], ViewportTop::Exact).is_none());
    }

    #[test]
    fn compact_cells_preserve_full_width_offsets_and_row_ownership() {
        assert_eq!(std::mem::size_of::<Option<Cell>>(), 4);
        // Exclude the test-only mouse-byte vector and mutation counter.
        assert_eq!(
            std::mem::size_of::<Row>()
                - std::mem::size_of::<Vec<usize>>()
                - std::mem::size_of::<usize>(),
            88
        );
        assert_eq!(std::mem::size_of::<RowOwner>(), 144);
        let mut last = Row::default();
        last.begin(usize::from(u16::MAX));
        let column = usize::from(u16::MAX) - 1;
        last.put(
            column,
            Hit {
                byte: usize::MAX,
                affinity: Affinity::After,
            },
            false,
            #[cfg(test)]
            None,
        );
        assert_eq!(last.cells[column].unwrap().boundary.get(), u16::MAX);
        assert_eq!(last.boundaries[column], usize::MAX);
        let nav = navigation("* H\nbody\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let mut other = witness.clone();
        other.top += 1;
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let first = cells.owner(&witness);
        let second = cells.owner(&other);
        let (x, y) = (witness.body.x, witness.body.y);
        let byte = usize::MAX - 7;
        cells.glyph(first, y, x..x + 2, byte, byte + 3, true);
        cells.glyph(second, y, x..x + 1, 11, 12, false);
        cells.glyph(second, y, x + 4..x + 5, 13, 14, false);
        cells.boundary(
            first,
            y + 1,
            x,
            Hit {
                byte,
                affinity: Affinity::After,
            },
        );
        cells.completed();
        assert_eq!(cells.cell_at(&witness, y, x + 1).unwrap().hit.byte, byte);
        assert_eq!(cells.hit(&witness, y, x + 1).unwrap().byte, byte + 3);
        assert!(cells.cell_at(&witness, y, x).is_none());
        assert_eq!(cells.cell_at(&other, y, x).unwrap().hit.byte, 11);
        assert_eq!(
            cells.cell_at(&witness, y + 1, x).unwrap().hit,
            Hit {
                byte,
                affinity: Affinity::After
            }
        );
    }

    #[test]
    fn whole_region_retention_visits_no_rows_and_does_not_revive_cleared_proofs() {
        let nav = navigation("* H\nbody\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        cells.glyph(owner, witness.body.y, 1..2, 1, 2, false);
        cells.completed();
        for _ in 0..3 {
            cells.begin(54, 30);
            cells.keep_region(&witness, [None; 3], None);
            assert_eq!(cells.pending.used, 0);
            cells.completed();
            assert!(cells.cell_at(&witness, witness.body.y, 1).is_some());
        }
        // Full composition clears the proof without touching its old row.
        cells.begin(54, 30);
        cells.owner(&witness);
        cells.completed();
        assert!(cells.cell_at(&witness, witness.body.y, 1).is_none());
        cells.begin(54, 30);
        cells.keep_region(&witness, [None; 3], None);
        cells.completed();
        assert!(cells.cell_at(&witness, witness.body.y, 1).is_none());
    }

    #[test]
    fn shifted_region_rebinds_retained_proofs_and_preserves_a_neighbor() {
        let nav = navigation("* H\nbody\n");
        let old = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let mut current = old.clone();
        current.top += 1;
        let mut neighbor = old.clone();
        neighbor.window.window = super::super::window::WindowId::at(2);
        neighbor.body.x = 20;
        neighbor.body.width = 10;
        let y = old.body.y;
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let first = cells.owner(&old);
        let second = cells.owner(&neighbor);
        for row in y..y + 4 {
            cells.glyph(first, row, 1..2, row + 10, row + 11, true);
            cells.glyph(second, row, 21..22, row + 20, row + 21, false);
        }
        cells.completed();
        cells.begin(54, 30);
        cells.keep_region(&old, [None; 3], None);
        cells.keep_region(&neighbor, [None; 3], None);
        cells.completed();
        cells.begin(54, 30);
        let overlap = BodyOverlap {
            accepted: y + 1,
            current: y,
            len: 3,
        };
        cells.keep_region(&current, [None; 3], Some((&old, overlap)));
        cells.keep_region(&neighbor, [None; 3], None);
        cells.completed();
        for row in y..y + 3 {
            assert_eq!(cells.cell_at(&current, row, 1).unwrap().hit.byte, row + 11);
            assert_eq!(
                cells.cell_at(&neighbor, row, 21).unwrap().hit.byte,
                row + 20
            );
            assert!(cells.cell_at(&old, row, 1).is_none());
        }
        let step = |cells: &mut PresentedCells, from: &Witness, to: &Witness, overlap| {
            cells.begin(54, 30);
            cells.keep_region(to, [None; 3], Some((from, overlap)));
            cells.keep_region(&neighbor, [None; 3], None);
            cells.completed();
        };
        let up = BodyOverlap {
            accepted: y,
            current: y + 1,
            len: 3,
        };
        for _ in 0..4 {
            step(&mut cells, &current, &old, up);
            step(&mut cells, &old, &current, overlap);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..4 {
                step(&mut cells, &current, &old, up);
                step(&mut cells, &old, &current, overlap);
            }
        });
        assert_eq!(allocations, 0, "warm shifted proof admission");
    }

    #[test]
    fn retained_owner_index_survives_reordered_windows_on_shared_rows() {
        let nav = navigation("* H\nbody\n");
        let base = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let witnesses: Vec<_> = (0..4)
            .map(|index| {
                let mut witness = base.clone();
                witness.window.window = super::super::window::WindowId::at(index + 1);
                witness.body.x = index * 10;
                witness.body.width = 10;
                witness
            })
            .collect();
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        for (index, witness) in witnesses.iter().enumerate() {
            let owner = cells.owner(witness);
            cells.glyph(
                owner,
                witness.body.y,
                witness.body.x..witness.body.x + 1,
                index + 100,
                index + 101,
                false,
            );
        }
        cells.completed();
        for _ in 0..4 {
            cells.begin(54, 30);
            for witness in witnesses.iter().rev() {
                cells.keep_region(witness, [None; 3], None);
            }
            cells.completed();
            assert_eq!(cells.accepted.kept_index.len(), 4);
            for (index, witness) in witnesses.iter().enumerate() {
                let hit = cells
                    .cell_at(witness, witness.body.y, witness.body.x)
                    .unwrap();
                assert_eq!(hit.hit.byte, index + 100);
            }
        }
    }

    #[test]
    fn two_unchanged_windows_keep_both_proof_owners_on_a_shared_row() {
        let nav = navigation("* H\nbody\n");
        let first = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let mut second = first.clone();
        second.window.window = super::super::window::WindowId::at(2);
        second.body.x += 10;
        let y = first.body.y;
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let a = cells.owner(&first);
        let b = cells.owner(&second);
        cells.glyph(a, y, 1..2, 1, 2, false);
        cells.glyph(b, y, 11..12, 3, 4, false);
        cells.completed();
        for _ in 0..3 {
            cells.begin(54, 30);
            cells.keep_row(&first, y);
            cells.keep_row(&second, y);
            assert_eq!(
                cells.staged_keyboard().cell(y, 1).unwrap().motion_hit.byte,
                1
            );
            assert_eq!(
                cells.staged_keyboard().cell(y, 11).unwrap().motion_hit.byte,
                3
            );
            cells.completed();
            assert_eq!(cells.keyboard().cell(y, 1).unwrap().motion_hit.byte, 1);
            assert_eq!(cells.keyboard().cell(y, 11).unwrap().motion_hit.byte, 3);
        }
    }

    #[test]
    fn kept_frames_touch_only_their_painted_rows_without_allocating() {
        let nav = navigation("* H\nbody\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let (x, painted) = (witness.body.x, witness.body.y);
        let mut cells = PresentedCells::default();
        for _ in 0..3 {
            cells.begin(54, 30);
            let owner = cells.owner(&witness);
            for row in painted..painted + 3 {
                cells.glyph(owner, row, x..x + 2, 10 + row, 11 + row, true);
            }
            cells.completed();
        }
        let retained: Vec<_> = cells
            .accepted
            .rows
            .iter()
            .enumerate()
            .filter(|(row, _)| *row != painted)
            .map(|(row, data)| {
                (
                    row,
                    data.cells.as_ptr(),
                    data.boundaries.as_ptr(),
                    data.mutations,
                )
            })
            .collect();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for turn in 0..64 {
                cells.begin(54, 30);
                let owner = cells.owner(&witness);
                cells.erase(painted, 0..54);
                cells.glyph(owner, painted, x..x + 2, 100 + turn, 101 + turn, true);
                cells.keep_region(&witness, [Some(painted), None, None], None);
                assert_eq!(cells.pending.used, 1);
                cells.completed();
                assert_eq!(
                    cells.cell_at(&witness, painted, x).unwrap().hit.byte,
                    100 + turn
                );
                for (row, cells_at, boundaries_at, mutations) in &retained {
                    let data = &cells.accepted.rows[*row];
                    assert_eq!(data.cells.as_ptr(), *cells_at);
                    assert_eq!(data.boundaries.as_ptr(), *boundaries_at);
                    assert_eq!(data.mutations, *mutations);
                }
                assert!(cells
                    .pending
                    .rows
                    .iter()
                    .all(|row| row.cells.is_empty() && row.owners.is_empty()));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn kept_rows_merge_painted_neighbours_and_filter_unkept_owners() {
        let nav = navigation("* H\nbody\n");
        let left = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let mut right = left.clone();
        right.top += 1;
        let (x, y) = (left.body.x, left.body.y);
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let a = cells.owner(&left);
        let b = cells.owner(&right);
        cells.glyph(a, y, x..x + 2, 10, 11, true);
        cells.glyph(b, y, x + 4..x + 6, 20, 21, false);
        cells.completed();
        cells.begin(54, 30);
        // Register right first so frame-local handles differ from the old row.
        let b = cells.owner(&right);
        cells.glyph(b, y, x + 4..x + 6, 30, 31, false);
        cells.keep_row(&left, y);
        assert_eq!(cells.pointer_cell(&right, y, x + 4).unwrap().hit.byte, 20);
        assert_eq!(
            cells
                .staged_keyboard()
                .image_cell(&right, y, x + 4)
                .unwrap()
                .hit
                .byte,
            30
        );
        cells.completed();
        assert_eq!(cells.cell_at(&left, y, x).unwrap().hit.byte, 10);
        assert_eq!(cells.cell_at(&right, y, x + 4).unwrap().hit.byte, 30);
        cells.begin(54, 30);
        // The reverse composition order must preserve kept neighbors too.
        cells.keep_row(&left, y);
        cells.erase(y, x + 4..x + 6);
        let b = cells.owner(&right);
        cells.glyph(b, y, x + 4..x + 6, 40, 41, false);
        assert_eq!(
            cells
                .staged_keyboard()
                .image_cell(&left, y, x)
                .unwrap()
                .hit
                .byte,
            10
        );
        cells.completed();
        assert_eq!(cells.cell_at(&left, y, x).unwrap().hit.byte, 10);
        assert_eq!(cells.cell_at(&right, y, x + 4).unwrap().hit.byte, 40);
        cells.begin(54, 30);
        cells.keep_row(&left, y);
        cells.completed();
        assert_eq!(cells.cell_at(&left, y, x).unwrap().hit.byte, 10);
        assert!(cells.cell_at(&right, y, x + 4).is_none());
        cells.begin(54, 30);
        cells.keep_row(&right, y);
        cells.completed();
        assert!(cells.cell_at(&right, y, x + 4).is_none());
        assert!(cells.cell_at(&left, y, x).is_none());
    }

    #[test]
    fn owner_merges_copy_visible_spans_without_overwriting_holes_or_neighbours() {
        let nav = navigation("* H\nbody\n");
        let left = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let mut right = left.clone();
        right.top += 1;
        let mut from = Row::default();
        let mut to = Row::default();
        from.begin(16);
        to.begin(16);
        from.claim(0..12, 0, &left);
        for column in 0..12 {
            from.put(
                column,
                Hit {
                    byte: usize::MAX - column,
                    affinity: Affinity::After,
                },
                true,
                Some(Hit {
                    byte: column,
                    affinity: Affinity::Before,
                }),
            );
        }
        from.claim(4..6, 1, &right);
        from.cells[8] = None;
        to.claim(0..16, 2, &right);
        for column in 0..16 {
            to.put(
                column,
                Hit {
                    byte: 100 + column,
                    affinity: Affinity::Before,
                },
                false,
                None,
            );
        }
        to.copy_owner(&from, &left, &left, 3, 16);
        for column in 0..16 {
            let cell = to.cell(column).unwrap();
            if column < 12 && !(4..6).contains(&column) && column != 8 {
                assert!(cell.owner == &left);
                assert_eq!(cell.motion_hit.byte, usize::MAX - column);
                assert_eq!(cell.motion_hit.affinity, Affinity::After);
                assert_eq!(cell.mouse_hit.unwrap().byte, column);
                assert!(cell.word);
            } else {
                assert!(cell.owner == &right);
                assert_eq!(cell.motion_hit.byte, 100 + column);
            }
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                to.begin(16);
                to.claim(0..16, 2, &right);
                for column in 0..16 {
                    to.put(
                        column,
                        Hit {
                            byte: column,
                            affinity: Affinity::Before,
                        },
                        false,
                        None,
                    );
                }
                to.copy_owner(&from, &left, &left, 3, 16);
            }
        });
        assert_eq!(allocations, 0, "warm span merges allocate nothing");
        from.keep_owners(std::slice::from_ref(&right));
        to.begin(16);
        to.claim(0..16, 2, &right);
        to.put(
            0,
            Hit {
                byte: 100,
                affinity: Affinity::Before,
            },
            false,
            None,
        );
        to.copy_owner(&from, &left, &left, 3, 16);
        assert!(to.cell(0).unwrap().owner == &right);
        assert_eq!(to.cell(0).unwrap().motion_hit.byte, 100);
    }

    #[test]
    fn oversized_proof_widths_are_clamped_without_aliasing_the_last_cell() {
        let mut cells = PresentedCells::default();
        cells.begin(usize::MAX, 1);
        assert_eq!(cells.pending.width, usize::from(u16::MAX));
        let mut row = Row::default();
        row.begin(usize::from(u16::MAX) + 1);
        assert_eq!(row.cells.len(), usize::from(u16::MAX));
        let hit = Hit {
            byte: usize::MAX,
            affinity: Affinity::Before,
        };
        row.put(usize::from(u16::MAX) - 1, hit, false, None);
        row.put(usize::from(u16::MAX), hit, true, None);
        row.put(usize::MAX, hit, true, None);
        assert_eq!(row.cells.last().unwrap().unwrap().flags, 0);
    }

    #[test]
    fn an_abandoned_draft_releases_its_unused_row_proofs_on_restart() {
        let nav = navigation("* H\nbody\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        for row in 0..30 {
            cells.glyph(owner, row, 0..1, row, row + 1, false);
        }
        cells.failed();
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        cells.glyph(owner, 1, 0..1, 50, 51, false);
        assert_eq!(cells.pending.used, 1);
        assert!(cells.pending.rows[1..]
            .iter()
            .all(|row| row.cells.is_empty() && row.owners.is_empty()));
    }

    #[test]
    fn staged_keyboard_proof_never_changes_accepted_pointer_authority() {
        let nav = navigation("* H\nbody\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let (x, y) = (witness.body.x, witness.body.y);
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        cells.glyph(owner, y, x..x + 1, 1, 2, true);
        cells.completed();
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        cells.glyph(owner, y, x..x + 1, 3, 4, true);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(
                    cells
                        .staged_keyboard()
                        .edge_cell(&witness, true)
                        .unwrap()
                        .hit
                        .byte,
                    3
                );
                assert_eq!(cells.pointer_cell(&witness, y, x).unwrap().hit.byte, 1);
            }
        });
        assert_eq!(allocations, 0);
        let mut stale = witness.clone();
        stale.top += 1;
        assert!(!cells.staged_keyboard().current(&stale));
        cells.failed();
        assert!(cells.pointer_cell(&witness, y, x).is_none());
        assert!(!cells.keyboard().current(&witness));
        assert!(cells.staged_keyboard().current(&witness));
        cells.completed();
        assert_eq!(cells.pointer_cell(&witness, y, x).unwrap().hit.byte, 3);
    }

    #[test]
    fn leading_pointer_padding_uses_first_proved_cell_without_bridging_interior_gaps() {
        let nav = navigation("* H\nbody\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let (x, y) = (witness.body.x, witness.body.y);
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        cells.glyph(owner, y, x + 4..x + 6, 10, 13, true);
        cells.glyph(owner, y, x + 8..x + 9, 14, 15, true);
        let expected = cells.projected_pointer_cell(&witness, y, x + 4).unwrap();
        assert!(cells.pointer_cell(&witness, y, x).is_none());
        for column in x..x + 5 {
            assert_eq!(
                cells.projected_pointer_cell(&witness, y, column),
                Some(expected)
            );
        }
        assert!(cells.projected_pointer_cell(&witness, y, x + 6).is_none());
        cells.completed();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for column in x..x + 5 {
                assert_eq!(cells.pointer_cell(&witness, y, column), Some(expected));
            }
        });
        assert_eq!(allocations, 0);
        assert!(cells.pointer_cell(&witness, y, x + 6).is_none());
        assert!(cells.pointer_cell(&witness, y + 1, x).is_none());
        let mut stale = witness.clone();
        stale.layout += 1;
        assert!(cells.pointer_cell(&stale, y, x).is_none());
        cells.failed();
        assert!(cells.pointer_cell(&witness, y, x).is_none());
    }

    #[test]
    fn keyboard_cells_keep_wide_and_tab_positions_and_skip_decoration() {
        let nav = navigation("* H\nwide and tab\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let (x, y) = (witness.body.x, witness.body.y);
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        cells.glyph(owner, y, x..x + 2, 10, 13, true);
        cells.glyph(owner, y, x + 4..x + 8, 15, 16, true);
        cells.boundary(
            owner,
            y,
            x + 8,
            Hit {
                byte: 16,
                affinity: Affinity::Before,
            },
        );
        cells.boundary(
            owner,
            y + 1,
            x,
            Hit {
                byte: 17,
                affinity: Affinity::Before,
            },
        );
        cells.glyph(owner, y + 2, x..x + 1, 18, 21, true);
        cells.record_cursor(
            Some((x, y)),
            Some(Hit {
                byte: 10,
                affinity: Affinity::Before,
            }),
        );
        cells.completed();
        assert_eq!(cells.edge_cell(&witness, true).unwrap().column, x);
        let last = cells.edge_cell(&witness, false).unwrap();
        assert_eq!((last.column, last.row, last.hit.byte), (x, y + 2, 18));
        assert_eq!(
            cells.accepted_cursor(
                &witness,
                Hit {
                    byte: 10,
                    affinity: Affinity::Before
                }
            ),
            Some((x, y))
        );
        let first = cells.next_cell(&witness, (x, y), true).unwrap();
        assert_eq!((first.column, first.row, first.hit.byte), (x + 1, y, 10));
        // The existing mouse's trailing-half endpoint is independent.
        assert_eq!(cells.hit(&witness, y, x + 1).unwrap().byte, 13);
        let mut at = (first.column, first.row);
        for column in x + 4..x + 8 {
            let target = cells.next_cell(&witness, at, true).unwrap();
            assert_eq!(
                (target.column, target.row, target.hit.byte),
                (column, y, 15)
            );
            at = (target.column, target.row);
        }
        let eol = cells.next_cell(&witness, at, true).unwrap();
        assert_eq!((eol.column, eol.row, eol.hit.byte), (x + 8, y, 16));
        assert_eq!(cells.row_edge(&witness, y, true), Some(eol));
        assert_eq!(cells.row_edge(&witness, y, false).unwrap().column, x);
        let blank = cells
            .next_cell(&witness, (eol.column, eol.row), true)
            .unwrap();
        assert_eq!((blank.column, blank.row, blank.hit.byte), (x, y + 1, 17));
        assert!(cells.hit(&witness, y + 1, x).is_none());
        assert_eq!(cells.row_edge(&witness, y + 1, false), Some(blank));
        assert_eq!(cells.row_edge(&witness, y + 1, true), Some(blank));
        let wrapped = cells
            .next_cell(&witness, (blank.column, blank.row), true)
            .unwrap();
        assert_eq!(
            (wrapped.column, wrapped.row, wrapped.hit.byte),
            (x, y + 2, 18)
        );
        assert_eq!(
            cells.next_cell(&witness, (wrapped.column, wrapped.row), false),
            Some(blank)
        );
        assert!(cells
            .next_cell(&witness, (wrapped.column, wrapped.row), true)
            .is_none());
        assert!(cells.next_cell(&witness, (x, y), false).is_none());
    }
    #[test]
    fn keyboard_cell_authority_commits_masks_and_rejects_failed_or_stale_images() {
        let nav = navigation("* H\nbody\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let (x, y) = (witness.body.x, witness.body.y);
        let hit = Hit {
            byte: 3,
            affinity: Affinity::Before,
        };
        let mut cells = PresentedCells::default();
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        cells.glyph(owner, y, x..x + 3, 3, 4, true);
        cells.boundary(owner, y, x + 3, hit);
        cells.record_cursor(Some((x, y)), Some(hit));
        assert!(cells.next_cell(&witness, (x, y), true).is_none());
        cells.completed();
        assert_eq!(cells.cell_for_hit(&witness, hit).unwrap().column, x);
        assert!(cells
            .accepted_cursor(
                &witness,
                Hit {
                    byte: 4,
                    affinity: Affinity::Before
                }
            )
            .is_none());
        let mut stale = witness.clone();
        stale.layout += 1;
        assert!(cells.next_cell(&stale, (x, y), true).is_none());
        assert!(cells.row_edge(&stale, y, true).is_none());
        assert!(cells.accepted_cursor(&stale, hit).is_none());
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        cells.glyph(owner, y, x..x + 3, 3, 4, true);
        cells.boundary(owner, y, x + 3, hit);
        cells.erase(y, x + 1..x + 4);
        cells.record_cursor(Some((x + 1, y)), Some(hit));
        cells.completed();
        assert!(cells.next_cell(&witness, (x, y), true).is_none());
        assert!(cells.accepted_cursor(&witness, hit).is_none());
        cells.failed();
        assert!(cells.cell_for_hit(&witness, hit).is_none());
        assert!(cells.row_edge(&witness, y, false).is_none());
    }
    impl Write for Failing {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("disconnected"))
        }
    }
    #[test]
    fn hidden_source_boundaries_use_painted_geometry_without_mouse_authority() {
        use crate::{
            render::provenance::{Kind, Run},
            tui::canvas::{CursorBoundary, CursorRequest},
        };
        let nav = navigation("* Heading\nλ\r\n\r\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let row = witness.body.y;
        let x = witness.body.x;
        let mut canvas = Canvas::new(54, 30);
        let mut presenter = ScreenPresenter::default();
        for (text, source, boundary, column) in [("λ", 2..4, 2, 1), ("", 4..6, 0, 0)] {
            for byte in source.clone().chain(std::iter::once(source.end)) {
                for affinity in [Affinity::Before, Affinity::After] {
                    canvas.begin_frame(54, 30);
                    canvas.request_cursor(Some(CursorRequest {
                        witness: witness.clone(),
                        row,
                        boundary: CursorBoundary::Source { byte, affinity },
                        point: Hit { byte, affinity },
                    }));
                    canvas.text_mapped(row, x, text, witness.body.width);
                    canvas.capture_positions(row, &witness, |runs| {
                        runs.push(Run {
                            kind: Kind::Hidden,
                            rendered: boundary..boundary,
                            source: source.clone(),
                        });
                    });
                    assert_eq!(canvas.cursor(), Some((x + column, row)));
                    presenter.present(&mut io::sink(), &mut canvas).unwrap();
                    assert!(canvas.positions.hit(&witness, row, x + column).is_none());
                    canvas.region(witness.body).text(0, column, "overlay", 7);
                    assert_eq!(canvas.cursor(), None);
                }
            }
        }
        canvas.begin_frame(54, 30);
        canvas.request_cursor(Some(CursorRequest {
            witness: witness.clone(),
            row,
            boundary: CursorBoundary::Source {
                byte: 9,
                affinity: Affinity::Before,
            },
            point: Hit {
                byte: 9,
                affinity: Affinity::Before,
            },
        }));
        canvas.text_mapped(row, x, "λ", witness.body.width);
        canvas.capture_positions(row, &witness, |runs| {
            runs.push(Run {
                kind: Kind::Hidden,
                rendered: 8..8,
                source: 9..10,
            });
        });
        assert_eq!(canvas.cursor(), None);
    }
    #[test]
    fn cursor_uses_proved_glyph_geometry_and_overlay_erases_it() {
        use crate::{
            render::provenance::{Kind, Run},
            tui::canvas::{CursorBoundary, CursorRequest},
        };
        let nav = navigation("* Heading\nα界é words\n");
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        let text = "α界é words";
        let base = "* Heading\n".len();
        let row = witness.body.y;
        let x = witness.body.x;
        let mut canvas = Canvas::new(54, 30);
        for (byte, column) in [(0, 0), (2, 1), (5, 3), (6, 3), (text.len(), 10)] {
            canvas.begin_frame(54, 30);
            canvas.request_cursor(Some(CursorRequest {
                witness: witness.clone(),
                row,
                boundary: CursorBoundary::Source {
                    byte: base + byte,
                    affinity: Affinity::Before,
                },
                point: Hit {
                    byte: base + byte,
                    affinity: Affinity::Before,
                },
            }));
            canvas.text_mapped(row, x, text, witness.body.width);
            canvas.capture_positions(row, &witness, |runs| {
                runs.push(Run {
                    kind: Kind::Copied,
                    rendered: 0..text.len(),
                    source: base..base + text.len(),
                })
            });
            assert_eq!(
                canvas.cursor(),
                Some((x + column, row)),
                "source byte {byte}"
            );
            canvas.region(witness.body).text(0, column, "X", 1);
            assert_eq!(canvas.cursor(), None);
        }
        // A blank physical source line needs its explicit zero-width proof.
        canvas.begin_frame(54, 30);
        canvas.request_cursor(Some(CursorRequest {
            witness: witness.clone(),
            row,
            boundary: CursorBoundary::Source {
                byte: base,
                affinity: Affinity::Before,
            },
            point: Hit {
                byte: base,
                affinity: Affinity::Before,
            },
        }));
        canvas.text_mapped(row, x, "", witness.body.width);
        canvas.capture_positions(row, &witness, |runs| {
            runs.push(Run {
                kind: Kind::Copied,
                rendered: 0..0,
                source: base..base,
            })
        });
        assert_eq!(canvas.cursor(), Some((x, row)));

        // No correspondence means no cursor, even if the text has glyphs.
        canvas.begin_frame(54, 30);
        canvas.request_cursor(Some(CursorRequest {
            witness: witness.clone(),
            row,
            boundary: CursorBoundary::Display(0),
            point: Hit {
                byte: base,
                affinity: Affinity::Before,
            },
        }));
        canvas.text_mapped(row, x, text, witness.body.width);
        canvas.capture_positions(row, &witness, |_| {});
        assert_eq!(canvas.cursor(), None);
        // A point request cannot cross snapshot/layout ownership.
        let mut changed = witness.clone();
        changed.layout += 1;
        canvas.capture_positions(row, &changed, |runs| {
            runs.push(Run {
                kind: Kind::Copied,
                rendered: 0..text.len(),
                source: base..base + text.len(),
            })
        });
        assert_eq!(canvas.cursor(), None);
        // Replacement interiors have no invented source coordinates.
        for (byte, affinity, expected) in [
            (base, Affinity::Before, Some(x)),
            (base + 1, Affinity::Before, None),
            (base + 4, Affinity::After, Some(x + 3)),
        ] {
            canvas.begin_frame(54, 30);
            canvas.request_cursor(Some(CursorRequest {
                witness: witness.clone(),
                row,
                boundary: CursorBoundary::Source { byte, affinity },
                point: Hit { byte, affinity },
            }));
            canvas.text_mapped(row, x, "abc", witness.body.width);
            canvas.capture_positions(row, &witness, |runs| {
                runs.push(Run {
                    kind: Kind::Replacement,
                    rendered: 0..3,
                    source: base..base + 4,
                })
            });
            assert_eq!(canvas.cursor(), expected.map(|column| (column, row)));
        }
    }

    #[test]
    fn a_neighbour_row_wider_than_its_region_keeps_the_next_window_cells() {
        use crate::{
            render::provenance::{Kind, Run},
            tui::canvas::{CursorBoundary, CursorRequest, Rect},
        };
        let nav = navigation("* Heading\nright words\n");
        let mut right = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        right.body.x = 30;
        right.body.width = 24;
        let text = "right words";
        let base = "* Heading\n".len();
        let row = right.body.y;
        let mut canvas = Canvas::new(54, 30);
        canvas.begin_frame(54, 30);
        canvas.request_cursor(Some(CursorRequest {
            witness: right.clone(),
            row,
            boundary: CursorBoundary::Source {
                byte: base,
                affinity: Affinity::Before,
            },
            point: Hit {
                byte: base,
                affinity: Affinity::Before,
            },
        }));
        canvas.text_mapped(row, right.body.x, text, right.body.width);
        canvas.capture_positions(row, &right, |runs| {
            runs.push(Run {
                kind: Kind::Copied,
                rendered: 0..text.len(),
                source: base..base + text.len(),
            })
        });
        // The left window draws after the selected one, with a row span
        // (a projection width from before a split) wider than its region.
        let mut left = canvas.region(Rect {
            x: 0,
            y: row,
            width: 29,
            height: 1,
        });
        left.text_mapped(0, 0, "left words", 54);
        left.text(0, 0, "left words", 54);
        assert_eq!(canvas.cursor(), Some((right.body.x, row)));
        ScreenPresenter::default()
            .present(&mut io::sink(), &mut canvas)
            .unwrap();
        assert!(canvas.positions.hit(&right, row, right.body.x).is_some());
        assert!(canvas
            .positions
            .keyboard()
            .nearest_row_cell(&right, row, false)
            .is_some());
    }

    #[test]
    fn c307_presented_cells_commit_mask_fail_and_reject_stale_layout() {
        let mut nav = navigation("* Heading\nα界 é 👩‍💻 words\n");
        let mut canvas = Canvas::new(54, 30);
        let mut presenter = ScreenPresenter::default();
        let witness = draw(&mut nav, &mut canvas);
        let row = nav.app.view.plain_row(1);
        let first = row.find('α').unwrap();
        let screen_y = witness.body.y + 1;
        let screen_x = witness.body.x + crate::render::visible_width(&row[..first]);
        assert!(canvas.positions.hit(&witness, screen_y, screen_x).is_none());
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let hit = canvas.positions.hit(&witness, screen_y, screen_x).unwrap();
        assert_eq!(hit.byte, nav.app.source.find('α').unwrap());
        let wide = canvas
            .positions
            .hit(&witness, screen_y, screen_x + 2)
            .unwrap();
        assert_eq!(
            wide.byte,
            nav.app.source.find('界').unwrap() + '界'.len_utf8()
        );
        assert_eq!(wide.affinity, Affinity::After);
        let before = witness.clone();
        nav.app.reflow(54, 30);
        let changed = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        assert!(!canvas.positions.current(&changed));
        assert!(canvas.positions.current(&before));
        let witness = draw(&mut nav, &mut canvas);
        // A later overlay write erases source authority for its actual cells.
        canvas
            .region(witness.body)
            .text(1, 0, "overlay", witness.body.width);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        assert!(canvas.positions.hit(&witness, screen_y, screen_x).is_none());
        let witness = draw(&mut nav, &mut canvas);
        assert!(presenter.present(&mut Failing, &mut canvas).is_err());
        assert!(!canvas.positions.current(&witness));
        let witness = draw(&mut nav, &mut canvas);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        assert!(canvas.positions.hit(&witness, screen_y, screen_x).is_some());
        for _ in 0..3 {
            draw(&mut nav, &mut canvas);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                draw(&mut nav, &mut canvas);
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
            }
        });
        assert_eq!(allocations, 0);
    }
    #[test]
    fn c307_source_presented_raw_boundaries_and_warm_draw() {
        use crate::tui::{
            buffer_store::{BufferStore, Provisional},
            SourceView,
        };
        let path = Path::new("cell-map.rs");
        let text = format!(
            "// unsafe \u{202e} control\n// α界 {}\n",
            "x".repeat(100_000)
        );
        let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
        let link = crate::tui::FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::RUST_MODE,
            54,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        view.wait_until(
            "source provenance projection",
            SourceView::first_viewport_ready,
        );
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: (path.to_owned(), None).into(),
                    payload: (),
                },
                &crate::mode::RUST_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        store.admit_resource(runtime, resource.clone()).unwrap();
        store.activate(runtime).unwrap();
        let mut canvas = Canvas::new(54, 30);
        let mut presenter = ScreenPresenter::default();
        let mut draw = |view: &mut SourceView, canvas: &mut Canvas| {
            canvas.begin_frame(54, 30);
            canvas.positions.buffer = Some(runtime.buffer);
            view.draw(canvas).unwrap();
            presenter.present(&mut io::sink(), canvas).unwrap();
        };
        draw(&mut view, &mut canvas);
        let witness = view.position_witness(runtime.buffer, view.frame_layout());
        assert!(canvas.positions.current(&witness));
        // A prepared replacement grants its producer-proved endpoints, never
        // an interior byte of the unsafe UTF-8 control it replaces.
        let control = text.find('\u{202e}').unwrap();
        let hit = canvas
            .positions
            .hit(&witness, witness.body.y, witness.body.x + 10)
            .expect("replacement cell retains endpoint authority");
        assert!(hit.byte == control || hit.byte == control + '\u{202e}'.len_utf8());
        assert!(resource.text().unwrap().is_char_boundary(hit.byte));
        // Unchanged Unicode on the next very long projected line remains exact.
        let hit = canvas
            .positions
            .hit(&witness, witness.body.y + 1, witness.body.x + 3)
            .unwrap();
        assert_eq!(hit.byte, text.find('α').unwrap());
        assert!(resource.text().unwrap().is_char_boundary(hit.byte));
        for _ in 0..3 {
            draw(&mut view, &mut canvas);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                draw(&mut view, &mut canvas);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn c307_later_replacement_fragment_keeps_presented_endpoint_point() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let source = format!("* Heading\nx^{{{}}} after\n", "1234567890".repeat(12));
        let mut nav = navigation(&source);
        let mut canvas = Canvas::new(54, 30);
        let mut presenter = ScreenPresenter::default();
        let witness = draw(&mut nav, &mut canvas);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let syntax = source.find("^{").unwrap();
        let (row, column, hit) = (2..witness.body.height)
            .find_map(|row| {
                (0..witness.body.width).find_map(|column| {
                    let hit = canvas.positions.hit(
                        &witness,
                        witness.body.y + row,
                        witness.body.x + column,
                    )?;
                    (hit.byte == syntax && hit.affinity == Affinity::Before)
                        .then_some((row, column, hit))
                })
            })
            .expect("replacement spans later visible rows");
        let layout = nav.app.frame_layout();
        nav.app.mouse_in_with_position(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: (witness.body.x + column) as u16,
                row: (witness.body.y + row) as u16,
                modifiers: KeyModifiers::NONE,
            },
            layout,
            super::super::window::MouseTarget::Window(super::super::window::WindowId::FIRST),
            Some(super::super::motion::VisualPoint {
                witness: witness.clone(),
                target: CellTarget {
                    hit,
                    column: witness.body.x + column,
                    row: witness.body.y + row,
                },
                goal_column: None,
            }),
        );
        assert_eq!(nav.app.exact_point().unwrap().byte(), syntax);
        assert_eq!(nav.app.editor_origin().unwrap().offset, syntax);
        assert_eq!(nav.app.current_mark().unwrap().source_column, 2);
        nav.app.reflow(100, 30);
        assert_eq!(nav.app.exact_point().unwrap().byte(), syntax);
        assert_eq!(nav.app.editor_origin().unwrap().offset, syntax);
    }

    #[test]
    fn c307_presented_table_tab_and_block_positions_are_exact_and_warm() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let source = "* Heading\n| tableleft | tab\ttableword |\n#+begin_example\n,* blockword λ界\n#+end_example\n";
        for width in [100, 54] {
            let mut nav = navigation(source);
            nav.app.reflow(width, 30);
            let mut canvas = Canvas::new(width, 30);
            let mut presenter = ScreenPresenter::default();
            let draw = |nav: &mut Navigation, canvas: &mut Canvas| {
                canvas.begin_frame(width, 30);
                let id = buffer(nav);
                canvas.positions.buffer = Some(id);
                let layout = nav.app.frame_layout();
                nav.app.draw_in(canvas, layout).unwrap();
                nav.app.position_witness(id, layout)
            };
            for word in ["tableword", "blockword", "λ界"] {
                let witness = draw(&mut nav, &mut canvas);
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
                let byte = source.find(word).unwrap();
                let (row, column, hit) = (0..witness.body.height)
                    .find_map(|row| {
                        (0..witness.body.width).find_map(|column| {
                            let hit = canvas.positions.hit(
                                &witness,
                                witness.body.y + row,
                                witness.body.x + column,
                            )?;
                            (hit.byte == byte && hit.affinity == Affinity::Before)
                                .then_some((row, column, hit))
                        })
                    })
                    .unwrap_or_else(|| {
                        panic!(
                            "actual painted producer lacks source cell for {word} at width {width}"
                        )
                    });
                nav.app.mouse_in_with_position(
                    MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: (witness.body.x + column) as u16,
                        row: (witness.body.y + row) as u16,
                        modifiers: KeyModifiers::NONE,
                    },
                    nav.app.frame_layout(),
                    super::super::window::MouseTarget::Window(
                        super::super::window::WindowId::FIRST,
                    ),
                    Some(super::super::motion::VisualPoint {
                        witness: witness.clone(),
                        target: CellTarget {
                            hit,
                            column: witness.body.x + column,
                            row: witness.body.y + row,
                        },
                        goal_column: None,
                    }),
                );
                assert_eq!(nav.app.exact_point().unwrap().byte(), byte);
                assert_eq!(nav.app.editor_origin().unwrap().offset, byte);
            }
            let witness = draw(&mut nav, &mut canvas);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            let comma = source.find(",*").unwrap();
            for row in 0..witness.body.height {
                for column in 0..witness.body.width {
                    if let Some(hit) = canvas.positions.hit(
                        &witness,
                        witness.body.y + row,
                        witness.body.x + column,
                    ) {
                        assert_ne!(hit.byte, comma, "omitted comma never gains a painted hit");
                    }
                }
            }
            for _ in 0..3 {
                draw(&mut nav, &mut canvas);
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
            }
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..8 {
                    draw(&mut nav, &mut canvas);
                    presenter.present(&mut io::sink(), &mut canvas).unwrap();
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn c307_cluster_gap_cannot_gain_copied_cell_authority() {
        let mut nav = navigation("* H\ná\n");
        let mut canvas = Canvas::new(54, 30);
        canvas.positions.buffer = Some(buffer(&nav));
        let witness = nav
            .app
            .position_witness(buffer(&nav), nav.app.frame_layout());
        canvas.region(witness.body).text_mapped(0, 0, "á", 54);
        canvas
            .region(witness.body)
            .capture_positions(0, &witness, |runs| {
                runs.push(crate::render::provenance::Run {
                    kind: crate::render::provenance::Kind::Copied,
                    rendered: 0..1,
                    source: 0..1,
                });
                runs.push(crate::render::provenance::Run {
                    kind: crate::render::provenance::Kind::Copied,
                    rendered: 2..3,
                    source: 2..3,
                });
            });
        canvas.positions.completed();
        assert!(canvas
            .positions
            .hit(&witness, witness.body.y, witness.body.x)
            .is_none());
        nav.app.record_resize(100, 30);
        assert!(!canvas.positions.current(
            &nav.app
                .position_witness(buffer(&nav), nav.app.frame_layout())
        ));
    }
}
