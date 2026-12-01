//! `*selections*` through the executor: `M-x selections` shows the
//! session's selections with a preview of the row point is on, `RET`
//! visits, `DEL` and `C-k` remove, and `-` and `+` reorder that row.

use super::{Locals, echo, named};
use crate::tui::frame_state::{Fixture, SessionRuntime, session, show};
use crate::tui::input_orchestration::activate_key_modes;
use crate::tui::keymap::Command;
use crate::tui::selection::Captured;

/// The generated text on screen.
fn shown_text(runtime: &SessionRuntime) -> String {
    let text: &str = runtime.navigation.app.buffer.prepared_document();
    text.to_owned()
}

/// Make the shown `*selections*` again from the current selections, as
/// the event loop does when their revision changes.
fn refresh(runtime: &mut SessionRuntime) {
    let (session, navigation, _, _) = runtime.session_data();
    assert!(navigation.refresh_generated(&session));
    navigation.finish_generated_for_test(100, 30);
}

/// Put point on the line of the generated text that contains `needle`.
fn point_on(runtime: &mut SessionRuntime, needle: &str) {
    let line = shown_text(runtime)
        .lines()
        .position(|line| line.contains(needle))
        .expect("a row shows the needle")
        + 1;
    let app = &mut runtime.navigation.app;
    let row = (0..app.view.source_lines.len())
        .find(|row| {
            app.mark_at(*row, 0)
                .is_some_and(|mark| mark.source_line == line)
        })
        .expect("a rendered row shows the line");
    app.set_point_row(row);
}

fn open_selections(fixture: &Fixture) -> (SessionRuntime, Locals) {
    let mut runtime = session(fixture, 100);
    let mut locals = Locals::new(&runtime);
    locals
        .run(&mut runtime, Command::SelectionDwim, named())
        .unwrap();
    show(&mut runtime, fixture, "b.org");
    locals
        .run(&mut runtime, Command::SelectionDwim, named())
        .unwrap();
    let directory = fixture.path("");
    runtime
        .navigation
        .selections
        .collect(
            crate::directory::directory_candidate_for(directory, String::new()),
            Captured::bare(),
        )
        .unwrap();
    locals
        .run(&mut runtime, Command::ShowSelections, named())
        .unwrap();
    runtime.navigation.finish_generated_for_test(100, 30);
    (runtime, locals)
}

#[test]
fn the_selections_buffer_lists_visits_and_removes() {
    let fixture = Fixture::new("executor-selections");
    let (mut runtime, mut locals) = open_selections(&fixture);
    assert_eq!(
        runtime.navigation.current_path,
        std::path::Path::new(crate::mode::SELECTIONS_PATH)
    );
    let text = shown_text(&runtime);
    let a = text.find("pos  a.org:1:1").expect("a.org's position");
    let b = text.find("pos  b.org:1:1").expect("b.org's position");
    let directory = text.find("dir  ./").expect("the directory");
    assert!(a < b && b < directory, "{text}");

    // Selecting in *selections* refuses: it has no file.
    locals
        .run(&mut runtime, Command::SelectionDwim, named())
        .unwrap();
    assert_eq!(runtime.navigation.selections.len(), 3);

    point_on(&mut runtime, "b.org:1:1");
    locals
        .run(&mut runtime, Command::SelectionsRemove, named())
        .unwrap();
    assert_eq!(runtime.navigation.selections.len(), 2);
    let echoed = echo(&runtime).unwrap();
    assert!(echoed.starts_with("Unselected"), "{echoed}");
    // A position's echo names its line and column.
    assert!(echoed.contains("b.org:1:1 (2 selected)"), "{echoed}");
    refresh(&mut runtime);
    let text = shown_text(&runtime);
    assert!(!text.contains("b.org"), "{text}");
    assert!(text.contains("a.org:1:1"), "{text}");

    point_on(&mut runtime, "dir  ./");
    locals
        .run(&mut runtime, Command::SelectionsVisit, named())
        .unwrap();
    assert!(
        locals.pending_entries.is_some(),
        "a directory opens its listing"
    );

    point_on(&mut runtime, "a.org:1:1");
    locals
        .run(&mut runtime, Command::SelectionsVisit, named())
        .unwrap();
    assert!(
        runtime.navigation.pending_source_open.is_some(),
        "a position opens its file"
    );
}

