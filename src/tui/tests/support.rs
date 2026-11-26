//! Construction, inspection and worker settlement helpers shared by several suites.

use crate::tui::outline_tree::TreeSearchOwner;

use crate::folds::Folds;
use crate::tui::keymap::Command as ViewCommand;
use crate::tui::{App, Canvas, FileLink, SourceView};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pere_core::mode::MajorMode;
use std::{
    path::Path,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

fn wait_for_open_result(job: &crate::tui::OpenJob) -> Result<crate::tui::Opened, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = job.poll() {
            return result;
        }
        assert!(Instant::now() < deadline, "open job did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub(in crate::tui) fn finish_classified_link_job(
    nav: &mut crate::tui::Navigation,
    messages: &mut crate::tui::MessageLog,
    overlay: &mut crate::tui::Overlay,
    mut job: crate::tui::OpenJob,
    screen: crate::tui::ScreenSize,
) -> Result<crate::tui::Opened, String> {
    loop {
        let opened = match wait_for_open_result(&job)? {
            crate::tui::Opened::LinkResolved(completion) => {
                let destination = crate::tui::link_transaction::admit(nav, messages, *completion)
                    .ok_or_else(|| {
                    nav.app
                        .echo_message
                        .as_deref()
                        .unwrap_or("link rejected")
                        .to_owned()
                })?;
                crate::tui::Opened::LinkDestination(Box::new(destination))
            }
            opened => opened,
        };
        match opened {
            crate::tui::Opened::LinkDestination(destination) => {
                job = crate::tui::finish_link_destination(
                    nav,
                    messages,
                    overlay,
                    &mut None,
                    *destination,
                    screen,
                    None,
                )
                .expect("a classified destination continues to its open result");
                // As the event loop's `finish_open_effects` does.
                job.record_opening(messages);
            }
            opened => return Ok(opened),
        }
    }
}

pub(super) struct ModelineFixture<'a> {
    pub(super) path: &'a str,
}

impl crate::tui::ModelineData for ModelineFixture<'_> {
    fn modeline_path(&self) -> &str {
        self.path
    }

    fn modeline_mode(&self) -> &'static pere_core::mode::MajorMode {
        crate::mode::mode_for(Path::new(self.path))
    }
}

/// A frame of `width` by `height` cells with `rows` as its leading lines.
pub(in crate::tui) fn text_frame(rows: &[&str], width: usize, height: usize) -> Canvas {
    let mut canvas = Canvas::new(width, height);
    for (row, text) in rows.iter().enumerate() {
        canvas.text(row, 0, text, width);
    }
    canvas
}

/// A plain link to `path`: no revision, line, search or column.
pub(in crate::tui) fn file_link(path: impl Into<PathBuf>) -> FileLink {
    FileLink {
        path: path.into(),
        revision: None,
        line: None,
        search: None,
        column: None,
    }
}

/// A view of shared `resource` in `mode`, in a `width` by `height` window.
pub(in crate::tui) fn view_from_resource(
    link: &FileLink,
    mode: &'static MajorMode,
    width: usize,
    height: usize,
    resource: &Arc<crate::resource::ResourceData>,
) -> SourceView {
    SourceView::from_resource(link, mode, width, height, None, resource.clone()).unwrap()
}

/// A view of in-memory `text` (a resource without a revision).
pub(in crate::tui) fn view_from_text(
    link: &FileLink,
    mode: &'static MajorMode,
    text: impl AsRef<[u8]>,
    width: usize,
    height: usize,
) -> SourceView {
    let resource = crate::resource::ResourceData::new(text.as_ref().to_vec(), None);
    view_from_resource(link, mode, width, height, &resource)
}

pub(super) fn app() -> App {
    App::new(
        "* First\nA banana.\n** Child\nA berry.\n* Second\nA banana again.\n",
        Path::new("x.org"),
        80,
        24,
    )
}

