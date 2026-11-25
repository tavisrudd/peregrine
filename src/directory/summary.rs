use super::links::{LinkView, link_components, resolve_drawn};
use super::{Children, ContentScope, EntryKind, Facts, LinkTarget, QueryFacts};
use crate::entry_source::EntrySegment;
use crate::event_trace;
use crate::faces::{OUTLINE_FRONT_MATTER, OUTLINE_PATH, SEARCH_LINE, SyntaxColours, SyntaxTheme};
use crate::glyph_width::visible_width;
use crate::mode::directory_faces::{
    DIRECTORY_ENTRY_SYMLINK, DIRECTORY_ENTRY_SYMLINK_BROKEN, DIRECTORY_ENTRY_SYMLINK_TARGET,
};
use crate::{search_pattern::syntax::DirectoryQuery, worker::WorkerPermit};
use pere_core::faces::FaceRef;
use pere_core::mode::{Catalog, Icon, MajorMode};
use std::{
    collections::{HashSet, VecDeque},
    ffi::OsStr,
    fmt::Write,
    mem::size_of,
    ops::{Range, RangeInclusive},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Match,
    Context,
    Root,
    Unlisted(usize),
    Unexplored,
}

#[derive(Debug)]
pub(crate) struct Row {
    /// Real rows identify an immutable facts entry; omission rows never do.
    pub(crate) entry: Option<usize>,
    pub(crate) depth: usize,
    pub(crate) kind: RowKind,
    pub(crate) text: String,
    /// Character offsets in the complete displayed row, as Orderless uses.
    pub(crate) highlights: Vec<(usize, usize)>,
    /// What the row's entry resolves to, when it is a link.
    pub(crate) link: Option<LinkTarget>,
}

#[derive(Debug)]
pub(crate) struct Summary {
    pub(crate) segments: Vec<EntrySegment>,
    pub(crate) rows: Vec<Row>,
    pub(crate) matched: usize,
    pub(crate) selected: Option<usize>,
    /// Root entries and a protected selected path may require scrolling.
    pub(crate) overflow: bool,
    pub(crate) partial: bool,
}

pub(super) fn prepare(
    facts: &Facts,
    query: &str,
    budget: usize,
    selected: Option<&Path>,
    syntax: &ExcerptSyntax<'_>,
    permit: &WorkerPermit,
) -> Result<Summary, String> {
    let query = facts.prepare_query(
        &DirectoryQuery::parse(query),
        ContentScope::default(),
        permit,
    )?;
    project(facts, &query, budget, usize::MAX, selected, syntax, permit)
}

pub(super) fn project(
    facts: &Facts,
    query: &QueryFacts,
    budget: usize,
    columns: usize,
    selected: Option<&Path>,
    syntax: &ExcerptSyntax<'_>,
    permit: &WorkerPermit,
) -> Result<Summary, String> {
    let plan = plan(facts, query, budget, selected, permit)?;
    format(facts, query, budget, columns, &plan, syntax, permit)
}

/// A projection-local index over the retained source identities. The dense
/// discovery path needs no mapping; sparse queries visit only their closure.
struct Tree<'a> {
    facts: &'a Facts,
    indices: Option<&'a [u32]>,
}
impl Tree<'_> {
    fn len(&self) -> usize {
        self.indices.map_or(self.facts.len(), <[u32]>::len)
    }
    fn source(&self, entry: usize) -> usize {
        self.indices.map_or(entry, |ids| ids[entry] as usize)
    }
    fn local(&self, source: usize) -> Option<usize> {
        match self.indices {
            None => (source < self.facts.len()).then_some(source),
            Some(ids) => u32::try_from(source)
                .ok()
                .and_then(|id| ids.binary_search(&id).ok()),
        }
    }
    fn parent(&self, entry: usize) -> Option<usize> {
        self.facts.nodes[self.source(entry)]
            .parent()
            .and_then(|parent| self.local(parent))
    }
    fn children(&self, entry: usize) -> Range<usize> {
        let children = self.facts.nodes[self.source(entry)].children();
        match self.indices {
            None => children,
            Some(ids) => {
                let start = ids.partition_point(|&id| (id as usize) < children.start);
                let end = ids.partition_point(|&id| (id as usize) < children.end);
                start..end
            }
        }
    }
    fn is_dir(&self, entry: usize) -> bool {
        self.facts.is_dir(self.source(entry))
    }
    fn label(&self, entry: usize) -> &str {
        self.facts.label(self.source(entry))
    }
}

/// Width-independent decisions, tied to the facts and query that created them.
pub(super) struct Plan {
    #[cfg(test)]
    pub(super) parent_visits: usize,
    visible: Vec<bool>,
    omitted: Vec<usize>,
    shown: Vec<usize>,
    used: usize,
    joined: Vec<Join>,
    sibling_after: Vec<bool>,
    matched: usize,
    selected: Option<usize>,
    indices: Option<Vec<u32>>,
}

impl Plan {
    #[cfg(test)]
    pub(super) fn retained_nodes(&self, facts: &Facts) -> usize {
        self.indices.as_ref().map_or(facts.len(), Vec::len)
    }
    pub(super) fn retained_bytes(&self) -> usize {
        self.indices
            .as_ref()
            .map_or_default(|ids| ids.capacity() * size_of::<u32>())
            + self.visible.capacity()
            + self.sibling_after.capacity()
            + (self.omitted.capacity() + self.shown.capacity()) * size_of::<usize>()
            + self.joined.capacity() * size_of::<Join>()
    }
}

pub(super) fn plan(
    facts: &Facts,
    query: &QueryFacts,
    budget: usize,
    selected: Option<&Path>,
    permit: &WorkerPermit,
) -> Result<Plan, String> {
    plan_with_topology(facts, query, budget, selected, false, permit)
}

