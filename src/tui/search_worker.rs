//! Worker-owned isearch corpora and query caches. Windows retain admission and
//! effects; producers lend displayed rows and source correspondence only.
use super::search_ui::{RebuildPurpose, SearchOccurrence, SearchRows, SearchSession};
use crate::{
    position::SnapshotPosition,
    worker::{Latest, LatestWorker, WorkerPermit},
};

/// Immutable producer capture. Its key identifies reusable corpus geometry;
/// request-specific owner/fold generations stay in the window model's captured
/// request, which it validates before applying the derived result.
pub(super) trait SearchSource: Send + 'static {
    type Key: Eq + Send + 'static;
    type Corpus: SearchCorpus + Send + 'static;
    type Publication: Send + 'static;

    fn key(&self) -> Self::Key;
    fn prepare(&self, permit: &WorkerPermit) -> Result<Self::Corpus, String>;
    fn prepare_query(
        &self,
        _corpus: &mut Self::Corpus,
        _query: &Query,
        _permit: &WorkerPermit,
    ) -> Result<Option<(usize, usize)>, String> {
        Ok(None)
    }
    fn query_publication(
        &self,
        corpus: &mut Self::Corpus,
        session: &SearchSession,
        permit: &WorkerPermit,
    ) -> Result<Self::Publication, String>;
    fn selection_publication(
        &self,
        _corpus: &mut Self::Corpus,
        _selected: SearchOccurrence,
        _direction: i8,
        _permit: &WorkerPermit,
    ) -> Result<Self::Publication, String> {
        Err("This producer does not prepare hidden search selections".to_owned())
    }
}

pub(super) trait SearchCorpus {
    type Rows<'a>: SearchRows
    where
        Self: 'a;
    fn rows<'a>(&'a mut self, permit: &'a WorkerPermit) -> Self::Rows<'a>;
}

/// Small request state; accepted occurrence vectors never clone on the UI.
pub(super) struct Query {
    pub query: String,
    pub input_cursor: usize,
    pub direction: i8,
    pub origin: Option<SnapshotPosition>,
    pub anchor: (usize, usize),
    pub purpose: RebuildPurpose,
}

struct Cache<S: SearchSource> {
    key: S::Key,
    corpus: S::Corpus,
    session: SearchSession,
}

/// Derived state owned by the shared worker runner. The existing window model
/// owns request lifetime, cancellation, admission and mutation through SearchWork.
/// This cache is not authoritative and introduces no input dispatch loop.
pub(super) struct SearchCache<S: SearchSource> {
    cached: Option<Cache<S>>,
}

impl<S: SearchSource> SearchCache<S> {
    pub(super) fn new() -> Self {
        Self { cached: None }
    }

    fn corpus(&mut self, source: &S, permit: &WorkerPermit) -> Result<&mut Cache<S>, String> {
        permit.check()?;
        let key = source.key();
        if self.cached.as_ref().is_none_or(|cached| cached.key != key) {
            self.cached = Some(Cache {
                key,
                corpus: source.prepare(permit)?,
                session: SearchSession::default(),
            });
        }
        Ok(self.cached.as_mut().expect("prepared search corpus"))
    }

    pub(super) fn query(
        &mut self,
        source: &S,
        query: Query,
        permit: &WorkerPermit,
    ) -> Result<S::Publication, String> {
        let cached = self.corpus(source, permit)?;
        let anchor = source
            .prepare_query(&mut cached.corpus, &query, permit)?
            .unwrap_or(query.anchor);
        if let Ok(index) = cached
            .session
            .occurrences
            .occurrences
            .binary_search_by_key(&query.anchor, |hit| (hit.row, hit.start))
        {
            cached.session.occurrences.select_physical(index);
        } else {
            // Only an explicitly captured accepted occurrence may preserve a
            // selection. A fresh session's source anchor must not inherit the
            // previous session's point from this derived narrowing cache.
            cached.session.occurrences.clear();
            cached.session.selected_anchors = None;
        }
        cached.session.query = query.query;
        cached.session.input_cursor = query.input_cursor;
        cached.session.direction = query.direction;
        cached.session.origin = query.origin;
        {
            let mut rows = cached.corpus.rows(permit);
            cached
                .session
                .rebuild_from(&mut rows, anchor, query.purpose, permit)?;
            cached.session.capture_selected_anchors(&mut rows);
            rows.check()?;
        }
        let publication = source.query_publication(&mut cached.corpus, &cached.session, permit)?;
        permit.check()?;
        Ok(publication)
    }

    pub(super) fn select(
        &mut self,
        source: &S,
        selected: SearchOccurrence,
        direction: i8,
        permit: &WorkerPermit,
    ) -> Result<S::Publication, String> {
        let cached = self.corpus(source, permit)?;
        if let Ok(index) = cached
            .session
            .occurrences
            .occurrences
            .binary_search_by_key(&(selected.row, selected.start), |occurrence| {
                (occurrence.row, occurrence.start)
            })
        {
            cached.session.occurrences.select_physical(index);
            cached.session.direction = direction;
        }
        let publication =
            source.selection_publication(&mut cached.corpus, selected, direction, permit)?;
        permit.check()?;
        Ok(publication)
    }
}

/// One request/result owner in the existing window model. This uses the shared
/// latest-request runner; it has no input dispatch or private event queue.
pub(super) struct SearchWork<S: SearchSource> {
    worker: LatestWorker<Request<S>, Completion<S>>,
}

enum Request<S: SearchSource> {
    Query(S, Query),
    Selection(S, SearchOccurrence, i8),
}

pub(super) struct Completion<S: SearchSource> {
    pub source: super::entry_view::Retired<S>,
    pub publication: super::entry_view::Retired<S::Publication>,
}

impl<S: SearchSource> SearchWork<S> {
    pub(super) fn new() -> Self {
        let cache = std::cell::RefCell::new(SearchCache::<S>::new());
        Self {
            worker: LatestWorker::spawn_waking("Incremental search", move |permit, request| {
                let mut cache = cache.borrow_mut();
                let (source, publication) = match request {
                    Request::Query(source, query) => {
                        let publication = cache.query(&source, query, permit)?;
                        (source, publication)
                    }
                    Request::Selection(source, selected, direction) => {
                        let publication = cache.select(&source, selected, direction, permit)?;
                        (source, publication)
                    }
                };
                Ok(Completion {
                    source: super::entry_view::Retired::new(source),
                    publication: super::entry_view::Retired::new(publication),
                })
            }),
        }
    }
    pub(super) fn query(&mut self, source: S, query: Query) -> u64 {
        self.worker.request(Request::Query(source, query))
    }
    pub(super) fn select(&mut self, source: S, selected: SearchOccurrence, direction: i8) -> u64 {
        self.worker
            .request(Request::Selection(source, selected, direction))
    }
    pub(super) fn pending(&self) -> bool {
        self.worker.pending()
    }
    #[cfg(test)]
    pub(super) fn wait_finished(&self) {
        self.worker.wait_finished();
    }
    pub(super) fn cancel(&mut self) {
        self.worker.cancel();
    }
    pub(super) fn poll(&mut self) -> Option<Latest<Completion<S>>> {
        self.worker.poll()
    }
}
