use super::*;
use crate::session_result::{Format, ResultFile, decode};
use crate::tui::frame_state::{Fixture, SessionRuntime, Turn, session, show};
use crate::tui::selection::Captured;
use std::time::Instant;

/// A session on `a.org` that writes its result to `result` in `format`.
fn result_session(fixture: &Fixture, format: Format) -> (SessionRuntime, PathBuf) {
    let mut runtime = session(fixture, 100);
    let result = fixture.path("result");
    std::fs::write(&result, b"older").unwrap();
    runtime.result_file = Some(ResultFile::open(result.clone(), format).unwrap());
    assert_eq!(std::fs::read(&result).unwrap(), b"", "truncated at startup");
    (runtime, result)
}

fn exit(runtime: &mut SessionRuntime, intent: ExitIntent) -> Turn {
    runtime.request_user_quit(intent, Instant::now())
}

fn echo(runtime: &SessionRuntime) -> String {
    runtime
        .navigation
        .app
        .echo_message
        .as_deref()
        .unwrap_or_default()
        .to_owned()
}

/// `x q` writes the header, `quit`, the buffer file's directory and the
/// selections in order, located positions with their line and column.
#[test]
fn quit_writes_the_directory_and_selections() {
    for format in [Format::Nul, Format::Jsonl] {
        let fixture = Fixture::new("session-result-quit");
        let (mut runtime, result) = result_session(&fixture, format);
        crate::tui::selectable::run(&mut runtime);
        let directory = fixture.path("sub");
        std::fs::create_dir(&directory).unwrap();
        let candidate = crate::directory::directory_candidate_for(directory.clone(), "sub".into());
        runtime
            .navigation
            .selections
            .collect(candidate, Captured::bare())
            .unwrap();
        assert!(matches!(
            exit(&mut runtime, ExitIntent::Quit),
            Turn::Exit(_)
        ));
        let written = decode(&std::fs::read(&result).unwrap(), format).unwrap();
        assert_eq!(written.intent, Intent::Quit);
        assert_eq!(written.cwd.as_deref(), Some(fixture.path("").as_path()));
        let [location, Selection::Directory(selected)] = written.selections.as_slice() else {
            panic!("two selections: {:?}", written.selections);
        };
        assert_eq!(selected, &directory);
        let Selection::Location {
            path,
            line,
            column,
            stale,
            ..
        } = location
        else {
            panic!("a location: {location:?}");
        };
        assert_eq!(path, &fixture.path("a.org"));
        assert!(*line >= 1 && *column >= 1);
        assert!(!stale);
        assert_eq!(written.dropped, 0);
    }
}

/// With nothing selected, `Q` writes the header, `intent cd`, the
/// directory and the buffer's file as the one selection, never point's
/// position.
#[test]
fn cd_with_no_selections() {
    let fixture = Fixture::new("session-result-cd");
    let (mut runtime, result) = result_session(&fixture, Format::Nul);
    assert!(matches!(exit(&mut runtime, ExitIntent::Cd), Turn::Exit(_)));
    let mut expected = b"peregrine-result\t1\0intent\tcd\0cwd\t".to_vec();
    let root = fixture.path("a.org").parent().unwrap().to_owned();
    expected.extend_from_slice(root.as_os_str().as_encoded_bytes());
    expected.extend_from_slice(b"\0file\t");
    expected.extend_from_slice(fixture.path("a.org").as_os_str().as_encoded_bytes());
    expected.push(0);
    assert_eq!(std::fs::read(&result).unwrap(), expected);
}

