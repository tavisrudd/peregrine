//! Orderless command completion in the minibuffer panel.

use super::{
    clip_ansi, fixed_panel_rows, highlight_ranges, paint_search_prompt, paint_search_row,
    search_prompt, selection_counter, App, HeadingMatcher, PanelRows, SourceView, ViewCommand,
    SEARCH_PROMPT_STYLE,
};
use crossterm::{cursor::MoveTo, queue, style::Print};
use std::io::{self, Write};

struct Entry {
    name: &'static str,
    binding: &'static str,
    detail: &'static str,
    command: ViewCommand,
}

const ENTRIES: &[Entry] = &[
    Entry {
        name: "xref-find-definitions",
        binding: "M-.",
        detail: "Find a source definition with project search",
        command: ViewCommand::FindDefinition,
    },
    Entry {
        name: "find-project-file",
        binding: "x f",
        detail: "Find a file in this project",
        command: ViewCommand::OpenProjectFile,
    },
    Entry {
        name: "consult-buffers",
        binding: "x b",
        detail: "Switch among marked files",
        command: ViewCommand::OpenMarkedBuffer,
    },
    Entry {
        name: "log",
        // No key opens the log; only this palette entry does.
        binding: "",
        detail: "Show file opens, messages, and errors",
        command: ViewCommand::ShowLog,
    },
    Entry {
        name: "suspend-frame",
        binding: "C-z",
        detail: "Suspend to the shell; fg resumes",
        command: ViewCommand::Suspend,
    },
    Entry {
        name: "file-info",
        binding: "x i",
        detail: "File path, permissions, modified time, Org ID, and Git history",
        command: ViewCommand::FileInfo,
    },
    Entry {
        name: "consult-outline",
        binding: "M-t",
        detail: "Search headings or symbols",
        command: ViewCommand::SearchHeadings,
    },
    Entry {
        name: "isearch-forward",
        binding: "C-s",
        detail: "Search text in this buffer",
        command: ViewCommand::IsearchForward,
    },
    Entry {
        name: "toggle-tree",
        binding: "t",
        detail: "Show or hide the full outline",
        command: ViewCommand::ToggleTree,
    },
    Entry {
        name: "consult-mark-ring",
        binding: "r",
        detail: "Search saved locations",
        command: ViewCommand::ShowMarks,
    },
    Entry {
        name: "toggle-drawers",
        binding: "d",
        detail: "Show or hide Org drawers",
        command: ViewCommand::ToggleDrawers,
    },
    Entry {
        name: "fold-children",
        binding: "M-<right>",
        detail: "Collapse every heading under this one",
        command: ViewCommand::FoldChildren,
    },
    Entry {
        name: "unfold-children",
        binding: "M-<left>",
        detail: "Expand every heading under this one",
        command: ViewCommand::UnfoldChildren,
    },
    Entry {
        name: "recenter-top-bottom",
        binding: "C-l",
        detail: "Cycle the point through viewport positions",
        command: ViewCommand::Recenter,
    },
];

/// Each entry's key binding and command, so a test can check the palette
/// against the keymap.
#[cfg(test)]
pub(super) fn entry_bindings() -> impl Iterator<Item = (&'static str, ViewCommand)> {
    ENTRIES.iter().map(|entry| (entry.binding, entry.command))
}

pub(super) struct CommandPalette {
    pub(super) query: String,
    pub(super) input_cursor: usize,
    matches: Vec<usize>,
    pub(super) selected: usize,
}

impl CommandPalette {
    pub(super) fn new() -> Self {
        Self {
            query: String::new(),
            input_cursor: 0,
            matches: (0..ENTRIES.len()).collect(),
            selected: 0,
        }
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        fixed_panel_rows(height, 12)
    }

    pub(super) fn match_count(&self) -> usize {
        self.matches.len()
    }

    pub(super) fn selected_command(&self) -> Option<ViewCommand> {
        self.matches
            .get(self.selected)
            .map(|index| ENTRIES[*index].command)
    }

