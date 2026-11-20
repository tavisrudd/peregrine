//! The session's `*log*`: typed entries in a bounded ring buffer. Nothing
//! is stored as text for display: each entry converts to an [`OrgNode`]
//! (`From<&LogEntry>`). A retained ring snapshot serializes them on the
//! existing preparation worker, one heading per entry with its details as
//! the body, when `*log*` is opened or its input generation changes.

use super::disk_log::{DiskLog, ShutdownReport};
use crate::org_scan::DuplicateId;
use crate::retirement::Retired;

use super::frame_timing::FrameReport;
use super::source_view::SourceView;
use crate::document::Projection;
use crate::mode::ModeCapabilities as _;
use crate::mode::{Generator, SessionData, Special};
use crate::org_node::{FileSpot, OrgBlock, OrgNode, OrgText, Spacing, file_link, write_document};
use crate::paths::display_home_path;
use jiff::Timestamp;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The path the `*log*` buffer is shown under. The `.org` extension gives
/// it the Org view; the modeline and pickers call it `*log*`.
pub(super) const LOG_PATH: &str = crate::mode::LOG_PATH;

/// The log keeps this many of the most recent entries.
pub(super) const LOG_LIMIT: usize = 1000;

/// Render fallbacks remembered, so each is reported once while recent; the
/// oldest is forgotten first, and a forgotten one is reported again if it recurs.
const FALLBACK_LIMIT: usize = 64;

/// The `#+TODO:` line that makes each level a heading keyword, so the
/// renderer gives it the level's face and the outline lists it.
const LEVEL_KEYWORDS: &str = "#+TODO: INFO WARN PERF ERROR | DONE\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Level {
    Info,
    Warn,
    /// A frame or the startup over its performance budget.
    Perf,
    Error,
}

impl Level {
    pub(super) fn keyword(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Perf => "PERF",
            Self::Error => "ERROR",
        }
    }
}

/// What an entry records. Data stays typed (paths as paths) so filters and
/// grouping can use it; only the conversion to [`OrgNode`] makes text.
#[derive(Debug, PartialEq)]
pub(super) enum EntryKind {
    /// A file shown for the first time in this session.
    FileOpened {
        path: PathBuf,
    },
    /// A file being opened at a resolved place, at `line` when the open
    /// names one. A link's own text stays in its [`EntryKind::Link`] entry,
    /// since it is relative to the document it came from.
    FileOpening {
        path: PathBuf,
        line: Option<usize>,
    },
    /// An echo-area message or a notice with no richer shape. A multi-line
    /// text (a panic report) shows its first line as the heading and the
    /// rest as a literal block.
    Notice {
        text: String,
    },
    InteractionRejected(Box<super::interaction_diagnostics::Report>),
    /// An Org ID found in more than one file below `root`.
    DuplicateId {
        id: String,
        root: PathBuf,
        chosen: PathBuf,
        others: Vec<PathBuf>,
    },
    /// A frame or the startup over its budget, with its phases and context.
    FrameOutlier(Box<FrameReport>),
    /// A link being followed or opened, and how that went. The target is
    /// kept as the link names it, sanitized for display.
    Link {
        target: String,
        event: LinkEvent,
    },
    /// A file the fused render refused, drawn by the reference renderer:
    /// the construct it refused at and that line.
    RenderFallback {
        path: PathBuf,
        /// The buffer's name, for a generated buffer such as `*log*`.
        name: Option<String>,
        line: Option<usize>,
        what: &'static str,
    },
}

/// What happened to a link, for its `*log*` entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum LinkEvent {
    /// Followed in this window: a heading, an Org ID, a file or a spot.
    Follow,
    /// Handed to the editor or the external opener (Alt-click).
    Editor,
    /// The confirmation window asks whether to open it in the browser.
    AskBrowser,
    /// Handed to the browser opener after a yes.
    Opened,
    /// The confirmation was answered no.
    Declined,
    /// The confirmation had no answer in time.
    TimedOut,
    /// The browser opener could not start.
    Failed(String),
}

impl LinkEvent {
    fn level(&self) -> Level {
        match self {
            Self::Failed(_) => Level::Error,
            _ => Level::Info,
        }
    }

    pub(super) fn summary(&self, target: &str) -> String {
        match self {
            Self::Follow => format!("Following {target}"),
            Self::Editor => format!("Opening {target} externally"),
            Self::AskBrowser => format!("Opening {target} in browser: asking"),
            Self::Opened => format!("Opened {target} in browser"),
            Self::Declined => format!("Did not open {target}: declined"),
            Self::TimedOut => format!("Did not open {target}: no answer in time"),
            Self::Failed(error) => format!("Browser open failed for {target}: {error}"),
        }
    }
}