/// Every accepting exit from a buffer showing a file (`x q`, `M--`, `q` on
/// the last buffer and `Q`, `M-q`) with nothing selected returns that file
/// as the one selection, in a document and in a source view; any selection
/// turns this off, and a cancel adds nothing.
#[test]
fn accepting_exits_from_a_file_buffer_return_its_file() {
    for (exit_intent, intent) in [
        (ExitIntent::Quit, Intent::Quit),
        (ExitIntent::Cd, Intent::Cd),
    ] {
        for source in [false, true] {
            let fixture = Fixture::new("session-result-file");
            let (mut runtime, result) = result_session(&fixture, Format::Nul);
            let file = if source {
                let file_result = runtime.result_file.take();
                runtime = crate::tui::frame_state::rust_session(&fixture, 100);
                runtime.result_file = file_result;
                assert!(runtime.navigation.source_view.is_some());
                fixture.path("arrows.rs")
            } else {
                fixture.path("a.org")
            };
            assert!(matches!(exit(&mut runtime, exit_intent), Turn::Exit(_)));
            let written = decode(&std::fs::read(&result).unwrap(), Format::Nul).unwrap();
            assert_eq!(written.intent, intent);
            assert_eq!(written.selections, [Selection::File(file)], "{intent:?}");
            assert_eq!(written.dropped, 0);
        }
    }
    let fixture = Fixture::new("session-result-file-selected");
    let (mut runtime, result) = result_session(&fixture, Format::Nul);
    let directory = fixture.path("sub");
    std::fs::create_dir(&directory).unwrap();
    runtime
        .navigation
        .selections
        .collect(
            crate::directory::directory_candidate_for(directory.clone(), "sub".into()),
            Captured::bare(),
        )
        .unwrap();
    assert!(matches!(exit(&mut runtime, ExitIntent::Cd), Turn::Exit(_)));
    let written = decode(&std::fs::read(&result).unwrap(), Format::Nul).unwrap();
    assert_eq!(written.selections, [Selection::Directory(directory)]);

    let fixture = Fixture::new("session-result-file-cancel");
    let (mut runtime, result) = result_session(&fixture, Format::Nul);
    assert!(matches!(
        exit(&mut runtime, ExitIntent::Cancel),
        Turn::Exit(_)
    ));
    assert_eq!(
        std::fs::read(&result).unwrap(),
        b"peregrine-result\t1\0intent\tcancel\0"
    );
}

/// A buffer without a physical, unrevised file offers nothing to an
/// accepting exit: a pinned revision, a special buffer such as `*log*`,
/// text without a file stamp (what standard input gives) and a file that is
/// gone, which counts as nothing selected rather than as dropped.
#[test]
fn buffers_without_an_unrevised_file_add_nothing() {
    use crate::document::mode::ORG_MODE;
    use crate::mode::LOG_MODE;
    let fixture = Fixture::new("session-result-refusals");
    let path = fixture.path("a.org");
    let text = std::fs::read(&path).unwrap();
    let app = |resource| {
        let document =
            crate::document::OutlineDocument::from_resource(&ORG_MODE, resource, &path).unwrap();
        crate::tui::App::from_test_document(&document, &path, 100, 30)
    };
    let stamped = |revision: Option<&str>| {
        crate::resource::ResourceData::from_file(text.clone(), revision.map(str::to_owned), &path)
    };
    // The implicit target as the result carries it, checked on disk.
    let implicit_target = |view: &crate::tui::App, visit, mode| {
        implicit_target(view, visit, mode)
            .and_then(|(candidate, line_column)| selection(&candidate.target, line_column))
    };
    let plain = app(stamped(None));
    assert_eq!(
        implicit_target(&plain, (&path, None), &ORG_MODE),
        Some(Selection::File(path.clone()))
    );
    let pinned = app(stamped(Some("HEAD")));
    assert_eq!(
        implicit_target(&pinned, (&path, Some("HEAD")), &ORG_MODE),
        None
    );
    assert_eq!(implicit_target(&plain, (&path, None), &LOG_MODE), None);
    let unstamped = app(crate::resource::ResourceData::new(text.clone(), None));
    assert_eq!(implicit_target(&unstamped, (&path, None), &ORG_MODE), None);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(implicit_target(&plain, (&path, None), &ORG_MODE), None);
}

/// A cancel writes only the header and its intent, whatever is selected.
#[test]
fn cancel_writes_only_its_intent() {
    let fixture = Fixture::new("session-result-cancel");
    let (mut runtime, result) = result_session(&fixture, Format::Nul);
    crate::tui::selectable::run(&mut runtime);
    assert_eq!(runtime.navigation.selections.len(), 1);
    assert!(matches!(
        exit(&mut runtime, ExitIntent::Cancel),
        Turn::Exit(_)
    ));
    assert_eq!(
        std::fs::read(&result).unwrap(),
        b"peregrine-result\t1\0intent\tcancel\0"
    );
}

