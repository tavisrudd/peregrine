#[test]
fn absolute_file_links_resolve_without_the_provider() {
    let host = super::virtual_path("vfs://cards/list").unwrap();
    let resolve = |target| super::link_resolution_uri(None, target, None, &host);
    assert_eq!(resolve("file:~/src/notes/C463/index.org"), None);
    assert_eq!(resolve("file:/src/notes/C463/index.org::*Task"), None);
    assert_eq!(resolve("file-rev:623257e1:/src/README.md"), None);
    assert_eq!(
        resolve("file:C463/index.org").as_deref(),
        Some("vfs://cards/list")
    );
    assert_eq!(resolve("id:org:01a1").as_deref(), Some("vfs://cards/list"));
}
