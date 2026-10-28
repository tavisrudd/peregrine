//! Immutable query eligibility, separate from tree geometry and presentation.
use super::{content, ContentMatch, ContentScope, EntryKind, Facts, Summary};

use crate::position::SourceHint;
use crate::selection::{Candidate, CandidateId, Target};
use crate::{
    search_pattern::{
        syntax::{ContentQuery, DirectoryQuery},
        Orderless, QueryOptions,
    },
    worker::WorkerPermit,
};
use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// One directory identity implementation for projected rows.
/// The source stamp remains a validation proof in the target, never part of the
/// opaque key or a serialized bookmark identity.
pub(crate) fn candidate_for(
    path: PathBuf,
    hint: Option<SourceHint>,
    label: String,
) -> Arc<Candidate> {
    make_candidate(path, hint, false, label)
}

pub(crate) fn directory_candidate_for(path: PathBuf, label: String) -> Arc<Candidate> {
    make_candidate(path, None, true, label)
}

fn make_candidate(
    path: PathBuf,
    hint: Option<SourceHint>,
    directory: bool,
    label: String,
) -> Arc<Candidate> {
    let mut key = path.as_os_str().as_encoded_bytes().to_vec();
    key.push(0);
    let target = if let Some(hint) = hint {
        debug_assert!(!directory);
        key.push(b'L');
        key.extend_from_slice(&(hint.byte as u64).to_be_bytes());
        Target::Location { path, hint }
    } else if directory {
        key.push(b'D');
        Target::Directory(path)
    } else {
        key.push(b'F');
        Target::File(path)
    };
    Arc::new(Candidate {
        id: CandidateId {
            producer: "core/directory-mode",
            key: key.into(),
        },
        target,
        label: ov_text::sanitize_label_owned(label),
    })
}

struct CachedPlan {
    budget: usize,
    selected: Option<PathBuf>,
    plan: Arc<super::summary::Plan>,
}

pub(crate) struct QueryFacts {
    // Used only by the entry query owner, which binds this query to one snapshot.
    plan: Mutex<Option<CachedPlan>>,
    #[cfg(test)]
    layout_calls: std::sync::atomic::AtomicUsize,
    pub(super) matches: Vec<bool>,
    /// Path highlight spans of every node in compressed rows: node `n`'s
    /// spans, in characters of its label, sorted and without duplicates, are
    /// `spans[offsets[n]..offsets[n + 1]]`. Both are empty when no node has a
    /// span.
    spans: Vec<(u32, u32)>,
    offsets: Vec<u32>,
    pub(super) root_selectable: bool,
    pub(super) partial: bool,
    content_ranges: Vec<Range<usize>>,
    content: Vec<ContentMatch>,
    pending_content: bool,
    scope: Option<ContentScope>,
}

