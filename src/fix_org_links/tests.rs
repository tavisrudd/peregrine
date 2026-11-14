use super::*;

fn edits(root: &Path) -> Vec<FileEdit> {
    ["first.org", "second.org", "third.org"]
        .into_iter()
        .map(|name| {
            let path = root.join(name);
            std::fs::write(&path, b"original").unwrap();
            FileEdit {
                path,
                original: b"original".to_vec(),
                replacement: b"replacement".to_vec(),
            }
        })
        .collect()
}

fn assert_no_temps(root: &Path) {
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 3);
}

#[test]
fn staged_write_failure_keeps_every_original() {
    let root = tempfile::tempdir().unwrap();
    let edits = edits(root.path());
    let mut writes = 0;
    let error = apply_edits(&edits, |file, bytes| {
        writes += 1;
        if writes == 2 {
            file.write_all(&bytes[..3])?;
            return Err(io::Error::other("injected write failure"));
        }
        file.write_all(bytes)
    })
    .unwrap_err();
    assert!(error.contains("injected write failure"), "{error}");
    for edit in &edits {
        assert_eq!(std::fs::read(&edit.path).unwrap(), edit.original);
        assert!(error.contains(edit.path.to_str().unwrap()), "{error}");
    }
    assert_no_temps(root.path());
}

#[test]
fn concurrent_edit_after_planning_prevents_publication() {
    let root = tempfile::tempdir().unwrap();
    let edits = edits(root.path());
    let mut writes = 0;
    let error = apply_edits(&edits, |file, bytes| {
        file.write_all(bytes)?;
        writes += 1;
        if writes == edits.len() {
            std::fs::write(&edits[0].path, b"user edit")?;
        }
        Ok(())
    })
    .unwrap_err();
    assert!(error.contains("changed during link inspection"), "{error}");
    assert!(error.contains("Already replaced:\n  (none)"), "{error}");
    assert_eq!(std::fs::read(&edits[0].path).unwrap(), b"user edit");
    for edit in &edits[1..] {
        assert_eq!(std::fs::read(&edit.path).unwrap(), edit.original);
    }
    assert_no_temps(root.path());
}

#[test]
fn publication_conflict_reports_replaced_and_untouched_paths() {
    let root = tempfile::tempdir().unwrap();
    let edits = edits(root.path());
    let staged = stage_edits(&edits, |file, bytes| file.write_all(bytes)).unwrap();
    for (edit, temporary) in edits.iter().zip(&staged) {
        check_staged(edit, temporary).unwrap();
    }
    // Model an edit arriving after preflight, before this file's rename.
    std::fs::write(&edits[1].path, b"user edit").unwrap();
    let error = publish_edits(&edits, staged).unwrap_err();
    let expected = format!(
        "Already replaced:\n  {}\nLeft untouched by fix-org-links:\n  {}\n  {}",
        edits[0].path.display(),
        edits[1].path.display(),
        edits[2].path.display()
    );
    assert!(error.contains(&expected), "{error}");
    assert_eq!(std::fs::read(&edits[0].path).unwrap(), edits[0].replacement);
    assert_eq!(std::fs::read(&edits[1].path).unwrap(), b"user edit");
    assert_eq!(std::fs::read(&edits[2].path).unwrap(), edits[2].original);
    assert_no_temps(root.path());
}

#[test]
fn rename_failure_stops_and_cleans_pending_files() {
    let root = tempfile::tempdir().unwrap();
    let edits = edits(root.path());
    let staged = stage_edits(&edits, |file, bytes| file.write_all(bytes)).unwrap();
    for (edit, temporary) in edits.iter().zip(&staged) {
        check_staged(edit, temporary).unwrap();
    }
    // Make the second rename fail after preflight without changing its destination.
    std::fs::remove_file(staged[1].path()).unwrap();
    let error = publish_edits(&edits, staged).unwrap_err();
    let expected = format!(
        "Already replaced:\n  {}\nLeft untouched by fix-org-links:\n  {}\n  {}",
        edits[0].path.display(),
        edits[1].path.display(),
        edits[2].path.display()
    );
    assert!(error.contains(&expected), "{error}");
    assert_eq!(std::fs::read(&edits[0].path).unwrap(), edits[0].replacement);
    for edit in &edits[1..] {
        assert_eq!(std::fs::read(&edit.path).unwrap(), edit.original);
    }
    assert_no_temps(root.path());
}

#[test]
fn successful_publication_replaces_every_file() {
    let root = tempfile::tempdir().unwrap();
    let edits = edits(root.path());
    apply_edits(&edits, |file, bytes| file.write_all(bytes)).unwrap();
    for edit in &edits {
        assert_eq!(std::fs::read(&edit.path).unwrap(), edit.replacement);
    }
    assert_no_temps(root.path());
}

#[cfg(unix)]
#[test]
fn publication_preserves_permissions_including_read_only() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let edits = edits(root.path());
    for (edit, mode) in edits.iter().zip([0o444, 0o640, 0o600]) {
        std::fs::set_permissions(&edit.path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    apply_edits(&edits, |file, bytes| file.write_all(bytes)).unwrap();
    for (edit, mode) in edits.iter().zip([0o444, 0o640, 0o600]) {
        assert_eq!(
            std::fs::metadata(&edit.path).unwrap().permissions().mode() & 0o777,
            mode
        );
        assert_eq!(std::fs::read(&edit.path).unwrap(), edit.replacement);
    }
    assert_no_temps(root.path());
}

#[cfg(unix)]
#[test]
fn symlink_swap_after_staging_is_refused_without_touching_target() {
    let root = tempfile::tempdir().unwrap();
    let edits = edits(root.path());
    let mut writes = 0;
    let error = apply_edits(&edits, |file, bytes| {
        file.write_all(bytes)?;
        writes += 1;
        if writes == edits.len() {
            std::fs::remove_file(&edits[0].path)?;
            std::os::unix::fs::symlink(&edits[1].path, &edits[0].path)?;
        }
        Ok(())
    })
    .unwrap_err();
    assert!(error.contains("not a regular file"), "{error}");
    assert!(
        std::fs::symlink_metadata(&edits[0].path)
            .unwrap()
            .is_symlink()
    );
    for edit in &edits[1..] {
        assert_eq!(std::fs::read(&edit.path).unwrap(), edit.original);
    }
    assert_no_temps(root.path());
}
