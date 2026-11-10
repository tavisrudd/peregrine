//! Scalar presentation decisions owned by the frame policy.
//! Callers measure text and retain formatting, caches and feature state.

use super::ResponsivePolicy;
use crate::key_column::{key_column_cells, KeyColumnFloor, KeyColumnRule};

/// [`ResponsivePolicy::key_name_columns`]: the key column's cells (zero
/// drops it with its separator) and whether the detail column shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) struct KeyNameColumns {
    pub key: usize,
    pub detail: bool,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct DisplayRequirement {
    pub minimum_frame_rows: usize,
    pub minimum_body_cells: usize,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct IconLabelRequest {
    pub allocated_columns: usize,
    pub glyph_cells: usize,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct LabelDecision {
    pub show_glyph: bool,
    pub label_cells: usize,
    pub usable_cells: usize,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct MarkContextRequest {
    pub allocated_columns: usize,
    pub location_cells: usize,
    pub line_cells: usize,
    pub context_cells: usize,
    pub has_context: bool,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct MarkLocationFitRequest {
    pub available_cells: usize,
    pub location_cells: usize,
    pub line_cells: usize,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct MarkLocationBudgetRequest {
    pub available_cells: usize,
    pub line_cells: usize,
    pub suffix_cells: usize,
}

#[derive(Clone, Copy)]
pub(in crate::tui) enum LocationScope {
    Basename,
    Compact { path_cells: usize },
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct RightNoticeRequest {
    pub allocated_columns: usize,
    pub left_cells: usize,
    pub right_cells: usize,
    pub has_right: bool,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct QueryPromptRequest {
    pub allocated_columns: usize,
    pub label_columns: usize,
}

#[derive(Clone, Copy)]
pub(in crate::tui) struct QueryPromptAllocation {
    pub label_columns: usize,
    pub query_columns: usize,
}

#[derive(Clone, Copy)]
pub(in crate::tui) enum RightNoticeDecision {
    LeftOnly { usable_cells: usize },
    Paired { gap_cells: usize },
}

impl ResponsivePolicy {
    /// Query and cursor consume their full width before echo receives space.
    pub(in crate::tui) fn minibuffer_echo(
        allocated_columns: usize,
        occupied_columns: usize,
        query_gap: usize,
    ) -> std::ops::Range<usize> {
        occupied_columns
            .saturating_add(query_gap)
            .min(allocated_columns)..allocated_columns
    }

    pub(in crate::tui) fn query_prompt(request: QueryPromptRequest) -> QueryPromptAllocation {
        let label_columns = request
            .label_columns
            .min(request.allocated_columns.saturating_sub(1));
        QueryPromptAllocation {
            label_columns,
            query_columns: request.allocated_columns - label_columns,
        }
    }

    pub(in crate::tui) fn allows_display(
        requirement: DisplayRequirement,
        frame_rows: usize,
        allocated_body_cells: usize,
    ) -> bool {
        frame_rows >= requirement.minimum_frame_rows
            && allocated_body_cells >= requirement.minimum_body_cells
    }

    /// Columns of a `key  name  detail` completion row `row_cells` wide in a
    /// frame `frame_columns` wide, given the widest key and name. The name
    /// keeps priority: the detail shows only on frames at least 56 columns
    /// wide and keeps a minimum of its own there, the key column shrinks to
    /// the space left (its long keys then elide), and it disappears when
    /// even a short key no longer fits beside the widest name
    /// ([`crate::key_column::key_column_cells`] with
    /// [`KeyColumnFloor::Drop`]).
    pub(in crate::tui) fn key_name_columns(
        frame_columns: usize,
        row_cells: usize,
        key_cells: usize,
        name_cells: usize,
    ) -> KeyNameColumns {
        /// Cells a detail keeps beside the names before the key column shrinks.
        const DETAIL_CELLS: usize = 16;
        /// The narrowest key column worth showing: `x b`, `M-r`.
        const KEY_CELLS: usize = 3;
        let detail = frame_columns >= 56;
        let rule = KeyColumnRule {
            reserved: name_cells + 2 + if detail { 2 + DETAIL_CELLS } else { 0 },
            min_cells: KEY_CELLS,
            floor: KeyColumnFloor::Drop,
        };
        KeyNameColumns {
            key: key_column_cells(row_cells, key_cells, rule),
            detail,
        }
    }

    pub(in crate::tui) fn location_scope(frame_columns: usize) -> LocationScope {
        if frame_columns < 64 {
            LocationScope::Basename
        } else {
            LocationScope::Compact {
                path_cells: frame_columns / 3,
            }
        }
    }

    pub(in crate::tui) fn file_icon(request: IconLabelRequest) -> LabelDecision {
        let usable_cells = request.allocated_columns.saturating_sub(3);
        let cost = request.glyph_cells + 1;
        let show_glyph = usable_cells > cost;
        LabelDecision {
            show_glyph,
            label_cells: usable_cells.saturating_sub(if show_glyph { cost } else { 0 }),
            usable_cells,
        }
    }

    pub(in crate::tui) fn modeline_label(request: IconLabelRequest) -> LabelDecision {
        Self::modeline_status_label(request, 0)
    }

    pub(in crate::tui) fn modeline_status_cells(
        allocated_columns: usize,
        status_cells: usize,
    ) -> usize {
        status_cells.min(allocated_columns.saturating_sub(1))
    }

    pub(in crate::tui) fn modeline_status_label(
        request: IconLabelRequest,
        status_cells: usize,
    ) -> LabelDecision {
        let usable_cells = request.allocated_columns.saturating_sub(1);
        let filename_cells = usable_cells.saturating_sub(Self::modeline_status_cells(
            request.allocated_columns,
            status_cells,
        ));
        let cost = request.glyph_cells + 1;
        let show_glyph = filename_cells >= cost + 4;
        LabelDecision {
            show_glyph,
            label_cells: filename_cells.saturating_sub(if show_glyph { cost } else { 0 }),
            usable_cells,
        }
    }

    pub(in crate::tui) fn modeline_name(
        padding_cells: usize,
        mode_label_cells: usize,
    ) -> Option<usize> {
        let name_cells = mode_label_cells + 2;
        (padding_cells >= name_cells + 2).then(|| padding_cells - name_cells - 1)
    }

    pub(in crate::tui) fn mark_context(request: MarkContextRequest) -> bool {
        request.has_context
            && request.location_cells + 2 + request.line_cells + 3 + request.context_cells
                <= request.allocated_columns.saturating_sub(1)
    }

    pub(in crate::tui) fn mark_location_fits(request: MarkLocationFitRequest) -> bool {
        request.location_cells + 2 + request.line_cells <= request.available_cells
    }

    pub(in crate::tui) fn mark_path_cells(request: MarkLocationBudgetRequest) -> usize {
        let line_cells = request.line_cells.min(request.available_cells * 2 / 3);
        request
            .available_cells
            .saturating_sub(line_cells + 2 + request.suffix_cells)
    }

    pub(in crate::tui) fn right_notice(request: RightNoticeRequest) -> RightNoticeDecision {
        let usable_cells = request.allocated_columns.saturating_sub(1);
        let gap_cells = usable_cells.saturating_sub(request.left_cells + request.right_cells);
        if !request.has_right || gap_cells == 0 {
            RightNoticeDecision::LeftOnly { usable_cells }
        } else {
            RightNoticeDecision::Paired { gap_cells }
        }
    }
}
