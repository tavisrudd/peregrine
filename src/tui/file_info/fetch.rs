//! Blocking metadata and Git collection; only callable by a worker.

use super::model::{FileFacts, GitEntry};
use crate::input_safety::sanitize_label_owned;
use crate::paths::display_home_path;
use crate::tui::async_open::WorkerPermit;
use chrono::{DateTime, Local};
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    time::Duration,
};

pub(super) fn load(
    permit: &WorkerPermit,
    path: &Path,
    selected_id: Option<String>,
) -> Result<FileFacts, String> {
    if crate::paths::is_stdin_buffer(path) {
        return Err(format!(
            "{}: a buffer with no file",
            crate::mode::STDIN_NAME
        ));
    }
    let meta =
        fs::metadata(path).map_err(|error| format!("{}: {error}", display_home_path(path)))?;
    let modified = meta.modified().map_err(|error| error.to_string())?;
    let modified: DateTime<Local> = modified.into();
    let id = selected_id
        .or_else(|| file_org_id(path))
        .map(sanitize_label_owned);
    Ok(FileFacts {
        path: display_home_path(path),
        permissions: format!("{:04o}", meta.permissions().mode() & 0o7777),
        // chrono has no zone names for local time, so the offset is shown.
        modified: modified.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
        id,
        git: git_log(permit, path),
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

fn git_log(permit: &WorkerPermit, path: &Path) -> Vec<GitEntry> {
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    let Some(name) = path.file_name() else {
        return Vec::new();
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
    let Ok(output) = permit.run(&mut command, Duration::from_secs(4)) else {
        return Vec::new();
    };
    if !output.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\x1f');
            Some(GitEntry {
                sha: fields.next()?.to_owned(),
                date: fields.next()?.to_owned(),
                subject: sanitize_label_owned(fields.next()?.to_owned()),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::file_org_id;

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