/// The text of the line point is on in the shown generated text.
fn point_line(runtime: &SessionRuntime) -> String {
    let text = shown_text(runtime);
    let byte = runtime.navigation.app.exact_point().unwrap().byte();
    let start = text[..byte].rfind('\n').map_or(0, |at| at + 1);
    let end = text[byte..].find('\n').map_or(text.len(), |at| byte + at);
    text[start..end].to_owned()
}

/// The selections' file names in the session's order; `.` for the
/// directory.
fn order(runtime: &SessionRuntime) -> Vec<String> {
    runtime
        .navigation
        .selections
        .members()
        .iter()
        .map(|member| match member.target {
            crate::selection::Target::Directory(_) => ".".to_owned(),
            _ => member
                .target
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        })
        .collect()
}

/// `DEL`, `-` and `+` are bound in `*selections*`'s own map to removing
/// and moving the row's selection, as `x p` is to the link preview.
#[test]
fn the_selections_keys_are_bound_in_its_mode_map() {
    use crate::tui::keymap::Resolution;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let fixture = Fixture::new("executor-selections-bindings");
    let (mut runtime, _locals) = open_selections(&fixture);
    let mut press = |code: KeyCode| {
        let maps = &mut runtime.frame.input;
        activate_key_modes(&runtime.navigation, &maps.overlay, &mut maps.keymap);
        runtime
            .frame
            .input
            .keymap
            .feed(KeyEvent::new(code, KeyModifiers::NONE))
    };
    assert_eq!(
        press(KeyCode::Backspace),
        Resolution::Command(Command::SelectionsRemove)
    );
    assert_eq!(
        press(KeyCode::Char('-')),
        Resolution::Command(Command::SelectionsMoveUp)
    );
    assert_eq!(
        press(KeyCode::Char('+')),
        Resolution::Command(Command::SelectionsMoveDown)
    );
}

/// `-` and `+` move the row's selection one place in the session's order,
/// the order written on exit, and point follows it into the new text; at
/// either end they change nothing and say so.
#[test]
fn minus_and_plus_reorder_selections_and_point_follows() {
    let fixture = Fixture::new("executor-selections-move");
    let (mut runtime, mut locals) = open_selections(&fixture);
    assert_eq!(order(&runtime), ["a.org", "b.org", "."]);

    point_on(&mut runtime, "b.org:1:1");
    locals
        .run(&mut runtime, Command::SelectionsMoveUp, named())
        .unwrap();
    assert_eq!(order(&runtime), ["b.org", "a.org", "."]);
    refresh(&mut runtime);
    let text = shown_text(&runtime);
    assert!(
        text.find("b.org:1:1").unwrap() < text.find("a.org:1:1").unwrap(),
        "{text}"
    );
    assert!(point_line(&runtime).contains("b.org:1:1"), "{text}");

    // Already first: nothing moves, the echo says so.
    let revision = runtime.navigation.selections.revision();
    locals
        .run(&mut runtime, Command::SelectionsMoveUp, named())
        .unwrap();
    assert_eq!(
        echo(&runtime).as_deref(),
        Some("Already the first selection")
    );
    assert_eq!(runtime.navigation.selections.revision(), revision);

    // `+` twice takes it to the end, point still on it.
    for expected in [["a.org", "b.org", "."], ["a.org", ".", "b.org"]] {
        locals
            .run(&mut runtime, Command::SelectionsMoveDown, named())
            .unwrap();
        assert_eq!(order(&runtime), expected);
        refresh(&mut runtime);
        assert!(point_line(&runtime).contains("b.org:1:1"));
    }
    locals
        .run(&mut runtime, Command::SelectionsMoveDown, named())
        .unwrap();
    assert_eq!(
        echo(&runtime).as_deref(),
        Some("Already the last selection")
    );
    assert_eq!(order(&runtime), ["a.org", ".", "b.org"]);
}

