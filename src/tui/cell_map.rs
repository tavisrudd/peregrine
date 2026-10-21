//! Bounded byte authority for the successfully presented body cells.
use super::{buffer_store::BufferId, canvas::Rect, window::WindowRef};
use crate::{
    document::{Affinity, PreparedRevision},
    resource::ResourceBytes,
};
use std::{ops::Range, sync::Arc};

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
/// Everything that decided one window's body cells apart from point, as a
/// value. A frame keeps the body cells it last presented only when this and
/// the frame's own inputs equal that frame's record; any difference repaints
/// the whole body.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct BodyPaint {
    /// Window, buffer snapshot, body rectangle, top, projection, folds and
    /// narrowing scope.
    pub witness: Witness,
    /// The link under the pointer, as (window row, first column, end column).
    pub hover: Option<(usize, usize, usize)>,
    /// View-owned revisions of the rest of what its rows show: installed
    /// background styling and display settings outside the witness.
    pub revisions: [u64; 6],
}

/// One frame's body paint, recorded with the cells it describes and
/// accepted with them.
#[derive(Clone)]
pub(super) struct PaintRecord {
    pub paint: BodyPaint,
    pub layout: super::window::FrameLayout,
    /// Face generation the rows were painted in.
    pub theme: u64,
    /// Canvas colour and cluster identity generation of the painted cells.
    pub generation: u64,
    /// Point's frame row, painted again by the next frame that keeps the body.
    pub point_row: Option<usize>,
}
impl PaintRecord {
    /// Whether `other` paints the same body cells, wherever point is.
    pub(super) fn same_cells(&self, other: &Self) -> bool {
        self.paint == other.paint
            && self.layout == other.layout
            && self.theme == other.theme
            && self.generation == other.generation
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

#[derive(Clone, Copy)]
struct Cell {
    owner: usize,
    #[cfg(test)]
    mouse_hit: Option<Hit>,
    motion_hit: Hit,
    word: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CellTarget {
    pub hit: Hit,
    pub column: usize,
    pub row: usize,
}
#[derive(Default)]
struct Image {
    width: usize,
    cells: Vec<Option<Cell>>,
    owners: Vec<Witness>,
    cursor: Option<(usize, usize)>,
    cursor_hit: Option<Hit>,
    /// The selected window's body paint for these cells, when it has one.
    paint: Option<PaintRecord>,
}
impl Image {
    fn begin(&mut self, width: usize, height: usize) {
        self.width = width;
        self.cells.resize(width.saturating_mul(height), None);
        self.cells.fill(None);
        self.owners.clear();
        self.cursor = None;
        self.cursor_hit = None;
        self.paint = None;
    }
    fn erase(&mut self, row: usize, columns: Range<usize>) {
        let start = row.saturating_mul(self.width);
        let from = start.saturating_add(columns.start.min(self.width));
        let to = start.saturating_add(columns.end.min(self.width));
        if let Some(cells) = self.cells.get_mut(from..to) {
            cells.fill(None);
        }
    }
}
#[derive(Default)]
pub(super) struct PresentedCells {
    pending: Image,
    accepted: Image,
    pub buffer: Option<BufferId>,
    known: bool,
    pub scratch: Vec<crate::render::provenance::Run>,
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
        self.pending.begin(width, height);
        self.buffer = None;
    }
    pub fn erase(&mut self, row: usize, columns: Range<usize>) {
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
        #[cfg(test)]
        let width = columns.end.saturating_sub(columns.start);
        for column in columns.clone() {
            #[cfg(test)]
            let trailing = width > 1 && column - columns.start >= width.div_ceil(2);
            let cell = Cell {
                owner,
                word,
                motion_hit: Hit {
                    byte: before,
                    affinity: Affinity::Before,
                },
                #[cfg(test)]
                mouse_hit: Some(Hit {
                    byte: if trailing { _after } else { before },
                    affinity: if trailing {
                        Affinity::After
                    } else {
                        Affinity::Before
                    },
                }),
            };
            if let Some(slot) = self
                .pending
                .cells
                .get_mut(row * self.pending.width + column)
            {
                *slot = Some(cell);
            }
        }
    }
    /// A producer-proved empty line or end-of-row boundary. Unlike a glyph,
    /// this grants keyboard point authority without granting a mouse hit.
    pub fn boundary(&mut self, owner: usize, row: usize, column: usize, hit: Hit) {
        if column >= self.pending.width {
            return;
        }
        let Some(index) = row
            .checked_mul(self.pending.width)
            .and_then(|at| at.checked_add(column))
        else {
            return;
        };
        if let Some(slot) = self
            .pending
            .cells
            .get_mut(index)
            .filter(|slot| slot.is_none())
        {
            *slot = Some(Cell {
                owner,
                #[cfg(test)]
                mouse_hit: None,
                motion_hit: hit,
                word: false,
            });
        }
    }

    /// Record the body paint of the frame being drawn; it is accepted only
    /// with a successful presentation.
    pub fn record_paint(&mut self, record: Option<PaintRecord>) {
        self.pending.paint = record;
    }
    pub fn pending_paint(&self) -> Option<&PaintRecord> {
        self.pending.paint.as_ref()
    }
    /// Describe the pending cells by the paint their painter ended with.
    pub fn update_paint(&mut self, paint: BodyPaint) {
        if let Some(record) = &mut self.pending.paint {
            record.paint = paint;
        }
    }
    /// Every pending or accepted cell's proof with its owner, for comparing
    /// two compositions of one frame.
    #[cfg(test)]
    pub fn proofs(&self, accepted: bool) -> Vec<Option<Proof>> {
        let image = if accepted {
            &self.accepted
        } else {
            &self.pending
        };
        image
            .cells
            .iter()
            .map(|cell| {
                cell.map(|cell| Proof {
                    owner: image.owners.get(cell.owner).cloned(),
                    motion: cell.motion_hit,
                    mouse: cell.mouse_hit,
                    word: cell.word,
                })
            })
            .collect()
    }
    /// The accepted record, when it paints the same body cells as `record`
    /// and the accepted cells still prove its window.
    pub fn reusable(&self, record: &PaintRecord) -> Option<&PaintRecord> {
        self.accepted.paint.as_ref().filter(|accepted| {
            self.known
                && self.accepted.width == self.pending.width
                && accepted.same_cells(record)
                && self
                    .accepted
                    .owners
                    .iter()
                    .any(|owner| owner == &record.paint.witness)
        })
    }
    /// Carry the accepted proofs of `witness` on `row` into the pending image,
    /// for a row whose presented cells the frame keeps.
    pub fn keep_row(&mut self, witness: &Witness, row: usize) {
        let Some(accepted) = self
            .accepted
            .owners
            .iter()
            .position(|owner| owner == witness)
        else {
            return;
        };
        let owner = self.owner(witness);
        let width = self.pending.width;
        let start = row.saturating_mul(width);
        let (Some(from), Some(to)) = (
            self.accepted.cells.get(start..start + width),
            self.pending.cells.get_mut(start..start + width),
        ) else {
            return;
        };
        for (to, from) in to.iter_mut().zip(from) {
            if let Some(cell) = from.filter(|cell| cell.owner == accepted) {
                *to = Some(Cell { owner, ..cell });
            }
        }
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
            known: self.known,
        }
    }
    /// Producer proof for keyboard continuation only. Pointer APIs never read
    /// this image; successful terminal publication alone accepts it.
    pub fn staged_keyboard(&self) -> KeyboardCells<'_> {
        KeyboardCells {
            image: &self.pending,
            known: true,
        }
    }
    #[cfg(test)]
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
        KeyboardCells {
            image: &self.pending,
            known: true,
        }
        .pointer_cell(witness, row, column)
    }
    pub fn completed(&mut self) {
        std::mem::swap(&mut self.pending, &mut self.accepted);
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
        let cell = self
            .accepted
            .cells
            .get(row.checked_mul(self.accepted.width)?.checked_add(column)?)?
            .as_ref()?;
        (self.accepted.owners.get(cell.owner)? == witness)
            .then_some(cell.mouse_hit)
            .flatten()
    }
}

