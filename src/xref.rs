//! Xref backends: where an identifier at point is defined.
//!
//! As in Emacs's `xref-backend-functions`, a buffer's major mode names an
//! ordered list of backends, and generic code asks them in turn. Each
//! backend answers with locations it is sure of, candidates for the user to
//! choose from, or a pass to the next backend. The xref UI (the definition
//! picker in `tui::xref`) is written once over this interface and knows no
//! backend.

pub(crate) mod dumb_jump;
pub(crate) mod locals;

use crate::mode::MajorMode;
use crate::resource::ResourceBytes;
use crate::tui::keymap::{Name, NameDisplay};
use crate::worker::WorkerPermit;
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
    /// The location's source line, trimmed and safe to display.
    pub(crate) snippet: String,
}

impl Location {
    /// The `file:` link that follows this location.
    pub(crate) fn link(&self) -> String {
        format!("file:{}::{}", self.path.display(), self.line)
    }
}

/// What one backend says about a query.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Answer {
    /// The identifier is defined at these locations; later backends are
    /// not asked.
    Found(Vec<Location>),
    /// This backend found nothing or cannot say; ask the next one.
    Pass,
}

/// A backend's answer with the backend that gave it.
#[derive(Debug)]
pub(crate) struct Definitions {
    pub(crate) locations: Vec<Location>,
    /// The backend that answered, or the last one asked when none found
    /// anything.
    pub(crate) backend: Name,
    /// Whether an earlier backend passed before this one answered.
    pub(crate) fallback: bool,
}

impl Definitions {
    /// What the echo area says about where the locations came from: the
    /// answering backend when it was not the first one asked.
    pub(crate) fn source_note(&self) -> Option<String> {
        (self.fallback && !self.locations.is_empty()).then(|| {
            format!(
                "Definitions from {}",
                self.backend.render(NameDisplay::Qualified)
            )
        })
    }
}

/// One way of finding definitions. Implementations are stateless; a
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

    /// Where `query.identifier` is defined. Runs on a worker; long work
    /// polls `permit`. An error stops the search and is shown to the user.
    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String>;
}

/// The backends that answer for `mode`, in the order they are asked.
pub(crate) fn backends(mode: &'static MajorMode) -> impl Iterator<Item = &'static dyn XrefBackend> {
    mode.xref_backends()
        .iter()
        .copied()
        .filter(move |backend| backend.applies(mode))
}

/// Whether any backend can search for definitions in buffers of `mode`.
pub(crate) fn available(mode: &'static MajorMode) -> bool {
    backends(mode).next().is_some()
}

/// Ask `mode`'s backends in order for definitions of the query's
/// identifier. The first backend that finds something answers; a backend
/// error ends the search.
pub(crate) fn find_definitions(
    query: &XrefQuery,
    permit: &WorkerPermit,
) -> Result<Definitions, String> {
    ask(backends(query.mode), query, permit)
}

fn ask(
    backends: impl Iterator<Item = &'static dyn XrefBackend>,
    query: &XrefQuery,
    permit: &WorkerPermit,
) -> Result<Definitions, String> {
    let mut last = None;
    for backend in backends {
        let fallback = last.is_some();
        if fallback {
            permit.check()?;
        }
        last = Some(backend.name());
        if let Answer::Found(locations) = backend.definitions(query, permit)? {
            if !locations.is_empty() {
                return Ok(Definitions {
                    locations,
                    backend: backend.name(),
                    fallback,
                });
            }
        }
    }
    match last {
        Some(backend) => Ok(Definitions {
            locations: Vec::new(),
            backend,
            fallback: false,
        }),
        None => Err(format!(
            "No definition search for {}",
            query.mode.name.render(NameDisplay::Qualified)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::{JSON_MODE, RUST_MODE, TSX_MODE};

    #[test]
    fn source_modes_ask_locals_then_dumb_jump() {
        let names: Vec<_> = backends(&RUST_MODE).map(|backend| backend.name()).collect();
        assert_eq!(names, [locals::Locals.name(), dumb_jump::DumbJump.name()]);
        assert!(available(&TSX_MODE));
        assert!(!available(&JSON_MODE));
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
        let found = find_definitions(&query, &WorkerPermit::for_test()).unwrap();
        assert_eq!(found.backend, locals::Locals.name());
        assert_eq!(found.locations[0].line, 2);
        assert_eq!(found.locations[0].snippet, "let width = 3;");
        assert_eq!(found.source_note(), None);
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
    fn a_mode_without_backends_reports_no_definition_search() {
        let error = find_definitions(&query(&JSON_MODE), &WorkerPermit::for_test()).unwrap_err();
        assert_eq!(error, "No definition search for core/json-mode");
    }

    /// A backend that gives a fixed answer.
    struct Fixed(&'static str, Option<usize>);

    impl XrefBackend for Fixed {
        fn name(&self) -> Name {
            Name::core(self.0)
        }

        fn definitions(&self, _: &XrefQuery, _: &WorkerPermit) -> Result<Answer, String> {
            Ok(match self.1 {
                Some(line) => Answer::Found(vec![Location {
                    path: PathBuf::from("/repo/source"),
                    line,
                    snippet: String::new(),
                }]),
                None => Answer::Pass,
            })
        }
    }

    static PASSES: Fixed = Fixed("xref-passes", None);
    static FINDS: Fixed = Fixed("xref-finds", Some(3));
    static LATER: Fixed = Fixed("xref-later", Some(9));

    #[test]
    fn the_first_backend_that_finds_answers_and_names_a_fallback() {
        let permit = WorkerPermit::for_test();
        let chain: [&'static dyn XrefBackend; 3] = [&PASSES, &FINDS, &LATER];
        let found = ask(chain.into_iter(), &query(&RUST_MODE), &permit).unwrap();
        assert_eq!(found.locations[0].line, 3);
        assert_eq!(found.backend, Name::core("xref-finds"));
        assert_eq!(
            found.source_note().as_deref(),
            Some("Definitions from core/xref-finds")
        );

        let chain: [&'static dyn XrefBackend; 2] = [&FINDS, &LATER];
        let first = ask(chain.into_iter(), &query(&RUST_MODE), &permit).unwrap();
        assert_eq!(first.source_note(), None);

        let chain: [&'static dyn XrefBackend; 1] = [&PASSES];
        let none = ask(chain.into_iter(), &query(&RUST_MODE), &permit).unwrap();
        assert!(none.locations.is_empty());
        assert_eq!(none.source_note(), None);
    }
}
