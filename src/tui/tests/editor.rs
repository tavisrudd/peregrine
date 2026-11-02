//! Click-to-source editor coordinates.

use super::support::app;
use crate::tui::App;
use std::path::Path;

#[test]
fn editor_location_uses_clicked_source_column() {
    let mut view = app();
    let row = view
        .view
        .source_lines
        .iter()
        .position(|line| *line == Some(2))
        .unwrap();
    view.set_point_row(row);
    let text = &view.plain_rows()[row];
    let clicked = text.find("banana").unwrap() + 3;
    view.set_editor_column_from_click(row, clicked);
    assert_eq!(view.current_mark().unwrap().source_line, 2);
    assert_eq!(view.editor_position(2), (2, 6));
}

#[test]
fn editor_location_on_a_reflowed_row_names_the_clicked_source_line() {
    let source = "* Notes\nalpha beta\ngamma delta\nepsilon zeta\n";
    let mut view = App::new(source, Path::new("x.org"), 80, 24);
    // The three body lines reflow into one row.
    let row = view
        .plain_rows()
        .iter()
        .position(|line| line.contains("alpha beta gamma"))
        .unwrap();
    view.set_point_row(row);
    let mark_line = view.current_mark().unwrap().source_line;
    assert_eq!(mark_line, 2);
    let text = view.plain_rows()[row].clone();
    let clicked = text.find("delta").unwrap() + 2;
    view.set_editor_column_from_click(row, clicked);
    assert_eq!(view.editor_position(mark_line), (3, 9));
    let clicked = text.find("alpha").unwrap();
    view.set_editor_column_from_click(row, clicked);
    assert_eq!(view.editor_position(mark_line), (2, 1));
    let clicked = text.find("zeta").unwrap() + 3;
    view.set_editor_column_from_click(row, clicked);
    assert_eq!(view.editor_position(mark_line), (4, 12));
}

#[test]
fn selected_document_editor_location_is_the_point_origin() {
    use crate::tui::buffer::SelectedView;
    let mut view = app();
    let row = view
        .view
        .source_lines
        .iter()
        .position(|line| *line == Some(2))
        .unwrap();
    view.set_point_row(row);
    let clicked = view.plain_rows()[row].find("banana").unwrap() + 3;
    view.set_editor_column_from_click(row, clicked);
    let location = view.editor_location().unwrap();
    assert_eq!(
        (location.path.as_path(), location.line, location.column),
        (Path::new("x.org"), 2, 6)
    );
    // The location is point's resolved origin.
    let origin = view.editor_origin().unwrap();
    assert_eq!(origin.line_column(), (location.line, location.column));
}

#[test]
fn selected_source_editor_location_is_the_point_line_and_column() {
    use crate::tui::buffer::SelectedView;
    use crate::tui::frame_state::{rust_session, Fixture};
    let fixture = Fixture::new("editor-location-source");
    let mut runtime = rust_session(&fixture, 100);
    let view = runtime.navigation.source_view.as_mut().unwrap();
    assert!(view.named_input_command(crate::tui::keymap::Command::LineDown));
    runtime.frame.input.admit_controller();
    crate::tui::cursor_dispatch::run(&mut runtime, crate::tui::keymap::Command::ForwardWord, None);
    let view = runtime.navigation.source_view.as_ref().unwrap();
    let location = view.editor_location().unwrap();
    assert_eq!(location.path, fixture.path("arrows.rs"));
    assert_eq!((location.line, location.column), (2, view.editor_column()));
}