#[derive(Debug)]
pub(super) struct LogEntry {
    /// The instant, converted to local time only where it is shown, so
    /// pushing an entry never waits for the system zone.
    pub(super) at: Timestamp,
    pub(super) level: Level,
    pub(super) kind: EntryKind,
}

/// How the echo logger treats an echo-area message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EchoKind {
    /// Recorded in `*log*` once while it stays on screen.
    Logged,
    /// Shown but never recorded, such as the target a hovered link echoes.
    Transient,
}

/// A message in the echo area: its text and whether the logger records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Echo {
    text: String,
    kind: EchoKind,
}

impl Echo {
    /// A message shown but not logged, as a hover echo is.
    pub(super) fn transient(text: String) -> Self {
        Self {
            text,
            kind: EchoKind::Transient,
        }
    }

    pub(super) fn kind(&self) -> EchoKind {
        self.kind
    }
}

impl From<String> for Echo {
    /// An ordinary message: logged.
    fn from(text: String) -> Self {
        Self {
            text,
            kind: EchoKind::Logged,
        }
    }
}

impl std::fmt::Display for Echo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::ops::Deref for Echo {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

/// The session's `*log*`, bounded to the most recent [`LOG_LIMIT`] entries.
#[derive(Default)]
pub(crate) struct MessageLog {
    #[cfg(test)]
    pub(super) disk_context_updates: usize,
    #[cfg(test)]
    pub(super) background_notice_collections: usize,
    #[cfg(test)]
    pub(super) disk_failure_collections: usize,
    entries: LogSnapshot,
    /// Counts every change, so a shown `*log*` knows when to refresh.
    generation: crate::mode::Generation,
    /// The last notice text, so an echo message that stays on screen for
    /// several passes of the event loop is recorded once.
    last_notice: String,
    /// The most recent [`FALLBACK_LIMIT`] files and constructs a render
    /// fallback was recorded for, oldest first.
    fallbacks: VecDeque<(PathBuf, &'static str)>,
    /// The structured log on disk, when the user turned it on.
    pub(super) disk: Option<DiskLog>,
}

// Two bounded levels retain typed entries without copying their payloads.
const LOG_CHUNK: usize = 32;
type EntryHandle = Arc<Retired<LogEntry>>;
#[derive(Clone)]
struct LogChunk {
    slots: [Option<EntryHandle>; LOG_CHUNK],
}
#[derive(Clone)]
struct LogRing {
    chunks: [Option<Arc<Retired<LogChunk>>>; LOG_LIMIT.div_ceil(LOG_CHUNK)],
    start: usize,
    len: usize,
}
#[derive(Clone)]
struct LogSnapshot(Arc<Retired<LogRing>>);
impl Default for LogSnapshot {
    fn default() -> Self {
        Self(Arc::new(Retired::new(LogRing {
            chunks: std::array::from_fn(|_| None),
            start: 0,
            len: 0,
        })))
    }
}
impl LogSnapshot {
    fn len(&self) -> usize {
        self.0.len
    }
    fn iter(&self) -> impl Iterator<Item = &LogEntry> {
        (0..self.0.len).map(|offset| {
            let index = (self.0.start + offset) % LOG_LIMIT;
            &***self.0.chunks[index / LOG_CHUNK].as_ref().unwrap().slots[index % LOG_CHUNK]
                .as_ref()
                .unwrap()
        })
    }
    fn push(&mut self, entry: LogEntry) {
        if Arc::get_mut(&mut self.0).is_none() {
            self.0 = Arc::new(Retired::new((**self.0).clone()));
        }
        let ring = &mut **Arc::get_mut(&mut self.0).unwrap();
        let index = (ring.start + ring.len) % LOG_LIMIT;
        let chunk = ring.chunks[index / LOG_CHUNK].get_or_insert_with(|| {
            Arc::new(Retired::new(LogChunk {
                slots: std::array::from_fn(|_| None),
            }))
        });
        if Arc::get_mut(chunk).is_none() {
            *chunk = Arc::new(Retired::new((***chunk).clone()));
        }
        Arc::get_mut(chunk).unwrap().slots[index % LOG_CHUNK] = Some(Arc::new(Retired::new(entry)));
        if ring.len == LOG_LIMIT {
            ring.start = (ring.start + 1) % LOG_LIMIT;
        } else {
            ring.len += 1;
        }
    }
    fn format(&self, permit: &crate::worker::WorkerPermit) -> Result<Projection<'static>, String> {
        permit.check()?;
        #[cfg(test)]
        assert!(crate::worker::WorkerPermit::current().is_some());
        Ok(write_document(
            LEVEL_KEYWORDS,
            self.iter().map(OrgNode::from),
            self.len() * 80,
            Spacing::Compact,
        ))
    }
}

impl MessageLog {
    #[cfg(feature = "ext")]
    pub(super) fn push_extension_report(&mut self, report: crate::ext::host::Report) {
        match report {
            crate::ext::host::Report::Fault(ref error) => {
                let mut text = format!("{}/{}: {report}", error.namespace, error.call);
                if let Some(timing) = error.timing
                    && let Some(stopped) = timing.stopped
                {
                    use std::fmt::Write;
                    let _ = write!(
                        text,
                        "; guest stopped after {} us",
                        stopped
                            .saturating_duration_since(timing.started)
                            .as_micros()
                    );
                    if let Some(deadline) = timing.deadline {
                        let _ = write!(
                            text,
                            " ({} us past deadline)",
                            stopped.saturating_duration_since(deadline).as_micros()
                        );
                    }
                }
                self.push_error(text);
            }
            _ => self.push_warning(report.to_string()),
        }
    }
    /// Records an echo-area message, classed by its wording. A message
    /// equal to the last one recorded is not repeated.
    pub(super) fn push(&mut self, text: String) {
        let level = guessed_level(&text);
        self.push_notice(level, text);
    }

