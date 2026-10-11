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
