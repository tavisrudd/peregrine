use super::*;

#[test]
fn real_navigation_shapes_and_type_loans_remain_visible() {
    let source = r#"
impl Buffer {
    fn selected_view(&mut self) {
        match self { Self::Document(document) => &mut document.app,
                     Buffer::Source(view) => &mut **view }
    }
}
impl Opened { fn kind(&self) { match self { Self::Source(_) => () } } }
fn cursor(runtime: &mut SessionRuntime) {
    if let Some(view) = runtime.navigation
        .source_view.as_mut() { install_stop(view); }
    else { install_stop(&mut runtime.navigation.app); }
    if let Some(view) = &mut nav.source_view && ready() { view.poll(); }
    match (nav.source_view.as_ref(), view) { (None, Buffer::Document(doc)) => () }
}
struct Inputs<'a> { source: Option<&'a mut super::source_view::SourceView> }
fn set_echo(app: &mut App, source: Option<&SourceView>) { match source { Some(view) => (), None => () } }
"#;
    let actual = inventory("src/tui/cursor_dispatch.rs", source, &Patterns::new());
    assert_eq!(actual.counts, [2, 1, 3, 2, 3, 1, 3, 2]);
    let errors = excess("src/tui/cursor_dispatch.rs", &actual, [0; 8]);
    assert!(
        errors
            .iter()
            .any(|error| error.contains("cursor:") && error.contains("N: 3 > 0"))
    );
    assert!(excess("test", &actual, actual.counts).is_empty());
    assert!(excess("test", &actual, [100; 8]).is_empty());
}

#[test]
fn tests_literals_and_comments_cannot_change_production_ceilings() {
    let source = r###"
// nav.app; Buffer::Source
/* nav.source_view /* nested */ Buffer::Document */
const EXAMPLE: &str = r#"nav.app; Buffer::Source; .source_view"#;
const CHARACTER: char = '\'';
#[cfg(test)]
// Test-only native helper.
fn expire_document_pulse_for_test() { let Buffer::Document(doc) = view; nav.source_view.take(); }
#[cfg(all(feature = "ext", test))]
fn fixture() { nav.app; }
#[cfg(test)]
mod tests { fn example() { nav.source_view.as_mut(); } }
#[cfg(all(feature = "ext", not(test)))]
fn live() { nav.app; }
#[doc = "A cfg(test) example does not exclude this function."]
fn documented() { nav.app; }
"###;
    assert_eq!(
        inventory("src/tui/preview.rs", source, &Patterns::new()).counts,
        [0, 0, 0, 0, 0, 3, 0, 0]
    );
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn owners_and_unseen_files_have_explicit_boundaries() {
    let patterns = Patterns::new();
    for path in ["src/tui/navigation.rs", "src/tui/navigation/windows.rs"] {
        assert_eq!(
            inventory(
                path,
                "fn f() { nav.app; nav.source_view.take(); }",
                &patterns
            )
            .counts,
            [0, 0, 1, 1, 1, 0, 0, 0]
        );
    }
    let added = inventory("src/tui/new.rs", "fn f() { nav.app; }", &patterns);
    assert_eq!(excess("src/tui/new.rs", &added, [0; 8]).len(), 1);
    assert!(is_test_only_source(
        "src/tui/link_activation/base_directory_tests.rs"
    ));
    assert!(is_test_only_source("src/import_guard/view_branches.rs"));
    assert!(is_test_only_source("src/tui/commands/guest/tests.rs"));
}