/// Run a narrowing command (`z`, `w`, `M-x`) in `app`'s window, as the
/// loop does: through the document window's [`crate::tui::Narrowing`].
pub(super) fn narrowing_command(app: &mut App, command: ViewCommand) {
    let path = Path::new("x.org");
    let startup =
        crate::document::OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", path);
    let shown = std::mem::replace(app, App::new("", path, 80, 24));
    let mut nav = crate::tui::navigation::Navigation::new(shown, None, false, path.to_owned());
    let screen = crate::tui::ScreenSize {
        width: 80,
        height: 24,
    };
    crate::tui::window::synchronize_companion(&mut nav.app);
    if let Some(change) = nav.app.stage_start.take() {
        crate::tui::preparation::stage_planned_view_change(&mut nav, change);
    }
    if let Some(rx) = nav.stage_rx.take() {
        nav.app.adopt_stage(rx.recv().unwrap());
        crate::tui::window::synchronize_companion(&mut nav.app);
    }
    crate::tui::run_narrowing(&mut nav, &startup, None, command, screen);
    *app = nav.app;
}

pub(super) fn plain_rows(app: &App) -> Vec<String> {
    app.rows()
        .iter()
        .map(|line| pere_text::strip_ansi(line))
        .collect()
}

pub(super) fn alt(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::ALT));
}

pub(super) fn outline_offset(app: &App, title: &str) -> usize {
    app.outline
        .iter()
        .find(|item| item.path.ends_with(title))
        .unwrap()
        .offset
}

pub(super) const FOUR_LEVELS_ORG: &str = "* One\none body\n** Two\ntwo body\n*** Three\nthree body\n\
                                   **** Four\nfour body\n* Other\nother body\n";

/// A nested Org outline of `headings` headings whose titles carry TODO
/// keywords, tags, emphasis, verbatim, links, IDs and long wrapping text.
pub(super) fn large_org_outline(headings: usize) -> String {
    let mut source = String::from("#+title: Large outline\nPreamble text.\n");
    for i in 0..headings {
        let level = [1, 2, 3, 3, 2, 3, 4][i % 7];
        let stars = "*".repeat(level);
        let title = match i % 7 {
            0 => format!("TODO Task {i} with *bold* and /italic/"),
            1 => format!("Link [[https://example.com/{i}][label {i}]] here"),
            2 => format!("Code =verbatim {i}= and ~code~ :tag:"),
            3 => format!("DONE Finished {i} :tag:other:"),
            4 => format!("Plain heading {i}"),
            5 => format!("Heading {i} [[file:other.org][file link]] +strike+"),
            _ => format!("Long title {i} with many repeated words that wrap past a phone width"),
        };
        source.push_str(&format!("{stars} {title}\n"));
        if i % 7 == 4 {
            source.push_str(&format!(":PROPERTIES:\n:ID: org:large-{i}\n:END:\n"));
        }
        source.push_str(&format!("Body {i}.\n"));
    }
    source
}

/// Fold some headings of `app` with each fold kind, so tree rows carry
/// every fold marker and folded subtrees leave the projection.
pub(super) fn fold_some_headings(app: &mut App) {
    use crate::folds::Fold;
    let offsets: Vec<(usize, usize)> = app
        .outline
        .iter()
        .filter(|item| !item.preamble)
        .map(|item| (item.offset, item.level))
        .collect();
    for (index, (offset, level)) in offsets.into_iter().enumerate() {
        let fold = match index % 97 {
            0 if level == 1 => Some(Fold::Subtree),
            10 => Some(Fold::Body),
            40 if level == 2 => Some(Fold::Children),
            _ => None,
        };
        if fold.is_some() {
            app.folded.set(offset, fold);
        }
    }
}

/// Land the stage the window waits for, as the event loop does.
pub(super) fn land_stage(nav: &mut crate::tui::navigation::Navigation) {
    let next = nav.stage_rx.take().unwrap().recv().unwrap();
    nav.app.adopt_stage(next);
}