    pub(super) fn refresh(&mut self) {
        let matcher = HeadingMatcher::new(&self.query);
        self.matches = ENTRIES
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                matcher
                    .matches(&format!("{} {}", entry.name, entry.detail))
                    .then_some(index)
            })
            .collect();
        self.selected = 0;
    }

    pub(super) fn step(&mut self, direction: isize, wrap: bool) {
        if let Some(next) =
            super::search_ui::stepped_index(self.selected, self.matches.len(), direction, wrap)
        {
            self.selected = next;
        }
    }

    pub(super) fn adjust_viewport(&self, app: &mut App, source_view: &mut Option<SourceView>) {
        let rows = self.rows(app.height);
        if let Some(view) = source_view {
            view.set_external_picker_rows(Some(rows));
        } else {
            app.picker_rows = Some(rows);
        }
    }

    pub(super) fn clear_viewport(app: &mut App, source_view: &mut Option<SourceView>) {
        app.picker_rows = None;
        if let Some(view) = source_view {
            view.set_external_picker_rows(None);
        }
    }

    pub(super) fn draw(
        &self,
        output: &mut impl Write,
        app: &App,
        source_view: Option<&SourceView>,
    ) -> io::Result<()> {
        let (width, height, body_start, viewport) = source_view.map_or_else(
            || {
                (
                    app.width,
                    app.height,
                    app.header_rows(),
                    app.viewport_height(),
                )
            },
            SourceView::panel_geometry,
        );
        let rows = self.rows(height);
        let panel = PanelRows::after_viewport(body_start, viewport, height);
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  M-x:\x1b[0m {}",
            selection_counter(self.selected, self.matches.len(), ENTRIES.len()),
            search_prompt(&self.query, self.query[..self.input_cursor].chars().count())
        );
        queue!(
            output,
            MoveTo(0, panel.prompt as u16),
            Print(paint_search_prompt(&prompt, width))
        )?;
        let first = super::first_visible_match(self.matches.len(), self.selected, rows);
        let matcher = HeadingMatcher::new(&self.query);
        let keys = ENTRIES
            .iter()
            .map(|entry| entry.binding.len())
            .max()
            .unwrap_or(0);
        for (display_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            let entry = &ENTRIES[index];
            let (plain, label) = if width < 56 {
                (
                    format!("{:<keys$}  {}", entry.binding, entry.name),
                    format!(
                        "{SEARCH_PROMPT_STYLE}{:<keys$}\x1b[0m  {}",
                        entry.binding, entry.name
                    ),
                )
            } else {
                (
                    format!(
                        "{:<keys$}  {:<22}  {}",
                        entry.binding, entry.name, entry.detail
                    ),
                    format!(
                        "{SEARCH_PROMPT_STYLE}{:<keys$}\x1b[0m  {:<22}  \x1b[38;2;137;140;145m{}\x1b[0m",
                        entry.binding, entry.name, entry.detail
                    ),
                )
            };
            let highlighted = highlight_ranges(
                &label,
                matcher.ranges(&plain).unwrap_or_default(),
                first + display_row == self.selected,
            );
            let row = paint_search_row(
                &highlighted,
                width.saturating_sub(1),
                first + display_row == self.selected,
            );
            queue!(
                output,
                MoveTo(0, (panel.results + display_row) as u16),
                Print(clip_ansi(&row, width))
            )?;
        }
        for row in self.matches.len().saturating_sub(first).min(rows)..rows {
            queue!(
                output,
                MoveTo(0, (panel.results + row) as u16),
                Print(paint_search_row("", width.saturating_sub(1), false))
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandPalette, ViewCommand};

    #[test]
    fn orderless_command_completion() {
        let mut palette = CommandPalette::new();
        palette.query = "file project".to_owned();
        palette.refresh();
        assert_eq!(palette.match_count(), 1);
        assert_eq!(
            palette.selected_command(),
            Some(ViewCommand::OpenProjectFile)
        );
    }
}
