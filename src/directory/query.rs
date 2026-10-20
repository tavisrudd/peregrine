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
    sync::Arc,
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

pub(crate) struct QueryFacts {
    pub(super) matches: Vec<bool>,
    pub(super) highlights: Vec<Vec<(usize, usize)>>,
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
        Some(
            self.matches
                .capacity()
                .saturating_add(
                    self.highlights.capacity() * std::mem::size_of::<Vec<(usize, usize)>>(),
                )
                .saturating_add(
                    self.highlights
                        .iter()
                        .map(|spans| spans.capacity() * std::mem::size_of::<(usize, usize)>())
                        .sum::<usize>(),
                )
                .saturating_add(
                    self.content_ranges.capacity() * std::mem::size_of::<Range<usize>>(),
                )
                .saturating_add(self.content.capacity() * std::mem::size_of::<ContentMatch>()),
        )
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
                self.highlights[node]
                    .iter()
                    .map(|(start, end)| (start + offset, end + offset)),
            );
            offset += facts.label(node).chars().count() + 1;
        }
        ranges.sort_unstable();
        ranges.dedup();
        ranges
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
            matches: vec![false; self.len()],
            highlights: vec![Vec::new(); self.len()],
            content_ranges: vec![0..0; self.len()],
            content: Vec::new(),
            root_selectable: matches!(query.content, ContentQuery::Absent)
                && query.files.groups.is_empty(),
            pending_content: matches!(query.content, ContentQuery::Pending),
            partial,
            scope: matches!(query.content, ContentQuery::Active(_)).then_some(scope),
        };
        let all_paths = query.files.groups.is_empty();
        let mut text = String::new();
        let mut chain = Vec::new();
        let mut ranges = Vec::new();
        // Character counts of labels, computed once per node: an ancestor is
        // visited once for every matching entry below it.
        let mut label_chars = if all_paths {
            Vec::new()
        } else {
            vec![usize::MAX; self.len()]
        };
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
            self.write_relative_label(entry, &mut text, &mut chain);
            if self.is_dir(entry) {
                // Match the directory spelling shown by the tree, including
                // its separator, without changing raw identities or labels.
                text.push('/');
            }
            if !matcher.matches(&text) {
                continue;
            }
            prepared.matches[entry] = true;
            matcher.ranges_into(&text, 0, &mut ranges);
            let mut offset = 0;
            for &node in &chain {
                if label_chars[node] == usize::MAX {
                    label_chars[node] = self.label(node).chars().count();
                }
                let end = offset + label_chars[node];
                for &(start, stop) in &ranges {
                    if start < end && stop > offset {
                        let span = (start.max(offset) - offset, stop.min(end) - offset);
                        let spans = &mut prepared.highlights[node];
                        // Every matching descendant distributes its ranges
                        // over the same ancestors; keep each span once.
                        if node == entry || !spans.contains(&span) {
                            spans.push(span);
                        }
                    }
                }
                offset = end + 1;
            }
        }
        // Discovery and rg listing have independent bounds. A content hit that
        // has no accepted tree identity must remain visibly incomplete.
        prepared.partial |= content.as_ref().is_some_and(|hits| !hits.is_empty());
        Ok(prepared)
    }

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
                assert!(allocations <= 3,
                    "empty predicates allocate only the three fact arrays, not per-entry labels: {entries} entries allocated {allocations}");
                assert_eq!(
                    prepared.matches.iter().filter(|matched| **matched).count(),
                    entries
                );
                assert!(prepared.highlights.iter().all(Vec::is_empty));
            }
        }
    }

    #[test]
    fn nonempty_path_queries_allocate_only_retained_match_output_per_entry() {
        let permit = WorkerPermit::for_test();
        for (text, matches, paints) in [
            ("never-present", false, false),
            ("!absent", true, false),
            ("entry", true, true),
        ] {
            let query = DirectoryQuery::parse(text);
            let measure = |entries| {
                let facts = flat_facts(entries);
                let (prepared, allocations) = crate::alloc_count::count_allocations(|| {
                    facts
                        .prepare_query_view(&query, ContentScope::Line, false, &permit)
                        .unwrap()
                });
                assert_eq!(
                    prepared.matches.iter().filter(|matched| **matched).count(),
                    if matches { entries } else { 0 }
                );
                assert_eq!(
                    prepared
                        .highlights
                        .iter()
                        .filter(|ranges| !ranges.is_empty())
                        .count(),
                    if paints { entries } else { 0 }
                );
                allocations
            };
            // The first query on a thread initializes lazy matcher state.
            measure(1);
            let small = measure(1);
            let large = measure(2400);
            assert_eq!(
                large - small,
                if paints { 2399 } else { 0 },
                "{text}: extra entries allocate only their retained painted ranges"
            );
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

    #[test]
    fn ancestor_spans_are_kept_once_however_many_descendants_match() {
        let permit = WorkerPermit::for_test();
        let query = DirectoryQuery::parse("entry");
        let measure = |files| {
            let (_tree, facts) = nested_tree(files);
            let (prepared, allocations) = crate::alloc_count::count_allocations(|| {
                facts
                    .prepare_query_view(&query, ContentScope::Line, false, &permit)
                    .unwrap()
            });
            let directory = (1..facts.len())
                .find(|entry| facts.label(*entry) == "entry-dir")
                .unwrap();
            assert_eq!(prepared.highlights[directory], [(0, 5)]);
            let leaf = (1..facts.len())
                .find(|entry| facts.label(*entry) == "entry-0000.rs")
                .unwrap();
            assert_eq!(
                prepared.relative_highlights(&facts, leaf),
                [(0, 5), (22, 27)]
            );
            assert_eq!(
                prepared
                    .highlights
                    .iter()
                    .filter(|ranges| !ranges.is_empty())
                    .count(),
                files + 1
            );
            allocations
        };
        measure(1);
        let small = measure(1);
        let large = measure(300);
        assert_eq!(
            large - small,
            299,
            "a matching directory keeps one span, not one per matching descendant"
        );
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
            assert!(plain.highlights.iter().all(Vec::is_empty));
            assert!(spaced.highlights.iter().all(Vec::is_empty));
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
