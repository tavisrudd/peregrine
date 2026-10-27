//! The session's `*log*`: typed entries in a bounded ring buffer. Nothing
//! is stored as text for display: each entry converts to an [`OrgNode`]
//! (`From<&LogEntry>`), and [`MessageLog::org_source`] serializes them to
//! Org, one heading per entry with its details as the body, when the
//! `*log*` buffer is opened or the log changes while it is shown.

use super::disk_log::DiskLog;
use super::frame_timing::FrameReport;
use crate::document::Projection;
use crate::mode::{Generator, SessionData, Special};
use crate::org_node::{file_link, write_document, FileSpot, OrgBlock, OrgNode, OrgText, Spacing};
use crate::paths::display_home_path;
use chrono::{DateTime, Local};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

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
    pub(super) at: DateTime<Local>,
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
    entries: VecDeque<LogEntry>,
    /// Counts every change, so a shown `*log*` knows when to refresh.
    generation: u64,
    /// The last notice text, so an echo message that stays on screen for
    /// several passes of the event loop is recorded once.
    last_notice: String,
    /// The most recent [`FALLBACK_LIMIT`] files and constructs a render
    /// fallback was recorded for, oldest first.
    fallbacks: VecDeque<(PathBuf, &'static str)>,
    /// The structured log on disk, when the user turned it on.
    pub(super) disk: Option<DiskLog>,
}

impl MessageLog {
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

    /// Records an Org ID found in several files.
    pub(super) fn push_duplicate_id(&mut self, duplicate: &crate::paths::DuplicateId) {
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
        let target = ov_text::sanitize_label(target).into_owned();
        self.push_entry(event.level(), EntryKind::Link { target, event });
    }

    /// Records that the reference renderer drew `path`, shown in `mode`,
    /// because the fused render refused `what` (at `line`), once per file
    /// and construct.
    pub(super) fn push_render_fallback(
        &mut self,
        path: &Path,
        mode: &'static crate::mode::MajorMode,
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
        if self.entries.len() == LOG_LIMIT {
            self.entries.pop_front();
        }
        let entry = LogEntry {
            at: Local::now(),
            level,
            kind,
        };
        self.forward_to_disk(&entry);
        self.entries.push_back(entry);
        self.generation += 1;
    }

    /// Turns the structured log on disk on: from now on every error and
    /// performance entry is also a record there.
    pub(super) fn enable_disk_log(&mut self, disk: DiskLog) {
        self.disk = Some(disk);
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
        mode: &'static crate::mode::MajorMode,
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
        self.generation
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
    pub(super) fn org_source(&self) -> Projection<'static> {
        write_document(
            LEVEL_KEYWORDS,
            self.entries.iter().map(OrgNode::from),
            self.entries.len() * 80,
            Spacing::Compact,
        )
    }
}

