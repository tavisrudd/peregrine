//! A deliberately small, lazy xref backend: project-scoped definition rules
//! over ripgrep, with a candidate panel shared by source buffers.

use super::{
    clip_ansi, first_visible_match, fixed_panel_rows, half_page, paint_search_prompt,
    paint_search_row, previous_char_boundary, search_prompt, selection_counter, typed_char,
    PanelRows, SourceView, SEARCH_PROMPT_STYLE,
};
use crate::display_home_path;
use crate::document::project_root;
use crossterm::{
    cursor::MoveTo,
    event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind},
    queue,
    style::Print,
};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashSet,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc,
    },
    thread,
};

const RESULT_LIMIT: usize = 80;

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
    origin_line: usize,
    query: String,
    cursor: usize,
    dirty: bool,
    results: Vec<Candidate>,
    selected: usize,
    error: Option<String>,
    receiver: Option<Receiver<Result<Vec<Candidate>, String>>>,
    cancelled: Arc<AtomicBool>,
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

fn definition_pattern(extension: &str, identifier: &str) -> Option<String> {
    let name = regex::escape(identifier);
    let rule = match extension {
        "rs" => format!(
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:fn|struct|enum|trait|type|const|static|mod)\s+{name}\b"
        ),
        "py" => format!(r"^\s*(?:async\s+)?(?:def|class)\s+{name}\b"),
        "el" => format!(
            r"^\s*\((?:cl-)?(?:defun|defmacro|defsubst|defvar|defconst|defcustom|defgroup|defface|define-minor-mode|use-package)\s+{name}\b"
        ),
        "go" => format!(r"^\s*(?:func\s+(?:\([^)]*\)\s*)?|type\s+|var\s+|const\s+){name}\b"),
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => format!(
            r"^\s*(?:(?:export|default|declare|async)\s+)*(?:function|class|interface|type|const|let|var)\s+{name}\b"
        ),
        _ => return None,
    };
    Some(rule)
}

fn candidate_from_json(line: &str, root: &Path) -> Option<Candidate> {
    let event: Value = serde_json::from_str(line).ok()?;
    if event.get("type")?.as_str()? != "match" {
        return None;
    }
    let data = event.get("data")?;
    let filename = data.get("path")?.get("text")?.as_str()?;
    let path = Path::new(filename);
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        root.join(path)
    };
    let line = data.get("line_number")?.as_u64()? as usize;
    let snippet: String =
        crate::input_safety::sanitize_label(data.get("lines")?.get("text")?.as_str()?.trim())
            .chars()
            .take(180)
            .collect();
    Some(Candidate {
        path,
        line,
        snippet,
    })
}

