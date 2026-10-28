use super::*;
use crate::tui::current_line::CurrentLineOptions;

#[test]
fn layout_transfer_reconstructs_independent_anchors_without_allocating() {
    let layout = Layout {
        point: Point::Source(40usize),
        viewport: Viewport::Source(12, 3),
        scope: Some(3),
        companion: Companion {
            shown: true,
            focused: false,
            selection: Some((4, 2)),
            origin: Some(7),
            accepting: false,
            hide_after_accept: true,
        },
        highlight: CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT),
    };
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            let mapped = layout.mapped(|point| Ok(point + 1), Some, Some).unwrap();
            assert_eq!(mapped.rows(Some, 0, 0), (41, 13));
            let leading = Layout {
                point: Point::Leading(1),
                viewport: Viewport::Leading(0, 4),
                ..mapped
            };
            assert_eq!(leading.rows(Some, 2, 9), (1, 0));
            let missing = Layout {
                point: Point::Source(20),
                ..leading
            };
            assert_eq!(missing.rows(Some, 0, 9), (20, 16));
            let missing = Layout {
                viewport: Viewport::Source(12, 4),
                ..missing
            };
            assert_eq!(
                missing.rows(|point| (point == 20).then_some(20), 0, 9),
                (20, 16)
            );
        }
    });
    assert_eq!(allocations, 0);
}
