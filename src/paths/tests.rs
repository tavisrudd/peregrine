use super::{DirectoryPathLabel, capture_startup_paths, home_dir, home_relative_path};
use std::{path::PathBuf, process::Command};

#[test]
fn shared_home_capture_includes_absence_and_leaves_the_child_environment_real() {
    const MARKER: &str = "PERE_STARTUP_HOME_TEST";
    if let Ok(case) = std::env::var(MARKER) {
        if case != "fallback" {
            capture_startup_paths(std::sync::Arc::new(super::StartupPaths::new(
                (case == "captured").then(|| PathBuf::from("/captured-home")),
                None,
                if case == "captured" {
                    Ok(PathBuf::from("/captured-cwd"))
                } else {
                    Err("No such file or directory (os error 2)".to_owned())
                },
                |_| None,
            )));
        }
        // Relative paths resolve against the captured working directory; a
        // captured absence leaves them relative rather than asking again.
        let relative = Path::new("missing/file.org");
        let expected_absolute = match case.as_str() {
            "captured" => PathBuf::from("/captured-cwd/missing/file.org"),
            "absent" => relative.to_owned(),
            _ => std::env::current_dir().unwrap().join(relative),
        };
        assert_eq!(
            super::absolute_from_working_directory(relative),
            expected_absolute
        );
        if case == "captured" {
            // The same normalization as std::path::absolute, against the capture.
            assert_eq!(
                super::absolute_path(Path::new("./a//./b/"))
                    .unwrap()
                    .as_os_str(),
                "/captured-cwd/a/b/"
            );
        }
        if case == "fallback" {
            // Uncaptured, the live directory: byte-for-byte what std gives.
            for input in ["x", "./x", "../x", "a//b/", "."] {
                let input = Path::new(input);
                assert_eq!(
                    super::absolute_path(input).unwrap().as_os_str(),
                    std::path::absolute(input).unwrap().as_os_str(),
                    "{}",
                    input.display()
                );
            }
        }
        if case == "absent" {
            // The startup failure's OS reason, as a live read would report it.
            assert_eq!(
                super::absolute_path(relative).unwrap_err().to_string(),
                "No such file or directory (os error 2)"
            );
        }
        if case == "captured" {
            assert_eq!(
                super::display_path(relative),
                "/captured-cwd/missing/file.org"
            );
            // A file present in the live working directory is still labelled
            // against the captured one: realpath never consults getcwd.
            assert_eq!(
                super::display_path(Path::new("Cargo.toml")),
                "/captured-cwd/Cargo.toml"
            );
        }
        let expected = match case.as_str() {
            "captured" => Some(Path::new("/captured-home")),
            "absent" => None,
            "fallback" => Some(Path::new("/real-environment")),
            _ => unreachable!(),
        };
        assert_eq!(home_dir().as_deref(), expected);
        assert_eq!(
            crate::file_link::map_path(Path::new("/base"), "~/child"),
            expected.map(|home| home.join("child"))
        );
        if let Some(home) = expected {
            let path = home.join("child");
            assert_eq!(home_relative_path(&path), "~/child");
            assert_eq!(DirectoryPathLabel::new(&path, None).text, "~/child");
        }
        assert_eq!(
            std::env::var_os("HOME").as_deref(),
            Some(std::ffi::OsStr::new("/real-environment"))
        );
        return;
    }
    for case in ["captured", "absent", "fallback"] {
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "paths::tests::shared_home_capture_includes_absence_and_leaves_the_child_environment_real", "--nocapture"])
            .env(MARKER, case).env("HOME", "/real-environment").output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
    }
}

