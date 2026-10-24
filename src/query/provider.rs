//! Org-owned native query preparation. Evaluation never owns a viewer facade.
use super::*;
use crate::document::Escapes;
use crate::mode::runtime::{self, Provider};
use crate::resource::ResourceData;
use std::sync::Mutex;

const INTERVAL: Duration = Duration::from_secs(2);

fn notify_mode_result() {
    crate::wake::result_ready_for(crate::wake::MODE_RESULTS);
}

pub(crate) struct Preparation;
impl runtime::Preparation for Preparation {
    fn create(
        &self,
        mode: &'static crate::mode::MajorMode,
        path: &Path,
        context: runtime::Context,
    ) -> Box<dyn Provider> {
        let mut queries = Queries::new(mode, context);
        queries.path = path.to_owned();
        Box::new(queries)
    }
}
struct Cache {
    ticket: runtime::Ticket,
    host: Arc<Source>,
    escapes: Escapes,
    dependencies: Arc<dependencies::Fingerprint>,
    due: std::time::Instant,
    active: bool,
    force_next: bool,
}
struct PendingJob {
    ticket: runtime::Ticket,
    work: crate::worker::WorkerJob<Option<(Arc<Cache>, Projection<'static>)>>,
}
#[derive(Default)]
struct Refresh {
    job: Option<PendingJob>,
    waiting: Option<runtime::Ticket>,
    pending: Option<Arc<Cache>>,
    due: Option<std::time::Instant>,
    parked: Option<Arc<Cache>>,
    seen: Option<runtime::Ticket>,
}
struct Queries {
    context: runtime::Context,
    notify: fn(),
    mode: &'static crate::mode::MajorMode,
    // Initial worker admission only touches cache; expensive evaluation never
    // holds either lock. Refresh is coordinated solely by nonblocking UI calls.
    cache: Mutex<Option<Arc<Cache>>>,
    refresh: Mutex<Refresh>,
    acknowledged: std::sync::atomic::AtomicU64,
    active: std::sync::atomic::AtomicBool,
    enabled: std::sync::atomic::AtomicU64,
    park_pending: std::sync::atomic::AtomicBool,
    resume_pending: std::sync::atomic::AtomicBool,
    retire_pending: std::sync::atomic::AtomicU64,
    path: PathBuf,
    input: Mutex<Option<Arc<ResourceData>>>,
    initial_pending: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    completion_gates: Mutex<std::collections::VecDeque<CompletionGate>>,
    // Latest request proved to have no query work, plus one; zero is unknown.
    // Changing the request invalidates this fact without touching Refresh.
    empty_sequence: std::sync::atomic::AtomicU64,
}

#[cfg(test)]
struct CompletionGate {
    tag: &'static str,
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

impl Queries {
    fn new(mode: &'static crate::mode::MajorMode, context: runtime::Context) -> Self {
        Self {
            mode,
            context,
            notify: notify_mode_result,
            cache: Mutex::new(None),
            refresh: Mutex::new(Refresh::default()),
            acknowledged: std::sync::atomic::AtomicU64::new(0),
            active: std::sync::atomic::AtomicBool::new(true),
            enabled: std::sync::atomic::AtomicU64::new(0),
            park_pending: std::sync::atomic::AtomicBool::new(false),
            resume_pending: std::sync::atomic::AtomicBool::new(false),
            retire_pending: std::sync::atomic::AtomicU64::new(0),
            path: PathBuf::new(),
            input: Mutex::new(None),
            initial_pending: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            completion_gates: Mutex::new(std::collections::VecDeque::new()),
            empty_sequence: std::sync::atomic::AtomicU64::new(1),
        }
    }

    #[cfg(test)]
    fn arm_completion_gate_for_test(
        &self,
        label: &'static str,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        self.completion_gates
            .lock()
            .unwrap()
            .push_back(CompletionGate {
                tag: label,
                entered,
                release,
            });
    }

