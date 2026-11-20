//! Orderless command completion in the minibuffer panel.

use super::buffer::{PickerPanel, PickerRows};
use super::help::CommandBindings;
use super::keymap::{BindingInputs, CommandContext, CommandName, Keymap};
use super::orderless::{Candidate, QueryMatcher};
use super::search_ui;
use super::search_ui::SearchSelection;
use super::window::{FrameLayout, ResponsivePolicy};
use super::{
    App, SEARCH_PROMPT_STYLE, ScreenSize, SourceView, ViewCommand, canvas::Canvas,
    search_ui::draw_result,
};
use crate::command_name::NameDisplay;
use crossterm::event::{Event, KeyEventKind};
#[cfg(test)]
use pere_core::mode::MajorMode;
use std::io;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// One `M-x` line: everything is read from [`ViewCommand`], its name, its
/// doc and, from the keymap, the first key bound to it in the buffer `M-x`
/// was opened from (as `*help*` names keys).
struct Entry {
    /// The name as `M-x` shows it, without the `core/` prefix for now.
    name: String,
    /// The text the query matches as a name: the name as shown, a space and
    /// the fully qualified name, so typing `core/` finds the built-ins.
    /// Built once when `M-x` opens.
    search_text: String,
    binding: String,
    detail: &'static str,
    command: ViewCommand,
    /// Where the command is in the `M-x` history; `usize::MAX` when not.
    rank: usize,
}

/// Every command `M-x` offers: the ones the invoking window's registrars
/// own, then each major mode that is a command, which sets the buffer's
/// mode; each once, and only while it can run, as Emacs's
/// `read-extended-command-predicate` filters.
fn entries(keymap: &Keymap, context: &CommandContext, history: &[String]) -> Vec<Entry> {
    let bindings = CommandBindings::for_hosted(
        keymap,
        context.mode,
        context.hosted_mode(),
        BindingInputs::Keyboard,
    );
    let stack = super::keymap::registry::CommandStack::new(context, keymap.registry());
    let modes = keymap
        .registry()
        .modes
        .mode_commands()
        .map(ViewCommand::SetMajorMode);
    let mut entries: Vec<Entry> = Vec::new();
    for command in stack.commands().chain(modes) {
        if command.available(context)
            && !entries
                .iter()
                .any(|entry| entry.command.is_same_command(command))
        {
            entries.push(Entry::new(
                command,
                command.identity(),
                bindings.keys_of(command),
            ));
        }
    }
    sort_history_alpha(&mut entries, history);
    entries
}

/// The order of an empty query, as Vertico's `vertico-sort-history-alpha`:
/// the commands of the `M-x` history (qualified names, most recent first),
/// then the rest alphabetically by the name shown, never grouped by owner.
/// Typing then filters this order without changing it.
fn sort_history_alpha(entries: &mut [Entry], history: &[String]) {
    for entry in entries.iter_mut() {
        entry.rank = history
            .iter()
            .position(|name| name == entry.qualified())
            .unwrap_or(usize::MAX);
    }
    entries.sort_by(|left, right| {
        left.rank
            .cmp(&right.rank)
            .then_with(|| left.name.cmp(&right.name))
    });
}

impl Entry {
    /// The line for `command` under the name `identity`. The one place
    /// that chooses how `M-x` shows a name: without the `core/` prefix for
    /// now, and only that prefix.
    fn new(command: ViewCommand, identity: CommandName, binding: String) -> Self {
        Self::with_names(
            identity.render(NameDisplay::DropCore),
            identity.render(NameDisplay::Qualified),
            binding,
            command.doc(),
            command,
        )
    }

    /// The fully qualified name, from the match text.
    fn qualified(&self) -> &str {
        &self.search_text[self.name.len() + 1..]
    }

    fn with_names(
        name: String,
        qualified: String,
        binding: String,
        detail: &'static str,
        command: ViewCommand,
    ) -> Self {
        Self {
            search_text: format!("{name} {qualified}"),
            name,
            binding,
            detail,
            command,
            rank: usize::MAX,
        }
    }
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

struct PaletteState {
    query: QueryMatcher,
    prompt: String,
    ranges: Vec<(usize, usize)>,
}

pub(super) struct CommandPalette {
    entries: Vec<Entry>,
    /// The widest binding and name among `entries`, so the columns line up.
    key_width: usize,
    name_width: usize,
    /// Row text reused by every drawn candidate.
    label: String,
    state: Box<PaletteState>,
    owner: Option<super::keymap::CommandOwner>,
    pub(super) suspended_host: bool,
    pub(super) input_cursor: usize,
    matches: Vec<usize>,
    filter_history: super::entry_view::FilterHistory,
    /// Where in `matches` the filter put the entry that `refresh` moved to
    /// the front, so the next refresh restores the filter's order first.
    moved_to_front: Option<usize>,
    pub(super) selected: usize,
}

impl SearchSelection for CommandPalette {
    fn match_count(&self) -> usize {
        self.matches.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn select_index(&mut self, index: usize) {
        self.selected = index;
    }
}

impl CommandPalette {
    #[cfg(test)]
    pub(super) fn set_query(&mut self, query: &str) {
        self.state.query.set(query, Default::default());
    }

