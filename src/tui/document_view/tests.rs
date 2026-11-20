use super::App;
use crate::document::OutlineDocument;
use std::path::Path;

#[test]
fn section_keeps_its_own_startup_visibility() {
    let text = "#+STARTUP: overview\n* First\nbody\n* Second\nbody\n** Child\nchild body\n";
    let document = OutlineDocument::org(text);
    let start = text.find("* Second").unwrap();
    let section = document.section(start..text.len());
    let app = App::from_document(&section, Path::new("test.org"), 80, 24);
    assert!(app.folded.is_empty());
    assert!(!app.show_drawers);

    let text = "#+STARTUP: showeverything\n* First\nbody\n* Second\nbody\n";
    let document = OutlineDocument::org(text);
    let start = text.find("* Second").unwrap();
    let app = App::from_document(
        &document.section(start..text.len()),
        Path::new("test.org"),
        80,
        24,
    );
    assert!(!app.show_drawers);
    assert!(app.folded.is_empty());
}
