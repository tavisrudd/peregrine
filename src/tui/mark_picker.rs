//! The global mark ring picker (`r`): mark labels and coloured source lines,
//! previews of each mark's file, and loading mark sources off the UI thread.

use super::{
    async_open::{prepare_existing_source, prepared_source, spawn_named, WorkerJob, WorkerPermit},
    file_link_bytes, git_show_content, half_page, highlight_ranges, modeline_file_label,
    navigation::{MarkOrigin, Navigation, Visit},
    promote_mark, search_prompt,
    search_ui::{
        self, first_visible_match, fixed_panel_rows, prompt as paint_search_prompt,
        result as paint_search_row, selection_counter, stepped_index, PanelRows, SearchSelection,
        PROMPT_STYLE as SEARCH_PROMPT_STYLE,
    },
    source_block_ranges, source_line_offsets, source_view,
    source_view::SourceView,
    strip_ansi, wheel_direction, zoom_source_section, App, FileLink, FileMark, GlobalMarkRing,
    HeadingMatcher, InitialTarget, JumpTarget, ScreenSize,
};
use crate::{
    document::{git_show_location, OutlineDocument, ViewKind},
    paths::display_path,
    render::{document_title, render_view_with_layout, visible_width},
};
use bat::{
    line_range::{LineRange, LineRanges},
    Input, PrettyPrinter,
};
use crossterm::{
    cursor::MoveTo,
    event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    queue,
    style::Print,
};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc,
};

/// What the event loop does after the mark picker handled an input.
pub(super) enum Action {
    /// The picker stays open.
    Keep(Box<MarkPicker>),
    /// The picker closed and the window it opened from is back.
    Closed,
    /// The chosen mark is shown; settle this visit.
    Accepted(Visit),
}

pub(super) struct MarkPicker {
    pub(super) origin: App,
    pub(super) origin_source_view: Option<SourceView>,
    pub(super) origin_stage_rx: Option<mpsc::Receiver<App>>,
    pub(super) candidates: Vec<FileMark>,
    pub(super) labels: Vec<MarkLabel>,
    pub(super) sources: HashMap<(PathBuf, Option<String>), MarkSource>,
    pub(super) matches: Vec<usize>,
    pub(super) selected: usize,
    pub(super) query: String,
    pub(super) input_cursor: usize,
    pub(super) preview_source: Option<OutlineDocument<'static>>,
    pub(super) preview_index: Option<usize>,
    pub(super) source_views: HashMap<(PathBuf, Option<String>), SourceView>,
    pub(super) pending_source: Option<(usize, WorkerJob<SourceView>)>,
    /// Enter was pressed while the selected source mark's preview loaded.
    pub(super) pending_accept: bool,
    /// Labels for marks in other files, read off the UI thread.
    pub(super) label_job: Option<WorkerJob<Vec<LoadedMarkSource>>>,
}

/// Marks by file for the label worker: candidate index and mark.
type PendingMarkFiles = HashMap<(PathBuf, Option<String>), Vec<(usize, FileMark)>>;

/// A marked file the label worker read, and the labels of its marks by
/// candidate index.
pub(super) struct LoadedMarkSource {
    key: (PathBuf, Option<String>),
    source: MarkSource,
    labels: Vec<(usize, MarkLabel)>,
}

// A preview is a short-lived return value that moves once into the window;
// boxing the larger variant would only add an allocation per preview.
#[allow(clippy::large_enum_variant)]
pub(super) enum MarkPreview {
    Outline(App),
    Source(SourceView),
}

