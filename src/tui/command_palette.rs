//! Orderless command completion in the minibuffer panel.

use super::{
    canvas::Canvas,
    fixed_panel_rows, search_prompt,
    search_ui::{draw_prompt, draw_result},
    selection_counter, App, HeadingMatcher, PanelRows, ScreenSize, SourceView, ViewCommand,
    SEARCH_PROMPT_STYLE,
};
use super::{search_ui, source_view};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::io;

#[derive(Clone)]
struct Entry {
    name: &'static str,
    binding: &'static str,
    detail: &'static str,
    command: ViewCommand,
}

/// The fixed commands, before the major modes.
const COMMANDS: &[Entry] = &[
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
        name: "messages",
        binding: "g l",
        detail: "Show the *log*: file opens, messages, and errors",
        command: ViewCommand::ShowLog,
    },
    Entry {
        name: "previous-buffer",
        binding: "[",
        detail: "Step back through the buffers this window showed",
        command: ViewCommand::PreviousBuffer,
    },
    Entry {
        name: "next-buffer",
        binding: "]",
        detail: "Step forward through the buffers this window showed",
        command: ViewCommand::NextBuffer,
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

/// Every command `M-x` offers: the fixed ones, then each major mode that is
/// a command, which sets the buffer's mode.
fn entries() -> &'static [Entry] {
    static ENTRIES: std::sync::OnceLock<Vec<Entry>> = std::sync::OnceLock::new();
    ENTRIES.get_or_init(|| {
        let modes = crate::mode::commands().map(|mode| Entry {
            name: mode.name,
            binding: "",
            detail: mode.doc.unwrap_or_default(),
            command: ViewCommand::SetMajorMode(mode),
        });
        COMMANDS.iter().map(Entry::clone).chain(modes).collect()
    })
}

/// Each entry's key binding and command, so a test can check the palette
/// against the keymap.
#[cfg(test)]
pub(super) fn entry_bindings() -> impl Iterator<Item = (&'static str, ViewCommand)> {
    entries().iter().map(|entry| (entry.binding, entry.command))
}

/// What the event loop does after the palette handled an input.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// The palette stays open.
    Keep,
    /// The palette closed without a command.
    Cancel,
    /// The palette closed; run this command.
    Run(ViewCommand),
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
            matches: (0..entries().len()).collect(),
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
            .map(|index| entries()[*index].command)
    }

    pub(super) fn refresh(&mut self) {
        let matcher = HeadingMatcher::new(&self.query);
        self.matches = entries()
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

    /// Leave room below the window for the palette in a frame `height`
    /// rows tall.
    pub(super) fn adjust_viewport(
        &self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        height: usize,
    ) {
        let rows = self.rows(height);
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

    /// Handles one input while the palette is open. The palette edits its
    /// own query and selection and resizes the window under it; commands and
    /// every other effect are left to the caller, which applies the returned
    /// action.
    pub(super) fn handle(
        &mut self,
        input: Event,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        screen_height: usize,
    ) -> Action {
        let mut changed = false;
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc
                    || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g')
                {
                    Self::clear_viewport(app, source_view);
                    return Action::Cancel;
                }
                if key.code == KeyCode::Enter {
                    if let Some(command) = self.selected_command() {
                        Self::clear_viewport(app, source_view);
                        return Action::Run(command);
                    }
                }
                if let Some(direction) = search_ui::selection_key_direction(key) {
                    self.step(direction, search_ui::selection_key_wrap(key));
                    changed = true;
                } else if source_view::edit_query(&mut self.query, &mut self.input_cursor, key)
                    == source_view::QueryEdit::Changed
                {
                    self.refresh();
                    changed = true;
                }
            }
            Event::Mouse(mouse) => {
                let panel = PanelRows::for_frame(screen_height, self.rows(screen_height));
                if let Some(selected) = search_ui::mouse_selection(
                    mouse.kind,
                    mouse.row as usize,
                    panel.results,
                    self.rows(screen_height),
                    self.match_count(),
                    self.selected,
                ) {
                    self.selected = selected;
                    changed = true;
                }
            }
            Event::Resize(width, height) => {
                if let Some(view) = source_view {
                    view.resize(width as usize, height as usize);
                } else {
                    app.reflow(width as usize, height as usize);
                }
                changed = true;
            }
            _ => {}
        }
        if changed {
            self.adjust_viewport(app, source_view, screen_height);
        }
        Action::Keep
    }

    pub(super) fn draw(&self, canvas: &mut Canvas, screen: ScreenSize) -> io::Result<()> {
        let ScreenSize { width, height } = screen;
        let rows = self.rows(height);
        let panel = PanelRows::for_frame(height, rows);
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  M-x:\x1b[0m {}",
            selection_counter(self.selected, self.matches.len(), entries().len()),
            search_prompt(&self.query, self.query[..self.input_cursor].chars().count())
        );
        draw_prompt(canvas, panel.prompt, &prompt, width);
        let first = super::first_visible_match(self.matches.len(), self.selected, rows);
        let matcher = HeadingMatcher::new(&self.query);
        let keys = entries()
            .iter()
            .map(|entry| entry.binding.len())
            .max()
            .unwrap_or(0);
        for (display_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            let entry = &entries()[index];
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
            draw_result(
                canvas,
                panel.results + display_row,
                &label,
                width.saturating_sub(1),
                first + display_row == self.selected,
                &matcher.ranges(&plain).unwrap_or_default(),
            );
        }
        for row in self.matches.len().saturating_sub(first).min(rows)..rows {
            draw_result(
                canvas,
                panel.results + row,
                "",
                width.saturating_sub(1),
                false,
                &[],
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, CommandPalette, ViewCommand};
    use crate::tui::App;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::path::Path;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn handle_edits_the_query_and_returns_the_chosen_command() {
        let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
        let mut view = None;
        let mut palette = CommandPalette::new();
        palette.adjust_viewport(&mut app, &mut view, 24);
        for ch in "log".chars() {
            assert_eq!(
                palette.handle(key(KeyCode::Char(ch)), &mut app, &mut view, 24),
                Action::Keep
            );
        }
        assert_eq!(palette.query, "log");
        assert_eq!(
            palette.handle(key(KeyCode::Enter), &mut app, &mut view, 24),
            Action::Run(ViewCommand::ShowLog)
        );
        assert_eq!(app.picker_rows, None);
        let mut palette = CommandPalette::new();
        palette.adjust_viewport(&mut app, &mut view, 24);
        assert!(app.picker_rows.is_some());
        assert_eq!(
            palette.handle(key(KeyCode::Esc), &mut app, &mut view, 24),
            Action::Cancel
        );
        assert_eq!(app.picker_rows, None);
    }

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