pub(super) fn type_query(nav: &mut crate::tui::navigation::Navigation, query: &str) {
    for character in query.chars() {
        nav.app
            .edit_search(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
    }
}

/// Decode the actual row output with the canvas's shared SGR parser.
pub(in crate::tui) fn decoded_appearance(canvas: &Canvas) -> Canvas {
    let mut decoded = Canvas::new(canvas.width(), canvas.height());
    for row in 0..canvas.height() {
        decoded.text(row, 0, &canvas.row_ansi(row), canvas.width());
    }
    decoded
}

pub(in crate::tui) fn has_background(canvas: &Canvas, color: [u8; 3]) -> bool {
    let decoded = decoded_appearance(canvas);
    (0..decoded.height()).any(|row| {
        decoded
            .row(row)
            .iter()
            .any(|cell| decoded.palette.rgb_of(cell.bg) == Some(color))
    })
}

pub(in crate::tui) fn row_has_rgb_foreground(canvas: &Canvas, row: usize) -> bool {
    let decoded = decoded_appearance(canvas);
    decoded
        .row(row)
        .iter()
        .any(|cell| decoded.palette.rgb_of(cell.fg).is_some())
}

pub(in crate::tui) fn text_has_color(
    canvas: &Canvas,
    text: &str,
    color: [u8; 3],
    foreground: bool,
) -> bool {
    use unicode_width::UnicodeWidthStr;
    let decoded = decoded_appearance(canvas);
    (0..decoded.height()).any(|row| {
        let shown = decoded.row_text(row);
        shown.match_indices(text).any(|(byte, _)| {
            let start = UnicodeWidthStr::width(&shown[..byte]);
            let end = start + UnicodeWidthStr::width(text);
            decoded.row(row).get(start..end).is_some_and(|cells| {
                cells.iter().all(|cell| {
                    decoded
                        .palette
                        .rgb_of(if foreground { cell.fg } else { cell.bg })
                        == Some(color)
                })
            })
        })
    })
}

pub(in crate::tui) fn row_has_other_background(
    canvas: &Canvas,
    row: usize,
    excluded: [u8; 3],
) -> bool {
    let decoded = decoded_appearance(canvas);
    let mut found = false;
    for cell in decoded.row(row) {
        if let Some(color) = decoded.palette.rgb_of(cell.bg) {
            if color == excluded {
                return false;
            }
            found = true;
        }
    }
    found
}

pub(super) fn rgb(canvas: &Canvas, id: u16) -> Option<[u8; 3]> {
    canvas.palette.rgb_of(id)
}

/// The targets of the links and anchors a wide window over `source`
/// draws, unfolded, each once.
pub(super) fn drawn_link_targets(source: &str) -> Vec<String> {
    let mut app = App::new(source, Path::new("links.org"), 200, 30);
    app.folded = Folds::new();
    app.reflow(200, 30);
    let mut links = app.view.links().to_vec();
    links.dedup_by_key(|link| link.drawn);
    links
        .into_iter()
        .map(|link| app.view.drawn_target(link.drawn, &app.source))
        .collect()
}

/// Collect contents-search work and an accept/cancel return projection in model tests.
pub(in crate::tui) fn settle_document_search(app: &mut App) {
    app.wait_for_search_work();
    if let Some(plan) = app.stage_start.take() {
        app.apply_stage_plan(&plan);
        let stage = crate::tui::spawn_view_update(app);
        app.adopt_stage(stage.recv().unwrap());
    }
    app.wait_for_search_work();
}

/// Exercise named Unicode and shifted insertion through a mode's keymap.
pub(in crate::tui) fn named_search_insertion(
    mode: &'static pere_core::mode::MajorMode,
    mut insert: impl FnMut(ViewCommand, KeyEvent) -> bool,
) -> crate::tui::keymap::Keymap {
    use crate::tui::keymap::{Keymap, Mode, Resolution};
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(mode, &[Mode::Minibuffer, Mode::Isearch]);
    for (ch, modifiers) in [
        ('é', KeyModifiers::NONE),
        ('界', KeyModifiers::NONE),
        ('a', KeyModifiers::SHIFT),
        ('1', KeyModifiers::SHIFT),
    ] {
        let key = KeyEvent::new(KeyCode::Char(ch), modifiers);
        let Resolution::Command(command) = map.feed(key) else {
            panic!("insertion must be named");
        };
        assert!(insert(command, key));
    }
    map
}

/// Start and refresh a tree search with point at the query's end.
pub(super) fn start_tree_search(app: &mut App, query: &str) {
    app.set_tree_search(Some(crate::tui::TreeSearch {
        query: query.to_owned(),
        input_cursor: query.len(),
        matches: Vec::new(),
        selected: 0,
        origin_cursor: 0,
        origin_top: 0,
        direction: 1,
    }));
    app.refresh_tree_search();
    app.wait_tree_labels();
}

pub(in crate::tui) struct TestFrame {
    pub(in crate::tui) rows: Vec<String>,
    pub(in crate::tui) size: (usize, usize),
    pub(in crate::tui) cursor: Option<(usize, usize)>,
}

pub(in crate::tui) struct TestOutput {
    pub(in crate::tui) bytes: Vec<u8>,
    pub(in crate::tui) fail_flush: bool,
    pub(in crate::tui) fail_flush_once: bool,
    pub(in crate::tui) fail_at: Option<usize>,
    pub(in crate::tui) fail_persist: bool,
    pub(in crate::tui) region_changed: bool,
    pub(in crate::tui) inline: bool,
    pub(in crate::tui) marks: usize,
    pub(in crate::tui) first_write: Option<Instant>,
    pub(in crate::tui) size: (u16, u16),
    pub(in crate::tui) frames: Vec<TestFrame>,
    pub(in crate::tui) capture_frames: bool,
}

impl TestOutput {
    pub(in crate::tui) fn new() -> Self {
        Self {
            bytes: Vec::new(),
            fail_flush: false,
            fail_flush_once: false,
            fail_at: None,
            fail_persist: false,
            region_changed: false,
            inline: false,
            marks: 0,
            first_write: None,
            size: (100, 30),
            frames: Vec::new(),
            capture_frames: false,
        }
    }
}

impl std::io::Write for TestOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.first_write.get_or_insert_with(Instant::now);
        if let Some(limit) = self.fail_at {
            let count = limit.saturating_sub(self.bytes.len()).min(bytes.len());
            if count == 0 {
                if !self.fail_persist {
                    self.fail_at = None;
                }
                return Err(std::io::Error::other("injected short write"));
            }
            self.bytes.extend_from_slice(&bytes[..count]);
            return Ok(count);
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.fail_flush || std::mem::take(&mut self.fail_flush_once) {
            Err(std::io::Error::other("injected frame flush failure"))
        } else {
            Ok(())
        }
    }
}

