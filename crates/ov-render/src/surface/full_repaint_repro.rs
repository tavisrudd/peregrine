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
