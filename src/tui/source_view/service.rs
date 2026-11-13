//! One interpretation's syntax worker and readiness, with independent window demand.
use super::*;
use std::sync::Mutex;

#[cfg(test)]
thread_local! {
    pub(super) static OUTLINE_FAILURE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

pub(super) type SourcePublication = HighlightResult;

/// The source's outline job. For a source its view parses whole
/// (`whole_parse`) the same job makes the colour runs from that parse and
/// sends them to the syntax worker, so outline and colours share one parse.
pub(super) struct OutlineWork {
    results: crate::worker::UiReceiver<PreparedOutline>,
    start: Option<crate::worker::UiSender<PreparedOutline>>,
    job: Option<WorkerJob<()>>,
    ready: Option<Arc<PreparedOutline>>,
    failure: Option<Arc<str>>,
    published: bool,
    whole: Option<WholeParse>,
}

/// What the outline job needs to colour from its parse.
struct WholeParse {
    colour: &'static crate::ts_highlight::TreeSitterColour,
    line_starts: Option<Arc<Vec<usize>>>,
    worker: mpsc::Sender<WorkerInput>,
}
/// Created before submission so an unrun closure resolves the promise too.
struct ColourFallback {
    whole: Option<WholeParse>,
    sent: bool,
}
impl Drop for ColourFallback {
    fn drop(&mut self) {
        if !self.sent {
            if let Some(whole) = &self.whole {
                let _ = whole.worker.send(WorkerInput::Colours(None));
            }
        }
    }
}
impl OutlineWork {
    pub(super) fn new(
        results: crate::worker::UiReceiver<PreparedOutline>,
        start: Option<crate::worker::UiSender<PreparedOutline>>,
    ) -> Self {
        Self {
            results,
            start,
            job: None,
            ready: None,
            failure: None,
            published: false,
            whole: None,
        }
    }
    /// One outcome consumer for every outline producer. Failure is retained
    /// separately from the last complete publication; an empty success is
    /// still a new complete publication.
    fn adopt(&mut self, outline: PreparedOutline) {
        self.ready = Some(Arc::new(outline));
        self.failure = None;
        self.published = true;
    }
    fn collect_publication(&mut self) {
        if let Ok(outline) = self.results.try_recv() {
            self.adopt(outline);
        }
    }
    fn snapshot(&self) -> Option<Result<Arc<PreparedOutline>, Arc<str>>> {
        self.failure
            .clone()
            .map(Err)
            .or_else(|| self.ready.clone().map(Ok))
    }
    fn outcome(&mut self) -> Option<Result<Arc<PreparedOutline>, Arc<str>>> {
        // Settled subscribers borrow the retained result without probing a
        // channel. A replacement job explicitly reopens result collection.
        if self.job.is_none() && (self.ready.is_some() || self.failure.is_some()) {
            return self.snapshot();
        }
        self.collect_publication();
        if let Some(result) = self.job.as_ref().and_then(WorkerJob::poll) {
            self.job = None;
            // A publication can race the first receive, but precedes job completion.
            self.collect_publication();
            if !self.published {
                self.failure = Some(Arc::from(result.err().unwrap_or_else(|| {
                    "Source outline worker ended without an outline".to_owned()
                })));
            }
        }
        self.snapshot()
    }
}

struct Subscriber {
    epoch: usize,
    result: crate::worker::UiSender<HighlightResult>,
    demand: Option<Request>,
    updated: u64,
}
struct ServiceState {
    chunks: usize,
    next_id: u64,
    updates: u64,
    epoch: usize,
    subscribers: HashMap<u64, Subscriber>,
    ready: HashMap<usize, HighlightResult>,
    /// Approximate rows by chunk: never readiness, but replayed to a window
    /// that asks for the chunk when its exact rows do not cover the demand, so
    /// a second window need not wait for exact rows the first one drew
    /// without.
    provisional: HashMap<usize, HighlightResult>,
    complete: Option<HighlightResult>,
    theme: SyntaxColours,
    disconnected: bool,
    // Drop outline senders before cancelling the actor; no UI join is needed.
    outline: OutlineWork,
    _actor: Option<WorkerJob<()>>,
}
pub(super) struct SourceService {
    requests: mpsc::Sender<WorkerInput>,
    results: Mutex<crate::worker::UiReceiver<SourcePublication>>,
    state: Mutex<ServiceState>,
    publications: Arc<AtomicU64>,
    collected: AtomicU64,
}
/// A window's demand membership; dropping it cannot cancel another window.
pub(super) struct SourceDemand {
    service: Arc<SourceService>,
    id: u64,
}

/// Releasing a controlled publication also releases it on assertion failure.
#[cfg(test)]
pub(super) struct FixturePublicationGate(mpsc::Sender<()>);

#[cfg(test)]
impl Drop for FixturePublicationGate {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}
impl SourceService {
    /// Total progress for ordinary service admission, never the input wait.
    /// Reading a settled service avoids its mutex; consumption is window-owned.
    pub(in crate::tui) fn readiness(&self) -> (u64, u64) {
        (
            self.publications.load(Ordering::Acquire),
            self.collected.load(Ordering::Acquire),
        )
    }
    pub(super) fn start(
        setup: WorkerSetup,
        token: Arc<()>,
        mut outline: OutlineWork,
    ) -> io::Result<(SourceDemand, crate::worker::UiReceiver<HighlightResult>)> {
        let (requests, input) = mpsc::channel();
        let (output, results) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let theme = setup.syntax;
        let chunks = setup.total.div_ceil(CHUNK);
        outline.whole = whole_parse(&setup).map(|colour| WholeParse {
            colour,
            line_starts: setup.line_starts.clone(),
            worker: requests.clone(),
        });
        let publications = Arc::new(AtomicU64::new(0));
        let service = Arc::new(Self {
            requests,
            results: Mutex::new(results),
            publications,
            collected: AtomicU64::new(0),
            state: Mutex::new(ServiceState {
                chunks,
                next_id: 0,
                updates: 0,
                epoch: 0,
                subscribers: HashMap::new(),
                ready: HashMap::new(),
                provisional: HashMap::new(),
                complete: None,
                theme,
                disconnected: false,
                outline,
                _actor: None,
            }),
        });
        let actor = spawn_highlight_worker_recording(
            setup,
            input,
            output,
            token,
            service.publications.clone(),
            Arc::downgrade(&service),
        );
        service
            .state
            .lock()
            .expect("source service is not poisoned")
            ._actor = Some(actor);
        Ok(service.attach())
    }
    pub(super) fn attach(
        self: &Arc<Self>,
    ) -> (SourceDemand, crate::worker::UiReceiver<HighlightResult>) {
        let (result, receiver) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let mut state = self.state.lock().expect("source service is not poisoned");
        let id = state.next_id;
        state.next_id = state
            .next_id
            .checked_add(1)
            .expect("source window IDs exhausted");
        state.subscribers.insert(
            id,
            Subscriber {
                epoch: 0,
                result,
                demand: None,
                updated: 0,
            },
        );
        (
            SourceDemand {
                service: self.clone(),
                id,
            },
            receiver,
        )
    }
    fn request(&self, state: &ServiceState) -> Request {
        let mut chunks = Vec::new();
        let mut visible = Vec::<Vec<usize>>::new();
        let mut all_rows = false;
        let mut full_pass = false;
        let mut subscribers: Vec<_> = state.subscribers.values().collect();
        subscribers.sort_unstable_by_key(|s| std::cmp::Reverse(s.updated));
        for subscriber in subscribers {
            let Some(demand) = subscriber
                .demand
                .as_ref()
                .filter(|d| d.syntax == state.theme)
            else {
                continue;
            };
            full_pass |= demand.full_pass;
            all_rows |= demand.visible.is_none();
            for (at, &chunk) in demand.chunks.iter().enumerate() {
                if state
                    .ready
                    .get(&chunk)
                    .is_some_and(|ready| Self::covers(ready, demand, at))
                {
                    continue;
                }
                let slot = chunks
                    .iter()
                    .position(|&previous| previous == chunk)
                    .unwrap_or_else(|| {
                        chunks.push(chunk);
                        visible.push(Vec::new());
                        chunks.len() - 1
                    });
                if let Some(offsets) = demand.visible.as_ref().and_then(|rows| rows.get(at)) {
                    visible[slot].extend(offsets.iter().copied());
                }
            }
        }
        for rows in &mut visible {
            rows.sort_unstable();
            rows.dedup();
        }
        Request {
            epoch: state.epoch,
            chunks,
            visible: (!all_rows).then_some(visible),
            full_pass,
            syntax: state.theme,
            context: crate::event_trace::current(),
            notification: crate::wake::NotificationContext::capture()
                .for_worker(crate::wake::SOURCE_RESULTS),
        }
    }
    fn full_ready(state: &ServiceState) -> bool {
        state.ready.len() == state.chunks
            && state
                .ready
                .values()
                .all(|row| matches!(row, HighlightResult::Chunk { visible: None, .. }))
    }
    fn covers(result: &HighlightResult, demand: &Request, at: usize) -> bool {
        match result {
            HighlightResult::Chunk { visible: None, .. } => true,
            HighlightResult::Chunk {
                visible: Some(ready),
                ..
            } => demand
                .visible
                .as_ref()
                .and_then(|rows| rows.get(at))
                .is_some_and(|wanted| wanted.iter().all(|row| ready.contains(row))),
            HighlightResult::FullComplete(..) => false,
        }
    }
    /// `result`'s rows over `previous`'s, when `result` has only some rows
    /// of the chunk and `previous` has rows: the rows of both, ready where
    /// either is. None when `result` replaces `previous`.
    fn merge(previous: &HighlightResult, result: &HighlightResult) -> Option<HighlightResult> {
        let (
            HighlightResult::Chunk {
                rows: Ok(previous),
                visible: previous_visible,
                typed: previous_typed,
                ..
            },
            HighlightResult::Chunk {
                epoch,
                chunk,
                rows: Ok(rows),
                visible: Some(offsets),
                typed,
                syntax,
                approximate,
            },
        ) = (previous, result)
        else {
            return None;
        };
        let mut merged = previous.clone();
        let merged_rows = Arc::make_mut(&mut merged);
        merged_rows.resize(rows.len(), String::new());
        for &offset in offsets {
            if let (Some(to), Some(from)) = (merged_rows.get_mut(offset), rows.get(offset)) {
                *to = from.clone();
            }
        }
        let mut ready = previous_visible.clone();
        if let Some(ready) = &mut ready {
            ready.extend(offsets);
            ready.sort_unstable();
            ready.dedup();
        }
        Some(HighlightResult::Chunk {
            epoch: *epoch,
            chunk: *chunk,
            visible: ready,
            rows: Ok(merged),
            typed: (previous_typed.is_some() || typed.is_some()).then(|| {
                Arc::new(SyntaxChunk::merge_rows(
                    previous_typed.as_deref(),
                    typed.as_deref(),
                    offsets,
                    rows.len(),
                ))
            }),
            syntax: *syntax,
            approximate: *approximate,
        })
    }
    /// Merge before publication on the syntax actor. The state lock is held
    /// only to snapshot and install references; row copying stays off the UI.
    pub(super) fn prepare_publication(&self, result: HighlightResult) -> Option<HighlightResult> {
        let (epoch, theme) = result.identity();
        let previous = {
            let state = self.state.lock().expect("source service is not poisoned");
            if epoch != state.epoch || theme != state.theme {
                return None;
            }
            match &result {
                HighlightResult::Chunk {
                    chunk,
                    approximate: true,
                    ..
                } => state.provisional.get(chunk).cloned(),
                HighlightResult::Chunk { chunk, .. } => state.ready.get(chunk).cloned(),
                _ => None,
            }
        };
        let merged = previous
            .as_ref()
            .and_then(|old| Self::merge(old, &result))
            .unwrap_or(result);
        let mut state = self.state.lock().expect("source service is not poisoned");
        if epoch != state.epoch || theme != state.theme {
            return None;
        }
        let (old_ready, old_provisional) = match &merged {
            HighlightResult::Chunk {
                chunk,
                approximate: true,
                ..
            } => (None, state.provisional.insert(*chunk, merged.clone())),
            HighlightResult::Chunk { chunk, .. } => (
                state.ready.insert(*chunk, merged.clone()),
                state.provisional.remove(chunk),
            ),
            HighlightResult::FullComplete(..) => (state.complete.replace(merged.clone()), None),
        };
        drop(state);
        drop((old_ready, old_provisional));
        Some(merged)
    }
    fn ingest(state: &mut ServiceState, result: HighlightResult) {
        let (epoch, theme) = result.identity();
        if epoch != state.epoch || theme != state.theme {
            return;
        }
        // Approximate rows are never shared readiness: they go only to
        // windows still waiting for the chunk, and its exact rows follow.
        let approximate = matches!(
            result,
            HighlightResult::Chunk {
                approximate: true,
                ..
            }
        );
        let delivered = match &result {
            HighlightResult::Chunk { chunk, .. } if !approximate => {
                state.ready.get(chunk).unwrap_or(&result)
            }
            HighlightResult::Chunk { chunk, .. } => state.provisional.get(chunk).unwrap_or(&result),
            _ => &result,
        };
        for subscriber in state.subscribers.values() {
            let Some(demand) = subscriber
                .demand
                .as_ref()
                .filter(|d| d.syntax == state.theme)
            else {
                continue;
            };
            let eligible = match delivered {
                HighlightResult::Chunk { chunk, .. } if approximate => demand
                    .chunks
                    .iter()
                    .position(|wanted| wanted == chunk)
                    .is_some_and(|at| {
                        !state
                            .ready
                            .get(chunk)
                            .is_some_and(|ready| Self::covers(ready, demand, at))
                    }),
                HighlightResult::Chunk { chunk, visible, .. } => {
                    (demand.full_pass && visible.is_none())
                        || demand
                            .chunks
                            .iter()
                            .position(|wanted| wanted == chunk)
                            .is_some_and(|at| Self::covers(delivered, demand, at))
                }
                HighlightResult::FullComplete(..) => demand.full_pass,
            };
            if eligible {
                let _ = subscriber
                    .result
                    .publish(delivered.for_epoch(subscriber.epoch));
            }
        }
        if !state
            .subscribers
            .values()
            .any(|s| s.demand.as_ref().is_some_and(|d| d.full_pass))
        {
            let subscribers = &state.subscribers;
            let near = |chunk: &usize, _: &mut HighlightResult| {
                subscribers.values().any(|s| {
                    s.demand
                        .as_ref()
                        .is_some_and(|d| d.chunks.iter().any(|wanted| chunk.abs_diff(*wanted) < 8))
                })
            };
            state.ready.retain(near);
            state.provisional.retain(near);
            if !Self::full_ready(state) {
                state.complete = None;
            }
        }
    }

    /// Acknowledge only the record actually received, after its ingestion and
    /// subscriber delivery. Never copy a newer committed count on an empty
    /// observation: a producer can publish between that probe and this call.
    fn consume(
        &self,
        state: &mut ServiceState,
        receipt: Result<SourcePublication, mpsc::TryRecvError>,
    ) -> Result<(), mpsc::TryRecvError> {
        match receipt {
            Ok(publication) => {
                Self::ingest(state, publication);
                Ok(())
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                state.disconnected = true;
                Err(mpsc::TryRecvError::Disconnected)
            }
            Err(error) => Err(error),
        }
    }
}
impl SourceDemand {
    pub(super) fn publication_generation(&self) -> u64 {
        self.service.publications.load(Ordering::Acquire)
    }
    pub(super) fn service(&self) -> Arc<SourceService> {
        self.service.clone()
    }
    /// Fails when the worker has stopped; the request is dropped with it.
    pub(super) fn send(&self, request: Request) -> Result<(), mpsc::SendError<()>> {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        if state.theme != request.syntax {
            state.theme = request.syntax;
            state.epoch = state.epoch.wrapping_add(1);
            state.ready.clear();
            state.provisional.clear();
            state.complete = None;
        }
        state.updates = state.updates.wrapping_add(1);
        let updated = state.updates;
        let subscriber = state.subscribers.get(&self.id).expect("live source demand");
        for ready in state.ready.values() {
            if let HighlightResult::Chunk { chunk, .. } = ready {
                let requested = (request.full_pass
                    && matches!(ready, HighlightResult::Chunk { visible: None, .. }))
                    || request
                        .chunks
                        .iter()
                        .position(|wanted| wanted == chunk)
                        .is_some_and(|at| SourceService::covers(ready, &request, at));
                if requested
                    && subscriber
                        .result
                        .publish(ready.for_epoch(request.epoch))
                        .is_ok()
                {
                    self.service.publications.fetch_add(1, Ordering::Release);
                }
            }
        }
        for (chunk, provisional) in &state.provisional {
            let exact = request
                .chunks
                .iter()
                .position(|wanted| wanted == chunk)
                .map(|at| {
                    state
                        .ready
                        .get(chunk)
                        .is_some_and(|ready| SourceService::covers(ready, &request, at))
                });
            if exact == Some(false)
                && subscriber
                    .result
                    .publish(provisional.for_epoch(request.epoch))
                    .is_ok()
            {
                self.service.publications.fetch_add(1, Ordering::Release);
            }
        }
        if request.full_pass && SourceService::full_ready(&state) {
            if let Some(complete) = &state.complete {
                if subscriber
                    .result
                    .publish(complete.for_epoch(request.epoch))
                    .is_ok()
                {
                    self.service.publications.fetch_add(1, Ordering::Release);
                }
            }
        }
        let subscriber = state
            .subscribers
            .get_mut(&self.id)
            .expect("live source demand");
        subscriber.epoch = request.epoch;
        subscriber.updated = updated;
        subscriber.demand = Some(request);
        self.service
            .requests
            .send(WorkerInput::Demand(self.service.request(&state)))
            .map_err(|_| mpsc::SendError(()))
    }
    /// Revoke demand immediately; the retirement worker releases ready caches.
    pub(super) fn cancel_for_retirement(&self, epoch: usize) {
        self.revoke(epoch, true);
    }

    pub(super) fn suspend(&self, epoch: usize) {
        self.revoke(epoch, false);
    }

    fn revoke(&self, epoch: usize, retain_ready: bool) {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        if let Some(subscriber) = state.subscribers.get_mut(&self.id) {
            subscriber.epoch = epoch;
            subscriber.demand = None;
        }
        if !retain_ready {
            self.park_if_idle(&mut state);
        }
        let _ = self
            .service
            .requests
            .send(WorkerInput::Demand(self.service.request(&state)));
    }
    fn park_if_idle(&self, state: &mut ServiceState) {
        if state.subscribers.values().all(|s| s.demand.is_none()) {
            state.epoch = state.epoch.wrapping_add(1);
            state.ready.clear();
            state.provisional.clear();
            state.complete = None;
        }
    }
    /// Drain only a published generation. A bounded drain keeps the generation
    /// outstanding until an empty/disconnected observation; callers retain the
    /// returned backlog even if their own mailbox happened to be short.
    pub(super) fn poll(&self) -> bool {
        let (published, collected) = self.service.readiness();
        if published == collected {
            return false;
        }
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        for _ in 0..MAX_RESULTS_PER_POLL {
            let receipt = self.service.results.lock().unwrap().try_recv();
            match self.service.consume(&mut state, receipt) {
                Ok(()) => {}
                Err(mpsc::TryRecvError::Empty) => {
                    self.service.collected.store(published, Ordering::Release);
                    return false;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    state.disconnected = true;
                    self.service.collected.store(published, Ordering::Release);
                    return false;
                }
            }
        }
        true
    }
    pub(super) fn start_outline(
        &self,
        source: Arc<crate::resource::ResourceBytes>,
        mode: &'static MajorMode,
        total: usize,
    ) {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        let send = state.outline.start.take();
        let whole = state.outline.whole.take();
        if send.is_none() && whole.is_none() {
            return;
        }
        let publications = self.service.publications.clone();
        let fallback = ColourFallback { whole, sent: false };
        #[cfg(test)]
        let failure = OUTLINE_FAILURE.replace(0);
        state.outline.published = false;
        state.outline.job = Some(WorkerJob::spawn("Source outline", move |permit| {
            // Bind the guard before any fallible work, including test failures.
            let mut fallback = fallback;
            #[cfg(test)]
            match failure {
                1 => return Err("scripted outline error".to_owned()),
                2 => panic!("scripted outline panic"),
                _ => {}
            }

            permit.check()?;
            let Some(whole) = &fallback.whole else {
                let symbols = source_outline::parse(mode, &source)?;
                permit.check()?;
                let prepared = prepare_outline(symbols, total, mode);
                permit.check()?;
                if let Some(send) = send {
                    if send.publish(prepared).is_ok() {
                        publications.fetch_add(1, Ordering::Release);
                        crate::wake::result_ready();
                    }
                }
                return Ok(());
            };
            // One parse: the outline from its tree, then the colour runs.
            let starts = whole
                .line_starts
                .clone()
                .unwrap_or_else(|| Arc::new(crate::resource::line_starts(&source)));
            let mut outline = |symbols| {
                if let Some(send) = &send {
                    if send.publish(prepare_outline(symbols, total, mode)).is_ok() {
                        publications.fetch_add(1, Ordering::Release);
                        crate::wake::result_ready();
                    }
                }
            };
            highlight::parse_whole(
                whole.colour,
                mode,
                &source,
                &starts,
                send.is_some()
                    .then_some(&mut outline as &mut dyn FnMut(Vec<Symbol>)),
                &mut |runs| {
                    fallback.sent = true;
                    let _ = whole.worker.send(WorkerInput::Colours(runs.map(Arc::new)));
                },
                permit,
            )
        }));
    }
    pub(super) fn outline(&self) -> Option<Result<Arc<PreparedOutline>, Arc<str>>> {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        state.outline.outcome()
    }
    #[cfg(test)]
    pub(super) fn outline_started(&self) -> bool {
        self.service
            .state
            .lock()
            .expect("source service is not poisoned")
            .outline
            .start
            .is_none()
    }
    #[cfg(test)]
    pub(super) fn wait_outline_job_for_test(&self) {
        let mut state = self.service.state.lock().unwrap();
        state.outline.job.as_mut().unwrap().wait_ready();
    }
    #[cfg(test)]
    pub(super) fn wait_outline(&self) {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        if state.outline.ready.is_none() && state.outline.failure.is_none() {
            if let Ok(outline) = state.outline.results.recv() {
                state.outline.adopt(outline);
            }
        }
    }
    pub(super) fn disconnected(&self) -> bool {
        self.service
            .state
            .lock()
            .expect("source service is not poisoned")
            .disconnected
    }
    #[cfg(test)]
    pub(super) fn wait_fixture_idle(&self, enqueued: impl FnOnce()) {
        let (send, receipt) = mpsc::channel();
        self.service
            .requests
            .send(WorkerInput::FixtureFence(send))
            .unwrap();
        enqueued();
        receipt
            .recv()
            .expect("source fixture worker ended before its idle fence");
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        loop {
            let receipt = self.service.results.lock().unwrap().try_recv();
            if self.service.consume(&mut state, receipt).is_err() {
                break;
            }
        }
    }

    /// Hold one valid syntax result on the worker, independently of demand
    /// readiness, so the fixture regression can control a late publication.
    #[cfg(test)]
    pub(super) fn gate_fixture_publication(
        &self,
        result: HighlightResult,
    ) -> FixturePublicationGate {
        let output = self.service.state.lock().unwrap().subscribers[&self.id]
            .result
            .clone();
        let (entered, entry) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let publications = self.service.publications.clone();
        self.service
            .requests
            .send(WorkerInput::FixturePublication(Box::new(move || {
                let _ = entered.send(());
                if held.recv().is_ok() && output.send(result).is_ok() {
                    publications.fetch_add(1, Ordering::Release);
                    crate::wake::result_ready();
                }
            })))
            .unwrap();
        entry
            .recv()
            .expect("source fixture worker ended before publication gate");
        FixturePublicationGate(release)
    }

    #[cfg(test)]
    pub(super) fn hold_fixture_permit(&self) -> (bool, mpsc::Sender<()>, mpsc::Receiver<bool>) {
        let (entered, entry) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let (result, receipt) = mpsc::channel();
        self.service
            .requests
            .send(WorkerInput::FixturePublication(Box::new(move || {
                let permit = WorkerPermit::current();
                entered.send(permit.is_some()).unwrap();
                held.recv().unwrap();
                result
                    .send(permit.is_some_and(|permit| permit.cancelled()))
                    .unwrap();
            })))
            .unwrap();
        let managed = entry
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        (managed, release, receipt)
    }

    #[cfg(test)]
    pub(super) fn stop_fixture_worker(&self) {
        self.service
            .requests
            .send(WorkerInput::FixturePublication(Box::new(|| {
                panic!("scripted source worker failure");
            })))
            .unwrap();
    }

    #[cfg(test)]
    pub(super) fn wait(&self) {
        let receipt = self.service.results.lock().unwrap().recv();
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        match receipt {
            Ok(publication) => {
                let _ = self.service.consume(&mut state, Ok(publication));
            }
            Err(_) => {
                let _ = self
                    .service
                    .consume(&mut state, Err(mpsc::TryRecvError::Disconnected));
            }
        }
    }
}
impl Drop for SourceDemand {
    fn drop(&mut self) {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        state.subscribers.remove(&self.id);
        self.park_if_idle(&mut state);
        let _ = self
            .service
            .requests
            .send(WorkerInput::Demand(self.service.request(&state)));
    }
}
impl HighlightResult {
    fn identity(&self) -> (usize, SyntaxColours) {
        match self {
            Self::Chunk { epoch, syntax, .. } => (*epoch, *syntax),
            Self::FullComplete(_, theme, epoch) => (*epoch, *theme),
        }
    }
    fn for_epoch(&self, epoch: usize) -> Self {
        let mut result = self.clone();
        match &mut result {
            Self::Chunk { epoch: value, .. } | Self::FullComplete(_, _, value) => *value = epoch,
        }
        result
    }
}

#[cfg(test)]
mod tests;
