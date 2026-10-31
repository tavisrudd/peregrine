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
        label: pere_text::sanitize_label_owned(label),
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
    prefix: Option<LabelPrefix>,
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

/// The parent portion of the last constructed relative label, excluding the
/// leaf and any directory slash added for matching.
struct LabelPrefix {
    parent: usize,
    bytes: usize,
    ancestors: usize,
}

impl Scratch {
    /// Reuse only a proven parent prefix; filtering may skip arbitrary nodes.
    fn write_query_label(
        facts: &Facts,
        entry: usize,
        text: &mut String,
        chain: &mut Vec<usize>,
        state: &mut Option<LabelPrefix>,
    ) -> bool {
        let parent = facts.nodes[entry].parent().expect("non-root entry");
        if let Some(prefix) = state.as_ref() {
            if prefix.parent == parent {
                text.truncate(prefix.bytes);
                chain.truncate(prefix.ancestors);
                text.push_str(facts.label(entry));
                chain.push(entry);
                return false;
            }
        }
        facts.write_relative_label(entry, text, chain);
        *state = Some(LabelPrefix {
            parent,
            bytes: text.len() - facts.label(entry).len(),
            ancestors: chain.len() - 1,
        });
        true
    }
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
        let content = match &query.content {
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
                Some(hits.matches)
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
        if let Some(hits) = content {
            let mut resolved = Vec::with_capacity(hits.len());
            for hit in hits {
                let entry = self.find_path(
                    &hit.path,
                    |entry| matches!(self.kind(entry), EntryKind::File | EntryKind::Symlink),
                    permit,
                )?;
                match entry {
                    Some(entry) => {
                        resolved.push((entry, hit));
                    }
                    _ => prepared.partial = true,
                }
            }
            resolved.sort_unstable_by_key(|(entry, hit)| (*entry, hit.byte));
            for (entry, hit) in resolved {
                let start = prepared.content.len();
                let range = &mut prepared.content_ranges[entry];
                if range.start == range.end {
                    range.start = start;
                }
                prepared.content.push(hit);
                range.end = prepared.content.len();
            }
        }
        SCRATCH.with(|cell| {
            let mut scratch = cell.take();
            let result = self.match_entries(
                &matcher,
                query.files.groups.is_empty(),
                matches!(query.content, ContentQuery::Active(_)),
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
        Ok(prepared)
    }

    /// Decide each entry's eligibility, keep its content hits and collect its
    /// path highlight spans, distributed over its ancestry, as triples.
    fn match_entries(
        &self,
        matcher: &Orderless,
        all_paths: bool,
        has_content: bool,
        prepared: &mut QueryFacts,
        scratch: &mut Scratch,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let Scratch {
            text,
            chain,
            prefix,
            ranges,
            label_chars,
            triples,
            previous,
            current,
            placed: _,
        } = scratch;
        *prefix = None;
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
            if has_content && prepared.content_ranges[entry].is_empty() {
                continue;
            }
            // With no file predicate there can be no path paint spans. Keep
            // content eligibility above, without constructing every path label
            // and ancestry chain merely to match an empty pattern.
            if all_paths {
                prepared.matches[entry] = true;
                continue;
            }
            Scratch::write_query_label(self, entry, text, chain, prefix);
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
mod tests;