impl crate::tui::presenter::FrameOutput for TestOutput {
    fn origin(&self) -> usize {
        0
    }

    fn inline(&self) -> bool {
        self.inline
    }

    fn region_changed(&self) -> bool {
        self.region_changed
    }

    fn mark_presented(&mut self, _cursor: Option<(usize, usize)>) {
        self.marks += 1;
    }
    fn capture_frame(&mut self, canvas: &crate::tui::Canvas) {
        if self.capture_frames {
            self.frames.push(TestFrame {
                rows: canvas.text_rows(),
                size: (canvas.width(), canvas.height()),
                cursor: canvas.cursor(),
            });
        }
    }
}

/// Borrow the supplied owners for tests of generated buffers.
pub(super) fn generated_session<'a>(
    messages: &'a crate::tui::MessageLog,
    keymap: &'a crate::tui::keymap::Keymap,
    mode: &'static pere_core::mode::MajorMode,
    defaults: &'a std::sync::Arc<crate::resource::NavigationContext>,
) -> crate::mode::SessionData<'a> {
    let mut data = crate::mode::SessionData::with_log(messages);
    data.keymap = keymap;
    data.mode = mode;
    data.navigation = Some(defaults);
    data
}

/// Assert the stable admission evidence without collapsing pointer-owner records.
pub(in crate::tui) fn assert_trace_command(
    records: &[crate::event_trace::Record],
    id: crate::event_trace::EventId,
    command: ViewCommand,
) {
    use crate::event_trace::Record;
    let identity = command.identity();
    let commands = records
        .iter()
        .filter(|record| {
            matches!(record,
                Record::Command { context, namespace, mode, name }
                    if context.event_id == id && *namespace == identity.namespace.segments()
                        && *mode == identity.mode.map(|mode| mode.stem()) && *name == identity.short
            )
        })
        .count();
    assert_eq!(commands, 1, "one matching command for {id:?}");
}

