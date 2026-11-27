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

use super::buffer::MarkLanding;
use super::mark_ring::ReturnTarget;
use super::orderless::Candidate;
use super::window::{
    FrameLayout, MarkContextRequest, MarkLocationBudgetRequest, MarkLocationFitRequest,
    MouseTarget, ResponsivePolicy,
};
use super::{
    App, FileLink, FileMark, Orderless, ScreenSize,
    async_open::{WorkerJob, WorkerPermit, spawn_named},
    canvas::Canvas,
    modeline_file_label,
    motion::OutlineMotion,
    navigation::{BufferKey, Navigation, Visit},
    preview::{Landing, Preview, PreviewOptions, Target},
    search_ui::{
        self, PROMPT_STYLE as SEARCH_PROMPT_STYLE, SearchSelection, draw_result,
        first_visible_match, selection_counter,
    },
    source_line_offsets, wheel_direction, zoom_source_section,
};
use crate::document::OrgCapabilities as _;
use crate::document::OutlineView;
use crate::document::generated::GeneratedContent;
use crate::document::literals::LiteralView;
use crate::document::mode::runtime;
use crate::glyph_width::visible_width;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::{
    document::{OutlineDocument, prepared_text::Projection},
    paths::display_path,
    render::{TodoKeywords, document_title, render_view_with_source_highlighting},
};
use crossterm::event::{Event, KeyEventKind};
use pere_core::mode::MajorMode;
use std::{borrow::Cow, collections::HashMap, io, path::PathBuf, sync::Arc};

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
    registry: Arc<super::keymap::registry::Registry>,
    pub(super) candidates: Vec<FileMark>,
    pub(super) labels: Vec<MarkLabel>,
    /// The theme generation of the labels' `colored` rows.
    labels_theme: u64,
    pub(super) sources: HashMap<(PathBuf, Option<String>), MarkSource>,
    pub(super) matches: Vec<usize>,
    filter_history: super::entry_view::FilterHistory,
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
    own_text: Option<(BufferKey, Arc<GeneratedContent>)>,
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
                LiteralView::NONE,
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

impl super::keymap::registry::Registry {
    pub(super) fn file_mark_source(
        self: &Arc<Self>,
        mark: &FileMark,
    ) -> io::Result<crate::document::Prepared> {
        let link = FileLink {
            path: mark.path.clone(),
            revision: mark.revision.clone(),
            line: None,
            search: None,
            column: None,
        };
        prepare_file_mark_envelope(self.load_resource_envelope(&link, None, 120)?, &self.modes)
    }
}
#[cfg(test)]
pub(super) fn file_mark_source(mark: &FileMark) -> io::Result<crate::document::Prepared> {
    Arc::new(super::keymap::registry::Registry::default()).file_mark_source(mark)
}