impl SearchSelection for MarkPicker {
    fn match_count(&self) -> usize {
        self.matches.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn select_index(&mut self, index: usize) {
        self.selected = index;
    }
}

pub(super) struct MarkLabel {
    location: String,
    pub(super) line: String,
    pub(super) context: String,
    pub(super) colored: Option<String>,
}

pub(super) struct MarkSource {
    text: String,
    line_offsets: Vec<usize>,
    /// Rows of a `git show` view, colored by delta.
    colored_rows: Option<Vec<String>>,
    /// Syntax-colored marked lines of a source file, by line, prepared by
    /// the label worker.
    colored_lines: HashMap<usize, String>,
    /// First and last line of each Org block or Markdown fence.
    pub(super) blocks: Vec<(usize, usize)>,
}

impl MarkSource {
    pub(super) fn new(path: &Path, text: String, colored_rows: Option<Vec<String>>) -> Self {
        let line_offsets = source_line_offsets(&text);
        let byte_ranges = match ViewKind::of(path) {
            ViewKind::Org => source_block_ranges(&text),
            ViewKind::Markdown => markdown_fence_ranges(&text),
            _ => Vec::new(),
        };
        let line_of = |offset: usize| line_offsets.partition_point(|start| *start <= offset);
        let blocks = byte_ranges
            .into_iter()
            .map(|(start, end)| (line_of(start), line_of(end.saturating_sub(1))))
            .collect();
        Self {
            text,
            line_offsets,
            colored_rows,
            colored_lines: HashMap::new(),
            blocks,
        }
    }
}

/// Byte ranges of Markdown fenced code blocks. A fence closes only on a line
/// of the same character, at least as long as the opener; an unclosed fence
/// runs to the end of the file.
fn markdown_fence_ranges(source: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut open: Option<(usize, u8, usize)> = None;
    let mut offset = 0;
    for raw in source.split_inclusive('\n') {
        let trimmed = raw.trim_start_matches(' ').trim_end();
        let fence = trimmed
            .as_bytes()
            .first()
            .copied()
            .filter(|byte| *byte == b'`' || *byte == b'~');
        let run = fence.map_or(0, |byte| {
            trimmed.bytes().take_while(|next| *next == byte).count()
        });
        match (open, fence) {
            (Some((start, marker, length)), Some(byte))
                if byte == marker && run >= length && trimmed.len() == run =>
            {
                ranges.push((start, offset + raw.len()));
                open = None;
            }
            (None, Some(byte)) if run >= 3 => open = Some((offset, byte, run)),
            _ => {}
        }
        offset += raw.len();
    }
    if let Some((start, _, _)) = open {
        ranges.push((start, source.len()));
    }
    ranges
}

impl MarkLabel {
    /// The label shown until the mark's file has been read.
    fn loading(saved: &FileMark) -> Self {
        let mut label = mark_label(saved, "", &[]);
        label.line = "…".to_owned();
        label
    }

    fn searchable(&self) -> String {
        format!("{}  {}  {}", self.location, self.line, self.context)
    }
}

pub(super) fn file_mark_source(mark: &FileMark) -> io::Result<OutlineDocument<'static>> {
    let link = FileLink {
        path: mark.path.clone(),
        revision: mark.revision.clone(),
        line: None,
        search: None,
    };
    let source = String::from_utf8(file_link_bytes(&link)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(OutlineDocument::from_source(ViewKind::of(&mark.path), &source, &mark.path).into_owned())
}

fn mark_source_line<'a>(source: &'a str, offsets: &[usize], line: usize) -> Option<&'a str> {
    let start = *offsets.get(line.checked_sub(1)?)?;
    let end = offsets.get(line).copied().unwrap_or(source.len());
    source
        .get(start..end)
        .map(|line| line.trim_end_matches(['\r', '\n']))
}

/// One marked line of a source file, syntax-colored by bat. Runs in the
/// label worker: bat colors from the start of the file.
fn highlight_source_mark_line(
    _permit: &WorkerPermit,
    text: &str,
    path: &Path,
    line: usize,
) -> Option<String> {
    let mut printer = PrettyPrinter::new();
    printer
        .line_numbers(false)
        .grid(false)
        .header(false)
        .snip(false)
        .input(Input::from_bytes(text.as_bytes()).name(path))
        .line_ranges(LineRanges::from(vec![LineRange::new(line, line)]))
        // Wide enough that bat never wraps; rows are clipped when drawn.
        .term_width(1024);
    let mut rendered = String::new();
    printer.print_with_writer(Some(&mut rendered)).ok()?;
    rendered.lines().next().map(str::to_owned)
}

