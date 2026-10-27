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
use super::search_ui::{
    self, draw_blank_results, draw_query_prompt, draw_result, MenuInteraction, SearchSelection,
};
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

impl MenuInteraction for ChoiceList {
    fn query_input(&mut self) -> (&mut String, &mut usize) {
        (&mut self.query, &mut self.input_cursor)
    }
    fn refresh_menu(&mut self) {
        self.refresh();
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
                    action => changed = self.apply_menu_action(action, key),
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
pub(super) mod tests {
    use super::{Action, Choice, ChoiceClient, ChoiceEffects, ChoiceList};
    use crate::tui::{
        search_ui::{self, MenuInteraction},
        App, ViewCommand,
    };
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::{cell::RefCell, path::Path, rc::Rc};

    pub(in crate::tui) fn test_layout(height: usize) -> crate::tui::window::FrameLayout {
        use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};
        let screen = crate::tui::ScreenSize { width: 100, height };
        FrameLayout::single(
            screen,
            PanelRequest {
                active: true,
                rows: ResponsivePolicy::candidate_rows(
                    screen.height,
                    CandidateCapacity::Maximum(12),
                ),
            },
            1,
        )
    }

    pub(in crate::tui) fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// A client that records what the list told it.
    struct Recorder(Rc<RefCell<Vec<String>>>);

    impl ChoiceClient for Recorder {
        fn command(&self) -> ViewCommand {
            ViewCommand::SetFrameRate
        }
        fn selected(&mut self, entry: Option<usize>) {
            self.0.borrow_mut().push(format!("selected {entry:?}"));
        }
        fn cancelled(&mut self) {
            self.0.borrow_mut().push("cancelled".to_owned());
        }
        fn accept(&mut self, entry: usize, _effects: &mut ChoiceEffects<'_>) {
            self.0.borrow_mut().push(format!("accept {entry}"));
        }
    }

    fn open_list(labels: &[&str], selected: usize) -> (ChoiceList, Rc<RefCell<Vec<String>>>) {
        let log = Rc::new(RefCell::new(Vec::new()));
        let entries = labels
            .iter()
            .map(|label| Choice {
                label: (*label).to_owned(),
                note: format!("note of {label}"),
            })
            .collect();
        (
            ChoiceList::open(Box::new(Recorder(log.clone())), entries, selected),
            log,
        )
    }

    fn app() -> App {
        App::new("* Heading\n", Path::new("x.org"), 80, 24)
    }

    #[test]
    fn menu_action_flags_keep_boundary_attempts_distinct_from_endpoint_noops() {
        use ViewCommand as C;
        for (count, command, selected, changed) in [
            (0, C::SelectionEnd, 0, false),
            (0, C::HalfPageDown, 0, true),
            (1, C::SelectionStart, 0, false),
            (1, C::MenuPrevious, 0, true),
            (2, C::MenuPreviousWrap, 1, true),
            (2, C::HalfPageDown, 1, true),
            (2, C::SelectionEnd, 1, true),
            (2, C::Recenter, 0, false),
        ] {
            let (mut list, log) = open_list(&["alpha", "beta"][..count.max(1)], 0);
            if count == 0 {
                list.set_query("missing");
            }
            log.borrow_mut().clear();
            let action = search_ui::interpret_menu_command(Some(command), 4);
            assert_eq!(
                list.apply_menu_action(action, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                changed
            );
            assert_eq!(list.selected, selected);
            // Applying actions leaves the host responsible for notification.
            assert!(log.borrow().is_empty());
        }
    }

    #[test]
    fn menu_edits_refresh_only_when_text_changes() {
        for (command, text, cursor, changed) in [
            (ViewCommand::InputSelfInsert, "é界é", 7, true),
            (ViewCommand::InputDeleteBackward, "é", 2, true),
            (ViewCommand::InputBackwardChar, "é界", 2, false),
            (ViewCommand::InputEnd, "é界", 5, false),
        ] {
            let (mut list, _) = open_list(&["alpha", "beta"], 1);
            list.query = "é界".into();
            list.input_cursor = list.query.len();
            assert_eq!(
                list.apply_menu_action(
                    search_ui::SearchKeyAction::EditCommand(command),
                    KeyEvent::new(KeyCode::Char('é'), KeyModifiers::NONE),
                ),
                changed
            );
            assert_eq!((&*list.query, list.input_cursor), (text, cursor));
            assert_eq!(list.selected, if changed { 0 } else { 1 });
        }
    }

    #[test]
    fn boundary_steps_notify_but_endpoint_noops_leave_the_client_alone() {
        for command in [
            ViewCommand::MenuPrevious,
            ViewCommand::HalfPageUp,
            ViewCommand::SelectionStart,
        ] {
            let (mut list, log) = open_list(&["alpha"], 0);
            list.handle_command(
                key(KeyCode::Home),
                Some(command),
                &mut app(),
                &mut None,
                24,
                test_layout(24),
            );
            assert_eq!(
                log.borrow().len(),
                if command == ViewCommand::SelectionStart {
                    1
                } else {
                    2
                }
            );
            assert_eq!(log.borrow().last().unwrap(), "selected Some(0)");
        }
    }

    #[test]
    fn resolved_commands_own_selection_editing_and_finish() {
        let (mut list, log) = open_list(&["alpha", "beta", "gamma"], 1);
        let mut app = app();
        let mut view = None;
        assert_eq!(
            list.handle_command(
                key(KeyCode::Down),
                Some(ViewCommand::MenuPrevious),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Keep
        );
        assert_eq!(list.selected, 0);
        assert_eq!(
            list.handle_command(
                key(KeyCode::Esc),
                None,
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Keep
        );
        list.query = "a".into();
        list.input_cursor = 0;
        assert_eq!(
            list.handle_command(
                key(KeyCode::Enter),
                Some(ViewCommand::InputEnd),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Keep
        );
        assert_eq!(list.input_cursor, 1);
        assert_eq!(
            list.handle_command(
                key(KeyCode::Char('!')),
                Some(ViewCommand::MenuCancel),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Cancel
        );
        assert_eq!(log.borrow().last().unwrap(), "cancelled");
    }

    #[test]
    fn the_client_hears_every_selection_and_how_the_list_closed() {
        let (mut list, log) = open_list(&["alpha", "beta", "gamma"], 1);
        let mut app = app();
        let mut view = None;
        list.adjust_viewport(&mut app, &mut view, 24);
        assert!(app.picker_rows.is_some());
        list.handle(key(KeyCode::Down), &mut app, &mut view, 24, test_layout(24));
        // A query that matches nothing selects nothing; RET then waits.
        for ch in "zz".chars() {
            list.handle(
                key(KeyCode::Char(ch)),
                &mut app,
                &mut view,
                24,
                test_layout(24),
            );
        }
        assert_eq!(
            list.handle(
                key(KeyCode::Enter),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Keep
        );
        assert_eq!(
            list.handle(key(KeyCode::Esc), &mut app, &mut view, 24, test_layout(24)),
            Action::Cancel
        );
        assert_eq!(app.picker_rows, None);
        assert_eq!(
            *log.borrow(),
            [
                "selected Some(1)",
                "selected Some(2)",
                "selected None",
                "selected None",
                "cancelled"
            ]
        );

        // RET reports the entry's index among all entries, not the match's.
        let (mut list, _) = open_list(&["alpha", "beta", "gamma"], 0);
        list.set_query("gam");
        assert_eq!(list.matched_labels(), ["gamma"]);
        assert_eq!(
            list.handle(
                key(KeyCode::Enter),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Accept(2)
        );
        let ctrl_g = Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        let (mut list, log) = open_list(&["alpha"], 0);
        assert_eq!(
            list.handle(ctrl_g, &mut app, &mut view, 24, test_layout(24)),
            Action::Cancel
        );
        assert_eq!(*log.borrow(), ["selected Some(0)", "cancelled"]);
    }

    #[test]
    fn panel_draw_and_mouse_use_their_explicit_layouts() {
        use crate::tui::{search_ui, window::CandidateCapacity};
        let labels: Vec<String> = (0..32).map(|i| format!("t{i:02}")).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let (mut list, _) = open_list(&labels, 0);
        let mut app = app();
        let mut view = None;
        let matches = list.matches.clone();
        search_ui::check_presented_panel_mouse(
            CandidateCapacity::Maximum(12),
            |event, screen, layout, empty| {
                list.selected = 0;
                list.matches = if empty { Vec::new() } else { matches.clone() };
                list.handle(event, &mut app, &mut view, screen.height, layout);
                list.selected
            },
        );
        search_ui::check_resolved_panel_draw(
            CandidateCapacity::Maximum(12),
            |canvas, screen, layout, empty| {
                list.matches = if empty { Vec::new() } else { matches.clone() };
                list.draw(canvas, screen, layout);
            },
        );
    }

    #[test]
    fn rows_line_up_the_notes_and_the_prompt_names_the_command() {
        let (list, _) = open_list(&["a", "longer"], 0);
        let screen = crate::tui::ScreenSize {
            width: 100,
            height: 24,
        };
        let layout = test_layout(24);
        let mut canvas = crate::tui::canvas::Canvas::new(100, 24);
        canvas.begin_frame(100, 24);
        list.draw(&mut canvas, screen, layout);
        let text = canvas.text_rows();
        let row = |needle: &str| {
            text.iter()
                .find(|row| row.contains(needle))
                .unwrap_or_else(|| panic!("{needle} in {text:#?}"))
                .clone()
        };
        assert!(row("set-frame-rate:").contains("1/2"));
        // Columns, not bytes: the selected row starts with a multibyte marker.
        let note_column = |row: String| row[..row.find("note of").unwrap()].chars().count();
        assert_eq!(
            note_column(row("note of a")),
            note_column(row("note of longer")),
            "{text:#?}"
        );
    }
}
