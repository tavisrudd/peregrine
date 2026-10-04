//! The one mark picker, over the global mark ring (`r`) or the marks of the
//! buffer on screen (`g m`): mark labels and coloured source lines, previews
//! of each mark's buffer, and loading mark sources off the UI thread.
//!
//! A buffer's ring is not stored apart from the global one. The buffer
//! holds the marks set since it was shown (`buffer::BufferMarks`), and
//! leaving it moves them to the global ring under its key (path and
//! revision), so its ring is those marks and the global ring's entries for
//! it. `r` lists every mark and `g m` only the buffer's: one list, one
//! filter, and the same accept for both.

use super::orderless::Candidate;
use super::window::{
    FrameLayout, MarkContextRequest, MarkLocationBudgetRequest, MarkLocationFitRequest,
    MouseTarget, ResponsivePolicy,
};
use super::{
    async_open::{spawn_named, WorkerJob, WorkerPermit},
    canvas::Canvas,
    file_link_bytes, load_buffer_text, modeline_file_label,
    motion::OutlineMotion,
    navigation::{BufferKey, Navigation, Visit},
    preview::{Landing, Preview, PreviewOptions, Target},
    promote_mark, search_prompt,
    search_ui::{
        self, draw_prompt, draw_result, first_visible_match, selection_counter, SearchSelection,
        PROMPT_STYLE as SEARCH_PROMPT_STYLE,
    },
    source_line_offsets, source_view, strip_ansi, wheel_direction, zoom_source_section, App,
    FileLink, FileMark, InitialTarget, JumpTarget, Orderless, ScreenSize,
};
use crate::{
    document::{OutlineDocument, Projection},
    mode::{mode_for, MajorMode},
    paths::display_path,
    render::{document_title, render_view_with_layout, visible_width},
};
use bat::{
    line_range::{LineRange, LineRanges},
    Input, PrettyPrinter,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
};

/// Which mark ring a mark picker lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ring {
    /// `r`: the global ring, with the marks of the buffer on screen.
    Global,
    /// `g m`: the marks of the buffer on screen, including those it left
    /// in the global ring on earlier visits.
    Buffer,
}

impl Ring {
    fn preview_options(self) -> PreviewOptions {
        match self {
            Self::Global => PreviewOptions::MARKS,
            Self::Buffer => PreviewOptions::FILE_MARKS,
        }
    }

    fn empty_message(self) -> &'static str {
        match self {
            Self::Global => "Mark ring is empty",
            Self::Buffer => "No marks in this buffer",
        }
    }
}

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
    pub(super) candidates: Vec<FileMark>,
    pub(super) labels: Vec<MarkLabel>,
    /// The theme generation of the labels' `colored` rows.
    labels_theme: u64,
    pub(super) sources: HashMap<(PathBuf, Option<String>), MarkSource>,
    pub(super) matches: Vec<usize>,
    pub(super) selected: usize,
    pub(super) query: String,
    pub(super) input_cursor: usize,
    /// The selected mark's preview in the window.
    pub(super) preview: Preview,
    /// Labels for marks in other files, read off the UI thread.
    pub(super) label_job: Option<WorkerJob<Vec<LoadedMarkSource>>>,
    /// Whether each candidate is in the listed ring, decided once.
    in_scope: Vec<bool>,
    /// How many candidates are listed before the query filters them.
    listed: usize,
    /// The text of the buffer on screen when it is no file on disk, such
    /// as `*log*`, for previews of its marks.
    own_text: Option<(BufferKey, Arc<Projection<'static>>)>,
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
    /// The major mode the file's text is in.
    mode: &'static MajorMode,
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
    pub(super) fn new(
        mode: &'static MajorMode,
        text: String,
        colored_rows: Option<Vec<String>>,
    ) -> Self {
        let line_offsets = source_line_offsets(&text);
        let byte_ranges = mode
            .document()
            .map_or_else(Vec::new, |document| document.block_ranges(&text));
        let line_of = |offset: usize| line_offsets.partition_point(|start| *start <= offset);
        let blocks = byte_ranges
            .into_iter()
            .map(|(start, end)| (line_of(start), line_of(end.saturating_sub(1))))
            .collect();
        Self {
            mode,
            text,
            line_offsets,
            colored_rows,
            colored_lines: HashMap::new(),
            blocks,
        }
    }
}

