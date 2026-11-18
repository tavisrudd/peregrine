//! Generic generated entry buffers: immutable facts, window search and previews.
mod chrome;
mod publication;
use crate::mode::ModeCapabilities as _;
use chrome::EntryChrome;
use pere_core::mode::MajorMode;
pub(super) mod speculative;
use super::{
    App, ScreenSize,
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
    search_ui::{QueryEdit, QueryInsertion, SearchSelection, edit_search_query, insert_query},
    window::{
        AuxiliaryAllocation, EntryPreviewPlacement, FrameLayout, ResponsivePolicy, WindowRef,
    },
};
use crate::position::SourceHint;
use crate::{
    document::{OutlineDocument, Projection},
    worker::{WorkerJob, WorkerPermit},
};
use crossterm::event::KeyEvent;
use std::{
    borrow::Cow,
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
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

/// `dyn EntrySource` is the capability key of a mode whose buffers list entries
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn EntrySource {
    type Value = Self;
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
    /// Whether retained snapshot facts can supply this source's previews.
    fn reuse_preview_facts(&self) -> bool {
        false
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
/// The controller owns the job; workers borrow only its prepared capability.
pub(crate) struct QuerySession {
    _job: WorkerJob<()>,
    data: Arc<dyn std::any::Any + Send + Sync>,
    #[cfg(test)]
    listing_runs: Arc<std::sync::atomic::AtomicUsize>,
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
    /// Persistent source limitation, independent of query and projection.
    fn source_notice(&self) -> Option<&'static str> {
        None
    }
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
    /// Start one search-session preparation independent of character jobs.
    fn start_query_session(&self, _policy: EntryPolicy) -> Option<QuerySession> {
        None
    }
    /// Prepare against a completed candidate set when the provider can prove
    /// the new query only narrows it. Other providers use the ordinary path.
    fn prepare_scoped_from(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        scope: Option<&Path>,
        _bases: &[Option<(&str, &dyn EntryQuery)>],
        _session: Option<&(dyn std::any::Any + Send + Sync)>,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        self.prepare_scoped_query(query, options, scope, permit)
    }
    /// A provider may lend a complete subtree to its normal preview owner.
    fn retained_preview(
        self: Arc<Self>,
        _root: &Path,
        _rows: usize,
        _permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntrySnapshot>>, String> {
        Ok(None)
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
    /// The entry index at raw `path`, which a listing's selection marks
    /// and rows ([`EntryRow::entry`]) share; `None` when the provider has
    /// no such index.
    fn entry_at(&self, _path: &Path) -> Option<usize> {
        None
    }
    /// Whether rows carry this provider's entry indices
    /// ([`EntryRow::entry`]), so a listing can mark and count selections by
    /// index instead of by each row's own candidate.
    fn indexes_entries(&self) -> bool {
        false
    }
    /// `catalog` is the session catalog for icons and excerpt syntax; test
    /// snapshots may ignore it.
    fn prepare(
        &self,
        query: &str,
        budget: usize,
        selected: Option<&Path>,
        catalog: Option<&pere_core::mode::Catalog>,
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
    /// The listing's initial query (`pere DIR --search QUERY`); empty for none.
    pub(crate) query: String,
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
    /// The modeline lighter the pick options give (`Pick: directory`).
    lighter: String,
    preferred: Option<PathBuf>,
    location: Option<crate::navigation_target::PathLocation>,
}

#[derive(Clone)]
struct StartupLocation {
    path: PathBuf,
    hint: SourceHint,
    /// The one-based line and column (Unicode scalar values) at `hint`.
    line_column: (usize, usize),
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
            lighter: options.lighter(),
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
            EntryProviderOptions {
                pick_startup: self.pick_startup.clone(),
                initial_query: self.query.clone(),
                ..EntryProviderOptions::new(nav.registry.clone())
            },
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
    pub(crate) projects_only: bool,
    /// Which kinds of entries the listing offers (`C-t`).
    pub(crate) kinds: crate::directory::EntryKinds,
}
/// Choose the newest proved base using the shared parsed implication.
pub(super) fn refining_candidates<'a>(
    query: &str,
    options: crate::search_pattern::QueryOptions,
    bases: &'a [Option<(&str, &dyn EntryQuery)>],
) -> Option<&'a [u32]> {
    use crate::search_pattern::syntax::Query;
    let parsed = Query::parse(query);
    bases.iter().flatten().find_map(|(old, base)| {
        (!old.is_empty() && parsed.refines(&Query::parse(old), options, options))
            .then(|| base.candidate_indices())
            .flatten()
    })
}
pub(crate) trait EntryQuery: Send + Sync + std::any::Any {
    fn cache_retained_bytes(&self) -> Option<usize> {
        None
    }
    /// Whether the query lists the entry at index `entry` of its facts
    /// ([`EntryRow::entry`]); `None` when the provider has no entry index.
    fn lists_entry(&self, _entry: usize) -> Option<bool> {
        None
    }
    /// Query-history accounting may be stricter than speculative preparation.
    fn narrowing_retained_bytes(&self) -> Option<usize> {
        self.cache_retained_bytes()
    }
    /// Whether this result depends on file contents read when it ran. Such
    /// a result never stands in for a later identical query, and serves as a
    /// refinement base only within the retained-preview staleness window; a
    /// query narrowing from it reads its files again.
    fn reads_file_contents(&self) -> bool {
        false
    }
    /// Source identities in the completed result, if the provider supports
    /// candidate narrowing for this query.
    fn candidate_indices(&self) -> Option<&[u32]> {
        None
    }
    #[cfg(test)]
    fn candidate_visits(&self) -> Option<usize> {
        None
    }
    fn containing_file(&self, _candidate: &Candidate) -> Option<Arc<Candidate>> {
        None
    }
    /// The excerpt of `entry`'s content-search hit at `byte`, which a
    /// selection of that hit keeps as its context.
    fn hit_excerpt(&self, _entry: usize, _byte: usize) -> Option<&str> {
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
    /// The path [`Self::project`] will select for this preference, decided
    /// before any layout, so the controller can size the listing for that
    /// selection and lay it out once. `None` when the provider chooses only
    /// while laying out; its controller then adopts the size at installation.
    fn resolved_selection(
        &self,
        _selected: Option<&Path>,
        _permit: &WorkerPermit,
    ) -> Result<Option<Option<PathBuf>>, String> {
        Ok(None)
    }
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        catalog: Option<&pere_core::mode::Catalog>,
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
        catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let _ = columns;
        self.snapshot
            .prepare(&self.query, budget, selected, catalog, permit)
    }
}
/// What selecting a row takes. The selection record itself is built only
/// when the row is selected ([`EntryWindow::focused_candidate`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RowSelects {
    #[default]
    Nothing,
    File,
    Directory,
    /// The row's content-search hit ([`EntryRow::location`]).
    Location,
}
pub(crate) struct EntryRow {
    /// A provider's own candidate for the row, such as a selection review
    /// row; listing rows leave it empty and are selected from their target.
    pub candidate: Option<Arc<Candidate>>,
    /// The row's stable entry index in its listing's facts, which the
    /// listing's selection marks are keyed by.
    pub entry: Option<usize>,
    pub selects: RowSelects,
    /// The one-based line and column (Unicode scalar values) of the row's
    /// content-search hit.
    pub hit_line_column: Option<(usize, usize)>,
    pub text: String,
    pub highlights: Vec<(usize, usize)>,
    pub level: usize,
    /// A query match, independently of whether this row is selectable context.
    pub matched: bool,
    pub target: Option<(PathBuf, bool)>,
    pub location: Option<SourceHint>,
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
    pub match_face: crate::faces::FaceId,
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
    fn match_face(&self) -> crate::faces::FaceId {
        self.match_face
    }
}
impl EntrySnapshot for crate::directory::Facts {
    fn root(&self) -> &Path {
        &self.root
    }
    fn entry_at(&self, path: &Path) -> Option<usize> {
        crate::directory::Facts::entry_at(self, path)
    }
    fn indexes_entries(&self) -> bool {
        true
    }
    fn retained_preview(
        self: Arc<Self>,
        root: &Path,
        rows: usize,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntrySnapshot>>, String> {
        Ok(
            crate::directory::Facts::retained_preview(&self, root, rows, permit)?
                .map(|facts| Arc::new(facts) as Arc<dyn EntrySnapshot>),
        )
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
        catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let catalog = catalog.ok_or("Directory listings require the session catalog")?;
        let summary = self.summary_in(query, budget, selected, catalog, permit)?;
        project_directory(self, summary, None, permit)
    }
    fn start_query_session(&self, policy: EntryPolicy) -> Option<QuerySession> {
        use super::preparation::retained::RetainedCache;
        let cache = RetainedCache::<(), crate::directory::content::Listing>::with_capacity(1);
        let (producer, consumer) = RetainedCache::reserve(&cache, ())
            .expect("a fresh search session has a free listing slot");
        let root = self.root.clone();
        let policy = crate::directory::Policy {
            hidden: policy.hidden,
            no_ignore: policy.no_ignore,
        };
        #[cfg(test)]
        let listing_runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let worker_runs = listing_runs.clone();
        let job = WorkerJob::spawn_low_priority("directory listing", move |permit| {
            #[cfg(test)]
            worker_runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let result = crate::directory::content::listing(&root, policy, permit);
            producer.finish(result);
            Ok(())
        });
        Some(QuerySession {
            _job: job,
            data: Arc::new(consumer),
            #[cfg(test)]
            listing_runs,
        })
    }
    fn prepare_query(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        self.prepare_scoped_from(query, options, None, &[], None, permit)
    }
    fn prepare_scoped_from(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        _scope: Option<&Path>,
        bases: &[Option<(&str, &dyn EntryQuery)>],
        session: Option<&(dyn std::any::Any + Send + Sync)>,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        use crate::search_pattern::syntax::{ContentQuery, DirectoryQuery, QueryOptions};
        let parsed = DirectoryQuery::parse(query);
        // A filename query tests only a proved base's survivors. A content
        // query narrows to the files a completed content query matched when
        // both its predicates imply that query's; the history keeps only
        // bases of the same scope and occurrence mode.
        let mut candidates = None;
        let mut content_base = None;
        for (old, base) in bases.iter().flatten() {
            let previous = DirectoryQuery::parse(old);
            if !parsed
                .files
                .refines(&previous.files, QueryOptions::PATH, QueryOptions::PATH)
            {
                continue;
            }
            match (&parsed.content, &previous.content) {
                (ContentQuery::Active(content), ContentQuery::Active(old_content)) => {
                    let base: &dyn std::any::Any = *base;
                    content_base = content_base.or_else(|| {
                        content
                            .refines(
                                old_content,
                                QueryOptions::default(),
                                QueryOptions::default(),
                            )
                            .then(|| base.downcast_ref::<DirectoryQueryProjection>())
                            .flatten()
                            .map(|base| &base.facts)
                    });
                }
                (ContentQuery::Active(_), _) => {}
                (content, old_content) if content == old_content => {
                    candidates = candidates.or_else(|| base.candidate_indices());
                }
                _ => {}
            }
        }
        let listing = if matches!(parsed.content, ContentQuery::Active(_)) {
            session
                .map(|session| {
                    session
                        .downcast_ref::<super::preparation::retained::ReservedConsumer<
                            (),
                            crate::directory::content::Listing,
                        >>()
                        .ok_or_else(|| "Directory search session changed".to_owned())?
                        .wait(permit)
                })
                .transpose()?
        } else {
            None
        };
        let facts = crate::directory::Facts::prepare_query_using(
            &self,
            &parsed,
            options.scope,
            options.occurrences,
            crate::directory::Narrowing {
                candidates,
                kinds: options.kinds,
            },
            listing
                .as_ref()
                .map(|listing| crate::directory::RetainedContent {
                    listing,
                    base: content_base,
                }),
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
            search,
            occurrences: options.occurrences,
            snapshot: self,
            facts,
        })))
    }
}

