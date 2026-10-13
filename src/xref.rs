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
use std::{path::PathBuf, sync::Arc, time::Duration};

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
    /// The identifier is defined at these locations; later backends are
    /// not asked.
    Found(Vec<Location>),
    /// No definition, but these places name the identifier: dumb-jump's
    /// fallback word search. A later backend that finds definitions answers
    /// instead.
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
    /// polls `permit`. An error stops the search and is shown to the user,
    /// after the backend's name.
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
/// at once, each in its own job, and answer in order: the first backend that
/// finds something answers, and the jobs after it are cancelled; a backend
/// error ends the search. Mentions answer only when no later backend finds
/// definitions. No locations means no backend found any.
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

fn ask(
    search: Search,
    backends: impl Iterator<Item = &'static dyn XrefBackend>,
    query: &XrefQuery,
    permit: &WorkerPermit,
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
            (backend.name(), job)
        })
        .collect();
    let mut mentions = None;
    for (name, job) in jobs {
        let answer = loop {
            if let Some(answer) = job.poll() {
                break answer;
            }
            permit.check()?;
            std::thread::sleep(BACKEND_POLL);
        };
        match answer {
            Ok(Answer::Found(locations)) if !locations.is_empty() => {
                return Ok(Found {
                    locations,
                    mentions: false,
                })
            }
            Ok(Answer::Mentions(locations)) if !locations.is_empty() && mentions.is_none() => {
                mentions = Some(locations);
            }
            Ok(_) => {}
            Err(error) => {
                return Err(format!("{}: {error}", name.render(NameDisplay::Qualified)));
            }
        }
    }
    Ok(mentions.map_or_else(Found::default, |locations| Found {
        locations,
        mentions: true,
    }))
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

        fn definitions(&self, _: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
            let started = std::time::Instant::now();
            while started.elapsed() < Duration::from_secs(5) {
                permit.check()?;
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(Answer::Pass)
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
            ask_chain(&[&PASSES, &BROKEN, &FINDS]).unwrap_err(),
            "core/xref-broken: broken"
        );
        // A slow later backend does not hold up an earlier answer.
        let started = std::time::Instant::now();
        assert_eq!(lines(ask_chain(&[&PASSES, &FINDS, &SLOW]).unwrap()), [3]);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