    /// Records a message known to report a failure, such as a panic notice.
    pub(super) fn push_error(&mut self, text: String) {
        self.push_notice(Level::Error, text);
    }

    /// Records a message about a partial result, such as a project scan cut
    /// short or an include scan that failed.
    pub(super) fn push_warning(&mut self, text: String) {
        self.push_notice(Level::Warn, text);
    }

    /// Records the message on screen in the echo area, once while it stays.
    /// A [`EchoKind::Transient`] message is left out.
    pub(super) fn note_echo(&mut self, text: &str, kind: EchoKind) {
        if kind == EchoKind::Logged && text != self.last_notice {
            self.push(text.to_owned());
        }
    }

    /// Records the echo the loop shows this turn. The echo area shows the
    /// first of: the frame notice, the file picker's echo, the source view's
    /// echo, then the navigation's echo message.
    pub(super) fn note_current_echo(
        &mut self,
        notice: Option<&str>,
        picker_echo: Option<&str>,
        navigation: &super::navigation::Navigation,
    ) {
        let current = notice
            .or(picker_echo)
            .map(|text| (text, EchoKind::Logged))
            .or_else(|| navigation.source_view.as_ref().and_then(SourceView::echo))
            .or(navigation
                .app
                .echo_message
                .as_ref()
                .map(|echo| (&**echo, echo.kind())));
        if let Some((text, kind)) = current {
            self.note_echo(text, kind);
        }
    }

    /// Marks an echo-area text as covered by an entry the event already
    /// logged, so [`MessageLog::note_echo`] does not add an INFO copy of it.
    pub(super) fn mark_echo_logged(&mut self, text: &str) {
        self.last_notice.clear();
        self.last_notice.push_str(text);
    }

    /// Rejections carry evidence and do not use echo wording or notice deduplication.
    pub(super) fn push_rejection(&mut self, report: super::interaction_diagnostics::Report) {
        self.push_entry(
            Level::Error,
            EntryKind::InteractionRejected(Box::new(report)),
        );
    }

    /// Records a file shown for the first time in this session.
    pub(super) fn push_opened(&mut self, path: &Path) {
        self.push_entry(
            Level::Info,
            EntryKind::FileOpened {
                path: path.to_owned(),
            },
        );
    }

    /// Records a file being opened at a resolved place.
    pub(super) fn push_opening(&mut self, path: &Path, line: Option<usize>) {
        self.push_entry(
            Level::Info,
            EntryKind::FileOpening {
                path: path.to_owned(),
                line,
            },
        );
    }

    /// Records an Org ID found in several files.
    pub(super) fn push_duplicate_id(&mut self, duplicate: &DuplicateId) {
        self.push_entry(
            Level::Warn,
            EntryKind::DuplicateId {
                id: duplicate.id.clone(),
                root: duplicate.root.clone(),
                chosen: duplicate.chosen.clone(),
                others: duplicate.others.clone(),
            },
        );
    }

