//! The frame's minibuffer wraps long input and grows, through the real loop
//! (C1149).

use super::loop_harness::{Script, Step, initialize_document_script, key};
use super::support::{TestFrame, TestOutput};
use crate::tui::{self, key_input};
use crossterm::event::{Event, KeyCode, KeyModifiers};
use std::{cell::RefCell, rc::Rc, time::Duration};

/// Seventy characters: two rows behind the `M-x` label at 54 columns.
const QUERY: &str = "q1q2q3q4q5q6q7q8q9r1r2r3r4r5r6r7r8r9s1s2s3s4s5s6s7s8s9t1t2t3t4t5t6t7t8";

fn plain_rows(frame: &TestFrame) -> Vec<String> {
    frame
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(row))
        .collect()
}

fn row_of(rows: &[String], text: &str) -> usize {
    rows.iter()
        .position(|row| row.contains(text))
        .unwrap_or_else(|| panic!("no row shows {text:?}: {rows:#?}"))
}

#[test]
fn minibuffer_wraps_long_input_grows_and_shrinks_back() {
    if !super::support::isolated(
        module_path!(),
        "minibuffer_wraps_long_input_grows_and_shrinks_back",
    )
    .0
    {
        return;
    }
    let text = "* First\nBody\n* Second\nMore\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[("sample.org", text.as_bytes())]);
    let path = fixture.path().join("sample.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        text,
        &path,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let tick = Duration::from_millis(1);
    let mut steps = vec![
        Step::Input(tick, Event::Resize(54, 30)),
        Step::Frame("First"),
        Step::Input(tick, key(KeyCode::Char('x'), KeyModifiers::ALT)),
        Step::Frame("M-x"),
    ];
    steps.extend(
        QUERY
            .chars()
            .map(|ch| Step::Input(tick, key(KeyCode::Char(ch), KeyModifiers::NONE))),
    );
    // Checkpoint 2: the whole query, wrapped onto a second row.
    steps.push(Step::Frame("t7t8"));
    steps.extend((0..40).map(|_| Step::Input(tick, key(KeyCode::Backspace, KeyModifiers::NONE))));
    steps.push(Step::Input(
        tick,
        key(KeyCode::Char('Z'), KeyModifiers::SHIFT),
    ));
    // Checkpoint 3: thirty characters fit one row again.
    steps.push(Step::Frame("r6Z"));
    steps.push(Step::Input(
        tick,
        key(KeyCode::Char('g'), KeyModifiers::CONTROL),
    ));
    // Checkpoint 4: the prompt has closed.
    steps.push(Step::FrameWithout("M-x"));
    steps.push(Step::Input(
        tick,
        key(KeyCode::Char('-'), KeyModifiers::ALT),
    ));
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _session = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    let captured = output.borrow();
    let checkpoints = checkpoints.borrow();
    let rows = |index: usize| plain_rows(&captured.frames[checkpoints[index]]);

    let opened = rows(1);
    let grown = rows(2);
    let shrunk = rows(3);
    let closed = rows(4);
    let initial = rows(0);

    // Wrapped: the query continues on the next row, whole and in order.
    let prompt = row_of(&grown, "M-x:");
    let shown: String = grown[prompt]
        .split_once("M-x: ")
        .map(|(_, query)| query.to_owned())
        .unwrap()
        + grown[prompt + 1].trim_end();
    assert_eq!(shown, QUERY, "{grown:#?}");
    // Grown: the window above gave the minibuffer one more row.
    let modeline = |rows: &[String]| row_of(rows, "sample.org");
    assert_eq!(modeline(&grown) + 1, modeline(&opened), "{grown:#?}");
    assert_eq!(prompt, modeline(&grown) + 1);
    // Shrunk: one row again, and the window has its row back.
    assert_eq!(modeline(&shrunk), modeline(&opened), "{shrunk:#?}");
    let prompt = row_of(&shrunk, "M-x:");
    assert!(shrunk[prompt].trim_end().ends_with("r5r6Z"));
    assert!(!shrunk[prompt + 1].contains("q1"));
    // Closed: the frame is laid out as before the prompt opened.
    assert_eq!(modeline(&closed), modeline(&initial), "{closed:#?}");
}

/// The directory window's `Search:` field is the echo-row minibuffer: a long
/// query grows the echo rows upward, its match count keeps a place after the
/// input, and clearing the query gives the rows back.
#[test]
fn directory_search_grows_the_echo_rows_and_shrinks_back() {
    use super::loop_harness::{press, typed};
    use crate::tui::frame_state::{Fixture, session};
    if !super::support::isolated(
        module_path!(),
        "directory_search_grows_the_echo_rows_and_shrinks_back",
    )
    .0
    {
        return;
    }
    let fixture = Fixture::new("minibuffer-directory");
    let width = 30;
    let runtime = session(&fixture, width);
    let path = fixture.path("a.org");
    let raw = std::fs::read_to_string(&path).unwrap();
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &raw,
        &path,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    output.borrow_mut().size = (width as u16, 10);
    let query = format!("{}END", "z".repeat(57));
    let mut steps = vec![
        Step::Input(Duration::ZERO, Event::Resize(30, 10)),
        Step::Frame("Alpha"),
        press(KeyCode::Char('x'), KeyModifiers::NONE),
        press(KeyCode::Char('d'), KeyModifiers::NONE),
        Step::Frame("b.org"),
    ];
    steps.extend(typed("a.org$"));
    // The count has arrived, but must not consume a second row.
    steps.push(Step::FrameWithAll(&["Search: a.org$", "1 m"]));
    steps.push(press(KeyCode::Char('u'), KeyModifiers::CONTROL));
    steps.push(Step::Input(Duration::ZERO, Event::Resize(54, 30)));
    steps.extend(typed(&query));
    // Checkpoint 3: the whole query on two echo rows, with the match count
    // that directory discovery fills in once it completes.
    steps.push(Step::FrameWithAll(&["END", "0 matches"]));
    steps.push(press(KeyCode::Char('u'), KeyModifiers::CONTROL));
    // Checkpoint 4: one echo row again.
    steps.push(Step::FrameWithout("zzz"));
    steps.push(press(KeyCode::Char('g'), KeyModifiers::CONTROL));
    steps.push(Step::FrameWithout("Search:"));
    steps.push(press(KeyCode::Char('-'), KeyModifiers::ALT));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _script = key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = tui::bootstrap::Initialized {
        runtime,
        frame_scratch: Default::default(),
        winch: tui::resize_events::WinchFlag::register(),
        start_path: path.clone(),
        root_path: path.clone(),
        recent_files: vec![path],
        pending_initial_source: None,
        pending_entries: None,
        frontend_uri: None,
        extras: Default::default(),
    };
    let outcome = tui::run_core_loop(&source, None, &mut transport, &mut initialized).unwrap();
    std::assert_matches!(outcome, crate::pick::Outcome::Cancelled);
    let frames = output.borrow();
    let checkpoints = checkpoints.borrow();
    let rows = |index: usize| plain_rows(&frames.frames[checkpoints[index]]);

    let small = rows(2);
    assert_eq!(row_of(&small, "Search: a.org$"), 9, "{small:#?}");

    let grown = rows(3);
    let prompt = row_of(&grown, "Search:");
    assert_eq!(prompt, 28, "the echo rows grow upward: {grown:#?}");
    let shown: String = grown[prompt]
        .split_once("Search: ")
        .map(|(_, query)| query.to_owned())
        .unwrap()
        + grown[29].split_whitespace().next().unwrap();
    assert_eq!(shown, query, "{grown:#?}");
    assert!(grown[29].contains("0 matches"), "{grown:#?}");

    let shrunk = rows(4);
    assert_eq!(row_of(&shrunk, "Search:"), 29, "{shrunk:#?}");
}
