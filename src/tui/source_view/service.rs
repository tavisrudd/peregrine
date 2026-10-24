//! One interpretation's syntax worker and readiness, with independent window demand.
use super::*;
use std::sync::{atomic::AtomicBool, Mutex};

/// Receipt metadata stays on the existing worker channel, with no extra hop.
pub(super) struct SourcePublication {
    pub result: HighlightResult,
    pub notifying: bool,
}

/// Syntax has one publishing thread and one mutex-serialized consumer stream.
/// Outline and terminal publication are separate one-shot streams. Keeping
/// them independent prevents an early syntax receipt from hiding an unseen
/// outline commit. Receipts may precede their delayed commit stores.
#[derive(Default)]
pub(super) struct NotifyingProgress {
    syntax_committed: AtomicU64,
    syntax_received: AtomicU64,
    outline_committed: AtomicBool,
    outline_received: AtomicBool,
    terminal_committed: AtomicBool,
    terminal_received: AtomicBool,
}

impl NotifyingProgress {
    pub(super) fn commit_syntax(&self) {
        // The syntax publisher is the sole writer; no RMW is needed.
        let next = self
            .syntax_committed
            .load(Ordering::Relaxed)
            .wrapping_add(1);
        self.syntax_committed.store(next, Ordering::Release);
    }

    fn receive_syntax(&self) {
        // All actual syntax receipts are serialized by SourceService::state.
        let next = self.syntax_received.load(Ordering::Relaxed).wrapping_add(1);
        self.syntax_received.store(next, Ordering::Release);
    }

    pub(super) fn commit_terminal(&self) {
        self.terminal_committed.store(true, Ordering::Release);
    }

    fn ready(&self) -> bool {
        let committed = self.syntax_committed.load(Ordering::Acquire);
        let received = self.syntax_received.load(Ordering::Acquire);
        // An early receipt is at most one ahead in this single-producer
        // stream. Wrapping subtraction preserves that distinction at wrap.
        let pending = committed.wrapping_sub(received);
        (pending != 0 && pending < 1 << 63)
            || (self.outline_committed.load(Ordering::Acquire)
                && !self.outline_received.load(Ordering::Acquire))
            || (self.terminal_committed.load(Ordering::Acquire)
                && !self.terminal_received.load(Ordering::Acquire))
    }
}

/// The source's outline job. For a source its view parses whole
/// (`whole_parse`) the same job makes the colour runs from that parse and
/// sends them to the syntax worker, so outline and colours share one parse.
pub(super) struct OutlineWork {
    results: mpsc::Receiver<PreparedOutline>,
    start: Option<mpsc::Sender<PreparedOutline>>,
    job: Option<WorkerJob<()>>,
    ready: Option<Arc<PreparedOutline>>,
    whole: Option<WholeParse>,
}