impl MarkLabel {
    /// The label shown until the mark's file has been read.
    fn loading(saved: &FileMark) -> Self {
        let mut label = mark_label(saved, "", &[]);
        label.line = "…".to_owned();
        label
    }

    /// What the row shows beside the line: its location and context.
    fn annotation(&self) -> String {
        format!("{}  {}", self.location, self.context)
    }
}

pub(super) fn file_mark_source(mark: &FileMark) -> io::Result<crate::document::Prepared> {
    let link = FileLink {
        path: mark.path.clone(),
        revision: mark.revision.clone(),
        line: None,
        search: None,
    };
    let source = String::from_utf8(file_link_bytes(&link)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    OutlineDocument::prepare_resource(
        mode_for(&mark.path),
        crate::resource::ResourceData::from_file(
            source.into_bytes(),
            mark.revision.clone(),
            &mark.path,
        ),
        &mark.path,
        crate::document::Escapes::Dropped,
    )
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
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
pub(super) fn colored_mark_line(source: &MarkSource, line: usize, width: usize) -> Option<String> {
    let Some(document) = source.mode.document() else {
        if let Some(rows) = &source.colored_rows {
            return rows.get(line.checked_sub(1)?).cloned();
        }
        return source.colored_lines.get(&line).cloned();
    };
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
        document.close_block(opener, &mut fragment);
    }
    let prepared = source.mode.prepare(&fragment, None);
    let rendered = render_view_with_layout(
        &prepared,
        width.max(20),
        true,
        &crate::folds::Folds::new(),
        true,
        crate::render::ParagraphLayout::for_mode(source.mode),
        prepared.literal_view(),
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
            let link = FileLink {
                path: path.clone(),
                revision: revision.clone(),
                line: None,
                search: None,
            };
            let (text, colored_rows) = load_buffer_text(&link, mode_for(path), width).ok().map_or(
                (String::new(), None),
                |loaded| {
                    (
                        String::from_utf8(loaded.plain).unwrap_or_default(),
                        loaded.styled,
                    )
                },
            );
            let mut source = MarkSource::new(mode_for(path), text, colored_rows);
            if source.mode.document().is_none() && source.colored_rows.is_none() {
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
        .map(|heading| crate::render::plain_title_text(heading).into_owned())
        .unwrap_or_default();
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
    if ResponsivePolicy::mark_location_fits(MarkLocationFitRequest {
        available_cells: width,
        location_cells: visible_width(&label.location),
        line_cells: visible_width(&label.line),
    }) {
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
    let path_budget = ResponsivePolicy::mark_path_cells(MarkLocationBudgetRequest {
        available_cells: width,
        line_cells: visible_width(&label.line),
        suffix_cells: visible_width(&suffix),
    });
    let path = modeline_file_label(
        &display_path(&saved.path),
        path_budget,
        mode_for(&saved.path).document().is_some(),
    );
    (
        format!("{path}{suffix}"),
        label.line.clone(),
        label.context.clone(),
    )
}

#[cfg(test)]
pub(super) fn preview_mark(
    saved: &FileMark,
    source: &OutlineDocument,
    width: usize,
    height: usize,
    rows: usize,
) -> App {
    preview_mark_with_runtime(
        saved,
        source,
        width,
        height,
        rows,
        source.mode().create_runtime(&saved.path),
    )
}
pub(super) fn preview_mark_with_runtime(
    saved: &FileMark,
    source: &OutlineDocument,
    width: usize,
    height: usize,
    rows: usize,
    runtime: crate::mode::runtime::Runtime,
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
    let mut app = App::from_document_with_runtime(
        &source.section(start..end),
        &saved.path,
        width,
        height,
        runtime.clone(),
    );
    app.source_byte_base = start;
    app.source_line_base = line_base;
    app.total_source_lines = source.lines().count();
    app.title = document_title(source);
    app.picker_rows = Some(rows);
    app.marks.push(saved.mark);
    if !app.pop_mark() {
        app = App::from_document_with_runtime(source, &saved.path, width, height, runtime.clone());
        app.picker_rows = Some(rows);
        app.marks.clear();
        app.marks.push(saved.mark);
        app.pop_mark();
    }
    app.place_jump();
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

#[cfg(test)]
pub(super) fn spawn_full_mark_view(
    source: OutlineDocument,
    path: PathBuf,
    width: usize,
    height: usize,
) -> mpsc::Receiver<App> {
    let runtime = source.mode().create_runtime(&path);
    spawn_full_mark_view_with_runtime(source, path, width, height, runtime)
}
pub(super) fn spawn_full_mark_view_with_runtime(
    source: OutlineDocument,
    path: PathBuf,
    width: usize,
    height: usize,
    runtime: crate::mode::runtime::Runtime,
) -> mpsc::Receiver<App> {
    let (tx, rx) = mpsc::channel();
    spawn_named("ov-mark-view", move || {
        let prepared = App::from_document_with_runtime(&source, &path, width, height, runtime);
        let _ = tx.send(prepared);
    });
    rx
}

impl MarkPicker {
    /// Handles one input while the picker is open. The picker takes itself
    /// by value: `Keep` hands it back, `Closed` has put the window it opened
    /// from back in `nav`, and `Accepted` has shown the chosen mark, leaving
    /// the visit for the caller to settle.
    #[cfg(test)]
    pub(super) fn handle(
        self: Box<Self>,
        input: Event,
        nav: &mut Navigation,
        screen: ScreenSize,
        layout: FrameLayout,
    ) -> Action {
        let target = match &input {
            Event::Mouse(mouse) => layout.route_mouse(*mouse).map(|routed| routed.target),
            _ => None,
        };
        self.handle_in(input, nav, screen, layout, target)
    }

    pub(super) fn handle_in(
        mut self: Box<Self>,
        input: Event,
        nav: &mut Navigation,
        screen: ScreenSize,
        presented_layout: FrameLayout,
        mouse_target: Option<MouseTarget>,
    ) -> Action {
        let mut refresh_preview = false;
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc
                    || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g')
                {
                    self.preview.restore(nav);
                    return Action::Closed;
                }
                if key.code == KeyCode::Enter {
                    let Some(&index) = self.matches.get(self.selected) else {
                        nav.echo(search_ui::NO_MATCH.to_owned());
                        return Action::Keep(self);
                    };
                    if !self.preview.shows(&self.target(index)) {
                        if self.preview.waiting() {
                            // Accept once the preview is ready.
                            self.preview.pending_accept = true;
                        } else {
                            nav.echo("Selected mark could not be previewed".to_owned());
                        }
                        return Action::Keep(self);
                    }
                    let mut ordered = std::mem::take(&mut self.candidates);
                    promote_mark(&mut ordered, index);
                    let selected = ordered.pop().unwrap();
                    let key = (selected.path.clone(), selected.revision.clone());
                    let fresh = self
                        .preview
                        .accept(nav)
                        .filter(|(shown, _)| *shown == key)
                        .map(|(_, buffer)| buffer);
                    let visit =
                        nav.accept_mark(selected, ordered, fresh, screen.width, screen.height);
                    return Action::Accepted(visit);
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
                self.preview.resize(nav, screen.width, screen.height);
                refresh_preview = true;
            }
            Event::Mouse(mouse) => {
                let panel = presented_layout.frame_panel();
                refresh_preview = self.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    panel.candidates.y,
                    panel.candidates.height,
                );
                if !refresh_preview && wheel_direction(mouse.kind).is_some() {
                    if let Some(target) = mouse_target {
                        if let Some(view) = &mut nav.source_view {
                            view.picker_wheel(mouse, presented_layout, target);
                        } else {
                            nav.app.picker_wheel(mouse, presented_layout, target);
                        }
                    }
                }
            }
            _ => {}
        }
        if refresh_preview {
            self.preview.pending_accept = false;
            self.show_selection(nav, screen.height);
        }
        Action::Keep(self)
    }

    /// The preview target of candidate `index`: its file, at the mark.
    fn target(&self, index: usize) -> Target {
        let saved = &self.candidates[index];
        let key = (saved.path.clone(), saved.revision.clone());
        let text = self
            .own_text
            .as_ref()
            .filter(|(own, _)| *own == key)
            .map(|(_, text)| Arc::clone(text));
        Target {
            key,
            landing: Landing::Mark(saved.clone()),
            text,
        }
    }

    /// Whether candidate `saved` is in the ring this picker lists: the
    /// scoped buffer's marks (`g m`), or every mark outside a buffer the
    /// session generates, such as `*log*` or `*help*` (`r`). Those marks stay
    /// in the global ring; `r` only does not list them.
    fn in_ring(scope: Option<&BufferKey>, saved: &FileMark) -> bool {
        match scope {
            Some(key) => saved.path == key.0 && saved.revision == key.1,
            None => !mode_for(&saved.path).is_generated(),
        }
    }

    /// Preview the selected mark, leaving room for the picker below it.
    pub(super) fn show_selection(&mut self, nav: &mut Navigation, height: usize) {
        self.preview.set_picker_rows(nav, self.rows(height));
        if let Some(&index) = self.matches.get(self.selected) {
            let target = self.target(index);
            self.preview.select(target, nav);
        } else {
            self.preview.clear(nav);
        }
    }

    /// The picker over `ring`: the global ring and the marks of the buffer
    /// on screen in `nav`, whose document is `document`, or only
    /// that buffer's marks.
    pub(super) fn new(nav: &Navigation, document: &OutlineDocument, ring: Ring) -> Self {
        let current_source: &str = document;
        let current = nav.key();
        let mut candidates = nav.global_marks.earlier_files.clone();
        candidates.extend(nav.window().own_marks().into_iter().map(|mark| FileMark {
            path: current.0.clone(),
            revision: current.1.clone(),
            mark,
        }));
        drop_repeated_marks(&mut candidates);
        let scope = (ring == Ring::Buffer).then(|| current.clone());
        let in_scope: Vec<bool> = candidates
            .iter()
            .map(|saved| Self::in_ring(scope.as_ref(), saved))
            .collect();
        let listed = in_scope.iter().filter(|listed| **listed).count();
        // A buffer on screen that is no file on disk, such as `*log*`, has
        // only the text in memory.
        let own_text = nav.is_virtual().then(|| {
            let text = Projection {
                origins: None,
                text: Cow::Owned(current_source.to_owned()),
                literals: document.literals().clone(),
            };
            (current.clone(), Arc::new(text))
        });
        // The Org document on screen, and a buffer that is no file, label
        // their marks from memory; every other file is read by a worker, so
        // the picker never waits for a disk read, `git show` or delta.
        let mut sources: HashMap<(PathBuf, Option<String>), MarkSource> = HashMap::new();
        if (nav.major_mode().org_source() || own_text.is_some())
            && candidates
                .iter()
                .any(|saved| Self::in_ring(Some(&current), saved))
        {
            sources.insert(
                current.clone(),
                MarkSource::new(nav.major_mode(), current_source.to_owned(), None),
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
                    // Marks this picker does not list are never read.
                    if in_scope[index] {
                        pending.entry(key).or_default().push((index, saved.clone()));
                    }
                    MarkLabel::loading(saved)
                }
            })
            .collect();
        let width = nav.app.width;
        let label_job = (!pending.is_empty()).then(|| {
            WorkerJob::spawn("Mark labels", move |permit| {
                Ok(load_mark_sources(permit, pending, width))
            })
        });
        let mut picker = Self {
            candidates,
            labels,
            labels_theme: super::faces::generation(),
            sources,
            matches: Vec::new(),
            selected: 0,
            query: String::new(),
            input_cursor: 0,
            preview: Preview::new(ring.preview_options(), current),
            label_job,
            in_scope,
            listed,
            own_text,
        };
        picker.refresh();
        picker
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
        super::window::ResponsivePolicy::candidate_rows(
            height,
            super::window::CandidateCapacity::HalfFrame,
        )
    }

    /// Where the picker sits in a frame `height` rows tall.
    #[cfg(test)]
    pub(super) fn panel_rows(&self, height: usize) -> super::PanelRows {
        super::PanelRows::for_frame(height, self.rows(height))
    }

    pub(super) fn refresh(&mut self) {
        let matcher = Orderless::new(&self.query);
        self.matches = (0..self.candidates.len())
            .rev()
            .filter(|index| {
                self.in_scope[*index] && {
                    let label = &self.labels[*index];
                    matcher.matches(Candidate {
                        text: &label.line,
                        annotation: Some(&label.annotation()),
                    })
                }
            })
            .collect();
        self.selected = 0;
    }

    pub(super) fn draw(
        &mut self,
        canvas: &mut Canvas,
        _screen: ScreenSize,
        layout: FrameLayout,
    ) -> io::Result<()> {
        let panel = layout.panel;
        let width = panel.candidates.width;
        let rows = panel.candidates.height;
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  Marks:\x1b[0m {}",
            selection_counter(self.selected, self.matches.len(), self.listed),
            search_prompt(&self.query, self.query[..self.input_cursor].chars().count())
        );
        draw_prompt(
            &mut canvas.region(panel.prompt),
            0,
            &prompt,
            panel.prompt.width,
        );
        let mut candidates = canvas.region(panel.candidates);
        let canvas = &mut candidates;
        let first = first_visible_match(self.matches.len(), self.selected, rows);
        if self.labels_theme != super::faces::generation() {
            self.labels_theme = super::faces::generation();
            for label in &mut self.labels {
                label.colored = None;
            }
        }
        let matcher = Orderless::new(&self.query);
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
                self.labels[index].colored = self
                    .sources
                    .get(&key)
                    .and_then(|source| colored_mark_line(source, saved.mark.source_line, width));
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
            let show_context = ResponsivePolicy::mark_context(MarkContextRequest {
                allocated_columns: width,
                location_cells: if context.is_empty() {
                    0
                } else {
                    visible_width(&location)
                },
                line_cells: if context.is_empty() {
                    0
                } else {
                    visible_width(colored_line)
                },
                context_cells: visible_width(&context),
                has_context: !context.is_empty(),
            });
            let note = super::faces::COMPLETIONS_ANNOTATIONS;
            let colored = if show_context {
                format!("{note}{location}\x1b[0m  {colored_line}{note}  · {context}\x1b[0m")
            } else {
                format!("{note}{location}\x1b[0m  {colored_line}")
            };
            let ranges =
                matcher.ranges_from(&strip_ansi(colored_line), location.chars().count() + 2);
            draw_result(
                canvas,
                screen_row,
                &colored,
                width.saturating_sub(1),
                first + screen_row == self.selected,
                &ranges,
            );
        }
        search_ui::draw_blank_results(
            canvas,
            0,
            self.matches.len().saturating_sub(first).min(rows),
            rows,
            width.saturating_sub(1),
            self.matches.is_empty(),
        );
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
    if let Some(pages) = search_ui::page_key_direction(key) {
        return Some(pages * super::half_page(picker.rows(height)) as isize);
    }
    match (key.modifiers, key.code) {
        (KeyModifiers::NONE, KeyCode::Tab) => Some(1),
        (KeyModifiers::NONE | KeyModifiers::SHIFT, KeyCode::BackTab) => Some(-1),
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

/// Open the mark picker over `ring` (`r` or `g m`), previewing its newest
/// mark: the last of the buffer's own marks, or else the last the global
/// ring holds. The window's view stays on screen until that preview is
/// ready. The message for the echo area when the ring is empty.
pub(super) fn open_mark_picker(
    nav: &mut Navigation,
    startup: &OutlineDocument,
    height: usize,
    ring: Ring,
) -> Result<MarkPicker, String> {
    let mut picker = MarkPicker::new(nav, nav.document(startup), ring);
    if picker.listed == 0 {
        return Err(ring.empty_message().to_owned());
    }
    picker.show_selection(nav, height);
    Ok(picker)
}

#[cfg(test)]
mod tests {
    use super::{FileMark, MarkPicker};
    use crate::tui::Mark;
    use std::path::PathBuf;

    fn mark_in(path: &str) -> FileMark {
        FileMark {
            path: PathBuf::from(path),
            revision: None,
            mark: Mark {
                heading_offset: None,
                line_in_heading: 0,
                source_line: 3,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            },
        }
    }

    #[test]
    fn drawn_mark_context_uses_measured_line_and_inclusive_budget() {
        use crate::tui::window::{FrameLayout, PanelRequest};
        use crate::tui::{navigation::Navigation, App, Canvas, ScreenSize};
        let source = "* Heading\nbody\n";
        let path = PathBuf::from("context.org");
        let app = App::new(source, &path, 54, 30);
        app.buffer.marks.push(app.mark_for_line(2, 0, 0).unwrap());
        let nav = Navigation::new(app, None, false, path);
        let document = crate::document::OutlineDocument::org(source);
        let mut picker = MarkPicker::new(&nav, &document, super::Ring::Buffer);
        picker.labels[0].line = "界".into();
        picker.labels[0].colored = Some("\x1b[31m界\x1b[0m".into());
        picker.labels[0].context = "Parent".into();
        // Single-file location is line 2: 1+2+2+3+6 cells, plus reserved cell.
        for width in [14, 15] {
            let size = ScreenSize { width, height: 30 };
            let layout = FrameLayout::single(
                size,
                PanelRequest {
                    active: true,
                    rows: 1,
                },
                1,
            );
            let mut canvas = Canvas::new(width, 30);
            picker.draw(&mut canvas, size, layout).unwrap();
            assert_eq!(
                canvas.row_text(layout.panel.candidates.y).contains("·"),
                width == 15
            );
        }
    }

    #[test]
    fn location_formatter_keeps_full_boundary_and_single_file_revision() {
        let saved = mark_in("/long/directory/name.org");
        let label = super::MarkLabel {
            location: "directory/name.org:1".into(),
            line: "界 body".into(),
            context: "Parent".into(),
            colored: None,
        };
        let boundary =
            crate::tui::visible_width(&label.location) + 2 + crate::tui::visible_width(&label.line);
        let full = super::mark_picker_row_label(&saved, &label, boundary, false, false);
        assert_eq!(full.0, label.location);
        let compact = super::mark_picker_row_label(&saved, &label, boundary - 1, false, false);
        assert_ne!(compact.0, label.location);
        assert_eq!(
            (compact.1, compact.2),
            (label.line.clone(), label.context.clone())
        );
        let single = super::mark_picker_row_label(&saved, &label, 0, true, true);
        assert_eq!(single.0, saved.mark.source_line.to_string());
    }

    #[test]
    fn panel_draw_and_mouse_use_their_explicit_layouts() {
        use super::{Action, Ring};
        use crate::document::OutlineDocument;
        use crate::tui::{navigation::Navigation, search_ui, window::CandidateCapacity, App};
        let source: String = (0..32)
            .map(|i| format!("* Heading {i}\nbody {i}\n"))
            .collect();
        let path = PathBuf::from("panel.org");
        let app = App::new(&source, &path, 54, 30);
        for line in (1..64).step_by(2) {
            app.buffer
                .marks
                .push(app.mark_for_line(line, 0, 0).unwrap());
        }
        let mut nav = Navigation::new(app, None, false, path);
        let document = OutlineDocument::org(&source);
        let mut picker = Some(Box::new(MarkPicker::new(&nav, &document, Ring::Buffer)));
        assert!(picker.as_ref().unwrap().matches.len() >= 30);
        let matches = picker.as_ref().unwrap().matches.clone();
        search_ui::check_presented_panel_mouse(
            CandidateCapacity::HalfFrame,
            |event, screen, layout, empty| {
                let mut active = picker.take().unwrap();
                active.selected = 0;
                active.matches = if empty { Vec::new() } else { matches.clone() };
                picker = Some(match active.handle(event, &mut nav, screen, layout) {
                    Action::Keep(active) => active,
                    _ => panic!("Mouse keeps the menu open"),
                });
                picker.as_ref().unwrap().selected
            },
        );
        let mut picker = picker.unwrap();
        search_ui::check_resolved_panel_draw(
            CandidateCapacity::HalfFrame,
            |canvas, screen, layout, empty| {
                picker.matches = if empty { Vec::new() } else { matches.clone() };
                picker.draw(canvas, screen, layout).unwrap();
            },
        );
    }

    #[test]
    fn the_global_ring_does_not_list_generated_buffers() {
        for generated in [crate::mode::LOG_PATH, crate::mode::HELP_PATH] {
            let saved = mark_in(generated);
            assert!(!MarkPicker::in_ring(None, &saved), "r lists {generated}");
            // `g m` in that buffer still lists its own marks.
            let key = (saved.path.clone(), None);
            assert!(MarkPicker::in_ring(Some(&key), &saved));
        }
        assert!(MarkPicker::in_ring(None, &mark_in("notes/a.org")));
    }
}