/// The dense topology is retained as a differential oracle for sparse plans.
fn plan_with_topology(
    facts: &Facts,
    query: &QueryFacts,
    budget: usize,
    selected: Option<&Path>,
    dense: bool,
    permit: &WorkerPermit,
) -> Result<Plan, String> {
    permit.check()?;
    // Choosing visible rows and writing their text are the projection's two
    // costs; each stage covers one whole pass, never one row.
    let layout_stage = event_trace::stage("directory summary layout");
    let count = facts.len();
    if query.fact_count != count {
        return Err("Directory query belongs to another discovery snapshot".to_owned());
    }
    #[cfg(test)]
    let mut parent_visits = 0;
    // Sparse source identities include only matches and their unique ancestors.
    // Empty unfiltered queries retain the existing dense discovery topology.
    let sparse = if query.matches.len() == count.saturating_sub(1) {
        None
    } else {
        let mut retained = HashSet::with_capacity(
            query
                .matches
                .len()
                .saturating_mul(2)
                .saturating_add(128)
                .min(count),
        );
        retained.insert(0u32);
        for entry in query.matches.iter() {
            permit.check()?;
            let mut node = entry;
            while retained.insert(u32::try_from(node).expect("bounded node index")) {
                #[cfg(test)]
                {
                    parent_visits += 1;
                }
                let Some(parent) = facts.nodes[node].parent() else {
                    break;
                };
                node = parent;
            }
        }
        let mut indices: Vec<_> = retained.into_iter().collect();
        indices.sort_unstable();
        Some(indices)
    };
    let retained = if dense {
        sparse.as_ref().map(|indices| {
            let mut retained = vec![false; count];
            for &entry in indices {
                retained[entry as usize] = true;
            }
            retained
        })
    } else {
        None
    };
    let indices = if dense { None } else { sparse };
    let tree = Tree {
        facts,
        indices: indices.as_deref(),
    };
    let count = tree.len();
    let retained = retained.unwrap_or_else(|| vec![true; count]);
    let mut matches = vec![false; count];
    let mut survivors = query.matches.iter().peekable();
    for (entry, is_match) in matches.iter_mut().enumerate() {
        if survivors
            .peek()
            .is_some_and(|&source| source == tree.source(entry))
        {
            *is_match = true;
            survivors.next();
        }
    }
    let selected = selected_source(query, selected, |path, eligible| {
        selected_entry(&tree, path, eligible, permit)
    })?
    .and_then(|entry| tree.local(entry));
    #[cfg(test)]
    query.count_layout();
    let Layout {
        visible,
        omitted,
        shown,
        used,
        joined,
        ..
    } = layout_in(&tree, &retained, &matches, selected, budget, permit)?;
    let mut sibling_after = vec![false; count];
    let mut spread_last = Vec::new();
    for parent in 0..count {
        permit.check()?;
        let mut last = None;
        for child in tree.children(parent).filter(|child| visible[*child]) {
            if let Some(previous) = last.replace(child) {
                sibling_after[previous] = true;
            }
        }
        if let Some(last) = last {
            sibling_after[last] =
                omission_rows(facts, tree.source(parent), shown[parent], omitted[parent]) != 0;
            if joined[parent] == Join::Spread {
                spread_last.push((last, parent));
            }
        }
    }
    for (last, mut head) in spread_last {
        while let Some(parent) = tree.parent(head) {
            if joined[parent] != Join::Compacted {
                break;
            }
            head = parent;
        }
        sibling_after[last] = sibling_after[head];
    }
    let matched = query.matches.len();
    drop(layout_stage);
    Ok(Plan {
        #[cfg(test)]
        parent_visits,
        visible,
        omitted,
        shown,
        used,
        joined,
        sibling_after,
        matched,
        selected,
        indices,
    })
}