    #[cfg(test)]
    fn take_completion_gate_for_test(&self, label: &'static str) -> Option<CompletionGate> {
        let mut gates = self.completion_gates.lock().unwrap();
        let index = gates.iter().position(|gate| gate.tag == label)?;
        gates.remove(index)
    }
    fn retire(&self, ticket: runtime::Ticket) {
        if !self.context.current(ticket) {
            return;
        }
        self.retire_pending
            .fetch_max(ticket.sequence(), std::sync::atomic::Ordering::AcqRel);
        self.retire_if_needed();
    }
    fn retire_if_needed(&self) {
        use std::sync::atomic::Ordering;
        let sequence = self.retire_pending.load(Ordering::Acquire);
        if sequence == 0 {
            return;
        }
        let Ok(cache) = self.cache.try_lock() else {
            return;
        };
        let Ok(mut state) = self.refresh.try_lock() else {
            return;
        };
        if sequence == self.context.latest_sequence() {
            self.initial_pending.store(false, Ordering::Release);
            if let Ok(mut input) = self.input.try_lock() {
                input.take();
            }
            state.job = None;
            state.pending = None;
            state.waiting = None;
            state.parked = None;
            state.due = None;
            self.empty_sequence
                .store(sequence.wrapping_add(1), Ordering::Release);
        }
        drop(cache);
        let _ =
            self.retire_pending
                .compare_exchange(sequence, 0, Ordering::AcqRel, Ordering::Acquire);
    }
    fn enabled(&self) -> bool {
        let sequence = self.enabled.load(std::sync::atomic::Ordering::Acquire);
        sequence != 0 && sequence == self.context.latest_sequence()
    }
    fn admit_cache(
        &self,
        ticket: runtime::Ticket,
        index: QueryIndex,
        host: Arc<Source>,
        escapes: Escapes,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let next = if index.sources.is_empty() {
            None
        } else {
            Some(Arc::new(Cache {
                ticket,
                host,
                escapes,
                dependencies: Arc::new(dependencies::Fingerprint::from_index(index, permit)?),
                due: std::time::Instant::now() + INTERVAL,
                active: true,
                force_next: false,
            }))
        };
        let mut cache = self.cache.lock().map_err(|_| "Query cache poisoned")?;
        if !self.context.current(ticket) {
            return Err("Query preparation superseded".into());
        }
        self.initial_pending
            .store(false, std::sync::atomic::Ordering::Release);
        let previous_input = self
            .input
            .lock()
            .map_err(|_| "Query input poisoned")?
            .take();
        drop(previous_input);
        self.enabled.store(
            if next.is_some() { ticket.sequence() } else { 0 },
            std::sync::atomic::Ordering::Release,
        );
        let previous = std::mem::replace(&mut *cache, next);
        drop(cache);
        drop(previous);
        Ok(())
    }
    fn park(&self, cache: Option<Arc<Cache>>, state: &mut Refresh) {
        let latest = state
            .job
            .as_ref()
            .map(|job| job.ticket)
            .or(state.waiting)
            .or_else(|| cache.as_ref().map(|cache| cache.ticket));
        let absent = cache.is_none();
        state.parked =
            if self.enabled() && latest.is_some_and(|ticket| self.context.latest_request(ticket)) {
                cache
            } else {
                None
            };
        if absent && self.input.try_lock().is_ok_and(|input| input.is_some()) {
            self.initial_pending
                .store(true, std::sync::atomic::Ordering::Release);
        }
        state.job = None;
        state.pending = None;
        state.waiting = None;
        state.due = None;
    }
    fn start_initial(&self, cached: &mut Option<Arc<Cache>>, state: &mut Refresh) {
        let Some(resource) = self.input.try_lock().ok().and_then(|input| input.clone()) else {
            return;
        };
        let ticket = self.context.request();
        self.enabled
            .store(ticket.sequence(), std::sync::atomic::Ordering::Release);
        let context = self.context.clone();
        let notify = self.notify;
        let mode = self.mode;
        let path = self.path.clone();
        *cached = Some(Arc::new(Cache {
            ticket,
            host: Arc::new(Source {
                path: path.clone(),
                resource: resource.clone(),
            }),
            escapes: Escapes::Dropped,
            dependencies: Arc::new(dependencies::Fingerprint::default()),
            due: std::time::Instant::now() + INTERVAL,
            active: true,
            force_next: true,
        }));
        #[cfg(test)]
        let completion_gate = self.take_completion_gate_for_test("Query interpretation adoption");
        let work = crate::worker::WorkerJob::spawn_waking_with(
            "Query interpretation adoption",
            notify,
            move |permit| {
                let result = (|| {
                    permit.check()?;
                    let path = if resource.producer.is_some() {
                        path
                    } else {
                        path.canonicalize().map_err(|error| error.to_string())?
                    };
                    let host = Arc::new(Source { path, resource });
                    let projection =
                        mode.prepare_with(source_text(&host), Some(&host.path), Escapes::Dropped);
                    let (projection, index) = evaluate(permit, mode, projection, host.clone())?;
                    if let Some(error) = index.errors.first() {
                        return Err(error.clone());
                    }
                    permit.check()?;
                    if !context.current(ticket) {
                        return Err("Query adoption superseded".into());
                    }
                    let active = !index.sources.is_empty();
                    let cache = Arc::new(Cache {
                        ticket,
                        host,
                        escapes: Escapes::Dropped,
                        dependencies: Arc::new(dependencies::Fingerprint::from_index(
                            index, permit,
                        )?),
                        due: std::time::Instant::now() + INTERVAL,
                        active,
                        force_next: false,
                    });
                    Ok(Some((cache, projection)))
                })();
                #[cfg(test)]
                if let Some(gate) = completion_gate {
                    gate.entered
                        .send(())
                        .expect("completion gate receiver dropped");
                    gate.release.recv().expect("completion gate disconnected");
                }
                result
            },
        );
        state.job = Some(PendingJob { ticket, work });
    }
    fn live(&self, cache: &Cache, state: &Refresh) -> bool {
        self.context.current(cache.ticket)
            || state
                .job
                .as_ref()
                .is_some_and(|job| self.context.current(job.ticket))
            || state
                .waiting
                .is_some_and(|ticket| self.context.current(ticket))
    }
    fn start(&self, cache: Arc<Cache>, state: &mut Refresh, force: bool) {
        // Eligibility/locks have already succeeded. Only accepted requests
        // supersede queued content, and this exact ticket travels with the job.
        let ticket = self.context.request();
        self.enabled
            .store(ticket.sequence(), std::sync::atomic::Ordering::Release);
        state.job = None;
        state.waiting = None;
        state.pending = None;
        state.due = None;
        let mode = self.mode;
        let context = self.context.clone();
        let notify = self.notify;
        #[cfg(test)]
        let completion_gate = self.take_completion_gate_for_test("Query dependency update");
        let work = crate::worker::WorkerJob::spawn_waking_with(
            "Query dependency update",
            notify,
            move |permit| {
                let result = (|| {
                    permit.check()?;
                    if !force && !cache.force_next && !cache.dependencies.changed(permit)? {
                        return Ok(None);
                    }
                    let host = cache.host.clone();
                    let projection =
                        mode.prepare_with(source_text(&host), Some(&host.path), cache.escapes);
                    let (projection, index) = evaluate(permit, mode, projection, host.clone())?;
                    if let Some(error) = index.errors.first() {
                        return Err(error.clone());
                    }
                    permit.check()?;
                    if !context.current(ticket) {
                        return Err("Query update superseded".into());
                    }
                    let active = !index.sources.is_empty();
                    Ok(Some(Arc::new(Cache {
                        ticket,
                        host,
                        escapes: cache.escapes,
                        dependencies: Arc::new(dependencies::Fingerprint::from_index(
                            index, permit,
                        )?),
                        due: std::time::Instant::now() + INTERVAL,
                        active,
                        force_next: false,
                    }))
                    .map(|next| (next, projection)))
                })();
                // Projection stays with the worker result, never with a facade.
                #[cfg(test)]
                if let Some(gate) = completion_gate {
                    gate.entered
                        .send(())
                        .expect("completion gate receiver dropped");
                    gate.release.recv().expect("completion gate disconnected");
                }
                result
            },
        );
        state.job = Some(PendingJob { ticket, work });
    }
}
impl Provider for Queries {
    fn initialize(&self, resource: Arc<ResourceData>) {
        // Already-prepared independent buffers need their own feature state.
        // Small definite no-query input stays on the idle zero-work path.
        let needs_worker = resource
            .text()
            .is_ok_and(|text| text.len() > 65536 || has_queries(text));
        if let Ok(mut input) = self.input.try_lock() {
            if needs_worker {
                self.empty_sequence
                    .store(0, std::sync::atomic::Ordering::Release);
            }
            *input = needs_worker.then_some(resource);
            self.initial_pending
                .store(needs_worker, std::sync::atomic::Ordering::Release);
        }
    }
    fn prepare_immediate<'a>(
        &self,
        source: &'a str,
        _resource: &Arc<ResourceData>,
        path: &Path,
        escapes: Escapes,
        ticket: runtime::Ticket,
    ) -> Option<Result<runtime::PreparedProjection<'a>, String>> {
        // UI entry points only inspect a bounded small input. Large resources
        // use cancellable preparation even when they contain no native query.
        if source.len() > 64 * 1024 && WorkerPermit::current().is_none() {
            return None;
        }
        (!has_queries(source)).then(|| {
            self.retire(ticket);
            Ok(self.mode.prepare_with(source, Some(path), escapes).into())
        })
    }
    fn prepare<'a>(
        &self,
        source: &'a str,
        resource: &Arc<ResourceData>,
        path: &Path,
        escapes: Escapes,
        ticket: runtime::Ticket,
        permit: &WorkerPermit,
    ) -> Result<runtime::PreparedProjection<'a>, String> {
        if !has_queries(source) {
            self.retire(ticket);
            return Ok(self.mode.prepare_with(source, Some(path), escapes).into());
        }
        permit.check()?;
        let path = resource
            .origin
            .as_ref()
            .map_or(path, |origin| origin.path.as_path());
        let path = if resource.producer.is_some()
            || resource.authority.is_some()
            || crate::paths::is_stdin_buffer(path)
        {
            path.to_owned()
        } else {
            path.canonicalize()
                .map_err(|error| format!("{}: {error}", path.display()))?
        };
        let host = Arc::new(Source {
            path: path.clone(),
            resource: resource.clone(),
        });
        let projection = self.mode.prepare_with(source, Some(&path), escapes);
        let (projection, cache) = evaluate(permit, self.mode, projection, host.clone())?;
        permit.check()?;
        let diagnostics = cache.errors.clone().into();
        self.admit_cache(ticket, cache, host, escapes, permit)?;
        Ok(runtime::PreparedProjection {
            projection,
            diagnostics,
        })
    }
    fn poll(&self) -> Option<runtime::Effect> {
        use std::sync::atomic::Ordering;
        self.retire_if_needed();
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        if !self.enabled() && !self.initial_pending.load(Ordering::Acquire) {
            return None;
        }
        let mut cached = self.cache.try_lock().ok()?;
        let mut state = self.refresh.try_lock().ok()?;
        if self.park_pending.swap(false, Ordering::AcqRel) {
            self.park(cached.clone(), &mut state);
        }
        if self.resume_pending.swap(false, Ordering::AcqRel) {
            if let Some(cache) = state.parked.take() {
                self.start(cache, &mut state, true);
            }
        }
        if self.initial_pending.swap(false, Ordering::AcqRel) && state.job.is_none() {
            self.start_initial(&mut cached, &mut state);
        }
        let cache = cached.as_ref().cloned();
        if let Some(ticket) = state.waiting {
            if !self.context.current(ticket) {
                state.waiting = None;
                state.pending = None;
            } else if self.acknowledged.load(Ordering::Acquire) == ticket.sequence() {
                if let Some(next) = state.pending.take() {
                    self.enabled.store(
                        if next.active { ticket.sequence() } else { 0 },
                        Ordering::Release,
                    );
                    if !next.active {
                        self.empty_sequence
                            .store(ticket.sequence().wrapping_add(1), Ordering::Release);
                    }
                    *cached = Some(next);
                } else if let Some(cache) = &cache {
                    *cached = Some(Arc::new(Cache {
                        ticket,
                        host: cache.host.clone(),
                        escapes: cache.escapes,
                        dependencies: cache.dependencies.clone(),
                        due: std::time::Instant::now() + INTERVAL,
                        active: cache.active,
                        force_next: cache.force_next,
                    }));
                }
                if let Ok(mut input) = self.input.try_lock() {
                    input.take();
                }
                state.waiting = None;
                state.seen = Some(ticket);
                state.due = Some(std::time::Instant::now() + INTERVAL);
            } else {
                return None;
            }
        }
        if let Some(job) = state.job.as_ref() {
            if !self.context.current(job.ticket) {
                state.job = None;
            } else {
                let result = job.work.poll()?;
                let ticket = job.ticket;
                state.job = None;
                match result {
                    Ok(None) => {
                        let cache = cache.as_ref()?;
                        *cached = Some(Arc::new(Cache {
                            ticket,
                            host: cache.host.clone(),
                            escapes: cache.escapes,
                            dependencies: cache.dependencies.clone(),
                            due: std::time::Instant::now() + INTERVAL,
                            active: cache.active,
                            force_next: cache.force_next,
                        }));
                        state.seen = Some(ticket);
                        state.due = Some(std::time::Instant::now() + INTERVAL);
                    }
                    Ok(Some((next, projection))) => {
                        state.pending = Some(next.clone());
                        state.waiting = Some(ticket);
                        return Some(runtime::Effect {
                            generation: ticket,
                            result: Ok(Arc::new(runtime::Content {
                                resource: next.host.resource.clone(),
                                projection,
                                diagnostics: Default::default(),
                            })),
                        });
                    }
                    Err(error) => {
                        state.waiting = Some(ticket);
                        return Some(runtime::Effect {
                            generation: ticket,
                            result: Err(Arc::from(error)),
                        });
                    }
                }
            }
        }
        let cache = cached.as_ref()?;
        if !self.context.current(cache.ticket) {
            return None;
        }
        if state.seen != Some(cache.ticket) {
            state.seen = Some(cache.ticket);
            state.due = Some(cache.due);
        }
        if state
            .due
            .is_some_and(|due| due <= std::time::Instant::now())
        {
            self.start(cache.clone(), &mut state, false);
        }
        None
    }
    fn result_readiness(&self) -> Option<bool> {
        use std::sync::atomic::Ordering;
        let empty = self.empty_sequence.load(Ordering::Acquire);
        // C907 owns publish-before-wake for active query jobs. Until that
        // contract lands, expose only a proved no-query generation here.
        (empty != 0
            && empty == self.context.latest_sequence().wrapping_add(1)
            && !self.initial_pending.load(Ordering::Acquire)
            && self.retire_pending.load(Ordering::Acquire) == 0)
            .then_some(false)
    }
    fn due(&self) -> Option<std::time::Instant> {
        use std::sync::atomic::Ordering;
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        if self.initial_pending.load(Ordering::Acquire) {
            return Some(std::time::Instant::now());
        }
        if !self.enabled() {
            return None;
        }
        let cache = self.cache.try_lock().ok()?;
        let state = self.refresh.try_lock().ok()?;
        if self.resume_pending.load(Ordering::Acquire) {
            return Some(std::time::Instant::now());
        }
        if state.waiting.is_some() || state.job.is_some() {
            return None;
        }
        let cache = cache.as_ref()?;
        if !self.context.current(cache.ticket) {
            return None;
        }
        Some(if state.seen == Some(cache.ticket) {
            state.due?
        } else {
            cache.due
        })
    }
    fn supports_update(&self) -> bool {
        self.enabled()
    }
    fn request_update(&self) -> runtime::RequestUpdate {
        use std::sync::atomic::Ordering;
        if !self.active.load(Ordering::Acquire) || !self.enabled() {
            return runtime::RequestUpdate::Inactive;
        }
        let Ok(cache) = self.cache.try_lock() else {
            return runtime::RequestUpdate::Busy;
        };
        let Ok(mut state) = self.refresh.try_lock() else {
            return runtime::RequestUpdate::Busy;
        };
        let Some(cache) = cache.as_ref().filter(|cache| self.live(cache, &state)) else {
            return runtime::RequestUpdate::Inactive;
        };
        self.start(cache.clone(), &mut state, true);
        runtime::RequestUpdate::Queued
    }
    fn acknowledge(&self, ticket: runtime::Ticket) {
        self.acknowledged
            .fetch_max(ticket.sequence(), std::sync::atomic::Ordering::AcqRel);
        self.context.wake();
    }
    fn suspend(&self) {
        use std::sync::atomic::Ordering;
        self.active.store(false, Ordering::Release);
        self.park_pending.store(true, Ordering::Release);
        // Workers never lock refresh state. If another nonblocking caller has
        // it, the intent survives and is applied before any resumed delivery.
        if let Ok(cache) = self.cache.try_lock() {
            if let Ok(mut state) = self.refresh.try_lock() {
                self.park(cache.clone(), &mut state);
                self.park_pending.store(false, Ordering::Release);
            }
        }
    }
    fn resume(&self) {
        use std::sync::atomic::Ordering;
        self.resume_pending.store(true, Ordering::Release);
        self.active.store(true, Ordering::Release);
        self.context.wake();
    }
}

#[cfg(test)]
mod tests;
