//! The xref UI: the definition and reference picker that `M-.` and `M-k`
//! open over a source buffer. It asks the buffer's xref backends
//! ([`crate::xref`]) on a worker and knows none of them, and previews the
//! selected location through the shared picker preview.

use super::async_open::WorkerJob;
use super::{
    canvas::Canvas,
    first_visible_match, fixed_panel_rows,
    navigation::{BufferKey, Navigation},
    preview::{Landing, Preview, PreviewLocations, PreviewOptions, PreviewSearch, Target},
    search_ui::{self, draw_query_prompt, draw_result, SearchSelection},
    selection_counter,
    window::FrameLayout,
    FileMark, SourceMark, SourceView, SEARCH_PROMPT_STYLE,
};
use crate::document::{project_root_with_permit, Affinity, OutlineDocument, PreparedPosition};
use crate::mode::MajorMode;
use crate::paths::display_home_path;
use crate::resource::ResourceBytes;
use crate::xref::{Location, Search, SourceIndex, XrefQuery, SEARCH_DEADLINE};
use crossterm::event::{Event, KeyEventKind};
use regex::Regex;
use std::{
    collections::HashMap,
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

/// One selectable location. Document requests retain the exact prepared point
/// that proved the physical source label; symbol requests have no such point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub(super) location: Location,
    pub(super) position: Option<PreparedPosition>,
}

struct Searched {
    origin: PathBuf,
    root: PathBuf,
    choices: Vec<Choice>,
    mentions: bool,
}

/// What a finished search calls for when nothing has shown yet.
#[derive(Debug, PartialEq)]
pub(super) enum Settled {
    /// One result: follow it.
    Jump(Choice),
    /// Several: open the picker.
    Choose,
    /// None, or an error: say so, if there is anything to say.
    Message(Option<String>),
}

pub(super) enum Action {
    Keep,
    Cancel,
    Open(Choice),
}

#[derive(Clone)]
enum Request {
    Symbols {
        mode: &'static MajorMode,
        search: Search,
        origin_line: usize,
        source: Option<Arc<ResourceBytes>>,
        point: Option<usize>,
    },
    Backlinks {
        document: OutlineDocument,
        anchor: Range<usize>,
    },
}

fn backlink_choice(
    document: &OutlineDocument,
    path: &Path,
    range: Range<usize>,
    prepared_index: &SourceIndex<'_>,
) -> Result<Choice, String> {
    let position = document
        .position(range.start, Affinity::Before)
        .ok_or_else(|| "Backlink position is outside prepared text".to_owned())?;
    let location = if let Some(origin) = position.origin() {
        SourceIndex::from_resource(&origin.source.resource)
            .location(&origin.source.path, origin.offset)
    } else {
        prepared_index.location(path, range.start)
    };
    Ok(Choice {
        location,
        position: Some(position),
    })
}

#[derive(Clone, Copy)]
struct MenuOptions {
    prompt: &'static str,
    empty_result: &'static str,
    empty_result_uses_query: bool,
    editable: bool,
    preview: bool,
    auto_jump: bool,
}