impl QueryFacts {
    pub(crate) fn cache_retained_bytes(&self) -> Option<usize> {
        if !self.content.is_empty() {
            return None;
        }
        let plan_bytes = self.plan.try_lock().ok()?.as_ref().map_or(0, |cached| {
            std::mem::size_of::<CachedPlan>()
                .saturating_add(std::mem::size_of::<super::summary::Plan>())
                .saturating_add(cached.plan.retained_bytes())
                .saturating_add(cached.selected.as_ref().map_or(0, |path| path.capacity()))
        });
        Some(
            plan_bytes
                .saturating_add(self.matches.capacity())
                .saturating_add(self.spans.capacity() * std::mem::size_of::<(u32, u32)>())
                .saturating_add(self.offsets.capacity() * std::mem::size_of::<u32>())
                .saturating_add(
                    self.content_ranges.capacity() * std::mem::size_of::<Range<usize>>(),
                )
                .saturating_add(self.content.capacity() * std::mem::size_of::<ContentMatch>()),
        )
    }
    /// The caller binds this query to one immutable facts snapshot for its lifetime.
    pub(crate) fn project_reusing(
        &self,
        facts: &Facts,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Summary, String> {
        permit.check()?;
        let plan = {
            // Only projection workers acquire this lock. A cancelled builder never
            // installs a partial plan, and format work happens outside the lock.
            let mut slot = self.plan.lock().map_err(|_| "Directory plan unavailable")?;
            permit.check()?;
            if let Some(cached) = slot
                .as_ref()
                .filter(|cached| cached.budget == budget && cached.selected.as_deref() == selected)
            {
                Arc::clone(&cached.plan)
            } else {
                let plan = Arc::new(super::summary::plan(facts, self, budget, selected, permit)?);
                permit.check()?;
                *slot = Some(CachedPlan {
                    budget,
                    selected: selected.map(Path::to_path_buf),
                    plan: Arc::clone(&plan),
                });
                plan
            }
        };
        super::summary::format(facts, self, budget, columns, &plan, permit)
    }
    #[cfg(test)]
    pub(super) fn count_layout(&self) {
        self.layout_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(test)]
    pub(super) fn layout_calls(&self) -> usize {
        self.layout_calls.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub(crate) fn partial(&self) -> bool {
        self.partial
    }
    pub(crate) fn relative_highlights(&self, facts: &Facts, entry: usize) -> Vec<(usize, usize)> {
        let mut chain = Vec::new();
        let mut node = entry;
        while let Some(parent) = facts.nodes[node].parent() {
            chain.push(node);
            node = parent;
        }
        let mut ranges = Vec::new();
        let mut offset = 0;
        for node in chain.into_iter().rev() {
            ranges.extend(
                self.highlights(node)
                    .iter()
                    .map(|&(start, end)| (start as usize + offset, end as usize + offset)),
            );
            offset += facts.label(node).chars().count() + 1;
        }
        // Each node's spans are sorted and unique within its label, and the
        // labels follow one another: the joined ranges need no sort.
        debug_assert!(ranges.windows(2).all(|pair| pair[0] < pair[1]));
        ranges
    }
    /// The path highlight spans of `node`, in characters of its label.
    pub(super) fn highlights(&self, node: usize) -> &[(u32, u32)] {
        match (self.offsets.get(node), self.offsets.get(node + 1)) {
            (Some(&start), Some(&end)) => &self.spans[start as usize..end as usize],
            _ => &[],
        }
    }
    pub(crate) fn content(&self, entry: usize) -> Option<&ContentMatch> {
        let range = self.content_ranges.get(entry)?;
        (!range.is_empty()).then(|| &self.content[range.start])
    }
    pub(crate) fn content_groups(&self) -> impl Iterator<Item = (usize, &[ContentMatch])> {
        self.content_ranges
            .iter()
            .enumerate()
            .filter(|(entry, range)| self.matches[*entry] && !range.is_empty())
            .map(|(entry, range)| (entry, &self.content[range.clone()]))
    }
    pub(crate) fn pending_content(&self) -> bool {
        self.pending_content
    }
    pub(crate) fn content_scope(&self) -> Option<ContentScope> {
        self.scope
    }
}

/// Working storage of path matching, kept by the query worker thread so a
/// repeated keystroke reuses its capacity. Worker threads are pooled and
/// outlive the directory, so [`Scratch::trim`] bounds what survives a query.
#[derive(Default)]
struct Scratch {
    text: String,
    chain: Vec<usize>,
    ranges: Vec<(usize, usize)>,
    /// Character count of each node's label, `u32::MAX` until counted.
    label_chars: Vec<u32>,
    /// `(node, start, end)` spans in match order.
    triples: Vec<(u32, u32, u32)>,
    /// The ancestor spans of the previous and current matching entry.
    previous: Vec<(u32, u32, u32)>,
    current: Vec<(u32, u32, u32)>,
    /// Spans grouped by node, before deduplication.
    placed: Vec<(u32, u32)>,
}

/// Elements each scratch buffer keeps between queries. A broad query on a
/// 10,000-entry tree collects about one span per entry plus a few per
/// directory, and counts 10,000 labels, so it stays within this and repeats
/// without allocating. Larger trees shrink back after each query. The bound
/// keeps at most about 0.8 MB per pool thread: 12 bytes per triple, 8 per
/// placed span, 4 per label count, and smaller per-entry buffers.
const SCRATCH_RETAINED: usize = 1 << 15;

impl Scratch {
    /// Shrink any buffer that grew past [`SCRATCH_RETAINED`] elements, keeping
    /// that much capacity for the next keystroke.
    fn trim(&mut self) {
        fn bound<T>(buffer: &mut Vec<T>) {
            if buffer.capacity() > SCRATCH_RETAINED {
                buffer.clear();
                buffer.shrink_to(SCRATCH_RETAINED);
            }
        }
        if self.text.capacity() > SCRATCH_RETAINED {
            self.text.clear();
            self.text.shrink_to(SCRATCH_RETAINED);
        }
        bound(&mut self.chain);
        bound(&mut self.ranges);
        bound(&mut self.label_chars);
        bound(&mut self.triples);
        bound(&mut self.previous);
        bound(&mut self.current);
        bound(&mut self.placed);
    }
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch::default());
}

/// Node indices and label character offsets fit in `u32`: scan limits bound
/// the node count and packed label bytes far below it.
fn narrow(value: usize) -> u32 {
    u32::try_from(value).expect("directory node indices and offsets fit in u32")
}

/// Group `triples` by node into compressed rows: each node's spans sorted and
/// unique, `spans[offsets[n]..offsets[n + 1]]`. Counting sort through `placed`;
/// only the two returned arrays are allocated, both empty without spans.
fn compress_rows(
    nodes: usize,
    triples: &[(u32, u32, u32)],
    placed: &mut Vec<(u32, u32)>,
) -> (Vec<(u32, u32)>, Vec<u32>) {
    if triples.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut offsets = vec![0u32; nodes + 1];
    for &(node, _, _) in triples {
        offsets[node as usize + 1] += 1;
    }
    for node in 1..=nodes {
        offsets[node] += offsets[node - 1];
    }
    placed.clear();
    placed.resize(triples.len(), (0, 0));
    // While placing, offsets[n] is node n's next free slot; afterwards it is
    // the end of node n's row.
    for &(node, start, end) in triples {
        let slot = &mut offsets[node as usize];
        placed[*slot as usize] = (start, end);
        *slot += 1;
    }
    let mut begin = 0;
    let mut write = 0;
    for offset in offsets.iter_mut().take(nodes) {
        let end = *offset as usize;
        let row = write;
        *offset = narrow(row);
        if end == begin {
            // Most nodes carry no span: a narrow query visits each once.
            continue;
        }
        placed[begin..end].sort_unstable();
        for read in begin..end {
            // Compact in place: writing never passes reading.
            if write == row || placed[write - 1] != placed[read] {
                placed[write] = placed[read];
                write += 1;
            }
        }
        begin = end;
    }
    offsets[nodes] = narrow(write);
    (placed[..write].to_vec(), offsets)
}

impl Facts {
    pub(crate) fn prepare_query(
        &self,
        query: &DirectoryQuery,
        scope: ContentScope,
        permit: &WorkerPermit,
    ) -> Result<QueryFacts, String> {
        self.prepare_query_view(query, scope, false, permit)
    }