    /// Records a link being followed or opened, or the answer to opening it.
    pub(super) fn push_link(&mut self, target: &str, event: LinkEvent) {
        let target = pere_text::sanitize_label(target).into_owned();
        self.push_entry(event.level(), EntryKind::Link { target, event });
    }

    /// Records that the reference renderer drew `path`, shown in `mode`,
    /// because the fused render refused `what` (at `line`), once per file
    /// and construct.
    pub(super) fn push_render_fallback(
        &mut self,
        path: &Path,
        mode: &'static pere_core::mode::MajorMode,
        line: Option<usize>,
        what: &'static str,
    ) {
        if self
            .fallbacks
            .iter()
            .any(|(seen, seen_what)| *seen_what == what && seen == path)
        {
            return;
        }
        if self.fallbacks.len() == FALLBACK_LIMIT {
            self.fallbacks.pop_front();
        }
        self.fallbacks.push_back((path.to_owned(), what));
        self.push_entry(
            Level::Perf,
            EntryKind::RenderFallback {
                path: path.to_owned(),
                name: mode.buffer_name(path),
                line,
                what,
            },
        );
    }

    /// Records a frame over budget. It goes to the log only, never to the
    /// echo area.
    pub(super) fn push_frame(&mut self, report: FrameReport) {
        self.push_entry(Level::Perf, EntryKind::FrameOutlier(Box::new(report)));
    }

    fn push_notice(&mut self, level: Level, text: String) {
        if text == self.last_notice {
            return;
        }
        self.last_notice.clone_from(&text);
        self.push_entry(level, EntryKind::Notice { text });
    }

    fn push_entry(&mut self, level: Level, kind: EntryKind) {
        let entry = LogEntry {
            at: Timestamp::now(),
            level,
            kind,
        };
        self.forward_to_disk(&entry);
        self.entries.push(entry);
        self.generation.advance();
    }

    /// Turns the structured log on disk on: from now on every error and
    /// performance entry is also a record there.
    pub(super) fn enable_disk_log(&mut self, disk: DiskLog) {
        self.disk = Some(disk);
    }

    pub(super) fn shutdown_disk_log(&mut self, deadline: std::time::Duration) -> ShutdownReport {
        self.disk
            .take()
            .map_or_else(ShutdownReport::default, |disk| disk.shutdown(deadline))
    }

    /// Hands an entry to the disk log, which keeps errors and `PERF`
    /// entries. Costs one `None` test with the log off.
    pub(super) fn forward_to_disk(&self, entry: &LogEntry) {
        if let Some(disk) = &self.disk {
            disk.log(entry);
        }
    }

    /// Tells the disk log where the viewer is, for the records it writes.
    pub(super) fn set_disk_context(
        &mut self,
        file: &Path,
        mode: &'static pere_core::mode::MajorMode,
        size: (usize, usize),
    ) {
        #[cfg(test)]
        {
            self.disk_context_updates += 1;
        }
        if let Some(disk) = &mut self.disk {
            disk.set_context(file, mode, size);
        }
    }

    /// Reports a failed disk log once, as a warning (which the disk log
    /// does not record). True when it did.
    pub(super) fn poll_disk_log(&mut self) -> bool {
        #[cfg(test)]
        {
            self.disk_failure_collections += 1;
        }
        let Some(error) = self.disk.as_ref().and_then(DiskLog::take_failure) else {
            return false;
        };
        self.push_warning(format!("Disk log stopped: {error}"));
        true
    }

    /// Changes whenever an entry is added or evicted.
    pub(crate) fn generation(&self) -> u64 {
        self.generation.get()
    }

    pub(crate) fn input_version(&self) -> crate::mode::InputVersion {
        self.generation.capture()
    }

    #[cfg(test)]
    pub(super) fn entries(&self) -> impl Iterator<Item = &LogEntry> {
        self.entries.iter()
    }

    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// The Org text of the `*log*` buffer: the level keywords, then one
    /// heading per entry, `* LEVEL HH:MM:SS.mmm summary`, with any details
    /// as its body.
    #[cfg(test)]
    pub(super) fn org_source(&self) -> Projection<'static> {
        let entries = self.entries.clone();
        crate::worker::WorkerJob::spawn("log fixture", move |permit| entries.format(permit))
            .wait_result()
            .unwrap()
    }
}

