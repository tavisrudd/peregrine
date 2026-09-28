//! First migration seam for the current ANSI-row presenter.
//!
//! These pure decisions preserve the old presenter's fixed-row behavior while
//! the cell-based path is integrated a window at a time.

/// Whether the presenter needs to inspect this row on the current frame.
#[inline]
pub const fn inspect_row(full: bool, refresh_body: bool, fixed: bool) -> bool {
    full || refresh_body || fixed
}

/// Whether an inspected row must be emitted to the terminal.
/// Fixed rows are deliberately refreshed even when their bytes match.
#[inline]
pub const fn emit_row(full: bool, fixed: bool, changed: bool) -> bool {
    full || fixed || changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_rows_refresh_and_unchanged_body_does_not() {
        assert!(inspect_row(false, false, true));
        assert!(emit_row(false, true, false));
        assert!(!inspect_row(false, false, false));
        assert!(inspect_row(false, true, false));
        assert!(!emit_row(false, false, false));
        assert!(emit_row(false, false, true));
        assert!(emit_row(true, false, false));
    }
}
