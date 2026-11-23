//! Immutable query eligibility, separate from tree geometry and presentation.
use super::{ContentMatch, ContentScope, EntryKind, Facts, Summary, content};

use crate::position::SourceHint;
use crate::selection::{Candidate, CandidateId, Target};
use crate::{
    search_pattern::{
        Orderless, PrecedenceScratch, QueryOptions,
        syntax::{ContentQuery, DirectoryQuery},
    },
    worker::WorkerPermit,
};
use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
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
    #[cfg(test)]
    match_visits: usize,
    pub(super) matches: Matches,
    /// Sorted subset of `matches` in the highest selection-precedence tier.
    /// Empty when all matches tie (including single-term queries).
    preferred_matches: Vec<u32>,
    pub(super) fact_count: usize,
    kinds: super::EntryKinds,
    /// Highlighted source nodes and their sorted, deduplicated span ranges.
    spans: Vec<(u32, u32)>,
    span_nodes: Vec<u32>,
    offsets: Vec<u32>,
    pub(super) root_selectable: bool,
    pub(super) partial: bool,
    content_ranges: Vec<Range<usize>>,
    content: Vec<ContentMatch>,
    pending_content: bool,
    scope: Option<ContentScope>,
    /// Set when a refining content query may search only this result's
    /// hits, all kept in `content`, and skipped paths.
    refinement: Option<ContentRefinement>,
    #[cfg(test)]
    content_candidates: Option<usize>,
}

/// The retained listing a [`content::ContentFacts::refinable`] result came
/// from, and the paths it skipped before reading.
struct ContentRefinement {
    listing: Weak<content::Listing>,
    skipped: Vec<PathBuf>,
}

/// Sorted source identities; an unfiltered listing needs no identity array.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Matches {
    All(usize),
    Some(Vec<u32>),
}
impl Matches {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::All(count) => count.saturating_sub(1),
            Self::Some(entries) => entries.len(),
        }
    }
    pub(super) fn contains(&self, entry: usize) -> bool {
        match self {
            Self::All(count) => entry != 0 && entry < *count,
            Self::Some(entries) => {
                u32::try_from(entry).is_ok_and(|entry| entries.binary_search(&entry).is_ok())
            }
        }
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        let (all, some) = match self {
            Self::All(count) => (1..*count, &[][..]),
            Self::Some(entries) => (0..0, entries.as_slice()),
        };
        all.chain(some.iter().map(|&entry| entry as usize))
    }
    fn retained_bytes(&self) -> usize {
        match self {
            Self::All(_) => 0,
            Self::Some(entries) => entries.capacity() * std::mem::size_of::<u32>(),
        }
    }
    pub(crate) fn candidates(&self) -> Option<&[u32]> {
        match self {
            Self::All(_) => None,
            Self::Some(entries) => Some(entries),
        }
    }
}

impl QueryFacts {
    /// Whether the query lists `entry`, for a listing's count of selections
    /// it does not show.
    pub(crate) fn lists(&self, entry: usize) -> bool {
        self.matches.contains(entry)
    }

    /// Whether `entry` is in the highest selection-precedence tier.
    pub(super) fn is_preferred_match(&self, entry: usize) -> bool {
        if self.preferred_matches.is_empty() {
            self.matches.contains(entry)
        } else {
            u32::try_from(entry)
                .is_ok_and(|entry| self.preferred_matches.binary_search(&entry).is_ok())
        }
    }

    /// The earliest entry in tree order within the highest precedence tier.
    pub(super) fn first_preferred_match(&self) -> Option<usize> {
        if self.preferred_matches.is_empty() {
            self.matches.iter().next()
        } else {
            self.preferred_matches.first().map(|&entry| entry as usize)
        }
    }

