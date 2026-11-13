use crate::StyledCell;

type RowTrim<'a> = dyn Fn(&[StyledCell], &[StyledCell]) -> Option<std::ops::Range<usize>> + 'a;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Rect {
    pub const fn new(x: usize, y: usize, width: usize, height: usize) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn right(self) -> usize {
        self.x + self.width
    }

    fn bottom(self) -> usize {
        self.y + self.height
    }

    fn touches(self, other: Self) -> bool {
        self.x <= other.right()
            && other.x <= self.right()
            && self.y <= other.bottom()
            && other.y <= self.bottom()
    }

    fn area(self) -> usize {
        self.width * self.height
    }

    fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurfaceError {
    InvalidSize,
    InvalidRect,
    /// The composer was created with no room for dirty rectangles.
    NeedDirtyCapacity,
}

/// One window's retained final cells. It has no terminal coordinates.
pub struct WindowSurface {
    width: usize,
    height: usize,
    cells: Vec<StyledCell>,
}

impl WindowSurface {
    pub fn new(width: usize, height: usize) -> Result<Self, SurfaceError> {
        let len = width.checked_mul(height).ok_or(SurfaceError::InvalidSize)?;
        Ok(Self {
            width,
            height,
            cells: vec![StyledCell::default(); len],
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    pub fn cells_mut(&mut self) -> &mut [StyledCell] {
        &mut self.cells
    }
    pub fn cells(&self) -> &[StyledCell] {
        &self.cells
    }
}

/// A terminal-independent changed run from the last completed frame.
#[derive(Debug, PartialEq, Eq)]
pub struct DiffRun<'a> {
    pub x: usize,
    pub y: usize,
    pub cells: &'a [StyledCell],
}

/// Retained frame cells and bounded dirty rectangles. The caller stages
/// window surfaces, emits `diff()` runs, then calls `commit()` only after the
/// terminal writer successfully finishes that frame.
pub struct FrameComposer {
    width: usize,
    height: usize,
    front: Vec<StyledCell>,
    back: Vec<StyledCell>,
    dirty: Vec<Rect>,
    /// Transaction membership, independent of cell equality or scratch freshness.
    dirty_rows: Vec<u64>,
    initialized: bool,
    force_full: bool,
    /// `back` holds an older image than `front` after a commit that swapped
    /// the two instead of copying; a partial write must first restore it.
    back_stale: bool,
    // Debug receipts observe real staging, diff access and commit sites. They
    // are absent from release builds, including the instruction workload.
    #[cfg(debug_assertions)]
    staged_rows: Vec<bool>,
    #[cfg(debug_assertions)]
    diff_rows: std::cell::RefCell<Vec<bool>>,
    #[cfg(debug_assertions)]
    committed_rows: Vec<bool>,
}

impl FrameComposer {
    /// Allocation happens here, before painting. `dirty_capacity` is the
    /// number of separated rectangles this frame tracks before it merges the
    /// closest pair; it must be at least one.
    pub fn new(width: usize, height: usize, dirty_capacity: usize) -> Result<Self, SurfaceError> {
        let len = width.checked_mul(height).ok_or(SurfaceError::InvalidSize)?;
        Ok(Self {
            width,
            height,
            front: vec![StyledCell::default(); len],
            back: vec![StyledCell::default(); len],
            dirty: Vec::with_capacity(dirty_capacity),
            dirty_rows: vec![0; height.div_ceil(64)],
            initialized: false,
            force_full: true,
            back_stale: false,
            #[cfg(debug_assertions)]
            staged_rows: vec![false; height],
            #[cfg(debug_assertions)]
            diff_rows: std::cell::RefCell::new(vec![false; height]),
            #[cfg(debug_assertions)]
            committed_rows: vec![false; height],
        })
    }

    /// Rows actually staged, visited by diff and committed in this frame.
    /// Debug-only accounting keeps instruction comparisons uninstrumented.
    #[cfg(debug_assertions)]
    pub fn debug_row_work(&self) -> (usize, usize, usize) {
        (
            self.staged_rows.iter().filter(|row| **row).count(),
            self.diff_rows.borrow().iter().filter(|row| **row).count(),
            self.committed_rows.iter().filter(|row| **row).count(),
        )
    }

    #[cfg(debug_assertions)]
    fn reset_row_work(&mut self) {
        self.staged_rows.fill(false);
        self.diff_rows.get_mut().fill(false);
        self.committed_rows.fill(false);
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    pub fn dirty_count(&self) -> usize {
        self.dirty.len()
    }

    /// Whether the pending transaction must replace the physical image.
    pub fn requires_full_output(&self) -> bool {
        !self.initialized || self.force_full
    }

    /// The actual staged footprint, including wide-glyph expansion and a
    /// forced complete image. Read-only diagnostics do not change the diff.
    pub fn staged_damage(&self) -> &[Rect] {
        &self.dirty
    }

    /// Row `y` of the staged image.
    pub fn row(&self, y: usize) -> &[StyledCell] {
        &self.back[y * self.width..(y + 1) * self.width]
    }

    /// Whether a frame has been committed, so `presented_row` holds it.
    pub fn presented(&self) -> bool {
        self.initialized
    }

    /// Row `y` of the last committed image: what the terminal shows after a
    /// successful write, independent of whether its physical state is known.
    pub fn presented_row(&self, y: usize) -> &[StyledCell] {
        &self.front[y * self.width..(y + 1) * self.width]
    }

    /// Stage `window`, a surface the size of the whole frame, by exchanging
    /// its cells with the staged image instead of copying them. `window`
    /// then holds the cells of an earlier frame, which the caller repaints
    /// before staging it again. Only composer tests currently call this
    /// swapping API; the live TUI retains its canvas and uses `stage_spans`.
    pub fn stage_frame(&mut self, window: &mut WindowSurface) -> Result<(), SurfaceError> {
        if window.width != self.width || window.height != self.height {
            return Err(SurfaceError::InvalidRect);
        }
        #[cfg(debug_assertions)]
        {
            self.reset_row_work();
            self.staged_rows.fill(true);
        }
        let whole = Rect::new(0, 0, self.width, self.height);
        self.mark_dirty(whole)?;
        std::mem::swap(&mut self.back, &mut window.cells);
        self.back_stale = false;
        self.repair_wide_edges(whole);
        Ok(())
    }

    /// Stage complete painted rows from a persistent canvas. Untouched rows
    /// need neither a restore of `back` nor a cell read from the canvas.
    /// Capacity must cover the separated row spans, so dirty merging cannot
    /// pull an unpainted gap into the diff or commit.
    pub fn stage_rows(
        &mut self,
        window: &WindowSurface,
        painted: &[bool],
    ) -> Result<(), SurfaceError> {
        if window.width != self.width
            || window.height != self.height
            || painted.len() != self.height
        {
            return Err(SurfaceError::InvalidRect);
        }
        #[cfg(debug_assertions)]
        self.reset_row_work();
        self.dirty.clear();
        self.dirty_rows.fill(0);
        if !self.initialized || self.force_full {
            #[cfg(debug_assertions)]
            self.staged_rows.fill(true);
            self.mark_dirty(Rect::new(0, 0, self.width, self.height))?;
            self.back.copy_from_slice(&window.cells);
            self.back_stale = false;
            self.repair_wide_edges(Rect::new(0, 0, self.width, self.height));
            return Ok(());
        }
        // Reserve outside painting in new(); never grow this list per frame.
        let spans = painted
            .iter()
            .copied()
            .fold((0, false), |(count, previous), row| {
                (count + usize::from(row && !previous), row)
            })
            .0;
        if spans > self.dirty.capacity() {
            return Err(SurfaceError::NeedDirtyCapacity);
        }
        for (y, painted) in painted.iter().copied().enumerate() {
            if painted {
                #[cfg(debug_assertions)]
                {
                    self.staged_rows[y] = true;
                }
                let rect = Rect::new(0, y, self.width, 1);
                self.mark_dirty(rect)?;
                let start = y * self.width;
                self.back[start..start + self.width]
                    .copy_from_slice(&window.cells[start..start + self.width]);
                self.repair_wide_edges(rect);
            }
        }
        Ok(())
    }

    /// Reserve the producer's bounded damage workspace when its layout grows.
    pub fn reserve_spans(&mut self, capacity: usize) {
        if self.dirty.capacity() < capacity {
            self.dirty
                .reserve(capacity.saturating_sub(self.dirty.len()));
        }
    }

    /// Stage producer-owned row spans without comparing or copying the gaps.
    /// Spans are sorted by (row, column), non-overlapping, and one row high.
    /// Unlike general dirty rectangles, these never merge across kept cells.
    pub fn stage_spans(
        &mut self,
        window: &WindowSurface,
        spans: &[Rect],
    ) -> Result<(), SurfaceError> {
        if window.width != self.width || window.height != self.height {
            return Err(SurfaceError::InvalidRect);
        }
        let mut previous = None;
        for span in spans {
            if span.height != 1
                || span.width == 0
                || span.y >= self.height
                || span
                    .x
                    .checked_add(span.width)
                    .is_none_or(|end| end > self.width)
                || previous.is_some_and(|(y, end)| span.y < y || (span.y == y && span.x < end))
            {
                return Err(SurfaceError::InvalidRect);
            }
            previous = Some((span.y, span.right()));
        }
        if spans.len() > self.dirty.capacity() {
            return Err(SurfaceError::NeedDirtyCapacity);
        }
        #[cfg(debug_assertions)]
        self.reset_row_work();
        self.dirty.clear();
        self.dirty_rows.fill(0);
        if !self.initialized || self.force_full {
            self.dirty.push(Rect::new(0, 0, self.width, self.height));
            self.mark_rows(Rect::new(0, 0, self.width, self.height));
            self.back.copy_from_slice(&window.cells);
            self.back_stale = false;
            #[cfg(debug_assertions)]
            self.staged_rows.fill(true);
            self.repair_wide_edges(Rect::new(0, 0, self.width, self.height));
            return Ok(());
        }
        for span in spans {
            let base = span.y * self.width;
            let mut left = span.x;
            let mut right = span.right();
            // A damaged half of a wide glyph owns its other half too, in
            // either image. Ordinary pane edges never cross such a glyph.
            if left > 0
                && (self.front[base + left].is_wide_continuation()
                    || window.cells[base + left].is_wide_continuation())
            {
                left -= 1;
            }
            if right < self.width
                && (self.front[base + right - 1].is_wide_lead()
                    || window.cells[base + right - 1].is_wide_lead())
            {
                right += 1;
            }
            self.back[base + left..base + right]
                .copy_from_slice(&window.cells[base + left..base + right]);
            self.dirty.push(Rect::new(left, span.y, right - left, 1));
            self.mark_rows(Rect::new(left, span.y, right - left, 1));
            #[cfg(debug_assertions)]
            {
                self.staged_rows[span.y] = true;
            }
        }
        // Wide-glyph expansion can join adjacent spans, but never a gap.
        let mut used = 0;
        for index in 0..self.dirty.len() {
            let span = self.dirty[index];
            if used > 0
                && self.dirty[used - 1].y == span.y
                && self.dirty[used - 1].right() >= span.x
            {
                self.dirty[used - 1] = self.dirty[used - 1].union(span);
            } else {
                self.dirty[used] = span;
                used += 1;
            }
        }
        self.dirty.truncate(used);
        // DiffRuns walks rectangles left-to-right within each row.
        self.dirty.sort_unstable_by_key(|span| (span.x, span.y));
        // Equal adjacent row spans form one rectangle without adding cells.
        // This retains the existing diff iterator's bounded rectangle walk.
        let mut used = 0;
        for index in 0..self.dirty.len() {
            let span = self.dirty[index];
            if used > 0
                && self.dirty[used - 1].x == span.x
                && self.dirty[used - 1].width == span.width
                && self.dirty[used - 1].bottom() == span.y
            {
                self.dirty[used - 1].height += 1;
            } else {
                self.dirty[used] = span;
                used += 1;
            }
        }
        self.dirty.truncate(used);
        Ok(())
    }

    /// Make the staged image equal the completed one again before a
    /// partial write, after a commit that swapped them.
    fn restore_back(&mut self) {
        if self.back_stale {
            self.back.copy_from_slice(&self.front);
            self.back_stale = false;
        }
    }

    /// The part of `rect` inside the frame, or `None` when none of it is.
    fn clip(&self, rect: Rect) -> Option<Rect> {
        if rect.x >= self.width || rect.y >= self.height {
            return None;
        }
        let width = rect.width.min(self.width - rect.x);
        let height = rect.height.min(self.height - rect.y);
        (width > 0 && height > 0).then_some(Rect::new(rect.x, rect.y, width, height))
    }

    /// Add `rect` to the dirty set. Touching rectangles merge. When the set
    /// is full, `rect` merges with the rectangle whose union grows least, so
    /// a frame never fails for having too many separate changes. The set
    /// stays sorted by `x`, which lets `diff` walk each row left to right.
    fn mark_dirty(&mut self, mut rect: Rect) -> Result<(), SurfaceError> {
        if rect.width == 0 || rect.height == 0 {
            return Ok(());
        }
        if self.dirty.capacity() == 0 {
            return Err(SurfaceError::NeedDirtyCapacity);
        }
        loop {
            let touching = self.dirty.iter().position(|other| rect.touches(*other));
            let merge = touching.or_else(|| {
                (self.dirty.len() == self.dirty.capacity())
                    .then(|| {
                        self.dirty
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, other)| rect.union(**other).area() - other.area())
                    })
                    .flatten()
                    .map(|(index, _)| index)
            });
            match merge {
                Some(index) => rect = rect.union(self.dirty.remove(index)),
                None => break,
            }
        }
        let at = self.dirty.partition_point(|other| other.x <= rect.x);
        self.dirty.insert(at, rect);
        self.mark_rows(rect);
        Ok(())
    }

    /// Copy a local window rectangle into its frame position, clipped to the
    /// frame. No allocation, parser access, or terminal output occurs here.
    pub fn blit_window(
        &mut self,
        window_rect: Rect,
        window: &WindowSurface,
        local: Rect,
    ) -> Result<(), SurfaceError> {
        if window_rect.width != window.width || window_rect.height != window.height {
            return Err(SurfaceError::InvalidRect);
        }
        if local
            .x
            .checked_add(local.width)
            .is_none_or(|end| end > window.width)
            || local
                .y
                .checked_add(local.height)
                .is_none_or(|end| end > window.height)
        {
            return Err(SurfaceError::InvalidRect);
        }
        // The window may hang past the frame edge, for example just after a
        // resize; only its visible part is copied.
        let (Some(x), Some(y)) = (
            window_rect.x.checked_add(local.x),
            window_rect.y.checked_add(local.y),
        ) else {
            return Ok(());
        };
        let Some(global) = self.clip(Rect::new(x, y, local.width, local.height)) else {
            return Ok(());
        };
        self.restore_back();
        self.mark_dirty(self.with_edge_columns(global))?;
        for row in 0..global.height {
            let src = (local.y + row) * window.width + local.x;
            let dst = (global.y + row) * self.width + global.x;
            self.back[dst..dst + global.width]
                .copy_from_slice(&window.cells[src..src + global.width]);
        }
        self.repair_wide_edges(global);
        Ok(())
    }

    /// Clear a frame region using a caller-chosen cell, such as when a
    /// window is closed or a split divider moves. The fill cell is always one
    /// column wide; its wide-glyph flags are dropped. `rect` is clipped to
    /// the frame.
    pub fn fill(&mut self, rect: Rect, cell: StyledCell) -> Result<(), SurfaceError> {
        let Some(rect) = self.clip(rect) else {
            return Ok(());
        };
        self.restore_back();
        self.mark_dirty(self.with_edge_columns(rect))?;
        let cell = StyledCell {
            flags: cell.flags & !(StyledCell::WIDE_LEAD | StyledCell::WIDE_CONTINUATION),
            ..cell
        };
        for row in rect.y..rect.bottom() {
            let start = row * self.width + rect.x;
            self.back[start..start + rect.width].fill(cell);
        }
        self.repair_wide_edges(rect);
        Ok(())
    }

    /// `rect` plus the frame column on each side, where a write can orphan
    /// half of a wide glyph that `repair_wide_edges` then erases.
    fn with_edge_columns(&self, rect: Rect) -> Rect {
        if rect.width == 0 || rect.height == 0 {
            return rect;
        }
        let x = rect.x.saturating_sub(1);
        let right = (rect.right() + 1).min(self.width);
        Rect::new(x, rect.y, right - x, rect.height)
    }

    /// Keep every wide glyph in the staged image whole after a write to
    /// `rect`. A wide glyph cut by the rectangle edge, on either side, is
    /// replaced by erased single-column cells, as a terminal would blank it.
    fn repair_wide_edges(&mut self, rect: Rect) {
        if rect.width == 0 {
            return;
        }
        let right = rect.right() - 1;
        for row in rect.y..rect.bottom() {
            let base = row * self.width;
            let back = &mut self.back[base..base + self.width];
            // A written continuation cannot pair with a lead outside the
            // write, and a written lead cannot pair with a continuation
            // outside it.
            if back[rect.x].is_wide_continuation() {
                back[rect.x] = back[rect.x].erased();
            }
            if back[right].is_wide_lead() {
                back[right] = back[right].erased();
            }
            if rect.x > 0 && back[rect.x - 1].is_wide_lead() {
                back[rect.x - 1] = back[rect.x - 1].erased();
            }
            if right + 1 < self.width && back[right + 1].is_wide_continuation() {
                back[right + 1] = back[right + 1].erased();
            }
        }
    }

    /// Iterate only changed runs inside dirty rectangles, in row-major order.
    /// No run vector is created. `front` is unchanged until `commit()`. A run always holds
    /// whole glyphs: it never starts on a wide continuation cell or ends on
    /// a wide lead, even when only one half of the glyph changed. Writers
    /// print each lead's glyph and skip its continuation cell.
    pub fn diff(&self) -> DiffRuns<'_> {
        DiffRuns {
            frame: self,
            baseline: None,
            rect: 0,
            // A full repaint emits every row; otherwise start at the first
            // dirty row.
            y: if !self.initialized || self.force_full {
                0
            } else {
                self.next_dirty_row(0).unwrap_or(self.height)
            },
            x: 0,
        }
    }

    fn mark_rows(&mut self, rect: Rect) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let first = rect.y / 64;
        let last = (rect.bottom() - 1) / 64;
        for (offset, bits) in self.dirty_rows[first..=last].iter_mut().enumerate() {
            let base = (first + offset) * 64;
            let from = rect.y.saturating_sub(base);
            let to = (rect.bottom() - base).min(64);
            *bits |= (u64::MAX << from) & (u64::MAX >> (64 - to));
        }
    }

    fn next_dirty_row(&self, from: usize) -> Option<usize> {
        if from >= self.height {
            return None;
        }
        let mut word = from / 64;
        let mut bits = self.dirty_rows[word] & (u64::MAX << (from % 64));
        loop {
            if bits != 0 {
                return Some(word * 64 + bits.trailing_zeros() as usize);
            }
            word += 1;
            bits = *self.dirty_rows.get(word)?;
        }
    }

    /// Trim each staged span to its first and last changed cell. The callback
    /// receives equally sized slices inside damage and must return a nonempty,
    /// in-bounds range, or None for equality. No comparisons visit kept gaps.
    /// The ordinary diff iterator and its exact changed-run semantics stay intact.
    pub fn diff_with<'a>(
        &'a self,
        trim: &'a RowTrim<'a>,
    ) -> impl Iterator<Item = DiffRun<'a>> + 'a {
        self.diff_with_baseline(trim, None)
    }

    /// Compare damaged rows with a caller-supplied accepted-row correspondence.
    /// A missing row is exposed by the terminal operation and must be written.
    pub fn diff_with_baseline<'a>(
        &'a self,
        trim: &'a RowTrim<'a>,
        baseline: Option<&'a dyn Fn(usize) -> Option<usize>>,
    ) -> impl Iterator<Item = DiffRun<'a>> + 'a {
        let mut runs = self.diff();
        runs.baseline = baseline;
        std::iter::from_fn(move || runs.next_trimmed(Some(trim)))
    }

    /// A superseded, unpresented frame is discarded before staging a newer
    /// snapshot. The last completed image remains the diff baseline.
    pub fn discard_pending(&mut self) {
        if !self.initialized {
            self.back.fill(StyledCell::default());
        } else {
            for rect in &self.dirty {
                for row in rect.y..rect.bottom() {
                    let start = row * self.width + rect.x;
                    self.back[start..start + rect.width]
                        .copy_from_slice(&self.front[start..start + rect.width]);
                }
            }
        }
        self.dirty.clear();
        self.dirty_rows.fill(0);
    }

    /// A short or failed terminal write makes its physical contents unknown.
    /// The next diff emits a full image, even if no logical cell changed.
    pub fn terminal_state_unknown(&mut self) {
        self.force_full = true;
    }

    /// Call only after a successful complete terminal write. A commit of
    /// the whole frame swaps the two images instead of copying; the staged
    /// image is restored only if a later partial write needs it.
    pub fn commit(&mut self) {
        let whole = Rect::new(0, 0, self.width, self.height);
        if !self.initialized || self.force_full || self.dirty.as_slice() == [whole] {
            #[cfg(debug_assertions)]
            self.committed_rows.fill(true);
            std::mem::swap(&mut self.front, &mut self.back);
            self.back_stale = true;
            self.initialized = true;
            self.force_full = false;
            self.dirty.clear();
            self.dirty_rows.fill(0);
            return;
        }
        for rect in &self.dirty {
            for row in rect.y..rect.bottom() {
                #[cfg(debug_assertions)]
                {
                    self.committed_rows[row] = true;
                }
                let start = row * self.width + rect.x;
                self.front[start..start + rect.width]
                    .copy_from_slice(&self.back[start..start + rect.width]);
            }
        }
        self.dirty.clear();
        self.dirty_rows.fill(0);
    }
}

