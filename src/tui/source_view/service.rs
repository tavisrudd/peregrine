//! One interpretation's syntax worker and readiness, with independent window demand.
use super::*;
use std::sync::Mutex;

pub(super) struct OutlineWork {
    results: mpsc::Receiver<PreparedOutline>,
    start: Option<mpsc::Sender<PreparedOutline>>,
    job: Option<WorkerJob<()>>,
    ready: Option<Arc<PreparedOutline>>,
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
    complete: Option<HighlightResult>,
    theme: Option<SyntaxTheme>,
    results: mpsc::Receiver<HighlightResult>,
    disconnected: bool,
    outline: OutlineWork,
}
pub(super) struct SourceService {
    requests: mpsc::Sender<Request>,
    state: Mutex<ServiceState>,
}
/// A window's demand membership; dropping it cannot cancel another window.
pub(super) struct SourceDemand {
    service: Arc<SourceService>,
    id: u64,
}
impl SourceService {
    pub(super) fn start(
        setup: WorkerSetup,
        token: Arc<()>,
        outline: OutlineWork,
    ) -> io::Result<(SourceDemand, mpsc::Receiver<HighlightResult>)> {
        let (requests, input) = mpsc::channel();
        let (output, results) = mpsc::channel();
        let theme = setup.syntax_theme;
        let chunks = setup.total.div_ceil(CHUNK);
        spawn_highlight_worker(setup, input, output, token.clone())?;
        let service = Arc::new(Self {
            requests,
            state: Mutex::new(ServiceState {
                chunks,
                next_id: 0,
                updates: 0,
                epoch: 0,
                subscribers: HashMap::new(),
                ready: HashMap::new(),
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
                .filter(|d| d.syntax_theme == state.theme)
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
            syntax_theme: state.theme,
            context: crate::event_trace::current(),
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
            HighlightResult::Chunk { .. } if approximate => {}
            HighlightResult::Chunk { chunk, .. } => {
                let ready = match (state.ready.get(chunk), &result) {
                    (
                        Some(HighlightResult::Chunk {
                            rows: Ok(previous),
                            visible: previous_visible,
                            typed: previous_typed,
                            ..
                        }),
                        HighlightResult::Chunk {
                            rows: Ok(rows),
                            visible: Some(offsets),
                            ..
                        },
                    ) => {
                        let mut merged = previous.clone();
                        let merged_rows = Arc::make_mut(&mut merged);
                        merged_rows.resize(rows.len(), String::new());
                        for &offset in offsets {
                            if let (Some(to), Some(from)) =
                                (merged_rows.get_mut(offset), rows.get(offset))
                            {
                                *to = from.clone();
                            }
                        }
                        let mut ready = previous_visible.clone();
                        if let Some(ready) = &mut ready {
                            ready.extend(offsets);
                            ready.sort_unstable();
                            ready.dedup();
                        }
                        match &result {
                            HighlightResult::Chunk {
                                epoch,
                                chunk,
                                typed,
                                syntax_theme,
                                ..
                            } => HighlightResult::Chunk {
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
                                syntax_theme: *syntax_theme,
                                approximate: false,
                            },
                            _ => unreachable!(),
                        }
                    }
                    _ => result.clone(),
                };
                state.ready.insert(*chunk, ready);
            }
            HighlightResult::FullComplete(..) => state.complete = Some(result.clone()),
        }
        let delivered = match &result {
            HighlightResult::Chunk { chunk, .. } if !approximate => state.ready.get(chunk).unwrap(),
            _ => &result,
        };
        for subscriber in state.subscribers.values() {
            let Some(demand) = subscriber
                .demand
                .as_ref()
                .filter(|d| d.syntax_theme == state.theme)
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
            state.ready.retain(|chunk, _| {
                state.subscribers.values().any(|s| {
                    s.demand
                        .as_ref()
                        .is_some_and(|d| d.chunks.iter().any(|wanted| chunk.abs_diff(*wanted) < 8))
                })
            });
            if !Self::full_ready(state) {
                state.complete = None;
            }
        }
    }
}
impl SourceDemand {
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
        if state.theme != request.syntax_theme {
            state.theme = request.syntax_theme;
            state.epoch = state.epoch.wrapping_add(1);
            state.ready.clear();
            state.complete = None;
        }
        state.updates = state.updates.wrapping_add(1);
        let updated = state.updates;
        let subscriber = state.subscribers.get(&self.id).expect("live source demand");
        for ready in state.ready.values() {
            if let HighlightResult::Chunk { chunk, .. } = ready {
                if (request.full_pass
                    && matches!(ready, HighlightResult::Chunk { visible: None, .. }))
                    || request
                        .chunks
                        .iter()
                        .position(|wanted| wanted == chunk)
                        .is_some_and(|at| SourceService::covers(ready, &request, at))
                {
                    let _ = subscriber.result.send(ready.for_epoch(request.epoch));
                }
            }
        }
        if request.full_pass && SourceService::full_ready(&state) {
            if let Some(complete) = &state.complete {
                let _ = subscriber.result.send(complete.for_epoch(request.epoch));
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
            .send(self.service.request(&state))
            .map_err(|_| mpsc::SendError(()))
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
        let _ = self.service.requests.send(self.service.request(&state));
    }
    fn park_if_idle(&self, state: &mut ServiceState) {
        if state.subscribers.values().all(|s| s.demand.is_none()) {
            state.epoch = state.epoch.wrapping_add(1);
            state.ready.clear();
            state.complete = None;
        }
    }
    pub(super) fn poll(&self) {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        for _ in 0..MAX_RESULTS_PER_POLL {
            match state.results.try_recv() {
                Ok(result) => SourceService::ingest(&mut state, result),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    state.disconnected = true;
                    break;
                }
            }
        }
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
        let Some(send) = state.outline.start.take() else {
            return;
        };
        state.outline.job = Some(WorkerJob::spawn("Source outline", move |permit| {
            permit.check()?;
            let symbols = source_outline::parse(mode, &source);
            permit.check()?;
            let prepared = prepare_outline(symbols, total, mode);
            permit.check()?;
            let _ = send.send(prepared);
            Ok(())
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
    pub(super) fn wait(&self) {
        let mut state = self
            .service
            .state
            .lock()
            .expect("source service is not poisoned");
        match state.results.recv() {
            Ok(result) => SourceService::ingest(&mut state, result),
            Err(_) => state.disconnected = true,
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
        let _ = self.service.requests.send(self.service.request(&state));
    }
}
impl HighlightResult {
    fn identity(&self) -> (usize, Option<SyntaxTheme>) {
        match self {
            Self::Chunk {
                epoch,
                syntax_theme,
                ..
            } => (*epoch, *syntax_theme),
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
