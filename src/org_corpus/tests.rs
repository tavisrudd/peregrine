use super::{files, inventory};

#[test]
fn inventory_tracks_files_and_directories_with_shared_exclusions() {
    let root = tempfile::tempdir().unwrap();
    for dir in ["notes/empty", "notes/nested", ".hidden", "target"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    for file in [
        "root.org",
        "notes/nested/a.org",
        ".hidden/no.org",
        "target/no.org",
    ] {
        std::fs::write(root.path().join(file), "* heading\n").unwrap();
    }
    let (found, dirs) = inventory(root.path());
    assert_eq!(found, files(root.path()));
    assert_eq!(
        found,
        [
            root.path().join("notes/nested/a.org"),
            root.path().join("root.org")
        ]
    );
    assert_eq!(
        dirs,
        [
            root.path().to_owned(),
            root.path().join("notes"),
            root.path().join("notes/empty"),
            root.path().join("notes/nested")
        ]
    );
}
