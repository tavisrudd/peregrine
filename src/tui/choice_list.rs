//! The shared choice list: a minibuffer menu of labelled entries, each with
//! a note, chosen by an Orderless query (`core/choice-list-mode`). It owns
//! the query, the matches, the selection, the candidate rows and how they
//! are drawn, and Enter, Esc and `C-g`. What the entries are and what
//! choosing one does belongs to its client (`ChoiceClient`): the theme
//! picker (`theme_picker.rs`) and the frame-rate menu (`frame_rate.rs`).
//!
//! The list leaves the window and its point alone and does not use the
//! buffer preview pipeline (`preview.rs`); a client that previews its
//! selection, as the theme picker does, does it in `ChoiceClient::selected`
//! and undoes it in `ChoiceClient::cancelled`.

use super::buffer::{PickerPanel, PickerRows};
use super::frame_rate::FrameRate;
use super::message_log::MessageLog;
use super::navigation::Navigation;
use super::orderless::Candidate;
use super::search_ui::{self, draw_blank_results, draw_query_prompt, draw_result, SearchSelection};
use super::window::FrameLayout;
use super::{
    canvas::Canvas, faces, first_visible_match, selection_counter, App, Orderless, ScreenSize,
    SourceView, ViewCommand, SEARCH_PROMPT_STYLE,
};
use crate::command_name::NameDisplay;
use crossterm::event::{Event, KeyEventKind};

/// One entry of the list: what the row shows and the query matches. The
/// note matches only through an `&` query component.
pub(super) struct Choice {
    pub(super) label: String,
    pub(super) note: String,
}

/// What a client may change when one of its entries is chosen.
pub(super) struct ChoiceEffects<'a> {
    /// The window's echo area.
    pub(super) navigation: &'a mut Navigation,
    /// The `*log*` buffer, for warnings.
    pub(super) messages: &'a mut MessageLog,
    /// The frame's publication rate.
    pub(super) frame_rate: &'a mut FrameRate,
    /// The terminal's columns, which an automatic policy resolves against.
    pub(super) columns: usize,
}

/// What a client of the list supplies besides its entries: the command that
/// opened it, and what moving the selection, cancelling and choosing do.
pub(super) trait ChoiceClient {
    /// The command that opened the list; the prompt shows its name as
    /// `M-x` does, since the list continues an `M-x` command.
    fn command(&self) -> ViewCommand;

    /// The selection moved to `entry`, an index into the entries the list
    /// opened with, or to nothing when no entry matches the query. Called
    /// once on opening too.
    fn selected(&mut self, _entry: Option<usize>) {}

    /// The list closed without a choice: undo what `selected` did.
    fn cancelled(&mut self) {}

    /// The list closed on `entry`.
    fn accept(&mut self, entry: usize, effects: &mut ChoiceEffects<'_>);
}

/// What the event loop does after the list handled an input.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// The list stays open.
    Keep,
    /// The list closed; the client has undone its preview.
    Cancel,
    /// The list closed on this entry; pass it to `ChoiceList::accept`.
    Accept(usize),
}

pub(super) struct ChoiceList {
    client: Box<dyn ChoiceClient>,
    entries: Vec<Choice>,
    /// The widest label, so the notes line up.
    label_width: usize,
    query: String,
    input_cursor: usize,
    matches: Vec<usize>,
    selected: usize,
}

impl SearchSelection for ChoiceList {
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

impl ChoiceList {
    /// The list of `entries` for `client`, with entry `selected` selected.
    /// `entries` must not be empty: a client with nothing to choose echoes
    /// why instead of opening the list.
    pub(super) fn open(
        client: Box<dyn ChoiceClient>,
        entries: Vec<Choice>,
        selected: usize,
    ) -> Self {
        debug_assert!(!entries.is_empty(), "a choice list needs entries");
        let label_width = entries
            .iter()
            .map(|entry| entry.label.chars().count())
            .max()
            .unwrap_or(0);
        let mut list = Self {
            client,
            matches: (0..entries.len()).collect(),
            selected: selected.min(entries.len().saturating_sub(1)),
            entries,
            label_width,
            query: String::new(),
            input_cursor: 0,
        };
        list.client.selected(list.selected_entry());
        list
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        super::window::ResponsivePolicy::candidate_rows(
            height,
            super::window::CandidateCapacity::Maximum(12),
        )
    }

    /// The selected entry, or `None` when nothing matches.
    fn selected_entry(&self) -> Option<usize> {
        self.matches.get(self.selected).copied()
    }