/// A second `-` or `+` pressed while the text for the first is still being
/// made acts on the same selection, and point ends on it in the last text.
#[test]
fn a_reorder_while_the_text_is_made_still_lands_point_on_it() {
    let fixture = Fixture::new("executor-selections-move-fast");
    let (mut runtime, mut locals) = open_selections(&fixture);
    point_on(&mut runtime, "a.org:1:1");
    locals
        .run(&mut runtime, Command::SelectionsMoveDown, named())
        .unwrap();
    let (session, navigation, _, _) = runtime.session_data();
    assert!(navigation.refresh_generated(&session));
    locals
        .run(&mut runtime, Command::SelectionsMoveDown, named())
        .unwrap();
    assert_eq!(order(&runtime), ["b.org", ".", "a.org"]);
    runtime.navigation.finish_generated_for_test(100, 30);
    loop {
        let (session, navigation, _, _) = runtime.session_data();
        if !navigation.refresh_generated(&session) {
            break;
        }
        navigation.finish_generated_for_test(100, 30);
    }
    let text = shown_text(&runtime);
    assert!(
        text.find("dir  ./").unwrap() < text.find("a.org:1:1").unwrap(),
        "{text}"
    );
    assert!(point_line(&runtime).contains("a.org:1:1"), "{text}");
}

/// `*selections*` opens with the link preview on, showing the row at
/// point: a position previews its file at its line, a directory the
/// directory. `x p` turns it off and on, and a new text after a removal
/// keeps the window's choice.
#[test]
fn the_selections_preview_is_on_by_default_and_follows_point() {
    use crate::tui::buffer::LineLinks as _;
    let fixture = Fixture::new("executor-selections-preview");
    let (mut runtime, mut locals) = open_selections(&fixture);
    assert!(
        runtime.navigation.app.link_preview.is_some(),
        "on when shown"
    );

    point_on(&mut runtime, "a.org:1:1");
    let link = runtime.navigation.app.preview_link(false).unwrap();
    let a = fixture.path("a.org");
    assert_eq!(link.target, format!("file:{}::line:1", a.display()));
    point_on(&mut runtime, "dir  ./");
    let link = runtime.navigation.app.preview_link(false).unwrap();
    let directory = runtime.navigation.selections.members()[2].target.path();
    assert_eq!(link.target, format!("file:{}", directory.display()));

    locals
        .run(&mut runtime, Command::OrgLinkPreviewMode, named())
        .unwrap();
    assert!(runtime.navigation.app.link_preview.is_none(), "x p: off");
    point_on(&mut runtime, "b.org:1:1");
    locals
        .run(&mut runtime, Command::SelectionsRemove, named())
        .unwrap();
    refresh(&mut runtime);
    assert!(
        runtime.navigation.app.link_preview.is_none(),
        "a new text keeps it off"
    );
    locals
        .run(&mut runtime, Command::OrgLinkPreviewMode, named())
        .unwrap();
    assert!(runtime.navigation.app.link_preview.is_some(), "x p: on");
}

/// `TAB` in the zoxide menu (`M-z`) runs `core/selection-dwim` on the menu's
/// focused directory through the shared listing selection: the directory
/// joins the session's selections and the menu's listing marks it, as the
/// `x d` listing would; a selection made elsewhere shows on the menu's next
/// poll, and `TAB` on a selected row removes it.
#[test]
fn the_zoxide_menu_selects_its_focused_directory() {
    use crate::selection::Target;
    use crate::tui::overlay::{Overlay, poll_hosted_selections};
    let fixture = Fixture::new("executor-selections-zoxide");
    for name in ["one", "two"] {
        std::fs::create_dir(fixture.path(name)).unwrap();
    }
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    let menu = crate::tui::zoxide::tests::settled_menu(&fixture.path(""), &["one", "two"]);
    runtime.frame.input.overlay = Overlay::Zoxide(menu);
    let entries = |runtime: &mut SessionRuntime| {
        runtime
            .frame
            .input
            .overlay
            .entry_host_mut()
            .unwrap()
            .entries_mut()
            .modeline_details()
            .to_owned()
    };
    let focused = |runtime: &mut SessionRuntime| {
        let host = runtime.frame.input.overlay.entry_host_mut().unwrap();
        host.entries_mut().selected_target().unwrap().0.clone()
    };
    let first = focused(&mut runtime);
    locals
        .run(&mut runtime, Command::SelectionDwim, named())
        .unwrap();
    assert!(
        matches!(runtime.frame.input.overlay, Overlay::Zoxide(_)),
        "the menu stays open"
    );
    let members = runtime.navigation.selections.members();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].target, Target::Directory(first.clone()));
    assert!(
        entries(&mut runtime).starts_with("1 selected"),
        "{}",
        entries(&mut runtime)
    );

    // A selection made outside the menu marks its row on the next poll.
    let two = fixture.path("two");
    runtime
        .navigation
        .selections
        .collect(
            crate::directory::directory_candidate_for(two, "two".into()),
            Captured::bare(),
        )
        .unwrap();
    assert!(poll_hosted_selections(&mut runtime));
    assert!(!poll_hosted_selections(&mut runtime), "warm poll");
    assert!(
        entries(&mut runtime).starts_with("2 selected"),
        "{}",
        entries(&mut runtime)
    );

    // `TAB` on a selected row unselects it.
    for _ in 0..10 {
        if focused(&mut runtime) == first {
            break;
        }
        locals
            .run(&mut runtime, Command::MenuPrevious, named())
            .unwrap();
    }
    assert_eq!(focused(&mut runtime), first);
    locals
        .run(&mut runtime, Command::SelectionDwim, named())
        .unwrap();
    assert_eq!(runtime.navigation.selections.len(), 1);
}

