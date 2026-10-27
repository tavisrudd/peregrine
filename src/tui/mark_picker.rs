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
    load_buffer_text, load_resource_envelope, modeline_file_label,
    motion::OutlineMotion,
    navigation::{BufferKey, Navigation, Visit},
    preview::{Landing, Preview, PreviewOptions, Target},
    promote_mark,
    search_ui::{
        self, draw_query_prompt, draw_result, first_visible_match, selection_counter,
        SearchSelection, PROMPT_STYLE as SEARCH_PROMPT_STYLE,
    },
    source_line_offsets, source_view, wheel_direction, zoom_source_section, App, FileLink,
    FileMark, Orderless, ScreenSize,
};
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::{
    document::{OutlineDocument, Projection},
    mode::{mode_for, MajorMode},
    paths::display_path,
    render::{document_title, render_view_with_source_highlighting, visible_width, TodoKeywords},
};
use bat::{
    line_range::{LineRange, LineRanges},
    Input, PrettyPrinter,
};
use crossterm::event::{Event, KeyEventKind};
use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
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
// Keep the bounded visit value inline: boxing accepted navigation would add a
// heap allocation merely to reduce the size difference from the boxed picker.
#[allow(clippy::large_enum_variant)]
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
    /// Location format for the current match set, cached when it changes.
    single_file: bool,
    single_revision: bool,
    number_width: usize,
    /// The selected mark's preview in the window.
    pub(super) preview: Preview,
    /// Labels for marks in other files, read off the UI thread.
    pub(super) label_job: Option<WorkerJob<Vec<LoadedMarkSource>>>,
    /// Whether each candidate is in the listed ring, decided once.
    in_scope: Vec<bool>,
    /// Org metadata visibility; external-file candidates remain unknown until
    /// their source worker has parsed them.
    eligible: Vec<Option<bool>>,
    /// A failed source-label worker leaves unknown candidates withheld and
    /// gives the user a visible reason rather than treating them as absent.
    label_error: bool,
    /// How many candidates are listed before the query filters them.
    listed: usize,
    /// The text of the buffer on screen when it is no file on disk, such
    /// as `*log*`, for previews of its marks.
    own_text: Option<(BufferKey, Arc<crate::mode::GeneratedContent>)>,
}

/// One source group for the label worker.
#[derive(Default)]
struct PendingMarkFile {
    marks: Vec<(usize, FileMark)>,
    /// The source already retained by the active buffer. This keeps the worker
    /// on the displayed revision and mode instead of reopening the path.
    retained: Option<RetainedMarkSource>,
}

struct RetainedMarkSource {
    mode: &'static MajorMode,
    text: String,
    show_drawers: bool,
}

type PendingMarkFiles = HashMap<(PathBuf, Option<String>), PendingMarkFile>;

/// A marked file the label worker read, and the labels of its marks by
/// candidate index.
pub(super) struct LoadedMarkSource {
    key: (PathBuf, Option<String>),
    source: MarkSource,
    labels: Vec<(usize, MarkLabel)>,
    eligibility: Vec<(usize, bool)>,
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
    /// Metadata subtrees omitted by this source's drawer visibility policy.
    hidden_metadata: Vec<(usize, usize)>,
    /// Full-source Org keyword facts, shared by metadata and every fragment.
    todo: Option<Cow<'static, TodoKeywords>>,
    /// Parsed title and its physical source row, from this interpretation's
    /// document capability.
    title: Option<(usize, String)>,
}

impl MarkSource {
    #[cfg(test)]
    pub(super) fn new(
        mode: &'static MajorMode,
        text: String,
        colored_rows: Option<Vec<String>>,
    ) -> Self {
        Self::new_with_drawers(mode, text, colored_rows, false)
    }

    fn new_with_drawers(
        mode: &'static MajorMode,
        text: String,
        colored_rows: Option<Vec<String>>,
        show_drawers: bool,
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
        let todo = mode.org_source().then(|| TodoKeywords::scan(&text));
        let hidden_metadata = if let Some(todo) = &todo {
            crate::render::visible_source_with_rules(
                &text,
                &crate::folds::Folds::new(),
                show_drawers,
                crate::render::MarkupRules::Org,
                crate::document::LiteralView::NONE,
                Some(todo),
            )
            .hidden_metadata
        } else {
            Vec::new()
        };
        let title = mode
            .document()
            .and_then(|document| document.title_with_line(&text))
            .map(|(line, title)| (line, crate::render::plain_title_text(&title).into_owned()));
        Self {
            mode,
            text,
            line_offsets,
            colored_rows,
            colored_lines: HashMap::new(),
            blocks,
            hidden_metadata,
            todo,
            title,
        }
    }

    fn mark_is_visible(&self, line: usize) -> bool {
        let Some(offset) = line
            .checked_sub(1)
            .and_then(|line| self.line_offsets.get(line))
        else {
            return true;
        };
        !self
            .hidden_metadata
            .iter()
            .any(|(start, end)| *start <= *offset && *offset < *end)
    }
}

impl MarkLabel {
    /// The label shown until the mark's file has been read.
    fn loading(saved: &FileMark) -> Self {
        MarkLabel {
            location: mark_location(saved),
            line: "…".to_owned(),
            context: String::new(),
            colored: None,
        }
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
        column: None,
    };
    prepare_file_mark_envelope(load_resource_envelope(&link, None, 120)?)
}

