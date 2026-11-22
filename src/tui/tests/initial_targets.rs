//! Jump parsing and outline-ID interpretation.

use crate::navigation_target::{InitialTarget, JumpTarget, ResolvedSource};
use crate::tui::{App, SearchMode, buffer::LandOnMark, initial_source_mark};
use std::path::Path;

#[test]
fn initial_jump_targets_use_raw_lines_org_ids_and_heading_matches() {
    let source = "* Root\n:PROPERTIES:\n:ID: org:root\n:END:\n* TODO Build the viewer\n:PROPERTIES:\n:ID: org:viewer\n:END:\nA needle in the body.\n* After\n";
    let path = Path::new("x.org");
    let mut app = App::new(source, path, 80, 24);
    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(7)))
        .unwrap();
    assert_eq!(app.view.source_lines[app.cursor], Some(5));
    assert_eq!(
        app.source_point().unwrap().byte(),
        source.find(":ID: org:viewer").unwrap()
    );
    assert_eq!(app.editor_origin().unwrap().line_column(), (7, 1));

    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Id(
        "org:viewer".to_owned(),
    )))
    .unwrap();
    assert_eq!(app.view.source_lines[app.cursor], Some(5));

    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading(
        "viewer TODO".to_owned(),
    )))
    .unwrap();
    assert_eq!(app.view.source_lines[app.cursor], Some(5));

    app.apply_initial_target(&InitialTarget::Search("needle".to_owned()))
        .unwrap();
    super::support::settle_document_search(&mut app);
    assert_eq!(app.search().unwrap().mode, SearchMode::Lines);
    assert_eq!(app.search().unwrap().query, "needle");
    assert_eq!(app.view.source_lines[app.cursor], Some(9));
    assert!(
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(99)))
            .is_err()
    );
    assert!(
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Id(
            "org:missing".to_owned()
        )))
        .is_err()
    );
}

#[test]
fn initial_source_mark_reveals_fold_and_keeps_proved_unicode_point() {
    let text = "* Root\n** Child\nBefore café after\n* End\n";
    let path = Path::new("source.org");
    let mut app = App::new(text, path, 12, 16);
    app.folded.insert(app.outline[0].offset);
    app.reflow(12, 16);
    let source = ResolvedSource::in_document(
        &app.buffer.prepared_document().revision(),
        app.buffer.prepared_document().resource(),
        path,
        3,
        13,
        &crate::worker::WorkerPermit::for_test(),
    )
    .unwrap()
    .unwrap();
    let expected = source.exact.byte();
    assert!(LandOnMark::land_on_mark(
        &mut app,
        &initial_source_mark(path, source)
    ));
    assert_eq!(app.editor_origin().unwrap().offset, expected);
    assert!(!app.folded.contains(&0));
}

#[test]
fn initial_source_mark_at_virtual_eof_anchors_last_row_and_keeps_exact_end() {
    let text = "* Heading\nbody\n";
    let path = Path::new("end.org");
    let mut app = App::new(text, path, 30, 12);
    let source = ResolvedSource::in_document(
        &app.buffer.prepared_document().revision(),
        app.buffer.prepared_document().resource(),
        path,
        99,
        99,
        &crate::worker::WorkerPermit::for_test(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        (source.line, source.column, source.exact.byte()),
        (3, 1, text.len())
    );
    assert!(LandOnMark::land_on_mark(
        &mut app,
        &initial_source_mark(path, source)
    ));
    assert_eq!(
        app.source_point().unwrap().byte(),
        app.buffer.prepared_document().len()
    );
}

#[test]
fn outline_id_belongs_to_its_own_heading_not_a_hidden_one() {
    let source = "* Visible\n* Own\n:PROPERTIES:\n:ID: org:own\n:END:\n* COMMENT meta\n:PROPERTIES:\n:ID: org:hidden\n:END:\n* Last\n* meta\n:PROPERTIES:\n:ID: org:meta\n:END:\n";
    let ids = |show: bool| -> Vec<(String, Option<String>)> {
        let items = crate::tui::outline_items(source, show);
        items
            .iter()
            .map(|item| {
                let end = source[item.offset..].find('\n').unwrap() + item.offset;
                (source[item.offset..end].to_owned(), item.id.clone())
            })
            .collect()
    };
    let hidden = ids(false);
    assert_eq!(
        hidden,
        vec![
            ("* Visible".to_owned(), None),
            ("* Own".to_owned(), Some("org:own".to_owned())),
            ("* Last".to_owned(), None),
        ]
    );
    let shown = ids(true);
    assert!(shown.contains(&("* COMMENT meta".to_owned(), Some("org:hidden".to_owned()))));
    assert!(shown.contains(&("* Last".to_owned(), None)));
}

/// `row_for_line` already scans every row that carries source lines; rows past
/// them contain no line, so a second scan over all rows finds nothing new.
#[test]
fn row_for_line_finds_every_row_a_full_scan_finds() {
    let source = "#+title: T\n* Root\n:PROPERTIES:\n:ID: org:root\n:END:\nA paragraph that wraps across several rows at a narrow width, long enough.\n| a | b |\n|---+---|\n| 1 | 2 |\n#+begin_src sh\necho hi\n#+end_src\n* After\n";
    for width in [80, 24] {
        let app = App::new(source, Path::new("x.org"), width, 24);
        assert!(app.view.row_count() > 0);
        for line in 1..=source.lines().count() + 1 {
            assert_eq!(
                app.view.row_for_line(line),
                (0..app.view.row_count()).find(|row| app.view.row_contains_line(*row, line)),
                "line {line} at width {width}"
            );
        }
    }
}