/// The rendered row of a mark's line for the picker. Org and Markdown lines
/// render with the block, fence, table or drawer they sit in; source lines
/// use the colors the label worker prepared.
pub(super) fn colored_mark_line(
    source: &MarkSource,
    path: &Path,
    line: usize,
    width: usize,
) -> Option<String> {
    if ViewKind::of(path) == ViewKind::Source {
        if git_show_location(path).is_some() {
            return source
                .colored_rows
                .as_ref()?
                .get(line.checked_sub(1)?)
                .cloned();
        }
        return source.colored_lines.get(&line).cloned();
    }
    let target = mark_source_line(&source.text, &source.line_offsets, line)?;
    let mut first = line;
    if let Some(&(start, _)) = source
        .blocks
        .iter()
        .find(|(start, end)| (*start..=*end).contains(&line))
    {
        first = start;
    } else if target.trim_start().starts_with('|') {
        while first > 1
            && first > line.saturating_sub(256)
            && mark_source_line(&source.text, &source.line_offsets, first - 1)
                .is_some_and(|previous| previous.trim_start().starts_with('|'))
        {
            first -= 1;
        }
    } else {
        for previous in (line.saturating_sub(256).max(1)..line).rev() {
            let trimmed = mark_source_line(&source.text, &source.line_offsets, previous)?.trim();
            if trimmed.eq_ignore_ascii_case(":END:") {
                break;
            }
            if trimmed.eq_ignore_ascii_case(":PROPERTIES:") {
                first = previous;
                break;
            }
        }
    }
    let start = *source.line_offsets.get(first - 1)?;
    let end = source
        .line_offsets
        .get(line)
        .copied()
        .unwrap_or(source.text.len());
    let mut fragment = source.text.get(start..end)?.to_owned();
    if first < line {
        // Close the block the fragment starts inside; an unterminated block
        // is plain text in Org and in the renderer.
        let opener = mark_source_line(&source.text, &source.line_offsets, first)?.trim();
        if !fragment.ends_with('\n') {
            fragment.push('\n');
        }
        if ViewKind::of(path) == ViewKind::Markdown
            && (opener.starts_with("```") || opener.starts_with("~~~"))
        {
            let marker = opener.as_bytes()[0];
            let length = opener.bytes().take_while(|byte| *byte == marker).count();
            fragment.push_str(&opener[..length]);
            fragment.push('\n');
        } else if crate::render::starts_ascii_ci(opener, "#+begin_") {
            let kind = opener[8..].split_whitespace().next().unwrap_or("");
            fragment.push_str("#+end_");
            fragment.push_str(kind);
            fragment.push('\n');
        }
    }
    let prepared = ViewKind::of(path).prepare(&fragment);
    let rendered = render_view_with_layout(
        &prepared,
        width.max(20),
        true,
        &HashSet::new(),
        true,
        crate::render::ParagraphLayout::for_path(path),
    );
    let local_line = line - first + 1;
    let row = rendered.row_for_line(local_line)?;
    rendered.text.lines().nth(row).map(str::to_owned)
}

/// Read the files of marks outside the document on screen and label them.
fn load_mark_sources(
    permit: &WorkerPermit,
    pending: PendingMarkFiles,
    width: usize,
) -> Vec<LoadedMarkSource> {
    pending
        .into_iter()
        .map(|(key, marks)| {
            let (path, revision) = &key;
            let (text, colored_rows) = if git_show_location(path).is_some() {
                git_show_content(path, width).ok().map_or_else(
                    || (String::new(), None),
                    |(bytes, rows)| (String::from_utf8(bytes).unwrap_or_default(), Some(rows)),
                )
            } else {
                let link = FileLink {
                    path: path.clone(),
                    revision: revision.clone(),
                    line: None,
                    search: None,
                };
                (
                    file_link_bytes(&link)
                        .ok()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .unwrap_or_default(),
                    None,
                )
            };
            let mut source = MarkSource::new(path, text, colored_rows);
            if ViewKind::of(path) == ViewKind::Source && source.colored_rows.is_none() {
                for (_, saved) in &marks {
                    let line = saved.mark.source_line;
                    if let Some(colored) =
                        highlight_source_mark_line(permit, &source.text, path, line)
                    {
                        source.colored_lines.insert(line, colored);
                    }
                }
            }
            let labels = marks
                .iter()
                .map(|(index, saved)| {
                    (
                        *index,
                        mark_label(saved, &source.text, &source.line_offsets),
                    )
                })
                .collect();
            LoadedMarkSource {
                key,
                source,
                labels,
            }
        })
        .collect()
}

pub(super) fn mark_label(saved: &FileMark, source: &str, offsets: &[usize]) -> MarkLabel {
    let line = mark_source_line(source, offsets, saved.mark.source_line)
        .map(|line| {
            line.trim_end()
                .chars()
                .map(|ch| {
                    if ch == '\t' {
                        ' '
                    } else if ch.is_control() {
                        '�'
                    } else {
                        ch
                    }
                })
                .collect::<String>()
        })
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| "⟨blank line⟩".to_owned());
    let context = saved
        .mark
        .heading_offset
        .and_then(|_| {
            saved
                .mark
                .source_line
                .checked_sub(saved.mark.line_in_heading)
        })
        .filter(|heading_line| *heading_line != saved.mark.source_line)
        .and_then(|heading_line| mark_source_line(source, offsets, heading_line))
        .map(|heading| heading.trim().trim_start_matches(['*', '#']).trim())
        .filter(|heading| !heading.is_empty() && *heading != line.trim())
        .unwrap_or("")
        .to_owned();
    let revision = saved
        .revision
        .as_deref()
        .map_or(String::new(), |revision| format!("@{revision}"));
    MarkLabel {
        location: format!(
            "{}{}:{}",
            display_path(&saved.path),
            revision,
            saved.mark.source_line
        ),
        line,
        context,
        colored: None,
    }
}

