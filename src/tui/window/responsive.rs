//! The frame's responsive decisions, resolved to its existing immutable layout.
//! Features supply space intent; formatting and state ownership remain local.

mod fitting;
pub(in crate::tui) use fitting::{MeasuredItems, ModalLayout, ModalRequest, PrefixMenuFit};

mod presentation;
pub(in crate::tui) use presentation::{
    DisplayRequirement, IconLabelRequest, LocationScope, MarkContextRequest,
    MarkLocationBudgetRequest, MarkLocationFitRequest, QueryPromptRequest, RightNoticeDecision,
    RightNoticeRequest,
};

use super::{
    CompanionLayout, FrameId, FrameLayout, HEADER_ROWS, PanelRects, PanelRequest, Rect, ScreenSize,
    WindowId, WindowRects,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum CandidateCapacity {
    LineMatches,
    HalfFrame,
    Maximum(usize),
    NativeOutline,
    Exact(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) struct PanelSpace {
    pub active: bool,
    pub capacity: CandidateCapacity,
}

impl PanelSpace {
    fn exact_for_layout(active: bool, rows: usize) -> Self {
        Self {
            active,
            capacity: CandidateCapacity::Exact(rows),
        }
    }

    #[cfg(test)]
    pub(in crate::tui) fn exact(active: bool, rows: usize) -> Self {
        Self {
            active,
            capacity: CandidateCapacity::Exact(rows),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::tui) struct BodyMinimum(pub usize);

/// Whether the origin window requests a passive link-preview allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::tui) enum LinkPreviewSpace {
    #[default]
    Disabled,
    // Policy regressions isolate right placement from top fallback.
    #[cfg(test)]
    RightOnly,
    RightOrAbove,
    Below,
}

/// Geometry for the existing contents/outline pair, not an arbitrary window tree.
/// The outline companion is addressed as a pane of its owning window.
#[derive(Clone, Copy, Debug)]
pub(in crate::tui) struct LayoutRequest {
    pub frame: FrameId,
    pub window: WindowId,
    pub surface: Rect,
    pub panel: PanelSpace,
    pub minimum_body: BodyMinimum,
    pub companion: bool,
    pub link_preview: LinkPreviewSpace,
    /// Contents columns needed to retain the selected visual-row link.
    pub link_preview_min_columns: usize,
    pub(super) focus_tree: Option<bool>,
    /// The companion's width as its window's divider drag left it.
    pub tree_share: Option<super::TreeShare>,
}

impl LayoutRequest {
    pub(in crate::tui) fn for_screen(
        size: ScreenSize,
        panel: PanelSpace,
        minimum_body: BodyMinimum,
        companion: bool,
    ) -> Self {
        Self {
            frame: FrameId(0),
            window: WindowId::FIRST,
            surface: Rect {
                x: 0,
                y: 0,
                width: size.width,
                height: size.height,
            },
            panel,
            minimum_body,
            companion,
            link_preview: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            focus_tree: None,
            tree_share: None,
        }
    }

    pub(in crate::tui) fn focused(mut self, tree: bool) -> Self {
        self.focus_tree = Some(tree);
        self
    }
}

pub(in crate::tui) struct ResponsivePolicy;

/// A tree companion beside its contents is at least this wide.
const MIN_TREE_COLUMNS: usize = 28;
/// The contents a summoned tree leaves beside it. The tree's own rule: the
/// window minimum setting does not change it.
const MIN_CONTENTS_COLUMNS: usize = 40;

impl ResponsivePolicy {
    /// Shared terminal-width heuristic until device detection is available.
    pub(in crate::tui) fn phone_width(columns: usize) -> bool {
        columns <= 60
    }

    /// The most rows the frame's minibuffer grows to while its input wraps:
    /// a quarter of the frame, at least one, as Emacs's default
    /// `max-mini-window-height` of 0.25 (C1149).
    pub(in crate::tui) fn max_minibuffer_rows(frame_rows: usize) -> usize {
        (frame_rows / 4).max(1)
    }

    /// The extra minibuffer rows a frame `frame_rows` tall can give while its
    /// windows keep `panel_rows` prompt and candidate rows, the echo row and
    /// a three-row leaf.
    pub(in crate::tui) fn minibuffer_extra_fit(
        frame_rows: usize,
        panel_rows: usize,
        extra: usize,
    ) -> usize {
        extra.min(frame_rows.saturating_sub(1 + panel_rows + 3))
    }

    pub(in crate::tui) fn candidate_rows(height: usize, capacity: CandidateCapacity) -> usize {
        match capacity {
            CandidateCapacity::LineMatches => height.saturating_sub(8).min(8),
            CandidateCapacity::HalfFrame => (height / 2).min(height.saturating_sub(5)),
            CandidateCapacity::Maximum(maximum) => {
                maximum.min(height / 2).min(height.saturating_sub(5))
            }
            CandidateCapacity::NativeOutline => height.saturating_sub(3) / 2,
            CandidateCapacity::Exact(rows) => rows,
        }
    }

    pub(in crate::tui) fn resolve(request: LayoutRequest) -> FrameLayout {
        let panel = PanelRequest {
            active: request.panel.active,
            rows: Self::candidate_rows(request.surface.height, request.panel.capacity),
        };
        let mut layout = Self::resolve_rect(
            request.frame,
            request.window,
            request.surface,
            panel,
            request.minimum_body.0,
        );
        match Self::companion_layout(
            request.surface.width,
            layout.rects.body.height,
            request.companion,
            request.tree_share,
        ) {
            CompanionLayout::Hidden => {}
            CompanionLayout::Whole => {
                layout.tree = true;
            }
            CompanionLayout::Beside { tree_width } => {
                let tree = Rect {
                    width: tree_width,
                    height: layout.rects.modeline.y.saturating_sub(request.surface.y),
                    ..layout.rects.total
                };
                layout.companion = Some(WindowRects {
                    total: tree,
                    header: Rect {
                        height: HEADER_ROWS,
                        ..tree
                    },
                    body: Rect {
                        y: tree.y + HEADER_ROWS,
                        height: tree.height.saturating_sub(HEADER_ROWS),
                        ..tree
                    },
                    modeline: Rect {
                        height: 0,
                        ..layout.rects.modeline
                    },
                });
                layout.divider = Some(Rect {
                    x: request.surface.x + tree_width,
                    width: 1,
                    ..tree
                });
                let contents_extent = tree_width + 1;
                let contents_x = request.surface.x + contents_extent;
                for rect in [
                    &mut layout.rects.total,
                    &mut layout.rects.header,
                    &mut layout.rects.body,
                ] {
                    rect.x = contents_x;
                    rect.width = request.surface.width.saturating_sub(contents_extent);
                }
            }
        }
        layout.panel_space = request.panel;
        layout.link_preview_space = request.link_preview;
        layout.link_preview_min_columns = request.link_preview_min_columns;
        layout = layout.focused(request.focus_tree.unwrap_or(layout.tree));
        Self::allocate_link_preview(&mut layout, panel.active);
        layout
    }

    /// Allocate only the contents body after the outline and frame chrome.
    /// The passive pane has no focus or mouse target of its own.
    pub(super) fn allocate_link_preview(layout: &mut FrameLayout, panel_active: bool) {
        layout.link_preview = None;
        if layout.link_preview_space == LinkPreviewSpace::Disabled
            || (layout.tree && layout.companion.is_none())
        {
            return;
        }
        let body = layout.rects.body;
        if layout.link_preview_space == LinkPreviewSpace::Below {
            if !panel_active && body.width >= 20 && body.height >= 8 {
                // Keep a usable box on short terminals; larger inspections
                // give four rows back to the host compared with half-height.
                let height = (body.height / 2).saturating_sub(4).max(4);
                layout.rects.body.height = body.height - height;
                layout.link_preview = Some(Rect {
                    y: body.y + body.height - height,
                    height,
                    ..body
                });
            }
            return;
        }
        // Reserve an ordinary preview header/modeline and usable source rows.
        const MIN_PREVIEW_COLUMNS: usize = 28;
        let right_minimum = layout
            .link_preview_min_columns
            .checked_add(1 + MIN_PREVIEW_COLUMNS);
        if body.width >= 80
            && body.height >= 6
            && right_minimum.is_some_and(|minimum| body.width >= minimum)
        {
            let contents_width = ((body.width - 1) / 2).max(layout.link_preview_min_columns);
            layout.rects.body.width = contents_width;
            layout.link_preview = Some(Rect {
                x: body.x.saturating_add(contents_width).saturating_add(1),
                width: body.width.saturating_sub(contents_width + 1),
                ..body
            });
        } else if layout.link_preview_space == LinkPreviewSpace::RightOrAbove
            && !panel_active
            && body.width >= 20
            && body.height >= 12
        {
            let preview_height = body.height.div_ceil(2);
            layout.link_preview = Some(Rect {
                y: layout.rects.header.y,
                height: preview_height,
                ..body
            });
            layout.rects.header.y = layout.rects.header.y.saturating_add(preview_height);
            layout.rects.body.y = body.y.saturating_add(preview_height);
            layout.rects.body.height = body.height.saturating_sub(preview_height);
        }
    }

    /// Beside its contents the summoned tree takes 30 percent of the window,
    /// 28 to 48 columns, or the width a divider drag chose (`share`), kept
    /// between the tree's 28 columns and a contents of at least
    /// [`MIN_CONTENTS_COLUMNS`] (window plan, decision-tree-border-drag).
    pub(in crate::tui) fn companion_layout(
        width: usize,
        body_rows: usize,
        summoned: bool,
        share: Option<super::TreeShare>,
    ) -> CompanionLayout {
        const MIN_COLUMNS: usize = 100;
        const MIN_BODY_ROWS: usize = 8;
        const MAX_TREE_COLUMNS: usize = 48;
        if !summoned {
            CompanionLayout::Hidden
        } else if width >= MIN_COLUMNS && body_rows >= MIN_BODY_ROWS {
            CompanionLayout::Beside {
                tree_width: match share {
                    None => (width / 10 * 3 + width % 10 * 3 / 10)
                        .clamp(MIN_TREE_COLUMNS, MAX_TREE_COLUMNS),
                    Some(share) => Self::tree_columns(width, share.columns_in(width)),
                },
            }
        } else {
            CompanionLayout::Whole
        }
    }

    /// `columns` kept within the widths a tree beside contents can take in
    /// a window `width` columns wide.
    pub(in crate::tui) fn tree_columns(width: usize, columns: usize) -> usize {
        let widest = width
            .saturating_sub(1 + MIN_CONTENTS_COLUMNS)
            .max(MIN_TREE_COLUMNS);
        columns.clamp(MIN_TREE_COLUMNS, widest)
    }

    fn resolve_rect(
        frame: FrameId,
        window: WindowId,
        rect: Rect,
        panel: PanelRequest,
        minimum_body: usize,
    ) -> FrameLayout {
        let body_height = rect
            .height
            .saturating_sub(HEADER_ROWS + 2 + panel.rows + usize::from(panel.active))
            .max(minimum_body);
        let header = Rect {
            height: HEADER_ROWS,
            ..rect
        };
        let body = Rect {
            y: rect.y + HEADER_ROWS,
            height: body_height,
            ..rect
        };
        let modeline = Rect {
            y: body.y + body.height,
            height: 1,
            ..rect
        };
        FrameLayout {
            frame,
            window,
            active: true,
            input_active: true,
            selections: 0,
            companion: None,
            link_preview: None,
            link_preview_space: LinkPreviewSpace::Disabled,
            link_preview_min_columns: 40,
            divider: None,
            tree: false,
            preamble_end: None,
            boundary_header: 0,
            prefix_menu: None,
            surface: rect,
            rects: WindowRects {
                total: Rect {
                    height: HEADER_ROWS + body_height + 1,
                    ..rect
                },
                header,
                body,
                modeline,
            },
            panel_space: PanelSpace::exact_for_layout(panel.active, panel.rows),
            panel: PanelRects {
                modeline,
                prompt: Rect {
                    y: modeline.y + 1,
                    height: usize::from(panel.active),
                    ..rect
                },
                candidates: Rect {
                    y: modeline.y + 2,
                    height: panel.rows,
                    ..rect
                },
            },
            echo: Rect {
                y: rect.y + rect.height.saturating_sub(1),
                height: usize::from(rect.height > 0),
                ..rect
            },
        }
    }
}

#[cfg(test)]
mod tests;