/// Selections never block an exit: a changed file's position is written
/// stale with its selected coordinates, and a vanished target is dropped
/// and counted.
#[test]
fn changed_and_vanished_selections() {
    let fixture = Fixture::new("session-result-stale");
    let (mut runtime, result) = result_session(&fixture, Format::Nul);
    crate::tui::selectable::run(&mut runtime);
    show(&mut runtime, &fixture, "b.org");
    crate::tui::selectable::run(&mut runtime);
    let gone = fixture.path("gone.txt");
    std::fs::write(&gone, "x").unwrap();
    runtime
        .navigation
        .selections
        .collect(
            crate::directory::candidate_for(gone.clone(), None, "gone".into()),
            Captured::bare(),
        )
        .unwrap();
    let selected = match &runtime.navigation.selections.details()[0]
        .captured
        .line_column
    {
        Some(line_column) => *line_column,
        None => panic!("a buffer position keeps its line and column"),
    };
    std::fs::write(fixture.path("a.org"), "* Changed\nmore text than before\n").unwrap();
    std::fs::remove_file(fixture.path("b.org")).unwrap();
    std::fs::remove_file(&gone).unwrap();
    assert!(matches!(
        exit(&mut runtime, ExitIntent::Quit),
        Turn::Exit(_)
    ));
    let written = decode(&std::fs::read(&result).unwrap(), Format::Nul).unwrap();
    let [
        Selection::Location {
            line,
            column,
            stale,
            ..
        },
    ] = written.selections.as_slice()
    else {
        panic!("one stale location: {:?}", written.selections);
    };
    assert!(*stale);
    assert_eq!((*line, *column), selected);
    assert_eq!(written.dropped, 2);
}

/// `Q` refuses a directory that is gone and keeps the session open; an
/// ordinary exit leaves the directory out instead.
#[test]
fn a_vanished_directory_blocks_only_a_cd() {
    let fixture = Fixture::new("session-result-gone");
    let (mut runtime, result) = result_session(&fixture, Format::Nul);
    runtime.navigation.primary.current_path = fixture.path("removed/a.org");
    assert!(matches!(exit(&mut runtime, ExitIntent::Cd), Turn::Redraw));
    assert!(
        echo(&runtime).contains("not a directory"),
        "{}",
        echo(&runtime)
    );
    assert_eq!(std::fs::read(&result).unwrap(), b"");
    assert!(matches!(
        exit(&mut runtime, ExitIntent::Quit),
        Turn::Exit(_)
    ));
    assert_eq!(
        std::fs::read(&result).unwrap(),
        b"peregrine-result\t1\0intent\tquit\0"
    );
}

/// A failed write keeps the session open with the error in the echo area;
/// a cancel still exits, since its caller uses nothing.
#[test]
fn a_failed_write_keeps_the_session_open() {
    let fixture = Fixture::new("session-result-write");
    let mut runtime = session(&fixture, 100);
    let directory = fixture.path("results");
    std::fs::create_dir(&directory).unwrap();
    runtime.result_file = Some(ResultFile::open(directory.join("result"), Format::Nul).unwrap());
    std::fs::remove_dir(&directory).unwrap();
    assert!(matches!(exit(&mut runtime, ExitIntent::Quit), Turn::Redraw));
    assert!(
        echo(&runtime).starts_with("Could not write the session result"),
        "{}",
        echo(&runtime)
    );
    assert!(matches!(
        exit(&mut runtime, ExitIntent::Cancel),
        Turn::Exit(_)
    ));
}

/// The session directory: a listing's root, else the buffer file's
/// directory, else where the session started.
#[test]
fn session_directory_follows_the_buffer() {
    let fixture = Fixture::new("session-result-directory");
    let mut runtime = session(&fixture, 100);
    let start = Path::new("/start");
    assert_eq!(
        session_directory(&runtime.navigation, start),
        fixture.path("")
    );
    runtime.navigation.primary.current_path = PathBuf::from("relative/a.org");
    assert_eq!(
        session_directory(&runtime.navigation, start),
        Path::new("/start/relative")
    );
}