fn search(
    root: &Path,
    origin: &Path,
    origin_line: usize,
    identifier: &str,
    cancelled: &AtomicBool,
) -> Result<Vec<Candidate>, String> {
    let extension = origin
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("");
    let pattern = definition_pattern(extension, identifier)
        .ok_or_else(|| format!("No definition rule for .{extension} files"))?;
    let mut child = Command::new("rg")
        .args([
            "--json",
            "--case-sensitive",
            "--line-number",
            "--max-count=8",
            "--max-columns=400",
            "--max-columns-preview",
            "--max-filesize=2M",
            "--glob=!target/**",
            "--glob=!node_modules/**",
            "--glob=!result/**",
        ])
        .arg(format!("--glob=*.{extension}"))
        .arg("--")
        .arg(pattern)
        .arg(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not start rg: {error}"))?;
    let Some(stdout) = child.stdout.take() else {
        return Err("rg did not provide output".to_owned());
    };
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for line in BufReader::new(stdout).lines() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let line = line.map_err(|error| format!("Could not read rg output: {error}"))?;
        if let Some(candidate) = candidate_from_json(&line, root) {
            if seen.insert((candidate.path.clone(), candidate.line)) {
                candidates.push(candidate);
            }
        }
        if candidates.len() >= RESULT_LIMIT {
            break;
        }
    }
    if cancelled.load(Ordering::Relaxed) || candidates.len() >= RESULT_LIMIT {
        let _ = child.kill();
    }
    let status = child
        .wait()
        .map_err(|error| format!("rg failed: {error}"))?;
    if !status.success()
        && status.code() != Some(1)
        && candidates.is_empty()
        && !cancelled.load(Ordering::Relaxed)
    {
        return Err(format!("rg exited with {status}"));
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
            origin_line,
            cursor: query.len(),
            query,
            dirty: false,
            results: Vec::new(),
            selected: 0,
            error: None,
            receiver: None,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        picker.submit();
        picker
    }

    fn submit(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.cancelled = Arc::new(AtomicBool::new(false));
        self.receiver = None;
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
        let (tx, rx) = mpsc::channel();
        let root = self.root.clone();
        let origin = self.origin.clone();
        let origin_line = self.origin_line;
        let query = self.query.clone();
        let cancelled = Arc::clone(&self.cancelled);
        thread::spawn(move || {
            let result = search(&root, &origin, origin_line, &query, &cancelled);
            let _ = tx.send(result);
        });
        self.receiver = Some(rx);
    }

    fn invalidate_query(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.receiver = None;
        self.results.clear();
        self.selected = 0;
        self.error = None;
        self.dirty = true;
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(receiver) = &self.receiver else {
            return false;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("Definition search stopped".to_owned()),
        };
        self.receiver = None;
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
        self.receiver.is_some()
    }

    pub(super) fn unique_result(&self) -> Option<Candidate> {
        (!self.dirty && self.results.len() == 1).then(|| self.results[0].clone())
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        fixed_panel_rows(height, 10)
    }

    pub(super) fn handle(&mut self, event: Event, height: usize) -> Action {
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
                match key.code {
                    KeyCode::Up if !self.results.is_empty() => {
                        self.selected = self.selected.saturating_sub(1);
                    }
                    KeyCode::Down if !self.results.is_empty() => {
                        self.selected = (self.selected + 1).min(self.results.len() - 1);
                    }
                    KeyCode::PageUp if !self.results.is_empty() => {
                        self.selected = self.selected.saturating_sub(half_page(self.rows(height)));
                    }
                    KeyCode::PageDown if !self.results.is_empty() => {
                        self.selected = (self.selected + half_page(self.rows(height)))
                            .min(self.results.len() - 1);
                    }
                    KeyCode::Left => {
                        self.cursor = previous_char_boundary(&self.query, self.cursor);
                    }
                    KeyCode::Right => {
                        self.cursor = self.query[self.cursor..]
                            .char_indices()
                            .nth(1)
                            .map_or(self.query.len(), |(next, _)| self.cursor + next);
                    }
                    KeyCode::Backspace => {
                        let previous = previous_char_boundary(&self.query, self.cursor);
                        if previous < self.cursor {
                            self.query.replace_range(previous..self.cursor, "");
                            self.cursor = previous;
                            self.invalidate_query();
                        }
                    }
                    KeyCode::Char(_)
                        if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                    {
                        let ch = typed_char(key).unwrap();
                        self.query.insert(self.cursor, ch);
                        self.cursor += ch.len_utf8();
                        self.invalidate_query();
                    }
                    _ => {}
                }
            }
            Event::Mouse(mouse) => {
                let panel = PanelRows::after_viewport(
                    1,
                    height.saturating_sub(3 + self.rows(height)),
                    height,
                );
                let rows = panel.results..panel.results + self.rows(height);
                if rows.contains(&(mouse.row as usize)) && !self.results.is_empty() {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => self.selected = self.selected.saturating_sub(1),
                        MouseEventKind::ScrollDown => {
                            self.selected = (self.selected + 1).min(self.results.len() - 1)
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            let first = first_visible_match(
                                self.results.len(),
                                self.selected,
                                self.rows(height),
                            );
                            self.selected = (first + mouse.row as usize - panel.results)
                                .min(self.results.len() - 1);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Action::Keep
    }

    pub(super) fn draw(
        &self,
        output: &mut impl Write,
        width: usize,
        height: usize,
    ) -> io::Result<()> {
        let rows = self.rows(height);
        let panel = PanelRows::after_viewport(1, height.saturating_sub(3 + rows), height);
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  Definition: \x1b[0m{}",
            selection_counter(self.selected, self.results.len(), 99_999),
            search_prompt(&self.query, self.query[..self.cursor].chars().count())
        );
        queue!(
            output,
            MoveTo(0, panel.prompt as u16),
            Print(paint_search_prompt(&prompt, width))
        )?;
        let first = first_visible_match(self.results.len(), self.selected, rows);
        for row in 0..rows {
            let text = if let Some(candidate) = self.results.get(first + row) {
                let file = candidate
                    .path
                    .strip_prefix(&self.root)
                    .unwrap_or(&candidate.path);
                format!(
                    "\x1b[38;2;140;140;140m{}:{}\x1b[0m  {}",
                    display_home_path(file),
                    candidate.line,
                    candidate.snippet
                )
            } else {
                String::new()
            };
            let text = paint_search_row(
                &clip_ansi(&text, width.saturating_sub(1)),
                width.saturating_sub(1),
                first + row == self.selected && first + row < self.results.len(),
            );
            queue!(output, MoveTo(0, (panel.results + row) as u16), Print(text))?;
        }
        Ok(())
    }
}

impl Drop for XrefPicker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rg_snippets_lose_terminal_controls() {
        let line = r#"{"type":"match","data":{"path":{"text":"evil.rs"},"lines":{"text":"fn x() {} // \u001b]2;PWNED\u0007\ttail\r\n"},"line_number":3}}"#;
        let candidate = candidate_from_json(line, Path::new("/repo")).unwrap();
        assert_eq!(candidate.snippet, "fn x() {} // ?]2;PWNED? tail");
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
        let rust = definition_pattern("rs", "run").unwrap();
        let re = Regex::new(&rust).unwrap();
        assert!(re.is_match("pub(crate) async fn run() {}"));
        assert!(!re.is_match("let run = 1;"));
        let elisp = Regex::new(&definition_pattern("el", "ov-open").unwrap()).unwrap();
        assert!(elisp.is_match("(defun ov-open (file) file)"));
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
        let found = search(&root, &origin, 1, "make_item", &AtomicBool::new(false)).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].path, definition);
        assert_eq!(found[0].line, 1);
        std::fs::remove_dir_all(root).unwrap();
    }
}
