use super::*;
use crate::{BaseCell, Face, OverlayLayer};

#[test]
fn warm_paint_reuses_preallocated_storage() {
    let base = [BaseCell {
        glyph: 3,
        ..BaseCell::default()
    }; 3];
    let faces = [Face::default()];
    let layers = [OverlayLayer { spans: &[] }];
    let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
    let mut scratch = PaintScratch::with_capacity(3, 1);
    let pointer = scratch.paint(&plan, 0..3).unwrap().as_ptr();
    assert_eq!(scratch.paint(&plan, 1..3).unwrap().as_ptr(), pointer);
    assert_eq!(scratch.cell_capacity(), 3);
    assert_eq!(scratch.layer_capacity(), 1);
}