pub(super) fn format(
    facts: &Facts,
    query: &QueryFacts,
    budget: usize,
    columns: usize,
    plan: &Plan,
    syntax: &ExcerptSyntax<'_>,
    permit: &WorkerPermit,
) -> Result<Summary, String> {
    permit.check()?;
    let catalog = syntax.catalog;
    let Plan {
        visible,
        omitted,
        shown,
        used,
        joined,
        sibling_after,
        matched,
        selected,
        indices,
        ..
    } = plan;
    let tree = Tree {
        facts,
        indices: indices.as_deref(),
    };
    // Read the drawn rows' links not read before, so the rows format from
    // a local copy without the link cache's lock. Only drawn rows read
    // theirs, so resolution grows with what is listed.
    let link_stage = event_trace::stage("directory summary links");
    let drawn_links = (1..tree.len())
        .filter(|&entry| visible[entry])
        .map(|entry| tree.source(entry))
        .filter(|&source| facts.kind(source) == EntryKind::Symlink);
    let drawn = resolve_drawn(facts, drawn_links.clone().count(), drawn_links, permit)?;
    drop(link_stage);
    let _rows_stage = event_trace::stage("directory summary rows");
    let mut rows = Vec::with_capacity(*used);
    let mut segments = Vec::new();
    // Each item carries the displayed level of its row: a compacted chain
    // shares one row, so its entries below the first take no level. The
    // last item is the entry whose name starts the row: the item itself, or
    // the head of the chain whose spread directory the item belongs to.
    let mut stack = vec![(0, false, 0, 0)];
    // The face of directory names leading a joined row.
    let directory_face = catalog.listing_icon(Path::new(""), true).face;
    // Icons select from each entry's real path, so full-path rules match;
    // one buffer is reused for every row.
    let mut entry_path = PathBuf::new();
    let mut prefix_chain = Vec::with_capacity(128);
    let mut prefix_text = String::with_capacity(128 * 5 + 4);
    while let Some((entry, after_children, level, head)) = stack.pop() {
        permit.check()?;
        let node = &facts.nodes[tree.source(entry)];
        if after_children {
            // A directory with no shown children carries its omission inline.
            if shown[entry] == 0 {
                continue;
            }
            let unexplored = tree.is_dir(entry) && node.state != Children::Complete;
            if omitted[entry] != 0 {
                let (prefix, _, _) = tree_prefix(
                    &tree,
                    entry,
                    sibling_after,
                    joined,
                    Some(unexplored),
                    &mut prefix_chain,
                    &mut prefix_text,
                );
                rows.push(Row {
                    entry: None,
                    depth: level + 1,
                    kind: RowKind::Unlisted(omitted[entry]),
                    text: format!(
                        "{}{prefix}{}{} unlisted\x1b[0m",
                        OUTLINE_PATH, OUTLINE_FRONT_MATTER, omitted[entry]
                    ),
                    highlights: Vec::new(),
                    link: None,
                });
            }
            if unexplored {
                let (prefix, _, _) = tree_prefix(
                    &tree,
                    entry,
                    sibling_after,
                    joined,
                    Some(false),
                    &mut prefix_chain,
                    &mut prefix_text,
                );
                // Shown children with incomplete contents: a limit or a read
                // error stopped the directory, never the depth limit.
                rows.push(Row {
                    entry: None,
                    depth: level + 1,
                    kind: RowKind::Unexplored,
                    text: format!(
                        "{}{prefix}{}? unlisted\x1b[0m",
                        OUTLINE_PATH, OUTLINE_FRONT_MATTER
                    ),
                    highlights: Vec::new(),
                    link: None,
                });
            }
            continue;
        }
        let (prefix, prefix_ancestors, prefix_has_branch) = tree_prefix(
            &tree,
            entry,
            sibling_after,
            joined,
            None,
            &mut prefix_chain,
            &mut prefix_text,
        );
        // The row ends at the deepest entry of a compacted chain, which is
        // its identity; the chain's names lead to it like a relative path.
        let mut tail = entry;
        while joined[tail] == Join::Compacted {
            tail = compacted_child(&tree, visible, tail);
        }
        if joined[tail] == Join::Spread {
            // Each retained entry of a spread directory takes a row of its
            // own in the directory's place, led by the directory's path.
            for child in tree.children(tail).rev() {
                if visible[child] {
                    stack.push((child, false, level, head));
                }
            }
            continue;
        }
        let joined_row = head != tail;
        let mut label_bytes = tree.label(tail).len();
        if joined_row {
            label_bytes = 0;
            let mut segment = head;
            loop {
                label_bytes = label_bytes.saturating_add(1 + tree.label(segment).len());
                if segment == tail {
                    break;
                }
                segment = next_segment(&tree, visible, joined, segment, entry);
            }
        }
        let link = if tail == 0 {
            facts.root_link().map(|link| link.view())
        } else {
            drawn.get(tree.source(tail))
        };
        let mut file_face = None;
        let icon = match link {
            Some(link) => {
                let (icon, face) = link_icon(link.resolved, catalog, || {
                    facts.write_path(tree.source(tail), &mut entry_path);
                    entry_path.as_path()
                });
                // A file link usually names its target: its own face is
                // then the target's, with no second catalog lookup.
                if names_its_target(link.text, tree.label(tail)) {
                    file_face = face;
                }
                icon
            }
            None if tree.is_dir(tail) => catalog.listing_icon(Path::new(""), true),
            None => {
                facts.write_path(tree.source(tail), &mut entry_path);
                catalog.listing_icon(&entry_path, false)
            }
        };
        // UTF-8 byte lengths bound the prefix, labels and icon. Connector
        // cells are derived only when a joined row fails this quick fit check.
        let label_budget = elision_label_budget(
            joined_row,
            label_bytes,
            prefix,
            (prefix_ancestors, prefix_has_branch),
            icon.glyph,
            columns,
            visible_width,
        );
        let elision = if let Some(label_budget) = label_budget {
            prefix_chain.clear();
            let mut segment = head;
            loop {
                prefix_chain.push(segment);
                if segment == tail {
                    break;
                }
                segment = next_segment(&tree, visible, joined, segment, entry);
            }
            let ascii_labels = prefix_chain
                .iter()
                .all(|&segment| tree.label(segment).is_ascii());
            let (full_label_cells, basename_cells) = if ascii_labels {
                (
                    label_bytes.saturating_sub(usize::from(!tree.is_dir(tail))),
                    tree.label(tail).len() + usize::from(tree.is_dir(tail)),
                )
            } else {
                let mut full_label_cells = usize::from(tree.is_dir(tail));
                let mut basename_cells = 0;
                for (index, &segment) in prefix_chain.iter().enumerate() {
                    let cells = visible_width(tree.label(segment));
                    full_label_cells = full_label_cells
                        .saturating_add(cells)
                        .saturating_add(usize::from(index > 0));
                    if segment == tail {
                        basename_cells = cells.saturating_add(usize::from(tree.is_dir(tail)));
                    }
                }
                (full_label_cells, basename_cells)
            };
            // An elided link row keeps one cell past its name for the `@`
            // cue, when its name fits without it.
            let label_budget = if link.is_some() && basename_cells < label_budget {
                label_budget - 1
            } else {
                label_budget
            };
            if full_label_cells <= label_budget || basename_cells > label_budget {
                None
            } else {
                let marker_room = label_budget.saturating_sub(basename_cells);
                if marker_room == 0 {
                    Some((0, false, false))
                } else {
                    let marker_slash = marker_room >= 2;
                    let mut retained = 0;
                    let mut used = 0usize;
                    for &ancestor in prefix_chain.iter().take(prefix_chain.len() - 1) {
                        let label = tree.label(ancestor);
                        let cells = if ascii_labels {
                            label.len()
                        } else {
                            visible_width(label)
                        };
                        let cost = cells.saturating_add(1);
                        if used.saturating_add(cost)
                            > marker_room.saturating_sub(1 + usize::from(marker_slash))
                        {
                            break;
                        }
                        used += cost;
                        retained += 1;
                    }
                    Some((retained, marker_slash, true))
                }
            }
        } else {
            None
        };
        // Faces, the icon, separators and the folded marker fit the slack.
        // The target and up to six face sequences around it.
        let link_bytes = link.map_or(0, |link| link.text.len() + 192);
        let mut text = String::with_capacity(prefix.len() + label_bytes + link_bytes + 128);
        let _ = write!(text, "{}{prefix}{}{} ", OUTLINE_PATH, icon.face, icon.glyph);
        let mut offset = prefix.chars().count() + icon.glyph.chars().count() + 1;
        let mut spans = Vec::new();
        if let Some((retained, marker_slash, include_marker)) = elision {
            // The leading directories keep the directory face; only the
            // entry the row stands for takes its own. Omitted names have no
            // match spans; the marker is presentation, not source text.
            let _ = write!(text, "\x1b[0m{}", directory_face);
            for (index, &segment) in prefix_chain.iter().take(retained).enumerate() {
                if index > 0 {
                    text.push('/');
                    offset += 1;
                }
                let label = tree.label(segment);
                text.push_str(label);
                spans.extend(
                    query
                        .highlights(tree.source(segment))
                        .iter()
                        .map(|&(start, end)| (start as usize + offset, end as usize + offset)),
                );
                offset += label.chars().count();
            }
            if include_marker {
                if retained > 0 {
                    text.push('/');
                    offset += 1;
                }
                let _ = write!(text, "\x1b[0m{}…", OUTLINE_FRONT_MATTER);
                offset += 1;
            }
            if include_marker && marker_slash {
                text.push('/');
                offset += 1;
            }
            let _ = write!(text, "\x1b[0m{}", icon.face);
            text.push_str(tree.label(tail));
            spans.extend(
                query
                    .highlights(tree.source(tail))
                    .iter()
                    .map(|&(start, end)| (start as usize + offset, end as usize + offset)),
            );
        } else {
            let mut segment = head;
            if head != tail {
                // The leading directories keep the directory face; only the
                // entry the row stands for takes its own.
                let _ = write!(text, "\x1b[0m{}", directory_face);
            }
            loop {
                if segment == tail && head != tail {
                    let _ = write!(text, "\x1b[0m{}", icon.face);
                }
                let label = tree.label(segment);
                text.push_str(label);
                spans.extend(
                    query
                        .highlights(tree.source(segment))
                        .iter()
                        .map(|&(start, end)| (start as usize + offset, end as usize + offset)),
                );
                if segment == tail {
                    break;
                }
                text.push('/');
                offset += label.chars().count() + 1;
                segment = next_segment(&tree, visible, joined, segment, entry);
            }
        }
        // A link's name is the link: never a trailing `/` (the root may be one).
        if tree.is_dir(tail) && link.is_none() && !tree.label(tail).ends_with('/') {
            text.push('/');
        }
        text.push_str("\x1b[0m");
        if let Some(link) = link {
            // After the name, so match highlights keep their offsets. The
            // target takes the cells the prefix, icon and name leave; a row
            // with a content excerpt keeps them for the excerpt.
            let room = if columns == usize::MAX {
                usize::MAX
            } else {
                columns.saturating_sub(visible_width(&text))
            };
            let bare = query.content(tree.source(tail)).is_some();
            write_link_target(
                &mut text,
                link,
                room,
                bare,
                catalog,
                file_face,
                (&mut segments, rows.len(), 0),
            );
        }
        // Each segment's spans are sorted and unique within its label, and
        // the segments follow one another: the row's spans need no sort.
        debug_assert!(spans.windows(2).all(|pair| pair[0] < pair[1]));
        if is_folded(facts, tree.source(tail), shown[tail], omitted[tail]) {
            // After the name, so match highlights keep their offsets.
            let _ = write!(text, "{}{FOLDED_MARKER}\x1b[0m", OUTLINE_FRONT_MATTER);
        }
        rows.push(Row {
            entry: Some(tree.source(tail)),
            depth: level,
            kind: if entry == 0 {
                RowKind::Root
            } else if query.matches.contains(tree.source(tail)) {
                RowKind::Match
            } else {
                RowKind::Context
            },
            text,
            highlights: spans,
            link: link.map(|link| link.resolved),
        });
        stack.push((tail, true, level, tail));
        for child in tree.children(tail).rev() {
            if visible[child] {
                stack.push((child, false, level + 1, child));
            }
        }
    }
    if query.content_scope().is_some() {
        // Read actual prepared row widths rather than estimating tree connectors,
        // icon width or sanitized labels. Long names retain a minimum gap.
        let widest = rows
            .iter()
            .filter(|row| row.entry.and_then(|entry| query.content(entry)).is_some())
            .map(|row| visible_width(&row.text))
            .max()
            .unwrap_or(0);
        let excerpt_column = widest.saturating_add(4).min(columns / 2);
        let mut syntax_bytes = 0usize;
        for row in &mut rows {
            permit.check()?;
            let Some(hit) = row.entry.and_then(|entry| query.content(entry)) else {
                continue;
            };
            let gap = excerpt_column
                .saturating_sub(visible_width(&row.text))
                .max(4);
            append_content_excerpt(
                &mut row.text,
                &mut row.highlights,
                hit,
                gap,
                &mut syntax_bytes,
                syntax,
                permit,
            );
        }
    }
    Ok(Summary {
        segments,
        overflow: rows.len() > budget,
        rows,
        matched: *matched,
        selected: selected.map(|entry| tree.source(entry)),
        partial: query.partial,
    })
}

