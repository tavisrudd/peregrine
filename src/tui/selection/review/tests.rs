use super::*;
use crate::position::SourceHint;
use crate::tui::selection::{Captured, SelectionSession};

fn stamp(path: &Path) -> crate::resource::FileStamp {
    crate::resource::FileStamp::from_metadata(&std::fs::metadata(path).unwrap())
}

fn location(
    path: &Path,
    byte: usize,
    line_column: (usize, usize),
    context: &str,
) -> (Arc<Candidate>, Captured) {
    let candidate = crate::directory::candidate_for(
        path.to_owned(),
        Some(SourceHint {
            stamp: stamp(path),
            byte,
        }),
        String::new(),
    );
    let captured = Captured {
        line_column: Some(line_column),
        context: context.to_owned(),
        ..Captured::bare()
    };
    (candidate, captured)
}

fn texts(snapshot: &SelectionSnapshot, root: &Path) -> Vec<String> {
    let permit = crate::worker::WorkerPermit::for_test();
    let (_, lines) = rows(snapshot, Some(root), &permit).unwrap();
    lines.into_iter().map(|line| line.text).collect()
}

/// Rows list kind, the path below the session's directory, a position's
/// line, column and context, in selection order; a changed file marks only
/// the positions in it.
#[test]
fn rows_show_targets_in_order_and_mark_only_changed_files() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("notes/a.org", b"* Top\nbody\n".as_slice()),
        ("src/b.rs", b"fn b() {}\n".as_slice()),
    ]);
    let root = fixture.path();
    let a = root.join("notes/a.org");
    let b = root.join("src/b.rs");
    let mut session = SelectionSession::new();
    let (candidate, captured) = location(&a, 6, (2, 1), "body");
    session.collect(candidate, captured).unwrap();
    let (candidate, captured) = location(&b, 3, (1, 4), "fn b() {}");
    session.collect(candidate, captured).unwrap();
    session
        .collect(
            crate::directory::candidate_for(b.clone(), None, String::new()),
            Captured::bare(),
        )
        .unwrap();
    session
        .collect(
            crate::directory::directory_candidate_for(root.join("notes"), String::new()),
            Captured::bare(),
        )
        .unwrap();
    let snapshot = session.snapshot();
    assert_eq!(
        texts(&snapshot, root),
        [
            "  pos  notes/a.org:2:1  body",
            "  pos  src/b.rs:1:4  fn b() {}",
            "  file src/b.rs",
            "  dir  notes/",
        ]
    );

    // Change b.rs: its position is stale, a.org's is not, and the file
    // selection still names an existing file.
    std::fs::write(&b, "fn b() { changed }\n").unwrap();
    assert_eq!(
        texts(&snapshot, root),
        [
            "  pos  notes/a.org:2:1  body",
            "! pos  src/b.rs:1:4  fn b() {}",
            "  file src/b.rs",
            "  dir  notes/",
        ]
    );
    std::fs::remove_file(&b).unwrap();
    let texts = texts(&snapshot, root);
    assert!(texts[2].starts_with("! file"), "{texts:?}");
    assert!(texts[0].starts_with("  pos"), "{texts:?}");
}

/// The generated text carries one action per row, whose provider gives the
/// row's target back; with no selections it says how to make one.
#[test]
fn the_document_maps_each_row_to_its_selection() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("a.org", b"* A\n".as_slice())]);
    let path = fixture.path().join("a.org");
    let mut session = SelectionSession::new();
    let permit = crate::worker::WorkerPermit::for_test();
    let empty = document(&session.snapshot(), None, &permit).unwrap();
    assert!(empty.text.contains("No selections"), "{}", empty.text);
    assert!(empty.actions.spans.is_empty());

    let candidate = crate::directory::candidate_for(path.clone(), None, String::new());
    session
        .collect(candidate.clone(), Captured::bare())
        .unwrap();
    let projection = document(&session.snapshot(), None, &permit).unwrap();
    let span = projection.actions.spans[0];
    assert!(projection.text[span.start..span.end].contains("a.org"));
    let rows = projection
        .actions
        .provider
        .as_ref()
        .unwrap()
        .as_any()
        .unwrap()
        .downcast_ref::<Rows>()
        .unwrap();
    assert_eq!(rows.get(span.id).unwrap().id, candidate.id);
}
