//! Xref backends: where an identifier at point is defined.
//!
//! As in Emacs's `xref-backend-functions`, a buffer's major mode names an
//! ordered list of backends, and generic code asks them in turn. Each
//! backend answers with locations it is sure of, candidates for the user to
//! choose from, or a pass to the next backend. The xref UI (the definition
//! picker in `tui::xref`) is written once over this interface and knows no
//! backend.

pub(crate) mod ctags;
pub(crate) mod dumb_jump;
pub(crate) mod locals;
pub(crate) mod lsp;
pub(crate) mod project_tags;
pub(crate) mod tags;

use crate::mode::ModeCapabilities as _;
use crate::resource::ResourceBytes;
use pere_core::mode::MajorMode;

use crate::command_name::{Name, NameDisplay};
use crate::worker::{WorkerJob, WorkerPermit};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// A definition search stops at this deadline and shows what it found.
pub(crate) const SEARCH_DEADLINE: Duration = Duration::from_secs(10);

/// A definition search: an identifier, the place it was asked from, and
/// the project around it.
#[derive(Clone)]
pub(crate) struct XrefQuery {
    pub(crate) identifier: String,
    /// The canonical path of the buffer the search started from.
    pub(crate) origin: PathBuf,
    /// The 1-based line of point in the origin buffer.
    pub(crate) origin_line: usize,
    /// The origin buffer's major mode.
    pub(crate) mode: &'static MajorMode,
    /// The session catalog that selects each candidate file's mode.
    pub(crate) catalog: Arc<pere_core::mode::Catalog>,
    /// The project the search covers.
    pub(crate) root: PathBuf,
    /// The origin buffer's text, for backends that read it.
    pub(crate) source: Option<Arc<ResourceBytes>>,
    /// Point's byte offset in `source`.
    pub(crate) point: Option<usize>,
}

/// One place a backend reports for the identifier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Location {
    pub(crate) path: PathBuf,
    /// 1-based line.
    pub(crate) line: usize,
    /// The 1-based character column where the definition's name starts,
    /// when the backend knows it.
    pub(crate) column: Option<usize>,
    /// The location's source line, trimmed and safe to display.
    pub(crate) snippet: String,
}

/// A bounded display snippet shared by every source-location adapter.
pub(crate) fn snippet(line: &str) -> String {
    pere_text::sanitize_label(line.trim())
        .chars()
        .take(180)
        .collect()
}

/// Physical source coordinates come from the same bytes that proved the name.
pub(crate) fn source_location(path: &std::path::Path, source: &[u8], byte: usize) -> Location {
    let byte = byte.min(source.len());
    let start = source[..byte]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or_default(|at| at + 1);
    let end = source[byte..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(source.len(), |at| byte + at);
    let line = 1 + source[..start]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count();
    location_on_line(path, source, byte, start, end, line)
}

/// One index per parsed snapshot, shared by outlines and definition locations.
pub(crate) struct SourceIndex<'a> {
    source: &'a [u8],
    starts: std::borrow::Cow<'a, [usize]>,
}
impl<'a> SourceIndex<'a> {
    pub(crate) fn new(source: &'a [u8]) -> Self {
        let mut starts = vec![0];
        starts.extend(
            source.iter().enumerate().filter_map(|(at, byte)| {
                (*byte == b'\n' && at + 1 < source.len()).then_some(at + 1)
            }),
        );
        Self {
            source,
            starts: starts.into(),
        }
    }
    pub(crate) fn from_resource(resource: &'a crate::resource::ResourceData) -> Self {
        Self {
            source: &resource.bytes,
            starts: std::borrow::Cow::Borrowed(&resource.line_starts),
        }
    }
    pub(crate) fn line(&self, byte: usize) -> usize {
        let byte = byte.min(self.source.len());
        if byte == self.source.len() && self.source.last() == Some(&b'\n') {
            self.starts.len() + 1
        } else {
            self.starts.partition_point(|start| *start <= byte).max(1)
        }
    }
    pub(crate) fn end_line(&self, end: usize) -> usize {
        self.line(end.saturating_sub(1))
    }
    pub(crate) fn location(&self, path: &std::path::Path, byte: usize) -> Location {
        let byte = byte.min(self.source.len());
        let line = self.line(byte);
        let start = self
            .starts
            .get(line - 1)
            .copied()
            .unwrap_or(self.source.len());
        let end = self
            .starts
            .get(line)
            .map_or(self.source.len(), |next| next - 1);
        location_on_line(path, self.source, byte, start, end, line)
    }
}

fn location_on_line(
    path: &std::path::Path,
    source: &[u8],
    byte: usize,
    start: usize,
    end: usize,
    line: usize,
) -> Location {
    Location {
        path: path.to_owned(),
        line,
        column: Some(
            String::from_utf8_lossy(&source[start..byte])
                .chars()
                .count()
                + 1,
        ),
        snippet: {
            let line = &source[start..end];
            match std::str::from_utf8(line) {
                Ok(line) => snippet(line),
                Err(_) => {
                    let mut repaired = line.to_vec();
                    pere_text::replace_invalid_utf8(&mut repaired);
                    snippet(std::str::from_utf8(&repaired).expect("repaired source line"))
                }
            }
        },
    }
}