/// Bounded, producer-proved keyboard geometry. It deliberately has no pointer
/// or presentation-commit operations; its lifetime cannot outlive composition.
pub(super) struct KeyboardCells<'a> {
    image: &'a Image,
    known: bool,
}
impl KeyboardCells<'_> {
    pub fn accepted_cursor(&self, witness: &Witness, hit: Hit) -> Option<(usize, usize)> {
        if self.image.cursor_hit != Some(hit) {
            return None;
        }
        let cursor = self.image.cursor?;
        self.motion_cell(witness, cursor.1, cursor.0)
            .map(|_| cursor)
    }
    fn motion_cell(&self, witness: &Witness, row: usize, column: usize) -> Option<CellTarget> {
        if !self.known {
            return None;
        }
        Self::image_cell(self.image, witness, row, column)
    }
    fn image_cell(
        image: &Image,
        witness: &Witness,
        row: usize,
        column: usize,
    ) -> Option<CellTarget> {
        if column < witness.body.x
            || column >= witness.body.x.saturating_add(witness.body.width)
            || row < witness.body.y
            || row >= witness.body.y.saturating_add(witness.body.height)
        {
            return None;
        }
        let cell = image
            .cells
            .get(row.checked_mul(image.width)?.checked_add(column)?)?
            .as_ref()?;
        (image.owners.get(cell.owner) == Some(witness)).then_some(CellTarget {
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
        if !self.current(witness) || self.image.width == 0 {
            return None;
        }
        let target =
            |index| self.motion_cell(witness, index / self.image.width, index % self.image.width);
        if forward {
            (0..self.image.cells.len()).find_map(target)
        } else {
            (0..self.image.cells.len()).rev().find_map(target)
        }
    }
    /// The first or last proved point on one presented visual row.
    pub fn row_edge(&self, witness: &Witness, row: usize, end: bool) -> Option<CellTarget> {
        if !self.current(witness)
            || self.image.width == 0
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
                .min(self.image.width);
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
        let rows = self.image.cells.len().checked_div(self.image.width)?;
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
                .min(self.image.width))
            .filter_map(|column| self.motion_cell(witness, row, column))
            .min_by_key(|target| target.column.abs_diff(goal))
    }
    /// Classification belongs to the painted glyph, never its concealed source.
    pub fn cell_word(&self, witness: &Witness, current: (usize, usize)) -> Option<bool> {
        self.motion_cell(witness, current.1, current.0)?;
        self.image
            .cells
            .get(
                current
                    .1
                    .checked_mul(self.image.width)?
                    .checked_add(current.0)?,
            )?
            .as_ref()
            .map(|cell| cell.word)
    }

    /// Moves in painted row order, skipping cells without producer authority.
    /// The image is bounded to the successfully presented viewport.
    pub fn next_cell(
        &self,
        witness: &Witness,
        current: (usize, usize),
        forward: bool,
    ) -> Option<CellTarget> {
        if !self.current(witness) || self.image.width == 0 {
            return None;
        }
        let at = current
            .1
            .checked_mul(self.image.width)?
            .checked_add(current.0)?;
        if forward {
            (at.checked_add(1)?..self.image.cells.len()).find_map(|index| {
                self.motion_cell(witness, index / self.image.width, index % self.image.width)
            })
        } else {
            (0..at.min(self.image.cells.len())).rev().find_map(|index| {
                self.motion_cell(witness, index / self.image.width, index % self.image.width)
            })
        }
    }
    /// Finds the first proved visual cell for a source point after a jump.
    pub fn cell_for_hit(&self, witness: &Witness, hit: Hit) -> Option<CellTarget> {
        if !self.current(witness) || self.image.width == 0 {
            return None;
        }
        self.image.cells.iter().enumerate().find_map(|(index, _)| {
            self.motion_cell(witness, index / self.image.width, index % self.image.width)
                .filter(|target| target.hit == hit)
        })
    }
    pub fn current(&self, witness: &Witness) -> bool {
        self.known && self.image.owners.iter().any(|owner| owner == witness)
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