    fn refresh(&mut self) {
        let matcher = Orderless::new(&self.query);
        self.matches = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                matcher
                    .matches(Candidate {
                        text: &entry.label,
                        annotation: Some(&entry.note),
                    })
                    .then_some(index)
            })
            .collect();
        self.selected = 0;
    }

    /// Leave room below the window for the list in a frame `height` rows
    /// tall.
    pub(super) fn adjust_viewport(
        &self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        height: usize,
    ) {
        let rows = Some(PickerRows {
            rows: self.rows(height),
            contents_only: false,
            current_line: false,
        });
        if let Some(view) = source_view {
            view.set_picker(rows);
        } else {
            app.set_picker(rows);
        }
    }

    fn clear_viewport(app: &mut App, source_view: &mut Option<SourceView>) {
        app.set_picker(None);
        if let Some(view) = source_view {
            view.set_picker(None);
        }
    }

    /// Handles one input while the list is open: the query, the selection
    /// (reported to the client at once), and closing.
    #[cfg(test)]
    pub(super) fn handle(
        &mut self,
        input: Event,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        screen_height: usize,
        presented_layout: FrameLayout,
    ) -> Action {
        let command = search_ui::menu_test_command(super::keymap::Mode::ChoiceList, &input);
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
        input: Event,
        command: Option<ViewCommand>,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        screen_height: usize,
        presented_layout: FrameLayout,
    ) -> Action {
        let mut changed = false;
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                use search_ui::SearchKeyAction as A;
                match search_ui::interpret_menu_command(command, self.rows(screen_height)) {
                    A::Cancel => {
                        self.client.cancelled();
                        Self::clear_viewport(app, source_view);
                        return Action::Cancel;
                    }
                    A::Accept => {
                        let Some(entry) = self.selected_entry() else {
                            return Action::Keep;
                        };
                        Self::clear_viewport(app, source_view);
                        return Action::Accept(entry);
                    }
                    action => changed = search_ui::menu_action!(self, action, key),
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
                    view.resize(width as usize, height as usize);
                } else {
                    app.reflow(width as usize, height as usize);
                }
                changed = true;
            }
            _ => {}
        }
        if changed {
            self.client.selected(self.selected_entry());
            self.adjust_viewport(app, source_view, screen_height);
        }
        Action::Keep
    }

    /// Applies the client's choice of `entry`, from `Action::Accept`.
    pub(super) fn accept(mut self, entry: usize, effects: &mut ChoiceEffects<'_>) {
        self.client.accept(entry, effects);
    }

    pub(super) fn draw(&self, canvas: &mut Canvas, _screen: ScreenSize, layout: FrameLayout) {
        let panel = layout.panel;
        let width = panel.candidates.width;
        let rows = panel.candidates.height;
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  {}:\x1b[0m ",
            selection_counter(self.selected, self.matches.len(), self.entries.len()),
            self.client
                .command()
                .identity()
                .render(NameDisplay::DropCore),
        );
        draw_query_prompt(
            &mut canvas.region(panel.prompt),
            0,
            &prompt,
            &self.query,
            self.input_cursor,
            panel.prompt.width,
        );
        let mut candidates = canvas.region(panel.candidates);
        let canvas = &mut candidates;
        let first = first_visible_match(self.matches.len(), self.selected, rows);
        let matcher = Orderless::new(&self.query);
        let label_width = self.label_width;
        let shown = self.matches[first..].iter().take(rows);
        for (display_row, &index) in shown.enumerate() {
            let entry = &self.entries[index];
            let label = format!(
                "{:<label_width$}  {}{}\x1b[0m",
                entry.label,
                faces::COMPLETIONS_ANNOTATIONS,
                entry.note
            );
            draw_result(
                canvas,
                display_row,
                &label,
                width.saturating_sub(1),
                first + display_row == self.selected,
                &matcher.ranges(&entry.label),
            );
        }
        let drawn = self.matches.len().saturating_sub(first).min(rows);
        draw_blank_results(
            canvas,
            0,
            drawn,
            rows,
            width.saturating_sub(1),
            self.matches.is_empty(),
        );
    }
}

#[cfg(test)]
impl ChoiceList {
    /// The labels the query matches, in order.
    pub(super) fn matched_labels(&self) -> Vec<&str> {
        self.matches
            .iter()
            .map(|&index| self.entries[index].label.as_str())
            .collect()
    }

    /// Every entry's label and note, in order.
    pub(super) fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|entry| (entry.label.as_str(), entry.note.as_str()))
    }

    pub(super) fn selected(&self) -> usize {
        self.selected
    }

    /// Replaces the query, as typing it would.
    pub(super) fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.input_cursor = self.query.len();
        self.refresh();
        self.client.selected(self.selected_entry());
    }
}

#[cfg(test)]
pub(super) mod tests;
