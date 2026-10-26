//! Blocking metadata and Git collection; only callable by a worker.

use super::{
    model::{FileFacts, GitEntry},
    SelectionInfo,
};
use crate::paths::display_home_path;
use crate::tui::async_open::WorkerPermit;
use chrono::{DateTime, Local};
use ov_text::sanitize_label_owned;
use std::{
    fs::{self, File},
    io::Read,
    path::Path,
    process::Command,
    time::Duration,
};

pub(super) fn load(
    permit: &WorkerPermit,
    path: &Path,
    selected_id: Option<String>,
) -> Result<FileFacts, String> {
    let metadata = MetadataFacts::read(path, permit)?;
    let id = selected_id
        .or_else(|| file_org_id(path))
        .map(sanitize_label_owned);
    Ok(FileFacts {
        path: display_home_path(path),
        permissions: metadata.permissions,
        // chrono has no zone names for local time, so the offset is shown.
        modified: metadata
            .modified
            .format("%Y-%m-%d %H:%M:%S %:z")
            .to_string(),
        id,
        git: git_log(permit, path)?,
    })
}

struct MetadataFacts {
    permissions: String,
    modified: DateTime<Local>,
}

impl MetadataFacts {
    /// Match full file info's target-following metadata for symlink entries.
    fn read(path: &Path, permit: &WorkerPermit) -> Result<Self, String> {
        permit.check()?;
        if let Some(name) = crate::paths::stdin_name(path) {
            return Err(format!("{name}: a buffer with no file"));
        }
        let metadata =
            fs::metadata(path).map_err(|error| format!("{}: {error}", display_home_path(path)))?;
        permit.check()?;
        Ok(Self {
            permissions: permissions_label(&metadata),
            modified: metadata
                .modified()
                .map_err(|error| error.to_string())?
                .into(),
        })
    }
}

#[cfg(unix)]
fn permissions_label(metadata: &fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    format!("{:04o}", metadata.permissions().mode() & 0o7777)
}

#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
fn permissions_label(_metadata: &fs::Metadata) -> String {
    // The WASIX filesystem metadata API does not expose Unix permission bits.
    "unavailable".to_owned()
}

pub(super) fn selection_info(path: &Path, permit: &WorkerPermit) -> Result<SelectionInfo, String> {
    let metadata = MetadataFacts::read(path, permit)?;
    Ok(SelectionInfo {
        details: format!(
            "{} {}",
            metadata.permissions,
            metadata.modified.format("%Y-%m-%d %H:%M")
        ),
    })
}

fn file_org_id(path: &Path) -> Option<String> {
    if !crate::mode::mode_for(path).org_source() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    // The cut at 64 KiB can split a character; only that tail is replaced.
    let source = String::from_utf8_lossy(&bytes);
    for line in source.lines() {
        if line.starts_with("* ") {
            break;
        }
        let trimmed = line.trim();
        if let Some(id) = trimmed.strip_prefix(":ID:") {
            return Some(id.trim().to_owned());
        }
        if let Some(id) = trimmed.strip_prefix("#+PROPERTY: ID ") {
            return Some(id.trim().to_owned());
        }
    }
    None
}

fn git_log(permit: &WorkerPermit, path: &Path) -> Result<Vec<GitEntry>, String> {
    let Some(parent) = path.parent() else {
        return Ok(Vec::new());
    };
    let Some(name) = path.file_name() else {
        return Ok(Vec::new());
    };
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(parent)
        .args([
            "log",
            "-5",
            "--date=short",
            "--format=%h%x1f%ad%x1f%s",
            "--",
        ])
        .arg(name);
    let Some(output) = crate::worker::ProcessOutput::optional(permit.run(
        &mut command,
        Duration::from_secs(4),
        1024 * 1024,
    ))
    .map_err(|error| error.to_string())?
    else {
        return Ok(Vec::new());
    };
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\x1f');
            Some(GitEntry {
                sha: fields.next()?.to_owned(),
                date: fields.next()?.to_owned(),
                subject: sanitize_label_owned(fields.next()?.to_owned()),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{file_org_id, selection_info, MetadataFacts};
    use crate::{test_fixtures::FixtureDir, tui::async_open::WorkerPermit};
    use chrono::{DateTime, Local};
    use std::{
        fs::{self, File},
        os::unix::fs::{symlink, PermissionsExt},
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
        let fixture = FixtureDir::new(&[
            ("source.org", b"* Source\n"),
            ("git", b"#!/bin/sh\nhead -c 1048577 /dev/zero\n"),
        ]);
        fs::set_permissions(
            fixture.path().join("git"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let mut paths = vec![fixture.path().to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        let mut info =
            crate::tui::file_info::FileInfo::open(fixture.path().join("source.org"), None);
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
        let modified: DateTime<Local> = modified.into();
        let permit = WorkerPermit::for_test();
        let concise = selection_info(&path, &permit).unwrap();
        let full = MetadataFacts::read(&path, &permit).unwrap();
        assert_eq!(
            concise.details,
            format!("0640 {}", modified.format("%Y-%m-%d %H:%M"))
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
        let path = std::env::temp_dir().join(format!("ov-file-id-{}.org", std::process::id()));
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
        assert_eq!(file_org_id(&path).as_deref(), Some("file-level-id"));
        std::fs::remove_file(path).unwrap();
    }
}
