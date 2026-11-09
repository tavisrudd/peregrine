//! The frame's minibuffer wraps long input and grows, through the real loop
//! (C1149).

use super::loop_harness::{initialize_document_script, key, Script, Step};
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
    let state =
        crate::test_fixtures::FixtureDir::new(&[("config/empty", b""), ("state/empty", b"")]);
    if !crate::test_fixtures::run_isolated(
        "tui::tests::minibuffer_growth::minibuffer_wraps_long_input_grows_and_shrinks_back",
        |command| {
            command.env("XDG_CONFIG_HOME", state.path().join("config"));
            command.env("XDG_STATE_HOME", state.path().join("state"));
        },
    ) {
        return;
    }
    let text = "* First\nBody\n* Second\nMore\n";
    let fixture = crate::test_fixtures::FixtureDir::new(&[("sample.org", text.as_bytes())]);
    let path = fixture.path().join("sample.org");
    let source = crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, text, &path);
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
    assert!(matches!(result.unwrap(), crate::pick::Outcome::Cancelled));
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