pub(super) struct XrefPicker {
    /// The project the search covers; until the first search resolves it
    /// on its worker, the origin's directory.
    root: PathBuf,
    /// The origin buffer's path, canonical once `resolved`.
    origin: PathBuf,
    /// Whether `origin` and `root` came from a search's worker. Resolving
    /// them touches the filesystem, so the UI thread never does.
    resolved: bool,
    request: Request,
    options: MenuOptions,
    query: String,
    cursor: usize,
    dirty: bool,
    results: Vec<Choice>,
    /// Whether the results only name the identifier: no backend found a
    /// definition, and dumb-jump listed its mentions instead.
    mentions: bool,
    selected: usize,
    /// The echo-area message: an error or an empty result.
    echo: Option<String>,
    /// The running search; dropping it cancels the backends' work.
    job: Option<WorkerJob<Searched>>,
    /// The origin buffer's key, which previews of its own results reuse.
    origin_key: BufferKey,
    /// The results in each file, highlighted in its preview.
    locations: HashMap<PathBuf, Arc<PreviewLocations>>,
    /// The selected result's preview in the window.
    pub(super) preview: Preview,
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

/// The symbol of `mode`'s text at the 1-based character `column` of
/// `line`, or just before it.
fn identifier_at<'a>(mode: &'static MajorMode, line: &'a str, column: usize) -> Option<&'a str> {
    let identifier_char = |ch: char| mode.symbol_char(ch);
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

fn inferred_identifier(mode: &'static MajorMode, line: &str, column: Option<usize>) -> String {
    if let Some(symbol) = column.and_then(|column| identifier_at(mode, line, column)) {
        return symbol.to_owned();
    }
    static CALL: OnceLock<Regex> = OnceLock::new();
    static DECLARATION: OnceLock<Regex> = OnceLock::new();
    let call = CALL.get_or_init(|| Regex::new(r"([\p{L}_][\p{L}\p{N}_]*)\s*\(").unwrap());
    for capture in call.captures_iter(line) {
        let symbol = &capture[1];
        if !matches!(
            symbol,
            "if" | "while" | "for" | "match" | "switch" | "catch"
        ) {
            return symbol.to_owned();
        }
    }
    let declaration = DECLARATION.get_or_init(|| {
        Regex::new(
            r"\b(?:fn|def|class|struct|enum|trait|type|interface|function|defun|defvar|defmacro)\s+([\p{L}_][\p{L}\p{N}_]*)",
        )
        .unwrap()
    });
    declaration
        .captures(line)
        .map(|capture| capture[1].to_owned())
        .unwrap_or_default()
}

impl XrefPicker {
    /// The picker for the symbol at point in `view`, the window's buffer
    /// `origin_key`, with its search started.
    pub(super) fn new(view: &SourceView, origin_key: BufferKey, search: Search) -> Self {
        // Only in-memory work here: this runs on the UI thread.
        let context = view.xref_context();
        let origin = context.path;
        let root = origin
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_owned);
        let mode = view.major_mode;
        let query = inferred_identifier(mode, &context.text, context.column);
        let mut picker = Self {
            root,
            origin,
            resolved: false,
            request: Request::Symbols {
                mode,
                search,
                origin_line: context.line,
                source: Some(context.source),
                point: context.point_byte,
            },
            options: MenuOptions {
                prompt: match search {
                    Search::Definitions => "Definition:",
                    Search::References => "References:",
                },
                empty_result: match search {
                    Search::Definitions => "No definition found for",
                    Search::References => "No references found for",
                },
                empty_result_uses_query: true,
                editable: true,
                preview: true,
                auto_jump: true,
            },
            cursor: query.len(),
            query,
            dirty: false,
            results: Vec::new(),
            mentions: false,
            selected: 0,
            echo: None,
            job: None,
            preview: Preview::new(PreviewOptions::XREF, origin_key.clone()),
            origin_key,
            locations: HashMap::new(),
        };
        picker.submit();
        picker
    }

    pub(super) fn for_backlinks(
        document: OutlineDocument,
        anchor: Range<usize>,
        origin_key: BufferKey,
        path: PathBuf,
    ) -> Self {
        let root = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_owned);
        let mut picker = Self {
            root,
            origin: path,
            resolved: true,
            request: Request::Backlinks { document, anchor },
            options: MenuOptions {
                prompt: "Backlinks:",
                empty_result: "No backlinks found",
                empty_result_uses_query: false,
                editable: false,
                preview: false,
                auto_jump: false,
            },
            query: String::new(),
            cursor: 0,
            dirty: false,
            results: Vec::new(),
            mentions: false,
            selected: 0,
            echo: None,
            job: None,
            preview: Preview::new(PreviewOptions::XREF, origin_key.clone()),
            origin_key,
            locations: HashMap::new(),
        };
        picker.submit();
        picker
    }