    #[cfg(test)]
    pub(crate) fn match_visits(&self) -> usize {
        self.match_visits
    }
    pub(crate) fn candidate_indices(&self) -> Option<&[u32]> {
        self.matches.candidates()
    }
    pub(crate) fn cache_retained_bytes(&self) -> Option<usize> {
        if !self.content.is_empty() {
            return None;
        }
        self.retained_bytes()
    }
    /// The bytes a refinement base retains, content hits included; `None`
    /// for a content result no refining query may narrow from.
    pub(crate) fn refinement_retained_bytes(&self) -> Option<usize> {
        if self.scope.is_none() {
            return self.cache_retained_bytes();
        }
        let refinement = self.refinement.as_ref()?;
        let skipped = refinement
            .skipped
            .iter()
            .fold(0usize, |bytes, path| bytes.saturating_add(path.capacity()))
            .saturating_add(refinement.skipped.capacity() * std::mem::size_of::<PathBuf>());
        let hits = self.content.iter().fold(skipped, |bytes, hit| {
            bytes
                .saturating_add(hit.path.capacity())
                .saturating_add(hit.extract.capacity())
                .saturating_add(
                    hit.extract_highlights.capacity() * std::mem::size_of::<(usize, usize)>(),
                )
        });
        self.retained_bytes()?.checked_add(hits)
    }
    /// The content hits and skipped paths a refining query over `listing`
    /// may search alone.
    fn refinable_content(
        &self,
        listing: &Arc<content::Listing>,
    ) -> Option<(&[ContentMatch], &[PathBuf])> {
        self.refinement
            .as_ref()
            .filter(|refinement| refinement.listing.ptr_eq(&Arc::downgrade(listing)))
            .map(|refinement| (self.content.as_slice(), refinement.skipped.as_slice()))
    }
    /// Files the content search searched, when it ran.
    #[cfg(test)]
    pub(crate) fn content_candidates(&self) -> Option<usize> {
        self.content_candidates
    }
    fn retained_bytes(&self) -> Option<usize> {
        let plan_bytes = self
            .plan
            .try_lock()
            .ok()?
            .as_ref()
            .map_or_default(|cached| {
                std::mem::size_of::<CachedPlan>()
                    .saturating_add(std::mem::size_of::<super::summary::Plan>())
                    .saturating_add(cached.plan.retained_bytes())
                    .saturating_add(
                        cached
                            .selected
                            .as_ref()
                            .map_or_default(|path| path.capacity()),
                    )
            });
        Some(
            plan_bytes
                .saturating_add(self.matches.retained_bytes())
                .saturating_add(self.preferred_matches.capacity() * std::mem::size_of::<u32>())
                .saturating_add(self.spans.capacity() * std::mem::size_of::<(u32, u32)>())
                .saturating_add(self.span_nodes.capacity() * std::mem::size_of::<u32>())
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
        syntax: &super::ExcerptSyntax<'_>,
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
        super::summary::format(facts, self, budget, columns, &plan, syntax, permit)
    }
    /// The path a projection preferring `selected` selects, decided before
    /// any layout work so its caller can size the listing for it first.
    pub(crate) fn selection(
        &self,
        facts: &Facts,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Option<PathBuf>, String> {
        if self.fact_count != facts.len() {
            return Err("Directory query belongs to another discovery snapshot".to_owned());
        }
        let source = super::summary::selected_source(self, selected, |path, eligible| {
            facts.find_path(path, eligible, permit)
        })?;
        Ok(source.map(|entry| facts.path(entry)))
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
        let Ok(node) = u32::try_from(node) else {
            return &[];
        };
        let Ok(index) = self.span_nodes.binary_search(&node) else {
            return &[];
        };
        &self.spans[self.offsets[index] as usize..self.offsets[index + 1] as usize]
    }
    pub(crate) fn content(&self, entry: usize) -> Option<&ContentMatch> {
        let range = self.content_ranges.get(entry)?;
        (!range.is_empty()).then(|| &self.content[range.start])
    }
    /// The content-search hit of `entry` at `byte`.
    pub(crate) fn content_at(&self, entry: usize, byte: usize) -> Option<&ContentMatch> {
        let range = self.content_ranges.get(entry)?.clone();
        self.content[range].iter().find(|hit| hit.byte == byte)
    }
    pub(crate) fn content_groups(&self) -> impl Iterator<Item = (usize, &[ContentMatch])> {
        self.content_ranges
            .iter()
            .enumerate()
            .filter(|(entry, range)| self.matches.contains(*entry) && !range.is_empty())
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
    /// Character counts only for ancestry nodes visited by this query.
    label_chars: HashMap<u32, u32>,
    /// Sorted matching source identities, accumulated without per-entry allocation.
    survivors: Vec<u32>,
    /// Survivors tied at the best selection precedence seen so far.
    best_survivors: Vec<u32>,
    precedence: PrecedenceScratch,
    /// `(node, start, end)` spans in match order.
    triples: Vec<(u32, u32, u32)>,
    /// The ancestor spans of the previous and current matching entry.
    previous: Vec<(u32, u32, u32)>,
    current: Vec<(u32, u32, u32)>,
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
        if let Some(prefix) = state.as_ref()
            && prefix.parent == parent
        {
            text.truncate(prefix.bytes);
            chain.truncate(prefix.ancestors);
            text.push_str(facts.label(entry));
            chain.push(entry);
            return false;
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
/// covers survivor identities, span triples and reusable path buffers.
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
        if self.label_chars.capacity() > SCRATCH_RETAINED {
            self.label_chars.clear();
            self.label_chars.shrink_to(SCRATCH_RETAINED / 2);
        }
        bound(&mut self.survivors);
        bound(&mut self.best_survivors);
        self.precedence.trim(SCRATCH_RETAINED);
        bound(&mut self.triples);
        bound(&mut self.previous);
        bound(&mut self.current);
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

/// Sort and deduplicate only nodes that have path highlights.
fn compress_rows(triples: &mut Vec<(u32, u32, u32)>) -> (Vec<(u32, u32)>, Vec<u32>, Vec<u32>) {
    if triples.is_empty() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    triples.sort_unstable();
    triples.dedup();
    let mut spans = Vec::with_capacity(triples.len());
    let node_count = 1 + triples
        .windows(2)
        .filter(|pair| pair[0].0 != pair[1].0)
        .count();
    let mut nodes = Vec::with_capacity(node_count);
    let mut offsets = Vec::with_capacity(node_count + 1);
    for &(node, start, end) in triples.iter() {
        if nodes.last() != Some(&node) {
            nodes.push(node);
            offsets.push(narrow(spans.len()));
        }
        spans.push((start, end));
    }
    offsets.push(narrow(spans.len()));
    (spans, nodes, offsets)
}

/// What narrows a query's survivors before its patterns run.
#[derive(Clone, Copy)]
pub(crate) struct Narrowing<'a> {
    /// A proved base's survivors, which the query tests alone.
    pub(crate) candidates: Option<&'a [u32]>,
    /// Which kinds of entries may survive.
    pub(crate) kinds: super::EntryKinds,
}

/// The session's retained listing, and the completed result a refining
/// content query may narrow from (its refinement already proved).
#[derive(Clone, Copy)]
pub(crate) struct RetainedContent<'a> {
    pub(crate) listing: &'a Arc<content::Listing>,
    pub(crate) base: Option<&'a QueryFacts>,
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
        self.prepare_query_from(query, scope, occurrences, None, permit)
    }

    pub(crate) fn prepare_query_from(
        &self,
        query: &DirectoryQuery,
        scope: ContentScope,
        occurrences: bool,
        candidates: Option<&[u32]>,
        permit: &WorkerPermit,
    ) -> Result<QueryFacts, String> {
        self.prepare_query_using(
            query,
            scope,
            occurrences,
            Narrowing {
                candidates,
                kinds: super::EntryKinds::Mixed,
            },
            None,
            permit,
        )
    }

    pub(crate) fn prepare_query_using(
        &self,
        query: &DirectoryQuery,
        scope: ContentScope,
        occurrences: bool,
        narrowing: Narrowing<'_>,
        retained: Option<RetainedContent<'_>>,
        permit: &WorkerPermit,
    ) -> Result<QueryFacts, String> {
        permit.check()?;
        let Narrowing { candidates, kinds } = narrowing;
        let matcher = Orderless::from_query(&query.files, QueryOptions::PATH);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let mut partial = self.partial();
        let previous = retained.and_then(|retained| {
            let base = retained.base?;
            Some((base, base.refinable_content(retained.listing)?))
        });
        // A refining query's entries are among the base's survivors too.
        let candidates = candidates.or_else(|| previous?.0.candidate_indices());
        let content = match &query.content {
            ContentQuery::Active(predicate) => {
                let hits = if let Some(RetainedContent { listing, .. }) = retained {
                    let narrowed = match previous {
                        // Occurrence results hold several adjacent hits per file.
                        Some((_, (hits, skipped))) => Some(
                            hits.chunk_by(|a, b| a.path == b.path)
                                .map(|group| {
                                    group[0].path.strip_prefix(&self.root).map(Path::to_owned)
                                })
                                .chain(skipped.iter().cloned().map(Ok))
                                .collect::<Result<_, _>>()
                                .map_err(|_| "Content search: a refined hit left its root")?,
                        ),
                        None => None,
                    };
                    content::search_retained(
                        &self.root,
                        content::Retained { listing, narrowed },
                        &query.files,
                        predicate,
                        scope,
                        occurrences,
                        permit,
                    )?
                } else {
                    let search = if occurrences {
                        content::search_occurrences
                    } else {
                        content::search
                    };
                    search(
                        &self.root,
                        self.policy,
                        &query.files,
                        predicate,
                        scope,
                        permit,
                    )?
                };
                partial |= hits.partial;
                Some(hits)
            }
            ContentQuery::Absent | ContentQuery::Pending => None,
        };
        let mut prepared = QueryFacts {
            plan: Mutex::new(None),
            #[cfg(test)]
            layout_calls: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            match_visits: 0,
            matches: Matches::Some(Vec::new()),
            preferred_matches: Vec::new(),
            fact_count: self.len(),
            kinds,
            spans: Vec::new(),
            span_nodes: Vec::new(),
            offsets: Vec::new(),
            content_ranges: if content.is_some() {
                vec![0..0; self.len()]
            } else {
                Vec::new()
            },
            content: Vec::new(),
            root_selectable: matches!(query.content, ContentQuery::Absent)
                && query.files.groups.is_empty(),
            pending_content: matches!(query.content, ContentQuery::Pending),
            partial,
            scope: matches!(query.content, ContentQuery::Active(_)).then_some(scope),
            refinement: None,
            #[cfg(test)]
            content_candidates: content.as_ref().map(|hits| hits.domain_files),
        };
        if let Some(hits) = content {
            // Only a retained listing outlives this query for a later one to
            // narrow over; every hit must resolve to a kept entry.
            let mut refinable = hits.refinable && retained.is_some();
            let mut resolved = Vec::with_capacity(hits.matches.len());
            for hit in hits.matches {
                let entry = self.find_path(
                    &hit.path,
                    |entry| matches!(self.kind(entry), EntryKind::File | EntryKind::Symlink),
                    permit,
                )?;
                match entry {
                    Some(entry) => {
                        resolved.push((entry, hit));
                    }
                    _ => {
                        prepared.partial = true;
                        refinable = false;
                    }
                }
            }
            prepared.refinement =
                retained
                    .filter(|_| refinable)
                    .map(|retained| ContentRefinement {
                        listing: Arc::downgrade(retained.listing),
                        skipped: hits.skipped,
                    });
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
                candidates,
                &mut prepared,
                &mut scratch,
                permit,
            );
            if result.is_ok() {
                if !matches!(prepared.matches, Matches::All(_)) {
                    prepared.matches = Matches::Some(scratch.survivors.clone());
                }
                if !scratch.best_survivors.is_empty()
                    && scratch.best_survivors.len() < scratch.survivors.len()
                {
                    prepared.preferred_matches = scratch.best_survivors.clone();
                }
                (prepared.spans, prepared.span_nodes, prepared.offsets) =
                    compress_rows(&mut scratch.triples);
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
        candidates: Option<&[u32]>,
        prepared: &mut QueryFacts,
        scratch: &mut Scratch,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let has_content = prepared.scope.is_some();
        let Scratch {
            text,
            chain,
            prefix,
            ranges,
            label_chars,
            survivors,
            best_survivors,
            precedence,
            triples,
            previous,
            current,
        } = scratch;
        *prefix = None;
        triples.clear();
        previous.clear();
        survivors.clear();
        best_survivors.clear();
        label_chars.clear();
        let rank_matches = matcher.has_multiple_positive_components();
        let mut best_rank: Option<(u8, bool)> = None;
        let kinds = prepared.kinds;
        if all_paths && !has_content && candidates.is_none() && kinds == super::EntryKinds::Mixed {
            prepared.matches = Matches::All(self.len());
            return Ok(());
        }
        let all = if candidates.is_none() {
            1..self.len()
        } else {
            0..0
        };
        for entry in all.chain(
            candidates
                .unwrap_or(&[])
                .iter()
                .map(|&value| value as usize),
        ) {
            permit.check()?;
            #[cfg(test)]
            {
                prepared.match_visits += 1;
            }
            if entry == 0 || entry >= self.len() {
                return Err("Directory candidates belong to another snapshot".to_owned());
            }
            if has_content && prepared.content_ranges[entry].is_empty() {
                continue;
            }
            if !kinds.admits(self.is_dir(entry)) {
                continue;
            }
            // With no file predicate there can be no path paint spans. Keep
            // content eligibility above, without constructing every path label
            // and ancestry chain merely to match an empty pattern.
            if all_paths {
                survivors.push(narrow(entry));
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
            survivors.push(narrow(entry));
            matcher.ranges_into(text, 0, ranges);
            current.clear();
            let mut offset = 0;
            let mut leaf_matched = false;
            for &node in chain.iter() {
                let chars = *label_chars
                    .entry(narrow(node))
                    .or_insert_with(|| narrow(self.label(node).chars().count()));
                let end = offset + chars as usize;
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
                        } else {
                            leaf_matched = true;
                        }
                        triples.push(triple);
                    }
                }
                offset = end + 1;
            }
            if rank_matches {
                let rank = (
                    matcher
                        .match_precedence_into(text, precedence)
                        .disjoint_terms,
                    leaf_matched,
                );
                match best_rank {
                    None => {
                        best_rank = Some(rank);
                        best_survivors.push(narrow(entry));
                    }
                    Some(current_best) if rank > current_best => {
                        best_rank = Some(rank);
                        best_survivors.clear();
                        best_survivors.push(narrow(entry));
                    }
                    Some(current_best) if rank == current_best => {
                        best_survivors.push(narrow(entry));
                    }
                    Some(_) => {}
                }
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
        super::summary::project(
            self,
            query,
            budget,
            columns,
            selected,
            &crate::test_fixtures::excerpt_syntax(&crate::test_fixtures::CATALOG),
            permit,
        )
    }
}

#[cfg(test)]
mod tests;
