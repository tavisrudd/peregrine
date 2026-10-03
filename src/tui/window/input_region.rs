//! Input coordinates and visible eligibility derived from one presented allocation.
use super::super::canvas::Rect;

#[derive(Clone, Copy, Debug)]
pub(in crate::tui) struct InputRegion {
    pub origin: (usize, usize),
    pub visible: Rect,
}

impl InputRegion {
    pub(in crate::tui) fn from_allocation(
        allocation: Rect,
        window: Rect,
        surface: Rect,
    ) -> Option<Self> {
        // Window-local coordinates cannot represent an allocation before its window.
        let origin = (
            allocation.x.checked_sub(window.x)?,
            allocation.y.checked_sub(window.y)?,
        );
        let left = allocation.x.max(surface.x);
        let top = allocation.y.max(surface.y);
        let right = allocation
            .x
            .saturating_add(allocation.width)
            .min(surface.x.saturating_add(surface.width));
        let bottom = allocation
            .y
            .saturating_add(allocation.height)
            .min(surface.y.saturating_add(surface.height));
        Some(Self {
            origin,
            visible: Rect {
                x: left.saturating_sub(window.x),
                y: top.saturating_sub(window.y),
                width: right.saturating_sub(left),
                height: bottom.saturating_sub(top),
            },
        })
    }

    pub(in crate::tui) fn contains(self, column: usize, row: usize) -> bool {
        column
            .checked_sub(self.visible.x)
            .is_some_and(|x| x < self.visible.width)
            && row
                .checked_sub(self.visible.y)
                .is_some_and(|y| y < self.visible.height)
    }

    /// Offset into the original allocated content, rather than the visible intersection.
    pub(in crate::tui) fn content_offset(
        self,
        column: usize,
        row: usize,
    ) -> Option<(usize, usize)> {
        if !self.contains(column, row) {
            return None;
        }
        Some((
            column.checked_sub(self.origin.0)?,
            row.checked_sub(self.origin.1)?,
        ))
    }
}

#[cfg(test)]
mod tests {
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
}
