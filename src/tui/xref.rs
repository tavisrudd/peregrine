//! A deliberately small, lazy xref backend: project-scoped definition rules
//! over ripgrep, with a candidate panel shared by source buffers.

use super::async_open::{Ended, WorkerJob, WorkerPermit};
use super::keymap::NameDisplay;
use super::{
    canvas::Canvas,
    first_visible_match, fixed_panel_rows,
    search_ui::{self, draw_query_prompt, draw_result, SearchSelection},
    selection_counter,
    window::FrameLayout,
    SourceView, SEARCH_PROMPT_STYLE,
};
use crate::document::project_root;
use crate::mode::MajorMode;
use crate::paths::display_home_path;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const RESULT_LIMIT: usize = 80;
/// A definition search stops at this deadline and shows what it found.
const SEARCH_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Candidate {
    pub(super) path: PathBuf,
    pub(super) line: usize,
    pub(super) snippet: String,
}

impl Candidate {
    pub(super) fn link(&self) -> String {
        format!("file:{}::{}", self.path.display(), self.line)
    }
}

pub(super) enum Action {
    Keep,
    Cancel,
    Open(Candidate),
}

pub(super) struct XrefPicker {
    root: PathBuf,
    origin: PathBuf,
    /// The origin buffer's major mode, whose files and definition rule the
    /// search uses.
    mode: &'static MajorMode,
    origin_line: usize,
    query: String,
    cursor: usize,
    dirty: bool,
    results: Vec<Candidate>,
    selected: usize,
    error: Option<String>,
    /// The running search; dropping it kills its `rg`.
    job: Option<WorkerJob<Vec<Candidate>>>,
}