    pub(crate) fn prepare_query_view(
        &self,
        query: &DirectoryQuery,
        scope: ContentScope,
        occurrences: bool,
        permit: &WorkerPermit,
    ) -> Result<QueryFacts, String> {
        permit.check()?;
        let matcher = Orderless::from_query(&query.files, QueryOptions::PATH);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let mut partial = self.partial();
        let mut content = match &query.content {
            ContentQuery::Active(predicate) => {
                let search = if occurrences {
                    content::search_occurrences
                } else {
                    content::search
                };
                let hits = search(
                    &self.root,
                    self.policy,
                    &query.files,
                    predicate,
                    scope,
                    permit,
                )?;
                partial |= hits.partial;
                let mut grouped = HashMap::<_, Vec<ContentMatch>>::new();
                for hit in hits.matches {
                    grouped.entry(hit.path.clone()).or_default().push(hit);
                }
                Some(grouped)
            }
            ContentQuery::Absent | ContentQuery::Pending => None,
        };
        let mut prepared = QueryFacts {
            plan: Mutex::new(None),
            #[cfg(test)]
            layout_calls: std::sync::atomic::AtomicUsize::new(0),
            matches: vec![false; self.len()],
            spans: Vec::new(),
            offsets: Vec::new(),
            content_ranges: vec![0..0; self.len()],
            content: Vec::new(),
            root_selectable: matches!(query.content, ContentQuery::Absent)
                && query.files.groups.is_empty(),
            pending_content: matches!(query.content, ContentQuery::Pending),
            partial,
            scope: matches!(query.content, ContentQuery::Active(_)).then_some(scope),
        };
        SCRATCH.with(|cell| {
            let mut scratch = cell.take();
            let result = self.match_entries(
                &matcher,
                query.files.groups.is_empty(),
                &mut content,
                &mut prepared,
                &mut scratch,
                permit,
            );
            if result.is_ok() {
                (prepared.spans, prepared.offsets) =
                    compress_rows(self.len(), &scratch.triples, &mut scratch.placed);
            }
            scratch.trim();
            cell.replace(scratch);
            result
        })?;
        // Discovery and rg listing have independent bounds. A content hit that
        // has no accepted tree identity must remain visibly incomplete.
        prepared.partial |= content.as_ref().is_some_and(|hits| !hits.is_empty());
        Ok(prepared)
    }

