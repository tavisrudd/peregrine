use crate::StyledCell;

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
    initialized: bool,
    force_full: bool,
}

impl FrameComposer {
    /// Allocation happens here, before painting. `dirty_capacity` is the
    /// maximum number of separated rectangles this frame can hold.
    pub fn new(width: usize, height: usize, dirty_capacity: usize) -> Result<Self, SurfaceError> {
        let len = width.checked_mul(height).ok_or(SurfaceError::InvalidSize)?;
        Ok(Self {
            width,
            height,
            front: vec![StyledCell::default(); len],
            back: vec![StyledCell::default(); len],
            dirty: Vec::with_capacity(dirty_capacity),
            initialized: false,
            force_full: true,
        })
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    pub fn dirty_count(&self) -> usize {
        self.dirty.len()
    }

    fn validate_frame_rect(&self, rect: Rect) -> Result<(), SurfaceError> {
        let right = rect
            .x
            .checked_add(rect.width)
            .ok_or(SurfaceError::InvalidRect)?;
        let bottom = rect
            .y
            .checked_add(rect.height)
            .ok_or(SurfaceError::InvalidRect)?;
        if right > self.width || bottom > self.height {
            return Err(SurfaceError::InvalidRect);
        }
        Ok(())
    }

    fn mark_dirty(&mut self, mut rect: Rect) -> Result<(), SurfaceError> {
        if rect.width == 0 || rect.height == 0 {
            return Ok(());
        }
        let mut index = 0;
        while index < self.dirty.len() {
            if rect.touches(self.dirty[index]) {
                rect = rect.union(self.dirty.swap_remove(index));
                index = 0;
            } else {
                index += 1;
            }
        }
        if self.dirty.len() == self.dirty.capacity() {
            return Err(SurfaceError::NeedDirtyCapacity);
        }
        self.dirty.push(rect);
        Ok(())
    }

    /// Copy a local window rectangle into its frame position. No allocation,
    /// parser access, or terminal output occurs here.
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
        let global = Rect::new(
            window_rect
                .x
                .checked_add(local.x)
                .ok_or(SurfaceError::InvalidRect)?,
            window_rect
                .y
                .checked_add(local.y)
                .ok_or(SurfaceError::InvalidRect)?,
            local.width,
            local.height,
        );
        self.validate_frame_rect(global)?;
        self.mark_dirty(global)?;
        for row in 0..local.height {
            let src = (local.y + row) * window.width + local.x;
            let dst = (global.y + row) * self.width + global.x;
            self.back[dst..dst + local.width]
                .copy_from_slice(&window.cells[src..src + local.width]);
        }
        Ok(())
    }

    /// Clear a frame region using a caller-chosen cell, such as when a
    /// window is closed or a split divider moves.
    pub fn fill(&mut self, rect: Rect, cell: StyledCell) -> Result<(), SurfaceError> {
        self.validate_frame_rect(rect)?;
        self.mark_dirty(rect)?;
        for row in rect.y..rect.bottom() {
            let start = row * self.width + rect.x;
            self.back[start..start + rect.width].fill(cell);
        }
        Ok(())
    }

    /// Iterate only changed runs inside dirty rectangles. No run vector is
    /// created. `front` is unchanged until `commit()`.
    pub fn diff(&self) -> DiffRuns<'_> {
        DiffRuns {
            frame: self,
            rect: 0,
            y: 0,
            x: 0,
        }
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
    }

    /// A short or failed terminal write makes its physical contents unknown.
    /// The next diff emits a full image, even if no logical cell changed.
    pub fn terminal_state_unknown(&mut self) {
        self.force_full = true;
    }

    /// Call only after a successful complete terminal write.
    pub fn commit(&mut self) {
        if !self.initialized || self.force_full {
            self.front.copy_from_slice(&self.back);
            self.initialized = true;
            self.force_full = false;
            self.dirty.clear();
            return;
        }
        for rect in &self.dirty {
            for row in rect.y..rect.bottom() {
                let start = row * self.width + rect.x;
                self.front[start..start + rect.width]
                    .copy_from_slice(&self.back[start..start + rect.width]);
            }
        }
        self.dirty.clear();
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
        if !self.frame.initialized || self.frame.force_full {
            if self.frame.width == 0 || self.y >= self.frame.height {
                return None;
            }
            let y = self.y;
            self.y += 1;
            let start = y * self.frame.width;
            return Some(DiffRun {
                x: 0,
                y,
                cells: &self.frame.back[start..start + self.frame.width],
            });
        }
        loop {
            let rect = *self.frame.dirty.get(self.rect)?;
            if self.y < rect.y {
                self.y = rect.y;
            }
            if self.x < rect.x {
                self.x = rect.x;
            }
            if self.y >= rect.bottom() {
                self.rect += 1;
                self.y = 0;
                self.x = 0;
                continue;
            }
            if self.x >= rect.right() {
                self.y += 1;
                self.x = rect.x;
                continue;
            }
            let row_start = self.y * self.frame.width;
            while self.x < rect.right()
                && self.frame.front[row_start + self.x] == self.frame.back[row_start + self.x]
            {
                self.x += 1;
            }
            if self.x >= rect.right() {
                continue;
            }
            let start = self.x;
            while self.x < rect.right()
                && self.frame.front[row_start + self.x] != self.frame.back[row_start + self.x]
            {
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
    fn dirty_capacity_miss_keeps_previous_surface() {
        let mut frame = FrameComposer::new(5, 1, 1).unwrap();
        frame.commit();
        frame.fill(Rect::new(0, 0, 1, 1), cell(1)).unwrap();
        assert_eq!(
            frame.fill(Rect::new(4, 0, 1, 1), cell(2)),
            Err(SurfaceError::NeedDirtyCapacity)
        );
        assert_eq!(frame.diff().count(), 1);
        frame.commit();
        assert_eq!(frame.diff().count(), 0);
    }

    #[test]
    fn separated_dirty_regions_are_found_in_either_order() {
        let mut frame = FrameComposer::new(5, 3, 2).unwrap();
        frame.commit();
        frame.fill(Rect::new(4, 2, 1, 1), cell(9)).unwrap();
        frame.fill(Rect::new(0, 0, 1, 1), cell(7)).unwrap();
        let positions: Vec<_> = frame.diff().map(|run| (run.x, run.y)).collect();
        assert_eq!(positions, [(4, 2), (0, 0)]);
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
}