    #[cfg(test)]
    pub(super) fn query(&self) -> &str {
        self.state.query.query()
    }

    /// The palette for a buffer in `mode`, listing the keys `keymap` binds
    /// there.
    #[cfg(test)]
    pub(super) fn new(keymap: &Keymap, mode: &'static MajorMode) -> Self {
        Self::for_context(keymap, &CommandContext::for_mode(mode), &[])
    }

    /// The palette for the window `context` describes, ordered by
    /// `history`, the `M-x` history's qualified names, most recent first.
    pub(super) fn for_context(
        keymap: &Keymap,
        context: &CommandContext,
        history: &[String],
    ) -> Self {
        let mut palette = Self {
            matches: Vec::new(),
            filter_history: Default::default(),
            moved_to_front: None,
            entries: Vec::new(),
            key_width: 0,
            name_width: 0,
            label: String::new(),
            state: Box::new(PaletteState {
                query: QueryMatcher::new(String::new(), Default::default()),
                prompt: String::new(),
                ranges: Vec::new(),
            }),
            owner: context.owner,
            suspended_host: false,
            input_cursor: 0,
            selected: 0,
        };
        palette.set_entries(entries(keymap, context, history));
        palette
    }

    /// Offer `entries`, all matching, and measure their columns once.
    fn set_entries(&mut self, entries: Vec<Entry>) {
        self.filter_history.clear();
        self.key_width = entries
            .iter()
            .map(|entry| entry.binding.width())
            .max()
            .unwrap_or(0);
        self.name_width = entries
            .iter()
            .map(|entry| entry.name.width())
            .max()
            .unwrap_or(0);
        self.matches.clear();
        self.matches.extend(0..entries.len());
        self.moved_to_front = None;
        self.entries = entries;
    }

    /// Recheck against the selected owner after the palette releases its panel.
    pub(super) fn accepts(&self, command: ViewCommand, context: &CommandContext) -> bool {
        self.owner == context.owner && command.available(context)
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        super::window::ResponsivePolicy::candidate_rows(
            height,
            super::window::CandidateCapacity::Maximum(12),
        )
    }

    pub(super) fn selected_command(&self) -> Option<ViewCommand> {
        self.matches
            .get(self.selected)
            .map(|index| self.entries[*index].command)
    }

    pub(super) fn refresh(&mut self) {
        if let Some(position) = self.moved_to_front.take() {
            self.matches[..=position].rotate_left(1);
        }
        self.filter_history.filter_prepared(
            (self.state.query.query(), self.state.query.options()),
            false,
            &mut self.matches,
            0..self.entries.len(),
            self.state.query.matcher(),
            |index, matcher| {
                let entry = &self.entries[index];
                // The doc string matches only for `&` components.
                matcher.matches(Candidate {
                    text: &entry.search_text,
                    annotation: Some(entry.detail),
                })
            },
        );
        // A query that is a command's whole name selects that command, as
        // Vertico moves an exact match to the front.
        let query = self.state.query.query();
        let exact = self.matches.iter().position(|&index| {
            let entry = &self.entries[index];
            [entry.name.as_str(), entry.qualified()].contains(&query)
        });
        if let Some(position) = exact.filter(|&position| position > 0) {
            self.matches[..=position].rotate_right(1);
            self.moved_to_front = Some(position);
        }
        self.selected = 0;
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
            view.set_picker(Some(PickerRows {
                rows,
                contents_only: false,
                current_line: false,
            }));
        } else {
            app.set_picker(Some(PickerRows {
                rows,
                contents_only: false,
                current_line: false,
            }));
        }
    }

    pub(super) fn clear_viewport(app: &mut App, source_view: &mut Option<SourceView>) {
        app.set_picker(None);
        if let Some(view) = source_view {
            view.set_picker(None);
        }
    }

    /// Handles one input while the palette is open. The palette edits its
    /// own query and selection and resizes the window under it; commands and
    /// every other effect are left to the caller, which applies the returned
    /// action.
    #[cfg(test)]
    pub(super) fn handle(
        &mut self,
        input: impl std::borrow::Borrow<Event>,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        screen_height: usize,
        presented_layout: FrameLayout,
    ) -> Action {
        let command =
            search_ui::menu_test_command(super::keymap::Mode::CommandPalette, input.borrow());
        self.handle_command(
            input,
            command,
            app,
            source_view,
            screen_height,
            presented_layout,
        )
    }