/// How a shown directory shares rows with the entries below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Join {
    /// The directory has a row of its own.
    None,
    /// The directory shares its only shown entry's row.
    Compacted,
    /// The directory has no row: each of its shown entries takes one in its
    /// place, led by the directory's name.
    Spread,
}

/// Which entries a summary shows and the rows they cost, before any text.
pub(super) struct Layout {
    pub(super) visible: Vec<bool>,
    omitted: Vec<usize>,
    shown: Vec<usize>,
    pub(super) used: usize,
    /// How each directory shares its row; every entry is [`Join::None`]
    /// unless the whole result overflows the budget.
    pub(super) joined: Vec<Join>,
    /// Whether the full result tree overflows the budget, the only case in
    /// which directories join their entries' rows.
    joins: bool,
    /// How many directories are [`Join::Spread`].
    spread: usize,
}

impl Layout {
    /// Join the chain below a shown `entry` as [`layout`] describes,
    /// showing each joined directory's entries. Compacting costs no row;
    /// spreading a directory over `n` entries costs `n - 1`, spent only
    /// when they fit `budget` (always without one).
    fn compact_below(
        &mut self,
        tree: &Tree<'_>,
        retained: &[bool],
        matches: &[bool],
        entry: usize,
        budget: Option<usize>,
    ) {
        if !self.joins {
            return;
        }
        let mut link = entry;
        while compacts(tree, matches, link, self.shown[link] + self.omitted[link]) {
            let child = tree.children(link).find(|&child| retained[child]).unwrap();
            self.show(link, child);
            self.joined[link] = Join::Compacted;
            link = child;
        }
        if self.joined[link] != Join::None || !self.spreads(tree, retained, matches, link) {
            return;
        }
        let extra = self.shown[link] + self.omitted[link] - 1;
        if let Some(budget) = budget {
            if self.used.saturating_add(extra) > budget {
                return;
            }
            self.used += extra;
        }
        self.joined[link] = Join::Spread;
        self.spread += 1;
        for child in tree.children(link) {
            if retained[child] {
                self.show(link, child);
                self.compact_below(tree, retained, matches, child, None);
            }
        }
    }

    fn show(&mut self, parent: usize, child: usize) {
        if !self.visible[child] {
            self.visible[child] = true;
            self.omitted[parent] -= 1;
            self.shown[parent] += 1;
        }
    }

    /// Whether `directory` spreads, as [`layout`] describes: a context
    /// directory that would compact but for retaining two or three entries,
    /// each a file or a compacting chain ending at one.
    fn spreads(
        &self,
        tree: &Tree<'_>,
        retained: &[bool],
        matches: &[bool],
        directory: usize,
    ) -> bool {
        let entries = self.shown[directory] + self.omitted[directory];
        if !(2..=SPREAD_ENTRIES).contains(&entries) || !compacts(tree, matches, directory, 1) {
            return false;
        }
        tree.children(directory)
            .filter(|&child| retained[child])
            .all(|mut link| {
                while compacts(tree, matches, link, self.shown[link] + self.omitted[link]) {
                    link = tree.children(link).find(|&child| retained[child]).unwrap();
                }
                !tree.is_dir(link)
            })
    }
}

/// The most entries a spread directory lists on rows of their own.
const SPREAD_ENTRIES: usize = 3;

