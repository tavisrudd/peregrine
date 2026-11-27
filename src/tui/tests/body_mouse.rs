//! Body mouse input through the real loop, in a document and a source view.

use super::loop_harness::{
    Script, SourceScriptFixture, Step, initialize_document_script, key, source_files_fixture,
};
use super::support::TestOutput;
use crate::document::prepared_text::Projection;
use crate::tui;
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::{cell::RefCell, rc::Rc, time::Duration};

// Set PERE_DUMP_DIR to write each script's ANSI-stripped frames to that directory.
fn dump(name: &str, output: &TestOutput, checkpoints: &[usize]) {
    let Some(dir) = std::env::var_os("PERE_DUMP_DIR") else {
        return;
    };
    let mut text = String::new();
    for (index, frame) in output.frames.iter().enumerate() {
        let mark = if checkpoints.contains(&index) {
            "*"
        } else {
            " "
        };
        text.push_str(&format!(
            "--- frame {index}{mark} cursor {:?}\n",
            frame.cursor
        ));
        for row in &frame.rows {
            text.push_str(&pere_text::strip_ansi(row));
            text.push('\n');
        }
    }
    std::fs::write(std::path::Path::new(&dir).join(name), text).unwrap();
}

fn press(ms: u64, column: u16, row: u16, modifiers: KeyModifiers) -> Step {
    Step::Input(
        Duration::from_millis(ms),
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers,
        }),
    )
}

const OTHER: &[u8] = b"* Target heading\nTarget body\n";

fn document_text() -> String {
    let mut text = String::from("* First\nBody text [[file:other.org][Other link]] here\n\n");
    for line in 0..40 {
        text.push_str(&format!("Para {line}\n\n"));
    }
    text.push_str("** Child\nChild body\n* Second\nMore\n");
    text
}

fn source_text() -> String {
    let mut text =
        String::from("// See [[file:other.org][Other link]] here\nfn sample_function() {\n");
    for line in 0..40 {
        text.push_str(&format!("    let value_{line} = {line};\n"));
    }
    text.push_str("}\n\nfn second() {}\n");
    text
}

fn k(ms: u64, code: KeyCode, modifiers: KeyModifiers) -> Step {
    Step::Input(Duration::from_millis(ms), key(code, modifiers))
}

/// Run `steps` on the Org fixture and return its frames and checkpoints.
fn run_document(name: &str, steps: Vec<Step>) -> (Rc<RefCell<TestOutput>>, Vec<usize>) {
    run_document_configured(name, steps, |_| {})
}

fn run_document_configured(
    name: &str,
    steps: Vec<Step>,
    configure: impl FnOnce(&mut tui::frame_state::SessionRuntime),
) -> (Rc<RefCell<TestOutput>>, Vec<usize>) {
    let text = document_text();
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("doc.org", text.as_bytes()),
        ("other.org", OTHER),
    ]);
    let path = fixture.path().join("doc.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        &text,
        &path,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _session = tui::key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    configure(&mut initialized.runtime);
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    dump(name, &output.borrow(), &checkpoints.borrow());
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    let checkpoints = checkpoints.borrow().clone();
    (output, checkpoints)
}

/// Run `steps` on the Rust fixture and return its frames and checkpoints.
fn run_source(name: &str, steps: Vec<Step>) -> (Rc<RefCell<TestOutput>>, Vec<usize>) {
    let text = source_text();
    let SourceScriptFixture {
        _fixture,
        path,
        source,
        job,
        ..
    } = source_files_fixture(
        &[("sample.rs", text.as_bytes()), ("other.org", OTHER)],
        false,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(Rc::clone(&output), Rc::clone(&checkpoints), steps);
    let _session = tui::key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let (result, _) = tui::run_core(
        &source,
        &path,
        None,
        false,
        tui::bootstrap::scripted_source_startup(job),
        &mut transport,
        false,
    );
    dump(name, &output.borrow(), &checkpoints.borrow());
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
    let checkpoints = checkpoints.borrow().clone();
    (output, checkpoints)
}

fn isolated(name: &str) -> bool {
    super::support::isolated(module_path!(), name).0
}

/// The ANSI-stripped row under the frame's cursor and the cursor column.
fn cursor_row(output: &TestOutput, frame: usize) -> (usize, String) {
    let frame = &output.frames[frame];
    let (column, row) = frame.cursor.expect("a visible cursor");
    (column, pere_text::strip_ansi(&frame.rows[row]))
}

fn rows(output: &TestOutput, frame: usize) -> Vec<String> {
    output.frames[frame]
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(row))
        .collect()
}

