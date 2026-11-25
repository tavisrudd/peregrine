//! Bounded directory discovery and immutable tree facts.
//!
//! Discovery and query projections require a worker permit. Display rows are
//! prepared once; paths retain their original bytes independently of labels.
pub(crate) mod content;
mod entry;
#[cfg(test)]
pub(crate) use entry::DirectoryQueryProjection;
mod ignore_rules;
mod links;
#[cfg(test)]
pub(crate) mod profile_harness;
mod query;
mod scan;
mod summary;
pub(crate) use summary::{DIRECTORY_INDENT_WIDTH, DIRECTORY_MARKER_WIDTH, directory_prefix};

use crate::document::project_root_with_permit;
use crate::entry_source::{
    EntryKinds, EntryLoad, EntryPolicy, EntrySnapshot, EntrySource, NavigationContinuation,
};
use crate::event_trace;
use crate::resource::NavigationContext;
use crate::root_policy::RootPolicy;
use crate::worker::WorkerPermit;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) use content::{ContentMatch, ContentScope};
pub(crate) use links::link_components;
use links::{LinkCache, ResolvedLink};
pub(crate) use query::{
    Narrowing, QueryFacts, RetainedContent, candidate_for, directory_candidate_for,
};
use summary::write_link_target;
pub(crate) use summary::{ExcerptHighlighter, ExcerptSyntax, append_content_excerpt};
pub(crate) use summary::{RowKind, Summary};

pub(crate) struct DirectorySource {
    pub(crate) highlighter: ExcerptHighlighter,
}