    fn submit(&mut self) {
        self.job = None;
        self.results.clear();
        self.mentions = false;
        self.locations.clear();
        self.selected = 0;
        self.dirty = false;
        if self.options.editable && self.query.is_empty() {
            self.echo = None;
            return;
        }
        if let Request::Symbols { mode, .. } = &self.request {
            if !self.query.chars().all(|ch| mode.symbol_char(ch)) {
                self.echo = Some("Enter one identifier to search".to_owned());
                return;
            }
        }
        self.echo = None;
        let resolved = self
            .resolved
            .then(|| (self.origin.clone(), self.root.clone()));
        let origin = self.origin.clone();
        let request = self.request.clone();
        let identifier = self.query.clone();
        let root_hint = self.root.clone();
        let options = self.options;
        self.job = Some(WorkerJob::spawn_with_deadline(
            if options.auto_jump {
                "Definition search"
            } else {
                "Backlink search"
            },
            SEARCH_DEADLINE,
            move |permit| match request {
                Request::Symbols {
                    mode,
                    search,
                    origin_line,
                    source,
                    point,
                } => {
                    let (origin, root) = match resolved {
                        Some(resolved) => resolved,
                        None => {
                            let origin = origin.canonicalize().unwrap_or(origin);
                            let root = project_root_with_permit(&origin, permit)?
                                .or_else(|| origin.parent().map(Path::to_owned))
                                .unwrap_or_else(|| PathBuf::from("."));
                            (origin, root)
                        }
                    };
                    let query = XrefQuery {
                        identifier,
                        origin,
                        origin_line,
                        mode,
                        root,
                        source,
                        point,
                    };
                    let found = crate::xref::find(search, &query, permit)?;
                    let mentions = found.mentions;
                    Ok(Searched {
                        origin: query.origin,
                        root: query.root,
                        choices: found
                            .locations
                            .into_iter()
                            .map(|location| Choice {
                                location,
                                position: None,
                            })
                            .collect(),
                        mentions,
                    })
                }
                Request::Backlinks { document, anchor } => {
                    let ranges = crate::render::backlinks(&document, anchor, &origin, permit)?;
                    let text = document.whole().text_view();
                    let prepared_index = SourceIndex::new(text.as_ref().as_bytes());
                    let mut choices = Vec::with_capacity(ranges.len());
                    for (index, range) in ranges.into_iter().enumerate() {
                        if index % 64 == 0 {
                            permit.check()?;
                        }
                        choices.push(backlink_choice(&document, &origin, range, &prepared_index)?);
                    }
                    permit.check()?;
                    Ok(Searched {
                        origin,
                        root: root_hint,
                        choices,
                        mentions: false,
                    })
                }
            },
        ));
    }

    fn invalidate_query(&mut self) {
        self.job = None;
        self.results.clear();
        self.mentions = false;
        self.locations.clear();
        self.selected = 0;
        self.echo = None;
        self.dirty = true;
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(result) = self.job.as_ref().and_then(WorkerJob::poll) else {
            return false;
        };
        self.job = None;
        match result {
            Ok(searched) => {
                (self.origin, self.root, self.resolved) = (searched.origin, searched.root, true);
                self.echo = searched.choices.is_empty().then(|| {
                    if self.options.empty_result_uses_query {
                        format!("{} {}", self.options.empty_result, self.query)
                    } else {
                        self.options.empty_result.to_owned()
                    }
                });
                (self.results, self.mentions) = (searched.choices, searched.mentions);
                self.locations = if self.options.preview {
                    self.group_locations()
                } else {
                    HashMap::new()
                };
            }
            Err(error) => self.echo = Some(error),
        }
        true
    }

    /// The results in each file, for its preview's highlights.
    fn group_locations(&self) -> HashMap<PathBuf, Arc<PreviewLocations>> {
        let mut files: HashMap<&Path, Vec<(usize, usize)>> = HashMap::new();
        for result in &self.results {
            if let Some(column) = result.location.column {
                files
                    .entry(&result.location.path)
                    .or_default()
                    .push((result.location.line, column));
            }
        }
        files
            .into_iter()
            .map(|(path, at)| {
                let locations = PreviewLocations {
                    name: self.query.clone(),
                    at,
                };
                (path.to_owned(), Arc::new(locations))
            })
            .collect()
    }

