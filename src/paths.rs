//! File paths: display labels (project-relative or `~`-relative, with
//! terminal controls replaced) and resolving an input path, including the
//! Org ID lookup below a directory.

use crate::input_safety;
use crate::tui;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

pub(crate) fn display_path(path: &Path) -> String {
    let absolute = path.canonicalize().unwrap_or_else(|_| {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    });
    if let Some(root) = absolute.ancestors().find(|candidate| {
        candidate.join(".git").exists()
            || (candidate.join("notes").is_dir() && candidate.join("AGENTS.md").is_file())
    }) {
        if let Ok(relative) = absolute.strip_prefix(root) {
            return input_safety::sanitize_label_owned(relative.display().to_string());
        }
    }
    display_home_path(&absolute)
}

/// Abbreviate only absolute paths. This is for display; keep the original
/// `Path` for loading, links, and history.
/// A path for display: relative to `$HOME` when below it, with terminal
/// controls in file names replaced (see `input_safety::sanitize_label`).
pub(crate) fn display_home_path(path: &Path) -> String {
    input_safety::sanitize_label_owned(home_relative_path(path))
}

fn home_relative_path(path: &Path) -> String {
    if path.is_absolute() {
        if let Some(home) = env::var_os("HOME") {
            if let Ok(relative) = path.strip_prefix(Path::new(&home)) {
                return if relative.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{}", relative.display())
                };
            }
        }
    }
    path.display().to_string()
}

