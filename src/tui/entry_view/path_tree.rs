//! Ordered immutable directory facts for generated entry providers.
//! Providers supply ranked paths; the shared tree owns grouping and presentation.
use super::{EntryProjection, EntryRow, RowSelects};
use crate::directory::{DIRECTORY_INDENT_WIDTH, DIRECTORY_MARKER_WIDTH, directory_prefix};
use crate::event_trace::{self, AttributeValue};
use crate::faces;
use crate::glyph_width::visible_width;
use crate::paths::home_dir;
use crate::search_pattern::{Orderless, QueryOptions};
use crate::tui::label::{compact_path_label, shorten_label};
use crate::worker::WorkerPermit;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

// Conservative admission charge covers path and index copies, display conversion,
// temporary probe paths, and container overhead; it is not an allocator receipt.
const NODE_LIMIT: usize = 65_536;
const DEPTH_LIMIT: usize = 4_096;
const BYTE_LIMIT: usize = 64 * 1024 * 1024;
const DIRECTORY_SUFFIX: char = '/';
const DIRECTORY_SUFFIX_WIDTH: usize = DIRECTORY_SUFFIX.len_utf8();

#[derive(Clone, Copy)]
struct TreeLimits {
    nodes: usize,
    depth: usize,
    bytes: usize,
}

#[derive(Default)]
pub(crate) struct PathTree {
    nodes: Vec<Node>,
    ranked: Vec<usize>,
    /// Each node by its raw path spelling: the tree's entry index, which
    /// selection marks look up ([`Self::entry_at`]).
    index: HashMap<OsString, usize>,
    forest: bool,
    home: Option<PathBuf>,
    end_elision: bool,
}
pub(crate) struct PreparedPathQuery {
    query: String,
    scope: Option<PathBuf>,
    projects_only: bool,
    /// A one-directory listing: flat rows in target order, the listed
    /// directory by its full path and each child by its name.
    listing: bool,
    /// The listed directory's scan stopped at its limit: `x d`'s notice.
    partial: bool,
    targets: Vec<u32>,
    /// The nodes the projection shows, one bit each: the targets and their
    /// ancestors. Empty for a listing, whose nodes belong to its own tree.
    shown: Vec<u64>,
    #[cfg(test)]
    visits: usize,
}
impl PreparedPathQuery {
    /// Whether the projection shows node `entry` of the ranked tree.
    pub(crate) fn shows(&self, entry: usize) -> bool {
        self.shown
            .get(entry / 64)
            .is_some_and(|word| word & (1 << (entry % 64)) != 0)
    }
    pub(crate) fn listing_base(&self) -> Option<&Path> {
        self.scope.as_deref().filter(|_| self.listing)
    }
    pub(crate) fn candidates(&self) -> &[u32] {
        &self.targets
    }
    #[cfg(test)]
    pub(crate) fn visits(&self) -> usize {
        self.visits
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        self.query.capacity()
            + self.scope.as_ref().map_or_default(|path| path.capacity())
            + self.targets.capacity() * std::mem::size_of::<u32>()
            + self.shown.capacity() * std::mem::size_of::<u64>()
            + std::mem::size_of::<Self>()
    }
}

struct MatchedTargets {
    targets: Vec<u32>,
    #[cfg(test)]
    visits: usize,
}

struct Node {
    path: PathBuf,
    label: String,
    name: String,
    parent: Option<usize>,
    depth: usize,
    children: Vec<usize>,
    project: bool,
    project_ancestor: Option<usize>,
}
impl PathTree {
    /// Called on the provider's loading worker. Raw lookup spellings are keys:
    /// symlinks and `..` must never be canonicalized into another destination.
    pub(crate) fn from_paths(
        paths: impl IntoIterator<Item = PathBuf>,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        Self::build(
            paths,
            permit,
            None,
            TreeLimits {
                nodes: NODE_LIMIT,
                depth: DEPTH_LIMIT,
                bytes: BYTE_LIMIT,
            },
        )
    }