    /// The preview of result `index`: its file, landing on the name, with
    /// every result in that file highlighted. A result in the origin's own
    /// file previews the origin buffer.
    fn target(&self, index: usize) -> Option<Target> {
        if !self.options.preview {
            return None;
        }
        let result = &self.results.get(index)?.location;
        let key = if result.path == self.origin {
            self.origin_key.clone()
        } else {
            (result.path.clone(), None)
        };
        let mark = SourceMark {
            exact: None,
            line: result.line,
            column: result.column.unwrap_or(1),
            screen_offset: 0,
        };
        Some(Target {
            landing: Landing::Mark(FileMark::source(&key.0, key.1.as_deref(), mark)),
            key,
            text: None,
            preparation: None,
            search: self
                .locations
                .get(&result.path)
                .cloned()
                .map(PreviewSearch::Locations),
        })
    }

    /// Preview the selected result, leaving room for the picker below the
    /// window; with no result, the window shows its own buffer.
    pub(super) fn show_selection(&mut self, nav: &mut Navigation, height: usize) {
        self.preview.set_picker_rows(nav, self.rows(height));
        if !self.options.preview {
            return;
        }
        match self.target(self.selected) {
            Some(target) => self.preview.select(target, nav),
            None => self.preview.clear(nav),
        }
    }

    /// Fit the window and the preview to a resized frame.
    pub(super) fn resize(&mut self, nav: &mut Navigation, width: usize, height: usize) {
        self.preview.resize(nav, width, height, self.rows(height));
    }

    /// Put the window's own buffer back as it was when the picker opened.
    pub(super) fn close(&mut self, nav: &mut Navigation) {
        self.preview.restore(nav);
    }

    pub(super) fn origin_key(&self) -> &BufferKey {
        &self.origin_key
    }

    /// The identifier searched for.
    pub(super) fn query(&self) -> &str {
        &self.query
    }

    pub(super) fn echo(&self) -> Option<&str> {
        self.echo.as_deref()
    }

    pub(super) fn waiting(&self) -> bool {
        self.job.is_some()
    }

    /// What a finished search that has shown nothing calls for.
    pub(super) fn settled(&self) -> Settled {
        match self.results.as_slice() {
            [result] if !self.dirty && self.options.auto_jump => Settled::Jump(result.clone()),
            [] => Settled::Message(self.echo.clone()),
            _ => Settled::Choose,
        }
    }

    /// What to say when the one result followed is only a mention.
    pub(super) fn jump_note(&self) -> Option<String> {
        self.mentions
            .then(|| format!("No definition of {}; only mention", self.query))
    }

    pub(super) fn unique_result(&self) -> Option<Choice> {
        (!self.dirty && self.options.auto_jump && self.results.len() == 1)
            .then(|| self.results[0].clone())
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        fixed_panel_rows(height, 10)
    }

    #[cfg(test)]
    pub(super) fn handle(&mut self, event: Event, layout: FrameLayout) -> Action {
        let command = search_ui::menu_test_command(super::keymap::Mode::Xref, &event);
        self.handle_command(event, command, layout)
    }

