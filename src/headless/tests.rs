use super::*;
use crate::syntax_assets::default_syntax_theme;
use std::path::Path;

#[test]
fn section_tree_and_zoom_keep_local_rows_and_subtree_limits() {
    let text = "* Before\nBody.\n* Café\n:PROPERTIES:\n:ID: node\n:END:\nBody 🏳.\n** Child\nChild body.\n* After\nOther.\n";
    let whole =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, text, Path::new("n.org"));
    let start = whole.find("* Café").unwrap();
    let end = whole.find("* After").unwrap();
    let section = whole.section(start..end);
    let tree = print_tree(&section, 54, None, false, false, Default::default(), None).unwrap();
    assert!(tree.contains("Café") && tree.contains("Child") && tree.contains("[node]"));
    assert!(!tree.contains("Before") && !tree.contains("After"));
    let narrowed = print_tree(
        &section,
        100,
        Some(JumpTarget::Heading("Child".into())),
        true,
        false,
        Default::default(),
        None,
    )
    .unwrap();
    assert!(narrowed.contains("Child") && !narrowed.contains("Café"));
    let zoom = print_zoomed_contents(
        &section,
        54,
        Some(InitialTarget::Jump(JumpTarget::Id("node".into()))),
        false,
        Default::default(),
    )
    .unwrap();
    assert!(zoom.contains("Body 🏳.") && zoom.contains("Child body."));
    assert!(!zoom.contains("Other."));
}

#[test]
fn unconfigured_printed_source_uses_the_viewer_default_theme() {
    let path = Path::new("example.txt");
    let mut printed = String::new();
    source_printer(b"plain words\n", path, true, None, None)
        .print_with_writer(Some(&mut printed))
        .unwrap();
    let colour = default_syntax_theme().settings.foreground.unwrap();
    let expected = format!("\x1b[38;2;{};{};{}m", colour.r, colour.g, colour.b);
    assert!(printed.contains(&expected), "{printed:?}");
    assert_eq!(pere_text::strip_ansi(&printed), "plain words\n");
}
