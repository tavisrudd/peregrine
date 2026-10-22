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

use crate::mode::MajorMode;
use crate::resource::ResourceBytes;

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
    ov_text::sanitize_label(line.trim())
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
        .map_or(0, |at| at + 1);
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
                    ov_text::replace_invalid_utf8(&mut repaired);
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
mod tests {
    use super::*;
    use crate::mode::{JSON_MODE, PYTHON_MODE, RUST_MODE, TSX_MODE};

    #[test]
    fn source_modes_ask_locals_then_dumb_jump() {
        let names: Vec<_> = backends(&RUST_MODE).map(|backend| backend.name()).collect();
        assert_eq!(
            names,
            [
                locals::Locals.name(),
                lsp::Lsp.name(),
                dumb_jump::DumbJump.name()
            ]
        );
        let python: Vec<_> = backends(&PYTHON_MODE)
            .map(|backend| backend.name())
            .collect();
        assert_eq!(python, [locals::Locals.name(), dumb_jump::DumbJump.name()]);
        assert!(available(&TSX_MODE, Search::Definitions));
        assert!(!available(&JSON_MODE, Search::Definitions));
    }

    #[test]
    fn a_local_answers_before_the_project_search() {
        let text = "fn main() {\n    let width = 3;\n    width + 1\n}\n";
        let query = XrefQuery {
            identifier: "width".into(),
            origin_line: 3,
            source: Some(Arc::new(ResourceBytes::new(text.as_bytes().to_vec()))),
            point: text.find("width +"),
            ..query(&RUST_MODE)
        };
        let found = find(Search::Definitions, &query, &WorkerPermit::for_test())
            .unwrap()
            .locations;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 2);
        assert_eq!(found[0].snippet, "let width = 3;");
        assert_eq!(found[0].column, Some(9));
    }

    fn query(mode: &'static MajorMode) -> XrefQuery {
        XrefQuery {
            identifier: "key".into(),
            origin: PathBuf::from("/repo/source"),
            origin_line: 1,
            mode,
            root: PathBuf::from("/repo"),
            source: None,
            point: None,
        }
    }

    #[test]
    fn name_offsets_skip_longer_symbols() {
        use crate::mode::EMACS_LISP_MODE;
        let first = |line, name, mode| name_offsets(line, name, mode).next();
        assert_eq!(first("let width = widths[w];", "w", &RUST_MODE), Some(19));
        assert_eq!(first("λ fn run() {}", "run", &RUST_MODE), Some(6));
        assert_eq!(
            first("(defun ov-run-x ov-run)", "ov-run", &EMACS_LISP_MODE),
            Some(16)
        );
        assert_eq!(first("nothing here", "run", &RUST_MODE), None);
    }

    #[test]
    fn a_mode_without_backends_reports_no_definition_search() {
        let error = find(
            Search::Definitions,
            &query(&JSON_MODE),
            &WorkerPermit::for_test(),
        )
        .unwrap_err();
        assert_eq!(error, "No definition search for core/json-mode");
    }

    /// A backend that gives a fixed answer, or an error for line 0.
    struct Fixed(&'static str, Option<usize>);

    impl XrefBackend for Fixed {
        fn name(&self) -> Name {
            Name::core(self.0)
        }

        fn definitions(&self, _: &XrefQuery, _: &WorkerPermit) -> Result<Answer, String> {
            match self.1 {
                Some(0) => Err("broken".into()),
                Some(line) => Ok(Answer::Found(vec![Location {
                    path: PathBuf::from("/repo/source"),
                    line,
                    column: None,
                    snippet: String::new(),
                }])),
                None => Ok(Answer::Pass),
            }
        }

        fn references(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
            self.definitions(query, permit)
        }
    }

    static PASSES: Fixed = Fixed("xref-passes", None);
    static FINDS: Fixed = Fixed("xref-finds", Some(3));
    static LATER: Fixed = Fixed("xref-later", Some(9));
    static BROKEN: Fixed = Fixed("xref-broken", Some(0));

    /// A backend that answers only after a long time, unless cancelled.
    struct Slow;

    impl XrefBackend for Slow {
        fn name(&self) -> Name {
            Name::core("xref-slow")
        }

        fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
            let started = std::time::Instant::now();
            while started.elapsed() < Duration::from_secs(5) {
                permit.check()?;
                std::thread::sleep(Duration::from_millis(5));
            }
            LATER.definitions(query, permit)
        }

        fn references(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
            self.definitions(query, permit)
        }
    }

    static SLOW: Slow = Slow;

    /// A backend that only mentions the name, on line 5.
    struct Mentioning;

    impl XrefBackend for Mentioning {
        fn name(&self) -> Name {
            Name::core("xref-mentions")
        }

        fn definitions(&self, _: &XrefQuery, _: &WorkerPermit) -> Result<Answer, String> {
            Ok(Answer::Mentions(vec![Location {
                path: PathBuf::from("/repo/source"),
                line: 5,
                column: None,
                snippet: String::new(),
            }]))
        }
    }

    static MENTIONS: Mentioning = Mentioning;

    /// A higher-priority backend that gives the project answer a head start.
    struct Delayed;

    impl XrefBackend for Delayed {
        fn name(&self) -> Name {
            Name::core("xref-delayed")
        }

        fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
            std::thread::sleep(Duration::from_millis(20));
            permit.check()?;
            LATER.definitions(query, permit)
        }
    }

    static DELAYED: Delayed = Delayed;

    fn ask_definitions(chain: &[&'static dyn XrefBackend]) -> Result<Found, String> {
        ask(
            Search::Definitions,
            chain.iter().copied(),
            &query(&RUST_MODE),
            &WorkerPermit::for_test(),
        )
    }

    #[test]
    fn a_definite_answer_does_not_wait_for_a_stalled_higher_backend() {
        let started = Instant::now();
        let found = ask_definitions(&[&SLOW, &FINDS]).unwrap();
        assert_eq!(found.locations[0].line, 3);
        assert!(!found.mentions);
        // Allow scheduling slack around the grace, but reject the five-second
        // backend stall. The grace begins when ask observes the answer.
        assert!(started.elapsed() < BACKEND_GRACE + Duration::from_secs(1));
    }

    #[test]
    fn a_higher_priority_answer_inside_the_grace_wins() {
        let chain: [&'static dyn XrefBackend; 2] = [&DELAYED, &FINDS];
        let found = ask_with_grace(
            Search::Definitions,
            chain.into_iter(),
            &query(&RUST_MODE),
            &WorkerPermit::for_test(),
            Some(Duration::from_secs(10)),
        )
        .unwrap();
        assert_eq!(found.locations[0].line, 9);
        assert!(!found.mentions);
    }

    #[test]
    fn references_wait_for_a_stalled_higher_priority_backend() {
        let chain: [&'static dyn XrefBackend; 2] = [&SLOW, &FINDS];
        let found = ask(
            Search::References,
            chain.into_iter(),
            &query(&RUST_MODE),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(found.locations[0].line, 9);
        assert!(!found.mentions);
    }

    #[test]
    fn backend_errors_do_not_hide_definitions_or_mentions() {
        let found = ask_definitions(&[&BROKEN, &FINDS]).unwrap();
        assert_eq!(found.locations[0].line, 3);
        assert!(!found.mentions);
        let found = ask_definitions(&[&BROKEN, &MENTIONS]).unwrap();
        assert_eq!(found.locations[0].line, 5);
        assert!(found.mentions);
        assert_eq!(
            ask_definitions(&[&BROKEN, &PASSES]).unwrap_err(),
            "core/xref-broken: broken"
        );
    }

    #[test]
    fn all_empty_backends_keep_the_empty_result() {
        assert_eq!(ask_definitions(&[&PASSES, &PASSES]), Ok(Found::default()));
    }

    #[test]
    fn mentions_answer_only_without_a_later_definition() {
        let permit = WorkerPermit::for_test();
        let ask_chain = |chain: &[&'static dyn XrefBackend]| {
            ask(
                Search::Definitions,
                chain.iter().copied(),
                &query(&RUST_MODE),
                &permit,
            )
            .unwrap()
        };
        let found = ask_chain(&[&MENTIONS, &FINDS]);
        assert_eq!((found.locations[0].line, found.mentions), (3, false));
        let found = ask_chain(&[&MENTIONS, &PASSES]);
        assert_eq!((found.locations[0].line, found.mentions), (5, true));
    }

    #[test]
    fn the_first_backend_that_finds_answers() {
        let permit = WorkerPermit::for_test();
        let ask_chain = |chain: &[&'static dyn XrefBackend]| {
            ask(
                Search::Definitions,
                chain.iter().copied(),
                &query(&RUST_MODE),
                &permit,
            )
        };
        let lines = |found: Found| found.locations.iter().map(|at| at.line).collect::<Vec<_>>();
        assert_eq!(lines(ask_chain(&[&PASSES, &FINDS, &LATER]).unwrap()), [3]);
        assert_eq!(lines(ask_chain(&[&LATER, &FINDS]).unwrap()), [9]);
        assert_eq!(ask_chain(&[&PASSES]).unwrap(), Found::default());
        assert_eq!(
            ask_chain(&[&PASSES, &BROKEN]).unwrap_err(),
            "core/xref-broken: broken"
        );
        // A slow later backend does not hold up an earlier answer.
        let started = std::time::Instant::now();
        assert_eq!(lines(ask_chain(&[&PASSES, &FINDS, &SLOW]).unwrap()), [3]);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
    enum Step {
        Publish(usize, Result<Answer, String>),
        Advance(Duration),
        PublishAfter(Duration, usize, Result<Answer, String>),
        Signal(std::sync::mpsc::Sender<()>),
        Wait(std::sync::mpsc::Receiver<()>),
    }

    struct TestClock {
        now: Instant,
        steps: std::collections::VecDeque<Step>,
        send: Vec<std::sync::mpsc::Sender<Result<Answer, String>>>,
    }

    impl BackendClock for TestClock {
        fn now(&self) -> Instant {
            self.now
        }

        fn wait(&mut self, jobs: &mut [BackendJob]) {
            match self
                .steps
                .pop_front()
                .expect("controller exceeded its policy script")
            {
                Step::Publish(index, answer) => {
                    self.send[index].send(answer).unwrap();
                    jobs[index].1.as_mut().unwrap().wait_ready();
                }
                Step::Advance(by) => self.now += by,
                Step::PublishAfter(by, index, answer) => {
                    self.now += by;
                    self.send[index].send(answer).unwrap();
                    jobs[index].1.as_mut().unwrap().wait_ready();
                }
                Step::Signal(send) => send.send(()).unwrap(),
                Step::Wait(receive) => receive.recv_timeout(Duration::from_secs(2)).unwrap(),
            }
        }
    }

    fn gated_jobs(
        count: usize,
        steps: Vec<Step>,
    ) -> (
        Vec<BackendJob>,
        TestClock,
        Vec<std::sync::mpsc::Receiver<bool>>,
    ) {
        let mut jobs = Vec::new();
        let mut send = Vec::new();
        let mut stopped = Vec::new();
        for _ in 0..count {
            let (publish, receive) = std::sync::mpsc::channel();
            let (ack, finished) = std::sync::mpsc::channel();
            // Blocking fake backends use owned service threads so concurrent
            // tests cannot fill the finite pool with unopened gates.
            let job = WorkerJob::spawn_service("Gated xref", move |permit| {
                let answer = loop {
                    if let Err(error) = permit.check() {
                        break Err(error);
                    }
                    match receive.recv_timeout(Duration::from_millis(2)) {
                        Ok(answer) => break answer,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            break Err("publisher dropped".into());
                        }
                    }
                };
                let answer = permit.check().and(answer);
                let cancelled = permit.cancelled();
                drop(receive);
                let _ = ack.send(cancelled);
                answer
            });
            jobs.push((Name::core("xref-gated"), Some(job)));
            send.push(publish);
            stopped.push(finished);
        }
        (
            jobs,
            TestClock {
                now: Instant::now(),
                steps: steps.into(),
                send,
            },
            stopped,
        )
    }

    fn locations(line: usize) -> Vec<Location> {
        vec![Location {
            path: "/repo/mention.rs".into(),
            line,
            column: Some(1),
            snippet: "needle".into(),
        }]
    }

    fn mention(line: usize) -> Answer {
        Answer::Mentions(locations(line))
    }

    fn defined(line: usize) -> Answer {
        Answer::Found(locations(line))
    }

    fn run_script(
        search: Search,
        count: usize,
        steps: Vec<Step>,
    ) -> (
        Result<Found, String>,
        TestClock,
        Vec<std::sync::mpsc::Receiver<bool>>,
    ) {
        let (jobs, mut clock, stopped) = gated_jobs(count, steps);
        let result = ask_jobs(jobs, &WorkerPermit::for_test(), search.grace(), &mut clock);
        assert!(
            clock.steps.is_empty(),
            "result returned before its scripted boundary"
        );
        (result, clock, stopped)
    }

    fn check_stopped(stopped: &[std::sync::mpsc::Receiver<bool>], cancelled: &[bool]) {
        assert_eq!(stopped.len(), cancelled.len());
        for (index, (receive, expected)) in stopped.iter().zip(cancelled).enumerate() {
            assert_eq!(
                receive.recv_timeout(Duration::from_secs(2)).unwrap(),
                *expected,
                "backend {index}"
            );
        }
    }

    #[test]
    fn mentions_stop_at_the_usable_answer_horizon_and_cancel_pending_jobs() {
        let (jobs, mut clock, stopped) = gated_jobs(
            2,
            vec![
                Step::Publish(1, Ok(mention(5))),
                Step::Advance(BACKEND_GRACE),
            ],
        );
        let found = ask_jobs(
            jobs,
            &WorkerPermit::for_test(),
            Search::Definitions.grace(),
            &mut clock,
        )
        .unwrap();
        assert!(found.mentions);
        assert_eq!(found.locations[0].line, 5);
        assert!(stopped[0].recv_timeout(Duration::from_secs(2)).unwrap());
        assert!(!stopped[1].recv_timeout(Duration::from_secs(2)).unwrap());
        assert!(clock.steps.is_empty());
    }
    #[test]
    fn definite_answers_before_and_at_the_mentions_horizon_win() {
        for elapsed in [BACKEND_GRACE - Duration::from_millis(1), BACKEND_GRACE] {
            let mut steps = vec![
                Step::Publish(2, Ok(mention(5))),
                Step::PublishAfter(elapsed, 1, Ok(defined(9))),
            ];
            if elapsed < BACKEND_GRACE {
                steps.push(Step::Advance(BACKEND_GRACE - elapsed));
            }
            let (result, _, stopped) = run_script(Search::Definitions, 3, steps);
            let found = result.unwrap();
            assert_eq!((found.locations[0].line, found.mentions), (9, false));
            check_stopped(&stopped, &[true, false, false]);
        }
    }

    #[test]
    fn a_definite_answer_observed_after_the_mentions_horizon_is_too_late() {
        let (result, _, stopped) = run_script(
            Search::Definitions,
            3,
            vec![
                Step::Publish(2, Ok(mention(5))),
                Step::PublishAfter(BACKEND_GRACE + Duration::from_millis(1), 1, Ok(defined(9))),
            ],
        );
        let found = result.unwrap();
        assert_eq!((found.locations[0].line, found.mentions), (5, true));
        check_stopped(&stopped, &[true, false, false]);
    }

    #[test]
    fn definite_answers_preserve_backend_order_inside_the_usable_horizon() {
        let (result, _, stopped) = run_script(
            Search::Definitions,
            4,
            vec![
                Step::Publish(3, Ok(defined(30))),
                Step::Publish(2, Ok(defined(20))),
                Step::Publish(1, Ok(defined(10))),
                Step::Advance(BACKEND_GRACE),
            ],
        );
        let found = result.unwrap();
        assert_eq!((found.locations[0].line, found.mentions), (10, false));
        check_stopped(&stopped, &[true, false, false, false]);
    }

    #[test]
    fn earlier_mentions_keep_priority_without_extending_the_first_horizon() {
        let elapsed = Duration::from_millis(200);
        let (result, _, stopped) = run_script(
            Search::Definitions,
            3,
            vec![
                Step::Publish(2, Ok(mention(20))),
                Step::PublishAfter(elapsed, 1, Ok(mention(10))),
                Step::Advance(BACKEND_GRACE - elapsed),
            ],
        );
        let found = result.unwrap();
        assert_eq!((found.locations[0].line, found.mentions), (10, true));
        check_stopped(&stopped, &[true, false, false]);
    }

    #[test]
    fn a_later_definite_answer_cannot_restart_the_mentions_horizon() {
        let elapsed = Duration::from_millis(200);
        let (result, _, stopped) = run_script(
            Search::Definitions,
            3,
            vec![
                Step::Publish(2, Ok(mention(5))),
                Step::PublishAfter(elapsed, 1, Ok(defined(9))),
                Step::Advance(BACKEND_GRACE - elapsed),
            ],
        );
        let found = result.unwrap();
        assert_eq!((found.locations[0].line, found.mentions), (9, false));
        check_stopped(&stopped, &[true, false, false]);
    }

    #[test]
    fn mentions_cannot_extend_a_horizon_started_by_a_definition() {
        let elapsed = Duration::from_millis(200);
        let (result, _, stopped) = run_script(
            Search::Definitions,
            3,
            vec![
                Step::Publish(2, Ok(defined(9))),
                Step::PublishAfter(elapsed, 1, Ok(mention(5))),
                Step::Advance(BACKEND_GRACE - elapsed),
            ],
        );
        let found = result.unwrap();
        assert_eq!((found.locations[0].line, found.mentions), (9, false));
        check_stopped(&stopped, &[true, false, false]);
    }

    #[test]
    fn empty_answers_and_errors_never_start_a_usable_horizon() {
        let (result, _, stopped) = run_script(
            Search::Definitions,
            3,
            vec![
                Step::Publish(2, Err("late backend error".into())),
                Step::Advance(BACKEND_GRACE * 2),
                Step::Publish(1, Ok(Answer::Mentions(Vec::new()))),
                Step::Advance(BACKEND_GRACE * 2),
                Step::Publish(0, Ok(Answer::Found(Vec::new()))),
            ],
        );
        assert_eq!(result, Err("core/xref-gated: late backend error".into()));
        check_stopped(&stopped, &[false, false, false]);

        let (result, _, stopped) = run_script(
            Search::Definitions,
            2,
            vec![
                Step::Publish(1, Ok(Answer::Pass)),
                Step::Advance(BACKEND_GRACE * 2),
                Step::Publish(0, Ok(Answer::Pass)),
            ],
        );
        assert_eq!(result, Ok(Found::default()));
        check_stopped(&stopped, &[false, false]);

        let (result, _, stopped) = run_script(
            Search::Definitions,
            2,
            vec![
                Step::Publish(1, Err("later".into())),
                Step::Advance(BACKEND_GRACE * 2),
                Step::Publish(0, Err("earlier".into())),
            ],
        );
        assert_eq!(result, Err("core/xref-gated: earlier".into()));
        check_stopped(&stopped, &[false, false]);
    }

    #[test]
    fn references_still_wait_in_priority_order_past_the_definition_horizon() {
        let (result, _, stopped) = run_script(
            Search::References,
            2,
            vec![
                Step::Publish(1, Ok(defined(3))),
                Step::Advance(BACKEND_GRACE * 2),
                Step::Publish(0, Ok(defined(9))),
            ],
        );
        let found = result.unwrap();
        assert_eq!((found.locations[0].line, found.mentions), (9, false));
        check_stopped(&stopped, &[false, false]);
    }

    #[test]
    fn a_cancelled_backend_cannot_replace_completed_mentions() {
        let (result, clock, stopped) = run_script(
            Search::Definitions,
            2,
            vec![
                Step::Publish(1, Ok(mention(5))),
                Step::Advance(BACKEND_GRACE),
            ],
        );
        let found = result.unwrap();
        check_stopped(&stopped, &[true, false]);
        assert!(clock.send[0].send(Ok(defined(9))).is_err());
        assert_eq!((found.locations[0].line, found.mentions), (5, true));
    }

    #[test]
    fn parent_cancellation_stops_the_shared_controller_and_its_backends() {
        let (ready, entered) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        let (jobs, mut clock, stopped) = gated_jobs(
            2,
            vec![
                Step::Publish(1, Ok(mention(5))),
                Step::Signal(ready),
                Step::Wait(resume),
            ],
        );
        let parent = WorkerJob::spawn_service("Parent xref", move |permit| {
            let result = ask_jobs(jobs, permit, Search::Definitions.grace(), &mut clock);
            done.send(result).unwrap();
            Ok(())
        });
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(parent);
        let _ = release.send(());
        assert_eq!(
            finished.recv_timeout(Duration::from_secs(2)).unwrap(),
            Err("cancelled".into())
        );
        check_stopped(&stopped, &[true, false]);
    }
}