impl From<&LogEntry> for OrgNode {
    fn from(entry: &LogEntry) -> Self {
        let stamp = super::local_time::clock_millis(&super::local_time::of(entry.at));
        let mut node = OrgNode::new(Some(entry.level.keyword()), "");
        match &entry.kind {
            EntryKind::FileOpened { path } => {
                node.title =
                    OrgText::from(format!("{stamp} Opened ")).with(file_link(path, None, None));
            }
            EntryKind::FileOpening { path, line } => {
                node.title = OrgText::from(format!("{stamp} Opening "))
                    .with(file_link(path, line.map(FileSpot::Line), None))
                    .with("…");
            }
            EntryKind::Notice { text } => {
                let mut lines = text.lines();
                node.title = format!("{stamp} {}", lines.next().unwrap_or("")).into();
                let rest: Vec<String> = lines.map(str::to_owned).collect();
                if !rest.is_empty() {
                    node.body.push(OrgBlock::Example(rest));
                }
            }
            EntryKind::InteractionRejected(report) => {
                node.title = format!("{stamp} {}", report.message).into();
                let detail =
                    serde_json::to_string_pretty(report).expect("diagnostic report serializes");
                node.body.push(OrgBlock::Example(
                    detail.lines().map(str::to_owned).collect(),
                ));
            }
            EntryKind::DuplicateId {
                id,
                root,
                chosen,
                others,
            } => {
                let link = |file: &Path| {
                    let label = display_home_path(file.trim_prefix(root));
                    file_link(file, Some(FileSpot::Id(id)), Some(&label))
                };
                node.title = format!(
                    "{stamp} Duplicate Org ID {id:?} in {} files",
                    others.len() + 1
                )
                .into();
                node.body.push(OrgBlock::Paragraph(vec![
                    format!("Below {}:", display_home_path(root)).into(),
                ]));
                node.body.push(OrgBlock::List(
                    std::iter::once(OrgText::from(link(chosen)).with(" (opened)"))
                        .chain(others.iter().map(|file| link(file).into()))
                        .collect(),
                ));
            }
            EntryKind::FrameOutlier(report) => {
                node.title = format!("{stamp} {}", report.summary()).into();
                report.fill(&mut node);
            }
            EntryKind::Link { target, event } => {
                node.title = format!("{stamp} {}", event.summary(target)).into();
            }
            EntryKind::RenderFallback {
                path,
                name,
                line,
                what,
            } => {
                node.title = OrgText::from(format!("{stamp} Reference render of "))
                    .with(file_link(path, line.map(FileSpot::Line), name.as_deref()))
                    .with(format!(": {what}"));
                node.body.push(OrgBlock::Paragraph(vec![
                    format!(
                        "The fused render does not cover {what}{}, so the reference \
                     renderer drew the file.",
                        line.map_or_else(String::new, |line| format!(" (line {line})"))
                    )
                    .into(),
                ]));
            }
        }
        node
    }
}

/// The `*log*` buffer's special capability: its text is generated from the
/// session's messages.
pub(crate) struct LogBuffer;

impl Special for LogBuffer {
    fn buffer_name(&self, _path: &Path) -> Option<String> {
        Some("*log*".to_owned())
    }

    fn generator(&self) -> Option<&dyn Generator> {
        Some(self)
    }
}

impl Generator for LogBuffer {
    fn version(&self, session: &SessionData) -> u64 {
        session.log.generation()
    }

    fn snapshot(&self, session: &SessionData) -> crate::mode::GeneratedInput {
        let entries = session.log.entries.clone();
        crate::mode::GeneratedInput::new(Some(session.log.input_version()), move |permit| {
            entries.format(permit)
        })
    }

    fn opens_at_end(&self) -> bool {
        true
    }
}

/// Echo messages that report a failure say so before their first colon or
/// semicolon ("Preview failed for x: …"), end with "failed" or "timed out"
/// ("Definition search timed out"), or start with "Could not" or "Cannot".
/// Only those parts are read, so a file name such as `error-handling.org` in
/// an "Opened" message is not taken for an error.
fn guessed_level(text: &str) -> Level {
    let lower = text.trim_end().to_ascii_lowercase();
    if lower.starts_with("could not")
        || lower.starts_with("cannot ")
        || lower.ends_with(" failed")
        || lower.ends_with(" timed out")
    {
        return Level::Error;
    }
    let Some(end) = lower.find([':', ';']) else {
        return Level::Info;
    };
    let lead = &lower[..end];
    if ["failed", "error", "panicked", "timed out"]
        .iter()
        .any(|word| lead.contains(word))
    {
        Level::Error
    } else {
        Level::Info
    }
}

#[cfg(test)]
mod tests;