/// While the selections are unchanged, gathering the session's data for
/// the shown `*selections*` and checking whether it must be made again
/// allocates nothing: the loop does this on every pass.
#[test]
fn an_unchanged_selections_buffer_costs_no_allocation_per_pass() {
    let fixture = Fixture::new("executor-selections-alloc");
    let (mut runtime, _locals) = open_selections(&fixture);
    let (session, navigation, _, _) = runtime.session_data();
    assert!(!navigation.refresh_generated(&session));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            let (session, navigation, _, _) = runtime.session_data();
            assert!(!navigation.refresh_generated(&session));
        }
    });
    assert_eq!(allocations, 0);
}

/// Every binding that ends the session goes through the one shared exit
/// (`SessionRuntime::request_user_quit`): with the same selections, `x q`
/// and `M--` (`core/exit`), `q` on the final buffer (`core/kill-buffer`),
/// `Q` and the listing's `M-q` (`core/session-exit-cd`) write the same
/// records, differing only by intent, and `C-M-g` (`core/exit-quietly`)
/// writes its cancel. `q` with buffers left writes nothing.
#[test]
fn every_exit_binding_writes_the_same_result() {
    use crate::session_result::{Format, Intent, ResultFile, Selection, SessionResult, decode};
    let run_exit = |command: Command, buffers: usize| -> Option<SessionResult> {
        let fixture = Fixture::new("executor-selections-exit");
        let mut runtime = session(&fixture, 100);
        let mut locals = Locals::new(&runtime);
        runtime
            .navigation
            .selections
            .collect(
                crate::directory::candidate_for(fixture.path("b.org"), None, String::new()),
                Captured::bare(),
            )
            .unwrap();
        locals
            .run(&mut runtime, Command::SelectionDwim, named())
            .unwrap();
        for _ in 1..buffers {
            show(&mut runtime, &fixture, "b.org");
        }
        let result = fixture.path("result");
        std::fs::write(&result, b"older").unwrap();
        runtime.result_file = Some(ResultFile::open(result.clone(), Format::Nul).unwrap());
        let turn = locals.run(&mut runtime, command, named()).unwrap();
        if buffers > 1 {
            // `q` with buffers left only closes this one: no exit, no result.
            assert!(!matches!(
                turn,
                Some(crate::tui::frame_state::Turn::Exit(_))
            ));
            assert_eq!(std::fs::read(&result).unwrap(), b"", "{command:?}");
            return None;
        }
        assert!(
            matches!(turn, Some(crate::tui::frame_state::Turn::Exit(_))),
            "{command:?} ends the session"
        );
        let mut written = decode(&std::fs::read(&result).unwrap(), Format::Nul).unwrap();
        // The selections are absolute paths in the fixture; compare by name.
        for selection in &mut written.selections {
            if let Selection::File(path) | Selection::Location { path, .. } = selection {
                *path = path.file_name().unwrap().into();
            }
        }
        written.cwd = written.cwd.map(|_| "cwd".into());
        Some(written)
    };
    let quit = run_exit(Command::Quit, 1).unwrap();
    assert_eq!(quit.intent, Intent::Quit);
    assert_eq!(quit.cwd.as_deref(), Some(std::path::Path::new("cwd")));
    assert!(
        matches!(
            quit.selections.as_slice(),
            [Selection::File(file), Selection::Location { path, .. }]
                if file.as_os_str() == "b.org" && path.as_os_str() == "a.org"
        ),
        "{:?}",
        quit.selections
    );
    // `M-q` in a file buffer is `core/session-exit-cd`, as `Q` is.
    let meta_q = {
        let fixture = Fixture::new("executor-selections-keys");
        let mut runtime = session(&fixture, 100);
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('q'),
            crossterm::event::KeyModifiers::ALT,
        );
        match runtime.frame.input.keymap.feed(key) {
            crate::tui::keymap::Resolution::Command(command) => command,
            other => panic!("M-q resolves to a command, not {other:?}"),
        }
    };
    for (command, intent) in [
        (Command::KillBuffer, Intent::Quit),
        (Command::SessionExitCd, Intent::Cd),
        (meta_q, Intent::Cd),
    ] {
        assert_eq!(
            run_exit(command, 1),
            Some(SessionResult {
                intent,
                ..quit.clone()
            }),
            "{command:?}"
        );
    }
    assert_eq!(run_exit(Command::KillBuffer, 2), None);
    assert_eq!(
        run_exit(Command::QuitQuietly, 1),
        Some(SessionResult::cancel())
    );
}

