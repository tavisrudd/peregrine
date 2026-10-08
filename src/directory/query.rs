//! Immutable query eligibility, separate from tree geometry and presentation.
use super::{content, ContentMatch, ContentScope, EntryKind, Facts, Summary};
use crate::{
    search_pattern::{
        syntax::{ContentQuery, DirectoryQuery},
        Orderless, QueryOptions,
    },
    worker::WorkerPermit,
};
use std::{collections::HashMap, ops::Range, path::Path};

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
    pub(crate) fn partial(&self) -> bool {
        self.partial
    }
    pub(crate) fn relative_highlights(&self, facts: &Facts, entry: usize) -> Vec<(usize, usize)> {
        let mut chain = Vec::new();
        let mut node = entry;
        while let Some(parent) = facts.nodes[node].parent {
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
            let text = self.relative_label(entry);
            if !matcher.matches(&text) {
                continue;
            }
            prepared.matches[entry] = true;
            let ranges = matcher.ranges(&text);
            let mut chain = Vec::new();
            let mut node = entry;
            while let Some(parent) = self.nodes[node].parent {
                chain.push(node);
                node = parent;
            }
            let mut offset = 0;
            for node in chain.into_iter().rev() {
                let end = offset + self.label(node).chars().count();
                for &(start, stop) in &ranges {
                    if start < end && stop > offset {
                        prepared.highlights[node]
                            .push((start.max(offset) - offset, stop.min(end) - offset));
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