    /// Decide each entry's eligibility, keep its content hits and collect its
    /// path highlight spans, distributed over its ancestry, as triples.
    fn match_entries(
        &self,
        matcher: &Orderless,
        all_paths: bool,
        content: &mut Option<HashMap<PathBuf, Vec<ContentMatch>>>,
        prepared: &mut QueryFacts,
        scratch: &mut Scratch,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let Scratch {
            text,
            chain,
            ranges,
            label_chars,
            triples,
            previous,
            current,
            placed: _,
        } = scratch;
        triples.clear();
        previous.clear();
        label_chars.clear();
        if !all_paths {
            // Character counts of labels, computed once per node: an
            // ancestor is visited once for every matching entry below it.
            label_chars.resize(self.len(), u32::MAX);
        }
        for entry in 1..self.len() {
            permit.check()?;
            if let Some(hits) = content.as_mut() {
                if !matches!(self.kind(entry), EntryKind::File | EntryKind::Symlink) {
                    continue;
                }
                let Some(mut group) = hits.remove(&self.path(entry)) else {
                    continue;
                };
                group.sort_unstable_by_key(|hit| hit.byte);
                let start = prepared.content.len();
                prepared.content.extend(group);
                prepared.content_ranges[entry] = start..prepared.content.len();
            }
            // With no file predicate there can be no path paint spans. Keep
            // content eligibility above, without constructing every path label
            // and ancestry chain merely to match an empty pattern.
            if all_paths {
                prepared.matches[entry] = true;
                continue;
            }
            self.write_relative_label(entry, text, chain);
            if self.is_dir(entry) {
                // Match the directory spelling shown by the tree, including
                // its separator, without changing raw identities or labels.
                text.push('/');
            }
            if !matcher.matches(text.as_str()) {
                continue;
            }
            prepared.matches[entry] = true;
            matcher.ranges_into(text, 0, ranges);
            current.clear();
            let mut offset = 0;
            for &node in chain.iter() {
                if label_chars[node] == u32::MAX {
                    label_chars[node] = narrow(self.label(node).chars().count());
                }
                let end = offset + label_chars[node] as usize;
                for &(start, stop) in ranges.iter() {
                    if start < end && stop > offset {
                        let triple = (
                            narrow(node),
                            narrow(start.max(offset) - offset),
                            narrow(stop.min(end) - offset),
                        );
                        if node != entry {
                            // Siblings distribute the same spans over their
                            // shared ancestors; skip those the previous
                            // match already collected. Compression removes
                            // the remaining duplicates.
                            current.push(triple);
                            if previous.contains(&triple) {
                                continue;
                            }
                        }
                        triples.push(triple);
                    }
                }
                offset = end + 1;
            }
            std::mem::swap(previous, current);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn project(
        &self,
        query: &QueryFacts,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Summary, String> {
        super::summary::project(self, query, budget, columns, selected, permit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    fn flat_facts(entries: usize) -> Facts {
        use super::super::{Children, Node, Policy};
        let mut facts = Facts::seed(Path::new("/flat-query-fixture"), Policy::default());
        for index in 0..entries {
            let name = format!("entry-{index:04}.rs");
            let raw_start = facts.names.len();
            let label_start = facts.labels.len();
            facts.names.extend_from_slice(name.as_bytes());
            facts.labels.push_str(&name);
            facts.nodes.push(Node::new(
                Some(0),
                raw_start..facts.names.len(),
                label_start..facts.labels.len(),
                EntryKind::File,
                Children::Complete,
                1,
            ));
        }
        let children = 1..facts.nodes.len();
        facts.nodes[0].set_children(children);
        facts.nodes[0].state = Children::Complete;
        facts.discovery_complete = true;
        facts
    }

    /// The nodes that carry at least one path highlight span.
    fn painted(prepared: &QueryFacts, facts: &Facts) -> usize {
        (0..facts.len())
            .filter(|node| !prepared.highlights(*node).is_empty())
            .count()
    }

    #[test]
    fn empty_file_query_has_constant_cold_allocation_count() {
        let permit = WorkerPermit::for_test();
        for entries in [1, 2400] {
            let facts = flat_facts(entries);
            for text in ["", " \t ", "#"] {
                let query = DirectoryQuery::parse(text);
                let (prepared, allocations) = crate::alloc_count::count_allocations(|| {
                    facts
                        .prepare_query_view(&query, ContentScope::Line, false, &permit)
                        .unwrap()
                });
                assert!(allocations <= 2,
                    "empty predicates allocate only the two fact arrays, not per-entry labels or spans: {entries} entries allocated {allocations}");
                assert_eq!(
                    prepared.matches.iter().filter(|matched| **matched).count(),
                    entries
                );
                assert!(prepared.spans.is_empty() && prepared.offsets.is_empty());
            }
        }
    }

    /// `files` matching files below a matching directory and two plain ones.
    fn nested_tree(files: usize) -> (super::super::tests::Tree, Facts) {
        let tree = super::super::tests::Tree::new();
        for index in 0..files {
            tree.file(&format!("entry-dir/plain/inner/entry-{index:04}.rs"));
        }
        let facts = Facts::scan(
            &tree.0,
            super::super::Policy::default(),
            super::super::Limits::default(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        (tree, facts)
    }

    /// Warm path queries allocate the same whatever the number of matches,
    /// flat or nested: their retained facts are a fixed set of arrays, and
    /// the worker's scratch keeps its capacity between keystrokes. Each
    /// fixture runs at one entry, N and 2N matching entries.
    #[test]
    fn nonempty_path_queries_allocate_only_retained_match_output_per_entry() {
        let permit = WorkerPermit::for_test();
        let flat = |entries| (None, flat_facts(entries));
        let nested = |files| {
            let (tree, facts) = nested_tree(files);
            (Some(tree), facts)
        };
        type Fixture<'a> = &'a dyn Fn(usize) -> (Option<super::super::tests::Tree>, Facts);
        for (fixture, sizes, nested_paint) in [
            (&flat as Fixture, [1, 1200, 2400], 0),
            (&nested as Fixture, [1, 300, 600], 1),
        ] {
            for (text, matches, paints) in [
                ("never-present", false, false),
                ("!absent", true, false),
                ("entry", true, true),
            ] {
                let query = DirectoryQuery::parse(text);
                let measure = |entries| {
                    let (_tree, facts) = fixture(entries);
                    let (prepared, allocations) = crate::alloc_count::count_allocations(|| {
                        facts
                            .prepare_query_view(&query, ContentScope::Line, false, &permit)
                            .unwrap()
                    });
                    let matched = prepared.matches.iter().filter(|matched| **matched).count();
                    if matches && nested_paint == 0 {
                        assert_eq!(matched, entries);
                    } else if !matches {
                        assert_eq!(matched, 0);
                    }
                    assert_eq!(
                        painted(&prepared, &facts),
                        if paints { entries + nested_paint } else { 0 },
                        "{text}"
                    );
                    allocations
                };
                // Warm the thread's matcher state and scratch at the largest size.
                measure(sizes[2]);
                let counts = sizes.map(measure);
                assert!(
                    counts.iter().all(|count| *count == counts[0]),
                    "{text}: allocations at {sizes:?} entries are {counts:?}, not constant"
                );
            }
        }
    }

    #[test]
    fn worker_scratch_is_bounded_after_a_large_query_and_reused_on_ordinary_trees() {
        let permit = WorkerPermit::for_test();
        let query = DirectoryQuery::parse("entry");
        let run = |facts: &Facts| {
            crate::alloc_count::count_allocations(|| {
                facts
                    .prepare_query_view(&query, ContentScope::Line, false, &permit)
                    .unwrap()
            })
        };
        let retained = || {
            SCRATCH.with(|cell| {
                let scratch = cell.borrow();
                [
                    scratch.text.capacity(),
                    scratch.chain.capacity(),
                    scratch.ranges.capacity(),
                    scratch.label_chars.capacity(),
                    scratch.triples.capacity(),
                    scratch.previous.capacity(),
                    scratch.current.capacity(),
                    scratch.placed.capacity(),
                ]
            })
        };
        let large = flat_facts(3 * SCRATCH_RETAINED / 2);
        let (prepared, _) = run(&large);
        assert_eq!(painted(&prepared, &large), large.len() - 1);
        let capacities = retained();
        assert!(
            capacities
                .iter()
                .all(|&capacity| capacity <= SCRATCH_RETAINED),
            "scratch kept {capacities:?} after a query over {} entries",
            large.len()
        );
        // An ordinary tree's broad keystrokes keep reusing the same scratch.
        let ordinary = flat_facts(10_000);
        run(&ordinary);
        let (first, before) = run(&ordinary);
        let (_, after) = run(&ordinary);
        assert_eq!(painted(&first, &ordinary), 10_000);
        assert_eq!(before, after);
        assert!(
            retained()[4] >= 10_000,
            "the ordinary tree's spans stay in retained capacity"
        );
        let (_, flat) = run(&flat_facts(5_000));
        assert_eq!(
            flat, after,
            "allocations do not follow the number of matches"
        );
    }

    #[test]
    fn ancestor_spans_are_kept_once_however_many_descendants_match() {
        let permit = WorkerPermit::for_test();
        let (_tree, facts) = nested_tree(300);
        let prepared = facts
            .prepare_query_view(
                &DirectoryQuery::parse("entry"),
                ContentScope::Line,
                false,
                &permit,
            )
            .unwrap();
        let directory = (1..facts.len())
            .find(|entry| facts.label(*entry) == "entry-dir")
            .unwrap();
        assert_eq!(prepared.highlights(directory), [(0, 5)]);
        let leaf = (1..facts.len())
            .find(|entry| facts.label(*entry) == "entry-0000.rs")
            .unwrap();
        assert_eq!(
            prepared.relative_highlights(&facts, leaf),
            [(0, 5), (22, 27)]
        );
        assert_eq!(painted(&prepared, &facts), 301);
        assert_eq!(prepared.spans.len(), 301, "one span per painted node");
    }

    /// The highlights as the per-node vectors before the compressed rows held
    /// them: every matching entry's ranges distributed over its ancestry,
    /// then sorted and deduplicated per node.
    fn reference_highlights(facts: &Facts, query: &DirectoryQuery) -> Vec<Vec<(u32, u32)>> {
        let matcher = Orderless::from_query(&query.files, QueryOptions::PATH);
        let mut highlights = vec![Vec::new(); facts.len()];
        if query.files.groups.is_empty() {
            return highlights;
        }
        let (mut text, mut chain, mut ranges) = (String::new(), Vec::new(), Vec::new());
        for entry in 1..facts.len() {
            facts.write_relative_label(entry, &mut text, &mut chain);
            if facts.is_dir(entry) {
                text.push('/');
            }
            if !matcher.matches(&text) {
                continue;
            }
            matcher.ranges_into(&text, 0, &mut ranges);
            let mut offset = 0;
            for &node in &chain {
                let end = offset + facts.label(node).chars().count();
                for &(start, stop) in &ranges {
                    if start < end && stop > offset {
                        highlights[node].push((
                            (start.max(offset) - offset) as u32,
                            (stop.min(end) - offset) as u32,
                        ));
                    }
                }
                offset = end + 1;
            }
        }
        for spans in &mut highlights {
            spans.sort_unstable();
            spans.dedup();
        }
        highlights
    }

    #[test]
    fn compressed_rows_match_per_node_reference_highlights() {
        let tree = super::super::tests::Tree::new();
        for path in [
            "src/tui/entry.rs",
            "src/tui/entry_view.rs",
            "src/tui/tui.rs",
            "src/directory/query.rs",
            "src/directory/summary.rs",
            "srcs/rs/rs.rs",
            "α_dir/βeta/界.rs",
            "α_dir/βeta/é\n.rs",
            "docs/tui/notes.org",
            "docs/tui/deeper/tui-tui.org",
        ] {
            tree.file(path);
        }
        let facts = Facts::scan(
            &tree.0,
            super::super::Policy::default(),
            super::super::Limits::default(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        let permit = WorkerPermit::for_test();
        for text in [
            "",
            "s",
            "rs",
            "tui",
            "tui entry",
            "r s",
            "!query",
            "'src/tui",
            "β",
            "é",
            "u",
            "#",
            "rs #",
        ] {
            let query = DirectoryQuery::parse(text);
            let prepared = facts
                .prepare_query_view(&query, ContentScope::Line, false, &permit)
                .unwrap();
            let reference = reference_highlights(&facts, &query);
            for (node, expected) in reference.iter().enumerate() {
                assert_eq!(prepared.highlights(node), expected, "{text:?} node {node}");
            }
            assert_eq!(
                prepared.spans.len(),
                reference.iter().map(Vec::len).sum::<usize>(),
                "{text:?}: rows hold no spare spans"
            );
            for entry in 1..facts.len() {
                let mut expected = Vec::new();
                let mut offset = 0;
                let mut chain = Vec::new();
                facts.write_relative_label(entry, &mut String::new(), &mut chain);
                for &node in &chain {
                    expected.extend(
                        reference[node]
                            .iter()
                            .map(|&(start, end)| (start as usize + offset, end as usize + offset)),
                    );
                    offset += facts.label(node).chars().count() + 1;
                }
                assert_eq!(
                    prepared.relative_highlights(&facts, entry),
                    expected,
                    "{text:?} entry {entry}"
                );
            }
        }
    }

    #[test]
    fn reused_label_ancestry_preserves_nested_unicode_and_sanitized_highlights() {
        let tree = super::super::tests::Tree::new();
        tree.file("α_dir/βeta/界.rs");
        tree.file("α_dir/βeta/é\n.rs");
        let permit = WorkerPermit::for_test();
        let facts = Facts::scan(
            &tree.0,
            super::super::Policy::default(),
            super::super::Limits::default(),
            &permit,
        )
        .unwrap();
        let entry = |name: &str| {
            (1..facts.len())
                .find(|entry| facts.path(*entry) == tree.0.join(name))
                .unwrap()
        };
        let leaf = entry("α_dir/βeta/界.rs");
        let mut text = "obsolete contents".to_owned();
        let mut chain = vec![usize::MAX];
        facts.write_relative_label(leaf, &mut text, &mut chain);
        assert_eq!(text, "α_dir/βeta/界.rs");
        assert_eq!(text, facts.relative_label(leaf));
        assert_eq!(
            chain
                .iter()
                .map(|entry| facts.label(*entry))
                .collect::<Vec<_>>(),
            ["α_dir", "βeta", "界.rs"]
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                facts.write_relative_label(leaf, &mut text, &mut chain);
            }
        });
        assert_eq!(allocations, 0, "warm label and ancestry storage are reused");
        facts.write_relative_label(0, &mut text, &mut chain);
        assert!(text.is_empty() && chain.is_empty());

        for (query, leaf, expected) in [
            ("界", leaf, vec![(11, 12)]),
            ("'α_dir/β", leaf, vec![(0, 5), (6, 7)]),
            ("é", entry("α_dir/βeta/é\n.rs"), vec![(11, 12)]),
        ] {
            let prepared = facts
                .prepare_query_view(
                    &DirectoryQuery::parse(query),
                    ContentScope::Line,
                    false,
                    &permit,
                )
                .unwrap();
            assert!(prepared.matches[leaf]);
            assert_eq!(prepared.relative_highlights(&facts, leaf), expected);
            assert!(!facts.relative_label(leaf).contains('\n'));
        }
    }

    #[test]
    fn empty_and_whitespace_file_queries_preserve_content_eligibility_and_ranges() {
        let tree = super::super::tests::Tree::new();
        tree.file("alpha.rs");
        tree.file("nested/beta.rs");
        std::fs::write(tree.0.join("alpha.rs"), "needle needle\n").unwrap();
        let permit = WorkerPermit::for_test();
        let facts = Facts::scan(
            &tree.0,
            super::super::Policy::default(),
            super::super::Limits::default(),
            &permit,
        )
        .unwrap();
        for suffix in ["", "#", "# needle"] {
            let occurrences = suffix == "# needle";
            let plain = facts
                .prepare_query_view(
                    &DirectoryQuery::parse(suffix),
                    ContentScope::Line,
                    occurrences,
                    &permit,
                )
                .unwrap();
            let spaced = facts
                .prepare_query_view(
                    &DirectoryQuery::parse(&format!(" \t {suffix}")),
                    ContentScope::Line,
                    occurrences,
                    &permit,
                )
                .unwrap();
            assert_eq!(plain.matches, spaced.matches);
            assert_eq!(plain.root_selectable, suffix.is_empty());
            assert_eq!(plain.root_selectable, spaced.root_selectable);
            assert_eq!(plain.content_ranges, spaced.content_ranges);
            assert_eq!(plain.pending_content, spaced.pending_content);
            assert!(plain.spans.is_empty() && plain.offsets.is_empty());
            assert!(spaced.spans.is_empty() && spaced.offsets.is_empty());
            let records = |query: &QueryFacts| {
                query
                    .content
                    .iter()
                    .map(|hit| {
                        (
                            hit.path.clone(),
                            hit.byte,
                            hit.line,
                            hit.extract.clone(),
                            hit.extract_highlights.clone(),
                            hit.file_level,
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(records(&plain), records(&spaced));
            if occurrences {
                assert_eq!(plain.matches.iter().filter(|matched| **matched).count(), 1);
                assert_eq!(
                    plain.content.len(),
                    1,
                    "same-line matches retain one excerpt"
                );
                assert_eq!(plain.content[0].extract_highlights, [(0, 6), (7, 13)]);
                assert!(plain
                    .content
                    .iter()
                    .all(|hit| !hit.extract_highlights.is_empty()));
            } else {
                assert_eq!(
                    plain.matches.iter().filter(|matched| **matched).count(),
                    facts.len() - 1
                );
            }
        }
    }

    #[test]
    fn raw_identity_survives_display_sanitization() {
        let path = PathBuf::from(OsString::from_vec(b"/base/odd:\xff\n\x1b.rs".to_vec()));
        let candidate = candidate_for(path.clone(), None, path.to_string_lossy().into_owned());
        assert_eq!(candidate.target, Target::File(path.clone()));
        let mut expected_key = path.as_os_str().as_encoded_bytes().to_vec();
        expected_key.extend_from_slice(b"\0F");
        assert_eq!(candidate.id.producer, "core/directory-mode");
        assert_eq!(candidate.id.key.as_ref(), expected_key.as_slice());
        assert!(!candidate.label.contains(['\n', '\x1b']));
        let other = candidate_for(
            PathBuf::from("/base/odd:\u{fffd}\n\x1b.rs"),
            None,
            candidate.label.clone(),
        );
        assert_ne!(candidate.id, other.id);
    }

    #[test]
    fn lookup_spelling_preserves_aliases_and_parent_components() {
        let path = PathBuf::from("/base/link/../file.rs");
        let candidate = candidate_for(path.clone(), None, "file.rs".to_owned());
        assert_eq!(candidate.target, Target::File(path.clone()));
        assert!(candidate
            .id
            .key
            .starts_with(path.as_os_str().as_encoded_bytes()));
        let collapsed = candidate_for(PathBuf::from("/base/file.rs"), None, "file.rs".to_owned());
        assert_ne!(candidate.id, collapsed.id);
        let alias = candidate_for(PathBuf::from("/base/alias.rs"), None, "file.rs".to_owned());
        assert_ne!(candidate.id, alias.id);
    }
}