    /// Forest roots stop at the home directory or filesystem root.
    pub(crate) fn from_paths_forest(
        paths: impl IntoIterator<Item = PathBuf>,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let home = home_dir().map(|path| path.into_owned());
        Self::build(
            paths,
            permit,
            Some(home),
            TreeLimits {
                nodes: NODE_LIMIT,
                depth: DEPTH_LIMIT,
                bytes: BYTE_LIMIT,
            },
        )
    }

    fn build(
        paths: impl IntoIterator<Item = PathBuf>,
        permit: &WorkerPermit,
        forest: Option<Option<PathBuf>>,
        limits: TreeLimits,
    ) -> Result<Self, String> {
        let mut tree = Self {
            forest: forest.is_some(),
            home: forest.clone().flatten(),
            end_elision: forest.is_some(),
            ..Self::default()
        };
        let mut index = HashMap::<OsString, usize>::new();
        let mut bytes = 0usize;
        let mut probes = 0u64;
        for path in paths {
            permit.check()?;
            if forest.is_some() && path == Path::new("/") {
                continue;
            }
            // Borrow ancestors until the complete addition has passed admission.
            let mut missing = Vec::new();
            let mut current = Some(path.as_path());
            let mut next_bytes = bytes
                .checked_add(16)
                .filter(|&n| n <= limits.bytes)
                .ok_or("Path tree exceeds byte limit")?;
            while let Some(path) = current {
                permit.check()?;
                if index.contains_key(path.as_os_str()) {
                    break;
                }
                let count = tree
                    .nodes
                    .len()
                    .checked_add(missing.len())
                    .and_then(|n| n.checked_add(1))
                    .ok_or("Path tree exceeds node limit")?;
                if count > limits.nodes || missing.len() >= limits.depth {
                    return Err("Path tree exceeds node or depth limit".to_owned());
                }
                let charge = path
                    .as_os_str()
                    .len()
                    .checked_mul(8)
                    .and_then(|n| n.checked_add(256))
                    .ok_or("Path tree exceeds byte limit")?;
                next_bytes = next_bytes
                    .checked_add(charge)
                    .filter(|&n| n <= limits.bytes)
                    .ok_or("Path tree exceeds byte limit")?;
                missing.push(path);
                current = path.parent();
            }
            let mut parent = current.and_then(|path| index.get(path.as_os_str()).copied());
            let parent_depth = match parent {
                Some(id) => tree.nodes[id]
                    .depth
                    .checked_add(1)
                    .ok_or("Path tree exceeds depth limit")?,
                None => 0,
            };
            if parent_depth
                .checked_add(missing.len())
                .is_none_or(|n| n > limits.depth)
            {
                return Err("Path tree exceeds depth limit".to_owned());
            }
            bytes = next_bytes;
            for path in missing.into_iter().rev() {
                permit.check()?;
                let project = path.join(".git").metadata().is_ok();
                probes += 1;
                let id = tree.nodes.len();
                let depth = parent.map_or_default(|parent| tree.nodes[parent].depth + 1);
                let project_ancestor = if project {
                    Some(id)
                } else {
                    parent.and_then(|parent| tree.nodes[parent].project_ancestor)
                };
                let label = crate::paths::display_home_path(path);
                let name = path
                    .components()
                    .next_back()
                    .map(|component| {
                        pere_text::sanitize_label_owned(
                            component.as_os_str().to_string_lossy().into_owned(),
                        )
                    })
                    .unwrap_or_else(|| label.clone());
                index.insert(path.as_os_str().to_owned(), id);
                tree.nodes.push(Node {
                    path: path.to_owned(),
                    label,
                    name,
                    parent,
                    depth,
                    children: Vec::new(),
                    project,
                    project_ancestor,
                });
                if let Some(parent) = parent {
                    tree.nodes[parent].children.push(id);
                }
                parent = Some(id);
            }
            if let Some(id) = parent {
                tree.ranked.push(id);
            }
        }
        permit.check()?;
        event_trace::attribute(
            "pere.path_tree.nodes",
            AttributeValue::U64(tree.nodes.len() as u64),
        );
        event_trace::attribute("pere.path_tree.project_probes", AttributeValue::U64(probes));
        tree.index = index;
        Ok(tree)
    }
    fn common_ancestor(&self, mut left: usize, mut right: usize) -> Option<usize> {
        // Compare tree identity rather than Path::starts_with: that operation
        // normalizes `.` and can conflate distinct raw zoxide destinations.
        while left != right {
            if self.nodes[left].depth >= self.nodes[right].depth {
                left = self.nodes[left].parent?;
            } else {
                right = self.nodes[right].parent?;
            }
        }
        Some(left)
    }
    pub(crate) fn project(
        &self,
        query: &str,
        scope: Option<&Path>,
        projects_only: bool,
        geometry: (usize, usize),
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let prepared = self.prepare_query(query, scope, projects_only, None, permit)?;
        self.project_prepared(&prepared, geometry, selected, permit)
    }

