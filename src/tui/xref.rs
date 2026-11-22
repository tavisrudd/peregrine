//! The xref UI: the definition and reference picker that `M-.` and `M-k`
//! open over a source buffer. It asks the buffer's xref backends
//! ([`crate::xref`]) on a worker and knows none of them, and previews the
//! selected location through the shared picker preview.

use super::async_open::WorkerJob;
use super::{
    FileMark, SEARCH_PROMPT_STYLE, SourceMark, SourceView,
    canvas::Canvas,
    first_visible_match, fixed_panel_rows,
    navigation::{BufferKey, Navigation},
    preview::{Landing, Preview, PreviewLocations, PreviewOptions, PreviewSearch, Target},
    search_ui::{self, SearchSelection, draw_result},
    selection_counter,
    window::FrameLayout,
};
use crate::document::{OutlineDocument, project_root_with_permit};
use crate::position::Affinity;
use crate::resource::ResourceBytes;
use crate::xref::{Location, SEARCH_DEADLINE, Search, XrefQuery, location_in, resource_index};
use crate::{document::prepared_text::PreparedPosition, paths::display_home_path};
use crossterm::event::{Event, KeyEventKind};
use pere_core::mode::MajorMode;
use pere_syntax::line_index::SourceIndex;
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
        /// The session catalog, captured when the UI starts the search.
        catalog: Arc<pere_core::mode::Catalog>,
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
        location_in(
            &resource_index(&origin.source.resource),
            &origin.source.path,
            origin.offset,
        )
    } else {
        location_in(prepared_index, path, range.start)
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
        .map_or_default(|capture| capture[1].to_owned())
}

impl XrefPicker {
    /// The picker for the symbol at point in `view`, the window's buffer
    /// `origin_key`, with its search started.
    pub(super) fn new(
        view: &SourceView,
        origin_key: BufferKey,
        search: Search,
        catalog: Arc<pere_core::mode::Catalog>,
    ) -> Self {
        // Only in-memory work here: this runs on the UI thread.
        let context = view.xref_context();
        let origin = context.path;
        let root = origin
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_owned);
        let mode = view.major_mode();
        let query = inferred_identifier(mode, &context.text, context.column);
        let mut picker = Self {
            root,
            origin,
            resolved: false,
            request: Request::Symbols {
                mode,
                catalog,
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
        if let Request::Symbols { mode, .. } = &self.request
            && !self.query.chars().all(|ch| mode.symbol_char(ch))
        {
            self.echo = Some("Enter one identifier to search".to_owned());
            return;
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
                    catalog,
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
                        catalog,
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
        search_ui::draw_minibuffer_query(canvas, panel.prompt, &prompt, &self.query, self.cursor);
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
                    crate::faces::XREF_LOCATION,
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
mod tests;