/// Show the root's retained entries and the selected path, then give each
/// level's shown directories one more retained child in turn while the rows
/// fit `budget`.
///
/// When every retained entry fits the budget on its own row, that full
/// tree is the layout. Otherwise shown context directories join rows with
/// their entries. One whose complete contents retain a single entry shows
/// it on its own row, `dir/entry`, at no extra row, and a chain of such
/// directories compacts the same way. One that retains two or three files
/// (or compacting chains ending at files) spreads: each takes a row,
/// `dir/a.org` and `dir/b.org`, in place of the directory's, when the extra
/// rows fit the budget; otherwise it stays folded. The root's entries and
/// the selected path, shown whatever the budget, spread unconditionally. A
/// matching directory keeps its own row so it stays selectable, and so the
/// unfiltered overview, where every entry matches, never joins.
pub(super) fn layout(
    facts: &Facts,
    retained: &[bool],
    matches: &[bool],
    selected: Option<usize>,
    budget: usize,
    permit: &WorkerPermit,
) -> Result<Layout, String> {
    layout_in(
        &Tree {
            facts,
            indices: None,
        },
        retained,
        matches,
        selected,
        budget,
        permit,
    )
}

fn layout_in(
    tree: &Tree<'_>,
    retained: &[bool],
    matches: &[bool],
    selected: Option<usize>,
    budget: usize,
    permit: &WorkerPermit,
) -> Result<Layout, String> {
    let count = tree.len();
    let mut eligible_children = vec![0; count];
    // Rows of the full tree: the root, each retained entry, and a row for
    // each directory with retained entries whose contents are incomplete.
    let mut full = 1;
    for entry in 1..count {
        if retained[entry] {
            eligible_children[tree.parent(entry).unwrap()] += 1;
            full += 1;
        }
    }
    if full <= budget {
        // Only a result this small can fit, so only it needs the count.
        full += (0..count)
            .filter(|&entry| {
                eligible_children[entry] != 0
                    && tree.facts.nodes[tree.source(entry)].state != Children::Complete
            })
            .count();
    }
    let mut visible = vec![false; count];
    visible[0] = true;
    // Preserve root-level context and entries, matching broot's default
    // overflow policy. This is separate from descendant summarization.
    for child in tree.children(0) {
        visible[child] = retained[child];
    }
    if let Some(mut entry) = selected {
        loop {
            visible[entry] = true;
            let Some(parent) = tree.parent(entry) else {
                break;
            };
            entry = parent;
        }
    }
    let mut omitted = eligible_children;
    let mut shown = vec![0; count];
    for (entry, is_visible) in visible.iter().enumerate().skip(1) {
        if *is_visible {
            let parent = tree.parent(entry).unwrap();
            omitted[parent] -= 1;
            shown[parent] += 1;
        }
    }
    let mut out = Layout {
        visible,
        omitted,
        shown,
        used: 0,
        joined: vec![Join::None; count],
        joins: full > budget,
        spread: 0,
    };
    // Entries shown so far are the root's and the selected path's.
    for child in tree.children(0) {
        if out.visible[child] {
            out.compact_below(tree, retained, matches, child, None);
        }
    }
    let mut path = selected;
    while let Some(entry) = path {
        out.compact_below(tree, retained, matches, entry, None);
        path = tree.parent(entry);
    }
    // A spread directory's entries each count a row, its own row none.
    let spread = out.spread;
    out.used = (0..count)
        .filter(|entry| out.visible[*entry])
        .map(|entry| {
            let own = tree
                .parent(entry)
                .is_none_or(|parent| out.joined[parent] != Join::Compacted);
            usize::from(own)
                + omission_rows(
                    tree.facts,
                    tree.source(entry),
                    out.shown[entry],
                    out.omitted[entry],
                )
        })
        .sum::<usize>()
        - spread;
    // Each level gives the shown directories of the level above one child
    // in turn, in tree order: the order breadth-first discovery visits them.
    let mut parents = vec![0];
    while !parents.is_empty() {
        let mut level: VecDeque<_> = parents
            .iter()
            .map(|&parent| (parent, tree.children(parent).start))
            .collect();
        while let Some((parent, mut cursor)) = level.pop_front() {
            permit.check()?;
            let end = tree.children(parent).end;
            while cursor < end && !retained[cursor] {
                cursor += 1;
            }
            if cursor == end {
                continue;
            }
            let entry = cursor;
            level.push_back((parent, cursor + 1));
            if !out.visible[entry] {
                // A newly shown entry has no shown children, so its own
                // omission is the inline marker and costs no row; its parent
                // may gain or lose an omission row. A compacted chain below
                // it shares its row and ends folded, so it costs nothing.
                let (shown, omitted) = (out.shown[parent], out.omitted[parent]);
                let before = omission_rows(tree.facts, tree.source(parent), shown, omitted);
                let after = omission_rows(tree.facts, tree.source(parent), shown + 1, omitted - 1);
                let additional = 1 + after - before;
                if out.used.saturating_add(additional) > budget {
                    continue;
                }
                out.visible[entry] = true;
                out.omitted[parent] -= 1;
                out.shown[parent] += 1;
                out.used += additional;
                out.compact_below(tree, retained, matches, entry, Some(budget));
            }
        }
        parents = parents
            .iter()
            .flat_map(|&parent| tree.children(parent))
            .filter(|&child| out.visible[child] && tree.is_dir(child))
            .collect();
    }
    Ok(out)
}

/// The entry sharing a compacted directory's row: its only shown child.
fn compacted_child(tree: &Tree<'_>, visible: &[bool], directory: usize) -> usize {
    tree.children(directory)
        .find(|&child| visible[child])
        .unwrap()
}

/// The name after `segment` on a row standing for `entry`: a compacted
/// directory's shown child, or for a spread directory the entry itself,
/// one of its children.
fn next_segment(
    tree: &Tree<'_>,
    visible: &[bool],
    joined: &[Join],
    segment: usize,
    entry: usize,
) -> usize {
    if joined[segment] == Join::Spread {
        entry
    } else {
        compacted_child(tree, visible, segment)
    }
}

/// Which directories the first frame's empty-query summary lists children
/// of, decided while discovery reads them, so the partial scan reads only
/// those. Discovery visits directories breadth first in tree order, the
/// order in which [`layout`] gives each level's directories their first
/// child, so the plan stops at the first directory the layout would fold.
pub(super) struct FirstFramePlan {
    budget: usize,
    /// The depth whose directories are being read, with the layout of
    /// everything above it.
    depth: Option<usize>,
    visible: Vec<bool>,
    used: usize,
}

impl FirstFramePlan {
    pub(super) fn new(budget: usize) -> Self {
        Self {
            budget,
            depth: None,
            visible: Vec::new(),
            used: 0,
        }
    }