    pub(super) fn handle_command(
        &mut self,
        input: impl std::borrow::Borrow<Event>,
        command: Option<ViewCommand>,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        screen_height: usize,
        presented_layout: FrameLayout,
    ) -> Action {
        let mut changed = false;
        match input.borrow() {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                use search_ui::SearchKeyAction as A;
                match search_ui::interpret_menu_command(command, self.rows(screen_height)) {
                    A::Cancel => {
                        Self::clear_viewport(app, source_view);
                        return Action::Cancel;
                    }
                    A::Accept => {
                        if let Some(command) = self.selected_command() {
                            Self::clear_viewport(app, source_view);
                            return Action::Run(command);
                        }
                    }
                    action => {
                        changed = self.apply_menu_action(action, |menu, command| {
                            let changed =
                                menu.state.query.edit(&mut menu.input_cursor, command, *key);
                            if changed {
                                menu.refresh();
                            }
                            changed
                        });
                    }
                }
            }
            Event::Mouse(mouse) => {
                let panel = presented_layout.frame_panel();
                changed = self.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    panel.candidates.y,
                    panel.candidates.height,
                );
            }
            Event::Resize(width, height) => {
                if let Some(view) = source_view {
                    view.resize(*width as usize, *height as usize);
                } else {
                    app.reflow(*width as usize, *height as usize);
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

    pub(super) fn draw(
        &mut self,
        canvas: &mut Canvas,
        screen: ScreenSize,
        layout: FrameLayout,
    ) -> io::Result<()> {
        let panel = layout.panel;
        let width = panel.candidates.width;
        let rows = panel.candidates.height;
        search_ui::prompt_label_into(
            &mut self.state.prompt,
            self.selected,
            self.matches.len(),
            self.entries.len(),
            "M-x",
            None,
        );
        crate::tui::search_ui::draw_minibuffer_query(
            canvas,
            panel.prompt,
            &self.state.prompt,
            self.state.query.query(),
            self.input_cursor,
        );
        let mut candidates = canvas.region(panel.candidates);
        let canvas = &mut candidates;
        let first = super::first_visible_match(self.matches.len(), self.selected, rows);
        let matcher = self.state.query.matcher();
        let row_cells = width
            .saturating_sub(1)
            .saturating_sub(search_ui::RESULT_INDENT);
        let columns = ResponsivePolicy::key_name_columns(
            screen.width,
            row_cells,
            self.key_width,
            self.name_width,
        );
        let names = self.name_width;
        let label = &mut self.label;
        for (display_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            use std::fmt::Write;
            let entry = &self.entries[index];
            label.clear();
            let mut name_at = 0;
            if columns.key > 0 {
                let _ = write!(label, "{SEARCH_PROMPT_STYLE}");
                name_at = push_cell(label, &entry.binding, columns.key) + 2;
                label.push_str("\x1b[0m  ");
            }
            let _ = if columns.detail {
                write!(
                    label,
                    "{:<names$}  {}{}\x1b[0m",
                    entry.name,
                    crate::faces::COMPLETIONS_ANNOTATIONS,
                    entry.detail
                )
            } else {
                label.write_str(&entry.name)
            };
            matcher.ranges_into(&entry.name, name_at, &mut self.state.ranges);
            draw_result(
                canvas,
                display_row,
                label,
                width.saturating_sub(1),
                first + display_row == self.selected,
                &self.state.ranges,
            );
        }
        for row in self.matches.len().saturating_sub(first).min(rows)..rows {
            draw_result(canvas, row, "", width.saturating_sub(1), false, &[]);
        }
        Ok(())
    }
}

/// Write `text` into `label` as a cell exactly `cells` wide: padded with
/// spaces, or cut with `…` when wider. Returns the characters written.
fn push_cell(label: &mut String, text: &str, cells: usize) -> usize {
    let (mut used, mut chars) = (0, 0);
    if text.width() <= cells {
        label.push_str(text);
        used = text.width();
        chars = text.chars().count();
    } else {
        for ch in text.chars() {
            let wide = ch.width().unwrap_or(0);
            if used + wide + 1 > cells {
                break;
            }
            label.push(ch);
            used += wide;
            chars += 1;
        }
        if cells > used {
            label.push('…');
            used += 1;
            chars += 1;
        }
    }
    for _ in used..cells {
        label.push(' ');
        chars += 1;
    }
    chars
}

#[cfg(test)]
pub(super) mod test_support;

#[cfg(test)]
mod tests;