impl EntrySource for DirectorySource {
    fn seed(&self, root: &Path, policy: EntryPolicy) -> Option<Arc<dyn EntrySnapshot>> {
        Some(Arc::new(Facts::seed(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
            self.highlighter,
        )))
    }
    fn reuse_preview_facts(&self) -> bool {
        true
    }
    fn selection_metadata(&self) -> bool {
        true
    }
    fn navigation_roots(
        &self,
        file_location: &Path,
        navigation: Option<&NavigationContext>,
        permit: &WorkerPermit,
    ) -> Result<Option<RootPolicy>, String> {
        let _stage = event_trace::stage("directory root resolution");
        RootPolicy::resolve(file_location, navigation, |path| {
            project_root_with_permit(path, permit)
        })
        .map(Some)
    }
    fn load(
        &self,
        root: &Path,
        policy: EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        Ok(Arc::new(Facts::scan(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
            Limits::default(),
            permit,
            self.highlighter,
        )?))
    }
    fn start_navigation(
        &self,
        root: &Path,
        policy: EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<Option<NavigationContinuation>, String> {
        let started = scan::start_navigation(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
            Limits::default(),
            permit,
            self.highlighter,
        )?;
        Ok(Some(Box::new(move |budget, permit| {
            started.finish(budget, permit)
        })))
    }
    fn load_navigation(
        &self,
        root: &Path,
        policy: EntryPolicy,
        budget: usize,
        permit: &WorkerPermit,
    ) -> Result<EntryLoad, String> {
        let started = scan::start_navigation(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
            Limits::default(),
            permit,
            self.highlighter,
        )?;
        started.finish(budget, permit)
    }
    fn load_preview(
        &self,
        root: &Path,
        policy: EntryPolicy,
        rows: usize,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        Ok(Arc::new(Facts::scan_preview(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
            rows,
            permit,
            self.highlighter,
        )?))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Policy {
    pub(crate) hidden: bool,
    pub(crate) no_ignore: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) nodes: usize,
    /// Packed names, labels and node records, excluding allocation capacity.
    pub(crate) bytes: usize,
    pub(crate) depth: usize,
}

impl Limits {
    const DEFAULT: Self = Self {
        nodes: 50_000,
        bytes: 8 * 1024 * 1024,
        depth: 128,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The bounded scan behind a directory preview.
pub(crate) const PREVIEW_LIMITS: Limits = Limits {
    nodes: 5_000,
    depth: 3,
    ..Limits::DEFAULT
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limit {
    Nodes,
    Bytes,
    Depth,
    /// A preview scan read only what its rows show.
    Rows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum EntryKind {
    Directory,
    File,
    Symlink,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Children {
    Pending,
    Complete,
    Unreadable,
    DepthLimited,
}

/// `parent` value of the root, which has none.
const NO_PARENT: u32 = u32::MAX;

/// One accepted entry. Discovery and projections share this compact record:
/// node indexes and arena
/// offsets are `u32` and the depth `u16`. [`scan::check_limits`] proves once
/// per scan that the limits keep every value in range; the accessors widen.
#[derive(Clone, Debug)]
struct Node {
    parent: u32,
    name: Range<u32>,
    label: Range<u32>,
    children: Range<u32>,
    depth: u16,
    kind: EntryKind,
    state: Children,
}

const _: () = assert!(std::mem::size_of::<Node>() == 32);

/// What a symbolic link resolves to, read on a worker when its row is first
/// drawn (the root's own link when the scan starts).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum LinkTarget {
    Directory,
    File,
    /// A device, socket, pipe or other non-regular file.
    Other,
    /// The target is missing, or the chain loops.
    Broken,
    /// The target may not be resolved (permission denied).
    Denied,
    /// The link's own text could not be read.
    Unreadable,
}

/// Narrow one index or offset. The scanner's limit check makes a failure
/// here a broken invariant, not an input the viewer can meet.
fn narrow(value: usize) -> u32 {
    u32::try_from(value).expect("directory limits keep node offsets within u32")
}

fn narrow_range(range: Range<usize>) -> Range<u32> {
    narrow(range.start)..narrow(range.end)
}

impl Node {
    fn new(
        parent: Option<usize>,
        name: Range<usize>,
        label: Range<usize>,
        kind: EntryKind,
        state: Children,
        depth: usize,
    ) -> Self {
        Self {
            parent: parent.map_or(NO_PARENT, narrow),
            name: narrow_range(name),
            label: narrow_range(label),
            children: 0..0,
            depth: u16::try_from(depth).expect("directory depth limit fits u16"),
            kind,
            state,
        }
    }

    fn parent(&self) -> Option<usize> {
        (self.parent != NO_PARENT).then_some(self.parent as usize)
    }

    fn name(&self) -> Range<usize> {
        self.name.start as usize..self.name.end as usize
    }

    fn label(&self) -> Range<usize> {
        self.label.start as usize..self.label.end as usize
    }

    fn children(&self) -> Range<usize> {
        self.children.start as usize..self.children.end as usize
    }

    fn set_children(&mut self, children: Range<usize>) {
        self.children = narrow_range(children);
    }

    fn depth(&self) -> usize {
        usize::from(self.depth)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Facts {
    pub(crate) root: PathBuf,
    highlighter: ExcerptHighlighter,
    pub(crate) discovery_complete: bool,
    policy: Policy,
    pub(crate) limit: Option<Limit>,
    pub(crate) unreadable_directories: usize,
    /// The summary heights a preview scan was sized to, when it left
    /// directories unread; a summary of another height needs a new scan.
    pub(crate) rows: Option<std::ops::RangeInclusive<usize>>,
    nodes: Vec<Node>,
    names: Vec<u8>,
    labels: String,
    /// The root's own link, read when the scan starts, so threads that may
    /// not take the link cache's lock (the UI thread) can draw it.
    root_link: Option<ResolvedLink>,
    /// Links resolved as their rows are drawn. Clones share it, so the
    /// background discovery keeps what the first frame resolved.
    links: Arc<LinkCache>,
}

impl Facts {
    // Only used while a staged scan transfers its facts to the published prefix.
    fn empty(highlighter: ExcerptHighlighter) -> Self {
        Self {
            root: PathBuf::new(),
            highlighter,
            discovery_complete: false,
            policy: Policy::default(),
            limit: None,
            unreadable_directories: 0,
            rows: None,
            nodes: Vec::new(),
            names: Vec::new(),
            labels: String::new(),
            root_link: None,
            links: Arc::default(),
        }
    }

    pub(crate) fn reusable_retained_bytes(&self) -> Option<usize> {
        // A link's scanned target kind may change without any change to the
        // directory listing that retention compares, so facts with links are
        // not retained.
        (!self
            .nodes
            .iter()
            .any(|node| node.kind == EntryKind::Symlink))
        .then(|| self.retained_bytes())
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        self.root
            .capacity()
            .saturating_add(
                self.nodes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Node>()),
            )
            .saturating_add(self.names.capacity())
            .saturating_add(self.labels.capacity())
            .saturating_add(self.links.retained_bytes())
            .saturating_add(
                self.root_link
                    .as_ref()
                    .map_or(0, |link| link.text.capacity()),
            )
    }

    /// Compare accepted facts rather than arena offsets or discovery order.
    /// A fresh scan remains authoritative for policy and ignore-file changes.
    pub(crate) fn same_discovery(
        &self,
        other: &Self,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        permit.check()?;
        if self.root != other.root
            || self.policy != other.policy
            || self.discovery_complete != other.discovery_complete
            || self.limit != other.limit
            || self.rows != other.rows
            || self.unreadable_directories != other.unreadable_directories
            || self.nodes.len() != other.nodes.len()
        {
            return Ok(false);
        }
        for (left, right) in self.nodes.chunks(64).zip(other.nodes.chunks(64)) {
            permit.check()?;
            for (a, b) in left.iter().zip(right) {
                if a.parent != b.parent
                    || a.kind != b.kind
                    || a.children != b.children
                    || a.state != b.state
                    || a.depth != b.depth
                    || self.names[a.name()] != other.names[b.name()]
                    || self.labels[a.label()] != other.labels[b.label()]
                {
                    return Ok(false);
                }
            }
        }
        // Links below the root are resolved lazily, as rows are drawn; the
        // root's own link is read with the scan.
        Ok(self.root_link == other.root_link)
    }

    /// The target of `entry` and what it resolves to, when it is the root's
    /// own link or a link already resolved for a drawn row.
    #[cfg(test)]
    pub(crate) fn link(&self, entry: usize) -> Option<ResolvedLink> {
        if entry == 0 {
            return self.root_link.clone();
        }
        (self.nodes[entry].kind == EntryKind::Symlink)
            .then(|| self.links.get(self.nodes[entry].label.start))
            .flatten()
    }

    /// Read `entry`'s link now when it is one, on a worker: what it resolves to.
    pub(crate) fn resolve_link(
        &self,
        entry: usize,
        permit: &WorkerPermit,
    ) -> Result<Option<LinkTarget>, String> {
        Ok(
            links::resolve_drawn(self, 1, std::iter::once(entry), permit)?
                .get(entry)
                .map(|link| link.resolved),
        )
    }

    /// The root's own link, when the listed root is one.
    pub(crate) fn root_link(&self) -> Option<&ResolvedLink> {
        self.root_link.as_ref()
    }

    /// The initial directory row is useful before discovery finishes. It has
    /// the same root label and pending-child state as a full scan.
    pub(crate) fn seed(root: &Path, policy: Policy, highlighter: ExcerptHighlighter) -> Self {
        let label = pere_text::sanitize_label_owned(
            root.file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy()
                .into_owned(),
        );
        Self {
            root: root.to_owned(),
            highlighter,
            discovery_complete: false,
            policy,
            limit: None,
            unreadable_directories: 0,
            rows: None,
            nodes: vec![Node::new(
                None,
                0..0,
                0..label.len(),
                EntryKind::Directory,
                Children::Pending,
                0,
            )],
            names: Vec::new(),
            labels: label,
            root_link: None,
            links: Arc::default(),
        }
    }

    pub(crate) fn scan(
        root: &Path,
        policy: Policy,
        limits: Limits,
        permit: &WorkerPermit,
        highlighter: ExcerptHighlighter,
    ) -> Result<Self, String> {
        scan::scan(root, policy, limits, permit, highlighter)
    }

    /// Build the existing bounded preview from complete retained children.
    pub(crate) fn retained_preview(
        &self,
        root: &Path,
        rows: usize,
        permit: &WorkerPermit,
    ) -> Result<Option<Self>, String> {
        scan::retained_preview(self, root, rows, permit)
    }

    /// [`Facts::scan`] with the preview limits, reading only what an
    /// empty-query summary of `rows` rows, or a few rows fewer, shows.
    pub(crate) fn scan_preview(
        root: &Path,
        policy: Policy,
        rows: usize,
        permit: &WorkerPermit,
        highlighter: ExcerptHighlighter,
    ) -> Result<Self, String> {
        scan::scan_preview(root, policy, PREVIEW_LIMITS, rows, permit, highlighter)
    }

    /// Whether a summary of `rows` rows shows what a complete scan within the
    /// same limits would show.
    pub(crate) fn covers_rows(&self, rows: usize) -> bool {
        self.rows
            .as_ref()
            .is_none_or(|scanned| scanned.contains(&rows))
    }

    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    pub(crate) fn is_dir(&self, entry: usize) -> bool {
        self.nodes[entry].kind == EntryKind::Directory
    }

    pub(crate) fn kind(&self, entry: usize) -> EntryKind {
        self.nodes[entry].kind
    }

    /// Resolve a raw path through the snapshot's contiguous child ranges.
    /// Duplicate names can represent different observations of the same path;
    /// return the earliest eligible node, as the original node scan did.
    fn find_path(
        &self,
        path: &Path,
        eligible: impl Fn(usize) -> bool,
        permit: &WorkerPermit,
    ) -> Result<Option<usize>, String> {
        self.find_path_with(path, |entry| self.nodes[entry].children(), eligible, permit)
    }

    /// The same raw-path descent can borrow a filtered child topology.
    fn find_path_with<I: Iterator<Item = usize>>(
        &self,
        path: &Path,
        children: impl Fn(usize) -> I,
        eligible: impl Fn(usize) -> bool,
        permit: &WorkerPermit,
    ) -> Result<Option<usize>, String> {
        self.find_path_checked(path, children, eligible, &|| permit.check())
    }

    /// The entry at raw `path`, for a listing's selection marks on the UI
    /// thread. The descent visits only the names along the path, so it needs
    /// no cancellation.
    pub(crate) fn entry_at(&self, path: &Path) -> Option<usize> {
        self.find_path_checked(
            path,
            |entry| self.nodes[entry].children(),
            |_| true,
            &|| Ok(()),
        )
        .ok()
        .flatten()
    }

    /// [`Self::find_path_with`] with its cancellation poll as `check`.
    fn find_path_checked<I: Iterator<Item = usize>>(
        &self,
        path: &Path,
        children: impl Fn(usize) -> I,
        eligible: impl Fn(usize) -> bool,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<Option<usize>, String> {
        use std::{os::unix::ffi::OsStrExt, path::Component};
        fn descend<I: Iterator<Item = usize>, C: Fn() -> Result<(), String>>(
            facts: &Facts,
            entry: usize,
            mut components: std::path::Components<'_>,
            children: &impl Fn(usize) -> I,
            eligible: &impl Fn(usize) -> bool,
            check: &C,
        ) -> Result<Option<usize>, String> {
            let name = loop {
                match components.next() {
                    Some(Component::Normal(name)) => break name.as_bytes(),
                    Some(Component::CurDir) => continue,
                    Some(_) => return Ok(None),
                    None => return Ok(eligible(entry).then_some(entry)),
                }
            };
            let mut saw_name = false;
            let mut best: Option<usize> = None;
            for child in children(entry) {
                #[cfg(test)]
                PATH_LOOKUP_VISITS.update(|n| n + 1);
                check()?;
                if facts.names[facts.nodes[child].name()] != *name {
                    // The scanner sorts equal raw names together.
                    if saw_name {
                        break;
                    }
                    continue;
                }
                saw_name = true;
                if let Some(candidate) =
                    descend(facts, child, components.clone(), children, eligible, check)?
                {
                    best = Some(best.map_or(candidate, |current| current.min(candidate)));
                }
            }
            Ok(best)
        }

        let Ok(relative) = path.strip_prefix(&self.root) else {
            return Ok(None);
        };
        descend(self, 0, relative.components(), &children, &eligible, check)
    }

    /// Raw, unambiguous activation identity, reconstructed only when needed.
    pub(crate) fn path(&self, entry: usize) -> PathBuf {
        use std::os::unix::ffi::OsStrExt;
        if self.nodes[entry].parent() == Some(0) {
            let root = self.root.as_os_str().as_bytes();
            let name = &self.names[self.nodes[entry].name()];
            let separator = usize::from(!root.is_empty() && !root.ends_with(b"/"));
            let mut path = PathBuf::with_capacity(root.len() + separator + name.len());
            // Copy the root bytes verbatim, including existing separators; the
            // ordinary PathBuf append retains the same raw activation spelling.
            path.as_mut_os_string().push(self.root.as_os_str());
            path.push(std::ffi::OsStr::from_bytes(name));
            return path;
        }
        let mut path = PathBuf::new();
        self.write_path(entry, &mut path);
        path
    }

    /// [`Facts::path`] written into a reused buffer: the root's raw bytes, then
    /// each ancestor's name, without allocating once the buffer is warm.
    pub(crate) fn write_path(&self, entry: usize, path: &mut PathBuf) {
        path.as_mut_os_string().clear();
        path.as_mut_os_string().push(self.root.as_os_str());
        self.push_names(entry, path);
    }

    fn push_names(&self, entry: usize, path: &mut PathBuf) {
        use std::os::unix::ffi::OsStrExt;
        // Depth is bounded by the scan's depth limit.
        if let Some(parent) = self.nodes[entry].parent() {
            self.push_names(parent, path);
            path.push(std::ffi::OsStr::from_bytes(
                &self.names[self.nodes[entry].name()],
            ));
        }
    }

    pub(crate) fn label(&self, entry: usize) -> &str {
        &self.labels[self.nodes[entry].label()]
    }

    pub(crate) fn partial(&self) -> bool {
        self.limit.is_some() || self.unreadable_directories != 0
    }

    /// Test summary under an empty session catalog.
    #[cfg(test)]
    pub(crate) fn summary(
        &self,
        query: &str,
        budget: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Summary, String> {
        self.summary_in(
            query,
            budget,
            selected,
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            permit,
        )
    }

    /// Icons and excerpt syntax select through the session `catalog`.
    pub(crate) fn summary_in(
        &self,
        query: &str,
        budget: usize,
        selected: Option<&Path>,
        syntax: &ExcerptSyntax<'_>,
        permit: &WorkerPermit,
    ) -> Result<Summary, String> {
        summary::prepare(self, query, budget, selected, syntax, permit)
    }

    pub(crate) fn relative_label(&self, entry: usize) -> String {
        let mut chain = Vec::new();
        let mut text = String::new();
        self.write_relative_label(entry, &mut text, &mut chain);
        text
    }

    /// Write the sanitized relative label and retain its root-to-leaf ancestry
    /// for callers that also distribute character highlights over those nodes.
    pub(crate) fn write_relative_label(
        &self,
        entry: usize,
        text: &mut String,
        chain: &mut Vec<usize>,
    ) {
        text.clear();
        chain.clear();
        let mut node = entry;
        while let Some(parent) = self.nodes[node].parent() {
            #[cfg(test)]
            LABEL_ANCESTRY_VISITS.update(|n| n + 1);
            chain.push(node);
            node = parent;
        }
        chain.reverse();
        for &node in chain.iter() {
            if !text.is_empty() {
                text.push('/');
            }
            text.push_str(self.label(node));
        }
    }
}

#[cfg(test)]
thread_local! {
    static PATH_LOOKUP_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // Const initialization keeps counting allocation-free and thread-local.
    static LABEL_ANCESTRY_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests;