    /// Whether `directory`, the next one discovery would read, can have a
    /// child shown. The first directory of each depth lays out the facts
    /// read so far, which places every level above it exactly.
    pub(super) fn admits(
        &mut self,
        facts: &Facts,
        directory: usize,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        let depth = facts.nodes[directory].depth();
        if self.depth != Some(depth) {
            // The empty query: every entry is retained and matches.
            let retained = vec![true; facts.len()];
            let layout = layout(facts, &retained, &retained, None, self.budget, permit)?;
            self.depth = Some(depth);
            self.visible = layout.visible;
            self.used = layout.used;
        }
        Ok(self.visible.get(directory).copied().unwrap_or(false)
            && self.used.saturating_add(1) <= self.budget)
    }

    /// Account for a directory just read: its first child's rows if they
    /// fit, as the layout's first round at this depth spends them. False
    /// when they do not: at most one row is left, which only a later
    /// directory with a single child could use, so discovery stops here.
    pub(super) fn read(&mut self, facts: &Facts, directory: usize) -> bool {
        let children = facts.nodes[directory].children().len();
        if children == 0 {
            return true;
        }
        let cost = 1 + omission_rows(facts, directory, 1, children - 1);
        if self.used.saturating_add(cost) > self.budget {
            return false;
        }
        self.used += cost;
        true
    }
}

/// What a preview scan does with one directory of the depth it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewRead {
    /// The summary does not show the directory, so nothing in it matters.
    Skip,
    /// The directory may have children shown: read its whole listing.
    List,
    /// The directory is shown with none of its children: whether it shows
    /// anything at all decides its folded marker, so one shown entry is enough.
    Probe,
}

/// Which directories an empty-query summary of any height in `heights` needs
/// read, and how, decided one depth at a time while the preview scan reads
/// them.
///
/// The layout gives each level's shown directories one child in turn in tree
/// order, the order the scan visits them, and every child costs at least one
/// row. Laying out the facts read so far before a depth places every level
/// above it exactly; a directory of that depth reached while rows are left can
/// get a child, so it is listed and its first child's rows are spent as the
/// layout's first round would spend them. Once no row is left none can, so
/// the rest are only probed: an empty directory has no folded marker, any
/// other one has. Which entries are shown does not grow monotonically with
/// the height (one more row can let an earlier directory's two-row child in
/// ahead of a later one-row child), so the plan follows each height of the
/// range and reads the union of what each needs: the facts then serve a
/// window of any of those heights, with the rows of a complete scan. Each
/// height costs one layout per depth, so the range stays narrow.
pub(super) struct PreviewPlan {
    /// For each height of the range, the height, its shown entries and the
    /// rows used.
    heights: Vec<(usize, Vec<bool>, usize)>,
}

impl PreviewPlan {
    /// Lay out the facts read so far, before reading the next depth.
    pub(super) fn level(
        facts: &Facts,
        heights: RangeInclusive<usize>,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        // The empty query: every entry is retained and matches.
        let retained = vec![true; facts.len()];
        let heights = heights
            .map(|rows| {
                layout(facts, &retained, &retained, None, rows, permit)
                    .map(|layout| (rows, layout.visible, layout.used))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { heights })
    }

    pub(super) fn decide(&self, directory: usize) -> PreviewRead {
        let mut shown = false;
        for (rows, visible, used) in &self.heights {
            if visible.get(directory).copied().unwrap_or(false) {
                if used < rows {
                    return PreviewRead::List;
                }
                shown = true;
            }
        }
        if shown {
            PreviewRead::Probe
        } else {
            PreviewRead::Skip
        }
    }

    /// Account for a directory just listed: at each height that shows it,
    /// its first child's rows, when they fit, as the layout's first round at
    /// this depth spends them.
    pub(super) fn listed(&mut self, facts: &Facts, directory: usize) {
        let children = facts.nodes[directory].children().len();
        if children == 0 {
            return;
        }
        let cost = 1 + omission_rows(facts, directory, 1, children - 1);
        for (rows, visible, used) in &mut self.heights {
            if visible[directory] && used.saturating_add(cost) <= *rows {
                *used += cost;
            }
        }
    }
}

/// The broken-link icon (Nerd Font `md-link_off`).
pub(crate) const LINK_BROKEN_GLYPH: &str = "\u{F0338}";
/// The icon of a link the scanner may not resolve (Nerd Font `md-lock`).
pub(crate) const LINK_DENIED_GLYPH: &str = "\u{F033E}";
/// What an unreadable link's target reads as; a bare `?` would look like a
/// sanitized control character.
const UNREADABLE_TARGET: &str = "⟨unreadable⟩";

/// A link row's icon: what the link resolves to, in the symlink face. A
/// file's icon is the catalog's for the link's own path, the name the user
/// opens, which `path` writes only when needed; that lookup's listing face
/// is returned too.
pub(crate) fn link_icon<'a>(
    resolved: LinkTarget,
    catalog: &Catalog,
    path: impl FnOnce() -> &'a Path,
) -> (Icon, Option<FaceRef>) {
    let (glyph, face) = match resolved {
        LinkTarget::Directory => (catalog.listing_icon(Path::new(""), true).glyph, None),
        LinkTarget::File | LinkTarget::Other => {
            let icon = catalog.listing_icon(path(), false);
            (icon.glyph, Some(icon.face))
        }
        LinkTarget::Broken | LinkTarget::Unreadable => (LINK_BROKEN_GLYPH, None),
        LinkTarget::Denied => (LINK_DENIED_GLYPH, None),
    };
    let icon = Icon {
        glyph,
        face: DIRECTORY_ENTRY_SYMLINK,
        listing: DIRECTORY_ENTRY_SYMLINK,
    };
    (icon, face)
}

/// The cells of the ` -> ` between a link's name and its target.
const LINK_ARROW_CELLS: usize = 4;
/// Fewer cells than this for a cut target show only ` -> …`.
const LINK_TARGET_MIN_CELLS: usize = 8;
/// How far past a cut a `/` or `-` may move it to a component boundary.
const LINK_CUT_SLACK_CELLS: usize = 4;