    /// The node at raw `path`, by exact spelling.
    pub(crate) fn entry_at(&self, path: &Path) -> Option<usize> {
        self.index.get(path.as_os_str()).copied()
    }

    /// Match ranked target identities once, optionally against a proved base.
    pub(crate) fn prepare_query(
        &self,
        query: &str,
        scope: Option<&Path>,
        projects_only: bool,
        candidates: Option<&[u32]>,
        permit: &WorkerPermit,
    ) -> Result<PreparedPathQuery, String> {
        let matched = self.match_targets(query, scope, projects_only, candidates, permit)?;
        let mut shown = vec![0u64; self.nodes.len().div_ceil(64)];
        for &target in &matched.targets {
            let mut node = Some(target as usize);
            while let Some(id) = node {
                let (word, bit) = (id / 64, 1 << (id % 64));
                if shown[word] & bit != 0 {
                    break;
                }
                shown[word] |= bit;
                node = self.nodes[id].parent;
            }
        }
        Ok(PreparedPathQuery {
            shown,
            query: query.to_owned(),
            scope: scope.map(Path::to_owned),
            projects_only,
            listing: false,
            partial: false,
            targets: matched.targets,
            #[cfg(test)]
            visits: matched.visits,
        })
    }

    /// Opt into end elision independently of forest presentation.
    pub(crate) fn use_end_elision(&mut self) {
        self.end_elision = true;
    }

    /// Unfiltered width of a flat listing, including its full-path root.
    pub(crate) fn listing_width(
        &self,
        base: &Path,
        permit: &WorkerPermit,
    ) -> Result<usize, String> {
        let mut width = 0;
        for &id in &self.ranked {
            permit.check()?;
            let node = &self.nodes[id];
            let label = if node.path == base {
                &node.label
            } else {
                &node.name
            };
            width = width.max(
                DIRECTORY_MARKER_WIDTH
                    + DIRECTORY_SUFFIX_WIDTH
                    + visible_width(label.trim_end_matches(DIRECTORY_SUFFIX)),
            );
        }
        Ok(width)
    }

    /// Measure unfiltered forest rows without constructing styled rows.
    pub(crate) fn forest_width(&self, permit: &WorkerPermit) -> Result<usize, String> {
        let (matched, retained) = self.retained_nodes(&self.ranked, permit)?;
        let mut stack: Vec<_> = self
            .forest_roots(&self.ranked, &matched, &retained, permit)?
            .into_iter()
            .map(|id| (id, 0usize))
            .collect();
        let mut width = 0usize;
        while let Some((id, depth)) = stack.pop() {
            permit.check()?;
            let node = &self.nodes[id];
            let label = if depth == 0 {
                node.label.as_str()
            } else {
                &node.name
            };
            width = width.max(
                DIRECTORY_MARKER_WIDTH
                    .saturating_add(DIRECTORY_SUFFIX_WIDTH)
                    .saturating_add(depth.saturating_mul(DIRECTORY_INDENT_WIDTH))
                    .saturating_add(visible_width(label.trim_end_matches(DIRECTORY_SUFFIX))),
            );
            for child in self.retained_children(id, &retained, true) {
                stack.push((child, depth + 1));
            }
        }
        Ok(width)
    }