pub(super) fn mark_picker_row_label(
    saved: &FileMark,
    label: &MarkLabel,
    width: usize,
    single_file: bool,
    single_revision: bool,
) -> (String, String, String) {
    if single_file {
        let revision = if single_revision {
            String::new()
        } else {
            saved
                .revision
                .as_deref()
                .map_or(String::new(), |revision| format!("@{revision}:"))
        };
        return (
            format!("{revision}{}", saved.mark.source_line),
            label.line.clone(),
            label.context.clone(),
        );
    }
    if visible_width(&label.location) + 2 + visible_width(&label.line) <= width {
        return (
            label.location.clone(),
            label.line.clone(),
            label.context.clone(),
        );
    }
    let revision = saved
        .revision
        .as_deref()
        .map_or(String::new(), |revision| format!("@{revision}"));
    let suffix = format!("{revision}:{}", saved.mark.source_line);
    let line_budget = visible_width(&label.line).min(width * 2 / 3);
    let path_budget = width.saturating_sub(line_budget + 2 + visible_width(&suffix));
    let path = modeline_file_label(&display_path(&saved.path), path_budget);
    (
        format!("{path}{suffix}"),
        label.line.clone(),
        label.context.clone(),
    )
}

pub(super) fn preview_mark(
    saved: &FileMark,
    source: &OutlineDocument<'_>,
    width: usize,
    height: usize,
    rows: usize,
) -> App {
    let section = zoom_source_section(
        source,
        &InitialTarget::Jump(JumpTarget::Line(saved.mark.source_line)),
    )
    .unwrap_or(source);
    let start = section.as_ptr() as usize - source.as_ptr() as usize;
    let newlines = |text: &str| text.bytes().filter(|byte| *byte == b'\n').count();
    let line_base = newlines(&source[..start]);
    let end = preview_end(
        source,
        start + section.len(),
        line_base + newlines(section) + 1,
        saved.mark.source_line + 2 * height,
    );
    let mut app = App::from_document(&source.section(start..end), &saved.path, width, height);
    app.source_byte_base = start;
    app.source_line_base = line_base;
    app.total_source_lines = source.lines().count();
    app.title = document_title(source);
    app.picker_rows = Some(rows);
    app.marks.push(saved.mark);
    if !app.pop_mark() {
        app = App::from_document(source, &saved.path, width, height);
        app.picker_rows = Some(rows);
        app.marks.clear();
        app.marks.push(saved.mark);
        app.pop_mark();
    }
    app.center_cursor();
    app
}

/// Where a mark preview's text ends: the end of the mark's section, which
/// starts line `line`, or, when that is before line `fill_line`, the first
/// heading at or after that line, so a short section is followed by the
/// text after it rather than blank rows. Scans only the lines up to that
/// heading.
fn preview_end(source: &str, section_end: usize, mut line: usize, fill_line: usize) -> usize {
    let mut offset = section_end;
    for text in source[section_end..].split_inclusive('\n') {
        if line >= fill_line && crate::org_scan::heading_level(text).is_some() {
            return offset;
        }
        offset += text.len();
        line += 1;
    }
    source.len()
}

pub(super) fn spawn_full_mark_view(
    source: OutlineDocument<'static>,
    path: PathBuf,
    width: usize,
    height: usize,
) -> mpsc::Receiver<App> {
    let (tx, rx) = mpsc::channel();
    spawn_named("ov-mark-view", move || {
        let prepared = App::from_document(&source, &path, width, height);
        let _ = tx.send(prepared);
    });
    rx
}

