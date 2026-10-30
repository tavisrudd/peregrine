use super::*;
use crate::GlyphArenaId;

fn cells(count: usize) -> Vec<BaseCell> {
    (0..count)
        .map(|i| BaseCell {
            glyph: i as u32,
            arena: GlyphArenaId::from_parts(1, 1),
            face: 0,
            flags: 0,
        })
        .collect()
}

#[test]
fn background_highlight_preserves_syntax_foreground() {
    let base = cells(6);
    let faces = [Face {
        fg: 11,
        bg: 1,
        attrs: 3,
    }];
    let search = [OverlaySpan {
        start: 1,
        end: 5,
        style: StylePatch::background(7),
    }];
    let pulse = [OverlaySpan {
        start: 3,
        end: 4,
        style: StylePatch::foreground(15),
    }];
    let layers = [
        OverlayLayer { spans: &search },
        OverlayLayer { spans: &pulse },
    ];
    let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
    let mut cursors = [0; 2];
    let mut output = [StyledCell::default(); 6];
    plan.paint(0..6, &mut cursors, &mut output).unwrap();
    assert_eq!(output[0].fg, 11);
    assert_eq!(output[0].bg, 1);
    assert_eq!(output[2].fg, 11);
    assert_eq!(output[2].bg, 7);
    assert_eq!(output[3].fg, 15);
    assert_eq!(output[3].bg, 7);
    assert_eq!(output[3].attrs, 3);
    assert_eq!(output[5].bg, 1);
}

#[test]
fn deep_range_seeks_past_offscreen_matches() {
    let base = cells(10_000);
    let faces = [Face {
        fg: 1,
        bg: 2,
        attrs: 0,
    }];
    let spans: Vec<_> = (0..5_000)
        .map(|i| OverlaySpan {
            start: (i * 2) as u32,
            end: (i * 2 + 1) as u32,
            style: StylePatch::background(9),
        })
        .collect();
    let layers = [OverlayLayer { spans: &spans }];
    let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
    let mut cursors = [0];
    let mut output = [StyledCell::default(); 2];
    plan.paint(9_998..10_000, &mut cursors, &mut output)
        .unwrap();
    assert_eq!(output[0].bg, 9);
    assert_eq!(output[1].bg, 2);
    assert_eq!(output[0].glyph, 9_998);
}

#[test]
fn priority_changes_only_named_attribute_bits() {
    let base = cells(1);
    let faces = [Face {
        fg: 3,
        bg: 4,
        attrs: 0b0010,
    }];
    let low = [OverlaySpan {
        start: 0,
        end: 1,
        style: StylePatch::attributes(0b0100, 0),
    }];
    let high = [OverlaySpan {
        start: 0,
        end: 1,
        style: StylePatch::attributes(0b1000, 0b0010),
    }];
    let layers = [OverlayLayer { spans: &low }, OverlayLayer { spans: &high }];
    let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
    let mut cursors = [0; 2];
    let mut output = [StyledCell::default()];
    plan.paint(0..1, &mut cursors, &mut output).unwrap();
    assert_eq!(output[0].attrs, 0b1100);
    assert_eq!(output[0].fg, 3);
    assert_eq!(output[0].bg, 4);
}

#[test]
fn capacity_error_keeps_caller_output_untouched() {
    let base = cells(3);
    let faces = [Face::default()];
    let layers = [OverlayLayer { spans: &[] }];
    let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
    let mut output = [StyledCell {
        glyph: 42,
        ..StyledCell::default()
    }];
    let mut cursors = [0];
    assert_eq!(
        plan.paint(0..3, &mut cursors, &mut output),
        Err(PaintError::NeedOutput {
            needed: 3,
            available: 1
        })
    );
    assert_eq!(output[0].glyph, 42);
}

#[test]
fn rejects_unsorted_overlapping_layer() {
    let base = cells(4);
    let faces = [Face::default()];
    let spans = [
        OverlaySpan {
            start: 0,
            end: 3,
            style: StylePatch::default(),
        },
        OverlaySpan {
            start: 2,
            end: 4,
            style: StylePatch::default(),
        },
    ];
    let layers = [OverlayLayer { spans: &spans }];
    assert!(matches!(
        PaintPlan::new(&base, &faces, &layers),
        Err(PlanError::OverlappingSpans { .. })
    ));
}

#[test]
fn missing_face_is_rejected_before_any_output_is_written() {
    let mut base = cells(3);
    base[2].face = 1;
    assert_eq!(
        PaintPlan::new(&base, &[Face::default()], &[]).err(),
        Some(PlanError::MissingFace { cell: 2, face: 1 })
    );
}