#[test]
fn project_root_display_path_is_not_blank() {
    let root = std::env::temp_dir().join(format!("pere-root-label-{}", std::process::id()));
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    assert!(super::display_path(&root).ends_with(name));
    assert_eq!(super::display_path(&root.join("sub")), "sub");
    std::fs::remove_dir_all(&root).unwrap();
}
#[test]
fn directory_path_labels_prove_visible_project_components() {
    let home = Some(std::path::Path::new("/home/test"));
    for (path, root, expected, highlighted) in [
        (
            "/home/test/project",
            Some("/home/test/project"),
            "~/project",
            None,
        ),
        (
            "/home/test/project/deep",
            Some("/home/test/project"),
            "~/project/deep",
            Some("project"),
        ),
        (
            "/elsewhere/project/deep",
            Some("/elsewhere/project"),
            "/elsewhere/project/deep",
            Some("project"),
        ),
        (
            "/home/test/项目/é",
            Some("/home/test/项目"),
            "~/项目/é",
            Some("项目"),
        ),
        (
            "/home/test/project-other",
            Some("/home/test/project"),
            "~/project-other",
            None,
        ),
        (
            "/home/test/proj\x1bect/deep",
            Some("/home/test/proj\x1bect"),
            "~/proj?ect/deep",
            Some("proj?ect"),
        ),
        ("/home/test/deep", Some("/home/test"), "~/deep", None),
        ("/home/test/deep", None, "~/deep", None),
        ("/", None, "/", None),
    ] {
        let label = super::DirectoryPathLabel::with_home(
            std::path::Path::new(path),
            root.map(std::path::Path::new),
            home,
        );
        assert_eq!(label.text, expected);
        assert_eq!(
            label
                .project
                .as_ref()
                .map(|range| &label.text[range.clone()]),
            highlighted
        );
    }
}

use std::fs;
use std::path::Path;

#[test]
fn listing_globs_come_from_the_mode_loaders_extension_list() {
    let command = super::file_listing_command(Path::new("."), false, true);
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let at = args.iter().position(|arg| arg == "--iglob").unwrap();
    let glob = &args[at + 1];
    assert_eq!(
        glob,
        &format!("!**/*.{{{}}}", super::hidden_extensions().join(","))
    );
    assert_eq!(args.iter().filter(|arg| *arg == "--iglob").count(), 1);
}

#[test]
fn rg_listing_skips_hidden_extensions_in_any_case() {
    if !rg_available() {
        return;
    }
    let root = std::env::temp_dir().join(format!("pere-hidden-ext-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    for name in [
        "keep.txt", "keep.svg", "a.png", "b.PYC", "c.elc", "d.beam", "e.Zip",
    ] {
        fs::write(root.join(name), "x").unwrap();
    }
    let output = super::file_listing_command(&root, false, true)
        .output()
        .unwrap();
    let mut listed: Vec<_> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    listed.sort();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(listed, ["keep.svg", "keep.txt"]);
}

pub(crate) fn rg_available() -> bool {
    std::process::Command::new("rg")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

#[test]
fn git_config_candidates_preserve_empty_variables_and_home_fallback() {
    use super::StartupPaths;
    let home = std::path::Path::new("/account");
    for value in [None, Some(std::ffi::OsString::new())] {
        assert_eq!(
            StartupPaths::new(None, Some(home), Err(String::new()), |_| value.clone()).git_config,
            [
                None,
                Some(home.join(".gitconfig")),
                Some(home.join(".config/git/config")),
                Some("/etc/gitconfig".into()),
            ]
        );
        assert_eq!(
            StartupPaths::new(None, None, Err(String::new()), |_| value.clone()).git_config,
            [None, None, None, Some("/etc/gitconfig".into())]
        );
    }
}

#[cfg(unix)]
#[test]
fn passwd_lookup_grows_and_rejects_null_results_and_directories() {
    let mut attempts = 0;
    let home = super::passwd_home(|entry, buffer, found| {
        attempts += 1;
        if attempts == 1 {
            return libc::ERANGE;
        }
        let bytes = b"/account/home\0";
        for (slot, byte) in buffer.iter_mut().zip(bytes) {
            *slot = *byte as libc::c_char;
        }
        entry.pw_dir = buffer.as_mut_ptr();
        *found = entry;
        0
    });
    assert_eq!(attempts, 2);
    assert_eq!(home, Some(PathBuf::from("/account/home")));
    assert_eq!(super::passwd_home(|_, _, _| 0), None);
    assert_eq!(
        super::passwd_home(|entry, _, found| {
            *found = entry;
            0
        }),
        None
    );
}

#[test]
fn absolute_path_matches_the_standard_library_for_absolute_inputs() {
    for path in ["/", "/a/./b", "/a//b/", "//net/x", "///x/../y", "/a/b/."] {
        let path = Path::new(path);
        assert_eq!(
            super::absolute_path(path).unwrap().as_os_str(),
            std::path::absolute(path).unwrap().as_os_str(),
            "{}",
            path.display()
        );
    }
    assert!(super::absolute_path(Path::new("")).is_err());
}