impl MarkPicker {
    /// Handles one input while the picker is open. The picker owns the
    /// window it opened from, so it takes itself by value: `Keep` hands it
    /// back, `Closed` has put the origin back in `nav`, and `Accepted` has
    /// shown the chosen mark, leaving the visit for the caller to settle.
    pub(super) fn handle(
        mut self: Box<Self>,
        input: Event,
        nav: &mut Navigation,
        source: &OutlineDocument<'_>,
        screen: ScreenSize,
    ) -> Action {
        let mut refresh_preview = false;
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc
                    || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g')
                {
                    nav.app = self.origin;
                    nav.app.picker_rows = None;
                    nav.source_view = self.origin_source_view;
                    if let Some(view) = &mut nav.source_view {
                        view.set_external_picker_rows(None);
                    }
                    nav.stage_rx = self.origin_stage_rx;
                    return Action::Closed;
                }
                if key.code == KeyCode::Enter {
                    if let Some(&index) = self.matches.get(self.selected) {
                        if self.preview_index != Some(index) {
                            if self
                                .pending_source
                                .as_ref()
                                .is_some_and(|(pending, _)| *pending == index)
                            {
                                // Accept once the source preview is ready.
                                self.pending_accept = true;
                            } else {
                                nav.app.echo_message =
                                    Some("Selected mark could not be previewed".to_owned());
                            }
                            return Action::Keep(self);
                        }
                        let mut ordered = std::mem::take(&mut self.candidates);
                        promote_mark(&mut ordered, index);
                        let selected = ordered.pop().unwrap();
                        let visit = nav.accept_mark(
                            MarkOrigin {
                                app: self.origin,
                                source_view: self.origin_source_view,
                                stage_rx: self.origin_stage_rx,
                            },
                            selected,
                            ordered,
                            self.preview_source.take(),
                            screen.width,
                            screen.height,
                        );
                        return Action::Accepted(visit);
                    }
                    nav.app = self.origin;
                    nav.app.picker_rows = None;
                    nav.source_view = self.origin_source_view;
                    if let Some(view) = &mut nav.source_view {
                        view.set_external_picker_rows(None);
                    }
                    nav.stage_rx = self.origin_stage_rx;
                    return Action::Closed;
                }
                if let Some(direction) = search_ui::selection_key_direction(key) {
                    self.step(direction, search_ui::selection_key_wrap(key));
                    refresh_preview = true;
                } else if let Some(amount) = mark_picker_page_step(key, &self, screen.height) {
                    self.step(amount, false);
                    refresh_preview = true;
                } else if source_view::edit_query(&mut self.query, &mut self.input_cursor, key)
                    == source_view::QueryEdit::Changed
                {
                    self.refresh();
                    refresh_preview = true;
                }
            }
            Event::Resize(..) => {
                for label in &mut self.labels {
                    label.colored = None;
                }
                let rows = self.rows(screen.height);
                nav.app.picker_rows = Some(rows);
                nav.app.reflow(screen.width, screen.height);
                nav.app.center_cursor();
                if self.preview_index.is_none() && self.origin_source_view.is_none() {
                    self.origin.picker_rows = Some(rows);
                    self.origin.reflow(screen.width, screen.height);
                    self.origin.ensure_visible();
                }
                // The origin view is drawn while no mark is previewed, so
                // it follows the screen too.
                for view in [nav.source_view.as_mut(), self.origin_source_view.as_mut()]
                    .into_iter()
                    .flatten()
                {
                    view.resize(screen.width, screen.height);
                    view.set_external_picker_rows(Some(rows));
                }
            }
            Event::Mouse(mouse) => {
                refresh_preview = self.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    self.panel_rows(&nav.app, nav.source_view.as_ref()).results,
                    self.rows(screen.height),
                );
                if !refresh_preview && wheel_direction(mouse.kind).is_some() {
                    if let Some(view) = &mut nav.source_view {
                        view.handle(Event::Mouse(mouse));
                    } else {
                        nav.app.mouse(mouse);
                    }
                }
            }
            _ => {}
        }
        if refresh_preview {
            self.pending_accept = false;
            let current_source = nav.document(source);
            match self.preview(
                &nav.current_path,
                nav.current_revision.as_deref(),
                current_source,
                screen.width,
                screen.height,
            ) {
                Ok(Some(MarkPreview::Outline(next))) => {
                    if let Some(view) = nav.source_view.take() {
                        self.source_views.insert(view.mark_key(), view);
                    }
                    nav.app = next;
                }
                Ok(Some(MarkPreview::Source(next))) => {
                    if let Some(view) = nav.source_view.replace(next) {
                        self.source_views.insert(view.mark_key(), view);
                    }
                }
                Ok(None) => {
                    nav.app.picker_rows = Some(self.rows(screen.height));
                    nav.app.center_cursor();
                }
                Err(error) => nav.app.echo_message = Some(format!("Mark preview failed: {error}")),
            }
        }
        Action::Keep(self)
    }

    pub(super) fn new(
        origin: App,
        origin_source_view: Option<SourceView>,
        origin_stage_rx: Option<mpsc::Receiver<App>>,
        global: &GlobalMarkRing,
        current_path: &Path,
        current_revision: Option<&str>,
        current_source: &str,
    ) -> Self {
        let mut candidates = global.earlier_files.clone();
        candidates.extend(origin.marks.iter().copied().map(|mark| FileMark {
            path: current_path.to_owned(),
            revision: current_revision.map(str::to_owned),
            mark,
        }));
        drop_repeated_marks(&mut candidates);
        // The Org document on screen labels its marks from memory; every
        // other file is read by a worker, so `r` never waits for a disk
        // read, `git show` or delta.
        let mut sources: HashMap<(PathBuf, Option<String>), MarkSource> = HashMap::new();
        if ViewKind::of(current_path) == ViewKind::Org
            && candidates.iter().any(|saved| {
                saved.path == current_path && saved.revision.as_deref() == current_revision
            })
        {
            sources.insert(
                (current_path.to_owned(), current_revision.map(str::to_owned)),
                MarkSource::new(current_path, current_source.to_owned(), None),
            );
        }
        let mut pending: PendingMarkFiles = HashMap::new();
        let labels = candidates
            .iter()
            .enumerate()
            .map(|(index, saved)| {
                let key = (saved.path.clone(), saved.revision.clone());
                if let Some(source) = sources.get(&key) {
                    mark_label(saved, &source.text, &source.line_offsets)
                } else {
                    pending.entry(key).or_default().push((index, saved.clone()));
                    MarkLabel::loading(saved)
                }
            })
            .collect();
        let width = origin.width;
        let label_job = (!pending.is_empty()).then(|| {
            WorkerJob::spawn("Mark labels", move |permit| {
                Ok(load_mark_sources(permit, pending, width))
            })
        });
        let matches = (0..candidates.len()).rev().collect();
        let preview_index = candidates.len().checked_sub(1);
        Self {
            origin,
            origin_source_view,
            origin_stage_rx,
            candidates,
            labels,
            sources,
            matches,
            selected: 0,
            query: String::new(),
            input_cursor: 0,
            preview_source: None,
            preview_index,
            source_views: HashMap::new(),
            pending_source: None,
            pending_accept: false,
            label_job,
        }
    }

    /// Install the labels the worker read. The selected mark stays selected.
    pub(super) fn poll_labels(&mut self) -> bool {
        let Some(result) = self.label_job.as_ref().and_then(WorkerJob::poll) else {
            return false;
        };
        self.label_job = None;
        for loaded in result.unwrap_or_default() {
            for (index, label) in loaded.labels {
                self.labels[index] = label;
            }
            self.sources.insert(loaded.key, loaded.source);
        }
        let selected = self.matches.get(self.selected).copied();
        self.refresh();
        if let Some(position) =
            selected.and_then(|selected| self.matches.iter().position(|index| *index == selected))
        {
            self.selected = position;
        }
        true
    }

    #[cfg(test)]
    pub(super) fn wait_for_labels(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.label_job.is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "mark labels did not load"
            );
            self.poll_labels();
            std::thread::yield_now();
        }
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        Self::rows_for_height(height)
    }

    fn rows_for_height(height: usize) -> usize {
        fixed_panel_rows(height, height / 2)
    }

    /// What is on screen: the origin until a mark is previewed, then the
    /// preview in `app` or `source_view`.
    fn shown<'a>(
        &'a self,
        app: &'a App,
        source_view: Option<&'a SourceView>,
    ) -> (&'a App, Option<&'a SourceView>) {
        if source_view.is_some() || self.preview_index.is_some() {
            return (app, source_view);
        }
        match &self.origin_source_view {
            Some(view) => (app, Some(view)),
            None => (&self.origin, None),
        }
    }

    pub(super) fn panel_rows(&self, app: &App, source_view: Option<&SourceView>) -> PanelRows {
        let (app, source_view) = self.shown(app, source_view);
        let (body_start, viewport, height) = source_view.map_or_else(
            || (super::HEADER_ROWS, app.viewport_height(), app.height),
            |view| {
                let (_, height, body_start, viewport) = view.panel_geometry();
                (body_start, viewport, height)
            },
        );
        PanelRows::after_viewport(body_start, viewport, height)
    }

    pub(super) fn refresh(&mut self) {
        let matcher = HeadingMatcher::new(&self.query);
        self.matches = (0..self.candidates.len())
            .rev()
            .filter(|index| matcher.matches(&self.labels[*index].searchable()))
            .collect();
        self.selected = 0;
    }

    pub(super) fn step(&mut self, amount: isize, wrap: bool) {
        if let Some(next) = stepped_index(self.selected, self.matches.len(), amount, wrap) {
            self.selected = next;
        }
    }

    pub(super) fn preview(
        &mut self,
        current_path: &Path,
        current_revision: Option<&str>,
        current_source: &OutlineDocument<'_>,
        width: usize,
        height: usize,
    ) -> io::Result<Option<MarkPreview>> {
        let Some(&index) = self.matches.get(self.selected) else {
            return Ok(None);
        };
        if self.preview_index == Some(index) {
            return Ok(None);
        }
        let saved = &self.candidates[index];
        if ViewKind::of(&saved.path) == ViewKind::Source {
            self.preview_source = None;
            let key = (saved.path.clone(), saved.revision.clone());
            if self
                .pending_source
                .as_ref()
                .is_some_and(|(pending, _)| *pending == index)
            {
                return Ok(None);
            }
            let rows = Some(self.rows(height));
            let mark = saved.source_mark();
            let job = if let Some(view) = self.source_views.remove(&key) {
                prepare_existing_source(view, mark, width, height, rows)
            } else {
                prepared_source(
                    FileLink {
                        path: saved.path.clone(),
                        revision: saved.revision.clone(),
                        line: None,
                        search: None,
                    },
                    mark,
                    width,
                    height,
                    rows,
                )
            };
            self.pending_source = Some((index, job));
            Ok(None)
        } else if saved.path == current_path && saved.revision.as_deref() == current_revision {
            self.pending_source = None;
            self.preview_source = None;
            let app = preview_mark(saved, current_source, width, height, self.rows(height));
            self.preview_index = Some(index);
            Ok(Some(MarkPreview::Outline(app)))
        } else {
            self.pending_source = None;
            let source = file_mark_source(saved)?;
            let app = preview_mark(saved, &source, width, height, self.rows(height));
            self.preview_source = Some(source);
            self.preview_index = Some(index);
            Ok(Some(MarkPreview::Outline(app)))
        }
    }

    pub(super) fn poll_source_preview(
        &mut self,
        width: usize,
        height: usize,
    ) -> Option<Result<MarkPreview, String>> {
        let (index, job) = self.pending_source.as_ref()?;
        let result = job.poll()?;
        let index = *index;
        self.pending_source = None;
        if self.matches.get(self.selected) != Some(&index) {
            return None;
        }
        match result {
            Ok(view) => {
                let (prepared_width, prepared_height, _, _) = view.panel_geometry();
                if (prepared_width, prepared_height) != (width, height) {
                    let rows = self.rows(height);
                    self.pending_source = Some((
                        index,
                        prepare_existing_source(
                            view,
                            self.candidates[index].source_mark(),
                            width,
                            height,
                            Some(rows),
                        ),
                    ));
                    return None;
                }
                self.preview_index = Some(index);
                Some(Ok(MarkPreview::Source(view)))
            }
            Err(error) => Some(Err(error)),
        }
    }

    pub(super) fn draw(
        &mut self,
        output: &mut impl Write,
        app: &App,
        source_view: Option<&SourceView>,
    ) -> io::Result<()> {
        let (app, source_view) = self.shown(app, source_view);
        let (width, height) = source_view.map_or((app.width, app.height), |view| {
            let (width, height, _, _) = view.panel_geometry();
            (width, height)
        });
        let rows = self.rows(height);
        let panel = self.panel_rows(app, source_view);
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  Marks:\x1b[0m {}",
            selection_counter(self.selected, self.matches.len(), self.candidates.len()),
            search_prompt(&self.query, self.query[..self.input_cursor].chars().count())
        );
        queue!(
            output,
            MoveTo(0, panel.prompt as u16),
            Print(paint_search_prompt(&prompt, width))
        )?;
        let first = first_visible_match(self.matches.len(), self.selected, rows);
        let matcher = HeadingMatcher::new(&self.query);
        let single_file = self.matches.first().is_some_and(|first| {
            self.matches
                .iter()
                .all(|index| self.candidates[*index].path == self.candidates[*first].path)
        });
        let single_revision = self.matches.first().is_some_and(|first| {
            self.matches
                .iter()
                .all(|index| self.candidates[*index].revision == self.candidates[*first].revision)
        });
        for (screen_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            if self.labels[index].colored.is_none() {
                let saved = &self.candidates[index];
                let key = (saved.path.clone(), saved.revision.clone());
                self.labels[index].colored = self.sources.get(&key).and_then(|source| {
                    colored_mark_line(source, &saved.path, saved.mark.source_line, width)
                });
            }
            let label = &self.labels[index];
            let (location, line, context) = mark_picker_row_label(
                &self.candidates[index],
                label,
                width.saturating_sub(1),
                single_file,
                single_revision,
            );
            let colored_line = label.colored.as_deref().unwrap_or(&line);
            let show_context = !context.is_empty()
                && visible_width(&location)
                    + 2
                    + visible_width(colored_line)
                    + 3
                    + visible_width(&context)
                    <= width.saturating_sub(1);
            let colored = if show_context {
                format!("\x1b[38;2;137;140;145m{location}\x1b[0m  {colored_line}\x1b[38;2;137;140;145m  · {context}\x1b[0m")
            } else {
                format!("\x1b[38;2;137;140;145m{location}\x1b[0m  {colored_line}")
            };
            let plain = strip_ansi(&colored);
            let ranges = matcher.ranges(&plain).unwrap_or_default();
            let colored = highlight_ranges(&colored, ranges, first + screen_row == self.selected);
            let colored = paint_search_row(
                &colored,
                width.saturating_sub(1),
                first + screen_row == self.selected,
            );
            queue!(
                output,
                MoveTo(0, (panel.results + screen_row) as u16),
                Print(colored)
            )?;
        }
        for row in self.matches.len().saturating_sub(first).min(rows)..rows {
            queue!(
                output,
                MoveTo(0, (panel.results + row) as u16),
                Print(paint_search_row("", width.saturating_sub(1), false))
            )?;
        }
        Ok(())
    }
}