/// Append a link's ` -> target` after its name, in the `room` cells the
/// row has left (`usize::MAX` when unbounded). The target is the row's
/// lowest-priority text: the whole of it when it fits; otherwise its
/// rightmost cells after a `…`, starting at a nearby `/` or just after a
/// nearby `-`; with fewer than [`LINK_TARGET_MIN_CELLS`] cells for it, or
/// when `bare` (a row whose content excerpt follows), just ` -> …`; with no
/// room for the arrow, an `@` after the name, as `ls -F` marks links. A
/// target stored without its leading bytes always starts with `…`.
///
/// The target's leading part takes the symlink-target face and its last
/// component the face of what it resolves to: a directory's, with one
/// trailing `/`, the
/// listing face for a file (`file_face` when the caller already has it),
/// the plain face otherwise. A denied link's target is plain throughout; a
/// broken or unreadable link's arrow and target take the broken face.
pub(crate) fn write_link_target(
    text: &mut String,
    link: LinkView<'_>,
    room: usize,
    bare: bool,
    catalog: &Catalog,
    file_face: Option<FaceRef>,
    segments: (&mut Vec<EntrySegment>, usize, usize),
) {
    let resolved = link.resolved;
    let broken = matches!(resolved, LinkTarget::Broken | LinkTarget::Unreadable);
    let (target, stored_cut) = if resolved == LinkTarget::Unreadable {
        (UNREADABLE_TARGET, false)
    } else {
        (link.text, link.cut)
    };
    let arrow = if broken {
        DIRECTORY_ENTRY_SYMLINK_BROKEN.ansi
    } else {
        OUTLINE_FRONT_MATTER.ansi
    };
    let slash = usize::from(resolved == LinkTarget::Directory && !target.ends_with('/'));
    let fits = room == usize::MAX
        || room
            >= LINK_ARROW_CELLS
                + visible_width(target)
                    .saturating_add(slash)
                    .saturating_add(usize::from(stored_cut));
    let start = if !bare && fits {
        0
    } else if !bare && room >= LINK_ARROW_CELLS + LINK_TARGET_MIN_CELLS {
        cut_start(target, room - LINK_ARROW_CELLS - 1 - slash)
    } else if room > LINK_ARROW_CELLS {
        let _ = write!(text, " {arrow}->\x1b[0m {OUTLINE_FRONT_MATTER}…\x1b[0m");
        return;
    } else {
        let _ = write!(text, "{OUTLINE_FRONT_MATTER}@\x1b[0m");
        return;
    };
    let (segments, row, offset) = segments;
    let first = segments.len();
    if resolved != LinkTarget::Unreadable {
        let base =
            offset + visible_width(text) + LINK_ARROW_CELLS + usize::from(start > 0 || stored_cut);
        let mut end = target.len();
        for (from_end, part) in link_components(OsStr::new(target)).rev().enumerate() {
            let name = target[..end].trim_end_matches('/');
            let begin = name.len().saturating_sub(part.len());
            if end > start && !(stored_cut && part == OsStr::new("/")) {
                let left = base + visible_width(&target[start..begin.max(start)]);
                let right =
                    base + visible_width(&target[start..end]) + usize::from(from_end == 0) * slash;
                segments.push(EntrySegment {
                    row,
                    cells: left..right,
                    from_end,
                });
            }
            end = begin;
        }
    }
    segments[first..].reverse();
    let _ = write!(text, " {arrow}->\x1b[0m ");
    if start > 0 || stored_cut {
        let _ = write!(text, "{OUTLINE_FRONT_MATTER}…\x1b[0m");
    }
    if broken {
        let _ = write!(
            text,
            "{DIRECTORY_ENTRY_SYMLINK_BROKEN}{}\x1b[0m",
            &target[start..]
        );
        return;
    }
    if resolved == LinkTarget::Denied {
        text.push_str(&target[start..]);
        return;
    }
    // The face boundary is placed after the cut.
    let last = last_component(target);
    if start < last {
        let _ = write!(
            text,
            "{DIRECTORY_ENTRY_SYMLINK_TARGET}{}\x1b[0m",
            &target[start..last]
        );
    }
    let name = &target[start.max(last)..];
    match resolved {
        LinkTarget::Directory => {
            let face = catalog.listing_icon(Path::new(""), true).face;
            let slash = if slash == 1 { "/" } else { "" };
            let _ = write!(text, "{face}{name}{slash}\x1b[0m");
        }
        LinkTarget::File => {
            // The face of the target's own name, not of its cut tail.
            let face = file_face
                .unwrap_or_else(|| catalog.listing_icon(Path::new(&target[last..]), false).face);
            let _ = write!(text, "{face}{name}\x1b[0m");
        }
        _ => text.push_str(name),
    }
}

/// The byte where the rightmost `keep` cells of `target` start, moved to a
/// `/` (kept) or past a `-` within [`LINK_CUT_SLACK_CELLS`] cells after the
/// cut when one is there. A wide character the cut splits is dropped.
fn cut_start(target: &str, keep: usize) -> usize {
    let mut cells = visible_width(target);
    let mut start = target.len();
    for (index, ch) in target.char_indices() {
        if cells <= keep {
            start = index;
            break;
        }
        cells -= visible_width(ch.encode_utf8(&mut [0; 4]));
    }
    let mut slack = 0;
    for (index, ch) in target[start..].char_indices() {
        if slack > LINK_CUT_SLACK_CELLS {
            break;
        }
        match ch {
            '/' => return start + index,
            '-' => return start + index + 1,
            _ => slack += visible_width(ch.encode_utf8(&mut [0; 4])),
        }
    }
    start
}

/// Whether a link's own file name is its target's last component, so both
/// select the same listing face.
fn names_its_target(target: &str, file_name: &str) -> bool {
    target.len() - last_component(target) == file_name.len() && target.ends_with(file_name)
}

/// Where a link target's last component starts: after its last `/` that is
/// not a trailing one. `.`, `..` and `/` are their own last component.
fn last_component(target: &str) -> usize {
    let trimmed = target.trim_end_matches('/');
    if trimmed.is_empty() {
        return 0;
    }
    trimmed.rfind('/').map_or(0, |slash| slash + 1)
}

/// Whether a shown entry shares its row with its only retained child, as
/// [`layout`] compacts: a context directory other than the root, with
/// complete contents, so that a partly read directory never hides that it
/// is partial. Directories join rows only when [`Layout::joins`].
fn compacts(tree: &Tree<'_>, matches: &[bool], entry: usize, retained_children: usize) -> bool {
    !matches[entry]
        && entry != 0
        && retained_children == 1
        && tree.is_dir(entry)
        && tree.facts.nodes[tree.source(entry)].state == Children::Complete
}

/// Written after a directory's name when none of its children are shown,
/// whether they are known, beyond the depth limit or not yet scanned.
pub(crate) const FOLDED_MARKER: &str = " …";

/// Whether a directory's children are omitted with none shown, so its row
/// carries [`FOLDED_MARKER`] instead of omission rows.
fn is_folded(facts: &Facts, entry: usize, shown: usize, omitted: usize) -> bool {
    facts.is_dir(entry)
        && shown == 0
        && (omitted != 0 || facts.nodes[entry].state != Children::Complete)
}