fn shows(output: &TestOutput, frame: usize, text: &str) -> bool {
    rows(output, frame).iter().any(|row| row.contains(text))
}

#[test]
fn document_body_link_and_point_clicks() {
    if !isolated("document_body_link_and_point_clicks") {
        return;
    }
    let (output, cp) = run_document(
        "document-body.txt",
        vec![
            Step::Frame("First"),
            Step::Click(Duration::from_millis(1), "Para 2", None),
            Step::Frame("Para 2"),
            Step::Click(Duration::from_millis(2), "Other link", None),
            Step::Frame("Target heading"),
            k(3, KeyCode::Char('['), KeyModifiers::NONE),
            Step::Frame("Para 2"),
            // `C-down-mouse-1` on plain text is consumed: point stays put.
            press(4, 4, 13, KeyModifiers::CONTROL),
            k(4, KeyCode::Down, KeyModifiers::NONE),
            Step::Frame("Para 2"),
            // `C-down-mouse-1` on the link opens it in a new window beside.
            press(5, 12, 1, KeyModifiers::CONTROL),
            Step::Input(
                Duration::from_millis(5),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    column: 12,
                    row: 1,
                    modifiers: KeyModifiers::CONTROL,
                }),
            ),
            Step::Frame("Target heading"),
            k(6, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    let output = output.borrow();
    assert_eq!(output.frames[cp[0]].cursor, Some((0, 0)));
    assert_eq!(
        cursor_row(&output, cp[1]),
        (2, cursor_row(&output, cp[1]).1)
    );
    assert_eq!(cursor_row(&output, cp[1]).1.trim(), "Para 2");
    assert!(!shows(&output, cp[2], "Para 2"));
    assert_eq!(cursor_row(&output, cp[3]).1.trim(), "Para 2");
    assert_eq!(rows(&output, cp[3])[13].trim(), "Para 5");
    let after = output.frames[cp[4]].cursor.unwrap().1;
    assert!(
        after > output.frames[cp[3]].cursor.unwrap().1 && after < 13,
        "{after}"
    );
    assert!(
        rows(&output, cp[5])
            .iter()
            .any(|row| row.contains("First") && row.contains("Target heading"))
    );
}

/// A body press ends a pending prefix: `x`, a press, then `q` kills the
/// buffer rather than running `x q` (quit).
#[test]
fn document_press_ends_a_pending_prefix() {
    if !isolated("document_press_ends_a_pending_prefix") {
        return;
    }
    let (output, cp) = run_document(
        "document-prefix.txt",
        vec![
            Step::Frame("First"),
            Step::Click(Duration::from_millis(1), "Other link", None),
            Step::Frame("Target heading"),
            k(2, KeyCode::Char('x'), KeyModifiers::NONE),
            Step::Click(Duration::from_millis(3), "Target body", None),
            k(4, KeyCode::Char('q'), KeyModifiers::NONE),
            Step::Frame("First"),
            k(5, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    assert!(!shows(&output.borrow(), cp[2], "Target heading"));
}

#[test]
fn document_preview_and_tree_clicks() {
    if !isolated("document_preview_and_tree_clicks") {
        return;
    }
    let (output, cp) = run_document(
        "document-regions.txt",
        vec![
            Step::Frame("First"),
            Step::Click(Duration::from_millis(1), "Body text", None),
            Step::Frame("Body text"),
            k(2, KeyCode::Char('x'), KeyModifiers::NONE),
            k(2, KeyCode::Char('p'), KeyModifiers::NONE),
            Step::Frame("Target body"),
            Step::Click(Duration::from_millis(3), "Para 3", None),
            Step::Frame("Para 3"),
            k(3, KeyCode::Char('x'), KeyModifiers::NONE),
            k(3, KeyCode::Char('p'), KeyModifiers::NONE),
            Step::FrameWithout("Target body"),
            k(4, KeyCode::Char('t'), KeyModifiers::NONE),
            Step::Frame("Outline"),
            Step::Click(Duration::from_millis(5), "Second", None),
            Step::Frame("More"),
            k(7, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    let output = output.borrow();
    assert_eq!(
        cursor_row(&output, cp[1]).1.trim(),
        "Body text Other link here"
    );
    assert!(shows(&output, cp[2], "Target body"));
    assert_eq!(
        cursor_row(&output, cp[3])
            .1
            .split('│')
            .next()
            .unwrap()
            .trim(),
        "Para 3"
    );
    assert!(shows(&output, cp[5], "Outline"));
    let (column, row) = cursor_row(&output, cp[6]);
    assert!(
        column > 30 && row.trim_end().ends_with("● Second"),
        "{column} {row:?}"
    );
}

#[test]
fn document_page_header_and_enter_keys() {
    if !isolated("document_page_header_and_enter_keys") {
        return;
    }
    let (output, cp) = run_document(
        "document-keys.txt",
        vec![
            Step::Frame("First"),
            // RET on a heading without a link changes nothing.
            k(1, KeyCode::Enter, KeyModifiers::NONE),
            Step::Frame("First"),
            k(2, KeyCode::PageDown, KeyModifiers::NONE),
            Step::Frame("Para"),
            k(3, KeyCode::PageDown, KeyModifiers::NONE),
            Step::Frame("Para"),
            // The header row names the section; a press there lands on it.
            press(4, 2, 0, KeyModifiers::NONE),
            Step::Frame("Para"),
            k(5, KeyCode::PageDown, KeyModifiers::NONE),
            Step::Frame("Para"),
            k(6, KeyCode::PageUp, KeyModifiers::NONE),
            Step::Frame("Para"),
            k(7, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    let output = output.borrow();
    assert_eq!(output.frames[cp[1]].cursor, Some((0, 0)));
    assert!(shows(&output, cp[1], "Body text"));
    let first_page = output.frames[cp[2]].cursor.unwrap().1;
    assert!(first_page > 0);
    assert_eq!(rows(&output, cp[3])[0].trim(), "First");
    assert_eq!(output.frames[cp[4]].cursor, Some((0, 0)));
    assert_eq!(rows(&output, cp[4])[0].trim(), "● First");
    assert_eq!(output.frames[cp[5]].cursor.unwrap().1, first_page);
    assert_eq!(output.frames[cp[6]].cursor, Some((0, 0)));
}

#[test]
fn document_without_outline_reports_it() {
    if !isolated("document_without_outline_reports_it") {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[("plain.org", b"plain paragraph\n")]);
    let path = fixture.path().join("plain.org");
    let source = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "plain paragraph\n",
        &path,
    );
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::new(RefCell::new(Vec::new())),
        [
            Step::Frame("plain paragraph"),
            k(1, KeyCode::Char('t'), KeyModifiers::NONE),
            Step::Frame("No outline for this file"),
            k(2, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    let _session = tui::key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
}

#[test]
fn source_body_link_and_point_clicks() {
    if !isolated("source_body_link_and_point_clicks") {
        return;
    }
    let (output, cp) = run_source(
        "source-body.txt",
        vec![
            Step::Frame("sample_function"),
            Step::Click(Duration::from_millis(1), "value_3", None),
            Step::Frame("value_3"),
            Step::Click(Duration::from_millis(2), "Other link", None),
            Step::Frame("Target heading"),
            k(3, KeyCode::Char('['), KeyModifiers::NONE),
            Step::Frame("value_3"),
            // `C-down-mouse-1` on plain text is consumed: point stays put.
            press(4, 8, 10, KeyModifiers::CONTROL),
            k(4, KeyCode::Down, KeyModifiers::NONE),
            Step::Frame("value_4"),
            press(5, 10, 0, KeyModifiers::CONTROL),
            Step::Input(
                Duration::from_millis(5),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    column: 10,
                    row: 0,
                    modifiers: KeyModifiers::CONTROL,
                }),
            ),
            Step::Frame("Target heading"),
            k(6, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    let output = output.borrow();
    assert_eq!(output.frames[cp[0]].cursor, Some((0, 0)));
    assert_eq!(
        cursor_row(&output, cp[1]),
        (8, "    let value_3 = 3;".to_owned() + &" ".repeat(80))
    );
    assert!(!shows(&output, cp[2], "value_3"));
    assert_eq!(cursor_row(&output, cp[3]).1.trim(), "let value_3 = 3;");
    assert_eq!(cursor_row(&output, cp[4]).1.trim(), "let value_4 = 4;");
    assert!(
        rows(&output, cp[5])
            .iter()
            .any(|row| row.contains("Other link") && row.contains("Target heading"))
    );
}

/// A body press ends a pending prefix in a source view too.
#[test]
fn source_press_ends_a_pending_prefix() {
    if !isolated("source_press_ends_a_pending_prefix") {
        return;
    }
    let (output, cp) = run_source(
        "source-prefix.txt",
        vec![
            Step::Frame("sample_function"),
            Step::Click(Duration::from_millis(1), "Other link", None),
            Step::Frame("Target heading"),
            k(2, KeyCode::Char('['), KeyModifiers::NONE),
            Step::Frame("sample_function"),
            k(3, KeyCode::Char('x'), KeyModifiers::NONE),
            Step::Click(Duration::from_millis(4), "value_6", None),
            k(5, KeyCode::Char('q'), KeyModifiers::NONE),
            Step::Frame("Target heading"),
            k(6, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    assert!(!shows(&output.borrow(), cp[3], "sample_function"));
}

#[test]
fn source_tree_and_header_clicks() {
    if !isolated("source_tree_and_header_clicks") {
        return;
    }
    let (output, cp) = run_source(
        "source-tree.txt",
        vec![
            Step::Frame("sample_function"),
            k(1, KeyCode::Char('t'), KeyModifiers::NONE),
            Step::Frame("Outline"),
            Step::Click(Duration::from_millis(2), "fn second", None),
            Step::Frame("fn second"),
            k(3, KeyCode::Char('T'), KeyModifiers::NONE),
            Step::FrameWithout("Outline"),
            Step::Click(Duration::from_millis(4), "value_30", None),
            Step::Frame("value_30"),
            k(5, KeyCode::Char('g'), KeyModifiers::NONE),
            k(5, KeyCode::Char('s'), KeyModifiers::NONE),
            Step::Frame("value"),
            k(6, KeyCode::PageDown, KeyModifiers::NONE),
            Step::Frame("value"),
            k(7, KeyCode::PageDown, KeyModifiers::NONE),
            Step::Frame("value"),
            // The header row names the enclosing symbol; a press there lands on it.
            press(8, 4, 0, KeyModifiers::NONE),
            Step::Frame("value"),
            k(9, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    let output = output.borrow();
    assert!(shows(&output, cp[1], "Outline"));
    let (column, _) = cursor_row(&output, cp[2]);
    assert!(column > 30, "{column}");
    assert_eq!(cursor_row(&output, cp[4]).1.trim(), "let value_30 = 30;");
    assert_eq!(rows(&output, cp[7])[0].trim(), "fn sample_function() {");
    assert_eq!(output.frames[cp[8]].cursor, Some((4, 0)));
}

/// Inspection rows whose first cell is an action; row 1's action is a button.
struct Actions;
impl crate::document::actions::ActionProvider for Actions {
    fn button(&self, action: crate::document::actions::ActionId) -> Option<&str> {
        (action.0 == 1).then_some("core/toggle-tree")
    }
    fn prepare(
        &self,
        action: crate::document::actions::ActionId,
        _: &crate::worker::WorkerPermit,
    ) -> Result<crate::document::actions::ActionDocument, String> {
        Ok(crate::document::actions::ActionDocument {
            label: "*detail*".into(),
            projection: Projection::plain(format!("Detail of {}", action.0).into()),
        })
    }
}

#[test]
fn document_prepared_action_clicks() {
    use crate::document::actions::{ActionId, SourceAction};
    use crate::org_node::{OrgBlock, StyledLine};
    if !isolated("document_prepared_action_clicks") {
        return;
    }
    let mut projection = crate::org_node::write_blocks(
        &[OrgBlock::StyledLiteral(
            (0..4)
                .map(|id| StyledLine {
                    text: format!("# action row {id} with prose beside"),
                    faces: Vec::new(),
                    actions: vec![SourceAction {
                        start: 0,
                        end: 1,
                        id: ActionId(id),
                        hover: false,
                    }],
                })
                .collect(),
        )],
        100,
    );
    projection.actions.provider = Some(std::sync::Arc::new(Actions));
    let source = crate::document::OutlineDocument::from_projection(
        &crate::mode::INSPECTION_MODE,
        projection,
    )
    .unwrap();
    let path = std::path::PathBuf::from("*actions*");
    let output = Rc::new(RefCell::new(TestOutput::new()));
    let checkpoints = Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(
        Rc::clone(&output),
        Rc::clone(&checkpoints),
        [
            Step::Frame("action row 0"),
            // An inspection action opens its details beside the rows.
            Step::Click(Duration::from_millis(1), "# action row 2", None),
            Step::Frame("Detail of 2"),
            // Another press in the body closes the explicit preview.
            Step::Click(Duration::from_millis(2), "prose", None),
            Step::FrameWithout("Detail of 2"),
            // A button runs its named command as its key would.
            Step::Click(Duration::from_millis(3), "# action row 1", None),
            Step::Frame("No outline for this file"),
            k(4, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    let _session = tui::key_input::ScriptSession::start(script).unwrap();
    let mut transport = tui::presenter::UiOutput::memory(Rc::clone(&output));
    let mut initialized = initialize_document_script(&source, &path, &mut transport);
    let (result, _) =
        tui::run_initialized_core(&source, None, &mut transport, &mut initialized, false);
    dump(
        "document-actions.txt",
        &output.borrow(),
        &checkpoints.borrow(),
    );
    std::assert_matches!(result.unwrap(), crate::pick::Outcome::Cancelled);
}

type BodyRun = fn(&str, Vec<Step>) -> (Rc<RefCell<TestOutput>>, Vec<usize>);

fn check_body_release(source: bool, width: u16, drag: bool) {
    let (run, initial, column, row) = if source {
        (run_source as BodyRun, "sample_function", 10, 0)
    } else {
        (run_document as BodyRun, "First", 12, 1)
    };
    let release = |at, column, row| {
        Step::Input(
            Duration::from_millis(at),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
        )
    };
    let mut steps = vec![
        Step::Frame(initial),
        Step::Input(Duration::ZERO, Event::Resize(width, 30)),
        Step::Frame(initial),
        press(1, column, row, KeyModifiers::NONE),
        Step::Frame(initial),
    ];
    if drag {
        steps.extend([
            Step::Input(
                Duration::from_millis(2),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: 8,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                }),
            ),
            Step::Frame(initial),
            Step::Input(Duration::from_millis(2), Event::Resize(width, 30)),
            Step::Frame(initial),
            Step::Input(
                Duration::from_millis(3),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: 6,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                }),
            ),
            Step::Frame(initial),
            release(3, 6, 3),
            Step::Frame(initial),
        ]);
    } else {
        steps.extend([release(3, column, row), Step::Frame("Target heading")]);
    }
    steps.push(k(4, KeyCode::Char('-'), KeyModifiers::ALT));
    let (output, cp) = run("release-link.txt", steps);
    let output = output.borrow();
    assert!(!shows(&output, cp[2], "Target heading"));
    if drag {
        assert_eq!(output.frames[*cp.last().unwrap()].cursor, Some((6, 3)));
        assert!(
            output
                .frames
                .iter()
                .all(|frame| !frame.rows.iter().any(|row| row.contains("Target heading")))
        );
    } else {
        assert!(shows(&output, cp[3], "Target heading"));
    }
}
macro_rules! body_release_case {
    ($name:ident, $source:expr, $width:expr, $drag:expr) => {
        #[test]
        fn $name() {
            if !isolated(stringify!($name)) {
                return;
            }
            check_body_release($source, $width, $drag);
        }
    };
}
body_release_case!(body_mouse_release_document_desktop, false, 100, false);
body_release_case!(body_mouse_release_document_phone, false, 54, false);
body_release_case!(body_mouse_release_source_desktop, true, 100, false);
body_release_case!(body_mouse_release_source_phone, true, 54, false);
body_release_case!(body_mouse_drag_link_document_desktop, false, 100, true);
body_release_case!(body_mouse_drag_link_document_phone, false, 54, true);
body_release_case!(body_mouse_drag_link_source_desktop, true, 100, true);
body_release_case!(body_mouse_drag_link_source_phone, true, 54, true);

fn check_stationary_edge(source: bool, width: u16) {
    let (run, initial, vanished) = if source {
        (run_source as BodyRun, "sample_function", "let value_2 =")
    } else {
        (run_document as BodyRun, "First", "Para 2")
    };
    let edge = MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: 6,
        row: 29,
        modifiers: KeyModifiers::NONE,
    };
    run(
        "stationary-edge.txt",
        vec![
            Step::Frame(initial),
            Step::Input(Duration::ZERO, Event::Resize(width, 30)),
            Step::Frame(initial),
            press(1, 6, 1, KeyModifiers::NONE),
            Step::Input(Duration::from_millis(2), Event::Mouse(edge)),
            Step::FrameWithout(vanished),
            Step::Input(
                Duration::from_millis(3),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    ..edge
                }),
            ),
            k(4, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
}
macro_rules! stationary_edge_case {
    ($name:ident, $source:expr, $width:expr) => {
        #[test]
        fn $name() {
            if isolated(stringify!($name)) {
                check_stationary_edge($source, $width);
            }
        }
    };
}
stationary_edge_case!(body_mouse_stationary_edge_document_desktop, false, 100);
stationary_edge_case!(body_mouse_stationary_edge_document_phone, false, 54);
stationary_edge_case!(body_mouse_stationary_edge_source_desktop, true, 100);
stationary_edge_case!(body_mouse_stationary_edge_source_phone, true, 54);

fn release(ms: u64, column: u16, row: u16, modifiers: KeyModifiers) -> Step {
    Step::Input(
        Duration::from_millis(ms),
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column,
            row,
            modifiers,
        }),
    )
}

#[test]
fn review_drag_and_release_run_their_rebound_body_commands() {
    if !isolated("review_drag_and_release_run_their_rebound_body_commands") {
        return;
    }
    let (output, cp) = run_document_configured(
        "rebound-drag.txt",
        vec![
            Step::Frame("First"),
            press(1, 3, 1, KeyModifiers::NONE),
            Step::Input(
                Duration::from_millis(2),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: 6,
                    row: 1,
                    modifiers: KeyModifiers::NONE,
                }),
            ),
            Step::Frame("First"),
            release(3, 6, 1, KeyModifiers::NONE),
            Step::Frame("First"),
            k(4, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
        |runtime| {
            for (key, command) in [
                ("<drag-mouse-1>", tui::ViewCommand::EndOfLine),
                ("<mouse-1>", tui::ViewCommand::BeginningOfLine),
            ] {
                runtime
                    .frame
                    .input
                    .keymap
                    .bind_kbd_in(
                        tui::keymap::Scope::Global,
                        &format!("<body> {key}"),
                        command,
                    )
                    .unwrap();
            }
        },
    );
    let output = output.borrow();
    let (column, row) = cursor_row(&output, cp[1]);
    assert_eq!(
        column,
        row.trim_end().chars().count(),
        "the rebound drag runs end-of-line"
    );
    assert_eq!(
        cursor_row(&output, cp[2]).0,
        2,
        "the rebound release runs beginning-of-line"
    );
}

#[test]
fn review_shift_link_obeys_the_document_link_binding() {
    if !isolated("review_shift_link_obeys_the_document_link_binding") {
        return;
    }
    run_document_configured(
        "shift-link-binding.txt",
        vec![
            Step::Frame("First"),
            press(1, 12, 1, KeyModifiers::SHIFT),
            release(2, 12, 1, KeyModifiers::SHIFT),
            Step::Frame("Target heading"),
            k(3, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
        |runtime| {
            runtime
                .frame
                .input
                .keymap
                .bind_kbd_in(
                    tui::keymap::Scope::Global,
                    "<document-link> S-<down-mouse-1>",
                    tui::ViewCommand::MouseFollowLink,
                )
                .unwrap();
        },
    );
}

#[test]
fn review_key_keeps_unapplied_divider_motion() {
    if !isolated("review_key_keeps_unapplied_divider_motion") {
        return;
    }
    let (output, cp) = run_document_configured(
        "divider-key.txt",
        vec![
            Step::Frame("First"),
            Step::Input(Duration::ZERO, Event::Resize(100, 30)),
            Step::Frame("First"),
            k(1, KeyCode::Char('x'), KeyModifiers::CONTROL),
            k(1, KeyCode::Char('2'), KeyModifiers::NONE),
            Step::Frame("First"),
            press(2, 99, 13, KeyModifiers::NONE),
            Step::Input(
                Duration::from_millis(2),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: 99,
                    row: 16,
                    modifiers: KeyModifiers::NONE,
                }),
            ),
            k(2, KeyCode::Right, KeyModifiers::NONE),
            Step::Frame("First"),
            release(3, 99, 16, KeyModifiers::NONE),
            Step::Frame("First"),
            k(4, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
        |runtime| runtime.frame.display.frame_rate = tui::frame_rate::FrameRate::Fps30,
    );
    let output = output.borrow();
    let row = output.frames[*cp.last().unwrap()]
        .rows
        .iter()
        .position(|row| row.contains("(Org)"))
        .unwrap();
    assert_eq!(
        row, 16,
        "the recorded divider move survives a key before its frame"
    );
}

#[test]
fn review_other_window_link_keeps_an_early_release() {
    if !isolated("review_other_window_link_keeps_an_early_release") {
        return;
    }
    run_document(
        "other-link-early-release.txt",
        vec![
            Step::Frame("First"),
            Step::Input(Duration::ZERO, Event::Resize(100, 30)),
            Step::Frame("First"),
            k(1, KeyCode::Char('x'), KeyModifiers::CONTROL),
            k(1, KeyCode::Char('3'), KeyModifiers::NONE),
            Step::Frame("│"),
            press(2, 63, 1, KeyModifiers::CONTROL),
            release(2, 63, 1, KeyModifiers::CONTROL),
            Step::Frame("Target heading"),
            k(3, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
}

#[test]
fn review_prefix_during_region_drag_keeps_its_timer() {
    if !isolated("review_prefix_during_region_drag_keeps_its_timer") {
        return;
    }
    let (output, checkpoints) = run_document(
        "drag-prefix.txt",
        vec![
            Step::Frame("First"),
            press(1, 3, 1, KeyModifiers::NONE),
            Step::Input(
                Duration::from_millis(2),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: 8,
                    row: 29,
                    modifiers: KeyModifiers::NONE,
                }),
            ),
            Step::Frame("First"),
            k(3, KeyCode::Char('x'), KeyModifiers::CONTROL),
            Step::Frame("PgUp/PgDn page"),
            Step::Input(
                Duration::from_millis(4),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: 18,
                    row: 1,
                    modifiers: KeyModifiers::NONE,
                }),
            ),
            Step::FrameWithout("PgUp/PgDn page"),
            k(4, KeyCode::Char('g'), KeyModifiers::CONTROL),
            k(5, KeyCode::Char('-'), KeyModifiers::ALT),
        ],
    );
    let output = output.borrow();
    assert_eq!(
        output.frames[checkpoints[1]].cursor, output.frames[checkpoints[3]].cursor,
        "C-x canceled capture before the later unpressed motion"
    );
}