fn prepare_file_mark_envelope(
    envelope: crate::loading::Envelope,
) -> io::Result<crate::document::Prepared> {
    OutlineDocument::prepare_resource(
        envelope.mode,
        envelope.resource,
        &envelope.path,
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
    let rendered = render_view_with_source_highlighting(
        &prepared,
        width.max(20),
        true,
        &crate::folds::Folds::new(),
        true,
        true,
        crate::render::ParagraphLayout::for_mode(source.mode),
        prepared.literal_view(),
        source.todo.as_deref(),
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
        .map(|(key, pending)| {
            let (path, revision) = &key;
            let (mode, text, colored_rows, show_drawers) = if let Some(retained) = pending.retained
            {
                (retained.mode, retained.text, None, retained.show_drawers)
            } else {
                let link = FileLink {
                    path: path.clone(),
                    revision: revision.clone(),
                    line: None,
                    search: None,
                    column: None,
                };
                let mode = mode_for(path);
                let (text, colored_rows) = load_buffer_text(&link, mode, width).ok().map_or(
                    (String::new(), None),
                    |loaded| {
                        (
                            String::from_utf8(loaded.plain).unwrap_or_default(),
                            loaded.styled,
                        )
                    },
                );
                (mode, text, colored_rows, false)
            };
            let mut source = MarkSource::new_with_drawers(mode, text, colored_rows, show_drawers);
            if source.mode.document().is_none() && source.colored_rows.is_none() {
                for (_, saved) in &pending.marks {
                    let line = saved.mark.source_line;
                    if let Some(colored) =
                        highlight_source_mark_line(permit, &source.text, path, line)
                    {
                        source.colored_lines.insert(line, colored);
                    }
                }
            }
            let mut eligibility = Vec::with_capacity(pending.marks.len());
            let labels = pending
                .marks
                .iter()
                .filter_map(|(index, saved)| {
                    let visible = source.mark_is_visible(saved.mark.source_line);
                    eligibility.push((*index, visible));
                    visible.then(|| {
                        (
                            *index,
                            mark_label_with_visibility(
                                saved,
                                &source.text,
                                &source.line_offsets,
                                &source.hidden_metadata,
                                source.title.as_ref(),
                            ),
                        )
                    })
                })
                .collect();
            LoadedMarkSource {
                key,
                source,
                labels,
                eligibility,
            }
        })
        .collect()
}

#[cfg(test)]
pub(super) fn mark_label(
    saved: &FileMark,
    source: &str,
    offsets: &[usize],
    mode: &'static MajorMode,
) -> MarkLabel {
    let title = mode
        .document()
        .and_then(|document| document.title_with_line(source))
        .map(|(line, title)| (line, crate::render::plain_title_text(&title).into_owned()));
    mark_label_with_visibility(saved, source, offsets, &[], title.as_ref())
}

fn mark_label_with_visibility(
    saved: &FileMark,
    source: &str,
    offsets: &[usize],
    hidden_metadata: &[(usize, usize)],
    title: Option<&(usize, String)>,
) -> MarkLabel {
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
    let line = title
        .filter(|(source_line, _)| *source_line == saved.mark.source_line)
        .map(|(_, title)| title.clone())
        .unwrap_or(line);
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
        .filter(|heading_line| {
            let Some(offset) = heading_line
                .checked_sub(1)
                .and_then(|line| offsets.get(line))
            else {
                return false;
            };
            !hidden_metadata
                .iter()
                .any(|(start, end)| *start <= *offset && *offset < *end)
        })
        .and_then(|heading_line| mark_source_line(source, offsets, heading_line))
        .map(|heading| heading.trim().trim_start_matches(['*', '#']).trim())
        .filter(|heading| !heading.is_empty() && *heading != line.trim())
        .map(|heading| crate::render::plain_title_text(heading).into_owned())
        .unwrap_or_default();
    MarkLabel {
        location: mark_location(saved),
        line,
        context,
        colored: None,
    }
}

fn mark_location(saved: &FileMark) -> String {
    let revision = saved
        .revision
        .as_deref()
        .map_or(String::new(), |revision| format!("@{revision}"));
    format!(
        "{}{}:{}",
        display_path(&saved.path),
        revision,
        saved.mark.source_line
    )
}

pub(super) fn mark_picker_row_label(
    saved: &FileMark,
    label: &MarkLabel,
    width: usize,
    single_file: bool,
    single_revision: bool,
    number_width: usize,
) -> (String, String, String) {
    if single_file {
        let location = match (single_revision, saved.revision.as_deref()) {
            (true, _) => format!("{:>width$}", saved.mark.source_line, width = number_width),
            (false, Some(revision)) => format!("@{revision}:{}", saved.mark.source_line),
            (false, None) => saved.mark.source_line.to_string(),
        };
        return (location, label.line.clone(), label.context.clone());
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

fn decimal_width(mut value: usize) -> usize {
    let mut width = 1;
    while value >= 10 {
        value /= 10;
        width += 1;
    }
    width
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
    let section_start = section.as_ptr() as usize - source.as_ptr() as usize;
    let facts = source.facts();
    // The canonical heading list of the prepared text, in the same byte
    // space as `section_start`.
    let headings = &source.structure().headings;
    let line_of = |offset: usize| facts.source_line_offsets.partition_point(|&o| o <= offset);
    let start = preview_start(
        headings,
        &line_of,
        section_start,
        saved.mark.source_line,
        height,
    );
    let line_base = line_of(start).saturating_sub(1);
    let end = preview_end(
        headings,
        source.len(),
        section_start + section.len(),
        facts
            .source_line_offsets
            .get((saved.mark.source_line + 2 * height).saturating_sub(1))
            .copied(),
    );
    let mut app = App::from_document_with_runtime(
        &source.section(start..end),
        &saved.path,
        width,
        height,
        runtime.clone(),
    );
    // The section's canonical base is `start`: its render is bound there.
    debug_assert_eq!(app.source_byte_base, start);
    app.source_line_base = line_base;
    app.total_source_lines = source.lines().count();
    app.buffer.set_title(document_title(source));
    app.picker_rows = Some(rows);
    app.buffer.marks().push(saved.mark.clone());
    if !app.pop_mark() {
        app = App::from_document_with_runtime(source, &saved.path, width, height, runtime.clone());
        app.picker_rows = Some(rows);
        app.buffer.marks().clear();
        app.buffer.marks().push(saved.mark.clone());
        app.pop_mark();
    }
    app.place_jump();
    app
}

/// How many lines a mark preview may reach back, in window heights, for text
/// above the marked line. A previous section further back than this is
/// not included: the crop then starts at the mark's own section.
const PREVIEW_BACK_HEIGHTS: usize = 4;

/// Where a mark preview's text starts. The window wants about half its
/// height above the marked line, and a section crop starting at the mark's
/// heading (`section_start`) cannot supply it when the mark is near that
/// heading. This walks back over whole sections, never to an arbitrary line,
/// to the nearest heading (or the file start) that leaves at least
/// `height / 2 + 1` lines before the mark. When that start is more than
/// `PREVIEW_BACK_HEIGHTS * height` lines before the mark, the section start
/// is kept. `line_of` gives the 1-based line of an offset.
fn preview_start(
    headings: &[crate::document::structure::Heading],
    line_of: &dyn Fn(usize) -> usize,
    section_start: usize,
    mark_line: usize,
    height: usize,
) -> usize {
    let need = height / 2 + 1;
    let cap = PREVIEW_BACK_HEIGHTS * height;
    let above = |offset: usize| mark_line.saturating_sub(line_of(offset));
    if above(section_start) >= need {
        return section_start;
    }
    let earlier = headings.partition_point(|heading| heading.offset < section_start);
    let candidates = headings[..earlier]
        .iter()
        .rev()
        .map(|heading| heading.offset)
        .chain(
            // The file start, when text precedes the first heading.
            (headings.first().map(|heading| heading.offset) != Some(0) && section_start > 0)
                .then_some(0),
        );
    for offset in candidates {
        if above(offset) > cap {
            break;
        }
        if above(offset) >= need || offset == 0 {
            return offset;
        }
    }
    section_start
}

/// Where a mark preview's text ends: the end of the mark's section, or, when
/// that is before the start of line `fill_line_offset`, the first heading at
/// or after that line, so a short section is followed by the text after it
/// rather than blank rows. `None` (a line past the end) fills to the end.
fn preview_end(
    headings: &[crate::document::structure::Heading],
    source_len: usize,
    section_end: usize,
    fill_line_offset: Option<usize>,
) -> usize {
    let Some(fill) = fill_line_offset else {
        return source_len;
    };
    // A section that already reaches the fill line ends where it does.
    if section_end >= fill {
        return section_end;
    }
    let next = headings.partition_point(|heading| heading.offset < fill);
    headings
        .get(next)
        .map_or(source_len, |heading| heading.offset)
}

#[cfg(test)]
pub(super) fn spawn_full_mark_view(
    source: OutlineDocument,
    path: PathBuf,
    width: usize,
    height: usize,
) -> super::preparation::StageSlot {
    let runtime = source.mode().create_runtime(&path);
    spawn_full_mark_view_with_runtime(source, path, width, height, runtime)
}
pub(super) fn spawn_full_mark_view_with_runtime(
    source: OutlineDocument,
    path: PathBuf,
    width: usize,
    height: usize,
    runtime: crate::mode::runtime::Runtime,
) -> super::preparation::StageSlot {
    let (tx, rx) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    spawn_named("ov-mark-view", move || {
        let prepared = App::from_document_with_runtime(&source, &path, width, height, runtime);
        let _ = tx.publish(prepared);
    });
    rx.into()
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

    #[cfg(test)]
    pub(super) fn handle_in(
        self: Box<Self>,
        input: Event,
        nav: &mut Navigation,
        screen: ScreenSize,
        presented_layout: FrameLayout,
        mouse_target: Option<MouseTarget>,
    ) -> Action {
        let command = search_ui::menu_test_command(super::keymap::Mode::MarkSearch, &input);
        self.handle_command_in(input, command, nav, screen, presented_layout, mouse_target)
    }

    pub(super) fn handle_command_in(
        mut self: Box<Self>,
        input: Event,
        command: Option<super::ViewCommand>,
        nav: &mut Navigation,
        screen: ScreenSize,
        presented_layout: FrameLayout,
        mouse_target: Option<MouseTarget>,
    ) -> Action {
        let mut refresh_preview = false;
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                use search_ui::SearchKeyAction as A;
                match search_ui::interpret_menu_command(command, self.rows(screen.height)) {
                    A::Cancel => {
                        self.preview.restore(nav);
                        return Action::Closed;
                    }
                    A::Accept => {
                        let Some(&index) = self.matches.get(self.selected) else {
                            search_ui::report_no_match(nav);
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
                    A::Endpoint(last) => refresh_preview = self.select_endpoint(last),
                    A::Step { amount, wrap } => {
                        self.step(amount, wrap);
                        refresh_preview = true;
                    }
                    A::Page(amount) => {
                        self.step(amount, false);
                        refresh_preview = true;
                    }
                    A::EditCommand(command)
                        if search_ui::edit_search_query(
                            &mut self.query,
                            &mut self.input_cursor,
                            Some(command),
                            Some(key),
                        ) == source_view::QueryEdit::Changed =>
                    {
                        self.refresh();
                        refresh_preview = true;
                    }
                    _ => {}
                }
            }
            Event::Resize(..) => {
                for label in &mut self.labels {
                    label.colored = None;
                }
                self.preview
                    .resize(nav, screen.width, screen.height, self.rows(screen.height));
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
            preparation: None,
            search: None,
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
        let current_document: &str = document;
        let current_source = if let Some(view) = &nav.source_view {
            view.resource.text().unwrap_or(current_document)
        } else if nav.major_mode().org_source() || nav.is_virtual() {
            current_document
        } else {
            nav.app.buffer.resource().text().unwrap_or(current_document)
        };
        let current = nav.key();
        let mut candidates = nav.global_marks.earlier_files.clone();
        let target = nav.location_target();
        candidates.extend(nav.window().own_marks().into_iter().map(|mark| FileMark {
            target,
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
        // A buffer on screen that is no file on disk, such as `*log*`, has
        // only the text in memory.
        let own_text = nav.is_virtual().then(|| {
            let text = Projection {
                appearance: Vec::new(),
                actions: Default::default(),
                origins: None,
                text: Cow::Owned(current_source.to_owned()),
                literals: document.literals().clone(),
            };
            (
                current.clone(),
                Arc::new(crate::mode::GeneratedContent {
                    projection: text,
                    navigation: document.resource().navigation.clone(),
                }),
            )
        });
        // Modes with no document parser can label current raw text directly.
        // Parsed current documents go through the label worker with their
        // retained text, mode and drawer policy, never a second file read.
        let mut sources: HashMap<(PathBuf, Option<String>), MarkSource> = HashMap::new();
        let has_current_marks = candidates
            .iter()
            .enumerate()
            .any(|(index, saved)| in_scope[index] && Self::in_ring(Some(&current), saved));
        let mut pending: PendingMarkFiles = HashMap::new();
        if has_current_marks {
            if nav.major_mode().document().is_none() {
                sources.insert(
                    current.clone(),
                    MarkSource::new_with_drawers(
                        nav.major_mode(),
                        current_source.to_owned(),
                        None,
                        nav.app.show_drawers,
                    ),
                );
            } else {
                pending.entry(current.clone()).or_default().retained = Some(RetainedMarkSource {
                    mode: nav.major_mode(),
                    text: current_source.to_owned(),
                    show_drawers: nav.app.show_drawers,
                });
            }
        }
        let labels = candidates
            .iter()
            .enumerate()
            .map(|(index, saved)| {
                let key = (saved.path.clone(), saved.revision.clone());
                if let Some(source) = sources.get(&key) {
                    if source.mark_is_visible(saved.mark.source_line) {
                        mark_label_with_visibility(
                            saved,
                            &source.text,
                            &source.line_offsets,
                            &source.hidden_metadata,
                            source.title.as_ref(),
                        )
                    } else {
                        MarkLabel::loading(saved)
                    }
                } else {
                    // Marks this picker does not list are never read.
                    if in_scope[index] {
                        pending
                            .entry(key)
                            .or_default()
                            .marks
                            .push((index, saved.clone()));
                    }
                    MarkLabel::loading(saved)
                }
            })
            .collect();
        let eligible: Vec<Option<bool>> = candidates
            .iter()
            .enumerate()
            .map(|(index, saved)| {
                if !in_scope[index] {
                    Some(false)
                } else {
                    sources
                        .get(&(saved.path.clone(), saved.revision.clone()))
                        .map(|source| source.mark_is_visible(saved.mark.source_line))
                }
            })
            .collect();
        let listed = eligible
            .iter()
            .filter(|visible| **visible == Some(true))
            .count();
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
            eligible,
            label_error: false,
            listed,
            own_text,
            single_file: false,
            single_revision: false,
            number_width: 0,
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
        let Ok(loaded_sources) = result else {
            self.label_error = true;
            return true;
        };
        for loaded in loaded_sources {
            for (index, eligible) in loaded.eligibility {
                self.eligible[index] = Some(eligible);
            }
            for (index, label) in loaded.labels {
                self.labels[index] = label;
            }
            self.sources.insert(loaded.key, loaded.source);
        }
        self.label_error |= self
            .eligible
            .iter()
            .zip(&self.in_scope)
            .any(|(eligible, in_scope)| *in_scope && eligible.is_none());
        self.listed = self
            .eligible
            .iter()
            .filter(|eligible| **eligible == Some(true))
            .count();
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

    pub(super) fn refresh(&mut self) {
        let matcher = Orderless::new(&self.query);
        self.matches = (0..self.candidates.len())
            .rev()
            .filter(|index| {
                self.in_scope[*index] && self.eligible[*index] == Some(true) && {
                    let label = &self.labels[*index];
                    matcher.matches(Candidate {
                        text: &label.line,
                        annotation: Some(&label.annotation()),
                    })
                }
            })
            .collect();
        let first = self.matches.first().copied();
        self.single_file = first.is_some_and(|first| {
            self.matches
                .iter()
                .all(|index| self.candidates[*index].path == self.candidates[first].path)
        });
        self.single_revision = first.is_some_and(|first| {
            self.matches
                .iter()
                .all(|index| self.candidates[*index].revision == self.candidates[first].revision)
        });
        self.number_width = if self.single_file && self.single_revision {
            self.matches
                .iter()
                .map(|index| decimal_width(self.candidates[*index].mark.source_line))
                .max()
                .unwrap_or(0)
        } else {
            0
        };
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
        let label_status = if self.label_error {
            " (labels unavailable; reopen to retry)"
        } else if self.label_job.is_some() {
            " (loading labels)"
        } else {
            ""
        };
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  Marks:{label_status}\x1b[0m ",
            selection_counter(self.selected, self.matches.len(), self.listed),
        );
        draw_query_prompt(
            &mut canvas.region(panel.prompt),
            0,
            &prompt,
            &self.query,
            self.input_cursor,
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
        for (screen_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            if self.labels[index].colored.is_none() {
                let saved = &self.candidates[index];
                let key = (saved.path.clone(), saved.revision.clone());
                let title_line = self
                    .sources
                    .get(&key)
                    .and_then(|source| source.title.as_ref())
                    .is_some_and(|(line, _)| *line == saved.mark.source_line);
                self.labels[index].colored = if title_line {
                    Some(self.labels[index].line.clone())
                } else {
                    self.sources
                        .get(&key)
                        .and_then(|source| colored_mark_line(source, saved.mark.source_line, width))
                };
            }
            let label = &self.labels[index];
            let (location, line, context) = mark_picker_row_label(
                &self.candidates[index],
                label,
                width.saturating_sub(1),
                self.single_file,
                self.single_revision,
                self.number_width,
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
            let ranges = matcher.ranges_from(
                &ov_text::strip_ansi(colored_line),
                location.chars().count() + 2,
            );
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

/// Keep only the most recent of marks at one saved location of the same
/// file. Distinct positions on one displayed row stay separate entries. A
/// location is recorded again whenever a route leaves it, and the ring only
/// skips a repeat of its latest entry.
fn drop_repeated_marks(candidates: &mut Vec<FileMark>) {
    let mut index = candidates.len();
    while index > 0 {
        index -= 1;
        let saved = &candidates[index];
        let repeated = candidates[index + 1..].iter().any(|later| {
            later.mark.same_location(&saved.mark)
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
    if picker.listed == 0 && picker.label_job.is_none() {
        return Err(ring.empty_message().to_owned());
    }
    picker.show_selection(nav, height);
    Ok(picker)
}

#[cfg(test)]
mod tests {
    use super::{file_mark_source, FileMark, MarkPicker, MarkSource};
    use crate::tui::{navigation::Navigation, App, Mark};
    use std::path::PathBuf;

    fn mark_in(path: &str) -> FileMark {
        FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: PathBuf::from(path),
            revision: None,
            mark: Mark {
                exact: None,
                heading_offset: None,
                line_in_heading: 0,
                source_line: 3,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            },
        }
    }

    use super::preview_mark;
    use crate::tui::motion::PointMotion;
    use crate::tui::OutlineDocument;

    #[test]
    fn accepting_an_empty_mark_picker_publishes_the_shared_notice() {
        use crate::tui::window::{FrameLayout, PanelRequest};
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let path = PathBuf::from("/nonexistent/ov-empty-mark-picker.org");
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, "* Origin\n", &path);
        let app = App::from_document(&document, &path, 80, 24);
        let mut nav = Navigation::new(app, None, false, path);
        let picker = Box::new(MarkPicker::new(&nav, &document, super::Ring::Global));
        let size = crate::tui::ScreenSize {
            width: 80,
            height: 24,
        };
        let layout = FrameLayout::single(
            size,
            PanelRequest {
                active: true,
                rows: 10,
            },
            1,
        );
        let action = picker.handle(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &mut nav,
            size,
            layout,
        );
        assert!(matches!(action, super::Action::Keep(_)));
        assert_eq!(nav.app.echo_message.as_deref(), Some("No match"));
    }

    fn mark_at_line(line: usize) -> FileMark {
        let mut saved = mark_in("/tmp/preview.org");
        saved.mark.source_line = line;
        saved
    }

    fn preview_rows(text: &str, line: usize, height: usize) -> (App, Vec<String>) {
        let source = OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            text,
            std::path::Path::new("/tmp/preview.org"),
        );
        let app = preview_mark(&mark_at_line(line), &source, 60, height, 6);
        let top = usize::try_from(app.window_rows().top.max(0)).unwrap();
        let rows = app
            .rows()
            .iter()
            .skip(top)
            .take(height)
            .map(|row| ov_text::strip_ansi(row))
            .collect();
        (app, rows)
    }

    #[test]
    fn mark_preview_includes_the_text_above_a_mark_near_its_heading() {
        let text = "Preamble one\nPreamble two\n\n* First\nfirst body\nMARK here\nmore\n\n\
                    * Second\nsecond body\n\n* Last\ntail\nMARKEOF\n";
        let line = |needle: &str| text.lines().position(|l| l.contains(needle)).unwrap() + 1;
        let source = OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            text,
            std::path::Path::new("/tmp/preview.org"),
        );
        // Heading offsets share the byte space of the zoomed section.
        let section = crate::tui::zoom_source_section(
            &source,
            &crate::navigation_target::InitialTarget::Jump(
                crate::navigation_target::JumpTarget::Line(line("MARK here")),
            ),
        )
        .unwrap();
        let section_start = section.as_ptr() as usize - source.as_ptr() as usize;
        assert!(source
            .structure()
            .headings
            .iter()
            .any(|heading| heading.offset == section_start));
        let (app, rows) = preview_rows(text, line("MARK here"), 24);
        assert!(rows.iter().any(|r| r.contains("MARK here")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("Preamble")), "{rows:?}");
        // The crop starts at the file start; both bases follow its final start.
        assert_eq!(app.source_byte_base, 0);
        assert_eq!(app.source_line_base, 0);
        // At the end of the file the previous section fills the rows above.
        let (app, rows) = preview_rows(text, line("MARKEOF"), 12);
        assert!(rows.iter().any(|r| r.contains("MARKEOF")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("MARKEOF")), "{rows:?}");
        let prepared: Vec<String> = app
            .rows()
            .iter()
            .map(|row| ov_text::strip_ansi(row))
            .collect();
        assert!(
            prepared.iter().any(|r| r.contains("first body")),
            "{prepared:?}"
        );
        assert!(
            !prepared.iter().any(|r| r.contains("Preamble")),
            "{prepared:?}"
        );
        // Only "* First" leaves the half window of lines before the mark.
        assert_eq!(app.source_line_base, line("* First") - 1);
        assert_eq!(app.source_byte_base, text.find("* First").unwrap());
    }

    #[test]
    fn mark_preview_does_not_reach_back_past_the_bound() {
        let mut text = String::from("* Huge\n");
        for index in 0..200 {
            text.push_str(&format!("huge line {index}\n\n"));
        }
        text.push_str("* Near\nNEARMARK\n");
        let line = text.lines().position(|l| l.contains("NEARMARK")).unwrap() + 1;
        let (app, rows) = preview_rows(&text, line, 12);
        assert!(rows.iter().any(|r| r.contains("NEARMARK")), "{rows:?}");
        // The nearest previous heading is further back than the bound allows.
        assert_eq!(app.source_byte_base, text.find("* Near").unwrap());
        assert!(!rows.iter().any(|r| r.contains("huge line")), "{rows:?}");
    }

    #[test]
    fn mark_preview_in_the_preamble_keeps_the_whole_document() {
        let text = "Pre one\nPRE two\n\n* First\nbody\n";
        let (app, rows) = preview_rows(text, 2, 12);
        assert!(rows.iter().any(|r| r.contains("Pre one")), "{rows:?}");
        assert_eq!(app.source_byte_base, 0);
    }

    #[test]
    fn repeated_marks_collapse_only_at_one_saved_location() {
        let (_, first, second) = crate::tui::mark_ring::test_support::same_row_marks("rep.org");
        let saved = |mark: &Mark| FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: PathBuf::from("rep.org"),
            revision: None,
            mark: mark.clone(),
        };
        let mut candidates = vec![saved(&first), saved(&second)];
        super::drop_repeated_marks(&mut candidates);
        assert_eq!(candidates.len(), 2, "two bytes of one row stay separate");
        candidates.push(saved(&first));
        super::drop_repeated_marks(&mut candidates);
        assert_eq!(candidates, vec![saved(&second), saved(&first)]);
    }

    #[test]
    fn file_mark_preview_retains_the_loaded_resource_snapshot() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("notes.org", b"* Preview\n")]);
        let path = fixture.path().join("notes.org");
        let mark = mark_in(path.to_str().unwrap());
        let actual_mark = mark.clone();
        let actual = crate::worker::WorkerJob::spawn("Mark preview call site", move |_| {
            file_mark_source(&actual_mark).map_err(|error| error.to_string())
        })
        .wait_result()
        .unwrap();
        assert_eq!(actual.resource().text().unwrap(), "* Preview\n");
        let prepared = crate::worker::WorkerJob::spawn("Mark preview load", move |_| {
            let link = super::super::FileLink {
                path: mark.path.clone(),
                revision: mark.revision.clone(),
                line: None,
                search: None,
                column: None,
            };
            let envelope = super::super::load_resource_envelope(&link, None, 120)
                .map_err(|error| error.to_string())?;
            let captured = std::sync::Arc::clone(&envelope.resource);
            let prepared =
                super::prepare_file_mark_envelope(envelope).map_err(|error| error.to_string())?;
            Ok((prepared, captured))
        })
        .wait_result()
        .unwrap();
        let (prepared, captured) = prepared;
        let resource = prepared.resource();
        assert!(std::sync::Arc::ptr_eq(resource, &captured));
        assert_eq!(resource.text().unwrap(), "* Preview\n");
        let stamp = crate::resource::FileStamp::from_metadata(&std::fs::metadata(&path).unwrap());
        assert_eq!(resource.file_stamp.as_ref(), Some(&stamp));
        assert!(!resource.observe_disk(&crate::resource::DiskState::Present(stamp)));
    }

    #[test]
    fn mark_preview_rejects_a_file_changed_after_read() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("notes.org", b"* Before\n")]);
        let path = fixture.path().join("notes.org");
        let mark = mark_in(path.to_str().unwrap());
        let result = crate::worker::WorkerJob::spawn("Mark preview race", move |_| {
            let link = super::super::FileLink {
                path: mark.path.clone(),
                revision: mark.revision.clone(),
                line: None,
                search: None,
                column: None,
            };
            super::super::load_resource_envelope_after(&link, None, 120, || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                std::fs::write(&link.path, b"* After!\n").unwrap();
            })
            .map(|envelope| envelope.resource.text().unwrap().to_owned())
            .map_err(|error| error.to_string())
        })
        .wait_result();
        assert!(
            result.is_err(),
            "mark preview admitted bytes from a stale generation"
        );
        assert_eq!(std::fs::read(path).unwrap(), b"* After!\n");
    }

    #[test]
    fn hidden_metadata_subtrees_are_separate_from_folds_and_revealed_drawers() {
        let mode = crate::mode::mode_for(std::path::Path::new("test.org"));
        let text = "* Parent\n** COMMENT private\nsecret\n*** Child\nsecret too\n** meta\nnested metadata remains visible\n* meta\ntop-level metadata hidden\n* Folded\nbody\n* Visible\nbody\n";
        let hidden = MarkSource::new_with_drawers(mode, text.to_owned(), None, false);
        assert!(!hidden.mark_is_visible(2));
        assert!(!hidden.mark_is_visible(4));
        assert!(hidden.mark_is_visible(6));
        assert!(!hidden.mark_is_visible(8));
        assert!(hidden.mark_is_visible(10));
        assert!(hidden.mark_is_visible(12));

        let revealed = MarkSource::new_with_drawers(mode, text.to_owned(), None, true);
        assert!(revealed.hidden_metadata.is_empty());
        assert!(revealed.mark_is_visible(2));
        assert!(revealed.mark_is_visible(4));
        assert!(revealed.mark_is_visible(8));
    }

    #[test]
    fn visible_mark_does_not_label_its_hidden_metadata_context() {
        let saved = mark_in("test.org");
        let mut saved = saved;
        saved.mark.source_line = 5;
        saved.mark.heading_offset = Some(0);
        saved.mark.line_in_heading = 4;
        let source = "* COMMENT private\nsecret\n* Visible\nbody\nvisible text\n";
        let offsets = crate::document::source_line_offsets(source);
        let hidden = MarkSource::new_with_drawers(
            crate::mode::mode_for(std::path::Path::new("test.org")),
            source.to_owned(),
            None,
            false,
        );
        let label = super::mark_label_with_visibility(
            &saved,
            source,
            &offsets,
            &hidden.hidden_metadata,
            hidden.title.as_ref(),
        );
        assert_eq!(label.line, "visible text");
        assert!(label.context.is_empty());
    }

    #[test]
    fn title_labels_follow_the_retained_mode_not_the_path_suffix() {
        let source = "#+title: Project *overview*\n\nBody\n";
        let offsets = crate::document::source_line_offsets(source);
        let mut saved = mark_in("extensionless");
        saved.mark.source_line = 1;
        let org = MarkSource::new(&crate::mode::ORG_MODE, source.to_owned(), None);
        let org_label = super::mark_label_with_visibility(
            &saved,
            source,
            &offsets,
            &org.hidden_metadata,
            org.title.as_ref(),
        );
        assert_eq!(org_label.line, "Project overview");

        saved.path = PathBuf::from("fundamental.org");
        let fundamental = MarkSource::new(&crate::mode::FUNDAMENTAL_MODE, source.to_owned(), None);
        let fundamental_label = super::mark_label_with_visibility(
            &saved,
            source,
            &offsets,
            &fundamental.hidden_metadata,
            fundamental.title.as_ref(),
        );
        assert_eq!(fundamental_label.line, "#+title: Project *overview*");
    }

    #[test]
    fn drawn_org_title_mark_uses_cached_display_title() {
        use crate::tui::{
            window::{FrameLayout, PanelRequest},
            Canvas, ScreenSize,
        };

        let source = "#+title: Project *overview*\n\nBody\n";
        let path = PathBuf::from("extensionless");
        let document = crate::document::OutlineDocument::org(source);
        let app = App::from_document(&document, &path, 80, 24);
        app.buffer.marks().push(app.mark_for_line(1, 0, 0).unwrap());
        let nav = Navigation::new(app, None, false, path);
        let mut picker = MarkPicker::new(&nav, &document, super::Ring::Buffer);
        picker.wait_for_labels();

        let size = ScreenSize {
            width: 80,
            height: 24,
        };
        let layout = FrameLayout::single(
            size,
            PanelRequest {
                active: true,
                rows: 3,
            },
            1,
        );
        let mut canvas = Canvas::new(size.width, size.height);
        picker.draw(&mut canvas, size, layout).unwrap();
        let row = ov_text::strip_ansi(&canvas.row_text(layout.panel.candidates.y));
        assert!(row.contains("Project overview"), "{row:?}");
        assert!(!row.contains("#+title:"), "{row:?}");
        assert_eq!(
            picker.labels[0].colored.as_deref(),
            Some("Project overview")
        );

        let cached_title = picker.labels[0].colored.as_ref().unwrap();
        let cached_title_ptr = cached_title.as_ptr();
        picker.sources.clear();
        const WARM_DRAWS: usize = 32;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..WARM_DRAWS {
                picker.draw(&mut canvas, size, layout).unwrap();
            }
        });
        let warm_row = ov_text::strip_ansi(&canvas.row_text(layout.panel.candidates.y));
        assert_eq!(warm_row, row);
        assert_eq!(
            picker.labels[0].colored.as_ref().unwrap().as_ptr(),
            cached_title_ptr
        );
        // Shared prompt and row painting currently make nine allocations
        // per draw in this fixture; the title cache adds no lookup/key cost.
        const WARM_DRAW_ALLOCATIONS: u64 = 9;
        assert_eq!(
            allocations,
            WARM_DRAWS as u64 * WARM_DRAW_ALLOCATIONS,
            "warm title-row draw allocations across {WARM_DRAWS} frames"
        );

        picker.labels[0].colored = None;
        let (_, uncached_allocations) = crate::alloc_count::count_allocations(|| {
            picker.draw(&mut canvas, size, layout).unwrap();
        });
        assert!(
            uncached_allocations > WARM_DRAW_ALLOCATIONS,
            "uncached title-row draw should include its source-key allocation"
        );
    }

    #[test]
    fn async_file_labels_filter_hidden_marks_and_keep_the_selected_identity() {
        use crate::tui::{mark_picker::Ring, navigation::Navigation, App};
        use std::fs;

        let root = std::env::temp_dir().join(format!("ov-c253-picker-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let current_path = root.join("current.org");
        let external_path = root.join("external.org");
        let current_text = "* COMMENT private\nsecret\n** Child\nsecret too\n* Current\ncurrent body\n* Folded\nordinary fold body\n";
        let external_text = "* COMMENT private\nsecret\n** Child\nsecret too\n* Parent\n** meta\nnested meta\n* meta\ntop-level meta\n* Visible\nbody\nvisible line\n";
        fs::write(&current_path, current_text).unwrap();
        fs::write(&external_path, external_text).unwrap();

        let current_doc = crate::document::OutlineDocument::from_source(
            &crate::mode::FUNDAMENTAL_MODE,
            current_text,
            &current_path,
        );
        let mut app = App::from_document(&current_doc, &current_path, 100, 30);
        let folded_heading = current_text.find("* Folded").unwrap();
        app.folded
            .set(folded_heading, Some(crate::folds::Fold::Subtree));
        app.buffer.marks().push(Mark {
            exact: None,
            heading_offset: Some(0),
            line_in_heading: 0,
            source_line: 1,
            source_column: 1,
            visual_row: 0,
            screen_offset: 0,
        });
        app.buffer.marks().push(Mark {
            exact: None,
            heading_offset: Some(folded_heading),
            line_in_heading: 1,
            source_line: 8,
            source_column: 1,
            visual_row: 0,
            screen_offset: 0,
        });
        let mut nav = Navigation::new(app, None, false, current_path.clone());

        let mark = |source_line, line_in_heading| FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: external_path.clone(),
            revision: None,
            mark: Mark {
                exact: None,
                heading_offset: Some(0),
                line_in_heading,
                source_line,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            },
        };
        for saved in [mark(1, 0), mark(3, 1), mark(7, 1), mark(9, 0), mark(12, 11)] {
            nav.global_marks.push(saved);
        }
        nav.global_marks.push(FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: current_path.clone(),
            revision: None,
            mark: Mark {
                exact: None,
                heading_offset: Some(0),
                line_in_heading: 2,
                source_line: 3,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            },
        });
        let ring_before = nav.global_marks.earlier_files.clone();
        let own_mark_count = nav.window().own_marks().len();

        let mut picker = MarkPicker::new(&nav, &current_doc, Ring::Global);
        assert!(picker.label_job.is_some());
        assert_eq!(picker.listed, picker.matches.len());
        let selected_identity = picker.candidates[picker.matches[picker.selected]].clone();
        assert_eq!(selected_identity.path, current_path);

        picker.wait_for_labels();
        let matched_lines: Vec<usize> = picker
            .matches
            .iter()
            .map(|index| picker.candidates[*index].mark.source_line)
            .collect();
        assert_eq!(matched_lines, [8, 1, 3, 12, 7]);
        assert_eq!(picker.listed, 5);
        assert_eq!(
            picker.candidates[picker.matches[picker.selected]],
            selected_identity
        );
        for hidden_line in [1, 3, 9] {
            let index = picker
                .candidates
                .iter()
                .position(|saved| {
                    saved.path == external_path && saved.mark.source_line == hidden_line
                })
                .unwrap();
            assert!(!picker.matches.contains(&index));
            assert_eq!(picker.labels[index].line, "…");
            assert!(picker.labels[index].context.is_empty());
        }
        let visible_with_hidden_context = picker
            .candidates
            .iter()
            .position(|saved| saved.path == external_path && saved.mark.source_line == 12)
            .unwrap();
        assert!(picker.labels[visible_with_hidden_context]
            .context
            .is_empty());
        assert_eq!(nav.global_marks.earlier_files, ring_before);
        assert_eq!(nav.window().own_marks().len(), own_mark_count);

        let buffer_picker = MarkPicker::new(&nav, &current_doc, Ring::Buffer);
        assert_eq!(buffer_picker.matches.len(), 3);
        assert_eq!(buffer_picker.listed, 3);
        assert_eq!(
            buffer_picker.candidates[buffer_picker.matches[0]]
                .mark
                .source_line,
            8
        );
        assert_eq!(
            buffer_picker.candidates[buffer_picker.matches[0]].path,
            current_path
        );
        assert!(buffer_picker.label_job.is_none());
        assert_eq!(nav.global_marks.earlier_files, ring_before);
        assert_eq!(nav.window().own_marks().len(), own_mark_count);

        picker.label_job.take();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn active_org_marks_use_retained_bytes_and_the_active_drawer_setting() {
        use crate::tui::{mark_picker::Ring, navigation::Navigation, App};
        use std::fs;

        let root = std::env::temp_dir().join(format!("ov-c253-current-org-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("current.org");
        let raw = "* COMMENT private\nsecret\n** Child\nchild secret\n* Parent\n** meta\nnested metadata visible\n* meta\ntop-level metadata\n* Folded\nordinary fold body\n";
        fs::write(&path, raw).unwrap();
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, &path);
        let mut app = App::from_document(&document, &path, 100, 30);
        let folded_heading = raw.find("* Folded").unwrap();
        app.folded
            .set(folded_heading, Some(crate::folds::Fold::Subtree));
        for (source_line, heading_offset, line_in_heading) in [
            (1, 0, 0),
            (4, 0, 3),
            (7, 0, 1),
            (9, 0, 0),
            (11, folded_heading, 1),
        ] {
            app.buffer.marks().push(Mark {
                exact: None,
                heading_offset: Some(heading_offset),
                line_in_heading,
                source_line,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            });
        }
        let mut nav = Navigation::new(app, None, false, path.clone());
        let ring_before = nav.window().own_marks();
        fs::write(&path, "* Disk has changed\ndisk text\n").unwrap();

        let mut hidden = MarkPicker::new(&nav, &document, Ring::Buffer);
        assert!(hidden.label_job.is_some());
        assert!(hidden.matches.is_empty());
        assert_eq!(hidden.listed, 0);
        assert!(hidden.labels.iter().all(|label| label.line == "…"));
        hidden.wait_for_labels();
        let visible_lines: Vec<usize> = hidden
            .matches
            .iter()
            .map(|index| hidden.candidates[*index].mark.source_line)
            .collect();
        assert_eq!(visible_lines, [11, 7]);
        assert!(hidden
            .labels
            .iter()
            .any(|label| label.line == "nested metadata visible"));
        assert!(hidden
            .labels
            .iter()
            .all(|label| !label.line.contains("Disk has changed")));
        assert_eq!(nav.window().own_marks(), ring_before);

        nav.app.show_drawers = true;
        let mut shown = MarkPicker::new(&nav, &document, Ring::Buffer);
        shown.wait_for_labels();
        assert_eq!(shown.matches.len(), 5);
        assert!(shown
            .labels
            .iter()
            .any(|label| label.line == "* COMMENT private"));
        assert!(shown
            .labels
            .iter()
            .any(|label| label.line == "top-level metadata"));
        assert_eq!(nav.window().own_marks(), ring_before);
        shown.label_job.take();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_async_labels_stay_withheld_and_report_the_failure() {
        use crate::tui::{mark_picker::Ring, navigation::Navigation, App};
        use std::fs;

        let root =
            std::env::temp_dir().join(format!("ov-c253-worker-error-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let current_path = root.join("current.org");
        let external_path = root.join("external.org");
        let current_text = "* Current\nbody\n";
        fs::write(&current_path, current_text).unwrap();
        fs::write(
            &external_path,
            "* COMMENT private\nsecret\n* Visible\nbody\n",
        )
        .unwrap();
        let current_doc = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            current_text,
            &current_path,
        );
        let app = App::from_document(&current_doc, &current_path, 80, 24);
        let mut nav = Navigation::new(app, None, false, current_path.clone());
        nav.global_marks.push(FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: external_path.clone(),
            revision: None,
            mark: Mark {
                exact: None,
                heading_offset: Some(0),
                line_in_heading: 0,
                source_line: 4,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            },
        });
        let mut picker = MarkPicker::new(&nav, &current_doc, Ring::Global);
        let external_index = picker
            .candidates
            .iter()
            .position(|saved| saved.path == external_path)
            .unwrap();
        picker.label_job = Some(super::super::async_open::WorkerJob::spawn(
            "mark label error fixture",
            |_permit| Err("fixture failure".to_owned()),
        ));
        picker.wait_for_labels();
        assert!(picker.label_error);
        assert_eq!(picker.eligible[external_index], None);
        assert!(!picker.matches.contains(&external_index));
        assert_eq!(picker.labels[external_index].line, "…");

        let size = crate::tui::ScreenSize {
            width: 80,
            height: 24,
        };
        let layout = crate::tui::window::FrameLayout::single(
            size,
            crate::tui::window::PanelRequest {
                active: true,
                rows: 2,
            },
            2,
        );
        let mut canvas = crate::tui::canvas::Canvas::new(size.width, size.height);
        picker.draw(&mut canvas, size, layout).unwrap();
        assert!(canvas
            .row_text(layout.panel.prompt.y)
            .contains("labels unavailable"));
        picker.label_job.take();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fundamental_mode_keeps_org_looking_mark_lines_literal() {
        use crate::tui::{mark_picker::Ring, navigation::Navigation, App};
        use std::fs;

        let root = std::env::temp_dir().join(format!("ov-c253-fundamental-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("literal.org");
        let raw = "* COMMENT literal source\nsecret text\n";
        fs::write(&path, raw).unwrap();
        let doc = crate::document::OutlineDocument::from_source(
            &crate::mode::FUNDAMENTAL_MODE,
            raw,
            &path,
        );
        let app = App::from_document(&doc, &path, 80, 24);
        app.buffer.marks().push(app.mark_for_line(1, 0, 0).unwrap());
        let nav = Navigation::new(app, None, false, path.clone());

        let picker = MarkPicker::new(&nav, &doc, Ring::Buffer);
        assert_eq!(picker.matches.len(), 1);
        assert!(picker.label_job.is_none());
        assert!(picker.labels[picker.matches[0]]
            .line
            .contains("COMMENT literal source"));
        assert_eq!(picker.labels[picker.matches[0]].context, "");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_view_mark_picker_uses_the_retained_raw_resource() {
        use crate::tui::{
            mark_picker::Ring, navigation::Navigation, App, Event, FileLink, SourceView,
        };
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::fs;

        let root = std::env::temp_dir().join(format!("ov-c253-source-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("literal.org");
        let raw = "* COMMENT literal source\nsecret text\n";
        fs::write(&path, raw).unwrap();
        let startup =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, raw, &path);
        let app = App::from_document(&startup, &path, 80, 24);
        let mut nav = Navigation::new(app, None, false, path.clone());
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view =
            SourceView::open_in_mode(&link, &crate::mode::FUNDAMENTAL_MODE, 80, 24).unwrap();
        view.handle(Event::Key(KeyEvent::new(
            KeyCode::Char('G'),
            KeyModifiers::NONE,
        )));
        nav.install_initial_source(view);

        let picker = MarkPicker::new(&nav, &startup, Ring::Buffer);
        assert_eq!(picker.matches.len(), 1);
        assert!(picker.label_job.is_none());
        assert!(picker.labels[picker.matches[0]]
            .line
            .contains("COMMENT literal source"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn drawn_mark_context_uses_measured_line_and_inclusive_budget() {
        use crate::tui::window::{FrameLayout, PanelRequest};
        use crate::tui::{navigation::Navigation, App, Canvas, ScreenSize};
        let source = "* Heading\nbody\n";
        let path = PathBuf::from("context.org");
        let app = App::new(source, &path, 54, 30);
        app.buffer.marks().push(app.mark_for_line(2, 0, 0).unwrap());
        let nav = Navigation::new(app, None, false, path);
        let document = crate::document::OutlineDocument::org(source);
        let mut picker = MarkPicker::new(&nav, &document, super::Ring::Buffer);
        picker.wait_for_labels();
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
        let full = super::mark_picker_row_label(&saved, &label, boundary, false, false, 0);
        assert_eq!(full.0, label.location);
        let compact = super::mark_picker_row_label(&saved, &label, boundary - 1, false, false, 0);
        assert_ne!(compact.0, label.location);
        assert_eq!(
            (compact.1, compact.2),
            (label.line.clone(), label.context.clone())
        );
        let single = super::mark_picker_row_label(&saved, &label, 0, true, true, 3);
        assert_eq!(single.0, format!("{:>3}", saved.mark.source_line));
    }

    #[test]
    fn single_file_mark_lines_align_to_the_cached_number_width() {
        let label = super::MarkLabel {
            location: String::new(),
            line: "line".into(),
            context: String::new(),
            colored: None,
        };
        let mut saved = FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: PathBuf::from("marks.org").to_owned(),
            revision: None,
            mark: Mark {
                exact: None,
                heading_offset: None,
                line_in_heading: 0,
                source_line: 1,
                source_column: 0,
                visual_row: 0,
                screen_offset: 0,
            },
        };
        let labels: Vec<String> = [1, 39, 940]
            .into_iter()
            .map(|number| {
                saved.mark.source_line = number;
                super::mark_picker_row_label(&saved, &label, 0, true, true, 3).0
            })
            .collect();
        assert_eq!(labels, ["  1", " 39", "940"]);
        saved.revision = Some("old".into());
        let revision = super::mark_picker_row_label(&saved, &label, 0, true, false, 3).0;
        assert_eq!(revision, "@old:940");
    }

    #[test]
    fn single_file_row_label_has_a_three_allocation_ceiling() {
        const ROWS: usize = 32;
        let saved = mark_in("marks.org");
        let label = super::MarkLabel {
            location: String::new(),
            line: "A marked line".into(),
            context: "A parent heading".into(),
            colored: None,
        };
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..ROWS {
                std::hint::black_box(super::mark_picker_row_label(
                    &saved, &label, 80, true, true, 3,
                ));
            }
        });
        assert_eq!(allocations, (ROWS * 3) as u64);
    }

    #[test]
    fn filtering_recomputes_the_cached_single_file_number_width() {
        let source: String = (1..=940)
            .map(|line| {
                let marker = if line == 39 { " ONLY" } else { "" };
                format!("Line {line}{marker}\n")
            })
            .collect();
        let path = PathBuf::from("marks.org");
        let mut app = App::new(&source, &path, 80, 24);
        let marks: Vec<Mark> = [1, 39, 940]
            .into_iter()
            .map(|line| app.mark_for_line(line, 0, 0).unwrap())
            .collect();
        app.buffer.install_fresh_marks(marks);
        let nav = Navigation::new(app, None, false, PathBuf::from("marks.org"));
        let document = crate::document::OutlineDocument::org(&source);
        let mut picker = MarkPicker::new(&nav, &document, super::Ring::Buffer);
        picker.wait_for_labels();
        assert_eq!(picker.number_width, 3);
        picker.query = "ONLY".into();
        picker.refresh();
        assert_eq!(picker.matches.len(), 1);
        assert_eq!(picker.number_width, 2);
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
                .marks()
                .push(app.mark_for_line(line, 0, 0).unwrap());
        }
        let mut nav = Navigation::new(app, None, false, path);
        let document = OutlineDocument::org(&source);
        let mut picker = Some(Box::new(MarkPicker::new(&nav, &document, Ring::Buffer)));
        picker.as_mut().unwrap().wait_for_labels();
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
    fn named_endpoints_select_mark_results_and_noop_keeps_pending_accept() {
        use super::{Action, Ring};
        use crate::document::OutlineDocument;
        use crate::tui::search_ui::SearchSelection;
        use crate::tui::{
            keymap::{Command, Keymap, Mode, Resolution},
            navigation::Navigation,
            window::{FrameLayout, PanelRequest},
            App, ScreenSize,
        };
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let source: String = (0..8)
            .map(|index| format!("* Heading {index}\nBody {index}\n"))
            .collect();
        let path = PathBuf::from("mark-endpoints.org");
        let app = App::new(&source, &path, 80, 24);
        for line in (2..=16).step_by(2) {
            app.buffer
                .marks()
                .push(app.mark_for_line(line, 0, 0).unwrap());
        }
        let mut nav = Navigation::new(app, None, false, path);
        let document = OutlineDocument::org(&source);
        let screen = ScreenSize {
            width: 80,
            height: 24,
        };
        let layout = FrameLayout::single(
            screen,
            PanelRequest {
                active: true,
                rows: 6,
            },
            6,
        );
        let mut picker = Box::new(MarkPicker::new(&nav, &document, Ring::Buffer));
        picker.wait_for_labels();
        assert!(picker.match_count() > 2);
        picker = match picker.handle_command_in(
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Some(Command::MenuNext),
            &mut nav,
            screen,
            layout,
            None,
        ) {
            Action::Keep(picker) => picker,
            _ => panic!("resolved selection cancelled the picker"),
        };
        assert_eq!(picker.selected, 1);
        picker = match picker.handle_command_in(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None,
            &mut nav,
            screen,
            layout,
            None,
        ) {
            Action::Keep(picker) => picker,
            _ => panic!("unbound enter accepted a mark"),
        };

        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::MarkSearch],
            &[],
        );
        let mut press = |picker: Box<MarkPicker>, code| {
            assert_eq!(
                keymap.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                Resolution::Command(if code == KeyCode::Home {
                    Command::SelectionStart
                } else {
                    Command::SelectionEnd
                })
            );
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            match picker.handle(Event::Key(key), &mut nav, screen, layout) {
                Action::Keep(picker) => picker,
                _ => panic!("mark endpoint closed the picker"),
            }
        };
        picker.selected = picker.match_count() - 1;
        picker = press(picker, KeyCode::Home);
        assert_eq!(picker.selected, 0);
        let last = picker.match_count() - 1;
        picker = press(picker, KeyCode::End);
        assert_eq!(picker.selected, last);
        picker.preview.pending_accept = true;
        picker = press(picker, KeyCode::End);
        assert!(picker.preview.pending_accept);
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
