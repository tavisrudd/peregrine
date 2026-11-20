use super::*;
use crate::position::Affinity;

/// A document whose second line wraps, with the marks of two distinct
/// bytes on its first displayed row.
pub(in crate::tui) fn same_row_marks(path: &str) -> (App, Mark, Mark) {
    let text = "* H\nalpha beta gamma delta epsilon zeta eta theta\n";
    let mut app = App::new(text, Path::new(path), 20, 12);
    let row = app
        .view
        .source_lines
        .iter()
        .position(|line| *line == Some(2))
        .unwrap();
    app.set_point_row(row);
    let start = text.find("alpha").unwrap();
    let mut at = |offset: usize| {
        app.point = app
            .buffer
            .prepared_document()
            .position(start + offset, Affinity::Before);
        app.current_mark().unwrap()
    };
    let (first, second) = (at(0), at(6));
    assert_eq!(first.source_line, second.source_line);
    assert_eq!(first.visual_row, second.visual_row);
    assert_ne!(first.source_column, second.source_column);
    (app, first, second)
}