/// Tab and S-Tab step one mark, PageDown and PageUp half the list. Keys
/// match their modifiers exactly, as in the document view.
pub(super) fn mark_picker_page_step(
    key: KeyEvent,
    picker: &MarkPicker,
    height: usize,
) -> Option<isize> {
    let half = half_page(picker.rows(height)) as isize;
    match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Tab) => Some(1),
        (KeyModifiers::NONE | KeyModifiers::SHIFT, KeyCode::BackTab) => Some(-1),
        (KeyModifiers::NONE, KeyCode::PageDown) => Some(half),
        (KeyModifiers::NONE, KeyCode::PageUp) => Some(-half),
        _ => None,
    }
}

/// Keep only the most recent of marks on the same line of the same file:
/// their rows would read the same. A location is recorded again whenever
/// a route leaves it, and the ring only skips a repeat of its latest entry.
fn drop_repeated_marks(candidates: &mut Vec<FileMark>) {
    let mut index = candidates.len();
    while index > 0 {
        index -= 1;
        let saved = &candidates[index];
        let repeated = candidates[index + 1..].iter().any(|later| {
            later.mark.source_line == saved.mark.source_line
                && later.path == saved.path
                && later.revision == saved.revision
        });
        if repeated {
            candidates.remove(index);
        }
    }
}

