//! `xref-dumb-jump`: project-wide definition search with per-mode line
//! rules over ripgrep, after the Emacs package of that name. It knows no
//! scope, so it suits names defined at top level; the mode supplies the
//! rule through [`DefinitionRules`](crate::mode::DefinitionRules).

use super::{Answer, Location, XrefBackend, XrefQuery, SEARCH_DEADLINE};
use crate::mode::MajorMode;
use crate::tui::keymap::{Name, NameDisplay};
use crate::worker::{Ended, WorkerPermit};
use serde_json::Value;
use std::{collections::HashSet, path::Path, process::Command};

const RESULT_LIMIT: usize = 80;
/// How many reference lines a lexical search lists.
const REFERENCE_LIMIT: usize = 400;

/// The `core/xref-dumb-jump` backend.
pub(crate) struct DumbJump;

impl XrefBackend for DumbJump {
    fn name(&self) -> Name {
        Name::core("xref-dumb-jump")
    }

    fn applies(&self, mode: &'static MajorMode) -> bool {
        mode.definition_rules().is_some()
    }

    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        search(
            permit,
            &query.root,
            &query.origin,
            query.mode,
            query.origin_line,
            &query.identifier,
        )
        .map(|found| {
            if found.is_empty() {
                Answer::Pass
            } else {
                Answer::Found(found)
            }
        })
    }

    fn references(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        search_references(
            permit,
            &query.root,
            &query.origin,
            query.mode,
            query.origin_line,
            &query.identifier,
        )
        .map(|found| {
            if found.is_empty() {
                Answer::Pass
            } else {
                Answer::Found(found)
            }
        })
    }
}

/// The pattern of a line that defines `identifier` in files of `mode`.
fn definition_pattern(mode: &'static MajorMode, identifier: &str) -> Option<String> {
    Some(mode.definition_rules()?.pattern(&regex::escape(identifier)))
}

/// Standard base64, as rg's JSON output uses for non-UTF-8 data.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.bytes().filter(|byte| *byte != b'=') {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(bytes)
}

fn candidate_from_json(
    line: &str,
    root: &Path,
    name: &str,
    mode: &'static MajorMode,
) -> Option<Location> {
    let event: Value = serde_json::from_str(line).ok()?;
    if event.get("type")?.as_str()? != "match" {
        return None;
    }
    let data = event.get("data")?;
    // rg reports a name that is not UTF-8 as base64 `bytes`.
    let reported = data.get("path")?;
    let filename: std::ffi::OsString = match reported.get("text").and_then(Value::as_str) {
        Some(text) => text.into(),
        None => std::os::unix::ffi::OsStringExt::from_vec(base64_decode(
            reported.get("bytes")?.as_str()?,
        )?),
    };
    let path = Path::new(&filename);
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        root.join(path)
    };
    let line = data.get("line_number")?.as_u64()? as usize;
    let lines = data.get("lines")?;
    let mut decoded;
    let text = match lines.get("text").and_then(Value::as_str) {
        Some(text) => text,
        None => {
            decoded = base64_decode(lines.get("bytes")?.as_str()?)?;
            crate::input_safety::replace_invalid_utf8(&mut decoded);
            std::str::from_utf8(&decoded).ok()?
        }
    };
    let snippet: String = crate::input_safety::sanitize_label(text.trim())
        .chars()
        .take(180)
        .collect();
    Some(Location {
        path,
        line,
        column: super::name_column(text, name, mode),
        snippet,
    })
}

/// Search the project at `root` for definitions of `identifier` in files of
/// the origin's mode, `mode`.
fn search(
    permit: &WorkerPermit,
    root: &Path,
    origin: &Path,
    mode: &'static MajorMode,
    origin_line: usize,
    identifier: &str,
) -> Result<Vec<Location>, String> {
    let pattern = definition_pattern(mode, identifier).ok_or_else(|| {
        format!(
            "No definition rule for {}",
            mode.name.render(NameDisplay::Qualified)
        )
    })?;
    run_search(
        permit,
        root,
        origin,
        mode,
        origin_line,
        identifier,
        &["--max-count=8"],
        &pattern,
        RESULT_LIMIT,
    )
}

/// Search the project at `root` for every line naming `identifier` as a
/// whole symbol in files of `mode`: lexical references, from text alone.
fn search_references(
    permit: &WorkerPermit,
    root: &Path,
    origin: &Path,
    mode: &'static MajorMode,
    origin_line: usize,
    identifier: &str,
) -> Result<Vec<Location>, String> {
    // The generic search puts every backend's references in reading order.
    run_search(
        permit,
        root,
        origin,
        mode,
        origin_line,
        identifier,
        &["--fixed-strings", "--word-regexp"],
        identifier,
        REFERENCE_LIMIT,
    )
}

