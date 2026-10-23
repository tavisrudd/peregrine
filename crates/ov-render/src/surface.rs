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
        for word in first..=last {
            let base = word * 64;
            let from = rect.y.saturating_sub(base);
            let to = (rect.bottom() - base).min(64);
            self.dirty_rows[word] |= (u64::MAX << from) & (u64::MAX >> (64 - to));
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
        let mut runs = self.diff();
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
            let front = &self.frame.front[row_start..row_start + self.frame.width];
            let back = &self.frame.back[row_start..row_start + self.frame.width];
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
mod tests {
    use super::*;

    fn cell(glyph: u32) -> StyledCell {
        StyledCell {
            glyph,
            ..StyledCell::default()
        }
    }

    #[test]
    fn staged_damage_reports_forced_image_and_unchanged_staging() {
        let mut composer = FrameComposer::new(4, 2, 4).unwrap();
        let window = WindowSurface::new(4, 2).unwrap();
        composer.stage_spans(&window, &[]).unwrap();
        assert!(composer.requires_full_output());
        assert_eq!(composer.staged_damage(), &[Rect::new(0, 0, 4, 2)]);
        composer.commit();
        let span = Rect::new(1, 1, 2, 1);
        composer.stage_spans(&window, &[span]).unwrap();
        assert_eq!(composer.staged_damage(), &[span]);
        assert!(!composer.requires_full_output());
        assert_eq!(
            composer.diff().count(),
            0,
            "staging is distinct from change"
        );
    }

    #[test]
    fn bulk_spans_skip_kept_cells_across_bitset_words_and_reset_on_accept_or_discard() {
        let mut window = WindowSurface::new(12, 130).unwrap();
        window.cells_mut().fill(cell(1));
        let mut frame = FrameComposer::new(12, 130, 16).unwrap();
        frame.stage_rows(&window, &[true; 130]).unwrap();
        frame.commit();
        window.cells_mut().fill(cell(9));
        let rows = [0, 63, 64, 65, 127, 128, 129];
        let mut spans = Vec::new();
        for y in rows {
            for x in [2, 8] {
                window.cells_mut()[y * 12 + x..y * 12 + x + 2].fill(cell(2));
                spans.push(Rect::new(x, y, 2, 1));
            }
        }
        frame.stage_spans(&window, &spans).unwrap();
        let calls = std::cell::Cell::new(0);
        let trim = |front: &[StyledCell], back: &[StyledCell]| {
            // Poisoned kept columns and stale scratch gaps must never reach
            // the comparator, even between two spans on the same row.
            assert_eq!(front, &[cell(1); 2]);
            assert_eq!(back, &[cell(2); 2]);
            calls.set(calls.get() + 1);
            Some(0..2)
        };
        let runs: Vec<_> = frame
            .diff_with(&trim)
            .map(|r| (r.y, r.x, r.cells.len()))
            .collect();
        let expected: Vec<_> = rows
            .into_iter()
            .flat_map(|y| [(y, 2, 2), (y, 8, 2)])
            .collect();
        assert_eq!(runs, expected);
        assert_eq!(calls.get(), spans.len());
        frame.discard_pending();
        let never =
            |_: &[StyledCell], _: &[StyledCell]| panic!("clean or forced rows do not compare");
        assert_eq!(frame.diff_with(&never).count(), 0);
        frame.stage_spans(&window, &spans).unwrap();
        frame.commit();
        assert_eq!(frame.diff_with(&never).count(), 0);
        for y in rows {
            assert_eq!(frame.presented_row(y)[5], cell(1));
            assert_eq!(frame.presented_row(y)[2], cell(2));
        }
        frame.stage_spans(&window, &spans).unwrap();
        assert_eq!(frame.diff_with(&super::fuzz::reference_trim).count(), 0);
        frame.commit();
        assert_eq!(frame.diff_with(&never).count(), 0);
        frame.terminal_state_unknown();
        frame.stage_spans(&window, &[]).unwrap();
        assert_eq!(frame.diff_with(&never).count(), 130);
        frame.commit();
        frame.fill(Rect::new(3, 62, 2, 5), cell(7)).unwrap();
        assert_eq!(
            frame
                .diff_with(&super::fuzz::reference_trim)
                .map(|r| r.y)
                .collect::<Vec<_>>(),
            [62, 63, 64, 65, 66]
        );
    }

    #[test]
    fn bulk_span_right_halo_does_not_read_kept_scratch() {
        let mut window = WindowSurface::new(8, 1).unwrap();
        window.cells_mut().fill(cell(1));
        let mut frame = FrameComposer::new(8, 1, 2).unwrap();
        frame.stage_rows(&window, &[true]).unwrap();
        frame.commit();
        window.cells_mut()[2..4].fill(cell(2));
        frame
            .stage_spans(&window, &[Rect::new(2, 0, 2, 1)])
            .unwrap();
        // Kept scratch is not part of the staged span, even if it resembles
        // a continuation. Staging already supplied any required glyph halo.
        frame.back[4] = StyledCell {
            flags: StyledCell::WIDE_CONTINUATION,
            ..cell(0)
        };
        let runs: Vec<_> = frame
            .diff_with(&super::fuzz::reference_trim)
            .map(|run| (run.x, run.y, run.cells.len()))
            .collect();
        assert_eq!(runs, [(2, 0, 2)]);
    }

    #[test]
    fn producer_spans_leave_same_row_neighbours_untouched() {
        let mut window = WindowSurface::new(12, 3).unwrap();
        window.cells_mut().fill(cell(1));
        let mut frame = FrameComposer::new(12, 3, 6).unwrap();
        frame.stage_rows(&window, &[true; 3]).unwrap();
        frame.commit();
        // Deliberately poison every kept cell: staging must never read it.
        window.cells_mut().fill(cell(9));
        let spans = [
            Rect::new(1, 0, 2, 1),
            Rect::new(8, 0, 2, 1),
            Rect::new(4, 2, 1, 1),
        ];
        for span in spans {
            let start = span.y * 12 + span.x;
            window.cells_mut()[start..start + span.width].fill(cell(2));
        }
        frame.stage_spans(&window, &spans).unwrap();
        assert_eq!(
            frame
                .diff()
                .map(|run| (run.x, run.y, run.cells.len()))
                .collect::<Vec<_>>(),
            [(1, 0, 2), (8, 0, 2), (4, 2, 1)]
        );
        frame.commit();
        assert_eq!(frame.presented_row(0)[5], cell(1));
        assert_eq!(frame.presented_row(1), &[cell(1); 12]);
        frame.stage_spans(&window, &[]).unwrap();
        assert_eq!(frame.diff().count(), 0);
        frame.terminal_state_unknown();
        frame.stage_spans(&window, &[]).unwrap();
        assert_eq!(frame.diff().count(), 3);
    }

    #[test]
    fn producer_span_includes_both_halves_of_changed_wide_glyphs() {
        let mut window = WindowSurface::new(6, 1).unwrap();
        let mut frame = FrameComposer::new(6, 1, 2).unwrap();
        frame.stage_rows(&window, &[true]).unwrap();
        frame.commit();
        window.cells_mut()[2] = StyledCell {
            flags: StyledCell::WIDE_LEAD,
            ..cell(65)
        };
        window.cells_mut()[3] = StyledCell {
            flags: StyledCell::WIDE_CONTINUATION,
            ..cell(0)
        };
        frame
            .stage_spans(&window, &[Rect::new(3, 0, 1, 1)])
            .unwrap();
        let runs: Vec<_> = frame.diff().collect();
        assert_eq!((runs[0].x, runs[0].cells.len()), (2, 2));
        frame.commit();
        window.cells_mut()[2..4].fill(cell(66));
        frame
            .stage_spans(&window, &[Rect::new(2, 0, 1, 1)])
            .unwrap();
        let runs: Vec<_> = frame.diff().collect();
        assert_eq!((runs[0].x, runs[0].cells.len()), (2, 2));
    }

    #[test]
    #[cfg(debug_assertions)]
    fn persistent_rows_never_stage_compare_or_commit_unpainted_gaps() {
        let mut window = WindowSurface::new(170, 48).unwrap();
        window.cells_mut().fill(cell(1));
        let mut frame = FrameComposer::new(170, 48, 48).unwrap();
        frame.stage_rows(&window, &[true; 48]).unwrap();
        frame.diff().for_each(drop);
        frame.commit();
        for y in [3, 29] {
            window.cells_mut()[y * 170..(y + 1) * 170].fill(cell(2));
        }
        // A staged image must not read this unpainted row, even though it
        // deliberately disagrees with what was accepted.
        window.cells_mut()[17 * 170..18 * 170].fill(cell(9));
        let mut painted = [false; 48];
        painted[3] = true;
        painted[29] = true;
        frame.stage_rows(&window, &painted).unwrap();
        let rows: Vec<_> = frame.diff().map(|run| run.y).collect();
        assert_eq!(rows, [3, 29]);
        frame.commit();
        assert_eq!(frame.debug_row_work(), (2, 2, 2));
        assert!(frame
            .presented_row(17)
            .iter()
            .all(|value| *value == cell(1)));
        assert!(frame.presented_row(3).iter().all(|value| *value == cell(2)));
        frame.terminal_state_unknown();
        frame.stage_rows(&window, &painted).unwrap();
        frame.diff().for_each(drop);
        frame.commit();
        assert_eq!(frame.debug_row_work(), (48, 48, 48));
    }

    #[test]
    fn windows_compose_and_only_changed_runs_emit() {
        let mut left = WindowSurface::new(2, 2).unwrap();
        left.cells_mut()
            .copy_from_slice(&[cell(1), cell(2), cell(3), cell(4)]);
        let mut right = WindowSurface::new(2, 2).unwrap();
        right
            .cells_mut()
            .copy_from_slice(&[cell(5), cell(6), cell(7), cell(8)]);
        let mut frame = FrameComposer::new(4, 2, 4).unwrap();
        frame
            .blit_window(Rect::new(0, 0, 2, 2), &left, Rect::new(0, 0, 2, 2))
            .unwrap();
        frame
            .blit_window(Rect::new(2, 0, 2, 2), &right, Rect::new(0, 0, 2, 2))
            .unwrap();
        let first: Vec<_> = frame
            .diff()
            .map(|run| (run.x, run.y, run.cells.len()))
            .collect();
        assert_eq!(first, [(0, 0, 4), (0, 1, 4)]);
        frame.commit();
        assert_eq!(frame.diff().count(), 0);
        right.cells_mut()[2] = cell(9);
        frame
            .blit_window(Rect::new(2, 0, 2, 2), &right, Rect::new(0, 1, 2, 1))
            .unwrap();
        let change: Vec<_> = frame
            .diff()
            .map(|run| (run.x, run.y, run.cells.len()))
            .collect();
        assert_eq!(change, [(2, 1, 1)]);
    }

    #[test]
    fn failed_write_does_not_advance_completed_baseline() {
        let mut frame = FrameComposer::new(3, 1, 1).unwrap();
        frame.fill(Rect::new(1, 0, 1, 1), cell(8)).unwrap();
        assert_eq!(frame.diff().count(), 1);
        assert_eq!(frame.diff().count(), 1); // writer failed: no commit
        frame.commit();
        assert_eq!(frame.diff().count(), 0);
    }

    #[test]
    fn full_dirty_set_merges_instead_of_failing() {
        let mut frame = FrameComposer::new(7, 1, 1).unwrap();
        frame.commit();
        frame.fill(Rect::new(0, 0, 1, 1), cell(1)).unwrap();
        frame.fill(Rect::new(6, 0, 1, 1), cell(2)).unwrap();
        assert_eq!(frame.dirty_count(), 1);
        let runs: Vec<_> = frame
            .diff()
            .map(|run| (run.x, run.cells[0].glyph))
            .collect();
        assert_eq!(runs, [(0, 1), (6, 2)]);
        frame.commit();
        assert_eq!(frame.diff().count(), 0);
    }

    #[test]
    fn full_dirty_set_merges_the_closest_rectangles() {
        let mut frame = FrameComposer::new(20, 1, 2).unwrap();
        frame.commit();
        frame.fill(Rect::new(0, 0, 1, 1), cell(1)).unwrap();
        frame.fill(Rect::new(10, 0, 1, 1), cell(2)).unwrap();
        // Each fill also marks its neighbouring columns: 0..2, 9..12, 15..18.
        frame.fill(Rect::new(16, 0, 1, 1), cell(3)).unwrap();
        assert_eq!(frame.dirty_count(), 2);
        assert_eq!(frame.dirty, [Rect::new(0, 0, 2, 1), Rect::new(9, 0, 9, 1)]);
    }

    #[test]
    fn zero_dirty_capacity_is_an_error() {
        let mut frame = FrameComposer::new(2, 1, 0).unwrap();
        assert_eq!(
            frame.fill(Rect::new(0, 0, 1, 1), cell(1)),
            Err(SurfaceError::NeedDirtyCapacity)
        );
    }

    #[test]
    fn diff_runs_come_out_in_row_major_order() {
        let mut frame = FrameComposer::new(9, 3, 4).unwrap();
        frame.commit();
        frame.fill(Rect::new(6, 1, 2, 2), cell(9)).unwrap();
        frame.fill(Rect::new(0, 0, 2, 3), cell(7)).unwrap();
        let positions: Vec<_> = frame.diff().map(|run| (run.x, run.y)).collect();
        assert_eq!(positions, [(0, 0), (0, 1), (6, 1), (0, 2), (6, 2)]);
    }

    #[test]
    fn blit_and_fill_clip_to_the_frame() {
        let mut frame = FrameComposer::new(3, 2, 2).unwrap();
        frame.commit();
        let mut window = WindowSurface::new(3, 2).unwrap();
        window
            .cells_mut()
            .copy_from_slice(&[cell(1), cell(2), cell(3), cell(4), cell(5), cell(6)]);
        // The window starts at column 1, row 1 and hangs off both edges.
        frame
            .blit_window(Rect::new(1, 1, 3, 2), &window, Rect::new(0, 0, 3, 2))
            .unwrap();
        let runs: Vec<_> = frame
            .diff()
            .map(|run| {
                (
                    run.x,
                    run.y,
                    run.cells.iter().map(|c| c.glyph).collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(runs, [(1, 1, vec![1, 2])]);
        frame.fill(Rect::new(2, 0, 10, 10), cell(8)).unwrap();
        frame
            .blit_window(Rect::new(5, 5, 3, 2), &window, Rect::new(0, 0, 3, 2))
            .unwrap();
        frame.commit();
        let glyphs: Vec<_> = frame.front.iter().map(|c| c.glyph).collect();
        assert_eq!(glyphs, [0, 0, 8, 0, 1, 8]);
    }

    #[test]
    fn superseded_frame_discards_unwritten_cells() {
        let mut frame = FrameComposer::new(2, 1, 2).unwrap();
        frame.commit();
        frame.fill(Rect::new(0, 0, 1, 1), cell(7)).unwrap();
        frame.discard_pending();
        frame.fill(Rect::new(1, 0, 1, 1), cell(8)).unwrap();
        let runs: Vec<_> = frame
            .diff()
            .map(|run| (run.x, run.cells[0].glyph))
            .collect();
        assert_eq!(runs, [(1, 8)]);
    }

    #[test]
    fn partial_terminal_write_forces_full_repaint() {
        let mut frame = FrameComposer::new(3, 1, 1).unwrap();
        frame.commit();
        frame.fill(Rect::new(1, 0, 1, 1), cell(7)).unwrap();
        frame.terminal_state_unknown();
        let runs: Vec<_> = frame.diff().map(|run| (run.x, run.cells.len())).collect();
        assert_eq!(runs, [(0, 3)]);
    }

    const CJK: u32 = '中' as u32;
    const CJK_OTHER: u32 = '文' as u32;
    const EMOJI: u32 = '🙂' as u32;

    /// The two cells of a double-width glyph.
    fn wide(glyph: u32) -> [StyledCell; 2] {
        [
            StyledCell {
                glyph,
                flags: StyledCell::WIDE_LEAD,
                ..StyledCell::default()
            },
            StyledCell {
                glyph,
                flags: StyledCell::WIDE_CONTINUATION,
                ..StyledCell::default()
            },
        ]
    }

    fn row(cells: &[StyledCell]) -> WindowSurface {
        let mut surface = WindowSurface::new(cells.len(), 1).unwrap();
        surface.cells_mut().copy_from_slice(cells);
        surface
    }

    /// A committed one-row frame holding `cells`.
    fn committed(cells: &[StyledCell]) -> FrameComposer {
        let mut frame = FrameComposer::new(cells.len(), 1, 4).unwrap();
        frame
            .blit_window(
                Rect::new(0, 0, cells.len(), 1),
                &row(cells),
                Rect::new(0, 0, cells.len(), 1),
            )
            .unwrap();
        frame.commit();
        frame
    }

    fn assert_glyphs_whole(frame: &FrameComposer) {
        for line in frame.back.chunks(frame.width) {
            for (x, cell) in line.iter().enumerate() {
                if cell.is_wide_lead() {
                    assert!(
                        line.get(x + 1)
                            .is_some_and(|next| next.is_wide_continuation()),
                        "lead at {x} without continuation"
                    );
                }
                if cell.is_wide_continuation() {
                    assert!(
                        x > 0 && line[x - 1].is_wide_lead(),
                        "continuation at {x} without lead"
                    );
                }
            }
        }
    }

    /// Runs as (x, glyph per cell, whether each cell is erased).
    fn runs(frame: &FrameComposer) -> Vec<(usize, Vec<(u32, bool)>)> {
        frame
            .diff()
            .map(|run| {
                let cells = run
                    .cells
                    .iter()
                    .map(|cell| (cell.glyph, cell.flags & StyledCell::ERASED != 0))
                    .collect();
                (run.x, cells)
            })
            .collect()
    }

    #[test]
    fn overwriting_right_half_of_cjk_erases_its_lead() {
        let [lead, cont] = wide(CJK);
        let mut frame = committed(&[lead, cont, cell(1)]);
        frame.fill(Rect::new(1, 0, 1, 1), cell(7)).unwrap();
        assert_glyphs_whole(&frame);
        assert_eq!(runs(&frame), [(0, vec![(CJK, true), (7, false)])]);
        frame.commit();
        assert_eq!(frame.diff().count(), 0);
    }

    #[test]
    fn overwriting_left_half_of_emoji_at_row_edge_erases_its_continuation() {
        let [lead, cont] = wide(EMOJI);
        let mut frame = committed(&[cell(1), cell(2), lead, cont]);
        frame.fill(Rect::new(2, 0, 1, 1), cell(7)).unwrap();
        assert_glyphs_whole(&frame);
        assert_eq!(runs(&frame), [(2, vec![(7, false), (EMOJI, true)])]);
    }

    #[test]
    fn continuation_only_change_at_row_edge_emits_whole_glyph() {
        let [lead, cont] = wide(EMOJI);
        let mut frame = committed(&[cell(1), cell(2), lead, cont]);
        let recoloured = StyledCell { bg: 5, ..cont };
        frame
            .blit_window(
                Rect::new(0, 0, 4, 1),
                &row(&[cell(1), cell(2), lead, recoloured]),
                Rect::new(0, 0, 4, 1),
            )
            .unwrap();
        assert_glyphs_whole(&frame);
        assert_eq!(runs(&frame), [(2, vec![(EMOJI, false), (EMOJI, false)])]);
    }

    #[test]
    fn lead_only_change_at_row_edge_emits_whole_glyph() {
        let [lead, cont] = wide(CJK);
        let mut frame = committed(&[cell(1), lead, cont]);
        let replaced = StyledCell {
            glyph: CJK_OTHER,
            ..lead
        };
        frame
            .blit_window(
                Rect::new(0, 0, 3, 1),
                &row(&[cell(1), replaced, cont]),
                Rect::new(0, 0, 3, 1),
            )
            .unwrap();
        assert_glyphs_whole(&frame);
        assert_eq!(runs(&frame), [(1, vec![(CJK_OTHER, false), (CJK, false)])]);
    }

    #[test]
    fn blit_cutting_wide_glyphs_at_both_edges_erases_the_cut_halves() {
        let [cjk_lead, cjk_cont] = wide(CJK);
        let [emoji_lead, emoji_cont] = wide(EMOJI);
        // The window row is `中 a b 🙂`; its middle three cells start on the
        // CJK continuation and end on the emoji lead.
        let window = row(&[cjk_lead, cjk_cont, cell(1), emoji_lead, emoji_cont]);
        let mut frame = committed(&[cell(9); 5]);
        frame
            .blit_window(Rect::new(0, 0, 5, 1), &window, Rect::new(1, 0, 3, 1))
            .unwrap();
        assert_glyphs_whole(&frame);
        assert_eq!(
            runs(&frame),
            [(1, vec![(CJK, true), (1, false), (EMOJI, true)])]
        );
    }

    #[test]
    fn blit_next_to_wide_glyphs_erases_orphaned_neighbours() {
        let [cjk_lead, cjk_cont] = wide(CJK);
        let [emoji_lead, emoji_cont] = wide(EMOJI);
        let mut frame = committed(&[cjk_lead, cjk_cont, emoji_lead, emoji_cont]);
        // A two-column window lands on the CJK continuation and emoji lead.
        let window = row(&[cell(3), cell(4)]);
        frame
            .blit_window(Rect::new(1, 0, 2, 1), &window, Rect::new(0, 0, 2, 1))
            .unwrap();
        assert_glyphs_whole(&frame);
        assert_eq!(
            runs(&frame),
            [(0, vec![(CJK, true), (3, false), (4, false), (EMOJI, true)])]
        );
    }

    #[test]
    fn wide_lead_in_last_frame_column_is_erased() {
        let [lead, _] = wide(CJK);
        let mut frame = committed(&[cell(1), cell(2)]);
        frame
            .blit_window(Rect::new(1, 0, 1, 1), &row(&[lead]), Rect::new(0, 0, 1, 1))
            .unwrap();
        assert_glyphs_whole(&frame);
        assert_eq!(runs(&frame), [(1, vec![(CJK, true)])]);
    }

    #[test]
    fn discarded_cut_restores_the_whole_glyph() {
        let [lead, cont] = wide(CJK);
        let mut frame = committed(&[lead, cont, cell(1)]);
        frame.fill(Rect::new(1, 0, 1, 1), cell(7)).unwrap();
        frame.discard_pending();
        assert_glyphs_whole(&frame);
        assert_eq!(frame.diff().count(), 0);
    }

    #[test]
    fn staged_frames_swap_buffers_and_partial_writes_see_the_last_image() {
        let mut window = WindowSurface::new(3, 1).unwrap();
        window
            .cells_mut()
            .copy_from_slice(&[cell(1), cell(2), cell(3)]);
        let mut frame = FrameComposer::new(3, 1, 1).unwrap();
        frame.stage_frame(&mut window).unwrap();
        assert_eq!(frame.diff().count(), 1);
        frame.commit();
        // Same content again: nothing to emit.
        window
            .cells_mut()
            .copy_from_slice(&[cell(1), cell(2), cell(3)]);
        frame.stage_frame(&mut window).unwrap();
        assert_eq!(frame.diff().count(), 0);
        frame.commit();
        // A partial fill after a swapped commit starts from the last image.
        frame.fill(Rect::new(1, 0, 1, 1), cell(9)).unwrap();
        let runs: Vec<_> = frame.diff().collect();
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].x, runs[0].cells), (1, &[cell(9)][..]));
        assert_eq!(frame.row(0), &[cell(1), cell(9), cell(3)]);
        assert_eq!(
            frame.stage_frame(&mut WindowSurface::new(2, 1).unwrap()),
            Err(SurfaceError::InvalidRect)
        );
    }
}

#[cfg(test)]
mod fuzz {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum T {
        N(u32, u16),
        L(u32, u16),
        C,
    }

    struct Rng(u64);
    impl Rng {
        fn n(&mut self, m: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % m.max(1)
        }
    }

    fn put_narrow(row: &mut [T], x: usize, t: T) {
        match row[x] {
            T::C if x > 0 => row[x - 1] = T::N(32, 0xEEEE),
            T::L(..) if x + 1 < row.len() => row[x + 1] = T::N(32, 0xEEEE),
            _ => {}
        }
        row[x] = t;
    }

    fn expected(c: StyledCell) -> T {
        if c.is_wide_continuation() {
            T::C
        } else if c.is_wide_lead() {
            T::L(c.glyph, c.bg)
        } else if c.flags & StyledCell::ERASED != 0 {
            T::N(32, c.bg)
        } else {
            T::N(c.glyph, c.bg)
        }
    }

    pub(super) fn reference_trim(
        front: &[StyledCell],
        back: &[StyledCell],
    ) -> Option<std::ops::Range<usize>> {
        let first = front.iter().zip(back).position(|(a, b)| a != b)?;
        let last = front.iter().zip(back).rposition(|(a, b)| a != b).unwrap();
        Some(first..last + 1)
    }

    fn write(frame: &FrameComposer, screen: &mut [Vec<T>]) {
        let mut bulk = screen.to_vec();
        apply_runs(frame.diff_with(&reference_trim), &mut bulk);
        apply_runs(frame.diff(), screen);
        assert_eq!(
            bulk, screen,
            "bulk and exact runs leave the same terminal image"
        );
    }

    fn apply_runs<'a>(runs: impl Iterator<Item = DiffRun<'a>>, screen: &mut [Vec<T>]) {
        for run in runs {
            assert!(
                !run.cells[0].is_wide_continuation(),
                "run starts on continuation {:?}",
                (run.x, run.y)
            );
            assert!(
                !run.cells.last().unwrap().is_wide_lead(),
                "run ends on lead {:?}",
                (run.x, run.y, run.cells.len())
            );
            let row = &mut screen[run.y];
            let mut x = run.x;
            let mut i = 0;
            while i < run.cells.len() {
                let c = run.cells[i];
                if c.is_wide_continuation() {
                    panic!("unexpected continuation at {x}");
                }
                if c.is_wide_lead() {
                    assert!(x + 1 < row.len(), "lead in last column");
                    put_narrow(row, x, T::N(0, 0));
                    put_narrow(row, x + 1, T::N(0, 0));
                    row[x] = T::L(c.glyph, c.bg);
                    row[x + 1] = T::C;
                    x += 2;
                    i += 2;
                } else {
                    put_narrow(row, x, expected(c));
                    x += 1;
                    i += 1;
                }
            }
        }
    }

    /// Replays random blits, fills, discards and commits through a model
    /// terminal. `OV_RENDER_FUZZ_SEEDS` raises the seed count (the review
    /// ran 300,000).
    #[test]
    fn random_ops_match_terminal_model() {
        let seeds = std::env::var("OV_RENDER_FUZZ_SEEDS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(2_000);
        for seed in 0..seeds {
            let mut r = Rng(seed);
            let w = 1 + r.n(9);
            let h = 1 + r.n(3);
            let cap = 1 + r.n(4);
            let mut frame = FrameComposer::new(w, h, cap).unwrap();
            let mut screen = vec![vec![T::N(0xFFFF, 0); w]; h];
            let mut g = 100u32;
            for _step in 0..12 {
                for _op in 0..1 + r.n(4) {
                    g += 1;
                    if r.n(2) == 0 {
                        let rect = Rect::new(r.n(w + 2), r.n(h + 1), r.n(w + 1), 1 + r.n(h));
                        let cell = StyledCell {
                            glyph: g,
                            bg: r.n(3) as u16,
                            flags: if r.n(4) == 0 {
                                StyledCell::WIDE_LEAD
                            } else {
                                0
                            },
                            ..StyledCell::default()
                        };
                        frame.fill(rect, cell).unwrap();
                    } else {
                        let ww = 1 + r.n(w + 2);
                        let wh = 1 + r.n(h);
                        let mut win = WindowSurface::new(ww, wh).unwrap();
                        for row in win.cells_mut().chunks_mut(ww) {
                            let mut x = 0;
                            while x < ww {
                                g += 1;
                                if x + 1 < ww && r.n(3) == 0 {
                                    let bg = r.n(3) as u16;
                                    row[x] = StyledCell {
                                        glyph: g,
                                        bg,
                                        flags: StyledCell::WIDE_LEAD,
                                        ..StyledCell::default()
                                    };
                                    row[x + 1] = StyledCell {
                                        glyph: g,
                                        bg: r.n(3) as u16,
                                        flags: StyledCell::WIDE_CONTINUATION,
                                        ..StyledCell::default()
                                    };
                                    x += 2;
                                } else {
                                    row[x] = StyledCell {
                                        glyph: g % 5,
                                        bg: r.n(3) as u16,
                                        ..StyledCell::default()
                                    };
                                    x += 1;
                                }
                            }
                        }
                        let lx = r.n(ww);
                        let ly = r.n(wh);
                        let local = Rect::new(lx, ly, 1 + r.n(ww - lx), 1 + r.n(wh - ly));
                        let wr = Rect::new(r.n(w + 1), r.n(h + 1), ww, wh);
                        if ww == w && wh == h && r.n(2) == 0 {
                            frame.stage_frame(&mut win).unwrap();
                        } else {
                            frame.blit_window(wr, &win, local).unwrap();
                        }
                    }
                }
                // invariant
                for line in frame.back.chunks(w) {
                    for (x, c) in line.iter().enumerate() {
                        if c.is_wide_lead() {
                            assert!(
                                x + 1 < w && line[x + 1].is_wide_continuation(),
                                "seed {seed} lead {x}"
                            );
                        }
                        if c.is_wide_continuation() {
                            assert!(x > 0 && line[x - 1].is_wide_lead(), "seed {seed} cont {x}");
                        }
                    }
                }
                match r.n(6) {
                    0 => {
                        frame.discard_pending();
                    }
                    1 => {
                        frame.terminal_state_unknown();
                        write(&frame, &mut screen);
                        frame.commit();
                    }
                    _ => {
                        write(&frame, &mut screen);
                        frame.commit();
                    }
                }
                if frame.initialized {
                    for (y, line) in frame.front.chunks(w).enumerate() {
                        let want: Vec<T> = line.iter().map(|c| expected(*c)).collect();
                        assert_eq!(screen[y], want, "seed {seed} row {y}");
                    }
                    // A whole-frame commit swaps the images; the staged one is
                    // then restored before the next partial write.
                    if !frame.back_stale {
                        assert_eq!(
                            frame.front, frame.back,
                            "seed {seed}: front/back diverge after commit"
                        );
                    }
                }
            }
        }
    }
}
#[cfg(test)]
mod full_repaint_repro {
    use super::*;
    #[test]
    fn full_repaint_after_unknown_state_covers_rows_above_first_dirty_rect() {
        let mut frame = FrameComposer::new(3, 3, 4).unwrap();
        frame.commit();
        frame.terminal_state_unknown();
        frame
            .fill(
                Rect::new(0, 2, 1, 1),
                StyledCell {
                    glyph: 7,
                    ..StyledCell::default()
                },
            )
            .unwrap();
        let rows: Vec<_> = frame.diff().map(|run| run.y).collect();
        assert_eq!(rows, [0, 1, 2]);
    }
    #[test]
    fn first_frame_covers_all_rows() {
        let mut frame = FrameComposer::new(3, 3, 4).unwrap();
        frame
            .fill(
                Rect::new(0, 1, 1, 1),
                StyledCell {
                    glyph: 7,
                    ..StyledCell::default()
                },
            )
            .unwrap();
        let rows: Vec<_> = frame.diff().map(|run| run.y).collect();
        assert_eq!(rows, [0, 1, 2]);
    }
}