/// The byte offsets of every whole occurrence of `name` in `line`: not
/// part of a longer symbol of `mode`'s text.
pub(crate) fn name_offsets<'a>(
    line: &'a str,
    name: &'a str,
    mode: &'static MajorMode,
) -> impl Iterator<Item = usize> + 'a {
    line.match_indices(name)
        .map(|(at, _)| at)
        .filter(move |at| whole_symbol(line, *at, at + name.len(), mode))
}

/// Whether `line[start..end]` is a whole symbol of `mode`'s text: no symbol
/// character touches it on either side.
pub(crate) fn whole_symbol(line: &str, start: usize, end: usize, mode: &'static MajorMode) -> bool {
    let before = line[..start].chars().next_back();
    let after = line[end..].chars().next();
    !before.is_some_and(|ch| mode.symbol_char(ch)) && !after.is_some_and(|ch| mode.symbol_char(ch))
}

/// What one backend says about a query.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Answer {
    /// The identifier is defined at these locations; this takes priority
    /// over answers from later backends.
    Found(Vec<Location>),
    /// No definition, but these places name the identifier: dumb-jump's
    /// fallback word search. A definite answer observed within the definition
    /// search's usable-answer horizon takes precedence.
    Mentions(Vec<Location>),
    /// This backend found nothing or cannot say; ask the next one.
    Pass,
}

/// What a search looks for, as Emacs's `xref-find-definitions` and
/// `xref-find-references`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Search {
    Definitions,
    References,
}

impl Search {
    /// References retain the first backend's exact list; only definitions
    /// bound the wait for an earlier backend once a later one can answer.
    fn grace(self) -> Option<Duration> {
        match self {
            Self::Definitions => Some(BACKEND_GRACE),
            Self::References => None,
        }
    }
}

/// The capability key of the xref backends `M-.` asks for a mode, in
/// order ([`pere_core::mode::MajorMode::get`]): a marker, since a slice cannot
/// carry the impl.
pub(crate) struct XrefBackendsSlot;
impl pere_core::capability::Capability for XrefBackendsSlot {
    type Value = [&'static dyn XrefBackend];
}

/// One way of finding definitions and references. Implementations are
/// stateless; a
/// backend's per-mode data (rules, queries, a server command) comes from
/// the query's major mode.
pub(crate) trait XrefBackend: Sync {
    /// The backend's qualified name, such as `core/xref-dumb-jump`.
    fn name(&self) -> Name;

    /// Whether this backend can answer for buffers of `mode` at all. A mode
    /// whose backends all decline has no definition search.
    fn applies(&self, _mode: &'static MajorMode) -> bool {
        true
    }

    /// Whether this backend implements this kind of search.
    fn supports(&self, _search: Search) -> bool {
        true
    }

    /// Where `query.identifier` is defined. Runs on a worker; long work
    /// polls `permit`. An error is shown after the backend's name only if
    /// no backend answers the search.
    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String>;

    /// The places that use `query.identifier`, its definition included. A
    /// backend that cannot list them passes.
    fn references(&self, _query: &XrefQuery, _permit: &WorkerPermit) -> Result<Answer, String> {
        Ok(Answer::Pass)
    }

    /// Ask for `search`.
    fn find(
        &self,
        search: Search,
        query: &XrefQuery,
        permit: &WorkerPermit,
    ) -> Result<Answer, String> {
        match search {
            Search::Definitions => self.definitions(query, permit),
            Search::References => self.references(query, permit),
        }
    }
}

/// The backends that answer for `mode`, in the order they are asked.
pub(crate) fn backends(mode: &'static MajorMode) -> impl Iterator<Item = &'static dyn XrefBackend> {
    mode.xref_backends()
        .iter()
        .copied()
        .filter(move |backend| backend.applies(mode))
}

/// Whether an applicable backend supports `search` in buffers of `mode`.
pub(crate) fn available(mode: &'static MajorMode, search: Search) -> bool {
    backends(mode).any(|backend| backend.supports(search))
}

/// What a search found: locations, and whether they only mention the
/// identifier rather than define it.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Found {
    pub(crate) locations: Vec<Location>,
    pub(crate) mentions: bool,
}

/// Ask `mode`'s backends for `search` of the query's identifier. They run
/// at once, each in its own job. A definition search's first nonempty definite
/// answer or mentions starts one `BACKEND_GRACE` horizon, never extended.
/// Definite answers observed through its boundary beat mentions; backend order
/// selects within each class. A definite answer may return earlier once earlier
/// backends finish. References wait in backend order, retaining their exact list.
/// Returning cancels remaining jobs; a late answer cannot replace the result.
/// Errors are reported only when no backend answers. No locations means none
/// of the backends found any.
pub(crate) fn find(
    search: Search,
    query: &XrefQuery,
    permit: &WorkerPermit,
) -> Result<Found, String> {
    if !available(query.mode, search) {
        return Err(format!(
            "No definition search for {}",
            query.mode.name.render(NameDisplay::Qualified)
        ));
    }
    let mut found = ask(
        search,
        backends(query.mode).filter(|backend| backend.supports(search)),
        query,
        permit,
    )?;
    if search == Search::References {
        // References read in order: the origin's file first, then by path.
        found.locations.sort_by(|a, b| {
            (a.path != query.origin, &a.path, a.line, a.column).cmp(&(
                b.path != query.origin,
                &b.path,
                b.line,
                b.column,
            ))
        });
    }
    Ok(found)
}

/// How often the search checks its backends' jobs.
const BACKEND_POLL: Duration = Duration::from_millis(2);

/// One definition-search horizon from the first usable answer, preserving
/// priority briefly without waiting through a stalled backend's full budgets.
const BACKEND_GRACE: Duration = Duration::from_millis(250);

fn ask(
    search: Search,
    backends: impl Iterator<Item = &'static dyn XrefBackend>,
    query: &XrefQuery,
    permit: &WorkerPermit,
) -> Result<Found, String> {
    ask_with_grace(search, backends, query, permit, search.grace())
}

type BackendJob = (Name, Option<WorkerJob<Answer>>);

/// The controller's policy time and polling boundary. Tests can publish a
/// gated job and advance time without depending on thread scheduling.
trait BackendClock {
    fn now(&self) -> Instant;
    fn wait(&mut self, jobs: &mut [BackendJob]);
}

struct SystemClock;

impl BackendClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait(&mut self, _: &mut [BackendJob]) {
        std::thread::sleep(BACKEND_POLL);
    }
}