struct DirectoryQueryProjection {
    occurrences: bool,
    search: Option<Arc<super::preview::PreviewSearchQuery>>,
    snapshot: Arc<crate::directory::Facts>,
    facts: crate::directory::QueryFacts,
}
impl EntryQuery for DirectoryQueryProjection {
    fn cache_retained_bytes(&self) -> Option<usize> {
        if self.search.is_some() || self.occurrences {
            return None;
        }
        self.facts
            .cache_retained_bytes()
            .map(|bytes| bytes.saturating_add(std::mem::size_of::<Self>()))
    }
    fn narrowing_retained_bytes(&self) -> Option<usize> {
        self.facts.candidate_indices()?;
        // Content results are kept, in either occurrence mode, as refinement
        // bases only; path results keep the speculative cache's exclusions.
        if self.occurrences && self.search.is_none() {
            return None;
        }
        self.facts
            .refinement_retained_bytes()
            .map(|bytes| bytes.saturating_add(std::mem::size_of::<Self>()))
    }
    fn reads_file_contents(&self) -> bool {
        self.facts.content_scope().is_some()
    }
    fn lists_entry(&self, entry: usize) -> Option<bool> {
        Some(self.facts.lists(entry))
    }
    fn candidate_indices(&self) -> Option<&[u32]> {
        self.facts.candidate_indices()
    }
    #[cfg(test)]
    fn candidate_visits(&self) -> Option<usize> {
        Some(self.facts.match_visits())
    }
    fn containing_file(&self, candidate: &Candidate) -> Option<Arc<Candidate>> {
        (!matches!(candidate.target, crate::selection::Target::Directory(_)))
            .then(|| candidate.containing_file())
    }
    fn hit_excerpt(&self, entry: usize, byte: usize) -> Option<&str> {
        self.facts
            .content_at(entry, byte)
            .map(|hit| hit.extract.as_str())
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
    fn resolved_selection(
        &self,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Option<Option<PathBuf>>, String> {
        if self.occurrences && self.facts.content_scope().is_some() {
            return Ok(None);
        }
        self.facts
            .selection(&self.snapshot, selected, permit)
            .map(Some)
    }
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        if self.occurrences && self.facts.content_scope().is_some() {
            return project_occurrences(
                &self.snapshot,
                &self.facts,
                budget,
                selected,
                catalog.ok_or("Entry occurrences require the session catalog")?,
                permit,
            );
        }
        let catalog = catalog.ok_or("Directory listings require the session catalog")?;
        let summary = self.facts.project_reusing(
            &self.snapshot,
            budget,
            columns,
            selected,
            catalog,
            permit,
        )?;
        project_directory(&self.snapshot, summary, Some(&self.facts), permit)
    }
}
fn project_occurrences(
    snapshot: &crate::directory::Facts,
    query: &crate::directory::QueryFacts,
    budget: usize,
    selected: Option<&Path>,
    catalog: &pere_core::mode::Catalog,
    permit: &WorkerPermit,
) -> Result<EntryProjection, String> {
    let mut rows = Vec::new();
    let mut matched = 0;
    let mut syntax_bytes = 0;
    let syntax = crate::directory::ExcerptSyntax {
        theme: crate::faces::settings().syntax_theme,
        catalog,
    };
    for (entry, hits) in query.content_groups() {
        permit.check()?;
        let path = snapshot.path(entry);
        let icon = catalog.listing_icon(&path, false);
        let prefix_width = icon.glyph.chars().count() + 1;
        let file_level = hits.len() == 1 && hits[0].file_level;
        rows.push(EntryRow {
            candidate: None,
            entry: Some(entry),
            selects: RowSelects::File,
            hit_line_column: None,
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
                &syntax,
                permit,
            );
            rows.push(EntryRow {
                candidate: None,
                entry: Some(entry),
                selects: RowSelects::Location,
                hit_line_column: Some((hit.line, hit.column)),
                text,
                highlights,
                level: 1,
                matched: true,
                target: Some((path.clone(), false)),
                location: Some(SourceHint {
                    stamp: hit.stamp.clone(),
                    byte: hit.byte,
                }),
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
        match_face: crate::faces::DIRECTORY_SEARCH_MATCH,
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
        let hit = row
            .entry
            .and_then(|entry| query.and_then(|query| query.content(entry)));
        let selects = match &target {
            None => RowSelects::Nothing,
            Some((_, true)) => RowSelects::Directory,
            Some(_) if hit.is_some_and(|hit| !hit.file_level) => RowSelects::Location,
            Some(_) => RowSelects::File,
        };
        rows.push(EntryRow {
            candidate: None,
            entry: row.entry,
            selects,
            hit_line_column: hit.map(|hit| (hit.line, hit.column)),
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
        });
    }
    Ok(EntryProjection {
        keyboard_start_row: 1,
        match_face: crate::faces::DIRECTORY_SEARCH_MATCH,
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
        // A rejected pool submission drops its closure, and with it this
        // guard, on the submitter, as the original retirement path did; a
        // panicking drain drops it on the worker. Either way the guard frees
        // the queued values and leaves later enqueues free to start a new
        // drain. A drain that reaches idle dismisses it.
        let drain = std::mem::DropGuard::new(Arc::clone(self), |batch| batch.abandon());
        drop(WorkerJob::spawn("entry-retire", move |_| {
            drain.drain();
            std::mem::DropGuard::dismiss(drain);
            Ok(())
        }));
    }

    /// Releases queued values in groups until the queue is empty, then
    /// marks the drain idle under the same lock as enqueue.
    fn drain(&self) {
        loop {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.values.is_empty() {
                #[cfg(test)]
                if let Some(hook) = self.before_idle.lock().unwrap().take() {
                    hook();
                }
                state.running = false;
                return;
            }
            let count = state.values.len().min(RETIRE_GROUP_LIMIT);
            let group: Vec<_> = state.values.drain(..count).collect();
            drop(state);
            drop(group);
        }
    }

    /// Marks the drain idle and releases queued values outside the lock.
    fn abandon(&self) {
        let values = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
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
    let batch = Arc::new(RetirementBatch::default());
    TEST_RETIREMENT_BATCH.set(Some(batch));
    let _override = std::mem::DropGuard::new((), |()| {
        TEST_RETIREMENT_BATCH.take();
    });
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
        &self.0.0.as_ref().expect("live entry snapshot").snapshot
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum RefreshFailurePolicy {
    #[default]
    Clear,
    RetainInstalled,
}

enum SourceFeedback {
    Notice(&'static str),
    RefreshError(String),
}

impl SourceFeedback {
    fn from_snapshot(snapshot: &OwnedSnapshot) -> Option<Arc<Self>> {
        snapshot
            .source_notice()
            .map(|notice| Arc::new(Self::Notice(notice)))
    }

    fn text(&self) -> &str {
        match self {
            Self::Notice(notice) => notice,
            Self::RefreshError(error) => error,
        }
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
    installed: bool,
    source_feedback: Option<Arc<SourceFeedback>>,
}
/// Buffer-local immutable discovery authority; queries never share request tickets.
pub(super) struct EntryBuffer {
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    root_policy: Option<super::root_policy::RootPolicy>,
    refresh_failure_policy: RefreshFailurePolicy,
    current: Mutex<SharedEntries>,
    generation: std::sync::atomic::AtomicU64,
}
struct Prepared {
    chrome: Option<Arc<Retired<EntryChrome>>>,
    revision: u64,
    generation: u64,
    /// The listing size these rows were laid out at, when the worker chose
    /// it; otherwise the controller's size at request time.
    size: Option<(usize, usize)>,
    projection: EntryProjection,
    selectable: Vec<usize>,
    matches: Vec<usize>,
    keyboard_start: usize,
    selected: usize,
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
            size: None,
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
            &snapshot.0.0.as_ref().expect("live entry snapshot").labels,
            permit,
        )?)));
        Ok(self)
    }
}
#[derive(Clone, PartialEq, Eq)]
struct QueryKey {
    review: Option<(u64, u64)>,
    directory_scope: Option<std::ffi::OsString>,
    revision: u64,
    query: String,
    options: EntrySearchOptions,
    policy: EntryPolicy,
}
impl QueryKey {
    fn same_domain(
        &self,
        revision: u64,
        policy: EntryPolicy,
        options: EntrySearchOptions,
        scope: Option<&std::ffi::OsStr>,
        review: Option<(u64, u64)>,
    ) -> bool {
        self.review == review
            && self.revision == revision
            && self.policy == policy
            && self.options == options
            && self.directory_scope.as_deref() == scope
    }
}
#[derive(Clone)]
struct OwnedQuery(Arc<Retired<Arc<dyn EntryQuery>>>);
impl OwnedQuery {
    fn query(&self) -> &dyn EntryQuery {
        self.0.0.as_ref().expect("live entry query").as_ref()
    }
    fn cache_retained_bytes(&self) -> Option<usize> {
        self.0
            .0
            .as_ref()
            .expect("live entry query")
            .cache_retained_bytes()
    }
    fn narrowing_retained_bytes(&self) -> Option<usize> {
        self.query().narrowing_retained_bytes()
    }
    fn containing_file(&self, candidate: &Candidate) -> Option<Arc<Candidate>> {
        self.0
            .0
            .as_ref()
            .expect("live entry query")
            .containing_file(candidate)
    }
    fn hit_excerpt(&self, entry: usize, byte: usize) -> Option<&str> {
        self.query().hit_excerpt(entry, byte)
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
        catalog: Option<&pere_core::mode::Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        self.0
            .0
            .as_ref()
            .expect("live entry query")
            .project(budget, columns, selected, catalog, permit)
    }
    fn status(&self) -> &str {
        self.0.0.as_ref().expect("live entry query").status()
    }
    fn preview_placement(&self) -> EntryPreviewPlacement {
        self.0
            .0
            .as_ref()
            .expect("live entry query")
            .preview_placement()
    }
}

// One completed base is enough for narrowing; increase only with measured
// benefit. The byte limit covers keys, query facts and their cached plans.
const QUERY_HISTORY_ENTRIES: usize = 1;
const QUERY_HISTORY_BYTES: usize = 2 * 1024 * 1024;

struct CompletedQuery<K, D, V> {
    key: Arc<K>,
    domain: D,
    value: V,
    bytes: usize,
}

/// The shared, bounded owner of completed query results and their identity.
struct BoundedQueryHistory<K, D, V> {
    entries: Vec<CompletedQuery<K, D, V>>,
    bytes: usize,
}
impl<K, D, V> Default for BoundedQueryHistory<K, D, V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            bytes: 0,
        }
    }
}
impl<K: PartialEq, D, V> BoundedQueryHistory<K, D, V> {
    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
    fn admit_value(&mut self, key: K, domain: D, value: V, bytes: usize) {
        let bytes = bytes
            // Include vector spare capacity, Arc headers and owner bookkeeping.
            .saturating_add(4 * std::mem::size_of::<CompletedQuery<K, D, V>>())
            .saturating_add(std::mem::size_of::<Self>() + 128);
        if bytes > QUERY_HISTORY_BYTES || QUERY_HISTORY_ENTRIES == 0 {
            self.clear();
            return;
        }
        if let Some(index) = self.entries.iter().position(|entry| *entry.key == key) {
            self.bytes -= self.entries.remove(index).bytes;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= QUERY_HISTORY_ENTRIES
                || self.bytes.saturating_add(bytes) > QUERY_HISTORY_BYTES)
        {
            self.bytes -= self.entries.remove(0).bytes;
        }
        self.entries.push(CompletedQuery {
            key: Arc::new(key),
            domain,
            value,
            bytes,
        });
        self.bytes += bytes;
    }
}

/// The snapshot a completed query belongs to, and when it started reading.
struct QueryDomain {
    snapshot: std::sync::Weak<Retired<SnapshotOwner>>,
    searched_at: Instant,
}
type QueryHistory = BoundedQueryHistory<QueryKey, QueryDomain, OwnedQuery>;
impl QueryHistory {
    fn exact(&self, key: &QueryKey, snapshot: &OwnedSnapshot) -> Option<OwnedQuery> {
        self.entries.iter().rev().find_map(|entry| {
            (entry.key.as_ref() == key
                && entry.domain.snapshot.ptr_eq(&Arc::downgrade(&snapshot.0))
                && !entry.value.query().reads_file_contents())
            .then(|| entry.value.clone())
        })
    }
    fn bases(
        &self,
        key: &QueryKey,
        snapshot: &OwnedSnapshot,
        now: Instant,
    ) -> [Option<(Arc<QueryKey>, OwnedQuery)>; QUERY_HISTORY_ENTRIES] {
        let mut bases = std::array::from_fn(|_| None);
        let mut next = 0;
        for entry in self.entries.iter().rev() {
            let fresh = !entry.value.query().reads_file_contents()
                || now.saturating_duration_since(entry.domain.searched_at)
                    <= super::preview::RETAINED_PREVIEW_AGE;
            if fresh
                && entry.key.same_domain(
                    key.revision,
                    key.policy,
                    key.options,
                    key.directory_scope.as_deref(),
                    key.review,
                )
                && entry.domain.snapshot.ptr_eq(&Arc::downgrade(&snapshot.0))
            {
                bases[next] = Some((entry.key.clone(), entry.value.clone()));
                next += 1;
            }
        }
        bases
    }
    fn admit(
        &mut self,
        key: QueryKey,
        snapshot: &OwnedSnapshot,
        searched_at: Instant,
        facts: OwnedQuery,
        bytes: usize,
    ) {
        let bytes = bytes.saturating_add(key.query.capacity()).saturating_add(
            key.directory_scope
                .as_ref()
                .map_or_default(|s| s.capacity()),
        );
        let domain = QueryDomain {
            snapshot: Arc::downgrade(&snapshot.0),
            searched_at,
        };
        self.admit_value(key, domain, facts, bytes);
    }
}

#[derive(PartialEq)]
struct FilterKey {
    query: String,
    options: crate::search_pattern::QueryOptions,
    order: bool,
}

/// Synchronous consumers lend their current result to the same history owner.
/// The source calls `clear` whenever candidates, labels, eligibility or order
/// change; the vector remains its ordinary displayed result, not a copy.
#[derive(Default)]
pub(super) struct FilterHistory {
    history: BoundedQueryHistory<FilterKey, (), ()>,
    #[cfg(test)]
    visits: usize,
}
impl FilterHistory {
    #[cfg(test)]
    pub(super) fn visits(&self) -> usize {
        self.visits
    }
    pub(super) fn clear(&mut self) {
        self.history.clear();
    }

