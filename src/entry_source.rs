//! Mode-facing facts for generated entry buffers.
use crate::directory::LinkTarget;
use crate::faces::FaceId;
use crate::position::SourceHint;
use crate::resource::NavigationContext;
use crate::retirement::{Retired, retire};
use crate::root_policy::RootPolicy;
use crate::search_pattern::syntax::{MatchScope, Query};
use crate::selection::Candidate;
use crate::worker::{WorkerJob, WorkerPermit};
use pere_core::{capability::Capability, mode::Catalog};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::{
    any::Any,
    collections::HashMap,
    ffi::OsString,
    mem::take,
    ops::{Deref, Range},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(crate) struct LabelCache(pub(crate) Mutex<HashMap<OsString, String>>);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EntryPolicy {
    pub hidden: bool,
    pub no_ignore: bool,
}

/// `dyn EntrySource` is the capability key of a mode whose buffers list entries
/// ([`pere_core::mode::MajorMode::get`]).
impl Capability for dyn EntrySource {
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
        _navigation: Option<&NavigationContext>,
        _permit: &WorkerPermit,
    ) -> Result<Option<RootPolicy>, String> {
        Ok(None)
    }
    fn buffer_path(&self, root: &Path) -> PathBuf {
        root.join("*directory*.org")
    }
}
/// The controller owns the job; workers borrow only its prepared capability.
pub(crate) struct QuerySession {
    pub(crate) _job: WorkerJob<()>,
    pub(crate) data: Arc<dyn Any + Send + Sync>,
    #[cfg(test)]
    pub(crate) listing_runs: Arc<AtomicUsize>,
}

pub(crate) struct EntryLoad {
    pub snapshot: Arc<dyn EntrySnapshot>,
    pub discovery: Option<WorkerJob<OwnedSnapshot>>,
}
/// The remainder of a started navigation load, given the enumeration budget.
pub(crate) type NavigationContinuation =
    Box<dyn FnOnce(usize, &WorkerPermit) -> Result<EntryLoad, String> + Send>;
pub(crate) trait EntrySnapshot: Send + Sync + Any {
    fn root(&self) -> &Path;
    /// Persistent source limitation, independent of query and projection.
    fn source_notice(&self) -> Option<&'static str> {
        None
    }
    /// Ordered directory providers can narrow without replacing their facts.
    fn narrows_directories(&self) -> bool {
        false
    }
    /// When the listed root is itself a link: the styled ` -> target` its
    /// root row shows after the name, given `room` cells after the name.
    /// Read from facts a worker already gathered; no file system call.
    fn root_link_text(
        &self,
        _catalog: &Catalog,
        _room: usize,
        _base: usize,
        _segments: &mut Vec<EntrySegment>,
    ) -> Option<String> {
        None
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
        _session: Option<&(dyn Any + Send + Sync)>,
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
        catalog: Option<&Catalog>,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EntrySearchOptions {
    pub(crate) scope: MatchScope,
    pub(crate) occurrences: bool,
    pub(crate) projects_only: bool,
    /// Which kinds of entries the listing offers (`C-t`).
    pub(crate) kinds: EntryKinds,
}
pub(crate) trait EntryQuery: Send + Sync + Any {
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

    fn preview_search(&self) -> Option<Arc<PreviewSearchQuery>> {
        None
    }
    fn preview_placement(&self) -> EntryPreviewPlacement {
        EntryPreviewPlacement::Responsive
    }
    /// Preferred listing width, measured during query preparation.
    fn desired_listing_width(&self) -> usize {
        0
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
        catalog: Option<&Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String>;
}
/// What selecting a row takes. The controller builds its selection record
/// only when the row is selected.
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
    pub link: Option<LinkTarget>,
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
#[derive(Clone, Debug)]
pub(crate) struct EntrySegment {
    pub row: usize,
    pub cells: Range<usize>,
    pub from_end: usize,
}
pub(crate) struct EntryProjection {
    pub segments: Vec<EntrySegment>,
    /// Rows before this boundary are available only through explicit pointer selection.
    pub keyboard_start_row: usize,
    /// The face of match spans on rows other than the selected one, which
    /// takes `isearch`: directory listings shade theirs.
    pub match_face: FaceId,
    pub rows: Vec<EntryRow>,
    pub matched: usize,
    pub partial: bool,
    pub overflow: bool,
    pub selected: Option<PathBuf>,
}
impl EntryProjection {
    pub(crate) fn prefer_initial(&mut self, initial: PathBuf) {
        if self.rows.iter().any(|row| {
            row.target
                .as_ref()
                .is_some_and(|target| target.0 == initial)
        }) {
            self.selected = Some(initial);
        }
    }
}
impl Drop for EntryProjection {
    fn drop(&mut self) {
        if !self.rows.is_empty() {
            retire((take(&mut self.rows), take(&mut self.segments)));
        }
    }
}
#[derive(Clone)]
pub(crate) struct OwnedSnapshot(pub(crate) Arc<Retired<SnapshotOwner>>);
pub(crate) struct SnapshotOwner {
    pub(crate) snapshot: Arc<dyn EntrySnapshot>,
    pub(crate) labels: LabelCache,
}
impl OwnedSnapshot {
    pub(crate) fn new(snapshot: Arc<dyn EntrySnapshot>) -> Self {
        Self(Arc::new(Retired::new(SnapshotOwner {
            snapshot,
            labels: Default::default(),
        })))
    }
}
impl Deref for OwnedSnapshot {
    type Target = Arc<dyn EntrySnapshot>;
    fn deref(&self) -> &Self::Target {
        &self.0.snapshot
    }
}

/// `pere pick --types`, shared by every directory listing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EntryKinds {
    /// Files; their parent directories remain as context rows.
    Files,
    /// Directories only.
    Directories,
    /// Files and directories.
    #[default]
    Mixed,
}

impl EntryKinds {
    /// The next state of the `C-t` cycle.
    pub(crate) fn cycled(self) -> Self {
        match self {
            Self::Files => Self::Directories,
            Self::Directories => Self::Mixed,
            Self::Mixed => Self::Files,
        }
    }
    pub(crate) fn admits(self, directory: bool) -> bool {
        match self {
            Self::Files => !directory,
            Self::Directories => directory,
            Self::Mixed => true,
        }
    }
    /// The search prompt, which names the state.
    pub(crate) fn prompt(self) -> &'static str {
        match self {
            Self::Files => "Files: ",
            Self::Directories => "Directories: ",
            Self::Mixed => "Search: ",
        }
    }
}

/// A content query whose matches a preview highlights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewSearchQuery {
    pub(crate) query: Query,
    pub(crate) scope: MatchScope,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EntryPreviewPlacement {
    #[default]
    Responsive,
    Above,
}
