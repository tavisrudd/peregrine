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
        label: crate::text::sanitize_label_owned(label),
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
            let mut text = self.relative_label(entry);
            if self.is_dir(entry) {
                // Match the directory spelling shown by the tree, including
                // its separator, without changing raw identities or labels.
                text.push('/');
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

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