    pub(super) fn filter(
        &mut self,
        query: &str,
        options: crate::search_pattern::QueryOptions,
        order: bool,
        results: &mut Vec<usize>,
        candidates: impl Iterator<Item = usize>,
        mut matches: impl FnMut(usize, &crate::search_pattern::Orderless) -> bool,
    ) {
        use crate::search_pattern::{Orderless, syntax::Query};
        let parsed = Query::parse(query);
        let previous = self.history.entries.last().map(|entry| &*entry.key);
        let exact = previous
            .is_some_and(|old| old.query == query && old.options == options && old.order == order);
        if exact {
            #[cfg(test)]
            {
                self.visits = 0;
            }
            return;
        }
        let narrows = previous.is_some_and(|old| {
            !old.query.is_empty()
                && old.order == order
                && parsed.refines(&Query::parse(&old.query), options, old.options)
        });
        let matcher = Orderless::from_query(&parsed, options);
        #[cfg(test)]
        let mut visits = 0;
        if narrows {
            results.retain(|index| {
                #[cfg(test)]
                {
                    visits += 1;
                }
                matches(*index, &matcher)
            });
        } else {
            results.clear();
            results.extend(candidates.filter(|index| {
                #[cfg(test)]
                {
                    visits += 1;
                }
                matches(*index, &matcher)
            }));
        }
        #[cfg(test)]
        {
            self.visits = visits;
        }
        let key = FilterKey {
            query: query.to_owned(),
            options,
            order,
        };
        let bytes = key.query.capacity();
        self.history.admit_value(key, (), (), bytes);
    }
}
/// Immutable geometry and selection captured before query work begins. Both
/// the fused first projection and later geometry-only requests use this path.
struct ProjectionRequest {
    catalog: Option<Arc<pere_core::mode::Catalog>>,
    snapshot: OwnedSnapshot,
    revision: u64,
    generation: u64,
    size: (usize, usize),
    /// Present once the window is fitted: the worker then sizes the listing
    /// for the selection its query resolves, rather than the installed one.
    listing: Option<ListingGeometry>,
    selected: Option<EntryIdentity>,
    initial: Option<PathBuf>,
}
/// Everything the entry listing's allocation depends on except its selection
/// and the query's preview placement. The installed rows and a projection
/// worker that resolves its selection before layout share this one rule.
#[derive(Clone, Copy)]
struct ListingGeometry {
    body: Rect,
    navigation: bool,
    show_root_preview: bool,
    /// Without a selection, an empty query still shows the root focused.
    starts_at_root: bool,
}
impl ListingGeometry {
    /// `selects_root` is whether the selection is the root directory, `None`
    /// without a selection. A selected root shows no preview.
    fn allocate(
        self,
        selects_root: Option<bool>,
        placement: EntryPreviewPlacement,
    ) -> super::window::EntryPreviewLayout {
        let root_selected = !self.show_root_preview && selects_root.unwrap_or(self.starts_at_root);
        if self.navigation && !root_selected {
            ResponsivePolicy::entry_preview(self.body, placement)
        } else {
            super::window::EntryPreviewLayout {
                entries: self.body,
                preview: Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
            }
        }
    }
}
impl ProjectionRequest {
    /// The listing size for the selection this query will make. Choosing it
    /// before layout keeps a selection that adds or removes the preview (the
    /// first key leaving the focused root, or clearing back to it) from
    /// laying the listing out once per size.
    fn listing_size(
        &self,
        facts: &OwnedQuery,
        permit: &WorkerPermit,
    ) -> Result<(usize, usize), String> {
        let Some(listing) = self.listing else {
            return Ok(self.size);
        };
        let selected = self.selected.as_ref().map(|value| value.path.as_path());
        let Some(resolved) = facts.query().resolved_selection(selected, permit)? else {
            return Ok(self.size);
        };
        // An initial preference replaces the provider's selection after layout.
        let selection = self.initial.clone().or(resolved);
        let root = self.snapshot.root();
        let entries = listing
            .allocate(
                selection.map(|path| path == root),
                facts.preview_placement(),
            )
            .entries;
        Ok((entries.width, entries.height))
    }
    fn prepare(self, facts: &OwnedQuery, permit: &WorkerPermit) -> Result<Prepared, String> {
        let size = self.listing_size(facts, permit)?;
        let mut projection = facts.project(
            size.1.max(1),
            size.0,
            self.selected.as_ref().map(|value| value.path.as_path()),
            self.catalog.as_deref(),
            permit,
        )?;
        if let Some(initial) = self.initial {
            projection.prefer_initial(initial);
        }
        let mut prepared =
            Prepared::new(self.revision, projection).prepare_chrome(&self.snapshot, permit)?;
        prepared.prefer_identity(self.selected.as_ref());
        prepared.generation = self.generation;
        prepared.size = Some(size);
        Ok(prepared)
    }
}
struct Queried {
    revision: u64,
    generation: u64,
    facts: OwnedQuery,
    projection_generation: u64,
    projection: Result<Retired<Prepared>, String>,
    retained_bytes: Option<usize>,
    /// When the query worker was started, before it read any file.
    searched_at: Instant,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum EntryPresentation {
    #[default]
    Navigation,
    Preview,
}

struct EntryProviderOptions {
    registry: Arc<super::keymap::registry::Registry>,
    host: Option<WindowRef>,
    presentation: EntryPresentation,
    picker: Option<super::buffer::PickerRows>,
    preview_parent: Option<OwnedSnapshot>,
    root_policy: Option<super::root_policy::RootPolicy>,
    invocation: EntryInvocation,
    pick_startup: Option<PickStartup>,
    /// The listing's initial query, typed before the first preparation.
    initial_query: String,
}

impl EntryProviderOptions {
    fn new(registry: Arc<super::keymap::registry::Registry>) -> Self {
        Self {
            registry,
            host: None,
            presentation: EntryPresentation::default(),
            picker: None,
            preview_parent: None,
            root_policy: None,
            invocation: EntryInvocation::default(),
            pick_startup: None,
            initial_query: String::new(),
        }
    }
}
#[cfg(test)]
impl Default for EntryProviderOptions {
    fn default() -> Self {
        Self::new(Arc::new(super::keymap::registry::Registry::default()))
    }
}

pub(super) struct EntryWindow {
    pub(super) dirty: u16,
    delivered_generation: u64,
    delivered_refresh_generation: u64,
    refresh_ready: Option<Result<OwnedSnapshot, String>>,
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
    /// Listing layouts started on a worker, whether fused with a query or not.
    #[cfg(test)]
    layouts_started: usize,
    collection: Option<Arc<SelectionSnapshot>>,
    pending_selection: Option<Command>,
    review_origin: Option<ReviewOrigin>,
    marks: selection::SelectionMarks,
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
    pending_preview_target: Option<PathBuf>,
    preview_hover_row: Option<usize>,
    preview_painted_ends: Vec<usize>,
    preview_painted_width: usize,
    startup_location: Option<StartupLocation>,
    tree: OutlineTree,
    click_target: Option<PathBuf>,
    pending_click_target: Option<PathBuf>,
    job: Option<WorkerJob<Retired<Prepared>>>,
    query_job: Option<WorkerJob<Queried>>,
    query_key: Option<QueryKey>,
    query_facts: Option<OwnedQuery>,
    query_history: std::cell::RefCell<QueryHistory>,
    query_session: Option<QuerySession>,
    /// Ages content refinement bases; tests advance it explicitly.
    clock: super::preview::PreviewClock,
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
    preview_parent: Option<OwnedSnapshot>,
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
    source_feedback: Option<Arc<SourceFeedback>>,
    notice_is_error: bool,
    notice_is_match_count: bool,
    show_root_preview: bool,
    presentation: EntryPresentation,
    modeline: super::modeline::ModelineCache,
    selection_work: Box<EntrySelection>,
    root_path: crate::paths::DirectoryPathLabel,
    root_segments: super::segment_targets::PathTargets,
    root_painted_end: usize,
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
    /// The modeline lighter of a pick invocation; empty otherwise.
    pick_lighter: String,
    /// A standing hint shown as the match count is, in its place, while the
    /// query is empty: what exiting does after `M-p` left a pick.
    hint: Option<&'static str>,
    root_zoomed: bool,
    keep_initial_focus: bool,
    directory_scope: Option<PathBuf>,
    scope_history: Vec<EntryScope>,
    direct_accept: Option<PathBuf>,
    /// Whether Enter on a shared stem narrows to it before accepting.
    narrows_shared_stems: bool,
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
        let source_feedback = SourceFeedback::from_snapshot(&snapshot);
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
            delivered_refresh_generation: 0,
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
            #[cfg(test)]
            layouts_started: 0,
            pending_selection: None,
            review_origin: None,
            marks: Default::default(),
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
                refresh_failure_policy: RefreshFailurePolicy::Clear,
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
                    installed: true,
                    source_feedback: source_feedback.clone(),
                }),
            }),
            snapshot,
            revision: 0,
            query: String::new(),
            input_cursor: 0,
            projection: EntryProjection {
                keyboard_start_row: 1,
                match_face: crate::faces::SEARCH_MATCH,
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
            pending_preview_target: None,
            preview_hover_row: None,
            preview_painted_ends: Vec::new(),
            preview_painted_width: 0,
            startup_location: None,
            tree: OutlineTree::new(0),
            click_target: None,
            pending_click_target: None,
            job: None,
            query_job: None,
            query_key: None,
            query_facts: None,
            query_history: std::cell::RefCell::default(),
            query_session: None,
            clock: Default::default(),
            startup_query_error: None,
            query_generation: 0,
            projection_generation: 0,
            search_options: EntrySearchOptions::default(),
            refresh: None,
            refresh_revision: 0,
            refresh_generation: 0,
            preview_rows_requested: 0,
            preview_parent: None,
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
            source_feedback,
            notice_is_error: false,
            notice_is_match_count: false,
            show_root_preview: false,
            presentation: EntryPresentation::Navigation,
            theme: crate::faces::generation(),
            pointer_generation: 0,
            pointer_presentation: Default::default(),
            root_segments: Default::default(),
            root_painted_end: 0,
            publication: publication::Evidence::new(crate::event_trace::current()),
            opening_pending: false,
            unprepared: false,
            invocation: EntryInvocation::Buffer,
            launch_retry: None,
            pick_types: None,
            pick_lighter: String::new(),
            hint: None,
            root_zoomed: false,
            keep_initial_focus: false,
            directory_scope: None,
            scope_history: Vec::new(),
            direct_accept: None,
            narrows_shared_stems: true,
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
    pub(super) fn registry(&self) -> Option<&Arc<super::keymap::registry::Registry>> {
        self.preview.registry()
    }

    pub(super) fn set_registry(&mut self, registry: Arc<super::keymap::registry::Registry>) {
        self.preview.set_registry(registry);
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
        // A peer may resize the shared query plan; stop retaining its old size.
        self.query_history.borrow_mut().clear();
        let mut next = Self::from_snapshot(
            self.buffer.source,
            self.buffer.mode,
            self.snapshot.clone(),
            self.refresh_policy,
            None,
        );
        next.set_source_layout(self.preview.source_layout());
        if let Some(registry) = self.registry() {
            next.set_registry(registry.clone());
        }
        next.buffer = self.buffer.clone();
        next.delivered_refresh_generation = self.delivered_refresh_generation;
        next.query = self.query.clone();
        next.search_options = self.search_options;
        next.directory_scope = self.directory_scope.clone();
        next.scope_history = self.scope_history.clone();
        next.narrows_shared_stems = self.narrows_shared_stems;
        next.direct_accept = None;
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
        next.preview_parent = self.preview_parent.clone();
        next.show_root_preview = self.show_root_preview;
        next.notice_is_error = self.notice_is_error;
        next.notice_is_match_count = self.notice_is_match_count;
        next.notice = self.notice.clone();
        next.source_feedback = self.source_feedback.clone();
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
    pub(super) fn hold_discovery_for_test(&mut self, held: bool) -> Option<impl Sized + use<>> {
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
        match self.source_feedback.as_deref() {
            Some(SourceFeedback::RefreshError(error)) => Some(error),
            _ => self.notice_is_error.then_some(self.notice.as_str()),
        }
    }
    fn feedback(&self) -> (&str, bool) {
        if let Some(error) = self.collection_error.as_deref() {
            (error, false)
        } else if let Some(SourceFeedback::RefreshError(error)) = self.source_feedback.as_deref() {
            (error, false)
        } else if let Some(hint) = self.hint.filter(|_| self.query.is_empty()) {
            (hint, true)
        } else if self.notice.is_empty() {
            (
                self.source_feedback
                    .as_deref()
                    .map_or_default(SourceFeedback::text),
                false,
            )
        } else {
            (
                &self.notice,
                !self.notice_is_error && self.notice_is_match_count,
            )
        }
    }
    pub(super) fn set_refresh_failure_policy(&mut self, policy: RefreshFailurePolicy) {
        Arc::get_mut(&mut self.buffer)
            .expect("unshared entry buffer")
            .refresh_failure_policy = policy;
    }
    pub(super) fn mark_initial_snapshot_as_seed(&mut self) {
        Arc::get_mut(&mut self.buffer)
            .expect("unshared entry buffer")
            .current
            .get_mut()
            .expect("entry buffer lock")
            .installed = false;
        self.unprepared = true;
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
            let pending_click_target = self.pending_click_target.take();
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
            if pending_accept {
                self.pending_click_target = pending_click_target;
            }
        }
    }

    fn projection_request(&self) -> ProjectionRequest {
        ProjectionRequest {
            catalog: self.registry().map(|registry| registry.modes.clone()),
            snapshot: self.snapshot.clone(),
            revision: self.revision,
            generation: self.projection_generation,
            size: self.size,
            listing: self
                .fitted_layout
                .map(|layout| self.listing_geometry(layout)),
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
        let definition_generation = self.selection_work.definition_generation;
        self.set_query_definition();
        let definition_changed = definition_generation != self.selection_work.definition_generation;
        self.pointer_generation = self.pointer_generation.wrapping_add(1);
        self.projection_generation = self.projection_generation.wrapping_add(1);
        self.job = None;
        self.dirty &= !ENTRY_PROJECTION;
        let domain_changed = self.query_key.as_ref().is_none_or(|key| {
            !key.same_domain(
                self.revision,
                self.refresh_policy,
                self.search_options,
                self.directory_scope.as_ref().map(|path| path.as_os_str()),
                self.review_origin
                    .as_ref()
                    .and(self.collection.as_ref())
                    .map(|s| (s.session_id, s.revision)),
            )
        });
        let changed = domain_changed
            || self
                .query_key
                .as_ref()
                .is_some_and(|key| key.query != self.query);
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
            if domain_changed {
                self.query_history.borrow_mut().clear();
            }
            let retry_unfiltered = self.startup_query_error.is_some()
                && self
                    .query_key
                    .as_ref()
                    .is_some_and(|key| key.query == self.query);
            self.query_generation = self.query_generation.wrapping_add(1);
            let retired_query = self.query_facts.take();
            if definition_changed && self.snapshot.narrows_directories() {
                self.reset_tree_focus = true;
            }
            let session_domain_changed = self.query_key.as_ref().is_some_and(|previous| {
                previous.policy != self.refresh_policy
                    || previous.directory_scope.as_deref()
                        != self.directory_scope.as_ref().map(|path| path.as_os_str())
            });
            if self.query.is_empty() || session_domain_changed {
                self.query_session = None;
            }
            if !self.query.is_empty()
                && self.query_session.is_none()
                && self.review_origin.is_none()
            {
                self.query_session = self.snapshot.start_query_session(self.refresh_policy);
            }
            let key = QueryKey {
                review: self
                    .review_origin
                    .as_ref()
                    .and(self.collection.as_ref())
                    .map(|s| (s.session_id, s.revision)),
                directory_scope: self
                    .directory_scope
                    .as_ref()
                    .map(|path| path.as_os_str().to_owned()),
                revision: self.revision,
                query: self.query.clone(),
                options: self.search_options,
                policy: self.refresh_policy,
            };
            let snapshot = self.snapshot.clone();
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
            if !retry_unfiltered {
                let cached = self.query_history.borrow().exact(&key, &self.snapshot);
                if let Some(facts) = cached {
                    self.query_job = None;
                    self.dirty &= !ENTRY_QUERY;
                    self.query_facts = Some(facts);
                    drop(retired_query);
                } else {
                    let bases =
                        self.query_history
                            .borrow()
                            .bases(&key, &snapshot, self.clock.now());
                    self.spawn_query(key, snapshot, review, query, retired_query, bases);
                    return;
                }
            } else {
                self.spawn_query(
                    key,
                    snapshot,
                    review,
                    query,
                    retired_query,
                    std::array::from_fn(|_| None),
                );
                return;
            }
        }
        let Some(facts) = self.query_facts.clone() else {
            return;
        };
        // A geometry worker may replace the cached plan with a larger one.
        // Stop retaining it before that worker can change its byte count.
        self.query_history.borrow_mut().clear();
        let request = self.projection_request();
        #[cfg(test)]
        {
            self.layouts_started += 1;
        }
        self.job = Some(WorkerJob::spawn_waking("entry-projection", move |permit| {
            request.prepare(&facts, permit).map(Retired::new)
        }));
        self.dirty |= ENTRY_PROJECTION;
    }

    fn spawn_query(
        &mut self,
        key: QueryKey,
        snapshot: OwnedSnapshot,
        review: Option<Arc<SelectionSnapshot>>,
        query: String,
        retired_query: Option<OwnedQuery>,
        bases: [Option<(Arc<QueryKey>, OwnedQuery)>; QUERY_HISTORY_ENTRIES],
    ) {
        let generation = self.query_generation;
        let session = self
            .query_session
            .as_ref()
            .map(|session| session.data.clone());
        let request = self.projection_request();
        let searched_at = self.clock.now();
        #[cfg(test)]
        {
            self.layouts_started += 1;
        }
        self.query_job = Some(WorkerJob::spawn_waking("entry-query", move |permit| {
            // Reuse this replacement worker for superseded facts rather
            // than starting a separate retirement thread on input. The
            // existing guard still owns disposal if this closure is cancelled.
            drop(retired_query);
            let cacheable = query == key.query && !query.is_empty();
            let facts: Arc<dyn EntryQuery> = if let Some(collection) = review {
                let bases = bases.each_ref().map(|base| {
                    base.as_ref()
                        .map(|(key, facts)| (key.query.as_str(), facts.query()))
                });
                Arc::new(selection::ReviewQuery::prepare_from(
                    collection, &query, &bases, permit,
                )?)
            } else {
                let bases = bases.each_ref().map(|base| {
                    base.as_ref()
                        .map(|(key, facts)| (key.query.as_str(), facts.query()))
                });
                match Arc::clone(&snapshot).prepare_scoped_from(
                    &query,
                    key.options,
                    key.directory_scope.as_deref().map(Path::new),
                    &bases,
                    session.as_deref(),
                    permit,
                )? {
                    Some(facts) => facts,
                    None => Arc::new(LegacyQuery { snapshot, query }),
                }
            };
            let facts = OwnedQuery::new(facts);
            let projection_generation = request.generation;
            let projection = request.prepare(&facts, permit).map(Retired::new);
            let retained_bytes = if cacheable && projection.is_ok() {
                facts.narrowing_retained_bytes()
            } else {
                None
            };
            Ok(Queried {
                revision: key.revision,
                generation,
                facts,
                projection_generation,
                projection,
                retained_bytes,
                searched_at,
            })
        }));
        self.dirty |= ENTRY_QUERY;
    }
    fn preview_target(&self) -> Option<Target> {
        self.preview_target_at(self.selected)
    }
    fn preview_target_at(&self, selected: usize) -> Option<Target> {
        if self.startup_location_pending() {
            return None;
        }
        let row = &self.projection.rows[*self.selectable.get(selected)?];
        let (path, directory) = row.target.as_ref()?;
        if !self.show_root_preview && *directory && path == self.snapshot.root() {
            return None;
        }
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
                    snapshot: self.snapshot.clone(),
                })),
            })
        } else {
            Some(Target {
                key: (path.clone(), None),
                landing: (selected == self.selected)
                    .then(|| self.active_startup_location())
                    .flatten()
                    .map(|location| location.hint.clone())
                    .or_else(|| row.location.clone())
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
    /// The adapter supplies candidate identities; Preview owns admission,
    /// preparation, cancellation and bounded retention.
    pub(super) fn cancel_preview_prefetch(&mut self) {
        self.preview.cancel_prefetch();
    }

    pub(super) fn prefetch_preview_after_present(&mut self) -> bool {
        self.preview.set_prefetch_generation([
            self.revision,
            self.query_generation,
            self.projection_generation,
        ]);
        if !self.previewing
            || self.presentation == EntryPresentation::Preview
            || self.pending_rows()
        {
            self.preview.cancel_prefetch();
            return false;
        }
        let neighbours = if self.preview.needs_prefetch() {
            [
                self.selected
                    .checked_sub(1)
                    .and_then(|index| self.preview_target_at(index)),
                self.selected
                    .checked_add(1)
                    .and_then(|index| self.preview_target_at(index)),
            ]
        } else {
            [None, None]
        };
        self.preview.prefetch_after_present(neighbours);
        if self.preview.prefetch_pending() {
            self.dirty |= ENTRY_PREVIEW;
        }
        self.preview.prefetch_pending()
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
        self.preview.set_prefetch_generation([
            self.revision,
            self.query_generation,
            self.projection_generation,
        ]);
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
                    .push_str(&pere_text::sanitize_label_owned(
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
    pub(super) fn modeline_icon(&self) -> pere_core::mode::Icon {
        let (path, directory) = self
            .selected_target()
            .map_or((self.root(), true), |(path, directory)| {
                (path.as_path(), *directory)
            });
        self.registry()
            .expect("entry belongs to a session")
            .modes
            .listing_icon(path, directory)
    }

    pub(super) fn modeline_resource_path(&self) -> Option<&Path> {
        self.selected_target()
            .map(|(path, _)| path.as_path())
            .or_else(|| Some(self.root()))
            .filter(|path| path.is_absolute())
    }

    pub(super) fn modeline_cache(&mut self) -> &mut super::ModelineCache {
        &mut self.modeline
    }

    pub(super) fn modeline_pointer_action(
        &self,
        command: Command,
        column: usize,
    ) -> Option<Action> {
        if command != Command::ModelineOpenPath {
            return None;
        }
        Some(match self.modeline.target(column) {
            Some(target) if target.is_directory && target.directory != self.root() => {
                Action::Root(target.directory.clone())
            }
            _ => Action::Handled,
        })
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
                label: self.search_options.kinds.prompt(),
                query: &self.query,
                cursor_byte: self.input_cursor,
                label_face: crate::faces::DIRECTORY_SEARCH_PROMPT,
                suppressed_attrs: pere_render::Face::UNDERLINE,
            },
        )
    }
    pub(super) fn minibuffer_notice(&self) -> Option<super::window::MinibufferNotice<'_>> {
        if !self.headerless() {
            return None;
        }
        let (text, is_match_count) = self.feedback();
        if text.is_empty() {
            return None;
        }
        Some(super::window::MinibufferNotice {
            text,
            fit: if is_match_count {
                super::window::NoticeFit::WholeParts
            } else {
                super::window::NoticeFit::Clip
            },
            // Occupied query columns include the cursor cell at the end.
            query_gap: if is_match_count { 9 } else { 2 },
            face: if is_match_count {
                crate::faces::DIRECTORY_SEARCH_COUNT
            } else {
                crate::faces::SEARCH_RESULT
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
        self.listing_geometry(layout).allocate(
            self.selected_target()
                .map(|(path, directory)| *directory && path == self.snapshot.root()),
            self.preview_placement,
        )
    }
    fn listing_geometry(&self, layout: FrameLayout) -> ListingGeometry {
        ListingGeometry {
            body: layout.rects.body,
            navigation: self.presentation == EntryPresentation::Navigation,
            show_root_preview: self.show_root_preview,
            starts_at_root: self.query.is_empty() && self.snapshot.initial_selection().is_some(),
        }
    }
    fn root_row_text(
        path: &crate::paths::DirectoryPathLabel,
        icon: pere_core::mode::Icon,
        segments: &super::segment_targets::PathTargets,
    ) -> String {
        let mut row = format!(
            "{}{}{} \x1b[22m",
            crate::faces::OUTLINE_PATH,
            icon.face,
            icon.glyph
        );
        let text = &path.text;
        let hovered = segments.hover.and_then(|i| segments.targets.get(i));
        let append = |part: &str, offset: usize, row: &mut String| {
            if let Some(target) = hovered {
                super::segment_targets::append_bold_segment(row, part, offset, target);
            } else {
                row.push_str(part);
            }
        };
        let start = super::visible_width(icon.glyph) + 1;
        if let Some(span) = &path.project {
            append(&text[..span.start], start, &mut row);
            row.push_str(crate::faces::DIRECTORY_PROJECT_ROOT.ansi);
            row.push_str("\x1b[22m");
            append(
                &text[span.clone()],
                start + super::visible_width(&text[..span.start]),
                &mut row,
            );
            row.push_str("\x1b[0m");
            row.push_str(icon.face.ansi);
            row.push_str("\x1b[22m");
            append(
                &text[span.end..],
                start + super::visible_width(&text[..span.end]),
                &mut row,
            );
        } else {
            append(text, start, &mut row);
        }
        if !text.ends_with('/') {
            row.push('/');
        }
        row.push_str("\x1b[0m");
        row
    }

    pub(super) fn root_segment_hover(&mut self, column: Option<usize>) -> bool {
        if !self.root_segments.hover_at(column) {
            return false;
        }
        let icon = self.buffer.mode.icon().in_listing();
        if let Some(row) = self.projection.rows.first_mut() {
            row.text = Self::root_row_text(&self.root_path, icon, &self.root_segments);
        }
        true
    }

    pub(super) fn root_painted_end(&self) -> usize {
        self.root_painted_end
    }

    pub(super) fn root_segment(&self, column: usize) -> Option<&Path> {
        self.root_segments
            .target(column)
            .filter(|target| target.is_directory)
            .map(|target| target.directory.as_path())
    }

    pub(super) fn root_row_at(&self, row: usize, viewport: TreeViewport) -> bool {
        self.presentation == EntryPresentation::Navigation
            && !self.snapshot.narrows_directories()
            && self.tree.row_at(row, viewport, self.projection.rows.len()) == Some(0)
            && self
                .projection
                .rows
                .first()
                .and_then(|row| row.target.as_ref())
                .is_some_and(|(path, directory)| *directory && path == self.snapshot.root())
    }

    fn install_projection(&mut self, mut prepared: Prepared) {
        if let Some(path) = self.pending_preview_target.as_ref() {
            if prepared.projection.selected.as_ref() != Some(path) && !self.query.is_empty() {
                self.query.clear();
                self.input_cursor = 0;
                self.schedule();
                return;
            }
            self.pending_preview_target = None;
        }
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
        self.clear_preview_row_hover();
        self.preview_painted_ends.clear();
        self.preview_painted_ends
            .resize(prepared.projection.rows.len(), 0);
        self.root_segments.targets.clear();
        self.root_segments.hover = None;
        if self.presentation == EntryPresentation::Navigation
            && !self.snapshot.narrows_directories()
            && let Some(row) = prepared.projection.rows.first_mut().filter(|row| {
                row.level == 0
                    && row
                        .target
                        .as_ref()
                        .is_some_and(|(path, directory)| *directory && path == self.snapshot.root())
            })
        {
            let icon = self.buffer.mode.icon().in_listing();
            let shift = self.root_path.text[..self.root_path.basename_start]
                .chars()
                .count();
            for (start, end) in &mut row.highlights {
                *start += shift;
                *end += shift;
            }
            // C1001 owns segment layout and hover painting for both chrome surfaces.
            let start = super::visible_width(icon.glyph) + 1;
            super::segment_targets::path_layout(
                &self.root_path.text,
                &self.root_path.text,
                self.snapshot.root(),
                start,
                true,
                &mut self.root_segments.targets,
            );
            row.text = Self::root_row_text(&self.root_path, icon, &self.root_segments);
        }
        self.notice_is_error = false;
        self.notice_is_match_count = false;
        self.pointer_generation = self.pointer_generation.wrapping_add(1);
        self.preferred_target = None;
        self.reset_tree_focus = false;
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
        self.refresh_selection_status();
        self.publication.accept_rows(accepted_generation);
        // The installed rows own the listing size they were laid out at; only
        // an allocation that differs from it needs another projection.
        if let Some(size) = prepared.size {
            self.size = size;
        }
        if let Some(layout) = self.fitted_layout
            && self.adopt_geometry(layout)
        {
            // A new selection may add a preview and change the listing's
            // width. This projection continues the accepted query; polling
            // has no ambient input context from which to reconstruct it.
            self.schedule_for(context, reason);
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
                self.query_facts.as_ref().map_or_default(OwnedQuery::status),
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
        if let Some(SourceFeedback::Notice(source)) = self.source_feedback.as_deref() {
            if !self.notice.is_empty() {
                self.notice.insert_str(0, " · ");
            }
            self.notice.insert_str(0, source);
            self.notice_is_match_count = false;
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
            Ok(snapshot) => {
                shared.source_feedback = SourceFeedback::from_snapshot(&snapshot);
                shared.snapshot = snapshot;
            }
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
        let feedback_changed = match (&self.source_feedback, &shared.source_feedback) {
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            (None, None) => false,
            _ => true,
        };
        self.source_feedback = shared.source_feedback.clone();
        let refresh_changed = shared.refresh_generation != self.delivered_refresh_generation;
        self.delivered_refresh_generation = shared.refresh_generation;
        self.delivered_generation = generation;
        if self.collection.is_some() {
            self.dirty |= ENTRY_COLLECTION;
        }
        drop(shared);
        if feedback_changed || refresh_changed {
            self.query_history.borrow_mut().clear();
            if refresh_changed {
                self.query_session = None;
            }
        }
        let Some((revision, snapshot, policy, context, reason)) = update else {
            return feedback_changed;
        };
        self.query_history.borrow_mut().clear();
        self.revision = revision;
        self.snapshot = snapshot;
        self.refresh_policy = policy;
        if reason == publication::Reason::Refresh {
            self.unprepared = false;
        }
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
            let theme = crate::faces::generation();
            if self.theme != theme {
                self.theme = theme;
                self.schedule();
                changed = true;
            }
        }
        if dirty & ENTRY_REFRESH != 0 {
            if self.refresh_ready.is_none()
                && let Some(result) = self.refresh.as_ref().and_then(WorkerJob::poll)
            {
                self.refresh_ready = Some(result);
            }
            if self.refresh_ready.is_some() {
                let buffer = self.buffer.clone();
                let mut resume_metadata = false;
                if let Ok(mut shared) = buffer.current.try_lock() {
                    if shared.revision == self.refresh_revision
                        && shared.refresh_generation == self.refresh_generation
                    {
                        match self.refresh_ready.take().expect("retained refresh") {
                            Ok(snapshot) => {
                                shared.revision += 1;
                                shared.revision_context = self
                                    .refresh
                                    .as_ref()
                                    .and_then(WorkerJob::initiating_context);
                                shared.revision_reason = publication::Reason::Refresh;
                                shared.source_feedback = SourceFeedback::from_snapshot(&snapshot);
                                shared.snapshot = snapshot;
                                shared.policy = self.refresh_policy;
                                shared.installed = true;
                            }
                            Err(error) => {
                                shared.source_feedback =
                                    Some(Arc::new(SourceFeedback::RefreshError(error)));
                                if self.buffer.refresh_failure_policy == RefreshFailurePolicy::Clear
                                    || !shared.installed
                                {
                                    self.cancel_accept();
                                    self.clear_query_results();
                                } else {
                                    resume_metadata = true;
                                }
                            }
                        }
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
                };
                if resume_metadata && self.metadata_job.is_none() {
                    self.metadata_path = None;
                    self.select_metadata();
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
                        if queried.projection.is_ok() && self.refresh.is_none() {
                            if let (Some(key), Some(bytes)) =
                                (self.query_key.clone(), queried.retained_bytes)
                            {
                                self.query_history.borrow_mut().admit(
                                    key,
                                    &self.snapshot,
                                    queried.searched_at,
                                    queried.facts.clone(),
                                    bytes,
                                );
                            } else {
                                self.query_history.borrow_mut().clear();
                            }
                        }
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
            if self.pending_rows() && self.preview.prefetch_pending() {
                self.preview.cancel_prefetch();
            }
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
        if self.preview.waiting() || self.preview.prefetch_pending() {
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
        self.pointer_generation = self.pointer_generation.wrapping_add(1);
        self.projection = EntryProjection {
            keyboard_start_row: 0,
            match_face: crate::faces::SEARCH_MATCH,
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
        self.clear_preview_row_hover();
        self.dirty |= ENTRY_PREVIEW;
        TreeWindow {
            tree: &mut self.tree,
            entries: &self.projection,
            height: self.size.1,
        }
        .scroll(amount);
    }
    pub(super) fn restore_preview_rows(&mut self, saved: super::motion::WindowRows) {
        self.clear_preview_row_hover();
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
        // Painted rows lose their pointer authority with the installed rows.
        self.pointer_generation = self.pointer_generation.wrapping_add(1);
        let old = std::mem::replace(
            &mut self.projection,
            EntryProjection {
                keyboard_start_row: 1,
                match_face: crate::faces::SEARCH_MATCH,
                rows: Vec::new(),
                matched: 0,
                partial: false,
                overflow: false,
                selected: None,
            },
        );
        retire(old);
        self.refresh_selection_status();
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
        self.query_history.borrow_mut().clear();
        self.dirty |= ENTRY_REFRESH;
        self.refresh_revision = revision;
        self.refresh_generation = generation;
        self.preview_rows_requested = rows;
        let root = self.root().to_owned();
        let source = self.buffer.source;
        let policy = self.refresh_policy;
        let parent = self.preview_parent.clone();
        self.refresh = Some(WorkerJob::spawn_waking(
            "entry-preview-rows",
            move |permit| {
                load_entry_preview(source, parent.as_ref(), &root, policy, rows, permit)
                    .map(OwnedSnapshot::new)
            },
        ));
        true
    }
    fn refresh(&mut self, policy: EntryPolicy) {
        self.notice_is_error = false;
        self.notice_is_match_count = false;
        let Some((revision, generation, installed)) =
            self.buffer.current.try_lock().ok().map(|mut shared| {
                shared.discovery = None;
                shared.discovery_error = None;
                shared.refresh_generation += 1;
                self.buffer
                    .generation
                    .fetch_add(1, std::sync::atomic::Ordering::Release);
                (shared.revision, shared.refresh_generation, shared.installed)
            })
        else {
            self.notice = "Refresh busy; try again".to_owned();
            return;
        };
        self.refresh_ready = None;
        self.query_history.borrow_mut().clear();
        self.query_session = None;
        self.preview_parent = None;
        self.dirty |= ENTRY_REFRESH | ENTRY_BUFFER_REVISION;
        if self.collection.is_some() {
            self.dirty |= ENTRY_COLLECTION;
        }
        self.dirty &= !ENTRY_DISCOVERY;
        self.clear_selection_intents();
        self.pointer_generation = self.pointer_generation.wrapping_add(1);
        self.unprepared = !installed;
        if self.buffer.refresh_failure_policy == RefreshFailurePolicy::Clear || !installed {
            self.dirty &= !(ENTRY_QUERY | ENTRY_PROJECTION | ENTRY_METADATA);
            self.job = None;
            self.query_job = None;
            self.query_key = None;
            self.query_facts = None;
            self.metadata_job = None;
            self.metadata_path = None;
        }
        self.refresh_policy = policy;
        self.refresh_revision = revision;
        self.refresh_generation = generation;
        self.preview_rows_requested = 0;
        let root = self.root().to_owned();
        let source = self.buffer.source;
        self.refresh = Some(WorkerJob::spawn_waking("entry-refresh", move |permit| {
            source.load(&root, policy, permit).map(OwnedSnapshot::new)
        }));
        if self.buffer.refresh_failure_policy == RefreshFailurePolicy::Clear {
            self.notice = "Refreshing…".to_owned();
        }
        self.cancel_accept();
    }
    pub(super) fn projects_only(&self) -> bool {
        self.search_options.projects_only
    }
    /// Choose whether Enter on a shared stem narrows to it first (the default)
    /// or accepts it at once.
    pub(super) fn set_shared_stem_narrowing(&mut self, narrows: bool) {
        self.narrows_shared_stems = narrows;
    }
    /// Accept the focused directory; `narrow` first narrows a shared stem.
    fn accept_directory(&mut self, narrow: bool) -> Action {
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
            || !narrow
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

    pub(super) fn command_with_key(&mut self, command: Command, key: Option<KeyEvent>) -> Action {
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

    /// A command in the selected window: its selection commands, a click on
    /// the modeline path, then its own commands. The caller collects
    /// [`Self::frame_work`] afterwards.
    pub(super) fn window_command(
        &mut self,
        command: Command,
        key: Option<KeyEvent>,
        pointer_column: Option<usize>,
        session: Option<&mut SelectionSession>,
    ) -> Action {
        if self.selection_command(command, session) {
            return Action::Handled;
        }
        pointer_column
            .and_then(|column| self.modeline_pointer_action(command, column))
            .unwrap_or_else(|| self.command_with_key(command, key))
    }

    fn command_operation(&self, command: Command) -> Option<EntryOperation> {
        self.command_capabilities().operation(command)
    }

    pub(super) fn command_capabilities(&self) -> EntryCapabilities {
        EntryCapabilities {
            narrows_directories: self.snapshot.narrows_directories(),
        }
    }

    fn apply_command_with_key(&mut self, command: Command, key: Option<KeyEvent>) -> Action {
        if command != Command::MenuAccept {
            self.direct_accept = None;
        }
        let Some(operation) = self.command_operation(command) else {
            return Action::Pass;
        };
        match operation {
            EntryOperation::SelectRow => return Action::Handled,
            EntryOperation::NextMatch => {
                self.step_match(true);
            }
            EntryOperation::PreviousMatch => {
                self.step_match(false);
            }
            EntryOperation::Search => {
                self.previewing = true;
                self.select_preview();
            }
            EntryOperation::Edit => {
                let had_query = !self.query.is_empty();
                if command == Command::InputSelfInsert && key.is_none() {
                    return Action::Pass;
                }
                let edit =
                    edit_search_query(&mut self.query, &mut self.input_cursor, Some(command), key);
                if edit == QueryEdit::Changed {
                    self.pending_preview_target = None;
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
            EntryOperation::Next => {
                self.step(1, false);
            }
            EntryOperation::Previous => {
                self.step(-1, false);
            }
            EntryOperation::NextWrap => {
                self.step(1, true);
            }
            EntryOperation::PreviousWrap => {
                self.step(-1, true);
            }
            EntryOperation::Start => {
                self.select_endpoint(false);
            }
            EntryOperation::End => {
                self.select_endpoint(true);
            }
            EntryOperation::PageDown => {
                self.page(1, self.size.1);
            }
            EntryOperation::PageUp => {
                self.page(-1, self.size.1);
            }
            EntryOperation::Close => {
                self.clear_selection_intents();
                self.cancel_accept();
                return Action::Pass;
            }
            EntryOperation::Parent if self.snapshot.narrows_directories() => {
                self.restore_directory_scope();
            }
            EntryOperation::Projects => {
                self.search_options.projects_only.toggle();
                self.cancel_accept();
                self.schedule();
            }
            EntryOperation::Parent => {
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
            EntryOperation::ToggleRoot => {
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
            EntryOperation::Refresh => {
                if self.unprepared
                    && let Some(launch) = self.launch_retry()
                {
                    return Action::RetryLauncher(launch, self.refresh_policy);
                }
                self.refresh(self.refresh_policy);
            }
            EntryOperation::Hidden => {
                let mut policy = self.refresh_policy;
                policy.hidden.toggle();
                if self.unprepared
                    && let Some(launch) = self.launch_retry()
                {
                    self.refresh_policy = policy;
                    return Action::RetryLauncher(launch, policy);
                }
                self.refresh(policy);
            }
            EntryOperation::Ignore => {
                let mut policy = self.refresh_policy;
                policy.no_ignore.toggle();
                if self.unprepared
                    && let Some(launch) = self.launch_retry()
                {
                    self.refresh_policy = policy;
                    return Action::RetryLauncher(launch, policy);
                }
                self.refresh(policy);
            }
            EntryOperation::ContentScope => {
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
            EntryOperation::ContentView => {
                self.search_options.occurrences.toggle();
                self.cancel_accept();
                self.schedule();
            }
            EntryOperation::CycleKinds => {
                self.search_options.kinds = self.search_options.kinds.cycled();
                self.cancel_accept();
                self.schedule();
            }
            EntryOperation::Accept | EntryOperation::OpenListing => {
                // The same first-click identity gates immediate and replayed
                // acceptance. Pending rows defer this check until they install.
                if !self.pending_rows()
                    && let Some(target) = self.pending_click_target.take()
                {
                    let Some(index) = self.selectable_path_index(&target, false) else {
                        self.pending_accept = false;
                        return Action::Handled;
                    };
                    if index != self.selected {
                        self.select_index(index);
                        if self.pending_rows() {
                            self.pending_click_target = Some(target);
                        }
                    }
                }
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
                    return self.accept_directory(
                        self.narrows_shared_stems && matches!(operation, EntryOperation::Accept),
                    );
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
        self.pending_click_target = None;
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
    pub(super) fn preview_row_hover(
        &mut self,
        row: usize,
        column: usize,
        layout: FrameLayout,
    ) -> bool {
        let next = self.preview_row_at(row, column, layout);
        super::segment_targets::update(&mut self.preview_hover_row, next)
    }

    pub(super) fn clear_preview_row_hover(&mut self) -> bool {
        super::segment_targets::update(&mut self.preview_hover_row, None)
    }

    pub(super) fn hover_preview_row(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        serial: Option<u64>,
    ) -> bool {
        self.preview.hover(mouse, serial)
    }

    /// Resolve a real listing row, excluding empty space and omission rows.
    fn preview_row_at(&self, row: usize, column: usize, layout: FrameLayout) -> Option<usize> {
        if self.presentation != EntryPresentation::Preview {
            return None;
        }
        let rect = self.allocations(layout).entries;
        let local_column = column.checked_sub(rect.x)?;
        if local_column >= rect.width {
            return None;
        }
        let index = self.tree.row_at(
            row,
            TreeViewport {
                body_start: rect.y,
                height: rect.height,
                width: rect.width,
            },
            self.projection.rows.len(),
        )?;
        let entry = self.projection.rows.get(index)?;
        entry.target.as_ref()?;
        let end = *self.preview_painted_ends.get(index)?;
        super::segment_targets::hit_painted(local_column, end, [(0, rect.width, index)])
    }

    pub(super) fn preview_row_target(
        &self,
        row: usize,
        column: usize,
        layout: FrameLayout,
    ) -> Option<&Path> {
        let index = self.preview_row_at(row, column, layout)?;
        self.projection.rows[index]
            .target
            .as_ref()
            .map(|target| target.0.as_path())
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
    fn selectable_path_index(&self, path: &Path, matched_only: bool) -> Option<usize> {
        self.selectable.iter().position(|row| {
            let entry = &self.projection.rows[*row];
            (!matched_only || entry.matched)
                && entry.target.as_ref().is_some_and(|target| target.0 == path)
        })
    }
    pub(super) fn select_preview_row(
        &mut self,
        row: usize,
        column: usize,
        serial: Option<u64>,
    ) -> bool {
        let Some(path) = self.preview.pointer_target(row, column, serial) else {
            return false;
        };
        if let Some(index) = self.selectable_path_index(&path, true) {
            self.select_index(index);
        } else {
            self.pending_preview_target = Some(path.clone());
            self.preferred_target = Some(EntryIdentity {
                path,
                location: None,
                matched: true,
            });
            self.cancel_accept();
            self.schedule();
        }
        true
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
        let Some(session) = nav.primary.selections(&mut nav.selections) else {
            self.pick_notice(
                "Preview collection is unavailable with --single; use RET to accept the focused result".to_owned(),
            );
            return Ok(true);
        };
        let source = mark.source_mark();
        let Some((candidate, line_column)) = source.exact.as_ref().and_then(|position| {
            let line_column = position.resource().line_column(position.byte());
            Candidate::from_literal(&mark.path, position).map(|candidate| (candidate, line_column))
        }) else {
            self.pick_notice(
                "This preview position has no exact physical source location".to_owned(),
            );
            return Ok(true);
        };
        let Some(admitted) = self.admit_pick(&candidate) else {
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
        };
        let line_column = line_column.filter(|_| Arc::ptr_eq(&admitted, &candidate));
        self.collect_preview_candidate(admitted, line_column, session);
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
    #[cfg(test)]
    pub(super) fn pointer_rows_ready(&self) -> bool {
        !self.pending_rows()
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
        cell: (usize, usize),
        viewport: TreeViewport,
        now: std::time::Instant,
    ) -> bool {
        let Some(row) = self
            .tree
            .row_at(cell.1, viewport, self.projection.rows.len())
        else {
            return false;
        };
        let Ok(index) = self.selectable.binary_search(&row) else {
            return false;
        };
        self.tree
            .click(cell, viewport, self.projection.rows.len(), now, true);
        self.click_target = self.projection.rows[row]
            .target
            .as_ref()
            .map(|target| target.0.clone());
        self.select_index(index);
        true
    }
    pub(super) fn pointer_double_click(
        &mut self,
        cell: (usize, usize),
        now: std::time::Instant,
    ) -> Option<PathBuf> {
        let target = self.click_target.take();
        self.tree.double_click(cell, now, true)?;
        self.tree.cursor = self.selectable.get(self.selected).copied().unwrap_or(0);
        // The detector's row may belong to an older projection. Only the
        // retained path may authorize acceptance in the current one.
        target
    }
    pub(super) fn accept_pointer_target(&mut self, target: PathBuf) -> Action {
        self.pending_click_target = Some(target);
        self.named_command(Command::MenuAccept)
    }
    pub(super) fn draw(&mut self, canvas: &mut Canvas, layout: FrameLayout) -> io::Result<()> {
        if self.presentation == EntryPresentation::Navigation {
            canvas.without_attributes(pere_render::Face::UNDERLINE, |canvas| {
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
                // A headerless surface shows its feedback on the prompt row.
                .unwrap_or_else(|| {
                    if self.headerless() {
                        ""
                    } else {
                        self.feedback().0
                    }
                }),
            layout.rects.header.width,
        );
        let mut rows = canvas.region(pair.entries);
        let has_selection = self.selected_target().is_some();
        let root_repainted = self.tree.top == 0 && rows.paints(0);
        if self.preview_painted_width != pair.entries.width {
            self.preview_painted_ends.fill(0);
            self.preview_painted_width = pair.entries.width;
        }
        let first_painted = self.tree.draw_recording(
            &selection::MarkedRows {
                rows: &self.projection,
                marks: &self.marks,
                collection: self.collection.as_deref(),
            },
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
                    if self.root_segments.targets.is_empty() {
                        TreeSelection::Marker
                    } else {
                        TreeSelection::MarkerPlainRoot
                    }
                } else {
                    TreeSelection::None
                },
            },
            |row, end| {
                if end > 0
                    && let Some(painted) = self.preview_painted_ends.get_mut(row)
                {
                    *painted = end;
                }
            },
        );
        if let Some((row, entry)) = self.preview_hover_row.and_then(|index| {
            let row = index.checked_sub(self.tree.top)?;
            (row < pair.entries.height)
                .then(|| (row, self.projection.rows.get(index)))
                .and_then(|(row, entry)| entry.map(|entry| (row, entry)))
        }) {
            rows.patch(
                row,
                0,
                super::visible_width(&entry.text).min(pair.entries.width),
                super::canvas::Patch::face(&crate::faces::BOLD),
            );
        }
        if root_repainted {
            self.root_painted_end = first_painted
                .filter(|(row, _)| *row == 0)
                .map_or_default(|(_, end)| end);
        }
        if self.presentation == EntryPresentation::Navigation {
            self.preview.draw_allocated(
                canvas,
                layout,
                Self::preview_allocation_for(pair.preview, pair.entries),
            )?;
        }
        let rect = layout.rects.modeline;
        let resource_path = self
            .selectable
            .get(self.selected)
            .and_then(|row| self.projection.rows[*row].target.as_ref())
            .map(|(path, _)| path.as_path())
            .unwrap_or_else(|| self.snapshot.root());
        let icon = self.modeline_icon();
        let status = self.modeline.text_with_options(
            Self::label(&self.selection_label, &self.selection_work.chrome.root),
            self.buffer.mode,
            rect.width,
            super::modeline::ModelineOptions {
                icon: Some(icon),
                details: Self::details(&self.collection_status, &self.metadata_details),
                show_major_mode_name: false,
                minor: &self.pick_lighter,
                resource_path: Some(resource_path),
                ..super::modeline::ModelineOptions::default()
            },
        );
        let mut bar = canvas.region(rect);
        bar.patch(
            0,
            0,
            rect.width,
            super::canvas::Patch::face(&crate::faces::MODELINE_BAR),
        );
        bar.text(0, 0, status, rect.width);
        if !layout.active {
            bar.patch(
                0,
                0,
                rect.width,
                super::canvas::Patch::face(&crate::faces::MODELINE_INACTIVE),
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
        self.pending_preview_target = None;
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
        self.pending_preview_target = None;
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
/// Immutable command facts for an entry window, safe to retain during discovery.
#[derive(Clone, Copy)]
pub(crate) struct EntryCapabilities {
    narrows_directories: bool,
}

impl EntryCapabilities {
    /// A host that narrows to directories, as the zoxide menu does.
    #[cfg(test)]
    pub(crate) const NARROWING: Self = Self {
        narrows_directories: true,
    };

    fn operation(self, command: Command) -> Option<EntryOperation> {
        Some(match command {
            Command::EntrySelectRow | Command::EntrySelectOrAcceptRow => EntryOperation::SelectRow,
            Command::EntryNextMatch | Command::IsearchForward => EntryOperation::NextMatch,
            Command::EntryPreviousMatch | Command::IsearchReverse => EntryOperation::PreviousMatch,
            Command::EntrySearch | Command::SearchHeadings => EntryOperation::Search,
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
            | Command::InputDeleteForward => EntryOperation::Edit,
            Command::MenuNext | Command::LineDown => EntryOperation::Next,
            Command::MenuPrevious | Command::LineUp => EntryOperation::Previous,
            Command::MenuNextWrap => EntryOperation::NextWrap,
            Command::MenuPreviousWrap => EntryOperation::PreviousWrap,
            Command::SelectionStart | Command::Start => EntryOperation::Start,
            Command::SelectionEnd | Command::End => EntryOperation::End,
            Command::HalfPageDown | Command::PageDown => EntryOperation::PageDown,
            Command::HalfPageUp => EntryOperation::PageUp,
            Command::BuryBuffer | Command::KillBuffer => EntryOperation::Close,
            Command::EntryParent => EntryOperation::Parent,
            Command::ZoxideProjects if self.narrows_directories => EntryOperation::Projects,
            Command::EntryToggleRoot => EntryOperation::ToggleRoot,
            Command::EntryRefresh => EntryOperation::Refresh,
            Command::EntryHidden => EntryOperation::Hidden,
            Command::EntryIgnore => EntryOperation::Ignore,
            Command::EntryContentScope => EntryOperation::ContentScope,
            Command::EntryContentView => EntryOperation::ContentView,
            Command::EntryCycleKinds if !self.narrows_directories => EntryOperation::CycleKinds,
            Command::MenuAccept => EntryOperation::Accept,
            Command::ZoxideOpenListing if self.narrows_directories => EntryOperation::OpenListing,
            _ => return None,
        })
    }

    pub(super) fn cancels_hosted(command: Command) -> bool {
        matches!(
            command,
            Command::MenuCancel | Command::BuryBuffer | Command::KillBuffer | Command::Quit
        )
    }

    pub(super) fn supports_hosted(self, command: Command) -> bool {
        if Self::cancels_hosted(command) {
            return true;
        }
        match self.operation(command) {
            Some(EntryOperation::Close | EntryOperation::ToggleRoot) | None => false,
            Some(EntryOperation::Parent) => self.narrows_directories,
            Some(EntryOperation::Edit) if command == Command::InputSelfInsert => false,
            Some(_) => true,
        }
    }
}

#[derive(Clone, Copy)]
enum EntryOperation {
    SelectRow,
    NextMatch,
    PreviousMatch,
    Search,
    Edit,
    Next,
    Previous,
    NextWrap,
    PreviousWrap,
    Start,
    End,
    PageDown,
    PageUp,
    Close,
    Parent,
    Projects,
    OpenListing,
    ToggleRoot,
    Refresh,
    Hidden,
    Ignore,
    ContentScope,
    ContentView,
    CycleKinds,
    Accept,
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
    snapshot: OwnedSnapshot,
}
impl TargetPreparation for EntryPreparation {
    fn identity(&self) -> PreparationIdentity {
        // This auxiliary preview belongs to one entry window: its shared
        // buffer advances the revision whenever it publishes new facts.
        PreparationIdentity {
            producer: self.mode.name,
            revision: self.revision,
            options: u64::from(self.policy.hidden) | (u64::from(self.policy.no_ignore) << 1),
        }
    }
    fn prepare(&self, permit: &WorkerPermit, request: &Request) -> Result<Buffer, String> {
        prepare_entry_preview_with_parent(
            self.source,
            self.mode,
            &self.root,
            self.policy,
            request,
            Some(self.snapshot.clone()),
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
    prepare_entry_preview_with_parent(source, mode, root, policy, request, None, permit)
}

fn prepare_entry_preview_with_parent(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    root: &Path,
    policy: EntryPolicy,
    request: &Request,
    parent: Option<OwnedSnapshot>,
    permit: &WorkerPermit,
) -> Result<Buffer, String> {
    let options = EntryProviderOptions {
        presentation: EntryPresentation::Preview,
        picker: Some(request.picker),
        preview_parent: parent,
        ..EntryProviderOptions::new(request.registry.clone())
    };
    let size = ScreenSize {
        width: request.width,
        height: request.height,
    };
    let (_, buffer) = prepare_entry_provider(source, mode, root, policy, options, size, permit)?;
    Ok(buffer)
}

/// One preview loader selects retained subtree facts or the normal bounded scan.
fn load_entry_preview(
    source: &'static dyn EntrySource,
    parent: Option<&OwnedSnapshot>,
    root: &Path,
    policy: EntryPolicy,
    rows: usize,
    permit: &WorkerPermit,
) -> Result<Arc<dyn EntrySnapshot>, String> {
    if source.reuse_preview_facts()
        && let Some(parent) = parent
        && let Some(snapshot) = Arc::clone(parent).retained_preview(root, rows, permit)?
    {
        return Ok(snapshot);
    }
    source.load_preview(root, policy, rows, permit)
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
                snapshot: load_entry_preview(
                    source,
                    options.preview_parent.as_ref(),
                    root,
                    policy,
                    budget,
                    permit,
                )?,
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
    if !query_text.is_empty() {
        entries.query_session = entries.snapshot.start_query_session(entries.refresh_policy);
    }
    let session = entries
        .query_session
        .as_ref()
        .map(|session| session.data.clone());
    let (query, query_error) = match permit.trace_task("entry-query-facts", || {
        Arc::clone(&entries.snapshot).prepare_scoped_from(
            &query_text,
            options,
            entries.directory_scope.as_deref(),
            &[],
            session.as_deref(),
            permit,
        )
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
            Some(&entries.registry().expect("assembled session context").modes),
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
        review: None,
        directory_scope: entries
            .directory_scope
            .as_ref()
            .map(|path| path.as_os_str().to_owned()),
        revision: 0,
        query: query_text,
        options,
        policy,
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
    initial_root: Option<&Path>,
    size: ScreenSize,
    permit: &WorkerPermit,
) -> Result<(Option<super::root_policy::RootPolicy>, EntryLoad), String> {
    let root_policy = permit.trace_task("entry-roots", || {
        source.navigation_roots(file_location, navigation, permit)
    })?;
    let root = initial_root.unwrap_or_else(|| {
        root_policy.as_ref().map_or_else(
            || file_location.parent().unwrap_or(Path::new(".")),
            |policy| policy.initial_root(),
        )
    });
    let load = permit.trace_task("entry-load", || {
        source.load_navigation(root, EntryPolicy::default(), size.height.max(1), permit)
    })?;
    Ok((root_policy, load))
}

/// Speculation retains a provisional factory product, never a live window.
/// Private discovery and metadata jobs are cancelled before the ticket is kept;
/// a foreground fresh load supplies their authoritative replacements.
pub(super) fn prepare_speculative_project(
    registry: Arc<super::keymap::registry::Registry>,
    file_location: &Path,
    navigation: Option<&crate::resource::NavigationContext>,
    size: ScreenSize,
    permit: &WorkerPermit,
) -> Result<Option<(BufferKey, Buffer)>, String> {
    let mode = registry.modes.launcher();
    let source = mode.entries().expect("directory mode has an entry source");
    let (root_policy, load) =
        load_project_entries(source, file_location, navigation, None, size, permit)?;
    prepare_speculative_load(
        source,
        mode,
        load,
        EntryPolicy::default(),
        EntryProviderOptions {
            root_policy,
            ..EntryProviderOptions::new(registry.clone())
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
            .saturating_add(
                row.target
                    .as_ref()
                    .map_or_default(|(path, _)| path.capacity()),
            );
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
    registry: Arc<super::keymap::registry::Registry>,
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
            ..EntryProviderOptions::new(registry.clone())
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

#[allow(clippy::too_many_arguments)] // Both roots use the same worker and freshness proof.
fn prepare_project_provider(
    registry: Arc<super::keymap::registry::Registry>,
    mode: &'static MajorMode,
    file_location: &Path,
    navigation: Option<&crate::resource::NavigationContext>,
    initial_root: Option<&Path>,
    size: ScreenSize,
    warmed: Option<speculative::Prepared>,
    host: WindowRef,
    permit: &WorkerPermit,
) -> Result<(BufferKey, Buffer), String> {
    let source = mode.entries().expect("entry mode has an entry source");
    // Always rescan with the current ignore policy. Root timestamps alone do
    // not witness edits to ignore files or an external Git excludes file.
    let (root_policy, load) = load_project_entries(
        source,
        file_location,
        navigation,
        initial_root,
        size,
        permit,
    )?;
    prepare_validated_entry_provider(
        source,
        mode,
        load,
        EntryPolicy::default(),
        EntryProviderOptions {
            host: Some(host),
            root_policy,
            ..EntryProviderOptions::new(registry.clone())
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
            && entries.theme == crate::faces::generation()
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
                "pere.entry.preparation",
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
        line_column: (line, column),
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
        registry,
        presentation,
        picker,
        preview_parent,
        root_policy,
        invocation,
        pick_startup,
        initial_query,
        host,
    } = options;
    let path = source.buffer_path(snapshot.root());
    let document = OutlineDocument::from_projection(
        mode,
        Projection::plain(Cow::Owned(format!(
            "{}\n",
            pere_text::sanitize_label_owned(snapshot.root().to_string_lossy().into_owned())
        ))),
    )?;
    let mut app = App::from_document_in(&document, &path, size.width, size.height, &registry.modes);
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
    )
    .with_initial_query(initial_query);
    entries.invocation = invocation;
    entries.preview_parent = preview_parent;
    entries.presentation = presentation;
    entries.previewing = presentation == EntryPresentation::Navigation;
    if let Some(startup) = pick_startup.as_ref() {
        entries.configure_pick_startup(startup);
    }
    app.entries = Some(entries);
    app.configure_registry(registry);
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

/// The launcher's seed listing; `options` carry the registry, a pick's
/// startup and the initial query, and the invocation is always the launcher.
fn prepare_seed_provider(
    source: &'static dyn EntrySource,
    mode: &'static MajorMode,
    root: &Path,
    policy: EntryPolicy,
    options: EntryProviderOptions,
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
            ..options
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
    selected_initial: bool,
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
        let registry = nav.registry.clone();
        let window = nav.selected_window_ref();
        let requested_root = match &launch.root {
            EntryRootStart::Project => launch.invocation_directory.clone(),
            EntryRootStart::Explicit(root) => root.clone(),
        };
        // A prefetch started for another policy cannot serve this opening.
        let prefetch = prefetch.filter(|prefetch| prefetch.policy == policy);
        Some(Self {
            root_zoomed: false,
            selected_initial: false,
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
                        initial_query: launch.query.clone(),
                        ..EntryProviderOptions::new(registry.clone())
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
        let registry = nav.registry.clone();
        let window = nav.selected_window_ref();
        let requested_root = root.clone();
        Some(Self {
            root_zoomed: false,
            selected_initial: false,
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
                        ..EntryProviderOptions::new(registry.clone())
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
        Self::start_project_at(nav, mode, None, size)
    }

    pub(super) fn start_project_at(
        nav: &mut Navigation,
        mode: &'static MajorMode,
        initial_root: Option<PathBuf>,
        size: ScreenSize,
    ) -> Option<Self> {
        mode.entries()?;
        let origin = nav.key();
        let registry = nav.registry.clone();
        let window = nav.selected_window_ref();
        let file_location = nav.location().path;
        let navigation = nav.filesystem_navigation_context();
        let warmed = initial_root
            .is_none()
            .then(|| nav.entry_prefetch_key(size))
            .flatten()
            .and_then(|mut key| {
                key.provider = mode;
                nav.entry_prefetch.take_ready(key)
            });
        let selected_initial = initial_root.is_some();
        let requested_root = initial_root
            .clone()
            .unwrap_or_else(|| file_location.parent().unwrap_or(Path::new(".")).to_owned());
        Some(Self {
            root_zoomed: false,
            selected_initial,
            preserve_query: false,
            origin,
            window,
            requested_root,
            root_policy: None,
            job: WorkerJob::spawn_waking("entry-open", move |permit| {
                prepare_project_provider(
                    registry,
                    mode,
                    &file_location,
                    navigation.as_deref(),
                    initial_root.as_deref(),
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
        let registry = nav.registry.clone();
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
            selected_initial: false,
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
                        ..EntryProviderOptions::new(registry.clone())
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
        let launcher = nav.registry.modes.launcher();
        let mut opening = Self::reroot(nav, launcher, root, Some(policy), size)?;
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
                    entries.root_zoomed = if self.selected_initial {
                        entries
                            .root_policy()
                            .and_then(|policy| policy.project_root.as_deref())
                            .is_some_and(|project| project != entries.root())
                    } else {
                        self.root_zoomed
                    };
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
                    if let Some(entries) = &mut nav.app.entries
                        && entries.opening_pending()
                    {
                        entries.fail_opening("Could not install the directory view".to_owned());
                    }
                } else if let Some(record) = destination {
                    crate::event_trace::emit(record);
                }
            }
            Err(error) => {
                if let Some(entries) = &mut nav.app.entries
                    && entries.opening_pending()
                {
                    entries.fail_opening(error.clone());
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
mod tests;
