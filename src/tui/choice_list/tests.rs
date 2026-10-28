use super::{Action, Choice, ChoiceClient, ChoiceEffects, ChoiceList};
use crate::tui::{App, ViewCommand};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::{cell::RefCell, path::Path, rc::Rc};

pub(in crate::tui) fn test_layout(height: usize) -> crate::tui::window::FrameLayout {
    use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};
    let screen = crate::tui::ScreenSize { width: 100, height };
    FrameLayout::single(
        screen,
        PanelRequest {
            active: true,
            rows: ResponsivePolicy::candidate_rows(screen.height, CandidateCapacity::Maximum(12)),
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