/// Open the mark picker from a document on `r`, previewing the newest mark.
/// A source-file mark is prepared off the UI thread like any source preview;
/// the document stays on screen until it is ready.
pub(super) fn open_mark_picker(
    nav: &mut Navigation,
    startup: &OutlineDocument<'_>,
    width: usize,
    height: usize,
) -> Result<MarkPicker, String> {
    let saved = nav
        .app
        .marks
        .last()
        .copied()
        .map(|mark| FileMark {
            path: nav.current_path.clone(),
            revision: nav.current_revision.clone(),
            mark,
        })
        .or_else(|| nav.global_marks.earlier_files.last().cloned())
        .ok_or_else(|| "Mark ring is empty".to_owned())?;
    let current_source = nav.switched_source.as_ref().unwrap_or(startup);
    let here = saved.path == nav.current_path && saved.revision == nav.current_revision;
    if ViewKind::of(&saved.path) == ViewKind::Source {
        let placeholder = App::new("", &nav.current_path, width, height);
        let origin = std::mem::replace(&mut nav.app, placeholder);
        let mut picker = MarkPicker::new(
            origin,
            None,
            nav.stage_rx.take(),
            &nav.global_marks,
            &nav.current_path,
            nav.current_revision.as_deref(),
            current_source,
        );
        picker.origin.picker_rows = Some(picker.rows(height));
        picker.origin.ensure_visible();
        picker.preview_index = None;
        if let Err(error) = picker.preview(
            &nav.current_path,
            nav.current_revision.as_deref(),
            current_source,
            width,
            height,
        ) {
            nav.app = picker.origin;
            nav.app.picker_rows = None;
            nav.stage_rx = picker.origin_stage_rx;
            return Err(format!("Mark preview failed: {error}"));
        }
        return Ok(picker);
    }
    let owned = if here {
        None
    } else {
        Some(file_mark_source(&saved).map_err(|_| "Could not open latest mark".to_owned())?)
    };
    let preview = preview_mark(
        &saved,
        owned.as_ref().unwrap_or(current_source),
        width,
        height,
        MarkPicker::rows_for_height(height),
    );
    let origin = std::mem::replace(&mut nav.app, preview);
    let mut picker = MarkPicker::new(
        origin,
        None,
        nav.stage_rx.take(),
        &nav.global_marks,
        &nav.current_path,
        nav.current_revision.as_deref(),
        current_source,
    );
    picker.preview_source = owned;
    Ok(picker)
}
