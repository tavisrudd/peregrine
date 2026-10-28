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
mod tests;
