//! Generic generated entry buffers: immutable facts, window search and previews.
mod chrome;
mod publication;
use chrome::EntryChrome;
pub(super) mod speculative;
use super::{
    canvas::{Canvas, Rect},
    keymap::Command,
    motion::{OutlineLevels, PointMotion},
    navigation::{Buffer, BufferKey, DocumentBuffer, Leave, Navigation, OwnedBuffer},
    outline_tree::{
        OutlineTree, TreeDrawing, TreeEntries, TreeGutter, TreeSelection, TreeViewport, TreeWindow,
    },
    preview::{
        AuxiliaryPreview, Landing, PreparationIdentity, PreviewOptions, Request, Target,
        TargetPreparation,
    },
    search_ui::{edit_search_query, insert_query, QueryEdit, QueryInsertion, SearchSelection},
    window::{
        AuxiliaryAllocation, EntryPreviewPlacement, FrameLayout, ResponsivePolicy, WindowRef,
    },
    App, ScreenSize,
};
use crate::position::SourceHint;
use crate::{
    document::{OutlineDocument, Projection},
    mode::MajorMode,
    worker::{WorkerJob, WorkerPermit},
};
use crossterm::event::KeyEvent;
use std::{
    borrow::Cow,
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

/// How often an entry host with outstanding row or acceptance work polls for
/// input while it waits.
pub(super) const ENTRY_WORK_POLL: Duration = Duration::from_millis(16);

pub(super) const ENTRY_GEOMETRY: u16 = 1 << 0;
const ENTRY_THEME: u16 = 1 << 1;
const ENTRY_DISCOVERY: u16 = 1 << 2;
const ENTRY_REFRESH: u16 = 1 << 3;
const ENTRY_BUFFER_REVISION: u16 = 1 << 4;
const ENTRY_QUERY: u16 = 1 << 5;
const ENTRY_PROJECTION: u16 = 1 << 6;
const ENTRY_METADATA: u16 = 1 << 7;
pub(super) const ENTRY_PREVIEW: u16 = 1 << 8;
pub(super) const ENTRY_COLLECTION: u16 = 1 << 9;
// Publication and owner replacement reconcile shared facts and retained style.
// Running job kinds remain armed separately until collection settles them.
pub(super) const ENTRY_DELIVERY: u16 = ENTRY_BUFFER_REVISION | ENTRY_THEME | ENTRY_PREVIEW;

pub(crate) mod path_tree;
mod selection;
use super::selection::{SelectionSession, SelectionSnapshot};
use crate::selection::Candidate;
use selection::ReviewOrigin;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EntryPolicy {
    pub hidden: bool,
    pub no_ignore: bool,
}

/// Modes supply facts; this controller owns filtering, selection and presentation.
pub(crate) trait EntrySource: Sync {
    fn load(
        &self,
        root: &Path,
        policy: EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String>;
    /// Admit usable facts while optional discovery continues under the buffer's
    /// ownership. Sources without progressive discovery simply load once.
    fn load_navigation(
        &self,
        root: &Path,
        policy: EntryPolicy,
        _budget: usize,
        permit: &WorkerPermit,
    ) -> Result<EntryLoad, String> {
        Ok(EntryLoad {
            snapshot: self.load(root, policy, permit)?,
            discovery: None,
        })
    }
    /// Begin a navigation load before the screen size is known, so a
    /// launcher's first read overlaps terminal setup. The returned
    /// continuation finishes it with the viewport's enumeration budget, as
    /// [`EntrySource::load_navigation`] would. Sources without a staged
    /// first step return `None` and load later in one call.
    fn start_navigation(
        &self,
        _root: &Path,
        _policy: EntryPolicy,
        _permit: &WorkerPermit,
    ) -> Result<Option<NavigationContinuation>, String> {
        Ok(None)
    }
    /// A cheap immutable starting snapshot for launchers that can be shown
    /// while the full provider is prepared in the background.
    fn seed(&self, _root: &Path, _policy: EntryPolicy) -> Option<Arc<dyn EntrySnapshot>> {
        None
    }
    /// Facts for a preview whose summary shows `rows` rows. A source may
    /// read only what those rows show; its snapshot then says which heights
    /// it covers ([`EntrySnapshot::covers_rows`]).
    fn load_preview(
        &self,
        root: &Path,
        policy: EntryPolicy,
        _rows: usize,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        self.load(root, policy, permit)
    }
    /// Whether selected entries have local filesystem metadata.
    fn selection_metadata(&self) -> bool {
        false
    }
    /// Resolve the immutable endpoints for an `x d` directory opening.
    fn navigation_roots(
        &self,
        _file_location: &Path,
        _navigation: Option<&crate::resource::NavigationContext>,
        _permit: &WorkerPermit,
    ) -> Result<Option<super::root_policy::RootPolicy>, String> {
        Ok(None)
    }
    fn buffer_path(&self, root: &Path) -> PathBuf {
        root.join("*directory*.org")
    }
}
pub(crate) struct EntryLoad {
    pub snapshot: Arc<dyn EntrySnapshot>,
    pub discovery: Option<WorkerJob<OwnedSnapshot>>,
}
/// The remainder of a started navigation load, given the enumeration budget.
pub(crate) type NavigationContinuation =
    Box<dyn FnOnce(usize, &WorkerPermit) -> Result<EntryLoad, String> + Send>;
pub(crate) trait EntrySnapshot: Send + Sync + std::any::Any {
    fn root(&self) -> &Path;
    /// Ordered directory providers can narrow without replacing their facts.
    fn narrows_directories(&self) -> bool {
        false
    }
    fn prepare_scoped_query(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        _scope: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        self.prepare_query(query, options, permit)
    }
    fn discovery_complete(&self) -> bool {
        true
    }
    /// Whether a preview summary of `rows` rows shows from these facts what
    /// it would show from a complete load; a preview load sized to fewer rows
    /// does not, and the preview loads again for the taller window.
    fn covers_rows(&self, _rows: usize) -> bool {
        true
    }
    /// Owned fact-storage capacity; absence disables speculative retention.
    fn cache_retained_bytes(&self) -> Option<usize> {
        None
    }
    /// Exact fact equality after a fresh policy-aware load, never a hash witness.
    fn same_entries(
        &self,
        _other: &dyn EntrySnapshot,
        _permit: &WorkerPermit,
    ) -> Result<bool, String> {
        Ok(false)
    }
    fn initial_selection(&self) -> Option<&Path> {
        None
    }
    fn prepare(
        &self,
        query: &str,
        budget: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String>;
    /// Optional expensive query facts, independent of presentation geometry.
    fn prepare_query(
        self: Arc<Self>,
        _query: &str,
        _options: EntrySearchOptions,
        _permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EntryRootStart {
    Project,
    Explicit(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EntryLaunch {
    pub(crate) mode: &'static MajorMode,
    pub(crate) invocation_directory: PathBuf,
    pub(crate) root: EntryRootStart,
    pub(crate) pick_startup: Option<PickStartup>,
}

/// A launcher's root resolution and first navigation step, started before
/// terminal setup and consumed once by its opening.
pub(crate) struct LaunchPrefetch {
    policy: EntryPolicy,
    job: WorkerJob<PrefetchedLaunch>,
}

struct PrefetchedLaunch {
    root_policy: Option<super::root_policy::RootPolicy>,
    root: PathBuf,
    started: Option<NavigationContinuation>,
}

impl PrefetchedLaunch {
    fn into_parts(
        self,
    ) -> (
        Option<super::root_policy::RootPolicy>,
        PathBuf,
        Option<NavigationContinuation>,
    ) {
        (self.root_policy, self.root, self.started)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickStartup {
    query: String,
    types: crate::pick::Types,
    preferred: Option<PathBuf>,
    location: Option<crate::navigation_target::PathLocation>,
}

#[derive(Clone)]
struct StartupLocation {
    path: PathBuf,
    hint: SourceHint,
    candidate: Arc<Candidate>,
}

impl EntryLaunch {
    pub(crate) fn with_pick_options(mut self, options: &crate::pick::Options) -> Self {
        let location = options
            .resume
            .as_deref()
            .and_then(crate::navigation_target::path_location);
        let preferred = location
            .as_ref()
            .map(|location| location.path.clone())
            .or_else(|| {
                options
                    .resume
                    .as_ref()
                    .filter(|path| path.is_file())
                    .cloned()
            });
        let query = preferred.as_ref().map_or_else(
            || options.initial_query.clone(),
            |path| {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            },
        );
        self.pick_startup = Some(PickStartup {
            query,
            types: options.types,
            preferred,
            location,
        });
        self
    }

    pub(super) fn admit_seed(&self, nav: &mut Navigation, size: ScreenSize) -> Result<(), String> {
        let source = self
            .mode
            .entries()
            .ok_or_else(|| "Launcher mode does not provide entries".to_owned())?;
        let seed_root = match &self.root {
            EntryRootStart::Project => &self.invocation_directory,
            EntryRootStart::Explicit(root) => root,
        };
        if let Some((key, buffer)) = prepare_seed_provider(
            source,
            self.mode,
            seed_root,
            EntryPolicy::default(),
            self.pick_startup.as_ref(),
            size,
        )? {
            if !nav.switch_buffer(key, buffer, Leave::REPLACE) {
                return Err("Could not install the directory launcher".to_owned());
            }
            if let Some(entries) = nav.app.entries.as_mut() {
                entries.launch_retry = Some(self.clone());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn admit(
        self,
        nav: &mut Navigation,
        size: ScreenSize,
    ) -> Result<Option<Opening>, String> {
        self.admit_prefetched(nav, size, None)
    }

    /// Admit the launcher, finishing the root read its prefetch started.
    pub(super) fn admit_prefetched(
        self,
        nav: &mut Navigation,
        size: ScreenSize,
        prefetch: Option<LaunchPrefetch>,
    ) -> Result<Option<Opening>, String> {
        self.admit_seed(nav, size)?;
        Ok(Opening::start_launcher(
            nav,
            self,
            EntryPolicy::default(),
            size,
            prefetch,
        ))
    }

    /// Start root resolution and the source's first navigation step on a
    /// worker before terminal setup; the launcher's opening finishes it.
    pub(crate) fn prefetch(&self) -> Option<LaunchPrefetch> {
        let source = self.mode.entries()?;
        let launch = self.clone();
        let policy = EntryPolicy::default();
        Some(LaunchPrefetch {
            policy,
            job: WorkerJob::spawn("entry-launch-read", move |permit| {
                let (root_policy, root) = launch.resolve_root(source, permit)?;
                let started = source.start_navigation(&root, policy, permit)?;
                Ok(PrefetchedLaunch {
                    root_policy,
                    root,
                    started,
                })
            }),
        })
    }

    /// The launcher's navigation roots and the root its listing starts at.
    fn resolve_root(
        &self,
        source: &dyn EntrySource,
        permit: &WorkerPermit,
    ) -> Result<(Option<super::root_policy::RootPolicy>, PathBuf), String> {
        let root_policy = permit.trace_task("entry-roots", || {
            source.navigation_roots(&self.invocation_directory.join("*launcher*"), None, permit)
        })?;
        let root = match &self.root {
            EntryRootStart::Project => root_policy.as_ref().map_or_else(
                || self.invocation_directory.clone(),
                |policy| policy.initial_root().to_owned(),
            ),
            EntryRootStart::Explicit(root) => root.clone(),
        };
        Ok((root_policy, root))
    }

    fn with_root(&self, root: PathBuf) -> Self {
        Self {
            root: EntryRootStart::Explicit(root),
            ..self.clone()
        }
    }

    pub(super) fn retry(
        self,
        nav: &mut Navigation,
        policy: EntryPolicy,
        size: ScreenSize,
    ) -> Option<Opening> {
        if let Some(entries) = nav.app.entries.as_mut() {
            entries.begin_launcher_retry();
        }
        Opening::start_launcher(nav, self, policy, size, None)
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EntrySearchOptions {
    pub(crate) scope: crate::search_pattern::syntax::MatchScope,
    pub(crate) occurrences: bool,
    pub(crate) collect: bool,
    pub(crate) projects_only: bool,
}
pub(crate) trait EntryQuery: Send + Sync {
    fn cache_retained_bytes(&self) -> Option<usize> {
        None
    }
    fn containing_file(&self, _candidate: &Candidate) -> Option<Arc<Candidate>> {
        None
    }

    fn preview_search(&self) -> Option<Arc<super::preview::PreviewSearchQuery>> {
        None
    }
    fn preview_placement(&self) -> EntryPreviewPlacement {
        EntryPreviewPlacement::Responsive
    }
    fn status(&self) -> &str {
        ""
    }
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String>;
}
struct LegacyQuery {
    snapshot: OwnedSnapshot,
    query: String,
}
impl EntryQuery for LegacyQuery {
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let _ = columns;
        self.snapshot.prepare(&self.query, budget, selected, permit)
    }
}
pub(crate) struct EntryRow {
    pub candidate: Option<Arc<Candidate>>,
    pub text: String,
    pub highlights: Vec<(usize, usize)>,
    pub level: usize,
    /// A query match, independently of whether this row is selectable context.
    pub matched: bool,
    pub target: Option<(PathBuf, bool)>,
    pub location: Option<SourceHint>,
    pub gutter: TreeGutter,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) struct PickAuthority {
    revision: u64,
    query: u64,
    refresh: u64,
    focus: usize,
}
pub(crate) struct EntryProjection {
    /// Rows before this boundary are available only through explicit pointer selection.
    pub keyboard_start_row: usize,
    /// The face of match spans on rows other than the selected one, which
    /// takes `isearch`: directory listings shade theirs.
    pub match_face: crate::tui::faces::FaceId,
    pub rows: Vec<EntryRow>,
    pub matched: usize,
    pub partial: bool,
    pub overflow: bool,
    pub selected: Option<PathBuf>,
}
impl EntryProjection {
    fn prefer_initial(&mut self, initial: PathBuf) {
        if self.rows.iter().any(|row| {
            row.target
                .as_ref()
                .is_some_and(|target| target.0 == initial)
        }) {
            self.selected = Some(initial);
        }
    }
}
impl OutlineLevels for EntryProjection {
    fn entry_count(&self) -> usize {
        self.rows.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self.rows[entry].level
    }
}
impl TreeEntries for EntryProjection {
    fn styled_row(&self, entry: usize) -> &str {
        &self.rows[entry].text
    }
    fn source_anchor(&self, _entry: usize) -> Option<usize> {
        // These rows carry entry identities, not proved source-text positions.
        None
    }
    fn prepared_matches(&self, entry: usize) -> Option<&[(usize, usize)]> {
        Some(&self.rows[entry].highlights)
    }
    fn match_face(&self) -> super::faces::FaceId {
        self.match_face
    }
    fn gutter(&self, entry: usize) -> TreeGutter {
        self.rows[entry].gutter
    }
}
impl EntrySnapshot for crate::directory::Facts {
    fn root(&self) -> &Path {
        &self.root
    }
    fn discovery_complete(&self) -> bool {
        self.discovery_complete
    }
    fn covers_rows(&self, rows: usize) -> bool {
        crate::directory::Facts::covers_rows(self, rows)
    }
    fn cache_retained_bytes(&self) -> Option<usize> {
        self.reusable_retained_bytes()
    }
    fn same_entries(
        &self,
        other: &dyn EntrySnapshot,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        let Some(other) = (other as &dyn std::any::Any).downcast_ref::<Self>() else {
            return Ok(false);
        };
        self.same_discovery(other, permit)
    }
    fn initial_selection(&self) -> Option<&Path> {
        Some(&self.root)
    }
    fn prepare(
        &self,
        query: &str,
        budget: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let summary = self.summary(query, budget, selected, permit)?;
        project_directory(self, summary, None, false, permit)
    }
    fn prepare_query(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        let parsed = crate::search_pattern::syntax::DirectoryQuery::parse(query);
        let facts = crate::directory::Facts::prepare_query_view(
            &self,
            &parsed,
            options.scope,
            options.occurrences,
            permit,
        )?;
        let search = match parsed.content {
            crate::search_pattern::syntax::ContentQuery::Active(query) => {
                Some(Arc::new(super::preview::PreviewSearchQuery {
                    query,
                    scope: options.scope,
                }))
            }
            _ => None,
        };
        Ok(Some(Arc::new(DirectoryQueryProjection {
            collect: options.collect,
            search,
            occurrences: options.occurrences,
            snapshot: self,
            facts,
        })))
    }
}

struct DirectoryQueryProjection {
    collect: bool,
    occurrences: bool,
    search: Option<Arc<super::preview::PreviewSearchQuery>>,
    snapshot: Arc<crate::directory::Facts>,
    facts: crate::directory::QueryFacts,
}
impl EntryQuery for DirectoryQueryProjection {
    fn cache_retained_bytes(&self) -> Option<usize> {
        if self.collect || self.search.is_some() || self.occurrences {
            return None;
        }
        self.facts.cache_retained_bytes()
    }
    fn containing_file(&self, candidate: &Candidate) -> Option<Arc<Candidate>> {
        (!matches!(candidate.target, crate::selection::Target::Directory(_)))
            .then(|| candidate.containing_file())
    }
    fn preview_search(&self) -> Option<Arc<super::preview::PreviewSearchQuery>> {
        self.search.clone()
    }
    fn preview_placement(&self) -> EntryPreviewPlacement {
        if self.facts.pending_content() || self.facts.content_scope().is_some() {
            EntryPreviewPlacement::Above
        } else {
            EntryPreviewPlacement::Responsive
        }
    }
    fn status(&self) -> &str {
        if self.facts.pending_content() {
            " · enter content query"
        } else {
            match self.facts.content_scope() {
                Some(crate::search_pattern::syntax::MatchScope::Line) if self.occurrences => {
                    " · line content · occurrences"
                }
                Some(crate::search_pattern::syntax::MatchScope::File) if self.occurrences => {
                    " · whole-file content · occurrences"
                }
                Some(crate::search_pattern::syntax::MatchScope::Line) => " · line content",
                Some(crate::search_pattern::syntax::MatchScope::File) => " · whole-file content",
                None => "",
            }
        }
    }
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        if self.occurrences && self.facts.content_scope().is_some() {
            return project_occurrences(
                &self.snapshot,
                &self.facts,
                self.collect,
                budget,
                selected,
                permit,
            );
        }
        let summary =
            self.facts
                .project_reusing(&self.snapshot, budget, columns, selected, permit)?;
        project_directory(
            &self.snapshot,
            summary,
            Some(&self.facts),
            self.collect,
            permit,
        )
    }
}
fn project_occurrences(
    snapshot: &crate::directory::Facts,
    query: &crate::directory::QueryFacts,
    collect: bool,
    budget: usize,
    selected: Option<&Path>,
    permit: &WorkerPermit,
) -> Result<EntryProjection, String> {
    let mut rows = Vec::new();
    let mut matched = 0;
    let mut syntax_bytes = 0;
    let syntax = super::faces::settings().syntax_theme;
    for (entry, hits) in query.content_groups() {
        permit.check()?;
        let path = snapshot.path(entry);
        let icon = crate::mode::listing_icon(&path, false);
        let prefix_width = icon.glyph.chars().count() + 1;
        let file_level = hits.len() == 1 && hits[0].file_level;
        rows.push(EntryRow {
            candidate: collect.then(|| {
                crate::directory::candidate_for(path.clone(), None, snapshot.relative_label(entry))
            }),
            text: format!(
                "{}{} {}\x1b[0m",
                icon.face,
                icon.glyph,
                snapshot.relative_label(entry)
            ),
            highlights: query
                .relative_highlights(snapshot, entry)
                .into_iter()
                .map(|(start, end)| (start + prefix_width, end + prefix_width))
                .collect(),
            level: 0,
            matched: file_level,
            target: Some((path.clone(), false)),
            location: file_level.then(|| SourceHint {
                stamp: hits[0].stamp.clone(),
                byte: hits[0].byte,
            }),
            gutter: TreeGutter::default(),
        });
        if file_level {
            matched += 1;
            continue;
        }
        for hit in hits {
            permit.check()?;
            let mut text = String::new();
            let mut highlights = Vec::new();
            crate::directory::append_content_excerpt(
                &mut text,
                &mut highlights,
                hit,
                2,
                &mut syntax_bytes,
                syntax,
                permit,
            );
            rows.push(EntryRow {
                candidate: collect.then(|| {
                    crate::directory::candidate_for(
                        path.clone(),
                        Some(SourceHint {
                            stamp: hit.stamp.clone(),
                            byte: hit.byte,
                        }),
                        format!(
                            "{}:{} (byte {})",
                            snapshot.relative_label(entry),
                            hit.line,
                            hit.byte
                        ),
                    )
                }),
                text,
                highlights,
                level: 1,
                matched: true,
                target: Some((path.clone(), false)),
                location: Some(SourceHint {
                    stamp: hit.stamp.clone(),
                    byte: hit.byte,
                }),
                gutter: TreeGutter::default(),
            });
            matched += 1;
        }
    }
    let selected = selected
        .filter(|path| {
            rows.iter()
                .any(|row| row.target.as_ref().is_some_and(|target| target.0 == *path))
        })
        .map(Path::to_owned)
        .or_else(|| {
            rows.first()
                .and_then(|row| row.target.as_ref().map(|target| target.0.clone()))
        });
    Ok(EntryProjection {
        keyboard_start_row: 0,
        match_face: crate::tui::faces::DIRECTORY_SEARCH_MATCH,
        overflow: rows.len() > budget,
        rows,
        matched,
        partial: query.partial(),
        selected,
    })
}
fn project_directory(
    facts: &crate::directory::Facts,
    summary: crate::directory::Summary,
    query: Option<&crate::directory::QueryFacts>,
    collect: bool,
    permit: &WorkerPermit,
) -> Result<EntryProjection, String> {
    let mut rows = Vec::with_capacity(summary.rows.len());
    for row in summary.rows {
        permit.check()?;
        let target = match row.kind {
            crate::directory::RowKind::Root
            | crate::directory::RowKind::Match
            | crate::directory::RowKind::Context => row.entry.and_then(|id| {
                let path = facts.path(id);
                match facts.kind(id) {
                    crate::directory::EntryKind::Directory => Some((path, true)),
                    crate::directory::EntryKind::File => Some((path, false)),
                    crate::directory::EntryKind::Symlink => {
                        std::fs::metadata(&path).ok().and_then(|metadata| {
                            if metadata.is_dir() {
                                Some((path, true))
                            } else if metadata.is_file() {
                                Some((path, false))
                            } else {
                                None
                            }
                        })
                    }
                    crate::directory::EntryKind::Other => None,
                }
            }),
            crate::directory::RowKind::Unlisted(_) | crate::directory::RowKind::Unexplored => None,
        };
        rows.push(EntryRow {
            candidate: collect
                .then(|| {
                    target.as_ref().map(|(path, directory)| {
                        if *directory {
                            return crate::directory::directory_candidate_for(
                                path.clone(),
                                crate::paths::display_path(path),
                            );
                        }
                        let hit = row
                            .entry
                            .and_then(|entry| query.and_then(|query| query.content(entry)));
                        let location = hit.filter(|hit| !hit.file_level).map(|hit| SourceHint {
                            stamp: hit.stamp.clone(),
                            byte: hit.byte,
                        });
                        crate::directory::candidate_for(
                            path.clone(),
                            location,
                            crate::paths::display_path(path),
                        )
                    })
                })
                .flatten(),
            matched: matches!(row.kind, crate::directory::RowKind::Match),
            target,
            text: row.text,
            highlights: row.highlights,
            level: row.depth,
            location: query
                .and_then(|query| query.content(row.entry?))
                .map(|hit| SourceHint {
                    stamp: hit.stamp.clone(),
                    byte: hit.byte,
                }),
            gutter: TreeGutter::default(),
        });
    }
    Ok(EntryProjection {
        keyboard_start_row: 1,
        match_face: crate::tui::faces::DIRECTORY_SEARCH_MATCH,
        selected: summary.selected.map(|id| facts.path(id)),
        matched: summary.matched,
        partial: summary.partial,
        overflow: summary.overflow,
        rows,
    })
}

// A single drain owns all ordinary retirements. The lock covers both enqueue
// and the transition to idle; payload destructors never run while it is held.
const RETIRE_GROUP_LIMIT: usize = 16;

#[derive(Default)]
struct RetirementBatch {
    state: Mutex<RetirementBatchState>,
    #[cfg(test)]
    before_idle: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[derive(Default)]
struct RetirementBatchState {
    running: bool,
    values: VecDeque<Box<dyn Send>>,
}

struct RetirementDrain {
    batch: Arc<RetirementBatch>,
    armed: bool,
}

#[cfg(test)]
thread_local! {
    static TEST_RETIREMENT_BATCH: std::cell::RefCell<Option<Arc<RetirementBatch>>> = const { std::cell::RefCell::new(None) };
    static TEST_RETIREMENT_CONTENTION: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
}

impl RetirementBatch {
    fn enqueue(self: &Arc<Self>, value: impl Send + 'static) {
        #[cfg(test)]
        let mut state = if let Some(sender) = TEST_RETIREMENT_CONTENTION.take() {
            match self.state.try_lock() {
                Ok(state) => state,
                Err(std::sync::TryLockError::WouldBlock) => {
                    sender.send(()).unwrap();
                    self.state.lock().unwrap_or_else(|e| e.into_inner())
                }
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            }
        } else {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        };
        #[cfg(not(test))]
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.values.push_back(Box::new(value));
        if state.running {
            return;
        }
        state.running = true;
        drop(state);
        let drain = RetirementDrain {
            batch: Arc::clone(self),
            armed: true,
        };
        drop(WorkerJob::spawn("entry-retire", move |_| {
            drain.run();
            Ok(())
        }));
    }
}

impl RetirementDrain {
    fn run(mut self) {
        loop {
            let mut state = self.batch.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.values.is_empty() {
                #[cfg(test)]
                if let Some(hook) = self.batch.before_idle.lock().unwrap().take() {
                    hook();
                }
                state.running = false;
                self.armed = false;
                return;
            }
            let count = state.values.len().min(RETIRE_GROUP_LIMIT);
            let group: Vec<_> = state.values.drain(..count).collect();
            drop(state);
            drop(group);
        }
    }
}

impl Drop for RetirementDrain {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // A rejected pool submission drops its closure on the submitter, as
        // the original retirement path did. Release queued values outside the
        // lock and leave later enqueues free to start a new drain.
        let values = {
            let mut state = self.batch.state.lock().unwrap_or_else(|e| e.into_inner());
            state.running = false;
            std::mem::take(&mut state.values)
        };
        drop(values);
    }
}

// Retired projections and the final discovery owner release their bulk storage
// on workers, including cancellation and stale-result paths.
fn retire<T: Send + 'static>(value: T) {
    if WorkerPermit::current().is_some() {
        drop(value);
        return;
    }
    #[cfg(test)]
    if let Some(batch) = TEST_RETIREMENT_BATCH.with(|batch| batch.borrow().clone()) {
        batch.enqueue(value);
        return;
    }
    static BATCH: OnceLock<Arc<RetirementBatch>> = OnceLock::new();
    BATCH
        .get_or_init(|| Arc::new(RetirementBatch::default()))
        .enqueue(value);
}

#[cfg(test)]
pub(crate) fn retirement_submission_burst(check: impl FnOnce()) {
    struct Probe(std::sync::mpsc::Sender<bool>);
    impl Drop for Probe {
        fn drop(&mut self) {
            self.0.send(WorkerPermit::current().is_some()).unwrap();
        }
    }
    struct Held {
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }
    impl Drop for Held {
        fn drop(&mut self) {
            self.entered.send(()).unwrap();
            self.release.recv_timeout(Duration::from_secs(3)).unwrap();
        }
    }
    struct BatchOverride;
    impl Drop for BatchOverride {
        fn drop(&mut self) {
            TEST_RETIREMENT_BATCH.take();
        }
    }
    let batch = Arc::new(RetirementBatch::default());
    TEST_RETIREMENT_BATCH.set(Some(batch));
    let _override = BatchOverride;
    let (entered, started) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    retire(Held {
        entered,
        release: held,
    });
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    let (send, received) = std::sync::mpsc::channel();
    for _ in 0..40 {
        retire(Probe(send.clone()));
    }
    retire((vec![0_u8; 1024 * 1024], Probe(send)));
    check();
    release.send(()).unwrap();
    for _ in 0..41 {
        assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
    }
}

#[derive(Default)]
struct RetirementOptions<'a> {
    owner: Option<&'a mut Vec<WorkerJob<()>>>,
    #[cfg(test)]
    gate: Option<Box<dyn FnOnce() + Send>>,
}

fn retire_with_options<T: Send + 'static>(value: T, options: RetirementOptions<'_>) {
    let owned = options.owner.is_some();
    if !owned && WorkerPermit::current().is_some() {
        drop(value);
        return;
    }
    let work = move |permit: &WorkerPermit| {
        #[cfg(test)]
        if let Some(gate) = options.gate {
            gate();
        }
        if owned && permit.cancelled() {
            // Only an owner's shutdown skips pending destruction. Once a Rust
            // destructor starts it runs normally; the UI never joins it.
            std::mem::forget(value);
        } else {
            drop(value);
        }
        Ok(())
    };
    if let Some(owner) = options.owner {
        // Disposal must survive any finite open deadline, including time spent
        // waiting to run. Its owner alone decides when shutdown cancels it.
        owner.push(WorkerJob::spawn_service("entry-retire", work));
    } else {
        drop(WorkerJob::spawn("entry-retire", work));
    }
}

/// The shared retirement path with an optional successful-presentation fence.
/// Pending values are unreachable UI state; shutdown may abandon them rather
/// than destroy them synchronously when no replacement frame can be presented.
#[derive(Default)]
pub(in crate::tui) struct Retirement<T: Default + Send + 'static> {
    pending: Option<T>,
    jobs: Vec<WorkerJob<()>>,
    #[cfg(test)]
    pub(in crate::tui) gate: Option<Box<dyn FnOnce() + Send>>,
}
impl<T: Default + Send + 'static> Retirement<T> {
    pub(in crate::tui) fn pending(&mut self) -> &mut T {
        self.pending.get_or_insert_with(T::default)
    }

    pub(in crate::tui) fn after_present(&mut self) {
        self.jobs.retain(|job| job.poll().is_none());
        if let Some(value) = self.pending.take() {
            retire_with_options(
                value,
                RetirementOptions {
                    owner: Some(&mut self.jobs),
                    #[cfg(test)]
                    gate: self.gate.take(),
                },
            );
        }
    }
}
impl<T: Default + Send + 'static> Drop for Retirement<T> {
    fn drop(&mut self) {
        std::mem::forget(self.pending.take());
        // WorkerJob Drop cancels without joining. No finite deadline owns these
        // jobs, so ordinary presentation polling cannot discard their payloads.
    }
}
/// Bulk values keep worker retirement ownership even while a ready result is
/// queued, cancelled or rejected. Taking a value is reserved for valid adoption.
pub(in crate::tui) struct Retired<T: Send + 'static>(Option<T>);
impl<T: Send + 'static> Retired<T> {
    pub(in crate::tui) fn new(value: T) -> Self {
        Self(Some(value))
    }
    pub(in crate::tui) fn into_inner(mut self) -> T {
        self.0.take().expect("live retired value")
    }
}
impl<T: Send + 'static> std::ops::Deref for Retired<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().expect("live retired value")
    }
}
/// A sole owner may update a retired value in place, as a window renders
/// into its own unshared rows.
impl<T: Send + 'static> std::ops::DerefMut for Retired<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect("live retired value")
    }
}
impl<T: Send + 'static> Drop for Retired<T> {
    fn drop(&mut self) {
        if let Some(value) = self.0.take() {
            retire(value);
        }
    }
}
impl Drop for EntryProjection {
    fn drop(&mut self) {
        if !self.rows.is_empty() {
            retire(std::mem::take(&mut self.rows));
        }
    }
}
#[derive(Clone)]
pub(crate) struct OwnedSnapshot(Arc<Retired<SnapshotOwner>>);
struct SnapshotOwner {
    snapshot: Arc<dyn EntrySnapshot>,
    labels: chrome::LabelCache,
}
impl OwnedSnapshot {
    pub(crate) fn new(snapshot: Arc<dyn EntrySnapshot>) -> Self {
        Self(Arc::new(Retired::new(SnapshotOwner {
            snapshot,
            labels: Default::default(),
        })))
    }
}
impl std::ops::Deref for OwnedSnapshot {
    type Target = Arc<dyn EntrySnapshot>;
    fn deref(&self) -> &Self::Target {
        &self.0 .0.as_ref().expect("live entry snapshot").snapshot
    }
}

struct SharedEntries {
    revision: u64,
    revision_context: Option<crate::event_trace::Context>,
    revision_reason: publication::Reason,
    refresh_generation: u64,
    snapshot: OwnedSnapshot,
    policy: EntryPolicy,
    discovery: Option<WorkerJob<OwnedSnapshot>>,
    discovery_error: Option<String>,
}
/// Buffer-local immutable discovery authority; queries never share request tickets.
pub(super) struct EntryBuffer {
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    root_policy: Option<super::root_policy::RootPolicy>,
    current: Mutex<SharedEntries>,
    generation: std::sync::atomic::AtomicU64,
}
struct Prepared {
    chrome: Option<Arc<Retired<EntryChrome>>>,
    revision: u64,
    generation: u64,
    projection: EntryProjection,
    selectable: Vec<usize>,
    matches: Vec<usize>,
    keyboard_start: usize,
    selected: usize,
    collection_status: String,
}
#[derive(Clone)]
struct EntryIdentity {
    path: PathBuf,
    location: Option<SourceHint>,
    matched: bool,
}
impl Prepared {
    fn new(revision: u64, projection: EntryProjection) -> Self {
        let selectable: Vec<_> = projection
            .rows
            .iter()
            .enumerate()
            .filter_map(|(row, value)| value.target.as_ref().map(|_| row))
            .collect();
        let matches = selectable
            .iter()
            .enumerate()
            .filter_map(|(index, row)| projection.rows[*row].matched.then_some(index))
            .collect();
        let keyboard_start = selectable
            .iter()
            .position(|row| *row >= projection.keyboard_start_row)
            .unwrap_or(selectable.len());
        let selected = projection
            .selected
            .as_ref()
            .and_then(|path| {
                selectable.iter().position(|row| {
                    projection.rows[*row]
                        .target
                        .as_ref()
                        .is_some_and(|target| target.0.as_os_str() == path.as_os_str())
                })
            })
            .unwrap_or(keyboard_start);
        let mut prepared = Self {
            chrome: None,
            revision,
            generation: 0,
            collection_status: String::new(),
            projection,
            selectable,
            matches,
            keyboard_start,
            selected,
        };
        prepared.prefer_identity(None);
        prepared
    }
    fn prefer_identity(&mut self, preferred: Option<&EntryIdentity>) {
        let path = preferred
            .map(|value| &value.path)
            .or(self.projection.selected.as_ref());
        let Some(path) = path else { return };
        let matching = preferred.is_none_or(|value| value.matched);
        let desired = preferred.and_then(|value| value.location.as_ref());
        let found = self
            .selectable
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let value = &self.projection.rows[*row];
                // A protected root is valid only when the producer explicitly
                // retained it. A new query must not revive its old context
                // selection after root eligibility has changed.
                if *row < self.projection.keyboard_start_row
                    && self.projection.selected.as_ref() != Some(path)
                {
                    return None;
                }
                if value
                    .target
                    .as_ref()
                    .is_none_or(|target| target.0.as_os_str() != path.as_os_str())
                    || value.matched != matching
                {
                    return None;
                }
                let distance = match (&value.location, desired) {
                    (Some(location), Some(desired)) if location.stamp == desired.stamp => {
                        location.byte.abs_diff(desired.byte)
                    }
                    _ => 0,
                };
                Some((distance, index))
            })
            .min();
        if let Some((_, index)) = found {
            self.selected = index;
        }
    }
}
impl Prepared {
    fn prepare_chrome(
        mut self,
        snapshot: &OwnedSnapshot,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        self.chrome = Some(Arc::new(Retired::new(EntryChrome::prepare(
            snapshot.root(),
            &self.projection.rows,
            &snapshot.0 .0.as_ref().expect("live entry snapshot").labels,
            permit,
        )?)));
        Ok(self)
    }
}
#[derive(Clone, PartialEq, Eq)]
struct QueryKey {
    directory_scope: Option<std::ffi::OsString>,
    revision: u64,
    query: String,
    options: EntrySearchOptions,
}
#[derive(Clone)]
struct OwnedQuery(Arc<Retired<Arc<dyn EntryQuery>>>);
impl OwnedQuery {
    fn cache_retained_bytes(&self) -> Option<usize> {
        self.0
             .0
            .as_ref()
            .expect("live entry query")
            .cache_retained_bytes()
    }
    fn containing_file(&self, candidate: &Candidate) -> Option<Arc<Candidate>> {
        self.0
             .0
            .as_ref()
            .expect("live entry query")
            .containing_file(candidate)
    }
    fn preview_search(&self) -> Option<Arc<super::preview::PreviewSearchQuery>> {
        self.0
             .0
            .as_ref()
            .expect("live entry query")
            .preview_search()
    }
    fn new(value: Arc<dyn EntryQuery>) -> Self {
        Self(Arc::new(Retired::new(value)))
    }
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        self.0
             .0
            .as_ref()
            .expect("live entry query")
            .project(budget, columns, selected, permit)
    }
    fn status(&self) -> &str {
        self.0 .0.as_ref().expect("live entry query").status()
    }
    fn preview_placement(&self) -> EntryPreviewPlacement {
        self.0
             .0
            .as_ref()
            .expect("live entry query")
            .preview_placement()
    }
}
/// Immutable geometry and selection captured before query work begins. Both
/// the fused first projection and later geometry-only requests use this path.
struct ProjectionRequest {
    snapshot: OwnedSnapshot,
    revision: u64,
    generation: u64,
    size: (usize, usize),
    selected: Option<EntryIdentity>,
    initial: Option<PathBuf>,
    collection: Option<SelectionSnapshot>,
}
impl ProjectionRequest {
    fn prepare(self, facts: &OwnedQuery, permit: &WorkerPermit) -> Result<Prepared, String> {
        let mut projection = facts.project(
            self.size.1.max(1),
            self.size.0,
            self.selected.as_ref().map(|value| value.path.as_path()),
            permit,
        )?;
        if let Some(initial) = self.initial {
            projection.prefer_initial(initial);
        }
        let mut prepared =
            Prepared::new(self.revision, projection).prepare_chrome(&self.snapshot, permit)?;
        if let Some(collection) = &self.collection {
            prepared.decorate_selection(collection);
        }
        prepared.prefer_identity(self.selected.as_ref());
        prepared.generation = self.generation;
        Ok(prepared)
    }
}
struct Queried {
    revision: u64,
    generation: u64,
    facts: OwnedQuery,
    projection_generation: u64,
    projection: Result<Retired<Prepared>, String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum EntryPresentation {
    #[default]
    Navigation,
    Preview,
}

#[derive(Default)]
struct EntryProviderOptions {
    host: Option<WindowRef>,
    presentation: EntryPresentation,
    picker: Option<super::buffer::PickerRows>,
    root_policy: Option<super::root_policy::RootPolicy>,
    invocation: EntryInvocation,
    pick_startup: Option<PickStartup>,
}

pub(super) struct EntryWindow {
    pub(super) dirty: u16,
    delivered_generation: u64,
    refresh_ready: Option<OwnedSnapshot>,
    preview_frame_interval: Duration,
    retry_interval: Duration,
    #[cfg(test)]
    work_entries: usize,
    #[cfg(test)]
    geometry_entries: usize,
    #[cfg(test)]
    collection_entries: usize,
    #[cfg(test)]
    fitted_entries: usize,
    collection: Option<SelectionSnapshot>,
    pending_selection: Option<Command>,
    review_origin: Option<ReviewOrigin>,
    collection_status: String,
    collection_error: Option<String>,
    validation_revision: u64,
    buffer: Arc<EntryBuffer>,
    snapshot: OwnedSnapshot,
    revision: u64,
    query: String,
    input_cursor: usize,
    projection: EntryProjection,
    selectable: Vec<usize>,
    matches: Vec<usize>,
    keyboard_start: usize,
    selected: usize,
    preferred_target: Option<EntryIdentity>,
    startup_location: Option<StartupLocation>,
    tree: OutlineTree,
    job: Option<WorkerJob<Retired<Prepared>>>,
    query_job: Option<WorkerJob<Queried>>,
    query_key: Option<QueryKey>,
    query_facts: Option<OwnedQuery>,
    startup_query_error: Option<String>,
    query_generation: u64,
    projection_generation: u64,
    search_options: EntrySearchOptions,
    refresh: Option<WorkerJob<OwnedSnapshot>>,
    refresh_revision: u64,
    refresh_generation: u64,
    /// The height of the last preview load started on the refresh slot;
    /// zero when none was.
    preview_rows_requested: usize,
    previewing: bool,
    preview_placement: EntryPreviewPlacement,
    refresh_policy: EntryPolicy,
    size: (usize, usize),
    fitted_layout: Option<FrameLayout>,
    preview: AuxiliaryPreview,
    preview_rect: Rect,
    preview_above: bool,
    accepting: bool,
    pending_accept: bool,
    notice: String,
    notice_is_error: bool,
    notice_is_match_count: bool,
    show_root_preview: bool,
    presentation: EntryPresentation,
    modeline: super::modeline::ModelineCache,
    selection_work: Box<EntrySelection>,
    root_path: crate::paths::DirectoryPathLabel,
    selection_label: String,
    metadata_path: Option<PathBuf>,
    metadata_revision: u64,
    metadata_job: Option<WorkerJob<super::file_info::SelectionInfo>>,
    metadata_details: String,
    theme: u64,
    pointer_generation: u64,
    pointer_presentation: super::entry_pointer::Presentation,
    publication: publication::Evidence,
    opening_pending: bool,
    unprepared: bool,
    invocation: EntryInvocation,
    launch_retry: Option<EntryLaunch>,
    pick_types: Option<crate::pick::Types>,
    root_zoomed: bool,
    keep_initial_focus: bool,
    directory_scope: Option<PathBuf>,
    scope_history: Vec<EntryScope>,
    direct_accept: Option<PathBuf>,
    reset_tree_focus: bool,
}

const MAX_PENDING_SELECTION: usize = 256;

struct DeferredSelection {
    intent: super::search_ui::SelectionIntent,
    definition_generation: u64,
    context: Option<crate::event_trace::Context>,
}
/// Cold window-local input state; the window still carries one pointer.
struct EntrySelection {
    chrome: Arc<Retired<EntryChrome>>,
    pending: VecDeque<DeferredSelection>,
    carried: Option<EntryIdentity>,
    domain: Option<SelectionDomain>,
    definition: SelectionDefinition,
    definition_generation: u64,
}
impl EntrySelection {
    fn new(chrome: Arc<Retired<EntryChrome>>) -> Self {
        Self {
            chrome,
            pending: VecDeque::new(),
            carried: None,
            domain: None,
            definition: SelectionDefinition::default(),
            definition_generation: 0,
        }
    }
}

/// Semantic identity survives replacement of nullable query job keys.
#[derive(Default)]
struct SelectionDefinition {
    query: String,
    options: EntrySearchOptions,
    scope: Option<PathBuf>,
}

/// The domain of accepted rows, distinct from the pending request's key.
/// Text-query movement may carry identity; option/scope movement must wait.
struct SelectionDomain {
    options: EntrySearchOptions,
    policy: EntryPolicy,
    scope: Option<std::ffi::OsString>,
}

#[derive(Clone)]
struct EntryScope {
    directory: Option<PathBuf>,
    query: String,
    cursor: usize,
    focus: Option<EntryIdentity>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum EntryInvocation {
    #[default]
    Buffer,
    Launcher,
}
impl EntryWindow {
    pub(super) fn from_snapshot(
        source: &'static dyn EntrySource,
        mode: &'static MajorMode,
        snapshot: OwnedSnapshot,
        policy: EntryPolicy,
        root_policy: Option<super::root_policy::RootPolicy>,
    ) -> Self {
        // An unopened seed has no prepared rows yet. Its lexical label is replaced
        // atomically with the first worker-prepared projection and chrome.
        let chrome = Arc::new(Retired::new(EntryChrome::seed(snapshot.root())));
        let root_path = crate::paths::DirectoryPathLabel::new(
            snapshot.root(),
            root_policy
                .as_ref()
                .and_then(|policy| policy.project_root.as_deref()),
        );
        Self {
            collection: None,
            dirty: ENTRY_GEOMETRY | ENTRY_DELIVERY | ENTRY_DISCOVERY,
            delivered_generation: 0,
            refresh_ready: None,
            preview_frame_interval: super::frame_rate::FrameRate::Fps60.interval(),
            retry_interval: ENTRY_WORK_POLL,
            #[cfg(test)]
            work_entries: 0,
            #[cfg(test)]
            geometry_entries: 0,
            #[cfg(test)]
            collection_entries: 0,
            #[cfg(test)]
            fitted_entries: 0,
            pending_selection: None,
            review_origin: None,
            collection_status: String::new(),
            collection_error: None,
            validation_revision: 0,
            selection_work: Box::new(EntrySelection::new(chrome)),
            root_path,
            selection_label: String::new(),
            modeline: Default::default(),
            metadata_path: None,
            metadata_revision: 0,
            metadata_job: None,
            metadata_details: String::new(),
            buffer: Arc::new(EntryBuffer {
                source,
                mode,
                root_policy,
                generation: std::sync::atomic::AtomicU64::new(0),
                current: Mutex::new(SharedEntries {
                    revision: 0,
                    revision_context: crate::event_trace::current(),
                    revision_reason: publication::Reason::Open,
                    refresh_generation: 0,
                    snapshot: snapshot.clone(),
                    policy,
                    discovery: None,
                    discovery_error: None,
                }),
            }),
            snapshot,
            revision: 0,
            query: String::new(),
            input_cursor: 0,
            projection: EntryProjection {
                keyboard_start_row: 1,
                match_face: crate::tui::faces::SEARCH_MATCH,
                rows: Vec::new(),
                matched: 0,
                partial: false,
                overflow: false,
                selected: None,
            },
            selectable: Vec::new(),
            matches: Vec::new(),
            keyboard_start: 0,
            selected: 0,
            preferred_target: None,
            startup_location: None,
            tree: OutlineTree::new(0),
            job: None,
            query_job: None,
            query_key: None,
            query_facts: None,
            startup_query_error: None,
            query_generation: 0,
            projection_generation: 0,
            search_options: EntrySearchOptions::default(),
            refresh: None,
            refresh_revision: 0,
            refresh_generation: 0,
            preview_rows_requested: 0,
            previewing: true,
            preview_placement: EntryPreviewPlacement::Responsive,
            refresh_policy: policy,
            size: (0, 0),
            fitted_layout: None,
            preview: {
                let mut preview = AuxiliaryPreview::new(PreviewOptions::FIND_FILE);
                preview.set_readiness(super::preview::PreviewReadiness::Asynchronous);
                preview
            },
            preview_above: false,
            preview_rect: Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            accepting: false,
            pending_accept: false,
            notice: String::new(),
            notice_is_error: false,
            notice_is_match_count: false,
            show_root_preview: false,
            presentation: EntryPresentation::Navigation,
            theme: super::faces::generation(),
            pointer_generation: 0,
            pointer_presentation: Default::default(),
            publication: publication::Evidence::new(crate::event_trace::current()),
            opening_pending: false,
            unprepared: false,
            invocation: EntryInvocation::Buffer,
            launch_retry: None,
            pick_types: None,
            root_zoomed: false,
            keep_initial_focus: false,
            directory_scope: None,
            scope_history: Vec::new(),
            direct_accept: None,
            reset_tree_focus: true,
        }
    }
    /// Seed a fresh generated menu before its first preparation is scheduled.
    pub(super) fn with_initial_query(mut self, query: String) -> Self {
        debug_assert!(self.job.is_none() && self.query_job.is_none());
        self.input_cursor = query.len();
        self.query = query;
        self
    }
    pub(super) fn set_source_layout(&mut self, defaults: super::line_wrap::Defaults) {
        if self.preview.source_layout() != defaults {
            self.dirty |= ENTRY_PREVIEW;
        }
        self.preview.set_source_layout(defaults);
    }

    /// One field gates all optional entry work, including metadata and retries.
    pub(super) fn pending(&self) -> bool {
        self.dirty != 0
    }

    pub(super) fn frame_work(&self) -> u32 {
        if self.pending() {
            super::frame_state::PREVIEW_READY_DIRTY
        } else {
            0
        }
    }

    /// Selected, parked and paced hosts share this fitting/adoption boundary.
    pub(super) fn poll_fitted(&mut self, layout: FrameLayout, interval: Duration) -> bool {
        #[cfg(test)]
        {
            self.fitted_entries += 1;
        }
        self.set_preview_frame_interval(interval);
        self.fit(layout);
        self.poll()
    }

    #[cfg(test)]
    pub(super) fn admissions_for_test(&self) -> (usize, usize, usize, usize) {
        (
            self.work_entries,
            self.geometry_entries,
            self.collection_entries,
            self.fitted_entries,
        )
    }

    #[cfg(test)]
    pub(super) fn set_metadata_for_test(
        &mut self,
        job: WorkerJob<super::file_info::SelectionInfo>,
    ) {
        self.metadata_job = Some(job);
        self.dirty |= ENTRY_METADATA;
    }

    #[cfg(test)]
    pub(super) fn wait_metadata_for_test(&mut self) {
        self.metadata_job
            .as_mut()
            .expect("metadata job")
            .wait_ready();
    }

    pub(super) fn attached(&self) -> Self {
        let mut next = Self::from_snapshot(
            self.buffer.source,
            self.buffer.mode,
            self.snapshot.clone(),
            self.refresh_policy,
            None,
        );
        next.set_source_layout(self.preview.source_layout());
        next.buffer = self.buffer.clone();
        next.query = self.query.clone();
        next.search_options = self.search_options;
        next.directory_scope = self.directory_scope.clone();
        next.scope_history = self.scope_history.clone();
        next.direct_accept = None;
        next.search_options.collect = false;
        next.query_key = self.query_facts.as_ref().and(self.query_key.clone());
        next.query_facts = self.query_facts.clone();
        next.startup_query_error = self.startup_query_error.clone();
        next.input_cursor = self.input_cursor;
        next.revision = self.revision;
        next.presentation = self.presentation;
        next.invocation = self.invocation;
        next.root_zoomed = self.root_zoomed;
        next.keep_initial_focus = self.keep_initial_focus;
        next.previewing = self.previewing;
        next.show_root_preview = self.show_root_preview;
        next.notice_is_error = self.notice_is_error;
        next.notice_is_match_count = self.notice_is_match_count;
        next.notice = self.notice.clone();
        next.preview_placement = self.preview_placement;
        next.theme = self.theme;
        next.pointer_generation = self.pointer_generation;
        next.preferred_target = self.preferred_target.clone().or_else(|| {
            (!self.reset_tree_focus || !self.snapshot.narrows_directories())
                .then(|| self.selected_identity())
                .flatten()
        });
        next.startup_location = self.startup_location.clone();
        next
    }
    pub(super) fn root(&self) -> &Path {
        self.snapshot.root()
    }
    /// Entry menus may include their own root as an ordinary previewed choice.
    pub(super) fn show_root_preview(&mut self) {
        self.dirty |= ENTRY_GEOMETRY | ENTRY_PREVIEW;
        self.show_root_preview = true;
    }
    #[cfg(test)]
    pub(super) fn preview_for_test(&mut self) -> &mut AuxiliaryPreview {
        self.dirty |= ENTRY_PREVIEW;
        &mut self.preview
    }

    #[cfg(test)]
    pub(super) fn set_preview_readiness_for_test(
        &mut self,
        readiness: super::preview::PreviewReadiness,
    ) {
        self.preview.set_readiness(readiness);
    }

    /// Publish rows without waiting for the selected preview. Loading the
    /// preview becomes follow-up work outside the interaction; before the
    /// first preview is complete its pane stays empty within the same layout.
    pub(super) fn load_preview_asynchronously(&mut self) {
        self.dirty |= ENTRY_PREVIEW;
        self.preview
            .set_readiness(super::preview::PreviewReadiness::Asynchronous);
    }
    #[cfg(test)]
    pub(super) fn preview_readiness(&self) -> super::preview::PreviewReadiness {
        self.preview.readiness()
    }
    /// Hold progressive discovery open, or end it without a result.
    #[cfg(test)]
    pub(super) fn hold_discovery_for_test(&mut self, held: bool) -> Option<impl Sized> {
        let mut shared = self.buffer.current.lock().unwrap();
        if !held {
            shared.discovery = None;
            self.dirty &= !ENTRY_DISCOVERY;
            return None;
        }
        let (discovery, sender) = WorkerJob::expired_for_test();
        shared.discovery = Some(discovery);
        self.dirty |= ENTRY_DISCOVERY;
        Some(sender)
    }
    #[cfg(test)]
    pub(super) fn preview_load_started_for_test(&self) -> Option<std::time::Instant> {
        self.preview.load_started_for_test()
    }
    /// The context a pending selected-preview publication will carry.
    #[cfg(test)]
    pub(super) fn pending_preview_publication(&self) -> Option<crate::event_trace::Context> {
        self.publication
            .preview_pending()
            .then(|| self.publication.preview_context())
            .flatten()
    }
    #[cfg(test)]
    pub(super) fn acceptance_ready(&self) -> bool {
        self.job.is_none()
            && self.query_job.is_none()
            && self.refresh.is_none()
            && !self.discovery_pending()
    }
    pub(super) fn notice_error(&self) -> Option<&str> {
        self.notice_is_error.then_some(self.notice.as_str())
    }
    pub(super) fn root_policy(&self) -> Option<&super::root_policy::RootPolicy> {
        self.buffer.root_policy.as_ref()
    }
    pub(super) fn selected_target(&self) -> Option<&(PathBuf, bool)> {
        self.selectable
            .get(self.selected)
            .and_then(|row| self.projection.rows[*row].target.as_ref())
    }
    pub(super) fn directory_speculation(
        &self,
        origin: speculative::Key,
    ) -> Option<speculative::DirectoryRef<'_>> {
        if self.snapshot.narrows_directories()
            || self.unprepared
            || self.pending_rows()
            || self.refresh.is_some()
        {
            return None;
        }
        let parent = self.root().parent();
        let child = self.selected_target().and_then(|(path, directory)| {
            (*directory && path != self.root()).then_some(path.as_path())
        });
        if parent.is_none() && child.is_none() {
            return None;
        }
        Some(speculative::DirectoryRef {
            origin,
            parent,
            child,
            policy: EntryPolicy::default(),
            root_policy: self.root_policy(),
            selection: (self.revision, self.projection_generation, self.selected),
            invocation: self.invocation,
        })
    }
    fn active_startup_location(&self) -> Option<&StartupLocation> {
        let location = self.startup_location.as_ref()?;
        self.selected_target()
            .filter(|(path, directory)| !directory && path == &location.path)
            .map(|_| location)
    }
    fn startup_location_pending(&self) -> bool {
        self.startup_location.is_some() && self.active_startup_location().is_none()
    }
    fn selected_identity(&self) -> Option<EntryIdentity> {
        let row = &self.projection.rows[*self.selectable.get(self.selected)?];
        Some(EntryIdentity {
            path: row.target.as_ref()?.0.clone(),
            location: row.location.clone(),
            matched: row.matched,
        })
    }
    fn pending_rows(&self) -> bool {
        self.job.is_some() || self.query_job.is_some() || self.refresh.is_some()
    }
    /// All query producers converge here before scheduling rows. Definition
    /// identity is independent of refresh, revision and projection job keys.
    fn set_query_definition(&mut self) {
        let definition = &mut self.selection_work.definition;
        if definition.query == self.query
            && definition.options == self.search_options
            && definition.scope == self.directory_scope
        {
            return;
        }
        definition.query.clone_from(&self.query);
        definition.options = self.search_options;
        definition.scope.clone_from(&self.directory_scope);
        self.selection_work.definition_generation =
            self.selection_work.definition_generation.wrapping_add(1);
        // Eager disposal preserves the bounded queue's capacity for new input;
        // replay also checks the generation before applying any held intent.
        self.clear_selection_intents();
    }
    /// Lifecycle cancellation clears work without changing semantic identity.
    fn clear_selection_intents(&mut self) {
        self.selection_work.pending.clear();
        self.selection_work.carried = None;
    }
    fn replay_selection_intents(&mut self) {
        while !self.pending_rows() {
            let Some(held) = self.selection_work.pending.pop_front() else {
                break;
            };
            if held.definition_generation != self.selection_work.definition_generation {
                continue;
            }
            let pending_accept = self.pending_accept;
            let _cause = self.publication.enter_for(held.context);
            match held.intent {
                super::search_ui::SelectionIntent::Match(forward) => {
                    self.step_match(forward);
                }
                super::search_ui::SelectionIntent::Endpoint(last) => {
                    self.select_endpoint(last);
                }
                super::search_ui::SelectionIntent::Step { amount, wrap } => {
                    self.step(amount, wrap);
                }
            }
            // Selection issued before RET must not cancel that later RET.
            self.pending_accept |= pending_accept;
        }
    }

    fn projection_request(&self) -> ProjectionRequest {
        ProjectionRequest {
            snapshot: self.snapshot.clone(),
            revision: self.revision,
            generation: self.projection_generation,
            size: self.size,
            selected: self
                .startup_location
                .as_ref()
                .map(|location| EntryIdentity {
                    path: location.path.clone(),
                    location: None,
                    matched: true,
                })
                .or_else(|| self.preferred_target.clone())
                .or_else(|| {
                    (!self.reset_tree_focus || !self.snapshot.narrows_directories())
                        .then(|| self.selected_identity())
                        .flatten()
                }),
            initial: self
                .keep_initial_focus
                .then(|| self.snapshot.initial_selection().map(Path::to_owned))
                .flatten(),
            collection: self.collection.clone(),
        }
    }
    fn schedule(&mut self) {
        self.schedule_for(
            crate::event_trace::current(),
            publication::Reason::Projection,
        );
    }
    fn schedule_for(
        &mut self,
        context: Option<crate::event_trace::Context>,
        reason: publication::Reason,
    ) {
        if self.opening_pending || self.unprepared {
            return;
        }
        self.set_query_definition();
        self.pointer_generation = self.pointer_generation.wrapping_add(1);
        self.projection_generation = self.projection_generation.wrapping_add(1);
        self.job = None;
        self.dirty &= !ENTRY_PROJECTION;
        let changed = self.query_key.as_ref().is_none_or(|key| {
            key.revision != self.revision
                || key.query != self.query
                || key.options != self.search_options
                || key.directory_scope.as_deref()
                    != self.directory_scope.as_ref().map(|path| path.as_os_str())
        });
        let reason = if !self.publication.has_rows() && reason == publication::Reason::Projection {
            publication::Reason::Open
        } else if changed && reason == publication::Reason::Projection {
            publication::Reason::Query
        } else {
            reason
        };
        self.publication.request(context, reason);
        let _cause = self.publication.enter_request();
        if changed {
            let retry_unfiltered = self.startup_query_error.is_some()
                && self
                    .query_key
                    .as_ref()
                    .is_some_and(|key| key.query == self.query);
            self.query_generation = self.query_generation.wrapping_add(1);
            let retired_query = self.query_facts.take();
            if self.snapshot.narrows_directories() {
                self.reset_tree_focus = true;
            }
            let key = QueryKey {
                directory_scope: self
                    .directory_scope
                    .as_ref()
                    .map(|path| path.as_os_str().to_owned()),
                revision: self.revision,
                query: self.query.clone(),
                options: self.search_options,
            };
            let snapshot = self.snapshot.clone();
            let generation = self.query_generation;
            let review = self.review_origin.as_ref().and(self.collection.clone());
            self.query_key = Some(key.clone());
            if !retry_unfiltered {
                self.startup_query_error = None;
            }
            let query = if retry_unfiltered {
                String::new()
            } else {
                key.query.clone()
            };
            let request = self.projection_request();
            self.query_job = Some(WorkerJob::spawn_waking("entry-query", move |permit| {
                // Reuse this replacement worker for superseded facts rather
                // than starting a separate retirement thread on input. The
                // existing guard still owns disposal if this closure is cancelled.
                drop(retired_query);
                let facts: Arc<dyn EntryQuery> = if let Some(collection) = review {
                    Arc::new(selection::ReviewQuery::prepare(collection, &query, permit)?)
                } else {
                    match Arc::clone(&snapshot).prepare_scoped_query(
                        &query,
                        key.options,
                        key.directory_scope.as_deref().map(Path::new),
                        permit,
                    )? {
                        Some(facts) => facts,
                        None => Arc::new(LegacyQuery { snapshot, query }),
                    }
                };
                let facts = OwnedQuery::new(facts);
                let projection_generation = request.generation;
                let projection = request.prepare(&facts, permit).map(Retired::new);
                Ok(Queried {
                    revision: key.revision,
                    generation,
                    facts,
                    projection_generation,
                    projection,
                })
            }));
            self.dirty |= ENTRY_QUERY;
            return;
        }
        let Some(facts) = self.query_facts.clone() else {
            return;
        };
        let request = self.projection_request();
        self.job = Some(WorkerJob::spawn_waking("entry-projection", move |permit| {
            request.prepare(&facts, permit).map(Retired::new)
        }));
        self.dirty |= ENTRY_PROJECTION;
    }
    fn preview_target(&self) -> Option<Target> {
        if self.startup_location_pending() {
            return None;
        }
        let (path, directory) = self.preview_selection()?;
        if *directory {
            let policy = self.refresh_policy;
            Some(Target {
                search: None,
                key: (self.buffer.source.buffer_path(path), None),
                landing: Landing::Start,
                text: None,
                preparation: Some(Arc::new(EntryPreparation {
                    source: self.buffer.source,
                    mode: self.buffer.mode,
                    root: path.clone(),
                    policy,
                    revision: self.revision,
                })),
            })
        } else {
            Some(Target {
                key: (path.clone(), None),
                landing: self
                    .active_startup_location()
                    .map(|location| location.hint.clone())
                    .or_else(|| {
                        self.selectable
                            .get(self.selected)
                            .and_then(|row| self.projection.rows[*row].location.clone())
                    })
                    .map_or(Landing::Start, Landing::Source),
                text: None,
                preparation: None,
                search: self
                    .query_facts
                    .as_ref()
                    .and_then(OwnedQuery::preview_search)
                    .map(super::preview::PreviewSearch::Query),
            })
        }
    }
    fn preview_selection(&self) -> Option<&(PathBuf, bool)> {
        self.selected_target().filter(|(path, directory)| {
            self.show_root_preview || !directory || path != self.snapshot.root()
        })
    }
    fn select_preview(&mut self) {
        self.select_preview_for(crate::event_trace::current());
    }
    fn select_preview_for(&mut self, context: Option<crate::event_trace::Context>) {
        self.dirty |= ENTRY_PREVIEW;
        let _cause = self.publication.enter_for(context);
        if let Some(layout) = self.fitted_layout {
            self.preview.set_timing_owner(super::window::WindowRef {
                frame: layout.frame,
                window: layout.window,
            });
        }
        self.select_metadata();
        if !self.previewing || self.presentation == EntryPresentation::Preview {
            self.preview.clear();
            self.publication.clear_preview();
            return;
        }
        if let Some(target) = self.preview_target() {
            if self
                .preview
                .select_in(target, self.preview_allocation(self.preview_rect))
            {
                self.publication.select_preview(context);
            }
        } else {
            self.preview.clear();
            self.publication.clear_preview();
        }
    }
    fn select_metadata(&mut self) {
        if self.opening_pending || self.presentation == EntryPresentation::Preview {
            return;
        }
        let selected = self.selected_target().map(|(path, _)| path);
        if self.metadata_revision == self.revision
            && self.metadata_path.as_ref() == selected
            && (selected.is_some()
                || (self.metadata_details.is_empty() && self.selection_label.is_empty()))
        {
            return;
        }
        let path = selected.cloned();
        let has_metadata = self.buffer.source.selection_metadata();
        // Empty or metadata-free selections have no replacement to wait for.
        if path.is_none() || !has_metadata {
            self.metadata_details.clear();
        }
        // Keep the last displayed details until eligible replacement metadata arrives.
        self.metadata_job = None;
        self.selection_label.clear();
        if let Some(path) = &path {
            if let Some(label) = self
                .selectable
                .get(self.selected)
                .and_then(|row| self.selection_work.chrome.selection.get(*row))
            {
                self.selection_label.push_str(label);
            } else {
                // Unprepared/test seeds have only lexical facts; never probe here.
                self.selection_label
                    .push_str(&ov_text::sanitize_label_owned(
                        crate::paths::display_home_path(path),
                    ));
            }
            if has_metadata && self.refresh.is_none() {
                let target = path.clone();
                self.metadata_job =
                    Some(WorkerJob::spawn_waking("entry-metadata", move |permit| {
                        super::file_info::selection_info(&target, permit)
                    }));
                self.dirty |= ENTRY_METADATA;
            }
        }
        self.metadata_path = path;
        self.metadata_revision = self.revision;
    }
    /// The status-line label: the selection's path, else the root's. The
    /// entry view's own status line and an attached document's chrome both
    /// read it.
    pub(super) fn modeline_path(&self) -> &str {
        Self::label(&self.selection_label, &self.selection_work.chrome.root)
    }
    /// The status-line details: collection progress while it runs, else the
    /// selection's metadata.
    pub(super) fn modeline_details(&self) -> &str {
        Self::details(&self.collection_status, &self.metadata_details)
    }
    // Field-level forms of the two accessors above, for the draw path, which
    // holds the modeline cache mutably while it reads them.
    fn label<'a>(selection: &'a str, root: &'a str) -> &'a str {
        if selection.is_empty() {
            root
        } else {
            selection
        }
    }
    fn details<'a>(collection: &'a str, metadata: &'a str) -> &'a str {
        if collection.is_empty() {
            metadata
        } else {
            collection
        }
    }
    pub(super) fn minibuffer_prompt(&self) -> Option<super::window::MinibufferPrompt<'_>> {
        (self.presentation == EntryPresentation::Navigation).then_some(
            super::window::MinibufferPrompt {
                label: "Search: ",
                query: &self.query,
                cursor_byte: self.input_cursor,
                label_face: super::faces::DIRECTORY_SEARCH_PROMPT,
                suppressed_attrs: ov_render::Face::UNDERLINE,
            },
        )
    }
    pub(super) fn minibuffer_notice(&self) -> Option<super::window::MinibufferNotice<'_>> {
        if !self.headerless() {
            return None;
        }
        let text = self.collection_error.as_deref().unwrap_or(&self.notice);
        if text.is_empty() {
            return None;
        }
        let is_match_count =
            self.collection_error.is_none() && !self.notice_is_error && self.notice_is_match_count;
        Some(super::window::MinibufferNotice {
            text,
            // Occupied query columns include the cursor cell at the end.
            query_gap: if is_match_count { 9 } else { 2 },
            face: if is_match_count {
                super::faces::DIRECTORY_SEARCH_COUNT
            } else {
                super::faces::SEARCH_RESULT
            },
        })
    }
    pub(super) fn headerless(&self) -> bool {
        self.presentation == EntryPresentation::Navigation
    }
    fn preview_allocation_for(preview: Rect, entries: Rect) -> AuxiliaryAllocation {
        AuxiliaryAllocation::content_only(preview, preview.y < entries.y)
    }
    fn preview_allocation(&self, preview: Rect) -> AuxiliaryAllocation {
        AuxiliaryAllocation::content_only(preview, self.preview_above)
    }
    pub(super) fn allocations(&self, layout: FrameLayout) -> super::window::EntryPreviewLayout {
        let root_selected = !self.show_root_preview
            && self.selected_target().map_or_else(
                || self.query.is_empty() && self.snapshot.initial_selection().is_some(),
                |(path, directory)| *directory && path == self.snapshot.root(),
            );
        if self.presentation == EntryPresentation::Navigation && !root_selected {
            ResponsivePolicy::entry_preview(layout.rects.body, self.preview_placement)
        } else {
            super::window::EntryPreviewLayout {
                entries: layout.rects.body,
                preview: Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
            }
        }
    }
    fn install_projection(&mut self, mut prepared: Prepared) {
        if self.collection.is_some() || self.pending_selection.is_some() {
            self.dirty |= ENTRY_COLLECTION;
        }
        self.selection_work.domain = Some(SelectionDomain {
            options: self.search_options,
            policy: self.refresh_policy,
            scope: self
                .directory_scope
                .as_ref()
                .map(|path| path.as_os_str().to_owned()),
        });
        if let Some(carried) = self.selection_work.carried.take() {
            prepared.prefer_identity(Some(&carried));
        }
        let accepted_generation = prepared.generation;
        let context = self.publication.context();
        let reason = self.publication.reason();
        if self.presentation == EntryPresentation::Navigation
            && !self.snapshot.narrows_directories()
        {
            if let Some(row) = prepared.projection.rows.first_mut().filter(|row| {
                row.level == 0
                    && row
                        .target
                        .as_ref()
                        .is_some_and(|(path, directory)| *directory && path == self.snapshot.root())
            }) {
                let icon = crate::mode::listing_icon(self.snapshot.root(), true);
                let shift = self.root_path.text[..self.root_path.basename_start]
                    .chars()
                    .count();
                for (start, end) in &mut row.highlights {
                    *start += shift;
                    *end += shift;
                }
                let text = &self.root_path.text;
                let label = if let Some(span) = &self.root_path.project {
                    format!(
                        "{}{}{}\x1b[0m{}{}",
                        &text[..span.start],
                        super::faces::DIRECTORY_PROJECT_ROOT,
                        &text[span.clone()],
                        icon.face,
                        &text[span.end..]
                    )
                } else {
                    text.clone()
                };
                row.text = format!(
                    "{}{}{} {}{}\x1b[0m",
                    super::faces::OUTLINE_PATH,
                    icon.face,
                    icon.glyph,
                    label,
                    if text.ends_with('/') { "" } else { "/" }
                );
            }
        }
        self.notice_is_error = false;
        self.notice_is_match_count = false;
        self.pointer_generation = self.pointer_generation.wrapping_add(1);
        self.preferred_target = None;
        self.reset_tree_focus = false;
        self.collection_status = prepared.collection_status;
        if let Some(chrome) = prepared.chrome.take() {
            self.selection_work.chrome = chrome;
        }
        retire((
            std::mem::replace(&mut self.projection, prepared.projection),
            std::mem::replace(&mut self.selectable, prepared.selectable),
            std::mem::replace(&mut self.matches, prepared.matches),
        ));
        self.keyboard_start = prepared.keyboard_start;
        self.selected = prepared.selected;
        self.tree.range_end = self.projection.rows.len();
        self.tree.cursor = self.selectable.get(self.selected).copied().unwrap_or(0);
        self.publication.accept_rows(accepted_generation);
        if let Some(layout) = self.fitted_layout {
            if self.adopt_geometry(layout) {
                // A new selection may add a preview and change the listing's
                // width. This projection continues the accepted query; polling
                // has no ambient input context from which to reconstruct it.
                self.schedule_for(context, reason);
            }
        }
        self.keep_visible();
        self.select_preview_for(context);
        if !self.snapshot.discovery_complete()
            || (self.presentation == EntryPresentation::Navigation && self.query.trim().is_empty())
        {
            self.notice = self
                .buffer
                .current
                .try_lock()
                .ok()
                .and_then(|shared| shared.discovery_error.clone())
                .unwrap_or_default();
            if self.notice.is_empty()
                && self.snapshot.discovery_complete()
                && self.projection.partial
            {
                self.notice = "Limited scan".to_owned();
            }
        } else {
            self.notice_is_match_count =
                self.presentation == EntryPresentation::Navigation && !self.query.trim().is_empty();
            self.notice = format!(
                "{} {}{}{}{}",
                self.projection.matched,
                if self.presentation == EntryPresentation::Preview {
                    "entries"
                } else {
                    "matches"
                },
                if self.projection.partial {
                    " · limited scan"
                } else {
                    ""
                },
                if self.projection.overflow && self.presentation == EntryPresentation::Preview {
                    " · scroll"
                } else {
                    ""
                },
                self.query_facts.as_ref().map_or("", OwnedQuery::status),
            );
        }
        if let Some(error) = self.startup_query_error.as_ref() {
            self.notice_is_error = true;
            self.notice_is_match_count = false;
            self.notice = error.clone();
        }
        if self.startup_location.is_some()
            && self.active_startup_location().is_none()
            && self.snapshot.discovery_complete()
        {
            self.notice_is_error = true;
            self.notice_is_match_count = false;
            self.notice =
                "Resumed location is outside the picker listing; edit query to continue".to_owned();
        }
        self.replay_selection_intents();
    }
    /// Resolve this entry window's complete allocation without scheduling work.
    /// Provider assembly uses it before its first projection; live fit owns
    /// invalidation once a prepared provider has entered the UI.
    fn adopt_geometry(&mut self, layout: FrameLayout) -> bool {
        self.dirty &= !ENTRY_GEOMETRY;
        self.fitted_layout = Some(layout);
        if let Some(facts) = &self.query_facts {
            self.preview_placement = facts.preview_placement();
        }
        let pair = self.allocations(layout);
        let size = (pair.entries.width, pair.entries.height);
        self.preview_rect = pair.preview;
        self.preview_above = pair.preview.y < pair.entries.y;
        self.preview
            .resize_in(Self::preview_allocation_for(pair.preview, pair.entries));
        let changed = self.size != size;
        self.size = size;
        changed
    }
    pub(super) fn fit(&mut self, layout: FrameLayout) {
        if self.fitted_layout == Some(layout) && self.dirty & ENTRY_GEOMETRY == 0 {
            return;
        }
        #[cfg(test)]
        {
            // Count host fitting, independently of a query result that can
            // install and resolve its own projection in this same admission.
            self.geometry_entries += 1;
        }
        self.dirty &= !ENTRY_GEOMETRY;
        let changed = self.adopt_geometry(layout);
        if self.load_preview_for_height() {
            // Facts for this height land as a new revision, which schedules
            // the projection; until then the preview holds its frame.
            return;
        }
        if changed {
            let context = crate::event_trace::current();
            if context.is_none()
                && (self.job.is_some()
                    || self.query_job.is_some()
                    || !self.publication.initial_published())
            {
                self.schedule_for(self.publication.context(), self.publication.reason());
            } else {
                self.schedule_for(context, publication::Reason::Projection);
            }
        }
    }
    /// Wait for currently scheduled facts without changing ordinary publication.
    /// Preview frame timing remains independent of entry acceptance readiness.
    #[cfg(test)]
    pub(super) fn wait_ready(&mut self) -> bool {
        let mut waited = false;
        if let Some(job) = self.buffer.current.lock().unwrap().discovery.as_mut() {
            job.wait_ready();
            waited = true;
        }
        if let Some(job) = self.refresh.as_mut() {
            job.wait_ready();
            waited = true;
        }
        if let Some(job) = self.query_job.as_mut() {
            job.wait_ready();
            waited = true;
        }
        if let Some(job) = self.job.as_mut() {
            job.wait_ready();
            waited = true;
        }
        if let Some(job) = self.metadata_job.as_mut() {
            job.wait_ready();
            waited = true;
        }
        self.poll();
        waited
    }
    fn install_projection_result(&mut self, result: Result<Retired<Prepared>, String>) {
        match result {
            Ok(prepared) => self.install_projection(prepared.into_inner()),
            Err(error) => {
                self.notice_is_error = true;
                self.notice_is_match_count = false;
                self.notice = error;
                self.cancel_accept();
                self.clear_query_results();
            }
        }
    }
    /// Store a finished discovery result in the shared buffer state. Separate
    /// from `poll` so a test can observe the state before any rerun job is polled.
    fn land_discovery(&mut self) -> bool {
        let Ok(mut shared) = self.buffer.current.try_lock() else {
            self.dirty |= ENTRY_DISCOVERY;
            return false;
        };
        let Some(result) = shared.discovery.as_ref().and_then(WorkerJob::poll) else {
            if shared.discovery.is_some() {
                self.dirty |= ENTRY_DISCOVERY;
            }
            return false;
        };
        shared.revision_context = shared
            .discovery
            .as_ref()
            .and_then(WorkerJob::initiating_context);
        shared.revision_reason = publication::Reason::Discovery;
        shared.discovery = None;
        shared.revision += 1;
        match result {
            Ok(snapshot) => shared.snapshot = snapshot,
            Err(error) => {
                shared.discovery_error =
                    Some(format!("Discovery failed: {error}; refresh to retry"));
            }
        }
        self.buffer
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        true
    }

    /// An armed owner observes shared publication once. Contention does not
    /// acknowledge the generation, so the same delivery is retried.
    fn adopt_buffer_revision(&mut self) -> bool {
        let generation = self
            .buffer
            .generation
            .load(std::sync::atomic::Ordering::Acquire);
        if generation == self.delivered_generation {
            return false;
        }
        let Ok(shared) = self.buffer.current.try_lock() else {
            self.dirty |= ENTRY_BUFFER_REVISION;
            return false;
        };
        let update = (shared.revision != self.revision).then(|| {
            (
                shared.revision,
                shared.snapshot.clone(),
                shared.policy,
                shared.revision_context,
                shared.revision_reason,
            )
        });
        self.delivered_generation = generation;
        if self.collection.is_some() {
            self.dirty |= ENTRY_COLLECTION;
        }
        drop(shared);
        let Some((revision, snapshot, policy, context, reason)) = update else {
            return false;
        };
        self.revision = revision;
        self.snapshot = snapshot;
        self.refresh_policy = policy;
        let (context, reason) = if reason == publication::Reason::Discovery
            && (self.job.is_some() || self.query_job.is_some() || self.refresh.is_some())
        {
            (self.publication.context(), self.publication.reason())
        } else {
            (context, reason)
        };
        self.schedule_for(context, reason);
        true
    }

    pub(super) fn poll(&mut self) -> bool {
        if self.dirty == 0 {
            return false;
        }
        if self.opening_pending {
            return false;
        }
        #[cfg(test)]
        {
            self.work_entries += 1;
        }
        let dirty = self.dirty;
        // Geometry is acknowledged by fit; collection by poll_selection.
        // Bits raised during this update remain owned by their later phase.
        self.dirty &= ENTRY_GEOMETRY | ENTRY_COLLECTION;
        let mut changed = false;
        if dirty & ENTRY_DISCOVERY != 0 {
            changed |= self.land_discovery();
        }
        if dirty & ENTRY_THEME != 0 {
            let theme = super::faces::generation();
            if self.theme != theme {
                self.theme = theme;
                self.schedule();
                changed = true;
            }
        }
        if dirty & ENTRY_REFRESH != 0 {
            if self.refresh_ready.is_none() {
                if let Some(result) = self.refresh.as_ref().and_then(WorkerJob::poll) {
                    match result {
                        Ok(snapshot) => self.refresh_ready = Some(snapshot),
                        Err(error) => {
                            self.refresh = None;
                            self.notice_is_error = true;
                            self.notice_is_match_count = false;
                            self.notice = error;
                            self.cancel_accept();
                            self.clear_query_results();
                            changed = true;
                        }
                    }
                }
            }
            if self.refresh_ready.is_some() {
                if let Ok(mut shared) = self.buffer.current.try_lock() {
                    if shared.revision == self.refresh_revision
                        && shared.refresh_generation == self.refresh_generation
                    {
                        shared.revision += 1;
                        shared.revision_context = self
                            .refresh
                            .as_ref()
                            .and_then(WorkerJob::initiating_context);
                        shared.revision_reason = publication::Reason::Refresh;
                        shared.snapshot = self.refresh_ready.take().expect("retained refresh");
                        shared.policy = self.refresh_policy;
                        self.buffer
                            .generation
                            .fetch_add(1, std::sync::atomic::Ordering::Release);
                    } else {
                        // A newer refresh supersedes both success and its authority.
                        self.refresh_ready = None;
                    }
                    self.refresh = None;
                    changed = true;
                } else {
                    self.dirty |= ENTRY_REFRESH;
                }
            }
        }
        changed |= self.adopt_buffer_revision();
        if (dirty | self.dirty) & ENTRY_QUERY != 0 {
            self.dirty &= !ENTRY_QUERY;
            if let Some(result) = self.query_job.as_ref().and_then(WorkerJob::poll) {
                self.query_job = None;
                match result {
                    Ok(queried)
                        if queried.revision == self.revision
                            && queried.generation == self.query_generation =>
                    {
                        self.query_facts = Some(queried.facts);
                        if queried.projection_generation == self.projection_generation {
                            self.install_projection_result(queried.projection);
                        } else {
                            drop(queried.projection);
                            self.schedule_for(
                                self.publication.context(),
                                self.publication.reason(),
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        self.notice_is_error = true;
                        self.notice_is_match_count = false;
                        self.notice = error;
                        self.cancel_accept();
                        self.clear_query_results();
                    }
                }
                changed = true;
            }
        }
        if (dirty | self.dirty) & ENTRY_PROJECTION != 0 {
            self.dirty &= !ENTRY_PROJECTION;
            if let Some(result) = self.job.as_ref().and_then(WorkerJob::poll) {
                self.job = None;
                match result {
                    Ok(prepared)
                        if prepared.revision == self.revision
                            && prepared.generation == self.projection_generation =>
                    {
                        self.install_projection_result(Ok(prepared));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        self.notice_is_error = true;
                        self.notice_is_match_count = false;
                        self.notice = error;
                        self.cancel_accept();
                        self.clear_query_results();
                    }
                }
                changed = true;
            }
        }
        // Return from a transferred preview is an explicit owner trigger.
        if (dirty | self.dirty) & ENTRY_PREVIEW != 0
            && self.previewing
            && self.job.is_none()
            && self.query_job.is_none()
            && self.refresh.is_none()
            && self.preview.frame_layout().is_none()
            && !self.preview.waiting()
            && self.preview.error().is_none()
            && !self.startup_location_pending()
            && self.preview_selection().is_some()
        {
            self.select_preview();
            changed = true;
        }
        if (dirty | self.dirty) & ENTRY_METADATA != 0 {
            self.dirty &= !ENTRY_METADATA;
            if let Some(result) = self.metadata_job.as_ref().and_then(WorkerJob::poll) {
                self.metadata_job = None;
                if self.metadata_revision == self.revision
                    && self.metadata_path.as_ref() == self.selected_target().map(|(path, _)| path)
                {
                    self.metadata_details = result
                        .map_or_else(|_| "metadata unavailable".to_owned(), |info| info.details);
                    changed = true;
                }
            }
        }
        if (dirty | self.dirty) & ENTRY_PREVIEW != 0 {
            self.dirty &= !ENTRY_PREVIEW;
            changed |= self.preview.poll();
            if self.preview.error().is_some() {
                self.cancel_accept();
            }
        }
        // Include every outstanding kind: waiting() deliberately excludes
        // metadata from host interaction readiness, but delivery must retain it.
        if self.refresh.is_some() || self.refresh_ready.is_some() {
            self.dirty |= ENTRY_REFRESH;
        }
        if self.query_job.is_some() {
            self.dirty |= ENTRY_QUERY;
        }
        if self.job.is_some() {
            self.dirty |= ENTRY_PROJECTION;
        }
        if self.metadata_job.is_some() {
            self.dirty |= ENTRY_METADATA;
        }
        if self.preview.waiting() {
            self.dirty |= ENTRY_PREVIEW;
        }
        self.retry_interval = match self.preview.readiness() {
            super::preview::PreviewReadiness::Synchronous => self.preview.poll_interval(),
            super::preview::PreviewReadiness::Asynchronous => {
                self.asynchronous_poll_interval(std::time::Instant::now())
            }
        };
        changed
    }
    fn fail_opening(&mut self, error: String) {
        self.notice_is_error = true;
        self.notice_is_match_count = false;
        self.opening_pending = false;
        self.unprepared = true;
        self.notice = error;
        self.projection = EntryProjection {
            keyboard_start_row: 0,
            match_face: crate::tui::faces::SEARCH_MATCH,
            rows: Vec::new(),
            matched: 0,
            partial: false,
            overflow: false,
            selected: None,
        };
        self.selectable.clear();
        self.matches.clear();
        self.selected = 0;
        self.startup_location = None;
        self.previewing = false;
    }
    fn begin_launcher_retry(&mut self) {
        self.opening_pending = true;
        self.dirty |= ENTRY_PREVIEW;
        self.unprepared = true;
        self.notice_is_match_count = false;
        self.notice = "Opening…".to_owned();
        self.clear_query_results();
        self.cancel_accept();
    }
    pub(super) fn cancel_opening(&mut self) {
        if self.opening_pending {
            self.opening_pending = false;
            self.unprepared = true;
        }
    }
    pub(super) fn opening_pending(&self) -> bool {
        self.opening_pending
    }
    fn launch_retry(&self) -> Option<EntryLaunch> {
        self.launch_retry.clone()
    }
    pub(super) fn launcher_invocation(&self) -> bool {
        self.invocation == EntryInvocation::Launcher
    }
    pub(super) fn command_text(&mut self, command: Command, text: &str) -> Action {
        if command != Command::InputSelfInsert {
            return Action::Pass;
        }
        if self.opening_pending || self.presentation != EntryPresentation::Navigation {
            return Action::Pass;
        }
        if insert_query(
            &mut self.query,
            &mut self.input_cursor,
            Some(QueryInsertion::Paste(text)),
        ) != QueryEdit::Changed
        {
            return Action::Handled;
        }
        self.direct_accept = None;
        if self.snapshot.narrows_directories() {
            self.preferred_target = None;
        }
        self.cancel_accept();
        self.previewing = true;
        self.schedule();
        Action::Handled
    }
    fn keep_visible(&mut self) {
        let first_selectable = self.selectable.get(self.keyboard_start).copied();
        TreeWindow {
            tree: &mut self.tree,
            entries: &self.projection,
            height: self.size.1,
        }
        .keep_point_visible_with_start_context(first_selectable);
    }
    pub(super) fn preview_rows(&mut self) -> super::motion::WindowRows {
        TreeWindow {
            tree: &mut self.tree,
            entries: &self.projection,
            height: self.size.1,
        }
        .window_rows()
    }
    pub(super) fn scroll_preview(&mut self, amount: isize) {
        self.dirty |= ENTRY_PREVIEW;
        TreeWindow {
            tree: &mut self.tree,
            entries: &self.projection,
            height: self.size.1,
        }
        .scroll(amount);
    }
    pub(super) fn restore_preview_rows(&mut self, saved: super::motion::WindowRows) {
        self.dirty |= ENTRY_PREVIEW;
        let mut view = TreeWindow {
            tree: &mut self.tree,
            entries: &self.projection,
            height: self.size.1,
        };
        let mut current = view.window_rows();
        current.point = saved.point.clamp(
            current.start,
            current.end.saturating_sub(1).max(current.start),
        );
        current.top = saved.top.clamp(
            current.start as isize,
            current.max_top(super::motion::EndRule::Flush) as isize,
        );
        view.set_window_rows(current, super::motion::Moved::Wheel);
    }
    fn clear_query_results(&mut self) {
        self.clear_selection_intents();
        let old = std::mem::replace(
            &mut self.projection,
            EntryProjection {
                keyboard_start_row: 1,
                match_face: crate::tui::faces::SEARCH_MATCH,
                rows: Vec::new(),
                matched: 0,
                partial: false,
                overflow: false,
                selected: None,
            },
        );
        retire(old);
        if let Some(collection) = &self.collection {
            self.collection_status = selection::collection_status(collection.members.len(), 0);
        }
        retire(std::mem::take(&mut self.selectable));
        retire(std::mem::take(&mut self.matches));
        self.keyboard_start = 0;
        self.selected = 0;
        self.startup_location = None;
        self.tree.range_end = 0;
        self.tree.cursor = 0;
        self.preview.clear();
        self.select_metadata();
    }
    /// Load preview facts again when the window shows a height its facts do
    /// not cover, as the preview's own first load would for this height. The
    /// current rows stay installed; true while that load is pending. A height
    /// is requested once: a failed load is not retried until the height
    /// changes.
    fn load_preview_for_height(&mut self) -> bool {
        let rows = self.size.1;
        if self.presentation != EntryPresentation::Preview
            || rows == 0
            || self.snapshot.covers_rows(rows)
        {
            return false;
        }
        if self.preview_rows_requested == rows {
            return self.refresh.is_some();
        }
        let Some((revision, generation)) = self.buffer.current.try_lock().ok().map(|mut shared| {
            shared.refresh_generation += 1;
            self.buffer
                .generation
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            (shared.revision, shared.refresh_generation)
        }) else {
            self.dirty |= ENTRY_GEOMETRY;
            return false;
        };
        self.refresh_ready = None;
        self.dirty |= ENTRY_REFRESH;
        self.refresh_revision = revision;
        self.refresh_generation = generation;
        self.preview_rows_requested = rows;
        let root = self.root().to_owned();
        let source = self.buffer.source;
        let policy = self.refresh_policy;
        self.refresh = Some(WorkerJob::spawn_waking(
            "entry-preview-rows",
            move |permit| {
                source
                    .load_preview(&root, policy, rows, permit)
                    .map(OwnedSnapshot::new)
            },
        ));
        true
    }
    fn refresh(&mut self, policy: EntryPolicy) {
        self.notice_is_error = false;
        self.notice_is_match_count = false;
        let Some((revision, generation)) = self.buffer.current.try_lock().ok().map(|mut shared| {
            shared.discovery = None;
            shared.discovery_error = None;
            shared.refresh_generation += 1;
            self.buffer
                .generation
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            (shared.revision, shared.refresh_generation)
        }) else {
            self.notice = "Refresh busy; try again".to_owned();
            return;
        };
        self.refresh_ready = None;
        self.dirty |= ENTRY_REFRESH | ENTRY_BUFFER_REVISION;
        if self.collection.is_some() {
            self.dirty |= ENTRY_COLLECTION;
        }
        self.dirty &= !(ENTRY_QUERY | ENTRY_PROJECTION | ENTRY_METADATA | ENTRY_DISCOVERY);
        self.clear_selection_intents();
        self.pointer_generation = self.pointer_generation.wrapping_add(1);
        self.unprepared = false;
        self.job = None;
        self.query_job = None;
        self.query_key = None;
        self.query_facts = None;
        self.refresh_policy = policy;
        self.refresh_revision = revision;
        self.refresh_generation = generation;
        self.metadata_job = None;
        self.metadata_path = None;
        self.preview_rows_requested = 0;
        let root = self.root().to_owned();
        let source = self.buffer.source;
        self.refresh = Some(WorkerJob::spawn_waking("entry-refresh", move |permit| {
            source.load(&root, policy, permit).map(OwnedSnapshot::new)
        }));
        self.notice = "Refreshing…".to_owned();
        self.cancel_accept();
    }
    pub(super) fn projects_only(&self) -> bool {
        self.search_options.projects_only
    }
    fn narrow_or_accept(&mut self) -> Action {
        let Some((path, true)) = self.selected_target().cloned() else {
            return if self.query.trim().is_empty() {
                Action::Handled
            } else {
                Action::NoMatch
            };
        };
        let shared_stem = self.selectable.get(self.selected).is_some_and(|&row| {
            self.projection
                .rows
                .get(row + 1)
                .is_some_and(|next| next.level > self.projection.rows[row].level)
        });
        if !shared_stem
            || self
                .direct_accept
                .as_ref()
                .is_some_and(|armed| armed.as_os_str() == path.as_os_str())
        {
            self.direct_accept = None;
            return Action::EnterDirectory(path);
        }
        self.scope_history.push(EntryScope {
            directory: self.directory_scope.clone(),
            query: self.query.clone(),
            cursor: self.input_cursor,
            focus: self.selected_identity(),
        });
        self.directory_scope = Some(path.clone());
        self.query.clear();
        self.input_cursor = 0;
        self.preferred_target = Some(EntryIdentity {
            path: path.clone(),
            location: None,
            matched: false,
        });
        self.direct_accept = Some(path);
        self.cancel_accept();
        self.schedule();
        Action::Handled
    }
    fn restore_directory_scope(&mut self) {
        let Some(previous) = self.scope_history.pop() else {
            return;
        };
        self.directory_scope = previous.directory;
        self.query = previous.query;
        self.input_cursor = previous.cursor;
        self.preferred_target = previous.focus;
        self.cancel_accept();
        self.schedule();
    }

    pub(super) fn command(&mut self, command: Command, key: KeyEvent) -> Action {
        self.command_with_key(command, Some(key))
    }

    /// Run a named entry command without manufacturing a key event.
    pub(super) fn named_command(&mut self, command: Command) -> Action {
        self.command_with_key(command, None)
    }

    fn command_with_key(&mut self, command: Command, key: Option<KeyEvent>) -> Action {
        let owner = self.buffer.mode.name;
        let action = self.apply_command_with_key(command, key);
        if self.accepting || self.pending_accept {
            self.dirty |= ENTRY_PREVIEW;
        }
        if !matches!(&action, Action::Pass) {
            super::interaction_context::implementation(owner);
        }
        action
    }

    fn apply_command_with_key(&mut self, command: Command, key: Option<KeyEvent>) -> Action {
        if command != Command::MenuAccept {
            self.direct_accept = None;
        }
        match command {
            Command::EntrySelectRow => return Action::Handled,
            Command::EntryNextMatch | Command::IsearchForward => {
                self.step_match(true);
            }
            Command::EntryPreviousMatch | Command::IsearchReverse => {
                self.step_match(false);
            }
            Command::EntrySearch | Command::SearchHeadings => {
                self.previewing = true;
                self.select_preview();
            }
            Command::InputSelfInsert
            | Command::InputStart
            | Command::InputEnd
            | Command::InputBackwardChar
            | Command::InputForwardChar
            | Command::InputBackwardWord
            | Command::InputForwardWord
            | Command::InputDeleteWord
            | Command::InputCapitalizeWord
            | Command::InputLowercaseWord
            | Command::InputUppercaseWord
            | Command::InputKillLine
            | Command::InputKillAll
            | Command::InputKillBackwardWord
            | Command::InputDeleteBackward
            | Command::InputDeleteForward => {
                let had_query = !self.query.is_empty();
                if command == Command::InputSelfInsert && key.is_none() {
                    return Action::Pass;
                }
                let edit =
                    edit_search_query(&mut self.query, &mut self.input_cursor, Some(command), key);
                if edit == QueryEdit::Changed {
                    if self.snapshot.narrows_directories() {
                        self.preferred_target = None;
                    }
                    self.startup_location = None;
                    self.keep_initial_focus = false;
                    self.previewing = true;
                    self.cancel_accept();
                    if had_query && self.query.trim().is_empty() {
                        self.preferred_target =
                            self.snapshot.initial_selection().map(|path| EntryIdentity {
                                path: path.to_owned(),
                                location: None,
                                matched: false,
                            });
                    }
                    self.schedule();
                }
            }
            Command::MenuNext | Command::LineDown => {
                self.step(1, false);
            }
            Command::MenuPrevious | Command::LineUp => {
                self.step(-1, false);
            }
            Command::MenuNextWrap => {
                self.step(1, true);
            }
            Command::MenuPreviousWrap => {
                self.step(-1, true);
            }
            Command::SelectionStart | Command::Start => {
                self.select_endpoint(false);
            }
            Command::SelectionEnd | Command::End => {
                self.select_endpoint(true);
            }
            Command::HalfPageDown | Command::PageDown => {
                self.page(1, self.size.1);
            }
            Command::HalfPageUp => {
                self.page(-1, self.size.1);
            }
            Command::BuryBuffer | Command::KillBuffer => {
                self.clear_selection_intents();
                self.cancel_accept();
                return Action::Pass;
            }
            Command::EntryParent if self.snapshot.narrows_directories() => {
                self.restore_directory_scope();
            }
            Command::ZoxideProjects if self.snapshot.narrows_directories() => {
                self.search_options.projects_only = !self.search_options.projects_only;
                self.cancel_accept();
                self.schedule();
            }
            Command::EntryParent => {
                return self.root().parent().map_or(Action::Handled, |path| {
                    self.launch_retry().map_or_else(
                        || Action::Root(path.to_owned()),
                        |launch| {
                            Action::RetryLauncher(
                                launch.with_root(path.to_owned()),
                                self.refresh_policy,
                            )
                        },
                    )
                });
            }
            Command::EntryToggleRoot => {
                return if self.root_policy().is_some() {
                    Action::ToggleRoot
                } else if self.unprepared {
                    self.launch_retry().map_or(Action::Handled, |launch| {
                        Action::RetryLauncher(launch, self.refresh_policy)
                    })
                } else {
                    Action::Handled
                };
            }
            Command::EntryRefresh => {
                if self.unprepared {
                    if let Some(launch) = self.launch_retry() {
                        return Action::RetryLauncher(launch, self.refresh_policy);
                    }
                }
                self.refresh(self.refresh_policy);
            }
            Command::EntryHidden => {
                let mut policy = self.refresh_policy;
                policy.hidden = !policy.hidden;
                if self.unprepared {
                    if let Some(launch) = self.launch_retry() {
                        self.refresh_policy = policy;
                        return Action::RetryLauncher(launch, policy);
                    }
                }
                self.refresh(policy);
            }
            Command::EntryIgnore => {
                let mut policy = self.refresh_policy;
                policy.no_ignore = !policy.no_ignore;
                if self.unprepared {
                    if let Some(launch) = self.launch_retry() {
                        self.refresh_policy = policy;
                        return Action::RetryLauncher(launch, policy);
                    }
                }
                self.refresh(policy);
            }
            Command::EntryContentScope => {
                self.search_options.scope = match self.search_options.scope {
                    crate::search_pattern::syntax::MatchScope::Line => {
                        crate::search_pattern::syntax::MatchScope::File
                    }
                    crate::search_pattern::syntax::MatchScope::File => {
                        crate::search_pattern::syntax::MatchScope::Line
                    }
                };
                self.cancel_accept();
                self.schedule();
            }
            Command::EntryContentView => {
                self.search_options.occurrences = !self.search_options.occurrences;
                self.cancel_accept();
                self.schedule();
            }
            Command::MenuAccept => {
                if self.job.is_some()
                    || self.query_job.is_some()
                    || self.refresh.is_some()
                    || (self.selected_target().is_none() && self.discovery_pending())
                {
                    self.pending_accept = true;
                    return Action::Handled;
                }
                self.pending_accept = false;
                if self.snapshot.narrows_directories() {
                    return self.narrow_or_accept();
                }
                if self.job.is_none() {
                    if let Some((path, directory)) = self.selected_target() {
                        if *directory {
                            return if path == self.root() {
                                Action::Handled
                            } else {
                                Action::EnterDirectory(path.clone())
                            };
                        }
                        self.previewing = true;
                        self.select_preview();
                        self.accepting = true;
                    } else if !self.query.trim().is_empty() {
                        return Action::NoMatch;
                    }
                }
            }
            _ => return Action::Pass,
        }
        Action::Handled
    }
    pub(super) fn take_accept(
        &mut self,
        width: usize,
        height: usize,
    ) -> Option<(BufferKey, OwnedBuffer)> {
        if !self.accepting
            || self.job.is_some()
            || self.query_job.is_some()
            || self.refresh.is_some()
        {
            return None;
        }
        let target = self.preview_target()?;
        if !self.preview.ready_for(&target) {
            return None;
        }
        self.accepting = false;
        self.dirty |= ENTRY_PREVIEW;
        self.preview.accept(width, height)
    }
    pub(super) fn cancel_accept(&mut self) {
        self.accepting = false;
        self.pending_accept = false;
    }
    pub(super) fn take_pending_accept(&mut self) -> bool {
        if self.job.is_some()
            || self.query_job.is_some()
            || self.refresh.is_some()
            || self.startup_location_pending()
            || (self.selected_target().is_none() && self.discovery_pending())
        {
            return false;
        }
        std::mem::take(&mut self.pending_accept)
    }
    pub(super) fn waiting(&self) -> bool {
        self.dirty
            & (ENTRY_GEOMETRY
                | ENTRY_DISCOVERY
                | ENTRY_REFRESH
                | ENTRY_BUFFER_REVISION
                | ENTRY_QUERY
                | ENTRY_PROJECTION
                | ENTRY_PREVIEW
                | ENTRY_COLLECTION)
            != 0
    }
    fn discovery_pending(&self) -> bool {
        self.dirty & ENTRY_DISCOVERY != 0
    }
    pub(super) fn poll_interval(&self) -> Duration {
        self.retry_interval
    }
    /// An asynchronous preview is collected at the preview's interval only
    /// during its short grace and only once rows and discovery are quiet;
    /// everything else uses the ordinary 16 ms work interval.
    pub(super) fn asynchronous_poll_interval(&self, now: std::time::Instant) -> Duration {
        let discovery = self.discovery_pending();
        let rows = self.job.is_some() || self.query_job.is_some() || self.refresh.is_some();
        if !rows && !discovery && self.preview.in_asynchronous_poll_grace(now) {
            self.preview.poll_interval()
        } else {
            ENTRY_WORK_POLL
        }
    }
    #[cfg(test)]
    pub(super) fn preview_top_for_test(&self) -> isize {
        self.preview.displayed_top_for_test()
    }
    pub(super) fn preview_contains(&self, layout: FrameLayout, row: usize, column: usize) -> bool {
        let pair = self.allocations(layout);
        Self::preview_allocation_for(pair.preview, pair.entries).contains_body(layout, row, column)
    }
    pub(super) fn stage_preview_paint(
        &mut self,
        owner: super::buffer_store::BufferId,
        layout: FrameLayout,
    ) {
        let pair = self.allocations(layout);
        self.publication.stage(
            layout.frame.0 as u64,
            !self.opening_pending
                && !self.unprepared
                && pair.entries.width > 0
                && pair.entries.height > 0,
            !self.preview.waiting() && self.preview.error().is_none(),
        );
        self.preview.stage_allocated(
            owner,
            layout,
            Self::preview_allocation_for(pair.preview, pair.entries),
        );
    }
    #[cfg(test)]
    pub(super) fn commit_preview_paint(&mut self, serial: Option<u64>, at: std::time::Instant) {
        self.commit_preview_paint_at(serial, Some(at));
    }
    pub(super) fn commit_preview_paint_at(
        &mut self,
        serial: Option<u64>,
        at: Option<std::time::Instant>,
    ) {
        self.preview.commit_paint_at(serial, at);
        if let Some(at) = at {
            let preview_painted =
                self.publication.preview_pending() && self.preview.committed_selection(serial);
            self.publication.commit(serial, preview_painted, at);
        } else {
            self.publication.discard_staged();
        }
    }
    pub(super) fn preview_pointer(
        &mut self,
        nav: &mut super::navigation::Navigation,
        command: Command,
        row: usize,
        column: usize,
        serial: Option<u64>,
        size: (usize, usize),
    ) -> io::Result<Option<(super::navigation::BufferKey, OwnedBuffer)>> {
        self.cancel_accept();
        self.preview
            .pointer(nav, command, row, column, serial, size)
    }
    pub(super) fn preview_pick_click(
        &mut self,
        nav: &mut super::navigation::Navigation,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> io::Result<bool> {
        if !self.pick_ready()
            || self
                .preview_target()
                .is_none_or(|target| !self.preview.ready_for(&target))
        {
            return Ok(false);
        }
        let Some(mark) =
            self.preview
                .pointer_mark(nav, Command::PreviewOpenPoint, row, column, serial)?
        else {
            return Ok(false);
        };
        if self
            .pick_types
            .is_some_and(|types| !types.contains(crate::pick::Types::LOCATION))
        {
            let notice = if self
                .pick_types
                .is_some_and(|types| types.contains(crate::pick::Types::FILE))
            {
                "Location results are excluded by --types; use M-RET to collect the containing file"
            } else {
                "Location results are excluded by --types"
            };
            self.pick_notice(notice.to_owned());
            return Ok(true);
        }
        let Some(session) = nav.primary.selection_session.as_mut() else {
            self.pick_notice(
                "Preview collection is unavailable with --single; use RET to accept the focused result".to_owned(),
            );
            return Ok(true);
        };
        let source = mark.source_mark();
        let Some(candidate) = source
            .exact
            .as_ref()
            .and_then(|position| Candidate::from_literal(&mark.path, position))
        else {
            self.pick_notice(
                "This preview position has no exact physical source location".to_owned(),
            );
            return Ok(true);
        };
        self.collect_preview_candidate(candidate, session);
        Ok(true)
    }
    pub(super) fn set_preview_frame_interval(&mut self, interval: Duration) {
        if self.preview_frame_interval != interval {
            self.preview_frame_interval = interval;
            self.dirty |= ENTRY_PREVIEW;
        }
        self.preview.set_frame_interval(interval);
    }
    pub(super) fn holding_preview_frame(&self) -> bool {
        self.preview.holding_frame()
            || (self.presentation == EntryPresentation::Preview
                && (self.job.is_some() || self.query_job.is_some() || self.refresh.is_some()))
    }
    pub(super) fn pointer_generation(&self) -> u64 {
        self.pointer_generation
    }
    pub(super) fn tree_top(&self) -> usize {
        self.tree.top
    }
    pub(super) fn pointer_presentation(&mut self) -> &mut super::entry_pointer::Presentation {
        &mut self.pointer_presentation
    }
    pub(super) fn pointer_rows_ready(&self) -> bool {
        self.job.is_none() && self.query_job.is_none() && self.refresh.is_none()
    }
    /// A rerun caused by finished discovery, while rows for the current request
    /// are already installed, only fills in the visible listing. It is
    /// follow-up work even when it lands before the first partial frame flushes.
    fn discovery_rerun_is_follow_up(&self) -> bool {
        self.publication.has_rows()
            && self.publication.reason() == publication::Reason::Discovery
            && self.refresh.is_none()
    }
    fn foreground_jobs_pending(&self) -> bool {
        (self.job.is_some() || self.query_job.is_some()) && !self.discovery_rerun_is_follow_up()
            || self.refresh.is_some()
    }
    /// A foreground query, selection preview or acceptance still lacks its result.
    /// Progressive discovery, its query rerun over installed rows, idle
    /// metadata and an asynchronous preview do not hold an interaction open.
    pub(super) fn interaction_pending(&self) -> bool {
        if self.dirty == 0 {
            return false;
        }
        self.foreground_jobs_pending()
            || self.opening_pending
            || self.pending_accept
            || self.accepting
            || self.preview.interaction_waiting()
    }
    /// Installing projected rows chooses the selected preview and may start
    /// another load or search. Keep that dependency inside the task barrier
    /// rather than reporting completion before the preview task even exists.
    /// Discovery, its rerun over installed rows, idle metadata and an
    /// asynchronous preview remain outside this foreground boundary.
    pub(super) fn interaction_task_pending(&self) -> bool {
        if self.dirty == 0 {
            return false;
        }
        self.foreground_jobs_pending()
            || self.opening_pending
            || self.pending_accept
            || self.accepting
            || self.preview.interaction_waiting()
    }
    pub(super) fn pointer_select(
        &mut self,
        screen_row: usize,
        viewport: TreeViewport,
        now: std::time::Instant,
    ) -> bool {
        let Some(row) = self
            .tree
            .row_at(screen_row, viewport, self.projection.rows.len())
        else {
            return false;
        };
        let Ok(index) = self.selectable.binary_search(&row) else {
            return false;
        };
        self.tree
            .click(screen_row, viewport, self.projection.rows.len(), now, true);
        self.select_index(index);
        true
    }
    pub(super) fn draw(&mut self, canvas: &mut Canvas, layout: FrameLayout) -> io::Result<()> {
        if self.presentation == EntryPresentation::Navigation {
            canvas.without_attributes(ov_render::Face::UNDERLINE, |canvas| {
                self.draw_inner(canvas, layout)
            })
        } else {
            self.draw_inner(canvas, layout)
        }
    }
    fn draw_inner(&mut self, canvas: &mut Canvas, layout: FrameLayout) -> io::Result<()> {
        let pair = self.allocations(layout);
        let mut header = canvas.region(layout.rects.header);
        header.text(
            0,
            0,
            self.collection_error
                .as_deref()
                .or(self.preview.error())
                .unwrap_or(&self.notice),
            layout.rects.header.width,
        );
        let mut rows = canvas.region(pair.entries);
        let has_selection = self.selected_target().is_some();
        self.tree.draw_with_selection(
            &self.projection,
            &mut rows,
            TreeViewport {
                body_start: 0,
                height: pair.entries.height,
                width: pair.entries.width,
            },
            None,
            TreeDrawing {
                focused: true,
                active: layout.active,
                selection: if self.presentation == EntryPresentation::Navigation && has_selection {
                    TreeSelection::Marker
                } else {
                    TreeSelection::None
                },
            },
        );
        if self.presentation == EntryPresentation::Navigation {
            self.preview.draw_allocated(
                canvas,
                layout,
                Self::preview_allocation_for(pair.preview, pair.entries),
            )?;
        }
        let rect = layout.rects.modeline;
        let status = self.modeline.text_with_options(
            Self::label(&self.selection_label, &self.selection_work.chrome.root),
            self.buffer.mode,
            rect.width,
            super::modeline::ModelineOptions {
                details: Self::details(&self.collection_status, &self.metadata_details),
                show_major_mode_name: false,
                ..super::modeline::ModelineOptions::default()
            },
        );
        let mut bar = canvas.region(rect);
        bar.patch(
            0,
            0,
            rect.width,
            super::canvas::Patch::face(&super::faces::MODELINE_BAR),
        );
        bar.text(0, 0, status, rect.width);
        if !layout.active {
            bar.patch(
                0,
                0,
                rect.width,
                super::canvas::Patch::face(&super::faces::MODELINE_INACTIVE),
            );
        }
        Ok(())
    }
}
impl SearchSelection for EntryWindow {
    fn defer_selection(&mut self, intent: super::search_ui::SelectionIntent) -> bool {
        if !self.pending_rows() {
            return false;
        }
        if matches!(intent, super::search_ui::SelectionIntent::Step { .. })
            && !self.selectable.is_empty()
            && self.selection_work.pending.is_empty()
            && self.selection_work.domain.as_ref().is_some_and(|domain| {
                domain.options == self.search_options
                    && domain.policy == self.refresh_policy
                    && domain.scope.as_deref()
                        == self.directory_scope.as_ref().map(|path| path.as_os_str())
            })
        {
            // Relative input can use retained rows only in the same domain,
            // and cannot overtake an earlier semantic intent.
            return false;
        }
        self.cancel_accept();
        if self.selection_work.pending.len() == MAX_PENDING_SELECTION {
            self.notice_is_error = true;
            self.notice_is_match_count = false;
            self.notice = "Pending selection input is full; wait for the query".to_owned();
            super::interaction_context::disposition(
                crate::event_trace::InputDispositionKind::Ignored,
                Some("entry-selection"),
            );
            return true;
        }
        if self.selection_work.pending.capacity() == 0 {
            self.selection_work
                .pending
                .reserve_exact(MAX_PENDING_SELECTION);
        }
        self.selection_work.pending.push_back(DeferredSelection {
            intent,
            definition_generation: self.selection_work.definition_generation,
            context: crate::event_trace::current(),
        });
        super::interaction_context::disposition(
            crate::event_trace::InputDispositionKind::Deferred,
            Some("entry-selection"),
        );
        true
    }
    fn keyboard_selection_start(&self) -> usize {
        self.keyboard_start
    }
    fn next_matching_index(&self, forward: bool) -> Option<usize> {
        // Retained rows may belong to the preceding query while preparation runs.
        if self.job.is_some() || self.query_job.is_some() || self.refresh.is_some() {
            return None;
        }
        if forward {
            let next = self
                .matches
                .partition_point(|index| *index <= self.selected);
            self.matches.get(next).copied()
        } else {
            let next = self.matches.partition_point(|index| *index < self.selected);
            next.checked_sub(1)
                .and_then(|index| self.matches.get(index).copied())
        }
    }
    fn match_count(&self) -> usize {
        self.selectable.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn selection_key(&mut self) {
        self.cancel_accept();
        if self.preferred_target.take().is_some() {
            if self.pending_rows() {
                self.selection_work.carried = self.selected_identity();
            } else {
                self.schedule();
            }
        }
    }
    fn select_index(&mut self, index: usize) {
        let pending = self.pending_rows();
        self.direct_accept = None;
        self.startup_location = None;
        self.keep_initial_focus = false;
        let had_preference = self.preferred_target.take().is_some();
        self.selected = index;
        self.tree.cursor = self.selectable.get(index).copied().unwrap_or(0);
        self.cancel_accept();
        self.previewing = true;
        if pending {
            // Keep the painted allocation and pending worker. The publication
            // carries this raw candidate identity into its own current rows.
            self.selection_work.carried = self.selected_identity();
            self.keep_visible();
            self.select_metadata();
            return;
        }
        self.dirty |= ENTRY_GEOMETRY;
        let generation = self.projection_generation;
        if let Some(layout) = self.fitted_layout {
            self.fit(layout);
        }
        self.keep_visible();
        self.select_preview();
        if self.projection_generation == generation && had_preference {
            self.schedule();
        }
    }
}
pub(super) enum Action {
    Pass,
    Handled,
    NoMatch,
    Root(PathBuf),
    EnterDirectory(PathBuf),
    RetryLauncher(EntryLaunch, EntryPolicy),
    ToggleRoot,
}

struct EntryPreparation {
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    root: PathBuf,
    policy: EntryPolicy,
    revision: u64,
}
impl TargetPreparation for EntryPreparation {
    fn identity(&self) -> PreparationIdentity {
        PreparationIdentity {
            producer: self.mode.name,
            revision: self.revision,
            options: u64::from(self.policy.hidden) | (u64::from(self.policy.no_ignore) << 1),
        }
    }
    fn prepare(&self, permit: &WorkerPermit, request: &Request) -> Result<Buffer, String> {
        prepare_entry_preview(
            self.source,
            self.mode,
            &self.root,
            self.policy,
            request,
            permit,
        )
    }
}

/// The same bounded entry provider serves picker and passive link previews.
pub(super) fn prepare_entry_preview(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    root: &Path,
    policy: EntryPolicy,
    request: &Request,
    permit: &WorkerPermit,
) -> Result<Buffer, String> {
    let (_, buffer) = prepare_entry_provider(
        source,
        mode,
        root,
        policy,
        EntryProviderOptions {
            presentation: EntryPresentation::Preview,
            picker: Some(request.picker),
            ..EntryProviderOptions::default()
        },
        ScreenSize {
            width: request.width,
            height: request.height,
        },
        permit,
    )?;
    Ok(buffer)
}

/// Both ordinary entry opening and preview targets prepare the same provider.
fn prepare_entry_provider(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    root: &Path,
    policy: EntryPolicy,
    options: EntryProviderOptions,
    size: ScreenSize,
    permit: &WorkerPermit,
) -> Result<(BufferKey, Buffer), String> {
    prepare_started_entry_provider(source, mode, None, root, policy, options, size, permit)
}

/// The shared provider preparation, finishing a navigation load that an
/// earlier worker started when one is supplied.
#[allow(clippy::too_many_arguments)] // The shared factory's inputs plus the started load.
fn prepare_started_entry_provider(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    started: Option<NavigationContinuation>,
    root: &Path,
    policy: EntryPolicy,
    options: EntryProviderOptions,
    size: ScreenSize,
    permit: &WorkerPermit,
) -> Result<(BufferKey, Buffer), String> {
    let budget = size.height.max(1);
    let load = permit.trace_task("entry-load", || {
        if options.presentation == EntryPresentation::Preview {
            Ok(EntryLoad {
                snapshot: source.load_preview(root, policy, budget, permit)?,
                discovery: None,
            })
        } else if let Some(started) = started {
            started(budget, permit)
        } else {
            source.load_navigation(root, policy, budget, permit)
        }
    })?;
    prepare_loaded_entry_provider(source, mode, load, policy, options, size, permit)
}

fn prepare_loaded_entry_provider(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    load: EntryLoad,
    policy: EntryPolicy,
    options: EntryProviderOptions,
    size: ScreenSize,
    permit: &WorkerPermit,
) -> Result<(BufferKey, Buffer), String> {
    let startup = options.pick_startup.clone();
    let startup_query = options
        .pick_startup
        .as_ref()
        .map(|startup| startup.query.clone());
    let (key, mut buffer) = permit.trace_task("entry-assemble", || {
        assemble_entry_provider(source, mode, load.snapshot, policy, options, size)
    })?;
    let Buffer::Document(document) = &mut buffer else {
        unreachable!("entry providers use a document buffer")
    };
    let app = &mut document.app;
    let layout = app.frame_layout();
    let entries = app.entries.as_mut().expect("assembled entry window");
    let options = entries.search_options;
    let query_text = entries.query.clone();
    let (query, query_error) = match permit.trace_task("entry-query-facts", || {
        Arc::clone(&entries.snapshot).prepare_query(&query_text, options, permit)
    }) {
        Ok(Some(query)) => (query, None),
        Ok(None) => (
            Arc::new(LegacyQuery {
                snapshot: entries.snapshot.clone(),
                query: query_text.clone(),
            }) as Arc<dyn EntryQuery>,
            None,
        ),
        Err(error) if startup_query.is_some() => {
            let fallback = match Arc::clone(&entries.snapshot).prepare_query("", options, permit)? {
                Some(query) => query,
                None => Arc::new(LegacyQuery {
                    snapshot: entries.snapshot.clone(),
                    query: String::new(),
                }),
            };
            (fallback, Some(error))
        }
        Err(error) => return Err(error),
    };
    let facts = OwnedQuery::new(query);
    entries.preview_placement = facts.preview_placement();
    entries.adopt_geometry(layout);
    let pair = entries.allocations(layout);
    let selected = query_error
        .is_none()
        .then(|| {
            (entries.presentation == EntryPresentation::Navigation)
                .then(|| entries.snapshot.initial_selection())
                .flatten()
        })
        .flatten();
    let mut projection = permit.trace_task("entry-project", || {
        facts.project(
            pair.entries.height.max(1),
            pair.entries.width,
            selected,
            permit,
        )
    })?;
    if let Some(path) = startup
        .as_ref()
        .and_then(|startup| startup.preferred.as_ref())
    {
        projection.prefer_initial(path.clone());
    }
    if let Some(location) = startup
        .as_ref()
        .and_then(|startup| startup.location.as_ref())
    {
        if projection.selected.as_deref() != Some(location.path.as_path())
            && entries.snapshot.discovery_complete()
        {
            return Err("Resumed location is outside the picker listing".to_owned());
        }
        entries.startup_location = Some(resolve_startup_location(location, permit)?);
    }
    entries.query_key = Some(QueryKey {
        directory_scope: entries
            .directory_scope
            .as_ref()
            .map(|path| path.as_os_str().to_owned()),
        revision: 0,
        query: query_text,
        options,
    });
    entries.query_facts = Some(facts);
    entries.startup_query_error = query_error;
    permit.trace_task("entry-install", || {
        entries.install_projection(
            Prepared::new(0, projection).prepare_chrome(&entries.snapshot, permit)?,
        );
        Ok(())
    })?;
    entries
        .buffer
        .current
        .lock()
        .map_err(|_| "Entry state unavailable")?
        .discovery = load.discovery;
    entries.dirty |= ENTRY_DISCOVERY;
    Ok((key, buffer))
}

fn load_project_entries(
    source: &'static dyn EntrySource,
    file_location: &Path,
    navigation: Option<&crate::resource::NavigationContext>,
    size: ScreenSize,
    permit: &WorkerPermit,
) -> Result<(Option<super::root_policy::RootPolicy>, EntryLoad), String> {
    let root_policy = permit.trace_task("entry-roots", || {
        source.navigation_roots(file_location, navigation, permit)
    })?;
    let root = root_policy.as_ref().map_or_else(
        || file_location.parent().unwrap_or(Path::new(".")),
        |policy| policy.initial_root(),
    );
    let load = permit.trace_task("entry-load", || {
        source.load_navigation(root, EntryPolicy::default(), size.height.max(1), permit)
    })?;
    Ok((root_policy, load))
}

/// Speculation retains a provisional factory product, never a live window.
/// Private discovery and metadata jobs are cancelled before the ticket is kept;
/// a foreground fresh load supplies their authoritative replacements.
pub(super) fn prepare_speculative_project(
    file_location: &Path,
    navigation: Option<&crate::resource::NavigationContext>,
    size: ScreenSize,
    permit: &WorkerPermit,
) -> Result<Option<(BufferKey, Buffer)>, String> {
    let mode = crate::mode::launcher_mode();
    let source = mode.entries().expect("directory mode has an entry source");
    let (root_policy, load) =
        load_project_entries(source, file_location, navigation, size, permit)?;
    prepare_speculative_load(
        source,
        mode,
        load,
        EntryPolicy::default(),
        EntryProviderOptions {
            root_policy,
            ..EntryProviderOptions::default()
        },
        size,
        1,
        permit,
    )
}

#[allow(clippy::too_many_arguments)] // Shared accounting covers project and reroot products.
fn prepare_speculative_load(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    load: EntryLoad,
    policy: EntryPolicy,
    options: EntryProviderOptions,
    size: ScreenSize,
    budget_divisor: usize,
    permit: &WorkerPermit,
) -> Result<Option<(BufferKey, Buffer)>, String> {
    let max_fact_bytes = 2 * 1024 * 1024 / budget_divisor;
    let max_prepared_bytes = 4 * 1024 * 1024 / budget_divisor;
    let max_rows = 4096 / budget_divisor;
    let Some(fact_bytes) = load.snapshot.cache_retained_bytes() else {
        return Ok(None);
    };
    if fact_bytes > max_fact_bytes {
        return Ok(None);
    }
    let (key, mut buffer) =
        prepare_loaded_entry_provider(source, mode, load, policy, options, size, permit)?;
    let entries = buffer.entry_window().expect("prepared entry window");
    if entries.projection.rows.len() > max_rows {
        return Ok(None);
    }
    let mut retained = fact_bytes
        .saturating_add(entries.projection.rows.capacity() * std::mem::size_of::<EntryRow>())
        .saturating_add(entries.selectable.capacity() * std::mem::size_of::<usize>())
        .saturating_add(entries.matches.capacity() * std::mem::size_of::<usize>());
    for row in &entries.projection.rows {
        permit.check()?;
        retained = retained
            .saturating_add(row.text.capacity())
            .saturating_add(row.highlights.capacity() * std::mem::size_of::<(usize, usize)>())
            .saturating_add(row.target.as_ref().map_or(0, |(path, _)| path.capacity()));
    }
    let Some(query_bytes) = entries
        .query_facts
        .as_ref()
        .and_then(OwnedQuery::cache_retained_bytes)
    else {
        return Ok(None);
    };
    if retained.saturating_add(query_bytes) > max_prepared_bytes {
        return Ok(None);
    }
    entries.metadata_job = None;
    entries.metadata_path = None;
    entries.metadata_details.clear();
    entries
        .buffer
        .current
        .lock()
        .map_err(|_| "Entry state unavailable")?
        .discovery = None;
    Ok(Some((key, buffer)))
}

pub(super) fn prepare_speculative_directories(
    key: speculative::DirectoryKey,
    permit: &WorkerPermit,
) -> Result<speculative::RawProducts, String> {
    let mode = key.origin.provider;
    let source = mode.entries().expect("entry mode has an entry source");
    let mut products = Vec::new();
    for root in [key.parent.as_ref(), key.child.as_ref()]
        .into_iter()
        .flatten()
    {
        if products
            .iter()
            .any(|(existing, _): &(Option<PathBuf>, _)| existing.as_ref() == Some(root))
        {
            continue;
        }
        permit.check()?;
        let load =
            match source.load_navigation(root, key.policy, key.origin.size.height.max(1), permit) {
                Ok(load) => load,
                Err(_) => {
                    permit.check()?;
                    continue;
                }
            };
        let options = EntryProviderOptions {
            root_policy: key.root_policy.clone(),
            invocation: key.invocation,
            ..EntryProviderOptions::default()
        };
        if let Ok(Some(product)) = prepare_speculative_load(
            source,
            mode,
            load,
            key.policy,
            options,
            key.origin.size,
            2,
            permit,
        ) {
            products.push((Some(root.clone()), product));
        }
    }
    permit.check()?;
    Ok(products)
}

fn prepare_project_provider(
    mode: &'static MajorMode,
    file_location: &Path,
    navigation: Option<&crate::resource::NavigationContext>,
    size: ScreenSize,
    warmed: Option<speculative::Prepared>,
    host: WindowRef,
    permit: &WorkerPermit,
) -> Result<(BufferKey, Buffer), String> {
    let source = mode.entries().expect("entry mode has an entry source");
    // Always rescan with the current ignore policy. Root timestamps alone do
    // not witness edits to ignore files or an external Git excludes file.
    let (root_policy, load) =
        load_project_entries(source, file_location, navigation, size, permit)?;
    prepare_validated_entry_provider(
        source,
        mode,
        load,
        EntryPolicy::default(),
        EntryProviderOptions {
            host: Some(host),
            root_policy,
            ..EntryProviderOptions::default()
        },
        size,
        warmed,
        permit,
    )
}

#[allow(clippy::too_many_arguments)] // Both opening paths share the same freshness proof.
fn prepare_validated_entry_provider(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    mut load: EntryLoad,
    policy: EntryPolicy,
    options: EntryProviderOptions,
    size: ScreenSize,
    warmed: Option<speculative::Prepared>,
    permit: &WorkerPermit,
) -> Result<(BufferKey, Buffer), String> {
    let host = options.host.unwrap_or(WindowRef::PRIMARY);
    if let Some(warmed) = warmed {
        let (key, mut buffer) = warmed.into_inner(permit);
        if let Buffer::Document(document) = &mut buffer {
            document.app.frame_id = host.frame;
            document.app.window_id = host.window;
        }
        let entries = buffer.entry_window().expect("speculative entry window");
        let same_owner = entries.buffer.mode == mode
            && entries.buffer.root_policy == options.root_policy
            && entries.snapshot.root() == load.snapshot.root()
            && entries.invocation == options.invocation
            && entries.theme == super::faces::generation()
            && entries.refresh_policy == policy;
        let same_facts = same_owner
            && permit.trace_task("entry-cache-validate", || {
                entries
                    .snapshot
                    .same_entries(load.snapshot.as_ref(), permit)
            })?;
        if same_facts {
            entries
                .publication
                .reset_initial_context(crate::event_trace::current());
            entries
                .buffer
                .current
                .lock()
                .map_err(|_| "Entry state unavailable")?
                .discovery = load.discovery.take();
            entries.dirty |= ENTRY_DISCOVERY | ENTRY_DELIVERY;
            entries.select_metadata();
            crate::event_trace::attribute(
                "ov.entry.preparation",
                crate::event_trace::AttributeValue::Text("reused-after-fresh-scan"),
            );
            return Ok((key, buffer));
        }
        // The rejected provisional product is released on this worker.
        drop(buffer);
    }
    prepare_loaded_entry_provider(source, mode, load, policy, options, size, permit)
}

fn resolve_startup_location(
    location: &crate::navigation_target::PathLocation,
    permit: &WorkerPermit,
) -> Result<StartupLocation, String> {
    let resource =
        crate::loading::read_file_snapshot_bounded(&location.path, permit, 4 * 1024 * 1024)
            .map_err(|error| error.to_string())?;
    let (byte, line, column) = resource
        .checked_line_column(location.line, location.column, permit)?
        .ok_or_else(|| "Resumed file is not UTF-8 text".to_owned())?;
    let stamp = resource
        .file_stamp
        .clone()
        .ok_or_else(|| "Resumed file lacks a physical stamp".to_owned())?;
    let hint = SourceHint { stamp, byte };
    let label = format!(
        "{}:{}:{}",
        crate::paths::display_path(&location.path),
        line,
        column
    );
    let candidate =
        crate::directory::candidate_for(location.path.clone(), Some(hint.clone()), label);
    Ok(StartupLocation {
        path: location.path.clone(),
        hint,
        candidate,
    })
}

fn assemble_entry_provider(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    snapshot: Arc<dyn EntrySnapshot>,
    policy: EntryPolicy,
    options: EntryProviderOptions,
    size: ScreenSize,
) -> Result<(BufferKey, Buffer), String> {
    let EntryProviderOptions {
        presentation,
        picker,
        root_policy,
        invocation,
        pick_startup,
        host,
    } = options;
    let path = source.buffer_path(snapshot.root());
    let document = OutlineDocument::from_projection(
        mode,
        Projection::plain(Cow::Owned(format!(
            "{}\n",
            ov_text::sanitize_label_owned(snapshot.root().to_string_lossy().into_owned())
        ))),
    )?;
    let mut app = App::from_document(&document, &path, size.width, size.height);
    if let Some(host) = host {
        app.frame_id = host.frame;
        app.window_id = host.window;
    }
    let mut entries = EntryWindow::from_snapshot(
        source,
        mode,
        OwnedSnapshot::new(snapshot),
        policy,
        root_policy,
    );
    entries.invocation = invocation;
    entries.presentation = presentation;
    entries.previewing = presentation == EntryPresentation::Navigation;
    if let Some(startup) = pick_startup.as_ref() {
        entries.configure_pick_startup(startup);
    }
    app.entries = Some(entries);
    if let Some(picker) = picker {
        super::buffer::PickerPanel::set_picker(&mut app, Some(picker));
    }
    // Attaching the entry capability changes the carrier's header policy.
    // Resolve geometry from that final object, never the temporary plain carrier.
    let layout = app.frame_layout();
    app.entries
        .as_mut()
        .expect("attached entry window")
        .adopt_geometry(layout);
    Ok((
        (path, None),
        Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
    ))
}

fn prepare_seed_provider(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    root: &Path,
    policy: EntryPolicy,
    pick_startup: Option<&PickStartup>,
    size: ScreenSize,
) -> Result<Option<(BufferKey, Buffer)>, String> {
    let Some(snapshot) = source.seed(root, policy) else {
        return Ok(None);
    };
    let (key, mut buffer) = assemble_entry_provider(
        source,
        mode,
        snapshot,
        policy,
        EntryProviderOptions {
            invocation: EntryInvocation::Launcher,
            pick_startup: pick_startup.cloned(),
            ..EntryProviderOptions::default()
        },
        size,
    )?;
    let Buffer::Document(document) = &mut buffer else {
        unreachable!("entry providers use a document buffer")
    };
    let entries = document
        .app
        .entries
        .as_mut()
        .expect("assembled entry window");
    entries.opening_pending = true;
    entries.dirty |= ENTRY_PREVIEW;
    entries.unprepared = true;
    entries.previewing = false;
    Ok(Some((key, buffer)))
}

pub(super) struct Opening {
    origin: BufferKey,
    window: WindowRef,
    requested_root: PathBuf,
    root_policy: Option<super::root_policy::RootPolicy>,
    job: WorkerJob<(BufferKey, Buffer)>,
    root_zoomed: bool,
    preserve_query: bool,
}
impl Opening {
    /// Poll a pending entry replacement only while its originating buffer and
    /// window remain selected and no overlay owns the frame. A completed
    /// result is consumed once; cancellation does not request a redraw.
    pub(super) fn poll_or_cancel(
        slot: &mut Option<Self>,
        nav: &mut Navigation,
        overlay_active: bool,
    ) -> bool {
        let Some(opening) = slot.as_ref() else {
            return false;
        };
        if overlay_active || !opening.applicable(nav) {
            *slot = None;
            if let Some(entries) = &mut nav.app.entries {
                entries.cancel_opening();
            }
            return false;
        }
        if opening.poll(nav).is_some() {
            *slot = None;
            true
        } else {
            false
        }
    }

    pub(super) fn start_launcher(
        nav: &Navigation,
        launch: EntryLaunch,
        policy: EntryPolicy,
        size: ScreenSize,
        prefetch: Option<LaunchPrefetch>,
    ) -> Option<Self> {
        let mode = launch.mode;
        let source = mode.entries()?;
        let origin = nav.key();
        let window = nav.selected_window_ref();
        let requested_root = match &launch.root {
            EntryRootStart::Project => launch.invocation_directory.clone(),
            EntryRootStart::Explicit(root) => root.clone(),
        };
        // A prefetch started for another policy cannot serve this opening.
        let prefetch = prefetch.filter(|prefetch| prefetch.policy == policy);
        Some(Self {
            root_zoomed: false,
            preserve_query: false,
            origin,
            window,
            requested_root: requested_root.clone(),
            root_policy: None,
            job: WorkerJob::spawn_waking("entry-launch", move |permit| {
                let (root_policy, root, started) = match prefetch {
                    // The prefetch's own worker checks its permit; this wait
                    // lasts at most its root resolution and first read.
                    Some(prefetch) => prefetch.job.wait_result()?.into_parts(),
                    None => {
                        let (root_policy, root) = launch.resolve_root(source, permit)?;
                        (root_policy, root, None)
                    }
                };
                permit.check()?;
                let (key, buffer) = prepare_started_entry_provider(
                    source,
                    mode,
                    started,
                    &root,
                    policy,
                    EntryProviderOptions {
                        host: Some(window),
                        root_policy,
                        invocation: EntryInvocation::Launcher,
                        pick_startup: launch.pick_startup.clone(),
                        ..EntryProviderOptions::default()
                    },
                    size,
                    permit,
                )?;
                Ok((key, buffer))
            }),
        })
    }
    #[cfg(test)]
    pub(super) fn start(
        nav: &Navigation,
        mode: &'static MajorMode,
        root: PathBuf,
        size: ScreenSize,
    ) -> Option<Self> {
        Self::start_with_invocation(nav, mode, root, size, EntryInvocation::Buffer)
    }
    #[cfg(test)]
    fn start_with_invocation(
        nav: &Navigation,
        mode: &'static MajorMode,
        root: PathBuf,
        size: ScreenSize,
        invocation: EntryInvocation,
    ) -> Option<Self> {
        let source = mode.entries()?;
        let origin = nav.key();
        let window = nav.selected_window_ref();
        let requested_root = root.clone();
        Some(Self {
            root_zoomed: false,
            preserve_query: false,
            origin,
            window,
            requested_root,
            root_policy: None,
            job: WorkerJob::spawn_waking("entry-open", move |permit| {
                prepare_entry_provider(
                    source,
                    mode,
                    &root,
                    EntryPolicy::default(),
                    EntryProviderOptions {
                        host: Some(window),
                        invocation,
                        ..EntryProviderOptions::default()
                    },
                    size,
                    permit,
                )
            }),
        })
    }
    pub(super) fn start_project(
        nav: &mut Navigation,
        mode: &'static MajorMode,
        size: ScreenSize,
    ) -> Option<Self> {
        mode.entries()?;
        let origin = nav.key();
        let window = nav.selected_window_ref();
        let file_location = nav.location().path;
        let navigation = nav.filesystem_navigation_context();
        let warmed = nav.entry_prefetch_key(size).and_then(|mut key| {
            key.provider = mode;
            nav.entry_prefetch.take_ready(key)
        });
        Some(Self {
            root_zoomed: false,
            preserve_query: false,
            origin,
            window,
            requested_root: file_location.parent().unwrap_or(Path::new(".")).to_owned(),
            root_policy: None,
            job: WorkerJob::spawn_waking("entry-open", move |permit| {
                prepare_project_provider(
                    mode,
                    &file_location,
                    navigation.as_deref(),
                    size,
                    warmed,
                    window,
                    permit,
                )
            }),
        })
    }
    pub(super) fn reroot(
        nav: &mut Navigation,
        mode: &'static MajorMode,
        root: PathBuf,
        root_policy: Option<super::root_policy::RootPolicy>,
        size: ScreenSize,
    ) -> Option<Self> {
        let invocation = nav
            .app
            .entries
            .as_ref()
            .map_or(EntryInvocation::Buffer, |entries| entries.invocation);
        let source = mode.entries()?;
        let request = nav.directory_prefetch_key(size).and_then(|key| {
            if key.origin.provider == mode
                && (key.parent == Some(root.as_path()) || key.child == Some(root.as_path()))
            {
                Some(key.owned())
            } else {
                None
            }
        });
        let warmed = if let Some(key) = request {
            nav.entry_prefetch.take_directory(key, &root)
        } else {
            nav.entry_prefetch.reconcile(None);
            None
        };
        let origin = nav.key();
        let window = nav.selected_window_ref();
        let requested_root = root.clone();
        let job_policy = root_policy.clone();
        let root_zoomed = root_policy.is_some()
            && nav
                .app
                .entries
                .as_ref()
                .is_some_and(|entries| entries.root_zoomed)
            && root_policy
                .as_ref()
                .and_then(|policy| policy.project_root.as_ref())
                != Some(&root);
        Some(Self {
            root_zoomed,
            preserve_query: false,
            origin,
            window,
            requested_root,
            root_policy,
            job: WorkerJob::spawn_waking("entry-open", move |permit| {
                let policy = EntryPolicy::default();
                let load = permit.trace_task("entry-load", || {
                    source.load_navigation(&root, policy, size.height.max(1), permit)
                })?;
                prepare_validated_entry_provider(
                    source,
                    mode,
                    load,
                    policy,
                    EntryProviderOptions {
                        host: Some(window),
                        root_policy: job_policy,
                        invocation,
                        ..EntryProviderOptions::default()
                    },
                    size,
                    warmed,
                    permit,
                )
            }),
        })
    }
    pub(super) fn enter_directory(
        nav: &mut Navigation,
        mode: &'static MajorMode,
        root: PathBuf,
        root_policy: Option<super::root_policy::RootPolicy>,
        size: ScreenSize,
    ) -> Option<Self> {
        let mut opening = Self::reroot(nav, mode, root, root_policy, size)?;
        opening.root_zoomed = opening
            .root_policy
            .as_ref()
            .and_then(|policy| policy.project_root.as_ref())
            != Some(&opening.requested_root);
        Some(opening)
    }

    /// A chosen external directory starts fresh invocation/project endpoints.
    pub(super) fn jump(
        nav: &mut Navigation,
        root: PathBuf,
        policy: super::root_policy::RootPolicy,
        size: ScreenSize,
    ) -> Option<Self> {
        let mut opening =
            Self::reroot(nav, crate::mode::launcher_mode(), root, Some(policy), size)?;
        opening.root_zoomed = false;
        Some(opening)
    }

    pub(super) fn toggle_root(
        nav: &mut Navigation,
        pending: Option<&Self>,
        size: ScreenSize,
    ) -> Result<Option<Self>, &'static str> {
        let Some(entries) = nav.app.entries.as_ref() else {
            return Ok(None);
        };
        let pending = pending.filter(|opening| opening.applicable(nav));
        let zoomed = pending.map_or(entries.root_zoomed, |opening| opening.root_zoomed);
        let target = pending.and_then(Self::requested_toggle_root).or_else(|| {
            entries.root_policy().map(|policy| {
                policy
                    .entry_toggle_target(entries.root(), zoomed)
                    .map(Path::to_owned)
            })
        });
        let Some(root) = target else { return Ok(None) };
        let policy = entries.root_policy().cloned();
        let mode = nav.major_mode();
        let mut opening = Self::reroot(nav, mode, root?, policy, size);
        if let Some(opening) = opening.as_mut() {
            opening.preserve_query = zoomed;
            opening.root_zoomed = false;
        }
        Ok(opening)
    }

    pub(super) fn requested_toggle_root(&self) -> Option<Result<PathBuf, &'static str>> {
        Some(
            self.root_policy
                .as_ref()?
                .entry_toggle_target(&self.requested_root, self.root_zoomed)
                .map(Path::to_owned),
        )
    }
    pub(super) fn applicable(&self, nav: &Navigation) -> bool {
        self.origin == nav.key() && self.window == nav.selected_window_ref()
    }
    pub(super) fn poll(&self, nav: &mut Navigation) -> Option<()> {
        let result = self.job.poll()?;
        if !self.applicable(nav) {
            return Some(());
        }
        // Installation belongs to the opening's cause, not the input or worker
        // wake whose collection turn found its result. Idle polls emit nothing.
        let _owner = self
            .job
            .initiating_context()
            .map(crate::event_trace::context_guard)
            .unwrap_or_else(crate::event_trace::without_context);
        let _admission = crate::event_trace::stage("entry opening admission");
        match result {
            Ok((key, mut buffer)) => {
                // Capture the live window at guarded installation, so edits
                // while the replacement prepares remain in FIFO order.
                let query = self
                    .preserve_query
                    .then(|| {
                        nav.app
                            .entries
                            .as_ref()
                            .map(|entries| (entries.query.clone(), entries.input_cursor))
                    })
                    .flatten();
                let Buffer::Document(document) = &mut buffer else {
                    unreachable!("entry openings prepare document carriers")
                };
                if let Some(entries) = document.app.entries.as_mut() {
                    entries.root_zoomed = self.root_zoomed;
                    if let Some((query, cursor)) = query {
                        entries.query = query;
                        entries.input_cursor = cursor;
                        entries.keep_initial_focus = true;
                        entries.preferred_target =
                            entries
                                .snapshot
                                .initial_selection()
                                .map(|path| EntryIdentity {
                                    path: path.to_owned(),
                                    location: None,
                                    matched: false,
                                });
                        entries.tree.top = 0;
                        entries.schedule();
                    }
                }
                // Rerooting replaces the directory interpretation; the ordinary
                // return history still leads to the file that opened the tree.
                let leave = if nav.app.entries.is_some() {
                    Leave::STEP
                } else {
                    Leave::FORWARD
                };
                let destination = self
                    .job
                    .initiating_context()
                    .filter(|_| crate::event_trace::enabled())
                    .map(|context| {
                        super::interaction_context::resource_record(
                            context.event_id,
                            crate::event_trace::ResourceRole::Destination,
                            document
                                .app
                                .entries
                                .as_ref()
                                .map_or(key.0.as_path(), |entries| entries.root()),
                        )
                    });
                if !nav.switch_buffer(key, buffer, leave) {
                    if let Some(entries) = &mut nav.app.entries {
                        if entries.opening_pending() {
                            entries.fail_opening("Could not install the directory view".to_owned());
                        }
                    }
                } else if let Some(record) = destination {
                    crate::event_trace::emit(record);
                }
            }
            Err(error) => {
                if let Some(entries) = &mut nav.app.entries {
                    if entries.opening_pending() {
                        entries.fail_opening(error.clone());
                    }
                }
                nav.echo(error);
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod profile_harness;

#[cfg(test)]
pub(super) fn gated_source_for_test(
    source: &'static dyn EntrySource,
) -> (
    &'static dyn EntrySource,
    &'static std::sync::atomic::AtomicBool,
) {
    struct GatedSource {
        source: &'static dyn EntrySource,
        open: std::sync::atomic::AtomicBool,
    }
    impl EntrySource for GatedSource {
        fn load(
            &self,
            root: &Path,
            policy: EntryPolicy,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            self.source.load(root, policy, permit)
        }
        fn load_preview(
            &self,
            root: &Path,
            policy: EntryPolicy,
            rows: usize,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            while !self.open.load(std::sync::atomic::Ordering::Acquire) {
                permit.check()?;
                std::thread::sleep(Duration::from_millis(1));
            }
            self.source.load_preview(root, policy, rows, permit)
        }
    }
    // EntrySource is retained for the buffer lifetime; leak only this tiny
    // test provider, while its workers and snapshots keep ordinary ownership.
    let source = Box::leak(Box::new(GatedSource {
        source,
        open: std::sync::atomic::AtomicBool::new(false),
    }));
    (source, &source.open)
}

#[cfg(test)]
mod tests {
    use super::super::window::PanelRequest;
    use super::*;
    use crate::alloc_count::count_allocations;
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::time::{Duration, Instant};

    impl EntryWindow {
        fn new(
            source: &'static dyn EntrySource,
            snapshot: Arc<dyn EntrySnapshot>,
            policy: EntryPolicy,
        ) -> Self {
            Self::from_snapshot(
                source,
                &crate::mode::DIRECTORY_MODE,
                OwnedSnapshot::new(snapshot),
                policy,
                None,
            )
        }
    }

    struct Source;
    static SOURCE: Source = Source;
    struct Snapshot {
        root: PathBuf,
        hidden: bool,
    }
    impl EntrySource for Source {
        fn load(
            &self,
            root: &Path,
            policy: EntryPolicy,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            permit.check()?;
            Ok(Arc::new(Snapshot {
                root: root.to_owned(),
                hidden: policy.hidden,
            }))
        }
    }
    impl EntrySnapshot for Snapshot {
        fn root(&self) -> &Path {
            &self.root
        }
        fn prepare(
            &self,
            query: &str,
            _: usize,
            selected: Option<&Path>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            permit.check()?;
            let matcher = super::super::Orderless::new(query);
            let mut rows = vec![EntryRow {
                candidate: None,
                matched: false,
                text: "root/".to_owned(),
                highlights: Vec::new(),
                level: 0,
                target: Some((self.root.clone(), true)),
                location: None,
                gutter: TreeGutter::default(),
            }];
            for name in ["alpha", "beta", ".hidden"] {
                if name == ".hidden" && !self.hidden {
                    continue;
                }
                if matcher.matches(name) {
                    rows.push(EntryRow {
                        candidate: None,
                        matched: true,
                        text: format!("  {name}/"),
                        highlights: matcher
                            .ranges(name)
                            .into_iter()
                            .map(|(a, b)| (a + 2, b + 2))
                            .collect(),
                        level: 1,
                        target: Some((self.root.join(name), true)),
                        location: None,
                        gutter: TreeGutter::default(),
                    });
                }
                if name == "alpha" {
                    rows.push(EntryRow {
                        candidate: None,
                        matched: false,
                        text: "    10 unlisted".to_owned(),
                        highlights: Vec::new(),
                        level: 2,
                        target: None,
                        location: None,
                        gutter: TreeGutter::default(),
                    });
                }
            }
            let selected = selected
                .filter(|path| {
                    rows.iter()
                        .skip(1)
                        .any(|row| row.target.as_ref().is_some_and(|target| target.0 == *path))
                })
                .map(Path::to_owned)
                .or_else(|| {
                    rows.iter()
                        .skip(1)
                        .find_map(|row| row.target.as_ref().map(|target| target.0.clone()))
                });
            Ok(EntryProjection {
                keyboard_start_row: 1,
                match_face: crate::tui::faces::SEARCH_MATCH,
                matched: rows
                    .iter()
                    .skip(1)
                    .filter(|row| row.target.is_some())
                    .count(),
                rows,
                partial: false,
                overflow: false,
                selected,
            })
        }
    }
    fn window() -> EntryWindow {
        let mut window = EntryWindow::new(
            &SOURCE,
            Arc::new(Snapshot {
                root: PathBuf::from("/directory-fixture"),
                hidden: false,
            }),
            EntryPolicy::default(),
        );
        window.size = (54, 20);
        window.dirty &= !ENTRY_GEOMETRY;
        window.schedule();
        settle(&mut window);
        window
    }

    #[test]
    fn prepared_entry_labels_preserve_paths_without_input_filesystem_probes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let fixture = FileFixture::new("prepared-labels-界");
        std::fs::write(fixture.0.join(".git"), "gitdir: elsewhere").unwrap();
        let root = fixture.0.clone();
        let snapshot: Arc<dyn EntrySnapshot> = Arc::new(Snapshot {
            root: root.clone(),
            hidden: true,
        });
        let counter = Arc::new(AtomicUsize::new(0));
        let probes = counter.clone();
        let probe: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            probes.fetch_add(1, Ordering::Relaxed);
        });
        let worker_probe = probe.clone();
        let worker_counter = counter.clone();
        let worker_snapshot = OwnedSnapshot::new(snapshot.clone());
        let mut job = WorkerJob::spawn("entry-label-test", move |permit| {
            crate::paths::with_display_path_filesystem_probe(worker_probe, || {
                let mut projection = worker_snapshot.prepare("", 30, None, permit)?;
                for name in ["界-é", "./missing", "missing", "control\nname"] {
                    projection.rows.push(EntryRow {
                        candidate: None,
                        text: name.to_owned(),
                        highlights: Vec::new(),
                        level: 1,
                        matched: true,
                        target: Some((root.join(name), false)),
                        location: None,
                        gutter: TreeGutter::default(),
                    });
                }
                let prepared =
                    Prepared::new(0, projection).prepare_chrome(&worker_snapshot, permit)?;
                let probes = worker_counter.load(Ordering::Relaxed);
                let _repeated = EntryChrome::prepare(
                    worker_snapshot.root(),
                    &prepared.projection.rows,
                    &worker_snapshot.0 .0.as_ref().unwrap().labels,
                    permit,
                )?;
                assert_eq!(
                    worker_counter.load(Ordering::Relaxed),
                    probes,
                    "the same snapshot reuses its resolved path labels"
                );
                Ok(prepared)
            })
        });
        job.wait_ready();
        let prepared = job.poll().unwrap().unwrap();
        assert!(
            counter.load(Ordering::Relaxed) > 0,
            "worker probes are injected"
        );
        let expected_root = crate::paths::display_path(&fixture.0);
        let expected: Vec<_> = prepared
            .selectable
            .iter()
            .map(|row| {
                crate::paths::display_path(
                    &prepared.projection.rows[*row].target.as_ref().unwrap().0,
                )
            })
            .collect();
        assert!(expected.iter().any(|label| label == "界-é"));
        counter.store(0, Ordering::Relaxed);
        crate::paths::with_display_path_filesystem_probe(probe, || {
            let mut entries = EntryWindow::new(&SOURCE, snapshot, EntryPolicy::default());
            entries.previewing = false;
            entries.install_projection(prepared);
            assert_eq!(entries.selection_work.chrome.root, expected_root);
            for _ in 0..3 {
                for (index, label) in expected.iter().enumerate() {
                    entries.selected = index;
                    entries.select_metadata();
                    assert_eq!(entries.modeline_path(), label);
                }
            }
            let (_, allocations) = count_allocations(|| {
                for step in 0..100 {
                    entries.selected = step % expected.len();
                    entries.select_metadata();
                }
            });
            assert!(
                allocations <= 200,
                "warm label selection allocated {allocations}"
            );
            assert_eq!(
                counter.load(Ordering::Relaxed),
                0,
                "input thread probed labels"
            );
        });
    }

    #[test]
    fn interaction_readiness_tracks_query_but_excludes_discovery_and_metadata() {
        let mut entries = window();
        assert!(!entries.interaction_pending());
        entries.query = "alpha".to_owned();
        entries.schedule();
        assert!(entries.interaction_pending());
        assert!(entries.interaction_task_pending());
        settle(&mut entries);
        assert!(!entries.interaction_pending());
        assert!(!entries.interaction_task_pending());
        entries.size = (100, 20);
        entries.schedule();
        assert!(entries.job.is_some());
        assert!(entries.interaction_pending());
        assert!(entries.interaction_task_pending());
        settle(&mut entries);
        let (discovery, discovery_sender) = WorkerJob::expired_for_test();
        entries.buffer.current.lock().unwrap().discovery = Some(discovery);
        entries.dirty |= ENTRY_DISCOVERY;
        let (metadata, metadata_sender) = WorkerJob::expired_for_test();
        entries.metadata_job = Some(metadata);
        entries.dirty |= ENTRY_METADATA;
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!entries.interaction_pending());
                assert!(!entries.interaction_task_pending());
            }
        });
        assert_eq!(allocations, 0);
        drop((discovery_sender, metadata_sender));
    }
    #[test]
    fn ordinary_entry_host_publishes_while_its_first_preview_is_gated() {
        use std::sync::atomic::Ordering;
        let (source, gate) = gated_source_for_test(&SOURCE);
        let fixture = FileFixture::new("gated-host-readiness");
        std::fs::create_dir(fixture.0.join("alpha")).unwrap();
        std::fs::create_dir(fixture.0.join("beta")).unwrap();
        for width in [100, 54] {
            let layout =
                App::new("* Owner\n", &fixture.0.join("owner.org"), width, 30).frame_layout();
            let mut entries = EntryWindow::new(
                source,
                Arc::new(Snapshot {
                    root: fixture.0.clone(),
                    hidden: false,
                }),
                EntryPolicy::default(),
            );
            entries.fit(layout);
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !entries.acceptance_ready() || entries.selected_target().is_none() {
                entries.poll();
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(entries.preview.waiting(), "the worker gate is closed");
            assert!(!entries.interaction_pending(), "preview is not host work");
            assert!(!entries.interaction_task_pending());
            assert!(!entries.holding_preview_frame());
            let before = entries.allocations(layout);
            let mut canvas = Canvas::new(width, 30);
            entries.draw(&mut canvas, layout).unwrap();
            let text = (0..30)
                .map(|row| canvas.row_text(row))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.contains("alpha") && text.contains("beta"), "{text}");
            assert_eq!(entries.minibuffer_prompt().unwrap().label, "Search: ");
            assert!(entries.preview.frame_layout().is_none());
            gate.store(true, Ordering::Release);
            settle(&mut entries);
            assert!(entries.preview.frame_layout().is_some());
            let after = entries.allocations(layout);
            assert_eq!(
                (before.entries, before.preview),
                (after.entries, after.preview)
            );
            gate.store(false, Ordering::Release);
            let previous = entries.preview.displayed_target().unwrap().key.clone();
            entries.named_command(Command::MenuNext);
            assert!(entries.preview.waiting());
            assert!(!entries.interaction_pending());
            assert!(!entries.holding_preview_frame());
            assert_eq!(entries.preview.displayed_target().unwrap().key, previous);
            assert_ne!(entries.selected_target().unwrap().0, previous.0);
            entries.pending_accept = true;
            assert!(
                entries.interaction_pending(),
                "acceptance retains its barrier"
            );
            entries.pending_accept = false;
            gate.store(true, Ordering::Release);
            settle(&mut entries);
            assert_ne!(entries.preview.displayed_target().unwrap().key, previous);
            gate.store(false, Ordering::Release);
        }
    }

    #[test]
    fn asynchronous_preview_readiness_is_shared_by_attached_entry_windows() {
        use super::super::preview::PreviewReadiness;
        let fixture = FileFixture::new("asynchronous-readiness");
        let layout = App::new("* Owner\n", &fixture.0.join("owner.org"), 100, 30).frame_layout();
        let mut entries = fixture.entries();
        assert_eq!(entries.preview_readiness(), PreviewReadiness::Asynchronous);
        entries.load_preview_asynchronously();
        assert_eq!(entries.preview_readiness(), PreviewReadiness::Asynchronous);
        // Attached and handed-over windows share the ordinary asynchronous policy.
        assert_eq!(
            entries.attached().preview_readiness(),
            PreviewReadiness::Asynchronous
        );
        entries.fit(layout);
        settle(&mut entries);
        assert_eq!(
            entries.asynchronous_poll_interval(Instant::now()),
            ENTRY_WORK_POLL
        );
    }
    #[test]
    fn query_preview_geometry_keeps_its_request_context_through_poll_and_flush() {
        let fixture = FileFixture::new("publication-query-preview");
        let owner_path = fixture.0.join("owner.org");
        let nav = Navigation::new(
            App::new("* Owner\n", &owner_path, 100, 30),
            None,
            false,
            owner_path,
        );
        let layout = nav.app.frame_layout();
        let owner = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let opening = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        let mut entries = {
            let _context = crate::event_trace::context_guard(opening);
            let mut entries = fixture.entries();
            // Ordinary directory opening initially selects the protected root.
            // The low-level fixture constructor otherwise selects its first
            // child and already reserves preview space before this query.
            entries.preferred_target = Some(EntryIdentity {
                path: fixture.0.clone(),
                location: None,
                matched: false,
            });
            entries.fit(layout);
            entries
        };
        settle(&mut entries);
        assert_eq!(entries.selected_target(), Some(&(fixture.0.clone(), true)));
        let full_width = entries.size.0;
        assert_eq!(entries.publication.accepted_context(), Some(opening));
        let mut canvas = Canvas::new(100, 30);
        entries.draw_inner(&mut canvas, layout).unwrap();
        entries.stage_preview_paint(owner, layout);
        entries.commit_preview_paint(Some(1), Instant::now());
        assert!(entries.publication.initial_published());

        let query = crate::event_trace::Context::root(crate::event_trace::new_event_id());
        {
            let _context = crate::event_trace::context_guard(query);
            for character in "chosen".chars() {
                assert!(matches!(
                    entries.command(Command::InputSelfInsert, key(KeyCode::Char(character))),
                    Action::Handled
                ));
            }
        }
        assert!(crate::event_trace::current().is_none());
        settle(&mut entries);
        assert_eq!(
            entries.selected_target(),
            Some(&(fixture.0.join("chosen.org"), false))
        );
        assert!(
            entries.size.0 < full_width,
            "the selected preview forces a second listing projection"
        );
        assert_eq!(entries.publication.accepted_context(), Some(query));
        assert_eq!(entries.publication.preview_context(), Some(query));
        entries.draw_inner(&mut canvas, layout).unwrap();
        entries.stage_preview_paint(owner, layout);
        entries.commit_preview_paint(Some(2), Instant::now());
        assert!(!entries.publication.preview_pending());
    }
    fn settle(window: &mut EntryWindow) {
        let due = Instant::now() + Duration::from_secs(3);
        // Settle the available view; a controlled progressive-discovery test
        // may deliberately hold its buffer job while exercising these rows.
        while window.job.is_some()
            || window.query_job.is_some()
            || window.refresh.is_some()
            || window.preview.waiting()
            || window.metadata_job.is_some()
        {
            window.poll();
            assert!(Instant::now() < due, "entry worker did not settle");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn directory_forward_delete_accepts_raw_ctrl_d_from_the_shared_command() {
        let mut window = window();
        window.query = "a界z".to_owned();
        window.input_cursor = 1;

        window.command(
            Command::InputDeleteForward,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );

        assert_eq!(window.query, "az");
        assert_eq!(window.input_cursor, 1);
    }

    #[test]
    fn named_entry_commands_use_command_identity_without_a_physical_key() {
        let mut named = window();
        let mut keyed = window();
        named.query = "a界z".to_owned();
        named.input_cursor = 1;
        keyed.query = named.query.clone();
        keyed.input_cursor = named.input_cursor;

        assert!(matches!(
            named.named_command(Command::InputDeleteForward),
            Action::Handled
        ));
        assert!(matches!(
            keyed.command(Command::InputDeleteForward, key(KeyCode::Up)),
            Action::Handled
        ));
        assert_eq!(named.query, "az");
        assert_eq!(
            (&named.query, named.input_cursor),
            (&keyed.query, keyed.input_cursor)
        );

        assert!(matches!(
            named.named_command(Command::InputStart),
            Action::Handled
        ));
        assert!(matches!(
            keyed.command(Command::InputStart, key(KeyCode::Right)),
            Action::Handled
        ));
        assert_eq!((named.input_cursor, keyed.input_cursor), (0, 0));

        let query = named.query.clone();
        assert!(matches!(
            named.named_command(Command::InputSelfInsert),
            Action::Pass
        ));
        assert_eq!(named.query, query);
    }

    #[test]
    fn named_buffer_boundaries_use_entry_endpoints() {
        let mut named = window();
        let mut direct = window();
        for (command, last) in [(Command::End, true), (Command::Start, false)] {
            assert!(matches!(named.named_command(command), Action::Handled));
            direct.select_endpoint(last);
            assert_eq!(named.selected, direct.selected);
            assert_eq!(named.selected_target(), direct.selected_target());
            assert_eq!(named.tree.cursor, direct.tree.cursor);
        }
    }

    #[test]
    fn named_entry_selection_and_paging_match_the_owner_operations() {
        let mut named = window();
        let mut direct = window();

        assert!(matches!(
            named.named_command(Command::SelectionEnd),
            Action::Handled
        ));
        assert!(matches!(
            direct.command(Command::SelectionEnd, key(KeyCode::Null)),
            Action::Handled
        ));
        assert_eq!(named.selected, direct.selected);
        assert_eq!(named.selected_target(), direct.selected_target());

        assert!(matches!(
            named.named_command(Command::PageDown),
            Action::Handled
        ));
        assert!(matches!(
            direct.command(Command::PageDown, key(KeyCode::Null)),
            Action::Handled
        ));
        assert_eq!(named.tree.cursor, direct.tree.cursor);
        assert_eq!(named.tree.top, direct.tree.top);
    }

    #[test]
    fn spread_directory_rows_select_preview_open_and_step_as_their_files() {
        let fixture = FileFixture::new("spread-rows");
        std::fs::create_dir_all(fixture.0.join("pair")).unwrap();
        for name in ["pair/x.org", "pair/y.org"]
            .into_iter()
            .map(str::to_owned)
            .chain((0..10).map(|file| format!("z{file}.org")))
        {
            std::fs::write(fixture.0.join(name), "* Heading\n").unwrap();
        }
        let mut entries = fixture.entries();
        entries.previewing = false;
        let layout = FrameLayout::single(
            ScreenSize {
                width: 100,
                height: 8,
            },
            PanelRequest::default(),
            1,
        );
        entries.fit(layout);
        entries.query = "org".to_owned();
        entries.schedule();
        settle(&mut entries);
        assert!(entries.projection.overflow);
        let index = |entries: &EntryWindow, name: &str| {
            entries
                .selectable
                .iter()
                .position(|row| {
                    entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.0.join(name)
                })
                .unwrap_or_else(|| panic!("{name} is not selectable"))
        };
        let (x, y) = (index(&entries, "pair/x.org"), index(&entries, "pair/y.org"));
        for (selectable, name) in [(x, "x.org"), (y, "y.org")] {
            let row = &entries.projection.rows[entries.selectable[selectable]];
            assert!(ov_text::strip_ansi(&row.text).ends_with(&format!(" pair/{name}")));
            assert!(row.matched);
            assert!(entries.matches.contains(&selectable));
        }
        assert!(!entries.projection.rows.iter().any(|row| row
            .target
            .as_ref()
            .is_some_and(|target| target.0 == fixture.0.join("pair"))));
        // Match stepping, preview and opening act on each file.
        entries.select_index(x);
        assert!(entries.step_match(true));
        assert_eq!(entries.selected, y);
        assert_eq!(
            entries.selected_target(),
            Some(&(fixture.0.join("pair/y.org"), false))
        );
        assert_eq!(
            entries.preview_target().unwrap().key.0,
            fixture.0.join("pair/y.org")
        );
        assert!(matches!(
            entries.command(Command::MenuAccept, key(KeyCode::Enter)),
            Action::Handled
        ));
        assert!(entries.accepting);
        assert_eq!(
            entries.preview_target().unwrap().key.0,
            fixture.0.join("pair/y.org")
        );
        // Drawn, the leading directory keeps the directory face, the file
        // its own, and an unselected match only shades the name.
        entries.accepting = false;
        entries.previewing = false;
        entries.select_index(y);
        let mut canvas = Canvas::new(100, 8);
        entries.draw(&mut canvas, layout).unwrap();
        let cell = |canvas: &mut Canvas, text: &str, needle: &str| {
            let row = (0..8)
                .find(|row| canvas.row_text(*row).contains(text))
                .unwrap_or_else(|| panic!("{text} is not drawn"));
            let line = canvas.row_text(row);
            let column = line[..line.find(text).unwrap() + text.find(needle).unwrap()]
                .chars()
                .count();
            let cell = canvas.row(row)[column];
            (
                canvas.palette.rgb_of(cell.fg),
                canvas.palette.rgb_of(cell.bg),
                cell.attrs,
            )
        };
        let directory = crate::tui::faces::DIRECTORY_ENTRY_DIRECTORY.get();
        let org = crate::tui::faces::DIRECTORY_ENTRY_ORG.get();
        let shade = crate::tui::faces::DIRECTORY_SEARCH_MATCH.get();
        let (fg, bg, attrs) = cell(&mut canvas, "pair/x.org", "pair");
        assert_eq!((fg, bg), (directory.fg, None));
        assert_ne!(attrs & ov_render::Face::BOLD, 0);
        let (fg, bg, attrs) = cell(&mut canvas, "pair/x.org", "x.");
        assert_eq!((fg, bg, attrs & ov_render::Face::BOLD), (org.fg, None, 0));
        let (fg, bg, attrs) = cell(&mut canvas, "pair/x.org", "org");
        assert_eq!(
            (fg, bg),
            (org.fg, shade.bg),
            "the match keeps the name's colour"
        );
        assert_eq!(attrs & ov_render::Face::BOLD, 0);
        let (_, bg, _) = cell(&mut canvas, "pair/y.org", "org");
        assert_eq!(
            bg,
            crate::tui::faces::SEARCH_CURRENT_MATCH.bg,
            "the selected match"
        );
    }

    #[test]
    fn match_movement_skips_context_but_includes_matching_directories() {
        let fixture = FileFixture::new("match-movement");
        std::fs::create_dir_all(fixture.0.join("a-context")).unwrap();
        std::fs::create_dir_all(fixture.0.join("b-needle-dir")).unwrap();
        std::fs::create_dir_all(fixture.0.join("c-context")).unwrap();
        // The results fit the window, so every directory keeps its own row.
        for name in [
            "a-context/needle.org",
            "c-context/needle.org",
            "c-context/other-needle.org",
        ] {
            std::fs::write(fixture.0.join(name), "* Needle\n").unwrap();
        }
        let mut entries = fixture.entries();
        entries.size = (100, 30);
        entries.schedule();
        settle(&mut entries);
        entries.select_index(0);
        assert_eq!(
            entries.next_matching_index(true),
            Some(1),
            "empty query skips the root"
        );
        assert_eq!(entries.next_matching_index(false), None);
        entries.query = "needle".to_owned();
        entries.schedule();
        settle(&mut entries);
        let index = |entries: &EntryWindow, name: &str| {
            entries
                .selectable
                .iter()
                .position(|row| {
                    entries.projection.rows[*row].target.as_ref().unwrap().0 == fixture.0.join(name)
                })
                .unwrap()
        };
        let first = index(&entries, "a-context/needle.org");
        let directory = index(&entries, "b-needle-dir");
        let context = index(&entries, "c-context");
        let third = index(&entries, "c-context/needle.org");
        let last = index(&entries, "c-context/other-needle.org");
        assert_eq!(entries.matches, vec![first, directory, third, last]);
        entries.select_index(first);
        let query = entries.query.clone();
        entries.command(Command::EntryNextMatch, key(KeyCode::Null));
        assert_eq!(entries.selected, directory);
        assert!(entries.selected_target().unwrap().1);
        entries.command(Command::EntryNextMatch, key(KeyCode::Null));
        assert_eq!(entries.selected, third);
        assert!(entries.step_match(true));
        assert_eq!(entries.selected, last);
        assert!(!entries.step_match(true), "the last match does not wrap");
        entries.select_index(third);
        entries.command(Command::EntryPreviousMatch, key(KeyCode::Null));
        assert_eq!(entries.selected, directory);
        entries.command(Command::MenuNext, key(KeyCode::Down));
        assert_eq!(entries.selected, context, "arrows retain context rows");
        assert!(entries.step_match(false));
        assert_eq!(entries.selected, directory);
        let row = entries.selectable[context];
        assert!(entries.pointer_select(
            row,
            TreeViewport {
                body_start: 0,
                height: 30,
                width: 100,
            },
            Instant::now()
        ));
        assert_eq!(entries.selected, context, "mouse retains context rows");
        assert!(entries.step_match(true));
        assert_eq!(entries.selected, third);
        entries.select_index(first);
        assert!(!entries.step_match(false), "the first match does not wrap");
        assert_eq!(entries.query, query);
        let (_, allocations) = count_allocations(|| {
            for _ in 0..100 {
                assert_eq!(entries.next_matching_index(true), Some(directory));
                assert_eq!(entries.next_matching_index(false), None);
            }
        });
        assert_eq!(allocations, 0);
        entries.query = "no-such-match".to_owned();
        entries.schedule();
        assert!(
            entries.step_match(true),
            "pending match intent is retained without moving old-query rows"
        );
        assert_eq!(entries.selected, first);
        settle(&mut entries);
        assert!(entries.matches.is_empty());
        assert!(!entries.step_match(true));
        assert!(!entries.step_match(false));
        assert!(entries.selected_target().is_none());
    }

    #[test]
    fn directory_root_requires_pointer_selection_and_empty_roots_have_no_selection() {
        let fixture = FileFixture::new("root-selection");
        let mut entries = fixture.entries();
        entries.size = (54, 20);
        entries.schedule();
        settle(&mut entries);
        let child = entries.selected_target().unwrap().0.clone();
        assert_eq!(child, fixture.0.join("chosen.org"));
        for command in [
            Command::MenuPrevious,
            Command::SelectionStart,
            Command::HalfPageUp,
        ] {
            entries.command(command, key(KeyCode::Null));
            assert_eq!(entries.selected_target().unwrap().0, child);
        }
        assert!(entries.pointer_select(
            0,
            TreeViewport {
                body_start: 0,
                height: 20,
                width: 54,
            },
            Instant::now()
        ));
        assert_eq!(entries.selected_target().unwrap().0, fixture.0);
        assert!(entries.preview_target().is_none());
        entries.schedule();
        settle(&mut entries);
        assert_eq!(
            entries.selected_target().unwrap().0,
            fixture.0,
            "explicit root survives refit"
        );
        assert!(entries.step(-1, false));
        assert_eq!(entries.selected_target().unwrap().0, child);
        assert!(!entries.step(-1, true), "wrapping cannot select the root");
        std::fs::remove_file(fixture.0.join("chosen.org")).unwrap();
        let mut empty = fixture.entries();
        empty.size = (54, 20);
        empty.schedule();
        settle(&mut empty);
        assert!(empty.selected_target().is_none());
        assert!(empty.preview_target().is_none());
        for command in [
            Command::MenuNext,
            Command::MenuPrevious,
            Command::SelectionStart,
            Command::SelectionEnd,
            Command::PageDown,
        ] {
            empty.command(command, key(KeyCode::Null));
            assert!(empty.selected_target().is_none());
        }
        assert!(empty.pointer_select(
            0,
            TreeViewport {
                body_start: 0,
                height: 20,
                width: 54,
            },
            Instant::now()
        ));
        assert_eq!(empty.selected_target().unwrap().0, fixture.0);
    }

    #[test]
    fn attached_queries_and_selection_remain_window_local() {
        let mut first = window();
        first.select_endpoint(true);
        let mut second = first.attached();
        second.size = first.size;
        second.schedule();
        settle(&mut second);
        assert_eq!(
            second.selected_target().unwrap().0,
            PathBuf::from("/directory-fixture/beta")
        );
        assert!(Arc::ptr_eq(&first.buffer, &second.buffer));
        first.query = "alpha".to_owned();
        first.schedule();
        second.query = "beta".to_owned();
        second.schedule();
        settle(&mut first);
        settle(&mut second);
        assert_eq!(
            first.selected_target().unwrap().0,
            PathBuf::from("/directory-fixture/alpha")
        );
        assert_eq!(
            second.selected_target().unwrap().0,
            PathBuf::from("/directory-fixture/beta")
        );
        assert_eq!(first.query, "alpha");
        assert_eq!(second.query, "beta");
    }

    #[test]
    fn latest_shared_refresh_wins_and_attached_windows_adopt_facts() {
        let mut first = window();
        let mut second = first.attached();
        second.size = first.size;
        first.query = "alpha".to_owned();
        first.schedule();
        settle(&mut first);
        second.query = "beta".to_owned();
        second.schedule();
        settle(&mut second);
        first.refresh(EntryPolicy {
            hidden: false,
            no_ignore: true,
        });
        second.refresh(EntryPolicy {
            hidden: true,
            no_ignore: false,
        });
        settle(&mut first); // Older completion must not publish its policy.
        assert_eq!(first.buffer.current.lock().unwrap().revision, 0);
        settle(&mut second);
        first.dirty |= ENTRY_DELIVERY;
        first.poll();
        settle(&mut first);
        let shared = first.buffer.current.lock().unwrap();
        assert_eq!(shared.revision, 1);
        assert!(shared.policy.hidden);
        assert!(!shared.policy.no_ignore);
        assert!(Arc::ptr_eq(&first.snapshot, &second.snapshot));
        assert_eq!(first.query, "alpha");
        assert_eq!(second.query, "beta");
    }

    #[test]
    fn settled_entry_admission_never_enters_work_or_shared_locks() {
        let fixture = FileFixture::new("entry-dormant-admission");
        for width in [100, 54] {
            let mut entries = fixture.entries();
            let layout =
                FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
            entries.fit(layout);
            settle(&mut entries);
            entries.poll_selection(None);
            assert!(!entries.pending());
            let before = entries.admissions_for_test();
            let buffer = entries.buffer.clone();
            let _held = buffer.current.lock().unwrap();
            let (_, allocations) = count_allocations(|| {
                for _ in 0..100 {
                    assert!(!entries.pending());
                    assert!(!entries.waiting());
                    assert!(!entries.interaction_pending());
                    assert!(!entries.interaction_task_pending());
                    assert!(!entries.poll());
                    assert!(!entries.poll_selection(None));
                }
            });
            assert_eq!(entries.admissions_for_test(), before);
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn contended_refresh_retains_its_payload_and_peer_delivery() {
        let mut first = window();
        let mut peer = first.attached();
        peer.size = first.size;
        peer.schedule();
        settle(&mut peer);
        peer.poll_selection(None);
        first.refresh(EntryPolicy {
            hidden: true,
            no_ignore: false,
        });
        first.refresh.as_mut().unwrap().wait_ready();
        let buffer = first.buffer.clone();
        let old_generation = peer.delivered_generation;
        {
            let _held = buffer.current.lock().unwrap();
            first.poll();
            assert!(first.refresh_ready.is_some());
            assert!(first.refresh.is_some());
            assert_ne!(first.dirty & ENTRY_REFRESH, 0);
        }
        first.poll();
        assert!(first.refresh_ready.is_none());
        assert!(first.refresh.is_none());
        assert!(buffer.generation.load(std::sync::atomic::Ordering::Acquire) > old_generation);
        peer.dirty |= ENTRY_DELIVERY;
        {
            let _held = buffer.current.lock().unwrap();
            peer.poll();
            assert_eq!(peer.delivered_generation, old_generation);
            assert_ne!(peer.dirty & ENTRY_BUFFER_REVISION, 0);
        }
        peer.poll();
        settle(&mut first);
        settle(&mut peer);
        assert_eq!(peer.revision, first.revision);
        assert!(Arc::ptr_eq(&first.snapshot, &peer.snapshot));
        assert!(peer.refresh_policy.hidden);
    }

    #[test]
    fn bury_retains_query_and_cancels_pending_acceptance() {
        let mut window = window();
        window.query = "alpha".to_owned();
        window.schedule();
        window.query = "beta".to_owned();
        window.schedule();
        settle(&mut window);
        assert_eq!(
            window.selected_target().unwrap().0,
            PathBuf::from("/directory-fixture/beta")
        );
        window.query = "alpha".to_owned();
        window.schedule();
        window.pending_accept = true;
        window.accepting = true;
        assert!(matches!(
            window.command(Command::BuryBuffer, key(KeyCode::Esc)),
            Action::Pass
        ));
        assert!(!window.pending_accept);
        assert!(!window.accepting);
        settle(&mut window);
        assert_eq!(window.query, "alpha");
        assert!(!window.take_pending_accept());
        assert!(!window.accepting);
        assert_eq!(
            window.selected_target().unwrap().0,
            PathBuf::from("/directory-fixture/alpha")
        );
    }

    #[test]
    fn accept_waits_for_latest_projection_and_new_query_cancels_it() {
        let mut window = window();
        window.query = "beta".to_owned();
        window.schedule();
        window.command(Command::MenuAccept, key(KeyCode::Enter));
        assert!(!window.take_pending_accept());
        settle(&mut window);
        assert!(window.take_pending_accept());
        assert!(!window.take_pending_accept());
        assert!(
            matches!(window.command(Command::MenuAccept,key(KeyCode::Enter)),Action::EnterDirectory(path) if path==Path::new("/directory-fixture/beta"))
        );
        window.query = "alpha".to_owned();
        window.input_cursor = 5;
        window.schedule();
        window.command(Command::MenuAccept, key(KeyCode::Enter));
        window.command(Command::InputSelfInsert, key(KeyCode::Char('x')));
        settle(&mut window);
        assert!(!window.take_pending_accept());
        assert!(!window.accepting);
    }

    #[test]
    fn accepting_a_nonempty_unmatched_query_requests_the_shared_notice() {
        let mut entries = window();
        entries.query = "zz-c924-no-such-file-987654".to_owned();
        entries.matches.clear();
        entries.selectable.clear();
        assert!(matches!(entries.narrow_or_accept(), Action::NoMatch));
        assert!(matches!(
            entries.command(Command::MenuAccept, key(KeyCode::Enter)),
            Action::NoMatch
        ));

        entries.query.clear();
        assert!(matches!(entries.narrow_or_accept(), Action::Handled));
    }

    #[test]
    fn keyboard_selection_skips_omissions_and_root_accept_is_noop() {
        let mut window = window();
        assert_eq!(window.tree.cursor, 1);
        window.command(Command::MenuNext, key(KeyCode::Down));
        assert_eq!(window.tree.cursor, 3);
        window.command(Command::MenuPrevious, key(KeyCode::Up));
        assert_eq!(window.tree.cursor, 1);
        window.select_endpoint(false);
        assert_eq!(window.tree.cursor, 1);
        assert!(window.pointer_select(
            0,
            TreeViewport {
                body_start: 0,
                height: 20,
                width: 54,
            },
            Instant::now()
        ));
        assert!(matches!(
            window.command(Command::MenuAccept, key(KeyCode::Enter)),
            Action::Handled
        ));
        assert!(window
            .projection
            .rows
            .iter()
            .enumerate()
            .all(|(row, _)| window.projection.source_anchor(row).is_none()));
    }

    #[test]
    fn returning_to_first_child_reveals_root_without_selecting_it() {
        let mut window = window();
        window.tree.top = 1;
        window.command(Command::MenuNext, key(KeyCode::Down));
        window.command(Command::MenuPrevious, key(KeyCode::Up));
        assert_eq!(window.tree.cursor, 1);
        assert_eq!(window.tree.top, 0);
        assert!(window.pointer_select(
            0,
            TreeViewport {
                body_start: 0,
                height: 20,
                width: 54
            },
            Instant::now(),
        ));
        assert_eq!(window.tree.cursor, 0);
    }

    #[test]
    fn query_clear_restores_root_and_newer_input_overrides_pending_restore() {
        let fixture = FileFixture::new("query-clear-root");
        for width in [100, 54] {
            for clear in [
                Command::InputKillAll,
                Command::InputDeleteBackward,
                Command::InputKillLine,
            ] {
                let mut entries = incomplete_window(&fixture);
                entries.size = (width, 27);
                entries.query = "chosen".to_owned();
                entries.input_cursor = entries.query.len();
                entries.schedule();
                settle(&mut entries);
                assert_eq!(
                    entries.selected_target().unwrap().0,
                    fixture.0.join("chosen.org")
                );
                match clear {
                    Command::InputKillAll => {
                        entries.command(
                            clear,
                            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                        );
                    }
                    Command::InputDeleteBackward => {
                        for _ in 0..6 {
                            entries.command(clear, key(KeyCode::Backspace));
                        }
                    }
                    _ => {
                        entries.command(
                            Command::InputStart,
                            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
                        );
                        entries.command(
                            clear,
                            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
                        );
                    }
                }
                assert!(entries.query.is_empty());
                let mut attached = entries.attached();
                attached.size = entries.size;
                attached.schedule();
                settle(&mut entries);
                settle(&mut attached);
                for window in [&entries, &attached] {
                    assert_eq!(window.selected_target(), Some(&(fixture.0.clone(), true)));
                    assert_eq!(window.tree.top, 0);
                    assert!(window.preview_target().is_none());
                }
                // Clear again, but move before the replacement projection lands.
                entries.query = "chosen".to_owned();
                entries.input_cursor = 6;
                entries.schedule();
                settle(&mut entries);
                entries.command(
                    Command::InputKillAll,
                    KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                );
                entries.command(Command::MenuNext, key(KeyCode::Down));
                settle(&mut entries);
                assert_eq!(
                    entries.selected_target().unwrap().0,
                    fixture.0.join("chosen.org")
                );
                entries.command(Command::InputSelfInsert, key(KeyCode::Char('c')));
                entries.command(
                    Command::InputKillAll,
                    KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
                );
                entries.command(Command::InputSelfInsert, key(KeyCode::Char('c')));
                settle(&mut entries);
                assert_eq!(
                    entries.selected_target().unwrap().0,
                    fixture.0.join("chosen.org")
                );
            }
        }
    }

    #[test]
    fn failed_replacement_keeps_preview_and_reports_error() {
        let mut window = window();
        let ready = Target {
            key: ("entry-ready-preview.org".into(), None),
            landing: Landing::Start,
            text: Some(Arc::new(
                Projection::plain(Cow::Borrowed("* Ready\nRetained body.\n")).into(),
            )),
            preparation: None,
            search: None,
        };
        window.dirty |= ENTRY_PREVIEW;
        window.preview.select(ready.clone(), 80, 20);
        settle(&mut window);
        let missing = Target {
            key: ("/missing-entry-replacement-fixture.org".into(), None),
            landing: Landing::Start,
            text: None,
            preparation: None,
            search: None,
        };
        window.dirty |= ENTRY_PREVIEW;
        window.preview.select(missing, 80, 20);
        window.accepting = true;
        settle(&mut window);
        assert!(window.preview.frame_layout().is_some());
        let layout = FrameLayout::in_rect(
            super::super::window::FrameId(0),
            super::super::window::WindowId::FIRST,
            Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 30,
            },
            PanelRequest::default(),
            0,
        );
        let mut canvas = Canvas::default();
        canvas.begin_frame(100, 30);
        window.draw(&mut canvas, layout).unwrap();
        assert!(canvas
            .row_text(layout.rects.header.y)
            .contains("Preview failed"));
        assert!(canvas
            .row_text(layout.rects.header.y)
            .contains("missing-entry-replacement"));
        assert!(!window.accepting);
        assert!(window.take_accept(80, 20).is_none());
        window.dirty |= ENTRY_PREVIEW;
        window.preview.select(ready, 80, 20);
        settle(&mut window);
        canvas.begin_frame(100, 30);
        window.draw(&mut canvas, layout).unwrap();
        assert!(!canvas
            .row_text(layout.rects.header.y)
            .contains("Preview failed"));
        assert!(!canvas.row_text(layout.rects.header.y).contains("matches"));
    }

    #[test]
    fn directory_window_exports_borrowed_input_without_painting_a_local_prompt() {
        let fixture = FileFixture::new("window-chrome");
        for width in [54, 100] {
            let mut entries = fixture.entries();
            entries.previewing = false;
            assert!(entries.metadata_details.is_empty());
            let mut layout =
                FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
            entries.fit(layout);
            settle(&mut entries);
            let mut canvas = Canvas::new(width, 30);
            for input_active in [true, false, true] {
                layout.input_active = input_active;
                canvas.begin_frame(width, 30);
                let input = entries.minibuffer_prompt().unwrap();
                assert_eq!(input.label, "Search: ");
                assert_eq!(input.query.as_ptr(), entries.query.as_ptr());
                assert_eq!(input.cursor_byte, entries.input_cursor);
                assert_eq!(
                    input.label_face,
                    super::super::faces::DIRECTORY_SEARCH_PROMPT
                );
                assert_eq!(input.suppressed_attrs, ov_render::Face::UNDERLINE);
                entries.draw(&mut canvas, layout).unwrap();
                let status = canvas.row_text(layout.rects.modeline.y);
                assert!(status.contains("chosen.org"), "{status}");
                assert!(status.contains(entries.modeline_details()), "{status}");
                assert!(status.contains(&entries.metadata_details), "{status}");
                assert!(!entries.metadata_details.is_empty());
                let cursor = canvas.style_of(&super::super::faces::MINIBUFFER_CURSOR);
                for row in 0..30 {
                    assert!(!canvas.row_text(row).contains("Search:"));
                    assert!(!canvas.row(row).iter().any(|cell| cell.bg == cursor.bg));
                }
                let active = canvas.style_of(&super::super::faces::MODELINE_BAR);
                assert_eq!(canvas.row(layout.rects.modeline.y)[width - 1].bg, active.bg);
            }
            let mut draw = || {
                canvas.begin_frame(width, 30);
                assert!(entries.minibuffer_prompt().is_some());
                entries.draw(&mut canvas, layout).unwrap();
                entries.poll();
            };
            draw();
            let (_, allocations) = count_allocations(|| {
                for _ in 0..20 {
                    draw();
                }
            });
            assert_eq!(
                allocations, 0,
                "warm entry modeline, borrowed input and metadata polling"
            );
        }
    }

    #[test]
    fn entry_navigation_uses_whole_body_and_preview_trees_export_no_input() {
        let mut entries = window();
        let mut layout = FrameLayout::single(
            ScreenSize {
                width: 54,
                height: 30,
            },
            PanelRequest::default(),
            1,
        );
        for height in 0..8 {
            layout.rects.body = Rect {
                x: 4,
                y: 3,
                width: 54,
                height,
            };
            let expected =
                ResponsivePolicy::entry_preview(layout.rects.body, entries.preview_placement);
            assert_eq!(entries.allocations(layout).entries, expected.entries);
            assert_eq!(entries.allocations(layout).preview, expected.preview);
        }
        entries.presentation = EntryPresentation::Preview;
        assert_eq!(entries.allocations(layout).entries, layout.rects.body);
        assert!(entries.minibuffer_prompt().is_none());
        assert!(entries.metadata_job.is_none());
    }

    #[test]
    fn same_selection_refresh_replaces_metadata_and_cancels_previous_worker() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = FileFixture::new("metadata-refresh");
        let path = fixture.0.join("chosen.org");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let mut entries = fixture.entries();
        entries.previewing = false;
        entries.fit(FrameLayout::single(
            ScreenSize {
                width: 54,
                height: 30,
            },
            PanelRequest::default(),
            1,
        ));
        settle(&mut entries);
        assert!(entries.metadata_details.starts_with("0640 "));
        let displayed = entries.metadata_details.clone();
        let (job, sender) = WorkerJob::expired_for_test();
        sender
            .send(Ok(super::super::file_info::SelectionInfo {
                details: "STALE".to_owned(),
            }))
            .unwrap();
        entries.metadata_job = Some(job);
        entries.dirty |= ENTRY_METADATA;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        entries.refresh(EntryPolicy::default());
        assert!(entries.metadata_job.is_none());
        assert_eq!(entries.metadata_details, displayed);
        settle(&mut entries);
        assert_eq!(entries.selected_target().unwrap().0, path);
        assert!(entries.metadata_details.starts_with("0600 "));
        assert!(!entries.metadata_details.contains("STALE"));
    }

    #[test]
    fn selection_metadata_stays_visible_until_replaced() {
        let fixture = FileFixture::new("metadata-replacement");
        std::fs::write(fixture.0.join("second.org"), "* Second\n").unwrap();
        for width in [100, 54] {
            let mut entries = fixture.entries();
            entries.previewing = false;
            entries.fit(FrameLayout::single(
                ScreenSize { width, height: 30 },
                PanelRequest::default(),
                1,
            ));
            settle(&mut entries);
            let displayed = entries.metadata_details.clone();
            assert!(!displayed.is_empty());
            let (stale, sender) = WorkerJob::expired_for_test();
            sender
                .send(Ok(super::super::file_info::SelectionInfo {
                    details: "STALE".to_owned(),
                }))
                .unwrap();
            entries.metadata_job = Some(stale);
            entries.dirty |= ENTRY_METADATA;
            let second = entries
                .selectable
                .iter()
                .position(|row| {
                    entries.projection.rows[*row].target.as_ref().unwrap().0
                        == fixture.0.join("second.org")
                })
                .unwrap();
            entries.select_index(second);
            assert_eq!(entries.metadata_details, displayed);
            assert_eq!(entries.metadata_path, Some(fixture.0.join("second.org")));
            assert!(entries.metadata_job.is_some());

            // A failed replacement publishes the ordinary unavailable message
            // instead of leaving the preceding file's details indefinitely.
            let (replacement, sender) = WorkerJob::expired_for_test();
            sender.send(Err("missing file".to_owned())).unwrap();
            entries.metadata_job = Some(replacement);
            entries.dirty |= ENTRY_METADATA;
            entries.poll();
            assert_eq!(entries.metadata_details, "metadata unavailable");

            entries.select_index(0);
            assert_eq!(entries.metadata_details, "metadata unavailable");
            let (replacement, sender) = WorkerJob::expired_for_test();
            sender
                .send(Ok(super::super::file_info::SelectionInfo {
                    details: "0600 2026-10-10 10:43".to_owned(),
                }))
                .unwrap();
            entries.metadata_job = Some(replacement);
            entries.dirty |= ENTRY_METADATA;
            entries.poll();
            assert_eq!(entries.metadata_details, "0600 2026-10-10 10:43");

            // Metadata-free providers must not retain another provider's facts.
            Arc::get_mut(&mut entries.buffer).unwrap().source = &SOURCE;
            entries.metadata_revision = entries.revision.wrapping_add(1);
            entries.select_metadata();
            assert!(entries.metadata_details.is_empty());
            assert!(entries.metadata_job.is_none());
        }
    }

    #[test]
    fn failed_refresh_clears_retained_selection_metadata() {
        let fixture = FileFixture::new("metadata-refresh-error");
        let mut entries = fixture.entries();
        entries.previewing = false;
        entries.fit(FrameLayout::single(
            ScreenSize {
                width: 54,
                height: 30,
            },
            PanelRequest::default(),
            1,
        ));
        settle(&mut entries);
        let displayed = entries.metadata_details.clone();
        assert!(!displayed.is_empty());
        entries.refresh(EntryPolicy::default());
        assert_eq!(entries.metadata_details, displayed);
        let (refresh, sender) = WorkerJob::expired_for_test();
        sender.send(Err("missing directory".to_owned())).unwrap();
        entries.refresh = Some(refresh);
        entries.poll();
        assert!(entries.metadata_details.is_empty());
        assert!(entries.metadata_job.is_none());
        assert!(entries.selected_target().is_none());
        assert!(entries.selection_label.is_empty());
    }

    #[test]
    fn selected_metadata_clears_without_selection_and_rejects_stale_revision() {
        let fixture = FileFixture::new("metadata-owner");
        let mut entries = fixture.entries();
        entries.previewing = false;
        entries.fit(FrameLayout::single(
            ScreenSize {
                width: 54,
                height: 30,
            },
            PanelRequest::default(),
            1,
        ));
        settle(&mut entries);
        assert!(!entries.metadata_details.is_empty());
        let (job, sender) = WorkerJob::expired_for_test();
        sender
            .send(Ok(super::super::file_info::SelectionInfo {
                details: "STALE".to_owned(),
            }))
            .unwrap();
        entries.metadata_job = Some(job);
        entries.dirty |= ENTRY_METADATA;
        entries.buffer.current.lock().unwrap().revision += 1;
        entries
            .buffer
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        entries.dirty |= ENTRY_DELIVERY;
        entries.poll();
        assert!(!entries.metadata_details.contains("STALE"));
        entries.clear_query_results();
        assert!(entries.metadata_details.is_empty());
        assert!(entries.selection_label.is_empty());
        assert!(entries.metadata_job.is_none());
    }

    #[test]
    fn prepared_root_path_retains_target_search_spans_and_warm_drawing() {
        let fixture = FileFixture::new("项目-root-path");
        let mut entries = fixture.entries();
        entries.root_path = crate::paths::DirectoryPathLabel::new(&fixture.0, fixture.0.parent());
        entries.previewing = false;
        entries.query = "项目".to_owned();
        entries.fit(FrameLayout::single(
            ScreenSize {
                width: 100,
                height: 30,
            },
            PanelRequest::default(),
            1,
        ));
        settle(&mut entries);
        let mut projection = entries
            .snapshot
            .prepare("", 30, None, &WorkerPermit::for_test())
            .unwrap();
        let indent = crate::mode::listing_icon(&fixture.0, true)
            .glyph
            .chars()
            .count()
            + 1;
        let basename = fixture.0.file_name().unwrap().to_string_lossy();
        let start = indent + basename.find("项目").unwrap();
        projection.rows[0].highlights = vec![(start, start + 2)];
        entries.install_projection(Prepared::new(entries.revision, projection));
        let row = &entries.projection.rows[0];
        let plain = ov_text::strip_ansi(&row.text);
        assert!(plain.contains(&format!("{}/", fixture.0.display())));
        assert_eq!(row.target.as_ref().unwrap().0, fixture.0);
        for &(start, end) in &row.highlights {
            let matched: String = plain.chars().skip(start).take(end - start).collect();
            assert_eq!(matched, "项目");
        }
        for width in [54, 100] {
            let mut canvas = Canvas::new(width, 30);
            let layout =
                FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
            entries.fit(layout);
            settle(&mut entries);
            entries.draw(&mut canvas, layout).unwrap();
            let (_, count) = count_allocations(|| {
                for _ in 0..20 {
                    canvas.begin_frame(width, 30);
                    entries.draw(&mut canvas, layout).unwrap();
                }
            });
            assert_eq!(count, 0, "prepared directory path drawing allocated");
        }
    }

    #[test]
    fn prepared_tree_draw_has_zero_warm_allocations() {
        let mut window = window();
        window.query = "alpha".to_owned();
        window.schedule();
        settle(&mut window);
        for width in [54, 100] {
            let mut canvas = Canvas::default();
            let mut draw = || {
                canvas.begin_frame(width, 20);
                window.tree.draw_with_selection(
                    &window.projection,
                    &mut canvas,
                    TreeViewport {
                        body_start: 0,
                        height: 20,
                        width,
                    },
                    None,
                    TreeDrawing {
                        focused: true,
                        active: true,
                        selection: TreeSelection::Marker,
                    },
                );
            };
            draw();
            let (_, count) = count_allocations(|| {
                for _ in 0..20 {
                    draw();
                }
            });
            assert_eq!(count, 0);
        }
    }

    #[test]
    fn filesystem_adapter_classifies_symlinks_and_refuses_special_files() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let root = std::env::temp_dir().join(format!("ov-entry-kinds-{}", std::process::id()));
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::write(root.join("file.rs"), "text").unwrap();
        symlink(root.join("empty"), root.join("directory-link")).unwrap();
        symlink(root.join("file.rs"), root.join("file-link")).unwrap();
        symlink(root.join("missing"), root.join("broken-link")).unwrap();
        let fifo = root.join("pipe");
        let fifo_name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // mkfifo only creates an inert fixture; the adapter must never open it.
        assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
        let permit = WorkerPermit::for_test();
        let facts = crate::directory::Facts::scan(
            &root,
            crate::directory::Policy::default(),
            crate::directory::Limits::default(),
            &permit,
        )
        .unwrap();
        let projection = EntrySnapshot::prepare(&facts, "", 40, None, &permit).unwrap();
        let target = |name: &str| {
            projection
                .rows
                .iter()
                .find(|row| {
                    ov_text::strip_ansi(&row.text)
                        .trim_end_matches('/')
                        .ends_with(name)
                })
                .unwrap()
                .target
                .clone()
        };
        assert_eq!(
            target("directory-link"),
            Some((root.join("directory-link"), true))
        );
        assert_eq!(target("file-link"), Some((root.join("file-link"), false)));
        assert_eq!(target("broken-link"), None);
        assert_eq!(target("pipe"), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retirement_enqueue_racing_idle_transition_starts_another_drain() {
        struct Probe(std::sync::mpsc::Sender<bool>);
        impl Drop for Probe {
            fn drop(&mut self) {
                self.0.send(WorkerPermit::current().is_some()).unwrap();
            }
        }
        let batch = Arc::new(RetirementBatch::default());
        let (at_idle, idle) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        *batch.before_idle.lock().unwrap() = Some(Box::new(move || {
            at_idle.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(3)).unwrap();
        }));
        let (send, received) = std::sync::mpsc::channel();
        batch.enqueue(Probe(send.clone()));
        assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
        idle.recv_timeout(Duration::from_secs(3)).unwrap();
        let (contended, observed) = std::sync::mpsc::channel();
        let other = Arc::clone(&batch);
        let thread = std::thread::spawn(move || {
            TEST_RETIREMENT_CONTENTION.set(Some(contended));
            other.enqueue(Probe(send));
        });
        observed.recv_timeout(Duration::from_secs(3)).unwrap();
        release.send(()).unwrap();
        thread.join().unwrap();
        assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
    }

    #[test]
    fn rejected_retirement_submission_clears_running_and_drops_on_caller() {
        struct Probe(std::sync::mpsc::Sender<bool>);
        impl Drop for Probe {
            fn drop(&mut self) {
                self.0.send(WorkerPermit::current().is_some()).unwrap();
            }
        }
        let batch = Arc::new(RetirementBatch::default());
        let (send, received) = std::sync::mpsc::channel();
        WorkerJob::<()>::fail_next_start_for_test();
        batch.enqueue(Probe(send.clone()));
        assert!(!received.recv_timeout(Duration::from_secs(3)).unwrap());
        batch.enqueue(Probe(send));
        assert!(received.recv_timeout(Duration::from_secs(3)).unwrap());
    }

    #[test]
    fn presented_retirement_outlives_the_open_deadline_and_frees_its_payload() {
        struct Probe(std::sync::mpsc::Sender<std::thread::ThreadId>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let _ = self.0.send(std::thread::current().id());
            }
        }
        let (dropped, freed) = std::sync::mpsc::channel();
        let (entered, started) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        let mut retirement = Retirement::<Vec<Probe>>::default();
        retirement.pending().push(Probe(dropped));
        retirement.gate = Some(Box::new(move || {
            assert_eq!(WorkerPermit::current().unwrap().deadline(), None);
            entered.send(()).unwrap();
            held.recv_timeout(Duration::from_secs(3)).unwrap();
        }));
        assert!(retirement.jobs.is_empty(), "the frame has not presented");
        assert!(freed.try_recv().is_err());
        retirement.after_present();
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        // Exercise the UI timeout poll after the old 15 s deadline and grace,
        // without making the suite spend real time waiting for a slow drop.
        let later = Instant::now() + crate::worker::OPEN_DEADLINE + Duration::from_secs(60);
        assert!(retirement.jobs[0].poll_at_for_test(later).is_none());
        assert!(freed.try_recv().is_err());
        release.send(()).unwrap();
        let thread = freed.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_ne!(thread, std::thread::current().id());
        retirement.jobs[0].wait_result().unwrap();
    }

    #[test]
    fn cancelling_a_ready_bulk_projection_retires_the_entire_payload_on_worker() {
        struct Probe(std::sync::mpsc::Sender<(std::thread::ThreadId, bool)>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let _ = self.0.send((
                    std::thread::current().id(),
                    WorkerPermit::current().is_some(),
                ));
            }
        }
        let projection = Snapshot {
            root: PathBuf::from("/queued-projection"),
            hidden: false,
        }
        .prepare("", 20, None, &WorkerPermit::for_test())
        .unwrap();
        let prepared = Prepared::new(7, projection);
        assert!(!prepared.projection.rows.is_empty());
        assert!(!prepared.selectable.is_empty());
        assert!(!prepared.matches.is_empty());
        let (send, received) = std::sync::mpsc::channel();
        let (job, queued) = WorkerJob::expired_for_test();
        assert!(queued
            .send(Ok(Retired::new((prepared, Probe(send)))))
            .is_ok());
        // The ready result remains unread when cancellation drops its receiver.
        drop(job);
        let (thread, worker_owned) = received.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_ne!(thread, std::thread::current().id());
        assert!(worker_owned, "all bundled fields retire under WorkerPermit");
    }

    #[test]
    fn final_snapshot_owner_is_released_on_worker() {
        struct Probe {
            source: Snapshot,
            dropped: std::sync::mpsc::Sender<std::thread::ThreadId>,
        }
        impl EntrySnapshot for Probe {
            fn root(&self) -> &Path {
                self.source.root()
            }
            fn prepare(
                &self,
                query: &str,
                budget: usize,
                selected: Option<&Path>,
                permit: &WorkerPermit,
            ) -> Result<EntryProjection, String> {
                self.source.prepare(query, budget, selected, permit)
            }
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                let _ = self.dropped.send(std::thread::current().id());
            }
        }
        let (send, recv) = std::sync::mpsc::channel();
        let (queued_send, queued_recv) = std::sync::mpsc::channel();
        let (job, sender) = WorkerJob::expired_for_test();
        sender
            .send(Ok(OwnedSnapshot::new(Arc::new(Probe {
                source: Snapshot {
                    root: PathBuf::from("/queued-drop-fixture"),
                    hidden: false,
                },
                dropped: queued_send,
            }))))
            .unwrap();
        let mut window = EntryWindow::new(
            &SOURCE,
            Arc::new(Probe {
                source: Snapshot {
                    root: PathBuf::from("/drop-fixture"),
                    hidden: false,
                },
                dropped: send,
            }),
            EntryPolicy::default(),
        );
        window.buffer.current.lock().unwrap().discovery = Some(job);
        window.dirty |= ENTRY_DISCOVERY;
        let ui_thread = std::thread::current().id();
        drop(window);
        assert_ne!(
            queued_recv.recv_timeout(Duration::from_secs(3)).unwrap(),
            ui_thread
        );
        assert_ne!(
            recv.recv_timeout(Duration::from_secs(3)).unwrap(),
            ui_thread
        );
    }

    fn warmed_project(
        fixture: &FileFixture,
        size: ScreenSize,
    ) -> (speculative::Prepared, OwnedSnapshot) {
        let path = fixture.0.join("chosen.org");
        let nav = Navigation::new(
            App::new("* Origin\n", &path, size.width, size.height),
            None,
            false,
            path.clone(),
        );
        let key = nav.entry_prefetch_key(size).unwrap();
        let mut cache = speculative::SpeculativeOpen::new(true);
        let (send, receive) = std::sync::mpsc::channel();
        cache.prepare(key, move |permit| {
            let mut pair = prepare_speculative_project(&path, None, size, permit)?
                .expect("small fixture is eligible");
            let snapshot = pair.1.entry_window().unwrap().snapshot.clone();
            send.send(snapshot).unwrap();
            Ok(Some(pair))
        });
        cache.wait_ready_for_test();
        let snapshot = receive.recv_timeout(Duration::from_secs(3)).unwrap();
        (cache.take_ready(key).unwrap(), snapshot)
    }

    #[test]
    fn speculative_open_reuses_only_after_fresh_facts_and_observes_ignore_edits() {
        for change in ["unchanged", "ignore", "exclude", "added", "removed", "kind"] {
            let fixture = FileFixture::new(&format!("speculative-fresh-{change}"));
            std::fs::write(fixture.0.join(".ignore"), "").unwrap();
            if change == "exclude" {
                std::fs::create_dir_all(fixture.0.join(".git/info")).unwrap();
                std::fs::write(fixture.0.join(".git/info/exclude"), "").unwrap();
            }
            let size = ScreenSize {
                width: 100,
                height: 30,
            };
            let (warmed, previous) = warmed_project(&fixture, size);
            let root_modified = std::fs::metadata(&fixture.0).unwrap().modified().unwrap();
            match change {
                "ignore" => {
                    std::fs::write(fixture.0.join(".ignore"), "chosen.org\n").unwrap();
                    assert_eq!(
                        std::fs::metadata(&fixture.0).unwrap().modified().unwrap(),
                        root_modified,
                        "root timestamps do not witness ignore-file content edits"
                    );
                }
                "exclude" => {
                    std::fs::write(fixture.0.join(".git/info/exclude"), "chosen.org\n").unwrap()
                }
                "added" => std::fs::write(fixture.0.join("added.org"), "* Added\n").unwrap(),
                "removed" => std::fs::remove_file(fixture.0.join("chosen.org")).unwrap(),
                "kind" => {
                    std::fs::remove_file(fixture.0.join("chosen.org")).unwrap();
                    std::fs::create_dir(fixture.0.join("chosen.org")).unwrap();
                }
                _ => {}
            }
            let path = fixture.0.join("chosen.org");
            let mut job = WorkerJob::spawn("speculative-validation", move |permit| {
                prepare_project_provider(
                    &crate::mode::DIRECTORY_MODE,
                    &path,
                    None,
                    size,
                    Some(warmed),
                    WindowRef::PRIMARY,
                    permit,
                )
            });
            job.wait_ready();
            let (_, mut buffer) = job.poll().unwrap().unwrap();
            let entries = buffer.entry_window().unwrap();
            assert_eq!(
                Arc::ptr_eq(&previous, &entries.snapshot),
                change == "unchanged",
                "only identical fresh facts may reuse prepared rows: {change}"
            );
            let chosen = entries.projection.rows.iter().find_map(|row| {
                row.target
                    .as_ref()
                    .filter(|(path, _)| path.ends_with("chosen.org"))
            });
            assert_eq!(
                chosen.is_some(),
                !matches!(change, "ignore" | "exclude" | "removed")
            );
            if change == "kind" {
                assert!(chosen.unwrap().1);
            }
            if change == "added" {
                assert!(entries.projection.rows.iter().any(|row| row
                    .target
                    .as_ref()
                    .is_some_and(|(path, _)| path.ends_with("added.org"))));
            }
            assert_eq!(entries.selected_target().unwrap().0, fixture.0);
            assert!(entries.preview_target().is_none());
        }
    }

    #[test]
    fn speculative_partial_prefix_adopts_fresh_discovery_owner() {
        let fixture = FileFixture::new("speculative-partial");
        for index in 0..40 {
            let directory = fixture.0.join(format!("child-{index:02}"));
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("member.org"), "* Member\n").unwrap();
        }
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let (warmed, previous) = warmed_project(&fixture, size);
        assert!(!previous.discovery_complete());
        let path = fixture.0.join("chosen.org");
        let mut job = WorkerJob::spawn("speculative-validation", move |permit| {
            prepare_project_provider(
                &crate::mode::DIRECTORY_MODE,
                &path,
                None,
                size,
                Some(warmed),
                WindowRef::PRIMARY,
                permit,
            )
        });
        job.wait_ready();
        let (_, mut buffer) = job.poll().unwrap().unwrap();
        let entries = buffer.entry_window().unwrap();
        assert!(Arc::ptr_eq(&previous, &entries.snapshot));
        assert!(entries.buffer.current.lock().unwrap().discovery.is_some());
        let due = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            buffer.poll_geometry(Duration::ZERO);
            buffer.poll_background(Duration::ZERO);
            let entries = buffer.entry_window().unwrap();
            if entries.snapshot.discovery_complete()
                && entries.query_job.is_none()
                && entries.job.is_none()
            {
                break;
            }
            assert!(std::time::Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(buffer.entry_window().unwrap().projection.matched, 81);
    }

    #[test]
    fn speculative_preparation_declines_unproved_symlink_targets() {
        let fixture = FileFixture::new("speculative-symlink");
        std::os::unix::fs::symlink("chosen.org", fixture.0.join("alias.org")).unwrap();
        let path = fixture.0.join("chosen.org");
        let mut job = WorkerJob::spawn("speculative-validation", move |permit| {
            Ok(prepare_speculative_project(
                &path,
                None,
                ScreenSize {
                    width: 100,
                    height: 30,
                },
                permit,
            )?
            .is_none())
        });
        job.wait_ready();
        assert!(job.poll().unwrap().unwrap());
    }

    struct FileFixture(PathBuf);
    impl FileFixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("ov-entry-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("chosen.org"), "* Chosen\nPreview body\n").unwrap();
            Self(root)
        }
        fn entries(&self) -> EntryWindow {
            let facts = crate::directory::Facts::scan(
                &self.0,
                crate::directory::Policy::default(),
                crate::directory::Limits::default(),
                &WorkerPermit::for_test(),
            )
            .unwrap();
            EntryWindow::new(
                &crate::directory::DirectorySource,
                Arc::new(facts),
                EntryPolicy::default(),
            )
        }
        fn target(&self) -> Target {
            Target {
                key: (self.0.join("chosen.org"), None),
                landing: Landing::Start,
                text: None,
                preparation: None,
                search: None,
            }
        }
    }
    impl Drop for FileFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn directory_seed_is_unprepared_and_uses_the_complete_buffer_key() {
        let fixture = FileFixture::new("launcher-seed");
        let source = &crate::directory::DirectorySource;
        let (seed_key, seed_buffer) = prepare_seed_provider(
            source,
            &crate::mode::DIRECTORY_MODE,
            &fixture.0,
            EntryPolicy::default(),
            None,
            ScreenSize {
                width: 54,
                height: 30,
            },
        )
        .unwrap()
        .unwrap();
        let Buffer::Document(seed_document) = seed_buffer else {
            panic!("directory seed is a document provider")
        };
        let seed = seed_document.app.entries.as_ref().unwrap();
        assert!(seed.opening_pending());
        assert!(seed.unprepared);
        assert!(seed.projection.rows.is_empty());
        assert!(seed.query_facts.is_none());
        assert!(seed.query_job.is_none());
        assert!(seed.job.is_none());
        assert!(seed.refresh.is_none());
        assert!(seed.metadata_job.is_none());
        assert!(!seed.preview.waiting());

        let (full_key, _full_buffer) = prepare_entry_provider(
            source,
            &crate::mode::DIRECTORY_MODE,
            &fixture.0,
            EntryPolicy::default(),
            EntryProviderOptions::default(),
            ScreenSize {
                width: 54,
                height: 30,
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(seed_key, full_key);
    }

    #[test]
    fn resumed_source_location_drives_preview_and_acceptance_until_selection_changes() {
        let fixture = FileFixture::new("resume-location");
        let path = fixture.0.join("chosen.org");
        let startup = PickStartup {
            query: "chosen.org".to_owned(),
            types: crate::pick::Types::DEFAULT,
            preferred: Some(path.clone()),
            location: Some(crate::navigation_target::PathLocation {
                path: path.clone(),
                line: 2,
                column: 4,
            }),
        };
        let (_, buffer) = prepare_entry_provider(
            &crate::directory::DirectorySource,
            &crate::mode::DIRECTORY_MODE,
            &fixture.0,
            EntryPolicy::default(),
            EntryProviderOptions {
                invocation: EntryInvocation::Launcher,
                pick_startup: Some(startup),
                ..EntryProviderOptions::default()
            },
            ScreenSize {
                width: 100,
                height: 30,
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let Buffer::Document(mut document) = buffer else {
            panic!("picker opens a document provider")
        };
        let mut entries = document.app.entries.take().unwrap();
        let candidate = entries.focused_candidate().unwrap();
        let crate::selection::Target::Location {
            path: selected,
            hint,
        } = &candidate.target
        else {
            panic!("resumed location is the focused candidate")
        };
        assert_eq!(selected, &path);
        let resource = crate::loading::read_file_snapshot_bounded(
            &path,
            &WorkerPermit::for_test(),
            4 * 1024 * 1024,
        )
        .unwrap();
        assert_eq!(resource.line_column(hint.byte), Some((2, 4)));
        assert!(
            matches!(entries.preview_target().unwrap().landing, Landing::Source(ref preview) if preview == hint)
        );
        entries.select_index(entries.selected);
        assert!(matches!(
            entries.focused_candidate().unwrap().target,
            crate::selection::Target::File(_)
        ));
        assert!(matches!(
            entries.preview_target().unwrap().landing,
            Landing::Start
        ));
    }

    #[test]
    fn initial_pick_query_is_admitted_with_stable_preview_geometry() {
        let fixture = FileFixture::new("launcher-query-startup");
        let source = &crate::directory::DirectorySource;
        let startup = PickStartup {
            query: "chosen".to_owned(),
            types: crate::pick::Types::DEFAULT,
            preferred: None,
            location: None,
        };

        for width in [100, 54] {
            let size = ScreenSize { width, height: 30 };
            let (_, seed_buffer) = prepare_seed_provider(
                source,
                &crate::mode::DIRECTORY_MODE,
                &fixture.0,
                EntryPolicy::default(),
                Some(&startup),
                size,
            )
            .unwrap()
            .unwrap();
            let Buffer::Document(seed_document) = seed_buffer else {
                panic!("directory seed is a document provider")
            };
            let seed_app = &seed_document.app;
            let seed = seed_app.entries.as_ref().unwrap();
            assert!(seed.opening_pending());
            assert_eq!(seed.query, startup.query);
            assert_eq!(seed.input_cursor, startup.query.len());
            assert!(seed.search_options.collect && seed.search_options.occurrences);
            assert_eq!(seed.pick_types, Some(startup.types));
            assert!(seed.preview_rect.width > 0 && seed.preview_rect.height > 0);
            let seed_layout = seed.allocations(seed_app.frame_layout());

            let (_, full_buffer) = prepare_entry_provider(
                source,
                &crate::mode::DIRECTORY_MODE,
                &fixture.0,
                EntryPolicy::default(),
                EntryProviderOptions {
                    invocation: EntryInvocation::Launcher,
                    pick_startup: Some(startup.clone()),
                    ..EntryProviderOptions::default()
                },
                size,
                &WorkerPermit::for_test(),
            )
            .unwrap();
            let Buffer::Document(full_document) = full_buffer else {
                panic!("directory provider is a document buffer")
            };
            let full_app = &full_document.app;
            let full = full_app.entries.as_ref().unwrap();
            assert_eq!(full.query, startup.query);
            assert_eq!(full.query_key.as_ref().unwrap().query, startup.query);
            assert!(!full.selectable.is_empty());
            let full_layout = full.allocations(full_app.frame_layout());
            assert_eq!(seed_layout.entries, full_layout.entries);
            assert_eq!(seed_layout.preview, full_layout.preview);
            assert_eq!(seed.size, full.size);
        }
    }

    #[test]
    fn invalid_initial_pick_query_keeps_the_loaded_listing_for_recovery() {
        let fixture = FileFixture::new("launcher-query-error");
        let startup = PickStartup {
            query: "/chosen/g".to_owned(),
            types: crate::pick::Types::DEFAULT,
            preferred: None,
            location: None,
        };
        let (_, buffer) = prepare_entry_provider(
            &crate::directory::DirectorySource,
            &crate::mode::DIRECTORY_MODE,
            &fixture.0,
            EntryPolicy::default(),
            EntryProviderOptions {
                invocation: EntryInvocation::Launcher,
                pick_startup: Some(startup.clone()),
                ..EntryProviderOptions::default()
            },
            ScreenSize {
                width: 100,
                height: 30,
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let Buffer::Document(mut document) = buffer else {
            panic!("directory provider is a document provider")
        };
        let entries = document.app.entries.as_mut().unwrap();
        for _ in 0..8 {
            if entries.acceptance_ready() {
                break;
            }
            entries.wait_ready();
        }
        assert!(entries.acceptance_ready());
        assert_eq!(entries.query, startup.query);
        assert_eq!(entries.query_key.as_ref().unwrap().query, startup.query);
        assert!(entries.query_facts.is_some());
        assert!(entries.startup_query_error.is_some());
        assert!(entries.notice_is_error);
        assert!(entries.notice.contains("Unsupported regex flags: g"));
        assert!(entries
            .projection
            .rows
            .iter()
            .any(|row| row.text.contains("chosen.org")));
        assert!(entries
            .projection
            .rows
            .iter()
            .any(|row| row.candidate.is_some()));
        assert!(!entries.selectable.is_empty());
    }

    fn incomplete_window(fixture: &FileFixture) -> EntryWindow {
        let mut facts = crate::directory::Facts::scan(
            &fixture.0,
            crate::directory::Policy::default(),
            crate::directory::Limits::default(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        facts.discovery_complete = false;
        let mut entries = EntryWindow::new(
            &crate::directory::DirectorySource,
            Arc::new(facts),
            EntryPolicy::default(),
        );
        entries.preferred_target = Some(EntryIdentity {
            path: fixture.0.clone(),
            location: None,
            matched: false,
        });
        entries.size = (100, 27);
        entries.schedule();
        settle(&mut entries);
        entries
    }

    #[test]
    fn pending_resume_survives_two_partial_projections_without_accepting_another_row() {
        let fixture = FileFixture::new("pending-resume");
        let path = fixture.0.join("chosen.org");
        let other = fixture.0.join("other.org");
        std::fs::write(&other, "* Other\n").unwrap();
        let mut entries = incomplete_window(&fixture);
        entries.startup_location = Some(
            resolve_startup_location(
                &crate::navigation_target::PathLocation {
                    path: path.clone(),
                    line: 2,
                    column: 2,
                },
                &WorkerPermit::for_test(),
            )
            .unwrap(),
        );
        let partial = || EntryProjection {
            keyboard_start_row: 0,
            match_face: crate::tui::faces::SEARCH_MATCH,
            rows: vec![EntryRow {
                candidate: Some(crate::directory::candidate_for(
                    other.clone(),
                    None,
                    "other.org".to_owned(),
                )),
                text: "other.org".to_owned(),
                highlights: Vec::new(),
                level: 1,
                matched: true,
                target: Some((other.clone(), false)),
                location: None,
                gutter: TreeGutter::default(),
            }],
            matched: 1,
            partial: true,
            overflow: false,
            selected: Some(other.clone()),
        };
        for _ in 0..2 {
            entries.install_projection(Prepared::new(entries.revision, partial()));
            entries.pending_accept = true;
            settle(&mut entries);
            assert!(!entries.pick_ready());
            assert!(entries.focused_candidate().is_none());
            assert!(entries.preview_target().is_none());
            assert!(!entries.take_pending_accept());
            assert!(entries.pending_accept);
            for _ in 0..3 {
                assert!(!entries.poll(), "unrelated preview must stay idle");
            }
        }
        entries.query = "chosen.org".to_owned();
        entries.schedule();
        settle(&mut entries);
        assert_eq!(entries.selected_target().unwrap().0, path);
        assert!(matches!(
            entries.focused_candidate().unwrap().target,
            crate::selection::Target::Location { .. }
        ));
        assert!(entries.take_pending_accept());
        assert!(!entries.take_pending_accept());
    }

    #[test]
    fn initial_directory_provider_selects_root_with_blank_preview_and_idle_poll() {
        let fixture = FileFixture::new("initial-root");
        for width in [100, 54] {
            let size = ScreenSize { width, height: 30 };
            let (_, mut buffer) = prepare_entry_provider(
                &crate::directory::DirectorySource,
                &crate::mode::DIRECTORY_MODE,
                &fixture.0,
                EntryPolicy::default(),
                EntryProviderOptions::default(),
                size,
                &WorkerPermit::for_test(),
            )
            .unwrap();
            let Buffer::Document(document) = &mut buffer else {
                unreachable!()
            };
            let layout = document.app.frame_layout();
            let entries = document.app.entries.as_mut().unwrap();
            settle(entries);
            assert_eq!(entries.selected_target(), Some(&(fixture.0.clone(), true)));
            assert!(entries.preview_target().is_none());
            assert!(entries.preview.frame_layout().is_none());
            assert_eq!(entries.allocations(layout).entries, layout.rects.body);
            let mut canvas = Canvas::new(width, 30);
            entries.draw(&mut canvas, layout).unwrap();
            let text: String = (0..30).map(|row| canvas.row_text(row)).collect();
            assert!(text.contains("chosen.org"));
            assert!(!text.contains("Preview body"));
            let (_, allocations) = count_allocations(|| {
                for _ in 0..100 {
                    assert!(!entries.poll());
                }
            });
            assert_eq!(
                allocations, 0,
                "blank root cannot repeatedly restart preview"
            );
            entries.command(Command::MenuNext, key(KeyCode::Down));
            assert!(entries.preview_rect.width > 0 && entries.preview_rect.height > 0);
            settle(entries);
            assert!(entries.preview.ready_for(&fixture.target()));
        }
    }

    #[test]
    fn directory_auxiliary_inset_fits_all_providers_and_admits_only_body() {
        let fixture = FileFixture::new("inset-providers");
        std::fs::write(fixture.0.join("chosen.md"), "# Markdown\nPreview body\n").unwrap();
        std::fs::write(fixture.0.join("chosen.rs"), "fn preview_body() {}\n").unwrap();
        std::fs::create_dir(fixture.0.join("child")).unwrap();
        std::fs::write(fixture.0.join("child/inside.org"), "* Inside\n").unwrap();
        let mut entries = fixture.entries();
        for query in ["chosen.org", "chosen.md", "chosen.rs", "child/$"] {
            entries.query = query.to_owned();
            entries.schedule();
            settle(&mut entries);
            assert_eq!(entries.selected_target().unwrap().1, query == "child/$");
            for (width, height) in [(100, 30), (54, 30), (100, 10), (180, 10), (100, 30)] {
                let layout =
                    FrameLayout::single(ScreenSize { width, height }, PanelRequest::default(), 1);
                entries.fit(layout);
                entries.select_preview();
                settle(&mut entries);
                let outer = entries.allocations(layout).preview;
                let allocation = entries.preview_allocation(outer);
                let provider = allocation.layout(layout);
                let fitted = entries.preview.frame_layout().expect("prepared provider");
                assert_eq!(
                    fitted.rects.body.width, provider.rects.body.width,
                    "{query}"
                );
                assert_eq!(
                    fitted.rects.body.height, provider.rects.body.height,
                    "{query}"
                );
                assert_eq!(provider.rects.header.height, 0);
                assert_eq!(provider.echo.height, 0);
                let compact_right = width >= 80 && outer.height < 12;
                assert_eq!(
                    provider.rects.body.y,
                    outer.y + usize::from(width >= 80 && !compact_right)
                );
                assert_eq!(provider.rects.modeline.height, 0);
                assert_eq!(
                    provider.rects.body.y + provider.rects.body.height,
                    outer.y + outer.height - usize::from(!compact_right)
                );
                let mut canvas = Canvas::new(width, height);
                entries.draw(&mut canvas, layout).unwrap();
                if compact_right {
                    assert_eq!(provider.rects.body, outer);
                    assert!(!canvas.row_text(outer.y).contains("┌"));
                } else if width >= 80 {
                    assert!(canvas.row_text(outer.y).contains("┌"), "{query}");
                    assert!(canvas.row_text(outer.y + outer.height - 1).contains("┘"));
                } else {
                    assert!(!canvas.row_text(outer.y).contains("┌"));
                    assert!(canvas.row_text(outer.y + outer.height - 1).contains("─"));
                }
                for row in outer.y..outer.y + outer.height {
                    for column in outer.x..outer.x + outer.width {
                        let body = provider.rects.body;
                        let expected = row >= body.y
                            && row < body.y + body.height
                            && column >= body.x
                            && column < body.x + body.width;
                        assert_eq!(entries.preview_contains(layout, row, column), expected);
                    }
                }
                let (_, allocations) = count_allocations(|| {
                    for _ in 0..20 {
                        canvas.begin_frame(width, height);
                        entries.draw(&mut canvas, layout).unwrap();
                    }
                });
                assert_eq!(allocations, 0, "warm inset provider {query} at {width}");
            }
        }
    }

    #[test]
    fn navigation_counts_require_a_query_and_never_show_scroll() {
        let fixture = FileFixture::new("query-counts");
        let mut entries = fixture.entries();
        settle(&mut entries);
        for query in ["", "   ", "chosen", ""] {
            entries.query = query.to_owned();
            entries.schedule();
            settle(&mut entries);
            entries.projection.overflow = true;
            let projection = entries
                .query_facts
                .as_ref()
                .unwrap()
                .project(
                    entries.size.1,
                    entries.size.0,
                    None,
                    &WorkerPermit::for_test(),
                )
                .unwrap();
            let mut prepared = Prepared::new(entries.revision, projection);
            prepared.projection.overflow = true;
            entries.install_projection(prepared);
            assert_eq!(entries.notice.contains("matches"), !query.trim().is_empty());
            assert!(!entries.notice.contains("scroll"));
            if !query.trim().is_empty() {
                let notice = entries.minibuffer_notice().unwrap();
                assert_eq!(notice.query_gap, 9);
                assert_eq!(notice.face, super::super::faces::DIRECTORY_SEARCH_COUNT);
                entries.collection_error = Some("Collection unavailable".to_owned());
                let notice = entries.minibuffer_notice().unwrap();
                assert_eq!(notice.query_gap, 2);
                assert_eq!(notice.face, super::super::faces::SEARCH_RESULT);
                entries.collection_error = None;
            }
        }
        let projection = entries
            .query_facts
            .as_ref()
            .unwrap()
            .project(
                entries.size.1,
                entries.size.0,
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap();
        let mut prepared = Prepared::new(entries.revision, projection);
        prepared.projection.partial = true;
        entries.install_projection(prepared);
        assert_eq!(entries.notice, "Limited scan");
        assert_eq!(
            entries.minibuffer_notice().unwrap().face,
            super::super::faces::SEARCH_RESULT
        );
    }

    #[test]
    fn discovery_completion_preserves_root_and_peer_query_after_origin_closes() {
        let fixture = FileFixture::new("staged-completion");
        let mut origin = incomplete_window(&fixture);
        assert!(origin.notice.is_empty());
        assert_eq!(origin.selected_target().unwrap().0, fixture.0);
        let (sender, receiver) = std::sync::mpsc::channel();
        let job = WorkerJob::spawn("test-entry-completion", move |permit| loop {
            permit.check()?;
            match receiver.try_recv() {
                Ok(result) => return result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err("test completion sender closed".to_owned());
                }
            }
        });
        origin.buffer.current.lock().unwrap().discovery = Some(job);
        origin.dirty |= ENTRY_DISCOVERY;
        assert!(
            origin.waiting(),
            "uncollected discovery needs bounded input waits"
        );
        let mut root_peer = origin.attached();
        root_peer.size = (54, 27);
        root_peer.schedule();
        settle(&mut root_peer);
        let mut query_peer = origin.attached();
        query_peer.query = "later".to_owned();
        query_peer.size = (100, 27);
        query_peer.schedule();
        settle(&mut query_peer);
        assert!(query_peer.selected_target().is_none());
        query_peer.command(Command::MenuAccept, key(KeyCode::Enter));
        assert!(query_peer.pending_accept);
        assert!(!query_peer.take_pending_accept());
        drop(origin);
        std::fs::write(fixture.0.join("later.org"), "* Later\n").unwrap();
        let snapshot = crate::directory::DirectorySource
            .load(
                &fixture.0,
                EntryPolicy::default(),
                &WorkerPermit::for_test(),
            )
            .unwrap();
        root_peer.query = "chosen".to_owned();
        root_peer.input_cursor = 6;
        root_peer.schedule();
        settle(&mut root_peer);
        root_peer.command(
            Command::InputKillAll,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        sender.send(Ok(OwnedSnapshot::new(snapshot))).unwrap();
        let due = Instant::now() + Duration::from_secs(3);
        while !root_peer.snapshot.discovery_complete() {
            root_peer.poll();
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        settle(&mut root_peer);
        query_peer.poll();
        settle(&mut query_peer);
        assert!(root_peer.snapshot.discovery_complete());
        assert_eq!(root_peer.selected_target().unwrap().0, fixture.0);
        assert!(root_peer.preview_target().is_none());
        assert_eq!(query_peer.query, "later");
        assert_eq!(
            query_peer.selected_target().unwrap().0,
            fixture.0.join("later.org")
        );
        assert!(root_peer.notice.is_empty());
        assert!(query_peer.notice.contains("1 matches"));
        assert!(query_peer.take_pending_accept());
        assert!(!query_peer.take_pending_accept());
    }

    #[test]
    fn discovery_rerun_before_first_flush_is_follow_up_work() {
        let fixture = FileFixture::new("discovery-before-flush");
        let mut entries = incomplete_window(&fixture);
        assert!(entries.publication.has_rows());
        assert!(!entries.publication.initial_published());
        assert!(!entries.interaction_pending());
        let (sender, receiver) = std::sync::mpsc::channel();
        let job = WorkerJob::spawn("test-entry-completion", move |permit| loop {
            permit.check()?;
            match receiver.try_recv() {
                Ok(result) => return result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err("test completion sender closed".to_owned());
                }
            }
        });
        entries.buffer.current.lock().unwrap().discovery = Some(job);
        entries.dirty |= ENTRY_DISCOVERY;
        let snapshot = crate::directory::DirectorySource
            .load(
                &fixture.0,
                EntryPolicy::default(),
                &WorkerPermit::for_test(),
            )
            .unwrap();
        sender.send(Ok(OwnedSnapshot::new(snapshot))).unwrap();
        // Land discovery and schedule its rerun without polling the rerun job,
        // so the check below cannot race the worker finishing.
        let due = Instant::now() + Duration::from_secs(5);
        while !entries.land_discovery() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(entries.adopt_buffer_revision());
        assert!(entries.snapshot.discovery_complete());
        // The rerun is scheduled and unfinished, yet startup may end here.
        assert!(entries.query_job.is_some() || entries.job.is_some());
        assert!(!entries.interaction_pending());
        assert!(!entries.interaction_task_pending());
        // A user query is foreground work again.
        entries.query = "x".to_owned();
        entries.schedule();
        assert!(entries.interaction_pending());
        settle(&mut entries);
        assert!(!entries.interaction_pending());
    }
    #[test]
    fn discovery_over_an_unsatisfied_query_keeps_its_interaction_pending() {
        let fixture = FileFixture::new("discovery-over-query");
        let mut entries = incomplete_window(&fixture);
        assert!(entries.publication.has_rows());
        let (sender, receiver) = std::sync::mpsc::channel();
        let job = WorkerJob::spawn("test-entry-completion", move |permit| loop {
            permit.check()?;
            match receiver.try_recv() {
                Ok(result) => return result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err("test completion sender closed".to_owned());
                }
            }
        });
        entries.buffer.current.lock().unwrap().discovery = Some(job);
        entries.dirty |= ENTRY_DISCOVERY;
        let snapshot = crate::directory::DirectorySource
            .load(
                &fixture.0,
                EntryPolicy::default(),
                &WorkerPermit::for_test(),
            )
            .unwrap();
        sender.send(Ok(OwnedSnapshot::new(snapshot))).unwrap();
        // A typed query is outstanding when discovery lands. Landing and
        // adopting it never poll the query job, so the check cannot race the
        // worker finishing that query.
        entries.query = "x".to_owned();
        entries.schedule();
        assert!(entries.interaction_pending());
        let due = Instant::now() + Duration::from_secs(5);
        while !entries.land_discovery() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(entries.adopt_buffer_revision());
        assert!(entries.snapshot.discovery_complete());
        assert!(
            entries.interaction_pending(),
            "typed query interaction ended before its rows arrived"
        );
        assert_ne!(entries.publication.reason(), publication::Reason::Discovery);
        settle(&mut entries);
        assert!(!entries.interaction_pending());
    }
    #[test]
    fn discovery_failure_is_shared_and_survives_query_and_refit() {
        let fixture = FileFixture::new("staged-failure");
        let mut entries = incomplete_window(&fixture);
        let mut peer = entries.attached();
        peer.size = (54, 20);
        peer.schedule();
        settle(&mut peer);
        let (job, sender) = WorkerJob::expired_for_test();
        entries.buffer.current.lock().unwrap().discovery = Some(job);
        entries.dirty |= ENTRY_DISCOVERY;
        sender
            .send(Err("test discovery failure".to_owned()))
            .unwrap();
        entries.poll();
        settle(&mut entries);
        peer.poll();
        settle(&mut peer);
        assert!(entries.notice.contains("test discovery failure"));
        assert!(peer.notice.contains("test discovery failure"));
        peer.query = "chosen".to_owned();
        peer.size = (100, 27);
        peer.schedule();
        settle(&mut peer);
        assert!(peer.notice.contains("refresh to retry"));
    }

    #[test]
    fn entry_root_tasks_cover_prefetch_fallback_and_project_opening() {
        use crate::event_trace::{self as trace, AttributeValue, Context, Phase, Record, Status};

        // The recorder installs once per process. Isolate this real capture from
        // parallel tests and leave their tracing policy unchanged.
        const CASE: &str = "OV_TEST_ENTRY_ROOT_TASKS";
        if std::env::var_os(CASE).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tui::entry_view::tests::entry_root_tasks_cover_prefetch_fallback_and_project_opening",
                    "--nocapture",
                ])
                .env(CASE, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let mut reader = trace::start_session(
            trace::DEFAULT_CAPTURE_CAPACITY,
            trace::DEFAULT_QUEUED_BATCHES,
            Instant::now(),
        )
        .unwrap();
        let fixture = FileFixture::new("root-task-trace");
        let origin = fixture.0.join("chosen.org");
        let size = ScreenSize {
            width: 54,
            height: 30,
        };
        let launch = EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: fixture.0.clone(),
            root: EntryRootStart::Explicit(fixture.0.clone()),
            pick_startup: None,
        };
        let contexts = std::array::from_fn::<_, 3, _>(|_| Context::root(trace::new_event_id()));
        for (path, context) in contexts.into_iter().enumerate() {
            let _context = trace::context_guard(context);
            match path {
                0 | 1 => {
                    let prefetch = (path == 0).then(|| launch.prefetch().unwrap());
                    let mut nav = Navigation::new(
                        App::new("* Origin\n", &origin, size.width, size.height),
                        None,
                        false,
                        origin.clone(),
                    );
                    launch.admit_seed(&mut nav, size).unwrap();
                    let opening = Opening::start_launcher(
                        &nav,
                        launch.clone(),
                        EntryPolicy::default(),
                        size,
                        prefetch,
                    )
                    .unwrap();
                    let unrelated = Context::root(trace::new_event_id());
                    let _ambient = trace::context_guard(unrelated);
                    poll_opening(&mut nav, opening);
                    assert_eq!(trace::current(), Some(unrelated));
                }
                _ => {
                    load_project_entries(
                        &crate::directory::DirectorySource,
                        &origin,
                        None,
                        size,
                        &WorkerPermit::for_test(),
                    )
                    .unwrap();
                }
            }
            trace::flush();
        }
        let mut records = Vec::new();
        // Worker result publication precedes its final trace flush. Wait for
        // actual lower-stage records rather than racing that flush or sleeping
        // for an assumed startup duration.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(batch) = reader.try_recv() {
                records.extend(batch.records[..batch.len].iter().flatten().copied());
            }
            let resolutions = records
                .iter()
                .filter(|record| {
                    matches!(
                        record,
                        Record::Span { id, phase: Phase::Stage, .. }
                            if contexts.iter().any(|owner| owner.event_id == *id)
                    ) && records.iter().any(|attribute| {
                        matches!(
                            (record, attribute),
                            (Record::Span { span, .. }, Record::Attribute {
                                context, key: "ov.stage.name",
                                value: AttributeValue::Text("directory root resolution"),
                            }) if *span == context.span_id
                        )
                    })
                })
                .count();
            if resolutions == contexts.len() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "root-stage trace was not published"
            );
            std::thread::yield_now();
        }
        assert_eq!(reader.counter_handle().dropped_count(), 0);
        for context in contexts {
            let named = |key, name| {
                records
                    .iter()
                    .filter_map(|record| match record {
                        Record::Attribute {
                            context: owner,
                            key: actual_key,
                            value: AttributeValue::Text(actual_name),
                        } if owner.event_id == context.event_id
                            && *actual_key == key
                            && *actual_name == name =>
                        {
                            Some(*owner)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let roots = named("ov.task.name", "entry-roots");
            let resolution = named("ov.stage.name", "directory root resolution");
            let admission = named("ov.stage.name", "entry opening admission");
            if context == contexts[2] {
                assert!(admission.is_empty(), "loading alone does not admit a view");
            } else {
                assert_eq!(admission.len(), 1, "admission retains the opening's cause");
                assert!(
                    records.iter().any(|record| matches!(
                        record,
                        Record::Span { id, span, phase: Phase::Stage, parent, .. }
                            if *id == context.event_id && *span == admission[0].span_id
                                && *parent == Some(context.span_id)
                    )),
                    "admission closes under the initiating event root"
                );
            }
            assert_eq!(roots.len(), 1, "one root task per actual root call");
            assert_eq!(resolution.len(), 1, "one lower-level root stage");
            assert!(
                records.iter().any(|record| matches!(
                    record,
                    Record::Span { id, span, parent, phase: Phase::Stage, .. }
                        if *id == context.event_id && *parent == Some(roots[0].span_id)
                            && *span == resolution[0].span_id
                )),
                "root resolution must be nested inside its task"
            );
            assert!(
                records.iter().any(|record| matches!(
                    record,
                    Record::Span { id, span, phase: Phase::WorkerTask, status: Status::Ok, .. }
                        if *id == context.event_id && *span == roots[0].span_id
                )),
                "the root task must close successfully for its initiating event"
            );
        }
    }

    #[test]
    fn prefetched_launcher_opening_matches_the_unprefetched_one() {
        let fixture = FileFixture::new("launcher-prefetch");
        let nested = fixture.0.join("nested");
        std::fs::create_dir_all(nested.join("deeper")).unwrap();
        std::fs::create_dir_all(fixture.0.join(".git")).unwrap();
        std::fs::write(nested.join("deeper/leaf.md"), "leaf").unwrap();
        std::fs::write(nested.join("note.org"), "* Note\n").unwrap();
        std::fs::write(fixture.0.join(".hidden.org"), "* Hidden\n").unwrap();
        let origin = fixture.0.join("origin.org");
        std::fs::write(&origin, "* Origin\n").unwrap();
        let size = ScreenSize {
            width: 54,
            height: 30,
        };
        let open = |launch: &EntryLaunch, policy: EntryPolicy, prefetch: Option<LaunchPrefetch>| {
            let mut nav = Navigation::new(
                App::new("* Origin\n", &origin, size.width, size.height),
                None,
                false,
                origin.clone(),
            );
            launch.admit_seed(&mut nav, size).unwrap();
            let opening =
                Opening::start_launcher(&nav, launch.clone(), policy, size, prefetch).unwrap();
            poll_opening(&mut nav, opening);
            let entries = nav.app.entries.as_ref().unwrap();
            let rows: Vec<String> = entries
                .projection
                .rows
                .iter()
                .map(|row| row.text.clone())
                .collect();
            (
                entries.root().to_owned(),
                entries.root_policy().cloned(),
                rows,
            )
        };
        for root in [
            EntryRootStart::Project,
            EntryRootStart::Explicit(nested.clone()),
        ] {
            let launch = EntryLaunch {
                mode: &crate::mode::DIRECTORY_MODE,
                invocation_directory: nested.clone(),
                root,
                pick_startup: None,
            };
            let plain = open(&launch, EntryPolicy::default(), None);
            let prefetched = open(&launch, EntryPolicy::default(), launch.prefetch());
            assert!(plain.2.iter().any(|row| row.contains("note.org")));
            assert_eq!(prefetched, plain);
        }
        // A prefetch read under the default policy never serves another one.
        let launch = EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: fixture.0.clone(),
            root: EntryRootStart::Explicit(fixture.0.clone()),
            pick_startup: None,
        };
        let hidden = EntryPolicy {
            hidden: true,
            no_ignore: false,
        };
        let (_, _, rows) = open(&launch, hidden, launch.prefetch());
        assert!(
            rows.iter().any(|row| row.contains(".hidden.org")),
            "{rows:?}"
        );
        assert_eq!(rows, open(&launch, hidden, None).2);
    }

    #[test]
    fn launcher_admission_replaces_seed_and_resolves_each_start_root() {
        let fixture = FileFixture::new("launcher-roots");
        let nested = fixture.0.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(fixture.0.join(".git")).unwrap();
        let origin = fixture.0.join("origin.org");
        std::fs::write(&origin, "* Origin\n").unwrap();
        let size = ScreenSize {
            width: 54,
            height: 30,
        };

        for (name, invocation, root_start, expected_root, expected_project) in [
            (
                "project",
                nested.clone(),
                EntryRootStart::Project,
                fixture.0.clone(),
                Some(fixture.0.clone()),
            ),
            (
                "explicit",
                fixture.0.clone(),
                EntryRootStart::Explicit(nested.clone()),
                nested.clone(),
                Some(fixture.0.clone()),
            ),
        ] {
            let mut nav = Navigation::new(
                App::new("* Origin\n", &origin, size.width, size.height),
                None,
                false,
                origin.clone(),
            );
            let launch = EntryLaunch {
                mode: &crate::mode::DIRECTORY_MODE,
                invocation_directory: invocation.clone(),
                root: root_start,
                pick_startup: None,
            };
            let opening = launch.admit(&mut nav, size).unwrap().unwrap();
            let seed_key = nav.key();
            let seed_runtime = nav
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap()
                .buffer;
            assert!(nav.app.entries.as_ref().unwrap().opening_pending());
            poll_opening(&mut nav, opening);
            assert_eq!(nav.app.entries.as_ref().unwrap().root(), expected_root);
            let policy = nav.app.entries.as_ref().unwrap().root_policy().unwrap();
            assert_eq!(policy.invocation_directory, invocation);
            assert_eq!(policy.project_root, expected_project);
            assert!(nav.store.resource_snapshot(seed_runtime).is_none());
            if name == "explicit" {
                assert_eq!(
                    nav.key(),
                    seed_key,
                    "an explicit DIR keeps its resource key"
                );
            } else {
                assert_ne!(nav.key(), seed_key, "project root changes the provider key");
            }
            assert!(!nav.buffer_paths().contains(&seed_key.0));
        }

        let outside = FileFixture::new("launcher-no-project");
        let mut nav = Navigation::new(
            App::new("* Origin\n", &origin, size.width, size.height),
            None,
            false,
            origin,
        );
        let opening = EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: outside.0.clone(),
            root: EntryRootStart::Project,
            pick_startup: None,
        }
        .admit(&mut nav, size)
        .unwrap()
        .unwrap();
        let seed_key = nav.key();
        let seed_runtime = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        poll_opening(&mut nav, opening);
        assert_eq!(nav.key(), seed_key);
        assert!(nav.store.resource_snapshot(seed_runtime).is_none());
        assert_eq!(nav.app.entries.as_ref().unwrap().root(), outside.0);
        assert_eq!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .root_policy()
                .unwrap()
                .project_root,
            None
        );
    }

    #[test]
    fn failed_launcher_refresh_retries_root_resolution_from_the_saved_request() {
        let fixture = FileFixture::new("launcher-retry");
        let nested = fixture.0.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(fixture.0.join(".git")).unwrap();
        let broken_root = fixture.0.join("temporary-file-root");
        std::fs::write(&broken_root, "not a directory").unwrap();
        let origin = fixture.0.join("origin.org");
        std::fs::write(&origin, "* Origin\n").unwrap();
        let size = ScreenSize {
            width: 54,
            height: 30,
        };
        let mut nav = Navigation::new(
            App::new("* Origin\n", &origin, size.width, size.height),
            None,
            false,
            origin,
        );
        let request = EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: nested.clone(),
            root: EntryRootStart::Explicit(broken_root.clone()),
            pick_startup: None,
        };
        let first_opening = request.admit(&mut nav, size).unwrap().unwrap();
        poll_opening(&mut nav, first_opening);
        {
            let failed_seed = nav.app.entries.as_ref().unwrap();
            assert!(failed_seed.unprepared);
            assert!(failed_seed.root_policy().is_none());
        }

        std::fs::remove_file(&broken_root).unwrap();
        std::fs::create_dir(&broken_root).unwrap();

        let (retry, policy) = {
            let entries = nav.app.entries.as_mut().unwrap();
            assert!(entries.unprepared);
            match entries.command(Command::EntryRefresh, key(KeyCode::Null)) {
                Action::RetryLauncher(request, policy) => (request, policy),
                _ => panic!("failed launcher refresh must retry its saved launch"),
            }
        };
        let opening = retry.retry(&mut nav, policy, size).unwrap();
        assert!(nav.app.entries.as_ref().unwrap().opening_pending());
        poll_opening(&mut nav, opening);

        let entries = nav.app.entries.as_ref().unwrap();
        assert_eq!(entries.root(), broken_root);
        let policy = entries.root_policy().unwrap();
        assert_eq!(policy.invocation_directory, nested);
        assert_eq!(policy.project_root, Some(fixture.0.clone()));
        assert_eq!(policy.toggle_target(entries.root()), Ok(nested.as_path()));
    }

    #[test]
    fn cancelled_seed_never_runs_a_query_and_explicit_refresh_retries_discovery() {
        let fixture = FileFixture::new("launcher-cancel");
        let (_, seed_buffer) = prepare_seed_provider(
            &crate::directory::DirectorySource,
            &crate::mode::DIRECTORY_MODE,
            &fixture.0,
            EntryPolicy::default(),
            None,
            ScreenSize {
                width: 54,
                height: 30,
            },
        )
        .unwrap()
        .unwrap();
        let Buffer::Document(document) = seed_buffer else {
            panic!("directory seed is a document provider")
        };
        let mut entries = document.app.entries.unwrap();
        entries.cancel_opening();
        entries.query = "chosen".to_owned();
        entries.schedule();
        assert!(!entries.opening_pending());
        assert!(entries.unprepared);
        assert!(entries.query_job.is_none());
        assert!(entries.job.is_none());
        assert!(entries.refresh.is_none());

        entries.refresh(EntryPolicy::default());
        assert!(!entries.unprepared);
        assert!(entries.refresh.is_some());
        settle(&mut entries);
        assert!(entries.selected_target().is_some());
    }

    #[test]
    fn launcher_paste_replays_as_query_text_after_seed_admission() {
        let fixture = FileFixture::new("launcher-paste");
        let mut entries = fixture.entries();
        entries.invocation = EntryInvocation::Launcher;
        assert!(matches!(
            entries.command_text(Command::InputSelfInsert, "chosen\nfile"),
            Action::Handled
        ));
        assert_eq!(entries.query, "chosenfile");
        assert_eq!(entries.input_cursor, "chosenfile".len());
        assert!(entries.query_job.is_some());
    }

    #[test]
    fn failed_seed_keeps_pasted_query_without_searching_seed_facts() {
        let fixture = FileFixture::new("launcher-failed-paste");
        let (_, seed_buffer) = prepare_seed_provider(
            &crate::directory::DirectorySource,
            &crate::mode::DIRECTORY_MODE,
            &fixture.0,
            EntryPolicy::default(),
            None,
            ScreenSize {
                width: 54,
                height: 30,
            },
        )
        .unwrap()
        .unwrap();
        let Buffer::Document(document) = seed_buffer else {
            panic!("directory seed is a document provider")
        };
        let mut entries = document.app.entries.unwrap();
        entries.fail_opening("temporary scan failure".to_owned());

        assert!(matches!(
            entries.command_text(Command::InputSelfInsert, "query\ntext"),
            Action::Handled
        ));
        assert_eq!(entries.query, "querytext");
        assert!(entries.query_job.is_none());
        assert!(entries.job.is_none());
        assert!(entries.projection.rows.is_empty());
        assert!(!entries.preview.waiting());
    }

    #[test]
    fn ordinary_directory_search_accepts_paste_through_shared_query_editor() {
        let fixture = FileFixture::new("ordinary-paste");
        let mut entries = fixture.entries();
        assert_eq!(entries.invocation, EntryInvocation::Buffer);
        assert!(matches!(
            entries.command_text(Command::InputSelfInsert, "chosen\nfile"),
            Action::Handled
        ));
        assert_eq!(entries.query, "chosenfile");
        assert_eq!(entries.input_cursor, "chosenfile".len());
        assert!(entries.query_job.is_some());
    }

    #[test]
    fn failed_ordinary_reroot_keeps_the_complete_entry_view() {
        let fixture = FileFixture::new("reroot-failure-keeps-view");
        let origin = fixture.0.join("origin.org");
        std::fs::write(&origin, "* Origin\n").unwrap();
        let mut nav = Navigation::new(App::new("* Origin\n", &origin, 54, 30), None, false, origin);
        let size = ScreenSize {
            width: 54,
            height: 30,
        };
        let first =
            Opening::start(&nav, &crate::mode::DIRECTORY_MODE, fixture.0.clone(), size).unwrap();
        poll_opening(&mut nav, first);
        let entries = nav.app.entries.as_mut().unwrap();
        entries.query = "chosen".to_owned();
        entries.schedule();
        settle(entries);
        let target = entries.selected_target().unwrap().0.clone();
        let rows = entries.projection.rows.len();
        assert!(rows > 0);

        let missing = fixture.0.join("missing-root");
        let opening = Opening::start(&nav, &crate::mode::DIRECTORY_MODE, missing, size).unwrap();
        poll_opening(&mut nav, opening);
        let entries = nav.app.entries.as_ref().unwrap();
        assert_eq!(entries.query, "chosen");
        assert_eq!(entries.selected_target().unwrap().0, target);
        assert_eq!(entries.projection.rows.len(), rows);
        assert!(!entries.unprepared);
    }

    #[test]
    fn launcher_accept_records_root_only_after_the_shared_accept_succeeds() {
        let fixture = FileFixture::new("launcher-accept");
        let origin = fixture.0.join("origin.org");
        std::fs::write(&origin, "* Origin\n").unwrap();
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut nav = Navigation::new(
            App::new("* Origin\n", &origin, size.width, size.height),
            None,
            false,
            origin.clone(),
        );
        let opening = EntryLaunch {
            mode: &crate::mode::DIRECTORY_MODE,
            invocation_directory: fixture.0.clone(),
            root: EntryRootStart::Explicit(fixture.0.clone()),
            pick_startup: None,
        }
        .admit(&mut nav, size)
        .unwrap()
        .unwrap();
        assert!(!nav.permits_split());
        poll_opening(&mut nav, opening);
        let path = fixture.0.join("chosen.org");
        let document = OutlineDocument::from_projection(
            &crate::mode::ORG_MODE,
            Projection::plain(Cow::Borrowed("* Chosen\n")),
        )
        .unwrap();
        let buffer = Buffer::Document(Box::new(DocumentBuffer::new(
            App::from_document(&document, &path, size.width, size.height),
            document,
        )));
        assert!(nav.accept_picked((path.clone(), None), buffer));
        assert_eq!(nav.take_launcher_accepted_root(), Some(path.clone()));
        assert!(nav.app.entries.is_none());
    }

    fn poll_opening(nav: &mut Navigation, opening: Opening) {
        let due = Instant::now() + Duration::from_secs(3);
        while opening.poll(nav).is_none() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn opening_owner_poll_is_allocation_free_when_idle_and_consumes_completion_once() {
        let fixture = FileFixture::new("opening-owner-poll");
        let origin = fixture.0.join("origin.org");
        std::fs::write(&origin, "* Origin\n").unwrap();
        let mut nav = Navigation::new(App::new("* Origin\n", &origin, 54, 30), None, false, origin);
        let mut empty = None;
        let (_, allocations) = count_allocations(|| {
            for _ in 0..8 {
                assert!(!Opening::poll_or_cancel(&mut empty, &mut nav, false));
            }
        });
        assert_eq!(allocations, 0, "idle opening-owner poll");

        let size = ScreenSize {
            width: 54,
            height: 30,
        };
        let mut opening = Some(
            Opening::start(&nav, &crate::mode::DIRECTORY_MODE, fixture.0.clone(), size).unwrap(),
        );
        let due = Instant::now() + Duration::from_secs(3);
        loop {
            if Opening::poll_or_cancel(&mut opening, &mut nav, false) {
                break;
            }
            assert!(Instant::now() < due, "entry opening did not complete");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(opening.is_none());
        assert!(nav.app.entries.is_some());
        assert_eq!(nav.telemetry_path(), fixture.0.as_path());
        assert_ne!(nav.telemetry_path(), nav.current_path.as_path());
        assert!(!Opening::poll_or_cancel(&mut opening, &mut nav, false));
    }

    #[test]
    fn opening_owner_discards_overlay_and_stale_window_results() {
        let fixture = FileFixture::new("opening-owner-cancel");
        let origin = fixture.0.join("origin.org");
        std::fs::write(&origin, "* Origin\n").unwrap();
        let size = ScreenSize {
            width: 54,
            height: 30,
        };

        let mut overlay_nav = Navigation::new(
            App::new("* Origin\n", &origin, 54, 30),
            None,
            false,
            origin.clone(),
        );
        let mut overlay_opening = Some(
            Opening::start(
                &overlay_nav,
                &crate::mode::DIRECTORY_MODE,
                fixture.0.clone(),
                size,
            )
            .unwrap(),
        );
        assert!(!Opening::poll_or_cancel(
            &mut overlay_opening,
            &mut overlay_nav,
            true,
        ));
        assert!(overlay_opening.is_none());
        assert_eq!(overlay_nav.current_path, origin);

        let mut stale_nav =
            Navigation::new(App::new("* Origin\n", &origin, 54, 30), None, false, origin);
        let mut stale_opening = Some(
            Opening::start(
                &stale_nav,
                &crate::mode::DIRECTORY_MODE,
                fixture.0.clone(),
                size,
            )
            .unwrap(),
        );
        let replacement = fixture.0.join("replacement.org");
        let text = "* Replacement\n";
        std::fs::write(&replacement, text).unwrap();
        let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, text, &replacement);
        let buffer = Buffer::Document(Box::new(DocumentBuffer::new(
            App::from_document(&document, &replacement, size.width, size.height),
            document,
        )));
        assert!(stale_nav.switch_buffer((replacement.clone(), None), buffer, Leave::BACK,));
        assert!(!Opening::poll_or_cancel(
            &mut stale_opening,
            &mut stale_nav,
            false,
        ));
        assert!(stale_opening.is_none());
        assert_eq!(stale_nav.current_path, replacement);
        assert!(stale_nav.app.entries.is_none());
    }

    #[test]
    fn accepting_file_with_zero_area_preview_completes_at_window_size() {
        let fixture = FileFixture::new("tiny-accept");
        let mut entries = fixture.entries();
        entries.size = (54, 1);
        entries.query = "chosen".to_owned();
        entries.schedule();
        entries.command(Command::MenuAccept, key(KeyCode::Enter));
        assert!(!entries.take_pending_accept());
        settle(&mut entries);
        assert!(entries.take_pending_accept());
        assert!(entries.preview.ready_for(&fixture.target()));
        entries.command(Command::MenuAccept, key(KeyCode::Enter));
        let (key, _provider) = entries
            .take_accept(54, 30)
            .expect("zero-area preview must remain openable");
        assert_eq!(key.0, fixture.0.join("chosen.org"));
        assert!(!entries.accepting);
    }

    #[test]
    fn prepared_app_resize_retains_entry_query_selection_and_preview() {
        let fixture = FileFixture::new("stage-resize");
        let mode = &crate::mode::DIRECTORY_MODE;
        let path = fixture.0.join("*directory*.org");
        let document = OutlineDocument::from_projection(
            mode,
            Projection::plain(Cow::Owned("Directory\n".to_owned())),
        )
        .unwrap();
        let mut app = App::from_document(&document, &path, 120, 30);
        let mut entries = fixture.entries();
        entries.fit(app.frame_layout());
        entries.query = "chosen".to_owned();
        entries.schedule();
        settle(&mut entries);
        app.entries = Some(entries);
        for width in [54, 120] {
            let document = app.buffer.prepared_document().clone();
            let stage_path = path.clone();
            let stage = WorkerJob::spawn("entry-resize-test", move |permit| {
                permit.check()?;
                Ok(App::from_document(&document, &stage_path, width, 30))
            })
            .wait_result()
            .unwrap();
            app.adopt_stage(stage);
            let layout = app.frame_layout();
            let entries = app
                .entries
                .as_mut()
                .expect("same-preparation adoption retains entry controller");
            assert_eq!(entries.query, "chosen");
            assert_eq!(
                entries.selected_target().unwrap().0,
                fixture.0.join("chosen.org")
            );
            settle(entries);
            assert!(entries.preview.ready_for(&fixture.target()));
            assert_eq!(
                entries.preview_rect,
                ResponsivePolicy::entry_preview(
                    layout.rects.body,
                    EntryPreviewPlacement::Responsive
                )
                .preview
            );
        }
        let unrelated = App::new("Different contents\n", &path, 54, 30);
        app.adopt_stage(unrelated);
        assert!(
            app.entries.is_none(),
            "replacement preparation must not inherit stale entry facts"
        );
    }

    #[test]
    fn rerooting_preserves_the_file_return_target() {
        let fixture = FileFixture::new("reroot-exit");
        let start = fixture.0.join("start.org");
        std::fs::write(&start, "* Start\n").unwrap();
        let child = fixture.0.join("child");
        std::fs::create_dir_all(&child).unwrap();
        for width in [120, 54] {
            let mut nav = Navigation::new(
                App::new("* Start\n", &start, width, 30),
                None,
                false,
                start.clone(),
            );
            let mut departed = None;
            for root in [fixture.0.clone(), child.clone()] {
                let opening = Opening::start(
                    &nav,
                    &crate::mode::DIRECTORY_MODE,
                    root,
                    ScreenSize { width, height: 30 },
                )
                .unwrap();
                let due = Instant::now() + Duration::from_secs(3);
                while opening.poll(&mut nav).is_none() {
                    assert!(Instant::now() < due);
                    std::thread::sleep(Duration::from_millis(1));
                }
                if let Some(previous) = departed.take() {
                    assert!(nav.store.resource_snapshot(previous).is_none());
                }
                departed = Some(
                    nav.displayed_identity
                        .as_ref()
                        .unwrap()
                        .runtime()
                        .unwrap()
                        .buffer,
                );
                assert!(!nav.buffer_paths().contains(&nav.current_path));
            }
            assert!(nav.app.entries.is_some());
            let visit = nav.bury_buffer(width, 30).unwrap();
            nav.finish_visit_for_test(visit, width, 30);
            assert_eq!(nav.current_path, start);
            assert!(nav.app.entries.is_none());
            assert!(nav.store.resource_snapshot(departed.unwrap()).is_none());
        }
    }

    #[test]
    fn directory_reroot_consumes_idle_parent_and_child_preparations() {
        for target_child in [false, true] {
            let fixture = FileFixture::new("speculative-reroot");
            let root = fixture.0.join("nested");
            let child = root.join("child");
            std::fs::create_dir_all(&child).unwrap();
            std::fs::write(child.join("member.org"), "* Member\n").unwrap();
            let size = ScreenSize {
                width: 100,
                height: 30,
            };
            let mut nav = directory_navigation(&root, size);
            let entries = nav.app.entries.as_mut().unwrap();
            settle(entries);
            let index = entries
                .selectable
                .iter()
                .position(|row| {
                    entries.projection.rows[*row]
                        .target
                        .as_ref()
                        .is_some_and(|(path, _)| path == &child)
                })
                .unwrap();
            entries.select_index(index);
            settle(entries);
            nav.after_entry_present(size);
            assert!(nav.entry_prefetch.has_ticket_for_test());
            nav.entry_prefetch.wait_ready_for_test();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..128 {
                    nav.after_entry_present(size);
                }
            });
            assert_eq!(
                allocations, 0,
                "unchanged directory admission must not allocate"
            );
            let target = if target_child {
                child
            } else {
                fixture.0.clone()
            };
            let snapshot = nav.entry_prefetch.snapshot_for_test(&target);
            let opening = Opening::reroot(
                &mut nav,
                &crate::mode::DIRECTORY_MODE,
                target.clone(),
                None,
                size,
            )
            .unwrap();
            assert!(!nav.entry_prefetch.has_ticket_for_test());
            let due = Instant::now() + Duration::from_secs(3);
            while opening.poll(&mut nav).is_none() {
                assert!(Instant::now() < due);
                std::thread::sleep(Duration::from_millis(1));
            }
            let entries = nav.app.entries.as_ref().unwrap();
            assert_eq!(entries.root(), target);
            assert!(entries.query.is_empty());
            assert!(
                Arc::ptr_eq(&snapshot, &entries.snapshot),
                "fresh identical facts reuse prepared rows"
            );
        }
    }

    #[test]
    fn project_opening_retains_root_endpoints_across_pending_toggle_and_enter_reroot() {
        let fixture = FileFixture::new("project-root-policy");
        std::fs::create_dir(fixture.0.join(".git")).unwrap();
        let invocation = fixture.0.join("nested");
        let child = invocation.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let start = invocation.join("start.org");
        std::fs::write(&start, "* Start\n").unwrap();
        std::fs::write(child.join("chosen.org"), "* Chosen\n").unwrap();
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut nav = Navigation::new(
            App::new("* Start\n", &start, size.width, size.height),
            None,
            false,
            start.clone(),
        );

        let opening = Opening::start_project(&mut nav, &crate::mode::DIRECTORY_MODE, size).unwrap();
        let due = Instant::now() + Duration::from_secs(3);
        while opening.poll(&mut nav).is_none() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        let entries = nav.app.entries.as_ref().unwrap();
        let policy = entries.root_policy().unwrap().clone();
        assert_eq!(entries.root(), fixture.0);
        assert_eq!(policy.invocation_directory, invocation);
        assert_eq!(policy.project_root.as_deref(), Some(fixture.0.as_path()));

        let entries = nav.app.entries.as_mut().unwrap();
        entries.query = "child".to_owned();
        entries.schedule();
        assert!(matches!(
            entries.command(Command::MenuAccept, key(KeyCode::Enter)),
            Action::Handled
        ));
        assert!(entries.pending_accept);
        assert!(matches!(
            entries.command(Command::EntryToggleRoot, key(KeyCode::Char('.'))),
            Action::ToggleRoot
        ));
        entries.cancel_accept();
        assert!(!entries.pending_accept);

        // A second toggle while the first root scan is pending starts from
        // that request, so it returns to the project's root endpoint.
        let first = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            invocation.clone(),
            Some(policy.clone()),
            size,
        )
        .unwrap();
        assert_eq!(first.requested_toggle_root(), Some(Ok(fixture.0.clone())));
        let second = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            fixture.0.clone(),
            Some(policy.clone()),
            size,
        )
        .unwrap();
        drop(first);
        let due = Instant::now() + Duration::from_secs(3);
        while second.poll(&mut nav).is_none() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(nav.app.entries.as_ref().unwrap().root(), fixture.0);

        let entries = nav.app.entries.as_mut().unwrap();
        let child_index = entries
            .selectable
            .iter()
            .position(|row| {
                entries.projection.rows[*row]
                    .target
                    .as_ref()
                    .is_some_and(|target| target.0 == child)
            })
            .expect("child directory row");
        entries.select_index(child_index);
        settle(entries);
        assert!(matches!(
            entries.command(Command::MenuAccept, key(KeyCode::Enter)),
            Action::EnterDirectory(ref path) if path == &child
        ));
        let opening = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            child.clone(),
            Some(policy.clone()),
            size,
        )
        .unwrap();
        let due = Instant::now() + Duration::from_secs(3);
        while opening.poll(&mut nav).is_none() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        let entries = nav.app.entries.as_ref().unwrap();
        assert_eq!(entries.root_policy(), Some(&policy));
        assert_eq!(
            policy.toggle_target(entries.root()),
            Ok(invocation.as_path())
        );

        let opening = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            invocation.clone(),
            Some(policy.clone()),
            size,
        )
        .unwrap();
        let due = Instant::now() + Duration::from_secs(3);
        while opening.poll(&mut nav).is_none() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        let entries = nav.app.entries.as_ref().unwrap();
        assert_eq!(
            policy.toggle_target(entries.root()),
            Ok(fixture.0.as_path())
        );
    }

    const DIRECTORY_TEST_SIZE: ScreenSize = ScreenSize {
        width: 120,
        height: 30,
    };

    fn directory_navigation(root: &Path, size: ScreenSize) -> Navigation {
        let start = root.join("start.org");
        std::fs::write(&start, "* Start\n").unwrap();
        let mut nav = Navigation::new(
            App::new("* Start\n", &start, size.width, size.height),
            None,
            false,
            start,
        );
        let opening =
            Opening::start(&nav, &crate::mode::DIRECTORY_MODE, root.to_owned(), size).unwrap();
        let due = Instant::now() + Duration::from_secs(3);
        while opening.poll(&mut nav).is_none() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        nav
    }

    #[test]
    fn initial_focus_lookup_has_no_per_row_allocations() {
        let initial = PathBuf::from("/initial");
        let mut projection = EntryProjection {
            keyboard_start_row: 1,
            match_face: crate::tui::faces::SEARCH_MATCH,
            rows: (0..4096)
                .map(|index| EntryRow {
                    candidate: None,
                    text: String::new(),
                    highlights: Vec::new(),
                    level: 0,
                    matched: false,
                    target: Some((
                        if index == 4095 {
                            initial.clone()
                        } else {
                            "/other".into()
                        },
                        true,
                    )),
                    location: None,
                    gutter: TreeGutter::default(),
                })
                .collect(),
            matched: 0,
            partial: false,
            overflow: false,
            selected: None,
        };
        let (_, allocations) = count_allocations(|| projection.prefer_initial(initial));
        assert_eq!(allocations, 0);
        assert_eq!(projection.selected.as_deref(), Some(Path::new("/initial")));
    }

    #[test]
    fn zoom_return_preserves_live_query_cursor_and_initial_focus() {
        use super::super::navigation::Navigation;

        fn open(mut opening: Opening, nav: &mut Navigation) {
            opening.job.wait_ready();
            assert!(opening.poll(nav).is_some());
        }
        for nested_origin in [false, true] {
            let fixture = FileFixture::new("root-return-query");
            std::fs::create_dir(fixture.0.join(".git")).unwrap();
            let child = fixture.0.join("nested/child");
            std::fs::create_dir_all(&child).unwrap();
            std::fs::write(child.join("inside.rs"), "inside\n").unwrap();
            let start = if nested_origin {
                fixture.0.join("nested/start.org")
            } else {
                fixture.0.join("start.org")
            };
            std::fs::write(&start, "* Start\n").unwrap();
            let size = ScreenSize {
                width: 100,
                height: 30,
            };
            let mut nav = Navigation::new(
                App::new("* Start\n", &start, size.width, size.height),
                None,
                false,
                start,
            );
            let opening =
                Opening::start_project(&mut nav, &crate::mode::DIRECTORY_MODE, size).unwrap();
            open(opening, &mut nav);
            let policy = nav.app.entries.as_ref().unwrap().root_policy().cloned();
            let entered = Opening::enter_directory(
                &mut nav,
                &crate::mode::DIRECTORY_MODE,
                child.clone(),
                policy,
                size,
            )
            .unwrap();
            assert_eq!(entered.requested_toggle_root(), Some(Ok(fixture.0.clone())));
            open(entered, &mut nav);
            assert!(nav.app.entries.as_ref().unwrap().root_zoomed);
            assert!(nav.app.entries.as_ref().unwrap().attached().root_zoomed);
            let policy = nav.app.entries.as_ref().unwrap().root_policy().cloned();
            let parent = Opening::reroot(
                &mut nav,
                &crate::mode::DIRECTORY_MODE,
                child.parent().unwrap().to_owned(),
                policy,
                size,
            )
            .unwrap();
            assert!(parent.root_zoomed);
            open(parent, &mut nav);
            assert!(nav.app.entries.as_ref().unwrap().root_zoomed);
            let entries = nav.app.entries.as_mut().unwrap();
            entries.query = "missing".into();
            entries.input_cursor = 3;
            entries.schedule();
            let returned = Opening::toggle_root(&mut nav, None, size).unwrap().unwrap();
            // Edits arriving before publication belong to the same window.
            let entries = nav.app.entries.as_mut().unwrap();
            entries.query = "missing-new".into();
            entries.input_cursor = 5;
            entries.schedule();
            open(returned, &mut nav);
            let entries = nav.app.entries.as_mut().unwrap();
            while entries.waiting() {
                if let Some(job) = entries.buffer.current.lock().unwrap().discovery.as_mut() {
                    job.wait_ready();
                }
                if let Some(job) = entries.query_job.as_mut() {
                    job.wait_ready();
                }
                if let Some(job) = entries.job.as_mut() {
                    job.wait_ready();
                }
                entries.poll();
            }
            assert_eq!(entries.root(), fixture.0);
            assert_eq!(entries.query, "missing-new");
            assert_eq!(entries.input_cursor, 5);
            assert!(!entries.root_zoomed);
            assert_eq!(entries.selected_target(), Some(&(fixture.0.clone(), true)));
            assert_eq!(entries.tree.top, 0);
            assert!(entries.preview_selection().is_none());
            assert!(entries.attached().keep_initial_focus);
            // A fresh edit revokes the explicit root preference.
            entries.command(Command::InputSelfInsert, key(KeyCode::Char('x')));
            assert!(!entries.keep_initial_focus);
        }
    }

    #[test]
    fn collection_belongs_to_window_and_survives_entry_reroot() {
        use super::super::window::{FrameId, WindowId};
        let fixture = FileFixture::new("collection-window-owner");
        let mut nav = directory_navigation(&fixture.0, DIRECTORY_TEST_SIZE);
        nav.app.entries.as_mut().unwrap().dirty |= ENTRY_COLLECTION;
        nav.toggle_selection();
        let candidate = crate::directory::candidate_for(
            fixture.0.join("chosen.org"),
            None,
            "chosen".to_owned(),
        );
        nav.primary
            .selection_session
            .as_mut()
            .unwrap()
            .collect(candidate)
            .unwrap();
        let session = nav.primary.selection_session.as_ref().unwrap().id();
        let peer = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(peer, 54, 20).unwrap();
        assert!(nav.select_parked(peer));
        assert!(nav.primary.selection_session.is_none());
        nav.app.entries.as_mut().unwrap().dirty |= ENTRY_COLLECTION;
        nav.toggle_selection();
        assert_ne!(
            nav.primary.selection_session.as_ref().unwrap().id(),
            session
        );
        assert!(nav
            .primary
            .selection_session
            .as_ref()
            .unwrap()
            .members()
            .is_empty());
        assert!(nav.select_parked(WindowRef::PRIMARY));
        assert_eq!(
            nav.primary.selection_session.as_ref().unwrap().id(),
            session
        );
        std::fs::create_dir_all(fixture.0.join("child")).unwrap();
        let opening = Opening::reroot(
            &mut nav,
            &crate::mode::DIRECTORY_MODE,
            fixture.0.join("child"),
            None,
            ScreenSize {
                width: 120,
                height: 30,
            },
        )
        .unwrap();
        poll_opening(&mut nav, opening);
        assert_eq!(
            nav.primary
                .selection_session
                .as_ref()
                .unwrap()
                .members()
                .len(),
            1
        );
        assert_eq!(
            nav.primary.selection_session.as_ref().unwrap().id(),
            session
        );
        let visit = nav.bury_buffer(120, 30).unwrap();
        nav.finish_visit_for_test(visit, 120, 30);
        assert!(nav.primary.selection_session.is_none());
    }

    #[test]
    fn attached_directory_keeps_its_provider_until_last_window_closes() {
        use super::super::window::{FrameId, WindowId, WindowRef};
        let fixture = FileFixture::new("directory-peer-lifetime");
        let mut nav = directory_navigation(&fixture.0, DIRECTORY_TEST_SIZE);
        let directory = nav.key();
        let runtime = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
        let peer = WindowRef {
            frame: FrameId(0),
            window: WindowId::new(1, 0),
        };
        assert!(nav.split_window(peer, 60, 30));
        {
            let entries = nav.parked_entry_window(peer).unwrap().2;
            entries.query = "peer-only".to_owned();
            entries.schedule();
        }
        nav.app.entries.as_mut().unwrap().query = "selected-only".to_owned();
        // Reopening the same root has the same ResourceKey but a fresh
        // provider. The peer still owns its original live interpretation.
        let opening = Opening::start(
            &nav,
            &crate::mode::DIRECTORY_MODE,
            fixture.0.clone(),
            ScreenSize {
                width: 120,
                height: 30,
            },
        )
        .unwrap();
        let due = Instant::now() + Duration::from_secs(3);
        while opening.poll(&mut nav).is_none() {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(nav.key(), directory);
        let reopened = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
        assert_ne!(reopened.buffer, runtime.buffer);
        assert!(nav.store.validate(runtime).is_ok());
        assert_eq!(nav.parked_entry_window(peer).unwrap().2.query, "peer-only");

        let visit = nav.bury_buffer(120, 30).unwrap();
        nav.finish_visit_for_test(visit, 120, 30);
        assert_eq!(nav.current_path, fixture.0.join("start.org"));
        assert!(!nav.buffer_paths().contains(&directory.0));
        assert!(nav.store.validate(reopened).is_err());
        assert!(nav.store.resource_snapshot(reopened.buffer).is_none());
        assert!(nav.store.validate(runtime).is_ok());
        assert_eq!(nav.parked_entry_window(peer).unwrap().2.query, "peer-only");
        assert!(nav.select_parked(peer));
        assert_eq!(nav.key(), directory);
        assert_eq!(
            nav.displayed_identity.as_ref().unwrap().runtime(),
            Some(runtime)
        );
        assert_eq!(nav.app.entries.as_ref().unwrap().query, "peer-only");
        assert!(nav.select_parked(WindowRef::PRIMARY));
        assert!(nav.delete_parked(peer, false));
        // Observe disposal before a registry query can reconcile stale leases.
        assert!(nav.store.resource_snapshot(runtime.buffer).is_none());
        assert!(nav.store.validate(runtime).is_err());
        assert!(nav.store.canonical(&directory.into()).is_none());
        assert_eq!(nav.current_path, fixture.0.join("start.org"));
    }

    #[test]
    fn overlay_cancel_preserves_directory_and_failed_replacement_keeps_it_live() {
        use super::super::navigation::{Buffer, DocumentBuffer};
        let fixture = FileFixture::new("directory-overlay-lifetime");
        let mut nav = directory_navigation(&fixture.0, DIRECTORY_TEST_SIZE);
        let directory = nav.key();
        let runtime = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
        nav.app.entries.as_mut().unwrap().query = "kept-query".to_owned();
        let mut preview =
            super::super::preview::Preview::new(PreviewOptions::FIND_FILE, directory.clone());
        preview.select(fixture.target(), &mut nav);
        preview.settle(&mut nav);
        assert!(preview.shows(&fixture.target()));
        assert_eq!(
            nav.visible_file_resource().unwrap().backing_path.as_ref(),
            Some(&fixture.0.join("chosen.org"))
        );
        assert!(nav.app.source.contains("Preview body"));
        assert_eq!(nav.current_path, directory.0);
        preview.restore(&mut nav);
        assert_eq!(nav.key(), directory);
        assert_eq!(nav.app.entries.as_ref().unwrap().query, "kept-query");
        assert_eq!(
            nav.displayed_identity.as_ref().unwrap().runtime(),
            Some(runtime)
        );
        assert!(nav.store.validate(runtime).is_ok());

        let next_key = (fixture.0.join("dead.org"), None);
        let document =
            OutlineDocument::from_source(&crate::mode::ORG_MODE, "* Dead\n", &next_key.0);
        let app = App::from_document(&document, &next_key.0, 120, 30);
        let prepared = nav.admit_provider(super::super::buffer_store::Provider::provisional(
            next_key.clone().into(),
            Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
        ));
        let dead = prepared.runtime().unwrap();
        nav.store.kill(dead.buffer).unwrap();
        nav.switch_buffer(next_key, prepared, Leave::FORWARD);
        assert_eq!(nav.key(), directory);
        assert_eq!(nav.app.entries.as_ref().unwrap().query, "kept-query");
        assert!(nav.store.validate(runtime).is_ok());
    }

    #[test]
    fn opening_file_then_quit_returns_directly_to_origin() {
        let fixture = FileFixture::new("return-directory");
        let start = fixture.0.join("start.org");
        std::fs::write(&start, "* Start\n").unwrap();
        let mut nav = Navigation::new(
            App::new("* Start\n", &start, 120, 30),
            None,
            false,
            start.clone(),
        );
        let opening = Opening::start(
            &nav,
            &crate::mode::DIRECTORY_MODE,
            fixture.0.clone(),
            ScreenSize {
                width: 120,
                height: 30,
            },
        )
        .unwrap();
        let due = Instant::now() + Duration::from_secs(3);
        while opening.poll(&mut nav).is_none() {
            assert!(Instant::now() < due, "directory opening did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
        let directory_key = nav.key();
        assert!(nav.is_virtual());
        assert!(!directory_key.0.exists());
        let layout = nav.app.frame_layout();
        let entries = nav.app.entries.as_mut().unwrap();
        entries.query = "chosen".to_owned();
        entries.schedule();
        settle(entries);
        entries.fit(layout);
        settle(entries);
        entries.command(Command::MenuAccept, key(KeyCode::Enter));
        let (key, provider) = entries.take_accept(120, 30).unwrap();
        nav.switch_buffer(key, provider, Leave::FORWARD);
        assert_eq!(nav.current_path, fixture.0.join("chosen.org"));
        assert!(!nav.is_virtual());
        assert!(!nav.buffer_paths().contains(&directory_key.0));
        assert!(nav.store.canonical(&directory_key.clone().into()).is_none());
        let visit = nav.bury_buffer(120, 30).unwrap();
        nav.finish_visit_for_test(visit, 120, 30);
        assert_eq!(nav.current_path, start);
        assert!(nav.app.entries.is_none());
    }

    #[test]
    fn a_selected_directory_previews_contents_and_enter_reroots() {
        let fixture = FileFixture::new("directory-preview");
        let directory = fixture.0.join("folder");
        std::fs::create_dir_all(directory.join("deep")).unwrap();
        std::fs::write(directory.join("child.rs"), "fn child() {}\n").unwrap();
        std::fs::write(directory.join("deep/nested.org"), "* Nested\n").unwrap();
        for width in [100, 54] {
            let mut entries = fixture.entries();
            let layout =
                FrameLayout::single(ScreenSize { width, height: 30 }, PanelRequest::default(), 1);
            entries.fit(layout);
            entries.query = "folder".to_owned();
            entries.schedule();
            settle(&mut entries);
            entries.fit(layout);
            settle(&mut entries);
            assert_eq!(
                entries.selected_target().unwrap(),
                &(directory.clone(), true)
            );
            let target = entries.preview_target().unwrap();
            assert!(target.preparation.is_some());
            assert!(entries.preview.ready_for(&target));
            assert!(
                matches!(entries.command(Command::MenuAccept,key(KeyCode::Enter)), Action::EnterDirectory(path) if path==directory)
            );
            let mut canvas = Canvas::new(width, 30);
            entries
                .preview
                .draw_in(
                    &mut canvas,
                    FrameLayout::in_rect(
                        layout.frame,
                        layout.window,
                        entries.preview_rect,
                        PanelRequest::default(),
                        0,
                    ),
                )
                .unwrap();
            let preview_rows: String = (0..30).map(|row| canvas.row_text(row)).collect();
            assert!(preview_rows.contains("child.rs"));
            assert!(preview_rows.contains("deep/"));
            assert!(!preview_rows.contains("Search:"));
            entries.query = "chosen".to_owned();
            entries.schedule();
            settle(&mut entries);
            assert!(entries.preview.ready_for(&fixture.target()));
        }
    }

    #[test]
    fn directory_preview_motion_uses_shared_tree_rows_and_restores_checkpoint() {
        use super::super::preview_point::PreviewCheckpoint;
        let fixture = FileFixture::new("directory-preview-motion");
        for file in 0..80 {
            std::fs::write(
                fixture.0.join(format!("entry{file:02}.rs")),
                "fn entry() {}\n",
            )
            .unwrap();
        }
        let (key, mut buffer) = prepare_entry_provider(
            &crate::directory::DirectorySource,
            &crate::mode::DIRECTORY_MODE,
            &fixture.0,
            EntryPolicy::default(),
            EntryProviderOptions {
                presentation: EntryPresentation::Preview,

                ..EntryProviderOptions::default()
            },
            ScreenSize {
                width: 54,
                height: 14,
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let checkpoint = buffer.view_mut().preview_checkpoint(&key);
        let PreviewCheckpoint::Viewport(original) = checkpoint else {
            panic!("generated tree must retain its viewport independently of source marks");
        };
        assert!(original.end > original.height);
        let selected = buffer.entry_window().unwrap().selected;
        for _ in 0..4 {
            buffer.view_mut().scroll_preview(1);
        }
        let moved = buffer.entry_window().unwrap().preview_rows();
        assert_eq!(moved.top, original.top + 4);
        assert_eq!(buffer.entry_window().unwrap().selected, selected);
        buffer
            .view_mut()
            .restore_preview_checkpoint(&PreviewCheckpoint::Viewport(original));
        assert_eq!(buffer.entry_window().unwrap().preview_rows(), original);
    }

    #[test]
    fn prepared_provider_geometry_matches_its_attached_entry_chrome() {
        let fixture = FileFixture::new("prepared-provider-geometry");
        struct ProbeSource(Arc<Mutex<Vec<(usize, usize)>>>);
        struct ProbeSnapshot {
            inner: Arc<dyn EntrySnapshot>,
            bounds: Arc<Mutex<Vec<(usize, usize)>>>,
        }
        struct ProbeQuery {
            inner: Arc<dyn EntryQuery>,
            bounds: Arc<Mutex<Vec<(usize, usize)>>>,
        }
        impl EntrySource for ProbeSource {
            fn load(
                &self,
                root: &Path,
                policy: EntryPolicy,
                permit: &WorkerPermit,
            ) -> Result<Arc<dyn EntrySnapshot>, String> {
                Ok(Arc::new(ProbeSnapshot {
                    inner: crate::directory::DirectorySource.load(root, policy, permit)?,
                    bounds: self.0.clone(),
                }))
            }
            fn load_preview(
                &self,
                root: &Path,
                policy: EntryPolicy,
                rows: usize,
                permit: &WorkerPermit,
            ) -> Result<Arc<dyn EntrySnapshot>, String> {
                Ok(Arc::new(ProbeSnapshot {
                    inner: crate::directory::DirectorySource
                        .load_preview(root, policy, rows, permit)?,
                    bounds: self.0.clone(),
                }))
            }
        }
        impl EntrySnapshot for ProbeSnapshot {
            fn root(&self) -> &Path {
                self.inner.root()
            }
            fn prepare(
                &self,
                query: &str,
                budget: usize,
                selected: Option<&Path>,
                permit: &WorkerPermit,
            ) -> Result<EntryProjection, String> {
                self.inner.prepare(query, budget, selected, permit)
            }
            fn prepare_query(
                self: Arc<Self>,
                query: &str,
                options: EntrySearchOptions,
                permit: &WorkerPermit,
            ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
                let inner = self
                    .inner
                    .clone()
                    .prepare_query(query, options, permit)?
                    .unwrap();
                Ok(Some(Arc::new(ProbeQuery {
                    inner,
                    bounds: self.bounds.clone(),
                })))
            }
        }
        impl EntryQuery for ProbeQuery {
            fn project(
                &self,
                rows: usize,
                columns: usize,
                selected: Option<&Path>,
                permit: &WorkerPermit,
            ) -> Result<EntryProjection, String> {
                self.bounds.lock().unwrap().push((columns, rows));
                self.inner.project(rows, columns, selected, permit)
            }
        }
        let bounds = Arc::new(Mutex::new(Vec::new()));
        let source = Box::leak(Box::new(ProbeSource(bounds.clone())));
        for (width, height, rows) in [(100, 30, 4), (54, 30, 3), (12, 3, 1)] {
            bounds.lock().unwrap().clear();
            let root = fixture.0.clone();
            let picker = super::super::buffer::PickerRows {
                rows,
                contents_only: true,
                current_line: false,
            };
            let target = Target {
                key: (source.buffer_path(&root), None),
                landing: Landing::Start,
                text: None,
                search: None,
                preparation: Some(Arc::new(EntryPreparation {
                    source,
                    mode: &crate::mode::DIRECTORY_MODE,
                    root,
                    policy: EntryPolicy::default(),
                    revision: 0,
                })),
            };
            let mut buffer = super::super::preview::candidate_for_test(Request {
                target,
                width,
                height,
                picker,
            });
            let Buffer::Document(document) = buffer.payload_mut() else {
                panic!("entry provider")
            };
            let layout = document.app.frame_layout();
            let entries = document.app.entries.as_mut().unwrap();
            let body = entries.allocations(layout).entries;
            assert_eq!(
                bounds.lock().unwrap().as_slice(),
                &[(body.width, body.height.max(1))]
            );
            assert!(entries.query_job.is_none() && entries.job.is_none());
            let (_, allocations) = count_allocations(|| entries.fit(layout));
            assert_eq!(allocations, 0);
            assert!(entries.query_job.is_none() && entries.job.is_none());
            let mut actual = Canvas::new(width, height);
            entries.draw(&mut actual, layout).unwrap();
            let target = entries.selected_target().cloned();
            let row_targets: Vec<_> = entries
                .projection
                .rows
                .iter()
                .map(|row| (row.text.clone(), row.target.clone()))
                .collect();

            // Refit the same directory from its ordinary carrier to establish
            // the independently applied final-layout oracle.
            let (_, mut oracle) = prepare_entry_provider(
                &crate::directory::DirectorySource,
                &crate::mode::DIRECTORY_MODE,
                &fixture.0,
                EntryPolicy::default(),
                EntryProviderOptions {
                    presentation: EntryPresentation::Preview,
                    ..EntryProviderOptions::default()
                },
                ScreenSize { width, height },
                &WorkerPermit::for_test(),
            )
            .unwrap();
            let Buffer::Document(document) = &mut oracle else {
                panic!("entry provider")
            };
            super::super::buffer::PickerPanel::set_picker(&mut document.app, Some(picker));
            let oracle_layout = document.app.frame_layout();
            let oracle_entries = document.app.entries.as_mut().unwrap();
            oracle_entries.fit(oracle_layout);
            settle(oracle_entries);
            let mut expected = Canvas::new(width, height);
            oracle_entries.draw(&mut expected, oracle_layout).unwrap();
            assert_eq!(target, oracle_entries.selected_target().cloned());
            assert_eq!(
                row_targets,
                oracle_entries
                    .projection
                    .rows
                    .iter()
                    .map(|row| (row.text.clone(), row.target.clone()))
                    .collect::<Vec<_>>()
            );
            for row in 0..height {
                assert_eq!(actual.row_text(row), expected.row_text(row));
            }
        }
        for width in [100, 54] {
            for presentation in [EntryPresentation::Navigation, EntryPresentation::Preview] {
                let host = WindowRef {
                    frame: super::super::window::FrameId(3),
                    window: super::super::window::WindowId::new(2, 4),
                };
                let (_, mut buffer) = prepare_entry_provider(
                    &crate::directory::DirectorySource,
                    &crate::mode::DIRECTORY_MODE,
                    &fixture.0,
                    EntryPolicy::default(),
                    EntryProviderOptions {
                        host: Some(host),
                        presentation,
                        ..EntryProviderOptions::default()
                    },
                    ScreenSize { width, height: 30 },
                    &WorkerPermit::for_test(),
                )
                .unwrap();
                let Buffer::Document(document) = &mut buffer else {
                    panic!("entry provider")
                };
                let layout = document.app.frame_layout();
                assert_eq!(layout.frame, host.frame);
                assert_eq!(layout.window, host.window);
                let entries = document.app.entries.as_mut().unwrap();
                let pair = entries.allocations(layout);
                let fitted = entries.fitted_layout.unwrap();
                assert_eq!(fitted.rects.header, layout.rects.header);
                assert_eq!(fitted.rects.body, layout.rects.body);
                assert_eq!(entries.size, (pair.entries.width, pair.entries.height));
                assert_eq!(entries.preview_rect, pair.preview);
                if presentation == EntryPresentation::Navigation {
                    assert_eq!(
                        entries.selected_target().unwrap(),
                        &(fixture.0.clone(), true)
                    );
                    assert_eq!(
                        pair.entries, layout.rects.body,
                        "initial root has no preview"
                    );
                }
                assert!(entries.query_job.is_none() && entries.job.is_none());
                let generation = entries.projection_generation;
                let facts = entries.query_facts.as_ref().unwrap().0.clone();
                entries.fit(layout);
                assert!(
                    entries.query_job.is_none() && entries.job.is_none(),
                    "first UI fit must reuse the worker-prepared geometry"
                );
                assert_eq!(entries.projection_generation, generation);
                assert!(Arc::ptr_eq(
                    &facts,
                    &entries.query_facts.as_ref().unwrap().0
                ));
            }
        }
    }

    #[test]
    fn a_directory_provider_reuses_the_tree_painter_and_holds_resized_projection() {
        let fixture = FileFixture::new("directory-provider");
        for file in 0..10 {
            std::fs::write(fixture.0.join(format!("entry{file}.rs")), "fn entry() {}\n").unwrap();
        }
        let (_, mut buffer) = prepare_entry_provider(
            &crate::directory::DirectorySource,
            &crate::mode::DIRECTORY_MODE,
            &fixture.0,
            EntryPolicy::default(),
            EntryProviderOptions {
                presentation: EntryPresentation::Preview,

                ..EntryProviderOptions::default()
            },
            ScreenSize {
                width: 80,
                height: 20,
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let Buffer::Document(document) = &mut buffer else {
            panic!("entry provider");
        };
        let entries = document.app.entries.as_ref().unwrap();
        assert!(entries.job.is_none());
        assert!(!entries.previewing);
        assert!(entries.preview.frame_layout().is_none());
        assert_eq!(
            entries.allocations(document.app.frame_layout()).entries,
            document.app.frame_layout().rects.body
        );
        buffer.fit_parked(32, 10);
        buffer.poll_background(std::time::Duration::ZERO);
        // A paused projection result cannot publish, even after unrelated carrier
        // reflow completed. Its existing window-owned job remains the only slot.
        let Buffer::Document(document) = &mut buffer else {
            unreachable!();
        };
        let entries = document.app.entries.as_mut().unwrap();
        entries.schedule();
        assert!(entries.holding_preview_frame());
        assert!(buffer.geometry_pending());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while buffer.geometry_pending() {
            buffer.poll_geometry(std::time::Duration::ZERO);
            buffer.poll_background(std::time::Duration::ZERO);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let Buffer::Document(document) = &buffer else {
            unreachable!();
        };
        let entries = document.app.entries.as_ref().unwrap();
        assert_eq!(
            entries.size,
            (
                document.app.frame_layout().rects.body.width,
                document.app.frame_layout().rects.body.height
            )
        );
        assert!(!entries.holding_preview_frame());
    }

    /// A directory preview scanned for one pane height loads again when its
    /// pane changes to a height its facts do not cover, holding its frame
    /// meanwhile, and then shows the rows a preview first loaded at that size
    /// shows.
    #[test]
    fn a_resized_directory_preview_loads_the_rows_it_shows_before_drawing() {
        // EntrySource is retained with a static lifetime by the real controller.
        // Keep this small test-local provider alive; each gate is taken and freed.
        struct ReloadGate {
            started: std::sync::mpsc::Sender<()>,
            release: std::sync::mpsc::Receiver<()>,
        }
        struct ReloadSource {
            gate: Mutex<Option<ReloadGate>>,
        }
        impl EntrySource for ReloadSource {
            fn load(
                &self,
                root: &Path,
                policy: EntryPolicy,
                permit: &WorkerPermit,
            ) -> Result<Arc<dyn EntrySnapshot>, String> {
                crate::directory::DirectorySource.load(root, policy, permit)
            }
            fn selection_metadata(&self) -> bool {
                crate::directory::DirectorySource.selection_metadata()
            }
            fn load_preview(
                &self,
                root: &Path,
                policy: EntryPolicy,
                rows: usize,
                permit: &WorkerPermit,
            ) -> Result<Arc<dyn EntrySnapshot>, String> {
                let snapshot =
                    crate::directory::DirectorySource.load_preview(root, policy, rows, permit)?;
                let gate = self.gate.lock().unwrap().take();
                if let Some(gate) = gate {
                    gate.started.send(()).map_err(|error| error.to_string())?;
                    gate.release.recv().map_err(|error| error.to_string())?;
                    permit.check()?;
                }
                Ok(snapshot)
            }
        }
        let source: &'static ReloadSource = Box::leak(Box::new(ReloadSource {
            gate: Mutex::new(None),
        }));
        let fixture = FileFixture::new("taller-directory-preview");
        for top in ["alpha", "beta", "gamma"] {
            // More rows than the tall pane shows, so no height covers all.
            for sub in 0..15 {
                let directory = fixture.0.join(top).join(format!("sub{sub}"));
                std::fs::create_dir_all(&directory).unwrap();
                std::fs::write(directory.join("leaf.rs"), "fn leaf() {}\n").unwrap();
                std::fs::write(directory.join("other.rs"), "fn other() {}\n").unwrap();
            }
        }
        let prepare = |source: &'static dyn EntrySource, height| {
            prepare_entry_provider(
                source,
                &crate::mode::DIRECTORY_MODE,
                &fixture.0,
                EntryPolicy::default(),
                EntryProviderOptions {
                    presentation: EntryPresentation::Preview,
                    ..EntryProviderOptions::default()
                },
                ScreenSize { width: 80, height },
                &WorkerPermit::for_test(),
            )
            .unwrap()
            .1
        };
        let rows = |buffer: &mut Buffer| -> Vec<String> {
            let entries = buffer.entry_window().unwrap();
            entries
                .projection
                .rows
                .iter()
                .map(|row| ov_text::strip_ansi(&row.text))
                .collect()
        };
        let settle = |buffer: &mut Buffer| {
            while buffer.geometry_pending() {
                let Buffer::Document(document) = buffer else {
                    unreachable!();
                };
                let mut waited = false;
                if let Some(stage) = document.stage_rx.as_mut() {
                    stage.wait_ready();
                    waited = true;
                }
                waited |= document.app.entries.as_mut().unwrap().wait_ready();
                assert!(waited, "pending geometry must have a publication to await");
                buffer.poll_geometry(Duration::ZERO);
                buffer.poll_background(Duration::ZERO);
            }
        };
        let mut tall = prepare(&crate::directory::DirectorySource, 40);
        let mut short = prepare(&crate::directory::DirectorySource, 6);
        assert_ne!(rows(&mut short), rows(&mut tall));
        for hold_across_poll in [true, false] {
            let mut buffer = prepare(source, 6);
            // The load height's slack covers the window chrome below it, so
            // the first projection needs no second load.
            let entries = buffer.entry_window().unwrap();
            assert!(entries.snapshot.covers_rows(entries.size.1));
            assert!(!entries.snapshot.covers_rows(40));
            for (height, expected) in [(40, &mut tall), (6, &mut short)] {
                let previous_rows = rows(&mut buffer);
                let (started, start) = std::sync::mpsc::channel();
                let (release, released) = std::sync::mpsc::channel();
                *source.gate.lock().unwrap() = Some(ReloadGate {
                    started,
                    release: released,
                });
                buffer.fit_parked(80, height);
                // Split fit from poll to force both legal completion orders.
                // The immediate order never polls an unpublished reload.
                let layout = buffer.frame_layout();
                buffer.entry_window().unwrap().fit(layout);
                start.recv().unwrap();
                if hold_across_poll {
                    buffer.poll_background(Duration::ZERO);
                    // Even a completed carrier reflow cannot release a frame
                    // whose replacement entry facts have not been published.
                    loop {
                        let Buffer::Document(document) = &mut buffer else {
                            unreachable!();
                        };
                        let Some(stage) = document.stage_rx.as_mut() else {
                            break;
                        };
                        stage.wait_ready();
                        buffer.poll_geometry(Duration::ZERO);
                    }
                    assert!(buffer.entry_window().unwrap().refresh.is_some());
                    assert!(buffer.geometry_pending());
                    assert!(buffer.entry_window().unwrap().holding_preview_frame());
                    assert_eq!(rows(&mut buffer), previous_rows);
                }
                release.send(()).unwrap();
                buffer
                    .entry_window()
                    .unwrap()
                    .refresh
                    .as_mut()
                    .unwrap()
                    .wait_ready();
                buffer.poll_background(Duration::ZERO);
                // The old pending-slot assertion is false in this controlled
                // order: poll can consume an already published reload.
                assert!(buffer.entry_window().unwrap().refresh.is_none());
                settle(&mut buffer);
                assert!(!buffer.geometry_pending());
                let entries = buffer.entry_window().unwrap();
                assert!(entries.snapshot.covers_rows(entries.size.1));
                assert!(entries.refresh.is_none());
                assert!(entries.query_job.is_none());
                assert!(entries.job.is_none());
                assert!(!entries.holding_preview_frame());
                assert_eq!(rows(&mut buffer), rows(expected));
            }
        }
    }

    #[test]
    fn pointer_selection_ignores_omissions_and_cancels_acceptance_for_real_rows() {
        let mut entries = window();
        settle(&mut entries);
        entries.projection.rows.push(EntryRow {
            candidate: None,
            matched: false,
            text: "… unlisted".to_owned(),
            highlights: Vec::new(),
            level: 1,
            target: None,
            location: None,
            gutter: TreeGutter::default(),
        });
        entries.tree.range_end = entries.projection.rows.len();
        let viewport = TreeViewport {
            body_start: 0,
            height: 30,
            width: 54,
        };
        let omission = entries.projection.rows.len() - 1;
        let before = (entries.tree.cursor, entries.selected);
        assert!(!entries.pointer_select(omission, viewport, std::time::Instant::now()));
        assert_eq!((entries.tree.cursor, entries.selected), before);
        entries.accepting = true;
        entries.pending_accept = true;
        let row = entries.selectable[0];
        assert!(entries.pointer_select(row, viewport, std::time::Instant::now()));
        assert!(!entries.accepting && !entries.pending_accept);
    }

    struct CountingSnapshot {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        projections: Arc<std::sync::atomic::AtomicUsize>,
        cancelled: Arc<std::sync::atomic::AtomicUsize>,
        release: Arc<std::sync::atomic::AtomicBool>,
        root: PathBuf,
    }
    impl EntrySnapshot for CountingSnapshot {
        fn root(&self) -> &Path {
            &self.root
        }
        fn prepare(
            &self,
            _: &str,
            _: usize,
            _: Option<&Path>,
            _: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            Err("query capability owns preparation".to_owned())
        }
        fn prepare_query(
            self: Arc<Self>,
            query: &str,
            _: EntrySearchOptions,
            permit: &WorkerPermit,
        ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
            use std::sync::atomic::Ordering;
            self.calls.fetch_add(1, Ordering::Relaxed);
            while matches!(query, "alpha" | "a") && !self.release.load(Ordering::Relaxed) {
                if let Err(error) = permit.check() {
                    self.cancelled.fetch_add(1, Ordering::Relaxed);
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(Some(Arc::new(CountingQuery {
                root: self.root.clone(),
                query: query.to_owned(),
                projections: self.projections.clone(),
            })))
        }
    }
    struct CountingQuery {
        root: PathBuf,
        query: String,
        projections: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl EntryQuery for CountingQuery {
        fn project(
            &self,
            budget: usize,
            _columns: usize,
            selected: Option<&Path>,
            permit: &WorkerPermit,
        ) -> Result<EntryProjection, String> {
            self.projections
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Snapshot {
                root: self.root.clone(),
                hidden: false,
            }
            .prepare(&self.query, budget, selected, permit)
        }
    }
    fn counting_window() -> (EntryWindow, Arc<CountingSnapshot>) {
        let snapshot = Arc::new(CountingSnapshot {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            projections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            cancelled: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            release: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            root: PathBuf::from("/counting-directory"),
        });
        let mut window = EntryWindow::new(&SOURCE, snapshot.clone(), EntryPolicy::default());
        window.query = "alpha".to_owned();
        window.size = (100, 20);
        window.schedule();
        let due = Instant::now() + Duration::from_secs(3);
        while snapshot.calls.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            assert!(Instant::now() < due);
            std::thread::sleep(Duration::from_millis(1));
        }
        (window, snapshot)
    }
    #[test]
    fn replacement_query_retires_old_facts_on_its_own_worker_even_when_cancelled() {
        struct ProbeQuery(std::sync::mpsc::Sender<(std::thread::ThreadId, String, bool)>);
        impl EntryQuery for ProbeQuery {
            fn project(
                &self,
                _: usize,
                _: usize,
                _: Option<&Path>,
                _: &WorkerPermit,
            ) -> Result<EntryProjection, String> {
                Err("superseded query must not project".into())
            }
        }
        impl Drop for ProbeQuery {
            fn drop(&mut self) {
                let thread = std::thread::current();
                let _ = self.0.send((
                    thread.id(),
                    crate::worker::current_thread_name().unwrap_or_default(),
                    WorkerPermit::current().is_some(),
                ));
            }
        }
        struct RecordingSnapshot {
            source: Snapshot,
            prepared: std::sync::mpsc::Sender<std::thread::ThreadId>,
        }
        impl EntrySnapshot for RecordingSnapshot {
            fn root(&self) -> &Path {
                self.source.root()
            }
            fn prepare(
                &self,
                query: &str,
                budget: usize,
                selected: Option<&Path>,
                permit: &WorkerPermit,
            ) -> Result<EntryProjection, String> {
                self.source.prepare(query, budget, selected, permit)
            }
            fn prepare_query(
                self: Arc<Self>,
                _: &str,
                _: EntrySearchOptions,
                _: &WorkerPermit,
            ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
                let _ = self.prepared.send(std::thread::current().id());
                Ok(None)
            }
        }
        for cancelled in [false, true] {
            let (retired, dropped) = std::sync::mpsc::channel();
            let (started, preparation) = std::sync::mpsc::channel();
            let mut window = EntryWindow::new(
                &SOURCE,
                Arc::new(RecordingSnapshot {
                    source: Snapshot {
                        root: PathBuf::from("/replacement-query-retirement"),
                        hidden: false,
                    },
                    prepared: started,
                }),
                EntryPolicy::default(),
            );
            window.presentation = EntryPresentation::Preview;
            window.size = (100, 20);
            window.query_facts = Some(OwnedQuery::new(Arc::new(ProbeQuery(retired))));
            window.query = "beta".to_owned();
            window.schedule();
            if cancelled {
                window.query_job = None;
            }
            let (thread, label, worker_owned) =
                dropped.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_ne!(thread, std::thread::current().id());
            assert!(worker_owned);
            assert_eq!(
                label,
                crate::worker::thread_name("entry-query"),
                "replacement uses its own worker, not a separate entry-retire thread"
            );
            if !cancelled {
                assert_eq!(
                    preparation.recv_timeout(Duration::from_secs(3)).unwrap(),
                    thread
                );
                settle(&mut window);
                assert_eq!(
                    window.selected_target().unwrap().0,
                    PathBuf::from("/replacement-query-retirement/beta")
                );
            }
        }
    }

    #[test]
    fn definition_generation_rejects_stale_replay_for_every_query_component() {
        use std::sync::atomic::Ordering;
        for change in [
            "query",
            "projects",
            "scope",
            "occurrences",
            "collect",
            "directory",
        ] {
            let (mut window, snapshot) = counting_window();
            window.previewing = false;
            window.query = "a".to_owned();
            window.schedule();
            window.named_command(Command::EntryNextMatch);
            let held = window.selection_work.pending.pop_front().unwrap();
            let generation = held.definition_generation;
            match change {
                "query" => window.query.clear(),
                "projects" => window.search_options.projects_only = true,
                "scope" => {
                    window.search_options.scope = crate::search_pattern::syntax::MatchScope::File
                }
                "occurrences" => window.search_options.occurrences = true,
                "collect" => window.search_options.collect = true,
                "directory" => window.directory_scope = Some(snapshot.root.join("nested")),
                _ => unreachable!(),
            }
            // Programmatic replacement converges on the same setter as named
            // editing, even after refresh has removed the scheduling key.
            window.query_key = None;
            window.schedule();
            // Exercise the replay guard independently of eager stale disposal.
            window.selection_work.pending.push_back(held);
            window.named_command(Command::MenuAccept);
            snapshot.release.store(true, Ordering::Relaxed);
            settle(&mut window);
            assert_eq!(
                window.selected_target().unwrap().0,
                snapshot.root.join("alpha"),
                "{change}"
            );
            assert!(window.take_pending_accept(), "{change}");
            assert_eq!(
                window.selection_work.definition_generation,
                generation.wrapping_add(1),
                "{change}"
            );
        }
    }

    #[test]
    fn definition_generation_survives_noop_cursor_geometry_and_refresh() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        window.previewing = false;
        window.query = "a".to_owned();
        window.input_cursor = 1;
        window.schedule();
        let generation = window.selection_work.definition_generation;
        window.named_command(Command::EntryNextMatch);
        window.named_command(Command::InputForwardChar);
        window.command_text(Command::InputSelfInsert, "");
        window.named_command(Command::InputBackwardChar);
        let (_, allocations) = count_allocations(|| {
            for _ in 0..100 {
                window.set_query_definition();
            }
        });
        assert_eq!(allocations, 0);
        window.size = (54, 20);
        window.schedule();
        assert_eq!(window.selection_work.pending.len(), 1);
        assert_eq!(window.selection_work.definition_generation, generation);
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("beta")
        );

        let query_generation = window.query_generation;
        window.named_command(Command::EntryRefresh);
        window.named_command(Command::EntryPreviousMatch);
        settle(&mut window);
        assert!(window.query_generation > query_generation);
        assert_eq!(window.selection_work.definition_generation, generation);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("alpha")
        );
    }

    #[test]
    fn refresh_query_edit_cancels_superseded_match_intent() {
        let mut entries = window();
        entries.query = "al".to_owned();
        entries.input_cursor = 2;
        entries.schedule();
        settle(&mut entries);
        entries.named_command(Command::EntryRefresh);
        assert!(entries.query_key.is_none());
        assert!(entries.refresh.is_some());
        entries.named_command(Command::EntryNextMatch);
        entries.named_command(Command::InputDeleteBackward);
        assert_eq!(entries.query, "a");
        settle(&mut entries);
        assert_eq!(
            entries.selected_target().unwrap().0,
            entries.root().join("alpha")
        );
    }

    #[test]
    fn refresh_definition_changes_cancel_intent_without_a_query_key() {
        struct NarrowingSnapshot(Snapshot);
        impl EntrySnapshot for NarrowingSnapshot {
            fn root(&self) -> &Path {
                self.0.root()
            }
            fn narrows_directories(&self) -> bool {
                true
            }
            fn prepare(
                &self,
                query: &str,
                budget: usize,
                selected: Option<&Path>,
                permit: &WorkerPermit,
            ) -> Result<EntryProjection, String> {
                self.0.prepare(query, budget, selected, permit)
            }
        }
        for change in [
            "projects",
            "scope",
            "occurrences",
            "narrow",
            "parent",
            "paste",
        ] {
            let mut entries = EntryWindow::new(
                &SOURCE,
                Arc::new(NarrowingSnapshot(Snapshot {
                    root: PathBuf::from("/refresh-definition"),
                    hidden: false,
                })),
                EntryPolicy::default(),
            );
            entries.size = (100, 20);
            entries.schedule();
            settle(&mut entries);
            if change == "parent" {
                assert!(matches!(entries.narrow_or_accept(), Action::Handled));
                settle(&mut entries);
                assert!(entries.directory_scope.is_some());
            }
            entries.named_command(Command::EntryRefresh);
            assert!(entries.query_key.is_none());
            assert!(entries.refresh.is_some());
            entries.named_command(Command::EntryNextMatch);
            assert_eq!(entries.selection_work.pending.len(), 1);
            match change {
                "projects" => {
                    entries.named_command(Command::ZoxideProjects);
                }
                "scope" => {
                    entries.named_command(Command::EntryContentScope);
                }
                "occurrences" => {
                    entries.named_command(Command::EntryContentView);
                }
                "narrow" => {
                    assert!(matches!(entries.narrow_or_accept(), Action::Handled));
                    assert!(entries.directory_scope.is_some());
                }
                "parent" => {
                    entries.named_command(Command::EntryParent);
                    assert!(entries.directory_scope.is_none());
                }
                "paste" => {
                    entries.command_text(Command::InputSelfInsert, "a");
                }
                _ => unreachable!(),
            }
            assert!(entries.selection_work.pending.is_empty(), "{change}");
            settle(&mut entries);
        }
    }

    #[test]
    fn refresh_cursor_only_edit_preserves_current_match_intent() {
        let mut entries = window();
        entries.query = "a".to_owned();
        entries.input_cursor = 1;
        entries.schedule();
        settle(&mut entries);
        entries.named_command(Command::EntryRefresh);
        entries.named_command(Command::EntryNextMatch);
        entries.named_command(Command::InputBackwardChar);
        assert_eq!(entries.input_cursor, 0);
        assert_eq!(entries.selection_work.pending.len(), 1);
        settle(&mut entries);
        assert_eq!(
            entries.selected_target().unwrap().0,
            entries.root().join("beta")
        );
    }

    #[test]
    fn pending_match_step_applies_to_the_completed_query() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        window.previewing = false;
        window.query = "a".to_owned();
        window.schedule();
        assert!(window.query_job.is_some());
        window.named_command(Command::EntryNextMatch);
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("beta")
        );
    }

    #[test]
    fn pending_match_order_and_later_accept_survive_publication() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        window.previewing = false;
        window.query = "a".to_owned();
        window.schedule();
        window.named_command(Command::EntryPreviousMatch);
        window.named_command(Command::EntryNextMatch);
        window.named_command(Command::MenuAccept);
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("beta")
        );
        assert!(window.take_pending_accept(), "RET follows queued movement");
        assert!(!window.take_pending_accept());
    }

    #[test]
    fn relative_movement_does_not_overtake_a_pending_match_intent() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        window.previewing = false;
        window.presentation = EntryPresentation::Preview;
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        window.query.clear();
        window.schedule();
        settle(&mut window);
        snapshot.release.store(false, Ordering::Relaxed);
        window.query = "a".to_owned();
        window.schedule();
        window.named_command(Command::EntryNextMatch);
        window.named_command(Command::MenuPrevious);
        window.named_command(Command::MenuAccept);
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("alpha")
        );
        assert!(window.take_pending_accept());
    }

    #[test]
    fn pending_match_intents_are_cancelled_by_new_query_and_bury() {
        use std::sync::atomic::Ordering;
        for bury in [false, true] {
            let (mut window, snapshot) = counting_window();
            window.previewing = false;
            window.query = "a".to_owned();
            window.schedule();
            window.named_command(Command::EntryNextMatch);
            if bury {
                window.named_command(Command::BuryBuffer);
            } else {
                window.query.clear();
                window.schedule();
            }
            assert!(window.selection_work.pending.is_empty());
            snapshot.release.store(true, Ordering::Relaxed);
            settle(&mut window);
            assert_eq!(
                window.selected_target().unwrap().0,
                snapshot.root.join("alpha")
            );
        }
    }

    #[test]
    fn pending_match_backlog_is_bounded_and_warm_enqueue_does_not_allocate() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        window.previewing = false;
        window.named_command(Command::EntryNextMatch);
        window.clear_selection_intents();
        let (_, allocations) = count_allocations(|| {
            for _ in 0..MAX_PENDING_SELECTION {
                window.named_command(Command::EntryNextMatch);
            }
        });
        assert_eq!(allocations, 0);
        let capacity = window.selection_work.pending.capacity();
        window.named_command(Command::EntryNextMatch);
        assert_eq!(window.selection_work.pending.len(), MAX_PENDING_SELECTION);
        assert_eq!(window.selection_work.pending.capacity(), capacity);
        assert!(window.notice_is_error);
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
    }

    #[test]
    fn completed_query_installs_its_first_projection_in_one_poll() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        window.previewing = false;
        snapshot.release.store(true, Ordering::Relaxed);
        window.query_job.as_mut().unwrap().wait_ready();
        assert!(window.query_facts.is_none());
        assert!(window.projection.rows.is_empty());
        assert!(window.poll());
        assert!(window.query_job.is_none());
        assert!(
            window.job.is_none(),
            "no second projection worker is needed"
        );
        assert_eq!(snapshot.calls.load(Ordering::Relaxed), 1);
        assert_eq!(snapshot.projections.load(Ordering::Relaxed), 1);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("alpha")
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert!(!window.poll());
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn resizing_pending_and_ready_queries_reuses_prepared_facts() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        window.size = (54, 10);
        window.schedule();
        assert_eq!(snapshot.calls.load(Ordering::Relaxed), 1);
        assert!(window.query_job.is_some());
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(
            snapshot.projections.load(Ordering::Relaxed),
            2,
            "the obsolete fused geometry is replaced using the same query facts"
        );
        let before = window.query_facts.as_ref().unwrap().0.clone();
        window.size = (100, 25);
        window.schedule();
        settle(&mut window);
        assert!(Arc::ptr_eq(
            &before,
            &window.query_facts.as_ref().unwrap().0
        ));
        assert_eq!(snapshot.calls.load(Ordering::Relaxed), 1);
        assert_eq!(snapshot.projections.load(Ordering::Relaxed), 3);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("alpha")
        );
    }
    #[test]
    fn pending_relative_movement_carries_identity_without_restarting_query() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        window.presentation = EntryPresentation::Preview;
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        window.query.clear();
        window.schedule();
        settle(&mut window);
        let alpha = snapshot.root.join("alpha");
        let beta = snapshot.root.join("beta");
        let alpha_index = window
            .selectable
            .iter()
            .position(|row| {
                window.projection.rows[*row]
                    .target
                    .as_ref()
                    .is_some_and(|target| target.0 == alpha)
            })
            .unwrap();
        let beta_index = window
            .selectable
            .iter()
            .position(|row| {
                window.projection.rows[*row]
                    .target
                    .as_ref()
                    .is_some_and(|target| target.0 == beta)
            })
            .unwrap();
        window.select_index(alpha_index);
        let queries = snapshot.calls.load(Ordering::Relaxed);
        let projections = snapshot.projections.load(Ordering::Relaxed);
        snapshot.release.store(false, Ordering::Relaxed);
        window.query = "a".to_owned();
        window.schedule();
        let captured_generation = window.projection_generation;
        // MenuNext is shared by keyboard movement and the entry wheel route.
        window.named_command(Command::MenuNext);
        window.named_command(Command::MenuNext);
        assert_eq!(window.selected, beta_index);
        assert_eq!(
            window.projection_generation, captured_generation,
            "movement must not supersede the pending query projection"
        );
        assert!(window.query_job.is_some());
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        assert_eq!(window.selected_target().unwrap().0, beta);
        assert_eq!(
            snapshot.calls.load(Ordering::Relaxed),
            queries + 1,
            "retained-row selection does not repeat the query"
        );
        assert_eq!(
            snapshot.projections.load(Ordering::Relaxed),
            projections + 1,
            "the original projection installs with the carried selection identity"
        );
    }

    #[test]
    fn changed_domain_movement_precedes_deferred_acceptance() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct DomainSnapshot {
            root: PathBuf,
            release: Arc<AtomicBool>,
        }
        impl EntrySnapshot for DomainSnapshot {
            fn root(&self) -> &Path {
                &self.root
            }
            fn narrows_directories(&self) -> bool {
                true
            }
            fn prepare(
                &self,
                _: &str,
                _: usize,
                _: Option<&Path>,
                _: &WorkerPermit,
            ) -> Result<EntryProjection, String> {
                unreachable!("query capability owns preparation")
            }
            fn prepare_query(
                self: Arc<Self>,
                _: &str,
                options: EntrySearchOptions,
                permit: &WorkerPermit,
            ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
                while options.projects_only && !self.release.load(Ordering::Relaxed) {
                    permit.check()?;
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(Some(Arc::new(DomainQuery {
                    root: self.root.clone(),
                    projects_only: options.projects_only,
                })))
            }
        }
        struct DomainQuery {
            root: PathBuf,
            projects_only: bool,
        }
        impl EntryQuery for DomainQuery {
            fn project(
                &self,
                _: usize,
                _: usize,
                selected: Option<&Path>,
                permit: &WorkerPermit,
            ) -> Result<EntryProjection, String> {
                permit.check()?;
                let names: &[&str] = if self.projects_only {
                    &["first-project", "last-project"]
                } else {
                    &[
                        "nonproject-a",
                        "first-project",
                        "nonproject-b",
                        "last-project",
                        "nonproject-z",
                    ]
                };
                let rows: Vec<_> = names
                    .iter()
                    .map(|name| EntryRow {
                        candidate: None,
                        text: (*name).to_owned(),
                        highlights: Vec::new(),
                        level: 0,
                        matched: true,
                        target: Some((self.root.join(name), true)),
                        location: None,
                        gutter: TreeGutter::default(),
                    })
                    .collect();
                let selected = selected
                    .filter(|path| {
                        rows.iter()
                            .any(|row| row.target.as_ref().is_some_and(|target| target.0 == *path))
                    })
                    .map(Path::to_owned);
                Ok(EntryProjection {
                    keyboard_start_row: 0,
                    match_face: crate::tui::faces::SEARCH_MATCH,
                    matched: rows.len(),
                    rows,
                    partial: false,
                    overflow: false,
                    selected,
                })
            }
        }
        for movement in [Command::SelectionEnd, Command::MenuNext] {
            let release = Arc::new(AtomicBool::new(false));
            let root = PathBuf::from("/domain-intent");
            let mut window = EntryWindow::new(
                &SOURCE,
                Arc::new(DomainSnapshot {
                    root: root.clone(),
                    release: release.clone(),
                }),
                EntryPolicy::default(),
            );
            window.presentation = EntryPresentation::Preview;
            window.size = (100, 20);
            window.schedule();
            settle(&mut window);
            window.named_command(Command::ZoxideProjects);
            assert!(window.query_job.is_some());
            window.named_command(movement);
            assert!(matches!(
                window.named_command(Command::MenuAccept),
                Action::Handled
            ));
            assert!(window.pending_accept);
            release.store(true, Ordering::Relaxed);
            settle(&mut window);
            assert!(window.take_pending_accept());
            assert!(!window.take_pending_accept());
            let Action::EnterDirectory(destination) = window.named_command(Command::MenuAccept)
            else {
                panic!("deferred acceptance did not choose a directory");
            };
            assert_eq!(destination, root.join("last-project"), "{movement:?}");
        }
    }

    #[test]
    fn attached_pending_query_can_prepare_and_replaced_query_cancels() {
        use std::sync::atomic::Ordering;
        let (mut window, snapshot) = counting_window();
        let mut attached = window.attached();
        attached.size = (54, 20);
        attached.schedule();
        assert!(attached.query_job.is_some());
        window.query = "beta".to_owned();
        window.schedule();
        snapshot.release.store(true, Ordering::Relaxed);
        settle(&mut window);
        settle(&mut attached);
        assert_eq!(
            window.selected_target().unwrap().0,
            snapshot.root.join("beta")
        );
        assert_eq!(
            attached.selected_target().unwrap().0,
            snapshot.root.join("alpha")
        );
        // Cancellation publication, not the worker's completion order, decides
        // which query the original window may show.
        assert_eq!(window.query_key.as_ref().unwrap().query, "beta");
    }
    fn opened_location(opened: &OwnedBuffer) -> super::super::buffer::PointPlace {
        use super::super::buffer::StorePoint;
        match &**opened {
            Buffer::Source(view) => view.point_place().unwrap(),
            Buffer::Document(document) => document.app.point_place().unwrap(),
        }
    }
    #[test]
    fn content_query_placement_tracks_prepared_syntax_and_refits_shared_preview() {
        let fixture = FileFixture::new("content-preview-placement");
        std::fs::write(fixture.0.join("hash#hit.rs"), "// needle\n").unwrap();
        let mut entries = fixture.entries();
        let app = App::new("* Origin\n", &fixture.0.join("start.org"), 120, 30);
        let layout = app.frame_layout();
        entries.fit(layout);
        settle(&mut entries);
        for query in ["#", "# needle", "hash # needle", "hash\\#hit", "/#/", "[#]"] {
            entries.query = query.to_owned();
            entries.schedule();
            settle(&mut entries);
            let facts = entries.query_facts.as_ref().unwrap().0.clone();
            entries.fit(layout);
            let pair = entries.allocations(layout);
            let above = matches!(query, "#" | "# needle" | "hash # needle");
            assert_eq!(
                pair.preview.width == layout.rects.body.width,
                above,
                "{query}"
            );
            if above {
                assert_eq!(pair.entries.y, pair.preview.y + pair.preview.height);
            } else {
                assert_eq!(pair.preview.y, pair.entries.y);
                assert!(pair.preview.x > pair.entries.x);
            }
            settle(&mut entries);
            assert!(Arc::ptr_eq(
                &facts,
                &entries.query_facts.as_ref().unwrap().0
            ));
        }
        // Pending replacement retains the last fitted policy, without re-parsing.
        entries.query = "# needle".to_owned();
        entries.schedule();
        settle(&mut entries);
        entries.fit(layout);
        let mut attached = entries.attached();
        attached.fit(layout);
        assert_eq!(attached.preview_placement, EntryPreviewPlacement::Above);
        entries.query = "hash".to_owned();
        entries.schedule();
        entries.fit(layout);
        assert_eq!(entries.preview_placement, EntryPreviewPlacement::Above);
        settle(&mut entries);
        entries.fit(layout);
        assert_eq!(entries.preview_placement, EntryPreviewPlacement::Responsive);
    }

    #[test]
    fn occurrence_view_preserves_locations_through_resize_and_opens_selected_line() {
        let fixture = FileFixture::new("occurrence-selection");
        let path = fixture.0.join("hit.rs");
        std::fs::write(
            &path,
            "// needle needle FIRST\n// other\n// needle SECOND\n",
        )
        .unwrap();
        let mut entries = fixture.entries();
        entries.size = (100, 30);
        entries.query = "hit.rs # needle".to_owned();
        entries.schedule();
        settle(&mut entries);
        assert_eq!(entries.projection.matched, 1);
        entries.command(Command::EntryContentView, key(KeyCode::Null));
        settle(&mut entries);
        assert_eq!(entries.projection.matched, 2);
        assert_eq!(entries.projection.rows.len(), 3);
        assert!(!entries.projection.rows[0].matched);
        assert!(entries.projection.rows[0].target.is_some());
        assert_eq!(
            entries.selected_identity().unwrap().location.unwrap().byte,
            3
        );
        entries.command(Command::EntryNextMatch, key(KeyCode::Null));
        settle(&mut entries);
        let second = entries.selected_identity().unwrap().location.unwrap();
        assert_eq!(second.byte, 35);
        entries.size = (54, 20);
        entries.schedule();
        settle(&mut entries);
        assert_eq!(entries.selected_identity().unwrap().location, Some(second));
        entries.command(Command::MenuAccept, key(KeyCode::Enter));
        settle(&mut entries);
        let (_, opened) = entries.take_accept(54, 20).unwrap();
        assert_eq!(opened_location(&opened).line, 3);
    }

    #[test]
    fn occurrence_view_toggle_keeps_query_scope_and_filename_only_tree() {
        let fixture = FileFixture::new("occurrence-policy");
        std::fs::write(
            fixture.0.join("split.rs"),
            "// alpha\n// beta\n// alpha beta\n",
        )
        .unwrap();
        let mut entries = fixture.entries();
        entries.size = (100, 30);
        entries.query = "split.rs # alpha beta".to_owned();
        entries.schedule();
        settle(&mut entries);
        entries.command(Command::EntryContentView, key(KeyCode::Null));
        settle(&mut entries);
        assert_eq!(entries.projection.matched, 1);
        entries.command(Command::EntryContentScope, key(KeyCode::Null));
        settle(&mut entries);
        assert_eq!(entries.projection.matched, 3);
        assert!(entries.notice.contains("whole-file content"));
        assert!(!entries.projection.rows[0].highlights.is_empty());
        entries.query = "split.rs # !absent".to_owned();
        entries.schedule();
        settle(&mut entries);
        assert_eq!(entries.projection.matched, 1);
        assert_eq!(entries.projection.rows.len(), 1);
        assert!(entries.projection.rows[0].matched);
        assert_eq!(
            entries.selected_identity().unwrap().location.unwrap().byte,
            0
        );
        entries.query = "split.rs # alpha beta".to_owned();
        entries.schedule();
        settle(&mut entries);
        entries.command(Command::EntryContentView, key(KeyCode::Null));
        settle(&mut entries);
        assert_eq!(entries.query, "split.rs # alpha beta");
        assert_eq!(
            entries.search_options.scope,
            crate::search_pattern::syntax::MatchScope::File
        );
        assert_eq!(entries.projection.matched, 1);
        entries.query = "split.rs".to_owned();
        entries.schedule();
        settle(&mut entries);
        let text: Vec<_> = entries
            .projection
            .rows
            .iter()
            .map(|row| row.text.clone())
            .collect();
        entries.command(Command::EntryContentView, key(KeyCode::Null));
        settle(&mut entries);
        assert_eq!(
            text,
            entries
                .projection
                .rows
                .iter()
                .map(|row| row.text.clone())
                .collect::<Vec<_>>()
        );
        assert!(entries
            .query_facts
            .as_ref()
            .unwrap()
            .preview_search()
            .is_none());
    }

    #[test]
    fn directory_content_scope_and_preview_acceptance_share_the_normal_loader() {
        let fixture = FileFixture::new("content-landing");
        std::fs::write(fixture.0.join("hit.rs"), "// intro\nfn alpha_beta() {}\n").unwrap();
        std::fs::write(fixture.0.join("split.rs"), "// alpha\n// beta\n").unwrap();
        let mut entries = fixture.entries();
        entries.size = (100, 30);
        entries.query = "# alpha beta".to_owned();
        entries.schedule();
        settle(&mut entries);
        assert_eq!(entries.projection.matched, 1);
        assert_eq!(
            entries.selected_target().unwrap().0,
            fixture.0.join("hit.rs")
        );
        entries.command(Command::MenuAccept, key(KeyCode::Enter));
        settle(&mut entries);
        let (path, opened) = entries
            .take_accept(100, 30)
            .expect("shared preview accepted");
        assert_eq!(path.0, fixture.0.join("hit.rs"));
        let location = opened_location(&opened);
        assert_eq!(location.line, 2);
        let mut attached = entries.attached();
        attached.size = (54, 20);
        attached.schedule();
        settle(&mut attached);
        entries.command(Command::EntryContentScope, key(KeyCode::Null));
        settle(&mut entries);
        assert_eq!(entries.projection.matched, 2);
        assert_eq!(attached.projection.matched, 1);
        assert_eq!(
            attached.search_options.scope,
            crate::search_pattern::syntax::MatchScope::Line
        );
        assert!(entries.notice.contains("whole-file"));
        entries.command(Command::EntryContentScope, key(KeyCode::Null));
        settle(&mut entries);
        assert_eq!(entries.projection.matched, 1);
    }
    #[test]
    fn content_preview_locations_survive_mode_loading_and_phone_resize() {
        for extension in ["rs", "org", "md"] {
            let fixture = FileFixture::new(&format!("content-mode-{extension}"));
            let path = fixture.0.join(format!("hit.{extension}"));
            let heading = match extension {
                "org" => "* Heading\n",
                "md" => "# Heading\n",
                _ => "// Heading\n",
            };
            let text = format!("{heading}{}\n界needle\n", "earlier line\n\n".repeat(20));
            std::fs::write(&path, &text).unwrap();
            let expected = text[..text.find("needle").unwrap()]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1;
            let mut entries = fixture.entries();
            entries.size = (100, 30);
            entries.preview_rect = Rect {
                x: 50,
                y: 1,
                width: 50,
                height: 20,
            };
            entries.query = "# needle".to_owned();
            entries.schedule();
            settle(&mut entries);
            let facts = entries.query_facts.as_ref().unwrap().0.clone();
            entries.size = (54, 10);
            entries.preview_rect = Rect {
                x: 0,
                y: 1,
                width: 54,
                height: 14,
            };
            entries.preview.resize(54, 14);
            entries.schedule();
            settle(&mut entries);
            assert!(Arc::ptr_eq(
                &facts,
                &entries.query_facts.as_ref().unwrap().0
            ));
            entries.command(Command::MenuAccept, key(KeyCode::Enter));
            settle(&mut entries);
            let (_, opened) = entries.take_accept(54, 30).unwrap();
            assert_eq!(opened_location(&opened).line, expected, "{extension}");
        }
    }
}