#[test]
fn copy_row_sends_exact_text_and_exit_does_not_copy() {
    let fixture = Fixture::new("executor-selections-copy");
    let (mut runtime, mut locals) = open_selections(&fixture);
    std::sync::Arc::make_mut(&mut runtime.navigation_defaults).directory = fixture.path("");
    point_on(&mut runtime, "b.org:1:1");
    locals
        .run(&mut runtime, Command::SelectionsCopy, named())
        .unwrap();
    assert_eq!(
        locals.captured_output.borrow().bytes,
        crate::tui::presenter::clipboard_sequence("b.org:1:1").unwrap()
    );
    assert_eq!(echo(&runtime).as_deref(), Some("Copied: b.org:1:1"));
    let before = locals.captured_output.borrow().bytes.clone();
    locals.run(&mut runtime, Command::Quit, named()).unwrap();
    assert_eq!(locals.captured_output.borrow().bytes, before);
}

#[test]
fn copy_all_sends_ordered_text_and_echo() {
    let fixture = Fixture::new("executor-selections-copy-all");
    let (mut runtime, mut locals) = open_selections(&fixture);
    std::sync::Arc::make_mut(&mut runtime.navigation_defaults).directory = fixture.path("");
    let file = runtime.navigation.selections.members()[0].containing_file();
    runtime
        .navigation
        .selections
        .collect(file, Captured::bare())
        .unwrap();
    let text = format!(
        "a.org:1:1\nb.org:1:1\n{}\na.org",
        fixture.path("").display()
    );
    locals
        .run(&mut runtime, Command::SelectionsCopyAll, named())
        .unwrap();
    assert_eq!(
        locals.captured_output.borrow().bytes,
        crate::tui::presenter::clipboard_sequence(&text).unwrap()
    );
    assert_eq!(
        echo(&runtime),
        Some(format!("Copied: {}", pere_text::sanitize_label(&text)))
    );
}

#[test]
fn copy_empty_refuses_without_clipboard_write() {
    let fixture = Fixture::new("executor-selections-copy-empty");
    let mut runtime = session(&fixture, 100);
    let mut locals = Locals::new(&runtime);
    locals
        .run(&mut runtime, Command::ShowSelections, named())
        .unwrap();
    runtime.navigation.finish_generated_for_test(100, 30);
    locals
        .run(&mut runtime, Command::SelectionsCopy, named())
        .unwrap();
    assert_eq!(echo(&runtime).as_deref(), Some("No selection on this line"));
    locals
        .run(&mut runtime, Command::SelectionsCopyAll, named())
        .unwrap();
    assert_eq!(echo(&runtime).as_deref(), Some("No selections"));
    assert!(locals.captured_output.borrow().bytes.is_empty());
}