impl From<&LogEntry> for OrgNode {
    fn from(entry: &LogEntry) -> Self {
        let stamp = entry.at.format("%H:%M:%S%.3f");
        let mut node = OrgNode::new(Some(entry.level.keyword()), "");
        match &entry.kind {
            EntryKind::FileOpened { path } => {
                node.title =
                    OrgText::from(format!("{stamp} Opened ")).with(file_link(path, None, None));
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
                    let label = display_home_path(file.strip_prefix(root).unwrap_or(file));
                    file_link(file, Some(FileSpot::Id(id)), Some(&label))
                };
                node.title = format!(
                    "{stamp} Duplicate Org ID {id:?} in {} files",
                    others.len() + 1
                )
                .into();
                node.body.push(OrgBlock::Paragraph(vec![format!(
                    "Below {}:",
                    display_home_path(root)
                )
                .into()]));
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
                node.body.push(OrgBlock::Paragraph(vec![format!(
                    "The fused render does not cover {what}{}, so the reference \
                     renderer drew the file.",
                    line.map_or_else(String::new, |line| format!(" (line {line})"))
                )
                .into()]));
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

    fn generate(&self, session: &SessionData) -> Projection<'static> {
        session.log.org_source()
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
mod tests {
    use super::{EchoKind, EntryKind, Level, MessageLog, LOG_LIMIT};
    use std::path::{Path, PathBuf};

    /// `*log*` as the window shows it: its text and the literal spans of
    /// its free text.
    fn log_app(log: &MessageLog, width: usize, height: usize) -> super::super::App {
        let path = Path::new(super::LOG_PATH);
        let document = crate::document::OutlineDocument::from_projection(
            crate::mode::mode_for(path),
            log.org_source(),
        )
        .unwrap();
        super::super::App::from_document(&document, path, width, height)
    }

    /// The log's Org text with each `HH:MM:SS.mmm` stamp replaced by `T`.
    fn untimed(log: &MessageLog) -> String {
        let source = log.org_source();
        let mut out = String::new();
        for line in source.lines() {
            let line = match line.split_once(' ') {
                Some(("*", rest)) => {
                    let (level, rest) = rest.split_once(' ').unwrap();
                    let (stamp, rest) = rest.split_once(' ').unwrap();
                    assert_eq!(stamp.len(), 12, "stamp {stamp:?}");
                    assert_eq!(stamp.as_bytes()[8], b'.');
                    format!("* {level} T {rest}")
                }
                _ => line.to_owned(),
            };
            out.push_str(&line);
            out.push('\n');
        }
        out
    }

    #[test]
    fn remembered_render_fallbacks_are_capped_oldest_first() {
        use super::FALLBACK_LIMIT;
        let mut log = MessageLog::default();
        let org = crate::mode::mode_for(Path::new("a.org"));
        let file = |index: usize| PathBuf::from(format!("/srv/notes/{index}.org"));
        for index in 0..FALLBACK_LIMIT + 1 {
            log.push_render_fallback(&file(index), org, None, "timestamp");
        }
        assert_eq!(log.fallbacks.len(), FALLBACK_LIMIT);
        let logged = log.entry_count();
        // A recent one is still reported once only.
        log.push_render_fallback(&file(FALLBACK_LIMIT), org, None, "timestamp");
        assert_eq!(log.entry_count(), logged);
        // The oldest was forgotten, so it is reported again.
        log.push_render_fallback(&file(0), org, None, "timestamp");
        assert_eq!(log.entry_count(), logged + 1);
        assert_eq!(log.fallbacks.len(), FALLBACK_LIMIT);
    }

    #[test]
    fn a_render_fallback_is_logged_once_per_file_and_construct() {
        let mut log = MessageLog::default();
        let plan = Path::new("/srv/notes/plan.org");
        let org = crate::mode::mode_for(plan);
        for _ in 0..3 {
            log.push_render_fallback(plan, org, Some(12), "timestamp");
        }
        log.push_render_fallback(plan, org, Some(3), "drawers shown");
        log.push_render_fallback(Path::new("/srv/notes/b.org"), org, Some(1), "timestamp");
        let text = untimed(&log);
        assert_eq!(log.entry_count(), 3, "{text}");
        assert!(
            text.contains(
                "* PERF T Reference render of [[file:/srv/notes/plan.org::line:12]\
                 [/srv/notes/plan.org]]: timestamp\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("does not cover timestamp (line 12)"),
            "{text}"
        );
    }

    #[test]
    fn a_fallback_is_reported_once_by_the_relayout_that_made_it() {
        let path = Path::new("a.org");
        let mut app = super::super::App::new("* H\na \\alpha b\n", path, 80, 20);
        assert!(app.fallback_unreported, "the first layout fell back");
        assert_eq!(
            app.take_render_fallback(),
            Some(("entity, latex or line break", Some(2)))
        );
        // Idle loop passes find the flag down and look at nothing.
        for _ in 0..3 {
            assert!(!app.fallback_unreported);
            assert_eq!(app.take_render_fallback(), None);
        }
        // A relayout that falls back again reports again.
        app.reflow(60, 20);
        assert_eq!(
            app.take_render_fallback(),
            Some(("entity, latex or line break", Some(2)))
        );
        // One that does not fall back leaves nothing to report.
        let mut app = super::super::App::new("* H\nplain\n", path, 80, 20);
        assert!(!app.fallback_unreported);
        assert_eq!(app.take_render_fallback(), None);
    }

    #[test]
    fn a_whole_render_refusal_is_not_reported() {
        // `*log*` itself falls back (its free text is literal), as a
        // whole-render refusal with no offset: no `*log*` entry follows.
        let mut log = MessageLog::default();
        log.push("Opened a.org".to_owned());
        let app = log_app(&log, 80, 20);
        let refused = app.view.fallback.expect("literal spans refused");
        assert_eq!(refused.what, "literal spans");
        assert_eq!(refused.offset, None);
        assert_eq!(app.render_fallback(), None);
        // A Markdown document is refused whole as well.
        let document = crate::document::OutlineDocument::from_source(
            crate::mode::mode_for(Path::new("a.md")),
            "# Title\n\ntext\n",
            Path::new("a.md"),
        );
        let app = super::super::App::from_document(&document, Path::new("a.md"), 80, 20);
        assert_eq!(
            app.view.fallback.expect("markdown refused").what,
            "markdown"
        );
        assert_eq!(app.render_fallback(), None);
    }

    #[test]
    fn each_link_event_is_logged_with_its_target() {
        use super::LinkEvent;
        let mut log = MessageLog::default();
        let url = "https://example.com/x";
        log.push_link("*Far target", LinkEvent::Follow);
        log.push_link("file:notes.org", LinkEvent::Editor);
        for event in [
            LinkEvent::AskBrowser,
            LinkEvent::Opened,
            LinkEvent::Declined,
            LinkEvent::TimedOut,
            LinkEvent::Failed("No such file".to_owned()),
        ] {
            log.push_link(url, event);
        }
        log.push_link("https://e.com/\u{1b}[31m", LinkEvent::AskBrowser);
        assert_eq!(
            untimed(&log),
            "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * INFO T Following *Far target\n\
             * INFO T Opening file:notes.org externally\n\
             * INFO T Opening https://example.com/x in browser: asking\n\
             * INFO T Opened https://example.com/x in browser\n\
             * INFO T Did not open https://example.com/x: declined\n\
             * INFO T Did not open https://example.com/x: no answer in time\n\
             * ERROR T Browser open failed for https://example.com/x: No such file\n\
             * INFO T Opening https://e.com/?[31m in browser: asking\n"
        );
    }

    #[test]
    fn each_entry_is_its_own_timestamped_heading() {
        let mut log = MessageLog::default();
        log.push("Opened note.org".to_owned());
        for text in [
            "Could not open missing.org",
            "Link failed: missing",
            "Opened error-handling.org",
            "Preview failed for failed.org: binary file",
        ] {
            log.push(text.to_owned());
        }
        log.push_error("Internal error: thread 'ov-x' panicked".to_owned());
        log.push_warning("Project scan timed out; the list is partial".to_owned());
        log.push("Search failed".to_owned());
        log.push("Definition search timed out".to_owned());
        log.push_opened(Path::new("/srv/notes/plan.org"));
        assert_eq!(
            untimed(&log),
            "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * INFO T Opened note.org\n\
             * ERROR T Could not open missing.org\n\
             * ERROR T Link failed: missing\n\
             * INFO T Opened error-handling.org\n\
             * ERROR T Preview failed for failed.org: binary file\n\
             * ERROR T Internal error: thread 'ov-x' panicked\n\
             * WARN T Project scan timed out; the list is partial\n\
             * ERROR T Search failed\n\
             * ERROR T Definition search timed out\n\
             * INFO T Opened [[file:/srv/notes/plan.org][/srv/notes/plan.org]]\n"
        );
        assert!(matches!(
            log.entries().last().map(|entry| (&entry.kind, entry.level)),
            Some((EntryKind::FileOpened { path }, Level::Info)) if path == Path::new("/srv/notes/plan.org")
        ));
    }

    #[test]
    fn details_are_a_body_and_control_characters_are_replaced() {
        let mut log = MessageLog::default();
        log.push_error(
            "worker failed: \x1b]2;PWNED\x07\tat\rline\n* not a heading\n#+end_example".to_owned(),
        );
        log.push_duplicate_id(&crate::paths::DuplicateId {
            summary: String::new(),
            details: String::new(),
            id: "abc".to_owned(),
            root: PathBuf::from("/srv/notes"),
            chosen: PathBuf::from("/srv/notes/a.org"),
            others: vec![PathBuf::from("/srv/notes/sub/b.org")],
        });
        assert_eq!(
            untimed(&log),
            "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * ERROR T worker failed: ?]2;PWNED? at?line\n\
             #+begin_example\n  * not a heading\n  #+end_example\n#+end_example\n\
             * WARN T Duplicate Org ID \"abc\" in 2 files\n\
             Below /srv/notes:\n\
             - [[file:/srv/notes/a.org::id:abc][a.org]] (opened)\n\
             - [[file:/srv/notes/sub/b.org::id:abc][sub/b.org]]\n"
        );
    }

    #[test]
    fn repeated_notices_are_recorded_once_and_the_log_is_bounded() {
        let mut log = MessageLog::default();
        log.note_echo("Opening x.rs…", EchoKind::Logged);
        log.push("Opening x.rs…".to_owned());
        log.note_echo("Opening x.rs…", EchoKind::Logged);
        assert_eq!(log.entries().count(), 1);
        for index in 0..LOG_LIMIT + 5 {
            log.push(format!("Opened {index}.org"));
        }
        assert_eq!(log.entries().count(), LOG_LIMIT);
        assert!(untimed(&log).ends_with("* INFO T Opened 1004.org\n"));
    }

    #[test]
    fn the_log_buffer_has_an_entry_per_heading_with_foldable_details() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut log = MessageLog::default();
        log.push_opened(Path::new("/srv/notes/a.org"));
        log.push_error("Worker failed: boom\nat frame one\nat frame two".to_owned());
        log.push_opened(Path::new("/tmp/claude-1000/-home-x/_y_/b*c*.org"));
        let mut app = log_app(&log, 100, 30);
        let rows = |app: &super::super::App| -> Vec<String> {
            app.rows()
                .iter()
                .map(|line| ov_text::strip_ansi(line))
                .collect()
        };
        let shown = rows(&app);
        let bullet = crate::render::with_bullets("{1} ");
        let entry_rows: Vec<&String> = shown
            .iter()
            .filter(|row| row.starts_with(&bullet))
            .collect();
        assert_eq!(entry_rows.len(), 3, "{shown:#?}");
        assert!(
            entry_rows[0].starts_with(&format!("{bullet}INFO "))
                && entry_rows[0].ends_with(" Opened /srv/notes/a.org")
        );
        assert!(
            entry_rows[1].starts_with(&format!("{bullet}ERROR "))
                && entry_rows[1].ends_with(" Worker failed: boom")
        );
        assert!(
            entry_rows[2].ends_with(" Opened /tmp/claude-1000/-home-x/_y_/b*c*.org"),
            "{shown:#?}"
        );
        assert!(shown.iter().any(|row| row.contains("at frame two")));
        assert_eq!(app.outline.len(), 4);
        assert_eq!(app.outline[2].keyword.as_deref(), Some("ERROR"));
        assert_eq!(app.link_hits().len(), 2);
        // Enter on the error entry folds its details away.
        let error = app.outline[2].offset;
        app.jump_to_heading(error).unwrap();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let folded = rows(&app);
        assert!(
            !folded.iter().any(|row| row.contains("at frame")),
            "{folded:#?}"
        );
        // `n` moves to the next entry.
        app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(
            app.heading_at_cursor().map(|heading| heading.offset),
            Some(app.outline[3].offset)
        );
    }

    #[test]
    fn log_text_shows_as_typed_and_its_urls_stay_links() {
        // Free text is never read as Org: a path, emphasis-like pairs,
        // code, entities, targets and math keep every character, unstyled;
        // a bare URL in it is still a link.
        let mut log = MessageLog::default();
        let path = "/tmp/claude-1000/-home-tavis/x_y_z/-w-/a*b*.org";
        let text = format!(
            "Preview failed for {path}: +a+ *b* =c= ~d~ /e/ `f` \\alpha <<t>> $x$ x_{{1}}, see https://example.com/help"
        );
        log.push(text.clone());
        let app = log_app(&log, 300, 30);
        let row = app
            .rows()
            .iter()
            .position(|line| line.contains("Preview"))
            .unwrap();
        let plain = ov_text::strip_ansi(&app.rows()[row]);
        assert!(plain.ends_with(&text), "{plain:?}");
        let styled = &app.rows()[row];
        for face in [
            crate::tui::faces::BOLD,
            crate::tui::faces::STRIKE_THROUGH,
            crate::tui::faces::ORG_VERBATIM,
            crate::tui::faces::ORG_CODE,
            crate::tui::faces::ORG_TARGET,
            crate::tui::faces::ORG_LATEX_AND_RELATED,
        ] {
            assert!(!styled.contains(face.ansi), "{face:?} in {styled:?}");
        }
        let url = app
            .link_hits()
            .into_iter()
            .find(|hit| hit.target == "https://example.com/help")
            .expect("the URL is a link");
        let shown: String = plain
            .chars()
            .skip(url.start)
            .take(url.end - url.start)
            .collect();
        assert_eq!(shown, "https://example.com/help");
        // The tree shows the entry's text as the view does.
        // Keep the literal title inside a whole-window tree allocation.
        let mut tree_log = MessageLog::default();
        tree_log.push("=c= ~d~ /e/ `f` \\alpha".to_owned());
        let mut app = log_app(&tree_log, 99, 30);
        app.enter_tree();
        let tree = app.tree_cache.as_ref().unwrap();
        assert!(
            tree.lines
                .iter()
                .any(|line| ov_text::strip_ansi(line).contains("=c= ~d~ /e/ `f` \\alpha")),
            "{:?}",
            tree.lines
        );
    }

    /// Every field `App::carry_window_state` lists as window-owned, set away
    /// from its default.
    fn set_window_state(app: &mut super::super::App) {
        use super::super::{line_wrap, window};
        app.frame_id = window::FrameId(3);
        app.window_id = window::WindowId::at(2);
        app.source_layout = line_wrap::Defaults {
            style: line_wrap::Style::Off,
        };
        app.link_preview_space = window::LinkPreviewSpace::Below;
        app.link_preview_covered = true;
        app.link_preview_min_columns = 77;
        app.companion_preview = true;
        app.tree_share = window::TreeShare::new(20, 100);
        app.pointer_tree = Some(true);
        app.tree_visible = true;
        app.picker_rows = Some(3);
        app.picker_contents_only = false;
        app.recenter = super::super::RecenterCycle::advanced();
    }

    fn assert_window_state(app: &super::super::App, what: &str) {
        use super::super::{line_wrap, window};
        assert_eq!(app.frame_id, window::FrameId(3), "{what}: frame_id");
        assert_eq!(app.window_id, window::WindowId::at(2), "{what}: window_id");
        assert_eq!(
            app.source_layout,
            line_wrap::Defaults {
                style: line_wrap::Style::Off
            },
            "{what}: source_layout"
        );
        assert_eq!(
            app.link_preview_space,
            window::LinkPreviewSpace::Below,
            "{what}: link_preview_space"
        );
        assert!(app.link_preview_covered, "{what}: link_preview_covered");
        assert_eq!(app.link_preview_min_columns, 77, "{what}: min_columns");
        assert!(app.companion_preview, "{what}: companion_preview");
        assert_eq!(
            app.tree_share,
            window::TreeShare::new(20, 100),
            "{what}: tree_share"
        );
        assert_eq!(app.pointer_tree, Some(true), "{what}: pointer_tree");
        assert!(app.tree_visible, "{what}: tree_visible");
        assert_eq!(app.picker_rows, Some(3), "{what}: picker_rows");
        assert!(!app.picker_contents_only, "{what}: picker_contents_only");
        assert_ne!(
            app.recenter,
            super::super::RecenterCycle::default(),
            "{what}: recenter"
        );
    }

    #[test]
    fn a_refreshed_generated_view_keeps_every_window_display_setting() {
        // C680: the refresh built a fresh view with default display settings,
        // dropping the tree, the preview placement and the menu rows.
        let mut log = MessageLog::default();
        log.push("Opened a.org".to_owned());
        log.push("Opened a2.org".to_owned());
        log.push("Opened a3.org".to_owned());
        let mut app = log_app(&log, 100, 30);
        set_window_state(&mut app);
        // A shown tree keeps its place: its selected heading survives.
        let mut tree = app.build_tree();
        tree.state.shown = true;
        tree.cursor = 2;
        assert!(tree.offsets.len() > 3);
        let heading = tree.offsets[2];
        app.tree_cache = Some(tree);
        log.push("Opened b.org".to_owned());
        assert!(super::super::navigation::refresh_generated_view(
            &mut app,
            || log.org_source().into()
        ));
        assert_window_state(&app, "refresh_generated_view");
        let tree = app.tree_cache.as_ref().expect("tree carried");
        assert!(tree.state.shown);
        assert_eq!(tree.offsets[tree.cursor], heading);
        assert_eq!(tree.cursor, 2);
        // The in-place link rebuilds use the same method on a fresh view.
        let mut previous = log_app(&log, 100, 30);
        set_window_state(&mut previous);
        let mut next = log_app(&log, 100, 30);
        previous.carry_window_state(&mut next);
        assert_window_state(&next, "carry_window_state");
    }

    #[test]
    fn a_shown_log_follows_new_entries_at_the_tail_and_keeps_folds() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut log = MessageLog::default();
        log.push_error("Worker failed: boom\nat frame one".to_owned());
        log.push("Opened a.org".to_owned());
        let mut app = log_app(&log, 100, 30);
        app.show_tail();
        // Fold the first entry, then return point to the tail.
        app.jump_to_heading(app.outline[1].offset).unwrap();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.show_tail();
        log.push("Opened b.org".to_owned());
        assert!(super::super::navigation::refresh_generated_view(
            &mut app,
            || log.org_source().into()
        ));
        let last = app.rows()[app.cursor].clone();
        assert!(
            ov_text::strip_ansi(&last).ends_with("Opened b.org"),
            "{last:?}"
        );
        assert!(!app.rows().iter().any(|line| line.contains("at frame one")));
        // Point elsewhere stays on its row.
        app.jump_to_heading(app.outline[2].offset).unwrap();
        let cursor = app.cursor;
        log.push("Opened c.org".to_owned());
        assert!(super::super::navigation::refresh_generated_view(
            &mut app,
            || log.org_source().into()
        ));
        assert_eq!(app.cursor, cursor);
        assert_eq!(app.outline.len(), 5);
        // The current line, once shown, stays drawn across refreshes.
        let highlighted = |app: &mut super::super::App| {
            let mut frame = super::super::Canvas::new(200, 60);
            app.draw(&mut frame).unwrap();
            frame
                .ansi()
                .contains(super::super::faces::SELECTED_LINE.ansi)
        };
        highlighted(&mut app); // The first frame records where point starts.
        app.jump_to_heading(app.outline[1].offset).unwrap();
        assert!(highlighted(&mut app));
        log.push("Opened c2.org".to_owned());
        assert!(super::super::navigation::refresh_generated_view(
            &mut app,
            || log.org_source().into()
        ));
        assert!(highlighted(&mut app));
        // A search in the log defers the refresh.
        app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        log.push("Opened d.org".to_owned());
        assert!(!super::super::navigation::refresh_generated_view(
            &mut app,
            || log.org_source().into()
        ));
    }

    #[test]
    fn a_frame_outlier_is_a_perf_heading_with_phases_and_context() {
        use super::super::frame_timing::{report_path, FrameContext, FrameReport, Phases, Trigger};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::time::Duration;
        let mut log = MessageLog::default();
        log.push("Opened a.org".to_owned());
        log.push_frame(FrameReport {
            wait: None,
            work: None,
            trigger: Trigger::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
            budget: Duration::from_millis(8),
            total: Duration::from_micros(12_340),
            phases: Phases {
                input: Duration::from_millis(2),
                canvas: Duration::from_micros(10_340),
                ..Phases::default()
            },
            context: FrameContext {
                view: "core/org-mode".to_owned(),
                file: report_path(PathBuf::from("/srv/a.org"), Some(40)),
                window: "100x30".to_owned(),
                rows_written: 28,
                bytes_written: 4096,
                held: None,
            },
        });
        // A notice already shown is not repeated after the report.
        log.note_echo("Opened a.org", EchoKind::Logged);
        assert_eq!(
            untimed(&log),
            "#+TODO: INFO WARN PERF ERROR | DONE\n\
             * INFO T Opened a.org\n\
             * PERF T 12.3 ms over 8.0 ms: key j in core/org-mode a.org\n\
             | phase | time |\n|-\n| input | 2.0 ms |\n| canvas | 10.3 ms |\n\
             ** Context\n\
             - view: core/org-mode\n\
             - file: [[file:/srv/a.org::line:40][/srv/a.org]]\n\
             - window: 100x30\n\
             - rows written: 28\n\
             - bytes written: 4096\n\
             - held: none\n"
        );
        let app = log_app(&log, 100, 30);
        assert_eq!(app.outline.len(), 4);
        assert_eq!(app.outline[2].keyword.as_deref(), Some("PERF"));
    }
}
