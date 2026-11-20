use super::tui_edges;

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
