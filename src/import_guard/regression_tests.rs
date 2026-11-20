use super::{public_tui_reexports, tui_edges};
use crate::test_fixtures::sources;

#[test]
fn scans_imports_after_test_declaration() {
    let source = "#[cfg(test)]\nmod tests;\nuse crate::tui::new_edge;\n";
    assert!(tui_edges("src/directory.rs", source).contains("new_edge"));
}

#[test]
fn string_lines_do_not_hide_later_imports() {
    let source = "const _S: &str = \"\n// \"; use crate::tui::Thing;";
    assert!(tui_edges("src/directory.rs", source).contains("Thing"));
}

#[test]
fn real_comments_do_not_create_edges() {
    let source =
        "/* use crate::tui::Hidden; */\n// use crate::tui::AlsoHidden;\nuse crate::tui::Visible;";
    let edges = tui_edges("src/directory.rs", source);
    assert_eq!(edges.into_iter().collect::<Vec<_>>(), ["Visible"]);
}

#[test]
fn production_viewer_reexports_are_forbidden() {
    let problems: Vec<_> = sources()
        .iter()
        .flat_map(|(path, text)| public_tui_reexports(path, text))
        .collect();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn application_modules_cannot_reexport_the_viewer() {
    for path in ["src/lib.rs", "src/cli.rs", "src/mode.rs"] {
        for source in [
            "pub(crate) use tui::Thing;",
            "pub use crate::tui::Thing;",
            "pub(crate) use crate::{tui::Thing, worker::WorkerJob};",
            "pub(crate) type ViewerKeymap = crate::tui::keymap::Keymap;",
            "pub type ViewerKeymap = crate::tui::keymap::Keymap;",
        ] {
            assert!(
                !public_tui_reexports(path, source).is_empty(),
                "{path}: {source}"
            );
        }
        assert!(public_tui_reexports(path, "mod tui; use crate::tui::Thing;").is_empty());
        assert!(
            public_tui_reexports(
                path,
                "type Private = crate::tui::Thing; pub type Local = usize;"
            )
            .is_empty()
        );
    }
    assert!(
        public_tui_reexports("src/tui/preview.rs", "pub(crate) use crate::tui::Thing;").is_empty()
    );
}