/// What the outline job needs to colour from its parse.
struct WholeParse {
    colour: &'static crate::ts_highlight::TreeSitterColour,
    line_starts: Option<Arc<Vec<usize>>>,
    worker: mpsc::Sender<WorkerInput>,
}
impl OutlineWork {
    pub(super) fn new(
        results: mpsc::Receiver<PreparedOutline>,
        start: Option<mpsc::Sender<PreparedOutline>>,
    ) -> Self {
        Self {
            results,
            start,
            job: None,
            ready: None,
            whole: None,
        }
    }
}
struct Subscriber {
    epoch: usize,
    result: mpsc::Sender<HighlightResult>,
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
    /// Approximate rows of chunks with no exact rows yet, by chunk: never
    /// readiness, but replayed to a window that asks for the chunk later, so
    /// a second window need not wait for exact rows the first one drew
    /// without.
    provisional: HashMap<usize, HighlightResult>,
    complete: Option<HighlightResult>,
    theme: SyntaxColours,
    results: mpsc::Receiver<SourcePublication>,
    disconnected: bool,
    outline: OutlineWork,
}
pub(super) struct SourceService {
    requests: mpsc::Sender<WorkerInput>,
    state: Mutex<ServiceState>,
    publications: Arc<AtomicU64>,
    collected: AtomicU64,
    notifying: Arc<NotifyingProgress>,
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
    /// Authoritative post-arm wait predicate: quiet chunks and UI cache replay
    /// never enter these counters. Empty probes cannot acknowledge new data.
    pub(in crate::tui) fn notifying_results_ready(&self) -> bool {
        self.notifying.ready()
    }
    /// Non-consuming doorbell/readiness facts. Reading a settled service never
    /// acquires its mutex. Subscriber consumption remains window-owned.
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
    ) -> io::Result<(SourceDemand, mpsc::Receiver<HighlightResult>)> {
        let (requests, input) = mpsc::channel();
        let (output, results) = mpsc::channel();
        let theme = setup.syntax;
        let chunks = setup.total.div_ceil(CHUNK);
        outline.whole = whole_parse(&setup).map(|colour| WholeParse {
            colour,
            line_starts: setup.line_starts.clone(),
            worker: requests.clone(),
        });
        let publications = Arc::new(AtomicU64::new(0));
        let notifying = Arc::new(NotifyingProgress::default());
        spawn_highlight_worker_recording(
            setup,
            input,
            output,
            token.clone(),
            Some(publications.clone()),
            notifying.clone(),
        )?;
        let service = Arc::new(Self {
            requests,
            publications,
            collected: AtomicU64::new(0),
            notifying,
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
                results,
                disconnected: false,
                outline,
            }),
        });
        Ok(service.attach())
    }
    pub(super) fn attach(self: &Arc<Self>) -> (SourceDemand, mpsc::Receiver<HighlightResult>) {
        let (result, receiver) = mpsc::channel();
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
        match &result {
            HighlightResult::Chunk { chunk, .. } if approximate => {
                if !state.ready.contains_key(chunk) {
                    // Rows of a partial approximation join the chunk's
                    // earlier approximate rows.
                    let merged = state
                        .provisional
                        .get(chunk)
                        .and_then(|previous| Self::merge(previous, &result))
                        .unwrap_or_else(|| result.clone());
                    state.provisional.insert(*chunk, merged);
                }
            }
            HighlightResult::Chunk { chunk, .. } => {
                state.provisional.remove(chunk);
                let ready = state
                    .ready
                    .get(chunk)
                    .and_then(|previous| Self::merge(previous, &result))
                    .unwrap_or_else(|| result.clone());
                state.ready.insert(*chunk, ready);
            }
            HighlightResult::FullComplete(..) => state.complete = Some(result.clone()),
        }
        let delivered = match &result {
            HighlightResult::Chunk { chunk, .. } if !approximate => state.ready.get(chunk).unwrap(),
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
                    .send(delivered.for_epoch(subscriber.epoch));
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
                Self::ingest(state, publication.result);
                if publication.notifying {
                    self.notifying.receive_syntax();
                }
                Ok(())
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                state.disconnected = true;
                self.notifying
                    .terminal_received
                    .store(true, Ordering::Release);
                Err(mpsc::TryRecvError::Disconnected)
            }
            Err(error) => Err(error),
        }
    }
}
impl SourceDemand {
    pub(super) fn notifying_results_ready(&self) -> bool {
        self.service.notifying_results_ready()
    }
    /// One acquire load admits publication work for each subscriber. A view
    /// retains its own observed value, so another view cannot consume its hint.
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
                        .send(ready.for_epoch(request.epoch))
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
                    .send(provisional.for_epoch(request.epoch))
                    .is_ok()
            {
                self.service.publications.fetch_add(1, Ordering::Release);
            }
        }
        if request.full_pass && SourceService::full_ready(&state) {
            if let Some(complete) = &state.complete {
                if subscriber
                    .result
                    .send(complete.for_epoch(request.epoch))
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
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        if let Some(subscriber) = state.subscribers.get_mut(&self.id) {
            subscriber.epoch = epoch;
            subscriber.demand = None;
        }
        let _ = self
            .service
            .requests
            .send(WorkerInput::Demand(self.service.request(&state)));
    }

    pub(super) fn suspend(&self, epoch: usize) {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        if let Some(subscriber) = state.subscribers.get_mut(&self.id) {
            subscriber.epoch = epoch;
            subscriber.demand = None;
        }
        self.park_if_idle(&mut state);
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
            let receipt = state.results.try_recv();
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
        let notifying = self.service.notifying.clone();
        state.outline.job = Some(WorkerJob::spawn("Source outline", move |permit| {
            permit.check()?;
            let Some(whole) = whole else {
                let symbols = source_outline::parse(mode, &source);
                permit.check()?;
                let prepared = prepare_outline(symbols, total, mode);
                permit.check()?;
                if let Some(send) = send {
                    if send.send(prepared).is_ok() {
                        publications.fetch_add(1, Ordering::Release);
                        notifying.outline_committed.store(true, Ordering::Release);
                        crate::wake::result_ready();
                    }
                }
                return Ok(());
            };
            // One parse: the outline from its tree, then the colour runs.
            let starts = whole
                .line_starts
                .unwrap_or_else(|| Arc::new(crate::resource::line_starts(&source)));
            let mut outline = |symbols| {
                if let Some(send) = &send {
                    if send.send(prepare_outline(symbols, total, mode)).is_ok() {
                        publications.fetch_add(1, Ordering::Release);
                        notifying.outline_committed.store(true, Ordering::Release);
                        crate::wake::result_ready();
                    }
                }
            };
            let mut sent = false;
            let result = highlight::parse_whole(
                whole.colour,
                mode,
                &source,
                &starts,
                send.is_some()
                    .then_some(&mut outline as &mut dyn FnMut(Vec<Symbol>)),
                &mut |runs| {
                    sent = true;
                    let _ = whole.worker.send(WorkerInput::Colours(runs.map(Arc::new)));
                },
                permit,
            );
            if !sent && !permit.cancelled() {
                // Late: the worker colours from window parses instead.
                let _ = whole.worker.send(WorkerInput::Colours(None));
            }
            result
        }));
    }
    pub(super) fn outline(&self) -> Option<Arc<PreparedOutline>> {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        if let Ok(outline) = state.outline.results.try_recv() {
            state.outline.ready = Some(Arc::new(outline));
            self.service
                .notifying
                .outline_received
                .store(true, Ordering::Release);
        }
        state.outline.ready.clone()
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
    pub(super) fn wait_outline(&self) {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        if state.outline.ready.is_none() {
            if let Ok(outline) = state.outline.results.recv() {
                state.outline.ready = Some(Arc::new(outline));
                self.service
                    .notifying
                    .outline_received
                    .store(true, Ordering::Release);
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
            let receipt = state.results.try_recv();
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
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        match state.results.recv() {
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
mod tests {
    use super::*;

    fn fixture() -> (
        Arc<SourceService>,
        mpsc::Sender<SourcePublication>,
        mpsc::Sender<PreparedOutline>,
    ) {
        let (requests, _) = mpsc::channel();
        let (output, results) = mpsc::channel();
        let (outline, outline_results) = mpsc::channel();
        let service = Arc::new(SourceService {
            requests,
            publications: Arc::new(AtomicU64::new(0)),
            collected: AtomicU64::new(0),
            notifying: Arc::new(NotifyingProgress::default()),
            state: Mutex::new(ServiceState {
                chunks: 1,
                next_id: 0,
                updates: 0,
                epoch: 0,
                subscribers: HashMap::new(),
                ready: HashMap::new(),
                provisional: HashMap::new(),
                complete: None,
                theme: faces::syntax_colours(),
                results,
                disconnected: false,
                outline: OutlineWork::new(outline_results, None),
            }),
        });
        (service, output, outline)
    }

    fn publication(notifying: bool) -> SourcePublication {
        SourcePublication {
            result: HighlightResult::Chunk {
                epoch: 0,
                chunk: 0,
                visible: None,
                rows: Ok(Arc::new(vec!["fn sample() {}".into()])),
                typed: None,
                syntax: faces::syntax_colours(),
                approximate: false,
            },
            notifying,
        }
    }

    #[test]
    fn quiet_chunks_do_not_arm_the_notifying_wait_and_receipts_can_precede_commit() {
        let (service, output, _) = fixture();
        let (demand, _inbox) = service.attach();
        output.send(publication(false)).unwrap();
        service.publications.fetch_add(1, Ordering::Release);
        assert!(!service.notifying_results_ready());
        demand.poll();
        assert!(!service.notifying_results_ready());

        // The UI receives and ingests the notifying record before its sender
        // resumes to commit. A later commit cannot manufacture another receipt.
        output.send(publication(true)).unwrap();
        service.publications.fetch_add(1, Ordering::Release);
        demand.poll();
        assert!(!service.notifying_results_ready());
        service.notifying.commit_syntax();
        assert!(!service.notifying_results_ready());

        // Capture an empty probe, then publish before processing that receipt.
        // Acknowledging the latest commit here would erase an unseen result.
        {
            let mut state = service.state.lock().unwrap();
            let empty = state.results.try_recv();
            assert!(matches!(empty, Err(mpsc::TryRecvError::Empty)));
            output.send(publication(true)).unwrap();
            service.publications.fetch_add(1, Ordering::Release);
            service.notifying.commit_syntax();
            assert!(service.notifying_results_ready());
            assert_eq!(
                service.consume(&mut state, empty),
                Err(mpsc::TryRecvError::Empty)
            );
            assert!(service.notifying_results_ready());
        }
        demand.poll();
        assert!(!service.notifying_results_ready());

        // The public wait predicate neither consumes progress nor needs the
        // service mutex, including when no result is pending.
        let _locked = service.state.lock().unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!service.notifying_results_ready());
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn outline_and_terminal_progress_cannot_be_masked_by_an_early_syntax_receipt() {
        let (service, output, outline) = fixture();
        let (demand, _inbox) = service.attach();
        output.send(publication(true)).unwrap();
        service.publications.fetch_add(1, Ordering::Release);
        demand.poll();
        // Syntax has been received but its commit is still delayed.
        assert!(!service.notifying_results_ready());
        outline
            .send(PreparedOutline {
                symbols: Arc::new(Vec::new()),
                parents: Arc::new(Vec::new()),
                at_line: Arc::new(vec![usize::MAX; 2]),
            })
            .unwrap();
        service.publications.fetch_add(1, Ordering::Release);
        service
            .notifying
            .outline_committed
            .store(true, Ordering::Release);
        assert!(service.notifying_results_ready());
        assert!(demand.outline().is_some());
        assert!(!service.notifying_results_ready());
        service.notifying.commit_syntax();
        assert!(!service.notifying_results_ready());

        drop(output);
        service.publications.fetch_add(1, Ordering::Release);
        service.notifying.commit_terminal();
        assert!(service.notifying_results_ready());
        demand.poll();
        assert!(!service.notifying_results_ready());
        assert!(demand.disconnected());

        // A disconnect observed before its delayed terminal store is equally
        // settled once that store arrives.
        let (service, output, _) = fixture();
        let (demand, _inbox) = service.attach();
        drop(output);
        service.publications.fetch_add(1, Ordering::Release);
        demand.poll();
        service.notifying.commit_terminal();
        assert!(!service.notifying_results_ready());
    }
}
