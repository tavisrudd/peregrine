//! Bounded directory discovery and immutable tree facts.
//!
//! Discovery and query projections require a worker permit. Display rows are
//! prepared once; paths retain their original bytes independently of labels.
pub(crate) mod content;
mod ignore_rules;
#[cfg(test)]
pub(crate) mod profile_harness;
mod query;
mod scan;
mod summary;
pub(crate) use summary::directory_prefix;

use crate::worker::WorkerPermit;
use std::{
    ops::Range,
    path::{Path, PathBuf},
};

pub(crate) use content::{ContentMatch, ContentScope};
pub(crate) use query::{candidate_for, directory_candidate_for, QueryFacts};
pub(crate) use summary::append_content_excerpt;
pub(crate) use summary::{RowKind, Summary};

pub(crate) struct DirectorySource;

/// The entry capability's continuation type, spelled with the names this
/// module already shares with the entry controller.
type NavigationContinuation = Box<
    dyn FnOnce(usize, &WorkerPermit) -> Result<crate::tui::entry_view::EntryLoad, String> + Send,
>;

impl crate::tui::entry_view::EntrySource for DirectorySource {
    fn seed(
        &self,
        root: &Path,
        policy: crate::tui::entry_view::EntryPolicy,
    ) -> Option<std::sync::Arc<dyn crate::tui::entry_view::EntrySnapshot>> {
        Some(std::sync::Arc::new(Facts::seed(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
        )))
    }
    fn selection_metadata(&self) -> bool {
        true
    }
    fn navigation_roots(
        &self,
        file_location: &Path,
        navigation: Option<&crate::resource::NavigationContext>,
        permit: &WorkerPermit,
    ) -> Result<Option<crate::tui::root_policy::RootPolicy>, String> {
        let _stage = crate::event_trace::stage("directory root resolution");
        crate::tui::root_policy::RootPolicy::resolve(file_location, navigation, |path| {
            crate::document::project_root_with_permit(path, permit)
        })
        .map(Some)
    }
    fn load(
        &self,
        root: &Path,
        policy: crate::tui::entry_view::EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<std::sync::Arc<dyn crate::tui::entry_view::EntrySnapshot>, String> {
        Ok(std::sync::Arc::new(Facts::scan(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
            Limits::default(),
            permit,
        )?))
    }
    fn start_navigation(
        &self,
        root: &Path,
        policy: crate::tui::entry_view::EntryPolicy,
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
        )?;
        Ok(Some(Box::new(move |budget, permit| {
            started.finish(budget, permit)
        })))
    }
    fn load_navigation(
        &self,
        root: &Path,
        policy: crate::tui::entry_view::EntryPolicy,
        budget: usize,
        permit: &WorkerPermit,
    ) -> Result<crate::tui::entry_view::EntryLoad, String> {
        scan::scan_navigation(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
            Limits::default(),
            budget,
            permit,
        )
    }
    fn load_preview(
        &self,
        root: &Path,
        policy: crate::tui::entry_view::EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<std::sync::Arc<dyn crate::tui::entry_view::EntrySnapshot>, String> {
        Ok(std::sync::Arc::new(Facts::scan(
            root,
            Policy {
                hidden: policy.hidden,
                no_ignore: policy.no_ignore,
            },
            Limits {
                nodes: 5_000,
                depth: 3,
                ..Limits::default()
            },
            permit,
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
impl Default for Limits {
    fn default() -> Self {
        Self {
            nodes: 50_000,
            bytes: 8 * 1024 * 1024,
            depth: 128,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limit {
    Nodes,
    Bytes,
    Depth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Directory,
    File,
    Symlink,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Children {
    Pending,
    Complete,
    Unreadable,
    DepthLimited,
}

#[derive(Clone, Debug)]
struct Node {
    parent: Option<usize>,
    name: Range<usize>,
    label: Range<usize>,
    kind: EntryKind,
    children: Range<usize>,
    state: Children,
    depth: usize,
}

/// `Default` is an empty placeholder, never a published snapshot.
#[derive(Clone, Debug, Default)]
pub(crate) struct Facts {
    pub(crate) root: PathBuf,
    pub(crate) discovery_complete: bool,
    policy: Policy,
    pub(crate) limit: Option<Limit>,
    pub(crate) unreadable_directories: usize,
    nodes: Vec<Node>,
    names: Vec<u8>,
    labels: String,
}

impl Facts {
    pub(crate) fn reusable_retained_bytes(&self) -> Option<usize> {
        // Projection resolves symlink target kinds from live metadata. Those
        // facts are not retained here, so name/type equality cannot validate
        // their cached target behavior.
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
                    || self.names[a.name.clone()] != other.names[b.name.clone()]
                    || self.labels[a.label.clone()] != other.labels[b.label.clone()]
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    /// The initial directory row is useful before discovery finishes. It has
    /// the same root label and pending-child state as a full scan.
    pub(crate) fn seed(root: &Path, policy: Policy) -> Self {
        let label = ov_text::sanitize_label_owned(
            root.file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy()
                .into_owned(),
        );
        Self {
            root: root.to_owned(),
            discovery_complete: false,
            policy,
            limit: None,
            unreadable_directories: 0,
            nodes: vec![Node {
                parent: None,
                name: 0..0,
                label: 0..label.len(),
                kind: EntryKind::Directory,
                children: 0..0,
                state: Children::Pending,
                depth: 0,
            }],
            names: Vec::new(),
            labels: label,
        }
    }

    pub(crate) fn scan(
        root: &Path,
        policy: Policy,
        limits: Limits,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        scan::scan(root, policy, limits, permit)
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

    /// Raw, unambiguous activation identity, reconstructed only when needed.
    pub(crate) fn path(&self, entry: usize) -> PathBuf {
        use std::os::unix::ffi::OsStrExt;
        if self.nodes[entry].parent == Some(0) {
            let root = self.root.as_os_str().as_bytes();
            let name = &self.names[self.nodes[entry].name.clone()];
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
        if let Some(parent) = self.nodes[entry].parent {
            self.push_names(parent, path);
            path.push(std::ffi::OsStr::from_bytes(
                &self.names[self.nodes[entry].name.clone()],
            ));
        }
    }

    pub(crate) fn label(&self, entry: usize) -> &str {
        &self.labels[self.nodes[entry].label.clone()]
    }

    pub(crate) fn partial(&self) -> bool {
        self.limit.is_some() || self.unreadable_directories != 0
    }

    pub(crate) fn summary(
        &self,
        query: &str,
        budget: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Summary, String> {
        summary::prepare(self, query, budget, selected, permit)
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
        while let Some(parent) = self.nodes[node].parent {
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
mod tests;