fn prepare_file_mark_envelope(
    envelope: crate::loading::Envelope,
    catalog: &Arc<pere_core::mode::Catalog>,
) -> io::Result<crate::document::Prepared> {
    OutlineDocument::prepare_resource(
        envelope.mode,
        envelope.resource,
        &envelope.path,
        crate::document::Escapes::Dropped,
        catalog,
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
    context: &Arc<super::keymap::registry::Registry>,
    permit: &WorkerPermit,
    pending: PendingMarkFiles,
    width: usize,
    mut check: impl FnMut() -> Result<(), String>,
) -> Result<Vec<LoadedMarkSource>, String> {
    let mut loaded = Vec::new();
    for (key, pending) in pending {
        check()?;
        let (path, revision) = &key;
        let (mode, text, colored_rows, show_drawers) = if let Some(retained) = pending.retained {
            (retained.mode, retained.text, None, retained.show_drawers)
        } else {
            let link = FileLink {
                path: path.clone(),
                revision: revision.clone(),
                line: None,
                search: None,
                column: None,
            };
            let envelope = match context.load_resource_envelope(&link, None, width) {
                Ok(envelope) => envelope,
                Err(_) => {
                    check()?;
                    continue;
                }
            };
            let text = match envelope.resource.text() {
                Ok(text) => text.to_owned(),
                Err(_) => {
                    check()?;
                    continue;
                }
            };
            (envelope.mode, text, envelope.styled, false)
        };
        check()?;
        let mut source = MarkSource::new_with_drawers(mode, text, colored_rows, show_drawers);
        if source.mode.document().is_none() && source.colored_rows.is_none() {
            let mut lines: Vec<_> = pending
                .marks
                .iter()
                .map(|(_, saved)| saved.mark.source_line)
                .collect();
            lines.sort_unstable();
            lines.dedup();
            match super::source_view::highlight_ordered_rows(
                &source.text,
                path,
                mode,
                &lines,
                &mut check,
            ) {
                Ok(rows) => source.colored_lines.extend(rows),
                Err(_) => {
                    permit.check()?;
                }
            }
        }
        let mut eligibility = Vec::with_capacity(pending.marks.len());
        let mut labels = Vec::new();
        for (index, saved) in &pending.marks {
            check()?;
            let visible = source.mark_is_visible(saved.mark.source_line);
            eligibility.push((*index, visible));
            if visible {
                labels.push((
                    *index,
                    mark_label_with_visibility(
                        saved,
                        &source.text,
                        &source.line_offsets,
                        &source.hidden_metadata,
                        source.title.as_ref(),
                    ),
                ));
            }
        }
        loaded.push(LoadedMarkSource {
            key,
            source,
            labels,
            eligibility,
        });
    }
    check()?;
    Ok(loaded)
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
        .map_or_default(|heading| crate::render::plain_title_text(heading).into_owned());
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
        .map_or_default(|revision| format!("@{revision}"));
    format!(
        "{}{}:{}",
        display_path(&saved.path),
        revision,
        saved.mark.source_line
    )
}

pub(super) fn mark_picker_row_label(
    catalog: &pere_core::mode::Catalog,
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
        .map_or_default(|revision| format!("@{revision}"));
    let suffix = format!("{revision}:{}", saved.mark.source_line);
    let path_budget = ResponsivePolicy::mark_path_cells(MarkLocationBudgetRequest {
        available_cells: width,
        line_cells: visible_width(&label.line),
        suffix_cells: visible_width(&suffix),
    });
    let path = modeline_file_label(
        &display_path(&saved.path),
        path_budget,
        catalog.mode_for(&saved.path).document().is_some(),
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
        source
            .mode()
            .create_runtime(&saved.path, &crate::test_fixtures::catalog()),
    )
}
pub(super) fn preview_mark_with_runtime(
    saved: &FileMark,
    source: &OutlineDocument,
    width: usize,
    height: usize,
    rows: usize,
    runtime: runtime::Runtime,
) -> App {
    let section = zoom_source_section(
        source,
        &InitialTarget::Jump(JumpTarget::Line(saved.mark.source_line)),
    )
    .unwrap_or(source);
    let local = pere_text::checked_substr_range(source, section, "section borrows from source");
    let section_range = source.prepared_range(local);
    let section_start = section_range.start;
    let body = source.body_range();
    let facts = source.facts();
    // The canonical heading list of the prepared text, in the same byte
    // space as `section_start`.
    let headings = source.outline();
    let line_of = |offset: usize| {
        let offset = source.body_offset(offset).expect("preview byte in body");
        facts.source_line_offsets.partition_point(|&o| o <= offset)
    };
    let start = preview_start(
        headings,
        &line_of,
        section_start,
        body.start,
        saved.mark.source_line,
        height,
    );
    let line_base = line_of(start).saturating_sub(1);
    let end = preview_end(
        headings,
        body.end,
        section_range.end,
        facts
            .source_line_offsets
            .get((saved.mark.source_line + 2 * height).saturating_sub(1))
            .map(|offset| source.prepared_range(*offset..*offset).start),
    );
    let mut app = App::from_document_with_runtime(
        &source.section_prepared(start..end),
        &saved.path,
        width,
        height,
        runtime.clone(),
    );
    // The section's canonical base is `start`: its render is bound there.
    debug_assert_eq!(app.source_byte_base(), start);
    app.source_line_base = line_base;
    app.total_source_lines = source.lines().count();
    app.buffer.set_title(document_title(source));
    app.picker_rows = Some(rows);
    if !app.land_at_mark(&saved.mark, MarkLanding::Jump) {
        app = App::from_document_with_runtime(source, &saved.path, width, height, runtime.clone());
        app.picker_rows = Some(rows);
        app.land_at_mark(&saved.mark, MarkLanding::Jump);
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
    headings: Option<OutlineView<'_>>,
    line_of: &dyn Fn(usize) -> usize,
    section_start: usize,
    body_start: usize,
    mark_line: usize,
    height: usize,
) -> usize {
    let need = height / 2 + 1;
    let cap = PREVIEW_BACK_HEIGHTS * height;
    let above = |offset: usize| mark_line.saturating_sub(line_of(offset));
    if above(section_start) >= need {
        return section_start;
    }
    let earlier = headings.map_or(0, |headings| headings.lower_bound(section_start, false));
    let candidates = (0..earlier)
        .rev()
        .filter_map(|index| {
            headings
                .and_then(|headings| headings.get(index))
                .map(|heading| heading.offset)
        })
        .chain(
            // The file start, when text precedes the first heading.
            (headings
                .and_then(|headings| headings.get(0))
                .map(|heading| heading.offset)
                != Some(body_start)
                && section_start > body_start)
                .then_some(body_start),
        );
    for offset in candidates {
        if above(offset) > cap {
            break;
        }
        if above(offset) >= need || offset == body_start {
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
    headings: Option<OutlineView<'_>>,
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
    let next = headings.map_or(0, |headings| headings.lower_bound(fill, false));
    headings
        .and_then(|headings| headings.get(next))
        .map_or(source_len, |heading| heading.offset)
}

#[cfg(test)]
pub(super) fn spawn_full_mark_view(
    source: OutlineDocument,
    path: PathBuf,
    width: usize,
    height: usize,
) -> super::preparation::StageSlot {
    let runtime = source
        .mode()
        .create_runtime(&path, &crate::test_fixtures::catalog());
    spawn_full_mark_view_with_runtime(source, path, width, height, runtime)
}
pub(super) fn spawn_full_mark_view_with_runtime(
    source: OutlineDocument,
    path: PathBuf,
    width: usize,
    height: usize,
    runtime: runtime::Runtime,
) -> super::preparation::StageSlot {
    let (tx, rx) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    spawn_named("pere-mark-view", move || {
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
                        let selected = ordered.remove(index);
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
                    action => refresh_preview = search_ui::menu_action!(self, action, key),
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
                if !refresh_preview
                    && wheel_direction(mouse.kind).is_some()
                    && let Some(target) = mouse_target
                {
                    nav.selected_view_mut()
                        .picker_wheel(mouse, presented_layout, target);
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
        scope.is_none_or(|key| saved.path == key.0 && saved.revision == key.1)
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
            view.resource().text().unwrap_or(current_document)
        } else if nav.major_mode().org_source() || nav.is_virtual() {
            current_document
        } else {
            nav.app.buffer.resource().text().unwrap_or(current_document)
        };
        let current = nav.key();
        let target = nav.location_target();
        let mut candidates = if ring == Ring::Global {
            nav.global_marks.snapshot()
        } else {
            nav.window()
                .own_marks()
                .into_iter()
                .map(|mark| FileMark {
                    target,
                    path: current.0.clone(),
                    revision: current.1.clone(),
                    mark,
                })
                .collect()
        };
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
                anchors: Default::default(),
                appearance: Vec::new(),
                actions: Default::default(),
                source_spans: Vec::new(),
                origins: None,
                text: Cow::Owned(current_source.to_owned()),
                literals: document.literals().clone(),
            };
            (
                current.clone(),
                Arc::new(GeneratedContent {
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
        // Retained non-file buffers use the same label worker as retained
        // current text; a generated path must never be reopened as a file.
        for saved in candidates
            .iter()
            .filter(|saved| saved.path != current.0 || saved.revision != current.1)
        {
            if let ReturnTarget::Retained(id) = saved.target
                && let Some(resource) = nav.store.resource_data(id)
                && let Ok(text) = resource.text()
                && let Some(mode) = nav
                    .store
                    .live_buffers()
                    .find(|buffer| buffer.id == id)
                    .map(|buffer| buffer.interpretation)
            {
                pending
                    .entry((saved.path.clone(), saved.revision.clone()))
                    .or_default()
                    .retained
                    .get_or_insert_with(|| RetainedMarkSource {
                        mode,
                        text: text.to_owned(),
                        show_drawers: false,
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
        let context = nav.registry.clone();
        let label_job = (!pending.is_empty()).then(|| {
            WorkerJob::spawn_waking("Mark labels", move |permit| {
                load_mark_sources(&context, permit, pending, width, || permit.check())
            })
        });
        let mut picker = Self {
            registry: nav.registry.clone(),
            candidates,
            labels,
            labels_theme: crate::faces::generation(),
            sources,
            matches: Vec::new(),
            filter_history: Default::default(),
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
        self.filter_history.clear();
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
        self.filter_history.filter(
            &self.query,
            crate::search_pattern::QueryOptions::default(),
            false,
            &mut self.matches,
            (0..self.candidates.len()).rev(),
            |index, matcher| {
                self.in_scope[index] && self.eligible[index] == Some(true) && {
                    let label = &self.labels[index];
                    matcher.matches(Candidate {
                        text: &label.line,
                        annotation: Some(&label.annotation()),
                    })
                }
            },
        );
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
        crate::tui::search_ui::draw_minibuffer_query(
            canvas,
            panel.prompt,
            &prompt,
            &self.query,
            self.input_cursor,
        );
        let mut candidates = canvas.region(panel.candidates);
        let canvas = &mut candidates;
        let first = first_visible_match(self.matches.len(), self.selected, rows);
        if self.labels_theme != crate::faces::generation() {
            self.labels_theme = crate::faces::generation();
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
                &self.registry.modes,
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
            let note = crate::faces::COMPLETIONS_ANNOTATIONS;
            let colored = if show_context {
                format!("{note}{location}\x1b[0m  {colored_line}{note}  · {context}\x1b[0m")
            } else {
                format!("{note}{location}\x1b[0m  {colored_line}")
            };
            let ranges = matcher.ranges_from(
                &pere_text::strip_ansi(colored_line),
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
mod tests;