    pub(super) fn handle_command(
        &mut self,
        event: Event,
        command: Option<super::ViewCommand>,
        layout: FrameLayout,
    ) -> Action {
        let panel = layout.frame_panel();
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                use search_ui::SearchKeyAction as A;
                match search_ui::interpret_menu_command(command, panel.candidates.height) {
                    A::Cancel => return Action::Cancel,
                    A::Accept => {
                        if self.options.editable
                            && (self.dirty || self.results.is_empty() && !self.waiting())
                        {
                            self.submit();
                        } else if let Some(candidate) = self.results.get(self.selected) {
                            return Action::Open(candidate.clone());
                        }
                        return Action::Keep;
                    }
                    A::Endpoint(last) => {
                        self.select_endpoint(last);
                    }
                    A::Step { amount, wrap } => {
                        self.step(amount, wrap);
                    }
                    A::Page(amount) => {
                        self.step(amount, false);
                    }
                    A::EditCommand(command)
                        if self.options.editable
                            && search_ui::edit_search_query(
                                &mut self.query,
                                &mut self.cursor,
                                Some(command),
                                Some(key),
                            ) == super::source_view::QueryEdit::Changed =>
                    {
                        self.invalidate_query();
                    }
                    _ => {}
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
        let counter = selection_counter(self.selected, self.results.len(), 99_999);
        let label = if self.options.auto_jump && self.mentions {
            "Mentions:"
        } else {
            self.options.prompt
        };
        // Reserve the complete prompt once, including the dynamic label.
        let mut prompt =
            String::with_capacity(SEARCH_PROMPT_STYLE.ansi.len() + counter.len() + label.len() + 7);
        prompt.push_str(SEARCH_PROMPT_STYLE.ansi);
        prompt.push_str(&counter);
        prompt.push_str("  ");
        prompt.push_str(label);
        prompt.push_str(" \x1b[0m");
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
                let candidate = &candidate.location;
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
    use crate::mode::{EMACS_LISP_MODE, ORG_MODE, RUST_MODE};
    use crate::tui::{window::PanelRequest, ScreenSize};
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::time::{Duration, Instant};

    #[test]
    fn infer_at_column_and_from_call() {
        assert_eq!(
            identifier_at(&RUST_MODE, "let value = make_item();", 19),
            Some("make_item")
        );
        assert_eq!(
            inferred_identifier(&RUST_MODE, "let value = make_item();", None),
            "make_item"
        );
        assert_eq!(
            inferred_identifier(&RUST_MODE, "pub struct Widget {", None),
            "Widget"
        );
        // A Lisp symbol keeps its hyphens; a Rust identifier stops at them.
        assert_eq!(
            identifier_at(&EMACS_LISP_MODE, "(ov-open-file name)", 5),
            Some("ov-open-file")
        );
        assert_eq!(identifier_at(&RUST_MODE, "a-b", 1), Some("a"));
    }

    #[test]
    fn named_endpoints_select_xref_results_without_editing_the_query() {
        use super::super::keymap::{Command, Keymap, Mode, Resolution};
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let mut picker = XrefPicker {
            root: PathBuf::from("/repo"),
            origin: PathBuf::from("/repo/caller.rs"),
            resolved: true,
            request: Request::Symbols {
                mode: &RUST_MODE,
                search: Search::Definitions,
                origin_line: 1,
                source: None,
                point: None,
            },
            options: MenuOptions {
                prompt: "Definition:",
                empty_result: "No definition found for",
                empty_result_uses_query: true,
                editable: true,
                preview: true,
                auto_jump: true,
            },
            query: "make_item".into(),
            cursor: 4,
            dirty: false,
            results: (0..3)
                .map(|line| Choice {
                    location: Location {
                        path: PathBuf::from(format!("/repo/file{line}.rs")),
                        line: line + 1,
                        column: None,
                        snippet: format!("fn make_item_{line}() {{}}"),
                    },
                    position: None,
                })
                .collect(),
            mentions: false,
            selected: 1,
            echo: None,
            job: None,
            origin_key: (PathBuf::from("/repo/a.rs"), None),
            locations: HashMap::new(),
            preview: Preview::new(PreviewOptions::XREF, (PathBuf::from("/repo/a.rs"), None)),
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
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            picker.handle(Event::Key(key), picker_layout(&picker, 24));
            picker.selected
        };
        assert_eq!(press_endpoint(KeyCode::Home, Command::SelectionStart), 0);
        assert_eq!(press_endpoint(KeyCode::End, Command::SelectionEnd), 2);
        assert_eq!(picker.query, query);
        assert_eq!(picker.cursor, cursor);
    }

    #[test]
    fn resolved_commands_own_xref_editing_and_cancellation() {
        use crate::tui::keymap::Command;
        use crossterm::event::{Event, KeyEvent};
        let mut picker = test_picker("needle");
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let layout = picker_layout(&picker, 24);
        assert!(matches!(
            picker.handle_command(key(KeyCode::Esc), None, layout),
            super::Action::Keep
        ));
        assert!(matches!(
            picker.handle_command(key(KeyCode::Enter), Some(Command::InputStart), layout),
            super::Action::Keep
        ));
        assert_eq!(picker.cursor, 0);
        assert_eq!(picker.query, "needle");
        assert!(matches!(
            picker.handle_command(key(KeyCode::Char('!')), Some(Command::MenuCancel), layout),
            super::Action::Cancel
        ));
    }

    fn test_picker(query: &str) -> XrefPicker {
        XrefPicker {
            root: PathBuf::from("/repo"),
            origin: PathBuf::from("/repo/a.rs"),
            resolved: true,
            request: Request::Symbols {
                mode: &RUST_MODE,
                search: Search::Definitions,
                origin_line: 1,
                source: None,
                point: None,
            },
            options: MenuOptions {
                prompt: "Definition:",
                empty_result: "No definition found for",
                empty_result_uses_query: true,
                editable: true,
                preview: true,
                auto_jump: true,
            },
            query: query.to_owned(),
            cursor: query.len(),
            dirty: false,
            results: Vec::new(),
            mentions: false,
            selected: 0,
            echo: None,
            job: None,
            origin_key: (PathBuf::from("/repo/a.rs"), None),
            locations: HashMap::new(),
            preview: Preview::new(PreviewOptions::XREF, (PathBuf::from("/repo/a.rs"), None)),
        }
    }

    fn choice(path: &str, line: usize, snippet: impl Into<String>) -> Choice {
        Choice {
            location: Location {
                path: PathBuf::from(path),
                line,
                column: None,
                snippet: snippet.into(),
            },
            position: None,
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
    fn the_project_root_is_resolved_on_the_search_worker() {
        let root = std::env::temp_dir().join(format!("ov-xref-root-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let origin = root.join("src/lib.rs");
        std::fs::write(&origin, "fn main() {}\n").unwrap();
        let mut picker = test_picker("nothing_defines_this");
        picker.origin = origin.clone();
        picker.root = root.join("src");
        picker.resolved = false;
        picker.submit();
        let started = Instant::now();
        while !picker.poll() {
            assert!(started.elapsed() < SEARCH_DEADLINE, "search did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(picker.resolved);
        assert_eq!(picker.root, root.canonicalize().unwrap());
        assert_eq!(picker.origin, origin.canonicalize().unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_finished_search_shows_the_picker_only_for_a_choice() {
        let location = |line| choice("/repo/a.rs", line, String::new());
        let mut picker = test_picker("item");
        picker.results = vec![location(3)];
        assert_eq!(picker.settled(), Settled::Jump(location(3)));
        picker.results.push(location(9));
        assert_eq!(picker.settled(), Settled::Choose);
        picker.results.clear();
        picker.echo = Some("No definition found for item".into());
        assert_eq!(
            picker.settled(),
            Settled::Message(Some("No definition found for item".into()))
        );
    }

    #[test]
    fn one_backlink_uses_the_shared_read_only_chooser_with_its_prepared_point() {
        let source = "* Heading\n<<goal>>\n[[goal][back to goal]]\n";
        let path = PathBuf::from("/repo/links.org");
        let document = OutlineDocument::from_source(&ORG_MODE, source, &path);
        let start = source.find("<<goal>>").unwrap() + 2;
        let anchor = start..start + "goal".len();
        let origin_key = (path.clone(), None);
        let mut picker =
            XrefPicker::for_backlinks(document.clone(), anchor, origin_key.clone(), path.clone());
        let started = Instant::now();
        while !picker.poll() {
            assert!(
                started.elapsed() < SEARCH_DEADLINE,
                "backlink lookup did not finish"
            );
            std::thread::yield_now();
        }

        assert_eq!(picker.results.len(), 1);
        assert_eq!(picker.settled(), Settled::Choose);
        assert_eq!(picker.origin_key(), &origin_key);
        assert!(
            picker.target(0).is_none(),
            "backlinks do not preview selections"
        );
        let choice = picker.results[0].clone();
        let position = choice.position.as_ref().expect("prepared acceptance point");
        assert_eq!(position.revision(), &document.revision());
        assert_eq!(choice.location.path, path);
        assert_eq!(choice.location.line, 3);
        assert_eq!(choice.location.column, Some(3));
        assert_eq!(choice.location.snippet, "[[goal][back to goal]]");

        let layout = picker_layout(&picker, 24);
        let mut canvas = Canvas::new(80, 24);
        picker.draw(&mut canvas, layout).unwrap();
        let prompt = ov_text::strip_ansi(&canvas.row_text(layout.frame_panel().prompt.y));
        assert!(prompt.contains("Backlinks:"));
        assert!(!prompt.contains("Definition:"));
        assert!(matches!(
            picker.handle(
                Event::Key(crossterm::event::KeyEvent::new(
                    KeyCode::Char('x'),
                    KeyModifiers::NONE,
                )),
                layout,
            ),
            Action::Keep
        ));
        assert!(picker.query.is_empty());
        assert!(!picker.dirty);
        assert!(matches!(
            picker.handle(
                Event::Key(crossterm::event::KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                )),
                layout,
            ),
            Action::Open(Choice {
                position: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn generated_backlinks_keep_the_prepared_choice_without_a_physical_origin() {
        let source = "* Generated\n<<goal>>\n[[goal][return here]]\n";
        let path = PathBuf::from("*generated*");
        let document = OutlineDocument::from_projection(
            &ORG_MODE,
            crate::document::Projection::generated(source.to_owned(), Vec::new()),
        )
        .unwrap();
        let start = source.find("<<goal>>").unwrap() + 2;
        let anchor = start..start + "goal".len();
        let origin_key = (path.clone(), None);
        let mut picker =
            XrefPicker::for_backlinks(document.clone(), anchor, origin_key.clone(), path.clone());
        let started = Instant::now();
        while !picker.poll() {
            assert!(
                started.elapsed() < SEARCH_DEADLINE,
                "generated backlink lookup did not finish"
            );
            std::thread::yield_now();
        }

        assert_eq!(picker.origin_key(), &origin_key);
        assert_eq!(picker.results.len(), 1);
        assert_eq!(picker.settled(), Settled::Choose);
        let choice = &picker.results[0];
        let position = choice.position.as_ref().expect("prepared acceptance point");
        assert_eq!(position.revision(), &document.revision());
        assert!(position.origin().is_none());
        assert_eq!(choice.location.path, path);
        assert_eq!(choice.location.line, 3);
        assert_eq!(choice.location.column, Some(3));
        assert_eq!(choice.location.snippet, "[[goal][return here]]");
    }

    #[test]
    fn empty_backlinks_return_a_message_without_preview_or_jump() {
        let source = "* Heading\n<<goal>>\nno links here\n";
        let path = PathBuf::from("/repo/empty.org");
        let document = OutlineDocument::from_source(&ORG_MODE, source, &path);
        let start = source.find("<<goal>>").unwrap() + 2;
        let mut picker = XrefPicker::for_backlinks(
            document,
            start..start + "goal".len(),
            (path.clone(), None),
            path,
        );
        let started = Instant::now();
        while !picker.poll() {
            assert!(
                started.elapsed() < SEARCH_DEADLINE,
                "backlink lookup did not finish"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            picker.settled(),
            Settled::Message(Some("No backlinks found".into()))
        );
        assert!(picker.unique_result().is_none());
    }

    #[test]
    fn xref_draws_into_the_resolved_frame_candidate_rect() {
        for (height, expected_rows) in [(4, 0), (6, 1), (30, 10)] {
            let mut picker = test_picker("symbol");
            picker.results = (0..12)
                .map(|index| {
                    choice(
                        "/repo/definitions.rs",
                        index + 1,
                        format!("fn symbol_{index}() {{}}"),
                    )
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
                    ov_text::strip_ansi(&canvas.row_text(panel.candidates.y + row))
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
            choice("/repo/a.rs", 1, String::new()),
            choice("/repo/b.rs", 2, String::new()),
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
            .map(|line| choice("/repo/a.rs", line, String::new()))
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
                .map(|line| choice("/repo/a.rs", line + 1, format!("item_{line}")))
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
        picker
            .results
            .push(choice("/repo/definition.rs", 12, "pub fn make_item() {}"));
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
        assert_eq!(allocations, FRAMES as u64 * 7);
    }
}
