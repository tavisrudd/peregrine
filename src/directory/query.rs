//! Immutable query eligibility, separate from tree geometry and presentation.
use super::{content, ContentMatch, ContentScope, EntryKind, Facts, Summary};
use crate::{
    search_pattern::{
        syntax::{ContentQuery, DirectoryQuery},
        Orderless, QueryOptions,
    },
    worker::WorkerPermit,
};
use std::{collections::HashMap, path::Path};

pub(crate) struct QueryFacts {
    pub(super) matches: Vec<bool>,
    pub(super) highlights: Vec<Vec<(usize, usize)>>,
    pub(super) root_selectable: bool,
    pub(super) partial: bool,
    content_indices: Vec<Option<usize>>,
    content: Vec<ContentMatch>,
    pending_content: bool,
    scope: Option<ContentScope>,
}

impl QueryFacts {
    pub(crate) fn content(&self, entry: usize) -> Option<&ContentMatch> {
        self.content_indices
            .get(entry)
            .copied()
            .flatten()
            .and_then(|index| self.content.get(index))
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
        permit.check()?;
        let matcher = Orderless::from_query(&query.files, QueryOptions::PATH);
        if !matcher.errors().is_empty() {
            return Err(matcher.errors().join("; "));
        }
        let mut partial = self.partial();
        let mut content = match &query.content {
            ContentQuery::Active(predicate) => {
                let hits = content::search(
                    &self.root,
                    self.policy,
                    &query.files,
                    predicate,
                    scope,
                    permit,
                )?;
                partial |= hits.partial;
                Some(
                    hits.matches
                        .into_iter()
                        .map(|hit| (hit.path.clone(), hit))
                        .collect::<HashMap<_, _>>(),
                )
            }
            ContentQuery::Absent | ContentQuery::Pending => None,
        };
        let mut prepared = QueryFacts {
            matches: vec![false; self.len()],
            highlights: vec![Vec::new(); self.len()],
            content_indices: vec![None; self.len()],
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
                let Some(hit) = hits.remove(&self.path(entry)) else {
                    continue;
                };
                prepared.content_indices[entry] = Some(prepared.content.len());
                prepared.content.push(hit);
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