fn ask_with_grace(
    search: Search,
    backends: impl Iterator<Item = &'static dyn XrefBackend>,
    query: &XrefQuery,
    permit: &WorkerPermit,
    grace: Option<Duration>,
) -> Result<Found, String> {
    let query = Arc::new(query.clone());
    // Starting every backend at once spares a later one the wait for an
    // earlier one's pass; dropping the remaining jobs cancels them.
    let jobs: Vec<_> = backends
        .map(|backend| {
            let query = Arc::clone(&query);
            let job =
                WorkerJob::spawn_with_deadline("Xref backend", SEARCH_DEADLINE, move |permit| {
                    backend.find(search, &query, permit)
                });
            (backend.name(), Some(job))
        })
        .collect();
    ask_jobs(jobs, permit, grace, &mut SystemClock)
}

fn ask_jobs(
    mut jobs: Vec<BackendJob>,
    permit: &WorkerPermit,
    grace: Option<Duration>,
    clock: &mut impl BackendClock,
) -> Result<Found, String> {
    let mut definite = None;
    let mut grace_end = None;
    let mut mentions = None;
    let mut error = None;
    loop {
        // The grace never extends the owning search's deadline or cancellation.
        permit.check()?;
        for (index, (name, job)) in jobs.iter_mut().enumerate() {
            let Some(answer) = job.as_ref().and_then(WorkerJob::poll) else {
                continue;
            };
            // A completed receiver must not be polled again: it is disconnected.
            *job = None;
            if let Some(grace) = grace {
                let observed = clock.now();
                // The horizon includes its boundary, but no answer observed
                // later can win or start another priority wait.
                if grace_end.is_some_and(|end| observed > end) {
                    break;
                }
                if matches!(
                    &answer,
                    Ok(Answer::Found(locations) | Answer::Mentions(locations))
                        if !locations.is_empty()
                ) {
                    grace_end.get_or_insert(observed + grace);
                }
            }
            match answer {
                Ok(Answer::Found(locations)) if !locations.is_empty() => {
                    if definite.as_ref().is_none_or(|(first, _)| index < *first) {
                        definite = Some((index, locations));
                    }
                }
                Ok(Answer::Mentions(locations)) if !locations.is_empty() => {
                    if mentions.as_ref().is_none_or(|(first, _)| index < *first) {
                        mentions = Some((index, locations));
                    }
                }
                Ok(_) => {}
                Err(message) => {
                    if error.as_ref().is_none_or(|(first, _)| index < *first) {
                        error = Some((
                            index,
                            format!("{}: {message}", name.render(NameDisplay::Qualified)),
                        ));
                    }
                }
            }
        }
        if let Some((index, locations)) = &mut definite {
            if jobs[..*index].iter().all(|(_, job)| job.is_none())
                || grace_end.is_some_and(|end| clock.now() >= end)
            {
                return Ok(Found {
                    locations: std::mem::take(locations),
                    mentions: false,
                });
            }
        } else if jobs.iter().all(|(_, job)| job.is_none())
            || grace_end.is_some_and(|end| clock.now() >= end)
        {
            return match (mentions, error) {
                (Some((_, locations)), _) => Ok(Found {
                    locations,
                    mentions: true,
                }),
                (_, Some((_, error))) => Err(error),
                _ => Ok(Found::default()),
            };
        }
        clock.wait(&mut jobs);
    }
}

#[cfg(test)]
mod tests;
