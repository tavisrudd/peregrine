use super::tui_edges;

#[test]
fn scans_imports_after_test_declaration() {
    let source = "#[cfg(test)]\nmod tests;\nuse crate::tui::new_edge;\n";
    assert!(tui_edges("src/directory.rs", source).contains("new_edge"));
}
