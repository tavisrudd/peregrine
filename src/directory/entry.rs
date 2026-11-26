use super::{
    EntryKind, ExcerptSyntax, Facts, LinkTarget, Narrowing, Policy, QueryFacts, RetainedContent,
    RowKind, Summary, append_content_excerpt,
    content::{Listing, listing},
    write_link_target,
};
use crate::entry_source::{
    EntryPolicy, EntryPreviewPlacement, EntryProjection, EntryQuery, EntryRow, EntrySearchOptions,
    EntrySegment, EntrySnapshot, PreviewSearchQuery, QuerySession, RowSelects,
};
use crate::faces::{DIRECTORY_SEARCH_MATCH, settings};
use crate::position::SourceHint;
use crate::retained::{ReservedConsumer, RetainedCache};
use crate::search_pattern::syntax::{ContentQuery, DirectoryQuery, MatchScope, QueryOptions};
use crate::selection::{Candidate, Target};
use crate::worker::{WorkerJob, WorkerPermit};
use pere_core::mode::Catalog;
use std::any::Any;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

impl EntrySnapshot for Facts {
    fn root(&self) -> &Path {
        &self.root
    }
    fn entry_at(&self, path: &Path) -> Option<usize> {
        Facts::entry_at(self, path)
    }
    fn indexes_entries(&self) -> bool {
        true
    }
    fn retained_preview(
        self: Arc<Self>,
        root: &Path,
        rows: usize,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntrySnapshot>>, String> {
        Ok(Facts::retained_preview(&self, root, rows, permit)?
            .map(|facts| Arc::new(facts) as Arc<dyn EntrySnapshot>))
    }
    fn discovery_complete(&self) -> bool {
        self.discovery_complete
    }
    fn covers_rows(&self, rows: usize) -> bool {
        Facts::covers_rows(self, rows)
    }
    fn cache_retained_bytes(&self) -> Option<usize> {
        self.reusable_retained_bytes()
    }
    fn same_entries(
        &self,
        other: &dyn EntrySnapshot,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        let Some(other) = (other as &dyn Any).downcast_ref::<Self>() else {
            return Ok(false);
        };
        self.same_discovery(other, permit)
    }
    fn initial_selection(&self) -> Option<&Path> {
        Some(&self.root)
    }
    fn root_link_text(
        &self,
        catalog: &Catalog,
        room: usize,
        base: usize,
        segments: &mut Vec<EntrySegment>,
    ) -> Option<String> {
        // The root's own link was read with the scan: no lock, no system
        // call, so the UI thread may ask.
        let link = self.root_link()?;
        let mut text = String::new();
        write_link_target(
            &mut text,
            link.view(),
            room,
            false,
            catalog,
            None,
            (segments, 0, base),
        );
        Some(text)
    }
    fn prepare(
        &self,
        query: &str,
        budget: usize,
        selected: Option<&Path>,
        catalog: Option<&Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        let catalog = catalog.ok_or("Directory listings require the session catalog")?;
        let summary = self.summary_in(
            query,
            budget,
            selected,
            &ExcerptSyntax {
                catalog,
                theme: settings().syntax_theme,
                highlighter: self.highlighter,
            },
            permit,
        )?;
        project_directory(self, summary, None, permit)
    }
    fn start_query_session(&self, policy: EntryPolicy) -> Option<QuerySession> {
        let cache = RetainedCache::<(), Listing>::with_capacity(1);
        let (producer, consumer) = RetainedCache::reserve(&cache, ())
            .expect("a fresh search session has a free listing slot");
        let root = self.root.clone();
        let policy = Policy {
            hidden: policy.hidden,
            no_ignore: policy.no_ignore,
        };
        #[cfg(test)]
        let listing_runs = Arc::new(AtomicUsize::new(0));
        #[cfg(test)]
        let worker_runs = listing_runs.clone();
        let job = WorkerJob::spawn_low_priority("directory listing", move |permit| {
            #[cfg(test)]
            worker_runs.fetch_add(1, Ordering::Relaxed);
            let result = listing(&root, policy, permit);
            producer.finish(result);
            Ok(())
        });
        Some(QuerySession {
            _job: job,
            data: Arc::new(consumer),
            #[cfg(test)]
            listing_runs,
        })
    }
    fn prepare_query(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        self.prepare_scoped_from(query, options, None, &[], None, permit)
    }
    fn prepare_scoped_from(
        self: Arc<Self>,
        query: &str,
        options: EntrySearchOptions,
        _scope: Option<&Path>,
        bases: &[Option<(&str, &dyn EntryQuery)>],
        session: Option<&(dyn Any + Send + Sync)>,
        permit: &WorkerPermit,
    ) -> Result<Option<Arc<dyn EntryQuery>>, String> {
        let parsed = DirectoryQuery::parse(query);
        // A filename query tests only a proved base's survivors. A content
        // query narrows to the files a completed content query matched when
        // both its predicates imply that query's; the history keeps only
        // bases of the same scope and occurrence mode.
        let mut candidates = None;
        let mut content_base = None;
        for (old, base) in bases.iter().flatten() {
            let previous = DirectoryQuery::parse(old);
            if !parsed
                .files
                .refines(&previous.files, QueryOptions::PATH, QueryOptions::PATH)
            {
                continue;
            }
            match (&parsed.content, &previous.content) {
                (ContentQuery::Active(content), ContentQuery::Active(old_content)) => {
                    let base: &dyn Any = *base;
                    content_base = content_base.or_else(|| {
                        content
                            .refines(
                                old_content,
                                QueryOptions::default(),
                                QueryOptions::default(),
                            )
                            .then(|| base.downcast_ref::<DirectoryQueryProjection>())
                            .flatten()
                            .map(|base| &base.facts)
                    });
                }
                (ContentQuery::Active(_), _) => {}
                (content, old_content) if content == old_content => {
                    candidates = candidates.or_else(|| base.candidate_indices());
                }
                _ => {}
            }
        }
        let listing = if matches!(parsed.content, ContentQuery::Active(_)) {
            session
                .map(|session| {
                    session
                        .downcast_ref::<ReservedConsumer<(), Listing>>()
                        .ok_or_else(|| "Directory search session changed".to_owned())?
                        .wait(permit)
                })
                .transpose()?
        } else {
            None
        };
        let facts = Facts::prepare_query_using(
            &self,
            &parsed,
            options.scope,
            options.occurrences,
            Narrowing {
                candidates,
                kinds: options.kinds,
            },
            listing.as_ref().map(|listing| RetainedContent {
                listing,
                base: content_base,
            }),
            permit,
        )?;
        let search = match parsed.content {
            ContentQuery::Active(query) => Some(Arc::new(PreviewSearchQuery {
                query,
                scope: options.scope,
            })),
            _ => None,
        };
        Ok(Some(Arc::new(DirectoryQueryProjection {
            search,
            occurrences: options.occurrences,
            snapshot: self,
            facts,
        })))
    }
}

pub(crate) struct DirectoryQueryProjection {
    occurrences: bool,
    search: Option<Arc<PreviewSearchQuery>>,
    snapshot: Arc<Facts>,
    pub(crate) facts: QueryFacts,
}
impl EntryQuery for DirectoryQueryProjection {
    fn cache_retained_bytes(&self) -> Option<usize> {
        if self.search.is_some() || self.occurrences {
            return None;
        }
        self.facts
            .cache_retained_bytes()
            .map(|bytes| bytes.saturating_add(size_of::<Self>()))
    }
    fn narrowing_retained_bytes(&self) -> Option<usize> {
        self.facts.candidate_indices()?;
        // Content results are kept, in either occurrence mode, as refinement
        // bases only; path results keep the speculative cache's exclusions.
        if self.occurrences && self.search.is_none() {
            return None;
        }
        self.facts
            .refinement_retained_bytes()
            .map(|bytes| bytes.saturating_add(size_of::<Self>()))
    }
    fn reads_file_contents(&self) -> bool {
        self.facts.content_scope().is_some()
    }
    fn lists_entry(&self, entry: usize) -> Option<bool> {
        Some(self.facts.lists(entry))
    }
    fn candidate_indices(&self) -> Option<&[u32]> {
        self.facts.candidate_indices()
    }
    #[cfg(test)]
    fn candidate_visits(&self) -> Option<usize> {
        Some(self.facts.match_visits())
    }
    fn containing_file(&self, candidate: &Candidate) -> Option<Arc<Candidate>> {
        (!matches!(candidate.target, Target::Directory(_))).then(|| candidate.containing_file())
    }
    fn hit_excerpt(&self, entry: usize, byte: usize) -> Option<&str> {
        self.facts
            .content_at(entry, byte)
            .map(|hit| hit.extract.as_str())
    }
    fn preview_search(&self) -> Option<Arc<PreviewSearchQuery>> {
        self.search.clone()
    }
    fn preview_placement(&self) -> EntryPreviewPlacement {
        if self.facts.pending_content() || self.facts.content_scope().is_some() {
            EntryPreviewPlacement::Above
        } else {
            EntryPreviewPlacement::Responsive
        }
    }
    fn status(&self) -> &str {
        if self.facts.pending_content() {
            " · enter content query"
        } else {
            match self.facts.content_scope() {
                Some(MatchScope::Line) if self.occurrences => " · line content · occurrences",
                Some(MatchScope::File) if self.occurrences => " · whole-file content · occurrences",
                Some(MatchScope::Line) => " · line content",
                Some(MatchScope::File) => " · whole-file content",
                None => "",
            }
        }
    }
    fn resolved_selection(
        &self,
        selected: Option<&Path>,
        permit: &WorkerPermit,
    ) -> Result<Option<Option<PathBuf>>, String> {
        if self.occurrences && self.facts.content_scope().is_some() {
            return Ok(None);
        }
        self.facts
            .selection(&self.snapshot, selected, permit)
            .map(Some)
    }
    fn project(
        &self,
        budget: usize,
        columns: usize,
        selected: Option<&Path>,
        catalog: Option<&Catalog>,
        permit: &WorkerPermit,
    ) -> Result<EntryProjection, String> {
        if self.occurrences && self.facts.content_scope().is_some() {
            return project_occurrences(
                &self.snapshot,
                &self.facts,
                budget,
                selected,
                catalog.ok_or("Entry occurrences require the session catalog")?,
                permit,
            );
        }
        let catalog = catalog.ok_or("Directory listings require the session catalog")?;
        let summary = self.facts.project_reusing(
            &self.snapshot,
            budget,
            columns,
            selected,
            &ExcerptSyntax {
                catalog,
                theme: settings().syntax_theme,
                highlighter: self.snapshot.highlighter,
            },
            permit,
        )?;
        project_directory(&self.snapshot, summary, Some(&self.facts), permit)
    }
}
fn project_occurrences(
    snapshot: &Facts,
    query: &QueryFacts,
    budget: usize,
    selected: Option<&Path>,
    catalog: &Catalog,
    permit: &WorkerPermit,
) -> Result<EntryProjection, String> {
    let mut rows = Vec::new();
    let mut matched = 0;
    let mut syntax_bytes = 0;
    let syntax = ExcerptSyntax {
        theme: settings().syntax_theme,
        catalog,
        highlighter: snapshot.highlighter,
    };
    for (entry, hits) in query.content_groups() {
        permit.check()?;
        let path = snapshot.path(entry);
        let link = (snapshot.kind(entry) == EntryKind::Symlink)
            .then(|| snapshot.resolve_link(entry, permit).ok().flatten())
            .flatten();
        let icon = catalog.listing_icon(&path, false);
        let prefix_width = icon.glyph.chars().count() + 1;
        let file_level = hits.len() == 1 && hits[0].file_level;
        rows.push(EntryRow {
            candidate: None,
            entry: Some(entry),
            selects: RowSelects::File,
            link,
            hit_line_column: None,
            text: format!(
                "{}{} {}\x1b[0m",
                icon.face,
                icon.glyph,
                snapshot.relative_label(entry)
            ),
            highlights: query
                .relative_highlights(snapshot, entry)
                .into_iter()
                .map(|(start, end)| (start + prefix_width, end + prefix_width))
                .collect(),
            level: 0,
            matched: file_level,
            target: Some((path.clone(), false)),
            location: file_level.then(|| SourceHint {
                stamp: hits[0].stamp.clone(),
                byte: hits[0].byte,
            }),
        });
        if file_level {
            matched += 1;
            continue;
        }
        for hit in hits {
            permit.check()?;
            let mut text = String::new();
            let mut highlights = Vec::new();
            append_content_excerpt(
                &mut text,
                &mut highlights,
                hit,
                2,
                &mut syntax_bytes,
                &syntax,
                permit,
            );
            rows.push(EntryRow {
                candidate: None,
                entry: Some(entry),
                selects: RowSelects::Location,
                link,
                hit_line_column: Some((hit.line, hit.column)),
                text,
                highlights,
                level: 1,
                matched: true,
                target: Some((path.clone(), false)),
                location: Some(SourceHint {
                    stamp: hit.stamp.clone(),
                    byte: hit.byte,
                }),
            });
            matched += 1;
        }
    }
    let selected = selected
        .filter(|path| {
            rows.iter()
                .any(|row| row.target.as_ref().is_some_and(|target| target.0 == *path))
        })
        .map(Path::to_owned)
        .or_else(|| {
            rows.first()
                .and_then(|row| row.target.as_ref().map(|target| target.0.clone()))
        });
    Ok(EntryProjection {
        segments: Vec::new(),
        keyboard_start_row: 0,
        match_face: DIRECTORY_SEARCH_MATCH,
        overflow: rows.len() > budget,
        rows,
        matched,
        partial: query.partial(),
        selected,
    })
}
fn project_directory(
    facts: &Facts,
    summary: Summary,
    query: Option<&QueryFacts>,
    permit: &WorkerPermit,
) -> Result<EntryProjection, String> {
    let mut rows = Vec::with_capacity(summary.rows.len());
    for row in summary.rows {
        permit.check()?;
        let mut link = row.link;
        let target = match row.kind {
            RowKind::Root | RowKind::Match | RowKind::Context => row.entry.and_then(|id| {
                let path = facts.path(id);
                match facts.kind(id) {
                    EntryKind::Directory => Some((path, true)),
                    EntryKind::File => Some((path, false)),
                    // The kind the row was drawn with, so a row drawn as
                    // broken never selects a file; opening acts on the file
                    // system as it is then. Every drawn link row is resolved
                    // by its projection; should one not be, it is read here,
                    // on this worker, rather than select nothing.
                    EntryKind::Symlink => {
                        link = link.or_else(|| facts.resolve_link(id, permit).ok().flatten());
                        match link {
                            Some(LinkTarget::Directory) => Some((path, true)),
                            Some(_) => Some((path, false)),
                            None => None,
                        }
                    }
                    EntryKind::Other => None,
                }
            }),
            RowKind::Unlisted(_) | RowKind::Unexplored => None,
        };
        let hit = row
            .entry
            .and_then(|entry| query.and_then(|query| query.content(entry)));
        let selects = match &target {
            None => RowSelects::Nothing,
            Some((_, true)) => RowSelects::Directory,
            Some(_) if link.is_some_and(|kind| kind != LinkTarget::File) => RowSelects::Nothing,
            Some(_) if hit.is_some_and(|hit| !hit.file_level) => RowSelects::Location,
            Some(_) => RowSelects::File,
        };
        rows.push(EntryRow {
            candidate: None,
            entry: row.entry,
            selects,
            link,
            hit_line_column: hit.map(|hit| (hit.line, hit.column)),
            matched: matches!(row.kind, RowKind::Match),
            target,
            text: row.text,
            highlights: row.highlights,
            level: row.depth,
            location: query
                .and_then(|query| query.content(row.entry?))
                .map(|hit| SourceHint {
                    stamp: hit.stamp.clone(),
                    byte: hit.byte,
                }),
        });
    }
    Ok(EntryProjection {
        segments: summary.segments,
        keyboard_start_row: 1,
        match_face: DIRECTORY_SEARCH_MATCH,
        selected: summary.selected.map(|id| facts.path(id)),
        matched: summary.matched,
        partial: summary.partial,
        overflow: summary.overflow,
        rows,
    })
}

#[cfg(test)]
mod tests;