pub(in crate::tui) fn assert_trace_resources(
    records: &[crate::event_trace::Record],
    id: crate::event_trace::EventId,
    role: crate::event_trace::ResourceRole,
    expected: &Path,
    count: usize,
) {
    use crate::event_trace::Record;
    let owners: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Resource {
                id: event,
                role: actual,
                original_len,
                bytes,
                truncated,
            } if *event == id && *actual == role => Some((*original_len, *bytes, *truncated)),
            _ => None,
        })
        .collect();
    let bytes = expected.as_os_str().as_encoded_bytes();
    assert_eq!(
        owners.len(),
        count,
        "resource records for {id:?} in {role:?}"
    );
    for (length, actual, truncated) in owners {
        assert_eq!(length, bytes.len() as u64);
        assert_eq!(truncated, bytes.len() > 64);
        assert_eq!(
            &actual[..bytes.len().min(64)],
            &bytes[bytes.len().saturating_sub(64)..]
        );
    }
}

/// Run test `name` of `module` (pass `module_path!()`) alone in a child
/// process with empty config and state directories. Returns whether this
/// process is the child, which runs the body, and the state fixture, which
/// the parent reads for what the child saved after it exits. Extends
/// `crate::test_fixtures::run_isolated`.
#[cfg(not(target_os = "wasi"))]
pub(super) fn isolated(module: &str, name: &str) -> (bool, crate::test_fixtures::FixtureDir) {
    let state =
        crate::test_fixtures::FixtureDir::new(&[("config/empty", b""), ("state/empty", b"")]);
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let child = crate::test_fixtures::run_isolated(&format!("{module}::{name}"), |command| {
        command.env("XDG_CONFIG_HOME", state.path().join("config"));
        command.env("XDG_STATE_HOME", state.path().join("state"));
    });
    (child, state)
}

/// Define one `#[test]` per line, each calling `$case(args..., "test name")`
/// so every case is its own test (and child process, for isolated cases) and
/// names itself. Doc comments and attributes before a line go on its test.
macro_rules! case_tests {
    ($case:ident; $($(#[$meta:meta])* $name:ident($($arg:expr),*);)+) => {$(
        $(#[$meta])*
        #[test]
        fn $name() {
            $case($($arg,)* stringify!($name));
        }
    )+};
}
pub(super) use case_tests;

/// Run every case of an in-process table; a failure names the case.
pub(in crate::tui) fn each_case<T: Copy>(cases: &[(&str, T)], mut run: impl FnMut(&str, T)) {
    for &(name, case) in cases {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(name, case)));
        if let Err(panic) = result {
            let message = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("non-string panic");
            panic!("case {name}: {message}");
        }
    }
}

/// A shared outline with its only target at entry 40.
pub(in crate::tui) fn unique_tree_search_fixture(render: impl Fn(usize, bool) -> String) -> String {
    (0..80).map(|index| render(index, index == 40)).collect()
}

/// Start a tree query through the same keys a user enters.
pub(in crate::tui) fn search_unique_tree_target(mut send: impl FnMut(KeyEvent)) {
    send(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    for ch in "unique_target".chars() {
        send(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
}