/// The file to view, as an absolute path so link, editor and Git lookups do
/// not depend on a bare relative name such as `x.org` having a parent.
pub(crate) fn resolve_input_path(
    path: &Path,
    target: Option<&tui::InitialTarget>,
) -> io::Result<PathBuf> {
    let path = &std::path::absolute(path)?;
    if !path.is_dir() {
        return Ok(path.to_owned());
    }
    let Some(tui::InitialTarget::Jump(tui::JumpTarget::Id(id))) = target else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a directory needs --jump id:ORG-ID",
        ));
    };
    // Search every Org file, including hidden and ignored ones, so an ID is
    // found wherever it lives and duplicates cannot hide from the check.
    let output = Command::new("rg")
        .args([
            "--no-config",
            "--no-ignore",
            "--hidden",
            "--glob-case-insensitive",
            "--files-with-matches",
            "--null",
            "--fixed-strings",
            "--glob",
            "*.org",
            "--glob",
            "*.org_archive",
            "--glob",
            "!.git",
            "--",
        ])
        .arg(id)
        .arg(path)
        .output()
        .map_err(|error| {
            io::Error::new(error.kind(), format!("directory lookup needs rg: {error}"))
        })?;
    // Exit code 2 means some path could not be read; matches found elsewhere
    // still count.
    let partial = output.status.code() == Some(2) && !output.stdout.is_empty();
    if !output.status.success() && output.status.code() != Some(1) && !partial {
        return Err(io::Error::other(format!(
            "rg failed while searching {}: {}",
            display_home_path(path),
            input_safety::external_message(&output.stderr)
        )));
    }
    let mut found = Vec::new();
    for candidate in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|bytes| !bytes.is_empty())
    {
        let candidate = PathBuf::from(OsString::from_vec(candidate.to_vec()));
        let bytes = fs::read(&candidate).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{}: {error}", display_home_path(&candidate)),
            )
        })?;
        if tui::org_id_in_file(&String::from_utf8_lossy(&bytes), id)? {
            found.push(candidate);
        }
    }
    found.sort();
    match found.len() {
        0 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Org ID {id:?} not found below {}", display_home_path(path)),
        )),
        1 => Ok(found.remove(0)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Org ID {id:?} occurs in more than one file below {}: {}",
                display_home_path(path),
                found
                    .iter()
                    .map(|file| display_home_path(file))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_input_path;
    use crate::document::ViewKind;
    use crate::tui::{InitialTarget, JumpTarget};
    use std::fs;
    use std::path::Path;

    #[test]
    fn relative_input_paths_become_absolute() {
        use crate::test_fixtures::{fixture, FixtureDir};
        let cwd = std::env::current_dir().unwrap();
        let bare = resolve_input_path(Path::new("x.org"), None).unwrap();
        assert_eq!(bare, cwd.join("x.org"));
        assert_eq!(bare.parent(), Some(cwd.as_path()));
        let dir = FixtureDir::new(&[fixture!("tests/fixtures/lookup/nested/match.org")]);
        // A relative path from the working directory to the fixtures, so the
        // test runs from any directory, not only the checkout.
        let mut relative = std::path::PathBuf::new();
        for _ in cwd.components().skip(1) {
            relative.push("..");
        }
        let relative = relative.join(dir.path().strip_prefix("/").unwrap());
        let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
        let found =
            resolve_input_path(&relative.join("tests/fixtures/lookup"), Some(&target)).unwrap();
        assert!(found.is_absolute());
        assert!(found.ends_with("lookup/nested/match.org"));
    }

    #[test]
    fn directory_lookup_verifies_exact_id_and_rejects_duplicates() {
        use crate::test_fixtures::{fixture, FixtureDir};
        let dir = FixtureDir::new(&[
            fixture!("tests/fixtures/lookup/other.org"),
            fixture!("tests/fixtures/lookup/nested/match.org"),
            fixture!("tests/fixtures/lookup/nested/archive.org_archive"),
            fixture!("tests/fixtures/duplicates/one.org"),
            fixture!("tests/fixtures/duplicates/two.org"),
        ]);
        let fixtures = dir.path().join("tests/fixtures");
        let target = InitialTarget::Jump(JumpTarget::Id("org:lookup-target".into()));
        let found = resolve_input_path(&fixtures.join("lookup"), Some(&target)).unwrap();
        assert!(found.ends_with("lookup/nested/match.org"));
        let archived = InitialTarget::Jump(JumpTarget::Id("org:archive-target".into()));
        let found = resolve_input_path(&fixtures.join("lookup"), Some(&archived)).unwrap();
        assert!(found.ends_with("lookup/nested/archive.org_archive"));
        assert_eq!(ViewKind::of(&found), ViewKind::Org);
        assert!(resolve_input_path(&fixtures.join("lookup"), None).is_err());
        let duplicate = InitialTarget::Jump(JumpTarget::Id("org:duplicate-target".into()));
        assert!(
            resolve_input_path(&fixtures.join("duplicates"), Some(&duplicate))
                .unwrap_err()
                .to_string()
                .contains("more than one file")
        );
    }

    #[test]
    fn directory_lookup_searches_hidden_ignored_and_uppercase_files() {
        let root = std::env::temp_dir().join(format!("ov-id-lookup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join(".ignore"), "ignored.org\n").unwrap();
        let entry = |id: &str| format!("* Entry\n:PROPERTIES:\n:ID: {id}\n:END:\n");
        fs::write(root.join("ignored.org"), entry("org:ignored")).unwrap();
        fs::write(root.join(".hidden/note.org"), entry("org:hidden")).unwrap();
        let mut latin1 = entry("org:upper").into_bytes();
        latin1.extend_from_slice(b"caf\xe9\n");
        fs::write(root.join("NOTE.ORG"), latin1).unwrap();
        fs::write(root.join("a.org"), entry("org:twice")).unwrap();
        fs::write(root.join(".hidden/b.org"), entry("org:twice")).unwrap();
        let lookup = |id: &str| {
            resolve_input_path(&root, Some(&InitialTarget::Jump(JumpTarget::Id(id.into()))))
        };
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(root.join("locked")).unwrap();
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        assert!(lookup("org:ignored").unwrap().ends_with("ignored.org"));
        fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(lookup("org:hidden").unwrap().ends_with(".hidden/note.org"));
        assert!(lookup("org:upper").unwrap().ends_with("NOTE.ORG"));
        let duplicate = lookup("org:twice").unwrap_err().to_string();
        assert!(
            duplicate.contains("a.org") && duplicate.contains(".hidden/b.org"),
            "{duplicate}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