/// Rows a directory spends after its shown children: `N unlisted` for known
/// omitted children and one more for contents not yet complete. A directory
/// with no shown children spends none; it is [`is_folded`] instead.
fn omission_rows(facts: &Facts, entry: usize, shown: usize, omitted: usize) -> usize {
    if !facts.is_dir(entry) || shown == 0 {
        return 0;
    }
    usize::from(omitted != 0) + usize::from(facts.nodes[entry].state != Children::Complete)
}

/// How content excerpts are coloured: the syntax theme, and the session
/// catalog that selects each excerpt's mode from its file.
pub(crate) type ExcerptHighlighter = fn(
    &str,
    &Path,
    Option<SyntaxTheme>,
    &'static MajorMode,
    Option<SyntaxColours>,
    &WorkerPermit,
) -> Option<String>;

pub(crate) struct ExcerptSyntax<'a> {
    pub(crate) theme: Option<SyntaxTheme>,
    pub(crate) catalog: &'a Catalog,
    pub(crate) highlighter: ExcerptHighlighter,
}

/// The tree and flat occurrence list share line-number faces, highlight offsets
/// and bounded excerpt syntax preparation.
pub(crate) fn append_content_excerpt(
    text: &mut String,
    highlights: &mut Vec<(usize, usize)>,
    hit: &super::ContentMatch,
    gap: usize,
    syntax_bytes: &mut usize,
    syntax: &ExcerptSyntax<'_>,
    permit: &WorkerPermit,
) {
    let prefix = format!("{}{} ", " ".repeat(gap), hit.line);
    let offset = pere_text::strip_ansi(text).chars().count() + prefix.chars().count();
    highlights.extend(
        hit.extract_highlights
            .iter()
            .map(|(start, end)| (start + offset, end + offset)),
    );
    let styled = if syntax_bytes.saturating_add(hit.extract.len()) <= 64 * 1024 {
        *syntax_bytes += hit.extract.len();
        let mode = syntax.catalog.mode_for(&hit.path);
        (syntax.highlighter)(&hit.extract, &hit.path, syntax.theme, mode, None, permit)
    } else {
        None
    };
    text.push_str(SEARCH_LINE.ansi);
    text.push_str(&prefix);
    text.push_str("\x1b[0m");
    text.push_str(styled.as_deref().unwrap_or(&hit.extract));
    text.push_str("\x1b[0m");
}

const DIRECTORY_MARKER: &str = " ";
const DIRECTORY_INDENT: &str = "   ";
pub(crate) const DIRECTORY_MARKER_WIDTH: usize = DIRECTORY_MARKER.len();
pub(crate) const DIRECTORY_INDENT_WIDTH: usize = DIRECTORY_INDENT.len();

/// Prepare directory connectors once from visible sibling continuations.
/// Filesystem summaries and generated path trees share this formatter.
pub(crate) fn directory_prefix(
    prefix: &mut String,
    ancestors: impl IntoIterator<Item = bool>,
    branch: Option<bool>,
) {
    prefix.clear();
    prefix.push_str(DIRECTORY_MARKER);
    for after in ancestors {
        prefix.push_str(if after { "│  " } else { DIRECTORY_INDENT });
    }
    if let Some(after) = branch {
        prefix.push_str(if after { "├─ " } else { "└─ " });
    }
}

pub(super) fn elision_label_budget(
    joined_row: bool,
    label_bytes: usize,
    prefix: &str,
    prefix_shape: (usize, bool),
    icon: &str,
    columns: usize,
    width: impl Fn(&str) -> usize,
) -> Option<usize> {
    if !joined_row
        || prefix
            .len()
            .saturating_add(icon.len())
            .saturating_add(1)
            .saturating_add(label_bytes)
            <= columns
    {
        return None;
    }
    let prefix_cells = 1usize
        .saturating_add(prefix_shape.0.saturating_mul(3))
        .saturating_add(usize::from(prefix_shape.1).saturating_mul(3));
    Some(columns.saturating_sub(prefix_cells.saturating_add(width(icon)).saturating_add(1)))
}

/// Connectors are prepared with the visible sibling and omission rows, so a
/// summarized branch remains continuous without walking facts while drawing.
/// An entry compacted onto its parent's row takes no column of its own; an
/// entry of a spread directory takes the column of the row it replaces.
fn tree_prefix<'a>(
    tree: &Tree<'_>,
    entry: usize,
    sibling_after: &[bool],
    joined: &[Join],
    child: Option<bool>,
    chain: &mut Vec<usize>,
    prefix: &'a mut String,
) -> (&'a str, usize, bool) {
    chain.clear();
    let mut current = entry;
    // Set below a spread directory until the head of its row is passed.
    let mut replaced = false;
    while let Some(parent) = tree.parent(current) {
        match joined[parent] {
            Join::Compacted => {}
            Join::Spread => {
                chain.push(current);
                replaced = true;
            }
            Join::None if replaced => replaced = false,
            Join::None => chain.push(current),
        }
        current = parent;
    }
    chain.reverse();
    let ancestors = if child.is_some() {
        chain.len()
    } else {
        chain.len().saturating_sub(1)
    };
    let branch = child.or_else(|| chain.last().map(|entry| sibling_after[*entry]));
    directory_prefix(
        prefix,
        chain
            .iter()
            .take(ancestors)
            .map(|&ancestor| sibling_after[ancestor]),
        branch,
    );
    (prefix.as_str(), ancestors, branch.is_some())
}

/// The selection rule of every plan: the requested path while it is the root
/// of a query that keeps it selectable or one of the query's matches,
/// otherwise the first match. `find` resolves a path to its earliest eligible
/// source entry in whichever topology the caller holds; every eligible entry
/// and its ancestors are in each, so they agree. Returns a source identity.
pub(super) fn selected_source(
    query: &QueryFacts,
    selected: Option<&Path>,
    find: impl FnOnce(&Path, &dyn Fn(usize) -> bool) -> Result<Option<usize>, String>,
) -> Result<Option<usize>, String> {
    let eligible =
        |entry: usize| (entry == 0 && query.root_selectable) || query.is_preferred_match(entry);
    Ok(selected
        .map(|path| find(path, &eligible))
        .transpose()?
        .flatten()
        .or_else(|| query.first_preferred_match()))
}

/// Selection lookup compares packed names without reconstructing paths.
fn selected_entry(
    tree: &Tree<'_>,
    path: &Path,
    eligible: impl Fn(usize) -> bool,
    permit: &WorkerPermit,
) -> Result<Option<usize>, String> {
    tree.facts.find_path_with(
        path,
        |source| {
            tree.local(source)
                .map_or(0..0, |entry| tree.children(entry))
                .map(move |entry| tree.source(entry))
        },
        eligible,
        permit,
    )
}

#[cfg(test)]
mod tests;
