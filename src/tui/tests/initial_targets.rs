//! Jump parsing and outline-ID interpretation.

use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::{parse_jump, App, SearchMode};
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
    assert_eq!(app.search().unwrap().mode, SearchMode::Lines);
    assert_eq!(app.search().unwrap().query, "needle");
    assert_eq!(app.view.source_lines[app.cursor], Some(9));
    assert!(app
        .apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(99)))
        .is_err());
    assert!(app
        .apply_initial_target(&InitialTarget::Jump(JumpTarget::Id(
            "org:missing".to_owned()
        )))
        .is_err());
}

#[test]
fn jump_parser_supports_unambiguous_and_explicit_targets() {
    assert!(matches!(parse_jump("42"), Ok(JumpTarget::Line(42))));
    assert!(matches!(parse_jump("line:42"), Ok(JumpTarget::Line(42))));
    assert!(matches!(parse_jump("org:abc"), Ok(JumpTarget::Id(id)) if id == "org:abc"));
    assert!(matches!(parse_jump("id:custom"), Ok(JumpTarget::Id(id)) if id == "custom"));
    assert!(
        matches!(parse_jump("viewer TODO"), Ok(JumpTarget::Heading(text)) if text == "viewer TODO")
    );
    assert!(matches!(parse_jump("heading:42"), Ok(JumpTarget::Heading(text)) if text == "42"));
    assert!(
        matches!(parse_jump("<<needle>>"), Ok(JumpTarget::Anchor(anchor)) if anchor == "needle")
    );
    assert!(parse_jump("<<>>").is_err());
    assert!(parse_jump("0").is_err());
    assert!(parse_jump("id:").is_err());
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
