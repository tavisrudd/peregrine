use super::*;
use crate::tui::current_line::CurrentLineOptions;

#[test]
fn layout_transfer_reconstructs_independent_anchors_without_allocating() {
    let layout = Layout {
        point: 40usize,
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
            assert_eq!(mapped.rows(Some, 0), (41, 13));
            let missing = Layout {
                point: 20,
                viewport: Viewport::PointOffset(4),
                ..mapped
            };
            assert_eq!(missing.rows(Some, 9), (20, 16));
            let missing = Layout {
                viewport: Viewport::Source(12, 4),
                ..missing
            };
            assert_eq!(
                missing.rows(|point| (point == 20).then_some(20), 9),
                (20, 16)
            );
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn applicability_respects_geometry_and_companion_policy() {
    let saved = Layout {
        point: 40usize,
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
    let mut current = saved.clone();
    current.point = 41;
    current.viewport = Viewport::Source(13, 3);
    current.companion.selection = Some((4, 1));
    current.companion.accepting = true;
    let same_line = |left: &usize, right: &usize| left / 10 == right / 10;
    assert!(saved.still_current(&current, false, true, false, same_line));
    assert!(!saved.still_current(&current, false, true, true, same_line));
    current.point = 40;
    current.companion.selection = Some((4, 2));
    assert!(saved.still_current(&current, true, false, false, same_line));
    assert!(!saved.still_current(&current, true, true, false, same_line));
}
