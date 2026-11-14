use super::*;
#[test]
fn typed_target_keeps_delimiters_in_directory_separate_from_selector() {
    let base = LinkDirectory::root("/project/base::named".into());
    let target = LinkTarget::new("file-rev:AbCd1234:item.org::id:chosen", Some(base));
    let permit = crate::worker::WorkerPermit::for_test();
    let file = target.resolved_file(&permit).unwrap().unwrap();
    assert_eq!(file.filename, Path::new("/project/base::named/item.org"));
    assert_eq!(file.revision.as_deref(), Some("AbCd1234"));
    assert_eq!(file.selector, "id:chosen");
    assert!(
        target
            .wire_text(&permit)
            .unwrap_err()
            .contains("cannot represent")
    );
    let plain = LinkTarget::new(
        "file-rev:AbCd1234:item.org::id:chosen",
        Some(LinkDirectory::root("/project/base".into())),
    );
    assert_eq!(
        plain.wire_text(&permit).unwrap(),
        "file-rev:AbCd1234:/project/base/item.org::id:chosen"
    );
}
#[test]
fn deep_directory_recipes_resolve_and_drop_without_recursive_work() {
    let mut directory = LinkDirectory::root("/root".into());
    for _ in 0..20_000 {
        directory = LinkDirectory::child(directory, PathBuf::from("part/.."));
    }
    assert_eq!(
        directory
            .resolve(&crate::worker::WorkerPermit::for_test())
            .unwrap(),
        Path::new("/root")
    );
    drop(directory);
}
