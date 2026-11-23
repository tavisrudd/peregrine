use super::{MetadataFacts, file_org_id, selection_info};
use crate::{test_fixtures::FixtureDir, tui::async_open::WorkerPermit};
use std::{
    fs::{self, File},
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, UNIX_EPOCH},
};

#[test]
fn git_history_overflow_reaches_file_info_error() {
    if !crate::test_fixtures::run_isolated(
        "tui::file_info::fetch::tests::git_history_overflow_reaches_file_info_error",
        |_| {},
    ) {
        return;
    }
    let fixture = FixtureDir::new(&[("source.org", b"* Source\n")]);
    fixture.executable("git", b"#!/bin/sh\nhead -c 1048577 /dev/zero\n");
    fixture.prepend_to_path();
    let mut info = crate::tui::file_info::FileInfo::open(
        fixture.path().join("source.org"),
        None,
        &crate::document::mode::ORG_MODE,
    );
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while !info.poll() {
        assert!(std::time::Instant::now() < until, "file info never settled");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        info.error(),
        Some("stdout exceeded capture limit of 1048576 bytes")
    );
    assert!(
        info.facts.is_none(),
        "overflow cannot publish an empty Git history"
    );
    for width in [100, 54] {
        let text = info
            .cached_canvas(width, 30)
            .unwrap()
            .text_rows()
            .join("\n");
        assert!(
            text.contains("stdout exceeded capture limit of 1048576 bytes"),
            "width={width}: {text}"
        );
        assert!(!text.contains("Recent Git commits"));
    }
}

#[test]
fn selection_and_full_info_share_permissions_and_modified_time() {
    let fixture = FixtureDir::new(&[("binary.org", b"\xff\x00")]);
    let path = fixture.path().join("binary.org");
    let file = File::open(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let modified = UNIX_EPOCH + Duration::from_secs(1_791_367_845);
    file.set_modified(modified).unwrap();
    let modified = crate::tui::local_time::at(modified);
    let permit = WorkerPermit::for_test();
    let concise = selection_info(&path, &permit).unwrap();
    let full = MetadataFacts::read(&path, &permit).unwrap();
    assert_eq!(
        concise.details,
        format!("0640 {}", crate::tui::local_time::date_minute(&modified))
    );
    assert_eq!(full.permissions, "0640");
    assert_eq!(full.modified, modified);
}

#[test]
fn directory_selection_and_symlinks_use_target_metadata() {
    let fixture = FixtureDir::new(&[("anchor", b"")]);
    let path = fixture.path().join("target");
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
    let link = fixture.path().join("link");
    symlink(&path, &link).unwrap();
    let permit = WorkerPermit::for_test();
    let target = selection_info(&path, &permit).unwrap();
    assert!(target.details.starts_with("0750 "));
    assert_eq!(
        selection_info(&link, &permit).unwrap().details,
        target.details
    );
}

#[test]
fn missing_selection_metadata_reports_the_selected_path() {
    let fixture = FixtureDir::new(&[("anchor", b"")]);
    let path = fixture.path().join("missing-entry");
    let error = match selection_info(&path, &WorkerPermit::for_test()) {
        Ok(_) => panic!("missing entry unexpectedly has metadata"),
        Err(error) => error,
    };
    assert!(error.contains("missing-entry"));
}

#[test]
fn the_file_id_survives_a_character_split_at_the_read_limit() {
    let path = std::env::temp_dir().join(format!("pere-file-id-{}.org", std::process::id()));
    let mut source = String::from(":PROPERTIES:\n:ID: file-level-id\n:END:\n");
    // Two-byte characters placed so one straddles byte 65536.
    source.push('#');
    while source.len() < 64 * 1024 + 1 {
        source.push('é');
    }
    if source.len() % 2 == 0 {
        source.insert(0, ' ');
    }
    source.push_str("\n* Heading\n");
    std::fs::write(&path, &source).unwrap();
    assert!(!source.is_char_boundary(64 * 1024));
    assert_eq!(
        file_org_id(&path, crate::mode::mode_for(&path)).as_deref(),
        Some("file-level-id")
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn file_level_ids_follow_the_session_catalog_mode() {
    use crate::tui::keymap::registry::registered_mode_keymap_for;
    let fixture = FixtureDir::new(&[(
        "note.derived",
        b":PROPERTIES:\n:ID: registered-id\n:END:\n* Heading\n",
    )]);
    let path = fixture.path().join("note.derived");
    let (keymap, _, registered) = registered_mode_keymap_for(&crate::document::mode::ORG_MODE);
    // The overlay selects through the session catalog the worker then asks.
    let mode = keymap.registry().modes.mode_for(&path);
    assert_eq!(mode, registered);
    let facts = super::load(&WorkerPermit::for_test(), &path, None, mode).unwrap();
    assert_eq!(facts.id.as_deref(), Some("registered-id"));
    let builtin = crate::test_fixtures::CATALOG.mode_for(&path);
    let facts = super::load(&WorkerPermit::for_test(), &path, None, builtin).unwrap();
    assert_eq!(facts.id, None);
}
