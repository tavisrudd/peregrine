//! `*selections*` through the executor: `M-x selections` shows the
//! session's selections, `RET` visits and `C-k` removes the row point is on.

use super::{Locals, echo, named};
use crate::tui::frame_state::{Fixture, SessionRuntime, session, show};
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