    /// Mark targets and all of their raw-path ancestors once for either use.
    fn retained_nodes(
        &self,
        targets: &[usize],
        permit: &WorkerPermit,
    ) -> Result<(Vec<bool>, Vec<bool>), String> {
        let mut matched = vec![false; self.nodes.len()];
        let mut retained = vec![false; self.nodes.len()];
        for &id in targets {
            permit.check()?;
            matched[id] = true;
            let mut ancestor = Some(id);
            while let Some(id) = ancestor {
                if std::mem::replace(&mut retained[id], true) {
                    break;
                }
                ancestor = self.nodes[id].parent;
            }
        }
        Ok((matched, retained))
    }

    fn retained_children<'a>(
        &'a self,
        id: usize,
        retained: &'a [bool],
        flatten: bool,
    ) -> impl Iterator<Item = usize> + 'a {
        self.nodes[id]
            .children
            .iter()
            .copied()
            .filter(move |&child| {
                retained[child] && !(flatten && self.presentation_boundary(child))
            })
    }

    fn presentation_boundary(&self, id: usize) -> bool {
        let node = &self.nodes[id];
        self.home.as_deref() == Some(node.path.as_path())
            || node.parent.is_some_and(|parent| {
                let path = self.nodes[parent].path.as_path();
                self.home.as_deref() == Some(path) || path == Path::new("/")
            })
    }

    fn forest_roots(
        &self,
        targets: &[usize],
        matched: &[bool],
        retained: &[bool],
        permit: &WorkerPermit,
    ) -> Result<Vec<usize>, String> {
        let mut roots = Vec::new();
        let mut seen = vec![false; self.nodes.len()];
        for &target in targets {
            permit.check()?;
            let mut id = target;
            while !self.presentation_boundary(id) {
                permit.check()?;
                let Some(parent) = self.nodes[id].parent else {
                    break;
                };
                id = parent;
            }
            if std::mem::replace(&mut seen[id], true) {
                continue;
            }
            while !matched[id] {
                permit.check()?;
                let mut children = self.retained_children(id, retained, true);
                let Some(child) = children.next() else { break };
                if children.next().is_some() {
                    break;
                }
                id = child;
            }
            roots.push(id);
        }
        Ok(roots)
    }

    /// Match a one-directory listing built from `base` followed by its
    /// children: `filter` matches child names only, and `base` itself is a
    /// target while the filter is empty. Rows are flat, so each is a leaf.
    pub(crate) fn prepare_listing(
        &self,
        base: &Path,
        filter: &str,
        partial: bool,
        permit: &WorkerPermit,
    ) -> Result<PreparedPathQuery, String> {
        let matcher = Orderless::with_options(filter, QueryOptions::PATH);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let mut targets = Vec::new();
        let mut seen = vec![false; self.nodes.len()];
        for &id in &self.ranked {
            permit.check()?;
            let node = &self.nodes[id];
            let keep = if node.path.as_os_str() == base.as_os_str() {
                filter.trim().is_empty()
            } else {
                node.path
                    .file_name()
                    .is_some_and(|name| matcher.matches(name.to_string_lossy().as_ref()))
            };
            if keep && !std::mem::replace(&mut seen[id], true) {
                targets.push(u32::try_from(id).expect("path-tree node limit fits u32"));
            }
        }
        Ok(PreparedPathQuery {
            query: filter.to_owned(),
            // The listed directory; a listing projection never narrows.
            scope: Some(base.to_owned()),
            projects_only: false,
            listing: true,
            partial,
            shown: Vec::new(),
            #[cfg(test)]
            visits: targets.len(),
            targets,
        })
    }

    fn match_targets(
        &self,
        query: &str,
        scope: Option<&Path>,
        projects_only: bool,
        candidates: Option<&[u32]>,
        permit: &WorkerPermit,
    ) -> Result<MatchedTargets, String> {
        let matcher = Orderless::with_options(query, QueryOptions::PATH);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let scope_id = scope.and_then(|scope| {
            self.nodes
                .iter()
                .position(|node| node.path.as_os_str() == scope.as_os_str())
        });
        let mut matched = vec![false; self.nodes.len()];
        let mut targets = Vec::new();
        #[cfg(test)]
        let mut visits = 0;
        let all = if candidates.is_some() {
            &[][..]
        } else {
            self.ranked.as_slice()
        };
        let retained = candidates.unwrap_or(&[]);
        for ranked in all
            .iter()
            .copied()
            .chain(retained.iter().map(|&id| id as usize))
        {
            permit.check()?;
            #[cfg(test)]
            {
                visits += 1;
            }
            let id = if projects_only {
                let Some(project) = self.nodes[ranked].project_ancestor else {
                    continue;
                };
                project
            } else {
                ranked
            };
            let node = &self.nodes[id];
            if matched[id]
                || (scope.is_some()
                    && scope_id.is_none_or(|scope| self.common_ancestor(scope, id) != Some(scope)))
            {
                continue;
            }
            if !matcher.matches(&node.label)
                && !matcher.matches(node.path.to_string_lossy().as_ref())
            {
                continue;
            }
            matched[id] = true;
            targets.push(u32::try_from(id).expect("path-tree node limit fits u32"));
        }
        Ok(MatchedTargets {
            targets,
            #[cfg(test)]
            visits,
        })
    }

    /// One styled row for node `id` at `depth` after its connector `prefix`.
    /// `targeting` is (projects only, the node matched). A `name_only` row
    /// shows its final component; otherwise the full home-relative path.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is one fact of the row the tree and listing layouts share"
    )]
    fn row(
        &self,
        id: usize,
        depth: usize,
        prefix: String,
        columns: usize,
        matcher: &Orderless,
        targeting: (bool, bool),
        name_only: bool,
    ) -> EntryRow {
        let (projects_only, matched) = targeting;
        let node = &self.nodes[id];
        // Keep a label visible in very narrow windows and deeply nested trees.
        let prefix = if columns <= 4 {
            String::new()
        } else {
            compact_path_label(&prefix, columns - 4).into_owned()
        };
        let label = if name_only { &node.name } else { &node.label };
        let label = format!(
            "{}{DIRECTORY_SUFFIX}",
            label.trim_end_matches(DIRECTORY_SUFFIX)
        );
        let label_columns = columns.saturating_sub(visible_width(&prefix));
        let fitted = if label_columns == 0 {
            String::new()
        } else {
            if self.end_elision && name_only {
                shorten_label(&label, label_columns)
            } else {
                compact_path_label(&label, label_columns).into_owned()
            }
        };
        let offset = prefix.chars().count();
        let highlights = matcher
            .ranges(&fitted)
            .into_iter()
            .map(|(a, b)| (a + offset, b + offset))
            .collect();
        let face = if node.project {
            faces::PATH_TREE_PROJECT
        } else if node.project_ancestor.is_some() {
            faces::PATH_TREE_DIRECTORY
        } else {
            faces::PATH_TREE_ANCESTOR
        };
        let mut styled = format!("{}{prefix}\x1b[0m{}", faces::PATH_TREE_CONNECTOR, face);
        // A compact root can include its project component. Color only that
        // component, leaving the path inside the project in normal text.
        if !name_only
            && !node.project
            && let Some(project) = node.project_ancestor
        {
            let project = &self.nodes[project];
            let basename = project
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let end = project.label.chars().count();
            let start = end.saturating_sub(basename.chars().count());
            let skipped = label.chars().count().saturating_sub(fitted.chars().count());
            let mut active = face;
            for (column, ch) in fitted.chars().enumerate() {
                let original = column + skipped;
                let wanted = if (start..end).contains(&original) {
                    faces::PATH_TREE_PROJECT
                } else {
                    face
                };
                if wanted != active {
                    styled.push_str(wanted.ansi);
                    active = wanted;
                }
                styled.push(ch);
            }
        } else {
            styled.push_str(&fitted);
        }
        styled.push_str("\x1b[0m");
        let target = (!projects_only || matched).then(|| (node.path.clone(), true));
        EntryRow {
            candidate: None,
            entry: Some(id),
            selects: if target.is_some() {
                RowSelects::Directory
            } else {
                RowSelects::Nothing
            },
            link: None,
            hit_line_column: None,
            text: styled,
            highlights,
            level: depth,
            matched,
            target,
            location: None,
        }
    }

    /// Format one previously matched set using the existing tree layout.
    pub(crate) fn project_prepared(
        &self,
        prepared: &PreparedPathQuery,
        geometry: (usize, usize),
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let (budget, columns) = geometry;
        let query = prepared.query.as_str();
        let scope = prepared.scope.as_deref();
        let projects_only = prepared.projects_only;
        let target_ids = &prepared.targets;
        let matcher = Orderless::with_options(query, QueryOptions::PATH);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let scope_id = scope.and_then(|scope| {
            self.nodes
                .iter()
                .position(|node| node.path.as_os_str() == scope.as_os_str())
        });
        let targets: Vec<usize> = target_ids.iter().map(|&id| id as usize).collect();
        let (matches, retained) = self.retained_nodes(&targets, permit)?;
        let mut root = targets.first().copied();
        for &target in &targets {
            permit.check()?;
            root = root.and_then(|common| self.common_ancestor(common, target));
        }
        let common = root;
        // A narrowed root remains present even if it is not a ranked result.
        if !targets.is_empty() && scope.is_some() {
            root = scope_id;
        }
        let mut rows = Vec::new();
        if prepared.listing {
            for &id in &targets {
                permit.check()?;
                let name_only = scope.is_none_or(|base| self.nodes[id].path != base);
                // The marker column every tree row starts with.
                let mut prefix = String::new();
                directory_prefix(&mut prefix, [], None);
                rows.push(self.row(id, 0, prefix, columns, &matcher, (false, true), name_only));
            }
        }
        let mut stack = Vec::new();
        if self.forest && scope.is_none() && !prepared.listing {
            for id in self
                .forest_roots(&targets, &matches, &retained, permit)?
                .into_iter()
                .rev()
            {
                stack.push((id, 0, Vec::<bool>::new()));
            }
        } else if let Some(root) = root.filter(|_| !prepared.listing) {
            stack.push((root, 0, Vec::<bool>::new()));
        }
        while let Some((id, depth, chain)) = stack.pop() {
            permit.check()?;
            let mut prefix = String::new();
            directory_prefix(
                &mut prefix,
                chain.iter().take(chain.len().saturating_sub(1)).copied(),
                chain.last().copied(),
            );
            rows.push(self.row(
                id,
                depth,
                prefix,
                columns,
                &matcher,
                (projects_only, matches[id]),
                depth != 0,
            ));
            let children: Vec<_> = self
                .retained_children(id, &retained, self.forest && scope.is_none())
                .collect();
            for (position, &child) in children.iter().enumerate().rev() {
                let mut next_chain = chain.clone();
                next_chain.push(position + 1 < children.len());
                stack.push((child, depth + 1, next_chain));
            }
        }
        let selected = selected
            .filter(|selected| {
                rows.iter().any(|row| {
                    row.target
                        .as_ref()
                        .is_some_and(|(path, _)| path.as_os_str() == selected.as_os_str())
                })
            })
            .map(Path::to_owned)
            .or_else(|| {
                if query.trim().is_empty() {
                    common
                        .filter(|&id| {
                            !self.forest
                                || scope.is_some()
                                || rows.iter().any(|row| {
                                    row.target.as_ref().is_some_and(|(path, _)| {
                                        path.as_os_str() == self.nodes[id].path.as_os_str()
                                    })
                                })
                        })
                        .filter(|&id| {
                            self.nodes[id].parent.is_some() && (!projects_only || matches[id])
                        })
                        .or_else(|| targets.first().copied())
                        .map(|id| self.nodes[id].path.clone())
                } else {
                    rows.iter()
                        .find(|row| row.matched)
                        .and_then(|row| row.target.as_ref().map(|(path, _)| path.clone()))
                }
            });
        if prepared.listing {
            // A listing's rows index its own tree, not the snapshot's.
            for row in &mut rows {
                row.entry = None;
            }
        }
        Ok(EntryProjection {
            segments: Vec::new(),
            keyboard_start_row: 0,
            match_face: crate::faces::SEARCH_MATCH,
            matched: targets.len(),
            overflow: rows.len() > budget,
            rows,
            partial: prepared.partial,
            selected,
        })
    }
}

#[cfg(test)]
mod tests;
