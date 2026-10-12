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
use crate::document::project_root_with_permit;
use crate::mode::MajorMode;
use crate::paths::display_home_path;
use crate::resource::ResourceBytes;
use crate::xref::{Found, Location, Search, XrefQuery, SEARCH_DEADLINE};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use regex::Regex;
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

/// A finished search: the canonical origin, the project root and what it
/// found.
type Searched = (PathBuf, PathBuf, Found);

/// What a finished search calls for when nothing has shown yet.
#[derive(Debug, PartialEq)]
pub(super) enum Settled {
    /// One result: follow it.
    Jump(Location),
    /// Several: open the picker.
    Choose,
    /// None, or an error: say so, if there is anything to say.
    Message(Option<String>),
}

pub(super) enum Action {
    Keep,
    Cancel,
    Open(Location),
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
    /// The origin buffer's major mode, whose xref backends answer.
    mode: &'static MajorMode,
    /// Definitions (`M-.`) or references (`M-k`).
    search: Search,
    origin_line: usize,
    /// The origin buffer's text and point's byte in it, for backends that
    /// read the buffer.
    source: Option<Arc<ResourceBytes>>,
    point: Option<usize>,
    query: String,
    cursor: usize,
    dirty: bool,
    results: Vec<Location>,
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
            mode,
            search,
            origin_line: context.line,
            source: Some(context.source),
            point: context.point_byte,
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

    fn submit(&mut self) {
        self.job = None;
        self.results.clear();
        self.mentions = false;
        self.locations.clear();
        self.selected = 0;
        self.dirty = false;
        if self.query.is_empty() {
            self.echo = None;
            return;
        }
        if !self.query.chars().all(|ch| self.mode.symbol_char(ch)) {
            self.echo = Some("Enter one identifier to search".to_owned());
            return;
        }
        self.echo = None;
        let resolved = self
            .resolved
            .then(|| (self.origin.clone(), self.root.clone()));
        let origin = self.origin.clone();
        let identifier = self.query.clone();
        let (origin_line, mode, source, point, search) = (
            self.origin_line,
            self.mode,
            self.source.clone(),
            self.point,
            self.search,
        );
        self.job = Some(WorkerJob::spawn_with_deadline(
            "Definition search",
            SEARCH_DEADLINE,
            move |permit| {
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
                Ok((query.origin, query.root, found))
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
            Ok((origin, root, found)) => {
                (self.origin, self.root, self.resolved) = (origin, root, true);
                self.echo = found.locations.is_empty().then(|| match self.search {
                    Search::Definitions => format!("No definition found for {}", self.query),
                    Search::References => format!("No references found for {}", self.query),
                });
                (self.results, self.mentions) = (found.locations, found.mentions);
                self.locations = self.group_locations();
            }
            Err(error) => self.echo = Some(error),
        }
        true
    }

    /// The results in each file, for its preview's highlights.
    fn group_locations(&self) -> HashMap<PathBuf, Arc<PreviewLocations>> {
        let mut files: HashMap<&Path, Vec<(usize, usize)>> = HashMap::new();
        for result in &self.results {
            if let Some(column) = result.column {
                files
                    .entry(&result.path)
                    .or_default()
                    .push((result.line, column));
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
        let result = self.results.get(index)?;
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
            [result] if !self.dirty => Settled::Jump(result.clone()),
            [] => Settled::Message(self.echo.clone()),
            _ => Settled::Choose,
        }
    }

    /// What to say when the one result followed is only a mention.
    pub(super) fn jump_note(&self) -> Option<String> {
        self.mentions
            .then(|| format!("No definition of {}; only mention", self.query))
    }

    pub(super) fn unique_result(&self) -> Option<Location> {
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
        // The label stays in the literal, so the warm draw allocates no more
        // than one prompt string.
        let counter = selection_counter(self.selected, self.results.len(), 99_999);
        let prompt = match self.search {
            Search::Definitions if self.mentions => {
                format!("{SEARCH_PROMPT_STYLE}{counter}  Mentions: \x1b[0m")
            }
            Search::Definitions => format!("{SEARCH_PROMPT_STYLE}{counter}  Definition: \x1b[0m"),
            Search::References => format!("{SEARCH_PROMPT_STYLE}{counter}  References: \x1b[0m"),
        };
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
            mode: &RUST_MODE,
            search: Search::Definitions,
            origin_line: 1,
            source: None,
            point: None,
            query: "make_item".into(),
            cursor: 4,
            dirty: false,
            results: (0..3)
                .map(|line| Location {
                    path: PathBuf::from(format!("/repo/file{line}.rs")),
                    line: line + 1,
                    column: None,
                    snippet: format!("fn make_item_{line}() {{}}"),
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

    fn test_picker(query: &str) -> XrefPicker {
        XrefPicker {
            root: PathBuf::from("/repo"),
            origin: PathBuf::from("/repo/a.rs"),
            resolved: true,
            mode: &RUST_MODE,
            search: Search::Definitions,
            origin_line: 1,
            source: None,
            point: None,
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
        let location = |line| Location {
            path: PathBuf::from("/repo/a.rs"),
            line,
            column: None,
            snippet: String::new(),
        };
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
    fn xref_draws_into_the_resolved_frame_candidate_rect() {
        for (height, expected_rows) in [(4, 0), (6, 1), (30, 10)] {
            let mut picker = test_picker("symbol");
            picker.results = (0..12)
                .map(|index| Location {
                    path: PathBuf::from("/repo/definitions.rs"),
                    line: index + 1,
                    column: None,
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
                    crate::text::strip_ansi(&canvas.row_text(panel.candidates.y + row))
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
            Location {
                path: PathBuf::from("/repo/a.rs"),
                line: 1,
                column: None,
                snippet: String::new(),
            },
            Location {
                path: PathBuf::from("/repo/b.rs"),
                line: 2,
                column: None,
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
            .map(|line| Location {
                path: PathBuf::from("/repo/a.rs"),
                line,
                column: None,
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
                .map(|line| Location {
                    path: PathBuf::from("/repo/a.rs"),
                    line: line + 1,
                    column: None,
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
        picker.results.push(Location {
            path: PathBuf::from("/repo/definition.rs"),
            line: 12,
            column: None,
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
}
