use std::ops::Range;

use crate::{PaintError, PaintPlan, StyledCell};

/// Reusable output and overlay cursors owned by one paint worker/window.
/// Capacity changes are explicit preparation work, never part of `paint`.
#[derive(Default)]
pub struct PaintScratch {
    cells: Vec<StyledCell>,
    cursors: Vec<usize>,
}

impl PaintScratch {
    pub fn with_capacity(cells: usize, layers: usize) -> Self {
        Self {
            cells: vec![StyledCell::default(); cells],
            cursors: vec![0; layers],
        }
    }

    /// Grow scratch outside the frame's hot paint path.
    pub fn prepare_capacity(&mut self, cells: usize, layers: usize) {
        if self.cells.len() < cells {
            self.cells.resize(cells, StyledCell::default());
        }
        if self.cursors.len() < layers {
            self.cursors.resize(layers, 0);
        }
    }

    /// Paint into preallocated storage and return only the requested cells.
    pub fn paint<'a>(
        &'a mut self,
        plan: &PaintPlan<'_>,
        range: Range<usize>,
    ) -> Result<&'a [StyledCell], PaintError> {
        let needed = range
            .end
            .checked_sub(range.start)
            .ok_or(PaintError::InvalidRange)?;
        plan.paint(range, &mut self.cursors, &mut self.cells)?;
        Ok(&self.cells[..needed])
    }

    pub fn cell_capacity(&self) -> usize {
        self.cells.len()
    }

    pub fn layer_capacity(&self) -> usize {
        self.cursors.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BaseCell, Face, OverlayLayer};

    #[test]
    fn warm_paint_reuses_preallocated_storage() {
        let base = [BaseCell {
            glyph: 3,
            ..BaseCell::default()
        }; 3];
        let faces = [Face::default()];
        let layers = [OverlayLayer {
            priority: 0,
            spans: &[],
        }];
        let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
        let mut scratch = PaintScratch::with_capacity(3, 1);
        let pointer = scratch.paint(&plan, 0..3).unwrap().as_ptr();
        assert_eq!(scratch.paint(&plan, 1..3).unwrap().as_ptr(), pointer);
        assert_eq!(scratch.cell_capacity(), 3);
        assert_eq!(scratch.layer_capacity(), 1);
    }
}