/// Runs `rg` with `pattern` and `extra` arguments over `mode`'s files under
/// `root`, keeping lines where `identifier` stands as a whole symbol, up to
/// `limit`, ordered from the origin outward.
#[allow(clippy::too_many_arguments)] // The two searches' shared inputs; a struct would only rename them.
fn run_search(
    permit: &WorkerPermit,
    root: &Path,
    origin: &Path,
    mode: &'static MajorMode,
    origin_line: usize,
    identifier: &str,
    extra: &[&str],
    pattern: &str,
    limit: usize,
) -> Result<Vec<Location>, String> {
    let mut command = Command::new("rg");
    command
        .args(extra)
        .args([
            "--json",
            "--case-sensitive",
            "--line-number",
            "--max-columns=400",
            "--max-columns-preview",
            "--max-filesize=2M",
        ])
        .args(
            crate::mode::file_globs(mode)
                .iter()
                .map(|glob| format!("--glob={glob}")),
        )
        // Ripgrep's last matching glob wins, including over ignore files.
        // Generated directories stay excluded after mode-specific inclusions.
        .args([
            "--glob=!**/target/**",
            "--glob=!**/node_modules/**",
            "--glob=!**/result/**",
        ])
        .arg("--")
        .arg(pattern)
        .arg(root);
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    // Parse whole lines as they stream in; stop `rg` once the list is full.
    let output = permit
        .run_streaming(&mut command, SEARCH_DEADLINE, |chunk| {
            pending.extend_from_slice(chunk);
            let mut start = 0;
            while let Some(end) = pending[start..].iter().position(|byte| *byte == b'\n') {
                let line = String::from_utf8_lossy(&pending[start..start + end]);
                if let Some(candidate) = candidate_from_json(&line, root, identifier, mode)
                    .filter(|candidate| candidate.column.is_some())
                {
                    if seen.insert((candidate.path.clone(), candidate.line)) {
                        candidates.push(candidate);
                    }
                }
                start += end + 1;
                if candidates.len() >= limit {
                    return false;
                }
            }
            pending.drain(..start);
            true
        })
        .map_err(|error| format!("Could not start rg: {error}"))?;
    match output.ended {
        Ended::Cancelled => return Err("Definition search cancelled".to_owned()),
        Ended::TimedOut if candidates.is_empty() => {
            return Err("Definition search timed out".to_owned())
        }
        Ended::Exited(status)
            if !status.success() && status.code() != Some(1) && candidates.is_empty() =>
        {
            return Err(format!("rg exited with {status}"));
        }
        _ => {}
    }
    candidates.sort_by_key(|candidate| {
        (
            candidate.path != origin,
            candidate.path != origin || candidate.line > origin_line,
            candidate.line.abs_diff(origin_line),
            candidate.path.clone(),
        )
    });
    Ok(candidates)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::{EMACS_LISP_MODE, RUST_MODE};
    use crate::worker::WorkerJob;
    use regex::Regex;
    use std::{path::PathBuf, sync::Arc};

    #[test]
    fn rg_snippets_lose_terminal_controls() {
        let line = r#"{"type":"match","data":{"path":{"text":"evil.rs"},"lines":{"text":"fn x() {} // \u001b]2;PWNED\u0007\ttail\r\n"},"line_number":3}}"#;
        let candidate = candidate_from_json(line, Path::new("/repo"), "x", &RUST_MODE).unwrap();
        assert_eq!(candidate.snippet, "fn x() {} // ?]2;PWNED? tail");
    }

    #[test]
    fn byte_snippets_keep_candidates_and_use_shared_safe_display() {
        use std::os::unix::ffi::OsStrExt;
        for path in [
            serde_json::json!({"text": "ordinary.rs"}),
            serde_json::json!({"bytes": "Y2Fm6S5ycw=="}),
        ] {
            let event = serde_json::json!({
                "type": "match",
                "data": {
                    "path": path,
                    "lines": {"bytes": "Zm4gbmVlZGxlKCkge30gLy8g/wkbXTI7QkFEByDChSDigK4NCg=="},
                    "line_number": 7,
                }
            });
            let candidate =
                candidate_from_json(&event.to_string(), Path::new("/repo"), "needle", &RUST_MODE)
                    .unwrap();
            let expected = if path.get("text").is_some() {
                b"/repo/ordinary.rs".as_slice()
            } else {
                b"/repo/caf\xe9.rs".as_slice()
            };
            assert_eq!(candidate.path.as_os_str().as_bytes(), expected);
            assert_eq!(candidate.line, 7);
            assert_eq!(candidate.snippet, "fn needle() {} // ? ?]2;BAD? ? ?");
        }
    }

    #[test]
    fn definition_search_retains_real_byte_snippets() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-xref-bytes-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let byte_path = root.join("byte_comment.rs");
        std::fs::write(
            &byte_path,
            b"// header\nfn needle() { /* \xff \xce\xbb */ }\n",
        )
        .unwrap();
        let ordinary = root.join("ordinary.rs");
        std::fs::write(&ordinary, "fn needle() {} // Unicode λ\n").unwrap();
        let search_root = root.clone();
        let origin = ordinary.clone();
        let found = WorkerJob::spawn_with_deadline(
            "Byte definition regression",
            SEARCH_DEADLINE,
            move |permit| search(permit, &search_root, &origin, &RUST_MODE, 1, "needle"),
        )
        .wait_result()
        .unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
        let bytes = found
            .iter()
            .find(|candidate| candidate.path == byte_path)
            .unwrap();
        assert_eq!(bytes.line, 2);
        assert_eq!(bytes.snippet, "fn needle() { /* ? λ */ }");
        let text = found
            .iter()
            .find(|candidate| candidate.path == ordinary)
            .unwrap();
        assert_eq!(text.line, 1);
        assert_eq!(text.snippet, "fn needle() {} // Unicode λ");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rules_are_definition_shaped() {
        let rust = definition_pattern(&RUST_MODE, "run").unwrap();
        let re = Regex::new(&rust).unwrap();
        assert!(re.is_match("pub(crate) async fn run() {}"));
        assert!(!re.is_match("let run = 1;"));
        let elisp = Regex::new(&definition_pattern(&EMACS_LISP_MODE, "ov-open").unwrap()).unwrap();
        assert!(elisp.is_match("(defun ov-open (file) file)"));
        // A Lisp name may end in punctuation and must not match a longer one.
        let starred =
            Regex::new(&definition_pattern(&EMACS_LISP_MODE, "ov-open*").unwrap()).unwrap();
        assert!(starred.is_match("(defun ov-open* (file) file)"));
        assert!(starred.is_match("(defvar ov-open*)"));
        assert!(!elisp.is_match("(defun ov-open-file (file) file)"));
    }

    #[test]
    fn lexical_references_list_whole_symbols() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-xref-refs-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let origin = root.join("b.rs");
        std::fs::write(
            root.join("a.rs"),
            "fn x() { make_item(); }\nfn y() { make_item_too(); }\n",
        )
        .unwrap();
        std::fs::write(
            &origin,
            "fn z() {}\npub fn make_item() {}\nfn w() { make_item() }\n",
        )
        .unwrap();
        let found = search_references(
            &WorkerPermit::for_test(),
            &root,
            &origin,
            &RUST_MODE,
            3,
            "make_item",
        )
        .unwrap();
        let mut places: Vec<_> = found
            .iter()
            .map(|at| {
                (
                    at.path.file_name().unwrap().to_string_lossy().into_owned(),
                    at.line,
                    at.column,
                )
            })
            .collect();
        places.sort();
        assert_eq!(
            places,
            [
                ("a.rs".to_owned(), 1, Some(10)),
                ("b.rs".to_owned(), 2, Some(8)),
                ("b.rs".to_owned(), 3, Some(10)),
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rg_finds_project_definition_without_matching_uses() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-xref-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let origin = root.join("caller.rs");
        let definition = root.join("definition.rs");
        std::fs::write(&origin, "fn caller() { make_item(); }\n").unwrap();
        std::fs::write(&definition, "pub(crate) fn make_item() {}\n").unwrap();
        std::fs::write(root.join("other.rs"), "struct Make_item;\n").unwrap();
        let found = search(
            &WorkerPermit::for_test(),
            &root,
            &origin,
            &RUST_MODE,
            1,
            "make_item",
        )
        .unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].path, definition);
        assert_eq!(found[0].line, 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn definition_search_excludes_generated_directories_after_mode_globs() {
        if Command::new("rg").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ov-xref-exclusions-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join(".gitignore"),
            "target/\nnode_modules/\nresult/\nignored.rs\n",
        )
        .unwrap();
        let paths = [
            "ordinary.rs",
            "ignored.rs",
            "nested/ordinary_nested.rs",
            "target/generated.rs",
            "node_modules/dependency.rs",
            "result/result.rs",
            "nested/target/generated.rs",
            "nested/node_modules/dependency.rs",
            "nested/result/result.rs",
            "nested/deeper/target/generated.rs",
        ];
        for path in paths {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "fn needle() {}\n").unwrap();
        }
        std::fs::write(root.join("not_rust.txt"), "fn needle() {}\n").unwrap();
        let cwd = std::env::current_dir().unwrap();
        let mut relative = PathBuf::new();
        for component in cwd.components() {
            if matches!(component, std::path::Component::Normal(_)) {
                relative.push("..");
            }
        }
        relative.push(root.strip_prefix("/").unwrap());
        // Repeat without ignores: explicit exclusions must stand on their own.
        for ignored in [true, false] {
            if !ignored {
                std::fs::remove_file(root.join(".gitignore")).unwrap();
            }
            for search_root in [&root, &relative] {
                let search_root = search_root.clone();
                let absolute_root = search_root.is_absolute();
                let origin = root.join("ordinary.rs");
                let found = WorkerJob::spawn_with_deadline(
                    "Definition exclusion regression",
                    SEARCH_DEADLINE,
                    move |permit| search(permit, &search_root, &origin, &RUST_MODE, 1, "needle"),
                )
                .wait_result()
                .unwrap();
                if absolute_root {
                    let mut paths: Vec<_> = found
                        .iter()
                        .map(|candidate| candidate.path.clone())
                        .collect();
                    paths.sort();
                    let mut expected = vec![
                        root.join("ordinary.rs"),
                        root.join("ignored.rs"),
                        root.join("nested/ordinary_nested.rs"),
                    ];
                    expected.sort();
                    assert_eq!(paths, expected);
                }
                let mut names: Vec<_> = found
                    .iter()
                    .map(|candidate| {
                        candidate
                            .path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                names.sort();
                assert_eq!(names, ["ignored.rs", "ordinary.rs", "ordinary_nested.rs"]);
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Times definition searches over this repository from `src/tui.rs`,
    /// with point on each name's first whole occurrence there:
    /// `cargo test --release dumb_jump_cost -- --ignored --nocapture`.
    /// `OV_DUMB_JUMP_NAMES` (comma-separated) and `OV_DUMB_JUMP_ROUNDS`
    /// override the defaults.
    #[test]
    #[ignore]
    fn dumb_jump_cost() {
        let var = |name: &str| std::env::var(name).ok();
        let names = var("OV_DUMB_JUMP_NAMES")
            .unwrap_or_else(|| "poll,Location,search,run_core,MajorMode,core,len".into());
        let rounds: usize = var("OV_DUMB_JUMP_ROUNDS").map_or(9, |rounds| rounds.parse().unwrap());
        let origin = std::fs::canonicalize("src/tui.rs").unwrap();
        let root = std::fs::canonicalize(".").unwrap();
        let text = std::fs::read_to_string(&origin).unwrap();
        let source = Arc::new(crate::resource::ResourceBytes::new(
            text.as_bytes().to_vec(),
        ));
        for name in names.split(',') {
            let point = text
                .match_indices(name)
                .map(|(at, _)| at)
                .find(|at| {
                    let line_start = text[..*at].rfind('\n').map_or(0, |end| end + 1);
                    let line_end = text[*at..].find('\n').map_or(text.len(), |end| at + end);
                    super::super::name_column(&text[line_start..line_end], name, &RUST_MODE)
                        == Some(text[line_start..*at].chars().count() + 1)
                })
                .unwrap_or(0);
            let query = XrefQuery {
                identifier: name.to_owned(),
                origin: origin.clone(),
                origin_line: text[..point].matches('\n').count() + 1,
                mode: &RUST_MODE,
                root: root.clone(),
                source: Some(Arc::clone(&source)),
                point: Some(point),
            };
            let mut times = Vec::new();
            let mut found = 0;
            for _ in 0..rounds {
                let started = std::time::Instant::now();
                let answer = DumbJump
                    .definitions(&query, &WorkerPermit::for_test())
                    .unwrap();
                times.push(started.elapsed());
                found = match answer {
                    Answer::Found(locations) => locations.len(),
                    _ => 0,
                };
            }
            times.sort();
            println!(
                "{name}: median {:?}, max {:?}, {found} found",
                times[times.len() / 2],
                times[times.len() - 1]
            );
        }
    }

    #[test]
    fn a_non_utf8_file_name_is_kept_as_bytes() {
        // "caf\xe9.rs" in base64.
        let line = r#"{"type":"match","data":{"path":{"bytes":"Y2Fm6S5ycw=="},"lines":{"text":"fn x() {}\n"},"line_number":1}}"#;
        let candidate = candidate_from_json(line, Path::new("/repo"), "x", &RUST_MODE).unwrap();
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(candidate.path.as_os_str().as_bytes(), b"/repo/caf\xe9.rs");
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
    }
}