pub struct DiffRuns<'a> {
    frame: &'a FrameComposer,
    baseline: Option<&'a dyn Fn(usize) -> Option<usize>>,
    rect: usize,
    y: usize,
    x: usize,
}

impl<'a> Iterator for DiffRuns<'a> {
    type Item = DiffRun<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_trimmed(None)
    }
}

impl<'a> DiffRuns<'a> {
    fn next_trimmed(&mut self, trim: Option<&RowTrim<'_>>) -> Option<DiffRun<'a>> {
        if !self.frame.initialized || self.frame.force_full {
            if self.frame.width == 0 || self.y >= self.frame.height {
                return None;
            }
            let y = self.y;
            #[cfg(debug_assertions)]
            {
                self.frame.diff_rows.borrow_mut()[y] = true;
            }
            self.y += 1;
            let start = y * self.frame.width;
            return Some(DiffRun {
                x: 0,
                y,
                cells: &self.frame.back[start..start + self.frame.width],
            });
        }
        // Walk each row, visiting the rectangles that cover it left to right;
        // `dirty` is sorted by x and its rectangles never touch.
        let dirty = &self.frame.dirty;
        loop {
            if self.y >= self.frame.height {
                return None;
            }
            let Some(&rect) = dirty.get(self.rect) else {
                self.y = self
                    .frame
                    .next_dirty_row(self.y + 1)
                    .unwrap_or(self.frame.height);
                self.rect = 0;
                self.x = 0;
                continue;
            };
            if self.y < rect.y || self.y >= rect.bottom() {
                self.rect += 1;
                self.x = 0;
                continue;
            }
            if self.x < rect.x {
                self.x = rect.x;
            }
            if self.x >= rect.right() {
                self.rect += 1;
                self.x = 0;
                continue;
            }
            #[cfg(debug_assertions)]
            {
                self.frame.diff_rows.borrow_mut()[self.y] = true;
            }
            let row_start = self.y * self.frame.width;
            let right = rect.right();
            let back = &self.frame.back[row_start..row_start + self.frame.width];
            let baseline_row = self.baseline.map_or(Some(self.y), |map| map(self.y));
            let Some(baseline_row) = baseline_row else {
                self.rect += 1;
                self.x = 0;
                return Some(DiffRun {
                    x: rect.x,
                    y: self.y,
                    cells: &back[rect.x..right],
                });
            };
            let baseline_start = baseline_row * self.frame.width;
            let front = &self.frame.front[baseline_start..baseline_start + self.frame.width];
            if let Some(trim) = trim {
                self.rect += 1;
                self.x = 0;
                let Some(range) = trim(&front[rect.x..right], &back[rect.x..right]) else {
                    continue;
                };
                assert!(range.start < range.end && range.end <= rect.width);
                let mut start = rect.x + range.start;
                let mut end = rect.x + range.end;
                // Either image can require the adjacent half, including an old
                // wide glyph replaced by narrow cells. Staging owns this halo.
                if start > 0
                    && (front[start].is_wide_continuation() || back[start].is_wide_continuation())
                {
                    start -= 1;
                }
                if end < right
                    && (front[end].is_wide_continuation() || back[end].is_wide_continuation())
                {
                    end += 1;
                }
                return Some(DiffRun {
                    x: start,
                    y: self.y,
                    cells: &back[start..end],
                });
            }
            match front[self.x..]
                .iter()
                .zip(&back[self.x..right])
                .position(|(front, back)| front != back)
            {
                Some(offset) => self.x += offset,
                None => {
                    self.x = right;
                    continue;
                }
            }
            let mut start = self.x;
            // The staged image keeps wide glyphs whole, so a continuation
            // always follows its lead in the same row.
            if back[start].is_wide_continuation() && start > 0 {
                start -= 1;
            }
            self.x += front[self.x..]
                .iter()
                .zip(&back[self.x..right])
                .position(|(front, back)| front == back)
                .unwrap_or(right - self.x);
            if self.x < self.frame.width && back[self.x].is_wide_continuation() {
                self.x += 1;
            }
            return Some(DiffRun {
                x: start,
                y: self.y,
                cells: &self.frame.back[row_start + start..row_start + self.x],
            });
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod full_repaint_repro;
#[cfg(test)]
mod fuzz;
