use super::*;

#[test]
fn clipping_preserves_content_origin_and_half_open_bounds() {
    let region = InputRegion::from_allocation(
        Rect {
            x: 8,
            y: 12,
            width: 10,
            height: 10,
        },
        Rect {
            x: 4,
            y: 8,
            width: 30,
            height: 30,
        },
        Rect {
            x: 11,
            y: 15,
            width: 4,
            height: 3,
        },
    )
    .unwrap();
    assert_eq!(region.origin, (4, 4));
    assert_eq!(region.content_offset(7, 7), Some((3, 3)));
    assert_eq!(region.content_offset(10, 9), Some((6, 5)));
    for (column, row) in [(6, 7), (7, 6), (11, 7), (7, 10)] {
        assert_eq!(region.content_offset(column, row), None);
    }
}

#[test]
fn empty_intersections_never_admit_input() {
    let window = Rect {
        x: 4,
        y: 8,
        width: 20,
        height: 20,
    };
    let allocation = Rect {
        x: 5,
        y: 9,
        width: 10,
        height: 10,
    };
    for surface in [
        Rect {
            x: 15,
            y: 9,
            width: 4,
            height: 10,
        },
        Rect {
            x: 5,
            y: 19,
            width: 10,
            height: 4,
        },
        Rect {
            x: 5,
            y: 9,
            width: 0,
            height: 10,
        },
    ] {
        let region = InputRegion::from_allocation(allocation, window, surface).unwrap();
        assert_eq!(
            region.content_offset(region.visible.x, region.visible.y),
            None
        );
    }
}