impl SearchSelection for XrefPicker {
    fn match_count(&self) -> usize {
        self.results.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn select_index(&mut self, index: usize) {
        self.selected = index;
    }
}

fn identifier_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn identifier_at(line: &str, column: usize) -> Option<&str> {
    let chars: Vec<_> = line.char_indices().collect();
    let index = column.saturating_sub(1).min(chars.len().saturating_sub(1));
    let mut index = index;
    if !chars.get(index).is_some_and(|(_, ch)| identifier_char(*ch)) && index > 0 {
        index -= 1;
    }
    if !chars.get(index).is_some_and(|(_, ch)| identifier_char(*ch)) {
        return None;
    }
    let mut start = index;
    while start > 0 && identifier_char(chars[start - 1].1) {
        start -= 1;
    }
    let mut end = index + 1;
    while end < chars.len() && identifier_char(chars[end].1) {
        end += 1;
    }
    Some(&line[chars[start].0..chars.get(end).map_or(line.len(), |(byte, _)| *byte)])
}

fn inferred_identifier(line: &str, column: Option<usize>) -> String {
    if let Some(symbol) = column.and_then(|column| identifier_at(line, column)) {
        return symbol.to_owned();
    }
    let call = Regex::new(r"([\p{L}_][\p{L}\p{N}_]*)\s*\(").unwrap();
    for capture in call.captures_iter(line) {
        let symbol = &capture[1];
        if !matches!(
            symbol,
            "if" | "while" | "for" | "match" | "switch" | "catch"
        ) {
            return symbol.to_owned();
        }
    }
    let declaration = Regex::new(
        r"\b(?:fn|def|class|struct|enum|trait|type|interface|function|defun|defvar|defmacro)\s+([\p{L}_][\p{L}\p{N}_]*)",
    )
    .unwrap();
    declaration
        .captures(line)
        .map(|capture| capture[1].to_owned())
        .unwrap_or_default()
}

/// The pattern of a line that defines `identifier` in files of `mode`.
fn definition_pattern(mode: &'static MajorMode, identifier: &str) -> Option<String> {
    Some(mode.definitions()?.pattern(&regex::escape(identifier)))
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

fn candidate_from_json(line: &str, root: &Path) -> Option<Candidate> {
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
    Some(Candidate {
        path,
        line,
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
) -> Result<Vec<Candidate>, String> {
    let pattern = definition_pattern(mode, identifier).ok_or_else(|| {
        format!(
            "No definition rule for {}",
            mode.name.render(NameDisplay::Qualified)
        )
    })?;
    let mut command = Command::new("rg");
    command
        .args([
            "--json",
            "--case-sensitive",
            "--line-number",
            "--max-count=8",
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
                if let Some(candidate) = candidate_from_json(&line, root) {
                    if seen.insert((candidate.path.clone(), candidate.line)) {
                        candidates.push(candidate);
                    }
                }
                start += end + 1;
                if candidates.len() >= RESULT_LIMIT {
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

impl XrefPicker {
    pub(super) fn new(view: &SourceView) -> Self {
        let (origin, origin_line, column, text) = view.xref_context();
        let origin = origin.canonicalize().unwrap_or(origin);
        let root = project_root(&origin)
            .or_else(|| origin.parent().map(Path::to_owned))
            .unwrap_or_else(|| PathBuf::from("."));
        let query = inferred_identifier(&text, column);
        let mut picker = Self {
            root,
            origin,
            mode: view.major_mode,
            origin_line,
            cursor: query.len(),
            query,
            dirty: false,
            results: Vec::new(),
            selected: 0,
            error: None,
            job: None,
        };
        picker.submit();
        picker
    }

    fn submit(&mut self) {
        self.job = None;
        self.results.clear();
        self.selected = 0;
        self.dirty = false;
        if self.query.is_empty() {
            self.error = None;
            return;
        }
        if !self
            .query
            .chars()
            .all(|ch| identifier_char(ch) || ch == '-')
        {
            self.error = Some("Enter one identifier to search".to_owned());
            return;
        }
        self.error = None;
        let root = self.root.clone();
        let origin = self.origin.clone();
        let mode = self.mode;
        let origin_line = self.origin_line;
        let query = self.query.clone();
        self.job = Some(WorkerJob::spawn_with_deadline(
            "Definition search",
            SEARCH_DEADLINE,
            move |permit| search(permit, &root, &origin, mode, origin_line, &query),
        ));
    }

    fn invalidate_query(&mut self) {
        self.job = None;
        self.results.clear();
        self.selected = 0;
        self.error = None;
        self.dirty = true;
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(result) = self.job.as_ref().and_then(WorkerJob::poll) else {
            return false;
        };
        self.job = None;
        match result {
            Ok(candidates) => {
                self.error = candidates
                    .is_empty()
                    .then(|| format!("No definition found for {}", self.query));
                self.results = candidates;
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    pub(super) fn error_message(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn waiting(&self) -> bool {
        self.job.is_some()
    }

    pub(super) fn unique_result(&self) -> Option<Candidate> {
        (!self.dirty && self.results.len() == 1).then(|| self.results[0].clone())
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        fixed_panel_rows(height, 10)
    }

    pub(super) fn handle(&mut self, event: Event, layout: FrameLayout) -> Action {
        let panel = layout.frame_panel();
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc
                    || key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('g')
                {
                    return Action::Cancel;
                }
                if key.code == KeyCode::Enter {
                    if self.dirty || self.results.is_empty() && !self.waiting() {
                        self.submit();
                    } else if let Some(candidate) = self.results.get(self.selected) {
                        return Action::Open(candidate.clone());
                    }
                    return Action::Keep;
                }
                if let Some(last) = search_ui::selection_key_endpoint(key) {
                    self.select_endpoint(last);
                    return Action::Keep;
                }
                if let Some(direction) = search_ui::selection_key_direction(key) {
                    self.step(direction, search_ui::selection_key_wrap(key));
                    return Action::Keep;
                }
                if let Some(pages) = search_ui::page_key_direction(key) {
                    self.page(pages, panel.candidates.height);
                    return Action::Keep;
                }
                // The shared minibuffer editing keys, as in every menu.
                if super::source_view::edit_query(&mut self.query, &mut self.cursor, key)
                    == super::source_view::QueryEdit::Changed
                {
                    self.invalidate_query();
                }
            }
            Event::Mouse(mouse) => {
                self.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    panel.candidates.y,
                    panel.candidates.height,
                );
            }
            _ => {}
        }
        Action::Keep
    }

    pub(super) fn draw(&self, canvas: &mut Canvas, layout: FrameLayout) -> io::Result<()> {
        let panel = layout.frame_panel();
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  Definition: \x1b[0m",
            selection_counter(self.selected, self.results.len(), 99_999),
        );
        draw_query_prompt(
            canvas,
            panel.prompt.y,
            &prompt,
            &self.query,
            self.cursor,
            panel.prompt.width,
        );
        let first = first_visible_match(self.results.len(), self.selected, panel.candidates.height);
        for row in 0..panel.candidates.height {
            let text = if let Some(candidate) = self.results.get(first + row) {
                let file = candidate
                    .path
                    .strip_prefix(&self.root)
                    .unwrap_or(&candidate.path);
                format!(
                    "{}{}:{}\x1b[0m  {}",
                    super::faces::XREF_LOCATION,
                    display_home_path(file),
                    candidate.line,
                    candidate.snippet
                )
            } else {
                String::new()
            };
            draw_result(
                canvas,
                panel.candidates.y + row,
                &text,
                panel.candidates.width.saturating_sub(1),
                first + row == self.selected && first + row < self.results.len(),
                &[],
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::{EMACS_LISP_MODE, RUST_MODE};
    use crate::tui::{window::PanelRequest, ScreenSize};

    #[test]
    fn rg_snippets_lose_terminal_controls() {
        let line = r#"{"type":"match","data":{"path":{"text":"evil.rs"},"lines":{"text":"fn x() {} // \u001b]2;PWNED\u0007\ttail\r\n"},"line_number":3}}"#;
        let candidate = candidate_from_json(line, Path::new("/repo")).unwrap();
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
            let candidate = candidate_from_json(&event.to_string(), Path::new("/repo")).unwrap();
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
    fn infer_at_column_and_from_call() {
        assert_eq!(
            identifier_at("let value = make_item();", 19),
            Some("make_item")
        );
        assert_eq!(
            inferred_identifier("let value = make_item();", None),
            "make_item"
        );
        assert_eq!(inferred_identifier("pub struct Widget {", None), "Widget");
    }

    #[test]
    fn rules_are_definition_shaped() {
        let rust = definition_pattern(&RUST_MODE, "run").unwrap();
        let re = Regex::new(&rust).unwrap();
        assert!(re.is_match("pub(crate) async fn run() {}"));
        assert!(!re.is_match("let run = 1;"));
        let elisp = Regex::new(&definition_pattern(&EMACS_LISP_MODE, "ov-open").unwrap()).unwrap();
        assert!(elisp.is_match("(defun ov-open (file) file)"));
    }

    #[test]
    fn named_endpoints_select_xref_results_without_editing_the_query() {
        use super::super::keymap::{Command, Keymap, Mode, Resolution};
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let mut picker = XrefPicker {
            root: PathBuf::from("/repo"),
            origin: PathBuf::from("/repo/caller.rs"),
            mode: &RUST_MODE,
            origin_line: 1,
            query: "make_item".into(),
            cursor: 4,
            dirty: false,
            results: (0..3)
                .map(|line| Candidate {
                    path: PathBuf::from(format!("/repo/file{line}.rs")),
                    line: line + 1,
                    snippet: format!("fn make_item_{line}() {{}}"),
                })
                .collect(),
            selected: 1,
            error: None,
            job: None,
        };
        let query = picker.query.clone();
        let cursor = picker.cursor;
        let mut map = Keymap::document_defaults();
        map.set_modes(&RUST_MODE, &[Mode::Minibuffer, Mode::Xref], &[]);
        let mut press_endpoint = |code, command| {
            assert_eq!(
                map.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                Resolution::Command(command)
            );
            let Event::Key(key) =
                super::super::visibility_dispatch::palette_event(command).unwrap()
            else {
                panic!("xref endpoint did not adapt to a key event");
            };
            picker.handle(Event::Key(key), picker_layout(&picker, 24));
            picker.selected
        };
        assert_eq!(press_endpoint(KeyCode::Home, Command::SelectionStart), 0);
        assert_eq!(press_endpoint(KeyCode::End, Command::SelectionEnd), 2);
        assert_eq!(picker.query, query);
        assert_eq!(picker.cursor, cursor);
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

    fn test_picker(query: &str) -> XrefPicker {
        XrefPicker {
            root: PathBuf::from("/repo"),
            origin: PathBuf::from("/repo/a.rs"),
            mode: &RUST_MODE,
            origin_line: 1,
            query: query.to_owned(),
            cursor: query.len(),
            dirty: false,
            results: Vec::new(),
            selected: 0,
            error: None,
            job: None,
        }
    }

    fn picker_layout(picker: &XrefPicker, height: usize) -> FrameLayout {
        FrameLayout::single(
            ScreenSize { width: 80, height },
            PanelRequest {
                active: true,
                rows: picker.rows(height),
            },
            1,
        )
    }

    #[test]
    fn xref_draws_into_the_resolved_frame_candidate_rect() {
        for (height, expected_rows) in [(4, 0), (6, 1), (30, 10)] {
            let mut picker = test_picker("symbol");
            picker.results = (0..12)
                .map(|index| Candidate {
                    path: PathBuf::from("/repo/definitions.rs"),
                    line: index + 1,
                    snippet: format!("fn symbol_{index}() {{}}"),
                })
                .collect();
            let layout = picker_layout(&picker, height);
            let panel = layout.frame_panel();
            assert_eq!(panel.candidates.height, expected_rows);
            if panel.candidates.height > 0 {
                assert!(panel.candidates.y + panel.candidates.height <= layout.echo.y);
            }
            if height == 30 {
                // The old viewport-derived row was 20; the frame's reserved
                // prompt and echo place this candidate panel at row 19.
                assert_eq!(panel.candidates.y, 19);
            }

            let mut canvas = Canvas::new(80, height);
            picker.draw(&mut canvas, layout).unwrap();
            for row in 0..expected_rows {
                assert!(
                    crate::tui::strip_ansi(&canvas.row_text(panel.candidates.y + row))
                        .contains(&format!("symbol_{row}")),
                    "candidate row {row} was not drawn in the resolved panel at height {height}"
                );
            }
        }
    }

    #[test]
    fn the_prompt_takes_the_shared_minibuffer_editing_keys() {
        let key = |code, modifiers| Event::Key(crossterm::event::KeyEvent::new(code, modifiers));
        let mut picker = test_picker("make_item value");
        picker.handle(
            key(KeyCode::Char('a'), KeyModifiers::CONTROL),
            picker_layout(&picker, 30),
        );
        assert_eq!(picker.cursor, 0);
        picker.handle(
            key(KeyCode::Char('f'), KeyModifiers::ALT),
            picker_layout(&picker, 30),
        );
        assert_eq!(picker.cursor, "make_item".len());
        picker.handle(
            key(KeyCode::Char('k'), KeyModifiers::CONTROL),
            picker_layout(&picker, 30),
        );
        assert_eq!(picker.query, "make_item");
        assert!(picker.dirty);
        picker.handle(
            key(KeyCode::Char('w'), KeyModifiers::CONTROL),
            picker_layout(&picker, 30),
        );
        assert_eq!(picker.query, "");
        picker.handle(
            key(KeyCode::Char('x'), KeyModifiers::NONE),
            picker_layout(&picker, 30),
        );
        assert_eq!(picker.query, "x");
        picker.results = vec![
            Candidate {
                path: PathBuf::from("/repo/a.rs"),
                line: 1,
                snippet: String::new(),
            },
            Candidate {
                path: PathBuf::from("/repo/b.rs"),
                line: 2,
                snippet: String::new(),
            },
        ];
        picker.handle(
            key(KeyCode::Char('n'), KeyModifiers::CONTROL),
            picker_layout(&picker, 30),
        );
        assert_eq!(picker.selected, 1);
        picker.handle(
            key(KeyCode::Char('p'), KeyModifiers::CONTROL),
            picker_layout(&picker, 30),
        );
        assert_eq!(picker.selected, 0);
    }

    #[test]
    fn results_page_wheel_and_click_like_every_picker() {
        let key = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));
        let mouse = |kind, row| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column: 2,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let mut picker = test_picker("item");
        picker.results = (1..=30)
            .map(|line| Candidate {
                path: PathBuf::from("/repo/a.rs"),
                line,
                snippet: String::new(),
            })
            .collect();
        let height = 30;
        let layout = picker_layout(&picker, height);
        let rows = layout.frame_panel().candidates.height;
        picker.handle(key(KeyCode::PageDown), layout);
        assert_eq!(picker.selected, rows.div_ceil(2));
        picker.handle(key(KeyCode::PageUp), layout);
        assert_eq!(picker.selected, 0);
        let panel = layout.frame_panel().candidates.y as u16;
        picker.handle(
            mouse(crossterm::event::MouseEventKind::ScrollDown, panel),
            layout,
        );
        assert_eq!(picker.selected, 1);
        picker.handle(
            mouse(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                panel + 2,
            ),
            layout,
        );
        assert_eq!(picker.selected, 2);
        // A click below the last result selects nothing, as in every picker.
        picker.results.truncate(3);
        picker.selected = 0;
        picker.handle(
            mouse(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                panel + 5,
            ),
            layout,
        );
        assert_eq!(picker.selected, 0);
    }

    #[test]
    fn tiny_panel_input_uses_candidate_bounds_and_keeps_page_steps() {
        let mouse = |kind, row| {
            Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column: 2,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let page = |code| Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE));

        for (height, candidate_rows) in [(4, 0), (6, 1)] {
            let mut picker = test_picker("item");
            picker.results = (0..3)
                .map(|line| Candidate {
                    path: PathBuf::from("/repo/a.rs"),
                    line: line + 1,
                    snippet: format!("item_{line}"),
                })
                .collect();
            picker.selected = 0;
            let layout = picker_layout(&picker, height);
            let panel = layout.frame_panel();
            assert_eq!(panel.candidates.height, candidate_rows);

            for row in [panel.modeline.y, panel.prompt.y, layout.echo.y] {
                picker.handle(
                    mouse(crossterm::event::MouseEventKind::ScrollDown, row as u16),
                    layout,
                );
                picker.handle(
                    mouse(
                        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                        row as u16,
                    ),
                    layout,
                );
                assert_eq!(picker.selected, 0, "non-candidate row selected a result");
            }

            if candidate_rows == 0 {
                picker.handle(
                    mouse(
                        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                        panel.candidates.y as u16,
                    ),
                    layout,
                );
                assert_eq!(picker.selected, 0);
            } else {
                picker.handle(
                    mouse(
                        crossterm::event::MouseEventKind::ScrollDown,
                        panel.candidates.y as u16,
                    ),
                    layout,
                );
                assert_eq!(picker.selected, 1);
            }

            picker.selected = 0;
            picker.handle(page(KeyCode::PageDown), layout);
            assert_eq!(picker.selected, 1);
            picker.handle(page(KeyCode::PageUp), layout);
            assert_eq!(picker.selected, 0);
        }
    }

    #[test]
    fn warmed_xref_draw_retains_its_measured_allocation_count() {
        const FRAMES: usize = 32;
        let mut picker = test_picker("make_item");
        picker.results.push(Candidate {
            path: PathBuf::from("/repo/definition.rs"),
            line: 12,
            snippet: "pub fn make_item() {}".to_owned(),
        });
        let layout = picker_layout(&picker, 30);
        let mut canvas = Canvas::new(80, 30);
        canvas.begin_frame(80, 30);
        picker.draw(&mut canvas, layout).unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..FRAMES {
                canvas.begin_frame(80, 30);
                picker.draw(&mut canvas, layout).unwrap();
            }
        });
        assert_eq!(allocations, FRAMES as u64 * 11);
    }

    #[test]
    fn a_non_utf8_file_name_is_kept_as_bytes() {
        // "caf\xe9.rs" in base64.
        let line = r#"{"type":"match","data":{"path":{"bytes":"Y2Fm6S5ycw=="},"lines":{"text":"fn x() {}\n"},"line_number":1}}"#;
        let candidate = candidate_from_json(line, Path::new("/repo")).unwrap();
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(candidate.path.as_os_str().as_bytes(), b"/repo/caf\xe9.rs");
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
    }
}
